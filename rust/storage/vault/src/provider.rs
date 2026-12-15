//! Synchronous, cancellable OS keyset access for management operations.
use std::os::fd::{AsRawFd, BorrowedFd};
use zeroize::Zeroizing;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
#[repr(i32)]
pub enum Error {
    Missing = 1,
    Denied = 2,
    Locked = 3,
    Unavailable = 5,
    ProviderUnavailable = 6,
    Password = 7,
    Terminal = 8,
    UserBus = 9,
    Unsupported = 10,
    ProviderChanged = 11,
    Cancelled = 12,
    Timeout = 13,
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self{
            Self::Missing=>"credential key is missing; restore the original keyring or repair the installation",
            Self::Denied=>"credential store access denied",
            Self::Locked=>"credential store is locked; rerun with terminal input and stderr or unlock the provider using its native interface",
            Self::Unavailable=>"credential store unavailable",
            Self::ProviderUnavailable=>"secret service provider unavailable; ensure a credential provider is installed and available in your user session",
            Self::Password=>"incorrect keyring password",
            Self::Terminal=>"keyring authentication requires terminal input and stderr; rerun this command in a terminal (over SSH, allocate a TTY)",
            Self::UserBus=>"user D-Bus is unavailable; connect through a login session with a running user bus",
            Self::Unsupported=>"credential provider does not support terminal keyring setup or unlocking; unlock it using its native interface",
            Self::ProviderChanged=>"credential provider changed during authentication; retry the command",
            Self::Cancelled=>"context canceled",
            Self::Timeout=>"context deadline exceeded",
        })
    }
}
impl std::error::Error for Error {}
pub type Key = Zeroizing<Vec<u8>>;
pub type Result<T> = std::result::Result<T, Error>;
pub enum Operation<'a> {
    Load,
    CreateIfAbsent(&'a [u8]),
    Delete,
    PrepareDelete,
}

/// The caller owns the cancellation descriptor. Readability, including EOF, cancels the request.
pub struct Native<'a> {
    pub interactive: bool,
    pub cancel: BorrowedFd<'a>,
    pub challenge: &'a (dyn Fn(bool, u8) -> Result<Key> + Sync),
}
pub trait Provider {
    fn access(&self, account: &str, op: Operation<'_>) -> Result<Key>;
}

pub(crate) fn poll(cancel: Option<BorrowedFd<'_>>, millis: i32) -> Result<()> {
    let mut fd = libc::pollfd {
        fd: cancel.map_or(-1, |f| f.as_raw_fd()),
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        let n = unsafe { libc::poll(&mut fd, 1, millis) };
        if n == 0 {
            return Ok(());
        }
        if n > 0 {
            return Err(Error::Cancelled);
        }
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return Err(Error::Unavailable);
        }
    }
}

#[cfg(target_os = "macos")]
impl Provider for Native<'_> {
    fn access(&self, account: &str, op: Operation<'_>) -> Result<Key> {
        use crate::keychain::{Error as MacError, Keychain};
        use std::{
            sync::{
                atomic::{AtomicBool, Ordering},
                mpsc,
            },
            time::{Duration, Instant},
        };
        static BUSY: AtomicBool = AtomicBool::new(false);
        struct Gate;
        impl Drop for Gate {
            fn drop(&mut self) {
                BUSY.store(false, Ordering::Release)
            }
        }
        let deadline = Instant::now() + Duration::from_secs(300);
        while BUSY
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            poll(Some(self.cancel), 5)?;
            if Instant::now() >= deadline {
                return Err(Error::Timeout);
            }
        }
        let gate = Gate;
        poll(Some(self.cancel), 0)?;
        let keychain = Keychain {
            interactive: self.interactive,
        };
        let account = account.to_owned();
        let (op, bytes) = match op {
            Operation::Load => (0, None),
            Operation::CreateIfAbsent(key) => (1, Some(Zeroizing::new(key.to_vec()))),
            Operation::Delete => (2, None),
            Operation::PrepareDelete => (3, None),
        };
        let (tx, rx) = mpsc::sync_channel(1);
        // Keychain UI cannot be interrupted. Keep at most one OS call active.
        std::thread::Builder::new()
            .spawn(move || {
                let _guard = gate;
                let r = match op {
                    0 => keychain.load(&account),
                    1 => keychain.create_if_absent(
                        &account,
                        bytes.as_deref().map(Vec::as_slice).unwrap_or_default(),
                    ),
                    2 => keychain.delete(&account).map(|_| Zeroizing::new(vec![])),
                    _ => Ok(Zeroizing::new(vec![])),
                }
                .map_err(|e| match e {
                    MacError::Missing => Error::Missing,
                    MacError::Denied => Error::Denied,
                    MacError::Locked => Error::Locked,
                    MacError::Unavailable => Error::Unavailable,
                });
                let _ = tx.send(r);
            })
            .map_err(|_| Error::Unavailable)?;
        loop {
            poll(Some(self.cancel), 0)?;
            if Instant::now() >= deadline {
                return Err(Error::Timeout);
            }
            match rx.recv_timeout(Duration::from_millis(10)) {
                Ok(r) => return r,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(Error::Unavailable),
                Err(mpsc::RecvTimeoutError::Timeout) => (),
            }
        }
    }
}

#[cfg(target_os = "linux")]
impl Provider for Native<'_> {
    fn access(&self, account: &str, op: Operation<'_>) -> Result<Key> {
        use crate::secret_service as bus;
        fn convert(e: bus::Error) -> Error {
            match e {
                bus::Error::Missing => Error::Missing,
                bus::Error::Denied => Error::Denied,
                bus::Error::Locked => Error::Locked,
                bus::Error::Unavailable => Error::Unavailable,
                bus::Error::Password => Error::Password,
                bus::Error::Terminal => Error::Terminal,
                bus::Error::UserBus => Error::UserBus,
                bus::Error::Unsupported => Error::Unsupported,
                bus::Error::ProviderChanged => Error::ProviderChanged,
                bus::Error::ProviderUnavailable => Error::ProviderUnavailable,
                bus::Error::Cancelled => Error::Cancelled,
                bus::Error::Timeout => Error::Timeout,
            }
        }
        let operation = match op {
            Operation::Load => bus::Operation::Load,
            Operation::CreateIfAbsent(k) => bus::Operation::CreateIfAbsent(k),
            Operation::Delete => bus::Operation::Delete,
            Operation::PrepareDelete => bus::Operation::PrepareDelete,
        };
        // The service may already use a Tokio runtime. Keep synchronous callers
        // independent of that runtime while the bus future observes cancellation.
        std::thread::scope(|scope| {
            scope
                .spawn(move || {
                    let prompt = |create, attempt| {
                        (self.challenge)(create, attempt).map_err(|e| match e {
                            Error::Password => bus::Error::Password,
                            Error::Terminal => bus::Error::Terminal,
                            Error::Cancelled => bus::Error::Cancelled,
                            Error::Timeout => bus::Error::Timeout,
                            _ => bus::Error::Unavailable,
                        })
                    };
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .map_err(|_| Error::Unavailable)?;
                    runtime
                        .block_on(bus::access(
                            bus::Request {
                                account,
                                interactive: self.interactive,
                                operation,
                                password: &prompt,
                            },
                            self.cancel,
                        ))
                        .map_err(convert)
                })
                .join()
                .map_err(|_| Error::Unavailable)?
        })
    }
}
