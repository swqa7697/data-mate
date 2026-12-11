//! PostgreSQL scalar values in the text result format.

use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use std::sync::LazyLock;

static DECIMAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[+-]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:[eE][+-]?[0-9]+)?$").unwrap()
});

#[derive(Debug, PartialEq)]
pub enum Scalar<'a> {
    Boolean(bool),
    Integer(i64),
    Float32(f32),
    Float64(f64),
    Text(&'a str),
    Json(&'a str),
    Encoded(String),
}

/// Decode one non-null scalar. JSON text retains duplicate keys and exact numbers.
pub fn decode(oid: u32, bytes: &[u8]) -> Option<Scalar<'_>> {
    use Scalar::*;
    let s = std::str::from_utf8(bytes).ok()?;
    let special = matches!(s, "NaN" | "Infinity" | "-Infinity");
    match oid {
        16 => match s {
            "t" => Some(Boolean(true)),
            "f" => Some(Boolean(false)),
            _ => None,
        },
        21 => s.parse::<i16>().ok().map(|v| Integer(v.into())),
        23 => s.parse::<i32>().ok().map(|v| Integer(v.into())),
        20 => s.parse::<i64>().ok().map(|_| Text(s)),
        1700 if special || DECIMAL.is_match(s) => Some(Text(s)),
        700 | 701 if special => Some(Text(s)),
        700 => s.parse::<f32>().ok().filter(|v| v.is_finite()).map(Float32),
        701 => s.parse::<f64>().ok().filter(|v| v.is_finite()).map(Float64),
        17 => Some(Encoded(
            STANDARD.encode(hex::decode(s.strip_prefix("\\x")?).ok()?),
        )),
        114 | 3802 => serde_json::from_slice::<serde::de::IgnoredAny>(bytes)
            .ok()
            .map(|_| Json(s)),
        1114 | 1184 => {
            if matches!(s, "infinity" | "-infinity") {
                return Some(Text(s));
            }
            let (date, rest) = s.split_once(' ')?;
            let (clock, era) = rest
                .strip_suffix(" BC")
                .map_or((rest, ""), |clock| (clock, " BC"));
            let time = if oid == 1184 {
                format!("{}Z", clock.strip_suffix("+00")?)
            } else {
                clock.into()
            };
            Some(Encoded(format!("{date}T{time}{era}")))
        }
        25 | 1042 | 1043 | 2950 | 1082 | 1083 => Some(Text(s)),
        _ => None,
    }
}
