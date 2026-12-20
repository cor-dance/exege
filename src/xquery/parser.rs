// src/xquery/parser.rs
//
// XQuery 4.0 prolog, FLWOR, and constructor parser
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Parser for the W3C XQuery 4.0 core subset: prolog declarations,
//! full FLWOR clauses, direct XML element constructors, and computed
//! node constructors, delegating expressions to
//! [`crate::xpath::parse`].

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use exi::OwnedName;

use crate::xpath::{StaticContext, parse as parse_xpath};
use crate::xquery::{
    DirContent, DirElement, FlworClause, FunctionDecl, LOCAL_NS, Query,
    VarDecl, XQExpr,
};
use crate::{Error, ErrorCode, Result};

pub(crate) fn compile_query(source: &str) -> Result<Query> {
    let mut sc = StaticContext::new();
    sc.bind_namespace("local", LOCAL_NS);
    let mut p = XQParser { src: source, pos: 0, sc };
    p.skip_ws_and_comments()?;
    if p.is_eof() {
        return Err(Error::new(ErrorCode::Xpst0003, "empty XQuery module"));
    }

    // Optional `xquery version "...";`
    if p.starts_kw("xquery") {
        p.consume_kw("xquery");
        p.expect_kw("version")?;
        let _ver = p.parse_string_lit()?;
        p.skip_ws_and_comments()?;
        p.expect_char(';')?;
    }

    let mut vars = Vec::new();
    let mut functions = Vec::new();
    loop {
        p.skip_ws_and_comments()?;
        if !p.starts_kw("declare") {
            break;
        }
        p.consume_kw("declare");
        p.skip_ws_and_comments()?;
        if p.starts_kw("namespace") {
            p.consume_kw("namespace");
            let prefix = p.parse_ncname()?;
            p.skip_ws_and_comments()?;
            p.expect_char('=')?;
            let uri = p.parse_string_lit()?;
            p.sc.bind_namespace(&prefix, &uri);
            p.skip_ws_and_comments()?;
            p.expect_char(';')?;
        } else if p.starts_kw("default") {
            p.consume_kw("default");
            p.expect_kw("element")?;
            p.expect_kw("namespace")?;
            let uri = p.parse_string_lit()?;
            p.sc.set_default_element_namespace(&uri);
            p.skip_ws_and_comments()?;
            p.expect_char(';')?;
        } else if p.starts_kw("variable") {
            p.consume_kw("variable");
            p.skip_ws_and_comments()?;
            p.expect_char('$')?;
            let name = p.parse_qname(false)?;
            p.skip_ws_and_comments()?;
            let (external, expr) = if p.starts_kw("external") {
                p.consume_kw("external");
                p.skip_ws_and_comments()?;
                let def = if p.eat_str(":=") {
                    Some(p.parse_xq_expr_until(&[';'])?)
                } else {
                    None
                };
                (true, def)
            } else {
                p.expect_str(":=")?;
                (false, Some(p.parse_xq_expr_until(&[';'])?))
            };
            p.skip_ws_and_comments()?;
            p.expect_char(';')?;
            vars.push(VarDecl { name, external, expr });
        } else if p.starts_kw("function") {
            p.consume_kw("function");
            let name = p.parse_qname(false)?;
            p.skip_ws_and_comments()?;
            p.expect_char('(')?;
            let mut params = Vec::new();
            p.skip_ws_and_comments()?;
            if !p.eat_char(')') {
                loop {
                    p.skip_ws_and_comments()?;
                    p.expect_char('$')?;
                    let pname = p.parse_qname(false)?;
                    params.push(pname);
                    p.skip_ws_and_comments()?;
                    if !p.eat_char(',') {
                        break;
                    }
                }
                p.skip_ws_and_comments()?;
                p.expect_char(')')?;
            }
            p.skip_ws_and_comments()?;
            p.expect_char('{')?;
            let body = p.parse_xq_expr_until(&['}'])?;
            p.skip_ws_and_comments()?;
            p.expect_char('}')?;
            p.skip_ws_and_comments()?;
            p.expect_char(';')?;
            functions.push(FunctionDecl { name, params, body });
        } else {
            return Err(p.err("unsupported prolog declaration"));
        }
    }

    let body = p.parse_xq_expr_until(&[])?;
    p.skip_ws_and_comments()?;
    if !p.is_eof() {
        return Err(p.err("unexpected trailing input in XQuery"));
    }
    Ok(Query { static_ctx: p.sc, vars, functions, body })
}

struct XQParser<'a> {
    src: &'a str,
    pos: usize,
    sc: StaticContext,
}

impl<'a> XQParser<'a> {
    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.src.len()
    }

    fn err(&self, msg: &str) -> Error {
        Error::new(ErrorCode::Xpst0003, format!("{msg} at byte {}", self.pos))
    }

    fn skip_ws_and_comments(&mut self) -> Result<()> {
        loop {
            while let Some(b) = self.src.as_bytes().get(self.pos) {
                if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if self.rest().starts_with("(:") {
                self.pos += 2;
                let mut depth = 1usize;
                while depth > 0 {
                    if self.is_eof() {
                        return Err(self.err("unclosed XQuery comment"));
                    }
                    if self.rest().starts_with("(:") {
                        self.pos += 2;
                        depth += 1;
                    } else if self.rest().starts_with(":)") {
                        self.pos += 2;
                        depth -= 1;
                    } else {
                        let ch = self.rest().chars().next().unwrap();
                        self.pos += ch.len_utf8();
                    }
                }
                continue;
            }
            break;
        }
        Ok(())
    }

    fn eat_char(&mut self, c: char) -> bool {
        if self.rest().starts_with(c) {
            self.pos += c.len_utf8();
            true
        } else {
            false
        }
    }

    fn expect_char(&mut self, c: char) -> Result<()> {
        if self.eat_char(c) {
            Ok(())
        } else {
            Err(self.err(&format!("expected '{c}'")))
        }
    }

    fn eat_str(&mut self, s: &str) -> bool {
        if self.rest().starts_with(s) {
            self.pos += s.len();
            true
        } else {
            false
        }
    }

    fn expect_str(&mut self, s: &str) -> Result<()> {
        if self.eat_str(s) {
            Ok(())
        } else {
            Err(self.err(&format!("expected '{s}'")))
        }
    }

    fn starts_kw(&self, kw: &str) -> bool {
        let rest = self.rest();
        if !rest.starts_with(kw) {
            return false;
        }
        !rest[kw.len()..].chars().next().is_some_and(is_name_cont)
    }

    fn consume_kw(&mut self, kw: &str) {
        self.pos += kw.len();
    }

    fn expect_kw(&mut self, kw: &str) -> Result<()> {
        self.skip_ws_and_comments()?;
        if self.starts_kw(kw) {
            self.consume_kw(kw);
            Ok(())
        } else {
            Err(self.err(&format!("expected keyword '{kw}'")))
        }
    }

    fn parse_ncname(&mut self) -> Result<String> {
        self.skip_ws_and_comments()?;
        let start = self.pos;
        let Some(first) = self.rest().chars().next() else {
            return Err(self.err("expected NCName"));
        };
        if !is_name_start(first) {
            return Err(self.err("expected NCName start"));
        }
        self.pos += first.len_utf8();
        while let Some(ch) = self.rest().chars().next() {
            if is_name_cont(ch) {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
        Ok(self.src[start..self.pos].into())
    }

    fn parse_qname(&mut self, use_default_ns: bool) -> Result<OwnedName> {
        let first = self.parse_ncname()?;
        if self.eat_char(':') {
            let local = self.parse_ncname()?;
            let uri = self.sc.namespace_uri(&first).ok_or_else(|| {
                Error::new(
                    ErrorCode::Xpst0081,
                    format!("unbound namespace prefix '{first}'"),
                )
            })?;
            Ok(OwnedName::new(uri, &local).with_prefix(&first))
        } else if use_default_ns {
            let uri = self.sc.default_element_namespace();
            Ok(OwnedName::new(uri, &first))
        } else {
            Ok(OwnedName::new("", &first))
        }
    }

    fn parse_string_lit(&mut self) -> Result<String> {
        self.skip_ws_and_comments()?;
        let quote = if self.eat_char('"') {
            '"'
        } else if self.eat_char('\'') {
            '\''
        } else {
            return Err(self.err("expected string literal"));
        };
        let mut out = String::new();
        while !self.is_eof() {
            let ch = self.rest().chars().next().unwrap();
            self.pos += ch.len_utf8();
            if ch == quote {
                if self.eat_char(quote) {
                    out.push(quote);
                } else {
                    return Ok(out);
                }
            } else {
                out.push(ch);
            }
        }
        Err(self.err("unterminated string literal"))
    }

    fn parse_xq_expr_until(&mut self, terminators: &[char]) -> Result<XQExpr> {
        self.skip_ws_and_comments()?;
        let mut items = Vec::new();
        loop {
            items.push(self.parse_xq_single(terminators)?);
            self.skip_ws_and_comments()?;
            if self.eat_char(',') {
                continue;
            }
            break;
        }
        if items.len() == 1 {
            Ok(items.pop().unwrap())
        } else {
            Ok(XQExpr::Sequence(items))
        }
    }

    fn parse_xq_single(&mut self, terminators: &[char]) -> Result<XQExpr> {
        self.skip_ws_and_comments()?;
        if self.is_direct_element_start() {
            return Ok(XQExpr::DirectElement(self.parse_dir_element()?));
        }
        if self.starts_flwor() {
            return self.parse_flwor(terminators);
        }
        if self.starts_computed_constructor() {
            return self.parse_computed_constructor();
        }
        let raw = self.read_raw_xpath(terminators, &[])?;
        if raw.trim().is_empty() {
            return Err(self.err("expected expression"));
        }
        Ok(XQExpr::XPath(parse_xpath(&raw)?))
    }

    fn is_direct_element_start(&self) -> bool {
        let mut chars = self.rest().chars();
        matches!((chars.next(), chars.next()), (Some('<'), Some(c)) if is_name_start(c))
    }

    fn starts_flwor(&self) -> bool {
        if self.starts_kw("for") || self.starts_kw("let") {
            let kw_len = 3;
            let after = self.rest()[kw_len..].trim_start();
            return after.starts_with('$');
        }
        false
    }

    fn starts_computed_constructor(&self) -> bool {
        let rest = self.rest();
        for kw in [
            "element",
            "attribute",
            "text",
            "comment",
            "processing-instruction",
        ] {
            if self.starts_kw(kw) {
                let after = rest[kw.len()..].trim_start();
                if matches!(kw, "text" | "comment") {
                    if after.starts_with('{') {
                        return true;
                    }
                } else if !after.starts_with('(')
                    && !after.is_empty()
                    && (after.starts_with('{')
                        || after.chars().next().is_some_and(is_name_start))
                {
                    // Ensure there is a `{` following the constructor
                    // name.
                    if let Some(brace) = after.find('{') {
                        let head = after[..brace].trim();
                        if !head.contains('/')
                            && !head.contains('=')
                            && !head.contains(';')
                        {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    fn parse_flwor(&mut self, terminators: &[char]) -> Result<XQExpr> {
        let mut clauses = Vec::new();
        loop {
            self.skip_ws_and_comments()?;
            if self.starts_kw("for") {
                self.consume_kw("for");
                loop {
                    self.skip_ws_and_comments()?;
                    self.expect_char('$')?;
                    let var = self.parse_qname(false)?;
                    self.skip_ws_and_comments()?;
                    let pos_var = if self.starts_kw("at") {
                        self.consume_kw("at");
                        self.skip_ws_and_comments()?;
                        self.expect_char('$')?;
                        Some(self.parse_qname(false)?)
                    } else {
                        None
                    };
                    self.expect_kw("in")?;
                    let raw = self.read_raw_xpath(
                        terminators,
                        &["for", "let", "where", "order", "count", "return"],
                    )?;
                    clauses.push(FlworClause::For {
                        var,
                        pos_var,
                        expr: parse_xpath(&raw)?,
                    });
                    self.skip_ws_and_comments()?;
                    if !self.eat_char(',') {
                        break;
                    }
                }
            } else if self.starts_kw("let") {
                self.consume_kw("let");
                loop {
                    self.skip_ws_and_comments()?;
                    self.expect_char('$')?;
                    let var = self.parse_qname(false)?;
                    self.skip_ws_and_comments()?;
                    self.expect_str(":=")?;
                    self.skip_ws_and_comments()?;
                    let expr = if self.is_direct_element_start() {
                        XQExpr::DirectElement(self.parse_dir_element()?)
                    } else if self.starts_computed_constructor() {
                        self.parse_computed_constructor()?
                    } else {
                        let raw = self.read_raw_xpath(
                            terminators,
                            &[
                                "for", "let", "where", "order", "count",
                                "return",
                            ],
                        )?;
                        XQExpr::XPath(parse_xpath(&raw)?)
                    };
                    clauses.push(FlworClause::Let { var, expr });
                    self.skip_ws_and_comments()?;
                    if !self.eat_char(',') {
                        break;
                    }
                }
            } else if self.starts_kw("where") {
                self.consume_kw("where");
                let raw = self.read_raw_xpath(
                    terminators,
                    &["for", "let", "where", "order", "count", "return"],
                )?;
                clauses.push(FlworClause::Where(parse_xpath(&raw)?));
            } else if self.starts_kw("order") {
                self.consume_kw("order");
                self.expect_kw("by")?;
                loop {
                    let raw = self.read_raw_xpath(
                        terminators,
                        &[
                            "ascending",
                            "descending",
                            "for",
                            "let",
                            "where",
                            "order",
                            "count",
                            "return",
                        ],
                    )?;
                    self.skip_ws_and_comments()?;
                    let descending = if self.starts_kw("descending") {
                        self.consume_kw("descending");
                        true
                    } else {
                        if self.starts_kw("ascending") {
                            self.consume_kw("ascending");
                        }
                        false
                    };
                    clauses.push(FlworClause::OrderBy {
                        expr: parse_xpath(&raw)?,
                        descending,
                    });
                    self.skip_ws_and_comments()?;
                    if !self.eat_char(',') {
                        break;
                    }
                }
            } else if self.starts_kw("count") {
                self.consume_kw("count");
                self.skip_ws_and_comments()?;
                self.expect_char('$')?;
                let var = self.parse_qname(false)?;
                clauses.push(FlworClause::Count(var));
            } else if self.starts_kw("return") {
                self.consume_kw("return");
                let ret = self.parse_xq_single(terminators)?;
                return Ok(XQExpr::Flwor { clauses, ret: Box::new(ret) });
            } else {
                return Err(self.err("expected FLWOR clause or 'return'"));
            }
        }
    }

    fn parse_computed_constructor(&mut self) -> Result<XQExpr> {
        let kw = self.parse_ncname()?;
        match kw.as_str() {
            "text" => {
                self.skip_ws_and_comments()?;
                self.expect_char('{')?;
                let body = self.parse_xq_expr_until(&['}'])?;
                self.expect_char('}')?;
                Ok(XQExpr::ComputedText(Box::new(body)))
            }
            "comment" => {
                self.skip_ws_and_comments()?;
                self.expect_char('{')?;
                let body = self.parse_xq_expr_until(&['}'])?;
                self.expect_char('}')?;
                Ok(XQExpr::ComputedComment(Box::new(body)))
            }
            "element" | "attribute" | "processing-instruction" => {
                self.skip_ws_and_comments()?;
                let name_raw = self.read_raw_xpath(&['{'], &[])?;
                let name = if name_raw.trim().starts_with('(')
                    || name_raw.trim().starts_with('$')
                {
                    parse_xpath(&name_raw)?
                } else {
                    parse_xpath(&format!("'{}'", name_raw.trim()))?
                };
                self.expect_char('{')?;
                let body = self.parse_xq_expr_until(&['}'])?;
                self.expect_char('}')?;
                Ok(match kw.as_str() {
                    "element" => {
                        XQExpr::ComputedElement { name, body: Box::new(body) }
                    }
                    "attribute" => XQExpr::ComputedAttribute {
                        name,
                        body: Box::new(body),
                    },
                    _ => XQExpr::ComputedPI { name, body: Box::new(body) },
                })
            }
            other => Err(self.err(&format!("unknown constructor '{other}'"))),
        }
    }

    fn parse_dir_element(&mut self) -> Result<DirElement> {
        self.expect_char('<')?;
        let raw_name = self.parse_qname_raw()?;
        let mut attrs = Vec::new();
        let mut local_ns: Vec<(Option<String>, String)> = Vec::new();
        let mut raw_attrs: Vec<(String, Vec<DirContent>)> = Vec::new();
        loop {
            while let Some(b) = self.src.as_bytes().get(self.pos) {
                if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if self.eat_str("/>") {
                let saved_sc = self.sc.clone();
                for (p, u) in &local_ns {
                    match p {
                        Some(pref) => self.sc.bind_namespace(pref, u),
                        None => self.sc.set_default_element_namespace(u),
                    }
                }
                let el_name = self.resolve_raw_qname(&raw_name, true)?;
                for (an, av) in raw_attrs {
                    attrs.push((self.resolve_raw_qname(&an, false)?, av));
                }
                self.sc = saved_sc;
                return Ok(DirElement {
                    name: el_name,
                    attrs,
                    content: Vec::new(),
                });
            }
            if self.eat_char('>') {
                break;
            }
            let aname = self.parse_qname_raw()?;
            self.skip_ws_and_comments()?;
            self.expect_char('=')?;
            self.skip_ws_and_comments()?;
            let aval = self.parse_dir_attr_value()?;
            if aname == "xmlns" {
                let uri = match aval.first() {
                    Some(DirContent::Text(s)) => s.as_ref(),
                    _ => "",
                };
                local_ns.push((None, uri.into()));
            } else if let Some(pref) = aname.strip_prefix("xmlns:") {
                let uri = match aval.first() {
                    Some(DirContent::Text(s)) => s.as_ref(),
                    _ => "",
                };
                local_ns.push((Some(pref.into()), uri.into()));
            } else {
                raw_attrs.push((aname, aval));
            }
        }

        let saved_sc = self.sc.clone();
        for (p, u) in &local_ns {
            match p {
                Some(pref) => self.sc.bind_namespace(pref, u),
                None => self.sc.set_default_element_namespace(u),
            }
        }
        let el_name = self.resolve_raw_qname(&raw_name, true)?;
        for (an, av) in raw_attrs {
            attrs.push((self.resolve_raw_qname(&an, false)?, av));
        }

        let mut content = Vec::new();
        let mut text = String::new();
        while !self.is_eof() {
            if self.rest().starts_with("</") {
                if !text.is_empty() {
                    content.push(DirContent::Text(text.into_boxed_str()));
                }
                self.pos += 2;
                let close = self.parse_qname_raw()?;
                self.skip_ws_and_comments()?;
                self.expect_char('>')?;
                if close != raw_name {
                    self.sc = saved_sc;
                    return Err(self.err(&format!(
                        "mismatched closing tag </{close}> for <{raw_name}>"
                    )));
                }
                self.sc = saved_sc;
                return Ok(DirElement { name: el_name, attrs, content });
            }
            if self.is_direct_element_start() {
                if !text.is_empty() {
                    content.push(DirContent::Text(
                        core::mem::take(&mut text).into_boxed_str(),
                    ));
                }
                content.push(DirContent::Element(self.parse_dir_element()?));
                continue;
            }
            if self.rest().starts_with("{{") {
                text.push('{');
                self.pos += 2;
                continue;
            }
            if self.rest().starts_with("}}") {
                text.push('}');
                self.pos += 2;
                continue;
            }
            if self.eat_char('{') {
                if !text.is_empty() {
                    content.push(DirContent::Text(
                        core::mem::take(&mut text).into_boxed_str(),
                    ));
                }
                let expr = self.parse_xq_expr_until(&['}'])?;
                self.skip_ws_and_comments()?;
                self.expect_char('}')?;
                content.push(DirContent::Expr(expr));
                continue;
            }
            let ch = self.rest().chars().next().unwrap();
            text.push(ch);
            self.pos += ch.len_utf8();
        }
        self.sc = saved_sc;
        Err(self.err(&format!("unclosed element <{raw_name}>")))
    }

    fn parse_qname_raw(&mut self) -> Result<String> {
        let first = self.parse_ncname()?;
        if self.eat_char(':') {
            let local = self.parse_ncname()?;
            Ok(format!("{first}:{local}"))
        } else {
            Ok(first)
        }
    }

    fn resolve_raw_qname(
        &self,
        raw: &str,
        use_default_ns: bool,
    ) -> Result<OwnedName> {
        if let Some((prefix, local)) = raw.split_once(':') {
            let uri = self.sc.namespace_uri(prefix).ok_or_else(|| {
                Error::new(
                    ErrorCode::Xpst0081,
                    format!("unbound prefix '{prefix}'"),
                )
            })?;
            Ok(OwnedName::new(uri, local).with_prefix(prefix))
        } else if use_default_ns {
            Ok(OwnedName::new(self.sc.default_element_namespace(), raw))
        } else {
            Ok(OwnedName::new("", raw))
        }
    }

    fn parse_dir_attr_value(&mut self) -> Result<Vec<DirContent>> {
        let quote = if self.eat_char('"') {
            '"'
        } else if self.eat_char('\'') {
            '\''
        } else {
            return Err(self.err("expected attribute value quote"));
        };
        let mut parts = Vec::new();
        let mut text = String::new();
        while !self.is_eof() {
            if self.rest().starts_with("{{") {
                text.push('{');
                self.pos += 2;
                continue;
            }
            if self.rest().starts_with("}}") {
                text.push('}');
                self.pos += 2;
                continue;
            }
            if self.eat_char('{') {
                if !text.is_empty() {
                    parts.push(DirContent::Text(
                        core::mem::take(&mut text).into_boxed_str(),
                    ));
                }
                let expr = self.parse_xq_expr_until(&['}'])?;
                self.skip_ws_and_comments()?;
                self.expect_char('}')?;
                parts.push(DirContent::Expr(expr));
                continue;
            }
            let ch = self.rest().chars().next().unwrap();
            self.pos += ch.len_utf8();
            if ch == quote {
                if !text.is_empty() {
                    parts.push(DirContent::Text(text.into_boxed_str()));
                }
                return Ok(parts);
            }
            text.push(ch);
        }
        Err(self.err("unterminated attribute value"))
    }

    fn read_raw_xpath(
        &mut self,
        terminators: &[char],
        stop_kws: &[&str],
    ) -> Result<String> {
        let start = self.pos;
        let mut paren = 0usize;
        let mut bracket = 0usize;
        let mut brace = 0usize;
        while !self.is_eof() {
            let rest = self.rest();
            if rest.starts_with("(:") {
                self.pos += 2;
                let mut depth = 1usize;
                while depth > 0 {
                    if self.is_eof() {
                        return Err(self.err("unclosed comment"));
                    }
                    if self.rest().starts_with("(:") {
                        self.pos += 2;
                        depth += 1;
                    } else if self.rest().starts_with(":)") {
                        self.pos += 2;
                        depth -= 1;
                    } else {
                        self.pos +=
                            self.rest().chars().next().unwrap().len_utf8();
                    }
                }
                continue;
            }
            let ch = rest.chars().next().unwrap();
            if ch == '\'' || ch == '"' {
                self.pos += 1;
                while !self.is_eof() {
                    let c = self.rest().chars().next().unwrap();
                    self.pos += c.len_utf8();
                    if c == ch {
                        if self.eat_char(ch) {
                            continue;
                        }
                        break;
                    }
                }
                continue;
            }
            if paren == 0 && bracket == 0 && brace == 0 {
                if terminators.contains(&ch) || ch == ',' {
                    break;
                }
                let prev_is_boundary = self.pos == start
                    || !self.src[..self.pos]
                        .chars()
                        .next_back()
                        .is_some_and(is_name_cont);
                if prev_is_boundary
                    && stop_kws.iter().any(|kw| self.starts_kw(kw))
                {
                    break;
                }
            }
            match ch {
                '(' => paren += 1,
                ')' => paren = paren.saturating_sub(1),
                '[' => bracket += 1,
                ']' => bracket = bracket.saturating_sub(1),
                '{' => brace += 1,
                '}' => brace = brace.saturating_sub(1),
                _ => {}
            }
            self.pos += ch.len_utf8();
        }
        Ok(self.src[start..self.pos].into())
    }
}

fn is_name_start(c: char) -> bool {
    c.is_alphabetic() || c == '_'
}

fn is_name_cont(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '.')
}
