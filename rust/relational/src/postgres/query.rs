use super::{
    INVALID, RESOURCE, Result, UNSUPPORTED, text,
    wire::{Session, Stream},
};
use crate::postgres_codec::{self, Scalar};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    time::Instant,
};

struct Type {
    base: u32,
    element: u32,
    name: String,
    delimiter: u8,
}

fn base_type(types: &HashMap<u32, Type>, mut oid: u32) -> Result<(u32, &Type)> {
    let mut seen = HashSet::new();
    loop {
        let t = types.get(&oid).ok_or(UNSUPPORTED)?;
        if t.base == 0 {
            return Ok((oid, t));
        }
        if !seen.insert(oid) {
            return Err(UNSUPPORTED);
        }
        oid = t.base;
    }
}

fn encoding(types: &HashMap<u32, Type>, mut oid: u32) -> Result<Option<&'static str>> {
    let mut seen = HashSet::new();
    loop {
        let (base, t) = base_type(types, oid)?;
        if !seen.insert(base) {
            return Err(UNSUPPORTED);
        }
        if t.element == 0 {
            return Ok(match base {
                17 => Some("base64"),
                16 | 20 | 21 | 23 | 25 | 114 | 700 | 701 | 1042 | 1043 | 1082 | 1083 | 1114
                | 1184 | 1700 | 2950 | 3802 => None,
                _ => Some("postgres_text"),
            });
        }
        oid = t.element;
    }
}

#[derive(serde::Serialize)]
#[serde(untagged)]
enum Cell {
    Plain(Value),
    Raw(Box<serde_json::value::RawValue>),
    Array(Vec<Cell>),
    Text(String),
}
// The JSON type permits duplicate object members. Compact only insignificant whitespace.
fn raw_json(s: &str) -> Result<Box<serde_json::value::RawValue>> {
    let compact = crate::params::compact(s);
    serde_json::value::RawValue::from_string(compact).map_err(|_| UNSUPPORTED)
}
fn scalar(oid: u32, s: &str) -> Result<Cell> {
    let v = match postgres_codec::decode(oid, s.as_bytes()).ok_or(UNSUPPORTED)? {
        Scalar::Boolean(v) => Cell::Plain(v.into()),
        Scalar::Integer(v) => Cell::Plain(v.into()),
        Scalar::Float32(v) => {
            Cell::Raw(serde_json::value::to_raw_value(&v).map_err(|_| UNSUPPORTED)?)
        }
        Scalar::Float64(v) => Cell::Plain(json!(v)),
        Scalar::Text(v) => Cell::Text(v.to_owned()),
        Scalar::Encoded(v) => Cell::Text(v),
        Scalar::Json(v) => Cell::Raw(raw_json(v)?),
    };
    Ok(v)
}

fn decode(types: &HashMap<u32, Type>, oid: u32, text: &str) -> Result<Cell> {
    let (id, t) = base_type(types, oid)?;
    if t.element == 0 {
        return if encoding(types, oid)? == Some("postgres_text") {
            Ok(Cell::Text(text.into()))
        } else {
            scalar(id, text)
        };
    }
    let delimiter = types.get(&t.element).ok_or(UNSUPPORTED)?.delimiter;
    let mut bytes = text.as_bytes();
    if bytes.starts_with(b"[") {
        let start = bytes.iter().position(|&c| c == b'=').ok_or(UNSUPPORTED)?;
        bytes = &bytes[start + 1..];
    }
    let mut i = 0;
    let value = array(bytes, &mut i, delimiter, 1, &|s| {
        decode(types, t.element, s)
    })?;
    if i != bytes.len() {
        return Err(UNSUPPORTED);
    }
    Ok(value)
}

fn array(
    bytes: &[u8],
    i: &mut usize,
    sep: u8,
    depth: u8,
    decode: &impl Fn(&str) -> Result<Cell>,
) -> Result<Cell> {
    if depth > 6 || bytes.get(*i) != Some(&b'{') {
        return Err(UNSUPPORTED);
    }
    *i += 1;
    let mut values = Vec::new();
    if bytes.get(*i) == Some(&b'}') {
        *i += 1;
        return Ok(Cell::Array(values));
    }
    loop {
        if bytes.get(*i) == Some(&b'{') {
            values.push(array(bytes, i, sep, depth + 1, decode)?);
        } else {
            let mut token = Vec::new();
            let quoted = bytes.get(*i) == Some(&b'"');
            let mut escaped = false;
            if quoted {
                *i += 1;
            }
            loop {
                let c = *bytes.get(*i).ok_or(UNSUPPORTED)?;
                if quoted && c == b'"' {
                    *i += 1;
                    break;
                }
                if !quoted && (c == sep || c == b'}') {
                    break;
                }
                *i += 1;
                if c == b'\\' {
                    escaped = true;
                    token.push(*bytes.get(*i).ok_or(UNSUPPORTED)?);
                    *i += 1;
                } else {
                    token.push(c);
                }
            }
            let s = std::str::from_utf8(&token).map_err(|_| UNSUPPORTED)?;
            values.push(if !quoted && !escaped && s.eq_ignore_ascii_case("NULL") {
                Cell::Plain(Value::Null)
            } else {
                decode(s)?
            });
        }
        match bytes.get(*i) {
            Some(b'}') => {
                *i += 1;
                return Ok(Cell::Array(values));
            }
            Some(&c) if c == sep => *i += 1,
            _ => return Err(UNSUPPORTED),
        }
    }
}

pub(super) fn execute<S: Stream>(
    db: &mut Session<S>,
    profile: &Value,
    args: &Value,
    cap: usize,
) -> Result<(Vec<u8>, bool)> {
    let start = Instant::now();
    let limit = profile["limits"]["max_rows"].as_u64().unwrap_or(50_000);
    let requested = args
        .get("row_limit")
        .map(|v| v.as_u64().ok_or(INVALID))
        .transpose()?
        .unwrap_or(0);
    if requested > limit || limit == 0 {
        return Err(INVALID);
    }
    let max = if requested == 0 { limit } else { requested } as usize;
    let params = match args.get("parameters") {
        None | Some(Value::Null) => &[][..],
        Some(v) => v.as_array().ok_or(INVALID)?.as_slice(),
    };
    if params.len() > u16::MAX as usize {
        return Err(INVALID);
    }
    let values = params
        .iter()
        .map(|v| match v {
            Value::Null => Ok(None),
            Value::String(s) if s.contains('\0') => Err(INVALID),
            Value::String(s) => Ok(Some(s.clone())),
            v => Ok(Some(v.to_string())),
        })
        .collect::<Result<Vec<_>>>()?;
    let (count, fields) = db.prepare("data_mate_query", text(args, "sql")?)?;
    if count != params.len() {
        return Err(INVALID);
    }
    let ids = fields
        .iter()
        .map(|c| c.oid.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let mut types = HashMap::new();
    for row in db.rows(
        include_str!("sql/result_types.sql"),
        &[Some(format!("{{{ids}}}"))],
        usize::MAX,
    )? {
        let [
            Some(id),
            Some(base),
            Some(element),
            Some(name),
            Some(delimiter),
        ] = row.as_slice()
        else {
            return Err(UNSUPPORTED);
        };
        if delimiter.len() != 1 {
            return Err(UNSUPPORTED);
        }
        types.insert(
            id.parse().map_err(|_| UNSUPPORTED)?,
            Type {
                base: base.parse().map_err(|_| UNSUPPORTED)?,
                element: element.parse().map_err(|_| UNSUPPORTED)?,
                name: name.clone(),
                delimiter: delimiter.as_bytes()[0],
            },
        );
    }
    let mut columns = vec![];
    for f in &fields {
        let mut c = json!({"name":f.name,"type":types.get(&f.oid).ok_or(UNSUPPORTED)?.name});
        if let Some(enc) = encoding(&types, f.oid)? {
            c["encoding"] = enc.into();
        }
        columns.push(c);
    }
    let mut out = json!({"connection":profile["alias"],"columns":columns,"rows":[],"row_count":max,"truncated":false,"elapsed_ms":i64::MAX});
    let header = if cap > 0 {
        crate::budget::size(&out, false)?
    } else {
        0
    };
    if header > cap {
        return Err(RESOURCE);
    }
    let mut used = header;
    let mut rows = Vec::new();
    let done = db.execute("data_mate_query", &values, &fields, |row| {
        if rows.len() == max {
            return Ok(false);
        }
        let values = row
            .into_iter()
            .zip(&fields)
            .map(|(v, f)| {
                v.map(|s| decode(&types, f.oid, &s))
                    .transpose()
                    .map(|v| v.unwrap_or(Cell::Plain(Value::Null)))
            })
            .collect::<Result<Vec<_>>>()?;
        if cap > 0 {
            let cost = crate::budget::row_cost(&values, rows.len())?;
            used = used.checked_add(cost).ok_or(RESOURCE)?;
            if used > cap {
                return Ok(false);
            }
        }
        rows.push(values);
        Ok(true)
    })?;
    out["truncated"] = (!done).into();
    out["row_count"] = rows.len().into();

    out["elapsed_ms"] = (start.elapsed().as_millis() as u64).into();
    // Serialize rows directly so JSON database values retain duplicate keys and exact numbers.
    let header = out.as_object_mut().ok_or(UNSUPPORTED)?;
    header.remove("rows");
    let mut encoded = serde_json::to_vec(header).map_err(|_| UNSUPPORTED)?;
    encoded.pop();
    encoded.extend_from_slice(br#","rows":"#);
    serde_json::to_writer(&mut encoded, &rows).map_err(|_| UNSUPPORTED)?;
    encoded.push(b'}');
    Ok((encoded, done))
}

#[cfg(test)]
mod tests;
