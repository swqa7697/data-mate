//! User-scope MCP registration under the installation lifecycle lease.
use super::{Action, AdapterEffects, Registration, State};
use data_mate_storage::{FILE_MISSING, Identity, Lifecycle, Root};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    os::fd::{AsRawFd, BorrowedFd},
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Error {
    Inspection,
    Partial,
    Conflict,
    Cancelled,
}
#[derive(Debug, Serialize)]
pub struct Status {
    pub name: &'static str,
    pub state: &'static str,
}
impl State {
    fn label(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Conflict => "conflict",
            Self::Disabled => "disabled",
            Self::Ready => "ready",
            Self::Failed => "failed",
            Self::Unavailable => "unavailable",
        }
    }
}
const RECORD: &str = "registrations.json";
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    agent: String,
    config: PathBuf,
    name: String,
    command: PathBuf,
    args: Vec<String>,
    fingerprint: String,
    phase: String,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Ownership {
    version: u8,
    installation: String,
    root: PathBuf,
    digest: String,
    entries: Vec<Entry>,
}
fn fingerprint(value: &Value) -> String {
    let mut v = value.clone();
    v.sort_all_objects();
    format!(
        "{:x}",
        Sha256::digest(data_mate_storage::go_json(&v).expect("JSON value"))
    )
}
struct Target {
    name: String,
    args: Vec<String>,
}
impl Target {
    fn new(root: &Root) -> Self {
        let mut args = vec!["mcp".to_string(), "bridge".to_string()];
        let name = if root.is_production() {
            "data-mate".to_string()
        } else {
            args.extend([
                "--root".to_string(),
                root.path.to_string_lossy().into_owned(),
            ]);
            format!("data-mate-dev-{}", &root.digest[..16])
        };
        Self { name, args }
    }
    fn desired(&self, client: &str, exe: &Path) -> Value {
        match client {
            "kilo" | "opencode" => return super::opencode::desired(client, exe, &self.args),
            "hermes" => return super::hermes::desired(exe, &self.args),
            "grok" => return super::grok::desired(exe, &self.args),
            _ => {}
        }
        let mut desired = json!({"command":exe,"args":self.args});
        if client == "claude" {
            desired["type"] = json!("stdio");
            desired["env"] = json!({});
        }
        desired
    }
}
fn load(
    root: &Root,
    id: &Identity,
    bytes: Result<Vec<u8>, data_mate_storage::Error>,
) -> Result<Ownership, Error> {
    let want = Ownership {
        version: 1,
        installation: id.installation_id.clone(),
        root: root.path.clone(),
        digest: root.digest.clone(),
        entries: vec![],
    };
    if id.root_digest != root.digest {
        return Err(Error::Inspection);
    }
    let b = match bytes {
        Ok(b) => b,
        Err(FILE_MISSING) => return Ok(want),
        Err(_) => return Err(Error::Inspection),
    };
    crate::json::validate(&b, 64).map_err(|_| Error::Inspection)?;
    let o: Ownership = serde_json::from_slice(&b).map_err(|_| Error::Inspection)?;
    if o.version != 1
        || o.root != want.root
        || o.digest != want.digest
        || o.installation != want.installation
        || o.entries.len() > super::CLIENTS.len()
    {
        return Err(Error::Inspection);
    }
    let target = Target::new(root);
    for (i, e) in o.entries.iter().enumerate() {
        if !super::CLIENTS.contains(&e.agent.as_str())
            || o.entries[..i].iter().any(|v| v.agent == e.agent)
            || e.name != target.name
            || e.args != target.args
            || Some(&e.command) != id.executable.as_ref()
            || !e.config.is_absolute()
            || !matches!(&*e.phase, "intent" | "owned")
            || fingerprint(&target.desired(&e.agent, &e.command)) != e.fingerprint
        {
            return Err(Error::Inspection);
        }
    }
    Ok(o)
}
struct Client {
    name: &'static str,
    path: Option<PathBuf>,
    exe: Option<PathBuf>,
    env: Vec<(OsString, OsString)>,
}
impl Client {
    fn detect(name: &'static str, registration_name: &str) -> Self {
        let paths: Vec<_> = env::split_paths(&env::var_os("PATH").unwrap_or_default())
            .filter(|p| p.is_absolute())
            .collect();
        let exe = paths.iter().map(|p| p.join(name)).find(|p| {
            fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        });
        let env = vec![(
            "PATH".into(),
            std::env::join_paths(&paths).unwrap_or_default(),
        )];
        let default = env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute());
        let (key, file) = if name == "codex" {
            ("CODEX_HOME", "config.toml")
        } else {
            ("CLAUDE_CONFIG_DIR", ".claude.json")
        };
        let path = default
            .filter(|_| exe.is_some())
            .and_then(|home| {
                match name {
                    "kilo" | "opencode" => {
                        return super::opencode::path(name, &home, registration_name);
                    }
                    "hermes" => return super::hermes::path(&home),
                    "grok" => return super::grok::path(&home),
                    _ => {}
                }
                let dir = env::var_os(key)
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| {
                        if name == "codex" {
                            home.join(".codex")
                        } else {
                            home
                        }
                    });
                if !dir.is_absolute()
                    || dir
                        .as_os_str()
                        .as_bytes()
                        .iter()
                        .any(|c| matches!(c, b'\n' | b'\r'))
                {
                    return None;
                }
                let mut clean = PathBuf::new();
                for part in dir.components() {
                    if part == std::path::Component::ParentDir {
                        clean.pop();
                    } else {
                        clean.push(part)
                    }
                }
                Some(clean.join(file))
            })
            .filter(|p| {
                p.is_absolute()
                    && !p
                        .as_os_str()
                        .as_bytes()
                        .iter()
                        .any(|b| b.is_ascii_control())
                    && !p.components().any(|c| c == std::path::Component::ParentDir)
            });
        Self {
            name,
            path,
            exe,
            env,
        }
    }
    fn command(&self, entry: &Entry, desired: &Value, add: bool, cancel: i32) -> Result<(), State> {
        let path = self.path.as_deref().ok_or(State::Failed)?;
        match self.name {
            "kilo" | "opencode" => {
                return super::opencode::change(
                    self.name,
                    path,
                    &entry.name,
                    desired,
                    add,
                    self.exe.as_deref(),
                    cancel,
                )
                .map_err(|_| State::Failed);
            }
            "grok" => {
                return super::grok::change(path, &entry.name, desired, add)
                    .map_err(|_| State::Failed);
            }
            _ => {}
        }
        let exe = self.exe.as_deref().ok_or(State::Failed)?;
        if self.name == "hermes" {
            return super::hermes::change(path, &entry.name, desired, add, exe, cancel)
                .map_err(|_| State::Failed);
        }
        let mut c = std::process::Command::new(exe);
        c.current_dir("/")
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .arg("mcp")
            .arg(if add { "add" } else { "remove" });
        if self.name == "claude" {
            if add {
                c.args(["--transport", "stdio"]);
            }
            c.args(["--scope", "user"]);
        }
        c.arg(&entry.name);
        if add {
            c.arg("--").arg(&entry.command).args(&entry.args);
        }
        let out = crate::process::run(
            c,
            cancel,
            std::time::Duration::from_secs(8),
            64 << 10,
            &mut std::io::sink(),
        )
        .map_err(|_| State::Failed)?;
        out.success().then_some(()).ok_or(State::Failed)
    }
}
struct Native<'a, 's, 'r> {
    client: Client,
    desired: &'a Value,
    lease: &'a Lifecycle<'s, 'r>,
    owner: &'a mut Ownership,
    intent: Entry,
    cancel: i32,
    check_layout: bool,
}
impl AdapterEffects for Native<'_, '_, '_> {
    fn call(&mut self, op: Action) -> Result<Vec<u8>, State> {
        let i = self
            .owner
            .entries
            .iter()
            .position(|e| e.agent == self.client.name);
        match op {
            Action::Inspect => {
                let mut s = super::inspect(
                    self.client.path.as_deref().ok_or(State::Failed)?,
                    &self.intent.name,
                    self.client.name,
                )
                .map_err(|_| State::Failed)?;
                if self.check_layout && self.client.name == "opencode" && !s["entry"].is_null() {
                    super::opencode::validate_existing(
                        self.client.name,
                        self.client.path.as_deref().ok_or(State::Failed)?,
                        &self.intent.name,
                        self.client.exe.as_deref().ok_or(State::Failed)?,
                        self.cancel,
                    )
                    .map_err(|_| State::Conflict)?;
                    self.check_layout = false;
                }
                s["fingerprint"] = json!(fingerprint(&s["entry"]));
                return serde_json::to_vec(&s).map_err(|_| State::Failed);
            }
            Action::SaveIntent => {
                if let Some(i) = i {
                    self.owner.entries[i] = self.intent.clone()
                } else {
                    self.owner.entries.push(self.intent.clone())
                }
            }
            Action::SaveOwned => self.owner.entries[i.ok_or(State::Failed)?].phase = "owned".into(),
            Action::Forget => {
                self.owner.entries.remove(i.ok_or(State::Failed)?);
            }
            Action::Add | Action::Remove => {
                self.client.command(
                    &self.intent,
                    self.desired,
                    matches!(op, Action::Add),
                    self.cancel,
                )?;
                return Ok(vec![]);
            }
        }
        self.lease
            .replace(
                RECORD,
                &serde_json::to_vec(self.owner).map_err(|_| State::Failed)?,
            )
            .map_err(|_| State::Failed)?;
        Ok(vec![])
    }
}
fn check_cancel(cancel: Option<BorrowedFd<'_>>) -> Result<(), Error> {
    let Some(fd) = cancel else { return Ok(()) };
    let mut p = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        match unsafe { libc::poll(&mut p, 1, 0) } {
            0 => return Ok(()),
            -1 if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => {
                continue;
            }
            _ => return Err(Error::Cancelled),
        }
    }
}
fn apply(
    root: &Root,
    l: &Lifecycle,
    cancel: Option<BorrowedFd<'_>>,
    remove: bool,
    report: &mut Vec<Status>,
) -> Result<(), Error> {
    check_cancel(cancel)?;
    let id = l.identity();
    let mut owner = load(
        root,
        id,
        l.read(RECORD, data_mate_storage::REGISTRATIONS_LIMIT),
    )?;
    if !remove && (id.purging || id.executable.is_none()) {
        return Err(Error::Partial);
    }
    let target = Target::new(root);
    let mut outcome = Ok(());
    for name in super::CLIENTS {
        check_cancel(cancel)?;
        let mut client = Client::detect(name, &target.name);
        let index = owner.entries.iter().position(|e| e.agent == name);
        if remove && index.is_none() || !remove && client.exe.is_none() {
            if !remove {
                report.push(Status {
                    name,
                    state: "unavailable",
                });
            }
            continue;
        }
        let exe = id.executable.as_deref().ok_or(Error::Partial)?;
        let desired = target.desired(name, exe);
        let mut intent = Entry {
            agent: name.into(),
            config: client.path.clone().unwrap_or_default(),
            name: target.name.clone(),
            command: exe.into(),
            args: target.args.clone(),
            fingerprint: fingerprint(&desired),
            phase: "intent".into(),
        };
        let mut relocated = false;
        let mut phase = String::new();
        if let Some(i) = index {
            let entry = &owner.entries[i];
            phase = entry.phase.clone();
            relocated = Some(&entry.config) != client.path.as_ref();
            if remove {
                intent = entry.clone();
                if relocated {
                    let dir = entry.config.parent().ok_or(Error::Conflict)?;
                    if dir
                        .as_os_str()
                        .as_bytes()
                        .iter()
                        .any(|v| matches!(v, b'\t' | b'\n' | b'\r' | 0))
                    {
                        return Err(Error::Conflict);
                    }
                    client.path = Some(entry.config.clone());
                    if let Some(key) = match name {
                        "codex" => Some("CODEX_HOME"),
                        "claude" => Some("CLAUDE_CONFIG_DIR"),
                        _ => None,
                    } {
                        client.env.retain(|(k, _)| k != OsStr::new(key));
                        client.env.push((key.into(), dir.as_os_str().into()));
                    }
                }
            }
        }
        let r = Registration {
            client: name,
            available: client.exe.is_some()
                || (remove && matches!(name, "kilo" | "opencode" | "grok")),
            desired,
            phase,
            relocated,
            fingerprint: intent.fingerprint.clone(),
        };
        let result = super::reconcile(
            &r,
            remove,
            &mut Native {
                client,
                desired: &r.desired,
                lease: l,
                owner: &mut owner,
                intent,
                cancel: cancel.map_or(-1, |f| f.as_raw_fd()),
                check_layout: !remove,
            },
        );
        report.push(Status {
            name,
            state: result.unwrap_or_else(|e| e).label(),
        });
        if let Err(e) = result {
            check_cancel(cancel)?;
            if remove {
                return Err(if matches!(e, State::Conflict) {
                    Error::Conflict
                } else {
                    Error::Inspection
                });
            }
            outcome = Err(Error::Partial);
        }
    }
    check_cancel(cancel)?;
    outcome
}
pub fn ensure_status(
    root: &Root,
    l: &Lifecycle,
    cancel: Option<BorrowedFd<'_>>,
) -> (Vec<Status>, Option<Error>) {
    let mut states = Vec::new();
    let err = apply(root, l, cancel, false, &mut states).err().map(|e| {
        if e == Error::Cancelled {
            e
        } else {
            Error::Partial
        }
    });
    for name in super::CLIENTS {
        if !states.iter().any(|s| s.name == name) {
            states.push(Status {
                name,
                state: "failed",
            })
        }
    }
    (states, err)
}
pub fn ensure(root: &Root, l: &Lifecycle, cancel: Option<BorrowedFd<'_>>) -> Result<(), Error> {
    apply(root, l, cancel, false, &mut vec![]).map_err(|e| {
        if e == Error::Cancelled {
            e
        } else {
            Error::Partial
        }
    })
}
pub fn remove_owned(
    root: &Root,
    l: &Lifecycle,
    cancel: Option<BorrowedFd<'_>>,
) -> Result<(), Error> {
    apply(root, l, cancel, true, &mut vec![])
}
pub fn cleanup_locations(
    root: &Root,
    cancel: Option<BorrowedFd<'_>>,
) -> Result<Vec<PathBuf>, Error> {
    let store = root.installation(true).map_err(|_| Error::Inspection)?;
    let l = store.read_lease(cancel).map_err(|e| {
        if e.code == 130 {
            Error::Cancelled
        } else {
            Error::Inspection
        }
    })?;
    Ok(load(
        root,
        l.identity(),
        l.read(RECORD, data_mate_storage::REGISTRATIONS_LIMIT),
    )?
    .entries
    .into_iter()
    .map(|e| e.config)
    .collect())
}
pub fn status(root: &Root, cancel: Option<BorrowedFd<'_>>) -> (Vec<Status>, Option<Error>) {
    let target = Target::new(root);
    let state = (|| {
        let store = match root.installation(false) {
            Ok(v) => v,
            Err(FILE_MISSING) => return Ok((PathBuf::new(), None)),
            Err(_) => return Err(Error::Inspection),
        };
        let l = store.read_lease(cancel).map_err(|_| Error::Inspection)?;
        Ok((
            l.identity().executable.clone().unwrap_or_default(),
            Some(load(
                root,
                l.identity(),
                l.read(RECORD, data_mate_storage::REGISTRATIONS_LIMIT),
            )?),
        ))
    })();
    let mut err = state.as_ref().err().copied();
    let status = super::CLIENTS
        .into_iter()
        .map(|name| {
            let client = Client::detect(name, &target.name);
            let s = if client.exe.is_none() {
                State::Unavailable
            } else if let (Ok((exe, o)), Some(path)) = (&state, client.path.as_ref()) {
                if let Ok(v) = super::inspect(path, &target.name, name) {
                    if o.as_ref().is_some_and(|o| {
                        o.entries
                            .iter()
                            .any(|e| e.agent == name && e.config != *path)
                    }) {
                        State::Conflict
                    } else {
                        super::state(
                            &v["entry"],
                            &target.desired(name, exe),
                            name,
                            v["disabled"] == true,
                        )
                    }
                } else {
                    State::Failed
                }
            } else {
                State::Failed
            };
            if matches!(s, State::Failed) {
                err = Some(Error::Inspection)
            }
            Status {
                name,
                state: s.label(),
            }
        })
        .collect();
    (status, check_cancel(cancel).err().or(err))
}
