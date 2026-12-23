// fn:deep-equal with the options of F&O 4.0 §2.2.4.
use super::native::Call;
use super::*;

/// What counts when two items are compared.
struct Rules<'a, 'd, 'g, 'c> {
    call: &'a Call<'c, 'd, 'g>,
    collation: collation::Collation,
    items_equal: Option<Item>,
    form: Option<Sequence>,
    strip: bool,
    normalize: bool,
    ordered: bool,
    base_uri: bool,
    comments: bool,
    instructions: bool,
    prefixes: bool,
    namespaces: bool,
    timezones: bool,
    annotations: bool,
    map_order: bool,
    skip_empty: bool,
    unordered: Vec<OwnedName>,
}

pub(super) fn call(c: &Call<'_, '_, '_>) -> Result<Sequence> {
    let map = match c.vals[2].first() {
        Some(Item::Map(m)) => XdmMap::clone(m),
        Some(Item::Atomic(a)) => {
            let mut m = XdmMap::new();
            m.insert(Atomic::string("collation"), a.clone().into());
            m
        }
        _ => XdmMap::new(),
    };
    let o = native::options(
        &map,
        &[
            ("base-uri", "xs:boolean?"),
            ("collation", "xs:string?"),
            ("comments", "xs:boolean?"),
            ("debug", "xs:boolean?"),
            ("id-property", "xs:boolean?"),
            ("idrefs-property", "xs:boolean?"),
            ("ignore-empty-entries", "xs:boolean?"),
            ("in-scope-namespaces", "xs:boolean?"),
            ("items-equal", "(fn(item(), item()) as xs:boolean?)?"),
            ("map-order", "xs:boolean?"),
            ("namespace-prefixes", "xs:boolean?"),
            ("nilled-property", "xs:boolean?"),
            ("normalization-form", "xs:string?"),
            ("ordered", "xs:boolean?"),
            ("processing-instructions", "xs:boolean?"),
            ("timezones", "xs:boolean?"),
            ("type-annotations", "xs:boolean?"),
            ("type-variety", "xs:boolean?"),
            ("typed-values", "xs:boolean?"),
            ("unordered-elements", "xs:QName*"),
            ("whitespace", "xs:string?"),
        ],
        c.ctx,
    )?;
    let space = o.string("whitespace");
    let space = space.as_deref().unwrap_or("preserve");
    if !matches!(space, "preserve" | "strip" | "normalize") {
        return Err(Error::new(
            ErrorCode::Fojs0005,
            format!("unknown whitespace option '{space}'"),
        ));
    }
    let form = o.string("normalization-form").filter(|f| !f.is_empty());
    if form.as_ref().is_some_and(|f| {
        let f = f.trim().to_ascii_uppercase();
        !["NFC", "NFD", "NFKC", "NFKD", "FULLY-NORMALIZED"].contains(&&*f)
    }) {
        return Err(Error::new(
            ErrorCode::Xpty0004,
            "unknown normalization form",
        ));
    }
    let collation = match o.get("collation").filter(|v| !v.is_empty()) {
        Some(v) => collation::resolve_arg(v, c.ctx)?,
        None => collation::Collation::resolve(
            c.ctx.static_ctx.default_collation(),
        )?,
    };
    let rules = Rules {
        call: c,
        collation,
        items_equal: o.item("items-equal").cloned(),
        form: form.map(|f| native::text(&f)),
        strip: space != "preserve",
        normalize: space == "normalize",
        ordered: o.boolean("ordered", true),
        base_uri: o.boolean("base-uri", false),
        comments: o.boolean("comments", false),
        instructions: o.boolean("processing-instructions", false),
        prefixes: o.boolean("namespace-prefixes", false),
        namespaces: o.boolean("in-scope-namespaces", false),
        timezones: o.boolean("timezones", false),
        annotations: o.boolean("type-annotations", false),
        map_order: o.boolean("map-order", false),
        skip_empty: o.boolean("ignore-empty-entries", false),
        unordered: o
            .get("unordered-elements")
            .into_iter()
            .flat_map(Sequence::iter)
            .filter_map(|i| match i {
                Item::Atomic(Atomic::QName(q)) => Some(q.clone()),
                _ => None,
            })
            .collect(),
    };
    let (a, b) = (&c.vals[0], &c.vals[1]);
    if rules.ordered {
        return rules.sequences(a, b).map(native::truth);
    }
    if a.len() != b.len() {
        return Ok(native::truth(false));
    }
    // Each item of one is paired with an item of the other.
    let mut left: Vec<&Item> = b.iter().collect();
    for x in a.iter() {
        let mut found = None;
        for (i, y) in left.iter().enumerate() {
            if rules.items(x, y)? {
                found = Some(i);
                break;
            }
        }
        let Some(i) = found else { return Ok(native::truth(false)) };
        left.remove(i);
    }
    Ok(native::truth(true))
}

/// A child of a node, with adjacent text in one piece.
enum Child {
    Text(String, Item),
    Node(Node),
}

impl Rules<'_, '_, '_, '_> {
    fn strings(&self, a: &str, b: &str) -> Result<bool> {
        let ready = |s: &str| -> Result<String> {
            let mut s = if self.normalize {
                s.split_ascii_whitespace().collect::<Vec<_>>().join(" ")
            } else {
                s.to_string()
            };
            if let Some(form) = &self.form {
                let name = OwnedName::new(FN_NS, "normalize-unicode");
                let args = [native::text(&s), form.clone()];
                let call = self.call;
                let v = eval_engine_call(&name, &args, call.ctx, call.host)?;
                s = single_atomic(&v, call.ctx)?.to_xpath_string();
            }
            Ok(s)
        };
        if !self.normalize && self.form.is_none() {
            return Ok(self.collation.compare(a, b).is_eq());
        }
        Ok(self.collation.compare(&ready(a)?, &ready(b)?).is_eq())
    }

    fn sequences(&self, a: &Sequence, b: &Sequence) -> Result<bool> {
        if a.len() != b.len() {
            return Ok(false);
        }
        for (x, y) in a.iter().zip(b.iter()) {
            if !self.items(x, y)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// What the caller's function says, if anything.
    fn chosen(&self, a: &Item, b: &Item) -> Result<Option<bool>> {
        let Some(f) = &self.items_equal else { return Ok(None) };
        let args = [Sequence::one(a.clone()), Sequence::one(b.clone())];
        let v = eval_call_item(f, &args, self.call.ctx, self.call.host)?;
        Ok(match v.first() {
            None => None,
            Some(Item::Atomic(Atomic::Boolean(b))) => Some(*b),
            Some(_) => {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    "items-equal must return a boolean",
                ));
            }
        })
    }

    fn items(&self, a: &Item, b: &Item) -> Result<bool> {
        if let Some(answer) = self.chosen(a, b)? {
            return Ok(answer);
        }
        match (a, b) {
            (Item::Atomic(x), Item::Atomic(y)) => self.atoms(x, y),
            (Item::Map(x), Item::Map(y)) => self.maps(x, y),
            (Item::Array(x), Item::Array(y)) => {
                if x.len() != y.len() {
                    return Ok(false);
                }
                for (m, n) in x.members().iter().zip(y.members()) {
                    if !self.sequences(m, n)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            (Item::JNode(x), Item::JNode(y)) => {
                self.sequences(x.value(), y.value())
            }
            (Item::Node(x), Item::Node(y)) => {
                let keep = |n: &Node| match n {
                    Node::Dom { doc, id } => preserves(self.call, *doc, *id),
                    _ => Ok(false),
                };
                let kept = self.strip && keep(x)?;
                let kept = (kept, self.strip && keep(y)?);
                self.nodes(x, y, kept)
            }
            (Item::Function(_), Item::Function(_)) => {
                functions::equivalent(a, b, &|x, y| self.sequences(x, y))
            }
            _ => Ok(false),
        }
    }

    fn atoms(&self, a: &Atomic, b: &Atomic) -> Result<bool> {
        use Atomic::*;
        if self.annotations && types::name_of(a) != types::name_of(b) {
            return Ok(false);
        }
        match (a, b) {
            (
                UntypedAtomic(x) | String(x) | DerivedString(x, _) | AnyUri(x),
                UntypedAtomic(y) | String(y) | DerivedString(y, _) | AnyUri(y),
            ) => self.strings(x, y),
            (QName(x), QName(y))
                if self.prefixes
                    && x.as_name().prefix() != y.as_name().prefix() =>
            {
                Ok(false)
            }
            (DateTime(x), DateTime(y))
                if self.timezones && x.tz_minutes != y.tz_minutes =>
            {
                Ok(false)
            }
            _ => {
                Ok(total_order(a, b, &self.collation)
                    .is_ok_and(Ordering::is_eq))
            }
        }
    }

    fn maps(&self, a: &XdmMap, b: &XdmMap) -> Result<bool> {
        let entries = |m: &XdmMap| -> Vec<(Atomic, Sequence)> {
            m.entries()
                .iter()
                .filter(|(_, v)| !self.skip_empty || !v.is_empty())
                .cloned()
                .collect()
        };
        let (x, y) = (entries(a), entries(b));
        if x.len() != y.len() {
            return Ok(false);
        }
        for (i, (key, value)) in x.iter().enumerate() {
            if self.map_order && !key.same_key(&y[i].0) {
                return Ok(false);
            }
            match b.get(key) {
                Some(other) if self.sequences(value, other)? => {}
                _ => return Ok(false),
            }
        }
        Ok(true)
    }

    fn nodes(&self, a: &Node, b: &Node, kept: (bool, bool)) -> Result<bool> {
        let (Node::Dom { doc: d1, id: i1 }, Node::Dom { doc: d2, id: i2 }) =
            (a, b)
        else {
            return Ok(
                matches!((a, b), (Node::Namespace(x), Node::Namespace(y))
                if x.prefix() == y.prefix() && x.uri() == y.uri()),
            );
        };
        let ctx = self.call.ctx;
        let (v1, v2) = (ctx.view(*d1)?, ctx.view(*d2)?);
        let kind = v1.kind(*i1);
        if kind != v2.kind(*i2) || v1.node_name(*i1) != v2.node_name(*i2) {
            return Ok(false);
        }
        let prefix = |v: &TreeView<'_, '_>, i| {
            v.node_name(i).map(|n| n.prefix().map(ToString::to_string))
        };
        if self.prefixes && prefix(&v1, *i1) != prefix(&v2, *i2) {
            return Ok(false);
        }
        if self.base_uri && uri::base_uri(&v1, *i1) != uri::base_uri(&v2, *i2)
        {
            return Ok(false);
        }
        let element = kind == Some(XdmNodeKind::Element);
        if !element && kind != Some(XdmNodeKind::Document) {
            return self.strings(
                &v1.node_string_value(a).unwrap_or_default(),
                &v2.node_string_value(b).unwrap_or_default(),
            );
        }
        if element {
            if self.namespaces {
                let names = |v: &TreeView<'_, '_>, i| {
                    let mut all: Vec<(String, String)> = v
                        .namespace_nodes(i)
                        .iter()
                        .map(|n| {
                            let p = n.prefix().unwrap_or_default();
                            (p.into(), n.uri().into())
                        })
                        .collect();
                    all.sort();
                    all
                };
                if names(&v1, *i1) != names(&v2, *i2) {
                    return Ok(false);
                }
            }
            let (x, y) = (v1.attributes(*i1), v2.attributes(*i2));
            if x.len() != y.len() {
                return Ok(false);
            }
            for i in x {
                let name = v1.node_name(i);
                let Some(j) = y.iter().find(|j| v2.node_name(**j) == name)
                else {
                    return Ok(false);
                };
                let (p, q) = (Node::dom(*d1, i), Node::dom(*d2, *j));
                let answer =
                    self.chosen(&p.clone().into(), &q.clone().into())?;
                let same = match answer {
                    Some(answer) => answer,
                    None => self.nodes(&p, &q, kept)?,
                };
                if !same {
                    return Ok(false);
                }
            }
        }
        let kept = if element && self.strip {
            (space(&v1, *i1, kept.0), space(&v2, *i2, kept.1))
        } else {
            kept
        };
        let x = self.children(&v1, *d1, *i1, kept.0);
        let y = self.children(&v2, *d2, *i2, kept.1);
        if x.len() != y.len() {
            return Ok(false);
        }
        let loose = element
            && self
                .unordered
                .iter()
                .any(|n| v1.node_name(*i1) == Some(n.as_name()));
        if !loose {
            for (p, q) in x.iter().zip(&y) {
                if !self.child(p, q, kept)? {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        let mut left: Vec<&Child> = y.iter().collect();
        for p in &x {
            let mut at = None;
            for (i, q) in left.iter().enumerate() {
                if self.child(p, q, kept)? {
                    at = Some(i);
                    break;
                }
            }
            match at {
                Some(i) => left.remove(i),
                None => return Ok(false),
            };
        }
        Ok(true)
    }

    fn child(&self, a: &Child, b: &Child, kept: (bool, bool)) -> Result<bool> {
        if self.items_equal.is_some() {
            let item = |c: &Child| match c {
                Child::Text(_, i) => i.clone(),
                Child::Node(n) => n.clone().into(),
            };
            if let Some(answer) = self.chosen(&item(a), &item(b))? {
                return Ok(answer);
            }
        }
        match (a, b) {
            (Child::Text(x, _), Child::Text(y, _)) => self.strings(x, y),
            (Child::Node(x), Child::Node(y)) => self.nodes(x, y, kept),
            _ => Ok(false),
        }
    }

    fn children(
        &self,
        view: &TreeView<'_, '_>,
        doc: DocId,
        id: NodeId,
        kept: bool,
    ) -> Vec<Child> {
        let mut out: Vec<Child> = Vec::new();
        for i in view.children(id) {
            let node = Node::dom(doc, i);
            match view.kind(i) {
                Some(XdmNodeKind::Comment) if !self.comments => {}
                Some(XdmNodeKind::ProcessingInstruction)
                    if !self.instructions => {}
                Some(XdmNodeKind::Text) => {
                    let s = view.node_string_value(&node).unwrap_or_default();
                    if let Some(Child::Text(t, _)) = out.last_mut() {
                        t.push_str(&s);
                    } else {
                        out.push(Child::Text(s, node.into()));
                    }
                }
                _ => out.push(Child::Node(node)),
            }
        }
        let blank =
            |s: &str| s.trim_matches([' ', '\t', '\r', '\n']).is_empty();
        out.retain(|c| {
            !matches!(c, Child::Text(s, _)
                if s.is_empty() || (self.strip && !kept && blank(s)))
        });
        out
    }
}

/// Whether `xml:space` keeps white space in the content of an element,
/// given whether it does around the element.
pub(super) fn space(view: &TreeView<'_, '_>, id: NodeId, outer: bool) -> bool {
    const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
    for a in view.attributes(id) {
        if view
            .node_name(a)
            .is_some_and(|n| n.uri() == XML_NS && n.local_name() == "space")
        {
            return view.string_value(a) == "preserve";
        }
    }
    outer
}

fn preserves(c: &Call<'_, '_, '_>, doc: DocId, id: NodeId) -> Result<bool> {
    let view = c.ctx.view(doc)?;
    let mut up = view.ancestors(id);
    if view.parent(id).is_some_and(|p| up.first() == Some(&p)) {
        up.reverse();
    }
    Ok(up.into_iter().fold(false, |outer, i| space(&view, i, outer)))
}
