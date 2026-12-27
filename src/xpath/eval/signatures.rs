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

/// Whether a parameter type fits the one of a function type. XPath 4.0
/// wants the same type (§3.3.2.6).
fn fits(
    wanted: &SequenceType,
    actual: &SequenceType,
    ctx: &DynamicContext<'_, '_>,
) -> bool {
    let sc = Some(&ctx.static_ctx);
    subtype_ctx(wanted, actual, sc)
        && (ctx.static_ctx.xpath31 || subtype_ctx(actual, wanted, sc))
}

fn is_xs_q(q: &QNameRef) -> bool {
    match q {
        QNameRef::Braced { uri, .. } => uri.as_ref() == XS_NS,
        QNameRef::Prefixed { prefix: Some(p), .. } => p.as_ref() == "xs",
        _ => false,
    }
}

pub(crate) fn subtype(a: &SequenceType, b: &SequenceType) -> bool {
    subtype_ctx(a, b, None)
}

fn subtype_ctx(
    a: &SequenceType,
    b: &SequenceType,
    sc: Option<&StaticContext>,
) -> bool {
    let SequenceType::Items { item: x, occurrence: p } = a else {
        return allows_empty(b);
    };
    let SequenceType::Items { item: y, occurrence: q } = b else {
        return false;
    };
    if !(p == q || *q == ZeroOrMore || *p == One) {
        return false;
    }
    item_subtype_ctx(x, y, sc)
}

fn type_name_subtype(
    a: &QNameRef,
    b: &QNameRef,
    schema: Option<&exi::grammar::GrammarSet>,
) -> bool {
    if a == b {
        return true;
    }
    let (au, al) = (q_owned_uri(a), a.local());
    let (bu, bl) = (q_owned_uri(b), b.local());
    if bu == XS_NS && matches!(bl, "anyType" | "anySimpleType") {
        return true;
    }
    if au == XS_NS && bu == XS_NS && atomic_subtype(al, bl) {
        return true;
    }
    schema.is_some_and(|s| s.derives_from(au, al, bu, bl))
}

fn q_owned_uri(q: &QNameRef) -> &str {
    match q {
        QNameRef::Braced { uri, .. } => uri.as_ref(),
        QNameRef::Prefixed { prefix: Some(p), .. } if p.as_ref() == "xs" => {
            XS_NS
        }
        QNameRef::Prefixed { prefix: None, .. } => "",
        _ => "",
    }
}

fn item_subtype_ctx(
    x: &ItemType,
    y: &ItemType,
    sc: Option<&StaticContext>,
) -> bool {
    use ItemType::*;
    let schema = sc.and_then(|s| s.schema.as_deref());
    match (x, y) {
        (Choice(xs), _) => xs.iter().all(|x| item_subtype_ctx(x, y, sc)),
        (Node(NodeTest::Choice(xs)), _) => {
            xs.iter().all(|x| item_subtype_ctx(&Node(x.clone()), y, sc))
        }
        (Node(NodeTest::Document(Some(inner))), Choice(_))
            if matches!(inner.as_ref(), NodeTest::Choice(_)) =>
        {
            let NodeTest::Choice(alts) = inner.as_ref() else {
                unreachable!()
            };
            alts.iter().all(|alt| {
                item_subtype_ctx(
                    &Node(NodeTest::Document(Some(Box::new(alt.clone())))),
                    y,
                    sc,
                )
            })
        }
        (
            Node(NodeTest::Typed {
                test,
                type_name,
                nillable,
            }),
            Choice(_),
        ) if matches!(test.as_ref(), NodeTest::Choice(_)) => {
            let NodeTest::Choice(alts) = test.as_ref() else {
                unreachable!()
            };
            alts.iter().all(|alt| {
                item_subtype_ctx(
                    &Node(NodeTest::Typed {
                        test: Box::new(alt.clone()),
                        type_name: type_name.clone(),
                        nillable: *nillable,
                    }),
                    y,
                    sc,
                )
            })
        }
        (AnyItem, Choice(_)) => {
            item_subtype_ctx(&Node(NodeTest::AnyNode), y, sc)
                && item_subtype_ctx(
                    &Atomic(QNameRef::Braced {
                        uri: XS_NS.into(),
                        local: "anyAtomicType".into(),
                    }),
                    y,
                    sc,
                )
                && item_subtype_ctx(&AnyFunction, y, sc)
        }
        (Node(NodeTest::AnyNode), Choice(ys)) => {
            let xnode = Node(NodeTest::XNode);
            let jnode = Node(NodeTest::JNode {
                key: crate::xpath::ast::JKey::Any,
                value: None,
            });
            ys.iter().any(|y| item_subtype_ctx(&Node(NodeTest::AnyNode), y, sc))
                || (item_subtype_ctx(&xnode, y, sc)
                    && item_subtype_ctx(&jnode, y, sc))
        }
        (Node(NodeTest::XNode), Choice(ys)) => {
            let kinds = [
                NodeTest::Element(None),
                NodeTest::Attribute(None),
                NodeTest::Text,
                NodeTest::Comment,
                NodeTest::ProcessingInstruction(None),
                NodeTest::Document(None),
                NodeTest::NamespaceNode,
            ];
            ys.iter().any(|y| item_subtype_ctx(&Node(NodeTest::XNode), y, sc))
                || kinds
                    .iter()
                    .all(|k| item_subtype_ctx(&Node(k.clone()), y, sc))
        }
        (_, Choice(ys)) => ys.iter().any(|y| item_subtype_ctx(x, y, sc)),
        (Enum(a), Enum(b)) => a.iter().all(|a| b.contains(a)),
        (Enum(_), Atomic(b)) => atomic_subtype("string", b.local()),
        (_, AnyItem) => true,
        (Atomic(a), Atomic(b)) => {
            let (au, al) = (q_owned_uri(a), a.local());
            let (bu, bl) = (q_owned_uri(b), b.local());
            let parent_hit = {
                #[cfg(any(feature = "xslt", feature = "xquery"))]
                {
                    sc.and_then(|s| s.named_type(&OwnedName::new(au, al)))
                        .is_some_and(|nt| {
                            nt.parents
                                .iter()
                                .any(|p| p.as_name().is(bu, bl))
                        })
                }
                #[cfg(not(any(feature = "xslt", feature = "xquery")))]
                {
                    false
                }
            };
            (au == bu && al == bl)
                || (is_xs_q(a) && is_xs_q(b) && atomic_subtype(al, bl))
                || schema.is_some_and(|s| s.derives_from(au, al, bu, bl))
                || parent_hit
        }
        (Node(a), Node(b)) => node_test_subtype_ctx(a, b, sc),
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
            item_subtype_ctx(k, l, sc) && subtype_ctx(v, w, sc)
        }
        (Record { fields, extensible }, Map { key, value }) => {
            let str_ty = Atomic(QNameRef::Braced {
                uri: XS_NS.into(),
                local: "string".into(),
            });
            item_subtype_ctx(&str_ty, key, sc)
                && fields.iter().all(|f| subtype_ctx(&f.ty, value, sc))
                && (!extensible || subtype_ctx(&any(), value, sc))
        }
        (Record { fields, extensible }, Function { params, ret }) => {
            map_param_exact(params)
                && allows_empty(ret)
                && fields.iter().all(|f| subtype_ctx(&f.ty, ret, sc))
                && (!extensible || subtype_ctx(&any(), ret, sc))
        }
        (Array(a), Array(b)) => subtype_ctx(a, b, sc),
        (Array(a), Function { params, ret }) => {
            params.len() == 1
                && subtype_ctx(&params[0], &atomic("integer", One), sc)
                && subtype_ctx(&atomic("integer", One), &params[0], sc)
                && subtype_ctx(a, ret, sc)
        }
        (
            Record { fields: fa, extensible: ea },
            Record { fields: fb, extensible: eb },
        ) => {
            let closed_ok = *eb
                || (!ea
                    && fa.iter().all(|a| fb.iter().any(|b| b.name == a.name)));
            closed_ok
                && fb.iter().all(|b| match fa.iter().find(|a| a.name == b.name) {
                    Some(a) => {
                        (!a.optional || b.optional)
                            && subtype_ctx(&a.ty, &b.ty, sc)
                    }
                    None => b.optional && *ea,
                })
        }
        (Function { params: a, ret: r }, Function { params: b, ret: s }) => {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|(actual, wanted)| subtype_ctx(wanted, actual, sc))
                && subtype_ctx(r, s, sc)
        }
        (Map { value, .. }, Function { params, ret }) => {
            map_param_exact(params)
                && allows_empty(ret)
                && subtype_ctx(value, ret, sc)
        }
        (AnyMap, Function { params, ret }) => {
            map_param_exact(params) && subtype_ctx(&any(), ret, sc)
        }
        _ => x == y,
    }
}

fn node_test_subtype_ctx(
    a: &NodeTest,
    b: &NodeTest,
    sc: Option<&StaticContext>,
) -> bool {
    use NodeTest::*;
    let schema = sc.and_then(|s| s.schema.as_deref());
    match (a, b) {
        (_, AnyNode) => true,
        (Choice(xs), _) => {
            xs.iter().all(|x| node_test_subtype_ctx(x, b, sc))
        }
        (Document(Some(inner)), Choice(_))
            if matches!(inner.as_ref(), NodeTest::Choice(_)) =>
        {
            let NodeTest::Choice(alts) = inner.as_ref() else {
                unreachable!()
            };
            alts.iter().all(|alt| {
                node_test_subtype_ctx(
                    &Document(Some(Box::new(alt.clone()))),
                    b,
                    sc,
                )
            })
        }
        (_, Choice(ys)) => {
            ys.iter().any(|y| node_test_subtype_ctx(a, y, sc))
        }
        (XNode, XNode) => true,
        (
            Element(_)
            | Attribute(_)
            | Text
            | Comment
            | ProcessingInstruction(_)
            | Document(_)
            | NamespaceNode
            | SchemaElement(_)
            | SchemaAttribute(_)
            | Typed { .. },
            XNode,
        ) => true,
        (
            Typed { test: ta, type_name: qa, nillable: na },
            Typed { test: tb, type_name: qb, nillable: nb },
        ) => {
            node_test_subtype_ctx(ta, tb, sc)
                && (!na || *nb)
                && type_name_subtype(qa, qb, schema)
        }
        (Typed { test: ta, .. }, Element(_) | Attribute(_)) => {
            node_test_subtype_ctx(ta, b, sc)
        }
        (
            Element(ea),
            Typed { test: tb, type_name: qb, nillable: true },
        ) if is_xs_q(qb) && qb.local() == "anyType" => {
            if let Element(eb) = tb.as_ref() {
                name_test_subtype(ea.as_ref(), eb.as_ref())
            } else {
                node_test_subtype_ctx(&Element(ea.clone()), tb, sc)
            }
        }
        (Attribute(ea), Typed { test: tb, type_name: qb, .. })
            if is_xs_q(qb)
                && matches!(qb.local(), "anySimpleType" | "anyAtomicType") =>
        {
            if let Attribute(eb) = tb.as_ref() {
                name_test_subtype(ea.as_ref(), eb.as_ref())
            } else {
                node_test_subtype_ctx(&Attribute(ea.clone()), tb, sc)
            }
        }
        (SchemaElement(qa), SchemaElement(qb)) => {
            qa == qb
                || schema.is_some_and(|s| {
                    s.substitutes(
                        q_owned_uri(qa),
                        qa.local(),
                        q_owned_uri(qb),
                        qb.local(),
                    )
                })
        }
        (SchemaElement(qa), Element(eb)) => {
            if matches!(eb, Some(crate::xpath::NameTest::Name(_)))
                && schema.is_some_and(|s| {
                    s.has_substitutes(q_owned_uri(qa), qa.local())
                })
            {
                return false;
            }
            name_test_subtype(
                Some(&crate::xpath::NameTest::Name(qa.clone())),
                eb.as_ref(),
            )
        }
        (
            SchemaElement(qa),
            Typed { test: tb, type_name: qb, nillable: nb },
        ) => {
            if matches!(
                tb.as_ref(),
                Element(Some(crate::xpath::NameTest::Name(_)))
            ) && schema.is_some_and(|s| {
                s.has_substitutes(q_owned_uri(qa), qa.local())
            }) {
                return false;
            }
            let Some(s) = schema else { return false };
            let Some(decl) = s.global_element(q_owned_uri(qa), qa.local())
            else {
                return false;
            };
            if decl.nillable && !nb {
                return false;
            }
            let type_ok = decl.type_name.as_ref().is_some_and(|tn| {
                let q = tn.as_name();
                type_name_subtype(
                    &QNameRef::Braced {
                        uri: q.uri().into(),
                        local: q.local_name().into(),
                    },
                    qb,
                    schema,
                )
            });
            type_ok
                && node_test_subtype_ctx(
                    &Element(Some(crate::xpath::NameTest::Name(qa.clone()))),
                    tb,
                    sc,
                )
        }
        (SchemaAttribute(qa), SchemaAttribute(qb)) => qa == qb,
        (SchemaAttribute(qa), Attribute(eb)) => name_test_subtype(
            Some(&crate::xpath::NameTest::Name(qa.clone())),
            eb.as_ref(),
        ),
        (SchemaAttribute(qa), Typed { test: tb, type_name: qb, .. }) => {
            let Some(s) = schema else { return false };
            let Some((_, Some(tn))) =
                s.global_attribute(q_owned_uri(qa), qa.local())
            else {
                return false;
            };
            let q = tn.as_name();
            type_name_subtype(
                &QNameRef::Braced {
                    uri: q.uri().into(),
                    local: q.local_name().into(),
                },
                qb,
                schema,
            ) && node_test_subtype_ctx(
                &Attribute(Some(crate::xpath::NameTest::Name(qa.clone()))),
                tb,
                sc,
            )
        }
        (Element(x), Element(y)) | (Attribute(x), Attribute(y)) => {
            name_test_subtype(x.as_ref(), y.as_ref())
        }
        (ProcessingInstruction(x), ProcessingInstruction(y)) => {
            y.is_none() || x == y
        }
        (Document(x), Document(y)) => {
            y.is_none()
                || matches!((x, y), (Some(x), Some(y)) if node_test_subtype_ctx(x, y, sc))
        }
        (Text, Text) | (Comment, Comment) | (NamespaceNode, NamespaceNode) => {
            true
        }
        (JNode { key: ak, value: av }, JNode { key: bk, value: bv }) => {
            let key_ok =
                matches!(bk, crate::xpath::ast::JKey::Any) || ak == bk;
            let val_ok = match (av, bv) {
                (_, None) => true,
                (Some(av), Some(bv)) => subtype_ctx(av, bv, sc),
                (None, Some(_)) => false,
            };
            key_ok && val_ok
        }
        _ => a == b,
    }
}

fn name_test_subtype(
    a: Option<&crate::xpath::NameTest>,
    b: Option<&crate::xpath::NameTest>,
) -> bool {
    use crate::xpath::NameTest;
    fn q_uri(q: &QNameRef) -> Option<&str> {
        match q {
            QNameRef::Braced { uri, .. } => Some(uri.as_ref()),
            QNameRef::Prefixed { prefix: None, .. } => Some(""),
            _ => None,
        }
    }
    match (a, b) {
        (_, None | Some(NameTest::Wildcard)) => true,
        (Some(NameTest::Name(qa)), Some(NameTest::UriWildcard(u))) => {
            q_uri(qa) == Some(u.as_ref())
        }
        (Some(NameTest::Name(qa)), Some(NameTest::LocalWildcard(l))) => {
            qa.local() == l.as_ref()
        }
        (Some(NameTest::Name(qa)), Some(NameTest::Name(qb))) => {
            q_uri(qa) == q_uri(qb) && qa.local() == qb.local()
        }
        _ => a == b,
    }
}

fn map_param_exact(params: &[SequenceType]) -> bool {
    matches!(
        params,
        [SequenceType::Items { item: ItemType::Atomic(q), occurrence: One }]
            if is_xs_q(q) && q.local() == "anyAtomicType"
    )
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

/// The parameters of the XPath 3.1 functions that take a function,
/// whose callbacks have fewer parameters than in 4.0, and the result.
fn higher_order(local: &str) -> Option<&'static [&'static str]> {
    Some(match local {
        "filter" => {
            &["item()*", "function(item()) as xs:boolean", "item()*"]
        }
        "for-each" => {
            &["item()*", "function(item()) as item()*", "item()*"]
        }
        "for-each-pair" => &[
            "item()*",
            "item()*",
            "function(item(), item()) as item()*",
            "item()*",
        ],
        "fold-left" => &[
            "item()*",
            "item()*",
            "function(item()*, item()) as item()*",
            "item()*",
        ],
        "fold-right" => &[
            "item()*",
            "item()*",
            "function(item(), item()*) as item()*",
            "item()*",
        ],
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
    let expanded;
    let (params, ret) = if ctx.static_ctx.xpath31 {
        (params, ret)
    } else {
        // The function library has its own prefixes.
        let expand = |t| ctx.static_ctx.expand_sequence_type(t);
        let all: Result<Vec<_>> = params.iter().map(expand).collect();
        expanded = (all?, expand(ret)?);
        (&expanded.0[..], &expanded.1)
    };
    match it {
        Item::Map(m) => {
            let any = atomic("anyAtomicType", One);
            if !map_param(params)
                || !allows_empty(ret)
                || !fits(&params[0], &any, ctx)
            {
                return Ok(false);
            }
            for (_, v) in m.entries() {
                if !matches_sequence_type(v, ret, ctx)? {
                    return Ok(false);
                }
            }
        }
        Item::Array(a) => {
            if !fits(&params[0], &atomic("integer", One), ctx) {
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
            return Ok(actual.iter().zip(params).all(|(p, b)| {
                fits(b, p.ty.as_ref().unwrap_or(&default), ctx)
            }) && subtype_ctx(
                r.unwrap_or(&default),
                ret,
                Some(&ctx.static_ctx),
            ));
        }
        Item::Function(f) => match f.downcast_ref::<Callable>() {
            Some(Callable::Coerced { params: actual, ret: r, .. }) => {
                return Ok(actual
                    .iter()
                    .zip(params)
                    .all(|(a, b)| fits(b, a, ctx))
                    && subtype_ctx(r, ret, Some(&ctx.static_ctx)));
            }
            Some(Callable::Inline { params: actual, ret: r, .. }) => {
                let default = any();
                return Ok(actual.iter().zip(params).all(|((_, a), b)| {
                    fits(b, a.as_ref().unwrap_or(&default), ctx)
                }) && subtype_ctx(
                    r.as_ref().unwrap_or(&default),
                    ret,
                    Some(&ctx.static_ctx),
                ));
            }
            Some(Callable::Partial { target, bound }) => {
                let Item::Function(f) = target else { return Ok(true) };
                let Some(Callable::Named { name, .. }) = f.downcast_ref()
                else {
                    return Ok(true);
                };
                let q = name.as_name();
                if q.uri() == rng::INTERNAL_NS {
                    let (input, output) = match q.local_name() {
                        "rng-take" => ("xs:nonNegativeInteger", "xs:double*"),
                        "rng-permute" => ("item()*", "item()*"),
                        _ => return Ok(true),
                    };
                    let input = library::sequence_type_of(input)?;
                    let output = library::sequence_type_of(output)?;
                    return Ok(params.iter().all(|p| fits(p, &input, ctx))
                        && subtype(&output, ret));
                }
                if ctx.static_ctx.xpath31 {
                    return Ok(true);
                }
                let Some(f) = library::find(q.uri(), q.local_name(), ctx)?
                else {
                    return Ok(true);
                };
                let open = (0..bound.len()).filter(|&i| bound[i].is_none());
                return Ok(open.zip(params).all(|(i, p)| {
                    f.param(i).is_none_or(|a| fits(p, a, ctx))
                }) && subtype_ctx(
                    &f.signature.ret,
                    ret,
                    Some(&ctx.static_ctx),
                ));
            }
            Some(Callable::Named { name, .. }) if !ctx.static_ctx.xpath31 => {
                let q = name.as_name();
                // These have no result, so any type fits.
                let never = q.local_name() == "error";
                if q.uri() == XS_NS {
                    let local = q.local_name();
                    let result = atomic(local, ZeroOrOne);
                    let any = atomic("anyAtomicType", ZeroOrOne);
                    let list =
                        matches!(local, "NMTOKENS" | "IDREFS" | "ENTITIES");
                    return Ok(params.iter().all(|p| fits(p, &any, ctx))
                        && (list || never || subtype(&result, ret)));
                }
                if let Some(f) = library::find(q.uri(), q.local_name(), ctx)? {
                    return Ok(params.iter().enumerate().all(|(i, p)| {
                        f.param(i).is_none_or(|a| fits(p, a, ctx))
                    }) && (never
                        || subtype_ctx(
                            &f.signature.ret,
                            ret,
                            Some(&ctx.static_ctx),
                        )));
                }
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
            Some(Callable::Named { name, .. })
                if name.as_name().uri() == FN_NS =>
            {
                if let Some([inputs @ .., output]) =
                    higher_order(name.as_name().local_name())
                {
                    for (p, input) in params.iter().zip(inputs) {
                        let input = library::sequence_type_of(input)?;
                        if !fits(p, &input, ctx) {
                            return Ok(false);
                        }
                    }
                    let output = library::sequence_type_of(output)?;
                    return Ok(subtype(&output, ret));
                }
            }
            _ => {}
        },
        _ => return Ok(false),
    }
    Ok(true)
}
