//! MySQL packets on an explicit direct or tunneled route.
use data_mate_transport::Route;
use mysql_common::{
    constants::CapabilityFlags as Caps,
    io::ParseBuf,
    packets::{
        AuthPlugin, Column, ComStmtExecuteRequestBuilder, HandshakePacket, HandshakeResponse,
        SslRequest, StmtPacket,
    },
    proto::{Binary, MySerialize, Text},
    row::RowDeserializer,
    value::{ServerSide, Value},
};
use rsa::{Oaep, RsaPublicKey, pkcs8::DecodePublicKey};
use std::{
    io::{Read, Write},
    sync::Arc,
};

type Result<T> = std::result::Result<T, &'static str>;
const CONNECT: &str = "CONNECT_FAILED";
const RESOURCE: &str = "RESOURCE_LIMIT";
const BAD: &str = "QUERY_FAILED";
const FRAME: usize = 0xff_ffff;
pub(super) const SETUP: usize = 8 << 20;

fn server_error(p: &[u8]) -> &'static str {
    let Some(code) = p.get(1..3) else { return BAD };
    match u16::from_le_bytes([code[0], code[1]]) {
        1044 | 1142 | 1143 | 1227 | 1370 => "PERMISSION_DENIED",
        1045 => CONNECT,
        1046 | 1049 => "INVALID_ARGUMENT",
        1205 | 1317 | 1969 | 3024 => "QUERY_TIMEOUT",
        1290 | 1792 | 1836 => "READ_ONLY_VIOLATION",
        1295 => "QUERY_UNSUPPORTED",
        1153 => RESOURCE,
        _ if matches!(p.get(3..6), Some(b"#42" | b"#22")) => "INVALID_ARGUMENT",
        _ => BAD,
    }
}
pub(super) struct Wire {
    pub(super) route: Route,
    pub(super) diagnostic: (u16, [u8; 5]),
    seq: u8,
    pub budget: usize,
}
impl Wire {
    fn read(&mut self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        loop {
            let mut hdr = [0; 4];
            self.route.read_exact(&mut hdr).map_err(|_| CONNECT)?;
            if hdr[3] != self.seq {
                return Err(CONNECT);
            }
            self.seq = self.seq.wrapping_add(1);
            let n = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], 0]) as usize;
            self.budget = self.budget.checked_sub(n + 4).ok_or(RESOURCE)?;
            let mut buf = [0; 8192];
            let mut left = n;
            while left > 0 {
                let chunk = left.min(buf.len());
                self.route
                    .read_exact(&mut buf[..chunk])
                    .map_err(|_| CONNECT)?;
                out.extend_from_slice(&buf[..chunk]);
                left -= chunk;
            }
            if n < FRAME {
                break;
            }
        }
        if out.first() == Some(&255) {
            if let Some([255, lo, hi, b'#', state @ ..]) = out.get(..9) {
                self.diagnostic = (
                    u16::from_le_bytes([*lo, *hi]),
                    state.try_into().unwrap_or([0; 5]),
                );
            }
            return Err(server_error(&out));
        }
        Ok(out)
    }
    fn write(&mut self, mut bytes: &[u8]) -> Result<()> {
        loop {
            let n = bytes.len().min(FRAME);
            let mut hdr = (n as u32).to_le_bytes();
            hdr[3] = self.seq;
            self.seq = self.seq.wrapping_add(1);
            self.route
                .write_all(&hdr)
                .and_then(|_| self.route.write_all(&bytes[..n]))
                .map_err(|_| CONNECT)?;
            if n < FRAME {
                break;
            }
            bytes = &bytes[n..];
        }
        self.route.flush().map_err(|_| CONNECT)
    }
    fn send(&mut self, p: impl MySerialize) -> Result<()> {
        let mut data = Vec::new();
        p.serialize(&mut data);
        self.write(&data)
    }
    pub fn login(
        route: Route,
        p: &serde_json::Value,
        pw: &str,
        progress: &mut crate::session::Progress,
    ) -> Result<Self> {
        let mut db = Self {
            route,
            seq: 0,
            diagnostic: (0, [0; 5]),
            budget: SETUP,
        };
        let raw = db.read()?;
        let h: HandshakePacket = ParseBuf(&raw).parse(()).map_err(|_| CONNECT)?;
        let mut caps = Caps::CLIENT_PROTOCOL_41
            | Caps::CLIENT_SECURE_CONNECTION
            | Caps::CLIENT_PLUGIN_AUTH
            | Caps::CLIENT_LONG_PASSWORD
            | Caps::CLIENT_TRANSACTIONS;
        let tls = match p["transport"]["tls"]["mode"].as_str() {
            Some("verify-full") => true,
            Some("disabled") => false,
            _ => return Err("CONFIG_INVALID"),
        };
        if tls {
            caps |= Caps::CLIENT_SSL
        }
        if !h
            .capabilities()
            .contains(caps & !Caps::CLIENT_LONG_PASSWORD)
        {
            return Err(CONNECT);
        }
        caps &= h.capabilities();
        if tls {
            db.send(SslRequest::new(caps, 0, 45))?;
            db.route = db.route.secure(p).map_err(|_| CONNECT)?;
        }
        progress.stage = 1;
        let nonce = h.nonce();
        let plugin = h.auth_plugin().unwrap_or(AuthPlugin::MysqlNativePassword);
        let auth = auth_data(&plugin, pw, &nonce)?;
        let user = p["connection"]["username"]
            .as_str()
            .ok_or("CONFIG_INVALID")?;
        db.send(HandshakeResponse::new(
            Some(auth),
            (8, 4, 0),
            Some(user.as_bytes()),
            None::<&[u8]>,
            Some(plugin),
            caps,
            None,
            0,
        ))?;
        let mut salt = nonce;
        for _ in 0..8 {
            let resp = db.read()?;
            match resp.as_slice() {
                [0, ..] => return Ok(db),
                [254, rest @ ..] => {
                    let end = rest.iter().position(|b| *b == 0).ok_or(CONNECT)?;
                    let alg = AuthPlugin::from_bytes(&rest[..end]);
                    let data = &rest[end + 1..];
                    salt = data.strip_suffix(&[0]).unwrap_or(data).to_vec();
                    db.write(&auth_data(&alg, pw, &salt)?)?;
                }
                [1, 3] => continue,
                [1, 4] => {
                    let mut secret = pw.as_bytes().to_vec();
                    secret.push(0);
                    if !tls {
                        if salt.is_empty() {
                            return Err(CONNECT);
                        }
                        db.write(&[2])?;
                        let pubkey = db.read()?;
                        let [1, pem @ ..] = pubkey.as_slice() else {
                            return Err(CONNECT);
                        };
                        let pem = std::str::from_utf8(pem.strip_suffix(&[0]).unwrap_or(pem))
                            .map_err(|_| CONNECT)?;
                        let key = RsaPublicKey::from_public_key_pem(pem).map_err(|_| CONNECT)?;
                        for (i, b) in secret.iter_mut().enumerate() {
                            *b ^= salt[i % salt.len()];
                        }
                        secret = key
                            .encrypt(&mut rand::rngs::OsRng, Oaep::new::<sha1::Sha1>(), &secret)
                            .map_err(|_| CONNECT)?;
                    }
                    db.write(&secret)?;
                }
                _ => return Err(CONNECT),
            }
        }
        Err(CONNECT)
    }
    fn command(&mut self, cmd: u8, data: &[u8]) -> Result<()> {
        self.seq = 0;
        let mut b = vec![cmd];
        b.extend_from_slice(data);
        self.write(&b)
    }
    pub fn exec(&mut self, sql: &str) -> Result<()> {
        self.command(3, sql.as_bytes())?;
        if self.read()?.first() != Some(&0) {
            return Err(BAD);
        }
        Ok(())
    }
    fn fields(&mut self, n: usize) -> Result<Arc<[Column]>> {
        let mut fields = Vec::new();
        for _ in 0..n {
            fields.push(ParseBuf(&self.read()?).parse(()).map_err(|_| BAD)?);
        }
        if n > 0 && !eof(&self.read()?) {
            return Err(BAD);
        }
        Ok(fields.into())
    }
    pub fn query(
        &mut self,
        sql: &str,
        params: Option<&[Value]>,
        mut visit: impl FnMut(&[Column], Option<Vec<Value>>) -> Result<bool>,
    ) -> Result<bool> {
        let mut stmt = None;
        if let Some(params) = params {
            self.command(22, sql.as_bytes())?;
            match self.read() {
                Err("QUERY_UNSUPPORTED") if params.is_empty() => self.command(3, sql.as_bytes())?,
                resp => {
                    let raw = resp?;
                    let s: StmtPacket = ParseBuf(&raw).parse(()).map_err(|_| BAD)?;
                    if usize::from(s.num_params()) != params.len() {
                        return Err("INVALID_ARGUMENT");
                    }
                    self.fields(params.len())?;
                    self.fields(s.num_columns().into())?;
                    let (cmd, long) =
                        ComStmtExecuteRequestBuilder::new(s.statement_id()).build(params);
                    if long {
                        return Err(RESOURCE);
                    }
                    self.seq = 0;
                    self.send(cmd)?;
                    stmt = Some(s.statement_id());
                }
            }
        } else {
            self.command(3, sql.as_bytes())?;
        }
        let raw = self.read()?;
        let mut header = ParseBuf(&raw);
        let n = header
            .checked_eat_lenenc_int()
            .filter(|n| *n > 0 && *n <= 65535)
            .ok_or(BAD)?;
        let cols = self.fields(n as usize)?;
        if !visit(&cols, None)? {
            return Ok(false);
        }
        loop {
            let raw = self.read()?;
            if eof(&raw) {
                break;
            }
            let mut bytes = ParseBuf(&raw);
            let row = if stmt.is_some() {
                if raw.first() != Some(&0) {
                    return Err(BAD);
                }
                bytes
                    .parse::<RowDeserializer<ServerSide, Binary>>(cols.clone())
                    .map_err(|_| BAD)?
                    .into_inner()
            } else {
                bytes
                    .parse::<RowDeserializer<ServerSide, Text>>(cols.clone())
                    .map_err(|_| BAD)?
                    .into_inner()
            };
            if !bytes.is_empty() {
                return Err(BAD);
            }
            if !visit(&cols, Some(row.unwrap()))? {
                return Ok(false);
            }
        }
        if let Some(id) = stmt {
            self.command(25, &id.to_le_bytes())?
        }
        Ok(true)
    }
}
fn eof(p: &[u8]) -> bool {
    p.len() < 9 && p.first() == Some(&254)
}
fn auth_data(plugin: &AuthPlugin<'_>, pw: &str, salt: &[u8]) -> Result<Vec<u8>> {
    match plugin {
        AuthPlugin::MysqlNativePassword | AuthPlugin::CachingSha2Password => Ok(plugin
            .gen_data(Some(pw), salt)
            .map(|s| s.to_vec())
            .unwrap_or_default()),
        _ => Err(CONNECT),
    }
}
