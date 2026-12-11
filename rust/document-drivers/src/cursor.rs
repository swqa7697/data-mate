use super::{LIMIT, Result, STALE};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use data_mate_cursor::Key;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Position {
    pub cursor: u64,
    pub offset: usize,
    pub digest: String,
    pub kind: String,
    pub stream_id: String,
}

pub fn digest(parts: &[&[u8]]) -> Result<String> {
    Ok(URL_SAFE_NO_PAD.encode(Key::process()?.digest(b"document scan", parts)))
}
pub fn binding(
    profile: &Value,
    revision: &str,
    epoch: u64,
    tool: &str,
    key: &[u8],
) -> Result<String> {
    let profile = serde_json::to_vec(profile).map_err(|_| LIMIT)?;
    let profile_digest = Sha256::digest(profile);
    digest(&[
        &profile_digest,
        revision.as_bytes(),
        &epoch.to_be_bytes(),
        tool.as_bytes(),
        key,
    ])
}

pub fn encode(binding: &str, p: &Position) -> Result<String> {
    Key::process()?.encode(
        binding.as_bytes(),
        &serde_json::to_vec(p).map_err(|_| LIMIT)?,
    )
}
pub fn decode(binding: &str, token: Option<&Value>) -> Result<Position> {
    let Some(token) = token else {
        return Ok(Position::default());
    };
    let bytes = Key::process()?.decode(binding.as_bytes(), token.as_str().ok_or(STALE)?)?;
    serde_json::from_slice(&bytes).map_err(|_| STALE)
}
