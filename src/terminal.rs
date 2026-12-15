//! Bounded terminal input for local confirmation and keyring authentication.
mod editor;
use crate::management::{Answer, Challenge, CliError};
use std::{
    io::{self, IsTerminal, Write},
    os::fd::{AsRawFd, BorrowedFd},
    time::{Duration, Instant},
};
use zeroize::{Zeroize, Zeroizing};

const MAX_PASSWORD: usize = 128 << 10;
fn error(message: &str) -> CliError {
    CliError {
        code: 1,
        message: message.into(),
    }
}
fn cancel() -> CliError {
    CliError {
        code: 130,
        message: "cancelled".into(),
    }
}
fn unavailable() -> CliError {
    error(
        "keyring authentication requires terminal input and stderr; rerun this command in a terminal (over SSH, allocate a TTY)",
    )
}
struct Terminal {
    original: libc::termios,
    active: bool,
}
impl Terminal {
    fn open() -> Result<Self, CliError> {
        if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
            return Err(unavailable());
        }
        let mut original = std::mem::MaybeUninit::uninit();
        // SAFETY: standard input is live and original points to writable termios storage.
        if unsafe { libc::tcgetattr(0, original.as_mut_ptr()) } != 0 {
            return Err(unavailable());
        }
        let original = unsafe { original.assume_init() };
        let mut raw = original;
        unsafe { libc::cfmakeraw(&mut raw) };
        if unsafe { libc::tcsetattr(0, libc::TCSANOW, &raw) } != 0 {
            return Err(unavailable());
        }
        Ok(Self {
            original,
            active: true,
        })
    }
    fn restore(&mut self) -> Result<(), CliError> {
        if self.active && unsafe { libc::tcsetattr(0, libc::TCSANOW, &self.original) } != 0 {
            return Err(unavailable());
        }
        self.active = false;
        Ok(())
    }
}
impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}
fn print(message: &str) -> Result<(), CliError> {
    io::stderr()
        .lock()
        .write_all(message.as_bytes())
        .map_err(|_| unavailable())
}

fn read_byte(cancel_fd: BorrowedFd<'_>, deadline: Option<Instant>) -> Result<u8, CliError> {
    loop {
        let timeout = match deadline {
            Some(t) => i32::try_from(t.saturating_duration_since(Instant::now()).as_millis())
                .unwrap_or(i32::MAX),
            None => -1,
        };
        let mut fds = [
            libc::pollfd {
                fd: cancel_fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: 0,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) };
        if rc < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        if rc <= 0 || fds[0].revents != 0 {
            return Err(cancel());
        }
        let mut byte = [0];
        let n = unsafe { libc::read(0, byte.as_mut_ptr().cast(), 1) };
        if n != 1 {
            return Err(cancel());
        }
        return Ok(byte[0]);
    }
}
fn password(
    label: &str,
    cancel_fd: BorrowedFd<'_>,
    deadline: Option<Instant>,
) -> Result<Option<Zeroizing<Vec<u8>>>, CliError> {
    print(label)?;
    print(": ")?;
    let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_PASSWORD));
    let mut overflow = false;
    let result = (|| loop {
        match read_byte(cancel_fd, deadline)? {
            3 | 4 => return Err(cancel()),
            b'\n' | b'\r' => return Ok(!overflow && std::str::from_utf8(&bytes).is_ok()),
            8 | 127 if !bytes.is_empty() => {
                let n = std::str::from_utf8(&bytes)
                    .ok()
                    .and_then(|s| s.chars().last())
                    .map_or(1, char::len_utf8);
                let end = bytes.len() - n;
                bytes[end..].zeroize();
                bytes.truncate(end);
            }
            21 => bytes.zeroize(),
            b if b >= 32 && !overflow => {
                if bytes.len() == MAX_PASSWORD {
                    bytes.zeroize();
                    overflow = true;
                } else {
                    bytes.push(b);
                }
            }
            _ => {}
        }
    })();
    print("\r\n")?;
    Ok(result?.then_some(bytes))
}
fn yes(label: &str, cancel_fd: BorrowedFd<'_>, deadline: Option<Instant>) -> Result<(), CliError> {
    let input = editor::read(label, false, cancel_fd, deadline)?;
    if input.eq_ignore_ascii_case("y") || input.eq_ignore_ascii_case("yes") {
        Ok(())
    } else {
        Err(cancel())
    }
}
pub fn overwrite() -> Result<(), CliError> {
    let answer = ask("Replace existing file? [y/N]", false)?;
    if answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case("yes") {
        Ok(())
    } else {
        Err(cancel())
    }
}
fn prompt(c: Challenge, cancel_fd: BorrowedFd<'_>) -> Result<Answer, CliError> {
    let end = Some(Instant::now() + Duration::from_secs(300));
    if c.kind == "unlock" {
        if c.attempt > 1 {
            print("Incorrect keyring password; try again.\r\n")?;
        }
        print(
            "Enter the existing keyring password. It may differ from your Linux login password.\r\n",
        )?;
        return Ok(password("Keyring password", cancel_fd, end)?
            .filter(|p| !p.is_empty())
            .map_or(Answer::Invalid, Answer::Password));
    }
    print("No default keyring exists. Create a password-protected Data Mate keyring?\r\n")?;
    yes("Create keyring? [y/N]", cancel_fd, end)?;
    for _ in 0..3 {
        let Some(pass) =
            password("New keyring password", cancel_fd, end)?.filter(|s| !s.is_empty())
        else {
            print("Enter a nonempty password within the secret-size limit.\r\n")?;
            continue;
        };
        if password("Confirm keyring password", cancel_fd, end)?.as_ref() == Some(&pass) {
            return Ok(Answer::Password(pass));
        }
        print("Passwords do not match.\r\n")?;
    }
    Err(error("incorrect keyring password"))
}
pub fn challenge(c: Challenge, cancel_fd: BorrowedFd<'_>) -> Answer {
    let result = (|| {
        let mut term = Terminal::open()?;
        let result = prompt(c, cancel_fd);
        term.restore()?;
        result
    })();
    result.unwrap_or_else(Answer::Cancel)
}

/// Read one form field. An empty answer lets the caller keep the current value.
pub fn ask(label: &str, hidden: bool) -> Result<String, CliError> {
    let signals = crate::service_client::Signals::new()?;
    let mut terminal = Terminal::open().map_err(|_| error("cannot configure terminal"))?;
    let result = editor::read(label, hidden, signals.fd(), None);
    terminal
        .restore()
        .map_err(|_| error("cannot restore terminal"))?;
    result
}
