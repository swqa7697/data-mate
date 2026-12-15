use super::*;
use std::io::{Read, Write};
const PINS: &str = "ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION";
fn send(s: &mut TcpStream, seq: u8, body: &[u8]) -> io::Result<()> {
    let hdr = (body.len() as u32).to_le_bytes();
    s.write_all(&[hdr[0], hdr[1], hdr[2], seq])?;
    s.write_all(body)
}
fn recv(s: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut hdr = [0; 4];
    s.read_exact(&mut hdr)?;
    let n = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], 0]);
    assert!(n < 65536);
    let mut buf = vec![0; n as usize];
    s.read_exact(&mut buf)?;
    Ok(buf)
}
fn rowset(s: &mut TcpStream, cols: usize, rows: &[Vec<&str>], late: bool) -> io::Result<()> {
    let mut seq = 0;
    let mut next = |b: &[u8]| {
        seq += 1;
        send(s, seq, b)
    };
    next(&[cols as u8])?;
    for _ in 0..cols {
        let mut def = b"\x03def\0\0\0\x01c\x01c".to_vec();
        def.extend_from_slice(&[12, 45, 0, 0, 0, 1, 0, 253, 0, 0, 0, 0, 0]);
        next(&def)?;
    }
    next(&[254, 0, 0, 2, 0])?;
    for row in rows {
        let mut buf = vec![];
        for s in row {
            buf.push(s.len() as u8);
            buf.extend_from_slice(s.as_bytes());
        }
        next(&buf)?;
    }
    if late {
        next(b"\xff\x28\x04#42000synthetic-private")
    } else {
        next(&[254, 0, 0, 2, 0])
    }
}
fn peer(mut s: TcpStream, case: &str, version: &str) -> io::Result<()> {
    let mut greeting = vec![10];
    greeting.extend(version.bytes());
    greeting.extend_from_slice(b"\0\x07\0\0\x0001234567");
    let caps: u32 = 1 | 4 | 1 << 9 | 1 << 13 | 1 << 15 | 1 << 19;
    let c = caps.to_le_bytes();
    greeting.extend_from_slice(&[0, c[0], c[1], 45, 2, 0, c[2], c[3], 21]);
    greeting.extend([0; 10]);
    greeting.extend_from_slice(b"890123456789\0mysql_native_password\0");
    send(&mut s, 0, &greeting)?;
    let auth = recv(&mut s)?;
    assert!(auth[32..].starts_with(b"reader\0\x14"));
    // mysql_native_password proof for the synthetic password and the fixed fixture salt.
    assert_eq!(
        &auth[40..60],
        &[
            57, 124, 138, 137, 76, 29, 174, 146, 69, 177, 240, 31, 63, 59, 206, 206, 205, 194, 131,
            211
        ]
    );
    if case == "stall" {
        let mut b = [0; 1];
        assert_eq!(s.read(&mut b)?, 0);
        return Ok(());
    }
    send(&mut s, 2, &[0, 0, 0, 2, 0, 0, 0])?;
    loop {
        let req = recv(&mut s)?;
        if req.first() == Some(&1) {
            return Ok(());
        }
        assert_eq!(req[0], 3);
        let q = std::str::from_utf8(&req[1..]).unwrap();
        if case == "oversize" {
            s.write_all(&[1, 0, 128, 1])?;
            return Ok(());
        }
        if q.starts_with("SELECT @@version") {
            rowset(&mut s, 2, &[vec![version, "7"]], false)?;
        } else if q.starts_with("SET SESSION") {
            for pin in [
                PINS,
                "character_set_results='utf8mb4'",
                "time_zone='+00:00'",
                "sql_select_limit=18446744073709551615",
                "max_execution_time=",
                "transaction_read_only=1",
                "transaction_isolation='READ-COMMITTED'",
            ] {
                assert!(q.contains(pin));
            }
            send(&mut s, 1, &[0, 0, 0, 2, 0, 0, 0])?;
        } else if q.starts_with("SELECT @@session.sql_mode") {
            rowset(
                &mut s,
                6,
                &[vec![
                    PINS,
                    "utf8mb4",
                    "utf8mb4",
                    "utf8mb4",
                    if case == "writable" { "0" } else { "1" },
                    "reader@%",
                ]],
                false,
            )?;
        } else if q == "SHOW GRANTS" {
            rowset(
                &mut s,
                1,
                &[vec![if case == "write grant" {
                    "GRANT INSERT ON app.* TO 'reader'@'%'"
                } else {
                    "GRANT USAGE ON *.* TO 'reader'@'%'"
                }]],
                false,
            )?;
        } else if q.contains("APPLICABLE_ROLES") {
            rowset(&mut s, 6, &[], false)?;
        } else if q.contains("information_schema.SCHEMATA") {
            rowset(&mut s, 4, &[vec!["app", "items", "BASE TABLE", ""]], true)?;
        } else if matches!(
            q,
            "START TRANSACTION READ ONLY" | "ROLLBACK" | "DO RELEASE_ALL_LOCKS()"
        ) {
            send(&mut s, 1, &[0, 0, 0, 2, 0, 0, 0])?;
        } else {
            panic!("unexpected diagnostic SQL {q}");
        }
    }
}
#[test]
fn mysql_diagnostic_protocol() {
    if !child("mysql::mysql_diagnostic_protocol") {
        return;
    }
    for (case, version, err) in [
        ("valid", "8.4.6", None),
        ("stall", "8.4.6", Some(("authentication", "QUERY_TIMEOUT"))),
        ("old", "8.0.36", Some(("version", "QUERY_UNSUPPORTED"))),
        (
            "flavor",
            "11.8.3-MariaDB-ubu2404",
            Some(("version", "QUERY_UNSUPPORTED")),
        ),
        (
            "writable",
            "8.4.6",
            Some(("read_only", "READ_ONLY_VIOLATION")),
        ),
        (
            "write grant",
            "8.4.6",
            Some(("read_only", "READ_ONLY_VIOLATION")),
        ),
        ("oversize", "8.4.6", Some(("version", "RESOURCE_LIMIT"))),
        ("catalog", "8.4.6", Some(("read_only", "RESOURCE_LIMIT"))),
    ] {
        scenario("mysql", case, move |s| peer(s, case, version), err);
    }
}
