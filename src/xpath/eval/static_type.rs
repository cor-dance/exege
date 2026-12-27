// src/xpath/eval/static_type.rs
//
// Optional W3C static typing checks (`feature staticTyping`)
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Opt-in compile-time static typing enabled via
//! [`StaticContext::with_static_typing`].
//!
//! Catches statically empty path steps (`XPST0005`), statically
//! incompatible function arguments and callbacks (`XPTY0004` /
//! `FORG0006`), and incompatible arithmetic, comparison, and FLWOR
//! bindings before evaluation begins.

use alloc::boxed::Box;
use alloc::string::ToString;
use alloc::vec;
use alloc::vec::Vec;

use exi::OwnedName;

use super::{FN_NS, StaticContext, XS_NS};
use crate::xdm::Atomic;
use crate::xpath::{
    Axis, BinaryOp, Expr, ItemType, NameTest, NodeTest, Occurrence, QNameRef,
    SequenceType, UnaryOp,
};
use crate::{Error, ErrorCode, Result};

/// Static cardinality of a sequence.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Card {
    Empty,
    One,
    ZeroOrOne,
    OneOrMore,
    ZeroOrMore,
}

impl Card {
    fn from_occ(occ: Occurrence) -> Self {
        match occ {
            Occurrence::One => Card::One,
            Occurrence::ZeroOrOne => Card::ZeroOrOne,
            Occurrence::OneOrMore => Card::OneOrMore,
            Occurrence::ZeroOrMore => Card::ZeroOrMore,
        }
    }

    fn is_empty(self) -> bool {
        self == Card::Empty
    }

    fn allows_empty(self) -> bool {
        matches!(self, Card::Empty | Card::ZeroOrOne | Card::ZeroOrMore)
    }

    fn may_be_many(self) -> bool {
        matches!(self, Card::OneOrMore | Card::ZeroOrMore)
    }

    fn is_definitely_many(self) -> bool {
        self == Card::OneOrMore
    }

    fn union(self, other: Card) -> Card {
        use Card::*;
        match (self, other) {
            (a, b) if a == b => a,
            (Empty, One) | (One, Empty) => ZeroOrOne,
            (Empty, OneOrMore) | (OneOrMore, Empty) => ZeroOrMore,
            (Empty, ZeroOrOne) | (ZeroOrOne, Empty) => ZeroOrOne,
            (Empty, ZeroOrMore) | (ZeroOrMore, Empty) => ZeroOrMore,
            (One, ZeroOrOne) | (ZeroOrOne, One) => ZeroOrOne,
            (One, OneOrMore) | (OneOrMore, One) => OneOrMore,
            (ZeroOrOne, OneOrMore)
            | (OneOrMore, ZeroOrOne)
            | (ZeroOrMore, _)
            | (_, ZeroOrMore) => ZeroOrMore,
            _ => ZeroOrMore,
        }
    }

    fn seq(self, other: Card) -> Card {
        use Card::*;
        match (self, other) {
            (Empty, b) => b,
            (a, Empty) => a,
            _ => OneOrMore,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum SNode {
    AnyNode,
    Document,
    Element(Option<NameTest>),
    TypedElement(OwnedName),
    Attribute,
    Text,
    Comment,
    Pi(Option<Box<str>>),
    Namespace,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum SAtomic {
    AnyAtomic,
    Numeric,
    Integer,
    Decimal,
    Double,
    Float,
    String,
    Boolean,
    QName,
    DateTime,
    Date,
    Time,
    Duration,
    AnyUri,
    UntypedAtomic,
}

impl SAtomic {
    fn from_xs(local: &str) -> Self {
        match local {
            "integer" | "long" | "int" | "short" | "byte"
            | "nonNegativeInteger" | "nonPositiveInteger"
            | "positiveInteger" | "negativeInteger" | "unsignedLong"
            | "unsignedInt" | "unsignedShort" | "unsignedByte" => {
                SAtomic::Integer
            }
            "decimal" => SAtomic::Decimal,
            "double" => SAtomic::Double,
            "float" => SAtomic::Float,
            "numeric" => SAtomic::Numeric,
            "string" | "normalizedString" | "token" | "language" | "Name"
            | "NCName" | "NMTOKEN" | "ID" | "IDREF" | "ENTITY" => {
                SAtomic::String
            }
            "boolean" => SAtomic::Boolean,
            "QName" => SAtomic::QName,
            "dateTime" | "dateTimeStamp" => SAtomic::DateTime,
            "date" => SAtomic::Date,
            "time" => SAtomic::Time,
            "duration" | "yearMonthDuration" | "dayTimeDuration" => {
                SAtomic::Duration
            }
            "anyURI" => SAtomic::AnyUri,
            "untypedAtomic" => SAtomic::UntypedAtomic,
            _ => SAtomic::AnyAtomic,
        }
    }

    fn is_numeric(self) -> bool {
        matches!(
            self,
            SAtomic::Numeric
                | SAtomic::Integer
                | SAtomic::Decimal
                | SAtomic::Double
                | SAtomic::Float
        )
    }

    fn is_string_like(self) -> bool {
        matches!(self, SAtomic::String | SAtomic::AnyUri)
    }

    fn subtype_of(self, target: SAtomic) -> bool {
        if self == target || target == SAtomic::AnyAtomic {
            return true;
        }
        matches!(
            (self, target),
            (SAtomic::Integer, SAtomic::Decimal | SAtomic::Numeric)
                | (
                    SAtomic::Decimal | SAtomic::Double | SAtomic::Float,
                    SAtomic::Numeric,
                )
                | (SAtomic::AnyUri, SAtomic::String)
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
enum SItem {
    Any,
    Node(SNode),
    Atomic(SAtomic),
    Function { params: Option<Vec<SType>>, ret: Option<Box<SType>> },
    Union(Vec<SItem>),
}

impl SItem {
    fn from_item_type(ty: &ItemType, sc: &StaticContext) -> Self {
        match ty {
            ItemType::AnyItem => SItem::Any,
            ItemType::Atomic(q) => {
                let uri = sc
                    .resolve_element_name(q)
                    .map(|n| n.as_name().uri().to_string())
                    .unwrap_or_default();
                if uri == XS_NS {
                    SItem::Atomic(SAtomic::from_xs(q.local()))
                } else {
                    SItem::Atomic(SAtomic::AnyAtomic)
                }
            }
            ItemType::Node(nt) => SItem::Node(snode_from_test(nt, sc)),
            ItemType::AnyFunction => {
                SItem::Function { params: None, ret: None }
            }
            ItemType::Function { params, ret } => SItem::Function {
                params: Some(
                    params.iter().map(|p| SType::from_seq(p, sc)).collect(),
                ),
                ret: Some(Box::new(SType::from_seq(ret, sc))),
            },
            ItemType::Map { .. }
            | ItemType::AnyMap
            | ItemType::Record { .. }
            | ItemType::AnyRecord => {
                SItem::Function { params: None, ret: None }
            }
            ItemType::Array(_) | ItemType::AnyArray => {
                SItem::Function { params: None, ret: None }
            }
            ItemType::Enum(_) => SItem::Atomic(SAtomic::String),
            ItemType::Choice(types) => {
                let mut acc: Option<SItem> = None;
                for t in types {
                    let s = SItem::from_item_type(t, sc);
                    acc = Some(match acc {
                        None => s,
                        Some(prev) => prev.union(s),
                    });
                }
                acc.unwrap_or(SItem::Any)
            }
        }
    }

    fn union(self, other: SItem) -> SItem {
        if self == other {
            return self;
        }
        if self == SItem::Any || other == SItem::Any {
            return SItem::Any;
        }
        let mut items = Vec::new();
        for it in [self, other] {
            match it {
                SItem::Union(xs) => {
                    for x in xs {
                        if !items.contains(&x) {
                            items.push(x);
                        }
                    }
                }
                x => {
                    if !items.contains(&x) {
                        items.push(x);
                    }
                }
            }
        }
        if items.len() == 1 {
            items.pop().unwrap()
        } else {
            SItem::Union(items)
        }
    }

    fn flatten(&self) -> Vec<&SItem> {
        match self {
            SItem::Union(xs) => xs.iter().flat_map(SItem::flatten).collect(),
            x => vec![x],
        }
    }

    fn is_node(&self) -> bool {
        self.flatten().iter().all(|x| matches!(x, SItem::Node(_)))
    }

    fn may_be_non_function(&self) -> bool {
        self.flatten()
            .iter()
            .any(|x| !matches!(x, SItem::Function { .. } | SItem::Any))
    }

    fn is_definitely_atomic(&self) -> bool {
        self.flatten().iter().all(|x| matches!(x, SItem::Atomic(_)))
    }

    fn is_subtype_of(&self, target: &SItem) -> bool {
        if *target == SItem::Any || self == target {
            return true;
        }
        if let SItem::Union(ys) = target {
            return self
                .flatten()
                .iter()
                .all(|x| ys.iter().any(|y| x.is_subtype_of(y)));
        }
        if let SItem::Union(xs) = self {
            return xs.iter().all(|x| x.is_subtype_of(target));
        }
        match (self, target) {
            (SItem::Atomic(a), SItem::Atomic(b)) => a.subtype_of(*b),
            (SItem::Node(a), SItem::Node(b)) => node_subtype(a, b),
            (
                SItem::Function { .. },
                SItem::Function { params: None, ret: None },
            ) => true,
            _ => false,
        }
    }

    fn is_disjoint_from(&self, target: &SItem) -> bool {
        if *self == SItem::Any || *target == SItem::Any {
            return false;
        }
        let xs = self.flatten();
        let ys = target.flatten();
        for x in &xs {
            for y in &ys {
                match (x, y) {
                    (SItem::Node(a), SItem::Node(b))
                        if !node_disjoint(a, b) =>
                    {
                        return false;
                    }
                    (SItem::Atomic(a), SItem::Atomic(b))
                        if a.subtype_of(*b)
                            || b.subtype_of(*a)
                            || *a == SAtomic::UntypedAtomic
                            || *b == SAtomic::UntypedAtomic =>
                    {
                        return false;
                    }
                    (SItem::Function { .. }, SItem::Function { .. }) => {
                        return false;
                    }
                    (SItem::Any, _) | (_, SItem::Any) => return false,
                    _ => {}
                }
            }
        }
        true
    }
}

fn node_subtype(a: &SNode, b: &SNode) -> bool {
    if a == b || *b == SNode::AnyNode {
        return true;
    }
    match (a, b) {
        (SNode::Element(_) | SNode::TypedElement(_), SNode::Element(None)) => {
            true
        }
        (SNode::Pi(_), SNode::Pi(None)) => true,
        (SNode::Pi(Some(x)), SNode::Pi(Some(y))) => x == y,
        _ => false,
    }
}

fn node_disjoint(a: &SNode, b: &SNode) -> bool {
    if a == b || *a == SNode::AnyNode || *b == SNode::AnyNode {
        return false;
    }
    match (a, b) {
        (
            SNode::Element(_) | SNode::TypedElement(_),
            SNode::Element(_) | SNode::TypedElement(_),
        ) => false,
        (SNode::Pi(Some(x)), SNode::Pi(Some(y))) => x != y,
        (SNode::Pi(_), SNode::Pi(_)) => false,
        _ => true,
    }
}

fn snode_from_test(nt: &NodeTest, sc: &StaticContext) -> SNode {
    match nt {
        NodeTest::AnyNode | NodeTest::XNode => SNode::AnyNode,
        NodeTest::Document(_) => SNode::Document,
        NodeTest::Element(t) => SNode::Element(t.clone()),
        NodeTest::Typed { test, type_name, .. } => {
            if matches!(test.as_ref(), NodeTest::Element(_)) {
                if let Ok(q) = sc.resolve_element_name(type_name) {
                    return SNode::TypedElement(q);
                }
            }
            snode_from_test(test, sc)
        }
        NodeTest::Attribute(_) => SNode::Attribute,
        NodeTest::Text => SNode::Text,
        NodeTest::Comment => SNode::Comment,
        NodeTest::ProcessingInstruction(t) => SNode::Pi(t.clone()),
        NodeTest::NamespaceNode => SNode::Namespace,
        NodeTest::Name(t) => SNode::Element(Some(t.clone())),
        _ => SNode::AnyNode,
    }
}

#[derive(Clone, Debug, PartialEq)]
struct SType {
    item: SItem,
    card: Card,
}

impl SType {
    fn any() -> Self {
        SType { item: SItem::Any, card: Card::ZeroOrMore }
    }

    fn empty() -> Self {
        SType { item: SItem::Any, card: Card::Empty }
    }

    fn one(item: SItem) -> Self {
        SType { item, card: Card::One }
    }

    fn atomic(a: SAtomic, card: Card) -> Self {
        SType { item: SItem::Atomic(a), card }
    }

    fn node(n: SNode, card: Card) -> Self {
        SType { item: SItem::Node(n), card }
    }

    fn from_seq(st: &SequenceType, sc: &StaticContext) -> Self {
        match st {
            SequenceType::Empty => SType::empty(),
            SequenceType::Items { item, occurrence } => SType {
                item: SItem::from_item_type(item, sc),
                card: Card::from_occ(*occurrence),
            },
        }
    }

    fn union(self, other: SType) -> SType {
        match (self.card, other.card) {
            (Card::Empty, _) => {
                SType { item: other.item, card: Card::Empty.union(other.card) }
            }
            (_, Card::Empty) => {
                SType { item: self.item, card: self.card.union(Card::Empty) }
            }
            _ => SType {
                item: self.item.union(other.item),
                card: self.card.union(other.card),
            },
        }
    }

    fn seq(self, other: SType) -> SType {
        match (self.card, other.card) {
            (Card::Empty, _) => other,
            (_, Card::Empty) => self,
            _ => SType {
                item: self.item.union(other.item),
                card: self.card.seq(other.card),
            },
        }
    }

    fn is_subtype_of(&self, target: &SType) -> bool {
        if self.card == Card::Empty {
            return target.card.allows_empty();
        }
        if target.card == Card::Empty {
            return false;
        }
        let card_ok = match (self.card, target.card) {
            (a, b) if a == b => true,
            (_, Card::ZeroOrMore) => true,
            (Card::One, Card::ZeroOrOne | Card::OneOrMore) => true,
            _ => false,
        };
        card_ok && self.item.is_subtype_of(&target.item)
    }
}

fn type_err(msg: &'static str) -> Error {
    Error::new(ErrorCode::Xpty0004, msg)
}

fn empty_err() -> Error {
    Error::new(
        ErrorCode::Xpst0005,
        "expression has static type empty-sequence()",
    )
}

fn resolve_var(q: &QNameRef, sc: &StaticContext) -> OwnedName {
    sc.resolve_var_name(q).unwrap_or_else(|_| OwnedName::new("", q.local()))
}

fn lookup_var(env: &[(OwnedName, SType)], name: &OwnedName) -> Option<SType> {
    env.iter()
        .rev()
        .find(|(n, _)| n.as_name() == name.as_name())
        .map(|(_, t)| t.clone())
}

/// Checks `expr` under W3C static typing rules.
pub(crate) fn check_expr(expr: &Expr, sc: &StaticContext) -> Result<()> {
    let mut env = Vec::new();
    let _ = infer(expr, sc, &mut env, false)?;
    Ok(())
}

/// Computes the static type of `expr`, raising `XPST0005`, `XPTY0004`,
/// or `FORG0006` when static typing detects an error.
fn infer(
    expr: &Expr,
    sc: &StaticContext,
    env: &mut Vec<(OwnedName, SType)>,
    allow_empty: bool,
) -> Result<SType> {
    let ty = match expr {
        Expr::Literal(a) => SType::one(SItem::Atomic(match a {
            Atomic::Integer(_) => SAtomic::Integer,
            Atomic::Decimal(_) => SAtomic::Decimal,
            Atomic::Double(_) => SAtomic::Double,
            Atomic::Float(_) => SAtomic::Float,
            Atomic::String(_) | Atomic::DerivedString(_, _) => SAtomic::String,
            Atomic::Boolean(_) => SAtomic::Boolean,
            Atomic::QName(_) => SAtomic::QName,
            Atomic::DateTime(_) => SAtomic::DateTime,
            Atomic::Duration(_) => SAtomic::Duration,
            Atomic::AnyUri(_) => SAtomic::AnyUri,
            Atomic::UntypedAtomic(_) => SAtomic::UntypedAtomic,
            _ => SAtomic::AnyAtomic,
        })),
        Expr::QName(_) => SType::one(SItem::Atomic(SAtomic::QName)),
        Expr::ContextItem => SType::one(SItem::Any),
        Expr::Root => SType::node(SNode::Document, Card::One),
        Expr::VarRef(q) => {
            let name = resolve_var(q, sc);
            lookup_var(env, &name).unwrap_or_else(SType::any)
        }
        Expr::Sequence(items) => {
            if items.is_empty() {
                return Ok(SType::empty());
            }
            let mut acc = SType::empty();
            for it in items {
                let t = infer(it, sc, env, true)?;
                acc = acc.seq(t);
            }
            acc
        }
        Expr::Step(step) => infer_step(
            &SNode::AnyNode,
            step.axis,
            &step.test,
            sc,
            env,
            &step.predicates,
        )?,
        Expr::Path { base, step } => {
            let base_ty = infer(base, sc, env, allow_empty)?;
            if base_ty.card.is_empty() {
                return Err(empty_err());
            }
            match step.as_ref() {
                Expr::Step(s) => {
                    let base_nodes: Vec<SNode> = base_ty
                        .item
                        .flatten()
                        .into_iter()
                        .map(|i| match i {
                            SItem::Node(n) => n.clone(),
                            _ => SNode::AnyNode,
                        })
                        .collect();
                    let mut result = SType::empty();
                    let mut any_non_empty = false;
                    for bn in &base_nodes {
                        match infer_step(
                            bn,
                            s.axis,
                            &s.test,
                            sc,
                            env,
                            &s.predicates,
                        ) {
                            Ok(t) => {
                                if !t.card.is_empty() {
                                    any_non_empty = true;
                                }
                                result = result.union(t);
                            }
                            Err(e) if e.code() == ErrorCode::Xpst0005 => {}
                            Err(e) => return Err(e),
                        }
                    }
                    if !any_non_empty {
                        return Err(empty_err());
                    }
                    if base_ty.card.may_be_many()
                        || base_ty.card.allows_empty()
                    {
                        result.card = Card::ZeroOrMore;
                    }
                    result
                }
                other => infer(other, sc, env, allow_empty)?,
            }
        }
        Expr::Filter { base, predicates } => {
            let b = infer(base, sc, env, allow_empty)?;
            for p in predicates {
                let _ = infer(p, sc, env, true)?;
            }
            b
        }
        Expr::If { cond, then_branch, else_branch } => {
            let c = infer(cond, sc, env, true)?;
            check_ebv(&c, false)?;
            let t1 = infer(then_branch, sc, env, true)?;
            let t2 = infer(else_branch, sc, env, true)?;
            t1.union(t2)
        }
        Expr::Let { bindings, body } => {
            let saved = env.len();
            for (q, e) in bindings {
                let t = infer(e, sc, env, true)?;
                env.push((resolve_var(q, sc), t));
            }
            let r = infer(body, sc, env, allow_empty);
            env.truncate(saved);
            r?
        }
        Expr::For { bindings, body } => {
            let saved = env.len();
            for (q, e) in bindings {
                let t = infer(e, sc, env, true)?;
                env.push((resolve_var(q, sc), SType::one(t.item)));
            }
            let r = infer(body, sc, env, allow_empty);
            env.truncate(saved);
            r?
        }
        Expr::Quantified { bindings, satisfies, .. } => {
            let saved = env.len();
            for (q, e) in bindings {
                let t = infer(e, sc, env, true)?;
                env.push((resolve_var(q, sc), SType::one(t.item)));
            }
            let r = infer(satisfies, sc, env, true);
            env.truncate(saved);
            let _ = r?;
            SType::atomic(SAtomic::Boolean, Card::One)
        }
        Expr::InlineFunction { params, ret, body } => {
            let saved = env.len();
            let mut ptypes = Vec::with_capacity(params.len());
            for (q, ty) in params {
                let st = ty
                    .as_ref()
                    .map(|t| SType::from_seq(t, sc))
                    .unwrap_or_else(SType::any);
                env.push((resolve_var(q, sc), st.clone()));
                ptypes.push(st);
            }
            let body_ty = infer(body, sc, env, true);
            env.truncate(saved);
            let body_ty = body_ty?;
            let ret_ty = if let Some(r) = ret {
                let declared = SType::from_seq(r, sc);
                if body_ty.card != Card::Empty
                    && body_ty.item != SItem::Any
                    && !body_ty.is_subtype_of(&declared)
                {
                    return Err(type_err(
                        "function body does not match declared return type",
                    ));
                }
                declared
            } else {
                body_ty
            };
            SType::one(SItem::Function {
                params: Some(ptypes),
                ret: Some(Box::new(ret_ty)),
            })
        }
        Expr::NamedFunctionRef { name, arity } => {
            let mut res = SItem::Function { params: None, ret: None };
            if let Ok(q) = sc.resolve_call(name, *arity) {
                let n = q.as_name();
                if n.uri() == FN_NS {
                    res = SItem::Function {
                        params: Some(vec![SType::any(); *arity]),
                        ret: Some(Box::new(fn_return(n.local_name()))),
                    };
                }
            }
            SType::one(res)
        }
        Expr::FunctionCall { name, args } => {
            let resolved = sc.resolve_call(name, args.len()).ok();
            let local = resolved
                .as_ref()
                .filter(|q| q.as_name().uri() == FN_NS)
                .map(|q| q.as_name().local_name())
                .unwrap_or("");
            let arg_allow_empty = matches!(
                local,
                "empty" | "exists" | "filter" | "for-each-pair" | "data"
            );
            let mut arg_tys = Vec::with_capacity(args.len());
            for a in args {
                let is_empty_lit =
                    matches!(a, Expr::Sequence(v) if v.is_empty());
                let t = infer(a, sc, env, arg_allow_empty || is_empty_lit)?;
                arg_tys.push(t);
            }
            if !local.is_empty() {
                check_fn_call(local, &arg_tys, sc)?;
                fn_return(local)
            } else {
                SType::any()
            }
        }
        Expr::Unary { op, expr } => {
            let t = infer(expr, sc, env, true)?;
            if matches!(op, UnaryOp::Plus | UnaryOp::Minus) {
                check_numeric_operand(&t)?;
                SType::atomic(SAtomic::Numeric, Card::ZeroOrOne)
            } else {
                t
            }
        }
        Expr::Binary { op, left, right } => {
            let lt = infer(left, sc, env, true)?;
            if *op == BinaryOp::SimpleMap {
                if let Expr::FunctionCall { name, args } = right.as_ref() {
                    if args.is_empty() {
                        if let Ok(q) = sc.resolve_call(name, 0) {
                            if q.as_name().uri() == FN_NS
                                && q.as_name().local_name() == "has-children"
                            {
                                check_fn_call(
                                    "has-children",
                                    &[SType::one(lt.item)],
                                    sc,
                                )?;
                                return Ok(SType::atomic(
                                    SAtomic::Boolean,
                                    Card::ZeroOrMore,
                                ));
                            }
                        }
                    }
                }
            }
            let rt = infer(right, sc, env, true)?;
            check_binary(*op, &lt, &rt)?
        }
        Expr::InstanceOf { expr, .. } => {
            let _ = infer(expr, sc, env, true)?;
            SType::atomic(SAtomic::Boolean, Card::One)
        }
        Expr::TreatAs { expr, ty } => {
            let _ = infer(expr, sc, env, true)?;
            SType::from_seq(ty, sc)
        }
        Expr::CastableAs { expr, .. } => {
            let _ = infer(expr, sc, env, true)?;
            SType::atomic(SAtomic::Boolean, Card::One)
        }
        Expr::CastAs { expr, ty } => {
            let _ = infer(expr, sc, env, true)?;
            let card = if ty.optional { Card::ZeroOrOne } else { Card::One };
            let item = match &ty.item {
                Some(i) => SItem::from_item_type(i, sc),
                None => {
                    if let Ok(q) = sc.resolve_element_name(&ty.name) {
                        if q.as_name().uri() == XS_NS {
                            SItem::Atomic(SAtomic::from_xs(
                                q.as_name().local_name(),
                            ))
                        } else {
                            SItem::Any
                        }
                    } else {
                        SItem::Any
                    }
                }
            };
            SType { item, card }
        }
        Expr::DynamicCall { callee, args } => {
            let _ = infer(callee, sc, env, true)?;
            for a in args.iter().flatten() {
                let _ = infer(a, sc, env, true)?;
            }
            SType::any()
        }
        Expr::Arrow { base, name, args } => {
            let mut all = Vec::with_capacity(args.len() + 1);
            all.push(infer(base, sc, env, true)?);
            for a in args {
                all.push(infer(a, sc, env, true)?);
            }
            if let Ok(q) = sc.resolve_call(name, all.len()) {
                if q.as_name().uri() == FN_NS {
                    check_fn_call(q.as_name().local_name(), &all, sc)?;
                    return Ok(fn_return(q.as_name().local_name()));
                }
            }
            SType::any()
        }
        Expr::MapConstructor(entries) => {
            for (k, v) in entries {
                let _ = infer(k, sc, env, true)?;
                if let Some(v) = v {
                    let _ = infer(v, sc, env, true)?;
                }
            }
            SType::one(SItem::Function { params: None, ret: None })
        }
        Expr::ArrayConstructor { items, .. } => {
            for it in items {
                let _ = infer(it, sc, env, true)?;
            }
            SType::one(SItem::Function { params: None, ret: None })
        }
        Expr::Namespaces { bindings, body } => {
            let child = sc.redeclare(bindings);
            infer(body, &child, env, allow_empty)?
        }
        #[cfg(feature = "xquery")]
        Expr::XQuery(xq) => infer_xq(xq, sc, env, allow_empty)?,
        _ => {
            for p in expr.parts() {
                let _ = infer(p, sc, env, true)?;
            }
            SType::any()
        }
    };
    if !allow_empty && ty.card.is_empty() {
        return Err(empty_err());
    }
    Ok(ty)
}

#[cfg(feature = "xquery")]
fn infer_xq(
    xq: &crate::xquery::ast::XQExpr,
    sc: &StaticContext,
    env: &mut Vec<(OwnedName, SType)>,
    allow_empty: bool,
) -> Result<SType> {
    use crate::xquery::ast::{FlworClause, XQExpr};
    match xq {
        XQExpr::Flwor { clauses, ret } => {
            let saved = env.len();
            for clause in clauses {
                match clause {
                    FlworClause::For { var, ty, expr, at, .. } => {
                        let e_ty = infer(expr, sc, env, true)?;
                        let bound = if let Some(decl) = ty {
                            let d = SType::from_seq(decl, sc);
                            if e_ty.card != Card::Empty
                                && e_ty.item != SItem::Any
                                && e_ty.item.is_disjoint_from(&d.item)
                            {
                                return Err(type_err(
                                    "for binding type mismatch",
                                ));
                            }
                            d
                        } else {
                            SType::one(e_ty.item)
                        };
                        env.push((var.clone(), bound));
                        if let Some(a) = at {
                            env.push((
                                a.clone(),
                                SType::atomic(SAtomic::Integer, Card::One),
                            ));
                        }
                    }
                    FlworClause::Let { var, ty, expr } => {
                        let e_ty = infer(expr, sc, env, true)?;
                        let bound = if let Some(decl) = ty {
                            let d = SType::from_seq(decl, sc);
                            let maybe_typed_el = matches!(
                                (&e_ty.item, &d.item),
                                (
                                    SItem::Node(SNode::Element(_)),
                                    SItem::Node(SNode::TypedElement(_)),
                                )
                            );
                            if e_ty.card != Card::Empty
                                && e_ty.item != SItem::Any
                                && !e_ty.is_subtype_of(&d)
                                && !maybe_typed_el
                            {
                                return Err(type_err(
                                    "let binding does not match declared type",
                                ));
                            }
                            d
                        } else {
                            e_ty
                        };
                        env.push((var.clone(), bound));
                    }
                    FlworClause::Where(cond) | FlworClause::While(cond) => {
                        let c = infer(cond, sc, env, true)?;
                        check_ebv(&c, true)?;
                    }
                    FlworClause::OrderBy(keys) => {
                        for k in keys {
                            let _ = infer(&k.expr, sc, env, true)?;
                        }
                    }
                    FlworClause::Count(v) => {
                        env.push((
                            v.clone(),
                            SType::atomic(SAtomic::Integer, Card::One),
                        ));
                    }
                    FlworClause::ForMember { var, ty, expr, at } => {
                        let _ = infer(expr, sc, env, true)?;
                        let bound = ty
                            .as_ref()
                            .map(|d| SType::from_seq(d, sc))
                            .unwrap_or_else(SType::any);
                        env.push((var.clone(), bound));
                        if let Some(a) = at {
                            env.push((
                                a.clone(),
                                SType::atomic(SAtomic::Integer, Card::One),
                            ));
                        }
                    }
                    FlworClause::ForMap {
                        key,
                        key_ty,
                        value,
                        value_ty,
                        expr,
                        at,
                    } => {
                        let _ = infer(expr, sc, env, true)?;
                        if let Some(k) = key {
                            let b = key_ty
                                .as_ref()
                                .map(|d| SType::from_seq(d, sc))
                                .unwrap_or_else(SType::any);
                            env.push((k.clone(), b));
                        }
                        if let Some(v) = value {
                            let b = value_ty
                                .as_ref()
                                .map(|d| SType::from_seq(d, sc))
                                .unwrap_or_else(SType::any);
                            env.push((v.clone(), b));
                        }
                        if let Some(a) = at {
                            env.push((
                                a.clone(),
                                SType::atomic(SAtomic::Integer, Card::One),
                            ));
                        }
                    }
                    FlworClause::GroupBy(keys) => {
                        for k in keys {
                            if let Some(e) = &k.expr {
                                let _ = infer(e, sc, env, true)?;
                            }
                        }
                    }
                    FlworClause::Trace { value, label } => {
                        let _ = infer(value, sc, env, true)?;
                        if let Some(l) = label {
                            let _ = infer(l, sc, env, true)?;
                        }
                    }
                    FlworClause::Window(w) => {
                        let _ = infer(&w.expr, sc, env, true)?;
                        env.push((w.var.clone(), SType::any()));
                    }
                }
            }
            let r = infer(ret, sc, env, allow_empty);
            env.truncate(saved);
            r
        }
        XQExpr::Check { expr, ty, .. } => {
            let _ = infer(expr, sc, env, true)?;
            Ok(SType::from_seq(ty, sc))
        }
        XQExpr::Element(_) => Ok(SType::node(SNode::Element(None), Card::One)),
        XQExpr::StringConstructor(_) => {
            Ok(SType::atomic(SAtomic::String, Card::One))
        }
        _ => Ok(SType::any()),
    }
}

fn infer_step(
    base: &SNode,
    axis: Axis,
    test: &NodeTest,
    sc: &StaticContext,
    env: &mut Vec<(OwnedName, SType)>,
    predicates: &[Expr],
) -> Result<SType> {
    let target = snode_from_test(test, sc);
    let is_element_like =
        matches!(test, NodeTest::Name(_) | NodeTest::Element(_));
    let empty = match (base, axis) {
        (SNode::Document, Axis::Attribute | Axis::Parent | Axis::Ancestor) => {
            true
        }
        (SNode::Document, Axis::SelfAxis)
            if is_element_like
                || matches!(
                    target,
                    SNode::Attribute
                        | SNode::Text
                        | SNode::Comment
                        | SNode::Pi(_)
                ) =>
        {
            true
        }
        (
            SNode::Attribute | SNode::Text | SNode::Comment | SNode::Pi(_),
            Axis::Child | Axis::Descendant,
        ) => true,
        (
            SNode::Attribute | SNode::Text | SNode::Comment | SNode::Pi(_),
            Axis::SelfAxis | Axis::DescendantOrSelf,
        ) if is_element_like => true,
        (
            SNode::Attribute | SNode::Text | SNode::Comment | SNode::Pi(_),
            Axis::DescendantOrSelf,
        ) if target != SNode::AnyNode && node_disjoint(base, &target) => true,
        (SNode::Element(Some(NameTest::Name(a))), Axis::SelfAxis) => {
            if let NodeTest::Name(NameTest::Name(b))
            | NodeTest::Element(Some(NameTest::Name(b))) = test
            {
                let ra = sc.resolve_element_name(a).ok();
                let rb = sc.resolve_element_name(b).ok();
                ra.is_some() && rb.is_some() && ra != rb
            } else {
                false
            }
        }
        _ => false,
    };
    if empty {
        return Err(empty_err());
    }
    for p in predicates {
        let _ = infer(p, sc, env, true)?;
    }
    let item = match axis {
        Axis::Attribute => SItem::Node(SNode::Attribute),
        Axis::Namespace => SItem::Node(SNode::Namespace),
        Axis::Parent | Axis::Ancestor => {
            SItem::Node(if target == SNode::AnyNode {
                SNode::AnyNode
            } else {
                target
            })
        }
        Axis::SelfAxis => SItem::Node(match (base, &target) {
            (SNode::AnyNode, t) => t.clone(),
            (b, SNode::AnyNode) => b.clone(),
            (_, t) => t.clone(),
        }),
        _ => SItem::Node(target),
    };
    Ok(SType { item, card: Card::ZeroOrMore })
}

fn check_ebv(ty: &SType, is_where: bool) -> Result<()> {
    if ty.card.is_definitely_many() && !ty.item.is_node() {
        return Err(Error::new(
            if is_where { ErrorCode::Forg0006 } else { ErrorCode::Xpty0004 },
            "effective boolean value not defined for multi-item sequence",
        ));
    }
    Ok(())
}

fn check_numeric_operand(ty: &SType) -> Result<()> {
    if ty.card.may_be_many() {
        return Err(type_err("arithmetic operand may contain multiple items"));
    }
    if let SItem::Atomic(a) = &ty.item {
        if !a.is_numeric()
            && !matches!(a, SAtomic::AnyAtomic | SAtomic::UntypedAtomic)
        {
            return Err(type_err("arithmetic operand is not numeric"));
        }
    }
    Ok(())
}

fn check_binary(op: BinaryOp, lt: &SType, rt: &SType) -> Result<SType> {
    use BinaryOp::*;
    match op {
        Add | Sub | Mul | Div | Idiv | Mod => {
            if lt.card.may_be_many() || rt.card.may_be_many() {
                return Err(type_err(
                    "arithmetic operand may contain multiple items",
                ));
            }
            for t in [lt, rt] {
                if let SItem::Atomic(a) = &t.item {
                    if a.is_string_like() || *a == SAtomic::Boolean {
                        return Err(type_err(
                            "arithmetic operand is not numeric",
                        ));
                    }
                }
            }
            Ok(SType::atomic(SAtomic::Numeric, Card::ZeroOrOne))
        }
        ValEq | ValNe | ValLt | ValLe | ValGt | ValGe => {
            if lt.card.may_be_many() || rt.card.may_be_many() {
                return Err(type_err(
                    "value comparison operand may contain multiple items",
                ));
            }
            if let (SItem::Atomic(a), SItem::Atomic(b)) = (&lt.item, &rt.item)
            {
                if (a.is_string_like() && b.is_numeric())
                    || (a.is_numeric() && b.is_string_like())
                {
                    return Err(type_err(
                        "incompatible types in value comparison",
                    ));
                }
            }
            Ok(SType::atomic(SAtomic::Boolean, Card::ZeroOrOne))
        }
        GenEq | GenNe | GenLt | GenLe | GenGt | GenGe | Is | Precedes
        | Follows | And | Or => Ok(SType::atomic(SAtomic::Boolean, Card::One)),
        Concat => Ok(SType::atomic(SAtomic::String, Card::One)),
        To => Ok(SType::atomic(SAtomic::Integer, Card::ZeroOrMore)),
        Union | Intersect | Except => {
            Ok(SType::node(SNode::AnyNode, Card::ZeroOrMore))
        }
        SimpleMap => Ok(rt.clone()),
        Otherwise => Ok(lt.clone().union(rt.clone())),
    }
}

fn fn_return(local: &str) -> SType {
    match local {
        "true"
        | "false"
        | "not"
        | "boolean"
        | "empty"
        | "exists"
        | "has-children"
        | "unparsed-text-available" => {
            SType::atomic(SAtomic::Boolean, Card::One)
        }
        "count" | "function-arity" => {
            SType::atomic(SAtomic::Integer, Card::One)
        }
        "current-dateTime" => SType::atomic(SAtomic::DateTime, Card::One),
        "current-date" => SType::atomic(SAtomic::Date, Card::One),
        "current-time" => SType::atomic(SAtomic::Time, Card::One),
        "dateTime" => SType::atomic(SAtomic::DateTime, Card::ZeroOrOne),
        "QName" => SType::atomic(SAtomic::QName, Card::One),
        "function-name" => SType::atomic(SAtomic::QName, Card::ZeroOrOne),
        "parse-xml" | "parse-xml-fragment" => {
            SType::node(SNode::Document, Card::ZeroOrOne)
        }
        "unparsed-text" => SType::atomic(SAtomic::String, Card::ZeroOrOne),
        "unparsed-text-lines" => {
            SType::atomic(SAtomic::String, Card::ZeroOrMore)
        }
        "abs" => SType::atomic(SAtomic::Numeric, Card::ZeroOrOne),
        "avg" | "max" | "min" | "sum" => {
            SType::atomic(SAtomic::AnyAtomic, Card::ZeroOrOne)
        }
        "innermost" | "outermost" => {
            SType::node(SNode::AnyNode, Card::ZeroOrMore)
        }
        "function-lookup" => SType {
            item: SItem::Function { params: None, ret: None },
            card: Card::ZeroOrOne,
        },
        _ => SType::any(),
    }
}

fn check_fn_call(
    local: &str,
    args: &[SType],
    sc: &StaticContext,
) -> Result<()> {
    match (local, args) {
        ("data", [seq]) => {
            for item in seq.item.flatten() {
                if let SItem::Node(SNode::TypedElement(tn)) = item {
                    let q = tn.as_name();
                    let is_simple_or_untyped = (q.uri() == XS_NS
                        && matches!(q.local_name(), "untyped" | "anyType"))
                        || q.uri() == XS_NS
                        || sc.schema().is_some_and(|s| {
                            s.simple_type_id(q.uri(), q.local_name()).is_some()
                        });
                    if !is_simple_or_untyped {
                        return Err(Error::new(
                            ErrorCode::Foty0012,
                            "cannot atomize element with complex type",
                        ));
                    }
                }
            }
        }
        ("filter", [seq, pred]) => {
            if pred.card != Card::One || pred.item.may_be_non_function() {
                return Err(type_err(
                    "fn:filter predicate must be a single function item",
                ));
            }
            if let SItem::Function { params, ret } = &pred.item {
                if let Some(r) = ret {
                    let expected = SType::atomic(SAtomic::Boolean, Card::One);
                    if !r.is_subtype_of(&expected) {
                        return Err(type_err(
                            "fn:filter predicate must return xs:boolean",
                        ));
                    }
                }
                if let Some(ps) = params {
                    if ps.len() == 1
                        && seq.card != Card::Empty
                        && seq.item != SItem::Any
                        && seq.item.is_disjoint_from(&ps[0].item)
                    {
                        return Err(type_err(
                            "fn:filter input type does not match predicate \
                             parameter type",
                        ));
                    }
                }
            }
        }
        ("for-each-pair", [_, _, f]) => {
            if f.card != Card::One || f.item.may_be_non_function() {
                return Err(type_err(
                    "fn:for-each-pair action must be a single function item",
                ));
            }
        }
        ("function-annotations" | "function-arity" | "function-name", [f]) => {
            if f.card != Card::One || f.item.may_be_non_function() {
                return Err(type_err(
                    "argument must be a single function item",
                ));
            }
        }
        ("function-lookup", [name, arity]) => {
            if name.card != Card::One
                || !name.item.is_subtype_of(&SItem::Atomic(SAtomic::QName))
            {
                return Err(type_err("function-lookup name must be xs:QName"));
            }
            if arity.card != Card::One
                || !arity.item.is_subtype_of(&SItem::Atomic(SAtomic::Integer))
            {
                return Err(type_err(
                    "function-lookup arity must be xs:integer",
                ));
            }
        }
        ("has-children", [n]) => {
            if n.card.may_be_many()
                || !n.item.is_subtype_of(&SItem::Node(SNode::AnyNode))
            {
                return Err(type_err("fn:has-children expects node()?"));
            }
        }
        ("innermost" | "outermost", [nodes]) => {
            if !nodes.item.is_subtype_of(&SItem::Node(SNode::AnyNode)) {
                return Err(type_err("argument must be node()*"));
            }
        }
        (
            "unparsed-text"
            | "unparsed-text-lines"
            | "unparsed-text-available",
            args,
        ) => {
            if let Some(href) = args.first() {
                if href.card.may_be_many()
                    || !href
                        .item
                        .is_subtype_of(&SItem::Atomic(SAtomic::String))
                {
                    return Err(type_err("href must be xs:string?"));
                }
            }
            if let Some(enc) = args.get(1) {
                if enc.card != Card::One
                    || !enc.item.is_subtype_of(&SItem::Atomic(SAtomic::String))
                {
                    return Err(type_err("encoding must be xs:string"));
                }
            }
        }
        ("abs", [v]) => {
            check_numeric_operand(v)?;
        }
        ("avg" | "max" | "min" | "sum", [seq]) => {
            if let SItem::Union(items) = &seq.item {
                let has_str = items.iter().any(
                    |i| matches!(i, SItem::Atomic(a) if a.is_string_like()),
                );
                let has_num = items
                    .iter()
                    .any(|i| matches!(i, SItem::Atomic(a) if a.is_numeric()));
                if has_str && has_num {
                    return Err(Error::new(
                        ErrorCode::Forg0006,
                        "incompatible types in aggregate function",
                    ));
                }
            }
        }
        ("boolean" | "not", [v])
            if v.card.is_definitely_many()
                && v.item.is_definitely_atomic() =>
        {
            return Err(Error::new(
                ErrorCode::Forg0006,
                "effective boolean value not defined for sequence of \
                 atomic values",
            ));
        }
        _ => {}
    }
    Ok(())
}
