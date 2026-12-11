//! One checked-out physical connection. The service owns its lifetime and invalidation.
use crate::{mysql, postgres};
use data_mate_transport::{Interrupt, Route};
use serde_json::Value;
use std::{
    io::{Read, Write},
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

enum Backend {
    Postgres(postgres::Connection<Route>),
    Mysql(mysql::Connection),
}
pub struct Connection {
    backend: Backend,
    cancel: Arc<Cancel>,
    timeout: Option<Duration>,
}
enum CancelMethod {
    Postgres(i32, i32),
    Mysql(u64),
}
/// A cancellation token belongs to exactly one checkout. Discard the session after cancellation.
pub struct Cancel {
    cancelled: std::sync::atomic::AtomicBool,
    interrupt: Interrupt,
    method: CancelMethod,
    profile: Value,
    secrets: Value,
    hosts: Vec<u8>,
}
impl Cancel {
    pub fn cancel(&self) {
        if self
            .cancelled
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            return;
        }
        self.interrupt.cancel();
        // A closed client socket can leave a running server statement asleep. Cancel through the same explicit route.
        let Ok(route) = Route::connect(&self.profile, &self.secrets, &self.hosts) else {
            return;
        };
        let _ = route.set_timeout(Some(Duration::from_secs(2)));
        match self.method {
            CancelMethod::Postgres(0, _) => (),
            CancelMethod::Postgres(pid, key) => {
                if let Ok(mut route) = pg_tls(route, &self.profile) {
                    let mut buf = bytes::BytesMut::new();
                    postgres_protocol::message::frontend::cancel_request(pid, key, &mut buf);
                    let _ = route.write_all(&buf).and_then(|_| route.flush());
                }
            }
            CancelMethod::Mysql(id) => {
                let _ = mysql::cancel(route, &self.profile, &self.secrets, id);
            }
        }
    }
}
fn pg_tls(mut route: Route, p: &Value) -> Result<Route, &'static str> {
    match p["transport"]["tls"]["mode"].as_str() {
        Some("disabled") => Ok(route),
        Some("verify-full") => {
            let mut buf = bytes::BytesMut::new();
            postgres_protocol::message::frontend::ssl_request(&mut buf);
            route
                .write_all(&buf)
                .and_then(|_| route.flush())
                .map_err(|_| "CONNECT_FAILED")?;
            let mut reply = [0];
            route.read_exact(&mut reply).map_err(|_| "CONNECT_FAILED")?;
            if reply != *b"S" {
                return Err("CONNECT_FAILED");
            }
            route.secure(p).map_err(|e| e.code())
        }
        _ => Err("CONFIG_INVALID"),
    }
}
#[derive(Default)]
#[repr(C)]
pub struct Progress {
    pub stage: u32,
    pub version: u32,
    pub flavor: u32,
}
impl Connection {
    /// Open an authenticated, audited physical session through the profile's explicit route.
    pub fn open(profile: &Value, secrets: &Value, hosts: &[u8]) -> Result<Self, &'static str> {
        Self::open_for_pool(
            profile,
            secrets,
            hosts,
            false,
            &mut Progress::default(),
            Duration::from_secs(10),
        )
    }
    /// Open a physical session for a registry that owns account approval.
    pub fn connect_for_pool(
        profile: &Value,
        secrets: &Value,
        hosts: &[u8],
    ) -> Result<Self, &'static str> {
        Self::open_for_pool(
            profile,
            secrets,
            hosts,
            true,
            &mut Progress::default(),
            Duration::from_secs(10),
        )
    }
    pub(crate) fn open_for_pool(
        profile: &Value,
        secrets: &Value,
        hosts: &[u8],
        pooled: bool,
        progress: &mut Progress,
        setup_timeout: Duration,
    ) -> Result<Self, &'static str> {
        Self::open_observed(
            profile,
            secrets,
            hosts,
            pooled,
            progress,
            setup_timeout,
            |_| Ok(()),
        )
    }
    pub fn open_observed(
        profile: &Value,
        secrets: &Value,
        hosts: &[u8],
        pooled: bool,
        progress: &mut Progress,
        setup_timeout: Duration,
        on_socket: impl FnMut(Interrupt) -> Result<(), data_mate_transport::Error>,
    ) -> Result<Self, &'static str> {
        let route = Route::connect_observed(profile, secrets, hosts, setup_timeout, on_socket)
            .map_err(|e| e.code())?;
        let interrupt = route.interrupt().map_err(|e| e.code())?;
        let setup = route.interrupt().map_err(|e| e.code())?;
        let (backend, method) = thread::scope(|scope| {
            let (tx, rx) = mpsc::channel::<()>();
            let timer = thread::Builder::new()
                .spawn_scoped(scope, move || {
                    if matches!(
                        rx.recv_timeout(setup_timeout),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    ) {
                        setup.cancel();
                    }
                })
                .map_err(|_| "RESOURCE_LIMIT")?;
            let result = (|| match profile["driver"].as_str() {
                Some("postgres") => {
                    let mut c = postgres::Connection::connect(
                        pg_tls(route, profile)?,
                        profile.clone(),
                        secrets,
                        progress,
                    )?;
                    if !pooled {
                        c.authorize()?
                    }
                    let (pid, key) = c.backend_key().unwrap_or((0, 0));
                    Ok((Backend::Postgres(c), CancelMethod::Postgres(pid, key)))
                }
                Some("mysql" | "mariadb") => {
                    let c = if pooled {
                        mysql::Connection::connect(route, profile, secrets, progress)?
                    } else {
                        mysql::Connection::open(route, profile, secrets)?
                    };
                    let id = c.connection_id();
                    Ok((Backend::Mysql(c), CancelMethod::Mysql(id)))
                }
                _ => Err("CONFIG_INVALID"),
            })();
            drop(tx);
            timer.join().map_err(|_| "RESOURCE_LIMIT")?;
            result
        })?;
        let timeout = profile["limits"]["query_timeout_ms"]
            .as_u64()
            .filter(|n| *n != 0)
            .map(Duration::from_millis);
        match &backend {
            // A single operation deadline covers every packet. A socket timer can
            // fire first and discard the channel before the server receives cancellation.
            Backend::Postgres(c) => c.route().set_timeout(None),
            Backend::Mysql(c) => c.route().set_timeout(None),
        }
        .map_err(|_| "CONNECT_FAILED")?;
        Ok(Self {
            backend,
            cancel: Arc::new(Cancel {
                cancelled: std::sync::atomic::AtomicBool::new(false),
                interrupt,
                method,
                profile: profile.clone(),
                secrets: secrets.clone(),
                hosts: hosts.to_vec(),
            }),
            timeout,
        })
    }
    pub fn epoch(&mut self, n: u64) {
        match &mut self.backend {
            Backend::Mysql(c) => c.epoch(n),
            Backend::Postgres(c) => c.epoch(n),
        }
    }
    pub fn authorize(&mut self) -> Result<(), &'static str> {
        match &mut self.backend {
            Backend::Mysql(c) => c.authorize(),
            Backend::Postgres(c) => c.authorize(),
        }
    }
    pub fn diagnostic(&self) -> (u16, [u8; 5]) {
        match &self.backend {
            Backend::Mysql(c) => c.diagnostic(),
            Backend::Postgres(c) => c.diagnostic(),
        }
    }
    pub fn reusable(&self) -> bool {
        self.cancel.interrupt.is_live()
            && match &self.backend {
                Backend::Postgres(c) => c.reusable(),
                Backend::Mysql(c) => c.reusable(),
            }
    }
    pub fn cancellation(&self) -> Arc<Cancel> {
        Arc::clone(&self.cancel)
    }
    pub fn run(&mut self, tool: &str, args: &Value) -> Result<Value, &'static str> {
        serde_json::from_slice(&self.run_json(tool, args)?).map_err(|_| "QUERY_FAILED")
    }
    /// Return one encoded document. Raw database JSON can contain duplicate object members.
    pub fn run_json(&mut self, tool: &str, args: &Value) -> Result<Vec<u8>, &'static str> {
        let mut run = || match &mut self.backend {
            Backend::Postgres(c) => c.run_json(tool, args),
            Backend::Mysql(c) => {
                serde_json::to_vec(&c.run(tool, args)?).map_err(|_| "QUERY_FAILED")
            }
        };
        let Some(timeout) = self.timeout else {
            return (run)();
        };
        let cancel = Arc::clone(&self.cancel);
        let deadline = std::time::Instant::now() + timeout;
        thread::scope(|scope| {
            let (tx, rx) = mpsc::channel::<()>();
            let timer = thread::Builder::new()
                .spawn_scoped(scope, move || {
                    if matches!(
                        rx.recv_timeout(
                            deadline.saturating_duration_since(std::time::Instant::now())
                        ),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    ) {
                        cancel.cancel();
                        true
                    } else {
                        false
                    }
                })
                .map_err(|_| "RESOURCE_LIMIT")?;

            let result = run();
            drop(tx);
            if timer.join().map_err(|_| "RESOURCE_LIMIT")? || std::time::Instant::now() >= deadline
            {
                Err("QUERY_TIMEOUT")
            } else {
                result
            }
        })
    }
}
