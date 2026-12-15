//! Hermes stores local MCP servers in the active profile's config.yaml.
use super::{Check, State, read_config, snapshot};
use serde_json::{Value, json};
use std::{
    env,
    ffi::OsStr,
    path::{Component, Path, PathBuf},
    process::Command,
    time::Duration,
};

fn is_named_profile(dir: &Path) -> bool {
    dir.parent().and_then(Path::file_name) == Some(OsStr::new("profiles"))
}

pub(super) fn path(home: &Path) -> Option<PathBuf> {
    let dir = match env::var_os("HERMES_HOME").filter(|s| !s.is_empty()) {
        Some(dir) => {
            let dir = dir.to_str()?.trim();
            // Hermes expands variables in this setting. An unresolved spelling
            // cannot identify the same file for passive checks and cleanup.
            if dir.contains('$') {
                return None;
            }
            if let Some(relative) = dir.strip_prefix("~/") {
                home.join(relative)
            } else {
                PathBuf::from(dir)
            }
        }
        None => {
            let suffix = env::var("HERMES_DATA_DIR_SUFFIX").unwrap_or_default();
            if suffix.contains('/') {
                return None;
            }
            home.join(format!(".hermes{suffix}"))
        }
    };
    if !dir.is_absolute() || dir.components().any(|p| p == Component::ParentDir) {
        return None;
    }
    if is_named_profile(&dir) {
        return Some(dir.join("config.yaml"));
    }
    let marker = read_config(&dir.join("active_profile")).ok()?;
    let active = marker
        .as_deref()
        .unwrap_or("")
        .trim_start_matches('\u{feff}')
        .trim();
    if active.is_empty() || active == "default" {
        return Some(dir.join("config.yaml"));
    }
    if active.len() > 64
        || !active.starts_with(|c: char| c.is_ascii_alphanumeric())
        || !active
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
    {
        return None;
    }
    let profile = dir.join("profiles").join(active.to_ascii_lowercase());
    profile.is_dir().then(|| profile.join("config.yaml"))
}

pub(super) fn desired(exe: &Path, args: &[String]) -> Value {
    json!({"command":exe,"args":args})
}

fn enabled(value: Option<&Value>, default: bool) -> Option<bool> {
    match value {
        None | Some(Value::Null) => Some(default),
        Some(Value::Bool(b)) => Some(*b),
        Some(Value::Number(n)) => n.as_f64().map(|n| n != 0.0),
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Some(true),
            "false" | "0" | "no" | "off" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

pub(super) fn state(entry: &Value, desired: &Value) -> State {
    if entry.is_null() {
        return State::Pending;
    }
    if entry.get("command") != desired.get("command")
        || entry.get("args") != desired.get("args")
        || entry.get("url").is_some()
        || super::expands_path(desired)
    {
        return State::Conflict;
    }
    match (
        enabled(entry.get("enabled"), true),
        enabled(entry.get("disabled"), false),
    ) {
        (Some(true), Some(false)) => State::Ready,
        (Some(_), Some(_)) => State::Disabled,
        _ => State::Conflict,
    }
}

pub(super) fn inspect(path: &Path, name: &str) -> Check<Value> {
    let raw = read_config(path)?.unwrap_or_default();
    let doc = if raw.lines().all(|line| {
        let line = line.trim();
        line.is_empty() || line.starts_with('#')
    }) {
        json!({})
    } else {
        serde_saphyr::from_str(&raw).map_err(|_| ())?
    };
    snapshot(doc, "mcp_servers", name)
}

pub(super) fn change(
    path: &Path,
    name: &str,
    desired: &Value,
    add: bool,
    exe: &Path,
    cancel: i32,
) -> Check<()> {
    let dir = path.parent().ok_or(())?;
    // Pin the recorded profile even when the user has switched the active
    // profile since registration. The native CLI enforces managed settings.
    let profile = if is_named_profile(dir) {
        dir.file_name().ok_or(())?
    } else {
        OsStr::new("default")
    };
    let clean_path = env::join_paths(
        env::split_paths(&env::var_os("PATH").unwrap_or_default()).filter(|p| p.is_absolute()),
    )
    .map_err(|_| ())?;
    let current = inspect(path, name)?;
    if (add && (!current["entry"].is_null() || super::expands_path(desired)))
        || (!add && current["entry"] != *desired)
    {
        return Err(());
    }
    let mut cmd = Command::new(exe);
    cmd.current_dir("/")
        .env("HERMES_HOME", dir)
        .env("PATH", clean_path)
        .arg("-p")
        .arg(profile)
        .arg("config")
        .arg(if add { "set" } else { "unset" })
        .arg(format!("mcp_servers.{name}"));
    if add {
        cmd.arg(serde_json::to_string(desired).map_err(|_| ())?);
    }
    let status = crate::process::run(
        cmd,
        cancel,
        Duration::from_secs(15),
        64 << 10,
        &mut std::io::sink(),
    )
    .map_err(|_| ())?;
    status.success().then_some(()).ok_or(())
}
