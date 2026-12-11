use crate::{INVALID, LIMIT, Result};
use bson::{Bson, Document};
use serde_json::Value;

pub(super) fn database(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 63 || name.contains(['/', '\\', '.', ' ', '"', '$', '\0']) {
        Err(INVALID)
    } else {
        Ok(())
    }
}
pub(super) fn names(db: &str, collection: &str) -> Result<()> {
    database(db)?;
    if collection.is_empty()
        || collection.contains(['$', '\0'])
        || db.len() + 1 + collection.len() > 255
    {
        Err(INVALID)
    } else {
        Ok(())
    }
}
fn input(v: &Value, depth: usize) -> Result<()> {
    if depth > 128 {
        return Err(LIMIT);
    }
    match v {
        Value::Object(o) => {
            for (k, v) in o {
                if k.contains('\0') {
                    return Err(INVALID);
                }
                if k == "$numberDecimal" && v.as_str().is_some_and(|s| s.len() > 64) {
                    return Err(INVALID);
                }
                input(v, depth + 1)?;
            }
        }
        Value::Array(a) => {
            for v in a {
                input(v, depth + 1)?
            }
        }
        Value::Number(n) if n.is_u64() && !n.is_i64() => return Err(INVALID),
        _ => {}
    }
    Ok(())
}
pub(super) fn document(v: &Value) -> Result<Document> {
    input(v, 0)?;
    let Bson::Document(d) = Bson::try_from(v.clone()).map_err(|_| INVALID)? else {
        return Err(INVALID);
    };
    check_document(&d)?;
    Ok(d)
}
pub(super) fn pipeline(v: &Value) -> Result<Vec<Bson>> {
    let stages = v.as_array().filter(|s| s.len() <= 1000).ok_or(INVALID)?;
    let mut docs = Vec::with_capacity(stages.len());
    for stage in stages {
        let d = document(stage)?;
        check_stage(&d)?;
        docs.push(Bson::Document(d));
    }
    Ok(docs)
}
fn nested(value: &Bson) -> Result<()> {
    for v in value.as_array().ok_or(INVALID)? {
        check_stage(v.as_document().ok_or(INVALID)?)?;
    }
    Ok(())
}
pub(super) fn check_stage(doc: &Document) -> Result<()> {
    if doc.len() != 1 {
        return Err(INVALID);
    }
    let (name, arg) = doc.iter().next().ok_or(INVALID)?;
    if !name.starts_with('$') {
        return Err(INVALID);
    }
    match name.as_str() {
        "$out" | "$merge" => return Err("READ_ONLY_VIOLATION"),
        "$unionWith" if arg.as_str().is_some() => {}
        "$lookup" | "$unionWith" => {
            if let Some(p) = arg.as_document().ok_or(INVALID)?.get("pipeline") {
                nested(p)?;
            }
        }
        "$facet" => {
            for (_, v) in arg.as_document().ok_or(INVALID)? {
                nested(v)?;
            }
        }
        other if allowed(other) => {}
        _ => return Err("QUERY_UNSUPPORTED"),
    }
    Ok(())
}
fn allowed(s: &str) -> bool {
    matches!(
        s,
        "$addFields"
            | "$set"
            | "$unset"
            | "$project"
            | "$replaceRoot"
            | "$replaceWith"
            | "$match"
            | "$limit"
            | "$skip"
            | "$sort"
            | "$sortByCount"
            | "$count"
            | "$group"
            | "$bucket"
            | "$bucketAuto"
            | "$unwind"
            | "$sample"
            | "$redact"
            | "$setWindowFields"
            | "$densify"
            | "$fill"
            | "$graphLookup"
            | "$lookup"
            | "$unionWith"
            | "$facet"
            | "$collStats"
            | "$indexStats"
            | "$planCacheStats"
            | "$geoNear"
            | "$search"
            | "$searchMeta"
            | "$vectorSearch"
            | "$listSearchIndexes"
            | "$listSessions"
            | "$documents"
    )
}

pub(super) fn script(value: &Bson) -> Result<()> {
    match value {
        Bson::JavaScriptCode(_) | Bson::JavaScriptCodeWithScope(_) => {
            return Err("QUERY_UNSUPPORTED");
        }
        Bson::Document(d) => check_document(d)?,
        Bson::Array(a) => {
            for v in a {
                script(v)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn check_document(doc: &Document) -> Result<()> {
    for (key, value) in doc {
        if matches!(key.as_str(), "$where" | "$function" | "$accumulator") || key.starts_with("$_")
        {
            return Err("QUERY_UNSUPPORTED");
        }
        script(value)?;
    }
    Ok(())
}
