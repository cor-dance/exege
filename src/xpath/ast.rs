// src/xpath/ast.rs
//
// XPath 4.0 abstract syntax tree
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Abstract syntax tree for the W3C XPath 4.0 draft.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec::Vec;

use crate::xdm::Atomic;

/// An unresolved QName reference in an XPath expression.
///
/// ```
/// use exege::xpath::QNameRef;
/// let q = QNameRef::unprefixed("item");
/// assert_eq!(q.local(), "item");
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QNameRef {
    Prefixed { prefix: Option<Box<str>>, local: Box<str> },
    Braced { uri: Box<str>, local: Box<str> },
}

impl QNameRef {
    /// Creates an unprefixed name reference.
    ///
    /// ```
    /// use exege::xpath::QNameRef;
    /// assert_eq!(QNameRef::unprefixed("title").local(), "title");
    /// ```
    pub fn unprefixed(local: &str) -> Self {
        QNameRef::Prefixed { prefix: None, local: local.into() }
    }

    /// Returns the local name part.
    ///
    /// ```
    /// use exege::xpath::QNameRef;
    /// let q = QNameRef::Braced { uri: "urn:ex".into(), local: "id".into() };
    /// assert_eq!(q.local(), "id");
    /// ```
    pub fn local(&self) -> &str {
        match self {
            QNameRef::Prefixed { local, .. }
            | QNameRef::Braced { local, .. } => local,
        }
    }
}

/// The thirteen XPath 4.0 axes (§3.3.2).
///
/// ```
/// use exege::xpath::Axis;
/// assert!(Axis::Ancestor.is_reverse());
/// assert!(!Axis::Descendant.is_reverse());
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Axis {
    Child,
    Descendant,
    Attribute,
    SelfAxis,
    DescendantOrSelf,
    FollowingSibling,
    Following,
    Namespace,
    Parent,
    Ancestor,
    PrecedingSibling,
    Preceding,
    AncestorOrSelf,
}

impl Axis {
    /// Parses an XPath axis name.
    ///
    /// ```
    /// use exege::xpath::Axis;
    /// assert_eq!(Axis::parse("descendant-or-self"), Some(Axis::DescendantOrSelf));
    /// assert_eq!(Axis::parse("unknown"), None);
    /// ```
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "child" => Some(Axis::Child),
            "descendant" => Some(Axis::Descendant),
            "attribute" => Some(Axis::Attribute),
            "self" => Some(Axis::SelfAxis),
            "descendant-or-self" => Some(Axis::DescendantOrSelf),
            "following-sibling" => Some(Axis::FollowingSibling),
            "following" => Some(Axis::Following),
            "namespace" => Some(Axis::Namespace),
            "parent" => Some(Axis::Parent),
            "ancestor" => Some(Axis::Ancestor),
            "preceding-sibling" => Some(Axis::PrecedingSibling),
            "preceding" => Some(Axis::Preceding),
            "ancestor-or-self" => Some(Axis::AncestorOrSelf),
            _ => None,
        }
    }

    /// Tests whether this is a reverse axis (XPath 4.0 §3.3.2).
    ///
    /// ```
    /// use exege::xpath::Axis;
    /// assert!(Axis::PrecedingSibling.is_reverse());
    /// assert!(Axis::Parent.is_reverse());
    /// assert!(!Axis::FollowingSibling.is_reverse());
    /// ```
    pub const fn is_reverse(self) -> bool {
        matches!(
            self,
            Axis::Parent
                | Axis::Ancestor
                | Axis::AncestorOrSelf
                | Axis::PrecedingSibling
                | Axis::Preceding
        )
    }
}

/// An XPath name test (`foo`, `p:foo`, `*`, `p:*`, `*:foo`, `Q{u}*`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NameTest {
    Name(QNameRef),
    Wildcard,
    PrefixWildcard(Box<str>),
    UriWildcard(Box<str>),
    LocalWildcard(Box<str>),
}

/// An XPath node test (name test or kind test).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeTest {
    Name(NameTest),
    AnyNode,
    Text,
    Comment,
    ProcessingInstruction(Option<Box<str>>),
    Document(Option<Box<NodeTest>>),
    Element(Option<NameTest>),
    Attribute(Option<NameTest>),
    NamespaceNode,
    /// A declaration required by `schema-element()`.
    SchemaElement(QNameRef),
    /// A declaration required by `schema-attribute()`.
    SchemaAttribute(QNameRef),
    /// `element(N, T)` or `attribute(N, T)`: `test` with a type
    /// annotation. Without schema awareness, elements are `xs:untyped`
    /// and attributes `xs:untypedAtomic`, so `T` must be one of those
    /// or a type they derive from.
    Typed {
        test: Box<NodeTest>,
        type_name: QNameRef,
    },
}

/// A single axis step with zero or more predicates.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub axis: Axis,
    pub test: NodeTest,
    pub predicates: Vec<Expr>,
}

/// Unary arithmetic operators.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum UnaryOp {
    Plus,
    Minus,
}

/// Binary operators in XPath 4.0.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BinaryOp {
    Or,
    And,
    GenEq,
    GenNe,
    GenLt,
    GenLe,
    GenGt,
    GenGe,
    ValEq,
    ValNe,
    ValLt,
    ValLe,
    ValGt,
    ValGe,
    Is,
    Precedes,
    Follows,
    Concat,
    To,
    Add,
    Sub,
    Mul,
    Div,
    Idiv,
    Mod,
    Union,
    Intersect,
    Except,
    SimpleMap,
}

/// A key specifier for postfix or unary `?` lookup (XPath 4.0 §3.11.3).
///
/// ```
/// use exege::xpath::LookupKey;
/// assert_eq!(LookupKey::Name("id".into()), LookupKey::Name("id".into()));
/// ```
#[derive(Clone, Debug, PartialEq)]
pub enum LookupKey {
    Name(Box<str>),
    Integer(i64),
    Expr(Box<Expr>),
    Wildcard,
}

/// Occurrence indicator on a [`SequenceType`] (XPath 4.0 §2.5.4).
///
/// ```
/// use exege::xpath::Occurrence;
/// assert_ne!(Occurrence::One, Occurrence::ZeroOrMore);
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Occurrence {
    One,
    ZeroOrOne,
    ZeroOrMore,
    OneOrMore,
}

/// An item type in a [`SequenceType`] (XPath 4.0 §2.5.4.2).
///
/// ```
/// use exege::xpath::ItemType;
/// assert_eq!(ItemType::AnyItem, ItemType::AnyItem);
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ItemType {
    AnyItem,
    Node(NodeTest),
    Atomic(QNameRef),
    AnyFunction,
    Function { params: Vec<SequenceType>, ret: Box<SequenceType> },
    AnyMap,
    Record(Vec<(Box<str>, SequenceType)>),
    Map { key: QNameRef, value: Box<SequenceType> },
    AnyArray,
    Array(Box<SequenceType>),
}

/// A sequence type matching zero or more items (XPath 4.0 §2.5.4).
///
/// ```
/// use exege::xpath::{ItemType, Occurrence, SequenceType};
/// let ty = SequenceType::Items {
///     item: ItemType::AnyItem,
///     occurrence: Occurrence::ZeroOrMore,
/// };
/// assert_ne!(ty, SequenceType::Empty);
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SequenceType {
    Empty,
    Items { item: ItemType, occurrence: Occurrence },
}

/// A single atomic type used by `cast as` and `castable as`
/// (XPath 4.0 §3.16.2).
///
/// ```
/// use exege::xpath::{QNameRef, SingleType};
/// let st = SingleType { name: QNameRef::unprefixed("integer"), optional: true };
/// assert!(st.optional);
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SingleType {
    pub name: QNameRef,
    pub optional: bool,
}

/// An XPath 4.0 expression node.
#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Literal(Atomic),
    ContextItem,
    Root,
    VarRef(QNameRef),
    FunctionCall {
        name: QNameRef,
        args: Vec<Expr>,
    },
    Step(Step),
    Path {
        base: Box<Expr>,
        step: Box<Expr>,
    },
    Filter {
        base: Box<Expr>,
        predicates: Vec<Expr>,
    },
    MapConstructor(Vec<(Expr, Expr)>),
    ArrayConstructor {
        square: bool,
        items: Vec<Expr>,
    },
    Lookup {
        base: Box<Expr>,
        key: LookupKey,
    },
    UnaryLookup(LookupKey),
    Sequence(Vec<Expr>),
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
    },
    Binary {
        op: BinaryOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    If {
        cond: Box<Expr>,
        then_branch: Box<Expr>,
        else_branch: Box<Expr>,
    },
    Let {
        bindings: Vec<(QNameRef, Expr)>,
        body: Box<Expr>,
    },
    For {
        bindings: Vec<(QNameRef, Expr)>,
        body: Box<Expr>,
    },
    Quantified {
        every: bool,
        bindings: Vec<(QNameRef, Expr)>,
        satisfies: Box<Expr>,
    },
    Arrow {
        base: Box<Expr>,
        name: QNameRef,
        args: Vec<Expr>,
    },
    InstanceOf {
        expr: Box<Expr>,
        ty: SequenceType,
    },
    TreatAs {
        expr: Box<Expr>,
        ty: SequenceType,
    },
    CastableAs {
        expr: Box<Expr>,
        ty: SingleType,
    },
    CastAs {
        expr: Box<Expr>,
        ty: SingleType,
    },
    NamedFunctionRef {
        name: QNameRef,
        arity: usize,
    },
    InlineFunction {
        params: Vec<(QNameRef, Option<SequenceType>)>,
        ret: Option<SequenceType>,
        /// Shared with every function item the expression makes.
        body: Rc<Expr>,
    },
    DynamicCall {
        callee: Box<Expr>,
        args: Vec<Option<Expr>>,
    },
    /// An expression only XQuery has, such as a FLWOR expression or
    /// a node constructor.
    #[cfg(feature = "xquery")]
    XQuery(Box<crate::xquery::ast::XQExpr>),
}
