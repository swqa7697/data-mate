//! Publish a bounded configuration edit in the directory of the client file.
use super::{Check, MAX, config_source};
use std::{
    fs::{self, DirBuilder, File},
    io::Write,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::Path,
};
use tempfile::NamedTempFile;

pub(super) fn edit_config(path: &Path, edit: impl FnOnce(&str) -> Check<String>) -> Check<()> {
    let parent = path.parent().ok_or(())?;
    let before = config_source(path)?;
    let original = before.as_ref().map(|s| s.text.as_str());
    let updated = edit(original.unwrap_or(""))?;
    if updated.len() > MAX {
        return Err(());
    }
    if original == Some(&updated) {
        return Ok(());
    }
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .map_err(|_| ())?;
    let mut tmp = NamedTempFile::new_in(parent).map_err(|_| ())?;
    tmp.write_all(updated.as_bytes()).map_err(|_| ())?;
    if let Some(source) = &before {
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(source.mode))
            .map_err(|_| ())?;
    }
    tmp.as_file().sync_all().map_err(|_| ())?;
    if before.is_some() {
        // The installation lease serializes Data Mate. Detect external edits before replacement.
        if config_source(path)? != before {
            return Err(());
        }
        tmp.persist(path).map_err(|_| ())?;
    } else {
        tmp.persist_noclobber(path).map_err(|_| ())?;
    }
    File::open(parent)
        .and_then(|f| f.sync_all())
        .map_err(|_| ())
}
