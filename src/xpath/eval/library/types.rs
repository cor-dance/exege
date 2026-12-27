// Types of values (F&O 4.0 §19.1).
use super::native::Call;
use super::*;
use crate::xdm::tree::SchemaType;
use alloc::sync::Arc;
use exi::grammar::{
    GrammarSet,
    informed::{SimpleTypeId, TypeContent, TypeId},
};

/// The built-in types and their base types, by the hierarchy of
/// XSD 1.1.
#[rustfmt::skip]
const TYPES: &[(&str, &str)] = &[
    ("anyType", ""), ("untyped", "anyType"),
    ("anySimpleType", "anyType"), ("anyAtomicType", "anySimpleType"),
    ("numeric", "anySimpleType"), ("error", "anySimpleType"),
    ("NMTOKENS", "anySimpleType"), ("IDREFS", "anySimpleType"),
    ("ENTITIES", "anySimpleType"),
    ("untypedAtomic", "anyAtomicType"), ("string", "anyAtomicType"),
    ("boolean", "anyAtomicType"), ("decimal", "anyAtomicType"),
    ("float", "anyAtomicType"), ("double", "anyAtomicType"),
    ("duration", "anyAtomicType"), ("dateTime", "anyAtomicType"),
    ("time", "anyAtomicType"), ("date", "anyAtomicType"),
    ("gYearMonth", "anyAtomicType"), ("gYear", "anyAtomicType"),
    ("gMonthDay", "anyAtomicType"), ("gDay", "anyAtomicType"),
    ("gMonth", "anyAtomicType"), ("hexBinary", "anyAtomicType"),
    ("base64Binary", "anyAtomicType"), ("anyURI", "anyAtomicType"),
    ("QName", "anyAtomicType"), ("NOTATION", "anyAtomicType"),
    ("dateTimeStamp", "dateTime"), ("yearMonthDuration", "duration"),
    ("dayTimeDuration", "duration"), ("normalizedString", "string"),
    ("token", "normalizedString"), ("language", "token"),
    ("NMTOKEN", "token"), ("Name", "token"), ("NCName", "Name"),
    ("ID", "NCName"), ("IDREF", "NCName"), ("ENTITY", "NCName"),
    ("integer", "decimal"), ("nonPositiveInteger", "integer"),
    ("negativeInteger", "nonPositiveInteger"), ("long", "integer"),
    ("int", "long"), ("short", "int"), ("byte", "short"),
    ("nonNegativeInteger", "integer"),
    ("unsignedLong", "nonNegativeInteger"),
    ("unsignedInt", "unsignedLong"), ("unsignedShort", "unsignedInt"),
    ("unsignedByte", "unsignedShort"),
    ("positiveInteger", "nonNegativeInteger"),
];

fn base(name: &str) -> Option<&'static str> {
    TYPES.iter().find(|(n, _)| *n == name).map(|(_, b)| *b)
}

/// The name of the type annotation of an atomic item.
pub(super) fn name_of(a: &Atomic) -> &'static str {
    match a {
        Atomic::DateTime(d)
            if d.kind == DateTimeKind::DateTime && d.tz_minutes.is_some() =>
        {
            "dateTimeStamp"
        }
        a => a.atomic_type().local_name(),
    }
}

pub(super) fn call(name: &str, c: &Call<'_, '_, '_>) -> Result<Sequence> {
    match (name, c.vals[0].first()) {
        ("type-of", _) => type_of(c),
        ("schema-type", Some(Item::Atomic(Atomic::QName(q)))) => {
            let q = q.as_name();
            if q.uri() == FN_NS {
                if let Some(res) = describe_fn(q.local_name(), c)? {
                    return Ok(res);
                }
            }
            match TYPES.iter().find(|(n, _)| *n == q.local_name()) {
                Some((n, _)) if q.uri() == XS_NS => describe(n, c),
                _ => {
                    let schema = c.ctx.static_ctx.schema();
                    match schema
                        .and_then(|s| s.type_id(q.uri(), q.local_name()))
                        .zip(schema)
                    {
                        Some((ty, schema)) => describe_type(schema, ty, c),
                        None => Ok(Sequence::empty()),
                    }
                }
            }
        }
        ("atomic-type-annotation", Some(Item::Atomic(a))) => {
            describe(name_of(a), c)
        }
        (_, Some(Item::Node(Node::Dom { doc, id }))) => {
            let view = c.ctx.view(*doc)?;
            match view.schema_type(*id) {
                Some((schema, SchemaType::Type(ty))) => {
                    return describe_type(schema, ty, c);
                }
                Some((schema, SchemaType::Simple(ty))) => {
                    return describe_simple(schema, ty, c);
                }
                None => {}
            }
            if let Some(t) = view.type_annotation(*id) {
                let q = t.as_name();
                if q.uri() == XS_NS {
                    if let Some((n, _)) =
                        TYPES.iter().find(|(n, _)| *n == q.local_name())
                    {
                        return describe(n, c);
                    }
                }
                if q.uri() == FN_NS {
                    if let Some(res) = describe_fn(q.local_name(), c)? {
                        return Ok(res);
                    }
                }
            }
            let element = view.kind(*id) == Some(XdmNodeKind::Element);
            describe(if element { "untyped" } else { "untypedAtomic" }, c)
        }
        _ => Ok(Sequence::empty()),
    }
}

/// Describes the type of the values of a node, if it is a simple type
/// that a schema defines. Atomizing the node loses this type.
pub(super) fn of_values(
    value: &Sequence,
    c: &Call<'_, '_, '_>,
) -> Result<Option<Sequence>> {
    let (1, Some(Item::Node(Node::Dom { doc, id }))) =
        (value.len(), value.first())
    else {
        return Ok(None);
    };
    let view = c.ctx.view(*doc)?;
    let (Some((schema, _)), Some(TypeContent::Simple(ty))) =
        (view.schema_type(*id), view.type_content(*id))
    else {
        return Ok(None);
    };
    match schema.simple_name(ty) {
        Some(q) if q.as_name().uri() == XS_NS => Ok(None),
        _ => describe_simple(schema, ty, c).map(Some),
    }
}

/// Describes a type that a schema defines.
fn describe_type(
    schema: &Arc<GrammarSet>,
    ty: TypeId,
    c: &Call<'_, '_, '_>,
) -> Result<Sequence> {
    let name = schema.type_name(ty);
    if let Some(q) = name.map(OwnedName::as_name) {
        let row = TYPES.iter().find(|(n, _)| *n == q.local_name());
        match row {
            Some((n, _)) if q.uri() == XS_NS => return describe(n, c),
            _ => {}
        }
        if q.uri() == FN_NS {
            if let Some(res) = describe_fn(q.local_name(), c)? {
                return Ok(res);
            }
        }
    }
    if let Some(simple) = schema.type_simple(ty) {
        return describe_simple(schema, simple, c);
    }
    let empty = Sequence::empty;
    let returns = |v| c.expression("fn() { $v }", &[("v", v)]);
    let base = match schema.type_base(ty) {
        Some(base) => describe_type(schema, base, c)?,
        None => describe("anyType", c)?,
    };
    let content = schema.type_content(ty);
    let variety = match content {
        None => empty(),
        Some(TypeContent::Empty) => native::text("empty"),
        Some(TypeContent::Simple(_)) => native::text("simple"),
        Some(TypeContent::ElementOnly) => native::text("element-only"),
        Some(TypeContent::Mixed) => native::text("mixed"),
    };
    let simple = match content {
        Some(TypeContent::Simple(simple)) => {
            returns(describe_simple(schema, simple, c)?)?
        }
        _ => empty(),
    };
    Ok(Sequence::one(record(
        "schema-type-record",
        [
            ("name", type_name(name)),
            ("is-simple", native::truth(false)),
            ("base-type", returns(base)?),
            ("primitive-type", empty()),
            ("variety", variety),
            ("members", empty()),
            ("simple-content-type", simple),
            ("matches", empty()),
            ("constructor", empty()),
        ],
    )))
}

fn type_name(name: Option<&OwnedName>) -> Sequence {
    name.map_or_else(Sequence::empty, |q| Atomic::QName(q.clone()).into())
}

/// Describes a simple type of a schema.
fn describe_simple(
    schema: &Arc<GrammarSet>,
    ty: SimpleTypeId,
    c: &Call<'_, '_, '_>,
) -> Result<Sequence> {
    let name = schema.simple_name(ty);
    if let Some(q) = name.map(OwnedName::as_name).filter(|q| q.uri() == XS_NS)
    {
        let row = TYPES.iter().find(|(n, _)| *n == q.local_name());
        return describe(row.map_or("anySimpleType", |(n, _)| n), c);
    }
    let empty = Sequence::empty;
    // Each function returns a record made here.
    let returns = |v| c.expression("fn() { $v }", &[("v", v)]);
    let members = schema.simple_union_members(ty);
    let item = schema.simple_list_item(ty);
    let base = match schema.simple_base(ty) {
        Some(base) => describe_simple(schema, base, c)?,
        None => describe("anySimpleType", c)?,
    };
    let field = |name: &str| match base.first() {
        Some(Item::Map(m)) => m.get(&Atomic::string(name)).cloned(),
        _ => None,
    };
    let atomic = item.is_none() && members.is_empty();
    let primitive = field("primitive-type").filter(|_| atomic);
    let variety = match item {
        Some(_) => "list",
        None if atomic => "atomic",
        None => "union",
    };
    let mut inner = Sequence::empty();
    for &m in item.iter().chain(members) {
        inner = inner.concat(describe_simple(schema, m, c)?);
    }
    // The base type of a type for names has no constructor either.
    let constructs = !atomic
        || field("constructor").is_some_and(|f| !f.is_empty());
    Ok(Sequence::one(record(
        "schema-type-record",
        [
            ("name", type_name(name)),
            ("is-simple", native::truth(true)),
            ("base-type", returns(base)?),
            ("primitive-type", primitive.unwrap_or_default()),
            ("variety", native::text(variety)),
            (
                "members",
                if atomic { empty() } else { returns(inner)? },
            ),
            ("simple-content-type", empty()),
            (
                "matches",
                // Values do not carry the name of such a type, so none
                // is known to be an instance of it.
                if atomic {
                    c.expression(
                        "fn($v as xs:anyAtomicType) as xs:boolean \
                            { false() }",
                        &[],
                    )?
                } else {
                    empty()
                },
            ),
            (
                "constructor",
                match name {
                    Some(q) if constructs => {
                        functions::named(q.clone(), 1, c.ctx)
                    }
                    None if constructs => {
                        let cast = Callable::Cast { schema: schema.clone(), ty };
                        Item::Function(XdmFunction::new(None, 1, cast)).into()
                    }
                    _ => empty(),
                },
            ),
        ],
    )))
}

/// Describes the built-in schema types used by `fn:json-to-xml`.
fn describe_fn(
    name: &str,
    c: &Call<'_, '_, '_>,
) -> Result<Option<Sequence>> {
    let (canonical, is_simple, base_expr, prim_expr, variety) = match name {
        "mapType" => (
            "mapType",
            false,
            "fn() { schema-type(#xs:anyType) }",
            None,
            Some("element-only"),
        ),
        "arrayType" => (
            "arrayType",
            false,
            "fn() { schema-type(#xs:anyType) }",
            None,
            Some("element-only"),
        ),
        "stringType" => (
            "stringType",
            true,
            "fn() { schema-type(#xs:string) }",
            Some("fn() { schema-type(#xs:string) }"),
            Some("atomic"),
        ),
        "booleanType" => (
            "booleanType",
            true,
            "fn() { schema-type(#xs:boolean) }",
            Some("fn() { schema-type(#xs:boolean) }"),
            Some("atomic"),
        ),
        "nullType" => (
            "nullType",
            false,
            "fn() { schema-type(#xs:anyType) }",
            None,
            Some("empty"),
        ),
        "finiteNumberType" => (
            "finiteNumberType",
            true,
            "fn() { schema-type(#xs:double) }",
            Some("fn() { schema-type(#xs:double) }"),
            Some("atomic"),
        ),
        "numberType" => (
            "numberType",
            true,
            "fn() { schema-type(#fn:finiteNumberType) }",
            Some("fn() { schema-type(#xs:double) }"),
            Some("atomic"),
        ),
        "analyze-string-result-type" => (
            "analyze-string-result-type",
            false,
            "fn() { schema-type(#xs:anyType) }",
            None,
            Some("element-only"),
        ),
        "match-type" | "group-type" => (
            if name == "match-type" { "match-type" } else { "group-type" },
            false,
            "fn() { schema-type(#xs:anyType) }",
            None,
            Some("mixed"),
        ),
        "lookahead-group-type" => (
            "lookahead-group-type",
            false,
            "fn() { schema-type(#xs:anyType) }",
            None,
            Some("empty"),
        ),
        _ => return Ok(None),
    };
    let q = OwnedName::new(FN_NS, canonical).with_prefix("fn");
    let empty = Sequence::empty;
    Ok(Some(Sequence::one(record(
        "schema-type-record",
        [
            ("name", Atomic::QName(q).into()),
            ("is-simple", native::truth(is_simple)),
            ("base-type", c.expression(base_expr, &[])?),
            (
                "primitive-type",
                match prim_expr {
                    Some(e) => c.expression(e, &[])?,
                    None => empty(),
                },
            ),
            ("variety", variety.map(native::text).unwrap_or_default()),
            ("members", empty()),
            ("simple-content-type", empty()),
            ("matches", empty()),
            ("constructor", empty()),
        ],
    ))))
}

fn describe(name: &'static str, c: &Call<'_, '_, '_>) -> Result<Sequence> {
    let above = base(name).unwrap_or_default();
    let mut chain = vec![name];
    while let Some(b) = base(chain[chain.len() - 1]).filter(|b| !b.is_empty())
    {
        chain.push(b);
    }
    let atomic = chain.contains(&"anyAtomicType");
    let simple = chain.contains(&"anySimpleType");
    let of = |name: &str| -> Result<Sequence> {
        c.expression(&format!("fn() {{ schema-type(#xs:{name}) }}"), &[])
    };
    let member = match name {
        "NMTOKENS" => Some("NMTOKEN"),
        "IDREFS" => Some("IDREF"),
        "ENTITIES" => Some("ENTITY"),
        _ => None,
    };
    let primitive = chain
        .iter()
        .find(|n| base(n) == Some("anyAtomicType"))
        .filter(|_| atomic);
    let variety = match name {
        "anyType" | "untyped" => Some("mixed"),
        "anySimpleType" => None,
        "numeric" | "error" => Some("union"),
        _ if member.is_some() => Some("list"),
        _ => Some("atomic"),
    };
    let empty = Sequence::empty;
    let constructor = simple
        && !matches!(
            name,
            "anySimpleType" | "anyAtomicType" | "QName" | "NOTATION" | "error"
        );
    let matches = atomic || matches!(name, "numeric" | "error");
    let q = OwnedName::new(XS_NS, name).with_prefix("xs");
    Ok(Sequence::one(record(
        "schema-type-record",
        [
            ("name", Atomic::QName(q).into()),
            ("is-simple", native::truth(simple)),
            (
                "base-type",
                if above.is_empty() {
                    c.expression("fn() { () }", &[])?
                } else {
                    of(above)?
                },
            ),
            (
                "primitive-type",
                primitive.map_or_else(|| Ok(empty()), |p| of(p))?,
            ),
            ("variety", variety.map(native::text).unwrap_or_default()),
            (
                "members",
                match (name, member) {
                    ("numeric", _) => c.expression(
                        "fn() { (#xs:double, #xs:float, #xs:decimal) \
                            ! schema-type(.) }",
                        &[],
                    )?,
                    ("error", _) => c.expression("fn() { () }", &[])?,
                    (_, Some(m)) => of(m)?,
                    _ => empty(),
                },
            ),
            ("simple-content-type", empty()),
            (
                "matches",
                if matches {
                    c.expression(
                        &format!(
                            "fn($v as xs:anyAtomicType) as xs:boolean \
                                {{ $v instance of xs:{name} }}"
                        ),
                        &[],
                    )?
                } else {
                    empty()
                },
            ),
            (
                "constructor",
                if constructor {
                    c.expression(&format!("xs:{name}#1"), &[])?
                } else {
                    empty()
                },
            ),
        ],
    )))
}

fn type_of(c: &Call<'_, '_, '_>) -> Result<Sequence> {
    let mut names: Vec<String> = Vec::new();
    let input = &c.vals[0];
    for item in input.iter() {
        let name = match item {
            Item::Atomic(a) => format!("xs:{}", name_of(a)),
            Item::JNode(_) => "jnode()".into(),
            Item::Array(_) => "array(*)".into(),
            Item::Map(m) => match m.label() {
                Some(n) => {
                    let n = n.as_name();
                    format!("Q{{{}}}{}", n.uri(), n.local_name())
                }
                None => "map(*)".into(),
            },
            Item::Function(_) => "fn(*)".into(),
            Item::Node(Node::Namespace(_)) => "namespace-node()".into(),
            Item::Node(Node::Dom { doc, id }) => {
                match c.ctx.view(*doc)?.kind(*id) {
                    Some(XdmNodeKind::Document) => "document-node()",
                    Some(XdmNodeKind::Element) => "element()",
                    Some(XdmNodeKind::Attribute) => "attribute()",
                    Some(XdmNodeKind::Comment) => "comment()",
                    Some(XdmNodeKind::ProcessingInstruction) => {
                        "processing-instruction()"
                    }
                    _ => "text()",
                }
                .into()
            }
        };
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let many = if input.len() > 1 { "+" } else { "" };
    Ok(native::text(&match &names[..] {
        [] => "empty-sequence()".into(),
        [one] => format!("{one}{many}"),
        all => format!("({}){many}", all.join("|")),
    }))
}
