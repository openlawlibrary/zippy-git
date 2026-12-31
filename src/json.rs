//! A small JSON reader for the files built into the binary (profiles.json):
//! objects, arrays, strings, integers, true/false/null. No floats.

use std::str;

use crate::util::{Error, Result};

/// One JSON value.
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    /// `null`
    Null,
    /// `true` or `false`
    Bool(bool),
    /// A whole number.
    Int(i64),
    /// A string, its escapes resolved.
    Str(String),
    /// `[...]`
    Array(Vec<Json>),
    /// Keys in file order.
    Object(Vec<(String, Json)>),
}

impl Json {
    /// The value of `key`; None when this is not an object or has no such key.
    pub fn get(&self, key: &str) -> Option<&Json> {
        if let Json::Object(fields) = self {
            fields.iter().find(|(name, _)| name == key).map(|(_, json)| json)
        } else {
            None
        }
    }
    /// The text, when this is a string.
    pub fn as_str(&self) -> Option<&str> {
        if let Json::Str(text) = self { Some(text) } else { None }
    }
    /// The number, when this is one.
    pub fn as_int(&self) -> Option<i64> {
        if let Json::Int(n) = self { Some(*n) } else { None }
    }
    /// The items, when this is an array.
    pub fn as_array(&self) -> Option<&[Json]> {
        if let Json::Array(items) = self { Some(items) } else { None }
    }
    /// The keys in file order; none when this is not an object.
    pub fn keys(&self) -> Vec<&str> {
        if let Json::Object(fields) = self { fields.iter().map(|(key, _)| key.as_str()).collect() } else { Vec::new() }
    }
}

/// Values nested deeper than this are refused, so that a file cannot use up the stack.
const MAX_DEPTH: usize = 32;

/// Read `text`, which must hold exactly one value.
pub fn parse(text: &str) -> Result<Json> {
    let mut parser = Parser { bytes: text.as_bytes(), i: 0 };
    let json = parser.value(0)?;
    parser.space();
    if parser.i != parser.bytes.len() {
        return Err(parser.err("text after the value"));
    }
    Ok(json)
}

/// Where the reader stands in the text.
struct Parser<'text> {
    /// The whole text.
    bytes: &'text [u8],
    /// The next byte to read.
    i: usize,
}

impl Parser<'_> {
    /// An error that names the current position.
    fn err(&self, what: &str) -> Error {
        Error::new(format!("JSON: {what} at byte {}", self.i))
    }
    /// Step over white space.
    fn space(&mut self) {
        while self.bytes.get(self.i).is_some_and(|byte| b" \t\r\n".contains(byte)) {
            self.i += 1;
        }
    }
    /// Step over white space and then `byte`; false when something else is there.
    fn eat(&mut self, byte: u8) -> bool {
        self.space();
        if self.bytes.get(self.i) == Some(&byte) {
            self.i += 1;
            return true;
        }
        false
    }
    /// Read `word` (true, false or null), which stands for `json`.
    fn word(&mut self, word: &str, json: Json) -> Result<Json> {
        if self.bytes.get(self.i..).is_some_and(|rest| rest.starts_with(word.as_bytes())) {
            self.i += word.len();
            return Ok(json);
        }
        Err(self.err("unknown word"))
    }
    /// Read one value; `depth` counts the arrays and objects around it.
    fn value(&mut self, depth: usize) -> Result<Json> {
        if depth > MAX_DEPTH {
            return Err(self.err("nested too deep"));
        }
        self.space();
        match self.bytes.get(self.i).copied() {
            Some(b'{') => {
                self.i += 1;
                let mut out: Vec<(String, Json)> = Vec::new();
                if self.eat(b'}') {
                    return Ok(Json::Object(out));
                }
                loop {
                    self.space();
                    let key = self.string()?;
                    if out.iter().any(|(have, _)| *have == key) {
                        return Err(self.err("duplicate key"));
                    }
                    if !self.eat(b':') {
                        return Err(self.err("expected ':'"));
                    }
                    out.push((key, self.value(depth + 1)?));
                    if self.eat(b',') {
                        continue;
                    }
                    if self.eat(b'}') {
                        return Ok(Json::Object(out));
                    }
                    return Err(self.err("expected ',' or '}'"));
                }
            }
            Some(b'[') => {
                self.i += 1;
                let mut out = Vec::new();
                if self.eat(b']') {
                    return Ok(Json::Array(out));
                }
                loop {
                    out.push(self.value(depth + 1)?);
                    if self.eat(b',') {
                        continue;
                    }
                    if self.eat(b']') {
                        return Ok(Json::Array(out));
                    }
                    return Err(self.err("expected ',' or ']'"));
                }
            }
            Some(b'"') => Ok(Json::Str(self.string()?)),
            Some(b't') => self.word("true", Json::Bool(true)),
            Some(b'f') => self.word("false", Json::Bool(false)),
            Some(b'n') => self.word("null", Json::Null),
            Some(byte) if byte == b'-' || byte.is_ascii_digit() => {
                let start = self.i;
                self.i += 1;
                while self.bytes.get(self.i).is_some_and(u8::is_ascii_digit) {
                    self.i += 1;
                }
                if self.bytes.get(self.i).is_some_and(|next| b".eE".contains(next)) {
                    return Err(self.err("only whole numbers are supported"));
                }
                self.bytes
                    .get(start..self.i)
                    .and_then(|digits| str::from_utf8(digits).ok())
                    .and_then(|text| text.parse::<i64>().ok())
                    .map(Json::Int)
                    .ok_or_else(|| self.err("bad number"))
            }
            _ => Err(self.err("expected a value")),
        }
    }
    /// Read a string, both quotes included.
    fn string(&mut self) -> Result<String> {
        if self.bytes.get(self.i) != Some(&b'"') {
            return Err(self.err("expected a string"));
        }
        self.i += 1;
        let mut out: Vec<u8> = Vec::new();
        loop {
            let Some(&byte) = self.bytes.get(self.i) else { return Err(self.err("string without an end")) };
            self.i += 1;
            match byte {
                b'"' => return String::from_utf8(out).map_err(|_err| self.err("string is not UTF-8")),
                b'\\' => {
                    let Some(&escaped) = self.bytes.get(self.i) else { return Err(self.err("string without an end")) };
                    self.i += 1;
                    out.push(match escaped {
                        b'"' | b'\\' | b'/' => escaped,
                        b'n' => b'\n',
                        b't' => b'\t',
                        b'r' => b'\r',
                        _ => return Err(self.err("unsupported escape")),
                    });
                }
                0..0x20 => return Err(self.err("control character in a string")),
                _ => out.push(byte),
            }
        }
    }
}

#[cfg(test)]
mod tests;
