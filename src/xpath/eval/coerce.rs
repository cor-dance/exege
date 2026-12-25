// The coercion rules of XPath 4.0 §3.4, and casts to types other than
// the built-in atomic ones (§4.18.2).
//
// XPath 3.1 mode uses the function conversion rules in `eval.rs`.
use super::*;

fn mismatch(detail: impl Into<String>) -> Error {
    Error::new(ErrorCode::Xpty0004, detail.into())
}

fn one(item: ItemType) -> SequenceType {
    SequenceType::Items { item, occurrence: Occurrence::One }
}

pub(super) fn sequence(
    value: &Sequence,
    ty: &SequenceType,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    let SequenceType::Items { item: ty, occurrence } = ty else {
        return if value.is_empty() {
            Ok(Sequence::empty())
        } else {
            Err(mismatch("expected an empty sequence"))
        };
    };
    let mut out = Sequence::empty();
    if matches!(ty, ItemType::AnyItem) || value.iter().all(|i| is_plain(i, ty))
    {
        out = value.clone();
    } else {
        for it in value.iter() {
            item(it, ty, ctx, &mut out)?;
        }
    }
    let n = out.len();
    let fits = match occurrence {
        Occurrence::One => n == 1,
        Occurrence::ZeroOrOne => n <= 1,
        Occurrence::ZeroOrMore => true,
        Occurrence::OneOrMore => n >= 1,
    };
    if fits {
        Ok(out)
    } else {
        Err(mismatch(format!("expected {}, got {n} items", describe(ty))))
    }
}

/// Whether an item needs no conversion, for the types that most
/// arguments have. `false` leaves the answer to `item`.
fn is_plain(it: &Item, ty: &ItemType) -> bool {
    let (Item::Atomic(a), ItemType::Atomic(QNameRef::Braced { uri, local })) =
        (it, ty)
    else {
        return false;
    };
    let same = match a {
        Atomic::String(_) => &**local == "string",
        Atomic::Integer(_) => matches!(&**local, "integer" | "numeric"),
        Atomic::Double(_) => matches!(&**local, "double" | "numeric"),
        Atomic::Boolean(_) => &**local == "boolean",
        _ => false,
    };
    (same || &**local == "anyAtomicType") && &**uri == XS_NS
}

/// Names a type for an error message.
pub(super) fn describe(ty: &ItemType) -> String {
    match ty {
        ItemType::Atomic(q) => format!("xs:{}", q.local()),
        ItemType::Enum(values) => format!("one of {}", values.join(", ")),
        ItemType::Choice(types) => {
            types.iter().map(describe).collect::<Vec<_>>().join(" or ")
        }
        ItemType::AnyItem => "item()".into(),
        ItemType::Node(_) => "a node".into(),
        ItemType::AnyMap | ItemType::Map { .. } => "a map".into(),
        ItemType::AnyRecord | ItemType::Record { .. } => "a record".into(),
        ItemType::AnyArray | ItemType::Array(_) => "an array".into(),
        ItemType::AnyFunction | ItemType::Function { .. } => {
            "a function".into()
        }
    }
}

fn item(
    it: &Item,
    ty: &ItemType,
    ctx: &DynamicContext<'_, '_>,
    out: &mut Sequence,
) -> Result<()> {
    // A type declared by the host, which may give fields initial
    // values even to an instance.
    if let ItemType::Atomic(q) = ty {
        if let Some(named) = ctx.static_ctx.type_named(q) {
            if named.labeled && matches_item_type(it, ty, ctx)? {
                out.push(it.clone());
                return Ok(());
            }
            if !matches!(named.ty, ItemType::Record { .. }) {
                return item(it, &named.ty, ctx, out);
            }
            if let Item::JNode(n) = it {
                return jvalue(n, ty, ctx, out);
            }
            let filled = fill_record(it, named, ctx, None)?;
            let mut value = Sequence::empty();
            item(&filled, &named.ty, ctx, &mut value)?;
            for it in value.iter() {
                check_record(it, named, ctx, None)?;
                out.push(match it {
                    Item::Map(m) => {
                        let m = XdmMap::clone(m);
                        Item::from(if named.id != 0 {
                            m.with_label_id(named.name.clone(), named.id)
                        } else {
                            m.with_label(named.name.clone())
                        })
                    }
                    it => it.clone(),
                });
            }
            return Ok(());
        }
    }
    if matches_item_type(it, ty, ctx)? {
        out.push(it.clone());
        return Ok(());
    }
    if let Item::JNode(n) = it {
        return jvalue(n, ty, ctx, out);
    }
    match (ty, it) {
        (ItemType::Atomic(q), _) => {
            if let Some((name, ty)) = library::record_type(q, ctx) {
                let mut value = Sequence::empty();
                item(it, &ty, ctx, &mut value)?;
                return label(value, name, ctx, out);
            }
            let qn = ctx.static_ctx.resolve_element_name(q)?;
            for a in ctx.docs.atomize_item(it, ctx.atomization)? {
                out.push(Item::from(atom(a, &qn, ctx)?));
            }
            Ok(())
        }
        (ItemType::Enum(_), _) => {
            for a in ctx.docs.atomize_item(it, ctx.atomization)? {
                let a = match a {
                    Atomic::UntypedAtomic(s) | Atomic::AnyUri(s) => {
                        Atomic::String(s)
                    }
                    a => a,
                };
                let a = Item::from(a);
                if !matches_item_type(&a, ty, ctx)? {
                    return Err(mismatch("not in the enumeration"));
                }
                out.push(a);
            }
            Ok(())
        }
        (ItemType::Choice(types), _) => {
            let found = types.iter().find_map(|t| {
                let mut value = Sequence::empty();
                item(it, t, ctx, &mut value).ok()?;
                Some(value)
            });
            let Some(found) = found else {
                return Err(mismatch("no choice accepts the value"));
            };
            for it in found.iter() {
                out.push(it.clone());
            }
            Ok(())
        }
        (ItemType::Array(member), Item::Array(a)) => {
            let members = a
                .members()
                .iter()
                .map(|v| sequence(v, member, ctx))
                .collect::<Result<Vec<_>>>()?;
            out.push(Item::from(XdmArray::from_members(members)));
            Ok(())
        }
        (ItemType::Map { key, value }, Item::Map(m)) => {
            let mut map = XdmMap::new();
            let key = one(key.as_ref().clone());
            for (k, v) in m.entries() {
                let k = sequence(&Sequence::from(k.clone()), &key, ctx)?;
                let v = sequence(v, value, ctx)?;
                let len = map.len();
                map.insert(single_atomic(&k, ctx)?, v);
                if map.len() == len {
                    return Err(mismatch(
                        "the keys are the same once coerced",
                    ));
                }
            }
            out.push(Item::from(map));
            Ok(())
        }
        (ItemType::Record { fields, extensible }, Item::Map(m)) => {
            if !*extensible {
                for (key, _) in m.entries() {
                    if !fields
                        .iter()
                        .any(|f| key.same_key(&Atomic::string(&f.name)))
                    {
                        return Err(mismatch("unknown record field"));
                    }
                }
            }
            let mut record = XdmMap::new();
            for field in fields {
                let key = Atomic::string(&field.name);
                match m.get(&key) {
                    Some(v) => {
                        record.insert(key, sequence(v, &field.ty, ctx)?);
                    }
                    None if !field.optional => {
                        let v = sequence(&Sequence::empty(), &field.ty, ctx)?;
                        record.insert(key, v);
                    }
                    None => {}
                }
            }
            if *extensible {
                for (key, v) in m.entries() {
                    if !fields
                        .iter()
                        .any(|f| key.same_key(&Atomic::string(&f.name)))
                    {
                        record.insert(key.clone(), v.clone());
                    }
                }
            }
            out.push(Item::from(record));
            Ok(())
        }
        (ItemType::Function { params, ret }, _) => {
            let arity = item_function_arity(it)?;
            if arity > params.len() {
                return Err(mismatch("the function has too many parameters"));
            }
            out.push(Item::Function(XdmFunction::new(
                function_name(it),
                params.len(),
                Callable::Coerced {
                    target: it.clone(),
                    params: params.clone(),
                    ret: ret.as_ref().clone(),
                },
            )));
            Ok(())
        }
        _ => Err(mismatch(format!("expected {}", describe(ty)))),
    }
}

/// The name of a function item, which coercion keeps.
fn function_name(it: &Item) -> Option<OwnedName> {
    let Item::Function(f) = it else { return None };
    f.name().cloned()
}

fn jvalue(
    n: &JNode,
    ty: &ItemType,
    ctx: &DynamicContext<'_, '_>,
    out: &mut Sequence,
) -> Result<()> {
    n.value().iter().try_for_each(|it| item(it, ty, ctx, out))
}

fn label(
    value: Sequence,
    name: &str,
    ctx: &DynamicContext<'_, '_>,
    out: &mut Sequence,
) -> Result<()> {
    let Some((_, ty)) = library::record_named(name, ctx) else {
        return Err(mismatch("unknown record type"));
    };
    let ItemType::Record { fields, .. } = &*ty else {
        return Err(mismatch("not a record type"));
    };
    for it in value.iter() {
        let Item::Map(m) = it else {
            return Err(mismatch("expected a record"));
        };
        // A labeled record has its fields in the declared order.
        let mut map = XdmMap::new();
        for f in fields {
            let key = Atomic::string(&f.name);
            if let Some(v) = m.get(&key) {
                map.insert(key, v.clone());
            }
        }
        out.push(Item::from(map.with_label(OwnedName::new(FN_NS, name))));
    }
    Ok(())
}

/// Labels a map again after a change, as `but with` does.
pub(super) fn relabel<'g>(
    map: XdmMap,
    name: &OwnedName,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Item> {
    let q = QNameRef::Braced {
        uri: name.as_name().uri().into(),
        local: name.as_name().local_name().into(),
    };
    if let Some(named) = ctx.static_ctx.type_named(&q) {
        if matches!(named.ty, ItemType::Record { .. }) {
            let filled = fill_record(&Item::from(map), named, ctx, host)?;
            let mut value = Sequence::empty();
            item(&filled, &named.ty, ctx, &mut value)?;
            let it = single_item(&value)?;
            check_record(it, named, ctx, host)?;
            return Ok(match it {
                Item::Map(m) => {
                    let m = XdmMap::clone(m);
                    Item::from(if named.id != 0 {
                        m.with_label_id(named.name.clone(), named.id)
                    } else {
                        m.with_label(named.name.clone())
                    })
                }
                it => it.clone(),
            });
        }
    }
    let mut out = Sequence::empty();
    item(&Item::from(map), &ItemType::Atomic(q), ctx, &mut out)?;
    Ok(single_item(&out)?.clone())
}

fn atom(
    a: Atomic,
    ty: &OwnedName,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Atomic> {
    let ty = ty.as_name();
    let local = ty.local_name();
    let from = a.atomic_type().local_name();
    if matches_atomic_type(&a, ty.uri(), local) {
        return Ok(a);
    }
    if ty.uri() != XS_NS {
        return Err(mismatch(format!("expected {local}")));
    }
    if let Atomic::UntypedAtomic(_) = a {
        return match local {
            "QName" | "NOTATION" => Err(Error::new(
                ErrorCode::Xpty0117,
                "xs:untypedAtomic does not convert to a \
                 namespace-sensitive type",
            )),
            "numeric" => cast::convert(a, "double", ctx),
            "dateTimeStamp" => stamp(cast::convert(a, "dateTime", ctx)?),
            _ => cast::convert(a, local, ctx),
        };
    }
    let casts = match local {
        "decimal" | "double" | "float" => a.atomic_type().is_numeric(),
        "string" => from == "anyURI",
        "anyURI" => signatures::atomic_subtype(from, "string"),
        "hexBinary" => from == "base64Binary",
        "base64Binary" => from == "hexBinary",
        _ => false,
    };
    if casts {
        return match a {
            Atomic::String(s) | Atomic::DerivedString(s, _)
                if local == "anyURI" =>
            {
                Ok(Atomic::AnyUri(s))
            }
            a => cast::convert(a, local, ctx),
        };
    }
    // Relabeling: the value must be in the value space of the type.
    let primitive = primitive(local);
    if primitive != local && signatures::atomic_subtype(from, primitive) {
        if local == "dateTimeStamp" {
            return stamp(a);
        }
        let value = cast::convert(a.clone(), local, ctx);
        let same = value.as_ref().is_ok_and(|v| match (&a, v) {
            (Atomic::Duration(x), Atomic::Duration(y)) => {
                x.months == y.months
                    && x.seconds == y.seconds
                    && x.fraction == y.fraction
            }
            (a, v) => a.to_xpath_string() == v.to_xpath_string(),
        });
        if same {
            return value;
        }
    }
    Err(mismatch(format!("expected xs:{local}, got xs:{from}")))
}

fn primitive(local: &str) -> &str {
    ["decimal", "string", "duration", "dateTime"]
        .into_iter()
        .find(|p| signatures::atomic_subtype(local, p))
        .unwrap_or(local)
}

/// A value of `xs:dateTimeStamp`, which has a time zone.
pub(super) fn stamp(a: Atomic) -> Result<Atomic> {
    match &a {
        Atomic::DateTime(dt)
            if dt.kind == DateTimeKind::DateTime
                && dt.tz_minutes.is_some() =>
        {
            Ok(a)
        }
        _ => Err(Error::new(ErrorCode::Forg0001, "expected a time zone")),
    }
}

/// `E cast as T` for an item type that is no built-in atomic type.
pub(super) fn cast(
    value: &Sequence,
    ty: &ItemType,
    optional: bool,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    if optional && value.is_empty() {
        return Ok(Sequence::empty());
    }
    let whole = |ty| -> Result<Item> {
        let v = sequence(value, &one(ty), ctx)?;
        Ok(single_item(&v)?.clone())
    };
    match ty {
        ItemType::Atomic(q) => {
            if let Some(named) = ctx.static_ctx.type_named(q) {
                if !matches!(named.ty, ItemType::Record { .. }) {
                    return cast(value, &named.ty, false, ctx);
                }
                let map = whole(ItemType::AnyMap)?;
                let filled = fill_record(&map, named, ctx, None)?;
                let casted =
                    cast(&Sequence::one(filled), &named.ty, false, ctx)?;
                let mut out = Sequence::empty();
                for it in casted.iter() {
                    check_record(it, named, ctx, None)?;
                    out.push(match it {
                        Item::Map(m) if named.labeled => {
                            let m = XdmMap::clone(m);
                            Item::from(if named.id != 0 {
                                m.with_label_id(named.name.clone(), named.id)
                            } else {
                                m.with_label(named.name.clone())
                            })
                        }
                        it => it.clone(),
                    });
                }
                return Ok(out);
            }
            let label_of = library::record_type(q, ctx);
            if let Some((name, ty)) = label_of {
                let v = cast(value, &ty, false, ctx)?;
                let mut out = Sequence::empty();
                label(v, name, ctx, &mut out)?;
                return Ok(out);
            }
            let ty = SingleType { name: q.clone(), item: None, optional };
            eval_cast_single(value, &ty, ctx)
        }
        ItemType::Choice(types) => {
            if let ([it @ Item::Atomic(_)], _) =
                (value.iter().cloned().collect::<Vec<_>>().as_slice(), ())
            {
                for t in types {
                    if matches_item_type(it, t, ctx)? {
                        return Ok(value.clone());
                    }
                }
            }
            types
                .iter()
                .find_map(|t| cast(value, t, false, ctx).ok())
                .ok_or_else(|| {
                    Error::new(
                        ErrorCode::Forg0001,
                        "no choice accepts the value",
                    )
                })
        }
        ItemType::Enum(_) => {
            let text = single_atomic(value, ctx)?.to_xpath_string();
            let text = Item::from(Atomic::string(&text));
            if matches_item_type(&text, ty, ctx)? {
                Ok(Sequence::one(text))
            } else {
                Err(Error::new(ErrorCode::Forg0001, "not in the enumeration"))
            }
        }
        ItemType::AnyArray => Ok(Sequence::one(whole(ItemType::AnyArray)?)),
        ItemType::AnyMap => Ok(Sequence::one(whole(ItemType::AnyMap)?)),
        ItemType::AnyRecord => {
            let map = whole(ItemType::AnyMap)?;
            if matches_item_type(&map, ty, ctx)? {
                Ok(Sequence::one(map))
            } else {
                Err(mismatch("expected a record"))
            }
        }
        ItemType::Array(member) => {
            let Item::Array(a) = whole(ItemType::AnyArray)? else {
                return Err(mismatch("expected an array"));
            };
            let members = a
                .members()
                .iter()
                .map(|v| cast_sequence(v, member, ctx))
                .collect::<Result<Vec<_>>>()?;
            Ok(Sequence::one(Item::from(XdmArray::from_members(members))))
        }
        ItemType::Map { key, value } => {
            let Item::Map(m) = whole(ItemType::AnyMap)? else {
                return Err(mismatch("expected a map"));
            };
            let mut map = XdmMap::new();
            for (k, v) in m.entries() {
                let k = cast(&Sequence::from(k.clone()), key, false, ctx)?;
                let len = map.len();
                map.insert(
                    single_atomic(&k, ctx)?,
                    cast_sequence(v, value, ctx)?,
                );
                if map.len() == len {
                    return Err(Error::new(
                        ErrorCode::Xqdy0137,
                        "the keys are the same once cast",
                    ));
                }
            }
            Ok(Sequence::one(Item::from(map)))
        }
        ItemType::Record { fields, extensible } => {
            let Item::Map(m) = whole(ItemType::AnyMap)? else {
                return Err(mismatch("expected a map"));
            };
            let mut map = XdmMap::new();
            for (k, v) in m.entries() {
                let field = fields
                    .iter()
                    .find(|f| k.same_key(&Atomic::string(&f.name)));
                match field {
                    Some(f) => map.insert(
                        Atomic::string(&f.name),
                        cast_sequence(v, &f.ty, ctx)?,
                    ),
                    None if *extensible => map.insert(k.clone(), v.clone()),
                    // Other entries are dropped.
                    None => continue,
                };
            }
            for f in fields.iter().filter(|f| !f.optional) {
                let key = Atomic::string(&f.name);
                if map.get(&key).is_none() {
                    let empty = Sequence::empty();
                    map.insert(key, cast_sequence(&empty, &f.ty, ctx)?);
                }
            }
            Ok(Sequence::one(Item::from(map)))
        }
        _ => Err(Error::new(ErrorCode::Xpst0080, "no cast to this type")),
    }
}

/// Casts each item of a member or value.
fn cast_sequence(
    value: &Sequence,
    ty: &SequenceType,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    if matches_sequence_type(value, ty, ctx)? {
        return Ok(value.clone());
    }
    let SequenceType::Items { item, occurrence } = ty else {
        return Err(mismatch("expected an empty sequence"));
    };
    let mut out = Sequence::empty();
    for it in value.iter() {
        if matches_item_type(it, item, ctx)? {
            out.push(it.clone());
        } else if validate_target(item, &ctx.static_ctx).is_ok() {
            let it = Sequence::one(it.clone());
            out = out.concat(cast(&it, item, false, ctx)?);
        } else {
            return Err(mismatch("no cast to this type"));
        }
    }
    let any = SequenceType::Items {
        item: ItemType::AnyItem,
        occurrence: *occurrence,
    };
    sequence(&out, &any, ctx)
}

/// Checks that `cast as` can name this type.
pub(super) fn validate_target(
    ty: &ItemType,
    ctx: &StaticContext,
) -> Result<()> {
    let bad = || Error::new(ErrorCode::Xpst0080, "no cast to this type");
    let part = |ty: &SequenceType| match ty {
        // Other types are not cast to: a value must have them.
        SequenceType::Items {
            item:
                item @ (ItemType::Atomic(_)
                | ItemType::Array(_)
                | ItemType::Map { .. }
                | ItemType::Record { .. }),
            ..
        } => validate_target(item, ctx),
        _ => Ok(()),
    };
    match ty {
        ItemType::Atomic(q) => {
            if let Some(ty) = ctx.item_type(q) {
                return validate_target(ty, ctx);
            }
            let name = ctx.resolve_element_name(q)?;
            let name = name.as_name();
            if name.uri() == XS_NS
                && matches!(name.local_name(), "NOTATION" | "anyAtomicType")
            {
                return Err(bad());
            }
            validate_atomic_type(q, ctx)
        }
        ItemType::Choice(types) => types.iter().try_for_each(|t| match t {
            ItemType::Atomic(_) | ItemType::Enum(_) | ItemType::Choice(_) => {
                validate_target(t, ctx)
            }
            _ => Err(bad()),
        }),
        ItemType::AnyRecord => Ok(()),
        ItemType::Enum(_) | ItemType::AnyMap | ItemType::AnyArray => Ok(()),
        ItemType::Array(member) => part(member),
        ItemType::Map { key, value } => {
            validate_target(key, ctx)?;
            part(value)
        }
        ItemType::Record { fields, .. } => {
            fields.iter().try_for_each(|f| part(&f.ty))
        }
        _ => Err(bad()),
    }
}
