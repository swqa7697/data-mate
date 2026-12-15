//! The default macOS Keychain stores one non-synchronizing item per installation.

use crate::MAX_KEYSET;
use std::ffi::{CString, c_char, c_int};
use std::sync::Mutex;
use zeroize::Zeroizing;

unsafe extern "C" {
    fn dm_keychain_access(
        op: c_int,
        account: *const c_char,
        interactive: bool,
        key: *const u8,
        len: usize,
        out: *mut u8,
        cap: usize,
        written: *mut usize,
    ) -> c_int;
}

static GATE: Mutex<()> = Mutex::new(());
#[derive(Clone, Copy, Debug)]
#[repr(i32)]
pub enum Error {
    Missing = 1,
    Denied = 2,
    Locked = 3,
    Unavailable = 5,
}

pub struct Keychain {
    pub interactive: bool,
}
impl Keychain {
    pub fn load(&self, account: &str) -> Result<Zeroizing<Vec<u8>>, Error> {
        self.access(0, account, &[])
    }
    pub fn create_if_absent(&self, account: &str, key: &[u8]) -> Result<Zeroizing<Vec<u8>>, Error> {
        if key.is_empty() || key.len() > MAX_KEYSET {
            return Err(Error::Unavailable);
        }
        self.access(1, account, key)
    }
    pub fn delete(&self, account: &str) -> Result<(), Error> {
        self.access(2, account, &[]).map(drop)
    }
    fn access(
        &self,
        mut op: c_int,
        account: &str,
        key: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, Error> {
        if account.len() != 64
            || !account
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(Error::Unavailable);
        }
        let account = CString::new(account).map_err(|_| Error::Unavailable)?;
        let _guard = GATE.lock().map_err(|_| Error::Unavailable)?;
        loop {
            let mut out = Zeroizing::new(if op == 0 { vec![0; MAX_KEYSET] } else { vec![] });
            let mut written = 0;
            // SAFETY: The validated account, key, and output live for the entire native call.
            let status = unsafe {
                dm_keychain_access(
                    op,
                    account.as_ptr(),
                    self.interactive,
                    key.as_ptr(),
                    key.len(),
                    out.as_mut_ptr(),
                    out.len(),
                    &mut written,
                )
            };
            match (op, status) {
                (0, 0) if written > 0 && written <= out.len() => {
                    out.truncate(written);
                    return Ok(out);
                }
                (1, 0) => return Ok(Zeroizing::new(key.to_vec())),
                (1, 4) => op = 0,
                (2, 0 | 1) => return Ok(out),
                (_, 1) => return Err(Error::Missing),
                (_, 2) => return Err(Error::Denied),
                (_, 3) => return Err(Error::Locked),
                _ => return Err(Error::Unavailable),
            }
        }
    }
}

#[cfg(test)]
mod native_test {
    use super::{Error, Keychain};
    use sha2::{Digest, Sha256};
    use std::path::{Path, PathBuf};
    use std::process::Command;

    fn compile_fixture(dir: &Path, name: &str) -> PathBuf {
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../internal/vault/testdata/native")
            .join(format!("{name}.c.txt"));
        let executable = dir.join(name);
        let compilation = Command::new("clang")
            .args([
                "-x",
                "c",
                "-Wno-deprecated-declarations",
                "-framework",
                "Security",
                "-framework",
                "CoreFoundation",
            ])
            .arg(source)
            .arg("-o")
            .arg(&executable)
            .output()
            .unwrap();
        assert!(
            compilation.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&compilation.stderr)
        );
        executable
    }

    #[test]
    #[ignore = "requires an isolated macOS login session with an unlocked default Keychain"]
    fn native_keychain_lifecycle() {
        let store = Keychain { interactive: false };
        if let Ok(account) = std::env::var("DATA_MATE_NATIVE_KEYCHAIN_FIXTURE_ACCOUNT") {
            let bytes = store.load(&account).unwrap();
            assert_eq!(
                format!("{:x}", Sha256::digest(bytes.as_slice())),
                std::env::var("DATA_MATE_NATIVE_KEYCHAIN_FIXTURE_DIGEST").unwrap()
            );
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let metadata = compile_fixture(dir.path(), "metadata");
        let boundaries = Command::new(compile_fixture(dir.path(), "boundaries"))
            .arg(dir.path().join("isolated.keychain"))
            .output()
            .unwrap();
        assert!(
            boundaries.status.success(),
            "{}",
            String::from_utf8_lossy(&boundaries.stderr)
        );
        let account = format!("{:x}", Sha256::digest(uuid::Uuid::new_v4().as_bytes()));
        let count = |expected: &[u8]| {
            let output = Command::new(&metadata)
                .args(["count", &account])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(output.stdout, expected);
        };
        count(b"0\n");
        assert!(matches!(store.load(&account), Err(Error::Missing)));
        struct Cleanup(String);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = Keychain { interactive: false }.delete(&self.0);
            }
        }
        let raw = crate::generate_keyset().unwrap();
        let _cleanup = Cleanup(account.clone());
        assert_eq!(*store.create_if_absent(&account, &raw).unwrap(), *raw);
        assert_eq!(
            *store.create_if_absent(&account, b"unrelated").unwrap(),
            *raw
        );
        count(b"1\n");
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "--ignored",
                "keychain::native_test::native_keychain_lifecycle",
            ])
            .env("DATA_MATE_NATIVE_KEYCHAIN_FIXTURE_ACCOUNT", &account)
            .env(
                "DATA_MATE_NATIVE_KEYCHAIN_FIXTURE_DIGEST",
                format!("{:x}", Sha256::digest(raw.as_slice())),
            )
            .status()
            .unwrap();
        assert!(status.success());
        store.delete(&account).unwrap();
        count(b"0\n");
        assert!(matches!(store.load(&account), Err(Error::Missing)));
    }
}
