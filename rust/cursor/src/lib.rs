//! Process-local authentication for database pagination and private cache bindings.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::sync::OnceLock;

pub const MAX_LENGTH: usize = 2048;

pub struct Key([u8; 32]);
impl Key {
    pub fn new() -> Result<Self, &'static str> {
        let mut key = [0; 32];
        getrandom::fill(&mut key).map_err(|_| "RESOURCE_LIMIT")?;
        Ok(Self(key))
    }
    pub fn process() -> Result<&'static Self, &'static str> {
        static KEY: OnceLock<Result<Key, &'static str>> = OnceLock::new();
        KEY.get_or_init(Self::new).as_ref().map_err(|e| *e)
    }
    fn mac(&self, domain: &[u8]) -> Hmac<Sha256> {
        let mut mac = Hmac::new_from_slice(&self.0).expect("SHA-256 accepts 32-byte keys");
        mac.update(&(domain.len() as u64).to_be_bytes());
        mac.update(domain);
        mac
    }
    pub fn digest(&self, domain: &[u8], parts: &[&[u8]]) -> [u8; 32] {
        let mut mac = self.mac(domain);
        for part in parts {
            mac.update(&(part.len() as u64).to_be_bytes());
            mac.update(part);
        }
        mac.finalize().into_bytes().into()
    }
    pub fn encode(&self, bind: &[u8], body: &[u8]) -> Result<String, &'static str> {
        if body.len() > MAX_LENGTH * 3 / 4 - 32 {
            return Err("RESOURCE_LIMIT");
        }
        let mut mac = self.mac(b"cursor");
        mac.update(&(bind.len() as u64).to_be_bytes());
        mac.update(bind);
        mac.update(body);
        let mut signed = Vec::with_capacity(body.len() + 32);
        signed.extend_from_slice(body);
        signed.extend_from_slice(&mac.finalize().into_bytes());
        Ok(URL_SAFE_NO_PAD.encode(signed))
    }
    pub fn decode(&self, bind: &[u8], token: &str) -> Result<Vec<u8>, &'static str> {
        const STALE: &str = "STALE_CURSOR";
        if token.len() > MAX_LENGTH {
            return Err(STALE);
        }
        let mut bytes = URL_SAFE_NO_PAD.decode(token).map_err(|_| STALE)?;
        let n = bytes
            .len()
            .checked_sub(32)
            .filter(|n| *n > 0)
            .ok_or(STALE)?;
        let (body, tag) = bytes.split_at(n);
        let mut mac = self.mac(b"cursor");
        mac.update(&(bind.len() as u64).to_be_bytes());
        mac.update(bind);
        mac.update(body);
        mac.verify_slice(tag).map_err(|_| STALE)?;
        bytes.truncate(n);
        Ok(bytes)
    }
}
