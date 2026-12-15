//! MCP control methods and tool selection. Tool arguments retain their original JSON bytes.
use super::catalog::TOOLS;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json, value::RawValue};
use std::collections::HashMap;
const INVALID: i32 = -32602;
const REQUEST: i32 = -32600;
const INTERNAL: i32 = -32603;
const METHOD: i32 = -32601;
#[derive(Serialize, Default)]
pub(super) struct Reply<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) arguments: Option<&'a RawValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) error: Option<i32>,
}
type Members<'a> = HashMap<String, &'a RawValue>;
fn object(s: &str) -> Option<Members<'_>> {
    // Preserve the final case-insensitive member as in the original CLI's decoder.
    struct Fields<'a>(Members<'a>);
    impl<'de> Deserialize<'de> for Fields<'de> {
        fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct Visitor;
            impl<'de> serde::de::Visitor<'de> for Visitor {
                type Value = Fields<'de>;
                fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                    f.write_str("object")
                }
                fn visit_map<A: serde::de::MapAccess<'de>>(
                    self,
                    mut a: A,
                ) -> Result<Self::Value, A::Error> {
                    let mut m = HashMap::new();
                    while let Some((key, value)) = a.next_entry::<String, &'de RawValue>()? {
                        m.insert(key.to_ascii_lowercase(), value);
                    }
                    Ok(Fields(m))
                }
            }
            d.deserialize_map(Visitor)
        }
    }
    serde_json::from_str::<Fields>(s).ok().map(|f| f.0)
}
fn optional_object(m: &Members<'_>, field: &str) -> bool {
    m.get(field)
        .is_none_or(|v| v.get() == "null" || v.get().starts_with('{'))
}
fn optional_string(m: &Members<'_>, field: &str) -> Result<String, i32> {
    match m.get(field) {
        None => Ok(String::new()),
        Some(v) if v.get() == "null" => Ok(String::new()),
        Some(v) => serde_json::from_str(v.get()).map_err(|_| INVALID),
    }
}
pub(super) fn control<'a>(method: &str, raw: &'a str, version: &str) -> Result<Reply<'a>, i32> {
    let missing = raw.is_empty() || raw == "null";
    let invalid = if method == "initialize" {
        INTERNAL
    } else {
        INVALID
    };
    let optional = matches!(
        method,
        "ping" | "tools/list" | "prompts/list" | "resources/list" | "resources/templates/list"
    );
    match method {
        "ping"
        | "tools/list"
        | "resources/list"
        | "resources/templates/list"
        | "prompts/list"
        | "initialize"
        | "tools/call"
        | "logging/setLevel"
        | "prompts/get"
        | "resources/read"
        | "completion/complete"
        | "resources/subscribe"
        | "resources/unsubscribe" => {}
        "notifications/initialized" => return Err(REQUEST),
        "notifications/cancelled" => {
            return Err(if raw.is_empty() || (!missing && !raw.starts_with('{')) {
                INTERNAL
            } else {
                REQUEST
            });
        }
        _ => return Err(METHOD),
    }
    if missing && !optional {
        return Err(if method == "initialize" && raw == "null" {
            INTERNAL
        } else {
            REQUEST
        });
    }
    let m = if missing {
        HashMap::new()
    } else {
        object(raw).ok_or(invalid)?
    };
    if !optional_object(&m, "_meta") {
        return Err(invalid);
    }
    let v = match method {
        "initialize" => {
            optional_string(&m, "protocolversion").map_err(|_| INTERNAL)?;
            for k in ["capabilities", "clientinfo"] {
                if !optional_object(&m, k) {
                    return Err(INTERNAL);
                }
            }
            if let Some(info) = m.get("clientinfo").and_then(|v| object(v.get())) {
                for k in ["name", "version", "title", "websiteurl", "description"] {
                    optional_string(&info, k).map_err(|_| INTERNAL)?;
                }
            }
            if let Some(cap) = m.get("capabilities").and_then(|v| object(v.get())) {
                for k in [
                    "experimental",
                    "extensions",
                    "roots",
                    "sampling",
                    "elicitation",
                    "tasks",
                ] {
                    if !optional_object(&cap, k) {
                        return Err(INTERNAL);
                    }
                }
            }
            json!({"capabilities":{"logging":{},"tools":{"listChanged":true}},"protocolVersion":"2025-11-25","serverInfo":{"name":"data-mate","version":version}})
        }
        "ping" => json!({}),
        "logging/setLevel" => {
            optional_string(&m, "level")?;
            json!({})
        }
        "tools/list" | "resources/list" | "resources/templates/list" | "prompts/list" => {
            if !optional_string(&m, "cursor")?.is_empty() {
                return Err(INVALID);
            }
            match method {
                "tools/list" => json!({"ttlMs":0,"cacheScope":"public","tools":*TOOLS}),
                "resources/list" => json!({"ttlMs":0,"cacheScope":"public","resources":[]}),
                "resources/templates/list" => {
                    json!({"ttlMs":0,"cacheScope":"public","resourceTemplates":[]})
                }
                _ => json!({"ttlMs":0,"cacheScope":"public","prompts":[]}),
            }
        }
        "tools/call" => {
            let name = optional_string(&m, "name")?;
            if !super::catalog::valid_input(&name, m.get("arguments").copied()) {
                return Err(INVALID);
            }
            return Ok(Reply {
                tool: Some(name),
                arguments: m.get("arguments").copied(),
                ..Reply::default()
            });
        }
        "resources/subscribe" | "resources/unsubscribe" => {
            optional_string(&m, "uri")?;
            return Err(METHOD);
        }
        "completion/complete" => {
            let arg = m
                .get("argument")
                .and_then(|v| object(v.get()))
                .ok_or(INVALID)?;
            if optional_string(&arg, "name")?.is_empty()
                || m.get("ref").and_then(|v| object(v.get())).is_none()
            {
                return Err(INVALID);
            }
            return Err(METHOD);
        }
        _ => return Err(INVALID),
    };
    Ok(Reply {
        result: Some(v),
        ..Reply::default()
    })
}
