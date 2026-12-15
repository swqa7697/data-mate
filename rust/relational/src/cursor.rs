use crate::postgres::{INVALID, QUERY, Result};
use data_mate_cursor::Key;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Position {
    pub(crate) schema: String,
    pub(crate) name: String,
    pub(crate) kind: String,
    pub(crate) oid: u32,
}
pub(crate) fn binding(profile: &Value, tool: &str, schema: &str, kind: &str) -> Result<Vec<u8>> {
    serde_json::to_vec(&(profile, tool, schema, kind)).map_err(|_| INVALID)
}
pub(crate) fn encode(bind: &[u8], position: &Position) -> Result<String> {
    Key::process()?.encode(bind, &serde_json::to_vec(position).map_err(|_| QUERY)?)
}
pub(crate) fn decode(bind: &[u8], token: &str) -> Result<Position> {
    if token.is_empty() {
        return Ok(Position::default());
    }
    serde_json::from_slice(&Key::process()?.decode(bind, token)?).map_err(|_| "STALE_CURSOR")
}
