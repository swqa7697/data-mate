//! Authenticated management exchanges for CLI operations.
use base64::{Engine, engine::general_purpose::STANDARD};
use data_mate_core::client::{self, Build};
use data_mate_storage::{CredentialPresence, Root};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    io::{Read, Write},
    net::Shutdown,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd},
        unix::net::UnixStream,
    },
    path::Path,
    sync::mpsc,
    thread,
    time::Duration,
};
use zeroize::Zeroizing;

const LIMIT: usize = 8 << 20;
#[derive(Debug)]
pub struct CliError {
    pub code: u8,
    pub message: String,
}
impl From<data_mate_storage::Error> for CliError {
    fn from(e: data_mate_storage::Error) -> Self {
        Self {
            code: e.code,
            message: e.message.into(),
        }
    }
}
fn invalid() -> CliError {
    CliError {
        code: 1,
        message: "cannot save connection state; existing credentials were preserved".into(),
    }
}
fn cancelled() -> CliError {
    CliError {
        code: 130,
        message: "cancelled".into(),
    }
}
impl From<data_mate_core::service::Error> for CliError {
    fn from(e: data_mate_core::service::Error) -> Self {
        Self {
            code: e.exit_code(),
            message: e.to_string(),
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Challenge {
    pub kind: String,
    pub attempt: u8,
}
pub enum Answer {
    Password(Zeroizing<Vec<u8>>),
    Invalid,
    Cancel(CliError),
}
pub trait Callbacks {
    fn failure(&mut self, _reply: &Value) {}
    fn diagnostic(&mut self, _result: Value) -> Result<(), CliError> {
        Err(invalid())
    }
    fn challenge(&mut self, prompt: Challenge, cancel: BorrowedFd<'_>) -> Answer {
        crate::terminal::challenge(prompt, cancel)
    }
}
pub struct Passive;
impl Callbacks for Passive {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame {
    #[serde(default)]
    id: String,
    challenge: Option<Challenge>,
    result: Option<Value>,
    reply: Option<Value>,
}
fn frame(input: &mut UnixStream, limit: usize) -> Result<Frame, CliError> {
    let mut prefix = [0; 4];
    input.read_exact(&mut prefix).map_err(|_| invalid())?;
    let n = u32::from_be_bytes(prefix) as usize;
    if n == 0 || n > limit {
        return Err(invalid());
    }
    let mut bytes = Vec::new();
    input
        .take(n as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid())?;
    if bytes.len() != n || data_mate_core::json::validate(&bytes, 64).is_err() {
        return Err(invalid());
    }
    serde_json::from_slice(&bytes).map_err(|_| invalid())
}
fn send(stream: &mut UnixStream, value: &impl Serialize) -> Result<(), CliError> {
    let bytes = Zeroizing::new(serde_json::to_vec(value).map_err(|_| invalid())?);
    if bytes.len() > LIMIT {
        return Err(invalid());
    }
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .and_then(|()| stream.write_all(&(bytes.len() as u32).to_be_bytes()))
        .and_then(|()| stream.write_all(&bytes))
        .map_err(|_| invalid())
}
fn reply_error(reply: &Value, describe: bool) -> Option<CliError> {
    let failure = |code, message: &str| {
        Some(CliError {
            code,
            message: message.to_owned(),
        })
    };
    if let Some(f) = reply.get("failure").filter(|v| !v.is_null()) {
        if describe {
            return failure(1, "service lifecycle operation failed");
        }
        let (Some(code), Some(message)) = (f["code"].as_str(), f["message"].as_str()) else {
            return Some(invalid());
        };
        return if code == "CANCELLED" {
            Some(cancelled())
        } else {
            failure(1, &format!("{code}: {message}"))
        };
    }
    let e = reply.get("error").and_then(Value::as_str).unwrap_or("");
    match e {
        "" => None,
        "context canceled" => Some(cancelled()),
        "context deadline exceeded" if describe => {
            failure(1, "QUERY_TIMEOUT: database description timed out")
        }
        "profiles changed; preview again" => {
            failure(1, "profiles changed since preview; run the command again")
        }
        "credential store is locked; rerun with terminal input and stderr or unlock the provider using its native interface" => {
            failure(
                1,
                "credential store is locked; rerun this command with terminal input and stderr to authenticate",
            )
        }
        "keyring authentication requires terminal input and stderr; rerun this command in a terminal (over SSH, allocate a TTY)"
        | "incorrect keyring password"
        | "user D-Bus is unavailable; connect through a login session with a running user bus"
        | "credential provider does not support terminal keyring setup or unlocking; unlock it using its native interface"
        | "credential provider changed during authentication; retry the command"
        | "secret service provider unavailable; ensure a credential provider is installed and available in your user session"
        | "credential key is missing; restore the original keyring or repair the installation"
        | "credential store access denied"
        | "credential store unavailable"
        | "vault or usage record requires repair"
        | "vault encryption limit reached; use a new installation namespace" => failure(1, e),
        "installation ownership or file safety check failed"
        | "installation changed; reopen before retrying"
        | "installation purge is pending"
        | "invalid or unsafe service state"
            if describe =>
        {
            failure(2, "invalid or unsafe installation/service state")
        }
        "service build or protocol changed; run mcp stop then mcp start"
        | "service unavailable; run mcp start"
        | "service identity conflict; owned state was preserved"
            if describe =>
        {
            failure(1, e)
        }
        _ if describe => failure(1, "service lifecycle operation failed"),
        "credential bundle missing; repair credentials with db edit" => {
            failure(1, &format!("CREDENTIAL_MISSING: {e}"))
        }
        "obsolete development state; preserve it and recreate this installation with re-entered credentials"
        | "SQLite recovery required; run an explicit management operation"
        | "invalid SQLite installation state"
        | "installation ownership or file safety check failed"
        | "installation changed; reopen before retrying"
        | "installation purge is pending"
        | "credential bundle belongs to another connection"
        | "SSH host key changed; verify the server identity outside Data Mate"
        | "invalid owned SSH known_hosts" => failure(1, e),
        _ => Some(invalid()),
    }
}

struct Close(UnixStream);
impl Drop for Close {
    fn drop(&mut self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }
}

fn exchange(
    mut stream: UnixStream,
    request: &Value,
    callbacks: &mut impl Callbacks,
) -> Result<Value, CliError> {
    send(&mut stream, request)?;
    let interactive = request["interactive"] == true;
    let limit = if request["operation"] == "describe" {
        u32::MAX as usize
    } else {
        LIMIT
    };
    let (cancel, prompt_signal) = UnixStream::pair().map_err(|_| invalid())?;
    let mut reader = stream.try_clone().map_err(|_| invalid())?;
    let close = Close(stream.try_clone().map_err(|_| invalid())?);
    thread::scope(|scope| {
        let (tx, rx) = mpsc::sync_channel(1);
        scope.spawn(move || {
            let _cancel_prompt = prompt_signal;
            while let Ok(f) = frame(&mut reader, limit) {
                let last = f.reply.is_some();
                if tx.send(f).is_err() || last {
                    break;
                }
            }
        });
        let _close = close;
        let mut seen = HashSet::new();
        let mut prompt_error = None;
        for f in rx {
            match (f.reply, f.result, f.challenge) {
                (Some(reply), None, None) if f.id.is_empty() => {
                    if let Some(e) = prompt_error {
                        return Err(e);
                    }
                    if !reply.is_object() {
                        return Err(invalid());
                    }
                    if reply.get("failure").is_some() || reply.get("error").is_some() {
                        callbacks.failure(&reply);
                        if let Some(err) = reply_error(&reply, request["operation"] == "describe") {
                            return Err(err);
                        }
                    }
                    return Ok(reply);
                }
                (None, Some(result), None) if f.id.is_empty() => callbacks.diagnostic(result)?,
                (None, None, Some(challenge))
                    if interactive
                        && client::canonical_uuid(&f.id)
                        && seen.len() < 8
                        && seen.insert(f.id.clone())
                        && matches!(challenge.kind.as_str(), "unlock" | "create")
                        && (1..=3).contains(&challenge.attempt) =>
                {
                    #[derive(Serialize)]
                    struct Response<'a> {
                        id: &'a str,
                        #[serde(skip_serializing_if = "str::is_empty")]
                        password: &'a str,
                        #[serde(skip_serializing_if = "std::ops::Not::not")]
                        cancel: bool,
                        #[serde(skip_serializing_if = "std::ops::Not::not")]
                        invalid: bool,
                    }
                    let answer = callbacks.challenge(challenge, cancel.as_fd());
                    let mut encoded = Zeroizing::new(String::new());
                    let mut response = Response {
                        id: &f.id,
                        password: "",
                        cancel: false,
                        invalid: false,
                    };
                    match answer {
                        Answer::Password(secret) => {
                            STANDARD.encode_string(secret.as_slice(), &mut encoded);
                            response.password = &encoded;
                        }
                        Answer::Invalid => response.invalid = true,
                        Answer::Cancel(err) => {
                            response.cancel = true;
                            prompt_error = Some(err);
                        }
                    }
                    if send(&mut stream, &response).is_err() {
                        return Err(prompt_error.take().unwrap_or_else(invalid));
                    }
                }
                _ => return Err(invalid()),
            }
        }
        Err(invalid())
    })
}

/// Recheck the installation and peer executable before sending any credential patch.
pub fn request(
    root: &Root,
    exe: &Path,
    req: &Value,
    callbacks: &mut impl Callbacks,
) -> Result<Value, CliError> {
    let signals = crate::service_client::Signals::new()?;
    let build = crate::lifecycle::build(exe)?;
    crate::lifecycle::ensure(root, &build, signals.fd())?;
    request_existing(root, exe, req, callbacks, signals.fd())
}
/// Send one request to the authenticated service without starting or repairing it.
pub fn request_existing(
    root: &Root,
    exe: &Path,
    req: &Value,
    callbacks: &mut impl Callbacks,
    cancel: BorrowedFd<'_>,
) -> Result<Value, CliError> {
    let build = Build::current(
        exe,
        env!("DATA_MATE_BUILD_VERSION"),
        env!("DATA_MATE_BUILD_REVISION"),
    )
    .map_err(crate::service_client::public)?;
    let record = root.service_record()?;
    let (stream, _) = client::connect(
        &record,
        &root.digest,
        build,
        "management",
        cancel,
        Duration::from_secs(10),
    )
    .map_err(crate::service_client::public)?;
    let abort = stream.try_clone().map_err(|_| invalid())?;
    thread::scope(|scope| {
        let (stop, done) = UnixStream::pair().map_err(|_| invalid())?;
        let w = cancel;
        let monitor = scope.spawn(move || {
            let mut fds = [
                libc::pollfd {
                    fd: w.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: stop.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            loop {
                let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
                if rc < 0
                    && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
                {
                    continue;
                }
                if fds[0].revents != 0 {
                    let _ = abort.shutdown(Shutdown::Both);
                    return true;
                }
                return false;
            }
        });
        let result = exchange(stream, req, callbacks);
        drop(done);
        if monitor.join().unwrap_or(false) {
            Err(cancelled())
        } else {
            result
        }
    })
}

pub fn presence(
    root: &Root,
    exe: &Path,
    revision: &str,
    interactive: bool,
) -> Result<HashMap<String, CredentialPresence>, CliError> {
    let response = request(
        root,
        exe,
        &json!({"operation":"credential-presence","interactive":interactive,"expected":revision}),
        &mut Passive,
    )?;
    let mut result = HashMap::new();
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Entry {
        profile_id: String,
        password: bool,
        ssh_password: bool,
        #[serde(rename = "ssh_private_key")]
        _ssh_private_key: bool,
        ssh_key_passphrase: bool,
        proxy_password: bool,
    }
    for e in serde_json::from_value::<Vec<Entry>>(
        response
            .get("credentials")
            .cloned()
            .unwrap_or_else(|| json!([])),
    )
    .map_err(|_| invalid())?
    {
        result.insert(
            e.profile_id,
            CredentialPresence {
                password: e.password,
                ssh_password: e.ssh_password,
                ssh_key_passphrase: e.ssh_key_passphrase,
                proxy_password: e.proxy_password,
            },
        );
    }
    Ok(result)
}
