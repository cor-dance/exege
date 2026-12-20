// src/lib.rs
//
// Rust library
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! W3C XPath 4.0, XQuery 4.0, and XSLT 4.0 built on [`exi`].
//!
//! Work starts with XDM 4.0 and XPath 4.0 on `exi::dom::Document`
//! toward XSLT 4.0, with XQuery 4.0 planned to share the same core.
//! The doc comments are the specification the bodies are written from;
//! each public item gets examples that serve as its unit tests.
//!
//! # Modules
//!
//! | Module | Holds |
//! |---|---|
//! | [`error`] | W3C error codes and [`Error`] |
//! | [`xdm`] | XDM 4.0 values, sequences, and [`exi::dom::Document`] view |
//! | [`xpath`] | XPath 4.0 lexer, parser, and evaluator |
//! | `xslt` | XSLT 4.0 compiler and transformer (feature `xslt`) |
//! | `xquery` | XQuery 4.0 compiler and evaluator (feature `xquery`) |
//!
//! # Example
//!
//! ```
//! # use exi::dom::Document;
//! # use exi::strings::{GlobalConfig, GlobalStrings};
//! use exege::xdm::{AtomizationMode, TreeView};
//!
//! # let strings = GlobalStrings::new(GlobalConfig::new())?;
//! let mut doc = Document::new(&strings);
//! let root = doc.new_element("reading")?;
//! doc.set_root(root)?;
//! let count = doc.set_attribute_value(root, "count", exi::OwnedValue::Int(4))?;
//! let view = TreeView::new(&doc);
//! assert_eq!(view.fast_f64(count)?, 4.0);
//! assert_eq!(view.atomize(count, AtomizationMode::Untyped)?[0].to_xpath_string(), "4");
//! # Ok::<(), Box<dyn core::error::Error>>(())
//! ```

#![no_std]
#![forbid(unsafe_op_in_unsafe_fn)]
#![deny(rustdoc::broken_intra_doc_links, rustdoc::private_intra_doc_links)]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

pub mod error;
pub mod xdm;
pub mod xpath;
#[cfg(feature = "xquery")]
pub mod xquery;
#[cfg(feature = "xslt")]
pub mod xslt;

pub use error::{Error, ErrorCode, Result};
