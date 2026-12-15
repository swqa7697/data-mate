use super::{relational::admin, support};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub fn exercise(pool: &support::Database, m: &Value, p: &Value, secrets: &Value) {
    let mut p = p.clone();
    p["limits"] = json!({"query_timeout_ms":0,"max_rows":50000,"max_result_bytes":0});
    let run = |sql: &str| {
        pool.execute(&p, secrets, "query", &json!({"sql":sql}))
            .unwrap_or_else(|e| panic!("{sql}: {e}"))
    };
    let mysql = m["driver"] == "mysql";
    let common = [
        "SELECT COUNT(*) AS n FROM app.items",
        "SELECT id FROM hidden.target",
        "WITH x AS (SELECT 1 AS n) SELECT n FROM x",
        "SELECT 1;",
        "SHOW TABLES FROM app",
        "SHOW CREATE TABLE app.items",
        "EXPLAIN SELECT * FROM app.items",
        "DESCRIBE app.items",
        "SELECT * FROM `Dot.Schema`.`a.b`",
        "SELECT app.double_it(21)",
    ];
    let extra: &[&str] = if mysql {
        &[
            "EXPLAIN ANALYZE SELECT * FROM app.items",
            "TABLE hidden.target",
            "VALUES ROW(1, 'a')",
        ]
    } else {
        &["ANALYZE SELECT * FROM app.items", "VALUES (1, 'a')"]
    };
    for sql in common.iter().chain(extra) {
        run(sql);
    }
    let params=pool.execute(&p,secrets,"query",&json!({"sql":"SELECT name, amount, ? AS flag FROM app.items WHERE id = ? AND amount > ?", "parameters":[true,1,"0.5"]})).unwrap();
    assert_eq!(params["rows"][0][0], "one");
    assert_eq!(params["rows"][0][1], "1.50");
    assert!(matches!(&params["rows"][0][2],v if v=="1" || v==1));
    let timer = if mysql {
        "max_execution_time"
    } else {
        "max_statement_time"
    };
    let result = run(&format!(
        "SELECT @@session.{timer}=@@global.{timer} AND @@session.lock_wait_timeout=@@global.lock_wait_timeout AND @@session.innodb_lock_wait_timeout=@@global.innodb_lock_wait_timeout"
    ));
    assert!(matches!(&result["rows"][0][0],v if v=="1" || v==1));
    for (sql, params, code) in [
        ("SELECT * FROM items", json!([]), "INVALID_ARGUMENT"),
        (
            "SELECT * FROM secret.hidden_rows",
            json!([]),
            "PERMISSION_DENIED",
        ),
        ("SELECT app.bump()", json!([]), "READ_ONLY_VIOLATION"),
        ("DELETE FROM app.items", json!([]), "READ_ONLY_VIOLATION"),
        ("SELECT @x := 1", json!([]), "READ_ONLY_VIOLATION"),
        ("SELECT 1 INTO @x", json!([]), "READ_ONLY_VIOLATION"),
        (
            "SELECT * FROM app.items FOR UPDATE",
            json!([]),
            "READ_ONLY_VIOLATION",
        ),
        (
            "SELECT * FROM app.items INTO OUTFILE '/tmp/data-mate'",
            json!([]),
            "READ_ONLY_VIOLATION",
        ),
        ("SELECT ?", json!([]), "INVALID_ARGUMENT"),
        ("SELECT 1", json!([1]), "INVALID_ARGUMENT"),
        ("SELECT 1 /*!50000 , 2 */", json!([]), "QUERY_UNSUPPORTED"),
    ] {
        let error = pool
            .0
            .execute_controlled(
                &Default::default(),
                &p,
                secrets,
                &[],
                "fixture-revision",
                "query",
                &json!({"sql":sql,"parameters":params}),
            )
            .unwrap_err();
        assert_eq!(error.failure.code, code, "{sql}");
        if sql == "SELECT * FROM items" {
            assert!(error.failure.message.contains("database.table"));
        }
    }
    assert_eq!(admin(m, "SELECT n FROM app.counter_log;"), "0");
    let lock = run("SELECT GET_LOCK('data-mate-fixture', 0)");
    assert!(matches!(&lock["rows"][0][0],v if v=="1" || v==1));
    assert_eq!(admin(m, "SELECT IS_FREE_LOCK('data-mate-fixture');"), "1");
    let result = pool
        .execute(
            &p,
            secrets,
            "query",
            &json!({"sql":"SELECT id FROM app.items ORDER BY id","row_limit":3}),
        )
        .unwrap();
    assert_eq!(result["truncated"], true);
    assert_eq!(result["row_count"], 3);
    let mut limited = p.clone();
    limited["limits"]["max_result_bytes"] = 2048.into();
    let result = pool
        .execute(
            &limited,
            secrets,
            "query",
            &json!({"sql":"SELECT REPEAT('x', 500) FROM app.items"}),
        )
        .unwrap();
    assert_eq!(result["truncated"], true);
    assert!((1..10).contains(&result["row_count"].as_u64().unwrap()));
    let envelope =
        json!({"structuredContent":result,"content":[{"type":"text","text":result.to_string()}]});
    assert!(serde_json::to_vec(&envelope).unwrap().len() <= 2048);
    let large = run("SELECT REPEAT('x', 9 * 1024 * 1024)");
    assert_eq!(large["truncated"], false);
    assert_eq!(large["rows"][0][0].as_str().unwrap().len(), 9 << 20);
    drop(large);
    let operation = data_mate_core::pool::Operation::default();
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            pool.0.execute_controlled(
                &operation,
                &p,
                secrets,
                &[],
                "fixture-revision",
                "query",
                &json!({"sql":"SELECT SLEEP(30)"}),
            )
        });
        let check = "SELECT COUNT(*) FROM information_schema.PROCESSLIST WHERE USER='reader' AND INFO LIKE 'SELECT SLEEP%';";
        let end = Instant::now() + Duration::from_secs(8);
        while admin(m, check) == "0" {
            assert!(
                Instant::now() < end,
                "server did not start the fixture query"
            );
        }
        operation.cancel();
        assert_eq!(
            worker.join().unwrap().unwrap_err().failure.code,
            "CANCELLED"
        );
        while admin(m, check) != "0" {
            assert!(Instant::now() < end, "server retained the cancelled query");
        }
    });
    run("SELECT 1");
}

pub fn codec_table(pool: &support::Database, m: &Value, p: &Value, secrets: &Value) {
    let doc: Value = serde_json::from_str(include_str!(
        "../../../relational/testdata/mysql-codecs.json"
    ))
    .unwrap();
    let cases = doc["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| {
            c["flavors"]
                .as_array()
                .is_none_or(|v| v.contains(&m["driver"]))
        })
        .collect::<Vec<_>>();
    let columns = cases
        .iter()
        .enumerate()
        .map(|(i, c)| format!("c{i} {}", c["column"].as_str().unwrap()))
        .collect::<Vec<_>>()
        .join(",");
    let literals = cases
        .iter()
        .map(|c| c["literal"].as_str().unwrap())
        .collect::<Vec<_>>()
        .join(",");
    admin(
        m,
        &format!(
            "SET SESSION sql_mode=''; SET SESSION time_zone='+00:00'; CREATE TABLE app.native_codec_values({columns}); INSERT INTO app.native_codec_values VALUES ({literals});"
        ),
    );
    let result = pool
        .execute(
            p,
            secrets,
            "query",
            &json!({"sql":"SELECT * FROM app.native_codec_values"}),
        )
        .unwrap();
    assert_eq!(result["row_count"], 1);
    assert_eq!(result["columns"].as_array().unwrap().len(), cases.len());
    for (i, c) in cases.iter().enumerate() {
        assert_eq!(result["rows"][0][i], c["json"], "{}", c["name"]);
        assert_eq!(result["columns"][i]["type"], c["type"], "{}", c["name"]);
        assert_eq!(
            result["columns"][i]["encoding"], c["encoding"],
            "{}",
            c["name"]
        );
    }
    let schema: Value = serde_json::from_str(include_str!(
        "../../../../internal/contracts/schemas/query.output.json"
    ))
    .unwrap();
    jsonschema::validator_for(&schema)
        .unwrap()
        .validate(&result)
        .unwrap();
}
