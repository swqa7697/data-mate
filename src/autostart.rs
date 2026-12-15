//! Production login registration commands and login-session notices.
mod login;
use crate::{commands::output, management::CliError};
use data_mate_core::autostart::{
    Error as TaskError,
    lifecycle::{self, Error, Outcome, Status},
};
use data_mate_storage::Root;
use serde_json::json;
use std::{ffi::OsStr, path::Path, time::Duration};

fn failure(e: Error) -> CliError {
    let msg = match e {
        Error::Task(TaskError::Conflict) => {
            "login task conflicts with the user service configuration. Check for a modified or disabled Data Mate task. If the user unit directory changed, run data-mate mcp autostart disable and then data-mate mcp autostart enable."
        }
        Error::Task(TaskError::Unavailable) => {
            "cannot access the user service manager for login autostart. Retry in a user session with an available service manager."
        }
        Error::Agent(data_mate_core::agent::Error::Cancelled) => {
            return CliError {
                code: 130,
                message: "cancelled".into(),
            };
        }
        Error::Agent(_) => {
            "agent registration needs attention. Inspect data-mate mcp status and retry data-mate mcp autostart enable after resolving the registration."
        }
        Error::Storage(e) => return e.into(),
        _ => "cannot verify service state",
    };
    CliError {
        code: 1,
        message: msg.into(),
    }
}
fn report(state: &Status, json_output: bool) -> Result<(), CliError> {
    if json_output {
        let report = json!({"version":1,"autostart":state});
        return Ok(output(&format!("{report}\n"))?);
    }
    Ok(output(&text(state))?)
}

pub(crate) fn text(state: &Status) -> String {
    let setting = if state.enabled {
        "enabled"
    } else if state.result == Outcome::Unknown {
        "unknown"
    } else {
        "disabled"
    };
    let result = match state.result {
        Outcome::Waiting => "waiting for the next user session",
        Outcome::Stopped => "stopped for this session",
        Outcome::Recovered => "recovered by manual start",
        Outcome::Starting => "starting",
        Outcome::Failed => "failed",
        Outcome::Succeeded => "succeeded",
        Outcome::Disabled => "disabled",
        Outcome::Unknown => "unknown",
    };
    let mut text = format!("Login autostart: {setting}\n");
    if setting != result {
        text.push_str(&format!("Autostart result: {result}\n"));
    }
    if !state.reason.is_empty() {
        text.push_str(state.reason);
        text.push('\n');
    }
    text
}
fn root(override_path: Option<&Path>) -> Result<Root, CliError> {
    Root::resolve(true, override_path, Path::new("")).map_err(Into::into)
}
pub fn dispatch(args: &[&OsStr], override_path: Option<&Path>) -> Option<Result<(), CliError>> {
    if args.first().is_some_and(|c| *c == "__autostart") {
        let mut id = "";
        let mut flags = args[1..].iter();
        while let Some(flag) = flags.next() {
            match flag.to_str()? {
                "--installation" => id = flags.next()?.to_str()?,
                text if text.starts_with("--installation=") => id = &text[15..],
                _ => return None,
            }
        }
        return Some(login::run(override_path, id));
    }
    if matches!(args,[cmd] if *cmd=="__autostart-notice") {
        let silent = || CliError {
            code: 1,
            message: String::new(),
        };
        return Some((|| {
            let root = root(override_path).map_err(|_| silent())?;
            let line = lifecycle::with_deadline(Duration::from_millis(250), |fd| {
                lifecycle::notice(&root, Some(fd))
            })
            .map_err(|_| silent())?;
            if let Some(line) = line {
                output(&format!("{line}\n")).map_err(|_| silent())?;
            }
            Ok(())
        })());
    }
    let [group, command, action, flags @ ..] = args else {
        return None;
    };
    if *group != "mcp" || *command != "autostart" || (*action != "disable" && *action != "enable") {
        return None;
    }
    let mut json = false;
    for flag in flags {
        match flag.to_str() {
            Some("--json" | "--json=true") => json = true,
            Some("--json=false") => json = false,
            _ => return None,
        }
    }
    Some((|| {
        let root = root(override_path)?;
        let enabled = *action == "enable";
        let signals = crate::service_client::Signals::new()?;
        let state =
            lifecycle::with_cancellation(Some(signals.fd()), Duration::from_secs(45), |fd| {
                lifecycle::configure(&root, enabled, Some(fd), |lease| {
                    data_mate_core::agent::ensure(&root, lease, Some(fd)).map_err(Error::Agent)
                })
            })
            .map_err(failure)?;
        report(&state, json)?;
        if enabled {
            let path = root.path.display().to_string();
            let marker = std::env::var("DATA_MATE_REMINDER_SHELL").unwrap_or_default();
            if [std::process::id(), unsafe { libc::getppid() } as u32]
                .iter()
                .all(|pid| marker != format!("{pid}:{path}"))
            {
                let quote = |suffix: &str| {
                    format!(
                        "'{}'",
                        root.path
                            .join(suffix)
                            .to_string_lossy()
                            .replace(char::from(39), r#"'"'"'"#)
                    )
                };
                use std::io::Write;
                writeln!(std::io::stderr().lock(),"Terminal reminders are inactive in this shell. Load the matching script in your interactive shell startup file:\n  Bash: source {}\n  zsh:  source {}",quote("shell/loader.bash"),quote("shell/loader.zsh")).map_err(|_|CliError{code:1,message:"cannot write shell reminder instructions".into()})?;
            }
        }
        Ok(())
    })())
}
