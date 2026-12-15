//! One service per account. Lifecycle changes hold the selected installation's lease.
mod daemon;
mod database;
mod lifecycle;
use crate::{
    client::{self, Build, Record},
    launcher,
};
pub use daemon::serve;
use data_mate_storage::{Identity, Lifecycle, Root};
pub use database::Database;
pub use lifecycle::{
    clear_runtime_locked, ensure_locked, ensure_management, inspect, stop, stop_locked,
};
use serde::Serialize;
use std::{
    fmt,
    os::fd::{AsRawFd, BorrowedFd},
    path::{Path, PathBuf},
    time::Duration,
};

#[cfg(target_os = "macos")]
const DEFINITION: &str = "service.plist";
#[cfg(target_os = "linux")]
const DEFINITION: &str = "service.unit.json";
#[derive(Debug, Clone, Serialize)]
pub struct Owner {
    pub environment: String,
    pub root: PathBuf,
    pub installation: String,
    pub executable: PathBuf,
    pub stop_command: String,
}
#[derive(Clone, Debug)]
pub enum Error {
    State,
    Unavailable,
    Conflict,
    Restart,
    Startup,
    Cancelled,
    Storage(data_mate_storage::Error),
    Owner(Owner),
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::State => "invalid or unsafe installation/service state",
            Self::Unavailable => "service unavailable; run mcp start",
            Self::Conflict => "service identity conflict; owned state was preserved",
            Self::Restart => "service build or protocol changed; run mcp stop then mcp start",
            Self::Startup => {
                "service failed readiness; check profiles and OS credential store access"
            }
            Self::Cancelled => "cancelled",
            Self::Storage(e) => e.message,
            Self::Owner(o) => {
                return write!(
                    f,
                    "service is owned by {} at {}; stop it explicitly: {}",
                    o.environment,
                    data_mate_storage::quoted(&o.root.to_string_lossy()),
                    o.stop_command
                );
            }
        })
    }
}
impl std::error::Error for Error {}
impl From<data_mate_storage::Error> for Error {
    fn from(e: data_mate_storage::Error) -> Self {
        if e == data_mate_storage::CANCELLED {
            Self::Cancelled
        } else {
            Self::Storage(e)
        }
    }
}
impl From<launcher::Error> for Error {
    fn from(e: launcher::Error) -> Self {
        match e {
            launcher::Error::Unavailable => Self::Unavailable,
            launcher::Error::Conflict => Self::Conflict,
            launcher::Error::Startup => Self::Startup,
        }
    }
}
impl From<client::Error> for Error {
    fn from(e: client::Error) -> Self {
        match e {
            client::Error::Cancelled => Self::Cancelled,
            client::Error::Conflict => Self::Conflict,
            client::Error::Unavailable => Self::Unavailable,
            client::Error::Restart => Self::Restart,
            client::Error::State => Self::State,
        }
    }
}
impl Error {
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::State => 2,
            Self::Cancelled => 130,
            Self::Storage(e) => e.code,
            _ => 1,
        }
    }
}
pub type Result<T> = std::result::Result<T, Error>;
#[derive(Clone, Debug)]
pub struct Status {
    pub state: String,
    pub mcp_enabled: bool,
    pub keyset_state: String,
    pub blocking_owner: Option<Owner>,
}
fn status(state: &str) -> Status {
    Status {
        state: state.into(),
        mcp_enabled: false,
        keyset_state: "absent".into(),
        blocking_owner: None,
    }
}
impl From<client::Hello> for Status {
    fn from(h: client::Hello) -> Self {
        Self {
            state: h.state,
            keyset_state: h.keyset_state,
            mcp_enabled: h.mcp_enabled,
            blocking_owner: None,
        }
    }
}
fn identity(root: &Root, id: &Identity) -> client::Identity {
    client::Identity {
        installation: id.installation_id.clone(),
        root: root.path.to_string_lossy().into_owned(),
        digest: root.digest.clone(),
        environment: id
            .environment
            .clone()
            .unwrap_or_else(|| "development".into()),
    }
}
fn record(root: &Root, id: &Identity, bytes: &[u8]) -> Result<Record> {
    if bytes.len() > 4096 || crate::json::validate(bytes, 64).is_err() {
        return Err(Error::State);
    }
    let r: Record = serde_json::from_slice(bytes).map_err(|_| Error::State)?;
    if r.protocol != 3
        || r.identity != identity(root, id)
        || r.pid < 0
        || !client::canonical_uuid(&r.nonce)
        || Some(&r.executable) != id.executable.as_ref()
        || r.build.version.is_empty()
        || r.build.revision.is_empty()
        || r.build.fingerprint.len() != 64
    {
        return Err(Error::State);
    }
    Ok(r)
}
impl Record {
    fn args(&self) -> Vec<String> {
        let mut args = vec![
            self.executable.to_string_lossy().into_owned(),
            "__service".into(),
            "--instance".into(),
            self.nonce.clone(),
        ];
        if self.identity.environment == "development" {
            args.extend(["--root".into(), self.identity.root.clone()]);
        }
        args
    }
    fn matches(&self, job: &launcher::Job) -> bool {
        job.present
            && job.path == Path::new(&self.identity.root).join(DEFINITION)
            && job.args == self.args()
    }
    fn save(&self, lease: &Lifecycle<'_, '_>) -> Result<()> {
        lease.replace("service.json", data_mate_storage::go_json(self)?.as_bytes())?;
        Ok(())
    }
}
fn job(root: &Root, cancel: BorrowedFd<'_>) -> Result<launcher::Job> {
    Ok(launcher::action("inspect", root, &[], cancel)?)
}
fn check_path(root: &Root) -> bool {
    !root
        .path
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .any(|b| matches!(b, 0 | b'\r' | b'\n' | b'\t'))
}
pub(crate) fn wait(cancel: BorrowedFd<'_>, delay: Duration) -> Result<()> {
    let mut fd = libc::pollfd {
        fd: cancel.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        match unsafe { libc::poll(&mut fd, 1, delay.as_millis().min(i32::MAX as u128) as i32) } {
            0 => return Ok(()),
            n if n > 0 => return Err(Error::Cancelled),
            _ if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => {
                continue;
            }
            _ => return Err(Error::Unavailable),
        }
    }
}
