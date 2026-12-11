//! User registrations for the Grok Build terminal client.
use super::{Check, State, edit_config, expands_path, read_config, snapshot, table};
use serde_json::{Value, json};
use std::{
    env,
    path::{Path, PathBuf},
};
use toml_edit::{Array, DocumentMut, Item, Table, value};

const SERVERS: &str = "mcp_servers";

pub(super) fn path(home: &Path) -> Option<PathBuf> {
    let dir = env::var_os("GROK_HOME")
        .filter(|d| !d.is_empty())
        .map_or_else(|| home.join(".grok"), PathBuf::from);
    dir.is_absolute().then(|| dir.join("config.toml"))
}

pub(super) fn desired(exe: &Path, args: &[String]) -> Value {
    json!({ "command": exe, "args": args, "enabled": true })
}

pub(super) fn state(entry: &Value, desired: &Value) -> State {
    if entry.is_null() {
        return State::Pending;
    }
    if entry.get("command") != desired.get("command")
        || entry.get("args") != desired.get("args")
        || entry.get("url").is_some()
        || expands_path(desired)
    {
        return State::Conflict;
    }
    match entry.get("enabled") {
        None | Some(Value::Bool(true)) => State::Ready,
        Some(Value::Bool(false)) => State::Disabled,
        _ => State::Conflict,
    }
}

fn inspect_document(doc: &DocumentMut, name: &str) -> Check<Value> {
    let disabled = match doc.get("disabled_mcp_servers") {
        None => false,
        Some(item) => {
            let mut disabled = false;
            for server in item.as_array().ok_or(())? {
                disabled |= server.as_str().ok_or(())? == name;
            }
            disabled
        }
    };
    let mut result = snapshot(table(doc.as_table())?, SERVERS, name)?;
    result["disabled"] = Value::Bool(disabled);
    Ok(result)
}

pub(super) fn inspect(path: &Path, name: &str) -> Check<Value> {
    let raw = read_config(path)?.unwrap_or_default();
    inspect_document(&raw.parse().map_err(|_| ())?, name)
}

pub(super) fn change(path: &Path, name: &str, desired: &Value, add: bool) -> Check<()> {
    edit_config(path, |raw| {
        let mut doc: DocumentMut = raw.parse().map_err(|_| ())?;
        let before = inspect_document(&doc, name)?;
        if add {
            if !before["entry"].is_null() || before["disabled"] == true || expands_path(desired) {
                return Err(());
            }
            let mut server = Table::new();
            server["command"] = value(desired["command"].as_str().ok_or(())?);
            let mut args = Array::new();
            for arg in desired["args"].as_array().ok_or(())? {
                args.push(arg.as_str().ok_or(())?);
            }
            server["args"] = value(args);
            server["enabled"] = value(true);
            let servers = doc.entry(SERVERS).or_insert_with(|| {
                let mut t = Table::new();
                t.set_implicit(true);
                Item::Table(t)
            });
            servers
                .as_table_like_mut()
                .ok_or(())?
                .insert(name, Item::Table(server));
        } else {
            if &before["entry"] != desired {
                return Err(());
            }
            doc.get_mut(SERVERS)
                .and_then(Item::as_table_like_mut)
                .ok_or(())?
                .remove(name);
        }
        Ok(doc.to_string())
    })
}
