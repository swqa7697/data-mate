//! Typed SQLite reads and schema initialization under an installation lease.

use crate::files::{Identity, Store, read_snapshot};
use crate::publication::{Ciphertext, KeysetMetadata};
use crate::{Error, STATE};
use rusqlite::{Connection, OptionalExtension};

pub struct Reader {
    db: Connection,
    account: String,
    generation: i64,
}
impl Reader {
    pub(crate) fn new(db: Connection, account: String, generation: i64) -> Self {
        Self {
            db,
            account,
            generation,
        }
    }
    pub fn snapshot(&self) -> Result<crate::Snapshot, Error> {
        read_snapshot(&self.db, self.generation)
    }
    pub fn keyset(&self) -> Result<KeysetMetadata, Error> {
        let entry=self.db.query_row("SELECT substr(account,1,65),substr(phase,1,7),substr(fingerprint,1,65),reserved FROM keyset WHERE singleton=1",[],|r|Ok(KeysetMetadata{account:r.get(0)?,phase:r.get(1)?,fingerprint:r.get(2)?,reserved:r.get(3)?})).optional().map_err(|_|STATE)?;
        let (count, total): (i64, i64) = self
            .db
            .query_row(
                "SELECT count(*),COALESCE(sum(length(ciphertext)),0) FROM bundles",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| STATE)?;
        let Some(k) = entry else {
            return if count == 0 {
                Ok(KeysetMetadata {
                    account: String::new(),
                    phase: String::new(),
                    fingerprint: String::new(),
                    reserved: 0,
                })
            } else {
                Err(STATE)
            };
        };
        if k.account != self.account
            || !matches!(k.phase.as_str(), "ready" | "intent")
            || k.fingerprint.len() != 64
            || !k
                .fingerprint
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            || k.reserved > 1_000_000
            || count > 128
            || total > 8 << 20
            || count > 0 && (k.phase != "ready" || k.reserved < count as u64)
        {
            return Err(STATE);
        }
        Ok(k)
    }
    pub fn bundle(&self, reference: &str) -> Result<Ciphertext, Error> {
        let b=self.db.query_row("SELECT substr(connection_id,1,37),version,length(ciphertext),substr(ciphertext,1,4194337) FROM bundles WHERE reference=?1",[reference],|r|Ok((r.get::<_,i64>(2)?,Ciphertext{reference:reference.to_owned(),connection_id:r.get(0)?,version:r.get(1)?,data:r.get(3)?}))).optional().map_err(|_|STATE)?;
        let (size, b) = b.ok_or(MISSING)?;
        if !(1..=(4 << 20) + 33).contains(&size) {
            return Err(STATE);
        }
        Ok(b)
    }
}

pub const MISSING: Error = Error::failure("credential bundle is absent");

pub(crate) fn initialize(store: &Store<'_>, id: &Identity) -> Result<(), Error> {
    let (mut db, file) = store.open_sqlite(true)?;
    if !id.profiles_established {
        let tables:i64=db.query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",[],|r|r.get(0)).map_err(|_|STATE)?;
        if tables == 0 {
            let tx = db.transaction().map_err(|_| STATE)?;
            tx.execute_batch(include_str!("schema.sql"))
                .map_err(|_| STATE)?;
            tx.execute("INSERT INTO installation(singleton,schema_version,installation_id,root_digest,generation) VALUES(1,1,?1,?2,0)",rusqlite::params![id.installation_id,store.root.digest]).map_err(|_|STATE)?;
            store.check_directory()?;
            store.check_name("data-mate.db", &file)?;
            tx.commit().map_err(|_| STATE)?;
        }
    }
    store.generation(&db, id)?;
    Ok(())
}
