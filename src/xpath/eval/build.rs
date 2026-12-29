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
use crate::xpath::eval::ncname;
use crate::xpath::eval::run::Cx;
use crate::xpath::eval::work::{Stage, Work};
use crate::xpath::{DynamicContext, Expr, NodeKind, QNameRef};
#[cfg(feature = "xquery")]
use crate::xquery::ast::{DirContent, DirElement, Part};
use crate::{Error, ErrorCode, Result};

pub(crate) mod types;
use types::*;

fn error(code: ErrorCode, message: &'static str) -> Error {
    Error::new(code, message)
}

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
    let mut left: Vec<&Item> = seq.iter().collect();
    left.reverse();
    while let Some(item) = left.pop() {
        let from = left.len();
        match item {
            Item::Array(a) => left.extend(a.members().iter().flatten()),
            Item::JNode(n) => left.extend(n.value().iter()),
            item => f(item)?,
        }
        left[from..].reverse();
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
    ctx: Cx<'a, 'd, 'g>,
    /// Elements that do not inherit namespaces.
    isolated: Vec<NodeId>,
}

/// An element, or a document's container, whose content is being
/// added.
struct Open {
    node: NodeId,
    /// `None` for a document.
    name: Option<OwnedName>,
    scope: Scope,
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

/// A constructor of one node, whose name and content are expressions.
struct Parts<'a> {
    kind: Constructor,
    name: Name<'a>,
    content: Option<&'a Expr>,
    scope: Scope,
    named: Option<Named>,
}

enum Name<'a> {
    None,
    Fixed(OwnedName),
    Computed(&'a Expr),
}

/// The name of a node, once it is known to be valid.
#[derive(Clone)]
enum Named {
    Not,
    Node(OwnedName),
    /// The target of a processing instruction, or a namespace prefix.
    Text(String),
}

/// What a constructor needs next.
enum Wants<'a> {
    Eval(&'a Expr),
    /// Nothing: this is the name and the value of the content.
    Nothing(Named, Sequence),
}

impl<'a> Parts<'a> {
    #[cfg(feature = "xquery")]
    fn new(n: &'a NodeConstructor) -> Self {
        Parts {
            kind: n.kind,
            name: match &n.name {
                None => Name::None,
                Some(ConstructorName::Fixed(name)) => {
                    Name::Fixed(name.clone())
                }
                Some(ConstructorName::Computed(e)) => Name::Computed(e),
            },
            content: n.content.as_ref(),
            scope: n.scope.clone(),
            named: None,
        }
    }

    /// Takes the value of the last expression, or `None` to start.
    fn next(
        &mut self,
        mut value: Option<Sequence>,
        ctx: &DynamicContext<'_, '_>,
    ) -> Result<Wants<'a>> {
        let named = match &self.named {
            Some(named) => named.clone(),
            None => {
                if let (None, Name::Computed(e)) = (&value, &self.name) {
                    return Ok(Wants::Eval(e));
                }
                let named = self.checked_name(value.take(), ctx)?;
                self.named = Some(named.clone());
                named
            }
        };
        Ok(match (self.content, value) {
            (Some(content), None) => Wants::Eval(content),
            (_, value) => Wants::Nothing(named, value.unwrap_or_default()),
        })
    }

    fn checked_name(
        &self,
        value: Option<Sequence>,
        ctx: &DynamicContext<'_, '_>,
    ) -> Result<Named> {
        Ok(match self.kind {
            Constructor::Document
            | Constructor::Text
            | Constructor::Comment => Named::Not,
            Constructor::Element => {
                Named::Node(self.element_name(value, ctx)?)
            }
            Constructor::Attribute => {
                Named::Node(self.attribute_name(value, ctx)?)
            }
            Constructor::ProcessingInstruction => {
                Named::Text(self.target(value, ctx)?)
            }
            Constructor::Namespace => Named::Text(self.prefix(value, ctx)?),
        })
    }

    /// The one atomic value a name expression gives.
    fn name_value(
        &self,
        value: Option<Sequence>,
        ctx: &DynamicContext<'_, '_>,
    ) -> Result<Atomic> {
        match (&self.name, value) {
            (Name::Fixed(name), _) => Ok(Atomic::QName(name.clone())),
            (Name::Computed(_), Some(value)) => {
                crate::xpath::eval::single_atomic(&value, ctx)
            }
            _ => Err(error(ErrorCode::Xpst0003, "a constructor needs a name")),
        }
    }

    fn qname(
        &self,
        default_ns: &str,
        value: Option<Sequence>,
        ctx: &DynamicContext<'_, '_>,
    ) -> Result<OwnedName> {
        let text = match self.name_value(value, ctx)? {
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
        let resolved =
            self.scope.statics.eqname(text, default_ns).ok_or_else(bad)?;
        if text.starts_with("Q{")
            && resolved.uri().bytes().any(|b| b.is_ascii_whitespace())
        {
            let uri = crate::xdm::lexical::normalize_space(resolved.uri());
            return Ok(OwnedName::new(&uri, resolved.local_name()));
        }
        Ok(resolved.to_owned())
    }

    fn element_name(
        &self,
        value: Option<Sequence>,
        ctx: &DynamicContext<'_, '_>,
    ) -> Result<OwnedName> {
        let default_ns = self.scope.statics.default_element_namespace();
        let name = self.qname(default_ns, value, ctx)?;
        let (prefix, uri) = binding(&name);
        if prefix == "xmlns"
            || uri == XMLNS_NS
            || (prefix == "xml") != (uri == XML_NS)
        {
            return Err(error(ErrorCode::Xqdy0096, "a reserved element name"));
        }
        Ok(name)
    }

    fn attribute_name(
        &self,
        value: Option<Sequence>,
        ctx: &DynamicContext<'_, '_>,
    ) -> Result<OwnedName> {
        let name = self.qname("", value, ctx)?;
        let (prefix, uri) = binding(&name);
        let xmlns = uri.is_empty() && name.as_name().local_name() == "xmlns";
        if prefix == "xmlns"
            || uri == XMLNS_NS
            || xmlns
            || (prefix == "xml" && uri != XML_NS)
            || (uri == XML_NS && !matches!(prefix, "xml" | ""))
        {
            return Err(error(
                ErrorCode::Xqdy0044,
                "a reserved attribute name",
            ));
        }
        Ok(name)
    }

    /// The prefix of a namespace constructor.
    fn prefix(
        &self,
        value: Option<Sequence>,
        ctx: &DynamicContext<'_, '_>,
    ) -> Result<String> {
        let prefix = match (&self.name, value) {
            (Name::Fixed(name), _) => name.as_name().local_name().into(),
            (Name::Computed(_), Some(value)) => {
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
            _ => String::new(),
        };
        if !prefix.is_empty() && !ncname(&prefix) {
            return Err(error(
                ErrorCode::Xqdy0074,
                "invalid namespace prefix",
            ));
        }
        Ok(prefix)
    }

    /// The target of a processing instruction.
    fn target(
        &self,
        value: Option<Sequence>,
        ctx: &DynamicContext<'_, '_>,
    ) -> Result<String> {
        let target: String = match self.name_value(value, ctx)? {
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
        Ok(target)
    }
}

/// A constructor that is not inside a direct one.
pub(crate) struct One<'a, 'd, 'g> {
    parts: Parts<'a>,
    cx: Cx<'a, 'd, 'g>,
}

impl<'a, 'd, 'g> One<'a, 'd, 'g> {
    #[cfg(feature = "xquery")]
    pub(crate) fn new(n: &'a NodeConstructor, cx: Cx<'a, 'd, 'g>) -> Self {
        One { parts: Parts::new(n), cx }
    }
}

impl<'a, 'd, 'g> Work<'a, 'd, 'g> for One<'a, 'd, 'g> {
    fn next(&mut self, value: Option<Sequence>) -> Result<Stage<'a, 'd, 'g>> {
        Ok(match self.parts.next(value, &self.cx)? {
            Wants::Eval(e) => Stage::Eval(e, self.cx.clone()),
            Wants::Nothing(named, value) => {
                let scope = &self.parts.scope;
                let kind = self.parts.kind;
                Stage::Done(node(kind, named, &value, scope, &self.cx)?)
            }
        })
    }
}

fn node(
    kind: Constructor,
    named: Named,
    value: &Sequence,
    scope: &Scope,
    cx: &Cx<'_, '_, '_>,
) -> Result<Sequence> {
    let mut b = Builder::new(cx.clone())?;
    let id = match (kind, named) {
        (Constructor::Element, Named::Node(name)) => {
            let mut open = b.open(name, None, &[], scope)?;
            b.add(&mut open, value)?;
            b.close(open)?
        }
        (Constructor::Document, _) => {
            let root = b.doc.new_element(FRAGMENT)?;
            let mut open = Open {
                node: root,
                name: None,
                scope: scope.clone(),
                top: true,
                namespaces: Vec::new(),
                attributes: Vec::new(),
                started: true,
                isolate: false,
                synthesized: false,
                closed: false,
                text: String::new(),
            };
            b.add(&mut open, value)?;
            b.close(open)?;
            b.doc.set_root(root)?;
            let id = b.doc.document_node();
            return Ok(b.finish(id, true));
        }
        (Constructor::Attribute, Named::Node(name)) => {
            let value = attribute_value(&name, joined(value, cx)?);
            return b.lone_attribute(name, &value);
        }
        (Constructor::Text, _) => {
            let atoms = cx.docs().atomize_sequence(value, cx.atomization())?;
            if atoms.is_empty() {
                return Ok(Sequence::empty());
            }
            b.doc.new_text(&joined(value, cx)?)
        }
        (Constructor::Namespace, Named::Text(prefix)) => {
            return namespace(&prefix, &joined(value, cx)?, b);
        }
        (_, named) => b.leaf(named, &joined(value, cx)?)?,
    };
    Ok(b.finish(id, false))
}

/// A computed constructor of XPath 4.0 §4.13.2.
pub(crate) fn computed<'a, 'd, 'g>(
    kind: NodeKind,
    name: &'a Option<alloc::sync::Arc<Expr>>,
    content: &'a Option<alloc::sync::Arc<Expr>>,
    ctx: Cx<'a, 'd, 'g>,
) -> Result<One<'a, 'd, 'g>> {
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
            Name::Fixed(full.with_prefix(prefix))
        }
        Some(e) => Name::Computed(e),
        None => Name::None,
    };
    let parts = Parts {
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
        content: content.as_deref(),
        named: None,
        scope: Scope {
            statics: alloc::sync::Arc::new(statics),
            outer: alloc::sync::Arc::default(),
            preserve: true,
            inherit: true,
        },
    };
    Ok(One { parts, cx: ctx })
}

/// The prefix, empty for none, and URI of a name.
fn binding(name: &OwnedName) -> (&str, &str) {
    let n = name.as_name();
    (n.prefix().unwrap_or(""), n.uri())
}

/// Normalizes the value of `xml:id`.
fn attribute_value(name: &OwnedName, value: String) -> String {
    if !name.as_name().is(XML_NS, "id") {
        return value;
    }
    crate::xdm::lexical::normalize_space(&value)
}

/// A namespace node belongs to an element, so a new one gets an
/// element of its own.
fn namespace(
    prefix: &str,
    uri: &str,
    mut b: Builder<'_, '_, '_>,
) -> Result<Sequence> {
    if uri.is_empty()
        || prefix == "xmlns"
        || uri == XMLNS_NS
        || (prefix == "xml") != (uri == XML_NS)
    {
        return Err(error(ErrorCode::Xqdy0101, "invalid namespace binding"));
    }
    let id = b.doc.new_element(FRAGMENT)?;
    let holder = Detached { holder: true, ..Default::default() };
    let doc = b.ctx.docs().store_detached(b.doc, false, None, holder);
    let prefix = (!prefix.is_empty()).then_some(prefix);
    Ok(Sequence::from(Node::namespace(doc, id, prefix, uri)))
}

impl<'a, 'd, 'g> Builder<'a, 'd, 'g> {
    fn new(ctx: Cx<'a, 'd, 'g>) -> Result<Self> {
        let strings = ctx.docs().strings().ok_or_else(|| {
            error(ErrorCode::Exi, "node construction needs a string pool")
        })?;
        let doc = Document::new(strings);
        Ok(Builder { doc, ctx, isolated: Vec::new() })
    }

    /// Stores the finished tree, whose top node is `id`.
    fn finish(self, id: NodeId, fragment: bool) -> Sequence {
        let base = self.ctx.static_context().base_uri();
        let detached =
            Detached { isolated: self.isolated, ..Default::default() };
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
        let holder = Detached { holder: true, ..Default::default() };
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

    fn open(
        &mut self,
        name: OwnedName,
        parent: Option<NodeId>,
        own: &[(Box<str>, Box<str>)],
        scope: &Scope,
    ) -> Result<Open> {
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
            scope: scope.clone(),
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
    fn start(&mut self, open: &mut Open) -> Result<()> {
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
        open: &mut Open,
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
    fn add(&mut self, open: &mut Open, value: &Sequence) -> Result<()> {
        let ctx = &self.ctx.clone();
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
        open: &mut Open,
        node: &Node,
        ctx: &DynamicContext<'_, 'g>,
    ) -> Result<()> {
        let misplaced = |open: &Open| {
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
        open: &mut Open,
        view: &TreeView<'_, 'g>,
        id: NodeId,
    ) -> Result<()> {
        open.closed = true;
        if view.kind(id) == Some(XdmNodeKind::Text) {
            open.text.push_str(&view.string_value(id));
            return Ok(());
        }
        self.flush(open)?;
        self.copy(open.node, &open.scope, view, id)
    }

    /// Writes the start tag and any text collected since.
    fn flush(&mut self, open: &mut Open) -> Result<()> {
        self.start(open)?;
        if !open.text.is_empty() {
            let text = self.doc.new_text(&open.text);
            self.doc.append_child(open.node, text)?;
            open.text.clear();
        }
        Ok(())
    }

    fn close(&mut self, mut open: Open) -> Result<NodeId> {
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
        let mut left = Vec::from([el]);
        while let Some(el) = left.pop() {
            if self.lookup(el, "").is_empty() {
                continue;
            }
            if self.doc.name(el).is_some_and(|n| n.uri().is_empty()) {
                self.declare(el, "", "")?;
                continue;
            }
            let children = self.doc.children(el);
            left.extend(children.filter(|&child| {
                self.doc.kind(child) == exi::dom::NodeKind::Element
            }));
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
        let top = self.copy_start(parent, preserve, isolate, view, id)?;
        let mut open: Vec<_> = top.into_iter().collect();
        while let Some((element, children)) = open.last_mut() {
            let Some(child) = children.next() else {
                if let Some((element, _)) = open.pop() {
                    self.close(element)?;
                }
                continue;
            };
            match view.kind(child) {
                Some(XdmNodeKind::Element) => {
                    self.flush(element)?;
                    let parent = element.node;
                    let isolate = view.isolated(child);
                    open.extend(
                        self.copy_start(
                            parent, preserve, isolate, view, child,
                        )?,
                    );
                }
                Some(XdmNodeKind::Text) => {
                    element.text.push_str(&view.string_value(child));
                }
                _ => {
                    self.flush(element)?;
                    let copy =
                        self.doc.import(view.document(), child, true)?;
                    self.doc.append_child(element.node, copy)?;
                }
            }
        }
        Ok(())
    }

    /// Starts the copy of an element. Gives its children too.
    fn copy_start(
        &mut self,
        parent: NodeId,
        preserve: bool,
        isolate: bool,
        view: &TreeView<'_, 'g>,
        id: NodeId,
    ) -> Result<Option<(Open, alloc::vec::IntoIter<NodeId>)>> {
        let owned = |id| {
            view.node_name(id).map(|n| {
                let name = OwnedName::new(n.uri(), n.local_name());
                match n.prefix() {
                    Some(p) => name.with_prefix(p),
                    None => name,
                }
            })
        };
        let Some(name) = owned(id) else { return Ok(None) };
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
        let children: Vec<_> = view.children(id).into_iter().collect();
        Ok(Some((open, children.into_iter())))
    }

    /// Makes a comment, or a processing instruction if it has a name.
    fn leaf(&mut self, named: Named, text: &str) -> Result<NodeId> {
        let Named::Text(target) = named else {
            if text.contains("--") || text.ends_with('-') {
                return Err(error(
                    ErrorCode::Xqdy0072,
                    "a comment holds '--' or ends in '-'",
                ));
            }
            return Ok(self.doc.new_comment(text));
        };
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

/// A direct element constructor, with those directly inside it.
#[cfg(feature = "xquery")]
pub(crate) struct Elements<'a, 'd, 'g> {
    top: &'a DirElement,
    cx: Cx<'a, 'd, 'g>,
    builder: Option<Builder<'a, 'd, 'g>>,
    /// The elements that are not complete, outermost first.
    open: Vec<Making<'a, 'd, 'g>>,
}

#[cfg(feature = "xquery")]
struct Making<'a, 'd, 'g> {
    element: &'a DirElement,
    open: Open,
    cx: Cx<'a, 'd, 'g>,
    /// The attribute that is next, and how much there is of it.
    attribute: usize,
    part: usize,
    value: String,
    /// The part of the content that is next.
    content: usize,
    /// The comment or processing instruction there.
    leaf: Option<Parts<'a>>,
}

#[cfg(feature = "xquery")]
impl<'a, 'd, 'g> Making<'a, 'd, 'g> {
    fn new(
        b: &mut Builder<'a, 'd, 'g>,
        e: &'a DirElement,
        parent: Option<NodeId>,
        isolate: bool,
        outer: &Cx<'a, 'd, 'g>,
    ) -> Result<Self> {
        let cx = if e.namespaces.is_empty() {
            outer.clone()
        } else {
            let mut sc = e.scope.statics.as_ref().clone();
            sc.copy_host_tables(outer.static_context());
            Cx::from((**outer).clone().with_static(sc))
        };
        let mut open =
            b.open(e.name.clone(), parent, &e.namespaces, &e.scope)?;
        open.isolate |= isolate;
        Ok(Making {
            element: e,
            open,
            cx,
            attribute: 0,
            part: 0,
            value: String::new(),
            content: 0,
            leaf: None,
        })
    }

    /// Goes on until an expression is needed, an element starts inside
    /// this one, or this one is complete.
    fn next(
        &mut self,
        mut value: Option<Sequence>,
        b: &mut Builder<'a, 'd, 'g>,
    ) -> Result<Made<'a>> {
        while let Some((name, parts)) =
            self.element.attributes.get(self.attribute)
        {
            if let Some(value) = value.take() {
                self.value.push_str(&joined(&value, &self.cx)?);
            }
            let Some(part) = parts.get(self.part) else {
                let value = core::mem::take(&mut self.value);
                let value = attribute_value(name, value);
                b.add_attribute(&mut self.open, name.clone(), value)?;
                self.attribute += 1;
                self.part = 0;
                continue;
            };
            self.part += 1;
            match part {
                Part::Text(t) => self.value.push_str(t),
                Part::Expr(e) => return Ok(Made::Eval(e)),
            }
        }
        while let Some(content) = self.element.content.get(self.content) {
            match content {
                DirContent::Text(t) => {
                    self.open.text.push_str(t);
                    self.open.closed = true;
                }
                DirContent::Expr(e) => match value.take() {
                    Some(value) => b.add(&mut self.open, &value)?,
                    None => return Ok(Made::Eval(e)),
                },
                DirContent::Element(child) => {
                    self.open.closed = true;
                    b.flush(&mut self.open)?;
                    self.content += 1;
                    return Ok(Made::Start(child));
                }
                DirContent::Node(n) => {
                    let leaf = self.leaf.get_or_insert_with(|| Parts::new(n));
                    match leaf.next(value.take(), &self.cx)? {
                        Wants::Eval(e) => return Ok(Made::Eval(e)),
                        Wants::Nothing(named, value) => {
                            self.leaf = None;
                            self.open.closed = true;
                            b.flush(&mut self.open)?;
                            let id =
                                b.leaf(named, &joined(&value, &self.cx)?)?;
                            b.doc.append_child(self.open.node, id)?;
                        }
                    }
                }
            }
            self.content += 1;
        }
        Ok(Made::Element)
    }
}

/// What an element needs next.
#[cfg(feature = "xquery")]
enum Made<'a> {
    Eval(&'a Expr),
    /// The element inside it.
    Start(&'a DirElement),
    /// Nothing: it is complete.
    Element,
}

#[cfg(feature = "xquery")]
impl<'a, 'd, 'g> Elements<'a, 'd, 'g> {
    pub(crate) fn new(top: &'a DirElement, cx: Cx<'a, 'd, 'g>) -> Self {
        Elements { top, cx, builder: None, open: Vec::new() }
    }
}

#[cfg(feature = "xquery")]
impl<'a, 'd, 'g> Work<'a, 'd, 'g> for Elements<'a, 'd, 'g> {
    fn next(
        &mut self,
        mut value: Option<Sequence>,
    ) -> Result<Stage<'a, 'd, 'g>> {
        let mut b = match self.builder.take() {
            Some(b) => b,
            None => {
                let mut b = Builder::new(self.cx.clone())?;
                let top =
                    Making::new(&mut b, self.top, None, false, &self.cx)?;
                self.open.push(top);
                b
            }
        };
        while let Some(now) = self.open.last_mut() {
            match now.next(value.take(), &mut b)? {
                Made::Eval(e) => {
                    let cx = now.cx.clone();
                    self.builder = Some(b);
                    return Ok(Stage::Eval(e, cx));
                }
                Made::Start(child) => {
                    let parent = Some(now.open.node);
                    let isolate = now.open.synthesized;
                    let inner =
                        Making::new(&mut b, child, parent, isolate, &now.cx)?;
                    self.open.push(inner);
                }
                Made::Element => {
                    let Some(made) = self.open.pop() else { break };
                    let id = b.close(made.open)?;
                    if self.open.is_empty() {
                        return Ok(Stage::Done(b.finish(id, false)));
                    }
                }
            }
        }
        Ok(Stage::Done(Sequence::empty()))
    }
}
