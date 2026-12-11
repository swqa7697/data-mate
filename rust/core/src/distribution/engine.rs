use super::{
    Effect, Failure, Operations, install, install_binary, installation, shell, uninstall,
    uninstall_owned,
};
use data_mate_storage::{FILE_MISSING, Root};
use data_mate_vault::provider::Provider;
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read},
    os::{
        fd::{AsRawFd, BorrowedFd},
        unix::ffi::OsStrExt,
    },
    path::{Component, Path, PathBuf},
};

const CONFLICT: &str =
    "distribution ownership conflict; preserve state and retry after reconciliation";
#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct ArtifactFile {
    hash: String,
    target: String,
    mode: u32,
    device: u64,
    inode: u64,
}
#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Artifact {
    path: PathBuf,
    file: ArtifactFile,
}
#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Directory {
    path: PathBuf,
    device: u64,
    inode: u64,
}
#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct OldChange {
    path: PathBuf,
    stage: PathBuf,
    backup: PathBuf,
    before: Option<ArtifactFile>,
    after: ArtifactFile,
    external: bool,
}
#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Inventory {
    version: u8,
    installation: String,
    root: PathBuf,
    environment: String,
    release: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    phase: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    artifacts: Vec<Artifact>,
    blocks: Vec<shell::Block>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    changes: Vec<OldChange>,
    #[serde(skip_serializing_if = "String::is_empty")]
    previous_release: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    previous_blocks: Vec<shell::Block>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    directories: Vec<Directory>,
    #[serde(skip_serializing_if = "Option::is_none")]
    helper: Option<Artifact>,
    #[serde(skip_serializing_if = "Option::is_none")]
    helper_signature: Option<Artifact>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    purge: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    terminal: bool,
}
pub struct Engine<'a> {
    root: &'a Root,
    home: PathBuf,
    command: PathBuf,
    terminal: PathBuf,
    inv: Inventory,
    version: &'a str,
    shell: String,
    no_shell: bool,
}
fn ordinary(e: io::Error) -> String {
    e.kind().to_string()
}
fn clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for p in path.components() {
        if p == Component::ParentDir {
            out.pop();
        } else {
            out.push(p)
        }
    }
    out
}
impl<'a> Engine<'a> {
    pub fn new(
        root: &'a Root,
        version: &'a str,
        shell: String,
        no_shell: bool,
    ) -> Result<Self, String> {
        if !root.is_production() {
            return Err(CONFLICT.into());
        }
        let home = root.path.ancestors().nth(3).ok_or(CONFLICT)?.to_owned();
        if home.join(".local/share/data-mate") != root.path {
            return Err(CONFLICT.into());
        }
        Ok(Self {
            root,
            command: home.join(".local/bin/data-mate"),
            terminal: home.join(".data-mate-cleanup.json"),
            home,
            inv: Inventory::default(),
            version,
            shell,
            no_shell,
        })
    }
    fn paths(&self) -> Vec<PathBuf> {
        let mut p = vec![
            self.command.clone(),
            self.root.executable(),
            self.root.path.join("bin/data-mate.sig"),
        ];
        for sh in ["bash", "zsh"] {
            for n in ["loader", "completion"] {
                p.push(self.root.path.join(format!("shell/{n}.{sh}")));
            }
        }
        p
    }
    fn read(&mut self) -> Result<bool, String> {
        let path = self.root.path.join("distribution.json");
        let file = match File::open(path).or_else(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                File::open(&self.terminal)
            } else {
                Err(e)
            }
        }) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.inv = Inventory::default();
                return Ok(false);
            }
            Err(e) => return Err(ordinary(e)),
        };
        let mut bytes = vec![];
        file.take((1 << 20) + 1)
            .read_to_end(&mut bytes)
            .map_err(ordinary)?;
        if bytes.len() > 1 << 20 {
            return Err(CONFLICT.into());
        }
        crate::json::validate(&bytes, 64).map_err(|_| CONFLICT)?;
        let v: Inventory = serde_json::from_slice(&bytes).map_err(|_| CONFLICT)?;
        if v.version != 1
            || v.root != self.root.path
            || v.environment != "production"
            || !data_mate_storage::valid_uuid(&v.installation)
            || v.changes.len() > 32
            || v.blocks.len() > 8
            || v.previous_blocks.len() > 8
            || v.artifacts.len() > 32
            || v.directories.len() > 16
        {
            return Err(CONFLICT.into());
        }
        self.inv = v;
        Ok(true)
    }
    fn save(&self) -> Result<(), String> {
        installation::publish(
            &self.root.path.join("distribution.json"),
            &serde_json::to_vec(&self.inv).map_err(|_| CONFLICT)?,
            0o600,
        )
        .map_err(ordinary)
    }
    fn check_link(&self) -> Result<bool, String> {
        let target = match fs::read_link(&self.command) {
            Ok(p) => p,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => {
                return Err(format!(
                    "cannot use command entry {:?}: {}",
                    self.command,
                    ordinary(e)
                ));
            }
        };
        if clean(&self.command.parent().ok_or(CONFLICT)?.join(target)) != self.root.executable() {
            return Err(CONFLICT.into());
        }
        Ok(true)
    }
    fn legacy(&self, recover: bool) -> Result<(), String> {
        let paths = self.paths();
        for c in &self.inv.changes {
            let external = c.external
                && shell::valid(&c.path)
                && self
                    .inv
                    .blocks
                    .iter()
                    .chain(&self.inv.previous_blocks)
                    .any(|b| b.path == c.path);
            if !external && !paths.contains(&c.path) {
                continue;
            }
            for p in [&c.stage, &c.backup] {
                if p.parent() != c.path.parent()
                    || !p
                        .file_name()
                        .is_some_and(|n| n.as_bytes().starts_with(b".data-mate."))
                {
                    continue;
                }
                if recover {
                    if external
                        && p == &c.backup
                        && p.extension() == Some(OsStr::new("rollback"))
                        && c.path
                            .symlink_metadata()
                            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
                        && p.symlink_metadata().is_ok()
                    {
                        fs::rename(p, &c.path).map_err(ordinary)?;
                    }
                } else {
                    installation::remove_file(p).map_err(ordinary)?;
                }
            }
        }
        if recover {
            return Ok(());
        }
        if let Some(h) = &self.inv.helper
            && let Some(dir) = h.path.parent()
            && dir.parent()
                == Some(Path::new(if cfg!(target_os = "macos") {
                    "/private/tmp"
                } else {
                    "/tmp"
                }))
            && dir
                .file_name()
                .is_some_and(|p| p.as_bytes().starts_with(b"data-mate-cleanup-"))
            && h.path.file_name() == Some(OsStr::new("data-mate"))
        {
            installation::remove_file(&h.path).map_err(ordinary)?;
            if let Some(sig) = &self.inv.helper_signature
                && sig.path == dir.join("data-mate.sig")
            {
                installation::remove_file(&sig.path).map_err(ordinary)?;
            }
            installation::remove_empty(dir).map_err(ordinary)?;
        }
        if self.inv.terminal {
            installation::remove_file(&self.terminal).map_err(ordinary)?;
            installation::remove_file(&self.home.join(".data-mate-cleanup.lock"))
                .map_err(ordinary)?;
        }
        Ok(())
    }
    fn published(&mut self, cancel: BorrowedFd<'_>) -> Result<(), String> {
        let s = self.root.installation(true).map_err(|e| e.to_string())?;
        let id = s
            .lifecycle(Some(cancel))
            .map_err(|e| e.to_string())?
            .identity()
            .installation_id
            .clone();
        if !self.inv.installation.is_empty() && id != self.inv.installation {
            return Err(CONFLICT.into());
        }
        self.legacy(false)?;
        installation::remove_file(&self.root.path.join("bin/data-mate.sig")).map_err(ordinary)?;
        let mut blocks = std::mem::take(&mut self.inv.blocks);
        blocks.append(&mut self.inv.previous_blocks);
        self.inv = Inventory {
            version: 1,
            installation: id,
            root: self.root.path.clone(),
            environment: "production".into(),
            release: self.version.into(),
            blocks,
            ..Default::default()
        };
        self.save()
    }
    fn shell(&mut self) -> Result<(), String> {
        if let Err(e) = shell::loaders(&self.home, &self.root.path) {
            eprintln!("Warning: cannot install shell loader: {e}");
        }
        if self.no_shell {
            return Ok(());
        }
        let paths = match shell::paths(&self.home, &self.shell) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("Warning: {e}");
                return Ok(());
            }
        };
        let mut changes = vec![];
        for p in paths {
            match shell::change(
                &p,
                Some(&self.root.path.join(format!("shell/loader.{}", self.shell))),
            ) {
                Ok(Some(c)) => {
                    changes.push(c);
                    if !self.inv.blocks.iter().any(|b| b.path == p) {
                        self.inv.blocks.push(shell::Block::new(p));
                    }
                }
                Ok(None) => {}
                Err(e) => eprintln!("Warning: cannot update shell startup file {p:?}: {e}"),
            }
        }
        self.save()?;
        for c in changes {
            if let Err(e) = c.write() {
                eprintln!("Warning: cannot update shell startup file: {e}");
            }
        }
        Ok(())
    }
    fn cleanup_files(&self) -> Result<(), String> {
        self.legacy(true)?;
        for b in self.inv.blocks.iter().chain(&self.inv.previous_blocks) {
            if let Err(e) =
                shell::change(&b.path, None).and_then(|v| v.map_or(Ok(()), |c| c.write()))
            {
                eprintln!("Warning: cannot remove shell block at {:?}: {e}", b.path);
            }
        }
        match self.check_link() {
            Ok(true) => {
                installation::remove_file(&self.command).map_err(ordinary)?;
            }
            Err(e) => eprintln!("Warning: {e}"),
            Ok(false) => {}
        }
        for p in self.paths().iter().skip(2) {
            installation::remove_file(p).map_err(ordinary)?;
        }
        installation::remove_empty(&self.root.path.join("shell")).map_err(ordinary)?;
        self.legacy(false)
    }
    pub fn preview(&mut self, cancel: BorrowedFd<'_>) -> Result<Vec<String>, String> {
        self.read()?;
        let mut p: Vec<_> = self
            .paths()
            .iter()
            .map(|p| p.display().to_string())
            .collect();
        match self.root.path.join("autostart.json").symlink_metadata() {
            Ok(_) => p.push("MCP login task registered for this OS user".into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(ordinary(e)),
        }
        p.extend(
            self.inv
                .blocks
                .iter()
                .filter(|b| shell::valid(&b.path))
                .map(|b| format!("{} (Data Mate shell block)", b.path.display())),
        );
        match self.root.installation(false) {
            Ok(_) => p.extend(
                crate::agent::cleanup_locations(self.root, Some(cancel))
                    .map_err(|_| CONFLICT)?
                    .iter()
                    .map(|p| format!("{} (owned agent registration)", p.display())),
            ),
            Err(e)
                if e == FILE_MISSING
                    || e == data_mate_storage::PENDING
                    || e.message == "installation purge is pending" => {}
            Err(e) => return Err(e.to_string()),
        }
        p.push(format!(
            "{} (saved connections and credentials retained unless --purge)",
            self.root.path.display()
        ));
        Ok(p)
    }
    pub fn run(
        &mut self,
        candidate: &Path,
        remove: bool,
        purge: bool,
        keys: &impl Provider,
        cancel: BorrowedFd<'_>,
    ) -> Result<(), String> {
        let root = self.root.path.clone();
        let cmd = self.command.clone();
        let exe = self.root.executable();
        let version = self.version;
        let p = [root.as_path(), &exe, &cmd, candidate];
        let mut ops = Native {
            engine: self,
            keys,
            cancel,
            purge,
            error: None,
        };
        let result = if remove {
            uninstall(&p, purge, &mut ops)
        } else {
            install(&p, version.as_bytes(), &mut ops)
        };
        result.map_err(|e| match e {
            Failure::Adapter => ops.error.unwrap_or(CONFLICT.into()),
            Failure::Release => "release verification failed; installation preserved".into(),
            Failure::Purging => "installation purge is pending".into(),
            Failure::Stale => "installation changed; reopen before retrying".into(),
            Failure::Directory(p, n) => format!(
                "cannot use installation directory {p:?}: {}",
                io::Error::from_raw_os_error(n)
            ),
            Failure::Io(n) => ordinary(io::Error::from_raw_os_error(n)),
            Failure::Conflict => CONFLICT.into(),
        })
    }
}
struct Native<'t, 'r, 'fd, P> {
    engine: &'t mut Engine<'r>,
    keys: &'t P,
    cancel: BorrowedFd<'fd>,
    purge: bool,
    error: Option<String>,
}
impl<P: Provider> Operations for Native<'_, '_, '_, P> {
    fn call(&mut self, which: Effect, arg: &[u8]) -> Result<Vec<u8>, Failure> {
        let e = &mut self.engine;
        let mut action = || -> Result<Vec<u8>, String> {
            match which {
                Effect::Receipt => {
                    let exists = e.read()?;
                    return serde_json::to_vec(&serde_json::json!({"exists":exists,"release":e.inv.release,"purging":e.inv.purge || e.inv.phase=="purging"})).map_err(|_|CONFLICT.into());
                }
                Effect::CheckCommand => {
                    e.check_link()?;
                }
                Effect::CheckIdentity => {
                    if !e.inv.installation.is_empty() {
                        match e.root.installation(true) {
                            Ok(s) => {
                                let l =
                                    s.lifecycle(Some(self.cancel)).map_err(|e| e.to_string())?;
                                if l.identity().installation_id != e.inv.installation
                                    || l.identity().purging
                                {
                                    return Err(CONFLICT.into());
                                }
                            }
                            Err(FILE_MISSING) => {}
                            Err(x) => return Err(x.to_string()),
                        }
                    }
                }
                Effect::Wait => {
                    let mut fd = libc::pollfd {
                        fd: self.cancel.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    if unsafe { libc::poll(&mut fd, 1, 10) } != 0 {
                        return Err("cancelled".into());
                    }
                }
                Effect::BeforePublish => e.legacy(true)?,
                Effect::Publish => {
                    install_binary(e.root, Path::new(OsStr::from_bytes(arg)), self.cancel)?;
                }
                Effect::ReceiptAfterPublish => e.published(self.cancel)?,
                Effect::Shell => e.shell()?,
                Effect::CleanLegacy => e.legacy(false)?,
                Effect::CleanupResources => {
                    uninstall_owned(e.root, self.purge, self.keys, self.cancel, || {
                        e.cleanup_files()
                    })?
                }
                Effect::SaveRetained => {
                    if !e.inv.installation.is_empty() {
                        let old = std::mem::take(&mut e.inv);
                        e.inv = Inventory {
                            version: old.version,
                            installation: old.installation,
                            root: old.root,
                            environment: old.environment,
                            release: old.release,
                            blocks: old.blocks,
                            purge: old.purge,
                            ..Default::default()
                        };
                        e.save()?;
                    }
                }
            }
            Ok(vec![])
        };
        action().map_err(|e| {
            self.error = Some(e);
            Failure::Adapter
        })
    }
}
