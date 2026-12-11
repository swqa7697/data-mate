//! Send MCP requests through the production service backend and its encrypted profile store.
#[path = "../../../test-support/keystore.rs"]
mod keystore;
use super::{relational::validate, support};
use data_mate_core::{mcp, service};
use data_mate_storage::Root;
use data_mate_vault::repository::Repository;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    os::{fd::AsFd, unix::net::UnixStream},
    time::Duration,
};

pub fn exercise(pool: &support::Database, profile: &Value, secrets: &Value) {
    let tmp = tempfile::tempdir().unwrap();
    let root = Root::resolve(false, Some(tmp.path()), tmp.path()).unwrap();
    let store = root.initialize(None).unwrap();
    let vault = Repository::initialize(&store, None).unwrap();
    let rev = store
        .read_lease(None)
        .unwrap()
        .with_reader(|r| r.snapshot())
        .unwrap()
        .revision;
    vault
        .unlock(&store, true, Some(&rev), &keystore::Keys::default(), None)
        .unwrap();
    let mut p = profile.clone();
    let id = data_mate_storage::new_id();
    p["id"] = id.clone().into();
    p["transport"] = json!({"tls":{"mode":"disabled"}});
    p.as_object_mut().unwrap().remove("limits");
    let mutation = serde_json::from_value(
        json!({"expected":rev,"profiles":{"version":1,"connections":[p]},"patches":{&id:secrets}}),
    )
    .unwrap();
    vault
        .apply(&store.write_lease(None).unwrap(), mutation, |_| true)
        .unwrap();
    let backend = service::Database::new(&store, &vault, &pool.0);
    let (server, cli) = UnixStream::pair().unwrap();
    cli.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    let (signal, _keep) = std::io::pipe().unwrap();
    std::thread::scope(|scope| {
        let mut cli = cli;
        let worker = scope.spawn(|| mcp::serve(server, &backend, "fixture", signal.as_fd()));
        let mut reader = BufReader::new(cli.try_clone().unwrap());
        let request = |cli: &mut UnixStream, reader: &mut BufReader<UnixStream>, q: Value| {
            writeln!(cli, "{q}").unwrap();
            let mut raw = String::new();
            assert!(reader.read_line(&mut raw).unwrap() > 0, "MCP peer closed");
            let v: Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(v["id"], q["id"], "{v}");
            assert!(v.get("error").is_none(), "{v}");
            v["result"].clone()
        };
        request(
            &mut cli,
            &mut reader,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","clientInfo":{"name":"fixture","version":"1"},"capabilities":{}}}),
        );
        writeln!(
            cli,
            "{}",
            json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )
        .unwrap();
        let mut seq = 1;
        let mut call = |tool: &str, mut args: Value, code: &str| {
            seq += 1;
            if tool != "list_connections" {
                args["connection"] = "fixture".into();
            }
            let r = request(
                &mut cli,
                &mut reader,
                json!({"jsonrpc":"2.0","id":seq,"method":"tools/call","params":{"name":tool,"arguments":args}}),
            );
            let body = &r["structuredContent"];
            if code.is_empty() {
                assert!(r["isError"] != true, "{tool}: {body}");
                if tool != "list_connections" {
                    validate(tool, body);
                }
            } else {
                assert_eq!(r["isError"], true);
                assert_eq!(body["error"]["code"], code);
            }
            body.clone()
        };
        call("list_connections", json!({}), "");
        let page = call("list_tables", json!({"page_size":1}), "");
        let token = page["next_cursor"].as_str().unwrap();
        call("list_tables", json!({"cursor":token}), "");
        let table = call(
            "describe_table",
            json!({"schema":"app","table":"items"}),
            "",
        );
        assert_eq!(table["relationships"].as_array().unwrap().len(), 1);
        if p["driver"] == "postgres" {
            call(
                "describe_table",
                json!({"schema":"hidden","table":"target"}),
                "",
            );
            call("list_objects", json!({"schema":"app","kind":"type"}), "");
            call(
                "describe_object",
                json!({"schema":"app","kind":"type","name":"custom"}),
                "",
            );
            call(
                "describe_object",
                json!({"schema":"app","kind":"routine","name":"policy_probe","identity_arguments":""}),
                "",
            );
            for (sql, code) in [
                ("select count(*) from app.items", ""),
                ("select app.policy_probe()", "READ_ONLY_VIOLATION"),
                ("SELECT 1/0", "INVALID_ARGUMENT"),
                ("SELECT * FROM items", "QUERY_UNSUPPORTED"),
                ("SELECT (", "INVALID_ARGUMENT"),
            ] {
                call("query", json!({"sql":sql}), code);
            }
            call(
                "query",
                json!({"sql":"select $1::int8,$2::jsonb","parameters":["9007199254740993",{"ok":true}]}),
                "",
            );
            call(
                "query",
                json!({"sql":format!("SELECT 1 /*{}*/","x".repeat(300<<10))}),
                "",
            );
            call(
                "query",
                json!({"sql":"SELECT $1::text","parameters":["x".repeat(300<<10)]}),
                "",
            );
            let deep = format!("{}0{}", "[".repeat(65), "]".repeat(65));
            call(
                "query",
                json!({"sql":"SELECT $1::json","parameters":[serde_json::from_str::<Value>(&deep).unwrap()]}),
                "",
            );
            let markers = (1..=257).map(|i| format!("${i}::int4")).collect::<Vec<_>>();
            call(
                "query",
                json!({"sql":format!("SELECT cardinality(ARRAY[{}])",markers.join(",")),"parameters":(0..257).collect::<Vec<_>>()}),
                "",
            );
            call("query", json!({"sql":"SELECT repeat('x',2200000)"}), "");
            let limited = call(
                "query",
                json!({"sql":"SELECT * FROM pg_catalog.generate_series(1,50001)"}),
                "",
            );
            assert_eq!(limited["row_count"], 50000);
            assert_eq!(limited["truncated"], true);
        } else {
            call("list_objects", json!({"kind":"function"}), "");
            call(
                "describe_object",
                json!({"schema":"app","kind":"procedure","name":"report"}),
                "",
            );
            call(
                "describe_object",
                json!({"schema":"app","kind":"routine","name":"report","identity_arguments":""}),
                "INVALID_ARGUMENT",
            );
            call(
                "query",
                json!({"sql":"select name from app.items where id = ?","parameters":[1]}),
                "",
            );
            call(
                "query",
                json!({"sql":"select app.bump()"}),
                "READ_ONLY_VIOLATION",
            );
        }
        pool.0.invalidate(&id);
        call("list_tables", json!({"cursor":token}), "STALE_CURSOR");
        cli.shutdown(std::net::Shutdown::Both).unwrap();
        worker.join().unwrap().unwrap();
    });
}
