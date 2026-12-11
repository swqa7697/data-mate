//! Read-only sessions for MySQL and MariaDB.
pub(crate) mod catalog;
mod query;
mod wire;

use crate::mysql_guard::{self, audit_grant};
use data_mate_transport::Route;
use mysql_common::value::Value as Cell;
use serde_json::{Value, json};
use wire::{SETUP, Wire};
type Result<T> = std::result::Result<T, &'static str>;
const BAD: &str = "QUERY_FAILED";
const INVALID: &str = "INVALID_ARGUMENT";
const DENIED: &str = "READ_ONLY_VIOLATION";
const UNSUPPORTED: &str = "QUERY_UNSUPPORTED";

fn strval(v: &Cell) -> Result<Option<String>> {
    match v {
        Cell::NULL => Ok(None),
        Cell::Bytes(b) => std::str::from_utf8(b)
            .map(|s| Some(s.to_owned()))
            .map_err(|_| BAD),
        Cell::Int(n) => Ok(Some(n.to_string())),
        Cell::UInt(n) => Ok(Some(n.to_string())),
        _ => Err(BAD),
    }
}
fn ident(s: &str) -> String {
    format!("`{}`", s.replace('`', "``"))
}
pub struct Connection {
    db: Wire,
    profile: Value,
    maria: bool,
    version: u32,
    id: u64,
    account: String,
    reusable: bool,
}
impl Connection {
    pub fn open(route: Route, p: &Value, secrets: &Value) -> Result<Self> {
        let mut c = Self::connect(route, p, secrets, &mut crate::session::Progress::default())?;
        c.authorize()?;
        Ok(c)
    }
    pub(crate) fn connect(
        route: Route,
        p: &Value,
        secrets: &Value,
        progress: &mut crate::session::Progress,
    ) -> Result<Self> {
        let maria = match p["driver"].as_str() {
            Some("mysql") => false,
            Some("mariadb") => true,
            _ => return Err(INVALID),
        };
        let user = p["connection"]["username"].as_str().ok_or(INVALID)?;
        if p["connection"]["database"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
            || user.chars().count() > if maria { 80 } else { 32 }
        {
            return Err("CONFIG_INVALID");
        }
        let db = Wire::login(
            route,
            p,
            secrets["password"].as_str().unwrap_or(""),
            progress,
        )?;
        progress.stage = 2;
        let mut c = Self {
            db,
            profile: p.clone(),
            maria,
            version: 0,
            id: 0,
            account: String::new(),
            reusable: false,
        };
        let rows = c.rows("SELECT @@version, CONNECTION_ID()", None, 1)?;
        let [row] = rows.as_slice() else {
            return Err(BAD);
        };
        c.id = row
            .get(1)
            .and_then(Option::as_deref)
            .and_then(|s| s.parse().ok())
            .filter(|n| *n != 0)
            .ok_or(BAD)?;
        let name = row.first().and_then(Option::as_deref).ok_or(BAD)?;
        let version = regex::Regex::new(r"^(?:5\.5\.5-)?(\d{1,3})\.(\d{1,3})\.(\d{1,3})")
            .unwrap()
            .captures(name)
            .ok_or(UNSUPPORTED)?;
        for i in 1..=3 {
            let n = version[i].parse::<u32>().map_err(|_| UNSUPPORTED)?;
            if n > 99 {
                return Err(UNSUPPORTED);
            }
            c.version = c.version * 100 + n;
        }
        progress.version = c.version;
        progress.flavor = if name.to_ascii_lowercase().contains("mariadb") {
            2
        } else {
            1
        };
        if name.to_ascii_lowercase().contains("mariadb") != maria
            || c.version < if maria { 101100 } else { 80400 }
        {
            return Err(UNSUPPORTED);
        }
        progress.stage = 3;
        c.reusable = true;
        Ok(c)
    }
    fn rows(
        &mut self,
        q: &str,
        params: Option<&[Cell]>,
        limit: usize,
    ) -> Result<Vec<Vec<Option<String>>>> {
        let mut rows = Vec::new();
        self.db.query(q, params, |_, r| {
            if let Some(r) = r {
                if rows.len() == limit {
                    return Err("RESOURCE_LIMIT");
                }
                rows.push(r.iter().map(strval).collect::<Result<Vec<_>>>()?);
            }
            Ok(true)
        })?;
        Ok(rows)
    }
    fn begin(&mut self) -> Result<()> {
        self.db.budget = SETUP;
        self.reusable = false;
        let mode = if self.maria {
            "STRICT_TRANS_TABLES,ERROR_FOR_DIVISION_BY_ZERO,NO_AUTO_CREATE_USER,NO_ENGINE_SUBSTITUTION"
        } else {
            "ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION"
        };
        let prefix = if self.maria && self.version < 110100 {
            "tx"
        } else {
            "transaction"
        };
        let ms = self.profile["limits"]["query_timeout_ms"]
            .as_u64()
            .unwrap_or(0);
        let timeout = match (ms, self.maria) {
            (0, _) => String::new(),
            (_, false) => format!(",max_execution_time={ms}"),
            (_, true) => format!(",max_statement_time={}.{:03}", ms / 1000, ms % 1000),
        };
        self.db.exec(&format!("SET SESSION sql_mode='{mode}',character_set_client='utf8mb4',character_set_connection='utf8mb4',character_set_results='utf8mb4',time_zone='+00:00',sql_select_limit=18446744073709551615{timeout},{prefix}_isolation='READ-COMMITTED',{prefix}_read_only=1"))?;
        self.db.exec("START TRANSACTION READ ONLY")?;
        let rows=self.rows(&format!("SELECT @@session.sql_mode,@@session.character_set_client,@@session.character_set_connection,@@session.character_set_results,@@session.{prefix}_read_only,CURRENT_USER()"),None,1)?;
        let [r] = rows.as_slice() else {
            return Err(BAD);
        };
        let [
            Some(actual),
            Some(a),
            Some(b),
            Some(c),
            Some(ro),
            Some(account),
        ] = r.as_slice()
        else {
            return Err(BAD);
        };
        if sorted(actual) != sorted(mode) || [a, b, c].iter().any(|s| s.as_str() != "utf8mb4") {
            return Err(UNSUPPORTED);
        }
        if ro != "1" {
            return Err(DENIED);
        }
        if account.rsplit_once('@').map(|(u, _)| u)
            != self.profile["connection"]["username"].as_str()
        {
            return Err("PERMISSION_DENIED");
        }
        self.account = account.clone();
        Ok(())
    }
    fn grants(&mut self, sql: &str, left: &mut usize) -> Result<()> {
        let rows = self.rows(sql, None, *left).map_err(audit_error)?;
        *left -= rows.len();
        if rows.is_empty() && sql == "SHOW GRANTS" {
            return Err(DENIED);
        }
        for row in rows {
            let [Some(line)] = row.as_slice() else {
                return Err(DENIED);
            };
            audit_grant(line.as_bytes()).map_err(|_| DENIED)?;
        }
        Ok(())
    }
    pub(crate) fn authorize(&mut self) -> Result<()> {
        self.begin()?;
        self.audit()?;
        self.clean()
    }
    pub(crate) fn diagnostic(&self) -> (u16, [u8; 5]) {
        self.db.diagnostic
    }
    fn audit(&mut self) -> Result<()> {
        let mut left = 4096;
        self.grants("SHOW GRANTS", &mut left)?;
        let mut roles = Vec::new();
        if self.maria {
            let mut original = "NONE".to_owned();
            let role_sql = "SELECT GRANTEE,ROLE_NAME,IS_GRANTABLE,CURRENT_ROLE() FROM information_schema.APPLICABLE_ROLES";
            for r in self.rows(role_sql, None, 64).map_err(audit_error)? {
                let [Some(grantee), Some(role), Some(grant), active] = r.as_slice() else {
                    return Err(DENIED);
                };
                if grant == "YES" {
                    return Err(DENIED);
                }
                if let Some(active) = active {
                    original = ident(active)
                }
                if grantee == &self.account || grantee == "PUBLIC" {
                    let role = ident(role);
                    if !roles.contains(&role) {
                        roles.push(role)
                    }
                }
            }
            for role in &roles {
                self.db
                    .exec(&format!("SET ROLE {role}"))
                    .map_err(audit_error)?;
                self.grants("SHOW GRANTS FOR CURRENT_ROLE", &mut left)?;
            }
            if !roles.is_empty() {
                self.db
                    .exec(&format!("SET ROLE {original}"))
                    .map_err(audit_error)?;
            }
            self.grants("SHOW GRANTS FOR PUBLIC", &mut left)?;
        } else {
            let role_sql = "SELECT GRANTEE,GRANTEE_HOST,ROLE_NAME,ROLE_HOST,IS_GRANTABLE,IS_MANDATORY FROM information_schema.APPLICABLE_ROLES";
            for r in self.rows(role_sql, None, 64).map_err(audit_error)? {
                let [
                    Some(u),
                    Some(h),
                    Some(role),
                    Some(host),
                    Some(grant),
                    Some(mandatory),
                ] = r.as_slice()
                else {
                    return Err(DENIED);
                };
                if grant == "YES" {
                    return Err(DENIED);
                }
                if format!("{u}@{h}") == self.account || mandatory == "YES" {
                    let spec = format!("{}@{}", ident(role), ident(host));
                    if !roles.contains(&spec) {
                        roles.push(spec)
                    }
                }
            }
            if !roles.is_empty() {
                self.grants(
                    &format!("SHOW GRANTS FOR CURRENT_USER() USING {}", roles.join(",")),
                    &mut left,
                )?;
            }
        }
        Ok(())
    }
    fn clean(&mut self) -> Result<()> {
        self.db.budget = SETUP;
        self.db.exec("ROLLBACK")?;
        self.db.exec("DO RELEASE_ALL_LOCKS()")?;
        self.reusable = true;
        Ok(())
    }
    pub(crate) fn epoch(&mut self, n: u64) {
        self.profile["_epoch"] = n.into();
    }
    pub(crate) fn route(&self) -> &Route {
        &self.db.route
    }
    pub(crate) fn connection_id(&self) -> u64 {
        self.id
    }
    pub fn reusable(&self) -> bool {
        self.reusable
    }
    pub fn run(&mut self, tool: &str, args: &Value) -> Result<Value> {
        self.db.diagnostic = (0, [0; 5]);
        if !self.reusable {
            return Err("CONNECT_FAILED");
        }
        if tool == "test" {
            return Ok(json!({"stage":"read_only","server_version":self.version}));
        }
        if tool != "query" {
            self.begin()?;
            self.db.budget = usize::MAX;
            let out = catalog::execute(&mut self.db, &self.profile, self.version, tool, args)?;
            self.clean()?;
            return Ok(out);
        }
        let q = mysql_guard::check_statement(args["sql"].as_str().ok_or(INVALID)?).map_err(
            |e| match e {
                mysql_guard::Error::Invalid => INVALID,
                mysql_guard::Error::ReadOnly => DENIED,
                mysql_guard::Error::Unsupported => UNSUPPORTED,
                mysql_guard::Error::Resource => "RESOURCE_LIMIT",
            },
        )?;
        self.begin()?;
        self.db.budget = usize::MAX;
        let (out, done) = query::execute(&mut self.db, &self.profile, q, args)?;
        if done {
            self.clean()?
        }
        Ok(out)
    }
}
fn audit_error(e: &'static str) -> &'static str {
    match e {
        "QUERY_FAILED" | "PERMISSION_DENIED" | "INVALID_ARGUMENT" => DENIED,
        _ => e,
    }
}
fn sorted(s: &str) -> Vec<&str> {
    let mut v: Vec<_> = s.split(',').collect();
    v.sort_unstable();
    v
}

pub(crate) fn cancel(route: Route, profile: &Value, secrets: &Value, id: u64) -> Result<()> {
    let mut db = Wire::login(
        route,
        profile,
        secrets["password"].as_str().unwrap_or(""),
        &mut crate::session::Progress::default(),
    )?;
    db.exec(&format!("KILL QUERY {id}"))
}
