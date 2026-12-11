//! Lifecycle commands for the selected installation.
use crate::{
    commands::output,
    management::{self, CliError},
    service_client::Signals,
};
use data_mate_core::{agent, autostart::lifecycle as login, client::Build, service};
use data_mate_storage::Root;
use serde::Serialize;
use serde_json::json;
use std::{
    ffi::OsStr,
    fmt::Write,
    io::{self, IsTerminal},
    os::fd::BorrowedFd,
    path::Path,
    time::Duration,
};
fn error(code: u8, msg: &str) -> CliError {
    CliError {
        code,
        message: msg.into(),
    }
}
pub fn build(exe: &Path) -> Result<Build, CliError> {
    Build::current(
        exe,
        env!("DATA_MATE_BUILD_VERSION"),
        env!("DATA_MATE_BUILD_REVISION"),
    )
    .map_err(|_| error(2, "invalid or unsafe installation/service state"))
}
pub fn ensure(
    root: &Root,
    build: &Build,
    cancel: BorrowedFd<'_>,
) -> Result<service::Status, CliError> {
    login::with_cancellation(Some(cancel), Duration::from_secs(40), |fd| {
        Ok(service::ensure_management(root, build, fd))
    })
    .map_err(timing_error)?
    .map_err(Into::into)
}
fn timing_error(e: login::Error) -> CliError {
    match e {
        login::Error::Storage(e) if e == data_mate_storage::CANCELLED => error(130, "cancelled"),
        _ => error(1, "service lifecycle operation failed"),
    }
}
fn adapter(e: agent::Error) -> CliError {
    match e {
        agent::Error::Inspection => error(2, "invalid or unsafe installation/service state"),
        agent::Error::Conflict => error(
            1,
            "agent registration changed; existing configuration was preserved",
        ),
        agent::Error::Partial => error(
            1,
            "service is available; agent registration needs attention; retry mcp start after resolving agent configuration",
        ),
        agent::Error::Cancelled => error(130, "cancelled"),
    }
}
fn run(
    root: &Root,
    exe: &Path,
    build: &Build,
    operation: &str,
    json_output: bool,
    production: bool,
    cancel: BorrowedFd<'_>,
) -> Result<(), CliError> {
    let (mut status, mut err) = match operation {
        "start" => (ensure(root, build, cancel)?, None),
        "stop" => (service::stop(root, cancel)?, None),
        _ => {
            let (s, e) = service::inspect(root, build, cancel);
            (s, e.map(Into::into))
        }
    };
    let (agents, agent_err) = if operation == "start" {
        let interactive = io::stdin().is_terminal() && io::stderr().is_terminal();
        #[derive(Default)]
        struct EnableStatus(Option<(bool, String)>);
        impl management::Callbacks for EnableStatus {
            fn failure(&mut self, reply: &serde_json::Value) {
                if let Some(key) = reply["keyset_state"].as_str().filter(|v| !v.is_empty()) {
                    self.0 = Some((
                        reply["mcp_enabled"].as_bool().unwrap_or(false),
                        key.to_owned(),
                    ));
                }
            }
        }
        let mut enabled = EnableStatus::default();
        match management::request_existing(
            root,
            exe,
            &json!({"operation":"enable","interactive":interactive}),
            &mut enabled,
            cancel,
        ) {
            Ok(v) => {
                status.mcp_enabled = v["mcp_enabled"].as_bool().unwrap_or(false);
                status.keyset_state = v["keyset_state"].as_str().unwrap_or("").into();
                let store = root.installation(false)?;
                let lease = store.lifecycle(Some(cancel))?;
                agent::ensure_status(root, &lease, Some(cancel))
            }
            Err(e) => {
                if let Some((mcp, key)) = enabled.0 {
                    status.mcp_enabled = mcp;
                    status.keyset_state = key;
                }
                err = Some(e);
                (
                    agent::CLIENTS
                        .into_iter()
                        .map(|name| agent::Status {
                            name,
                            state: "pending",
                        })
                        .collect(),
                    None,
                )
            }
        }
    } else {
        agent::status(root, Some(cancel))
    };
    if err.is_none() {
        err = agent_err.map(adapter);
    }
    let (autostart, login_error) = login::status(root, Some(cancel));
    if operation == "status" && err.is_none() && login_error.is_some() {
        err = Some(error(2, "invalid or unsafe installation/service state"));
    }
    #[derive(Serialize)]
    struct Report<'a> {
        version: u8,
        state: &'a str,
        agents: &'a [agent::Status],
        mcp_enabled: bool,
        keyset_state: &'a str,
        autostart: &'a login::Status,
        #[serde(skip_serializing_if = "Option::is_none")]
        blocking_owner: &'a Option<service::Owner>,
    }
    let text = if json_output {
        data_mate_storage::go_json(&Report {
            version: 3,
            state: &status.state,
            agents: &agents,
            mcp_enabled: status.mcp_enabled,
            keyset_state: &status.keyset_state,
            autostart: &autostart,
            blocking_owner: &status.blocking_owner,
        })? + "\n"
    } else {
        let name = if production {
            "data-mate".into()
        } else {
            format!("data-mate-dev-{}", &root.digest[..16])
        };
        let mut out = format!(
            "Service: {} (MCP enabled: {}, keyset: {})\nRegistration: {name}\nRoot: {}\n",
            status.state,
            status.mcp_enabled,
            status.keyset_state,
            root.path.display()
        );
        if production {
            out.push_str(&crate::autostart::text(&autostart));
        }
        if let Some(o) = status.blocking_owner {
            writeln!(
                out,
                "Blocked by {} at {}; stop explicitly: {}",
                o.environment,
                data_mate_storage::quoted(&o.root.to_string_lossy()),
                o.stop_command
            )
            .unwrap();
        }
        for a in agents {
            writeln!(out, "{}: {}", a.name, a.state).unwrap();
        }
        out
    };
    output(&text).map_err(|_| error(1, "cannot write service status"))?;
    err.map_or(Ok(()), Err)
}
pub fn dispatch(
    args: &[&OsStr],
    override_path: Option<&Path>,
    production: bool,
) -> Option<Result<(), CliError>> {
    let (op, tail) = match args {
        [cmd, tail @ ..] if *cmd == "__service" => ("__service", tail),
        [group, cmd, tail @ ..]
            if *group == "mcp" && matches!(cmd.to_str(), Some("start" | "stop" | "status")) =>
        {
            (cmd.to_str()?, tail)
        }
        _ => return None,
    };
    let mut json = false;
    let mut nonce = "";
    let mut iter = tail.iter();
    while let Some(arg) = iter.next() {
        match arg.to_str()? {
            "--json" | "--json=true" if op != "__service" => json = true,
            "--json=false" if op != "__service" => json = false,
            "--instance" if op == "__service" => nonce = iter.next()?.to_str()?,
            s if op == "__service" && s.starts_with("--instance=") => nonce = &s[11..],
            _ => return None,
        }
    }
    Some((|| {
        let exe = std::env::current_exe().map_err(|_| error(1, "cannot locate executable"))?;
        let root = Root::resolve(production, override_path, &exe)?;
        let build = build(&exe)?;
        let signals = Signals::new()?;
        if op == "__service" {
            return service::serve(&root, &build, nonce, signals.fd()).map_err(Into::into);
        }
        let timeout = Duration::from_secs(if op == "start" { 345 } else { 45 });
        login::with_cancellation(Some(signals.fd()), timeout, |fd| {
            Ok(run(&root, &exe, &build, op, json, production, fd))
        })
        .map_err(timing_error)?
    })())
}
