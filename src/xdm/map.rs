// src/xdm/map.rs
//
// XDM 4.0 maps that share their entries
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Maps from the W3C XQuery and XPath Data Model (XDM) 4.0 draft
//! §2.8, keyed by `op:same-key`, with their entries in order.
//!
//! Maps never change in XPath: `map:put` returns another map. A small
//! map is a list, and copied. A larger one is two trees whose nodes
//! are shared:
//!
//! | Tree | Leads from | To |
//! |---|---|---|
//! | `Node` | a place in the order | the entry |
//! | `Index` | the hash of a key | its place |
//!
//! Each level takes four bits, so a change copies one node of up to 16
//! parts in each level. A node that no other map shares is changed
//! where it is.

use alloc::rc::Rc;
use alloc::vec::Vec;
use core::iter::FusedIterator;
use core::slice;

use exi::OwnedName;

use crate::xdm::atomic::Atomic;
use crate::xdm::item::Sequence;

type Entry = (Atomic, Sequence);

/// An XDM 4.0 map (keyed by [`Atomic::same_key`]).
///
/// A copy shares its entries with the original, and so does a map that
/// [`put`](Self::put) returns.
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
#[derive(Clone, Debug, Default)]
pub struct XdmMap {
    store: Store,
    /// The labeled record type this is an instance of.
    label: Option<Rc<OwnedName>>,
    /// Nominal identity of a declared record type (`0` when shared by
    /// name alone, such as built-in records).
    label_id: u64,
    /// Binary keys of different types differ, as in XPath 3.1.
    binary_apart: bool,
}

/// Maps with fewer entries than this are searched from the start.
const SMALL_MAP: usize = 9;

#[derive(Clone, Debug)]
enum Store {
    Few(Vec<Entry>),
    Many(Tree),
}

impl Default for Store {
    fn default() -> Self {
        Store::Few(Vec::new())
    }
}

/// The bits of a place or hash that one level takes.
const BITS: u32 = 4;
const WIDTH: usize = 1 << BITS;

#[derive(Clone, Debug)]
struct Tree {
    root: Rc<Node>,
    /// The bits below those that the root takes.
    shift: u32,
    /// The places used. A removed entry leaves its place empty.
    places: usize,
    live: usize,
    index: Rc<Index>,
}

#[derive(Clone, Debug)]
enum Node {
    Leaf(Vec<Option<Entry>>),
    Branch(Vec<Rc<Node>>),
}

/// The part of `bits` that chooses a child at this level.
fn child(bits: u64, shift: u32) -> usize {
    (bits >> shift) as usize % WIDTH
}

impl Tree {
    fn new(entries: impl IntoIterator<Item = Entry>) -> Self {
        let mut tree = Tree {
            root: Rc::new(Node::Leaf(Vec::new())),
            shift: 0,
            places: 0,
            live: 0,
            index: Rc::new(Index::Leaf(Vec::new())),
        };
        for entry in entries {
            tree.push(entry);
        }
        tree
    }

    /// The leaf with the place `at`.
    fn leaf(&self, at: usize) -> &[Option<Entry>] {
        let mut node = &*self.root;
        let mut shift = self.shift;
        loop {
            match node {
                Node::Leaf(entries) => return entries,
                Node::Branch(nodes) => {
                    node = &nodes[child(at as u64, shift)];
                    shift -= BITS;
                }
            }
        }
    }

    fn get(&self, at: usize) -> Option<&Entry> {
        self.leaf(at)[at % WIDTH].as_ref()
    }

    /// The place `at`, in nodes that no other map shares. The place
    /// after the last is added.
    fn slot(&mut self, at: usize) -> &mut Option<Entry> {
        if at >> self.shift == WIDTH {
            let root = Node::Branch(alloc::vec![self.root.clone()]);
            self.root = Rc::new(root);
            self.shift += BITS;
        }
        let mut node = Rc::make_mut(&mut self.root);
        let mut shift = self.shift;
        loop {
            match node {
                Node::Leaf(entries) => {
                    let i = at % WIDTH;
                    if i == entries.len() {
                        entries.push(None);
                    }
                    return &mut entries[i];
                }
                Node::Branch(nodes) => {
                    let i = child(at as u64, shift);
                    shift -= BITS;
                    if i == nodes.len() {
                        nodes.push(Rc::new(match shift {
                            0 => Node::Leaf(Vec::new()),
                            _ => Node::Branch(Vec::new()),
                        }));
                    }
                    node = Rc::make_mut(&mut nodes[i]);
                }
            }
        }
    }

    fn push(&mut self, entry: Entry) {
        let at = self.places;
        Index::add(&mut self.index, key_hash(&entry.0), at, 0);
        *self.slot(at) = Some(entry);
        self.places += 1;
        self.live += 1;
    }

    fn remove(&mut self, at: usize) -> Option<Sequence> {
        let (key, value) = self.slot(at).take()?;
        Index::remove(&mut self.index, key_hash(&key), at, 0);
        self.live -= 1;
        // Empty places cost time and memory, so most must be in use.
        if self.places > 2 * WIDTH && self.live < self.places / 2 {
            let live = (0..self.places).filter_map(|i| self.get(i).cloned());
            *self = Tree::new(live);
        }
        Some(value)
    }
}

/// Places by the hash of their keys. [`Atomic::same_key`] still decides
/// whether keys are the same.
#[derive(Clone, Debug)]
enum Index {
    Leaf(Vec<(u64, usize)>),
    Branch([Option<Rc<Index>>; WIDTH]),
}

impl Index {
    fn find(&self, hash: u64, is: &dyn Fn(usize) -> bool) -> Option<usize> {
        let mut index = self;
        let mut shift = 0;
        loop {
            match index {
                Index::Leaf(places) => {
                    return places
                        .iter()
                        .find(|(h, at)| *h == hash && is(*at))
                        .map(|(_, at)| *at);
                }
                Index::Branch(parts) => {
                    index = parts[child(hash, shift)].as_deref()?;
                    shift += BITS;
                }
            }
        }
    }

    fn add(this: &mut Rc<Index>, hash: u64, at: usize, shift: u32) {
        match Rc::make_mut(this) {
            Index::Branch(parts) => {
                match &mut parts[child(hash, shift)] {
                    Some(part) => Index::add(part, hash, at, shift + BITS),
                    part => {
                        let places = alloc::vec![(hash, at)];
                        *part = Some(Rc::new(Index::Leaf(places)));
                    }
                }
                return;
            }
            Index::Leaf(places) => {
                places.push((hash, at));
                // Keys with one hash cannot be told apart by it.
                let alike = places.iter().all(|(h, _)| *h == hash);
                if places.len() <= WIDTH || alike || shift >= u64::BITS {
                    return;
                }
            }
        }
        let full = core::mem::replace(this, Rc::new(Index::Leaf(Vec::new())));
        let Index::Leaf(places) = &*full else { return };
        let mut parts = Rc::new(Index::Branch([const { None }; WIDTH]));
        for (h, at) in places {
            Index::add(&mut parts, *h, *at, shift);
        }
        *this = parts;
    }

    fn remove(this: &mut Rc<Index>, hash: u64, at: usize, shift: u32) {
        match Rc::make_mut(this) {
            Index::Leaf(places) => places.retain(|(_, i)| *i != at),
            Index::Branch(parts) => {
                if let Some(part) = &mut parts[child(hash, shift)] {
                    Index::remove(part, hash, at, shift + BITS);
                }
            }
        }
    }
}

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

impl PartialEq for XdmMap {
    /// Whether the entries are equal and in the same order.
    fn eq(&self, other: &Self) -> bool {
        self.label == other.label
            && self.binary_apart == other.binary_apart
            && self.entries().eq(other.entries())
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
        match &self.store {
            Store::Few(entries) => entries.len(),
            Store::Many(tree) => tree.live,
        }
    }

    /// Tests whether the map has no entries.
    ///
    /// ```
    /// use exege::xdm::XdmMap;
    /// assert!(XdmMap::new().is_empty());
    /// ```
    pub fn is_empty(&self) -> bool {
        self.len() == 0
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
        let at = self.position(key)?;
        match &self.store {
            Store::Few(entries) => Some(&entries[at].1),
            Store::Many(tree) => tree.get(at).map(|(_, v)| v),
        }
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
        let at = self.position(&key);
        match &mut self.store {
            Store::Few(entries) => {
                if let Some(at) = at {
                    entries[at] = (key, value);
                    return;
                }
                if entries.is_empty() {
                    // Many maps have one entry.
                    entries.reserve_exact(1);
                }
                entries.push((key, value));
                if entries.len() >= SMALL_MAP {
                    let entries = core::mem::take(entries);
                    self.store = Store::Many(Tree::new(entries));
                }
            }
            Store::Many(tree) => match at {
                Some(at) => *tree.slot(at) = Some((key, value)),
                None => tree.push((key, value)),
            },
        }
    }

    /// Removes the entry matching `key` and returns its value.
    ///
    /// ```
    /// use exege::xdm::{Atomic, Sequence, XdmMap};
    /// let mut m = XdmMap::new().put(Atomic::integer(1), Sequence::empty());
    /// assert!(m.remove(&Atomic::double(1.0)).is_some());
    /// assert!(m.is_empty());
    /// ```
    pub fn remove(&mut self, key: &Atomic) -> Option<Sequence> {
        let at = self.position(key)?;
        match &mut self.store {
            Store::Few(entries) => Some(entries.remove(at).1),
            Store::Many(tree) => tree.remove(at),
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
        match &self.store {
            Store::Few(entries) => {
                entries.iter().position(|(k, _)| self.same_key(k, key))
            }
            Store::Many(tree) => tree.index.find(key_hash(key), &|at| {
                tree.get(at).is_some_and(|(k, _)| self.same_key(k, key))
            }),
        }
    }

    /// Returns a new map with `(key, value)` inserted or replaced. The
    /// two maps share the entries that did not change.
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
        out.label_id = 0;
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

    pub(crate) fn label_id(&self) -> u64 {
        self.label_id
    }

    pub(crate) fn without_label(mut self) -> Self {
        self.label = None;
        self.label_id = 0;
        self
    }

    pub(crate) fn with_label(mut self, label: OwnedName) -> Self {
        self.label = Some(Rc::new(label));
        self.label_id = 0;
        self
    }

    pub(crate) fn with_label_id(mut self, label: OwnedName, id: u64) -> Self {
        self.label = Some(Rc::new(label));
        self.label_id = id;
        self
    }

    /// Returns the stored key/value pairs in insertion order.
    ///
    /// ```
    /// use exege::xdm::{Atomic, Sequence, XdmMap};
    /// let m = XdmMap::new().put(Atomic::string("x"), Sequence::empty());
    /// assert_eq!(m.entries().len(), 1);
    /// ```
    pub fn entries(&self) -> Entries<'_> {
        let (few, tree) = match &self.store {
            Store::Few(entries) => (&entries[..], None),
            Store::Many(tree) => (&[][..], Some(tree)),
        };
        Entries {
            few: few.iter(),
            leaf: [].iter(),
            tree,
            next: 0,
            left: self.len(),
        }
    }
}

/// The entries of an [`XdmMap`] in order, from [`XdmMap::entries`].
///
/// ```
/// use exege::xdm::{Atomic, Sequence, XdmMap};
/// let mut m = XdmMap::new();
/// for n in [3, 1, 2] {
///     m.insert(Atomic::integer(n), Sequence::empty());
/// }
/// let keys = m.entries().iter().map(|(key, _)| key.to_xpath_string());
/// assert_eq!(keys.collect::<String>(), "312");
/// ```
#[derive(Clone, Debug)]
pub struct Entries<'a> {
    few: slice::Iter<'a, Entry>,
    leaf: slice::Iter<'a, Option<Entry>>,
    tree: Option<&'a Tree>,
    /// The first place of the next leaf.
    next: usize,
    left: usize,
}

impl<'a> Entries<'a> {
    /// The entries that are left, from the start again.
    ///
    /// ```
    /// use exege::xdm::{Atomic, Sequence, XdmMap};
    /// let m = XdmMap::new().put(Atomic::integer(1), Sequence::empty());
    /// let entries = m.entries();
    /// assert_eq!(entries.iter().count(), 1);
    /// assert_eq!(entries.iter().count(), 1);
    /// ```
    pub fn iter(&self) -> Entries<'a> {
        self.clone()
    }
}

impl<'a> Iterator for Entries<'a> {
    type Item = &'a (Atomic, Sequence);

    fn next(&mut self) -> Option<Self::Item> {
        let Some(tree) = self.tree else {
            let entry = self.few.next()?;
            self.left -= 1;
            return Some(entry);
        };
        loop {
            if let Some(entry) = self.leaf.find_map(Option::as_ref) {
                self.left -= 1;
                return Some(entry);
            }
            if self.next >= tree.places {
                return None;
            }
            self.leaf = tree.leaf(self.next).iter();
            self.next += WIDTH;
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.left, Some(self.left))
    }
}

impl ExactSizeIterator for Entries<'_> {}

impl FusedIterator for Entries<'_> {}
