// Functions on nodes (F&O 4.0 §2, §8, §14, §20).
//
// | Function | Notes |
// |---|---|
// | `innermost`, `outermost` | In document order, without duplicates |
// | `has-children`, `generate-id`, `path`, `node-name` | Default to the context node |
// | `lang` | Nearest `xml:lang`; matches the language or a subtag of it, ignoring case |
// | `parse-xml` | A new document (feature `xml`); text that is not XML raises FODC0006 |
// | `in-scope-prefixes`, `namespace-uri-for-prefix` | From the element's namespace nodes |
// | `unordered`, `default-collation` | Identity; the codepoint collation |
//
// `generate-id` numbers nodes in document order, which takes a walk of
// the document per call. A stable index from `exi::dom::NodeId` would
// make it constant time.
use alloc::collections::BTreeSet;

use super::*;

const CODEPOINT: &str =
    "http://www.w3.org/2005/xpath-functions/collation/codepoint";

/// True if `fn:{local}#{n}` is defined here.
pub(super) fn available(local: &str, n: usize) -> bool {
    match local {
        "innermost" | "outermost" | "unordered" | "in-scope-prefixes" => {
            n == 1
        }
        #[cfg(feature = "xml")]
        "parse-xml" => n == 1,
        "has-children" | "generate-id" | "path" | "node-name" => n <= 1,
        "lang" => matches!(n, 1 | 2),
        "namespace-uri-for-prefix" => n == 2,
        "default-collation" => n == 0,
        _ => false,
    }
}

pub(super) fn call(
    local: &str,
    vals: &[Sequence],
    ctx: &DynamicContext<'_, '_>,
) -> Option<Result<Sequence>> {
    if !available(local, vals.len()) {
        return None;
    }
    Some(match (local, vals) {
        ("innermost" | "outermost", [nodes]) => {
            nested(nodes, local == "innermost", ctx)
        }
        ("unordered", [seq]) => Ok(seq.clone()),
        ("default-collation", []) => {
            Ok(Sequence::from(Atomic::string(CODEPOINT)))
        }
        ("has-children", _) => node_arg(vals, 0, ctx).and_then(|n| {
            let yes = match n {
                Some(Node::Dom { doc, id }) => {
                    !ctx.view(doc)?.children(id).is_empty()
                }
                _ => false,
            };
            Ok(Sequence::from(Atomic::boolean(yes)))
        }),
        ("generate-id", _) => node_arg(vals, 0, ctx).and_then(|n| {
            let id = match n {
                Some(n) => generate_id(&n, ctx)?,
                None => String::new(),
            };
            Ok(Sequence::from(Atomic::string(&id)))
        }),
        ("path", _) => node_arg(vals, 0, ctx).and_then(|n| match n {
            Some(n) => Ok(Sequence::from(Atomic::string(&path(&n, ctx)?))),
            None => Ok(Sequence::empty()),
        }),
        ("node-name", _) => {
            node_arg(vals, 0, ctx).and_then(|n| node_name(n, ctx))
        }
        ("lang", [test, ..]) => node_arg(vals, 1, ctx).and_then(|n| {
            let test = if test.is_empty() {
                String::new()
            } else {
                single_atomic(test, ctx)?.to_xpath_string()
            };
            let found = match n {
                Some(Node::Dom { doc, id }) => lang(&ctx.view(doc)?, id)
                    .is_some_and(|l| {
                        let (l, t) = (l.to_lowercase(), test.to_lowercase());
                        l == t
                            || l.strip_prefix(&t)
                                .is_some_and(|r| r.starts_with('-'))
                    }),
                _ => false,
            };
            Ok(Sequence::from(Atomic::boolean(found)))
        }),
        #[cfg(feature = "xml")]
        ("parse-xml", [text]) => parse_xml(text, ctx),
        ("in-scope-prefixes", [el]) => {
            element(el, ctx).and_then(|(doc, id)| {
                Ok(ctx
                    .view(doc)?
                    .namespace_nodes(id)
                    .iter()
                    .map(|ns| {
                        Item::from(Atomic::string(ns.prefix().unwrap_or("")))
                    })
                    .collect())
            })
        }
        ("namespace-uri-for-prefix", [prefix, el]) => element(el, ctx)
            .and_then(|(doc, id)| {
                let prefix = if prefix.is_empty() {
                    String::new()
                } else {
                    single_atomic(prefix, ctx)?.to_xpath_string()
                };
                Ok(ctx
                    .view(doc)?
                    .namespace_nodes(id)
                    .iter()
                    .find(|ns| ns.prefix().unwrap_or("") == prefix)
                    .filter(|ns| !ns.uri().is_empty())
                    .map(|ns| Sequence::from(Atomic::AnyUri(ns.uri().into())))
                    .unwrap_or_default())
            }),
        _ => return None,
    })
}

/// The node argument at `index`, or the context node when the
/// argument is left out.
fn node_arg(
    vals: &[Sequence],
    index: usize,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Option<Node>> {
    let item = match vals.get(index) {
        None => return ctx.require_context_node().map(|n| Some(n.clone())),
        Some(seq) if seq.is_empty() => return Ok(None),
        Some(seq) => single_item(seq)?,
    };
    match item {
        Item::Node(n) => Ok(Some(n.clone())),
        _ => Err(Error::new(ErrorCode::Xpty0004, "expected a node")),
    }
}

fn element(
    seq: &Sequence,
    ctx: &DynamicContext<'_, '_>,
) -> Result<(DocId, NodeId)> {
    match single_item(seq)? {
        Item::Node(Node::Dom { doc, id })
            if ctx.view(*doc)?.kind(*id) == Some(XdmNodeKind::Element) =>
        {
            Ok((*doc, *id))
        }
        _ => Err(Error::new(ErrorCode::Xpty0004, "expected an element")),
    }
}

/// The parent of any node, namespace nodes included.
fn parent(node: &Node, ctx: &DynamicContext<'_, '_>) -> Result<Option<Node>> {
    Ok(match node {
        Node::Dom { doc, id } => {
            ctx.view(*doc)?.parent(*id).map(|p| Node::dom(*doc, p))
        }
        Node::Namespace(ns) => Some(Node::dom(ns.doc_id(), ns.parent())),
    })
}

type Key = (DocId, NodeId);

fn key(node: &Node) -> Option<Key> {
    node.as_dom()
}

/// `fn:innermost` keeps nodes that are not ancestors of another node
/// in the input; `fn:outermost` keeps nodes with no ancestor in it.
fn nested(
    nodes: &Sequence,
    inner: bool,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    let mut list = Vec::with_capacity(nodes.len());
    for item in nodes.iter() {
        match item {
            Item::Node(n) => list.push(n.clone()),
            _ => {
                return Err(Error::new(ErrorCode::Xpty0004, "expected nodes"));
            }
        }
    }
    sort_and_dedup_nodes(&mut list, ctx);
    let members: BTreeSet<Key> = list.iter().filter_map(key).collect();
    let mut ancestors_of_members = BTreeSet::new();
    let mut keep = Vec::with_capacity(list.len());
    if inner {
        for n in &list {
            let mut cur = parent(n, ctx)?;
            while let Some(p) = cur {
                if !ancestors_of_members.insert(key(&p)) {
                    break;
                }
                cur = parent(&p, ctx)?;
            }
        }
    }
    for n in list {
        let keep_it = if inner {
            !ancestors_of_members.contains(&key(&n))
        } else {
            let mut cur = parent(&n, ctx)?;
            let mut nested = false;
            while let Some(p) = cur {
                if key(&p).is_some_and(|k| members.contains(&k)) {
                    nested = true;
                    break;
                }
                cur = parent(&p, ctx)?;
            }
            !nested
        };
        if keep_it {
            keep.push(Item::Node(n));
        }
    }
    Ok(keep.into_iter().collect())
}

fn lang(view: &TreeView<'_, '_>, mut id: NodeId) -> Option<String> {
    loop {
        if view.kind(id) == Some(XdmNodeKind::Element) {
            for a in view.attributes(id) {
                if view.node_name(a).is_some_and(|n| n.is(XML_NS, "lang")) {
                    return Some(view.string_value(a));
                }
            }
        }
        id = view.parent(id)?;
    }
}

/// Numbers `id` by its place in document order. Attributes count
/// after their element, before its children.
fn ordinal(view: &TreeView<'_, '_>, id: NodeId) -> usize {
    let mut n = 0;
    let mut stack = vec![view.document_node()];
    while let Some(cur) = stack.pop() {
        if cur == id {
            return n;
        }
        n += 1;
        for a in view.attributes(cur) {
            if a == id {
                return n;
            }
            n += 1;
        }
        stack.extend(view.children(cur).into_iter().rev());
    }
    n
}

fn generate_id(node: &Node, ctx: &DynamicContext<'_, '_>) -> Result<String> {
    Ok(match node {
        Node::Dom { doc, id } => {
            format!("d{}n{}", doc.0, ordinal(&ctx.view(*doc)?, *id))
        }
        Node::Namespace(ns) => {
            let view = ctx.view(ns.doc_id())?;
            format!(
                "d{}n{}ns{}",
                ns.doc_id().0,
                ordinal(&view, ns.parent()),
                ns.prefix().unwrap_or("")
            )
        }
    })
}

/// One step of `fn:path`, counting earlier siblings like `node`.
fn step(view: &TreeView<'_, '_>, id: NodeId) -> String {
    let kind = view.kind(id);
    let name = view.node_name(id);
    let same = |other: NodeId| {
        view.kind(other) == kind
            && match (kind, &name) {
                (Some(XdmNodeKind::Element), Some(n)) => {
                    view.node_name(other).is_some_and(|o| {
                        o.uri() == n.uri() && o.local_name() == n.local_name()
                    })
                }
                (Some(XdmNodeKind::ProcessingInstruction), Some(n)) => view
                    .node_name(other)
                    .is_some_and(|o| o.local_name() == n.local_name()),
                _ => true,
            }
    };
    let pos = || {
        1 + view
            .preceding_siblings(id)
            .into_iter()
            .filter(|&s| same(s))
            .count()
    };
    match (kind, name) {
        (Some(XdmNodeKind::Element), Some(n)) => {
            format!("Q{{{}}}{}[{}]", n.uri(), n.local_name(), pos())
        }
        (Some(XdmNodeKind::Attribute), Some(n)) if n.uri().is_empty() => {
            format!("@{}", n.local_name())
        }
        (Some(XdmNodeKind::Attribute), Some(n)) => {
            format!("@Q{{{}}}{}", n.uri(), n.local_name())
        }
        (Some(XdmNodeKind::Text), _) => format!("text()[{}]", pos()),
        (Some(XdmNodeKind::Comment), _) => format!("comment()[{}]", pos()),
        (Some(XdmNodeKind::ProcessingInstruction), Some(n)) => {
            format!("processing-instruction({})[{}]", n.local_name(), pos())
        }
        _ => String::new(),
    }
}

/// `fn:path`: steps from the root, which is written `/` for a
/// document and `Q{fn}root()` otherwise.
fn path(node: &Node, ctx: &DynamicContext<'_, '_>) -> Result<String> {
    let mut steps = Vec::new();
    let (doc, mut id) = match node {
        Node::Dom { doc, id } => (*doc, *id),
        Node::Namespace(ns) => {
            steps.push(match ns.prefix() {
                Some(p) => format!("namespace::{p}"),
                None => format!("namespace::*[Q{{{FN_NS}}}local-name()=\"\"]"),
            });
            (ns.doc_id(), ns.parent())
        }
    };
    let view = ctx.view(doc)?;
    while let Some(p) = view.parent(id) {
        steps.push(step(&view, id));
        id = p;
    }
    steps.reverse();
    let rooted = view.kind(id) == Some(XdmNodeKind::Document);
    Ok(match (rooted, steps.is_empty()) {
        (true, true) => "/".into(),
        (true, false) => format!("/{}", steps.join("/")),
        (false, true) => format!("Q{{{FN_NS}}}root()"),
        (false, false) => format!("Q{{{FN_NS}}}root()/{}", steps.join("/")),
    })
}

fn node_name(
    node: Option<Node>,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    let Some(Node::Dom { doc, id }) = node else {
        return Ok(Sequence::empty());
    };
    let view = ctx.view(doc)?;
    let named = matches!(
        view.kind(id),
        Some(
            XdmNodeKind::Element
                | XdmNodeKind::Attribute
                | XdmNodeKind::ProcessingInstruction
        )
    );
    Ok(match view.node_name(id).filter(|_| named) {
        Some(n) => {
            let mut q = OwnedName::new(n.uri(), n.local_name());
            if let Some(p) = n.prefix().filter(|p| !p.is_empty()) {
                q = q.with_prefix(p);
            }
            Sequence::from(Atomic::QName(q))
        }
        None => Sequence::empty(),
    })
}

#[cfg(feature = "xml")]
fn parse_xml(
    text: &Sequence,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    if text.is_empty() {
        return Ok(Sequence::empty());
    }
    let text = single_atomic(text, ctx)?.to_xpath_string();
    let strings = ctx.docs.strings().ok_or_else(|| {
        Error::new(ErrorCode::Fodc0006, "no string pool for new documents")
    })?;
    let doc = Document::parse_xml(strings, text.as_bytes()).map_err(|e| {
        Error::new(ErrorCode::Fodc0006, format!("not well-formed XML: {e}"))
    })?;
    let node = doc.document_node();
    let id = ctx.docs.add_created(doc);
    Ok(Sequence::from(Node::dom(id, node)))
}
