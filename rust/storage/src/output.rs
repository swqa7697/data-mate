use crate::profiles::go_json;
use crate::{Connection, Error, Profile, Snapshot};
use serde::Serialize;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, BufWriter, Write as _};
use std::path::Path;
use unicode_properties::{GeneralCategoryGroup, UnicodeGeneralCategory};

#[derive(Default)]
pub struct CredentialPresence {
    pub password: bool,
    pub ssh_password: bool,
    pub ssh_key_passphrase: bool,
    pub proxy_password: bool,
}
const HEADER: &str = "alias,driver,host,port,database,username,tls,tls_ca,ssh_host,ssh_port,ssh_user,ssh_auth,proxy,proxy_user,query_timeout,max_rows,max_result_bytes,password,ssh_key_file,ssh_password,ssh_key_passphrase,proxy_password\n";

pub fn quoted(s: &str) -> String {
    escape_name(s, true)
}
pub fn display_name(s: &str) -> String {
    escape_name(s, false)
}
fn escape_name(s: &str, quoted: bool) -> String {
    let mut out = String::new();
    if quoted {
        out.push('"');
    }
    for c in s.chars() {
        match c {
            '\\' if quoted => out.push_str("\\\\"),
            '"' if quoted => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x07' => out.push_str("\\a"),
            '\x08' => out.push_str("\\b"),
            '\x0b' => out.push_str("\\v"),
            '\x0c' => out.push_str("\\f"),
            c if c.is_ascii_control() => {
                let _ = write!(out, "\\x{:02x}", c as u32);
            }
            ' ' => out.push(c),
            c if matches!(
                c.general_category_group(),
                GeneralCategoryGroup::Other | GeneralCategoryGroup::Separator
            ) =>
            {
                if u32::from(c) <= 0xffff {
                    let _ = write!(out, "\\u{:04x}", c as u32);
                } else {
                    let _ = write!(out, "\\U{:08x}", c as u32);
                }
            }
            _ => out.push(c),
        }
    }
    if quoted {
        out.push('"');
    }
    out
}
impl Snapshot {
    pub fn list(&self, json: bool) -> Result<String, Error> {
        if json {
            #[derive(Serialize)]
            struct Entry<'a> {
                alias: &'a str,
                driver: &'a str,
                connection: &'a Connection,
            }
            #[derive(Serialize)]
            struct List<'a> {
                version: u8,
                connections: Vec<Entry<'a>>,
            }
            let connections = self
                .connections
                .iter()
                .map(|p| Entry {
                    alias: &p.alias,
                    driver: &p.driver,
                    connection: &p.connection,
                })
                .collect();
            return Ok(go_json(&List {
                version: 1,
                connections,
            })? + "\n");
        }
        if self.connections.is_empty() {
            return Ok(String::from("No saved connections.\n"));
        }
        let mut out = String::new();
        for p in &self.connections {
            let _ = write!(
                out,
                "{}  {}  {}:{}",
                p.alias,
                p.driver,
                quoted(&p.connection.host),
                p.connection.port
            );
            if let Some(db) = &p.connection.database {
                let name = if p.driver == "mongodb" {
                    "auth_database"
                } else {
                    "database"
                };
                let _ = write!(out, "  {name}={}", quoted(db));
            }
            out.push('\n');
        }
        Ok(out)
    }
    pub fn export(
        &self,
        path: &Path,
        replace: bool,
        presence: &HashMap<String, CredentialPresence>,
    ) -> Result<String, Error> {
        let existing = match fs::symlink_metadata(path) {
            Ok(m) if m.is_dir() => return Err(Error::invalid("export path is a directory")),
            Ok(_) if !replace => {
                return Err(Error::invalid(
                    "export file exists; pass --yes to replace it",
                ));
            }
            Ok(_) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(_) => return Err(Error::invalid("cannot access export path")),
        };
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut file = tempfile::Builder::new()
            .prefix(".data-mate-export-")
            .tempfile_in(parent)
            .map_err(|_| Error::invalid("cannot create export file"))?;
        let write_error = Error::failure("cannot write export file");
        self.write_csv(file.as_file_mut(), presence)
            .and_then(|()| file.as_file().sync_all())
            .map_err(|_| write_error)?;
        if existing {
            file.persist(path).map_err(|_| write_error)?;
        } else {
            file.persist_noclobber(path).map_err(|e| {
                if e.error.kind() == std::io::ErrorKind::AlreadyExists {
                    Error::invalid("export file exists; pass --yes to replace it")
                } else {
                    Error::invalid("cannot create export file")
                }
            })?;
        }
        let n = self.connections.len();
        Ok(format!(
            "Exported {n} {}.\n",
            if n == 1 { "connection" } else { "connections" }
        ))
    }
    fn write_csv(
        &self,
        file: &mut fs::File,
        presence: &HashMap<String, CredentialPresence>,
    ) -> io::Result<()> {
        let mut writer = BufWriter::new(file);
        writer.write_all(HEADER.as_bytes())?;
        let mut row = String::new();
        for profile in &self.connections {
            row.clear();
            append_csv(&mut row, profile, presence.get(&profile.id));
            writer.write_all(row.as_bytes())?;
        }
        writer.flush()
    }
}
fn append_csv(out: &mut String, p: &Profile, presence: Option<&CredentialPresence>) {
    let default_presence = CredentialPresence::default();
    let set = if p.credential_ref.is_none() {
        Some(&default_presence)
    } else {
        presence
    };
    let limits = p.limits.clone().unwrap_or_default();
    let ssh = p.transport.ssh.as_ref();
    let proxy = p.transport.proxy.as_ref();
    let proxy_url = proxy
        .map(|s| {
            if s.host.contains(':') {
                format!("socks5://[{}]:{}", s.host, s.port)
            } else {
                format!("socks5://{}:{}", s.host, s.port)
            }
        })
        .unwrap_or_default();
    let mut record = vec![
        p.alias.clone(),
        p.driver.clone(),
        p.connection.host.clone(),
        p.connection.port.to_string(),
        p.connection.database.clone().unwrap_or_default(),
        p.connection.username.clone(),
        (p.transport.tls.mode == "verify-full").to_string(),
        p.transport.tls.ca_file.clone().unwrap_or_default(),
        ssh.map(|s| s.host.clone()).unwrap_or_default(),
        ssh.map(|s| s.port.to_string()).unwrap_or_default(),
        ssh.map(|s| s.user.clone()).unwrap_or_default(),
        ssh.map(|s| s.auth.clone()).unwrap_or_default(),
        proxy_url,
        proxy.and_then(|p| p.username.clone()).unwrap_or_default(),
        format!("{}ms", limits.query_timeout_ms),
        limits.max_rows.to_string(),
        limits.max_result_bytes.to_string(),
    ];
    for unset in [
        set.is_some_and(|s| !s.password),
        false,
        ssh.is_some_and(|s| s.auth == "password") && set.is_some_and(|s| !s.ssh_password),
        ssh.is_some_and(|s| s.auth == "key") && set.is_some_and(|s| !s.ssh_key_passphrase),
        proxy.is_some_and(|p| p.username.is_some()) && set.is_some_and(|s| !s.proxy_password),
    ] {
        record.push(if unset { "<none>" } else { "" }.into())
    }
    for (i, field) in record.into_iter().enumerate() {
        if i > 0 {
            out.push(',')
        }
        if field == "\\."
            || field.contains([',', '"', '\r', '\n'])
            || field.chars().next().is_some_and(char::is_whitespace)
        {
            out.push('"');
            out.push_str(&field.replace('"', "\"\""));
            out.push('"');
        } else {
            out.push_str(&field)
        }
    }
    out.push('\n')
}
