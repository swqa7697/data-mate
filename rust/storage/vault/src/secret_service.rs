//! Bounded keyset operations on the account's authenticated local D-Bus connection.

use crate::MAX_KEYSET;
use futures_util::StreamExt;
use serde::{Serialize, de::DeserializeOwned};
use std::{collections::HashMap, os::fd::BorrowedFd, time::Duration};
use tokio::time::{sleep, timeout};
use zbus::{
    Connection,
    zvariant::{DynamicType, OwnedObjectPath as Path, OwnedValue, Type, Value},
};
use zeroize::Zeroizing;

const BUS: &str = "org.freedesktop.DBus";
const ROOT: &str = "/org/freedesktop/secrets";
const PROVIDER: &str = "org.freedesktop.secrets";
const SERVICE: &str = "org.freedesktop.Secret.Service";
const COLLECTION: &str = "org.freedesktop.Secret.Collection";
const ITEM: &str = "org.freedesktop.Secret.Item";
const PROMPT: &str = "org.freedesktop.Secret.Prompt";
const GNOME: &str = "org.gnome.keyring.InternalUnsupportedGuiltRiddenInterface";
const MAX_PASSWORD: usize = 128 << 10;

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Error {
    Missing = 1,
    Denied = 2,
    Locked = 3,
    Unavailable = 5,
    ProviderUnavailable = 6,
    Password = 7,
    Terminal = 8,
    UserBus = 9,
    Unsupported = 10,
    ProviderChanged = 11,
    Cancelled = 12,
    Timeout = 13,
}

type Result<T> = std::result::Result<T, Error>;
type Secret = (Path, Vec<u8>, Vec<u8>, String);
fn method_error(e: &zbus::Error) -> Option<&str> {
    match e {
        zbus::Error::MethodError(name, _, _) => Some(name.as_str()),
        _ => None,
    }
}
impl From<zbus::Error> for Error {
    fn from(e: zbus::Error) -> Self {
        match method_error(&e) {
            Some("org.freedesktop.Secret.Error.IsLocked") => Self::Locked,
            Some("org.freedesktop.DBus.Error.AccessDenied") => Self::Denied,
            Some("org.freedesktop.Secret.Error.NoSuchObject") => Self::Missing,
            Some("org.gnome.keyring.Error.Denied") => Self::Password,
            _ => Self::Unavailable,
        }
    }
}
async fn call<B: Serialize + DynamicType, R: DeserializeOwned + Type>(
    conn: &Connection,
    dest: &str,
    path: &str,
    interface: &str,
    method: &str,
    body: &B,
) -> zbus::Result<R> {
    conn.call_method(Some(dest), path, Some(interface), method, body)
        .await?
        .body()
        .deserialize()
}
async fn bus<B: Serialize + DynamicType, R: DeserializeOwned + Type>(
    conn: &Connection,
    method: &str,
    body: &B,
) -> zbus::Result<R> {
    call(conn, BUS, "/org/freedesktop/DBus", BUS, method, body).await
}

pub type PasswordPrompt<'a> = dyn Fn(bool, u8) -> Result<Zeroizing<Vec<u8>>> + 'a;
pub struct Request<'a> {
    pub account: &'a str,
    pub interactive: bool,
    pub operation: Operation<'a>,
    pub password: &'a PasswordPrompt<'a>,
}
pub enum Operation<'a> {
    Load,
    CreateIfAbsent(&'a [u8]),
    Delete,
    PrepareDelete,
}
struct Session<'a> {
    conn: Connection,
    owner: String,
    collection: Path,
    session: Path,
    req: &'a Request<'a>,
    active_prompt: &'a std::cell::RefCell<Option<(Connection, String, Path)>>,
}

impl<'a> Session<'a> {
    async fn open(
        conn: Connection,
        req: &'a Request<'a>,
        active_prompt: &'a std::cell::RefCell<Option<(Connection, String, Path)>>,
    ) -> Result<Self> {
        let name = format!("io.github.swqa7697.DataMate.Keyset.k{}", req.account);
        let acquired: u32 = bus(&conn, "RequestName", &(name, 4u32)).await?;
        if acquired != 1 {
            return Err(Error::Unavailable);
        }
        let owner: String = match bus(&conn, "GetNameOwner", &(PROVIDER,)).await {
            Ok(v) => v,
            Err(e) if method_error(&e) == Some("org.freedesktop.DBus.Error.NameHasNoOwner") => {
                bus::<_, u32>(&conn, "StartServiceByName", &(PROVIDER, 0u32))
                    .await
                    .map_err(|_| Error::ProviderUnavailable)?;
                bus(&conn, "GetNameOwner", &(PROVIDER,)).await?
            }
            Err(e) => return Err(e.into()),
        };
        if !owner.starts_with(':') {
            return Err(Error::ProviderChanged);
        }
        let collection: Path =
            call(&conn, &owner, ROOT, SERVICE, "ReadAlias", &("default",)).await?;
        let (_, session): (OwnedValue, Path) = call(
            &conn,
            &owner,
            ROOT,
            SERVICE,
            "OpenSession",
            &("plain", Value::from("")),
        )
        .await?;
        if session.as_str() == "/" {
            return Err(Error::Unavailable);
        }
        let mut s = Self {
            conn,
            owner,
            collection,
            session,
            req,
            active_prompt,
        };
        if s.collection.as_str() == "/" {
            if !matches!(req.operation, Operation::CreateIfAbsent(_)) {
                return Err(Error::Missing);
            }
            s.create_collection().await?;
        }
        let transient: Path = s.alias("session").await?;
        if s.collection.as_str() == "/"
            || s.collection.as_str() == "/org/freedesktop/secrets/collection/session"
            || s.collection == transient
        {
            return Err(Error::Unavailable);
        }
        s.check_owner().await?;
        Ok(s)
    }
    async fn call<B: Serialize + DynamicType, R: DeserializeOwned + Type>(
        &self,
        path: &str,
        iface: &str,
        method: &str,
        body: &B,
    ) -> zbus::Result<R> {
        call(&self.conn, &self.owner, path, iface, method, body).await
    }
    async fn alias(&self, name: &str) -> Result<Path> {
        Ok(self.call(ROOT, SERVICE, "ReadAlias", &(name,)).await?)
    }
    async fn check_owner(&self) -> Result<()> {
        let current: String = bus(&self.conn, "GetNameOwner", &(PROVIDER,))
            .await
            .map_err(|_| Error::ProviderChanged)?;
        if current != self.owner {
            return Err(Error::ProviderChanged);
        }
        Ok(())
    }
    async fn prop(&self, path: &str, iface: &str, name: &str) -> Result<OwnedValue> {
        Ok(self
            .call(
                path,
                "org.freedesktop.DBus.Properties",
                "Get",
                &(iface, name),
            )
            .await?)
    }
    async fn locked(&self) -> Result<bool> {
        bool::try_from(
            self.prop(self.collection.as_str(), COLLECTION, "Locked")
                .await?,
        )
        .map_err(|_| Error::Unavailable)
    }
    async fn capability(&self, method: &str) -> Result<(bool, bool)> {
        let xml: String = match self
            .call(
                ROOT,
                "org.freedesktop.DBus.Introspectable",
                "Introspect",
                &(),
            )
            .await
        {
            Ok(s) => s,
            Err(e)
                if matches!(
                    method_error(&e),
                    Some(
                        "org.freedesktop.DBus.Error.UnknownMethod"
                            | "org.freedesktop.DBus.Error.UnknownInterface"
                    )
                ) =>
            {
                return Ok((false, false));
            }
            Err(e) => return Err(e.into()),
        };
        if xml.len() > 1 << 20 {
            return Err(Error::Unavailable);
        }
        let doc = zbus_xml::Node::from_reader(xml.as_bytes()).map_err(|_| Error::Unavailable)?;
        if let Some(iface) = doc.interfaces().iter().find(|i| i.name().as_str() == GNOME) {
            if let Some(m) = iface.methods().iter().find(|m| m.name().as_str() == method) {
                let mut input = String::new();
                let mut output = String::new();
                for a in m.args() {
                    let target = if a.direction() == Some(zbus_xml::ArgDirection::Out) {
                        &mut output
                    } else {
                        &mut input
                    };
                    target.push_str(&a.ty().to_string());
                }
                return Ok((
                    match method {
                        "UnlockWithMasterPassword" => input == "o(oayays)" && output.is_empty(),
                        "CreateWithMasterPassword" => input == "a{sv}(oayays)" && output == "o",
                        _ => false,
                    },
                    true,
                ));
            }
            return Ok((false, true));
        }
        Ok((false, false))
    }
    async fn prompt(&self, path: Path) -> Result<()> {
        if path.as_str() == "/" {
            return Ok(());
        }
        if !self.req.interactive {
            return Err(Error::Locked);
        }
        let proxy =
            zbus::Proxy::new(&self.conn, self.owner.as_str(), path.as_str(), PROMPT).await?;
        let mut signals = proxy.receive_signal("Completed").await?;
        *self.active_prompt.borrow_mut() =
            Some((self.conn.clone(), self.owner.clone(), path.clone()));
        self.call::<_, ()>(path.as_str(), PROMPT, "Prompt", &("",))
            .await?;
        let message = signals.next().await.ok_or(Error::Unavailable)?;
        let (dismissed, _): (bool, OwnedValue) = message.body().deserialize()?;
        self.active_prompt.borrow_mut().take();
        if dismissed {
            Err(Error::Denied)
        } else {
            Ok(())
        }
    }
    fn password(&self, create: bool, attempt: u8) -> Result<Zeroizing<Vec<u8>>> {
        if !self.req.interactive {
            return Err(Error::Terminal);
        }
        let value = (self.req.password)(create, attempt)?;
        if value.is_empty() || value.len() > MAX_PASSWORD || std::str::from_utf8(&value).is_err() {
            return Err(Error::Password);
        }
        Ok(value)
    }
    async fn unlock(&self) -> Result<()> {
        if !self.locked().await? {
            return Ok(());
        }
        if !self.req.interactive {
            return Err(Error::Locked);
        }
        let (supported, gnome) = self.capability("UnlockWithMasterPassword").await?;
        if supported {
            for i in 1..=3 {
                let pass = match self.password(false, i) {
                    Err(Error::Password) => continue,
                    other => other?,
                };
                self.check_owner().await?;
                if self.alias("default").await? != self.collection {
                    return Err(Error::ProviderChanged);
                }
                if !self.locked().await? {
                    return Ok(());
                }
                let secret = (
                    &self.session,
                    Vec::<u8>::new(),
                    pass.as_slice(),
                    "text/plain",
                );
                match self
                    .call::<_, ()>(
                        ROOT,
                        GNOME,
                        "UnlockWithMasterPassword",
                        &(&self.collection, secret),
                    )
                    .await
                {
                    Ok(()) => {
                        self.check_owner().await?;
                        if !self.locked().await? {
                            return Ok(());
                        }
                    }
                    Err(e) if method_error(&e) == Some("org.gnome.keyring.Error.Denied") => (),
                    Err(e) => return Err(e.into()),
                }
            }
            return Err(Error::Password);
        }
        if gnome {
            return Err(Error::Unsupported);
        }
        let (_, prompt): (Vec<Path>, Path) = self
            .call(ROOT, SERVICE, "Unlock", &(vec![&self.collection],))
            .await?;
        self.prompt(prompt).await?;
        if self.locked().await? {
            Err(Error::Locked)
        } else {
            Ok(())
        }
    }
    async fn create_collection(&mut self) -> Result<()> {
        if !self.capability("CreateWithMasterPassword").await?.0 {
            return Err(Error::Unsupported);
        }
        let name = "io.github.swqa7697.DataMate.KeyringSetup";
        loop {
            let reply: u32 = bus(&self.conn, "RequestName", &(name, 4u32)).await?;
            if reply == 1 {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
        let result = self.create_default().await;
        let _ = timeout(
            Duration::from_secs(1),
            bus::<_, u32>(&self.conn, "ReleaseName", &(name,)),
        )
        .await;
        result
    }
    async fn read_default(&mut self) -> Result<bool> {
        self.check_owner().await?;
        self.collection = self.alias("default").await?;
        Ok(self.collection.as_str() != "/")
    }
    async fn create_default(&mut self) -> Result<()> {
        if self.read_default().await? {
            return Ok(());
        }
        let pass = self.password(true, 1)?;
        if self.read_default().await? {
            return Ok(());
        }
        let props = HashMap::from([(
            "org.freedesktop.Secret.Collection.Label",
            Value::from("Data Mate"),
        )]);
        let secret = (
            &self.session,
            Vec::<u8>::new(),
            pass.as_slice(),
            "text/plain",
        );
        let created: Path = self
            .call(ROOT, GNOME, "CreateWithMasterPassword", &(props, secret))
            .await?;
        if matches!(
            created.as_str(),
            "/" | "/org/freedesktop/secrets/collection/session"
        ) {
            return Err(Error::Unavailable);
        }
        if self.read_default().await? {
            return Ok(());
        }
        self.call::<_, ()>(ROOT, SERVICE, "SetAlias", &("default", &created))
            .await?;
        if !self.read_default().await? || self.collection != created {
            return Err(Error::ProviderChanged);
        }
        if self.locked().await? {
            return Err(Error::Locked);
        }
        Ok(())
    }
    fn attrs(&self) -> HashMap<&str, &str> {
        HashMap::from([
            ("application", "io.github.swqa7697.data-mate"),
            ("account", self.req.account),
        ])
    }
    async fn find(&self) -> Result<Path> {
        let items: Vec<Path> = self
            .call(
                self.collection.as_str(),
                COLLECTION,
                "SearchItems",
                &(self.attrs(),),
            )
            .await?;
        if items.is_empty() {
            return Err(Error::Missing);
        }
        let [path] = items.as_slice() else {
            return Err(Error::Unavailable);
        };
        if !path
            .as_str()
            .strip_prefix(self.collection.as_str())
            .is_some_and(|s| s.starts_with('/'))
        {
            return Err(Error::Unavailable);
        }
        self.unlock().await?;
        let mut attrs = HashMap::<String, String>::try_from(
            self.prop(path.as_str(), ITEM, "Attributes").await?,
        )
        .map_err(|_| Error::Unavailable)?;
        attrs.remove("xdg:schema");
        if attrs.len() != 2
            || !self
                .attrs()
                .iter()
                .all(|(k, v)| attrs.get(*k).is_some_and(|s| s == v))
        {
            return Err(Error::Unavailable);
        }
        Ok(path.clone())
    }
    async fn load(&self, path: &Path) -> Result<Zeroizing<Vec<u8>>> {
        self.unlock().await?;
        let (session, params, bytes, _): Secret = self
            .call(path.as_str(), ITEM, "GetSecret", &(&self.session,))
            .await?;
        let bytes = Zeroizing::new(bytes);
        if session != self.session
            || !params.is_empty()
            || bytes.is_empty()
            || bytes.len() > MAX_KEYSET
        {
            return Err(Error::Unavailable);
        }
        self.check_owner().await?;
        Ok(bytes)
    }
    async fn execute(&self) -> Result<Zeroizing<Vec<u8>>> {
        match (&self.req.operation, self.find().await) {
            (Operation::Delete | Operation::PrepareDelete, Err(Error::Missing))
            | (Operation::PrepareDelete, Ok(_)) => Ok(Zeroizing::new(Vec::new())),
            (Operation::Load | Operation::CreateIfAbsent(_), Ok(path)) => self.load(&path).await,
            (Operation::CreateIfAbsent(key), Err(Error::Missing)) => {
                self.unlock().await?;
                let props = HashMap::from([
                    (
                        "org.freedesktop.Secret.Item.Label",
                        Value::from("Data Mate installation keyset"),
                    ),
                    (
                        "org.freedesktop.Secret.Item.Attributes",
                        Value::from(self.attrs()),
                    ),
                ]);
                let secret = (
                    &self.session,
                    Vec::<u8>::new(),
                    *key,
                    "application/octet-stream",
                );
                let (_, prompt): (Path, Path) = self
                    .call(
                        self.collection.as_str(),
                        COLLECTION,
                        "CreateItem",
                        &(props, secret, false),
                    )
                    .await?;
                self.prompt(prompt).await?;
                self.load(&self.find().await?).await
            }
            (Operation::Delete, Ok(path)) => {
                self.unlock().await?;
                let prompt: Path = self.call(path.as_str(), ITEM, "Delete", &()).await?;
                self.prompt(prompt).await?;
                match self.find().await {
                    Err(Error::Missing) => Ok(Zeroizing::new(Vec::new())),
                    Err(e) => Err(e),
                    Ok(_) => Err(Error::Unavailable),
                }
            }
            (_, Err(e)) => Err(e),
        }
    }
}

/// Access the persistent default collection. A closed cancellation pipe interrupts outstanding calls.
pub async fn access(req: Request<'_>, cancel: BorrowedFd<'_>) -> Result<Zeroizing<Vec<u8>>> {
    run(req, cancel, None).await
}
async fn run(
    req: Request<'_>,
    cancel: BorrowedFd<'_>,
    socket: Option<std::os::unix::net::UnixStream>,
) -> Result<Zeroizing<Vec<u8>>> {
    if req.account.len() != 64
        || !req
            .account
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(Error::Unavailable);
    }
    if let Operation::CreateIfAbsent(v) = req.operation
        && (v.is_empty() || v.len() > MAX_KEYSET)
    {
        return Err(Error::Unavailable);
    }
    let active = std::cell::RefCell::new(None);
    // SAFETY: The caller retains the read descriptor until deregistration. No read syscall can block this task.
    let cancellation =
        unsafe { tokio::io::unix::AsyncFd::register(cancel) }.map_err(|_| Error::Unavailable)?;
    let work = async {
        let conn = timeout(Duration::from_secs(5), data_mate_user_bus::connect(socket))
            .await
            .map_err(|_| Error::UserBus)?
            .map_err(|_| Error::UserBus)?;
        Session::open(conn, &req, &active).await?.execute().await
    };
    let result = tokio::select! {biased; _=cancellation.readable()=>Err(Error::Cancelled),r=timeout(Duration::from_secs(300),work)=>r.unwrap_or(Err(Error::Timeout))};
    if let Some((conn, owner, path)) = active.into_inner() {
        let _ = timeout(
            Duration::from_secs(1),
            call::<_, ()>(&conn, &owner, path.as_str(), PROMPT, "Dismiss", &()),
        )
        .await;
    }
    result
}

#[cfg(test)]
mod native_test;

#[cfg(test)]
mod boundary_test;

#[cfg(test)]
mod test_bus;
