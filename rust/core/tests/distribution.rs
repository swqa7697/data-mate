//! Publication, retained credentials, and recovery after partial external cleanup.
use data_mate_core::{
    agent,
    distribution::Engine,
    vault::provider::{Error, Key, Operation, Provider},
};
use data_mate_storage::{KeysetMetadata, Root};
use sha2::{Digest, Sha256};
use std::{
    cell::{Cell, RefCell},
    fs, io,
    os::{
        fd::AsFd,
        unix::{
            ffi::OsStrExt,
            fs::{PermissionsExt, symlink},
        },
    },
    path::Path,
    process::Command,
};

struct Keys {
    fail: Cell<bool>,
    calls: RefCell<Vec<String>>,
}
impl Provider for Keys {
    fn access(&self, account: &str, op: Operation<'_>) -> Result<Key, Error> {
        let mut s = match op {
            Operation::PrepareDelete => "prepare".to_string(),
            Operation::Delete => "delete".to_string(),
            _ => panic!("unexpected keyset access"),
        };
        s.push_str(account);
        self.calls.borrow_mut().push(s);
        if self.fail.get() && matches!(op, Operation::Delete) {
            return Err(Error::Denied);
        }
        Ok(Key::default())
    }
}
fn root(path: &Path) -> Root {
    Root::for_lease(
        path.to_owned(),
        format!("{:x}", Sha256::digest(path.as_os_str().as_bytes())),
        true,
    )
    .unwrap()
}
fn check_shell(path: &Path, shell: &str) {
    let ok = Command::new(shell).arg("-n").arg(path).status();
    match ok {
        Ok(v) => assert!(v.success()),
        Err(e) if shell == "zsh" && e.kind() == io::ErrorKind::NotFound => {}
        e => panic!("{e:?}"),
    }
}
#[test]
fn publication_retains_key_and_retry_authority() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let root = root(&home.join(".local/share/data-mate"));
    let candidate = home.join("candidate");
    fs::write(&candidate, "first").unwrap();
    let files = home.join("startup");
    fs::write(&files, "echo user\n").unwrap();
    fs::set_permissions(&files, fs::Permissions::from_mode(0o640)).unwrap();
    symlink(&files, home.join(".bashrc")).unwrap();
    let mut e = Engine::new(&root, "1.2.3", "bash".into(), false).unwrap();
    let (r, _w) = io::pipe().unwrap();
    let keys = Keys {
        fail: Cell::new(false),
        calls: Default::default(),
    };
    assert!(e.preview(r.as_fd()).unwrap().len() >= 7);
    e.run(&candidate, false, false, &keys, r.as_fd()).unwrap();
    assert!(keys.calls.borrow().is_empty());
    assert_eq!(fs::read(root.executable()).unwrap(), b"first");
    assert!(
        home.join(".bashrc")
            .symlink_metadata()
            .unwrap()
            .is_symlink()
    );
    assert_eq!(
        files.metadata().unwrap().permissions().mode() & 0o777,
        0o640
    );
    let startup = fs::read_to_string(&files).unwrap();
    assert!(startup.starts_with("echo user\n") && startup.contains("loader.bash"));
    for sh in ["bash", "zsh"] {
        check_shell(&root.path.join(format!("shell/loader.{sh}")), sh)
    }
    let helper = r#"#!/bin/sh
printf '%s\n' "$1" >> "$HOME/notice-calls"
IFS= read -r attempt < "${DATA_MATE_REMINDER_SHELL#*:}/autostart.notice"
printf '%s synthetic login failure\n' "$attempt"
"#;
    fs::write(root.executable(), helper).unwrap();
    for shell in ["bash", "zsh"] {
        if !Path::new("/bin").join(shell).exists() {
            continue;
        }
        for f in [
            home.join("notice-calls"),
            home.join("existing-hook"),
            root.path.join("autostart.notice"),
        ] {
            if f.exists() {
                fs::remove_file(f).unwrap();
            }
        }
        let run = Command::new("/usr/bin/python3")
            .arg(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../internal/distribution/testdata/shell_notice.py"),
            )
            .arg(shell)
            .arg(&root.path)
            .arg(home)
            .output()
            .unwrap();
        assert!(
            run.status.success(),
            "interactive {shell}: {}",
            String::from_utf8_lossy(&run.stderr)
        );
    }
    fs::remove_file(root.path.join("autostart.notice")).unwrap();
    fs::write(root.executable(), "first").unwrap();
    let installation = root.installation(false).unwrap();
    let id = installation.identity().installation_id.clone();
    let account = installation.identity().key_account.clone();
    installation
        .write_lease(None)
        .unwrap()
        .save_keyset(
            &KeysetMetadata {
                account: account.clone(),
                phase: "intent".into(),
                fingerprint: "a".repeat(64),
                reserved: 0,
            },
            || true,
        )
        .unwrap();
    let foreign = home.join(".local/bin/data-mate");
    fs::remove_file(&foreign).unwrap();
    symlink("foreign", &foreign).unwrap();
    fs::write(&candidate, "next").unwrap();
    assert!(e.run(&candidate, false, false, &keys, r.as_fd()).is_err());
    assert_eq!(fs::read(root.executable()).unwrap(), b"first");
    e.run(&candidate, true, false, &keys, r.as_fd()).unwrap();
    assert!(keys.calls.borrow().is_empty());
    assert_eq!(fs::read_link(&foreign).unwrap(), Path::new("foreign"));
    assert!(!root.executable().exists());
    assert_eq!(fs::read(&files).unwrap(), b"echo user\n");
    fs::remove_file(&foreign).unwrap();
    e.run(&candidate, false, false, &keys, r.as_fd()).unwrap();
    assert_eq!(
        root.installation(false).unwrap().identity().installation_id,
        id
    );
    // A previous installer may leave a pending identity and a moved startup file.
    let receipt = root.path.join("distribution.json");
    let mut legacy: serde_json::Value =
        serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
    let old = root.path.join("bin/.data-mate.old");
    let outside = home.join(".data-mate.unrelated");
    fs::write(&old, "discard").unwrap();
    fs::write(&outside, "keep").unwrap();
    let startup = home.join(".bash_login");
    let backup = home.join(".data-mate.legacy.rollback");
    fs::write(&backup, "# unrelated startup\n").unwrap();
    legacy["phase"] = "publishing".into();
    legacy["release"] = "".into();
    legacy["previous_blocks"] = serde_json::json!([{"path":startup}]);
    legacy["changes"] = serde_json::json!([{"path":root.executable(),"stage":old,"backup":outside},{"path":startup,"backup":backup,"external":true}]);
    fs::write(receipt, legacy.to_string()).unwrap();
    root.installation(true)
        .unwrap()
        .lifecycle(None)
        .unwrap()
        .set_pending(true, None)
        .unwrap();
    e.run(&candidate, false, false, &keys, r.as_fd()).unwrap();
    assert!(!old.exists() && outside.exists() && !backup.exists());
    assert_eq!(fs::read(&startup).unwrap(), b"# unrelated startup\n");
    let unrelated = root.path.join("operator.log");
    fs::write(&unrelated, "keep").unwrap();
    keys.fail.set(true);
    assert!(e.run(&candidate, true, true, &keys, r.as_fd()).is_err());
    assert!(root.executable().exists());
    assert!(root.path.join("data-mate.db").exists());
    assert!(root.installation(true).unwrap().identity().purging);
    assert!(e.run(&candidate, true, false, &keys, r.as_fd()).is_err());
    keys.fail.set(false);
    e.run(&candidate, true, true, &keys, r.as_fd()).unwrap();
    assert!(!root.path.join("installation.json").exists());
    assert!(!root.executable().exists());
    assert_eq!(fs::read_to_string(unrelated).unwrap(), "keep");
    assert_eq!(
        keys.calls.borrow().as_slice(),
        [
            format!("prepare{account}"),
            format!("delete{account}"),
            format!("prepare{account}"),
            format!("delete{account}")
        ]
    );
    e.run(&candidate, true, true, &keys, r.as_fd()).unwrap();
}

#[test]
fn resume_terminal_purge_without_replacing_identity() {
    let home = tempfile::tempdir().unwrap();
    let r = root(&home.path().join(".local/share/data-mate"));
    fs::create_dir_all(&r.path).unwrap();
    let installation = r.initialize(None).unwrap();
    let id = installation.identity().installation_id.clone();
    {
        let mut l = installation.lifecycle(None).unwrap();
        l.cleanup(None).unwrap().begin_purge().unwrap();
    }
    // Recreate the terminal state after removal of SQLite, identity, and state locks.
    fs::rename(r.path.join("installation.json"), r.path.join("purge.json")).unwrap();
    for f in [
        "data-mate.db",
        "state.lock",
        "state-gate.lock",
        "lifecycle.lock",
    ] {
        fs::remove_file(r.path.join(f)).unwrap();
    }
    assert_eq!(r.installation(true).unwrap().identity().installation_id, id);
    let keys = Keys {
        fail: Cell::new(true),
        calls: Default::default(),
    };
    let (reader, _hold) = io::pipe().unwrap();
    let mut engine = Engine::new(&r, "1.2.3", "bash".into(), true).unwrap();
    let unused = home.path().join("candidate");
    engine
        .run(&unused, true, true, &keys, reader.as_fd())
        .unwrap();
    assert!(keys.calls.borrow().is_empty());
    assert!(!r.path.exists());
}

// Use a child process so synthetic agent locations cannot affect other tests.
#[test]
fn registration_ownership() {
    if std::env::var_os("DATA_MATE_AGENT_FIXTURE").is_none() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::create_dir(dir.join("bin")).unwrap();
        fs::write(dir.join(".agent-test-home"), "synthetic").unwrap();
        for name in agent::CLIENTS {
            let p = dir.join("bin").join(name);
            fs::write(&p, include_str!("fixtures/agent-client.py")).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "registration_ownership"])
            .env_clear()
            .env("DATA_MATE_AGENT_FIXTURE", "1")
            .env("HOME", dir)
            .env("CODEX_HOME", dir.join("codex"))
            .env("CLAUDE_CONFIG_DIR", dir.join("claude"))
            .env("OPENCODE_CONFIG", dir.join("profile.jsonc"))
            .env("PATH", dir.join("bin"))
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
    assert_eq!(
        fs::read(home.join(".agent-test-home")).unwrap(),
        b"synthetic"
    );
    let shared = home.join(".config/opencode/opencode.json");
    fs::create_dir_all(shared.parent().unwrap()).unwrap();
    let original =
        r#"{"mcp":{"servers":{"personal":{"type":"local","command":["/user/server"]}}}}"#;
    fs::write(&shared, original).unwrap();
    let kilo = home.join(".config/kilo/kilo.jsonc");
    fs::create_dir_all(kilo.parent().unwrap()).unwrap();
    fs::write(
        &kilo,
        r#"{
        // Keep this comment and server.
        "mcp": { "personal": { "type":"local", "command":["/user/server"] }, },
    }"#,
    )
    .unwrap();
    let grok = home.join(".grok/config.toml");
    fs::create_dir(grok.parent().unwrap()).unwrap();
    let blocked = "# Keep my settings.\ndisabled_mcp_servers = ['data-mate']\n";
    fs::write(&grok, blocked).unwrap();
    let root = root(&home.join(".local/share/data-mate"));
    fs::create_dir_all(root.path.join("bin")).unwrap();
    let tmp = root.path.join("bin/.data-mate.fixture");
    fs::write(&tmp, "fixture").unwrap();
    let store = root.initialize(None).unwrap();
    let mut lease = store.lifecycle(None).unwrap();
    lease.install_binary(".data-mate.fixture", None).unwrap();
    assert!(agent::status(&root, None).0.iter().all(|s| s.state
        == if s.name == "grok" {
            "disabled"
        } else {
            "pending"
        }));
    let (statuses, err) = agent::ensure_status(&root, &lease, None);
    assert_eq!(err, Some(agent::Error::Partial));
    assert_eq!(statuses[0].state, "failed");
    assert_eq!(statuses[1].state, "ready");
    assert_eq!(
        statuses.iter().find(|s| s.name == "grok").unwrap().state,
        "disabled"
    );
    assert_eq!(fs::read_to_string(&grok).unwrap(), blocked);
    fs::write(&grok, blocked.replace("data-mate", "other")).unwrap();
    agent::ensure(&root, &lease, None).unwrap();
    assert_eq!(
        fs::read_to_string(home.join("calls")).unwrap(),
        "codex add\nclaude add\n"
    );
    assert!(
        fs::read_to_string(home.join("profile.jsonc"))
            .unwrap()
            .contains("data-mate")
    );
    assert_eq!(fs::read_to_string(&shared).unwrap(), original);
    let doc = home.join("claude/.claude.json");
    let before = fs::read(&doc).unwrap();
    let mut user: serde_json::Value = serde_json::from_slice(&before).unwrap();
    user["mcpServers"]["data-mate"]["env"]["USER_SETTING"] = "custom".into();
    fs::write(&doc, user.to_string()).unwrap();
    assert!(
        agent::status(&root, None)
            .0
            .iter()
            .all(|s| s.state == "ready")
    );
    assert_eq!(
        agent::remove_owned(&root, &lease, None),
        Err(agent::Error::Conflict)
    );
    assert_eq!(fs::read_to_string(&doc).unwrap(), user.to_string());
    fs::write(&doc, before).unwrap();
    // Direct-file adapters can remove their owned entries after the client is uninstalled.
    for name in ["kilo", "opencode", "grok"] {
        fs::remove_file(home.join("bin").join(name)).unwrap();
    }
    agent::remove_owned(&root, &lease, None).unwrap();
    assert!(fs::read_to_string(&doc).unwrap().contains("user-server"));
    let kilo_doc = fs::read_to_string(&kilo).unwrap();
    assert!(
        kilo_doc.contains("// Keep this comment and server.")
            && kilo_doc.contains("/user/server")
            && !kilo_doc.contains("data-mate")
    );
    let grok_doc = fs::read_to_string(&grok).unwrap();
    assert!(
        grok_doc.contains("# Keep my settings.")
            && grok_doc.contains("other")
            && !grok_doc.contains("data-mate")
    );
    assert!(
        lease
            .read("registrations.json", 16384)
            .unwrap()
            .ends_with(br#""entries":[]}"#)
    );
}
