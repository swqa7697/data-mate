//! Run the same catalog reads on native sessions and the service's existing pooled transactions.
use crate::postgres::Result;
use serde_json::Value;
pub(crate) type Row = Vec<Option<String>>;
pub(crate) trait Reader {
    fn visit(
        &mut self,
        sql: &str,
        params: &[Value],
        cols: usize,
        sink: &mut dyn FnMut(Row) -> Result<()>,
    ) -> Result<()>;
}

// Stop after the request passes the driver's checks and before its first catalog read.
struct Validate;
impl Reader for Validate {
    fn visit(
        &mut self,
        _: &str,
        _: &[Value],
        _: usize,
        _: &mut dyn FnMut(Row) -> Result<()>,
    ) -> Result<()> {
        Err("QUERY_READY")
    }
}
pub(crate) fn validate(p: &Value, tool: &str, args: &Value) -> Result<()> {
    let result = match p["driver"].as_str() {
        Some("postgres") => crate::postgres::catalog::execute(&mut Validate, p, tool, args, 0),
        Some("mysql" | "mariadb") => {
            crate::mysql::catalog::execute(&mut Validate, p, 0, tool, args)
        }
        _ => return Err("CONFIG_INVALID"),
    };
    match result {
        Err("QUERY_READY") => Ok(()),
        Err(e) => Err(e),
        Ok(_) => Ok(()),
    }
}
