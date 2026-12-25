// Paths over maps and arrays (XPath 4.0 §4.7).
use super::*;

/// The node a path starts from: a map or array becomes the root of a
/// new tree.
pub(super) fn origin(item: &Item) -> Option<Item> {
    match item {
        Item::Node(_) | Item::JNode(_) => Some(item.clone()),
        Item::Map(_) | Item::Array(_) => {
            Some(Item::JNode(JNode::root(Sequence::one(item.clone()))))
        }
        _ => None,
    }
}

pub(super) fn root(node: &Rc<JNode>) -> Rc<JNode> {
    let mut top = node;
    while let Some(parent) = top.parent() {
        top = parent;
    }
    top.clone()
}

/// Whether `E1/E2` applies `E2` to each JNode, rather than using it as
/// a key (§4.7.3).
pub(super) fn navigates(e: &Expr) -> bool {
    match e {
        Expr::ContextItem
        | Expr::Root
        | Expr::Step(_)
        | Expr::DynamicStep { .. }
        | Expr::Path { .. } => true,
        Expr::Binary { op, left, right } => {
            matches!(
                op,
                BinaryOp::Union
                    | BinaryOp::Intersect
                    | BinaryOp::Except
                    | BinaryOp::Otherwise
            ) && navigates(left)
                && navigates(right)
        }
        Expr::Sequence(items) => items.iter().all(navigates),
        Expr::Filter { base, .. } => navigates(base),
        Expr::If { then_branch, else_branch, .. } => {
            navigates(then_branch) && navigates(else_branch)
        }
        Expr::Let { body, .. }
        | Expr::For { body, .. }
        | Expr::ForEach { body, .. } => navigates(body),
        #[cfg(feature = "xquery")]
        Expr::XQuery(xq) => match xq.as_ref() {
            crate::xquery::ast::XQExpr::Flwor { ret, .. } => navigates(ret),
            crate::xquery::ast::XQExpr::TryCatch { body, catches, .. } => {
                navigates(body) && catches.iter().all(|(_, h)| navigates(h))
            }
            crate::xquery::ast::XQExpr::Switch { cases, default, .. } => {
                cases.iter().all(|(_, b)| navigates(b)) && navigates(default)
            }
            crate::xquery::ast::XQExpr::Typeswitch { cases, .. } => {
                cases.iter().all(|c| navigates(&c.body))
            }
            _ => false,
        },
        _ => false,
    }
}

fn axis_error() -> Error {
    Error::new(ErrorCode::Xpty0004, "the axis does not apply to this node")
}

/// The nodes on an axis in proximity order.
fn axis_nodes(axis: Axis, node: &Rc<JNode>) -> Result<Vec<Rc<JNode>>> {
    fn descend(node: &Rc<JNode>, out: &mut Vec<Rc<JNode>>) {
        for child in JNode::children(node) {
            out.push(child.clone());
            descend(&child, out);
        }
    }
    let siblings = |node: &Rc<JNode>, before: bool| {
        let all = match node.parent() {
            Some(p) if !node.is_item() => JNode::children(p),
            _ => Vec::new(),
        };
        let at = all.iter().position(|n| n == node);
        match at {
            None => Vec::new(),
            Some(i) if before => all[..i].iter().rev().cloned().collect(),
            Some(i) => all[i + 1..].to_vec(),
        }
    };
    let mut out = Vec::new();
    if matches!(
        axis,
        Axis::SelfAxis
            | Axis::AncestorOrSelf
            | Axis::DescendantOrSelf
            | Axis::FollowingOrSelf
            | Axis::PrecedingOrSelf
            | Axis::FollowingSiblingOrSelf
            | Axis::PrecedingSiblingOrSelf
    ) {
        out.push(node.clone());
    }
    match axis {
        Axis::SelfAxis => {}
        Axis::Child => out = JNode::children(node),
        Axis::Item => out = JNode::items(node),
        Axis::Descendant | Axis::DescendantOrSelf => descend(node, &mut out),
        Axis::Parent => out.extend(node.parent().cloned()),
        Axis::Ancestor | Axis::AncestorOrSelf => {
            let mut top = node;
            while let Some(parent) = top.parent() {
                out.push(parent.clone());
                top = parent;
            }
        }
        Axis::FollowingSibling | Axis::FollowingSiblingOrSelf => {
            out.extend(siblings(node, false));
        }
        Axis::PrecedingSibling | Axis::PrecedingSiblingOrSelf => {
            out.extend(siblings(node, true));
        }
        Axis::Following | Axis::FollowingOrSelf => {
            let mut top = Some(node);
            while let Some(n) = top {
                // A node of the item axis comes before the children of
                // its parent.
                let after = match n.parent() {
                    Some(p) if n.is_item() => JNode::children(p),
                    _ => siblings(n, false),
                };
                for sibling in after {
                    out.push(sibling.clone());
                    descend(&sibling, &mut out);
                }
                top = n.parent();
            }
        }
        Axis::Preceding | Axis::PrecedingOrSelf => {
            let mut top = Some(node);
            while let Some(n) = top {
                for sibling in siblings(n, true) {
                    let mut tree = vec![sibling.clone()];
                    descend(&sibling, &mut tree);
                    out.extend(tree.into_iter().rev());
                }
                top = n.parent();
            }
        }
        Axis::Attribute | Axis::Namespace => return Err(axis_error()),
    }
    Ok(out)
}

/// Whether a node test selects a JNode.
pub(super) fn matches(
    test: &NodeTest,
    node: &JNode,
    ctx: &DynamicContext<'_, '_>,
) -> Result<bool> {
    Ok(match test {
        NodeTest::AnyNode => true,
        NodeTest::Choice(tests) => {
            for t in tests {
                if matches(t, node, ctx)? {
                    return Ok(true);
                }
            }
            false
        }
        NodeTest::JNode { key, value } => {
            let fits = match key {
                JKey::Any => true,
                JKey::Root => node.key().is_none(),
                JKey::Is(k) => node.key().is_some_and(|key| key.same_key(k)),
                JKey::Name(q) => {
                    let name = ctx.static_ctx.resolve_attr_name(q)?;
                    let name = Atomic::qname(name);
                    node.key().is_some_and(|key| key.same_key(&name))
                }
            };
            fits && match value {
                Some(ty) => matches_sequence_type(node.value(), ty, ctx)?,
                None => true,
            }
        }
        NodeTest::Name(name) => {
            let key = node.key();
            let q = match key {
                Some(Atomic::QName(q)) => Some(q.as_name()),
                _ => None,
            };
            match name {
                NameTest::Wildcard => true,
                NameTest::Name(QNameRef::Prefixed { prefix: None, local }) => {
                    key.is_some_and(|k| k.same_key(&Atomic::string(local)))
                }
                NameTest::Name(name) => {
                    let name = ctx.static_ctx.resolve_attr_name(name)?;
                    q.is_some_and(|q| q == name.as_name())
                }
                NameTest::PrefixWildcard(p) => {
                    let uri = ctx.static_ctx.namespace_uri(p);
                    q.is_some_and(|q| Some(q.uri()) == uri)
                }
                NameTest::UriWildcard(uri) => {
                    q.is_some_and(|q| q.uri() == uri.as_ref())
                }
                NameTest::LocalWildcard(local) => {
                    q.is_some_and(|q| q.local_name() == local.as_ref())
                }
            }
        }
        _ => false,
    })
}

/// An axis step from a JNode.
pub(super) fn step<'g>(
    step: &Step,
    node: &Rc<JNode>,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    let mut found = Vec::new();
    for n in axis_nodes(step.axis, node)? {
        if matches(&step.test, &n, ctx)? {
            found.push(Item::JNode(n));
        }
    }
    finish(found, step.axis, &step.predicates, ctx, host)
}

fn finish<'g>(
    found: Vec<Item>,
    axis: Axis,
    predicates: &[Expr],
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    let found = found.into_iter().collect();
    let kept = apply_predicates(found, predicates, false, ctx, host)?;
    if !axis.is_reverse() {
        return Ok(kept);
    }
    let mut kept: Vec<Item> = kept.into_iter().collect();
    kept.reverse();
    Ok(kept.into_iter().collect())
}

/// `axis::{ E }` (§4.7.5.2), from the context node.
pub(super) fn dynamic_step<'g>(
    axis: Axis,
    keys: &Expr,
    predicates: &[Expr],
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    let item = ctx.require_context_item()?;
    let Some(node) = origin(item) else { return Err(axis_error()) };
    let keys = eval_expr(keys, &ctx.without_focus(), host)?;
    let keys = ctx.docs.atomize_sequence(&keys, ctx.atomization)?;
    let mut found = Vec::new();
    match &node {
        Item::JNode(node) => {
            for n in axis_nodes(axis, node)? {
                let hit = n
                    .key()
                    .is_some_and(|key| keys.iter().any(|k| k.same_key(key)));
                if hit {
                    found.push(Item::JNode(n));
                }
            }
        }
        Item::Node(node) => {
            if axis == Axis::Item {
                return Err(axis_error());
            }
            let view = ctx.view(node.doc_id())?;
            let principal = NodeTest::Name(NameTest::Wildcard);
            let sc = &ctx.static_ctx;
            visit_axis(axis, node, &view, |n| {
                let hit = match_node_test(axis, &principal, &n, &view, sc)
                    && keys.iter().any(|k| named(&n, k, &view));
                if hit {
                    found.push(Item::Node(n));
                }
                true
            });
        }
        _ => {}
    }
    finish(found, axis, predicates, ctx, host)
}

fn named(node: &Node, key: &Atomic, view: &TreeView<'_, '_>) -> bool {
    let (uri, local) = match node {
        Node::Dom { id, .. } => match view.node_name(*id) {
            Some(n) => (n.uri().to_string(), n.local_name().to_string()),
            None => return false,
        },
        Node::Namespace(ns) => {
            (String::new(), ns.prefix().unwrap_or("").to_string())
        }
    };
    match key {
        Atomic::QName(q) => q.as_name().is(&uri, &local),
        Atomic::String(s)
        | Atomic::DerivedString(s, _)
        | Atomic::AnyUri(s)
        | Atomic::UntypedAtomic(s) => **s == *local,
        _ => false,
    }
}

/// Puts nodes in document order without duplicates. XNodes come first.
pub(super) fn sort(
    items: Vec<Item>,
    ctx: &DynamicContext<'_, '_>,
) -> Sequence {
    let mut nodes = Vec::new();
    let mut jnodes: Vec<Rc<JNode>> = Vec::new();
    for item in items {
        match item {
            Item::Node(n) => nodes.push(n),
            Item::JNode(n) => jnodes.push(n),
            _ => {}
        }
    }
    sort_and_dedup_nodes(&mut nodes, ctx);
    jnodes.sort_by(|a, b| a.order(b));
    jnodes.dedup();
    let nodes = nodes.into_iter().map(Item::Node);
    nodes.chain(jnodes.into_iter().map(Item::JNode)).collect()
}

/// Compares two nodes of either kind in document order.
pub(super) fn compare(
    a: &Item,
    b: &Item,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Ordering> {
    match (a, b) {
        (Item::Node(a), Item::Node(b)) => ctx
            .docs
            .compare_nodes(a, b)
            .ok_or_else(|| Error::new(ErrorCode::Xpty0004, "unknown tree")),
        (Item::JNode(a), Item::JNode(b)) => Ok(a.order(b)),
        (Item::Node(_), Item::JNode(_)) => Ok(Ordering::Less),
        (Item::JNode(_), Item::Node(_)) => Ok(Ordering::Greater),
        _ => Err(Error::new(ErrorCode::Xpty0004, "expected nodes")),
    }
}

/// The nodes in the operand of a set operator.
pub(super) fn operand(
    seq: Sequence,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    let nodes = |i: &Item| matches!(i, Item::Node(_) | Item::JNode(_));
    if !seq.iter().all(nodes) {
        return Err(Error::new(ErrorCode::Xpty0004, "expected nodes"));
    }
    Ok(sort(seq.into_iter().collect(), ctx))
}
