//! Catalog metadata reads. All external names and cursor keys are bound parameters.
use super::{
    INVALID, QUERY, RESOURCE, Result, sqls, text,
    wire::{Session, Stream},
};
use crate::budget::checked_size;
use crate::cursor::{Position, binding, decode, encode};
use serde_json::{Value, json};

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 63 && !name.contains('\0')
}
fn kind(s: &str) -> &str {
    match s {
        "r" => "table",
        "p" => "partitioned_table",
        "v" => "view",
        "m" => "materialized_view",
        "f" => "foreign_table",
        "S" => "sequence",
        "i" | "I" => "index",
        s => s,
    }
}
fn object_kind(s: &str) -> bool {
    matches!(s, "routine" | "type" | "sequence")
}

struct Catalog<'a> {
    db: &'a mut dyn crate::catalog::Reader,
    budget: usize,
    used: usize,
}
impl Catalog<'_> {
    // Only static SQL and field lists enter this wrapper. PostgreSQL handles array and boolean spellings.
    fn records(
        &mut self,
        sql: &str,
        fields: &str,
        params: &[Option<String>],
    ) -> Result<Vec<Value>> {
        let aliases = fields
            .split_whitespace()
            .map(|n| format!("\"{n}\""))
            .collect::<Vec<_>>()
            .join(",");
        let sql =
            format!("SELECT pg_catalog.row_to_json(item)::text FROM ({sql}) AS item({aliases})");
        let mut result = Vec::new();
        let params = params.iter().map(|v| json!(v)).collect::<Vec<_>>();
        self.db.visit(&sql, &params, 1, &mut |mut row| {
            let raw = row.pop().flatten().ok_or(QUERY)?;
            if self.budget > 0 {
                self.used = self.used.checked_add(raw.len()).ok_or(RESOURCE)?;
                if self.used > self.budget {
                    return Err(RESOURCE);
                }
            }
            result.push(serde_json::from_str(&raw).map_err(|_| QUERY)?);
            Ok(())
        })?;
        Ok(result)
    }
    fn one(&mut self, sql: &str, fields: &str, p: &[Option<String>]) -> Result<Value> {
        let mut rows = self.records(sql, fields, p)?;
        if rows.len() != 1 {
            return Err("PERMISSION_DENIED");
        }
        Ok(rows.remove(0))
    }
    fn columns(&mut self, p: &[Option<String>]) -> Result<Vec<Value>> {
        self.records(
            include_str!("sql/columns.sql"),
            "name type nullable default generated identity",
            p,
        )
    }
    fn table(&mut self, profile: &Value, args: &Value) -> Result<Value> {
        let schema = text(args, "schema")?;
        let table = text(args, "table")?;
        if !valid_name(schema) || !valid_name(table) {
            return Err(INVALID);
        }
        let mut out = self.one(
            include_str!("sql/relation.sql"),
            "oid kind row_security force_row_security view_definition",
            &sqls(&[schema, table]),
        )?;
        let id = out
            .as_object_mut()
            .ok_or(QUERY)?
            .remove("oid")
            .ok_or(QUERY)?;
        let p = sqls(&[id.as_str().ok_or(QUERY)?]);
        out["kind"] = kind(text(&out, "kind")?).into();
        out["schema"] = schema.into();
        out["table"] = table.into();
        out["connection"] = profile["alias"].clone();
        out["driver"] = "postgres".into();
        out["columns"] = self.columns(&p)?.into();
        let mut keys = vec![];
        let mut rels = vec![];
        for r in self.records(
            include_str!("sql/keys.sql"),
            "kind columns schema name target_columns",
            &p,
        )? {
            if r["kind"] == "f" {
                rels.push(json!({"columns":r["columns"],"target":{"schema":r["schema"],"name":r["name"]},"target_columns":r["target_columns"]}));
            } else {
                keys.push(json!({"kind":if r["kind"]=="p" {"primary"}else{"unique"},"columns":r["columns"]}));
            }
        }
        out["keys"] = keys.into();
        out["relationships"] = rels.into();
        for (key, sql, fields) in [
            (
                "constraints",
                include_str!("sql/constraints.sql"),
                "name kind definition",
            ),
            (
                "indexes",
                include_str!("sql/indexes.sql"),
                "name kind definition",
            ),
            (
                "triggers",
                include_str!("sql/triggers.sql"),
                "name definition enabled internal",
            ),
            (
                "policies",
                include_str!("sql/policies.sql"),
                "name command permissive roles using check",
            ),
        ] {
            out[key] = self.records(sql, fields, &p)?.into();
        }
        Ok(out)
    }
    fn object(&mut self, profile: &Value, args: &Value) -> Result<Value> {
        let schema = text(args, "schema")?;
        let name = text(args, "name")?;
        let kind = text(args, "kind")?;
        let signature = args.get("identity_arguments").and_then(Value::as_str);
        if !valid_name(schema)
            || !valid_name(name)
            || !object_kind(kind)
            || (kind == "routine") != signature.is_some()
            || signature.is_some_and(|s| s.contains('\0'))
        {
            return Err(INVALID);
        }
        let sql = format!(
            "{} {}",
            include_str!("sql/objects.sql"),
            include_str!("sql/object_filter.sql")
        );
        let mut out = self.one(
            &sql,
            "oid schema name kind identity_arguments extension",
            &sqls(&[schema, name, kind, signature.unwrap_or("")]),
        )?;
        let oid = out
            .as_object_mut()
            .ok_or(QUERY)?
            .remove("oid")
            .ok_or(QUERY)?;
        let p = sqls(&[oid.as_str().ok_or(QUERY)?]);
        if kind != "routine" {
            out.as_object_mut().unwrap().remove("identity_arguments");
        }
        let details = match kind {
            "routine" => {
                let mut r = self.one(
                    include_str!("sql/routine.sql"),
                    "kind arguments return_type language volatility security_definer definition",
                    &p,
                )?;
                if r["kind"] == "aggregate" {
                    r["aggregate"]=self.one(include_str!("sql/aggregate.sql"),"kind transition_function state_type final_function combine_function initial_condition",&p)?;
                }
                r
            }
            "type" => {
                let mut t = self.one(
                    include_str!("sql/type.sql"),
                    "kind category base_type not_null default relation",
                    &p,
                )?;
                let rel = t.as_object_mut().unwrap().remove("relation").ok_or(QUERY)?;
                t["enum_labels"] = json!([]);
                t["attributes"] = json!([]);
                t["constraints"] = json!([]);
                match text(&t,"kind")?{
                    "enum"=>{let values=self.records(include_str!("sql/enum_labels.sql"),"label",&p)?;
                        t["enum_labels"]=Value::Array(values.into_iter().map(|v|v["label"].clone()).collect());}
                    "composite"=>t["attributes"]=self.columns(&sqls(&[rel.as_str().ok_or(QUERY)?]))?.into(),
                    "domain"=>t["constraints"]=self.records(include_str!("sql/type_constraints.sql"),"name kind definition",&p)?.into(),
                    "range"|"multirange"=>t["range"]=self.one(include_str!("sql/range.sql"),"subtype range_type multirange_type collation canonical_function subtype_diff_function",&p)?,
                    _=>(),
                }
                t
            }
            _ => {
                let mut s = self.one(
                    include_str!("sql/sequence.sql"),
                    "data_type start increment min max cache cycle",
                    &p,
                )?;
                let owner = self
                    .records(
                        include_str!("sql/sequence_owner.sql"),
                        "schema name column",
                        &p,
                    )?
                    .pop();
                s["owner_table"] = owner.as_ref().map_or(
                    Value::Null,
                    |o| json!({"schema":o["schema"],"name":o["name"]}),
                );
                s["owner_column"] = owner.map_or(Value::Null, |o| o["column"].clone());
                s
            }
        };
        out["connection"] = profile["alias"].clone();
        out["driver"] = "postgres".into();
        out[kind] = details;
        Ok(out)
    }
    fn list(&mut self, profile: &Value, tool: &str, args: &Value) -> Result<Value> {
        let schema = args["schema"].as_str().unwrap_or("");
        let filter = args["kind"].as_str().unwrap_or("");
        let mut page = args
            .get("page_size")
            .map(|n| n.as_u64().ok_or(INVALID))
            .transpose()?
            .unwrap_or(100);
        if page == 0 {
            page = 100;
        }
        if page >= i64::MAX as u64
            || (!schema.is_empty() && !valid_name(schema))
            || (!filter.is_empty() && !object_kind(filter))
        {
            return Err(INVALID);
        }
        let bind = binding(profile, tool, schema, filter)?;
        let pos = decode(&bind, args["cursor"].as_str().unwrap_or(""))?;
        let limit = (page + 1).to_string();
        let tables = tool == "list_tables";
        let mut items = if tables {
            self.records(
                include_str!("sql/tables.sql"),
                "schema name kind",
                &sqls(&[schema, &pos.schema, &pos.name, &limit]),
            )?
        } else {
            let sql = format!(
                "{} {}",
                include_str!("sql/objects.sql"),
                include_str!("sql/object_page_filter.sql")
            );
            self.records(
                &sql,
                "oid schema name kind identity_arguments extension",
                &sqls(&[
                    schema,
                    filter,
                    &pos.schema,
                    &pos.name,
                    &pos.kind,
                    &pos.oid.to_string(),
                    &limit,
                ]),
            )?
        };
        let more = items.len() > page as usize;
        if more {
            items.pop();
        }
        let mut pos = Position::default();
        for i in &mut items {
            if tables {
                i["kind"] = kind(text(i, "kind")?).into();
            } else {
                let id = i.as_object_mut().unwrap().remove("oid").ok_or(QUERY)?;
                pos.oid = id.as_str().ok_or(QUERY)?.parse().map_err(|_| QUERY)?;
                if i["kind"] != "routine" {
                    i.as_object_mut().unwrap().remove("identity_arguments");
                }
            }
            pos.schema = text(i, "schema")?.into();
            pos.name = text(i, "name")?.into();
            pos.kind = text(i, "kind")?.into();
        }
        let key = if tables { "tables" } else { "objects" };
        let cursor = if more {
            Some(encode(&bind, &pos)?)
        } else {
            None
        };
        Ok(
            json!({"connection":profile["alias"],"driver":"postgres",key:items,"next_cursor":cursor}),
        )
    }

    fn database(&mut self, p: &Value) -> Result<Value> {
        let rows = self.records(include_str!("sql/database.sql"), "schema name kind", &[])?;
        let mut schemas: Vec<Value> = Vec::new();
        for r in rows {
            if schemas.last().is_none_or(|s| s["name"] != r["schema"]) {
                schemas.push(json!({"name":r["schema"],"tables":[],"enums":[],"sequences":[],"indexes":[],"functions":[]}));
            }
            let k = kind(text(&r, "kind")?);
            let (key, value) = match k {
                "" => continue,
                "enum" => ("enums", json!({"name":r["name"]})),
                "sequence" => ("sequences", json!({"name":r["name"]})),
                "index" => ("indexes", json!({"name":r["name"]})),
                "function" => ("functions", json!({"name":r["name"]})),
                _ => ("tables", json!({"name":r["name"],"kind":k})),
            };
            schemas.last_mut().unwrap()[key]
                .as_array_mut()
                .unwrap()
                .push(value);
        }
        Ok(
            json!({"version":1,"alias":p["alias"],"driver":"postgres","database":p["connection"]["database"],"schemas":schemas}),
        )
    }
}

pub(crate) fn execute(
    db: &mut dyn crate::catalog::Reader,
    profile: &Value,
    tool: &str,
    args: &Value,
    cap: usize,
) -> Result<Value> {
    let mut c = Catalog {
        db,
        budget: cap,
        used: 0,
    };
    let out = match tool {
        "describe_table" => c.table(profile, args)?,
        "describe_object" => c.object(profile, args)?,
        "list_tables" | "list_objects" => c.list(profile, tool, args)?,
        "describe_database" => c.database(profile)?,
        _ => return Err(INVALID),
    };
    checked_size(&out, cap, tool == "describe_database")?;
    Ok(out)
}

impl<S: Stream> crate::catalog::Reader for Session<S> {
    fn visit(
        &mut self,
        sql: &str,
        params: &[Value],
        count: usize,
        sink: &mut dyn FnMut(crate::catalog::Row) -> Result<()>,
    ) -> Result<()> {
        let (n, cols) = self.prepare("", sql)?;
        if n != params.len() || cols.len() != count {
            return Err(QUERY);
        }
        let params = params
            .iter()
            .map(|v| v.as_str().map(str::to_owned))
            .collect::<Vec<_>>();
        self.execute("", &params, &cols, |row| {
            sink(row)?;
            Ok(true)
        })?;
        Ok(())
    }
}
