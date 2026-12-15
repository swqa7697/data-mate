use super::{BAD, CONNECT, DENIED, LIMIT, Result, Stream};
use std::io::{BufRead, BufReader, Read, Write};
const MAX_BYTES: usize = 8 << 20;
const MAX_VALUES: usize = 1 << 18;

#[derive(Debug)]
pub enum Reply {
    Bytes(Vec<u8>),
    Number(i64),
    List(Vec<Reply>),
    Null,
    Error(&'static str),
}
impl Reply {
    pub fn bytes(&self) -> Result<&[u8]> {
        if let Self::Bytes(b) = self {
            Ok(b)
        } else {
            Err(BAD)
        }
    }
    pub fn text(&self) -> Result<&str> {
        std::str::from_utf8(self.bytes()?).map_err(|_| BAD)
    }
    pub fn list(self) -> Result<Vec<Self>> {
        if let Self::List(l) = self {
            Ok(l)
        } else {
            Err(BAD)
        }
    }
    pub fn number(&self) -> Result<i64> {
        if let Self::Number(n) = self {
            Ok(*n)
        } else {
            Err(BAD)
        }
    }
}

pub struct Session<S: Stream>(BufReader<S>);
impl<S: Stream> Session<S> {
    pub fn new(stream: S) -> Self {
        Self(BufReader::new(stream))
    }
    pub fn command(&mut self, name: &str, args: &[&[u8]]) -> Result<Reply> {
        match name {
            "HELLO" if args.len() == 4 && args[0] == b"2" && args[1] == b"AUTH" => {}
            "SELECT" if args.len() == 1 => {}
            "SCAN" | "TYPE" | "PTTL" | "STRLEN" | "LLEN" | "SCARD" | "HLEN" | "ZCARD" | "XLEN"
            | "GETRANGE" | "LRANGE" | "SSCAN" | "HSCAN" | "ZRANGE" | "XRANGE" => {}
            _ => return Err("READ_ONLY_VIOLATION"),
        }
        let mut command = Vec::new();
        write!(&mut command, "*{}\r\n", args.len() + 1).map_err(|_| CONNECT)?;
        for field in std::iter::once(name.as_bytes()).chain(args.iter().copied()) {
            write!(&mut command, "${}\r\n", field.len()).map_err(|_| CONNECT)?;
            command.extend_from_slice(field);
            command.extend_from_slice(b"\r\n");
        }
        let io = self.0.get_mut();
        io.write_all(&command)
            .and_then(|()| io.flush())
            .map_err(|_| CONNECT)?;
        let mut bytes = MAX_BYTES;
        let mut nodes = MAX_VALUES;
        let reply = parse(&mut self.0, &mut bytes, &mut nodes, 0)?;
        match reply {
            Reply::Error(code) => Err(code),
            value => Ok(value),
        }
    }
}

fn parse(
    r: &mut impl BufRead,
    bytes: &mut usize,
    nodes: &mut usize,
    depth: usize,
) -> Result<Reply> {
    if depth > 12 || *nodes == 0 || *bytes < 3 {
        return Err(LIMIT);
    }
    *nodes -= 1;
    let mut line = Vec::new();
    r.take((*bytes).min(4096) as u64)
        .read_until(b'\n', &mut line)
        .map_err(|_| CONNECT)?;
    *bytes -= line.len();
    if line.len() >= 4096 && !line.ends_with(b"\n") {
        return Err(LIMIT);
    }
    let line = line.strip_suffix(b"\r\n").ok_or(CONNECT)?;
    let (&prefix, field) = line.split_first().ok_or(CONNECT)?;
    if prefix == b'+' {
        return Ok(Reply::Bytes(field.to_vec()));
    }
    if prefix == b'-' {
        return Ok(Reply::Error(match field.split(|b| *b == b' ').next() {
            Some(b"NOPERM") => DENIED,
            Some(b"NOAUTH" | b"WRONGPASS") => CONNECT,
            Some(b"MOVED" | b"ASK") => "QUERY_UNSUPPORTED",
            Some(b"WRONGTYPE") => "WRONGTYPE",
            _ => BAD,
        }));
    }
    let n = std::str::from_utf8(field)
        .ok()
        .and_then(|v| v.parse::<i64>().ok())
        .ok_or(CONNECT)?;
    if prefix == b':' {
        return Ok(Reply::Number(n));
    }
    if !matches!(prefix, b'$' | b'*') {
        return Err(CONNECT);
    }
    if n == -1 {
        return Ok(Reply::Null);
    }
    let n = usize::try_from(n).map_err(|_| CONNECT)?;
    if prefix == b'$' {
        let size = n.checked_add(2).filter(|n| *n <= *bytes).ok_or(LIMIT)?;
        let mut value = vec![0; size];
        r.read_exact(&mut value).map_err(|_| CONNECT)?;
        *bytes -= size;
        if !value.ends_with(b"\r\n") {
            return Err(CONNECT);
        }
        value.truncate(n);
        return Ok(Reply::Bytes(value));
    }
    if n > *nodes || n > *bytes / 3 {
        return Err(LIMIT);
    }
    let mut values = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        values.push(parse(r, bytes, nodes, depth + 1)?);
    }
    Ok(Reply::List(values))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Peer {
        written: Vec<u8>,
        reply: &'static [u8],
    }
    impl Read for Peer {
        fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
            self.reply.read(b)
        }
    }
    impl Write for Peer {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.written.write(b)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn wire_guard_rejects_before_writing_and_frames_binary_keys() {
        let mut session = Session::new(Peer {
            written: vec![],
            reply: b"+OK\r\n",
        });
        for (name, args) in [
            ("", &[][..]),
            ("SET", &[&b"k"[..], &b"v"[..]]),
            ("DEL", &[b"k"]),
            ("EVAL", &[b"return 1", b"0"]),
            ("ACL", &[b"GETUSER", b"reader"]),
            ("FUTURE.COMMAND", &[]),
            ("HELLO", &[b"2", b"SETNAME", b"name"]),
        ] {
            assert!(matches!(
                session.command(name, args),
                Err("READ_ONLY_VIOLATION")
            ));
            assert!(session.0.get_ref().written.is_empty());
        }
        session
            .command("GETRANGE", &[b"\x00\xff\r\n", b"0", b"1"])
            .unwrap();
        assert_eq!(
            &session.0.get_ref().written,
            b"*4\r\n$8\r\nGETRANGE\r\n$4\r\n\x00\xff\r\n\r\n$1\r\n0\r\n$1\r\n1\r\n"
        );
    }
}
