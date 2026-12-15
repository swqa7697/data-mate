//! Synthetic database peers expose the diagnostic stage and safe error without an external server.
#[path = "protocol/mysql.rs"]
mod mysql;
#[path = "protocol/postgres.rs"]
mod postgres;
use data_mate_core::pool::{DatabaseConnection, DatabaseError, Registry};
use serde_json::json;
use std::{
    io,
    net::{TcpListener, TcpStream},
    time::Duration,
};
// Isolate host database settings from parallel tests and verify silent diagnostics.
fn child(name: &str) -> bool {
    use std::process::{Command, Stdio};
    if std::env::var("DATA_MATE_PROTOCOL_TEST").as_deref() == Ok(name) {
        return true;
    }
    let dir = tempfile::tempdir().unwrap();
    let pass = dir.path().join("pgpass");
    let services = dir.path().join("pg_service.conf");
    std::fs::write(&pass, "*:*:*:*:ambient-synthetic\n").unwrap();
    std::fs::write(&services, "[fixture]\nhost=invalid.example\nuser=ambient\n").unwrap();
    let stderr = tempfile::tempfile().unwrap();
    let mut proc = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name])
        .env("DATA_MATE_PROTOCOL_TEST", name)
        .env("PGHOST", "invalid.example")
        .env("PGPORT", "1")
        .env("PGDATABASE", "ambient")
        .env("PGUSER", "ambient")
        .env("PGPASSWORD", "ambient-synthetic")
        .env("PGSERVICE", "fixture")
        .env("PGSERVICEFILE", &services)
        .env("PGPASSFILE", &pass)
        .env("PGSSLMODE", "require")
        .env("PGOPTIONS", "-c role=ambient")
        .env("MYSQL_PWD", "ambient-synthetic")
        .env("MYSQL_HOST", "invalid.example")
        .stdin(Stdio::null())
        .stderr(stderr.try_clone().unwrap())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(status) = proc.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        if std::time::Instant::now() > deadline {
            let _ = proc.kill();
            let _ = proc.wait();
            panic!("protocol fixture timed out");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        stderr.metadata().unwrap().len(),
        0,
        "driver wrote an upstream error to stderr"
    );
    false
}
fn scenario(
    driver: &str,
    case: &str,
    peer: impl FnOnce(TcpStream) -> io::Result<()> + Send,
    expected: Option<(&str, &str)>,
) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let p = json!({"driver":driver,"id":"synthetic","alias":"fixture","connection":{"host":"127.0.0.1","port":listener.local_addr().unwrap().port(),"username":"reader","database":if driver=="postgres"{Some("fixture")}else{None}},"transport":{"tls":{"mode":"disabled"}},"limits":{"query_timeout_ms":if case=="stall"{150}else{5000},"max_rows":100,"max_result_bytes":if case=="catalog"{1}else{0}}});
    std::thread::scope(|scope| {
        let t = scope.spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            socket
                .set_write_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            peer(socket)
        });
        let registry = Registry::<DatabaseConnection>::new(Duration::from_secs(30)).unwrap();
        let result = registry.execute_controlled(
            &Default::default(),
            &p,
            &json!({"password":"explicit-synthetic"}),
            &[],
            "revision",
            if case == "catalog" {
                "describe_database"
            } else {
                "test"
            },
            &json!({}),
        );
        match expected {
            Some((stage, code)) => {
                let DatabaseError {
                    stage: actual,
                    failure,
                    ..
                } = result.unwrap_err();
                assert_eq!(actual, stage, "{case}: {failure:?}");
                assert_eq!(failure.code, code, "{case}");
                assert!(!failure.message.contains("synthetic"));
            }
            None => {
                let r: serde_json::Value = serde_json::from_slice(&result.unwrap()).unwrap();
                assert_eq!(r["stage"], "read_only");
                assert_eq!(r["stages"].as_array().unwrap().len(), 5);
            }
        }
        if let Err(e) = t.join().unwrap() {
            assert!(
                matches!(
                    e.kind(),
                    io::ErrorKind::BrokenPipe
                        | io::ErrorKind::UnexpectedEof
                        | io::ErrorKind::ConnectionReset
                ),
                "{case}: {e}"
            );
        }
    });
}
