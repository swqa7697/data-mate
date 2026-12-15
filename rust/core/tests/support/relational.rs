use serde_json::Value;
use std::process::Command;
/// Run administrator SQL only after fixture() verified the owned container and loopback port.
#[track_caller]
pub fn admin(manifest: &Value, sql: &str) -> String {
    use std::{io::Write, process::Stdio};
    let mut cmd = Command::new("docker");
    cmd.args(["exec", "-i", manifest["container"].as_str().unwrap()]);
    match manifest["driver"].as_str().unwrap() {
        "postgres" => cmd.args([
            "psql",
            "-X",
            "-qAt",
            "--set=ON_ERROR_STOP=on",
            "-U",
            "postgres",
            "-d",
            "fixture",
        ]),
        "mysql" => cmd.args([
            "mysql",
            "--defaults-extra-file=/fixture/client.cnf",
            "--batch",
            "--skip-column-names",
            "--binary-mode",
            "--default-character-set=utf8mb4",
        ]),
        "mariadb" => cmd.args([
            "mariadb",
            "--defaults-extra-file=/fixture/client.cnf",
            "--batch",
            "--skip-column-names",
            "--binary-mode",
            "--default-character-set=utf8mb4",
        ]),
        _ => panic!("invalid driver"),
    };
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(sql.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let diagnostic = stderr
            .lines()
            .find(|s| s.starts_with("ERROR"))
            .map(|s| s.split(':').next().unwrap_or("ERROR"))
            .unwrap_or("database client exited");
        panic!("owned database command failed ({diagnostic})");
    }
    String::from_utf8(out.stdout).unwrap().trim_end().to_owned()
}

/// Initialize the reader and catalog used by the database and application scenarios.
pub fn prepare(manifest: &Value, password: &str) {
    assert!(password.len() == 64 && password.bytes().all(|c| c.is_ascii_hexdigit()));
    let driver = manifest["driver"].as_str().unwrap();
    match driver {
        "postgres" => {
            admin(
                manifest,
                &format!("CREATE ROLE reader LOGIN PASSWORD '{password}';"),
            );
            admin(manifest, include_str!("sql/postgres.sql"));
        }
        "mysql" | "mariadb" => {
            admin(
                manifest,
                &format!("CREATE USER 'reader'@'%' IDENTIFIED BY '{password}';"),
            );
            admin(manifest, include_str!("sql/mysql.sql"));
            admin(
                manifest,
                if driver == "mysql" {
                    "GRANT SHOW_ROUTINE ON *.* TO 'reader'@'%';"
                } else {
                    "CREATE SEQUENCE app.counter START WITH 5 INCREMENT BY 2;"
                },
            );
        }
        _ => panic!("invalid driver"),
    }
}

/// Check every write privilege against a fresh authenticated diagnostic connection.
pub fn account_grants(pool: &super::support::Database, m: &Value, p: &Value, secrets: &Value) {
    use serde_json::json;
    let driver = m["driver"].as_str().unwrap();
    let (common, variant) = match driver {
        "postgres" => {
            let version = admin(m, "SHOW server_version_num;").parse::<u32>().unwrap();
            (
                include_str!("sql/postgres_common_grants.tsv"),
                if version >= 170000 {
                    include_str!("sql/postgres_17_grants.tsv")
                } else {
                    ""
                },
            )
        }
        "mysql" => (
            include_str!("sql/mysql_common_grants.tsv"),
            include_str!("sql/mysql_only_grants.tsv"),
        ),
        "mariadb" => (
            include_str!("sql/mysql_common_grants.tsv"),
            include_str!("sql/mariadb_only_grants.tsv"),
        ),
        _ => unreachable!(),
    };
    for row in common.lines().chain(variant.lines()) {
        let (grant, revoke) = row.split_once('\t').unwrap();
        admin(m, &format!("{grant};"));
        let admission = pool.execute(p, secrets, "test", &json!({}));
        admin(m, &format!("{revoke};"));
        assert_eq!(admission, Err("READ_ONLY_VIOLATION".into()), "{grant}");
    }
    if driver == "postgres" {
        admin(
            m,
            "GRANT pg_read_all_data, pg_monitor, pg_use_reserved_connections TO reader; GRANT writer TO reader WITH INHERIT FALSE, SET FALSE; GRANT TEMP ON DATABASE fixture TO reader;",
        );
        in_pg_session(
            m,
            "CREATE TEMP TABLE account_temp(id int); ALTER TABLE account_temp OWNER TO reader;",
            || {
                pool.execute(p, secrets, "test", &json!({})).unwrap();
            },
        );
        admin(
            m,
            "REVOKE pg_read_all_data, pg_monitor, pg_use_reserved_connections, writer FROM reader;",
        );
    } else {
        admin(
            m,
            "GRANT viewer TO 'reader'@'%'; GRANT PROCESS ON *.* TO 'reader'@'%';",
        );
        pool.execute(p, secrets, "test", &json!({})).unwrap();
        admin(
            m,
            "REVOKE viewer FROM 'reader'@'%'; REVOKE PROCESS ON *.* FROM 'reader'@'%';",
        );
    }

    let query = || pool.execute(p, secrets, "query", &json!({"sql":"SELECT 1"}));
    query().unwrap();
    let first = common.lines().next().unwrap();
    let (grant, revoke) = first.split_once('\t').unwrap();
    admin(m, &format!("{grant};"));
    query().expect("a live pool retains reader approval");
    assert_eq!(
        pool.execute(p, secrets, "test", &json!({})),
        Err("READ_ONLY_VIOLATION".into())
    );
    pool.0.invalidate(p["id"].as_str().unwrap());
    assert_eq!(query(), Err("READ_ONLY_VIOLATION".into()));
    admin(m, &format!("{revoke};"));
    query().expect("revocation permits a new audit");
}

/// Keep the PostgreSQL administrator session open so the reader owns a temporary table during the audit.
pub fn in_pg_session(m: &Value, sql: &str, test: impl FnOnce()) {
    use std::{
        io::{BufRead, BufReader, Write},
        process::Stdio,
    };
    let mut child = Command::new("docker")
        .args([
            "exec",
            "-i",
            m["container"].as_str().unwrap(),
            "psql",
            "-X",
            "-qAt",
            "--set=ON_ERROR_STOP=on",
            "-U",
            "postgres",
            "-d",
            "fixture",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    writeln!(input, "{sql}\n\\echo ready").unwrap();
    input.flush().unwrap();
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    assert_eq!(line.trim_end(), "ready");
    test();
    drop(input);
    assert!(child.wait().unwrap().success());
}

pub fn validate(tool: &str, result: &Value) {
    use std::{collections::HashMap, sync::LazyLock};
    macro_rules! schema {
        ($name:literal) => {
            include_str!(concat!(
                "../../../../internal/contracts/schemas/",
                $name,
                ".output.json"
            ))
        };
    }
    static VALIDATORS: LazyLock<HashMap<&str, jsonschema::Validator>> = LazyLock::new(|| {
        [
            ("list_tables", schema!("list_tables")),
            ("describe_table", schema!("describe_table")),
            ("list_objects", schema!("list_objects")),
            ("describe_object", schema!("describe_object")),
            ("describe_database", schema!("db-describe")),
            ("query", schema!("query")),
        ]
        .into_iter()
        .map(|(name, raw)| {
            (
                name,
                jsonschema::validator_for(&serde_json::from_str(raw).unwrap()).unwrap(),
            )
        })
        .collect()
    });
    VALIDATORS[tool]
        .validate(result)
        .unwrap_or_else(|e| panic!("{tool}: {e}"));
}
