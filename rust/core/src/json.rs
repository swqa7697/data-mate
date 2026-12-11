//! Validate one UTF-8 JSON value and enforce key uniqueness without recursion.
use std::collections::HashSet;

#[derive(Clone, Copy)]
enum Next {
    Value,
    ArrayStart,
    ObjectStart,
    Key,
    Colon,
    Separator,
    End,
}
enum Container<'a> {
    Array,
    Object(HashSet<std::borrow::Cow<'a, str>>),
}
#[derive(Debug, PartialEq, Eq)]
pub enum Invalid {
    Syntax,
    Duplicate,
    Depth,
}

struct Input<'a>(&'a [u8]);
impl<'a> Input<'a> {
    fn eat(&mut self, prefix: &[u8]) -> bool {
        if let Some(rest) = self.0.strip_prefix(prefix) {
            self.0 = rest;
            true
        } else {
            false
        }
    }
    fn digits(&mut self) -> Result<(), Invalid> {
        let count = self.0.iter().take_while(|c| c.is_ascii_digit()).count();
        if count == 0 {
            return Err(Invalid::Syntax);
        }
        self.0 = &self.0[count..];
        Ok(())
    }
    fn number(&mut self) -> Result<(), Invalid> {
        self.eat(b"-");
        if !self.eat(b"0") {
            self.digits()?;
        }
        if self.eat(b".") {
            self.digits()?;
        }
        if self.eat(b"e") || self.eat(b"E") {
            if !self.eat(b"+") {
                self.eat(b"-");
            }
            self.digits()?;
        }
        Ok(())
    }
    fn hex(&mut self) -> Result<u16, Invalid> {
        let digits = self.0.get(..4).ok_or(Invalid::Syntax)?;
        let mut value = 0;
        for d in digits {
            value = value * 16 + char::from(*d).to_digit(16).ok_or(Invalid::Syntax)? as u16;
        }
        self.0 = &self.0[4..];
        Ok(value)
    }
    fn string(&mut self, retain: bool) -> Result<std::borrow::Cow<'a, str>, Invalid> {
        use std::borrow::Cow;
        if !self.eat(b"\"") {
            return Err(Invalid::Syntax);
        }
        let mut out = None;
        loop {
            let n = self
                .0
                .iter()
                .position(|&b| b == b'"' || b == b'\\' || b < 32)
                .ok_or(Invalid::Syntax)?;
            // The complete document was checked for UTF-8 before tokenization.
            let part = std::str::from_utf8(&self.0[..n]).map_err(|_| Invalid::Syntax)?;
            self.0 = &self.0[n..];
            if self.eat(b"\"") {
                return Ok(match out {
                    Some(mut s) => {
                        String::push_str(&mut s, part);
                        Cow::Owned(s)
                    }
                    None => Cow::Borrowed(part),
                });
            }
            if !self.eat(b"\\") {
                return Err(Invalid::Syntax);
            }
            let (&e, rest) = self.0.split_first().ok_or(Invalid::Syntax)?;
            self.0 = rest;
            let ch = match e {
                b'"' | b'\\' | b'/' => char::from(e),
                b'b' => '\u{8}',
                b'f' => '\u{c}',
                b'n' => '\n',
                b'r' => '\r',
                b't' => '\t',
                b'u' => {
                    let high = self.hex()?;
                    let mut code = u32::from(high);
                    if (0xd800..=0xdbff).contains(&high) && self.0.starts_with(b"\\u") {
                        let mut next = Input(&self.0[2..]);
                        let low = next.hex()?;
                        if (0xdc00..=0xdfff).contains(&low) {
                            code = 0x10000
                                + (u32::from(high - 0xd800) << 10)
                                + u32::from(low - 0xdc00);
                            self.0 = next.0;
                        }
                    }
                    char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER)
                }
                _ => return Err(Invalid::Syntax),
            };
            if retain {
                let s = out.get_or_insert_with(String::new);
                s.push_str(part);
                s.push(ch);
            }
        }
    }
}

/// The configuration depth limit applies at the start of each value. A limit of
/// zero selects the existing 10,000-container JSON syntax limit for MCP messages.
pub fn validate(bytes: &[u8], max_depth: usize) -> Result<(), Invalid> {
    std::str::from_utf8(bytes).map_err(|_| Invalid::Syntax)?;
    let mut input = Input(bytes);
    let mut stack = Vec::new();
    let mut next = Next::Value;
    loop {
        while input
            .0
            .first()
            .is_some_and(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        {
            input.0 = &input.0[1..];
        }
        next = match next {
            Next::ObjectStart if !input.0.starts_with(b"}") => Next::Key,
            Next::ArrayStart if !input.0.starts_with(b"]") => Next::Value,
            Next::ObjectStart | Next::ArrayStart => {
                input.0 = &input.0[1..];
                stack.pop();
                Next::Separator
            }
            Next::Key => {
                let key = input.string(true)?;
                let Some(Container::Object(keys)) = stack.last_mut() else {
                    return Err(Invalid::Syntax);
                };
                if !keys.insert(key) {
                    return Err(Invalid::Duplicate);
                }
                Next::Colon
            }
            Next::Colon => {
                if !input.eat(b":") {
                    return Err(Invalid::Syntax);
                }
                Next::Value
            }
            Next::Value => {
                if max_depth != 0 && stack.len() > max_depth {
                    return Err(Invalid::Depth);
                }
                if input.eat(b"{") {
                    stack.push(Container::Object(HashSet::new()));
                    Next::ObjectStart
                } else if input.eat(b"[") {
                    stack.push(Container::Array);
                    Next::ArrayStart
                } else {
                    match input.0.first() {
                        Some(b'"') => {
                            input.string(false)?;
                        }
                        Some(b'-' | b'0'..=b'9') => input.number()?,
                        _ if input.eat(b"true") || input.eat(b"false") || input.eat(b"null") => {}
                        _ => return Err(Invalid::Syntax),
                    }
                    Next::Separator
                }
            }
            Next::Separator => match stack.last() {
                None => Next::End,
                Some(Container::Array) if input.eat(b",") => Next::Value,
                Some(Container::Object(_)) if input.eat(b",") => Next::Key,
                Some(Container::Array) if input.eat(b"]") => {
                    stack.pop();
                    Next::Separator
                }
                Some(Container::Object(_)) if input.eat(b"}") => {
                    stack.pop();
                    Next::Separator
                }
                _ => return Err(Invalid::Syntax),
            },
            Next::End => {
                return if input.0.is_empty() {
                    Ok(())
                } else {
                    Err(Invalid::Syntax)
                };
            }
        };
        if stack.len() > 10_000 {
            return Err(Invalid::Syntax);
        }
    }
}

pub(crate) fn string_value(text: &str) -> Option<std::borrow::Cow<'_, str>> {
    let mut input = Input(text.as_bytes());
    let result = input.string(true).ok()?;
    input.0.is_empty().then_some(result)
}
