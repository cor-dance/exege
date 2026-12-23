// src/xslt/mod.rs
//
// W3C XSLT 4.0 core
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! W3C XSLT 4.0 draft compiler and transformer over
//! [`exi::dom::Document`] (feature `xslt`).
//!
//! | Module | Holds |
//! |---|---|
//! | [`avt`] | [`ValueTemplate`] attribute and text value templates |
//! | [`pattern`] | [`Pattern`] match patterns and default priorities |
//! | [`compile`] | [`Stylesheet`], [`Template`], and [`Instruction`] IR |
//! | [`eval`] | [`TransformOptions`] and [`Stylesheet::transform`] |
//!
//! ```
//! # use exi::dom::Document;
//! # use exi::strings::{GlobalConfig, GlobalStrings};
//! use exege::xslt::Stylesheet;
//!
//! # let strings = GlobalStrings::new(GlobalConfig::new())?;
//! let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
//!   <xsl:template match="item"><li xsl:expand-text="yes">{@name}: {.}</li></xsl:template>
//!   <xsl:template match="/list"><ul><xsl:apply-templates select="item"/></ul></xsl:template>
//! </xsl:stylesheet>"#;
//! let src = Document::parse_xml(&strings, br#"<list><item name="a">1</item></list>"#)?;
//! let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
//! let out = sheet.transform(&src)?;
//! assert_eq!(out.to_xml()?, "<ul><li>a: 1</li></ul>");
//! # Ok::<(), Box<dyn core::error::Error>>(())
//! ```

pub mod avt;
pub mod compile;
pub mod eval;
mod number;
mod package;
pub mod pattern;
mod refs;
mod sort;
mod stream;
mod syntax;

pub use avt::{TemplatePart, ValueTemplate};
#[cfg(feature = "std")]
pub use compile::DirResolver;
pub use compile::{
    CatchClause, CompileOptions, DocumentResolver, EvaluateSpec, FunctionDecl,
    GroupSpec, Instruction, KeyDecl, MemoryDocResolver, MemoryResolver,
    ModeName, ModuleResolver, NumberLevel, OutputProperties, ParamDecl,
    ResolvedModule, SortKey, Stylesheet, Template, Validation, ValidationSpec,
    VarValue, XSL_NS,
};
pub use eval::{
    MessageListener, ResultDocument, TransformOptions, TransformOutput,
};
pub use pattern::Pattern;
