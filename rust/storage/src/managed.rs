//! Descriptor-relative operations on the installation's fixed file inventory.
use crate::{Error, OWNERSHIP, STALE, files::Store};
use std::{
    ffi::CString,
    fs::File,
    io::{Read, Write},
    os::fd::AsRawFd,
};

#[cfg(target_os = "macos")]
const SERVICE: &str = "service.plist";
#[cfg(target_os = "macos")]
const SERVICE_TMP: &str = "service.plist.tmp";
#[cfg(target_os = "linux")]
const SERVICE: &str = "service.unit.json";
#[cfg(target_os = "linux")]
const SERVICE_TMP: &str = "service.unit.json.tmp";

pub(crate) const OWNED: &[&str] = &[
    "data-mate.db",
    "data-mate.db-journal",
    "installation.json",
    "installation.json.tmp",
    "lifecycle.lock",
    "state-gate.lock",
    "state.lock",
    "known_hosts",
    "known_hosts.tmp",
    "service.json",
    "service.json.tmp",
    SERVICE,
    SERVICE_TMP,
    "registrations.json",
    "registrations.json.tmp",
    "purge.json",
    "purge.json.tmp",
    "autostart.json",
    "autostart.json.tmp",
    "autostart.notice",
    "autostart.notice.tmp",
];
pub const MISSING: Error = Error::failure("installation file is absent");
const LIMIT: Error = Error::failure("persisted document exceeds limit");
const SYNC: Error = Error::failure("cannot sync publication directory");

#[derive(Clone, Copy)]
#[repr(i32)]
pub(crate) enum Point {
    BeforeFileSync = 0,
    AfterFileSync,
    BeforeRename,
    AfterRename,
    BeforeDirectorySync,
    AfterDirectorySync,
    BeforeUnlink,
    AfterUnlink,
}

fn owned(name: &str) -> Result<CString, Error> {
    if !OWNED.contains(&name) {
        return Err(OWNERSHIP);
    }
    CString::new(name).map_err(|_| OWNERSHIP)
}

impl Store<'_> {
    pub(crate) fn read_owned(&self, name: &str, limit: usize) -> Result<Vec<u8>, Error> {
        owned(name)?;
        let file = self.private(name)?.ok_or(MISSING)?;
        if file.metadata().map_err(|_| OWNERSHIP)?.len() > limit as u64 {
            return Err(LIMIT);
        }
        let mut bytes = Vec::new();
        (&file)
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| OWNERSHIP)?;
        if bytes.len() > limit {
            return Err(LIMIT);
        }
        self.check_name(name, &file)?;
        Ok(bytes)
    }

    fn unlink_owned(&self, name: &str, source: &File) -> Result<(), Error> {
        let c = owned(name)?;
        self.check_directory()?;
        self.check_name(name, source)?;
        if unsafe { libc::unlinkat(self.dir.as_raw_fd(), c.as_ptr(), 0) } != 0 {
            return Err(Error::failure("cannot remove owned document"));
        }
        Ok(())
    }

    pub(crate) fn remove_owned(
        &self,
        name: &str,
        mut point: impl FnMut(Point) -> Result<(), Error>,
    ) -> Result<(), Error> {
        owned(name)?;
        let Some(file) = self.private(name)? else {
            return Ok(());
        };
        point(Point::BeforeUnlink)?;
        self.unlink_owned(name, &file)?;
        point(Point::AfterUnlink)?;
        point(Point::BeforeDirectorySync)?;
        self.dir.sync_all().map_err(|_| SYNC)?;
        point(Point::AfterDirectorySync)
    }

    pub(crate) fn replace_owned(
        &self,
        name: &str,
        bytes: &[u8],
        mut point: impl FnMut(Point) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let dest = owned(name)?;
        let tmp = format!("{name}.tmp");
        let sibling = owned(&tmp)?;
        self.private(name)?;
        if let Some(previous) = self.private(&tmp)? {
            self.unlink_owned(&tmp, &previous)?
        }
        let mut file = self
            .private_flags(&tmp, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)?
            .ok_or(OWNERSHIP)?;
        let result = (|| {
            file.write_all(bytes)
                .map_err(|_| Error::failure("cannot write publication file"))?;
            point(Point::BeforeFileSync)?;
            file.sync_all()
                .map_err(|_| Error::failure("cannot sync publication file"))?;
            point(Point::AfterFileSync)?;
            point(Point::BeforeRename)?;
            self.check_directory()?;
            self.private(name)?;
            self.check_name(&tmp, &file)?;
            let dir = self.dir.as_raw_fd();
            if unsafe { libc::renameat(dir, sibling.as_ptr(), dir, dest.as_ptr()) } != 0 {
                return Err(Error::failure("cannot publish document"));
            }
            point(Point::AfterRename)?;
            point(Point::BeforeDirectorySync)?;
            self.dir.sync_all().map_err(|_| SYNC)?;
            point(Point::AfterDirectorySync)
        })();
        if result.is_err() {
            let _ = self.unlink_owned(&tmp, &file);
        }
        result
    }
}

pub(crate) fn lifecycle_record(name: &str) -> bool {
    matches!(
        name,
        "service.json" | "registrations.json" | "autostart.json" | "autostart.notice"
    ) || name == SERVICE
}

pub(crate) fn wait_lock(
    file: &File,
    exclusive: bool,
    mut wait: impl FnMut() -> Result<(), Error>,
) -> Result<(), Error> {
    let op = if exclusive {
        libc::LOCK_EX
    } else {
        libc::LOCK_SH
    };
    loop {
        if unsafe { libc::flock(file.as_raw_fd(), op | libc::LOCK_NB) } == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if !matches!(
            err.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
        ) {
            return Err(STALE);
        }
        wait()?;
    }
}
