// src/xpath/json.rs
//
// Zero-dependency no_std RFC 8259 JSON parser for fn:parse-json
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Pure `no_std + alloc` RFC 8259 JSON parser returning XDM 4.0
//! [`Sequence`] values (`fn:parse-json`).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::xdm::{Atomic, Item, Sequence, XdmArray, XdmMap};
use crate::{Error, ErrorCode, Result};

const MAX_JSON_DEPTH: usize = 256;

/// Parses a JSON text into an XDM 4.0 [`Sequence`].
///
/// - Objects → [`XdmMap`] (string keys)
/// - Arrays → [`XdmArray`]
/// - Strings → `xs:string`
/// - Numbers → `xs:double`
/// - Booleans → `xs:boolean`
/// - `null` → empty sequence
///
/// ```
/// use exege::xpath::json::parse_json;
/// use exege::ErrorCode;
/// let seq = parse_json(r#"{"a": [1, true, null, "hi"]}"#)?;
/// let m = seq.first().unwrap().as_map().unwrap();
/// assert_eq!(m.len(), 1);
/// assert!(parse_json("null")?.is_empty());
/// assert_eq!(parse_json("{bad}").unwrap_err().code(), ErrorCode::Fojs0001);
/// # Ok::<(), exege::Error>(())
/// ```
pub fn parse_json(input: &str) -> Result<Sequence> {
    let mut p = JsonParser { bytes: input.as_bytes(), pos: 0, depth: 0 };
    let val = p.parse_value()?;
    p.skip_ws();
    if p.pos != p.bytes.len() {
        return Err(Error::new(
            ErrorCode::Fojs0001,
            "trailing characters after JSON value",
        ));
    }
    Ok(val)
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }

    fn err(&self, msg: &str) -> Error {
        Error::new(ErrorCode::Fojs0001, format!("{msg} at byte {}", self.pos))
    }

    fn parse_value(&mut self) -> Result<Sequence> {
        match self.peek() {
            Some(b'{') => self.parse_object(),
            Some(b'[') => self.parse_array(),
            Some(b'"') => {
                Ok(Sequence::from(Atomic::string(&self.parse_string()?)))
            }
            Some(b't') => {
                self.expect_bytes(b"true")?;
                Ok(Sequence::from(Atomic::boolean(true)))
            }
            Some(b'f') => {
                self.expect_bytes(b"false")?;
                Ok(Sequence::from(Atomic::boolean(false)))
            }
            Some(b'n') => {
                self.expect_bytes(b"null")?;
                Ok(Sequence::empty())
            }
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            _ => Err(self.err("expected JSON value")),
        }
    }

    fn expect_bytes(&mut self, expected: &[u8]) -> Result<()> {
        if self.bytes.get(self.pos..self.pos + expected.len())
            == Some(expected)
        {
            self.pos += expected.len();
            Ok(())
        } else {
            Err(self.err("unexpected JSON token"))
        }
    }

    fn parse_object(&mut self) -> Result<Sequence> {
        self.depth += 1;
        if self.depth > MAX_JSON_DEPTH {
            return Err(Error::new(
                ErrorCode::LimitExceeded,
                "JSON nesting limit exceeded",
            ));
        }
        self.pos += 1; // '{'
        let mut map = XdmMap::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(Sequence::one(Item::from(map)));
        }
        loop {
            if self.peek() != Some(b'"') {
                return Err(self.err("expected JSON string key"));
            }
            let key = self.parse_string()?;
            if self.peek() != Some(b':') {
                return Err(self.err("expected ':' after JSON key"));
            }
            self.pos += 1;
            let val = self.parse_value()?;
            map.insert(Atomic::string(&key), val);
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                _ => {
                    return Err(self.err("expected ',' or '}' in JSON object"));
                }
            }
        }
        self.depth -= 1;
        Ok(Sequence::one(Item::from(map)))
    }

    fn parse_array(&mut self) -> Result<Sequence> {
        self.depth += 1;
        if self.depth > MAX_JSON_DEPTH {
            return Err(Error::new(
                ErrorCode::LimitExceeded,
                "JSON nesting limit exceeded",
            ));
        }
        self.pos += 1; // '['
        let mut members = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(Sequence::one(Item::from(XdmArray::from_members(
                members,
            ))));
        }
        loop {
            members.push(self.parse_value()?);
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err(self.err("expected ',' or ']' in JSON array")),
            }
        }
        self.depth -= 1;
        Ok(Sequence::one(Item::from(XdmArray::from_members(members))))
    }

    fn parse_string(&mut self) -> Result<String> {
        self.pos += 1; // '"'
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let Some(&esc) = self.bytes.get(self.pos) else {
                    return Err(self.err("unterminated escape"));
                };
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\x08'),
                    b'f' => out.push('\x0c'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        let ch = if (0xD800..=0xDBFF).contains(&code) {
                            if self.bytes.get(self.pos..self.pos + 2)
                                != Some(b"\\u")
                            {
                                return Err(self.err("lone high surrogate"));
                            }
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err(self.err("invalid low surrogate"));
                            }
                            let combined = 0x10000
                                + (((code as u32) - 0xD800) << 10)
                                + ((low as u32) - 0xDC00);
                            char::from_u32(combined)
                                .ok_or_else(|| self.err("invalid scalar"))?
                        } else {
                            char::from_u32(code as u32)
                                .ok_or_else(|| self.err("invalid scalar"))?
                        };
                        out.push(ch);
                    }
                    _ => return Err(self.err("invalid JSON escape")),
                }
            } else if b < 0x20 {
                return Err(self.err("unescaped control character"));
            } else {
                let s = core::str::from_utf8(&self.bytes[self.pos..])
                    .map_err(|_| self.err("invalid UTF-8"))?;
                let ch = s.chars().next().unwrap();
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        Err(self.err("unterminated JSON string"))
    }

    fn parse_hex4(&mut self) -> Result<u16> {
        let Some(slice) = self.bytes.get(self.pos..self.pos + 4) else {
            return Err(self.err("short \\u escape"));
        };
        let s = core::str::from_utf8(slice)
            .map_err(|_| self.err("invalid \\u escape"))?;
        let v = u16::from_str_radix(s, 16)
            .map_err(|_| self.err("invalid hex in \\u escape"))?;
        self.pos += 4;
        Ok(v)
    }

    fn parse_number(&mut self) -> Result<Sequence> {
        let start = self.pos;
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        match self.bytes.get(self.pos) {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                self.pos += 1;
                while self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit)
                {
                    self.pos += 1;
                }
            }
            _ => return Err(self.err("invalid JSON number")),
        }
        if self.bytes.get(self.pos) == Some(&b'.') {
            self.pos += 1;
            let fstart = self.pos;
            while self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                self.pos += 1;
            }
            if self.pos == fstart {
                return Err(self.err("expected digit after '.'"));
            }
        }
        if matches!(self.bytes.get(self.pos), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let estart = self.pos;
            while self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                self.pos += 1;
            }
            if self.pos == estart {
                return Err(self.err("expected digit in exponent"));
            }
        }
        let s = core::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| self.err("invalid UTF-8 in number"))?;
        let v = s
            .parse::<f64>()
            .map_err(|_| self.err("failed to parse JSON number"))?;
        Ok(Sequence::from(Atomic::double(v)))
    }
}
