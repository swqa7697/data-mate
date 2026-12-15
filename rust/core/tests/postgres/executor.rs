use super::{
    relational::{admin, in_pg_session},
    support,
};
use serde_json::{Value, json};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
    time::{Duration, Instant},
};
struct Meter;
static LIVE: AtomicUsize = AtomicUsize::new(0);
#[global_allocator]
static METER: Meter = Meter;
unsafe impl GlobalAlloc for Meter {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            LIVE.fetch_add(l.size(), Relaxed);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size(), Relaxed);
        unsafe { System.dealloc(p, l) };
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        let p = unsafe { System.realloc(p, l, n) };
        if !p.is_null() {
            LIVE.fetch_add(n, Relaxed);
            LIVE.fetch_sub(l.size(), Relaxed);
        }
        p
    }
}

pub fn exercise(pool: &support::Database, m: &Value, p: &Value, s: &Value) {
    let mut p = p.clone();
    p.as_object_mut().unwrap().remove("limits");
    let query = |p: &Value, sql: &str| pool.execute(p, s, "query", &json!({"sql":sql}));
    for (tail, rows, trunc) in [
        ("", 2, true),
        (" LIMIT 1", 1, false),
        (" LIMIT 0", 0, false),
        (" LIMIT 2", 2, false),
        (" LIMIT 3 OFFSET 1", 2, true),
    ] {
        let r = pool
            .execute(
                &p,
                s,
                "query",
                &json!({"sql":format!("SELECT id FROM app.items ORDER BY id{tail}"),"row_limit":2}),
            )
            .unwrap();
        assert_eq!(r["row_count"], rows);
        assert_eq!(r["truncated"], trunc);
    }
    for args in [
        json!({"sql":"SELECT 1","row_limit":50001}),
        json!({"sql":"SELECT $1::int4"}),
        json!({"sql":"SELECT 1","parameters":[1]}),
        json!({"sql":"SELECT $1::date","parameters":["synthetic-private-invalid-date"]}),
        json!({"sql":"SELECT 1/0"}),
        json!({"sql":"SELECT 'synthetic-private-invalid-date'::date"}),
    ] {
        let e = pool
            .0
            .execute_controlled(
                &Default::default(),
                &p,
                s,
                &[],
                "fixture-revision",
                "query",
                &args,
            )
            .unwrap_err();
        assert!(!e.failure.message.contains("synthetic-private"));
    }
    admin(
        m,
        "CREATE TABLE app.changing(id int); INSERT INTO app.changing VALUES(1); GRANT SELECT ON app.changing TO reader;",
    );
    query(&p, "SELECT * FROM app.changing").unwrap();
    admin(m, "REVOKE SELECT ON app.changing FROM reader;");
    assert_eq!(
        query(&p, "SELECT * FROM app.changing").unwrap_err(),
        "PERMISSION_DENIED"
    );
    admin(
        m,
        "GRANT SELECT ON app.changing TO reader; ALTER TABLE app.changing ADD COLUMN state app.custom DEFAULT 'one'; CREATE TABLE app.large(id int,value text); INSERT INTO app.large SELECT i,repeat('x',10000) FROM generate_series(1,200) i; GRANT SELECT ON app.large TO reader;",
    );
    assert_eq!(
        query(&p, "SELECT * FROM app.changing").unwrap()["columns"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let mut small = p.clone();
    small["limits"] = json!({"max_result_bytes":1024});
    let short = query(&small, "SELECT value FROM app.large").unwrap();
    assert_eq!(short["row_count"], 0);
    assert_eq!(short["truncated"], true);
    assert_eq!(
        query(&small, "SELECT * FROM app.native_codec_values").unwrap_err(),
        "RESOURCE_LIMIT"
    );
    admin(
        m,
        r#"CREATE TABLE app.escaped(id int,value text,raw bytea); INSERT INTO app.escaped VALUES(1,repeat('"',60),decode(repeat('ff',30),'hex')),(2,repeat('<',60),decode(repeat('ff',30),'hex')); GRANT SELECT ON app.escaped TO reader;"#,
    );
    let escaped = query(&small, "SELECT * FROM app.escaped ORDER BY id").unwrap();
    assert_eq!(escaped["truncated"], true);
    assert_eq!(escaped["row_count"], 1);
    for sql in [
        "SELECT repeat('x',2097153)",
        "SELECT repeat('x',1100000),repeat('x',1100000)",
        "SELECT (repeat('[',65)||'0'||repeat(']',65))::json",
    ] {
        let r = query(&p, sql).unwrap();
        assert_eq!(r["truncated"], false);
        assert_eq!(r["row_count"], 1);
    }
    small["limits"]["max_result_bytes"] = (1 << 20).into();
    let mut baseline = 0;
    let mut rss_base = 0;
    let mut held = None;
    for i in 0..24 {
        let bytes = pool
            .0
            .execute_json(
                &small,
                s,
                &[],
                "fixture-revision",
                "query",
                &json!({"sql":"SELECT value FROM app.large"}),
            )
            .unwrap();
        let r: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(r["truncated"] == true && r["row_count"].as_u64().unwrap() >= 40);
        let envelope = json!({"content":[{"type":"text","text":std::str::from_utf8(&bytes).unwrap()}],"structuredContent":r});
        assert!(serde_json::to_vec(&envelope).unwrap().len() <= 1 << 20);
        drop(envelope);
        drop(r);
        if i == 0 {
            held = Some(bytes);
        }
        let mem = LIVE.load(Relaxed);
        let rss = std::process::Command::new("ps")
            .args(["-o", "rss=", "-p", &std::process::id().to_string()])
            .output()
            .unwrap();
        assert!(rss.status.success());
        let rss = std::str::from_utf8(&rss.stdout)
            .unwrap()
            .trim()
            .parse::<usize>()
            .unwrap()
            * 1024;
        if i < 6 {
            rss_base = rss_base.max(rss);
            baseline = mem;
        } else {
            assert!(mem <= baseline + (10 << 20), "heap did not plateau");
            assert!(
                rss <= rss_base + (48 << 20),
                "resident memory did not plateau"
            );
        }
    }
    std::hint::black_box(held);
    assert_eq!(
        admin(
            m,
            "SELECT count(*) FROM pg_catalog.pg_stat_activity WHERE usename='reader' AND state LIKE 'idle in transaction%';"
        ),
        "0"
    );
    admin(
        m,
        "CREATE TABLE app.slow(id int); INSERT INTO app.slow VALUES(1); ALTER TABLE app.slow ENABLE ROW LEVEL SECURITY; CREATE FUNCTION app.slow_policy() RETURNS boolean LANGUAGE plpgsql AS $$BEGIN PERFORM pg_catalog.pg_sleep(30); RETURN true; END$$; CREATE POLICY slow ON app.slow USING(app.slow_policy()); GRANT SELECT ON app.slow TO reader;",
    );
    for mode in ["cancel", "invalidate", "timeout"] {
        let mut limited = p.clone();
        if mode == "timeout" {
            limited["limits"] = json!({"query_timeout_ms":1000});
        }
        let op = data_mate_core::pool::Operation::default();
        std::thread::scope(|scope| {
            let task = scope.spawn(|| {
                pool.0.execute_controlled(
                    &op,
                    &limited,
                    s,
                    &[],
                    "fixture-revision",
                    "query",
                    &json!({"sql":"SELECT * FROM app.slow"}),
                )
            });
            let end = Instant::now() + Duration::from_secs(5);
            let pid = loop {
                let v=admin(m,"SELECT COALESCE((SELECT pid FROM pg_catalog.pg_stat_activity WHERE usename='reader' AND wait_event='PgSleep' LIMIT 1),0);").parse::<u32>().unwrap();
                if v > 0 {
                    break v;
                }
                assert!(Instant::now() < end);
            };
            match mode {
                "cancel" => op.cancel(),
                "invalidate" => pool.0.invalidate(p["id"].as_str().unwrap()),
                _ => {}
            }
            assert_eq!(
                task.join().unwrap().unwrap_err().failure.code,
                if mode == "timeout" {
                    "QUERY_TIMEOUT"
                } else {
                    "CANCELLED"
                }
            );
            let sql = format!(
                "SELECT EXISTS(SELECT FROM pg_catalog.pg_stat_activity WHERE pid={pid} AND (state='active' OR state LIKE 'idle in transaction%'));"
            );
            while admin(m, &sql) == "t" {
                assert!(Instant::now() < end);
            }
        });
        query(&p, "SELECT 1").unwrap();
    }
    admin(
        m,
        "CREATE OR REPLACE FUNCTION app.slow_policy() RETURNS boolean LANGUAGE plpgsql AS $$BEGIN PERFORM pg_catalog.pg_sleep(40);RETURN true;END$$;",
    );
    let q = query(&p, "SELECT * FROM app.slow").unwrap();
    assert_eq!(q["row_count"], 1);
    assert_eq!(q["truncated"], false);
    admin(
        m,
        "ALTER ROLE reader SET statement_timeout='200ms'; ALTER ROLE reader SET lock_timeout='100ms';",
    );
    pool.0.invalidate(p["id"].as_str().unwrap());
    assert_eq!(
        query(
            &p,
            "SELECT current_setting('statement_timeout'),current_setting('lock_timeout')"
        )
        .unwrap()["rows"],
        json!([["200ms", "100ms"]])
    );
    in_pg_session(
        m,
        "BEGIN; LOCK TABLE app.changing IN ACCESS EXCLUSIVE MODE;",
        || {
            assert_eq!(
                query(&p, "SELECT * FROM app.changing").unwrap_err(),
                "QUERY_TIMEOUT"
            )
        },
    );
    admin(
        m,
        "ALTER ROLE reader RESET statement_timeout; ALTER ROLE reader RESET lock_timeout;",
    );
    pool.0.invalidate(p["id"].as_str().unwrap());
}

pub fn pool_lifecycle(pool: &support::Database, m: &Value, p: &Value, s: &Value) {
    let mut profile = p.clone();
    profile["limits"]["query_timeout_ms"] = 10000.into();
    let id = p["id"].as_str().unwrap();
    let audits = || {
        admin(m,"SELECT COALESCE(sum(calls),0)::bigint FROM catalog.pg_stat_statements WHERE userid=(SELECT oid FROM pg_catalog.pg_roles WHERE rolname='reader') AND query LIKE 'WITH roles AS MATERIALIZED%';").parse::<u64>().unwrap()
    };
    let before = audits();
    pool.0.invalidate(id);
    let run = |sql: &str| pool.execute(&profile, s, "query", &json!({"sql":sql}));
    let pids = std::thread::scope(|scope| {
        let mut threads = vec![];
        in_pg_session(
            m,
            "DO $$ BEGIN PERFORM pg_advisory_lock(194723); END $$;",
            || {
                for _ in 0..8 {
                    threads.push(scope.spawn(||run("SELECT pg_catalog.pg_backend_pid(), pg_catalog.pg_advisory_xact_lock_shared(194723)")));
                }
                let end = Instant::now() + Duration::from_secs(8);
                while admin(
                    m,
                    "SELECT count(*) FROM pg_stat_activity WHERE usename='reader' AND wait_event='advisory';",
                ) != "8"
                {
                    assert!(Instant::now() < end);
                }
            },
        );
        threads
            .into_iter()
            .map(|t| t.join().unwrap().unwrap()["rows"][0][0].as_u64().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(audits(), before + 1);
    admin(
        m,
        "GRANT UPDATE ON app.items TO reader; CREATE FUNCTION app.write_items() RETURNS int LANGUAGE plpgsql AS $$BEGIN UPDATE app.items SET name='changed'; RETURN 1; END$$;",
    );
    run("SELECT 1").unwrap();
    assert_eq!(
        run("SELECT app.write_items()").unwrap_err(),
        "READ_ONLY_VIOLATION"
    );
    assert_eq!(
        pool.execute(&profile, s, "test", &json!({})).unwrap_err(),
        "READ_ONLY_VIOLATION"
    );
    assert_eq!(audits(), before + 2);
    let terminate = |pid: u64| {
        admin(
            m,
            &format!(
                "SELECT pg_terminate_backend(pid,2000) FROM pg_stat_activity WHERE pid={pid} AND usename='reader';"
            ),
        );
    };
    terminate(pids[0]);
    run("SELECT 1").unwrap();
    assert_eq!(audits(), before + 2);
    for n in pids {
        terminate(n);
    }
    assert_eq!(run("SELECT 1").unwrap_err(), "READ_ONLY_VIOLATION");
    assert_eq!(audits(), before + 3);
    admin(
        m,
        "REVOKE UPDATE ON app.items FROM reader; DROP FUNCTION app.write_items();",
    );
    run("SELECT 1").unwrap();
    assert_eq!(audits(), before + 4);
    pool.0.invalidate(id);
    in_pg_session(
        m,
        "BEGIN; LOCK pg_catalog.pg_largeobject_metadata IN ACCESS EXCLUSIVE MODE;",
        || {
            std::thread::scope(|scope| {
                let tasks = (0..2)
                    .map(|_| scope.spawn(|| run("SELECT 1")))
                    .collect::<Vec<_>>();
                let end = Instant::now() + Duration::from_secs(6);
                while admin(
                    m,
                    "SELECT EXISTS(SELECT FROM pg_stat_activity WHERE usename='reader' AND wait_event_type='Lock' AND query LIKE 'WITH roles AS MATERIALIZED%') AND (SELECT count(*) FROM pg_stat_activity WHERE usename='reader')>=2;",
                ) != "t"
                {
                    assert!(Instant::now() < end);
                }
                pool.0.invalidate(id);
                for t in tasks {
                    assert_eq!(t.join().unwrap().unwrap_err(), "CANCELLED");
                }
            });
        },
    );
    run("SELECT 1").unwrap();
}

pub fn measurements(m: &Value, p: &Value, s: &Value) {
    if std::env::var_os("DATA_MATE_MEASURE").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return;
    }
    admin(
        m,
        "CREATE SCHEMA measurement; GRANT USAGE ON SCHEMA measurement TO reader; DO $$ BEGIN FOR i IN 0..29 LOOP EXECUTE format('CREATE TABLE measurement.t%s(id int)',i); END LOOP; END $$; GRANT SELECT ON ALL TABLES IN SCHEMA measurement TO reader;",
    );
    let started = Instant::now();
    for trial in 0..5 {
        let pool = support::Database::new();
        let start = Instant::now();
        pool.execute(p, s, "test", &json!({})).unwrap();
        println!(
            "MEASURE operation=validation trial={trial} iteration=0 ns={}",
            start.elapsed().as_nanos()
        );
        for (label, tool, args) in [
            (
                "query",
                "query",
                json!({"sql":"SELECT count(*) FROM app.items"}),
            ),
            (
                "list",
                "list_tables",
                json!({"schema":"measurement","page_size":100}),
            ),
        ] {
            for i in 0..7 {
                let start = Instant::now();
                pool.execute(p, s, tool, &args).unwrap();
                let elapsed = start.elapsed().as_nanos();
                if label == "query" && i == 0 {
                    println!("MEASURE operation=cold-query trial={trial} iteration=0 ns={elapsed}");
                }
                if i >= 2 {
                    println!(
                        "MEASURE operation={label} trial={trial} iteration={} ns={elapsed}",
                        i - 2
                    );
                }
            }
        }
        if trial >= 2 && started.elapsed() > Duration::from_secs(240) {
            break;
        }
    }
}
