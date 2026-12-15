use super::{Endpoint, Error};
use serde_json::Value;
use ssh2::{Channel, Session};
use std::{
    collections::HashSet,
    io::{self, Read, Write},
    net::TcpStream,
};

pub(super) struct Tunnel(Channel);

impl Read for Tunnel {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl Write for Tunnel {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        // Blocking channel writes send immediately. Channel::flush calls
        // libssh2_channel_flush_ex, which discards unread incoming packets.
        Ok(())
    }
}

enum Method<'a> {
    Password(&'a str),
    Key(&'a str, Option<&'a str>),
}
pub(super) struct Login<'a> {
    key: Vec<u8>,
    user: &'a str,
    method: Method<'a>,
}

pub(super) fn expected_key<'a>(
    endpoint: Endpoint<'_>,
    settings: &'a Value,
    secrets: &'a Value,
    raw: &[u8],
) -> Result<Login<'a>, Error> {
    let pin = pin_for(endpoint, raw)?;
    let key = pin.ok_or(Error::UnknownHost)?;
    let user = settings["user"]
        .as_str()
        .filter(|s| !s.is_empty() && !s.contains('\0'))
        .ok_or(Error::Configuration)?;
    let method = match settings["auth"].as_str() {
        Some("password") => Method::Password(secrets["ssh_password"].as_str().unwrap_or("")),
        Some("key") => Method::Key(
            secrets["ssh_private_key"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or(Error::Configuration)?,
            secrets["ssh_key_passphrase"]
                .as_str()
                .filter(|s| !s.is_empty()),
        ),
        _ => return Err(Error::Configuration),
    };
    Ok(Login { key, user, method })
}
pub(super) fn forward(
    raw: TcpStream,
    target: Endpoint<'_>,
    login: Login<'_>,
) -> Result<Tunnel, Error> {
    let mut session = Session::new().map_err(|_| Error::Connection)?;
    session.set_tcp_stream(raw);
    session.handshake().map_err(|_| Error::Connection)?;
    let (key, _) = session.host_key().ok_or(Error::Connection)?;
    if key != login.key {
        return Err(Error::ChangedHost);
    }
    match login.method {
        Method::Password(pass) => session.userauth_password(login.user, pass),
        Method::Key(key, phrase) => session.userauth_pubkey_memory(login.user, None, key, phrase),
    }
    .map_err(|_| Error::Connection)?;
    if !session.authenticated() {
        return Err(Error::Connection);
    }
    session
        .channel_direct_tcpip(target.host, target.port, None)
        .map(Tunnel)
        .map_err(|_| Error::Connection)
}

fn pin_for(endpoint: Endpoint<'_>, raw: &[u8]) -> Result<Option<Vec<u8>>, Error> {
    let address = if endpoint.port == 22 {
        endpoint.host.to_owned()
    } else {
        format!("[{}]:{}", endpoint.host, endpoint.port)
    };
    lookup(&address, raw)
}
pub fn validate_known_hosts(raw: &[u8]) -> Result<(), Error> {
    lookup("", raw).map(|_| ())
}
pub fn with_host_key(raw: &[u8], address: &str, key: &[u8]) -> Result<Vec<u8>, Error> {
    let (host, port) = if let Some(bracket) = address.strip_prefix('[') {
        bracket.split_once("]:").ok_or(Error::InvalidHostFile)?
    } else {
        let (host, port) = address.split_once(':').ok_or(Error::InvalidHostFile)?;
        if host.contains(':') {
            return Err(Error::InvalidHostFile);
        }
        (host, port)
    };
    let number = port
        .parse::<u16>()
        .ok()
        .filter(|p| *p != 0)
        .ok_or(Error::InvalidHostFile)?;
    let values = serde_json::json!({"host":host,"port":number});
    Endpoint::parse(&values).map_err(|_| Error::InvalidHostFile)?;
    let public = ssh_key::PublicKey::from_bytes(key).map_err(|_| Error::InvalidHostFile)?;
    if matches!(public.algorithm(), ssh_key::Algorithm::Other(_)) {
        return Err(Error::InvalidHostFile);
    }
    let name = if port == "22" {
        host.to_owned()
    } else {
        format!("[{host}]:{port}")
    };
    if let Some(previous) = lookup(&name, raw)? {
        return if previous == key {
            Ok(raw.to_vec())
        } else {
            Err(Error::ChangedHost)
        };
    }
    let mut bytes = raw.to_vec();
    if !bytes.is_empty() && bytes.last() != Some(&b'\n') {
        bytes.push(b'\n');
    }
    let line = format!(
        "{name} {}\n",
        public.to_openssh().map_err(|_| Error::InvalidHostFile)?
    );
    if bytes.len() + line.len() > 1 << 20 {
        return Err(Error::InvalidHostFile);
    }
    bytes.extend(line.as_bytes());
    Ok(bytes)
}
fn lookup(address: &str, raw: &[u8]) -> Result<Option<Vec<u8>>, Error> {
    if raw.len() > 1 << 20 {
        return Err(Error::InvalidHostFile);
    }
    let mut seen = HashSet::new();
    let mut pin = None;
    for line in std::str::from_utf8(raw)
        .map_err(|_| Error::InvalidHostFile)?
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        let (name, remainder) = line
            .split_once(char::is_whitespace)
            .ok_or(Error::InvalidHostFile)?;
        if name.starts_with('@')
            || name.contains(['*', '?', '!', '|', ',', '\\'])
            || !seen.insert(name)
        {
            return Err(Error::InvalidHostFile);
        }
        let key = ssh_key::PublicKey::from_openssh(remainder.trim_start())
            .map_err(|_| Error::InvalidHostFile)?;
        if matches!(key.algorithm(), ssh_key::Algorithm::Other(_)) {
            return Err(Error::InvalidHostFile);
        }
        if name == address {
            pin = Some(key.to_bytes().map_err(|_| Error::InvalidHostFile)?);
        }
    }
    Ok(pin)
}

fn observe(socket: TcpStream, pin: Option<&[u8]>) -> Result<Vec<u8>, Error> {
    let mut session = Session::new().map_err(|_| Error::Connection)?;
    session.set_tcp_stream(socket);
    session.handshake().map_err(|_| Error::Connection)?;
    let (key, _) = session.host_key().ok_or(Error::Connection)?;
    if pin.is_some_and(|want| want != key) {
        return Err(Error::ChangedHost);
    }
    let key = ssh_key::PublicKey::from_bytes(key).map_err(|_| Error::InvalidHostFile)?;
    if matches!(key.algorithm(), ssh_key::Algorithm::Other(_)) {
        return Err(Error::InvalidHostFile);
    }
    key.to_bytes().map_err(|_| Error::InvalidHostFile)
}

/// A candidate for interactive enrollment. Only the confirmed save publishes the pin.
pub struct HostPin {
    pub address: String,
    pub key: Vec<u8>,
    pub fingerprint: String,
}
pub fn probe_host(
    settings: &Value,
    known_hosts: &[u8],
    cancel: Option<std::os::fd::BorrowedFd<'_>>,
) -> Result<HostPin, Error> {
    use std::{
        os::{fd::AsRawFd, unix::net::UnixStream},
        sync::Mutex,
        time::Instant,
    };
    let endpoint = Endpoint::parse(settings).map_err(|_| Error::InvalidHostFile)?;
    let pin = pin_for(endpoint, known_hosts)?;
    let deadline = Instant::now() + super::TIMEOUT;
    // Keep cancellation armed across lookup, address changes and the SSH handshake.
    #[derive(Default)]
    struct Probe {
        cancelled: bool,
        current: Option<super::Interrupt>,
    }
    let probe = Mutex::new(Probe::default());
    let key = std::thread::scope(|scope| {
        let (done, _stop) = UnixStream::pair()?;
        if let Some(cancel) = cancel {
            let probe = &probe;
            std::thread::Builder::new().spawn_scoped(scope, move || {
                let mut fds = [
                    libc::pollfd {
                        fd: cancel.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: done.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                loop {
                    let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
                    if rc < 0
                        && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
                    {
                        continue;
                    }
                    if rc < 0 || fds[0].revents != 0 {
                        let mut state = probe.lock().unwrap();
                        state.cancelled = true;
                        if let Some(current) = state.current.take() {
                            current.cancel();
                        }
                    }
                    break;
                }
            })?;
        }
        let socket = endpoint.dial_observed(deadline, |interrupt| {
            let mut state = probe.lock().unwrap();
            if state.cancelled {
                return Err(Error::Connection);
            }
            state.current = Some(interrupt);
            Ok(())
        })?;
        super::bounded(&socket.try_clone()?, deadline, || {
            observe(socket, pin.as_deref())
        })
    })?;
    let public = ssh_key::PublicKey::from_bytes(&key).map_err(|_| Error::InvalidHostFile)?;
    let fingerprint = public.fingerprint(ssh_key::HashAlg::Sha256).to_string();
    let address = if endpoint.host.contains(':') {
        format!("[{}]:{}", endpoint.host, endpoint.port)
    } else {
        format!("{}:{}", endpoint.host, endpoint.port)
    };
    Ok(HostPin {
        address,
        key,
        fingerprint,
    })
}
