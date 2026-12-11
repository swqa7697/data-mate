//! A PostgreSQL connection with read-only admission and execution.
pub(crate) mod catalog;
mod query;
mod wire;

use crate::postgres_guard;
use serde_json::{Value, json};
use wire::Session;
pub use wire::Stream;

pub(crate) type Result<T> = std::result::Result<T, &'static str>;
pub(crate) const CONNECT: &str = "CONNECT_FAILED";
pub(crate) const INVALID: &str = "INVALID_ARGUMENT";
pub(crate) const QUERY: &str = "QUERY_FAILED";
pub(crate) const RESOURCE: &str = "RESOURCE_LIMIT";
pub(crate) const UNSUPPORTED: &str = "QUERY_UNSUPPORTED";

fn sqls(params: &[&str]) -> Vec<Option<String>> {
    params.iter().map(|s| Some((*s).to_owned())).collect()
}

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value.get(key).and_then(Value::as_str).ok_or(INVALID)
}

pub struct Connection<S: Stream> {
    wire: Session<S>,
    profile: Value,
    version: u32,
    reusable: bool,
}

impl<S: Stream> Connection<S> {
    /// Authenticate the explicit stream and audit effective privileges before returning it.
    pub fn open(stream: S, profile: Value, secrets: &Value) -> Result<Self> {
        let mut session = Self::connect(
            stream,
            profile,
            secrets,
            &mut crate::session::Progress::default(),
        )?;
        session.authorize()?;
        Ok(session)
    }
    pub(crate) fn connect(
        stream: S,
        profile: Value,
        secrets: &Value,
        progress: &mut crate::session::Progress,
    ) -> Result<Self> {
        if profile["driver"] != "postgres" {
            return Err(INVALID);
        }
        let conn = &profile["connection"];
        let mut wire = Session::new(stream);
        wire.login(
            text(conn, "username")?,
            text(conn, "database")?,
            secrets["password"].as_str().unwrap_or(""),
            progress,
        )?;
        let mut session = Self {
            wire,
            profile,
            version: 0,
            reusable: false,
        };
        progress.stage = 2;
        session.begin_observed(progress)?;
        session.clean()?;
        Ok(session)
    }
    pub(crate) fn authorize(&mut self) -> Result<()> {
        self.begin()?;
        let audit = self.wire.single(include_str!("sql/account.sql"), &[])?;
        // Finish the audit transaction before reporting its result. This also
        // closes the statement portal when the account fails admission.
        let cleanup = self.clean();
        if audit.first().and_then(Option::as_deref) != Some("") {
            return Err("READ_ONLY_VIOLATION");
        }
        cleanup
    }
    pub(crate) fn diagnostic(&self) -> (u16, [u8; 5]) {
        (0, self.wire.sqlstate)
    }
    pub(crate) fn epoch(&mut self, n: u64) {
        self.profile["_epoch"] = n.into();
    }
    fn begin(&mut self) -> Result<()> {
        self.begin_observed(&mut crate::session::Progress::default())
    }
    fn begin_observed(&mut self, progress: &mut crate::session::Progress) -> Result<()> {
        self.reusable = false;
        self.wire
            .simple("BEGIN ISOLATION LEVEL READ COMMITTED READ ONLY")?;
        let timeout = self.profile["limits"]["query_timeout_ms"]
            .as_u64()
            .unwrap_or(0);
        if timeout > 0 {
            self.wire.single(
                "SELECT pg_catalog.set_config('statement_timeout',$1,true)",
                &[Some(timeout.to_string())],
            )?;
        }
        let expected = text(&self.profile["connection"], "username")?;
        let row=self.wire.single("SELECT current_setting('server_version_num')::int,current_user::text,session_user::text,current_setting('transaction_read_only')::boolean",&[])?;
        let [Some(version), Some(current), Some(session), Some(read_only)] = row.as_slice() else {
            return Err(CONNECT);
        };
        self.version = version.parse().map_err(|_| CONNECT)?;
        progress.version = self.version;
        if self.version < 160000 {
            return Err(UNSUPPORTED);
        }
        progress.stage = 3;
        if current != expected || session != expected {
            return Err("PERMISSION_DENIED");
        }
        if read_only != "t" {
            return Err("READ_ONLY_VIOLATION");
        }
        Ok(())
    }

    fn clean(&mut self) -> Result<()> {
        self.wire.simple("ROLLBACK")?;
        self.wire.simple("DISCARD ALL")?;
        self.reusable = true;
        Ok(())
    }

    pub(crate) fn backend_key(&self) -> Option<(i32, i32)> {
        self.wire.backend_key
    }
    pub(crate) fn route(&self) -> &S {
        &self.wire.stream
    }
    pub fn reusable(&self) -> bool {
        self.reusable
    }
    pub fn version(&self) -> u32 {
        self.version
    }

    /// Run one operation on an admitted connection. Discard the connection on early truncation or failure.
    pub fn run(&mut self, tool: &str, args: &Value) -> Result<Value> {
        let bytes = self.run_json(tool, args)?;
        serde_json::from_slice(&bytes).map_err(|_| QUERY)
    }

    /// Keep exact PostgreSQL JSON values, including duplicate members, in the response.
    pub fn run_json(&mut self, tool: &str, args: &Value) -> Result<Vec<u8>> {
        self.wire.sqlstate = [0; 5];
        if !self.reusable {
            return Err(CONNECT);
        }
        if tool == "test" {
            return serde_json::to_vec(&json!({"stage":"read_only","server_version":self.version}))
                .map_err(|_| QUERY);
        }
        if tool == "query" {
            postgres_guard::check(text(args, "sql")?).map_err(|e| match e {
                postgres_guard::Error::Invalid => INVALID,
                postgres_guard::Error::ReadOnly => "READ_ONLY_VIOLATION",
                postgres_guard::Error::Unqualified => UNSUPPORTED,
            })?;
        }
        self.begin()?;
        let cap = self.profile["limits"]["max_result_bytes"]
            .as_u64()
            .unwrap_or(0) as usize;
        let (out, complete) = if tool == "query" {
            query::execute(&mut self.wire, &self.profile, args, cap)?
        } else {
            (
                serde_json::to_vec(&catalog::execute(
                    &mut self.wire,
                    &self.profile,
                    tool,
                    args,
                    cap,
                )?)
                .map_err(|_| QUERY)?,
                true,
            )
        };
        if complete {
            self.clean()?;
        }
        Ok(out)
    }
}

/// Use a caller-selected, connected transport after PostgreSQL TLS negotiation.
pub fn execute_over(
    stream: impl Stream,
    profile: &Value,
    secrets: &Value,
    tool: &str,
    args: &Value,
) -> std::result::Result<Value, String> {
    Connection::open(stream, profile.clone(), secrets)?
        .run(tool, args)
        .map_err(str::to_owned)
}
