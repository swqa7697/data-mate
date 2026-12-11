//! Private daemon entry and authenticated listeners.
use super::*;
use crate::{autostart::lifecycle, client::runtime::SocketDir, management, mcp, pool::Registry};
use data_mate_vault::repository::Repository;
use std::{
    io,
    os::unix::net::UnixDatagram,
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
};

struct Slot<'a>(&'a AtomicUsize);
impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}
/// Serve only the durable instance that the account's service manager started.
pub fn serve(root: &Root, build: &Build, nonce: &str, cancel: BorrowedFd<'_>) -> Result<()> {
    let store = root.installation(false).map_err(|_| Error::State)?;
    let lease = store.read_lease(Some(cancel)).map_err(|_| Error::State)?;
    let r = record(
        root,
        lease.identity(),
        &lease
            .read("service.json", 4096)
            .map_err(|_| Error::Conflict)?,
    )
    .map_err(|_| Error::Conflict)?;
    drop(lease);
    if r.nonce != nonce || &r.build != build {
        return Err(Error::Conflict);
    }
    let owner = job(root, cancel).map_err(|_| Error::Conflict)?;
    if !r.matches(&owner) || owner.pid != std::process::id() as i32 {
        return Err(Error::Conflict);
    }
    let repo = Repository::initialize(&store, Some(cancel)).map_err(|_| Error::Startup)?;
    let registry = Registry::new(Duration::from_secs(300)).map_err(|_| Error::Startup)?;
    let db = Database::new(&store, &repo, &registry);
    let dir = SocketDir::open_client(&root.digest, &r.identity).map_err(|_| Error::State)?;
    let manager = dir.listen(true)?;
    let session = OnceLock::new();
    let enabled = AtomicBool::new(false);
    let diagnostics = management::Diagnostics::default();
    let (notice, wake) = UnixDatagram::pair().map_err(|_| Error::Startup)?;
    // Closing the writer wakes all workers before the scope waits for them.
    let (workers, shutdown) = io::pipe().map_err(|_| Error::Startup)?;
    let worker_cancel = std::os::fd::AsFd::as_fd(&workers);
    let publish = |attempt: &str, request: BorrowedFd<'_>| {
        let lease = store
            .lifecycle(Some(request))
            .map_err(|_| "invalid or unsafe service state")?;
        lifecycle::publish(&lease, attempt, || {
            if session.get().is_none() {
                let listener = dir.listen(false).map_err(|_| lifecycle::Error::State)?;
                session.set(listener).map_err(|_| lifecycle::Error::State)?;
                enabled.store(true, Ordering::Release);
                wake.send(&[1]).map_err(|_| lifecycle::Error::State)?;
            }
            Ok(())
        })
        .map_err(|_| "invalid or unsafe service state")
    };
    let slots = [AtomicUsize::new(0), AtomicUsize::new(0)];
    let result = thread::scope(|scope| -> Result<()> {
        let _shutdown = shutdown;
        loop {
            let second = session.get();
            let fds = [
                cancel.as_raw_fd(),
                notice.as_raw_fd(),
                manager.socket.as_raw_fd(),
                second.map_or(-1, |s| s.socket.as_raw_fd()),
            ];
            let mut events = fds.map(|fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            });
            if unsafe { libc::poll(events.as_mut_ptr(), 4, -1) } < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(Error::Unavailable);
            }
            if events[0].revents != 0 {
                return Ok(());
            }
            if events[1].revents != 0 {
                let _ = notice.recv(&mut [0]);
            }
            for (i, listener) in [Some(&manager), second].into_iter().enumerate() {
                let Some(listener) = listener else { continue };
                if events[i + 2].revents == 0 {
                    continue;
                }
                let socket = match listener.socket.accept() {
                    Ok((s, _)) => s,
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                        ) =>
                    {
                        continue;
                    }
                    Err(_) => return Err(Error::Unavailable),
                };
                let counter = &slots[i];
                if counter
                    .try_update(Ordering::AcqRel, Ordering::Relaxed, |n| {
                        (n < 16).then_some(n + 1)
                    })
                    .is_err()
                {
                    continue;
                }
                let guard = Slot(counter);
                let (db, r, publish, enabled, diagnostics) =
                    (&db, &r, &publish, &enabled, &diagnostics);
                thread::Builder::new()
                    .spawn_scoped(scope, move || {
                        let _slot = guard;
                        let cancel = worker_cancel;
                        let purpose = client::accept_hello(&socket, r, i == 0, cancel, || {
                            let (state, key) = lifecycle::with_cancellation(
                                Some(cancel),
                                Duration::from_secs(1),
                                |c| Ok(db.state(c)),
                            )
                            .unwrap_or_else(|_| ("degraded".into(), "unavailable".into()));
                            (state, key, enabled.load(Ordering::Acquire))
                        });
                        match purpose.as_deref() {
                            Ok("management") => {
                                let _ = management::serve(
                                    &socket,
                                    db.store,
                                    db.repo,
                                    db.registry,
                                    &db.admission,
                                    diagnostics,
                                    cancel,
                                    enabled,
                                    publish,
                                );
                            }
                            Ok("session") => {
                                let _ = mcp::serve(socket, db, &r.build.version, cancel);
                            }
                            _ => {}
                        }
                    })
                    .map_err(|_| Error::Unavailable)?;
            }
        }
    });
    registry.close();
    result
}
