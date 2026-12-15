//! Production release operations and development executable publication.
use crate::{
    commands::output,
    management::{Answer, Challenge, CliError},
    service_client::Signals,
};
use data_mate_core::{
    autostart::lifecycle,
    distribution::{self, Engine, KeyError, KeyProvider},
};
use data_mate_storage::Root;
use std::{
    ffi::OsStr,
    io::{self, IsTerminal, Write},
    os::{
        fd::{AsRawFd, BorrowedFd},
        unix::process::CommandExt,
    },
    path::Path,
    process::Command,
    time::Duration,
};
const VERSION: &str = env!("DATA_MATE_BUILD_VERSION");
fn fail(msg: impl ToString) -> CliError {
    let s = msg.to_string();
    CliError {
        code: if s == "cancelled" || s == "context canceled" {
            130
        } else {
            1
        },
        message: s,
    }
}
fn invalid(msg: &str) -> CliError {
    CliError {
        code: 2,
        message: msg.into(),
    }
}
fn quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\"'\"'"))
}
fn flag(args: &[&OsStr], name: &str) -> bool {
    let mut result = false;
    for a in args.iter().filter_map(|a| a.to_str()) {
        if a == name || a.strip_suffix("=true") == Some(name) {
            result = true;
        } else if a.strip_suffix("=false") == Some(name) {
            result = false;
        }
    }
    result
}
fn run(
    root: &Root,
    exe: &Path,
    cmd: &str,
    args: &[&OsStr],
    cancel: BorrowedFd<'_>,
) -> Result<(), CliError> {
    let tty = io::stdin().is_terminal() && io::stderr().is_terminal();
    let keys = KeyProvider {
        interactive: tty,
        cancel,
        challenge: &|create, attempt| match crate::terminal::challenge(
            Challenge {
                kind: if create { "create" } else { "unlock" }.into(),
                attempt,
            },
            cancel,
        ) {
            Answer::Password(p) => Ok(p),
            Answer::Cancel(e) if e.code == 130 => Err(KeyError::Cancelled),
            Answer::Cancel(_) => Err(KeyError::Terminal),
            Answer::Invalid => Err(KeyError::Password),
        },
    };
    let purge = flag(args, "--purge");
    if !root.is_production() {
        if cmd == "__install" {
            if let Err(e) = std::fs::create_dir_all(&root.path) {
                return Err(fail(e.kind()));
            }
            if distribution::install_binary(root, exe, cancel).map_err(fail)? {
                writeln!(
                    io::stderr().lock(),
                    "Service restart required: run mcp stop then mcp start."
                )
                .map_err(fail)?;
            }
        } else {
            distribution::uninstall_owned(root, purge, &keys, cancel, || Ok(())).map_err(fail)?;
        }
        return Ok(());
    }
    let shell = if cmd == "__install" {
        distribution::login_shell().unwrap_or_default()
    } else {
        String::new()
    };
    let mut engine =
        Engine::new(root, VERSION, shell.clone(), flag(args, "--no-shell")).map_err(fail)?;
    match cmd {
        "__install" => {
            engine.run(exe, false, false, &keys, cancel).map_err(fail)?;
            output(&format!(
                "Installed Data Mate {VERSION} at {}\nProduction service remains stopped. Run data-mate mcp start when ready.\n",
                root.executable().display()
            ))?;
            if let Some(first) =
                std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                    .map(|p| p.join("data-mate"))
                    .find(|p| {
                        use std::os::unix::fs::PermissionsExt;
                        p.metadata()
                            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                    })
                && first.canonicalize().is_ok_and(|p| p != root.executable())
            {
                writeln!(io::stderr().lock(),"Current PATH resolves another data-mate at {first:?}; activate the loader below or open a new terminal.").map_err(fail)?;
            }
            if matches!(shell.as_str(), "bash" | "zsh") {
                output(&format!(
                    "Activate now: source {}\n",
                    quote(&root.path.join(format!("shell/loader.{shell}")))
                ))?;
            } else {
                output(&format!(
                    "Add {} to PATH.\n",
                    quote(&root.path.ancestors().nth(3).unwrap().join(".local/bin"))
                ))?;
            }
        }
        "upgrade" | "update" => {
            engine.preview(cancel).map_err(fail)?;
            let c = data_mate_core::release::latest(VERSION, cancel).map_err(fail)?;
            let mut child = Command::new(c.path.as_path())
                .arg("__install")
                .process_group(0)
                .spawn()
                .map_err(|_| fail("cannot start verified installer"))?;
            loop {
                let mut fd = libc::pollfd {
                    fd: cancel.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                if unsafe { libc::poll(&mut fd, 1, 25) } > 0 {
                    unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
                    let _ = child.wait();
                    return Err(fail("cancelled"));
                }
                if let Some(status) = child.try_wait().map_err(fail)? {
                    if !status.success() {
                        return Err(fail("distribution operation incomplete; retry the command"));
                    }
                    break;
                }
            }
        }
        _ => {
            if cmd == "uninstall" {
                let paths = engine.preview(cancel).map_err(fail)?;
                let yes = flag(args, "--yes");
                if !yes && !tty {
                    return Err(invalid("noninteractive uninstall requires --yes"));
                }
                writeln!(io::stderr().lock(),"Remove owned production artifacts:\n{}\nPurge saved connections and credentials: {purge}",paths.join("\n")).map_err(fail)?;
                if !yes {
                    let s = crate::terminal::ask("Continue? [y/N]", false)?;
                    if !matches!(s.to_ascii_lowercase().trim(), "y" | "yes") {
                        return Err(fail("cancelled"));
                    }
                }
            }
            engine.run(exe, true, purge, &keys, cancel).map_err(|e| {
                let retry = if root.executable().is_file() {
                    format!(
                        "Retry: {} uninstall --yes{}",
                        quote(&root.executable()),
                        if purge { " --purge" } else { "" }
                    )
                } else if purge {
                    "Rerun the installer with --uninstall --purge.".into()
                } else {
                    "Rerun the installer, then retry uninstall.".into()
                };
                if e == "cancelled" {
                    fail(e)
                } else {
                    fail(format!("{e}\n{retry}"))
                }
            })?;
            output("Production cleanup complete.\n")?;
        }
    }
    Ok(())
}
pub fn dispatch(
    args: &[&OsStr],
    override_path: Option<&Path>,
    production: bool,
) -> Option<Result<(), CliError>> {
    let (cmd, args) = args.split_first()?;
    let cmd = cmd.to_str()?;
    if !matches!(
        cmd,
        "__install" | "__uninstall" | "__cleanup" | "uninstall" | "upgrade" | "update"
    ) {
        return None;
    }
    if !production && !matches!(cmd, "__install" | "__uninstall") {
        return None;
    }
    if args.iter().any(|a| {
        let n = a
            .to_str()
            .unwrap_or_default()
            .split('=')
            .next()
            .unwrap_or_default();
        !matches!(
            (cmd, n),
            ("__uninstall" | "__cleanup" | "uninstall", "--purge")
                | ("uninstall", "--yes")
                | ("__install", "--no-shell")
        )
    }) {
        return None;
    }
    Some((|| {
        let exe = std::env::current_exe().map_err(fail)?;
        let root = Root::resolve(production, override_path, &exe)?;
        let signals = Signals::new()?;
        lifecycle::with_cancellation(
            Some(signals.fd()),
            Duration::from_secs(if cmd == "upgrade" || cmd == "update" {
                1800
            } else {
                360
            }),
            |fd| Ok(run(&root, &exe, cmd, args, fd)),
        )
        .map_err(|_| fail("cancelled"))?
    })())
}
