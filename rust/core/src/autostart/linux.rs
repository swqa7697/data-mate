use super::{Error, Result, Task};
use std::{
    fs, io,
    os::{
        fd::{AsFd, BorrowedFd},
        unix::fs::MetadataExt,
    },
    path::{Path, PathBuf},
    time::Duration,
};
use zbus::{
    proxy::{CacheProperties, MethodFlags},
    zvariant::OwnedValue,
};
pub(super) const UNIT: &str = "com.data-mate.autostart.service";

pub(super) fn valid_directory(_: &Path, dir: &Path) -> bool {
    let Some(s) = dir.to_str() else { return false };
    let Some(base) = s.strip_suffix("/systemd/user") else {
        return false;
    };
    if !dir.is_absolute()
        || s.contains(['\0', '\r', '\n', '\t'])
        || s.contains("//")
        || s.split('/').any(|c| matches!(c, "." | ".."))
    {
        return false;
    }
    !matches!(
        base,
        "" | "/etc"
            | "/etc/xdg"
            | "/run"
            | "/lib"
            | "/usr/lib"
            | "/usr/local/lib"
            | "/usr/share"
            | "/usr/local/share"
    ) && Path::new(base).parent() != Some(Path::new("/run/user"))
}
pub(super) fn task(dir: &Path, exe: &Path, id: &str) -> Result<Task> {
    let exe = data_mate_storage::quoted(&exe.to_str().ok_or(Error::Conflict)?.replace('%', "%%"));
    let definition = format!(
        r#"[Unit]
Description=Start Data Mate MCP at user login
After=default.target

[Service]
Type=oneshot
ExecStart=:/bin/sh -c 'exec "$0" "$@"' {exe} __autostart --installation {id}
Restart=no
UMask=0077

[Install]
WantedBy=default.target
"#
    );
    Ok(Task {
        path: dir.join(UNIT),
        link: Some(dir.join("default.target.wants").join(UNIT)),
        definition,
    })
}
fn same(mut a: &Path, mut b: &Path) -> bool {
    while a != b {
        match fs::metadata(a) {
            Ok(m) => {
                return m.is_dir()
                    && fs::metadata(b).is_ok_and(|n| m.ino() == n.ino() && m.dev() == n.dev());
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return false,
        }
        if a.file_name() != b.file_name()
            || !matches!(fs::metadata(b),Err(e) if e.kind()==io::ErrorKind::NotFound)
        {
            return false;
        }
        let (Some(parent_a), Some(parent_b)) = (a.parent(), b.parent()) else {
            return false;
        };
        a = parent_a;
        b = parent_b;
    }
    true
}
pub(super) fn user_directory(home: &Path, paths: Option<&[PathBuf]>) -> Result<PathBuf> {
    let mut dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".config"))
        .join("systemd/user");
    if let Some(paths) = paths {
        let mut found = None::<PathBuf>;
        for p in paths {
            let Some(s) = p
                .to_str()
                .and_then(|s| s.strip_suffix("/systemd/user.control"))
            else {
                continue;
            };
            let candidate = Path::new(s).join("systemd/user");
            if !valid_directory(home, &candidate) || paths.contains(&p.with_file_name("transient"))
            {
                continue;
            }
            if found.as_ref().is_some_and(|old| !same(old, &candidate)) {
                return Err(Error::Conflict);
            }
            found = Some(candidate);
        }
        if let Some(p) = found {
            dir = p;
        }
        if !paths.iter().any(|p| same(p, &dir)) {
            return Err(Error::Conflict);
        }
    }
    if !valid_directory(home, &dir) {
        return Err(Error::Conflict);
    }
    Ok(dir)
}
fn absent(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => Err(Error::Conflict),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}
pub(super) fn check_paths(home: &Path, paths: Option<&[PathBuf]>, task_dir: &Path) -> Result<()> {
    let dir = user_directory(home, paths)?;
    if !same(&dir, task_dir) {
        return Err(Error::Conflict);
    }
    for p in paths.unwrap_or_default() {
        absent(&p.join(format!("{UNIT}.d")))?;
        if !same(p, &dir) {
            absent(&p.join(UNIT))?;
        }
    }
    Ok(())
}
fn property(name: &str, cancel: i32, timeout: Duration) -> Result<Option<OwnedValue>> {
    let socket = format!("/run/user/{}/systemd/private", unsafe { libc::geteuid() });
    match fs::symlink_metadata(socket) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Error::Unavailable),
        Ok(_) => {}
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| Error::Unavailable)?;
    rt.block_on(async{
        let query=async{
            let bus=data_mate_user_bus::connect(None).await.map_err(|_|Error::Unavailable)?;
            let proxy=zbus::proxy::Builder::<zbus::Proxy>::new(&bus)
                .destination("org.freedesktop.systemd1").map_err(|_|Error::Unavailable)?
                .path("/org/freedesktop/systemd1").map_err(|_|Error::Unavailable)?
                .interface("org.freedesktop.DBus.Properties").map_err(|_|Error::Unavailable)?
                .cache_properties(CacheProperties::No).build().await.map_err(|_|Error::Unavailable)?;
            proxy.call_with_flags("Get",MethodFlags::NoAutoStart.into(),&("org.freedesktop.systemd1.Manager",name)).await.map_err(|_|Error::Unavailable)
        };
        let stop=async{
            if cancel>=0 {
                let fd=unsafe{BorrowedFd::borrow_raw(cancel)};
                let poll=unsafe{tokio::io::unix::AsyncFd::register(fd.as_fd())}.map_err(|_|Error::Unavailable)?;
                let _ready=poll.readable().await.map_err(|_|Error::Unavailable)?;
            }else{std::future::pending::<()>().await;}
            Err(Error::Unavailable)
        };
        tokio::select!{biased;v=stop=>v,r=tokio::time::timeout(timeout.min(Duration::from_secs(3)),query)=>r.map_err(|_|Error::Unavailable)?}
    })
}
fn paths(fd: i32, timeout: Duration) -> Result<Option<Vec<PathBuf>>> {
    let Some(value) = property("UnitPath", fd, timeout)? else {
        return Ok(None);
    };
    let paths = Vec::<String>::try_from(value).map_err(|_| Error::Unavailable)?;
    if paths.is_empty() {
        return Err(Error::Unavailable);
    }
    Ok(Some(paths.into_iter().map(PathBuf::from).collect()))
}
pub(super) fn directory(home: &Path, fd: i32, timeout: Duration) -> Result<PathBuf> {
    user_directory(home, paths(fd, timeout)?.as_deref())
}
pub(super) fn check(home: &Path, task: &Task, fd: i32, timeout: Duration) -> Result<()> {
    check_paths(
        home,
        paths(fd, timeout)?.as_deref(),
        task.path.parent().ok_or(Error::Conflict)?,
    )
}
pub(super) fn session(fd: i32, timeout: Duration) -> Result<String> {
    let Some(value) = property("UserspaceTimestamp", fd, timeout)? else {
        return Ok(String::new());
    };
    let n = u64::try_from(value).map_err(|_| Error::Unavailable)?;
    if n == 0 {
        return Err(Error::Unavailable);
    }
    Ok(n.to_string())
}
