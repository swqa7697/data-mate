use crate::{agent, autostart::lifecycle, service};
use data_mate_storage::{FILE_MISSING, Lifecycle, Root};
use data_mate_vault::provider::{Operation, Provider};
use std::{os::fd::BorrowedFd, path::Path};

fn stop(root: &Root, lease: &Lifecycle, cancel: BorrowedFd<'_>) -> Result<(), String> {
    match lease.read("service.json", 4096) {
        Ok(_) => service::stop_locked(root, lease, cancel).map_err(|e| e.to_string()),
        Err(FILE_MISSING) => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}
pub fn install_binary(root: &Root, path: &Path, cancel: BorrowedFd<'_>) -> Result<bool, String> {
    let installation = root.initialize(Some(cancel)).map_err(|e| e.to_string())?;
    let mut lease = installation
        .lifecycle(Some(cancel))
        .map_err(|e| e.to_string())?;
    if root.is_production() {
        stop(root, &lease, cancel)?;
        lifecycle::suppress(root, &lease, Some(cancel))
            .map_err(|_| "cannot verify login configuration")?;
    }
    let exe = path
        .canonicalize()
        .map_err(|_| "cannot resolve build output")?;
    if root
        .executable()
        .parent()
        .and_then(|p| p.canonicalize().ok())
        .as_deref()
        != exe.parent()
    {
        return Err("build output must be an installation sibling".into());
    }
    let name = exe
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("cannot locate build output")?;
    lease
        .install_binary(name, Some(cancel))
        .map_err(|e| e.to_string())?;
    if lease.identity().pending {
        lease
            .set_pending(false, Some(cancel))
            .map_err(|e| e.to_string())?;
    }
    Ok(!root.is_production() && lease.read("service.json", 4096).is_ok())
}
pub fn uninstall_owned(
    root: &Root,
    purge: bool,
    keys: &impl Provider,
    cancel: BorrowedFd<'_>,
    files: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let installation = match root.installation(true) {
        Ok(i) => i,
        Err(FILE_MISSING) => {
            if !root
                .remaining_owned()
                .map_err(|e| e.to_string())?
                .is_empty()
            {
                return Err(
                    "installation cleanup incomplete at missing installation identity".into(),
                );
            }
            return files();
        }
        Err(e) => return Err(e.to_string()),
    };
    let mut lease = installation
        .lifecycle(Some(cancel))
        .map_err(|e| e.to_string())?;
    if lease.identity().purging && !purge {
        return Err("installation purge is pending".into());
    }
    let account = lease.identity().key_account.clone();
    if purge
        && lease
            .cleanup(Some(cancel))
            .and_then(|s| s.has_keyset())
            .map_err(|e| e.to_string())?
    {
        keys.access(&account, Operation::PrepareDelete)
            .map_err(|e| e.to_string())?;
    }
    if root.is_production() {
        lifecycle::disable(root, &lease)
            .map_err(|_| "installation cleanup incomplete at login registration")?;
    }
    stop(root, &lease, cancel)?;
    service::clear_runtime_locked(root, &lease).map_err(|e| e.to_string())?;
    agent::remove_owned(root, &lease, Some(cancel))
        .map_err(|_| "installation cleanup incomplete at agent registrations")?;
    #[cfg(target_os = "macos")]
    let definition = "service.plist";
    #[cfg(target_os = "linux")]
    let definition = "service.unit.json";
    for record in [
        "registrations.json.tmp",
        "registrations.json",
        "service.json.tmp",
        &format!("{definition}.tmp"),
        definition,
    ] {
        lease.remove(record).map_err(|e| e.to_string())?;
    }
    files()?;
    if lease.identity().pending {
        lease
            .set_pending(false, Some(cancel))
            .map_err(|e| e.to_string())?;
    }
    let mut state = lease.cleanup(Some(cancel)).map_err(|e| e.to_string())?;
    if purge {
        let has_key = state.has_keyset().map_err(|e| e.to_string())?;
        state.begin_purge().map_err(|e| e.to_string())?;
        if has_key {
            keys.access(&account, Operation::Delete)
                .map_err(|e| e.to_string())?;
        }
        state.finish_purge().map_err(|e| e.to_string())
    } else {
        state.remove_binary().map_err(|e| e.to_string())
    }
}
