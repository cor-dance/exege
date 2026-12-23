// Types of values (F&O 4.0 §19.1).
use super::native::Call;
use super::*;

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
            match TYPES.iter().find(|(n, _)| *n == q.local_name()) {
                Some((n, _)) if q.uri() == XS_NS => describe(n, c),
                _ => Ok(Sequence::empty()),
            }
        }
        ("atomic-type-annotation", Some(Item::Atomic(a))) => {
            describe(name_of(a), c)
        }
        (_, Some(Item::Node(Node::Dom { doc, id }))) => {
            let element =
                c.ctx.view(*doc)?.kind(*id) == Some(XdmNodeKind::Element);
            describe(if element { "untyped" } else { "untypedAtomic" }, c)
        }
        _ => Ok(Sequence::empty()),
    }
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
