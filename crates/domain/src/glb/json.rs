//! Strict UTF-8 and bounded nesting. Same lexical rules as the adapter.
use super::{GlbIoError, Result};
use std::collections::{BTreeMap, BTreeSet};
pub(super) type Object = BTreeMap<String, Json>;
#[derive(Clone, Debug)]
pub(super) enum Json {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<Json>),
    Object(BTreeMap<String, Json>),
}

pub(crate) struct Reader<'a>(pub &'a str);

impl<'a> Reader<'a> {
    fn space(&mut self) {
        self.0 = self.0.trim_start_matches([' ', '\n', '\r', '\t']);
    }

    fn eat(&mut self, token: &str) -> bool {
        if let Some(rest) = self.0.strip_prefix(token) {
            self.0 = rest;
            return true;
        }
        false
    }

    fn expect(&mut self, token: &str) -> Result<()> {
        self.eat(token)
            .then_some(())
            .ok_or(GlbIoError::Malformed("JSON syntax"))
    }

    pub(super) fn end(&mut self) -> Result<()> {
        self.space();
        self.0
            .is_empty()
            .then_some(())
            .ok_or(GlbIoError::Malformed("JSON syntax"))
    }

    fn array(&mut self, visit: impl FnMut(&mut Self, usize) -> Result<()>) -> Result<()> {
        self.list("[", "]", visit)
    }

    fn list(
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

    fn object(&mut self, mut visit: impl FnMut(&mut Self, String) -> Result<()>) -> Result<()> {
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
                return Err(GlbIoError::Malformed("JSON syntax"));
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

    pub(super) fn value(&mut self, depth: usize) -> Result<Json> {
        if depth >= 32 {
            return Err(GlbIoError::Malformed("JSON syntax"));
        }
        self.space();
        match self.0.as_bytes().first() {
            Some(b'{') => {
                let mut obj = Object::new();
                self.object(|r, k| {
                    obj.insert(k, r.value(depth + 1)?);
                    Ok(())
                })?;
                Ok(Json::Object(obj))
            }
            Some(b'[') => {
                let mut items = vec![];
                self.array(|r, _| {
                    items.push(r.value(depth + 1)?);
                    Ok(())
                })?;
                Ok(Json::Array(items))
            }
            Some(b'"') => self.string().map(Json::String),
            Some(b'-' | b'0'..=b'9') => Ok(Json::Number(self.number()?)),
            _ if self.eat("true") => Ok(Json::Bool(true)),
            _ if self.eat("false") => Ok(Json::Bool(false)),
            _ if self.eat("null") => Ok(Json::Null),
            _ => Err(GlbIoError::Malformed("JSON syntax")),
        }
    }

    fn digits(&mut self) -> Result<()> {
        let len = self.0.len();
        self.0 = self.0.trim_start_matches(|c: char| c.is_ascii_digit());
        (self.0.len() != len)
            .then_some(())
            .ok_or(GlbIoError::Malformed("JSON syntax"))
    }

    fn number(&mut self) -> Result<f64> {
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
        let token = &start[..start.len() - self.0.len()];
        let n = token
            .parse::<f64>()
            .map_err(|_| GlbIoError::Malformed("number"))?;
        if !n.is_finite()
            || (n == 0.
                && token
                    .split(['e', 'E'])
                    .next()
                    .unwrap()
                    .bytes()
                    .any(|x| matches!(x, b'1'..=b'9')))
        {
            return Err(GlbIoError::Malformed("number range"));
        }
        Ok(n)
    }

    fn hex(&mut self) -> Result<u32> {
        let s = self
            .0
            .get(..4)
            .ok_or(GlbIoError::Malformed("JSON syntax"))?;
        if !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(GlbIoError::Malformed("JSON syntax"));
        }
        self.0 = &self.0[4..];
        u32::from_str_radix(s, 16).map_err(|_| GlbIoError::Malformed("JSON syntax"))
    }

    fn string(&mut self) -> Result<String> {
        self.expect("\"")?;
        let mut out = String::new();
        loop {
            let c = self
                .0
                .chars()
                .next()
                .ok_or(GlbIoError::Malformed("JSON syntax"))?;
            self.0 = &self.0[c.len_utf8()..];
            out.push(match c {
                '"' => return Ok(out),
                '\0'..='\x1f' => return Err(GlbIoError::Malformed("JSON syntax")),
                '\\' => {
                    let c = self
                        .0
                        .chars()
                        .next()
                        .ok_or(GlbIoError::Malformed("JSON syntax"))?;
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
                                    return Err(GlbIoError::Malformed("JSON syntax"));
                                }
                                cp = 0x10000 + (cp - 0xd800) * 1024 + lo - 0xdc00;
                            }
                            char::from_u32(cp).ok_or(GlbIoError::Malformed("JSON syntax"))?
                        }
                        _ => return Err(GlbIoError::Malformed("JSON syntax")),
                    }
                }
                c => c,
            });
        }
    }
}
pub(super) fn obj<'a>(v: &'a Json, key: &str) -> Result<&'a BTreeMap<String, Json>> {
    match v {
        Json::Object(o) => Ok(o),
        _ => Err(GlbIoError::Detail(format!("{key} must be object"))),
    }
}
pub(super) fn req<'a>(o: &'a BTreeMap<String, Json>, key: &str) -> Result<&'a Json> {
    o.get(key)
        .ok_or_else(|| GlbIoError::Detail(format!("missing {key}")))
}
pub(super) fn opt<'a>(o: &'a BTreeMap<String, Json>, key: &str) -> Option<&'a Json> {
    o.get(key)
}
pub(super) fn arr<'a>(v: &'a Json, key: &str) -> Result<&'a [Json]> {
    match v {
        Json::Array(a) => Ok(a),
        _ => Err(GlbIoError::Detail(format!("{key} must be array"))),
    }
}
pub(super) fn strv<'a>(v: &'a Json, key: &str) -> Result<&'a str> {
    match v {
        Json::String(s) => Ok(s),
        _ => Err(GlbIoError::Detail(format!("{key} must be string"))),
    }
}
pub(super) fn num(v: &Json, key: &str) -> Result<f64> {
    match v {
        Json::Number(n) => Ok(*n),
        _ => Err(GlbIoError::Detail(format!("{key} must be number"))),
    }
}
pub(super) fn index(v: &Json, key: &str) -> Result<usize> {
    let n = num(v, key)?;
    if n < 0. || n > u32::MAX as f64 || n.fract() != 0. {
        return Err(GlbIoError::Detail(format!("{key} must be integer")));
    }
    Ok(n as usize)
}
pub(super) fn vecf(v: &Json, n: usize, key: &str) -> Result<Vec<f64>> {
    let a = arr(v, key)?;
    if a.len() != n {
        return Err(GlbIoError::Detail(format!("{key} length")));
    }
    a.iter().map(|x| num(x, key)).collect()
}

pub(super) fn js(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c < ' ' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub(super) fn list<'a>(o: &'a Object, key: &str) -> Result<&'a [Json]> {
    o.get(key)
        .map(|v| arr(v, key))
        .transpose()
        .map(Option::unwrap_or_default)
}
pub(super) fn id(o: &Object, key: &str) -> Result<usize> {
    index(req(o, key)?, key)
}
pub(super) fn optional(o: &Object, key: &str) -> Result<Option<usize>> {
    o.get(key).map(|x| index(x, key)).transpose()
}
pub(super) fn name(o: &Object) -> Result<Option<String>> {
    o.get("name")
        .map(|v| strv(v, "name").map(str::to_owned))
        .transpose()
}
