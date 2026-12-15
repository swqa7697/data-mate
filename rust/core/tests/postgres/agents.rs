//! Exercise real agent clients only when the operator selects the external-agent fixture.
use super::relational::admin;
use serde_json::Value;
use std::{
    collections::HashSet,
    fs,
    io::{Read, Write},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn output(mut cmd: Command, input: &[u8], budget: Duration) -> Result<Vec<u8>, String> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|e| e.to_string())?;
    let start = Instant::now();
    let mut reader = child.stdout.take().unwrap();
    let (done, captured) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = reader
            .by_ref()
            .take((8 << 20) + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = done.send(result);
    });
    let sent = child.stdin.take().unwrap().write_all(input);
    // Keep the leader waitable while a descendant can still hold its output pipe.
    let bytes = captured.recv_timeout(budget.saturating_sub(start.elapsed()));
    let Ok(Ok(bytes)) = bytes else {
        unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
        let _ = child.wait();
        return Err("external fixture output failed or timed out".into());
    };
    loop {
        if sent.is_err() || bytes.len() > 8 << 20 || start.elapsed() > budget {
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            let _ = child.wait();
            return Err("external fixture command failed or timed out".into());
        }
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(status)) => return Err(format!("external fixture process returned {status}")),
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(bytes)
}
fn run(
    dir: &Path,
    program: &Path,
    args: &[&str],
    stdin: &[u8],
    secs: u64,
) -> Result<Vec<u8>, String> {
    let mut cmd = Command::new(program);
    cmd.current_dir(dir).args(args);
    output(cmd, stdin, Duration::from_secs(secs))
}
fn events(dir: &Path, client: &str, name: &str, prompt: &str, deny: bool) -> Vec<Value> {
    let prefix = format!("mcp__{name}__*");
    let denied = format!("mcp__{name}__query");
    let args = if client == "codex" {
        vec![
            "exec",
            "--skip-git-repo-check",
            "--ephemeral",
            "--json",
            prompt,
        ]
    } else {
        let mut v = vec![
            "-p",
            "--verbose",
            "--output-format",
            "stream-json",
            "--no-session-persistence",
            "--permission-mode",
            "manual",
            "--tools",
            "",
            "--allowedTools",
            &prefix,
        ];
        if deny {
            v.extend(["--disallowedTools", &denied]);
        }
        v.extend(["--", prompt]);
        v
    };
    let raw = run(dir, Path::new(client), &args, &[], 120).unwrap();
    raw.split(|&b| b == b'\n')
        .filter_map(|l| serde_json::from_slice(l).ok())
        .collect()
}
fn results(events: &[Value], client: &str, name: &str, tool: &str) -> Vec<Value> {
    let mut ids = HashSet::new();
    let mut output = vec![];
    for e in events {
        if client == "codex" {
            let i = &e["item"];
            if e["type"] == "item.completed"
                && i["type"] == "mcp_tool_call"
                && i["server"] == name
                && i["tool"] == tool
            {
                output.push(if i["result"].is_object() {
                    i["result"]["structured_content"].clone()
                } else {
                    i["error"].clone()
                });
            }
        } else {
            for b in e["message"]["content"].as_array().into_iter().flatten() {
                if b["type"] == "tool_use" && b["name"] == format!("mcp__{name}__{tool}") {
                    ids.insert(b["id"].as_str().unwrap());
                }
                if b["type"] == "tool_result"
                    && b["tool_use_id"].as_str().is_some_and(|id| ids.contains(id))
                {
                    output.push(
                        b["content"]
                            .as_str()
                            .and_then(|s| serde_json::from_str(s).ok())
                            .unwrap_or_else(|| b.clone()),
                    );
                }
            }
        }
    }
    output
}
struct Installed {
    dir: Option<tempfile::TempDir>,
    exe: PathBuf,
}
impl Drop for Installed {
    fn drop(&mut self) {
        let dir = self.dir.take().unwrap();
        if run(dir.path(), &self.exe, &["__uninstall", "--purge"], &[], 90).is_err() {
            let path = dir.keep();
            eprintln!(
                "External agent fixture cleanup failed. The installation is at {}",
                path.display()
            );
            if !std::thread::panicking() {
                panic!("external fixture requires cleanup");
            }
        }
    }
}
pub fn exercise(m: &Value, p: &Value, secrets: &Value) {
    if std::env::var_os("DATA_MATE_AGENT_TEST").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return;
    }
    admin(
        m,
        "CREATE TABLE app.native_agent_items(id int); INSERT INTO app.native_agent_items VALUES(1),(2); GRANT SELECT ON app.native_agent_items TO reader;",
    );
    let temp = tempfile::Builder::new()
        .prefix("data-mate-native-agents-")
        .tempdir_in("/tmp")
        .unwrap();
    let bin = temp.path().join(".dev/bin");
    let root = temp.path().join(".dev/data-mate");
    fs::create_dir_all(&bin).unwrap();
    let exe = bin.join("data-mate");
    let candidate = bin.join(".data-mate.agents");
    let project = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap();
    run(
        project,
        &project.join("scripts/build-candidate.sh"),
        &[
            candidate.to_str().unwrap(),
            "development",
            "fixture",
            "false",
        ],
        &[],
        300,
    )
    .unwrap();
    run(
        temp.path(),
        &candidate,
        &["__install", "--root", root.to_str().unwrap()],
        &[],
        60,
    )
    .unwrap();
    let installed = Installed {
        dir: Some(temp),
        exe,
    };
    let dir = installed.dir.as_ref().unwrap().path();
    let closed = |args: &[&str], input: &[u8]| run(dir, &installed.exe, args, input, 60).unwrap();
    let name = format!(
        "data-mate-dev-{}",
        &data_mate_storage::Root::resolve(false, Some(&root), &installed.exe)
            .unwrap()
            .digest[..16]
    );
    let port = p["connection"]["port"].as_u64().unwrap().to_string();
    closed(
        &[
            "db",
            "add",
            "--alias",
            "fixture",
            "--host",
            "localhost",
            "--port",
            &port,
            "--database",
            "fixture",
            "--username",
            "reader",
            "--password-stdin",
            "--yes",
        ],
        format!("{}\n", secrets["password"].as_str().unwrap()).as_bytes(),
    );
    closed(&["mcp", "start", "--json"], &[]);
    for client in ["codex", "claude"] {
        run(dir, Path::new(client), &["--version"], &[], 10).unwrap();
        let prompt = format!(
            "Use only MCP server {name}. Call list_connections. Call list_tables for fixture schema app. Describe app.native_agent_items with describe_table. Call list_objects for fixture schema app kind type and describe_object for fixture type app.custom. Query SELECT id FROM app.native_agent_items ORDER BY id with row_limit 1. Query SELECT app.policy_probe() and report its error code. Use connection fixture for database operations. Do not use shell, files, network or other tools."
        );
        let e = events(dir, client, &name, &prompt, false);
        for tool in [
            "list_connections",
            "list_tables",
            "describe_table",
            "list_objects",
            "describe_object",
            "query",
        ] {
            assert!(
                !results(&e, client, &name, tool).is_empty(),
                "{client} did not call {tool}"
            );
        }
        let q = results(&e, client, &name, "query");
        assert!(q.iter().any(|v| v["row_count"] == 1
            && v["truncated"] == true
            && v["rows"] == serde_json::json!([[1]])));
        assert!(
            q.iter()
                .any(|v| v.to_string().contains("READ_ONLY_VIOLATION"))
        );
    }
    admin(m, "REVOKE SELECT ON app.native_agent_items FROM reader;");
    for client in ["codex", "claude"] {
        let e = events(
            dir,
            client,
            &name,
            &format!(
                "Use only MCP server {name}. Call query with connection fixture and sql SELECT id FROM app.native_agent_items. Report the error code. Use no other tools."
            ),
            false,
        );
        assert!(
            results(&e, client, &name, "query")
                .iter()
                .any(|v| v.to_string().contains("PERMISSION_DENIED"))
        );
    }
    let e = events(
        dir,
        "claude",
        &name,
        &format!(
            "Try calling query on MCP server {name} with connection fixture and sql SELECT 1. Report if permission prevents the call. Use no other tools."
        ),
        true,
    );
    assert!(results(&e, "claude", &name, "query").iter().all(|v| {
        let msg = v.to_string().to_lowercase();
        msg.contains("permission") || msg.contains("denied")
    }));
    let tools = e
        .iter()
        .find(|v| v["type"] == "system" && v["subtype"] == "init")
        .unwrap()["tools"]
        .as_array()
        .unwrap();
    assert!(
        tools
            .iter()
            .any(|v| v == &format!("mcp__{name}__list_connections"))
            && !tools.iter().any(|v| v == &format!("mcp__{name}__query"))
    );
    closed(&["mcp", "stop", "--json"], &[]);
    for client in ["codex", "claude"] {
        let e = events(
            dir,
            client,
            &name,
            &format!(
                "Try listing connections from MCP server {name}. If unavailable, report unavailable. Do not start any process or use other tools."
            ),
            false,
        );
        assert!(results(&e, client, &name, "list_connections").is_empty());
    }
    let status: Value = serde_json::from_slice(&closed(&["mcp", "status", "--json"], &[])).unwrap();
    assert_eq!(status["state"], "stopped");
}
