// XPath §2.5.6. Function arguments are contravariant, results
// covariant.
use super::*;
use Occurrence::*;

fn allows_empty(t: &SequenceType) -> bool {
    matches!(
        t,
        SequenceType::Empty
            | SequenceType::Items { occurrence: ZeroOrOne | ZeroOrMore, .. }
    )
}

pub(super) fn atomic_subtype(a: &str, b: &str) -> bool {
    if a == b || b == "anyAtomicType" {
        return true;
    }
    let parent = match a {
        "integer" => "decimal",
        "long" | "nonNegativeInteger" | "nonPositiveInteger" => "integer",
        "int" => "long",
        "short" => "int",
        "byte" => "short",
        "unsignedLong" | "positiveInteger" => "nonNegativeInteger",
        "unsignedInt" => "unsignedLong",
        "unsignedShort" => "unsignedInt",
        "unsignedByte" => "unsignedShort",
        "negativeInteger" => "nonPositiveInteger",
        "decimal" | "float" | "double" => "numeric",
        "ID" | "IDREF" | "ENTITY" => "NCName",
        "NCName" => "Name",
        "language" | "Name" | "NMTOKEN" => "token",
        "token" => "normalizedString",
        "normalizedString" => "string",
        "dayTimeDuration" | "yearMonthDuration" => "duration",
        "dateTimeStamp" => "dateTime",
        _ => return false,
    };
    atomic_subtype(parent, b)
}

fn subtype(a: &SequenceType, b: &SequenceType) -> bool {
    let SequenceType::Items { item: x, occurrence: p } = a else {
        return allows_empty(b);
    };
    let SequenceType::Items { item: y, occurrence: q } = b else {
        return false;
    };
    if !(p == q || *q == ZeroOrMore || *p == One) {
        return false;
    }
    item_subtype(x, y)
}

pub(crate) fn item_subtype(x: &ItemType, y: &ItemType) -> bool {
    use ItemType::*;
    match (x, y) {
        (Choice(xs), _) => xs.iter().all(|x| item_subtype(x, y)),
        (_, Choice(ys)) => ys.iter().any(|y| item_subtype(x, y)),
        (Enum(a), Enum(b)) => a.iter().all(|a| b.contains(a)),
        (Enum(_), Atomic(b)) => atomic_subtype("string", b.local()),
        (_, AnyItem) => true,
        (Atomic(a), Atomic(b)) => atomic_subtype(a.local(), b.local()),
        (Node(_), Node(NodeTest::AnyNode)) => true,
        (Map { .. } | Record { .. }, AnyMap) | (Array(_), AnyArray) => true,
        (
            Map { .. }
            | Record { .. }
            | AnyMap
            | Array(_)
            | AnyArray
            | Function { .. },
            AnyFunction,
        ) => true,
        (Map { key: k, value: v }, Map { key: l, value: w }) => {
            item_subtype(k, l) && subtype(v, w)
        }
        (Array(a), Array(b)) => subtype(a, b),
        (Function { params: a, ret: r }, Function { params: b, ret: s }) => {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|(actual, wanted)| subtype(wanted, actual))
                && subtype(r, s)
        }
        (Map { value, .. }, Function { params, ret }) => {
            map_param(params) && allows_empty(ret) && subtype(value, ret)
        }
        (AnyMap, Function { params, ret }) => {
            map_param(params) && subtype(&any(), ret)
        }
        _ => x == y,
    }
}

fn map_param(params: &[SequenceType]) -> bool {
    matches!(
        params,
        [SequenceType::Items { item: ItemType::Atomic(_), occurrence: One }]
    )
}

fn any() -> SequenceType {
    SequenceType::Items { item: ItemType::AnyItem, occurrence: ZeroOrMore }
}

fn atomic(local: &str, occurrence: Occurrence) -> SequenceType {
    SequenceType::Items {
        item: ItemType::Atomic(QNameRef::Braced {
            uri: XS_NS.into(),
            local: local.into(),
        }),
        occurrence,
    }
}

fn named_signature(local: &str) -> Option<(SequenceType, SequenceType)> {
    let node = SequenceType::Items {
        item: ItemType::Node(NodeTest::AnyNode),
        occurrence: ZeroOrOne,
    };
    Some(match local {
        "name" | "local-name" => (node, atomic("string", One)),
        "namespace-uri" => (node, atomic("anyURI", One)),
        "abs" | "floor" | "ceiling" | "round" | "round-half-to-even" => {
            (atomic("numeric", ZeroOrOne), atomic("numeric", ZeroOrOne))
        }
        "upper-case" | "lower-case" | "normalize-space" => {
            (atomic("string", ZeroOrOne), atomic("string", One))
        }
        "string-length" => {
            (atomic("string", ZeroOrOne), atomic("integer", One))
        }
        "count" => (any(), atomic("integer", One)),
        "empty" | "exists" | "boolean" | "not" => {
            (any(), atomic("boolean", One))
        }
        _ => return None,
    })
}

pub(super) fn matches(
    it: &Item,
    params: &[SequenceType],
    ret: &SequenceType,
    ctx: &DynamicContext<'_, '_>,
) -> Result<bool> {
    if item_function_arity(it).ok() != Some(params.len()) {
        return Ok(false);
    }
    match it {
        Item::Map(m) => {
            if !map_param(params) || !allows_empty(ret) {
                return Ok(false);
            }
            for (_, v) in m.entries() {
                if !matches_sequence_type(v, ret, ctx)? {
                    return Ok(false);
                }
            }
        }
        Item::Array(a) => {
            if !subtype(&params[0], &atomic("integer", One)) {
                return Ok(false);
            }
            for v in a.members() {
                if !matches_sequence_type(v, ret, ctx)? {
                    return Ok(false);
                }
            }
        }
        #[cfg(feature = "xquery")]
        Item::Function(f)
            if f.downcast_ref::<crate::xquery::program::DeclaredFunction>(
            )
            .is_some() =>
        {
            let f: &crate::xquery::program::DeclaredFunction =
                f.downcast_ref().unwrap();
            let default = any();
            let (actual, r) = f.signature();
            return Ok(actual.iter().zip(params).all(|((_, a), b)| {
                subtype(b, a.as_ref().unwrap_or(&default))
            }) && subtype(r.unwrap_or(&default), ret));
        }
        Item::Function(f) => match f.downcast_ref::<Callable>() {
            Some(Callable::Coerced { params: actual, ret: r, .. }) => {
                return Ok(actual
                    .iter()
                    .zip(params)
                    .all(|(a, b)| subtype(b, a))
                    && subtype(r, ret));
            }
            Some(Callable::Inline { params: actual, ret: r, .. }) => {
                let default = any();
                return Ok(actual.iter().zip(params).all(|((_, a), b)| {
                    subtype(b, a.as_ref().unwrap_or(&default))
                }) && subtype(r.as_ref().unwrap_or(&default), ret));
            }
            Some(Callable::Named { name, .. })
                if params.len() == 1 && name.as_name().uri() == FN_NS =>
            {
                if let Some((input, output)) =
                    named_signature(name.as_name().local_name())
                {
                    return Ok(
                        subtype(&params[0], &input) && subtype(&output, ret)
                    );
                }
            }
            _ => {}
        },
        _ => return Ok(false),
    }
    Ok(true)
}
