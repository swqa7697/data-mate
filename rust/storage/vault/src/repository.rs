//! Service-owned Tink handles and durable keyset initialization.
use crate::{
    Cipher, generate_keyset,
    mutation::{self, Loaded, Mutation, Secrets, Stage},
    provider::{self, Operation, Provider},
};
use data_mate_storage::{Installation, KeysetMetadata, Profile, ReadLease, Snapshot, WriteLease};
use sha2::{Digest, Sha256};
use std::{
    os::fd::BorrowedFd,
    sync::{Mutex, RwLock, TryLockError},
};

#[derive(Debug)]
pub enum Error {
    Storage(data_mate_storage::Error),
    Vault(mutation::Error),
    Provider(provider::Error),
}
impl From<data_mate_storage::Error> for Error {
    fn from(e: data_mate_storage::Error) -> Self {
        Self::Storage(e)
    }
}
impl From<provider::Error> for Error {
    fn from(e: provider::Error) -> Self {
        Self::Provider(e)
    }
}
impl From<mutation::Error> for Error {
    fn from(e: mutation::Error) -> Self {
        Self::Vault(e)
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self{
            Self::Storage(e)|Self::Vault(mutation::Error::Storage(e))=>e.fmt(f),
            Self::Provider(e)=>e.fmt(f),
            Self::Vault(e)=>f.write_str(match e{
                mutation::Error::Repair=>"vault or usage record requires repair",
                mutation::Error::Missing=>"credential bundle missing; repair credentials with db edit",
                mutation::Error::Binding=>"credential bundle belongs to another connection",
                mutation::Error::Limit=>"vault encryption limit reached; use a new installation namespace",
                mutation::Error::Locked=>"credential store is locked; rerun with terminal input and stderr or unlock the provider using its native interface",
                mutation::Error::Interrupted=>"context canceled",
                mutation::Error::Storage(_)=>unreachable!()
            })
        }
    }
}
impl std::error::Error for Error {}
type Result<T> = std::result::Result<T, Error>;
fn repair() -> Error {
    Error::Vault(mutation::Error::Repair)
}
fn fingerprint(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}

struct Cached {
    cipher: Cipher,
    fingerprint: String,
}
struct State {
    key: Option<Cached>,
    status: &'static str,
}
pub struct Repository {
    account: String,
    gate: Mutex<()>,
    state: RwLock<State>,
}

impl Repository {
    /// Check profiles and keyset accounting without unlocking the credential store.
    pub fn initialize(
        installation: &Installation<'_>,
        cancel: Option<BorrowedFd<'_>>,
    ) -> Result<Self> {
        let lease = installation.read_lease(cancel)?;
        lease.with_reader(|r| {
            r.snapshot()?;
            r.keyset()?;
            Ok::<_, Error>(())
        })?;
        Ok(Self {
            account: lease.identity().key_account.clone(),
            gate: Mutex::new(()),
            state: RwLock::new(State {
                key: None,
                status: "locked",
            }),
        })
    }
    pub fn state(&self) -> &'static str {
        self.state.read().map_or("unavailable", |s| s.status)
    }
    fn set_status(&self, status: &'static str) -> Result<()> {
        self.state.write().map_err(|_| repair())?.status = status;
        Ok(())
    }
    /// Perform OS access outside the shared state lease. Creation holds the lifecycle lease.
    pub fn unlock(
        &self,
        installation: &Installation<'_>,
        create: bool,
        expected: Option<&str>,
        provider: &impl Provider,
        cancel: Option<BorrowedFd<'_>>,
    ) -> Result<()> {
        if installation.identity().key_account != self.account {
            return Err(repair());
        }
        let _gate = loop {
            provider::poll(cancel, 0)?;
            match self.gate.try_lock() {
                Ok(g) => break g,
                Err(TryLockError::WouldBlock) => provider::poll(cancel, 5)?,
                Err(_) => return Err(repair()),
            }
        };
        if self.state.read().map_err(|_| repair())?.key.is_some() {
            return Ok(());
        }
        let _lifecycle = if create {
            Some(installation.lifecycle(cancel)?)
        } else {
            None
        };
        let metadata = installation.read_lease(cancel)?.with_reader(|r| {
            let metadata = r.keyset().map_err(|_| repair())?;
            check_revision(expected, &r.snapshot()?)?;
            Ok::<_, Error>(metadata)
        })?;
        if metadata.phase.is_empty() {
            self.set_status("absent")?;
            if !create {
                return Ok(());
            }
        }
        let result = self.load(installation, metadata, create, expected, provider, cancel);
        match result {
            Ok(key) => {
                provider::poll(cancel, 0)?;
                let mut state = self.state.write().map_err(|_| repair())?;
                state.key = Some(key);
                state.status = "ready";
                Ok(())
            }
            Err(e) => {
                let locked = matches!(
                    e,
                    Error::Provider(
                        provider::Error::Locked
                            | provider::Error::Denied
                            | provider::Error::Password
                            | provider::Error::Terminal
                    )
                );
                self.set_status(if locked { "locked" } else { "unavailable" })?;
                Err(e)
            }
        }
    }

    fn load(
        &self,
        installation: &Installation<'_>,
        mut k: KeysetMetadata,
        create: bool,
        expected: Option<&str>,
        provider: &impl Provider,
        cancel: Option<BorrowedFd<'_>>,
    ) -> Result<Cached> {
        let mut existing = None;
        if !k.phase.is_empty() {
            match provider.access(&self.account, Operation::Load) {
                Ok(bytes) => {
                    if fingerprint(&bytes) != k.fingerprint {
                        return Err(repair());
                    }
                    existing = Some(bytes)
                }
                Err(provider::Error::Missing)
                    if k.phase == "intent" && create && k.reserved == 0 => {}
                Err(e) => return Err(e.into()),
            }
        }
        let save = |metadata: &KeysetMetadata| -> Result<()> {
            let l = installation.write_lease(cancel)?;
            check_revision(expected, &l.reader()?.snapshot()?)?;
            l.save_keyset(metadata, || provider::poll(cancel, 0).is_ok())?;
            Ok(())
        };
        let raw = match existing {
            Some(raw) => raw,
            None => {
                if !create {
                    return Err(repair());
                }
                let raw =
                    generate_keyset().map_err(|_| Error::Provider(provider::Error::Unavailable))?;
                k = KeysetMetadata {
                    account: self.account.clone(),
                    phase: "intent".into(),
                    fingerprint: fingerprint(&raw),
                    reserved: 0,
                };
                save(&k)?;
                let loaded = provider.access(&self.account, Operation::CreateIfAbsent(&raw))?;
                if fingerprint(&loaded) != k.fingerprint {
                    return Err(repair());
                }
                raw
            }
        };
        let cipher = Cipher::from_keyset(&raw).map_err(|_| repair())?;
        if k.phase == "intent" {
            if !create {
                return Err(repair());
            }
            k.phase = "ready".into();
            save(&k)?;
        }
        Ok(Cached {
            cipher,
            fingerprint: k.fingerprint,
        })
    }

    fn with_key<T>(&self, f: impl FnOnce(Option<&Loaded<'_>>) -> Result<T>) -> Result<T> {
        let state = self.state.read().map_err(|_| repair())?;
        let loaded = state.key.as_ref().map(|k| Loaded {
            cipher: &k.cipher,
            fingerprint: &k.fingerprint,
        });
        f(loaded.as_ref())
    }

    pub fn credential(&self, lease: &ReadLease<'_, '_>, profile: &Profile) -> Result<Secrets> {
        if lease.identity().key_account != self.account {
            return Err(repair());
        }
        self.with_key(|k| {
            lease.with_reader(|r| Ok(mutation::credential(lease.identity(), r, profile, k)?))
        })
    }
    pub fn validate_existing(&self, lease: &ReadLease<'_, '_>) -> Result<()> {
        if lease.identity().key_account != self.account {
            return Err(repair());
        }
        self.with_key(|k| {
            lease.with_reader(|r| {
                for p in r.snapshot()?.connections {
                    mutation::credential(lease.identity(), r, &p, k)?;
                }
                Ok(())
            })
        })
    }
    /// The service validates the candidate's database privileges before calling apply.
    pub fn apply(
        &self,
        lease: &WriteLease<'_>,
        mutation: Mutation,
        stage: impl FnMut(Stage) -> bool,
    ) -> Result<String> {
        if lease.identity().key_account != self.account {
            return Err(repair());
        }
        self.with_key(|k| Ok(mutation::apply(lease, mutation, k, stage)?))
    }
}
fn check_revision(expected: Option<&str>, snapshot: &Snapshot) -> Result<()> {
    if expected.is_some_and(|v| !v.is_empty() && snapshot.revision != v) {
        Err(data_mate_storage::REVISION.into())
    } else {
        Ok(())
    }
}
