//! Command help and completion use the same descriptions for both installations.
mod completion;
mod parser;
pub use parser::run;
use serde::Deserialize;
use std::{collections::BTreeMap, fmt::Write, sync::LazyLock};
type Flag = (String, String, String, String);
#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct Command {
    r#use: String,
    short: String,
    hidden: bool,
    runnable: bool,
    aliases: Vec<String>,
    flags: Vec<Flag>,
}
type Commands = BTreeMap<String, Command>;
fn production() -> bool {
    env!("DATA_MATE_BUILD_ENVIRONMENT") == "production"
}
static COMMANDS: LazyLock<Commands> = LazyLock::new(|| {
    let all: Commands =
        serde_json::from_str(include_str!("commands.json")).expect("command definitions");
    all.into_iter()
        .filter_map(|(k, v)| match k.split_once(':') {
            Some((tag, name)) => ((tag == "prod") == production()).then(|| (name.to_owned(), v)),
            None => Some((k, v)),
        })
        .collect()
});
fn child_path(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_owned()
    } else {
        format!("{parent} {name}")
    }
}
fn children(parent: &str) -> impl Iterator<Item = (&str, &Command)> {
    COMMANDS.iter().filter_map(move |(k, v)| {
        let (p, n) = k.rsplit_once(' ').unwrap_or(("", k));
        (p == parent && !n.is_empty()).then_some((n, v))
    })
}
fn child(parent: &str, arg: &str) -> Option<String> {
    children(parent)
        .find(|(name, c)| *name == arg || c.aliases.iter().any(|s| s == arg))
        .map(|(n, _)| child_path(parent, n))
}
fn root_flag() -> Flag {
    (
        "root".into(),
        "string".into(),
        "Absolute installation root (defaults to executable location)".into(),
        String::new(),
    )
}
fn help_flag(name: &str) -> Flag {
    (
        "help".into(),
        "bool".into(),
        format!("help for {name}"),
        "false".into(),
    )
}
fn render_flags(out: &mut String, title: &str, flags: Vec<Flag>) {
    if flags.is_empty() {
        return;
    }
    writeln!(out, "\n{title}:").unwrap();
    let mut rows = Vec::new();
    for (name, kind, usage, default) in flags {
        let lead = if name == "help" { "  -h, " } else { "      " };
        let mut label = format!("{lead}--{name}");
        if kind == "bool" {
            label.push_str("[=true|false]");
        } else {
            write!(label, " {kind}").unwrap();
        }
        let desc = match (kind.as_str(), default.as_str()) {
            ("string", "") | ("bool", "false") | ("int", "0") | ("duration", "0s") => usage,
            ("string", _) => format!("{usage} (default \"{default}\")"),
            _ => format!("{usage} (default {default})"),
        };
        rows.push((label, desc));
    }
    let width = rows.iter().map(|(s, _)| s.len()).max().unwrap();
    for (label, desc) in rows {
        writeln!(out, "{label:<width$}   {desc}").unwrap();
    }
}
fn render(path: &str, direct: bool) -> String {
    let c = &COMMANDS[path];
    let name = path.split_whitespace().last().unwrap_or("data-mate");
    let mut flags = c.flags.clone();
    if direct || path == "help" {
        flags.push(help_flag(name));
    }
    let global = if !production() {
        if path.is_empty() {
            flags.push(root_flag());
            vec![]
        } else {
            vec![root_flag()]
        }
    } else {
        vec![]
    };
    flags.sort_by(|a, b| a.0.cmp(&b.0));
    let full = child_path("data-mate", path).trim_end().to_owned();
    let mut out = String::new();
    if !c.short.is_empty() {
        writeln!(out, "{}\n", c.short).unwrap();
    }
    out.push_str("Usage:\n");
    if c.runnable {
        let use_line = if path.is_empty() {
            c.r#use.clone()
        } else {
            format!("{} {}", full.rsplit_once(' ').unwrap().0, c.r#use)
        };
        writeln!(
            out,
            "  {use_line}{}",
            if !flags.is_empty() || !global.is_empty() {
                " [flags]"
            } else {
                ""
            }
        )
        .unwrap();
    }
    let has_children = children(path).any(|(_, c)| !c.hidden);
    if has_children {
        writeln!(out, "  {full} [command]").unwrap();
    }
    if !c.aliases.is_empty() {
        writeln!(out, "\nAliases:\n  {}, {}", name, c.aliases.join(", ")).unwrap();
    }
    if has_children {
        out.push_str("\nAvailable Commands:\n");
        let width = children(path).map(|(n, _)| n.len()).max().unwrap().max(11);
        for (n, child) in children(path).filter(|(_, c)| !c.hidden) {
            writeln!(out, "  {n:<width$} {}", child.short).unwrap();
        }
    }
    render_flags(&mut out, "Flags", flags);
    render_flags(&mut out, "Global Flags", global);
    if has_children {
        writeln!(
            out,
            "\nUse \"{full} [command] --help\" for more information about a command."
        )
        .unwrap();
    }
    out
}
