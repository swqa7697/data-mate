use crate::{Error, INVALID_PROFILE, STATE};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashSet;

pub(crate) const MAX_BYTES: usize = 1 << 20;

// Serde's derived struct visitors reject repeated and unknown fields. An
// optional member may be absent, but an explicit null is invalid in this store.
pub(crate) fn optional<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(d).map(Some)
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Connection {
    pub host: String,
    pub port: u16,
    #[serde(
        default,
        deserialize_with = "optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub database: Option<String>,
    pub username: String,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Tls {
    pub mode: String,
    #[serde(
        default,
        deserialize_with = "optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub ca_file: Option<String>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Ssh {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth: String,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Proxy {
    pub kind: String,
    pub host: String,
    pub port: u16,
    #[serde(
        default,
        deserialize_with = "optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub username: Option<String>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Transport {
    pub tls: Tls,
    #[serde(
        default,
        deserialize_with = "optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub ssh: Option<Ssh>,
    #[serde(
        default,
        deserialize_with = "optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub proxy: Option<Proxy>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    #[serde(deserialize_with = "optional")]
    pub version: Option<u8>,
    pub query_timeout_ms: i32,
    pub max_rows: i64,
    pub max_result_bytes: i64,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            version: None,
            query_timeout_ms: 0,
            max_rows: 50000,
            max_result_bytes: 0,
        }
    }
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub id: String,
    pub alias: String,
    pub driver: String,
    pub connection: Connection,
    #[serde(
        default,
        deserialize_with = "optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub credential_ref: Option<String>,
    pub transport: Transport,
    #[serde(
        default,
        deserialize_with = "optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub limits: Option<Limits>,
}
pub(crate) fn uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}
fn text(s: &str) -> bool {
    !s.is_empty() && !s.contains('\0')
}
fn database(driver: &str, name: Option<&str>) -> bool {
    match (driver, name) {
        ("postgres", Some(s)) => text(s),
        ("redis", Some(s)) => s
            .parse::<u32>()
            .is_ok_and(|n| n <= i32::MAX as u32 && n.to_string() == s),
        ("mongodb", Some(s)) => {
            text(s) && s.len() <= 63 && !s.contains(['/', '\\', '.', ' ', '"', '$'])
        }
        ("mysql" | "mariadb", None) => true,
        _ => false,
    }
}
impl Profile {
    pub fn validate_database(&self) -> Result<(), Error> {
        if database(&self.driver, self.connection.database.as_deref()) {
            return Ok(());
        }
        match self.driver.as_str() {
            "redis" => Err(Error::invalid(
                "database index for Redis must be a decimal integer from 0 to 2147483647 without leading zeros",
            )),
            "mongodb" => Err(Error::invalid(
                r#"database name for MongoDB must be 1 to 63 bytes of UTF-8 without /, \, ., spaces, ", $ or NUL"#,
            )),
            _ => Ok(()),
        }
    }

    fn normalize(&mut self) -> Result<(), Error> {
        let c = &self.connection;
        let t = &self.transport;
        let valid_alias =
            self.alias
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_lowercase)
                && self.alias.len() <= 63
                && self.alias.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-'
                });
        if !uuid(&self.id)
            || !valid_alias
            || !text(&c.host)
            || c.port == 0
            || !text(&c.username)
            || !database(&self.driver, c.database.as_deref())
            || self.credential_ref.as_ref().is_some_and(|s| !uuid(s))
        {
            return Err(INVALID_PROFILE);
        }
        match t.tls.mode.as_str() {
            "disabled" if t.tls.ca_file.is_none() => (),
            "verify-full"
                if t.tls
                    .ca_file
                    .as_ref()
                    .is_none_or(|s| s.starts_with('/') && text(s)) => {}
            _ => return Err(INVALID_PROFILE),
        }
        if t.ssh.is_some() && t.proxy.is_some()
            || t.ssh.as_ref().is_some_and(|s| {
                !text(&s.host)
                    || !text(&s.user)
                    || s.port == 0
                    || !matches!(s.auth.as_str(), "key" | "password")
            })
            || t.proxy.as_ref().is_some_and(|p| {
                !text(&p.host)
                    || p.port == 0
                    || p.kind != "socks5"
                    || p.username.as_ref().is_some_and(|s| !text(s))
            })
        {
            return Err(INVALID_PROFILE);
        }
        let limits = self.limits.get_or_insert_with(Limits::default);
        if limits.query_timeout_ms < 0
            || limits.max_result_bytes < 0
            || limits.max_rows < 1
            || limits.version.is_some_and(|v| v != 2)
        {
            return Err(STATE);
        }
        if limits.version.is_none() {
            *limits = Limits {
                version: Some(2),
                ..Default::default()
            }
        }
        self.id.make_ascii_lowercase();
        if let Some(r) = &mut self.credential_ref {
            r.make_ascii_lowercase()
        }
        Ok(())
    }
}

pub struct Snapshot {
    pub connections: Vec<Profile>,
    pub revision: String,
}

pub fn go_json<T: Serialize>(value: &T) -> Result<String, Error> {
    Ok(serde_json::to_string(value)
        .map_err(|_| STATE)?
        .replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029"))
}
impl Snapshot {
    pub fn new(mut connections: Vec<Profile>, generation: i64) -> Result<Self, Error> {
        if connections.len() > 128 {
            return Err(INVALID_PROFILE);
        }
        let mut ids = HashSet::new();
        let mut aliases = HashSet::new();
        let mut refs = HashSet::new();
        for p in &mut connections {
            p.normalize()?;
            if !ids.insert(p.id.clone())
                || !aliases.insert(p.alias.clone())
                || p.credential_ref
                    .as_ref()
                    .is_some_and(|r| !refs.insert(r.clone()))
            {
                return Err(INVALID_PROFILE);
            }
        }
        connections.sort_by(|a, b| a.id.cmp(&b.id));
        #[derive(Serialize)]
        struct Document<'a> {
            version: u8,
            connections: &'a [Profile],
        }
        let canonical = go_json(&Document {
            version: 1,
            connections: &connections,
        })?;
        if canonical.len() > MAX_BYTES {
            return Err(INVALID_PROFILE);
        }
        let revision = format!(
            "{}:{generation}",
            crate::files::digest(canonical.as_bytes())
        );
        connections.sort_by(|a, b| a.alias.cmp(&b.alias));
        Ok(Self {
            connections,
            revision,
        })
    }
    pub fn requires_credential_presence(&self) -> bool {
        self.connections.iter().any(|p| p.credential_ref.is_some())
    }
}
