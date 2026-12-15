//! Bounded input for private credential patches.
use super::{CliError, Flags, invalid, options::set};
use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::{self, Read},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::Path,
};
use zeroize::{Zeroize, Zeroizing};
pub(super) const LIMIT: usize = 128 << 10;
pub(super) type Patch = BTreeMap<String, String>;

pub(super) fn read_file(
    path: &Path,
    limit: usize,
    open_error: &str,
    size_error: &str,
) -> Result<Zeroizing<Vec<u8>>, CliError> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| invalid(open_error))?;
    let info = file.metadata().map_err(|_| invalid(size_error))?;
    if !info.is_file() || info.len() > limit as u64 {
        return Err(invalid(size_error));
    }
    let mut bytes = Zeroizing::new(Vec::new());
    file.take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid(open_error))?;
    if bytes.len() > limit {
        return Err(invalid(size_error));
    }
    Ok(bytes)
}

fn input(limit: usize) -> Result<Zeroizing<Vec<u8>>, CliError> {
    let signals = crate::service_client::Signals::new()?;
    let mut data = Zeroizing::new(Vec::new());
    let mut buf = Zeroizing::new([0u8; 8192]);
    let mut stdin = io::stdin().lock();
    loop {
        let mut fds = [
            libc::pollfd {
                fd: 0,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: signals.fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(invalid("cannot read credential input"));
        }
        if fds[1].revents != 0 {
            return Err(super::cancelled());
        }
        let n = stdin
            .read(&mut buf[..])
            .map_err(|_| invalid("cannot read credential input"))?;
        if n == 0 {
            return Ok(data);
        }
        if data.len() + n > limit {
            return Err(invalid("credential input exceeds its byte limit"));
        }
        data.extend_from_slice(&buf[..n]);
    }
}
pub(super) fn key_file(path: &Path) -> Result<String, CliError> {
    let bytes = read_file(
        path,
        LIMIT,
        "cannot read SSH key file",
        "SSH key must be a bounded regular file",
    )?;
    if bytes.is_empty() {
        return Err(invalid("cannot read SSH key file"));
    }
    std::str::from_utf8(&bytes)
        .map(str::to_owned)
        .map_err(|_| invalid("credential exceeds its UTF-8 byte limit"))
}
pub(super) fn read(f: &Flags) -> Result<Patch, CliError> {
    let mut p = Patch::new();
    if set(f, "password-stdin") {
        let mut data = input(LIMIT + 2)?;
        if data.ends_with(b"\n") {
            data.pop();
            if data.ends_with(b"\r") {
                data.pop();
            }
        }
        let value = std::str::from_utf8(&data)
            .ok()
            .filter(|s| s.len() <= LIMIT && !s.contains(['\r', '\n']))
            .ok_or_else(|| invalid("password input must contain one bounded UTF-8 line"))?;
        p.insert("password".into(), value.into());
    }
    if set(f, "credentials-stdin") {
        let data = input(4 * LIMIT * 6 + 128)?;
        data_mate_core::json::validate(&data, 64)
            .map_err(|_| invalid("invalid credential JSON"))?;
        p = serde_json::from_slice(&data).map_err(|_| invalid("invalid credential JSON"))?;
        if p.iter().any(|(k, v)| {
            !matches!(
                k.as_str(),
                "password" | "ssh_password" | "proxy_password" | "ssh_key_passphrase"
            ) || v.len() > LIMIT
        }) {
            return Err(invalid("invalid credential JSON"));
        }
    }
    for (flag, key) in [
        ("passwordless", "password"),
        ("clear-password", "password"),
        ("clear-ssh-password", "ssh_password"),
        ("clear-ssh-key-passphrase", "ssh_key_passphrase"),
        ("clear-proxy-password", "proxy_password"),
    ] {
        if set(f, flag) && p.insert(key.into(), String::new()).is_some() {
            return Err(invalid("credential input conflicts with an explicit clear"));
        }
    }
    if let Some(path) = f.get("ssh-key-file") {
        p.insert("ssh_private_key".into(), key_file(Path::new(path))?);
        p.insert("ssh_password".into(), String::new());
    }
    Ok(p)
}

pub(super) fn clear_value(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::String(s) => s.zeroize(),
        serde_json::Value::Array(values) => values.iter_mut().for_each(clear_value),
        serde_json::Value::Object(values) => values.values_mut().for_each(clear_value),
        _ => (),
    }
}
