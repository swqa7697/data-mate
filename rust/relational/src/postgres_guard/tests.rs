use super::check;
#[test]
fn statement_and_qualification_corpus() {
    for q in [
        "SELECT app.custom(1)",
        "SELECT * FROM app.read_hidden()",
        "SELECT 1 WHERE EXISTS(SELECT app.custom(1))",
        "WITH x AS (SELECT app.custom(1)) SELECT * FROM x",
        "SELECT app.sum(id) OVER() FROM app.items",
        "SELECT pg_catalog.count(app.custom(id)) FROM app.items",
        "SELECT * FROM app.items TABLESAMPLE app.sampler(10)",
        "SELECT * FROM fixture.app.items",
        "SELECT * FROM information_schema.tables",
        "SELECT * FROM pg_catalog.pg_class",
        "SHOW search_path",
        "EXPLAIN SELECT 1",
        "EXPLAIN ANALYZE SELECT * FROM app.items",
        "SELECT 1",
        "VALUES (1),(2)",
        "TABLE app.items",
        "SELECT * FROM ONLY app.items",
        "SELECT count(*) FROM app.items",
        "SELECT enum_range(NULL::app.custom)",
        "SELECT pg_catalog.lower('A')",
        "SELECT ARRAY[1,NULL], E'escaped\\ntext', $$dollar; quoted$$",
        "SELECT count(*) OVER(),sum(id) FILTER(WHERE id>1) FROM app.items GROUP BY ROLLUP(id)",
        "SELECT * FROM app.items a JOIN app.items b USING(id)",
        "SELECT * FROM app.items NATURAL JOIN app.items b",
        "SELECT * FROM app.items a,LATERAL(SELECT a.id) b",
        "SELECT id FROM app.items a WHERE EXISTS(SELECT 1 FROM app.items b WHERE b.id=a.id)",
        "SELECT 1 UNION SELECT 2",
        "SELECT id::app.custom FROM app.items",
        "WITH x AS (SELECT * FROM app.items),y AS (SELECT * FROM x) SELECT * FROM y",
        "WITH RECURSIVE x(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM x WHERE n<3) SELECT * FROM x",
        "WITH RECURSIVE x AS (SELECT * FROM y), y AS (SELECT * FROM app.items) SELECT * FROM x",
        "WITH x AS (SELECT * FROM app.items) SELECT * FROM (WITH x AS (SELECT * FROM x) SELECT * FROM x) q",
        r#"SELECT * FROM "Dot.Schema"."a.b""#,
        "SELECT * FROM app.items TABLESAMPLE SYSTEM(10)",
        "SELECT * FROM hidden.items",
        "SELECT * FROM future.items",
        "SELECT * FROM app.items WHERE EXISTS(SELECT 1 FROM hidden.items)",
    ] {
        assert!(check(q).is_ok(), "{q}");
    }
    for q in [
        "EXPLAIN ANALYZE DELETE FROM app.items",
        "EXPLAIN SELECT * FROM items",
        "CALL app.proc()",
        "DO $$ BEGIN NULL; END $$",
        "DELETE FROM app.items",
        "SELECT 1; SELECT 2",
        "SELECT * INTO app.copy FROM app.items",
        "SELECT * FROM app.items FOR UPDATE",
        "WITH x AS (DELETE FROM app.items RETURNING *) SELECT * FROM x",
        "WITH x AS (UPDATE app.items SET id=1 RETURNING *) SELECT * FROM x",
        "WITH x AS (INSERT INTO app.items VALUES(1) RETURNING *) SELECT * FROM x",
        "SET transaction_read_only=off",
        "COMMIT",
        "COPY app.items TO STDOUT",
        "SELECT * FROM items",
        "WITH x AS (SELECT * FROM y),y AS (SELECT * FROM app.items) SELECT * FROM x",
        "SELECT * FROM (WITH x AS (SELECT 1) SELECT * FROM x) q,x",
        "SELECT * FROM (SELECT * FROM app.items FOR SHARE) q",
    ] {
        assert!(check(q).is_err(), "{q}");
    }
    for sql in [
        format!("{}SELECT 1{}", "(".repeat(65), ")".repeat(65)),
        format!("SELECT {}1", "1,".repeat(8192)),
        format!("SELECT 1 /*{}*/", "x".repeat(1 << 20)),
        format!("SELECT {}true", "NOT ".repeat(128)),
    ] {
        assert!(check(&sql).is_ok());
    }
    assert!(check(&" ".repeat(65537)).is_err());
    for seed in [
        "SELECT 1",
        "WITH RECURSIVE x AS (SELECT 1) SELECT * FROM x",
        "SELECT E'\\n'",
        "SELECT * FROM app.items",
    ] {
        let _ = check(seed);
    }
}

#[test]
fn parser_finishes_on_deep_and_quoted_shapes() {
    use std::{
        process::Command,
        time::{Duration, Instant},
    };
    if std::env::var_os("DM_PARSER_CHILD").is_some() {
        for sql in [
            format!("SELECT {}1", "- ".repeat(8000)),
            format!("SELECT {}true", "NOT ".repeat(8000)),
            format!("SELECT {}1", "1 + ".repeat(2000)),
            format!("SELECT {}1{}", "(".repeat(64), ")".repeat(64)),
            format!("SELECT $${}$$::text", "(".repeat(60000)),
            format!("/*{}{}SELECT 1", "/*".repeat(64), "*/".repeat(65)),
        ] {
            let _ = check(&sql);
        }
        return;
    }
    let mut child = Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("postgres_guard::tests::parser_finishes_on_deep_and_quoted_shapes")
        .env("DM_PARSER_CHILD", "1")
        .spawn()
        .unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        if Instant::now() >= end {
            let _ = child.kill();
            let _ = child.wait();
            panic!("parser exceeded 10 seconds");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
