#![no_main]
use data_mate_relational::{mysql_guard, postgres_guard};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: &[u8]| {
    if input.len() <= 4096
        && let Ok(sql) = std::str::from_utf8(input)
    {
        let _ = postgres_guard::check(sql);
        if let Ok(statement) = mysql_guard::check_statement(sql) {
            assert!(sql.starts_with(statement));
        }
    }
});
