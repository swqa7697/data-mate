//! Exclusive state publication. Profile rows and encrypted bundles share one SQLite transaction.

use crate::files::{Identity, Store, read_snapshot};
use crate::profiles::{Profile, Snapshot, go_json};
use crate::{Error, OWNERSHIP, STALE, STATE};
use rusqlite::params;
use std::fs::File;

pub const REVISION: Error = Error::failure("profiles changed; preview again");
pub const COMMIT: Error =
    Error::failure("SQLite commit outcome uncertain; read current state before retrying");
pub const INTERRUPTED: Error = Error::failure("profile publication interrupted");
const MAX_BUNDLE: usize = (4 << 20) + 33;
const MAX_BUNDLES: usize = 8 << 20;

pub struct Ciphertext {
    pub reference: String,
    pub connection_id: String,
    pub version: u8,
    pub data: Vec<u8>,
}
pub struct KeysetMetadata {
    pub account: String,
    pub phase: String,
    pub fingerprint: String,
    pub reserved: u64,
}

pub struct WriteLease<'a> {
    pub(crate) store: Store<'a>,
    pub(crate) id: Identity,
    gate: File,
    state: File,
}
impl<'a> WriteLease<'a> {
    pub(crate) fn from_locked(
        source: &Store<'a>,
        id: Identity,
        gate: File,
        state: File,
    ) -> Result<Self, Error> {
        let store = Store {
            root: source.root,
            dir: source.dir.try_clone().map_err(|_| OWNERSHIP)?,
        };
        let lease = Self {
            store,
            id,
            gate,
            state,
        };
        lease.validate()?;
        Ok(lease)
    }

    pub fn reader(&self) -> Result<crate::Reader, Error> {
        self.validate()?;
        let (db, _, generation) = self.store.database(&self.id, true)?;
        Ok(crate::Reader::new(
            db,
            self.id.key_account.clone(),
            generation,
        ))
    }

    pub(crate) fn validate(&self) -> Result<(), Error> {
        self.store.check_directory()?;
        self.store.check_name("state-gate.lock", &self.gate)?;
        self.store.check_name("state.lock", &self.state)?;
        if !self.store.identity()?.is_some_and(|id| {
            id.installation_id == self.id.installation_id && id.profiles_established
        }) {
            return Err(STALE);
        }
        Ok(())
    }
    pub fn publish(
        &self,
        expected: &str,
        profiles: Vec<Profile>,
        replacements: &[Ciphertext],
        before_commit: impl FnOnce() -> bool,
    ) -> Result<String, Error> {
        let (mut db, file, generation) = self.store.database(&self.id, true)?;
        let tx = db.transaction().map_err(|_| STATE)?;
        let current = read_snapshot(&tx, generation)?;
        if current.revision != expected {
            return Err(REVISION);
        }
        let generation = generation.checked_add(1).ok_or(STATE)?;
        let next = Snapshot::new(profiles, generation)?;
        tx.execute("DELETE FROM profiles", []).map_err(|_| STATE)?;
        for b in replacements {
            if b.data.is_empty() || b.data.len() > MAX_BUNDLE {
                return Err(STATE);
            }
            tx.execute(
                "DELETE FROM bundles WHERE connection_id=?1",
                [&b.connection_id],
            )
            .map_err(|_| STATE)?;
            tx.execute("INSERT INTO bundles(reference,connection_id,version,ciphertext) VALUES(?1,?2,?3,?4)",params![b.reference,b.connection_id,b.version,b.data]).map_err(|_|STATE)?;
        }
        for profile in &next.connections {
            let data = go_json(profile)?;
            tx.execute(
                "INSERT INTO profiles(id,alias,settings,credential_ref) VALUES(?1,?2,?3,?4)",
                params![
                    profile.id,
                    profile.alias,
                    data.as_bytes(),
                    profile.credential_ref
                ],
            )
            .map_err(|_| STATE)?;
        }
        tx.execute("DELETE FROM bundles WHERE reference NOT IN (SELECT credential_ref FROM profiles WHERE credential_ref IS NOT NULL)",[]).map_err(|_|STATE)?;
        let total: i64 = tx
            .query_row(
                "SELECT COALESCE(sum(length(ciphertext)),0) FROM bundles",
                [],
                |r| r.get(0),
            )
            .map_err(|_| STATE)?;
        if total > MAX_BUNDLES as i64 {
            return Err(STATE);
        }
        if tx
            .execute(
                "UPDATE installation SET generation=?1 WHERE singleton=1 AND generation=?2",
                params![generation, generation - 1],
            )
            .map_err(|_| STATE)?
            != 1
        {
            return Err(STALE);
        }
        if !before_commit() {
            return Err(INTERRUPTED);
        }
        self.validate()?;
        self.store.check_name("data-mate.db", &file)?;
        tx.commit().map_err(|_| COMMIT)?;
        Ok(next.revision)
    }
    pub fn save_keyset(
        &self,
        k: &KeysetMetadata,
        before_commit: impl FnOnce() -> bool,
    ) -> Result<(), Error> {
        if k.account != self.id.key_account {
            return Err(OWNERSHIP);
        }
        if !matches!(k.phase.as_str(), "intent" | "ready")
            || k.fingerprint.len() != 64
            || !k
                .fingerprint
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            || k.reserved > 1_000_000
        {
            return Err(STATE);
        }
        let (mut db, file, _) = self.store.database(&self.id, true)?;
        let tx = db.transaction().map_err(|_| STATE)?;
        tx.execute("INSERT INTO keyset(singleton,account,phase,fingerprint,reserved) VALUES(1,?1,?2,?3,?4) ON CONFLICT(singleton) DO UPDATE SET account=excluded.account,phase=excluded.phase,fingerprint=excluded.fingerprint,reserved=excluded.reserved",params![k.account,k.phase,k.fingerprint,k.reserved]).map_err(|_|STATE)?;
        if !before_commit() {
            return Err(INTERRUPTED);
        }
        self.validate()?;
        self.store.check_name("data-mate.db", &file)?;
        tx.commit().map_err(|_| STATE)
    }
}
