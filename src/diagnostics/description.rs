//! Terminal rendering for the service's nonsecret catalog description.
use super::{CliError, display, error};
use data_mate_storage::{display_name as name, quoted};
use serde_json::Value;
use std::{
    env,
    fmt::Write as _,
    io::{self, IsTerminal, Write},
    os::fd::AsRawFd,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use unicode_width::UnicodeWidthStr;
fn string<'a>(v: &'a Value, field: &str) -> &'a str {
    v[field].as_str().unwrap_or_default()
}
fn array<'a>(v: &'a Value, field: &str) -> &'a [Value] {
    v[field].as_array().map(Vec::as_slice).unwrap_or_default()
}
fn keyspace(out: &mut String, k: &Value) {
    let count = k["observed_keys"].as_u64().unwrap_or_default();
    let complete = k["scan_complete"] == true;
    writeln!(
        out,
        "\nReadable Redis keys observed: {count} ({})",
        if complete {
            "scan complete"
        } else {
            "partial scan"
        }
    )
    .unwrap();
    if !complete {
        out.push_str("Use the MCP tool list_keys to browse further.\n");
    }
    if count == 0 {
        return;
    }
    let groups = array(k, "groups");
    let patterns: Vec<_> = groups
        .iter()
        .map(|g| {
            let s = string(g, "pattern");
            if s.is_empty() {
                "(ungrouped)".to_owned()
            } else {
                name(s)
            }
        })
        .collect();
    let width = patterns
        .iter()
        .map(|s| s.chars().count())
        .max()
        .unwrap_or(0)
        .max(7)
        + 2;
    write!(out, "\n{:<width$}Type\n", "Pattern").unwrap();
    for (g, pattern) in groups.iter().zip(patterns) {
        writeln!(out, "{pattern:<width$}{}", name(string(g, "type"))).unwrap();
    }
    for g in groups {
        let examples = array(g, "examples");
        if examples.is_empty() {
            continue;
        }
        write!(out, "\nExample {} keys", name(string(g, "type"))).unwrap();
        let pattern = string(g, "pattern");
        if pattern.is_empty() {
            out.push_str(" (ungrouped)\n");
        } else {
            writeln!(out, " matching {}", name(pattern)).unwrap();
        }
        for key in examples {
            let encoding = if key["encoding"] == "base64" {
                "base64 "
            } else {
                ""
            };
            let tail = if key["truncated"] == true {
                " (truncated)"
            } else {
                ""
            };
            writeln!(out, "  {encoding}{}{tail}", quoted(string(key, "value"))).unwrap();
        }
    }
}
fn grid(out: &mut String, mut names: Vec<String>, width: usize, tint: &str) {
    names.sort();
    let names: Vec<_> = names.iter().map(|s| name(s)).collect();
    let widths: Vec<_> = names.iter().map(|s| s.width()).collect();
    let mut cols = names.len().min((width / 2).max(1));
    let mut cells = Vec::new();
    loop {
        cells.clear();
        cells.resize(cols, 0);
        for (i, w) in widths.iter().enumerate() {
            cells[i % cols] = cells[i % cols].max(*w);
        }
        if cols == 1 || 2 * cols + cells.iter().sum::<usize>() <= width {
            break;
        }
        cols -= 1;
    }
    for (i, s) in names.iter().enumerate() {
        let col = i % cols;
        if col == 0 {
            out.push_str("  ");
        }
        out.push_str(tint);
        out.push_str(s);
        if !tint.is_empty() {
            out.push_str("\x1b[0m");
        }
        if col + 1 == cols || i + 1 == names.len() {
            out.push('\n');
        } else {
            out.extend(std::iter::repeat_n(' ', cells[col] - widths[i] + 2));
        }
    }
}
fn render(d: &Value, width: usize, color: bool) -> String {
    let driver = string(d, "driver");
    let db = string(d, "database");
    let (scope, unit, units) = if db.is_empty() {
        (format!("driver={}", name(driver)), "Database", "databases")
    } else {
        (format!("database={}", name(db)), "Schema", "schemas")
    };
    let mut out = format!("{} — {scope}\n", name(string(d, "alias")));
    if let Some(k) = d.get("keyspace").filter(|v| v.is_object()) {
        keyspace(&mut out, k);
        return out;
    }
    let schemas = array(d, "schemas");
    if schemas.is_empty() {
        writeln!(out, "\nNo application {units}.").unwrap();
        return out;
    }
    let mut labels = ["Enum", "Table", "View", "Sequence", "Index", "Function"];
    let mut headings = [
        "Enums",
        "Tables",
        "Views",
        "Sequences",
        "Indexes",
        "Functions",
    ];
    let tints = [
        "\x1b[35m", "\x1b[32m", "\x1b[36m", "\x1b[33m", "\x1b[34m", "\x1b[31m",
    ];
    if driver == "mongodb" {
        labels = ["", "Collection", "View", "", "Index", ""];
        headings[1] = "Collections";
    }
    if color {
        write!(out, "\x1b[1m{unit}\x1b[0m").unwrap();
        for (label, tint) in labels.iter().zip(tints) {
            if !label.is_empty() {
                write!(out, "  {tint}{label}\x1b[0m").unwrap();
            }
        }
        out.push('\n');
    }
    for s in schemas {
        let schema = name(string(s, "name"));
        if color {
            writeln!(out, "\n\x1b[1m{schema}\x1b[0m").unwrap();
        } else {
            writeln!(out, "\n{schema}").unwrap();
        }
        let mut groups: [Vec<String>; 6] = Default::default();
        for (field, index) in [
            ("enums", 0),
            ("tables", 1),
            ("sequences", 3),
            ("indexes", 4),
            ("functions", 5),
        ] {
            for item in array(s, field) {
                let mut group = index;
                let mut n = string(item, "name").to_owned();
                if index == 1
                    && matches!(
                        string(item, "kind"),
                        "view" | "materialized_view" | "system_view"
                    )
                {
                    group = 2;
                }
                let table = string(item, "table");
                if index == 4 && !table.is_empty() {
                    n = format!("{table}.{n}");
                }
                groups[group].push(n);
            }
        }
        let mut populated = false;
        for (i, names) in groups.into_iter().enumerate() {
            if names.is_empty() {
                continue;
            }
            if populated {
                out.push('\n');
            }
            populated = true;
            if !color {
                writeln!(out, "  {}", headings[i]).unwrap();
            }
            grid(&mut out, names, width, if color { tints[i] } else { "" });
        }
        if !populated {
            out.push_str("  (no objects)\n");
        }
    }
    out
}
fn page(text: &str) -> Result<(), CliError> {
    let direct =
        || crate::commands::output(text).map_err(|_| error(1, "cannot write database description"));
    let mut state = std::mem::MaybeUninit::uninit();
    if unsafe { libc::tcgetattr(0, state.as_mut_ptr()) } != 0 {
        return direct();
    }
    struct Restore(libc::termios);
    impl Drop for Restore {
        fn drop(&mut self) {
            unsafe { libc::tcsetattr(0, libc::TCSANOW, &self.0) };
        }
    }
    let _restore = Restore(unsafe { state.assume_init() });
    let signals = crate::service_client::Signals::new()?;
    let mut cmd = Command::new("/usr/bin/less");
    cmd.args(["-R", "-F", "-X"])
        .env_clear()
        .envs(
            env::vars_os()
                .filter(|(k, _)| !k.as_encoded_bytes().starts_with(b"LESS") && k != "PAGER"),
        )
        .env("LESSSECURE", "1")
        .env("LESSCHARSET", "utf-8")
        .env("LESSHISTFILE", "-")
        .env("LESSKEYIN", "/dev/null")
        .env("LESSKEYIN_SYSTEM", "/dev/null")
        .stdin(Stdio::piped());
    let Ok(mut child) = cmd.spawn() else {
        return direct();
    };
    let mut input = child.stdin.take().unwrap();
    thread::scope(|scope| {
        let writer = scope.spawn(move || input.write_all(text.as_bytes()));
        let mut cancel = None;
        let mut signal = libc::pollfd {
            fd: signals.fd().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break Some(s),
                Ok(None) => {}
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
            }
            if let Some(start) = cancel {
                if Instant::now().duration_since(start) >= Duration::from_secs(1) {
                    let _ = child.kill();
                }
                thread::sleep(Duration::from_millis(20));
            } else if unsafe { libc::poll(&mut signal, 1, 20) } > 0 {
                cancel = Some(Instant::now());
                unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
            }
        };
        let write = writer.join();
        if cancel.is_some() {
            return Err(error(130, "cancelled"));
        }
        if status.is_some_and(|s| s.success())
            && write
                .is_ok_and(|r| r.is_ok() || r.is_err_and(|e| e.kind() == io::ErrorKind::BrokenPipe))
        {
            return Ok(());
        }
        Err(error(1, "cannot write database description"))
    })
}
pub(super) fn write(d: &Value, json: bool, no_pager: bool) -> Result<(), CliError> {
    let terminal = io::stdout().is_terminal();
    let text = if json {
        data_mate_storage::go_json(d)? + "\n"
    } else {
        render(
            d,
            if terminal { display::size().0 } else { 80 },
            terminal && env::var_os("NO_COLOR").is_none(),
        )
    };
    if !json && !no_pager && terminal && io::stdin().is_terminal() {
        page(&text)
    } else {
        crate::commands::output(&text).map_err(|_| error(1, "cannot write database description"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn terminal_pager() {
        if let Ok(mode) = std::env::var("DATA_MATE_PAGER_TEST") {
            if mode == "cancel" {
                // Only the scenario thread receives SIGINT from the terminal fixture.
                let mut set = std::mem::MaybeUninit::uninit();
                unsafe {
                    assert_eq!(libc::sigemptyset(set.as_mut_ptr()), 0);
                    assert_eq!(libc::sigaddset(set.as_mut_ptr(), libc::SIGINT), 0);
                    assert_eq!(
                        libc::pthread_sigmask(
                            libc::SIG_UNBLOCK,
                            set.as_ptr(),
                            std::ptr::null_mut()
                        ),
                        0
                    );
                }
            }
            let count = if mode == "short" { 1 } else { 1500 };
            let names: Vec<_> = (0..count)
                .map(|i| json!({"name":format!("item_{i:04}_{}","x".repeat(40)),"kind":"table"}))
                .collect();
            let description = json!({"version":1,"alias":"fixture","driver":"postgres","database":"fixture","schemas":[{"name":"app","tables":names}]});
            let result = write(&description, mode == "json", mode == "no-pager");
            std::process::exit(result.err().map_or(0, |e| i32::from(e.code)));
        }
        let run = std::process::Command::new("python3")
            .args(["tests/fixtures/description_terminal.py"])
            .arg(std::env::current_exe().unwrap())
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .status()
            .unwrap();
        assert!(run.success());
    }
    #[test]
    fn descriptions_preserve_cell_width_and_escape_untrusted_names() {
        let mut s = String::new();
        grid(
            &mut s,
            vec!["a", "bb", "ccc", "dddd"]
                .into_iter()
                .map(String::from)
                .collect(),
            12,
            "",
        );
        assert_eq!(s, "  a    bb\n  ccc  dddd\n");
        let render_keys = |complete: bool, truncated: bool| {
            let description = json!({
                "alias": "cache", "driver": "redis",
                "keyspace": {
                    "observed_keys": 8, "scan_complete": complete,
                    "groups": [{"type": "hash", "count": 8, "examples": [
                        {"encoding": "utf8", "value": "orders\n\x1b[31m"},
                        {"encoding": "utf8", "value": ""},
                        {"encoding": "base64", "value": "/wAA", "truncated": truncated}
                    ]}]
                }
            });
            render(&description, 80, false)
        };
        let text = render_keys(true, true);
        assert!(!text.contains('\x1b'));
        assert!(text.contains(r#""orders\n\x1b[31m""#));
        assert!(text.contains(r#"base64 "/wAA""#));
        assert_ne!(text, render_keys(false, true));
        assert_ne!(text, render_keys(true, false));
        assert_eq!(name("a\n\t\x1b[31m\u{202e}b"), r"a\n\t\x1b[31m\u202eb");
    }
}
