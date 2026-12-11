//! A private OS key-store substitute. This fixture never contacts an OS credential provider.
use data_mate_vault::provider::{Error, Key, Operation, Provider, Result};
use std::sync::Mutex;
#[derive(Default)]
pub struct Keys {
    pub state: Mutex<State>,
}
#[derive(Default)]
pub struct State {
    pub bytes: Option<Key>,
    pub account: String,
    pub denied: bool,
    pub interrupt_creation: bool,
    pub calls: usize,
}
impl Provider for Keys {
    fn access(&self, account: &str, operation: Operation<'_>) -> Result<Key> {
        let mut s = self.state.lock().unwrap();
        s.calls += 1;
        if s.denied {
            return Err(Error::Denied);
        }
        match operation {
            Operation::Load if s.account == account => s.bytes.clone().ok_or(Error::Missing),
            Operation::Load => Err(Error::Missing),
            Operation::CreateIfAbsent(raw) => {
                assert!(s.account.is_empty() || s.account == account);
                s.account = account.to_owned();
                let saved = s.bytes.get_or_insert_with(|| raw.to_vec().into()).clone();
                if std::mem::take(&mut s.interrupt_creation) {
                    Err(Error::Unavailable)
                } else {
                    Ok(saved)
                }
            }
            _ => panic!("unexpected operation"),
        }
    }
}
