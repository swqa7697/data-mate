//! Installation paths and passive access to nonsecret connection profiles.

mod database;
mod files;
mod installation;
pub use installation::{CANCELLED, Cleanup, Installation, Lifecycle, PENDING, ReadLease};
pub use managed::MISSING as FILE_MISSING;
mod managed;
mod output;
mod profiles;
mod publication;
pub use database::{MISSING, Reader};
pub use publication::{COMMIT, Ciphertext, INTERRUPTED, KeysetMetadata, REVISION, WriteLease};

pub use files::{Identity, Root};
pub use output::{CredentialPresence, display_name, quoted};
pub use profiles::go_json;

pub fn valid_uuid(id: &str) -> bool {
    profiles::uuid(id) && !id.bytes().any(|b| b.is_ascii_uppercase())
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}
pub use profiles::{Connection, Limits, Profile, Proxy, Snapshot, Ssh, Tls, Transport};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Error {
    pub code: u8,
    pub message: &'static str,
}

impl Error {
    const fn invalid(message: &'static str) -> Self {
        Self { code: 2, message }
    }
    const fn failure(message: &'static str) -> Self {
        Self { code: 1, message }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message)
    }
}
impl std::error::Error for Error {}

/// Capacity for six client records, each with absolute configuration and executable paths.
pub const REGISTRATIONS_LIMIT: usize = 128 << 10;

pub const OWNERSHIP: Error = Error::failure("installation ownership or file safety check failed");
pub const STALE: Error = Error::failure("installation changed; reopen before retrying");
const STATE: Error = Error::invalid("invalid SQLite installation state");
const INVALID_PROFILE: Error =
    Error::invalid("invalid or missing profile configuration; existing files were preserved");
