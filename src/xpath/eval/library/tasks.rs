// Functions that call the functions they are given.
//
// None of them makes a call itself. A `Task` returns the next call that
// it needs, and the evaluator's loop gives it the result. The function
// that is called can so call another of these without using the stack.
//
// XPath 4.0 passes a position as the last argument of most callbacks,
// and XPath 3.1 does not. `Given::native` tells them apart.
use alloc::collections::VecDeque;

use super::native::{Call, SortKey, array, number};
use super::*;

/// What a task needs next.
pub(in crate::xpath::eval) enum Need {
    /// The result of calling a function with these arguments.
    Call(Item, Vec<Sequence>),
    /// Nothing: another task has the rest of the work.
    Task(Task),
    /// Nothing: this is the value.
    Done(Sequence),
}

/// Takes the result of the last call, or `None` to start.
pub(in crate::xpath::eval) type Task =
    Box<dyn FnMut(Option<Sequence>, &DynamicContext<'_, '_>) -> Result<Need>>;

/// What a call needs first, if the function takes a function.
pub(super) fn start(
    prefix: &str,
    name: &str,
    native: bool,
    c: &Call<'_, '_, '_>,
) -> Result<Option<Need>> {
    let given = Given { native, c };
    Ok(match prefix {
        "fn" => given.sequence(name)?.map(Need::Task),
        "map" => given.map(name)?,
        "array" => given.array(name)?.map(Need::Task),
        _ => None,
    })
}

/// A task that makes the calls in `calls`. Each comes with a value that
/// tells `take` what it was for. `take` answers whether to go on.
pub(super) fn each<T: 'static, S: 'static>(
    mut calls: impl Iterator<Item = (Item, Vec<Sequence>, T)> + 'static,
    state: S,
    mut take: impl FnMut(
        &mut S,
        T,
        Sequence,
        &DynamicContext<'_, '_>,
    ) -> Result<bool>
    + 'static,
    finish: impl FnOnce(S, &DynamicContext<'_, '_>) -> Result<Need> + 'static,
) -> Task {
    let mut rest = Some((state, finish));
    let mut waits = None;
    Box::new(move |answer, ctx| {
        let mut more = true;
        if let (Some(answer), Some(tag), Some((state, _))) =
            (answer, waits.take(), &mut rest)
        {
            more = take(state, tag, answer, ctx)?;
        }
        if let Some((f, args, tag)) = more.then(|| calls.next()).flatten() {
            waits = Some(tag);
            return Ok(Need::Call(f, args));
        }
        match rest.take() {
            Some((state, finish)) => finish(state, ctx),
            None => Ok(Need::Done(Sequence::empty())),
        }
    })
}

/// A task that replaces one value again and again.
fn fold(
    f: Item,
    start: Sequence,
    mut items: impl Iterator<Item = Sequence> + 'static,
    right: bool,
) -> Task {
    let mut start = Some(start);
    Box::new(move |answer, _| {
        let acc = answer.or_else(|| start.take()).unwrap_or_default();
        Ok(match items.next() {
            Some(it) if right => Need::Call(f.clone(), vec![it, acc]),
            Some(it) => Need::Call(f.clone(), vec![acc, it]),
            None => Need::Done(acc),
        })
    })
}

/// The items of a sequence, each as a sequence.
fn items(
    seq: &Sequence,
) -> impl DoubleEndedIterator<Item = Sequence> + ExactSizeIterator + 'static {
    let seq = seq.clone();
    (0..seq.len()).map(move |i| {
        seq.get(i).cloned().map(Sequence::one).unwrap_or_default()
    })
}

fn done(value: Sequence) -> Result<Need> {
    Ok(Need::Done(value))
}

fn joined(members: Vec<Sequence>) -> Sequence {
    members.into_iter().flatten().collect()
}

/// One argument, with room for its position.
fn one(value: Sequence) -> Vec<Sequence> {
    let mut args = Vec::with_capacity(2);
    args.push(value);
    args
}

type Calls = Vec<(Item, Vec<Sequence>, usize)>;

/// A task that sorts, once it has the keys of the items.
fn sort(
    items: Vec<Sequence>,
    keys: Vec<SortKey>,
    native: bool,
    whole: fn(Vec<Sequence>) -> Sequence,
) -> Task {
    let mut values = Vec::with_capacity(items.len() * keys.len());
    let mut calls: Calls = Vec::new();
    for it in &items {
        for k in &keys {
            if let Some(f) = &k.key {
                calls.push((f.clone(), vec![it.clone()], values.len()));
            }
            values.push(it.clone());
        }
    }
    each(
        calls.into_iter(),
        values,
        |values, i, value, _| {
            values[i] = value;
            Ok(true)
        },
        move |values, ctx| {
            if native {
                let sorted = native::sort(items, &keys, values, ctx)?;
                return done(whole(sorted));
            }
            let mut keyed = Vec::with_capacity(items.len());
            for (key, it) in values.iter().zip(items) {
                let key = ctx.docs.atomize_sequence(key, ctx.atomization)?;
                keyed.push((key, it));
            }
            sort_keys(&mut keyed, &keys[0].collation)?;
            done(whole(keyed.into_iter().map(|(_, it)| it).collect()))
        },
    )
}

/// A task that sorts with functions that compare two items.
fn sort_with(
    items: Vec<Sequence>,
    by: Sequence,
    whole: fn(Vec<Sequence>) -> Sequence,
) -> Task {
    let mut merge = Some(native::Merge::new(items));
    // The pair to compare, and which function compares it.
    let mut pair = None;
    let mut at = 0;
    Box::new(move |answer, ctx| {
        let Some(sorting) = &mut merge else {
            return done(Sequence::empty());
        };
        if let Some(v) = answer {
            let order = native::total_order(
                &single_atomic(&v, ctx)?,
                &Atomic::integer(0),
                &collation::Collation::Codepoint,
            )?;
            at += 1;
            if order != Ordering::Equal || at == by.len() {
                sorting.take(order);
                pair = None;
            }
        }
        if pair.is_none() {
            at = 0;
            pair = sorting.pair().map(|(a, b)| vec![a.clone(), b.clone()]);
        }
        match (&pair, by.get(at)) {
            (Some(args), Some(f)) => Ok(Need::Call(f.clone(), args.clone())),
            _ => done(whole(
                merge.take().map(native::Merge::finish).unwrap_or_default(),
            )),
        }
    })
}

/// Makes a map from entries. `rule` gives the value of a key that
/// occurs again.
pub(super) fn merge(entries: Vec<(Atomic, Sequence)>, rule: Item) -> Task {
    let mut entries = entries.into_iter();
    let mut out = XdmMap::new();
    let mut again = None;
    Box::new(move |answer, _| {
        if let (Some(value), Some(key)) = (answer, again.take()) {
            out.insert(key, value);
        }
        for (key, value) in entries.by_ref() {
            if let Some(old) = out.get(&key) {
                let args = vec![old.clone(), value];
                again = Some(key);
                return Ok(Need::Call(rule.clone(), args));
            }
            out.insert(key, value);
        }
        done(Sequence::one(Item::from(core::mem::take(&mut out))))
    })
}

struct Given<'a, 'd, 'g> {
    native: bool,
    c: &'a Call<'a, 'd, 'g>,
}

impl Given<'_, '_, '_> {
    /// The function in argument `i`.
    fn function(&self, i: usize) -> Result<Item> {
        single_item(&self.c.vals[i]).cloned()
    }

    /// Calls the function in argument `f` with the arguments from
    /// `args`, and the position from 1 if it takes one. `tag` keeps what
    /// the result is for.
    fn calls<T>(
        &self,
        f: usize,
        args: impl Iterator<Item = Vec<Sequence>> + 'static,
        tag: fn(&[Sequence]) -> T,
    ) -> Result<impl Iterator<Item = (Item, Vec<Sequence>, T)> + 'static>
    where
        T: 'static,
    {
        let (f, native) = (self.function(f)?, self.native);
        Ok(args.enumerate().map(move |(i, mut args)| {
            let tag = tag(&args);
            if native {
                args.push(number(i + 1));
            }
            (f.clone(), args, tag)
        }))
    }

    /// `for-each` and what is like it.
    fn for_each(
        &self,
        f: usize,
        args: impl Iterator<Item = Vec<Sequence>> + 'static,
        whole: fn(Vec<Sequence>) -> Sequence,
    ) -> Result<Task> {
        Ok(each(
            self.calls(f, args, |_| ())?,
            Vec::new(),
            |out, _, value, _| {
                out.push(value);
                Ok(true)
            },
            move |out, _| done(whole(out)),
        ))
    }

    fn sort_keys(&self) -> Result<Vec<SortKey>> {
        let c = self.c;
        let collation = if self.native {
            c.collation(1)?
        } else {
            sort_collation(&c.vals[1], c.ctx)?
        };
        let key = if self.native {
            c.vals[2].first().cloned()
        } else {
            Some(self.function(2)?)
        };
        Ok(vec![SortKey { collation, key, descending: false }])
    }

    fn sequence(&self, name: &str) -> Result<Option<Task>> {
        let (c, vals, native) = (self.c, self.c.vals, self.native);
        Ok(Some(match (name, vals) {
            ("apply", [_, args]) => {
                let f = self.function(0)?;
                let args = single_array(args)?.members();
                let arity = item_function_arity(&f)?;
                // Arguments beyond the last parameter do not count.
                let extra = arity < args.len() && !c.ctx.static_ctx.xpath31;
                if arity != args.len() && !extra {
                    return Err(Error::new(
                        ErrorCode::Foap0001,
                        "argument array length differs from function arity",
                    ));
                }
                let mut call = Some((f, args[..arity].to_vec()));
                Box::new(move |answer, _| match call.take() {
                    Some((f, args)) => Ok(Need::Call(f, args)),
                    None => done(answer.unwrap_or_default()),
                })
            }
            ("fold-left", [seq, zero, _]) => {
                fold(self.function(2)?, zero.clone(), items(seq), false)
            }
            ("fold-right", [seq, zero, _]) => {
                fold(self.function(2)?, zero.clone(), items(seq).rev(), true)
            }
            ("for-each", [seq, _]) => {
                self.for_each(1, items(seq).map(one), joined)?
            }
            ("for-each-pair", [a, b, _]) => {
                let pairs = items(a).zip(items(b)).map(|(a, b)| vec![a, b]);
                self.for_each(2, pairs, joined)?
            }
            ("filter" | "take-while", [seq, _]) => {
                let f = self.function(1)?;
                if !native && item_function_arity(&f)? != 1 {
                    return Err(Error::new(
                        ErrorCode::Xpty0004,
                        "filter predicate takes one argument",
                    ));
                }
                let stops = name == "take-while";
                each(
                    self.calls(1, items(seq).map(one), |a| a[0].clone())?,
                    Sequence::empty(),
                    move |out: &mut Sequence, tag, value, ctx| {
                        if !native && value.is_empty() {
                            return Err(Error::new(
                                ErrorCode::Xpty0004,
                                "filter predicate must return a boolean",
                            ));
                        }
                        let keep = predicate_value(&value, ctx)?;
                        if keep {
                            tag.into_iter().for_each(|it| out.push(it));
                        }
                        Ok(keep || !stops)
                    },
                    |out, _| done(out),
                )
            }
            ("sort", [seq, _, _]) => {
                let keys = self.sort_keys()?;
                sort(items(seq).collect(), keys, native, joined)
            }
            _ if !native => return Ok(None),
            ("sort-by", [seq, _]) => {
                let keys = native::sort_keys_of(c, 1)?;
                sort(items(seq).collect(), keys, native, joined)
            }
            ("sort-with", [seq, by]) => {
                sort_with(items(seq).collect(), by.clone(), joined)
            }
            ("highest" | "lowest", [seq, _, _]) => {
                let col = c.collation(1)?;
                let f = self.function(2)?;
                let calls = items(seq)
                    .map(move |it| (f.clone(), vec![it.clone()], it));
                let highest = name == "highest";
                each(
                    calls,
                    (Vec::new(), Vec::new()),
                    move |(best, out): &mut (Vec<Atomic>, Vec<Sequence>),
                          it,
                          value,
                          _| {
                        let mut key = Vec::new();
                        for k in value {
                            if let Item::Atomic(a) = k {
                                key.push(match a {
                                    Atomic::UntypedAtomic(_) => {
                                        Atomic::double(a.to_f64()?)
                                    }
                                    a => a,
                                });
                            }
                        }
                        let order = if out.is_empty() {
                            *best = key;
                            Ordering::Equal
                        } else {
                            let order = native::key_order(&key, best, &col)?;
                            if (order == Ordering::Greater) == highest
                                && order != Ordering::Equal
                            {
                                *best = key;
                                out.clear();
                                Ordering::Equal
                            } else {
                                order
                            }
                        };
                        if order == Ordering::Equal {
                            out.push(it);
                        }
                        Ok(true)
                    },
                    |(_, out), _| done(joined(out)),
                )
            }
            ("partition", [seq, _]) => self.partition(seq)?,
            ("scan", [seq, zero, _]) => {
                let f = self.function(2)?;
                let mut seq = items(seq).enumerate();
                let mut start = Some(zero.clone());
                let mut out = Vec::new();
                Box::new(move |answer, _| {
                    let now =
                        answer.or_else(|| start.take()).unwrap_or_default();
                    out.push(array(vec![now.clone()]));
                    Ok(match seq.next() {
                        Some((i, it)) => {
                            Need::Call(f.clone(), vec![now, it, number(i + 1)])
                        }
                        None => Need::Done(joined(core::mem::take(&mut out))),
                    })
                })
            }
            ("while-do", [input, _, _]) => repeat(
                input.clone(),
                self.function(1)?,
                self.function(2)?,
                true,
            ),
            ("do-until", [input, _, _]) => repeat(
                input.clone(),
                self.function(2)?,
                self.function(1)?,
                false,
            ),
            ("transitive-closure", [seq, _]) => {
                let f = self.function(1)?;
                let mut next: VecDeque<Item> = seq.iter().cloned().collect();
                let mut found: Vec<Item> = Vec::new();
                Box::new(move |answer, ctx| {
                    for it in answer.into_iter().flatten() {
                        let known = found.iter().any(|f| {
                            jnode::compare(f, &it, ctx)
                                .is_ok_and(Ordering::is_eq)
                        });
                        if !known {
                            found.push(it.clone());
                            next.push_back(it);
                        }
                    }
                    Ok(match next.pop_front() {
                        Some(node) => {
                            Need::Call(f.clone(), vec![Sequence::one(node)])
                        }
                        None => Need::Done(jnode::sort(
                            core::mem::take(&mut found),
                            ctx,
                        )),
                    })
                })
            }
            ("generate", [init, _]) => {
                let f = self.function(1)?;
                let mut init = Some(init.clone());
                let mut out = Sequence::empty();
                Box::new(move |answer, ctx| {
                    if out.len() > ctx.max_sequence_len {
                        return Err(Error::new(
                            ErrorCode::LimitExceeded,
                            "the sequence is too long",
                        ));
                    }
                    let now =
                        answer.or_else(|| init.take()).unwrap_or_default();
                    if now.is_empty() {
                        return done(core::mem::take(&mut out));
                    }
                    now.iter().for_each(|i| out.push(i.clone()));
                    let args = vec![now, number(out.len())];
                    Ok(Need::Call(f.clone(), args))
                })
            }
            ("replace", _) => return regexes::replace_with(c),
            _ => return Ok(None),
        }))
    }

    fn partition(&self, seq: &Sequence) -> Result<Task> {
        let f = self.function(1)?;
        let mut seq = items(seq).enumerate();
        let mut out: Vec<Vec<Sequence>> = Vec::new();
        let mut waits: Option<Sequence> = None;
        Ok(Box::new(move |answer, ctx| {
            if let (Some(answer), Some(it)) = (answer, waits.take()) {
                match out.last_mut() {
                    Some(now) if !predicate_value(&answer, ctx)? => {
                        now.push(it);
                    }
                    _ => out.push(vec![it]),
                }
            }
            if out.is_empty() {
                let Some((_, it)) = seq.next() else {
                    return done(Sequence::empty());
                };
                out.push(vec![it]);
            }
            if let (Some((i, it)), Some(now)) = (seq.next(), out.last()) {
                waits = Some(it.clone());
                let args = vec![joined(now.clone()), it, number(i + 1)];
                return Ok(Need::Call(f.clone(), args));
            }
            let parts = core::mem::take(&mut out);
            done(parts.into_iter().flat_map(array).collect())
        }))
    }

    fn map(&self, name: &str) -> Result<Option<Need>> {
        let (c, vals, native) = (self.c, self.c.vals, self.native);
        let entries = || -> Result<Vec<Vec<Sequence>>> {
            let map = single_map(&vals[0])?;
            Ok(map
                .entries()
                .iter()
                .map(|(k, v)| vec![Sequence::from(k.clone()), v.clone()])
                .collect())
        };
        Ok(Some(Need::Task(match (name, vals) {
            ("for-each", [_, _]) => {
                self.for_each(1, entries()?.into_iter(), joined)?
            }
            ("filter", [_, _]) => each(
                self.calls(1, entries()?.into_iter(), <[Sequence]>::to_vec)?,
                XdmMap::new(),
                move |out, tag, value, ctx| {
                    let keep = if native {
                        predicate_value(&value, ctx)?
                    } else {
                        value.effective_boolean_value()?
                    };
                    if let (true, [key, value]) = (keep, &tag[..]) {
                        out.insert(single_atomic(key, ctx)?, value.clone());
                    }
                    Ok(true)
                },
                |out, _| done(Sequence::one(Item::from(out))),
            ),
            ("build", [seq, _, _, _]) if native => {
                let rule = native::duplicates(3, "combine", c)?;
                let (key, value) = (self.function(1)?, self.function(2)?);
                // The value of each item, then its keys.
                let calls = items(seq).enumerate().flat_map(move |(i, it)| {
                    let args = vec![it, number(i + 1)];
                    [
                        (value.clone(), args.clone(), false),
                        (key.clone(), args, true),
                    ]
                });
                each(
                    calls,
                    (Sequence::empty(), Vec::new()),
                    |(value, entries), is_key, answer, ctx| {
                        if !is_key {
                            *value = answer;
                            return Ok(true);
                        }
                        for key in answer {
                            let key = single_atomic(&Sequence::one(key), ctx)?;
                            entries.push((key, value.clone()));
                        }
                        Ok(true)
                    },
                    |(_, entries), _| native::combine(entries, rule),
                )
            }
            ("merge", [maps, _]) if native => {
                let mut entries = Vec::new();
                for map in maps.iter().filter_map(Item::as_map) {
                    entries.extend(
                        map.entries()
                            .iter()
                            .map(|(k, v)| (k.clone(), v.clone())),
                    );
                }
                let rule = native::duplicates(1, "use-first", c)?;
                return native::combine(entries, rule).map(Some);
            }
            _ => return Ok(None),
        })))
    }

    fn array(&self, name: &str) -> Result<Option<Task>> {
        let (c, vals, native) = (self.c, self.c.vals, self.native);
        let members = |i: usize| c.members(i).map(<[Sequence]>::to_vec);
        Ok(Some(match (name, vals) {
            ("fold-left", [_, zero, _]) => {
                let members = members(0)?.into_iter();
                fold(self.function(2)?, zero.clone(), members, false)
            }
            ("fold-right", [_, zero, _]) => {
                let members = members(0)?.into_iter().rev();
                fold(self.function(2)?, zero.clone(), members, true)
            }
            ("for-each", [_, _]) => {
                self.for_each(1, members(0)?.into_iter().map(one), array)?
            }
            ("for-each-pair", [_, _, _]) => {
                let pairs = members(0)?.into_iter().zip(members(1)?);
                self.for_each(2, pairs.map(|(a, b)| vec![a, b]), array)?
            }
            ("filter" | "index-where", [_, _])
                if native || name == "filter" =>
            {
                let filter = name == "filter";
                each(
                    self.calls(1, members(0)?.into_iter().map(one), |a| {
                        a[0].clone()
                    })?
                    .enumerate()
                    .map(|(i, (f, args, tag))| (f, args, (i, tag))),
                    Vec::new(),
                    move |out, (i, member), value, ctx| {
                        if predicate_value(&value, ctx)? {
                            if filter {
                                out.push(member);
                            } else {
                                out.push(number(i + 1));
                            }
                        }
                        Ok(true)
                    },
                    move |out, _| {
                        done(if filter { array(out) } else { joined(out) })
                    },
                )
            }
            ("sort", [_, _, _]) => {
                sort(members(0)?, self.sort_keys()?, native, array)
            }
            _ if !native => return Ok(None),
            ("sort-by", [_, _]) => {
                let keys = native::sort_keys_of(c, 1)?;
                sort(members(0)?, keys, native, array)
            }
            ("sort-with", [_, by]) => {
                sort_with(members(0)?, by.clone(), array)
            }
            ("build", [seq, f]) if !f.is_empty() => {
                self.for_each(1, items(seq).map(one), array)?
            }
            _ => return Ok(None),
        }))
    }
}

/// `while-do`, which tests before each action, and `do-until`, which
/// tests after it.
fn repeat(input: Sequence, test: Item, action: Item, first: bool) -> Task {
    let mut now = input;
    let mut i = 1;
    let mut tests = first;
    Box::new(move |answer, ctx| {
        if let Some(answer) = answer {
            if tests {
                // `while-do` stops at false, `do-until` at true.
                if predicate_value(&answer, ctx)? != first {
                    return done(core::mem::take(&mut now));
                }
            } else {
                now = answer;
            }
            if tests != first {
                i += 1;
            }
            tests = !tests;
        }
        let f = if tests { &test } else { &action };
        Ok(Need::Call(f.clone(), vec![now.clone(), number(i)]))
    })
}
