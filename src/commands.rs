//! Commands that can run without the management service.
use crate::{
    management::{self, CliError},
    service_client,
};
use data_mate_storage::{Error, Root};
use serde::Serialize;
use std::{
    collections::HashMap,
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{self, IsTerminal, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
};

const PRODUCTION: &str = "production";
const VERSION: &str = env!("DATA_MATE_BUILD_VERSION");
const WRITE_ERROR: Error = Error {
    code: 1,
    message: "cannot write output",
};

pub(crate) fn output(text: &str) -> Result<(), Error> {
    io::stdout().lock().write_all(text.as_bytes()).map_err(|e| {
        if e.kind() == io::ErrorKind::BrokenPipe {
            // The original CLI terminates on SIGPIPE when stdout loses its reader.
            // Restore this behavior only after a write to stdout returns EPIPE.
            // SAFETY: The set is local and the signal number is valid.
            unsafe {
                let mut signals = std::mem::zeroed();
                libc::sigemptyset(&mut signals);
                libc::sigaddset(&mut signals, libc::SIGPIPE);
                libc::signal(libc::SIGPIPE, libc::SIG_DFL);
                libc::pthread_sigmask(libc::SIG_UNBLOCK, &signals, std::ptr::null_mut());
                libc::raise(libc::SIGPIPE);
            }
        }
        WRITE_ERROR
    })
}

#[derive(Serialize)]
struct ReleaseMetadata {
    format: u8,
    version: &'static str,
    platform: &'static str,
    #[cfg(target_os = "macos")]
    minimum_macos: &'static str,
    #[cfg(target_os = "linux")]
    minimum_glibc: &'static str,
    store_schema: u8,
    inventory_schema: u8,
}

fn metadata(text: bool) -> Result<(), Error> {
    let info = ReleaseMetadata {
        format: 1,
        version: VERSION,
        store_schema: 1,
        inventory_schema: 1,
        #[cfg(target_os = "macos")]
        platform: "darwin_arm64",
        #[cfg(target_os = "macos")]
        minimum_macos: "15.0",
        #[cfg(target_os = "linux")]
        platform: "linux_amd64",
        #[cfg(target_os = "linux")]
        minimum_glibc: "2.39",
    };
    let s = if text {
        #[cfg(target_os = "macos")]
        let minimum = ("minimum_macos", info.minimum_macos);
        #[cfg(target_os = "linux")]
        let minimum = ("minimum_glibc", info.minimum_glibc);
        format!(
            "format={}\nversion={}\nplatform={}\n{}={}\nstore_schema={}\ninventory_schema={}\n",
            info.format,
            info.version,
            info.platform,
            minimum.0,
            minimum.1,
            info.store_schema,
            info.inventory_schema
        )
    } else {
        let mut json = serde_json::to_string(&info).map_err(|_| WRITE_ERROR)?;
        json.push('\n');
        json
    };
    output(&s).map_err(|_| Error {
        code: 1,
        message: "cannot write release metadata",
    })
}

pub fn dispatch(args: &[OsString], override_path: Option<&Path>) -> Option<Result<(), CliError>> {
    let args: Vec<&OsStr> = args.iter().map(OsString::as_os_str).collect();
    let production = env!("DATA_MATE_BUILD_ENVIRONMENT") == PRODUCTION;
    if let Some(result) = crate::distribute::dispatch(&args, override_path, production) {
        return Some(result);
    }
    if let Some(result) = crate::lifecycle::dispatch(&args, override_path, production) {
        return Some(result);
    }
    if production && let Some(result) = crate::autostart::dispatch(&args, override_path) {
        return Some(result);
    }
    if matches!(args.as_slice(), [cmd] if *cmd=="version") {
        let dirty = if env!("DATA_MATE_BUILD_DIRTY") == "true" {
            " (dirty)"
        } else {
            ""
        };
        return Some(output(&format!("data-mate {VERSION}{dirty}\n")).map_err(Into::into));
    }
    if production && args.first().is_some_and(|s| *s == "__release-metadata") {
        return match args.as_slice() {
            [_] => Some(metadata(false).map_err(Into::into)),
            [_, flag] if *flag == "--text" || *flag == "--text=true" => {
                Some(metadata(true).map_err(Into::into))
            }
            [_, flag] if *flag == "--text=false" => Some(metadata(false).map_err(Into::into)),
            _ => None,
        };
    }
    let [group, action, tail @ ..] = &args[..] else {
        return None;
    };
    if *group == "db"
        && matches!(
            action.to_str(),
            Some("add" | "edit" | "remove" | "rm" | "import")
        )
    {
        let exe = match env::current_exe() {
            Ok(p) => p,
            Err(_) => {
                return Some(Err(Error {
                    code: 1,
                    message: "cannot locate executable",
                }
                .into()));
            }
        };
        return crate::db_mutation::run(
            || Root::resolve(production, override_path, &exe),
            &exe,
            action.to_str()?,
            tail,
            &mut management::Passive,
        );
    }
    if *group == "db" && (*action == "test" || *action == "describe") {
        let options = crate::diagnostics::Options::parse(*action == "describe", tail)?;
        return Some((|| {
            let exe = env::current_exe().map_err(|_| Error {
                code: 1,
                message: "cannot locate executable",
            })?;
            let root = Root::resolve(production, override_path, &exe)?;
            crate::diagnostics::run(&root, &exe, options)
        })());
    }
    let list = *group == "db" && (*action == "list" || *action == "ls");
    let export = *group == "db" && *action == "export";
    let bridge = *group == "mcp" && *action == "bridge";
    if !(list || export || bridge) {
        return None;
    }
    let mut json = false;
    let mut yes = false;
    let mut destination = None;
    let mut positional = false;
    for &arg in tail {
        if export && !positional && arg == "--" {
            positional = true;
            continue;
        }
        if positional && destination.is_none() {
            destination = Some(Path::new(arg));
            continue;
        }
        match arg.to_str() {
            Some("--json" | "--json=true") if list => json = true,
            Some("--json=false") if list => json = false,
            Some("--yes" | "--yes=true") if export => yes = true,
            Some("--yes=false") if export => yes = false,
            _ if export && !arg.as_bytes().starts_with(b"-") && destination.is_none() => {
                destination = Some(Path::new(arg))
            }
            _ => return None,
        }
    }
    if export && destination.is_none() {
        return None;
    }
    let exe = match env::current_exe() {
        Ok(exe) => exe,
        Err(_) => {
            return Some(Err(Error {
                code: 1,
                message: "cannot locate executable",
            }
            .into()));
        }
    };
    let root = match Root::resolve(production, override_path, &exe) {
        Ok(root) => root,
        Err(err) => return Some(Err(err.into())),
    };
    if bridge {
        return Some(service_client::bridge(&root, &exe).map_err(Into::into));
    }
    let snapshot = match root.preview() {
        Ok(snapshot) => snapshot,
        Err(err) => return Some(Err(err.into())),
    };
    if let Some(path) = destination {
        let terminal = io::stdin().is_terminal() && io::stderr().is_terminal();
        let existing = match fs::symlink_metadata(path) {
            Ok(m) if m.is_dir() => {
                return Some(Err(Error {
                    code: 2,
                    message: "export path is a directory",
                }
                .into()));
            }
            Ok(_) => true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(_) => {
                return Some(Err(Error {
                    code: 2,
                    message: "cannot access export path",
                }
                .into()));
            }
        };
        if existing && !yes {
            if !terminal {
                return Some(Err(Error {
                    code: 2,
                    message: "export file exists; pass --yes to replace it",
                }
                .into()));
            }
            if let Err(err) = crate::terminal::overwrite() {
                return Some(Err(err));
            }
        }
        let presence = if snapshot.requires_credential_presence() {
            match management::presence(&root, &exe, &snapshot.revision, terminal) {
                Ok(p) => p,
                Err(err) => return Some(Err(err)),
            }
        } else {
            HashMap::new()
        };
        return Some(
            snapshot
                .export(path, existing, &presence)
                .and_then(|s| {
                    output(&s).map_err(|_| Error {
                        code: 1,
                        message: "export written; cannot write output",
                    })
                })
                .map_err(Into::into),
        );
    }
    Some(
        snapshot
            .list(json)
            .and_then(|s| output(&s))
            .map_err(Into::into),
    )
}
