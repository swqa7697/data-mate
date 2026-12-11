//! Bidirectional MCP byte transfer across nonblocking Unix file descriptors.

use std::ffi::{c_int, c_void};
use std::io;
use std::ops::Range;
use std::os::fd::{AsRawFd, BorrowedFd, RawFd};

unsafe extern "C" {
    fn read(fd: c_int, buf: *mut c_void, len: usize) -> isize;
    fn write(fd: c_int, buf: *const c_void, len: usize) -> isize;
}

struct Transfer {
    source: RawFd,
    destination: RawFd,
    buffer: [u8; 16 * 1024],
    pending: Range<usize>,
}

impl Transfer {
    fn new(source: RawFd, destination: RawFd) -> Self {
        Self {
            source,
            destination,
            buffer: [0; 16 * 1024],
            pending: 0..0,
        }
    }

    fn interest(&self) -> (RawFd, bool) {
        if self.pending.is_empty() {
            (self.source, false)
        } else {
            (self.destination, true)
        }
    }

    // A zero-byte read ends this direction after its last write has completed.
    fn advance(&mut self) -> io::Result<bool> {
        let reading = self.pending.is_empty();
        let result = if reading {
            // SAFETY: The caller owns the descriptor. The buffer covers the requested size.
            unsafe {
                read(
                    self.source,
                    self.buffer.as_mut_ptr().cast(),
                    self.buffer.len(),
                )
            }
        } else {
            let bytes = &self.buffer[self.pending.clone()];
            // SAFETY: The borrowed slice remains valid until write returns.
            unsafe { write(self.destination, bytes.as_ptr().cast(), bytes.len()) }
        };
        if result < 0 {
            let error = io::Error::last_os_error();
            return match error.kind() {
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted => Ok(true),
                _ => Err(error),
            };
        }
        if result == 0 {
            return if reading {
                Ok(false)
            } else {
                Err(io::ErrorKind::WriteZero.into())
            };
        }
        if reading {
            self.pending = 0..result as usize;
        } else {
            self.pending.start += result as usize;
        }
        Ok(true)
    }
}

fn poll_bridge(cancel: RawFd, tx: RawFd, tx_write: bool, rx: RawFd, rx_write: bool) -> c_int {
    let interest = |fd, write| libc::pollfd {
        fd,
        events: if write { libc::POLLOUT } else { libc::POLLIN },
        revents: 0,
    };
    let mut fds = [
        interest(cancel, false),
        interest(tx, tx_write),
        interest(rx, rx_write),
    ];
    loop {
        // SAFETY: fds is a writable array of three pollfd values.
        let result = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, -1) };
        if result < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return if result < 0 || fds[0].revents != 0 {
            -1
        } else {
            i32::from(fds[1].revents != 0) | (i32::from(fds[2].revents != 0) << 1)
        };
    }
}

struct Nonblocking<'a> {
    fd: BorrowedFd<'a>,
    flags: i32,
}

impl<'a> Nonblocking<'a> {
    fn new(fd: BorrowedFd<'a>) -> io::Result<Self> {
        // SAFETY: the descriptor remains live for the guard's lifetime.
        let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
        if flags < 0
            || (flags & libc::O_NONBLOCK == 0
                && unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) }
                    < 0)
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { fd, flags })
    }
}
impl Drop for Nonblocking<'_> {
    fn drop(&mut self) {
        if self.flags & libc::O_NONBLOCK == 0 {
            // SAFETY: the borrowed descriptor is still live.
            unsafe {
                libc::fcntl(self.fd.as_raw_fd(), libc::F_SETFL, self.flags);
            }
        }
    }
}

/// Relay standard streams and restore inherited descriptor modes on return.
pub fn relay(
    input: BorrowedFd<'_>,
    socket: BorrowedFd<'_>,
    output: BorrowedFd<'_>,
    cancel: BorrowedFd<'_>,
) -> io::Result<()> {
    let _in_mode = Nonblocking::new(input)?;
    let _socket_mode = Nonblocking::new(socket)?;
    let _out_mode = Nonblocking::new(output)?;
    // SAFETY: all four descriptors remain live and the three streams are nonblocking.
    let code = relay_descriptors(
        input.as_raw_fd(),
        socket.as_raw_fd(),
        output.as_raw_fd(),
        cancel.as_raw_fd(),
    );
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::other("bridge disconnected"))
    }
}

/// Relay bytes until EOF, disconnect, or cancellation.
///
/// # Safety
///
/// All descriptors must remain open during the call. Input, socket, and output must
/// be nonblocking. The cancel descriptor must become readable on cancellation.
fn relay_descriptors(input: RawFd, socket: RawFd, output: RawFd, cancel: RawFd) -> c_int {
    let mut forward = Transfer::new(input, socket);
    let mut reverse = Transfer::new(socket, output);
    loop {
        let (tx, tx_write) = forward.interest();
        let (rx, rx_write) = reverse.interest();
        let ready = poll_bridge(cancel, tx, tx_write, rx, rx_write);
        if ready < 0 {
            return 1;
        }
        if ready & 1 != 0 {
            match forward.advance() {
                Ok(true) => (),
                Ok(false) => return 0,
                Err(_) => return 1,
            }
        }
        if ready & 2 != 0 && !matches!(reverse.advance(), Ok(true)) {
            return 1;
        }
    }
}
