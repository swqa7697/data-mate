//! Connection forms, previews, and confirmed private management requests.
mod import;
mod options;
mod secrets;
use crate::management::{self, Callbacks, CliError};
use data_mate_storage::{Profile, Root, Snapshot, go_json, quoted};
use options::{Flags, set};
use secrets::Patch;
use serde_json::json;
use std::{
    ffi::OsStr,
    io::{self, IsTerminal, Write},
    path::Path,
};

pub(crate) fn valid_duration(input: &str) -> bool {
    options::nanoseconds(input).is_some()
}

fn invalid(message: impl Into<String>) -> CliError {
    CliError {
        code: 2,
        message: message.into(),
    }
}
fn failure(message: impl Into<String>) -> CliError {
    CliError {
        code: 1,
        message: message.into(),
    }
}
fn cancelled() -> CliError {
    CliError {
        code: 130,
        message: "cancelled".into(),
    }
}
fn terminal() -> bool {
    io::stdin().is_terminal() && io::stderr().is_terminal()
}
fn ask(label: &str, current: &str, hidden: bool, stdin_mode: bool) -> Result<String, CliError> {
    if stdin_mode {
        return Err(invalid("stdin credentials cannot share input with forms"));
    }
    if !terminal() {
        return Err(invalid(
            "complete flags and --yes are required without a terminal",
        ));
    }
    let label = if current.is_empty() {
        label.into()
    } else {
        let value = quoted(current);
        format!("{label} [{}]", &value[1..value.len() - 1])
    };
    let value = crate::terminal::ask(&label, hidden)?;
    Ok(if value.is_empty() {
        current.to_owned()
    } else {
        value
    })
}
fn consent(question: &str) -> Result<(), CliError> {
    if matches!(
        ask(question, "", false, false)?
            .to_ascii_lowercase()
            .as_str(),
        "y" | "yes"
    ) {
        Ok(())
    } else {
        Err(cancelled())
    }
}
fn preview(action: &str, p: &Profile, changed: bool) -> Result<(), CliError> {
    let mut title = format!("Review {action}");
    if terminal() && std::env::var_os("NO_COLOR").is_none() {
        title = format!("\x1b[36m{title}\x1b[0m")
    }
    let mut err = io::stderr().lock();
    let database = p
        .connection
        .database
        .as_ref()
        .map(|s| {
            format!(
                "{}: {}\n",
                if p.driver == "mongodb" {
                    "Authentication database"
                } else {
                    "Database"
                },
                quoted(s)
            )
        })
        .unwrap_or_default();
    writeln!(err,"{title}\nAlias: {}\nDriver: {}\nHost: {}\nPort: {}\n{database}Username: {}\nTransport: {}\nLimits: {}\nCredentials: {}",p.alias,p.driver,quoted(&p.connection.host),p.connection.port,quoted(&p.connection.username),go_json(&p.transport)?,go_json(&p.limits)?,if changed{"changing (hidden)"}else{"unchanged"}).map_err(|_|failure("cannot write preview"))
}
fn complete(
    f: &Flags,
    p: &mut Profile,
    old: Option<&Profile>,
    stdin_mode: bool,
) -> Result<Patch, CliError> {
    options::apply(f, p)?;
    let mut patch = secrets::read(f)?;
    let full = f.is_empty();
    if full || p.driver.is_empty() {
        p.driver = ask(
            "Driver (postgres, mysql, mariadb, redis, mongodb)",
            &p.driver,
            false,
            stdin_mode,
        )?
    }
    options::driver_defaults(f, p, old)?;
    for (label, value) in [("Alias", &mut p.alias), ("Host", &mut p.connection.host)] {
        if full || value.is_empty() {
            *value = ask(label, value, false, stdin_mode)?
        }
    }
    if full {
        p.connection.port = ask("Port", &p.connection.port.to_string(), false, stdin_mode)?
            .parse()
            .map_err(|_| invalid("invalid port"))?
    }
    if !matches!(p.driver.as_str(), "mysql" | "mariadb")
        && (full || p.connection.database.as_deref().unwrap_or("").is_empty())
    {
        let label = match p.driver.as_str() {
            "redis" => "Logical database index",
            "mongodb" => "Authentication database",
            _ => "Database",
        };
        p.connection.database = Some(ask(
            label,
            p.connection.database.as_deref().unwrap_or(""),
            false,
            stdin_mode,
        )?);
    }
    if full || p.connection.username.is_empty() {
        p.connection.username = ask("Username", &p.connection.username, false, stdin_mode)?
    }
    if !patch.contains_key("password") && (old.is_none() || full) {
        if !terminal() || stdin_mode {
            return Err(invalid(
                "add requires --password-stdin, --credentials-stdin with password, or --passwordless",
            ));
        }
        let prompt = if old.is_none() {
            "Password"
        } else {
            "Password (blank keeps existing; --clear-password removes)"
        };
        let v = ask(prompt, "", true, false)?;
        if old.is_none() || !v.is_empty() {
            patch.insert("password".into(), v);
        }
    }
    if let Some(s) = p.transport.ssh.as_mut() {
        for (label, value) in [("SSH host", &mut s.host), ("SSH username", &mut s.user)] {
            if value.is_empty() {
                *value = ask(label, "", false, stdin_mode)?
            }
        }
        if s.auth == "password"
            && old
                .and_then(|q| q.transport.ssh.as_ref())
                .is_none_or(|q| q.auth != "password")
            && !patch.contains_key("ssh_password")
        {
            if !terminal() || stdin_mode {
                return Err(invalid(
                    "SSH setup requires ssh_password in --credentials-stdin",
                ));
            }
            patch.insert("ssh_password".into(), ask("SSH password", "", true, false)?);
        }
    }
    if f.contains_key("ssh-key-file")
        && !set(f, "yes")
        && !stdin_mode
        && !patch.contains_key("ssh_key_passphrase")
    {
        patch.insert(
            "ssh_key_passphrase".into(),
            ask("SSH key passphrase (blank for none)", "", true, false)?,
        );
    }
    if p.transport
        .proxy
        .as_ref()
        .and_then(|s| s.username.as_ref())
        .is_some()
        && old
            .and_then(|q| q.transport.proxy.as_ref())
            .and_then(|q| q.username.as_ref())
            .is_none()
        && !patch.contains_key("proxy_password")
    {
        if !terminal() || stdin_mode {
            return Err(invalid(
                "authenticated proxy setup requires proxy_password in --credentials-stdin",
            ));
        }
        patch.insert(
            "proxy_password".into(),
            ask("Proxy password", "", true, false)?,
        );
    }
    for (flag, keys) in [
        (
            "clear-ssh",
            &["ssh_password", "ssh_private_key", "ssh_key_passphrase"][..],
        ),
        ("clear-proxy", &["proxy_password"][..]),
    ] {
        if set(f, flag) {
            for key in keys {
                if patch.get(*key).is_some_and(|v| !v.is_empty()) {
                    return Err(invalid(format!("credentials conflict with --{flag}")));
                }
                patch.insert((*key).into(), String::new());
            }
        }
    }
    validate(p, &patch)?;
    Ok(patch)
}
fn validate(p: &Profile, patch: &Patch) -> Result<(), CliError> {
    p.validate_database()?;
    if patch.values().any(|v| v.len() > secrets::LIMIT) {
        return Err(invalid("credential exceeds its UTF-8 byte limit"));
    }
    if patch.iter().any(|(k, v)| {
        !v.is_empty()
            && (k.starts_with("ssh_") && p.transport.ssh.is_none()
                || k == "proxy_password" && p.transport.proxy.is_none())
    }) {
        return Err(invalid("credential requires its matching transport"));
    }
    if [
        Some(&p.connection.host),
        p.transport.ssh.as_ref().map(|s| &s.host),
        p.transport.proxy.as_ref().map(|s| &s.host),
    ]
    .into_iter()
    .flatten()
    .any(|s| s.chars().any(|c| "/@?=#\\\r\n\t ".contains(c)))
    {
        return Err(invalid("endpoint must be a hostname or IP address"));
    }
    Ok(())
}
fn enroll(root: &Root, p: &Profile) -> Result<serde_json::Value, CliError> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::os::fd::AsRawFd;
    let ssh = p
        .transport
        .ssh
        .as_ref()
        .ok_or_else(|| invalid("SSH enrollment requires SSH settings"))?;
    let signals = crate::service_client::Signals::new()?;
    let settings = serde_json::to_value(ssh).map_err(|_| invalid("invalid SSH settings"))?;
    let result =
        data_mate_core::transport::probe_host(&settings, &root.known_hosts()?, Some(signals.fd()));
    let mut cancel = libc::pollfd {
        fd: signals.fd().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    if unsafe { libc::poll(&mut cancel, 1, 0) } > 0 {
        return Err(cancelled());
    }
    let pin = result.map_err(|e| failure(e.to_string()))?;
    writeln!(
        io::stderr().lock(),
        "SSH endpoint: {}\nFingerprint: {}",
        quoted(&pin.address),
        pin.fingerprint
    )
    .map_err(|_| failure("cannot write SSH fingerprint"))?;
    consent("Trust this SSH fingerprint? [y/N]")?;
    Ok(json!({"address":pin.address,"key":STANDARD.encode(pin.key)}))
}
struct MutationCallbacks<'a, T> {
    inner: &'a mut T,
    outcome: Option<(bool, bool)>,
}
impl<T: Callbacks> Callbacks for MutationCallbacks<'_, T> {
    fn challenge(
        &mut self,
        prompt: management::Challenge,
        cancel: std::os::fd::BorrowedFd<'_>,
    ) -> management::Answer {
        self.inner.challenge(prompt, cancel)
    }
    fn failure(&mut self, reply: &serde_json::Value) {
        self.inner.failure(reply);
        self.outcome = reply.get("outcome").filter(|v| v.is_object()).map(|o| {
            (
                o["profiles_saved"] == true,
                o["publication_uncertain"] == true,
            )
        });
    }
}
fn submit_mutation(
    root: &Root,
    exe: &Path,
    mut request: serde_json::Value,
    callbacks: &mut impl Callbacks,
) -> Result<serde_json::Value, CliError> {
    let mut hooks = MutationCallbacks {
        inner: callbacks,
        outcome: None,
    };
    let result = management::request(root, exe, &request, &mut hooks);
    secrets::clear_value(&mut request);
    result.map_err(|error| {
        match hooks.outcome {
            Some((true, _)) => failure(
                "profile change committed; operation completion could not be confirmed; run db list before retrying",
            ),
            Some((_, true)) => failure(
                "profile publication could not be confirmed; run db list before retrying",
            ),
            _ => error
        }
    })
}

pub fn run(
    resolve: impl FnOnce() -> Result<Root, data_mate_storage::Error>,
    exe: &Path,
    action: &str,
    args: &[&OsStr],
    callbacks: &mut impl Callbacks,
) -> Option<Result<(), CliError>> {
    if action == "import" {
        return import::run(resolve, exe, args, callbacks);
    }
    let action = if action == "rm" { "remove" } else { action };
    let (f, alias) = options::parse(args, action)?;

    // Cobra reports mutually exclusive flags before any input is consumed.
    if ["password-stdin", "passwordless", "clear-password"]
        .iter()
        .filter(|k| f.contains_key(**k))
        .count()
        > 1
        || f.contains_key("password-stdin") && f.contains_key("credentials-stdin")
    {
        return None;
    }
    Some(
        resolve()
            .map_err(Into::into)
            .and_then(|root| execute(&root, exe, action, &f, alias, callbacks)),
    )
}
fn execute(
    root: &Root,
    exe: &Path,
    action: &str,
    f: &Flags,
    alias: Option<String>,
    callbacks: &mut impl Callbacks,
) -> Result<(), CliError> {
    let mut snapshot = root.preview()?;
    let stdin_mode = set(f, "password-stdin") || set(f, "credentials-stdin");
    if set(f, "ssh-enroll") && (stdin_mode || set(f, "yes") || !terminal()) {
        return Err(invalid(
            "SSH enrollment requires interactive fingerprint and final save confirmations; omit --yes and stdin credential flags",
        ));
    }
    if stdin_mode && !set(f, "yes") {
        return Err(invalid(
            "stdin credentials require complete flags and --yes",
        ));
    }
    let index = if action == "add" {
        None
    } else {
        let alias = match alias {
            Some(a) => a,
            None => {
                if snapshot.connections.is_empty() {
                    return Err(invalid("no saved connections"));
                }
                if !terminal() {
                    return Err(invalid(
                        "complete flags and --yes are required without a terminal",
                    ));
                }
                for (i, p) in snapshot.connections.iter().enumerate() {
                    writeln!(io::stderr().lock(), "{}. {}", i + 1, p.alias)
                        .map_err(|_| failure("cannot write selection"))?
                }
                let a = ask("Connection number or alias", "", false, stdin_mode)?;
                a.parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .and_then(|n| snapshot.connections.get(n))
                    .map(|p| p.alias.clone())
                    .unwrap_or(a)
            }
        };
        Some(
            snapshot
                .connections
                .iter()
                .position(|p| p.alias == alias)
                .ok_or_else(|| invalid("connection alias not found"))?,
        )
    };
    let old = index.map(|i| snapshot.connections.remove(i));
    let mut p = old.clone().unwrap_or_else(options::fresh);
    let mut patch = Patch::new();
    if action != "remove" {
        patch = complete(f, &mut p, old.as_ref(), stdin_mode)?;
        snapshot.connections.push(p.clone());
    }
    let profiles = Snapshot::new(snapshot.connections, 0)
        .map_err(|_| invalid("invalid profile settings or duplicate alias; check db help"))?
        .connections;
    let pin = if set(f, "ssh-enroll") {
        Some(enroll(root, &p)?)
    } else {
        None
    };
    preview(action, &p, !patch.is_empty())?;
    if !set(f, "yes") {
        consent("Save changes? [y/N]")?
    }
    let mut mutation =
        json!({"expected":snapshot.revision,"profiles":{"version":1,"connections":profiles}});
    if !patch.is_empty() {
        mutation["patches"] = json!({p.id.clone():std::mem::take(&mut patch)});
    }
    let mut req = json!({"operation":"mutate","profile_id":p.id,"interactive":terminal(),"mutation":mutation});
    if let Some(pin) = pin {
        req["pin"] = pin;
    }
    submit_mutation(root, exe, req, callbacks)?;
    crate::commands::output(&format!("Connection {action} completed.\n"))
        .map_err(|_| failure("change saved; cannot write output"))
}
