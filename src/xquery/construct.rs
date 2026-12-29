// src/xquery/construct.rs
//
// Direct constructor parser
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Reads direct constructors from the source text (XQuery 4.0 §4.12.1).
//!
//! | Rule | Here |
//! |---|---|
//! | Whitespace between tags and enclosed expressions is boundary space, dropped unless preserved. A character reference or CDATA section makes it ordinary text | `content` |
//! | `xmlns` attributes apply to the whole start tag, expressions before them included | `start_tag` reads the tag twice |
//! | In an attribute value, literal tabs and newlines become spaces | `attribute_value` |

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use exi::OwnedName;

use super::ast::*;
use super::parser::error;
use crate::xdm::Atomic;
use crate::xpath::Expr;
use crate::xpath::lexer::{TokenKind, is_ncname_start};
use crate::xpath::parser::Parser;
use crate::{ErrorCode, Result};

const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
const XMLNS_NS: &str = "http://www.w3.org/2000/xmlns/";

/// A name as written.
type RawName = (Option<Box<str>>, Box<str>);

struct StartTag {
    namespaces: Bindings,
    attributes: Vec<(RawName, Vec<Part>)>,
    empty: bool,
}

const SPACE: [char; 4] = [' ', '\t', '\r', '\n'];

impl Parser<'_> {
    pub(super) fn direct(&mut self) -> Result<Expr> {
        let start = match self.peek() {
            Some(t) if t.kind == TokenKind::Lt => t.start,
            _ => return Err(self.err("expected a constructor")),
        };
        self.seek(start);
        let made = match self.lex.src.as_bytes().get(start + 1) {
            Some(b'!') => XQExpr::Node(self.comment()?),
            Some(b'?') => XQExpr::Node(self.instruction()?),
            _ => XQExpr::Element(self.element()?),
        };
        self.fill();
        Ok(Expr::XQuery(Box::new(made)))
    }

    fn space(&mut self) -> bool {
        let start = self.lex.pos;
        while self.lex.peek().is_some_and(|c| SPACE.contains(&c)) {
            self.lex.bump();
        }
        self.lex.pos > start
    }

    fn eat_text(&mut self, s: &str) -> bool {
        let found = self.lex.rest().starts_with(s);
        if found {
            self.lex.pos += s.len();
        }
        found
    }

    fn want(&mut self, s: &str) -> Result<()> {
        if self.eat_text(s) {
            return Ok(());
        }
        Err(self.err("malformed constructor"))
    }

    fn raw_name(&mut self) -> Result<RawName> {
        let first: Box<str> = self.lex.read_ncname().into();
        if first.is_empty() {
            return Err(self.err("expected a name"));
        }
        if self.lex.rest().starts_with(':')
            && self.lex.rest()[1..].starts_with(is_ncname_start)
        {
            self.lex.pos += 1;
            return Ok((Some(first), self.lex.read_ncname().into()));
        }
        Ok((None, first))
    }

    fn until(&mut self, end: &str) -> Result<Box<str>> {
        let Some((text, _)) = self.lex.rest().split_once(end) else {
            return Err(self.err("unclosed constructor"));
        };
        let (text, len) = (Box::from(text), text.len() + end.len());
        self.lex.pos += len;
        Ok(text)
    }

    fn literal(
        &mut self,
        kind: Constructor,
        name: Option<&str>,
        text: Box<str>,
    ) -> NodeConstructor {
        NodeConstructor {
            kind,
            name: name.map(|n| ConstructorName::Fixed(OwnedName::new("", n))),
            content: Some(Expr::Literal(Atomic::String(text))),
            scope: self.scope(),
        }
    }

    fn comment(&mut self) -> Result<NodeConstructor> {
        self.want("<!--")?;
        let text = self.until("--")?;
        self.want(">")?;
        Ok(self.literal(Constructor::Comment, None, text))
    }

    fn instruction(&mut self) -> Result<NodeConstructor> {
        self.want("<?")?;
        let (None, target) = self.raw_name()? else {
            return Err(self.err("a target has no prefix"));
        };
        if target.eq_ignore_ascii_case("xml") {
            return Err(self.err("'xml' is a reserved target"));
        }
        let spaced = self.space();
        let text = self.until("?>")?;
        if !spaced && !text.is_empty() {
            return Err(self.err("expected a space after the target"));
        }
        let kind = Constructor::ProcessingInstruction;
        Ok(self.literal(kind, Some(&target), text))
    }

    fn element(&mut self) -> Result<DirElement> {
        self.want("<")?;
        let raw = self.raw_name()?;
        let start = self.lex.pos;
        // The first reading finds the xmlns attributes. Expressions
        // that come before them need a second one.
        let lenient = core::mem::replace(&mut self.state().lenient, true);
        let tag = self.start_tag();
        self.state().lenient = lenient;
        let mut tag = tag?;
        let saved = (self.state().sc.clone(), self.state().outer.clone());
        if !tag.namespaces.is_empty() {
            let state = self.state();
            let sc = alloc::sync::Arc::make_mut(&mut state.sc);
            let outer = alloc::sync::Arc::make_mut(&mut state.outer);
            for (prefix, uri) in &tag.namespaces {
                if prefix.is_empty() {
                    if !state.fixed_default_ns {
                        sc.set_default_element_namespace(uri);
                    }
                } else {
                    sc.bind_namespace(prefix, uri);
                }
                outer.retain(|(p, _)| p != prefix);
                outer.push((prefix.clone(), uri.clone()));
            }
        }
        let has_expr = tag
            .attributes
            .iter()
            .any(|(_, v)| v.iter().any(|p| matches!(p, Part::Expr(_))));
        if has_expr && !self.state().lenient {
            self.seek(start);
            tag = self.start_tag()?;
        }
        let name = self.expand(&raw, true)?;
        let mut attributes: Vec<(OwnedName, Vec<Part>)> = Vec::new();
        for (raw, value) in tag.attributes {
            let name = self.expand(&raw, false)?;
            if attributes.iter().any(|(n, _)| n.as_name() == name.as_name()) {
                return Err(error(
                    ErrorCode::Xqst0040,
                    "an attribute is given twice",
                ));
            }
            attributes.push((name, value));
        }
        let scope = self.scope();
        let content = if tag.empty {
            Vec::new()
        } else {
            let content = self.content()?;
            if self.raw_name()? != raw {
                return Err(error(
                    ErrorCode::Xqst0118,
                    "the end tag does not match the start tag",
                ));
            }
            self.space();
            self.want(">")?;
            content
        };
        (self.state().sc, self.state().outer) = saved;
        Ok(DirElement {
            name,
            namespaces: tag.namespaces,
            attributes,
            content,
            scope,
        })
    }

    fn expand(&mut self, raw: &RawName, element: bool) -> Result<OwnedName> {
        Ok(match &raw.0 {
            Some(p) if p.as_ref() == "xmlns" => {
                return Err(error(
                    ErrorCode::Xqst0070,
                    "xmlns is a reserved prefix",
                ));
            }
            Some(p) => {
                let uri = self.state().uri(p)?;
                OwnedName::new(&uri, &raw.1).with_prefix(p)
            }
            None if element => {
                let st = self.state();
                let uri = if st.fixed_default_ns {
                    st.outer
                        .iter()
                        .rev()
                        .find(|(p, _)| p.is_empty())
                        .map(|(_, u)| u.as_ref())
                        .unwrap_or_else(|| st.sc.default_element_namespace())
                } else {
                    st.sc.default_element_namespace()
                };
                OwnedName::new(uri, &raw.1)
            }
            None => OwnedName::new("", &raw.1),
        })
    }

    fn start_tag(&mut self) -> Result<StartTag> {
        let mut tag = StartTag {
            namespaces: Vec::new(),
            attributes: Vec::new(),
            empty: false,
        };
        loop {
            let spaced = self.space();
            if self.eat_text("/>") {
                tag.empty = true;
                return Ok(tag);
            }
            if self.eat_text(">") {
                return Ok(tag);
            }
            if !spaced {
                return Err(self.err("expected a space before an attribute"));
            }
            let raw = self.raw_name()?;
            self.space();
            self.want("=")?;
            self.space();
            let value = self.attribute_value()?;
            let prefix = match &raw {
                (None, l) if l.as_ref() == "xmlns" => "".into(),
                (Some(p), l) if p.as_ref() == "xmlns" => l.clone(),
                _ => {
                    tag.attributes.push((raw, value));
                    continue;
                }
            };
            let uri: Box<str> = match value.as_slice() {
                [] => "".into(),
                [Part::Text(t)] => t
                    .split(SPACE)
                    .filter(|w| !w.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ")
                    .into(),
                _ => {
                    return Err(error(
                        ErrorCode::Xqst0022,
                        "a namespace declaration must be a literal",
                    ));
                }
            };
            check_binding(&prefix, &uri)?;
            if !prefix.is_empty() && uri.is_empty() && !self.lex.xml11 {
                return Err(error(
                    ErrorCode::Xqst0085,
                    "a prefix cannot be undeclared",
                ));
            }
            if tag.namespaces.iter().any(|(p, _)| *p == prefix) {
                return Err(error(
                    ErrorCode::Xqst0071,
                    "a prefix is declared twice",
                ));
            }
            tag.namespaces.push((prefix, uri));
        }
    }

    fn attribute_value(&mut self) -> Result<Vec<Part>> {
        let quote = match self.lex.bump() {
            Some(c @ ('"' | '\'')) => c,
            _ => return Err(self.err("expected a quoted value")),
        };
        let mut parts = Vec::new();
        let mut text = String::new();
        loop {
            match self.lex.peek() {
                None => return Err(self.err("unclosed attribute value")),
                Some('<') => {
                    return Err(self.err("'<' in an attribute value"));
                }
                Some('&') => text.push_str(&self.lex.reference()?),
                Some('{') if !self.lex.rest().starts_with("{{") => {
                    if !text.is_empty() {
                        parts.push(Part::Text(
                            core::mem::take(&mut text).into(),
                        ));
                    }
                    let expr = self.embedded()?;
                    parts.push(Part::Expr(
                        expr.unwrap_or(Expr::Sequence(Vec::new())),
                    ));
                }
                Some(c) => {
                    self.lex.bump();
                    if matches!(c, '{' | '}') {
                        self.brace(c)?;
                    }
                    if c == quote {
                        if self.lex.peek() != Some(quote) {
                            break;
                        }
                        self.lex.bump();
                    }
                    let space = matches!(c, '\t' | '\r' | '\n');
                    text.push(if space { ' ' } else { c });
                }
            }
        }
        if !text.is_empty() {
            parts.push(Part::Text(text.into()));
        }
        Ok(parts)
    }

    /// The second of two braces, which stand for one.
    fn brace(&mut self, c: char) -> Result<()> {
        if self.lex.bump() == Some(c) {
            return Ok(());
        }
        Err(self.err("a brace in text must be doubled"))
    }

    /// Reads up to and including the `</` of the end tag.
    fn content(&mut self) -> Result<Vec<DirContent>> {
        let mut out = Vec::new();
        let mut text = String::new();
        // True once `text` cannot be boundary space.
        let mut solid = false;
        let keep_space = self.state().preserve_space;
        let flush = |out: &mut Vec<_>, text: &mut String, solid: &mut _| {
            if (*solid || keep_space) && !text.is_empty() {
                out.push(DirContent::Text(core::mem::take(text).into()));
            }
            text.clear();
            *solid = false;
        };
        loop {
            let rest = self.lex.rest();
            if rest.starts_with("</") {
                flush(&mut out, &mut text, &mut solid);
                self.lex.pos += 2;
                return Ok(out);
            }
            if self.eat_text("<![CDATA[") {
                text.push_str(&self.until("]]>")?);
                solid = true;
                continue;
            }
            match rest.chars().next() {
                None => return Err(self.err("unclosed element")),
                Some('<') => {
                    flush(&mut out, &mut text, &mut solid);
                    out.push(if rest.starts_with("<!") {
                        DirContent::Node(self.comment()?)
                    } else if rest.starts_with("<?") {
                        DirContent::Node(self.instruction()?)
                    } else {
                        DirContent::Element(self.nested(Self::element)?)
                    });
                }
                Some('&') => {
                    text.push_str(&self.lex.reference()?);
                    solid = true;
                }
                Some('{') if !rest.starts_with("{{") => {
                    flush(&mut out, &mut text, &mut solid);
                    if let Some(expr) = self.embedded()? {
                        out.push(DirContent::Expr(expr));
                    }
                }
                Some(c) => {
                    self.lex.bump();
                    if matches!(c, '{' | '}') {
                        self.brace(c)?;
                    }
                    solid |= !SPACE.contains(&c);
                    text.push(c);
                }
            }
        }
    }
}

/// Rejects bindings of the reserved names (XQST0070).
pub(super) fn check_binding(prefix: &str, uri: &str) -> Result<()> {
    let bad = prefix == "xmlns"
        || uri == XMLNS_NS
        || (prefix == "xml") != (uri == XML_NS);
    if bad {
        return Err(error(
            ErrorCode::Xqst0070,
            "the xml and xmlns names are reserved",
        ));
    }
    Ok(())
}
