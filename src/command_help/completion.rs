//! Passive shell completion. Only alias completion can open the profile store.
use super::{
    COMMANDS, children, help_flag,
    parser::{find, kind, parse},
    production, root_flag,
};
use crate::{commands::output, management::CliError};
use data_mate_core::autostart::lifecycle::with_deadline;
use data_mate_storage::Root;
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    path::Path,
    time::Duration,
};

fn aliases(root: Option<&Path>, prefix: &str) -> Vec<String> {
    let Some(r) = std::env::current_exe()
        .ok()
        .and_then(|exe| Root::resolve(production(), root, &exe).ok())
    else {
        return vec![];
    };
    with_deadline(Duration::from_millis(100), |fd| {
        let store = r.installation(false)?;
        let lease = store.read_lease(Some(fd))?;
        let snapshot = lease.with_reader(|reader| reader.snapshot())?;
        let mut rows = Vec::new();
        let mut bytes = 0;
        for p in snapshot.connections {
            if p.alias.starts_with(prefix) && !p.alias.chars().any(char::is_control) {
                bytes += p.alias.len() + 1;
                if bytes > 65520 || rows.len() == 256 {
                    break;
                }
                rows.push(p.alias);
            }
        }
        rows.sort();
        Ok(rows)
    })
    .unwrap_or_default()
}
fn choices(key: &str) -> (Vec<String>, u8) {
    let (list, code): (&[&str], u8) = match key {
        "driver" => (&["postgres", "mysql", "mariadb", "redis", "mongodb"], 4),
        "on-conflict" => (&["stop", "skip", "update"], 4),
        "tls-ca" => (&["pem", "crt", "cer"], 8),
        "root" | "help" | "ssh-key-file" => (&[], 0),
        _ => (&[], 4),
    };
    (list.iter().map(|s| s.to_string()).collect(), code)
}
fn results(args: &[OsString], prefix: &str, no_desc: bool) -> (Vec<String>, u8) {
    let (path, mut args) = find(args.to_vec(), false);
    let name = path
        .rsplit(' ')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("data-mate");
    let with_desc = |s: &str, desc: &str| {
        if no_desc || desc.is_empty() {
            s.to_owned()
        } else {
            format!("{s}\t{desc}")
        }
    };
    // An equals sign completes the value of the last flag in a shorthand group.
    let mut request = prefix
        .strip_prefix('-')
        .and_then(|word| {
            let (flag, _) = word.split_once('=')?;
            flag.strip_prefix('-')
                .or_else(|| flag.get(flag.len().checked_sub(1)?..))
        })
        .filter(|flag| !flag.is_empty())
        .map(str::to_owned);
    if request.as_deref() == Some("h") {
        request = Some("help".to_owned());
    }
    if request.is_none()
        && !prefix.starts_with('-')
        && let Some(key) = args
            .last()
            .and_then(|a| a.to_str())
            .and_then(|s| s.strip_prefix("--"))
        && kind(&path, key, true).is_some_and(|ty| ty != "bool")
        && !parse(&path, &args).is_ok_and(|opts| opts.end_of_flags)
    {
        request = Some(key.to_owned());
        args.pop();
    }
    let opts = match parse(&path, &args) {
        Ok(opts) => opts,
        Err(message) => {
            let words: Vec<_> = args.iter().map(|a| a.to_string_lossy()).collect();
            eprintln!(
                "[Debug] [Error] Error while parsing flags from args [{}]: {message}",
                words.join(" ")
            );
            return (vec![], 0);
        }
    };
    if !opts.end_of_flags
        && let Some(key) = request.as_deref()
        && kind(&path, key, true).is_none()
    {
        eprintln!("[Debug] [Error] Subcommand '{name}' does not support flag '{key}'");
        return (vec![], 0);
    }
    if opts.flags.contains_key("help") {
        return (vec![], 4);
    }
    if !opts.end_of_flags
        && let Some(key) = request
    {
        return choices(&key);
    }
    if !opts.end_of_flags && prefix.starts_with('-') {
        let mut flags = COMMANDS[&path].flags.clone();
        flags.push(help_flag(name));
        if !production() && path.is_empty() {
            flags.push(root_flag())
        }
        flags.sort_by(|a, b| a.0.cmp(&b.0));
        if !production() && !path.is_empty() {
            flags.insert(0, root_flag())
        }
        let mut rows = vec![];
        for (key, _, usage, _) in flags {
            let exclusive = [
                &["password-stdin", "credentials-stdin"][..],
                &["password-stdin", "passwordless", "clear-password"][..],
            ];
            if opts.flags.contains_key(&key)
                || exclusive.iter().any(|group| {
                    group.contains(&key.as_str())
                        && group.iter().any(|k| opts.flags.contains_key(*k))
                })
            {
                continue;
            }
            for label in [
                Some(format!("--{key}")),
                (key == "help").then(|| "-h".to_owned()),
            ]
            .into_iter()
            .flatten()
            {
                if label.starts_with(prefix) {
                    rows.push(with_desc(&label, &usage))
                }
            }
        }
        return (rows, 4);
    }
    if path == "help" {
        return (vec![], 0);
    }
    if !opts.positional.is_empty() {
        return (vec![], 4);
    }
    match path.as_str() {
        "db import" | "db export" => (vec!["csv".into()], 8),
        "db edit" | "db remove" | "db test" | "db describe" => {
            (aliases(opts.flags.get("root").map(Path::new), prefix), 4)
        }
        _ => (
            children(&path)
                .filter(|(n, c)| !c.hidden && n.starts_with(prefix))
                .map(|(n, c)| with_desc(n, &c.short))
                .collect(),
            4,
        ),
    }
}
pub fn run(args: &[OsString], no_desc: bool) -> Result<(), CliError> {
    let (prefix, rest) = args.split_last().ok_or_else(|| {
        super::parser::invalid("invalid command or arguments; run data-mate help")
    })?;
    let descriptions = std::env::var_os("DATA_MATE_COMPLETION_DESCRIPTIONS")
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var_os("COBRA_COMPLETION_DESCRIPTIONS"));
    let no_desc =
        no_desc || descriptions.as_deref().and_then(super::parser::parse_bool) == Some(false);
    let (rows, code) = results(rest, OsStr::new(prefix).to_str().unwrap_or(""), no_desc);
    for row in rows {
        output(&format!("{row}\n"))?
    }
    output(&format!(":{code}\n"))?;
    let name = match code {
        8 => "FilterFileExt",
        4 => "NoFileComp",
        _ => "Default",
    };
    let _ = writeln!(
        io::stderr().lock(),
        "Completion ended with directive: ShellCompDirective{name}"
    );
    Ok(())
}
