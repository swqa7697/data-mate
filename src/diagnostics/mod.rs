//! Connection diagnostics and catalog descriptions.
mod description;
mod display;

use crate::management::{self, Answer, Callbacks, Challenge, CliError};
use data_mate_storage::{Root, go_json};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    io::{self, IsTerminal, Write},
    os::fd::BorrowedFd,
    path::Path,
};

#[derive(Default)]
pub struct Options {
    describe: bool,
    json: bool,
    no_pager: bool,
    alias: Option<String>,
}
impl Options {
    pub fn parse(describe: bool, args: &[&OsStr]) -> Option<Self> {
        let mut opts = Self {
            describe,
            ..Default::default()
        };
        let mut positional = false;
        for arg in args {
            if !positional && *arg == "--" {
                positional = true;
                continue;
            }
            if positional {
                opts.alias = Some(arg.to_string_lossy().into_owned());
                continue;
            }
            let raw = arg.to_str()?;
            let (name, val) = raw.split_once('=').unwrap_or((raw, "true"));
            if name == "--json" || (describe && name == "--no-pager") {
                let v = match val {
                    "1" | "t" | "T" | "TRUE" | "true" | "True" => true,
                    "0" | "f" | "F" | "FALSE" | "false" | "False" => false,
                    _ => return None,
                };
                if name == "--json" {
                    opts.json = v;
                } else {
                    opts.no_pager = v;
                }
            } else if raw.starts_with('-') || opts.alias.replace(raw.to_owned()).is_some() {
                return None;
            }
        }
        Some(opts)
    }
}
fn error(code: u8, msg: impl Into<String>) -> CliError {
    CliError {
        code,
        message: msg.into(),
    }
}
#[derive(Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
struct Failure {
    code: String,
    message: String,
    retryable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    sqlstate: Option<String>,
}
#[derive(Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
struct Stage {
    stage: String,
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<Failure>,
}
#[derive(Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
struct ResultRow {
    alias: String,
    ok: bool,
    stage: String,
    stages: Vec<Stage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<Failure>,
}
struct Reports {
    aliases: Vec<String>,
    results: Vec<Option<ResultRow>>,
    display: Option<display::Board>,
}
impl Callbacks for Reports {
    fn diagnostic(&mut self, value: Value) -> Result<(), CliError> {
        let invalid = || {
            error(
                1,
                "cannot save connection state; existing credentials were preserved",
            )
        };
        let r: ResultRow = serde_json::from_value(value).map_err(|_| invalid())?;
        let index = self
            .aliases
            .binary_search(&r.alias)
            .map_err(|_| invalid())?;
        if (!r.ok && r.error.is_none())
            || r.stages.iter().any(|s| !s.ok && s.error.is_none())
            || self.results[index].is_some()
        {
            return Err(invalid());
        }
        if let Some(display) = &self.display {
            display.report(index, r.clone());
        }
        self.results[index] = Some(r);
        Ok(())
    }
    fn challenge(&mut self, prompt: Challenge, cancel: BorrowedFd<'_>) -> Answer {
        if let Some(display) = &self.display {
            display.pause();
        }
        let answer = crate::terminal::challenge(prompt, cancel);
        if let Some(display) = &self.display {
            display.resume();
        }
        answer
    }
}
pub fn run(root: &Root, exe: &Path, opts: Options) -> Result<(), CliError> {
    let mut state = root.preview()?;
    state.connections.sort_by(|a, b| a.alias.cmp(&b.alias));
    let interactive = io::stdin().is_terminal() && io::stderr().is_terminal();
    let mut alias = opts.alias;
    if opts.describe && alias.is_none() {
        if state.connections.is_empty() {
            return Err(error(2, "no saved connections"));
        }
        if !interactive {
            return Err(error(2, "connection alias is required without a terminal"));
        }
        for (i, p) in state.connections.iter().enumerate() {
            writeln!(io::stderr().lock(), "{}. {}", i + 1, p.alias)
                .map_err(|_| error(1, "cannot write selection"))?;
        }
        let choice = crate::terminal::ask("Connection number or alias", false)?;
        alias = Some(
            choice
                .parse::<usize>()
                .ok()
                .and_then(|n| n.checked_sub(1))
                .and_then(|i| state.connections.get(i))
                .map(|p| p.alias.clone())
                .unwrap_or(choice),
        );
    }
    if let Some(a) = alias {
        state.connections.retain(|p| p.alias == a);
        if state.connections.is_empty() {
            return Err(error(2, "connection alias not found"));
        }
    }
    let aliases: Vec<_> = state.connections.iter().map(|p| p.alias.clone()).collect();
    let mut reports = Reports {
        results: vec![None; aliases.len()],
        display: (!opts.json && !aliases.is_empty())
            .then(|| display::Board::start(aliases.clone())),
        aliases,
    };
    if !state.connections.is_empty() {
        let request = if opts.describe {
            let p = &state.connections[0];
            json!({"operation":"describe","interactive":interactive,"expected":state.revision,"profile_id":p.id,"alias":p.alias})
        } else {
            let targets: Vec<_> = state
                .connections
                .iter()
                .map(|p| json!({"profile_id":p.id,"alias":p.alias}))
                .collect();
            json!({"operation":"test","interactive":interactive,"targets":targets})
        };
        let response = management::request(root, exe, &request, &mut reports);
        let display_result = reports.display.take().map(|d| d.finish()).transpose();
        let response = response?;
        display_result?;
        if opts.describe {
            if let Some(f) = response.pointer("/diagnostic/error") {
                let failure: Failure = serde_json::from_value(f.clone())
                    .map_err(|_| error(1, "database description unavailable"))?;
                if failure.code == "CANCELLED" {
                    return Err(error(130, "cancelled"));
                }
                let code = if matches!(failure.code.as_str(), "CONFIG_INVALID" | "INVALID_ARGUMENT")
                {
                    2
                } else {
                    1
                };
                return Err(error(
                    code,
                    format!("{}: {}", failure.code, failure.message),
                ));
            }
            let d = response
                .get("description")
                .filter(|d| d.is_object())
                .ok_or_else(|| error(1, "database description unavailable"))?;
            return description::write(d, opts.json, opts.no_pager);
        }
    }
    let rows: Vec<_> = reports
        .results
        .into_iter()
        .collect::<Option<_>>()
        .ok_or_else(|| error(1, "diagnostic response unavailable"))?;
    let text = if opts.json {
        #[derive(Serialize)]
        struct Report<'a> {
            version: u8,
            results: &'a [ResultRow],
        }
        Some(
            go_json(&Report {
                version: 1,
                results: &rows,
            })? + "\n",
        )
    } else {
        rows.is_empty()
            .then(|| "No saved connections.\n".to_owned())
    };
    if let Some(s) = text {
        crate::commands::output(&s).map_err(|_| error(1, "cannot write diagnostics"))?;
    }
    let mut code = 0;
    for r in rows.iter().filter(|r| !r.ok) {
        match r.error.as_ref().map(|e| e.code.as_str()) {
            Some("CANCELLED") => return Err(error(130, "cancelled")),
            Some("CONFIG_INVALID") => code = 2,
            _ => code = code.max(1),
        }
    }
    if code != 0 {
        return Err(error(code, "one or more connection checks failed"));
    }
    Ok(())
}
