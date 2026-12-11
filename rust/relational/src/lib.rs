mod budget;
mod catalog;
mod cursor;
pub mod params;
pub mod session;

pub mod mysql;
pub mod mysql_guard;
pub mod postgres;
pub mod postgres_codec;
pub mod postgres_guard;

use serde_json::Value;

/// Execute a relational operation with the profile's explicit transport.
pub fn execute(
    profile: &Value,
    secrets: &Value,
    tool: &str,
    args: &Value,
) -> Result<Value, String> {
    execute_with_known_hosts(profile, secrets, &[], tool, args)
}

/// Supply the installation's verified SSH host keys when the profile uses SSH.
pub fn execute_with_known_hosts(
    profile: &Value,
    secrets: &Value,
    known_hosts: &[u8],
    tool: &str,
    args: &Value,
) -> Result<Value, String> {
    session::Connection::open(profile, secrets, known_hosts)?
        .run(tool, args)
        .map_err(str::to_owned)
}

/// Check query and catalog arguments before claiming a pool slot.
pub fn validate(profile: &Value, tool: &str, args: &Value) -> Result<(), &'static str> {
    if tool == "test" {
        return Ok(());
    }
    if tool != "query" {
        return catalog::validate(profile, tool, args);
    }
    if let Some(n) = args.get("row_limit")
        && n.as_u64()
            .is_none_or(|n| n > profile["limits"]["max_rows"].as_u64().unwrap_or(50000))
    {
        return Err("INVALID_ARGUMENT");
    }
    if let Some(v) = args.get("parameters").filter(|v| !v.is_null()) {
        let list = v.as_array().ok_or("INVALID_ARGUMENT")?;
        if list.len() > 65535
            || list
                .iter()
                .any(|v| v.as_str().is_some_and(|s| s.contains('\0')))
        {
            return Err("INVALID_ARGUMENT");
        }
    }
    let sql = args["sql"].as_str().ok_or("INVALID_ARGUMENT")?;
    match profile["driver"].as_str() {
        Some("postgres") => postgres_guard::check(sql).map_err(|e| match e {
            postgres_guard::Error::Invalid => "INVALID_ARGUMENT",
            postgres_guard::Error::ReadOnly => "READ_ONLY_VIOLATION",
            postgres_guard::Error::Unqualified => "QUERY_UNSUPPORTED",
        }),
        Some("mysql" | "mariadb") => {
            mysql_guard::check_statement(sql)
                .map(|_| ())
                .map_err(|e| match e {
                    mysql_guard::Error::Invalid => "INVALID_ARGUMENT",
                    mysql_guard::Error::ReadOnly => "READ_ONLY_VIOLATION",
                    mysql_guard::Error::Unsupported => "QUERY_UNSUPPORTED",
                    mysql_guard::Error::Resource => "RESOURCE_LIMIT",
                })
        }
        _ => Err("CONFIG_INVALID"),
    }
}
