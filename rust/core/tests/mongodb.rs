//! End-to-end validation against the MongoDB container created by the Make target.
#[path = "support/routes.rs"]
mod routes;
mod support;
use serde_json::json;
use std::collections::BTreeSet;
use std::{env, fs, path::PathBuf, process::Command};

fn docker(args: &[&str]) -> String {
    let output = Command::new("docker").args(args).output().unwrap();
    assert!(output.status.success(), "owned fixture unavailable");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[test]
#[ignore = "requires the owned MongoDB fixture and synthetic users"]
fn authorized_reads() {
    let manifest =
        PathBuf::from(env::var_os("DATA_MATE_MONGODB_FIXTURE").expect("missing owned fixture"));
    let f = support::fixture("DATA_MATE_MONGODB_FIXTURE", "dm-mongo-", "27017/tcp");
    let pool = support::Database::new();
    let owner = f["owner"].as_str().unwrap();
    let container = f["container"].as_str().unwrap();
    let root = manifest.parent().unwrap();
    let port = f["port"].as_u64().unwrap();
    assert!(
        owner.starts_with("dm-mongo-")
            && container == format!("{owner}-db")
            && f["driver"] == "mongodb"
            && f["root"].as_str() == root.to_str()
    );
    let corpus: serde_json::Value = serde_json::from_str(include_str!(
        "../../../internal/database/mongodb/testdata/codecs.json"
    ))
    .unwrap();
    let codecs: Vec<_> = corpus["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v.get("extjson").is_some() && v["seed"] != false)
        .map(|v| json!({"name":v["name"],"extjson":v["extjson"]}))
        .collect();
    let script = format!(
        r#"db.auth("root",require("fs").readFileSync("/fixture/admin-password","utf8").trim());
if (!db.getUser("reader")) {{
const codecCases = {};
{}
}}
print("data-mate-fixture-ready");
"#,
        serde_json::to_string(&codecs).unwrap(),
        include_str!("../../../internal/database/mongodb/testdata/seed.js")
    );
    support::seed(
        container,
        &[
            "sh",
            "-ec",
            r#"p=$(mktemp --suffix=.js); cat >"$p"; exec mongosh --quiet --norc mongodb://127.0.0.1:27017/admin "$p""#,
        ],
        script.as_bytes(),
    );
    let password = fs::read_to_string(root.join("reader-password")).unwrap();
    let secrets = json!({"password":password.trim()});
    let mut profile = json!({"id":"native-fixture","driver":"mongodb","alias":"fixture","connection":{"host":"127.0.0.1","port":port,"database":"admin","username":"reader"},"transport":{"tls":{"mode":"disabled"}},"limits":{"max_rows":50000,"max_result_bytes":1048576}});
    let results = pool
        .execute(
            &profile,
            &secrets,
            "find_documents",
            &json!({"database":"app","collection":"codecs","sort":{"_id":1}}),
        )
        .unwrap();
    let docs = results["documents"].as_array().unwrap();
    assert_eq!(docs.len(), codecs.len());
    for v in corpus["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v.get("extjson").is_some() && v["seed"] != false)
    {
        assert_eq!(
            docs.iter().find(|d| d["_id"] == v["name"]).unwrap()["v"],
            v["json"],
            "{}",
            v["name"]
        );
    }
    assert_eq!(pool.execute(&profile,&secrets,"find_documents",&json!({"database":"app","collection":"codecs","filter":{"v":{"$numberLong":"9007199254740993"}}})).unwrap()["document_count"],1);
    let args = json!({"database":"app","collection":"items","row_limit":1});
    let result = pool
        .execute(&profile, &secrets, "find_documents", &args)
        .unwrap();
    assert_eq!(result["document_count"], 1);
    assert_eq!(result["truncated"], true);
    assert!(result["documents"][0]["_id"]["$numberInt"].is_string());
    let summary = pool
        .execute(&profile, &secrets, "describe_database", &json!({}))
        .unwrap();
    let app = summary["schemas"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "app")
        .unwrap();
    assert!(
        app["indexes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["name"] == "items_name")
    );
    for (tool, field, value, code) in [
        (
            "aggregate_documents",
            "pipeline",
            json!([{"$out":"copy"}]),
            "READ_ONLY_VIOLATION",
        ),
        (
            "aggregate_documents",
            "pipeline",
            json!([{"$facet":{"a":[{"$merge":"copy"}]}}]),
            "READ_ONLY_VIOLATION",
        ),
        (
            "aggregate_documents",
            "pipeline",
            json!([{"$lookup":{"from":"other","pipeline":[{"$out":"copy"}],"as":"o"}}]),
            "READ_ONLY_VIOLATION",
        ),
        (
            "find_documents",
            "filter",
            json!({"$where":"true"}),
            "QUERY_UNSUPPORTED",
        ),
        (
            "aggregate_documents",
            "pipeline",
            json!([{"$unionWith":{"coll":"other","pipeline":[{"$addFields":{"x":{"$function":{"body":"return 1","args":[],"lang":"js"}}}}]}}]),
            "QUERY_UNSUPPORTED",
        ),
        (
            "find_documents",
            "projection",
            json!({"v":{"$code":"return 1"}}),
            "QUERY_UNSUPPORTED",
        ),
        (
            "find_documents",
            "projection",
            json!({"v":{"$_internalJsEmit":{"eval":"emit(1,1)"}}}),
            "QUERY_UNSUPPORTED",
        ),
        (
            "aggregate_documents",
            "pipeline",
            json!([{"$unknown":{}}]),
            "QUERY_UNSUPPORTED",
        ),
        (
            "aggregate_documents",
            "pipeline",
            json!([{"$match":{},"$limit":1}]),
            "INVALID_ARGUMENT",
        ),
        (
            "find_documents",
            "filter",
            json!({"v":9223372036854775808u64}),
            "INVALID_ARGUMENT",
        ),
        (
            "find_documents",
            "filter",
            json!({"v":{"$numberDecimal":"1".repeat(65536)}}),
            "INVALID_ARGUMENT",
        ),
    ] {
        let mut a = args.clone();
        a[field] = value;
        assert_eq!(
            pool.execute(&profile, &secrets, tool, &a).unwrap_err(),
            code
        );
    }
    routes::exercise(&pool, &f, &profile, &secrets, "find_documents", &args, None);
    let mut bounded = profile.clone();
    bounded["limits"]["max_result_bytes"] = json!(4096);
    let result = pool
        .execute(
            &bounded,
            &secrets,
            "find_documents",
            &json!({"database":"app", "collection":"big", "row_limit":1000}),
        )
        .unwrap();
    assert_eq!(result["truncated"], true);
    assert!(result["document_count"].as_u64().unwrap() > 0);
    let text = result.to_string();
    let envelope = json!({"content":[{"type":"text","text":text}],"structuredContent":result});
    assert!(envelope.to_string().len() <= 4096);
    let result = pool
        .execute(
            &profile,
            &secrets,
            "aggregate_documents",
            &json!({"database":"app","collection":"items","pipeline":[{"$count":"n"}]}),
        )
        .unwrap();
    assert_eq!(result["documents"][0]["n"]["$numberInt"], "12");
    let result = pool
        .execute(&profile, &secrets, "describe_collection", &args)
        .unwrap();
    assert!(result["indexes"].as_array().unwrap().len() >= 2);
    let mut args = json!({"page_size":2});
    let mut seen = BTreeSet::new();
    for _ in 0..64 {
        let page = pool
            .execute(&profile, &secrets, "list_collections", &args)
            .unwrap();
        for row in page["collections"].as_array().unwrap() {
            assert!(seen.insert((
                row["database"].as_str().unwrap().to_owned(),
                row["name"].as_str().unwrap().to_owned()
            )));
        }
        if page["next_cursor"].is_null() {
            break;
        }
        args["cursor"] = page["next_cursor"].clone();
    }
    assert!(seen.contains(&("app".to_owned(), "items".to_owned())));
    assert!(seen.contains(&("hidden".to_owned(), "target".to_owned())));
    let slow = json!({"database":"app","collection":"big","pipeline":[{"$lookup":{"from":"big","let":{"k":"$k"},"pipeline":[{"$match":{"$expr":{"$eq":["$k","$$k"]}}}],"as":"m"}},{"$count":"n"}]});
    let mut timed = profile.clone();
    timed["limits"]["query_timeout_ms"] = 1000.into();
    assert_eq!(
        pool.execute(&timed, &secrets, "aggregate_documents", &slow)
            .unwrap_err(),
        "QUERY_TIMEOUT"
    );
    let op = data_mate_core::pool::Operation::default();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(300));
            op.cancel();
        });
        let err = pool
            .0
            .execute_controlled(
                &op,
                &profile,
                &secrets,
                &[],
                "fixture-revision",
                "aggregate_documents",
                &slow,
            )
            .unwrap_err();
        assert_eq!(err.failure.code, "CANCELLED");
    });
    let mut larger = profile.clone();
    larger["limits"]["max_result_bytes"] = 0.into();
    let large=pool.execute(&larger,&secrets,"aggregate_documents",&json!({"database":"app","collection":"large","pipeline":[{"$match":{}}],"row_limit":20})).unwrap();
    assert_eq!(large["document_count"], 20);
    assert_eq!(large["truncated"], true);
    drop(large);
    support::seed(container,&["sh","-ec",r#"p=$(mktemp --suffix=.js); cat >"$p"; exec mongosh --quiet --norc mongodb://127.0.0.1:27017/admin "$p""#],br#"db.auth("root",require("fs").readFileSync("/fixture/admin-password","utf8").trim());
    const deadline=Date.now()+5000;
    while(db.aggregate([{$currentOp:{allUsers:true,idleCursors:true}},{$match:{ns:{$in:["app.big","app.large"]}}}]).toArray().length){if(Date.now()>deadline)throw Error("cursor survived cleanup");sleep(100);}"#);
    for user in [
        "rw",
        "ddl",
        "nested",
        "one_insert",
        "view_user",
        "cred_reader",
    ] {
        profile["connection"]["username"] = json!(user);
        assert_eq!(
            pool.execute(&profile, &secrets, "test", &json!({}))
                .unwrap_err(),
            "READ_ONLY_VIOLATION"
        );
    }
    let noauth = docker(&["port", container, "27018/tcp"]);
    profile["connection"]["port"] = json!(
        noauth
            .strip_prefix("127.0.0.1:")
            .unwrap()
            .parse::<u16>()
            .unwrap()
    );
    profile["connection"]["username"] = json!("reader");
    assert_eq!(
        pool.execute(&profile, &secrets, "test", &json!({}))
            .unwrap_err(),
        "READ_ONLY_VIOLATION"
    );
}
