//! PostgreSQL read statement and relation qualification checks.
#[cfg(test)]
mod tests;

use pg_query as _;
use serde_json::Value;
use std::{
    cell::RefCell,
    collections::HashSet,
    ffi::{CStr, CString, c_char, c_void},
    rc::Rc,
};

// The native JSON tree preserves all PostgreSQL syntax nodes. Decode it without
// the Protobuf recursion ceiling so valid deeply nested queries remain readable.
#[repr(C)]
struct ParseResult {
    tree: *mut c_char,
    stderr: *mut c_char,
    error: *mut c_void,
}

unsafe extern "C" {
    fn pg_query_parse(input: *const c_char) -> ParseResult;
    fn pg_query_free_parse_result(result: ParseResult);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum Error {
    Invalid = 1,
    ReadOnly = 2,
    Unqualified = 3,
}

type Result<T> = std::result::Result<T, Error>;

fn parse(sql: &str) -> Result<Value> {
    let input = CString::new(sql).map_err(|_| Error::Invalid)?;
    // SAFETY: The native parser borrows a NUL-terminated SQL string.
    let result = unsafe { pg_query_parse(input.as_ptr()) };
    let tree = if result.error.is_null() && !result.tree.is_null() {
        // SAFETY: The parser owns this JSON string until the result is freed below.
        let json = unsafe { CStr::from_ptr(result.tree) }.to_bytes();
        parse_tree(json)
    } else {
        Err(Error::Invalid)
    };
    // SAFETY: The complete native result is returned once to its owner.
    unsafe {
        pg_query_free_parse_result(result);
    }
    tree
}

// libpg_query supplies valid JSON. Build its containers on the heap so even
// long chains of operators use constant call-stack space. Serde handles the
// string escapes and numeric representation of each scalar.
fn parse_tree(mut input: &[u8]) -> Result<Value> {
    let mut containers = Vec::new();
    let mut keys = Vec::new();
    while let Some((&byte, rest)) = input.split_first() {
        let rest_with_byte = input;
        input = rest;
        let value = match byte {
            b' ' | b'\t' | b'\r' | b'\n' | b',' | b':' => continue,
            b'{' => {
                containers.push(Value::Object(Default::default()));
                keys.push(None);
                continue;
            }
            b'[' => {
                containers.push(Value::Array(Vec::new()));
                continue;
            }
            b'}' => {
                if keys.pop() != Some(None) {
                    return Err(Error::Invalid);
                }
                containers.pop().ok_or(Error::Invalid)?
            }
            b']' => containers.pop().ok_or(Error::Invalid)?,
            _ => {
                // StreamDeserializer reports the exact length of a scalar.
                let mut stream =
                    serde_json::Deserializer::from_slice(rest_with_byte).into_iter::<Value>();
                let value = stream
                    .next()
                    .ok_or(Error::Invalid)?
                    .map_err(|_| Error::Invalid)?;
                input = &rest_with_byte[stream.byte_offset()..];
                value
            }
        };
        match containers.last_mut() {
            Some(Value::Array(items)) => items.push(value),
            Some(Value::Object(fields)) => {
                let key = keys.last_mut().ok_or(Error::Invalid)?;
                if let Some(name) = key.take() {
                    fields.insert(name, value);
                } else if let Value::String(name) = value {
                    *key = Some(name);
                } else {
                    return Err(Error::Invalid);
                }
            }
            None => return Ok(value),
            _ => return Err(Error::Invalid),
        }
    }
    Err(Error::Invalid)
}

fn check_tree(tree: &Value) -> Result<()> {
    let stmts = tree["stmts"].as_array().ok_or(Error::Invalid)?;
    if stmts.len() != 1 {
        return Err(Error::ReadOnly);
    }
    let stmt = &stmts[0]["stmt"];
    if let Some(explain) = stmt.get("ExplainStmt") {
        if explain["query"].get("SelectStmt").is_none() {
            return Err(Error::ReadOnly);
        }
    } else if stmt.get("SelectStmt").is_none() && stmt.get("VariableShowStmt").is_none() {
        return Err(Error::ReadOnly);
    }

    // A binding becomes visible after its body. A recursive WITH binds all
    // names before the first body. Stack tasks keep this order without recursion.
    enum Task<'a> {
        Visit(&'a Value),
        Bind(&'a str),
    }
    let mut todo = vec![(
        Task::Visit(stmt),
        Rc::new(RefCell::new(HashSet::<&str>::new())),
    )];
    while let Some((task, scope)) = todo.pop() {
        let node = match task {
            Task::Visit(node) => node,
            Task::Bind(name) => {
                scope.borrow_mut().insert(name);
                continue;
            }
        };
        match node {
            Value::Array(nodes) => {
                todo.extend(nodes.iter().map(|n| (Task::Visit(n), scope.clone())))
            }
            Value::Object(fields) => {
                for (tag, value) in fields {
                    match tag.as_str() {
                        "InsertStmt" | "UpdateStmt" | "DeleteStmt" | "MergeStmt" => {
                            return Err(Error::ReadOnly);
                        }
                        "RangeVar" => {
                            let name = value["relname"].as_str().ok_or(Error::Invalid)?;
                            if value["schemaname"].as_str().unwrap_or("").is_empty()
                                && !scope.borrow().contains(name)
                            {
                                return Err(Error::Unqualified);
                            }
                        }
                        "SelectStmt" => {
                            if value.get("intoClause").is_some()
                                || value["lockingClause"]
                                    .as_array()
                                    .is_some_and(|v| !v.is_empty())
                            {
                                return Err(Error::ReadOnly);
                            }
                            let with = value.get("withClause");
                            let local = if with.is_some() {
                                Rc::new(RefCell::new(scope.borrow().clone()))
                            } else {
                                scope.clone()
                            };
                            let properties = value.as_object().ok_or(Error::Invalid)?;
                            todo.extend(
                                properties
                                    .iter()
                                    .filter(|(k, _)| k.as_str() != "withClause")
                                    .map(|(_, v)| (Task::Visit(v), local.clone())),
                            );
                            if let Some(with) = with {
                                let ctes = with["ctes"].as_array().ok_or(Error::Invalid)?;
                                let recursive = with["recursive"].as_bool().unwrap_or(false);
                                for c in ctes.iter().rev() {
                                    let cte = &c["CommonTableExpr"];
                                    if cte["ctequery"].get("SelectStmt").is_none() {
                                        return Err(Error::ReadOnly);
                                    }
                                    let name = cte["ctename"].as_str().ok_or(Error::Invalid)?;
                                    if recursive {
                                        local.borrow_mut().insert(name);
                                    } else {
                                        todo.push((Task::Bind(name), local.clone()));
                                    }
                                    todo.push((Task::Visit(cte), local.clone()));
                                }
                            }
                        }
                        _ => todo.push((Task::Visit(value), scope.clone())),
                    }
                }
            }
            _ => (),
        }
    }
    Ok(())
}

/// Check a single read statement. Physical relations must use explicit schemas.
pub fn check(sql: &str) -> Result<()> {
    let tree = parse(sql)?;
    let result = check_tree(&tree);
    // Release deeply nested values iteratively on the caller's native stack.
    let mut values = vec![tree];
    while let Some(value) = values.pop() {
        match value {
            Value::Array(children) => values.extend(children),
            Value::Object(children) => values.extend(children.into_values()),
            _ => (),
        }
    }
    result
}
