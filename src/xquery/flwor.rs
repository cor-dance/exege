// src/xquery/flwor.rs
//
// FLWOR expressions
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Evaluates FLWOR expressions (XQuery 4.0 §4.13).
//!
//! A tuple is a context with the clauses' variables bound. Each tuple
//! goes through all clauses before the next one is made, so only `group
//! by` and `order by`, which need the whole stream, hold it in memory.
//!
//! [`Flwor`] evaluates nothing itself. It gives the evaluator's loop
//! one expression at a time.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cmp::Ordering;

use exi::OwnedName;

use super::ast::*;
use super::eval::check_type;
use super::parser::error;
use crate::xdm::{Atomic, Item, Sequence};
use crate::xpath::eval::build::optional_atomic;
use crate::xpath::eval::run::Cx;
use crate::xpath::eval::work::{Stage, Work};
use crate::xpath::eval::{Collated, compare_atomic, equal_values, jvalues};
use crate::xpath::{DynamicContext, Expr};
use crate::{ErrorCode, Result};

/// A FLWOR expression that is being evaluated.
pub(super) struct Flwor<'a, 'd, 'g> {
    clauses: &'a [FlworClause],
    ret: &'a Expr,
    /// The current tuple, and the clause that it has come to.
    tuple: Cx<'a, 'd, 'g>,
    at: usize,
    /// The first clause after the last `group by` or `order by`, and
    /// the tuples that wait there.
    start: usize,
    waiting: alloc::vec::IntoIter<Cx<'a, 'd, 'g>>,
    /// The clauses that can make another tuple.
    open: Vec<(usize, Source<'a, 'd, 'g>)>,
    /// How many tuples each `count` clause has seen.
    counts: Vec<usize>,
    /// The tuples that a `group by` or `order by` has seen.
    seen: Vec<Cx<'a, 'd, 'g>>,
    keys: Option<Keys<'a, 'd, 'g>>,
    state: State,
    out: Sequence,
}

/// What a value is for.
#[derive(Clone, Copy)]
enum State {
    Clause,
    /// The label of a `trace` clause.
    Label,
    Window,
    Key,
    Return,
}

/// A clause that makes a tuple for each item.
enum Source<'a, 'd, 'g> {
    For(&'a FlworClause, Cx<'a, 'd, 'g>, Items),
    Window(Windows<'a, 'd, 'g>),
}

struct Items {
    /// The items, or the arrays or maps that hold them.
    left: alloc::vec::IntoIter<Item>,
    /// The members or entries of the current one.
    parts: alloc::vec::IntoIter<(Sequence, Sequence)>,
    at: usize,
}

/// Binds variables in a copy of a tuple.
fn bind<'a, 'd, 'g>(
    tuple: &Cx<'a, 'd, 'g>,
    vars: impl IntoIterator<Item = (&'a OwnedName, Sequence)>,
) -> Cx<'a, 'd, 'g> {
    let mut ctx: DynamicContext<'d, 'g> = (**tuple).clone();
    for (name, value) in vars {
        ctx.bind_var(name.clone(), value);
    }
    Cx::from(ctx)
}

impl Items {
    fn new(items: Vec<Item>) -> Self {
        let parts = Vec::new().into_iter();
        Items { left: items.into_iter(), parts, at: 0 }
    }

    /// The next tuple of a `for` clause.
    fn next<'a, 'd, 'g>(
        &mut self,
        clause: &'a FlworClause,
        tuple: &Cx<'a, 'd, 'g>,
    ) -> Result<Option<Cx<'a, 'd, 'g>>> {
        let (item, value) = loop {
            if let Some(part) = self.parts.next() {
                break part;
            }
            let Some(item) = self.left.next() else { return Ok(None) };
            let parts: Vec<_> = match (clause, item) {
                (FlworClause::ForMember { .. }, Item::Array(a)) => a
                    .members()
                    .iter()
                    .map(|m| (m.clone(), Sequence::empty()))
                    .collect(),
                (FlworClause::ForMember { .. }, _) => {
                    return Err(error(
                        ErrorCode::Xpty0004,
                        "for member expects arrays",
                    ));
                }
                (FlworClause::ForMap { .. }, Item::Map(m)) => m
                    .entries()
                    .map(|(k, v)| (Sequence::from(k.clone()), v.clone()))
                    .collect(),
                (FlworClause::ForMap { .. }, _) => {
                    return Err(error(
                        ErrorCode::Xpty0004,
                        "for key/value expects maps",
                    ));
                }
                (_, item) => break (Sequence::one(item), Sequence::empty()),
            };
            self.parts = parts.into_iter();
        };
        self.at += 1;
        let at = integer(self.at);
        Ok(Some(match clause {
            FlworClause::For { var, ty, at: name, .. }
            | FlworClause::ForMember { var, ty, at: name, .. } => {
                let item = typed(item, ty.as_ref(), tuple)?;
                let name = name.iter().map(|name| (name, at.clone()));
                bind(tuple, core::iter::once((var, item)).chain(name))
            }
            FlworClause::ForMap {
                key,
                key_ty,
                value: name,
                value_ty,
                at: place,
                ..
            } => {
                let mut vars = Vec::new();
                if let Some(key) = key {
                    vars.push((key, typed(item, key_ty.as_ref(), tuple)?));
                }
                if let Some(name) = name {
                    let value = typed(value, value_ty.as_ref(), tuple)?;
                    vars.push((name, value));
                }
                vars.extend(place.iter().map(|name| (name, at.clone())));
                bind(tuple, vars)
            }
            _ => tuple.clone(),
        }))
    }
}

impl<'a, 'd, 'g> Flwor<'a, 'd, 'g> {
    pub(super) fn new(
        clauses: &'a [FlworClause],
        ret: &'a Expr,
        tuple: Cx<'a, 'd, 'g>,
    ) -> Self {
        Flwor {
            clauses,
            ret,
            tuple,
            at: 0,
            start: 0,
            waiting: Vec::new().into_iter(),
            open: Vec::new(),
            counts: clauses.iter().map(|_| 0).collect(),
            seen: Vec::new(),
            keys: None,
            state: State::Clause,
            out: Sequence::empty(),
        }
    }

    /// Asks for the value of an expression in the current tuple.
    fn ask(&mut self, expr: &'a Expr, state: State) -> Stage<'a, 'd, 'g> {
        self.state = state;
        Stage::Eval(expr, self.tuple.clone())
    }

    /// Goes on until an expression is needed, or a clause has the
    /// current tuple.
    fn forward(&mut self) -> Result<Stage<'a, 'd, 'g>> {
        loop {
            let Some(clause) = self.clauses.get(self.at) else {
                return Ok(self.ask(self.ret, State::Return));
            };
            match clause {
                FlworClause::For { expr, .. }
                | FlworClause::ForMember { expr, .. }
                | FlworClause::ForMap { expr, .. }
                | FlworClause::Let { expr, .. }
                | FlworClause::Where(expr)
                | FlworClause::While(expr)
                | FlworClause::Trace { value: expr, .. } => {
                    return Ok(self.ask(expr, State::Clause));
                }
                FlworClause::Window(w) => {
                    return Ok(self.ask(&w.expr, State::Clause));
                }
                FlworClause::Count(var) => {
                    self.counts[self.at] += 1;
                    let count = integer(self.counts[self.at]);
                    self.tuple = bind(&self.tuple, [(var, count)]);
                    self.at += 1;
                }
                FlworClause::GroupBy(_) | FlworClause::OrderBy(_) => {
                    self.seen.push(self.tuple.clone());
                    if let Some(step) = self.back()? {
                        return Ok(step);
                    }
                }
            }
        }
    }

    /// Takes the next tuple from the last clause that has one. Gives a
    /// step if there is none, or if that needs an expression.
    fn back(&mut self) -> Result<Option<Stage<'a, 'd, 'g>>> {
        while let Some((at, source)) = self.open.last_mut() {
            let next = match source {
                Source::For(clause, tuple, items) => {
                    items.next(clause, tuple)?
                }
                Source::Window(windows) => match windows.next(None)? {
                    Found::Eval(expr, tuple) => {
                        self.state = State::Window;
                        return Ok(Some(Stage::Eval(expr, tuple)));
                    }
                    Found::Window(tuple) => Some(tuple),
                    Found::End => None,
                },
            };
            if let Some(tuple) = next {
                self.tuple = tuple;
                self.at = *at + 1;
                return Ok(None);
            }
            self.open.pop();
        }
        if let Some(tuple) = self.waiting.next() {
            self.tuple = tuple;
            self.at = self.start;
            return Ok(None);
        }
        // All tuples have reached the end, or a clause that needs them.
        let blocks = |c: &FlworClause| {
            matches!(c, FlworClause::GroupBy(_) | FlworClause::OrderBy(_))
        };
        let rest = &self.clauses[self.start..];
        let Some(k) = rest.iter().position(blocks) else {
            let out = core::mem::take(&mut self.out);
            return Ok(Some(Stage::Done(out)));
        };
        let clause = self.start + k;
        self.start = clause + 1;
        let seen = core::mem::take(&mut self.seen);
        let Some(first) = seen.first() else {
            // No tuple reaches any later clause.
            return Ok(Some(Stage::Done(Sequence::empty())));
        };
        let by = match &self.clauses[clause] {
            FlworClause::GroupBy(keys) => {
                // Clauses before an earlier `group by` count too.
                By::Group(Groups::new(
                    keys,
                    bound(&self.clauses[..clause]),
                    first,
                )?)
            }
            FlworClause::OrderBy(keys) => By::Order(Rows::new(keys, first)?),
            _ => unreachable!("only these two block"),
        };
        self.keys = Some(Keys { by, tuples: seen.into_iter(), now: None });
        self.next_key(None).map(Some)
    }

    /// Goes on with the keys of a `group by` or `order by`.
    fn next_key(
        &mut self,
        mut value: Option<Sequence>,
    ) -> Result<Stage<'a, 'd, 'g>> {
        if let Some(keys) = &mut self.keys {
            if let Some((expr, tuple)) = keys.next(value.take())? {
                self.state = State::Key;
                return Ok(Stage::Eval(expr, tuple));
            }
        }
        let tuples = match self.keys.take().map(|k| k.by) {
            Some(By::Group(groups)) => groups.finish(),
            Some(By::Order(rows)) => rows.finish()?,
            None => Vec::new(),
        };
        self.waiting = tuples.into_iter();
        // There was a tuple, so there is one now.
        if let Some(tuple) = self.waiting.next() {
            self.tuple = tuple;
            self.at = self.start;
        }
        self.forward()
    }

    /// The value of the clause that the current tuple is at. Answers
    /// whether the tuple goes on.
    fn clause(&mut self, value: Sequence) -> Result<bool> {
        let Some(clause) = self.clauses.get(self.at) else {
            return Ok(false);
        };
        let tuple = &self.tuple;
        let items = match clause {
            FlworClause::For { var, ty, allowing_empty, at, .. } => {
                if value.is_empty() && *allowing_empty {
                    let value = typed(value, ty.as_ref(), tuple)?;
                    let at = at.iter().map(|at| (at, integer(0)));
                    self.tuple =
                        bind(tuple, core::iter::once((var, value)).chain(at));
                    self.at += 1;
                    return Ok(true);
                }
                value.into_iter().collect()
            }
            FlworClause::ForMember { .. } | FlworClause::ForMap { .. } => {
                value.iter().flat_map(jvalues).collect()
            }
            FlworClause::Let { var, ty, .. } => {
                let value = typed(value, ty.as_ref(), tuple)?;
                self.tuple = bind(tuple, [(var, value)]);
                self.at += 1;
                return Ok(true);
            }
            FlworClause::Where(_) => {
                self.at += 1;
                return value.effective_boolean_value();
            }
            FlworClause::While(_) => {
                self.at += 1;
                let goes_on = value.effective_boolean_value()?;
                if !goes_on {
                    self.open.clear();
                    self.waiting = Vec::new().into_iter();
                }
                return Ok(goes_on);
            }
            FlworClause::Window(w) => {
                let windows = Windows {
                    w,
                    items: value.into_iter().collect(),
                    tuple: tuple.clone(),
                    from: 0,
                    phase: Phase::Start(None),
                };
                self.open.push((self.at, Source::Window(windows)));
                return Ok(false);
            }
            _ => {
                self.at += 1;
                return Ok(true);
            }
        };
        let source = Source::For(clause, tuple.clone(), Items::new(items));
        self.open.push((self.at, source));
        Ok(false)
    }
}

impl<'a, 'd, 'g> Work<'a, 'd, 'g> for Flwor<'a, 'd, 'g> {
    fn next(&mut self, value: Option<Sequence>) -> Result<Stage<'a, 'd, 'g>> {
        let Some(value) = value else { return self.forward() };
        let goes_on = match self.state {
            State::Key => return self.next_key(Some(value)),
            State::Return => {
                self.out = core::mem::take(&mut self.out).concat(value);
                false
            }
            State::Label => {
                self.at += 1;
                true
            }
            State::Clause => {
                if let Some(FlworClause::Trace {
                    label: Some(label), ..
                }) = self.clauses.get(self.at)
                {
                    return Ok(self.ask(label, State::Label));
                }
                self.clause(value)?
            }
            State::Window => match self.open.last_mut() {
                Some((at, Source::Window(windows))) => {
                    match windows.next(Some(value))? {
                        Found::Eval(expr, tuple) => {
                            return Ok(Stage::Eval(expr, tuple));
                        }
                        Found::Window(tuple) => {
                            self.tuple = tuple;
                            self.at = *at + 1;
                            true
                        }
                        Found::End => {
                            self.open.pop();
                            false
                        }
                    }
                }
                _ => false,
            },
        };
        if !goes_on {
            if let Some(step) = self.back()? {
                return Ok(step);
            }
        }
        self.forward()
    }
}

fn typed(
    value: Sequence,
    ty: Option<&crate::xpath::SequenceType>,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    match ty {
        Some(ty) => check_type(&value, ty, ctx),
        None => Ok(value),
    }
}

fn integer(n: usize) -> Sequence {
    Sequence::from(Atomic::integer(n as i64))
}

/// The windows of a `for` clause.
struct Windows<'a, 'd, 'g> {
    w: &'a Window,
    items: Vec<Item>,
    /// The tuple that the clause got.
    tuple: Cx<'a, 'd, 'g>,
    /// Where the window starts, or the next one may.
    from: usize,
    phase: Phase<'a, 'd, 'g>,
}

/// The condition that is tested. A tuple in it has the variables of the
/// condition, which the window keeps if it holds.
enum Phase<'a, 'd, 'g> {
    /// Whether a window starts at `from`.
    Start(Option<Cx<'a, 'd, 'g>>),
    /// Whether the open window ends with this item.
    End(usize, Cx<'a, 'd, 'g>, Option<Cx<'a, 'd, 'g>>),
    /// Whether another window starts at this item and ends this one.
    Next(usize, Cx<'a, 'd, 'g>, bool),
}

enum Found<'a, 'd, 'g> {
    Eval(&'a Expr, Cx<'a, 'd, 'g>),
    Window(Cx<'a, 'd, 'g>),
    End,
}

impl<'a, 'd, 'g> Windows<'a, 'd, 'g> {
    /// Binds a condition's variables at item `i`.
    fn bind(
        &self,
        cond: &'a WindowCondition,
        i: usize,
        tuple: &Cx<'a, 'd, 'g>,
    ) -> Cx<'a, 'd, 'g> {
        let at = |i: Option<usize>| -> Sequence {
            i.and_then(|i| self.items.get(i)).cloned().into_iter().collect()
        };
        let values = [
            (&cond.item, at(Some(i))),
            (&cond.at, integer(i + 1)),
            (&cond.previous, at(i.checked_sub(1))),
            (&cond.next, at(Some(i + 1))),
        ];
        let named = |(name, value): (&'a Option<OwnedName>, _)| {
            name.as_ref().map(|name| (name, value))
        };
        bind(tuple, values.into_iter().filter_map(named))
    }

    /// The window from `from` to before `end`.
    fn close(
        &mut self,
        end: usize,
        tuple: &Cx<'a, 'd, 'g>,
    ) -> Result<Found<'a, 'd, 'g>> {
        let value = self.items[self.from..end].iter().cloned().collect();
        let value = typed(value, self.w.ty.as_ref(), &self.tuple)?;
        self.skip(end);
        Ok(Found::Window(bind(tuple, [(&self.w.var, value)])))
    }

    /// Goes to where the window after this one may start.
    fn skip(&mut self, end: usize) {
        self.from = if self.w.sliding { self.from + 1 } else { end };
        self.phase = Phase::Start(None);
    }

    /// Takes the value of the last condition, and finds the next window.
    fn next(&mut self, value: Option<Sequence>) -> Result<Found<'a, 'd, 'g>> {
        let holds = match value {
            Some(value) => value.effective_boolean_value()?,
            None => false,
        };
        let w = self.w;
        let count = self.items.len();
        loop {
            match core::mem::replace(&mut self.phase, Phase::Start(None)) {
                Phase::Start(Some(tuple)) if holds => {
                    self.phase = match &w.end {
                        Some(_) => Phase::End(self.from, tuple, None),
                        None => Phase::Next(self.from + 1, tuple, false),
                    };
                }
                Phase::Start(Some(_)) => self.from += 1,
                Phase::Start(None) => {
                    if self.from >= count {
                        return Ok(Found::End);
                    }
                    let tuple = self.bind(&w.start, self.from, &self.tuple);
                    self.phase = Phase::Start(Some(tuple.clone()));
                    return Ok(Found::Eval(&w.start.when, tuple));
                }
                Phase::End(at, _, Some(closed)) if holds => {
                    return self.close(at + 1, &closed);
                }
                Phase::End(at, open, tested) => {
                    let at = at + usize::from(tested.is_some());
                    let Some(end) = &w.end else { continue };
                    if at < count {
                        let tuple = self.bind(end, at, &open);
                        self.phase = Phase::End(at, open, Some(tuple.clone()));
                        return Ok(Found::Eval(&end.when, tuple));
                    }
                    if !w.only_end {
                        // The last item ends an open window.
                        let tuple = self.bind(end, count - 1, &open);
                        return self.close(count, &tuple);
                    }
                    self.skip(count);
                }
                Phase::Next(at, open, tested) => {
                    let at = at + usize::from(tested && !holds);
                    if tested && holds || at >= count {
                        return self.close(at, &open);
                    }
                    let tuple = self.bind(&w.start, at, &self.tuple);
                    self.phase = Phase::Next(at, open, true);
                    return Ok(Found::Eval(&w.start.when, tuple));
                }
            }
        }
    }
}

/// The variables `clauses` bind.
fn bound(clauses: &[FlworClause]) -> Vec<&OwnedName> {
    let mut names = Vec::new();
    for clause in clauses {
        match clause {
            FlworClause::For { var, at, .. }
            | FlworClause::ForMember { var, at, .. } => {
                names.push(var);
                names.extend(at);
            }
            FlworClause::ForMap { key, value, at, .. } => {
                names.extend(key);
                names.extend(value);
                names.extend(at);
            }
            FlworClause::Let { var, .. } | FlworClause::Count(var) => {
                names.push(var);
            }
            FlworClause::Window(w) => {
                names.push(&w.var);
                for c in [Some(&w.start), w.end.as_ref()].into_iter().flatten()
                {
                    let vars = [&c.item, &c.at, &c.previous, &c.next];
                    names.extend(vars.into_iter().flatten());
                }
            }
            FlworClause::GroupBy(keys) => {
                names.extend(keys.iter().map(|k| &k.var));
            }
            FlworClause::Where(_)
            | FlworClause::While(_)
            | FlworClause::Trace { .. }
            | FlworClause::OrderBy(_) => {}
        }
    }
    names
}

/// A key that equal values share. Unequal ones may share it too.
fn bucket(key: &Option<Atomic>, collated: &Collated) -> String {
    match key {
        None => String::new(),
        Some(a) => match collated.key(a) {
            Some(k) => format!("s{k:?}"),
            None if a.atomic_type().is_numeric() => {
                let v = a.to_f64().unwrap_or(f64::NAN) as f32;
                // Negative zero equals zero.
                format!("n{}", if v == 0.0 { 0.0 } else { v })
            }
            None => "o".into(),
        },
    }
}

/// The keys of a `group by` or `order by`, for one tuple after another.
struct Keys<'a, 'd, 'g> {
    by: By<'a, 'd, 'g>,
    tuples: alloc::vec::IntoIter<Cx<'a, 'd, 'g>>,
    /// A tuple, with the values of its first keys.
    now: Option<(Cx<'a, 'd, 'g>, Vec<Option<Atomic>>)>,
}

enum By<'a, 'd, 'g> {
    Group(Groups<'a, 'd, 'g>),
    Order(Rows<'a, 'd, 'g>),
}

impl<'a, 'd, 'g> Keys<'a, 'd, 'g> {
    /// Takes the value of a key. Gives the next expression to evaluate,
    /// or `None` after the last.
    fn next(
        &mut self,
        mut value: Option<Sequence>,
    ) -> Result<Option<(&'a Expr, Cx<'a, 'd, 'g>)>> {
        loop {
            let Some((mut tuple, mut row)) = self
                .now
                .take()
                .or_else(|| Some((self.tuples.next()?, Vec::new())))
            else {
                return Ok(None);
            };
            let expr = match &self.by {
                By::Group(g) => match g.keys.get(row.len()) {
                    Some(key) => {
                        if value.is_none() && key.expr.is_none() {
                            let var = tuple.var(&key.var);
                            value = Some(var.unwrap_or_default());
                        }
                        key.expr.as_ref()
                    }
                    None => {
                        if let By::Group(g) = &mut self.by {
                            g.add(tuple, row);
                        }
                        continue;
                    }
                },
                By::Order(rows) => match rows.keys.get(row.len()) {
                    Some(key) => Some(&key.expr),
                    None => {
                        if let By::Order(rows) = &mut self.by {
                            rows.rows.push((row, tuple));
                        }
                        continue;
                    }
                },
            };
            let Some(given) = value.take() else {
                self.now = Some((tuple.clone(), row));
                return Ok(expr.map(|e| (e, tuple)));
            };
            let mut key = optional_atomic(&given, &tuple)?;
            let group = match &self.by {
                By::Group(g) => g.keys.get(row.len()),
                By::Order(_) => None,
            };
            if let Some(ty) = group.and_then(|k| k.ty.as_ref()) {
                let seq = key.into_iter().map(Item::from).collect();
                key = optional_atomic(&check_type(&seq, ty, &tuple)?, &tuple)?;
            }
            if let Some(Atomic::UntypedAtomic(s)) = key {
                key = Some(Atomic::String(s));
            }
            if let Some(group) = group {
                let seq = key.iter().cloned().map(Item::from).collect();
                tuple = bind(&tuple, [(&group.var, seq)]);
            }
            row.push(key);
            self.now = Some((tuple, row));
        }
    }
}

struct Group<'a, 'd, 'g> {
    first: Cx<'a, 'd, 'g>,
    keys: Vec<Option<Atomic>>,
    values: Vec<Sequence>,
}

struct Groups<'a, 'd, 'g> {
    keys: &'a [GroupKey],
    collations: Vec<Collated>,
    /// The variables that are no keys.
    rest: Vec<&'a OwnedName>,
    groups: Vec<Group<'a, 'd, 'g>>,
    index: BTreeMap<String, Vec<usize>>,
}

impl<'a, 'd, 'g> Groups<'a, 'd, 'g> {
    fn new(
        keys: &'a [GroupKey],
        vars: Vec<&'a OwnedName>,
        ctx: &DynamicContext<'_, '_>,
    ) -> Result<Self> {
        let collations = keys
            .iter()
            .map(|k| Collated::new(k.collation.as_deref(), ctx))
            .collect::<Result<Vec<_>>>()?;
        let rest = vars
            .into_iter()
            .filter(|v| !keys.iter().any(|k| k.var == **v))
            .collect();
        let (groups, index) = (Vec::new(), BTreeMap::new());
        Ok(Groups { keys, collations, rest, groups, index })
    }

    /// Adds a tuple to the group that has these keys.
    fn add(&mut self, tuple: Cx<'a, 'd, 'g>, values: Vec<Option<Atomic>>) {
        let Groups { keys, collations, rest, groups, index } = self;
        // A variable bound twice groups by its last value.
        let last =
            |i: usize| !keys[i + 1..].iter().any(|k| k.var == keys[i].var);
        let mut hash = String::new();
        for (i, (value, collated)) in
            values.iter().zip(&*collations).enumerate()
        {
            if last(i) {
                hash.push_str(&bucket(value, collated));
            }
            hash.push('\0');
        }
        let same = |g: &Group<'_, '_, '_>| {
            let pairs = g.keys.iter().zip(&values).zip(&*collations);
            pairs.enumerate().all(|(i, ((a, b), c))| {
                if !last(i) {
                    return true;
                }
                match (a, b) {
                    (None, None) => true,
                    (Some(a), Some(b)) => match c.compare(a, b) {
                        Some(order) => order.is_eq(),
                        None => equal_values(a, b),
                    },
                    _ => false,
                }
            })
        };
        let slot = index.entry(hash).or_default();
        let found = slot.iter().copied().find(|&i| same(&groups[i]));
        let i = found.unwrap_or_else(|| {
            slot.push(groups.len());
            groups.push(Group {
                first: tuple.clone(),
                keys: values,
                values: rest.iter().map(|_| Sequence::empty()).collect(),
            });
            groups.len() - 1
        });
        for (all, var) in groups[i].values.iter_mut().zip(&*rest) {
            let value = tuple.var(var).unwrap_or_default();
            *all = core::mem::take(all).concat(value);
        }
    }

    /// One tuple for each group.
    fn finish(self) -> Vec<Cx<'a, 'd, 'g>> {
        let rest = &self.rest;
        self.groups
            .into_iter()
            .map(|g| bind(&g.first, rest.iter().copied().zip(g.values)))
            .collect()
    }
}

fn is_nan(a: &Atomic) -> bool {
    matches!(a, Atomic::Double(_) | Atomic::Float(_))
        && a.to_f64().is_ok_and(f64::is_nan)
}

type Row<'a, 'd, 'g> = (Vec<Option<Atomic>>, Cx<'a, 'd, 'g>);

struct Rows<'a, 'd, 'g> {
    keys: &'a [OrderKey],
    collations: Vec<Collated>,
    rows: Vec<Row<'a, 'd, 'g>>,
}

impl<'a, 'd, 'g> Rows<'a, 'd, 'g> {
    fn new(
        keys: &'a [OrderKey],
        ctx: &DynamicContext<'_, '_>,
    ) -> Result<Self> {
        let collations = keys
            .iter()
            .map(|k| Collated::new(k.collation.as_deref(), ctx))
            .collect::<Result<Vec<_>>>()?;
        Ok(Rows { keys, collations, rows: Vec::new() })
    }

    /// The tuples in order.
    fn finish(self) -> Result<Vec<Cx<'a, 'd, 'g>>> {
        let Rows { keys, collations, mut rows } = self;
        // Values that compare with the first one compare with each other.
        for (i, collated) in collations.iter().enumerate() {
            let mut values = rows
                .iter()
                .filter_map(|(row, _)| row[i].as_ref())
                .filter(|a| !is_nan(a));
            let Some(first) = values.next() else { continue };
            for value in core::iter::once(first).chain(values) {
                if collated.compare(first, value).is_none()
                    && !matches!(
                        compare_atomic(first, value, false),
                        Ok(Some(_))
                    )
                {
                    return Err(error(
                        ErrorCode::Xpty0004,
                        "the sort keys cannot be compared",
                    ));
                }
            }
        }
        rows.sort_by(|(a, _), (b, _)| {
            for (i, key) in keys.iter().enumerate() {
                // Empty, then NaN, then the values; or the other way.
                let rank = |k: &Option<Atomic>| match k {
                    None => 0,
                    Some(k) if is_nan(k) => 1,
                    Some(_) => 2,
                };
                let (x, y) = (&a[i], &b[i]);
                let ranks = rank(x).cmp(&rank(y));
                let ranks =
                    if key.empty_greatest { ranks.reverse() } else { ranks };
                let order = ranks.then_with(|| match (x, y) {
                    (Some(x), Some(y)) if !is_nan(x) => {
                        collations[i].compare(x, y).unwrap_or_else(|| {
                            compare_atomic(x, y, false)
                                .ok()
                                .flatten()
                                .unwrap_or(Ordering::Equal)
                        })
                    }
                    _ => Ordering::Equal,
                });
                let order =
                    if key.descending { order.reverse() } else { order };
                if order.is_ne() {
                    return order;
                }
            }
            Ordering::Equal
        });
        Ok(rows.into_iter().map(|(_, tuple)| tuple).collect())
    }
}
