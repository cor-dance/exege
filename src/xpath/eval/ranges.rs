// Integer ranges as far as they are read without building their items.
//
// | Expression over a range R | Reads |
// |---|---|
// | `drop-while(R, P)`, `take-while(R, P)` | Items until P changes its answer. The result is a range |
// | `tail(R)`, `trunk(R)` | Nothing. The result is a range |
// | `starts-with-subsequence(R, S)`, `ends-with-subsequence(R, S)` | As many items as S has |
// | `for`, `some` and `every` over R | One item at a time |
// | `fold-left(R, Z, F)`, `fold-right(R, Z, F)` | Items until the result cannot change |
//
// The context's sequence limit bounds the items that are read, so a
// range may be longer than the limit, but no loop is.
use super::library::tasks::{Need, Task};
use super::*;

pub(super) type Range = core::ops::RangeInclusive<i128>;

pub(super) fn exceeded(limit: usize) -> Error {
    Error::new(
        ErrorCode::LimitExceeded,
        format!("range exceeds limit {limit}"),
    )
}

/// Whether the range has more than `limit` items.
pub(super) fn is_longer(r: &Range, limit: usize) -> bool {
    !r.is_empty() && r.end().abs_diff(*r.start()) >= limit as u128
}

fn item(n: i128) -> Result<Sequence> {
    numeric::integer(n).map(Sequence::from)
}

/// The range that a call selects from the range in its first argument.
pub(super) fn select<'g>(
    local: &str,
    args: &[&Expr],
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Option<Range>> {
    // Keywords may come in any order.
    if args.iter().any(|a| matches!(a, Expr::Argument { .. })) {
        return Ok(None);
    }
    let new = !ctx.static_ctx.xpath31;
    match (local, args) {
        ("subsequence", [_, _] | [_, _, _]) => slice_range(args, ctx, host),
        ("tail" | "trunk", [arg]) if new || local == "tail" => {
            let Some(r) = compact_range(arg, ctx, host)? else {
                return Ok(None);
            };
            Ok(Some(match r.into_inner() {
                (lo, hi) if lo >= hi => empty_range(),
                (lo, hi) if local == "tail" => lo + 1..=hi,
                (lo, hi) => lo..=hi - 1,
            }))
        }
        ("drop-while" | "take-while", [arg, test]) if new => {
            let Some(r) = compact_range(arg, ctx, host)? else {
                return Ok(None);
            };
            let f = library::find(FN_NS, local, ctx)?;
            let ty = f.as_ref().and_then(|f| f.param(1));
            let test = eval_expr(test, ctx, host)?;
            let test = function_conversion(&test, ty, ctx)?;
            let test = single_item(&test)?;
            let drop = local == "drop-while";
            let (lo, hi) = r.clone().into_inner();
            for (i, n) in r.clone().enumerate() {
                if i == ctx.max_sequence_len {
                    return Err(exceeded(i));
                }
                let args = [item(n)?, item(i as i128 + 1)?];
                let answer = eval_call_item(test, &args, ctx, host)?;
                if !predicate_value(&answer, ctx)? {
                    return Ok(Some(match drop {
                        true => n..=hi,
                        false if n == lo => empty_range(),
                        false => lo..=n - 1,
                    }));
                }
            }
            Ok(Some(if drop { empty_range() } else { r }))
        }
        _ => Ok(None),
    }
}

/// The first or last `n` items.
pub(super) fn end(r: Range, n: usize, last: bool) -> Range {
    if !is_longer(&r, n) {
        return r;
    }
    let (lo, hi) = r.into_inner();
    if last { hi - n as i128 + 1..=hi } else { lo..=lo + n as i128 - 1 }
}

/// Gives the items of `e` to `visit` until it answers `false`. A loop
/// that `may_stop` reads up to the limit of a longer range.
pub(super) fn each<'g>(
    e: &Expr,
    may_stop: bool,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
    visit: &mut dyn FnMut(Sequence) -> Result<bool>,
) -> Result<()> {
    let limit = ctx.max_sequence_len;
    let Some(r) = compact_range(e, ctx, host)? else {
        for item in eval_expr(e, ctx, host)?.iter() {
            if !visit(Sequence::one(item.clone()))? {
                break;
            }
        }
        return Ok(());
    };
    let longer = is_longer(&r, limit);
    if longer && !may_stop {
        return Err(exceeded(limit));
    }
    for n in end(r, limit, false) {
        if !visit(item(n)?)? {
            return Ok(());
        }
    }
    if longer { Err(exceeded(limit)) } else { Ok(()) }
}

/// The result of a fold over a range, when its action has the form
/// `fn($acc, $item) { if (TEST) then $acc else … }`, or with the
/// branches swapped, and TEST does not use `$item`. Once the action
/// answers `$acc` it does so for every later item, so the fold ends.
pub(super) fn fold(
    r: &Range,
    right: bool,
    zero: &Sequence,
    action: &Sequence,
) -> Result<Option<Task>> {
    let Some((ended, answer)) = action
        .first()
        .filter(|_| action.len() == 1)
        .and_then(|f| ending(f, usize::from(right)))
    else {
        return Ok(None);
    };
    let action = single_item(action)?.clone();
    let order = move |acc: Sequence, item: Sequence| {
        if right { vec![item, acc] } else { vec![acc, item] }
    };
    let mut acc = zero.clone();
    let mut steps = 0;
    let mut r = r.clone();
    let mut tests = false;
    Ok(Some(Box::new(move |value, ctx| {
        match value {
            Some(value) if tests => {
                tests = false;
                if value.effective_boolean_value()? == answer {
                    return Ok(Need::Done(acc.clone()));
                }
            }
            Some(next) => {
                // Test only a result that did not change, since most do.
                let same = match (acc.first(), next.first()) {
                    (Some(Item::Atomic(a)), Some(Item::Atomic(b))) => a == b,
                    (None, None) => true,
                    _ => false,
                };
                acc = next;
                if same && acc.len() < 2 {
                    tests = true;
                    let args = order(acc.clone(), Sequence::empty());
                    return Ok(Need::Call(ended.clone(), args));
                }
            }
            None => {}
        }
        let next = if right { r.next_back() } else { r.next() };
        let Some(n) = next else { return Ok(Need::Done(acc.clone())) };
        if steps == ctx.max_sequence_len {
            return Err(exceeded(steps));
        }
        steps += 1;
        Ok(Need::Call(action.clone(), order(acc.clone(), item(n)?)))
    })))
}

/// The test that ends a fold with this action, as a function of the
/// same parameters, and the answer for which it ends.
fn ending(f: &Item, acc: usize) -> Option<(Item, bool)> {
    let Item::Function(f) = f else { return None };
    let Callable::Inline {
        params,
        ret: None,
        body,
        closure_vars,
        static_ctx,
        sandboxed,
    } = f.downcast_ref::<Callable>()?
    else {
        return None;
    };
    let [(_, None), (_, None)] = &params[..] else { return None };
    let mut body = &**body;
    while let Expr::Sequence(items) = body {
        let [one] = &items[..] else { return None };
        body = one;
    }
    let Expr::If { cond, then_branch, else_branch } = body else {
        return None;
    };
    let is = |q: &QNameRef, i: usize| {
        static_ctx.resolve_var_name(q).is_ok_and(|n| n == params[i].0)
    };
    let kept = |e: &Expr| matches!(e, Expr::VarRef(q) if is(q, acc));
    let answer = if kept(then_branch) {
        true
    } else if kept(else_branch) {
        false
    } else {
        return None;
    };
    let (_, names) = functions::without_names(cond)?;
    if params[0].0 == params[1].0 || names.iter().any(|q| is(q, 1 - acc)) {
        return None;
    }
    let test = Callable::Inline {
        params: params.clone(),
        ret: None,
        body: Arc::new((**cond).clone()),
        closure_vars: closure_vars.clone(),
        static_ctx: static_ctx.clone(),
        sandboxed: *sandboxed,
    };
    Some((Item::Function(XdmFunction::new(None, 2, test)), answer))
}
