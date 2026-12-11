//! Kilo Code and OpenCode store local MCP servers in user JSONC configuration.
use super::{Check, State};
use jsonc_parser::{
    Scanner,
    cst::{CstInputValue, CstRootNode},
    tokens::Token,
};
use serde_json::{Value, json};
use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

fn setting(key: &str) -> Option<PathBuf> {
    env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

pub(super) fn path(client: &str, home: &Path, name: &str) -> Option<PathBuf> {
    let prefix = if client == "kilo" { "KILO" } else { "OPENCODE" };
    // An inline registration has no writable user file to own.
    if let Some(inline) = env::var_os(format!("{prefix}_CONFIG_CONTENT")).filter(|v| !v.is_empty())
    {
        let raw = inline.to_str()?;
        if raw.len() > super::MAX
            || !snapshot(client, document(raw).ok()?, name).ok()?["entry"].is_null()
        {
            return None;
        }
    }
    let base = setting("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"));
    let default = base.join(client);
    let custom_dir = setting(&format!("{prefix}_CONFIG_DIR"));
    let explicit = setting(&format!("{prefix}_CONFIG"));
    let primary_dir = custom_dir.as_ref().unwrap_or(&default);
    let fallback = explicit
        .clone()
        .unwrap_or_else(|| primary_dir.join(format!("{client}.jsonc")));
    if !default.is_absolute() || !primary_dir.is_absolute() || !fallback.is_absolute() {
        return None;
    }
    // Read all possible user layers. Prefer the existing registration. Intersect
    // with the client-specific write order only when no file contains the name.
    let files: &[&str] = if client == "kilo" {
        &[
            "kilo.jsonc",
            "kilo.json",
            "opencode.jsonc",
            "opencode.json",
            "config.json",
        ]
    } else {
        &["opencode.jsonc", "opencode.json", "config.json"]
    };
    let mut files_seen = std::collections::HashSet::new();
    let mut found = None;
    let mut preferred = explicit.clone();
    for file in explicit.into_iter().chain(
        [primary_dir, &default]
            .into_iter()
            .flat_map(|dir| files.iter().map(move |file| dir.join(file))),
    ) {
        if !files_seen.insert(file.clone()) {
            continue;
        }
        let Some(raw) = super::read_config(&file).ok()? else {
            continue;
        };
        let entry = snapshot(client, document(&raw).ok()?, name).ok()?;
        if !entry["entry"].is_null() && found.replace(file.clone()).is_some() {
            return None;
        }
        // config.json is legacy in OpenCode 1 and is ignored by OpenCode 2.
        // Use one of the filenames read by both versions for a new entry.
        if preferred.is_none()
            && file.parent() == Some(primary_dir.as_path())
            && !(client == "opencode" && file.ends_with("config.json"))
        {
            preferred = Some(file);
        }
    }
    found.or(preferred).or(Some(fallback))
}

pub(super) fn desired(_client: &str, exe: &Path, args: &[String]) -> Value {
    let mut command = vec![exe.to_string_lossy().into_owned()];
    command.extend_from_slice(args);
    json!({"type":"local", "command":command})
}

fn literal_command(entry: &Value) -> bool {
    entry["command"].as_array().is_some_and(|args| {
        // Some clients expand the raw file before decoding its JSON strings.
        args.iter().all(|v| {
            v.as_str()
                .is_some_and(|s| !s.contains("{env:") && !s.contains("{file:"))
        })
    })
}

pub(super) fn state(_client: &str, entry: &Value, desired: &Value) -> State {
    if !literal_command(desired) {
        return State::Conflict;
    }
    if entry.is_null() {
        return State::Pending;
    }
    if entry["type"] != "local" || entry.get("command") != desired.get("command") {
        return State::Conflict;
    }
    if ["disabled", "enabled"]
        .iter()
        .any(|k| entry.get(k).is_some_and(|v| !v.is_boolean()))
    {
        return State::Conflict;
    }
    if entry["disabled"] == true || entry["enabled"] == false {
        State::Disabled
    } else {
        State::Ready
    }
}

// Remove JSONC trivia for the same bounded, duplicate-aware JSON inspection
// as other clients. Edits below operate on the original text.
fn document(raw: &str) -> Check<Value> {
    let mut json = raw.as_bytes().to_vec();
    let mut scanner = Scanner::new(raw, &Default::default());
    let mut value_ended = false;
    let mut trailing = None;
    while let Some(token) = scanner.scan().map_err(|_| ())? {
        match token {
            Token::CommentLine(_) | Token::CommentBlock(_) => {
                json[scanner.token_start()..scanner.token_end()].fill(b' ');
                continue;
            }
            Token::CloseBrace | Token::CloseBracket => {
                if let Some(comma) = trailing.take() {
                    json[comma] = b' ';
                }
            }
            _ => {}
        }
        trailing = (token == Token::Comma && value_ended).then_some(scanner.token_start());
        value_ended = matches!(
            token,
            Token::CloseBrace
                | Token::CloseBracket
                | Token::String(_)
                | Token::Number(_)
                | Token::Boolean(_)
                | Token::Null
        );
    }
    crate::json::validate(&json, 64).map_err(|_| ())?;
    let doc: Value = serde_json::from_slice(&json).map_err(|_| ())?;
    doc.is_object().then_some(doc).ok_or(())
}

fn nested_entry(client: &str, doc: &Value, name: &str) -> Check<bool> {
    if doc.get("mcp").is_some_and(|v| !v.is_object()) {
        return Err(());
    }
    let mcp = &doc["mcp"];
    let nested = client == "opencode" && mcp["servers"].get(name).is_some();
    if nested && mcp.get(name).is_some() {
        return Err(());
    }
    Ok(nested)
}

fn snapshot(client: &str, mut doc: Value, name: &str) -> Check<Value> {
    let nested = nested_entry(client, &doc, name)?;
    let empty_servers = client == "opencode"
        && doc["mcp"]["servers"]
            .as_object()
            .is_some_and(|s| s.is_empty());
    if !nested {
        if empty_servers {
            doc["mcp"].as_object_mut().ok_or(())?.remove("servers");
        }
        return super::snapshot(doc, "mcp", name);
    }
    let mut nested = super::snapshot(doc["mcp"].take(), "servers", name)?;
    if nested["other"].as_object().ok_or(())?.is_empty() {
        doc.as_object_mut().ok_or(())?.remove("mcp");
    } else {
        doc["mcp"] = nested["other"].take();
    }
    nested["other"] = doc;
    Ok(nested)
}

pub(super) fn inspect(client: &str, path: &Path, name: &str) -> Check<Value> {
    let raw = super::read_config(path)?;
    snapshot(client, document(raw.as_deref().unwrap_or("{}"))?, name)
}

fn uses_nested(client: &str, exe: &Path, cancel: i32) -> Check<bool> {
    if client == "kilo" {
        return Ok(false);
    }
    let mut cmd = Command::new(exe);
    let path = env::join_paths(
        env::split_paths(&env::var_os("PATH").unwrap_or_default())
            .filter(|path| path.is_absolute()),
    )
    .map_err(|_| ())?;
    cmd.current_dir("/").env("PATH", path).arg("--version");
    let mut output = Vec::new();
    let status = crate::process::run(cmd, cancel, Duration::from_secs(8), 4096, &mut output)
        .map_err(|_| ())?;
    if !status.success() {
        return Err(());
    }
    let version = std::str::from_utf8(&output).map_err(|_| ())?.trim();
    let version = version.strip_prefix("opencode v").unwrap_or(version);
    match version.split_once('.').map(|(major, _)| major) {
        Some("1") => Ok(false),
        Some("2") => Ok(true),
        _ => Err(()),
    }
}

pub(super) fn validate_existing(
    client: &str,
    path: &Path,
    name: &str,
    exe: &Path,
    cancel: i32,
) -> Check<()> {
    if client == "kilo" {
        return Ok(());
    }
    let nested = uses_nested(client, exe, cancel)?;
    if nested && setting("OPENCODE_CONFIG").as_deref() != Some(path) {
        // Version 2 replaces the global directory when its override is set.
        if path.ends_with("config.json")
            || setting("OPENCODE_CONFIG_DIR")
                .is_some_and(|dir| path.parent() != Some(dir.as_path()))
        {
            return Err(());
        }
    }
    let doc = document(&super::read_config(path)?.ok_or(())?)?;
    (nested_entry(client, &doc, name)? == nested)
        .then_some(())
        .ok_or(())
}

pub(super) fn change(
    client: &str,
    path: &Path,
    name: &str,
    desired: &Value,
    add: bool,
    exe: Option<&Path>,
    cancel: i32,
) -> Check<()> {
    if add && !literal_command(desired) {
        return Err(());
    }
    let new_layout = if add {
        uses_nested(client, exe.ok_or(())?, cancel)?
    } else {
        false
    };
    super::edit_config(path, |raw| {
        let raw = if raw.is_empty() { "{}\n" } else { raw };
        let doc = document(raw)?;
        let nested = if add {
            new_layout
        } else {
            nested_entry(client, &doc, name)?
        };
        if add
            && nested
            && doc["mcp"]["servers"]
                .get("type")
                .is_some_and(Value::is_string)
        {
            // A v1 server can itself be named "servers". Its settings cannot
            // also serve as the v2 server map.
            return Err(());
        }
        let entry = snapshot(client, doc, name)?;
        if (add && !entry["entry"].is_null()) || (!add && &entry["entry"] != desired) {
            return Err(());
        }
        let tree = CstRootNode::parse(raw, &Default::default()).map_err(|_| ())?;
        let root = tree.object_value().ok_or(())?;
        let mcp = root.object_value_or_create("mcp").ok_or(())?;
        let servers = if nested {
            mcp.object_value_or_create("servers").ok_or(())?
        } else {
            mcp
        };
        if add {
            let command = desired["command"]
                .as_array()
                .ok_or(())?
                .iter()
                .map(|v| v.as_str().ok_or(()))
                .collect::<Check<Vec<_>>>()?;
            servers.append(
                name,
                CstInputValue::Object(vec![
                    ("type".into(), "local".into()),
                    ("command".into(), command.into()),
                ]),
            );
        } else {
            servers.get(name).ok_or(())?.remove();
        }
        Ok(tree.to_string())
    })
}
