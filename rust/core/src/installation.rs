//! Atomic publication and signature checks for production installations.
#[cfg(target_os = "linux")]
use rsa::{Pkcs1v15Sign, RsaPublicKey, pkcs8::DecodePublicKey, traits::PublicKeyParts};
#[cfg(target_os = "linux")]
use sha2::{Digest, Sha256};
#[cfg(target_os = "linux")]
use std::ffi::OsString;
use std::fs::{File, Permissions};
use std::io::{self, Read, Write};
use std::os::fd::IntoRawFd;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use tempfile::{Builder, NamedTempFile, TempPath};

pub(crate) const MAX_BINARY: u64 = 256 << 20;

fn temp(dir: &Path) -> io::Result<NamedTempFile> {
    Builder::new().prefix(".data-mate.").tempfile_in(dir)
}

pub(crate) fn close_and_sync(f: NamedTempFile) -> io::Result<TempPath> {
    let (file, path) = f.into_parts();
    file.sync_all()?;
    // Consume the descriptor once. Report deferred filesystem errors before publication.
    if unsafe { libc::close(file.into_raw_fd()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(path)
}

pub(crate) fn publish(path: &Path, data: &[u8], mode: u32) -> io::Result<()> {
    let mut f = temp(
        path.parent()
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EINVAL))?,
    )?;
    f.as_file().set_permissions(Permissions::from_mode(mode))?;
    f.write_all(data)?;
    close_and_sync(f)?.persist(path)?;
    Ok(())
}
pub(crate) fn stage(source: &Path, dir: &Path, mode: u32) -> io::Result<PathBuf> {
    let source = File::open(source)?;
    let mut out = temp(dir)?;
    if io::copy(&mut source.take(MAX_BINARY + 1), &mut out)? > MAX_BINARY {
        return Err(io::Error::from_raw_os_error(libc::EFBIG));
    }
    out.as_file()
        .set_permissions(Permissions::from_mode(mode))?;
    close_and_sync(out)?.keep().map_err(|e| e.error)
}
pub(crate) fn link(target: &Path, path: &Path) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::from_raw_os_error(libc::EINVAL))?;
    // Create the link at a fresh name without unlinking any preexisting file.
    Builder::new()
        .prefix(".data-mate.")
        .make_in(dir, |p| symlink(target, p))?
        .into_temp_path()
        .persist(path)?;
    Ok(())
}
#[cfg(target_os = "linux")]
fn hash(path: &Path) -> io::Result<(u64, Sha256)> {
    let mut hash = Sha256::new();
    let n = io::copy(&mut File::open(path)?.take(MAX_BINARY + 1), &mut hash)?;
    if n > MAX_BINARY {
        return Err(io::Error::from_raw_os_error(libc::EFBIG));
    }
    Ok((n, hash))
}

#[cfg(target_os = "linux")]
pub(crate) fn signature(path: &Path, public: &[u8]) -> bool {
    let result = (|| -> Option<()> {
        let pem = std::str::from_utf8(public).ok()?;
        let key = RsaPublicKey::from_public_key_pem(pem).ok()?;
        if key.n().bits() != 3072 {
            return None;
        }
        let mut sig = Vec::new();
        let mut sigpath = OsString::from(path);
        sigpath.push(".sig");
        File::open(sigpath)
            .ok()?
            .take(4097)
            .read_to_end(&mut sig)
            .ok()?;
        if sig.len() != key.size() {
            return None;
        }
        let (n, hash) = hash(path).ok()?;
        if n == 0 {
            return None;
        }
        key.verify(Pkcs1v15Sign::new::<Sha256>(), &hash.finalize(), &sig)
            .ok()
    })();
    result.is_some()
}

pub(crate) fn remove_file(path: &Path) -> io::Result<Vec<u8>> {
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
        return Err(io::Error::from_raw_os_error(libc::EISDIR));
    }
    match std::fs::remove_file(path) {
        Ok(()) => Ok(vec![]),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e),
    }
}
pub(crate) fn remove_empty(path: &Path) -> io::Result<Vec<u8>> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_symlink() => Ok(vec![]),
        Ok(m) if m.is_dir() => match std::fs::remove_dir(path) {
            Ok(()) => Ok(vec![]),
            Err(e)
                if matches!(
                    e.raw_os_error(),
                    Some(libc::ENOENT | libc::EEXIST | libc::ENOTEMPTY)
                ) =>
            {
                Ok(vec![])
            }
            Err(e) => Err(e),
        },
        Ok(_) => remove_file(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e),
    }
}

fn find(data: &[u8], needle: &[u8]) -> Option<usize> {
    data.windows(needle.len()).position(|w| w == needle)
}
pub(crate) fn replace_block(text: &[u8], block: &[u8]) -> Option<Vec<u8>> {
    const OPEN: &[u8] = b"# >>> Data Mate";
    const CLOSE: &[u8] = b"# <<< Data Mate";
    const FIRST: &[u8] = b"# >>> Data Mate >>>\n";
    const LAST: &[u8] = b"# <<< Data Mate <<<\n";
    let mut out = Vec::new();
    match (find(text, OPEN), find(text, CLOSE)) {
        (None, None) => {
            out.extend_from_slice(text);
            if !block.is_empty() && !text.is_empty() && !text.ends_with(b"\n") {
                out.push(b'\n');
            }
            out.extend_from_slice(block);
        }
        (Some(start), Some(end))
            if start < end
                && (start == 0 || text[start - 1] == b'\n')
                && text[end - 1] == b'\n'
                && text[start..].starts_with(FIRST)
                && text[end..].starts_with(LAST)
                && find(&text[start + OPEN.len()..], OPEN).is_none()
                && find(&text[end + CLOSE.len()..], CLOSE).is_none() =>
        {
            out.extend_from_slice(&text[..start]);
            out.extend_from_slice(block);
            out.extend_from_slice(&text[end + LAST.len()..]);
        }
        _ => return None,
    }
    Some(out)
}
