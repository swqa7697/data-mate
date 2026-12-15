//! Keep the platform resolver's address order without blocking the caller in getaddrinfo.
use super::{Endpoint, Error, Interrupt, Target};
use std::{
    io,
    net::{SocketAddr, ToSocketAddrs},
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::Instant,
};

pub(super) type Addresses = std::vec::IntoIter<SocketAddr>;

impl Endpoint<'_> {
    pub(super) fn resolve(
        self,
        deadline: Instant,
        observe: &mut impl FnMut(Interrupt) -> Result<(), Error>,
    ) -> Result<Addresses, Error> {
        if let Ok(ip) = self.host.parse() {
            return Ok(vec![SocketAddr::new(ip, self.port)].into_iter());
        }
        let endpoint = (self.host.to_owned(), self.port);
        lookup(deadline, observe, move || endpoint.to_socket_addrs())
    }
}

// The OS lookup cannot be interrupted. Even after the caller leaves, keep its
// slot until the worker exits. Match the service's 32 active database operations.
const MAX_LOOKUPS: usize = 32;
static ACTIVE: AtomicUsize = AtomicUsize::new(0);
struct Slot;
impl Drop for Slot {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::Relaxed);
    }
}

fn lookup(
    deadline: Instant,
    observe: &mut impl FnMut(Interrupt) -> Result<(), Error>,
    resolve: impl FnOnce() -> io::Result<Addresses> + Send + 'static,
) -> Result<Addresses, Error> {
    if Instant::now() >= deadline {
        return Err(Error::Connection);
    }
    let (reply, result) = mpsc::sync_channel(1);
    observe(Interrupt(Target::Lookup(reply.clone())))?;
    ACTIVE
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
            (n < MAX_LOOKUPS).then_some(n + 1)
        })
        .map_err(|_| Error::Connection)?;
    let slot = Slot;
    thread::Builder::new().spawn(move || {
        let _slot = slot;
        if Instant::now() < deadline {
            // Cancellation may already have filled the channel or dropped the receiver.
            let _ = reply.try_send(resolve().map_err(Error::from));
        }
    })?;
    result
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|_| Error::Connection)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn cancellation_and_deadline_release_the_caller_while_lookup_is_blocked() {
        for cancel in [true, false] {
            let (register, handle) = mpsc::channel::<Interrupt>();
            let (release, wait) = mpsc::channel::<()>();
            let budget = if cancel {
                Duration::from_secs(10)
            } else {
                Duration::from_millis(50)
            };
            let result = lookup(
                Instant::now() + budget,
                &mut |interrupt| {
                    register.send(interrupt).unwrap();
                    Ok(())
                },
                move || {
                    // Only signal cancellation once the resolver is running.
                    if cancel {
                        handle.recv().unwrap().cancel();
                    }
                    let _ = wait.recv_timeout(Duration::from_secs(5));
                    Ok(vec![SocketAddr::from(([127, 0, 0, 1], 5432))].into_iter())
                },
            );
            drop(release);
            assert_eq!(result.unwrap_err(), Error::Connection, "cancel={cancel}");
        }
    }
}
