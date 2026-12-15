//! Decode a bounded connection CSV and submit each confirmed row against its predecessor's revision.
use super::*;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    os::fd::BorrowedFd,
};
use zeroize::Zeroize;

const COLUMNS: &[&str] = &[
    "alias",
    "driver",
    "host",
    "port",
    "database",
    "username",
    "tls",
    "tls_ca",
    "ssh_host",
    "ssh_port",
    "ssh_user",
    "ssh_auth",
    "proxy",
    "proxy_user",
    "query_timeout",
    "max_rows",
    "max_result_bytes",
    "password",
    "ssh_key_file",
    "ssh_password",
    "ssh_key_passphrase",
    "proxy_password",
];
const SECRETS: &[&str] = &[
    "password",
    "ssh_password",
    "ssh_key_passphrase",
    "proxy_password",
];

/// Go's CSV reader rejects bare quotes and normalizes CRLF even in quoted fields.
struct Records<'a> {
    text: &'a str,
    line: usize,
}
impl Records<'_> {
    fn next(&mut self) -> Result<Option<(usize, Vec<String>)>, CliError> {
        while let Some(rest) = self
            .text
            .strip_prefix("\r\n")
            .or_else(|| self.text.strip_prefix('\n'))
        {
            self.text = rest;
            self.line += 1
        }
        if self.text.is_empty() {
            return Ok(None);
        }
        let start = self.line;
        let bad = || invalid(format!("line {start}: malformed CSV record"));
        let mut fields = Vec::new();
        loop {
            if fields.len() > COLUMNS.len() {
                return Err(bad());
            }
            let mut cell = String::new();
            if let Some(after) = self.text.strip_prefix('"') {
                self.text = after;
                loop {
                    let (part, rest) = self.text.split_once('"').ok_or_else(bad)?;
                    self.line += part.bytes().filter(|b| *b == b'\n').count();
                    cell.push_str(&part.replace("\r\n", "\n"));
                    self.text = rest;
                    if let Some(after) = self.text.strip_prefix('"') {
                        cell.push('"');
                        self.text = after
                    } else {
                        break;
                    }
                }
            } else {
                let n = self.text.find([',', '\n']).unwrap_or(self.text.len());
                let (value, tail) = self.text.split_at(n);
                let value = if tail.starts_with('\n') || tail.is_empty() {
                    value.strip_suffix('\r').unwrap_or(value)
                } else {
                    value
                };
                if value.contains('"') {
                    return Err(bad());
                }
                cell.push_str(value);
                self.text = tail;
            }
            fields.push(cell);
            if let Some(rest) = self.text.strip_prefix(',') {
                self.text = rest;
                continue;
            }
            if let Some(rest) = self
                .text
                .strip_prefix("\r\n")
                .or_else(|| self.text.strip_prefix('\n'))
            {
                self.text = rest;
                self.line += 1
            } else if !self.text.is_empty() && self.text != "\r" {
                return Err(bad());
            } else {
                self.text = ""
            }
            return Ok(Some((start, fields)));
        }
    }
}

struct Row {
    line: usize,
    profile: Profile,
    patch: Patch,
    key_file: String,
    action: &'static str,
    required: Vec<&'static str>,
    pin: Option<Value>,
}
impl Row {
    fn submitted(&self) -> bool {
        matches!(self.action, "add" | "update")
    }
    fn err(&self, message: &str) -> CliError {
        invalid(format!("line {}: {message}", self.line))
    }
}
impl Drop for Row {
    fn drop(&mut self) {
        self.patch.values_mut().for_each(Zeroize::zeroize)
    }
}

fn decode(data: &[u8]) -> Result<Vec<Row>, CliError> {
    let text = std::str::from_utf8(data.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(data))
        .map_err(|_| invalid("CSV must be UTF-8 text"))?;
    let mut r = Records { text, line: 1 };
    let (_, header) = r
        .next()
        .ok()
        .flatten()
        .ok_or_else(|| invalid("CSV header is missing or malformed"))?;
    let mut names = HashSet::new();
    for (i, key) in header.iter().enumerate() {
        if !COLUMNS.contains(&key.as_str()) {
            return Err(invalid(format!("CSV column {} is unknown", i + 1)));
        }
        if !names.insert(key.as_str()) {
            return Err(invalid(format!("CSV column {} is duplicated", i + 1)));
        }
    }
    if ["alias", "host", "username"]
        .iter()
        .any(|k| !names.contains(k))
    {
        return Err(invalid("CSV requires alias, host, and username columns"));
    }
    let mut rows = Vec::new();
    let mut aliases = HashSet::new();
    while let Some((line, mut fields)) = r.next()? {
        if rows.len() == 128 {
            return Err(invalid("CSV exceeds 128 connections"));
        }
        let err = |msg: &str| invalid(format!("line {line}: {msg}"));
        if fields.len() != header.len() {
            return Err(err("malformed CSV record"));
        }
        let mut row = Row {
            line,
            profile: options::fresh(),
            patch: Patch::new(),
            action: "add",
            key_file: String::new(),
            required: vec![],
            pin: None,
        };
        let mut flags = Flags::new();
        let mut auth = String::new();
        for (name, value) in header.iter().zip(fields.iter_mut()) {
            if value.is_empty() {
                if matches!(name.as_str(), "alias" | "host" | "username") {
                    return Err(err(&format!("{name} is required")));
                }
                continue;
            }
            let mut value = std::mem::take(value);
            if SECRETS.contains(&name.as_str()) {
                if value == "<none>" {
                    value.clear()
                }
                row.patch.insert(name.clone(), value);
            } else if name == "ssh_key_file" {
                row.key_file = value
            } else if name == "ssh_auth" {
                auth = value
            } else {
                if name == "tls" {
                    value = match value.as_str() {
                        "true" | "TRUE" | "True" | "1" | "t" | "T" => "true",
                        "false" | "FALSE" | "False" | "0" | "f" | "F" => "false",
                        _ => return Err(err("invalid tls")),
                    }
                    .into();
                }
                if matches!(
                    name.as_str(),
                    "port" | "ssh_port" | "max_rows" | "max_result_bytes"
                ) {
                    value = value
                        .parse::<i64>()
                        .map_err(|_| err(&format!("{name} must be a decimal integer")))?
                        .to_string()
                }
                flags.insert(name.replace('_', "-"), value);
            }
        }
        options::apply(&flags, &mut row.profile)
            .and_then(|()| options::driver_defaults(&flags, &mut row.profile, None))
            .map_err(|e| err(&e.message))?;
        if !row.key_file.is_empty() && auth.is_empty() {
            auth = "key".into()
        }
        if !auth.is_empty() {
            if !matches!(auth.as_str(), "key" | "password") {
                return Err(err("ssh_auth must be password or key"));
            }
            row.profile
                .transport
                .ssh
                .as_mut()
                .ok_or_else(|| err("ssh_auth and ssh_key_file require SSH settings"))?
                .auth = auth;
        }
        if !row.key_file.is_empty() && !Path::new(&row.key_file).is_absolute() {
            return Err(err("ssh_key_file must be an absolute path"));
        }
        if let Some(ssh) = &row.profile.transport.ssh {
            if ssh.auth == "key" && row.patch.get("ssh_password").is_some_and(|v| !v.is_empty()) {
                return Err(err("ssh_password requires ssh_auth=password"));
            }
            if ssh.auth == "password"
                && (!row.key_file.is_empty()
                    || row
                        .patch
                        .get("ssh_key_passphrase")
                        .is_some_and(|v| !v.is_empty()))
            {
                return Err(err(
                    "ssh_key_file and ssh_key_passphrase require ssh_auth=key",
                ));
            }
        }
        validate(&row.profile, &row.patch).map_err(|e| err(&e.message))?;
        Snapshot::new(vec![row.profile.clone()], 0)
            .map_err(|_| err("invalid connection settings"))?;
        if !aliases.insert(row.profile.alias.clone()) {
            return Err(err("alias repeats an earlier row"));
        }
        rows.push(row);
    }
    Ok(rows)
}

fn transition(row: &mut Row, old: Option<&Profile>) {
    if old.is_none() {
        row.required.push("password")
    }
    let ssh = |p: &Profile| p.transport.ssh.as_ref().map(|s| s.auth.clone());
    let before = old.and_then(ssh);
    let after = ssh(&row.profile);
    if before != after {
        if after.as_deref() == Some("password") {
            row.required.push("ssh_password")
        }
        if after.as_deref() == Some("key") && row.key_file.is_empty() {
            row.required.push("ssh_private_key")
        }
        let clear: &[&str] = match (before.as_deref(), after.as_deref()) {
            (Some(_), None) => &["ssh_password", "ssh_private_key", "ssh_key_passphrase"],
            (Some("password"), Some("key")) => &["ssh_password"],
            (Some("key"), Some("password")) => &["ssh_private_key", "ssh_key_passphrase"],
            _ => &[],
        };
        for k in clear {
            row.patch.entry((*k).into()).or_default();
        }
    }
    let proxy = |p: &Profile| {
        p.transport
            .proxy
            .as_ref()
            .is_some_and(|v| v.username.is_some())
    };
    match (old.is_some_and(proxy), proxy(&row.profile)) {
        (false, true) => row.required.push("proxy_password"),
        (true, false) => {
            row.patch.entry("proxy_password".into()).or_default();
        }
        _ => (),
    }
}

fn plan(rows: &mut [Row], snapshot: &Snapshot, mut policy: String) -> Result<(), CliError> {
    let mut profiles = snapshot.connections.clone();
    let conflicts = rows
        .iter()
        .filter(|r| profiles.iter().any(|p| p.alias == r.profile.alias))
        .map(|r| r.profile.alias.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    if !conflicts.is_empty() {
        if policy == "stop" {
            return Err(invalid(format!("existing connections: {conflicts}")));
        }
        if policy.is_empty() && !terminal() {
            return Err(invalid(format!(
                "existing connections: {conflicts}; pass --on-conflict stop, skip, or update"
            )));
        }
        if policy.is_empty() {
            writeln!(io::stderr().lock(), "Existing connections: {conflicts}")
                .map_err(|_| failure("cannot write prompt"))?;
            loop {
                policy = ask(
                    "Stop, skip, or update? [stop/skip/update]",
                    "",
                    false,
                    false,
                )?
                .to_lowercase();
                match policy.as_str() {
                    "stop" => return Err(cancelled()),
                    "update" | "skip" => break,
                    _ => (),
                }
            }
        }
    }
    for r in rows {
        if let Some(i) = profiles.iter().position(|p| p.alias == r.profile.alias) {
            if policy == "skip" {
                r.action = "skip";
                continue;
            }
            let old = &profiles[i];
            r.profile.id.clone_from(&old.id);
            r.profile.credential_ref.clone_from(&old.credential_ref);
            if go_json(&r.profile)? == go_json(old)? && r.patch.is_empty() && r.key_file.is_empty()
            {
                r.action = "unchanged";
                continue;
            }
            r.action = "update";
            transition(r, Some(old));
            profiles[i] = r.profile.clone();
        } else {
            transition(r, None);
            profiles.push(r.profile.clone());
        }
    }
    if profiles.len() > 128 {
        return Err(invalid("import would exceed 128 saved connections"));
    }
    Snapshot::new(profiles, 0)
        .map_err(|_| invalid("imported connections conflict with saved settings"))?;
    Ok(())
}
fn inputs(rows: &mut [Row], yes: bool) -> Result<(), CliError> {
    for r in rows.iter() {
        for key in &r.required {
            if !terminal() && !r.patch.contains_key(*key) {
                return Err(r.err(&format!(
                    "{} is required without a terminal",
                    if *key == "ssh_private_key" {
                        "ssh_key_file"
                    } else {
                        *key
                    }
                )));
            }
        }
    }
    for r in rows.iter_mut().filter(|r| r.submitted()) {
        if !r.key_file.is_empty() {
            let value = secrets::key_file(Path::new(&r.key_file))
                .map_err(|_| r.err("cannot read ssh_key_file"))?;
            r.patch.insert("ssh_private_key".into(), value);
        }
        for &key in &r.required {
            if r.patch.contains_key(key) {
                continue;
            }
            let value = if key == "ssh_private_key" {
                loop {
                    let path = ask(
                        &format!("SSH key file for {}", r.profile.alias),
                        "",
                        false,
                        false,
                    )?;
                    if let Ok(key) = secrets::key_file(Path::new(&path)) {
                        break key;
                    }
                    writeln!(
                        io::stderr().lock(),
                        "Cannot read that SSH key file; enter a readable private key path."
                    )
                    .map_err(|_| failure("cannot write prompt"))?;
                }
            } else {
                let label = match key {
                    "ssh_password" => "SSH password",
                    "proxy_password" => "Proxy password",
                    _ => "Password",
                };
                ask(&format!("{label} for {}", r.profile.alias), "", true, false)?
            };
            r.patch.insert(key.into(), value);
        }
        if r.patch
            .get("ssh_private_key")
            .is_some_and(|v| !v.is_empty())
            && !r.patch.contains_key("ssh_key_passphrase")
        {
            let value = if terminal() && !yes {
                ask(
                    &format!(
                        "SSH key passphrase for {} (blank for none)",
                        r.profile.alias
                    ),
                    "",
                    true,
                    false,
                )?
            } else {
                String::new()
            };
            r.patch.insert("ssh_key_passphrase".into(), value);
        }
        validate(&r.profile, &r.patch).map_err(|e| r.err(&e.message))?;
    }
    Ok(())
}

struct ImportCallbacks<'a, T> {
    inner: &'a mut T,
    clean: bool,
}
impl<T: Callbacks> Callbacks for ImportCallbacks<'_, T> {
    fn challenge(&mut self, p: management::Challenge, c: BorrowedFd<'_>) -> management::Answer {
        self.inner.challenge(p, c)
    }
    fn failure(&mut self, reply: &Value) {
        self.inner.failure(reply);
        let outcome = &reply["outcome"];
        self.clean = outcome["profiles_saved"] == false
            && outcome["publication_uncertain"] == false
            && (reply["failure"].is_object() && reply["failure"]["code"] != "CANCELLED"
                || reply["error"] == "credential bundle missing; repair credentials with db edit");
    }
}

fn submit(
    rows: &mut [Row],
    root: &Root,
    exe: &Path,
    mut last: String,
    callbacks: &mut impl Callbacks,
) -> Result<bool, CliError> {
    let mut failed = false;
    for row in rows {
        let mut status = match row.action {
            "skip" => "skipped",
            "unchanged" => "unchanged",
            "add" => "added",
            _ => "updated",
        }
        .to_string();
        if row.submitted() {
            let mut actual = root.preview()?;
            if actual.revision != last {
                return Err(failure(
                    "profiles changed during import; run db list before retrying",
                ));
            }
            if let Some(profile) = actual
                .connections
                .iter_mut()
                .find(|p| p.id == row.profile.id)
            {
                *profile = row.profile.clone()
            } else {
                actual.connections.push(row.profile.clone())
            }
            let mut mutation =
                json!({"expected":last,"profiles":{"version":1,"connections":actual.connections}});
            if !row.patch.is_empty() {
                mutation["patches"] = json!({row.profile.id.clone():std::mem::take(&mut row.patch)})
            }
            let mut req = json!({"operation":"mutate","interactive":terminal(),"profile_id":row.profile.id,"mutation":mutation});
            if let Some(pin) = row.pin.take() {
                req["pin"] = pin
            }
            let mut callback = ImportCallbacks {
                inner: callbacks,
                clean: false,
            };
            let result = submit_mutation(root, exe, req, &mut callback);
            match result{
                Ok(reply)=>{last=reply["outcome"]["revision"].as_str().filter(|s|!s.is_empty()).ok_or_else(||failure("profile publication could not be confirmed; run db list before retrying"))?.into()},
                Err(e) if callback.clean=>{failed=true;status=format!("FAIL  {}",e.message)},
                Err(e)=>return Err(e)
            }
        }
        crate::commands::output(&format!("{}  {status}\n", row.profile.alias))
            .map_err(|_| failure("cannot write output"))?;
    }
    Ok(failed)
}
pub(super) fn run(
    resolve: impl FnOnce() -> Result<Root, data_mate_storage::Error>,
    exe: &Path,
    args: &[&OsStr],
    callbacks: &mut impl Callbacks,
) -> Option<Result<(), CliError>> {
    let mut args = args.iter();
    let mut path = None;
    let mut positional = false;
    let mut policy = String::new();
    let mut yes = false;
    let mut ssh = false;
    while let Some(arg) = args.next() {
        let s = arg.to_str()?;
        if !positional && s == "--" {
            positional = true;
            continue;
        }
        if !positional && let Some(k) = s.strip_prefix("--") {
            let (k, v) = k.split_once('=').map_or((k, None), |(k, v)| (k, Some(v)));
            match k {
                "yes" | "ssh-enroll" => {
                    let value = match v.unwrap_or("true") {
                        "1" | "t" | "T" | "true" | "TRUE" | "True" => true,
                        "0" | "f" | "F" | "false" | "FALSE" | "False" => false,
                        _ => return None,
                    };
                    if k == "yes" { yes = value } else { ssh = value }
                }
                "on-conflict" => {
                    policy = match v {
                        Some(s) => s,
                        None => args.next()?.to_str()?,
                    }
                    .into()
                }
                _ => return None,
            }
        } else if (positional || !s.starts_with('-')) && path.is_none() {
            path = Some(Path::new(arg))
        } else {
            return None;
        }
    }
    let path = path?;
    Some((|| {
        if !matches!(policy.as_str(), "" | "stop" | "skip" | "update") {
            return Err(invalid("--on-conflict must be stop, skip, or update"));
        }
        if ssh && (yes || !terminal()) {
            return Err(invalid(
                "SSH enrollment requires interactive fingerprint and final save confirmations; omit --yes",
            ));
        }
        if !yes && !terminal() {
            return Err(invalid(
                "complete flags and --yes are required without a terminal",
            ));
        }
        let root = &resolve()?;
        let snapshot = root.preview()?;
        let data = secrets::read_file(
            path,
            8 << 20,
            "cannot read CSV file",
            "CSV must be a regular file of at most 8 MiB",
        )?;
        let mut rows = decode(&data)?;
        drop(data);
        if rows.is_empty() {
            return crate::commands::output("No connections to import.\n")
                .map_err(|_| failure("cannot write output"));
        }
        plan(&mut rows, &snapshot, policy)?;
        inputs(&mut rows, yes)?;
        if ssh {
            let mut pins = HashMap::new();
            for row in rows.iter_mut().filter(|r| r.submitted()) {
                if let Some(s) = &row.profile.transport.ssh {
                    let endpoint = (s.host.clone(), s.port);
                    if !pins.contains_key(&endpoint) {
                        pins.insert(endpoint.clone(), enroll(root, &row.profile)?);
                    }
                    row.pin = pins.get(&endpoint).cloned();
                }
            }
        }
        if rows.iter().any(Row::submitted) {
            for row in &rows {
                if row.submitted() {
                    preview(row.action, &row.profile, !row.patch.is_empty())?
                } else {
                    writeln!(io::stderr().lock(), "{}: {}", row.action, row.profile.alias)
                        .map_err(|_| failure("cannot write preview"))?
                }
            }
            if !yes {
                consent("Save changes? [y/N]")?
            }
        }
        match submit(&mut rows, root, exe, snapshot.revision, callbacks) {
            Ok(true) => Err(failure("one or more connection imports failed")),
            Ok(false) => Ok(()),
            Err(e) => {
                let _ = writeln!(
                    io::stderr().lock(),
                    "Import stopped; remaining connections were not attempted."
                );
                Err(e)
            }
        }
    })())
}
