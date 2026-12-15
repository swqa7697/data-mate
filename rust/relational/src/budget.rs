//! The tool result includes structured JSON and a second copy encoded as text.
use crate::postgres::{QUERY, RESOURCE, Result};
use serde::Serialize;

fn encoded(value: &impl Serialize) -> Result<String> {
    let json = serde_json::to_string(value).map_err(|_| QUERY)?;
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        match c {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c => out.push(c),
        }
    }
    Ok(out)
}
pub(crate) fn size(value: &impl Serialize, cli: bool) -> Result<usize> {
    let json = encoded(value)?;
    if cli {
        return Ok(json.len());
    }
    Ok(json.len()
        + encoded(&json)?.len()
        + r#"{"content":[{"type":"text","text":}],"structuredContent":}"#.len())
}
pub(crate) fn checked_size(value: &impl Serialize, cap: usize, cli: bool) -> Result<()> {
    if cap > 0 && size(value, cli)? > cap {
        return Err(RESOURCE);
    }
    Ok(())
}
pub(crate) fn row_cost(row: &impl Serialize, index: usize) -> Result<usize> {
    let json = encoded(row)?;
    Ok(json.len() + encoded(&json)?.len() - 2 + 2 * usize::from(index != 0))
}
