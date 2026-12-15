//! Login receipts and their transitions under the installation lifecycle lease.
use super::{Error as TaskError, Registration};
use data_mate_storage::{FILE_MISSING, Identity, Lifecycle, Root};
use serde::{Deserialize, Serialize};
use std::{
    os::fd::{AsRawFd, BorrowedFd},
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const RECORD: &str = "autostart.json";
const NOTICE: &str = "autostart.notice";
const MANAGER_TIMEOUT: Duration = Duration::from_secs(3);
#[derive(Debug)]
pub enum Error {
    Task(TaskError),
    Agent(crate::agent::Error),
    Storage(data_mate_storage::Error),
    State,
    Pending,
    Failure(Failure),
}
impl From<TaskError> for Error {
    fn from(e: TaskError) -> Self {
        Self::Task(e)
    }
}
impl From<data_mate_storage::Error> for Error {
    fn from(e: data_mate_storage::Error) -> Self {
        Self::Storage(e)
    }
}
pub type Result<T> = std::result::Result<T, Error>;
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Failure {
    Locked,
    Denied,
    Credentials,
    Owner,
    Session,
    Startup,
}
impl Failure {
    fn reason(self) -> &'static str {
        match self {
            Self::Locked => {
                "The credential store is locked. Run data-mate mcp start in a terminal to unlock it."
            }
            Self::Denied => {
                "Credential access requires authorization. Run data-mate mcp start in a terminal."
            }
            Self::Credentials => {
                "The saved credentials could not be loaded. Run data-mate mcp start for the recovery instructions."
            }
            Self::Owner => {
                "Another Data Mate installation owns the service. Run data-mate mcp status to see its location and stop command."
            }
            Self::Session => {
                "The user service manager is unavailable. Check your login session and run data-mate mcp start."
            }
            Self::Startup => {
                "The service could not enable MCP. Run data-mate mcp status and then data-mate mcp start."
            }
        }
    }
}
#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Disabled,
    Unknown,
    Waiting,
    Stopped,
    Recovered,
    Starting,
    Succeeded,
    Failed,
}
#[derive(Debug, Serialize)]
pub struct Status {
    pub enabled: bool,
    pub result: Outcome,
    #[serde(skip_serializing_if = "str::is_empty")]
    pub reason: &'static str,
}
impl Status {
    fn inactive(result: Outcome, reason: &'static str) -> Self {
        Self {
            enabled: false,
            result,
            reason,
        }
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u8,
    installation: String,
    directory: PathBuf,
    session: String,
    result: Outcome,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    attempt: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    deadline: i64,
    #[serde(
        default,
        deserialize_with = "failure_value",
        skip_serializing_if = "Option::is_none"
    )]
    failure: Option<Failure>,
}
fn failure_value<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<Failure>, D::Error> {
    Failure::deserialize(d).map(Some)
}
fn is_zero(n: &i64) -> bool {
    *n == 0
}
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
fn fd(cancel: Option<BorrowedFd<'_>>) -> i32 {
    cancel.map_or(-1, |fd| fd.as_raw_fd())
}
fn production(root: &Root) -> bool {
    root.executable() == root.path.join("bin/data-mate")
}
fn record(
    raw: std::result::Result<Vec<u8>, data_mate_storage::Error>,
    id: &Identity,
) -> Result<Option<Record>> {
    let raw = match raw {
        Err(FILE_MISSING) => return Ok(None),
        r => r?,
    };
    crate::json::validate(&raw, 64).map_err(|_| Error::State)?;
    let r: Record = serde_json::from_slice(&raw).map_err(|_| Error::State)?;
    let dir = r.directory.to_str().ok_or(Error::State)?;
    if r.version != 1
        || r.installation != id.installation_id
        || !r.directory.is_absolute()
        || dir.contains("//")
        || dir.split('/').any(|s| matches!(s, "." | ".."))
        || (dir.len() > 1 && dir.ends_with('/'))
        || r.session.len() > 256
        || r.session.contains(['\0', '\r', '\n'])
        || matches!(r.result, Outcome::Disabled | Outcome::Unknown)
        || (r.result == Outcome::Starting) != (r.deadline > 0)
        || (r.result == Outcome::Failed) != r.failure.is_some()
    {
        return Err(Error::State);
    }
    if matches!(
        r.result,
        Outcome::Starting | Outcome::Succeeded | Outcome::Failed
    ) {
        if !crate::client::canonical_uuid(&r.attempt) {
            return Err(Error::State);
        }
    } else if !r.attempt.is_empty() {
        return Err(Error::State);
    }
    Ok(Some(r))
}
impl Record {
    fn save(&mut self, lease: &Lifecycle<'_, '_>) -> Result<()> {
        if self.result != Outcome::Starting {
            self.deadline = 0;
        }
        lease.replace(RECORD, &serde_json::to_vec(self).map_err(|_| Error::State)?)?;
        if matches!(self.result, Outcome::Starting | Outcome::Failed) {
            lease.replace(NOTICE, format!("{}\n", self.attempt).as_bytes())?
        } else {
            lease.remove(NOTICE)?;
        }
        Ok(())
    }
    fn status(&self) -> Status {
        if self.result == Outcome::Starting && now() >= self.deadline {
            return Status {
                enabled: true,
                result: Outcome::Failed,
                reason: "The login task did not finish. Run data-mate mcp start in a terminal.",
            };
        }
        Status {
            enabled: true,
            result: self.result,
            reason: self.failure.map_or("", Failure::reason),
        }
    }
    fn transition(&mut self, result: Outcome) {
        self.result = result;
        self.attempt.clear();
        self.failure = None;
    }
    fn fail(&mut self, lease: &Lifecycle<'_, '_>, e: Error) -> Result<()> {
        self.result = Outcome::Failed;
        self.failure = Some(match &e {
            Error::Failure(f) => *f,
            Error::Task(TaskError::Unavailable) => Failure::Session,
            _ => Failure::Startup,
        });
        self.save(lease)?;
        Err(e)
    }
}
fn read(lease: &Lifecycle<'_, '_>) -> Result<Option<Record>> {
    record(lease.read(RECORD, 16384), lease.identity())
}
fn snapshot(root: &Root, cancel: Option<BorrowedFd<'_>>) -> Result<Option<(Record, Identity)>> {
    if !production(root) {
        return Ok(None);
    }
    let install = match root.installation(false) {
        Err(FILE_MISSING) => return Ok(None),
        r => r?,
    };
    let lease = install.read_lease(cancel)?;
    Ok(record(lease.read(RECORD, 16384), lease.identity())?.map(|r| (r, lease.identity().clone())))
}
pub fn status(root: &Root, cancel: Option<BorrowedFd<'_>>) -> (Status, Option<Error>) {
    let (r, id) = match snapshot(root, cancel) {
        Ok(Some(v)) => v,
        Ok(None) => return (Status::inactive(Outcome::Disabled, ""), None),
        Err(e) => return (Status::inactive(Outcome::Unknown, ""), Some(e)),
    };
    match Registration::new(root).and_then(|reg|reg.enabled(&id,&r.directory,fd(cancel),MANAGER_TIMEOUT)){
        Ok(true)=>(r.status(),None),
        Ok(false)=>(Status::inactive(Outcome::Disabled,"Login registration is inactive. Run data-mate mcp autostart enable to restore it."),None),
        Err(e)=>(Status::inactive(Outcome::Unknown,r.failure.map_or("Cannot verify the login task. Check its registration with data-mate mcp status.",Failure::reason)),Some(e.into()))
    }
}
/// Disable registration without opening an agent configuration or creating an installation.
pub fn disable_configured(root: &Root, cancel: Option<BorrowedFd<'_>>) -> Result<Status> {
    Registration::new(root)?;
    let install = match root.installation(false) {
        Err(FILE_MISSING) => return Ok(Status::inactive(Outcome::Disabled, "")),
        r => r?,
    };
    let lease = install.lifecycle(cancel)?;
    if lease.identity().purging || lease.identity().pending {
        return Err(Error::State);
    }
    disable(root, &lease)?;
    Ok(Status::inactive(Outcome::Disabled, ""))
}
pub fn configure(
    root: &Root,
    enable: bool,
    cancel: Option<BorrowedFd<'_>>,
    ensure_agents: impl FnOnce(&Lifecycle<'_, '_>) -> Result<()>,
) -> Result<Status> {
    if !enable {
        return disable_configured(root, cancel);
    }
    let reg = Registration::new(root)?;
    let install = root.installation(false)?;
    let lease = install.lifecycle(cancel)?;
    let id = lease.identity();
    if id.purging || id.pending || id.executable.is_none() {
        return Err(Error::State);
    }
    let existing = read(&lease)?;
    let new = existing.is_none();
    let mut r = match existing {
        Some(r) => r,
        None => Record {
            version: 1,
            installation: id.installation_id.clone(),
            directory: reg.directory(fd(cancel), MANAGER_TIMEOUT)?,
            session: String::new(),
            result: Outcome::Waiting,
            attempt: String::new(),
            deadline: 0,
            failure: None,
        },
    };
    let enabled = reg.enabled(id, &r.directory, fd(cancel), MANAGER_TIMEOUT)?;
    ensure_agents(&lease)?;
    if !enabled || new {
        r.session = reg.session(fd(cancel), MANAGER_TIMEOUT)?;
        r.transition(Outcome::Waiting);
        r.save(&lease)?;
    }
    reg.enable(id, &r.directory, fd(cancel), MANAGER_TIMEOUT)?;
    Ok(r.status())
}
pub fn disable(root: &Root, lease: &Lifecycle<'_, '_>) -> Result<()> {
    if let Some(r) = read(lease)? {
        Registration::new(root)?.disable(lease.identity(), &r.directory)?;
    }
    for name in ["autostart.notice.tmp", NOTICE, "autostart.json.tmp", RECORD] {
        lease.remove(name)?;
    }
    Ok(())
}
pub fn suppress(
    root: &Root,
    lease: &Lifecycle<'_, '_>,
    cancel: Option<BorrowedFd<'_>>,
) -> Result<()> {
    if !production(root) {
        return Ok(());
    }
    let mut r = match read(lease) {
        Ok(Some(r)) => r,
        Ok(None) | Err(Error::State) => return Ok(()),
        Err(e) => return Err(e),
    };
    let session = Registration::new(root)?.session(fd(cancel), MANAGER_TIMEOUT);
    if let Ok(v) = &session {
        r.session = v.clone();
    }
    r.transition(Outcome::Stopped);
    r.save(lease)?;
    session.map(|_| ()).map_err(Into::into)
}
pub fn publish(
    lease: &Lifecycle<'_, '_>,
    attempt: &str,
    enable: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let id = lease.identity();
    if id.purging || id.pending {
        return Err(Error::State);
    }
    if id.environment.as_deref() != Some("production") {
        return if attempt.is_empty() {
            enable()
        } else {
            Err(Error::State)
        };
    }
    let mut r = match read(lease) {
        Ok(r) => r,
        Err(_) if attempt.is_empty() => return enable(),
        Err(e) => return Err(e),
    };
    if !attempt.is_empty()
        && r.as_ref()
            .is_none_or(|r| r.attempt != attempt || r.status().result != Outcome::Starting)
    {
        return Err(data_mate_storage::STALE.into());
    }
    enable()?;
    if let Some(r) = r.as_mut() {
        if !attempt.is_empty() {
            r.result = Outcome::Succeeded;
        } else if matches!(
            r.result,
            Outcome::Waiting | Outcome::Succeeded | Outcome::Recovered
        ) {
            return Ok(());
        } else {
            r.transition(Outcome::Recovered);
        }
        r.save(lease)?;
    }
    Ok(())
}
pub fn notice(root: &Root, cancel: Option<BorrowedFd<'_>>) -> Result<Option<String>> {
    let Some((r, id)) = snapshot(root, cancel)? else {
        return Ok(None);
    };
    if !matches!(r.result, Outcome::Failed | Outcome::Starting) {
        return Ok(None);
    }
    let reg = Registration::new(root)?;
    if matches!(
        reg.enabled(&id, &r.directory, fd(cancel), Duration::from_millis(250)),
        Ok(false)
    ) {
        return Ok(None);
    }
    if !r.session.is_empty() && reg.session(fd(cancel), Duration::from_millis(250))? != r.session {
        return Ok(None);
    }
    let status = r.status();
    if status.result == Outcome::Starting {
        return Err(Error::Pending);
    }
    Ok(Some(format!(
        "{} [Data Mate] MCP autostart failed. {}",
        r.attempt, status.reason
    )))
}
pub fn run(
    root: &Root,
    installation: &str,
    cancel: Option<BorrowedFd<'_>>,
    deadline: i64,
    ensure_locked: impl FnOnce(&Lifecycle<'_, '_>) -> Result<()>,
    enable: impl FnOnce(&str) -> Result<()>,
) -> Result<()> {
    let reg = Registration::new(root)?;
    if !crate::client::canonical_uuid(installation) {
        return Err(Error::State);
    }
    let store = match root.installation(false) {
        Err(FILE_MISSING) => return Ok(()),
        r => r?,
    };
    let lease = store.lifecycle(cancel)?;
    let Some(mut r) = read(&lease)? else {
        return Ok(());
    };
    if r.installation != installation {
        return Ok(());
    }
    if lease.identity().purging || lease.identity().pending {
        return Err(Error::State);
    }
    let session = reg.session(fd(cancel), MANAGER_TIMEOUT);
    if session
        .as_ref()
        .is_ok_and(|s| !s.is_empty() && *s == r.session)
    {
        return Ok(());
    }
    let enabled = reg.enabled(lease.identity(), &r.directory, fd(cancel), MANAGER_TIMEOUT);
    if matches!(enabled, Ok(false)) {
        return Ok(());
    }
    r.session = session.unwrap_or_default();
    r.attempt = data_mate_storage::new_id();
    r.result = Outcome::Starting;
    r.failure = None;
    r.deadline = deadline + 1;
    r.save(&lease)?;
    let ensure = if r.session.is_empty() {
        Err(Error::Failure(Failure::Session))
    } else {
        enabled
            .map_err(Into::into)
            .and_then(|_| ensure_locked(&lease))
    };
    if let Err(e) = ensure {
        return r.fail(&lease, e);
    }
    drop(lease);
    let Err(cause) = enable(&r.attempt) else {
        return Ok(());
    };
    with_deadline(Duration::from_secs(5), |fd| {
        let lease = store.lifecycle(Some(fd))?;
        if let Some(mut current) = read(&lease)?
            && current.attempt == r.attempt
            && current.result == Outcome::Starting
        {
            return current.fail(&lease, cause);
        }
        Ok(())
    })
}

pub fn with_deadline<T>(
    timeout: Duration,
    work: impl FnOnce(BorrowedFd<'_>) -> Result<T>,
) -> Result<T> {
    with_cancellation(None, timeout, work)
}
pub fn with_cancellation<T>(
    cancel: Option<BorrowedFd<'_>>,
    timeout: Duration,
    work: impl FnOnce(BorrowedFd<'_>) -> Result<T>,
) -> Result<T> {
    use std::os::fd::AsFd;
    use std::time::Instant;
    let (reader, writer) = std::io::pipe().map_err(TaskError::Io)?;
    let (done, stop) = std::io::pipe().map_err(TaskError::Io)?;
    std::thread::scope(|scope| {
        let timer = std::thread::Builder::new()
            .spawn_scoped(scope, move || {
                let mut polls = [
                    libc::pollfd {
                        fd: done.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: fd(cancel),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                let end = Instant::now() + timeout;
                loop {
                    let left = end
                        .saturating_duration_since(Instant::now())
                        .as_millis()
                        .min(i32::MAX as u128) as i32;
                    let n = unsafe { libc::poll(polls.as_mut_ptr(), 2, left) };
                    if n >= 0
                        || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
                    {
                        break;
                    }
                }
                drop(writer);
                polls[1].revents != 0
            })
            .map_err(TaskError::Io)?;
        let result = work(reader.as_fd());
        drop(stop);
        if timer.join().map_err(|_| Error::State)? {
            return Err(data_mate_storage::CANCELLED.into());
        }
        result
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn login_attempts_bind_the_session_and_require_the_current_receipt() {
        let (_tmp, root, id) = super::super::tests::fixture();
        std::fs::write(
            root.path.join("installation.json"),
            serde_json::to_vec(&id).unwrap(),
        )
        .unwrap();
        let store = root.installation(false).unwrap();
        let enable = || configure(&root, true, None, |_| Ok(())).unwrap();
        let disable = || configure(&root, false, None, |_| Ok(())).unwrap();
        let expect = |result| {
            let (s, e) = status(&root, None);
            assert!(e.is_none());
            assert_eq!(s.result, result);
        };
        let done = Cell::new(false);
        let activate = |attempt: &str| {
            publish(&store.lifecycle(None)?, attempt, || {
                done.set(true);
                Ok(())
            })
        };
        let run_login = || {
            run(
                &root,
                &id.installation_id,
                None,
                now() + 30,
                |_| Ok(()),
                activate,
            )
        };
        super::super::tests::session("configuration");
        enable();
        enable();
        run_login().unwrap();
        expect(Outcome::Waiting);
        assert!(!done.get());
        super::super::tests::session("locked");
        let error = run(
            &root,
            &id.installation_id,
            None,
            now() + 30,
            |_| Err(Error::Failure(Failure::Locked)),
            activate,
        );
        assert!(matches!(error, Err(Error::Failure(Failure::Locked))));
        expect(Outcome::Failed);
        assert!(
            notice(&root, None)
                .unwrap()
                .unwrap()
                .contains("data-mate mcp start")
        );
        activate("").unwrap();
        expect(Outcome::Recovered);
        assert!(notice(&root, None).unwrap().is_none());
        suppress(&root, &store.lifecycle(None).unwrap(), None).unwrap();
        run_login().unwrap();
        expect(Outcome::Stopped);
        super::super::tests::session("available");
        run_login().unwrap();
        expect(Outcome::Succeeded);
        disable();
        disable();
        expect(Outcome::Disabled);
        enable();
        super::super::tests::session("pending");
        run(
            &root,
            &id.installation_id,
            None,
            now() + 30,
            |_| Ok(()),
            |attempt| {
                assert!(matches!(notice(&root, None), Err(Error::Pending)));
                {
                    let lease = store.lifecycle(None)?;
                    let mut r = read(&lease)?.unwrap();
                    r.deadline = 1;
                    r.save(&lease)?;
                }
                assert!(notice(&root, None)?.unwrap().starts_with(attempt));
                assert!(matches!(
                    activate(attempt),
                    Err(Error::Storage(data_mate_storage::STALE))
                ));
                disable();
                assert!(matches!(
                    activate(attempt),
                    Err(Error::Storage(data_mate_storage::STALE))
                ));
                Err(Error::Failure(Failure::Startup))
            },
        )
        .unwrap();
        expect(Outcome::Disabled);
        enable();
        super::super::tests::session("upgrade before queued login");
        suppress(&root, &store.lifecycle(None).unwrap(), None).unwrap();
        run_login().unwrap();
        expect(Outcome::Stopped);
        disable();
        run_login().unwrap();
        expect(Outcome::Disabled);
    }
}
