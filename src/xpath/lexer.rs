// src/xpath/lexer.rs
//
// XPath 4.0 lexer
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Tokenizer for the W3C XPath 4.0 draft (§3.1, §A.2).
//!
//! # Key lexical rules
//!
//! - **Nested comments**: `(: ... :)` may nest to any depth. An
//!   unclosed comment fails with [`ErrorCode::Xpst0003`].
//! - **Non-reserved keywords**: Words like `if`, `div`, `and`, `child`,
//!   and `node` are emitted as [`TokenKind::Name`]; the parser
//!   disambiguates them by context.
//! - **Hyphens and dots in NCNames**: `-` and `.` continue an XML
//!   NCName, so `local-name` and `descendant-or-self` are single
//!   [`TokenKind::Name`] tokens. Write `a - b` for subtraction between
//!   names; `1-2` still tokenizes as `IntLit("1"), Minus, IntLit("2")`.
//! - **Expanded QNames**: `Q{uri}local` produces
//!   [`TokenKind::BracedName`]; `Q{uri}*` produces `BracedName` with an
//!   empty `local` followed by [`TokenKind::Star`].

pub(crate) use crate::xdm::lexical::{is_ncname_char, is_ncname_start};
use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::{Error, ErrorCode, Result};

/// A token with its byte span inside the source string.
///
/// ```
/// use exege::xpath::lexer::{tokenize, TokenKind};
/// let tokens = tokenize("a/b")?;
/// assert_eq!(tokens.len(), 3);
/// assert_eq!(tokens[0].kind, TokenKind::Name("a".into()));
/// assert_eq!(tokens[1].kind, TokenKind::Slash);
/// assert_eq!(tokens[2].kind, TokenKind::Name("b".into()));
/// # Ok::<(), exege::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub start: usize,
    pub end: usize,
}

/// Token kinds produced by [`tokenize`].
///
/// ```
/// use exege::xpath::lexer::{TokenKind, tokenize};
/// let kinds: Vec<_> =
///     tokenize("p:a ? 1.5 =!> *:b")?.into_iter().map(|t| t.kind).collect();
/// assert_eq!(
///     kinds,
///     [
///         TokenKind::PrefixedName { prefix: "p".into(), local: "a".into() },
///         TokenKind::Question,
///         TokenKind::DecimalLit("1.5".into()),
///         TokenKind::MapArrow,
///         TokenKind::LocalWildcard("b".into()),
///     ]
/// );
/// # Ok::<(), exege::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TokenKind {
    StringLit(Box<str>),
    IntLit(Box<str>),
    DecimalLit(Box<str>),
    DoubleLit(Box<str>),
    Name(Box<str>),
    PrefixedName {
        prefix: Box<str>,
        local: Box<str>,
    },
    BracedName {
        uri: Box<str>,
        /// As in `Q{uri}p:local` (XPath 4.0).
        prefix: Option<Box<str>>,
        local: Box<str>,
    },
    PrefixWildcard(Box<str>),
    LocalWildcard(Box<str>),
    Slash,
    SlashSlash,
    At,
    ColonColon,
    DotDot,
    Dot,
    Comma,
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Pipe,
    PipePipe,
    Plus,
    Minus,
    Star,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    LtLt,
    GtGt,
    Dollar,
    Bang,
    Arrow,
    Colon,
    ColonEq,
    Question,
    Hash,
    /// `~` before an item type in an XSLT 4.0 pattern.
    Tilde,
    /// `=!>`, the mapping arrow.
    MapArrow,
    /// `=?>` (method call, XPath 4.0).
    MethodArrow,
    /// `->` (pipeline, XPath 4.0).
    Pipeline,
    /// `` `a{b}` ``: text parts, each before an expression that may be
    /// empty.
    Template(Vec<(Box<str>, Box<str>)>),
    /// `;` (XQuery only).
    Semicolon,
    /// `%` before an annotation (XQuery only).
    Percent,
    /// ```` ``[ ```` opening a string constructor (XQuery only).
    StringConstructor,
}

/// Tokenizes an XPath 4.0 expression.
///
/// ```
/// use exege::xpath::lexer::{tokenize, TokenKind};
/// let toks = tokenize("(: outer (: inner :) :) 'it''s' + 1-2")?;
/// assert_eq!(toks[0].kind, TokenKind::StringLit("it's".into()));
/// assert_eq!(toks[1].kind, TokenKind::Plus);
/// assert_eq!(toks[2].kind, TokenKind::IntLit("1".into()));
/// assert_eq!(toks[3].kind, TokenKind::Minus);
/// assert_eq!(toks[4].kind, TokenKind::IntLit("2".into()));
/// # Ok::<(), exege::Error>(())
/// ```
pub fn tokenize(input: &str) -> Result<Vec<Token>> {
    let mut lex = Lexer::new(input);
    let mut out = Vec::new();
    while let Some(tok) = lex.next_token()? {
        out.push(tok);
    }
    Ok(out)
}

pub(crate) struct Lexer<'a> {
    pub(crate) src: &'a str,
    pub(crate) pos: usize,
    /// Accepts XQuery tokens, and expands entity and character
    /// references in string literals and `Q{}` URIs.
    pub(crate) xquery: bool,
    /// Refuses the tokens XPath 4.0 added.
    pub(crate) xpath31: bool,
    /// References can name the control characters of XML 1.1.
    pub(crate) xml11: bool,
}

impl<'a> Lexer<'a> {
    pub(crate) fn new(src: &'a str) -> Self {
        Lexer { src, pos: 0, xquery: false, xpath31: false, xml11: false }
    }

    /// Whether tokens of XPath 4.0 are known here.
    fn is_xpath40(&self) -> bool {
        !self.xpath31
    }

    pub(crate) fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    pub(crate) fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    pub(crate) fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    pub(crate) fn skip_ws_and_comments(&mut self) -> Result<()> {
        loop {
            while matches!(self.peek(), Some(' ' | '\t' | '\r' | '\n')) {
                self.bump();
            }
            if self.rest().starts_with("(:") {
                let start = self.pos;
                self.pos += 2;
                let mut depth = 1usize;
                while depth > 0 {
                    if self.rest().starts_with("(:") {
                        self.pos += 2;
                        depth += 1;
                    } else if self.rest().starts_with(":)") {
                        self.pos += 2;
                        depth -= 1;
                    } else if self.bump().is_none() {
                        return Err(Error::new(
                            ErrorCode::Xpst0003,
                            format!("unclosed comment at byte {start}"),
                        ));
                    }
                }
            } else {
                break;
            }
        }
        Ok(())
    }

    pub(crate) fn next_token(&mut self) -> Result<Option<Token>> {
        self.skip_ws_and_comments()?;
        let start = self.pos;
        let Some(ch) = self.peek() else {
            return Ok(None);
        };
        let kind = match ch {
            '\'' | '"' => self.lex_string(ch)?,
            '0'..='9' => self.lex_number()?,
            '.' => {
                if self.rest().starts_with("..") {
                    self.pos += 2;
                    TokenKind::DotDot
                } else if self
                    .rest()
                    .as_bytes()
                    .get(1)
                    .is_some_and(u8::is_ascii_digit)
                {
                    self.lex_number()?
                } else {
                    self.pos += 1;
                    TokenKind::Dot
                }
            }
            '/' => {
                if self.rest().starts_with("//") {
                    self.pos += 2;
                    TokenKind::SlashSlash
                } else {
                    self.pos += 1;
                    TokenKind::Slash
                }
            }
            '|' => {
                if self.rest().starts_with("||") {
                    self.pos += 2;
                    TokenKind::PipePipe
                } else {
                    self.pos += 1;
                    TokenKind::Pipe
                }
            }
            '=' => {
                if self.rest().starts_with("=!>") {
                    self.pos += 3;
                    TokenKind::MapArrow
                } else if self.rest().starts_with("=?>") {
                    self.pos += 3;
                    TokenKind::MethodArrow
                } else if self.rest().starts_with("=>") {
                    self.pos += 2;
                    TokenKind::Arrow
                } else {
                    self.pos += 1;
                    TokenKind::Eq
                }
            }
            '!' => {
                if self.rest().starts_with("!=") {
                    self.pos += 2;
                    TokenKind::Ne
                } else {
                    self.pos += 1;
                    TokenKind::Bang
                }
            }
            '<' => {
                if self.rest().starts_with("<=") {
                    self.pos += 2;
                    TokenKind::Le
                } else if self.rest().starts_with("<<") {
                    self.pos += 2;
                    TokenKind::LtLt
                } else {
                    self.pos += 1;
                    TokenKind::Lt
                }
            }
            '>' => {
                if self.rest().starts_with(">=") {
                    self.pos += 2;
                    TokenKind::Ge
                } else if self.rest().starts_with(">>") {
                    self.pos += 2;
                    TokenKind::GtGt
                } else {
                    self.pos += 1;
                    TokenKind::Gt
                }
            }
            ':' => {
                if self.rest().starts_with("::") {
                    self.pos += 2;
                    TokenKind::ColonColon
                } else if self.rest().starts_with(":=") {
                    self.pos += 2;
                    TokenKind::ColonEq
                } else {
                    self.pos += 1;
                    TokenKind::Colon
                }
            }
            '*' => {
                self.pos += 1;
                if self.peek() == Some(':') && !self.rest().starts_with("::") {
                    let after_colon = self.pos + 1;
                    if self
                        .src
                        .get(after_colon..)
                        .and_then(|s| s.chars().next())
                        .is_some_and(is_ncname_start)
                    {
                        self.pos += 1;
                        let local = self.read_ncname();
                        TokenKind::LocalWildcard(local.into())
                    } else {
                        TokenKind::Star
                    }
                } else {
                    TokenKind::Star
                }
            }
            '@' => {
                self.pos += 1;
                TokenKind::At
            }
            ',' => {
                self.pos += 1;
                TokenKind::Comma
            }
            '(' => {
                self.pos += 1;
                TokenKind::LParen
            }
            ')' => {
                self.pos += 1;
                TokenKind::RParen
            }
            '[' => {
                self.pos += 1;
                TokenKind::LBracket
            }
            ']' => {
                self.pos += 1;
                TokenKind::RBracket
            }
            '{' => {
                self.pos += 1;
                TokenKind::LBrace
            }
            '}' => {
                self.pos += 1;
                TokenKind::RBrace
            }
            '+' => {
                self.pos += 1;
                TokenKind::Plus
            }
            '-' => {
                self.pos += 1;
                if self.peek() == Some('>') && self.is_xpath40() {
                    self.pos += 1;
                    TokenKind::Pipeline
                } else {
                    TokenKind::Minus
                }
            }
            '$' => {
                self.pos += 1;
                TokenKind::Dollar
            }
            '?' => {
                self.pos += 1;
                TokenKind::Question
            }
            '#' => {
                self.pos += 1;
                TokenKind::Hash
            }
            '~' => {
                self.pos += 1;
                TokenKind::Tilde
            }
            '\u{d7}' => {
                self.pos += 2;
                TokenKind::Name("\u{d7}".into())
            }
            '\u{f7}' => {
                self.pos += 2;
                TokenKind::Name("\u{f7}".into())
            }
            '`' if self.xquery && self.rest().starts_with("``[") => {
                self.pos += 3;
                TokenKind::StringConstructor
            }
            '`' if self.is_xpath40() => self.lex_template()?,
            ';' => {
                self.pos += 1;
                TokenKind::Semicolon
            }
            '%' if self.xquery => {
                self.pos += 1;
                TokenKind::Percent
            }
            c if is_ncname_start(c) => self.lex_name_or_braced()?,
            c => {
                return Err(Error::new(
                    ErrorCode::Xpst0003,
                    format!("unexpected character {c:?} at byte {start}"),
                ));
            }
        };
        Ok(Some(Token { kind, start, end: self.pos }))
    }

    fn lex_string(&mut self, quote: char) -> Result<TokenKind> {
        let start = self.pos;
        self.bump();
        let mut out = String::new();
        loop {
            if self.xquery && self.peek() == Some('&') {
                out.push_str(&self.reference()?);
                continue;
            }
            match self.bump() {
                Some(c) if c == quote => {
                    if self.peek() == Some(quote) {
                        self.bump();
                        out.push(quote);
                    } else {
                        return Ok(TokenKind::StringLit(out.into_boxed_str()));
                    }
                }
                Some(c) => out.push(c),
                None => {
                    return Err(Error::new(
                        ErrorCode::Xpst0003,
                        format!("unclosed string literal at byte {start}"),
                    ));
                }
            }
        }
    }

    /// Reads a string template. Doubled braces and backticks stand
    /// for themselves.
    fn lex_template(&mut self) -> Result<TokenKind> {
        let start = self.pos;
        let unclosed = || {
            Error::new(
                ErrorCode::Xpst0003,
                format!("unclosed string template at byte {start}"),
            )
        };
        self.bump();
        let mut parts = Vec::new();
        let mut text = String::new();
        loop {
            let c = self.bump().ok_or_else(unclosed)?;
            let doubled = self.peek() == Some(c);
            match c {
                '`' | '{' | '}' if doubled => {
                    self.bump();
                    text.push(c);
                }
                '`' => break,
                '}' => {
                    return Err(Error::new(
                        ErrorCode::Xpst0003,
                        "unescaped '}' in string template",
                    ));
                }
                '{' => {
                    let from = self.pos;
                    let mut depth = 0;
                    loop {
                        let to = self.pos;
                        let token = self.next_token()?.ok_or_else(unclosed)?;
                        match token.kind {
                            TokenKind::LBrace => depth += 1,
                            TokenKind::RBrace if depth == 0 => {
                                let expr = self.src[from..to].into();
                                let text = core::mem::take(&mut text);
                                parts.push((text.into(), expr));
                                break;
                            }
                            TokenKind::RBrace => depth -= 1,
                            _ => {}
                        }
                    }
                }
                c => text.push(c),
            }
        }
        if !text.is_empty() {
            parts.push((text.into(), "".into()));
        }
        Ok(TokenKind::Template(parts))
    }

    /// Reads digits of `radix`, which underscores may separate.
    /// Passes digits, if there are any. XPath 4.0 allows `_` between
    /// them.
    fn number_part(&mut self) -> Result<()> {
        if !self.is_xpath40() {
            while matches!(self.peek(), Some('0'..='9')) {
                self.bump();
            }
        } else if matches!(self.peek(), Some('0'..='9')) {
            self.digits(10)?;
        }
        Ok(())
    }

    fn digits(&mut self, radix: u32) -> Result<String> {
        let mut out = String::new();
        let mut separated = true;
        while let Some(c) =
            self.peek().filter(|c| *c == '_' || c.is_digit(radix))
        {
            if c == '_' && out.is_empty() {
                break;
            }
            separated = c == '_';
            if !separated {
                out.push(c);
            }
            self.bump();
        }
        if separated {
            return Err(Error::new(
                ErrorCode::Xpst0003,
                "misplaced '_' in numeric literal",
            ));
        }
        Ok(out)
    }

    /// Reads a predefined entity or character reference (XQuery 3.1
    /// §2.4.1, A.2.1).
    pub(crate) fn reference(&mut self) -> Result<String> {
        let bad = || Error::new(ErrorCode::Xpst0003, "invalid reference");
        let rest = &self.rest()[1..];
        let (name, _) = rest.split_once(';').ok_or_else(bad)?;
        let out = match name {
            "lt" => '<',
            "gt" => '>',
            "amp" => '&',
            "quot" => '"',
            "apos" => '\'',
            _ => {
                let digits = name.strip_prefix('#').ok_or_else(bad)?;
                let (digits, radix) = match digits.strip_prefix('x') {
                    Some(hex) => (hex, 16),
                    None => (digits, 10),
                };
                if digits.is_empty()
                    || !digits.chars().all(|c| c.is_digit(radix))
                {
                    return Err(bad());
                }
                u32::from_str_radix(digits, radix)
                    .ok()
                    .and_then(char::from_u32)
                    .filter(|&c| {
                        matches!(c, '\t' | '\n' | '\r')
                            || (self.xml11 && c != '\0' && c < ' ')
                            || (c >= ' '
                                && !matches!(c, '\u{fffe}' | '\u{ffff}'))
                    })
                    .ok_or_else(|| {
                        Error::new(
                            ErrorCode::Xqst0090,
                            "reference to a character XML does not allow",
                        )
                    })?
            }
        };
        self.pos += name.len() + 2;
        Ok(out.into())
    }

    fn lex_number(&mut self) -> Result<TokenKind> {
        let start = self.pos;
        let prefix = self.rest().get(..2).unwrap_or("");
        for (mark, radix) in [("0x", 16), ("0b", 2)] {
            if prefix == mark && self.is_xpath40() {
                self.pos += 2;
                let text = self.digits(radix)?;
                if self.peek().is_some_and(is_ncname_char) {
                    return Err(Error::new(
                        ErrorCode::Xpst0003,
                        "invalid digit in integer literal",
                    ));
                }
                let n = i128::from_str_radix(&text, radix).map_err(|_| {
                    Error::new(
                        ErrorCode::Foar0002,
                        "integer literal out of range",
                    )
                })?;
                return Ok(TokenKind::IntLit(format!("{n}").into()));
            }
        }
        if self.peek() != Some('.') && self.is_xpath40() {
            let text = self.digits(10)?;
            if self.pos - start > text.len()
                && !matches!(self.peek(), Some('.' | 'e' | 'E'))
            {
                return Ok(TokenKind::IntLit(text.into()));
            }
            self.pos = start;
        }
        let mut has_dot = false;
        let mut has_exp = false;
        self.number_part()?;
        if self.peek() == Some('.') && !self.rest().starts_with("..") {
            has_dot = true;
            self.bump();
            self.number_part()?;
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            has_exp = true;
            self.bump();
            if matches!(self.peek(), Some('+' | '-')) {
                self.bump();
            }
            let exp_start = self.pos;
            self.number_part()?;
            if self.pos == exp_start {
                return Err(Error::new(
                    ErrorCode::Xpst0003,
                    format!("invalid exponent in number at byte {start}"),
                ));
            }
        }
        if self.peek().is_some_and(is_ncname_start) {
            return Err(Error::new(
                ErrorCode::Xpst0003,
                "missing separator after numeric literal",
            ));
        }
        let text = self.src[start..self.pos].replace('_', "").into();
        if has_exp {
            Ok(TokenKind::DoubleLit(text))
        } else if has_dot {
            Ok(TokenKind::DecimalLit(text))
        } else {
            Ok(TokenKind::IntLit(text))
        }
    }

    pub(crate) fn read_ncname(&mut self) -> &'a str {
        let start = self.pos;
        if self.peek().is_some_and(is_ncname_start) {
            self.bump();
            while let Some(c) = self.peek() {
                if is_ncname_char(c) {
                    self.bump();
                } else {
                    break;
                }
            }
        }
        &self.src[start..self.pos]
    }

    fn lex_name_or_braced(&mut self) -> Result<TokenKind> {
        // Expanded QName: `Q{uri}local` or `Q{uri}*`.
        if self.rest().starts_with("Q{") {
            let start = self.pos;
            self.pos += 2;
            let mut uri = String::new();
            while let Some(c) = self.peek() {
                if c == '}' {
                    break;
                }
                if c == '&' && self.xquery {
                    uri.push_str(&self.reference()?);
                    continue;
                }
                uri.push(c);
                if c == '{' {
                    return Err(Error::new(
                        ErrorCode::Xpst0003,
                        format!(
                            "unexpected '{{' in URIQualifiedName at {start}"
                        ),
                    ));
                }
                self.bump();
            }
            if self.peek() != Some('}') {
                return Err(Error::new(
                    ErrorCode::Xpst0003,
                    format!("unclosed 'Q{{' at byte {start}"),
                ));
            }
            let uri =
                uri.split_ascii_whitespace().collect::<Vec<_>>().join(" ");
            if uri == "http://www.w3.org/2000/xmlns/" {
                return Err(Error::new(
                    ErrorCode::Xqst0070,
                    "reserved xmlns namespace",
                ));
            }
            self.bump();
            let local = if self.peek().is_some_and(is_ncname_start) {
                self.read_ncname()
            } else {
                ""
            };
            if local.is_empty() && self.peek() != Some('*') {
                return Err(Error::new(
                    ErrorCode::Xpst0003,
                    format!("missing local name after 'Q{{...}}' at {start}"),
                ));
            }
            // XPath 4.0: `Q{uri}p:local`.
            let after = self.rest().strip_prefix(':').unwrap_or("");
            let mut prefix = None;
            let mut local = local;
            if self.is_xpath40()
                && !local.is_empty()
                && after.chars().next().is_some_and(is_ncname_start)
            {
                if uri.is_empty() {
                    return Err(Error::new(
                        ErrorCode::Xpst0154,
                        "a prefix after an empty 'Q{}'",
                    ));
                }
                self.bump();
                prefix = Some(local.into());
                local = self.read_ncname();
            }
            return Ok(TokenKind::BracedName {
                uri: uri.into(),
                prefix,
                local: local.into(),
            });
        }

        let first = self.read_ncname();
        // `p:local` or `p:*`, avoiding `::` (axis) and `:=` (let).
        if self.peek() == Some(':')
            && !self.rest().starts_with("::")
            && !self.rest().starts_with(":=")
        {
            let after = self.pos + 1;
            let next = self.src.get(after..).and_then(|s| s.chars().next());
            if next == Some('*') {
                self.pos += 2;
                return Ok(TokenKind::PrefixWildcard(first.into()));
            }
            if next.is_some_and(is_ncname_start) {
                self.pos += 1;
                let local = self.read_ncname();
                return Ok(TokenKind::PrefixedName {
                    prefix: first.into(),
                    local: local.into(),
                });
            }
        }
        Ok(TokenKind::Name(first.into()))
    }
}
