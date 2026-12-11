//! Decode binary-protocol rows and enforce the response size during execution.
use super::{INVALID, Result, UNSUPPORTED, Wire};
use base64::{Engine, engine::general_purpose::STANDARD};
use mysql_common::{
    constants::{ColumnFlags, ColumnType::*},
    packets::Column,
    value::Value as Cell,
};
use regex::Regex;
use serde_json::{Value, json};
use std::{sync::LazyLock, time::Instant};

fn type_info(c: &Column) -> (&str, bool) {
    let binary = c.character_set() == 63;
    let flags = c.flags();
    let t = match c.column_type() {
        MYSQL_TYPE_TINY => "tinyint",
        MYSQL_TYPE_SHORT => "smallint",
        MYSQL_TYPE_LONG => "int",
        MYSQL_TYPE_INT24 => "mediumint",
        MYSQL_TYPE_LONGLONG => "bigint",
        MYSQL_TYPE_NEWDECIMAL | MYSQL_TYPE_DECIMAL => "decimal",
        MYSQL_TYPE_FLOAT => "float",
        MYSQL_TYPE_DOUBLE => "double",
        MYSQL_TYPE_YEAR => "year",
        MYSQL_TYPE_DATE => "date",
        MYSQL_TYPE_TIME => "time",
        MYSQL_TYPE_TIMESTAMP => "timestamp",
        MYSQL_TYPE_DATETIME => "datetime",
        MYSQL_TYPE_BIT => "bit",
        MYSQL_TYPE_NULL => "null",
        MYSQL_TYPE_JSON => "json",
        MYSQL_TYPE_ENUM => "enum",
        MYSQL_TYPE_SET => "set",
        MYSQL_TYPE_STRING if flags.contains(ColumnFlags::ENUM_FLAG) => "enum",
        MYSQL_TYPE_STRING if flags.contains(ColumnFlags::SET_FLAG) => "set",
        MYSQL_TYPE_STRING => {
            if binary {
                "binary"
            } else {
                "char"
            }
        }
        MYSQL_TYPE_VARCHAR | MYSQL_TYPE_VAR_STRING => {
            if binary {
                "varbinary"
            } else {
                "varchar"
            }
        }
        MYSQL_TYPE_BLOB => {
            if binary {
                "blob"
            } else {
                "text"
            }
        }
        MYSQL_TYPE_LONG_BLOB => {
            if binary {
                "longblob"
            } else {
                "longtext"
            }
        }
        MYSQL_TYPE_MEDIUM_BLOB => {
            if binary {
                "mediumblob"
            } else {
                "mediumtext"
            }
        }
        MYSQL_TYPE_TINY_BLOB => {
            if binary {
                "tinyblob"
            } else {
                "tinytext"
            }
        }
        MYSQL_TYPE_GEOMETRY => "geometry",
        MYSQL_TYPE_VECTOR => "vector",
        _ => "unknown",
    };
    (
        t,
        matches!(
            t,
            "binary"
                | "varbinary"
                | "blob"
                | "longblob"
                | "mediumblob"
                | "tinyblob"
                | "geometry"
                | "vector"
                | "unknown"
        ),
    )
}
fn fraction(n: u32, d: u8) -> String {
    if d == 0 {
        String::new()
    } else {
        format!(".{:06}", n)[..1 + usize::from(d.min(6))].to_owned()
    }
}
fn decode(c: &Column, value: Cell) -> Result<Value> {
    let (name, binary) = type_info(c);
    let text = match value {
        Cell::NULL => return Ok(Value::Null),
        Cell::Bytes(b) if binary => return Ok(STANDARD.encode(b).into()),
        Cell::Bytes(b) if name == "bit" => {
            if b.len() > 8 {
                return Err(UNSUPPORTED);
            }
            return Ok(b
                .iter()
                .fold(0u64, |n, b| (n << 8) | u64::from(*b))
                .to_string()
                .into());
        }
        Cell::Bytes(b) => String::from_utf8(b).map_err(|_| UNSUPPORTED)?,
        Cell::Int(n) => n.to_string(),
        Cell::UInt(n) => n.to_string(),
        Cell::Double(f) if f.is_finite() => return Ok(json!(f)),
        Cell::Float(f) if f.is_finite() => return Ok(json!(f)),
        Cell::Date(y, m, d, h, i, s, us) => {
            let date = format!("{y:04}-{m:02}-{d:02}");
            if name == "date" {
                return Ok(date.into());
            }
            format!("{date} {h:02}:{i:02}:{s:02}{}", fraction(us, c.decimals()))
        }
        Cell::Time(neg, d, h, m, s, us) => format!(
            "{}{:02}:{m:02}:{s:02}{}",
            if neg { "-" } else { "" },
            u64::from(d) * 24 + u64::from(h),
            fraction(us, c.decimals())
        ),
        _ => return Err(UNSUPPORTED),
    };
    static EXACT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[+-]?[0-9]+(?:\.[0-9]+)?$").unwrap());
    match name {
        "decimal" | "bigint" if !EXACT.is_match(&text) => Err(UNSUPPORTED),
        "tinyint" | "smallint" | "int" | "mediumint" | "year" => text
            .parse::<i64>()
            .map(|n| n.into())
            .map_err(|_| UNSUPPORTED),
        "float" | "double" => text
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite())
            .map(|n| json!(n))
            .ok_or(UNSUPPORTED),
        "json" => serde_json::from_str(&text).map_err(|_| UNSUPPORTED),
        "timestamp" | "datetime" => {
            let (date, clock) = text.split_once(' ').ok_or(UNSUPPORTED)?;
            if date.len() != 10 {
                return Err(UNSUPPORTED);
            }
            if date.get(5..7) == Some("00") || date.get(8..10) == Some("00") {
                return Ok(text.into());
            }
            Ok(format!(
                "{date}T{clock}{}",
                if name == "timestamp" { "Z" } else { "" }
            )
            .into())
        }
        _ => Ok(text.into()),
    }
}
fn bind(v: &Value) -> Cell {
    match v {
        Value::Null => Cell::NULL,
        Value::Bool(b) => Cell::Int(i64::from(*b)),
        Value::String(s) => Cell::Bytes(s.as_bytes().into()),
        Value::Number(n) => n
            .as_i64()
            .map(Cell::Int)
            .unwrap_or_else(|| Cell::Bytes(n.to_string().into_bytes())),
        v => Cell::Bytes(v.to_string().into_bytes()),
    }
}
pub(super) fn execute(db: &mut Wire, p: &Value, sql: &str, args: &Value) -> Result<(Value, bool)> {
    let start = Instant::now();
    let limit = p["limits"]["max_rows"].as_u64().unwrap_or(50000);
    let rows = args
        .get("row_limit")
        .map(|n| n.as_u64().ok_or(INVALID))
        .transpose()?
        .unwrap_or(0);
    if rows > limit || limit == 0 {
        return Err(INVALID);
    }
    let max = if rows == 0 { limit } else { rows };
    let params = match args.get("parameters") {
        None | Some(Value::Null) => vec![],
        Some(v) => v.as_array().ok_or(INVALID)?.iter().map(bind).collect(),
    };
    let cap = p["limits"]["max_result_bytes"].as_u64().unwrap_or(0) as usize;
    let mut out = json!({"connection":p["alias"],"columns":[],"rows":[],"truncated":false,"elapsed_ms":i64::MAX,"row_count":max});
    let mut rows = Vec::new();
    let mut used = 0;
    let done = db.query(sql, Some(&params), |columns, row| {
        let Some(row) = row else {
            for c in columns {
                let (base, binary) = type_info(c);
                let unsigned = matches!(
                    base,
                    "tinyint" | "smallint" | "int" | "bigint" | "mediumint"
                ) && c.flags().contains(ColumnFlags::UNSIGNED_FLAG);
                let name = std::str::from_utf8(c.name_ref()).map_err(|_| UNSUPPORTED)?;
                if name.contains('\0') {
                    return Err(UNSUPPORTED);
                }
                let ty = if unsigned {
                    format!("{base} unsigned")
                } else {
                    base.to_string()
                };
                let mut col = json!({"name": name, "type": ty});
                if binary {
                    col["encoding"] = "base64".into()
                }
                out["columns"].as_array_mut().unwrap().push(col);
            }
            if cap > 0 {
                used = crate::budget::size(&out, false)?;
                if used > cap {
                    return Err("RESOURCE_LIMIT");
                }
            }
            return Ok(true);
        };
        if rows.len() >= max as usize {
            return Ok(false);
        }
        let row = row
            .into_iter()
            .zip(columns)
            .map(|(v, c)| decode(c, v))
            .collect::<Result<Vec<_>>>()?;
        if cap > 0 {
            used += crate::budget::row_cost(&row, rows.len())?;
            if used > cap {
                return Ok(false);
            }
        }
        rows.push(Value::Array(row));
        Ok(true)
    })?;
    out["row_count"] = rows.len().into();
    out["rows"] = rows.into();
    out["truncated"] = (!done).into();
    out["elapsed_ms"] = (start.elapsed().as_millis() as u64).into();
    Ok((out, done))
}

#[cfg(test)]
mod tests;
