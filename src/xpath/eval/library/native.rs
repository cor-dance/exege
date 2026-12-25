// Functions of F&O 4.0 written in Rust.
//
// Each gets every argument in place: `library::call` has filled in the
// defaults and coerced the values, so an argument here has the type
// that its signature gives. Function arguments take as many arguments
// as the signature says, whatever the caller supplied.
use super::*;

type Host<'a, 'g> = Option<&'a dyn HostFunctions<'g>>;

pub(super) struct Call<'a, 'd, 'g> {
    pub(super) vals: &'a [Sequence],
    pub(super) ctx: &'a DynamicContext<'d, 'g>,
    pub(super) host: Host<'a, 'g>,
}

pub(super) fn truth(b: bool) -> Sequence {
    Sequence::from(Atomic::boolean(b))
}

pub(super) fn number(n: usize) -> Sequence {
    Sequence::from(Atomic::integer(n as i64))
}

pub(super) fn text(s: &str) -> Sequence {
    Sequence::from(Atomic::string(s))
}

pub(super) fn array(members: Vec<Sequence>) -> Sequence {
    Sequence::one(Item::from(XdmArray::from_members(members)))
}

fn outside(what: &str) -> Error {
    Error::new(ErrorCode::Foay0001, format!("{what} is out of bounds"))
}

impl<'g> Call<'_, '_, 'g> {
    /// The value of an optional string argument.
    pub(super) fn string(&self, i: usize) -> Option<String> {
        match self.vals.get(i)?.first()? {
            Item::Atomic(a) => Some(a.to_xpath_string()),
            _ => None,
        }
    }

    pub(super) fn atomic(&self, i: usize) -> Option<&Atomic> {
        self.vals.get(i)?.first()?.as_atomic()
    }

    /// The value of an optional integer argument. One that does not
    /// fit in 64 bits becomes the nearest that does.
    pub(super) fn integer(&self, i: usize) -> Option<i64> {
        let Atomic::Integer(n) = self.atomic(i)? else { return None };
        Some(n.as_i64().unwrap_or_else(|| {
            if n.to_string().starts_with('-') { i64::MIN } else { i64::MAX }
        }))
    }

    pub(super) fn collation(&self, i: usize) -> Result<collation::Collation> {
        match self.string(i) {
            Some(_) => collation::resolve_arg(&self.vals[i], self.ctx),
            None => collation::Collation::resolve(
                self.ctx.static_ctx.default_collation(),
            ),
        }
    }

    /// Calls the function in argument `i`.
    pub(super) fn apply(
        &self,
        i: usize,
        args: &[Sequence],
    ) -> Result<Sequence> {
        let f = single_item(&self.vals[i])?;
        eval_call_item(f, args, self.ctx, self.host)
    }

    /// Calls a predicate in argument `i`. No value counts as false.
    fn test(&self, i: usize, args: &[Sequence]) -> Result<bool> {
        let result = self.apply(i, args)?;
        predicate_value(&result, self.ctx)
    }

    /// Runs the engine's own code for a function.
    pub(super) fn engine(&self, name: &str, n: usize) -> Result<Sequence> {
        let (uri, local) = match name.split_once(':') {
            Some(("map", local)) => (MAP_NS, local),
            Some((_, local)) => (ARRAY_NS, local),
            None => (FN_NS, name),
        };
        let name = OwnedName::new(uri, local);
        eval_engine_call(&name, &self.vals[..n], self.ctx, self.host)
    }

    /// Evaluates an expression with these variables.
    pub(super) fn expression(
        &self,
        text: &str,
        vars: &[(&str, Sequence)],
    ) -> Result<Sequence> {
        let mut inner = self.ctx.enter_call()?.without_focus();
        inner.static_ctx = scope();
        inner.vars = scope::Vars::default();
        for (name, value) in vars {
            inner.bind_var(OwnedName::new("", name), value.clone());
        }
        eval_expr(&parse(text)?, &inner, self.host)
    }

    pub(super) fn members(&self, i: usize) -> Result<&[Sequence]> {
        Ok(single_array(&self.vals[i])?.members())
    }

    /// The options in the map argument `i`, each coerced to its type.
    /// `spec` has a name, type and value for each option.
    pub(super) fn options(
        &self,
        i: usize,
        spec: &[(&'static str, &str)],
    ) -> Result<Options> {
        let given = match self.vals.get(i).and_then(Sequence::first) {
            Some(Item::Map(m)) => m.clone(),
            _ => Default::default(),
        };
        options(&given, spec, self.ctx)
    }
}

/// Options by name. An option that was not given is absent.
pub(super) struct Options(BTreeMap<&'static str, Sequence>);

impl Options {
    /// The options given a value, as a map.
    pub(super) fn into_map(self) -> XdmMap {
        let mut map = XdmMap::new();
        for (key, value) in self.0 {
            if !value.is_empty() {
                map.insert(Atomic::string(key), value);
            }
        }
        map
    }

    pub(super) fn get(&self, name: &str) -> Option<&Sequence> {
        self.0.get(name)
    }

    pub(super) fn boolean(&self, name: &str, default: bool) -> bool {
        match self.get(name).and_then(Sequence::first) {
            Some(Item::Atomic(Atomic::Boolean(b))) => *b,
            _ => default,
        }
    }

    pub(super) fn string(&self, name: &str) -> Option<String> {
        let a = self.get(name)?.first()?.as_atomic()?;
        Some(a.to_xpath_string())
    }

    pub(super) fn item(&self, name: &str) -> Option<&Item> {
        self.get(name)?.first()
    }
}

/// Applies the option parameter conventions (F&O 4.0 §1.7).
pub(super) fn options(
    given: &XdmMap,
    spec: &[(&'static str, &str)],
    ctx: &DynamicContext<'_, '_>,
) -> Result<Options> {
    let bad = |m: String| Error::new(ErrorCode::Xpty0004, m);
    let mut out = BTreeMap::new();
    for (key, value) in given.entries() {
        if let Atomic::QName(q) = key {
            if !q.as_name().uri().is_empty() {
                continue;
            }
        }
        let known =
            spec.iter().find(|(n, _)| key.same_key(&Atomic::string(n)));
        let Some((name, ty)) = known else {
            return Err(bad(format!(
                "unknown option '{}'",
                key.to_xpath_string()
            )));
        };
        let sc = scope();
        let ty = sc.expand_sequence_type(&sequence_type(ty)?)?;
        let value = coerce::sequence(value, &ty, ctx)?;
        out.insert(*name, value);
    }
    Ok(Options(out))
}

pub(super) fn call<'g>(
    prefix: &str,
    name: &str,
    vals: &[Sequence],
    ctx: &DynamicContext<'_, 'g>,
    host: Host<'_, 'g>,
) -> Result<Sequence> {
    let c = Call { vals, ctx, host };
    match prefix {
        "bin" => binary::call(name, &c),
        #[cfg(all(feature = "std", not(target_os = "unknown")))]
        "file" => file::call(name, &c),
        "map" => map(name, &c),
        "array" => arrays(name, &c),
        _ => functions(name, &c),
    }
}

fn functions(name: &str, c: &Call<'_, '_, '_>) -> Result<Sequence> {
    let vals = c.vals;
    match name {
        "innermost"
        | "outermost"
        | "distinct-ordered-nodes"
        | "has-children"
            if vals[0].iter().any(|i| matches!(i, Item::JNode(_))) =>
        {
            let e = match name {
                "innermost" => "$n except $n/ancestor::node()",
                "outermost" => "$n[not(ancestor::node() intersect $n)]/.",
                "has-children" => "exists($n/child::node())",
                _ => "$n | ()",
            };
            c.expression(e, &[("n", vals[0].clone())])
        }
        "innermost"
        | "outermost"
        | "distinct-ordered-nodes"
        | "has-children" => c.engine(name, 1),
        "generate-id" => match vals[0].first() {
            None => Ok(text("")),
            Some(Item::JNode(n)) => Ok(text(&n.id())),
            _ => c.engine(name, 1),
        },
        "string-length" => {
            let n = c.string(0).unwrap_or_default().chars().count();
            Ok(number(n))
        }
        "normalize-space" => {
            let s = c.string(0).unwrap_or_default();
            let words: Vec<&str> = s
                .split(super::strings::is_space)
                .filter(|w| !w.is_empty())
                .collect();
            Ok(text(&words.join(" ")))
        }
        "index-of" => {
            let col = c.collation(2)?;
            let Some(target) = c.atomic(1) else {
                return Ok(Sequence::empty());
            };
            Ok(vals[0]
                .iter()
                .enumerate()
                .filter(|(_, i)| {
                    i.as_atomic()
                        .is_some_and(|a| contextually_equal(a, target, &col))
                })
                .flat_map(|(i, _)| number(i + 1))
                .collect())
        }
        "distinct-values" => {
            let col = c.collation(1)?;
            let mut seen: BTreeMap<_, Vec<&Atomic>> = BTreeMap::new();
            let mut out = Sequence::empty();
            for a in vals[0].iter().filter_map(Item::as_atomic) {
                let seen = seen.entry(equality_hash(a, &col)).or_default();
                if !seen.iter().any(|b| contextually_equal(a, b, &col)) {
                    seen.push(a);
                    out.push(Item::from(a.clone()));
                }
            }
            Ok(out)
        }
        "timezone-from-dateTime" => match c.atomic(0) {
            Some(Atomic::DateTime(dt)) => match dt.tz_minutes {
                Some(tz) => timezone::offset(tz),
                None => Ok(Sequence::empty()),
            },
            _ => Ok(Sequence::empty()),
        },
        "compare" => match (c.atomic(0), c.atomic(1)) {
            (Some(a), Some(b)) => {
                let order = total_order(a, b, &c.collation(2)?)?;
                Ok(Sequence::from(Atomic::integer(order as i64)))
            }
            _ => Ok(Sequence::empty()),
        },
        "atomic-equal" => Ok(truth(match (c.atomic(0), c.atomic(1)) {
            (Some(a), Some(b)) => a.same_key(b),
            _ => false,
        })),
        "is-NaN" => Ok(truth(
            matches!(c.atomic(0), Some(Atomic::Float(f)) if f.is_nan())
                || matches!(c.atomic(0), Some(Atomic::Double(f)) if f.is_nan()),
        )),
        "concat" => {
            let mut out = String::new();
            for v in vals.iter().flat_map(Sequence::iter) {
                out.push_str(&c.ctx.item_string(v)?);
            }
            Ok(text(&out))
        }
        "string-join" => {
            let separator = c.string(1).unwrap_or_default();
            let mut out = String::new();
            for (i, v) in vals[0].iter().enumerate() {
                if i > 0 {
                    out.push_str(&separator);
                }
                out.push_str(&c.ctx.item_string(v)?);
            }
            Ok(text(&out))
        }
        "round" => {
            let Some(a) = c.atomic(0) else { return Ok(Sequence::empty()) };
            let mode = c.string(2);
            let mode = mode.as_deref().unwrap_or("half-to-ceiling");
            numeric::round(a, c.integer(1).unwrap_or(0), mode)
                .map(Sequence::from)
        }
        "divide-decimals" => {
            let (value, by) = (c.atomic(0).unwrap(), c.atomic(1).unwrap());
            let places = c.integer(2).unwrap_or(0);
            let (quotient, rest) = numeric::divide(value, by, places)?;
            Ok(Sequence::one(record(
                "division-record",
                [("quotient", quotient.into()), ("remainder", rest.into())],
            )))
        }

        "for-each" => {
            let mut out = Sequence::empty();
            for (i, it) in vals[0].iter().enumerate() {
                let args = [Sequence::one(it.clone()), number(i + 1)];
                out = out.concat(c.apply(1, &args)?);
            }
            Ok(out)
        }
        "filter" | "take-while" => {
            let mut out = Sequence::empty();
            for (i, it) in vals[0].iter().enumerate() {
                let args = [Sequence::one(it.clone()), number(i + 1)];
                if c.test(1, &args)? {
                    out.push(it.clone());
                } else if name == "take-while" {
                    break;
                }
            }
            Ok(out)
        }
        "for-each-pair" => {
            let mut out = Sequence::empty();
            let pairs = vals[0].iter().zip(vals[1].iter());
            for (i, (x, y)) in pairs.enumerate() {
                let args = [
                    Sequence::one(x.clone()),
                    Sequence::one(y.clone()),
                    number(i + 1),
                ];
                out = out.concat(c.apply(2, &args)?);
            }
            Ok(out)
        }
        "remove" => {
            let drop = positions(&vals[1]);
            Ok(vals[0]
                .iter()
                .enumerate()
                .filter(|(i, _)| !drop.contains(&(*i as i64 + 1)))
                .map(|(_, it)| it.clone())
                .collect())
        }
        "insert-before" => {
            let at = c.integer(1).unwrap_or(1).max(1) - 1;
            let at = (at as usize).min(vals[0].len());
            Ok(vals[0]
                .iter()
                .take(at)
                .chain(vals[2].iter())
                .chain(vals[0].iter().skip(at))
                .cloned()
                .collect())
        }
        "insert-separator" => {
            let mut out = Vec::new();
            for (i, it) in vals[0].iter().enumerate() {
                if i > 0 {
                    out.extend(vals[1].iter().cloned());
                }
                out.push(it.clone());
            }
            Ok(out.into_iter().collect())
        }
        "replicate" => {
            let n = c.integer(1).unwrap_or(0).max(0);
            let size = (vals[0].len() as i64).saturating_mul(n);
            if size > c.ctx.max_sequence_len as i64 {
                return Err(Error::new(
                    ErrorCode::LimitExceeded,
                    "the sequence is too long",
                ));
            }
            Ok((0..n).flat_map(|_| vals[0].iter().cloned()).collect())
        }
        "slice" => {
            let picked = slice(vals[0].len(), c)?;
            let items: Vec<Item> = vals[0].iter().cloned().collect();
            Ok(picked.into_iter().map(|i| items[i].clone()).collect())
        }
        "duplicate-values" => {
            let col = c.collation(1)?;
            // Values are found by hash if they have one.
            let mut seen: BTreeMap<_, Vec<(Item, bool)>> = BTreeMap::new();
            let mut out = Sequence::empty();
            for it in vals[0].iter() {
                let Item::Atomic(a) = it else { continue };
                let seen = seen.entry(equality_hash(a, &col)).or_default();
                let known = seen.iter_mut().find(|(s, _)| {
                    matches!(s, Item::Atomic(b)
                        if contextually_equal(a, b, &col))
                });
                match known {
                    Some((_, true)) => {}
                    Some((_, reported)) => {
                        *reported = true;
                        out.push(it.clone());
                    }
                    None => seen.push((it.clone(), false)),
                }
            }
            Ok(out)
        }
        "all-equal" | "all-different" => {
            let col = c.collation(1)?;
            let atoms: Vec<&Atomic> =
                vals[0].iter().filter_map(Item::as_atomic).collect();
            let equal =
                |a: &Atomic, b: &Atomic| contextually_equal(a, b, &col);
            Ok(truth(if name == "all-equal" {
                atoms.windows(2).all(|w| equal(w[0], w[1]))
            } else {
                let mut seen: BTreeMap<_, Vec<&Atomic>> = BTreeMap::new();
                atoms.iter().all(|a| {
                    let seen = seen.entry(equality_hash(a, &col)).or_default();
                    let new = !seen.iter().any(|b| equal(a, b));
                    seen.push(a);
                    new
                })
            }))
        }
        "min" | "max" => extremum(name, c),
        "highest" | "lowest" => {
            let col = c.collation(1)?;
            let mut keyed = Vec::new();
            for it in vals[0].iter() {
                let mut key = Vec::new();
                for k in c.apply(2, &[Sequence::one(it.clone())])?.iter() {
                    if let Item::Atomic(a) = k {
                        key.push(match a {
                            Atomic::UntypedAtomic(_) => {
                                Atomic::double(a.to_f64()?)
                            }
                            a => a.clone(),
                        });
                    }
                }
                keyed.push((key, it));
            }
            let mut out: Vec<(&Vec<Atomic>, &Item)> = Vec::new();
            for (key, it) in &keyed {
                let order = match out.first() {
                    None => Ordering::Equal,
                    Some((best, _)) => key_order(key, best, &col)?,
                };
                match order {
                    Ordering::Equal => out.push((key, it)),
                    o if (o == Ordering::Greater) == (name == "highest") => {
                        out = vec![(key, it)];
                    }
                    _ => {}
                }
            }
            Ok(out.into_iter().map(|(_, it)| it.clone()).collect())
        }
        "sort" | "sort-by" => {
            let keys = if name == "sort" {
                vec![SortKey {
                    collation: c.collation(1)?,
                    key: vals[2].first().cloned(),
                    descending: false,
                }]
            } else {
                sort_keys_of(c, 1)?
            };
            let items: Vec<Sequence> =
                vals[0].iter().cloned().map(Sequence::one).collect();
            Ok(sort(items, &keys, c)?
                .into_iter()
                .flat_map(Sequence::into_iter)
                .collect())
        }
        "sort-with" => {
            let items = vals[0].iter().cloned().map(Sequence::one).collect();
            Ok(sort_with(items, &vals[1], c)?
                .into_iter()
                .flat_map(Sequence::into_iter)
                .collect())
        }
        "partition" => {
            let mut out: Vec<Sequence> = Vec::new();
            let mut now = Sequence::empty();
            for (i, it) in vals[0].iter().enumerate() {
                let one = Sequence::one(it.clone());
                if i > 0 && c.test(1, &[now.clone(), one, number(i + 1)])? {
                    out.push(core::mem::take(&mut now));
                }
                now.push(it.clone());
            }
            if !now.is_empty() {
                out.push(now);
            }
            let each =
                |m: Sequence| m.into_iter().map(Sequence::one).collect();
            Ok(out.into_iter().flat_map(|m| array(each(m))).collect())
        }
        "scan" => {
            let mut now = vals[1].clone();
            let mut out = Vec::new();
            for (i, it) in vals[0].iter().enumerate() {
                let it = Sequence::one(it.clone());
                now = c.apply(2, &[now, it, number(i + 1)])?;
                out.push(now.clone());
            }
            let mut all = vec![vals[1].clone()];
            all.extend(out);
            Ok(all.into_iter().flat_map(|m| array(vec![m])).collect())
        }
        "while-do" | "do-until" => {
            let mut now = vals[0].clone();
            let mut i = 1;
            loop {
                if name == "while-do" {
                    if !c.test(1, &[now.clone(), number(i)])? {
                        return Ok(now);
                    }
                    now = c.apply(2, &[now, number(i)])?;
                } else {
                    now = c.apply(1, &[now, number(i)])?;
                    if c.test(2, &[now.clone(), number(i)])? {
                        return Ok(now);
                    }
                }
                i += 1;
            }
        }
        "transitive-closure" => {
            let mut found: Vec<Item> = Vec::new();
            let mut next: Vec<Item> = vals[0].iter().cloned().collect();
            while !next.is_empty() {
                let mut fresh = Vec::new();
                for node in next {
                    for it in c.apply(1, &[Sequence::one(node)])?.iter() {
                        let known = found.iter().any(|f| {
                            jnode::compare(f, it, c.ctx)
                                .is_ok_and(Ordering::is_eq)
                        });
                        if !known {
                            found.push(it.clone());
                            fresh.push(it.clone());
                        }
                    }
                }
                next = fresh;
            }
            Ok(jnode::sort(found, c.ctx))
        }
        "partial-apply" => {
            let target = single_item(&vals[0])?;
            let arity = item_function_arity(target)?;
            let bindings = single_map(&vals[1])?;
            let mut bound = vec![None; arity];
            let library = match target {
                Item::Function(f) => match f.downcast_ref::<Callable>() {
                    Some(Callable::Named { name, .. }) => {
                        let q = name.as_name();
                        library::find(q.uri(), q.local_name(), c.ctx)?
                    }
                    _ => None,
                },
                _ => None,
            };
            for (i, slot) in bound.iter_mut().enumerate() {
                let at = Atomic::integer(i as i64 + 1);
                let ty = library.as_ref().and_then(|f| f.param(i));
                *slot = bindings
                    .get(&at)
                    .map(|v| function_conversion(v, ty, c.ctx))
                    .transpose()?;
            }
            let open = bound.iter().filter(|b| b.is_none()).count();
            if open == arity {
                return Ok(vals[0].clone());
            }
            let target = target.clone();
            Ok(Sequence::one(Item::Function(XdmFunction::new(
                None,
                open,
                Callable::Partial { target, bound },
            ))))
        }
        "op" => {
            const OPS: &str = " , and or + - * div idiv mod = < <= > >= != \
                eq lt le gt ge ne << >> precedes follows precedes-or-is \
                follows-or-is is is-not || | union except intersect to \
                otherwise but-with ";
            let op = c.string(0).unwrap_or_default();
            let word = op.replace("but with", "but-with");
            if word.contains(' ') || !OPS.contains(&format!(" {word} ")) {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    format!("'{op}' is not an operator"),
                ));
            }
            c.expression(&format!("fn($x, $y) {{ $x {op} $y }}"), &[])
        }
        "generate" => {
            let mut now = vals[0].clone();
            let mut out = Sequence::empty();
            while !now.is_empty() {
                now.iter().for_each(|i| out.push(i.clone()));
                now = c.apply(1, &[now, number(out.len())])?;
                if out.len() > c.ctx.max_sequence_len {
                    return Err(Error::new(
                        ErrorCode::LimitExceeded,
                        "the sequence is too long",
                    ));
                }
            }
            Ok(out)
        }
        "jtree" => {
            Ok(Sequence::one(Item::JNode(JNode::root(vals[0].clone()))))
        }
        "jkey" => Ok(match vals[0].first() {
            Some(Item::JNode(n)) => {
                n.key().cloned().map(Sequence::from).unwrap_or_default()
            }
            _ => Sequence::empty(),
        }),
        "jvalue" => Ok(match vals[0].first() {
            Some(Item::JNode(n)) => n.value().clone(),
            _ => vals[0].clone(),
        }),
        "root" => match vals[0].first() {
            Some(Item::JNode(n)) => {
                Ok(Sequence::one(Item::JNode(jnode::root(n))))
            }
            _ => c.engine("root", 1),
        },
        "message" => {
            if let Some(result) = c.host.and_then(|h| {
                let name = OwnedName::new(FN_NS, "trace");
                h.call(&name, vals, c.ctx)
            }) {
                result?;
            }
            Ok(Sequence::empty())
        }
        "function-annotations" => {
            super::super::function_annotations(single_item(&vals[0])?, c.ctx)
        }
        "location" => Ok(Sequence::empty()),
        "deep-equal" => deep_equal::call(c),
        "update" => update::call(c),
        "path" => update::path(c),
        "replace" | "matching-segments" | "regex" => regexes::call(name, c),
        "format-date" | "format-dateTime" | "format-time" => c.engine(name, 5),
        "seconds" | "parts-of-dateTime" | "build-dateTime"
        | "civil-timezone" | "days-in-month" => dates::call(name, c),
        "parse-uri" | "build-uri" => uris::call(name, c),
        "parse-csv" | "csv-doc" | "csv-to-xml" => csv::call(name, c),
        "element-to-map" | "element-to-map-plan" | "map-to-element" => {
            elements::call(name, c)
        }
        "schema-type"
        | "atomic-type-annotation"
        | "node-type-annotation"
        | "type-of" => types::call(name, c),
        "hash" => hash::call(c),
        "doc"
        | "doc-available"
        | "collection"
        | "uri-collection"
        | "parse-xml"
        | "parse-xml-fragment"
        | "unparsed-text"
        | "unparsed-text-lines"
        | "unparsed-text-available"
        | "unparsed-binary"
        | "json-doc"
        | "parse-html"
        | "html-doc"
        | "xsd-validator"
        | "invisible-xml"
        | "system-properties" => resources::call(name, c),
        _ => strings::call(name, c),
    }
}

fn positions(seq: &Sequence) -> Vec<i64> {
    seq.iter()
        .filter_map(|i| match i {
            Item::Atomic(Atomic::Integer(n)) => n.as_i64(),
            _ => None,
        })
        .collect()
}

/// Which of `n` items `slice` takes, from 0 (F&O 4.0 fn:slice).
fn slice(n: usize, c: &Call<'_, '_, '_>) -> Result<Vec<usize>> {
    let n = n as i128;
    let whole = |i: usize| i128::from(c.integer(i).unwrap_or(0));
    let step = whole(3);
    let default_step = if step == 0 { None } else { Some(step) };
    let from_end = |v: i128| if v < 0 { n + v + 1 } else { v };
    let (s, e) = (whole(1), whole(2));
    let start = if s != 0 {
        from_end(s)
    } else if default_step.is_some_and(|s| s < 0) {
        n
    } else {
        1
    };
    let end = if e != 0 {
        from_end(e)
    } else if default_step.is_some_and(|s| s < 0) {
        1
    } else {
        n
    };
    let step = default_step.unwrap_or(if end >= start { 1 } else { -1 });
    let mut out = Vec::new();
    // Jump to the first position in range.
    let mut at = start;
    if step > 0 && at < 1 {
        at += (1 - at + step - 1) / step * step;
    }
    if step < 0 && at > n {
        at += (at - n + (-step) - 1) / (-step) * step;
    }
    while (step > 0 && at <= end.min(n)) || (step < 0 && at >= end.max(1)) {
        if (1..=n).contains(&at) {
            out.push((at - 1) as usize);
        }
        at += step;
    }
    Ok(out)
}

/// The order of `fn:compare` (F&O 4.0 §2.2.1).
pub(in crate::xpath::eval) fn total_order(
    a: &Atomic,
    b: &Atomic,
    col: &collation::Collation,
) -> Result<Ordering> {
    use Atomic::*;
    let bytes = |a: &Atomic| match a {
        HexBinary(b) | Base64Binary(b) => Some(b.clone()),
        _ => None,
    };
    Ok(match (a, b) {
        (
            UntypedAtomic(x) | String(x) | DerivedString(x, _) | AnyUri(x),
            UntypedAtomic(y) | String(y) | DerivedString(y, _) | AnyUri(y),
        ) => col.compare(x, y),
        (x, y)
            if x.atomic_type().is_numeric()
                && y.atomic_type().is_numeric() =>
        {
            numeric::total(x, y)?
        }
        (Duration(x), Duration(y)) => {
            let months = |d: &crate::xdm::Duration| {
                let m = i128::from(d.months);
                if d.negative { -m } else { m }
            };
            let nanos = |d: &crate::xdm::Duration| {
                let mut d = *d;
                d.months = 0;
                d.to_signed_nanos().unwrap_or(0)
            };
            months(x).cmp(&months(y)).then(nanos(x).cmp(&nanos(y)))
        }
        (HexBinary(_) | Base64Binary(_), HexBinary(_) | Base64Binary(_)) => {
            bytes(a).cmp(&bytes(b))
        }
        (UntypedAtomic(_) | String(_) | DerivedString(..) | AnyUri(_), _)
        | (_, UntypedAtomic(_) | String(_) | DerivedString(..) | AnyUri(_)) => {
            return Err(Error::new(
                ErrorCode::Xpty0004,
                "the values cannot be compared",
            ));
        }
        _ => compare_atomic(a, b, false)?.unwrap_or(Ordering::Equal),
    })
}

/// A number that equal values share. Values with none may be equal in
/// ways it does not cover, such as times in different zones.
fn equality_hash(a: &Atomic, col: &collation::Collation) -> Option<u64> {
    if a.atomic_type().is_numeric() {
        // Equal numbers of any two types round to one float.
        return Some(match a.to_f64().ok()? as f32 {
            n if n.is_nan() => u64::from(f32::NAN.to_bits()),
            n => u64::from((n + 0.0).to_bits()),
        });
    }
    let text = matches!(
        a,
        Atomic::String(_)
            | Atomic::DerivedString(..)
            | Atomic::UntypedAtomic(_)
            | Atomic::AnyUri(_)
    );
    (text && matches!(col, collation::Collation::Codepoint))
        .then(|| crate::xdm::map::key_hash(a))
}

/// Whether two values are the same for `distinct-values`.
fn contextually_equal(
    a: &Atomic,
    b: &Atomic,
    col: &collation::Collation,
) -> bool {
    total_order(a, b, col).is_ok_and(Ordering::is_eq)
}

pub(super) fn key_order(
    a: &[Atomic],
    b: &[Atomic],
    col: &collation::Collation,
) -> Result<Ordering> {
    for (x, y) in a.iter().zip(b) {
        let order = total_order(x, y, col)?;
        if order != Ordering::Equal {
            return Ok(order);
        }
    }
    Ok(a.len().cmp(&b.len()))
}

fn extremum(name: &str, c: &Call<'_, '_, '_>) -> Result<Sequence> {
    let bad = || Error::new(ErrorCode::Forg0006, "values of different types");
    let col = c.collation(1)?;
    let mut best: Option<Atomic> = None;
    let nan = |a: &Atomic| {
        a.atomic_type().is_numeric() && a.to_f64().is_ok_and(f64::is_nan)
    };
    for a in c.vals[0].iter().filter_map(Item::as_atomic) {
        if best.as_ref().is_some_and(nan) {
            break;
        }
        let a = match a {
            Atomic::UntypedAtomic(_) => Atomic::double(a.to_f64()?),
            a => a.clone(),
        };
        best = Some(match best {
            None => a,
            Some(_) if nan(&a) => a,
            Some(b) => {
                let order = total_order(&a, &b, &col).map_err(|_| bad())?;
                let better = if name == "max" {
                    order == Ordering::Greater
                } else {
                    order == Ordering::Less
                };
                if better { a } else { b }
            }
        });
    }
    Ok(best.map(Sequence::from).unwrap_or_default())
}

pub(super) struct SortKey {
    collation: collation::Collation,
    key: Option<Item>,
    descending: bool,
}

/// The sort keys in argument `i`, which are `fn:sort-key-record`s.
fn sort_keys_of(c: &Call<'_, '_, '_>, i: usize) -> Result<Vec<SortKey>> {
    let field = |m: &XdmMap, name: &str| {
        m.get(&Atomic::string(name)).and_then(Sequence::first).cloned()
    };
    let mut keys = Vec::new();
    for it in c.vals[i].iter() {
        let Item::Map(m) = it else { continue };
        let order = field(m, "order");
        let collation = match field(m, "collation") {
            Some(uri) => collation::resolve_arg(&Sequence::one(uri), c.ctx)?,
            None => collation::Collation::resolve(
                c.ctx.static_ctx.default_collation(),
            )?,
        };
        keys.push(SortKey {
            collation,
            key: field(m, "key"),
            descending: matches!(order, Some(Item::Atomic(a))
                if a.to_xpath_string() == "descending"),
        });
    }
    if keys.is_empty() {
        keys.push(SortKey {
            collation: c.collation(usize::MAX)?,
            key: None,
            descending: false,
        });
    }
    Ok(keys)
}

fn sort(
    items: Vec<Sequence>,
    keys: &[SortKey],
    c: &Call<'_, '_, '_>,
) -> Result<Vec<Sequence>> {
    let value = |k: &SortKey, it: &Sequence| match &k.key {
        Some(f) => eval_call_item(f, core::slice::from_ref(it), c.ctx, c.host),
        None => Ok(it.clone()),
    };
    let atoms =
        |v: &Sequence| c.ctx.docs.atomize_sequence(v, c.ctx.atomization);
    let mut keyed = Vec::with_capacity(items.len());
    if let [k] = keys {
        let mut values = Vec::with_capacity(items.len());
        for it in &items {
            values.push(value(k, it)?);
        }
        let items = match sort_plain(&values, items, k) {
            Ok(sorted) => return Ok(sorted),
            Err(items) => items,
        };
        for (v, it) in values.iter().zip(items) {
            keyed.push((vec![atoms(v)?], it));
        }
    } else {
        for it in items {
            let mut values = Vec::with_capacity(keys.len());
            for k in keys {
                values.push(atoms(&value(k, &it)?)?);
            }
            keyed.push((values, it));
        }
    }
    let sorted = merge_sort(keyed, &mut |(a, _), (b, _)| {
        for ((x, y), k) in a.iter().zip(b).zip(keys) {
            let order = key_order(x, y, &k.collation)?;
            let order = if k.descending { order.reverse() } else { order };
            if order != Ordering::Equal {
                return Ok(order);
            }
        }
        Ok(Ordering::Equal)
    })?;
    Ok(sorted.into_iter().map(|(_, it)| it).collect())
}

fn sort_with(
    items: Vec<Sequence>,
    comparators: &Sequence,
    c: &Call<'_, '_, '_>,
) -> Result<Vec<Sequence>> {
    merge_sort(items, &mut |a, b| {
        for f in comparators.iter() {
            let v = eval_call_item(f, &[a.clone(), b.clone()], c.ctx, c.host)?;
            let order = total_order(
                &single_atomic(&v, c.ctx)?,
                &Atomic::integer(0),
                &collation::Collation::Codepoint,
            )?;
            if order != Ordering::Equal {
                return Ok(order);
            }
        }
        Ok(Ordering::Equal)
    })
}

/// Sorts by keys that are all small integers, or all strings compared
/// by codepoint. These have a total order that cannot fail, which
/// `sort_by` needs. Other keys give the items back.
fn sort_plain(
    values: &[Sequence],
    items: Vec<Sequence>,
    key: &SortKey,
) -> core::result::Result<Vec<Sequence>, Vec<Sequence>> {
    fn by<K: Ord>(
        keys: Vec<K>,
        items: Vec<Sequence>,
        descending: bool,
    ) -> Vec<Sequence> {
        let mut keyed: Vec<_> = keys.into_iter().zip(items).collect();
        keyed.sort_by(
            |(a, _), (b, _)| {
                if descending { b.cmp(a) } else { a.cmp(b) }
            },
        );
        keyed.into_iter().map(|(_, it)| it).collect()
    }
    fn one(v: &Sequence) -> Option<&Atomic> {
        v.first().filter(|_| v.len() == 1)?.as_atomic()
    }
    let ints: Option<Vec<i64>> = values
        .iter()
        .map(|v| match one(v)? {
            Atomic::Integer(n) => n.as_i64(),
            _ => None,
        })
        .collect();
    if let Some(ints) = ints {
        return Ok(by(ints, items, key.descending));
    }
    if !matches!(key.collation, collation::Collation::Codepoint) {
        return Err(items);
    }
    let texts: Option<Vec<&str>> = values
        .iter()
        .map(|v| match one(v)? {
            Atomic::String(s) | Atomic::UntypedAtomic(s) => Some(&**s),
            _ => None,
        })
        .collect();
    match texts {
        Some(texts) => Ok(by(texts, items, key.descending)),
        None => Err(items),
    }
}

/// A stable sort whose comparison may fail, or be no total order.
pub(super) fn merge_sort<T>(
    items: Vec<T>,
    compare: &mut dyn FnMut(&T, &T) -> Result<Ordering>,
) -> Result<Vec<T>> {
    let n = items.len();
    let mut from: Vec<usize> = (0..n).collect();
    let mut to = Vec::with_capacity(n);
    let mut width = 1;
    while width < n {
        to.clear();
        for run in from.chunks(2 * width) {
            let (mut a, mut b) = run.split_at(width.min(run.len()));
            while let ([x, left @ ..], [y, right @ ..]) = (a, b) {
                if compare(&items[*x], &items[*y])? == Ordering::Greater {
                    to.push(*y);
                    b = right;
                } else {
                    to.push(*x);
                    a = left;
                }
            }
            to.extend_from_slice(a);
            to.extend_from_slice(b);
        }
        core::mem::swap(&mut from, &mut to);
        width *= 2;
    }
    let mut items: Vec<Option<T>> = items.into_iter().map(Some).collect();
    Ok(from.into_iter().filter_map(|i| items[i].take()).collect())
}

fn map(name: &str, c: &Call<'_, '_, '_>) -> Result<Sequence> {
    let vals = c.vals;
    match name {
        "get" => {
            let map = single_map(&vals[0])?;
            let key = single_atomic(&vals[1], c.ctx)?;
            Ok(map.get(&key).unwrap_or(&vals[2]).clone())
        }
        "for-each" | "filter" => {
            let mut out = Sequence::empty();
            let mut kept = XdmMap::new();
            let map = single_map(&vals[0])?;
            for (i, (k, v)) in map.entries().iter().enumerate() {
                let args =
                    [Sequence::from(k.clone()), v.clone(), number(i + 1)];
                if name == "for-each" {
                    out = out.concat(c.apply(1, &args)?);
                } else if c.test(1, &args)? {
                    kept.insert(k.clone(), v.clone());
                }
            }
            Ok(if name == "for-each" {
                out
            } else {
                Sequence::one(Item::from(kept))
            })
        }
        "build" => {
            let mut entries = Vec::new();
            for (i, it) in vals[0].iter().enumerate() {
                let args = [Sequence::one(it.clone()), number(i + 1)];
                let value = c.apply(2, &args)?;
                for key in c.apply(1, &args)?.iter() {
                    entries.push((
                        single_atomic(&Sequence::one(key.clone()), c.ctx)?,
                        value.clone(),
                    ));
                }
            }
            combine(entries, 3, "combine", c)
        }
        "merge" => {
            let mut entries = Vec::new();
            for it in vals[0].iter() {
                if let Item::Map(m) = it {
                    entries.extend(m.entries().iter().cloned());
                }
            }
            combine(entries, 1, "use-first", c)
        }
        _ => c.engine(&format!("map:{name}"), vals.len()),
    }
}

/// Makes a map, treating duplicate keys as the options in argument `i`
/// say (F&O 4.0 map:merge).
fn combine(
    entries: Vec<(Atomic, Sequence)>,
    i: usize,
    default: &str,
    c: &Call<'_, '_, '_>,
) -> Result<Sequence> {
    let opts = c.options(
        i,
        &[("duplicates", "(xs:string | fn(item()*, item()*) as item()*)?")],
    )?;
    let rule = opts.item("duplicates");
    let word = match rule {
        Some(Item::Atomic(a)) => a.to_xpath_string(),
        Some(_) => "function".into(),
        None => default.into(),
    };
    if !matches!(
        &*word,
        "reject"
            | "use-first"
            | "use-last"
            | "use-any"
            | "combine"
            | "function"
    ) {
        return Err(Error::new(
            ErrorCode::Fojs0005,
            format!("unknown duplicates option '{word}'"),
        ));
    }
    let mut out = XdmMap::new();
    for (key, value) in entries {
        let value = match (out.get(&key), &*word) {
            (None, _) | (Some(_), "use-last") => value,
            (Some(_), "reject") => {
                return Err(Error::new(
                    ErrorCode::Fojs0003,
                    "a key occurs twice",
                ));
            }
            (Some(old), "combine") => old.clone().concat(value),
            (Some(old), "function") => {
                let args = [old.clone(), value];
                eval_call_item(rule.unwrap(), &args, c.ctx, c.host)?
            }
            _ => continue,
        };
        out.insert(key, value);
    }
    Ok(Sequence::one(Item::from(out)))
}

fn arrays(name: &str, c: &Call<'_, '_, '_>) -> Result<Sequence> {
    let vals = c.vals;
    match name {
        "get" => {
            let members = c.members(0)?;
            let at = c.integer(1).unwrap_or(0);
            let found =
                usize::try_from(at - 1).ok().and_then(|i| members.get(i));
            Ok(found.unwrap_or(&vals[2]).clone())
        }
        "build" => {
            let mut out = Vec::new();
            for (i, it) in vals[0].iter().enumerate() {
                let one = Sequence::one(it.clone());
                out.push(if vals[1].is_empty() {
                    one
                } else {
                    c.apply(1, &[one, number(i + 1)])?
                });
            }
            Ok(array(out))
        }
        "for-each" | "filter" | "index-where" => {
            let mut out = Vec::new();
            let mut found = Sequence::empty();
            for (i, m) in c.members(0)?.iter().enumerate() {
                let args = [m.clone(), number(i + 1)];
                if name == "for-each" {
                    out.push(c.apply(1, &args)?);
                } else if c.test(1, &args)? {
                    out.push(m.clone());
                    found.push(Item::from(Atomic::integer(i as i64 + 1)));
                }
            }
            Ok(if name == "index-where" { found } else { array(out) })
        }
        "for-each-pair" => {
            let mut out = Vec::new();
            let pairs = c.members(0)?.iter().zip(c.members(1)?);
            for (i, (x, y)) in pairs.enumerate() {
                let args = [x.clone(), y.clone(), number(i + 1)];
                out.push(c.apply(2, &args)?);
            }
            Ok(array(out))
        }
        "members" => {
            let root = JNode::root(vals[0].clone());
            Ok(JNode::children(&root).into_iter().map(Item::JNode).collect())
        }
        "of-members" => Ok(array(
            vals[0]
                .iter()
                .map(|it| match it {
                    Item::JNode(n) => n.value().clone(),
                    it => Sequence::one(it.clone()),
                })
                .collect(),
        )),
        "split" => Ok(c
            .members(0)?
            .iter()
            .flat_map(|m| array(vec![m.clone()]))
            .collect()),
        "slice" => {
            let members = c.members(0)?;
            let picked = slice(members.len(), c)?;
            Ok(array(picked.into_iter().map(|i| members[i].clone()).collect()))
        }
        "sort" => {
            let keys = [SortKey {
                collation: c.collation(1)?,
                key: vals[2].first().cloned(),
                descending: false,
            }];
            Ok(array(sort(c.members(0)?.to_vec(), &keys, c)?))
        }
        "sort-by" => {
            let keys = sort_keys_of(c, 1)?;
            Ok(array(sort(c.members(0)?.to_vec(), &keys, c)?))
        }
        "sort-with" => {
            Ok(array(sort_with(c.members(0)?.to_vec(), &vals[1], c)?))
        }
        "remove" => {
            let drop = positions(&vals[1]);
            let members = c.members(0)?;
            let n = members.len() as i64;
            if drop.iter().any(|p| !(1..=n).contains(p)) {
                return Err(outside("a position"));
            }
            Ok(array(
                members
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| !drop.contains(&(*i as i64 + 1)))
                    .map(|(_, m)| m.clone())
                    .collect(),
            ))
        }
        _ => c.engine(&format!("array:{name}"), vals.len()),
    }
}
