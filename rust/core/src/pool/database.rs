//! Database sessions on the service registry.
use super::{DatabaseError, Operation, Physical, Registry, diagnostic::Trace, registry::Result};
use data_mate_relational::session::Connection;

use serde_json::Value;

use std::{cell::RefCell, sync::Arc, time::Duration};

pub enum DatabaseConnection {
    Relational(Box<Connection>),
    Document(Box<data_mate_document_drivers::Connection>),
}
impl Physical for DatabaseConnection {
    fn reusable(&self) -> bool {
        match self {
            Self::Relational(c) => c.reusable(),
            Self::Document(c) => c.reusable(),
        }
    }
    fn authorize(&mut self) -> Result<()> {
        match self {
            Self::Relational(c) => c.authorize().map_err(str::to_owned),
            Self::Document(c) => c.authorize().map_err(str::to_owned),
        }
    }
    fn interrupt(&self) -> Arc<dyn Fn() + Send + Sync> {
        match self {
            Self::Document(c) => {
                let cancel = c.cancellation();
                Arc::new(move || cancel.cancel())
            }
            Self::Relational(c) => {
                let cancel = c.cancellation();
                Arc::new(move || cancel.cancel())
            }
        }
    }
}

impl Registry<DatabaseConnection> {
    pub fn execute_json(
        &self,
        profile: &Value,
        secrets: &Value,
        hosts: &[u8],
        revision: &str,
        tool: &str,
        args: &Value,
    ) -> Result<Vec<u8>> {
        self.execute_controlled(
            &Operation::default(),
            profile,
            secrets,
            hosts,
            revision,
            tool,
            args,
        )
        .map_err(|e| e.failure.code)
    }
    #[allow(clippy::too_many_arguments)]
    pub fn execute_controlled(
        &self,
        op: &Operation,
        profile: &Value,
        secrets: &Value,
        hosts: &[u8],
        revision: &str,
        tool: &str,
        args: &Value,
    ) -> std::result::Result<Vec<u8>, DatabaseError> {
        let trace = RefCell::new(Trace::default());
        let timeout = profile["limits"]["query_timeout_ms"]
            .as_u64()
            .filter(|n| *n != 0)
            .map(std::time::Duration::from_millis);
        let output = op.timed(timeout, || {
            if tool == "test" {
                self.isolated()?
                    .execute_pooled(op, profile, secrets, hosts, revision, tool, args, &trace)
            } else {
                self.execute_pooled(op, profile, secrets, hosts, revision, tool, args, &trace)
            }
        });
        let mut trace = trace.into_inner();
        match output {
            Ok(_) if tool == "test" => Ok(trace.readiness(profile)),
            Ok(bytes) => Ok(bytes),
            Err(code) => Err(trace.error(code, profile["driver"].as_str().unwrap_or(""))),
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn execute_pooled(
        &self,
        op: &Operation,
        profile: &Value,
        secrets: &Value,
        hosts: &[u8],
        revision: &str,
        tool: &str,
        args: &Value,
        trace: &RefCell<Trace>,
    ) -> Result<Vec<u8>> {
        let id = profile["id"].as_str().ok_or("CONFIG_INVALID")?;
        let public = serde_json::to_vec(profile).map_err(|_| "CONFIG_INVALID")?;
        let private = serde_json::to_vec(secrets).map_err(|_| "CONFIG_INVALID")?;
        let fingerprint = self.key.digest(
            b"profile fingerprint",
            &[&public, &private, hosts, revision.as_bytes()],
        );
        let cursor_id = self.key.digest(b"cursor registry", &[]);
        let mut bound = profile.clone();
        let epoch = self.epoch();
        bound["_registry"] = cursor_id
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
            .into();
        let document = matches!(profile["driver"].as_str(), Some("mongodb" | "redis"));
        if document {
            data_mate_document_drivers::validate_bound(&bound, revision, epoch, tool, args)?;
        } else {
            bound["_revision"] = revision.into();
            bound["_epoch"] = epoch.into();
            data_mate_relational::validate(&bound, tool, args)?;
        }
        trace.borrow_mut().passed = 1;
        self.with_connection(
            op,
            id,
            fingerprint,
            document,
            || {
                let mut setup_watch = None;
                let mut observe = |socket: data_mate_transport::Interrupt| {
                    setup_watch = Some(
                        op.watch(move || socket.cancel())
                            .map_err(|_| data_mate_transport::Error::Connection)?,
                    );
                    Ok(())
                };
                let timeout = bound["limits"]["query_timeout_ms"]
                    .as_u64()
                    .filter(|n| *n != 0)
                    .unwrap_or(10000)
                    .min(10000);
                if document {
                    let c = data_mate_document_drivers::Connection::open_observed(
                        &bound,
                        secrets,
                        hosts,
                        Duration::from_millis(timeout),
                        &mut observe,
                        |stage, version| {
                            let mut trace = trace.borrow_mut();
                            trace.passed = match stage {
                                "dial" => 1,
                                "authentication" => 2,
                                "version" => 3,
                                "read_only" => 4,
                                _ => trace.passed,
                            };
                            if version != 0 {
                                trace.version = version;
                            }
                        },
                    )?;
                    return Ok(DatabaseConnection::Document(Box::new(c)));
                }
                let mut progress = data_mate_relational::session::Progress::default();
                let c = Connection::open_observed(
                    &bound,
                    secrets,
                    hosts,
                    true,
                    &mut progress,
                    Duration::from_millis(timeout),
                    &mut observe,
                );
                let mut trace = trace.borrow_mut();
                trace.passed = 1 + progress.stage.min(3) as usize;
                trace.version = progress.version;
                trace.flavor = progress.flavor;
                Ok(DatabaseConnection::Relational(Box::new(c?)))
            },
            |session| match session {
                DatabaseConnection::Document(c) => {
                    c.bind_cursor(revision, self.epoch());
                    c.run_json(tool, args).map_err(str::to_owned)
                }
                DatabaseConnection::Relational(c) => {
                    c.epoch(self.epoch());
                    let result = c.run_json(tool, args);
                    let mut t = trace.borrow_mut();
                    (t.errno, t.state) = c.diagnostic();
                    result.map_err(str::to_owned)
                }
            },
        )
    }
}
