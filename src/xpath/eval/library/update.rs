// fn:update (F&O 4.0 §12.5) and fn:path (§12.2.9).
use super::native::Call;
use super::*;

fn invalid(what: &str) -> Error {
    Error::new(ErrorCode::Foup0004, what.to_string())
}

/// A JNode that has no place in a tree yet.
type Entry = (Option<Atomic>, Sequence);

/// What the value of a JNode makes of its children.
#[derive(Clone, Copy, PartialEq)]
enum Shape {
    Map,
    Array,
    Sequence,
    Leaf,
}

fn shape(value: &Sequence) -> Shape {
    match value.first() {
        Some(Item::Map(_)) if value.len() == 1 => Shape::Map,
        Some(Item::Array(_)) if value.len() == 1 => Shape::Array,
        _ if value.len() > 1 => Shape::Sequence,
        _ => Shape::Leaf,
    }
}

struct Update<'a, 'b, 'd, 'g> {
    call: &'a Call<'b, 'd, 'g>,
    actions: &'a XdmMap,
    selected: Vec<Item>,
    /// Ancestors of the selected nodes, up to the origin.
    changed: Vec<Item>,
}

pub(super) fn call(c: &Call<'_, '_, '_>) -> Result<Sequence> {
    let Some(value) = c.vals[0].first() else { return Ok(Sequence::empty()) };
    let is_node = matches!(value, Item::Node(_) | Item::JNode(_));
    let origin = if is_node {
        value.clone()
    } else {
        Item::JNode(JNode::root(c.vals[0].clone()))
    };
    let actions = single_map(&c.vals[2])?;
    let has = |name: &str| actions.get(&Atomic::string(name)).is_some();
    if actions.is_empty() {
        return Err(invalid("no actions"));
    }
    let changes = has("replace-value") || has("rename");
    if (has("delete") && has("replace"))
        || ((has("delete") || has("replace")) && changes)
    {
        return Err(invalid("these actions cannot be combined"));
    }
    let nodes = c.apply(1, &[Sequence::one(origin.clone())])?;
    let mut update =
        Update { call: c, actions, selected: Vec::new(), changed: Vec::new() };
    for node in nodes.iter() {
        update.select(node, &origin)?;
    }
    match &origin {
        Item::JNode(n) => {
            let value = update.jvalue(n)?;
            if !is_node {
                return Ok(value);
            }
            let node = JNode::orphan(n.key().cloned(), value);
            Ok(Sequence::one(Item::JNode(node)))
        }
        Item::Node(n) => update.xnode(n),
        _ => Ok(Sequence::empty()),
    }
}

impl Update<'_, '_, '_, '_> {
    fn has(&self, nodes: &[Item], node: &Item) -> bool {
        nodes.iter().any(|n| {
            matches!(n, Item::Node(_)) == matches!(node, Item::Node(_))
                && jnode::compare(n, node, self.call.ctx)
                    .is_ok_and(Ordering::is_eq)
        })
    }

    /// Notes a selected node and the way to it.
    fn select(&mut self, node: &Item, origin: &Item) -> Result<()> {
        let outside = || {
            Error::new(
                ErrorCode::Foup0003,
                "a selected node is not below the updated one",
            )
        };
        if self.has(&self.selected, node) {
            return Ok(());
        }
        let mut way = Vec::new();
        let mut at = node.clone();
        loop {
            let up = match &at {
                Item::Node(Node::Dom { doc, id }) => {
                    let view = self.call.ctx.view(*doc)?;
                    view.parent(*id).map(|p| Item::Node(Node::dom(*doc, p)))
                }
                Item::JNode(n) if !n.is_item() => {
                    n.parent().cloned().map(Item::JNode)
                }
                _ => None,
            };
            at = up.ok_or_else(outside)?;
            let end = self.has(core::slice::from_ref(origin), &at);
            way.push(at.clone());
            if end {
                break;
            }
        }
        self.selected.push(node.clone());
        for node in way {
            if !self.has(&self.changed, &node) {
                self.changed.push(node);
            }
        }
        Ok(())
    }

    fn action(&self, name: &str) -> Option<&Sequence> {
        self.actions.get(&Atomic::string(name))
    }

    /// The operand of an action for a constructed node.
    fn operand(&self, name: &str, node: &Item) -> Result<Option<Sequence>> {
        let Some(value) = self.action(name) else { return Ok(None) };
        let Some(Item::Function(_)) =
            value.first().filter(|_| value.len() == 1)
        else {
            return Ok(Some(value.clone()));
        };
        let ctx = self.call.ctx;
        let ty = sequence_type("fn(node()) as item()*")?;
        let f = function_conversion(value, Some(&ty), ctx)?;
        let args = [Sequence::one(node.clone())];
        eval_call_item(single_item(&f)?, &args, ctx, self.call.host).map(Some)
    }

    // JNodes

    fn jvalue(&self, node: &Rc<JNode>) -> Result<Sequence> {
        if !self.has(&self.changed, &Item::JNode(node.clone())) {
            return Ok(node.value().clone());
        }
        let kind = shape(node.value());
        let mut out: Vec<Entry> = Vec::new();
        for child in JNode::children(node) {
            let value = self.jvalue(&child)?;
            let key = child.key().cloned();
            if self.has(&self.selected, &Item::JNode(child)) {
                self.jnode(kind, key, value, &mut out)?;
            } else {
                out.push((key, value));
            }
        }
        Ok(match kind {
            Shape::Map => {
                let mut map = XdmMap::new();
                for (key, value) in out {
                    let key = key.ok_or_else(|| invalid("no key"))?;
                    if map.get(&key).is_some() {
                        return Err(invalid("a key occurs twice"));
                    }
                    map.insert(key, value);
                }
                Sequence::one(Item::from(map))
            }
            Shape::Array => {
                native::array(out.into_iter().map(|(_, v)| v).collect())
            }
            _ => out.into_iter().flat_map(|(_, v)| v).collect(),
        })
    }

    /// Applies the actions to a selected JNode.
    fn jnode(
        &self,
        parent: Shape,
        key: Option<Atomic>,
        value: Sequence,
        out: &mut Vec<Entry>,
    ) -> Result<()> {
        let node = Item::JNode(JNode::orphan(key.clone(), value.clone()));
        if let Some(v) = self.operand("insert-before", &node)? {
            self.entries(&v, parent, out)?;
        }
        if let Some(v) = self.operand("delete", &node)? {
            if !v.is_empty() {
                return Err(invalid("'delete' has an operand"));
            }
        } else if let Some(v) = self.operand("replace", &node)? {
            self.entries(&v, parent, out)?;
        } else {
            let value = self.operand("replace-value", &node)?.unwrap_or(value);
            let key = match self.operand("rename", &node)? {
                None => key,
                Some(_) if parent != Shape::Map => {
                    return Err(invalid("only map entries have names"));
                }
                Some(v) => match (v.first(), v.len()) {
                    (Some(Item::Atomic(a)), 1) => Some(a.clone()),
                    _ => {
                        return Err(Error::new(
                            ErrorCode::Xpty0004,
                            "a key must be one atomic item",
                        ));
                    }
                },
            };
            out.push((key, value));
        }
        if let Some(v) = self.operand("insert-after", &node)? {
            self.entries(&v, parent, out)?;
        }
        Ok(())
    }

    /// The JNodes that an operand contributes.
    fn entries(
        &self,
        operand: &Sequence,
        parent: Shape,
        out: &mut Vec<Entry>,
    ) -> Result<()> {
        let misplaced = || invalid("an operand that does not fit here");
        for item in operand.iter() {
            let (root, kind) = match item {
                Item::Map(_) | Item::Array(_) => {
                    let value = Sequence::one(item.clone());
                    let kind = shape(&value);
                    (JNode::root(value), Some(kind))
                }
                Item::JNode(n)
                    if n.parent().is_none() && n.key().is_none() =>
                {
                    (n.clone(), Some(shape(n.value())))
                }
                Item::JNode(n) => {
                    let kind = n.parent().map(|p| shape(p.value()));
                    (n.clone(), kind)
                }
                _ => return Err(misplaced()),
            };
            let fits = match kind {
                None => parent != Shape::Map || root.key().is_some(),
                Some(kind) => match parent {
                    Shape::Map => kind == Shape::Map,
                    Shape::Array => kind == Shape::Array,
                    _ => kind != Shape::Map,
                },
            };
            let whole = root.parent().is_some() || root.key().is_some();
            if whole {
                if !fits {
                    return Err(misplaced());
                }
                out.push((root.key().cloned(), root.value().clone()));
                continue;
            }
            let children = JNode::children(&root);
            if !fits && !children.is_empty() {
                return Err(misplaced());
            }
            for n in children {
                out.push((n.key().cloned(), n.value().clone()));
            }
        }
        Ok(())
    }

    // XNodes

    fn instruction(
        &self,
        like: &Node,
        name: Sequence,
        value: &str,
    ) -> Result<Sequence> {
        let target = match name.first() {
            Some(Item::Atomic(Atomic::QName(q))) => {
                q.as_name().local_name().to_string()
            }
            _ => String::new(),
        };
        let built = self.build(
            "processing-instruction {local-name-from-QName($n)} {$v}",
            like,
            &[("n", name), ("v", native::text(value))],
        )?;
        let docs = &self.call.ctx.docs;
        let Some(strings) =
            docs.strings().filter(|_| value.starts_with(strings::is_space))
        else {
            return Ok(built);
        };
        // The constructor drops the space that starts a value.
        let mut doc = Document::new(strings);
        let id = doc.new_pi(&target, value);
        Ok(Sequence::from(Node::dom(docs.add_created(doc), id)))
    }

    /// Builds a node like `like` from new parts.
    fn build(
        &self,
        text: &str,
        like: &Node,
        vars: &[(&str, Sequence)],
    ) -> Result<Sequence> {
        let c = self.call;
        let mut inner = c.ctx.enter_call()?.without_focus();
        inner.static_ctx = scope();
        if let Node::Dom { doc, id } = like {
            // The new element gets its own `xml:base` again.
            let view = c.ctx.view(*doc)?;
            let own = view.attributes(*id).into_iter().any(|a| {
                view.node_name(a).is_some_and(|n| n.is(XML_NS, "base"))
            });
            let above = view.parent(*id).filter(|_| own);
            let base = uri::base_uri(&view, above.unwrap_or(*id));
            inner.static_ctx.set_base_uri(base.as_deref());
        }
        inner.vars = scope::Vars::default();
        for (name, value) in vars {
            inner.bind_var(OwnedName::new("", name), value.clone());
        }
        eval_expr(&parse(text)?, &inner, c.host).map_err(|e| match e.code() {
            ErrorCode::Xqdy0025
            | ErrorCode::Xqdy0026
            | ErrorCode::Xqdy0041
            | ErrorCode::Xqdy0044
            | ErrorCode::Xqdy0064
            | ErrorCode::Xqdy0072
            | ErrorCode::Xqdy0074
            | ErrorCode::Xqdy0096 => invalid(&e.to_string()),
            _ => e,
        })
    }

    /// The copy of a node, with everything below it updated.
    fn xnode(&self, node: &Node) -> Result<Sequence> {
        let Node::Dom { doc, id } = node else {
            return Ok(Sequence::from(node.clone()));
        };
        let view = self.call.ctx.view(*doc)?;
        let mut content = Vec::new();
        let kind = view.kind(*id);
        let below: Vec<NodeId> = match kind {
            Some(XdmNodeKind::Element) => view
                .attributes(*id)
                .into_iter()
                .chain(view.children(*id))
                .collect(),
            Some(XdmNodeKind::Document) => view.children(*id),
            _ => Vec::new(),
        };
        if !self.has(&self.changed, &Item::Node(node.clone())) {
            content = below
                .into_iter()
                .map(|i| Item::Node(Node::dom(*doc, i)))
                .collect();
        } else {
            for i in below {
                let child = Node::dom(*doc, i);
                let item = Item::Node(child.clone());
                if self.has(&self.selected, &item) {
                    content.extend(self.replace(&child)?);
                } else if self.has(&self.changed, &item) {
                    content.extend(self.xnode(&child)?);
                } else {
                    content.push(item);
                }
            }
        }
        // Inserted text must not join other text with a space.
        let content: Sequence = content.into_iter().collect();
        let name = view.node_name(*id).map(|n| Atomic::QName(n.to_owned()));
        let name = name.map(Sequence::from).unwrap_or_default();
        let value =
            native::text(&view.node_string_value(node).unwrap_or_default());
        match kind {
            Some(XdmNodeKind::Element) => self.element(node, name, content),
            Some(XdmNodeKind::Document) => {
                self.build("document {$c}", node, &[("c", content)])
            }
            Some(XdmNodeKind::Attribute) => self.build(
                "attribute {$n} {$v}",
                node,
                &[("n", name), ("v", value)],
            ),
            Some(XdmNodeKind::Text) => {
                self.build("text {$v}", node, &[("v", value)])
            }
            Some(XdmNodeKind::Comment) => {
                self.build("comment {$v}", node, &[("v", value)])
            }
            _ => {
                let value = view.node_string_value(node).unwrap_or_default();
                self.instruction(node, name, &value)
            }
        }
    }

    /// An element with the namespaces in scope for `like`, except
    /// those that the name replaces.
    fn element(
        &self,
        like: &Node,
        name: Sequence,
        content: Sequence,
    ) -> Result<Sequence> {
        let Some(Item::Atomic(Atomic::QName(q))) = name.first() else {
            return Err(invalid("no name"));
        };
        let prefix = q.as_name().prefix().unwrap_or("").to_string();
        let mut spaces = Vec::new();
        if let Node::Dom { doc, id } = like {
            for n in self.call.ctx.view(*doc)?.namespace_nodes(*id) {
                let p = n.prefix().unwrap_or("");
                if p != prefix && p != "xml" {
                    spaces.push(Item::Node(Node::Namespace(Box::new(n))));
                }
            }
        }
        let all: Sequence = spaces.into_iter().chain(content).collect();
        self.build("element {$n} {$c}", like, &[("n", name), ("c", all)])
    }

    /// The nodes that take the place of a selected one.
    fn replace(&self, node: &Node) -> Result<Vec<Item>> {
        let copy = self.xnode(node)?;
        let c = single_item(&copy)?;
        let mut out = Vec::new();
        let kind = self.kind(c)?;
        if let Some(v) = self.operand("insert-before", c)? {
            self.nodes(&v, kind, &mut out)?;
        }
        if let Some(v) = self.operand("delete", c)? {
            if !v.is_empty() {
                return Err(invalid("'delete' has an operand"));
            }
        } else if let Some(v) = self.operand("replace", c)? {
            self.nodes(&v, kind, &mut out)?;
        } else {
            let value = self.operand("replace-value", c)?;
            let name = self.operand("rename", c)?;
            if value.is_none() && name.is_none() {
                out.push(c.clone());
            } else {
                out.extend(self.change(c, value, name)?);
            }
        }
        if let Some(v) = self.operand("insert-after", c)? {
            self.nodes(&v, kind, &mut out)?;
        }
        Ok(out)
    }

    fn kind(&self, item: &Item) -> Result<Option<XdmNodeKind>> {
        Ok(match item {
            Item::Node(Node::Dom { doc, id }) => {
                self.call.ctx.view(*doc)?.kind(*id)
            }
            _ => None,
        })
    }

    /// The XNodes that an operand contributes in place of a node of
    /// this kind.
    fn nodes(
        &self,
        operand: &Sequence,
        kind: Option<XdmNodeKind>,
        out: &mut Vec<Item>,
    ) -> Result<()> {
        let attribute = Some(XdmNodeKind::Attribute);
        let start = out.len();
        for item in operand.iter() {
            match (item, self.kind(item)?) {
                (
                    Item::Node(Node::Dom { doc, id }),
                    Some(XdmNodeKind::Document),
                ) => {
                    let view = self.call.ctx.view(*doc)?;
                    out.extend(
                        view.children(*id)
                            .into_iter()
                            .map(|i| Item::Node(Node::dom(*doc, i))),
                    );
                }
                (Item::Node(_), Some(_)) => out.push(item.clone()),
                _ => return Err(invalid("an operand that is not a node")),
            }
        }
        for item in &out[start..] {
            if (self.kind(item)? == attribute) != (kind == attribute) {
                return Err(invalid("a node that does not fit here"));
            }
        }
        Ok(())
    }

    /// Gives a constructed node a new value or name.
    fn change(
        &self,
        item: &Item,
        value: Option<Sequence>,
        name: Option<Sequence>,
    ) -> Result<Sequence> {
        let ctx = self.call.ctx;
        let Item::Node(node @ Node::Dom { doc, id }) = item else {
            return Err(invalid("not a node"));
        };
        let value = match value {
            None => None,
            Some(v) => {
                let atoms = ctx.docs.atomize_sequence(&v, ctx.atomization)?;
                let all: Vec<String> =
                    atoms.iter().map(Atomic::to_xpath_string).collect();
                Some(all.join(" "))
            }
        };
        let view = ctx.view(*doc)?;
        let kind = view.kind(*id);
        let name = match name {
            None => view.node_name(*id).map(|n| Atomic::QName(n.to_owned())),
            Some(v) => {
                use XdmNodeKind::*;
                let atoms = ctx.docs.atomize_sequence(&v, ctx.atomization)?;
                let [q @ Atomic::QName(_)] = &atoms[..] else {
                    return Err(Error::new(
                        ErrorCode::Xpty0004,
                        "a new name must be one xs:QName",
                    ));
                };
                if !matches!(
                    kind,
                    Some(Element | Attribute | ProcessingInstruction)
                ) {
                    return Err(invalid("a node without a name"));
                }
                if let (Some(ProcessingInstruction), Atomic::QName(q)) =
                    (kind, q)
                {
                    if !q.as_name().uri().is_empty() {
                        return Err(invalid("a name with a namespace"));
                    }
                }
                Some(q.clone())
            }
        };
        let name = name.map(Sequence::from).unwrap_or_default();
        if kind == Some(XdmNodeKind::Element) {
            let mut content: Vec<Item> = view
                .attributes(*id)
                .into_iter()
                .map(|a| Item::Node(Node::dom(*doc, a)))
                .collect();
            match value {
                Some(s) if s.is_empty() => {}
                Some(s) => content.push(Item::from(Atomic::string(&s))),
                None => content.extend(
                    view.children(*id)
                        .into_iter()
                        .map(|i| Item::Node(Node::dom(*doc, i))),
                ),
            }
            return self.element(node, name, content.into_iter().collect());
        }
        let value = value.unwrap_or_else(|| {
            view.node_string_value(node).unwrap_or_default()
        });
        if kind == Some(XdmNodeKind::ProcessingInstruction) {
            return self.instruction(node, name, &value);
        }
        let vars = [("n", name), ("v", native::text(&value))];
        let text = match kind {
            Some(XdmNodeKind::Attribute) => "attribute {$n} {$v}",
            Some(XdmNodeKind::Text) => "text {$v}",
            _ => "comment {$v}",
        };
        self.build(text, node, &vars)
    }
}

/// How names are written in a path.
struct Names {
    lexical: bool,
    bound: Option<Vec<(String, String)>>,
    indexes: bool,
}

impl Names {
    fn prefix(&self, uri: &str) -> Option<&str> {
        let bound = self.bound.as_ref()?;
        bound.iter().find(|(_, u)| u == uri).map(|(p, _)| &**p)
    }

    fn function(&self, local: &str) -> String {
        if self.lexical {
            return format!("fn:{local}");
        }
        match self.prefix(FN_NS) {
            Some("") => local.into(),
            Some(p) => format!("{p}:{local}"),
            None => format!("Q{{{FN_NS}}}{local}"),
        }
    }

    fn name(&self, n: exi::Name<'_>, element: bool) -> String {
        let (uri, local) = (n.uri(), n.local_name());
        if self.lexical {
            return match n.prefix() {
                Some(p) if !p.is_empty() => format!("{p}:{local}"),
                _ => local.into(),
            };
        }
        if uri.is_empty() {
            let default = self.bound.as_ref().is_some_and(|b| {
                b.iter().all(|(p, u)| !p.is_empty() || u.is_empty())
            });
            return if element && !default {
                format!("Q{{}}{local}")
            } else {
                local.into()
            };
        }
        let bound = self.bound.as_ref().and_then(|b| {
            b.iter().find(|(p, u)| u == uri && (element || !p.is_empty()))
        });
        match bound {
            Some((p, _)) if p.is_empty() => local.into(),
            Some((p, _)) => format!("{p}:{local}"),
            None => format!("Q{{{uri}}}{local}"),
        }
    }
}

pub(super) fn path(c: &Call<'_, '_, '_>) -> Result<Sequence> {
    let o = c.options(
        1,
        &[
            ("origin", "node()?"),
            ("lexical", "xs:boolean?"),
            ("namespaces", "map((xs:NCName | enum('')), xs:anyURI)?"),
            ("indexes", "xs:boolean?"),
        ],
    )?;
    let Some(node) = c.vals[0].first() else { return Ok(Sequence::empty()) };
    let origin = o.item("origin");
    let names = Names {
        lexical: o.boolean("lexical", false),
        indexes: o.boolean("indexes", true),
        bound: match o.item("namespaces") {
            Some(Item::Map(m)) => Some(
                m.entries()
                    .iter()
                    .map(|(k, v)| {
                        let uri = v.first().and_then(Item::as_atomic);
                        (
                            k.to_xpath_string(),
                            uri.map(Atomic::to_xpath_string)
                                .unwrap_or_default(),
                        )
                    })
                    .collect(),
            ),
            _ => None,
        },
    };
    let same = |a: &Item, b: &Item| {
        matches!(a, Item::Node(_)) == matches!(b, Item::Node(_))
            && jnode::compare(a, b, c.ctx).is_ok_and(Ordering::is_eq)
    };
    let mut steps = Vec::new();
    let mut at = node.clone();
    if origin.is_some_and(|o| same(o, &at)) {
        return Err(Error::new(
            ErrorCode::Fopa0001,
            "'origin' is no ancestor of the node",
        ));
    }
    let mut found = false;
    let mut root = false;
    loop {
        if origin.is_some_and(|o| same(o, &at)) {
            found = true;
            break;
        }
        let up = match &at {
            Item::JNode(n) => n.parent().cloned().map(Item::JNode),
            Item::Node(Node::Dom { doc, id }) => {
                let view = c.ctx.view(*doc)?;
                let up = view.parent(*id);
                root = up.is_none()
                    && view.kind(*id) != Some(XdmNodeKind::Document);
                up.map(|p| Item::Node(Node::dom(*doc, p)))
            }
            Item::Node(Node::Namespace(n)) => {
                Some(Item::Node(Node::dom(n.doc_id(), n.parent())))
            }
            _ => None,
        };
        let Some(up) = up else { break };
        steps.push(step(&at, &names, c)?);
        at = up;
    }
    if origin.is_some() && !found {
        return Err(Error::new(
            ErrorCode::Fopa0001,
            "the origin is not an ancestor of the node",
        ));
    }
    steps.reverse();
    let path = steps.join("/");
    Ok(native::text(&if origin.is_some() {
        path
    } else if root {
        let root = format!("{}()", names.function("root"));
        if path.is_empty() { root } else { format!("{root}/{path}") }
    } else {
        format!("/{path}")
    }))
}

fn step(item: &Item, names: &Names, c: &Call<'_, '_, '_>) -> Result<String> {
    let (doc, id) = match item {
        Item::JNode(n) => {
            return Ok(n.key().map(jstep).unwrap_or_default());
        }
        Item::Node(Node::Namespace(n)) => {
            return Ok(match n.prefix().filter(|p| !p.is_empty()) {
                Some(p) => format!("namespace::{p}"),
                None => format!(
                    "namespace::*[{}() = \"\"]",
                    names.function("local-name")
                ),
            });
        }
        Item::Node(Node::Dom { doc, id }) => (*doc, *id),
        _ => return Ok(String::new()),
    };
    let view = c.ctx.view(doc)?;
    let kind = view.kind(id);
    let name = view.node_name(id);
    let text = match (kind, name) {
        (Some(XdmNodeKind::Attribute), Some(n)) => {
            return Ok(format!("@{}", names.name(n, false)));
        }
        (Some(XdmNodeKind::Element), Some(n)) => names.name(n, true),
        (Some(XdmNodeKind::ProcessingInstruction), Some(n)) => {
            format!("processing-instruction({})", n.local_name())
        }
        (Some(XdmNodeKind::Comment), _) => "comment()".into(),
        _ => "text()".into(),
    };
    if !names.indexes {
        return Ok(text);
    }
    let same = |i: &NodeId| {
        view.kind(*i) == kind && view.node_name(*i) == view.node_name(id)
    };
    let before =
        view.preceding_siblings(id).iter().filter(|i| same(i)).count();
    Ok(format!("{text}[{}]", before + 1))
}

/// The step that selects a JNode by its key.
fn jstep(key: &Atomic) -> String {
    match key {
        Atomic::String(s)
        | Atomic::DerivedString(s, _)
        | Atomic::UntypedAtomic(s)
        | Atomic::AnyUri(s) => {
            if crate::xpath::eval::ncname(s) {
                s.to_string()
            } else {
                format!("\"{}\"", s.replace('"', "\"\""))
            }
        }
        Atomic::QName(q) => {
            let q = q.as_name();
            format!("#Q{{{}}}{}", q.uri(), q.local_name())
        }
        Atomic::Boolean(b) => format!("{b}()"),
        a if a.atomic_type().is_numeric() => a.to_xpath_string(),
        a => format!(
            "child::{{xs:{}(\"{}\")}}",
            types::name_of(a),
            a.to_xpath_string()
        ),
    }
}
