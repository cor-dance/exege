// src/xpath/json.rs
//
// Zero-dependency no_std JSON for fn:parse-json and its relatives
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Pure `no_std + alloc` RFC 8259 JSON for the W3C XPath and XQuery
//! Functions and Operators 4.0 draft, §17.5.
//!
//! [`parse`] reads JSON text into a [`Json`] tree. `fn:parse-json`
//! turns that tree into maps and arrays ([`to_sequence`]), and
//! `fn:json-to-xml` into a document in the `fn` namespace
//! ([`to_document`]). [`xml_to_json`] goes back from such a tree to
//! JSON text.
//!
//! | Option | Effect while parsing |
//! |---|---|
//! | `liberal` | Accepted. The parser stays strict, which §17.5.1 allows |
//! | `duplicates` | `reject` raises FOJS0003; `use-first` and `use-last` keep one entry; `retain` keeps all (`json-to-xml` only) |
//! | `escape` | Strings keep JSON escapes for special characters, below |
//! | `fallback` | Called with the escape as written (`\uFFFF`) for each character XML cannot hold. The default gives U+FFFD |
//!
//! With `escape`, the special characters are those below U+0020,
//! U+007F to U+009F, the backslash, and anything XML cannot hold.
//! They are written as a two-character escape where JSON has one,
//! otherwise as `\uHHHH` with uppercase hex. Every other character
//! is unescaped, even if the input escaped it, so equal strings
//! compare equal when checking for duplicate keys.

use crate::xdm::lexical::{is_ws, is_xml_char};
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use exi::dom::{Document, NodeId};
use exi::strings::GlobalStrings;

use crate::xdm::{
    Atomic, Item, Sequence, TreeView, XdmArray, XdmMap, XdmNodeKind,
};
use crate::{Error, ErrorCode, Result};

const MAX_JSON_DEPTH: usize = 256;

/// The `fn` namespace that `json-to-xml` writes and `xml-to-json`
/// reads.
const FN_NS: &str = "http://www.w3.org/2005/xpath-functions";

/// What to do with repeated keys in a JSON object.
///
/// ```
/// use exege::xpath::json::Duplicates;
/// assert_eq!(Duplicates::from_name("use-last"), Some(Duplicates::UseLast));
/// assert_eq!(Duplicates::from_name("other"), None);
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Duplicates {
    /// Raise FOJS0003.
    Reject,
    /// Keep the first entry.
    UseFirst,
    /// Keep the last entry.
    UseLast,
    /// Keep every entry, in order (`fn:json-to-xml` only).
    Retain,
}

impl Duplicates {
    /// Reads the option value used by `parse-json` and `json-to-xml`.
    ///
    /// ```
    /// use exege::xpath::json::Duplicates;
    /// assert_eq!(Duplicates::from_name("reject"), Some(Duplicates::Reject));
    /// ```
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "reject" => Duplicates::Reject,
            "use-first" => Duplicates::UseFirst,
            "use-last" => Duplicates::UseLast,
            "retain" => Duplicates::Retain,
            _ => return None,
        })
    }
}

/// Options shared by `parse-json`, `json-doc` and `json-to-xml`.
///
/// ```
/// use exege::xpath::json::{Duplicates, JsonOptions};
/// let opts = JsonOptions::default();
/// assert_eq!(opts.duplicates, Duplicates::UseFirst);
/// assert!(!opts.escape);
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct JsonOptions {
    /// Accept JSON beyond RFC 8259. The parser stays strict.
    pub liberal: bool,
    /// How repeated keys are handled.
    pub duplicates: Duplicates,
    /// Keep JSON escapes for special characters in strings.
    pub escape: bool,
    /// Takes U+0001 to U+001F as characters, as XPath 4.0 does, and
    /// not only those XML 1.0 has.
    pub controls: bool,
}

impl Default for JsonOptions {
    fn default() -> Self {
        JsonOptions {
            liberal: false,
            duplicates: Duplicates::UseFirst,
            escape: false,
            controls: false,
        }
    }
}

/// A parsed JSON value.
///
/// Numbers keep their text: `parse-json` makes an `xs:double` of it,
/// while `json-to-xml` writes it as it was. Object entries stay in
/// input order.
///
/// ```
/// use exege::xpath::json::{Json, JsonOptions, parse};
/// let opts = JsonOptions::default();
/// let json = parse("[1.50, null]", &opts, &mut |_| unreachable!())?;
/// assert_eq!(
///     json,
///     Json::Array(vec![Json::Number("1.50".into()), Json::Null])
/// );
/// # Ok::<(), exege::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Boolean(bool),
    Number(String),
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

/// Parses a JSON text into an XDM 4.0 [`Sequence`] with default
/// options.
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
    let json = parse(input, &JsonOptions::default(), &mut |_| {
        Ok(String::from("\u{FFFD}"))
    })?;
    to_sequence(&json, &mut double_value, &Sequence::empty())
}

/// The default `number-parser` of `fn:parse-json`: the number as an
/// `xs:double`.
///
/// ```
/// use exege::xdm::Atomic;
/// use exege::xpath::json::double_value;
/// let seq = double_value("1e2")?;
/// assert_eq!(seq.first().unwrap().as_atomic(), Some(&Atomic::double(100.0)));
/// # Ok::<(), exege::Error>(())
/// ```
pub fn double_value(text: &str) -> Result<Sequence> {
    let v = text
        .parse::<f64>()
        .map_err(|_| Error::new(ErrorCode::Fojs0001, "invalid JSON number"))?;
    Ok(Sequence::from(Atomic::double(v)))
}

/// Parses JSON text. `fallback` gets each escape (as written) of a
/// character XML cannot hold, and returns its replacement. A character
/// that is not escaped gets an escape for this. It is not called when
/// `options.escape` is set.
///
/// ```
/// use exege::xpath::json::{Json, JsonOptions, parse};
/// let mut fallback = |s: &str| Ok(s.to_lowercase());
/// let opts = JsonOptions::default();
/// let json = parse(r#""\uFFFF""#, &opts, &mut fallback)?;
/// assert_eq!(json, Json::String(r"\uffff".into()));
/// # Ok::<(), exege::Error>(())
/// ```
pub fn parse(
    input: &str,
    options: &JsonOptions,
    fallback: &mut dyn FnMut(&str) -> Result<String>,
) -> Result<Json> {
    // §17.5.1: an initial byte order mark is ignored.
    let input = input.strip_prefix('\u{FEFF}').unwrap_or(input);
    let mut p = Parser {
        bytes: input.as_bytes(),
        pos: 0,
        depth: 0,
        options,
        fallback,
    };
    let val = p.value()?;
    p.skip_ws();
    if p.pos != p.bytes.len() {
        return Err(p.err("trailing characters after JSON value"));
    }
    Ok(val)
}

/// Turns a [`Json`] tree into XDM values for `fn:parse-json`.
/// `number` makes the value of each number from its text, and `null`
/// stands for each JSON `null`.
///
/// ```
/// use exege::xdm::{Atomic, Sequence};
/// use exege::xpath::json::{Json, double_value, to_sequence};
/// let seq = to_sequence(
///     &Json::Number("2".into()),
///     &mut double_value,
///     &Sequence::empty(),
/// )?;
/// assert_eq!(seq.first().unwrap().as_atomic(), Some(&Atomic::double(2.0)));
/// # Ok::<(), exege::Error>(())
/// ```
pub fn to_sequence(
    json: &Json,
    number: &mut dyn FnMut(&str) -> Result<Sequence>,
    null: &Sequence,
) -> Result<Sequence> {
    Ok(match json {
        Json::Null => null.clone(),
        Json::Boolean(b) => Sequence::from(Atomic::boolean(*b)),
        Json::Number(text) => number(text)?,
        Json::String(s) => Sequence::from(Atomic::string(s)),
        Json::Array(members) => {
            let mut out = Vec::with_capacity(members.len());
            for m in members {
                out.push(to_sequence(m, number, null)?);
            }
            Sequence::one(Item::from(XdmArray::from_members(out)))
        }
        Json::Object(entries) => {
            let mut map = XdmMap::new();
            for (k, v) in entries {
                map.insert(Atomic::string(k), to_sequence(v, number, null)?);
            }
            Sequence::one(Item::from(map))
        }
    })
}

/// Builds the `fn:json-to-xml` document for a [`Json`] tree (F&O 4.0
/// §17.5.3). With `escape`, strings and keys holding a backslash get
/// `escaped="true"` or `escaped-key="true"`.
///
/// ```
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xpath::json::{Json, to_document};
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let json = Json::Array(vec![Json::Number("1".into())]);
/// let doc = to_document(&json, &strings, false)?;
/// assert_eq!(
///     doc.to_xml()?,
///     concat!(
///         r#"<array xmlns="http://www.w3.org/2005/xpath-functions">"#,
///         "<number>1</number></array>"
///     )
/// );
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
pub fn to_document<'g>(
    json: &Json,
    strings: &'g GlobalStrings,
    escape: bool,
) -> Result<Document<'g>> {
    let mut doc = Document::new(strings);
    let root = element(&mut doc, json, None, escape)?;
    doc.set_root(root)?;
    Ok(doc)
}

fn element(
    doc: &mut Document<'_>,
    json: &Json,
    key: Option<&str>,
    escape: bool,
) -> Result<NodeId> {
    let local = match json {
        Json::Null => "null",
        Json::Boolean(_) => "boolean",
        Json::Number(_) => "number",
        Json::String(_) => "string",
        Json::Array(_) => "array",
        Json::Object(_) => "map",
    };
    let el = doc.new_element((FN_NS, local))?;
    if let Some(key) = key {
        doc.set_attribute(el, "key", key)?;
        if escape && key.contains('\\') {
            doc.set_attribute(el, "escaped-key", "true")?;
        }
    }
    let text = match json {
        Json::Null => None,
        Json::Boolean(b) => Some(if *b { "true" } else { "false" }),
        Json::Number(n) => Some(n.as_str()),
        Json::String(s) => {
            if escape && s.contains('\\') {
                doc.set_attribute(el, "escaped", "true")?;
            }
            Some(s.as_str())
        }
        Json::Array(members) => {
            for m in members {
                let child = element(doc, m, None, escape)?;
                doc.append_child(el, child)?;
            }
            None
        }
        Json::Object(entries) => {
            for (k, v) in entries {
                let child = element(doc, v, Some(k), escape)?;
                doc.append_child(el, child)?;
            }
            None
        }
    };
    if let Some(text) = text.filter(|t| !t.is_empty()) {
        let t = doc.new_text(text);
        doc.append_child(el, t)?;
    }
    Ok(el)
}

/// True for the characters `escape` writes as escapes.
fn is_special(c: u32) -> bool {
    c < 0x20 || (0x7F..=0x9F).contains(&c) || c == 0x5C || !is_xml_char(c)
}

/// Writes `c` as a JSON escape, for `escape` and `xml-to-json`.
fn push_escape(out: &mut String, c: u32) {
    match c {
        0x08 => out.push_str("\\b"),
        0x09 => out.push_str("\\t"),
        0x0A => out.push_str("\\n"),
        0x0C => out.push_str("\\f"),
        0x0D => out.push_str("\\r"),
        0x5C => out.push_str("\\\\"),
        _ => write!(out, "\\u{c:04X}").unwrap(),
    }
}

struct Parser<'a, 'f> {
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
    options: &'a JsonOptions,
    fallback: &'f mut dyn FnMut(&str) -> Result<String>,
}

impl Parser<'_, '_> {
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

    fn value(&mut self) -> Result<Json> {
        match self.peek() {
            Some(b'{') => self.nested(Self::object),
            Some(b'[') => self.nested(Self::array),
            Some(b'"') => Ok(Json::String(self.string()?)),
            Some(b't') => self.literal(b"true", Json::Boolean(true)),
            Some(b'f') => self.literal(b"false", Json::Boolean(false)),
            Some(b'n') => self.literal(b"null", Json::Null),
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => Err(self.err("expected JSON value")),
        }
    }

    fn nested(&mut self, f: fn(&mut Self) -> Result<Json>) -> Result<Json> {
        self.depth += 1;
        if self.depth > MAX_JSON_DEPTH {
            return Err(Error::new(
                ErrorCode::LimitExceeded,
                "JSON nesting limit exceeded",
            ));
        }
        self.pos += 1;
        let v = f(self)?;
        self.depth -= 1;
        Ok(v)
    }

    fn literal(&mut self, word: &[u8], value: Json) -> Result<Json> {
        if self.bytes.get(self.pos..self.pos + word.len()) != Some(word) {
            return Err(self.err("unexpected JSON token"));
        }
        self.pos += word.len();
        Ok(value)
    }

    fn object(&mut self) -> Result<Json> {
        let mut entries: Vec<(String, Json)> = Vec::new();
        let mut seen: BTreeMap<String, usize> = BTreeMap::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Object(entries));
        }
        loop {
            if self.peek() != Some(b'"') {
                return Err(self.err("expected JSON string key"));
            }
            let key = self.string()?;
            if self.peek() != Some(b':') {
                return Err(self.err("expected ':' after JSON key"));
            }
            self.pos += 1;
            let val = self.value()?;
            match (seen.get(&key), self.options.duplicates) {
                (None, _) | (Some(_), Duplicates::Retain) => {
                    seen.insert(key.clone(), entries.len());
                    entries.push((key, val));
                }
                (Some(_), Duplicates::Reject) => {
                    return Err(Error::new(
                        ErrorCode::Fojs0003,
                        format!("duplicate JSON key {key:?}"),
                    ));
                }
                (Some(_), Duplicates::UseFirst) => (),
                (Some(&i), Duplicates::UseLast) => entries[i].1 = val,
            }
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Json::Object(entries));
                }
                _ => {
                    return Err(self.err("expected ',' or '}' in JSON object"));
                }
            }
        }
    }

    fn array(&mut self) -> Result<Json> {
        let mut members = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Array(members));
        }
        loop {
            members.push(self.value()?);
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Json::Array(members));
                }
                _ => return Err(self.err("expected ',' or ']' in JSON array")),
            }
        }
    }

    /// Reads a string. A character is taken as it is, written as an
    /// escape (`escape`), or replaced through `fallback`.
    fn string(&mut self) -> Result<String> {
        self.pos += 1; // '"'
        let mut out = String::new();
        loop {
            let Some(&b) = self.bytes.get(self.pos) else {
                return Err(self.err("unterminated JSON string"));
            };
            match b {
                b'"' => {
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    let start = self.pos;
                    let c = self.escape()?;
                    if self.options.escape && is_special(c) {
                        push_escape(&mut out, c);
                    } else if self.options.escape
                        || is_xml_char(c)
                        || self.options.controls && (1..0x20).contains(&c)
                    {
                        out.push(char::from_u32(c).unwrap());
                    } else {
                        // Escapes are ASCII, so this slice is UTF-8.
                        let written =
                            core::str::from_utf8(&self.bytes[start..self.pos])
                                .unwrap();
                        out.push_str(&(self.fallback)(written)?);
                    }
                }
                0..0x20 => {
                    return Err(self.err("unescaped control character"));
                }
                _ => {
                    // `pos` is on a character boundary of a `str`, so
                    // at most four bytes hold the next character.
                    let end = (self.pos + 4).min(self.bytes.len());
                    let ch =
                        match core::str::from_utf8(&self.bytes[self.pos..end])
                        {
                            Ok(s) => s.chars().next(),
                            Err(e) => core::str::from_utf8(
                                &self.bytes
                                    [self.pos..self.pos + e.valid_up_to()],
                            )
                            .ok()
                            .and_then(|s| s.chars().next()),
                        }
                        .ok_or_else(|| self.err("invalid UTF-8"))?;
                    self.pos += ch.len_utf8();
                    if self.options.escape && is_special(ch as u32) {
                        push_escape(&mut out, ch as u32);
                    } else if is_xml_char(ch as u32) {
                        out.push(ch);
                    } else {
                        // The fallback gets an escape here too.
                        let mut written = String::new();
                        push_escape(&mut written, ch as u32);
                        out.push_str(&(self.fallback)(&written)?);
                    }
                }
            }
        }
    }

    /// Reads one escape and returns its code point. A surrogate pair
    /// gives one code point; a lone surrogate gives itself.
    fn escape(&mut self) -> Result<u32> {
        self.pos += 1; // '\'
        let Some(&esc) = self.bytes.get(self.pos) else {
            return Err(self.err("unterminated escape"));
        };
        self.pos += 1;
        Ok(match esc {
            b'"' => 0x22,
            b'\\' => 0x5C,
            b'/' => 0x2F,
            b'b' => 0x08,
            b'f' => 0x0C,
            b'n' => 0x0A,
            b'r' => 0x0D,
            b't' => 0x09,
            b'u' => {
                let high = self.hex4()?;
                if !(0xD800..=0xDBFF).contains(&high)
                    || self.bytes.get(self.pos..self.pos + 2) != Some(b"\\u")
                {
                    return Ok(high);
                }
                let save = self.pos;
                self.pos += 2;
                let low = self.hex4()?;
                if !(0xDC00..=0xDFFF).contains(&low) {
                    self.pos = save;
                    return Ok(high);
                }
                0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00)
            }
            _ => return Err(self.err("invalid JSON escape")),
        })
    }

    fn hex4(&mut self) -> Result<u32> {
        let digits = self
            .bytes
            .get(self.pos..self.pos + 4)
            .filter(|d| d.iter().all(u8::is_ascii_hexdigit))
            .ok_or_else(|| self.err("invalid \\u escape"))?;
        let s = core::str::from_utf8(digits).unwrap();
        self.pos += 4;
        Ok(u32::from_str_radix(s, 16).unwrap())
    }

    fn digits(&mut self) -> bool {
        let from = self.pos;
        while self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
            self.pos += 1;
        }
        self.pos > from
    }

    fn number(&mut self) -> Result<Json> {
        let start = self.pos;
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        match self.bytes.get(self.pos) {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                self.digits();
            }
            _ => return Err(self.err("invalid JSON number")),
        }
        if self.bytes.get(self.pos) == Some(&b'.') {
            self.pos += 1;
            if !self.digits() {
                return Err(self.err("expected digit after '.'"));
            }
        }
        if matches!(self.bytes.get(self.pos), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !self.digits() {
                return Err(self.err("expected digit in exponent"));
            }
        }
        // Only ASCII was consumed.
        let text = core::str::from_utf8(&self.bytes[start..self.pos]).unwrap();
        Ok(Json::Number(text.into()))
    }
}

/// Writes the JSON for an `fn` namespace tree (`fn:xml-to-json`,
/// F&O 4.0 §17.5.4). `id` is a document or element node in `view`.
///
/// | Element | Output |
/// |---|---|
/// | `map` | Children by `key`; repeated keys raise FOJS0006 |
/// | `array` | Children in order |
/// | `string` | Escaped text; with `escaped="true"`, escapes already present are checked (FOJS0007) and kept |
/// | `number` | Its digits, repaired to JSON form |
/// | `boolean` | `true` or `false` from an `xs:boolean` |
/// | `null` | `null`; content raises FOJS0006 |
///
/// Comments, processing instructions and whitespace between elements
/// are ignored. Attributes in other namespaces are ignored. Anything
/// else outside the schema in §17.5.6 raises FOJS0006.
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xdm::TreeView;
/// use exege::xpath::json::xml_to_json;
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let doc = Document::parse_xml(
///     &strings,
///     br#"<map xmlns="http://www.w3.org/2005/xpath-functions"><number key="a">1e2</number></map>"#,
/// )?;
/// let view = TreeView::new(&doc);
/// let json = xml_to_json(&view, doc.document_node(), false)?;
/// assert_eq!(json, r#"{"a":1e2}"#);
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
pub fn xml_to_json(
    view: &TreeView<'_, '_>,
    id: NodeId,
    indent: bool,
) -> Result<String> {
    xml_to_json_with(view, id, indent, false, true)
}

pub(crate) fn xml_to_json_with(
    view: &TreeView<'_, '_>,
    id: NodeId,
    indent: bool,
    xpath31: bool,
    solidus: bool,
) -> Result<String> {
    let out = String::new();
    let mut w = JsonWriter { view, out, indent, depth: 0, xpath31, solidus };
    let el = match view.kind(id) {
        Some(XdmNodeKind::Document) => {
            let mut els = w.element_children(id)?.into_iter();
            match (els.next(), els.next()) {
                (Some(el), None) => el,
                _ => return Err(invalid("document must hold one element")),
            }
        }
        Some(XdmNodeKind::Element) => id,
        _ => return Err(invalid("expected a document or element node")),
    };
    w.element(el, Parent::Top)?;
    Ok(w.out)
}

fn invalid(msg: &'static str) -> Error {
    Error::new(ErrorCode::Fojs0006, msg)
}

#[derive(Copy, Clone, PartialEq)]
enum Parent {
    Top,
    Map,
    Array,
}

struct JsonWriter<'v, 'd, 'g> {
    xpath31: bool,
    /// Writes `/` as `\/`.
    solidus: bool,
    view: &'v TreeView<'d, 'g>,
    out: String,
    indent: bool,
    depth: usize,
}

impl JsonWriter<'_, '_, '_> {
    /// Element children, failing on text that is not whitespace.
    fn element_children(&self, id: NodeId) -> Result<Vec<NodeId>> {
        let mut out = Vec::new();
        for child in self.view.children(id) {
            match self.view.kind(child) {
                Some(XdmNodeKind::Element) => out.push(child),
                Some(XdmNodeKind::Text)
                    if !self.view.string_value(child).chars().all(is_ws) =>
                {
                    return Err(invalid(
                        "text where only elements may appear",
                    ));
                }
                _ => (),
            }
        }
        Ok(out)
    }

    /// The text content, failing on element children.
    fn text(&self, id: NodeId) -> Result<String> {
        let mut out = String::new();
        for child in self.view.children(id) {
            match self.view.kind(child) {
                Some(XdmNodeKind::Element) => {
                    return Err(invalid("element inside a simple JSON value"));
                }
                Some(XdmNodeKind::Text) => {
                    out.push_str(&self.view.string_value(child))
                }
                _ => (),
            }
        }
        Ok(out)
    }

    fn newline(&mut self) {
        if self.indent {
            self.out.push('\n');
            for _ in 0..self.depth {
                self.out.push_str("  ");
            }
        }
    }

    /// Writes one element's value and returns its quoted key, if any.
    fn element(
        &mut self,
        id: NodeId,
        parent: Parent,
    ) -> Result<Option<String>> {
        let name = self
            .view
            .node_name(id)
            .ok_or_else(|| invalid("unnamed element"))?;
        if name.uri() != FN_NS {
            return Err(invalid("element outside the fn namespace"));
        }
        let local = name.local_name();
        let mut key = None;
        let mut escaped_key = false;
        let mut escaped = false;
        for attr in self.view.attributes(id) {
            let Some(an) = self.view.node_name(attr) else { continue };
            let value = self.view.string_value(attr);
            match (an.uri(), an.local_name()) {
                // A top-level key is allowed and ignored (bug 29917),
                // so a subtree of a valid tree can be converted.
                ("", "key") if parent != Parent::Array => key = Some(value),
                ("", "escaped-key") if parent != Parent::Array => {
                    escaped_key = boolean(&value)?
                }
                ("", "escaped") if local == "string" => {
                    escaped = boolean(&value)?
                }
                ("", _) | (FN_NS, _) => {
                    return Err(invalid("attribute not allowed here"));
                }
                _ => (),
            }
        }
        let key = match (parent, key) {
            (Parent::Map, None) => {
                return Err(invalid("map entry without a key"));
            }
            (Parent::Map, Some(k)) => {
                Some(json_string(&k, escaped_key, self.solidus)?)
            }
            _ => None,
        };
        match local {
            "map" => self.container(id, '{', '}', Parent::Map)?,
            "array" => self.container(id, '[', ']', Parent::Array)?,
            "string" => {
                let s = json_string(&self.text(id)?, escaped, self.solidus)?;
                self.out.push_str(&s);
            }
            "number" => {
                let text = self.text(id)?;
                let n = json_number(&text, self.xpath31)
                    .ok_or_else(|| invalid("number is not a finite double"))?;
                self.out.push_str(&n);
            }
            "boolean" => {
                let b = boolean(&self.text(id)?)?;
                self.out.push_str(if b { "true" } else { "false" });
            }
            "null" => {
                if !self.text(id)?.is_empty() {
                    return Err(invalid("null must be empty"));
                }
                self.out.push_str("null");
            }
            _ => return Err(invalid("unknown element in the fn namespace")),
        }
        Ok(key)
    }

    fn container(
        &mut self,
        id: NodeId,
        open: char,
        close: char,
        kind: Parent,
    ) -> Result<()> {
        let children = self.element_children(id)?;
        self.out.push(open);
        self.depth += 1;
        let mut keys = BTreeSet::new();
        for (i, &child) in children.iter().enumerate() {
            if i > 0 {
                self.out.push(',');
            }
            self.newline();
            // The key is known after the value is written.
            let at = self.out.len();
            if let Some(key) = self.element(child, kind)? {
                // Keys are compared after unescaping (§17.5.4).
                if !keys.insert(unescape(&key[1..key.len() - 1])) {
                    return Err(invalid("duplicate key in map"));
                }
                let sep = if self.indent { ": " } else { ":" };
                self.out.insert_str(at, &format!("{key}{sep}"));
            }
        }
        self.depth -= 1;
        if !children.is_empty() {
            self.newline();
        }
        self.out.push(close);
        Ok(())
    }
}

/// Reads an `xs:boolean` lexical form.
fn boolean(text: &str) -> Result<bool> {
    match text.trim_matches(is_ws) {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => Err(invalid("not an xs:boolean")),
    }
}

/// Writes a `number` element's content as a JSON number. It must be
/// a finite `xs:double` lexical form. F&O 4.0 (PR 1476) keeps its
/// digits and repairs only what JSON lacks: a leading `+`, extra
/// leading zeros, and a `.` with no digit on one side. F&O 3.1 wrote
/// `xs:string(xs:double(.))` instead, so `1E6` became `1.0E6`.
fn json_number(text: &str, xpath31: bool) -> Option<String> {
    let t = text.trim_matches(is_ws);
    let number = double(t)?;
    if xpath31 {
        return number
            .is_finite()
            .then(|| Atomic::double(number).to_xpath_string());
    }
    let (sign, body) = match t.as_bytes().first()? {
        b'-' => ("-", &t[1..]),
        b'+' => ("", &t[1..]),
        _ => ("", t),
    };
    let (mantissa, exp) = match body.find(['e', 'E']) {
        Some(i) => body.split_at(i),
        None => (body, ""),
    };
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let int = int.trim_start_matches('0');
    let int = if int.is_empty() { "0" } else { int };
    let dot = if mantissa.contains('.') { "." } else { "" };
    let frac = if dot.is_empty() || !frac.is_empty() { frac } else { "0" };
    Some(format!("{sign}{int}{dot}{frac}{exp}"))
}

/// Reads an `xs:double` lexical form, refusing INF and NaN, which
/// JSON cannot write.
fn double(t: &str) -> Option<f64> {
    let body = t.strip_prefix(['+', '-']).unwrap_or(t);
    let (mantissa, exp) = match body.find(['e', 'E']) {
        Some(i) => (&body[..i], Some(&body[i + 1..])),
        None => (body, None),
    };
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let all_digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    let exp_ok = exp.is_none_or(|e| {
        let e = e.strip_prefix(['+', '-']).unwrap_or(e);
        !e.is_empty() && all_digits(e)
    });
    if int.len() + frac.len() == 0
        || !all_digits(int)
        || !all_digits(frac)
        || !exp_ok
    {
        return None;
    }
    t.parse().ok()
}

/// Quotes `s` as a JSON string. If `escaped`, `s` already holds JSON
/// escapes: they are checked (FOJS0007) and copied.
fn json_string(s: &str, escaped: bool, solidus: bool) -> Result<String> {
    let bad = |msg: &'static str| Error::new(ErrorCode::Fojs0007, msg);
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' if escaped => {
                out.push('\\');
                match chars.next() {
                    Some(
                        e @ ('"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't'),
                    ) => out.push(e),
                    Some('u') => {
                        out.push('u');
                        for _ in 0..4 {
                            match chars.next() {
                                Some(h) if h.is_ascii_hexdigit() => {
                                    out.push(h)
                                }
                                _ => return Err(bad("invalid \\u escape")),
                            }
                        }
                    }
                    _ => return Err(bad("invalid JSON escape")),
                }
            }
            '"' => out.push_str("\\\""),
            '/' if solidus => out.push_str("\\/"),
            c if is_special(c as u32) => push_escape(&mut out, c as u32),
            c => out.push(c),
        }
    }
    out.push('"');
    Ok(out)
}

/// Undoes JSON escapes in a checked string body, to compare keys.
fn unescape(s: &str) -> Vec<u32> {
    let opts = JsonOptions::default();
    let mut p = Parser {
        bytes: s.as_bytes(),
        pos: 0,
        depth: 0,
        options: &opts,
        fallback: &mut |w: &str| Ok(String::from(w)),
    };
    let mut out = Vec::new();
    while p.pos < p.bytes.len() {
        if p.bytes[p.pos] == b'\\' {
            out.push(p.escape().unwrap_or(0xFFFD));
        } else {
            let ch = s[p.pos..].chars().next().unwrap();
            out.push(ch.into());
            p.pos += ch.len_utf8();
        }
    }
    out
}
