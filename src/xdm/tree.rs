// src/xdm/tree.rs
//
// XDM 4.0 tree adapter over exi::dom::Document
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Adapts [`exi::dom::Document`] to the W3C XQuery and XPath Data Model
//! (XDM) 4.0 draft (§2.4 Document Order, §5 Accessors, §6 Nodes).
//!
//! # Key design choices (two-way doors)
//!
//! - **Seven XDM node kinds**: `Doctype` and `EntityReference` are not
//!   XDM nodes and are skipped on axis walks. Namespace nodes are
//!   synthesized from in-scope declarations as [`NamespaceNode`]s.
//! - **Unmerged text nodes**: `exi::dom` in Rust currently leaves
//!   adjacent text nodes separate and allows empty text nodes.
//!   [`TreeView`] treats each contiguous non-empty run of text siblings
//!   as one XDM text node, represented by the first non-empty
//!   [`NodeId`] in the run. Once `exi` merges adjacent text nodes, the
//!   run scan exits after one check.
//! - **Fast name matching**: [`TreeView::global_name`] and
//!   [`TreeView::lookup_name`] expose `exi::GlobalName` integer IDs so
//!   name tests avoid string comparisons.
//! - **Atomization modes**: [`AtomizationMode::Untyped`] is the Basic
//!   XSLT default (every element/attribute/text atomizes to
//!   `xs:untypedAtomic`, matching XML text behavior). Callers can use
//!   [`TreeView::fast_f64`] for zero-parse numeric reads over
//!   `exi::Value`, or opt into [`AtomizationMode::Typed`] to expose
//!   schema-informed EXI types directly.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::{Cell, OnceCell, RefCell};
use core::cmp::Ordering;

use exi::OwnedName;
use exi::dom::{Document, NodeId, NodeKind};
use exi::grammar::{
    GrammarSet,
    informed::{SimpleTypeId, TypeContent, TypeId},
};
use exi::strings::GlobalStrings;
use exi::validate::ValidationResult;
use exi::{GlobalName, Name, Value};

use crate::xdm::atomic::{Atomic, exi_value_to_f64};
use crate::xdm::item::{DocId, Item, NamespaceNode, Node, Sequence};
use crate::{Error, ErrorCode, Result};

const XS_NS: &str = "http://www.w3.org/2001/XMLSchema";
const FN_NS: &str = "http://www.w3.org/2005/xpath-functions";

const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";

/// The seven node kinds of XDM 4.0 (§6).
///
/// ```
/// use exege::xdm::XdmNodeKind;
/// assert_ne!(XdmNodeKind::Element, XdmNodeKind::Attribute);
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum XdmNodeKind {
    Document,
    Element,
    Attribute,
    Namespace,
    ProcessingInstruction,
    Comment,
    Text,
}

/// How [`TreeView::atomize`] interprets typed [`exi::Value`] payloads.
///
/// ```
/// use exege::xdm::AtomizationMode;
/// assert_eq!(AtomizationMode::default(), AtomizationMode::Untyped);
/// ```
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum AtomizationMode {
    /// Basic XSLT semantics: elements, attributes, and text atomize
    /// to `xs:untypedAtomic`.
    #[default]
    Untyped,
    /// Schema-informed EXI semantics: non-`Str` [`exi::Value`]
    /// payloads atomize to their typed XDM atomic values.
    Typed,
}

/// Read-only XDM 4.0 view over a borrowed [`exi::dom::Document`].
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xdm::{AtomizationMode, TreeView, XdmNodeKind};
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let mut doc = Document::new(&strings);
/// let root = doc.new_element("item")?;
/// doc.set_root(root)?;
/// doc.set_attribute_value(root, "qty", exi::OwnedValue::Int(3))?;
/// let view = TreeView::new(&doc);
/// assert_eq!(view.kind(root), Some(XdmNodeKind::Element));
/// let attr = doc.attribute_node(root, "qty").unwrap();
/// assert_eq!(view.fast_f64(attr)?, 3.0);
/// assert_eq!(
///     view.atomize(attr, AtomizationMode::Typed)?,
///     [exege::xdm::Atomic::integer(3)]
/// );
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
#[derive(Copy, Clone)]
pub struct TreeView<'d, 'g> {
    pub(crate) base_uri: Option<&'d str>,
    doc: &'d Document<'g>,
    doc_id: DocId,
    pub(crate) fragment: bool,
    detached: Option<&'d Detached>,
}

impl<'d, 'g> TreeView<'d, 'g> {
    /// Wraps `doc` with `DocId(0)`.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{DocId, TreeView};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let doc = Document::new(&strings);
    /// assert_eq!(TreeView::new(&doc).doc_id(), DocId(0));
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn new(doc: &'d Document<'g>) -> Self {
        TreeView::with_doc_id(doc, DocId(0))
    }

    /// Wraps `doc` with an explicit [`DocId`].
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{DocId, TreeView};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let doc = Document::new(&strings);
    /// assert_eq!(TreeView::with_doc_id(&doc, DocId(5)).doc_id(), DocId(5));
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn with_doc_id(doc: &'d Document<'g>, doc_id: DocId) -> Self {
        TreeView {
            doc,
            doc_id,
            fragment: false,
            detached: None,
            base_uri: doc.url(),
        }
    }

    /// Returns the underlying [`exi::dom::Document`].
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::TreeView;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let doc = Document::new(&strings);
    /// assert!(core::ptr::eq(TreeView::new(&doc).document(), &doc));
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn document(&self) -> &'d Document<'g> {
        self.doc
    }

    /// Returns this view's [`DocId`].
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{DocId, TreeView};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let doc = Document::new(&strings);
    /// assert_eq!(TreeView::new(&doc).doc_id(), DocId(0));
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn doc_id(&self) -> DocId {
        self.doc_id
    }

    /// Returns the document root node id.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{TreeView, XdmNodeKind};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let doc = Document::new(&strings);
    /// let view = TreeView::new(&doc);
    /// assert_eq!(view.kind(view.document_node()), Some(XdmNodeKind::Document));
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn document_node(&self) -> NodeId {
        self.doc.document_node()
    }

    /// Maps a DOM node to its [`XdmNodeKind`], or `None` for non-XDM
    /// nodes (`Doctype`, `EntityReference`).
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{TreeView, XdmNodeKind};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let dtd = doc.set_doctype(exi::Doctype {
    ///     name: "root",
    ///     public_id: "",
    ///     system_id: "",
    ///     text: "",
    /// });
    /// let comment = doc.new_comment("note");
    /// let view = TreeView::new(&doc);
    /// assert_eq!(view.kind(dtd), None);
    /// assert_eq!(view.kind(comment), Some(XdmNodeKind::Comment));
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn kind(&self, id: NodeId) -> Option<XdmNodeKind> {
        match self.doc.kind(id) {
            NodeKind::Document => Some(XdmNodeKind::Document),
            NodeKind::Element => Some(XdmNodeKind::Element),
            NodeKind::Attribute => Some(XdmNodeKind::Attribute),
            NodeKind::Text => Some(XdmNodeKind::Text),
            NodeKind::Comment => Some(XdmNodeKind::Comment),
            NodeKind::ProcessingInstruction => {
                Some(XdmNodeKind::ProcessingInstruction)
            }
            NodeKind::EntityReference | NodeKind::Doctype => None,
        }
    }

    /// Returns the XDM `dm:node-name` of an element, attribute, or
    /// processing instruction.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::TreeView;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let el = doc.new_element(("urn:ex", "entry"))?;
    /// let pi = doc.new_pi("target", "data");
    /// let txt = doc.new_text("hello");
    /// let view = TreeView::new(&doc);
    /// assert!(view.node_name(el).unwrap().is("urn:ex", "entry"));
    /// assert!(view.node_name(pi).unwrap().is("", "target"));
    /// assert!(view.node_name(txt).is_none());
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn node_name(&self, id: NodeId) -> Option<Name<'d>> {
        match self.doc.kind(id) {
            NodeKind::Element | NodeKind::Attribute => {
                let name = self.doc.name(id)?;
                // Nothing declares the prefix of the xml namespace.
                if name.prefix().is_none() && name.uri() == XML_NS {
                    return Some(name.with_prefix("xml"));
                }
                Some(name)
            }
            NodeKind::ProcessingInstruction => {
                Some(Name::local(self.doc.node_name(id)))
            }
            _ => None,
        }
    }

    /// Returns the interned [`exi::GlobalName`] for integer matching.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::TreeView;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element(("urn:ex", "row"))?;
    /// doc.set_root(root)?;
    /// let view = TreeView::new(&doc);
    /// let want = view.lookup_name("urn:ex", "row").unwrap();
    /// assert_eq!(view.global_name(root), Some(want));
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn global_name(&self, id: NodeId) -> Option<GlobalName> {
        self.doc.global_name(id)
    }

    /// Looks up a [`exi::GlobalName`] in the document's string pool.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::TreeView;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let _ = doc.new_element("item")?;
    /// let view = TreeView::new(&doc);
    /// assert!(view.lookup_name("", "item").is_some());
    /// assert!(view.lookup_name("", "absent").is_none());
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn lookup_name(&self, uri: &str, local: &str) -> Option<GlobalName> {
        self.doc.lookup_name(uri, local)
    }

    fn text_run_bounds(&self, id: NodeId) -> (NodeId, NodeId) {
        let mut first = id;
        while let Some(prev) = self.doc.prev_sibling(first) {
            if self.doc.kind(prev) == NodeKind::Text {
                first = prev;
            } else {
                break;
            }
        }
        let mut last = id;
        while let Some(next) = self.doc.next_sibling(last) {
            if self.doc.kind(next) == NodeKind::Text {
                last = next;
            } else {
                break;
            }
        }
        (first, last)
    }

    fn node_is_empty_text(&self, id: NodeId) -> bool {
        match self.doc.value(id) {
            Some(Value::Str(s)) => s.is_empty(),
            Some(_) => false,
            None => self.doc.content(id).is_empty(),
        }
    }

    /// Returns the canonical [`NodeId`] for a text node's contiguous
    /// run (the first non-empty text sibling), or `None` if `id` is not
    /// text or the entire run is empty.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::TreeView;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element("root")?;
    /// doc.set_root(root)?;
    /// let t0 = doc.new_text("");
    /// let t1 = doc.new_text("hel");
    /// let t2 = doc.new_text("lo");
    /// doc.append_child(root, t0)?;
    /// doc.append_child(root, t1)?;
    /// doc.append_child(root, t2)?;
    /// let view = TreeView::new(&doc);
    /// assert_eq!(view.canonical_text(t0), Some(t1));
    /// assert_eq!(view.canonical_text(t2), Some(t1));
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn canonical_text(&self, id: NodeId) -> Option<NodeId> {
        if self.doc.kind(id) != NodeKind::Text {
            return None;
        }
        let (first, last) = self.text_run_bounds(id);
        let mut cur = Some(first);
        while let Some(n) = cur {
            if !self.node_is_empty_text(n) {
                return Some(n);
            }
            if n == last {
                break;
            }
            cur = self.doc.next_sibling(n);
        }
        None
    }

    /// Returns the parent node id (`None` for the document node and
    /// detached nodes).
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::TreeView;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element("root")?;
    /// doc.set_root(root)?;
    /// let view = TreeView::new(&doc);
    /// assert_eq!(view.parent(root), Some(view.document_node()));
    /// assert_eq!(view.parent(view.document_node()), None);
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        let parent = self.doc.parent(id)?;
        if self.fragment && Some(parent) == self.doc.root() {
            return Some(self.document_node());
        }
        if self.is_holder() {
            return None;
        }
        Some(parent)
    }

    // The EXI DOM requires a single root. Hide the fragment container
    // from XDM navigation while keeping the real document node.
    pub(crate) fn child_container(&self, id: NodeId) -> NodeId {
        if self.fragment && id == self.document_node() {
            return self.doc.root().unwrap_or(id);
        }
        id
    }

    /// Returns the XDM children of a document or element node.
    ///
    /// Non-XDM nodes (`Doctype`, `EntityReference`) and empty text runs
    /// are omitted, and adjacent text nodes are coalesced to the first
    /// non-empty node in each run.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::TreeView;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element("root")?;
    /// doc.set_root(root)?;
    /// let empty = doc.new_text("");
    /// let a = doc.new_text("foo");
    /// let b = doc.new_text("bar");
    /// let el = doc.new_element("x")?;
    /// doc.append_child(root, empty)?;
    /// doc.append_child(root, a)?;
    /// doc.append_child(root, b)?;
    /// doc.append_child(root, el)?;
    /// let view = TreeView::new(&doc);
    /// assert_eq!(view.children(root), [a, el]);
    /// assert_eq!(view.string_value(a), "foobar");
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn children(&self, id: NodeId) -> Vec<NodeId> {
        self.walk(id, false).collect()
    }

    // Walk the DOM links without a stack. A fragment's hidden
    // container is the physical boundary of the walk.
    pub(crate) fn walk(
        &self,
        id: NodeId,
        deep: bool,
    ) -> impl Iterator<Item = NodeId> + '_ {
        let doc = self.doc;
        let root = self.child_container(id);
        let mut next = match doc.kind(root) {
            NodeKind::Document | NodeKind::Element => doc.first_child(root),
            _ => None,
        };
        let mut emitted_text = false;
        core::iter::from_fn(move || {
            loop {
                let node = next?;
                let kind = doc.kind(node);
                next = if deep && kind == NodeKind::Element {
                    doc.first_child(node)
                } else {
                    None
                };
                let mut cursor = node;
                while next.is_none() {
                    next = doc.next_sibling(cursor);
                    if next.is_some() || !deep {
                        break;
                    }
                    let Some(parent) = doc.parent(cursor) else { break };
                    if parent == root {
                        break;
                    }
                    cursor = parent;
                }
                let visible = match kind {
                    NodeKind::Text => {
                        !emitted_text && !self.node_is_empty_text(node)
                    }
                    NodeKind::Element
                    | NodeKind::Comment
                    | NodeKind::ProcessingInstruction => true,
                    _ => false,
                };
                // Ascending crosses an element boundary, ending a text
                // run.
                emitted_text = cursor == node
                    && kind == NodeKind::Text
                    && (visible || emitted_text);
                if visible {
                    return Some(node);
                }
            }
        })
    }

    /// Returns the attribute nodes of an element node.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::TreeView;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element("root")?;
    /// doc.set_root(root)?;
    /// let attr = doc.set_attribute(root, "id", "1")?;
    /// let view = TreeView::new(&doc);
    /// assert_eq!(view.attributes(root), [attr]);
    /// assert!(view.attributes(attr).is_empty());
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn attributes(&self, id: NodeId) -> Vec<NodeId> {
        if self.doc.kind(id) != NodeKind::Element {
            return Vec::new();
        }
        self.doc.attributes(id).collect()
    }

    /// Returns the in-scope [`NamespaceNode`]s for an element node
    /// (XDM 4.0 §6.2 / §6.6).
    ///
    /// Walks ancestors from `id` upward, keeps the nearest declaration
    /// for each prefix, omits an undeclared default namespace (`""`),
    /// and always includes `xml`.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::TreeView;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element(("urn:default", "root"))?;
    /// doc.set_root(root)?;
    /// doc.declare_ns(root, Some("p"), "urn:outer")?;
    /// let child = doc.new_element("child")?;
    /// doc.append_child(root, child)?;
    /// // `child` is in no namespace, so appending it under `root`
    /// // already declares `xmlns=""` to undeclare `urn:default`.
    /// doc.declare_ns(child, Some("p"), "urn:inner")?;
    /// let view = TreeView::new(&doc);
    /// let nss = view.namespace_nodes(child);
    /// assert!(nss.iter().any(|n| n.prefix() == Some("p") && n.uri() == "urn:inner"));
    /// assert!(nss.iter().any(|n| n.prefix() == Some("xml")));
    /// assert!(nss.iter().all(|n| n.prefix().is_some()));
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn namespace_nodes(&self, id: NodeId) -> Vec<NamespaceNode> {
        if self.doc.kind(id) != NodeKind::Element {
            return Vec::new();
        }
        let mut seen: Vec<Option<&str>> = Vec::new();
        let mut out: Vec<NamespaceNode> = Vec::new();
        let mut cur = Some(id);
        while let Some(el) = cur {
            if self.doc.kind(el) != NodeKind::Element {
                break;
            }
            for (prefix, uri) in self.doc.namespaces(el) {
                if !seen.contains(&prefix) {
                    seen.push(prefix);
                    if !uri.is_empty() {
                        out.push(NamespaceNode::new(
                            self.doc_id,
                            id,
                            prefix,
                            uri,
                        ));
                    }
                }
            }
            if self.isolated(el) {
                break;
            }
            cur = self.parent(el);
        }
        if !seen.contains(&Some("xml")) {
            out.push(NamespaceNode::new(self.doc_id, id, Some("xml"), XML_NS));
        }
        out
    }

    pub(crate) fn is_holder(&self) -> bool {
        self.detached.is_some_and(|d| d.holder)
    }

    /// The view of a tree not stored yet.
    #[cfg(feature = "xslt")]
    pub(crate) fn with_detached(mut self, detached: &'d Detached) -> Self {
        self.detached = Some(detached);
        self
    }

    pub(crate) fn has_isolated(&self) -> bool {
        self.detached.is_some_and(|d| !d.isolated.is_empty())
    }

    /// Whether an element does not inherit its parent's namespaces.
    pub(crate) fn isolated(&self, el: NodeId) -> bool {
        self.detached.is_some_and(|d| d.isolated.contains(&el))
    }

    /// Returns the XDM `dm:string-value` of `id`.
    ///
    /// For text nodes, concatenates the entire contiguous run of text
    /// siblings so unmerged `exi::dom` text nodes behave as one.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::TreeView;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element("p")?;
    /// doc.set_root(root)?;
    /// let t1 = doc.new_text("hello ");
    /// let t2 = doc.new_text("world");
    /// doc.append_child(root, t1)?;
    /// doc.append_child(root, t2)?;
    /// let view = TreeView::new(&doc);
    /// assert_eq!(view.string_value(t1), "hello world");
    /// assert_eq!(view.string_value(t2), "hello world");
    /// assert_eq!(view.string_value(root), "hello world");
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn string_value(&self, id: NodeId) -> String {
        if self.doc.kind(id) != NodeKind::Text {
            let value = self.doc.content(id);
            // xml:id §4 applies ID whitespace normalization even on
            // untyped documents.
            if self.doc.kind(id) == NodeKind::Attribute
                && self.doc.name(id).is_some_and(|q| q.is(XML_NS, "id"))
            {
                return super::lexical::normalize_space(&value);
            }
            return value;
        }
        let (first, last) = self.text_run_bounds(id);
        let mut out = String::new();
        let mut cur = Some(first);
        while let Some(n) = cur {
            out.push_str(&self.doc.content(n));
            if n == last {
                break;
            }
            cur = self.doc.next_sibling(n);
        }
        out
    }

    /// Returns the XDM `dm:string-value` of a [`Node`] handle belonging
    /// to this document (`None` if `node` belongs to another `DocId`).
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{DocId, Node, TreeView};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element("root")?;
    /// let ns = Node::namespace(DocId(0), root, Some("p"), "urn:p");
    /// let view = TreeView::new(&doc);
    /// assert_eq!(view.node_string_value(&ns).as_deref(), Some("urn:p"));
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn node_string_value(&self, node: &Node) -> Option<String> {
        if node.doc_id() != self.doc_id {
            return None;
        }
        match node {
            Node::Dom { id, .. } => Some(self.string_value(*id)),
            Node::Namespace(ns) => Some(ns.uri().into()),
        }
    }

    /// Returns the typed [`exi::Value`] backing `id`, when unambiguous.
    ///
    /// - `Text`: only when the text node has no adjacent non-empty text
    ///   sibling.
    /// - `Attribute`: directly from [`Document::value`].
    /// - `Element`: when the element has exactly one child node and
    ///   that child is a text node.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::TreeView;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let el = doc.new_element("price")?;
    /// let val = doc.new_value(exi::OwnedValue::Decimal(exi::Decimal::new(false, 9, 99, 2)));
    /// doc.append_child(el, val)?;
    /// let view = TreeView::new(&doc);
    /// assert!(matches!(view.exi_value(el), Some(exi::Value::Decimal(_))));
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn exi_value(&self, id: NodeId) -> Option<Value<'d>> {
        match self.doc.kind(id) {
            NodeKind::Text => {
                let (first, last) = self.text_run_bounds(id);
                let mut non_empty: Option<NodeId> = None;
                let mut cur = Some(first);
                while let Some(n) = cur {
                    if !self.node_is_empty_text(n) {
                        if non_empty.is_some() {
                            return None;
                        }
                        non_empty = Some(n);
                    }
                    if n == last {
                        break;
                    }
                    cur = self.doc.next_sibling(n);
                }
                self.doc.value(non_empty.unwrap_or(id))
            }
            NodeKind::Attribute => self.doc.value(id),
            NodeKind::Element => {
                let first = self.doc.first_child(id)?;
                if self.doc.next_sibling(first).is_some() {
                    return None;
                }
                if self.doc.kind(first) == NodeKind::Text {
                    self.doc.value(first)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Atomizes a DOM node (`fn:data`) in the selected
    /// [`AtomizationMode`].
    ///
    /// Comments and processing instructions always atomize to
    /// `xs:string`.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{Atomic, AtomizationMode, TreeView};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let el = doc.new_element("n")?;
    /// let v = doc.new_value(exi::OwnedValue::Int(7));
    /// doc.append_child(el, v)?;
    /// let list_attr = doc.set_attribute_value(
    ///     el,
    ///     "nums",
    ///     exi::OwnedValue::List(vec![exi::OwnedValue::Int(1), exi::OwnedValue::Int(2)]),
    /// )?;
    /// let view = TreeView::new(&doc);
    /// assert_eq!(view.atomize(el, AtomizationMode::Untyped)?, [Atomic::untyped("7")]);
    /// assert_eq!(view.atomize(el, AtomizationMode::Typed)?, [Atomic::integer(7)]);
    /// assert_eq!(
    ///     view.atomize(list_attr, AtomizationMode::Typed)?,
    ///     [Atomic::integer(1), Atomic::integer(2)]
    /// );
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn atomize(
        &self,
        id: NodeId,
        mode: AtomizationMode,
    ) -> Result<Vec<Atomic>> {
        match self.doc.kind(id) {
            NodeKind::Comment | NodeKind::ProcessingInstruction => {
                Ok(vec![Atomic::string(&self.string_value(id))])
            }
            NodeKind::Document
            | NodeKind::Element
            | NodeKind::Attribute
            | NodeKind::Text => {
                if self.is_nilled(id) {
                    return Ok(Vec::new());
                }
                if let Some(content) = self.type_content(id) {
                    match content {
                        TypeContent::Empty => return Ok(Vec::new()),
                        TypeContent::ElementOnly => {
                            return Err(Error::new(
                                ErrorCode::Foty0012,
                                "an element of element-only content has \
                                 no typed value",
                            ));
                        }
                        TypeContent::Mixed => {}
                        TypeContent::Simple(ty) => {
                            let text = self.string_value(id);
                            let value = self.schema_value(id, ty, &text, 0);
                            if let Some(value) = value {
                                return Ok(value);
                            }
                        }
                    }
                } else if let Some(tname) = self.type_annotation(id) {
                    let q = tname.as_name();
                    let text = self.string_value(id);
                    let value = if q.uri() == XS_NS {
                        self.builtin_value(id, q.local_name(), &text)
                    } else if q.uri() == FN_NS {
                        let local = match q.local_name() {
                            "numberType" | "finiteNumberType" => "double",
                            "booleanType" => "boolean",
                            "stringType" => "string",
                            _ => "untyped",
                        };
                        self.builtin_value(id, local, &text)
                    } else {
                        self.schema()
                            .and_then(|s| {
                                s.simple_type_id(q.uri(), q.local_name())
                            })
                            .and_then(|ty| self.schema_value(id, ty, &text, 0))
                    };
                    if let Some(value) = value {
                        return Ok(value);
                    }
                }
                if mode == AtomizationMode::Typed {
                    if let Some(val) = self.exi_value(id) {
                        if !matches!(val, Value::Str(_)) {
                            return Atomic::from_exi(val);
                        }
                    }
                }
                Ok(vec![Atomic::untyped(&self.string_value(id))])
            }
            NodeKind::EntityReference | NodeKind::Doctype => {
                Err(Error::new(ErrorCode::Foty0012, "node is not an XDM node"))
            }
        }
    }

    /// Atomizes a [`Node`] handle belonging to this document.
    ///
    /// Namespace nodes always atomize to `xs:string`.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{Atomic, AtomizationMode, DocId, Node, TreeView};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element("root")?;
    /// let ns = Node::namespace(DocId(0), root, Some("p"), "urn:p");
    /// let view = TreeView::new(&doc);
    /// assert_eq!(view.atomize_node(&ns, AtomizationMode::Typed)?, [Atomic::string("urn:p")]);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn atomize_node(
        &self,
        node: &Node,
        mode: AtomizationMode,
    ) -> Result<Vec<Atomic>> {
        if node.doc_id() != self.doc_id {
            return Err(Error::new(
                ErrorCode::Xpty0004,
                "node belongs to a different document",
            ));
        }
        match node {
            Node::Dom { id, .. } => self.atomize(*id, mode),
            Node::Namespace(ns) => Ok(vec![Atomic::string(ns.uri())]),
        }
    }

    /// Zero-parse fast path to read a node as `f64`.
    ///
    /// Reads numeric [`exi::Value`] payloads directly without
    /// formatting and re-parsing strings.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::TreeView;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element("root")?;
    /// let a = doc.set_attribute_value(root, "i", exi::OwnedValue::Int(42))?;
    /// let b = doc.set_attribute(root, "s", "3.5")?;
    /// let view = TreeView::new(&doc);
    /// assert_eq!(view.fast_f64(a)?, 42.0);
    /// assert_eq!(view.fast_f64(b)?, 3.5);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn fast_f64(&self, id: NodeId) -> Result<f64> {
        if let Some(f) = self.exi_value(id).and_then(exi_value_to_f64) {
            return Ok(f);
        }
        Atomic::untyped(&self.string_value(id)).to_f64()
    }

    /// Compares two DOM nodes in XDM 4.0 document order (§2.4).
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use core::cmp::Ordering;
    /// use exege::xdm::TreeView;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element("root")?;
    /// doc.set_root(root)?;
    /// let attr = doc.set_attribute(root, "a", "1")?;
    /// let child = doc.new_child(root, "c", None)?;
    /// let view = TreeView::new(&doc);
    /// assert_eq!(view.compare_order(view.document_node(), root), Ordering::Less);
    /// assert_eq!(view.compare_order(root, attr), Ordering::Less);
    /// assert_eq!(view.compare_order(attr, child), Ordering::Less);
    /// assert_eq!(view.compare_order(child, child), Ordering::Equal);
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn compare_order(&self, a: NodeId, b: NodeId) -> Ordering {
        if a == b {
            return Ordering::Equal;
        }
        if let Some(parent) = self.parent(a) {
            if self.parent(b) == Some(parent) {
                return self.sibling_order(parent, a, b);
            }
        }
        // Align the two depths and climb to the branches below
        // their common ancestor. Detached roots retain NodeId order.
        let depth_a = self.ancestor_iter(a).count();
        let depth_b = self.ancestor_iter(b).count();
        let (mut left, mut right) = (a, b);
        for _ in depth_b..depth_a {
            left = self.parent(left).unwrap();
        }
        for _ in depth_a..depth_b {
            right = self.parent(right).unwrap();
        }
        if left == right {
            return depth_a.cmp(&depth_b);
        }
        while let (Some(pa), Some(pb)) =
            (self.parent(left), self.parent(right))
        {
            if pa == pb {
                return self.sibling_order(pa, left, right);
            }
            (left, right) = (pa, pb);
        }
        left.cmp(&right)
    }

    fn sibling_order(
        &self,
        parent: NodeId,
        step_a: NodeId,
        step_b: NodeId,
    ) -> Ordering {
        let a_attr = self.doc.kind(step_a) == NodeKind::Attribute;
        let b_attr = self.doc.kind(step_b) == NodeKind::Attribute;
        match (a_attr, b_attr) {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (true, true) => {
                for attr in self.doc.attributes(parent) {
                    if attr == step_a {
                        return Ordering::Less;
                    }
                    if attr == step_b {
                        return Ordering::Greater;
                    }
                }
                Ordering::Equal
            }
            (false, false) => {
                // Walk both lists forward. The later sibling reaches
                // the end first, or one cursor reaches the other node.
                let (mut a, mut b) = (step_a, step_b);
                loop {
                    let Some(next) = self.doc.next_sibling(a) else {
                        return Ordering::Greater;
                    };
                    if next == step_b {
                        return Ordering::Less;
                    }
                    a = next;
                    let Some(next) = self.doc.next_sibling(b) else {
                        return Ordering::Less;
                    };
                    if next == step_a {
                        return Ordering::Greater;
                    }
                    b = next;
                }
            }
        }
    }

    /// Compares two [`Node`] handles in XDM 4.0 document order (§2.4).
    ///
    /// Orders by [`DocId`] first. Within a document, namespace nodes
    /// follow their owning element and precede its attributes and
    /// children, ordered by `(prefix, uri)`.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use core::cmp::Ordering;
    /// use exege::xdm::{DocId, Node, TreeView};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element("root")?;
    /// doc.set_root(root)?;
    /// let attr = doc.set_attribute(root, "a", "1")?;
    /// let ns = Node::namespace(DocId(0), root, Some("p"), "urn:p");
    /// let view = TreeView::new(&doc);
    /// assert_eq!(view.compare_nodes(&Node::dom(DocId(0), root), &ns), Ordering::Less);
    /// assert_eq!(view.compare_nodes(&ns, &Node::dom(DocId(0), attr)), Ordering::Less);
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn compare_nodes(&self, a: &Node, b: &Node) -> Ordering {
        if a.doc_id() != b.doc_id() {
            return a.doc_id().cmp(&b.doc_id());
        }
        match (a, b) {
            (Node::Dom { id: ia, .. }, Node::Dom { id: ib, .. }) => {
                self.compare_order(*ia, *ib)
            }
            (Node::Namespace(na), Node::Namespace(nb)) => {
                if na.parent() == nb.parent() {
                    na.prefix()
                        .cmp(&nb.prefix())
                        .then_with(|| na.uri().cmp(nb.uri()))
                } else {
                    self.compare_order(na.parent(), nb.parent())
                }
            }
            (Node::Namespace(ns), Node::Dom { id, .. }) => {
                if *id == ns.parent() {
                    Ordering::Greater
                } else {
                    self.compare_order(ns.parent(), *id)
                }
            }
            (Node::Dom { .. }, Node::Namespace(_)) => {
                self.compare_nodes(b, a).reverse()
            }
        }
    }

    pub(crate) fn ancestor_iter(
        &self,
        id: NodeId,
    ) -> impl Iterator<Item = NodeId> + '_ {
        core::iter::successors(self.parent(id), |&n| self.parent(n))
    }

    /// Returns the ancestors of `id`, nearest first.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::TreeView;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element("root")?;
    /// doc.set_root(root)?;
    /// let child = doc.new_child(root, "child", None)?;
    /// let view = TreeView::new(&doc);
    /// assert_eq!(view.ancestors(child), [root, view.document_node()]);
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn ancestors(&self, id: NodeId) -> Vec<NodeId> {
        self.ancestor_iter(id).collect()
    }

    /// Returns the descendants of `id` in document order.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::TreeView;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element("root")?;
    /// doc.set_root(root)?;
    /// let a = doc.new_child(root, "a", None)?;
    /// let b = doc.new_child(a, "b", None)?;
    /// let c = doc.new_child(root, "c", None)?;
    /// let view = TreeView::new(&doc);
    /// assert_eq!(view.descendants(root), [a, b, c]);
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn descendants(&self, id: NodeId) -> Vec<NodeId> {
        self.walk(id, true).collect()
    }

    /// Returns the following siblings of `id` in document order.
    ///
    /// Attributes always return an empty vector (XPath 4.0 §3.3.2).
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::TreeView;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element("root")?;
    /// doc.set_root(root)?;
    /// let a = doc.new_child(root, "a", None)?;
    /// let b = doc.new_child(root, "b", None)?;
    /// let c = doc.new_child(root, "c", None)?;
    /// let attr = doc.set_attribute(root, "x", "1")?;
    /// let view = TreeView::new(&doc);
    /// assert_eq!(view.following_siblings(a), [b, c]);
    /// assert!(view.following_siblings(attr).is_empty());
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn following_siblings(&self, id: NodeId) -> Vec<NodeId> {
        self.siblings(id, false).collect()
    }

    fn visible_from(
        &self,
        mut cursor: Option<NodeId>,
        reverse: bool,
    ) -> Option<NodeId> {
        while let Some(id) = cursor {
            let mut edge = id;
            match self.doc.kind(id) {
                NodeKind::Text => {
                    if let Some(canon) = self.canonical_text(id) {
                        return Some(canon);
                    }
                    let (first, last) = self.text_run_bounds(id);
                    edge = if reverse { first } else { last };
                }
                NodeKind::Element
                | NodeKind::ProcessingInstruction
                | NodeKind::Comment => return Some(id),
                _ => {}
            }
            cursor = if reverse {
                self.doc.prev_sibling(edge)
            } else {
                self.doc.next_sibling(edge)
            };
        }
        None
    }

    fn adjacent(&self, id: NodeId, reverse: bool) -> Option<NodeId> {
        let (first, last) = if self.doc.kind(id) == NodeKind::Text {
            self.text_run_bounds(id)
        } else {
            (id, id)
        };
        if reverse {
            self.visible_from(self.doc.prev_sibling(first), true)
        } else {
            self.visible_from(self.doc.next_sibling(last), false)
        }
    }

    pub(crate) fn siblings(
        &self,
        id: NodeId,
        reverse: bool,
    ) -> impl Iterator<Item = NodeId> + '_ {
        let mut current = match self.doc.kind(id) {
            NodeKind::Attribute
            | NodeKind::Document
            | NodeKind::Doctype
            | NodeKind::EntityReference => None,
            NodeKind::Text => self.canonical_text(id),
            _ => Some(id),
        }
        .filter(|_| self.parent(id).is_some());
        core::iter::from_fn(move || {
            current = self.adjacent(current?, reverse);
            current
        })
    }

    // Preceding-axis proximity order starts at the deepest last child.
    pub(crate) fn reverse_subtree(
        &self,
        root: NodeId,
    ) -> impl Iterator<Item = NodeId> + '_ {
        let last = move |mut n| {
            while let Some(child) =
                self.visible_from(self.doc.last_child(n), true)
            {
                n = child;
            }
            n
        };
        core::iter::successors(Some(last(root)), move |&id| {
            if id == root {
                return None;
            }
            self.adjacent(id, true).map(last).or_else(|| self.parent(id))
        })
    }

    /// Returns the preceding siblings of `id` in document order.
    ///
    /// Attributes always return an empty vector (XPath 4.0 §3.3.2).
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::TreeView;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element("root")?;
    /// doc.set_root(root)?;
    /// let a = doc.new_child(root, "a", None)?;
    /// let b = doc.new_child(root, "b", None)?;
    /// let c = doc.new_child(root, "c", None)?;
    /// let view = TreeView::new(&doc);
    /// assert_eq!(view.preceding_siblings(c), [a, b]);
    /// # Ok::<(), exi::Error>(())
    /// ```
    /// Returns the schema type annotation recorded for `id`, if any.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::TreeView;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element("n")?;
    /// assert!(TreeView::new(&doc).type_annotation(root).is_none());
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn type_annotation(&self, id: NodeId) -> Option<&OwnedName> {
        self.detached?.types.get(&id)
    }

    /// The type that validation gave a node, with or without a name.
    pub(crate) fn schema_type(
        &self,
        id: NodeId,
    ) -> Option<(&'d Arc<GrammarSet>, SchemaType)> {
        let detached = self.detached?;
        Some((detached.schema.as_ref()?, *detached.type_ids.get(&id)?))
    }

    /// Whether a node may have a type without a name that was not kept:
    /// XSLT result trees have the names of types only.
    pub(crate) fn may_have_lost_type(&self, id: NodeId) -> bool {
        self.type_annotation(id).is_none()
            && self.has_types()
            && self.detached.is_some_and(|d| d.type_ids.is_empty())
    }

    /// What the type that validation gave a node contains.
    pub(crate) fn type_content(&self, id: NodeId) -> Option<TypeContent> {
        match self.schema_type(id)? {
            (schema, SchemaType::Type(ty)) => schema.type_content(ty),
            (_, SchemaType::Simple(ty)) => Some(TypeContent::Simple(ty)),
        }
    }

    /// The schema whose types the nodes have, if known.
    pub(crate) fn schema(&self) -> Option<&'d Arc<GrammarSet>> {
        self.detached?.schema.as_ref()
    }

    /// The typed value of a node of the built-in type `local`. `None`
    /// for a type that is not simple, or text not valid for it.
    fn builtin_value(
        &self,
        id: NodeId,
        local: &str,
        text: &str,
    ) -> Option<Vec<Atomic>> {
        let member = match local {
            "untyped" | "untypedAtomic" | "anyType" | "anySimpleType" => {
                return None;
            }
            "IDREFS" => "IDREF",
            "NMTOKENS" => "NMTOKEN",
            "ENTITIES" => "ENTITY",
            "QName" | "NOTATION" => {
                let text = text.trim();
                let (prefix, name) = match text.split_once(':') {
                    Some((p, name)) => (Some(p), name),
                    None => (None, text),
                };
                let uri = self.doc.search_ns(id, prefix);
                if prefix.is_some() && uri.is_none() {
                    return None;
                }
                let mut q = OwnedName::new(uri.unwrap_or_default(), name);
                if let Some(p) = prefix {
                    q = q.with_prefix(p);
                }
                return Some(vec![Atomic::QName(q)]);
            }
            _ => return Some(vec![Atomic::parse_xs(local, text).ok()?]),
        };
        text.split_ascii_whitespace()
            .map(|word| Atomic::parse_xs(member, word).ok())
            .collect()
    }

    /// The typed value of a node of a simple type that a schema
    /// defines (XDM 4.0 §6.2.2): an item of a list each, the first
    /// member of a union that fits, or else the value of the built-in
    /// type that it restricts.
    fn schema_value(
        &self,
        id: NodeId,
        ty: SimpleTypeId,
        text: &str,
        depth: usize,
    ) -> Option<Vec<Atomic>> {
        let schema = self.schema()?;
        if depth > 32 {
            return None;
        }
        if let Some(name) = schema.simple_name(ty).map(OwnedName::as_name) {
            if name.uri() == XS_NS {
                return self.builtin_value(id, name.local_name(), text);
            }
        }
        let value = |ty, text| self.schema_value(id, ty, text, depth + 1);
        if let Some(item) = schema.simple_list_item(ty) {
            let words = text.split_ascii_whitespace();
            let items: Option<Vec<_>> =
                words.map(|w| value(item, w)).collect();
            return Some(items?.into_iter().flatten().collect());
        }
        let members = schema.simple_union_members(ty);
        if !members.is_empty() {
            let mut members = members.iter();
            return members.find_map(|&m| {
                schema.check_simple_value(m, text).ok()?;
                value(m, text)
            });
        }
        value(schema.simple_base(ty)?, text)
    }

    pub(crate) fn has_types(&self) -> bool {
        self.detached.is_some_and(|d| !d.types.is_empty())
    }

    pub(crate) fn is_nilled(&self, id: NodeId) -> bool {
        if self.doc.kind(id) != NodeKind::Element {
            return false;
        }
        let typed = match self.type_annotation(id) {
            // Neither says that the element was validated.
            Some(t) => !["untyped", "anyType"]
                .into_iter()
                .any(|n| t.as_name().is(XS_NS, n)),
            None => self.schema_type(id).is_some(),
        };
        if !typed {
            return false;
        }
        self.doc
            .attribute(
                id,
                ("http://www.w3.org/2001/XMLSchema-instance", "nil"),
            )
            .is_some_and(|v| matches!(v.trim(), "true" | "1"))
    }

    pub fn preceding_siblings(&self, id: NodeId) -> Vec<NodeId> {
        let mut nodes: Vec<_> = self.siblings(id, true).collect();
        nodes.reverse();
        nodes
    }
}

#[derive(Clone)]
enum DocEntry<'d, 'g> {
    Borrowed {
        doc: &'d Document<'g>,
        fragment: bool,
        detached: Option<Detached>,
    },
    Owned {
        doc: Rc<Document<'g>>,
        detached: Option<Detached>,
    },
}

impl<'g> DocEntry<'_, 'g> {
    fn as_doc(&self) -> &Document<'g> {
        match self {
            DocEntry::Borrowed { doc, .. } => doc,
            DocEntry::Owned { doc, .. } => doc.as_ref(),
        }
    }

    fn detached(&self) -> Option<&Detached> {
        match self {
            DocEntry::Borrowed { detached, .. }
            | DocEntry::Owned { detached, .. } => detached.as_ref(),
        }
    }

    fn detached_mut(&mut self) -> &mut Detached {
        match self {
            DocEntry::Borrowed { detached, .. }
            | DocEntry::Owned { detached, .. } => {
                detached.get_or_insert_with(Detached::default)
            }
        }
    }
}

/// Collection of borrowed or owned [`exi::dom::Document`]s indexed by
/// [`DocId`].
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xdm::{AtomizationMode, DocSet, Item, Node, Sequence};
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let mut doc = Document::new(&strings);
/// let root = doc.new_element("n")?;
/// doc.set_root(root)?;
/// let v = doc.new_value(exi::OwnedValue::Int(5));
/// doc.append_child(root, v)?;
/// let docs = DocSet::from_doc(&doc);
/// let seq = Sequence::one(Item::from(Node::dom(exege::xdm::DocId(0), root)));
/// assert_eq!(
///     docs.atomize_sequence(&seq, AtomizationMode::Typed)?,
///     [exege::xdm::Atomic::integer(5)]
/// );
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
#[derive(Clone, Default)]
pub struct DocSet<'d, 'g> {
    /// Shared, because every change of focus clones this.
    docs: Rc<Vec<DocEntry<'d, 'g>>>,
    created: Rc<Created<'g>>,
    strings: Option<&'g GlobalStrings>,
}

/// First [`DocId`] of documents made by [`DocSet::add_created`].
const CREATED_BASE: u32 = 1 << 31;

/// Size of the first chunk of [`Created`]; each next chunk doubles.
const FIRST_CHUNK: usize = 8;

/// Documents built during evaluation, such as by `fn:json-to-xml`.
///
/// Functions see the context by shared reference, so this store is
/// shared by every clone of a [`DocSet`] and only ever grows. A
/// document never moves once added, so references to it stay valid.
/// Chunks of [`OnceCell`]s give that without `unsafe`.
#[derive(Default)]
struct Created<'g> {
    len: Cell<usize>,
    /// Documents by URL. The first with a URL keeps it.
    urls: RefCell<BTreeMap<Box<str>, DocId>>,
    first: OnceCell<Box<Chunk<'g>>>,
}

struct CreatedDoc<'g> {
    base_uri: Option<Box<str>>,
    doc: Document<'g>,
    fragment: bool,
    detached: Detached,
}

/// How a constructed tree differs from the DOM that holds it.
#[derive(Clone, Default)]
pub(crate) struct Detached {
    /// The root element only holds the namespaces its attribute's
    /// name needs. The attribute has no parent.
    pub(crate) holder: bool,
    /// Elements that do not inherit the namespaces of their parents.
    pub(crate) isolated: Vec<NodeId>,
    /// Schema type annotations assigned by validation.
    pub(crate) types: BTreeMap<NodeId, OwnedName>,
    /// The schema that defines the types.
    pub(crate) schema: Option<Arc<GrammarSet>>,
    /// The types in the schema, also of nodes whose type has no name.
    pub(crate) type_ids: BTreeMap<NodeId, SchemaType>,
}

/// A type in the schema of a tree.
#[derive(Copy, Clone, Debug)]
pub(crate) enum SchemaType {
    /// The type of an element.
    Type(TypeId),
    /// The type of an attribute.
    Simple(SimpleTypeId),
}

impl Detached {
    /// The types that validation against `schema` gave. Without
    /// `schema` it was the built-in types, whose names are enough.
    pub(crate) fn validated(
        found: ValidationResult,
        schema: Option<Arc<GrammarSet>>,
    ) -> Self {
        let names = found.element_types.into_iter();
        let elements = found.element_type_ids.into_iter();
        let attributes = found.attribute_type_ids.into_iter();
        let type_ids = elements
            .map(|(n, ty)| (n, SchemaType::Type(ty)))
            .chain(attributes.map(|(n, ty)| (n, SchemaType::Simple(ty))))
            .filter(|_| schema.is_some())
            .collect();
        Detached {
            types: names.chain(found.attribute_types).collect(),
            schema,
            type_ids,
            ..Default::default()
        }
    }
}

/// What XSLT does with the types of nodes it copies and validates.
#[cfg(feature = "xslt")]
impl Detached {
    /// Takes the types that validation gave some nodes, in place of
    /// those they had.
    pub(crate) fn add_types(&mut self, found: Detached) {
        self.types.extend(found.types);
        self.type_ids.extend(found.type_ids);
        self.schema = found.schema.or(self.schema.take());
    }

    /// Gives a copy of a node the node's type, and its attributes
    /// theirs. `deep` includes the elements below.
    pub(crate) fn copy_types(
        &mut self,
        view: &TreeView<'_, '_>,
        id: NodeId,
        doc: &Document<'_>,
        copy: NodeId,
        deep: bool,
    ) {
        let Some(from) = view.detached.filter(|d| !d.has_no_types()) else {
            return;
        };
        if self.schema.is_none() {
            self.schema.clone_from(&from.schema);
        }
        // The ids of types are numbers in one schema.
        let same = match (&self.schema, &from.schema) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        };
        let src = view.document();
        let mut left = Vec::from([(id, copy)]);
        while let Some((id, copy)) = left.pop() {
            let attributes = src.attributes(id).zip(doc.attributes(copy));
            for (id, copy) in core::iter::once((id, copy)).chain(attributes) {
                if let Some(name) = from.types.get(&id) {
                    self.types.insert(copy, name.clone());
                }
                if let Some(ty) = from.type_ids.get(&id).filter(|_| same) {
                    self.type_ids.insert(copy, *ty);
                }
            }
            if deep {
                let element = |d: &Document<'_>, n: &NodeId| {
                    d.kind(*n) == NodeKind::Element
                };
                left.extend(
                    src.children(id)
                        .filter(|n| element(src, n))
                        .zip(doc.children(copy).filter(|n| element(doc, n))),
                );
            }
        }
    }

    /// Makes a node and all below it untyped.
    pub(crate) fn strip_types(&mut self, doc: &Document<'_>, id: NodeId) {
        if self.has_no_types() {
            return;
        }
        let mut left = Vec::from([id]);
        while let Some(id) = left.pop() {
            self.types.remove(&id);
            self.type_ids.remove(&id);
            left.extend(doc.attributes(id));
            if doc.kind(id) == NodeKind::Element {
                left.extend(doc.children(id));
            }
        }
    }

    fn has_no_types(&self) -> bool {
        self.types.is_empty() && self.type_ids.is_empty()
    }
}

fn is_blank(s: &str) -> bool {
    s.bytes().all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
}

/// Removes the white space between the elements of element-only
/// content, which a tree made from validated input does not have (XDM
/// 4.0 §6.7.4).
pub(crate) fn strip_element_only(
    doc: &mut Document<'_>,
    elements: impl IntoIterator<Item = (NodeId, TypeId)>,
    schema: &GrammarSet,
) {
    for (element, ty) in elements {
        if schema.type_content(ty) != Some(TypeContent::ElementOnly) {
            continue;
        }
        let mut child = doc.first_child(element);
        while let Some(node) = child {
            child = doc.next_sibling(node);
            if doc.kind(node) == NodeKind::Text && is_blank(&doc.content(node))
            {
                doc.remove(node);
            }
        }
    }
}

impl core::fmt::Debug for Detached {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Detached")
            .field("holder", &self.holder)
            .field("isolated", &self.isolated)
            .field("types", &self.types)
            .field("schema", &self.schema.is_some())
            .field("type_ids", &self.type_ids)
            .finish()
    }
}

struct Chunk<'g> {
    docs: Vec<OnceCell<CreatedDoc<'g>>>,
    next: OnceCell<Box<Chunk<'g>>>,
}

impl<'g> Chunk<'g> {
    fn new(size: usize) -> Box<Self> {
        let docs = (0..size).map(|_| OnceCell::new()).collect();
        Box::new(Chunk { docs, next: OnceCell::new() })
    }
}

impl<'g> Created<'g> {
    /// Returns the cell for `index`, adding chunks if `grow`.
    fn cell(
        &self,
        mut index: usize,
        grow: bool,
    ) -> Option<&OnceCell<CreatedDoc<'g>>> {
        let mut size = FIRST_CHUNK;
        let mut slot = &self.first;
        loop {
            let chunk = match slot.get() {
                Some(chunk) => chunk,
                None if grow => slot.get_or_init(|| Chunk::new(size)),
                None => return None,
            };
            if index < size {
                return chunk.docs.get(index);
            }
            index -= size;
            size *= 2;
            slot = &chunk.next;
        }
    }
}

impl<'d, 'g> DocSet<'d, 'g> {
    /// Creates an empty document set.
    ///
    /// ```
    /// use exege::xdm::{DocId, DocSet};
    /// let docs = DocSet::new();
    /// assert!(docs.get(DocId(0)).is_none());
    /// ```
    pub fn new() -> Self {
        DocSet::default()
    }

    /// Creates a document set containing `doc` at `DocId(0)`.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{DocId, DocSet};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let doc = Document::new(&strings);
    /// let docs = DocSet::from_doc(&doc);
    /// assert!(docs.get(DocId(0)).is_some());
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn from_doc(doc: &'d Document<'g>) -> Self {
        DocSet {
            docs: Rc::new(vec![DocEntry::Borrowed {
                doc,
                fragment: false,
                detached: None,
            }]),
            created: Rc::default(),
            strings: Some(doc.strings()),
        }
    }

    /// Adds a borrowed document and returns its assigned [`DocId`].
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{DocId, DocSet};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let d1 = Document::new(&strings);
    /// let d2 = Document::new(&strings);
    /// let mut docs = DocSet::new();
    /// assert_eq!(docs.add(&d1), DocId(0));
    /// assert_eq!(docs.add(&d2), DocId(1));
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn add(&mut self, doc: &'d Document<'g>) -> DocId {
        self.strings.get_or_insert(doc.strings());
        let id = DocId(self.docs.len() as u32);
        Rc::make_mut(&mut self.docs).push(DocEntry::Borrowed {
            doc,
            fragment: false,
            detached: None,
        });
        id
    }

    /// Adds an owned document (such as an XSLT temporary tree) and
    /// returns its assigned [`DocId`].
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{DocId, DocSet};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element("tmp")?;
    /// doc.set_root(root)?;
    /// let mut docs = DocSet::new();
    /// let id = docs.add_owned(doc);
    /// assert_eq!(id, DocId(0));
    /// assert_eq!(docs.get_doc(id).unwrap().root(), Some(root));
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn add_owned(&mut self, doc: Document<'g>) -> DocId {
        self.strings.get_or_insert(doc.strings());
        let id = DocId(self.docs.len() as u32);
        Rc::make_mut(&mut self.docs)
            .push(DocEntry::Owned { doc: Rc::new(doc), detached: None });
        id
    }

    /// Returns the underlying [`Document`] for `id`, or `None` if
    /// unknown.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{DocId, DocSet};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let doc = Document::new(&strings);
    /// let docs = DocSet::from_doc(&doc);
    /// assert!(docs.get_doc(DocId(0)).is_some());
    /// assert!(docs.get_doc(DocId(1)).is_none());
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn get_doc(&self, id: DocId) -> Option<&Document<'g>> {
        match id.0.checked_sub(CREATED_BASE) {
            Some(index) => {
                Some(&self.created.cell(index as usize, false)?.get()?.doc)
            }
            None => self.docs.get(id.0 as usize).map(DocEntry::as_doc),
        }
    }

    /// Sets the string pool for documents built during evaluation.
    /// Adding any document also sets it.
    ///
    /// ```
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::DocSet;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// assert!(DocSet::new().strings().is_none());
    /// assert!(DocSet::new().with_strings(&strings).strings().is_some());
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn with_strings(mut self, strings: &'g GlobalStrings) -> Self {
        self.strings = Some(strings);
        self
    }

    /// Returns the string pool new documents are built in, if known.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::DocSet;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let doc = Document::new(&strings);
    /// assert!(DocSet::from_doc(&doc).strings().is_some());
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn strings(&self) -> Option<&'g GlobalStrings> {
        self.strings
    }

    /// Finds a document by its URL ([`Document::url`]), among the
    /// documents added and those built during evaluation. `fn:doc`
    /// uses it so that one URI always gives the same document.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::DocSet;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// doc.set_url("http://example.com/a.xml");
    /// let docs = DocSet::new();
    /// let id = docs.add_created(doc);
    /// assert_eq!(docs.find_url("http://example.com/a.xml"), Some(id));
    /// assert_eq!(docs.find_url("http://example.com/b.xml"), None);
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn find_url(&self, url: &str) -> Option<DocId> {
        (0..self.docs.len() as u32)
            .map(DocId)
            .find(|&id| self.get_doc(id).and_then(Document::url) == Some(url))
            .or_else(|| self.created.urls.borrow().get(url).copied())
    }

    /// Adds a document built during evaluation, such as the result of
    /// `fn:json-to-xml`, and returns its [`DocId`].
    ///
    /// This takes `&self`: every clone of this set shares these
    /// documents, so a function can return nodes to its caller.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::DocSet;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let docs = DocSet::new();
    /// let copy = docs.clone();
    /// let id = copy.add_created(Document::new(&strings));
    /// assert!(docs.get_doc(id).is_some());
    /// assert_ne!(copy.add_created(Document::new(&strings)), id);
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn add_created(&self, doc: Document<'g>) -> DocId {
        self.store_created(doc, false, None)
    }

    /// Adds a document that `fn:doc` read with other options than
    /// usual. `key` finds it again, and its URL alone does not.
    #[cfg(feature = "xml")]
    pub(crate) fn add_variant(
        &self,
        doc: Document<'g>,
        key: &str,
        detached: Detached,
    ) -> DocId {
        let url: Box<str> = doc.url().unwrap_or_default().into();
        let known = self.created.urls.borrow().contains_key(&url);
        let id = self.store_detached(doc, false, None, detached);
        let mut urls = self.created.urls.borrow_mut();
        if !known {
            urls.remove(&url);
        }
        urls.insert(key.into(), id);
        id
    }

    #[cfg(feature = "xslt")]
    pub(crate) fn add_fragment(&self, doc: Document<'g>) -> DocId {
        self.store_created(doc, true, None)
    }

    // Parsed documents inherit the static base without acquiring a
    // document URI or becoming a cache entry for fn:doc.
    pub(crate) fn store_created(
        &self,
        doc: Document<'g>,
        fragment: bool,
        base: Option<&str>,
    ) -> DocId {
        self.store_detached(doc, fragment, base, Detached::default())
    }

    pub(crate) fn store_detached(
        &self,
        doc: Document<'g>,
        fragment: bool,
        base: Option<&str>,
        detached: Detached,
    ) -> DocId {
        let index = self.created.len.get();
        self.created.len.set(index + 1);
        if let Some(url) = doc.url() {
            let id = DocId(CREATED_BASE + index as u32);
            let mut urls = self.created.urls.borrow_mut();
            urls.entry(url.into()).or_insert(id);
        }
        let cell = self.created.cell(index, true).unwrap();
        let _ = cell.set(CreatedDoc {
            doc,
            fragment,
            detached,
            base_uri: base.map(Box::from),
        });
        DocId(CREATED_BASE + index as u32)
    }

    /// Returns a [`TreeView`] for `id`, or `None` if unknown.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{DocId, DocSet};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let doc = Document::new(&strings);
    /// let docs = DocSet::from_doc(&doc);
    /// assert_eq!(docs.get(DocId(0)).unwrap().doc_id(), DocId(0));
    /// assert!(docs.get(DocId(1)).is_none());
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn get(&self, id: DocId) -> Option<TreeView<'_, 'g>> {
        if let Some(index) = id.0.checked_sub(CREATED_BASE) {
            let entry = self.created.cell(index as usize, false)?.get()?;
            return Some(TreeView {
                doc: &entry.doc,
                doc_id: id,
                fragment: entry.fragment,
                detached: Some(&entry.detached),
                base_uri: entry
                    .base_uri
                    .as_deref()
                    .or_else(|| entry.doc.url()),
            });
        }
        let entry = self.docs.get(id.0 as usize)?;
        let mut view = TreeView::with_doc_id(entry.as_doc(), id);
        view.fragment =
            matches!(entry, DocEntry::Borrowed { fragment: true, .. });
        view.detached = entry.detached();
        Some(view)
    }

    /// Records schema type annotations for nodes of registered
    /// document `id`.
    ///
    /// ```
    /// # use std::collections::BTreeMap;
    /// # use exi::{OwnedName, dom::Document, strings::{GlobalConfig, GlobalStrings}};
    /// use exege::xdm::DocSet;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element("n")?;
    /// doc.set_root(root)?;
    /// let mut docs = DocSet::new();
    /// let id = docs.add_owned(doc);
    /// let mut types = BTreeMap::new();
    /// types.insert(root, OwnedName::new("http://www.w3.org/2001/XMLSchema", "int"));
    /// docs.set_types(id, types);
    /// assert_eq!(
    ///     docs.get(id).unwrap().type_annotation(root).unwrap().as_name().local_name(),
    ///     "int"
    /// );
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn set_types(
        &mut self,
        id: DocId,
        types: BTreeMap<NodeId, OwnedName>,
    ) {
        if let Some(entry) =
            Rc::make_mut(&mut self.docs).get_mut(id.0 as usize)
        {
            let entry = entry.detached_mut();
            entry.types = types;
            entry.type_ids.clear();
        }
    }

    /// Records what validating registered document `id` against
    /// `schema` found. Its nodes then have the typed values that the
    /// schema gives them (XDM 4.0 §6.2.2), and an element of
    /// element-only content has none.
    ///
    /// White space between the elements of element-only content stays.
    /// [`add_validated`](Self::add_validated) removes it.
    ///
    /// ```
    /// # use std::sync::Arc;
    /// # use exi::{dom::Document, strings::{GlobalConfig, GlobalStrings}};
    /// use exege::xdm::{Atomic, AtomizationMode, DocSet};
    /// # #[cfg(feature = "xml")] {
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let schema = exi::grammar::GrammarSet::from_xsd(
    ///     br#"<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema">
    ///       <xs:simpleType name="sizes"><xs:list itemType="xs:integer"/></xs:simpleType>
    ///       <xs:element name="n" type="sizes"/>
    ///     </xs:schema>"#,
    /// )?;
    /// let doc = Document::parse_xml(&strings, b"<n>7 9</n>")?;
    /// let grammars = schema.attach(&strings)?;
    /// let found = doc.validate(&grammars, exi::validate::ValidationMode::Strict)?;
    /// # drop(grammars);
    /// let mut docs = DocSet::new();
    /// let id = docs.add(&doc);
    /// docs.set_validation(id, found, Arc::new(schema));
    /// assert_eq!(
    ///     docs.get(id).unwrap().atomize(doc.root().unwrap(), AtomizationMode::Typed)?,
    ///     [Atomic::integer(7), Atomic::integer(9)]
    /// );
    /// # }
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn set_validation(
        &mut self,
        id: DocId,
        found: ValidationResult,
        schema: Arc<GrammarSet>,
    ) {
        if let Some(entry) =
            Rc::make_mut(&mut self.docs).get_mut(id.0 as usize)
        {
            let new = Detached::validated(found, Some(schema));
            let entry = entry.detached_mut();
            entry.types = new.types;
            entry.type_ids = new.type_ids;
            entry.schema = new.schema;
        }
    }

    /// Registers a document that was validated against `schema`,
    /// without the white space between the elements of element-only
    /// content (XDM 4.0 §6.7.4).
    ///
    /// ```
    /// # use std::sync::Arc;
    /// # use exi::{dom::Document, strings::{GlobalConfig, GlobalStrings}};
    /// use exege::xdm::DocSet;
    /// # #[cfg(feature = "xml")] {
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let schema = exi::grammar::GrammarSet::from_xsd(
    ///     br#"<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema">
    ///       <xs:element name="r"><xs:complexType><xs:sequence>
    ///         <xs:element name="n" type="xs:string"/>
    ///       </xs:sequence></xs:complexType></xs:element>
    ///     </xs:schema>"#,
    /// )?;
    /// let doc = Document::parse_xml(&strings, b"<r>\n <n> a </n>\n</r>")?;
    /// let root = doc.root().unwrap();
    /// let grammars = schema.attach(&strings)?;
    /// let found = doc.validate(&grammars, exi::validate::ValidationMode::Strict)?;
    /// # drop(grammars);
    /// let mut docs = DocSet::new();
    /// let id = docs.add_validated(doc, found, Arc::new(schema));
    /// assert_eq!(docs.get(id).unwrap().string_value(root), " a ");
    /// # }
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn add_validated(
        &mut self,
        mut doc: Document<'g>,
        found: ValidationResult,
        schema: Arc<GrammarSet>,
    ) -> DocId {
        strip_element_only(
            &mut doc,
            found.element_type_ids.iter().copied(),
            &schema,
        );
        let id = self.add_owned(doc);
        self.set_validation(id, found, schema);
        id
    }

    #[cfg(feature = "xslt")]
    pub(crate) fn mark_fragment(&mut self, id: DocId) {
        if let DocEntry::Borrowed { fragment, .. } =
            &mut Rc::make_mut(&mut self.docs)[id.0 as usize]
        {
            *fragment = true;
        }
    }

    /// Atomizes one [`Item`] (`fn:data`). Maps fail with
    /// [`ErrorCode::Foty0013`]; arrays flatten recursively.
    ///
    /// ```
    /// use exege::xdm::{Atomic, AtomizationMode, DocSet, Item, XdmMap};
    /// use exege::ErrorCode;
    /// let docs = DocSet::new();
    /// assert_eq!(
    ///     docs.atomize_item(&Item::from(Atomic::integer(9)), AtomizationMode::Untyped)?,
    ///     [Atomic::integer(9)]
    /// );
    /// assert_eq!(
    ///     docs.atomize_item(&Item::from(XdmMap::new()), AtomizationMode::Untyped)
    ///         .unwrap_err()
    ///         .code(),
    ///     ErrorCode::Foty0013
    /// );
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn atomize_item(
        &self,
        item: &Item,
        mode: AtomizationMode,
    ) -> Result<Vec<Atomic>> {
        let mut out = Vec::new();
        self.push_atomized(item, mode, &mut out)?;
        Ok(out)
    }

    fn push_atomized(
        &self,
        item: &Item,
        mode: AtomizationMode,
        out: &mut Vec<Atomic>,
    ) -> Result<()> {
        match item {
            Item::Atomic(a) => {
                out.push(a.clone());
                Ok(())
            }
            Item::Node(node) => {
                let view = self.get(node.doc_id()).ok_or_else(|| {
                    Error::new(ErrorCode::Xpty0004, "unknown document id")
                })?;
                out.extend(view.atomize_node(node, mode)?);
                Ok(())
            }
            Item::Array(arr) => {
                for member in arr.members() {
                    for sub in member.iter() {
                        self.push_atomized(sub, mode, out)?;
                    }
                }
                Ok(())
            }
            Item::JNode(n) => n
                .value()
                .iter()
                .try_for_each(|sub| self.push_atomized(sub, mode, out)),
            Item::Map(_) | Item::Function(_) => Err(Error::new(
                ErrorCode::Foty0013,
                "cannot atomize a function item",
            )),
        }
    }

    /// Atomizes every item in a [`Sequence`].
    ///
    /// ```
    /// use exege::xdm::{Atomic, AtomizationMode, DocSet, Sequence, XdmArray};
    /// let docs = DocSet::new();
    /// let arr = XdmArray::from_members(vec![
    ///     Sequence::from(Atomic::integer(1)),
    ///     Sequence::from(Atomic::integer(2)),
    /// ]);
    /// let seq = Sequence::from_items([arr.into(), Atomic::integer(3).into()]);
    /// assert_eq!(
    ///     docs.atomize_sequence(&seq, AtomizationMode::Untyped)?,
    ///     [Atomic::integer(1), Atomic::integer(2), Atomic::integer(3)]
    /// );
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn atomize_sequence(
        &self,
        seq: &Sequence,
        mode: AtomizationMode,
    ) -> Result<Vec<Atomic>> {
        let mut out = Vec::new();
        for item in seq.iter() {
            self.push_atomized(item, mode, &mut out)?;
        }
        Ok(out)
    }

    /// Compares two nodes across documents in this set.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use core::cmp::Ordering;
    /// use exege::xdm::{DocSet, Node};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut d1 = Document::new(&strings);
    /// let r1 = d1.new_element("a")?;
    /// let mut d2 = Document::new(&strings);
    /// let r2 = d2.new_element("b")?;
    /// let mut docs = DocSet::new();
    /// let id1 = docs.add(&d1);
    /// let id2 = docs.add(&d2);
    /// assert_eq!(
    ///     docs.compare_nodes(&Node::dom(id1, r1), &Node::dom(id2, r2)),
    ///     Some(Ordering::Less)
    /// );
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn compare_nodes(&self, a: &Node, b: &Node) -> Option<Ordering> {
        if a.doc_id() != b.doc_id() {
            return Some(a.doc_id().cmp(&b.doc_id()));
        }
        self.get(a.doc_id()).map(|view| view.compare_nodes(a, b))
    }
}
