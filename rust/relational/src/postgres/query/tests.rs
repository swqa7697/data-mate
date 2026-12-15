use super::*;
fn oid(name: &str) -> u32 {
    match name {
        "bool" => 16,
        "bytea" => 17,
        "int8" => 20,
        "int2" => 21,
        "int4" => 23,
        "text" => 25,
        "json" => 114,
        "float4" => 700,
        "float8" => 701,
        "bpchar" => 1042,
        "varchar" => 1043,
        "date" => 1082,
        "time" => 1083,
        "timestamp" => 1114,
        "timestamptz" => 1184,
        "numeric" => 1700,
        "uuid" => 2950,
        "jsonb" => 3802,
        _ => panic!("unknown fixture {name}"),
    }
}
#[test]
fn scalar_wire_formats_and_domain_chains() {
    let corpus: Value =
        serde_json::from_str(include_str!("../../../testdata/postgres-codecs.json")).unwrap();
    for f in corpus["cases"].as_array().unwrap() {
        let Some(text) = f["wire_text"].as_str() else {
            assert!(f["json"].is_null());
            continue;
        };
        let cell = scalar(oid(f["type"].as_str().unwrap()), text).unwrap();
        let encoded = serde_json::to_value(cell).unwrap();
        assert_eq!(encoded, f["json"], "{}", f["name"]);
    }
    for (oid, bytes) in [
        (21, &b"32768"[..]),
        (23, b"2147483648"),
        (20, b"9223372036854775808"),
        (1700, b"1/0"),
        (16, b"true"),
        (17, br"\xzz"),
        (701, b"1e999"),
        (700, b"1e99"),
        (114, br#"{"x":"#),
        (25, &[255]),
        (0, b""),
    ] {
        assert!(postgres_codec::decode(oid, bytes).is_none());
    }
    for text in [
        format!("{}0{}", "[".repeat(65), "]".repeat(65)),
        format!("\"{}\"", "x".repeat(1 << 20)),
    ] {
        assert!(scalar(114, &text).is_ok());
    }
    let ty = |base| Type {
        base,
        element: 0,
        name: "t".into(),
        delimiter: b',',
    };
    let mut types = HashMap::new();
    types.insert(20, ty(0));
    for id in 1000..1128 {
        types.insert(id, ty(id + 1));
    }
    types.insert(1128, ty(20));
    assert_eq!(
        serde_json::to_value(decode(&types, 1000, "9007199254740993").unwrap()).unwrap(),
        "9007199254740993"
    );
    types.insert(1128, ty(1000));
    assert!(decode(&types, 1000, "1").is_err());
}

#[test]
fn original_parameters_and_escaped_response_budget() {
    use crate::{budget, params::arguments};
    use serde_json::{json, value::RawValue};
    let read = |raw: &str| -> Result<Value> {
        let args = RawValue::from_string(raw.into()).map_err(|_| INVALID)?;
        arguments("postgres", "query", &args)
    };
    let q=read(r#"{"sql":"SELECT 1","parameters":[9007199254740993,true,null,"text", { "n": 9007199254740993,"n":1.0 },[1,null]]}"#).unwrap();
    assert_eq!(
        q["parameters"],
        json!([
            "9007199254740993",
            true,
            null,
            "text",
            r#"{"n":9007199254740993,"n":1.0}"#,
            "[1,null]"
        ])
    );
    assert!(read(r#"{"sql":"SELECT 1","parameters":[{"incomplete":]}"#).is_err());
    let p = json!({"driver":"postgres"});
    assert!(
        crate::validate(
            &p,
            "query",
            &json!({"sql":"SELECT 1","parameters":["\u{0}"]})
        )
        .is_err()
    );
    for n in [257, 65536] {
        let raw = json!({"sql":"SELECT 1","parameters":vec![1;n]}).to_string();
        assert_eq!(read(&raw).is_ok(), n == 257);
    }
    let raw = json!({"sql":"SELECT 1","parameters":["x".repeat(300<<10)]}).to_string();
    assert_eq!(
        read(&raw).unwrap()["parameters"][0].as_str().unwrap().len(),
        300 << 10
    );
    let out = json!({"connection":"fixture","columns":[{"name":"q\"","type":"json"}],"rows":[[{"n":9007199254740993_i64,"s":"<\n\""}]],"row_count":1});
    let structured = serde_json::to_string(&out).unwrap().replace('<', "\\u003c");
    let envelope = format!(
        r#"{{"content":[{{"type":"text","text":{}}}],"structuredContent":{structured}}}"#,
        serde_json::to_string(&structured).unwrap()
    );
    assert_eq!(budget::size(&out, false).unwrap(), envelope.len());
}
