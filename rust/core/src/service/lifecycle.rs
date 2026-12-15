use super::*;
use crate::client::runtime::SocketDir;
use data_mate_storage::{FILE_MISSING, Installation};
use std::{os::fd::AsFd, time::Instant};

fn foreign(root: &Root, j: &launcher::Job, cancel: BorrowedFd<'_>) -> Result<Option<Owner>> {
    if !j.present || j.path == root.path.join(DEFINITION) {
        return Ok(None);
    }
    if j.path.file_name().is_none_or(|n| n != DEFINITION) || j.path.as_os_str().len() > 4096 {
        return Err(Error::Conflict);
    }
    let directory = j.path.parent().ok_or(Error::Conflict)?;
    for prod in [false, true] {
        let Ok(other) = Root::resolve(prod, (!prod).then_some(directory), Path::new("")) else {
            continue;
        };
        if other.path != directory || !check_path(&other) {
            continue;
        }
        let Ok(store) = other.installation(true) else {
            continue;
        };
        let lease = store
            .read_lease(Some(cancel))
            .map_err(|_| Error::Conflict)?;
        let r = record(
            &other,
            lease.identity(),
            &lease
                .read("service.json", 4096)
                .map_err(|_| Error::Conflict)?,
        )
        .map_err(|_| Error::Conflict)?;
        if !r.matches(j)
            || lease.read(DEFINITION, 16384).map_err(|_| Error::Conflict)?
                != launcher::definition(&r.args())
            || client::file_hash(&r.executable).map_err(|_| Error::Conflict)? != r.build.fingerprint
        {
            return Err(Error::Conflict);
        }
        let quote = |p: &Path| format!("'{}'", p.to_string_lossy().replace('\'', "'\"'\"'"));
        let mut command = format!("{} mcp stop", quote(&r.executable));
        if !prod {
            command.push_str(" --root ");
            command.push_str(&quote(directory));
        }
        return Ok(Some(Owner {
            environment: r.identity.environment,
            root: other.path,
            installation: r.identity.installation,
            executable: r.executable,
            stop_command: command,
        }));
    }
    Err(Error::Conflict)
}
fn inspect_record(
    root: &Root,
    r: &Record,
    lease: &Lifecycle<'_, '_>,
    cancel: BorrowedFd<'_>,
) -> Result<launcher::Job> {
    let j = job(root, cancel)?;
    if j.present {
        if !r.matches(&j) {
            return Err(foreign(root, &j, cancel)?.map_or(Error::Conflict, Error::Owner));
        }
        if lease.read(DEFINITION, 16384).map_err(|_| Error::Conflict)?
            != launcher::definition(&r.args())
        {
            return Err(Error::Conflict);
        }
    }
    Ok(j)
}
fn stop_record(
    root: &Root,
    lease: &Lifecycle<'_, '_>,
    r: &Record,
    cancel: BorrowedFd<'_>,
) -> Result<()> {
    let j = match inspect_record(root, r, lease, cancel) {
        Ok(j) => j,
        Err(Error::Owner(_)) => launcher::Job::default(),
        Err(e) => return Err(e),
    };
    if j.present {
        let boot = launcher::action("bootout", root, &r.args(), cancel);
        let until = Instant::now() + Duration::from_secs(6);
        loop {
            let j = job(root, cancel)?;
            if !j.present {
                break;
            }
            if !r.matches(&j) {
                return Err(Error::Conflict);
            }
            if let Err(e) = boot {
                return Err(e.into());
            }
            if Instant::now() >= until {
                return Err(Error::Unavailable);
            }
            wait(cancel, Duration::from_millis(25))?;
        }
    }
    SocketDir::clear(&r.identity)?;
    for name in [
        format!("{DEFINITION}.tmp"),
        DEFINITION.into(),
        "service.json.tmp".into(),
        "service.json".into(),
    ] {
        lease.remove(&name)?;
    }
    Ok(())
}
pub fn stop_locked(root: &Root, lease: &Lifecycle<'_, '_>, cancel: BorrowedFd<'_>) -> Result<()> {
    match lease.read("service.json", 4096) {
        Ok(b) => stop_record(root, lease, &record(root, lease.identity(), &b)?, cancel),
        Err(FILE_MISSING) => {
            let j = job(root, cancel)?;
            if j.present && foreign(root, &j, cancel)?.is_none() {
                return Err(Error::Conflict);
            }
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}
fn probe(root: &Root, r: &Record, build: &Build, cancel: BorrowedFd<'_>) -> Result<client::Hello> {
    let data = serde_json::to_vec(r).map_err(|_| Error::State)?;
    let (_, hello) = client::connect(
        &data,
        &root.digest,
        build.clone(),
        "probe",
        cancel,
        Duration::from_secs(10),
    )?;
    Ok(hello)
}
pub fn ensure_locked(
    root: &Root,
    build: &Build,
    lease: &Lifecycle<'_, '_>,
    cancel: BorrowedFd<'_>,
) -> Result<Status> {
    let bound = lease.identity().executable.as_ref().ok_or(Error::State)?;
    if client::file_hash(bound)? != build.fingerprint {
        return Err(Error::Restart);
    }
    match lease.read("service.json", 4096) {
        Ok(b) => {
            let r = record(root, lease.identity(), &b)?;
            let j = inspect_record(root, &r, lease, cancel)?;
            if j.present && j.pid > 0 {
                let h = probe(root, &r, build, cancel)?;
                if h.pid != j.pid {
                    return Err(Error::Conflict);
                }
                if h.state != "running" {
                    return Err(Error::Startup);
                }
                return Ok(h.into());
            }
            stop_record(root, lease, &r, cancel)?;
        }
        Err(FILE_MISSING) => {
            let j = job(root, cancel)?;
            if j.present {
                return Err(foreign(root, &j, cancel)?.map_or(Error::Conflict, Error::Owner));
            }
        }
        Err(e) => return Err(e.into()),
    }
    let mut r = Record {
        protocol: 3,
        identity: identity(root, lease.identity()),
        build: build.clone(),
        nonce: data_mate_storage::new_id(),
        pid: 0,
        executable: bound.clone(),
    };
    SocketDir::prepare(&r.identity)?.remove_stale()?;
    r.save(lease)?;
    lease.replace(DEFINITION, &launcher::definition(&r.args()))?;
    let ready = (|| {
        if let Err(e) = launcher::action("bootstrap", root, &r.args(), cancel) {
            if let Ok(j) = job(root, cancel)
                && let Ok(Some(owner)) = foreign(root, &j, cancel)
            {
                return Err(Error::Owner(owner));
            }
            return Err(e.into());
        }
        let end = Instant::now() + Duration::from_secs(30);
        while Instant::now() < end {
            let j = inspect_record(root, &r, lease, cancel)?;
            if j.present && j.pid > 0 {
                match probe(root, &r, build, cancel) {
                    Ok(h) if h.pid != j.pid => return Err(Error::Conflict),
                    Ok(h) if h.state == "running" => {
                        r.pid = h.pid;
                        r.save(lease)?;
                        return Ok(h.into());
                    }
                    Err(e @ (Error::Conflict | Error::Restart | Error::Cancelled)) => {
                        return Err(e);
                    }
                    _ => {}
                }
            }
            wait(cancel, Duration::from_millis(50))?;
        }
        Err(Error::Startup)
    })();
    if ready.is_err() {
        let (wake, _hold) = std::io::pipe().map_err(|_| Error::Unavailable)?;
        stop_record(root, lease, &r, wake.as_fd())?;
        wait(cancel, Duration::ZERO)?;
    }
    ready
}
pub fn ensure_management(root: &Root, build: &Build, cancel: BorrowedFd<'_>) -> Result<Status> {
    if let Some(owner) = foreign(root, &job(root, cancel)?, cancel)? {
        return Err(Error::Owner(owner));
    }
    if !check_path(root) || root.preview().is_err() {
        return Err(Error::State);
    }
    let store = root.initialize(Some(cancel)).map_err(|_| Error::State)?;
    ensure_locked(root, build, &store.lifecycle(Some(cancel))?, cancel)
}
fn stopped(store: &Installation<'_>, cancel: BorrowedFd<'_>) -> Status {
    let mut s = status("stopped");
    let key = store
        .read_lease(Some(cancel))
        .and_then(|l| l.with_reader(|r| r.keyset()));
    s.keyset_state = match key {
        Err(_) => "unavailable",
        Ok(k) if k.phase.is_empty() => "absent",
        Ok(_) => "locked",
    }
    .into();
    s
}
pub fn stop(root: &Root, cancel: BorrowedFd<'_>) -> Result<Status> {
    let store = match root.installation(true) {
        Ok(s) => s,
        Err(FILE_MISSING) => {
            let j = job(root, cancel)?;
            if j.present && foreign(root, &j, cancel)?.is_none() {
                return Err(Error::Conflict);
            }
            return Ok(status("stopped"));
        }
        Err(_) => return Err(Error::State),
    };
    let lease = store.lifecycle(Some(cancel))?;
    stop_locked(root, &lease, cancel)?;
    crate::autostart::lifecycle::suppress(root, &lease, Some(cancel)).map_err(|_| Error::State)?;
    Ok(stopped(&store, cancel))
}
/// Return the passive status even when an ownership or configuration check fails.
pub fn inspect(root: &Root, build: &Build, cancel: BorrowedFd<'_>) -> (Status, Option<Error>) {
    let mut owner = None;
    let mut s = status("stale");
    let outcome = (|| {
        let j = job(root, cancel)?;
        owner = foreign(root, &j, cancel)?;
        let present = j.present && owner.is_none();
        let config = root.preview().map_err(|_| Error::State);
        let store = match root.installation(false) {
            Ok(v) => v,
            Err(FILE_MISSING) if !present => {
                s = status("stopped");
                return config.map(|_| ());
            }
            Err(_) => return Err(Error::State),
        };
        let lease = store.read_lease(Some(cancel)).map_err(|_| Error::State)?;
        let raw = lease.read("service.json", 4096);
        if raw.as_ref().err() == Some(&FILE_MISSING) && !present {
            drop(lease);
            s = stopped(&store, cancel);
            return config.map(|_| ());
        }
        let r = record(root, lease.identity(), &raw.map_err(|_| Error::State)?)?;
        drop(lease);
        if !present || j.pid == 0 {
            return config.map(|_| ());
        }
        if !r.matches(&j) {
            return Err(Error::Conflict);
        }
        let h = match probe(root, &r, build, cancel) {
            Ok(h) => h,
            Err(Error::Unavailable) if r.pid == 0 => {
                s = status("starting");
                return config.map(|_| ());
            }
            Err(e) => return Err(e),
        };
        if h.pid != j.pid {
            return Err(Error::Conflict);
        }
        if config.is_err() {
            s = status("degraded");
            return Err(Error::State);
        }
        if !matches!(h.state.as_str(), "running" | "degraded" | "stopped") {
            return Err(Error::State);
        }
        s = h.into();
        Ok(())
    })();
    s.blocking_owner = owner;
    (s, outcome.err())
}

pub fn clear_runtime_locked(root: &Root, lease: &Lifecycle<'_, '_>) -> Result<()> {
    lease.check()?;
    Ok(SocketDir::clear(&identity(root, lease.identity()))?)
}
