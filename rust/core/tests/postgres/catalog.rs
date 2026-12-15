use super::{
    relational::{admin, validate},
    support,
};
use serde_json::{Value, json};
use std::collections::HashSet;
fn names<'a>(v: &'a Value, key: &str) -> Vec<&'a str> {
    v[key]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["name"].as_str().unwrap())
        .collect()
}
pub fn objects(pool: &support::Database, m: &Value, p: &Value, s: &Value) {
    admin(m, include_str!("../support/sql/postgres_objects.sql"));
    let run = |tool: &str, args: Value| {
        let v = pool
            .execute(p, s, tool, &args)
            .unwrap_or_else(|e| panic!("{tool} {args}: {e}"));
        validate(tool, &v);
        v
    };
    let describe = |kind: &str, name: &str, sig: Option<&str>| {
        let mut args = json!({"kind":kind,"schema":"catalog","name":name});
        if let Some(sig) = sig {
            args["identity_arguments"] = sig.into();
        }
        run("describe_object", args)
    };
    let system = run(
        "describe_object",
        json!({"kind":"type","schema":"pg_catalog","name":"record"}),
    );
    assert_eq!(system["type"]["kind"], "pseudo");
    let probe = describe("routine", "a_probe", Some(""));
    let r = &probe["routine"];
    assert!(
        r["definition"]
            .as_str()
            .unwrap()
            .contains("must not execute")
    );
    assert_eq!(r["volatility"], "immutable");
    assert_eq!(
        describe("routine", "procedure_probe", Some(""))["routine"]["kind"],
        "procedure"
    );
    assert!(describe("routine", "total", Some("integer"))["routine"]["aggregate"].is_object());
    assert_eq!(
        describe("type", "mood", None)["type"]["enum_labels"],
        json!(["z", "a"])
    );
    let label = describe("type", "label", None);
    let t = &label["type"];
    assert!(t["base_type"].is_string() && t["default"].is_string() && t["not_null"] == true);
    assert!(
        t["constraints"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["kind"] == "check")
    );
    assert_eq!(
        describe("type", "pair", None)["type"]["attributes"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        describe("type", "int_range", None)["type"]["range"]["subtype"],
        "integer"
    );
    assert_eq!(
        describe("type", "int_multirange", None)["type"]["kind"],
        "multirange"
    );
    let seq = describe("sequence", "counter", None);
    let q = &seq["sequence"];
    assert!(
        q["start"] == "9007199254740993"
            && q["owner_table"]["name"] == "items"
            && q["owner_column"] == "id"
    );
    let mut args = json!({"schema":"catalog","page_size":1,"kind":"routine"});
    let mut seen = HashSet::new();
    for _ in 0..3 {
        let page = run("list_objects", args.clone());
        let obj = &page["objects"][0];
        assert_eq!(obj["name"], "a_probe");
        let sig = obj["identity_arguments"].as_str().unwrap();
        assert!(seen.insert(sig.to_owned()));
        describe("routine", "a_probe", Some(sig));
        args["cursor"] = page["next_cursor"].clone();
    }
    let token = args["cursor"].clone();
    for (tool, a) in [
        (
            "list_objects",
            json!({"schema":"catalog","kind":"type","cursor":token}),
        ),
        ("list_tables", json!({"cursor":token})),
    ] {
        assert_eq!(pool.execute(p, s, tool, &a).unwrap_err(), "STALE_CURSOR");
    }
    let page = run("list_tables", json!({"page_size":1}));
    assert_eq!(
        pool.execute(p, s, "list_objects", &json!({"cursor":page["next_cursor"]}))
            .unwrap_err(),
        "STALE_CURSOR"
    );
    pool.0.invalidate(p["id"].as_str().unwrap());
    assert_eq!(
        pool.execute(p, s, "list_objects", &args).unwrap_err(),
        "STALE_CURSOR"
    );
    let page = run("list_objects", json!({"schema":"catalog","kind":"type"}));
    let types = names(&page, "objects");
    assert!(types.contains(&"_mood") && types.contains(&"items"));
    assert_eq!(
        describe("routine", "similarity", Some("text, text"))["extension"],
        "pg_trgm"
    );
    let table = |name: &str| run("describe_table", json!({"schema":"catalog","table":name}));
    let t = table("items");
    let cols = &t["columns"];
    assert!(
        cols[0]["default"].is_string()
            && cols[2]["generated"].is_string()
            && cols[0]["nullable"] == true
            && cols[1]["nullable"] == false
    );
    assert!(t["row_security"] == true && !t["constraints"].as_array().unwrap().is_empty());
    for key in ["triggers", "policies", "indexes"] {
        assert_eq!(t[key].as_array().unwrap().len(), 1);
    }
    assert!(
        table("indirect")["view_definition"]
            .as_str()
            .unwrap()
            .contains("hidden.target")
    );
    table("no_execute");
    for (sql, code) in [
        ("SELECT catalog.a_probe()", "PERMISSION_DENIED"),
        (
            "SELECT * FROM (SELECT catalog.a_probe()) x",
            "PERMISSION_DENIED",
        ),
        ("SELECT pg_catalog.fixture_call()", "QUERY_FAILED"),
        ("SELECT fixture_call()", "QUERY_FAILED"),
        ("CALL catalog.procedure_probe()", "READ_ONLY_VIOLATION"),
    ] {
        assert_eq!(
            pool.execute(p, s, "query", &json!({"sql":sql}))
                .unwrap_err(),
            code
        );
    }
    for sql in [
        "SELECT catalog.similarity('a','b')",
        "SELECT * FROM catalog.pg_stat_statements(true)",
        "SELECT abs(1),pg_catalog.abs(1)",
        "SELECT catalog.a_probe(1)",
        "SELECT enum_range(NULL::catalog.mood)",
        "SELECT pg_catalog.enum_range(NULL::catalog.mood)",
        "SELECT lower('A'),count(*) OVER(),int4('1') FROM catalog.items TABLESAMPLE SYSTEM(10)",
        "SELECT * FROM catalog.pg_stat_statements LIMIT 1",
        "SELECT * FROM catalog.indirect",
    ] {
        run("query", json!({"sql":sql}));
    }
    admin(
        m,
        "REVOKE USAGE ON TYPE catalog.mood FROM PUBLIC,reader; REVOKE SELECT ON SEQUENCE catalog.counter FROM reader; REVOKE USAGE ON SCHEMA catalog FROM reader;",
    );
    describe("type", "mood", None);
    describe("sequence", "counter", None);
    describe("routine", "a_probe", Some(""));
    let page = run("list_objects", json!({"schema":"catalog","page_size":1}));
    assert!(page["next_cursor"].is_string());
    admin(
        m,
        "GRANT USAGE ON SCHEMA catalog TO reader; GRANT USAGE ON TYPE catalog.mood TO reader; GRANT SELECT ON SEQUENCE catalog.counter TO reader;",
    );
    let labels = (0..4097)
        .map(|i| format!("'v{i}'"))
        .collect::<Vec<_>>()
        .join(",");
    admin(
        m,
        &format!(
            "CREATE TYPE catalog.many_labels AS ENUM ({labels}); CREATE FUNCTION catalog.large_body() RETURNS text LANGUAGE sql AS 'SELECT ''{}''::text';",
            "x".repeat(20000)
        ),
    );
    assert_eq!(
        describe("type", "many_labels", None)["type"]["enum_labels"]
            .as_array()
            .unwrap()
            .len(),
        4097
    );
    let mut small = p.clone();
    small["limits"]["max_result_bytes"] = 4096.into();
    assert_eq!(pool.execute(&small,s,"describe_object",&json!({"kind":"routine","schema":"catalog","name":"large_body","identity_arguments":""})).unwrap_err(),"RESOURCE_LIMIT");
    assert_eq!(admin(m, "SELECT is_called FROM catalog.counter;"), "f");
}

pub fn database(pool: &support::Database, m: &Value, p: &Value, s: &Value) {
    admin(m, include_str!("../support/sql/postgres_database.sql"));
    let mut p = p.clone();
    p["limits"]["max_result_bytes"] = (1 << 20).into();
    let describe = || {
        let db = pool
            .execute(&p, s, "describe_database", &json!({}))
            .unwrap();
        validate("describe_database", &db);
        db
    };
    let first = describe();
    let schemas = &first["schemas"];
    let mut prev = "";
    let mut count = 0;
    for schema in schemas.as_array().unwrap() {
        let n = schema["name"].as_str().unwrap();
        assert!(n > prev && !n.starts_with("pg_") && n != "information_schema");
        prev = n;
        count += 1;
        for k in ["tables", "enums", "sequences", "indexes", "functions"] {
            count += schema[k].as_array().unwrap().len();
        }
    }
    for n in ["picker_vacant", "picker_empty", "picker"] {
        assert!(schemas.as_array().unwrap().iter().any(|s| s["name"] == n));
    }
    let picker = schemas
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "picker")
        .unwrap();
    assert_eq!(
        names(picker, "indexes"),
        ["column_idx", "partitioned_idx", "unreadable_pkey"]
    );
    assert_eq!(names(picker, "enums"), ["priority", "status"]);
    assert_eq!(names(picker, "sequences"), ["items_id_seq", "shared"]);
    let funcs = names(picker, "functions");
    assert!(funcs.windows(2).all(|p| p[0] < p[1]));
    assert!(
        ["lookup", "window_probe", "hstore"]
            .iter()
            .all(|f| funcs.contains(f))
            && !funcs.contains(&"procedure_probe")
            && !funcs.contains(&"aggregate_probe")
    );
    assert_eq!(
        names(picker, "tables"),
        [
            "a_view",
            "column_only",
            "foreign_table",
            "materialized",
            "partitioned",
            "unreadable"
        ]
    );
    assert_eq!(
        pool.execute(&p, s, "list_tables", &json!({"schema":"picker"}))
            .unwrap()["tables"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
    admin(
        m,
        &format!(
            "DO $$ BEGIN FOR i IN 1..{} LOOP EXECUTE format('CREATE SCHEMA describe_bound%s',i); EXECUTE format('GRANT USAGE ON SCHEMA describe_bound%s TO reader',i); END LOOP; END $$;",
            4096 - count
        ),
    );
    describe();
    admin(
        m,
        "CREATE FUNCTION picker.lookup(bigint) RETURNS bigint LANGUAGE sql AS 'SELECT $1';",
    );
    describe();
    for (create, drop) in [
        (
            "CREATE INDEX extra ON picker.unreadable(id)",
            "DROP INDEX picker.extra",
        ),
        (
            "CREATE FUNCTION describe_bound1.extra() RETURNS integer LANGUAGE sql AS 'SELECT 1'",
            "DROP FUNCTION describe_bound1.extra()",
        ),
        (
            "CREATE SEQUENCE describe_bound1.extra",
            "DROP SEQUENCE describe_bound1.extra",
        ),
        (
            "CREATE TYPE describe_bound1.extra AS ENUM ('x')",
            "DROP TYPE describe_bound1.extra",
        ),
    ] {
        admin(m, &format!("{create};"));
        describe();
        admin(m, &format!("{drop};"));
    }
    let mut small = p.clone();
    small["limits"]["max_result_bytes"] = 1024.into();
    for (tool, args) in [
        ("describe_database", json!({})),
        ("list_tables", json!({"page_size":10000})),
    ] {
        assert_eq!(
            pool.execute(&small, s, tool, &args).unwrap_err(),
            "RESOURCE_LIMIT"
        );
    }
    admin(
        m,
        "DO $$ DECLARE n text; BEGIN FOR n IN SELECT nspname FROM pg_namespace WHERE nspname LIKE 'describe_bound%' LOOP EXECUTE format('DROP SCHEMA %I CASCADE',n); END LOOP; END $$; CREATE TABLE picker.original(id int); GRANT SELECT ON picker.original TO reader; ALTER TABLE picker.original RENAME TO renamed; CREATE SCHEMA picker_future; GRANT USAGE ON SCHEMA picker_future TO reader; CREATE TABLE picker_future.items(id int); GRANT SELECT ON picker_future.items TO reader;",
    );
    for (schema, name) in [("picker", "renamed"), ("picker_future", "items")] {
        pool.execute(
            &p,
            s,
            "query",
            &json!({"sql":format!("SELECT id FROM {schema}.{name}")}),
        )
        .unwrap();
        pool.execute(
            &p,
            s,
            "describe_table",
            &json!({"schema":schema,"table":name}),
        )
        .unwrap();
        let page = pool
            .execute(&p, s, "list_tables", &json!({"schema":schema}))
            .unwrap();
        assert!(
            page["tables"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["name"] == name)
        );
    }
}
