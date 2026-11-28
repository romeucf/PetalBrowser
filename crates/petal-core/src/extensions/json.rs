use std::collections::BTreeMap;

use super::manifest::ManifestError;

pub(super) type Object = BTreeMap<String, Value>;

pub(super) enum Value {
    Object(Object),
    Array(Vec<Value>),
    String(String),
    Number(String),
    Other,
}

pub(super) fn parse(input: &str) -> Result<Object, ManifestError> {
    let mut parser = Parser { rest: input };
    let value = parser.value(0)?;
    match value {
        Value::Object(object) if parser.rest.trim_matches(WS).is_empty() => Ok(object),
        _ => Err(ManifestError::InvalidJson),
    }
}

const WS: [char; 4] = [' ', '\t', '\r', '\n'];
const MAX_DEPTH: u8 = 32;

struct Parser<'a> {
    rest: &'a str,
}

impl Parser<'_> {
    fn consume(&mut self, token: &str) -> bool {
        self.rest = self.rest.trim_start_matches(WS);
        if let Some(rest) = self.rest.strip_prefix(token) {
            self.rest = rest;
            return true;
        }
        false
    }

    fn expect(&mut self, token: &str) -> Result<(), ManifestError> {
        self.consume(token)
            .then_some(())
            .ok_or(ManifestError::InvalidJson)
    }

    fn value(&mut self, depth: u8) -> Result<Value, ManifestError> {
        if depth >= MAX_DEPTH {
            return Err(ManifestError::InvalidJson);
        }
        self.rest = self.rest.trim_start_matches(WS);
        match self.rest.as_bytes().first() {
            Some(b'{') => self.object(depth + 1).map(Value::Object),
            Some(b'[') => self.array(depth + 1).map(Value::Array),
            Some(b'"') => self.string().map(Value::String),
            Some(b'-' | b'0'..=b'9') => self.number().map(Value::Number),
            _ if self.consume("true") || self.consume("false") || self.consume("null") => {
                Ok(Value::Other)
            }
            _ => Err(ManifestError::InvalidJson),
        }
    }

    fn object(&mut self, depth: u8) -> Result<Object, ManifestError> {
        self.expect("{")?;
        let mut object = BTreeMap::new();
        if self.consume("}") {
            return Ok(object);
        }
        loop {
            let key = self.string()?;
            self.expect(":")?;
            let value = self.value(depth)?;
            if object.insert(key, value).is_some() {
                return Err(ManifestError::InvalidJson);
            }
            if self.consume("}") {
                return Ok(object);
            }
            self.expect(",")?;
        }
    }

    fn array(&mut self, depth: u8) -> Result<Vec<Value>, ManifestError> {
        self.expect("[")?;
        let mut array = Vec::new();
        if self.consume("]") {
            return Ok(array);
        }
        loop {
            array.push(self.value(depth)?);
            if self.consume("]") {
                return Ok(array);
            }
            self.expect(",")?;
        }
    }

    fn string(&mut self) -> Result<String, ManifestError> {
        self.expect("\"")?;
        let mut out = String::new();
        while let Some(c) = self.rest.chars().next() {
            self.rest = &self.rest[c.len_utf8()..];
            match c {
                '"' => return Ok(out),
                '\\' => out.push(self.escape()?),
                '\u{0}'..='\u{1f}' => return Err(ManifestError::InvalidJson),
                _ => out.push(c),
            }
        }
        Err(ManifestError::InvalidJson)
    }

    fn escape(&mut self) -> Result<char, ManifestError> {
        let (byte, rest) = self
            .rest
            .split_at_checked(1)
            .ok_or(ManifestError::InvalidJson)?;
        self.rest = rest;
        match byte {
            "\"" => Ok('"'),
            "\\" => Ok('\\'),
            "/" => Ok('/'),
            "b" => Ok('\u{8}'),
            "f" => Ok('\u{c}'),
            "n" => Ok('\n'),
            "r" => Ok('\r'),
            "t" => Ok('\t'),
            "u" => {
                let first = self.hex_unit()?;
                let code = if (0xd800..=0xdbff).contains(&first) {
                    self.rest = self
                        .rest
                        .strip_prefix("\\u")
                        .ok_or(ManifestError::InvalidJson)?;
                    let second = self.hex_unit()?;
                    if !(0xdc00..=0xdfff).contains(&second) {
                        return Err(ManifestError::InvalidJson);
                    }
                    0x10000 + ((first - 0xd800) << 10) + second - 0xdc00
                } else {
                    first
                };
                char::from_u32(code).ok_or(ManifestError::InvalidJson)
            }
            _ => Err(ManifestError::InvalidJson),
        }
    }

    fn hex_unit(&mut self) -> Result<u32, ManifestError> {
        let (unit, rest) = self
            .rest
            .split_at_checked(4)
            .ok_or(ManifestError::InvalidJson)?;
        if !unit.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(ManifestError::InvalidJson);
        }
        self.rest = rest;
        u32::from_str_radix(unit, 16).map_err(|_| ManifestError::InvalidJson)
    }

    fn number(&mut self) -> Result<String, ManifestError> {
        let start = self.rest;
        self.rest = self.rest.strip_prefix('-').unwrap_or(self.rest);
        if let Some(rest) = self.rest.strip_prefix('0') {
            self.rest = rest;
        } else {
            self.digits()?;
        }
        if let Some(rest) = self.rest.strip_prefix('.') {
            self.rest = rest;
            self.digits()?;
        }
        if let Some(rest) = self.rest.strip_prefix(['e', 'E']) {
            self.rest = rest.strip_prefix(['+', '-']).unwrap_or(rest);
            self.digits()?;
        }
        Ok(start[..start.len() - self.rest.len()].to_owned())
    }

    fn digits(&mut self) -> Result<(), ManifestError> {
        let len = self.rest.bytes().take_while(u8::is_ascii_digit).count();
        if len == 0 {
            return Err(ManifestError::InvalidJson);
        }
        self.rest = &self.rest[len..];
        Ok(())
    }
}
