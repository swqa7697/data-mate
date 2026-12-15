//! One authenticated MCP socket, including independent cancellation for each tool call.
use super::{Decision, Session, protocol};
use serde::Serialize;
use serde_json::value::RawValue;
use std::{
    collections::HashMap,
    io::{self, BufRead, BufReader, PipeWriter, Read, Write},
    net::Shutdown,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd},
        unix::net::UnixStream,
    },
    sync::Mutex,
    thread,
};

/// The service prepares bounded structured results under its state lease.
pub trait Backend: Sync {
    fn call(
        &self,
        tool: &str,
        args: &RawValue,
        cancel: BorrowedFd<'_>,
    ) -> Result<Box<RawValue>, i32>;
}
struct State {
    session: Session,
    cancellation: HashMap<String, PipeWriter>,
}
struct Peer<'a> {
    cancel: BorrowedFd<'a>,
    done: BorrowedFd<'a>,
    state: Mutex<State>,
    output: Mutex<UnixStream>,
}
fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
// Poll the shared socket and both cancellation sources without putting a
// blocking syscall between a cancelled caller and session shutdown.
struct Wire<'a> {
    socket: &'a UnixStream,
    cancel: BorrowedFd<'a>,
    done: BorrowedFd<'a>,
}
impl Wire<'_> {
    fn wait(&self, events: libc::c_short) -> io::Result<()> {
        let mut fds = [
            libc::pollfd {
                fd: self.cancel.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: self.done.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: self.socket.as_raw_fd(),
                events,
                revents: 0,
            },
        ];
        loop {
            let rc = unsafe { libc::poll(fds.as_mut_ptr(), 3, -1) };
            if rc < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            if fds[0].revents != 0 || fds[1].revents != 0 {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            return Ok(());
        }
    }
}
impl Read for Wire<'_> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        loop {
            self.wait(libc::POLLIN)?;
            match (&*self.socket).read(b) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                r => return r,
            }
        }
    }
}
impl Write for Wire<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        loop {
            self.wait(libc::POLLOUT)?;
            match (&*self.socket).write(b) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                r => return r,
            }
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl Peer<'_> {
    fn send(
        &self,
        key: Option<&str>,
        id: Option<&RawValue>,
        body: Result<&RawValue, i32>,
    ) -> io::Result<()> {
        #[derive(Serialize)]
        struct Failure {
            code: i32,
            message: &'static str,
        }
        #[derive(Serialize)]
        struct Reply<'a> {
            jsonrpc: &'static str,
            id: Option<&'a RawValue>,
            #[serde(skip_serializing_if = "Option::is_none")]
            result: Option<&'a RawValue>,
            #[serde(skip_serializing_if = "Option::is_none")]
            error: Option<Failure>,
        }
        let out = self.output.lock().unwrap();
        let retired;
        let id = if let Some(key) = key {
            let mut state = self.state.lock().unwrap();
            state.cancellation.remove(key);
            retired = state.session.finish(key, body.is_ok());
            if retired.is_empty() {
                return Ok(());
            }
            Some(serde_json::from_slice::<&RawValue>(&retired).map_err(|_| invalid())?)
        } else {
            id
        };
        let r = Reply {
            jsonrpc: "2.0",
            id,
            result: body.ok(),
            error: body.err().map(|code| Failure {
                code,
                message: "MCP request failed",
            }),
        };
        let mut b = data_mate_storage::go_json(&r).map_err(|_| invalid())?;
        b.push('\n');
        Wire {
            socket: &out,
            cancel: self.cancel,
            done: self.done,
        }
        .write_all(b.as_bytes())
    }
}
const BUSY_RESULT: &str = r#"{"content":[{"type":"text","text":"{\"error\":{\"code\":\"RESOURCE_LIMIT\",\"message\":\"session request capacity exceeded\",\"retryable\":true}}"}],"structuredContent":{"error":{"code":"RESOURCE_LIMIT","message":"session request capacity exceeded","retryable":true}},"isError":true}"#;
fn serve_lines<'scope, B: Backend>(
    scope: &'scope thread::Scope<'scope, '_>,
    peer: &'scope Peer<'_>,
    socket: &'scope UnixStream,
    backend: &'scope B,
    version: &str,
) -> io::Result<()> {
    let mut reader = BufReader::new(Wire {
        socket,
        cancel: peer.cancel,
        done: peer.done,
    });
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        if reader.read_until(b'\n', &mut bytes)? == 0 || bytes.last() != Some(&b'\n') {
            return Ok(());
        }
        if bytes.trim_ascii().is_empty() {
            continue;
        }
        let Decision {
            method,
            key,
            params,
            error,
            id,
        } = peer.state.lock().unwrap().session.receive(&bytes);
        if let Some(code) = error {
            let result = if code == -32000 && method.as_deref() == Some("tools/call") {
                Ok(serde_json::from_str(BUSY_RESULT).unwrap())
            } else {
                Err(code)
            };
            peer.send(None, id.as_deref(), result)?;
            continue;
        }
        let Some(method) = method else { continue };
        let Some(key) = key else {
            if method == "notifications/cancelled"
                && let Some(p) = params
            {
                #[derive(serde::Deserialize)]
                struct Target {
                    #[serde(rename = "requestId")]
                    id: String,
                }
                if let Ok(t) = serde_json::from_str::<Target>(p.get()) {
                    peer.state.lock().unwrap().cancellation.remove(&t.id);
                }
            }
            continue;
        };
        let reply = match protocol::control(
            &method,
            params.as_deref().map_or("", RawValue::get),
            version,
        ) {
            Ok(r) => r,
            Err(e) => {
                peer.send(Some(&key), None, Err(e))?;
                continue;
            }
        };
        if let Some(tool) = reply.tool {
            let (wake, signal) = std::io::pipe()?;
            let args = reply
                .arguments
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| RawValue::from_string("{}".into()).unwrap());
            peer.state
                .lock()
                .unwrap()
                .cancellation
                .insert(key.clone(), signal);
            scope.spawn(move || {
                let body = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| backend.call(&tool,&args,wake.as_fd()))).unwrap_or_else(|_| {
                    let error=serde_json::json!({"error":{"code":"SERVICE_UNAVAILABLE","message":"operation failed; retry the request","retryable":true}});
                    serde_json::value::to_raw_value(&serde_json::json!({"content":[{"type":"text","text":error.to_string()}],"structuredContent":error,"isError":true})).map_err(|_|-32603)
                });
                if peer
                    .send(Some(&key), None, body.as_deref().map_err(|v| *v))
                    .is_err()
                {
                    let _ = socket.shutdown(Shutdown::Both);
                }
            });
        } else {
            let result = serde_json::value::to_raw_value(&reply.result).map_err(|_| invalid())?;
            peer.send(Some(&key), None, Ok(&result))?;
        }
    }
}
/// Stop the reader, blocked writers, and all backend work when the cancellation descriptor becomes readable.
pub fn serve(
    socket: UnixStream,
    backend: &impl Backend,
    version: &str,
    cancel: BorrowedFd<'_>,
) -> io::Result<()> {
    socket.set_nonblocking(true)?;
    let (end, done) = io::pipe()?;
    let peer = Peer {
        cancel,
        done: end.as_fd(),
        state: Mutex::new(State {
            session: Session::default(),
            cancellation: HashMap::new(),
        }),
        output: Mutex::new(socket.try_clone()?),
    };
    thread::scope(|scope| {
        let result = serve_lines(scope, &peer, &socket, backend, version);
        drop(done);
        let _ = socket.shutdown(Shutdown::Both);
        peer.state.lock().unwrap().cancellation.clear();
        result
    })
}
