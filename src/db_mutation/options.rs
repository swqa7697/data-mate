//! Nonsecret profile options shared by connection commands and CSV import.
use super::{CliError, invalid};
use data_mate_storage::{Connection, Limits, Profile, Proxy, Ssh, Tls, Transport};
use std::{collections::HashMap, ffi::OsStr};

pub(super) const BOOL: &[&str] = &[
    "yes",
    "tls",
    "password-stdin",
    "credentials-stdin",
    "passwordless",
    "clear-password",
    "clear-ssh-password",
    "clear-ssh-key-passphrase",
    "clear-proxy-password",
    "clear-ssh",
    "clear-proxy",
    "ssh-enroll",
];
const VALUE: &[&str] = &[
    "driver",
    "alias",
    "host",
    "database",
    "username",
    "tls-ca",
    "ssh-host",
    "ssh-user",
    "ssh-key-file",
    "proxy",
    "proxy-user",
    "port",
    "ssh-port",
    "query-timeout",
    "max-rows",
    "max-result-bytes",
];
pub(super) type Flags = HashMap<String, String>;

pub(super) fn parse(args: &[&OsStr], action: &str) -> Option<(Flags, Option<String>)> {
    let mut flags = Flags::new();
    let mut alias = None;
    let mut positional = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let arg = arg.to_str()?;
        if !positional && arg == "--" {
            positional = true;
            continue;
        }
        if !positional && let Some(key) = arg.strip_prefix("--") {
            let (name, value) = key
                .split_once('=')
                .map_or((key, None), |(k, v)| (k, Some(v)));
            if action == "remove" && name != "yes" {
                return None;
            }
            let value = if BOOL.contains(&name) {
                match value.unwrap_or("true") {
                    "1" | "t" | "T" | "TRUE" | "true" | "True" => "true",
                    "0" | "f" | "F" | "FALSE" | "false" | "False" => "false",
                    _ => return None,
                }
            } else if VALUE.contains(&name) {
                match value {
                    Some(v) => v,
                    None => args.next()?.to_str()?,
                }
            } else {
                return None;
            };
            flags.insert(name.into(), value.into());
        } else if (positional || !arg.starts_with('-')) && alias.is_none() && action != "add" {
            alias = Some(arg.into())
        } else {
            return None;
        }
    }
    Some((flags, alias))
}

pub(super) fn set(f: &Flags, k: &str) -> bool {
    f.get(k).is_some_and(|v| v == "true")
}
pub(super) fn fresh() -> Profile {
    Profile {
        id: data_mate_storage::new_id(),
        alias: String::new(),
        driver: "postgres".into(),
        credential_ref: None,
        connection: Connection {
            host: String::new(),
            port: 0,
            database: None,
            username: String::new(),
        },
        transport: Transport {
            tls: Tls {
                mode: "disabled".into(),
                ca_file: None,
            },
            ssh: None,
            proxy: None,
        },
        limits: Some(Limits {
            version: Some(2),
            ..Default::default()
        }),
    }
}
// Preserve an out-of-range CLI value as an invalid port until profile validation.
// The command still applies other flags and reads its credential patch in the usual order.
fn profile_port(s: &str) -> u16 {
    s.parse().unwrap_or(0)
}
/// Parse the signed nanosecond duration accepted by Go command flags.
pub(super) fn nanoseconds(input: &str) -> Option<i64> {
    let negative = input.starts_with('-');
    let mut rest = input.strip_prefix(['+', '-']).unwrap_or(input);
    if rest == "0" {
        return Some(0);
    }
    if rest.is_empty() {
        return None;
    }
    let mut total = 0u64;
    const LIMIT: u64 = 1 << 63;
    while !rest.is_empty() {
        let end = rest
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .unwrap_or(rest.len());
        let (digits, suffix) = rest.split_at(end);
        let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
        if whole.is_empty() && fraction.is_empty() || !fraction.bytes().all(|c| c.is_ascii_digit())
        {
            return None;
        }
        let (unit, scale) = [
            ("ns", 1u64),
            ("us", 1_000),
            ("µs", 1_000),
            ("μs", 1_000),
            ("ms", 1_000_000),
            ("s", 1_000_000_000),
            ("m", 60_000_000_000),
            ("h", 3_600_000_000_000),
        ]
        .into_iter()
        .find(|(name, _)| suffix.starts_with(name))?;
        let integral = if whole.is_empty() {
            0
        } else {
            whole.parse::<u64>().ok()?
        };
        let mut part = integral.checked_mul(scale)?;
        // Go stops collecting fractional digits at its 63-bit precision limit.
        let mut numerator = 0u64;
        let mut denominator = 1.0;
        for c in fraction.bytes() {
            if numerator > i64::MAX as u64 / 10 {
                break;
            }
            let next = numerator * 10 + u64::from(c - b'0');
            if next > LIMIT {
                break;
            }
            numerator = next;
            denominator *= 10.0;
        }
        part = part.checked_add((numerator as f64 * (scale as f64 / denominator)) as u64)?;
        total = total.checked_add(part)?;
        if total > LIMIT {
            return None;
        }
        rest = &suffix[unit.len()..];
    }
    if negative {
        Some(total.wrapping_neg() as i64)
    } else {
        i64::try_from(total).ok()
    }
}
fn duration(input: &str) -> Option<i32> {
    let ns = nanoseconds(input)?;
    (ns >= 0 && ns % 1_000_000 == 0)
        .then(|| i32::try_from(ns / 1_000_000).ok())
        .flatten()
}
pub(super) fn driver_defaults(
    f: &Flags,
    p: &mut Profile,
    old: Option<&Profile>,
) -> Result<(), CliError> {
    let port = |s: &str| match s {
        "postgres" => 5432,
        "mysql" | "mariadb" => 3306,
        "redis" => 6379,
        "mongodb" => 27017,
        _ => 0,
    };
    if port(&p.driver) == 0 {
        return Err(invalid(
            "driver must be one of postgres, mysql, mariadb, redis, mongodb",
        ));
    }
    if !f.contains_key("port")
        && (p.connection.port == 0
            || old.is_some_and(|q| q.driver != p.driver && p.connection.port == port(&q.driver)))
    {
        p.connection.port = port(&p.driver)
    }
    if matches!(p.driver.as_str(), "mysql" | "mariadb") {
        if f.contains_key("database") {
            return Err(invalid(format!(
                "{} profiles have no database; grants select the reachable databases and queries name tables as database.table",
                p.driver
            )));
        }
        p.connection.database = None
    } else if !f.contains_key("database") && old.is_none_or(|q| q.driver != p.driver) {
        p.connection.database = match p.driver.as_str() {
            "redis" => Some("0".into()),
            "mongodb" => Some("admin".into()),
            _ => None,
        }
    }
    Ok(())
}

pub(super) fn apply(f: &Flags, p: &mut Profile) -> Result<(), CliError> {
    for (name, target) in [
        ("alias", &mut p.alias),
        ("driver", &mut p.driver),
        ("host", &mut p.connection.host),
        ("username", &mut p.connection.username),
    ] {
        if let Some(v) = f.get(name) {
            target.clone_from(v)
        }
    }
    if let Some(db) = f.get("database") {
        p.connection.database = Some(db.clone())
    }
    if let Some(v) = f.get("port") {
        p.connection.port = profile_port(v)
    }
    if f.contains_key("tls") {
        p.transport.tls.mode = if set(f, "tls") {
            "verify-full"
        } else {
            "disabled"
        }
        .into();
        if !set(f, "tls") {
            p.transport.tls.ca_file = None
        }
    }
    if let Some(path) = f.get("tls-ca") {
        p.transport.tls.ca_file = (!path.is_empty()).then(|| path.clone())
    }
    let ssh = ["ssh-host", "ssh-port", "ssh-user", "ssh-key-file"]
        .iter()
        .any(|k| f.contains_key(*k));
    if set(f, "clear-ssh") {
        if ssh {
            return Err(invalid("SSH clear and setup flags conflict"));
        }
        p.transport.ssh = None;
    }
    if ssh {
        let s = p.transport.ssh.get_or_insert_with(|| Ssh {
            host: String::new(),
            port: 22,
            user: String::new(),
            auth: "password".into(),
        });
        if let Some(v) = f.get("ssh-host") {
            s.host.clone_from(v)
        }
        if let Some(v) = f.get("ssh-user") {
            s.user.clone_from(v)
        }
        if let Some(v) = f.get("ssh-port") {
            s.port = profile_port(v)
        }
        if f.contains_key("ssh-key-file") {
            s.auth = "key".into()
        }
    }
    if set(f, "clear-proxy") {
        if f.contains_key("proxy") || f.contains_key("proxy-user") {
            return Err(invalid("proxy clear and setup flags conflict"));
        }
        p.transport.proxy = None;
    }
    if let Some(v) = f.get("proxy") {
        let form = || invalid("proxy must be socks5://host:port without credentials or a path");
        let (scheme, endpoint) = v.split_once("://").ok_or_else(form)?;
        let endpoint = endpoint.strip_suffix('#').unwrap_or(endpoint);
        if !scheme.eq_ignore_ascii_case("socks5")
            || endpoint.is_empty()
            || endpoint.contains(['/', '?', '#', '@'])
            || endpoint.chars().any(char::is_control)
        {
            return Err(form());
        }
        let explicit = || invalid("proxy requires an explicit port");
        let (host, port) = if let Some(bracket) = endpoint.strip_prefix('[') {
            let (host, tail) = bracket.rsplit_once(']').ok_or_else(form)?;
            if host.is_empty() {
                return Err(form());
            }
            if tail.is_empty() {
                return Err(explicit());
            }
            (host, tail.strip_prefix(':').ok_or_else(form)?)
        } else {
            endpoint.rsplit_once(':').ok_or_else(explicit)?
        };
        if host.is_empty() || !port.bytes().all(|digit| digit.is_ascii_digit()) {
            return Err(form());
        }
        let port = port.parse::<i64>().map_err(|_| explicit())?;
        let mut decoded = Vec::with_capacity(host.len());
        let bytes = host.as_bytes();
        let mut pos = 0;
        while pos < bytes.len() {
            if bytes[pos] == b'%' {
                let pair = bytes
                    .get(pos + 1..pos + 3)
                    .and_then(|s| std::str::from_utf8(s).ok())
                    .ok_or_else(form)?;
                let octet = u8::from_str_radix(pair, 16).map_err(|_| form())?;
                if octet.is_ascii() && octet != b'%' {
                    return Err(form());
                }
                decoded.push(octet);
                pos += 3;
            } else {
                decoded.push(bytes[pos]);
                pos += 1;
            }
        }
        p.transport.proxy = Some(Proxy {
            kind: "socks5".into(),
            host: String::from_utf8(decoded).map_err(|_| form())?,
            port: u16::try_from(port).unwrap_or(0),
            username: p.transport.proxy.take().and_then(|s| s.username),
        })
    }
    if let Some(user) = f.get("proxy-user") {
        p.transport
            .proxy
            .as_mut()
            .ok_or_else(|| invalid("proxy username requires a proxy"))?
            .username = (!user.is_empty()).then(|| user.clone())
    }
    let l = p.limits.get_or_insert_with(Default::default);
    l.version = Some(2);
    if let Some(v) = f.get("query-timeout") {
        l.query_timeout_ms = duration(v).ok_or_else(|| {
            invalid("query timeout must be whole milliseconds from 0ms to 2147483647ms")
        })?
    }
    if let Some(v) = f.get("max-rows") {
        l.max_rows = v.parse().map_err(|_| invalid("invalid maximum rows"))?
    }
    if let Some(v) = f.get("max-result-bytes") {
        l.max_result_bytes = v
            .parse()
            .map_err(|_| invalid("invalid maximum result bytes"))?
    }
    Ok(())
}
