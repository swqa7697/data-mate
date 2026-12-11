//! One private frame exchange. Outstanding challenges are bound to a fresh request ID.
use base64::{Engine, engine::general_purpose::STANDARD};
use data_mate_vault::provider;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    io::{self, Read, Write},
    net::Shutdown,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd},
        unix::net::UnixStream,
    },
    sync::{Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
use zeroize::{Zeroize, Zeroizing};

pub(super) fn ready(fd: BorrowedFd<'_>) -> bool {
    wait(fd, None, Some(Duration::ZERO))
}
// Return true if the first descriptor or the deadline interrupted the wait.
fn wait(first: BorrowedFd<'_>, done: Option<BorrowedFd<'_>>, timeout: Option<Duration>) -> bool {
    let end = timeout.and_then(|d| Instant::now().checked_add(d));
    let mut fds = [
        libc::pollfd {
            fd: first.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: done.map_or(-1, |d| d.as_raw_fd()),
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    loop {
        let ms = end.map_or(-1, |t| {
            t.saturating_duration_since(Instant::now())
                .as_millis()
                .min(i32::MAX as u128) as i32
        });
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, ms) };
        if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        if done.is_none() && timeout == Some(Duration::ZERO) {
            return n != 0;
        }
        return n <= 0 || fds[0].revents != 0;
    }
}
fn read<T: DeserializeOwned>(mut socket: &UnixStream, limit: usize) -> io::Result<T> {
    let mut prefix = [0; 4];
    socket.read_exact(&mut prefix)?;
    let n = u32::from_be_bytes(prefix) as usize;
    if n == 0 || n > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut raw = Zeroizing::new(vec![0; n]);
    socket.read_exact(&mut raw)?;
    crate::json::validate(&raw, 64).map_err(|_| io::ErrorKind::InvalidData)?;
    Ok(serde_json::from_slice(&raw)?)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(Default)]
struct Answer {
    id: String,
    password: Option<String>,
    #[serde(default)]
    cancel: bool,
    #[serde(default)]
    invalid: bool,
}
impl Drop for Answer {
    fn drop(&mut self) {
        self.password.zeroize()
    }
}
type Pending = Option<(String, mpsc::Sender<provider::Result<provider::Key>>)>;
pub(super) struct Exchange<'a> {
    socket: &'a UnixStream,
    output: Mutex<()>,
    pending: Mutex<Pending>,
    count: Mutex<u8>,
    pub cancel: BorrowedFd<'a>,
}
impl Exchange<'_> {
    pub fn send(&self, value: &Value, full: bool) -> io::Result<()> {
        let raw = serde_json::to_vec(value)?;
        let n = u32::try_from(raw.len()).map_err(|_| io::ErrorKind::InvalidData)?;
        if !full && raw.len() > 8 << 20 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let _lock = self.output.lock().unwrap();
        self.socket
            .set_write_timeout((!full).then_some(Duration::from_secs(5)))?;
        let mut socket = self.socket;
        socket.write_all(&n.to_be_bytes())?;
        socket.write_all(&raw)
    }
    pub fn challenge(
        &self,
        create: bool,
        attempt: u8,
        cancel: BorrowedFd<'_>,
    ) -> provider::Result<provider::Key> {
        let id = data_mate_storage::new_id();
        let mut count = self.count.lock().unwrap();
        if *count >= 8 {
            return Err(provider::Error::Unavailable);
        }
        *count += 1;
        let (tx, rx) = mpsc::channel();
        *self.pending.lock().unwrap() = Some((id.clone(), tx));
        self.send(&json!({"id":id,"challenge":{"kind":if create{"create"}else{"unlock"},"attempt":attempt}}),false).map_err(|_|provider::Error::Cancelled)?;
        loop {
            if ready(cancel) {
                return Err(if ready(self.cancel) {
                    provider::Error::Cancelled
                } else {
                    provider::Error::Timeout
                });
            }
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(result) => return result,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(provider::Error::Cancelled);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }
    fn answers(&self) {
        while let Ok(answer) = read::<Answer>(self.socket, (256 << 10) + 256) {
            let Some((id, tx)) = self.pending.lock().unwrap().take() else {
                break;
            };
            if answer.id != id {
                break;
            }
            let Ok(bytes) = STANDARD.decode(answer.password.as_deref().unwrap_or("")) else {
                break;
            };
            let password = Zeroizing::new(bytes);
            let result = match (answer.cancel, answer.invalid, password.is_empty()) {
                (true, false, true) => Err(provider::Error::Cancelled),
                (false, true, true) => Err(provider::Error::Password),
                (false, false, false)
                    if password.len() <= 128 << 10 && std::str::from_utf8(&password).is_ok() =>
                {
                    Ok(password)
                }
                _ => break,
            };
            if tx.send(result).is_err() {
                break;
            }
        }
        self.pending.lock().unwrap().take();
    }
}
pub(super) fn exchange(
    socket: &UnixStream,
    cancel: BorrowedFd<'_>,
    f: impl FnOnce(super::Request, &Exchange<'_>),
) -> io::Result<()> {
    let (done, finish) = io::pipe()?;
    thread::scope(|scope| {
        scope.spawn(|| {
            if wait(cancel, Some(done.as_fd()), None) {
                let _ = socket.shutdown(Shutdown::Both);
            }
        });
        let result = (|| {
            socket.set_read_timeout(Some(Duration::from_secs(10)))?;
            let request = read(socket, 8 << 20)?;
            socket.set_read_timeout(None)?;
            let (signal, trigger) = io::pipe()?;
            let x = Exchange {
                socket,
                output: Mutex::new(()),
                pending: Mutex::new(None),
                count: Mutex::new(0),
                cancel: signal.as_fd(),
            };
            thread::scope(|scope| {
                scope.spawn(|| {
                    x.answers();
                    drop(trigger)
                });
                f(request, &x);
                let _ = socket.shutdown(Shutdown::Both);
            });
            Ok(())
        })();
        drop(finish);
        result
    })
}
/// Wake leased storage and interrupt active database I/O on cancellation or timeout.
pub(super) fn controlled<T>(
    cancel: BorrowedFd<'_>,
    timeout: Option<Duration>,
    action: impl FnOnce(BorrowedFd<'_>, &crate::pool::Operation) -> super::Result<T>,
) -> super::Result<T> {
    let (signal, trigger) = io::pipe().map_err(|_| super::UNAVAILABLE)?;
    let (done, finish) = io::pipe().map_err(|_| super::UNAVAILABLE)?;
    let op = crate::pool::Operation::default();
    let trigger = Mutex::new(Some(trigger));
    let _wake = op
        .watch(move || {
            trigger.lock().unwrap().take();
        })
        .map_err(|_| super::UNAVAILABLE)?;
    thread::scope(|scope| {
        scope.spawn(|| {
            if wait(cancel, Some(done.as_fd()), timeout) {
                if ready(cancel) {
                    op.cancel()
                } else {
                    op.stop("QUERY_TIMEOUT")
                }
            }
        });
        let r = action(signal.as_fd(), &op);
        drop(finish);
        if r.is_err() {
            if ready(cancel) {
                return Err("context canceled".into());
            }
            if op.check().err().as_deref() == Some("QUERY_TIMEOUT") {
                return Err("context deadline exceeded".into());
            }
        }
        r
    })
}
