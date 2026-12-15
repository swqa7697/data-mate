//! Read stored catalog definitions without executing expressions.
use super::{BAD, Cell, INVALID, Result, ident, strval};
use crate::{budget::checked_size, cursor};
use serde_json::{Value, json};
const UNAVAILABLE: &str = "PERMISSION_DENIED";
const RELATION: &str = "TABLE_SCHEMA=? AND TABLE_NAME=? AND CAST(TABLE_SCHEMA AS BINARY)=CAST(? AS BINARY) AND CAST(TABLE_NAME AS BINARY)=CAST(? AS BINARY)";
type Row<const N: usize> = [Option<String>; N];
fn params(ss: &[&str]) -> Vec<Cell> {
    ss.iter()
        .map(|s| Cell::Bytes(s.as_bytes().to_vec()))
        .collect()
}
fn name(s: &str) -> bool {
    !s.is_empty() && !s.contains('\0') && s.chars().count() <= 64
}
fn t(s: &Option<String>) -> &str {
    s.as_deref().unwrap_or("")
}
fn kind(s: &str, maria: bool) -> bool {
    matches!(s, "function" | "procedure") || maria && s == "sequence"
}
struct Catalog<'a> {
    db: &'a mut dyn crate::catalog::Reader,
    profile: &'a Value,
    maria: bool,
    version: u32,
    left: Option<usize>,
}
impl Catalog<'_> {
    fn records<const N: usize>(&mut self, sql: &str, p: &[Cell]) -> Result<Vec<Row<N>>> {
        let p = p
            .iter()
            .map(|v| match v {
                Cell::Int(n) => Ok(json!(n)),
                Cell::Bytes(b) => std::str::from_utf8(b).map(|s| json!(s)).map_err(|_| BAD),
                _ => Err(BAD),
            })
            .collect::<Result<Vec<_>>>()?;
        let mut rows = Vec::new();
        self.db.visit(sql, &p, N, &mut |cells| {
            if let Some(left) = &mut self.left {
                let n = cells
                    .iter()
                    .map(|x| x.as_ref().map_or(0, String::len))
                    .sum::<usize>();
                *left = left.checked_sub(n).ok_or("RESOURCE_LIMIT")?;
            }
            rows.push(cells.try_into().map_err(|_| BAD)?);
            Ok(())
        })?;
        Ok(rows)
    }
    fn one<const N: usize>(&mut self, q: &str, p: &[Cell]) -> Result<Row<N>> {
        let mut rows = self.records(q, p)?;
        if rows.len() != 1 {
            return Err(UNAVAILABLE);
        }
        Ok(rows.pop().unwrap())
    }
    fn list(&mut self, tool: &str, args: &Value) -> Result<Value> {
        let schema = args["schema"].as_str().unwrap_or("");
        let k = args["kind"].as_str().unwrap_or("");
        let page = args
            .get("page_size")
            .map(|v| v.as_u64().ok_or(INVALID))
            .transpose()?
            .unwrap_or(100);
        let page = if page == 0 { 100 } else { page };
        if page >= i64::MAX as u64
            || (!schema.is_empty() && !name(schema))
            || (!k.is_empty() && !kind(k, self.maria))
        {
            return Err(INVALID);
        }
        let binding = cursor::binding(self.profile, tool, schema, k)?;
        let mut pos = cursor::decode(&binding, args["cursor"].as_str().unwrap_or(""))?;
        let (q, mut p) = if tool == "list_tables" {
            (
                include_str!("sql/tables.sql").to_owned(),
                params(&[schema, schema, &pos.schema, &pos.name]),
            )
        } else {
            (include_str!("sql/objects.sql").replace("{sequences}",if self.maria{" UNION ALL SELECT TABLE_SCHEMA,TABLE_NAME,'sequence' FROM information_schema.TABLES WHERE TABLE_TYPE='SEQUENCE'"}else{""}),
            params(&[schema,schema,k,k,&pos.schema,&pos.name,&pos.kind]))
        };
        p.push(Cell::Int((page + 1) as i64));
        let mut rows = self.records::<3>(&q, &p)?;
        let more = rows.len() > page as usize;
        if more {
            rows.pop();
        }
        let mut items = Vec::new();
        for [schema, name, kind] in rows {
            pos.schema = schema.ok_or(BAD)?;
            pos.name = name.ok_or(BAD)?;
            pos.kind = kind.ok_or(BAD)?;
            items.push(json!({"schema":pos.schema,"name":pos.name,"kind":pos.kind}));
        }
        let key = if tool == "list_tables" {
            "tables"
        } else {
            "objects"
        };
        let next = if more {
            Some(cursor::encode(&binding, &pos)?)
        } else {
            None
        };
        Ok(
            json!({"connection":self.profile["alias"],"driver":self.profile["driver"],key:items,"next_cursor":next}),
        )
    }
    fn object(&mut self, args: &Value) -> Result<Value> {
        let schema = args["schema"].as_str().filter(|s| name(s)).ok_or(INVALID)?;
        let n = args["name"].as_str().filter(|s| name(s)).ok_or(INVALID)?;
        let k = args["kind"]
            .as_str()
            .filter(|s| kind(s, self.maria))
            .ok_or(INVALID)?;
        if !args["identity_arguments"].is_null() {
            return Err(INVALID);
        }
        let mut out = json!({"connection":self.profile["alias"],"driver":self.profile["driver"],"schema":schema,"name":n,"kind":k});
        let mut p = params(&[schema, n, schema, n]);
        if k == "sequence" {
            self.one::<1>(&format!("SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_TYPE='SEQUENCE' AND {RELATION}"),&p)?;
            let [start,min,max,increment,cache,cycle]=self.one(&format!("SELECT start_value,minimum_value,maximum_value,increment,cache_size,cycle_option FROM {}.{}",ident(schema),ident(n)),&[])?;
            let data_type = if self.version >= 110500 {
                self.one::<1>("SELECT DATA_TYPE FROM information_schema.SEQUENCES WHERE SEQUENCE_SCHEMA=? AND SEQUENCE_NAME=? AND CAST(SEQUENCE_SCHEMA AS BINARY)=CAST(? AS BINARY) AND CAST(SEQUENCE_NAME AS BINARY)=CAST(? AS BINARY)",&p)?[0].as_deref().unwrap_or("bigint").to_ascii_lowercase()
            } else {
                "bigint".into()
            };
            out["sequence"] = json!({"start":start,"min":min,"max":max,"increment":increment,"cache":cache,"cycle":t(&cycle)=="1","data_type":data_type});
        } else {
            p.push(Cell::Bytes(k.to_ascii_uppercase().into_bytes()));
            let q = include_str!("sql/routine.sql").replace(
                "{language}",
                if self.maria {
                    "ROUTINE_BODY"
                } else {
                    "COALESCE(EXTERNAL_LANGUAGE,ROUTINE_BODY)"
                },
            );
            let [ret, language, det, access, sec, def, specific] = self.one(&q, &p)?;
            let p = params(&[
                schema,
                t(&specific),
                schema,
                t(&specific),
                &k.to_ascii_uppercase(),
            ]);
            let mut ps = Vec::new();
            for [mode, name, ty] in self.records(include_str!("sql/parameters.sql"), &p)? {
                let mode = mode
                    .map(|m| m.to_ascii_lowercase())
                    .filter(|m| k == "procedure" || m != "in");
                ps.push(json!({"name":name,"mode":mode,"type":ty}));
            }
            out["routine"] = json!({"parameters":ps,"return_type":if k=="function"{ret}else{None},"language":t(&language).to_lowercase(),"deterministic":t(&det)=="YES","sql_data_access":t(&access).to_lowercase().replace(' ',"_"),"security":t(&sec).to_lowercase(),"definition":def});
        }
        Ok(out)
    }
    fn database(&mut self) -> Result<Value> {
        let mut schemas: Vec<Value> = vec![];
        for [schema, n, k, table] in self.records(include_str!("sql/database.sql"), &[])? {
            if schemas
                .last()
                .is_none_or(|v| v["name"].as_str() != schema.as_deref())
            {
                schemas.push(json!({"name":schema,"tables":[],"enums":[],"sequences":[],"indexes":[],"functions":[]}));
            }
            let (key, v) = match t(&k) {
                "" => continue,
                "SEQUENCE" => ("sequences", json!({"name":n})),
                "INDEX" => ("indexes", json!({"name":n,"table":table})),
                "FUNCTION" => ("functions", json!({"name":n})),
                k => (
                    "tables",
                    json!({"name":n,"kind":match k{"BASE TABLE"=>"table","VIEW"=>"view","SYSTEM VERSIONED"=>"system_versioned_table", k=>k}}),
                ),
            };
            schemas.last_mut().unwrap()[key]
                .as_array_mut()
                .unwrap()
                .push(v);
        }
        Ok(
            json!({"version":1,"alias":self.profile["alias"],"driver":self.profile["driver"],"schemas":schemas}),
        )
    }
    fn table(&mut self, args: &Value) -> Result<Value> {
        let schema = args["schema"].as_str().filter(|s| name(s)).ok_or(INVALID)?;
        let table = args["table"].as_str().filter(|s| name(s)).ok_or(INVALID)?;
        let p = params(&[schema, table, schema, table]);
        let [kind, engine] = self.one(include_str!("sql/relation.sql"), &p)?;
        let mut columns = Vec::new();
        for [name, ty, nullable, def, extra, expr, base] in
            self.records(include_str!("sql/columns.sql"), &p)?
        {
            let extra = t(&extra);
            let lower = extra.to_ascii_lowercase();
            let generated = expr.filter(|s| !s.is_empty());
            let default = if generated.is_some() {
                None
            } else {
                def.and_then(|d| {
                    if self.maria {
                        return (d != "NULL").then_some(d);
                    }
                    if lower.contains("default_generated")
                        || matches!(
                            t(&base),
                            "tinyint"
                                | "smallint"
                                | "mediumint"
                                | "int"
                                | "bigint"
                                | "decimal"
                                | "float"
                                | "double"
                                | "bit"
                                | "year"
                        )
                    {
                        Some(d)
                    } else {
                        Some(format!("'{}'", d.replace('\\', "\\\\").replace('\'', "''")))
                    }
                })
            };
            let on_update = lower
                .find("on update ")
                .and_then(|i| extra[i + 10..].split([' ', ',', '\t', '\r', '\n']).next());
            columns.push(json!({"name":name,"type":ty,"nullable":t(&nullable)=="YES","default":default,"generated":generated,"auto_increment":lower.contains("auto_increment"),"on_update":on_update}));
        }
        let mut keys = vec![];
        let mut relationships = vec![];
        let mut constraints = vec![];
        let rows = self.records::<8>(include_str!("sql/keys.sql"), &p)?;
        for rows in rows.chunk_by(|a, b| a[..2] == b[..2]) {
            let first = &rows[0];
            let k = t(&first[1]);
            let cols = rows.iter().map(|r| t(&r[2])).collect::<Vec<_>>();
            let clause = format!("{k} {}", quoted(&cols));
            let (k, def) = if k == "FOREIGN KEY" {
                let targets = rows.iter().map(|r| t(&r[5])).collect::<Vec<_>>();
                relationships.push(json!({"columns":cols,"target":{"schema":first[3],"name":first[4]},"target_columns":targets}));
                let mut def = format!(
                    "{clause} REFERENCES {}.{} {}",
                    ident(t(&first[3])),
                    ident(t(&first[4])),
                    quoted(&targets)
                );
                for (action, v) in [("UPDATE", &first[6]), ("DELETE", &first[7])] {
                    if !t(v).is_empty() {
                        def.push_str(&format!(" ON {action} {}", t(v)))
                    }
                }
                ("foreign", def)
            } else {
                let k = if k == "PRIMARY KEY" {
                    "primary"
                } else {
                    "unique"
                };
                keys.push(json!({"kind":k,"columns":cols}));
                (k, clause)
            };
            constraints.push(json!({"name":first[0],"kind":k,"definition":def}));
        }
        let sql = include_str!("sql/checks.sql").replace(
            "{join}",
            if self.maria {
                " AND CAST(cc.TABLE_NAME AS BINARY)=CAST(tc.TABLE_NAME AS BINARY)"
            } else {
                ""
            },
        );
        for [n, clause] in self.records(&sql, &p)? {
            constraints.push(
                json!({"name":n,"kind":"check","definition":format!("CHECK ({})",t(&clause))}),
            );
        }
        constraints.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        let mut indexes = vec![];
        let sql = include_str!("sql/indexes.sql").replace(
            "{expression}",
            if self.maria { "NULL" } else { "EXPRESSION" },
        );
        let rows = self.records::<7>(&sql, &p)?;
        for rows in rows.chunk_by(|a, b| a[0] == b[0]) {
            let first = &rows[0];
            let name = t(&first[0]);
            let kind = t(&first[2]).to_ascii_uppercase();
            let prefix = if name == "PRIMARY" {
                "PRIMARY KEY".into()
            } else {
                format!(
                    "{}KEY {}",
                    if matches!(kind.as_str(), "FULLTEXT" | "SPATIAL") {
                        format!("{kind} ")
                    } else if t(&first[1]) == "0" {
                        "UNIQUE ".into()
                    } else {
                        String::new()
                    },
                    ident(name)
                )
            };
            let mut parts = vec![];
            for r in rows {
                let mut part = r[3]
                    .as_ref()
                    .map_or_else(|| format!("({})", t(&r[6])), |n| ident(n));
                if r[3].is_some()
                    && let Some(size) = &r[4]
                {
                    part.push_str(&format!("({size})"))
                }
                if t(&r[5]) == "D" {
                    part.push_str(" DESC")
                }
                parts.push(part)
            }
            let mut def = format!("{prefix} ({})", parts.join(","));
            if matches!(kind.as_str(), "BTREE" | "HASH") {
                def.push_str(&format!(" USING {kind}"))
            }
            indexes.push(json!({"name":name,"kind":kind.to_ascii_lowercase(),"definition":def}));
        }
        let view = if matches!(kind.as_deref(), Some("view" | "system_view")) {
            self.records::<1>(
                &format!("SELECT VIEW_DEFINITION FROM information_schema.VIEWS WHERE {RELATION}"),
                &p,
            )?
            .pop()
            .and_then(|[v]| v)
            .filter(|s| !s.is_empty())
        } else {
            None
        };
        Ok(
            json!({"connection":self.profile["alias"],"driver":self.profile["driver"],"schema":schema,"table":table,"kind":kind,"engine":engine,"columns":columns,"keys":keys,"relationships":relationships,"constraints":constraints,"indexes":indexes,"view_definition":view}),
        )
    }
}
fn quoted(v: &[&str]) -> String {
    format!(
        "({})",
        v.iter().map(|n| ident(n)).collect::<Vec<_>>().join(",")
    )
}
pub(crate) fn execute(
    db: &mut dyn crate::catalog::Reader,
    profile: &Value,
    version: u32,
    tool: &str,
    args: &Value,
) -> Result<Value> {
    let cap = profile["limits"]["max_result_bytes"].as_u64().unwrap_or(0) as usize;
    let mut catalog = Catalog {
        db,
        profile,
        maria: profile["driver"] == "mariadb",
        version,
        left: (cap != 0).then_some(cap),
    };
    let result = match tool {
        "list_objects" | "list_tables" => catalog.list(tool, args)?,
        "describe_table" => catalog.table(args)?,
        "describe_object" => catalog.object(args)?,
        "describe_database" => catalog.database()?,
        _ => return Err(INVALID),
    };
    checked_size(&result, cap, tool == "describe_database")?;
    Ok(result)
}

impl crate::catalog::Reader for super::Wire {
    fn visit(
        &mut self,
        sql: &str,
        params: &[Value],
        cols: usize,
        sink: &mut dyn FnMut(crate::catalog::Row) -> Result<()>,
    ) -> Result<()> {
        let p = params
            .iter()
            .map(|v| match v {
                Value::Number(n) => n.as_i64().map(Cell::Int).ok_or(BAD),
                Value::String(s) => Ok(Cell::Bytes(s.as_bytes().to_vec())),
                _ => Err(BAD),
            })
            .collect::<Result<Vec<_>>>()?;
        self.query(
            sql,
            (!p.is_empty()).then_some(p.as_slice()),
            |fields, row| {
                if fields.len() != cols {
                    return Err(BAD);
                }
                if let Some(row) = row {
                    sink(row.iter().map(strval).collect::<Result<Vec<_>>>()?)?
                }
                Ok(true)
            },
        )?;
        Ok(())
    }
}
