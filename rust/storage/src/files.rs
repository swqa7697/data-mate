use crate::profiles::{MAX_BYTES, Profile, Snapshot, optional, uuid};
use crate::{Error, INVALID_PROFILE, OWNERSHIP, STALE, STATE};
use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::ffi::{CStr, CString, OsStr};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const INVALID_ROOT: Error = Error::invalid("invalid installation root");
pub(crate) const OBSOLETE: Error = Error::invalid(
    "obsolete development state; preserve it and recreate this installation with re-entered credentials",
);
pub(crate) const PURGING: Error = Error::failure("installation purge is pending");
pub(crate) const RECOVERY: Error =
    Error::invalid("SQLite recovery required; run an explicit management operation");
const DB: &str = "data-mate.db";
const LEGACY: [&str; 6] = [
    "config/connections.json",
    "config/connections.json.tmp",
    "state/vault.json",
    "state/vault.json.tmp",
    "state/vault-usage.json",
    "state/vault-usage.json.tmp",
];

pub(crate) fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub struct Root {
    pub path: PathBuf,
    pub digest: String,
    pub(crate) production: bool,
}
impl Root {
    /// Reconstruct a root supplied by an existing, locked installation.
    pub fn for_lease(
        path: PathBuf,
        expected_digest: String,
        production: bool,
    ) -> Result<Self, Error> {
        if !path.is_absolute() || digest(path.as_os_str().as_bytes()) != expected_digest {
            return Err(OWNERSHIP);
        }
        Ok(Self {
            path,
            digest: expected_digest,
            production,
        })
    }

    pub fn is_production(&self) -> bool {
        self.production
    }

    pub fn executable(&self) -> PathBuf {
        if self.production {
            self.path.join("bin/data-mate")
        } else {
            self.path
                .parent()
                .unwrap_or(Path::new("/"))
                .join("bin/data-mate")
        }
    }

    pub fn resolve(
        production: bool,
        override_path: Option<&Path>,
        executable: &Path,
    ) -> Result<Self, Error> {
        let path = if production {
            if override_path.is_some() {
                return Err(INVALID_ROOT);
            }
            account_home()?.join(".local/share/data-mate")
        } else {
            let selected = match override_path.filter(|p| !p.as_os_str().is_empty()) {
                Some(p) if p.is_absolute() => p.to_path_buf(),
                Some(_) => return Err(INVALID_ROOT),
                None => {
                    let p = executable.canonicalize().map_err(|_| INVALID_ROOT)?;
                    let bin = p.parent().ok_or(INVALID_ROOT)?;
                    if p.file_name() != Some(OsStr::new("data-mate"))
                        || bin.file_name() != Some(OsStr::new("bin"))
                    {
                        return Err(INVALID_ROOT);
                    }
                    bin.parent().ok_or(INVALID_ROOT)?.join("data-mate")
                }
            };
            let normalized = normalize(&selected);
            let p = match normalized.file_name() {
                Some(name) => normalized
                    .parent()
                    .ok_or(INVALID_ROOT)?
                    .canonicalize()
                    .map_err(|_| INVALID_ROOT)?
                    .join(name),
                None => normalized,
            };
            if !p.is_dir() {
                return Err(INVALID_ROOT);
            }
            p
        };
        Ok(Self {
            digest: digest(path.as_os_str().as_bytes()),
            path,
            production,
        })
    }
    /// Read this installation's host pins without initializing an empty store.
    pub fn known_hosts(&self) -> Result<Vec<u8>, Error> {
        self.preview()?;
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY)
            .open(&self.path)
            .map_err(|_| OWNERSHIP)?;
        let store = Store { root: self, dir };
        store.check_directory()?;
        let _lease = match store.identity()? {
            Some(first) => Some(store.read_lease(&first)?),
            None => None,
        };
        let mut bytes = Vec::new();
        if let Some(file) = store.private("known_hosts")? {
            file.take((1 << 20) + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| OWNERSHIP)?;
        }
        store.check_directory()?;
        if bytes.len() > 1 << 20 {
            return Err(OWNERSHIP);
        }
        Ok(bytes)
    }
    /// Read a service record under the state lease and check its installation binding.
    pub fn service_record(&self) -> Result<Vec<u8>, Error> {
        let unavailable = Error::failure("service unavailable; run mcp start");
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY)
            .open(&self.path)
            .map_err(|_| unavailable)?;
        let store = Store { root: self, dir };
        store.check_directory()?;
        let first = store.identity()?.ok_or(unavailable)?;
        let (current, state) = store.read_lease(&first)?;
        let file = store.private("service.json")?.ok_or(unavailable)?;
        let mut raw = Vec::new();
        file.take(4097)
            .read_to_end(&mut raw)
            .map_err(|_| OWNERSHIP)?;
        if raw.len() > 4096 {
            return Err(OWNERSHIP);
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct RecordIdentity {
            installation: String,
            root: String,
            digest: String,
            environment: String,
        }
        #[derive(Deserialize)]
        struct Binding {
            identity: RecordIdentity,
            executable: String,
        }
        let binding: Binding = serde_json::from_slice(&raw).map_err(|_| OWNERSHIP)?;
        if binding.identity.installation != current.installation_id
            || self.path.as_os_str().as_bytes() != binding.identity.root.as_bytes()
            || binding.identity.digest != self.digest
            || binding.identity.environment
                != if self.production {
                    "production"
                } else {
                    "development"
                }
            || binding.executable.is_empty()
            || current
                .executable
                .as_ref()
                .is_none_or(|p| p.as_os_str().as_bytes() != binding.executable.as_bytes())
        {
            return Err(OWNERSHIP);
        }
        store.check_name("state.lock", &state)?;
        store.check_directory()?;
        Ok(raw)
    }
    pub fn preview(&self) -> Result<Snapshot, Error> {
        let dir = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY)
            .open(&self.path)
        {
            Ok(f) => f,
            Err(e)
                if self.production
                    && e.kind() == io::ErrorKind::NotFound
                    && fs::symlink_metadata(&self.path)
                        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound) =>
            {
                return Snapshot::new(vec![], 0);
            }
            Err(_) => return Err(OWNERSHIP),
        };
        let store = Store { root: self, dir };
        store.check_directory()?;
        let first = store.identity()?;
        let Some(first) = first else {
            store.check_obsolete()?;
            if store.exists(DB)? {
                return Err(OWNERSHIP);
            }
            return Snapshot::new(vec![], 0);
        };
        let (current, state) = store.read_lease(&first)?;
        let (db, file, generation) = store.database(&current, false)?;
        let snapshot = read_snapshot(&db, generation)?;
        store.check_name("state.lock", &state)?;
        store.check_name(DB, &file)?;
        store.check_directory()?;
        Ok(snapshot)
    }
}
pub(crate) fn read_snapshot(db: &Connection, generation: i64) -> Result<Snapshot, Error> {
    let mut query=db.prepare("SELECT substr(id,1,37),substr(alias,1,64),substr(credential_ref,1,37),substr(settings,1,1048577) FROM profiles ORDER BY id LIMIT 129").map_err(|_|STATE)?;
    let mut rows = query.query([]).map_err(|_| STATE)?;
    let mut profiles = Vec::new();
    let mut bytes = 0;
    while let Some(row) = rows.next().map_err(|_| STATE)? {
        let raw: Vec<u8> = row.get(3).map_err(|_| STATE)?;
        bytes += raw.len();
        if bytes > MAX_BYTES || profiles.len() == 128 {
            return Err(STATE);
        }
        let p: Profile = serde_json::from_slice(&raw).map_err(|_| STATE)?;
        if p.id != row.get::<_, String>(0).map_err(|_| STATE)?
            || p.alias != row.get::<_, String>(1).map_err(|_| STATE)?
            || p.credential_ref != row.get::<_, Option<String>>(2).map_err(|_| STATE)?
        {
            return Err(STATE);
        }
        profiles.push(p);
    }
    Snapshot::new(profiles, generation)
}
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}
fn account_home() -> Result<PathBuf, Error> {
    let mut storage = vec![0u8; 4096];
    loop {
        let mut user = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut found = std::ptr::null_mut();
        // SAFETY: getpwuid_r fills the record and borrows strings from storage.
        let code = unsafe {
            libc::getpwuid_r(
                libc::geteuid(),
                user.as_mut_ptr(),
                storage.as_mut_ptr().cast(),
                storage.len(),
                &mut found,
            )
        };
        if code == libc::ERANGE && storage.len() < 1 << 20 {
            storage.resize(storage.len() * 2, 0);
            continue;
        }
        if code != 0 || found.is_null() {
            return Err(INVALID_ROOT);
        }
        let path = unsafe { CStr::from_ptr((*found).pw_dir) }.to_bytes();
        let home = Path::new(OsStr::from_bytes(path));
        if !home.is_absolute()
            || normalize(home).as_os_str() != home.as_os_str()
            || path.iter().any(|b| b"\r\n\t".contains(b))
        {
            return Err(INVALID_ROOT);
        }
        return Ok(home.to_owned());
    }
}
#[derive(Clone, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub version: u8,
    #[serde(
        default,
        deserialize_with = "optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub environment: Option<String>,
    pub installation_id: String,
    pub root_digest: String,
    pub profiles_established: bool,
    pub purging: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
    pub owned: Vec<String>,
    pub key_account: String,
    #[serde(
        default,
        deserialize_with = "optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub executable: Option<PathBuf>,
}
pub(crate) struct Store<'a> {
    pub(crate) root: &'a Root,
    pub(crate) dir: File,
}
impl Store<'_> {
    pub(crate) fn database(
        &self,
        id: &Identity,
        write: bool,
    ) -> Result<(Connection, File, i64), Error> {
        let (db, file) = self.open_sqlite(write)?;
        let generation = self.generation(&db, id)?;
        Ok((db, file, generation))
    }
    pub(crate) fn generation(&self, db: &Connection, id: &Identity) -> Result<i64, Error> {
        let generation:i64=db.query_row("SELECT generation FROM installation WHERE singleton=1 AND schema_version=1 AND installation_id=?1 AND root_digest=?2",rusqlite::params![id.installation_id,self.root.digest],|r|r.get(0)).map_err(|_|STATE)?;
        if generation < 0 {
            return Err(STATE);
        }
        Ok(generation)
    }
    pub(crate) fn open_sqlite(&self, write: bool) -> Result<(Connection, File), Error> {
        let access = if write {
            OpenFlags::SQLITE_OPEN_READ_WRITE
        } else {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        };
        let open_error = if write { STATE } else { RECOVERY };
        self.check_obsolete()?;
        let db_file = self.private(DB)?.ok_or(STATE)?;
        let _journal = self.private("data-mate.db-journal")?;
        if self.exists("data-mate.db-wal")? || self.exists("data-mate.db-shm")? {
            return Err(STATE);
        }
        // SQLite's NOFOLLOW rejects symlinks in a parent as well. Resolve only
        // the pinned directory. The database and sidecars keep their no-link checks.
        let sqlite_dir = self.root.path.canonicalize().map_err(|_| STALE)?;
        self.check_directory()?;
        let db = Connection::open_with_flags(
            sqlite_dir.join(DB),
            access | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(|_| open_error)?;
        self.check_name(DB, &db_file)?;
        db.busy_timeout(std::time::Duration::ZERO)
            .map_err(|_| STATE)?;
        db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=EXTRA; PRAGMA temp_store=MEMORY; PRAGMA fullfsync=ON; PRAGMA trusted_schema=OFF;").map_err(|_|open_error)?;
        let mode: String = db
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .map_err(|_| open_error)?;
        if mode != "delete" {
            return Err(STATE);
        }
        for (query, expected) in [
            ("PRAGMA foreign_keys", 1),
            ("PRAGMA synchronous", 3),
            ("PRAGMA temp_store", 2),
            ("PRAGMA fullfsync", 1),
        ] {
            if db
                .query_row(query, [], |r| r.get::<_, i64>(0))
                .map_err(|_| STATE)?
                != expected
            {
                return Err(STATE);
            }
        }
        Ok((db, db_file))
    }
    fn read_lease(&self, first: &Identity) -> Result<(Identity, File), Error> {
        let gate = self.lock("state-gate.lock", true)?;
        let state = self.lock("state.lock", false)?;
        self.check_directory()?;
        self.check_name("state-gate.lock", &gate)?;
        self.check_name("state.lock", &state)?;
        let current = self.identity()?.ok_or(STALE)?;
        if first.installation_id != current.installation_id || !current.profiles_established {
            return Err(STALE);
        }
        drop(gate);
        Ok((current, state))
    }
    pub(crate) fn check_directory(&self) -> Result<(), Error> {
        let named = fs::metadata(&self.root.path).map_err(|_| STALE)?;
        let pinned = self.dir.metadata().map_err(|_| STALE)?;
        if (pinned.dev(), pinned.ino()) != (named.dev(), named.ino()) {
            return Err(STALE);
        }
        Ok(())
    }
    pub(crate) fn check_name(&self, name: &str, file: &File) -> Result<(), Error> {
        let path = CString::new(name).map_err(|_| OWNERSHIP)?;
        let mut stat = std::mem::MaybeUninit::uninit();
        // SAFETY: The fixed name and live directory are valid during fstatat.
        if unsafe {
            libc::fstatat(
                self.dir.as_raw_fd(),
                path.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } != 0
        {
            return Err(STALE);
        }
        let named = unsafe { stat.assume_init() };
        let pinned = file.metadata().map_err(|_| STALE)?;
        if !pinned.is_file()
            || pinned.mode() & 0o7777 != 0o600
            || pinned.nlink() != 1
            || pinned.uid() != unsafe { libc::geteuid() }
        {
            return Err(OWNERSHIP);
        }
        if i128::from(pinned.dev()) != i128::from(named.st_dev) || pinned.ino() != named.st_ino {
            return Err(STALE);
        }
        Ok(())
    }
    pub(crate) fn exists(&self, name: &str) -> Result<bool, Error> {
        match fs::symlink_metadata(self.root.path.join(name)) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(_) => Err(OWNERSHIP),
        }
    }
    pub(crate) fn private(&self, name: &str) -> Result<Option<File>, Error> {
        self.private_flags(name, libc::O_RDONLY)
    }
    pub(crate) fn private_flags(&self, name: &str, flags: i32) -> Result<Option<File>, Error> {
        self.check_directory()?;
        let c = CString::new(name).map_err(|_| OWNERSHIP)?;
        // SAFETY: openat borrows the directory. The returned descriptor belongs to file.
        let fd = unsafe {
            libc::openat(
                self.dir.as_raw_fd(),
                c.as_ptr(),
                flags | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
                0o600 as libc::c_uint,
            )
        };
        if fd < 0 {
            return if io::Error::last_os_error().kind() == io::ErrorKind::NotFound {
                Ok(None)
            } else {
                Err(OWNERSHIP)
            };
        }
        let file = unsafe { File::from_raw_fd(fd) };
        let m = file.metadata().map_err(|_| OWNERSHIP)?;
        if !m.is_file()
            || m.mode() & 0o7777 != 0o600
            || m.nlink() != 1
            || m.uid() != unsafe { libc::geteuid() }
        {
            return Err(OWNERSHIP);
        }
        self.check_name(name, &file)?;
        Ok(Some(file))
    }
    pub(crate) fn check_obsolete(&self) -> Result<(), Error> {
        for name in LEGACY {
            if self.exists(name)? {
                return Err(OBSOLETE);
            }
        }
        Ok(())
    }
    pub(crate) fn lock(&self, name: &str, exclusive: bool) -> Result<File, Error> {
        let f = self.private(name)?.ok_or(INVALID_PROFILE)?;
        if exclusive { f.lock() } else { f.lock_shared() }.map_err(|_| STALE)?;
        self.check_name(name, &f)?;
        Ok(f)
    }
    pub(crate) fn identity(&self) -> Result<Option<Identity>, Error> {
        self.read_identity(false)
    }
    pub(crate) fn read_identity(&self, cleanup: bool) -> Result<Option<Identity>, Error> {
        let (file, terminal) = match self.private("installation.json")? {
            Some(f) => (f, false),
            None => match self.private("purge.json")? {
                Some(f) => (f, true),
                None => return Ok(None),
            },
        };
        let mut bytes = Vec::new();
        file.take(8193)
            .read_to_end(&mut bytes)
            .map_err(|_| OWNERSHIP)?;
        if bytes.len() > 8192 {
            return Err(OWNERSHIP);
        }
        let id = self.root.decode_identity(&bytes)?;
        if terminal && !id.purging {
            return Err(OWNERSHIP);
        }
        if id.pending && !cleanup {
            return Err(crate::PENDING);
        }
        if id.purging && !cleanup {
            return Err(PURGING);
        }
        Ok(Some(id))
    }
}

impl Root {
    pub fn decode_identity(&self, bytes: &[u8]) -> Result<Identity, Error> {
        if bytes.len() > 8192 {
            return Err(OWNERSHIP);
        }
        let id: Identity = serde_json::from_slice(bytes).map_err(|_| OWNERSHIP)?;
        if !matches!(id.version, 2 | 3) {
            return Err(OBSOLETE);
        }
        let env = if self.production {
            "production"
        } else {
            "development"
        };
        let exe = self.executable();
        let owned = crate::managed::OWNED;
        let previous = id.owned == owned[..owned.len() - 4];
        if !previous && id.owned != owned
            || !uuid(&id.installation_id)
            || id.installation_id.bytes().any(|b| b.is_ascii_uppercase())
            || id.root_digest != self.digest
            || id.key_account
                != digest(format!("{}:{}", self.digest, id.installation_id).as_bytes())
            || id
                .environment
                .as_deref()
                .filter(|v| !v.is_empty())
                .unwrap_or("development")
                != env
            || (id.version == 2) != id.environment.as_deref().unwrap_or("").is_empty()
            || id.executable.as_ref().is_some_and(|p| {
                !p.as_os_str().is_empty()
                    && (p.as_os_str() != exe.as_os_str()
                        || p.as_os_str()
                            .as_bytes()
                            .iter()
                            .any(|b| b"\0\r\n\t".contains(b)))
            })
        {
            return Err(OWNERSHIP);
        }
        Ok(id)
    }
}
