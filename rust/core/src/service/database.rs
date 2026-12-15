//! Service admission precedes profile selection. Keep the state lease through result preparation.
use crate::{
    mcp::Backend,
    pool::{Admission, DatabaseConnection, Failure, Operation, Registry},
};
use data_mate_storage::{Installation, Profile, ReadLease};
use data_mate_vault::{
    mutation,
    repository::{Error as VaultError, Repository},
};
use serde::Serialize;
use serde_json::{Value, json, value::RawValue};
use std::{
    collections::HashMap,
    io,
    os::fd::{AsFd, AsRawFd, BorrowedFd},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

pub struct Database<'a, 'root> {
    pub(super) store: &'a Installation<'root>,
    pub(super) repo: &'a Repository,
    pub(super) registry: &'a Registry<DatabaseConnection>,
    pub(super) admission: Arc<Admission>,
    pub(super) profiles: Mutex<HashMap<String, Vec<u8>>>,
}
impl<'a, 'root> Database<'a, 'root> {
    pub fn new(
        store: &'a Installation<'root>,
        repo: &'a Repository,
        registry: &'a Registry<DatabaseConnection>,
    ) -> Self {
        Self {
            store,
            repo,
            registry,
            admission: Arc::default(),
            profiles: Mutex::default(),
        }
    }
}
fn failure(code: &str, message: &str, retryable: bool) -> Failure {
    Failure {
        code: code.into(),
        message: message.into(),
        retryable,
        sqlstate: None,
    }
}
fn unavailable() -> Failure {
    failure(
        "SERVICE_UNAVAILABLE",
        "service unavailable; retry after checking status",
        true,
    )
}
fn cancelled() -> Failure {
    failure("CANCELLED", "operation cancelled", false)
}
fn config() -> Failure {
    failure(
        "CONFIG_INVALID",
        "invalid or missing profile configuration",
        false,
    )
}
fn wait(fd: BorrowedFd<'_>, done: BorrowedFd<'_>, timeout: Option<Duration>) -> bool {
    let mut fds = [
        libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: done.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let timeout = timeout.map_or(-1, |t| t.as_millis().min(i32::MAX as u128) as i32);
    loop {
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) };
        if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return n <= 0 || fds[0].revents != 0;
    }
}
#[derive(Serialize)]
struct Envelope<'a> {
    content: [Text<'a>; 1],
    #[serde(rename = "structuredContent")]
    body: &'a RawValue,
    #[serde(rename = "isError", skip_serializing_if = "std::ops::Not::not")]
    error: bool,
}
#[derive(Serialize)]
struct Text<'a> {
    r#type: &'static str,
    text: &'a str,
}
fn envelope(raw: &RawValue, error: bool, limit: i64) -> Result<Box<RawValue>, Failure> {
    let body = data_mate_storage::go_json(&Envelope {
        content: [Text {
            r#type: "text",
            text: raw.get(),
        }],
        body: raw,
        error,
    })
    .map_err(|_| unavailable())?;
    if limit > 0 && body.len() as u64 > limit as u64 {
        return Err(failure(
            "RESOURCE_LIMIT",
            "result exceeds payload budget; request less data",
            false,
        ));
    }
    RawValue::from_string(body).map_err(|_| unavailable())
}
impl Database<'_, '_> {
    pub fn snapshot(&self, l: &ReadLease<'_, '_>) -> Result<data_mate_storage::Snapshot, Failure> {
        let result = l.with_reader(|r| r.snapshot());
        let mut prior = self.profiles.lock().unwrap();
        let Ok(s) = result else {
            for id in prior.keys() {
                self.registry.invalidate(id);
            }
            prior.clear();
            return Err(config());
        };
        let mut current = HashMap::new();
        for p in &s.connections {
            current.insert(p.id.clone(), serde_json::to_vec(p).map_err(|_| config())?);
        }
        for (id, bytes) in prior.iter() {
            if current.get(id) != Some(bytes) {
                self.registry.invalidate(id);
            }
        }
        *prior = current;
        Ok(s)
    }
    pub fn state(&self, cancel: BorrowedFd<'_>) -> (String, String) {
        let Ok(l) = self.store.read_lease(Some(cancel)) else {
            return ("degraded".into(), "unavailable".into());
        };
        let state = if self.snapshot(&l).is_ok() {
            "running"
        } else {
            "degraded"
        };
        let key = match l.with_reader(|r| r.keyset()) {
            Ok(k) if k.phase.is_empty() => "absent",
            Ok(_) => self.repo.state(),
            Err(_) => "unavailable",
        };
        (state.into(), key.into())
    }
    fn execute(
        &self,
        tool: &str,
        raw: &RawValue,
        op: &Operation,
        cancel: BorrowedFd<'_>,
    ) -> Result<Box<RawValue>, Failure> {
        let mut ticket = self
            .admission
            .request()
            .ok_or_else(|| failure("RESOURCE_LIMIT", "service queue is full", true))?;
        ticket.acquire(op).map_err(|e| {
            if e == "CANCELLED" {
                cancelled()
            } else {
                failure("RESOURCE_LIMIT", "service queue deadline exceeded", true)
            }
        })?;
        let lease = self.store.read_lease(Some(cancel)).map_err(|e| {
            if e == data_mate_storage::CANCELLED {
                cancelled()
            } else {
                unavailable()
            }
        })?;
        let s = self.snapshot(&lease)?;
        if tool == "list_connections" {
            let connections: Vec<_> = s.connections.iter().map(public_profile).collect();
            let data = data_mate_storage::go_json(&json!({"connections":connections}))
                .map_err(|_| unavailable())?;
            return envelope(
                &RawValue::from_string(data).map_err(|_| unavailable())?,
                false,
                0,
            );
        }
        let params: Value = serde_json::from_str(raw.get()).map_err(|_| config())?;
        let p = s
            .connections
            .iter()
            .find(|p| params["connection"] == p.alias)
            .ok_or_else(|| failure("CONNECTION_NOT_FOUND", "connection not found", false))?;
        let secrets = self.repo.credential(&lease, p).map_err(|e| {
            let code = if matches!(e, VaultError::Vault(mutation::Error::Missing)) {
                "CREDENTIAL_MISSING"
            } else {
                "VAULT_UNAVAILABLE"
            };
            failure(code, "cannot load credentials; repair with db edit", false)
        })?;
        let hosts = if p.transport.ssh.is_some() {
            let h = match lease.read("known_hosts", 1 << 20) {
                Ok(b) => b,
                Err(data_mate_storage::FILE_MISSING) => Vec::new(),
                _ => {
                    return Err(failure(
                        "CONNECT_FAILED",
                        "cannot load owned SSH host pins",
                        false,
                    ));
                }
            };
            crate::transport::validate_known_hosts(&h)
                .map_err(|_| failure("CONNECT_FAILED", "cannot load owned SSH host pins", false))?;
            h
        } else {
            Vec::new()
        };
        let args = data_mate_relational::params::arguments(&p.driver, tool, raw)
            .map_err(|_| failure("INVALID_ARGUMENT", "invalid database tool arguments", false))?;
        let bytes = self
            .registry
            .execute_controlled(
                op,
                &serde_json::to_value(p).map_err(|_| config())?,
                &secrets.database_access(),
                &hosts,
                &s.revision,
                tool,
                &args,
            )
            .map_err(|e| e.failure)?;
        let structured: Box<RawValue> =
            serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
        envelope(
            &structured,
            false,
            p.limits.as_ref().ok_or_else(config)?.max_result_bytes,
        )
    }
}
fn public_profile(p: &Profile) -> Value {
    let mut c = json!({"alias":p.alias,"driver":p.driver});
    if p.driver != "mongodb"
        && let Some(database) = p.connection.database.as_ref().filter(|v| !v.is_empty())
    {
        c["database"] = database.clone().into();
    }
    if let Some(l) = p.limits.as_ref() {
        let mut limits = json!({"max_rows":l.max_rows});
        if l.max_result_bytes != 0 {
            limits["max_result_bytes"] = l.max_result_bytes.into();
        }
        if l.query_timeout_ms != 0 {
            limits["query_timeout_ms"] = l.query_timeout_ms.into();
        }
        c["limits"] = limits;
    }
    c
}
impl Backend for Database<'_, '_> {
    fn call(
        &self,
        tool: &str,
        raw: &RawValue,
        cancel: BorrowedFd<'_>,
    ) -> Result<Box<RawValue>, i32> {
        let (wake, trigger) = io::pipe().map_err(|_| -32603)?;
        let (stop, finish) = io::pipe().map_err(|_| -32603)?;
        let op = Operation::default();
        let r = thread::scope(|scope| {
            scope.spawn(|| {
                if wait(
                    cancel,
                    stop.as_fd(),
                    (tool == "list_connections").then_some(Duration::from_secs(5)),
                ) {
                    drop(trigger);
                    op.cancel();
                }
            });
            let r = self.execute(tool, raw, &op, wake.as_fd());
            drop(finish);
            r
        });
        match r {
            Ok(r) => Ok(r),
            Err(f) => {
                #[derive(Serialize)]
                struct Failed {
                    error: Failure,
                }
                let raw =
                    serde_json::value::to_raw_value(&Failed { error: f }).map_err(|_| -32603)?;
                envelope(&raw, true, 0).map_err(|_| -32603)
            }
        }
    }
}
