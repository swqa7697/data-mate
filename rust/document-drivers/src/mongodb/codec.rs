use crate::{LIMIT, Result};
use bson::{Bson, RawBsonRef, RawDocument};
#[cfg(test)]
use serde_json::Value;
use serde_json::json;

const UNSUPPORTED: &str = "QUERY_UNSUPPORTED";

/// Encode a complete BSON document without folding duplicate member names.
/// The result is compact canonical Extended JSON, with HTML characters escaped.
pub fn canonical_document(bytes: &[u8]) -> Result<Vec<u8>> {
    let d = RawDocument::from_bytes(bytes).map_err(|_| UNSUPPORTED)?;
    let mut out = Vec::new();
    write_document(&mut out, d, false, 0)?;
    let s = String::from_utf8(out).map_err(|_| UNSUPPORTED)?;
    if !s.contains(['<', '>', '&', '\u{2028}', '\u{2029}']) {
        return Ok(s.into_bytes());
    }
    Ok(s.replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
        .into_bytes())
}

fn write_document(out: &mut Vec<u8>, d: &RawDocument, array: bool, depth: usize) -> Result<()> {
    if depth > 256 {
        return Err(LIMIT);
    }
    out.push(if array { b'[' } else { b'{' });
    for (i, v) in d.iter().enumerate() {
        let (key, value) = v.map_err(|_| UNSUPPORTED)?;
        if i != 0 {
            out.push(b',');
        }
        if !array {
            serde_json::to_writer(&mut *out, key).map_err(|_| UNSUPPORTED)?;
            out.push(b':');
        }
        write_value(out, value, depth + 1)?;
    }
    out.push(if array { b']' } else { b'}' });
    Ok(())
}
fn write_value(out: &mut Vec<u8>, value: RawBsonRef<'_>, depth: usize) -> Result<()> {
    let v = match value {
        RawBsonRef::Document(d) => return write_document(out, d, false, depth),
        RawBsonRef::Array(a) => {
            return write_document(
                out,
                RawDocument::from_bytes(a.as_bytes()).map_err(|_| UNSUPPORTED)?,
                true,
                depth,
            );
        }
        RawBsonRef::JavaScriptCodeWithScope(code) => {
            out.extend(br#"{"$code":"#);
            serde_json::to_writer(&mut *out, code.code).map_err(|_| UNSUPPORTED)?;
            out.extend(br#","$scope":"#);
            write_document(out, code.scope, false, depth)?;
            out.push(b'}');
            return Ok(());
        }
        RawBsonRef::Double(n) => json!({"$numberDouble":double(n)}),
        other => {
            let v = Bson::try_from(other)
                .map_err(|_| UNSUPPORTED)?
                .into_canonical_extjson();
            if matches!(other, RawBsonRef::DbPointer(_))
                && v["$dbPointer"]["$ref"]
                    .as_str()
                    .is_none_or(|s| s.chars().any(|c| c == '"' || c == '\\' || c < ' '))
            {
                return Err(UNSUPPORTED);
            }
            v
        }
    };
    serde_json::to_writer(out, &v).map_err(|_| UNSUPPORTED)
}

fn double(n: f64) -> String {
    if n.is_nan() {
        return "NaN".into();
    }
    if n.is_infinite() {
        return if n.is_sign_negative() {
            "-Infinity"
        } else {
            "Infinity"
        }
        .into();
    }
    if n != 0. && !(1e-4..1e6).contains(&n.abs()) {
        let text = format!("{n:E}");
        let (base, exponent) = text.split_once('E').expect("scientific float");
        let exponent: i32 = exponent.parse().expect("scientific exponent");
        return format!("{base}E{exponent:+03}");
    }
    let mut text = n.to_string();
    if !text.contains('.') {
        text.push_str(".0");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use serde_json::value::RawValue;
    #[derive(Deserialize)]
    struct Case {
        name: String,
        bson_hex: Option<String>,
        extjson: Option<Value>,
        json: Option<Box<RawValue>>,
        #[serde(default)]
        unsupported: bool,
    }
    #[derive(Deserialize)]
    struct Corpus {
        cases: Vec<Case>,
    }
    fn compact(raw: &str) -> String {
        let mut string = false;
        let mut escape = false;
        raw.chars()
            .filter(|&c| {
                if escape {
                    escape = false;
                } else if c == '"' {
                    string = !string;
                } else if string && c == '\\' {
                    escape = true;
                }
                string || !c.is_ascii_whitespace()
            })
            .collect()
    }
    #[test]
    fn canonical_extended_json_keeps_order_and_duplicate_fields() {
        let corpus: Corpus = serde_json::from_str(include_str!(
            "../../../../internal/database/mongodb/testdata/codecs.json"
        ))
        .unwrap();
        for case in corpus.cases {
            let raw = if let Some(h) = &case.bson_hex {
                h.as_bytes()
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|s| u8::from_str_radix(std::str::from_utf8(s).unwrap(), 16).unwrap())
                    .collect()
            } else {
                let b = bson::Bson::try_from(case.extjson.unwrap()).unwrap();
                bson::to_vec(&bson::doc! {"v":b}).unwrap()
            };
            let got = canonical_document(&raw);
            if case.unsupported {
                assert_eq!(got, Err(UNSUPPORTED), "{}", case.name);
                continue;
            }
            let mut want = compact(case.json.unwrap().get());
            if case.bson_hex.is_none() {
                want = format!(r#"{{"v":{want}}}"#)
            }
            let normalize = |s: String| {
                s.replace("\\u003c", "<")
                    .replace("\\u003e", ">")
                    .replace("\\u0026", "&")
            };
            assert_eq!(
                normalize(String::from_utf8(got.unwrap()).unwrap()),
                normalize(want),
                "{}",
                case.name
            );
        }
    }
}
