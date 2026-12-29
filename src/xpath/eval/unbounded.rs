// Sequences without an end (F&O 4.0 §17.4, `fn:generate`), as far as
// `E[1 to 10]`, `head(E)`, `subsequence(E, 1, 10)` and
// `take-while(E, P)` read them.
use super::*;

/// Whether an expression starts with a call to `fn:generate`.
pub(super) fn starts(e: &Expr, ctx: &DynamicContext<'_, '_>) -> bool {
    if ctx.static_ctx.xpath31 {
        return false;
    }
    let mut e = e;
    loop {
        e = match e {
            Expr::FunctionCall { name, args } if args.len() == 2 => {
                return name.local() == "generate" && is_generate(name, ctx);
            }
            Expr::Arrow { name, args, .. } if args.len() == 1 => {
                return name.local() == "generate" && is_generate(name, ctx);
            }
            Expr::Lookup { base, .. } => base,
            Expr::Sequence(items) if items.len() == 1 => &items[0],
            Expr::Binary { op: BinaryOp::SimpleMap, left, .. } => left,
            _ => return false,
        }
    }
}

fn is_generate(name: &QNameRef, ctx: &DynamicContext<'_, '_>) -> bool {
    ctx.static_ctx
        .resolve_call(name, 2)
        .is_ok_and(|n| n.as_name().uri() == FN_NS)
}

/// Gives the items of `e` to `take` until it answers `false`. The
/// result is `false` when it did.
fn visit<'g>(
    e: &Expr,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
    take: &mut dyn FnMut(Item) -> Result<bool>,
) -> Result<bool> {
    let all = |value: Sequence, take: &mut dyn FnMut(Item) -> Result<bool>| {
        for item in value {
            if !take(item)? {
                return Ok(false);
            }
        }
        Ok(true)
    };
    if let Expr::Sequence(items) = e {
        for e in items {
            if !visit(e, ctx, host, take)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if !starts(e, ctx) {
        return all(eval_expr(e, ctx, host)?, take);
    }
    let (init, step) = match e {
        Expr::FunctionCall { args, .. } => (&args[0], &args[1]),
        Expr::Arrow { base, args, .. } => (&**base, &args[0]),
        Expr::Lookup { base, key } => {
            return visit(base, ctx, host, &mut |item| {
                let one = Sequence::one(item);
                all(eval_lookup(&one, key, ctx, host)?, take)
            });
        }
        Expr::Binary { left, right, .. } => {
            // The size is unknown, so `last()` counts what came so far.
            let mut at = 0;
            return visit(left, ctx, host, &mut |item| {
                at += 1;
                let inner = ctx.with_focus(item, at, at);
                all(eval_expr(right, &inner, host)?, take)
            });
        }
        _ => return all(eval_expr(e, ctx, host)?, take),
    };
    let f = library::find(FN_NS, "generate", ctx)?;
    let ty = f.as_ref().and_then(|f| f.param(1));
    let step = function_conversion(&eval_expr(step, ctx, host)?, ty, ctx)?;
    let step = single_item(&step)?;
    let mut now = eval_expr(init, ctx, host)?;
    let mut at = 0;
    while let Some(item) = now.first() {
        let item = item.clone();
        if now.len() > 1 {
            return Err(Error::new(
                ErrorCode::Xpty0004,
                "generate expects one item at a time",
            ));
        }
        if !take(item)? {
            return Ok(false);
        }
        at += 1;
        let place = Sequence::from(Atomic::integer(at));
        now = eval_call_item(step, &[now, place], ctx, host)?;
    }
    Ok(true)
}

/// The first `n` items.
pub(super) fn first<'g>(
    e: &Expr,
    n: usize,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    let mut out = Sequence::empty();
    let n = n.min(ctx.max_sequence_len);
    if n > 0 {
        visit(e, ctx, host, &mut |item| {
            out.push(item);
            Ok(out.len() < n)
        })?;
    }
    Ok(out)
}

/// `take-while(e, predicate)`.
pub(super) fn take_while<'g>(
    e: &Expr,
    predicate: &Expr,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    let f = library::find(FN_NS, "take-while", ctx)?;
    let ty = f.as_ref().and_then(|f| f.param(1));
    let test = eval_expr(predicate, ctx, host)?;
    let test = function_conversion(&test, ty, ctx)?;
    let test = single_item(&test)?;
    let mut out = Sequence::empty();
    visit(e, ctx, host, &mut |item| {
        let at = Sequence::from(Atomic::integer(out.len() as i64 + 1));
        let args = [Sequence::one(item.clone()), at];
        let keep = eval_call_item(test, &args, ctx, host)?;
        let keep = predicate_value(&keep, ctx)?;
        if keep {
            out.push(item);
        }
        Ok(keep && out.len() < ctx.max_sequence_len)
    })?;
    Ok(out)
}

/// The largest position that constant predicates select.
pub(super) fn reach<'g>(
    predicates: &[Expr],
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Option<usize>> {
    let Some(first) = predicates.first() else { return Ok(None) };
    let first = match first {
        // `position() = 1`
        Expr::Binary {
            op: BinaryOp::GenEq | BinaryOp::ValEq,
            left,
            right,
        } if matches!(&**left, Expr::FunctionCall { name, args }
                if args.is_empty() && name.local() == "position") =>
        {
            right
        }
        e => e,
    };
    if !is_constant(first) {
        return Ok(None);
    }
    let value = eval_expr(first, ctx, host)?;
    Ok(each::places(&value, ctx)
        .map(|p| p.into_iter().fold(0.0, f64::max) as usize))
}
