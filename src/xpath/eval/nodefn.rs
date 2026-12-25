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

/// True if `fn:{local}#{n}` is defined here.
pub(super) fn available(local: &str, n: usize) -> bool {
    match local {
        "innermost"
        | "outermost"
        | "distinct-ordered-nodes"
        | "unordered"
        | "in-scope-prefixes" => n == 1,
        #[cfg(feature = "xml")]
        "parse-xml" | "parse-xml-fragment" => n == 1,
        "nilled" | "has-children" | "generate-id" | "path" | "node-name" => {
            n <= 1
        }
        "lang" | "id" | "idref" | "element-with-id" => matches!(n, 1 | 2),
        "resolve-QName" => n == 2,
        "namespace-uri-for-prefix" => n == 2,
        #[cfg(feature = "xslt")]
        "transform" => n == 1,
        "default-collation" => n == 0,
        _ => false,
    }
}

pub(super) fn call<'g>(
    local: &str,
    vals: &[Sequence],
    ctx: &DynamicContext<'_, 'g>,
    _host: Option<&dyn HostFunctions<'g>>,
) -> Option<Result<Sequence>> {
    if !available(local, vals.len()) {
        return None;
    }
    Some(match (local, vals) {
        ("distinct-ordered-nodes", [nodes]) => {
            let list = nodes.iter().map(|i| i.as_node().cloned());
            let Some(mut list) = list.collect::<Option<Vec<_>>>() else {
                return Some(Err(Error::new(
                    ErrorCode::Xpty0004,
                    "expected nodes",
                )));
            };
            sort_and_dedup_nodes(&mut list, ctx);
            Ok(list.into_iter().map(Item::Node).collect())
        }
        ("innermost" | "outermost", [nodes]) => {
            nested(nodes, local == "innermost", ctx)
        }
        ("id" | "idref" | "element-with-id", _) => ids(local, vals, ctx),
        ("resolve-QName", [name, el]) => resolve_qname(name, el, ctx),
        #[cfg(feature = "xslt")]
        ("transform", [options]) => transform::call(options, ctx, _host),
        ("unordered", [seq]) => Ok(seq.clone()),
        ("default-collation", []) => Ok(Sequence::from(Atomic::string(
            ctx.static_ctx.default_collation(),
        ))),
        ("nilled", _) => node_arg(vals, 0, ctx).and_then(|n| {
            if let Some(Node::Dom { doc, id }) = n {
                let view = ctx.view(doc)?;
                if view.kind(id) == Some(XdmNodeKind::Element) {
                    return Ok(Sequence::from(Atomic::boolean(
                        view.is_nilled(id),
                    )));
                }
            }
            Ok(Sequence::empty())
        }),
        ("has-children", _) => node_arg(vals, 0, ctx).and_then(|n| {
            let yes = match n {
                Some(Node::Dom { doc, id }) => {
                    !ctx.view(doc)?.children(id).is_empty()
                }
                _ => false,
            };
            Ok(Sequence::from(Atomic::boolean(yes)))
        }),
        ("generate-id", _) => node_arg(vals, 0, ctx).map(|n| {
            let id = n.map_or_else(String::new, |n| generate_id(&n));
            Sequence::from(Atomic::string(&id))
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
        ("parse-xml" | "parse-xml-fragment", [text]) => {
            parse_xml(text, ctx, local == "parse-xml-fragment")
        }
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

/// The number of a node within its document. exi keeps ids opaque, so
/// this reads the two halves that identify a node as they are hashed.
fn node_number(id: NodeId) -> u64 {
    use core::hash::{Hash, Hasher};
    #[derive(Default)]
    struct Halves(u64);
    impl Hasher for Halves {
        fn write(&mut self, bytes: &[u8]) {
            for b in bytes {
                self.0 = self.0 << 8 | u64::from(*b);
            }
        }
        fn write_u32(&mut self, n: u32) {
            self.0 = self.0 << 32 | u64::from(n);
        }
        fn finish(&self) -> u64 {
            // The node's index is written first. Later generations of
            // one index are rare, so this keeps ids short.
            self.0.rotate_left(32)
        }
    }
    let mut halves = Halves::default();
    id.hash(&mut halves);
    halves.finish()
}

fn generate_id(node: &Node) -> String {
    match node {
        Node::Dom { doc, id } => {
            format!("d{}n{}", doc.0, node_number(*id))
        }
        Node::Namespace(ns) => {
            format!(
                "d{}n{}ns{}",
                ns.doc_id().0,
                node_number(ns.parent()),
                ns.prefix().unwrap_or("")
            )
        }
    }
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
    let (doc, id) = match node {
        Some(Node::Dom { doc, id }) => (doc, id),
        Some(Node::Namespace(ns)) => {
            let prefix = ns.prefix().filter(|p| !p.is_empty());
            let name = prefix.map(|p| Atomic::QName(OwnedName::new("", p)));
            return Ok(name.into_iter().map(Item::from).collect());
        }
        None => return Ok(Sequence::empty()),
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

/// The first entity reference left in a tree. exi keeps one when a DTD
/// it does not read may declare the entity. The data model has no such
/// node, so its text would be lost without a word.
#[cfg(feature = "xml")]
pub(super) fn undeclared_entity(doc: &Document<'_>) -> Option<String> {
    let mut stack: Vec<_> = doc.root().into_iter().collect();
    while let Some(n) = stack.pop() {
        if doc.kind(n) == exi::dom::NodeKind::EntityReference {
            return Some(doc.node_name(n).into());
        }
        stack.extend(doc.children(n));
    }
    None
}

#[cfg(feature = "xml")]
pub(super) fn parse_xml(
    text: &Sequence,
    ctx: &DynamicContext<'_, '_>,
    fragment: bool,
) -> Result<Sequence> {
    if text.is_empty() {
        return Ok(Sequence::empty());
    }
    let doc = parse(&string_arg(text, ctx)?, ctx, fragment)?;
    let node = doc.document_node();
    let id = ctx.docs.store_created(doc, fragment, ctx.static_ctx.base_uri());
    Ok(Sequence::from(Node::dom(id, node)))
}

/// Parses an XML document, or the content of one.
#[cfg(feature = "xml")]
pub(super) fn parse<'g>(
    text: &str,
    ctx: &DynamicContext<'_, 'g>,
    fragment: bool,
) -> Result<Document<'g>> {
    let text = if fragment {
        let body = fragment_body(text).ok_or_else(|| {
            Error::new(ErrorCode::Fodc0006, "invalid XML text declaration")
        })?;
        format!("<fragment>{body}</fragment>")
    } else {
        // fn:parse-xml receives Unicode. The bytes passed to exi are
        // UTF-8 regardless of the original declaration.
        let mut text = text.to_string();
        if let Some(range) = encoding_range(&text) {
            text.replace_range(range, "UTF-8");
        }
        text
    };
    let strings = ctx.docs.strings().ok_or_else(|| {
        Error::new(ErrorCode::Fodc0006, "no string pool for new documents")
    })?;
    let doc = Document::parse_xml(strings, text.as_bytes()).map_err(|e| {
        Error::new(ErrorCode::Fodc0006, format!("not well-formed XML: {e}"))
    })?;
    if let Some(name) = undeclared_entity(&doc) {
        return Err(Error::new(
            ErrorCode::Fodc0006,
            format!("undeclared entity &{name};"),
        ));
    }
    Ok(doc)
}

// XML 1.0 §4.3.1. An external parsed entity may have a text
// declaration. Its encoding is required and standalone is forbidden.
#[cfg(feature = "xml")]
fn fragment_body(text: &str) -> Option<&str> {
    fn field<'a>(s: &'a str, key: &str) -> Option<(&'a str, &'a str)> {
        let s = s
            .strip_prefix(key)?
            .trim_start_matches([' ', '\t', '\r', '\n'])
            .strip_prefix('=')?
            .trim_start_matches([' ', '\t', '\r', '\n']);
        let quote = s.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
        s[1..].split_once(quote)
    }
    let space = [' ', '\t', '\r', '\n'];
    let Some(decl) =
        text.strip_prefix("<?xml").filter(|s| s.starts_with(space))
    else {
        return Some(text);
    };
    let mut rest = decl.trim_start_matches(space);
    if rest.starts_with("version") {
        let (version, tail) = field(rest, "version")?;
        if !matches!(version, "1.0" | "1.1") || !tail.starts_with(space) {
            return None;
        }
        rest = tail.trim_start_matches(space);
    }
    let (encoding, tail) = field(rest, "encoding")?;
    if !valid_encoding(encoding) {
        return None;
    }
    tail.trim_start_matches(space).strip_prefix("?>")
}

#[cfg(feature = "xml")]
pub(super) fn encoding_range(text: &str) -> Option<core::ops::Range<usize>> {
    let ws = [' ', '\t', '\r', '\n'];
    let (decl, _) = text.split_once("?>")?;
    let body = decl.strip_prefix("<?xml")?.strip_prefix(ws)?;
    let (_, tail) = body.split_once("encoding")?;
    let value =
        tail.trim_start_matches(ws).strip_prefix('=')?.trim_start_matches(ws);
    let quote = value.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
    let (enc, _) = value[1..].split_once(quote)?;
    let start = decl.len() - value.len() + 1;
    valid_encoding(enc).then_some(start..start + enc.len())
}

#[cfg(feature = "xml")]
fn valid_encoding(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_alphabetic())
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')
        })
}

fn resolve_qname(
    name: &Sequence,
    el: &Sequence,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    let (doc, id) = element(el, ctx)?;
    if name.is_empty() {
        return Ok(Sequence::empty());
    }
    let raw = string_arg(name, ctx)?;
    let name = crate::xdm::lexical::trim_xml_ws(&raw);
    let (prefix, local) = split_qname(name)
        .ok_or_else(|| Error::new(ErrorCode::Foca0002, "invalid QName"))?;
    let view = ctx.view(doc)?;
    let namespaces = view.namespace_nodes(id);
    let uri =
        namespaces.iter().find(|ns| ns.prefix() == prefix).map(|ns| ns.uri());
    let resolved = match prefix {
        Some(p) => {
            let uri = uri.ok_or_else(|| {
                Error::new(ErrorCode::Fons0004, "unbound prefix")
            })?;
            exi::Name::new(uri, local).with_prefix(p)
        }
        None => exi::Name::new(uri.unwrap_or(""), local),
    };
    Ok(Sequence::from(Atomic::QName(resolved.to_owned())))
}

fn ids(
    local: &str,
    vals: &[Sequence],
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    let node = node_arg(vals, 1, ctx)?
        .ok_or_else(|| Error::new(ErrorCode::Xpty0004, "expected node"))?;
    let doc = node.doc_id();
    let view = ctx.view(doc)?;
    let mut root = match node {
        Node::Dom { id, .. } => id,
        Node::Namespace(ns) => ns.parent(),
    };
    while let Some(p) = view.parent(root) {
        root = p;
    }
    if view.kind(root) != Some(XdmNodeKind::Document) {
        return Err(Error::new(ErrorCode::Fodc0001, "expected document root"));
    }
    let mut wanted = BTreeSet::new();
    for atom in ctx.docs.atomize_sequence(&vals[0], ctx.atomization)? {
        let raw = match atom {
            Atomic::String(s)
            | Atomic::DerivedString(s, _)
            | Atomic::UntypedAtomic(s)
            | Atomic::AnyUri(s) => s,
            _ => {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    "expected a string ID",
                ));
            }
        };
        // `fn:idref` takes each string as one ID.
        if local == "idref" {
            wanted.insert(raw.trim().to_string());
            continue;
        }
        for key in raw.split_ascii_whitespace().filter(|s| ncname(s)) {
            wanted.insert(key.to_string());
        }
    }
    let mut out = Sequence::empty();
    if wanted.is_empty() {
        return Ok(out);
    }
    // Schema type annotations (xs:ID, xs:IDREF, xs:IDREFS) identify IDs
    // and IDREFs on validated trees.
    if view.has_types() {
        let want_id = local == "id" || local == "element-with-id";
        let schema = ctx.static_ctx.schema();
        fn simple_id_kind(
            s: &exi::grammar::GrammarSet,
            st: exi::grammar::informed::SimpleTypeId,
            depth: usize,
        ) -> (bool, bool) {
            if depth > 16 {
                return (false, false);
            }
            if let Some(n) = s.simple_name(st) {
                let q = n.as_name();
                if q.uri() == XS_NS {
                    return match q.local_name() {
                        "ID" => (true, false),
                        "IDREF" | "IDREFS" => (false, true),
                        _ => (false, false),
                    };
                }
            }
            if let Some(item) = s.simple_list_item(st) {
                return simple_id_kind(s, item, depth + 1);
            }
            let members = s.simple_union_members(st);
            if !members.is_empty() {
                let mut id = false;
                let mut idref = false;
                for &m in members {
                    let (mi, mr) = simple_id_kind(s, m, depth + 1);
                    id |= mi;
                    idref |= mr;
                }
                return (id, idref);
            }
            if let Some(base) = s.simple_base(st) {
                return simple_id_kind(s, base, depth + 1);
            }
            (false, false)
        }
        let is_id_type = |t: &OwnedName| -> (bool, bool) {
            let q = t.as_name();
            if q.uri() == XS_NS {
                return match q.local_name() {
                    "ID" => (true, false),
                    "IDREF" | "IDREFS" => (false, true),
                    _ => (false, false),
                };
            }
            if let Some(s) = schema {
                if let Some(st) = s.simple_type_id(q.uri(), q.local_name()) {
                    let k = simple_id_kind(s, st, 0);
                    if k != (false, false) {
                        return k;
                    }
                }
                let id = s.derives_from(q.uri(), q.local_name(), XS_NS, "ID");
                let idref =
                    s.derives_from(q.uri(), q.local_name(), XS_NS, "IDREF")
                        || s.derives_from(
                            q.uri(),
                            q.local_name(),
                            XS_NS,
                            "IDREFS",
                        );
                return (id, idref);
            }
            (false, false)
        };
        let mut schema_found: Vec<NodeId> = Vec::new();
        for id in view.descendants(root) {
            if let Some(t) = view.type_annotation(id) {
                let (is_id, is_ref) = is_id_type(t);
                if want_id && is_id {
                    let value = view.string_value(id);
                    let hit = value
                        .split_ascii_whitespace()
                        .any(|tok| wanted.remove(tok));
                    if hit {
                        let target = if local == "element-with-id" {
                            view.parent(id)
                                .filter(|&p| {
                                    view.kind(p) == Some(XdmNodeKind::Element)
                                })
                                .unwrap_or(id)
                        } else {
                            id
                        };
                        schema_found.push(target);
                    }
                } else if local == "idref" && is_ref {
                    let value = view.string_value(id);
                    if value
                        .split_ascii_whitespace()
                        .any(|v| wanted.contains(v))
                    {
                        schema_found.push(id);
                    }
                }
            }
            for a in view.attributes(id) {
                if let Some(t) = view.type_annotation(a) {
                    let (is_id, is_ref) = is_id_type(t);
                    if want_id && is_id {
                        let value = view.string_value(a);
                        if wanted.remove(value.trim()) {
                            schema_found.push(id);
                        }
                    } else if local == "idref" && is_ref {
                        let value = view.string_value(a);
                        if value
                            .split_ascii_whitespace()
                            .any(|v| wanted.contains(v))
                        {
                            schema_found.push(a);
                        }
                    }
                } else if want_id
                    && view.node_name(a).is_some_and(|n| n.is(XML_NS, "id"))
                {
                    let value = view.string_value(a);
                    if wanted.remove(value.trim()) {
                        schema_found.push(id);
                    }
                }
            }
        }
        schema_found.sort_by(|a, b| view.compare_order(*a, *b));
        schema_found.dedup();
        return Ok(schema_found
            .into_iter()
            .map(|id| Item::from(Node::dom(doc, id)))
            .collect());
    }
    // Without a schema, only a DTD and `xml:id` say what is an ID.
    #[cfg(feature = "xml")]
    if let Some(types) =
        view.document().doctype().and_then(|d| library::dtd::ids(d.text))
    {
        let mut found: Vec<NodeId> = Vec::new();
        for id in view.descendants(root) {
            for a in view.attributes(id) {
                let xml_id =
                    view.node_name(a).is_some_and(|n| n.is(XML_NS, "id"));
                let is_ref = match types.kind(&view, id, a) {
                    Some(is_ref) => is_ref,
                    None if xml_id => false,
                    None => continue,
                };
                if is_ref != (local == "idref") {
                    continue;
                }
                let value = view.string_value(a);
                let hit = if is_ref {
                    value.split_ascii_whitespace().any(|v| wanted.contains(v))
                } else {
                    // The first element with an ID has it.
                    wanted.remove(value.trim())
                };
                if hit {
                    found.push(if is_ref { a } else { id });
                }
            }
        }
        found.dedup();
        return Ok(found
            .into_iter()
            .map(|id| Item::from(Node::dom(doc, id)))
            .collect());
    }
    if local == "idref" {
        return Ok(out);
    }
    for id in view.descendants(root) {
        if view.kind(id) == Some(XdmNodeKind::Element) {
            if let Some(value) = view.document().attribute(id, (XML_NS, "id"))
            {
                if wanted.remove(value.trim()) {
                    out.push(Item::from(Node::dom(doc, id)));
                    if wanted.is_empty() {
                        break;
                    }
                }
            }
        }
    }
    Ok(out)
}
