// Conversion of elements to maps and back (F&O 4.0 §14.6).
//
// A layout says how the content of an element is represented. It comes
// from the conversion plan, from the type that a schema gave the
// element (§14.6.6), from the plan's fallback, or from the element
// itself. `exi` does not say which attributes and children a type has,
// so the element itself decides where the type would by those.
use alloc::collections::BTreeSet;

use exi::grammar::{
    GrammarSet,
    informed::{SimpleTypeId, TypeContent},
};

use super::native::Call;
use super::*;

const XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Layout {
    Empty,
    EmptyPlus,
    Simple,
    SimplePlus,
    List,
    ListPlus,
    Record,
    Sequence,
    Mixed,
    Xml,
    Error,
    DeepSkip,
}

const LAYOUTS: [(&str, Layout); 12] = [
    ("empty", Layout::Empty),
    ("empty-plus", Layout::EmptyPlus),
    ("simple", Layout::Simple),
    ("simple-plus", Layout::SimplePlus),
    ("list", Layout::List),
    ("list-plus", Layout::ListPlus),
    ("record", Layout::Record),
    ("sequence", Layout::Sequence),
    ("mixed", Layout::Mixed),
    ("xml", Layout::Xml),
    ("error", Layout::Error),
    ("deep-skip", Layout::DeepSkip),
];

/// The entry of a plan for an element name.
#[derive(Clone, Debug)]
struct Entry {
    layout: Layout,
    child: Option<String>,
    ty: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Format {
    Default,
    Lexical,
    Local,
    EqName,
}

struct Rules<'a, 'd, 'g, 'c> {
    call: &'a Call<'c, 'd, 'g>,
    elements: BTreeMap<String, Entry>,
    attributes: BTreeMap<String, Option<String>>,
    marker: String,
    content_key: String,
    format: Format,
    escape: bool,
    liberal: bool,
}

pub(super) fn call(name: &str, c: &Call<'_, '_, '_>) -> Result<Sequence> {
    if name == "element-to-map-plan" {
        return plan(c);
    }
    let r = rules(c)?;
    match (name, c.vals[0].first()) {
        ("element-to-map", Some(Item::Node(Node::Dom { doc, id }))) => {
            let view = c.ctx.view(*doc)?;
            let root = if view.kind(*id) == Some(XdmNodeKind::Document) {
                let mut found = elements(&view, *id).into_iter();
                match (found.next(), found.next()) {
                    (Some(root), None) => root,
                    _ => {
                        return Err(Error::new(
                            ErrorCode::Xpty0004,
                            "expected a well-formed document",
                        ));
                    }
                }
            } else {
                *id
            };
            let Some(value) = r.value(*doc, &view, root)? else {
                return Ok(Sequence::empty());
            };
            let key = r.element_key(&view, root, None);
            Ok(single(&key, value))
        }
        ("map-to-element", Some(Item::Map(map))) => r.build(map),
        _ => Ok(Sequence::empty()),
    }
}

fn rules<'a, 'd, 'g, 'c>(
    c: &'a Call<'c, 'd, 'g>,
) -> Result<Rules<'a, 'd, 'g, 'c>> {
    let bad = |m: String| Error::new(ErrorCode::Xpty0004, m);
    let o = c.options(
        1,
        &[
            (
                "plan",
                "map(xs:string, (fn:element-conversion-plan-record \
                    | fn:attribute-conversion-plan-record))?",
            ),
            ("attribute-marker", "xs:string?"),
            ("content-key", "xs:string?"),
            ("name-format", "xs:string?"),
            ("escape-names", "xs:boolean?"),
            ("liberal", "xs:boolean?"),
        ],
    )?;
    let format = match o.string("name-format").as_deref() {
        None | Some("default") => Format::Default,
        Some("lexical") => Format::Lexical,
        Some("local") => Format::Local,
        Some("eqname") => Format::EqName,
        Some(f) => return Err(bad(format!("unknown name-format '{f}'"))),
    };
    let mut elements = BTreeMap::new();
    let mut attributes = BTreeMap::new();
    let empty = XdmMap::new();
    let plan = match o.item("plan") {
        Some(Item::Map(m)) => &**m,
        _ => &empty,
    };
    for (key, value) in plan.entries() {
        let key = key.to_xpath_string();
        let Some(Item::Map(record)) = value.first() else { continue };
        let field = |name: &str| {
            let v = record.get(&Atomic::string(name))?;
            Some(v.first()?.as_atomic()?.to_xpath_string())
        };
        let name = key.strip_prefix('@').unwrap_or(&key);
        if key != "*" && !is_plan_name(name) {
            continue;
        }
        let layout = field("layout");
        let fits = |m: &str| bad(format!("plan entry '{key}' {m}"));
        if key.starts_with('@') {
            if layout.is_some()
                || record.contains_key(&Atomic::string("child"))
            {
                return Err(fits("is for an attribute"));
            }
            attributes.insert(plain(name), field("type"));
            continue;
        }
        let layout = LAYOUTS
            .iter()
            .find(|(n, _)| Some(*n) == layout.as_deref())
            .ok_or_else(|| fits("has no layout"))?
            .1;
        let child = field("child");
        let list = matches!(layout, Layout::List | Layout::ListPlus);
        if child.is_some() != list {
            return Err(fits("must name a child only for a list"));
        }
        if child.as_deref().is_some_and(|c| !is_plan_name(c)) {
            return Err(fits("has an invalid child"));
        }
        let ty = field("type");
        if ty.is_some()
            && !matches!(layout, Layout::Simple | Layout::SimplePlus)
        {
            return Err(fits("must have simple content for a type"));
        }
        if ty.as_deref() == Some("skip") {
            return Err(fits("cannot be skipped"));
        }
        let child = child.map(|c| plain(&c));
        let key = if key == "*" { key } else { plain(&key) };
        elements.insert(key, Entry { layout, child, ty });
    }
    Ok(Rules {
        call: c,
        elements,
        attributes,
        marker: o.string("attribute-marker").unwrap_or_else(|| "@".into()),
        content_key: o
            .string("content-key")
            .unwrap_or_else(|| "#content".into()),
        format,
        escape: o.boolean("escape-names", false),
        liberal: o.boolean("liberal", false),
    })
}

/// `Q{}name` is another way to write `name`.
fn plain(name: &str) -> String {
    name.strip_prefix("Q{}").unwrap_or(name).into()
}

/// Splits `Q{uri}local`.
fn split(name: &str) -> (Option<&str>, &str) {
    match name.strip_prefix("Q{").and_then(|n| n.split_once('}')) {
        Some((uri, local)) => (Some(uri), local),
        None => (None, name),
    }
}

fn is_plan_name(name: &str) -> bool {
    let (uri, local) = split(name);
    uri.is_none_or(|u| !u.contains('{')) && ncname(local)
}

fn expanded(name: exi::Name<'_>) -> String {
    if name.uri().is_empty() {
        name.local_name().into()
    } else {
        format!("Q{{{}}}{}", name.uri(), name.local_name())
    }
}

fn single(key: &str, value: Sequence) -> Sequence {
    let mut map = XdmMap::new();
    map.insert(Atomic::string(key), value);
    Sequence::one(Item::from(map))
}

fn array(members: Vec<Sequence>) -> Sequence {
    Sequence::one(Item::from(XdmArray::from_members(members)))
}

fn is_blank(s: &str) -> bool {
    s.chars().all(strings::is_space)
}

/// Whether every string can be cast to this type.
fn castable(values: &[&str], ty: &str, ctx: &DynamicContext<'_, '_>) -> bool {
    values.iter().all(|s| cast::convert(Atomic::untyped(s), ty, ctx).is_ok())
}

/// The type that a set of strings has (§14.6.3).
fn infer(values: &[&str], ctx: &DynamicContext<'_, '_>) -> &'static str {
    let finite = |s: &&str| {
        cast::convert(Atomic::untyped(s), "double", ctx)
            .and_then(|a| a.to_f64())
            .is_ok_and(f64::is_finite)
            && !s.contains("INF")
    };
    let zeros = |s: &&str| {
        let s = s.trim_matches(strings::is_space);
        let s = s.trim_start_matches(['+', '-']);
        s.len() > 1 && s.starts_with('0')
    };
    if values.iter().all(finite) {
        return if castable(values, "integer", ctx) {
            if values.iter().any(zeros) { "string" } else { "integer" }
        } else if castable(values, "decimal", ctx) {
            "decimal"
        } else {
            "double"
        };
    }
    if castable(values, "boolean", ctx) { "boolean" } else { "string" }
}

/// Whether validation gave a node a type that says something.
fn is_typed(view: &TreeView<'_, '_>, id: NodeId) -> bool {
    match view.type_annotation(id).map(OwnedName::as_name) {
        Some(n) if n.uri() == XS_NS => !matches!(
            n.local_name(),
            "untyped" | "untypedAtomic" | "anyType" | "anySimpleType"
        ),
        Some(_) => true,
        None => view.schema_type(id).is_some(),
    }
}

/// Whether the typed value of a node is a list.
fn is_list(view: &TreeView<'_, '_>, id: NodeId) -> bool {
    fn list(s: &GrammarSet, ty: SimpleTypeId) -> bool {
        core::iter::successors(Some(ty), |t| s.simple_base(*t))
            .take(32)
            .any(|t| s.simple_list_item(t).is_some())
    }
    let name = view.type_annotation(id).map(OwnedName::as_name);
    name.is_some_and(|n| {
        n.uri() == XS_NS
            && matches!(n.local_name(), "NMTOKENS" | "IDREFS" | "ENTITIES")
    }) || match (view.schema(), view.type_content(id)) {
        (Some(s), Some(TypeContent::Simple(ty))) => list(s, ty),
        _ => false,
    }
}

/// The layout for the type of an element (§14.6.6).
fn typed_layout(
    view: &TreeView<'_, '_>,
    id: NodeId,
) -> (Layout, Option<String>) {
    let bare = attributes(view, id).is_empty();
    let pick = |plain, plus| if bare { plain } else { plus };
    let layout = match view.type_content(id) {
        Some(TypeContent::Empty) => pick(Layout::Empty, Layout::EmptyPlus),
        Some(TypeContent::Mixed) => Layout::Mixed,
        Some(TypeContent::ElementOnly) if elements(view, id).is_empty() => {
            Layout::Record
        }
        Some(TypeContent::ElementOnly) => return choose(&[(view, id)]),
        // Without the schema, only a simple type is known by its name.
        _ => pick(Layout::Simple, Layout::SimplePlus),
    };
    (layout, None)
}

/// What stands for the content of an element with `xsi:nil`.
fn null() -> Sequence {
    Atomic::QName(OwnedName::new(FN_NS, "null")).into()
}

fn elements(view: &TreeView<'_, '_>, id: NodeId) -> Vec<NodeId> {
    let element = |i: &NodeId| view.kind(*i) == Some(XdmNodeKind::Element);
    view.children(id).into_iter().filter(element).collect()
}

/// Whether text other than white space, or any text, is a child.
fn has_text(view: &TreeView<'_, '_>, id: NodeId, any: bool) -> bool {
    view.children(id).into_iter().any(|i| {
        view.kind(i) == Some(XdmNodeKind::Text)
            && (any || !is_blank(&view.string_value(i)))
    })
}

/// Attributes that count, which are not for schema processors.
fn attributes(view: &TreeView<'_, '_>, id: NodeId) -> Vec<NodeId> {
    let counts =
        |i: &NodeId| view.node_name(*i).is_some_and(|n| n.uri() != XSI);
    view.attributes(id).into_iter().filter(counts).collect()
}

/// The plan entry for a set of elements with one name (§14.6.2).
fn choose(set: &[(&TreeView<'_, '_>, NodeId)]) -> (Layout, Option<String>) {
    let bare = set.iter().all(|(v, i)| attributes(v, *i).is_empty());
    let pick = |plain, plus| if bare { plain } else { plus };
    if set.iter().all(|(v, i)| elements(v, *i).is_empty()) {
        return if set.iter().any(|(v, i)| has_text(v, *i, true)) {
            (pick(Layout::Simple, Layout::SimplePlus), None)
        } else {
            (pick(Layout::Empty, Layout::EmptyPlus), None)
        };
    }
    if set.iter().any(|(v, i)| has_text(v, *i, false)) {
        return (Layout::Mixed, None);
    }
    let mut first = None;
    let (mut same, mut several, mut unique) = (true, false, true);
    for (view, id) in set {
        let mut names = BTreeSet::new();
        let children = elements(view, *id);
        several |= children.len() > 1;
        for i in children {
            let Some(name) = view.node_name(i).map(expanded) else { continue };
            same &= *first.get_or_insert_with(|| name.clone()) == name;
            unique &= names.insert(name);
        }
    }
    if same && several {
        (pick(Layout::List, Layout::ListPlus), first)
    } else if unique {
        (Layout::Record, None)
    } else {
        (Layout::Sequence, None)
    }
}

fn plan(c: &Call<'_, '_, '_>) -> Result<Sequence> {
    let mut views = Vec::new();
    for item in c.vals[0].iter() {
        if let Item::Node(Node::Dom { doc, id }) = item {
            views.push((c.ctx.view(*doc)?, *id));
        }
    }
    type Set<'a, 'b> = Vec<(&'a TreeView<'b, 'b>, NodeId)>;
    let mut order: Vec<String> = Vec::new();
    let mut sets: BTreeMap<String, Set<'_, '_>> = BTreeMap::new();
    let mut texts: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for (view, top) in &views {
        for id in core::iter::once(*top).chain(view.descendants(*top)) {
            let Some(XdmNodeKind::Element) = view.kind(id) else { continue };
            // A node may be below another in the input.
            let node = Node::dom(view.doc_id(), id);
            if !seen.insert(node.as_dom()) {
                continue;
            }
            let Some(name) = view.node_name(id).map(expanded) else {
                continue;
            };
            let set = sets.entry(name.clone()).or_insert_with(|| {
                order.push(name);
                Vec::new()
            });
            let mut nil = false;
            for a in view.attributes(id) {
                let Some(name) = view.node_name(a) else { continue };
                let value = view.string_value(a);
                if name.uri() == XSI {
                    nil |= name.local_name() == "nil"
                        && matches!(value.trim(), "true" | "1");
                    continue;
                }
                let key = format!("@{}", expanded(name));
                if !texts.contains_key(&key) {
                    order.push(key.clone());
                }
                texts.entry(key).or_default().push(value);
            }
            if !nil {
                set.push((view, id));
            }
        }
    }
    let mut out = XdmMap::new();
    for key in order {
        let ty = |values: &[String]| {
            let values: Vec<&str> = values.iter().map(|s| &**s).collect();
            native::text(infer(&values, c.ctx))
        };
        let record = if let Some(values) = texts.get(&key) {
            record("attribute-conversion-plan-record", [("type", ty(values))])
        } else {
            let set = &sets[&key];
            let (layout, child) = if set.is_empty() {
                (Layout::Mixed, None)
            } else {
                choose(set)
            };
            let simple = matches!(layout, Layout::Simple | Layout::SimplePlus);
            let values: Vec<String> =
                set.iter().map(|(v, i)| v.string_value(*i)).collect();
            let layout = LAYOUTS.iter().find(|(_, l)| *l == layout);
            let child = child.map(|c| native::text(&c)).unwrap_or_default();
            record(
                "element-conversion-plan-record",
                [
                    ("layout", native::text(layout.map_or("", |(n, _)| n))),
                    ("child", child),
                    (
                        "type",
                        if simple { ty(&values) } else { Sequence::empty() },
                    ),
                ],
            )
        };
        out.insert(Atomic::string(&key), Sequence::one(record));
    }
    Ok(Sequence::one(Item::from(out)))
}

/// Entries in order. Values with the same key become an array.
#[derive(Default)]
struct Entries(Vec<(String, Vec<Sequence>)>);

impl Entries {
    fn add(&mut self, key: String, value: Sequence) {
        match self.0.iter_mut().find(|(k, _)| *k == key) {
            Some((_, values)) => values.push(value),
            None => self.0.push((key, vec![value])),
        }
    }

    fn map(self) -> Sequence {
        let mut map = XdmMap::new();
        for (key, mut values) in self.0 {
            let value = match values.len() {
                1 => values.remove(0),
                _ => array(values),
            };
            map.insert(Atomic::string(&key), value);
        }
        Sequence::one(Item::from(map))
    }
}

impl<'g> Rules<'_, '_, 'g, '_> {
    /// The value for an element, or nothing if the plan skips it.
    fn value(
        &self,
        doc: crate::xdm::DocId,
        view: &TreeView<'_, '_>,
        id: NodeId,
    ) -> Result<Option<Sequence>> {
        let fail = |m: String| Error::new(ErrorCode::Fojs0008, m);
        let name = view.node_name(id).map(expanded).unwrap_or_default();
        let entry = self.elements.get(&name);
        let fallback = self.elements.get("*");
        let own = |(layout, child)| Entry { layout, child, ty: None };
        let chosen = match (entry, fallback) {
            (Some(e), _) => e.clone(),
            _ if is_typed(view, id) => own(typed_layout(view, id)),
            (_, Some(e)) => e.clone(),
            _ => own(choose(&[(view, id)])),
        };
        let mut tries = vec![chosen];
        if entry.is_some() {
            tries.extend(fallback.cloned());
        }
        for e in &tries {
            match e.layout {
                Layout::DeepSkip => return Ok(None),
                Layout::Error => {
                    return Err(fail(format!("the plan rejects '{name}'")));
                }
                _ => {}
            }
            if let Some(value) = self.lay_out(e, doc, view, id)? {
                return Ok(Some(value));
            }
        }
        Err(fail(format!("the layout does not fit element '{name}'")))
    }

    /// The value in this layout, or nothing if the element does not
    /// fit it.
    fn lay_out(
        &self,
        e: &Entry,
        doc: crate::xdm::DocId,
        view: &TreeView<'_, '_>,
        id: NodeId,
    ) -> Result<Option<Sequence>> {
        let children = elements(view, id);
        let blank = !has_text(view, id, false);
        let name_of = |i: NodeId| view.node_name(i).map(expanded);
        let nil = view.is_nilled(id);
        let fits = match e.layout {
            Layout::Empty | Layout::EmptyPlus => children.is_empty() && blank,
            Layout::Simple | Layout::SimplePlus => children.is_empty(),
            Layout::List | Layout::ListPlus => {
                blank && children.iter().all(|i| name_of(*i) == e.child)
            }
            Layout::Record | Layout::Sequence => blank,
            _ => true,
        };
        if !fits {
            return Ok(None);
        }
        let key = |i| self.element_key(view, i, Some(id));
        let mut entries = Entries::default();
        // A name that a child has too brings back the usual marker.
        let mut attrs = self.attributes(view, id, &self.marker)?;
        let clash = |a: &(String, Sequence)| {
            !matches!(
                e.layout,
                Layout::List | Layout::Sequence | Layout::Mixed
            ) && children.iter().any(|i| key(*i) == a.0)
        };
        if attrs.iter().any(clash) {
            attrs = self.attributes(view, id, "@")?;
        }
        Ok(Some(match e.layout {
            Layout::Empty | Layout::Simple | Layout::List if nil => null(),
            Layout::Empty => native::text(""),
            Layout::Simple => self.content(view, id, e.ty.as_deref())?,
            Layout::EmptyPlus | Layout::SimplePlus | Layout::Record => {
                for (k, v) in attrs {
                    entries.add(k, v);
                }
                if nil {
                    self.add_content(&mut entries, null());
                } else if e.layout == Layout::SimplePlus {
                    let value = self.content(view, id, e.ty.as_deref())?;
                    self.add_content(&mut entries, value);
                }
                for i in &children {
                    if let Some(value) = self.value(doc, view, *i)? {
                        entries.add(key(*i), value);
                    }
                }
                entries.map()
            }
            Layout::List | Layout::ListPlus => {
                let mut members = Vec::new();
                for i in &children {
                    members.extend(self.value(doc, view, *i)?);
                }
                if e.layout == Layout::List {
                    return Ok(Some(array(members)));
                }
                for (k, v) in attrs {
                    entries.add(k, v);
                }
                if nil {
                    self.add_content(&mut entries, null());
                } else if let Some(first) = children.first() {
                    entries.add(key(*first), array(members));
                } else if let Some(child) = &e.child {
                    let key = self.child_key(child, view, id);
                    entries.add(key, array(members));
                }
                entries.map()
            }
            Layout::Sequence | Layout::Mixed => {
                let mut members: Vec<Sequence> =
                    attrs.into_iter().map(|(k, v)| single(&k, v)).collect();
                if nil {
                    members.push(single(&self.content_key, null()));
                }
                for i in view.children(id) {
                    let text = view.string_value(i);
                    match view.kind(i) {
                        Some(XdmNodeKind::Element) => {
                            if let Some(value) = self.value(doc, view, i)? {
                                members.push(single(&key(i), value));
                            }
                        }
                        Some(XdmNodeKind::Text) => {
                            if e.layout == Layout::Mixed {
                                members.push(Atomic::untyped(&text).into());
                            }
                        }
                        Some(XdmNodeKind::Comment) => members
                            .push(single("#comment", native::text(&text))),
                        _ => {
                            let mut map = XdmMap::new();
                            let target = view.node_name(i);
                            let target = target.map_or("", |n| n.local_name());
                            let target = cast::convert(
                                Atomic::string(target),
                                "NCName",
                                self.call.ctx,
                            )?;
                            map.insert(
                                Atomic::string("#target"),
                                target.into(),
                            );
                            map.insert(
                                Atomic::string("#data"),
                                native::text(&text),
                            );
                            members.push(single(
                                "#processing-instruction",
                                Sequence::one(Item::from(map)),
                            ));
                        }
                    }
                }
                array(members)
            }
            _ => native::text(&self.serialize(Node::dom(doc, id))?),
        }))
    }

    fn serialize(&self, node: Node) -> Result<String> {
        let mut options = XdmMap::new();
        options.insert(Atomic::string("method"), native::text("xml"));
        options.insert(
            Atomic::string("omit-xml-declaration"),
            native::truth(true),
        );
        let args = [Sequence::from(node), Sequence::one(Item::from(options))];
        let c = self.call;
        let name = OwnedName::new(FN_NS, "serialize");
        let v = eval_engine_call(&name, &args, c.ctx, c.host)?;
        Ok(single_atomic(&v, c.ctx)?.to_xpath_string())
    }

    /// Adds the content of an element beside its attributes.
    fn add_content(&self, entries: &mut Entries, value: Sequence) {
        let mut key = self.content_key.clone();
        while entries.0.iter().any(|(k, _)| *k == key) {
            key.insert(0, '#');
        }
        entries.add(key, value);
    }

    /// Simple content in the type of the plan, in the type that a
    /// schema gave it, or in the type that it has the form of
    /// (§14.6.9).
    fn content(
        &self,
        view: &TreeView<'_, '_>,
        id: NodeId,
        ty: Option<&str>,
    ) -> Result<Sequence> {
        let text = &*view.string_value(id);
        let typed = is_typed(view, id);
        let mut value = Atomic::untyped(text);
        if typed {
            // Content of elements only has no typed value.
            let mut values = view
                .atomize(id, AtomizationMode::Untyped)
                .unwrap_or_else(|_| vec![value.clone()]);
            if is_list(view, id) {
                let members = values.into_iter().map(Sequence::from);
                return Ok(array(members.collect()));
            }
            if values.len() != 1 {
                return Ok(values.into_iter().map(Item::from).collect());
            }
            value = values.remove(0);
        }
        let ty = match ty {
            _ if is_blank(text) => "string",
            Some(ty) => ty,
            None if typed => "string",
            None => infer(&[text], self.call.ctx),
        };
        if ty == "string" {
            return Ok(value.into());
        }
        match cast::convert(value.clone(), ty, self.call.ctx) {
            Ok(a) => Ok(a.into()),
            Err(_) if self.liberal => Ok(value.into()),
            Err(_) => Err(Error::new(
                ErrorCode::Fojs0010,
                format!("'{text}' is no {ty}"),
            )),
        }
    }

    fn attributes(
        &self,
        view: &TreeView<'_, '_>,
        id: NodeId,
        marker: &str,
    ) -> Result<Vec<(String, Sequence)>> {
        let mut out = Vec::new();
        for i in attributes(view, id) {
            let Some(name) = view.node_name(i) else { continue };
            let ty = self.attributes.get(&expanded(name));
            let ty = ty.and_then(Option::as_deref);
            if ty == Some("skip") {
                continue;
            }
            let local = self.decode(name.local_name());
            let key = match (name.uri(), self.format) {
                ("", _) | (_, Format::Local) if name.uri() != XML_NS => local,
                (XML_NS, _) => format!("xml:{local}"),
                (_, Format::Lexical) => lexical(name, &local),
                (uri, _) => format!("Q{{{uri}}}{local}"),
            };
            let value = self.content(view, i, ty)?;
            out.push((format!("{marker}{key}"), value));
        }
        Ok(out)
    }

    /// The key for an element. The top one has no parent here.
    fn element_key(
        &self,
        view: &TreeView<'_, '_>,
        id: NodeId,
        parent: Option<NodeId>,
    ) -> String {
        let Some(name) = view.node_name(id) else { return String::new() };
        let uri = name.uri();
        let local = self.decode(name.local_name());
        let above = parent.and_then(|p| view.node_name(p));
        let above = above.map_or("", |n| n.uri());
        match self.format {
            Format::Local => local,
            Format::Lexical => lexical(name, &local),
            Format::EqName if uri.is_empty() => local,
            Format::Default if uri == above => local,
            _ => format!("Q{{{uri}}}{local}"),
        }
    }

    /// The key for children that the plan names but that are missing.
    fn child_key(
        &self,
        child: &str,
        view: &TreeView<'_, '_>,
        parent: NodeId,
    ) -> String {
        let (uri, local) = split(child);
        let uri = uri.unwrap_or("");
        let above = view.node_name(parent).map_or("", |n| n.uri());
        let local = self.decode(local);
        match self.format {
            Format::Local | Format::Lexical => local,
            Format::EqName if uri.is_empty() => local,
            Format::Default if uri == above => local,
            _ => format!("Q{{{uri}}}{local}"),
        }
    }

    fn decode(&self, name: &str) -> String {
        if !self.escape {
            return name.into();
        }
        if name == "_x_" {
            return String::new();
        }
        let mut out = String::new();
        let mut rest = name;
        while let Some(c) = rest.chars().next() {
            let escaped = rest.strip_prefix("_x").and_then(|r| {
                let (hex, after) = r.split_once('_')?;
                let digits = hex.bytes().all(|b| b.is_ascii_hexdigit());
                (digits && matches!(hex.len(), 4 | 6)).then_some(())?;
                let c = u32::from_str_radix(hex, 16).ok()?;
                let c = char::from_u32(c).filter(|c| {
                    !matches!(c, '\0' | '\u{fffe}' | '\u{ffff}')
                })?;
                Some((c, after))
            });
            match escaped {
                Some((c, after)) => {
                    out.push(c);
                    rest = after;
                }
                None => {
                    out.push(c);
                    rest = &rest[c.len_utf8()..];
                }
            }
        }
        if encode(&out) == name { out } else { name.into() }
    }
}

fn lexical(name: exi::Name<'_>, local: &str) -> String {
    match name.prefix().filter(|p| !p.is_empty()) {
        Some(p) => format!("{p}:{local}"),
        None => local.into(),
    }
}

/// Writes characters that a name cannot have as `_xHHHH_`.
fn encode(name: &str) -> String {
    if name.is_empty() {
        return "_x_".into();
    }
    let mut out = String::new();
    let mut chars = name.chars().peekable();
    let mut first = true;
    while let Some(c) = chars.next() {
        let allowed = if first {
            crate::xpath::lexer::is_ncname_start(c)
        } else {
            crate::xpath::lexer::is_ncname_char(c)
        };
        first = false;
        if allowed && !(c == '_' && chars.peek() == Some(&'x')) {
            out.push(c);
        } else if (c as u32) > 0xffff {
            out += &format!("_x{:06X}_", c as u32);
        } else {
            out += &format!("_x{:04X}_", c as u32);
        }
    }
    out
}

fn no_element(m: impl Into<String>) -> Error {
    Error::new(ErrorCode::Fojs0009, m.into())
}

/// What a key of a map stands for.
#[derive(Debug, PartialEq)]
enum Role {
    Content,
    Comment,
    Instruction,
    Attribute(String),
    Element(String),
}

/// A decoded name.
#[derive(Clone, Debug, PartialEq)]
struct Name {
    prefix: String,
    uri: String,
    local: String,
}

impl Name {
    fn expanded(&self) -> String {
        if self.uri.is_empty() {
            self.local.clone()
        } else {
            format!("Q{{{}}}{}", self.uri, self.local)
        }
    }
}

/// The parts of an element while its content is read.
#[derive(Default)]
struct Parts {
    attributes: Vec<(Name, String)>,
    content: String,
}

impl Parts {
    fn attribute(&mut self, name: Name, value: String) -> Result<()> {
        let same = |(n, _): &(Name, String)| {
            n.uri == name.uri && n.local == name.local
        };
        if self.attributes.iter().any(same) {
            return Err(no_element("two attributes have the same name"));
        }
        self.attributes.push((name, value));
        Ok(())
    }

    fn nil(&mut self) -> Result<()> {
        let name = Name {
            prefix: "xsi".into(),
            uri: XSI.into(),
            local: "nil".into(),
        };
        self.attribute(name, "true".into())
    }
}

/// Writes text for an XML parser. Characters that XML does not have
/// become U+FFFD.
fn escape(text: &str, attribute: bool, out: &mut String) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attribute => out.push_str("&quot;"),
            '\t' | '\n' if attribute => {
                *out += &format!("&#{};", c as u32);
            }
            '\r' => out.push_str("&#13;"),
            c => out.push(valid(c)),
        }
    }
}

fn valid(c: char) -> char {
    if matches!(c, '\t' | '\n' | '\r' | ' '..='\u{fffd}' | '\u{10000}'..) {
        c
    } else {
        '\u{fffd}'
    }
}

impl<'g> Rules<'_, '_, 'g, '_> {
    fn build(&self, map: &XdmMap) -> Result<Sequence> {
        let (1, Some((key, value))) = (map.len(), map.entries().next()) else {
            return Err(no_element("the map needs one entry"));
        };
        let name = self.name(&key.to_xpath_string(), Some(""))?;
        let mut xml = String::new();
        self.write(&name, value, "", &mut xml)?;
        self.parsed(&xml)
    }

    #[cfg(feature = "xml")]
    fn parsed(&self, xml: &str) -> Result<Sequence> {
        let ctx = self.call.ctx;
        let mut doc = nodefn::parse(xml, ctx, false)
            .map_err(|e| no_element(e.to_string()))?;
        let Some(root) = doc.root() else { return Ok(Sequence::empty()) };
        doc.unlink(root);
        let base = ctx.static_ctx.base_uri();
        let id = ctx.docs.store_created(doc, false, base);
        Ok(Node::dom(id, root).into())
    }

    #[cfg(not(feature = "xml"))]
    fn parsed(&self, _: &str) -> Result<Sequence> {
        Err(no_element("no XML parser in this build"))
    }

    fn role(&self, map: &XdmMap, key: &str, member: bool) -> Role {
        let content = |k: &str| {
            k.strip_suffix(&*self.content_key)
                .is_some_and(|p| p.bytes().all(|b| b == b'#'))
        };
        let keys: Vec<String> =
            map.entries().iter().map(|(k, _)| k.to_xpath_string()).collect();
        let longest = if member {
            keys.iter().find(|k| **k == self.content_key)
        } else {
            keys.iter().filter(|k| content(k)).max_by_key(|k| k.len())
        };
        if longest.is_some_and(|k| k == key) {
            return Role::Content;
        }
        match key {
            "#comment" if member => return Role::Comment,
            "#processing-instruction" if member => return Role::Instruction,
            _ => {}
        }
        let at = |k: &String| k.starts_with('@') && Some(k) != longest;
        let marker = if !self.marker.starts_with('@') && keys.iter().any(at) {
            "@"
        } else {
            &*self.marker
        };
        match key.strip_prefix(marker) {
            Some(name) => Role::Attribute(name.into()),
            None => Role::Element(key.into()),
        }
    }

    /// Decodes a key. `above` is the namespace of the parent element,
    /// or nothing for an attribute.
    fn name(&self, key: &str, above: Option<&str>) -> Result<Name> {
        let bad = || no_element(format!("'{key}' is no name"));
        let (uri, rest) = split(key);
        let encoded = |s: &str| {
            if self.escape { encode(s) } else { s.to_string() }
        };
        let mut name = Name {
            prefix: String::new(),
            uri: String::new(),
            local: String::new(),
        };
        if let Some(uri) = uri {
            if uri.contains('{') {
                return Err(bad());
            }
            name.uri = uri.into();
            name.local = encoded(rest);
        } else if let Some((p, local)) =
            key.split_once(':').filter(|(p, _)| {
                !self.escape || *p == "xml" || self.format == Format::Lexical
            })
        {
            let uri = self.call.ctx.static_ctx.namespace_uri(p);
            name.uri = uri.ok_or_else(bad)?.into();
            name.prefix = p.into();
            name.local = encoded(local);
        } else {
            name.local = encoded(key);
            if self.format == Format::Default {
                name.uri = above.unwrap_or("").into();
            }
        }
        if name.uri == XML_NS {
            name.prefix = "xml".into();
        }
        if !ncname(&name.local)
            || name.uri == "http://www.w3.org/2000/xmlns/"
            || above.is_none() && name.local == "xmlns" && name.uri.is_empty()
        {
            return Err(bad());
        }
        Ok(name)
    }

    /// The layouts that a value may have, in the order to try them.
    fn candidates(&self, name: &Name) -> Vec<Entry> {
        let known = [name.expanded(), "*".into()]
            .iter()
            .filter_map(|n| self.elements.get(n))
            .filter(|e| !matches!(e.layout, Layout::Error | Layout::DeepSkip))
            .cloned()
            .collect::<Vec<_>>();
        if !known.is_empty() {
            return known;
        }
        [Layout::Simple, Layout::SimplePlus, Layout::Record, Layout::Mixed]
            .into_iter()
            .map(|layout| Entry { layout, child: None, ty: None })
            .collect()
    }

    fn matching(&self, name: &Name, value: &Item) -> Option<Entry> {
        self.candidates(name)
            .into_iter()
            .find(|e| is_null(value) || self.fits(e, name, value))
    }

    fn fits(&self, e: &Entry, name: &Name, value: &Item) -> bool {
        let text = |i: &Item| {
            matches!(
                i,
                Item::Atomic(
                    Atomic::String(_)
                        | Atomic::DerivedString(..)
                        | Atomic::UntypedAtomic(_)
                )
            )
        };
        let is_child = |key: &str, child: &Option<String>| {
            self.name(key, Some(&name.uri))
                .is_ok_and(|n| Some(n.expanded()) == *child)
        };
        match (e.layout, value) {
            (Layout::Empty, i) => {
                text(i)
                    && i.as_atomic()
                        .is_some_and(|a| a.to_xpath_string().is_empty())
            }
            (Layout::Simple, i) => matches!(i, Item::Atomic(_)),
            (Layout::Xml, i) => text(i),
            (
                Layout::Record
                | Layout::EmptyPlus
                | Layout::SimplePlus
                | Layout::ListPlus,
                Item::Map(map),
            ) => {
                let mut content = false;
                let mut children = 0;
                let ok = map.entries().iter().all(|(k, v)| {
                    let k = k.to_xpath_string();
                    match self.role(map, &k, false) {
                        Role::Content => {
                            content = true;
                            e.layout == Layout::SimplePlus
                                || v.first().is_some_and(is_null)
                        }
                        Role::Element(k) => {
                            children += 1;
                            e.layout != Layout::ListPlus
                                || is_child(&k, &e.child)
                                    && matches!(
                                        v.first(),
                                        Some(Item::Array(_))
                                    )
                        }
                        _ => true,
                    }
                });
                ok && match e.layout {
                    Layout::Record => true,
                    Layout::EmptyPlus => children == 0,
                    Layout::SimplePlus => content && children == 0,
                    _ => children <= 1,
                }
            }
            (Layout::List, Item::Array(a)) => {
                let Some(child) = e.child.as_deref().map(from_plan) else {
                    return false;
                };
                a.members().iter().all(|m| {
                    item(m).is_ok_and(|m| self.matching(&child, &m).is_some())
                })
            }
            (Layout::Mixed | Layout::Sequence, Item::Array(a)) => {
                a.members().iter().all(|m| match item(m) {
                    Ok(Item::Map(m)) => m.len() == 1,
                    Ok(i) => e.layout == Layout::Mixed && text(&i),
                    Err(_) => false,
                })
            }
            _ => false,
        }
    }

    /// Writes an element as XML. `default` is the default namespace.
    fn write(
        &self,
        name: &Name,
        value: &Sequence,
        default: &str,
        out: &mut String,
    ) -> Result<()> {
        let value = item(value)?;
        let entry = self.matching(name, &value).ok_or_else(|| {
            no_element(format!("no layout fits the value of '{}'", name.local))
        })?;
        if entry.layout == Layout::Xml && !is_null(&value) {
            return self.insert_xml(&value, default, out);
        }
        // Without a prefix the name uses the default namespace.
        let bare = name.prefix.is_empty();
        let inner = if bare { &*name.uri } else { default };
        let mut parts = Parts::default();
        if is_null(&value) {
            parts.nil()?;
        } else {
            self.content_of(&entry, name, &value, inner, &mut parts)?;
        }
        let mut spaces: Vec<(String, String)> = Vec::new();
        if bare && name.uri != default {
            spaces.push((String::new(), name.uri.clone()));
        } else if !bare && name.prefix != "xml" {
            spaces.push((name.prefix.clone(), name.uri.clone()));
        }
        let mut tag = String::new();
        for (n, v) in &parts.attributes {
            tag.push(' ');
            if n.uri == XML_NS {
                tag.push_str("xml:");
            } else if !n.uri.is_empty() {
                tag += &prefix_for(&n.prefix, &n.uri, &mut spaces);
                tag.push(':');
            }
            tag += &n.local;
            tag.push_str("=\"");
            escape(v, true, &mut tag);
            tag.push('"');
        }
        let full = if bare {
            name.local.clone()
        } else {
            format!("{}:{}", name.prefix, name.local)
        };
        out.push('<');
        *out += &full;
        for (p, uri) in &spaces {
            out.push_str(if p.is_empty() { " xmlns" } else { " xmlns:" });
            *out += p;
            out.push_str("=\"");
            escape(uri, true, out);
            out.push('"');
        }
        *out += &tag;
        out.push('>');
        *out += &parts.content;
        *out += &format!("</{full}>");
        Ok(())
    }

    fn content_of(
        &self,
        e: &Entry,
        name: &Name,
        value: &Item,
        default: &str,
        parts: &mut Parts,
    ) -> Result<()> {
        match value {
            Item::Array(a) if e.layout == Layout::List => {
                let child = from_plan(e.child.as_deref().unwrap_or(""));
                for m in a.members() {
                    self.write(&child, m, default, &mut parts.content)?;
                }
            }
            Item::Array(a) => {
                self.mixed(name, a.members(), default, parts)?;
            }
            Item::Map(map) => {
                for (key, v) in map.entries() {
                    match self.role(map, &key.to_xpath_string(), false) {
                        Role::Content => {
                            if v.first().is_some_and(is_null) {
                                parts.nil()?;
                            } else {
                                escape(&text(v)?, false, &mut parts.content);
                            }
                        }
                        Role::Attribute(k) => {
                            parts.attribute(self.name(&k, None)?, text(v)?)?;
                        }
                        Role::Element(k) => {
                            let child = self.name(&k, Some(&name.uri))?;
                            let each = self.repeated(e, &child, v);
                            let one = [v.clone()];
                            for v in each.unwrap_or(&one) {
                                self.write(
                                    &child,
                                    v,
                                    default,
                                    &mut parts.content,
                                )?;
                            }
                        }
                        _ => {}
                    }
                }
            }
            i => {
                let v = Sequence::one(i.clone());
                escape(&text(&v)?, false, &mut parts.content);
            }
        }
        Ok(())
    }

    /// The values of repeated children, if an array holds them.
    fn repeated<'v>(
        &self,
        e: &Entry,
        child: &Name,
        value: &'v Sequence,
    ) -> Option<&'v [Sequence]> {
        let Some(Item::Array(a)) = value.first() else { return None };
        let members = a.members();
        let each = e.layout == Layout::ListPlus
            || !members.is_empty()
                && members.iter().all(|m| {
                    item(m).is_ok_and(|m| self.matching(child, &m).is_some())
                });
        each.then_some(members)
    }

    fn mixed(
        &self,
        name: &Name,
        members: &[Sequence],
        default: &str,
        parts: &mut Parts,
    ) -> Result<()> {
        let mut started = false;
        let mut after_text = false;
        for m in members {
            let m = item(m)?;
            let Item::Map(map) = &m else {
                if after_text {
                    return Err(no_element("two strings are adjacent"));
                }
                let v = Sequence::one(m);
                escape(&text(&v)?, false, &mut parts.content);
                (started, after_text) = (true, true);
                continue;
            };
            after_text = false;
            let (1, Some((key, v))) = (map.len(), map.entries().next()) else {
                return Err(no_element("a member needs one entry"));
            };
            let role = self.role(map, &key.to_xpath_string(), true);
            let early = matches!(role, Role::Attribute(_) | Role::Content);
            if early && started {
                return Err(no_element("an attribute follows content"));
            }
            started |= !matches!(role, Role::Attribute(_));
            match role {
                Role::Attribute(k) => {
                    parts.attribute(self.name(&k, None)?, text(v)?)?;
                }
                Role::Content if v.first().is_some_and(is_null) => {
                    parts.nil()?;
                }
                Role::Content => {
                    return Err(no_element("text within an array"));
                }
                Role::Comment => {
                    let s: String = text(v)?.chars().map(valid).collect();
                    if s.contains("--") || s.ends_with('-') {
                        return Err(no_element("an invalid comment"));
                    }
                    parts.content += &format!("<!--{s}-->");
                }
                Role::Instruction => {
                    parts.content += &instruction(v)?;
                }
                Role::Element(k) => {
                    let child = self.name(&k, Some(&name.uri))?;
                    self.write(&child, v, default, &mut parts.content)?;
                }
            }
        }
        Ok(())
    }

    #[cfg(feature = "xml")]
    fn insert_xml(
        &self,
        value: &Item,
        default: &str,
        out: &mut String,
    ) -> Result<()> {
        let ctx = self.call.ctx;
        let xml = text(&Sequence::one(value.clone()))?;
        let doc = nodefn::parse(&xml, ctx, false)
            .map_err(|e| no_element(e.to_string()))?;
        let view = TreeView::new(&doc);
        let children = view.children(doc.document_node());
        let [root] = children[..] else {
            return Err(no_element("more than an element"));
        };
        let has_default = view
            .namespace_nodes(root)
            .iter()
            .any(|n| n.prefix().is_none_or(str::is_empty));
        let id = ctx.docs.add_created(doc);
        let xml = self.serialize(Node::dom(id, root))?;
        let end = xml.find([' ', '>', '/', '\n', '\t']).unwrap_or(xml.len());
        *out += &xml[..end];
        if !has_default && !default.is_empty() {
            out.push_str(" xmlns=\"\"");
        }
        *out += &xml[end..];
        Ok(())
    }

    #[cfg(not(feature = "xml"))]
    fn insert_xml(&self, _: &Item, _: &str, _: &mut String) -> Result<()> {
        Err(no_element("no XML parser in this build"))
    }
}

/// A prefix for a namespace, declared in `spaces` if it is new.
fn prefix_for(
    wanted: &str,
    uri: &str,
    spaces: &mut Vec<(String, String)>,
) -> String {
    let known = spaces.iter().find(|(p, u)| !p.is_empty() && u == uri);
    if let Some((p, _)) = known {
        return p.clone();
    }
    let free = |p: &str| !p.is_empty() && spaces.iter().all(|(q, _)| q != p);
    let prefix = if free(wanted) {
        wanted.to_string()
    } else {
        (0..).map(|n| format!("ns{n}")).find(|p| free(p)).unwrap_or_default()
    };
    spaces.push((prefix.clone(), uri.into()));
    prefix
}

fn from_plan(name: &str) -> Name {
    let (uri, local) = split(name);
    Name {
        prefix: String::new(),
        uri: uri.unwrap_or("").into(),
        local: local.into(),
    }
}

fn instruction(value: &Sequence) -> Result<String> {
    let bad = || no_element("an invalid processing instruction");
    let Some(Item::Map(map)) = value.first() else { return Err(bad()) };
    let field = |name: &str| match map.get(&Atomic::string(name)) {
        Some(v) => text(v),
        None => Err(bad()),
    };
    let (target, data) = (field("#target")?, field("#data")?);
    let data: String = data.chars().map(valid).collect();
    if map.len() != 2
        || !ncname(&target)
        || target.eq_ignore_ascii_case("xml")
        || data.contains("?>")
    {
        return Err(bad());
    }
    let gap = if data.is_empty() { "" } else { " " };
    Ok(format!("<?{target}{gap}{data}?>"))
}

/// The one item of a value. No item counts as an empty string.
fn item(value: &Sequence) -> Result<Item> {
    match value.len() {
        0 => Ok(Item::from(Atomic::string(""))),
        1 => Ok(value.iter().next().cloned().unwrap()),
        _ => Err(no_element("a value has several items")),
    }
}

fn text(value: &Sequence) -> Result<String> {
    match item(value)? {
        Item::Atomic(a) if !is_null(&Item::from(a.clone())) => {
            Ok(a.to_xpath_string())
        }
        _ => Err(no_element("expected an atomic item")),
    }
}

/// Whether an item is `#fn:null`.
fn is_null(item: &Item) -> bool {
    matches!(item, Item::Atomic(Atomic::QName(q))
        if q.as_name().uri() == FN_NS && q.as_name().local_name() == "null")
}
