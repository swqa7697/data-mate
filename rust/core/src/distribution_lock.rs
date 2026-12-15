//! The distribution lease binds open descriptors to the current installation path.
use std::ffi::{CString, OsStr};
use std::fs::{self, File};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

const CONFLICT: i32 = -1;
const STALE: i32 = -2;
fn errno(e: io::Error) -> i32 {
    e.raw_os_error().unwrap_or(libc::EIO)
}
fn same_file(file: &File, metadata: io::Result<fs::Metadata>) -> bool {
    let Ok(open) = file.metadata() else {
        return false;
    };
    metadata.is_ok_and(|named| open.dev() == named.dev() && open.ino() == named.ino())
}

pub(crate) fn open(
    path: &Path,
    name: &OsStr,
    mut wait: impl FnMut() -> bool,
) -> Result<(File, File), i32> {
    let dir = File::open(path).map_err(errno)?;
    let name_c = CString::new(name.as_bytes()).map_err(|_| libc::EINVAL)?;
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name_c.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            0o600 as libc::c_uint,
        )
    };
    if fd < 0 {
        return Err(errno(io::Error::last_os_error()));
    }
    let file = unsafe { File::from_raw_fd(fd) };
    let m = file.metadata().map_err(errno)?;
    if !m.is_file()
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o7777 != 0o600
        || m.nlink() != 1
    {
        return Err(CONFLICT);
    }
    loop {
        if unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            break;
        }
        let e = errno(io::Error::last_os_error());
        if e == libc::EINTR {
            continue;
        }
        if e != libc::EWOULDBLOCK {
            return Err(e);
        }
        if !wait() {
            return Err(libc::ECANCELED);
        }
    }
    if !same_file(&dir, fs::metadata(path))
        || !same_file(&file, fs::symlink_metadata(path.join(name)))
    {
        return Err(STALE);
    }
    Ok((dir, file))
}
