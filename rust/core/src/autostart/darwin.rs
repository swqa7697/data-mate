use super::{Error, Result, Task};
use std::{
    io,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
const LABEL: &str = "com.data-mate.autostart";
pub(super) fn directory(home: &Path, _: i32, _: Duration) -> Result<PathBuf> {
    Ok(home.join("Library/LaunchAgents"))
}
pub(super) fn valid_directory(home: &Path, dir: &Path) -> bool {
    dir.as_os_str() == home.join("Library/LaunchAgents").as_os_str()
}
pub(super) fn task(dir: &Path, exe: &Path, id: &str) -> Result<Task> {
    let exe = exe.to_str().ok_or(Error::Conflict)?;
    if exe
        .chars()
        .any(|c| c < ' ' || matches!(c, '\u{fffe}' | '\u{ffff}'))
    {
        return Err(Error::Conflict);
    }
    let exe = exe
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&#34;")
        .replace('\'', "&#39;");
    let definition = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>{LABEL}</string>
<key>ProgramArguments</key><array><string>{exe}</string><string>__autostart</string><string>--installation</string><string>{id}</string></array>
<key>LimitLoadToSessionType</key><string>Aqua</string>
<key>RunAtLoad</key><true/>
<key>KeepAlive</key><false/>
<key>Umask</key><integer>63</integer>
</dict></plist>
"#
    );
    Ok(Task {
        path: dir.join(format!("{LABEL}.plist")),
        link: None,
        definition,
    })
}
struct Capped {
    data: Vec<u8>,
    truncated: bool,
}
impl io::Write for Capped {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let n = b.len().min((128 << 10) - self.data.len());
        self.data.extend_from_slice(&b[..n]);
        self.truncated |= n < b.len();
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn gui(op: &str, fd: i32, timeout: Duration) -> Result<Option<(String, bool)>> {
    let uid = unsafe { libc::geteuid() };
    let mut cmd = Command::new("/bin/launchctl");
    cmd.args([op, &format!("gui/{uid}")])
        .env_clear()
        .env("LC_ALL", "C")
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin");
    let mut out = Capped {
        data: vec![],
        truncated: false,
    };
    let status = crate::process::run(
        cmd,
        fd,
        timeout.min(Duration::from_secs(3)),
        usize::MAX,
        &mut out,
    )
    .map_err(|_| Error::Unavailable)?;
    let text = String::from_utf8(out.data).map_err(|_| Error::Unavailable)?;
    if status.success() {
        return Ok(Some((text, out.truncated)));
    }
    if text.trim() == format!("Could not find domain for user gui: {uid}") {
        return Ok(None);
    }
    Err(Error::Unavailable)
}
pub(super) fn check(_: &Path, _: &Task, fd: i32, timeout: Duration) -> Result<()> {
    let Some((text, truncated)) = gui("print-disabled", fd, timeout)? else {
        return Ok(());
    };
    if truncated || !text.contains("disabled services = {") {
        return Err(Error::Unavailable);
    }
    let prefix = format!("\"{LABEL}\" => ");
    for state in text.lines().filter_map(|s| s.trim().strip_prefix(&prefix)) {
        if !matches!(state, "enabled" | "false") {
            return Err(Error::Conflict);
        }
    }
    Ok(())
}
pub(super) fn session(fd: i32, timeout: Duration) -> Result<String> {
    let Some((text, _)) = gui("print", fd, timeout)? else {
        return Ok(String::new());
    };
    if !text.starts_with(&format!("gui/{} = {{\n", unsafe { libc::geteuid() })) {
        return Err(Error::Unavailable);
    }
    let handle = text
        .lines()
        .find_map(|s| s.strip_prefix("\thandle = "))
        .ok_or(Error::Unavailable)?;
    if handle.parse::<u32>().ok().is_none_or(|n| n == 0) {
        return Err(Error::Unavailable);
    }
    let mut data = [0u8; 128];
    let mut n = data.len();
    if unsafe {
        libc::sysctlbyname(
            c"kern.bootsessionuuid".as_ptr(),
            data.as_mut_ptr().cast(),
            &mut n,
            std::ptr::null_mut(),
            0,
        )
    } != 0
        || n < 2
        || n > data.len()
    {
        return Err(Error::Unavailable);
    }
    let boot = std::ffi::CStr::from_bytes_until_nul(&data[..n])
        .map_err(|_| Error::Unavailable)?
        .to_str()
        .map_err(|_| Error::Unavailable)?;
    Ok(format!("{boot}-{handle}"))
}
