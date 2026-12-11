//! Authenticated service management. Only presence flags can leave the credential repository.
mod diagnostics;
mod mutate;
mod wire;
use crate::pool::{Admission, DatabaseConnection, Failure, Registry};
use data_mate_storage::{Installation, Profile, ReadLease, Snapshot};
use data_mate_vault::{
    mutation::{self, Mutation},
    provider::Native,
    repository::{self, Repository},
};
pub use diagnostics::Diagnostics;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    io,
    os::{fd::BorrowedFd, unix::net::UnixStream},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

const STATE: &str = "invalid or unsafe service state";
const UNAVAILABLE: &str = "service unavailable; run mcp start";
enum Error {
    Message(String),
    Database(Failure),
}
type Result<T> = std::result::Result<T, Error>;
impl From<&'static str> for Error {
    fn from(e: &'static str) -> Self {
        Self::Message(e.into())
    }
}
impl From<data_mate_storage::Error> for Error {
    fn from(e: data_mate_storage::Error) -> Self {
        Self::Message(e.to_string())
    }
}
impl From<repository::Error> for Error {
    fn from(e: repository::Error) -> Self {
        Self::Message(e.to_string())
    }
}
impl From<mutation::Error> for Error {
    fn from(e: mutation::Error) -> Self {
        Self::from(repository::Error::from(e))
    }
}
impl From<data_mate_transport::Error> for Error {
    fn from(e: data_mate_transport::Error) -> Self {
        Self::Message(e.to_string())
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, default)]
#[derive(Default)]
struct Request {
    operation: String,
    interactive: bool,
    login_attempt: String,
    mutation: Option<WireMutation>,
    expected: String,
    profile_id: String,
    alias: String,
    pin: Option<Pin>,
    targets: Vec<Target>,
}
// Callers may submit field patches. Whole-bundle replacements are an internal repository operation.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireMutation {
    expected: String,
    profiles: mutation::Document,
    #[serde(default)]
    patches: std::collections::HashMap<String, mutation::Patch>,
}
impl From<WireMutation> for Mutation {
    fn from(w: WireMutation) -> Self {
        Self {
            expected: w.expected,
            profiles: w.profiles,
            patches: w.patches,
            replacements: Default::default(),
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    profile_id: String,
    alias: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pin {
    address: String,
    key: String,
}
struct Service<'a, 'root> {
    installation: &'a Installation<'root>,
    repo: &'a Repository,
    registry: &'a Registry<DatabaseConnection>,
    admission: &'a Arc<Admission>,
}
impl Service<'_, '_> {
    fn lease(&self, cancel: BorrowedFd<'_>) -> Result<ReadLease<'_, '_>> {
        Ok(self.installation.read_lease(Some(cancel))?)
    }
    fn snapshot(&self, cancel: BorrowedFd<'_>) -> Result<Snapshot> {
        Ok(self.lease(cancel)?.with_reader(|r| r.snapshot())?)
    }
    fn unlock(
        &self,
        x: &wire::Exchange<'_>,
        interactive: bool,
        create: bool,
        expected: Option<&str>,
    ) -> Result<()> {
        wire::controlled(x.cancel, Some(Duration::from_secs(300)), |cancel, _| {
            Ok(self.repo.unlock(
                self.installation,
                create,
                expected,
                &Native {
                    interactive,
                    cancel,
                    challenge: &|create, attempt| x.challenge(create, attempt, cancel),
                },
                Some(cancel),
            )?)
        })
    }
    fn presence(&self, x: &wire::Exchange<'_>, q: &Request, reply: &mut Value) -> Result<()> {
        let snapshot = self.snapshot(x.cancel)?;
        if snapshot.revision != q.expected {
            return Err(data_mate_storage::REVISION.into());
        }
        let profiles: Vec<_> = snapshot
            .connections
            .iter()
            .filter(|p| p.credential_ref.is_some())
            .collect();
        if profiles.is_empty() {
            return Ok(());
        }
        self.unlock(x, q.interactive, false, None)?;
        let l = self.lease(x.cancel)?;
        if l.with_reader(|r| r.snapshot())?.revision != q.expected {
            return Err(data_mate_storage::REVISION.into());
        }
        let mut presence = vec![];
        for p in profiles {
            let s = match self.repo.credential(&l, p) {
                Err(repository::Error::Vault(mutation::Error::Missing)) => continue,
                result => result?,
            };
            presence.push(json!({"profile_id":p.id,"password":!s.password.is_empty(),"ssh_password":!s.ssh_password.is_empty(),"ssh_private_key":!s.ssh_private_key.is_empty(),"ssh_key_passphrase":!s.ssh_key_passphrase.is_empty(),"proxy_password":!s.proxy_password.is_empty()}));
        }
        if !presence.is_empty() {
            reply["credentials"] = presence.into()
        }
        Ok(())
    }
    fn handle(
        &self,
        q: Request,
        x: &wire::Exchange<'_>,
        reply: &mut Value,
        diagnostics: &Diagnostics,
        publish: impl Fn(&str, BorrowedFd<'_>) -> std::result::Result<(), &'static str>,
    ) -> Result<()> {
        if !q.login_attempt.is_empty()
            && (q.operation != "enable"
                || q.interactive
                || !data_mate_storage::valid_uuid(&q.login_attempt))
        {
            return Err(STATE.into());
        }
        if q.operation == "mutate"
            && q.mutation.is_some()
            && q.expected.is_empty()
            && q.alias.is_empty()
            && q.targets.is_empty()
        {
            return self.mutate(q, x, reply);
        }
        if q.mutation.is_some() || q.pin.is_some() {
            return Err(STATE.into());
        }
        match q.operation.as_str() {
            "enable"
                if q.profile_id.is_empty()
                    && q.expected.is_empty()
                    && q.alias.is_empty()
                    && q.targets.is_empty() =>
            {
                if self
                    .snapshot(x.cancel)?
                    .connections
                    .iter()
                    .any(|p| p.credential_ref.is_some())
                {
                    self.unlock(x, q.interactive, false, None)?
                }
                wire::controlled(x.cancel, Some(Duration::from_secs(30)), |cancel, _| {
                    self.repo.validate_existing(&self.lease(cancel)?)?;
                    publish(&q.login_attempt, cancel)?;
                    Ok(())
                })
            }
            "credential-presence"
                if q.profile_id.is_empty()
                    && !q.expected.is_empty()
                    && q.alias.is_empty()
                    && q.targets.is_empty() =>
            {
                self.presence(x, &q, reply)
            }
            "describe"
                if !q.profile_id.is_empty()
                    && !q.expected.is_empty()
                    && !q.alias.is_empty()
                    && q.targets.is_empty() =>
            {
                self.describe(x, &q, reply)
            }
            "test"
                if q.profile_id.is_empty()
                    && q.expected.is_empty()
                    && q.alias.is_empty()
                    && !q.targets.is_empty() =>
            {
                let mut ids = HashSet::new();
                let mut aliases = HashSet::new();
                if q.targets.iter().any(|t| {
                    t.profile_id.is_empty()
                        || t.alias.is_empty()
                        || !ids.insert(&t.profile_id)
                        || !aliases.insert(&t.alias)
                }) {
                    return Err(STATE.into());
                }
                self.tests(x, &q, diagnostics)
            }
            _ => Err(STATE.into()),
        }
    }
}
fn known_hosts(raw: std::result::Result<Vec<u8>, data_mate_storage::Error>) -> Result<Vec<u8>> {
    let raw = match raw {
        Err(data_mate_storage::FILE_MISSING) => vec![],
        r => r?,
    };
    data_mate_transport::validate_known_hosts(&raw)?;
    Ok(raw)
}
fn selected<'a>(snapshot: &'a Snapshot, id: &str, alias: &str) -> Result<&'a Profile> {
    snapshot
        .connections
        .iter()
        .find(|p| p.id == id && p.alias == alias)
        .ok_or_else(|| data_mate_storage::REVISION.into())
}
#[allow(clippy::too_many_arguments)]
pub fn serve(
    stream: &UnixStream,
    installation: &Installation<'_>,
    repo: &Repository,
    registry: &Registry<DatabaseConnection>,
    admission: &Arc<Admission>,
    diagnostics: &Diagnostics,
    cancel: BorrowedFd<'_>,
    enabled: &AtomicBool,
    publish: impl Fn(&str, BorrowedFd<'_>) -> std::result::Result<(), &'static str>,
) -> io::Result<()> {
    let service = Service {
        installation,
        repo,
        registry,
        admission,
    };
    wire::exchange(stream, cancel, |q, x| {
        if diagnostics
            .active
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < 4).then_some(n + 1)
            })
            .is_err()
        {
            let _ = x.send(
                &json!({"reply":{"mcp_enabled":false,"keyset_state":"","error":UNAVAILABLE}}),
                false,
            );
            return;
        }
        let full = q.operation == "describe";
        let mut reply = json!({});
        match service.handle(q, x, &mut reply, diagnostics, publish) {
            Ok(()) => {}
            Err(Error::Message(msg)) => reply["error"] = msg.into(),
            Err(Error::Database(f)) => reply["failure"] = json!(f),
        }
        reply["mcp_enabled"] = enabled.load(Ordering::Acquire).into();
        reply["keyset_state"] = match service
            .lease(x.cancel)
            .and_then(|l| Ok(l.with_reader(|r| r.keyset())?))
        {
            Ok(k) if k.phase.is_empty() => "absent",
            Ok(_) => repo.state(),
            Err(_) => "unavailable",
        }
        .into();
        diagnostics.active.fetch_sub(1, Ordering::AcqRel);
        let _ = x.send(&json!({"reply":reply}), full);
    })
}
