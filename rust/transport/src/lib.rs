//! Explicit TCP, SSH, SOCKS5 and verified TLS routes for database sessions.
mod resolve;
mod socks;
mod ssh;
pub use ssh::{HostPin, probe_host, validate_known_hosts, with_host_key};
mod tls;

use serde_json::Value;
use socket2::{SockRef, TcpKeepalive};
use std::{
    fmt,
    io::{self, Read, Write},
    net::{IpAddr, Shutdown, TcpStream},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(10);
#[derive(Debug, Eq, PartialEq, Clone, Copy)]
pub enum Error {
    Configuration,
    Connection,
    UnknownHost,
    ChangedHost,
    InvalidHostFile,
}
impl Error {
    pub fn code(self) -> &'static str {
        match self {
            Self::Configuration | Self::InvalidHostFile => "CONFIG_INVALID",
            _ => "CONNECT_FAILED",
        }
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Configuration => "invalid transport configuration or credentials",
            Self::Connection => {
                "connection route failed; check endpoint, authentication and transport"
            }
            Self::UnknownHost => {
                "SSH host key is unknown; enroll interactively with db add/edit --ssh-enroll"
            }
            Self::ChangedHost => {
                "SSH host key changed; verify the server identity outside Data Mate"
            }
            Self::InvalidHostFile => "invalid owned SSH known_hosts",
        })
    }
}
impl std::error::Error for Error {}
impl From<io::Error> for Error {
    fn from(_: io::Error) -> Self {
        Self::Connection
    }
}

#[derive(Clone, Copy)]
struct Endpoint<'a> {
    host: &'a str,
    port: u16,
}
impl<'a> Endpoint<'a> {
    fn parse(value: &'a Value) -> Result<Self, Error> {
        let host = value["host"].as_str().ok_or(Error::Configuration)?;
        let port = value["port"]
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())
            .filter(|p| *p != 0)
            .ok_or(Error::Configuration)?;
        if host.is_empty()
            || host.len() > 253
            || (host.parse::<IpAddr>().is_err()
                && host.contains([
                    '/', '\\', ':', '@', ',', '?', '=', '#', '[', ']', ' ', '\t', '\r', '\n', '\0',
                ]))
        {
            return Err(Error::Configuration);
        }
        Ok(Self { host, port })
    }
    fn dial_observed(
        self,
        deadline: Instant,
        mut observe: impl FnMut(Interrupt) -> Result<(), Error>,
    ) -> Result<TcpStream, Error> {
        for addr in self.resolve(deadline, &mut observe)? {
            if Instant::now() >= deadline {
                break;
            }
            let socket = socket2::Socket::new(
                socket2::Domain::for_address(addr),
                socket2::Type::STREAM,
                Some(socket2::Protocol::TCP),
            )?;
            observe(Interrupt(Target::Socket(socket.try_clone()?.into())))?;
            let left = deadline.saturating_duration_since(Instant::now());
            if !left.is_zero() && socket.connect_timeout(&addr.into(), left).is_ok() {
                let stream: TcpStream = socket.into();
                SockRef::from(&stream)
                    .set_tcp_keepalive(&TcpKeepalive::new().with_time(Duration::from_secs(30)))?;
                stream.set_nodelay(true)?;
                stream.set_read_timeout(Some(TIMEOUT))?;
                stream.set_write_timeout(Some(TIMEOUT))?;
                return Ok(stream);
            }
        }
        Err(Error::Connection)
    }
}

pub trait Stream: Read + Write + Send {}
impl<T: Read + Write + Send> Stream for T {}

/// Cancels a pending hostname lookup or the physical socket, including SSH tunnels.
pub struct Interrupt(Target);
enum Target {
    Lookup(mpsc::SyncSender<Result<resolve::Addresses, Error>>),
    Socket(TcpStream),
}
impl Interrupt {
    /// Check for an idle peer disconnect without consuming transport bytes.
    pub fn is_live(&self) -> bool {
        use std::os::fd::AsRawFd;
        let Target::Socket(socket) = &self.0 else {
            return false;
        };
        let mut byte = 0u8;
        loop {
            let n = unsafe {
                libc::recv(
                    socket.as_raw_fd(),
                    (&mut byte as *mut u8).cast(),
                    1,
                    libc::MSG_PEEK | libc::MSG_DONTWAIT,
                )
            };
            if n == 0 {
                return false;
            }
            if n > 0 {
                // A peer can send a protocol error before FIN. Peeking still
                // returns the error bytes even after the peer has closed.
                return Self::peer_established(socket);
            }
            match io::Error::last_os_error().kind() {
                io::ErrorKind::WouldBlock => return true,
                io::ErrorKind::Interrupted => continue,
                _ => return false,
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn peer_established(socket: &TcpStream) -> bool {
        use std::os::fd::AsRawFd;
        let mut poll = libc::pollfd {
            fd: socket.as_raw_fd(),
            events: libc::POLLRDHUP,
            revents: 0,
        };
        loop {
            let n = unsafe { libc::poll(&mut poll, 1, 0) };
            if n >= 0 {
                return poll.revents == 0;
            }
            if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return false;
            }
        }
    }
    #[cfg(target_os = "macos")]
    fn peer_established(socket: &TcpStream) -> bool {
        use std::os::fd::AsRawFd;
        // netinet/tcp_fsm.h defines TCPS_ESTABLISHED. Darwin does not expose POLLRDHUP.
        const TCPS_ESTABLISHED: u8 = 4;
        let mut state = std::mem::MaybeUninit::<libc::tcp_connection_info>::zeroed();
        let mut len = std::mem::size_of_val(&state) as libc::socklen_t;
        let rc = unsafe {
            libc::getsockopt(
                socket.as_raw_fd(),
                libc::IPPROTO_TCP,
                libc::TCP_CONNECTION_INFO,
                state.as_mut_ptr().cast(),
                &mut len,
            )
        };
        rc == 0 && len != 0 && unsafe { state.assume_init() }.tcpi_state == TCPS_ESTABLISHED
    }

    pub fn cancel(&self) {
        match &self.0 {
            Target::Lookup(reply) => {
                let _ = reply.try_send(Err(Error::Connection));
            }
            Target::Socket(socket) => {
                let _ = socket.shutdown(Shutdown::Both);
            }
        }
    }
}

pub struct Route {
    stream: Box<dyn Stream>,
    socket: TcpStream,
}
impl Route {
    pub fn connect(profile: &Value, secrets: &Value, known_hosts: &[u8]) -> Result<Self, Error> {
        Self::connect_observed(profile, secrets, known_hosts, TIMEOUT, |_| Ok(()))
    }
    /// Register cancellation before hostname lookup and again for each physical socket.
    pub fn connect_observed(
        profile: &Value,
        secrets: &Value,
        known_hosts: &[u8],
        timeout: Duration,
        observe: impl FnMut(Interrupt) -> Result<(), Error>,
    ) -> Result<Self, Error> {
        let target = Endpoint::parse(&profile["connection"])?;
        for key in [
            "ssh_password",
            "ssh_private_key",
            "ssh_key_passphrase",
            "proxy_password",
        ] {
            if let Some(v) = secrets.get(key) {
                let value = v.as_str().ok_or(Error::Configuration)?;
                if value.len() > 128 * 1024 || value.contains('\0') {
                    return Err(Error::Configuration);
                }
            }
        }
        let settings = &profile["transport"];
        let deadline = Instant::now() + timeout.min(TIMEOUT);
        let (endpoint, ssh, proxy) = match (settings.get("ssh"), settings.get("proxy")) {
            (Some(s), None) => (Endpoint::parse(s)?, Some(s), None),
            (None, Some(p)) => (Endpoint::parse(p)?, None, Some(p)),
            (None, None) => (target, None, None),
            _ => return Err(Error::Configuration),
        };
        let pin = ssh
            .map(|s| ssh::expected_key(endpoint, s, secrets, known_hosts))
            .transpose()?;
        let proxy_auth = proxy.map(|p| socks::credentials(p, secrets)).transpose()?;
        let mut raw = endpoint.dial_observed(deadline, observe)?;
        let socket = raw.try_clone()?;
        let stream: Box<dyn Stream> = if let Some(pin) = pin {
            Box::new(bounded(&socket, deadline, || {
                ssh::forward(raw, target, pin)
            })?)
        } else {
            if let Some(auth) = proxy_auth {
                bounded(&socket, deadline, || socks::forward(&mut raw, target, auth))?;
            }
            Box::new(raw)
        };
        Ok(Self { stream, socket })
    }
    pub fn secure(self, profile: &Value) -> Result<Self, Error> {
        tls::secure(self, profile)
    }
    pub fn interrupt(&self) -> Result<Interrupt, Error> {
        Ok(Interrupt(Target::Socket(self.socket.try_clone()?)))
    }
    pub fn set_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.socket.set_read_timeout(timeout)?;
        self.socket.set_write_timeout(timeout)
    }
}
impl Read for Route {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream.read(buf)
    }
}
impl Write for Route {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}
impl Drop for Route {
    fn drop(&mut self) {
        let _ = self.socket.shutdown(Shutdown::Both);
    }
}

// Socket read/write timeouts restart after each packet. A separate deadline
// bounds the complete handshake even if the peer sends one byte at a time.
fn bounded<T>(
    socket: &TcpStream,
    deadline: Instant,
    operation: impl FnOnce() -> Result<T, Error>,
) -> Result<T, Error> {
    let (tx, rx) = mpsc::sync_channel::<()>(0);
    thread::scope(|scope| {
        let timer = thread::Builder::new().spawn_scoped(scope, move || {
            if matches!(
                rx.recv_timeout(deadline.saturating_duration_since(Instant::now())),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                let _ = socket.shutdown(Shutdown::Both);
            }
        })?;
        let result = operation();
        drop(tx);
        timer.join().map_err(|_| Error::Connection)?;
        if Instant::now() >= deadline {
            return Err(Error::Connection);
        }
        result
    })
}
