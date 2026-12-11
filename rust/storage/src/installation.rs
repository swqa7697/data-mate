//! Pinned installation identities and cancellable lifecycle and state leases.
use crate::{
    Error, Identity, OWNERSHIP, Reader, Root, STALE, STATE, WriteLease,
    files::{Store, digest},
    managed::{MISSING, OWNED, Point, lifecycle_record, wait_lock},
};
use std::{
    fs::{File, OpenOptions},
    io,
    os::{
        fd::{AsRawFd, BorrowedFd},
        unix::fs::OpenOptionsExt,
    },
};

pub const CANCELLED: Error = Error {
    code: 130,
    message: "cancelled",
};
pub const PENDING: Error =
    Error::failure("distribution operation is pending; rerun installer or cleanup");

fn poll(cancel: Option<BorrowedFd<'_>>, timeout: i32) -> Result<(), Error> {
    let mut fd = libc::pollfd {
        fd: cancel.map_or(-1, |f| f.as_raw_fd()),
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        let n = unsafe { libc::poll(&mut fd, 1, timeout) };
        if n == 0 {
            return Ok(());
        }
        if n > 0 {
            return Err(CANCELLED);
        }
        if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return Err(STALE);
        }
    }
}
impl<'a> Store<'a> {
    fn open(root: &'a Root) -> Result<Self, Error> {
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY)
            .open(&root.path)
            .map_err(|e| {
                if e.kind() == io::ErrorKind::NotFound {
                    MISSING
                } else {
                    OWNERSHIP
                }
            })?;
        let store = Self { root, dir };
        store.check_directory()?;
        Ok(store)
    }

    fn stable_lock(
        &self,
        name: &str,
        exclusive: bool,
        create: bool,
        cancel: Option<BorrowedFd<'_>>,
    ) -> Result<File, Error> {
        let flags = libc::O_RDWR | if create { libc::O_CREAT } else { 0 };
        let file = self.private_flags(name, flags)?.ok_or(MISSING)?;
        poll(cancel, 0)?;
        wait_lock(&file, exclusive, || poll(cancel, 5))?;
        self.check_directory()?;
        self.check_name(name, &file)?;
        poll(cancel, 0)?;
        Ok(file)
    }
}

pub struct Installation<'a> {
    store: Store<'a>,
    id: Identity,
}
pub struct ReadLease<'s, 'a> {
    installation: &'s Installation<'a>,
    state: File,
    id: Identity,
}
pub struct Lifecycle<'s, 'a> {
    installation: &'s Installation<'a>,
    lock: File,
    id: Identity,
}

impl Root {
    /// Inspect a persisted installation without creating files or acquiring OS credentials.
    pub fn installation(&self, cleanup: bool) -> Result<Installation<'_>, Error> {
        let store = Store::open(self)?;
        let id = store.read_identity(cleanup)?.ok_or(MISSING)?;
        Ok(Installation { store, id })
    }
    /// Create or recover the database. The caller provides an existing installation directory.
    pub fn initialize(&self, cancel: Option<BorrowedFd<'_>>) -> Result<Installation<'_>, Error> {
        poll(cancel, 0)?;
        let store = Store::open(self)?;
        store.check_obsolete()?;
        store.dir.sync_all().map_err(|_| STATE)?;
        if store.private("purge.json")?.is_some() {
            return Err(crate::files::PURGING);
        }
        let fresh = store.private("installation.json")?.is_none();
        let life = store.stable_lock("lifecycle.lock", true, fresh, cancel)?;
        let id = store.initialize_locked(&life, cancel, |_| Ok(()))?;
        Ok(Installation { store, id })
    }
}

impl Store<'_> {
    pub(crate) fn initialize_locked(
        &self,
        life: &File,
        cancel: Option<BorrowedFd<'_>>,
        mut point: impl FnMut(Point) -> Result<(), Error>,
    ) -> Result<Identity, Error> {
        self.check_directory()?;
        self.check_name("lifecycle.lock", life)?;
        self.check_obsolete()?;
        let mut write = |id: &Identity| {
            let bytes = serde_json::to_vec(id).map_err(|_| STATE)?;
            self.replace_owned("installation.json", &bytes, &mut point)
        };
        if self.private("purge.json")?.is_some() {
            return Err(crate::files::PURGING);
        }
        let mut id = match self.read_identity(true)? {
            None => {
                if self.exists("data-mate.db")? {
                    return Err(OWNERSHIP);
                }
                let id = crate::new_id();
                let identity = Identity {
                    version: 3,
                    environment: Some(
                        if self.root.production {
                            "production"
                        } else {
                            "development"
                        }
                        .into(),
                    ),
                    key_account: digest(format!("{}:{id}", self.root.digest).as_bytes()),
                    installation_id: id,
                    root_digest: self.root.digest.clone(),
                    profiles_established: false,
                    purging: false,
                    pending: false,
                    owned: owned_paths(),
                    executable: None,
                };
                write(&identity)?;
                identity
            }
            Some(mut id) => {
                if id.version == 2 || id.owned != OWNED {
                    id.version = 3;
                    id.environment = Some(
                        if self.root.production {
                            "production"
                        } else {
                            "development"
                        }
                        .into(),
                    );
                    id.owned = owned_paths();
                    write(&id)?;
                }
                id
            }
        };
        let create = if id.profiles_established {
            0
        } else {
            libc::O_CREAT
        };
        for name in ["state-gate.lock", "state.lock"] {
            self.private_flags(name, libc::O_RDWR | create)?
                .ok_or(MISSING)?;
        }
        self.dir.sync_all().map_err(|_| STATE)?;
        if !id.purging && (!id.profiles_established || self.exists("data-mate.db-journal")?) {
            let _gate = self.stable_lock("state-gate.lock", true, false, cancel)?;
            let _state = self.stable_lock("state.lock", true, false, cancel)?;
            if !id.profiles_established {
                self.private_flags("data-mate.db", libc::O_RDWR | libc::O_CREAT)?
                    .ok_or(STATE)?;
            }
            crate::database::initialize(self, &id)?;
            if !id.profiles_established {
                id.profiles_established = true;
                write(&id)?;
            }
        }
        self.check_name("lifecycle.lock", life)?;
        Ok(id)
    }
}
fn owned_paths() -> Vec<String> {
    OWNED.iter().map(|s| (*s).to_string()).collect()
}
impl<'a> Installation<'a> {
    pub fn identity(&self) -> &Identity {
        &self.id
    }
    fn current(&self, cleanup: bool) -> Result<Identity, Error> {
        self.store.check_directory()?;
        let id = self.store.read_identity(cleanup)?.ok_or(STALE)?;
        if id.installation_id != self.id.installation_id || !cleanup && !id.profiles_established {
            return Err(STALE);
        }
        Ok(id)
    }
    pub fn lifecycle(&self, cancel: Option<BorrowedFd<'_>>) -> Result<Lifecycle<'_, 'a>, Error> {
        let terminal = self.store.private("installation.json")?.is_none() && self.id.purging;
        let lock = self
            .store
            .stable_lock("lifecycle.lock", true, terminal, cancel)?;
        let id = self.current(true)?;
        Ok(Lifecycle {
            installation: self,
            lock,
            id,
        })
    }
    pub fn read_lease(&self, cancel: Option<BorrowedFd<'_>>) -> Result<ReadLease<'_, 'a>, Error> {
        let _gate = self
            .store
            .stable_lock("state-gate.lock", true, false, cancel)?;
        let state = self.store.stable_lock("state.lock", false, false, cancel)?;
        let id = self.current(false)?;
        Ok(ReadLease {
            installation: self,
            state,
            id,
        })
    }
    pub fn write_lease(&self, cancel: Option<BorrowedFd<'_>>) -> Result<WriteLease<'a>, Error> {
        let gate = self
            .store
            .stable_lock("state-gate.lock", true, false, cancel)?;
        let state = self.store.stable_lock("state.lock", true, false, cancel)?;
        let id = self.current(false)?;
        WriteLease::from_locked(&self.store, id, gate, state)
    }
}
impl ReadLease<'_, '_> {
    pub fn identity(&self) -> &Identity {
        &self.id
    }
    fn check(&self) -> Result<(), Error> {
        self.installation.current(false)?;
        self.installation
            .store
            .check_name("state.lock", &self.state)
    }
    pub fn read(&self, name: &str, limit: usize) -> Result<Vec<u8>, Error> {
        self.check()?;
        if !(1..=8 << 20).contains(&limit) {
            return Err(OWNERSHIP);
        }
        self.installation.store.read_owned(name, limit)
    }
    /// Keep the shared state lock until the database operation returns.
    pub fn with_reader<R, E: From<Error>>(
        &self,
        f: impl FnOnce(&Reader) -> Result<R, E>,
    ) -> Result<R, E> {
        self.check()?;
        let (db, _, generation) = self.installation.store.database(&self.id, false)?;
        let result = f(&Reader::new(db, self.id.key_account.clone(), generation))?;
        self.check()?;
        Ok(result)
    }
}

impl Lifecycle<'_, '_> {
    pub fn identity(&self) -> &Identity {
        &self.id
    }
    pub fn check(&self) -> Result<(), Error> {
        self.installation.current(true)?;
        self.installation
            .store
            .check_name("lifecycle.lock", &self.lock)
    }
    pub fn read(&self, name: &str, limit: usize) -> Result<Vec<u8>, Error> {
        self.check()?;
        if !(1..=8 << 20).contains(&limit) {
            return Err(OWNERSHIP);
        }
        self.installation.store.read_owned(name, limit)
    }
    pub fn replace(&self, name: &str, data: &[u8]) -> Result<(), Error> {
        self.check()?;
        let limit = if name == "registrations.json" {
            crate::REGISTRATIONS_LIMIT
        } else {
            16384
        };
        if !lifecycle_record(name) || data.len() > limit {
            return Err(OWNERSHIP);
        }
        self.installation.store.replace_owned(name, data, |point| {
            if matches!(point, Point::BeforeRename) {
                self.check()
            } else {
                Ok(())
            }
        })
    }
    pub fn remove(&self, name: &str) -> Result<(), Error> {
        self.check()?;
        if !lifecycle_record(name.strip_suffix(".tmp").unwrap_or(name)) {
            return Err(OWNERSHIP);
        }
        self.installation.store.remove_owned(name, |point| {
            if matches!(point, Point::BeforeUnlink) {
                self.check()
            } else {
                Ok(())
            }
        })
    }
}

impl WriteLease<'_> {
    pub fn identity(&self) -> &Identity {
        &self.id
    }
    pub fn read(&self, name: &str, limit: usize) -> Result<Vec<u8>, Error> {
        self.validate()?;
        if !(1..=8 << 20).contains(&limit) {
            return Err(OWNERSHIP);
        }
        self.store.read_owned(name, limit)
    }
    pub fn replace_known_hosts(&self, data: &[u8]) -> Result<(), Error> {
        self.validate()?;
        if data.len() > 8 << 20 {
            return Err(OWNERSHIP);
        }
        self.store.replace_owned("known_hosts", data, |point| {
            if matches!(point, Point::BeforeRename) {
                self.validate()
            } else {
                Ok(())
            }
        })
    }
}

#[path = "cleanup.rs"]
mod cleanup;
pub use cleanup::Cleanup;
