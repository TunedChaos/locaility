// crates/locaility-core/src/http/safe_json.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded RFC 8259 JSON object parser for untrusted HTTP admin request bodies.
//!
//! Enforces explicit byte-size, nesting-depth, and per-container entry caps
//! prior to allocation, building a `serde_json::Value` directly without
//! invoking arbitrary `serde` deserializers (CWE-502 defense in depth).

use serde_json::{Map, Number, Value};

const MAX_DEPTH: usize = 16;
const MAX_ENTRIES: usize = 1024;

/// Parse a bounded JSON object from raw UTF-8 bytes using standard admin bounds
/// (`MAX_DEPTH` = 16, `MAX_ENTRIES` = 1024).
pub fn parse_bounded_json_object(bytes: &[u8], max_bytes: usize) -> Result<Value, String> {
    parse_bounded_json_object_with_limits(bytes, max_bytes, MAX_DEPTH, MAX_ENTRIES)
}

/// Parse a bounded JSON object from raw UTF-8 bytes with explicit depth and
/// container-entry limits.
pub fn parse_bounded_json_object_with_limits(
    bytes: &[u8],
    max_bytes: usize,
    max_depth: usize,
    max_entries: usize,
) -> Result<Value, String> {
    if bytes.is_empty() {
        return Err("empty request body".to_string());
    }
    if bytes.len() > max_bytes {
        return Err(format!(
            "request body size {} exceeds {} byte limit",
            bytes.len(),
            max_bytes
        ));
    }
    std::str::from_utf8(bytes).map_err(|e| format!("request body is not valid UTF-8: {e}"))?;
    let mut parser = Parser {
        bytes,
        pos: 0,
        max_depth,
        max_entries,
    };
    parser.skip_ws();
    let val = parser.parse_value(1)?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err("trailing characters after JSON root value".to_string());
    }
    match val {
        Value::Object(_) => Ok(val),
        _ => Err("request body is not a JSON object".to_string()),
    }
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    max_depth: usize,
    max_entries: usize,
}

impl<'a> Parser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\n' | b'\r')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn advance(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }

    fn expect(&mut self, expected: u8) -> Result<(), String> {
        match self.advance() {
            Some(c) if c == expected => Ok(()),
            Some(c) => Err(format!(
                "expected '{}' got '{}'",
                expected as char, c as char
            )),
            None => Err(format!(
                "unexpected end of JSON, expected '{}'",
                expected as char
            )),
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<Value, String> {
        if depth > self.max_depth {
            return Err(format!("JSON nesting depth exceeds {}", self.max_depth));
        }
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.parse_object(depth),
            Some(b'[') => self.parse_array(depth),
            Some(b'"') => Ok(Value::String(self.parse_string()?)),
            Some(b't') => {
                for b in *b"true" {
                    self.expect(b)?;
                }
                Ok(Value::Bool(true))
            }
            Some(b'f') => {
                for b in *b"false" {
                    self.expect(b)?;
                }
                Ok(Value::Bool(false))
            }
            Some(b'n') => {
                for b in *b"null" {
                    self.expect(b)?;
                }
                Ok(Value::Null)
            }
            Some(c) if c == b'-' || c.is_ascii_digit() => self.parse_number(),
            Some(c) => Err(format!(
                "unexpected character '{}' at byte {}",
                c as char, self.pos
            )),
            None => Err("unexpected end of JSON".to_string()),
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<Value, String> {
        self.expect(b'{')?;
        let mut map = Map::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.advance();
            return Ok(Value::Object(map));
        }
        loop {
            if map.len() >= self.max_entries {
                return Err(format!("JSON object exceeds {} entries", self.max_entries));
            }
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            self.expect(b':')?;
            let val = self.parse_value(depth + 1)?;
            map.insert(key, val);
            self.skip_ws();
            match self.advance() {
                Some(b',') => continue,
                Some(b'}') => break,
                Some(c) => return Err(format!("expected ',' or '}}' got '{}'", c as char)),
                None => return Err("unexpected end of JSON object".to_string()),
            }
        }
        Ok(Value::Object(map))
    }

    fn parse_array(&mut self, depth: usize) -> Result<Value, String> {
        self.expect(b'[')?;
        let mut arr = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.advance();
            return Ok(Value::Array(arr));
        }
        loop {
            if arr.len() >= self.max_entries {
                return Err(format!("JSON array exceeds {} elements", self.max_entries));
            }
            let val = self.parse_value(depth + 1)?;
            arr.push(val);
            self.skip_ws();
            match self.advance() {
                Some(b',') => continue,
                Some(b']') => break,
                Some(c) => return Err(format!("expected ',' or ']' got '{}'", c as char)),
                None => return Err("unexpected end of JSON array".to_string()),
            }
        }
        Ok(Value::Array(arr))
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut buf: Vec<u8> = Vec::new();
        loop {
            let c = self.advance().ok_or("unexpected end of JSON string")?;
            match c {
                b'"' => break,
                c if c < 0x20 => {
                    return Err("unescaped control character in JSON string".to_string());
                }
                b'\\' => {
                    let e = self.advance().ok_or("unexpected end of JSON escape")?;
                    match e {
                        b'"' => buf.push(b'"'),
                        b'\\' => buf.push(b'\\'),
                        b'/' => buf.push(b'/'),
                        b'b' => buf.push(0x08),
                        b'f' => buf.push(0x0C),
                        b'n' => buf.push(b'\n'),
                        b'r' => buf.push(b'\r'),
                        b't' => buf.push(b'\t'),
                        b'u' => {
                            let hi = self.parse_hex4()?;
                            if (0xD800..0xDC00).contains(&hi) {
                                self.expect(b'\\')?;
                                self.expect(b'u')?;
                                let lo = self.parse_hex4()?;
                                if !(0xDC00..0xE000).contains(&lo) {
                                    return Err(format!("invalid UTF-16 low surrogate U+{lo:04X}"));
                                }
                                let cp = 0x10000u32 + ((hi - 0xD800) << 10) + (lo - 0xDC00);
                                let ch = char::from_u32(cp).ok_or("invalid Unicode code point")?;
                                buf.extend_from_slice(ch.encode_utf8(&mut [0u8; 4]).as_bytes());
                            } else if (0xDC00..0xE000).contains(&hi) {
                                return Err(format!("unexpected UTF-16 low surrogate U+{hi:04X}"));
                            } else {
                                let ch = char::from_u32(hi).ok_or("invalid Unicode code point")?;
                                buf.extend_from_slice(ch.encode_utf8(&mut [0u8; 4]).as_bytes());
                            }
                        }
                        _ => return Err(format!("invalid JSON escape '\\{}'", e as char)),
                    }
                }
                _ => buf.push(c),
            }
        }
        String::from_utf8(buf).map_err(|e| format!("invalid UTF-8 in JSON string: {e}"))
    }

    fn parse_hex4(&mut self) -> Result<u32, String> {
        let mut v: u32 = 0;
        for _ in 0..4 {
            let c = self.advance().ok_or("unexpected end of \\u escape")?;
            let d = (c as char)
                .to_digit(16)
                .ok_or_else(|| format!("invalid hex digit '{}' in \\u escape", c as char))?;
            v = (v << 4) | d;
        }
        Ok(v)
    }

    fn parse_number(&mut self) -> Result<Value, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.advance();
        }
        match self.advance() {
            Some(b'0') => {
                if self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    return Err("leading zero is not valid in JSON number".to_string());
                }
            }
            Some(c) if c.is_ascii_digit() => {
                while self.peek().is_some_and(|d| d.is_ascii_digit()) {
                    self.advance();
                }
            }
            _ => return Err("expected digit in JSON number".to_string()),
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.advance();
            match self.advance() {
                Some(c) if c.is_ascii_digit() => {
                    while self.peek().is_some_and(|d| d.is_ascii_digit()) {
                        self.advance();
                    }
                }
                _ => return Err("expected digit after decimal point".to_string()),
            }
        }
        if matches!(self.peek(), Some(b'e') | Some(b'E')) {
            is_float = true;
            self.advance();
            if matches!(self.peek(), Some(b'+') | Some(b'-')) {
                self.advance();
            }
            match self.advance() {
                Some(c) if c.is_ascii_digit() => {
                    while self.peek().is_some_and(|d| d.is_ascii_digit()) {
                        self.advance();
                    }
                }
                _ => return Err("expected digit in exponent".to_string()),
            }
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|e| format!("invalid number UTF-8: {e}"))?;
        if !is_float {
            if let Ok(i) = text.parse::<i64>() {
                return Ok(Value::Number(Number::from(i)));
            }
            if let Ok(u) = text.parse::<u64>() {
                return Ok(Value::Number(Number::from(u)));
            }
        }
        let f = text
            .parse::<f64>()
            .map_err(|e| format!("invalid JSON number '{text}': {e}"))?;
        let n = Number::from_f64(f).ok_or_else(|| format!("JSON number '{text}' out of range"))?;
        Ok(Value::Number(n))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(s: &str) -> Value {
        parse_bounded_json_object(s.as_bytes(), 4096).unwrap()
    }

    #[test]
    fn parses_objects_arrays_scalars_and_unicode_surrogates() {
        assert_eq!(ok("  { } "), Value::Object(Map::new()));
        let v = ok(
            r#"{"a":1,"b":-2,"c":0.165,"d":1.5e2,"e":true,"f":false,"g":null,"h":[1,"x\ny\u0041\uD83D\uDE00"]}"#,
        );
        assert_eq!(v["a"], Value::from(1i64));
        assert_eq!(v["b"], Value::from(-2i64));
        assert_eq!(v["c"], Value::from(0.165f64));
        assert_eq!(v["d"], Value::from(150.0f64));
        assert_eq!(v["e"], Value::Bool(true));
        assert_eq!(v["f"], Value::Bool(false));
        assert_eq!(v["g"], Value::Null);
        assert_eq!(v["h"][1], Value::from("x\nyA😀"));
    }

    #[test]
    fn enforces_bounds_and_rfc8259_rejections() {
        assert!(parse_bounded_json_object(b"", 64).is_err());
        assert!(parse_bounded_json_object(b"{}", 1).is_err());
        assert!(parse_bounded_json_object(b"[1,2]", 64).is_err());
        assert!(parse_bounded_json_object(b"{} trailing", 64).is_err());
        assert!(parse_bounded_json_object(br#"{"a":01}"#, 64).is_err());
        assert!(parse_bounded_json_object(br#"{"a":1.}"#, 64).is_err());
        assert!(parse_bounded_json_object(b"{\"a\":\"raw\nnewline\"}", 64).is_err());

        let mut deep = String::new();
        for _ in 0..17 {
            deep.push_str("{\"k\":");
        }
        deep.push('1');
        for _ in 0..17 {
            deep.push('}');
        }
        assert!(parse_bounded_json_object(deep.as_bytes(), 4096).is_err());
    }
}
