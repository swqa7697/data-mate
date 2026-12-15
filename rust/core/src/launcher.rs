//! Native service definitions and manager operations.
#[cfg(target_os = "linux")]
mod systemd;
use serde::Serialize;
use std::path::PathBuf;
#[derive(Default, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct Job {
    pub present: bool,
    pub pid: i32,
    pub path: PathBuf,
    pub args: Vec<String>,
}
#[derive(Debug, Clone, Copy)]
pub enum Error {
    Unavailable = 1,
    Conflict,
    Startup,
}

#[cfg(target_os = "macos")]
mod darwin {
    use super::{Error, Job};
    use std::{
        os::fd::RawFd,
        path::Path,
        process::{Command, ExitStatus},
        time::Duration,
    };
    const LABEL: &str = "com.data-mate.service";
    pub(crate) fn definition(args: &[String]) -> String {
        let mut plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>Label</key><string>{LABEL}</string><key>ProgramArguments</key><array>"#
        );
        for arg in args {
            plist.push_str("<string>");
            for c in arg.chars() {
                match c {
                    '&' => plist.push_str("&amp;"),
                    '<' => plist.push_str("&lt;"),
                    '>' => plist.push_str("&gt;"),
                    '\"' => plist.push_str("&#34;"),
                    '\'' => plist.push_str("&#39;"),
                    '\t' => plist.push_str("&#x9;"),
                    '\n' => plist.push_str("&#xA;"),
                    '\r' => plist.push_str("&#xD;"),
                    _ => plist.push(c),
                }
            }
            plist.push_str("</string>");
        }
        plist.push_str("</array><key>RunAtLoad</key><true/><key>KeepAlive</key><false/><key>ExitTimeOut</key><integer>5</integer><key>Umask</key><integer>63</integer><key>WorkingDirectory</key><string>/</string><key>StandardOutPath</key><string>/dev/null</string><key>StandardErrorPath</key><string>/dev/null</string></dict></plist>");
        plist
    }
    fn launch(args: &[&str], cancel: RawFd) -> Result<(ExitStatus, Vec<u8>), Error> {
        let mut cmd = Command::new("/bin/launchctl");
        cmd.args(args)
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("LC_ALL", "C")
            .env("HOME", std::env::var_os("HOME").unwrap_or_default());
        let mut bytes = Vec::new();
        let status = crate::process::run(cmd, cancel, Duration::from_secs(8), 64 << 10, &mut bytes)
            .map_err(|_| Error::Unavailable)?;
        Ok((status, bytes))
    }
    fn parse(bytes: &[u8], target: &str) -> Result<Job, Error> {
        let data = std::str::from_utf8(bytes)
            .map_err(|_| Error::Conflict)?
            .trim();
        let mut lines = data.split('\n');
        if lines.next() != Some(&format!("{target} = {{")) || lines.next_back() != Some("}") {
            return Err(Error::Conflict);
        }
        let (mut path, mut pid, mut args) = (None, None, None);
        let mut in_args = false;
        for line in lines {
            if in_args {
                if line == "\t}" {
                    in_args = false;
                } else {
                    let arg = line
                        .strip_prefix("\t\t")
                        .filter(|a| !a.starts_with('\t'))
                        .ok_or(Error::Conflict)?;
                    args.get_or_insert_with(Vec::new).push(arg.to_owned());
                }
                continue;
            }
            if line == "\targuments = {" {
                if args.replace(Vec::new()).is_some() {
                    return Err(Error::Conflict);
                }
                in_args = true;
            }
            if let Some(p) = line.strip_prefix("\tpath = ")
                && path.replace(p.into()).is_some()
            {
                return Err(Error::Conflict);
            }
            if let Some(v) = line.strip_prefix("\tpid = ") {
                let n = v
                    .parse::<i32>()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or(Error::Conflict)?;
                if pid.replace(n).is_some() {
                    return Err(Error::Conflict);
                }
            }
        }
        if in_args {
            return Err(Error::Conflict);
        }
        Ok(Job {
            present: true,
            path: path.ok_or(Error::Conflict)?,
            pid: pid.unwrap_or(0),
            args: args.ok_or(Error::Conflict)?,
        })
    }
    pub fn action(operation: &str, root: &Path, digest: &str, cancel: RawFd) -> Result<Job, Error> {
        let domain = format!("gui/{}", unsafe { libc::geteuid() });
        let target = format!("{domain}/{LABEL}");
        match operation {
            "inspect" => {
                let old = format!(
                    "{domain}/com.data-mate.dev.{}",
                    digest.get(..16).ok_or(Error::Conflict)?
                );
                match launch(&["print", &old], cancel)?.0.code() {
                    Some(113) => {}
                    Some(0) => return Err(Error::Conflict),
                    _ => return Err(Error::Unavailable),
                }
                let (status, bytes) = launch(&["print", &target], cancel)?;
                match status.code() {
                    Some(113) => Ok(Job::default()),
                    Some(0) => parse(&bytes, &target),
                    _ => Err(Error::Unavailable),
                }
            }
            "bootstrap" => {
                let file = root.join("service.plist");
                if launch(
                    &["bootstrap", &domain, file.to_str().ok_or(Error::Conflict)?],
                    cancel,
                )
                .is_ok_and(|v| v.0.success())
                {
                    Ok(Job::default())
                } else {
                    Err(Error::Startup)
                }
            }
            "bootout" => {
                if launch(&["bootout", &target], cancel)?.0.success() {
                    Ok(Job::default())
                } else {
                    Err(Error::Unavailable)
                }
            }
            _ => Err(Error::Conflict),
        }
    }
}

pub fn definition(args: &[String]) -> Vec<u8> {
    #[cfg(target_os = "macos")]
    let bytes = darwin::definition(args).into_bytes();
    #[cfg(target_os = "linux")]
    let bytes = {
        #[derive(Serialize)]
        struct Definition<'a> {
            unit: &'static str,
            args: &'a [String],
        }
        serde_json::to_vec(&Definition {
            unit: "com.data-mate.service",
            args,
        })
        .unwrap()
    };
    bytes
}

/// Inspect the account's service or start/stop its checked job.
pub fn action(
    op: &str,
    root: &data_mate_storage::Root,
    args: &[String],
    cancel: std::os::fd::BorrowedFd<'_>,
) -> Result<Job, Error> {
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        let _ = args;
        darwin::action(op, &root.path, &root.digest, cancel.as_raw_fd())
    }
    #[cfg(target_os = "linux")]
    {
        systemd::run(op, &root.path, args, cancel, None)
    }
}
