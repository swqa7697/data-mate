use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

fn leader_exited(pid: u32) -> io::Result<bool> {
    // Keep the leader waitable until cleanup. Its PID then cannot be reused by a different group.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    if unsafe {
        libc::waitid(
            libc::P_PID,
            pid,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(info.si_signo != 0)
}
fn monitor(
    child: &mut Child,
    mut output: std::io::PipeReader,
    cancel: RawFd,
    timeout: Duration,
    limit: usize,
    sink: &mut impl Write,
) -> io::Result<()> {
    let fd = output.as_raw_fd();
    if unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut deadline = Instant::now() + timeout;
    let mut exited = false;
    let mut remaining = limit;
    let mut eof = false;
    loop {
        if !exited && leader_exited(child.id())? {
            exited = true;
            deadline = deadline.min(Instant::now() + Duration::from_secs(1));
        }
        if exited && eof {
            return Ok(());
        }
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            return Err(io::ErrorKind::TimedOut.into());
        };
        let mut polls = [
            libc::pollfd {
                fd: if eof { -1 } else { fd },
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: cancel,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // A short bound also observes a leader that exits while a child holds the pipe.
        let n = unsafe { libc::poll(polls.as_mut_ptr(), 2, left.as_millis().min(50) as i32) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if polls[1].revents != 0 {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if polls[0].revents != 0 {
            let mut buf = [0u8; 8192];
            match output.read(&mut buf) {
                Ok(0) => eof = true,
                Ok(n) => {
                    remaining = remaining
                        .checked_sub(n)
                        .ok_or(io::ErrorKind::FileTooLarge)?;
                    sink.write_all(&buf[..n])?;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e),
            }
        }
    }
}
pub(crate) fn run(
    mut command: Command,
    cancel: RawFd,
    timeout: Duration,
    limit: usize,
    sink: &mut impl Write,
) -> io::Result<ExitStatus> {
    command.process_group(0);
    let (reader, writer) = std::io::pipe()?;
    command
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer);
    let mut child = command.spawn()?;
    drop(command);
    let result = monitor(&mut child, reader, cancel, timeout, limit, sink);
    if let Err(e) = result {
        // The unreaped leader owns this process group.
        unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
        let _ = child.wait();
        return Err(e);
    }
    child.wait()
}
