// src/xpath/eval/library.rs
//
// The function library of XPath 4.0
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.

// Every built-in function of F&O 4.0 has a row in `table`. The row
// gives its signature, which supplies the names of keyword arguments,
// the defaults of omitted ones and the types that arguments are
// coerced to (XPath 4.0 §4.6.1.2). Signatures are parsed on first use.
//
// XPath 3.1 mode does not use this table.
use core::cell::RefCell;

use super::serialize::OUTPUT_NS;
use super::*;
use crate::xpath::parser::{Signature, sequence_type, signature};

pub(super) mod binary;
mod csv;
mod dates;
mod deep_equal;
#[cfg(feature = "xml")]
pub(super) mod dtd;
mod elements;
mod entities;
#[cfg(all(feature = "std", not(target_os = "unknown")))]
mod file;
mod graphemes;
mod hash;
#[cfg(feature = "html")]
mod html;
pub(super) mod ixml;
mod native;
mod regexes;
pub(crate) mod resources;
mod strings;
mod table;
pub(super) mod tasks;
mod types;
mod update;
mod uris;

pub(super) use native::total_order;

/// What runs a function.
pub(super) enum How {
    /// `eval_resolved_call`, with the arguments the call gives.
    Engine,
    /// `native::call`, with the defaults of omitted arguments filled
    /// in.
    Native,
    /// This expression, with the parameters as variables.
    Body(&'static str),
}

pub(super) struct Row {
    prefix: &'static str,
    name: &'static str,
    min: usize,
    max: usize,
    how: How,
    signature: &'static str,
}

/// A parsed row.
pub(super) struct Function {
    row: &'static Row,
    pub(super) signature: Signature,
    pub(super) body: Option<Arc<Expr>>,
}

impl Function {
    /// The type of the argument at a position from 0.
    pub(super) fn param(&self, i: usize) -> Option<&SequenceType> {
        let last = self.signature.params.len().checked_sub(1)?;
        // Only fn:concat takes any number of arguments.
        let i = if self.row.name == "concat" { i.min(last) } else { i };
        self.signature.params.get(i).map(|p| &p.ty)
    }

    /// Whether a call without its last arguments uses the focus.
    pub(super) fn uses_focus(&self, arity: usize) -> bool {
        fn uses(e: &Expr) -> bool {
            match e {
                Expr::ContextItem => true,
                Expr::FunctionCall { args, .. } => args.iter().any(uses),
                _ => false,
            }
        }
        matches!(self.row.name, "position" | "last")
            || self
                .signature
                .params
                .iter()
                .skip(arity)
                .any(|p| p.default.as_ref().is_some_and(uses))
    }
}

/// Parsed rows and record types, shared by the contexts of one
/// evaluation.
#[derive(Default)]
pub(super) struct Cache {
    functions: RefCell<BTreeMap<usize, Rc<Function>>>,
    records: RefCell<BTreeMap<&'static str, Rc<ItemType>>>,
}

fn prefix(uri: &str) -> Option<&'static str> {
    Some(match uri {
        FN_NS => "fn",
        binary::BIN_NS => "bin",
        MAP_NS => "map",
        ARRAY_NS => "array",
        #[cfg(all(feature = "std", not(target_os = "unknown")))]
        file::FILE_NS => "file",
        #[cfg(feature = "std")]
        mathfn::MATH_NS => "math",
        _ => return None,
    })
}

fn row(uri: &str, local: &str) -> Option<usize> {
    let prefix = prefix(uri)?;
    let mut at = slot(prefix, local);
    loop {
        // An index from 1, so that 0 is a free slot.
        let i = usize::from(INDEX[at]).checked_sub(1)?;
        let row = &table::ROWS[i];
        if row.name == local && row.prefix == prefix {
            return Some(i);
        }
        at = (at + 1) % INDEX.len();
    }
}

/// The rows by name, because every call looks one up. A row is in the
/// first free slot from the one its name gives.
static INDEX: [u16; 1024] = {
    let mut index = [0; 1024];
    let mut i = 0;
    while i < table::ROWS.len() {
        let mut at = slot(table::ROWS[i].prefix, table::ROWS[i].name);
        while index[at] != 0 {
            at = (at + 1) % index.len();
        }
        i += 1;
        index[at] = i as u16;
    }
    index
};

/// The hash of a name (FNV-1a), as a place in `INDEX`.
const fn slot(prefix: &str, local: &str) -> usize {
    let mut hash = 0x811c_9dc5 ^ prefix.len() as u32;
    let local = local.as_bytes();
    let mut i = 0;
    while i < local.len() {
        hash = (hash ^ local[i] as u32).wrapping_mul(0x0100_0193);
        i += 1;
    }
    ((hash ^ (hash >> 15)) % 1024) as usize
}

/// Whether XPath 4.0 has the function with this many arguments.
pub(super) fn available(uri: &str, local: &str, arity: usize) -> bool {
    row(uri, local).is_some_and(|i| {
        let row = &table::ROWS[i];
        let variadic = uri == FN_NS && local == "concat";
        arity >= row.min && (arity <= row.max || variadic)
    })
}

/// The names in signatures and bodies mean this, whatever the
/// caller's prefixes.
fn scope() -> StaticContext {
    let mut sc = StaticContext::new();
    sc.bind_namespace("output", OUTPUT_NS);
    sc
}

/// The function of this name.
pub(super) use self::dates::zone;

/// Whether the name is that of a built-in function, of any arity.
pub(crate) fn is_known(uri: &str, local: &str) -> bool {
    row(uri, local).is_some()
}

pub(super) fn find(
    uri: &str,
    local: &str,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Option<Rc<Function>>> {
    if ctx.static_ctx.xpath31 && uri != binary::BIN_NS {
        return Ok(None);
    }
    let Some(i) = row(uri, local) else { return Ok(None) };
    if let Some(f) = ctx.library.functions.borrow().get(&i) {
        return Ok(Some(f.clone()));
    }
    let row = &table::ROWS[i];
    let sc = scope();
    let mut signature = signature(row.signature)?;
    for p in &mut signature.params {
        p.ty = sc.expand_sequence_type(&p.ty)?;
    }
    signature.ret = sc.expand_sequence_type(&signature.ret)?;
    let body = match row.how {
        How::Body(text) => Some(Arc::new(parse(text)?)),
        _ => None,
    };
    let f = Rc::new(Function { row, signature, body });
    ctx.library.functions.borrow_mut().insert(i, f.clone());
    Ok(Some(f))
}

/// A labeled record type of F&O 4.0 §C, such as `fn:dateTime-record`.
pub(super) fn record_type(
    q: &QNameRef,
    ctx: &DynamicContext<'_, '_>,
) -> Option<(&'static str, Rc<ItemType>)> {
    if ctx.static_ctx.xpath31 || !q.local().ends_with("-record") {
        return None;
    }
    let name = ctx.static_ctx.resolve_element_name(q).ok()?;
    (name.as_name().uri() == FN_NS)
        .then(|| record_named(name.as_name().local_name(), ctx))?
}

pub(crate) fn is_record(uri: &str, local: &str) -> bool {
    uri == FN_NS && table::RECORDS.iter().any(|(n, _)| *n == local)
}

pub(super) fn record_named(
    local: &str,
    ctx: &DynamicContext<'_, '_>,
) -> Option<(&'static str, Rc<ItemType>)> {
    let (name, text) = table::RECORDS.iter().find(|(n, _)| *n == local)?;
    if let Some(ty) = ctx.library.records.borrow().get(name) {
        return Some((name, ty.clone()));
    }
    let ty = sequence_type(text).ok()?;
    let SequenceType::Items { item, .. } =
        scope().expand_sequence_type(&ty).ok()?
    else {
        return None;
    };
    let ty = Rc::new(item);
    ctx.library.records.borrow_mut().insert(name, ty.clone());
    Some((name, ty))
}

/// Labels a map as an instance of a built-in record type.
pub(super) fn record(
    name: &str,
    fields: impl IntoIterator<Item = (&'static str, Sequence)>,
) -> Item {
    let mut map = XdmMap::new();
    for (key, value) in fields {
        map.insert(Atomic::string(key), value);
    }
    let name = OwnedName::new(FN_NS, name);
    Item::from(map.with_label(name))
}

/// Puts keyword arguments in place. The result has no value where the
/// default applies.
pub(super) fn arrange<T>(
    qn: &OwnedName,
    args: Vec<(Option<&QNameRef>, T)>,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Vec<Option<T>>> {
    let bad = |detail: String| Error::new(ErrorCode::Xpst0017, detail);
    let q = qn.as_name();
    let f = find(q.uri(), q.local_name(), ctx)?;
    let mut out: Vec<Option<T>> = Vec::new();
    for (name, value) in args {
        let Some(name) = name else {
            out.push(Some(value));
            continue;
        };
        let key = ctx.static_ctx.resolve_attr_name(name)?;
        let local = key.as_name().local_name();
        let plain = key.as_name().uri().is_empty();
        let place = match &f {
            Some(f) => {
                f.signature.params.iter().position(|p| &*p.name == local)
            }
            // Constructor functions have one parameter, `value`.
            None if q.uri() == XS_NS && local == "value" => Some(0),
            None => None,
        };
        let place = place.filter(|_| plain).ok_or_else(|| {
            bad(format!("{} has no parameter ${local}", q.local_name()))
        })?;
        while out.len() <= place {
            out.push(None);
        }
        if out[place].replace(value).is_some() {
            return Err(bad(format!("${local} is given twice")));
        }
    }
    if let Some(f) = &f {
        for (i, p) in f.signature.params.iter().enumerate() {
            if out.get(i).is_none_or(Option::is_none) && p.default.is_none() {
                return Err(bad(format!("${} is missing", p.name)));
            }
        }
    }
    Ok(out)
}

/// The value of an omitted argument.
pub(super) fn default(
    f: &Function,
    i: usize,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    let Some(e) = &f.signature.params[i].default else {
        return Err(Error::new(ErrorCode::Xpst0017, "a missing argument"));
    };
    if let Expr::FunctionCall { name, .. } = e {
        if name.local() == "default-collation" {
            let uri = ctx.static_ctx.default_collation();
            return Ok(Sequence::from(Atomic::string(uri)));
        }
    }
    let sc = scope();
    match e {
        // These need the caller's focus.
        Expr::ContextItem | Expr::FunctionCall { .. } => {
            let mut inner = ctx.clone();
            inner.static_ctx.namespaces = sc.namespaces;
            eval_expr(e, &inner, None)
        }
        _ => eval_expr(e, &ctx.without_focus().with_static(sc), None),
    }
}

/// Runs a built-in function of XPath 4.0. `None` leaves the call to
/// the engine, with coerced arguments in `vals`.
pub(super) fn call<'d, 'g>(
    f: &Rc<Function>,
    vals: &mut Vec<Sequence>,
    ctx: &DynamicContext<'d, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Option<Result<Outcome<'d, 'g>>> {
    // Without a default, a position out of bounds is an error.
    if f.row.prefix == "array" && f.row.name == "get" && vals.len() == 2 {
        for (i, v) in vals.iter_mut().enumerate() {
            match function_conversion(v, f.param(i), ctx) {
                Ok(value) => *v = value,
                Err(e) => return Some(Err(e)),
            }
        }
        return None;
    }
    if !matches!(f.row.how, How::Engine) && f.row.name != "concat" {
        for i in vals.len()..f.signature.params.len() {
            match default(f, i, ctx) {
                Ok(v) => vals.push(v),
                Err(e) => return Some(Err(e)),
            }
        }
    }
    if !matches!(f.row.how, How::Engine) {
        // An empty function argument means the default.
        for (i, value) in vals.iter_mut().enumerate() {
            let function = value.is_empty()
                && f.signature.params.get(i).is_some_and(|p| {
                    p.default.is_some()
                        && matches!(
                            p.ty,
                            SequenceType::Items {
                                item: ItemType::Function { .. },
                                occurrence: Occurrence::ZeroOrOne,
                            }
                        )
                });
            if function {
                match default(f, i, ctx) {
                    Ok(v) => *value = v,
                    Err(e) => return Some(Err(e)),
                }
            }
        }
    }
    if ctx.context_value.is_some() && f.uses_focus(vals.len()) {
        // The engine expects one item in the focus.
        for i in vals.len()..f.signature.params.len() {
            match default(f, i, ctx) {
                Ok(v) => vals.push(v),
                Err(e) => return Some(Err(e)),
            }
        }
    }
    if matches!(f.row.how, How::Engine)
        && f.row.name != "sum"
        && !f.row.name.starts_with("adjust-")
    {
        // The engine applies the default of an argument left out.
        while vals.len() > f.row.min
            && vals.last().is_some_and(Sequence::is_empty)
            && f.signature.params.get(vals.len() - 1).is_some_and(|p| {
                p.default.is_some()
                    && matches!(
                        p.ty,
                        SequenceType::Items {
                            occurrence: Occurrence::ZeroOrOne,
                            ..
                        }
                    )
            })
            && !f.uses_focus(vals.len() - 1)
        {
            vals.pop();
        }
    }
    if f.row.name == "atomic-type-annotation" {
        let c = native::Call { vals, ctx, host };
        if let Some(res) = types::of_values(&vals[0], &c).transpose() {
            return Some(res.map(Outcome::from));
        }
    }
    for (i, v) in vals.iter_mut().enumerate() {
        match f.param(i) {
            Some(ty) if *ty == any() => {}
            Some(ty) => match function_conversion(v, Some(ty), ctx) {
                Ok(value) => *v = value,
                Err(e) => return Some(Err(e)),
            },
            None => {}
        }
    }
    match &f.body {
        Some(_) => Some(enter(f, vals, ctx)),
        None if matches!(f.row.how, How::Native) => {
            let c = native::Call { vals, ctx, host };
            Some(match tasks::start(f.row.prefix, f.row.name, true, &c) {
                Ok(Some(need)) => Ok(Outcome::Need(need)),
                Ok(None) => {
                    native::call(f.row.prefix, f.row.name, vals, ctx, host)
                        .map(Outcome::from)
                }
                Err(e) => Err(e),
            })
        }
        None => None,
    }
}

/// The context in which a function written in XPath runs.
fn enter<'d, 'g>(
    f: &Rc<Function>,
    vals: &[Sequence],
    ctx: &DynamicContext<'d, 'g>,
) -> Result<Outcome<'d, 'g>> {
    let mut inner = ctx.enter_call()?.without_focus();
    inner.static_ctx = scope();
    inner.vars = scope::Vars::default();
    for (p, v) in f.signature.params.iter().zip(vals) {
        inner.bind_var(OwnedName::new("", &p.name), v.clone());
    }
    Ok(Outcome::Body(f.clone(), Rc::new(inner)))
}

/// As [`call`], for a function that XPath 3.1 has too.
pub(super) fn engine_task(
    uri: &str,
    local: &str,
    vals: &[Sequence],
    ctx: &DynamicContext<'_, '_>,
) -> Result<Option<tasks::Need>> {
    let prefix = match uri {
        FN_NS => "fn",
        MAP_NS => "map",
        ARRAY_NS => "array",
        _ => return Ok(None),
    };
    let c = native::Call { vals, ctx, host: None };
    tasks::start(prefix, local, false, &c)
}

fn any() -> SequenceType {
    SequenceType::Items {
        item: ItemType::AnyItem,
        occurrence: Occurrence::ZeroOrMore,
    }
}

/// `map(xs:string, xs:string)`.
pub(super) fn map_of_strings() -> SequenceType {
    let string = || {
        ItemType::Atomic(QNameRef::Braced {
            uri: XS_NS.into(),
            local: "string".into(),
        })
    };
    let one = |item| SequenceType::Items { item, occurrence: Occurrence::One };
    one(ItemType::Map {
        key: Box::new(string()),
        value: Box::new(one(string())),
    })
}

/// Checks a map of options against their names and types.
/// A sequence type of the function library, with its names resolved.
pub(super) fn sequence_type_of(text: &str) -> Result<SequenceType> {
    scope().expand_sequence_type(&sequence_type(text)?)
}

pub(crate) fn checked_options(
    given: &XdmMap,
    spec: &[(&'static str, &str)],
    ctx: &DynamicContext<'_, '_>,
) -> Result<XdmMap> {
    native::options(given, spec, ctx).map(|o| o.into_map())
}
