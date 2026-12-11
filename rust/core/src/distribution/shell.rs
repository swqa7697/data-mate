use crate::installation::{publish, replace_block};
use serde::{Deserialize, Serialize};
use std::{
    ffi::CStr,
    fs::{self, OpenOptions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
pub fn login_shell() -> Option<String> {
    let mut b = vec![0; 65536];
    let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut out = std::ptr::null_mut();
    if unsafe {
        libc::getpwuid_r(
            libc::geteuid(),
            pwd.as_mut_ptr(),
            b.as_mut_ptr(),
            b.len(),
            &mut out,
        )
    } != 0
        || out.is_null()
    {
        return None;
    }
    let p = unsafe { pwd.assume_init() };
    if p.pw_shell.is_null() {
        return None;
    }
    Path::new(unsafe { CStr::from_ptr(p.pw_shell) }.to_str().ok()?)
        .file_name()?
        .to_str()
        .map(str::to_owned)
}
pub(super) fn quote(s: &Path) -> String {
    format!("'{}'", s.to_string_lossy().replace('\'', "'\"'\"'"))
}
#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Block {
    pub path: PathBuf,
    #[serde(skip_serializing_if = "String::is_empty")]
    text: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    created: bool,
}
pub(super) fn valid(path: &Path) -> bool {
    path.is_absolute()
        && !path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        && matches!(
            path.file_name().and_then(|n| n.to_str()),
            Some(".bashrc" | ".bash_profile" | ".bash_login" | ".profile" | ".zshrc")
        )
}
pub(super) fn loaders(home: &Path, root: &Path) -> io::Result<()> {
    fs::create_dir_all(root.join("shell"))?;
    for (sh, template, completion, read) in [
        (
            "bash",
            include_str!("loader.bash"),
            include_bytes!("../../../../internal/cli/completion_scripts/bash").as_slice(),
            "-n 36",
        ),
        (
            "zsh",
            include_str!("loader.zsh"),
            include_bytes!("../../../../internal/cli/completion_scripts/zsh").as_slice(),
            "-k 36 -u 0",
        ),
    ] {
        let c = root.join(format!("shell/completion.{sh}"));
        publish(&c, completion, 0o600)?;
        let mut script = String::new();
        let mut tail = template;
        while let Some(i) = tail.find('@') {
            script.push_str(&tail[..i]);
            tail = &tail[i..];
            let Some(j) = tail[1..].find('@') else { break };
            let value = match &tail[..j + 2] {
                "@BIN@" => quote(&home.join(".local/bin")),
                "@ROOT@" => quote(root),
                "@MARKER@" => quote(&root.join("autostart.notice")),
                "@EXECUTABLE@" => quote(&root.join("bin/data-mate")),
                "@COMPLETION@" => quote(&c),
                "@READ_LIMIT@" => read.into(),
                _ => {
                    script.push('@');
                    tail = &tail[1..];
                    continue;
                }
            };
            script.push_str(&value);
            tail = &tail[j + 2..]
        }
        script.push_str(tail);
        publish(
            &root.join(format!("shell/loader.{sh}")),
            script.as_bytes(),
            0o600,
        )?;
    }
    Ok(())
}
pub(super) fn paths(home: &Path, shell: &str) -> Result<Vec<PathBuf>, String> {
    if shell == "zsh" {
        let p = std::env::var_os("ZDOTDIR")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .unwrap_or(home.to_owned());
        if !p.is_absolute() {
            return Err("ZDOTDIR must be an absolute path".into());
        }
        Ok(vec![p.join(".zshrc")])
    } else if shell == "bash" {
        Ok(vec![
            home.join(".bashrc"),
            [".bash_profile", ".bash_login", ".profile"]
                .iter()
                .map(|n| home.join(n))
                .find(|p| p.symlink_metadata().is_ok())
                .unwrap_or(home.join(".bash_profile")),
        ])
    } else {
        Err(format!("shell integration unavailable for {shell:?}"))
    }
}
pub(super) struct Change {
    path: PathBuf,
    raw: Vec<u8>,
    mode: u32,
}
impl Change {
    pub fn write(self) -> io::Result<()> {
        let target = match self.path.canonicalize() {
            Ok(p) => {
                OpenOptions::new().write(true).open(&p)?;
                p
            }
            Err(e)
                if e.kind() == io::ErrorKind::NotFound
                    && fs::symlink_metadata(&self.path)
                        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound) =>
            {
                self.path
            }
            Err(e) => return Err(e),
        };
        publish(&target, &self.raw, self.mode)
    }
}
pub(super) fn change(path: &Path, loader: Option<&Path>) -> io::Result<Option<Change>> {
    if !valid(path) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let (raw, mode) = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
    {
        Ok(f) => {
            let m = f.metadata()?;
            if !m.is_file() {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            let mut data = vec![];
            f.take((1 << 20) + 1).read_to_end(&mut data)?;
            if data.len() > 1 << 20 {
                return Err(io::ErrorKind::FileTooLarge.into());
            }
            (data, m.mode() & 0o777)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (vec![], 0o600),
        Err(e) => return Err(e),
    };
    let block = loader
        .map(|p| {
            format!(
                "# >>> Data Mate >>>\n[ ! -r {q} ] || source {q}\n# <<< Data Mate <<<\n",
                q = quote(p)
            )
        })
        .unwrap_or_default();
    let updated = replace_block(&raw, block.as_bytes()).ok_or(io::ErrorKind::InvalidData)?;
    Ok((updated != raw || loader.is_some()).then_some(Change {
        path: path.to_owned(),
        raw: updated,
        mode,
    }))
}
impl Block {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            ..Default::default()
        }
    }
}
