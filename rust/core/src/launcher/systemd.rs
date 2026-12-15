//! Transient units on the authenticated account bus. Never start or stop a unit by PID.
use super::{Error, Job};
use data_mate_storage::Root;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::HashMap,
    os::{
        fd::{AsFd, BorrowedFd},
        unix::net::UnixStream,
    },
    path::{Path, PathBuf},
    time::Duration,
};
use zbus::{
    Connection,
    zvariant::{DynamicType, OwnedObjectPath, OwnedValue, Type, Value},
};
const DEST: &str = "org.freedesktop.systemd1";
const MANAGER: &str = "org.freedesktop.systemd1.Manager";
const MANAGER_PATH: &str = "/org/freedesktop/systemd1";
const UNIT: &str = "com.data-mate.service";
type Properties = HashMap<String, OwnedValue>;
type Exec = (String, Vec<String>, bool, u64, u64, u64, u64, u32, i32, i32);

async fn call<B: Serialize + DynamicType, R: DeserializeOwned + Type>(
    conn: &Connection,
    path: &str,
    iface: &str,
    method: &str,
    body: &B,
) -> zbus::Result<R> {
    conn.call_method(Some(DEST), path, Some(iface), method, body)
        .await?
        .body()
        .deserialize()
}
async fn get_unit(conn: &Connection) -> Result<Option<OwnedObjectPath>, Error> {
    match call(conn, MANAGER_PATH, MANAGER, "GetUnit", &UNIT).await {
        Ok(p) => Ok(Some(p)),
        Err(zbus::Error::MethodError(name, _, _))
            if name.as_str() == "org.freedesktop.systemd1.NoSuchUnit" =>
        {
            Ok(None)
        }
        Err(_) => Err(Error::Unavailable),
    }
}
async fn properties(conn: &Connection, path: &str, iface: &str) -> Result<Properties, Error> {
    call(
        conn,
        path,
        "org.freedesktop.DBus.Properties",
        "GetAll",
        &iface,
    )
    .await
    .map_err(|_| Error::Unavailable)
}
fn extract<T: TryFrom<OwnedValue>>(p: &mut Properties, k: &str) -> Result<T, Error> {
    p.remove(k)
        .and_then(|v| T::try_from(v).ok())
        .ok_or(Error::Conflict)
}
fn validate(mut p: Properties) -> Result<Job, Error> {
    let value = p.remove("ExecStart").ok_or(Error::Conflict)?;
    if value.value_signature() != Vec::<Exec>::SIGNATURE {
        return Err(Error::Conflict);
    }
    let cmds: Vec<Exec> = value.try_into().map_err(|_| Error::Conflict)?;
    let [(exe, args, false, ..)] = cmds.as_slice() else {
        return Err(Error::Conflict);
    };
    let root = match &args[..] {
        [a, b, c, nonce, rest @ ..]
            if a == exe
                && Path::new(a).is_absolute()
                && b == "__service"
                && c == "--instance"
                && crate::client::canonical_uuid(nonce) =>
        {
            let (prod, override_path) = match rest {
                [] => (true, None),
                [flag, path] if flag == "--root" => (false, Some(Path::new(path))),
                _ => return Err(Error::Conflict),
            };
            let root = Root::resolve(prod, override_path, Path::new(exe))
                .map_err(|_| Error::Conflict)?
                .path;
            if root
                .as_os_str()
                .as_encoded_bytes()
                .iter()
                .any(|c| matches!(c, 0 | b'\r' | b'\n' | b'\t'))
            {
                return Err(Error::Conflict);
            }
            let base = if prod {
                root.as_path()
            } else {
                root.parent().unwrap_or(&root)
            };
            if base.join("bin/data-mate").as_os_str() != exe.as_str() {
                return Err(Error::Conflict);
            }
            root
        }
        _ => return Err(Error::Conflict),
    };
    for (k, want) in [
        ("Restart", "no"),
        ("Type", "exec"),
        ("WorkingDirectory", "/"),
        ("StandardOutput", "null"),
        ("StandardError", "null"),
    ] {
        if extract::<String>(&mut p, k)? != want {
            return Err(Error::Conflict);
        }
    }
    if extract::<u32>(&mut p, "UMask")? != 0o77
        || extract::<u64>(&mut p, "TimeoutStopUSec")? != 5_000_000
    {
        return Err(Error::Conflict);
    }
    let pid = i32::try_from(extract::<u32>(&mut p, "MainPID")?).map_err(|_| Error::Conflict)?;
    Ok(Job {
        present: true,
        pid,
        path: root.join("service.unit.json"),
        args: args.clone(),
    })
}
async fn snapshot(conn: &Connection) -> Result<Job, Error> {
    let Some(path) = get_unit(conn).await? else {
        return Ok(Job::default());
    };
    let mut p = properties(conn, path.as_str(), "org.freedesktop.systemd1.Unit").await?;
    if !extract::<bool>(&mut p, "Transient")? || extract::<String>(&mut p, "Id")? != UNIT {
        return Err(Error::Conflict);
    }
    validate(properties(conn, path.as_str(), "org.freedesktop.systemd1.Service").await?)
}
async fn inspect(conn: &Connection) -> Result<Job, Error> {
    let job = snapshot(conn).await;
    if job.is_err() && matches!(get_unit(conn).await, Ok(None)) {
        return Ok(Job::default());
    }
    job
}
async fn bootstrap(conn: &Connection, args: &[String]) -> Result<Job, Error> {
    let exe = args.first().ok_or(Error::Conflict)?;
    let props = vec![
        ("Description", Value::from("Data Mate")),
        ("Type", Value::from("exec")),
        (
            "ExecStart",
            Value::from(vec![(exe.as_str(), args.to_vec(), false)]),
        ),
        ("Restart", Value::from("no")),
        ("CollectMode", Value::from("inactive-or-failed")),
        ("UMask", Value::from(0o77u32)),
        ("WorkingDirectory", Value::from("/")),
        ("StandardOutput", Value::from("null")),
        ("StandardError", Value::from("null")),
        ("TimeoutStopUSec", Value::from(5_000_000u64)),
    ];
    type Auxiliary<'a> = Vec<(&'a str, Vec<(&'a str, Value<'a>)>)>;
    let _: OwnedObjectPath = call(
        conn,
        MANAGER_PATH,
        MANAGER,
        "StartTransientUnit",
        &(UNIT, "fail", props, Auxiliary::new()),
    )
    .await
    .map_err(|_| Error::Startup)?;
    Ok(Job::default())
}
#[derive(Deserialize)]
struct Request {
    operation: String,
    root: PathBuf,
    #[serde(default)]
    args: Vec<String>,
}
async fn action(req: Request, socket: Option<UnixStream>) -> Result<Job, Error> {
    let conn = data_mate_user_bus::connect(socket)
        .await
        .map_err(|_| Error::Unavailable)?;
    match req.operation.as_str() {
        "inspect" => inspect(&conn).await,
        "bootstrap" => bootstrap(&conn, &req.args).await,
        "bootout" => {
            let job = inspect(&conn).await?;
            if job.present {
                if job.path != req.root.join("service.unit.json") {
                    return Err(Error::Conflict);
                }
                let _: OwnedObjectPath =
                    call(&conn, MANAGER_PATH, MANAGER, "StopUnit", &(UNIT, "fail"))
                        .await
                        .map_err(|_| Error::Unavailable)?;
            }
            Ok(Job::default())
        }
        _ => Err(Error::Conflict),
    }
}

pub(super) fn run(
    op: &str,
    root: &Path,
    args: &[String],
    cancel: BorrowedFd<'_>,
    socket: Option<UnixStream>,
) -> Result<Job, Error> {
    let req = Request {
        operation: op.into(),
        root: root.to_owned(),
        args: args.to_vec(),
    };
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return Err(Error::Unavailable);
    };
    rt.block_on(async{
        let stop=unsafe{tokio::io::unix::AsyncFd::register(cancel.as_fd())}.map_err(|_|Error::Unavailable)?;
        tokio::select!{biased;_=stop.readable()=>Err(Error::Unavailable),r=tokio::time::timeout(Duration::from_secs(8),action(req,socket))=>r.unwrap_or(Err(Error::Unavailable))}
    })
}
