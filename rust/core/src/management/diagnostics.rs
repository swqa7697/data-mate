//! Resolve each diagnostic under a shared state lease. Release it before reporting.
use super::*;
use crate::pool::Operation;
use data_mate_vault::mutation::Secrets;
use std::sync::{Mutex, atomic::AtomicUsize};

#[derive(Default)]
pub struct Diagnostics {
    pub(super) active: AtomicUsize,
    slots: Mutex<usize>,
    available: std::sync::Condvar,
}
impl Diagnostics {
    fn slot<T>(&self, cancel: BorrowedFd<'_>, run: impl FnOnce() -> Result<T>) -> Result<T> {
        let mut used = self.slots.lock().unwrap();
        while *used >= 16 {
            if wire::ready(cancel) {
                return Err("context canceled".into());
            }
            used = self
                .available
                .wait_timeout(used, Duration::from_millis(50))
                .unwrap()
                .0;
        }
        *used += 1;
        drop(used);
        let r = run();
        *self.slots.lock().unwrap() -= 1;
        self.available.notify_one();
        r
    }
}
fn failure(p: &Profile, stage: &str, code: &str, msg: &str) -> Value {
    let e = json!({"code":code,"message":msg,"retryable":false});
    let mut stages = vec![];
    if stage != "config" {
        stages.push(json!({"stage":"config","ok":true}))
    }
    stages.push(json!({"stage":stage,"ok":false,"error":e}));
    json!({"alias":p.alias,"ok":false,"stage":stage,"stages":stages,"error":e})
}
impl Service<'_, '_> {
    pub(super) fn admit(&self, op: &Operation) -> Result<crate::pool::Ticket> {
        let limited = |message: &str| {
            Error::Database(Failure {
                code: "RESOURCE_LIMIT".into(),
                message: message.into(),
                retryable: true,
                sqlstate: None,
            })
        };
        let mut t = self
            .admission
            .request()
            .ok_or_else(|| limited("service queue is full"))?;
        t.acquire(op).map_err(|e| match e.as_str() {
            "CANCELLED" => "context canceled".into(),
            "QUERY_TIMEOUT" => "context deadline exceeded".into(),
            _ => limited("service queue deadline exceeded"),
        })?;
        Ok(t)
    }
    pub(super) fn execute(
        &self,
        op: &Operation,
        p: &Profile,
        s: &Secrets,
        hosts: &[u8],
        revision: &str,
        tool: &str,
    ) -> std::result::Result<Value, crate::pool::DatabaseError> {
        let result = self.registry.execute_controlled(
            op,
            &json!(p),
            &s.database_access(),
            hosts,
            revision,
            tool,
            &json!({}),
        )?;
        Ok(serde_json::from_slice(&result).expect("database returns JSON"))
    }
    fn diagnostic(
        &self,
        parent: BorrowedFd<'_>,
        p: &Profile,
        expected: Option<&str>,
        unlock: Option<&str>,
    ) -> Result<(bool, Value)> {
        if p.validate_database().is_err() {
            return Ok((
                false,
                failure(
                    p,
                    "config",
                    "CONFIG_INVALID",
                    "invalid driver profile settings; repair with db edit",
                ),
            ));
        }
        if let Some(msg) = unlock.filter(|_| p.credential_ref.is_some()) {
            return Ok((false, failure(p, "vault", "VAULT_UNAVAILABLE", msg)));
        }
        let timeout = p
            .limits
            .as_ref()
            .map(|l| l.query_timeout_ms)
            .filter(|v| *v > 0)
            .map(|v| Duration::from_millis(v as u64));
        match wire::controlled(parent, timeout, |cancel, op| {
            let _admit = self.admit(op)?;
            let lease = self.lease(cancel)?;
            let snapshot = lease.with_reader(|r| r.snapshot())?;
            let p = selected(&snapshot, &p.id, &p.alias)?;
            if expected.is_some_and(|r| r != snapshot.revision) {
                return Err(data_mate_storage::REVISION.into());
            }
            let s = match self.repo.credential(&lease, p) {
                Ok(s) => s,
                Err(e) => {
                    let code = if matches!(e, repository::Error::Vault(mutation::Error::Missing)) {
                        "CREDENTIAL_MISSING"
                    } else {
                        "VAULT_UNAVAILABLE"
                    };
                    return Ok((
                        false,
                        failure(
                            p,
                            "vault",
                            code,
                            "cannot load credentials; repair with db edit",
                        ),
                    ));
                }
            };
            let hosts = if p.transport.ssh.is_some() {
                match known_hosts(lease.read("known_hosts", 1 << 20)) {
                    Ok(raw) => raw,
                    Err(_) => {
                        return Ok((
                            false,
                            failure(
                                p,
                                "vault",
                                "CONNECT_FAILED",
                                "cannot load owned SSH host pins",
                            ),
                        ));
                    }
                }
            } else {
                vec![]
            };
            let (ok, stage, mut stages, error) = match self.execute(
                op,
                p,
                &s,
                &hosts,
                &snapshot.revision,
                if expected.is_some() {
                    "describe_database"
                } else {
                    "test"
                },
            ) {
                Ok(v) if expected.is_some() => return Ok((true, v)),
                Ok(v) => (
                    true,
                    v["stage"].clone(),
                    v["stages"].as_array().cloned().unwrap_or_default(),
                    None,
                ),
                Err(e) if expected.is_some() => {
                    return Ok((
                        false,
                        failure(p, "vault", &e.failure.code, &e.failure.message),
                    ));
                }
                Err(e) => (
                    false,
                    json!(e.stage),
                    e.stages.iter().map(|s| json!(s)).collect(),
                    Some(json!(e.failure)),
                ),
            };
            stages.retain(|s| s["stage"] != "config");
            stages.splice(
                0..0,
                [
                    json!({"stage":"config","ok":true}),
                    json!({"stage":"vault","ok":true}),
                ],
            );
            let mut result = json!({"alias":p.alias,"ok":ok,"stage":stage,"stages":stages});
            if let Some(e) = error {
                result["error"] = e
            }
            Ok((false, result))
        }) {
            Err(Error::Message(m)) if m == "context deadline exceeded" => {
                Ok((false, failure(p, "vault", "QUERY_TIMEOUT", &m)))
            }
            Err(Error::Database(f)) => Ok((false, failure(p, "vault", &f.code, &f.message))),
            r => r,
        }
    }
    fn prepare(
        &self,
        x: &wire::Exchange<'_>,
        interactive: bool,
        profiles: &[&Profile],
    ) -> Result<Option<String>> {
        if profiles
            .iter()
            .any(|p| p.credential_ref.is_some() && p.validate_database().is_ok())
        {
            match self.unlock(x, interactive, false, None) {
                Err(Error::Message(msg)) if msg != "context canceled" => return Ok(Some(msg)),
                r => r?,
            }
        }
        Ok(None)
    }
    pub(super) fn describe(
        &self,
        x: &wire::Exchange<'_>,
        q: &Request,
        reply: &mut Value,
    ) -> Result<()> {
        let s = self.snapshot(x.cancel)?;
        if s.revision != q.expected {
            return Err(data_mate_storage::REVISION.into());
        }
        let p = selected(&s, &q.profile_id, &q.alias)?;
        let unlock = self.prepare(x, q.interactive, &[p])?;
        let (ok, v) = self.diagnostic(x.cancel, p, Some(&s.revision), unlock.as_deref())?;
        reply[if ok { "description" } else { "diagnostic" }] = v;
        Ok(())
    }
    pub(super) fn tests(
        &self,
        x: &wire::Exchange<'_>,
        q: &Request,
        gate: &Diagnostics,
    ) -> Result<()> {
        let snapshot = self.snapshot(x.cancel)?;
        let profiles = q
            .targets
            .iter()
            .map(|t| selected(&snapshot, &t.profile_id, &t.alias))
            .collect::<Result<Vec<_>>>()?;
        let unlock = self.prepare(x, q.interactive, &profiles)?;
        let next = AtomicUsize::new(0);
        let err = Mutex::new(None);
        wire::controlled(x.cancel, None, |batch, group| {
            std::thread::scope(|scope| {
                for _ in 0..profiles.len().min(16) {
                    scope.spawn(|| {
                        while err.lock().unwrap().is_none() {
                            let Some(p) = profiles.get(next.fetch_add(1, Ordering::Relaxed)) else {
                                break;
                            };
                            if let Err(e) = gate.slot(batch, || {
                                let (_, v) = self.diagnostic(batch, p, None, unlock.as_deref())?;
                                x.send(&json!({"result":v}), false)
                                    .map_err(|_| "context canceled".into())
                            }) {
                                err.lock().unwrap().get_or_insert(e);
                                group.cancel();
                                break;
                            }
                        }
                    });
                }
            });
            err.into_inner().unwrap().map_or(Ok(()), Err)
        })
    }
}
