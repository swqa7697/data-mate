use super::*;
fn column(name: &str) -> Column {
    let base = name.strip_prefix("UNSIGNED ").unwrap_or(name);
    let ty = match base {
        "TINYINT" => MYSQL_TYPE_TINY,
        "SMALLINT" => MYSQL_TYPE_SHORT,
        "MEDIUMINT" => MYSQL_TYPE_INT24,
        "INT" => MYSQL_TYPE_LONG,
        "BIGINT" => MYSQL_TYPE_LONGLONG,
        "DECIMAL" => MYSQL_TYPE_NEWDECIMAL,
        "FLOAT" => MYSQL_TYPE_FLOAT,
        "DOUBLE" => MYSQL_TYPE_DOUBLE,
        "BIT" => MYSQL_TYPE_BIT,
        "YEAR" => MYSQL_TYPE_YEAR,
        "DATE" => MYSQL_TYPE_DATE,
        "TIME" => MYSQL_TYPE_TIME,
        "DATETIME" => MYSQL_TYPE_DATETIME,
        "TIMESTAMP" => MYSQL_TYPE_TIMESTAMP,
        "CHAR" | "BINARY" => MYSQL_TYPE_STRING,
        "VARCHAR" | "VARBINARY" => MYSQL_TYPE_VAR_STRING,
        "TEXT" | "BLOB" => MYSQL_TYPE_BLOB,
        "ENUM" => MYSQL_TYPE_ENUM,
        "SET" => MYSQL_TYPE_SET,
        "GEOMETRY" => MYSQL_TYPE_GEOMETRY,
        "JSON" => MYSQL_TYPE_JSON,
        _ => panic!("unknown fixture type {base}"),
    };
    Column::new(ty).with_character_set(
        if matches!(base, "BINARY" | "VARBINARY" | "BLOB" | "GEOMETRY") {
            63
        } else {
            45
        },
    )
}
#[test]
fn query_codecs() {
    let spec: Value =
        serde_json::from_str(include_str!("../../../testdata/mysql-codecs.json")).unwrap();
    for case in spec["cases"].as_array().unwrap() {
        let col = column(case["library"].as_str().unwrap());
        let (k, v) = case["wire"].as_object().unwrap().iter().next().unwrap();
        let s = v.as_str().unwrap_or("");
        let wire = match k.as_str() {
            "int64" => Cell::Int(s.parse().unwrap()),
            "float32" => Cell::Float(s.parse().unwrap()),
            "float64" => Cell::Double(s.parse().unwrap()),
            "bytes" => Cell::Bytes(s.as_bytes().to_vec()),
            "hex" => Cell::Bytes(hex::decode(s).unwrap()),
            "null" => Cell::NULL,
            _ => panic!("unknown fixture wire type"),
        };
        assert_eq!(
            decode(&col, wire).unwrap(),
            case["json"],
            "{}",
            case["name"]
        );
        assert_eq!(type_info(&col).1, case["encoding"] == "base64");
    }
    for (name, raw) in [
        ("VARCHAR", &[255][..]),
        ("DECIMAL", b"1e5"),
        ("BIGINT", b"12x"),
        ("BIT", &[0; 9]),
        ("INT", b"x"),
        ("DATETIME", b"2024-01-01"),
        ("JSON", br#"{"x":"#),
        ("DOUBLE", b"junk"),
    ] {
        assert!(
            decode(&column(name), Cell::Bytes(raw.to_vec())).is_err(),
            "{name}"
        );
    }
    let deep = format!("{}{}", "[".repeat(65), "]".repeat(65));
    assert!(decode(&column("JSON"), Cell::Bytes(deep.into_bytes())).is_ok());
    let params: Value =
        serde_json::from_str(r#"[9007199254740993,1.10,1e400,true,null,"text",{"n":1}]"#).unwrap();
    let values = params
        .as_array()
        .unwrap()
        .iter()
        .map(bind)
        .collect::<Vec<_>>();
    assert_eq!(values[0], Cell::Int(9007199254740993));
    assert_eq!(values[1], Cell::Bytes(b"1.10".to_vec()));
    assert!(matches!(values[2], Cell::Bytes(_)));
    assert_eq!(
        &values[3..],
        &[
            Cell::Int(1),
            Cell::NULL,
            Cell::Bytes(b"text".to_vec()),
            Cell::Bytes(br#"{"n":1}"#.to_vec())
        ]
    );
}
