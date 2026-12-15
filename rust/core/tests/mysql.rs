#[path = "mysql/catalog.rs"]
mod catalog;
#[path = "support/database_mcp.rs"]
mod database_mcp;
#[path = "mysql/query.rs"]
mod query;
#[path = "support/relational.rs"]
mod relational;
#[path = "support/routes.rs"]
mod routes;
mod support;

use serde_json::json;
use std::{fs, path::Path};

#[test]
#[ignore = "requires an owned MySQL or MariaDB fixture"]
fn owned_mysql() {
    let pool = support::Database::new();
    let m = support::fixture("DATA_MATE_MYSQL_FIXTURE", "dm-my-", "3306/tcp");
    let root = Path::new(m["root"].as_str().unwrap());
    let pw = fs::read_to_string(root.join("reader-password")).unwrap();
    let secrets = json!({"password":pw.trim()});
    relational::prepare(&m, secrets["password"].as_str().unwrap());
    let mut profile = json!({"driver":m["driver"],"alias":"fixture","id":"native-test","connection":{"host":"localhost","port":m["port"],"username":"reader"},"transport":{"tls":{"mode":"verify-full","ca_file":root.join("ca.crt")}},"limits":{"query_timeout_ms":5000,"max_rows":100}});
    relational::account_grants(&pool, &m, &profile, &secrets);
    for mode in ["verify-full", "disabled"] {
        profile["transport"]["tls"]["mode"] = mode.into();
        let q=pool.execute(&profile,&secrets,"query",&json!({"sql":"SELECT id,amount FROM app.items WHERE id>? ORDER BY id","parameters":[2],"row_limit":1})).unwrap();
        assert_eq!(q["rows"], json!([[3, "3.00"]]));
        assert_eq!(q["truncated"], true);
    }
    let run = |tool: &str, args| {
        pool.execute(&profile, &secrets, tool, &args)
            .unwrap_or_else(|e| panic!("{tool}: {e}"))
    };
    let list = run("list_tables", json!({"schema":"app","page_size":1}));
    let next = run(
        "list_tables",
        json!({"schema":"app","page_size":1,"cursor":list["next_cursor"]}),
    );
    assert_ne!(list["tables"], next["tables"]);
    let table = run("describe_table", json!({"schema":"app","table":"items"}));
    assert!(!table["keys"].as_array().unwrap().is_empty());
    assert_eq!(table["relationships"][0]["target"]["name"], "target");
    assert!(
        table["columns"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["auto_increment"] == true)
    );
    let page = run("list_objects", json!({"schema":"app"}));
    for o in page["objects"].as_array().unwrap() {
        let item = run("describe_object", o.clone());
        assert!(item["routine"].is_object() || item["sequence"].is_object());
    }
    let db = run("describe_database", json!({}));
    assert!(
        db["schemas"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "app")
    );
    database_mcp::exercise(&pool, &profile, &secrets);
    routes::exercise(
        &pool,
        &m,
        &profile,
        &secrets,
        "query",
        &json!({"sql":"SELECT 1+2 AS total"}),
        Some((
            "query",
            json!({"sql":"SELECT app.bump()"}),
            "READ_ONLY_VIOLATION",
        )),
    );
    catalog::exercise(&pool, &m, &profile, &secrets);
    query::exercise(&pool, &m, &profile, &secrets);
    query::codec_table(&pool, &m, &profile, &secrets);
    let mut limited = profile.clone();
    limited["limits"]["query_timeout_ms"] = 300.into();
    pool.execute(&limited, &secrets, "query", &json!({"sql":"SELECT 1"}))
        .unwrap();
    let error = pool
        .0
        .execute_controlled(
            &Default::default(),
            &limited,
            &secrets,
            &[],
            "fixture-revision",
            "query",
            &json!({"sql":"SELECT 7+SLEEP(5)"}),
        )
        .unwrap_err();
    assert_eq!(error.failure.code, "QUERY_TIMEOUT");
    assert!(error.failure.retryable);
    assert_eq!(
        pool.execute(&limited, &secrets, "query", &json!({"sql":"SELECT 1"}))
            .unwrap()["row_count"],
        json!(1)
    );
    profile["connection"]["username"] = "root".into();
    let pw = fs::read_to_string(root.join("admin-password")).unwrap();
    assert_eq!(
        pool.execute(&profile, &json!({"password":pw.trim()}), "test", &json!({})),
        Err("READ_ONLY_VIOLATION".to_owned())
    );
}
