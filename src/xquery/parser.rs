// src/xquery/parser.rs
//
// XQuery expression parser
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Parses the expressions XQuery adds to XPath (XQuery 4.0 §4).
//!
//! This extends the XPath parser, which calls back here where the
//! grammars differ:
//!
//! | Hook | Expressions |
//! |---|---|
//! | `parse_xq_single` | FLWOR, quantified, `switch`, `typeswitch`, `try` |
//! | `parse_xq_value` | `validate` and extension expressions |
//! | `parse_xq_primary` | Constructors, `ordered` and `unordered` |
//!
//! `construct` reads direct constructors from the source text and
//! [`super::prolog`] the prolog.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use exi::OwnedName;

use super::ast::*;
use crate::xpath::lexer::{Token, TokenKind};
use crate::xpath::parser::{NameUse, Parser};
use crate::xpath::{Expr, NameTest, QNameRef, SequenceType, StaticContext};
use crate::{Error, ErrorCode, Result};

/// The part of the static context that parsing needs.
pub(crate) struct State {
    pub(crate) sc: alloc::sync::Arc<StaticContext>,
    pub(crate) function_ns: Box<str>,
    pub(crate) outer: alloc::sync::Arc<Bindings>,
    pub(crate) preserve_space: bool,
    pub(crate) preserve: bool,
    pub(crate) inherit: bool,
    pub(crate) empty_greatest: bool,
    /// Accept unbound prefixes: set while looking for the `xmlns`
    /// attributes of a start tag whose expressions may use them.
    pub(crate) lenient: bool,
    /// Set by `declare fixed default element namespace`: `xmlns="..."`
    /// on direct element constructors does not override the static
    /// default element namespace of enclosed expressions.
    pub(crate) fixed_default_ns: bool,
}

impl State {
    pub(crate) fn uri(&self, prefix: &str) -> Result<Box<str>> {
        match self.sc.namespace_uri(prefix) {
            Some(uri) => Ok(uri.into()),
            None if self.lenient => Ok("".into()),
            None => Err(Error::new(
                ErrorCode::Xpst0081,
                alloc::format!("unbound prefix '{prefix}'"),
            )),
        }
    }

    pub(crate) fn resolve(
        &self,
        q: QNameRef,
        usage: NameUse,
    ) -> Result<QNameRef> {
        let (prefix, local) = match q {
            QNameRef::Prefixed { prefix, local } => (prefix, local),
            QNameRef::Braced { uri, .. }
                if uri.as_ref() == "http://www.w3.org/2000/xmlns/" =>
            {
                return Err(error(
                    ErrorCode::Xqst0070,
                    "the xmlns namespace is reserved",
                ));
            }
            braced => return Ok(braced),
        };
        let uri = match (prefix, usage) {
            (Some(p), _) => self.uri(&p)?,
            (None, NameUse::Element) => {
                self.sc.default_element_namespace().into()
            }
            (None, NameUse::Function)
                if self.function_ns.as_ref()
                    == "http://www.w3.org/2005/xpath-functions"
                    && !self.sc.is_xpath31() =>
            {
                return Ok(QNameRef::Prefixed { prefix: None, local });
            }
            (None, NameUse::Function) => self.function_ns.clone(),
            (None, NameUse::Plain) => "".into(),
        };
        Ok(QNameRef::Braced { uri, local })
    }

    pub(crate) fn resolve_test(
        &self,
        test: NameTest,
        attribute: bool,
    ) -> Result<NameTest> {
        Ok(match test {
            NameTest::Name(QNameRef::Prefixed { prefix: None, .. })
                if !attribute =>
            {
                test
            }
            NameTest::Name(q) => {
                let usage =
                    if attribute { NameUse::Plain } else { NameUse::Element };
                NameTest::Name(self.resolve(q, usage)?)
            }
            NameTest::PrefixWildcard(p) => {
                NameTest::UriWildcard(self.uri(&p)?)
            }
            other => other,
        })
    }

    pub(crate) fn scope(&self) -> Scope {
        Scope {
            statics: self.sc.clone(),
            outer: self.outer.clone(),
            preserve: self.preserve,
            inherit: self.inherit,
        }
    }
}

pub(crate) fn owned(q: &QNameRef) -> OwnedName {
    match q {
        QNameRef::Braced { uri, local } => OwnedName::new(uri, local),
        QNameRef::Prefixed { local, .. } => OwnedName::new("", local),
    }
}

pub(crate) fn error(code: ErrorCode, msg: &'static str) -> Error {
    Error::new(code, msg)
}

fn wrap(e: XQExpr) -> Expr {
    Expr::XQuery(Box::new(e))
}

const EMPTY: Expr = Expr::Sequence(Vec::new());

impl Parser<'_> {
    pub(crate) fn state(&mut self) -> &mut State {
        self.xq.as_mut().expect("an XQuery parser")
    }

    pub(crate) fn scope(&mut self) -> Scope {
        self.state().scope()
    }

    /// The source text from the current token on.
    fn source(&self) -> &str {
        self.peek().map_or("", |t| &self.lex.src[t.start..])
    }

    /// Drops the tokens read ahead and continues lexing at `pos`.
    pub(crate) fn seek(&mut self, pos: usize) {
        self.tokens.truncate(self.pos);
        self.lex_err = None;
        self.lex.pos = pos;
    }

    /// `$name`, as an expanded name.
    pub(crate) fn dollar_name(&mut self) -> Result<OwnedName> {
        self.expect(&TokenKind::Dollar, "'$'")?;
        Ok(owned(&self.var_name()?))
    }

    fn opt_type(&mut self) -> Result<Option<SequenceType>> {
        if self.eat_kw("as") {
            return self.parse_sequence_type().map(Some);
        }
        Ok(None)
    }

    pub(crate) fn string_literal(&mut self) -> Result<Box<str>> {
        match self.bump().map(|t| t.kind) {
            Some(TokenKind::StringLit(s)) => Ok(s),
            _ => Err(self.err("expected a string literal")),
        }
    }

    /// `{ Expr? }`
    pub(crate) fn enclosed(&mut self) -> Result<Option<Expr>> {
        self.expect(&TokenKind::LBrace, "'{'")?;
        if self.eat(&TokenKind::RBrace) {
            return Ok(None);
        }
        let expr = self.parse_expr()?;
        self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(Some(expr))
    }

    /// `%name(expr, ...)`, repeated. Returns `(name, args)`.
    pub(crate) fn parse_annotations(
        &mut self,
    ) -> Result<Vec<(OwnedName, Vec<Expr>)>> {
        const ANNOTATIONS: &str = "http://www.w3.org/2012/xquery";
        let mut names = Vec::new();
        while self.eat(&TokenKind::Percent) {
            let q = self.parse_qname()?;
            let name = match &q {
                QNameRef::Prefixed { prefix: None, local } => {
                    OwnedName::new(ANNOTATIONS, local)
                }
                _ => owned(&self.state().resolve(q, NameUse::Plain)?),
            };
            let n = name.as_name();
            if super::prolog::reserved(n.uri())
                || n.uri() == ANNOTATIONS
                    && !matches!(
                        n.local_name(),
                        "public" | "private" | "fixed"
                    )
            {
                return Err(error(
                    ErrorCode::Xqst0045,
                    "annotation in a reserved namespace",
                ));
            }
            let mut args = Vec::new();
            if self.eat(&TokenKind::LParen) {
                let empty_ok = !self.state().sc.is_xpath31();
                if !(empty_ok && self.eat(&TokenKind::RParen)) {
                    loop {
                        if !self.state().sc.is_xpath31() {
                            match self.peek_kind() {
                                Some(
                                    TokenKind::StringLit(_)
                                    | TokenKind::IntLit(_)
                                    | TokenKind::DecimalLit(_)
                                    | TokenKind::DoubleLit(_)
                                    | TokenKind::Hash,
                                ) => args.push(self.parse_primary()?),
                                Some(TokenKind::Plus | TokenKind::Minus) => {
                                    let neg = matches!(
                                        self.peek_kind(),
                                        Some(TokenKind::Minus)
                                    );
                                    self.bump();
                                    if !matches!(
                                        self.peek_kind(),
                                        Some(
                                            TokenKind::IntLit(_)
                                                | TokenKind::DecimalLit(_)
                                                | TokenKind::DoubleLit(_),
                                        )
                                    ) {
                                        return Err(self.err(
                                            "expected a numeric literal",
                                        ));
                                    }
                                    let lit = self.parse_primary()?;
                                    args.push(if neg {
                                        Expr::Unary {
                                            op: crate::xpath::ast::UnaryOp::Minus,
                                            expr: Box::new(lit),
                                        }
                                    } else {
                                        lit
                                    });
                                }
                                Some(TokenKind::Name(s))
                                    if matches!(
                                        s.as_ref(),
                                        "true" | "false"
                                    ) =>
                                {
                                    let e = self.parse_primary()?;
                                    if !matches!(
                                        &e,
                                        Expr::FunctionCall { args, .. }
                                            if args.is_empty()
                                    ) {
                                        return Err(self.err(
                                            "expected true() or false()",
                                        ));
                                    }
                                    args.push(e);
                                }
                                _ => {
                                    return Err(self.err(
                                        "expected an annotation argument",
                                    ));
                                }
                            }
                        } else {
                            if !matches!(
                                self.peek_kind(),
                                Some(
                                    TokenKind::StringLit(_)
                                        | TokenKind::IntLit(_)
                                        | TokenKind::DecimalLit(_)
                                        | TokenKind::DoubleLit(_)
                                )
                            ) {
                                return Err(self.err("expected a literal"));
                            }
                            args.push(self.parse_primary()?);
                        }
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    self.expect(&TokenKind::RParen, "')'")?;
                }
            }
            names.push((name, args));
        }
        Ok(names)
    }

    pub(crate) fn parse_xq_single(&mut self) -> Result<Option<Expr>> {
        let next = self.peek_at(1);
        let Some(TokenKind::Name(kw)) = self.peek_kind() else {
            return Ok(None);
        };
        let dollar = next == Some(&TokenKind::Dollar);
        let paren = next == Some(&TokenKind::LParen);
        let window = matches!(next, Some(TokenKind::Name(n))
            if matches!(n.as_ref(), "tumbling" | "sliding"))
            && matches!(self.peek_at(2), Some(TokenKind::Name(n))
                if n.as_ref() == "window");
        let member_or_map = matches!(next, Some(TokenKind::Name(n))
            if matches!(n.as_ref(), "member" | "key" | "value"))
            && self.peek_at(2) == Some(&TokenKind::Dollar);
        Ok(Some(match kw.as_ref() {
            "for" if dollar || window || member_or_map => self.flwor()?,
            "let" if dollar => self.flwor()?,
            "some" | "every" if dollar => self.quantified()?,
            "switch" if paren => self.switch()?,
            "typeswitch" if paren => self.typeswitch()?,
            "try" if next == Some(&TokenKind::LBrace) => self.try_catch()?,
            _ => return Ok(None),
        }))
    }

    fn flwor(&mut self) -> Result<Expr> {
        let mut clauses = Vec::new();
        loop {
            if self.is_kw("for") {
                self.advance(1);
                if self.is_kw("tumbling") || self.is_kw("sliding") {
                    clauses.push(self.window()?);
                    continue;
                }
                loop {
                    clauses.push(self.for_binding()?);
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
            } else if self.eat_kw("let") {
                loop {
                    let close = if self.peek_kind() == Some(&TokenKind::Dollar)
                    {
                        match self.peek_at(1) {
                            Some(TokenKind::LParen) => Some(TokenKind::RParen),
                            Some(TokenKind::LBracket) => {
                                Some(TokenKind::RBracket)
                            }
                            Some(TokenKind::LBrace) => Some(TokenKind::RBrace),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    if let Some(close) = close {
                        self.advance(2);
                        let parts = self
                            .parse_destructuring_parts(close, clauses.len())?;
                        for (name, ty, expr) in parts {
                            clauses.push(FlworClause::Let {
                                var: owned(&name),
                                ty,
                                expr,
                            });
                        }
                    } else {
                        let var = self.dollar_name()?;
                        let ty = self.opt_type()?;
                        self.expect(&TokenKind::ColonEq, "':='")?;
                        let expr = self.parse_expr_single()?;
                        clauses.push(FlworClause::Let { var, ty, expr });
                    }
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
            } else if self.eat_kw("where") {
                clauses.push(FlworClause::Where(self.parse_expr_single()?));
            } else if self.eat_kw("while") {
                clauses.push(FlworClause::While(self.parse_expr_single()?));
            } else if !self.state().sc.is_xpath31() && self.eat_kw("trace") {
                let value = self.parse_expr_single()?;
                let label = if self.eat_kw("label") {
                    Some(self.parse_expr_single()?)
                } else {
                    None
                };
                clauses.push(FlworClause::Trace { value, label });
            } else if self.eat_kw("count") {
                clauses.push(FlworClause::Count(self.dollar_name()?));
            } else if self.eat_kw("group") {
                self.expect_kw("by")?;
                clauses.push(self.group_by()?);
            } else if self.is_kw("stable") || self.is_kw("order") {
                self.eat_kw("stable");
                self.expect_kw("order")?;
                self.expect_kw("by")?;
                clauses.push(self.order_by()?);
            } else {
                break;
            }
        }
        self.expect_kw("return")?;
        let ret = self.parse_expr_single()?;
        Ok(wrap(XQExpr::Flwor { clauses, ret }))
    }

    fn for_binding(&mut self) -> Result<FlworClause> {
        if self.eat_kw("member") {
            let var = self.dollar_name()?;
            let ty = self.opt_type()?;
            let at = if self.eat_kw("at") {
                Some(self.dollar_name()?)
            } else {
                None
            };
            if at.as_ref() == Some(&var) {
                return Err(error(
                    ErrorCode::Xqst0089,
                    "a positional variable needs a name of its own",
                ));
            }
            self.expect_kw("in")?;
            let expr = self.parse_expr_single()?;
            return Ok(FlworClause::ForMember { var, ty, at, expr });
        }
        if self.is_kw("key") || self.is_kw("value") {
            let (key, key_ty) = if self.eat_kw("key") {
                (Some(self.dollar_name()?), self.opt_type()?)
            } else {
                (None, None)
            };
            let (value, value_ty) = if self.eat_kw("value") {
                (Some(self.dollar_name()?), self.opt_type()?)
            } else {
                (None, None)
            };
            let at = if self.eat_kw("at") {
                Some(self.dollar_name()?)
            } else {
                None
            };
            let names: Vec<_> =
                [&key, &value, &at].into_iter().flatten().collect();
            for i in 0..names.len() {
                if names[i + 1..].contains(&names[i]) {
                    return Err(error(
                        ErrorCode::Xqst0089,
                        "each binding variable needs a name of its own",
                    ));
                }
            }
            self.expect_kw("in")?;
            let expr = self.parse_expr_single()?;
            return Ok(FlworClause::ForMap {
                key,
                key_ty,
                value,
                value_ty,
                at,
                expr,
            });
        }
        let var = self.dollar_name()?;
        let ty = self.opt_type()?;
        let allowing_empty = self.eat_kw("allowing");
        if allowing_empty {
            self.expect_kw("empty")?;
        }
        let at =
            if self.eat_kw("at") { Some(self.dollar_name()?) } else { None };
        if at.as_ref() == Some(&var) {
            return Err(error(
                ErrorCode::Xqst0089,
                "a positional variable needs a name of its own",
            ));
        }
        self.expect_kw("in")?;
        let expr = self.parse_expr_single()?;
        Ok(FlworClause::For { var, ty, allowing_empty, at, expr })
    }

    fn window(&mut self) -> Result<FlworClause> {
        let sliding = self.is_kw("sliding");
        self.advance(2);
        let var = self.dollar_name()?;
        let ty = self.opt_type()?;
        self.expect_kw("in")?;
        let expr = self.parse_expr_single()?;
        let start = if !self.state().sc.is_xpath31() && !self.is_kw("start") {
            WindowCondition {
                item: None,
                at: None,
                previous: None,
                next: None,
                when: Expr::Literal(crate::xdm::Atomic::boolean(true)),
            }
        } else {
            self.expect_kw("start")?;
            self.window_condition()?
        };
        let only_end = self.eat_kw("only");
        let end = if only_end || sliding || self.is_kw("end") {
            self.expect_kw("end")?;
            Some(self.window_condition()?)
        } else {
            None
        };
        let mut names = Vec::from([&var]);
        for c in [Some(&start), end.as_ref()].into_iter().flatten() {
            names.extend(
                [&c.item, &c.at, &c.previous, &c.next].into_iter().flatten(),
            );
        }
        for (i, n) in names.iter().enumerate() {
            if names[..i].contains(n) {
                return Err(error(
                    ErrorCode::Xqst0103,
                    "a window clause binds a name twice",
                ));
            }
        }
        Ok(FlworClause::Window(Box::new(Window {
            sliding,
            var,
            ty,
            expr,
            start,
            end,
            only_end,
        })))
    }

    fn window_condition(&mut self) -> Result<WindowCondition> {
        let item = if self.peek_kind() == Some(&TokenKind::Dollar) {
            Some(self.dollar_name()?)
        } else {
            None
        };
        let mut named = |kw| {
            if self.eat_kw(kw) {
                return self.dollar_name().map(Some);
            }
            Ok(None)
        };
        let at = named("at")?;
        let previous = named("previous")?;
        let next = named("next")?;
        let when = if !self.state().sc.is_xpath31() && !self.is_kw("when") {
            Expr::Literal(crate::xdm::Atomic::boolean(true))
        } else {
            self.expect_kw("when")?;
            self.parse_expr_single()?
        };
        Ok(WindowCondition { item, at, previous, next, when })
    }

    fn collation(&mut self) -> Result<Option<Box<str>>> {
        if !self.eat_kw("collation") {
            return Ok(None);
        }
        let uri = self.string_literal()?;
        let mut probe = self.state().sc.as_ref().clone();
        super::prolog::set_collation(&mut probe, &uri).map_err(|_| {
            error(ErrorCode::Xqst0076, "unsupported collation")
        })?;
        Ok(Some(probe.default_collation().into()))
    }

    fn group_by(&mut self) -> Result<FlworClause> {
        let mut keys = Vec::new();
        loop {
            let var = self.dollar_name()?;
            let ty = self.opt_type()?;
            let expr = if ty.is_some()
                || self.peek_kind() == Some(&TokenKind::ColonEq)
            {
                self.expect(&TokenKind::ColonEq, "':='")?;
                Some(self.parse_expr_single()?)
            } else {
                None
            };
            let collation = self.collation()?;
            keys.push(GroupKey { var, ty, expr, collation });
            if !self.eat(&TokenKind::Comma) {
                return Ok(FlworClause::GroupBy(keys));
            }
        }
    }

    fn order_by(&mut self) -> Result<FlworClause> {
        let mut keys = Vec::new();
        loop {
            let expr = self.parse_expr_single()?;
            let descending = self.eat_kw("descending");
            if !descending {
                self.eat_kw("ascending");
            }
            let mut empty_greatest = self.state().empty_greatest;
            if self.eat_kw("empty") {
                empty_greatest = self.eat_kw("greatest");
                if !empty_greatest {
                    self.expect_kw("least")?;
                }
            }
            let collation = self.collation()?;
            keys.push(OrderKey {
                expr,
                descending,
                empty_greatest,
                collation,
            });
            if !self.eat(&TokenKind::Comma) {
                return Ok(FlworClause::OrderBy(keys));
            }
        }
    }

    fn quantified(&mut self) -> Result<Expr> {
        let every = self.is_kw("every");
        self.advance(1);
        let mut bindings = Vec::new();
        loop {
            self.expect(&TokenKind::Dollar, "'$'")?;
            let name = self.var_name()?;
            let ty = self.opt_type()?;
            self.expect_kw("in")?;
            let mut expr = self.parse_expr_single()?;
            if let Some(ty) = ty {
                expr = wrap(XQExpr::Check { expr, ty, each: true });
            }
            bindings.push((name, expr));
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect_kw("satisfies")?;
        let satisfies = Box::new(self.parse_expr_single()?);
        Ok(Expr::Quantified { every, bindings, satisfies })
    }

    fn switch(&mut self) -> Result<Expr> {
        self.advance(2);
        let operand = if !self.state().sc.is_xpath31()
            && self.peek_kind() == Some(&TokenKind::RParen)
        {
            Expr::FunctionCall {
                name: QNameRef::Braced {
                    uri: "http://www.w3.org/2005/xpath-functions".into(),
                    local: "true".into(),
                },
                args: Vec::new(),
            }
        } else {
            self.parse_expr()?
        };
        self.expect(&TokenKind::RParen, "')'")?;
        let braced =
            !self.state().sc.is_xpath31() && self.eat(&TokenKind::LBrace);
        let mut cases = Vec::new();
        while self.is_kw("case") {
            let mut values = Vec::new();
            while self.eat_kw("case") {
                values.push(self.parse_expr_single()?);
            }
            self.expect_kw("return")?;
            cases.push((values, self.parse_expr_single()?));
        }
        if cases.is_empty() && !braced {
            return Err(self.err("expected 'case'"));
        }
        let default = if braced && !self.is_kw("default") {
            EMPTY
        } else {
            self.expect_kw("default")?;
            self.expect_kw("return")?;
            self.parse_expr_single()?
        };
        if braced {
            self.expect(&TokenKind::RBrace, "'}'")?;
        }
        Ok(wrap(XQExpr::Switch { operand, cases, default }))
    }

    fn typeswitch(&mut self) -> Result<Expr> {
        self.advance(2);
        let operand = self.parse_expr()?;
        self.expect(&TokenKind::RParen, "')'")?;
        let braced =
            !self.state().sc.is_xpath31() && self.eat(&TokenKind::LBrace);
        let mut cases = Vec::new();
        while self.eat_kw("case") {
            let var = if self.peek_kind() == Some(&TokenKind::Dollar) {
                let var = self.dollar_name()?;
                self.expect_kw("as")?;
                Some(var)
            } else {
                None
            };
            let mut types = Vec::from([self.parse_sequence_type()?]);
            while self.eat(&TokenKind::Pipe) {
                types.push(self.parse_sequence_type()?);
            }
            self.expect_kw("return")?;
            let body = self.parse_expr_single()?;
            cases.push(TypeCase { var, types, body });
        }
        if cases.is_empty() && !braced {
            return Err(self.err("expected 'case'"));
        }
        if braced && !self.is_kw("default") {
            cases.push(TypeCase { var: None, types: Vec::new(), body: EMPTY });
        } else {
            self.expect_kw("default")?;
            let var = if self.peek_kind() == Some(&TokenKind::Dollar) {
                Some(self.dollar_name()?)
            } else {
                None
            };
            self.expect_kw("return")?;
            let body = self.parse_expr_single()?;
            cases.push(TypeCase { var, types: Vec::new(), body });
        }
        if braced {
            self.expect(&TokenKind::RBrace, "'}'")?;
        }
        Ok(wrap(XQExpr::Typeswitch { operand, cases }))
    }

    fn try_catch(&mut self) -> Result<Expr> {
        self.advance(1);
        let body = self.enclosed()?.unwrap_or(EMPTY);
        let mut catches = Vec::new();
        while self.eat_kw("catch") {
            let mut tests = Vec::new();
            loop {
                let test = self.parse_name_test()?;
                // An unprefixed error name is in no namespace.
                tests.push(self.state().resolve_test(test, true)?);
                if !self.eat(&TokenKind::Pipe) {
                    break;
                }
            }
            catches.push((tests, self.enclosed()?.unwrap_or(EMPTY)));
        }
        let finally = if self.eat_kw("finally") {
            Some(self.enclosed()?.unwrap_or(EMPTY))
        } else {
            None
        };
        if catches.is_empty() && finally.is_none() {
            return Err(self.err("expected 'catch' or 'finally'"));
        }
        Ok(wrap(XQExpr::TryCatch { body, catches, finally }))
    }

    pub(crate) fn parse_xq_value(&mut self) -> Result<Option<Expr>> {
        if self.is_kw("validate") {
            let next = self.peek_at(1);
            let mode = matches!(next, Some(TokenKind::Name(n))
                if matches!(n.as_ref(), "lax" | "strict" | "type"));
            if next == Some(&TokenKind::LBrace)
                || (mode && self.peek_at(2) != Some(&TokenKind::LParen))
            {
                self.advance(1);
                let mode = if self.eat_kw("type") {
                    ValidateMode::Type(self.type_name()?)
                } else if self.eat_kw("lax") {
                    ValidateMode::Lax
                } else {
                    self.eat_kw("strict");
                    ValidateMode::Strict
                };
                let Some(expr) = self.enclosed()? else {
                    return Err(self.err("expected an expression"));
                };
                #[cfg(not(feature = "xml"))]
                {
                    let _ = (mode, expr);
                    return Err(error(
                        ErrorCode::Xqst0075,
                        "validation requires feature xml",
                    ));
                }
                #[cfg(feature = "xml")]
                return Ok(Some(wrap(XQExpr::Validate {
                    mode,
                    expr: Box::new(expr),
                })));
            }
        }
        let starts_pragma = |s: &str| {
            let Some(rest) = s.strip_prefix("(#") else {
                return false;
            };
            let Some((body, _)) = rest.split_once("#)") else {
                return false;
            };
            let name = body.trim_start_matches([' ', '\t', '\r', '\n']);
            let after_name = if let Some(r) = name.strip_prefix("Q{") {
                r.find('}').map(|i| &r[i + 1..]).unwrap_or("")
            } else {
                name
            };
            let token =
                after_name.split([' ', '\t', '\r', '\n']).next().unwrap_or("");
            crate::xdm::lexical::split_qname(token).is_some()
        };
        if !starts_pragma(self.source()) {
            return Ok(None);
        }
        while starts_pragma(self.source()) {
            self.pragma()?;
        }
        match self.enclosed()? {
            Some(expr) => Ok(Some(expr)),
            None => Err(error(
                ErrorCode::Xqst0079,
                "no pragma is known and there is no fallback expression",
            )),
        }
    }

    /// `(# name contents #)`. No pragma is known, so all are skipped.
    fn pragma(&mut self) -> Result<()> {
        let start = self.peek().map_or(0, |t| t.start) + 2;
        self.seek(start);
        let bad = || error(ErrorCode::Xpst0003, "invalid pragma");
        let (body, _) = self.lex.rest().split_once("#)").ok_or_else(bad)?;
        let name = body.trim_start_matches([' ', '\t', '\r', '\n']);
        let (name, len) = match name.strip_prefix("Q{") {
            Some(rest) => {
                let close = rest.find('}').ok_or_else(bad)?;
                let local = &rest[close + 1..];
                (local, body.len())
            }
            None => (name, body.len()),
        };
        let braced = name.len() != body.trim_start().len();
        let name = name.split([' ', '\t', '\r', '\n']).next().unwrap_or("");
        let (prefix, _) =
            crate::xdm::lexical::split_qname(name).ok_or_else(bad)?;
        if let Some(p) = prefix {
            if braced {
                return Err(bad());
            }
            self.state().uri(p)?;
        }
        self.seek(start + len + 2);
        self.fill();
        Ok(())
    }

    pub(crate) fn parse_xq_primary(&mut self) -> Result<Option<Expr>> {
        match self.peek_kind() {
            Some(TokenKind::Lt) => return self.direct().map(Some),
            Some(TokenKind::StringConstructor) => {
                return self.string_constructor().map(Some);
            }
            Some(TokenKind::Percent) => {
                let names = self.parse_annotations()?;
                if names.iter().any(|(n, _)| {
                    n.as_name().uri() == super::prolog::ANNOTATIONS
                }) {
                    return Err(error(
                        ErrorCode::Xqst0125,
                        "an inline function has no visibility",
                    ));
                }
                return self.parse_inline_function().map(Some);
            }
            Some(TokenKind::Name(_)) => {}
            _ => return Ok(None),
        }
        let Some(TokenKind::Name(kw)) = self.peek_kind().cloned() else {
            return Ok(None);
        };
        let brace = self.peek_at(1) == Some(&TokenKind::LBrace);
        // `element name {`, where the name can be any QName.
        let named = matches!(
            self.peek_at(1),
            Some(
                TokenKind::Name(_)
                    | TokenKind::PrefixedName { .. }
                    | TokenKind::BracedName { .. }
            )
        ) && self.peek_at(2) == Some(&TokenKind::LBrace);
        let hashed = !self.state().sc.is_xpath31()
            && self.peek_at(1) == Some(&TokenKind::Hash)
            && matches!(
                self.peek_at(2),
                Some(
                    TokenKind::Name(_)
                        | TokenKind::PrefixedName { .. }
                        | TokenKind::BracedName { .. }
                )
            )
            && self.peek_at(3) == Some(&TokenKind::LBrace);
        let (kind, has_name) = match kw.as_ref() {
            "ordered" | "unordered" if brace => {
                self.advance(1);
                return Ok(Some(self.enclosed()?.unwrap_or(EMPTY)));
            }
            "document" if brace => (Constructor::Document, false),
            "text" if brace => (Constructor::Text, false),
            "comment" if brace => (Constructor::Comment, false),
            "element" if brace || named || hashed => {
                (Constructor::Element, true)
            }
            "attribute" if brace || named || hashed => {
                (Constructor::Attribute, true)
            }
            "processing-instruction" if brace || named || hashed => {
                (Constructor::ProcessingInstruction, true)
            }
            "namespace" if brace || named || hashed => {
                (Constructor::Namespace, true)
            }
            _ => return Ok(None),
        };
        self.advance(1);
        let name = if !has_name {
            None
        } else if brace {
            let expr = self
                .enclosed()?
                .ok_or_else(|| self.err("expected a name expression"))?;
            Some(ConstructorName::Computed(expr))
        } else {
            if hashed {
                self.eat(&TokenKind::Hash);
            }
            Some(ConstructorName::Fixed(self.constructor_name(kind)?))
        };
        let content = self.enclosed()?;
        let scope = self.scope();
        Ok(Some(wrap(XQExpr::Node(NodeConstructor {
            kind,
            name,
            content,
            scope,
        }))))
    }

    fn constructor_name(&mut self, kind: Constructor) -> Result<OwnedName> {
        let q = self.parse_qname()?;
        if !matches!(kind, Constructor::Element | Constructor::Attribute) {
            return match q {
                QNameRef::Prefixed { prefix: None, local } => {
                    Ok(OwnedName::new("", &local))
                }
                _ => Err(self.err("expected a name without a prefix")),
            };
        }
        let prefix = match &q {
            QNameRef::Prefixed { prefix: Some(p), .. } => Some(p.clone()),
            _ => None,
        };
        let usage = if kind == Constructor::Element {
            NameUse::Element
        } else {
            NameUse::Plain
        };
        let name = owned(&self.state().resolve(q, usage)?);
        Ok(match prefix {
            Some(p) => name.with_prefix(&p),
            None => name,
        })
    }

    /// ```` ``[text `{expr}` text]`` ```` (§4.10).
    fn string_constructor(&mut self) -> Result<Expr> {
        let start = self.peek().map_or(0, |t| t.end);
        self.seek(start);
        let mut parts = Vec::new();
        let mut text = String::new();
        loop {
            if self.lex.rest().starts_with("]``") {
                let end = self.lex.pos + 3;
                self.seek(end);
                self.fill();
                if !text.is_empty() {
                    parts.push(Part::Text(text.into()));
                }
                return Ok(wrap(XQExpr::StringConstructor(parts)));
            }
            if self.lex.rest().starts_with("`{") {
                if !text.is_empty() {
                    parts.push(Part::Text(core::mem::take(&mut text).into()));
                }
                self.lex.pos += 1;
                if let Some(expr) = self.embedded()? {
                    parts.push(Part::Expr(expr));
                }
                if !self.lex.rest().starts_with('`') {
                    return Err(self.err("expected '`' after '}'"));
                }
                self.lex.pos += 1;
                continue;
            }
            match self.lex.bump() {
                Some(c) => text.push(c),
                None => {
                    return Err(self.err("unclosed string constructor"));
                }
            }
        }
    }

    /// An enclosed expression inside text: tokenizes from the `{` at
    /// the lexer's position and leaves it just after the `}`.
    pub(crate) fn embedded(&mut self) -> Result<Option<Expr>> {
        let start = self.lex.pos;
        self.seek(start);
        self.fill();
        self.expect(&TokenKind::LBrace, "'{'")?;
        let expr = if self.peek_kind() == Some(&TokenKind::RBrace) {
            None
        } else {
            Some(self.parse_expr()?)
        };
        let end = match self.peek() {
            Some(Token { kind: TokenKind::RBrace, end, .. }) => *end,
            _ => return Err(self.err("expected '}'")),
        };
        self.seek(end);
        Ok(expr)
    }
}
