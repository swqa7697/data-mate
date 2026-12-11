//! Synthetic provider replies exercise identity, session, item and byte bounds.
use super::test_bus::Bus;
use super::{Error, Operation, Request, Secret, run};
use std::{
    collections::HashMap,
    os::fd::AsFd,
    sync::{Arc, Mutex},
};
use zbus::zvariant::{OwnedObjectPath as Path, OwnedValue, Value};
const COLLECTION: &str = "/org/freedesktop/secrets/collection/vault";
const SESSION: &str = "/org/freedesktop/secrets/session/one";
const ITEM: &str = "/org/freedesktop/secrets/collection/vault/one";
type Scenario = Arc<Mutex<&'static str>>;
fn path(value: &str) -> Path {
    Path::try_from(value).unwrap()
}
struct Service(Scenario);
#[zbus::interface(name = "org.freedesktop.Secret.Service")]
impl Service {
    fn read_alias(&self, alias: &str) -> Path {
        if alias == "session" || *self.0.lock().unwrap() == "session collection" {
            path("/org/freedesktop/secrets/collection/transient")
        } else {
            path(COLLECTION)
        }
    }
    fn open_session(&self, _algorithm: &str, _input: Value<'_>) -> (OwnedValue, Path) {
        (false.into(), path(SESSION))
    }
}
struct Collection(Scenario);
#[zbus::interface(name = "org.freedesktop.Secret.Collection")]
impl Collection {
    #[zbus(property)]
    fn locked(&self) -> bool {
        *self.0.lock().unwrap() == "locked"
    }
    fn search_items(&self, _attrs: HashMap<String, String>) -> Vec<Path> {
        match *self.0.lock().unwrap() {
            "ambiguous" => vec![path(ITEM), path(ITEM)],
            "missing" => vec![],
            "foreign path" => vec![path("/different/item")],
            _ => vec![path(ITEM)],
        }
    }
}
struct Item(Scenario);
#[zbus::interface(name = "org.freedesktop.Secret.Item")]
impl Item {
    #[zbus(property)]
    fn attributes(&self) -> HashMap<String, String> {
        let mut attrs = HashMap::from([
            ("application".into(), "io.github.swqa7697.data-mate".into()),
            ("account".into(), "a".repeat(64)),
        ]);
        match *self.0.lock().unwrap() {
            "wrong account" => {
                attrs.insert("account".into(), "b".repeat(64));
            }
            "unexpected attribute" => {
                attrs.insert("unknown".into(), "unrelated".into());
            }
            _ => {}
        }
        attrs
    }
    fn get_secret(&self, session: Path) -> Secret {
        let s = *self.0.lock().unwrap();
        (
            if s == "wrong session" {
                path("/foreign")
            } else {
                session
            },
            if s == "parameters" { vec![1] } else { vec![] },
            if s == "oversized" {
                vec![1; crate::MAX_KEYSET + 1]
            } else {
                b"synthetic".to_vec()
            },
            "application/octet-stream".into(),
        )
    }
}
#[test]
fn private_bus_rejects_unsafe_provider_replies() {
    let bus = Bus::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let scenario = Arc::new(Mutex::new("valid"));
        let conn = data_mate_user_bus::connect(Some(bus.socket()))
            .await
            .unwrap();
        let server = conn.object_server();
        server
            .at(super::ROOT, Service(scenario.clone()))
            .await
            .unwrap();
        server
            .at(COLLECTION, Collection(scenario.clone()))
            .await
            .unwrap();
        server.at(ITEM, Item(scenario.clone())).await.unwrap();
        conn.request_name(super::PROVIDER).await.unwrap();
        let (send, _keep) = std::io::pipe().unwrap();
        let account = "a".repeat(64);
        for (name, error) in [
            ("valid", None),
            ("ambiguous", Some(Error::Unavailable)),
            ("wrong account", Some(Error::Unavailable)),
            ("unexpected attribute", Some(Error::Unavailable)),
            ("wrong session", Some(Error::Unavailable)),
            ("oversized", Some(Error::Unavailable)),
            ("parameters", Some(Error::Unavailable)),
            ("foreign path", Some(Error::Unavailable)),
            ("session collection", Some(Error::Unavailable)),
            ("locked", Some(Error::Locked)),
            ("missing", Some(Error::Missing)),
        ] {
            *scenario.lock().unwrap() = name;
            let got = run(
                Request {
                    account: &account,
                    interactive: false,
                    operation: Operation::Load,
                    password: &|_, _| panic!("unattended access prompted"),
                },
                send.as_fd(),
                Some(bus.socket()),
            )
            .await;
            match error {
                Some(want) => assert_eq!(got.unwrap_err(), want, "{name}"),
                None => assert_eq!(*got.unwrap(), b"synthetic"),
            }
        }
    });
}
