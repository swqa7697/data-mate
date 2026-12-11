//! User-scope MCP registration and ownership checks for supported clients.
use serde_json::{Map, Value, json};
use std::fs::OpenOptions;
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use toml_edit::{DocumentMut, Item, TableLike, Value as Toml};
const MAX: usize = 4 << 20;
type Check<T> = Result<T, ()>;

fn toml_value(v: &Toml) -> Check<Value> {
    Ok(match v {
        Toml::Integer(i) => json!(i.value()),
        Toml::Boolean(b) => json!(b.value()),
        Toml::String(s) => json!(s.value()),
        Toml::Float(f) => Value::Number(serde_json::Number::from_f64(*f.value()).ok_or(())?),
        Toml::Datetime(t) => json!(t.value().to_string()),
        Toml::Array(a) => Value::Array(a.iter().map(toml_value).collect::<Check<_>>()?),
        Toml::InlineTable(t) => table(t)?,
    })
}
fn table(t: &dyn TableLike) -> Check<Value> {
    let mut out = Map::new();
    for (key, item) in t.iter() {
        let value = match item {
            Item::None => return Err(()),
            Item::Value(v) => toml_value(v)?,
            Item::Table(t) => table(t)?,
            Item::ArrayOfTables(ts) => {
                Value::Array(ts.iter().map(|t| table(t)).collect::<Check<_>>()?)
            }
        };
        out.insert(key.to_owned(), value);
    }
    Ok(Value::Object(out))
}
#[derive(PartialEq)]
struct ConfigSource {
    text: String,
    device: u64,
    inode: u64,
    mode: u32,
}

fn config_source(path: &Path) -> Check<Option<ConfigSource>> {
    match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(file) => {
            let meta = file.metadata().map_err(|_| ())?;
            if !meta.is_file()
                || meta.uid() != unsafe { libc::geteuid() }
                || meta.mode() & 0o022 != 0
                || meta.nlink() != 1
                || meta.len() > MAX as u64
            {
                return Err(());
            }
            let mut raw = String::new();
            file.take(MAX as u64 + 1)
                .read_to_string(&mut raw)
                .map_err(|_| ())?;
            if raw.len() > MAX {
                return Err(());
            }
            Ok(Some(ConfigSource {
                text: raw,
                device: meta.dev(),
                inode: meta.ino(),
                mode: meta.mode() & 0o777,
            }))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(()),
    }
}

fn read_config(path: &Path) -> Check<Option<String>> {
    Ok(config_source(path)?.map(|source| source.text))
}

fn inspect(path: &Path, name: &str, client: &str) -> Check<Value> {
    match client {
        "kilo" | "opencode" => return opencode::inspect(client, path, name),
        "hermes" => return hermes::inspect(path, name),
        "grok" => return grok::inspect(path, name),
        _ => {}
    }
    let doc = match read_config(path)? {
        None => json!({}),
        Some(raw) if client == "codex" => {
            table(raw.parse::<DocumentMut>().map_err(|_| ())?.as_table())?
        }
        Some(raw) => {
            crate::json::validate(raw.as_bytes(), 64).map_err(|_| ())?;
            serde_json::from_str(&raw).map_err(|_| ())?
        }
    };
    snapshot(
        doc,
        if client == "codex" {
            "mcp_servers"
        } else {
            "mcpServers"
        },
        name,
    )
}

fn snapshot(mut doc: Value, key: &str, name: &str) -> Check<Value> {
    let root = doc.as_object_mut().ok_or(())?;
    let mut entry = Value::Null;
    if let Some(s) = root.get_mut(key) {
        let servers = s.as_object_mut().ok_or(())?;
        if let Some(found) = servers.remove(name) {
            if !found.is_object() {
                return Err(());
            }
            entry = found;
        }
        if servers.is_empty() {
            root.remove(key);
        }
    }
    Ok(json!({"entry":entry,"other":doc}))
}

/// The stored entry can include user-controlled options. Registration readiness
/// compares only the command, its arguments, and the client's enablement fields.
#[derive(Clone, Copy)]
#[repr(u32)]
enum State {
    Pending,
    Conflict,
    Disabled,
    Ready,
    Failed,
    Unavailable,
}
#[repr(u32)]
enum Action {
    Inspect,
    SaveIntent,
    SaveOwned,
    Add,
    Remove,
    Forget,
}

// Some MCP clients expand environment references in commands and arguments.
fn expands_path(entry: &Value) -> bool {
    entry["command"]
        .as_str()
        .into_iter()
        .chain(
            entry["args"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str),
        )
        .any(|part| part.contains("${"))
}

fn state(entry: &Value, expected: &Value, client: &str, disabled: bool) -> State {
    if disabled {
        return State::Disabled;
    }
    match client {
        "kilo" | "opencode" => return opencode::state(client, entry, expected),
        "hermes" => return hermes::state(entry, expected),
        "grok" => return grok::state(entry, expected),
        _ => {}
    }
    if entry.is_null() {
        return State::Pending;
    }
    if entry.get("command") != expected.get("command") || entry.get("args") != expected.get("args")
    {
        return State::Conflict;
    }
    if client == "codex" {
        match entry.get("enabled") {
            None | Some(Value::Bool(true)) => State::Ready,
            Some(Value::Bool(false)) => State::Disabled,
            _ => State::Conflict,
        }
    } else if entry.get("type").and_then(Value::as_str) == Some("stdio") {
        State::Ready
    } else {
        State::Conflict
    }
}

struct Registration {
    client: &'static str,
    available: bool,
    desired: Value,
    phase: String,
    relocated: bool,
    fingerprint: String,
}

#[derive(serde::Deserialize)]
struct Snapshot {
    #[serde(default)]
    disabled: bool,
    entry: Value,
    other: Map<String, Value>,
    fingerprint: String,
}
trait AdapterEffects {
    fn call(&mut self, op: Action) -> Result<Vec<u8>, State>;
    fn inspect(&mut self) -> Result<Snapshot, State> {
        serde_json::from_slice(&self.call(Action::Inspect)?).map_err(|_| State::Failed)
    }
}
fn reconcile(r: &Registration, remove: bool, io: &mut impl AdapterEffects) -> Result<State, State> {
    if !remove && !r.available {
        return Ok(State::Unavailable);
    }
    let before = io.inspect()?;
    if remove {
        if !before.entry.is_null() {
            if before.fingerprint != r.fingerprint {
                return Err(State::Conflict);
            }
            if !r.available {
                return Err(State::Failed);
            }
            io.call(Action::Remove)?;
            let after = io.inspect().map_err(|_| State::Conflict)?;
            if !after.entry.is_null() || !preserved(&before.other, &after.other) {
                return Err(State::Conflict);
            }
        }
        io.call(Action::Forget)?;
        return Ok(State::Pending);
    }
    if r.relocated {
        return Err(State::Conflict);
    }
    match state(&before.entry, &r.desired, r.client, before.disabled) {
        State::Conflict => return Err(State::Conflict),
        State::Disabled => return Err(State::Disabled),
        State::Ready => {
            // A matching user-owned registration is usable without becoming removable.
            if r.phase == "intent" {
                io.call(Action::SaveOwned)?;
            }
            return Ok(State::Ready);
        }
        _ => {}
    }
    io.call(Action::SaveIntent)?; // Persist intent before invoking an external client.
    let latest = io.inspect()?;
    if latest.disabled || !latest.entry.is_null() || latest.other != before.other {
        return Err(State::Conflict);
    }
    let added = io.call(Action::Add).is_ok();
    let after = io.inspect()?;
    if !preserved(&before.other, &after.other) {
        return Err(State::Conflict);
    }
    if after.fingerprint != r.fingerprint || !added {
        return Err(State::Failed);
    }
    io.call(Action::SaveOwned)?;
    if after.disabled {
        return Err(State::Disabled);
    }
    Ok(State::Ready)
}
fn preserved(before: &Map<String, Value>, after: &Map<String, Value>) -> bool {
    before.iter().all(|(k, v)| after.get(k) == Some(v))
}

mod config_edit;
use config_edit::edit_config;
mod grok;
mod hermes;
mod opencode;
pub const CLIENTS: [&str; 6] = ["codex", "claude", "kilo", "opencode", "hermes", "grok"];
mod native;
pub use native::{Error, Status, cleanup_locations, ensure, ensure_status, remove_owned, status};
