use super::cursor::{self, Position};
use super::resp::{Reply, Session};
use super::{BAD, CONNECT, DENIED, INVALID, LIMIT, Result, STALE, Stream};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub fn authenticate<S: Stream>(
    session: &mut Session<S>,
    profile: &Value,
    secrets: &Value,
) -> Result<u32> {
    authenticate_observed(session, profile, secrets, &mut |_, _| {})
}
pub(crate) fn authenticate_observed<S: Stream>(
    session: &mut Session<S>,
    profile: &Value,
    secrets: &Value,
    progress: &mut impl FnMut(&'static str, u32),
) -> Result<u32> {
    progress("authentication", 0);
    let conn = &profile["connection"];
    let user = conn["username"].as_str().ok_or(INVALID)?;
    let password = secrets["password"].as_str().ok_or(CONNECT)?;
    let index = conn["database"].as_str().ok_or(INVALID)?;
    if !index
        .parse::<i32>()
        .is_ok_and(|v| v >= 0 && v.to_string() == index)
    {
        return Err(INVALID);
    }
    let hello = session
        .command(
            "HELLO",
            &[b"2", b"AUTH", user.as_bytes(), password.as_bytes()],
        )?
        .list()?;
    progress("version", 0);
    let mut fields = BTreeMap::new();
    for pair in hello.chunks(2) {
        if pair.len() != 2 || fields.insert(pair[0].text()?, &pair[1]).is_some() {
            return Err(BAD);
        }
    }
    let version = fields.get("version").ok_or(BAD)?.text()?;
    let mut parsed = 0;
    let parts: Vec<_> = version.split('.').collect();
    if parts.len() != 3 {
        return Err("QUERY_UNSUPPORTED");
    }
    for part in parts {
        if part.len() > 2 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return Err("QUERY_UNSUPPORTED");
        }
        parsed = parsed * 100 + part.parse::<u32>().map_err(|_| "QUERY_UNSUPPORTED")?;
    }
    if parsed < 70000
        || fields.get("server").ok_or(BAD)?.bytes()? != b"redis"
        || fields.get("proto").ok_or(BAD)?.number()? != 2
        || fields.get("mode").ok_or(BAD)?.bytes()? != b"standalone"
    {
        return Err("QUERY_UNSUPPORTED");
    }
    progress("read_only", parsed);
    if session.command("SELECT", &[index.as_bytes()])?.bytes()? != b"OK" {
        return Err(CONNECT);
    }
    Ok(parsed)
}
fn key_bytes(key: &[u8]) -> Value {
    match std::str::from_utf8(key) {
        Ok(s) => json!({"encoding":"utf8","value":s}),
        Err(_) => json!({"encoding":"base64","value":STANDARD.encode(key)}),
    }
}
fn decode_key(v: &Value) -> Result<Vec<u8>> {
    let s = v["value"].as_str().ok_or(INVALID)?;
    match v["encoding"].as_str() {
        Some("utf8") => Ok(s.as_bytes().to_vec()),
        Some("base64") => STANDARD.decode(s).map_err(|_| INVALID),
        _ => Err(INVALID),
    }
}
const TYPES: [&str; 6] = ["string", "list", "set", "hash", "zset", "stream"];

fn scan(reply: Reply) -> Result<(u64, Vec<Reply>)> {
    let mut pair = reply.list()?;
    if pair.len() != 2 {
        return Err(BAD);
    }
    let items = pair.pop().ok_or(BAD)?.list()?;
    let next = pair[0].text()?.parse().map_err(|_| BAD)?;
    Ok((next, items))
}
fn probe<S: Stream>(s: &mut Session<S>, kind: &str, key: &[u8]) -> Result<()> {
    let (name, args): (&str, &[&[u8]]) = match kind {
        "string" => ("GETRANGE", &[key, b"1", b"0"]),
        "list" => ("LRANGE", &[key, b"1", b"0"]),
        "zset" => ("ZRANGE", &[key, b"1", b"0", b"WITHSCORES"]),
        "hash" => ("HSCAN", &[key, b"0", b"MATCH", b"[]", b"COUNT", b"1"]),
        "set" => ("SSCAN", &[key, b"0", b"MATCH", b"[]", b"COUNT", b"1"]),
        "stream" => ("XRANGE", &[key, b"+", b"-", b"COUNT", b"1"]),
        _ => return Err(DENIED),
    };
    let reply = s.command(name, args)?;
    let empty = match kind {
        "string" => reply.bytes()?.is_empty(),
        "hash" | "set" => scan(reply)?.1.is_empty(),
        _ => reply.list()?.is_empty(),
    };
    if empty { Ok(()) } else { Err(BAD) }
}
fn check<S: Stream>(s: &mut Session<S>, kind: &str, key: &[u8]) -> Result<()> {
    if kind != "none" {
        return probe(s, kind, key);
    }
    for candidate in TYPES {
        match probe(s, candidate, key) {
            Err(DENIED) => continue,
            result => return result,
        }
    }
    Err(DENIED)
}
fn key_kind<S: Stream>(s: &mut Session<S>, key: &[u8]) -> Result<String> {
    Ok(s.command("TYPE", &[key])?.text()?.to_owned())
}

fn scan_window(
    reply: Reply,
    pos: &mut Position,
    size: usize,
    width: usize,
) -> Result<(Vec<Reply>, bool)> {
    let (next, items) = scan(reply)?;
    if items.len() % width != 0 {
        return Err(BAD);
    }
    let count = items.len() / width;
    if pos.offset > count {
        return Err(STALE);
    }
    let end = pos.offset.saturating_add(size).min(count);
    if pos.offset > 0 || end < count {
        let next = next.to_be_bytes();
        let mut parts = Vec::with_capacity(items.len() + 1);
        parts.push(&next[..]);
        for item in &items {
            parts.push(item.bytes()?);
        }
        let digest = cursor::digest(&parts)?;
        if pos.offset > 0 && pos.digest != digest {
            return Err(STALE);
        }
        pos.digest = digest;
    }
    let start = pos.offset;
    let more = if end < count {
        pos.offset = end;
        true
    } else {
        pos.offset = 0;
        pos.digest.clear();
        pos.cursor = next;
        next != 0
    };
    Ok((
        items
            .into_iter()
            .skip(start * width)
            .take((end - start) * width)
            .collect(),
        more,
    ))
}

fn describe<S: Stream>(s: &mut Session<S>, key: &[u8], out: &mut Value) -> Result<()> {
    let kind = key_kind(s, key)?;
    check(s, &kind, key)?;
    out["type"] = json!("none");
    out["ttl_ms"] = json!(-2);
    out["length"] = Value::Null;
    let name = match kind.as_str() {
        "none" => return Ok(()),
        "string" => "STRLEN",
        "list" => "LLEN",
        "set" => "SCARD",
        "hash" => "HLEN",
        "zset" => "ZCARD",
        "stream" => "XLEN",
        _ => return Err(DENIED),
    };
    let n = s.command(name, &[key])?.number()?;
    let ttl = s.command("PTTL", &[key])?.number()?;
    if n < 0 || ttl < -2 {
        return Err(BAD);
    }
    if ttl != -2 {
        out["type"] = json!(kind);
        out["length"] = json!(n);
        out["ttl_ms"] = json!(ttl);
    }
    Ok(())
}

fn list<S: Stream>(
    s: &mut Session<S>,
    pattern: &[u8],
    size: usize,
    pos: &mut Position,
) -> Result<(Vec<Value>, bool)> {
    let next = pos.cursor.to_string();
    let mut args: Vec<&[u8]> = vec![next.as_bytes(), b"COUNT", b"100"];
    if !pattern.is_empty() {
        args.extend([b"MATCH".as_slice(), pattern]);
    }
    let (keys, more) = scan_window(s.command("SCAN", &args)?, pos, size, 1)?;
    let mut result = Vec::new();
    for raw in keys {
        let key = raw.bytes()?;
        let kind = match key_kind(s, key) {
            Err(DENIED) => continue,
            other => other?,
        };
        if kind == "none" {
            continue;
        }
        match probe(s, &kind, key) {
            Ok(()) => result.push(json!({"key":key_bytes(key),"type":kind})),
            Err(DENIED | "WRONGTYPE") => {}
            Err(e) => return Err(e),
        }
    }
    Ok((result, more))
}

fn valid_stream_part(s: &str) -> bool {
    s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit()) && s.parse::<u64>().is_ok()
}

fn stream_entry(reply: Reply, pos: &mut Position) -> Result<Value> {
    let mut record = reply.list()?;
    if record.len() != 2 {
        return Err(BAD);
    }
    let pairs = record.pop().ok_or(BAD)?.list()?;
    let id = record[0].text()?;
    if !id
        .split_once('-')
        .is_some_and(|(a, b)| valid_stream_part(a) && valid_stream_part(b))
        || pairs.len() % 2 != 0
    {
        return Err(BAD);
    }
    let mut fields = Vec::new();
    for p in pairs.as_chunks::<2>().0 {
        fields.push(json!({"field":key_bytes(p[0].bytes()?),"value":key_bytes(p[1].bytes()?)}));
    }
    pos.stream_id = id.to_owned();
    Ok(json!({"id":id,"fields":fields}))
}
fn read<S: Stream>(
    s: &mut Session<S>,
    key: &[u8],
    size: usize,
    pos: &mut Position,
    kind: &str,
) -> Result<(Vec<Value>, bool)> {
    let start = pos.cursor.to_string();
    let end = pos
        .cursor
        .checked_add(size as u64)
        .ok_or(LIMIT)?
        .to_string();
    let count = (size + 1).to_string();
    let stream_start = if pos.stream_id.is_empty() {
        "-".to_owned()
    } else {
        format!("({}", pos.stream_id)
    };
    let (cmd, args): (&str, &[&[u8]]) = match kind {
        "string" => ("GETRANGE", &[key, start.as_bytes(), end.as_bytes()]),
        "list" => ("LRANGE", &[key, start.as_bytes(), end.as_bytes()]),
        "zset" => (
            "ZRANGE",
            &[key, start.as_bytes(), end.as_bytes(), b"WITHSCORES"],
        ),
        "stream" => (
            "XRANGE",
            &[
                key,
                stream_start.as_bytes(),
                b"+",
                b"COUNT",
                count.as_bytes(),
            ],
        ),
        "hash" => ("HSCAN", &[key, start.as_bytes(), b"COUNT", b"100"]),
        "set" => ("SSCAN", &[key, start.as_bytes(), b"COUNT", b"100"]),
        _ => return Err(DENIED),
    };
    let reply = s.command(cmd, args)?;
    if kind == "string" {
        let raw = reply.bytes()?;
        if raw.len() > size + 1 {
            return Err(BAD);
        }
        let n = raw.len().min(size);
        pos.cursor += n as u64;
        return Ok((vec![key_bytes(&raw[..n])], raw.len() > size));
    }
    let width = if matches!(kind, "hash" | "zset") {
        2
    } else {
        1
    };
    let (values, more) = if matches!(kind, "hash" | "set") {
        scan_window(reply, pos, size, width)?
    } else {
        let mut items = reply.list()?;
        if items.len() % width != 0 || items.len() / width > size + 1 {
            return Err(BAD);
        }
        let more = items.len() / width > size;
        items.truncate(size * width);
        pos.cursor += (items.len() / width) as u64;
        (items, more)
    };
    let mut result = Vec::new();
    let mut iter = values.into_iter();
    while let Some(item) = iter.next() {
        let v = match kind {
            "stream" => stream_entry(item, pos)?,
            "hash" => {
                json!({"field":key_bytes(item.bytes()?),"value":key_bytes(iter.next().ok_or(BAD)?.bytes()?)})
            }
            "zset" => {
                json!({"member":key_bytes(item.bytes()?),"score":iter.next().ok_or(BAD)?.text()?})
            }
            _ => key_bytes(item.bytes()?),
        };
        result.push(v);
    }
    Ok((result, more))
}

struct Request {
    key: Vec<u8>,
    size: usize,
    binding: String,
    position: Position,
}
fn request(
    profile: &Value,
    revision: &str,
    epoch: u64,
    tool: &str,
    args: &Value,
) -> Result<Request> {
    if !matches!(tool, "describe_key" | "read_key" | "list_keys") {
        return Err("QUERY_UNSUPPORTED");
    }
    let key = if tool == "list_keys" {
        match args.get("pattern") {
            None => Vec::new(),
            Some(v) => v.as_str().ok_or(INVALID)?.as_bytes().to_vec(),
        }
    } else {
        decode_key(&args["key"])?
    };
    let cap = profile["limits"]["max_rows"]
        .as_u64()
        .unwrap_or(50000)
        .min(1000);
    let size = match args.get("page_size") {
        Some(v) => v.as_u64().filter(|&n| n > 0 && n <= cap).ok_or(INVALID)?,
        None => cap.min(100),
    } as usize;
    let binding = cursor::binding(profile, revision, epoch, tool, &key)?;
    let position = cursor::decode(&binding, args.get("cursor"))?;
    Ok(Request {
        key,
        size,
        binding,
        position,
    })
}
fn sample<S: Stream>(s: &mut Session<S>, p: &Value) -> Result<Value> {
    let mut left = p["limits"]["max_rows"].as_u64().unwrap_or(64).clamp(1, 64) as usize;
    let mut cursor = 0u64;
    let mut complete = false;
    let mut seen = std::collections::HashSet::new();
    let mut observed = vec![];
    let mut counts = BTreeMap::<String, usize>::new();
    for _ in 0..8 {
        let (next, keys) = scan(s.command(
            "SCAN",
            &[
                cursor.to_string().as_bytes(),
                b"COUNT",
                left.min(16).to_string().as_bytes(),
            ],
        )?)?;
        let used = left.min(keys.len());
        complete = next == 0 && used == keys.len();
        for k in keys.into_iter().take(used) {
            let key = k.bytes()?;
            if !seen.insert(key.to_vec()) {
                continue;
            }
            let kind = match key_kind(s, key).and_then(|kind| {
                if kind != "none" {
                    probe(s, &kind, key)?;
                }
                Ok(kind)
            }) {
                Ok(k) if k != "none" => k,
                Ok(_) | Err(DENIED | "WRONGTYPE") => continue,
                Err(e) => return Err(e),
            };
            let tag = key.first() == Some(&b'{')
                && key
                    .iter()
                    .position(|b| *b == b'}')
                    .is_some_and(|i| i > 1 && key.get(i + 1) == Some(&b':'));
            let prefix = if tag {
                key.split_inclusive(|b| *b == b'}').next()
            } else {
                key.iter().position(|b| *b == b':').map(|i| &key[..i])
            }
            .and_then(|k| std::str::from_utf8(k).ok())
            .unwrap_or("");
            *counts.entry(prefix.into()).or_default() += 1;
            let mut example = key_bytes(key);
            if key.len() > 96 {
                example = if let Ok(s) = std::str::from_utf8(key) {
                    json!({"encoding":"utf8","value":&s[..s.floor_char_boundary(96)]})
                } else {
                    json!({"encoding":"base64","value":STANDARD.encode(&key[..96])})
                };
                example["truncated"] = true.into();
            }
            observed.push((prefix.to_owned(), kind, tag, example));
        }
        left -= used;
        cursor = next;
        if left == 0 || next == 0 {
            break;
        }
    }
    let total = observed.len();
    let mut groups = BTreeMap::new();
    for (prefix, kind, tag, key) in observed {
        let prefix = if tag || counts[&prefix] >= 2 {
            prefix
        } else {
            String::new()
        };
        let index = (prefix.is_empty(), prefix.clone(), kind.clone());
        let (n, examples) = groups.entry(index).or_insert((0usize, Vec::new()));
        *n += 1;
        if examples.len() < 3 {
            examples.push(key);
        }
    }
    let groups: Vec<_> = groups
        .into_iter()
        .map(|((_, prefix, kind), (n, examples))| {
            let mut group = json!({"type":kind,"count":n,"examples":examples});
            if !prefix.is_empty() {
                let mut pattern = String::new();
                for c in prefix.chars() {
                    if "\\*?[]".contains(c) {
                        pattern.push('\\')
                    }
                    pattern.push(c)
                }
                pattern.push_str(":*");
                group["pattern"] = pattern.into();
            }
            group
        })
        .collect();
    let out = json!({"version":2,"alias":p["alias"],"driver":"redis","database":p["connection"]["database"],"keyspace":{"observed_keys":total,"scan_complete":complete,"groups":groups}});
    let limit = p["limits"]["max_result_bytes"].as_u64().unwrap_or(0);
    if limit > 0 && serde_json::to_vec(&out).map_err(|_| BAD)?.len() as u64 > limit {
        return Err(LIMIT);
    }
    Ok(out)
}
pub(crate) fn validate(
    profile: &Value,
    revision: &str,
    epoch: u64,
    tool: &str,
    args: &Value,
) -> Result<()> {
    if tool == "describe_database" {
        return Ok(());
    }
    request(profile, revision, epoch, tool, args).map(|_| ())
}
pub(crate) fn execute<S: Stream>(
    s: &mut Session<S>,
    profile: &Value,
    revision: &str,
    epoch: u64,
    tool: &str,
    args: &Value,
) -> Result<Value> {
    if tool == "describe_database" {
        return sample(s, profile);
    }
    let Request {
        key,
        size,
        binding,
        position: mut pos,
    } = request(profile, revision, epoch, tool, args)?;
    let mut out = json!({"connection":profile["alias"],"driver":"redis"});
    if tool != "list_keys" {
        out["key"] = key_bytes(&key);
    }
    match tool {
        "describe_key" => describe(s, &key, &mut out)?,
        "list_keys" | "read_key" => {
            let more = if tool == "list_keys" {
                let (keys, more) = list(s, &key, size, &mut pos)?;
                out["keys"] = Value::Array(keys);
                more
            } else {
                let kind = key_kind(s, &key)?;
                out["type"] = json!(kind);
                if kind == "none" || (!pos.kind.is_empty() && pos.kind != kind) {
                    check(s, &kind, &key)?;
                    if kind != "none" {
                        return Err(STALE);
                    }
                    out["items"] = json!([]);
                    false
                } else {
                    pos.kind = kind.clone();
                    let (items, more) = read(s, &key, size, &mut pos, &kind)?;
                    out["items"] = Value::Array(items);
                    more
                }
            };
            out["next_cursor"] = if more {
                json!(cursor::encode(&binding, &pos)?)
            } else {
                Value::Null
            };
        }
        _ => return Err("QUERY_UNSUPPORTED"),
    }
    let budget = profile["limits"]["max_result_bytes"].as_u64().unwrap_or(0);
    if budget > 0 && crate::result_bytes(&out)? > budget {
        return Err(LIMIT);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn scan_page(keys: &[&str]) -> Reply {
        Reply::List(vec![
            Reply::Bytes(b"9".to_vec()),
            Reply::List(
                keys.iter()
                    .map(|s| Reply::Bytes(s.as_bytes().to_vec()))
                    .collect(),
            ),
        ])
    }
    #[test]
    fn changed_scan_replay() {
        let mut position = Position::default();
        let (_, more) = scan_window(scan_page(&["a", "b", "c"]), &mut position, 1, 1).unwrap();
        assert!(more);
        let token = cursor::encode("binding", &position).unwrap();
        let mut saved = cursor::decode("binding", Some(&json!(token))).unwrap();
        assert!(matches!(
            scan_window(scan_page(&["c", "a", "b"]), &mut position, 2, 1),
            Err(STALE)
        ));
        let (items, more) = scan_window(scan_page(&["a", "b", "c"]), &mut saved, 2, 1).unwrap();
        assert!(more);
        assert_eq!(items[0].bytes().unwrap(), b"b");
        assert_eq!(items[1].bytes().unwrap(), b"c");
        assert_eq!(saved.cursor, 9);
    }
}
