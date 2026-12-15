//! State drain, executable publication, and terminal cleanup under the lifecycle lease.
use super::*;
use std::{
    ffi::{CStr, CString},
    fs,
    mem::MaybeUninit,
    os::{
        fd::{FromRawFd, RawFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::{Path, PathBuf},
};

fn stat(dir: RawFd, name: &CStr, flags: i32) -> io::Result<libc::stat> {
    let mut st = MaybeUninit::uninit();
    if unsafe { libc::fstatat(dir, name.as_ptr(), st.as_mut_ptr(), flags) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { st.assume_init() })
}
fn same(dir: RawFd, name: &CStr, flags: i32, file: &File) -> Result<(), Error> {
    let s = stat(dir, name, flags).map_err(|_| STALE)?;
    let f = file.metadata().map_err(|_| STALE)?;
    if i128::from(s.st_dev) != i128::from(f.dev()) || s.st_ino != f.ino() {
        return Err(STALE);
    }
    Ok(())
}
fn openat(dir: RawFd, name: &CStr, flags: i32) -> io::Result<File> {
    let fd = unsafe { libc::openat(dir, name.as_ptr(), flags | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}
struct Bin {
    parent: File,
    directory: File,
    path: CString,
}
impl Bin {
    fn open(root: &Root) -> Result<Option<Self>, Error> {
        let path = root.executable();
        let parent = path.parent().and_then(Path::parent).ok_or(OWNERSHIP)?;
        let path = CString::new(parent.as_os_str().as_bytes()).map_err(|_| OWNERSHIP)?;
        let parent = openat(libc::AT_FDCWD, &path, libc::O_DIRECTORY | libc::O_RDONLY)
            .map_err(|_| OWNERSHIP)?;
        let directory = match openat(
            parent.as_raw_fd(),
            c"bin",
            libc::O_DIRECTORY | libc::O_RDONLY,
        ) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(OWNERSHIP),
        };
        let b = Self {
            parent,
            directory,
            path,
        };
        b.check()?;
        Ok(Some(b))
    }
    fn check(&self) -> Result<(), Error> {
        same(libc::AT_FDCWD, &self.path, 0, &self.parent)?;
        same(self.parent.as_raw_fd(), c"bin", 0, &self.directory)
    }
    fn remove(&self) -> Result<(), Error> {
        self.check()?;
        let dir = self.directory.as_raw_fd();
        match stat(dir, c"data-mate", libc::AT_SYMLINK_NOFOLLOW) {
            Ok(s) if matches!(s.st_mode & libc::S_IFMT, libc::S_IFREG | libc::S_IFLNK) => {
                if unsafe { libc::unlinkat(dir, c"data-mate".as_ptr(), 0) } != 0 {
                    return Err(OWNERSHIP);
                }
                self.directory.sync_all().map_err(|_| STATE)?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            _ => return Err(OWNERSHIP),
        }
        self.check()?;
        let parent = self.parent.as_raw_fd();
        if stat(parent, c"bin", libc::AT_SYMLINK_NOFOLLOW)
            .map_err(|_| STALE)?
            .st_mode
            & libc::S_IFMT
            == libc::S_IFLNK
        {
            return Ok(());
        }
        if unsafe { libc::unlinkat(parent, c"bin".as_ptr(), libc::AT_REMOVEDIR) } < 0 {
            return match io::Error::last_os_error().raw_os_error() {
                Some(libc::ENOTEMPTY | libc::EEXIST) => Ok(()),
                _ => Err(OWNERSHIP),
            };
        }
        self.parent.sync_all().map_err(|_| STATE)
    }
}
pub struct Cleanup<'l, 's, 'a> {
    life: &'l mut Lifecycle<'s, 'a>,
    gate: File,
    state: File,
}
impl<'s, 'a> Lifecycle<'s, 'a> {
    pub fn cleanup(
        &mut self,
        cancel: Option<BorrowedFd<'_>>,
    ) -> Result<Cleanup<'_, 's, 'a>, Error> {
        self.check()?;
        let store = &self.installation.store;
        let gate = store.stable_lock("state-gate.lock", true, self.id.purging, cancel)?;
        let state = store.stable_lock("state.lock", true, self.id.purging, cancel)?;
        self.id = self.installation.current(true)?;
        let mut c = Cleanup {
            life: self,
            gate,
            state,
        };
        c.check()?;
        if c.life.id.owned != OWNED {
            let mut id = c.life.id.clone();
            id.owned = owned_paths();
            c.set_identity(id)?;
        }
        Ok(c)
    }
    pub fn install_binary(
        &mut self,
        name: &str,
        cancel: Option<BorrowedFd<'_>>,
    ) -> Result<(), Error> {
        if !name.starts_with(".data-mate.") || name.contains(['/', '\\']) {
            return Err(OWNERSHIP);
        }
        self.check()?;
        let root = self.installation.store.root;
        let bin = Bin::open(root)?.ok_or(OWNERSHIP)?;
        let name = CString::new(name).map_err(|_| OWNERSHIP)?;
        let dir = bin.directory.as_raw_fd();
        let src = openat(
            dir,
            &name,
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK,
        )
        .map_err(|_| OWNERSHIP)?;
        if !src.metadata().map_err(|_| OWNERSHIP)?.is_file() {
            return Err(OWNERSHIP);
        }
        same(dir, &name, libc::AT_SYMLINK_NOFOLLOW, &src)?;
        src.sync_all().map_err(|_| STATE)?;
        let mut c = self.cleanup(cancel)?;
        let mut id = c.life.id.clone();
        if id.purging {
            return Err(crate::files::PURGING);
        }
        id.executable = Some(root.executable());
        c.set_identity(id)?;
        c.check()?;
        bin.check()?;
        same(dir, &name, libc::AT_SYMLINK_NOFOLLOW, &src)?;
        if unsafe { libc::renameat(dir, name.as_ptr(), dir, c"data-mate".as_ptr()) } != 0 {
            return Err(OWNERSHIP);
        }
        bin.directory.sync_all().map_err(|_| STATE)
    }
    pub fn set_pending(
        &mut self,
        value: bool,
        cancel: Option<BorrowedFd<'_>>,
    ) -> Result<(), Error> {
        let mut c = self.cleanup(cancel)?;
        let mut id = c.life.id.clone();
        id.pending = value;
        c.set_identity(id)
    }
}
impl Cleanup<'_, '_, '_> {
    fn store(&self) -> &Store<'_> {
        &self.life.installation.store
    }
    fn check(&self) -> Result<(), Error> {
        self.life.check()?;
        self.store().check_name("state-gate.lock", &self.gate)?;
        self.store().check_name("state.lock", &self.state)
    }
    fn set_identity(&mut self, id: Identity) -> Result<(), Error> {
        self.check()?;
        self.store().replace_owned(
            "installation.json",
            &serde_json::to_vec(&id).map_err(|_| STATE)?,
            |p| {
                if matches!(p, Point::BeforeRename) {
                    self.check()
                } else {
                    Ok(())
                }
            },
        )?;
        self.life.id = id;
        Ok(())
    }
    pub fn has_keyset(&self) -> Result<bool, Error> {
        self.check()?;
        if self.store().private("data-mate.db")?.is_none() {
            return if self.life.id.purging {
                Ok(false)
            } else {
                Err(STATE)
            };
        }
        let id = &self.life.id;
        Ok(self
            .store()
            .database(id, false)
            .and_then(|(db, _, g)| Reader::new(db, id.key_account.clone(), g).keyset())
            .map_or(true, |k| !k.phase.is_empty()))
    }
    pub fn begin_purge(&mut self) -> Result<(), Error> {
        let mut id = self.life.id.clone();
        id.purging = true;
        self.set_identity(id)
    }
    pub fn remove_binary(&self) -> Result<(), Error> {
        self.check()?;
        if self.life.id.executable.is_some()
            && let Some(b) = Bin::open(self.store().root)?
        {
            b.remove()?;
        }
        Ok(())
    }
    /// The caller must delete the keyset before removing its account identity.
    pub fn finish_purge(self) -> Result<(), Error> {
        self.check()?;
        if !self.life.id.purging {
            return Err(OWNERSHIP);
        }
        let s = self.store();
        for name in OWNED {
            if matches!(
                *name,
                "installation.json"
                    | "lifecycle.lock"
                    | "state-gate.lock"
                    | "state.lock"
                    | "purge.json"
                    | "purge.json.tmp"
            ) {
                continue;
            }
            s.remove_owned(name, |_| Ok(()))?;
        }
        self.remove_binary()?;
        s.replace_owned(
            "purge.json",
            &serde_json::to_vec(&self.life.id).map_err(|_| STATE)?,
            |_| Ok(()),
        )?;
        for name in [
            "state.lock",
            "state-gate.lock",
            "installation.json",
            "lifecycle.lock",
            "purge.json.tmp",
            "purge.json",
        ] {
            s.remove_owned(name, |_| Ok(()))?;
        }
        s.check_directory()?;
        if !fs::symlink_metadata(&s.root.path)
            .map_err(|_| STALE)?
            .is_symlink()
        {
            match fs::remove_dir(&s.root.path) {
                Ok(()) => {}
                Err(e) if matches!(e.raw_os_error(), Some(libc::ENOTEMPTY | libc::EEXIST)) => {}
                _ => return Err(OWNERSHIP),
            }
        }
        Ok(())
    }
}
impl Root {
    pub fn remaining_owned(&self) -> Result<Vec<PathBuf>, Error> {
        let store = match Store::open(self) {
            Ok(s) => s,
            Err(MISSING) => return Ok(vec![]),
            Err(e) => return Err(e),
        };
        let mut names = vec![];
        for name in OWNED {
            if store.exists(name)? {
                names.push(self.path.join(name));
            }
        }
        if let Some(b) = Bin::open(self)? {
            match stat(
                b.directory.as_raw_fd(),
                c"data-mate",
                libc::AT_SYMLINK_NOFOLLOW,
            ) {
                Ok(_) => names.push(self.executable()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                _ => return Err(OWNERSHIP),
            }
        }
        Ok(names)
    }
}
