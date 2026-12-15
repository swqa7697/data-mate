//! MySQL and MariaDB statement-kind checks under the driver's pinned SQL mode.
#[cfg(test)]
mod tests;

mod grants;
pub use grants::{GrantError, audit_grant};

#[repr(isize)]
#[derive(Clone, Copy)]
pub enum Error {
    Invalid = -1,
    ReadOnly = -2,
    Unsupported = -3,
    Resource = -4,
}

type Result<T> = std::result::Result<T, Error>;

#[repr(i32)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Word,
    Identifier,
    String,
    Symbol,
    Placeholder,
}

struct Token<'a> {
    kind: Kind,
    pos: usize,
    raw: &'a [u8],
}

impl Token<'_> {
    fn word(&self, keyword: &[u8]) -> bool {
        self.kind == Kind::Word && self.raw.eq_ignore_ascii_case(keyword)
    }

    fn symbol(&self, symbol: &[u8]) -> bool {
        self.kind == Kind::Symbol && self.raw == symbol
    }
}

fn word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | 0x80..=0xff)
}

fn line_end(sql: &[u8], mut i: usize) -> Result<usize> {
    while let Some(&c) = sql.get(i) {
        match c {
            b'\n' => break,
            b'\r' if sql.get(i + 1) != Some(&b'\n') => return Err(Error::Invalid),
            _ => i += 1,
        }
    }
    Ok(i)
}

fn quoted_end(sql: &[u8], start: usize) -> Result<usize> {
    let quote = sql[start];
    let mut i = start + 1;
    while let Some(&c) = sql.get(i) {
        if c == b'\\' && quote != b'`' {
            i += 2;
        } else if c != quote {
            i += 1;
        } else if sql.get(i + 1) == Some(&quote) {
            i += 2;
        } else {
            return Ok(i + 1);
        }
    }
    Err(Error::Invalid)
}

fn tokenize(sql: &[u8], limit: Option<usize>) -> Result<Vec<Token<'_>>> {
    if sql.contains(&0) {
        return Err(Error::Invalid);
    }
    let mut i = 0;
    let mut out = Vec::new();
    while i < sql.len() {
        let pos = i;
        let c = sql[i];
        let kind = match c {
            b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'\x0b' => {
                i += 1;
                continue;
            }
            b'#' => {
                i = line_end(sql, i + 1)?;
                continue;
            }
            b'-' if sql.get(i + 1) == Some(&b'-') => match sql.get(i + 2) {
                None | Some(b'\n') => {
                    i += 2;
                    continue;
                }
                Some(b' ' | b'\t') => {
                    i = line_end(sql, i + 3)?;
                    continue;
                }
                Some(c) if c.is_ascii_control() => return Err(Error::Invalid),
                _ => {
                    i += 1;
                    Kind::Symbol
                }
            },
            b'/' if sql.get(i + 1) == Some(&b'*') => {
                let body = &sql[i + 2..];
                if body.starts_with(b"!") || body.starts_with(b"M!") || body.starts_with(b"+") {
                    return Err(Error::Unsupported);
                }
                let end = body
                    .windows(2)
                    .position(|w| w == b"*/")
                    .ok_or(Error::Invalid)?;
                i += 4 + end;
                continue;
            }
            b'\'' | b'"' | b'`' => {
                i = quoted_end(sql, i)?;
                if c == b'`' {
                    Kind::Identifier
                } else {
                    Kind::String
                }
            }
            b if word_byte(b) => {
                i += 1;
                while i < sql.len() && word_byte(sql[i]) {
                    i += 1;
                }
                Kind::Word
            }
            b'?' => {
                i += 1;
                Kind::Placeholder
            }
            b'\\' | 0..=0x1f | 0x7f => return Err(Error::Invalid),
            _ => {
                const OPS: &[&[u8]] = &[
                    b"<=>", b"->>", b":=", b"<=", b">=", b"<>", b"!=", b"<<", b">>", b"&&", b"||",
                    b"->", b"@@",
                ];
                i += OPS
                    .iter()
                    .find(|op| sql[i..].starts_with(op))
                    .map_or(1, |op| op.len());
                Kind::Symbol
            }
        };
        if Some(out.len()) == limit {
            return Err(Error::Resource);
        }
        out.push(Token {
            kind,
            pos,
            raw: &sql[pos..i],
        });
    }
    Ok(out)
}

struct Guard<'a>(&'a [Token<'a>]);

impl Guard<'_> {
    fn word(&self, i: usize, word: &[u8]) -> bool {
        self.0.get(i).is_some_and(|t| t.word(word))
    }

    fn symbol(&self, i: usize, symbol: &[u8]) -> bool {
        self.0.get(i).is_some_and(|t| t.symbol(symbol))
    }

    fn kind(&self, i: usize) -> Option<Kind> {
        self.0.get(i).map(|t| t.kind)
    }

    fn group_end(&self, start: usize) -> Result<usize> {
        if !self.symbol(start, b"(") {
            return Err(Error::Invalid);
        }
        let mut depth = 0usize;
        for (index, t) in self.0.iter().enumerate().skip(start) {
            if t.symbol(b"(") {
                depth += 1;
            }
            if t.symbol(b")") {
                depth -= 1;
                if depth == 0 {
                    return Ok(index + 1);
                }
            }
        }
        Err(Error::Invalid)
    }

    fn select_family(&self, mut i: usize) -> Result<()> {
        loop {
            while self.symbol(i, b"(") {
                i += 1;
            }
            if self.word(i, b"SELECT") || self.word(i, b"VALUES") || self.word(i, b"TABLE") {
                return Ok(());
            }
            if !self.word(i, b"WITH") {
                return Err(Error::ReadOnly);
            }
            i = self.with_end(i + 1)?;
        }
    }

    fn with_end(&self, mut i: usize) -> Result<usize> {
        if self.word(i, b"RECURSIVE") {
            i += 1;
        }
        loop {
            if !matches!(self.kind(i), Some(Kind::Word | Kind::Identifier)) {
                return Err(Error::Invalid);
            }
            i += 1;
            if self.symbol(i, b"(") {
                i = self.group_end(i)?;
            }
            if !self.word(i, b"AS") {
                return Err(Error::Invalid);
            }
            i = self.group_end(i + 1)?;
            if self.word(i, b"CYCLE") {
                let restricted = self.0[i + 1..]
                    .iter()
                    .position(|t| t.word(b"RESTRICT"))
                    .ok_or(Error::Invalid)?;
                i += restricted + 2;
            }
            if !self.symbol(i, b",") {
                return Ok(i);
            }
            i += 1;
        }
    }

    fn format_end(&self, i: usize) -> Result<usize> {
        if !self.symbol(i + 1, b"=") || self.kind(i + 2) != Some(Kind::Word) {
            return Err(Error::Invalid);
        }
        Ok(i + 3)
    }

    fn explain(&self, mut i: usize) -> Result<()> {
        loop {
            if self.word(i, b"ANALYZE") || self.word(i, b"EXTENDED") || self.word(i, b"PARTITIONS")
            {
                i += 1;
            } else if self.word(i, b"FORMAT") {
                i = self.format_end(i)?;
            } else {
                break;
            }
        }
        if self.symbol(i, b"(")
            || [b"SELECT".as_slice(), b"VALUES", b"TABLE", b"WITH"]
                .iter()
                .any(|w| self.word(i, w))
        {
            return self.select_family(i);
        }
        self.table_form(i)
    }

    fn name(&self, i: usize) -> bool {
        const RESERVED: &[&[u8]] = &[
            b"SELECT",
            b"WITH",
            b"VALUES",
            b"TABLE",
            b"INSERT",
            b"UPDATE",
            b"DELETE",
            b"REPLACE",
            b"FOR",
            b"INTO",
            b"CALL",
            b"DO",
            b"SET",
            b"LOAD",
            b"HANDLER",
            b"LOCK",
            b"UNLOCK",
            b"ANALYZE",
            b"FORMAT",
            b"EXTENDED",
            b"PARTITIONS",
        ];
        self.kind(i) == Some(Kind::Identifier)
            || (self.kind(i) == Some(Kind::Word) && !RESERVED.iter().any(|w| self.word(i, w)))
    }

    fn table_form(&self, mut i: usize) -> Result<()> {
        if !self.name(i) {
            return Err(Error::ReadOnly);
        }
        i += 1;
        if self.symbol(i, b".") {
            if !self.name(i + 1) {
                return Err(Error::ReadOnly);
            }
            i += 2;
        }
        if self.name(i) || self.kind(i) == Some(Kind::String) {
            i += 1;
        }
        if i == self.0.len() {
            Ok(())
        } else {
            Err(Error::ReadOnly)
        }
    }

    fn analyze(&self, mut i: usize) -> Result<()> {
        if self.word(i, b"FORMAT") {
            i = self.format_end(i)?;
        }
        if !self.symbol(i, b"(") && !self.word(i, b"SELECT") && !self.word(i, b"WITH") {
            return Err(Error::ReadOnly);
        }
        self.select_family(i)
    }
}

fn check(sql: &[u8]) -> Result<usize> {
    std::str::from_utf8(sql).map_err(|_| Error::Invalid)?;
    let mut tokens = tokenize(sql, None)?;
    let mut depth = 0usize;
    for t in &tokens {
        if t.symbol(b"(") {
            depth += 1;
        }
        if t.symbol(b")") {
            depth = depth.checked_sub(1).ok_or(Error::Invalid)?;
        }
    }
    if depth != 0 {
        return Err(Error::Invalid);
    }
    let mut end = sql.len();
    if let Some(i) = tokens.iter().position(|t| t.symbol(b";")) {
        if i + 1 != tokens.len() {
            return Err(Error::ReadOnly);
        }
        end = tokens[i].pos;
        tokens.truncate(i);
    }
    if tokens.is_empty() {
        return Err(Error::Invalid);
    }
    let g = Guard(&tokens);
    for (i, t) in tokens.iter().enumerate() {
        if t.word(b"INTO")
            || (t.word(b"FOR") && (g.word(i + 1, b"UPDATE") || g.word(i + 1, b"SHARE")))
            || (t.word(b"LOCK") && g.word(i + 1, b"IN"))
            || t.symbol(b":=")
        {
            return Err(Error::ReadOnly);
        }
    }
    if g.word(0, b"EXPLAIN") || g.word(0, b"DESCRIBE") || g.word(0, b"DESC") {
        g.explain(1)?;
    } else if g.word(0, b"ANALYZE") {
        g.analyze(1)?;
    } else if !g.word(0, b"SHOW") {
        g.select_family(0)?;
    }
    Ok(end)
}

/// Validate one read statement and remove an optional trailing semicolon.
pub fn check_statement(sql: &str) -> Result<&str> {
    check(sql.as_bytes()).map(|end| &sql[..end])
}

fn grant_tokens(line: &[u8]) -> Result<Vec<Token<'_>>> {
    if line.len() > 64 << 10 {
        return Err(Error::Resource);
    }
    tokenize(line, Some(8192))
}
