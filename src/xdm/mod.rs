// src/xdm/mod.rs
//
// W3C XQuery and XPath Data Model (XDM) 4.0
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! W3C XQuery and XPath Data Model (XDM) 4.0 built on
//! [`exi::dom::Document`].
//!
//! | Module | Holds |
//! |---|---|
//! | [`atomic`] | [`Atomic`], [`AtomicType`], [`Integer`], [`DecimalValue`], [`Duration`], and [`exi::Value`] conversions |
//! | [`item`] | [`DocId`], [`Node`], [`NamespaceNode`], [`XdmMap`], [`XdmArray`], [`XdmFunction`], [`Item`], and [`Sequence`] |
//! | [`tree`] | [`TreeView`], [`DocSet`], [`XdmNodeKind`], and [`AtomizationMode`] |
//!
//! ```
//! # use exi::dom::Document;
//! # use exi::strings::{GlobalConfig, GlobalStrings};
//! use exege::xdm::{Atomic, AtomizationMode, TreeView, XdmNodeKind};
//!
//! # let strings = GlobalStrings::new(GlobalConfig::new())?;
//! let mut doc = Document::new(&strings);
//! let root = doc.new_element("order")?;
//! doc.set_root(root)?;
//! let total = doc.set_attribute_value(
//!     root,
//!     "total",
//!     exi::OwnedValue::Decimal(exi::Decimal::new(false, 19, 95, 2)),
//! )?;
//! let view = TreeView::new(&doc);
//! assert_eq!(view.kind(root), Some(XdmNodeKind::Element));
//! assert_eq!(view.fast_f64(total)?, 19.95);
//! assert_eq!(
//!     view.atomize(total, AtomizationMode::Untyped)?,
//!     [Atomic::untyped("19.95")]
//! );
//! assert_eq!(
//!     view.atomize(total, AtomizationMode::Typed)?[0].to_xpath_string(),
//!     "19.95"
//! );
//! # Ok::<(), Box<dyn core::error::Error>>(())
//! ```

pub mod atomic;
pub mod item;
pub(crate) mod lexical;
pub mod map;
pub mod tree;

pub use atomic::{
    Atomic, AtomicType, DecimalValue, DerivedIntegerType, DerivedStringType,
    Duration, DurationKind, Integer, exi_float_to_f64, exi_value_to_f64,
    f64_to_exi_float, parse_date_time,
};
pub use item::{
    DocId, Item, JNode, NamespaceNode, Node, Sequence, SequenceIter, XdmArray,
    XdmFunction,
};
pub use map::{Entries, XdmMap};
#[cfg(feature = "xslt")]
pub(crate) use tree::Detached;
pub use tree::{AtomizationMode, DocSet, TreeView, XdmNodeKind};
