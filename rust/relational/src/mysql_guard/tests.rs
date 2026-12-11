use super::{Error, Kind, check, grant_tokens};
#[test]
fn read_statement_and_grant_lexer_corpus() {
    for sql in [
        "SELECT 1",
        "select * from app.items where name = 'into' and note = \"for update\"",
        "SELECT `into`, `for` FROM app.`lock` WHERE `lock` IN (1)",
        "SELECT 1;",
        "SELECT 1; -- trailing comment",
        "SELECT 1 /* block */ -- line\r\n",
        "SELECT 1--1",
        "SELECT 'it''s', \"a\\\"b\", 'c\\'d', _utf8mb4'x', X'4D', 0x4D, b'1'",
        "(SELECT 1) UNION (SELECT 2) ORDER BY 1",
        "WITH RECURSIVE c(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM c WHERE n<3) SELECT * FROM c",
        "WITH a AS (SELECT 1), b AS (SELECT 2) (SELECT * FROM a)",
        "WITH RECURSIVE c AS (SELECT 1 AS n) CYCLE n RESTRICT SELECT * FROM c",
        "VALUES ROW(1, 2)",
        "TABLE app.items",
        "SHOW TABLES FROM app",
        "SHOW CREATE TABLE app.items",
        "EXPLAIN SELECT 1",
        "EXPLAIN ANALYZE FORMAT=TREE SELECT * FROM app.items",
        "EXPLAIN FORMAT=JSON WITH a AS (SELECT 1) SELECT * FROM a",
        "DESCRIBE app.items",
        "DESC `app`.`items` name",
        "ANALYZE FORMAT=JSON SELECT 1",
        "SELECT * FROM app.items FOR SYSTEM_TIME ALL",
        "SELECT JSON_EXTRACT(doc, '$.a') -> '$.b', doc->>'$.c' FROM app.docs",
        "SELECT @@session.time_zone, @x = 1",
        "SELECT * FROM app.items WHERE id = ?",
        "SELECT GET_LOCK('n', 0), REPLACE('a', 'a', 'b'), INSERT('abc', 1, 1, 'x')",
    ] {
        assert!(check(sql.as_bytes()).is_ok(), "{sql}");
    }
    for sql in [
        format!("{}SELECT 1{}", "(".repeat(65), ")".repeat(65)),
        format!("SELECT {}1", "1,".repeat(8192)),
        format!("{}SELECT 1", " ".repeat((64 << 10) + 1)),
    ] {
        assert!(check(sql.as_bytes()).is_ok());
    }
    let rejected: &[(&[u8], Error)] = &[
        (b"SELECT 1; SELECT 2", Error::ReadOnly),
        (b"SELECT 1;;", Error::ReadOnly),
        (b"DELETE FROM app.items", Error::ReadOnly),
        (
            b"WITH a AS (SELECT 1) DELETE FROM app.items",
            Error::ReadOnly,
        ),
        (
            b"WITH a AS (SELECT 1) UPDATE app.items SET n = 1",
            Error::ReadOnly,
        ),
        (
            b"SELECT * INTO OUTFILE '/tmp/x' FROM app.items",
            Error::ReadOnly,
        ),
        (b"SELECT 1 INTO @x", Error::ReadOnly),
        (b"SELECT t.into FROM app.t", Error::ReadOnly),
        (b"SELECT * FROM app.items FOR UPDATE", Error::ReadOnly),
        (
            b"SELECT * FROM app.items FOR /* c */ SHARE",
            Error::ReadOnly,
        ),
        (
            b"SELECT * FROM app.items LOCK IN SHARE MODE",
            Error::ReadOnly,
        ),
        (b"SELECT @x := 1", Error::ReadOnly),
        (b"SET SESSION sql_mode = 'ANSI_QUOTES'", Error::ReadOnly),
        (b"USE app", Error::ReadOnly),
        (b"CALL app.p()", Error::ReadOnly),
        (b"DO SLEEP(1)", Error::ReadOnly),
        (b"HANDLER app.items OPEN", Error::ReadOnly),
        (b"LOCK TABLES app.items READ", Error::ReadOnly),
        (b"ANALYZE TABLE app.items", Error::ReadOnly),
        (b"EXPLAIN FOR CONNECTION 1", Error::ReadOnly),
        (b"EXPLAIN UPDATE app.items SET n = 1", Error::ReadOnly),
        (b"EXPLAIN ANALYZE DELETE FROM app.items", Error::ReadOnly),
        (b"DESCRIBE app.items name extra", Error::ReadOnly),
        (b"SELECT 1 /*!50000 , (SELECT 2) */", Error::Unsupported),
        (
            b"SELECT 1 /*M!100500 INTO OUTFILE '/tmp/x' */",
            Error::Unsupported,
        ),
        (
            b"SELECT /*+ SET_VAR(sql_mode='ANSI_QUOTES') */ 1",
            Error::Unsupported,
        ),
        (
            b"WITH a AS (SELECT 1) # c\r SELECT\nDELETE FROM app.items",
            Error::Invalid,
        ),
        (b"SELECT 1 --\x01x", Error::Invalid),
        (b"SELECT 'unterminated", Error::Invalid),
        (b"SELECT `unterminated", Error::Invalid),
        (b"SELECT 1 /* unterminated", Error::Invalid),
        (b"SELECT \\N", Error::Invalid),
        (b"SELECT (1", Error::Invalid),
        (b"SELECT 1)", Error::Invalid),
        (b";", Error::Invalid),
        (b"SELECT '\xff'", Error::Invalid),
        (b"SELECT 1\x00", Error::Invalid),
    ];
    for (sql, expected) in rejected {
        assert_eq!(
            check(sql).err().map(|e| e as isize),
            Some(*expected as isize),
            "{sql:?}"
        );
    }
    let q = "SELECT `名` ; /* done */";
    assert_eq!(check(q.as_bytes()).ok(), Some("SELECT `名` ".len()));
    let line = "a ".repeat(40) + "`表``名` 'value'";
    let ts = grant_tokens(line.as_bytes()).ok().unwrap();
    assert_eq!(ts.len(), 42);
    assert!(
        ts[40].kind == Kind::Identifier && ts[40].pos == 80 && ts[40].raw == "`表``名`".as_bytes()
    );
    assert!(
        ts[41].kind == Kind::String && ts[41].pos == line.len() - 7 && ts[41].raw == b"'value'"
    );
    for q in ["?".repeat(8193), " ".repeat((64 << 10) + 1)] {
        assert!(matches!(grant_tokens(q.as_bytes()), Err(Error::Resource)));
    }
    for q in [
        "SELECT 1",
        "WITH a AS (SELECT 1) SELECT * FROM a",
        "SELECT '\\'' -- x\n",
        "/*!SELECT*/",
        "DESCRIBE `a``b`.c",
    ] {
        if let Ok(n) = check(q.as_bytes()) {
            assert!(q.is_char_boundary(n));
        }
    }
}
