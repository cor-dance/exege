// src/xslt/pattern.rs
//
// XSLT 4.0 match patterns and default priority
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Match patterns and default priorities (W3C XSLT 4.0 §5.5, §6.5).
//!
//! Default priorities for a single branch:
//!
//! | Pattern form | Default priority |
//! |---|---|
//! | Named element/attribute or named `processing-instruction('t')`, no predicates | `0.0` |
//! | Prefix/URI/local wildcard (`p:*`, `*:a`, `Q{u}*`), no predicates | `-0.25` |
//! | `*`, `@*`, `node()`, `text()`, `comment()`, `document-node()`, `/`, no predicates | `-0.5` |
//! | Multi-step path or any branch with predicates | `0.5` |

use alloc::boxed::Box;
use alloc::format;
use alloc::vec;
use alloc::vec::Vec;

use crate::xdm::{Item, Node, Sequence, TreeView, XdmNodeKind};
use crate::xpath::ast::{
    ItemPattern, ItemType, Occurrence, SequencePattern, SequenceType,
};
use crate::xpath::eval::{match_node_test, matches_item_type};
use crate::xpath::parser::{MAX_NESTING, item_pattern};
use crate::xpath::{
    Axis, BinaryOp, DynamicContext, Expr, HostFunctions, NameTest, NodeTest,
    StaticContext, Step, parse_nested,
};
use crate::{Error, ErrorCode, Result};

/// One step in a compiled [`PatternBranch`].
#[derive(Clone, Debug, PartialEq)]
struct PatternStep {
    axis: Axis,
    test: NodeTest,
    predicates: Vec<Expr>,
    /// Whether a predicate may depend on the position of the node.
    positional: bool,
    /// True when separated from the previous step by `//`.
    descendant_gap: bool,
}

/// One union branch of a [`Pattern`].
#[derive(Clone, Debug, PartialEq)]
struct PatternBranch {
    rooted: bool,
    steps: Vec<PatternStep>,
    default_priority: f64,
    /// For `.` and `.[P]` (XSLT 4.0 predicate patterns): the
    /// predicates, each tested with the item as the only one in focus.
    item: Option<Vec<Expr>>,
    /// For an item pattern, what the item must be (§6.3.4 on).
    shape: Option<Shape>,
    /// For a pattern that is matched by evaluating it from the node and
    /// its ancestors: the expression, and what it is from a node
    /// without a parent.
    selection: Option<Box<(Expr, Expr)>>,
}

/// What an item pattern asks of an item.
#[derive(Clone, Debug, PartialEq)]
enum Shape {
    Type(ItemType),
    Map { entries: Vec<(Expr, Option<Several>)>, open: bool },
    Array(Several),
    JNode { key: Option<Expr>, value: Several },
    Pattern(Pattern),
}

/// A pattern for a sequence. No pattern matches no items.
#[derive(Clone, Debug, PartialEq)]
struct Several {
    each: Option<Box<(Shape, Vec<Expr>)>>,
    occurrence: Occurrence,
}

impl Shape {
    fn compile(pattern: ItemPattern) -> Result<Self> {
        Ok(match pattern {
            ItemPattern::Type(ty) => Shape::Type(ty),
            ItemPattern::Array(members) => {
                Shape::Array(Several::compile(members)?)
            }
            ItemPattern::Map { entries, open } => Shape::Map {
                entries: entries
                    .into_iter()
                    .map(|(key, value)| {
                        Ok((key, value.map(Several::compile).transpose()?))
                    })
                    .collect::<Result<_>>()?,
                open,
            },
            ItemPattern::JNode { key, value } => {
                Shape::JNode { key, value: Several::compile(value)? }
            }
            ItemPattern::Expr(expr) => {
                Shape::Pattern(Pattern::from_expr(&expr, "")?)
            }
        })
    }

    fn matches<'g>(
        &self,
        item: &Item,
        ctx: &DynamicContext<'_, 'g>,
        host: Option<&dyn HostFunctions<'g>>,
    ) -> Result<bool> {
        let sc = ctx.static_context();
        match self {
            Shape::Type(ty) => matches_item_type(item, ty, ctx),
            Shape::Pattern(pattern) => {
                Ok(pattern.match_inner(item, ctx, sc, host)?.is_some())
            }
            Shape::Array(members) => {
                let Item::Array(array) = item else { return Ok(false) };
                for member in array.members() {
                    if !members.matches(member, ctx, host)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            Shape::JNode { key, value } => {
                let Item::JNode(node) = item else { return Ok(false) };
                if let Some(key) = key {
                    let key = ctx.atomize(&key.evaluate(ctx)?)?;
                    let equal = node.key().is_some_and(|k| {
                        crate::xpath::eval::equal_values(k, &key[0])
                    });
                    if !equal {
                        return Ok(false);
                    }
                }
                value.matches(node.value(), ctx, host)
            }
            Shape::Map { entries, open } => {
                let Item::Map(map) = item else { return Ok(false) };
                if !open && map.len() != entries.len() {
                    return Ok(false);
                }
                for (key, pattern) in entries {
                    let key = ctx.atomize(&key.evaluate(ctx)?)?;
                    let Some(value) = map.get(&key[0]) else {
                        return Ok(false);
                    };
                    if let Some(pattern) = pattern {
                        if !pattern.matches(value, ctx, host)? {
                            return Ok(false);
                        }
                    }
                }
                Ok(true)
            }
        }
    }

    fn exprs<'a>(&'a self, out: &mut Vec<&'a Expr>) {
        match self {
            Shape::Type(_) => {}
            Shape::Pattern(pattern) => out.extend(pattern.exprs()),
            Shape::Array(members) => members.exprs(out),
            Shape::JNode { key, value } => {
                out.extend(key);
                value.exprs(out);
            }
            Shape::Map { entries, .. } => {
                for (key, value) in entries {
                    out.push(key);
                    if let Some(value) = value {
                        value.exprs(out);
                    }
                }
            }
        }
    }

    /// The default priority, before predicates (§6.4.2 on).
    fn priority(&self) -> f64 {
        match self {
            Shape::Type(ty) => type_priority(ty),
            Shape::Map { entries, open } => {
                if entries.iter().any(|(_, value)| value.is_some()) {
                    0.25
                } else if !entries.is_empty() {
                    0.0
                } else if *open {
                    -0.25
                } else {
                    0.5
                }
            }
            Shape::Array(members) => members.priority(),
            Shape::JNode { key: Some(_), .. } => 0.5,
            Shape::JNode { value, .. } => value.priority(),
            Shape::Pattern(pattern) => pattern
                .branches
                .iter()
                .map(|b| b.default_priority)
                .fold(0.5, f64::min),
        }
    }
}

impl Several {
    fn priority(&self) -> f64 {
        match self.each.as_deref() {
            Some((shape, preds)) if preds.is_empty() => shape.priority(),
            _ => 0.5,
        }
    }

    fn exprs<'a>(&'a self, out: &mut Vec<&'a Expr>) {
        if let Some((shape, predicates)) = self.each.as_deref() {
            shape.exprs(out);
            out.extend(predicates);
        }
    }

    fn compile(pattern: SequencePattern) -> Result<Self> {
        let each = pattern
            .pattern
            .map(|p| Ok::<_, Error>(Box::new((Shape::compile(p.0)?, p.1))))
            .transpose()?;
        Ok(Several { each, occurrence: pattern.occurrence })
    }

    fn matches<'g>(
        &self,
        seq: &Sequence,
        ctx: &DynamicContext<'_, 'g>,
        host: Option<&dyn HostFunctions<'g>>,
    ) -> Result<bool> {
        let Some(each) = &self.each else { return Ok(seq.is_empty()) };
        let count = match self.occurrence {
            Occurrence::One => seq.len() == 1,
            Occurrence::ZeroOrOne => seq.len() <= 1,
            Occurrence::OneOrMore => !seq.is_empty(),
            Occurrence::ZeroOrMore => true,
        };
        if !count {
            return Ok(false);
        }
        let sc = ctx.static_context();
        for item in seq.iter() {
            if !each.0.matches(item, ctx, host)?
                || !predicate_pattern(item, &each.1, ctx, sc, host)?
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// The default priority of a type pattern. For atomic types it is
/// 0.5 - 2^-N, where N counts derivation steps from
/// `xs:anyAtomicType` (§6.4.3).
fn type_priority(ty: &ItemType) -> f64 {
    match ty {
        ItemType::AnyItem => -1.0,
        ItemType::Atomic(q) => {
            let depth = match q.local() {
                "anyAtomicType" => return -0.5,
                "integer" | "normalizedString" | "dayTimeDuration"
                | "yearMonthDuration" | "dateTimeStamp" => 2,
                "long" | "nonNegativeInteger" | "nonPositiveInteger"
                | "token" => 3,
                "int" | "unsignedLong" | "positiveInteger"
                | "negativeInteger" | "language" | "Name" | "NMTOKEN" => 4,
                "short" | "unsignedInt" | "NCName" => 5,
                "byte" | "unsignedShort" | "ID" | "IDREF" | "ENTITY" => 6,
                "unsignedByte" => 7,
                _ => 1,
            };
            0.5 - (0..depth).fold(1.0, |n, _| n / 2.0)
        }
        ItemType::Choice(types) => {
            types.iter().map(type_priority).fold(0.5, f64::min)
        }
        ItemType::Node(test) => test_priority(test),
        ItemType::Array(member) => match member.as_ref() {
            SequenceType::Items { item, .. } => type_priority(item),
            SequenceType::Empty => 0.5,
        },
        ItemType::AnyFunction => -0.5,
        ItemType::AnyMap
        | ItemType::AnyArray
        | ItemType::Record { extensible: true, .. } => -0.25,
        ItemType::Enum(_) => 0.25,
        _ => 0.0,
    }
}

/// A compiled XSLT 4.0 match pattern.
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xdm::{DocId, Node};
/// use exege::xpath::{DynamicContext, StaticContext};
/// use exege::xslt::Pattern;
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let doc = Document::parse_xml(&strings, br#"<a><b id="1"/></a>"#)?;
/// let b = doc.first_element_child(doc.root().unwrap()).unwrap();
/// let ctx = DynamicContext::from_doc(&doc);
/// let sc = StaticContext::new();
/// let pat = Pattern::parse("b | a/b[@id='1']")?;
/// assert_eq!(pat.matched_priority(&Node::dom(DocId(0), b), &ctx, &sc)?, Some(0.5));
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct Pattern {
    branches: Vec<PatternBranch>,
}

impl Pattern {
    /// Parses an XSLT match pattern string.
    ///
    /// Invalid patterns fail with [`ErrorCode::Xtse0340`].
    ///
    /// ```
    /// use exege::ErrorCode;
    /// use exege::xslt::Pattern;
    /// assert!(Pattern::parse("item | @id | /").is_ok());
    /// assert_eq!(Pattern::parse("1 + 2").unwrap_err().code(), ErrorCode::Xtse0340);
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn parse(input: &str) -> Result<Self> {
        Self::parse_nested(input, MAX_NESTING)
    }

    pub(crate) fn parse_nested(input: &str, max: usize) -> Result<Self> {
        let invalid = |e: Error| {
            if e.code() == ErrorCode::LimitExceeded {
                return e;
            }
            Error::new(
                ErrorCode::Xtse0340,
                format!("invalid match pattern {input:?}: {}", e.detail()),
            )
        };
        if let Some((item, preds)) =
            item_pattern(input, max).map_err(invalid)?
        {
            let shape = Shape::compile(item)?;
            let default_priority =
                if preds.is_empty() { shape.priority() } else { 0.5 };
            return Ok(Pattern {
                branches: vec![PatternBranch {
                    rooted: false,
                    steps: Vec::new(),
                    default_priority,
                    selection: None,
                    item: Some(preds),
                    shape: Some(shape),
                }],
            });
        }
        Self::from_expr(&parse_nested(input, max).map_err(invalid)?, input)
    }

    fn from_expr(expr: &Expr, input: &str) -> Result<Self> {
        let mut union_exprs = Vec::new();
        flatten_union(expr, &mut union_exprs);
        let mut branches = Vec::with_capacity(union_exprs.len());
        for u in union_exprs {
            branches.push(compile_branch(u)?);
        }
        // A predicate pattern stands alone: not in a union and not in
        // parentheses.
        let item = branches.iter().any(|b| b.item.is_some());
        if item
            && (branches.len() > 1 || skip_comments(input).starts_with('('))
        {
            return Err(Error::new(
                ErrorCode::Xtse0340,
                format!("invalid predicate pattern {input:?}"),
            ));
        }
        // Function heads take literal or variable arguments. Parsing
        // XPath removes grouping parentheses, so check their syntax
        // here.
        if branches.iter().any(|b| b.selection.is_some()) {
            use crate::xpath::lexer::{TokenKind, tokenize};
            let tokens = tokenize(input)?;
            let mut depth = 0;
            for w in tokens.windows(3) {
                match &w[0].kind {
                    TokenKind::LBracket => depth += 1,
                    TokenKind::RBracket => depth -= 1,
                    TokenKind::Name(n)
                        if depth == 0
                            && matches!(
                                n.as_ref(),
                                "doc" | "key" | "id" | "element-with-id"
                            )
                            && w[1].kind == TokenKind::LParen
                            && w[2].kind == TokenKind::LParen =>
                    {
                        return Err(Error::new(
                            ErrorCode::Xtse0340,
                            "parenthesized pattern argument",
                        ));
                    }
                    _ => {}
                }
            }
        }
        Ok(Pattern { branches })
    }

    /// The expressions inside the pattern.
    pub(crate) fn exprs(&self) -> Vec<&Expr> {
        let mut out = Vec::new();
        for branch in &self.branches {
            out.extend(branch.selection.as_deref().map(|(e, _)| e));
            out.extend(branch.item.iter().flatten());
            for step in &branch.steps {
                out.extend(&step.predicates);
            }
            if let Some(shape) = &branch.shape {
                shape.exprs(&mut out);
            }
        }
        out
    }

    /// Checks the names of node tests and types.
    pub(crate) fn validate(&self, sc: &StaticContext) -> Result<()> {
        for branch in &self.branches {
            if let Some(Shape::Type(ty)) = &branch.shape {
                crate::xpath::eval::validate_item_type(ty, sc)?;
            }
            for step in &branch.steps {
                crate::xpath::eval::validate_node_test(&step.test, sc)?;
            }
            if let Some((expr, _)) = branch.selection.as_deref() {
                crate::xpath::eval::validate_names(expr, sc)?;
            }
        }
        Ok(())
    }

    /// Tests whether `node` matches this pattern and returns the
    /// highest matching branch's default priority.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{DocId, Node};
    /// use exege::xpath::{DynamicContext, StaticContext};
    /// use exege::xslt::Pattern;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let doc = Document::parse_xml(&strings, br#"<r><item/><item/></r>"#)?;
    /// let first = doc.first_element_child(doc.root().unwrap()).unwrap();
    /// let second = doc.next_element_sibling(first).unwrap();
    /// let ctx = DynamicContext::from_doc(&doc);
    /// let sc = StaticContext::new();
    /// let pat = Pattern::parse("item[1]")?;
    /// assert_eq!(pat.matched_priority(&Node::dom(DocId(0), first), &ctx, &sc)?, Some(0.5));
    /// assert_eq!(pat.matched_priority(&Node::dom(DocId(0), second), &ctx, &sc)?, None);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn matched_priority(
        &self,
        node: &Node,
        ctx: &DynamicContext<'_, '_>,
        static_ctx: &StaticContext,
    ) -> Result<Option<f64>> {
        self.matched_priority_inner(node, ctx, static_ctx, None)
    }

    // Only index a rule when every match must have this expanded
    // name. Selection, item and union patterns use the general list.
    pub(super) fn target_name(
        &self,
        sc: &StaticContext,
    ) -> Option<exi::OwnedName> {
        let [branch] = self.branches.as_slice() else { return None };
        if branch.item.is_some() || branch.selection.is_some() {
            return None;
        }
        let last = branch.steps.last()?;
        match &last.test {
            NodeTest::Name(NameTest::Name(q)) => match last.axis {
                Axis::Namespace => None,
                Axis::Attribute => sc.resolve_attr_name(q).ok(),
                _ => sc.resolve_element_name(q).ok(),
            },
            NodeTest::Element(Some(NameTest::Name(q))) => {
                sc.resolve_element_name(q).ok()
            }
            NodeTest::Attribute(Some(NameTest::Name(q))) => {
                sc.resolve_attr_name(q).ok()
            }
            _ => None,
        }
    }

    pub(crate) fn match_item<'g>(
        &self,
        item: &Item,
        ctx: &DynamicContext<'_, 'g>,
        sc: &StaticContext,
        host: &dyn HostFunctions<'g>,
    ) -> Result<Option<f64>> {
        self.match_inner(item, ctx, sc, Some(host))
    }

    fn match_inner<'g>(
        &self,
        item: &Item,
        ctx: &DynamicContext<'_, 'g>,
        sc: &StaticContext,
        host: Option<&dyn HostFunctions<'g>>,
    ) -> Result<Option<f64>> {
        if let Item::Node(node) = item {
            return self.matched_priority_inner(node, ctx, sc, host);
        }
        for branch in &self.branches {
            if matched(branch.matches_item(item, ctx, sc, host))? {
                return Ok(Some(branch.default_priority));
            }
        }
        Ok(None)
    }

    pub(crate) fn matched_priority_with_host<'g>(
        &self,
        node: &Node,
        ctx: &DynamicContext<'_, 'g>,
        static_ctx: &StaticContext,
        host: &dyn HostFunctions<'g>,
    ) -> Result<Option<f64>> {
        self.matched_priority_inner(node, ctx, static_ctx, Some(host))
    }

    fn matched_priority_inner<'g>(
        &self,
        node: &Node,
        ctx: &DynamicContext<'_, 'g>,
        static_ctx: &StaticContext,
        host: Option<&dyn HostFunctions<'g>>,
    ) -> Result<Option<f64>> {
        let view = ctx.view(node.doc_id())?;
        let mut best: Option<f64> = None;
        for branch in &self.branches {
            if matched(branch_matches(
                branch, node, &view, ctx, static_ctx, host,
            ))? {
                best = Some(match best {
                    None => branch.default_priority,
                    Some(cur) if branch.default_priority > cur => {
                        branch.default_priority
                    }
                    Some(cur) => cur,
                });
            }
        }
        Ok(best)
    }
}

impl PatternBranch {
    /// Matches an item pattern: `.`, a type or a shape, with its
    /// predicates.
    fn matches_item<'g>(
        &self,
        item: &Item,
        ctx: &DynamicContext<'_, 'g>,
        sc: &StaticContext,
        host: Option<&dyn HostFunctions<'g>>,
    ) -> Result<bool> {
        let Some(preds) = &self.item else { return Ok(false) };
        if let Some(shape) = &self.shape {
            let ctx = ctx.clone().with_static(sc.clone());
            if !shape.matches(item, &ctx, host)? {
                return Ok(false);
            }
        }
        predicate_pattern(item, preds, ctx, sc, host)
    }
}

/// `input` after leading whitespace and XPath comments.
pub(super) fn skip_comments(mut input: &str) -> &str {
    loop {
        input = input.trim_start();
        let Some(rest) = input.strip_prefix("(:") else { return input };
        let mut depth = 1;
        let mut chars = rest.char_indices();
        let mut end = rest.len();
        while let Some((i, c)) = chars.next() {
            if c == '(' && rest[i + 1..].starts_with(':') {
                depth += 1;
                chars.next();
            } else if c == ':' && rest[i + 1..].starts_with(')') {
                depth -= 1;
                chars.next();
                if depth == 0 {
                    end = i + 2;
                    break;
                }
            }
        }
        input = &rest[end..];
    }
}

fn flatten_union<'a>(expr: &'a Expr, out: &mut Vec<&'a Expr>) {
    match expr {
        Expr::Binary { op: BinaryOp::Union, left, right } => {
            flatten_union(left, out);
            flatten_union(right, out);
        }
        other => out.push(other),
    }
}

// Grouped steps and set operators can use XPath selection directly.
// Only the head of a path can be a variable or a document lookup.
fn selectable(expr: &Expr, head: bool) -> bool {
    match expr {
        Expr::Root | Expr::VarRef(_) => head,
        Expr::FunctionCall { name, args } => {
            head && matches!(
                (name.local(), args.len()),
                ("id" | "element-with-id", 1 | 2)
                    | ("doc", 1)
                    | ("key", 2 | 3)
                    | ("root", 0 | 1)
            ) && args
                .iter()
                .all(|arg| matches!(arg, Expr::Literal(_) | Expr::VarRef(_)))
        }
        Expr::Step(s) => matches!(
            s.axis,
            Axis::Child
                | Axis::Attribute
                | Axis::Namespace
                | Axis::SelfAxis
                | Axis::Descendant
                | Axis::DescendantOrSelf
        ),
        Expr::Binary {
            op: BinaryOp::Union | BinaryOp::Intersect | BinaryOp::Except,
            left,
            right,
        } => selectable(left, head) && selectable(right, head),
        Expr::Filter { base, .. } => selectable(base, head),
        Expr::Path { base, step } => {
            selectable(base, head) && selectable(step, false)
        }
        _ => false,
    }
}

/// `expr` as it is evaluated from a node without a parent: the first
/// step can select that node too (XSLT 4.0 §6.3.3, the `child-or-top`
/// axis).
fn from_top(expr: &Expr) -> Expr {
    let mut out = expr.clone();
    let mut left = vec![&mut out];
    while let Some(expr) = left.pop() {
        match expr {
            Expr::Step(s) if s.axis == Axis::Child => {
                let top = Step { axis: Axis::SelfAxis, ..s.clone() };
                *expr = Expr::Binary {
                    op: BinaryOp::Union,
                    left: Box::new(Expr::Step(top)),
                    right: Box::new(expr.clone()),
                };
            }
            Expr::Step(s) if s.axis == Axis::Descendant => {
                s.axis = Axis::DescendantOrSelf;
            }
            Expr::Path { base, .. } | Expr::Filter { base, .. } => {
                left.push(base.as_mut());
            }
            Expr::Binary { left: a, right: b, .. } => {
                left.extend([a.as_mut(), b.as_mut()]);
            }
            _ => {}
        }
    }
    out
}

fn predicate_pattern<'g>(
    item: &Item,
    preds: &[Expr],
    ctx: &DynamicContext<'_, 'g>,
    sc: &StaticContext,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<bool> {
    let filtered = crate::xpath::eval::apply_predicates(
        Sequence::one(item.clone()),
        preds,
        &ctx.clone().with_static(sc.clone()),
        host,
    )?;
    Ok(!filtered.is_empty())
}

fn compile_branch(expr: &Expr) -> Result<PatternBranch> {
    if matches!(expr, Expr::Root) {
        return Ok(PatternBranch {
            rooted: true,
            steps: Vec::new(),
            default_priority: -0.5,
            selection: None,
            item: None,
            shape: None,
        });
    }
    // Predicate patterns: `.` has priority -1, `.[P]` has 1.
    let item = match expr {
        Expr::ContextItem => Some(Vec::new()),
        Expr::Filter { base, predicates }
            if matches!(base.as_ref(), Expr::ContextItem) =>
        {
            Some(predicates.clone())
        }
        _ => None,
    };
    if let Some(preds) = item {
        return Ok(PatternBranch {
            rooted: false,
            steps: Vec::new(),
            default_priority: if preds.is_empty() { -1.0 } else { 1.0 },
            selection: None,
            item: Some(preds),
            shape: None,
        });
    }
    let mut rooted = false;
    let mut raw_steps: Vec<(&Step, bool)> = Vec::new();
    let collected = collect_path_steps(expr, &mut rooted, &mut raw_steps);
    // These positions are among all descendants, not among siblings.
    let counted = raw_steps.iter().any(|(s, _)| {
        s.axis == Axis::Descendant && s.predicates.iter().any(positional)
    });
    if collected.is_err() || counted {
        if !selectable(expr, true) {
            collected?;
        }
        return Ok(PatternBranch {
            rooted: false,
            steps: Vec::new(),
            default_priority: 0.5,
            item: None,
            shape: None,
            selection: Some(Box::new((expr.clone(), from_top(expr)))),
        });
    }
    if raw_steps.is_empty() {
        return Err(Error::new(
            ErrorCode::Xtse0340,
            "empty match pattern branch",
        ));
    }
    let steps: Vec<PatternStep> = raw_steps
        .into_iter()
        .map(|(s, gap)| PatternStep {
            axis: s.axis,
            test: s.test.clone(),
            positional: s.predicates.iter().any(positional),
            predicates: s.predicates.clone(),
            descendant_gap: gap || s.axis == Axis::Descendant,
        })
        .collect();
    let default_priority = compute_default_priority(rooted, &steps);
    Ok(PatternBranch {
        rooted,
        steps,
        default_priority,
        selection: None,
        item: None,
        shape: None,
    })
}

/// Whether `pred` may be a number or use `position()` or `last()`.
/// Finding a node's position means visiting its siblings, so this is
/// worth knowing in advance.
fn positional(pred: &Expr) -> bool {
    let truth = match pred {
        Expr::Step(_) | Expr::Path { .. } => true,
        Expr::FunctionCall { name, .. } => matches!(
            name.local(),
            "not"
                | "exists"
                | "empty"
                | "boolean"
                | "contains"
                | "matches"
                | "starts-with"
                | "ends-with"
                | "true"
                | "false"
                | "key"
        ),
        Expr::Binary { op, .. } => matches!(
            op,
            BinaryOp::And
                | BinaryOp::Or
                | BinaryOp::GenEq
                | BinaryOp::GenNe
                | BinaryOp::GenLt
                | BinaryOp::GenLe
                | BinaryOp::GenGt
                | BinaryOp::GenGe
                | BinaryOp::ValEq
                | BinaryOp::ValNe
                | BinaryOp::ValLt
                | BinaryOp::ValLe
                | BinaryOp::ValGt
                | BinaryOp::ValGe
                | BinaryOp::Is
        ),
        _ => false,
    };
    if !truth {
        return true;
    }
    let text = format!("{pred:?}");
    text.contains("\"position\"") || text.contains("\"last\"")
}

fn collect_path_steps<'a>(
    expr: &'a Expr,
    rooted: &mut bool,
    out: &mut Vec<(&'a Step, bool)>,
) -> Result<()> {
    match expr {
        Expr::Root => {
            *rooted = true;
            Ok(())
        }
        Expr::Step(step) => {
            validate_pattern_axis(step.axis)?;
            out.push((step, false));
            Ok(())
        }
        Expr::Path { base, step } => {
            // Detect `//` expansion: `Path { base: Path { base: x,
            // step: dos }, step: y }`.
            if let Expr::Path { base: inner_base, step: inner_step } =
                base.as_ref()
            {
                if matches!(
                    inner_step.as_ref(),
                    Expr::Step(Step {
                        axis: Axis::DescendantOrSelf,
                        test: NodeTest::AnyNode,
                        predicates,
                    }) if predicates.is_empty()
                ) {
                    collect_path_steps(inner_base, rooted, out)?;
                    match step.as_ref() {
                        Expr::Step(s) => {
                            validate_pattern_axis(s.axis)?;
                            out.push((s, true));
                            return Ok(());
                        }
                        _ => {
                            return Err(Error::new(
                                ErrorCode::Xtse0340,
                                "expected step after '//' in pattern",
                            ));
                        }
                    }
                }
            }
            collect_path_steps(base, rooted, out)?;
            match step.as_ref() {
                Expr::Step(s) => {
                    validate_pattern_axis(s.axis)?;
                    out.push((s, false));
                    Ok(())
                }
                _ => Err(Error::new(
                    ErrorCode::Xtse0340,
                    "expected step in match pattern",
                )),
            }
        }
        _ => Err(Error::new(
            ErrorCode::Xtse0340,
            format!("unsupported expression in match pattern: {expr:?}"),
        )),
    }
}

fn validate_pattern_axis(axis: Axis) -> Result<()> {
    match axis {
        Axis::Child | Axis::Attribute | Axis::Descendant | Axis::Namespace => {
            Ok(())
        }
        _ => Err(Error::new(
            ErrorCode::Xtse0340,
            format!("invalid axis {axis:?} in match pattern"),
        )),
    }
}

fn compute_default_priority(rooted: bool, steps: &[PatternStep]) -> f64 {
    if rooted || steps.len() > 1 {
        return 0.5;
    }
    let step = &steps[0];
    if !step.predicates.is_empty() || step.descendant_gap {
        return 0.5;
    }
    test_priority(&step.test)
}

fn test_priority(test: &NodeTest) -> f64 {
    match test {
        // The lowest of the alternatives (§6.4.1).
        NodeTest::Choice(tests) => {
            tests.iter().map(test_priority).fold(0.5, f64::min)
        }
        NodeTest::Document(Some(test)) => test_priority(test),
        NodeTest::Name(nt)
        | NodeTest::Element(Some(nt))
        | NodeTest::Attribute(Some(nt)) => match nt {
            NameTest::Name(_) => 0.0,
            NameTest::PrefixWildcard(_)
            | NameTest::UriWildcard(_)
            | NameTest::LocalWildcard(_) => -0.25,
            NameTest::Wildcard => -0.5,
        },
        NodeTest::ProcessingInstruction(Some(_)) => 0.0,
        // XSLT 4.0 §6.4.1: a type makes a test more specific.
        NodeTest::SchemaElement(_) | NodeTest::SchemaAttribute(_) => 0.25,
        NodeTest::Typed { test, .. } => match test_priority(test) {
            0.0 => 0.25,
            -0.25 => 0.125,
            _ => 0.0,
        },
        _ => -0.5,
    }
}

/// A pattern that fails on an item does not match it (XSLT 4.0 §6.3.5).
/// A limit, a definition that needs itself and a static error still end
/// the transformation.
fn matched(found: Result<bool>) -> Result<bool> {
    found.or_else(|e| match e.code() {
        ErrorCode::LimitExceeded
        | ErrorCode::Xtde0640
        | ErrorCode::Xpst0003
        | ErrorCode::Xpst0008
        | ErrorCode::Xpst0017
        | ErrorCode::Xpst0051
        | ErrorCode::Xpst0081 => Err(e),
        _ => Ok(false),
    })
}

fn branch_matches<'g>(
    branch: &PatternBranch,
    node: &Node,
    view: &TreeView<'_, '_>,
    ctx: &DynamicContext<'_, 'g>,
    sc: &StaticContext,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<bool> {
    if branch.item.is_some() {
        let item = Item::Node(node.clone());
        return branch.matches_item(&item, ctx, sc, host);
    }
    if let Some((expr, from_top)) = branch.selection.as_deref() {
        let base = ctx
            .clone()
            .with_static(sc.clone())
            .with_current_item(node.clone().into());
        let mut origin = Some(node.clone());
        while let Some(candidate) = origin {
            let focus = base.with_focus(candidate.clone().into(), 1, 1);
            let parent = parent_of(&candidate, view);
            let top = parent.is_none() && !is_document(&candidate, view);
            let expr = if top { from_top } else { expr };
            let selected = match host {
                Some(h) => expr.evaluate_with_host(&focus, h)?,
                None => expr.evaluate(&focus)?,
            };
            if selected.iter().any(|item| item.as_node() == Some(node)) {
                return Ok(true);
            }
            origin = parent;
        }
        return Ok(false);
    }
    if branch.steps.is_empty() {
        return Ok(branch.rooted
            && matches!(node, Node::Dom { id, .. } if view.kind(*id) == Some(XdmNodeKind::Document)));
    }
    match_step_at(
        &branch.steps,
        branch.rooted,
        branch.steps.len() - 1,
        node,
        view,
        ctx,
        sc,
        host,
    )
}

#[allow(clippy::too_many_arguments)]
fn match_step_at<'g>(
    steps: &[PatternStep],
    rooted: bool,
    idx: usize,
    node: &Node,
    view: &TreeView<'_, '_>,
    ctx: &DynamicContext<'_, 'g>,
    sc: &StaticContext,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<bool> {
    let step = &steps[idx];
    // XPath normally filters by axis before applying the node test.
    // Pattern matching starts with the candidate itself.
    if !reaches(step, node, view) {
        return Ok(false);
    }
    if !match_node_test(step.axis, &step.test, node, view, sc) {
        return Ok(false);
    }
    if !step.predicates.is_empty()
        && !predicates_match(step, node, view, ctx, sc, host)?
    {
        return Ok(false);
    }
    if idx == 0 {
        if !rooted {
            return Ok(true);
        }
        let mut above = parent_of(node, view);
        if step.descendant_gap {
            while let Some(next) =
                above.as_ref().and_then(|n| parent_of(n, view))
            {
                above = Some(next);
            }
        }
        return Ok(above.is_some_and(|n| is_document(&n, view)));
    }

    if step.descendant_gap {
        let mut cur = parent_of(node, view);
        while let Some(anc) = cur {
            if match_step_at(
                steps,
                rooted,
                idx - 1,
                &anc,
                view,
                ctx,
                sc,
                host,
            )? {
                return Ok(true);
            }
            cur = parent_of(&anc, view);
        }
        Ok(false)
    } else {
        let Some(p) = parent_of(node, view) else {
            return Ok(false);
        };
        match_step_at(steps, rooted, idx - 1, &p, view, ctx, sc, host)
    }
}

/// Whether the axis of a step can select a node of this kind.
fn reaches(step: &PatternStep, node: &Node, view: &TreeView<'_, '_>) -> bool {
    let Node::Dom { id, .. } = node else {
        return step.axis == Axis::Namespace
            || matches!(step.test, NodeTest::NamespaceNode);
    };
    match (step.axis, &step.test) {
        // A test of several kinds has no axis of its own, and
        // `document-node()` is not on the child axis.
        (_, NodeTest::Choice(_) | NodeTest::Document(_)) => true,
        (Axis::Attribute, _) => view.kind(*id) == Some(XdmNodeKind::Attribute),
        (Axis::Child | Axis::Descendant, _) => !matches!(
            view.kind(*id),
            None | Some(XdmNodeKind::Attribute | XdmNodeKind::Document)
        ),
        _ => false,
    }
}

fn is_document(node: &Node, view: &TreeView<'_, '_>) -> bool {
    matches!(node, Node::Dom { id, .. }
        if view.kind(*id) == Some(XdmNodeKind::Document))
}

fn parent_of(node: &Node, view: &TreeView<'_, '_>) -> Option<Node> {
    match node {
        Node::Dom { id, .. } => {
            view.parent(*id).map(|p| Node::dom(view.doc_id(), p))
        }
        Node::Namespace(ns) => Some(Node::dom(view.doc_id(), ns.parent())),
    }
}

fn predicates_match<'g>(
    step: &PatternStep,
    node: &Node,
    view: &TreeView<'_, '_>,
    ctx: &DynamicContext<'_, 'g>,
    sc: &StaticContext,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<bool> {
    if !step.positional {
        let focus =
            ctx.with_focus(node.clone().into(), 1, 1).with_static(sc.clone());
        for pred in &step.predicates {
            let value = match host {
                Some(h) => pred.evaluate_with_host(&focus, h)?,
                None => pred.evaluate(&focus)?,
            };
            if !value.effective_boolean_value()? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    // Sibling peers matching this step's NodeTest supply positional
    // context for numeric predicates like `item[1]`.
    let peers: Vec<Node> = match (step.axis, node) {
        (Axis::Attribute, Node::Dom { id, .. }) => match view.parent(*id) {
            Some(p) => view
                .attributes(p)
                .into_iter()
                .map(|a| Node::dom(view.doc_id(), a))
                .filter(|n| {
                    match_node_test(step.axis, &step.test, n, view, sc)
                })
                .collect(),
            None => vec![node.clone()],
        },
        (_, Node::Dom { id, .. }) => match view.parent(*id) {
            Some(p) => view
                .children(p)
                .into_iter()
                .map(|c| Node::dom(view.doc_id(), c))
                .filter(|n| {
                    match_node_test(step.axis, &step.test, n, view, sc)
                })
                .collect(),
            None => vec![node.clone()],
        },
        _ => vec![node.clone()],
    };
    if step.predicates.len() > 1 {
        let filtered = crate::xpath::eval::apply_predicates(
            peers.into_iter().map(crate::xdm::Item::Node).collect(),
            &step.predicates,
            &ctx.clone().with_static(sc.clone()),
            host,
        )?;
        return Ok(filtered.iter().any(|i| i.as_node() == Some(node)));
    }
    let size = peers.len();
    let pos = peers.iter().position(|n| n == node).map_or(1, |i| i + 1);
    let mut base_ctx = ctx.with_focus(node.clone().into(), pos, size);
    base_ctx = base_ctx.with_static(sc.clone());

    for pred in &step.predicates {
        let res = match host {
            Some(h) => pred.evaluate_with_host(&base_ctx, h)?,
            None => pred.evaluate(&base_ctx)?,
        };
        let keep = match res.first() {
            Some(crate::xdm::Item::Atomic(a))
                if res.len() == 1 && a.atomic_type().is_numeric() =>
            {
                a.to_f64()? == (pos as f64)
            }
            _ => res.effective_boolean_value()?,
        };
        if !keep {
            return Ok(false);
        }
    }
    Ok(true)
}
