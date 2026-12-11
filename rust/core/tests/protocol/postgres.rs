use super::*;
use std::io::{Read, Write};
fn message(s: &mut TcpStream, tag: u8, body: &[u8]) -> io::Result<()> {
    s.write_all(&[tag])?;
    s.write_all(&(body.len() as u32 + 4).to_be_bytes())?;
    s.write_all(body)
}
fn body(s: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut n = [0; 4];
    s.read_exact(&mut n)?;
    let n = u32::from_be_bytes(n);
    assert!((4..=1 << 16).contains(&n));
    let mut buf = vec![0; n as usize - 4];
    s.read_exact(&mut buf)?;
    Ok(buf)
}
fn describe(s: &mut TcpStream, row: &[&str]) -> io::Result<()> {
    if row.is_empty() {
        return message(s, b'n', &[]);
    }
    let mut b = (row.len() as u16).to_be_bytes().to_vec();
    for _ in row {
        b.extend_from_slice(b"c\0");
        b.extend([0; 6]);
        b.extend(25_u32.to_be_bytes());
        b.extend([255; 6]);
        b.extend([0; 2]);
    }
    message(s, b'T', &b)
}
fn peer(mut s: TcpStream, case: &str, version: &str) -> io::Result<()> {
    let start = body(&mut s)?;
    assert!(start[4..].starts_with(b"user\0reader\0database\0fixture\0"));
    assert!(!start.windows(8).any(|x| x == b"options\0"));
    message(&mut s, b'R', &3_u32.to_be_bytes())?;
    let mut tag = [0; 1];
    s.read_exact(&mut tag)?;
    assert_eq!(tag, [b'p']);
    assert_eq!(body(&mut s)?, b"explicit-synthetic\0");
    if case == "stall" {
        assert_eq!(s.read(&mut tag)?, 0);
        return Ok(());
    }
    message(&mut s, b'R', &[0; 4])?;
    message(&mut s, b'Z', b"I")?;
    let mut q = String::new();
    loop {
        s.read_exact(&mut tag)?;
        let raw = body(&mut s)?;
        if case == "large_error" {
            let mut e = b"SERROR\0C22000\0M".to_vec();
            e.extend("synthetic-private".repeat(140000).bytes());
            e.extend([0, 0]);
            message(&mut s, b'E', &e)?;
            return Ok(());
        }
        if tag[0] == b'P' {
            q = String::from_utf8(raw.split(|c| *c == 0).nth(1).unwrap().to_vec()).unwrap();
        }
        let row = if q.contains("server_version_num") {
            vec![
                version,
                "reader",
                "reader",
                if case == "writable" { "f" } else { "t" },
            ]
        } else if q.contains("WITH roles AS MATERIALIZED") {
            vec![""]
        } else if q.contains("set_config") {
            vec!["5000"]
        } else {
            vec![]
        };
        match tag[0] {
            b'Q' => {
                message(&mut s, b'C', b"OK\0")?;
                message(&mut s, b'Z', b"I")?;
            }
            b'P' => message(&mut s, b'1', &[])?,
            b'B' => message(&mut s, b'2', &[])?,
            b'D' => {
                if raw[0] == b'S' {
                    message(
                        &mut s,
                        b't',
                        if q.contains("set_config") {
                            &[0, 1, 0, 0, 0, 25]
                        } else {
                            &[0, 0]
                        },
                    )?;
                }
                describe(&mut s, &row)?;
            }
            b'E' => {
                if !row.is_empty() {
                    let mut b = (row.len() as u16).to_be_bytes().to_vec();
                    for v in row {
                        b.extend((v.len() as u32).to_be_bytes());
                        b.extend_from_slice(v.as_bytes());
                    }
                    message(&mut s, b'D', &b)?;
                }
                message(&mut s, b'C', b"SELECT 1\0")?;
            }
            b'S' => message(&mut s, b'Z', b"T")?,
            b'X' => return Ok(()),
            other => panic!("unexpected PostgreSQL protocol tag {other}"),
        }
    }
}
#[test]
fn postgresql_diagnostic_protocol() {
    if !child("postgres::postgresql_diagnostic_protocol") {
        return;
    }
    for (case, version, err) in [
        ("valid", "160000", None),
        ("intermediate", "170000", None),
        ("stall", "160000", Some(("authentication", "QUERY_TIMEOUT"))),
        ("old", "150000", Some(("version", "QUERY_UNSUPPORTED"))),
        (
            "writable",
            "160000",
            Some(("read_only", "READ_ONLY_VIOLATION")),
        ),
        (
            "large_error",
            "160000",
            Some(("version", "INVALID_ARGUMENT")),
        ),
    ] {
        scenario("postgres", case, move |s| peer(s, case, version), err);
    }
}
