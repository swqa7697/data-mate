use super::{relational::admin, support};
use serde_json::{Value, json};

pub fn exercise(pool: &support::Database, m: &Value, p: &Value, s: &Value) {
    let mut p = p.clone();
    p["limits"]["max_rows"] = 50000.into();
    admin(m, include_str!("../support/sql/postgres_query.sql"));
    let query = |sql: &str| {
        pool.execute(&p, s, "query", &json!({"sql":sql}))
            .unwrap_or_else(|e| panic!("{sql}: {e}"))
    };
    let schema: Value = serde_json::from_str(include_str!(
        "../../../../internal/contracts/schemas/query.output.json"
    ))
    .unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    for line in include_str!("../support/sql/postgres_queries.tsv").lines() {
        let (name, sql) = line.split_once('\t').unwrap();
        let result = query(sql);
        validator
            .validate(&result)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
    }
    for (sql, rows) in [
        ("SELECT count(*) FROM app.mixed", json!([["1"]])),
        ("SELECT id FROM app.mixed", json!([[1]])),
        ("SELECT * FROM app.indirect", json!([[42]])),
        (
            "SELECT ARRAY[]::int[],NULL::text[],ARRAY[NULL,'one']::app.custom[]",
            json!([[[], null, [null, "one"]]]),
        ),
        (
            "SELECT '[0:1]={1,2}'::int[],ARRAY[9007199254740993::bigint],ARRAY['\\x01'::bytea]",
            json!([[[1, 2], ["9007199254740993"], ["AQ=="]]]),
        ),
        (
            "SELECT '[1,4)'::int4range,'127.0.0.1'::inet,'ok'::app.label",
            json!([["[1,4)", "127.0.0.1", "ok"]]),
        ),
        ("SELECT 1 AS id,2 AS id,3", json!([[1, 2, 3]])),
        ("SELECT id FROM app.safe_rls", json!([[1]])),
    ] {
        assert_eq!(query(sql)["rows"], rows, "{sql}");
    }
    let result = query("SELECT * FROM app.mixed");
    assert_eq!(
        result["rows"],
        json!([[
            1,
            "one",
            ["alpha", null, "NULL", "a,b", "quote\""],
            [["9007199254740993", "2"], ["3", null]],
            2
        ]])
    );
    assert_eq!(result["columns"][1]["type"], "app.custom");
    assert_eq!(result["columns"][1]["encoding"], "postgres_text");
    for (sql, code) in [
        ("SELECT secret FROM app.column_grants", "PERMISSION_DENIED"),
        ("SELECT app.policy_probe()", "READ_ONLY_VIOLATION"),
        ("SELECT * FROM app.rls", "READ_ONLY_VIOLATION"),
        ("DELETE FROM app.items", "READ_ONLY_VIOLATION"),
        (
            "WITH x AS (DELETE FROM app.items RETURNING *) SELECT * FROM x",
            "READ_ONLY_VIOLATION",
        ),
    ] {
        let err = pool
            .0
            .execute_controlled(
                &Default::default(),
                &p,
                s,
                &[],
                "fixture-revision",
                "query",
                &json!({"sql":sql}),
            )
            .unwrap_err();
        assert_eq!(err.failure.code, code);
        if code == "PERMISSION_DENIED" {
            assert_eq!(err.failure.sqlstate.as_deref(), Some("42501"));
        }
    }
    assert_eq!(admin(m, "SELECT n FROM hidden.audit;"), "0");
    query("SELECT id FROM app.column_grants");
    let table = pool
        .execute(
            &p,
            s,
            "describe_table",
            &json!({"schema":"app","table":"column_grants"}),
        )
        .unwrap();
    assert_eq!(table["columns"].as_array().unwrap().len(), 2);
    let page = pool
        .execute(&p, s, "list_tables", &json!({"schema":"app"}))
        .unwrap();
    assert!(
        page["tables"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "column_grants")
    );
    for (sql, params) in [
        (
            "SELECT $1::app.custom,$2::text[],$3::jsonb",
            json!(["one","{a,b}",{"n":9007199254740993_i64}]),
        ),
        ("SELECT id FROM app.items WHERE id=$1", json!([1])),
    ] {
        pool.execute(&p, s, "query", &json!({"sql":sql,"parameters":params}))
            .unwrap();
    }
    admin(m, "ALTER ROLE reader SET standard_conforming_strings=off;");
    pool.0.invalidate(p["id"].as_str().unwrap());
    assert_eq!(query(r"SELECT 'a\b'::text")["rows"][0][0], r"a\b");
    admin(m, "ALTER ROLE reader RESET standard_conforming_strings;");
    query(
        "SELECT pg_catalog.pg_advisory_lock(174937),pg_catalog.set_config('TimeZone','Asia/Tokyo',false)",
    );
    assert_eq!(
        query(
            "SELECT pg_catalog.pg_advisory_unlock(174937),pg_catalog.current_setting('TimeZone')"
        )["rows"],
        json!([[false, "UTC"]])
    );
}

pub fn codecs(pool: &support::Database, m: &Value, p: &Value, s: &Value) {
    let doc: Value = serde_json::from_str(include_str!(
        "../../../relational/testdata/postgres-codecs.json"
    ))
    .unwrap();
    let cases = doc["cases"].as_array().unwrap();
    let mut cast = Vec::new();
    let mut stored = Vec::new();
    let mut params = Vec::new();
    let mut expected = Vec::new();
    for (i, c) in cases.iter().enumerate() {
        let typ = c["type"].as_str().unwrap();
        assert!(typ.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'));
        cast.push(format!("${}::\"{typ}\" AS c{i}", i + 1));
        let literal = c["wire_text"].as_str().map_or("NULL".to_owned(), |s| {
            format!("'{}'", s.replace('\'', "''"))
        });
        stored.push(format!("{literal}::\"{typ}\" AS c{i}"));
        params.push(c["wire_text"].clone());
        expected.push(c["json"].clone());
    }
    let result = pool
        .execute(
            p,
            s,
            "query",
            &json!({"sql":format!("SELECT {}",cast.join(",")),"parameters":params}),
        )
        .unwrap();
    assert_eq!(result["rows"][0], json!(expected));
    admin(
        m,
        &format!(
            "CREATE TABLE app.native_codec_values AS SELECT {}; GRANT SELECT ON app.native_codec_values TO reader;",
            stored.join(",")
        ),
    );
    let result = pool
        .execute(
            p,
            s,
            "query",
            &json!({"sql":"SELECT * FROM app.native_codec_values"}),
        )
        .unwrap();
    assert_eq!(result["rows"][0], json!(expected));
    for (i, c) in cases.iter().enumerate() {
        assert_eq!(
            result["columns"][i]["encoding"], c["encoding"],
            "{}",
            c["name"]
        );
    }
    let raw=pool.0.execute_json(p,s,&[],"fixture-revision","query",&json!({"sql":r#"SELECT '{"n":9007199254740993,"n":9007199254740994}'::json,'2026-09-22 15:34:56+03'::timestamptz"#})).unwrap();
    let raw = std::str::from_utf8(&raw).unwrap();
    assert!(raw.contains(r#"9007199254740993,"n":9007199254740994"#));
    assert!(raw.contains("2026-09-22T12:34:56Z"));
}
