//! Native CLI connection to the authenticated MCP session socket.
use data_mate_core::client::{self, Build};
use data_mate_storage::{Error, Root};
use std::{
    io::{self, Read},
    os::{
        fd::{AsFd, BorrowedFd},
        unix::net::UnixStream,
    },
    path::Path,
    time::Duration,
};
const UNAVAILABLE: Error = Error {
    code: 1,
    message: "service unavailable; run mcp start",
};
pub(crate) fn public(err: client::Error) -> Error {
    match err {
        client::Error::Unavailable => UNAVAILABLE,
        client::Error::Conflict => Error {
            code: 1,
            message: "service identity conflict; owned state was preserved",
        },
        client::Error::Restart => Error {
            code: 1,
            message: "service build or protocol changed; run mcp stop then mcp start",
        },
        client::Error::State => Error {
            code: 2,
            message: "invalid or unsafe installation/service state",
        },
        client::Error::Cancelled => Error {
            code: 130,
            message: "cancelled",
        },
    }
}
pub(crate) struct Handler(pub(crate) signal_hook::SigId);
impl Drop for Handler {
    fn drop(&mut self) {
        signal_hook::low_level::unregister(self.0);
    }
}
pub(crate) struct Signals {
    wake: UnixStream,
    _hooks: Vec<Handler>,
}
impl Signals {
    pub(crate) fn new() -> Result<Self, Error> {
        let (wake, signal) = UnixStream::pair().map_err(|_| UNAVAILABLE)?;
        let mut hooks = Vec::new();
        for signo in [libc::SIGINT, libc::SIGTERM] {
            let fd = signal.try_clone().map_err(|_| UNAVAILABLE)?;
            hooks.push(Handler(
                signal_hook::low_level::pipe::register(signo, fd).map_err(|_| UNAVAILABLE)?,
            ));
        }
        Ok(Self {
            wake,
            _hooks: hooks,
        })
    }
    pub(crate) fn fd(&self) -> BorrowedFd<'_> {
        self.wake.as_fd()
    }
}
pub fn bridge(root: &Root, exe: &Path) -> Result<(), Error> {
    let signals = Signals::new()?;
    let mut wake = &signals.wake;
    let build = Build::current(
        exe,
        env!("DATA_MATE_BUILD_VERSION"),
        env!("DATA_MATE_BUILD_REVISION"),
    )
    .map_err(public)?;
    let record = root.service_record().map_err(|_| UNAVAILABLE)?;
    let (socket, _) = client::connect(
        &record,
        &root.digest,
        build,
        "session",
        wake.as_fd(),
        Duration::from_secs(10),
    )
    .map_err(public)?;
    let result = data_mate_core::bridge::relay(
        io::stdin().as_fd(),
        socket.as_fd(),
        io::stdout().as_fd(),
        wake.as_fd(),
    );
    wake.set_nonblocking(true).map_err(|_| UNAVAILABLE)?;
    if (wake).read(&mut [0; 1]).is_ok() {
        return Err(Error {
            code: 130,
            message: "cancelled",
        });
    }
    result.map_err(|_| Error {
        code: 1,
        message: "service lifecycle operation failed",
    })
}
