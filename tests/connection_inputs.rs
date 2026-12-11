//! Reject secret-bearing or invalid inputs before touching installation state.
use std::{
    io::Write,
    process::{Command, Stdio},
};

#[test]
fn connection_input_and_transfer_failures() {
    let tmp = tempfile::tempdir().unwrap();
    let run = |args: &[&str], input: &[u8]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_data-mate"));
        let mut child = cmd
            .env_remove("DATA_MATE_ROOT")
            .args(["--root", tmp.path().to_str().unwrap(), "db"])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let _ = child.stdin.take().unwrap().write_all(input);
        let o = child.wait_with_output().unwrap();
        assert_eq!(
            o.status.code(),
            Some(2),
            "{} {:?}",
            args.first().unwrap(),
            String::from_utf8_lossy(&o.stderr)
        );
        assert!(o.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&o.stderr).contains("synthetic-secret"));
        assert!(!tmp.path().join("installation.json").exists());
    };
    let long = vec![b'x'; (128 << 10) + 1];
    let cases: &[(&[&str], &[u8])] = &[
        (&["--password-stdin"], b"synthetic-secret\nextra\n"),
        (&["--password-stdin"], b"synthetic-secret\r"),
        (&["--password-stdin"], &long),
        (&["--password-stdin"], &[255]),
        (
            &["--credentials-stdin"],
            br#"{"password":"synthetic-secret","password":"b"}"#,
        ),
        (&["--credentials-stdin"], br#"{"extra":"synthetic-secret"}"#),
        (&["--credentials-stdin"], br#"{"password":null}"#),
        (&["--credentials-stdin"], b"{}"),
        (
            &[
                "--passwordless",
                "--host",
                "postgres://name:synthetic-secret@host/app",
            ],
            b"",
        ),
        (
            &[
                "--passwordless",
                "--proxy",
                "socks5://u:synthetic-secret@host:1080",
            ],
            b"",
        ),
        (&["--passwordless", "--ssh-enroll"], b""),
        (&["--password", "synthetic-secret"], b""),
        (
            &[
                "--passwordless",
                "--ssh-host",
                "jump",
                "--ssh-user",
                "u",
                "--proxy",
                "socks5://host:1080",
            ],
            b"",
        ),
        (&["--passwordless", "--tls-ca", "/tmp/ca.pem"], b""),
        (&["--passwordless", "--query-timeout", "-1ms"], b""),
        (&["--passwordless", "--query-timeout", "2147483648ms"], b""),
        (&["--passwordless", "--query-timeout", "1.5ms"], b""),
        (&["--passwordless", "--max-rows", "0"], b""),
        (&["--passwordless", "--alias", ""], b""),
        (&["--passwordless", "--driver", "mysql"], b""),
        (&["--passwordless", "--driver", "oracle"], b""),
        (&["--passwordless", "--yes=false"], b""),
        (&["--password-stdin", "--yes=false"], b"synthetic-secret"),
    ];
    for (flags, input) in cases {
        let mut args = vec![
            "add",
            "--alias",
            "db",
            "--host",
            "localhost",
            "--database",
            "app",
            "--username",
            "reader",
        ];
        args.extend_from_slice(flags);
        run(&args, input)
    }
    let csv = tmp.path().join("fixture.csv");
    for text in [
        "alias,alias,password\na,b,synthetic-secret\n",
        "alias,unknown,password\na,b,synthetic-secret\n",
        "alias,password\na,synthetic-secret,more\n",
        "alias,password\na,\"synthetic-secret\n",
    ] {
        std::fs::write(&csv, text).unwrap();
        run(&["import", csv.to_str().unwrap(), "--yes"], b"");
    }
}

#[test]
fn terminal_cancellation_preserves_input_modes_and_saved_state() {
    use data_mate_storage::{Profile, Root};
    use serde_json::json;
    let tmp = tempfile::tempdir().unwrap();
    let root = Root::resolve(false, Some(tmp.path()), tmp.path()).unwrap();
    let i = root.initialize(None).unwrap();
    let p:Profile=serde_json::from_value(json!({"id":data_mate_storage::new_id(),"alias":"existing","driver":"postgres","connection":{"host":"localhost","port":5432,"username":"reader","database":"app"},"transport":{"tls":{"mode":"disabled"}}})).unwrap();
    let rev = root.preview().unwrap().revision;
    let after = i
        .write_lease(None)
        .unwrap()
        .publish(&rev, vec![p], &[], || true)
        .unwrap();
    let check = Command::new("python3")
        .args([
            "tests/fixtures/connection_terminal.py",
            env!("CARGO_BIN_EXE_data-mate"),
        ])
        .arg(tmp.path())
        .output()
        .unwrap();
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stderr)
    );
    assert_eq!(root.preview().unwrap().revision, after);
}
