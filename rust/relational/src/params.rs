//! Decode original JSON parameter text before conversion to database wire types.
use serde::Deserialize;
use serde_json::{Value, value::RawValue};

pub(crate) fn compact(s: &str) -> String {
    let mut compact = String::with_capacity(s.len());
    let mut quoted = false;
    let mut escaped = false;
    for c in s.chars() {
        if quoted {
            compact.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                quoted = false;
            }
        } else if !matches!(c, ' ' | '\t' | '\n' | '\r') {
            quoted = c == '"';
            compact.push(c);
        }
    }
    compact
}

/// Preserve duplicate object members and the original spelling of decimal numbers.
pub fn arguments(driver: &str, tool: &str, raw: &RawValue) -> Result<Value, &'static str> {
    let parse_err = |_| "INVALID_ARGUMENT";
    if tool != "query" {
        return serde_json::from_str(raw.get()).map_err(parse_err);
    }
    #[derive(Deserialize)]
    struct Query<'a> {
        sql: &'a RawValue,
        #[serde(borrow, default)]
        parameters: Option<Vec<&'a RawValue>>,
        #[serde(default)]
        row_limit: Option<u64>,
    }
    let query: Query = serde_json::from_str(raw.get()).map_err(parse_err)?;
    let sql: String = serde_json::from_str(query.sql.get()).map_err(parse_err)?;
    let params = query.parameters.unwrap_or_default();
    if params.len() > u16::MAX as usize {
        return Err("INVALID_ARGUMENT");
    }
    let mut values = Vec::with_capacity(params.len());
    for p in params {
        let text = p.get();
        let value = match text.as_bytes().first() {
            Some(b'{' | b'[') => Value::String(compact(text)),
            Some(b'-' | b'0'..=b'9') => {
                if driver != "postgres"
                    && let Ok(n) = text.parse::<i64>()
                {
                    n.into()
                } else {
                    text.into()
                }
            }
            _ => serde_json::from_str(text).map_err(parse_err)?,
        };
        values.push(value);
    }
    let mut args = serde_json::json!({"sql":sql,"parameters":values});
    if let Some(limit) = query.row_limit {
        args["row_limit"] = limit.into();
    }
    Ok(args)
}
