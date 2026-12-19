// src/xslt/compile.rs
//
// XSLT 4.0 stylesheet compiler
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Compiles an XSLT 4.0 stylesheet from an [`exi::dom::Document`] into
//! executable [`Instruction`] and [`Template`] trees.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use exi::OwnedName;
use exi::dom::{Document, NodeId};

use crate::xdm::{TreeView, XdmNodeKind};
use crate::xpath::{Expr, StaticContext, parse};
use crate::xslt::avt::ValueTemplate;
use crate::xslt::pattern::Pattern;
use crate::{Error, ErrorCode, Result};

/// The XSLT namespace URI.
pub const XSL_NS: &str = "http://www.w3.org/1999/XSL/Transform";

/// A template mode selector (`#default`, named QName, or `#all`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModeName {
    Default,
    Named(OwnedName),
    All,
}

impl ModeName {
    /// Tests whether a template mode matches an active mode.
    pub(crate) fn matches(&self, active: &ModeName) -> bool {
        match (self, active) {
            (ModeName::All, _) | (_, ModeName::All) => true,
            (ModeName::Default, ModeName::Default) => true,
            (ModeName::Named(a), ModeName::Named(b)) => {
                a.as_name() == b.as_name()
            }
            _ => false,
        }
    }
}

/// A compiled `<xsl:sort>` key.
#[derive(Clone, Debug)]
pub struct SortKey {
    pub select: Expr,
    pub descending: bool,
    pub numeric: bool,
    pub static_ctx: StaticContext,
}

/// A variable or parameter initializer.
#[derive(Clone, Debug)]
pub enum VarValue {
    Select(Expr),
    Body(Vec<Instruction>),
}

/// A compiled `<xsl:param>` or `<xsl:with-param>`.
#[derive(Clone, Debug)]
pub struct ParamDecl {
    pub name: OwnedName,
    pub default: Option<VarValue>,
    pub static_ctx: StaticContext,
}

/// A compiled `<xsl:key>` declaration.
#[derive(Clone, Debug)]
pub struct KeyDecl {
    pub name: OwnedName,
    pub match_pattern: Pattern,
    pub use_expr: Expr,
    pub static_ctx: StaticContext,
}

/// A compiled `<xsl:function>` declaration.
#[derive(Clone, Debug)]
pub struct FunctionDecl {
    pub name: OwnedName,
    pub params: Vec<ParamDecl>,
    pub body: Vec<Instruction>,
    pub static_ctx: StaticContext,
}

/// Grouping criteria for `<xsl:for-each-group>`.
#[derive(Clone, Debug)]
pub enum GroupSpec {
    GroupBy(Expr),
    GroupAdjacent(Expr),
    GroupStartingWith(Pattern),
    GroupEndingWith(Pattern),
}

/// Counting level for `<xsl:number>`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum NumberLevel {
    Single,
    Multiple,
    Any,
}

/// A compiled `<xsl:template>`.
#[derive(Clone, Debug)]
pub struct Template {
    pub match_pattern: Option<Pattern>,
    pub name: Option<OwnedName>,
    pub modes: Vec<ModeName>,
    pub priority: Option<f64>,
    pub order: usize,
    pub params: Vec<ParamDecl>,
    pub body: Vec<Instruction>,
    pub static_ctx: StaticContext,
}

/// A single compiled XSLT instruction.
#[derive(Clone, Debug)]
pub enum Instruction {
    LiteralElement {
        name: OwnedName,
        attrs: Vec<(OwnedName, ValueTemplate)>,
        namespaces: Vec<(Option<Box<str>>, Box<str>)>,
        body: Vec<Instruction>,
        static_ctx: StaticContext,
    },
    LiteralText(Box<str>),
    TextTemplate {
        template: ValueTemplate,
        static_ctx: StaticContext,
    },
    ValueOf {
        select: Option<Expr>,
        body: Vec<Instruction>,
        separator: Option<ValueTemplate>,
        static_ctx: StaticContext,
    },
    ApplyTemplates {
        select: Option<Expr>,
        mode: ModeName,
        sorts: Vec<SortKey>,
        with_params: Vec<ParamDecl>,
        static_ctx: StaticContext,
    },
    CallTemplate {
        name: OwnedName,
        with_params: Vec<ParamDecl>,
        static_ctx: StaticContext,
    },
    ForEach {
        select: Expr,
        sorts: Vec<SortKey>,
        body: Vec<Instruction>,
        static_ctx: StaticContext,
    },
    If {
        test: Expr,
        body: Vec<Instruction>,
        static_ctx: StaticContext,
    },
    Choose {
        when: Vec<(Expr, Vec<Instruction>, StaticContext)>,
        otherwise: Vec<Instruction>,
    },
    Variable {
        name: OwnedName,
        value: VarValue,
        static_ctx: StaticContext,
    },
    Copy {
        body: Vec<Instruction>,
    },
    CopyOf {
        select: Expr,
        static_ctx: StaticContext,
    },
    Element {
        name: ValueTemplate,
        namespace: Option<ValueTemplate>,
        body: Vec<Instruction>,
        static_ctx: StaticContext,
    },
    Attribute {
        name: ValueTemplate,
        namespace: Option<ValueTemplate>,
        select: Option<Expr>,
        body: Vec<Instruction>,
        static_ctx: StaticContext,
    },
    Comment {
        select: Option<Expr>,
        body: Vec<Instruction>,
        static_ctx: StaticContext,
    },
    ProcessingInstruction {
        name: ValueTemplate,
        select: Option<Expr>,
        body: Vec<Instruction>,
        static_ctx: StaticContext,
    },
    Sequence {
        select: Expr,
        static_ctx: StaticContext,
    },
    ForEachGroup {
        select: Expr,
        spec: GroupSpec,
        sorts: Vec<SortKey>,
        body: Vec<Instruction>,
        static_ctx: StaticContext,
    },
    Number {
        value: Option<Expr>,
        count: Option<Pattern>,
        from: Option<Pattern>,
        level: NumberLevel,
        format: ValueTemplate,
        static_ctx: StaticContext,
    },
}

/// A compiled XSLT 4.0 stylesheet ready to run against source
/// [`exi::dom::Document`]s.
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xslt::Stylesheet;
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
///   <xsl:template match="/"><ok/></xsl:template>
/// </xsl:stylesheet>"#;
/// let xsl_doc = Document::parse_xml(&strings, xsl)?;
/// let sheet = Stylesheet::compile(&xsl_doc)?;
/// assert_eq!(sheet.template_count(), 1);
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
#[derive(Clone, Debug)]
pub struct Stylesheet {
    pub(crate) version: Box<str>,
    pub(crate) templates: Vec<Template>,
    pub(crate) keys: Vec<KeyDecl>,
    pub(crate) functions: Vec<FunctionDecl>,
    pub(crate) globals:
        Vec<(OwnedName, Option<VarValue>, bool, StaticContext)>,
}

impl Stylesheet {
    /// Compiles an XSLT stylesheet from a parsed DOM document.
    ///
    /// Returns [`ErrorCode::Xtse0150`] if the root element is not
    /// `xsl:stylesheet` or `xsl:transform`, and
    /// [`ErrorCode::Xtse0010`] if `version` is missing.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::ErrorCode;
    /// use exege::xslt::Stylesheet;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let bad = Document::parse_xml(&strings, br#"<not-xslt/>"#)?;
    /// assert_eq!(Stylesheet::compile(&bad).unwrap_err().code(), ErrorCode::Xtse0150);
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn compile(doc: &Document<'_>) -> Result<Self> {
        let view = TreeView::new(doc);
        let Some(root) = doc.root() else {
            return Err(Error::new(
                ErrorCode::Xtse0150,
                "stylesheet document has no root element",
            ));
        };
        let Some(root_name) = view.node_name(root) else {
            return Err(Error::new(
                ErrorCode::Xtse0150,
                "stylesheet root has no name",
            ));
        };
        if root_name.uri() != XSL_NS
            || !matches!(root_name.local_name(), "stylesheet" | "transform")
        {
            return Err(Error::new(
                ErrorCode::Xtse0150,
                "root element must be xsl:stylesheet or xsl:transform",
            ));
        }
        let version = doc.attribute(root, "version").ok_or_else(|| {
            Error::new(ErrorCode::Xtse0010, "missing version attribute")
        })?;
        let base_state = CompileState {
            expand_text: false,
            excluded_uris: vec![XSL_NS.into()],
            default_xpath_ns: "".into(),
        };
        let root_state = update_state(root, &view, &base_state, true)?;

        let mut templates = Vec::new();
        let mut keys = Vec::new();
        let mut functions = Vec::new();
        let mut globals = Vec::new();
        for child in view.children(root) {
            if view.kind(child) != Some(XdmNodeKind::Element) {
                continue;
            }
            let Some(name) = view.node_name(child) else {
                continue;
            };
            if name.uri() != XSL_NS {
                continue;
            }
            let st = update_state(child, &view, &root_state, true)?;
            let sc = build_static_context(child, &view, &st);
            match name.local_name() {
                "template" => {
                    let order = templates.len();
                    templates.push(compile_template(
                        child, &view, &st, &sc, order,
                    )?);
                }
                "key" => {
                    keys.push(compile_key(child, &view, &sc)?);
                }
                "function" => {
                    functions.push(compile_function(child, &view, &st, &sc)?);
                }
                "variable" => {
                    let (vname, val) = compile_var(child, &view, &st, &sc)?;
                    globals.push((vname, Some(val), false, sc));
                }
                "param" => {
                    let p = compile_param(child, &view, &st, &sc)?;
                    globals.push((p.name, p.default, true, p.static_ctx));
                }
                "output" | "strip-space" | "preserve-space" => {}
                other => {
                    return Err(Error::new(
                        ErrorCode::Xtse0010,
                        format!("unsupported top-level xsl:{other}"),
                    ));
                }
            }
        }
        Ok(Stylesheet {
            version: version.into_boxed_str(),
            templates,
            keys,
            functions,
            globals,
        })
    }

    /// Returns the stylesheet's `version` attribute value.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::Stylesheet;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"/>"#;
    /// let doc = Document::parse_xml(&strings, xsl)?;
    /// assert_eq!(Stylesheet::compile(&doc)?.version(), "4.0");
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Returns the number of compiled templates.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::Stylesheet;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"/>"#;
    /// let doc = Document::parse_xml(&strings, xsl)?;
    /// assert_eq!(Stylesheet::compile(&doc)?.template_count(), 0);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn template_count(&self) -> usize {
        self.templates.len()
    }

    /// Returns the number of compiled `<xsl:key>` declarations.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::Stylesheet;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    ///   <xsl:key name="by-id" match="item" use="@id"/>
    /// </xsl:stylesheet>"#;
    /// let doc = Document::parse_xml(&strings, xsl)?;
    /// assert_eq!(Stylesheet::compile(&doc)?.key_count(), 1);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn key_count(&self) -> usize {
        self.keys.len()
    }

    /// Returns the number of compiled `<xsl:function>` declarations.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::Stylesheet;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform" xmlns:f="urn:f">
    ///   <xsl:function name="f:id"><xsl:param name="x"/><xsl:sequence select="$x"/></xsl:function>
    /// </xsl:stylesheet>"#;
    /// let doc = Document::parse_xml(&strings, xsl)?;
    /// assert_eq!(Stylesheet::compile(&doc)?.function_count(), 1);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn function_count(&self) -> usize {
        self.functions.len()
    }
}

#[derive(Clone)]
struct CompileState {
    expand_text: bool,
    excluded_uris: Vec<Box<str>>,
    default_xpath_ns: Box<str>,
}

fn update_state(
    el: NodeId,
    view: &TreeView<'_, '_>,
    parent: &CompileState,
    is_xsl: bool,
) -> Result<CompileState> {
    let doc = view.document();
    let mut state = parent.clone();

    let expand_attr = if is_xsl {
        doc.attribute(el, "expand-text")
    } else {
        doc.attribute(el, (XSL_NS, "expand-text"))
    };
    if let Some(val) = expand_attr {
        state.expand_text = parse_xsl_bool(&val, "expand-text")?;
    }

    let xpath_ns_attr = if is_xsl {
        doc.attribute(el, "xpath-default-namespace")
    } else {
        doc.attribute(el, (XSL_NS, "xpath-default-namespace"))
    };
    if let Some(uri) = xpath_ns_attr {
        state.default_xpath_ns = uri.into_boxed_str();
    }

    let excl_attr = if is_xsl {
        doc.attribute(el, "exclude-result-prefixes")
    } else {
        doc.attribute(el, (XSL_NS, "exclude-result-prefixes"))
    };
    if let Some(list) = excl_attr {
        for tok in list.split([' ', '\t', '\r', '\n']) {
            if tok.is_empty() {
                continue;
            }
            if tok == "#all" {
                for ns in view.namespace_nodes(el) {
                    if !state
                        .excluded_uris
                        .iter()
                        .any(|u| u.as_ref() == ns.uri())
                    {
                        state.excluded_uris.push(ns.uri().into());
                    }
                }
            } else if tok == "#default" {
                if let Some(uri) = doc.search_ns(el, None) {
                    if !state.excluded_uris.iter().any(|u| u.as_ref() == uri) {
                        state.excluded_uris.push(uri.into());
                    }
                }
            } else if let Some(uri) = doc.search_ns(el, Some(tok)) {
                if !state.excluded_uris.iter().any(|u| u.as_ref() == uri) {
                    state.excluded_uris.push(uri.into());
                }
            }
        }
    }

    Ok(state)
}

fn build_static_context(
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
) -> StaticContext {
    let mut sc = StaticContext::new();
    for ns in view.namespace_nodes(el) {
        if let Some(p) = ns.prefix() {
            sc.bind_namespace(p, ns.uri());
        }
    }
    sc.set_default_element_namespace(&state.default_xpath_ns);
    sc
}

fn parse_xsl_bool(raw: &str, attr: &str) -> Result<bool> {
    match raw.trim_matches([' ', '\t', '\r', '\n']) {
        "yes" | "true" | "1" => Ok(true),
        "no" | "false" | "0" => Ok(false),
        other => Err(Error::new(
            ErrorCode::Xtse0020,
            format!("invalid boolean {other:?} for '{attr}'"),
        )),
    }
}

fn resolve_attr_qname(
    raw: &str,
    el: NodeId,
    view: &TreeView<'_, '_>,
) -> Result<OwnedName> {
    let raw = raw.trim_matches([' ', '\t', '\r', '\n']);
    if let Some((prefix, local)) = raw.split_once(':') {
        let uri =
            view.document().search_ns(el, Some(prefix)).ok_or_else(|| {
                Error::new(
                    ErrorCode::Xpst0081,
                    format!("unbound namespace prefix '{prefix}'"),
                )
            })?;
        Ok(OwnedName::new(uri, local).with_prefix(prefix))
    } else {
        Ok(OwnedName::new("", raw))
    }
}

fn parse_modes(
    raw: Option<String>,
    el: NodeId,
    view: &TreeView<'_, '_>,
) -> Result<Vec<ModeName>> {
    let Some(s) = raw else {
        return Ok(vec![ModeName::Default]);
    };
    let mut out = Vec::new();
    for tok in s.split([' ', '\t', '\r', '\n']) {
        if tok.is_empty() {
            continue;
        }
        match tok {
            "#default" | "#unnamed" => out.push(ModeName::Default),
            "#all" => out.push(ModeName::All),
            q => out.push(ModeName::Named(resolve_attr_qname(q, el, view)?)),
        }
    }
    if out.is_empty() {
        out.push(ModeName::Default);
    }
    Ok(out)
}

fn compile_template(
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
    sc: &StaticContext,
    order: usize,
) -> Result<Template> {
    let doc = view.document();
    let match_pattern = match doc.attribute(el, "match") {
        Some(m) => Some(Pattern::parse(&m)?),
        None => None,
    };
    let name = match doc.attribute(el, "name") {
        Some(n) => Some(resolve_attr_qname(&n, el, view)?),
        None => None,
    };
    if match_pattern.is_none() && name.is_none() {
        return Err(Error::new(
            ErrorCode::Xtse0010,
            "xsl:template requires 'match' or 'name'",
        ));
    }
    let modes = parse_modes(doc.attribute(el, "mode"), el, view)?;
    let priority = match doc.attribute(el, "priority") {
        Some(p) => Some(p.trim().parse::<f64>().map_err(|_| {
            Error::new(ErrorCode::Xtse0020, format!("invalid priority {p:?}"))
        })?),
        None => None,
    };
    let mut params = Vec::new();
    let mut body = Vec::new();
    for child in view.children(el) {
        if view.kind(child) == Some(XdmNodeKind::Element)
            && let Some(cn) = view.node_name(child)
            && cn.uri() == XSL_NS
            && cn.local_name() == "param"
        {
            let pst = update_state(child, view, state, true)?;
            let psc = build_static_context(child, view, &pst);
            params.push(compile_param(child, view, &pst, &psc)?);
            continue;
        }
        if let Some(instr) = compile_node(child, view, state)? {
            body.push(instr);
        }
    }
    Ok(Template {
        match_pattern,
        name,
        modes,
        priority,
        order,
        params,
        body,
        static_ctx: sc.clone(),
    })
}

fn compile_var(
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
    sc: &StaticContext,
) -> Result<(OwnedName, VarValue)> {
    let doc = view.document();
    let raw_name = doc.attribute(el, "name").ok_or_else(|| {
        Error::new(ErrorCode::Xtse0010, "xsl:variable missing 'name'")
    })?;
    let name = resolve_attr_qname(&raw_name, el, view)?;
    let value = match doc.attribute(el, "select") {
        Some(sel) => VarValue::Select(parse(&sel)?),
        None => VarValue::Body(compile_body(el, view, state)?),
    };
    let _ = sc;
    Ok((name, value))
}

fn compile_param(
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
    sc: &StaticContext,
) -> Result<ParamDecl> {
    let doc = view.document();
    let raw_name = doc.attribute(el, "name").ok_or_else(|| {
        Error::new(ErrorCode::Xtse0010, "xsl:param/with-param missing 'name'")
    })?;
    let name = resolve_attr_qname(&raw_name, el, view)?;
    let default = match doc.attribute(el, "select") {
        Some(sel) => Some(VarValue::Select(parse(&sel)?)),
        None => {
            let body = compile_body(el, view, state)?;
            if body.is_empty() { None } else { Some(VarValue::Body(body)) }
        }
    };
    Ok(ParamDecl { name, default, static_ctx: sc.clone() })
}

fn compile_body(
    parent: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
) -> Result<Vec<Instruction>> {
    let mut out = Vec::new();
    for child in view.children(parent) {
        if let Some(instr) = compile_node(child, view, state)? {
            out.push(instr);
        }
    }
    Ok(out)
}

fn compile_node(
    node: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
) -> Result<Option<Instruction>> {
    match view.kind(node) {
        Some(XdmNodeKind::Text) => {
            let text = view.string_value(node);
            if text.bytes().all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
            {
                return Ok(None);
            }
            if state.expand_text {
                Ok(Some(Instruction::TextTemplate {
                    template: ValueTemplate::parse(&text)?,
                    static_ctx: build_static_context(
                        view.parent(node).unwrap_or(node),
                        view,
                        state,
                    ),
                }))
            } else {
                Ok(Some(Instruction::LiteralText(text.into_boxed_str())))
            }
        }
        Some(XdmNodeKind::Element) => {
            let Some(name) = view.node_name(node) else {
                return Ok(None);
            };
            if name.uri() == XSL_NS {
                compile_xsl_instr(node, name.local_name(), view, state)
            } else {
                compile_literal_element(node, name.to_owned(), view, state)
                    .map(Some)
            }
        }
        _ => Ok(None),
    }
}

fn compile_literal_element(
    el: NodeId,
    name: OwnedName,
    view: &TreeView<'_, '_>,
    parent_state: &CompileState,
) -> Result<Instruction> {
    let doc = view.document();
    let state = update_state(el, view, parent_state, false)?;
    let sc = build_static_context(el, view, &state);
    let mut attrs = Vec::new();
    for attr_id in view.attributes(el) {
        let Some(aname) = view.node_name(attr_id) else {
            continue;
        };
        if aname.uri() == XSL_NS {
            continue;
        }
        let val = doc.content(attr_id);
        attrs.push((aname.to_owned(), ValueTemplate::parse(&val)?));
    }
    let namespaces: Vec<(Option<Box<str>>, Box<str>)> = view
        .namespace_nodes(el)
        .into_iter()
        .filter(|ns| {
            ns.prefix() != Some("xml")
                && !state.excluded_uris.iter().any(|u| u.as_ref() == ns.uri())
        })
        .map(|ns| (ns.prefix().map(Into::into), ns.uri().into()))
        .collect();
    let body = compile_body(el, view, &state)?;
    Ok(Instruction::LiteralElement {
        name,
        attrs,
        namespaces,
        body,
        static_ctx: sc,
    })
}

fn compile_xsl_instr(
    el: NodeId,
    local: &str,
    view: &TreeView<'_, '_>,
    parent_state: &CompileState,
) -> Result<Option<Instruction>> {
    let doc = view.document();
    let state = update_state(el, view, parent_state, true)?;
    let sc = build_static_context(el, view, &state);

    let instr = match local {
        "text" => {
            let mut text = String::new();
            for child in view.children(el) {
                if view.kind(child) == Some(XdmNodeKind::Text) {
                    text.push_str(&view.string_value(child));
                }
            }
            if state.expand_text {
                Instruction::TextTemplate {
                    template: ValueTemplate::parse(&text)?,
                    static_ctx: sc,
                }
            } else {
                Instruction::LiteralText(text.into_boxed_str())
            }
        }
        "value-of" => {
            let select =
                doc.attribute(el, "select").map(|s| parse(&s)).transpose()?;
            let separator = doc
                .attribute(el, "separator")
                .map(|s| ValueTemplate::parse(&s))
                .transpose()?;
            let body = if select.is_none() {
                compile_body(el, view, &state)?
            } else {
                Vec::new()
            };
            Instruction::ValueOf { select, body, separator, static_ctx: sc }
        }
        "apply-templates" => {
            let select =
                doc.attribute(el, "select").map(|s| parse(&s)).transpose()?;
            let modes = parse_modes(doc.attribute(el, "mode"), el, view)?;
            let mode = modes.into_iter().next().unwrap_or(ModeName::Default);
            let (sorts, with_params) =
                compile_sorts_and_params(el, view, &state)?;
            Instruction::ApplyTemplates {
                select,
                mode,
                sorts,
                with_params,
                static_ctx: sc,
            }
        }
        "call-template" => {
            let raw_name = doc.attribute(el, "name").ok_or_else(|| {
                Error::new(
                    ErrorCode::Xtse0010,
                    "xsl:call-template missing 'name'",
                )
            })?;
            let name = resolve_attr_qname(&raw_name, el, view)?;
            let (_, with_params) = compile_sorts_and_params(el, view, &state)?;
            Instruction::CallTemplate { name, with_params, static_ctx: sc }
        }
        "for-each" => {
            let raw_sel = doc.attribute(el, "select").ok_or_else(|| {
                Error::new(
                    ErrorCode::Xtse0010,
                    "xsl:for-each missing 'select'",
                )
            })?;
            let select = parse(&raw_sel)?;
            let mut sorts = Vec::new();
            let mut body = Vec::new();
            for child in view.children(el) {
                if view.kind(child) == Some(XdmNodeKind::Element)
                    && let Some(cn) = view.node_name(child)
                    && cn.uri() == XSL_NS
                    && cn.local_name() == "sort"
                {
                    let sst = update_state(child, view, &state, true)?;
                    let ssc = build_static_context(child, view, &sst);
                    sorts.push(compile_sort(child, view, &ssc)?);
                    continue;
                }
                if let Some(i) = compile_node(child, view, &state)? {
                    body.push(i);
                }
            }
            Instruction::ForEach { select, sorts, body, static_ctx: sc }
        }
        "if" => {
            let raw_test = doc.attribute(el, "test").ok_or_else(|| {
                Error::new(ErrorCode::Xtse0010, "xsl:if missing 'test'")
            })?;
            let test = parse(&raw_test)?;
            let body = compile_body(el, view, &state)?;
            Instruction::If { test, body, static_ctx: sc }
        }
        "choose" => {
            let mut when = Vec::new();
            let mut otherwise = Vec::new();
            for child in view.children(el) {
                if view.kind(child) != Some(XdmNodeKind::Element) {
                    continue;
                }
                let Some(cn) = view.node_name(child) else {
                    continue;
                };
                if cn.uri() != XSL_NS {
                    continue;
                }
                let cst = update_state(child, view, &state, true)?;
                let csc = build_static_context(child, view, &cst);
                match cn.local_name() {
                    "when" => {
                        let raw =
                            doc.attribute(child, "test").ok_or_else(|| {
                                Error::new(
                                    ErrorCode::Xtse0010,
                                    "xsl:when missing 'test'",
                                )
                            })?;
                        when.push((
                            parse(&raw)?,
                            compile_body(child, view, &cst)?,
                            csc,
                        ));
                    }
                    "otherwise" => {
                        otherwise = compile_body(child, view, &cst)?;
                    }
                    other => {
                        return Err(Error::new(
                            ErrorCode::Xtse0010,
                            format!(
                                "unexpected xsl:{other} inside xsl:choose"
                            ),
                        ));
                    }
                }
            }
            Instruction::Choose { when, otherwise }
        }
        "variable" => {
            let (name, value) = compile_var(el, view, &state, &sc)?;
            Instruction::Variable { name, value, static_ctx: sc }
        }
        "copy" => Instruction::Copy { body: compile_body(el, view, &state)? },
        "copy-of" => {
            let raw_sel = doc.attribute(el, "select").ok_or_else(|| {
                Error::new(ErrorCode::Xtse0010, "xsl:copy-of missing 'select'")
            })?;
            Instruction::CopyOf { select: parse(&raw_sel)?, static_ctx: sc }
        }
        "element" => {
            let raw_name = doc.attribute(el, "name").ok_or_else(|| {
                Error::new(ErrorCode::Xtse0010, "xsl:element missing 'name'")
            })?;
            let namespace = doc
                .attribute(el, "namespace")
                .map(|s| ValueTemplate::parse(&s))
                .transpose()?;
            Instruction::Element {
                name: ValueTemplate::parse(&raw_name)?,
                namespace,
                body: compile_body(el, view, &state)?,
                static_ctx: sc,
            }
        }
        "attribute" => {
            let raw_name = doc.attribute(el, "name").ok_or_else(|| {
                Error::new(ErrorCode::Xtse0010, "xsl:attribute missing 'name'")
            })?;
            let namespace = doc
                .attribute(el, "namespace")
                .map(|s| ValueTemplate::parse(&s))
                .transpose()?;
            let select =
                doc.attribute(el, "select").map(|s| parse(&s)).transpose()?;
            let body = if select.is_none() {
                compile_body(el, view, &state)?
            } else {
                Vec::new()
            };
            Instruction::Attribute {
                name: ValueTemplate::parse(&raw_name)?,
                namespace,
                select,
                body,
                static_ctx: sc,
            }
        }
        "comment" => {
            let select =
                doc.attribute(el, "select").map(|s| parse(&s)).transpose()?;
            let body = if select.is_none() {
                compile_body(el, view, &state)?
            } else {
                Vec::new()
            };
            Instruction::Comment { select, body, static_ctx: sc }
        }
        "processing-instruction" => {
            let raw_name = doc.attribute(el, "name").ok_or_else(|| {
                Error::new(
                    ErrorCode::Xtse0010,
                    "xsl:processing-instruction missing 'name'",
                )
            })?;
            let select =
                doc.attribute(el, "select").map(|s| parse(&s)).transpose()?;
            let body = if select.is_none() {
                compile_body(el, view, &state)?
            } else {
                Vec::new()
            };
            Instruction::ProcessingInstruction {
                name: ValueTemplate::parse(&raw_name)?,
                select,
                body,
                static_ctx: sc,
            }
        }
        "sequence" => {
            let raw_sel = doc.attribute(el, "select").ok_or_else(|| {
                Error::new(
                    ErrorCode::Xtse0010,
                    "xsl:sequence missing 'select'",
                )
            })?;
            Instruction::Sequence { select: parse(&raw_sel)?, static_ctx: sc }
        }
        "for-each-group" => {
            let raw_sel = doc.attribute(el, "select").ok_or_else(|| {
                Error::new(
                    ErrorCode::Xtse0010,
                    "xsl:for-each-group missing 'select'",
                )
            })?;
            let select = parse(&raw_sel)?;
            let gb = doc.attribute(el, "group-by");
            let ga = doc.attribute(el, "group-adjacent");
            let gs = doc.attribute(el, "group-starting-with");
            let ge = doc.attribute(el, "group-ending-with");
            let count =
                [gb.is_some(), ga.is_some(), gs.is_some(), ge.is_some()]
                    .into_iter()
                    .filter(|b| *b)
                    .count();
            if count != 1 {
                return Err(Error::new(
                    ErrorCode::Xtse0010,
                    "xsl:for-each-group requires exactly one grouping attribute",
                ));
            }
            let spec = if let Some(s) = gb {
                GroupSpec::GroupBy(parse(&s)?)
            } else if let Some(s) = ga {
                GroupSpec::GroupAdjacent(parse(&s)?)
            } else if let Some(s) = gs {
                GroupSpec::GroupStartingWith(Pattern::parse(&s)?)
            } else {
                GroupSpec::GroupEndingWith(Pattern::parse(&ge.unwrap())?)
            };
            let mut sorts = Vec::new();
            let mut body = Vec::new();
            for child in view.children(el) {
                if view.kind(child) == Some(XdmNodeKind::Element)
                    && let Some(cn) = view.node_name(child)
                    && cn.uri() == XSL_NS
                    && cn.local_name() == "sort"
                {
                    let sst = update_state(child, view, &state, true)?;
                    let ssc = build_static_context(child, view, &sst);
                    sorts.push(compile_sort(child, view, &ssc)?);
                    continue;
                }
                if let Some(i) = compile_node(child, view, &state)? {
                    body.push(i);
                }
            }
            Instruction::ForEachGroup {
                select,
                spec,
                sorts,
                body,
                static_ctx: sc,
            }
        }
        "number" => {
            let value =
                doc.attribute(el, "value").map(|s| parse(&s)).transpose()?;
            let count = doc
                .attribute(el, "count")
                .map(|s| Pattern::parse(&s))
                .transpose()?;
            let from = doc
                .attribute(el, "from")
                .map(|s| Pattern::parse(&s))
                .transpose()?;
            let level = match doc.attribute(el, "level").as_deref() {
                None | Some("single") => NumberLevel::Single,
                Some("multiple") => NumberLevel::Multiple,
                Some("any") => NumberLevel::Any,
                Some(other) => {
                    return Err(Error::new(
                        ErrorCode::Xtse0020,
                        format!("invalid xsl:number level {other:?}"),
                    ));
                }
            };
            let fmt_raw =
                doc.attribute(el, "format").unwrap_or_else(|| "1".into());
            Instruction::Number {
                value,
                count,
                from,
                level,
                format: ValueTemplate::parse(&fmt_raw)?,
                static_ctx: sc,
            }
        }
        "fallback" => return Ok(None),
        other => {
            return Err(Error::new(
                ErrorCode::Xtse0010,
                format!("unsupported XSLT instruction xsl:{other}"),
            ));
        }
    };
    Ok(Some(instr))
}

fn compile_sorts_and_params(
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
) -> Result<(Vec<SortKey>, Vec<ParamDecl>)> {
    let mut sorts = Vec::new();
    let mut params = Vec::new();
    for child in view.children(el) {
        if view.kind(child) != Some(XdmNodeKind::Element) {
            continue;
        }
        let Some(cn) = view.node_name(child) else {
            continue;
        };
        if cn.uri() != XSL_NS {
            continue;
        }
        let cst = update_state(child, view, state, true)?;
        let csc = build_static_context(child, view, &cst);
        match cn.local_name() {
            "sort" => sorts.push(compile_sort(child, view, &csc)?),
            "with-param" => {
                params.push(compile_param(child, view, &cst, &csc)?)
            }
            _ => {}
        }
    }
    Ok((sorts, params))
}

fn compile_sort(
    el: NodeId,
    view: &TreeView<'_, '_>,
    sc: &StaticContext,
) -> Result<SortKey> {
    let doc = view.document();
    let select = match doc.attribute(el, "select") {
        Some(s) => parse(&s)?,
        None => Expr::ContextItem,
    };
    let descending = match doc.attribute(el, "order").as_deref() {
        None | Some("ascending") => false,
        Some("descending") => true,
        Some(other) => {
            return Err(Error::new(
                ErrorCode::Xtse0020,
                format!("invalid sort order {other:?}"),
            ));
        }
    };
    let numeric = match doc.attribute(el, "data-type").as_deref() {
        None | Some("text") => false,
        Some("number") => true,
        Some(other) => {
            return Err(Error::new(
                ErrorCode::Xtse0020,
                format!("invalid sort data-type {other:?}"),
            ));
        }
    };
    Ok(SortKey { select, descending, numeric, static_ctx: sc.clone() })
}

fn compile_key(
    el: NodeId,
    view: &TreeView<'_, '_>,
    sc: &StaticContext,
) -> Result<KeyDecl> {
    let doc = view.document();
    let raw_name = doc.attribute(el, "name").ok_or_else(|| {
        Error::new(ErrorCode::Xtse0010, "xsl:key missing 'name'")
    })?;
    let name = resolve_attr_qname(&raw_name, el, view)?;
    let raw_match = doc.attribute(el, "match").ok_or_else(|| {
        Error::new(ErrorCode::Xtse0010, "xsl:key missing 'match'")
    })?;
    let match_pattern = Pattern::parse(&raw_match)?;
    let raw_use = doc.attribute(el, "use").ok_or_else(|| {
        Error::new(ErrorCode::Xtse0010, "xsl:key missing 'use'")
    })?;
    let use_expr = parse(&raw_use)?;
    Ok(KeyDecl { name, match_pattern, use_expr, static_ctx: sc.clone() })
}

fn compile_function(
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
    sc: &StaticContext,
) -> Result<FunctionDecl> {
    let doc = view.document();
    let raw_name = doc.attribute(el, "name").ok_or_else(|| {
        Error::new(ErrorCode::Xtse0740, "xsl:function missing 'name'")
    })?;
    let name = resolve_attr_qname(&raw_name, el, view)?;
    if name.as_name().uri().is_empty() {
        return Err(Error::new(
            ErrorCode::Xtse0740,
            "xsl:function name must be in a namespace",
        ));
    }
    let mut params = Vec::new();
    let mut body = Vec::new();
    for child in view.children(el) {
        if view.kind(child) == Some(XdmNodeKind::Element)
            && let Some(cn) = view.node_name(child)
            && cn.uri() == XSL_NS
            && cn.local_name() == "param"
        {
            let pst = update_state(child, view, state, true)?;
            let psc = build_static_context(child, view, &pst);
            params.push(compile_param(child, view, &pst, &psc)?);
            continue;
        }
        if let Some(instr) = compile_node(child, view, state)? {
            body.push(instr);
        }
    }
    Ok(FunctionDecl { name, params, body, static_ctx: sc.clone() })
}
