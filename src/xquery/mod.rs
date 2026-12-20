// src/xquery/mod.rs
//
// W3C XQuery 4.0 core
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! W3C XQuery 4.0 draft compiler and evaluator layered onto
//! [`crate::xpath`] and [`exi::dom::Document`] (feature `xquery`).
//!
//! Supports:
//! - Optional `xquery version "4.0";`
//! - Prolog: `declare namespace`, `declare default element namespace`,
//!   `declare variable` (including `external`), and `declare function`
//!   (with `local` pre-bound to
//!   `http://www.w3.org/2005/xquery-local-functions`)
//! - Full FLWOR: `for $x [at $pos] in`, `let $y :=`, `where`,
//!   `order by ... [ascending|descending]`, `count $c`, `return`
//! - Direct XML element constructors (`<el a="{expr}">text{expr}</el>`)
//!   and computed constructors (`element`, `attribute`, `text`,
//!   `comment`, `processing-instruction`)
//! - Embedded XPath 4.0 expressions (HOFs, maps, arrays, regex, JSON,
//!   dates/durations, types)
//!
//! ```
//! # use exi::dom::Document;
//! # use exi::strings::{GlobalConfig, GlobalStrings};
//! use exege::xquery::{Query, QueryOptions};
//! # let strings = GlobalStrings::new(GlobalConfig::new())?;
//! let src = Document::parse_xml(
//!     &strings,
//!     br#"<books><book price="12">One</book><book price="25">Two</book></books>"#,
//! )?;
//! let q = Query::compile(
//!     r#"<expensive>{
//!          for $b in /books/book
//!          where $b/@price > 15
//!          return <title>{string($b)}</title>
//!        }</expensive>"#,
//! )?;
//! let out = q.evaluate_to_doc(&src, &QueryOptions::new())?;
//! assert_eq!(out.to_xml()?, "<expensive><title>Two</title></expensive>");
//! # Ok::<(), Box<dyn core::error::Error>>(())
//! ```

pub mod eval;
pub mod parser;

use alloc::boxed::Box;
use alloc::vec::Vec;
use exi::OwnedName;

use crate::xpath::{Expr, StaticContext};

/// Default namespace URI for `local:` functions in XQuery.
pub const LOCAL_NS: &str = "http://www.w3.org/2005/xquery-local-functions";

/// A compiled `declare variable` declaration.
#[derive(Clone, Debug)]
pub struct VarDecl {
    pub name: OwnedName,
    pub external: bool,
    pub expr: Option<XQExpr>,
}

/// A compiled `declare function` declaration.
#[derive(Clone, Debug)]
pub struct FunctionDecl {
    pub name: OwnedName,
    pub params: Vec<OwnedName>,
    pub body: XQExpr,
}

/// A single clause in a FLWOR expression.
#[derive(Clone, Debug)]
pub enum FlworClause {
    For {
        var: OwnedName,
        pos_var: Option<OwnedName>,
        expr: Expr,
    },
    Let {
        var: OwnedName,
        expr: XQExpr,
    },
    Where(Expr),
    OrderBy {
        expr: Expr,
        descending: bool,
    },
    Count(OwnedName),
}

/// Content inside a direct XML element constructor.
#[derive(Clone, Debug)]
pub enum DirContent {
    Text(Box<str>),
    Expr(XQExpr),
    Element(DirElement),
}

/// A direct XML element constructor (`<tag attr="{...}">...</tag>`).
#[derive(Clone, Debug)]
pub struct DirElement {
    pub name: OwnedName,
    pub attrs: Vec<(OwnedName, Vec<DirContent>)>,
    pub content: Vec<DirContent>,
}

/// An XQuery 4.0 expression node layered on XPath 4.0 [`Expr`].
#[derive(Clone, Debug)]
pub enum XQExpr {
    XPath(Expr),
    Sequence(Vec<XQExpr>),
    Flwor { clauses: Vec<FlworClause>, ret: Box<XQExpr> },
    DirectElement(DirElement),
    ComputedElement { name: Expr, body: Box<XQExpr> },
    ComputedAttribute { name: Expr, body: Box<XQExpr> },
    ComputedText(Box<XQExpr>),
    ComputedComment(Box<XQExpr>),
    ComputedPI { name: Expr, body: Box<XQExpr> },
}

/// A compiled XQuery 4.0 query module.
///
/// ```
/// use exege::xquery::Query;
/// let q = Query::compile("declare function local:sq($x) { $x * $x }; local:sq(7)")?;
/// assert_eq!(q.function_count(), 1);
/// # Ok::<(), exege::Error>(())
/// ```
#[derive(Clone, Debug)]
pub struct Query {
    pub(crate) static_ctx: StaticContext,
    pub(crate) vars: Vec<VarDecl>,
    pub(crate) functions: Vec<FunctionDecl>,
    pub(crate) body: XQExpr,
}

impl Query {
    /// Compiles an XQuery 4.0 source string.
    ///
    /// ```
    /// use exege::xquery::Query;
    /// use exege::ErrorCode;
    /// assert!(Query::compile("1 + 2").is_ok());
    /// assert_eq!(Query::compile("").unwrap_err().code(), ErrorCode::Xpst0003);
    /// ```
    pub fn compile(source: &str) -> crate::Result<Self> {
        parser::compile_query(source)
    }

    /// Returns the number of declared functions in the prolog.
    ///
    /// ```
    /// use exege::xquery::Query;
    /// assert_eq!(Query::compile("1")?.function_count(), 0);
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn function_count(&self) -> usize {
        self.functions.len()
    }

    /// Returns the number of declared variables in the prolog.
    ///
    /// ```
    /// use exege::xquery::Query;
    /// assert_eq!(Query::compile("declare variable $x := 1; $x")?.var_count(), 1);
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn var_count(&self) -> usize {
        self.vars.len()
    }
}

pub use eval::QueryOptions;
