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
//! A tuple is a context with the clauses' variables bound. Each clause
//! passes its tuples on to the next one, so only `group by` and `order
//! by`, which need the whole stream, hold it in memory.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::Cell;
use core::cmp::Ordering;

use exi::OwnedName;

use super::ast::*;
use super::eval::check_type;
use super::parser::error;
use crate::xdm::{Atomic, Item, Sequence};
use core::ops::ControlFlow;

use crate::xpath::eval::build::{Host, optional_atomic};
use crate::xpath::eval::{
    Collated, compare_atomic, equal_values, eval_expr, jvalues,
};
use crate::xpath::{DynamicContext, Expr};
use crate::{ErrorCode, Result};

type Flow = ControlFlow<()>;

type Emit<'a, 'd, 'g> =
    &'a mut dyn FnMut(&DynamicContext<'d, 'g>) -> Result<Flow>;

pub(super) fn eval<'g>(
    clauses: &[FlworClause],
    ret: &Expr,
    ctx: &DynamicContext<'_, 'g>,
    host: Host<'_, 'g>,
) -> Result<Sequence> {
    let mut out = Sequence::empty();
    let _ = tuples(clauses, ctx, host, &mut |tuple| {
        let value = eval_expr(ret, tuple, host)?;
        out = core::mem::take(&mut out).concat(value);
        Ok(Flow::Continue(()))
    })?;
    Ok(out)
}

/// Emits the tuples `clauses` produce from the one tuple `ctx`.
fn tuples<'d, 'g>(
    clauses: &[FlworClause],
    ctx: &DynamicContext<'d, 'g>,
    host: Host<'_, 'g>,
    emit: Emit<'_, 'd, 'g>,
) -> Result<Flow> {
    let blocking = |c: &FlworClause| {
        matches!(c, FlworClause::GroupBy(_) | FlworClause::OrderBy(_))
    };
    let Some(k) = clauses.iter().rposition(blocking) else {
        let counts: Vec<_> = clauses.iter().map(|_| Cell::new(0)).collect();
        return stream(clauses, &counts, ctx, host, emit);
    };
    let mut all = Vec::new();
    let _ = tuples(&clauses[..k], ctx, host, &mut |tuple| {
        all.push(tuple.clone());
        Ok(Flow::Continue(()))
    })?;
    let all = match &clauses[k] {
        FlworClause::GroupBy(keys) => {
            group(keys, bound(&clauses[..k]), all, host)?
        }
        FlworClause::OrderBy(keys) => order(keys, all, host)?,
        _ => all,
    };
    let rest = &clauses[k + 1..];
    let counts: Vec<_> = rest.iter().map(|_| Cell::new(0)).collect();
    for tuple in all {
        if stream(rest, &counts, &tuple, host, emit)?.is_break() {
            return Ok(Flow::Break(()));
        }
    }
    Ok(Flow::Continue(()))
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

fn stream<'d, 'g>(
    clauses: &[FlworClause],
    counts: &[Cell<usize>],
    ctx: &DynamicContext<'d, 'g>,
    host: Host<'_, 'g>,
    emit: Emit<'_, 'd, 'g>,
) -> Result<Flow> {
    let Some((clause, rest)) = clauses.split_first() else {
        return emit(ctx);
    };
    let left = &counts[1..];
    match clause {
        FlworClause::For { var, ty, allowing_empty, at, expr } => {
            let seq = eval_expr(expr, ctx, host)?;
            let mut bind = |value, position| {
                let mut tuple = ctx.clone();
                let value = typed(value, ty.as_ref(), ctx)?;
                tuple.bind_var(var.clone(), value);
                if let Some(at) = at {
                    tuple.bind_var(at.clone(), integer(position));
                }
                stream(rest, left, &tuple, host, emit)
            };
            if seq.is_empty() && *allowing_empty {
                return bind(Sequence::empty(), 0);
            }
            for (i, item) in seq.into_iter().enumerate() {
                if bind(Sequence::one(item), i + 1)?.is_break() {
                    return Ok(Flow::Break(()));
                }
            }
            Ok(Flow::Continue(()))
        }
        FlworClause::ForMember { var, ty, at, expr } => {
            let seq = eval_expr(expr, ctx, host)?;
            let mut pos = 0;
            for item in seq.iter().flat_map(jvalues) {
                let Item::Array(arr) = item else {
                    return Err(error(
                        ErrorCode::Xpty0004,
                        "for member expects arrays",
                    ));
                };
                for member in arr.members() {
                    pos += 1;
                    let mut tuple = ctx.clone();
                    let value = typed(member.clone(), ty.as_ref(), ctx)?;
                    tuple.bind_var(var.clone(), value);
                    if let Some(at) = at {
                        tuple.bind_var(at.clone(), integer(pos));
                    }
                    if stream(rest, left, &tuple, host, emit)?.is_break() {
                        return Ok(Flow::Break(()));
                    }
                }
            }
            Ok(Flow::Continue(()))
        }
        FlworClause::ForMap { key, key_ty, value, value_ty, at, expr } => {
            let seq = eval_expr(expr, ctx, host)?;
            let mut pos = 0;
            for item in seq.iter().flat_map(jvalues) {
                let Item::Map(map) = item else {
                    return Err(error(
                        ErrorCode::Xpty0004,
                        "for key/value expects maps",
                    ));
                };
                for (k, v) in map.entries() {
                    pos += 1;
                    let mut tuple = ctx.clone();
                    if let Some(key) = key {
                        let kv = typed(
                            Sequence::from(k.clone()),
                            key_ty.as_ref(),
                            ctx,
                        )?;
                        tuple.bind_var(key.clone(), kv);
                    }
                    if let Some(value) = value {
                        let vv = typed(v.clone(), value_ty.as_ref(), ctx)?;
                        tuple.bind_var(value.clone(), vv);
                    }
                    if let Some(at) = at {
                        tuple.bind_var(at.clone(), integer(pos));
                    }
                    if stream(rest, left, &tuple, host, emit)?.is_break() {
                        return Ok(Flow::Break(()));
                    }
                }
            }
            Ok(Flow::Continue(()))
        }
        FlworClause::Let { var, ty, expr } => {
            let value = typed(eval_expr(expr, ctx, host)?, ty.as_ref(), ctx)?;
            let mut tuple = ctx.clone();
            tuple.bind_var(var.clone(), value);
            stream(rest, left, &tuple, host, emit)
        }
        FlworClause::Where(cond) => {
            if eval_expr(cond, ctx, host)?.effective_boolean_value()? {
                return stream(rest, left, ctx, host, emit);
            }
            Ok(Flow::Continue(()))
        }
        FlworClause::While(cond) => {
            if eval_expr(cond, ctx, host)?.effective_boolean_value()? {
                return stream(rest, left, ctx, host, emit);
            }
            Ok(Flow::Break(()))
        }
        FlworClause::Trace { value, label } => {
            let _ = eval_expr(value, ctx, host)?;
            if let Some(label) = label {
                let _ = eval_expr(label, ctx, host)?;
            }
            stream(rest, left, ctx, host, emit)
        }
        FlworClause::Count(var) => {
            counts[0].set(counts[0].get() + 1);
            let mut tuple = ctx.clone();
            tuple.bind_var(var.clone(), integer(counts[0].get()));
            stream(rest, left, &tuple, host, emit)
        }
        FlworClause::Window(w) => window(w, ctx, host, &mut |tuple| {
            stream(rest, left, tuple, host, emit)
        }),
        FlworClause::GroupBy(_) | FlworClause::OrderBy(_) => {
            unreachable!("tuples() handles the blocking clauses")
        }
    }
}

/// Binds a condition's variables at `i` and evaluates it.
fn holds<'d, 'g>(
    cond: &WindowCondition,
    items: &[Item],
    i: usize,
    ctx: &DynamicContext<'d, 'g>,
    host: Host<'_, 'g>,
) -> Result<(bool, DynamicContext<'d, 'g>)> {
    let mut tuple = ctx.clone();
    let at = |i: Option<usize>| -> Sequence {
        i.and_then(|i| items.get(i)).cloned().into_iter().collect()
    };
    let values = [
        (&cond.item, at(Some(i))),
        (&cond.at, integer(i + 1)),
        (&cond.previous, at(i.checked_sub(1))),
        (&cond.next, at(Some(i + 1))),
    ];
    for (name, value) in values {
        if let Some(name) = name {
            tuple.bind_var(name.clone(), value);
        }
    }
    let when = eval_expr(&cond.when, &tuple, host)?;
    Ok((when.effective_boolean_value()?, tuple))
}

fn window<'d, 'g>(
    w: &Window,
    ctx: &DynamicContext<'d, 'g>,
    host: Host<'_, 'g>,
    emit: Emit<'_, 'd, 'g>,
) -> Result<Flow> {
    let items: Vec<Item> =
        eval_expr(&w.expr, ctx, host)?.into_iter().collect();
    let mut i = 0;
    while i < items.len() {
        let (starts, tuple) = holds(&w.start, &items, i, ctx, host)?;
        if !starts {
            i += 1;
            continue;
        }
        // The window is items[i..end].
        let mut end = i + 1;
        let mut closed = None;
        match &w.end {
            Some(cond) => {
                end = i;
                while end < items.len() && closed.is_none() {
                    let (ends, t) = holds(cond, &items, end, &tuple, host)?;
                    closed = ends.then_some(t);
                    end += 1;
                }
                if closed.is_none() && !w.only_end {
                    // The last item ends an open window.
                    let last = items.len() - 1;
                    closed = Some(holds(cond, &items, last, &tuple, host)?.1);
                }
            }
            None => {
                while end < items.len()
                    && !holds(&w.start, &items, end, ctx, host)?.0
                {
                    end += 1;
                }
                closed = Some(tuple);
            }
        }
        if let Some(mut tuple) = closed {
            let value = items[i..end].iter().cloned().collect();
            let value = typed(value, w.ty.as_ref(), ctx)?;
            tuple.bind_var(w.var.clone(), value);
            if emit(&tuple)?.is_break() {
                return Ok(Flow::Break(()));
            }
        }
        i = if w.sliding { i + 1 } else { end };
    }
    Ok(Flow::Continue(()))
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

fn group<'d, 'g>(
    keys: &[GroupKey],
    vars: Vec<&OwnedName>,
    tuples: Vec<DynamicContext<'d, 'g>>,
    host: Host<'_, 'g>,
) -> Result<Vec<DynamicContext<'d, 'g>>> {
    struct Group<'d, 'g> {
        first: DynamicContext<'d, 'g>,
        keys: Vec<Option<Atomic>>,
        values: Vec<Sequence>,
    }
    let Some(ctx) = tuples.first() else { return Ok(tuples) };
    let collations = keys
        .iter()
        .map(|k| Collated::new(k.collation.as_deref(), ctx))
        .collect::<Result<Vec<_>>>()?;
    let rest: Vec<_> = vars
        .into_iter()
        .filter(|v| !keys.iter().any(|k| k.var == **v))
        .collect();
    // A variable bound twice groups by its last value.
    let last = |i: usize| !keys[i + 1..].iter().any(|k| k.var == keys[i].var);
    let mut groups: Vec<Group<'d, 'g>> = Vec::new();
    let mut index: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for mut tuple in tuples {
        let mut values = Vec::new();
        let mut hash = String::new();
        for (i, (key, collated)) in keys.iter().zip(&collations).enumerate() {
            let value = match &key.expr {
                Some(e) => eval_expr(e, &tuple, host)?,
                None => tuple.var(&key.var).unwrap_or_default(),
            };
            let mut value = optional_atomic(&value, &tuple)?;
            if let Some(ty) = &key.ty {
                let seq = value.into_iter().map(Item::from).collect();
                value =
                    optional_atomic(&check_type(&seq, ty, &tuple)?, &tuple)?;
            }
            if let Some(Atomic::UntypedAtomic(s)) = value {
                value = Some(Atomic::String(s));
            }
            let seq = value.iter().cloned().map(Item::from).collect();
            tuple.bind_var(key.var.clone(), seq);
            if last(i) {
                hash.push_str(&bucket(&value, collated));
            }
            hash.push('\0');
            values.push(value);
        }
        let same = |g: &Group<'_, '_>| {
            let pairs = g.keys.iter().zip(&values).zip(&collations);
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
        for (all, var) in groups[i].values.iter_mut().zip(&rest) {
            let value = tuple.var(var).unwrap_or_default();
            *all = core::mem::take(all).concat(value);
        }
    }
    Ok(groups
        .into_iter()
        .map(|mut g| {
            for (var, value) in rest.iter().zip(g.values) {
                g.first.bind_var((*var).clone(), value);
            }
            g.first
        })
        .collect())
}

fn is_nan(a: &Atomic) -> bool {
    matches!(a, Atomic::Double(_) | Atomic::Float(_))
        && a.to_f64().is_ok_and(f64::is_nan)
}

fn order<'d, 'g>(
    keys: &[OrderKey],
    tuples: Vec<DynamicContext<'d, 'g>>,
    host: Host<'_, 'g>,
) -> Result<Vec<DynamicContext<'d, 'g>>> {
    let Some(ctx) = tuples.first() else { return Ok(tuples) };
    let collations = keys
        .iter()
        .map(|k| Collated::new(k.collation.as_deref(), ctx))
        .collect::<Result<Vec<_>>>()?;
    let mut rows = Vec::with_capacity(tuples.len());
    for tuple in tuples {
        let mut row = Vec::with_capacity(keys.len());
        for key in keys {
            let value = eval_expr(&key.expr, &tuple, host)?;
            row.push(match optional_atomic(&value, &tuple)? {
                Some(Atomic::UntypedAtomic(s)) => Some(Atomic::String(s)),
                other => other,
            });
        }
        rows.push((row, tuple));
    }
    // Values that compare with the first one compare with each other.
    for (i, collated) in collations.iter().enumerate() {
        let mut values = rows
            .iter()
            .filter_map(|(row, _)| row[i].as_ref())
            .filter(|a| !is_nan(a));
        let Some(first) = values.next() else { continue };
        for value in core::iter::once(first).chain(values) {
            if collated.compare(first, value).is_none()
                && !matches!(compare_atomic(first, value, false), Ok(Some(_)))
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
            let order = if key.descending { order.reverse() } else { order };
            if order.is_ne() {
                return order;
            }
        }
        Ordering::Equal
    });
    Ok(rows.into_iter().map(|(_, tuple)| tuple).collect())
}
