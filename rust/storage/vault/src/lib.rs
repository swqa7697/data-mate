//! Tink keysets and authenticated encryption for saved credential bundles.

use tink_core::keyset::{self, Handle};
use tink_proto::{
    AesGcmKey, KeyStatusType, Keyset, OutputPrefixType, key_data::KeyMaterialType, prost::Message,
};
use zeroize::{Zeroize, Zeroizing};

pub mod mutation;
pub mod provider;
pub mod repository;

pub const MAX_KEYSET: usize = 64 << 10;
pub const MAX_PLAINTEXT: usize = 4 << 20;
pub const MAX_CIPHERTEXT: usize = MAX_PLAINTEXT + 33;

#[derive(Debug)]
pub struct InvalidKey;

pub fn generate_keyset() -> Result<Zeroizing<Vec<u8>>, InvalidKey> {
    tink_aead::init();
    let key = Handle::new(&tink_aead::aes256_gcm_key_template()).map_err(|_| InvalidKey)?;
    let mut out = Zeroizing::new(Vec::new());
    keyset::insecure::write(&key, &mut keyset::BinaryWriter::new(&mut *out))
        .map_err(|_| InvalidKey)?;
    Ok(out)
}

pub struct Cipher {
    handle: Handle,
}
impl Cipher {
    pub fn from_keyset(bytes: &[u8]) -> Result<Self, InvalidKey> {
        if bytes.is_empty() || bytes.len() > MAX_KEYSET {
            return Err(InvalidKey);
        }
        tink_aead::init();
        let set = Keyset::decode(bytes).map_err(|_| InvalidKey)?;
        let [key] = set.key.as_slice() else {
            return Err(InvalidKey);
        };
        let data = key.key_data.as_ref().ok_or(InvalidKey)?;
        if key.key_id != set.primary_key_id
            || key.status != KeyStatusType::Enabled as i32
            || key.output_prefix_type != OutputPrefixType::Tink as i32
            || data.key_material_type != KeyMaterialType::Symmetric as i32
            || data.type_url != tink_aead::AES_GCM_TYPE_URL
        {
            return Err(InvalidKey);
        }
        let mut aes = AesGcmKey::decode(data.value.as_slice()).map_err(|_| InvalidKey)?;
        let valid = aes.version == 0 && aes.key_value.len() == 32;
        aes.key_value.zeroize();
        if !valid {
            return Err(InvalidKey);
        }
        let handle = keyset::insecure::new_handle(set).map_err(|_| InvalidKey)?;
        tink_aead::new(&handle).map_err(|_| InvalidKey)?;
        Ok(Self { handle })
    }
    pub fn encrypt(&self, data: &[u8], aad: &[u8]) -> Result<Vec<u8>, InvalidKey> {
        if data.len() > MAX_PLAINTEXT {
            return Err(InvalidKey);
        }
        tink_aead::new(&self.handle)
            .and_then(|a| a.encrypt(data, aad))
            .map_err(|_| InvalidKey)
    }
    pub fn decrypt(&self, data: &[u8], aad: &[u8]) -> Result<Zeroizing<Vec<u8>>, InvalidKey> {
        if data.len() > MAX_CIPHERTEXT {
            return Err(InvalidKey);
        }
        tink_aead::new(&self.handle)
            .and_then(|a| a.decrypt(data, aad))
            .map(Zeroizing::new)
            .map_err(|_| InvalidKey)
    }
}

#[cfg(target_os = "macos")]
pub mod keychain;

#[cfg(target_os = "linux")]
pub mod secret_service;
