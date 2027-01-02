// src/xpath/parser.rs
//
// XPath 4.0 recursive-descent parser
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Recursive-descent parser for the W3C XPath 4.0 draft (§3.1, §A.1).
//!
//! Parses expressions into [`Expr`] AST nodes. Syntax errors return
//! [`ErrorCode::Xpst0003`].

use alloc::boxed::Box;
use alloc::format;
use alloc::vec;
use alloc::vec::Vec;

use crate::xdm::{Atomic, DecimalValue, Integer};
use crate::xpath::ast::{
    Axis, BinaryOp, Expr, ForEachKind, ItemType, JKey, LookupKey, NameTest,
    NodeKind, NodeTest, Occurrence, QNameRef, RecordField, SequenceType,
    SingleType, Step, UnaryOp,
};
#[cfg(feature = "xslt")]
use crate::xpath::ast::{ItemPattern, SequencePattern};
use crate::xpath::lexer::{Lexer, Token, TokenKind};
use crate::{Error, ErrorCode, Result};

/// Parses an XPath 4.0 expression string into an [`Expr`].
///
/// ```
/// use exege::xpath::{parse, Expr};
/// assert_eq!(parse("."), Ok(Expr::ContextItem));
/// assert_eq!(parse("/"), Ok(Expr::Root));
/// assert!(parse("1 + 2 * 3").is_ok());
/// assert!(parse("1 +").is_err());
/// ```
pub fn parse(input: &str) -> Result<Expr> {
    parse_nested(input, MAX_NESTING)
}

/// How deep [`parse`] lets an expression nest.
pub(crate) const MAX_NESTING: usize = 100;

/// Like [`parse`], for expressions that nest up to `max` levels deep.
///
/// Parsing is recursive, and a thread that runs out of stack aborts the
/// program. [`parse`] therefore stops at 100 levels, with
/// [`ErrorCode::LimitExceeded`]. An expression inside another is one
/// level more, and so is a type inside another, or a sign. A level can
/// take 10 KB of stack in a release build, and 65 KB in a debug build.
/// Raise the limit only where the stack has room for it.
///
/// ```
/// use exege::ErrorCode;
/// use exege::xpath::parse_nested;
/// assert!(parse_nested("((1))", 3).is_ok());
/// let e = parse_nested("((1))", 2).unwrap_err();
/// assert_eq!(e.code(), ErrorCode::LimitExceeded);
/// ```
pub fn parse_nested(input: &str, max: usize) -> Result<Expr> {
    let mut p = Parser::new(input)?;
    p.nesting = max;
    whole(p)
}

/// Parses an XPath 3.1 expression. Most of what XPath 4.0 added to the
/// grammar is an error here.
///
/// For the 3.1 function library as well, evaluate it with
/// [`StaticContext::set_xpath31_compatibility`].
///
/// ```
/// use exege::xpath::{parse, parse_xpath31};
/// assert!(parse("0xFF").is_ok());
/// assert!(parse_xpath31("0xFF").is_err());
/// assert!(parse_xpath31("map { 'a': 1 }?a").is_ok());
/// ```
///
/// [`StaticContext::set_xpath31_compatibility`]:
/// crate::xpath::StaticContext::set_xpath31_compatibility
pub fn parse_xpath31(input: &str) -> Result<Expr> {
    whole(Parser::with(input, |lex| lex.xpath31 = true)?)
}

/// Parses an expression in a stylesheet. XSLT 4.0 allows record types
/// that can have more fields.
#[cfg(feature = "xslt")]
pub(crate) fn parse_xslt(input: &str, max: usize) -> Result<Expr> {
    let mut p = Parser::new(input)?;
    p.nesting = max;
    p.open_records = true;
    whole(p)
}

fn whole(mut p: Parser<'_>) -> Result<Expr> {
    if p.is_eof() {
        return Err(Error::new(ErrorCode::Xpst0003, "empty XPath expression"));
    }
    let bindings = p.parse_namespaces()?;
    let expr = p.parse_expr()?;
    if !p.is_eof() {
        return Err(Error::new(
            ErrorCode::Xpst0003,
            format!("unexpected token {:?}", p.peek_kind()),
        ));
    }
    Ok(if bindings.is_empty() {
        expr
    } else {
        Expr::Namespaces {
            bindings: alloc::sync::Arc::new(bindings),
            body: Box::new(expr),
        }
    })
}

/// The parameters and result type of a built-in function, written like
/// `(value as xs:string?, n as xs:integer := 0) as xs:string`.
pub(crate) fn signature(input: &str) -> Result<Signature> {
    let mut p = Parser::new(input)?;
    p.expect(&TokenKind::LParen, "'('")?;
    let mut params = Vec::new();
    if !p.eat(&TokenKind::RParen) {
        loop {
            let Some(TokenKind::Name(name)) = p.bump().map(|t| t.kind) else {
                return Err(p.err("expected a parameter name"));
            };
            let ty = p.parse_declared()?.unwrap_or(ANY);
            let default = if p.eat(&TokenKind::ColonEq) {
                Some(p.parse_expr_single()?)
            } else {
                None
            };
            params.push(Param { name, ty, default });
            if !p.eat(&TokenKind::Comma) {
                break;
            }
        }
        p.expect(&TokenKind::RParen, "')'")?;
    }
    let ret = p.parse_declared()?.unwrap_or(ANY);
    Ok(Signature { params, ret })
}

/// One parameter of a [`Signature`].
#[derive(Clone, Debug)]
pub(crate) struct Param {
    pub(crate) name: Box<str>,
    pub(crate) ty: SequenceType,
    pub(crate) default: Option<Expr>,
}

/// What [`signature`] reads.
#[derive(Clone, Debug)]
pub(crate) struct Signature {
    pub(crate) params: Vec<Param>,
    pub(crate) ret: SequenceType,
}

pub(crate) fn sequence_type(input: &str) -> Result<SequenceType> {
    let mut parser = Parser::new(input)?;
    parser.open_records = true;
    let ty = parser.parse_sequence_type()?;
    if !parser.is_eof() {
        return Err(Error::new(
            ErrorCode::Xpst0003,
            "unexpected token after sequence type",
        ));
    }
    Ok(ty)
}

/// Parses an XSLT 4.0 item pattern (§6.3.3). `None` when `input` is
/// not one, but may be a pattern in expression form.
#[cfg(feature = "xslt")]
pub(crate) fn item_pattern(
    input: &str,
    max: usize,
) -> Result<Option<(ItemPattern, Vec<Expr>)>> {
    let mut parser = Parser::new(input)?;
    parser.nesting = max;
    if !parser.is_item_pattern_ahead() {
        return Ok(None);
    }
    let pattern = parser.parse_item_pattern()?;
    if !parser.is_eof() {
        return Err(Error::new(
            ErrorCode::Xpst0003,
            format!("unexpected token {:?}", parser.peek_kind()),
        ));
    }
    Ok(Some(pattern))
}

const ANY: SequenceType = SequenceType::Items {
    item: ItemType::AnyItem,
    occurrence: Occurrence::ZeroOrMore,
};

/// The variable an expanded expression binds for itself. No
/// expression can name it.
fn hidden(local: &str) -> QNameRef {
    QNameRef::Braced { uri: "urn:exege:hidden".into(), local: local.into() }
}

fn fn_call(local: &str, args: Vec<Expr>) -> Expr {
    let uri = "http://www.w3.org/2005/xpath-functions".into();
    let name = QNameRef::Braced { uri, local: local.into() };
    Expr::FunctionCall { name, args }
}

/// What an unprefixed name means where it is used.
#[derive(Copy, Clone, PartialEq)]
pub(crate) enum NameUse {
    /// An element or type: the default element namespace.
    Element,
    /// A function: the default function namespace.
    Function,
    /// A variable or attribute: no namespace.
    Plain,
}

// How tightly the binary operators bind, loosest first.
const OR: u8 = 0;
const AND: u8 = 1;
const COMPARISON: u8 = 2;
const OTHERWISE: u8 = 3;
const CONCAT: u8 = 4;
const RANGE: u8 = 5;
const ADDITIVE: u8 = 6;
const MULTIPLICATIVE: u8 = 7;
const UNION: u8 = 8;
const INTERSECT: u8 = 9;

/// Tokens kept ready past the current one in XQuery, where lexing
/// further could run into the text of a direct constructor.
#[cfg(feature = "xquery")]
const LOOKAHEAD: usize = 4;

/// The parser for XPath and, with `xq` set, for XQuery.
///
/// XPath input is tokenized at once. XQuery input is tokenized a few
/// tokens ahead, since only the parser can tell whether `<` compares
/// or starts a direct constructor.
pub(crate) struct Parser<'a> {
    #[cfg_attr(not(feature = "xquery"), allow(dead_code))]
    pub(crate) lex: Lexer<'a>,
    pub(crate) tokens: Vec<Token>,
    pub(crate) pos: usize,
    /// An error from lexing ahead, reported once it is reached.
    pub(crate) lex_err: Option<Error>,
    /// Allows `record(a, *)`, which only XSLT 4.0 has.
    pub(crate) open_records: bool,
    /// How many more levels may nest here.
    pub(crate) nesting: usize,
    #[cfg(feature = "xquery")]
    pub(crate) xq: Option<Box<crate::xquery::parser::State>>,
}

impl<'a> Parser<'a> {
    fn new(input: &'a str) -> Result<Self> {
        Self::with(input, |_| {})
    }

    fn with(input: &'a str, set: impl Fn(&mut Lexer<'a>)) -> Result<Self> {
        let mut lex = Lexer::new(input);
        set(&mut lex);
        let mut tokens = Vec::new();
        while let Some(t) = lex.next_token()? {
            tokens.push(t);
        }
        Ok(Parser {
            lex,
            tokens,
            open_records: false,
            nesting: MAX_NESTING,
            pos: 0,
            lex_err: None,
            #[cfg(feature = "xquery")]
            xq: None,
        })
    }

    pub(crate) fn is_eof(&self) -> bool {
        self.pos >= self.tokens.len() && self.lex_err.is_none()
    }

    pub(crate) fn advance(&mut self, n: usize) {
        self.pos += n;
        #[cfg(feature = "xquery")]
        if self.xq.is_some() {
            self.fill();
        }
    }

    /// Lexes up to [`LOOKAHEAD`] tokens past the current one.
    #[cfg(feature = "xquery")]
    pub(crate) fn fill(&mut self) {
        while self.lex_err.is_none()
            && self.tokens.len() < self.pos + LOOKAHEAD
        {
            match self.lex.next_token() {
                Ok(Some(t)) => self.tokens.push(t),
                Ok(None) => break,
                Err(e) => self.lex_err = Some(e),
            }
        }
    }

    #[cfg(feature = "xquery")]
    pub(crate) fn is_xquery(&self) -> bool {
        self.xq.is_some()
    }

    #[cfg(not(feature = "xquery"))]
    fn is_xquery(&self) -> bool {
        false
    }

    /// Whether the grammar is that of version 3.1.
    fn is_31(&self) -> bool {
        self.lex.xpath31
    }

    /// Resolves `q` against the namespaces in scope here. XPath leaves
    /// names to the static context an expression is evaluated in.
    fn resolve(&self, q: QNameRef, _use: NameUse) -> Result<QNameRef> {
        #[cfg(feature = "xquery")]
        if let Some(xq) = &self.xq {
            return xq.resolve(q, _use);
        }
        Ok(q)
    }

    pub(crate) fn var_name(&mut self) -> Result<QNameRef> {
        let q = self.parse_qname()?;
        self.resolve(q, NameUse::Plain)
    }

    pub(crate) fn type_name(&mut self) -> Result<QNameRef> {
        let q = self.parse_qname()?;
        self.resolve(q, NameUse::Element)
    }

    pub(crate) fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    pub(crate) fn peek_kind(&self) -> Option<&TokenKind> {
        self.peek().map(|t| &t.kind)
    }

    pub(crate) fn peek_at(&self, offset: usize) -> Option<&TokenKind> {
        self.tokens.get(self.pos + offset).map(|t| &t.kind)
    }

    pub(crate) fn bump(&mut self) -> Option<Token> {
        let tok = self.tokens.get(self.pos)?.clone();
        self.advance(1);
        Some(tok)
    }

    pub(crate) fn eat(&mut self, kind: &TokenKind) -> bool {
        if self.peek_kind() == Some(kind) {
            self.advance(1);
            true
        } else {
            false
        }
    }

    pub(crate) fn eat_kw(&mut self, kw: &str) -> bool {
        if matches!(self.peek_kind(), Some(TokenKind::Name(n)) if n.as_ref() == kw)
        {
            self.advance(1);
            true
        } else {
            false
        }
    }

    pub(crate) fn is_kw(&self, kw: &str) -> bool {
        matches!(self.peek_kind(), Some(TokenKind::Name(n)) if n.as_ref() == kw)
    }

    pub(crate) fn expect(
        &mut self,
        kind: &TokenKind,
        label: &str,
    ) -> Result<()> {
        if self.eat(kind) {
            Ok(())
        } else {
            Err(Error::new(
                ErrorCode::Xpst0003,
                format!("expected {label}, found {:?}", self.peek_kind()),
            ))
        }
    }

    pub(crate) fn expect_kw(&mut self, kw: &str) -> Result<()> {
        if self.eat_kw(kw) {
            Ok(())
        } else {
            Err(Error::new(
                ErrorCode::Xpst0003,
                format!(
                    "expected keyword '{kw}', found {:?}",
                    self.peek_kind()
                ),
            ))
        }
    }

    pub(crate) fn err(&self, msg: &str) -> Error {
        if let Some(e) =
            self.lex_err.as_ref().filter(|_| self.pos >= self.tokens.len())
        {
            return e.clone();
        }
        Error::new(
            ErrorCode::Xpst0003,
            alloc::string::ToString::to_string(msg),
        )
    }

    /// Runs `f` one level deeper.
    pub(crate) fn nested<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        if self.nesting == 0 {
            return Err(Error::new(
                ErrorCode::LimitExceeded,
                "the expression is nested too deeply",
            ));
        }
        self.nesting -= 1;
        let out = f(self);
        self.nesting += 1;
        out
    }

    pub(crate) fn parse_expr(&mut self) -> Result<Expr> {
        let first = self.parse_expr_single()?;
        if !self.eat(&TokenKind::Comma) {
            return Ok(first);
        }
        let mut items = vec![first];
        loop {
            items.push(self.parse_expr_single()?);
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        Ok(Expr::Sequence(items))
    }

    pub(crate) fn parse_expr_single(&mut self) -> Result<Expr> {
        self.nested(Self::single)
    }

    fn single(&mut self) -> Result<Expr> {
        #[cfg(feature = "xquery")]
        if self.is_xquery() {
            if let Some(expr) = self.parse_xq_single()? {
                return Ok(expr);
            }
        }
        if self.is_kw("if") && self.peek_at(1) == Some(&TokenKind::LParen) {
            return self.parse_if();
        }
        if self.is_clause_ahead() {
            return self.parse_clause();
        }
        if (self.is_kw("some") || self.is_kw("every"))
            && self.peek_at(1) == Some(&TokenKind::Dollar)
        {
            return self.parse_quantified();
        }
        self.parse_or()
    }

    #[inline(never)]
    fn parse_if(&mut self) -> Result<Expr> {
        self.expect_kw("if")?;
        self.expect(&TokenKind::LParen, "'('")?;
        let cond = self.parse_expr()?;
        self.expect(&TokenKind::RParen, "')'")?;
        if self.peek_kind() == Some(&TokenKind::LBrace) {
            // XPath 4.0: `if (C) {A}` has no `else`.
            let then_branch = self.parse_braced()?;
            let else_branch = Expr::Sequence(Vec::new());
            return Ok(Expr::If {
                cond: Box::new(cond),
                then_branch: Box::new(then_branch),
                else_branch: Box::new(else_branch),
            });
        }
        self.expect_kw("then")?;
        let then_branch = self.parse_expr_single()?;
        self.expect_kw("else")?;
        let else_branch = self.parse_expr_single()?;
        Ok(Expr::If {
            cond: Box::new(cond),
            then_branch: Box::new(then_branch),
            else_branch: Box::new(else_branch),
        })
    }

    fn parse_braced(&mut self) -> Result<Expr> {
        self.expect(&TokenKind::LBrace, "'{'")?;
        if self.eat(&TokenKind::RBrace) {
            return Ok(Expr::Sequence(Vec::new()));
        }
        let expr = self.parse_expr()?;
        self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(expr)
    }

    /// Whether a `let` or `for` clause starts here.
    /// `declare default element namespace "U";` and
    /// `declare namespace p = "U";` before an expression (XPath 4.0
    /// §4.1).
    fn parse_namespaces(&mut self) -> Result<Vec<(Box<str>, Box<str>)>> {
        let mut out: Vec<(Box<str>, Box<str>)> = Vec::new();
        let declares = |p: &Self| {
            p.is_kw("declare")
                && matches!(p.peek_at(1), Some(TokenKind::Name(n))
                    if matches!(n.as_ref(), "default" | "namespace"))
        };
        while declares(self) {
            self.advance(1);
            let prefix = if self.eat_kw("default") {
                if !out.is_empty() {
                    return Err(self.err("the default comes first"));
                }
                self.expect_kw("element")?;
                self.expect_kw("namespace")?;
                Box::from("")
            } else {
                self.advance(1);
                let Some(TokenKind::Name(p)) = self.bump().map(|t| t.kind)
                else {
                    return Err(self.err("expected a prefix"));
                };
                self.expect(&TokenKind::Eq, "'='")?;
                p
            };
            let Some(TokenKind::StringLit(uri)) = self.bump().map(|t| t.kind)
            else {
                return Err(self.err("expected a namespace URI"));
            };
            self.expect(&TokenKind::Semicolon, "';'")?;
            let words = uri.split_ascii_whitespace().collect::<Vec<_>>();
            let uri: Box<str> = words.join(" ").into();
            if matches!(prefix.as_ref(), "xml" | "xmlns")
                || matches!(
                    uri.as_ref(),
                    "http://www.w3.org/XML/1998/namespace"
                        | "http://www.w3.org/2000/xmlns/"
                )
            {
                return Err(Error::new(
                    ErrorCode::Xqst0070,
                    "a reserved namespace",
                ));
            }
            if out.iter().any(|(p, _)| *p == prefix) {
                return Err(Error::new(
                    ErrorCode::Xqst0033,
                    "a prefix is declared twice",
                ));
            }
            out.push((prefix, uri));
        }
        Ok(out)
    }

    fn is_clause_ahead(&self) -> bool {
        let dollar = |at| self.peek_at(at) == Some(&TokenKind::Dollar);
        ((self.is_kw("let") || self.is_kw("for")) && dollar(1))
            || (self.is_kw("for")
                && dollar(2)
                && matches!(self.peek_at(1), Some(TokenKind::Name(n))
                    if matches!(n.as_ref(), "member" | "key" | "value")))
    }

    /// The type after a variable, if it has one.
    fn parse_declared(&mut self) -> Result<Option<SequenceType>> {
        if self.eat_kw("as") {
            self.parse_sequence_type().map(Some)
        } else {
            Ok(None)
        }
    }

    /// `return` and its expression. XPath 4.0 also allows another
    /// clause here.
    fn parse_return(&mut self) -> Result<Expr> {
        if !self.is_31() && self.is_clause_ahead() {
            return self.parse_clause();
        }
        self.expect_kw("return")?;
        self.parse_expr_single()
    }

    #[inline(never)]
    fn parse_clause(&mut self) -> Result<Expr> {
        if self.is_kw("let") { self.parse_let() } else { self.parse_for() }
    }

    fn parse_let(&mut self) -> Result<Expr> {
        self.expect_kw("let")?;
        let mut bindings = Vec::new();
        loop {
            self.expect(&TokenKind::Dollar, "'$'")?;
            let close = match self.peek_kind() {
                Some(TokenKind::LParen) => Some(TokenKind::RParen),
                Some(TokenKind::LBracket) => Some(TokenKind::RBracket),
                Some(TokenKind::LBrace) => Some(TokenKind::RBrace),
                _ => None,
            };
            if let Some(close) = close {
                self.advance(1);
                self.parse_destructuring(close, &mut bindings)?;
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
                continue;
            }
            let name = self.var_name()?;
            let ty = self.parse_declared()?;
            self.expect(&TokenKind::ColonEq, "':='")?;
            let val = self.parse_expr_single()?;
            bindings.push((name, convert(val, ty)));
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        let body = self.parse_return()?;
        Ok(Expr::Let { bindings, body: Box::new(body) })
    }

    /// `$($a, $b) := E`, `$[$a, $b] := E` and `${$a, $b} := E`, after
    /// the opening bracket (XPath 4.0 §4.14.2). Each is a binding of
    /// `E` to a hidden variable and one binding per part.
    fn parse_destructuring(
        &mut self,
        close: TokenKind,
        bindings: &mut Vec<(QNameRef, Expr)>,
    ) -> Result<()> {
        let parts = self.parse_destructuring_parts(close, bindings.len())?;
        for (name, ty, expr) in parts {
            bindings.push((name, convert(expr, ty)));
        }
        Ok(())
    }

    /// Parses `$($a, $b) := E`, `$[$a, $b] := E` or `${$a, $b} := E`
    /// after the opening bracket, returning `(name, declared_type,
    /// expr)` pairs.
    #[cfg_attr(not(feature = "xquery"), allow(dead_code))]
    pub(crate) fn parse_destructuring_parts(
        &mut self,
        close: TokenKind,
        part_id: usize,
    ) -> Result<Vec<(QNameRef, Option<SequenceType>, Expr)>> {
        let mut vars = Vec::new();
        loop {
            self.expect(&TokenKind::Dollar, "'$'")?;
            let name = self.var_name()?;
            vars.push((name, self.parse_declared()?));
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&close, "a closing bracket")?;
        let one =
            |item| SequenceType::Items { item, occurrence: Occurrence::One };
        let default = match close {
            TokenKind::RParen => None,
            TokenKind::RBracket => Some(one(ItemType::AnyArray)),
            _ => Some(one(ItemType::AnyMap)),
        };
        let ty = self.parse_declared()?;
        self.expect(&TokenKind::ColonEq, "':='")?;
        let value = convert(self.parse_expr_single()?, ty);
        // The parts see the variable by a name of its own, since a
        // binding can hold another destructuring.
        let whole = hidden(&format!("part{part_id}"));
        let mut out = Vec::with_capacity(vars.len() + 1);
        out.push((whole.clone(), default, value));
        let last = vars.len();
        for (i, (name, ty)) in vars.into_iter().enumerate() {
            let at = Expr::Literal(Atomic::integer(i as i64 + 1));
            let base = Expr::VarRef(whole.clone());
            let part = match close {
                TokenKind::RParen if i + 1 == last => {
                    fn_call("subsequence", vec![base, at])
                }
                TokenKind::RParen => {
                    Expr::Filter { base: Box::new(base), predicates: vec![at] }
                }
                TokenKind::RBracket => Expr::Lookup {
                    base: Box::new(base),
                    key: LookupKey::Integer(i as i64 + 1),
                },
                _ => Expr::Lookup {
                    base: Box::new(base),
                    key: LookupKey::Name(name.local().into()),
                },
            };
            out.push((name, ty, part));
        }
        Ok(out)
    }

    fn parse_for(&mut self) -> Result<Expr> {
        self.expect_kw("for")?;
        self.parse_for_bindings()
    }

    fn parse_for_bindings(&mut self) -> Result<Expr> {
        let over = if self.eat_kw("member") {
            ForEachKind::Member
        } else if self.is_kw("key") || self.is_kw("value") {
            ForEachKind::Entry
        } else {
            ForEachKind::Item
        };
        let mut name = None;
        let mut value = None;
        let mut position = None;
        let mut ty = None;
        let mut name_ty = None;
        let mut value_ty = None;
        if over == ForEachKind::Entry {
            if self.eat_kw("key") {
                self.expect(&TokenKind::Dollar, "'$'")?;
                name = Some(self.var_name()?);
                name_ty = self.parse_declared()?;
            }
            if self.eat_kw("value") {
                self.expect(&TokenKind::Dollar, "'$'")?;
                value = Some(self.var_name()?);
                value_ty = self.parse_declared()?;
            }
        } else {
            self.expect(&TokenKind::Dollar, "'$'")?;
            name = Some(self.var_name()?);
            ty = self.parse_declared()?;
            if over == ForEachKind::Member {
                name_ty = ty.take();
            }
        }
        if self.eat_kw("at") {
            self.expect(&TokenKind::Dollar, "'$'")?;
            position = Some(self.var_name()?);
        }
        self.expect_kw("in")?;
        let mut input = self.parse_expr_single()?;
        if let (ForEachKind::Item, Some(SequenceType::Items { item, .. })) =
            (over, ty)
        {
            let occurrence = Occurrence::ZeroOrMore;
            let ty = SequenceType::Items { item, occurrence };
            input = convert(input, Some(ty));
        }
        let more = self.eat(&TokenKind::Comma);
        let simple = over == ForEachKind::Item && position.is_none();
        let body = if more {
            self.parse_for_bindings()?
        } else {
            self.parse_return()?
        };
        let mut typed = Vec::new();
        for (var, ty) in [(&name, name_ty), (&value, value_ty)] {
            if let (Some(var), Some(ty)) = (var, ty) {
                let value = Expr::VarRef(var.clone());
                typed.push((var.clone(), convert(value, Some(ty))));
            }
        }
        let body = if typed.is_empty() {
            body
        } else {
            Expr::Let { bindings: typed, body: Box::new(body) }
        };
        match name {
            Some(name) if simple => {
                let mut bindings = vec![(name, input)];
                let body = match body {
                    Expr::For { bindings: rest, body } if more => {
                        bindings.extend(rest);
                        body
                    }
                    other => Box::new(other),
                };
                Ok(Expr::For { bindings, body })
            }
            name => Ok(Expr::ForEach {
                over,
                name,
                value,
                position,
                input: Box::new(input),
                body: Box::new(body),
            }),
        }
    }

    #[inline(never)]
    fn parse_quantified(&mut self) -> Result<Expr> {
        let every = self.eat_kw("every");
        if !every {
            self.expect_kw("some")?;
        }
        let mut bindings = Vec::new();
        loop {
            self.expect(&TokenKind::Dollar, "'$'")?;
            let name = self.var_name()?;
            let ty = self.parse_declared()?.map(|ty| match ty {
                SequenceType::Items { item, .. } => {
                    let occurrence = Occurrence::ZeroOrMore;
                    SequenceType::Items { item, occurrence }
                }
                empty => empty,
            });
            self.expect_kw("in")?;
            let val = self.parse_expr_single()?;
            bindings.push((name, convert(val, ty)));
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect_kw("satisfies")?;
        let satisfies = self.parse_expr_single()?;
        Ok(Expr::Quantified {
            every,
            bindings,
            satisfies: Box::new(satisfies),
        })
    }

    pub(crate) fn parse_or(&mut self) -> Result<Expr> {
        self.parse_binary(OR)
    }

    /// The binary operator here: how tightly it binds, what it does,
    /// and whether the result is negated.
    fn binary_op(&self) -> Option<(u8, BinaryOp, bool)> {
        let (level, op) = match self.peek_kind()? {
            TokenKind::Eq => (COMPARISON, BinaryOp::GenEq),
            TokenKind::Ne => (COMPARISON, BinaryOp::GenNe),
            TokenKind::Lt => (COMPARISON, BinaryOp::GenLt),
            TokenKind::Le => (COMPARISON, BinaryOp::GenLe),
            TokenKind::Gt => (COMPARISON, BinaryOp::GenGt),
            TokenKind::Ge => (COMPARISON, BinaryOp::GenGe),
            TokenKind::LtLt => (COMPARISON, BinaryOp::Precedes),
            TokenKind::GtGt => (COMPARISON, BinaryOp::Follows),
            TokenKind::PipePipe => (CONCAT, BinaryOp::Concat),
            TokenKind::Plus => (ADDITIVE, BinaryOp::Add),
            TokenKind::Minus => (ADDITIVE, BinaryOp::Sub),
            TokenKind::Star => (MULTIPLICATIVE, BinaryOp::Mul),
            TokenKind::Pipe => (UNION, BinaryOp::Union),
            TokenKind::Name(n) => match n.as_ref() {
                "or" => (OR, BinaryOp::Or),
                "and" => (AND, BinaryOp::And),
                "eq" => (COMPARISON, BinaryOp::ValEq),
                "ne" => (COMPARISON, BinaryOp::ValNe),
                "lt" => (COMPARISON, BinaryOp::ValLt),
                "le" => (COMPARISON, BinaryOp::ValLe),
                "gt" => (COMPARISON, BinaryOp::ValGt),
                "ge" => (COMPARISON, BinaryOp::ValGe),
                "is" => (COMPARISON, BinaryOp::Is),
                "precedes" => (COMPARISON, BinaryOp::Precedes),
                "follows" => (COMPARISON, BinaryOp::Follows),
                // The opposite of another one. They give an empty
                // sequence for an empty operand.
                "is-not" => return Some((COMPARISON, BinaryOp::Is, true)),
                "precedes-or-is" => {
                    return Some((COMPARISON, BinaryOp::Follows, true));
                }
                "follows-or-is" => {
                    return Some((COMPARISON, BinaryOp::Precedes, true));
                }
                // XPath 4.0 §4.18.
                "otherwise" => (OTHERWISE, BinaryOp::Otherwise),
                "to" => (RANGE, BinaryOp::To),
                "\u{d7}" => (MULTIPLICATIVE, BinaryOp::Mul),
                "div" | "\u{f7}" => (MULTIPLICATIVE, BinaryOp::Div),
                "idiv" => (MULTIPLICATIVE, BinaryOp::Idiv),
                "mod" => (MULTIPLICATIVE, BinaryOp::Mod),
                "union" => (UNION, BinaryOp::Union),
                "intersect" => (INTERSECT, BinaryOp::Intersect),
                "except" => (INTERSECT, BinaryOp::Except),
                _ => return None,
            },
            _ => return None,
        };
        Some((level, op, false))
    }

    /// Operands joined by operators that bind at least as tightly as
    /// `min`. This is a loop, because a function for each level would
    /// take most of the stack that a nested expression needs.
    fn parse_binary(&mut self, min: u8) -> Result<Expr> {
        // Operators whose right side is not complete.
        let mut open: Vec<(u8, BinaryOp, bool, Expr)> = Vec::new();
        loop {
            let mut right = self.parse_but_with()?;
            let mut next = self.binary_op().filter(|n| n.0 >= min);
            while let Some((level, op, not, left)) =
                open.pop_if(|o| next.is_none_or(|n| o.0 >= n.0))
            {
                // `1 = 2 = 3` and `1 to 2 to 3` are errors.
                if matches!(level, COMPARISON | RANGE)
                    && next.is_some_and(|n| n.0 == level)
                {
                    next = None;
                }
                right = Expr::Binary {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                };
                if not {
                    let not = fn_call("not", vec![Expr::ContextItem]);
                    right = Expr::Binary {
                        op: BinaryOp::SimpleMap,
                        left: Box::new(right),
                        right: Box::new(not),
                    };
                }
            }
            let Some((level, op, not)) = next else { return Ok(right) };
            self.advance(1);
            open.push((level, op, not, right));
        }
    }

    fn parse_but_with(&mut self) -> Result<Expr> {
        let mut expr = self.parse_instance_of()?;
        while self.is_kw("but")
            && matches!(self.peek_at(1), Some(TokenKind::Name(n))
                if n.as_ref() == "with")
        {
            self.advance(2);
            let changes = Box::new(self.parse_instance_of()?);
            expr = Expr::ButWith { record: Box::new(expr), changes };
        }
        Ok(expr)
    }

    fn parse_instance_of(&mut self) -> Result<Expr> {
        let expr = self.parse_treat_as()?;
        if self.eat_kw("instance") {
            self.expect_kw("of")?;
            let ty = self.parse_sequence_type()?;
            Ok(Expr::InstanceOf { expr: Box::new(expr), ty })
        } else {
            Ok(expr)
        }
    }

    fn parse_treat_as(&mut self) -> Result<Expr> {
        let mut expr = self.parse_castable_as()?;
        if self.is_kw("coerce") {
            self.advance(1);
            self.expect_kw("as")?;
            let ty = self.parse_sequence_type()?;
            expr = convert(expr, Some(ty));
        }
        if self.eat_kw("treat") {
            self.expect_kw("as")?;
            let ty = self.parse_sequence_type()?;
            Ok(Expr::TreatAs { expr: Box::new(expr), ty })
        } else {
            Ok(expr)
        }
    }

    fn parse_castable_as(&mut self) -> Result<Expr> {
        let expr = self.parse_cast_as()?;
        if self.eat_kw("castable") {
            self.expect_kw("as")?;
            let ty = self.parse_single_type()?;
            Ok(Expr::CastableAs { expr: Box::new(expr), ty })
        } else {
            Ok(expr)
        }
    }

    fn parse_cast_as(&mut self) -> Result<Expr> {
        let mut expr = self.parse_arrow()?;
        while self.eat(&TokenKind::Pipeline) {
            let right = Box::new(self.parse_arrow()?);
            expr = Expr::Pipeline { left: Box::new(expr), right };
        }
        if self.eat_kw("cast") {
            self.expect_kw("as")?;
            let ty = self.parse_single_type()?;
            Ok(Expr::CastAs { expr: Box::new(expr), ty })
        } else {
            Ok(expr)
        }
    }

    fn parse_single_type(&mut self) -> Result<SingleType> {
        // XPath 4.0 also allows choice and enumeration types here.
        let item = match self.parse_item_type()? {
            ItemType::Atomic(name) => {
                let optional = self.eat(&TokenKind::Question);
                return Ok(SingleType { name, item: None, optional });
            }
            other @ (ItemType::Choice(_)
            | ItemType::Enum(_)
            | ItemType::AnyMap
            | ItemType::Map { .. }
            | ItemType::AnyRecord
            | ItemType::Record { .. }
            | ItemType::AnyArray
            | ItemType::Array(_)) => other,
            _ => return Err(self.err("expected an atomic type to cast to")),
        };
        let optional = self.eat(&TokenKind::Question);
        let name = QNameRef::unprefixed("");
        Ok(SingleType { name, item: Some(Box::new(item)), optional })
    }

    pub(crate) fn parse_sequence_type(&mut self) -> Result<SequenceType> {
        if self.is_kw("empty-sequence")
            && self.peek_at(1) == Some(&TokenKind::LParen)
        {
            self.advance(2);
            self.expect(&TokenKind::RParen, "')'")?;
            return Ok(SequenceType::Empty);
        }
        let item = self.parse_item_type()?;
        let occurrence = self.parse_occurrence();
        Ok(SequenceType::Items { item, occurrence })
    }

    fn parse_occurrence(&mut self) -> Occurrence {
        if self.eat(&TokenKind::Question) {
            Occurrence::ZeroOrOne
        } else if self.eat(&TokenKind::Star) {
            Occurrence::ZeroOrMore
        } else if self.eat(&TokenKind::Plus) {
            Occurrence::OneOrMore
        } else {
            Occurrence::One
        }
    }

    pub(crate) fn parse_item_type(&mut self) -> Result<ItemType> {
        self.nested(Self::item_type)
    }

    fn item_type(&mut self) -> Result<ItemType> {
        #[cfg(feature = "xquery")]
        if self.is_xquery() && self.peek_kind() == Some(&TokenKind::Percent) {
            // Annotations do not affect which functions match.
            self.parse_annotations()?;
            if !self.is_kw("function") && !self.is_kw("fn") {
                return Err(self.err("expected a function test"));
            }
        }
        if self.eat(&TokenKind::LParen) {
            let mut types = vec![self.parse_item_type()?];
            while self.eat(&TokenKind::Pipe) {
                types.push(self.parse_item_type()?);
            }
            self.expect(&TokenKind::RParen, "')'")?;
            if types.len() == 1 {
                return Ok(types.remove(0));
            }
            return Ok(ItemType::Choice(types));
        }
        if self.is_kw("enum") && self.peek_at(1) == Some(&TokenKind::LParen) {
            self.advance(2);
            let mut values = Vec::new();
            loop {
                match self.bump().map(|t| t.kind) {
                    Some(TokenKind::StringLit(s)) => values.push(s),
                    _ => return Err(self.err("expected string in enum()")),
                }
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect(&TokenKind::RParen, "')'")?;
            return Ok(ItemType::Enum(values));
        }
        if self.is_kw("item") && self.peek_at(1) == Some(&TokenKind::LParen) {
            self.advance(2);
            self.expect(&TokenKind::RParen, "')'")?;
            return Ok(ItemType::AnyItem);
        }
        if self.is_kind_test_ahead() {
            return Ok(ItemType::Node(self.parse_kind_test()?));
        }
        if (self.is_kw("function") || self.is_kw("fn"))
            && self.peek_at(1) == Some(&TokenKind::LParen)
        {
            self.advance(2);
            if self.eat(&TokenKind::Star) {
                self.expect(&TokenKind::RParen, "')'")?;
                return Ok(ItemType::AnyFunction);
            }
            let mut params = Vec::new();
            let mut names = Vec::new();
            if !self.eat(&TokenKind::RParen) {
                loop {
                    // XPath 4.0 allows a parameter name here.
                    if self.eat(&TokenKind::Dollar) {
                        let name = self.parse_qname()?;
                        if names.contains(&name) {
                            return Err(Error::new(
                                ErrorCode::Xqst0039,
                                "two parameters have the same name",
                            ));
                        }
                        names.push(name);
                        self.expect_kw("as")?;
                    }
                    params.push(self.parse_sequence_type()?);
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                self.expect(&TokenKind::RParen, "')'")?;
            }
            self.expect_kw("as")?;
            let ret = self.parse_sequence_type()?;
            return Ok(ItemType::Function { params, ret: Box::new(ret) });
        }
        if self.is_kw("record") && self.peek_at(1) == Some(&TokenKind::LParen)
        {
            self.advance(2);
            if self.eat(&TokenKind::Star) {
                self.expect(&TokenKind::RParen, "')'")?;
                return Ok(ItemType::AnyRecord);
            }
            let mut fields: Vec<RecordField> = Vec::new();
            let mut extensible = false;
            if !self.eat(&TokenKind::RParen) {
                loop {
                    if self.open_records
                        && !fields.is_empty()
                        && self.eat(&TokenKind::Star)
                    {
                        extensible = true;
                        break;
                    }
                    let Some(
                        TokenKind::Name(name) | TokenKind::StringLit(name),
                    ) = self.bump().map(|t| t.kind)
                    else {
                        return Err(self.err("expected record field name"));
                    };
                    if fields.iter().any(|f| f.name == name) {
                        return Err(Error::new(
                            ErrorCode::Xpst0021,
                            "duplicate record field",
                        ));
                    }
                    let optional = self.eat(&TokenKind::Question);
                    let ty = self.parse_declared()?.unwrap_or(ANY);
                    fields.push(RecordField { name, ty, optional });
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                self.expect(&TokenKind::RParen, "')'")?;
            }
            return Ok(ItemType::Record { fields, extensible });
        }
        if self.is_kw("map") && self.peek_at(1) == Some(&TokenKind::LParen) {
            self.advance(2);
            if self.eat(&TokenKind::Star) {
                self.expect(&TokenKind::RParen, "')'")?;
                return Ok(ItemType::AnyMap);
            }
            let key = Box::new(self.parse_item_type()?);
            self.expect(&TokenKind::Comma, "','")?;
            let value = self.parse_sequence_type()?;
            self.expect(&TokenKind::RParen, "')'")?;
            return Ok(ItemType::Map { key, value: Box::new(value) });
        }
        if self.is_kw("array") && self.peek_at(1) == Some(&TokenKind::LParen) {
            self.advance(2);
            if self.eat(&TokenKind::Star) {
                let occ = if self.eat(&TokenKind::Question) {
                    Some(Occurrence::ZeroOrOne)
                } else if self.eat(&TokenKind::Star) {
                    Some(Occurrence::ZeroOrMore)
                } else if self.eat(&TokenKind::Plus) {
                    Some(Occurrence::OneOrMore)
                } else {
                    None
                };
                self.expect(&TokenKind::RParen, "')'")?;
                return Ok(match occ {
                    None => ItemType::AnyArray,
                    Some(occurrence) => {
                        ItemType::Array(Box::new(SequenceType::Items {
                            item: ItemType::AnyItem,
                            occurrence,
                        }))
                    }
                });
            }
            let member = self.parse_sequence_type()?;
            self.expect(&TokenKind::RParen, "')'")?;
            return Ok(ItemType::Array(Box::new(member)));
        }
        Ok(ItemType::Atomic(self.type_name()?))
    }

    fn parse_unary(&mut self) -> Result<Expr> {
        if self.eat(&TokenKind::Plus) {
            let expr = self.nested(Self::parse_unary)?;
            return Ok(Expr::Unary {
                op: UnaryOp::Plus,
                expr: Box::new(expr),
            });
        }
        if self.eat(&TokenKind::Minus) {
            let expr = self.nested(Self::parse_unary)?;
            return Ok(Expr::Unary {
                op: UnaryOp::Minus,
                expr: Box::new(expr),
            });
        }
        self.parse_simple_map()
    }

    fn parse_arrow(&mut self) -> Result<Expr> {
        let mut expr = self.parse_unary()?;
        loop {
            let mapped = self.peek_kind() == Some(&TokenKind::MapArrow);
            if !mapped && self.peek_kind() != Some(&TokenKind::Arrow) {
                break;
            }
            self.advance(1);
            // `E =!> f(A)` is `for $x in E return $x => f(A)`.
            let input = mapped.then(|| {
                let item = Expr::VarRef(hidden("item"));
                core::mem::replace(&mut expr, item)
            });
            expr = self.parse_arrow_target(expr)?;
            if let Some(input) = input {
                expr = Expr::For {
                    bindings: vec![(hidden("item"), input)],
                    body: Box::new(expr),
                };
            }
        }
        Ok(expr)
    }

    fn parse_arrow_target(&mut self, expr: Expr) -> Result<Expr> {
        let callee = {
            if self.is_inline_function_ahead() {
                self.parse_inline_function()?
            } else if matches!(
                self.peek_kind(),
                Some(TokenKind::Dollar | TokenKind::LParen)
            ) || self.peek_at(1) == Some(&TokenKind::Hash)
            {
                self.parse_primary()?
            } else if self.peek_kind() == Some(&TokenKind::LBracket) {
                self.parse_square_array()?
            } else if self.is_kw("array")
                && self.peek_at(1) == Some(&TokenKind::LBrace)
            {
                self.parse_curly_array()?
            } else if self.peek_kind() == Some(&TokenKind::LBrace)
                || (self.is_kw("map")
                    && self.peek_at(1) == Some(&TokenKind::LBrace))
            {
                self.parse_map_ctor()?
            } else {
                let name = self.parse_qname()?;
                self.check_function_name(&name)?;
                let name = self.resolve(name, NameUse::Function)?;
                let args = self.parse_call_args()?;
                if has_keywords(&args) {
                    let first = core::iter::once(Some(expr));
                    let args = first.chain(args).map(argument).collect();
                    return Ok(Expr::FunctionCall { name, args });
                }
                if args.iter().all(Option::is_some) {
                    return Ok(Expr::Arrow {
                        base: Box::new(expr),
                        name,
                        args: args.into_iter().flatten().collect(),
                    });
                }
                let arity = args.len() + 1;
                let callee = Box::new(Expr::NamedFunctionRef { name, arity });
                let first = core::iter::once(Some(expr));
                return Ok(Expr::DynamicCall {
                    callee,
                    args: first.chain(args).collect(),
                });
            }
        };
        let mut args = vec![Some(expr)];
        args.extend(self.parse_opt_arg_list()?);
        Ok(Expr::DynamicCall { callee: Box::new(callee), args })
    }

    fn is_inline_function_ahead(&self) -> bool {
        (self.is_kw("function") || self.is_kw("fn"))
            && matches!(
                self.peek_at(1),
                Some(TokenKind::LParen | TokenKind::LBrace)
            )
    }

    fn parse_simple_map(&mut self) -> Result<Expr> {
        #[cfg(feature = "xquery")]
        if self.is_xquery() {
            if let Some(expr) = self.parse_xq_value()? {
                return Ok(expr);
            }
        }
        let mut expr = self.parse_path()?;
        while self.eat(&TokenKind::Bang) {
            let right = self.parse_path()?;
            expr = Expr::Binary {
                op: BinaryOp::SimpleMap,
                left: Box::new(expr),
                right: Box::new(right),
            };
        }
        Ok(expr)
    }

    fn parse_path(&mut self) -> Result<Expr> {
        let mut expr = if self.eat(&TokenKind::Slash) {
            if self.starts_relative_step() {
                let first = self.parse_step_expr()?;
                Expr::Path {
                    base: Box::new(Expr::Root),
                    step: Box::new(first),
                }
            } else {
                Expr::Root
            }
        } else if self.eat(&TokenKind::SlashSlash) {
            let first = self.parse_step_expr()?;
            let dos = Expr::Step(Step {
                axis: Axis::DescendantOrSelf,
                test: NodeTest::AnyNode,
                predicates: Vec::new(),
            });
            let base =
                Expr::Path { base: Box::new(Expr::Root), step: Box::new(dos) };
            Expr::Path { base: Box::new(base), step: Box::new(first) }
        } else {
            self.parse_step_expr()?
        };

        loop {
            if self.eat(&TokenKind::Slash) {
                let step = self.parse_step_expr()?;
                expr =
                    Expr::Path { base: Box::new(expr), step: Box::new(step) };
            } else if self.eat(&TokenKind::SlashSlash) {
                let step = self.parse_step_expr()?;
                let dos = Expr::Step(Step {
                    axis: Axis::DescendantOrSelf,
                    test: NodeTest::AnyNode,
                    predicates: Vec::new(),
                });
                let base =
                    Expr::Path { base: Box::new(expr), step: Box::new(dos) };
                expr =
                    Expr::Path { base: Box::new(base), step: Box::new(step) };
            } else {
                break;
            }
        }
        Ok(expr)
    }

    fn starts_direct_elem(&self) -> bool {
        let Some(tok) = self.peek() else {
            return false;
        };
        if tok.kind != TokenKind::Lt {
            return false;
        }
        let rest = &self.lex.src[tok.start + 1..];
        let mut chars = rest.chars();
        let Some(ch) = chars.next() else {
            return false;
        };
        // A direct constructor starts immediately after `<` with a
        // name, comment (`<!--`), PI (`<?`), or CDATA (`<![`).
        if matches!(ch, '!' | '?') {
            return true;
        }
        if !(ch.is_ascii_alphabetic() || ch == '_' || !ch.is_ascii()) {
            return false;
        }
        // Skip the tag name and see if the next token looks like tag
        // syntax (`>`, `/>`, or attribute name `=`) rather than an
        // expression operator like `/<a div 3`.
        let after = rest.trim_start_matches(|c: char| {
            c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ':')
        });
        if after.starts_with('>') || after.starts_with("/>") {
            return true;
        }
        let after_ws = after.trim_start_matches([' ', '\t', '\r', '\n']);
        if after_ws.len() == after.len() {
            return false;
        }
        let after_attr = after_ws.trim_start_matches(|c: char| {
            c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ':')
        });
        after_attr.trim_start_matches([' ', '\t', '\r', '\n']).starts_with('=')
    }

    fn starts_relative_step(&self) -> bool {
        let xq_step = if self.is_31() {
            matches!(
                self.peek_kind(),
                Some(TokenKind::Lt | TokenKind::StringConstructor)
            )
        } else {
            self.starts_direct_elem()
                || matches!(
                    self.peek_kind(),
                    Some(TokenKind::StringConstructor)
                )
        };
        (self.is_xquery() && xq_step)
            || matches!(
                self.peek_kind(),
                Some(
                    TokenKind::Name(_)
                        | TokenKind::PrefixedName { .. }
                        | TokenKind::BracedName { .. }
                        | TokenKind::PrefixWildcard(_)
                        | TokenKind::LocalWildcard(_)
                        | TokenKind::Star
                        | TokenKind::At
                        | TokenKind::Dot
                        | TokenKind::DotDot
                        | TokenKind::LParen
                        | TokenKind::LBracket
                        | TokenKind::Question
                        | TokenKind::Dollar
                        | TokenKind::StringLit(_)
                        | TokenKind::IntLit(_)
                        | TokenKind::DecimalLit(_)
                        | TokenKind::DoubleLit(_)
                        | TokenKind::Template(_)
                        | TokenKind::Hash
                )
            )
    }

    fn parse_step_expr(&mut self) -> Result<Expr> {
        #[cfg(feature = "xquery")]
        if self.is_xquery() {
            if let Some(expr) = self.parse_xq_primary()? {
                return self.parse_postfix_tail(expr);
            }
        }
        if !self.is_xquery() {
            if let Some(expr) = self.parse_constructor()? {
                return self.parse_postfix_tail(expr);
            }
        }
        let is_kind = self.is_kind_test_ahead();
        let is_axis = matches!(self.peek_kind(), Some(TokenKind::Name(_)))
            && self.peek_at(1) == Some(&TokenKind::ColonColon);
        if is_axis
            || is_kind
            || matches!(
                self.peek_kind(),
                Some(
                    TokenKind::At
                        | TokenKind::DotDot
                        | TokenKind::Star
                        | TokenKind::PrefixWildcard(_)
                        | TokenKind::LocalWildcard(_)
                )
            )
        {
            return self.parse_axis_step();
        }

        let is_map_ctor =
            self.is_kw("map") && self.peek_at(1) == Some(&TokenKind::LBrace);
        let is_array_ctor =
            self.is_kw("array") && self.peek_at(1) == Some(&TokenKind::LBrace);
        let is_inline_fn = self.is_inline_function_ahead();

        let base = match self.peek_kind() {
            Some(TokenKind::Dot) => {
                self.advance(1);
                Expr::ContextItem
            }
            Some(TokenKind::Question) => {
                self.advance(1);
                Expr::UnaryLookup(self.parse_lookup_key()?)
            }
            Some(TokenKind::LBracket) => self.parse_square_array()?,
            // XPath 4.0 allows `{ k: v }` without `map`.
            Some(TokenKind::LBrace) => self.parse_map_ctor()?,
            _ if is_map_ctor => self.parse_map_ctor()?,
            _ if is_array_ctor => self.parse_curly_array()?,
            _ if is_inline_fn => self.parse_inline_function()?,
            Some(
                TokenKind::StringLit(_)
                | TokenKind::IntLit(_)
                | TokenKind::DecimalLit(_)
                | TokenKind::DoubleLit(_)
                | TokenKind::Template(_)
                | TokenKind::Hash
                | TokenKind::Dollar
                | TokenKind::LParen,
            ) => self.parse_primary()?,
            Some(
                TokenKind::Name(_)
                | TokenKind::PrefixedName { .. }
                | TokenKind::BracedName { .. },
            ) => {
                if self.peek_at(1) == Some(&TokenKind::LParen)
                    || self.peek_at(1) == Some(&TokenKind::Hash)
                {
                    self.parse_primary()?
                } else {
                    return self.parse_axis_step();
                }
            }
            _ => {
                return Err(self.err(&format!(
                    "expected step or primary expression, found {:?}",
                    self.peek_kind()
                )));
            }
        };
        self.parse_postfix_tail(base)
    }

    /// A computed node constructor, such as `element #a { E }` or
    /// `text { E }` (XPath 4.0 §4.13.2).
    #[inline(never)]
    fn parse_constructor(&mut self) -> Result<Option<Expr>> {
        let Some(TokenKind::Name(word)) = self.peek_kind() else {
            return Ok(None);
        };
        let brace = self.peek_at(1) == Some(&TokenKind::LBrace);
        let named = self.peek_at(1) == Some(&TokenKind::Hash)
            && matches!(
                self.peek_at(2),
                Some(
                    TokenKind::Name(_)
                        | TokenKind::PrefixedName { .. }
                        | TokenKind::BracedName { .. }
                )
            );
        let (kind, has_name) = match word.as_ref() {
            "document" if brace => (NodeKind::Document, false),
            "text" if brace => (NodeKind::Text, false),
            "comment" if brace => (NodeKind::Comment, false),
            "element" if brace || named => (NodeKind::Element, true),
            "attribute" if brace || named => (NodeKind::Attribute, true),
            "namespace" if brace || named => (NodeKind::Namespace, true),
            "processing-instruction" if brace || named => {
                (NodeKind::ProcessingInstruction, true)
            }
            _ => return Ok(None),
        };
        self.advance(1);
        let name = if !has_name {
            None
        } else if brace {
            if self.peek_at(1) == Some(&TokenKind::RBrace) {
                return Err(self.err("expected a name expression"));
            }
            Some(alloc::sync::Arc::new(self.parse_braced()?))
        } else {
            self.advance(1);
            let name = self.parse_qname()?;
            let plain =
                matches!(name, QNameRef::Prefixed { prefix: None, .. });
            if !plain
                && !matches!(kind, NodeKind::Element | NodeKind::Attribute)
            {
                return Err(self.err("expected a name without a prefix"));
            }
            Some(alloc::sync::Arc::new(Expr::QName(name)))
        };
        let content = Some(alloc::sync::Arc::new(self.parse_braced()?));
        Ok(Some(Expr::Construct { kind, name, content }))
    }

    fn parse_postfix_tail(&mut self, mut expr: Expr) -> Result<Expr> {
        loop {
            if self.eat(&TokenKind::LBracket) {
                let pred = self.parse_expr()?;
                self.expect(&TokenKind::RBracket, "']'")?;
                match expr {
                    Expr::Filter { ref mut predicates, .. } => {
                        predicates.push(pred);
                    }
                    other => {
                        expr = Expr::Filter {
                            base: Box::new(other),
                            predicates: vec![pred],
                        };
                    }
                }
            } else if self.eat(&TokenKind::Question) {
                let key = self.parse_lookup_key()?;
                expr = Expr::Lookup { base: Box::new(expr), key };
            } else if self.eat(&TokenKind::MethodArrow) {
                let Some(TokenKind::Name(name)) = self.bump().map(|t| t.kind)
                else {
                    return Err(self.err("expected a method name"));
                };
                let args = self.parse_opt_arg_list()?;
                let args = args.into_iter().collect::<Option<Vec<_>>>();
                let args = args.ok_or_else(|| {
                    self.err("a method call has no placeholders")
                })?;
                expr = Expr::MethodCall { base: Box::new(expr), name, args };
            } else if self.peek_kind() == Some(&TokenKind::LParen) {
                let args = self.parse_opt_arg_list()?;
                expr = Expr::DynamicCall { callee: Box::new(expr), args };
            } else {
                break;
            }
        }
        Ok(expr)
    }

    #[inline(never)]
    fn parse_lookup_key(&mut self) -> Result<LookupKey> {
        let number = matches!(
            self.peek_kind(),
            Some(TokenKind::DecimalLit(_) | TokenKind::DoubleLit(_))
        );
        if number && self.is_31() {
            return Err(self.err("a lookup key must be an integer"));
        }
        match self.peek_kind().cloned() {
            Some(TokenKind::Star) => {
                self.advance(1);
                Ok(LookupKey::Wildcard)
            }
            Some(TokenKind::Name(n)) => {
                self.advance(1);
                Ok(LookupKey::Name(n))
            }
            Some(TokenKind::IntLit(s)) => {
                self.advance(1);
                let idx = s.parse::<i64>().map_err(|_| {
                    self.err(&format!("invalid lookup integer: {s}"))
                })?;
                Ok(LookupKey::Integer(idx))
            }
            Some(TokenKind::StringLit(n)) => {
                self.advance(1);
                Ok(LookupKey::Expr(Box::new(Expr::Literal(Atomic::String(n)))))
            }
            Some(TokenKind::Dot) => {
                self.advance(1);
                Ok(LookupKey::Expr(Box::new(Expr::ContextItem)))
            }
            Some(
                TokenKind::LParen
                | TokenKind::Dollar
                | TokenKind::Hash
                | TokenKind::DecimalLit(_)
                | TokenKind::DoubleLit(_),
            ) => Ok(LookupKey::Expr(Box::new(self.parse_primary()?))),
            other => Err(self.err(&format!(
                "expected lookup key after '?', found {other:?}"
            ))),
        }
    }

    #[inline(never)]
    fn parse_map_ctor(&mut self) -> Result<Expr> {
        if self.is_kw("map") {
            self.advance(1);
        } else if self.lex.xpath31 {
            return Err(self.err("expected 'map'"));
        }
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut entries = Vec::new();
        if self.eat(&TokenKind::RBrace) {
            return Ok(Expr::MapConstructor(entries));
        }
        loop {
            let key = self.parse_expr_single()?;
            let val = if self.eat(&TokenKind::Colon) {
                Some(self.parse_expr_single()?)
            } else if self.is_31() {
                return Err(self.err("expected ':'"));
            } else {
                None
            };
            entries.push((key, val));
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(Expr::MapConstructor(entries))
    }

    #[inline(never)]
    fn parse_curly_array(&mut self) -> Result<Expr> {
        self.expect_kw("array")?;
        self.expect(&TokenKind::LBrace, "'{'")?;
        if self.eat(&TokenKind::RBrace) {
            return Ok(Expr::ArrayConstructor {
                square: false,
                items: Vec::new(),
            });
        }
        let body = self.parse_expr()?;
        self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(Expr::ArrayConstructor { square: false, items: vec![body] })
    }

    #[inline(never)]
    fn parse_square_array(&mut self) -> Result<Expr> {
        self.expect(&TokenKind::LBracket, "'['")?;
        if self.eat(&TokenKind::RBracket) {
            return Ok(Expr::ArrayConstructor {
                square: true,
                items: Vec::new(),
            });
        }
        let mut items = Vec::new();
        loop {
            items.push(self.parse_expr_single()?);
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RBracket, "']'")?;
        Ok(Expr::ArrayConstructor { square: true, items })
    }

    pub(crate) fn parse_primary(&mut self) -> Result<Expr> {
        match self.bump().map(|t| t.kind) {
            Some(TokenKind::StringLit(s)) => {
                Ok(Expr::Literal(Atomic::String(s)))
            }
            Some(TokenKind::IntLit(s)) => {
                Ok(Expr::Literal(Atomic::Integer(Integer::parse(&s)?)))
            }
            Some(TokenKind::DecimalLit(s)) => {
                Ok(Expr::Literal(Atomic::Decimal(DecimalValue::parse(&s)?)))
            }
            Some(TokenKind::DoubleLit(s)) => {
                let v = s.parse::<f64>().map_err(|_| {
                    Error::new(
                        ErrorCode::Foca0002,
                        format!("invalid double literal: {s}"),
                    )
                })?;
                Ok(Expr::Literal(Atomic::Double(v)))
            }
            Some(TokenKind::Dollar) => Ok(Expr::VarRef(self.var_name()?)),
            Some(TokenKind::Hash) => {
                if let Some(TokenKind::BracedName {
                    uri,
                    prefix: Some(prefix),
                    local,
                }) = self.peek_kind()
                {
                    let name =
                        exi::OwnedName::new(uri, local).with_prefix(prefix);
                    self.advance(1);
                    return Ok(Expr::Literal(Atomic::QName(name)));
                }
                let q = self.parse_qname()?;
                #[cfg(feature = "xquery")]
                if let Some(xq) = &self.xq {
                    if let QNameRef::Prefixed { prefix: Some(p), local } = &q {
                        let uri = xq.uri(p)?;
                        let name =
                            exi::OwnedName::new(&uri, local).with_prefix(p);
                        return Ok(Expr::Literal(Atomic::QName(name)));
                    }
                    return Ok(Expr::QName(xq.resolve(q, NameUse::Plain)?));
                }
                Ok(Expr::QName(q))
            }
            Some(TokenKind::Template(parts)) => {
                let mut args = vec![Expr::Literal(Atomic::string(""))];
                for (text, source) in parts {
                    if !text.is_empty() {
                        args.push(Expr::Literal(Atomic::String(text)));
                    }
                    let value = if self.is_xquery() {
                        #[cfg(feature = "xquery")]
                        {
                            let mut lex = Lexer::new(&source);
                            lex.xquery = self.lex.xquery;
                            lex.xpath31 = self.lex.xpath31;
                            lex.xml11 = self.lex.xml11;
                            let mut inner = Parser {
                                lex,
                                tokens: Vec::new(),
                                pos: 0,
                                lex_err: None,
                                open_records: self.open_records,
                                nesting: self.nesting,
                                xq: self.xq.take(),
                            };
                            inner.fill();
                            let parsed = if inner.is_eof() {
                                Ok(None)
                            } else {
                                inner.parse_expr().and_then(|v| {
                                    if inner.is_eof() {
                                        Ok(Some(v))
                                    } else {
                                        Err(inner.err(
                                            "unexpected token in string \
                                             template",
                                        ))
                                    }
                                })
                            };
                            self.xq = inner.xq;
                            parsed?
                        }
                        #[cfg(not(feature = "xquery"))]
                        unreachable!()
                    } else {
                        let mut inner = Parser::new(&source)?;
                        inner.nesting = self.nesting;
                        if inner.is_eof() {
                            None
                        } else {
                            let value = inner.parse_expr()?;
                            if !inner.is_eof() {
                                return Err(self.err(
                                    "unexpected token in string template",
                                ));
                            }
                            Some(value)
                        }
                    };
                    if let Some(value) = value {
                        let space = Expr::Literal(Atomic::string(" "));
                        args.push(fn_call("string-join", vec![value, space]));
                    }
                }
                let first = args.remove(0);
                Ok(args.into_iter().fold(first, |left, right| Expr::Binary {
                    op: BinaryOp::Concat,
                    left: Box::new(left),
                    right: Box::new(right),
                }))
            }
            Some(TokenKind::LParen) => {
                if self.eat(&TokenKind::RParen) {
                    return Ok(Expr::Sequence(Vec::new()));
                }
                let inner = self.parse_expr()?;
                self.expect(&TokenKind::RParen, "')'")?;
                Ok(inner)
            }
            Some(TokenKind::Name(n)) => {
                self.parse_named_call_or_ref(QNameRef::Prefixed {
                    prefix: None,
                    local: n,
                })
            }
            Some(TokenKind::PrefixedName { prefix, local }) => self
                .parse_named_call_or_ref(QNameRef::Prefixed {
                    prefix: Some(prefix),
                    local,
                }),
            Some(TokenKind::BracedName { uri, local, .. }) => {
                self.parse_named_call_or_ref(QNameRef::Braced { uri, local })
            }
            other => Err(self.err(&format!(
                "expected primary expression, found {other:?}"
            ))),
        }
    }

    pub(crate) fn parse_inline_function(&mut self) -> Result<Expr> {
        if !self.eat_kw("fn") {
            self.expect_kw("function")?;
        }
        if self.peek_kind() == Some(&TokenKind::LBrace) {
            // A focus function: its argument is the context value.
            let body = Expr::Pipeline {
                left: Box::new(Expr::VarRef(hidden("item"))),
                right: Box::new(self.parse_braced()?),
            };
            return Ok(Expr::InlineFunction {
                params: vec![(hidden("item"), None)],
                ret: None,
                body: alloc::sync::Arc::new(body),
            });
        }
        self.expect(&TokenKind::LParen, "'('")?;
        let mut params = Vec::new();
        if !self.eat(&TokenKind::RParen) {
            loop {
                self.expect(&TokenKind::Dollar, "'$'")?;
                let name = self.var_name()?;
                let ty = if self.eat_kw("as") {
                    Some(self.parse_sequence_type()?)
                } else {
                    None
                };
                params.push((name, ty));
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect(&TokenKind::RParen, "')'")?;
        }
        let ret = if self.eat_kw("as") {
            Some(self.parse_sequence_type()?)
        } else {
            None
        };
        self.expect(&TokenKind::LBrace, "'{'")?;
        let body = if self.eat(&TokenKind::RBrace) {
            Expr::Sequence(Vec::new())
        } else {
            let inner = self.parse_expr()?;
            self.expect(&TokenKind::RBrace, "'}'")?;
            inner
        };
        Ok(Expr::InlineFunction {
            params,
            ret,
            body: alloc::sync::Arc::new(body),
        })
    }

    fn parse_named_call_or_ref(&mut self, name: QNameRef) -> Result<Expr> {
        self.check_function_name(&name)?;
        let name = self.resolve(name, NameUse::Function)?;
        if self.eat(&TokenKind::Hash) {
            let Some(Token { kind: TokenKind::IntLit(s), start, end }) =
                self.bump()
            else {
                return Err(self.err("expected integer arity after '#'"));
            };
            // Not `0x1`, which is an integer elsewhere.
            let digits = self.lex.src[start..end].bytes();
            if !digits.into_iter().all(|b| b == b'_' || b.is_ascii_digit()) {
                return Err(self.err("an arity is written in digits"));
            }
            let arity = s.parse::<usize>().map_err(|_| {
                Error::new(
                    ErrorCode::Foar0002,
                    "function arity exceeds implementation limit",
                )
            })?;
            return Ok(Expr::NamedFunctionRef { name, arity });
        }
        let args = self.parse_call_args()?;
        if has_keywords(&args) {
            let args = args.into_iter().map(argument).collect();
            return Ok(Expr::FunctionCall { name, args });
        }
        if args.iter().any(Option::is_none) {
            let arity = args.len();
            Ok(Expr::DynamicCall {
                callee: Box::new(Expr::NamedFunctionRef { name, arity }),
                args,
            })
        } else {
            Ok(Expr::FunctionCall {
                name,
                args: args.into_iter().flatten().collect(),
            })
        }
    }

    /// The arguments of a static call, which can end with keyword
    /// arguments: `f(1, name := 2)` (XPath 4.0 §4.6.1.1).
    fn parse_call_args(&mut self) -> Result<Vec<Option<Expr>>> {
        self.parse_args(true)
    }

    fn parse_opt_arg_list(&mut self) -> Result<Vec<Option<Expr>>> {
        self.parse_args(false)
    }

    fn parse_args(&mut self, keywords: bool) -> Result<Vec<Option<Expr>>> {
        self.expect(&TokenKind::LParen, "'('")?;
        if self.eat(&TokenKind::RParen) {
            return Ok(Vec::new());
        }
        let mut args: Vec<Option<Expr>> = Vec::new();
        loop {
            let name =
                if keywords && self.peek_at(1) == Some(&TokenKind::ColonEq) {
                    let name = self.parse_qname()?;
                    self.advance(1);
                    let same = |a: &Option<Expr>| {
                        matches!(a, Some(Expr::Argument { name: Some(n), .. })
                        if *n == name)
                    };
                    if args.iter().any(same) {
                        return Err(Error::new(
                            ErrorCode::Xpst0017,
                            "a keyword is used twice",
                        ));
                    }
                    Some(name)
                } else if has_keywords(&args) {
                    return Err(self.err("keyword arguments come last"));
                } else {
                    None
                };
            let arg = if self.peek_kind() == Some(&TokenKind::Question)
                && matches!(
                    self.peek_at(1),
                    Some(TokenKind::Comma | TokenKind::RParen)
                ) {
                self.advance(1);
                None
            } else {
                Some(self.parse_expr_single()?)
            };
            args.push(match name {
                Some(_) => {
                    Some(Expr::Argument { name, value: arg.map(Box::new) })
                }
                None => arg,
            });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RParen, "')'")?;
        Ok(args)
    }

    pub(crate) fn check_function_name(&self, name: &QNameRef) -> Result<()> {
        let version = match name.local() {
            "empty-sequence" => self.is_31(),
            "enum" | "jnode" | "record" | "type" | "xnode" => !self.is_31(),
            _ => true,
        };
        if version
            && matches!(name, QNameRef::Prefixed { prefix: None, .. })
            && matches!(
                name.local(),
                "array"
                    | "attribute"
                    | "comment"
                    | "document-node"
                    | "element"
                    | "empty-sequence"
                    | "enum"
                    | "fn"
                    | "function"
                    | "if"
                    | "item"
                    | "jnode"
                    | "map"
                    | "namespace-node"
                    | "node"
                    | "processing-instruction"
                    | "record"
                    | "schema-attribute"
                    | "schema-element"
                    | "switch"
                    | "text"
                    | "type"
                    | "typeswitch"
                    | "xnode"
            )
        {
            return Err(Error::new(
                ErrorCode::Xpst0003,
                "reserved function name",
            ));
        }
        Ok(())
    }

    #[inline(never)]
    fn parse_axis_step(&mut self) -> Result<Expr> {
        if self.eat(&TokenKind::DotDot) {
            let predicates = self.parse_predicates()?;
            return Ok(Expr::Step(Step {
                axis: Axis::Parent,
                test: NodeTest::AnyNode,
                predicates,
            }));
        }
        let axis = if self.eat(&TokenKind::At) {
            Axis::Attribute
        } else if matches!(self.peek_kind(), Some(TokenKind::Name(_)))
            && self.peek_at(1) == Some(&TokenKind::ColonColon)
        {
            let Some(Token { kind: TokenKind::Name(name), .. }) = self.bump()
            else {
                unreachable!()
            };
            self.advance(1); // `::`
            Axis::parse(&name)
                .ok_or_else(|| self.err(&format!("unknown axis '{name}'")))?
        } else if self.is_kind_test_ahead()
            && (self.is_kw("attribute") || self.is_kw("schema-attribute"))
        {
            Axis::Attribute
        } else if (!self.is_xquery() || !self.is_31())
            && self.is_kind_test_ahead()
            && self.is_kw("namespace-node")
        {
            Axis::Namespace
        } else {
            Axis::Child
        };
        if self.peek_kind() == Some(&TokenKind::LBrace) {
            // XPath 4.0: `child::{ E }`.
            let keys = Box::new(self.parse_braced()?);
            let predicates = self.parse_predicates()?;
            return Ok(Expr::DynamicStep { axis, keys, predicates });
        }
        let test = self.parse_node_test(axis == Axis::Attribute)?;
        let predicates = self.parse_predicates()?;
        Ok(Expr::Step(Step { axis, test, predicates }))
    }

    fn is_kind_test_ahead(&self) -> bool {
        if self.peek_at(1) != Some(&TokenKind::LParen) {
            return false;
        }
        matches!(
            self.peek_kind(),
            Some(TokenKind::Name(n))
                if matches!(
                    n.as_ref(),
                    "node"
                        | "xnode"
                        | "jnode"
                        | "text"
                        | "comment"
                        | "processing-instruction"
                        | "document-node"
                        | "element"
                        | "attribute"
                        | "namespace-node"
                        | "schema-element"
                        | "schema-attribute"
                )
        )
    }

    fn parse_node_test(&mut self, attribute: bool) -> Result<NodeTest> {
        // XPath 4.0: `child::(a|b)` and `@(a|b)`.
        if self.eat(&TokenKind::LParen) {
            let mut tests = Vec::new();
            while tests.is_empty() || self.eat(&TokenKind::Pipe) {
                if self.peek_kind() == Some(&TokenKind::LParen) {
                    return Err(self.err("expected a node test"));
                }
                tests.push(self.parse_node_test(attribute)?);
            }
            self.expect(&TokenKind::RParen, "')'")?;
            return Ok(if tests.len() == 1 {
                tests.remove(0)
            } else {
                NodeTest::Choice(tests)
            });
        }
        if self.is_kind_test_ahead() {
            return self.parse_kind_test();
        }
        Ok(NodeTest::Name(self.name_test(attribute)?))
    }

    /// `jnode(K, T)` after its opening parenthesis (XPath 4.0 §3.2.12).
    fn parse_jnode_test(&mut self) -> Result<NodeTest> {
        if self.eat(&TokenKind::RParen) {
            return Ok(NodeTest::JNode { key: JKey::Any, value: None });
        }
        let negative = self.eat(&TokenKind::Minus);
        let key = match self.peek_kind().cloned() {
            Some(TokenKind::Star) if !negative => {
                self.advance(1);
                JKey::Any
            }
            Some(TokenKind::LParen) if !negative => {
                self.advance(1);
                self.expect(&TokenKind::RParen, "')'")?;
                JKey::Root
            }
            Some(TokenKind::Name(n))
                if !negative
                    && self.peek_at(1) == Some(&TokenKind::LParen) =>
            {
                self.advance(2);
                self.expect(&TokenKind::RParen, "')'")?;
                match n.as_ref() {
                    "true" => JKey::Is(Atomic::boolean(true)),
                    "false" => JKey::Is(Atomic::boolean(false)),
                    _ => return Err(self.err("expected a constant")),
                }
            }
            Some(TokenKind::Name(n)) if !negative => {
                self.advance(1);
                JKey::Is(Atomic::String(n))
            }
            _ => match self.parse_primary()? {
                Expr::Literal(a) if negative => {
                    JKey::Is(super::eval::numeric::negate(a)?)
                }
                Expr::Literal(a) => JKey::Is(a),
                Expr::QName(q) if !negative => JKey::Name(q),
                _ => return Err(self.err("expected a constant")),
            },
        };
        let value = if self.eat(&TokenKind::Comma) {
            Some(Box::new(self.parse_sequence_type()?))
        } else {
            None
        };
        self.expect(&TokenKind::RParen, "')'")?;
        Ok(NodeTest::JNode { key, value })
    }

    fn parse_kind_test(&mut self) -> Result<NodeTest> {
        let Some(Token { kind: TokenKind::Name(name), .. }) = self.bump()
        else {
            return Err(self.err("expected kind test name"));
        };
        self.expect(&TokenKind::LParen, "'('")?;
        let test = match name.as_ref() {
            "node" => NodeTest::AnyNode,
            "xnode" => NodeTest::XNode,
            "jnode" => return self.parse_jnode_test(),
            "text" => NodeTest::Text,
            "comment" => NodeTest::Comment,
            "namespace-node" => NodeTest::NamespaceNode,
            "schema-element" => NodeTest::SchemaElement(self.type_name()?),
            "schema-attribute" => NodeTest::SchemaAttribute(self.type_name()?),
            "processing-instruction" => {
                if self.peek_kind() == Some(&TokenKind::RParen) {
                    NodeTest::ProcessingInstruction(None)
                } else {
                    match self.bump().map(|t| t.kind) {
                        Some(TokenKind::StringLit(s)) if self.is_xquery() => {
                            let s = s.split_ascii_whitespace();
                            let s = s.collect::<Vec<_>>().join(" ");
                            if !super::eval::ncname(&s) {
                                return Err(Error::new(
                                    ErrorCode::Xpty0004,
                                    "a target is an NCName",
                                ));
                            }
                            NodeTest::ProcessingInstruction(Some(s.into()))
                        }
                        Some(TokenKind::StringLit(s))
                        | Some(TokenKind::Name(s)) => {
                            NodeTest::ProcessingInstruction(Some(s))
                        }
                        other => {
                            return Err(self.err(&format!(
                                "invalid processing-instruction test: {other:?}"
                            )));
                        }
                    }
                }
            }
            "document-node" => {
                if self.peek_kind() == Some(&TokenKind::RParen) {
                    NodeTest::Document(None)
                } else {
                    let element =
                        self.is_kw("element") || self.is_kw("schema-element");
                    let inner = if element && self.is_kind_test_ahead() {
                        self.parse_kind_test()?
                    } else if self.is_31() {
                        return Err(self
                            .err("expected element test in document-node()"));
                    } else {
                        // XPath 4.0: `document-node(a|b)`.
                        let mut tests = Vec::new();
                        while tests.is_empty() || self.eat(&TokenKind::Pipe) {
                            let test = match self.name_test(false)? {
                                NameTest::Wildcard => None,
                                test => Some(test),
                            };
                            tests.push(NodeTest::Element(test));
                        }
                        NodeTest::Choice(tests)
                    };
                    NodeTest::Document(Some(Box::new(inner)))
                }
            }
            "element" | "attribute" => {
                // XPath 4.0 allows wildcards such as `p:*` here, and
                // several names: `element(a|b)`.
                let make = |test| match name.as_ref() {
                    "element" => NodeTest::Element(test),
                    _ => NodeTest::Attribute(test),
                };
                let mut tests = Vec::new();
                while tests.is_empty() || self.eat(&TokenKind::Pipe) {
                    tests.push(make(match self.peek_kind() {
                        Some(TokenKind::RParen) if tests.is_empty() => None,
                        _ => match self
                            .name_test(name.as_ref() == "attribute")?
                        {
                            NameTest::Wildcard => None,
                            nt => Some(nt),
                        },
                    }));
                }
                let test = if tests.len() == 1 {
                    tests.remove(0)
                } else {
                    NodeTest::Choice(tests)
                };
                if self.eat(&TokenKind::Comma) {
                    let type_name = self.type_name()?;
                    let nillable = if name.as_ref() == "element" {
                        self.eat(&TokenKind::Question)
                    } else {
                        false
                    };
                    NodeTest::Typed {
                        test: Box::new(test),
                        type_name,
                        nillable,
                    }
                } else {
                    test
                }
            }
            other => {
                return Err(self.err(&format!("unknown kind test '{other}'")));
            }
        };
        self.expect(&TokenKind::RParen, "')'")?;
        Ok(test)
    }

    fn name_test(&mut self, attribute: bool) -> Result<NameTest> {
        let test = self.parse_name_test()?;
        #[cfg(feature = "xquery")]
        if let Some(xq) = &self.xq {
            return xq.resolve_test(test, attribute);
        }
        let _ = attribute;
        Ok(test)
    }

    pub(crate) fn parse_name_test(&mut self) -> Result<NameTest> {
        match self.bump().map(|t| t.kind) {
            Some(TokenKind::Star) => Ok(NameTest::Wildcard),
            Some(TokenKind::PrefixWildcard(p)) => {
                Ok(NameTest::PrefixWildcard(p))
            }
            Some(TokenKind::LocalWildcard(l)) => {
                Ok(NameTest::LocalWildcard(l))
            }
            Some(TokenKind::BracedName { uri, local, .. })
                if local.is_empty() =>
            {
                self.expect(&TokenKind::Star, "'*'")?;
                Ok(NameTest::UriWildcard(uri))
            }
            Some(TokenKind::BracedName { uri, local, .. }) => {
                Ok(NameTest::Name(QNameRef::Braced { uri, local }))
            }
            Some(TokenKind::PrefixedName { prefix, local }) => {
                Ok(NameTest::Name(QNameRef::Prefixed {
                    prefix: Some(prefix),
                    local,
                }))
            }
            Some(TokenKind::Name(local)) => {
                Ok(NameTest::Name(QNameRef::Prefixed { prefix: None, local }))
            }
            other => {
                Err(self.err(&format!("expected name test, found {other:?}")))
            }
        }
    }

    pub(crate) fn parse_qname(&mut self) -> Result<QNameRef> {
        match self.bump().map(|t| t.kind) {
            Some(TokenKind::Name(local)) => {
                Ok(QNameRef::Prefixed { prefix: None, local })
            }
            Some(TokenKind::PrefixedName { prefix, local }) => {
                Ok(QNameRef::Prefixed { prefix: Some(prefix), local })
            }
            Some(TokenKind::BracedName { uri, local, .. })
                if !local.is_empty() =>
            {
                Ok(QNameRef::Braced { uri, local })
            }
            other => {
                Err(self.err(&format!("expected QName, found {other:?}")))
            }
        }
    }

    fn parse_predicates(&mut self) -> Result<Vec<Expr>> {
        let mut preds = Vec::new();
        while self.eat(&TokenKind::LBracket) {
            preds.push(self.parse_expr()?);
            self.expect(&TokenKind::RBracket, "']'")?;
        }
        Ok(preds)
    }

    /// Whether an item pattern that is no expression starts here.
    #[cfg(feature = "xslt")]
    fn is_item_pattern_ahead(&self) -> bool {
        // `jnode(K, P)`. With one argument it is a kind test.
        if self.is_kw("jnode") && self.peek_at(1) == Some(&TokenKind::LParen) {
            let comma = |n| self.peek_at(n) == Some(&TokenKind::Comma);
            return match self.peek_at(2) {
                Some(TokenKind::Minus) => comma(4),
                Some(TokenKind::Name(n))
                    if matches!(n.as_ref(), "true" | "false") =>
                {
                    comma(5)
                }
                Some(TokenKind::Hash) => comma(4),
                _ => comma(3),
            };
        }
        match (self.peek_kind(), self.peek_at(1)) {
            (Some(TokenKind::Tilde | TokenKind::LBrace), _) => true,
            (Some(TokenKind::Name(n)), Some(TokenKind::LBrace)) => {
                n.as_ref() == "map"
            }
            (Some(TokenKind::Name(n)), Some(TokenKind::LParen)) => {
                matches!(n.as_ref(), "atomic" | "type" | "record" | "array")
            }
            _ => false,
        }
    }

    #[cfg(feature = "xslt")]
    fn parse_item_pattern(&mut self) -> Result<(ItemPattern, Vec<Expr>)> {
        let pattern = if !self.is_item_pattern_ahead() {
            let expr = self.parse_binary(UNION)?;
            return Ok((ItemPattern::Expr(expr), Vec::new()));
        } else if self.eat(&TokenKind::Tilde) || self.is_kw("record") {
            ItemPattern::Type(self.parse_item_type()?)
        } else if self.is_kw("atomic") || self.is_kw("type") {
            self.advance(1);
            ItemPattern::Type(self.parse_item_type()?)
        } else if self.eat_kw("array") {
            self.expect(&TokenKind::LParen, "'('")?;
            let members = if self.eat(&TokenKind::Star) {
                let any = (ItemPattern::Expr(Expr::ContextItem), Vec::new());
                let occurrence = if self.eat(&TokenKind::Question) {
                    Occurrence::ZeroOrOne
                } else if self.eat(&TokenKind::Plus) {
                    Occurrence::OneOrMore
                } else {
                    let _ = self.eat(&TokenKind::Star);
                    Occurrence::ZeroOrMore
                };
                SequencePattern { pattern: Some(Box::new(any)), occurrence }
            } else {
                self.parse_sequence_pattern()?
            };
            self.expect(&TokenKind::RParen, "')'")?;
            ItemPattern::Array(members)
        } else if self.eat_kw("jnode") {
            self.expect(&TokenKind::LParen, "'('")?;
            let key = if self.eat(&TokenKind::Star) {
                None
            } else {
                Some(self.parse_constant()?)
            };
            self.expect(&TokenKind::Comma, "','")?;
            let value = self.parse_sequence_pattern()?;
            self.expect(&TokenKind::RParen, "')'")?;
            ItemPattern::JNode { key, value }
        } else {
            self.eat_kw("map");
            self.parse_map_pattern()?
        };
        Ok((pattern, self.parse_predicates()?))
    }

    #[cfg(feature = "xslt")]
    fn parse_map_pattern(&mut self) -> Result<ItemPattern> {
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut entries = Vec::new();
        let mut open = false;
        if !self.eat(&TokenKind::RBrace) {
            loop {
                if self.eat(&TokenKind::Star) {
                    open = true;
                    break;
                }
                let key = self.parse_constant()?;
                let value = if self.eat(&TokenKind::Colon) {
                    Some(self.parse_sequence_pattern()?)
                } else {
                    None
                };
                entries.push((key, value));
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect(&TokenKind::RBrace, "'}'")?;
        }
        Ok(ItemPattern::Map { entries, open })
    }

    /// The constant that a map or JNode pattern has as its key.
    #[cfg(feature = "xslt")]
    fn parse_constant(&mut self) -> Result<Expr> {
        let key = self.parse_unary()?;
        let constant = match &key {
            Expr::Literal(_) | Expr::QName(_) => true,
            Expr::Unary { expr, .. } => matches!(**expr, Expr::Literal(_)),
            Expr::FunctionCall { name, args } => {
                args.is_empty() && matches!(name.local(), "true" | "false")
            }
            _ => false,
        };
        if !constant {
            return Err(self.err("the key of a pattern is no constant"));
        }
        Ok(key)
    }

    #[cfg(feature = "xslt")]
    fn parse_sequence_pattern(&mut self) -> Result<SequencePattern> {
        if self.is_kw("empty-sequence")
            && self.peek_at(1) == Some(&TokenKind::LParen)
        {
            self.advance(2);
            self.expect(&TokenKind::RParen, "')'")?;
            let occurrence = Occurrence::ZeroOrMore;
            return Ok(SequencePattern { pattern: None, occurrence });
        }
        let pattern = self.nested(Self::parse_item_pattern)?;
        let occurrence = self.parse_occurrence();
        Ok(SequencePattern { pattern: Some(Box::new(pattern)), occurrence })
    }
}

/// `expr` converted to `ty`, when there is one.
fn has_keywords(args: &[Option<Expr>]) -> bool {
    matches!(args.last(), Some(Some(Expr::Argument { .. })))
}

fn argument(arg: Option<Expr>) -> Expr {
    match arg {
        Some(e @ Expr::Argument { .. }) => e,
        value => Expr::Argument { name: None, value: value.map(Box::new) },
    }
}

fn convert(expr: Expr, ty: Option<SequenceType>) -> Expr {
    match ty {
        Some(ty) => Expr::Convert { expr: Box::new(expr), ty },
        None => expr,
    }
}
