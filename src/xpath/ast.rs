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
use alloc::sync::Arc;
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
    /// `following-or-self::` (XPath 4.0).
    FollowingOrSelf,
    /// `preceding-or-self::` (XPath 4.0).
    PrecedingOrSelf,
    /// `following-sibling-or-self::` (XPath 4.0).
    FollowingSiblingOrSelf,
    /// `preceding-sibling-or-self::` (XPath 4.0).
    PrecedingSiblingOrSelf,
    /// `item::`: the items of a JNode's value (XPath 4.0).
    Item,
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
            "item" => Some(Axis::Item),
            "following-or-self" => Some(Axis::FollowingOrSelf),
            "preceding-or-self" => Some(Axis::PrecedingOrSelf),
            "following-sibling-or-self" => Some(Axis::FollowingSiblingOrSelf),
            "preceding-sibling-or-self" => Some(Axis::PrecedingSiblingOrSelf),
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
                | Axis::PrecedingOrSelf
                | Axis::PrecedingSiblingOrSelf
        )
    }
}

/// An XPath name test (`foo`, `p:foo`, `*`, `p:*`, `*:foo`, `Q{u}*`).
///
/// ```
/// use exege::xpath::{Expr, NameTest, NodeTest, parse};
/// let test = |xpath| match parse(xpath) {
///     Ok(Expr::Step(step)) => step.test,
///     other => panic!("not a step: {other:?}"),
/// };
/// assert_eq!(test("*"), NodeTest::Name(NameTest::Wildcard));
/// assert_eq!(
///     test("p:*"),
///     NodeTest::Name(NameTest::PrefixWildcard("p".into()))
/// );
/// assert_eq!(
///     test("*:b"),
///     NodeTest::Name(NameTest::LocalWildcard("b".into()))
/// );
/// assert_eq!(
///     test("Q{urn:x}*"),
///     NodeTest::Name(NameTest::UriWildcard("urn:x".into()))
/// );
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NameTest {
    Name(QNameRef),
    Wildcard,
    PrefixWildcard(Box<str>),
    UriWildcard(Box<str>),
    LocalWildcard(Box<str>),
}

/// What a JNode's key must be: the first argument of `jnode()`
/// (XPath 4.0 §3.2.12).
///
/// ```
/// use exege::xdm::Atomic;
/// use exege::xpath::{Expr, JKey, NodeTest, parse};
/// let key = |xpath| match parse(xpath) {
///     Ok(Expr::Step(step)) => match step.test {
///         NodeTest::JNode { key, .. } => key,
///         other => panic!("not a jnode test: {other:?}"),
///     },
///     other => panic!("not a step: {other:?}"),
/// };
/// assert_eq!(key("jnode()"), JKey::Any);
/// assert_eq!(key("jnode(())"), JKey::Root);
/// assert_eq!(key("jnode(id)"), JKey::Is(Atomic::string("id")));
/// ```
#[derive(Clone, Debug, PartialEq)]
pub enum JKey {
    /// `*`: any key, or none.
    Any,
    /// `()`: no key, which only a root has.
    Root,
    /// This key.
    Is(Atomic),
    /// `#name`: a key that is an `xs:QName`.
    Name(QNameRef),
}

/// An XPath node test (name test or kind test).
///
/// ```
/// use exege::xpath::{Expr, NameTest, NodeTest, QNameRef, parse};
/// let test = |xpath| match parse(xpath) {
///     Ok(Expr::Step(step)) => step.test,
///     other => panic!("not a step: {other:?}"),
/// };
/// assert_eq!(test("node()"), NodeTest::AnyNode);
/// let b = NameTest::Name(QNameRef::unprefixed("b"));
/// assert_eq!(test("element(b)"), NodeTest::Element(Some(b)));
/// assert!(matches!(test("child::(a|b)"), NodeTest::Choice(t) if t.len() == 2));
/// ```
#[derive(Clone, Debug, PartialEq)]
pub enum NodeTest {
    Name(NameTest),
    AnyNode,
    /// `xnode()`: any node of an XML tree (XPath 4.0).
    XNode,
    /// `jnode(K, T)`: a node in a tree of maps and arrays (XPath 4.0).
    JNode {
        /// The key.
        key: JKey,
        /// The type of the value.
        value: Option<Box<SequenceType>>,
    },
    Text,
    Comment,
    ProcessingInstruction(Option<Box<str>>),
    Document(Option<Box<NodeTest>>),
    Element(Option<NameTest>),
    Attribute(Option<NameTest>),
    NamespaceNode,
    /// `(a|b)` or `element(a|b)`: any of several tests (XPath 4.0).
    Choice(Vec<NodeTest>),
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
        nillable: bool,
    },
}

/// A single axis step with zero or more predicates.
///
/// ```
/// use exege::xpath::{Axis, Expr, NodeTest, parse};
/// let Expr::Step(step) = parse("ancestor::node()[2]")? else { panic!() };
/// assert_eq!(step.axis, Axis::Ancestor);
/// assert_eq!(step.test, NodeTest::AnyNode);
/// assert_eq!(step.predicates, [parse("2")?]);
/// # Ok::<(), exege::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub axis: Axis,
    pub test: NodeTest,
    pub predicates: Vec<Expr>,
}

/// Unary arithmetic operators.
///
/// ```
/// use exege::xpath::{Expr, UnaryOp, parse};
/// let e = parse("-a")?;
/// assert!(matches!(e, Expr::Unary { op: UnaryOp::Minus, .. }));
/// # Ok::<(), exege::Error>(())
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum UnaryOp {
    Plus,
    Minus,
}

/// Binary operators in XPath 4.0.
///
/// ```
/// use exege::xpath::{BinaryOp, Expr, parse};
/// let op = |xpath| match parse(xpath) {
///     Ok(Expr::Binary { op, .. }) => op,
///     other => panic!("not binary: {other:?}"),
/// };
/// // General and value comparisons are different operators.
/// assert_eq!(op("a = b"), BinaryOp::GenEq);
/// assert_eq!(op("a eq b"), BinaryOp::ValEq);
/// // `*` binds more tightly than `+`, which is the outer operator.
/// assert_eq!(op("1 + 2 * 3"), BinaryOp::Add);
/// assert_eq!(op("a otherwise b"), BinaryOp::Otherwise);
/// ```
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
    /// `otherwise`: the right operand when the left is empty.
    Otherwise,
}

/// A key specifier for postfix or unary `?` lookup (XPath 4.0 §3.11.3).
///
/// ```
/// use exege::xpath::{Expr, LookupKey, parse};
/// let key = |xpath| match parse(xpath) {
///     Ok(Expr::Lookup { key, .. }) => key,
///     other => panic!("not a lookup: {other:?}"),
/// };
/// assert_eq!(key("$m?id"), LookupKey::Name("id".into()));
/// assert_eq!(key("$m?2"), LookupKey::Integer(2));
/// assert_eq!(key("$m?*"), LookupKey::Wildcard);
/// assert!(matches!(key("$m?(1 + 1)"), LookupKey::Expr(_)));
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
/// use exege::xpath::{Expr, Occurrence, SequenceType, parse};
/// for (xpath, want) in [
///     ("1 instance of item()", Occurrence::One),
///     ("1 instance of item()?", Occurrence::ZeroOrOne),
///     ("1 instance of item()*", Occurrence::ZeroOrMore),
///     ("1 instance of item()+", Occurrence::OneOrMore),
/// ] {
///     let Expr::InstanceOf { ty, .. } = parse(xpath)? else { panic!() };
///     let SequenceType::Items { occurrence, .. } = ty else { panic!() };
///     assert_eq!(occurrence, want);
/// }
/// # Ok::<(), exege::Error>(())
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Occurrence {
    One,
    ZeroOrOne,
    ZeroOrMore,
    OneOrMore,
}

/// One field of a record type.
///
/// ```
/// use exege::xpath::{Expr, ItemType, SequenceType, parse};
/// let e = parse("$r instance of record(id, note? as xs:string)")?;
/// let Expr::InstanceOf { ty: SequenceType::Items { item, .. }, .. } = e
/// else { panic!() };
/// let ItemType::Record { fields, extensible } = item else { panic!() };
/// assert!(!extensible);
/// assert_eq!(fields[0].name.as_ref(), "id");
/// assert!(!fields[0].optional);
/// assert_eq!(fields[1].name.as_ref(), "note");
/// assert!(fields[1].optional);
/// # Ok::<(), exege::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct RecordField {
    /// The key, a string.
    pub name: Box<str>,
    /// The type of the value.
    pub ty: SequenceType,
    /// Whether the key may be absent: `record(a?)`.
    pub optional: bool,
}

/// An item type in a [`SequenceType`] (XPath 4.0 §2.5.4.2).
///
/// ```
/// use exege::xpath::{Expr, ItemType, SequenceType, parse};
/// let item = |ty| match parse(&format!("1 instance of {ty}")) {
///     Ok(Expr::InstanceOf {
///         ty: SequenceType::Items { item, .. }, ..
///     }) => item,
///     other => panic!("not a type: {other:?}"),
/// };
/// assert_eq!(item("item()"), ItemType::AnyItem);
/// assert_eq!(item("array(*)"), ItemType::AnyArray);
/// assert_eq!(
///     item("enum('a', 'b')"),
///     ItemType::Enum(vec!["a".into(), "b".into()])
/// );
/// ```
#[derive(Clone, Debug, PartialEq)]
pub enum ItemType {
    AnyItem,
    Node(NodeTest),
    Atomic(QNameRef),
    AnyFunction,
    Function {
        params: Vec<SequenceType>,
        ret: Box<SequenceType>,
    },
    AnyMap,
    /// `record(*)`: any map labeled with a record type.
    AnyRecord,
    Record {
        fields: Vec<RecordField>,
        /// Whether other keys are allowed: `record(a, *)`.
        extensible: bool,
    },
    /// `(A | B)`: any of several item types.
    Choice(Vec<ItemType>),
    /// `enum('a', 'b')`: one of several strings.
    Enum(Vec<Box<str>>),
    Map {
        key: Box<ItemType>,
        value: Box<SequenceType>,
    },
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
#[derive(Clone, Debug, PartialEq)]
pub enum SequenceType {
    Empty,
    Items { item: ItemType, occurrence: Occurrence },
}

/// A single atomic type used by `cast as` and `castable as`
/// (XPath 4.0 §3.16.2).
///
/// ```
/// use exege::xpath::{QNameRef, SingleType};
/// let st = SingleType {
///     name: QNameRef::unprefixed("integer"),
///     item: None,
///     optional: true,
/// };
/// assert!(st.optional);
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct SingleType {
    /// An item type other than a name, such as `(xs:date|xs:time)` or
    /// `enum('a')` (XPath 4.0). The name is then empty.
    pub item: Option<Box<ItemType>>,
    pub name: QNameRef,
    pub optional: bool,
}

/// What [`Expr::ForEach`] walks.
///
/// ```
/// use exege::xpath::ast::ForEachKind;
/// use exege::xpath::{Expr, parse};
/// let over = |xpath| match parse(xpath) {
///     Ok(Expr::ForEach { over, .. }) => over,
///     other => panic!("not a for: {other:?}"),
/// };
/// assert_eq!(over("for $x at $p in E return $p"), ForEachKind::Item);
/// assert_eq!(over("for member $m in E return $m"), ForEachKind::Member);
/// assert_eq!(over("for key $k in E return $k"), ForEachKind::Entry);
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ForEachKind {
    /// The items of a sequence.
    Item,
    /// The members of an array.
    Member,
    /// The entries of a map.
    Entry,
}

/// The kind of node a computed constructor makes (XPath 4.0 §4.13.2).
///
/// ```
/// use exege::xpath::{Expr, NodeKind, parse};
/// let Expr::Construct { kind, .. } = parse("text { 1 }")? else { panic!() };
/// assert_eq!(kind, NodeKind::Text);
/// # Ok::<(), exege::Error>(())
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum NodeKind {
    Document,
    Element,
    Attribute,
    Text,
    Comment,
    ProcessingInstruction,
    Namespace,
}

/// An item pattern of XSLT 4.0 (§6.3.3), for `xsl:template match`.
#[cfg(feature = "xslt")]
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ItemPattern {
    /// `~T`, `atomic(T)`, `record(...)`.
    Type(ItemType),
    /// `{'a': P, *}`.
    Map { entries: Vec<(Expr, Option<SequencePattern>)>, open: bool },
    /// `array(P*)`.
    Array(SequencePattern),
    /// `jnode('key', P*)`. No key is `*`.
    JNode { key: Option<Expr>, value: SequencePattern },
    /// A pattern in expression form.
    Expr(Expr),
}

/// An item pattern with predicates and an occurrence indicator.
/// `None` for the pattern is `empty-sequence()`.
#[cfg(feature = "xslt")]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SequencePattern {
    pub(crate) pattern: Option<Box<(ItemPattern, Vec<Expr>)>>,
    pub(crate) occurrence: Occurrence,
}

/// An XPath 4.0 expression node.
///
/// ```
/// use exege::xdm::Atomic;
/// use exege::xpath::{Expr, parse};
/// assert_eq!(parse("(: one :) 1")?, Expr::Literal(Atomic::integer(1)));
/// assert!(matches!(parse("a/b")?, Expr::Path { .. }));
/// assert!(matches!(parse("f(?, 1)")?, Expr::DynamicCall { .. }));
/// let Expr::If { cond, .. } = parse("if (.) then 1 else 2")? else { panic!() };
/// assert_eq!(*cond, Expr::ContextItem);
/// # Ok::<(), exege::Error>(())
/// ```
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
    /// `{ K: V, M }`: an entry without a value is a map to merge in
    /// (XPath 4.0).
    MapConstructor(Vec<(Expr, Option<Expr>)>),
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
    /// `#name`: an `xs:QName` literal (XPath 4.0).
    QName(QNameRef),
    /// `E` converted to a declared type, by the coercion rules.
    Convert {
        /// The value.
        expr: Box<Expr>,
        /// The declared type.
        ty: SequenceType,
    },
    /// An argument of a call that has keyword arguments, such as
    /// `f(a := 1)` (XPath 4.0). A `?` has no value.
    Argument {
        /// The parameter's name, unless given by position.
        name: Option<QNameRef>,
        /// The value.
        value: Option<Box<Expr>>,
    },
    /// `A -> B`: `B` with the value of `A` as its context value
    /// (XPath 4.0).
    Pipeline {
        /// The value.
        left: Box<Expr>,
        /// What uses it.
        right: Box<Expr>,
    },
    /// `R but with M`: a record with other field values (XPath 4.0).
    ButWith {
        /// The record.
        record: Box<Expr>,
        /// A map of the new values.
        changes: Box<Expr>,
    },
    /// `M =?> name(A)`: calls the function in a map's entry on the map
    /// (XPath 4.0).
    MethodCall {
        /// The maps.
        base: Box<Expr>,
        /// The key of the entry.
        name: Box<str>,
        /// The arguments after the map.
        args: Vec<Expr>,
    },
    /// `axis::{ E }`: nodes whose name or key is in `E` (XPath 4.0).
    DynamicStep {
        /// The axis.
        axis: Axis,
        /// The names or keys.
        keys: Box<Expr>,
        /// Predicates after the test.
        predicates: Vec<Expr>,
    },
    /// `element #a { E }` and the other computed node constructors
    /// (XPath 4.0).
    Construct {
        /// The kind of node.
        kind: NodeKind,
        /// The name, if this kind of node has one.
        name: Option<Arc<Expr>>,
        /// The content.
        content: Option<Arc<Expr>>,
    },
    /// `declare namespace p = "U"; E` (XPath 4.0). The empty prefix is
    /// the default namespace of elements and types.
    Namespaces {
        /// Prefixes and URIs.
        bindings: Arc<Vec<(Box<str>, Box<str>)>>,
        /// The expression in their scope.
        body: Box<Expr>,
    },
    /// `for member $m in E`, `for key $k value $v in E` and
    /// `for $x at $p in E` (XPath 4.0).
    ForEach {
        /// What each step binds.
        over: ForEachKind,
        /// The variable for the item, member or map key.
        name: Option<QNameRef>,
        /// The variable for the map value.
        value: Option<QNameRef>,
        /// The variable for the position.
        position: Option<QNameRef>,
        /// The input.
        input: Box<Expr>,
        /// The result for each step.
        body: Box<Expr>,
    },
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
        body: Arc<Expr>,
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

impl Expr {
    /// Gives the expressions directly inside this one to `visit`, in
    /// the order they are written. What only XQuery has is left out.
    pub(crate) fn each_part<'a>(&'a self, visit: &mut dyn FnMut(&'a Expr)) {
        match self {
            Expr::Literal(_)
            | Expr::ContextItem
            | Expr::Root
            | Expr::VarRef(_)
            | Expr::QName(_)
            | Expr::NamedFunctionRef { .. } => {}
            #[cfg(feature = "xquery")]
            Expr::XQuery(_) => {}
            Expr::Step(step) => step.predicates.iter().for_each(visit),
            Expr::FunctionCall { args, .. }
            | Expr::Sequence(args)
            | Expr::ArrayConstructor { items: args, .. } => {
                args.iter().for_each(visit)
            }
            Expr::Binary { left, right, .. }
            | Expr::Path { base: left, step: right }
            | Expr::ForEach { input: left, body: right, .. } => {
                visit(left);
                visit(right);
            }
            Expr::Filter { base, predicates: args }
            | Expr::Arrow { base, args, .. } => {
                visit(base);
                args.iter().for_each(visit);
            }
            Expr::MapConstructor(entries) => {
                for (key, value) in entries {
                    visit(key);
                    value.iter().for_each(&mut *visit);
                }
            }
            Expr::Lookup { base, key } => {
                visit(base);
                if let LookupKey::Expr(e) = key {
                    visit(e);
                }
            }
            Expr::UnaryLookup(key) => {
                if let LookupKey::Expr(e) = key {
                    visit(e);
                }
            }
            Expr::Unary { expr, .. }
            | Expr::Convert { expr, .. }
            | Expr::InstanceOf { expr, .. }
            | Expr::TreatAs { expr, .. }
            | Expr::CastableAs { expr, .. }
            | Expr::CastAs { expr, .. } => visit(expr),
            Expr::If { cond, then_branch, else_branch } => {
                visit(cond);
                visit(then_branch);
                visit(else_branch);
            }
            Expr::Let { bindings, body }
            | Expr::For { bindings, body }
            | Expr::Quantified { bindings, satisfies: body, .. } => {
                bindings.iter().for_each(|(_, e)| visit(e));
                visit(body);
            }
            Expr::InlineFunction { body, .. } => visit(body),
            Expr::DynamicCall { callee, args } => {
                visit(callee);
                args.iter().flatten().for_each(visit);
            }
            Expr::Argument { .. }
            | Expr::Pipeline { .. }
            | Expr::ButWith { .. }
            | Expr::MethodCall { .. }
            | Expr::DynamicStep { .. }
            | Expr::Construct { .. }
            | Expr::Namespaces { .. } => {
                self.parts().into_iter().for_each(visit)
            }
        }
    }

    /// The parts of the expressions that only XPath 4.0 has: calls with
    /// keywords, pipelines, records, constructors and dynamic steps.
    /// The walkers handle all of these alike.
    pub(crate) fn parts(&self) -> Vec<&Expr> {
        match self {
            Expr::Argument { value, .. } => {
                value.iter().map(|e| &**e).collect()
            }
            Expr::Pipeline { left, right }
            | Expr::ButWith { record: left, changes: right } => {
                alloc::vec![&**left, &**right]
            }
            Expr::MethodCall { base, args, .. }
            | Expr::DynamicStep { keys: base, predicates: args, .. } => {
                core::iter::once(&**base).chain(args).collect()
            }
            Expr::Construct { name, content, .. } => {
                [name, content].into_iter().flatten().map(|e| &**e).collect()
            }
            Expr::Namespaces { body, .. } => alloc::vec![&**body],
            _ => Vec::new(),
        }
    }

    /// As [`parts`](Self::parts), for changes. A constructor's parts are
    /// shared, so they are copied first.
    pub(crate) fn parts_mut(&mut self) -> Vec<&mut Expr> {
        match self {
            Expr::Argument { value, .. } => {
                value.iter_mut().map(|e| &mut **e).collect()
            }
            Expr::Pipeline { left, right }
            | Expr::ButWith { record: left, changes: right } => {
                alloc::vec![&mut **left, &mut **right]
            }
            Expr::MethodCall { base, args, .. }
            | Expr::DynamicStep { keys: base, predicates: args, .. } => {
                core::iter::once(&mut **base).chain(args).collect()
            }
            Expr::Construct { name, content, .. } => [name, content]
                .into_iter()
                .flatten()
                .map(Arc::make_mut)
                .collect(),
            Expr::Namespaces { body, .. } => alloc::vec![&mut **body],
            _ => Vec::new(),
        }
    }
}
