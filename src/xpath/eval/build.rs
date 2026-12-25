// src/xpath/eval/build.rs
//
// Node constructors
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Builds the nodes that constructors make (XQuery 4.0 §4.12).
//!
//! Each outermost constructor makes one new document that holds its
//! tree without a document node. The direct constructors nested in it
//! build into the same document.
//!
//! | Rule | Here |
//! |---|---|
//! | Adjacent atomic values of one enclosed expression join with a space, and adjacent text nodes merge | `Builder::add` |
//! | Attributes and namespaces come before other content | XQTY0024 |
//! | Copied elements keep their namespaces in scope, unless `copy-namespaces no-preserve` | `Builder::copy` |
//!
//! Neither XML 1.0 nor the DOM can undeclare a prefix. The elements
//! that inherit none, under `copy-namespaces no-inherit`, are therefore
//! listed beside the document.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use exi::OwnedName;
use exi::dom::{Document, NodeId};

use crate::xdm::tree::Detached;
use crate::xdm::{Atomic, Item, Node, Sequence, TreeView, XdmNodeKind};
use crate::xpath::eval::{eval_expr, ncname};
use crate::xpath::{DynamicContext, Expr, HostFunctions, NodeKind, QNameRef};
#[cfg(feature = "xquery")]
use crate::xquery::{
    ast::{DirContent, DirElement},
    eval::parts,
};
use crate::{Error, ErrorCode, Result};

pub(crate) mod types;
use types::*;

fn error(code: ErrorCode, message: &'static str) -> Error {
    Error::new(code, message)
}

pub(crate) type Host<'a, 'g> = Option<&'a dyn HostFunctions<'g>>;

/// Atomizes a value that may hold one item.
pub(crate) fn optional_atomic(
    seq: &Sequence,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Option<Atomic>> {
    let mut atoms = ctx.docs().atomize_sequence(seq, ctx.atomization())?;
    if atoms.len() > 1 {
        return Err(error(
            ErrorCode::Xpty0004,
            "expected at most one atomic value",
        ));
    }
    Ok(atoms.pop())
}

/// The atomized items of `seq`, separated by spaces.
pub(crate) fn joined(
    seq: &Sequence,
    ctx: &DynamicContext<'_, '_>,
) -> Result<String> {
    let mut out = String::new();
    let atoms = ctx.docs().atomize_sequence(seq, ctx.atomization())?;
    for (i, atom) in atoms.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        out.push_str(&atom.to_xpath_string());
    }
    Ok(out)
}

/// Calls `f` on every item, with arrays replaced by their members.
pub(crate) fn flatten(
    seq: &Sequence,
    f: &mut dyn FnMut(&Item) -> Result<()>,
) -> Result<()> {
    for item in seq.iter() {
        match item {
            Item::Array(a) => {
                a.members().iter().try_for_each(|m| flatten(m, f))?
            }
            Item::JNode(n) => flatten(n.value(), f)?,
            item => f(item)?,
        }
    }
    Ok(())
}

const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
const XMLNS_NS: &str = "http://www.w3.org/2000/xmlns/";

/// Holds the children of a constructed document node, which may be
/// any number of nodes. [`TreeView`] hides it.
const FRAGMENT: &str = "_exege_fragment";

struct Builder<'a, 'd, 'g> {
    doc: Document<'g>,
    ctx: &'a DynamicContext<'d, 'g>,
    host: Host<'a, 'g>,
    /// Elements that do not inherit namespaces.
    isolated: Vec<NodeId>,
}

/// An element, or a document's container, whose content is being
/// added.
struct Open<'a> {
    node: NodeId,
    /// `None` for a document.
    name: Option<OwnedName>,
    scope: &'a Scope,
    /// Whether the enclosing constructors' namespaces must be declared
    /// here, because this is the top of the tree.
    top: bool,
    namespaces: Bindings,
    attributes: Vec<(OwnedName, String)>,
    /// Whether this element is isolated from its DOM parent's
    /// namespaces (either `no-inherit` or a parent with synthesized
    /// namespaces).
    isolate: bool,
    /// Whether `start` synthesized a namespace for this element's own
    /// name or one of its attributes.
    synthesized: bool,
    /// The start tag is written.
    started: bool,
    /// Something other than an attribute or namespace was added.
    closed: bool,
    text: String,
}

#[cfg(feature = "xquery")]
pub(crate) fn element<'g>(
    e: &DirElement,
    ctx: &DynamicContext<'_, 'g>,
    host: Host<'_, 'g>,
) -> Result<Sequence> {
    let mut b = Builder::new(ctx, host)?;
    let id = b.element(e, None, false, ctx)?;
    Ok(b.finish(id, false))
}

pub(crate) fn node<'g>(
    n: &NodeConstructor,
    ctx: &DynamicContext<'_, 'g>,
    host: Host<'_, 'g>,
) -> Result<Sequence> {
    let mut b = Builder::new(ctx, host)?;
    let id = match n.kind {
        Constructor::Element => {
            let name = element_name(n, ctx, host)?;
            let mut open = b.open(name, None, &[], &n.scope)?;
            if let Some(content) = &n.content {
                let value = eval_expr(content, ctx, host)?;
                b.add(&mut open, &value)?;
            }
            b.close(open)?
        }
        Constructor::Document => {
            let root = b.doc.new_element(FRAGMENT)?;
            let mut open = Open {
                node: root,
                name: None,
                scope: &n.scope,
                top: true,
                namespaces: Vec::new(),
                attributes: Vec::new(),
                started: true,
                isolate: false,
                synthesized: false,
                closed: false,
                text: String::new(),
            };
            if let Some(content) = &n.content {
                let value = eval_expr(content, ctx, host)?;
                b.add(&mut open, &value)?;
            }
            b.close(open)?;
            b.doc.set_root(root)?;
            let id = b.doc.document_node();
            return Ok(b.finish(id, true));
        }
        Constructor::Attribute => {
            let (name, value) = attribute(n, ctx, host)?;
            return b.lone_attribute(name, &value);
        }
        Constructor::Text => {
            let value = match &n.content {
                Some(content) => eval_expr(content, ctx, host)?,
                None => Sequence::empty(),
            };
            let atoms =
                ctx.docs().atomize_sequence(&value, ctx.atomization())?;
            if atoms.is_empty() {
                return Ok(Sequence::empty());
            }
            b.doc.new_text(&joined(&value, ctx)?)
        }
        Constructor::Namespace => return namespace(n, b, ctx, host),
        Constructor::Comment | Constructor::ProcessingInstruction => {
            b.leaf(n, ctx)?
        }
    };
    Ok(b.finish(id, false))
}

/// A computed constructor of XPath 4.0 §4.13.2.
pub(crate) fn computed<'g>(
    kind: NodeKind,
    name: &Option<alloc::sync::Arc<Expr>>,
    content: &Option<alloc::sync::Arc<Expr>>,
    ctx: &DynamicContext<'_, 'g>,
    host: Host<'_, 'g>,
) -> Result<Sequence> {
    let mut statics = ctx.static_context().clone();
    if statics.default_element_namespace() == "##any" {
        statics.set_default_element_namespace("");
    }
    let name = match name.as_deref() {
        // The name of an element has the default namespace.
        Some(Expr::QName(q)) => {
            let full = if kind == NodeKind::Element {
                statics.resolve_element_name(q)?
            } else {
                statics.resolve_attr_name(q)?
            };
            let prefix = match q {
                QNameRef::Prefixed { prefix: Some(p), .. } => &**p,
                _ => "",
            };
            Some(ConstructorName::Fixed(full.with_prefix(prefix)))
        }
        Some(e) => Some(ConstructorName::Computed(e.clone())),
        None => None,
    };
    let n = NodeConstructor {
        kind: match kind {
            NodeKind::Document => Constructor::Document,
            NodeKind::Element => Constructor::Element,
            NodeKind::Attribute => Constructor::Attribute,
            NodeKind::Text => Constructor::Text,
            NodeKind::Comment => Constructor::Comment,
            NodeKind::ProcessingInstruction => {
                Constructor::ProcessingInstruction
            }
            NodeKind::Namespace => Constructor::Namespace,
        },
        name,
        content: content.as_deref().cloned(),
        scope: Scope {
            statics: alloc::sync::Arc::new(statics),
            outer: alloc::sync::Arc::default(),
            preserve: true,
            inherit: true,
        },
    };
    node(&n, ctx, host)
}

fn content<'g>(
    n: &NodeConstructor,
    ctx: &DynamicContext<'_, 'g>,
    host: Host<'_, 'g>,
) -> Result<String> {
    match &n.content {
        Some(e) => joined(&eval_expr(e, ctx, host)?, ctx),
        None => Ok(String::new()),
    }
}

/// The one atomic value a name expression gives.
fn name_value<'g>(
    n: &NodeConstructor,
    ctx: &DynamicContext<'_, 'g>,
    host: Host<'_, 'g>,
) -> Result<Atomic> {
    match &n.name {
        Some(ConstructorName::Computed(e)) => {
            crate::xpath::eval::single_atomic(&eval_expr(e, ctx, host)?, ctx)
        }
        Some(ConstructorName::Fixed(name)) => Ok(Atomic::QName(name.clone())),
        None => Err(error(ErrorCode::Xpst0003, "a constructor needs a name")),
    }
}

fn qname<'g>(
    n: &NodeConstructor,
    default_ns: &str,
    ctx: &DynamicContext<'_, 'g>,
    host: Host<'_, 'g>,
) -> Result<OwnedName> {
    let text = match name_value(n, ctx, host)? {
        Atomic::QName(name) => return Ok(name),
        Atomic::String(s)
        | Atomic::DerivedString(s, _)
        | Atomic::UntypedAtomic(s) => s,
        Atomic::AnyUri(s) if !ctx.static_context().is_xpath31() => s,
        _ => {
            return Err(error(
                ErrorCode::Xpty0004,
                "a node name is a QName or string",
            ));
        }
    };
    let bad = || error(ErrorCode::Xqdy0074, "invalid node name");
    let text = crate::xdm::lexical::trim_xml_ws(&text);
    let resolved = n.scope.statics.eqname(text, default_ns).ok_or_else(bad)?;
    if text.starts_with("Q{")
        && resolved.uri().bytes().any(|b| b.is_ascii_whitespace())
    {
        let uri = crate::xdm::lexical::normalize_space(resolved.uri());
        return Ok(OwnedName::new(&uri, resolved.local_name()));
    }
    Ok(resolved.to_owned())
}

fn element_name<'g>(
    n: &NodeConstructor,
    ctx: &DynamicContext<'_, 'g>,
    host: Host<'_, 'g>,
) -> Result<OwnedName> {
    let default_ns = n.scope.statics.default_element_namespace();
    let name = qname(n, default_ns, ctx, host)?;
    let (prefix, uri) = binding(&name);
    if prefix == "xmlns"
        || uri == XMLNS_NS
        || (prefix == "xml") != (uri == XML_NS)
    {
        return Err(error(ErrorCode::Xqdy0096, "a reserved element name"));
    }
    Ok(name)
}

/// The prefix, empty for none, and URI of a name.
fn binding(name: &OwnedName) -> (&str, &str) {
    let n = name.as_name();
    (n.prefix().unwrap_or(""), n.uri())
}

fn attribute<'g>(
    n: &NodeConstructor,
    ctx: &DynamicContext<'_, 'g>,
    host: Host<'_, 'g>,
) -> Result<(OwnedName, String)> {
    let name = qname(n, "", ctx, host)?;
    let (prefix, uri) = binding(&name);
    let xmlns = uri.is_empty() && name.as_name().local_name() == "xmlns";
    if prefix == "xmlns"
        || uri == XMLNS_NS
        || xmlns
        || (prefix == "xml" && uri != XML_NS)
        || (uri == XML_NS && !matches!(prefix, "xml" | ""))
    {
        return Err(error(ErrorCode::Xqdy0044, "a reserved attribute name"));
    }
    let value = content(n, ctx, host)?;
    let value = attribute_value(&name, value);
    Ok((name, value))
}

/// Normalizes the value of `xml:id`.
fn attribute_value(name: &OwnedName, value: String) -> String {
    if !name.as_name().is(XML_NS, "id") {
        return value;
    }
    crate::xdm::lexical::normalize_space(&value)
}

/// The prefix and URI of a namespace constructor.
fn namespace_binding<'g>(
    n: &NodeConstructor,
    ctx: &DynamicContext<'_, 'g>,
    host: Host<'_, 'g>,
) -> Result<(Box<str>, Box<str>)> {
    let prefix = match &n.name {
        Some(ConstructorName::Fixed(name)) => {
            name.as_name().local_name().into()
        }
        Some(ConstructorName::Computed(e)) => {
            let value = eval_expr(e, ctx, host)?;
            match optional_atomic(&value, ctx)? {
                None => String::new(),
                Some(
                    Atomic::String(s)
                    | Atomic::DerivedString(s, _)
                    | Atomic::UntypedAtomic(s),
                ) => s.trim().into(),
                Some(_) => {
                    return Err(error(
                        ErrorCode::Xpty0004,
                        "a namespace prefix is a string",
                    ));
                }
            }
        }
        None => String::new(),
    };
    if !prefix.is_empty() && !ncname(&prefix) {
        return Err(error(ErrorCode::Xqdy0074, "invalid namespace prefix"));
    }
    let uri = content(n, ctx, host)?;
    if uri.is_empty()
        || prefix == "xmlns"
        || uri == XMLNS_NS
        || (prefix == "xml") != (uri == XML_NS)
    {
        return Err(error(ErrorCode::Xqdy0101, "invalid namespace binding"));
    }
    Ok((prefix.into(), uri.into()))
}

/// A namespace node belongs to an element, so a new one gets an
/// element of its own.
fn namespace<'g>(
    n: &NodeConstructor,
    mut b: Builder<'_, '_, 'g>,
    ctx: &DynamicContext<'_, 'g>,
    host: Host<'_, 'g>,
) -> Result<Sequence> {
    let (prefix, uri) = namespace_binding(n, ctx, host)?;
    let id = b.doc.new_element(FRAGMENT)?;
    let holder = Detached {
        holder: true,
        isolated: Vec::new(),
        types: Default::default(),
    };
    let doc = ctx.docs().store_detached(b.doc, false, None, holder);
    let prefix = (!prefix.is_empty()).then_some(&*prefix);
    Ok(Sequence::from(Node::namespace(doc, id, prefix, &uri)))
}

impl<'a, 'd, 'g> Builder<'a, 'd, 'g> {
    fn new(
        ctx: &'a DynamicContext<'d, 'g>,
        host: Host<'a, 'g>,
    ) -> Result<Self> {
        let strings = ctx.docs().strings().ok_or_else(|| {
            error(ErrorCode::Exi, "node construction needs a string pool")
        })?;
        let doc = Document::new(strings);
        Ok(Builder { doc, ctx, host, isolated: Vec::new() })
    }

    /// Stores the finished tree, whose top node is `id`.
    fn finish(self, id: NodeId, fragment: bool) -> Sequence {
        let base = self.ctx.static_context().base_uri();
        let detached = Detached {
            holder: false,
            isolated: self.isolated,
            types: Default::default(),
        };
        let docs = self.ctx.docs();
        let doc = docs.store_detached(self.doc, fragment, base, detached);
        Sequence::from(Node::dom(doc, id))
    }

    /// An attribute with no element. The element that declares its
    /// prefix is hidden.
    fn lone_attribute(
        mut self,
        name: OwnedName,
        value: &str,
    ) -> Result<Sequence> {
        let root = self.doc.new_element(FRAGMENT)?;
        self.doc.set_root(root)?;
        let (id, _) = self.attach(root, &name, value)?;
        let docs = self.ctx.docs();
        let holder = Detached {
            holder: true,
            isolated: Vec::new(),
            types: Default::default(),
        };
        let doc = docs.store_detached(self.doc, false, None, holder);
        Ok(Sequence::from(Node::dom(doc, id)))
    }

    /// Adds an attribute, declaring a prefix for its name if needed.
    fn attach(
        &mut self,
        el: NodeId,
        name: &OwnedName,
        value: &str,
    ) -> Result<(NodeId, bool)> {
        let (prefix, uri) = binding(name);
        let mut chosen = String::from(prefix);
        let mut synthesized = false;
        if uri == XML_NS {
            chosen = "xml".into();
        } else if !uri.is_empty() {
            let usable = !prefix.is_empty()
                && (self.lookup(el, prefix) == uri
                    || !self.declares(el, prefix));
            if !usable {
                chosen = self.prefix_for(el, uri);
            }
            if self.lookup(el, &chosen) != uri {
                self.declare(el, &chosen, uri)?;
                synthesized = true;
            }
        }
        let n = name.as_name();
        let name = OwnedName::new(n.uri(), n.local_name());
        let name =
            if chosen.is_empty() { name } else { name.with_prefix(&chosen) };
        let attr = self.doc.new_attribute(name.as_name(), value)?;
        self.doc.attach_attribute(el, attr)?;
        Ok((attr, synthesized))
    }

    fn declare(&mut self, el: NodeId, prefix: &str, uri: &str) -> Result<()> {
        if prefix == "xml" {
            return Ok(());
        }
        let prefix = (!prefix.is_empty()).then_some(prefix);
        Ok(self.doc.declare_ns(el, prefix, uri)?)
    }

    /// The URI in scope at `el` for `prefix`, empty for none.
    fn lookup(&self, el: NodeId, prefix: &str) -> &str {
        let mut cur = Some(el);
        while let Some(e) = cur {
            for (p, u) in self.doc.namespaces(e) {
                if p.unwrap_or("") == prefix {
                    return u;
                }
            }
            if self.isolated.contains(&e) {
                break;
            }
            cur = self.doc.parent(e);
        }
        ""
    }

    /// Whether `el` itself declares `prefix`.
    fn declares(&self, el: NodeId, prefix: &str) -> bool {
        self.doc.namespaces(el).iter().any(|(p, _)| p.unwrap_or("") == prefix)
    }

    fn open<'s>(
        &mut self,
        name: OwnedName,
        parent: Option<NodeId>,
        own: &[(Box<str>, Box<str>)],
        scope: &'s Scope,
    ) -> Result<Open<'s>> {
        let node = self.doc.new_element(name.as_name())?;
        if let Some(parent) = parent {
            self.doc.append_child(parent, node)?;
        }
        for (prefix, uri) in own {
            self.declare(node, prefix, uri)?;
        }
        Ok(Open {
            node,
            name: Some(name),
            scope,
            top: parent.is_none(),
            namespaces: Vec::new(),
            attributes: Vec::new(),
            isolate: !scope.inherit,
            synthesized: false,
            started: false,
            closed: false,
            text: String::new(),
        })
    }

    /// Writes the namespaces and attributes collected so far.
    fn start(&mut self, open: &mut Open<'_>) -> Result<()> {
        if core::mem::replace(&mut open.started, true) {
            return Ok(());
        }
        let el = open.node;
        let Some(name) = &open.name else { return Ok(()) };
        if open.isolate {
            self.isolated.push(el);
        }
        let (mut own_prefix, own_uri) = binding(name);
        let renamed;
        for (prefix, uri) in &open.namespaces {
            let mine = &**prefix == own_prefix && &**uri != own_uri;
            let clash = (mine && own_prefix.is_empty())
                || (self.declares(el, prefix)
                    && self.lookup(el, prefix) != &**uri);
            if clash {
                return Err(error(
                    ErrorCode::Xqdy0102,
                    "conflicting namespace bindings",
                ));
            }
            self.declare(el, prefix, uri)?;
        }
        if open.top || open.isolate {
            for (prefix, uri) in open.scope.outer.iter() {
                let mine = &**prefix == own_prefix;
                if !mine && !uri.is_empty() && !self.declares(el, prefix) {
                    self.declare(el, prefix, uri)?;
                }
            }
        }
        if own_uri != XML_NS && self.lookup(el, own_prefix) != own_uri {
            if self.declares(el, own_prefix) {
                // A namespace node took the element's prefix.
                renamed = self.prefix_for(el, own_uri);
                own_prefix = &renamed;
            }
            if self.lookup(el, own_prefix) != own_uri {
                self.declare(el, own_prefix, own_uri)?;
                open.synthesized = true;
            }
        }
        for (name, value) in core::mem::take(&mut open.attributes) {
            let (_, syn) = self.attach(el, &name, &value)?;
            open.synthesized |= syn;
        }
        Ok(())
    }

    /// A prefix bound to `uri` at `el`, or one that is free.
    fn prefix_for(&self, el: NodeId, uri: &str) -> String {
        let mut cur = Some(el);
        while let Some(e) = cur {
            for (p, u) in self.doc.namespaces(e) {
                if let Some(p) = p {
                    if u == uri && self.lookup(el, p) == uri {
                        return p.into();
                    }
                }
            }
            if self.isolated.contains(&e) {
                break;
            }
            cur = self.doc.parent(e);
        }
        let mut n = 0;
        loop {
            let p = format!("ns{n}");
            if self.lookup(el, &p).is_empty() {
                return p;
            }
            n += 1;
        }
    }

    fn add_attribute(
        &self,
        open: &mut Open<'_>,
        name: OwnedName,
        value: String,
    ) -> Result<()> {
        if open.attributes.iter().any(|(n, _)| n.as_name() == name.as_name()) {
            return Err(error(
                ErrorCode::Xqdy0025,
                "an element has two attributes of one name",
            ));
        }
        open.attributes.push((name, value));
        Ok(())
    }

    /// Adds the value of one enclosed expression.
    fn add(&mut self, open: &mut Open<'_>, value: &Sequence) -> Result<()> {
        let ctx = self.ctx;
        let mut after_atomic = false;
        flatten(value, &mut |item| {
            let atomic = matches!(item, Item::Atomic(_));
            match item {
                Item::Atomic(a) => {
                    if after_atomic {
                        open.text.push(' ');
                    }
                    open.text.push_str(&a.to_xpath_string());
                    open.closed = true;
                }
                Item::Node(node) => self.add_node(open, node, ctx)?,
                _ => {
                    return Err(error(
                        ErrorCode::Xqty0105,
                        "a function or map in element content",
                    ));
                }
            }
            after_atomic = atomic;
            Ok(())
        })
    }

    fn add_node(
        &mut self,
        open: &mut Open<'_>,
        node: &Node,
        ctx: &DynamicContext<'_, 'g>,
    ) -> Result<()> {
        let misplaced = |open: &Open<'_>| {
            if open.name.is_none() {
                return Err(error(
                    ErrorCode::Xpty0004,
                    "a document has no attributes or namespaces",
                ));
            }
            if open.closed {
                return Err(error(
                    ErrorCode::Xqty0024,
                    "an attribute or namespace after other content",
                ));
            }
            Ok(())
        };
        let (doc, id) = match node {
            Node::Dom { doc, id } => (*doc, *id),
            Node::Namespace(ns) => {
                misplaced(open)?;
                let prefix = ns.prefix().unwrap_or("");
                let same =
                    open.namespaces.iter().find(|(p, _)| &**p == prefix);
                match same {
                    Some((_, uri)) if &**uri != ns.uri() => {
                        return Err(error(
                            ErrorCode::Xqdy0102,
                            "conflicting namespace bindings",
                        ));
                    }
                    Some(_) => {}
                    None => {
                        open.namespaces.push((prefix.into(), ns.uri().into()))
                    }
                }
                return Ok(());
            }
        };
        let view = ctx.view(doc)?;
        match view.kind(id) {
            Some(XdmNodeKind::Attribute) => {
                misplaced(open)?;
                let Some(name) = view.node_name(id) else { return Ok(()) };
                let mut owned = OwnedName::new(name.uri(), name.local_name());
                if let Some(p) = name.prefix() {
                    owned = owned.with_prefix(p);
                }
                return self.add_attribute(open, owned, view.string_value(id));
            }
            Some(XdmNodeKind::Document) => {
                open.closed = true;
                for child in view.children(id) {
                    self.add_child(open, &view, child)?;
                }
            }
            _ => self.add_child(open, &view, id)?,
        }
        Ok(())
    }

    fn add_child(
        &mut self,
        open: &mut Open<'_>,
        view: &TreeView<'_, 'g>,
        id: NodeId,
    ) -> Result<()> {
        open.closed = true;
        if view.kind(id) == Some(XdmNodeKind::Text) {
            open.text.push_str(&view.string_value(id));
            return Ok(());
        }
        self.flush(open)?;
        self.copy(open.node, open.scope, view, id)
    }

    /// Writes the start tag and any text collected since.
    fn flush(&mut self, open: &mut Open<'_>) -> Result<()> {
        self.start(open)?;
        if !open.text.is_empty() {
            let text = self.doc.new_text(&open.text);
            self.doc.append_child(open.node, text)?;
            open.text.clear();
        }
        Ok(())
    }

    fn close(&mut self, mut open: Open<'_>) -> Result<NodeId> {
        self.flush(&mut open)?;
        Ok(open.node)
    }

    /// Copies an element, comment or processing instruction under
    /// `parent`.
    fn copy(
        &mut self,
        parent: NodeId,
        scope: &Scope,
        view: &TreeView<'_, 'g>,
        id: NodeId,
    ) -> Result<()> {
        let element = view.kind(id) == Some(XdmNodeKind::Element);
        // The DOM's own copy knows nothing of isolated elements.
        if element
            && (!scope.preserve || !scope.inherit || view.has_isolated())
        {
            let isolate = !scope.inherit;
            return self.copy_each(parent, scope.preserve, isolate, view, id);
        }
        let copy = self.doc.import(view.document(), id, true)?;
        self.doc.append_child(parent, copy)?;
        if !element {
            return Ok(());
        }
        let mut has_default = false;
        for ns in view.namespace_nodes(id) {
            let prefix = ns.prefix().unwrap_or("");
            has_default |= prefix.is_empty();
            if prefix != "xml" && self.lookup(copy, prefix) != ns.uri() {
                self.declare(copy, prefix, ns.uri())?;
            }
        }
        if !has_default && !self.lookup(parent, "").is_empty() {
            self.undeclare(copy)?;
        }
        Ok(())
    }

    /// Declares `xmlns=""` on the topmost elements in no namespace
    /// that have a default one in scope.
    fn undeclare(&mut self, el: NodeId) -> Result<()> {
        if self.lookup(el, "").is_empty() {
            return Ok(());
        }
        let none = self.doc.name(el).is_some_and(|n| n.uri().is_empty());
        if none {
            return self.declare(el, "", "");
        }
        let children: Vec<_> = self.doc.children(el).collect();
        for child in children {
            if self.doc.kind(child) == exi::dom::NodeKind::Element {
                self.undeclare(child)?;
            }
        }
        Ok(())
    }

    /// Copies an element node by node, either with all its namespaces
    /// or with only those its names use.
    fn copy_each(
        &mut self,
        parent: NodeId,
        preserve: bool,
        isolate: bool,
        view: &TreeView<'_, 'g>,
        id: NodeId,
    ) -> Result<()> {
        let owned = |id| {
            view.node_name(id).map(|n| {
                let name = OwnedName::new(n.uri(), n.local_name());
                match n.prefix() {
                    Some(p) => name.with_prefix(p),
                    None => name,
                }
            })
        };
        let Some(name) = owned(id) else { return Ok(()) };
        let scope = Scope {
            statics: Default::default(),
            outer: Default::default(),
            preserve,
            inherit: !isolate,
        };
        let mut open = self.open(name, Some(parent), &[], &scope)?;
        if preserve {
            open.namespaces = view
                .namespace_nodes(id)
                .iter()
                .map(|n| (n.prefix().unwrap_or("").into(), n.uri().into()))
                .filter(|(p, _): &(Box<str>, _)| &**p != "xml")
                .collect();
        }
        for a in view.attributes(id) {
            if let Some(name) = owned(a) {
                open.attributes.push((name, view.string_value(a)));
            }
        }
        for child in view.children(id) {
            if view.kind(child) == Some(XdmNodeKind::Element) {
                self.flush(&mut open)?;
                let isolate = view.isolated(child);
                self.copy_each(open.node, preserve, isolate, view, child)?;
            } else {
                self.add_child(&mut open, view, child)?;
            }
        }
        self.close(open).map(drop)
    }

    #[cfg(feature = "xquery")]
    fn element(
        &mut self,
        e: &DirElement,
        parent: Option<NodeId>,
        isolate: bool,
        outer: &DynamicContext<'_, 'g>,
    ) -> Result<NodeId> {
        let changed;
        let ctx = if e.namespaces.is_empty() {
            outer
        } else {
            let mut sc = e.scope.statics.as_ref().clone();
            sc.copy_host_tables(outer.static_context());
            changed = outer.clone().with_static(sc);
            &changed
        };
        let mut open =
            self.open(e.name.clone(), parent, &e.namespaces, &e.scope)?;
        open.isolate |= isolate;
        for (name, value) in &e.attributes {
            let value = parts(value, ctx, self.host)?;
            let value = attribute_value(name, value);
            self.add_attribute(&mut open, name.clone(), value)?;
        }
        for c in &e.content {
            match c {
                DirContent::Text(t) => {
                    open.text.push_str(t);
                    open.closed = true;
                }
                DirContent::Expr(expr) => {
                    let value = eval_expr(expr, ctx, self.host)?;
                    self.add(&mut open, &value)?;
                }
                DirContent::Element(child) => {
                    open.closed = true;
                    self.flush(&mut open)?;
                    self.element(
                        child,
                        Some(open.node),
                        open.synthesized,
                        ctx,
                    )?;
                }
                DirContent::Node(n) => {
                    open.closed = true;
                    self.flush(&mut open)?;
                    let id = self.leaf(n, ctx)?;
                    self.doc.append_child(open.node, id)?;
                }
            }
        }
        self.close(open)
    }

    /// Makes a comment or processing instruction.
    fn leaf(
        &mut self,
        n: &NodeConstructor,
        ctx: &DynamicContext<'_, 'g>,
    ) -> Result<NodeId> {
        let host = self.host;
        if n.kind == Constructor::Comment {
            let text = content(n, ctx, host)?;
            if text.contains("--") || text.ends_with('-') {
                return Err(error(
                    ErrorCode::Xqdy0072,
                    "a comment holds '--' or ends in '-'",
                ));
            }
            return Ok(self.doc.new_comment(&text));
        }
        let target = match name_value(n, ctx, host)? {
            Atomic::QName(q) if q.as_name().uri().is_empty() => {
                q.as_name().local_name().into()
            }
            Atomic::String(s)
            | Atomic::DerivedString(s, _)
            | Atomic::UntypedAtomic(s) => String::from(s.trim()),
            Atomic::AnyUri(s) if !ctx.static_context().is_xpath31() => {
                String::from(s.trim())
            }
            _ => {
                return Err(error(
                    ErrorCode::Xpty0004,
                    "a target is an NCName or string",
                ));
            }
        };
        if !ncname(&target) {
            return Err(error(ErrorCode::Xqdy0041, "invalid target"));
        }
        if target.eq_ignore_ascii_case("xml") {
            return Err(error(ErrorCode::Xqdy0064, "a reserved target"));
        }
        let text = content(n, ctx, host)?;
        if text.contains("?>") {
            return Err(error(
                ErrorCode::Xqdy0026,
                "a processing instruction holds '?>'",
            ));
        }
        let text = text.trim_start_matches([' ', '\t', '\r', '\n']);
        Ok(self.doc.new_pi(&target, text))
    }
}
