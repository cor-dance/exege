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

use alloc::format;
use alloc::vec;
use alloc::vec::Vec;

use crate::xdm::{Node, TreeView, XdmNodeKind};
use crate::xpath::eval::match_node_test;
use crate::xpath::{
    Axis, BinaryOp, DynamicContext, Expr, HostFunctions, NameTest, NodeTest,
    StaticContext, Step, parse,
};
use crate::{Error, ErrorCode, Result};

/// One step in a compiled [`PatternBranch`].
#[derive(Clone, Debug, PartialEq)]
struct PatternStep {
    axis: Axis,
    test: NodeTest,
    predicates: Vec<Expr>,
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
        let expr = parse(input).map_err(|e| {
            Error::new(
                ErrorCode::Xtse0340,
                format!("invalid match pattern {input:?}: {}", e.detail()),
            )
        })?;
        let mut union_exprs = Vec::new();
        flatten_union(&expr, &mut union_exprs);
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
        Ok(Pattern { branches })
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
            if branch_matches(branch, node, &view, ctx, static_ctx, host)? {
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

/// `input` after leading whitespace and XPath comments.
fn skip_comments(mut input: &str) -> &str {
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

fn compile_branch(expr: &Expr) -> Result<PatternBranch> {
    if matches!(expr, Expr::Root) {
        return Ok(PatternBranch {
            rooted: true,
            steps: Vec::new(),
            default_priority: -0.5,
            item: None,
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
            item: Some(preds),
        });
    }
    let mut rooted = false;
    let mut raw_steps: Vec<(&Step, bool)> = Vec::new();
    collect_path_steps(expr, &mut rooted, &mut raw_steps)?;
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
            predicates: s.predicates.clone(),
            descendant_gap: gap,
        })
        .collect();
    let default_priority = compute_default_priority(rooted, &steps);
    Ok(PatternBranch { rooted, steps, default_priority, item: None })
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
    match &step.test {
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
        // XSLT 3.0 §6.5: element(E, T) is 0.25, element(*, T) is 0.
        NodeTest::Typed { test, .. } => match **test {
            NodeTest::Element(Some(_)) | NodeTest::Attribute(Some(_)) => 0.25,
            _ => 0.0,
        },
        _ => -0.5,
    }
}

fn branch_matches<'g>(
    branch: &PatternBranch,
    node: &Node,
    view: &TreeView<'_, '_>,
    ctx: &DynamicContext<'_, 'g>,
    sc: &StaticContext,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<bool> {
    if let Some(preds) = &branch.item {
        let fctx =
            ctx.with_focus(node.clone().into(), 1, 1).with_static(sc.clone());
        for pred in preds {
            let res = match host {
                Some(h) => pred.evaluate_with_host(&fctx, h)?,
                None => pred.evaluate(&fctx)?,
            };
            let keep = match res.first() {
                Some(crate::xdm::Item::Atomic(a))
                    if res.len() == 1 && a.atomic_type().is_numeric() =>
                {
                    a.to_f64()? == 1.0
                }
                _ => res.effective_boolean_value()?,
            };
            if !keep {
                return Ok(false);
            }
        }
        return Ok(true);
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
    if matches!(step.test, NodeTest::AnyNode) {
        let eligible = match (step.axis, node) {
            (Axis::Attribute, Node::Dom { id, .. }) => {
                view.kind(*id) == Some(XdmNodeKind::Attribute)
            }
            (Axis::Namespace, Node::Namespace(_)) => true,
            (Axis::Child | Axis::Descendant, Node::Dom { id, .. }) => {
                matches!(
                    view.kind(*id),
                    Some(
                        XdmNodeKind::Element
                            | XdmNodeKind::Text
                            | XdmNodeKind::Comment
                            | XdmNodeKind::ProcessingInstruction
                    )
                )
            }
            _ => false,
        };
        if !eligible {
            return Ok(false);
        }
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
        if rooted && !step.descendant_gap {
            return match parent_of(node, view) {
                Some(p) => Ok(matches!(
                    p,
                    Node::Dom { id, .. } if view.kind(id) == Some(XdmNodeKind::Document)
                )),
                None => Ok(false),
            };
        }
        return Ok(true);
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
