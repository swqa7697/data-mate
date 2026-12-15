//! Installation-bound login task registration. Callers hold the lifecycle lease.
#[cfg(target_os = "macos")]
mod darwin;
#[cfg(target_os = "macos")]
use darwin as platform;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as platform;
pub mod lifecycle;
use data_mate_storage::{Identity, Root};
use serde::Serialize;
use std::{
    fs,
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, symlink},
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Debug)]
pub enum Error {
    Conflict,
    Unavailable,
    Io(io::Error),
}
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Serialize)]
pub struct Task {
    pub path: PathBuf,
    pub link: Option<PathBuf>,
    pub definition: String,
}
pub struct Registration<'a> {
    root: &'a Root,
    home: &'a Path,
}
impl<'a> Registration<'a> {
    pub fn new(root: &'a Root) -> Result<Self> {
        let home = root.path.ancestors().nth(3).ok_or(Error::Conflict)?;
        let raw = root.path.to_str().ok_or(Error::Conflict)?;
        if raw.contains("//")
            || raw.contains(['\0', '\r', '\n', '\t'])
            || raw.split('/').any(|s| matches!(s, "." | ".."))
            || raw.ends_with('/')
            || !root.path.is_absolute()
            || root.path != home.join(".local/share/data-mate")
            || root.executable() != root.path.join("bin/data-mate")
        {
            return Err(Error::Conflict);
        }
        Ok(Self { root, home })
    }
    pub fn directory(&self, cancel: i32, timeout: Duration) -> Result<PathBuf> {
        #[cfg(test)]
        if tests::session_override().is_some() {
            #[cfg(target_os = "macos")]
            return Ok(self.home.join("Library/LaunchAgents"));
            #[cfg(target_os = "linux")]
            return Ok(self.home.join(".config/systemd/user"));
        }
        platform::directory(self.home, cancel, timeout)
    }
    pub fn session(&self, cancel: i32, timeout: Duration) -> Result<String> {
        #[cfg(test)]
        if let Some(session) = tests::session_override() {
            return Ok(session);
        }
        platform::session(cancel, timeout)
    }
    pub fn task(&self, id: &Identity, dir: &Path) -> Result<Task> {
        let exe = self.root.executable();
        if id.environment.as_deref() != Some("production")
            || id.root_digest != self.root.digest
            || !crate::client::canonical_uuid(&id.installation_id)
            || id.executable.as_ref().is_some_and(|path| path != &exe)
            || !platform::valid_directory(self.home, dir)
        {
            return Err(Error::Conflict);
        }
        platform::task(dir, &exe, &id.installation_id)
    }
    pub fn enabled(
        &self,
        id: &Identity,
        dir: &Path,
        cancel: i32,
        timeout: Duration,
    ) -> Result<bool> {
        let task = self.task(id, dir)?;
        if !task.complete()? {
            return Ok(false);
        }
        self.check(&task, cancel, timeout)?;
        Ok(true)
    }
    fn check(&self, task: &Task, cancel: i32, timeout: Duration) -> Result<()> {
        #[cfg(test)]
        if tests::session_override().is_some() {
            return Ok(());
        }
        platform::check(self.home, task, cancel, timeout)
    }
    pub fn enable(&self, id: &Identity, dir: &Path, cancel: i32, timeout: Duration) -> Result<()> {
        if id.purging || id.pending || id.executable.is_none() {
            return Err(Error::Conflict);
        }
        let task = self.task(id, dir)?;
        let state = task.inspect()?;
        self.check(&task, cancel, timeout)?;
        task.publish(state)
    }
    pub fn disable(&self, id: &Identity, dir: &Path) -> Result<()> {
        self.task(id, dir)?.remove()
    }
}
fn mkdir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}
impl Task {
    fn present(&self) -> Result<bool> {
        let file = match fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&self.path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) if e.raw_os_error() == Some(libc::ELOOP) => return Err(Error::Conflict),
            Err(e) => return Err(e.into()),
        };
        let m = file.metadata()?;
        if !m.is_file() || m.uid() != unsafe { libc::geteuid() } {
            return Err(Error::Conflict);
        }
        let mut raw = Vec::new();
        file.take(self.definition.len() as u64 + 1)
            .read_to_end(&mut raw)?;
        if raw != self.definition.as_bytes() {
            return Err(Error::Conflict);
        }
        Ok(true)
    }
    fn inspect(&self) -> Result<(bool, bool)> {
        let present = self.present()?;
        let Some(link) = &self.link else {
            return Ok((present, false));
        };
        let target = match fs::read_link(link) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((present, false)),
            Err(_) => return Err(Error::Conflict),
        };
        if !present
            || target.file_name() != self.path.file_name()
            || fs::canonicalize(link).map_err(|_| Error::Conflict)?
                != fs::canonicalize(&self.path).map_err(|_| Error::Conflict)?
        {
            return Err(Error::Conflict);
        }
        Ok((true, true))
    }
    fn complete(&self) -> Result<bool> {
        let (present, linked) = self.inspect()?;
        Ok(present && (self.link.is_none() || linked))
    }
    fn publish(&self, (present, linked): (bool, bool)) -> Result<()> {
        if !present {
            let parent = self.path.parent().ok_or(Error::Conflict)?;
            mkdir(parent)?;
            let mut temp = tempfile::Builder::new()
                .prefix(".data-mate-")
                .tempfile_in(parent)?;
            temp.write_all(self.definition.as_bytes())?;
            let tmp = crate::installation::close_and_sync(temp)?;
            fs::hard_link(&tmp, &self.path)?;
        }
        if !linked && let Some(link) = &self.link {
            mkdir(link.parent().ok_or(Error::Conflict)?)?;
            symlink(&self.path, link)?;
        }
        Ok(())
    }
    fn remove(&self) -> Result<()> {
        let (present, linked) = self.inspect()?;
        if linked {
            fs::remove_file(self.link.as_ref().unwrap())?;
        }
        if present {
            fs::remove_file(&self.path)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
