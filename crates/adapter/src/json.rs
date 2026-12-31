//! Strict UTF-8 JSON for a dependency-free, offline adapter. Integer tokens
//! never pass through f64. Object keys are compared after unescaping.
use crate::plan::Code::{self, BadArgs};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) type Result<T> = std::result::Result<T, Code>;
pub(crate) type Object = BTreeMap<String, Value>;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Value {
    Object(Object),
    Array(Vec<Self>),
    String(String),
    Number(String),
    Bool(bool),
    Null,
}

impl Value {
    pub fn object(&self) -> Result<&Object> {
        match self {
            Self::Object(o) => Ok(o),
            _ => Err(BadArgs),
        }
    }

    pub fn array(&self) -> Result<&[Self]> {
        match self {
            Self::Array(a) => Ok(a),
            _ => Err(BadArgs),
        }
    }

    pub fn text(&self) -> Result<&str> {
        match self {
            Self::String(s) if !s.is_empty() && !s.contains('\0') => Ok(s),
            _ => Err(BadArgs),
        }
    }

    pub fn number(&self) -> Result<&str> {
        match self {
            Self::Number(s) => Ok(s),
            _ => Err(BadArgs),
        }
    }

    pub fn positive(&self) -> Result<u64> {
        self.number()?
            .parse::<u64>()
            .ok()
            .filter(|v| *v != 0)
            .ok_or(BadArgs)
    }
}

pub(crate) fn field<'a>(obj: &'a Object, key: &str) -> Result<&'a Value> {
    obj.get(key).ok_or(BadArgs)
}

pub(crate) fn closed(obj: &Object, allowed: &[&str]) -> Result<()> {
    if obj.keys().all(|s| allowed.contains(&s.as_str())) {
        Ok(())
    } else {
        Err(BadArgs)
    }
}

pub(crate) fn finite(s: &str) -> Result<f64> {
    let n: f64 = s.parse().map_err(|_| BadArgs)?;
    let mantissa = s.split(['e', 'E']).next().unwrap_or_default();
    if !n.is_finite() || (n == 0. && mantissa.bytes().any(|b| matches!(b, b'1'..=b'9'))) {
        return Err(BadArgs);
    }
    Ok(n)
}

#[derive(Clone, Copy)]
enum Numbers {
    Strict,
    Envelope,
    Plan,
}

pub(crate) struct Reader<'a>(pub &'a str);

impl<'a> Reader<'a> {
    pub fn space(&mut self) {
        self.0 = self.0.trim_start_matches([' ', '\n', '\r', '\t']);
    }

    pub fn eat(&mut self, token: &str) -> bool {
        if let Some(rest) = self.0.strip_prefix(token) {
            self.0 = rest;
            return true;
        }
        false
    }

    fn expect(&mut self, token: &str) -> Result<()> {
        self.eat(token).then_some(()).ok_or(BadArgs)
    }

    pub fn end(&mut self) -> Result<()> {
        self.space();
        self.0.is_empty().then_some(()).ok_or(BadArgs)
    }

    /// Borrow an array until its enclosing object has been checked. This
    /// only locates the boundary. The caller must parse the slice with
    /// array() before accepting it, so nested errors keep their own step.
    pub fn take_array(&mut self) -> Result<&'a str> {
        self.space();
        if !self.0.starts_with('[') {
            return Err(BadArgs);
        }
        let mut depth = 0usize;
        let mut quoted = false;
        let mut bytes = self.0.bytes().enumerate();
        while let Some((i, b)) = bytes.next() {
            match b {
                b'\\' if quoted => {
                    bytes.next();
                }
                b'"' => quoted = !quoted,
                b'[' if !quoted => depth += 1,
                b']' if !quoted => {
                    depth -= 1;
                    if depth == 0 {
                        let (array, rest) = self.0.split_at(i + 1);
                        self.0 = rest;
                        return Ok(array);
                    }
                }
                _ => {}
            }
        }
        Err(BadArgs)
    }

    // Stream the outer batch so a late malformed token cannot mask a
    // rejection in an earlier operation.
    pub fn array(&mut self, visit: impl FnMut(&mut Self, usize) -> Result<()>) -> Result<()> {
        self.list("[", "]", visit)
    }

    // A pipeline call changes only the delimiters of the outer argument list.
    pub fn list(
        &mut self,
        open: &str,
        close: &str,
        mut visit: impl FnMut(&mut Self, usize) -> Result<()>,
    ) -> Result<()> {
        self.space();
        self.expect(open)?;
        self.space();
        if self.eat(close) {
            return Ok(());
        }
        for i in 0.. {
            visit(self, i)?;
            self.space();
            if self.eat(close) {
                break;
            }
            self.expect(",")?;
            self.space();
        }
        Ok(())
    }

    pub fn object(&mut self, mut visit: impl FnMut(&mut Self, String) -> Result<()>) -> Result<()> {
        self.space();
        self.expect("{")?;
        self.space();
        if self.eat("}") {
            return Ok(());
        }
        let mut keys = BTreeSet::new();
        loop {
            let name = self.string()?;
            if !keys.insert(name.clone()) {
                return Err(BadArgs);
            }
            self.space();
            self.expect(":")?;
            self.space();
            visit(self, name)?;
            self.space();
            if self.eat("}") {
                return Ok(());
            }
            self.expect(",")?;
            self.space();
        }
    }

    pub fn value(&mut self, depth: usize) -> Result<Value> {
        self.read_value(depth, Numbers::Strict)
    }

    // Keep syntactically valid JSON numbers inside p as decimal tokens.
    // The plan compiler checks their range at the owning step, just as for
    // Pipe. RPC IDs, output settings and non-plan values remain strict.
    pub fn envelope(&mut self) -> Result<Value> {
        let value = self.read_value(0, Numbers::Envelope)?;
        self.end()?;
        Ok(value)
    }

    fn read_value(&mut self, depth: usize, numbers: Numbers) -> Result<Value> {
        if depth >= 32 {
            return Err(BadArgs);
        }
        self.space();
        match self.0.as_bytes().first() {
            Some(b'{') => {
                let mut obj = Object::new();
                self.object(|r, k| {
                    let check =
                        if matches!(numbers, Numbers::Envelope) && k == "p" && r.0.starts_with('[')
                        {
                            Numbers::Plan
                        } else {
                            numbers
                        };
                    obj.insert(k, r.read_value(depth + 1, check)?);
                    Ok(())
                })?;
                Ok(Value::Object(obj))
            }
            Some(b'[') => {
                let mut items = vec![];
                self.array(|r, _| {
                    items.push(r.read_value(depth + 1, numbers)?);
                    Ok(())
                })?;
                Ok(Value::Array(items))
            }
            Some(b'"') => self.string().map(Value::String),
            Some(b'-' | b'0'..=b'9') => {
                let token = match numbers {
                    Numbers::Plan => self.number_token()?,
                    _ => self.number()?,
                };
                Ok(Value::Number(token.to_owned()))
            }
            _ if self.eat("true") => Ok(Value::Bool(true)),
            _ if self.eat("false") => Ok(Value::Bool(false)),
            _ if self.eat("null") => Ok(Value::Null),
            _ => Err(BadArgs),
        }
    }

    fn digits(&mut self) -> Result<()> {
        let len = self.0.len();
        self.0 = self.0.trim_start_matches(|c: char| c.is_ascii_digit());
        (self.0.len() != len).then_some(()).ok_or(BadArgs)
    }

    pub fn number(&mut self) -> Result<&'a str> {
        let token = self.number_token()?;
        finite(token)?;
        Ok(token)
    }

    fn number_token(&mut self) -> Result<&'a str> {
        let start = self.0;
        self.eat("-");
        if !self.eat("0") {
            self.digits()?;
        }
        if self.eat(".") {
            self.digits()?;
        }
        if self.eat("e") || self.eat("E") {
            if !self.eat("-") {
                self.eat("+");
            }
            self.digits()?;
        }
        Ok(&start[..start.len() - self.0.len()])
    }

    fn hex(&mut self) -> Result<u32> {
        let s = self.0.get(..4).ok_or(BadArgs)?;
        if !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(BadArgs);
        }
        self.0 = &self.0[4..];
        u32::from_str_radix(s, 16).map_err(|_| BadArgs)
    }

    pub fn string(&mut self) -> Result<String> {
        self.expect("\"")?;
        let mut out = String::new();
        loop {
            let c = self.0.chars().next().ok_or(BadArgs)?;
            self.0 = &self.0[c.len_utf8()..];
            out.push(match c {
                '"' => return Ok(out),
                '\0'..='\x1f' => return Err(BadArgs),
                '\\' => {
                    let c = self.0.chars().next().ok_or(BadArgs)?;
                    self.0 = &self.0[c.len_utf8()..];
                    match c {
                        '"' | '\\' | '/' => c,
                        'b' => '\x08',
                        'f' => '\x0c',
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        'u' => {
                            let mut cp = self.hex()?;
                            if (0xd800..=0xdbff).contains(&cp) {
                                self.expect("\\u")?;
                                let lo = self.hex()?;
                                if !(0xdc00..=0xdfff).contains(&lo) {
                                    return Err(BadArgs);
                                }
                                cp = 0x10000 + (cp - 0xd800) * 1024 + lo - 0xdc00;
                            }
                            char::from_u32(cp).ok_or(BadArgs)?
                        }
                        _ => return Err(BadArgs),
                    }
                }
                c => c,
            });
        }
    }
}
