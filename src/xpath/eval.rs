// src/xpath/eval.rs
//
// XPath 4.0 evaluator over xdm::DocSet / xdm::TreeView
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Evaluator for the W3C XPath 4.0 draft over [`DocSet`] and
//! [`TreeView`].
//!
//! # Key behaviors
//!
//! - **Namespace matching**: [`NameTest::Name`] resolves to a
//!   [`exi::GlobalName`] via [`TreeView::lookup_name`] and matches
//!   elements and attributes as integers.
//! - **Reverse-axis predicates**: Predicates on reverse axes (`parent`,
//!   `ancestor`, `ancestor-or-self`, `preceding-sibling`, `preceding`)
//!   number `position()` outward from the context node (XPath 4.0
//!   §3.3.2.1).
//! - **Atomization**: Defaults to [`AtomizationMode::Untyped`] so XML
//!   and schema-informed EXI documents evaluate identically; callers
//!   can opt into [`AtomizationMode::Typed`].
//! - **Core F&O 4.0 library**: Built-in functions under `http://www.w3.org/2005/xpath-functions`
//!   and `xs:` constructors under `http://www.w3.org/2001/XMLSchema`.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;

use exi::OwnedName;
use exi::dom::{Document, NodeId};

use crate::xdm::{
    Atomic, AtomizationMode, DecimalValue, DocId, DocSet, Integer, Item, Node,
    Sequence, TreeView, XdmArray, XdmMap, XdmNodeKind,
};
use crate::xpath::ast::{
    Axis, BinaryOp, Expr, LookupKey, NameTest, NodeTest, QNameRef, Step,
    UnaryOp,
};
use crate::xpath::parser::parse;
use crate::{Error, ErrorCode, Result};

const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
const XS_NS: &str = "http://www.w3.org/2001/XMLSchema";
const FN_NS: &str = "http://www.w3.org/2005/xpath-functions";
const MAP_NS: &str = "http://www.w3.org/2005/xpath-functions/map";
const ARRAY_NS: &str = "http://www.w3.org/2005/xpath-functions/array";

/// Hook for host languages (such as XSLT) to supply extra functions
/// like `xsl:function` definitions and `fn:key()`.
///
/// ```
/// use exege::xdm::{Atomic, DocSet, Sequence};
/// use exege::xpath::{parse, DynamicContext, HostFunctions};
/// use exege::Result;
/// use exi::OwnedName;
///
/// struct DoubleFn;
/// impl HostFunctions for DoubleFn {
///     fn call(
///         &self,
///         name: &OwnedName,
///         args: &[Sequence],
///         _ctx: &DynamicContext<'_, '_>,
///     ) -> Option<Result<Sequence>> {
///         if name.as_name().is("urn:ex", "double") && args.len() == 1 {
///             let n = args[0].first()?.as_atomic()?.to_f64().ok()?;
///             return Some(Ok(Sequence::from(Atomic::double(n * 2.0))));
///         }
///         None
///     }
/// }
///
/// let mut ctx = DynamicContext::new(DocSet::new());
/// ctx.bind_namespace("ex", "urn:ex");
/// let seq = parse("ex:double(21)")?.evaluate_with_host(&ctx, &DoubleFn)?;
/// assert_eq!(seq.first().unwrap().as_atomic().unwrap().to_f64()?, 42.0);
/// # Ok::<(), exege::Error>(())
/// ```
pub trait HostFunctions {
    /// Attempts to evaluate `name(args)` in `ctx`. Return `None` to
    /// fall through to [`ErrorCode::Xpst0017`].
    fn call(
        &self,
        name: &OwnedName,
        args: &[Sequence],
        ctx: &DynamicContext<'_, '_>,
    ) -> Option<Result<Sequence>>;
}

/// Static context for namespace resolution during XPath evaluation.
///
/// Pre-binds `xml`, `xs`, and `fn`.
///
/// ```
/// use exege::xpath::{QNameRef, StaticContext};
/// let mut sc = StaticContext::new();
/// sc.bind_namespace("ex", "urn:example");
/// let q = QNameRef::Prefixed { prefix: Some("ex".into()), local: "item".into() };
/// let resolved = sc.resolve_element_name(&q)?;
/// assert!(resolved.as_name().is("urn:example", "item"));
/// # Ok::<(), exege::Error>(())
/// ```
#[derive(Clone, Debug)]
pub struct StaticContext {
    namespaces: Vec<(Box<str>, Box<str>)>,
    default_element_ns: Box<str>,
}

impl Default for StaticContext {
    fn default() -> Self {
        StaticContext::new()
    }
}

impl StaticContext {
    /// Creates a static context with `xml`, `xs`, and `fn` bound.
    ///
    /// ```
    /// use exege::xpath::StaticContext;
    /// let sc = StaticContext::new();
    /// assert_eq!(sc.namespace_uri("fn"), Some("http://www.w3.org/2005/xpath-functions"));
    /// ```
    pub fn new() -> Self {
        StaticContext {
            namespaces: vec![
                ("xml".into(), XML_NS.into()),
                ("xs".into(), XS_NS.into()),
                ("fn".into(), FN_NS.into()),
                ("map".into(), MAP_NS.into()),
                ("array".into(), ARRAY_NS.into()),
            ],
            default_element_ns: "".into(),
        }
    }

    /// Binds a namespace `prefix` to `uri` (replacing any prior
    /// binding for `prefix`).
    ///
    /// ```
    /// use exege::xpath::StaticContext;
    /// let mut sc = StaticContext::new();
    /// sc.bind_namespace("p", "urn:p");
    /// assert_eq!(sc.namespace_uri("p"), Some("urn:p"));
    /// ```
    pub fn bind_namespace(&mut self, prefix: &str, uri: &str) {
        if let Some((_, slot)) =
            self.namespaces.iter_mut().find(|(p, _)| p.as_ref() == prefix)
        {
            *slot = uri.into();
        } else {
            self.namespaces.push((prefix.into(), uri.into()));
        }
    }

    /// Returns the URI bound to `prefix`, if any.
    ///
    /// ```
    /// use exege::xpath::StaticContext;
    /// let sc = StaticContext::new();
    /// assert_eq!(sc.namespace_uri("xs"), Some("http://www.w3.org/2001/XMLSchema"));
    /// assert_eq!(sc.namespace_uri("nope"), None);
    /// ```
    pub fn namespace_uri(&self, prefix: &str) -> Option<&str> {
        self.namespaces
            .iter()
            .find(|(p, _)| p.as_ref() == prefix)
            .map(|(_, u)| u.as_ref())
    }

    /// Sets the default element namespace for unprefixed element tests.
    ///
    /// ```
    /// use exege::xpath::{QNameRef, StaticContext};
    /// let mut sc = StaticContext::new();
    /// sc.set_default_element_namespace("urn:default");
    /// let name = sc.resolve_element_name(&QNameRef::unprefixed("p"))?;
    /// assert!(name.as_name().is("urn:default", "p"));
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn set_default_element_namespace(&mut self, uri: &str) {
        self.default_element_ns = uri.into();
    }

    /// Resolves an element QName using the default element namespace.
    ///
    /// ```
    /// use exege::xpath::{QNameRef, StaticContext};
    /// let sc = StaticContext::new();
    /// let n = sc.resolve_element_name(&QNameRef::unprefixed("div"))?;
    /// assert!(n.as_name().is("", "div"));
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn resolve_element_name(&self, q: &QNameRef) -> Result<OwnedName> {
        self.resolve_qname(q, &self.default_element_ns)
    }

    /// Resolves an attribute QName (unprefixed attributes are in no
    /// namespace).
    ///
    /// ```
    /// use exege::xpath::{QNameRef, StaticContext};
    /// let mut sc = StaticContext::new();
    /// sc.set_default_element_namespace("urn:default");
    /// let n = sc.resolve_attr_name(&QNameRef::unprefixed("id"))?;
    /// assert!(n.as_name().is("", "id"));
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn resolve_attr_name(&self, q: &QNameRef) -> Result<OwnedName> {
        self.resolve_qname(q, "")
    }

    /// Resolves a variable QName (unprefixed variables are in no
    /// namespace).
    ///
    /// ```
    /// use exege::xpath::{QNameRef, StaticContext};
    /// let sc = StaticContext::new();
    /// let n = sc.resolve_var_name(&QNameRef::unprefixed("x"))?;
    /// assert!(n.as_name().is("", "x"));
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn resolve_var_name(&self, q: &QNameRef) -> Result<OwnedName> {
        self.resolve_qname(q, "")
    }

    /// Resolves a function QName (unprefixed functions live in `fn:`).
    ///
    /// ```
    /// use exege::xpath::{QNameRef, StaticContext};
    /// let sc = StaticContext::new();
    /// let n = sc.resolve_function_name(&QNameRef::unprefixed("count"))?;
    /// assert!(n.as_name().is("http://www.w3.org/2005/xpath-functions", "count"));
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn resolve_function_name(&self, q: &QNameRef) -> Result<OwnedName> {
        self.resolve_qname(q, FN_NS)
    }

    fn resolve_qname(
        &self,
        q: &QNameRef,
        default_uri: &str,
    ) -> Result<OwnedName> {
        match q {
            QNameRef::Braced { uri, local } => Ok(OwnedName::new(uri, local)),
            QNameRef::Prefixed { prefix: None, local } => {
                Ok(OwnedName::new(default_uri, local))
            }
            QNameRef::Prefixed { prefix: Some(p), local } => {
                let uri = self.namespace_uri(p).ok_or_else(|| {
                    Error::new(
                        ErrorCode::Xpst0081,
                        format!("unbound prefix '{p}'"),
                    )
                })?;
                Ok(OwnedName::new(uri, local))
            }
        }
    }
}

/// Dynamic evaluation context for XPath 4.0 expressions.
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xpath::{parse, DynamicContext};
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let doc = Document::parse_xml(&strings, br#"<a x="10"><b/></a>"#)?;
/// let ctx = DynamicContext::from_doc(&doc);
/// let seq = parse("/a/@x + 5")?.evaluate(&ctx)?;
/// assert_eq!(seq.first().unwrap().as_atomic().unwrap().to_xpath_string(), "15");
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
#[derive(Clone)]
pub struct DynamicContext<'d, 'g> {
    docs: DocSet<'d, 'g>,
    context_item: Option<Item>,
    current_item: Option<Item>,
    current_group: Option<Sequence>,
    current_grouping_key: Option<Atomic>,
    position: usize,
    size: usize,
    vars: Vec<(OwnedName, Sequence)>,
    static_ctx: StaticContext,
    atomization: AtomizationMode,
}

impl<'d, 'g> DynamicContext<'d, 'g> {
    /// Creates an empty context backed by `docs` with no context item.
    ///
    /// ```
    /// use exege::xdm::DocSet;
    /// use exege::xpath::DynamicContext;
    /// let ctx = DynamicContext::new(DocSet::new());
    /// assert!(ctx.context_item().is_none());
    /// ```
    pub fn new(docs: DocSet<'d, 'g>) -> Self {
        DynamicContext {
            docs,
            context_item: None,
            current_item: None,
            current_group: None,
            current_grouping_key: None,
            position: 0,
            size: 0,
            vars: Vec::new(),
            static_ctx: StaticContext::new(),
            atomization: AtomizationMode::Untyped,
        }
    }

    /// Creates a context focused on `doc`'s document node.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xpath::DynamicContext;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let doc = Document::new(&strings);
    /// let ctx = DynamicContext::from_doc(&doc);
    /// assert!(ctx.context_item().is_some());
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn from_doc(doc: &'d Document<'g>) -> Self {
        let mut docs = DocSet::new();
        let id = docs.add(doc);
        let root_doc = Node::dom(id, doc.document_node());
        DynamicContext {
            docs,
            context_item: Some(Item::Node(root_doc.clone())),
            current_item: Some(Item::Node(root_doc)),
            current_group: None,
            current_grouping_key: None,
            position: 1,
            size: 1,
            vars: Vec::new(),
            static_ctx: StaticContext::new(),
            atomization: AtomizationMode::Untyped,
        }
    }

    /// Sets the XSLT `current()` item.
    ///
    /// ```
    /// use exege::xdm::{Atomic, DocSet};
    /// use exege::xpath::{parse, DynamicContext};
    /// let ctx = DynamicContext::new(DocSet::new())
    ///     .with_current_item(Atomic::integer(5).into());
    /// assert_eq!(
    ///     parse("current()")?.evaluate(&ctx)?.first().unwrap().as_atomic(),
    ///     Some(&Atomic::integer(5))
    /// );
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn with_current_item(mut self, item: Item) -> Self {
        self.current_item = Some(item);
        self
    }

    /// Sets the XSLT `current-group()` and `current-grouping-key()`.
    ///
    /// ```
    /// use exege::xdm::{Atomic, DocSet, Sequence};
    /// use exege::xpath::{parse, DynamicContext};
    /// let ctx = DynamicContext::new(DocSet::new()).with_current_group(
    ///     Sequence::from(Atomic::integer(1)),
    ///     Some(Atomic::string("g")),
    /// );
    /// assert_eq!(
    ///     parse("current-grouping-key()")?.evaluate(&ctx)?.first().unwrap().as_atomic(),
    ///     Some(&Atomic::string("g"))
    /// );
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn with_current_group(
        mut self,
        group: Sequence,
        key: Option<Atomic>,
    ) -> Self {
        self.current_group = Some(group);
        self.current_grouping_key = key;
        self
    }

    /// Sets the context item (with position 1 and size 1).
    ///
    /// ```
    /// use exege::xdm::{Atomic, DocSet};
    /// use exege::xpath::{parse, DynamicContext};
    /// let ctx = DynamicContext::new(DocSet::new())
    ///     .with_context_item(Atomic::integer(7).into());
    /// assert_eq!(
    ///     parse(". * 2")?.evaluate(&ctx)?.first().unwrap().as_atomic(),
    ///     Some(&Atomic::integer(14))
    /// );
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn with_context_item(mut self, item: Item) -> Self {
        self.context_item = Some(item);
        self.position = 1;
        self.size = 1;
        self
    }

    /// Sets the [`AtomizationMode`].
    ///
    /// ```
    /// use exege::xdm::{AtomizationMode, DocSet};
    /// use exege::xpath::DynamicContext;
    /// let ctx = DynamicContext::new(DocSet::new())
    ///     .with_atomization(AtomizationMode::Typed);
    /// assert_eq!(ctx.atomization(), AtomizationMode::Typed);
    /// ```
    pub fn with_atomization(mut self, mode: AtomizationMode) -> Self {
        self.atomization = mode;
        self
    }

    /// Replaces the [`StaticContext`].
    ///
    /// ```
    /// use exege::xdm::DocSet;
    /// use exege::xpath::{DynamicContext, StaticContext};
    /// let mut sc = StaticContext::new();
    /// sc.bind_namespace("p", "urn:p");
    /// let ctx = DynamicContext::new(DocSet::new()).with_static(sc);
    /// assert_eq!(ctx.static_context().namespace_uri("p"), Some("urn:p"));
    /// ```
    pub fn with_static(mut self, static_ctx: StaticContext) -> Self {
        self.static_ctx = static_ctx;
        self
    }

    /// Binds a namespace prefix on this context's [`StaticContext`].
    ///
    /// ```
    /// use exege::xdm::DocSet;
    /// use exege::xpath::DynamicContext;
    /// let mut ctx = DynamicContext::new(DocSet::new());
    /// ctx.bind_namespace("svg", "http://www.w3.org/2000/svg");
    /// assert_eq!(ctx.static_context().namespace_uri("svg"), Some("http://www.w3.org/2000/svg"));
    /// ```
    pub fn bind_namespace(&mut self, prefix: &str, uri: &str) {
        self.static_ctx.bind_namespace(prefix, uri);
    }

    /// Binds a variable name to a [`Sequence`].
    ///
    /// ```
    /// use exege::xdm::{Atomic, DocSet, Sequence};
    /// use exege::xpath::{parse, DynamicContext};
    /// let mut ctx = DynamicContext::new(DocSet::new());
    /// ctx.bind_var(exi::OwnedName::new("", "n"), Sequence::from(Atomic::integer(9)));
    /// assert_eq!(
    ///     parse("$n + 1")?.evaluate(&ctx)?.first().unwrap().as_atomic(),
    ///     Some(&Atomic::integer(10))
    /// );
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn bind_var(&mut self, name: OwnedName, value: Sequence) {
        if let Some((_, slot)) =
            self.vars.iter_mut().find(|(k, _)| k.as_name() == name.as_name())
        {
            *slot = value;
        } else {
            self.vars.push((name, value));
        }
    }

    /// Returns the current context item, if any.
    ///
    /// ```
    /// use exege::xdm::DocSet;
    /// use exege::xpath::DynamicContext;
    /// assert!(DynamicContext::new(DocSet::new()).context_item().is_none());
    /// ```
    pub fn context_item(&self) -> Option<&Item> {
        self.context_item.as_ref()
    }

    /// Returns the active [`AtomizationMode`].
    ///
    /// ```
    /// use exege::xdm::{AtomizationMode, DocSet};
    /// use exege::xpath::DynamicContext;
    /// assert_eq!(DynamicContext::new(DocSet::new()).atomization(), AtomizationMode::Untyped);
    /// ```
    pub fn atomization(&self) -> AtomizationMode {
        self.atomization
    }

    /// Returns the [`StaticContext`].
    ///
    /// ```
    /// use exege::xdm::DocSet;
    /// use exege::xpath::DynamicContext;
    /// assert!(DynamicContext::new(DocSet::new()).static_context().namespace_uri("fn").is_some());
    /// ```
    pub fn static_context(&self) -> &StaticContext {
        &self.static_ctx
    }

    #[cfg_attr(not(feature = "xslt"), allow(dead_code))]
    pub(crate) fn clear_vars(&mut self) {
        self.vars.clear();
    }

    pub(crate) fn with_focus(
        &self,
        item: Item,
        position: usize,
        size: usize,
    ) -> Self {
        let mut c = self.clone();
        c.context_item = Some(item);
        c.position = position;
        c.size = size;
        c
    }

    fn lookup_var(&self, name: &OwnedName) -> Result<Sequence> {
        self.vars
            .iter()
            .find(|(k, _)| k.as_name() == name.as_name())
            .map(|(_, v)| v.clone())
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::Xpst0008,
                    format!(
                        "undeclared variable ${}",
                        name.as_name().local_name()
                    ),
                )
            })
    }

    fn require_context_item(&self) -> Result<&Item> {
        self.context_item.as_ref().ok_or_else(|| {
            Error::new(ErrorCode::Xpdy0002, "context item is absent")
        })
    }

    fn require_context_node(&self) -> Result<&Node> {
        match self.require_context_item()? {
            Item::Node(n) => Ok(n),
            _ => Err(Error::new(
                ErrorCode::Xpty0004,
                "context item is not a node",
            )),
        }
    }

    pub(crate) fn view(&self, doc: DocId) -> Result<TreeView<'d, 'g>> {
        self.docs.get(doc).ok_or_else(|| {
            Error::new(ErrorCode::Xpty0004, "unknown document id")
        })
    }

    pub(crate) fn item_string(&self, item: &Item) -> Result<String> {
        match item {
            Item::Atomic(a) => Ok(a.to_xpath_string()),
            Item::Node(n) => {
                let view = self.view(n.doc_id())?;
                Ok(view.node_string_value(n).unwrap_or_default())
            }
            Item::Map(_) | Item::Array(_) => Err(Error::new(
                ErrorCode::Foty0014,
                "function item has no string value",
            )),
        }
    }

    pub(crate) fn item_f64(&self, item: &Item) -> Result<f64> {
        match item {
            Item::Atomic(a) => a.to_f64(),
            Item::Node(Node::Dom { doc, id }) => {
                self.view(*doc)?.fast_f64(*id)
            }
            Item::Node(Node::Namespace(ns)) => {
                Atomic::untyped(ns.uri()).to_f64()
            }
            Item::Map(_) | Item::Array(_) => Err(Error::new(
                ErrorCode::Foty0013,
                "cannot convert function item to number",
            )),
        }
    }
}

/// Parses and evaluates `expr` against `doc`'s document node.
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xpath::evaluate;
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let doc = Document::parse_xml(&strings, br#"<nums><n>2</n><n>5</n></nums>"#)?;
/// let seq = evaluate("sum(/nums/n)", &doc)?;
/// assert_eq!(seq.first().unwrap().as_atomic().unwrap().to_f64()?, 7.0);
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
pub fn evaluate(expr: &str, doc: &Document<'_>) -> Result<Sequence> {
    let parsed = parse(expr)?;
    parsed.evaluate(&DynamicContext::from_doc(doc))
}

impl Expr {
    /// Evaluates this expression in `ctx`.
    ///
    /// ```
    /// use exege::xdm::{Atomic, DocSet};
    /// use exege::xpath::{parse, DynamicContext};
    /// let ctx = DynamicContext::new(DocSet::new());
    /// let seq = parse("1 + 2 * 3")?.evaluate(&ctx)?;
    /// assert_eq!(seq.first().unwrap().as_atomic(), Some(&Atomic::integer(7)));
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn evaluate(&self, ctx: &DynamicContext<'_, '_>) -> Result<Sequence> {
        eval_expr(self, ctx, None)
    }

    /// Evaluates this expression in `ctx` with host-provided functions.
    ///
    /// ```
    /// use exege::xdm::{Atomic, DocSet, Sequence};
    /// use exege::xpath::{parse, DynamicContext, HostFunctions};
    /// use exege::Result;
    /// use exi::OwnedName;
    ///
    /// struct Answer;
    /// impl HostFunctions for Answer {
    ///     fn call(
    ///         &self,
    ///         name: &OwnedName,
    ///         _args: &[Sequence],
    ///         _ctx: &DynamicContext<'_, '_>,
    ///     ) -> Option<Result<Sequence>> {
    ///         if name.as_name().is("urn:h", "answer") {
    ///             return Some(Ok(Sequence::from(Atomic::integer(42))));
    ///         }
    ///         None
    ///     }
    /// }
    ///
    /// let mut ctx = DynamicContext::new(DocSet::new());
    /// ctx.bind_namespace("h", "urn:h");
    /// let seq = parse("h:answer()")?.evaluate_with_host(&ctx, &Answer)?;
    /// assert_eq!(seq.first().unwrap().as_atomic(), Some(&Atomic::integer(42)));
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn evaluate_with_host(
        &self,
        ctx: &DynamicContext<'_, '_>,
        host: &dyn HostFunctions,
    ) -> Result<Sequence> {
        eval_expr(self, ctx, Some(host))
    }
}

fn eval_expr(
    expr: &Expr,
    ctx: &DynamicContext<'_, '_>,
    host: Option<&dyn HostFunctions>,
) -> Result<Sequence> {
    match expr {
        Expr::Literal(a) => Ok(Sequence::from(a.clone())),
        Expr::ContextItem => {
            Ok(Sequence::from(ctx.require_context_item()?.clone()))
        }
        Expr::Root => {
            let node = ctx.require_context_node()?;
            let view = ctx.view(node.doc_id())?;
            Ok(Sequence::from(Node::dom(node.doc_id(), view.document_node())))
        }
        Expr::VarRef(q) => {
            let name = ctx.static_ctx.resolve_var_name(q)?;
            ctx.lookup_var(&name)
        }
        Expr::Sequence(items) => {
            let mut out = Sequence::empty();
            for item in items {
                out = out.concat(eval_expr(item, ctx, host)?);
            }
            Ok(out)
        }
        Expr::MapConstructor(entries) => {
            let mut m = XdmMap::new();
            for (k_expr, v_expr) in entries {
                let k_seq = eval_expr(k_expr, ctx, host)?;
                let key = single_atomic(&k_seq, ctx)?;
                let val = eval_expr(v_expr, ctx, host)?;
                m.insert(key, val);
            }
            Ok(Sequence::from(Item::from(m)))
        }
        Expr::ArrayConstructor { square, items } => {
            let members = if *square {
                let mut v = Vec::with_capacity(items.len());
                for item in items {
                    v.push(eval_expr(item, ctx, host)?);
                }
                v
            } else if items.is_empty() {
                Vec::new()
            } else {
                eval_expr(&items[0], ctx, host)?
                    .into_iter()
                    .map(Sequence::one)
                    .collect()
            };
            Ok(Sequence::from(Item::from(XdmArray::from_members(members))))
        }
        Expr::Lookup { base, key } => {
            let seq = eval_expr(base, ctx, host)?;
            eval_lookup(&seq, key, ctx, host)
        }
        Expr::UnaryLookup(key) => {
            let item = ctx.require_context_item()?.clone();
            eval_lookup(&Sequence::one(item), key, ctx, host)
        }
        Expr::Unary { op, expr } => {
            let seq = eval_expr(expr, ctx, host)?;
            if seq.is_empty() {
                return Ok(Sequence::empty());
            }
            let atom = single_atomic(&seq, ctx)?;
            if let Atomic::Integer(Integer::Small(i)) = atom {
                let res = match op {
                    UnaryOp::Plus => Some(i),
                    UnaryOp::Minus => i.checked_neg(),
                };
                if let Some(v) = res {
                    return Ok(Sequence::from(Atomic::integer(v)));
                }
            }
            let f = atom.to_f64()?;
            let v = match op {
                UnaryOp::Plus => f,
                UnaryOp::Minus => -f,
            };
            Ok(Sequence::from(Atomic::double(v)))
        }
        Expr::Binary { op, left, right } => {
            eval_binary(*op, left, right, ctx, host)
        }
        Expr::Step(step) => eval_step(step, ctx, host),
        Expr::Path { base, step } => eval_path(base, step, ctx, host),
        Expr::Filter { base, predicates } => {
            let seq = eval_expr(base, ctx, host)?;
            apply_predicates(seq, predicates, false, ctx, host)
        }
        Expr::If { cond, then_branch, else_branch } => {
            if eval_expr(cond, ctx, host)?.effective_boolean_value()? {
                eval_expr(then_branch, ctx, host)
            } else {
                eval_expr(else_branch, ctx, host)
            }
        }
        Expr::Let { bindings, body } => {
            let mut inner = ctx.clone();
            for (name, val_expr) in bindings {
                let val = eval_expr(val_expr, &inner, host)?;
                let qn = inner.static_ctx.resolve_var_name(name)?;
                inner.bind_var(qn, val);
            }
            eval_expr(body, &inner, host)
        }
        Expr::For { bindings, body } => eval_for(bindings, body, ctx, host),
        Expr::Quantified { every, bindings, satisfies } => {
            let res = eval_quantified(*every, bindings, satisfies, ctx, host)?;
            Ok(Sequence::from(Atomic::boolean(res)))
        }
        Expr::FunctionCall { name, args } => eval_call(name, args, ctx, host),
        Expr::Arrow { base, name, args } => {
            let mut all_args = Vec::with_capacity(args.len() + 1);
            all_args.push(base.as_ref().clone());
            all_args.extend(args.iter().cloned());
            eval_call(name, &all_args, ctx, host)
        }
    }
}

fn eval_lookup(
    seq: &Sequence,
    key: &LookupKey,
    ctx: &DynamicContext<'_, '_>,
    host: Option<&dyn HostFunctions>,
) -> Result<Sequence> {
    let mut out = Sequence::empty();
    for item in seq.iter() {
        match item {
            Item::Map(m) => match key {
                LookupKey::Name(n) => {
                    if let Some(v) = m.get(&Atomic::string(n)) {
                        out = out.concat(v.clone());
                    }
                }
                LookupKey::Integer(i) => {
                    if let Some(v) = m.get(&Atomic::integer(*i)) {
                        out = out.concat(v.clone());
                    }
                }
                LookupKey::Wildcard => {
                    for (_, v) in m.entries() {
                        out = out.concat(v.clone());
                    }
                }
                LookupKey::Expr(e) => {
                    let ks = eval_expr(e, ctx, host)?;
                    for a in ctx.docs.atomize_sequence(&ks, ctx.atomization)? {
                        if let Some(v) = m.get(&a) {
                            out = out.concat(v.clone());
                        }
                    }
                }
            },
            Item::Array(arr) => match key {
                LookupKey::Integer(i) => {
                    out = out.concat(array_get_1based(arr, *i)?);
                }
                LookupKey::Wildcard => {
                    for mem in arr.members() {
                        out = out.concat(mem.clone());
                    }
                }
                LookupKey::Expr(e) => {
                    let ks = eval_expr(e, ctx, host)?;
                    for a in ctx.docs.atomize_sequence(&ks, ctx.atomization)? {
                        let idx = a.to_f64()? as i64;
                        out = out.concat(array_get_1based(arr, idx)?);
                    }
                }
                LookupKey::Name(_) => {
                    return Err(Error::new(
                        ErrorCode::Xpty0004,
                        "cannot look up NCName key in an array",
                    ));
                }
            },
            _ => {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    "lookup '?' requires a map or array",
                ));
            }
        }
    }
    Ok(out)
}

fn array_get_1based(arr: &XdmArray, index: i64) -> Result<Sequence> {
    if index < 1 || (index as usize) > arr.len() {
        return Err(Error::new(
            ErrorCode::Foay0001,
            format!("array index {index} out of bounds (size {})", arr.len()),
        ));
    }
    Ok(arr.get((index - 1) as usize).cloned().unwrap_or_default())
}

fn eval_for(
    bindings: &[(QNameRef, Expr)],
    body: &Expr,
    ctx: &DynamicContext<'_, '_>,
    host: Option<&dyn HostFunctions>,
) -> Result<Sequence> {
    if bindings.is_empty() {
        return eval_expr(body, ctx, host);
    }
    let (name, seq_expr) = &bindings[0];
    let qn = ctx.static_ctx.resolve_var_name(name)?;
    let values = eval_expr(seq_expr, ctx, host)?;
    let mut out = Sequence::empty();
    for item in values.iter() {
        let mut inner = ctx.clone();
        inner.bind_var(qn.clone(), Sequence::from(item.clone()));
        out = out.concat(eval_for(&bindings[1..], body, &inner, host)?);
    }
    Ok(out)
}

fn eval_quantified(
    every: bool,
    bindings: &[(QNameRef, Expr)],
    satisfies: &Expr,
    ctx: &DynamicContext<'_, '_>,
    host: Option<&dyn HostFunctions>,
) -> Result<bool> {
    if bindings.is_empty() {
        return eval_expr(satisfies, ctx, host)?.effective_boolean_value();
    }
    let (name, seq_expr) = &bindings[0];
    let qn = ctx.static_ctx.resolve_var_name(name)?;
    let values = eval_expr(seq_expr, ctx, host)?;
    for item in values.iter() {
        let mut inner = ctx.clone();
        inner.bind_var(qn.clone(), Sequence::from(item.clone()));
        let ok =
            eval_quantified(every, &bindings[1..], satisfies, &inner, host)?;
        if every && !ok {
            return Ok(false);
        }
        if !every && ok {
            return Ok(true);
        }
    }
    Ok(every)
}

fn eval_path(
    base: &Expr,
    step: &Expr,
    ctx: &DynamicContext<'_, '_>,
    host: Option<&dyn HostFunctions>,
) -> Result<Sequence> {
    let base_seq = eval_expr(base, ctx, host)?;
    let len = base_seq.len();
    let mut nodes: Vec<Node> = Vec::new();
    let mut values: Vec<Item> = Vec::new();
    let mut saw_nodes = false;
    let mut saw_values = false;
    for (idx, item) in base_seq.iter().enumerate() {
        if !matches!(item, Item::Node(_)) {
            return Err(Error::new(
                ErrorCode::Xpty0004,
                "path step input contains a non-node item",
            ));
        }
        let sub_ctx = ctx.with_focus(item.clone(), idx + 1, len);
        let res = eval_expr(step, &sub_ctx, host)?;
        for r in res.iter() {
            match r {
                Item::Node(n) => {
                    saw_nodes = true;
                    nodes.push(n.clone());
                }
                other => {
                    saw_values = true;
                    values.push(other.clone());
                }
            }
        }
    }
    if saw_nodes && saw_values {
        return Err(Error::new(
            ErrorCode::Xpty0004,
            "path step cannot mix nodes and atomic values",
        ));
    }
    if saw_nodes {
        sort_and_dedup_nodes(&mut nodes, ctx);
        Ok(nodes.into_iter().map(Item::Node).collect())
    } else {
        Ok(values.into_iter().collect())
    }
}

fn eval_step(
    step: &Step,
    ctx: &DynamicContext<'_, '_>,
    host: Option<&dyn HostFunctions>,
) -> Result<Sequence> {
    let node = ctx.require_context_node()?;
    let view = ctx.view(node.doc_id())?;
    let mut candidates = axis_nodes(step.axis, node, &view);
    if step.axis.is_reverse() {
        candidates.reverse();
    }
    candidates.retain(|n| {
        match_node_test(step.axis, &step.test, n, &view, &ctx.static_ctx)
    });
    let seq: Sequence = candidates.into_iter().map(Item::Node).collect();
    let filtered = apply_predicates(
        seq,
        &step.predicates,
        step.axis.is_reverse(),
        ctx,
        host,
    )?;
    if step.axis.is_reverse() {
        let mut nodes: Vec<Node> = filtered
            .into_iter()
            .filter_map(|i| match i {
                Item::Node(n) => Some(n),
                _ => None,
            })
            .collect();
        sort_and_dedup_nodes(&mut nodes, ctx);
        Ok(nodes.into_iter().map(Item::Node).collect())
    } else {
        Ok(filtered)
    }
}

fn apply_predicates(
    mut seq: Sequence,
    predicates: &[Expr],
    _reverse: bool,
    ctx: &DynamicContext<'_, '_>,
    host: Option<&dyn HostFunctions>,
) -> Result<Sequence> {
    for pred in predicates {
        let size = seq.len();
        let mut out = Sequence::empty();
        for (idx, item) in seq.iter().enumerate() {
            let pos = idx + 1;
            let pctx = ctx.with_focus(item.clone(), pos, size);
            let res = eval_expr(pred, &pctx, host)?;
            let keep = if res.len() == 1
                && let Some(Item::Atomic(a)) = res.first()
                && a.atomic_type().is_numeric()
            {
                a.to_f64()? == (pos as f64)
            } else {
                res.effective_boolean_value()?
            };
            if keep {
                out.push(item.clone());
            }
        }
        seq = out;
    }
    Ok(seq)
}

fn axis_nodes(axis: Axis, node: &Node, view: &TreeView<'_, '_>) -> Vec<Node> {
    let doc_id = view.doc_id();
    let wrap = |ids: Vec<NodeId>| -> Vec<Node> {
        ids.into_iter().map(|id| Node::dom(doc_id, id)).collect()
    };
    match (axis, node) {
        (Axis::SelfAxis, n) => vec![n.clone()],
        (Axis::Parent, Node::Dom { id, .. }) => view
            .parent(*id)
            .map(|p| vec![Node::dom(doc_id, p)])
            .unwrap_or_default(),
        (Axis::Parent, Node::Namespace(ns)) => {
            vec![Node::dom(doc_id, ns.parent())]
        }
        (Axis::Ancestor, Node::Dom { id, .. }) => {
            let mut ids = view.ancestors(*id);
            ids.reverse();
            wrap(ids)
        }
        (Axis::Ancestor, Node::Namespace(ns)) => {
            let mut ids = view.ancestors(ns.parent());
            ids.reverse();
            ids.push(ns.parent());
            wrap(ids)
        }
        (Axis::AncestorOrSelf, n) => {
            let mut out = axis_nodes(Axis::Ancestor, n, view);
            out.push(n.clone());
            out
        }
        (Axis::Child, Node::Dom { id, .. }) => wrap(view.children(*id)),
        (Axis::Descendant, Node::Dom { id, .. }) => {
            wrap(view.descendants(*id))
        }
        (Axis::DescendantOrSelf, n) => {
            let mut out = vec![n.clone()];
            out.extend(axis_nodes(Axis::Descendant, n, view));
            out
        }
        (Axis::Attribute, Node::Dom { id, .. }) => wrap(view.attributes(*id)),
        (Axis::Namespace, Node::Dom { id, .. }) => view
            .namespace_nodes(*id)
            .into_iter()
            .map(|ns| Node::Namespace(Box::new(ns)))
            .collect(),
        (Axis::FollowingSibling, Node::Dom { id, .. }) => {
            wrap(view.following_siblings(*id))
        }
        (Axis::PrecedingSibling, Node::Dom { id, .. }) => {
            wrap(view.preceding_siblings(*id))
        }
        (Axis::Following, Node::Dom { id, .. }) => {
            let mut out = Vec::new();
            let mut cur = Some(*id);
            while let Some(n) = cur {
                if view.kind(n) == Some(XdmNodeKind::Attribute) {
                    break;
                }
                for sib in view.following_siblings(n) {
                    out.push(sib);
                    out.extend(view.descendants(sib));
                }
                cur = view.parent(n);
            }
            wrap(out)
        }
        (Axis::Preceding, Node::Dom { id, .. }) => {
            let mut out = Vec::new();
            let mut cur = Some(*id);
            while let Some(n) = cur {
                if view.kind(n) == Some(XdmNodeKind::Attribute) {
                    break;
                }
                for sib in view.preceding_siblings(n) {
                    out.push(sib);
                    out.extend(view.descendants(sib));
                }
                cur = view.parent(n);
            }
            out.sort_by(|a, b| view.compare_order(*a, *b));
            wrap(out)
        }
        _ => Vec::new(),
    }
}

pub(crate) fn match_node_test(
    axis: Axis,
    test: &NodeTest,
    node: &Node,
    view: &TreeView<'_, '_>,
    sc: &StaticContext,
) -> bool {
    match test {
        NodeTest::AnyNode => true,
        NodeTest::Text => {
            matches!(node, Node::Dom { id, .. } if view.kind(*id) == Some(XdmNodeKind::Text))
        }
        NodeTest::Comment => {
            matches!(node, Node::Dom { id, .. } if view.kind(*id) == Some(XdmNodeKind::Comment))
        }
        NodeTest::NamespaceNode => matches!(node, Node::Namespace(_)),
        NodeTest::ProcessingInstruction(target) => {
            let Node::Dom { id, .. } = node else {
                return false;
            };
            if view.kind(*id) != Some(XdmNodeKind::ProcessingInstruction) {
                return false;
            }
            match target {
                None => true,
                Some(t) => view
                    .node_name(*id)
                    .is_some_and(|n| n.local_name() == t.as_ref()),
            }
        }
        NodeTest::Document(inner) => {
            let Node::Dom { id, .. } = node else {
                return false;
            };
            if view.kind(*id) != Some(XdmNodeKind::Document) {
                return false;
            }
            match inner {
                None => true,
                Some(sub) => view.children(*id).into_iter().any(|c| {
                    view.kind(c) == Some(XdmNodeKind::Element)
                        && match_node_test(
                            Axis::Child,
                            sub,
                            &Node::dom(view.doc_id(), c),
                            view,
                            sc,
                        )
                }),
            }
        }
        NodeTest::Element(name_test) => {
            let Node::Dom { id, .. } = node else {
                return false;
            };
            if view.kind(*id) != Some(XdmNodeKind::Element) {
                return false;
            }
            match name_test {
                None => true,
                Some(nt) => match_name_test(Axis::Child, nt, node, view, sc),
            }
        }
        NodeTest::Attribute(name_test) => {
            let Node::Dom { id, .. } = node else {
                return false;
            };
            if view.kind(*id) != Some(XdmNodeKind::Attribute) {
                return false;
            }
            match name_test {
                None => true,
                Some(nt) => {
                    match_name_test(Axis::Attribute, nt, node, view, sc)
                }
            }
        }
        NodeTest::Name(nt) => {
            let principal_ok = match axis {
                Axis::Attribute => {
                    matches!(node, Node::Dom { id, .. } if view.kind(*id) == Some(XdmNodeKind::Attribute))
                }
                Axis::Namespace => matches!(node, Node::Namespace(_)),
                _ => {
                    matches!(node, Node::Dom { id, .. } if view.kind(*id) == Some(XdmNodeKind::Element))
                }
            };
            principal_ok && match_name_test(axis, nt, node, view, sc)
        }
    }
}

fn match_name_test(
    axis: Axis,
    nt: &NameTest,
    node: &Node,
    view: &TreeView<'_, '_>,
    sc: &StaticContext,
) -> bool {
    if let Node::Namespace(ns) = node {
        let local = ns.prefix().unwrap_or("");
        return match nt {
            NameTest::Wildcard => true,
            NameTest::Name(QNameRef::Prefixed {
                prefix: None,
                local: want,
            }) => local == want.as_ref(),
            _ => false,
        };
    }
    let Node::Dom { id, .. } = node else {
        return false;
    };
    match nt {
        NameTest::Wildcard => true,
        NameTest::Name(q) => {
            let resolved = if axis == Axis::Attribute {
                sc.resolve_attr_name(q)
            } else {
                sc.resolve_element_name(q)
            };
            let Ok(name) = resolved else {
                return false;
            };
            let n = name.as_name();
            let Some(want_gid) = view.lookup_name(n.uri(), n.local_name())
            else {
                return false;
            };
            view.global_name(*id) == Some(want_gid)
        }
        NameTest::PrefixWildcard(prefix) => {
            let Some(uri) = sc.namespace_uri(prefix) else {
                return false;
            };
            view.node_name(*id).is_some_and(|n| n.uri() == uri)
        }
        NameTest::UriWildcard(uri) => {
            view.node_name(*id).is_some_and(|n| n.uri() == uri.as_ref())
        }
        NameTest::LocalWildcard(local) => view
            .node_name(*id)
            .is_some_and(|n| n.local_name() == local.as_ref()),
    }
}

fn sort_and_dedup_nodes(nodes: &mut Vec<Node>, ctx: &DynamicContext<'_, '_>) {
    nodes.sort_by(|a, b| {
        ctx.docs.compare_nodes(a, b).unwrap_or(Ordering::Equal)
    });
    nodes.dedup();
}

fn eval_binary(
    op: BinaryOp,
    left: &Expr,
    right: &Expr,
    ctx: &DynamicContext<'_, '_>,
    host: Option<&dyn HostFunctions>,
) -> Result<Sequence> {
    match op {
        BinaryOp::Or => {
            let l = eval_expr(left, ctx, host)?.effective_boolean_value()?;
            if l {
                return Ok(Sequence::from(Atomic::boolean(true)));
            }
            let r = eval_expr(right, ctx, host)?.effective_boolean_value()?;
            Ok(Sequence::from(Atomic::boolean(r)))
        }
        BinaryOp::And => {
            let l = eval_expr(left, ctx, host)?.effective_boolean_value()?;
            if !l {
                return Ok(Sequence::from(Atomic::boolean(false)));
            }
            let r = eval_expr(right, ctx, host)?.effective_boolean_value()?;
            Ok(Sequence::from(Atomic::boolean(r)))
        }
        BinaryOp::SimpleMap => {
            let lhs = eval_expr(left, ctx, host)?;
            let len = lhs.len();
            let mut out = Sequence::empty();
            for (idx, item) in lhs.iter().enumerate() {
                let sub = ctx.with_focus(item.clone(), idx + 1, len);
                out = out.concat(eval_expr(right, &sub, host)?);
            }
            Ok(out)
        }
        BinaryOp::Concat => {
            let l = eval_expr(left, ctx, host)?;
            let r = eval_expr(right, ctx, host)?;
            let mut s = if let Some(i) = l.first() {
                ctx.item_string(i)?
            } else {
                String::new()
            };
            if let Some(i) = r.first() {
                s.push_str(&ctx.item_string(i)?);
            }
            Ok(Sequence::from(Atomic::string(&s)))
        }
        BinaryOp::To => {
            let l = eval_expr(left, ctx, host)?;
            let r = eval_expr(right, ctx, host)?;
            if l.is_empty() || r.is_empty() {
                return Ok(Sequence::empty());
            }
            let start = single_atomic(&l, ctx)?.to_f64()? as i64;
            let end = single_atomic(&r, ctx)?.to_f64()? as i64;
            if start > end {
                return Ok(Sequence::empty());
            }
            Ok((start..=end).map(|i| Item::from(Atomic::integer(i))).collect())
        }
        BinaryOp::Union | BinaryOp::Intersect | BinaryOp::Except => {
            let mut l = extract_nodes(&eval_expr(left, ctx, host)?)?;
            let mut r = extract_nodes(&eval_expr(right, ctx, host)?)?;
            sort_and_dedup_nodes(&mut l, ctx);
            sort_and_dedup_nodes(&mut r, ctx);
            let mut out = match op {
                BinaryOp::Union => {
                    l.extend(r);
                    l
                }
                BinaryOp::Intersect => {
                    l.into_iter().filter(|n| r.contains(n)).collect()
                }
                BinaryOp::Except => {
                    l.into_iter().filter(|n| !r.contains(n)).collect()
                }
                _ => unreachable!(),
            };
            sort_and_dedup_nodes(&mut out, ctx);
            Ok(out.into_iter().map(Item::Node).collect())
        }
        BinaryOp::Is | BinaryOp::Precedes | BinaryOp::Follows => {
            let l = eval_expr(left, ctx, host)?;
            let r = eval_expr(right, ctx, host)?;
            if l.is_empty() || r.is_empty() {
                return Ok(Sequence::empty());
            }
            let ln = single_node(&l)?;
            let rn = single_node(&r)?;
            let ord = ctx.docs.compare_nodes(ln, rn).ok_or_else(|| {
                Error::new(ErrorCode::Xpty0004, "nodes from unknown document")
            })?;
            let b = match op {
                BinaryOp::Is => ln == rn,
                BinaryOp::Precedes => ord == Ordering::Less,
                BinaryOp::Follows => ord == Ordering::Greater,
                _ => unreachable!(),
            };
            Ok(Sequence::from(Atomic::boolean(b)))
        }
        BinaryOp::Add
        | BinaryOp::Sub
        | BinaryOp::Mul
        | BinaryOp::Div
        | BinaryOp::Idiv
        | BinaryOp::Mod => eval_arith(op, left, right, ctx, host),
        BinaryOp::GenEq
        | BinaryOp::GenNe
        | BinaryOp::GenLt
        | BinaryOp::GenLe
        | BinaryOp::GenGt
        | BinaryOp::GenGe => eval_general_cmp(op, left, right, ctx, host),
        BinaryOp::ValEq
        | BinaryOp::ValNe
        | BinaryOp::ValLt
        | BinaryOp::ValLe
        | BinaryOp::ValGt
        | BinaryOp::ValGe => eval_value_cmp(op, left, right, ctx, host),
    }
}

fn eval_arith(
    op: BinaryOp,
    left: &Expr,
    right: &Expr,
    ctx: &DynamicContext<'_, '_>,
    host: Option<&dyn HostFunctions>,
) -> Result<Sequence> {
    let l = eval_expr(left, ctx, host)?;
    let r = eval_expr(right, ctx, host)?;
    if l.is_empty() || r.is_empty() {
        return Ok(Sequence::empty());
    }
    let la = single_atomic(&l, ctx)?;
    let ra = single_atomic(&r, ctx)?;
    if let (
        Atomic::Integer(Integer::Small(a)),
        Atomic::Integer(Integer::Small(b)),
    ) = (&la, &ra)
    {
        match op {
            BinaryOp::Add => {
                if let Some(v) = a.checked_add(*b) {
                    return Ok(Sequence::from(Atomic::integer(v)));
                }
            }
            BinaryOp::Sub => {
                if let Some(v) = a.checked_sub(*b) {
                    return Ok(Sequence::from(Atomic::integer(v)));
                }
            }
            BinaryOp::Mul => {
                if let Some(v) = a.checked_mul(*b) {
                    return Ok(Sequence::from(Atomic::integer(v)));
                }
            }
            BinaryOp::Idiv => {
                if *b == 0 {
                    return Err(Error::new(
                        ErrorCode::Foar0001,
                        "integer division by zero",
                    ));
                }
                if let Some(v) = a.checked_div(*b) {
                    return Ok(Sequence::from(Atomic::integer(v)));
                }
            }
            BinaryOp::Mod => {
                if *b == 0 {
                    return Err(Error::new(
                        ErrorCode::Foar0001,
                        "modulo by zero",
                    ));
                }
                if let Some(v) = a.checked_rem(*b) {
                    return Ok(Sequence::from(Atomic::integer(v)));
                }
            }
            _ => {}
        }
    }
    let af = la.to_f64()?;
    let bf = ra.to_f64()?;
    let res = match op {
        BinaryOp::Add => Atomic::double(af + bf),
        BinaryOp::Sub => Atomic::double(af - bf),
        BinaryOp::Mul => Atomic::double(af * bf),
        BinaryOp::Div => Atomic::double(af / bf),
        BinaryOp::Idiv => {
            if bf == 0.0 || bf.is_nan() || af.is_nan() || af.is_infinite() {
                return Err(Error::new(
                    ErrorCode::Foar0001,
                    "invalid idiv operands",
                ));
            }
            Atomic::integer(trunc_f64(af / bf) as i64)
        }
        BinaryOp::Mod => Atomic::double(af % bf),
        _ => unreachable!(),
    };
    Ok(Sequence::from(res))
}

fn eval_general_cmp(
    op: BinaryOp,
    left: &Expr,
    right: &Expr,
    ctx: &DynamicContext<'_, '_>,
    host: Option<&dyn HostFunctions>,
) -> Result<Sequence> {
    let l = ctx
        .docs
        .atomize_sequence(&eval_expr(left, ctx, host)?, ctx.atomization)?;
    let r = ctx
        .docs
        .atomize_sequence(&eval_expr(right, ctx, host)?, ctx.atomization)?;
    for a in &l {
        for b in &r {
            if compare_atomic(a, b, true)?
                .is_some_and(|ord| matches_cmp(op, ord))
            {
                return Ok(Sequence::from(Atomic::boolean(true)));
            }
        }
    }
    Ok(Sequence::from(Atomic::boolean(false)))
}

fn eval_value_cmp(
    op: BinaryOp,
    left: &Expr,
    right: &Expr,
    ctx: &DynamicContext<'_, '_>,
    host: Option<&dyn HostFunctions>,
) -> Result<Sequence> {
    let l = eval_expr(left, ctx, host)?;
    let r = eval_expr(right, ctx, host)?;
    if l.is_empty() || r.is_empty() {
        return Ok(Sequence::empty());
    }
    let a = single_atomic(&l, ctx)?;
    let b = single_atomic(&r, ctx)?;
    let ok =
        compare_atomic(&a, &b, false)?.is_some_and(|ord| matches_cmp(op, ord));
    Ok(Sequence::from(Atomic::boolean(ok)))
}

fn matches_cmp(op: BinaryOp, ord: Ordering) -> bool {
    match op {
        BinaryOp::GenEq | BinaryOp::ValEq => ord == Ordering::Equal,
        BinaryOp::GenNe | BinaryOp::ValNe => ord != Ordering::Equal,
        BinaryOp::GenLt | BinaryOp::ValLt => ord == Ordering::Less,
        BinaryOp::GenLe | BinaryOp::ValLe => ord != Ordering::Greater,
        BinaryOp::GenGt | BinaryOp::ValGt => ord == Ordering::Greater,
        BinaryOp::GenGe | BinaryOp::ValGe => ord != Ordering::Less,
        _ => false,
    }
}

fn compare_atomic(
    a: &Atomic,
    b: &Atomic,
    general: bool,
) -> Result<Option<Ordering>> {
    use Atomic::*;
    match (a, b) {
        (UntypedAtomic(sa), UntypedAtomic(sb)) => Ok(Some(sa.cmp(sb))),
        (UntypedAtomic(s), other) | (other, UntypedAtomic(s))
            if other.atomic_type().is_numeric() =>
        {
            let sf = Atomic::untyped(s).to_f64()?;
            let of = other.to_f64()?;
            let ord = if matches!(a, UntypedAtomic(_)) {
                sf.partial_cmp(&of)
            } else {
                of.partial_cmp(&sf)
            };
            Ok(ord)
        }
        (UntypedAtomic(s), Boolean(bv)) => {
            let ab = Atomic::untyped(s).to_xpath_string();
            let parsed = parse_bool(&ab)?;
            Ok(Some(parsed.cmp(bv)))
        }
        (Boolean(bv), UntypedAtomic(s)) => {
            let ab = Atomic::untyped(s).to_xpath_string();
            let parsed = parse_bool(&ab)?;
            Ok(Some(bv.cmp(&parsed)))
        }
        (UntypedAtomic(sa), String(sb))
        | (String(sa), UntypedAtomic(sb))
        | (String(sa), String(sb))
        | (AnyUri(sa), AnyUri(sb))
        | (UntypedAtomic(sa), AnyUri(sb))
        | (AnyUri(sa), UntypedAtomic(sb))
        | (String(sa), AnyUri(sb))
        | (AnyUri(sa), String(sb)) => Ok(Some(sa.cmp(sb))),
        (Boolean(ab), Boolean(bb)) => Ok(Some(ab.cmp(bb))),
        (Integer(ai), Integer(bi)) => {
            if let (
                crate::xdm::Integer::Small(x),
                crate::xdm::Integer::Small(y),
            ) = (ai, bi)
            {
                Ok(Some(x.cmp(y)))
            } else {
                Ok(ai.to_f64().partial_cmp(&bi.to_f64()))
            }
        }
        (x, y)
            if x.atomic_type().is_numeric()
                && y.atomic_type().is_numeric() =>
        {
            Ok(x.to_f64()?.partial_cmp(&y.to_f64()?))
        }
        (QName(qa), QName(qb)) => {
            Ok(Some(qa.as_name().uri().cmp(qb.as_name().uri()).then_with(
                || qa.as_name().local_name().cmp(qb.as_name().local_name()),
            )))
        }
        (Base64Binary(x), Base64Binary(y)) | (HexBinary(x), HexBinary(y)) => {
            Ok(Some(x.cmp(y)))
        }
        _ if general => Err(Error::new(
            ErrorCode::Xpty0004,
            format!(
                "cannot compare xs:{} with xs:{}",
                a.atomic_type().local_name(),
                b.atomic_type().local_name()
            ),
        )),
        _ => Err(Error::new(
            ErrorCode::Xpty0004,
            format!(
                "cannot compare xs:{} with xs:{}",
                a.atomic_type().local_name(),
                b.atomic_type().local_name()
            ),
        )),
    }
}

fn parse_bool(s: &str) -> Result<bool> {
    match s.trim_matches([' ', '\t', '\r', '\n']) {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        other => Err(Error::new(
            ErrorCode::Forg0001,
            format!("invalid xs:boolean: {other:?}"),
        )),
    }
}

fn single_atomic(
    seq: &Sequence,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Atomic> {
    let atoms = ctx.docs.atomize_sequence(seq, ctx.atomization)?;
    if atoms.len() != 1 {
        return Err(Error::new(
            ErrorCode::Xpty0004,
            format!("expected single atomic value, got {}", atoms.len()),
        ));
    }
    Ok(atoms.into_iter().next().unwrap())
}

fn single_node(seq: &Sequence) -> Result<&Node> {
    if seq.len() != 1 {
        return Err(Error::new(
            ErrorCode::Xpty0004,
            format!("expected single node, got {}", seq.len()),
        ));
    }
    match seq.first() {
        Some(Item::Node(n)) => Ok(n),
        _ => Err(Error::new(ErrorCode::Xpty0004, "expected node")),
    }
}

fn extract_nodes(seq: &Sequence) -> Result<Vec<Node>> {
    let mut out = Vec::with_capacity(seq.len());
    for item in seq.iter() {
        match item {
            Item::Node(n) => out.push(n.clone()),
            _ => {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    "expected sequence of nodes",
                ));
            }
        }
    }
    Ok(out)
}

fn eval_call(
    name: &QNameRef,
    args: &[Expr],
    ctx: &DynamicContext<'_, '_>,
    host: Option<&dyn HostFunctions>,
) -> Result<Sequence> {
    let qn = ctx.static_ctx.resolve_function_name(name)?;
    let uri = qn.as_name().uri();
    let local = qn.as_name().local_name();
    let mut vals = Vec::with_capacity(args.len());
    for a in args {
        vals.push(eval_expr(a, ctx, host)?);
    }

    if uri == XS_NS {
        return eval_xs_cast(local, &vals, ctx);
    }
    if uri == MAP_NS {
        return eval_map_fn(local, &vals, ctx);
    }
    if uri == ARRAY_NS {
        return eval_array_fn(local, &vals, ctx);
    }
    if uri != FN_NS {
        if let Some(h) = host
            && let Some(res) = h.call(&qn, &vals, ctx)
        {
            return res;
        }
        return Err(Error::new(
            ErrorCode::Xpst0017,
            format!("unknown function {{{uri}}}{local}/{}", vals.len()),
        ));
    }

    match (local, vals.as_slice()) {
        ("position", []) => {
            Ok(Sequence::from(Atomic::integer(ctx.position as i64)))
        }
        ("last", []) => Ok(Sequence::from(Atomic::integer(ctx.size as i64))),
        ("true", []) => Ok(Sequence::from(Atomic::boolean(true))),
        ("false", []) => Ok(Sequence::from(Atomic::boolean(false))),
        ("root", []) => {
            let node = ctx.require_context_node()?;
            let view = ctx.view(node.doc_id())?;
            Ok(Sequence::from(Node::dom(node.doc_id(), view.document_node())))
        }
        ("root", [arg]) => {
            if arg.is_empty() {
                return Ok(Sequence::empty());
            }
            let node = single_node(arg)?;
            let view = ctx.view(node.doc_id())?;
            Ok(Sequence::from(Node::dom(node.doc_id(), view.document_node())))
        }
        ("boolean", [arg]) => {
            Ok(Sequence::from(Atomic::boolean(arg.effective_boolean_value()?)))
        }
        ("not", [arg]) => Ok(Sequence::from(Atomic::boolean(
            !arg.effective_boolean_value()?,
        ))),
        ("count", [arg]) => {
            Ok(Sequence::from(Atomic::integer(arg.len() as i64)))
        }
        ("empty", [arg]) => {
            Ok(Sequence::from(Atomic::boolean(arg.is_empty())))
        }
        ("exists", [arg]) => {
            Ok(Sequence::from(Atomic::boolean(!arg.is_empty())))
        }
        ("head", [arg]) => {
            Ok(arg.first().cloned().map(Sequence::one).unwrap_or_default())
        }
        ("tail", [arg]) => Ok(arg.iter().skip(1).cloned().collect()),
        ("reverse", [arg]) => {
            let mut v: Vec<Item> = arg.iter().cloned().collect();
            v.reverse();
            Ok(v.into_iter().collect())
        }
        ("subsequence", [seq, start]) => {
            let s = round_xpath_f64(single_atomic(start, ctx)?.to_f64()?);
            if s.is_nan() {
                return Ok(Sequence::empty());
            }
            Ok(seq
                .iter()
                .enumerate()
                .filter(|(i, _)| ((*i + 1) as f64) >= s)
                .map(|(_, item)| item.clone())
                .collect())
        }
        ("subsequence", [seq, start, len]) => {
            let s = round_xpath_f64(single_atomic(start, ctx)?.to_f64()?);
            let l = round_xpath_f64(single_atomic(len, ctx)?.to_f64()?);
            let end = s + l;
            if s.is_nan() || l.is_nan() || end.is_nan() {
                return Ok(Sequence::empty());
            }
            Ok(seq
                .iter()
                .enumerate()
                .filter(|(i, _)| {
                    let p = (*i + 1) as f64;
                    p >= s && p < end
                })
                .map(|(_, item)| item.clone())
                .collect())
        }
        ("string", []) => {
            let item = ctx.require_context_item()?;
            Ok(Sequence::from(Atomic::string(&ctx.item_string(item)?)))
        }
        ("string", [arg]) => match arg.first() {
            None => Ok(Sequence::from(Atomic::string(""))),
            Some(item) => {
                Ok(Sequence::from(Atomic::string(&ctx.item_string(item)?)))
            }
        },
        ("concat", list) if list.len() >= 2 => {
            let mut out = String::new();
            for seq in list {
                if let Some(item) = seq.first() {
                    out.push_str(&ctx.item_string(item)?);
                }
            }
            Ok(Sequence::from(Atomic::string(&out)))
        }
        ("string-join", [seq]) => {
            let mut out = String::new();
            for item in seq.iter() {
                out.push_str(&ctx.item_string(item)?);
            }
            Ok(Sequence::from(Atomic::string(&out)))
        }
        ("string-join", [seq, sep]) => {
            let sep_str = sep
                .first()
                .map(|i| ctx.item_string(i))
                .transpose()?
                .unwrap_or_default();
            let mut out = String::new();
            for (idx, item) in seq.iter().enumerate() {
                if idx > 0 {
                    out.push_str(&sep_str);
                }
                out.push_str(&ctx.item_string(item)?);
            }
            Ok(Sequence::from(Atomic::string(&out)))
        }
        ("string-length", []) => {
            let s = ctx.item_string(ctx.require_context_item()?)?;
            Ok(Sequence::from(Atomic::integer(s.chars().count() as i64)))
        }
        ("string-length", [arg]) => {
            let s = arg
                .first()
                .map(|i| ctx.item_string(i))
                .transpose()?
                .unwrap_or_default();
            Ok(Sequence::from(Atomic::integer(s.chars().count() as i64)))
        }
        ("normalize-space", []) => {
            let s = ctx.item_string(ctx.require_context_item()?)?;
            Ok(Sequence::from(Atomic::string(&normalize_space(&s))))
        }
        ("normalize-space", [arg]) => {
            let s = arg
                .first()
                .map(|i| ctx.item_string(i))
                .transpose()?
                .unwrap_or_default();
            Ok(Sequence::from(Atomic::string(&normalize_space(&s))))
        }
        ("contains", [hay, needle]) => {
            let h = opt_string(hay, ctx)?;
            let n = opt_string(needle, ctx)?;
            Ok(Sequence::from(Atomic::boolean(h.contains(&n))))
        }
        ("starts-with", [hay, prefix]) => {
            let h = opt_string(hay, ctx)?;
            let p = opt_string(prefix, ctx)?;
            Ok(Sequence::from(Atomic::boolean(h.starts_with(&p))))
        }
        ("ends-with", [hay, suffix]) => {
            let h = opt_string(hay, ctx)?;
            let s = opt_string(suffix, ctx)?;
            Ok(Sequence::from(Atomic::boolean(h.ends_with(&s))))
        }
        ("upper-case", [arg]) => {
            let s = opt_string(arg, ctx)?;
            Ok(Sequence::from(Atomic::string(&s.to_uppercase())))
        }
        ("lower-case", [arg]) => {
            let s = opt_string(arg, ctx)?;
            Ok(Sequence::from(Atomic::string(&s.to_lowercase())))
        }
        ("substring", [src, start]) => {
            let s = opt_string(src, ctx)?;
            let st = round_xpath_f64(single_atomic(start, ctx)?.to_f64()?);
            Ok(Sequence::from(Atomic::string(&xpath_substring(&s, st, None))))
        }
        ("substring", [src, start, len]) => {
            let s = opt_string(src, ctx)?;
            let st = round_xpath_f64(single_atomic(start, ctx)?.to_f64()?);
            let l = round_xpath_f64(single_atomic(len, ctx)?.to_f64()?);
            Ok(Sequence::from(Atomic::string(&xpath_substring(
                &s,
                st,
                Some(l),
            ))))
        }
        ("substring-before", [src, delim]) => {
            let s = opt_string(src, ctx)?;
            let d = opt_string(delim, ctx)?;
            let res = if d.is_empty() {
                ""
            } else {
                s.split_once(&d).map_or("", |(b, _)| b)
            };
            Ok(Sequence::from(Atomic::string(res)))
        }
        ("substring-after", [src, delim]) => {
            let s = opt_string(src, ctx)?;
            let d = opt_string(delim, ctx)?;
            let res = if d.is_empty() {
                s.as_str()
            } else {
                s.split_once(&d).map_or("", |(_, a)| a)
            };
            Ok(Sequence::from(Atomic::string(res)))
        }
        ("translate", [src, map, trans]) => {
            let s = opt_string(src, ctx)?;
            let m: Vec<char> = opt_string(map, ctx)?.chars().collect();
            let t: Vec<char> = opt_string(trans, ctx)?.chars().collect();
            let mut out = String::with_capacity(s.len());
            for ch in s.chars() {
                if let Some(pos) = m.iter().position(|&c| c == ch) {
                    if let Some(&rep) = t.get(pos) {
                        out.push(rep);
                    }
                } else {
                    out.push(ch);
                }
            }
            Ok(Sequence::from(Atomic::string(&out)))
        }
        ("number", []) => {
            let f =
                ctx.item_f64(ctx.require_context_item()?).unwrap_or(f64::NAN);
            Ok(Sequence::from(Atomic::double(f)))
        }
        ("number", [arg]) => {
            let f = match arg.first() {
                None => f64::NAN,
                Some(i) => ctx.item_f64(i).unwrap_or(f64::NAN),
            };
            Ok(Sequence::from(Atomic::double(f)))
        }
        ("abs", [arg]) => {
            if arg.is_empty() {
                return Ok(Sequence::empty());
            }
            let f = single_atomic(arg, ctx)?.to_f64()?;
            Ok(Sequence::from(Atomic::double(abs_f64(f))))
        }
        ("floor", [arg]) => {
            if arg.is_empty() {
                return Ok(Sequence::empty());
            }
            let f = single_atomic(arg, ctx)?.to_f64()?;
            Ok(Sequence::from(Atomic::double(floor_f64(f))))
        }
        ("ceiling", [arg]) => {
            if arg.is_empty() {
                return Ok(Sequence::empty());
            }
            let f = single_atomic(arg, ctx)?.to_f64()?;
            Ok(Sequence::from(Atomic::double(ceil_f64(f))))
        }
        ("round", [arg]) => {
            if arg.is_empty() {
                return Ok(Sequence::empty());
            }
            let f = single_atomic(arg, ctx)?.to_f64()?;
            Ok(Sequence::from(Atomic::double(round_xpath_f64(f))))
        }
        ("sum", [arg]) => {
            let mut acc = 0.0f64;
            for item in arg.iter() {
                acc += ctx.item_f64(item)?;
            }
            Ok(Sequence::from(Atomic::double(acc)))
        }
        ("min", [arg]) => eval_minmax(arg, false, ctx),
        ("max", [arg]) => eval_minmax(arg, true, ctx),
        ("name", []) => node_name_str(ctx.require_context_node()?, ctx, true),
        ("name", [arg]) => match arg.first() {
            None => Ok(Sequence::from(Atomic::string(""))),
            Some(Item::Node(n)) => node_name_str(n, ctx, true),
            _ => Err(Error::new(ErrorCode::Xpty0004, "expected node")),
        },
        ("local-name", []) => {
            node_name_str(ctx.require_context_node()?, ctx, false)
        }
        ("local-name", [arg]) => match arg.first() {
            None => Ok(Sequence::from(Atomic::string(""))),
            Some(Item::Node(n)) => node_name_str(n, ctx, false),
            _ => Err(Error::new(ErrorCode::Xpty0004, "expected node")),
        },
        ("namespace-uri", []) => node_ns_uri(ctx.require_context_node()?, ctx),
        ("namespace-uri", [arg]) => match arg.first() {
            None => Ok(Sequence::from(Atomic::string(""))),
            Some(Item::Node(n)) => node_ns_uri(n, ctx),
            _ => Err(Error::new(ErrorCode::Xpty0004, "expected node")),
        },
        ("data", []) => {
            let item = ctx.require_context_item()?;
            Ok(ctx
                .docs
                .atomize_item(item, ctx.atomization)?
                .into_iter()
                .map(Item::Atomic)
                .collect())
        }
        ("data", [arg]) => Ok(ctx
            .docs
            .atomize_sequence(arg, ctx.atomization)?
            .into_iter()
            .map(Item::Atomic)
            .collect()),
        ("current", []) => {
            let item = ctx.current_item.as_ref().ok_or_else(|| {
                Error::new(ErrorCode::Xpdy0002, "current() item is absent")
            })?;
            Ok(Sequence::one(item.clone()))
        }
        ("current-group", []) => {
            Ok(ctx.current_group.clone().unwrap_or_default())
        }
        ("current-grouping-key", []) => Ok(ctx
            .current_grouping_key
            .clone()
            .map(Sequence::from)
            .unwrap_or_default()),
        _ => {
            if let Some(h) = host
                && let Some(res) = h.call(&qn, &vals, ctx)
            {
                return res;
            }
            Err(Error::new(
                ErrorCode::Xpst0017,
                format!("unknown function fn:{local}/{}", vals.len()),
            ))
        }
    }
}

fn single_map(seq: &Sequence) -> Result<&XdmMap> {
    if seq.len() != 1 {
        return Err(Error::new(ErrorCode::Xpty0004, "expected map item"));
    }
    seq.first()
        .and_then(Item::as_map)
        .ok_or_else(|| Error::new(ErrorCode::Xpty0004, "expected map item"))
}

fn single_array(seq: &Sequence) -> Result<&XdmArray> {
    if seq.len() != 1 {
        return Err(Error::new(ErrorCode::Xpty0004, "expected array item"));
    }
    seq.first()
        .and_then(Item::as_array)
        .ok_or_else(|| Error::new(ErrorCode::Xpty0004, "expected array item"))
}

fn eval_map_fn(
    local: &str,
    vals: &[Sequence],
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    match (local, vals) {
        ("size", [m]) => {
            Ok(Sequence::from(Atomic::integer(single_map(m)?.len() as i64)))
        }
        ("keys", [m]) => Ok(single_map(m)?
            .entries()
            .iter()
            .map(|(k, _)| Item::from(k.clone()))
            .collect()),
        ("contains", [m, k]) => {
            let key = single_atomic(k, ctx)?;
            Ok(Sequence::from(Atomic::boolean(
                single_map(m)?.contains_key(&key),
            )))
        }
        ("get", [m, k]) => {
            let key = single_atomic(k, ctx)?;
            Ok(single_map(m)?.get(&key).cloned().unwrap_or_default())
        }
        ("put", [m, k, v]) => {
            let key = single_atomic(k, ctx)?;
            Ok(Sequence::from(Item::from(single_map(m)?.put(key, v.clone()))))
        }
        ("remove", [m, ks]) => {
            let map = single_map(m)?;
            let remove_keys =
                ctx.docs.atomize_sequence(ks, ctx.atomization)?;
            let mut out = XdmMap::new();
            for (k, v) in map.entries() {
                if !remove_keys.iter().any(|rk| k.same_key(rk)) {
                    out.insert(k.clone(), v.clone());
                }
            }
            Ok(Sequence::from(Item::from(out)))
        }
        ("merge", [maps]) => {
            let mut out = XdmMap::new();
            for item in maps.iter() {
                let m = item.as_map().ok_or_else(|| {
                    Error::new(
                        ErrorCode::Xpty0004,
                        "map:merge expects a sequence of maps",
                    )
                })?;
                for (k, v) in m.entries() {
                    if !out.contains_key(k) {
                        out.insert(k.clone(), v.clone());
                    }
                }
            }
            Ok(Sequence::from(Item::from(out)))
        }
        _ => Err(Error::new(
            ErrorCode::Xpst0017,
            format!("unknown function map:{local}/{}", vals.len()),
        )),
    }
}

fn eval_array_fn(
    local: &str,
    vals: &[Sequence],
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    match (local, vals) {
        ("size", [a]) => {
            Ok(Sequence::from(Atomic::integer(single_array(a)?.len() as i64)))
        }
        ("get", [a, idx]) => {
            let i = single_atomic(idx, ctx)?.to_f64()? as i64;
            array_get_1based(single_array(a)?, i)
        }
        ("head", [a]) => array_get_1based(single_array(a)?, 1),
        ("tail", [a]) => {
            let arr = single_array(a)?;
            if arr.is_empty() {
                return Err(Error::new(
                    ErrorCode::Foay0001,
                    "array:tail on empty array",
                ));
            }
            Ok(Sequence::from(Item::from(XdmArray::from_members(
                arr.members()[1..].to_vec(),
            ))))
        }
        ("flatten", [seq]) => {
            let mut out = Sequence::empty();
            for item in seq.iter() {
                match item {
                    Item::Array(arr) => out = out.concat(arr.flatten()),
                    other => out.push(other.clone()),
                }
            }
            Ok(out)
        }
        ("reverse", [a]) => {
            let mut members = single_array(a)?.members().to_vec();
            members.reverse();
            Ok(Sequence::from(Item::from(XdmArray::from_members(members))))
        }
        ("append", [a, v]) => {
            let mut members = single_array(a)?.members().to_vec();
            members.push(v.clone());
            Ok(Sequence::from(Item::from(XdmArray::from_members(members))))
        }
        _ => Err(Error::new(
            ErrorCode::Xpst0017,
            format!("unknown function array:{local}/{}", vals.len()),
        )),
    }
}

fn eval_xs_cast(
    local: &str,
    vals: &[Sequence],
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    if vals.len() != 1 {
        return Err(Error::new(
            ErrorCode::Xpst0017,
            format!("unknown constructor xs:{local}/{}", vals.len()),
        ));
    }
    if vals[0].is_empty() {
        return Ok(Sequence::empty());
    }
    let atom = single_atomic(&vals[0], ctx)?;
    let s = atom.to_xpath_string();
    let res = match local {
        "string" => Atomic::string(&s),
        "untypedAtomic" => Atomic::untyped(&s),
        "boolean" => match atom {
            Atomic::Boolean(b) => Atomic::boolean(b),
            _ => Atomic::boolean(parse_bool(&s)?),
        },
        "integer" => Atomic::Integer(Integer::parse(&s)?),
        "decimal" => Atomic::Decimal(DecimalValue::parse(&s)?),
        "double" => Atomic::double(atom.to_f64()?),
        "float" => Atomic::float(atom.to_f64()? as f32),
        _ => {
            return Err(Error::new(
                ErrorCode::Xpst0017,
                format!("unknown constructor xs:{local}/1"),
            ));
        }
    };
    Ok(Sequence::from(res))
}

fn eval_minmax(
    seq: &Sequence,
    is_max: bool,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    let mut best: Option<f64> = None;
    for item in seq.iter() {
        let v = ctx.item_f64(item)?;
        if v.is_nan() {
            return Ok(Sequence::from(Atomic::double(f64::NAN)));
        }
        best = Some(match best {
            None => v,
            Some(cur) if is_max => {
                if v > cur {
                    v
                } else {
                    cur
                }
            }
            Some(cur) => {
                if v < cur {
                    v
                } else {
                    cur
                }
            }
        });
    }
    Ok(best.map(|v| Sequence::from(Atomic::double(v))).unwrap_or_default())
}

fn opt_string(seq: &Sequence, ctx: &DynamicContext<'_, '_>) -> Result<String> {
    match seq.first() {
        None => Ok(String::new()),
        Some(item) => ctx.item_string(item),
    }
}

fn normalize_space(s: &str) -> String {
    s.split([' ', '\t', '\r', '\n'])
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn xpath_substring(s: &str, start: f64, len: Option<f64>) -> String {
    if start.is_nan() {
        return String::new();
    }
    let end = match len {
        None => f64::INFINITY,
        Some(l) if l.is_nan() => return String::new(),
        Some(l) => start + l,
    };
    if end.is_nan() {
        return String::new();
    }
    let mut out = String::new();
    for (idx, ch) in s.chars().enumerate() {
        let pos = (idx + 1) as f64;
        if pos >= start && pos < end {
            out.push(ch);
        }
    }
    out
}

fn node_name_str(
    node: &Node,
    ctx: &DynamicContext<'_, '_>,
    full: bool,
) -> Result<Sequence> {
    match node {
        Node::Namespace(ns) => {
            Ok(Sequence::from(Atomic::string(ns.prefix().unwrap_or(""))))
        }
        Node::Dom { doc, id } => {
            let view = ctx.view(*doc)?;
            let s = match view.node_name(*id) {
                None => String::new(),
                Some(n) if full => match n.prefix() {
                    Some(p) if !p.is_empty() => {
                        format!("{p}:{}", n.local_name())
                    }
                    _ => n.local_name().to_string(),
                },
                Some(n) => n.local_name().to_string(),
            };
            Ok(Sequence::from(Atomic::string(&s)))
        }
    }
}

fn node_ns_uri(node: &Node, ctx: &DynamicContext<'_, '_>) -> Result<Sequence> {
    match node {
        Node::Namespace(_) => Ok(Sequence::from(Atomic::any_uri(""))),
        Node::Dom { doc, id } => {
            let view = ctx.view(*doc)?;
            let uri = view.node_name(*id).map_or("", |n| n.uri()).to_string();
            Ok(Sequence::from(Atomic::any_uri(&uri)))
        }
    }
}

// `no_std`-compatible floating-point helpers (`core` lacks libm).

fn abs_f64(x: f64) -> f64 {
    if x.is_nan() {
        f64::NAN
    } else if x.to_bits() >> 63 == 1 {
        -x
    } else {
        x
    }
}

fn trunc_f64(x: f64) -> f64 {
    if !x.is_finite() || abs_f64(x) >= 4_503_599_627_370_496.0 {
        return x;
    }
    let t = x as i64 as f64;
    if t == 0.0 && x.is_sign_negative() { -0.0 } else { t }
}

fn floor_f64(x: f64) -> f64 {
    let t = trunc_f64(x);
    if t > x { t - 1.0 } else { t }
}

fn ceil_f64(x: f64) -> f64 {
    let t = trunc_f64(x);
    if t < x { t + 1.0 } else { t }
}

/// XPath `fn:round` (half toward `+∞`, preserving `-0.0` on `[-0.5,
/// 0)`).
fn round_xpath_f64(x: f64) -> f64 {
    if !x.is_finite() || x == 0.0 {
        return x;
    }
    if (-0.5..0.0).contains(&x) {
        return -0.0;
    }
    floor_f64(x + 0.5)
}
