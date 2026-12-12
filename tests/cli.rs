//! Exercise the executable with private roots, streams and agent configuration.
use serde_json::Value;
use std::{
    ffi::OsStr,
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};
use tempfile::TempDir;

struct Install {
    _temp: TempDir,
    root: PathBuf,
    bin: PathBuf,
    candidate: PathBuf,
    home: PathBuf,
}
impl Install {
    fn new() -> Self {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let dirs = t.path().join("checkout with spaces").join(".dev");
        fs::create_dir_all(dirs.join("bin")).unwrap();
        fs::create_dir(&home).unwrap();
        for a in ["codex", "claude"] {
            fs::create_dir(home.join(a)).unwrap();
        }
        let root = dirs.join("data-mate");
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let candidate = dirs.join("bin/.data-mate.test");
        let bin = dirs.join("bin/data-mate");
        fs::copy(env!("CARGO_BIN_EXE_data-mate"), &candidate).unwrap();
        fs::set_permissions(&candidate, fs::Permissions::from_mode(0o700)).unwrap();
        Self {
            _temp: t,
            root,
            bin,
            candidate,
            home,
        }
    }
    fn command(&self, exe: &Path, args: &[&str]) -> Command {
        let mut c = Command::new(exe);
        c.arg("--root")
            .arg(&self.root)
            .args(args)
            .current_dir(&self.home)
            .env("HOME", &self.home)
            .env("CODEX_HOME", self.home.join("codex"))
            .env("CLAUDE_CONFIG_DIR", self.home.join("claude"))
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("GROK_HOME", self.home.join(".grok"))
            .env("HERMES_HOME", self.home.join(".hermes"))
            .env_remove("OPENCODE_CONFIG")
            .env_remove("OPENCODE_CONFIG_DIR")
            .env_remove("OPENCODE_CONFIG_CONTENT")
            .env_remove("KILO_CONFIG")
            .env_remove("KILO_CONFIG_CONTENT")
            .env_remove("KILO_CONFIG_DIR")
            .env_remove("DATA_MATE_ROOT")
            .env_remove("ZDOTDIR")
            .stdin(Stdio::null());
        c
    }
    fn run(&self, exe: &Path, args: &[&str], code: i32) -> Output {
        let out = self.command(exe, args).output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(code),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }
    fn install(&self) {
        self.run(&self.candidate, &["__install"], 0);
    }
}

#[test]
fn passive_commands_and_owned_cleanup() {
    if env!("DATA_MATE_BUILD_ENVIRONMENT") != "development" {
        return;
    }
    let f = Install::new();
    let passive = |a: &[&str], code| f.run(&f.candidate, a, code);
    let list = passive(&["db", "ls", "--json"], 0);
    assert!(
        serde_json::from_slice::<Value>(&list.stdout).unwrap()["connections"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let test = passive(&["db", "test", "--json"], 0);
    assert_eq!(
        serde_json::from_slice::<Value>(&test.stdout).unwrap()["results"],
        serde_json::json!([])
    );
    for args in [
        &["db", "add", "--password=secret-sentinel"][..],
        &["db", "add", "--port=secret-sentinel"],
        &["db", "list", "secret-sentinel"],
    ] {
        let out = passive(args, 2);
        assert!(out.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&out.stderr).contains("secret-sentinel"));
    }
    let completion = passive(&["__complete", "db", "rm", ""], 0);
    assert_eq!(completion.stdout, b":4\n");
    // A passwordless profile cannot also take a password from stdin.
    let completion = passive(
        &[
            "__completeNoDesc",
            "db",
            "add",
            "--passwordless",
            "--password",
        ],
        0,
    );
    assert_eq!(completion.stdout, b":4\n");
    assert_eq!(fs::read_dir(&f.root).unwrap().count(), 0);
    let file = "-connections.csv";
    passive(&["db", "export", "--", file], 0);
    let csv = fs::read(f.home.join(file)).unwrap();
    assert!(csv.starts_with(b"alias,driver,"));
    passive(&["db", "export", "--", file], 2);
    assert_eq!(csv, fs::read(f.home.join(file)).unwrap());
    f.install();
    f.run(&f.bin, &["version"], 0);
    let unrelated = f.root.join("keep");
    fs::write(&unrelated, "user file").unwrap();
    let link = f.home.join("command");
    symlink(&f.bin, &link).unwrap();
    f.run(&link, &["db", "list", "--json"], 0);
    let output = f.run(&f.bin, &["db", "remove", "--yes", "--", "-missing"], 2);
    assert!(output.stdout.is_empty());
    f.run(&f.bin, &["__uninstall"], 0);
    assert!(!f.bin.exists());
    assert!(unrelated.is_file());
    fs::create_dir_all(f.candidate.parent().unwrap()).unwrap();
    fs::copy(env!("CARGO_BIN_EXE_data-mate"), &f.candidate).unwrap();
    f.run(&f.candidate, &["__uninstall", "--purge"], 0);
    assert_eq!(fs::read(&unrelated).unwrap(), b"user file");
}

#[test]
#[ignore = "requires DATA_MATE_NATIVE_TEST=1, a vacant account service slot and an available user service manager"]
fn native_service_lifecycle() {
    assert_eq!(
        std::env::var_os("DATA_MATE_NATIVE_TEST").as_deref(),
        Some(OsStr::new("1"))
    );
    let f = Install::new();
    let other = Install::new();
    f.install();
    other.install();
    let initial = f.run(&f.bin, &["mcp", "status", "--json"], 0);
    assert_eq!(
        serde_json::from_slice::<Value>(&initial.stdout).unwrap()["state"],
        "stopped"
    );
    let start = f
        .command(&f.bin, &["mcp", "start", "--json"])
        .output()
        .unwrap();
    struct Cleanup<'a>(&'a Install);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            let _ = self.0.command(&self.0.bin, &["mcp", "stop"]).output();
        }
    }
    let cleanup = Cleanup(&f);
    let status: Value = serde_json::from_slice(&start.stdout).unwrap();
    assert_eq!(
        status["mcp_enabled"],
        true,
        "{status}: {}",
        String::from_utf8_lossy(&start.stderr)
    );
    let conflict = other.run(&other.bin, &["mcp", "start"], 1);
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("owned by"));
    let mut cmd = f
        .command(&f.bin, &["mcp", "bridge"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut tx = cmd.stdin.take().unwrap();
    let mut rx = BufReader::new(cmd.stdout.take().unwrap());
    let mut line = String::new();
    writeln!(tx,r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2025-11-25","capabilities":{{}},"clientInfo":{{"name":"test","version":"1"}}}}}}"#).unwrap();
    rx.read_line(&mut line).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap()["result"]["serverInfo"]["name"],
        "data-mate"
    );
    writeln!(
        tx,
        r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#
    )
    .unwrap();
    writeln!(tx,r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"list_connections","arguments":{{}}}}}}"#).unwrap();
    line.clear();
    rx.read_line(&mut line).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap()["result"]["structuredContent"]["connections"],
        serde_json::json!([])
    );
    drop(tx);
    cmd.wait().unwrap();
    drop(cleanup);
    f.run(&f.bin, &["__uninstall", "--purge"], 0);
    other.run(&other.bin, &["__uninstall", "--purge"], 0);
}
