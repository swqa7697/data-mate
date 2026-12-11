//! Rust driver coverage on the same owned server used by the project integration suite.
#[path = "postgres/agents.rs"]
mod agents;
#[path = "postgres/catalog.rs"]
mod catalog;
#[path = "postgres/executor.rs"]
mod executor;
#[path = "postgres/query.rs"]
mod query;

use serde_json::{Value, json};
#[path = "support/database_mcp.rs"]
mod database_mcp;
#[path = "support/relational.rs"]
mod relational;
#[path = "support/routes.rs"]
mod routes;
mod support;
use std::{fs, path::Path};

#[test]
#[ignore = "requires an owned PostgreSQL fixture"]
fn owned_postgres() {
    let pool = support::Database::new();
    let m = support::fixture("DATA_MATE_PG_FIXTURE", "dm-pg-", "5432/tcp");
    let root = Path::new(m["root"].as_str().unwrap());
    let secret = fs::read_to_string(root.join("reader-password")).unwrap();
    let secrets = json!({"password":secret.trim()});
    relational::prepare(&m, secrets["password"].as_str().unwrap());
    let mut p = json!({"id":"native-fixture","alias":"fixture","driver":"postgres","connection":{"host":"localhost","port":m["port"],"username":"reader","database":"fixture"},"transport":{"tls":{"mode":"verify-full","ca_file":root.join("ca.crt")}},"limits":{"query_timeout_ms":5000,"max_rows":10,"max_result_bytes":0}});
    let call = |p: &Value, tool: &str, args: Value| {
        pool.execute(p, &secrets, tool, &args)
            .unwrap_or_else(|e| panic!("{tool}: {e}"))
    };
    assert!(
        call(&p, "test", json!({}))["server_version"]
            .as_u64()
            .unwrap()
            >= 160000
    );
    relational::account_grants(&pool, &m, &p, &secrets);
    let q = call(
        &p,
        "query",
        json!({"sql":"SELECT $1::bigint,ARRAY[1,NULL,3],$2::numeric","parameters":["9007199254740993","1.000"]}),
    );
    assert_eq!(
        q["rows"],
        json!([["9007199254740993", [1, null, 3], "1.000"]])
    );
    let q = call(
        &p,
        "query",
        json!({"sql":"SELECT * FROM generate_series(1,5)","row_limit":2}),
    );
    assert_eq!(q["truncated"], true);
    assert_eq!(q["row_count"], 2);
    let page = call(&p, "list_tables", json!({"schema":"app","page_size":1}));
    assert_eq!(page["tables"].as_array().unwrap().len(), 1);
    let token = page["next_cursor"].as_str().unwrap();
    let next = call(
        &p,
        "list_tables",
        json!({"schema":"app","page_size":1,"cursor":token}),
    );
    assert_ne!(page["tables"], next["tables"]);
    let d = call(
        &p,
        "describe_table",
        json!({"schema":"app","table":"items"}),
    );
    assert!(!d["columns"].as_array().unwrap().is_empty());
    assert_eq!(d["keys"][0]["kind"], "primary");
    assert_eq!(d["relationships"][0]["target"]["name"], "target");
    let d = call(&p, "describe_database", json!({}));
    assert!(
        d["schemas"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "app")
    );
    let objects = call(
        &p,
        "list_objects",
        json!({"schema":"app","kind":"type","page_size":5}),
    );
    assert!(!objects["objects"].as_array().unwrap().is_empty());
    for (kind, name, extra, key) in [
        ("type", "custom", json!({}), "enum_labels"),
        ("sequence", "counter", json!({}), "increment"),
        (
            "routine",
            "policy_probe",
            json!({"identity_arguments":""}),
            "language",
        ),
    ] {
        let mut args = json!({"schema":"app","kind":kind,"name":name});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let obj = call(&p, "describe_object", args);
        assert!(!obj[kind][key].is_null());
    }
    let bounded = pool
        .0
        .execute_controlled(
            &Default::default(),
            &p,
            &secrets,
            &[],
            "fixture-revision",
            "query",
            &json!({"sql":"SELECT 1/0"}),
        )
        .unwrap_err();
    assert_eq!(bounded.failure.sqlstate.as_deref(), Some("22012"));

    std::thread::scope(|scope| {
        let op = data_mate_core::pool::Operation::default();
        let token = op.clone();
        let registry = &pool.0;
        let profile = &p;
        let credentials = &secrets;
        let worker = scope.spawn(move || {
            registry.execute_controlled(
                &token,
                profile,
                credentials,
                &[],
                "fixture-revision",
                "query",
                &json!({"sql":"SELECT /* native cancellation */ pg_sleep(30)"}),
            )
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
        loop {
            let activity = call(
                profile,
                "query",
                json!({"sql":"SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_stat_activity WHERE state='active' AND query LIKE 'SELECT /* native cancellation */%')"}),
            );
            if activity["rows"][0][0] == true {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "active query did not reach the fixture"
            );
            std::thread::yield_now();
        }
        op.cancel();
        assert_eq!(
            worker.join().unwrap().unwrap_err().failure.code,
            "CANCELLED"
        );
    });
    pool.0.invalidate(p["id"].as_str().unwrap());
    let stale = pool
        .execute(
            &p,
            &secrets,
            "list_tables",
            &json!({"schema":"app","page_size":1,"cursor":token}),
        )
        .unwrap_err();
    assert_eq!(stale, "STALE_CURSOR");
    agents::exercise(&m, &p, &secrets);
    database_mcp::exercise(&pool, &p, &secrets);
    routes::exercise(
        &pool,
        &m,
        &p,
        &secrets,
        "query",
        &json!({"sql":"SELECT 1+2 AS total"}),
        Some((
            "query",
            json!({"sql":"SELECT app.policy_probe()"}),
            "READ_ONLY_VIOLATION",
        )),
    );
    query::exercise(&pool, &m, &p, &secrets);
    query::codecs(&pool, &m, &p, &secrets);
    executor::exercise(&pool, &m, &p, &secrets);
    catalog::objects(&pool, &m, &p, &secrets);
    executor::pool_lifecycle(&pool, &m, &p, &secrets);
    executor::measurements(&m, &p, &secrets);
    catalog::database(&pool, &m, &p, &secrets);
    p["connection"]["username"] = "postgres".into();
    let admin = fs::read_to_string(root.join("admin-password")).unwrap();
    assert_eq!(
        pool.execute(&p, &json!({"password":admin.trim()}), "test", &json!({}))
            .unwrap_err(),
        "READ_ONLY_VIOLATION"
    );
}
