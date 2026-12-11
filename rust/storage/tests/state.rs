//! The store must reject unsafe files before SQLite opens them.
use data_mate_storage::{Profile, REVISION, Root, Snapshot};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
};

fn root(path: &Path) -> Root {
    Root::resolve(false, Some(path), path).unwrap()
}
fn profile() -> Value {
    serde_json::from_str::<Value>(include_str!(
        "../../../internal/config/testdata/profiles.json"
    ))
    .unwrap()["connections"][0]
        .clone()
}
fn snapshot(p: Value) -> Option<Snapshot> {
    Snapshot::new(vec![serde_json::from_value(p).ok()?], 0).ok()
}

#[test]
fn profile_revisions_and_legacy_limits() {
    let raw = profile();
    let mut first: Profile = serde_json::from_value(raw.clone()).unwrap();
    first.credential_ref = Some(data_mate_storage::new_id());
    let mut second = first.clone();
    second.id = data_mate_storage::new_id();
    second.alias = "other".into();
    assert!(Snapshot::new(vec![first.clone(), second.clone()], 0).is_err());
    second.credential_ref = None;
    let revision = Snapshot::new(vec![first.clone(), second.clone()], 0)
        .unwrap()
        .revision;
    first.id.make_ascii_uppercase();
    assert_eq!(
        revision,
        Snapshot::new(vec![second, first], 0).unwrap().revision
    );
    for (pointer, value) in [
        ("/id", json!("invalid")),
        ("/alias", json!("Analytics")),
        ("/alias", json!("1bad")),
        ("/driver", json!("oracle")),
        ("/connection/port", json!(0)),
        ("/connection/port", json!(65536)),
        ("/connection/database", Value::Null),
        ("/transport/tls", json!({"mode":"disabled","ca_file":"/ca"})),
        (
            "/transport/tls",
            json!({"mode":"verify-full","ca_file":"relative"}),
        ),
        (
            "/transport",
            json!({"tls":{"mode":"disabled"},"ssh":{"host":"h","port":22,"user":"u","auth":"key"},"proxy":{"host":"h","port":1080,"kind":"socks5"}}),
        ),
    ] {
        let mut p = raw.clone();
        *p.pointer_mut(pointer).unwrap() = value;
        assert!(snapshot(p).is_none(), "{pointer}");
    }
    for (driver, db, ok) in [
        ("postgres", None, false),
        ("mysql", None, true),
        ("mysql", Some("app"), false),
        ("mariadb", None, true),
        ("redis", Some("0"), true),
        ("redis", Some("01"), false),
        ("redis", Some("2147483648"), false),
        ("mongodb", None, false),
        ("mongodb", Some("$external"), false),
        ("mongodb", Some(&"é".repeat(32)), false),
    ] {
        let mut p = raw.clone();
        p["driver"] = json!(driver);
        if let Some(s) = db {
            p["connection"]["database"] = json!(s)
        } else {
            p["connection"].as_object_mut().unwrap().remove("database");
        }
        assert_eq!(snapshot(p).is_some(), ok, "{driver} {db:?}");
    }
    for (limits, expect) in [
        (
            json!({"max_rows":12,"query_timeout_ms":750,"max_result_bytes":2048}),
            Some((50000, 0)),
        ),
        (json!({"version":2,"max_rows":12}), Some((12, 0))),
        (
            json!({"version":2,"query_timeout_ms":2147483647}),
            Some((50000, i32::MAX)),
        ),
        (json!({"version":2,"query_timeout_ms":2147483648u64}), None),
        (json!({"version":2,"query_timeout_ms":-1}), None),
        (json!({"version":2,"max_rows":0}), None),
        (json!({"version":4}), None),
        (json!({"version":null}), None),
    ] {
        let mut p = raw.clone();
        p["limits"] = limits.clone();
        assert_eq!(
            snapshot(p).and_then(|s| s.connections[0]
                .limits
                .as_ref()
                .map(|l| (l.max_rows, l.query_timeout_ms))),
            expect,
            "{limits}"
        );
    }
    let mut secret = raw.clone();
    secret["connection"]["password"] = json!("synthetic");
    assert!(snapshot(secret).is_none());
    let many = (0..129)
        .map(|i| {
            let mut p: Profile = serde_json::from_value(raw.clone()).unwrap();
            p.id = data_mate_storage::new_id();
            p.alias = format!("db-{i}");
            p
        })
        .collect();
    assert!(Snapshot::new(many, 0).is_err());
}
#[test]
fn owned_store_rejects_substitution_and_preserves_unrelated_files() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("data");
    fs::create_dir(&path).unwrap();
    let r = root(&path);
    assert!(r.preview().unwrap().connections.is_empty());
    assert_eq!(fs::read_dir(&path).unwrap().count(), 0);
    let installation = r.initialize(None).unwrap();
    let raw = profile();
    let s = r.preview().unwrap();
    let next = installation
        .write_lease(None)
        .unwrap()
        .publish(
            &s.revision,
            vec![serde_json::from_value(raw).unwrap()],
            &[],
            || true,
        )
        .unwrap();
    assert_eq!(r.preview().unwrap().revision, next);
    assert_eq!(
        installation
            .write_lease(None)
            .unwrap()
            .publish(&s.revision, vec![], &[], || true)
            .unwrap_err(),
        REVISION
    );
    let db = path.join("data-mate.db");
    let before = fs::read(&db).unwrap();
    let saved = tmp.path().join("saved");
    fs::rename(&db, &saved).unwrap();
    for kind in [
        "missing",
        "symlink",
        "hardlink",
        "directory",
        "malformed",
        "mode",
    ] {
        match kind {
            "missing" => {}
            "symlink" => symlink(&saved, &db).unwrap(),
            "hardlink" => fs::hard_link(&saved, &db).unwrap(),
            "directory" => fs::create_dir(&db).unwrap(),
            "malformed" => {
                fs::write(&db, b"not sqlite").unwrap();
                fs::set_permissions(&db, fs::Permissions::from_mode(0o600)).unwrap()
            }
            "mode" => {
                fs::copy(&saved, &db).unwrap();
                fs::set_permissions(&db, fs::Permissions::from_mode(0o644)).unwrap()
            }
            _ => unreachable!(),
        }
        assert!(r.preview().is_err(), "{kind}");
        assert_eq!(fs::read(&saved).unwrap(), before);
        match kind {
            "missing" => {}
            "directory" => fs::remove_dir(&db).unwrap(),
            _ => fs::remove_file(&db).unwrap(),
        }
    }
    fs::rename(&saved, &db).unwrap();
    for sidecar in [
        "data-mate.db-journal",
        "data-mate.db-wal",
        "data-mate.db-shm",
    ] {
        let side = path.join(sidecar);
        symlink(&db, &side).unwrap();
        assert!(r.preview().is_err(), "{sidecar}");
        fs::remove_file(side).unwrap();
    }
    assert_eq!(r.preview().unwrap().revision, next);
    let identity = path.join("installation.json");
    let original = fs::read(&identity).unwrap();
    for (key, value) in [
        ("version", json!(1)),
        ("root_digest", json!("foreign")),
        ("executable", json!(saved)),
    ] {
        let mut v: Value = serde_json::from_slice(&original).unwrap();
        v[key] = value;
        fs::write(&identity, serde_json::to_vec(&v).unwrap()).unwrap();
        assert!(r.preview().is_err(), "{key}");
    }
    fs::write(&identity, original).unwrap();
    assert_eq!(fs::read(&db).unwrap(), before);
}

#[test]
fn interrupted_publication_and_state_leases() {
    use std::{
        io::{Read, Write},
        os::fd::AsFd,
        process::{Command, Stdio},
    };
    const CHILD: &str = "DATA_MATE_TEST_STATE_LEASE";
    if let Some(path) = std::env::var_os(CHILD) {
        let r = root(Path::new(&path));
        let i = r.installation(false).unwrap();
        if std::env::var_os("DATA_MATE_TEST_HOT_JOURNAL").is_some() {
            let _lease = i.write_lease(None).unwrap();
            let db = rusqlite::Connection::open(r.path.join("data-mate.db")).unwrap();
            db.execute_batch("PRAGMA journal_mode=DELETE; PRAGMA cache_size=1; BEGIN IMMEDIATE; UPDATE installation SET generation=generation+1; CREATE TABLE scratch(v);").unwrap();
            for _ in 0..128 {
                db.execute("INSERT INTO scratch VALUES(zeroblob(8192))", [])
                    .unwrap();
            }
            std::process::exit(0);
        }
        let _lease = i.read_lease(None).unwrap();
        println!("state lease ready");
        std::io::stdout().flush().unwrap();
        std::io::stdin().read_to_end(&mut Vec::new()).unwrap();
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let r = root(temp.path());
    let i = r.initialize(None).unwrap();
    let s = r.preview().unwrap();
    let child = || {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "interrupted_publication_and_state_leases",
            "--nocapture",
        ])
        .env(CHILD, temp.path());
        cmd
    };
    let mut c = child()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::BufRead;
    let mut output = std::io::BufReader::new(c.stdout.take().unwrap());
    loop {
        let mut line = String::new();
        assert_ne!(output.read_line(&mut line).unwrap(), 0);
        if line.contains("state lease ready") {
            break;
        }
    }
    let (signal, wake) = std::io::pipe().unwrap();
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| i.write_lease(Some(signal.as_fd())).err());
        drop(wake);
        assert_eq!(waiting.join().unwrap(), Some(data_mate_storage::CANCELLED));
    });
    drop(c.stdin.take());
    assert!(c.wait().unwrap().success());
    let w = i.write_lease(None).unwrap();
    assert!(
        w.publish(
            &s.revision,
            vec![serde_json::from_value(profile()).unwrap()],
            &[],
            || false
        )
        .is_err()
    );
    drop(w);
    assert_eq!(r.preview().unwrap().revision, s.revision);
    assert!(
        child()
            .env("DATA_MATE_TEST_HOT_JOURNAL", "1")
            .output()
            .unwrap()
            .status
            .success()
    );
    let journal = temp.path().join("data-mate.db-journal");
    let pending = fs::read(&journal).unwrap();
    assert!(r.preview().is_err());
    assert_eq!(fs::read(&journal).unwrap(), pending);
    let reopened = r.initialize(None).unwrap();
    let w = reopened.write_lease(None).unwrap();
    let s = w.reader().unwrap().snapshot().unwrap();
    w.publish(
        &s.revision,
        vec![serde_json::from_value(profile()).unwrap()],
        &[],
        || true,
    )
    .unwrap();
    drop(w);
    assert_eq!(r.preview().unwrap().connections.len(), 1);
}
