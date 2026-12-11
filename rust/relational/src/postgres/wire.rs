//! PostgreSQL v3 sessions using text-format prepared statements.
use super::{CONNECT, INVALID, QUERY, RESOURCE, Result};
use bytes::BytesMut;
use fallible_iterator::FallibleIterator;
use postgres_protocol::{
    IsNull,
    authentication::{
        md5_hash,
        sasl::{ChannelBinding, SCRAM_SHA_256, ScramSha256},
    },
    message::{
        backend::{ErrorResponseBody, Message},
        frontend,
    },
};
use std::io::{Read, Write};

pub trait Stream: Read + Write {}
impl<T: Read + Write> Stream for T {}

pub struct Session<S> {
    pub(super) stream: S,
    pub(super) sqlstate: [u8; 5],
    pub(super) backend_key: Option<(i32, i32)>,
}
pub type Row = Vec<Option<String>>;
#[derive(Clone, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    pub oid: u32,
}

fn error(body: ErrorResponseBody, state: &mut [u8; 5]) -> &'static str {
    let mut fields = body.fields();
    while let Ok(Some(f)) = fields.next() {
        if f.type_() == b'C' {
            *state = f.value_bytes().try_into().unwrap_or([0; 5]);
            return match f.value_bytes() {
                b"42501" => "PERMISSION_DENIED",
                b"25006" => "READ_ONLY_VIOLATION",
                b"57014" | b"55P03" => "QUERY_TIMEOUT",
                b"08P01" => INVALID,
                b"3D000" | b"57P01" => CONNECT,
                code if code.starts_with(b"22") || code.starts_with(b"42") => INVALID,
                code if code.starts_with(b"28") || code.starts_with(b"08") => CONNECT,
                _ => QUERY,
            };
        }
    }
    QUERY
}

impl<S: Stream> Session<S> {
    pub fn new(stream: S) -> Self {
        Self {
            stream,
            backend_key: None,
            sqlstate: [0; 5],
        }
    }
    fn send(&mut self, buf: &[u8]) -> Result<()> {
        self.stream
            .write_all(buf)
            .and_then(|_| self.stream.flush())
            .map_err(|_| CONNECT)
    }
    fn message(&mut self) -> Result<Message> {
        loop {
            let mut header = [0; 5];
            self.stream.read_exact(&mut header).map_err(|_| CONNECT)?;
            let len = i32::from_be_bytes(header[1..].try_into().unwrap());
            if len < 4 {
                return Err(CONNECT);
            }
            // Read incrementally. A peer's length alone cannot cause a large allocation.
            let body_len = (len - 4) as usize;
            let mut packet = BytesMut::from(header.as_slice());
            let mut buf = [0; 8192];
            while packet.len() - 5 < body_len {
                let n = (body_len - (packet.len() - 5)).min(buf.len());
                self.stream.read_exact(&mut buf[..n]).map_err(|_| CONNECT)?;
                packet.extend_from_slice(&buf[..n]);
            }
            let msg = Message::parse(&mut packet)
                .map_err(|_| CONNECT)?
                .ok_or(CONNECT)?;
            match msg {
                Message::ErrorResponse(e) => return Err(error(e, &mut self.sqlstate)),
                Message::NoticeResponse(_)
                | Message::NotificationResponse(_)
                | Message::ParameterStatus(_) => (),
                _ => return Ok(msg),
            }
        }
    }
    pub fn login(
        &mut self,
        user: &str,
        db: &str,
        password: &str,
        progress: &mut crate::session::Progress,
    ) -> Result<()> {
        let mut buf = BytesMut::new();
        frontend::startup_message(
            [
                ("user", user),
                ("database", db),
                ("application_name", "data-mate"),
                ("search_path", "pg_catalog"),
                ("standard_conforming_strings", "on"),
                ("TimeZone", "UTC"),
                ("DateStyle", "ISO, YMD"),
                ("bytea_output", "hex"),
                ("client_encoding", "UTF8"),
                ("extra_float_digits", "3"),
                ("default_transaction_read_only", "on"),
            ],
            &mut buf,
        )
        .map_err(|_| INVALID)?;
        self.send(&buf)?;
        let mut scram = None;
        let mut verified = false;
        loop {
            buf.clear();
            let msg = self.message();
            if msg.is_ok() || self.sqlstate.starts_with(b"28") {
                progress.stage = 1
            }
            match msg? {
                Message::AuthenticationOk if scram.is_none() => {
                    verified = true;
                    continue;
                }
                Message::BackendKeyData(k) if verified => {
                    self.backend_key = Some((k.process_id(), k.secret_key()));
                    continue;
                }
                Message::ReadyForQuery(s) if verified && s.status() == b'I' => return Ok(()),
                Message::AuthenticationCleartextPassword if !verified && scram.is_none() => {
                    frontend::password_message(password.as_bytes(), &mut buf)
                        .map_err(|_| INVALID)?
                }
                Message::AuthenticationMd5Password(m) if !verified && scram.is_none() => {
                    let digest = md5_hash(user.as_bytes(), password.as_bytes(), m.salt());
                    frontend::password_message(digest.as_bytes(), &mut buf).map_err(|_| INVALID)?;
                }
                Message::AuthenticationSasl(m) if !verified && scram.is_none() => {
                    if !m
                        .mechanisms()
                        .any(|m| Ok(m == SCRAM_SHA_256))
                        .map_err(|_| CONNECT)?
                    {
                        return Err(CONNECT);
                    }
                    let session =
                        ScramSha256::new(password.as_bytes(), ChannelBinding::unsupported());
                    frontend::sasl_initial_response(SCRAM_SHA_256, session.message(), &mut buf)
                        .map_err(|_| CONNECT)?;
                    scram = Some(session);
                }
                Message::AuthenticationSaslContinue(m) if !verified => {
                    let session = scram.as_mut().ok_or(CONNECT)?;
                    session.update(m.data()).map_err(|_| CONNECT)?;
                    frontend::sasl_response(session.message(), &mut buf).map_err(|_| CONNECT)?;
                }
                Message::AuthenticationSaslFinal(m) if !verified => {
                    scram
                        .take()
                        .ok_or(CONNECT)?
                        .finish(m.data())
                        .map_err(|_| CONNECT)?;
                    continue;
                }
                _ => return Err(CONNECT),
            }
            self.send(&buf)?;
        }
    }

    fn describe(
        body: postgres_protocol::message::backend::RowDescriptionBody,
    ) -> Result<Vec<Column>> {
        body.fields()
            .map(|field| {
                if field.format() != 0 {
                    return Err(std::io::Error::other("invalid result format"));
                }
                Ok(Column {
                    name: field.name().into(),
                    oid: field.type_oid(),
                })
            })
            .collect()
            .map_err(|_| CONNECT)
    }

    pub fn prepare(&mut self, name: &str, sql: &str) -> Result<(usize, Vec<Column>)> {
        let mut buf = BytesMut::new();
        frontend::parse(name, sql, [], &mut buf).map_err(|_| INVALID)?;
        frontend::describe(b'S', name, &mut buf).map_err(|_| INVALID)?;
        frontend::sync(&mut buf);
        self.send(&buf)?;
        if !matches!(self.message()?, Message::ParseComplete) {
            return Err(CONNECT);
        }
        let Message::ParameterDescription(p) = self.message()? else {
            return Err(CONNECT);
        };
        let count = p.parameters().count().map_err(|_| CONNECT)?;
        let cols = match self.message()? {
            Message::NoData => vec![],
            Message::RowDescription(body) => Self::describe(body)?,
            _ => return Err(CONNECT),
        };
        if !matches!(self.message()?, Message::ReadyForQuery(_)) {
            return Err(CONNECT);
        }
        Ok((count, cols))
    }

    /// Stop returns immediately. The owner must discard the transport on this path.
    pub fn execute(
        &mut self,
        name: &str,
        params: &[Option<String>],
        cols: &[Column],
        mut visit: impl FnMut(Row) -> Result<bool>,
    ) -> Result<bool> {
        let mut buf = BytesMut::new();
        frontend::bind(
            "",
            name,
            [],
            params,
            |p, out| match p {
                Some(text) => {
                    out.extend_from_slice(text.as_bytes());
                    Ok(IsNull::No)
                }
                None => Ok(IsNull::Yes),
            },
            [0],
            &mut buf,
        )
        .map_err(|_| INVALID)?;
        frontend::describe(b'P', "", &mut buf).map_err(|_| INVALID)?;
        frontend::execute("", 0, &mut buf).map_err(|_| INVALID)?;
        frontend::sync(&mut buf);
        self.send(&buf)?;
        if !matches!(self.message()?, Message::BindComplete) {
            return Err(CONNECT);
        }
        match self.message()? {
            Message::NoData if cols.is_empty() => (),
            Message::RowDescription(d) => {
                if Self::describe(d)? != cols {
                    return Err(CONNECT);
                }
            }
            _ => return Err(CONNECT),
        }
        loop {
            match self.message()? {
                Message::DataRow(d) => {
                    let mut row = Vec::with_capacity(cols.len());
                    let mut ranges = d.ranges();
                    while let Some(r) = ranges.next().map_err(|_| CONNECT)? {
                        row.push(
                            r.map(|r| std::str::from_utf8(&d.buffer()[r]).map(String::from))
                                .transpose()
                                .map_err(|_| "QUERY_UNSUPPORTED")?,
                        );
                    }
                    if row.len() != cols.len() {
                        return Err(CONNECT);
                    }
                    if !visit(row)? {
                        return Ok(false);
                    }
                }
                Message::CommandComplete(_) => break,
                _ => return Err(CONNECT),
            }
        }
        if !matches!(self.message()?, Message::ReadyForQuery(_)) {
            return Err(CONNECT);
        }
        Ok(true)
    }

    pub fn rows(&mut self, sql: &str, params: &[Option<String>], limit: usize) -> Result<Vec<Row>> {
        let (count, cols) = self.prepare("", sql)?;
        if count != params.len() {
            return Err(INVALID);
        }
        let mut rows = Vec::new();
        self.execute("", params, &cols, |r| {
            if rows.len() == limit {
                return Err(RESOURCE);
            }
            rows.push(r);
            Ok(true)
        })?;
        Ok(rows)
    }
    pub fn single(&mut self, sql: &str, params: &[Option<String>]) -> Result<Row> {
        self.rows(sql, params, 1)?.pop().ok_or("PERMISSION_DENIED")
    }
    pub fn simple(&mut self, sql: &str) -> Result<()> {
        let mut buf = BytesMut::new();
        frontend::query(sql, &mut buf).map_err(|_| INVALID)?;
        self.send(&buf)?;
        loop {
            match self.message()? {
                Message::CommandComplete(_) => (),
                Message::ReadyForQuery(_) => return Ok(()),
                _ => return Err(CONNECT),
            }
        }
    }
}
