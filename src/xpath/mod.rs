// src/xpath/mod.rs
//
// W3C XPath 4.0 core
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! W3C XPath 4.0 draft parser and evaluator over [`crate::xdm`].
//!
//! | Module | Holds |
//! |---|---|
//! | [`lexer`] | Tokenizer with nested comments, NCName hyphens, and `Q{uri}local` |
//! | [`ast`] | [`Expr`], [`Axis`], [`NodeTest`], [`NameTest`], [`QNameRef`], operators |
//! | [`parser`] | Recursive-descent [`parse`] |
//! | [`eval`] | [`StaticContext`], [`DynamicContext`], [`evaluate`], and core F&O 4.0 functions |
//!
//! ```
//! # use exi::dom::Document;
//! # use exi::strings::{GlobalConfig, GlobalStrings};
//! use exege::xpath::evaluate;
//!
//! # let strings = GlobalStrings::new(GlobalConfig::new())?;
//! let doc = Document::parse_xml(
//!     &strings,
//!     br#"<books><book price="12">One</book><book price="25">Two</book></books>"#,
//! )?;
//! let titles = evaluate("/books/book[@price > 15] => string()", &doc)?;
//! assert_eq!(
//!     titles.first().unwrap().as_atomic().unwrap().to_xpath_string(),
//!     "Two"
//! );
//! # Ok::<(), Box<dyn core::error::Error>>(())
//! ```

pub mod ast;
mod decimal_format;
pub mod eval;
pub mod json;
pub mod lexer;
pub mod parser;
pub mod regex;

pub use ast::{
    Axis, BinaryOp, Expr, ItemType, JKey, LookupKey, NameTest, NodeKind,
    NodeTest, Occurrence, QNameRef, SequenceType, SingleType, Step, UnaryOp,
};
pub use decimal_format::DecimalFormat;
pub use eval::{
    CompiledXPath, DynamicContext, HostFunctions, StaticContext, TextResolver,
    evaluate,
};
pub use parser::{parse, parse_nested, parse_xpath31};
