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
    Axis, BinaryOp, Expr, ItemType, LookupKey, NameTest, NodeTest, Occurrence,
    QNameRef, SequenceType, SingleType, Step, UnaryOp,
};
use crate::xpath::lexer::{Token, TokenKind, tokenize};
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
    let tokens = tokenize(input)?;
    let mut p = Parser { tokens, pos: 0 };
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
    let mut parser = Parser { tokens: tokenize(input)?, pos: 0 };
    let ty = parser.parse_sequence_type()?;
    if !parser.is_eof() {
        return Err(Error::new(
            ErrorCode::Xpst0003,
            "unexpected token after sequence type",
        ));
    }
    Ok(ty)
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn is_eof(&self) -> bool {
        self.pos >= self.tokens.len()
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn peek_kind(&self) -> Option<&TokenKind> {
        self.peek().map(|t| &t.kind)
    }

    fn peek_at(&self, offset: usize) -> Option<&TokenKind> {
        self.tokens.get(self.pos + offset).map(|t| &t.kind)
    }

    fn bump(&mut self) -> Option<Token> {
        let tok = self.tokens.get(self.pos)?.clone();
        self.pos += 1;
        Some(tok)
    }

    fn eat(&mut self, kind: &TokenKind) -> bool {
        if self.peek_kind() == Some(kind) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn eat_kw(&mut self, kw: &str) -> bool {
        if matches!(self.peek_kind(), Some(TokenKind::Name(n)) if n.as_ref() == kw)
        {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn is_kw(&self, kw: &str) -> bool {
        matches!(self.peek_kind(), Some(TokenKind::Name(n)) if n.as_ref() == kw)
    }

    fn expect(&mut self, kind: &TokenKind, label: &str) -> Result<()> {
        if self.eat(kind) {
            Ok(())
        } else {
            Err(Error::new(
                ErrorCode::Xpst0003,
                format!("expected {label}, found {:?}", self.peek_kind()),
            ))
        }
    }

    fn expect_kw(&mut self, kw: &str) -> Result<()> {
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

    fn err(&self, msg: &str) -> Error {
        Error::new(
            ErrorCode::Xpst0003,
            alloc::string::ToString::to_string(msg),
        )
    }

    fn parse_expr(&mut self) -> Result<Expr> {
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

    fn parse_expr_single(&mut self) -> Result<Expr> {
        if self.is_kw("if") && self.peek_at(1) == Some(&TokenKind::LParen) {
            return self.parse_if();
        }
        if self.is_kw("let") && self.peek_at(1) == Some(&TokenKind::Dollar) {
            return self.parse_let();
        }
        if self.is_kw("for") && self.peek_at(1) == Some(&TokenKind::Dollar) {
            return self.parse_for();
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

    fn parse_let(&mut self) -> Result<Expr> {
        self.expect_kw("let")?;
        let mut bindings = Vec::new();
        loop {
            self.expect(&TokenKind::Dollar, "'$'")?;
            let name = self.parse_qname()?;
            self.expect(&TokenKind::ColonEq, "':='")?;
            let val = self.parse_expr_single()?;
            bindings.push((name, val));
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect_kw("return")?;
        let body = self.parse_expr_single()?;
        Ok(Expr::Let { bindings, body: Box::new(body) })
    }

    fn parse_for(&mut self) -> Result<Expr> {
        self.expect_kw("for")?;
        let mut bindings = Vec::new();
        loop {
            self.expect(&TokenKind::Dollar, "'$'")?;
            let name = self.parse_qname()?;
            self.expect_kw("in")?;
            let val = self.parse_expr_single()?;
            bindings.push((name, val));
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect_kw("return")?;
        let body = self.parse_expr_single()?;
        Ok(Expr::For { bindings, body: Box::new(body) })
    }

    fn parse_quantified(&mut self) -> Result<Expr> {
        let every = self.eat_kw("every");
        if !every {
            self.expect_kw("some")?;
        }
        let mut bindings = Vec::new();
        loop {
            self.expect(&TokenKind::Dollar, "'$'")?;
            let name = self.parse_qname()?;
            self.expect_kw("in")?;
            let val = self.parse_expr_single()?;
            bindings.push((name, val));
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

    fn parse_or(&mut self) -> Result<Expr> {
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

    fn parse_comparison(&mut self) -> Result<Expr> {
        let expr = self.parse_concat()?;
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
                _ => None,
            },
            _ => None,
        };
        if let Some(op) = op {
            self.pos += 1;
            let right = self.parse_concat()?;
            Ok(Expr::Binary {
                op,
                left: Box::new(expr),
                right: Box::new(right),
            })
        } else {
            Ok(expr)
        }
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
            self.pos += 1;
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
            self.pos += 1;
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
        let name = self.parse_qname()?;
        let optional = self.eat(&TokenKind::Question);
        Ok(SingleType { name, optional })
    }

    fn parse_sequence_type(&mut self) -> Result<SequenceType> {
        if self.is_kw("empty-sequence")
            && self.peek_at(1) == Some(&TokenKind::LParen)
        {
            self.pos += 2;
            self.expect(&TokenKind::RParen, "')'")?;
            return Ok(SequenceType::Empty);
        }
        let item = self.parse_item_type()?;
        let occurrence = if self.eat(&TokenKind::Question) {
            Occurrence::ZeroOrOne
        } else if self.eat(&TokenKind::Star) {
            Occurrence::ZeroOrMore
        } else if self.eat(&TokenKind::Plus) {
            Occurrence::OneOrMore
        } else {
            Occurrence::One
        };
        Ok(SequenceType::Items { item, occurrence })
    }

    fn parse_item_type(&mut self) -> Result<ItemType> {
        if self.eat(&TokenKind::LParen) {
            let item = self.parse_item_type()?;
            self.expect(&TokenKind::RParen, "')'")?;
            return Ok(item);
        }
        if self.is_kw("item") && self.peek_at(1) == Some(&TokenKind::LParen) {
            self.pos += 2;
            self.expect(&TokenKind::RParen, "')'")?;
            return Ok(ItemType::AnyItem);
        }
        if self.is_kind_test_ahead() {
            return Ok(ItemType::Node(self.parse_kind_test()?));
        }
        if self.is_kw("function")
            && self.peek_at(1) == Some(&TokenKind::LParen)
        {
            self.pos += 2;
            if self.eat(&TokenKind::Star) {
                self.expect(&TokenKind::RParen, "')'")?;
                return Ok(ItemType::AnyFunction);
            }
            let mut params = Vec::new();
            if !self.eat(&TokenKind::RParen) {
                loop {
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
            self.pos += 2;
            let mut fields = Vec::new();
            if !self.eat(&TokenKind::RParen) {
                loop {
                    let Some(
                        TokenKind::Name(name) | TokenKind::StringLit(name),
                    ) = self.bump().map(|t| t.kind)
                    else {
                        return Err(self.err("expected record field name"));
                    };
                    if fields.iter().any(|(n, _)| *n == name) {
                        return Err(Error::new(
                            ErrorCode::Xpst0021,
                            "duplicate record field",
                        ));
                    }
                    let ty = if self.eat_kw("as") {
                        self.parse_sequence_type()?
                    } else {
                        SequenceType::Items {
                            item: ItemType::AnyItem,
                            occurrence: Occurrence::ZeroOrMore,
                        }
                    };
                    fields.push((name, ty));
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                self.expect(&TokenKind::RParen, "')'")?;
            }
            return Ok(ItemType::Record(fields));
        }
        if self.is_kw("map") && self.peek_at(1) == Some(&TokenKind::LParen) {
            self.pos += 2;
            if self.eat(&TokenKind::Star) {
                self.expect(&TokenKind::RParen, "')'")?;
                return Ok(ItemType::AnyMap);
            }
            let key = self.parse_qname()?;
            self.expect(&TokenKind::Comma, "','")?;
            let value = self.parse_sequence_type()?;
            self.expect(&TokenKind::RParen, "')'")?;
            return Ok(ItemType::Map { key, value: Box::new(value) });
        }
        if self.is_kw("array") && self.peek_at(1) == Some(&TokenKind::LParen) {
            self.pos += 2;
            if self.eat(&TokenKind::Star) {
                self.expect(&TokenKind::RParen, "')'")?;
                return Ok(ItemType::AnyArray);
            }
            let member = self.parse_sequence_type()?;
            self.expect(&TokenKind::RParen, "')'")?;
            return Ok(ItemType::Array(Box::new(member)));
        }
        Ok(ItemType::Atomic(self.parse_qname()?))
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
        while self.eat(&TokenKind::Arrow) {
            let callee = if matches!(
                self.peek_kind(),
                Some(TokenKind::Dollar | TokenKind::LParen)
            ) {
                self.parse_primary()?
            } else {
                let name = self.parse_qname()?;
                Self::check_function_name(&name)?;
                let args = self.parse_opt_arg_list()?;
                if args.iter().all(Option::is_some) {
                    expr = Expr::Arrow {
                        base: Box::new(expr),
                        name,
                        args: args.into_iter().flatten().collect(),
                    };
                } else {
                    let arity = args.len() + 1;
                    let callee =
                        Box::new(Expr::NamedFunctionRef { name, arity });
                    expr = Expr::DynamicCall {
                        callee,
                        args: core::iter::once(Some(expr))
                            .chain(args)
                            .collect(),
                    };
                }
                continue;
            };
            let mut args = vec![Some(expr)];
            args.extend(self.parse_opt_arg_list()?);
            expr = Expr::DynamicCall { callee: Box::new(callee), args };
        }
        Ok(expr)
    }

    fn parse_simple_map(&mut self) -> Result<Expr> {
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
        matches!(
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
            )
        )
    }

    fn parse_step_expr(&mut self) -> Result<Expr> {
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
        let is_inline_fn = self.is_kw("function")
            && self.peek_at(1) == Some(&TokenKind::LParen);

        match self.peek_kind() {
            Some(TokenKind::Dot) => {
                self.pos += 1;
                self.parse_postfix_tail(Expr::ContextItem)
            }
            Some(TokenKind::Question) => {
                self.pos += 1;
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
        match self.peek_kind().cloned() {
            Some(TokenKind::Star) => {
                self.pos += 1;
                Ok(LookupKey::Wildcard)
            }
            Some(TokenKind::Name(n)) => {
                self.pos += 1;
                Ok(LookupKey::Name(n))
            }
            Some(TokenKind::IntLit(s)) => {
                self.pos += 1;
                let idx = s.parse::<i64>().map_err(|_| {
                    self.err(&format!("invalid lookup integer: {s}"))
                })?;
                Ok(LookupKey::Integer(idx))
            }
            Some(TokenKind::LParen) => {
                Ok(LookupKey::Expr(Box::new(self.parse_primary()?)))
            }
            other => Err(self.err(&format!(
                "expected lookup key after '?', found {other:?}"
            ))),
        }
    }

    fn parse_map_ctor(&mut self) -> Result<Expr> {
        if self.is_kw("map") {
            self.pos += 1;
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
            Some(TokenKind::Dollar) => Ok(Expr::VarRef(self.parse_qname()?)),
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

    fn parse_inline_function(&mut self) -> Result<Expr> {
        self.expect_kw("function")?;
        self.expect(&TokenKind::LParen, "'('")?;
        let mut params = Vec::new();
        if !self.eat(&TokenKind::RParen) {
            loop {
                self.expect(&TokenKind::Dollar, "'$'")?;
                let name = self.parse_qname()?;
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
        Ok(Expr::InlineFunction { params, ret, body: Box::new(body) })
    }

    fn parse_named_call_or_ref(&mut self, name: QNameRef) -> Result<Expr> {
        Self::check_function_name(&name)?;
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
                self.pos += 1;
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

    fn check_function_name(name: &QNameRef) -> Result<()> {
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
            self.pos += 1; // `::`
            Axis::parse(&name)
                .ok_or_else(|| self.err(&format!("unknown axis '{name}'")))?
        } else if self.is_kind_test_ahead()
            && (self.is_kw("attribute") || self.is_kw("schema-attribute"))
        {
            Axis::Attribute
        } else {
            Axis::Child
        };
        let test = self.parse_node_test()?;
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

    fn parse_node_test(&mut self) -> Result<NodeTest> {
        if self.is_kind_test_ahead() {
            return self.parse_kind_test();
        }
        Ok(NodeTest::Name(self.parse_name_test()?))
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
            "schema-element" => NodeTest::SchemaElement(self.parse_qname()?),
            "schema-attribute" => {
                NodeTest::SchemaAttribute(self.parse_qname()?)
            }
            "processing-instruction" => {
                if self.peek_kind() == Some(&TokenKind::RParen) {
                    NodeTest::ProcessingInstruction(None)
                } else {
                    match self.bump().map(|t| t.kind) {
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
                // XPath 4.0 allows wildcards such as `p:*` here.
                let nt = match self.peek_kind() {
                    Some(TokenKind::RParen) => None,
                    _ => match self.parse_name_test()? {
                        NameTest::Wildcard => None,
                        nt => Some(nt),
                    },
                };
                let test = if name.as_ref() == "element" {
                    NodeTest::Element(nt)
                } else {
                    NodeTest::Attribute(nt)
                };
                if self.eat(&TokenKind::Comma) {
                    let type_name = self.parse_qname()?;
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

    fn parse_name_test(&mut self) -> Result<NameTest> {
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

    fn parse_qname(&mut self) -> Result<QNameRef> {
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
}
