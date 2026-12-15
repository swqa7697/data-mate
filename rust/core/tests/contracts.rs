//! Validate the public examples and the bounded JSON input accepted by the service.
use data_mate_core::json::validate;
use serde_json::Value;
use std::{fs, path::Path};
#[test]
fn public_contracts() {
    for input in [
        br#"{"a":1,"a":2}"#.as_slice(),
        br#"{"a":{"b":1,"b":2}}"#,
        br#"[{"a":1,"\u0061":2}]"#,
        b"{} {}",
        b"",
        b"\xff",
    ] {
        assert!(validate(input, 64).is_err());
    }
    let nested = format!("{}{}", "[".repeat(66), "]".repeat(66));
    assert!(validate(nested.as_bytes(), 64).is_err());
    for input in [r#"{"a":[],"b":{}}"#, r#"[{"a":1},{"a":2}]"#] {
        validate(input.as_bytes(), 64).unwrap();
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../internal/contracts");
    for entry in fs::read_dir(root.join("testdata")).unwrap() {
        let path = entry.unwrap().path();
        let data: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let schema: Value = serde_json::from_slice(
            &fs::read(root.join("schemas").join(path.file_name().unwrap())).unwrap(),
        )
        .unwrap();
        jsonschema::validator_for(&schema)
            .unwrap()
            .validate(&data)
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    }
}
