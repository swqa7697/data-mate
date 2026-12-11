//! Apply confirmed credential changes with the installation's exclusive state lease.
use crate::{Cipher, MAX_PLAINTEXT};
use data_mate_storage::{Ciphertext, Error as StorageError, Profile, Reader, Snapshot, WriteLease};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use zeroize::{Zeroize, Zeroizing};

#[derive(Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Secrets {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub password: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ssh_password: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ssh_private_key: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ssh_key_passphrase: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub proxy_password: String,
}

impl Drop for Secrets {
    fn drop(&mut self) {
        self.password.zeroize();
        self.ssh_password.zeroize();
        self.ssh_private_key.zeroize();
        self.ssh_key_passphrase.zeroize();
        self.proxy_password.zeroize();
    }
}
impl Secrets {
    /// Drivers receive the configured password, including an explicitly empty password.
    pub fn database_access(&self) -> serde_json::Value {
        serde_json::json!({
            "password":self.password,
            "ssh_password":self.ssh_password,
            "ssh_private_key":self.ssh_private_key,
            "ssh_key_passphrase":self.ssh_key_passphrase,
            "proxy_password":self.proxy_password
        })
    }

    fn valid(&self) -> bool {
        [
            &self.password,
            &self.ssh_password,
            &self.ssh_private_key,
            &self.ssh_key_passphrase,
            &self.proxy_password,
        ]
        .iter()
        .all(|v| v.len() <= 128 << 10)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Bundle {
    version: u8,
    secrets: Secrets,
}

#[derive(Deserialize, Default)]
#[serde(transparent)]
pub struct Patch(HashMap<String, String>);
impl Drop for Patch {
    fn drop(&mut self) {
        for secret in self.0.values_mut() {
            secret.zeroize()
        }
    }
}
impl Patch {
    pub fn complete(&self, profile: &Profile) -> bool {
        self.0.contains_key("password")
            && profile.transport.ssh.as_ref().is_none_or(|s| {
                self.0.contains_key(if s.auth == "key" {
                    "ssh_private_key"
                } else {
                    "ssh_password"
                })
            })
            && profile.transport.proxy.as_ref().is_none_or(|proxy| {
                proxy.username.is_none() || self.0.contains_key("proxy_password")
            })
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn apply(&self, secrets: &mut Secrets) -> Result<(), Error> {
        for (key, value) in &self.0 {
            let target = match key.as_str() {
                "password" => &mut secrets.password,
                "ssh_password" => &mut secrets.ssh_password,
                "ssh_private_key" => &mut secrets.ssh_private_key,
                "ssh_key_passphrase" => &mut secrets.ssh_key_passphrase,
                "proxy_password" => &mut secrets.proxy_password,
                _ => return Err(Error::Repair),
            };
            if value.len() > 128 << 10 {
                return Err(Error::Repair);
            }
            target.zeroize();
            target.clone_from(value);
        }
        Ok(())
    }
}

#[derive(Debug)]
pub enum Error {
    Storage(StorageError),
    Repair,
    Missing,
    Binding,
    Limit,
    Locked,
    Interrupted,
}
impl From<StorageError> for Error {
    fn from(e: StorageError) -> Self {
        Self::Storage(e)
    }
}
pub struct Loaded<'a> {
    pub cipher: &'a Cipher,
    pub fingerprint: &'a str,
}

fn aad(
    id: &data_mate_storage::Identity,
    profile: &Profile,
    reference: &str,
) -> Result<Vec<u8>, Error> {
    serde_json::to_vec(&[
        "data-mate/credential-bundle",
        "1",
        &id.root_digest,
        &id.installation_id,
        &profile.id,
        reference,
    ])
    .map_err(|_| Error::Repair)
}

pub fn credential(
    id: &data_mate_storage::Identity,
    reader: &Reader,
    profile: &Profile,
    loaded: Option<&Loaded<'_>>,
) -> Result<Secrets, Error> {
    let Some(reference) = &profile.credential_ref else {
        return Ok(Secrets::default());
    };
    let b = reader.bundle(reference).map_err(|e| {
        if e == data_mate_storage::MISSING {
            Error::Missing
        } else {
            Error::Storage(e)
        }
    })?;
    if b.connection_id != profile.id || b.version != 1 {
        return Err(Error::Binding);
    }
    let key = loaded.ok_or(Error::Locked)?;
    let metadata = reader.keyset().map_err(|_| Error::Repair)?;
    if metadata.phase != "ready" || metadata.fingerprint != key.fingerprint {
        return Err(Error::Repair);
    }
    let plain = key
        .cipher
        .decrypt(&b.data, &aad(id, profile, reference)?)
        .map_err(|_| Error::Repair)?;
    let bundle: Bundle = serde_json::from_slice(&plain).map_err(|_| Error::Repair)?;
    if bundle.version != 1 || !bundle.secrets.valid() {
        return Err(Error::Repair);
    }
    Ok(bundle.secrets)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Document {
    pub version: u8,
    pub connections: Vec<Profile>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mutation {
    pub expected: String,
    pub profiles: Document,
    #[serde(default)]
    pub patches: HashMap<String, Patch>,
    #[serde(default)]
    pub replacements: HashMap<String, Secrets>,
}

#[derive(Clone, Copy)]
#[repr(i32)]
pub enum Stage {
    Check = 0,
    Reserved = 1,
    Encrypted = 2,
    Pin = 3,
    BeforeCommit = 4,
}
/// The caller checks cancellation at every stage. Pin persists the confirmed host key.
pub fn apply(
    lease: &WriteLease<'_>,
    mut m: Mutation,
    loaded: Option<&Loaded<'_>>,
    mut stage: impl FnMut(Stage) -> bool,
) -> Result<String, Error> {
    if m.profiles.version != 1 {
        return Err(Error::Repair);
    }
    let mut profiles = Snapshot::new(m.profiles.connections, 0)?.connections;
    let ids: HashSet<_> = profiles.iter().map(|p| p.id.as_str()).collect();
    if m.patches
        .keys()
        .chain(m.replacements.keys())
        .any(|k| !ids.contains(k.as_str()))
    {
        return Err(Error::Repair);
    }
    let reader = lease.reader()?;
    let snapshot = reader.snapshot()?;
    if snapshot.revision != m.expected {
        return Err(Error::Storage(data_mate_storage::REVISION));
    }
    let old: HashMap<_, _> = snapshot.connections.iter().map(|p| (&p.id, p)).collect();
    let mut updates = Vec::new();
    for p in &mut profiles {
        let before = old.get(&p.id).copied();
        if p.credential_ref.as_ref() != before.and_then(|v| v.credential_ref.as_ref()) {
            return Err(Error::Binding);
        }
        let mut replacement = m.replacements.remove(&p.id);
        if let Some(patch) = m.patches.remove(&p.id).filter(|patch| !patch.0.is_empty()) {
            let mut secrets = match before {
                Some(before) => match credential(lease.identity(), &reader, before, loaded) {
                    Err(Error::Missing) if patch.complete(p) => Secrets::default(),
                    result => result?,
                },
                None => Secrets::default(),
            };
            patch.apply(&mut secrets)?;
            replacement = Some(secrets);
        }
        let Some(secrets) = replacement else {
            if let Some(reference) = &p.credential_ref {
                reader.bundle(reference).map_err(|e| {
                    if e == data_mate_storage::MISSING {
                        Error::Missing
                    } else {
                        Error::Storage(e)
                    }
                })?;
            }
            continue;
        };
        if !secrets.valid() {
            return Err(Error::Repair);
        }
        if secrets == Secrets::default() {
            p.credential_ref = None;
            continue;
        }
        let key = loaded.ok_or(Error::Locked)?;
        let mut metadata = reader.keyset().map_err(|_| Error::Repair)?;
        if metadata.phase != "ready" || metadata.fingerprint != key.fingerprint {
            return Err(Error::Repair);
        }
        let plain = Zeroizing::new(
            serde_json::to_vec(&Bundle {
                version: 1,
                secrets,
            })
            .map_err(|_| Error::Repair)?,
        );
        if plain.len() > MAX_PLAINTEXT {
            return Err(Error::Repair);
        }
        if metadata.reserved >= 1_000_000 {
            return Err(Error::Limit);
        }
        metadata.reserved += 1;
        lease.save_keyset(&metadata, || stage(Stage::Check))?;
        if !stage(Stage::Reserved) {
            return Err(Error::Interrupted);
        }
        let reference = uuid::Uuid::new_v4().to_string();
        let encrypted = key
            .cipher
            .encrypt(&plain, &aad(lease.identity(), p, &reference)?)
            .map_err(|_| Error::Repair)?;
        if !stage(Stage::Encrypted) {
            return Err(Error::Interrupted);
        }
        p.credential_ref = Some(reference.clone());
        updates.push(Ciphertext {
            reference,
            connection_id: p.id.clone(),
            version: 1,
            data: encrypted,
        });
    }
    drop(reader);
    if !stage(Stage::Pin) {
        return Err(Error::Interrupted);
    }
    Ok(lease.publish(&m.expected, profiles, &updates, || {
        stage(Stage::BeforeCommit)
    })?)
}
