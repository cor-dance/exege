// src/xpath/eval/library/binary.rs
//
// EXPath Binary Module 2.0 (`http://expath.org/ns/binary`).
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.

use alloc::borrow::Cow;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use super::native::Call;
use super::*;

/// The namespace of the EXPath Binary Module.
pub(crate) const BIN_NS: &str = "http://expath.org/ns/binary";

fn bin_err(local: &str, msg: impl Into<Cow<'static, str>>) -> Error {
    Error::named(BIN_NS, local, msg)
}

fn b64(bytes: Vec<u8>) -> Sequence {
    Sequence::from(Atomic::Base64Binary(bytes.into()))
}

fn bin_arg<'a>(c: &'a Call<'_, '_, '_>, i: usize) -> Option<&'a [u8]> {
    match c.atomic(i)? {
        Atomic::Base64Binary(b) | Atomic::HexBinary(b) => Some(b),
        _ => None,
    }
}

fn parse_order(s: &str) -> Result<bool> {
    match s {
        "most-significant-first" | "big-endian" | "BE" => Ok(true),
        "least-significant-first" | "little-endian" | "LE" => Ok(false),
        _ => Err(bin_err(
            "unknown-significance-order",
            format!("unknown octet order '{s}'"),
        )),
    }
}

fn check_slice(
    len: usize,
    offset: i64,
    size: Option<i64>,
) -> Result<(usize, usize)> {
    if offset < 0 {
        return Err(bin_err("index-out-of-range", "negative offset"));
    }
    let start = usize::try_from(offset)
        .map_err(|_| bin_err("index-out-of-range", "offset too large"))?;
    if start > len {
        return Err(bin_err("index-out-of-range", "offset beyond length"));
    }
    let count = match size {
        None => len - start,
        Some(n) if n < 0 => {
            return Err(bin_err("negative-size", "negative size"));
        }
        Some(n) => {
            let sz = usize::try_from(n).map_err(|_| {
                bin_err("index-out-of-range", "size too large")
            })?;
            if start.checked_add(sz).is_none_or(|e| e > len) {
                return Err(bin_err(
                    "index-out-of-range",
                    "offset + size beyond length",
                ));
            }
            sz
        }
    };
    Ok((start, count))
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Encoding {
    Utf8,
    Utf16,
    Utf16Be,
    Utf16Le,
    UsAscii,
    Iso8859_1,
}

impl Encoding {
    pub(crate) fn parse(name: &str) -> Result<Self> {
        match name.to_ascii_lowercase().as_str() {
            "utf-8" | "utf8" => Ok(Self::Utf8),
            "utf-16" | "utf16" => Ok(Self::Utf16),
            "utf-16be" | "utf16be" => Ok(Self::Utf16Be),
            "utf-16le" | "utf16le" => Ok(Self::Utf16Le),
            "us-ascii" | "ascii" => Ok(Self::UsAscii),
            "iso-8859-1" | "latin1" | "latin-1" => Ok(Self::Iso8859_1),
            _ => Err(bin_err(
                "unknown-encoding",
                format!("unknown encoding '{name}'"),
            )),
        }
    }

    fn canonical(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf16 => "UTF-16",
            Self::Utf16Be => "UTF-16BE",
            Self::Utf16Le => "UTF-16LE",
            Self::UsAscii => "US-ASCII",
            Self::Iso8859_1 => "ISO-8859-1",
        }
    }
}

pub(crate) fn encode_str(s: &str, enc: Encoding) -> Result<Vec<u8>> {
    match enc {
        Encoding::Utf8 => Ok(s.as_bytes().to_vec()),
        Encoding::Utf16 | Encoding::Utf16Be => {
            let mut out = Vec::with_capacity(s.len() * 2);
            for u in s.encode_utf16() {
                out.extend_from_slice(&u.to_be_bytes());
            }
            Ok(out)
        }
        Encoding::Utf16Le => {
            let mut out = Vec::with_capacity(s.len() * 2);
            for u in s.encode_utf16() {
                out.extend_from_slice(&u.to_le_bytes());
            }
            Ok(out)
        }
        Encoding::UsAscii => {
            let mut out = Vec::with_capacity(s.len());
            for ch in s.chars() {
                if ch as u32 > 0x7F {
                    return Err(bin_err(
                        "conversion-error",
                        format!(
                            "character U+{:04X} not in US-ASCII",
                            ch as u32
                        ),
                    ));
                }
                out.push(ch as u8);
            }
            Ok(out)
        }
        Encoding::Iso8859_1 => {
            let mut out = Vec::with_capacity(s.len());
            for ch in s.chars() {
                if ch as u32 > 0xFF {
                    return Err(bin_err(
                        "conversion-error",
                        format!(
                            "character U+{:04X} not in ISO-8859-1",
                            ch as u32
                        ),
                    ));
                }
                out.push(ch as u8);
            }
            Ok(out)
        }
    }
}

pub(crate) fn decode_bytes(bytes: &[u8], enc: Encoding) -> Result<String> {
    match enc {
        Encoding::Utf8 => {
            let slice =
                bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
            core::str::from_utf8(slice).map(String::from).map_err(|_| {
                bin_err("conversion-error", "invalid UTF-8 sequence")
            })
        }
        Encoding::Utf16 => {
            if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
                decode_utf16(rest, true)
            } else if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
                decode_utf16(rest, false)
            } else {
                decode_utf16(bytes, true)
            }
        }
        Encoding::Utf16Be => {
            let rest = bytes.strip_prefix(&[0xFE, 0xFF]).unwrap_or(bytes);
            decode_utf16(rest, true)
        }
        Encoding::Utf16Le => {
            let rest = bytes.strip_prefix(&[0xFF, 0xFE]).unwrap_or(bytes);
            decode_utf16(rest, false)
        }
        Encoding::UsAscii => {
            if !bytes.iter().all(|&b| b <= 0x7F) {
                return Err(bin_err(
                    "conversion-error",
                    "non-ASCII byte in US-ASCII input",
                ));
            }
            Ok(bytes.iter().map(|&b| b as char).collect())
        }
        Encoding::Iso8859_1 => Ok(bytes.iter().map(|&b| b as char).collect()),
    }
}

fn decode_utf16(bytes: &[u8], big_endian: bool) -> Result<String> {
    if !bytes.len().is_multiple_of(2) {
        return Err(bin_err(
            "conversion-error",
            "odd byte count in UTF-16 input",
        ));
    }
    let units = bytes.chunks_exact(2).map(|c| {
        if big_endian {
            u16::from_be_bytes([c[0], c[1]])
        } else {
            u16::from_le_bytes([c[0], c[1]])
        }
    });
    char::decode_utf16(units)
        .collect::<core::result::Result<String, _>>()
        .map_err(|_| bin_err("conversion-error", "invalid UTF-16 sequence"))
}

fn infer_encoding(
    bytes: &[u8],
    fallback: Encoding,
    fallback_raw: &str,
) -> (String, usize) {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF])
        && matches!(fallback, Encoding::Utf8)
    {
        return ("UTF-8".into(), 3);
    }
    if bytes.starts_with(&[0xFE, 0xFF])
        && matches!(
            fallback,
            Encoding::Utf8 | Encoding::Utf16 | Encoding::Utf16Be
        )
    {
        return ("UTF-16BE".into(), 2);
    }
    if bytes.starts_with(&[0xFF, 0xFE])
        && matches!(
            fallback,
            Encoding::Utf8 | Encoding::Utf16 | Encoding::Utf16Le
        )
    {
        return ("UTF-16LE".into(), 2);
    }
    if matches!(fallback, Encoding::Utf16) {
        return ("UTF-16BE".into(), 0);
    }
    if fallback == Encoding::Utf8 {
        (fallback.canonical().into(), 0)
    } else {
        (fallback_raw.into(), 0)
    }
}

/// Parses a string of digits in base 2, 8, or 16, ignoring `' '` and
/// `'_'` separators and left-padding the most significant octet with
/// zeros when the bit length is not a multiple of 8.
fn parse_radix(s: &str, bits_per_digit: u32, radix: u32) -> Result<Vec<u8>> {
    let digits: Vec<u32> = s
        .chars()
        .filter(|&ch| ch != ' ' && ch != '_')
        .map(|ch| {
            ch.to_digit(radix).ok_or_else(|| {
                bin_err(
                    "non-numeric-character",
                    format!("invalid base-{radix} character '{ch}'"),
                )
            })
        })
        .collect::<Result<Vec<_>>>()?;
    if digits.is_empty() {
        return Ok(Vec::new());
    }
    let total_bits = digits.len() * bits_per_digit as usize;
    let pad_bits = (8 - (total_bits % 8)) % 8;
    let mut out = vec![0u8; (total_bits + pad_bits) / 8];
    let mut bit_pos = pad_bits;
    for digit in digits {
        for shift in (0..bits_per_digit).rev() {
            let bit = ((digit >> shift) & 1) as u8;
            let byte_idx = bit_pos / 8;
            let bit_off = 7 - (bit_pos % 8);
            out[byte_idx] |= bit << bit_off;
            bit_pos += 1;
        }
    }
    // EXPath Binary: octal("000") -> 0x00, octal("007") -> 0x07.
    if radix == 8 && out.len() > 1 && out[0] == 0 && pad_bits >= 6 {
        out.remove(0);
    }
    Ok(out)
}

fn from_base64url(s: &str) -> Result<Vec<u8>> {
    let mut clean = Vec::with_capacity(s.len());
    for b in s.bytes() {
        if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            continue;
        }
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            b'=' => 255,
            _ => {
                return Err(bin_err(
                    "conversion-error",
                    format!("invalid base64url character '{}'", b as char),
                ));
            }
        };
        clean.push(v);
    }
    // Strip trailing padding.
    while clean.last() == Some(&255) {
        clean.pop();
    }
    if clean.contains(&255) || clean.len() % 4 == 1 {
        return Err(bin_err(
            "conversion-error",
            "invalid base64url padding or length",
        ));
    }
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    for chunk in clean.chunks(4) {
        let b0 = chunk[0];
        let b1 = chunk[1];
        out.push((b0 << 2) | (b1 >> 4));
        if chunk.len() == 2 && (b1 & 0x0F) != 0 {
            return Err(bin_err(
                "conversion-error",
                "non-zero trailing bits in base64url",
            ));
        }
        if chunk.len() > 2 {
            let b2 = chunk[2];
            out.push((b1 << 4) | (b2 >> 2));
            if chunk.len() == 3 && (b2 & 0x03) != 0 {
                return Err(bin_err(
                    "conversion-error",
                    "non-zero trailing bits in base64url",
                ));
            }
            if chunk.len() > 3 {
                out.push((b2 << 6) | chunk[3]);
            }
        }
    }
    Ok(out)
}

fn to_base64url(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((bytes.len() * 4).div_ceil(3));
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        out.push(TABLE[(b0 >> 2) as usize] as char);
        if chunk.len() == 1 {
            out.push(TABLE[((b0 & 0x03) << 4) as usize] as char);
        } else {
            let b1 = chunk[1];
            out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
            if chunk.len() == 2 {
                out.push(TABLE[((b1 & 0x0F) << 2) as usize] as char);
            } else {
                let b2 = chunk[2];
                out.push(
                    TABLE[(((b1 & 0x0F) << 2) | (b2 >> 6)) as usize] as char,
                );
                out.push(TABLE[(b2 & 0x3F) as usize] as char);
            }
        }
    }
    out
}

fn find_bytes(haystack: &[u8], offset: usize, needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(offset);
    }
    haystack[offset..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|pos| offset + pos)
}

fn shift_bytes(bytes: &[u8], by: i64) -> Vec<u8> {
    let len = bytes.len();
    if len == 0 || by == 0 {
        return bytes.to_vec();
    }
    let total_bits = len as i128 * 8;
    if (by as i128).abs() >= total_bits {
        return vec![0u8; len];
    }
    let mut out = vec![0u8; len];
    if by > 0 {
        let s = by as usize;
        let byte_s = s / 8;
        let bit_s = s % 8;
        for (i, slot) in out.iter_mut().enumerate() {
            let src = i + byte_s;
            if src < len {
                let mut v = bytes[src] << bit_s;
                if bit_s > 0 && src + 1 < len {
                    v |= bytes[src + 1] >> (8 - bit_s);
                }
                *slot = v;
            }
        }
    } else {
        let s = (-by) as usize;
        let byte_s = s / 8;
        let bit_s = s % 8;
        for (i, slot) in out.iter_mut().enumerate() {
            if i >= byte_s {
                let src = i - byte_s;
                let mut v = bytes[src] >> bit_s;
                if bit_s > 0 && src > 0 {
                    v |= bytes[src - 1] << (8 - bit_s);
                }
                *slot = v;
            }
        }
    }
    out
}

fn rotate_bytes(bytes: &[u8], by: i64) -> Vec<u8> {
    let len = bytes.len();
    if len == 0 {
        return Vec::new();
    }
    let total_bits = len as i128 * 8;
    let r = (by as i128).rem_euclid(total_bits) as usize;
    if r == 0 {
        return bytes.to_vec();
    }
    let byte_r = r / 8;
    let bit_r = r % 8;
    let mut out = vec![0u8; len];
    for (i, slot) in out.iter_mut().enumerate() {
        let s0 = (i + byte_r) % len;
        let s1 = (s0 + 1) % len;
        *slot = if bit_r == 0 {
            bytes[s0]
        } else {
            (bytes[s0] << bit_r) | (bytes[s1] >> (8 - bit_r))
        };
    }
    out
}

/// Converts a big-endian unsigned byte slice into a decimal string.
fn be_unsigned_to_decimal(bytes: &[u8]) -> String {
    let mut digits = vec![0u8];
    for &byte in bytes {
        let mut carry = byte as u32;
        for d in &mut digits {
            let v = (*d as u32) * 256 + carry;
            *d = (v % 10) as u8;
            carry = v / 10;
        }
        while carry > 0 {
            digits.push((carry % 10) as u8);
            carry /= 10;
        }
    }
    let mut s = String::with_capacity(digits.len());
    for d in digits.into_iter().rev() {
        s.push((b'0' + d) as char);
    }
    s
}

/// Converts a big-endian two's-complement byte slice into an `Integer`.
fn unpack_be_signed(bytes: &[u8]) -> Integer {
    if bytes.is_empty() {
        return Integer::Small(0);
    }
    if bytes.len() <= 8 {
        let sign = if bytes[0] & 0x80 != 0 { 0xFF } else { 0x00 };
        let mut buf = [sign; 8];
        buf[8 - bytes.len()..].copy_from_slice(bytes);
        return Integer::Small(i64::from_be_bytes(buf));
    }
    if bytes[0] & 0x80 == 0 {
        let dec = be_unsigned_to_decimal(bytes);
        return Integer::parse(&dec).unwrap_or(Integer::Small(0));
    }
    // Two's complement negate: invert bits and add 1.
    let mut mag: Vec<u8> = bytes.iter().map(|&b| !b).collect();
    let mut carry = 1u16;
    for b in mag.iter_mut().rev() {
        let v = *b as u16 + carry;
        *b = v as u8;
        carry = v >> 8;
    }
    let dec = format!("-{}", be_unsigned_to_decimal(&mag));
    Integer::parse(&dec).unwrap_or(Integer::Small(0))
}

/// Converts a big-endian unsigned byte slice into an `Integer`.
fn unpack_be_unsigned(bytes: &[u8]) -> Integer {
    if bytes.is_empty() {
        return Integer::Small(0);
    }
    let dec = be_unsigned_to_decimal(bytes);
    Integer::parse(&dec).unwrap_or(Integer::Small(0))
}

/// Encodes an `Integer` into `size` big-endian two's-complement bytes.
fn pack_be_int(int: &Integer, size: usize) -> Vec<u8> {
    if size == 0 {
        return Vec::new();
    }
    let text = int.to_string();
    let (neg, digits_str) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.as_str()),
    };
    let mut dec: Vec<u8> = digits_str.bytes().map(|b| b - b'0').collect();
    let mut mag = Vec::with_capacity(size);
    while dec.iter().any(|&d| d != 0) && mag.len() < size {
        let mut rem = 0u32;
        for d in &mut dec {
            let v = rem * 10 + *d as u32;
            *d = (v / 256) as u8;
            rem = v % 256;
        }
        mag.push(rem as u8);
    }
    mag.resize(size, 0);
    mag.reverse();
    if neg {
        for b in &mut mag {
            *b = !*b;
        }
        let mut carry = 1u16;
        for b in mag.iter_mut().rev() {
            let v = *b as u16 + carry;
            *b = v as u8;
            carry = v >> 8;
        }
    }
    mag
}

fn require_int_arg(c: &Call<'_, '_, '_>, i: usize) -> Result<i64> {
    c.integer(i)
        .ok_or_else(|| Error::new(ErrorCode::Xpty0004, "expected xs:integer"))
}

pub(super) fn call(name: &str, c: &Call<'_, '_, '_>) -> Result<Sequence> {
    match name {
        "hex" => {
            let Some(s) = c.string(0) else {
                return Ok(Sequence::empty());
            };
            Ok(b64(parse_radix(&s, 4, 16)?))
        }
        "bin" => {
            let Some(s) = c.string(0) else {
                return Ok(Sequence::empty());
            };
            Ok(b64(parse_radix(&s, 1, 2)?))
        }
        "octal" => {
            let Some(s) = c.string(0) else {
                return Ok(Sequence::empty());
            };
            Ok(b64(parse_radix(&s, 3, 8)?))
        }
        "to-octets" => {
            let Some(bytes) = bin_arg(c, 0) else {
                return Ok(Sequence::empty());
            };
            Ok(bytes
                .iter()
                .map(|&b| Item::from(Atomic::integer(b as i64)))
                .collect())
        }
        "from-octets" => {
            let mut out = Vec::with_capacity(c.vals[0].len());
            for item in c.vals[0].iter() {
                let Some(Atomic::Integer(n)) = item.as_atomic() else {
                    return Err(Error::new(
                        ErrorCode::Xpty0004,
                        "expected xs:integer",
                    ));
                };
                let v = n.as_i64().ok_or_else(|| {
                    bin_err("octet-out-of-range", "octet outside 0..=255")
                })?;
                if !(0..=255).contains(&v) {
                    return Err(bin_err(
                        "octet-out-of-range",
                        format!("octet {v} outside 0..=255"),
                    ));
                }
                out.push(v as u8);
            }
            Ok(b64(out))
        }
        "from-base64url" => {
            let Some(s) = c.string(0) else {
                return Ok(Sequence::empty());
            };
            Ok(b64(from_base64url(&s)?))
        }
        "to-base64url" => {
            let Some(bytes) = bin_arg(c, 0) else {
                return Ok(Sequence::empty());
            };
            Ok(Sequence::from(Atomic::string(&to_base64url(bytes))))
        }
        "length" => {
            let len = bin_arg(c, 0).map_or(0, <[u8]>::len);
            Ok(Sequence::from(Atomic::integer(len as i64)))
        }
        "part" => {
            let Some(bytes) = bin_arg(c, 0) else {
                return Ok(Sequence::empty());
            };
            let offset = require_int_arg(c, 1)?;
            let size = c.integer(2);
            let (start, count) = check_slice(bytes.len(), offset, size)?;
            Ok(b64(bytes[start..start + count].to_vec()))
        }
        "join" => {
            let mut out = Vec::new();
            for item in c.vals[0].iter() {
                match item.as_atomic() {
                    Some(Atomic::Base64Binary(b) | Atomic::HexBinary(b)) => {
                        out.extend_from_slice(b);
                    }
                    _ => {
                        return Err(Error::new(
                            ErrorCode::Xpty0004,
                            "expected binary value",
                        ));
                    }
                }
            }
            Ok(b64(out))
        }
        "insert-before" => {
            let Some(bytes) = bin_arg(c, 0) else {
                return Ok(Sequence::empty());
            };
            let offset = require_int_arg(c, 1)?;
            let (start, _) = check_slice(bytes.len(), offset, None)?;
            let extra = bin_arg(c, 2).unwrap_or(&[]);
            let mut out = Vec::with_capacity(bytes.len() + extra.len());
            out.extend_from_slice(&bytes[..start]);
            out.extend_from_slice(extra);
            out.extend_from_slice(&bytes[start..]);
            Ok(b64(out))
        }
        "pad-left" | "pad-right" => {
            let Some(bytes) = bin_arg(c, 0) else {
                return Ok(Sequence::empty());
            };
            let size = require_int_arg(c, 1)?;
            if size < 0 {
                return Err(bin_err("negative-size", "negative pad size"));
            }
            let octet = c.integer(2).unwrap_or(0);
            if !(0..=255).contains(&octet) {
                return Err(bin_err(
                    "octet-out-of-range",
                    format!("octet {octet} outside 0..=255"),
                ));
            }
            let pad_len = usize::try_from(size)
                .map_err(|_| bin_err("negative-size", "pad size too large"))?;
            let mut out = Vec::with_capacity(bytes.len() + pad_len);
            if name == "pad-left" {
                out.resize(pad_len, octet as u8);
                out.extend_from_slice(bytes);
            } else {
                out.extend_from_slice(bytes);
                out.resize(bytes.len() + pad_len, octet as u8);
            }
            Ok(b64(out))
        }
        "find" => {
            let Some(bytes) = bin_arg(c, 0) else {
                return Ok(Sequence::empty());
            };
            let offset = require_int_arg(c, 1)?;
            let (start, _) = check_slice(bytes.len(), offset, None)?;
            let needle = bin_arg(c, 2).unwrap_or(&[]);
            match find_bytes(bytes, start, needle) {
                Some(pos) => Ok(Sequence::from(Atomic::integer(pos as i64))),
                None => Ok(Sequence::empty()),
            }
        }
        "encode-string" => {
            let Some(s) = c.string(0) else {
                return Ok(Sequence::empty());
            };
            let enc = Encoding::parse(
                &c.string(1).unwrap_or_else(|| "UTF-8".into()),
            )?;
            Ok(b64(encode_str(&s, enc)?))
        }
        "decode-string" => {
            let Some(bytes) = bin_arg(c, 0) else {
                return Ok(Sequence::empty());
            };
            let enc = Encoding::parse(
                &c.string(1).unwrap_or_else(|| "UTF-8".into()),
            )?;
            let offset = c.integer(2).unwrap_or(0);
            let size = c.integer(3);
            let (start, count) = check_slice(bytes.len(), offset, size)?;
            Ok(Sequence::from(Atomic::string(&decode_bytes(
                &bytes[start..start + count],
                enc,
            )?)))
        }
        "infer-encoding" => {
            let Some(bytes) = bin_arg(c, 0) else {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    "expected binary value",
                ));
            };
            let raw = c.string(1).unwrap_or_else(|| "UTF-8".into());
            let fallback = Encoding::parse(&raw)?;
            let (enc, offset) = infer_encoding(bytes, fallback, &raw);
            let mut map = XdmMap::new();
            map.insert(
                Atomic::string("encoding"),
                Sequence::from(Atomic::string(&enc)),
            );
            map.insert(
                Atomic::string("offset"),
                Sequence::from(Atomic::integer(offset as i64)),
            );
            Ok(Sequence::one(Item::from(map)))
        }
        "pack-double" => {
            let Some(Atomic::Double(d)) = c.atomic(0) else {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    "expected xs:double",
                ));
            };
            let be = parse_order(
                &c.string(1)
                    .unwrap_or_else(|| "most-significant-first".into()),
            )?;
            let bytes = if be { d.to_be_bytes() } else { d.to_le_bytes() };
            Ok(b64(bytes.to_vec()))
        }
        "pack-float" => {
            let Some(Atomic::Float(f)) = c.atomic(0) else {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    "expected xs:float",
                ));
            };
            let be = parse_order(
                &c.string(1)
                    .unwrap_or_else(|| "most-significant-first".into()),
            )?;
            let bytes = if be { f.to_be_bytes() } else { f.to_le_bytes() };
            Ok(b64(bytes.to_vec()))
        }
        "pack-integer" => {
            let Some(Atomic::Integer(n)) = c.atomic(0) else {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    "expected xs:integer",
                ));
            };
            let size_i = require_int_arg(c, 1)?;
            if size_i < 0 {
                return Err(bin_err("negative-size", "negative integer size"));
            }
            let size = usize::try_from(size_i)
                .map_err(|_| bin_err("negative-size", "size too large"))?;
            let be = parse_order(
                &c.string(2)
                    .unwrap_or_else(|| "most-significant-first".into()),
            )?;
            let mut bytes = pack_be_int(n, size);
            if !be {
                bytes.reverse();
            }
            Ok(b64(bytes))
        }
        "unpack-double" => {
            let Some(bytes) = bin_arg(c, 0) else {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    "expected binary value",
                ));
            };
            let offset = require_int_arg(c, 1)?;
            let (start, _) = check_slice(bytes.len(), offset, Some(8))?;
            let be = parse_order(
                &c.string(2)
                    .unwrap_or_else(|| "most-significant-first".into()),
            )?;
            let arr: [u8; 8] = bytes[start..start + 8].try_into().unwrap();
            let d = if be {
                f64::from_be_bytes(arr)
            } else {
                f64::from_le_bytes(arr)
            };
            let d = if d.is_nan() { f64::NAN } else { d };
            Ok(Sequence::from(Atomic::Double(d)))
        }
        "unpack-float" => {
            let Some(bytes) = bin_arg(c, 0) else {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    "expected binary value",
                ));
            };
            let offset = require_int_arg(c, 1)?;
            let (start, _) = check_slice(bytes.len(), offset, Some(4))?;
            let be = parse_order(
                &c.string(2)
                    .unwrap_or_else(|| "most-significant-first".into()),
            )?;
            let arr: [u8; 4] = bytes[start..start + 4].try_into().unwrap();
            let f = if be {
                f32::from_be_bytes(arr)
            } else {
                f32::from_le_bytes(arr)
            };
            let f = if f.is_nan() { f32::NAN } else { f };
            Ok(Sequence::from(Atomic::Float(f)))
        }
        "unpack-integer" | "unpack-unsigned-integer" => {
            let Some(bytes) = bin_arg(c, 0) else {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    "expected binary value",
                ));
            };
            let offset = require_int_arg(c, 1)?;
            let size = require_int_arg(c, 2)?;
            let (start, count) = check_slice(bytes.len(), offset, Some(size))?;
            let be = parse_order(
                &c.string(3)
                    .unwrap_or_else(|| "most-significant-first".into()),
            )?;
            let mut slice = bytes[start..start + count].to_vec();
            if !be {
                slice.reverse();
            }
            let int = if name == "unpack-integer" {
                unpack_be_signed(&slice)
            } else {
                unpack_be_unsigned(&slice)
            };
            Ok(Sequence::from(Atomic::Integer(int)))
        }
        "or" | "xor" | "and" => {
            let (Some(a), Some(b)) = (bin_arg(c, 0), bin_arg(c, 1)) else {
                return Ok(Sequence::empty());
            };
            if a.len() != b.len() {
                return Err(bin_err(
                    "differing-length-arguments",
                    "arguments have different lengths",
                ));
            }
            let out: Vec<u8> = a
                .iter()
                .zip(b)
                .map(|(&x, &y)| match name {
                    "or" => x | y,
                    "xor" => x ^ y,
                    _ => x & y,
                })
                .collect();
            Ok(b64(out))
        }
        "not" => {
            let Some(a) = bin_arg(c, 0) else {
                return Ok(Sequence::empty());
            };
            Ok(b64(a.iter().map(|&x| !x).collect()))
        }
        "shift" => {
            let Some(a) = bin_arg(c, 0) else {
                return Ok(Sequence::empty());
            };
            let by = require_int_arg(c, 1)?;
            Ok(b64(shift_bytes(a, by)))
        }
        "rotate" => {
            let Some(a) = bin_arg(c, 0) else {
                return Ok(Sequence::empty());
            };
            let by = require_int_arg(c, 1)?;
            Ok(b64(rotate_bytes(a, by)))
        }
        "is-bit-set" => {
            let Some(a) = bin_arg(c, 0) else {
                return Ok(Sequence::empty());
            };
            let bit = require_int_arg(c, 1)?;
            let total_bits = a.len() as i64 * 8;
            if bit < 0 || bit >= total_bits {
                return Err(bin_err(
                    "index-out-of-range",
                    format!("bit index {bit} out of range 0..{total_bits}"),
                ));
            }
            let byte = a[(bit / 8) as usize];
            let set = (byte >> (7 - (bit % 8))) & 1 != 0;
            Ok(Sequence::from(Atomic::boolean(set)))
        }
        "set-bits" => {
            let Some(a) = bin_arg(c, 0) else {
                return Ok(Sequence::empty());
            };
            let Some(Atomic::Boolean(value)) = c.atomic(2) else {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    "expected xs:boolean",
                ));
            };
            let mut out = a.to_vec();
            let total_bits = out.len() as i64 * 8;
            for item in c.vals[1].iter() {
                let Some(Atomic::Integer(n)) = item.as_atomic() else {
                    return Err(Error::new(
                        ErrorCode::Xpty0004,
                        "expected xs:integer",
                    ));
                };
                let bit = n.as_i64().unwrap_or(-1);
                if bit < 0 || bit >= total_bits {
                    return Err(bin_err(
                        "index-out-of-range",
                        format!(
                            "bit index {bit} out of range 0..{total_bits}"
                        ),
                    ));
                }
                let idx = (bit / 8) as usize;
                let mask = 1u8 << (7 - (bit % 8));
                if *value {
                    out[idx] |= mask;
                } else {
                    out[idx] &= !mask;
                }
            }
            Ok(b64(out))
        }
        "count-bits-set" => {
            let Some(a) = bin_arg(c, 0) else {
                return Ok(Sequence::empty());
            };
            let count: u32 = a.iter().map(|b| b.count_ones()).sum();
            Ok(Sequence::from(Atomic::integer(count as i64)))
        }
        _ => Err(Error::new(
            ErrorCode::Xpst0017,
            format!("unknown function bin:{name}"),
        )),
    }
}
