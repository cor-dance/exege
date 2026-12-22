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
use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;

use crate::xdm::{Atomic, DecimalValue, Integer};
use crate::xpath::ast::{
    Axis, BinaryOp, Expr, ForEachKind, ItemType, LookupKey, NameTest,
    NodeTest, Occurrence, QNameRef, RecordField, SequenceType, SingleType,
    Step, UnaryOp,
};
#[cfg(feature = "xslt")]
use crate::xpath::ast::{ItemPattern, SequencePattern};
use crate::xpath::lexer::{Lexer, Token, TokenKind, tokenize};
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
    let mut p = Parser::new(input)?;
    if p.is_eof() {
        return Err(Error::new(ErrorCode::Xpst0003, "empty XPath expression"));
    }
    let expr = p.parse_expr()?;
    if !p.is_eof() {
        return Err(Error::new(
            ErrorCode::Xpst0003,
            format!("unexpected token {:?}", p.peek_kind()),
        ));
    }
    Ok(expr)
}

#[cfg(feature = "xslt")]
pub(crate) fn sequence_type(input: &str) -> Result<SequenceType> {
    let mut parser = Parser::new(input)?;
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
) -> Result<Option<(ItemPattern, Vec<Expr>)>> {
    let mut parser = Parser::new(input)?;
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
    #[cfg(feature = "xquery")]
    pub(crate) xq: Option<Box<crate::xquery::parser::State>>,
}

impl<'a> Parser<'a> {
    fn new(input: &'a str) -> Result<Self> {
        Ok(Parser {
            lex: Lexer::new(input),
            tokens: tokenize(input)?,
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

    fn parse_if(&mut self) -> Result<Expr> {
        self.expect_kw("if")?;
        self.expect(&TokenKind::LParen, "'('")?;
        let cond = self.parse_expr()?;
        self.expect(&TokenKind::RParen, "')'")?;
        if self.peek_kind() == Some(&TokenKind::LBrace) {
            // XPath 4.0: `if (C) {A} else if (D) {B} else {E}`.
            let then_branch = self.parse_braced()?;
            let else_branch = if !self.eat_kw("else") {
                Expr::Sequence(Vec::new())
            } else if self.is_kw("if") {
                self.parse_if()?
            } else {
                self.parse_braced()?
            };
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
        if self.is_clause_ahead() {
            return self.parse_clause();
        }
        self.expect_kw("return")?;
        self.parse_expr_single()
    }

    fn parse_clause(&mut self) -> Result<Expr> {
        if self.is_kw("let") { self.parse_let() } else { self.parse_for() }
    }

    fn parse_let(&mut self) -> Result<Expr> {
        self.expect_kw("let")?;
        let mut bindings = Vec::new();
        loop {
            self.expect(&TokenKind::Dollar, "'$'")?;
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
        if over == ForEachKind::Entry {
            if self.eat_kw("key") {
                self.expect(&TokenKind::Dollar, "'$'")?;
                name = Some(self.var_name()?);
                self.parse_declared()?;
            }
            if self.eat_kw("value") {
                self.expect(&TokenKind::Dollar, "'$'")?;
                value = Some(self.var_name()?);
                self.parse_declared()?;
            }
        } else {
            self.expect(&TokenKind::Dollar, "'$'")?;
            name = Some(self.var_name()?);
            ty = self.parse_declared()?;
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
        let mut expr = self.parse_and()?;
        while self.eat_kw("or") {
            let right = self.parse_and()?;
            expr = Expr::Binary {
                op: BinaryOp::Or,
                left: Box::new(expr),
                right: Box::new(right),
            };
        }
        Ok(expr)
    }

    fn parse_and(&mut self) -> Result<Expr> {
        let mut expr = self.parse_comparison()?;
        while self.eat_kw("and") {
            let right = self.parse_comparison()?;
            expr = Expr::Binary {
                op: BinaryOp::And,
                left: Box::new(expr),
                right: Box::new(right),
            };
        }
        Ok(expr)
    }

    /// `A otherwise B` (XPath 4.0 §4.18).
    fn parse_otherwise(&mut self) -> Result<Expr> {
        let mut expr = self.parse_concat()?;
        while self.eat_kw("otherwise") {
            let right = self.parse_concat()?;
            expr = Expr::Binary {
                op: BinaryOp::Otherwise,
                left: Box::new(expr),
                right: Box::new(right),
            };
        }
        Ok(expr)
    }

    fn parse_comparison(&mut self) -> Result<Expr> {
        let expr = self.parse_otherwise()?;
        let op = match self.peek_kind() {
            Some(TokenKind::Eq) => Some(BinaryOp::GenEq),
            Some(TokenKind::Ne) => Some(BinaryOp::GenNe),
            Some(TokenKind::Lt) => Some(BinaryOp::GenLt),
            Some(TokenKind::Le) => Some(BinaryOp::GenLe),
            Some(TokenKind::Gt) => Some(BinaryOp::GenGt),
            Some(TokenKind::Ge) => Some(BinaryOp::GenGe),
            Some(TokenKind::LtLt) => Some(BinaryOp::Precedes),
            Some(TokenKind::GtGt) => Some(BinaryOp::Follows),
            Some(TokenKind::Name(n)) => match n.as_ref() {
                "eq" => Some(BinaryOp::ValEq),
                "ne" => Some(BinaryOp::ValNe),
                "lt" => Some(BinaryOp::ValLt),
                "le" => Some(BinaryOp::ValLe),
                "gt" => Some(BinaryOp::ValGt),
                "ge" => Some(BinaryOp::ValGe),
                "is" => Some(BinaryOp::Is),
                "is-not" => return self.parse_node_comparison(expr, "is"),
                "precedes" => Some(BinaryOp::Precedes),
                "follows" => Some(BinaryOp::Follows),
                "precedes-or-is" => {
                    return self.parse_node_comparison(expr, "follows");
                }
                "follows-or-is" => {
                    return self.parse_node_comparison(expr, "precedes");
                }
                _ => None,
            },
            _ => None,
        };
        if let Some(op) = op {
            self.advance(1);
            let right = self.parse_otherwise()?;
            Ok(Expr::Binary {
                op,
                left: Box::new(expr),
                right: Box::new(right),
            })
        } else {
            Ok(expr)
        }
    }

    /// The node comparisons that are the opposite of another one.
    /// They give an empty sequence for an empty operand.
    fn parse_node_comparison(
        &mut self,
        left: Expr,
        opposite: &str,
    ) -> Result<Expr> {
        self.advance(1);
        let right = self.parse_otherwise()?;
        let op = match opposite {
            "is" => BinaryOp::Is,
            "follows" => BinaryOp::Follows,
            _ => BinaryOp::Precedes,
        };
        let compared =
            Expr::Binary { op, left: Box::new(left), right: Box::new(right) };
        Ok(Expr::Binary {
            op: BinaryOp::SimpleMap,
            left: Box::new(compared),
            right: Box::new(fn_call("not", vec![Expr::ContextItem])),
        })
    }

    fn parse_concat(&mut self) -> Result<Expr> {
        let mut expr = self.parse_range()?;
        while self.eat(&TokenKind::PipePipe) {
            let right = self.parse_range()?;
            expr = Expr::Binary {
                op: BinaryOp::Concat,
                left: Box::new(expr),
                right: Box::new(right),
            };
        }
        Ok(expr)
    }

    fn parse_range(&mut self) -> Result<Expr> {
        let expr = self.parse_additive()?;
        if self.eat_kw("to") {
            let right = self.parse_additive()?;
            Ok(Expr::Binary {
                op: BinaryOp::To,
                left: Box::new(expr),
                right: Box::new(right),
            })
        } else {
            Ok(expr)
        }
    }

    fn parse_additive(&mut self) -> Result<Expr> {
        let mut expr = self.parse_multiplicative()?;
        loop {
            let op = match self.peek_kind() {
                Some(TokenKind::Plus) => BinaryOp::Add,
                Some(TokenKind::Minus) => BinaryOp::Sub,
                _ => break,
            };
            self.advance(1);
            let right = self.parse_multiplicative()?;
            expr = Expr::Binary {
                op,
                left: Box::new(expr),
                right: Box::new(right),
            };
        }
        Ok(expr)
    }

    fn parse_multiplicative(&mut self) -> Result<Expr> {
        let mut expr = self.parse_union()?;
        loop {
            let op = match self.peek_kind() {
                Some(TokenKind::Star) => BinaryOp::Mul,
                Some(TokenKind::Name(n)) if n.as_ref() == "div" => {
                    BinaryOp::Div
                }
                Some(TokenKind::Name(n)) if n.as_ref() == "idiv" => {
                    BinaryOp::Idiv
                }
                Some(TokenKind::Name(n)) if n.as_ref() == "mod" => {
                    BinaryOp::Mod
                }
                _ => break,
            };
            self.advance(1);
            let right = self.parse_union()?;
            expr = Expr::Binary {
                op,
                left: Box::new(expr),
                right: Box::new(right),
            };
        }
        Ok(expr)
    }

    fn parse_union(&mut self) -> Result<Expr> {
        let mut expr = self.parse_intersect_except()?;
        while self.eat(&TokenKind::Pipe) || self.eat_kw("union") {
            let right = self.parse_intersect_except()?;
            expr = Expr::Binary {
                op: BinaryOp::Union,
                left: Box::new(expr),
                right: Box::new(right),
            };
        }
        Ok(expr)
    }

    fn parse_intersect_except(&mut self) -> Result<Expr> {
        let mut expr = self.parse_instance_of()?;
        loop {
            let op = if self.eat_kw("intersect") {
                BinaryOp::Intersect
            } else if self.eat_kw("except") {
                BinaryOp::Except
            } else {
                break;
            };
            let right = self.parse_instance_of()?;
            expr = Expr::Binary {
                op,
                left: Box::new(expr),
                right: Box::new(right),
            };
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
        let expr = self.parse_castable_as()?;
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
        let expr = self.parse_arrow()?;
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
            other @ (ItemType::Choice(_) | ItemType::Enum(_)) => other,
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
        #[cfg(feature = "xquery")]
        if self.is_xquery() && self.peek_kind() == Some(&TokenKind::Percent) {
            // Annotations do not affect which functions match.
            self.parse_annotations()?;
            if !self.is_kw("function") {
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
            if !self.eat(&TokenKind::RParen) {
                loop {
                    // XPath 4.0 allows a parameter name here.
                    if self.eat(&TokenKind::Dollar) {
                        self.parse_qname()?;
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
                return Ok(ItemType::AnyMap);
            }
            let mut fields: Vec<RecordField> = Vec::new();
            let mut extensible = false;
            if !self.eat(&TokenKind::RParen) {
                loop {
                    if !fields.is_empty() && self.eat(&TokenKind::Star) {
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
                self.expect(&TokenKind::RParen, "')'")?;
                return Ok(ItemType::AnyArray);
            }
            let member = self.parse_sequence_type()?;
            self.expect(&TokenKind::RParen, "')'")?;
            return Ok(ItemType::Array(Box::new(member)));
        }
        Ok(ItemType::Atomic(self.type_name()?))
    }

    fn parse_unary(&mut self) -> Result<Expr> {
        if self.eat(&TokenKind::Plus) {
            let expr = self.parse_unary()?;
            return Ok(Expr::Unary {
                op: UnaryOp::Plus,
                expr: Box::new(expr),
            });
        }
        if self.eat(&TokenKind::Minus) {
            let expr = self.parse_unary()?;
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
            ) {
                self.parse_primary()?
            } else {
                let name = self.parse_qname()?;
                Self::check_function_name(&name)?;
                let name = self.resolve(name, NameUse::Function)?;
                let args = self.parse_opt_arg_list()?;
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

    fn starts_relative_step(&self) -> bool {
        (self.is_xquery()
            && matches!(
                self.peek_kind(),
                Some(TokenKind::Lt | TokenKind::StringConstructor)
            ))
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
            return Ok(Expr::Step(self.parse_axis_step()?));
        }

        let is_map_ctor =
            self.is_kw("map") && self.peek_at(1) == Some(&TokenKind::LBrace);
        let is_array_ctor =
            self.is_kw("array") && self.peek_at(1) == Some(&TokenKind::LBrace);
        let is_inline_fn = self.is_inline_function_ahead();

        match self.peek_kind() {
            Some(TokenKind::Dot) => {
                self.advance(1);
                self.parse_postfix_tail(Expr::ContextItem)
            }
            Some(TokenKind::Question) => {
                self.advance(1);
                let key = self.parse_lookup_key()?;
                self.parse_postfix_tail(Expr::UnaryLookup(key))
            }
            Some(TokenKind::LBracket) => {
                let arr = self.parse_square_array()?;
                self.parse_postfix_tail(arr)
            }
            // XPath 4.0 allows `{ k: v }` without `map`.
            Some(TokenKind::LBrace) => {
                let m = self.parse_map_ctor()?;
                self.parse_postfix_tail(m)
            }
            _ if is_map_ctor => {
                let m = self.parse_map_ctor()?;
                self.parse_postfix_tail(m)
            }
            _ if is_array_ctor => {
                let a = self.parse_curly_array()?;
                self.parse_postfix_tail(a)
            }
            _ if is_inline_fn => {
                let f = self.parse_inline_function()?;
                self.parse_postfix_tail(f)
            }
            Some(
                TokenKind::StringLit(_)
                | TokenKind::IntLit(_)
                | TokenKind::DecimalLit(_)
                | TokenKind::DoubleLit(_)
                | TokenKind::Template(_)
                | TokenKind::Hash
                | TokenKind::Dollar
                | TokenKind::LParen,
            ) => {
                let base = self.parse_primary()?;
                self.parse_postfix_tail(base)
            }
            Some(
                TokenKind::Name(_)
                | TokenKind::PrefixedName { .. }
                | TokenKind::BracedName { .. },
            ) => {
                if self.peek_at(1) == Some(&TokenKind::LParen)
                    || self.peek_at(1) == Some(&TokenKind::Hash)
                {
                    let base = self.parse_primary()?;
                    self.parse_postfix_tail(base)
                } else {
                    Ok(Expr::Step(self.parse_axis_step()?))
                }
            }
            _ => Err(self.err(&format!(
                "expected step or primary expression, found {:?}",
                self.peek_kind()
            ))),
        }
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
            } else if self.peek_kind() == Some(&TokenKind::LParen) {
                let args = self.parse_opt_arg_list()?;
                expr = Expr::DynamicCall { callee: Box::new(expr), args };
            } else {
                break;
            }
        }
        Ok(expr)
    }

    fn parse_lookup_key(&mut self) -> Result<LookupKey> {
        let number = matches!(
            self.peek_kind(),
            Some(TokenKind::DecimalLit(_) | TokenKind::DoubleLit(_))
        );
        if number && self.is_xquery() {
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

    fn parse_map_ctor(&mut self) -> Result<Expr> {
        if self.is_kw("map") {
            self.advance(1);
        }
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut entries = Vec::new();
        if self.eat(&TokenKind::RBrace) {
            return Ok(Expr::MapConstructor(entries));
        }
        loop {
            let key = self.parse_expr_single()?;
            self.expect(&TokenKind::Colon, "':'")?;
            let val = self.parse_expr_single()?;
            entries.push((key, val));
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(Expr::MapConstructor(entries))
    }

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

    fn parse_primary(&mut self) -> Result<Expr> {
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
            Some(TokenKind::Hash) => Ok(Expr::QName(self.var_name()?)),
            Some(TokenKind::Template(parts)) => {
                let mut args = vec![Expr::Literal(Atomic::string(""))];
                for (text, source) in parts {
                    if !text.is_empty() {
                        args.push(Expr::Literal(Atomic::String(text)));
                    }
                    let mut inner = Parser::new(&source)?;
                    if !inner.is_eof() {
                        let value = inner.parse_expr()?;
                        if !inner.is_eof() {
                            return Err(self
                                .err("unexpected token in string template"));
                        }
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
            Some(TokenKind::BracedName { uri, local }) => {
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
            // A focus function: its argument is the context item.
            let body = Expr::Binary {
                op: BinaryOp::SimpleMap,
                left: Box::new(Expr::VarRef(hidden("item"))),
                right: Box::new(self.parse_braced()?),
            };
            return Ok(Expr::InlineFunction {
                params: vec![(hidden("item"), None)],
                ret: None,
                body: Rc::new(body),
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
        Ok(Expr::InlineFunction { params, ret, body: Rc::new(body) })
    }

    fn parse_named_call_or_ref(&mut self, name: QNameRef) -> Result<Expr> {
        Self::check_function_name(&name)?;
        let name = self.resolve(name, NameUse::Function)?;
        if self.eat(&TokenKind::Hash) {
            let Some(Token { kind: TokenKind::IntLit(s), .. }) = self.bump()
            else {
                return Err(self.err("expected integer arity after '#'"));
            };
            let arity = s.parse::<usize>().map_err(|_| {
                Error::new(
                    ErrorCode::Foar0002,
                    "function arity exceeds implementation limit",
                )
            })?;
            return Ok(Expr::NamedFunctionRef { name, arity });
        }
        let args = self.parse_opt_arg_list()?;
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

    fn parse_opt_arg_list(&mut self) -> Result<Vec<Option<Expr>>> {
        self.expect(&TokenKind::LParen, "'('")?;
        if self.eat(&TokenKind::RParen) {
            return Ok(Vec::new());
        }
        let mut args = Vec::new();
        loop {
            if self.peek_kind() == Some(&TokenKind::Question)
                && matches!(
                    self.peek_at(1),
                    Some(TokenKind::Comma | TokenKind::RParen)
                )
            {
                self.advance(1);
                args.push(None);
            } else {
                args.push(Some(self.parse_expr_single()?));
            }
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RParen, "')'")?;
        Ok(args)
    }

    pub(crate) fn check_function_name(name: &QNameRef) -> Result<()> {
        if matches!(name, QNameRef::Prefixed { prefix: None, .. })
            && matches!(
                name.local(),
                "array"
                    | "attribute"
                    | "comment"
                    | "document-node"
                    | "element"
                    | "empty-sequence"
                    | "function"
                    | "if"
                    | "item"
                    | "map"
                    | "namespace-node"
                    | "node"
                    | "processing-instruction"
                    | "schema-attribute"
                    | "schema-element"
                    | "switch"
                    | "text"
                    | "typeswitch"
            )
        {
            return Err(Error::new(
                ErrorCode::Xpst0003,
                "reserved function name",
            ));
        }
        Ok(())
    }

    fn parse_axis_step(&mut self) -> Result<Step> {
        if self.eat(&TokenKind::DotDot) {
            let predicates = self.parse_predicates()?;
            return Ok(Step {
                axis: Axis::Parent,
                test: NodeTest::AnyNode,
                predicates,
            });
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
        } else {
            Axis::Child
        };
        let test = self.parse_node_test(axis == Axis::Attribute)?;
        let predicates = self.parse_predicates()?;
        Ok(Step { axis, test, predicates })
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
            let mut tests = vec![self.parse_node_test(attribute)?];
            while self.eat(&TokenKind::Pipe) {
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

    fn parse_kind_test(&mut self) -> Result<NodeTest> {
        let Some(Token { kind: TokenKind::Name(name), .. }) = self.bump()
        else {
            return Err(self.err("expected kind test name"));
        };
        self.expect(&TokenKind::LParen, "'('")?;
        let test = match name.as_ref() {
            "node" => NodeTest::AnyNode,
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
                    if !self.is_kw("element") && !self.is_kw("schema-element")
                    {
                        return Err(self
                            .err("expected element test in document-node()"));
                    }
                    let inner = self.parse_kind_test()?;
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
                    // `?` (nillable) changes nothing for untyped nodes.
                    self.eat(&TokenKind::Question);
                    NodeTest::Typed { test: Box::new(test), type_name }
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
            Some(TokenKind::BracedName { uri, local }) if local.is_empty() => {
                self.expect(&TokenKind::Star, "'*'")?;
                Ok(NameTest::UriWildcard(uri))
            }
            Some(TokenKind::BracedName { uri, local }) => {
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
            Some(TokenKind::BracedName { uri, local })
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
            let expr = self.parse_union()?;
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
                SequencePattern {
                    pattern: Some(Box::new(any)),
                    occurrence: Occurrence::ZeroOrMore,
                }
            } else {
                self.parse_sequence_pattern()?
            };
            self.expect(&TokenKind::RParen, "')'")?;
            ItemPattern::Array(members)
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
                let key = self.parse_unary()?;
                let constant = match &key {
                    Expr::Literal(_) | Expr::QName(_) => true,
                    Expr::Unary { expr, .. } => {
                        matches!(**expr, Expr::Literal(_))
                    }
                    Expr::FunctionCall { name, args } => {
                        args.is_empty()
                            && matches!(name.local(), "true" | "false")
                    }
                    _ => false,
                };
                if !constant {
                    return Err(self.err("map pattern key is no constant"));
                }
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
        let pattern = self.parse_item_pattern()?;
        let occurrence = self.parse_occurrence();
        Ok(SequencePattern { pattern: Some(Box::new(pattern)), occurrence })
    }
}

/// `expr` converted to `ty`, when there is one.
fn convert(expr: Expr, ty: Option<SequenceType>) -> Expr {
    match ty {
        Some(ty) => Expr::Convert { expr: Box::new(expr), ty },
        None => expr,
    }
}
