//! Safe diagnostics for service replies. Only SQLSTATE is copied from server errors.
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Debug, Clone, Serialize)]
pub struct Failure {
    pub code: String,
    pub message: String,
    pub retryable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sqlstate: Option<String>,
}
#[derive(Debug, Clone, Serialize)]
pub struct Stage {
    pub stage: &'static str,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Failure>,
}
#[derive(Debug, Serialize)]
pub struct DatabaseError {
    pub failure: Failure,
    pub stage: &'static str,
    pub stages: Vec<Stage>,
}

const STAGES: [&str; 5] = ["config", "dial", "authentication", "version", "read_only"];
#[derive(Default)]
pub(super) struct Trace {
    pub passed: usize,
    pub version: u32,
    pub flavor: u32,
    pub errno: u16,
    pub state: [u8; 5],
}
impl Trace {
    fn stages(&self) -> Vec<Stage> {
        STAGES
            .iter()
            .take(self.passed)
            .map(|s| Stage {
                stage: s,
                ok: true,
                error: None,
            })
            .collect()
    }
    pub fn error(&self, code: String, driver: &str) -> DatabaseError {
        let message = match code.as_str() {
            "CONNECT_FAILED" => "database connection failed; check endpoint, TLS and credentials",
            "CONFIG_INVALID" => "invalid database or transport configuration",
            "RESOURCE_LIMIT" => "database resource limit reached",
            "INVALID_ARGUMENT" if self.errno == 1046 => {
                "connections have no default database; name tables as database.table"
            }
            "INVALID_ARGUMENT" => "invalid database operation arguments",
            "PERMISSION_DENIED" => "database account lacks permission for this operation",
            "READ_ONLY_VIOLATION" => "database account or statement violates the read-only policy",
            "QUERY_TIMEOUT" => "database operation timed out",
            "QUERY_UNSUPPORTED" if self.flavor == 2 && driver == "mysql" => {
                "server flavor does not match; use driver mariadb"
            }
            "QUERY_UNSUPPORTED" if self.flavor == 1 && driver == "mariadb" => {
                "server flavor does not match; use driver mysql"
            }
            "QUERY_UNSUPPORTED" => "database operation is unsupported",
            "STALE_CURSOR" => "metadata cursor is invalid or stale",
            "CANCELLED" => "database operation was cancelled",
            "SERVICE_UNAVAILABLE" => "database driver is closed",
            _ => "database operation failed",
        };
        let sqlstate = self
            .state
            .iter()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            .then(|| String::from_utf8(self.state.to_vec()).unwrap());
        let retryable = matches!(
            code.as_str(),
            "CONNECT_FAILED" | "QUERY_TIMEOUT" | "SERVICE_UNAVAILABLE"
        );
        let failure = Failure {
            code,
            message: message.into(),
            retryable,
            sqlstate,
        };
        let stage = STAGES[self.passed.min(4)];
        let mut stages = self.stages();
        stages.push(Stage {
            stage,
            ok: false,
            error: Some(failure.clone()),
        });
        DatabaseError {
            failure,
            stage,
            stages,
        }
    }
    pub fn readiness(&mut self, profile: &Value) -> Vec<u8> {
        self.passed = STAGES.len();
        serde_json::to_vec(&json!({
            "stage":"read_only","stages":self.stages(),"server_version":self.version,
            "tls":profile["transport"]["tls"]["mode"]=="verify-full"
        }))
        .expect("readiness contains only serializable fields")
    }
}
