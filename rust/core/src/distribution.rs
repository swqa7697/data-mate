//! Distribution publication under the installation lock and the service lifecycle lease.
use crate::{distribution_lock, installation, release};
use serde::Deserialize;
use std::{
    ffi::OsStr,
    fs::{self, DirBuilder},
    io,
    os::unix::{ffi::OsStrExt, fs::DirBuilderExt},
    path::{Path, PathBuf},
};

#[derive(Clone, Copy)]
#[repr(u32)]
enum Effect {
    Receipt,
    CheckCommand,
    CheckIdentity,
    Wait,
    BeforePublish,
    Publish,
    ReceiptAfterPublish,
    Shell,
    CleanLegacy,
    CleanupResources,
    SaveRetained,
}
#[derive(Deserialize)]
struct Receipt {
    release: String,
    purging: bool,
    exists: bool,
}
trait Operations {
    fn call(&mut self, which: Effect, arg: &[u8]) -> Result<Vec<u8>, Failure>;
    fn receipt(&mut self) -> Result<Receipt, Failure> {
        serde_json::from_slice(&self.call(Effect::Receipt, &[])?).map_err(|_| Failure::Conflict)
    }
    fn lock(&mut self, root: &Path) -> Result<(fs::File, fs::File), Failure> {
        distribution_lock::open(root, OsStr::new("distribution.lock"), || {
            self.call(Effect::Wait, &[]).is_ok()
        })
        .map_err(|status| match status {
            -1 => Failure::Conflict,
            -2 => Failure::Stale,
            libc::ECANCELED => Failure::Adapter,
            e => Failure::Io(e),
        })
    }
    fn preflight(&mut self, version: &[u8]) -> Result<(), Failure> {
        let r = self.receipt()?;
        if r.purging {
            return Err(Failure::Purging);
        }
        if !release::accepts_release(version, r.release.as_bytes()) {
            return Err(Failure::Release);
        }
        self.call(Effect::CheckCommand, &[])?;
        Ok(())
    }
}
enum Failure {
    Adapter,
    Conflict,
    Purging,
    Release,
    Stale,
    Io(i32),
    Directory(PathBuf, i32),
}
fn errno(e: io::Error) -> i32 {
    e.raw_os_error().unwrap_or(libc::EIO)
}
struct Stage(PathBuf);
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
fn install(paths: &[&Path], version: &[u8], effects: &mut impl Operations) -> Result<(), Failure> {
    let &[root, binary, command, candidate] = paths else {
        return Err(Failure::Conflict);
    };
    let bin_dir = binary.parent().ok_or(Failure::Conflict)?;
    let command_dir = command.parent().ok_or(Failure::Conflict)?;
    effects.preflight(version)?;
    for path in [root, bin_dir, command_dir] {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
            .map_err(|e| Failure::Directory(path.to_owned(), errno(e)))?;
    }
    let _lock = effects.lock(root)?;
    // Waiters must re-read the receipt before publishing into this installation.
    effects.preflight(version)?;
    effects.call(Effect::CheckIdentity, &[])?;
    let stage = Stage(installation::stage(candidate, bin_dir, 0o700).map_err(|e| {
        if e.raw_os_error() == Some(libc::EFBIG) {
            Failure::Release
        } else {
            Failure::Io(errno(e))
        }
    })?);
    effects.call(Effect::BeforePublish, &[])?;
    effects.call(Effect::Publish, stage.0.as_os_str().as_bytes())?;
    effects.call(Effect::ReceiptAfterPublish, &[])?;
    effects.call(Effect::CheckCommand, &[])?;
    installation::link(binary, command).map_err(|e| Failure::Io(errno(e)))?;
    effects.call(Effect::Shell, &[])?;
    Ok(())
}

fn uninstall(paths: &[&Path], purge: bool, effects: &mut impl Operations) -> Result<(), Failure> {
    let &[root, _, _, _] = paths else {
        return Err(Failure::Conflict);
    };
    if fs::symlink_metadata(root).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        if !effects.receipt()?.exists {
            return Ok(());
        }
        if !purge {
            return Err(Failure::Purging);
        }
        effects.call(Effect::CleanLegacy, &[])?;
        return Ok(());
    }
    let _lock = effects.lock(root)?;
    if effects.receipt()?.purging && !purge {
        return Err(Failure::Purging);
    }
    effects.call(Effect::CleanupResources, &[])?;
    if !purge {
        effects.call(Effect::SaveRetained, &[])?;
        return Ok(());
    }
    // The service and keyset cleanup succeeds before ownership records are removed.
    for name in ["distribution.json", "distribution.lock"] {
        installation::remove_file(&root.join(name)).map_err(|e| Failure::Io(errno(e)))?;
    }
    installation::remove_empty(root).map_err(|e| Failure::Io(errno(e)))?;
    Ok(())
}

mod lifecycle;
pub use lifecycle::{install_binary, uninstall_owned};
mod shell;
pub use shell::login_shell;
mod engine;
pub use data_mate_vault::provider::{Error as KeyError, Native as KeyProvider};
pub use engine::Engine;
