//! Request admission for one authenticated MCP session. The caller serializes access.
use crate::json;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::collections::HashMap;

const INVALID: i32 = -32600;
const NOT_FOUND: i32 = -32601;
const BUSY: i32 = -32000;

#[derive(Default)]
pub struct Session {
    pending: HashMap<String, Pending>,
    phase: Phase,
}
#[derive(Default, PartialEq, Eq)]
enum Phase {
    #[default]
    New,
    Initializing,
    Initialized,
    Ready,
}
struct Pending {
    wire_id: Box<RawValue>,
    initializes: bool,
    cancelled: bool,
}

#[derive(Default, Serialize)]
struct Decision {
    #[serde(skip_serializing_if = "Option::is_none")]
    method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    params: Option<Box<RawValue>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<Box<RawValue>>,
}
impl Decision {
    fn reject(code: i32, id: Option<&RawValue>) -> Self {
        Self {
            error: Some(code),
            id: id.map(ToOwned::to_owned),
            ..Self::default()
        }
    }
}

fn request_key(raw: &RawValue) -> Option<String> {
    if raw.get().starts_with('"') {
        Some(format!("string:{}", json::string_value(raw.get())?))
    } else {
        Some(format!("number:{}", raw.get().parse::<i64>().ok()?))
    }
}
// The original command accepts JSON member names case-insensitively and keeps
// the last matching member. Preserve that behavior for existing MCP clients.
#[derive(Default)]
struct Wire<'a> {
    version: Option<&'a RawValue>,
    method: Option<&'a RawValue>,
    id: Option<&'a RawValue>,
    params: Option<&'a RawValue>,
    response: bool,
}
impl<'de> Deserialize<'de> for Wire<'de> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Wire<'de>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("request object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut entries: A,
            ) -> Result<Self::Value, A::Error> {
                let mut wire = Wire::default();
                while let Some((key, value)) = entries.next_entry::<String, &RawValue>()? {
                    match key.to_ascii_lowercase().as_str() {
                        "jsonrpc" => wire.version = Some(value),
                        "method" => wire.method = Some(value),
                        "id" => wire.id = Some(value),
                        "params" => wire.params = Some(value),
                        _ => {}
                    }
                    wire.response |= matches!(key.as_str(), "result" | "error");
                }
                Ok(wire)
            }
        }
        d.deserialize_map(Visitor)
    }
}
impl Session {
    fn receive(&mut self, data: &[u8]) -> Decision {
        let reject = || Decision::reject(INVALID, None);
        if let Err(e) = json::validate(data, 0) {
            return Decision::reject(
                if matches!(e, json::Invalid::Syntax | json::Invalid::Depth)
                    && serde_json::from_slice::<&RawValue>(data).is_err()
                {
                    -32700
                } else {
                    INVALID
                },
                None,
            );
        }
        let Ok(wire) = serde_json::from_slice::<Wire>(data) else {
            return reject();
        };
        if wire
            .version
            .and_then(|v| json::string_value(v.get()))
            .as_deref()
            != Some("2.0")
        {
            return reject();
        }
        let method = match wire.method.filter(|v| v.get() != "null") {
            None if wire.response => return Decision::default(),
            None => return reject(),
            Some(v) => match json::string_value(v.get()) {
                Some(s) => s,
                None => return reject(),
            },
        };
        let key = match wire.id {
            Some(v) => match request_key(v) {
                Some(s) => Some(s),
                None => return reject(),
            },
            None => None,
        };
        let admit = |key, params| Decision {
            method: Some(method.to_string()),
            key,
            params,
            ..Decision::default()
        };
        if let Some(key) = key {
            if !method.is_empty() && self.pending.contains_key(&key) {
                return Decision::default();
            }
            let error = match method.as_ref() {
                "" => Some(INVALID),
                "server/discover" => Some(NOT_FOUND),
                "initialize" if self.phase != Phase::New => Some(INVALID),
                m if m != "initialize" && m != "ping" && self.phase != Phase::Ready => {
                    Some(INVALID)
                }
                _ if self.pending.len() >= 16 => Some(BUSY),
                _ => None,
            };
            if let Some(code) = error {
                Decision {
                    method: Some(method.to_string()),
                    ..Decision::reject(code, wire.id)
                }
            } else {
                let initializes = method == "initialize";
                if initializes {
                    self.phase = Phase::Initializing;
                }
                self.pending.insert(
                    key.clone(),
                    Pending {
                        initializes,
                        cancelled: false,
                        wire_id: wire.id.unwrap().to_owned(),
                    },
                );
                admit(Some(key), wire.params.map(ToOwned::to_owned))
            }
        } else {
            match method.as_ref() {
                "notifications/initialized"
                    if self.phase == Phase::Initialized
                        && wire
                            .params
                            .is_none_or(|p| p.get() == "null" || p.get().starts_with('{')) =>
                {
                    self.phase = Phase::Ready;
                    admit(None, wire.params.map(ToOwned::to_owned))
                }
                "notifications/cancelled" if self.phase == Phase::Ready => {
                    let target = wire
                        .params
                        .and_then(|p| {
                            serde_json::from_str::<HashMap<String, &RawValue>>(p.get()).ok()
                        })
                        .and_then(|map| {
                            map.iter()
                                .find(|(k, _)| k.eq_ignore_ascii_case("requestId"))
                                .and_then(|(_, v)| request_key(v))
                        });
                    let Some(key) = target else {
                        return Decision::default();
                    };
                    let Some(p) = self.pending.get_mut(&key) else {
                        return Decision::default();
                    };
                    if p.cancelled {
                        return Decision::default();
                    }
                    p.cancelled = true;
                    let params =
                        serde_json::value::to_raw_value(&serde_json::json!({"requestId":key}))
                            .unwrap();
                    admit(None, Some(params))
                }
                _ => Decision::default(),
            }
        }
    }
    fn finish(&mut self, key: &str, success: bool) -> Vec<u8> {
        let Some(p) = self.pending.remove(key) else {
            return Vec::new();
        };
        if p.initializes {
            self.phase = if success {
                Phase::Initialized
            } else {
                Phase::New
            };
        }
        p.wire_id.get().as_bytes().to_vec()
    }
}

mod catalog;
mod protocol;
mod stream;
pub use stream::{Backend, serve};

#[cfg(test)]
mod tests;
