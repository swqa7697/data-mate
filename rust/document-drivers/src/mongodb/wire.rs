use crate::{BAD, CONNECT, DENIED, LIMIT, Result, Stream};
use bson::{Document, RawBsonRef, RawDocument, doc};
use std::collections::HashSet;

pub(super) const CONTROL: usize = 8 << 20;
pub(crate) struct Session<S> {
    io: S,
    id: i32,
    pub max_doc: usize,
    pub max_msg: usize,
    pub member: bool,
    pub(crate) cleanup_cancel: Option<std::sync::Arc<crate::Cancel>>,
    pub(crate) orphan: Option<(String, String, i64)>,
}
impl<S: Stream> Session<S> {
    pub fn new(io: S) -> Self {
        Self {
            io,
            id: 0,
            max_doc: 16 << 20,
            max_msg: 48_000_000,
            member: false,
            cleanup_cancel: None,
            orphan: None,
        }
    }
    pub fn command(&mut self, db: &str, cmd: Document, control: bool) -> Result<Document> {
        decode(&self.raw_command(db, cmd, control)?)
    }
    pub(crate) fn raw_command(
        &mut self,
        db: &str,
        mut cmd: Document,
        control: bool,
    ) -> Result<Vec<u8>> {
        cmd.insert("$db", db);
        if self.member {
            cmd.insert("$readPreference", doc! {"mode":"primaryPreferred"});
        }
        let body = bson::to_vec(&cmd).map_err(|_| BAD)?;
        if body.len() + 21 > self.max_msg || body.len() > self.max_doc + 16384 {
            return Err(LIMIT);
        }
        self.id = self.id.wrapping_add(1);
        let limit = if control {
            CONTROL
        } else {
            (self.max_doc + 16384 + 25).min(self.max_msg)
        };
        let reply = wire_command(&mut self.io, self.id, &body, limit)?;
        let raw = RawDocument::from_bytes(&reply).map_err(|_| BAD)?;
        unique(raw)?;
        match raw.get("ok").map_err(|_| BAD)? {
            Some(RawBsonRef::Double(1.0) | RawBsonRef::Int32(1) | RawBsonRef::Int64(1)) => {
                Ok(reply)
            }
            Some(RawBsonRef::Double(0.0) | RawBsonRef::Int32(0) | RawBsonRef::Int64(0)) => {
                Err(match raw.get_i32("code") {
                    Ok(13) => DENIED,
                    Ok(18 | 334) => CONNECT,
                    Ok(26 | 166) => "NAMESPACE_UNAVAILABLE",
                    Ok(50) => "QUERY_TIMEOUT",
                    _ => BAD,
                })
            }
            _ => Err(BAD),
        }
    }
}

/// Send a command on a leased stream. Keep the reply bytes for the lossless result encoder.
pub(crate) fn wire_command(
    io: &mut impl Stream,
    id: i32,
    body: &[u8],
    limit: usize,
) -> Result<Vec<u8>> {
    let document = RawDocument::from_bytes(body).map_err(|_| BAD)?;
    let command = document
        .iter()
        .next()
        .transpose()
        .map_err(|_| BAD)?
        .map(|(key, _)| key);
    match command {
        Some(
            "hello" | "saslStart" | "saslContinue" | "buildInfo" | "connectionStatus" | "usersInfo"
            | "find" | "aggregate" | "listDatabases" | "listCollections" | "listIndexes"
            | "getMore" | "killCursors",
        ) => {}
        _ => return Err("READ_ONLY_VIOLATION"),
    }
    let mut h = [0u8; 21];
    let length = i32::try_from(body.len() + 21).map_err(|_| LIMIT)?;
    h[..4].copy_from_slice(&length.to_le_bytes());
    h[4..8].copy_from_slice(&id.to_le_bytes());
    h[12..16].copy_from_slice(&2013i32.to_le_bytes());
    io.write_all(&h)
        .and_then(|_| io.write_all(body))
        .and_then(|_| io.flush())
        .map_err(|_| CONNECT)?;
    let mut header = [0u8; 16];
    io.read_exact(&mut header).map_err(|_| CONNECT)?;
    let length =
        usize::try_from(i32::from_le_bytes(header[0..4].try_into().unwrap())).map_err(|_| BAD)?;
    if length > limit {
        return Err(LIMIT);
    }
    if length < 26 || header[8..12] != id.to_le_bytes() || header[12..] != 2013i32.to_le_bytes() {
        return Err(BAD);
    }
    let mut body = vec![0; length - 16];
    io.read_exact(&mut body).map_err(|_| CONNECT)?;
    let flags = u32::from_le_bytes(body[..4].try_into().unwrap());
    if flags & 0xfffe != 0 || body[4] != 0 {
        return Err(BAD);
    }
    if flags & 1 != 0 {
        let n = body.len() - 4;
        let checksum = crc32c::crc32c_append(crc32c::crc32c(&header), &body[..n]);
        if body[n..] != checksum.to_le_bytes() {
            return Err(BAD);
        }
        body.truncate(n);
    }
    let raw = RawDocument::from_bytes(&body[5..]).map_err(|_| BAD)?;
    Ok(raw.as_bytes().to_vec())
}

pub(super) fn unique(raw: &RawDocument) -> Result<()> {
    let mut names = HashSet::new();
    for field in raw.iter() {
        let (k, _) = field.map_err(|_| BAD)?;
        if !names.insert(k) {
            return Err(BAD);
        }
    }
    Ok(())
}

pub(super) fn decode(bytes: &[u8]) -> Result<Document> {
    let raw = RawDocument::from_bytes(bytes).map_err(|_| BAD)?;
    validate(raw, 0, false)?;
    Document::from_reader(&mut &bytes[..]).map_err(|_| BAD)
}

fn validate(doc: &RawDocument, depth: usize, array: bool) -> Result<()> {
    if depth > 128 {
        return Err(LIMIT);
    }
    let mut names = HashSet::new();
    for (i, item) in doc.iter().enumerate() {
        let (key, value) = item.map_err(|_| BAD)?;
        if (array && key != i.to_string()) || (!array && !names.insert(key)) {
            return Err(BAD);
        }
        match value {
            RawBsonRef::Document(d) => validate(d, depth + 1, false)?,
            RawBsonRef::Array(a) => validate(
                RawDocument::from_bytes(a.as_bytes()).map_err(|_| BAD)?,
                depth + 1,
                true,
            )?,
            RawBsonRef::JavaScriptCodeWithScope(c) => validate(c.scope, depth + 1, false)?,
            _ => {}
        }
    }
    Ok(())
}
