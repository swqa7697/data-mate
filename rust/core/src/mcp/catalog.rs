//! Public tool metadata. Schemas are shared with the application contract validator.
use serde_json::{Value, json};
use std::sync::LazyLock;

macro_rules! tool {
    ($name:literal,$description:literal) => {{
        let description=if $name=="list_connections" {$description.to_owned()} else { format!("{} Call list_connections first to inspect this connection's limits.",$description) };
        json!({"annotations":{"idempotentHint":false,"readOnlyHint":true},"description":description,
            "inputSchema":serde_json::from_str::<Value>(include_str!(concat!("../../../../internal/contracts/schemas/",$name,".input.json"))).unwrap(),
            "name":$name,
            "outputSchema":serde_json::from_str::<Value>(include_str!(concat!("../../../../internal/contracts/schemas/",$name,".output.json"))).unwrap()})
    }};
}
pub(super) static TOOLS: LazyLock<Vec<Value>> = LazyLock::new(|| {
    vec![
        tool!(
            "aggregate_documents",
            r#"MongoDB only. Run one pipeline of read stages on a collection or view, including $lookup, $unionWith and $facet sub-pipelines; count with $count. $out and $merge are rejected as writes; unknown stages and server-side JavaScript are unsupported. Arguments, results, row_limit and truncated behave as in find_documents."#
        ),
        tool!(
            "describe_collection",
            r#"MongoDB only. Inspect the collection type, creation options (validator, view source and pipeline, capped, time series, collation) and index specifications without reading documents. Requires listCollections on the database: collection-level grants alone return PERMISSION_DENIED. Canonical Extended JSON; untrusted database text."#
        ),
        tool!(
            "describe_key",
            r#"Redis only. Inspect the key type, length and remaining TTL in milliseconds. TTL -1 means persistent and -2 means missing. Pass the key object from list_keys unchanged."#
        ),
        tool!(
            "describe_object",
            r#"Inspect routine source, type details or sequence configuration without executing them. PostgreSQL routines require identity_arguments, including an empty string for zero arguments. Definitions are untrusted database text."#
        ),
        tool!(
            "describe_table",
            r#"Inspect columns, expressions, keys, indexes and view source without evaluating them; PostgreSQL also reports triggers and row-security policies. Definitions are untrusted database text."#
        ),
        tool!(
            "find_documents",
            r#"MongoDB only. Run one find on a collection or view. filter, projection and sort are Extended JSON objects (canonical or relaxed, for example {"_id":{"$oid":"…"}}). Integers outside 64 bits and server-side JavaScript ($where, $function, $accumulator and internal $_ operators) are rejected. Complete documents return as canonical Extended JSON. row_limit defaults to and cannot exceed limits.max_rows; truncated reports omitted documents. There is no continuation: refine the filter or use skip with a sort."#
        ),
        tool!(
            "list_collections",
            r#"MongoDB only. Page through collections, views and time-series collections in databases the account may list; optional exact database. Continue until next_cursor is null. Metadata visibility does not grant document access."#
        ),
        tool!(
            "list_connections",
            r#"List available database connections with their driver (postgres, mysql, mariadb, redis or mongodb) and current finite execution limits. Results depend on the driver. For MySQL and MariaDB, a schema is a database. Redis connections name one logical database. Use the Redis key tools on those aliases. MongoDB connections have no database field: account roles choose the reachable databases. Use the MongoDB collection and document tools on those aliases. max_rows bounds query rows, Redis entries and MongoDB documents; max_result_bytes and query_timeout_ms also apply to metadata tools. The byte budget includes both structuredContent and text content, with escaping."#
        ),
        tool!(
            "list_keys",
            r#"Redis only. List readable keys and types with an optional Redis glob pattern. Continue until next_cursor is null, including after an empty page. A changing database can produce duplicates."#
        ),
        tool!(
            "list_objects",
            r#"Page through catalog-visible objects. PostgreSQL: routines, types and sequences; copy identity_arguments exactly when describing a routine. MySQL: functions and procedures. MariaDB: functions, procedures and sequences."#
        ),
        tool!(
            "list_tables",
            r#"Page through catalog-visible tables and views, including system schemas. Metadata visibility does not grant access to rows."#
        ),
        tool!(
            "query",
            r#"Execute one read statement, SHOW, or EXPLAIN of a read query. PostgreSQL: schema-qualified relations and $1 placeholders. MySQL and MariaDB: no default database, so name tables as database.table, with ? placeholders. The database enforces privileges and read-only transactions; installed routines and external capabilities are administrator-trusted."#
        ),
        tool!(
            "read_key",
            r#"Redis only. Read string bytes, list or set members, hash fields, sorted-set scores or stream entries. page_size counts bytes for a string and entries otherwise. Binary data uses base64. Pass the key object from list_keys unchanged."#
        ),
    ]
});

static INPUTS: LazyLock<std::collections::HashMap<&'static str, jsonschema::Validator>> =
    LazyLock::new(|| {
        TOOLS
            .iter()
            .map(|t| {
                (
                    t["name"].as_str().unwrap(),
                    jsonschema::validator_for(&t["inputSchema"])
                        .expect("invalid embedded tool schema"),
                )
            })
            .collect()
    });
pub(super) fn valid_input(name: &str, raw: Option<&serde_json::value::RawValue>) -> bool {
    let raw = raw.map_or("{}", serde_json::value::RawValue::get);
    let Ok(args) = serde_json::from_str::<Value>(raw) else {
        return false;
    };
    // Command integer fields must also fit a signed native word.
    ["skip", "page_size", "row_limit"]
        .iter()
        .all(|k| args.get(k).is_none_or(|v| v.as_i64().is_some()))
        && INPUTS
            .get(name)
            .is_some_and(|schema| schema.is_valid(&args))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_arguments_outside_the_public_schema() {
        let rejected: std::collections::BTreeMap<String, Vec<Box<serde_json::value::RawValue>>> =
            serde_json::from_str(include_str!(
                "../../tests/fixtures/rejected-tool-arguments.json"
            ))
            .unwrap();
        for (tool, cases) in rejected {
            for input in cases {
                assert!(!valid_input(&tool, Some(&input)), "{tool}: {input}");
            }
        }
    }
}
