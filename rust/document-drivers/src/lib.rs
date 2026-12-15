//! Redis and MongoDB operations over an explicitly selected transport.
mod cursor;
mod session;
pub use session::{Cancel, Connection};
mod mongodb;
mod redis;
mod resp;

use serde_json::Value;
use std::io::{Read, Write};

pub trait Stream: Read + Write {}
impl<T: Read + Write> Stream for T {}

type Result<T> = std::result::Result<T, &'static str>;
const INVALID: &str = "INVALID_ARGUMENT";
const BAD: &str = "QUERY_FAILED";
const LIMIT: &str = "RESOURCE_LIMIT";
const DENIED: &str = "PERMISSION_DENIED";
const CONNECT: &str = "CONNECT_FAILED";
const STALE: &str = "STALE_CURSOR";

// MCP returns the compact JSON value twice, once inside a quoted string.
// Match the Go encoder's escaping of HTML and JavaScript line separators.
fn payload_cost(value: &Value) -> Result<u64> {
    let json = serde_json::to_string(value).map_err(|_| LIMIT)?;
    Ok(serialized_cost(&json))
}
fn serialized_cost(json: &str) -> u64 {
    json.chars()
        .map(|c| match c {
            '<' | '>' | '&' | '\u{2028}' | '\u{2029}' => 13,
            '"' | '\\' => 3,
            _ => 2 * c.len_utf8() as u64,
        })
        .sum()
}

const ENVELOPE: &str = r#"{"content":[{"type":"text","text":""}],"structuredContent":}"#;
fn result_bytes(value: &Value) -> Result<u64> {
    Ok(ENVELOPE.len() as u64 + payload_cost(value)?)
}

/// Check the operation and cursor before opening a database route.
pub fn validate(profile: &Value, tool: &str, args: &Value) -> std::result::Result<(), String> {
    validate_bound(profile, "", 0, tool, args)
}
/// Verify a request against the service registry's current cursor bindings.
pub fn validate_bound(
    profile: &Value,
    revision: &str,
    epoch: u64,
    tool: &str,
    args: &Value,
) -> std::result::Result<(), String> {
    match profile["driver"].as_str() {
        Some("mongodb") => mongodb::validate(profile, revision, epoch, tool, args),
        Some("redis") if tool == "test" => Ok(()),
        Some("redis") => redis::validate(profile, revision, epoch, tool, args),
        _ => Err("QUERY_UNSUPPORTED"),
    }
    .map_err(str::to_owned)
}

/// Execute with the explicit route and TLS settings from the profile.
pub fn execute(
    profile: &Value,
    secrets: &Value,
    tool: &str,
    args: &Value,
) -> std::result::Result<Value, String> {
    execute_with_hosts(profile, secrets, &[], tool, args)
}

/// Use the installation’s verified known_hosts data for SSH connections.
pub fn execute_with_hosts(
    profile: &Value,
    secrets: &Value,
    known_hosts: &[u8],
    tool: &str,
    args: &Value,
) -> std::result::Result<Value, String> {
    validate(profile, tool, args)?;
    Connection::open_authorized(profile, secrets, known_hosts)?
        .run(tool, args)
        .map_err(str::to_owned)
}

/// Authenticate one caller-supplied stream before executing the requested operation.
pub fn execute_over(
    stream: impl Stream,
    profile: &Value,
    secrets: &Value,
    tool: &str,
    args: &Value,
) -> std::result::Result<Value, String> {
    validate(profile, tool, args)?;
    if profile["driver"] == "mongodb" {
        return mongodb::execute(stream, profile, secrets, tool, args).map_err(str::to_owned);
    }
    if profile["driver"] != "redis" {
        return Err("QUERY_UNSUPPORTED".into());
    }
    let mut session = resp::Session::new(stream);
    let version = redis::authenticate(&mut session, profile, secrets)?;
    if tool == "test" {
        return Ok(serde_json::json!({"stage":"read_only","server_version":version}));
    }
    redis::execute(&mut session, profile, "", 0, tool, args).map_err(str::to_owned)
}
