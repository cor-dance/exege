// src/xquery/ast.rs
//
// XQuery abstract syntax tree
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! The expressions XQuery adds to XPath (XQuery 4.0 §4).
//!
//! An [`XQExpr`] sits inside [`Expr::XQuery`], so it can appear
//! wherever an XPath expression can. The parser resolves every name to
//! a URI and local name, because direct constructors change the
//! namespaces in scope.

use alloc::boxed::Box;
use alloc::vec::Vec;

use exi::OwnedName;

pub use crate::xpath::eval::build::types::{
    Bindings, Constructor, ConstructorName, NodeConstructor, Scope,
};
use crate::xpath::{Expr, NameTest, QNameRef, SequenceType};

/// Mode of a `validate` expression (XQuery 4.0 §4.14).
///
/// ```
/// use exege::xquery::ast::ValidateMode;
/// assert_eq!(ValidateMode::Strict, ValidateMode::Strict);
/// assert_ne!(ValidateMode::Strict, ValidateMode::Lax);
/// ```
#[derive(Clone, Debug, PartialEq)]
pub enum ValidateMode {
    Strict,
    Lax,
    Type(QNameRef),
}

/// An expression that only XQuery has.
///
/// ```
/// use exege::xquery::Query;
/// // A FLWOR expression as a function argument.
/// let q = Query::compile("count(for $x in 1 to 3 where $x > 1 return $x)");
/// assert!(q.is_ok());
/// ```
#[derive(Clone, Debug, PartialEq)]
pub enum XQExpr {
    Flwor {
        clauses: Vec<FlworClause>,
        ret: Expr,
    },
    /// The last case is the default. It has no types.
    Typeswitch {
        operand: Expr,
        cases: Vec<TypeCase>,
    },
    Switch {
        operand: Expr,
        cases: Vec<(Vec<Expr>, Expr)>,
        default: Expr,
    },
    TryCatch {
        body: Expr,
        catches: Vec<(Vec<NameTest>, Expr)>,
        finally: Option<Expr>,
    },
    Element(DirElement),
    /// A direct comment or processing instruction, or any computed
    /// constructor.
    Node(NodeConstructor),
    /// The parts of a string constructor.
    StringConstructor(Vec<Part>),
    /// Raises XPTY0004 unless the value matches `ty`, or with `each`,
    /// unless each item does.
    Check {
        expr: Expr,
        ty: SequenceType,
        each: bool,
    },
    /// Validates a document or element node against the imported schema
    /// (XQuery 4.0 §4.14).
    Validate {
        mode: ValidateMode,
        expr: Box<Expr>,
    },
}

/// One `case` of a `typeswitch`.
///
/// ```
/// use exege::xquery::Query;
/// let q = "typeswitch (1) case $n as xs:integer return $n default return 0";
/// assert!(Query::compile(q).is_ok());
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct TypeCase {
    pub var: Option<OwnedName>,
    pub types: Vec<SequenceType>,
    pub body: Expr,
}

/// A clause of a FLWOR expression (§4.13).
///
/// ```
/// use exege::xquery::Query;
/// let q = "for $x at $i in (3, 4) let $y := $x * $i count $n return $y";
/// assert!(Query::compile(q).is_ok());
/// ```
#[derive(Clone, Debug, PartialEq)]
pub enum FlworClause {
    For {
        var: OwnedName,
        ty: Option<SequenceType>,
        allowing_empty: bool,
        at: Option<OwnedName>,
        expr: Expr,
    },
    ForMember {
        var: OwnedName,
        ty: Option<SequenceType>,
        at: Option<OwnedName>,
        expr: Expr,
    },
    ForMap {
        key: Option<OwnedName>,
        key_ty: Option<SequenceType>,
        value: Option<OwnedName>,
        value_ty: Option<SequenceType>,
        at: Option<OwnedName>,
        expr: Expr,
    },
    Let {
        var: OwnedName,
        ty: Option<SequenceType>,
        expr: Expr,
    },
    Window(Box<Window>),
    Where(Expr),
    While(Expr),
    Trace {
        value: Expr,
        label: Option<Expr>,
    },
    Count(OwnedName),
    GroupBy(Vec<GroupKey>),
    OrderBy(Vec<OrderKey>),
}

/// A `for tumbling window` or `for sliding window` clause.
///
/// ```
/// use exege::xquery::Query;
/// let q = "for sliding window $w in 1 to 4 start when true() end at $e when $e = 3 return count($w)";
/// assert!(Query::compile(q).is_ok());
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct Window {
    pub sliding: bool,
    pub var: OwnedName,
    pub ty: Option<SequenceType>,
    pub expr: Expr,
    pub start: WindowCondition,
    pub end: Option<WindowCondition>,
    /// `only end`: drop a window whose end condition never held.
    pub only_end: bool,
}

/// A window's `start` or `end` condition and the variables it binds.
///
/// ```
/// use exege::xquery::Query;
/// let q = "for tumbling window $w in 1 to 4 start $s at $i previous $p next $n when $s = 1 return $w";
/// assert!(Query::compile(q).is_ok());
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct WindowCondition {
    pub item: Option<OwnedName>,
    pub at: Option<OwnedName>,
    pub previous: Option<OwnedName>,
    pub next: Option<OwnedName>,
    pub when: Expr,
}

/// A grouping variable, with the expression it is bound to if any.
///
/// ```
/// use exege::xquery::Query;
/// let q = "for $x in 1 to 4 group by $k := $x mod 2 return $k";
/// assert!(Query::compile(q).is_ok());
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct GroupKey {
    pub var: OwnedName,
    pub ty: Option<SequenceType>,
    pub expr: Option<Expr>,
    pub collation: Option<Box<str>>,
}

/// One `order by` key.
///
/// ```
/// use exege::xquery::Query;
/// let q = "for $x in (2, 1) order by $x descending empty greatest return $x";
/// assert!(Query::compile(q).is_ok());
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct OrderKey {
    pub expr: Expr,
    pub descending: bool,
    pub empty_greatest: bool,
    pub collation: Option<Box<str>>,
}

/// Literal text or an enclosed expression.
///
/// ```
/// use exege::xquery::Query;
/// let q = "``[one `{1 + 1}` three]``";
/// assert!(Query::compile(q).is_ok());
/// ```
#[derive(Clone, Debug, PartialEq)]
pub enum Part {
    Text(Box<str>),
    Expr(Expr),
}

/// Content of a direct element constructor.
///
/// ```
/// use exege::xquery::Query;
/// let q = "<a>text {1} <b/> &amp;</a>";
/// assert!(Query::compile(q).is_ok());
/// ```
#[derive(Clone, Debug, PartialEq)]
pub enum DirContent {
    Text(Box<str>),
    Expr(Expr),
    Element(DirElement),
    Node(NodeConstructor),
}

/// A direct element constructor.
///
/// ```
/// use exege::xquery::Query;
/// let q = "<a b='{1}2'>text</a>";
/// assert!(Query::compile(q).is_ok());
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct DirElement {
    pub name: OwnedName,
    /// Its own `xmlns` attributes.
    pub namespaces: Bindings,
    pub attributes: Vec<(OwnedName, Vec<Part>)>,
    pub content: Vec<DirContent>,
    pub scope: Scope,
}
