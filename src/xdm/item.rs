// src/xdm/item.rs
//
// XDM 4.0 nodes, maps, arrays, items, and sequences
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Items, nodes, maps, arrays, and sequences from the W3C XQuery and
//! XPath Data Model (XDM) 4.0 draft.
//!
//! # Spec rules implemented here
//!
//! - XDM 4.0 §2.5: Sequences (flat, ordered collections of zero or more
//!   items; a single item is identical to a sequence of length 1).
//! - XDM 4.0 §2.6: Items (nodes, atomic values, maps, and arrays).
//! - XDM 4.0 §2.8: Maps and arrays (`op:same-key` lookup for maps).
//! - XPath 4.0 §2.4.3: Effective Boolean Value (`fn:boolean`).

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::any::Any;
use core::fmt;
use core::iter::FromIterator;

use exi::OwnedName;
use exi::dom::NodeId;

use crate::xdm::atomic::Atomic;
use crate::{Error, ErrorCode, Result};

/// Identifier for a document within a [`DocSet`](super::tree::DocSet).
///
/// ```
/// use exege::xdm::DocId;
/// assert_eq!(DocId::default(), DocId(0));
/// assert!(DocId(0) < DocId(1));
/// ```
#[derive(
    Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash,
)]
pub struct DocId(pub u32);

/// A synthesized XDM namespace node (XDM 4.0 §6.6).
///
/// `exi::dom` stores namespace declarations as `RawNs` structs rather
/// than [`NodeId`]s, so XDM represents each in-scope binding as a
/// `NamespaceNode` tied to its parent element.
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xdm::{DocId, NamespaceNode};
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let mut doc = Document::new(&strings);
/// let root = doc.new_element("root")?;
/// let ns = NamespaceNode::new(DocId(0), root, Some("ex"), "urn:example");
/// assert_eq!(ns.prefix(), Some("ex"));
/// assert_eq!(ns.uri(), "urn:example");
/// assert_eq!(ns.parent(), root);
/// # Ok::<(), exi::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct NamespaceNode {
    doc: DocId,
    parent: NodeId,
    prefix: Option<Box<str>>,
    uri: Box<str>,
}

impl NamespaceNode {
    /// Creates a namespace node attached to `parent` in `doc`.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{DocId, NamespaceNode};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element("root")?;
    /// let def = NamespaceNode::new(DocId(0), root, None, "urn:default");
    /// assert_eq!(def.prefix(), None);
    /// assert_eq!(def.doc_id(), DocId(0));
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn new(
        doc: DocId,
        parent: NodeId,
        prefix: Option<&str>,
        uri: &str,
    ) -> Self {
        NamespaceNode {
            doc,
            parent,
            prefix: prefix.filter(|p| !p.is_empty()).map(Into::into),
            uri: uri.into(),
        }
    }

    /// Returns the owning document identifier.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{DocId, NamespaceNode};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element("root")?;
    /// let ns = NamespaceNode::new(DocId(2), root, Some("p"), "urn:p");
    /// assert_eq!(ns.doc_id(), DocId(2));
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn doc_id(&self) -> DocId {
        self.doc
    }

    /// Returns the element node that owns this namespace node.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{DocId, NamespaceNode};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element("root")?;
    /// let ns = NamespaceNode::new(DocId(0), root, Some("p"), "urn:p");
    /// assert_eq!(ns.parent(), root);
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn parent(&self) -> NodeId {
        self.parent
    }

    /// Returns the namespace prefix, or `None` for the default
    /// namespace.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{DocId, NamespaceNode};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element("root")?;
    /// let ns = NamespaceNode::new(DocId(0), root, Some("p"), "urn:p");
    /// assert_eq!(ns.prefix(), Some("p"));
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn prefix(&self) -> Option<&str> {
        self.prefix.as_deref()
    }

    /// Returns the bound namespace URI.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{DocId, NamespaceNode};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element("root")?;
    /// let ns = NamespaceNode::new(DocId(0), root, Some("p"), "urn:p");
    /// assert_eq!(ns.uri(), "urn:p");
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn uri(&self) -> &str {
        &self.uri
    }
}

/// An XDM 4.0 node handle referencing either an `exi::dom::NodeId` or a
/// synthesized [`NamespaceNode`].
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xdm::{DocId, Node};
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let mut doc = Document::new(&strings);
/// let root = doc.new_element("root")?;
/// let node = Node::dom(DocId(0), root);
/// assert_eq!(node.doc_id(), DocId(0));
/// assert_eq!(node.as_dom(), Some((DocId(0), root)));
/// assert!(node.as_namespace().is_none());
/// # Ok::<(), exi::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Node {
    Dom { doc: DocId, id: NodeId },
    Namespace(Box<NamespaceNode>),
}

impl Node {
    /// Creates a handle for a DOM node.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{DocId, Node};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element("root")?;
    /// assert_eq!(Node::dom(DocId(1), root).as_dom(), Some((DocId(1), root)));
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn dom(doc: DocId, id: NodeId) -> Self {
        Node::Dom { doc, id }
    }

    /// Creates a handle for a namespace node.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{DocId, Node};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element("root")?;
    /// let ns = Node::namespace(DocId(0), root, Some("xml"), "http://www.w3.org/XML/1998/namespace");
    /// assert_eq!(ns.as_namespace().unwrap().prefix(), Some("xml"));
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn namespace(
        doc: DocId,
        parent: NodeId,
        prefix: Option<&str>,
        uri: &str,
    ) -> Self {
        Node::Namespace(Box::new(NamespaceNode::new(doc, parent, prefix, uri)))
    }

    /// Returns the owning document identifier.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{DocId, Node};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element("root")?;
    /// assert_eq!(Node::dom(DocId(3), root).doc_id(), DocId(3));
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn doc_id(&self) -> DocId {
        match self {
            Node::Dom { doc, .. } => *doc,
            Node::Namespace(ns) => ns.doc_id(),
        }
    }

    /// Returns `(doc, id)` if this is a DOM node.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{DocId, Node};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element("root")?;
    /// assert_eq!(Node::dom(DocId(0), root).as_dom(), Some((DocId(0), root)));
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn as_dom(&self) -> Option<(DocId, NodeId)> {
        match self {
            Node::Dom { doc, id } => Some((*doc, *id)),
            Node::Namespace(_) => None,
        }
    }

    /// Returns the [`NamespaceNode`] if this is a namespace node.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{DocId, Node};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element("root")?;
    /// let ns = Node::namespace(DocId(0), root, None, "urn:ex");
    /// assert_eq!(ns.as_namespace().unwrap().uri(), "urn:ex");
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn as_namespace(&self) -> Option<&NamespaceNode> {
        match self {
            Node::Namespace(ns) => Some(ns),
            Node::Dom { .. } => None,
        }
    }
}

/// An XDM 4.0 map (keyed by [`Atomic::same_key`]).
///
/// ```
/// use exege::xdm::{Atomic, Sequence, XdmMap};
/// let mut m = XdmMap::new();
/// m.insert(Atomic::string("a"), Sequence::from(Atomic::integer(1)));
/// assert_eq!(m.len(), 1);
/// assert!(m.contains_key(&Atomic::untyped("a")));
/// let got = m.get(&Atomic::untyped("a")).unwrap().first().unwrap();
/// assert_eq!(got.as_atomic(), Some(&Atomic::integer(1)));
/// ```
#[derive(Clone, Debug, Default, PartialEq)]
pub struct XdmMap {
    entries: Vec<(Atomic, Sequence)>,
    /// Entry positions by [`key_hash`], so lookups do not scan every
    /// entry. [`Atomic::same_key`] still decides equality. A small map
    /// has no index.
    index: BTreeMap<u64, Vec<usize>>,
    /// The labeled record type this is an instance of.
    label: Option<Rc<OwnedName>>,
    /// Binary keys of different types differ, as in XPath 3.1.
    binary_apart: bool,
}

/// Maps with fewer entries than this are searched from the start.
const SMALL_MAP: usize = 9;

/// A hash that agrees with [`Atomic::same_key`]: keys that are the
/// same key hash alike. Numbers of every type hash by their `xs:double`
/// value, so `1`, `1.0` and `1e0` meet; strings, untyped atomics and
/// URIs hash by their text. Durations share one hash, and any other
/// type one per type, which is correct but slower.
pub(crate) fn key_hash(key: &Atomic) -> u64 {
    // FNV-1a, which needs no `std`.
    let fnv = |tag: u8, bytes: &[u8]| {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ u64::from(tag);
        for &b in bytes {
            h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
        h
    };
    match key {
        Atomic::String(s)
        | Atomic::DerivedString(s, _)
        | Atomic::UntypedAtomic(s)
        | Atomic::AnyUri(s) => fnv(1, s.as_bytes()),
        Atomic::Boolean(b) => fnv(2, &[u8::from(*b)]),
        Atomic::QName(q) => {
            let q = q.as_name();
            fnv(3, q.uri().as_bytes()) ^ fnv(4, q.local_name().as_bytes())
        }
        k if k.atomic_type().is_numeric() => {
            let v = k.to_f64().unwrap_or(0.0);
            let v = if v.is_nan() {
                f64::NAN
            } else if v == 0.0 {
                0.0
            } else {
                v
            };
            fnv(5, &v.to_bits().to_le_bytes())
        }
        // Every duration subtype compares by value, so they share one
        // hash, and so do the date and time types and the binaries.
        Atomic::Duration(_) => fnv(6, &[]),
        Atomic::HexBinary(b) | Atomic::Base64Binary(b) => fnv(8, b),
        k => fnv(7, k.atomic_type().local_name().as_bytes()),
    }
}

impl XdmMap {
    /// Creates an empty map.
    ///
    /// ```
    /// use exege::xdm::XdmMap;
    /// assert!(XdmMap::new().is_empty());
    /// ```
    pub fn new() -> Self {
        XdmMap::default()
    }

    /// Returns the number of entries.
    ///
    /// ```
    /// use exege::xdm::{Atomic, Sequence, XdmMap};
    /// let m = XdmMap::new().put(Atomic::integer(1), Sequence::empty());
    /// assert_eq!(m.len(), 1);
    /// ```
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Tests whether the map has no entries.
    ///
    /// ```
    /// use exege::xdm::XdmMap;
    /// assert!(XdmMap::new().is_empty());
    /// ```
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Looks up the value for `key` using [`Atomic::same_key`].
    ///
    /// ```
    /// use exege::xdm::{Atomic, Sequence, XdmMap};
    /// let m = XdmMap::new().put(Atomic::integer(2), Sequence::from(Atomic::string("two")));
    /// assert_eq!(
    ///     m.get(&Atomic::double(2.0)).unwrap().first().unwrap().as_atomic(),
    ///     Some(&Atomic::string("two"))
    /// );
    /// ```
    pub fn get(&self, key: &Atomic) -> Option<&Sequence> {
        self.position(key).map(|i| &self.entries[i].1)
    }

    /// Tests whether `key` is present using [`Atomic::same_key`].
    ///
    /// ```
    /// use exege::xdm::{Atomic, Sequence, XdmMap};
    /// let m = XdmMap::new().put(Atomic::double(f64::NAN), Sequence::empty());
    /// assert!(m.contains_key(&Atomic::float(f32::NAN)));
    /// ```
    pub fn contains_key(&self, key: &Atomic) -> bool {
        self.position(key).is_some()
    }

    /// Inserts or replaces the entry matching `key` in place.
    ///
    /// ```
    /// use exege::xdm::{Atomic, Sequence, XdmMap};
    /// let mut m = XdmMap::new();
    /// m.insert(Atomic::integer(1), Sequence::from(Atomic::string("one")));
    /// m.insert(Atomic::double(1.0), Sequence::from(Atomic::string("ONE")));
    /// assert_eq!(m.len(), 1);
    /// assert_eq!(
    ///     m.get(&Atomic::integer(1)).unwrap().first().unwrap().as_atomic(),
    ///     Some(&Atomic::string("ONE"))
    /// );
    /// ```
    pub fn insert(&mut self, key: Atomic, value: Sequence) {
        match self.position(&key) {
            Some(i) => self.entries[i] = (key, value),
            None => {
                let len = self.entries.len();
                if len == 0 {
                    // Many maps have one entry.
                    self.entries.reserve_exact(1);
                }
                self.entries.push((key, value));
                let new = match len + 1 {
                    n if n < SMALL_MAP => n,
                    SMALL_MAP => 0,
                    _ => len,
                };
                for i in new..=len {
                    let key = key_hash(&self.entries[i].0);
                    self.index.entry(key).or_default().push(i);
                }
            }
        }
    }

    /// A copy with the rules of XPath 3.1 for binary keys.
    pub(crate) fn binary_apart(mut self) -> Self {
        self.binary_apart = true;
        self
    }

    fn same_key(&self, a: &Atomic, b: &Atomic) -> bool {
        let binary = |a: &Atomic| matches!(a, Atomic::HexBinary(_)) as usize;
        a.same_key(b) && !(self.binary_apart && binary(a) != binary(b))
    }

    fn position(&self, key: &Atomic) -> Option<usize> {
        if self.entries.len() < SMALL_MAP {
            return self
                .entries
                .iter()
                .position(|(k, _)| self.same_key(k, key));
        }
        self.index
            .get(&key_hash(key))?
            .iter()
            .copied()
            .find(|&i| self.same_key(&self.entries[i].0, key))
    }

    /// Returns a new map with `(key, value)` inserted or replaced.
    ///
    /// ```
    /// use exege::xdm::{Atomic, Sequence, XdmMap};
    /// let a = XdmMap::new();
    /// let b = a.put(Atomic::string("k"), Sequence::from(Atomic::boolean(true)));
    /// assert!(a.is_empty());
    /// assert_eq!(b.len(), 1);
    /// ```
    pub fn put(&self, key: Atomic, value: Sequence) -> Self {
        let mut out = self.clone();
        out.label = None;
        out.insert(key, value);
        out
    }

    /// The name of the labeled record type of this map, if it is a
    /// record (XPath 4.0 §3.2.10.2).
    ///
    /// ```
    /// use exege::xdm::XdmMap;
    /// assert_eq!(XdmMap::new().label(), None);
    /// ```
    pub fn label(&self) -> Option<&OwnedName> {
        self.label.as_deref()
    }

    pub(crate) fn with_label(mut self, label: OwnedName) -> Self {
        self.label = Some(Rc::new(label));
        self
    }

    /// Returns the stored key/value pairs in insertion order.
    ///
    /// ```
    /// use exege::xdm::{Atomic, Sequence, XdmMap};
    /// let m = XdmMap::new().put(Atomic::string("x"), Sequence::empty());
    /// assert_eq!(m.entries().len(), 1);
    /// ```
    pub fn entries(&self) -> &[(Atomic, Sequence)] {
        &self.entries
    }
}

/// An XDM 4.0 array (ordered list of member [`Sequence`]s).
///
/// [`get`](Self::get) is zero-based in Rust (XPath's `array:get` adds
/// the 1-based adjustment).
///
/// ```
/// use exege::xdm::{Atomic, Sequence, XdmArray};
/// let arr = XdmArray::from_members(vec![
///     Sequence::from(Atomic::integer(1)),
///     Sequence::from_items([Atomic::integer(2).into(), Atomic::integer(3).into()]),
/// ]);
/// assert_eq!(arr.len(), 2);
/// assert_eq!(arr.flatten().len(), 3);
/// ```
#[derive(Clone, Debug, Default, PartialEq)]
pub struct XdmArray {
    members: Vec<Sequence>,
}

impl XdmArray {
    /// Creates an empty array.
    ///
    /// ```
    /// use exege::xdm::XdmArray;
    /// assert!(XdmArray::new().is_empty());
    /// ```
    pub fn new() -> Self {
        XdmArray { members: Vec::new() }
    }

    /// Creates an array from its member sequences.
    ///
    /// ```
    /// use exege::xdm::{Atomic, Sequence, XdmArray};
    /// let arr = XdmArray::from_members(vec![Sequence::from(Atomic::string("a"))]);
    /// assert_eq!(arr.len(), 1);
    /// ```
    pub fn from_members(members: Vec<Sequence>) -> Self {
        XdmArray { members }
    }

    /// Returns the number of members.
    ///
    /// ```
    /// use exege::xdm::XdmArray;
    /// assert_eq!(XdmArray::new().len(), 0);
    /// ```
    pub fn len(&self) -> usize {
        self.members.len()
    }

    /// Tests whether the array has no members.
    ///
    /// ```
    /// use exege::xdm::XdmArray;
    /// assert!(XdmArray::new().is_empty());
    /// ```
    pub fn is_empty(&self) -> bool {
        self.members.is_empty()
    }

    /// Returns the member at zero-based `index`, or `None` if out of
    /// bounds.
    ///
    /// ```
    /// use exege::xdm::{Atomic, Sequence, XdmArray};
    /// let arr = XdmArray::from_members(vec![Sequence::from(Atomic::integer(10))]);
    /// assert_eq!(arr.get(0).unwrap().first().unwrap().as_atomic(), Some(&Atomic::integer(10)));
    /// assert!(arr.get(1).is_none());
    /// ```
    pub fn get(&self, index: usize) -> Option<&Sequence> {
        self.members.get(index)
    }

    /// Returns the slice of member sequences.
    ///
    /// ```
    /// use exege::xdm::{Sequence, XdmArray};
    /// let arr = XdmArray::from_members(vec![Sequence::empty()]);
    /// assert_eq!(arr.members().len(), 1);
    /// ```
    pub fn members(&self) -> &[Sequence] {
        &self.members
    }

    /// Recursively flattens all members into one [`Sequence`]
    /// (`array:flatten`).
    ///
    /// ```
    /// use exege::xdm::{Atomic, Item, Sequence, XdmArray};
    /// let inner = XdmArray::from_members(vec![Sequence::from(Atomic::integer(2))]);
    /// let outer = XdmArray::from_members(vec![
    ///     Sequence::from(Atomic::integer(1)),
    ///     Sequence::one(Item::from(inner)),
    /// ]);
    /// assert_eq!(outer.flatten().len(), 2);
    /// ```
    pub fn flatten(&self) -> Sequence {
        let mut out = Sequence::empty();
        for member in &self.members {
            for item in member.iter() {
                match item {
                    Item::Array(nested) => {
                        out = out.concat(nested.flatten());
                    }
                    other => out.push(other.clone()),
                }
            }
        }
        out
    }
}

/// An XDM 4.0 function item (XDM 4.0 §2.8.1).
///
/// The payload is stored behind an opaque `Rc<dyn Any>` so `xdm` does
/// not depend on `xpath` AST or closure types. Equality uses pointer
/// identity.
///
/// ```
/// use exege::xdm::XdmFunction;
/// let f = XdmFunction::new(Some(exi::OwnedName::new("", "id")), 1, 42u32);
/// assert_eq!(f.arity(), 1);
/// assert!(f.name().unwrap().as_name().is("", "id"));
/// assert_eq!(f.downcast_ref::<u32>(), Some(&42));
/// assert_eq!(f.clone(), f);
/// ```
#[derive(Clone)]
pub struct XdmFunction {
    name: Option<OwnedName>,
    arity: usize,
    payload: Rc<dyn Any>,
}

impl XdmFunction {
    /// Creates a function item with optional `name`, fixed `arity`,
    /// and an opaque `payload`.
    ///
    /// ```
    /// use exege::xdm::XdmFunction;
    /// let f = XdmFunction::new(None, 2, "closure");
    /// assert!(f.name().is_none());
    /// assert_eq!(f.arity(), 2);
    /// assert_eq!(f.downcast_ref::<&str>(), Some(&"closure"));
    /// ```
    pub fn new(
        name: Option<OwnedName>,
        arity: usize,
        payload: impl Any + 'static,
    ) -> Self {
        XdmFunction { name, arity, payload: Rc::new(payload) }
    }

    /// Returns the function's expanded name, or `None` for anonymous
    /// inline functions and partial applications.
    ///
    /// ```
    /// use exege::xdm::XdmFunction;
    /// let anon = XdmFunction::new(None, 0, ());
    /// assert!(anon.name().is_none());
    /// ```
    pub fn name(&self) -> Option<&OwnedName> {
        self.name.as_ref()
    }

    /// Returns the function's arity (number of expected arguments).
    ///
    /// ```
    /// use exege::xdm::XdmFunction;
    /// let f = XdmFunction::new(None, 3, ());
    /// assert_eq!(f.arity(), 3);
    /// ```
    pub fn arity(&self) -> usize {
        self.arity
    }

    /// Downcasts the opaque payload to `&T`.
    ///
    /// ```
    /// use exege::xdm::XdmFunction;
    /// let f = XdmFunction::new(None, 1, 7i64);
    /// assert_eq!(f.downcast_ref::<i64>(), Some(&7));
    /// assert!(f.downcast_ref::<u64>().is_none());
    /// ```
    pub fn downcast_ref<T: 'static>(&self) -> Option<&T> {
        self.payload.downcast_ref::<T>()
    }
}

impl fmt::Debug for XdmFunction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("XdmFunction")
            .field("name", &self.name)
            .field("arity", &self.arity)
            .finish()
    }
}

impl PartialEq for XdmFunction {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.payload, &other.payload)
    }
}

/// A node in the tree of a map or array (XDM 4.0 §8.4).
///
/// Paths such as `$map/name/2` select these. Each holds one value of
/// the map or array and the way there from the root.
///
/// ```
/// use exege::xdm::{Atomic, Item, JNode, Sequence, XdmMap};
/// let mut map = XdmMap::new();
/// map.insert(Atomic::string("a"), Sequence::from(Atomic::integer(1)));
/// let root = JNode::root(Sequence::from(Item::from(map)));
/// assert_eq!(root.key(), None);
/// let children = JNode::children(&root);
/// assert_eq!(children[0].key(), Some(&Atomic::string("a")));
/// assert_eq!(children[0].value(), &Sequence::from(Atomic::integer(1)));
/// assert_eq!(children[0].parent(), Some(&root));
/// ```
pub struct JNode {
    parent: Option<Rc<JNode>>,
    key: Option<Atomic>,
    /// The place among the siblings, from 1. An item that is not a
    /// child, which only the `item` axis finds, has 0.
    place: usize,
    value: Sequence,
    /// Tells a tree from others, also from one that is gone.
    tree: usize,
}

/// A number that no other tree has.
fn next_tree() -> usize {
    use core::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl JNode {
    /// The root of a new tree over a value.
    ///
    /// ```
    /// use exege::xdm::{JNode, Sequence};
    /// assert!(JNode::root(Sequence::empty()).parent().is_none());
    /// ```
    pub fn root(value: Sequence) -> Rc<Self> {
        Rc::new(JNode {
            parent: None,
            key: None,
            place: 0,
            value,
            tree: next_tree(),
        })
    }

    /// A node with a key and no parent, as `fn:update` makes.
    pub(crate) fn orphan(key: Option<Atomic>, value: Sequence) -> Rc<Self> {
        Rc::new(JNode {
            parent: None,
            key,
            place: 0,
            value,
            tree: next_tree(),
        })
    }

    /// The node this one is part of.
    ///
    /// ```
    /// use exege::xdm::{Item, JNode, Sequence, XdmArray};
    /// let array = XdmArray::from_members(vec![Sequence::empty()]);
    /// let root = JNode::root(Sequence::from(Item::from(array)));
    /// assert_eq!(JNode::children(&root)[0].parent(), Some(&root));
    /// ```
    pub fn parent(&self) -> Option<&Rc<Self>> {
        self.parent.as_ref()
    }

    /// The map key, or the position in an array or sequence. A root
    /// has none.
    ///
    /// ```
    /// use exege::xdm::{Atomic, Item, JNode, Sequence, XdmArray};
    /// let array = XdmArray::from_members(vec![Sequence::empty()]);
    /// let root = JNode::root(Sequence::from(Item::from(array)));
    /// assert_eq!(JNode::children(&root)[0].key(), Some(&Atomic::integer(1)));
    /// ```
    pub fn key(&self) -> Option<&Atomic> {
        self.key.as_ref()
    }

    /// The value at this node.
    ///
    /// ```
    /// use exege::xdm::{Atomic, JNode, Sequence};
    /// let one = Sequence::from(Atomic::integer(1));
    /// assert_eq!(JNode::root(one.clone()).value(), &one);
    /// ```
    pub fn value(&self) -> &Sequence {
        &self.value
    }

    /// The entries of a map, the members of an array, or the items of
    /// a sequence of two or more.
    ///
    /// ```
    /// use exege::xdm::{Atomic, Item, JNode, Sequence};
    /// let two: Sequence =
    ///     [1, 2].map(|n| Item::from(Atomic::integer(n))).into_iter().collect();
    /// assert_eq!(JNode::children(&JNode::root(two)).len(), 2);
    /// let one = JNode::root(Sequence::from(Atomic::integer(1)));
    /// assert!(JNode::children(&one).is_empty());
    /// ```
    pub fn children(this: &Rc<Self>) -> Vec<Rc<Self>> {
        let child = |i: usize, key: Option<Atomic>, value: Sequence| {
            let place = i + 1;
            let key = key.unwrap_or_else(|| Atomic::integer(place as i64));
            let parent = Some(this.clone());
            Rc::new(JNode {
                parent,
                key: Some(key),
                place,
                value,
                tree: this.tree,
            })
        };
        match this.value.first() {
            Some(Item::Map(m)) if this.value.len() == 1 => m
                .entries()
                .iter()
                .enumerate()
                .map(|(i, (k, v))| child(i, Some(k.clone()), v.clone()))
                .collect(),
            Some(Item::Array(a)) if this.value.len() == 1 => a
                .members()
                .iter()
                .enumerate()
                .map(|(i, v)| child(i, None, v.clone()))
                .collect(),
            _ if this.value.len() > 1 => this
                .value
                .iter()
                .enumerate()
                .map(|(i, v)| child(i, None, Sequence::one(v.clone())))
                .collect(),
            _ => Vec::new(),
        }
    }

    /// What the `item` axis selects (XPath 4.0 §4.7.5.1).
    pub(crate) fn items(this: &Rc<Self>) -> Vec<Rc<Self>> {
        match this.value.len() {
            0 => Vec::new(),
            1 => alloc::vec![Rc::new(JNode {
                parent: Some(this.clone()),
                key: Some(Atomic::integer(1)),
                place: 0,
                value: this.value.clone(),
                tree: this.tree,
            })],
            _ => JNode::children(this),
        }
    }

    /// Whether only the `item` axis finds this node.
    pub(crate) fn is_item(&self) -> bool {
        self.parent.is_some() && self.place == 0
    }

    /// The topmost node and the places from there to here.
    fn path(&self) -> (&JNode, Vec<usize>) {
        let (mut top, mut path) = (self, Vec::new());
        while let Some(parent) = &top.parent {
            path.push(top.place);
            top = parent;
        }
        path.reverse();
        (top, path)
    }

    /// Document order. Trees keep one order among themselves while
    /// they live.
    /// A name that this node and equal ones share.
    pub(crate) fn id(&self) -> alloc::string::String {
        let (top, path) = self.path();
        let mut id = alloc::format!("j{:x}", top.tree);
        for step in path {
            id += &alloc::format!("x{step:x}");
        }
        id
    }

    pub(crate) fn order(&self, other: &Self) -> core::cmp::Ordering {
        let ((a, x), (b, y)) = (self.path(), other.path());
        core::ptr::from_ref(a)
            .cmp(&core::ptr::from_ref(b))
            .then_with(|| x.cmp(&y))
    }
}

impl PartialEq for JNode {
    fn eq(&self, other: &Self) -> bool {
        self.order(other).is_eq()
    }
}

impl fmt::Debug for JNode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JNode")
            .field("key", &self.key)
            .field("value", &self.value)
            .finish()
    }
}

/// A single XDM 4.0 item.
///
/// ```
/// use exege::xdm::{Atomic, Item};
/// let item: Item = Atomic::integer(5).into();
/// assert_eq!(item.as_atomic(), Some(&Atomic::integer(5)));
/// assert!(item.as_node().is_none());
/// ```
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Node(Node),
    Atomic(Atomic),
    Map(Rc<XdmMap>),
    Array(Rc<XdmArray>),
    Function(XdmFunction),
    /// A node in the tree of a map or array (XPath 4.0).
    JNode(Rc<JNode>),
}

impl Item {
    /// Returns the inner [`Node`] if this item is a node.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{DocId, Item, Node};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let mut doc = Document::new(&strings);
    /// let root = doc.new_element("root")?;
    /// let node = Node::dom(DocId(0), root);
    /// assert_eq!(Item::from(node.clone()).as_node(), Some(&node));
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn as_node(&self) -> Option<&Node> {
        match self {
            Item::Node(n) => Some(n),
            _ => None,
        }
    }

    /// Returns the inner [`Atomic`] if this item is an atomic value.
    ///
    /// ```
    /// use exege::xdm::{Atomic, Item};
    /// assert_eq!(Item::from(Atomic::boolean(false)).as_atomic(), Some(&Atomic::boolean(false)));
    /// ```
    pub fn as_atomic(&self) -> Option<&Atomic> {
        match self {
            Item::Atomic(a) => Some(a),
            _ => None,
        }
    }

    /// Returns the inner [`XdmMap`] if this item is a map.
    ///
    /// ```
    /// use exege::xdm::{Item, XdmMap};
    /// assert!(Item::from(XdmMap::new()).as_map().unwrap().is_empty());
    /// ```
    pub fn as_map(&self) -> Option<&XdmMap> {
        match self {
            Item::Map(m) => Some(m),
            _ => None,
        }
    }

    /// Returns the inner [`XdmArray`] if this item is an array.
    ///
    /// ```
    /// use exege::xdm::{Item, XdmArray};
    /// assert!(Item::from(XdmArray::new()).as_array().unwrap().is_empty());
    /// ```
    pub fn as_array(&self) -> Option<&XdmArray> {
        match self {
            Item::Array(a) => Some(a),
            _ => None,
        }
    }

    /// Returns the inner [`XdmFunction`] if this item is a function.
    ///
    /// ```
    /// use exege::xdm::{Item, XdmFunction};
    /// let f = XdmFunction::new(None, 1, ());
    /// assert_eq!(Item::from(f).as_function().unwrap().arity(), 1);
    /// ```
    pub fn as_function(&self) -> Option<&XdmFunction> {
        match self {
            Item::Function(f) => Some(f),
            _ => None,
        }
    }
}

impl From<Rc<JNode>> for Item {
    fn from(n: Rc<JNode>) -> Self {
        Item::JNode(n)
    }
}

impl From<Node> for Item {
    fn from(n: Node) -> Self {
        Item::Node(n)
    }
}

impl From<Atomic> for Item {
    fn from(a: Atomic) -> Self {
        Item::Atomic(a)
    }
}

impl From<XdmMap> for Item {
    fn from(m: XdmMap) -> Self {
        Item::Map(Rc::new(m))
    }
}

impl From<XdmArray> for Item {
    fn from(a: XdmArray) -> Self {
        Item::Array(Rc::new(a))
    }
}

impl From<XdmFunction> for Item {
    fn from(f: XdmFunction) -> Self {
        Item::Function(f)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
enum Repr {
    #[default]
    Empty,
    One(Item),
    Many(Rc<Vec<Item>>),
}

/// An ordered, flat sequence of zero or more XDM 4.0 [`Item`]s.
///
/// Clones share multi-item storage until a write. Empty sequences
/// and singletons stay inline.
///
/// ```
/// use exege::xdm::{Atomic, Item, Sequence};
/// let empty = Sequence::empty();
/// assert!(empty.is_empty());
/// let one = Sequence::from(Atomic::integer(7));
/// assert_eq!(one.len(), 1);
/// let many = one.concat(Sequence::from(Atomic::string("seven")));
/// assert_eq!(many.len(), 2);
/// assert_eq!(many.get(1), Some(&Item::from(Atomic::string("seven"))));
/// ```
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sequence {
    repr: Repr,
}

impl Sequence {
    /// Creates an empty sequence.
    ///
    /// ```
    /// use exege::xdm::Sequence;
    /// assert_eq!(Sequence::empty().len(), 0);
    /// ```
    pub fn empty() -> Self {
        Sequence { repr: Repr::Empty }
    }

    /// Creates a singleton sequence holding `item`.
    ///
    /// ```
    /// use exege::xdm::{Atomic, Sequence};
    /// let s = Sequence::one(Atomic::boolean(true).into());
    /// assert_eq!(s.len(), 1);
    /// ```
    pub fn one(item: Item) -> Self {
        Sequence { repr: Repr::One(item) }
    }

    /// Builds a sequence from an iterator of items.
    ///
    /// ```
    /// use exege::xdm::{Atomic, Sequence};
    /// let s = Sequence::from_items([Atomic::integer(1).into(), Atomic::integer(2).into()]);
    /// assert_eq!(s.len(), 2);
    /// ```
    pub fn from_items(iter: impl IntoIterator<Item = Item>) -> Self {
        iter.into_iter().collect()
    }

    /// Returns the number of items.
    ///
    /// ```
    /// use exege::xdm::Sequence;
    /// assert_eq!(Sequence::empty().len(), 0);
    /// ```
    pub fn len(&self) -> usize {
        match &self.repr {
            Repr::Empty => 0,
            Repr::One(_) => 1,
            Repr::Many(v) => v.len(),
        }
    }

    /// Tests whether the sequence is empty.
    ///
    /// ```
    /// use exege::xdm::Sequence;
    /// assert!(Sequence::empty().is_empty());
    /// ```
    pub fn is_empty(&self) -> bool {
        matches!(self.repr, Repr::Empty)
    }

    /// Returns the first item, or `None` if empty.
    ///
    /// ```
    /// use exege::xdm::{Atomic, Sequence};
    /// let s = Sequence::from(Atomic::integer(3));
    /// assert_eq!(s.first().unwrap().as_atomic(), Some(&Atomic::integer(3)));
    /// ```
    pub fn first(&self) -> Option<&Item> {
        self.get(0)
    }

    /// Returns the item at zero-based index `i`.
    ///
    /// ```
    /// use exege::xdm::{Atomic, Sequence};
    /// let s = Sequence::from_items([Atomic::integer(1).into(), Atomic::integer(2).into()]);
    /// assert_eq!(s.get(1).unwrap().as_atomic(), Some(&Atomic::integer(2)));
    /// assert!(s.get(2).is_none());
    /// ```
    pub fn get(&self, i: usize) -> Option<&Item> {
        match &self.repr {
            Repr::Empty => None,
            Repr::One(item) => (i == 0).then_some(item),
            Repr::Many(v) => v.get(i),
        }
    }

    /// Iterates over the items by reference.
    ///
    /// ```
    /// use exege::xdm::{Atomic, Sequence};
    /// let s = Sequence::from_items([Atomic::integer(1).into(), Atomic::integer(2).into()]);
    /// assert_eq!(s.iter().count(), 2);
    /// ```
    pub fn iter(&self) -> SequenceIter<'_> {
        SequenceIter { seq: self, index: 0 }
    }

    /// Appends one item to the end of this sequence.
    ///
    /// ```
    /// use exege::xdm::{Atomic, Sequence};
    /// let mut s = Sequence::empty();
    /// s.push(Atomic::integer(1).into());
    /// s.push(Atomic::integer(2).into());
    /// assert_eq!(s.len(), 2);
    /// ```
    pub fn push(&mut self, item: Item) {
        match core::mem::take(&mut self.repr) {
            Repr::Empty => self.repr = Repr::One(item),
            Repr::One(first) => {
                self.repr = Repr::Many(Rc::new(alloc::vec![first, item]));
            }
            Repr::Many(mut v) => {
                Rc::make_mut(&mut v).push(item);
                self.repr = Repr::Many(v);
            }
        }
    }

    /// Concatenates `other` onto the end of `self`.
    ///
    /// ```
    /// use exege::xdm::{Atomic, Sequence};
    /// let a = Sequence::from(Atomic::integer(1));
    /// let b = Sequence::from(Atomic::integer(2));
    /// assert_eq!(a.concat(b).len(), 2);
    /// ```
    pub fn concat(mut self, other: Self) -> Self {
        match other.repr {
            Repr::Empty => self,
            Repr::One(item) => {
                self.push(item);
                self
            }
            Repr::Many(mut items) => match self.repr {
                Repr::Empty => Sequence { repr: Repr::Many(items) },
                Repr::One(first) => {
                    Rc::make_mut(&mut items).insert(0, first);
                    Sequence { repr: Repr::Many(items) }
                }
                Repr::Many(mut v) => {
                    let dst = Rc::make_mut(&mut v);
                    match Rc::try_unwrap(items) {
                        Ok(items) => dst.extend(items),
                        Err(shared) => dst.extend_from_slice(&shared),
                    }
                    Sequence { repr: Repr::Many(v) }
                }
            },
        }
    }

    /// Computes the Effective Boolean Value (XPath 4.0 §2.4.3).
    ///
    /// - Empty sequence -> `false`.
    /// - First item is a node -> `true`.
    /// - Singleton atomic value -> [`Atomic::effective_boolean_value`].
    /// - Anything else -> [`ErrorCode::Forg0006`].
    ///
    /// ```
    /// use exege::xdm::{Atomic, Sequence};
    /// use exege::ErrorCode;
    /// assert!(!Sequence::empty().effective_boolean_value()?);
    /// assert!(Sequence::from(Atomic::string("x")).effective_boolean_value()?);
    /// let two = Sequence::from_items([Atomic::integer(1).into(), Atomic::integer(2).into()]);
    /// assert_eq!(two.effective_boolean_value().unwrap_err().code(), ErrorCode::Forg0006);
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn effective_boolean_value(&self) -> Result<bool> {
        match &self.repr {
            Repr::Empty => Ok(false),
            Repr::One(Item::Node(_) | Item::JNode(_)) => Ok(true),
            Repr::One(Item::Atomic(a)) => a.effective_boolean_value(),
            Repr::Many(v)
                if matches!(
                    v.first(),
                    Some(Item::Node(_) | Item::JNode(_))
                ) =>
            {
                Ok(true)
            }
            _ => Err(Error::new(
                ErrorCode::Forg0006,
                "effective boolean value is not defined for this sequence",
            )),
        }
    }
}

/// Iterator over references to items in a [`Sequence`].
///
/// ```
/// use exege::xdm::{Atomic, Item, Sequence};
/// let seq: Sequence =
///     (1..=3).map(|n| Item::Atomic(Atomic::integer(n))).collect();
/// let mut items = seq.iter();
/// assert_eq!(items.len(), 3);
/// assert_eq!(items.next(), seq.first());
/// assert_eq!(items.len(), 2);
/// ```
pub struct SequenceIter<'a> {
    seq: &'a Sequence,
    index: usize,
}

impl<'a> Iterator for SequenceIter<'a> {
    type Item = &'a Item;

    fn next(&mut self) -> Option<Self::Item> {
        let item = self.seq.get(self.index)?;
        self.index += 1;
        Some(item)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.seq.len().saturating_sub(self.index);
        (rem, Some(rem))
    }
}

impl ExactSizeIterator for SequenceIter<'_> {}

impl From<Item> for Sequence {
    fn from(item: Item) -> Self {
        Sequence::one(item)
    }
}

impl From<Atomic> for Sequence {
    fn from(a: Atomic) -> Self {
        Sequence::one(Item::Atomic(a))
    }
}

impl From<Node> for Sequence {
    fn from(n: Node) -> Self {
        Sequence::one(Item::Node(n))
    }
}

impl FromIterator<Item> for Sequence {
    fn from_iter<T: IntoIterator<Item = Item>>(iter: T) -> Self {
        let mut seq = Sequence::empty();
        for item in iter {
            seq.push(item);
        }
        seq
    }
}

impl<'a> IntoIterator for &'a Sequence {
    type Item = &'a Item;
    type IntoIter = SequenceIter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl IntoIterator for Sequence {
    type Item = Item;
    type IntoIter = alloc::vec::IntoIter<Item>;

    fn into_iter(self) -> Self::IntoIter {
        match self.repr {
            Repr::Empty => Vec::new().into_iter(),
            Repr::One(item) => alloc::vec![item].into_iter(),
            Repr::Many(v) => Rc::unwrap_or_clone(v).into_iter(),
        }
    }
}
