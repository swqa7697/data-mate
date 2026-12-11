use super::wire::Session;
use crate::{BAD, CONNECT, LIMIT, Result, Stream};
use base64::{Engine, engine::general_purpose::STANDARD};
use bson::{Binary, Bson, Document, doc, spec::BinarySubtype};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use subtle::ConstantTimeEq;

const READONLY: &str = "READ_ONLY_VIOLATION";
pub(super) fn nonce() -> Result<String> {
    let mut bytes = [0; 24];
    getrandom::fill(&mut bytes).map_err(|_| CONNECT)?;
    Ok(STANDARD.encode(bytes))
}
fn binary(raw: impl AsRef<[u8]>) -> Binary {
    Binary {
        subtype: BinarySubtype::Generic,
        bytes: raw.as_ref().to_vec(),
    }
}
fn sasl_reply(d: &Document) -> Result<(i32, bool, &str)> {
    let id = d.get_i32("conversationId").map_err(|_| CONNECT)?;
    let done = d.get_bool("done").map_err(|_| CONNECT)?;
    let p = d.get_binary_generic("payload").map_err(|_| CONNECT)?;
    if p.len() > 4096 {
        return Err(LIMIT);
    }
    Ok((id, done, std::str::from_utf8(p).map_err(|_| CONNECT)?))
}
fn attrs(msg: &str) -> Result<BTreeMap<&str, &str>> {
    let mut m = BTreeMap::new();
    for a in msg.split(',') {
        let (k, v) = a.split_once('=').ok_or(CONNECT)?;
        if k.len() != 1 || k == "m" || m.insert(k, v).is_some() {
            return Err(CONNECT);
        }
    }
    Ok(m)
}
fn mac(key: &[u8], data: &[u8]) -> Result<[u8; 32]> {
    let mut h = Hmac::<Sha256>::new_from_slice(key).map_err(|_| CONNECT)?;
    h.update(data);
    Ok(h.finalize().into_bytes().into())
}
pub(super) fn scram(
    user: &str,
    password: &str,
    mut command: impl FnMut(Document) -> Result<Document>,
) -> Result<()> {
    let pw = stringprep::saslprep(password).map_err(|_| "CONFIG_INVALID")?;
    let n = nonce()?;
    let bare = format!("n={},r={n}", user.replace('=', "=3D").replace(',', "=2C"));
    let first = command(
        doc! {"saslStart":1,"mechanism":"SCRAM-SHA-256","payload":binary(format!("n,,{bare}")),"options":{"skipEmptyExchange":true}},
    )?;
    let (id, done, msg) = sasl_reply(&first)?;
    if done {
        return Err(CONNECT);
    }
    let attrs1 = attrs(msg)?;
    let remote = attrs1
        .get("r")
        .filter(|v| v.starts_with(&n) && v.len() > n.len())
        .ok_or(CONNECT)?;
    let salt = STANDARD
        .decode(attrs1.get("s").ok_or(CONNECT)?)
        .map_err(|_| CONNECT)?;
    let iterations = attrs1
        .get("i")
        .filter(|s| s.bytes().all(|b| b.is_ascii_digit()) && s.len() <= 7)
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|n| (4096..=1 << 20).contains(n))
        .ok_or(CONNECT)?;
    let mut salted = [0; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(pw.as_bytes(), &salt, iterations, &mut salted);
    let key = mac(&salted, b"Client Key")?;
    let stored = Sha256::digest(key);
    let final_bare = format!("c=biws,r={remote}");
    let auth = format!("{bare},{msg},{final_bare}");
    let mut proof = mac(&stored, auth.as_bytes())?;
    for (p, k) in proof.iter_mut().zip(key) {
        *p ^= k;
    }
    let expected = mac(&mac(&salted, b"Server Key")?, auth.as_bytes())?;
    let response = command(
        doc! {"saslContinue":1,"conversationId":id,"payload":binary(format!("{final_bare},p={}",STANDARD.encode(proof)))},
    )?;
    let (next, done, last) = sasl_reply(&response)?;
    let last = attrs(last)?;
    let signature = STANDARD
        .decode(last.get("v").ok_or(CONNECT)?)
        .map_err(|_| CONNECT)?;
    if next != id || last.contains_key("e") || !bool::from(expected.ct_eq(signature.as_slice())) {
        return Err(CONNECT);
    }
    if !done {
        let empty = command(doc! {"saslContinue":1,"conversationId":id,"payload":binary([])})?;
        if sasl_reply(&empty)? != (id, true, "") {
            return Err(CONNECT);
        }
    }
    Ok(())
}

pub(crate) fn connect<S: Stream>(
    s: &mut Session<S>,
    db: &str,
    user: &str,
    password: &str,
) -> Result<i32> {
    connect_observed(s, db, user, password, &mut |_, _| {})
}
pub(crate) fn connect_observed<S: Stream>(
    s: &mut Session<S>,
    db: &str,
    user: &str,
    password: &str,
    progress: &mut impl FnMut(&'static str, u32),
) -> Result<i32> {
    handshake(s, db, user, password, progress).map_err(|error| match error {
        BAD | crate::DENIED | "NAMESPACE_UNAVAILABLE" | "QUERY_TIMEOUT" => CONNECT,
        other => other,
    })
}

fn handshake<S: Stream>(
    s: &mut Session<S>,
    db: &str,
    user: &str,
    password: &str,
    progress: &mut impl FnMut(&'static str, u32),
) -> Result<i32> {
    let hello = s.command(
        "admin",
        doc! {
            "hello": 1,
            "client": {
                "driver": {"name": "data-mate", "version": "unreported"},
                "os": {"type": std::env::consts::OS},
            },
            "compression": [],
            "saslSupportedMechs": format!("{db}.{user}"),
        },
        true,
    )?;
    let object = hello.get_i32("maxBsonObjectSize").map_err(|_| BAD)?;
    let message = hello.get_i32("maxMessageSizeBytes").map_err(|_| BAD)?;
    if !(1 << 20..=16 << 20).contains(&object) || !(object..=48_000_000).contains(&message) {
        return Err(BAD);
    }
    s.max_doc = object as usize;
    s.max_msg = message as usize;
    if let Some(v) = hello.get("compression")
        && !v.as_array().is_some_and(Vec::is_empty)
    {
        return Err(BAD);
    }
    let flag = |k: &str| match hello.get(k) {
        Some(v) => v.as_bool().ok_or(BAD),
        None => Ok(false),
    };
    let primary = hello.get_bool("isWritablePrimary").map_err(|_| BAD)?;
    let secondary = flag("secondary")?;
    let hidden = flag("hidden")?;
    let passive = flag("passive")?;
    if hello.get_i32("maxWireVersion").map_err(|_| BAD)? < 21
        || hello.contains_key("serviceId")
        || flag("arbiterOnly")?
        || flag("isreplicaset")?
    {
        progress("version", 0);
        return Err("QUERY_UNSUPPORTED");
    }
    if let Some(set) = hello.get("setName") {
        if !set.as_str().is_some_and(|s| !s.is_empty())
            || hello.contains_key("msg")
            || primary == secondary
            || primary && (hidden || passive)
        {
            progress("version", 0);
            return Err("QUERY_UNSUPPORTED");
        }
        s.member = true;
    } else if !primary
        || secondary
        || hidden
        || passive
        || hello
            .get("msg")
            .is_some_and(|m| m.as_str() != Some("isdbgrid"))
    {
        progress("version", 0);
        return Err("QUERY_UNSUPPORTED");
    }
    progress("authentication", 0);
    if let Some(mechs) = hello.get("saslSupportedMechs")
        && !mechs.as_array().is_some_and(|m| {
            m.len() <= 16
                && m.iter().all(|v| v.as_str().is_some())
                && m.iter().any(|v| v.as_str() == Some("SCRAM-SHA-256"))
        })
    {
        return Err(CONNECT);
    }
    scram(user, password, |cmd| s.command(db, cmd, true))?;
    let status = s.command("admin", doc! {"connectionStatus":1}, true)?;
    identity(
        status.get_document("authInfo").map_err(|_| CONNECT)?,
        user,
        db,
    )
    .map_err(|_| CONNECT)?;
    progress("version", 0);
    let build = s.command("admin", doc! {"buildInfo":1}, true)?;
    let parts = build.get_array("versionArray").map_err(|_| BAD)?;
    if !(3..=8).contains(&parts.len()) {
        return Err(BAD);
    }
    let mut version = 0;
    for (i, v) in parts[..3].iter().enumerate() {
        let n = v
            .as_i32()
            .filter(|n| (0..=if i == 0 { 9999 } else { 99 }).contains(n))
            .ok_or(BAD)?;
        version = version * 100 + n;
    }
    if version < 70000 {
        return Err("QUERY_UNSUPPORTED");
    }
    progress("read_only", version as u32);
    Ok(version)
}

pub(crate) fn authorize<S: Stream>(s: &mut Session<S>, user: &str, db: &str) -> Result<()> {
    let privileges = s
        .command(
            "admin",
            doc! {"connectionStatus":1,"showPrivileges":true},
            true,
        )
        .map_err(|error| if error == LIMIT { LIMIT } else { READONLY })?;
    audit(&privileges, user, db)?;
    let probe = doc! {"usersInfo":{"user":format!("data-mate-probe-{}",nonce()?),"db":"admin"}};
    match s.command("admin", probe, true) {
        Err(crate::DENIED) => Ok(()),
        Err(LIMIT) => Err(LIMIT),
        _ => Err(READONLY),
    }
}

fn identity(info: &Document, user: &str, db: &str) -> Result<()> {
    let users = info.get_array("authenticatedUsers").map_err(|_| READONLY)?;
    if users.len() != 1 {
        return Err(READONLY);
    }
    let p = users[0].as_document().ok_or(READONLY)?;
    if p.len() != 2 || p.get_str("user") != Ok(user) || p.get_str("db") != Ok(db) {
        return Err(READONLY);
    }
    Ok(())
}

pub(super) fn audit(reply: &Document, user: &str, db: &str) -> Result<()> {
    let info = reply.get_document("authInfo").map_err(|_| READONLY)?;
    identity(info, user, db)?;
    for (k, v) in info {
        match k.as_str() {
            "authenticatedUsers" | "authenticatedUserRoles" | "authenticatedUserPrivileges" => {}
            "uuid" if matches!(v, Bson::Binary(_)) => {}
            _ => return Err(READONLY),
        }
    }
    if let Some(roles) = info.get("authenticatedUserRoles") {
        let roles = roles.as_array().ok_or(READONLY)?;
        if roles.len() > 4096 {
            return Err(LIMIT);
        }
        for role in roles {
            let d = role.as_document().ok_or(READONLY)?;
            if d.len() != 2 || d.get_str("role").is_err() || d.get_str("db").is_err() {
                return Err(READONLY);
            }
        }
    }
    let privs = info
        .get_array("authenticatedUserPrivileges")
        .map_err(|_| READONLY)?;
    if privs.len() > 16384 {
        return Err(LIMIT);
    }
    for privilege in privs {
        let d = privilege
            .as_document()
            .filter(|d| d.len() == 2)
            .ok_or(READONLY)?;
        let r = d.get_document("resource").map_err(|_| READONLY)?;
        let actions = d.get_array("actions").map_err(|_| READONLY)?;
        if actions.len() > 256 {
            return Err(LIMIT);
        }
        let any = r.len() == 1 && r.get_bool("anyResource") == Ok(true);
        let coll = r.get_str("collection").ok();
        let db = r.get_str("db").is_ok();
        let buckets = r.get_str("system_buckets").is_ok();
        if !(any
            || r.len() == 1 && (r.get_bool("cluster") == Ok(true) || buckets)
            || r.len() == 2 && db && (coll.is_some() || buckets))
            || matches!(
                coll,
                Some("system.users" | "system.backup_users" | "system.keys")
            )
        {
            return Err(READONLY);
        }
        for action in actions {
            let a = action.as_str().ok_or(READONLY)?;
            if !allowed(a)
                || any && matches!(a, "find" | "changeStream" | "performRawDataOperations")
            {
                return Err(READONLY);
            }
        }
    }
    Ok(())
}
fn allowed(action: &str) -> bool {
    matches!(
        action,
        "find"
            | "listCollections"
            | "listIndexes"
            | "listSearchIndexes"
            | "listDatabases"
            | "collStats"
            | "dbStats"
            | "dbHash"
            | "killCursors"
            | "changeStream"
            | "planCacheRead"
            | "performRawDataOperations"
            | "serverStatus"
            | "top"
            | "inprog"
            | "listSessions"
            | "connPoolStats"
            | "netstat"
            | "hostInfo"
            | "getCmdLineOpts"
            | "getParameter"
            | "getLog"
            | "getDefaultRWConcern"
            | "replSetGetConfig"
            | "replSetGetStatus"
            | "getShardMap"
            | "listShards"
            | "shardingState"
            | "shardedDataDistribution"
            | "listClusterCatalog"
            | "allCollectionStats"
            | "indexStats"
            | "useUUID"
            | "getDatabaseVersion"
            | "getShardVersion"
            | "queryStatsRead"
            | "queryStatsReadTransformed"
            | "listSampledQueries"
            | "listExtensions"
            | "getTransitionToDedicatedConfigServerStatus"
            | "shardDrainingStatus"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authentication_rejects_false_server_proofs_and_unbounded_work() {
        for case in ["signature", "nonce", "iterations", "duplicate"] {
            let mut exchanges = 0;
            let result = scram("reader", "fixture", |cmd| {
                exchanges += 1;
                let payload = if exchanges == 1 {
                    let start =
                        std::str::from_utf8(cmd.get_binary_generic("payload").unwrap()).unwrap();
                    let nonce = start.split(",r=").nth(1).unwrap();
                    match case {
                        "nonce" => "r=unrelated,s=c2FsdA==,i=4096".into(),
                        "iterations" => format!("r={nonce}x,s=c2FsdA==,i=2000000"),
                        "duplicate" => format!("r={nonce}x,s=c2FsdA==,i=4096,i=4096"),
                        _ => format!("r={nonce}x,s=c2FsdA==,i=4096"),
                    }
                } else {
                    format!("v={}", STANDARD.encode([0; 32]))
                };
                Ok(doc! {"conversationId":1,"done":exchanges==2,"payload":binary(payload)})
            });
            assert_eq!(result, Err(CONNECT), "{case}");
            assert_eq!(exchanges, if case == "signature" { 2 } else { 1 }, "{case}");
        }
    }

    #[test]
    fn admission_requires_the_requested_identity_and_known_read_privileges() {
        let account = doc! {"user":"reader","db":"admin"};
        let collection = doc! {"db":"app","collection":"items"};
        for (name, user, resource, action, accepted) in [
            ("bounded", account.clone(), collection.clone(), "find", true),
            (
                "different identity",
                doc! {"user":"reader","db":"app"},
                collection.clone(),
                "find",
                false,
            ),
            (
                "write",
                account.clone(),
                collection.clone(),
                "insert",
                false,
            ),
            (
                "unknown action",
                account.clone(),
                collection,
                "newAction",
                false,
            ),
            (
                "credential collection",
                account.clone(),
                doc! {"db":"","collection":"system.users"},
                "find",
                false,
            ),
            (
                "unbounded data",
                account.clone(),
                doc! {"anyResource":true},
                "find",
                false,
            ),
            (
                "unknown resource",
                account,
                doc! {"db":"app","collection":"items","tenant":"other"},
                "find",
                false,
            ),
        ] {
            let reply = doc! {"authInfo":{"authenticatedUsers":[user],"authenticatedUserPrivileges":[{"resource":resource,"actions":[action]}]}};
            assert_eq!(
                audit(&reply, "reader", "admin"),
                if accepted { Ok(()) } else { Err(READONLY) },
                "{name}"
            );
        }
    }
}
