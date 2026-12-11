//! Noninteractive login task. The recorded attempt protects publication after unlock.
use super::*;
use crate::management::{self, Passive};
use data_mate_core::{autostart::lifecycle::Failure, client::Build, service};
use std::{
    cell::RefCell,
    os::fd::BorrowedFd,
    time::{SystemTime, UNIX_EPOCH},
};

fn classify(e: &CliError) -> Failure {
    match e.message.as_str() {
        "credential store access denied" => Failure::Denied,
        m if m.starts_with("credential store is locked")
            || m.starts_with("keyring authentication requires terminal input") =>
        {
            Failure::Locked
        }
        m if m.starts_with("credential key is missing")
            || m.starts_with("secret service provider unavailable")
            || m.starts_with("CREDENTIAL_MISSING:")
            || matches!(
                m,
                "credential store unavailable" | "vault or usage record requires repair"
            ) =>
        {
            Failure::Credentials
        }
        m if m.starts_with("service unavailable") => Failure::Session,
        _ => Failure::Startup,
    }
}
fn ensure(
    root: &Root,
    build: &Build,
    lease: &data_mate_storage::Lifecycle<'_, '_>,
    fd: BorrowedFd<'_>,
) -> Result<(), service::Error> {
    if root
        .path
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .any(|c| matches!(*c, 0 | b'\r' | b'\n' | b'\t'))
    {
        return Err(service::Error::State);
    }
    root.preview().map_err(|_| service::Error::State)?;
    service::ensure_locked(root, build, lease, fd).map(|_| ())
}
pub(super) fn run(override_path: Option<&Path>, id: &str) -> Result<(), CliError> {
    if !data_mate_storage::valid_uuid(id) {
        return Err(CliError {
            code: 2,
            message: "invalid autostart installation identity".into(),
        });
    }
    let root = root(override_path)?;
    let exe = std::env::current_exe().map_err(|_| CliError {
        code: 1,
        message: "cannot locate executable".into(),
    })?;
    let build = Build::current(
        &exe,
        env!("DATA_MATE_BUILD_VERSION"),
        env!("DATA_MATE_BUILD_REVISION"),
    )
    .map_err(crate::service_client::public)?;
    let signals = crate::service_client::Signals::new()?;
    let timeout = Duration::from_secs(345);
    let deadline = (SystemTime::now() + timeout)
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let original = RefCell::new(None);
    let result = lifecycle::with_cancellation(Some(signals.fd()), timeout, |fd| {
        lifecycle::run(
            &root,
            id,
            Some(fd),
            deadline,
            |lease| {
                ensure(&root, &build, lease, fd).map_err(|e| {
                    let f = match &e {
                        service::Error::Owner(_) => Failure::Owner,
                        service::Error::Unavailable => Failure::Session,
                        _ => Failure::Startup,
                    };
                    *original.borrow_mut() = Some(CliError {
                        code: e.exit_code(),
                        message: e.to_string(),
                    });
                    Error::Failure(f)
                })
            },
            |attempt| {
                management::request_existing(&root,&exe,&json!({"operation":"enable","login_attempt":attempt}),&mut Passive,fd).map(|_|()).map_err(|e|{
                let f=classify(&e);
                *original.borrow_mut()=Some(if matches!(f,Failure::Locked){CliError{code:1,message:"MCP autostart requires an unlocked credential store. Run data-mate mcp start in a terminal.".into()}}else{e});
                Error::Failure(f)
            })
            },
        )
    });
    result.map_err(|e| {
        if matches!(e, Error::Failure(_)) {
            original.take().unwrap_or_else(|| failure(e))
        } else {
            failure(e)
        }
    })
}
