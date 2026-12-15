//! Resolve command paths before parsing their local and inherited flags.
use super::{COMMANDS, child, completion, production, render};
use crate::{
    commands::{dispatch, output},
    management::CliError,
};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::PathBuf,
};

pub(super) fn invalid(message: &str) -> CliError {
    CliError {
        code: 2,
        message: message.into(),
    }
}
fn bad_flags() -> CliError {
    invalid("invalid flags; run data-mate help")
}
fn bad_args() -> CliError {
    invalid("invalid command or arguments; run data-mate help")
}

pub(super) fn kind<'a>(path: &'a str, key: &str, help: bool) -> Option<&'a str> {
    if key == "root" && !production() {
        return Some("string");
    }
    if key == "help" && help {
        return Some("bool");
    }
    COMMANDS
        .get(path)?
        .flags
        .iter()
        .find(|f| f.0 == key)
        .map(|f| f.1.as_str())
}

pub(super) fn find(mut args: Vec<OsString>, private: bool) -> (String, Vec<OsString>) {
    let mut path = String::new();
    loop {
        let mut it = args.iter().enumerate();
        let mut matched = None;
        while let Some((idx, arg)) = it.next() {
            let raw = arg.as_bytes();
            if raw == b"--" {
                break;
            }
            if raw.starts_with(b"-") {
                let long = raw.strip_prefix(b"--");
                let key = long.and_then(|v| std::str::from_utf8(v).ok()).unwrap_or("");
                if !raw.contains(&b'=')
                    && (long.is_some() || raw.len() == 2)
                    && kind(&path, key, false) != Some("bool")
                {
                    it.next();
                }
                continue;
            }
            if raw.is_empty() {
                continue;
            }
            if let Some(word) = arg.to_str() {
                if private && path.is_empty() && matches!(word, "__complete" | "__completeNoDesc") {
                    let private_path = word.to_owned();
                    args.remove(idx);
                    return (private_path, args);
                }
                matched = child(&path, word).map(|p| (idx, p));
            }
            break;
        }
        let Some((idx, p)) = matched else { break };
        path = p;
        args.remove(idx);
    }
    (path, args)
}

fn integer(value: &str) -> Option<i64> {
    let digits = value.strip_prefix(['+', '-']).unwrap_or(value);
    let (base, rest, prefix) = match digits.as_bytes() {
        [b'0', b'b' | b'B', ..] => (2, &digits[2..], true),
        [b'0', b'x' | b'X', ..] => (16, &digits[2..], true),
        [b'0', b'o' | b'O', ..] => (8, &digits[2..], true),
        [b'0', ..] => (8, digits, false),
        _ => (10, digits, false),
    };
    if rest.ends_with('_') || rest.contains("__") || (!prefix && rest.starts_with('_')) {
        return None;
    }
    let n = i128::from_str_radix(&rest.replace('_', ""), base).ok()?;
    if rest.contains(['+', '-']) {
        return None;
    }
    i64::try_from(if value.starts_with('-') { -n } else { n }).ok()
}

pub(super) fn parse_bool(value: &OsStr) -> Option<bool> {
    match value.to_str()? {
        "true" | "1" | "T" | "t" | "TRUE" | "True" => Some(true),
        "false" | "0" | "F" | "f" | "FALSE" | "False" => Some(false),
        _ => None,
    }
}
#[derive(Default)]
pub(super) struct Parsed {
    pub flags: BTreeMap<String, OsString>,
    pub positional: Vec<OsString>,
    pub end_of_flags: bool,
}
fn invalid_value(name: &str, value: &OsStr, ty: &str) -> String {
    let reason = match ty {
        "int" => "must be an integer",
        "duration" => r#"must be a duration like "30s" or "5m""#,
        _ => "must be true or false",
    };
    let label = if name == "help" {
        "-h, --help".to_owned()
    } else {
        format!("--{name}")
    };
    format!(
        "invalid argument {:?} for {label:?} flag: {reason}",
        value.to_string_lossy()
    )
}

pub(super) fn parse(path: &str, args: &[OsString]) -> Result<Parsed, String> {
    let mut opts = Parsed::default();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let raw = arg.as_bytes();
        if raw == b"--" {
            opts.end_of_flags = true;
            opts.positional.extend(iter.cloned());
            break;
        }
        if raw == b"-" || !raw.starts_with(b"-") {
            opts.positional.push(arg.clone());
            continue;
        }
        if !raw.starts_with(b"--") {
            let mut bytes = &raw[1..];
            while !bytes.is_empty() {
                if bytes[0] != b'h' {
                    return Err(format!(
                        "unknown shorthand flag: '{}' in -{}",
                        char::from(bytes[0]),
                        String::from_utf8_lossy(bytes)
                    ));
                }
                bytes = &bytes[1..];
                let mut help = true;
                if let Some(v) = bytes.strip_prefix(b"=") {
                    let value = OsStr::from_bytes(v);
                    help = parse_bool(value).ok_or_else(|| invalid_value("help", value, "bool"))?;
                    bytes = &[];
                }
                opts.flags.insert("help".into(), help.to_string().into());
            }
            continue;
        }
        let mut fields = raw[2..].splitn(2, |v| *v == b'=');
        let name_bytes = fields.next().unwrap();
        if name_bytes.is_empty() || name_bytes.starts_with(b"-") {
            return Err(format!("bad flag syntax: {}", arg.to_string_lossy()));
        }
        let name = std::str::from_utf8(name_bytes)
            .map_err(|_| format!("unknown flag: --{}", String::from_utf8_lossy(name_bytes)))?;
        let ty = kind(path, name, true).ok_or_else(|| format!("unknown flag: --{name}"))?;
        let value = fields.next().map(OsStr::from_bytes);
        let val = if ty == "bool" {
            let yes = match value {
                Some(v) => parse_bool(v).ok_or_else(|| invalid_value(name, v, ty))?,
                None => true,
            };
            OsString::from(yes.to_string())
        } else {
            let value = value
                .or_else(|| iter.next().map(OsString::as_os_str))
                .ok_or_else(|| format!("flag needs an argument: --{name}"))?;
            match ty {
                "int" => integer(value.to_str().unwrap_or(""))
                    .ok_or_else(|| invalid_value(name, value, ty))?
                    .to_string()
                    .into(),
                "duration" if !crate::db_mutation::valid_duration(value.to_str().unwrap_or("")) => {
                    return Err(invalid_value(name, value, ty));
                }
                _ => value.to_owned(),
            }
        };
        opts.flags.insert(name.to_owned(), val);
    }
    Ok(opts)
}
fn check_root(args: &[OsString]) -> Result<(), CliError> {
    if production()
        && args
            .iter()
            .any(|arg| arg == "--root" || arg.as_bytes().starts_with(b"--root="))
    {
        Err(invalid("production does not accept --root"))
    } else {
        Ok(())
    }
}

pub fn run(args: &[OsString]) -> Result<(), CliError> {
    let (path, rest) = find(args.to_vec(), true);
    if path.starts_with("__complete") {
        check_root(&rest)?;
        return completion::run(&rest, path == "__completeNoDesc");
    }
    let mut opts = parse(&path, &rest).map_err(|_| bad_flags())?;
    let help = opts.flags.remove("help").as_deref() == Some(OsStr::new("true"));
    if help || !COMMANDS[&path].runnable {
        return output(&render(&path, true)).map_err(Into::into);
    }
    let count = opts.positional.len();
    let valid = match path.as_str() {
        "help" => true,
        "upgrade" | "uninstall" if !production() => true,
        "db edit" | "db remove" | "db describe" | "db test" => count <= 1,
        "db export" | "db import" => count == 1,
        _ => count == 0,
    };
    if !valid {
        return Err(bad_args());
    }
    check_root(&opts.positional)?;
    if path == "help" {
        let (topic, left) = find(opts.positional, false);
        if !left.is_empty() {
            return Err(invalid("invalid help topic; run data-mate help"));
        }
        return output(&render(&topic, false)).map_err(Into::into);
    }
    match path.as_str() {
        "" | "mcp" | "db" | "mcp autostart" => {
            return output(&render(&path, true)).map_err(Into::into);
        }
        "completion bash" | "completion zsh" => {
            let text = if path.ends_with("bash") {
                include_str!("../../internal/cli/completion_scripts/bash")
            } else {
                include_str!("../../internal/cli/completion_scripts/zsh")
            };
            return output(text).map_err(|_| CliError {
                code: 1,
                message: "cannot write completion".into(),
            });
        }
        "upgrade" if !production() => return Err(invalid("development builds use make install")),
        "uninstall" if !production() => {
            return Err(invalid("development builds use make uninstall"));
        }
        _ => (),
    }
    let root = opts.flags.remove("root").map(PathBuf::from);
    let mut argv: Vec<OsString> = path.split_whitespace().map(Into::into).collect();
    for (key, value) in opts.flags {
        let mut bytes = format!("--{key}=").into_bytes();
        bytes.extend(value.as_bytes());
        argv.push(OsString::from_vec(bytes));
    }
    if !opts.positional.is_empty() {
        argv.push("--".into());
        argv.extend(opts.positional)
    }
    dispatch(&argv, root.as_deref()).unwrap_or_else(|| Err(bad_args()))
}
