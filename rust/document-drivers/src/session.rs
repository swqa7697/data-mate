//! Authenticated physical document connections and verified cursor cleanup.
use crate::{BAD, CONNECT, INVALID, Result, mongodb, redis, resp};
use data_mate_transport::{Interrupt, Route};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

pub struct Cancel(Interrupt);
impl Cancel {
    pub fn cancel(&self) {
        self.0.cancel()
    }
}
enum Backend {
    Redis(resp::Session<Route>),
    Mongo(mongodb::wire::Session<Route>),
}
struct Cleanup {
    credentials: Zeroizing<Vec<u8>>,
    hosts: Vec<u8>,
}
pub struct Connection {
    profile: Value,
    backend: Backend,
    cancel: Arc<Cancel>,
    version: i32,
    approved: bool,
    healthy: bool,
    revision: String,
    epoch: u64,
    cleanup: Option<Cleanup>,
}
impl Connection {
    pub fn open(profile: &Value, secrets: &Value, known_hosts: &[u8]) -> Result<Self> {
        Self::open_observed(
            profile,
            secrets,
            known_hosts,
            Duration::from_secs(10),
            |_| Ok(()),
            |_, _| {},
        )
    }
    pub fn open_observed(
        profile: &Value,
        secrets: &Value,
        known_hosts: &[u8],
        timeout: Duration,
        on_socket: impl FnMut(Interrupt) -> std::result::Result<(), data_mate_transport::Error>,
        mut progress: impl FnMut(&'static str, u32),
    ) -> Result<Self> {
        progress("dial", 0);
        let deadline = Instant::now() + timeout;
        let route = Route::connect_observed(profile, secrets, known_hosts, timeout, on_socket)
            .map_err(|e| e.code())?;
        let alarm = route.interrupt().map_err(|e| e.code())?;
        bounded(
            deadline,
            move || alarm.cancel(),
            || {
                let route = route.secure(profile).map_err(|e| e.code())?;
                let cancel = Arc::new(Cancel(route.interrupt().map_err(|e| e.code())?));
                let (backend, version, cleanup) = match profile["driver"].as_str() {
                    Some("redis") => {
                        let mut s = resp::Session::new(route);
                        let v =
                            redis::authenticate_observed(&mut s, profile, secrets, &mut progress)?;
                        (Backend::Redis(s), v as i32, None)
                    }
                    Some("mongodb") => {
                        let mut s = mongodb::wire::Session::new(route);
                        s.cleanup_cancel = Some(cancel.clone());
                        let v = connect_mongo(&mut s, profile, secrets, &mut progress)?;
                        let cleanup = Cleanup {
                            credentials: Zeroizing::new(
                                serde_json::to_vec(secrets).map_err(|_| INVALID)?,
                            ),
                            hosts: known_hosts.to_vec(),
                        };
                        (Backend::Mongo(s), v, Some(cleanup))
                    }
                    _ => return Err(INVALID),
                };
                Ok(Self {
                    backend,
                    version,
                    cancel,
                    cleanup,
                    profile: profile.clone(),
                    approved: false,
                    healthy: true,
                    revision: String::new(),
                    epoch: 0,
                })
            },
        )
    }
    pub fn open_authorized(profile: &Value, secrets: &Value, hosts: &[u8]) -> Result<Self> {
        let mut s = Self::open(profile, secrets, hosts)?;
        s.authorize()?;
        Ok(s)
    }
    pub fn authorize(&mut self) -> Result<()> {
        self.approved = false;
        if let Backend::Mongo(s) = &mut self.backend {
            let account = &self.profile["connection"];
            mongodb::auth::authorize(
                s,
                account["username"].as_str().ok_or(INVALID)?,
                account["database"].as_str().ok_or(INVALID)?,
            )?;
        }
        self.approved = true;
        Ok(())
    }
    pub fn version(&self) -> u32 {
        self.version as u32
    }
    pub fn cancellation(&self) -> Arc<Cancel> {
        self.cancel.clone()
    }
    pub fn reusable(&self) -> bool {
        self.healthy && self.cancel.0.is_live()
    }
    pub fn bind_cursor(&mut self, revision: &str, epoch: u64) {
        self.revision = revision.to_owned();
        self.epoch = epoch;
    }
    pub fn run(&mut self, tool: &str, args: &Value) -> Result<Value> {
        if !self.approved {
            return Err("READ_ONLY_VIOLATION");
        }
        if !self.reusable() {
            return Err(CONNECT);
        }
        if tool == "test" {
            return Ok(json!({"stage":"read_only","server_version":self.version}));
        }
        let result = match &mut self.backend {
            Backend::Redis(s) => {
                redis::execute(s, &self.profile, &self.revision, self.epoch, tool, args)
            }
            Backend::Mongo(s) => mongodb::run(
                s,
                &self.profile,
                &self.revision,
                self.epoch,
                self.version,
                tool,
                args,
            ),
        };
        if matches!(result, Err(CONNECT | BAD | crate::LIMIT)) {
            self.healthy = false;
        }
        self.cleanup_orphan();
        result
    }
    fn cleanup_orphan(&mut self) {
        let Backend::Mongo(s) = &mut self.backend else {
            return;
        };
        let Some((db, coll, id)) = s.orphan.take() else {
            return;
        };
        self.healthy = false;
        let Some(cleanup) = &self.cleanup else { return };
        let _ = (|| {
            let secrets = serde_json::from_slice(&cleanup.credentials).map_err(|_| INVALID)?;
            let timeout = Duration::from_secs(2);
            let deadline = Instant::now() + timeout;
            let route =
                Route::connect_observed(&self.profile, &secrets, &cleanup.hosts, timeout, |_| {
                    Ok(())
                })
                .map_err(|e| e.code())?;
            let alarm = route.interrupt().map_err(|e| e.code())?;
            bounded(
                deadline,
                move || alarm.cancel(),
                || {
                    let route = route.secure(&self.profile).map_err(|e| e.code())?;
                    let mut retry = mongodb::wire::Session::new(route);
                    connect_mongo(&mut retry, &self.profile, &secrets, &mut |_, _| {})?;
                    mongodb::kill(&mut retry, &db, &coll, id)
                },
            )
        })();
    }
    pub fn run_json(&mut self, tool: &str, args: &Value) -> Result<Vec<u8>> {
        if matches!(
            tool,
            "find_documents" | "aggregate_documents" | "describe_collection"
        ) && let Backend::Mongo(s) = &mut self.backend
        {
            if !self.approved {
                return Err("READ_ONLY_VIOLATION");
            }
            if !self.healthy || !self.cancel.0.is_live() {
                return Err(CONNECT);
            }
            let output = if tool == "describe_collection" {
                mongodb::describe_json(
                    s,
                    &self.profile,
                    args["database"].as_str().ok_or(INVALID)?,
                    args["collection"].as_str().ok_or(INVALID)?,
                )
            } else {
                mongodb::read_json(s, &self.profile, tool, args)
            };
            if matches!(output, Err(CONNECT | BAD | crate::LIMIT)) {
                self.healthy = false;
            }
            self.cleanup_orphan();
            return output;
        }
        serde_json::to_vec(&self.run(tool, args)?).map_err(|_| BAD)
    }
}
fn connect_mongo(
    s: &mut mongodb::wire::Session<Route>,
    p: &Value,
    secrets: &Value,
    progress: &mut impl FnMut(&'static str, u32),
) -> Result<i32> {
    let cfg = &p["connection"];
    mongodb::auth::connect_observed(
        s,
        cfg["database"].as_str().ok_or(INVALID)?,
        cfg["username"].as_str().ok_or(INVALID)?,
        secrets["password"].as_str().ok_or(CONNECT)?,
        progress,
    )
}

pub(crate) fn bounded<T>(
    deadline: Instant,
    alarm: impl FnOnce() + Send,
    op: impl FnOnce() -> Result<T>,
) -> Result<T> {
    std::thread::scope(|scope| {
        let (done, wait) = std::sync::mpsc::channel::<()>();
        let guard = std::thread::Builder::new()
            .spawn_scoped(scope, move || {
                if matches!(
                    wait.recv_timeout(deadline.saturating_duration_since(Instant::now())),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                ) {
                    alarm();
                }
            })
            .map_err(|_| crate::LIMIT)?;
        let result = op();
        drop(done);
        guard.join().map_err(|_| crate::LIMIT)?;
        if Instant::now() >= deadline {
            return Err(CONNECT);
        }
        result
    })
}
