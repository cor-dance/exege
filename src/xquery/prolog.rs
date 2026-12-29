// src/xquery/prolog.rs
//
// XQuery modules and prologs
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Parses a module: its version declaration, prolog and body (XQuery
//! 4.0 §5).
//!
//! | Rule | Error |
//! |---|---|
//! | Setters, namespaces and imports come before other declarations | XPST0003 |
//! | Each setter appears once | XQST0032, 0038, 0055, 0065 to 0069 |
//! | A prefix is declared once | XQST0033 |
//! | Reserved namespaces hold no declarations | XQST0045 |
//! | A library module declares names in its own namespace | XQST0048 |

use alloc::boxed::Box;
use alloc::vec::Vec;

use exi::OwnedName;

use super::construct::check_binding;
use super::parser::{State, error, owned};
use crate::xpath::eval::serialize::Output;
use crate::xpath::lexer::{Lexer, TokenKind};
use crate::xpath::parser::{NameUse, Parser};
use crate::xpath::{DecimalFormat, Expr, SequenceType, StaticContext};
use crate::{ErrorCode, Result};

pub(super) const ANNOTATIONS: &str = "http://www.w3.org/2012/xquery";
const FN_NS: &str = "http://www.w3.org/2005/xpath-functions";
const OUTPUT_NS: &str = "http://www.w3.org/2010/xslt-xquery-serialization";
const XSI_NS: &str = "http://www.w3.org/2001/XMLSchema-instance";

/// The words that follow `declare`.
const DECLARATIONS: [&str; 16] = [
    "base-uri",
    "boundary-space",
    "construction",
    "context",
    "copy-namespaces",
    "decimal-format",
    "default",
    "fixed",
    "function",
    "namespace",
    "option",
    "ordering",
    "record",
    "revalidation",
    "type",
    "variable",
];

/// Namespaces a query may not declare functions or variables in.
pub(super) fn reserved(uri: &str) -> bool {
    uri == FN_NS
        || uri == XSI_NS
        || matches!(
            uri,
            "http://www.w3.org/XML/1998/namespace"
                | "http://www.w3.org/2001/XMLSchema"
                | "http://www.w3.org/2005/xpath-functions/math"
                | "http://www.w3.org/2005/xpath-functions/map"
                | "http://www.w3.org/2005/xpath-functions/array"
        )
}

/// A declared parameter of an XQuery function.
#[derive(Debug)]
pub(crate) struct Param {
    pub(crate) name: OwnedName,
    pub(crate) ty: Option<SequenceType>,
    pub(crate) default: Option<Expr>,
}

/// A function's parameters, with the types and defaults they declare.
pub(crate) type Params = Vec<Param>;

/// A synthetic constructor for a `declare type` or `declare record`.
#[derive(Clone, Debug)]
pub(crate) enum Ctor {
    Record(OwnedName),
    Type(crate::xpath::ItemType),
}

/// A `declare function` declaration.
#[derive(Debug)]
pub(crate) struct Function {
    pub(crate) name: OwnedName,
    pub(crate) params: Params,
    pub(crate) ret: Option<SequenceType>,
    /// `None` for an external function.
    pub(crate) body: Option<Expr>,
    pub(crate) ctor: Option<Ctor>,
    pub(crate) annotations: Vec<(OwnedName, Vec<Expr>)>,
    pub(crate) private: bool,
    pub(crate) statics: alloc::sync::Arc<StaticContext>,
}

impl Function {
    pub(crate) fn min_arity(&self) -> usize {
        self.params
            .iter()
            .rposition(|p| p.default.is_none())
            .map_or(0, |i| i + 1)
    }

    pub(crate) fn max_arity(&self) -> usize {
        self.params.len()
    }
}

/// A `declare variable` declaration.
#[derive(Debug)]
pub(crate) struct Variable {
    pub(crate) name: OwnedName,
    pub(crate) ty: Option<SequenceType>,
    pub(crate) external: bool,
    pub(crate) value: Option<Expr>,
    pub(crate) private: bool,
    pub(crate) statics: alloc::sync::Arc<StaticContext>,
}

/// A `declare context item` or `declare context value` declaration.
#[derive(Debug)]
pub(crate) struct ContextItem {
    pub(crate) ty: Option<SequenceType>,
    pub(crate) sequence: bool,
    pub(crate) external: bool,
    pub(crate) value: Option<Expr>,
    pub(crate) statics: alloc::sync::Arc<StaticContext>,
}

/// An `import module` declaration.
pub(crate) struct Import {
    pub(crate) uri: Box<str>,
    pub(crate) hints: Vec<Box<str>>,
}

/// A `declare type` declaration (XQuery 4.0 §5.17).
#[derive(Debug)]
pub(crate) struct TypeDecl {
    pub(crate) name: OwnedName,
    pub(crate) ty: crate::xpath::ItemType,
    pub(crate) private: bool,
    pub(crate) statics: alloc::sync::Arc<StaticContext>,
}

/// One field of a `declare record` declaration.
#[derive(Clone, Debug)]
pub(crate) struct RecordFieldDecl {
    pub(crate) name: Box<str>,
    pub(crate) ty: SequenceType,
    pub(crate) default: Option<Expr>,
    pub(crate) fixed: bool,
}

/// A `declare record` declaration (XQuery 4.0 §5.18).
#[derive(Debug)]
pub(crate) struct RecordDecl {
    pub(crate) name: OwnedName,
    pub(crate) base: Option<OwnedName>,
    pub(crate) fields: Vec<RecordFieldDecl>,
    pub(crate) checks: Vec<Expr>,
    pub(crate) private: bool,
    pub(crate) statics: alloc::sync::Arc<StaticContext>,
}

/// A parsed module.
pub(crate) struct Module {
    /// The target namespace of a library module.
    pub(crate) uri: Option<Box<str>>,
    pub(crate) statics: alloc::sync::Arc<StaticContext>,
    pub(crate) functions: Vec<Function>,
    pub(crate) variables: Vec<Variable>,
    pub(crate) types: Vec<TypeDecl>,
    pub(crate) records: Vec<RecordDecl>,
    pub(crate) context_item: Option<ContextItem>,
    pub(crate) imports: Vec<Import>,
    pub(crate) schemas: Vec<Import>,
    pub(crate) output: Output,
    pub(crate) body: Option<Expr>,
}

/// Which of the declarations that appear once have been seen.
#[derive(Default)]
struct Seen {
    setters: Vec<ErrorCode>,
    prefixes: Vec<Box<str>>,
    formats: Vec<Option<OwnedName>>,
    schemas: Vec<Box<str>>,
    output: Vec<Box<str>>,
}

impl Seen {
    fn once(&mut self, code: ErrorCode) -> Result<()> {
        if self.setters.contains(&code) {
            return Err(error(code, "declared twice"));
        }
        self.setters.push(code);
        Ok(())
    }
}

/// Resolves `uri` against the static base and makes it the default
/// collation.
pub(super) fn set_collation(sc: &mut StaticContext, uri: &str) -> Result<()> {
    let base = sc.base_uri();
    let uri = crate::xpath::eval::resolve_ref(uri, base)
        .unwrap_or_else(|_| uri.into());
    sc.set_default_collation(&uri)
}

/// Parses the module in `source`, which has XML line endings, in the
/// initial static context `statics`.
pub(crate) fn parse(source: &str, statics: &StaticContext) -> Result<Module> {
    let mut sc = statics.clone();
    for (p, uri) in [("local", super::LOCAL_NS), ("xsi", XSI_NS)] {
        if sc.namespace_uri(p).is_none() {
            sc.bind_namespace(p, uri);
        }
    }
    if !sc.is_xpath31() {
        for (p, uri) in [
            ("output", OUTPUT_NS),
            ("err", super::eval::ERR_NS),
            ("xq", ANNOTATIONS),
        ] {
            if sc.namespace_uri(p).is_none() {
                sc.bind_namespace(p, uri);
            }
        }
    }
    let sc = alloc::sync::Arc::new(sc);
    let mut lex = Lexer::new(source);
    lex.xquery = true;
    lex.xpath31 = statics.is_xpath31();
    lex.xml11 = statics.is_xml11();
    let mut p = Parser {
        lex,
        tokens: Vec::new(),
        pos: 0,
        lex_err: None,
        open_records: false,
        nesting: statics.max_nesting(),
        xq: Some(Box::new(State {
            sc: sc.clone(),
            function_ns: FN_NS.into(),
            outer: alloc::sync::Arc::default(),
            preserve_space: false,
            preserve: true,
            inherit: true,
            empty_greatest: false,
            lenient: false,
            fixed_default_ns: false,
        })),
    };
    p.fill();
    let mut m = Module {
        uri: None,
        statics: sc,
        functions: Vec::new(),
        variables: Vec::new(),
        types: Vec::new(),
        records: Vec::new(),
        context_item: None,
        imports: Vec::new(),
        schemas: Vec::new(),
        output: Output::default(),
        body: None,
    };
    p.version()?;
    let mut seen = Seen::default();
    if p.is_kw("module") && p.at_kw(1, "namespace") {
        p.advance(2);
        let prefix = p.ncname()?;
        p.expect(&TokenKind::Eq, "'='")?;
        let uri = p.uri_literal()?;
        if uri.is_empty() {
            return Err(error(
                ErrorCode::Xqst0088,
                "a module needs a target namespace",
            ));
        }
        p.expect(&TokenKind::Semicolon, "';'")?;
        p.declare_prefix(&prefix, &uri, &mut seen)?;
        m.uri = Some(uri);
    }
    p.prolog(&mut m, &mut seen)?;
    if m.uri.is_none() {
        m.body = Some(p.parse_expr()?);
    }
    if !p.is_eof() {
        return Err(p.err("unexpected input after the module"));
    }
    m.statics = p.state().sc.clone();
    Ok(m)
}

impl Parser<'_> {
    fn at_kw(&self, n: usize, kw: &str) -> bool {
        matches!(self.peek_at(n), Some(TokenKind::Name(k))
            if k.as_ref() == kw)
    }

    fn ncname(&mut self) -> Result<Box<str>> {
        match self.bump().map(|t| t.kind) {
            Some(TokenKind::Name(n)) => Ok(n),
            _ => Err(self.err("expected a name")),
        }
    }

    /// A URI literal, with its whitespace normalized.
    fn uri_literal(&mut self) -> Result<Box<str>> {
        let raw = self.string_literal()?;
        let words: Vec<_> = raw
            .split([' ', '\t', '\r', '\n'])
            .filter(|w| !w.is_empty())
            .collect();
        Ok(words.join(" ").into())
    }

    fn version(&mut self) -> Result<()> {
        if !self.is_kw("xquery")
            || !(self.at_kw(1, "version") || self.at_kw(1, "encoding"))
        {
            return Ok(());
        }
        self.advance(1);
        if self.eat_kw("version") {
            let v = self.string_literal()?;
            if !matches!(v.as_ref(), "1.0" | "3.0" | "3.1" | "4.0") {
                return Err(error(
                    ErrorCode::Xqst0031,
                    "unsupported XQuery version",
                ));
            }
        }
        if self.eat_kw("encoding") {
            let name = self.string_literal()?;
            let valid = name.starts_with(|c: char| c.is_ascii_alphabetic())
                && name.chars().all(|c| {
                    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')
                });
            if !valid {
                return Err(error(
                    ErrorCode::Xqst0087,
                    "invalid encoding name",
                ));
            }
        }
        self.expect(&TokenKind::Semicolon, "';'").map(drop)
    }

    fn sc(&mut self) -> &mut StaticContext {
        alloc::sync::Arc::make_mut(&mut self.state().sc)
    }

    fn declare_prefix(
        &mut self,
        prefix: &str,
        uri: &str,
        seen: &mut Seen,
    ) -> Result<()> {
        check_binding(prefix, uri)?;
        if prefix == "xml" {
            return Err(error(ErrorCode::Xqst0070, "xml is reserved"));
        }
        if seen.prefixes.iter().any(|p| p.as_ref() == prefix) {
            return Err(error(
                ErrorCode::Xqst0033,
                "a prefix is declared twice",
            ));
        }
        seen.prefixes.push(prefix.into());
        if uri.is_empty() {
            self.sc().unbind_namespace(prefix);
        } else {
            self.sc().bind_namespace(prefix, uri);
        }
        Ok(())
    }

    fn prolog(&mut self, m: &mut Module, seen: &mut Seen) -> Result<()> {
        // Set once a declaration of the second part has been seen.
        let mut second = false;
        loop {
            let first = if self.is_kw("import")
                && (self.at_kw(1, "module") || self.at_kw(1, "schema"))
            {
                self.advance(1);
                self.import(m, seen)?;
                true
            } else if self.is_kw("declare")
                && match self.peek_at(1) {
                    Some(TokenKind::Percent) => true,
                    // Else `declare` is an element name.
                    Some(TokenKind::Name(n)) => {
                        DECLARATIONS.contains(&n.as_ref())
                    }
                    _ => false,
                }
            {
                self.advance(1);
                self.declaration(m, seen)?
            } else {
                return Ok(());
            };
            if first && second {
                return Err(self.err("this declaration comes too late"));
            }
            second |= !first;
            self.expect(&TokenKind::Semicolon, "';'")?;
        }
    }

    fn import(&mut self, m: &mut Module, seen: &mut Seen) -> Result<()> {
        let schema = self.is_kw("schema");
        self.advance(1);
        let mut prefix = None;
        let mut default_elem = false;
        if self.eat_kw("namespace") {
            prefix = Some(self.ncname()?);
            self.expect(&TokenKind::Eq, "'='")?;
        } else if schema
            && (self.is_kw("default")
                || (self.is_kw("fixed") && self.at_kw(1, "default")))
        {
            self.eat_kw("fixed");
            self.advance(1);
            self.expect_kw("element")?;
            self.expect_kw("namespace")?;
            default_elem = true;
        }
        let uri = self.uri_literal()?;
        let mut hints = Vec::new();
        if self.eat_kw("at") {
            loop {
                hints.push(self.uri_literal()?);
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
        }
        if schema {
            if prefix.is_some() && uri.is_empty() {
                return Err(error(
                    ErrorCode::Xqst0057,
                    "a prefix needs a namespace",
                ));
            }
            if seen.schemas.contains(&uri) {
                return Err(error(
                    ErrorCode::Xqst0058,
                    "a schema is imported twice",
                ));
            }
            if let Some(p) = prefix {
                self.declare_prefix(&p, &uri, seen)?;
            } else if default_elem {
                seen.once(ErrorCode::Xqst0066)?;
                self.sc().set_default_element_namespace(&uri);
            }
            seen.schemas.push(uri.clone());
            #[cfg(not(feature = "xml"))]
            return Err(error(
                ErrorCode::Xqst0009,
                "schema import requires feature xml",
            ));
            #[cfg(feature = "xml")]
            {
                m.schemas.push(Import { uri, hints });
                return Ok(());
            }
        }
        if uri.is_empty() {
            return Err(error(
                ErrorCode::Xqst0088,
                "a module import needs a namespace",
            ));
        }
        if m.imports.iter().any(|i| i.uri == uri) {
            return Err(error(
                ErrorCode::Xqst0047,
                "a namespace is imported twice",
            ));
        }
        if let Some(p) = prefix {
            // A module may import its own namespace.
            let own = m.uri.as_deref() == Some(&uri)
                && self.state().sc.namespace_uri(&p) == Some(&uri);
            if !own {
                self.declare_prefix(&p, &uri, seen)?;
            }
        }
        m.imports.push(Import { uri, hints });
        Ok(())
    }

    /// Parses what follows `declare`. Returns true for a declaration
    /// of the prolog's first part.
    fn declaration(
        &mut self,
        m: &mut Module,
        seen: &mut Seen,
    ) -> Result<bool> {
        if self.peek_kind() == Some(&TokenKind::Percent) {
            let names = self.parse_annotations()?;
            let named = |n: &str| {
                names
                    .iter()
                    .filter(|(a, _)| a.as_name().is(ANNOTATIONS, n))
                    .count()
            };
            let private = named("private") > 0;
            let twice = named("private") + named("public") > 1;
            if named("fixed") > 0 {
                return Err(error(
                    ErrorCode::Xqst0045,
                    "%fixed is only allowed on record fields",
                ));
            }
            if self.eat_kw("function") {
                if twice {
                    return Err(error(
                        ErrorCode::Xqst0106,
                        "conflicting annotations",
                    ));
                }
                self.function(m, private, names)?;
            } else if !self.state().sc.is_xpath31() && self.eat_kw("type") {
                if twice {
                    return Err(error(
                        ErrorCode::Xqst0106,
                        "conflicting annotations",
                    ));
                }
                self.type_decl(m, private)?;
            } else if !self.state().sc.is_xpath31() && self.eat_kw("record") {
                if twice {
                    return Err(error(
                        ErrorCode::Xqst0106,
                        "conflicting annotations",
                    ));
                }
                self.record_decl(m, private)?;
            } else {
                self.expect_kw("variable")?;
                if twice {
                    return Err(error(
                        ErrorCode::Xqst0116,
                        "conflicting annotations",
                    ));
                }
                self.variable(m, private)?;
            }
            return Ok(false);
        }
        let kw = self.ncname()?;
        match kw.as_ref() {
            "function" => self.function(m, false, Vec::new())?,
            "variable" => self.variable(m, false)?,
            "type" if !self.state().sc.is_xpath31() => {
                self.type_decl(m, false)?
            }
            "record" if !self.state().sc.is_xpath31() => {
                self.record_decl(m, false)?
            }
            "option" => self.option(m, seen)?,
            "context" => {
                let sequence = if self.state().sc.is_xpath31() {
                    self.expect_kw("item")?;
                    false
                } else {
                    self.either("value", "item")?
                };
                self.context_item(m, sequence)?;
            }
            _ => {
                self.setter(&kw, seen)?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// One of two keywords; true for the first.
    fn either(&mut self, yes: &str, no: &str) -> Result<bool> {
        if self.eat_kw(yes) {
            return Ok(true);
        }
        self.expect_kw(no)?;
        Ok(false)
    }

    fn setter(&mut self, kw: &str, seen: &mut Seen) -> Result<()> {
        match kw {
            "namespace" => {
                let prefix = self.ncname()?;
                self.expect(&TokenKind::Eq, "'='")?;
                let uri = self.uri_literal()?;
                self.declare_prefix(&prefix, &uri, seen)
            }
            "boundary-space" => {
                let keep = self.either("preserve", "strip")?;
                self.state().preserve_space = keep;
                seen.once(ErrorCode::Xqst0068)
            }
            "construction" => {
                self.either("preserve", "strip")?;
                seen.once(ErrorCode::Xqst0067)
            }
            "ordering" => {
                self.either("ordered", "unordered")?;
                seen.once(ErrorCode::Xqst0065)
            }
            "base-uri" => {
                let uri = self.uri_literal()?;
                seen.once(ErrorCode::Xqst0032)?;
                let base = self.state().sc.base_uri().map(Box::<str>::from);
                let uri =
                    crate::xpath::eval::resolve_ref(&uri, base.as_deref())
                        .unwrap_or_else(|_| uri.into());
                self.sc().set_base_uri(Some(&uri));
                Ok(())
            }
            "copy-namespaces" => {
                let preserve = self.either("preserve", "no-preserve")?;
                self.expect(&TokenKind::Comma, "','")?;
                let inherit = self.either("inherit", "no-inherit")?;
                self.state().preserve = preserve;
                self.state().inherit = inherit;
                seen.once(ErrorCode::Xqst0055)
            }
            "decimal-format" => {
                let q = self.parse_qname()?;
                let q = self.state().resolve(q, NameUse::Plain)?;
                self.decimal_format(Some(owned(&q)), seen)
            }
            "default" | "fixed" => {
                let fixed = kw == "fixed";
                if fixed {
                    if self.state().sc.is_xpath31() {
                        return Err(self.err("fixed requires XQuery 4.0"));
                    }
                    self.expect_kw("default")?;
                }
                let kind = self.ncname()?;
                match kind.as_ref() {
                    "collation" if !fixed => {
                        let uri = self.uri_literal()?;
                        seen.once(ErrorCode::Xqst0038)?;
                        set_collation(self.sc(), &uri).map_err(|_| {
                            error(ErrorCode::Xqst0038, "unsupported collation")
                        })
                    }
                    "order" => {
                        self.expect_kw("empty")?;
                        let greatest = self.either("greatest", "least")?;
                        self.state().empty_greatest = greatest;
                        seen.once(ErrorCode::Xqst0069)
                    }
                    "decimal-format" => self.decimal_format(None, seen),
                    "element" | "function" => {
                        self.expect_kw("namespace")?;
                        let uri = self.uri_literal()?;
                        check_binding("", &uri)?;
                        let key: Box<str> = alloc::format!(":{kind}").into();
                        if seen.prefixes.contains(&key) {
                            return Err(error(
                                ErrorCode::Xqst0066,
                                "a default namespace is declared twice",
                            ));
                        }
                        seen.prefixes.push(key);
                        if kind.as_ref() == "element" {
                            self.sc().set_default_element_namespace(&uri);
                            self.state().fixed_default_ns = fixed;
                        } else {
                            self.state().function_ns = uri;
                        }
                        Ok(())
                    }
                    _ => Err(self.err("unknown default declaration")),
                }
            }
            _ => Err(self.err("unknown declaration")),
        }
    }

    fn decimal_format(
        &mut self,
        name: Option<OwnedName>,
        seen: &mut Seen,
    ) -> Result<()> {
        let mut format = DecimalFormat::new();
        let mut set: Vec<Box<str>> = Vec::new();
        while let Some(TokenKind::Name(_)) = self.peek_kind() {
            let property = self.ncname()?;
            self.expect(&TokenKind::Eq, "'='")?;
            let value = self.string_literal()?;
            if set.contains(&property) {
                return Err(error(
                    ErrorCode::Xqst0114,
                    "a property is given twice",
                ));
            }
            if format.get(&property).is_none() {
                return Err(self.err("unknown decimal format property"));
            }
            if &*property == "minus-sign" && value.chars().count() != 1 {
                return Err(error(
                    ErrorCode::Xqst0097,
                    "invalid property value",
                ));
            }
            format.set(&property, &value).map_err(|_| {
                error(ErrorCode::Xqst0097, "invalid property value")
            })?;
            set.push(property);
        }
        format.validate().map_err(|_| {
            error(ErrorCode::Xqst0098, "properties share a character")
        })?;
        if seen.formats.contains(&name) {
            return Err(error(
                ErrorCode::Xqst0111,
                "a decimal format is declared twice",
            ));
        }
        seen.formats.push(name.clone());
        self.sc().set_decimal_format(name, format);
        Ok(())
    }

    fn option(&mut self, m: &mut Module, seen: &mut Seen) -> Result<()> {
        let q = self.parse_qname()?;
        let name = owned(&self.state().resolve(q, NameUse::Plain)?);
        let value = self.string_literal()?;
        let n = name.as_name();
        if n.uri() != OUTPUT_NS {
            return Ok(());
        }
        if m.uri.is_some() {
            return Err(error(
                ErrorCode::Xqst0108,
                "a library module has no output options",
            ));
        }
        if seen.output.iter().any(|o| o.as_ref() == n.local_name()) {
            return Err(error(
                ErrorCode::Xqst0110,
                "an output option is given twice",
            ));
        }
        seen.output.push(n.local_name().into());
        let sc = self.state().sc.clone();
        m.output.set(n.local_name(), &value, &sc)
    }

    fn check_name(
        &mut self,
        m: &Module,
        name: &OwnedName,
        private: bool,
    ) -> Result<()> {
        let uri = name.as_name().uri();
        if reserved(uri) || uri == ANNOTATIONS {
            return Err(error(
                ErrorCode::Xqst0045,
                "a declaration in a reserved namespace",
            ));
        }
        if !(private && !self.state().sc.is_xpath31())
            && m.uri.as_deref().is_some_and(|target| target != uri)
        {
            return Err(error(
                ErrorCode::Xqst0048,
                "a declaration outside the module's namespace",
            ));
        }
        Ok(())
    }

    fn function(
        &mut self,
        m: &mut Module,
        private: bool,
        annotations: Vec<(OwnedName, Vec<Expr>)>,
    ) -> Result<()> {
        let q = self.parse_qname()?;
        self.check_function_name(&q)?;
        let name = owned(&self.state().resolve(q, NameUse::Function)?);
        self.expect(&TokenKind::LParen, "'('")?;
        let mut params: Params = Vec::new();
        while self.peek_kind() == Some(&TokenKind::Dollar) {
            let name = self.dollar_name()?;
            let ty = self.declared_type()?;
            let default = if !self.state().sc.is_xpath31()
                && self.eat(&TokenKind::ColonEq)
            {
                Some(self.parse_expr_single()?)
            } else {
                None
            };
            if params.iter().any(|p| p.name == name) {
                return Err(error(
                    ErrorCode::Xqst0039,
                    "duplicate function parameter",
                ));
            }
            params.push(Param { name, ty, default });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
            if self.peek_kind() != Some(&TokenKind::Dollar) {
                return Err(self.err("expected a parameter"));
            }
        }
        self.expect(&TokenKind::RParen, "')'")?;
        let ret = self.declared_type()?;
        let body = if self.eat_kw("external") {
            None
        } else {
            Some(self.enclosed()?.unwrap_or(Expr::Sequence(Vec::new())))
        };
        if self.state().sc.is_xpath31() && name.as_name().uri().is_empty() {
            return Err(error(
                ErrorCode::Xqst0060,
                "a function needs a namespace",
            ));
        }
        self.check_name(m, &name, private)?;
        let statics = self.state().sc.clone();
        m.functions.push(Function {
            name,
            params,
            ret,
            body,
            ctor: None,
            annotations,
            private,
            statics,
        });
        Ok(())
    }

    fn declared_type(&mut self) -> Result<Option<SequenceType>> {
        if self.eat_kw("as") {
            return self.parse_sequence_type().map(Some);
        }
        Ok(None)
    }

    /// `:= expr`, `external` or `external := expr`.
    fn initial_value(&mut self) -> Result<(bool, Option<Expr>)> {
        let external = self.eat_kw("external");
        if external && self.peek_kind() != Some(&TokenKind::ColonEq) {
            return Ok((true, None));
        }
        self.expect(&TokenKind::ColonEq, "':='")?;
        Ok((external, Some(self.parse_expr_single()?)))
    }

    fn variable(&mut self, m: &mut Module, private: bool) -> Result<()> {
        let name = self.dollar_name()?;
        self.check_name(m, &name, private)?;
        let ty = self.declared_type()?;
        let (external, value) = self.initial_value()?;
        let statics = self.state().sc.clone();
        m.variables.push(Variable {
            name,
            ty,
            external,
            value,
            private,
            statics,
        });
        Ok(())
    }

    fn type_decl(&mut self, m: &mut Module, private: bool) -> Result<()> {
        let q = self.parse_qname()?;
        let name = owned(&self.state().resolve(q, NameUse::Element)?);
        self.check_name(m, &name, private)?;
        self.expect_kw("as")?;
        let ty = self.parse_item_type()?;
        let statics = self.state().sc.clone();
        m.types.push(TypeDecl { name, ty, private, statics });
        Ok(())
    }

    fn record_decl(&mut self, m: &mut Module, private: bool) -> Result<()> {
        let q = self.parse_qname()?;
        let name = owned(&self.state().resolve(q, NameUse::Element)?);
        self.check_name(m, &name, private)?;
        if let Some(schema) = self.state().sc.schema() {
            let n = name.as_name();
            if schema.type_id(n.uri(), n.local_name()).is_some() {
                return Err(error(
                    ErrorCode::Xqst0146,
                    "record type conflicts with an imported schema type",
                ));
            }
        }
        let base = if self.eat_kw("extends") {
            let bq = self.parse_qname()?;
            Some(owned(&self.state().resolve(bq, NameUse::Element)?))
        } else {
            None
        };
        self.expect(&TokenKind::LParen, "'('")?;
        let mut fields: Vec<RecordFieldDecl> = Vec::new();
        if self.peek_kind() != Some(&TokenKind::RParen) {
            loop {
                let mut fixed = false;
                if self.peek_kind() == Some(&TokenKind::Percent) {
                    let anns = self.parse_annotations()?;
                    for (a, _) in &anns {
                        if a.as_name().is(ANNOTATIONS, "fixed") {
                            fixed = true;
                        } else if a.as_name().is(ANNOTATIONS, "public")
                            || a.as_name().is(ANNOTATIONS, "private")
                        {
                            return Err(error(
                                ErrorCode::Xqst0045,
                                "annotation not allowed on record field",
                            ));
                        }
                    }
                }
                let fname = self.ncname()?;
                if fields.iter().any(|f| f.name == fname) {
                    return Err(error(
                        ErrorCode::Xpst0021,
                        "duplicate record field name",
                    ));
                }
                let ty =
                    self.declared_type()?.unwrap_or(SequenceType::Items {
                        item: crate::xpath::ItemType::AnyItem,
                        occurrence: crate::xpath::Occurrence::ZeroOrMore,
                    });
                let default = if self.eat(&TokenKind::ColonEq) {
                    Some(self.parse_expr_single()?)
                } else {
                    None
                };
                if fixed && default.is_none() {
                    return Err(error(
                        ErrorCode::Xpst0003,
                        "a %fixed field requires a default value",
                    ));
                }
                fields.push(RecordFieldDecl {
                    name: fname,
                    ty,
                    default,
                    fixed,
                });
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
        }
        self.expect(&TokenKind::RParen, "')'")?;
        let mut checks = Vec::new();
        if self.eat_kw("where") {
            checks.push(self.parse_expr_single()?);
        }
        let statics = self.state().sc.clone();
        m.records.push(RecordDecl {
            name,
            base,
            fields,
            checks,
            private,
            statics,
        });
        Ok(())
    }

    fn context_item(&mut self, m: &mut Module, sequence: bool) -> Result<()> {
        let ty = if self.eat_kw("as") {
            if sequence {
                Some(self.parse_sequence_type()?)
            } else {
                let item = self.parse_item_type()?;
                Some(SequenceType::Items {
                    item,
                    occurrence: crate::xpath::Occurrence::One,
                })
            }
        } else {
            None
        };
        let (external, value) = self.initial_value()?;
        if m.context_item.is_some() {
            return Err(error(
                ErrorCode::Xqst0099,
                "the context item is declared twice",
            ));
        }
        if m.uri.is_some() && value.is_some() {
            return Err(error(
                ErrorCode::Xqst0113,
                "a library module cannot set the context item",
            ));
        }
        let statics = self.state().sc.clone();
        m.context_item =
            Some(ContextItem { ty, sequence, external, value, statics });
        Ok(())
    }
}
