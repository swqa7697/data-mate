//! Ownership and cleanup of the per-installation socket directory.
use super::*;
use std::{ffi::CStr, os::unix::fs::DirBuilderExt};
pub(super) fn same_file(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}
pub struct SocketDir {
    path: PathBuf,
    directory: File,
    marker: File,
    pub(super) uid: u32,
}
#[derive(Clone, Copy)]
enum Fault {
    Missing = 1,
    State,
    Conflict,
}
const BAD: Fault = Fault::State;
impl SocketDir {
    pub(crate) fn open_client(digest: &str, id: &Identity) -> Result<Self, Error> {
        Self::open(digest, id, false).map_err(|_| UNAVAILABLE)
    }
    fn open(digest: &str, id: &Identity, create: bool) -> Result<Self, Fault> {
        let uid = unsafe { libc::geteuid() };
        let prefix = digest
            .get(..16)
            .filter(|s| s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or(BAD)?;
        let tmp = if cfg!(target_os = "macos") {
            "/private/tmp"
        } else {
            "/tmp"
        };
        let path = Path::new(tmp).join(format!("dm-{uid}-{prefix}"));
        let fresh = if create {
            match fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => true,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => false,
                Err(_) => return Err(BAD),
            }
        } else {
            false
        };
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&path)
            .map_err(|e| {
                if e.kind() == io::ErrorKind::NotFound {
                    Fault::Missing
                } else {
                    BAD
                }
            })?;
        let dir = directory.metadata().map_err(|_| BAD)?;
        if dir.uid() != uid
            || dir.mode() & 0o7777 != 0o700
            || !same_file(&dir, &fs::symlink_metadata(&path).map_err(|_| BAD)?)
        {
            return Err(BAD);
        }
        let flags = if fresh {
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL
        } else {
            libc::O_RDONLY
        };
        let fd = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                c"identity.json".as_ptr(),
                flags | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
                0o600 as libc::c_int,
            )
        };
        if fd < 0 {
            return Err(BAD);
        }
        let d = Self {
            path,
            directory,
            marker: unsafe { File::from_raw_fd(fd) },
            uid,
        };
        d.verify().map_err(|_| BAD)?;
        if fresh {
            let bytes = data_mate_storage::go_json(id).map_err(|_| BAD)?;
            (&d.marker).write_all(bytes.as_bytes()).map_err(|_| BAD)?;
            d.marker
                .sync_all()
                .and_then(|()| d.directory.sync_all())
                .map_err(|_| BAD)?;
        } else {
            let mut b = Vec::new();
            (&d.marker)
                .take(4097)
                .read_to_end(&mut b)
                .map_err(|_| BAD)?;
            if b.len() > 4096
                || crate::json::validate(&b, 64).is_err()
                || serde_json::from_slice::<Identity>(&b).ok().as_ref() != Some(id)
            {
                return Err(BAD);
            }
        }
        d.verify().map_err(|_| BAD)?;
        Ok(d)
    }
    fn verify(&self) -> Result<(), Error> {
        let dir = self.directory.metadata().map_err(|_| UNAVAILABLE)?;
        let marker = self.marker.metadata().map_err(|_| UNAVAILABLE)?;
        if dir.uid() != self.uid
            || dir.mode() & 0o7777 != 0o700
            || !dir.is_dir()
            || !marker.is_file()
            || marker.uid() != self.uid
            || marker.mode() & 0o7777 != 0o600
            || marker.nlink() != 1
            || !same_file(
                &dir,
                &fs::symlink_metadata(&self.path).map_err(|_| UNAVAILABLE)?,
            )
            || !same_file(
                &marker,
                &fs::symlink_metadata(self.path.join("identity.json")).map_err(|_| UNAVAILABLE)?,
            )
        {
            return Err(UNAVAILABLE);
        }
        Ok(())
    }
    fn stat(&self, name: &CStr, protected: bool) -> Result<(), Fault> {
        self.verify().map_err(|_| BAD)?;
        let mut s = std::mem::MaybeUninit::uninit();
        if unsafe {
            libc::fstatat(
                self.directory.as_raw_fd(),
                name.as_ptr(),
                s.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } != 0
        {
            return Err(
                if io::Error::last_os_error().kind() == io::ErrorKind::NotFound {
                    Fault::Missing
                } else {
                    BAD
                },
            );
        }
        let s = unsafe { s.assume_init() };
        if s.st_uid != self.uid
            || s.st_mode & libc::S_IFMT != libc::S_IFSOCK
            || (protected && s.st_mode & 0o7777 != 0o600)
        {
            return Err(BAD);
        }
        Ok(())
    }
    fn remove(&self, name: &CStr, stale: bool) -> Result<(), Fault> {
        match self.stat(name, true) {
            Err(Fault::Missing) => return Ok(()),
            r => r?,
        }
        if stale {
            let path = self.path.join(name.to_str().map_err(|_| BAD)?);
            let address = socket2::SockAddr::unix(path).map_err(|_| BAD)?;
            let fd = socket2::Socket::new(socket2::Domain::UNIX, socket2::Type::STREAM, None)
                .map_err(|_| BAD)?;
            match fd.connect_timeout(&address, Duration::from_millis(200)) {
                Ok(()) => return Err(Fault::Conflict),
                Err(e) if e.raw_os_error() == Some(libc::ECONNREFUSED) => {}
                _ => return Err(BAD),
            }
            self.stat(name, true)?;
        }
        if unsafe { libc::unlinkat(self.directory.as_raw_fd(), name.as_ptr(), 0) } != 0 {
            return Err(BAD);
        }
        Ok(())
    }
    fn action(&self, name: &CStr, op: i32) -> Result<(), Fault> {
        match op {
            1 => self.stat(name, true),
            2 => {
                self.stat(name, false)?;
                if unsafe {
                    libc::fchmodat(
                        self.directory.as_raw_fd(),
                        name.as_ptr(),
                        0o600,
                        libc::AT_SYMLINK_NOFOLLOW,
                    )
                } != 0
                {
                    return Err(BAD);
                }
                self.stat(name, true)
            }
            3 => self.remove(name, false),
            4 => self.remove(name, true),
            5 => {
                self.remove(c"m", true)?;
                self.remove(c"s", true)?;
                for entry in self.path.read_dir().map_err(|_| BAD)? {
                    if entry.map_err(|_| BAD)?.file_name() != "identity.json" {
                        return Ok(());
                    }
                }
                self.verify().map_err(|_| BAD)?;
                if unsafe {
                    libc::unlinkat(self.directory.as_raw_fd(), c"identity.json".as_ptr(), 0)
                } != 0
                {
                    return Err(BAD);
                }
                fs::remove_dir(&self.path).map_err(|_| BAD)
            }
            _ => Err(BAD),
        }
    }
    pub(super) fn connect(&self, management_socket: bool) -> Result<UnixStream, Error> {
        let path = self.path.join(if management_socket { "m" } else { "s" });
        let socket = fs::symlink_metadata(&path).map_err(|_| UNAVAILABLE)?;
        if !socket.file_type().is_socket()
            || socket.uid() != self.uid
            || socket.mode() & 0o7777 != 0o600
        {
            return Err(UNAVAILABLE);
        }
        let address = socket2::SockAddr::unix(&path).map_err(|_| UNAVAILABLE)?;
        let fd = socket2::Socket::new(socket2::Domain::UNIX, socket2::Type::STREAM, None)
            .map_err(|_| UNAVAILABLE)?;
        fd.connect_timeout(&address, Duration::from_secs(1))
            .map_err(|_| UNAVAILABLE)?;
        self.verify()?;
        if !same_file(
            &socket,
            &fs::symlink_metadata(&path).map_err(|_| UNAVAILABLE)?,
        ) {
            return Err(UNAVAILABLE);
        }
        Ok(UnixStream::from(std::os::fd::OwnedFd::from(fd)))
    }
}

impl SocketDir {
    pub(crate) fn prepare(id: &Identity) -> Result<Self, Error> {
        Self::open(&id.digest, id, true).map_err(|_| BAD_STATE)
    }
    pub(crate) fn clear(id: &Identity) -> Result<(), Error> {
        match Self::open(&id.digest, id, false) {
            Err(Fault::Missing) => Ok(()),
            Err(_) => Err(BAD_STATE),
            Ok(d) => d.action(c"s", 5).map_err(Self::fault),
        }
    }
    fn fault(f: Fault) -> Error {
        match f {
            Fault::Conflict => CONFLICT,
            _ => BAD_STATE,
        }
    }
    pub(crate) fn remove_stale(&self) -> Result<(), Error> {
        self.remove(c"m", true)
            .and_then(|()| self.remove(c"s", true))
            .map_err(Self::fault)
    }
    pub(crate) fn listen(&self, management: bool) -> Result<Listener<'_>, Error> {
        let name = if management { c"m" } else { c"s" };
        if !matches!(self.stat(name, true), Err(Fault::Missing)) {
            return Err(CONFLICT);
        }
        let socket = std::os::unix::net::UnixListener::bind(self.path.join(name.to_str().unwrap()))
            .map_err(|_| UNAVAILABLE)?;
        self.action(name, 2).map_err(Self::fault)?;
        socket.set_nonblocking(true).map_err(|_| UNAVAILABLE)?;
        Ok(Listener {
            socket,
            dir: self,
            name,
        })
    }
}
pub(crate) struct Listener<'a> {
    pub socket: std::os::unix::net::UnixListener,
    dir: &'a SocketDir,
    name: &'static CStr,
}
impl Drop for Listener<'_> {
    fn drop(&mut self) {
        let _ = self.dir.remove(self.name, false);
    }
}
