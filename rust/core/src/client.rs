//! Client side of the authenticated service socket protocol.
use std::os::fd::BorrowedFd;
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, RawFd},
        unix::{
            fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
            net::UnixStream,
        },
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Unavailable = 1,
    Conflict,
    Restart,
    State,
    Cancelled,
}
const UNAVAILABLE: Error = Error::Unavailable;
const CONFLICT: Error = Error::Conflict;
const RESTART: Error = Error::Restart;
const BAD_STATE: Error = Error::State;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Serialize, Deserialize, PartialEq, Eq, Clone)]
#[serde(deny_unknown_fields)]
pub struct Build {
    pub(crate) version: String,
    pub(crate) revision: String,
    pub(crate) fingerprint: String,
}

#[derive(Serialize, Deserialize, PartialEq, Eq, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct Identity {
    pub(crate) installation: String,
    pub(crate) root: String,
    pub(crate) digest: String,
    pub(crate) environment: String,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    pub(crate) protocol: u32,
    pub(crate) identity: Identity,
    pub(crate) build: Build,
    pub(crate) nonce: String,
    pub(crate) pid: i32,
    pub(crate) executable: PathBuf,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hello {
    pub(crate) protocol: i32,
    pub(crate) purpose: String,
    pub(crate) identity: Identity,
    pub(crate) build: Build,
    pub(crate) pid: i32,
    pub(crate) nonce: String,
    #[serde(default)]
    pub(crate) state: String,
    #[serde(default)]
    pub(crate) error: String,
    #[serde(default)]
    pub(crate) mcp_enabled: bool,
    #[serde(default)]
    pub(crate) keyset_state: String,
}

pub(crate) fn file_hash(exe: &Path) -> Result<String, Error> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(exe)
        .map_err(|_| BAD_STATE)?;
    if !file.metadata().map_err(|_| BAD_STATE)?.is_file() {
        return Err(BAD_STATE);
    }
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash).map_err(|_| BAD_STATE)?;
    Ok(format!("{:x}", hash.finalize()))
}
impl Build {
    pub fn current(exe: &Path, version: &str, revision: &str) -> Result<Self, Error> {
        Ok(Self {
            version: version.to_owned(),
            revision: revision.to_owned(),
            fingerprint: file_hash(&exe.canonicalize().map_err(|_| BAD_STATE)?)?,
        })
    }
}

pub(crate) mod runtime;
use runtime::SocketDir;

#[cfg(target_os = "linux")]
fn peer_pid(fd: RawFd, uid: u32) -> Result<i32, Error> {
    let mut c = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut size = size_of_val(&c) as libc::socklen_t;
    // SAFETY: c and size describe a writable ucred.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut c).cast(),
            &mut size,
        )
    };
    if rc == 0 && size as usize == size_of_val(&c) && c.uid == uid && c.pid > 0 {
        Ok(c.pid)
    } else {
        Err(CONFLICT)
    }
}
#[cfg(target_os = "macos")]
fn peer_pid(fd: RawFd, uid: u32) -> Result<i32, Error> {
    let (mut owner, mut group, mut pid) = (0, 0, 0_i32);
    let mut size = size_of_val(&pid) as libc::socklen_t;
    // SAFETY: fd belongs to the connected socket and all output pointers are live.
    let ok = unsafe {
        libc::getpeereid(fd, &mut owner, &mut group) == 0
            && libc::getsockopt(
                fd,
                libc::SOL_LOCAL,
                libc::LOCAL_PEERPID,
                (&raw mut pid).cast(),
                &mut size,
            ) == 0
    };
    if ok && size as usize == size_of_val(&pid) && owner == uid && pid > 0 {
        Ok(pid)
    } else {
        Err(CONFLICT)
    }
}

fn wait_for(
    socket: &UnixStream,
    wake: BorrowedFd<'_>,
    deadline: Instant,
    events: libc::c_short,
) -> Result<(), Error> {
    let mut fds = [
        libc::pollfd {
            fd: wake.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: socket.as_raw_fd(),
            events,
            revents: 0,
        },
    ];
    loop {
        let left = deadline
            .checked_duration_since(Instant::now())
            .ok_or(UNAVAILABLE)?;
        // SAFETY: both descriptors and the poll array remain live during poll.
        let n = unsafe {
            libc::poll(
                fds.as_mut_ptr(),
                2,
                (left.as_millis() + 1).min(i32::MAX as u128) as i32,
            )
        };
        if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        if n <= 0 {
            return Err(UNAVAILABLE);
        }
        if fds[0].revents != 0 {
            return Err(Error::Cancelled);
        }
        return Ok(());
    }
}
fn read_before(
    socket: &mut UnixStream,
    mut buf: &mut [u8],
    wake: BorrowedFd<'_>,
    deadline: Instant,
) -> Result<(), Error> {
    while !buf.is_empty() {
        wait_for(socket, wake, deadline, libc::POLLIN)?;
        match socket.read(buf) {
            Ok(0) => return Err(UNAVAILABLE),
            Ok(n) => buf = &mut buf[n..],
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) =>
            {
                continue;
            }
            Err(_) => return Err(UNAVAILABLE),
        }
    }
    Ok(())
}

pub fn connect(
    record: &[u8],
    digest: &str,
    build: Build,
    purpose: &str,
    wake: BorrowedFd<'_>,
    timeout: Duration,
) -> Result<(UnixStream, Hello), Error> {
    if !matches!(purpose, "management" | "probe" | "session") || record.len() > 4096 {
        return Err(BAD_STATE);
    }
    crate::json::validate(record, 64).map_err(|_| UNAVAILABLE)?;
    let record: Record = serde_json::from_slice(record).map_err(|_| UNAVAILABLE)?;
    if record.protocol != 3
        || record.pid < 0
        || record.executable.as_os_str().is_empty()
        || record.build.fingerprint.len() != 64
        || record.build.version.is_empty()
        || record.build.revision.is_empty()
        || !canonical_uuid(&record.nonce)
    {
        return Err(UNAVAILABLE);
    }
    let dir = SocketDir::open_client(digest, &record.identity)?;
    let mut socket = dir.connect(purpose != "session")?;
    let pid = peer_pid(socket.as_raw_fd(), dir.uid)?;
    let hello = Hello {
        protocol: 3,
        purpose: purpose.into(),
        identity: record.identity,
        build,
        pid: std::process::id() as i32,
        nonce: record.nonce,
        state: String::new(),
        error: String::new(),
        mcp_enabled: false,
        keyset_state: String::new(),
    };
    let msg = serde_json::to_vec(&hello).map_err(|_| BAD_STATE)?;
    if msg.len() > 4096 {
        return Err(BAD_STATE);
    }
    let deadline = Instant::now() + timeout.min(Duration::from_secs(10));
    socket.set_nonblocking(true).map_err(|_| UNAVAILABLE)?;
    let mut packet = (msg.len() as u32).to_be_bytes().to_vec();
    packet.extend(msg);
    let mut buf = &packet[..];
    while !buf.is_empty() {
        wait_for(&socket, wake, deadline, libc::POLLOUT)?;
        match socket.write(buf) {
            Ok(0) => return Err(UNAVAILABLE),
            Ok(n) => buf = &buf[n..],
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) =>
            {
                continue;
            }
            Err(_) => return Err(UNAVAILABLE),
        }
    }
    let mut size = [0; 4];
    read_before(&mut socket, &mut size, wake, deadline)?;
    let size = u32::from_be_bytes(size) as usize;
    if !(1..=4096).contains(&size) {
        return Err(CONFLICT);
    }
    let mut raw = vec![0; size];
    read_before(&mut socket, &mut raw, wake, deadline)?;
    crate::json::validate(&raw, 64).map_err(|_| CONFLICT)?;
    let reply: Hello = serde_json::from_slice(&raw).map_err(|_| CONFLICT)?;
    if reply.identity != hello.identity
        || reply.nonce != hello.nonce
        || reply.pid != pid
        || (record.pid != 0 && pid != record.pid)
        || reply.purpose != hello.purpose
    {
        return Err(CONFLICT);
    }
    if reply.protocol != 3 || reply.build != hello.build || reply.error == "restart" {
        return Err(RESTART);
    }
    if purpose == "management" && !executable_peer(pid, &reply.build.fingerprint) {
        return Err(CONFLICT);
    }
    if !reply.error.is_empty() {
        return Err(UNAVAILABLE);
    }
    socket.set_nonblocking(false).map_err(|_| UNAVAILABLE)?;
    Ok((socket, reply))
}

pub fn canonical_uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_digit() || (b'a'..=b'f').contains(&b)
            }
        })
}

#[cfg(target_os = "linux")]
pub(crate) fn executable_peer(pid: i32, expected: &str) -> bool {
    let Ok(file) = File::open(format!("/proc/{pid}/exe")) else {
        return false;
    };
    if !file
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= 256 << 20)
    {
        return false;
    }
    let mut hash = Sha256::new();
    io::copy(&mut file.take((256 << 20) + 1), &mut hash).is_ok_and(|n| n <= 256 << 20)
        && format!("{:x}", hash.finalize()) == expected
}
#[cfg(target_os = "macos")]
pub(crate) fn executable_peer(pid: i32, expected: &str) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let mut buf = [0u8; 4096];
    // SAFETY: proc_pidpath writes at most the size given and terminates the path.
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    n > 0
        && std::ffi::CStr::from_bytes_until_nul(&buf)
            .ok()
            .and_then(|s| file_hash(Path::new(std::ffi::OsStr::from_bytes(s.to_bytes()))).ok())
            .as_deref()
            == Some(expected)
}

/// Authenticate an incoming socket before accepting service or MCP requests.
pub(crate) fn accept_hello(
    mut socket: &UnixStream,
    record: &Record,
    management: bool,
    cancel: BorrowedFd<'_>,
    status: impl FnOnce() -> (String, String, bool),
) -> Result<String, Error> {
    let deadline = Instant::now() + Duration::from_secs(10);
    socket.set_nonblocking(true).map_err(|_| UNAVAILABLE)?;
    let pid = peer_pid(socket.as_raw_fd(), unsafe { libc::geteuid() })?;
    let mut len = [0; 4];
    // Duplicating the socket keeps ownership with the caller after the handshake.
    let mut input = socket.try_clone().map_err(|_| UNAVAILABLE)?;
    read_before(&mut input, &mut len, cancel, deadline)?;
    let n = u32::from_be_bytes(len) as usize;
    if !(1..=4096).contains(&n) {
        return Err(CONFLICT);
    }
    let mut bytes = vec![0; n];
    read_before(&mut input, &mut bytes, cancel, deadline)?;
    if crate::json::validate(&bytes, 64).is_err() {
        return Err(CONFLICT);
    }
    let req: Hello = serde_json::from_slice(&bytes).map_err(|_| CONFLICT)?;
    let valid = if management {
        matches!(req.purpose.as_str(), "management" | "probe")
    } else {
        req.purpose == "session"
    };
    if !valid
        || req.identity != record.identity
        || req.nonce != record.nonce
        || req.pid != pid
        || !req.state.is_empty()
        || !req.error.is_empty()
        || req.mcp_enabled
        || !req.keyset_state.is_empty()
    {
        return Err(CONFLICT);
    }
    let restart = req.protocol != 3 || req.build != record.build;
    if !restart && req.purpose == "management" && !executable_peer(pid, &record.build.fingerprint) {
        return Err(CONFLICT);
    }
    let (state, keyset_state, mcp_enabled) = if restart {
        ("starting".to_owned(), String::new(), false)
    } else {
        status()
    };
    let reply = Hello {
        protocol: 3,
        purpose: req.purpose.clone(),
        identity: record.identity.clone(),
        build: record.build.clone(),
        pid: std::process::id() as i32,
        nonce: record.nonce.clone(),
        state,
        keyset_state,
        mcp_enabled,
        error: if restart {
            "restart".into()
        } else {
            String::new()
        },
    };
    let raw = serde_json::to_vec(&reply).map_err(|_| BAD_STATE)?;
    if raw.len() > 4096 {
        return Err(BAD_STATE);
    }
    let mut bytes = (raw.len() as u32).to_be_bytes().to_vec();
    bytes.extend(raw);
    let mut left = bytes.as_slice();
    while !left.is_empty() {
        wait_for(socket, cancel, deadline, libc::POLLOUT)?;
        match socket.write(left) {
            Ok(0) => return Err(UNAVAILABLE),
            Ok(n) => left = &left[n..],
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) =>
            {
                continue;
            }
            Err(_) => return Err(UNAVAILABLE),
        }
    }
    if restart {
        return Err(RESTART);
    }
    socket.set_nonblocking(false).map_err(|_| UNAVAILABLE)?;
    Ok(req.purpose)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::fd::AsFd, thread};
    #[test]
    fn authenticated_socket_rejects_stale_builds_and_preserves_foreign_runtime_state() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().to_string_lossy().into_owned();
        let id = Identity {
            installation: data_mate_storage::new_id(),
            root: path.clone(),
            digest: format!("{:x}", Sha256::digest(path.as_bytes())),
            environment: "development".into(),
        };
        let exe = std::env::current_exe().unwrap();
        let build = Build::current(&exe, "1", "test").unwrap();
        let record = Record {
            protocol: 3,
            identity: id.clone(),
            build: build.clone(),
            nonce: data_mate_storage::new_id(),
            pid: std::process::id() as i32,
            executable: exe,
        };
        let raw = serde_json::to_vec(&record).unwrap();
        let dir = SocketDir::prepare(&id).unwrap();
        let (cancel, _hold) = std::io::pipe().unwrap();
        let listener = dir.listen(true).unwrap();
        listener.socket.set_nonblocking(false).unwrap();
        let mut stale = build.clone();
        stale.revision = "previous".into();
        for (candidate, expected) in [(build, None), (stale, Some(RESTART))] {
            thread::scope(|scope| {
                let s = scope.spawn(|| {
                    let (stream, _) = listener.socket.accept().unwrap();
                    accept_hello(&stream, &record, true, cancel.as_fd(), || {
                        ("running".into(), "absent".into(), false)
                    })
                });
                let result = connect(
                    &raw,
                    &id.digest,
                    candidate,
                    "management",
                    cancel.as_fd(),
                    Duration::from_secs(10),
                );
                assert_eq!(result.err(), expected);
                assert_eq!(s.join().unwrap().err(), expected);
            });
        }
        let mut foreign = id.clone();
        foreign.installation = data_mate_storage::new_id();
        assert!(SocketDir::clear(&foreign).is_err());
        drop(listener);
        drop(dir);
        SocketDir::clear(&id).unwrap();
    }
}
