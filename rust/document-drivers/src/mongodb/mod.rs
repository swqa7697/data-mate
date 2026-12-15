pub(crate) mod auth;
pub mod codec;
mod guard;
pub(crate) mod wire;
use crate::cursor;
use crate::{BAD, DENIED, INVALID, LIMIT, Result, Stream};
use bson::{Bson, Document, RawDocument, doc};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Instant;
use wire::Session;

fn cursor_identity(reply: &[u8], db: &str) -> Result<(i64, String)> {
    let doc = RawDocument::from_bytes(reply).map_err(|_| BAD)?;
    let c = doc.get_document("cursor").map_err(|_| BAD)?;
    wire::unique(c)?;
    let id = c.get_i64("id").map_err(|_| BAD)?;
    let ns = c
        .get_str("ns")
        .ok()
        .and_then(|n| n.strip_prefix(db))
        .and_then(|n| n.strip_prefix('.'))
        .filter(|n| !n.is_empty())
        .ok_or(BAD)?;
    Ok((id, ns.to_owned()))
}
pub(crate) fn kill<S: Stream>(s: &mut Session<S>, db: &str, coll: &str, id: i64) -> Result<()> {
    let r = s
        .command(db, doc! {"killCursors":coll,"cursors":[id]}, true)
        .map_err(|_| crate::CONNECT)?;
    let mut count = 0;
    for name in [
        "cursorsKilled",
        "cursorsNotFound",
        "cursorsAlive",
        "cursorsUnknown",
    ] {
        let a = r.get_array(name).map_err(|_| crate::CONNECT)?;
        if a.len() > 1
            || a.first().is_some_and(|v| {
                v.as_i64() != Some(id) || matches!(name, "cursorsAlive" | "cursorsUnknown")
            })
        {
            return Err(crate::CONNECT);
        }
        count += a.len();
    }
    if count != 1 {
        Err(crate::CONNECT)
    } else {
        Ok(())
    }
}
fn visit<S: Stream>(
    s: &mut Session<S>,
    db: &str,
    cmd: Document,
    mut f: impl FnMut(Document) -> Result<bool>,
) -> Result<()> {
    visit_raw(s, db, cmd, None, |raw| f(wire::decode(raw.as_bytes())?))
}
fn visit_raw<S: Stream>(
    s: &mut Session<S>,
    db: &str,
    cmd: Document,
    mut remaining: Option<i64>,
    mut f: impl FnMut(&RawDocument) -> Result<bool>,
) -> Result<()> {
    let mut reply = s.raw_command(db, cmd, false)?;
    let (mut id, ns) = cursor_identity(&reply, db)?;
    if id != 0 {
        s.orphan = Some((db.to_owned(), ns.clone(), id));
    }
    let result = (|| {
        let mut empty = 0;
        let mut batch = "firstBatch";
        loop {
            let doc = RawDocument::from_bytes(&reply).map_err(|_| BAD)?;
            let c = doc.get_document("cursor").map_err(|_| BAD)?;
            let rows = c.get_array(batch).map_err(|_| BAD)?;
            let mut count = 0;
            for field in RawDocument::from_bytes(rows.as_bytes())
                .map_err(|_| BAD)?
                .iter()
            {
                let (k, row) = field.map_err(|_| BAD)?;
                if k != count.to_string() {
                    return Err(BAD);
                }
                count += 1;
                if let Some(n) = &mut remaining {
                    *n = n.saturating_sub(1);
                }
                if !f(row.as_document().ok_or(BAD)?)? {
                    return Ok(());
                }
            }
            if id == 0 {
                return Ok(());
            }
            if batch == "nextBatch" && count == 0 {
                empty += 1;
                if empty > 64 {
                    return Err(BAD);
                }
            } else {
                empty = 0
            }
            let mut get_more = doc! {"getMore":id,"collection":&ns};
            if let Some(n) = remaining.filter(|n| *n > 0) {
                get_more.insert("batchSize", n);
            }
            reply = s.raw_command(db, get_more, false)?;
            let (next, coll) = cursor_identity(&reply, db)?;
            if (next != 0 && next != id) || coll != ns {
                return Err(BAD);
            }
            id = next;
            batch = "nextBatch";
        }
    })();
    if id != 0 {
        let cleanup = if let Some(cancel) = s.cleanup_cancel.clone() {
            crate::session::bounded(
                Instant::now() + std::time::Duration::from_secs(2),
                move || cancel.cancel(),
                || kill(s, db, &ns, id),
            )
        } else {
            kill(s, db, &ns, id)
        };
        if let Err(cleanup) = cleanup {
            return result.and(Err(cleanup));
        }
    }
    s.orphan = None;
    result
}

fn target<'a>(tool: &str, args: &'a Value) -> Result<(&'a str, &'a str)> {
    let db = args["database"].as_str().unwrap_or("");
    let coll = args["collection"].as_str().unwrap_or("");
    match tool {
        "test" | "describe_database" => {}
        "list_collections" => {
            if !db.is_empty() {
                guard::database(db)?;
            }
        }
        "describe_collection" | "find_documents" | "aggregate_documents" => guard::names(db, coll)?,
        _ => return Err("QUERY_UNSUPPORTED"),
    }
    Ok((db, coll))
}
fn read_command(tool: &str, coll: &str, args: &Value, max: i64) -> Result<(Document, i64)> {
    let limit = match args.get("row_limit") {
        None => max,
        Some(v) => v.as_i64().filter(|n| *n > 0 && *n <= max).ok_or(INVALID)?,
    };
    let mut cmd = match tool {
        "find_documents" => {
            let mut d = doc! {"find":coll,"filter":Document::new()};
            for key in ["filter", "projection", "sort"] {
                if let Some(v) = args.get(key) {
                    d.insert(key, guard::document(v)?);
                }
            }
            if let Some(skip) = args.get("skip") {
                d.insert("skip", skip.as_i64().filter(|n| *n >= 0).ok_or(INVALID)?);
            }
            if let Some(n) = limit.checked_add(1) {
                d.insert("limit", n);
                d.insert("batchSize", n);
            }
            d
        }
        "aggregate_documents" => {
            doc! {"aggregate":coll,"pipeline":guard::pipeline(&args["pipeline"])?,"cursor":Document::new()}
        }
        _ => return Err(INVALID),
    };
    if tool == "aggregate_documents"
        && let Some(n) = limit.checked_add(1)
    {
        cmd.insert("cursor", doc! {"batchSize":n});
    }
    Ok((cmd, limit))
}
fn budget(profile: &Value) -> u64 {
    profile["limits"]["max_result_bytes"].as_u64().unwrap_or(0)
}
fn timed(profile: &Value, mut cmd: Document) -> Document {
    if let Some(n) = profile["limits"]["query_timeout_ms"]
        .as_i64()
        .filter(|n| *n > 0)
    {
        cmd.insert("maxTimeMS", n);
    }
    cmd
}
fn kind(v: Option<&Bson>) -> &str {
    match v.and_then(Bson::as_str) {
        Some(s @ ("collection" | "view" | "timeseries")) => s,
        _ => "other",
    }
}

fn prepare_read(
    profile: &Value,
    tool: &str,
    args: &Value,
    coll: &str,
) -> Result<Option<(Document, i64)>> {
    match tool {
        "find_documents" | "aggregate_documents" => read_command(
            tool,
            coll,
            args,
            profile["limits"]["max_rows"].as_i64().unwrap_or(50000),
        )
        .map(Some),
        _ => Ok(None),
    }
}

fn page_size(args: &Value) -> Result<usize> {
    match args.get("page_size") {
        None => Ok(100),
        Some(n) => n
            .as_u64()
            .filter(|n| *n > 0 && *n < i32::MAX as u64)
            .map(|n| n as usize)
            .ok_or(INVALID),
    }
}

pub(crate) fn validate(
    profile: &Value,
    revision: &str,
    epoch: u64,
    tool: &str,
    args: &Value,
) -> Result<()> {
    let (db, coll) = target(tool, args)?;
    prepare_read(profile, tool, args, coll)?;
    if tool == "list_collections" {
        page_size(args)?;
        let binding = cursor::binding(profile, revision, epoch, tool, db.as_bytes())?;
        cursor::decode(&binding, args.get("cursor"))?;
    }
    Ok(())
}

pub(crate) fn execute<S: Stream>(
    io: S,
    profile: &Value,
    secrets: &Value,
    tool: &str,
    args: &Value,
) -> Result<Value> {
    let mut s = Session::new(io);
    let account = &profile["connection"];
    let version = auth::connect(
        &mut s,
        account["database"].as_str().ok_or(INVALID)?,
        account["username"].as_str().ok_or(INVALID)?,
        secrets["password"].as_str().ok_or(crate::CONNECT)?,
    )?;
    auth::authorize(
        &mut s,
        account["username"].as_str().ok_or(INVALID)?,
        account["database"].as_str().ok_or(INVALID)?,
    )?;
    run(&mut s, profile, "", 0, version, tool, args)
}

pub(crate) fn run<S: Stream>(
    s: &mut Session<S>,
    profile: &Value,
    revision: &str,
    epoch: u64,
    version: i32,
    tool: &str,
    args: &Value,
) -> Result<Value> {
    let (db, coll) = target(tool, args)?;
    if tool == "test" {
        return Ok(json!({"stage":"read_only","server_version":version}));
    }
    if tool == "describe_database" {
        return catalog(s, profile);
    }
    let out = match tool {
        "find_documents" | "aggregate_documents" => {
            return serde_json::from_slice(&read_json(s, profile, tool, args)?).map_err(|_| BAD);
        }
        "list_collections" => collections(s, profile, db, args, revision, epoch)?,
        "describe_collection" => {
            return serde_json::from_slice(&describe_json(s, profile, db, coll)?).map_err(|_| BAD);
        }
        _ => return Err(INVALID),
    };
    if budget(profile) > 0 && crate::result_bytes(&out)? > budget(profile) {
        return Err(LIMIT);
    }
    Ok(out)
}

pub(crate) fn read_json<S: Stream>(
    s: &mut Session<S>,
    profile: &Value,
    tool: &str,
    args: &Value,
) -> Result<Vec<u8>> {
    let started = Instant::now();
    let (db, coll) = target(tool, args)?;
    let (cmd, limit) = prepare_read(profile, tool, args, coll)?.ok_or(INVALID)?;
    let mut out = json!({"connection":profile["alias"],"driver":"mongodb"});
    let mut docs = Vec::new();
    let mut truncated = false;
    out["documents"] = json!([]);
    out["document_count"] = json!(limit);
    out["elapsed_ms"] = json!(i64::MAX);
    out["truncated"] = json!(false);
    let budget = budget(profile);
    let mut used = if budget > 0 {
        crate::result_bytes(&out)?
    } else {
        0
    };
    if budget > 0 && used > budget {
        return Err(LIMIT);
    }
    visit_raw(s, db, timed(profile, cmd), limit.checked_add(1), |d| {
        if docs.len() >= limit as usize {
            truncated = true;
            return Ok(false);
        }
        let row = codec::canonical_document(d.as_bytes())?;
        let item =
            serde_json::value::RawValue::from_string(String::from_utf8(row).map_err(|_| BAD)?)
                .map_err(|_| BAD)?;
        if budget > 0 {
            used += crate::serialized_cost(item.get()) + 2 * u64::from(!docs.is_empty());
            if used > budget {
                truncated = true;
                return Ok(false);
            }
        }
        docs.push(item);
        Ok(true)
    })?;
    #[derive(serde::Serialize)]
    struct Page<'a> {
        connection: &'a Value,
        driver: &'static str,
        documents: Vec<Box<serde_json::value::RawValue>>,
        document_count: usize,
        elapsed_ms: u64,
        truncated: bool,
    }
    let page = Page {
        connection: &profile["alias"],
        driver: "mongodb",
        document_count: docs.len(),
        documents: docs,
        elapsed_ms: started.elapsed().as_millis() as u64,
        truncated,
    };
    serde_json::to_vec(&page).map_err(|_| BAD)
}
fn database_names<S: Stream>(s: &mut Session<S>, profile: &Value) -> Result<Vec<String>> {
    let r = s.command(
        "admin",
        timed(
            profile,
            doc! {"listDatabases":1,"nameOnly":true,"authorizedDatabases":true},
        ),
        false,
    )?;
    r.get_array("databases")
        .map_err(|_| BAD)?
        .iter()
        .map(|v| {
            v.as_document()
                .and_then(|d| d.get_str("name").ok())
                .ok_or(BAD)
                .and_then(result_name)
                .map(str::to_owned)
        })
        .collect::<Result<Vec<_>>>()
}
fn catalog<S: Stream>(s: &mut Session<S>, p: &Value) -> Result<Value> {
    let mut dbs = database_names(s, p)?;
    dbs.sort();
    dbs.dedup();
    let mut schemas = vec![];
    let limit = budget(p);
    let mut used = 0;
    let mut charge = |v: &Value| -> Result<()> {
        used += serde_json::to_vec(v).map_err(|_| BAD)?.len() as u64 + 1;
        if limit > 0 && used > limit {
            return Err(LIMIT);
        }
        Ok(())
    };
    for db in dbs
        .into_iter()
        .filter(|d| !matches!(d.as_str(), "admin" | "local" | "config"))
    {
        let mut tables = BTreeMap::new();
        visit(
            s,
            &db,
            timed(
                p,
                doc! {"listCollections":1,"nameOnly":true,"authorizedCollections":true,"cursor":{}},
            ),
            |entry| {
                let n = result_name(entry.get_str("name").map_err(|_| BAD)?)?;
                if !n.starts_with("system.") {
                    let k = kind(entry.get("type"));
                    let row = json!({"name":n,"kind":k});
                    charge(&row)?;
                    tables.insert(n.to_owned(), row);
                }
                Ok(true)
            },
        )?;
        let mut indexes = BTreeMap::new();
        for (coll, row) in &tables {
            if row["kind"] == "view" {
                continue;
            }
            let mut names = vec![];
            let got = visit(
                s,
                &db,
                timed(p, doc! {"listIndexes":coll,"cursor":{}}),
                |idx| {
                    let name = result_name(idx.get_str("name").map_err(|_| BAD)?)?.to_owned();
                    idx.get_document("key").map_err(|_| BAD)?;
                    let item = json!({"name":name,"table":coll});
                    charge(&item)?;
                    names.push((name, item));
                    Ok(true)
                },
            );
            match got {
                Err(DENIED | "NAMESPACE_UNAVAILABLE") => continue,
                other => other?,
            }
            for (n, v) in names {
                indexes.insert((n, coll.clone()), v);
            }
        }
        let mut schema =
            json!({"name":db,"tables":[],"enums":[],"sequences":[],"indexes":[],"functions":[]});
        charge(&schema)?;
        schema["tables"] = tables.into_values().collect::<Vec<_>>().into();
        schema["indexes"] = indexes.into_values().collect::<Vec<_>>().into();
        schemas.push(schema);
    }
    let out = json!({"version":1,"alias":p["alias"],"driver":"mongodb","schemas":schemas});
    if limit > 0 && serde_json::to_vec(&out).map_err(|_| BAD)?.len() as u64 > limit {
        return Err(LIMIT);
    }
    Ok(out)
}
fn collections<S: Stream>(
    s: &mut Session<S>,
    profile: &Value,
    db: &str,
    args: &Value,
    revision: &str,
    epoch: u64,
) -> Result<Value> {
    let mut out = json!({"connection":profile["alias"],"driver":"mongodb"});
    let size = page_size(args)?;
    let binding = cursor::binding(profile, revision, epoch, "list_collections", db.as_bytes())?;
    let mut pos = cursor::decode(&binding, args.get("cursor"))?;
    let mut dbs = if db.is_empty() {
        database_names(s, profile)?
    } else {
        vec![db.to_owned()]
    };
    dbs.sort();
    dbs.dedup();
    let mut items = Vec::new();
    let mut last: Option<(String, String)> = None;
    let mut more = false;
    for name in dbs.into_iter().filter(|db| db >= &pos.kind) {
        let after = if name == pos.kind { &pos.stream_id } else { "" };
        let needed = size + 1 - items.len();
        let mut found = BTreeMap::new();
        let mut cmd =
            doc! {"listCollections":1,"nameOnly":true,"authorizedCollections":true,"cursor":{}};
        if !after.is_empty() {
            cmd.insert("filter", doc! {"name":{"$gt":after}});
        }
        let result = visit(s, &name, timed(profile, cmd), |entry| {
            let coll = result_name(entry.get_str("name").map_err(|_| BAD)?)?;
            if coll > after {
                found.insert(coll.to_owned(), kind(entry.get("type")).to_owned());
                if found.len() > needed {
                    found.pop_last();
                }
            }
            Ok(true)
        });
        match result {
            Err(DENIED) => continue,
            other => other?,
        };
        for (coll, k) in found {
            if items.len() == size {
                more = true;
                break;
            }
            items.push(json!({"database":name,"name":coll,"type":k}));
            last = Some((name.clone(), coll));
        }
        if more {
            break;
        }
    }
    if more && let Some((db, coll)) = last {
        pos.kind = db;
        pos.stream_id = coll;
        out["next_cursor"] = json!(cursor::encode(&binding, &pos)?);
    }
    out["collections"] = Value::Array(items);
    if out.get("next_cursor").is_none() {
        out["next_cursor"] = Value::Null;
    }
    Ok(out)
}

fn result_name(s: &str) -> Result<&str> {
    if s.is_empty() {
        Err(BAD)
    } else if s.contains('\0') {
        Err("QUERY_UNSUPPORTED")
    } else {
        Ok(s)
    }
}
pub(crate) fn describe_json<S: Stream>(
    s: &mut Session<S>,
    profile: &Value,
    db: &str,
    coll: &str,
) -> Result<Vec<u8>> {
    use serde_json::value::RawValue;
    let encode = |raw: &RawDocument| -> Result<Box<RawValue>> {
        RawValue::from_string(
            String::from_utf8(codec::canonical_document(raw.as_bytes())?).map_err(|_| BAD)?,
        )
        .map_err(|_| BAD)
    };
    let mut metadata = None;
    visit_raw(
        s,
        db,
        timed(
            profile,
            doc! {"listCollections":1,"filter":{"name":coll},"cursor":{}},
        ),
        None,
        |d| {
            wire::unique(d)?;
            if metadata.is_some() || d.get_str("name") != Ok(coll) {
                return Err(BAD);
            }
            let typ = match d.get_str("type").unwrap_or("") {
                s @ ("view" | "collection" | "timeseries") => s,
                _ => "other",
            };
            let options = match d.get("options").map_err(|_| BAD)? {
                Some(bson::RawBsonRef::Document(raw)) => encode(raw)?,
                None => RawValue::from_string("{}".into()).map_err(|_| BAD)?,
                _ => return Err(BAD),
            };
            metadata = Some((typ.to_owned(), options));
            Ok(true)
        },
    )
    .map_err(catalog_error)?;
    let (kind, options) = metadata.ok_or(DENIED)?;
    #[derive(serde::Serialize)]
    struct Description<'a> {
        connection: &'a Value,
        driver: &'static str,
        database: &'a str,
        collection: &'a str,
        #[serde(rename = "type")]
        kind: String,
        options: Box<RawValue>,
        indexes: Vec<Box<RawValue>>,
    }
    let mut description = Description {
        connection: &profile["alias"],
        driver: "mongodb",
        database: db,
        collection: coll,
        kind,
        options,
        indexes: vec![],
    };
    let limit = budget(profile);
    let mut cost = crate::serialized_cost(&serde_json::to_string(&description).map_err(|_| BAD)?)
        + crate::ENVELOPE.len() as u64;
    if limit > 0 && cost > limit {
        return Err(LIMIT);
    }
    if description.kind != "view" {
        visit_raw(
            s,
            db,
            timed(profile, doc! {"listIndexes":coll,"cursor":{}}),
            None,
            |d| {
                wire::unique(d)?;
                result_name(d.get_str("name").map_err(|_| BAD)?)?;
                d.get_document("key").map_err(|_| BAD)?;
                let index = encode(d)?;
                cost += crate::serialized_cost(index.get())
                    + if description.indexes.is_empty() { 0 } else { 2 };
                if limit > 0 && cost > limit {
                    return Err(LIMIT);
                }
                description.indexes.push(index);
                Ok(true)
            },
        )
        .map_err(catalog_error)?;
    }
    serde_json::to_vec(&description).map_err(|_| BAD)
}
fn catalog_error(e: &'static str) -> &'static str {
    if e == "NAMESPACE_UNAVAILABLE" {
        DENIED
    } else {
        e
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

    fn peer_reply(socket: &mut UnixStream, command: &str, reply: Document) {
        let mut header = [0; 21];
        socket.read_exact(&mut header).unwrap();
        let length = usize::try_from(i32::from_le_bytes(header[..4].try_into().unwrap())).unwrap();
        let mut body = vec![0; length - 21];
        socket.read_exact(&mut body).unwrap();
        let request = bson::from_slice::<Document>(&body).unwrap();
        assert_eq!(request.keys().next().unwrap(), command);
        if command == "killCursors" {
            assert_eq!(request.get_array("cursors").unwrap(), &[Bson::Int64(7)]);
        }
        let data = bson::to_vec(&reply).unwrap();
        let id = header[4..8].to_vec();
        header[..4].copy_from_slice(&i32::try_from(data.len() + 21).unwrap().to_le_bytes());
        header[8..12].copy_from_slice(&id);
        socket.write_all(&header).unwrap();
        socket.write_all(&data).unwrap();
    }

    #[test]
    fn interrupted_batch_keeps_the_cursor_until_cleanup_is_confirmed() {
        for (bad_batch, confirmed) in [(false, true), (false, false), (true, false)] {
            let (client, mut peer) = UnixStream::pair().unwrap();
            let server = std::thread::spawn(move || {
                let row = if bad_batch {
                    Bson::Null
                } else {
                    Bson::Document(doc! {"name":"test"})
                };
                peer_reply(
                    &mut peer,
                    "find",
                    doc! {"ok":1,"cursor":{"id":7i64,"ns":"db.items","firstBatch":[row]}},
                );
                let killed = if confirmed { vec![7i64] } else { vec![] };
                let alive = if confirmed { vec![] } else { vec![7i64] };
                peer_reply(
                    &mut peer,
                    "killCursors",
                    doc! {"ok":1,"cursorsKilled":killed,"cursorsAlive":alive,"cursorsUnknown":[],"cursorsNotFound":[]},
                );
            });
            let mut session = Session::new(client);
            let result = visit_raw(&mut session, "db", doc! {"find":"items"}, Some(1), |_| {
                Ok(false)
            });
            assert_eq!(
                result,
                if bad_batch {
                    Err(BAD)
                } else if confirmed {
                    Ok(())
                } else {
                    Err(crate::CONNECT)
                }
            );
            assert_eq!(
                session.orphan,
                (!confirmed).then(|| ("db".into(), "items".into(), 7))
            );
            server.join().unwrap();
        }
    }
}
