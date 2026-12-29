// The loop that evaluates expressions.
//
// `run` keeps the unfinished expressions in a `Vec`, so a chain such as
// `1 + 1 + …` or `a/b/…` can be as long as memory allows. An expression
// starts in `Run::start`. It gives its value, or it leaves a `Frame` and
// names the expression to evaluate next. `Run::resume` gives that value
// to the frame, which does the same.
//
// Neither calls the other, nor `run`. What still recurses is what
// `eval_other`, `eval_operand` and the function library evaluate.
use alloc::collections::BTreeMap;
use core::cell::OnceCell;
use core::ops::Deref;

use super::each::{Head, Items, Kind, Loop, Sift};
use super::library::tasks::{Need, Task};
use super::work::{Stage, Work};
use super::*;

type Host<'a, 'g> = Option<&'a dyn HostFunctions<'g>>;
pub(crate) type Context<'d, 'g> = DynamicContext<'d, 'g>;

/// Evaluates an expression.
pub(crate) fn eval_expr<'g>(
    expr: &Expr,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    match simple(expr, ctx, host) {
        Some(value) => value,
        None => run(Next::Eval(expr, Cx::Given(ctx)), host),
    }
}

/// Whether [`bare`] can evaluate an expression.
#[inline]
fn is_bare(expr: &Expr) -> bool {
    match expr {
        Expr::Literal(_)
        | Expr::ContextItem
        | Expr::Root
        | Expr::VarRef(_) => true,
        Expr::Step(step) => step.predicates.is_empty(),
        // Only common functions of the library. A query's own functions
        // need the loop.
        Expr::FunctionCall {
            name: QNameRef::Prefixed { prefix, local },
            args,
        } => {
            args.is_empty()
                && prefix.as_deref().is_none_or(|p| p == "fn")
                && matches!(
                    &**local,
                    "position"
                        | "last"
                        | "true"
                        | "false"
                        | "string"
                        | "name"
                        | "local-name"
                        | "number"
                        | "data"
                )
        }
        _ => false,
    }
}

/// Evaluates an expression that has no parts to wait for.
#[inline]
fn bare<'g>(
    expr: &Expr,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    match expr {
        Expr::Literal(a) => Ok(Sequence::from(a.clone())),
        Expr::FunctionCall { name, .. } => {
            let name = resolve_call(name, 0, ctx, host)?;
            eval_resolved_call(&name, &[], ctx, host)
        }
        Expr::Step(step) => at_each(ctx, |ctx| {
            let (found, _) = step_nodes(step, ctx)?;
            let reverse = step.axis.is_reverse();
            Ok(Sift::new(found, &[], reverse, Cx::Given(ctx)).finish())
        }),
        _ => eval_other(expr, ctx, host),
    }
}

/// Evaluates a step from the context item, or from each item of the
/// context value.
#[inline]
fn at_each<'d, 'g>(
    ctx: &Context<'d, 'g>,
    step: impl Fn(&Context<'d, 'g>) -> Result<Sequence>,
) -> Result<Sequence> {
    match &ctx.context_value {
        Some(value) => each_node(value, ctx, step),
        None => step(ctx),
    }
}

/// Whether an expression is one operator between parts that `is_part`
/// accepts.
#[inline]
fn is_operator(expr: &Expr, is_part: impl Fn(&Expr) -> bool) -> bool {
    match expr {
        Expr::Binary { op, left, right } => {
            !matches!(
                op,
                BinaryOp::Or
                    | BinaryOp::And
                    | BinaryOp::Otherwise
                    | BinaryOp::SimpleMap
            ) && is_part(left)
                && is_part(right)
        }
        Expr::Path { base, step } => {
            matches!(**step, Expr::Step(_)) && is_part(base) && is_part(step)
        }
        _ => false,
    }
}

/// Evaluates an operator between parts that `part` evaluates.
#[inline]
fn operator<'d, 'g>(
    expr: &Expr,
    ctx: &Context<'d, 'g>,
    part: impl Fn(&Expr, &Context<'d, 'g>) -> Result<Sequence>,
) -> Result<Sequence> {
    match expr {
        Expr::Binary { op, left, right } => {
            let left = part(left, ctx)?;
            combine(*op, left, part(right, ctx)?, ctx)
        }
        Expr::Path { base, step } => {
            simple_path(part(base, ctx)?, step, ctx, part)
        }
        _ => unreachable!("`is_operator` accepts no other"),
    }
}

/// Whether [`small`] can evaluate an expression: it is one part, or at
/// most two operators deep.
#[inline]
fn is_small(expr: &Expr, is_part: impl Fn(&Expr) -> bool) -> bool {
    // A comparison with a range does not build the range.
    let is_inner = |e: &Expr| {
        is_part(e)
            || is_operator(e, &is_part)
                && !matches!(e, Expr::Binary { op: BinaryOp::To, .. })
    };
    is_part(expr) || is_operator(expr, is_inner)
}

/// Evaluates operators, and with `part` what they are between.
#[inline]
fn small<'d, 'g>(
    expr: &Expr,
    ctx: &Context<'d, 'g>,
    part: impl Fn(&Expr, &Context<'d, 'g>) -> Result<Sequence>,
) -> Result<Sequence> {
    let is_operator =
        |e: &Expr| matches!(e, Expr::Binary { .. } | Expr::Path { .. });
    if !is_operator(expr) {
        return part(expr, ctx);
    }
    operator(expr, ctx, |e, ctx| {
        if is_operator(e) { operator(e, ctx, &part) } else { part(e, ctx) }
    })
}

/// Whether [`leaf`] can evaluate an expression. A step can if its
/// predicates are small.
#[inline]
fn is_leaf(expr: &Expr) -> bool {
    match expr {
        Expr::Step(step) => {
            step.predicates.iter().all(|p| is_small(p, is_bare))
        }
        _ => is_bare(expr),
    }
}

/// Evaluates an expression that has no operands to wait for.
#[inline]
fn leaf<'g>(
    expr: &Expr,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    match expr {
        Expr::Step(step) if !step.predicates.is_empty() => {
            at_each(ctx, |ctx| {
                let (found, predicates) = step_nodes(step, ctx)?;
                let reverse = step.axis.is_reverse();
                let cx = Cx::Given(ctx);
                let mut sift = Sift::new(found, predicates, reverse, cx);
                sift.next(|e, ctx| {
                    Some(small(e, ctx, |e, ctx| bare(e, ctx, host)))
                })?;
                Ok(sift.finish())
            })
        }
        _ => bare(expr, ctx, host),
    }
}

/// The value of an expression that needs no frame, since it is small.
/// Most operands are, and a frame for each would cost more than its
/// value.
#[inline]
fn simple<'g>(
    expr: &Expr,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Option<Result<Sequence>> {
    is_small(expr, is_leaf)
        .then(|| small(expr, ctx, |e, ctx| leaf(e, ctx, host)))
}

/// The items that satisfy the predicates.
#[cfg(feature = "xslt")]
pub(crate) fn apply_predicates<'g>(
    items: Sequence,
    predicates: &[Expr],
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    let sift = Sift::new(items, predicates, false, Cx::Given(ctx));
    run(Next::Sift(Box::new(sift)), host)
}

/// Calls a function by name.
pub(super) fn eval_resolved_call<'g>(
    name: &OwnedName,
    vals: &[Sequence],
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    match start_call(name, vals, ctx, host)? {
        Outcome::Need(Need::Done(value)) => Ok(value),
        outcome => run(Next::Begin(outcome, Cx::Given(ctx)), host),
    }
}

/// Calls a function item.
pub(crate) fn eval_call_item<'g>(
    callee: &Item,
    args: &[Sequence],
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    if let Some((body, ret, inner)) = enter_inline(callee, args, ctx)? {
        let res = eval_expr(body, &inner, host)?;
        return function_conversion(&res, ret, &inner);
    }
    let call = Next::Call(callee.clone(), args.to_vec(), Cx::Given(ctx));
    run(call, host)
}

/// Calls a function that a query declares.
#[cfg(feature = "xquery")]
pub(crate) fn eval_invocation<'g>(
    call: crate::xquery::program::Invocation<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    let cx = Cx::Made(call.ctx.clone());
    run(Next::Begin(Outcome::Declared(Box::new(call)), cx), host)
}

fn run<'a, 'd, 'g>(
    first: Next<'a, 'd, 'g>,
    host: Host<'a, 'g>,
) -> Result<Sequence> {
    let kept = List::default();
    let mut next = first;
    let mut run = Run {
        host,
        stack: Vec::new(),
        known: BTreeMap::new(),
        last: None,
        free: &kept,
    };
    loop {
        let result = match next {
            Next::Eval(expr, cx) => run.start(expr, cx),
            Next::Call(f, args, cx) => run.call(f, args, cx),
            Next::Begin(outcome, cx) => run.begin(outcome, cx),
            Next::Loop(head, input, cx) => run.input(head, input, cx),
            #[cfg(feature = "xslt")]
            Next::Sift(sift) => run.sift(sift),
            Next::Value(value) => match run.stack.pop() {
                Some(frame) => run.resume(frame, value),
                None => return Ok(value),
            },
        };
        next = match result {
            Ok(next) => next,
            Err(error) => run.unwind(error)?,
        };
    }
}

/// What a frame can borrow from while the loop runs.
enum Kept {
    /// The body of a function.
    Body(Arc<Expr>),
    #[cfg(feature = "xquery")]
    Declared(Rc<crate::xquery::prolog::Function>),
    #[cfg(feature = "xquery")]
    Instance(Rc<crate::xquery::program::Instance>),
}

/// A list that keeps things alive, and never moves them.
#[derive(Default)]
struct List(OnceCell<Box<(Kept, List)>>);

impl Drop for List {
    fn drop(&mut self) {
        let mut next = self.0.take();
        while let Some(mut kept) = next {
            next = kept.1.0.take();
        }
    }
}

/// The context of an expression: that of the caller, or one made here.
pub(crate) enum Cx<'a, 'd, 'g> {
    Given(&'a Context<'d, 'g>),
    Made(Rc<Context<'d, 'g>>),
}

impl Clone for Cx<'_, '_, '_> {
    fn clone(&self) -> Self {
        match self {
            Cx::Given(c) => Cx::Given(c),
            Cx::Made(c) => Cx::Made(c.clone()),
        }
    }
}

impl<'d, 'g> Deref for Cx<'_, 'd, 'g> {
    type Target = Context<'d, 'g>;

    fn deref(&self) -> &Self::Target {
        match self {
            Cx::Given(c) => c,
            Cx::Made(c) => c,
        }
    }
}

impl<'d, 'g> From<Context<'d, 'g>> for Cx<'_, 'd, 'g> {
    fn from(ctx: Context<'d, 'g>) -> Self {
        Cx::Made(Rc::new(ctx))
    }
}

impl<'d, 'g> Cx<'_, 'd, 'g> {
    pub(super) fn shared(&self) -> Rc<Context<'d, 'g>> {
        match self {
            Cx::Given(c) => Rc::new((*c).clone()),
            Cx::Made(c) => c.clone(),
        }
    }
}

/// What the loop does next.
enum Next<'a, 'd, 'g> {
    Eval(&'a Expr, Cx<'a, 'd, 'g>),
    /// Calls a function item.
    Call(Item, Vec<Sequence>, Cx<'a, 'd, 'g>),
    /// Goes on with a call by name.
    Begin(Outcome<'d, 'g>, Cx<'a, 'd, 'g>),
    /// Starts a loop over the items of an expression.
    Loop(Head<'a>, &'a Expr, Cx<'a, 'd, 'g>),
    /// Goes on with predicates.
    #[cfg(feature = "xslt")]
    Sift(Box<Sift<'a, 'd, 'g>>),
    /// The value of the expression that was started last.
    Value(Sequence),
}

/// An expression that waits for the value of another one.
enum Frame<'a, 'd, 'g> {
    /// Waits for its first operand.
    First(&'a Expr, Cx<'a, 'd, 'g>),
    /// Waits for the right side of an operator.
    Right(BinaryOp, Sequence, Cx<'a, 'd, 'g>),
    /// `A, B`: the parts left, and the value so far.
    Comma(&'a [Expr], Sequence, Cx<'a, 'd, 'g>),
    /// `A ! B`: the value so far.
    Map(Box<Each<'a, 'd, 'g>>, Sequence),
    /// `A / B`: what the steps found so far.
    Path(Box<(Each<'a, 'd, 'g>, Found)>, Cx<'a, 'd, 'g>),
    /// A loop over a range that waits for its start.
    From(Box<Head<'a>>, &'a Expr, Cx<'a, 'd, 'g>),
    /// A loop over a range that waits for its end.
    To(Box<Head<'a>>, Sequence, Cx<'a, 'd, 'g>),
    /// A loop that waits for its input.
    Input(Box<Head<'a>>, Cx<'a, 'd, 'g>),
    /// `for`, `some` and `every`: waits for the body.
    Loop(Box<Loop<'a, 'd, 'g>>),
    /// `E[P]`: waits for the predicate.
    Sift(Box<Sift<'a, 'd, 'g>>),
    /// `let`: the variable that waits, and the bindings left.
    Let(&'a QNameRef, &'a [(QNameRef, Expr)], &'a Expr, Rc<Context<'d, 'g>>),
    /// The arguments of a call by name.
    Call(Box<Call<'a>>, Cx<'a, 'd, 'g>),
    /// The arguments of a call of a function item.
    Apply(Item, &'a [Option<Expr>], Vec<Sequence>, Cx<'a, 'd, 'g>),
    /// A call of a function item that declares the type of its result.
    Returns(Item, Cx<'a, 'd, 'g>),
    /// The body of a library function that is written in XPath.
    Library(Rc<library::Function>, Cx<'a, 'd, 'g>),
    /// A function that calls the functions it is given.
    Task(Task, Cx<'a, 'd, 'g>),
    /// An expression with several parts.
    Work(Box<dyn Work<'a, 'd, 'g> + 'a>),
    /// The end of a call into another query. This was the host.
    #[cfg(feature = "xquery")]
    Host(Host<'a, 'g>),
}

/// One expression, for each item of a sequence.
struct Each<'a, 'd, 'g> {
    expr: &'a Expr,
    items: Sequence,
    at: usize,
    ctx: Rc<Context<'d, 'g>>,
    /// Whether the value is not nodes but the keys of a JNode's
    /// children. It has no focus then (XPath 4.0 §4.7.3).
    keys: bool,
}

impl<'a, 'd, 'g> Each<'a, 'd, 'g> {
    fn new(expr: &'a Expr, items: Sequence, cx: &Cx<'a, 'd, 'g>) -> Self {
        Each { expr, items, at: 0, ctx: cx.shared(), keys: false }
    }

    fn next(&mut self) -> Option<Next<'a, 'd, 'g>> {
        let item = self.items.get(self.at)?.clone();
        self.at += 1;
        // The last item's context is reused if nothing kept it.
        let ctx = Rc::make_mut(&mut self.ctx);
        let focus = !(self.keys && matches!(item, Item::JNode(_)));
        ctx.context_item = focus.then_some(item);
        ctx.context_value = None;
        ctx.position = if focus { self.at } else { 0 };
        ctx.size = if focus { self.items.len() } else { 0 };
        Some(Next::Eval(self.expr, Cx::Made(self.ctx.clone())))
    }
}

struct Call<'a> {
    name: OwnedName,
    /// The left side of `=>`.
    base: Option<&'a Expr>,
    args: &'a [Expr],
    vals: Vec<Sequence>,
}

struct Run<'a, 'd, 'g> {
    host: Host<'a, 'g>,
    stack: Vec<Frame<'a, 'd, 'g>>,
    /// Where the list has each thing, by its address.
    known: BTreeMap<*const (), &'a Kept>,
    /// What was asked for last.
    last: Option<(*const (), &'a Kept)>,
    /// The end of the list.
    free: &'a List,
}

impl<'a, 'd, 'g> Run<'a, 'd, 'g> {
    /// Evaluates `first`, then goes on with `expr`.
    fn first(
        &mut self,
        expr: &'a Expr,
        first: &'a Expr,
        cx: Cx<'a, 'd, 'g>,
    ) -> Result<Next<'a, 'd, 'g>> {
        if let Some(value) = simple(first, &cx, self.host) {
            return self.after_first(expr, value?, cx);
        }
        self.stack.push(Frame::First(expr, cx.clone()));
        Ok(Next::Eval(first, cx))
    }

    fn start(
        &mut self,
        expr: &'a Expr,
        cx: Cx<'a, 'd, 'g>,
    ) -> Result<Next<'a, 'd, 'g>> {
        let host = self.host;
        Ok(match expr {
            Expr::Binary { op, left, right } => {
                if is_general(*op) && !cx.static_ctx.compat {
                    if let Some(found) =
                        compare_range(*op, left, right, &cx, host)?
                    {
                        return Ok(Next::Value(found));
                    }
                }
                self.first(expr, left, cx)?
            }
            Expr::Path { base, step } => {
                // Resolve a step even if the path has no input nodes.
                if let Expr::FunctionCall { name, args } = &**step {
                    resolve_call(name, args.len(), &cx, host)?;
                }
                self.first(expr, base, cx)?
            }
            Expr::Filter { base, predicates } => {
                match filter_shortcut(base, predicates, &cx, host)? {
                    Some((items, predicates)) => {
                        let sift = Sift::new(items, predicates, false, cx);
                        self.sift(Box::new(sift))?
                    }
                    None => self.first(expr, base, cx)?,
                }
            }
            Expr::Step(_) if is_leaf(expr) => {
                Next::Value(leaf(expr, &cx, host)?)
            }
            Expr::Step(_) | Expr::DynamicStep { .. }
                if cx.context_value.is_some() =>
            {
                let value = cx.context_value.clone().unwrap_or_default();
                let each = Each::new(expr, value, &cx);
                self.path(Box::new((each, Found::default())), cx)?
            }
            Expr::Step(step) => {
                let (found, predicates) = step_nodes(step, &cx)?;
                let reverse = step.axis.is_reverse();
                let sift = Sift::new(found, predicates, reverse, cx);
                self.sift(Box::new(sift))?
            }
            Expr::DynamicStep { keys, .. } => {
                cx.require_context_item()?;
                let inner = Cx::Made(Rc::new(cx.without_focus()));
                self.stack.push(Frame::First(expr, cx));
                Next::Eval(keys, inner)
            }
            #[cfg(feature = "xquery")]
            Expr::XQuery(e) => {
                let mut work = crate::xquery::eval::start(e, cx);
                let step = work.next(None)?;
                self.work(work, step)?
            }
            Expr::Construct { kind, name, content } => {
                let mut work = build::computed(*kind, name, content, cx)?;
                let step = work.next(None)?;
                self.work(Box::new(work), step)?
            }
            Expr::For { bindings, body } => {
                bindings_loop(Kind::For, bindings, body, cx)
            }
            Expr::Quantified { every, bindings, satisfies } => {
                let kind = |name| Kind::Quantified(*every, name);
                bindings_loop(kind, bindings, satisfies, cx)
            }
            Expr::ForEach { over, name, value, position, input, body } => {
                let names = [name.as_ref(), value.as_ref(), position.as_ref()];
                let kind = Kind::Over(*over, names);
                Next::Loop(Head { kind, rest: &[], body }, input, cx)
            }
            Expr::Convert { expr: first, .. }
            | Expr::Unary { expr: first, .. }
            | Expr::InstanceOf { expr: first, .. }
            | Expr::TreatAs { expr: first, .. }
            | Expr::CastableAs { expr: first, .. }
            | Expr::CastAs { expr: first, .. }
            | Expr::Lookup { base: first, .. }
            | Expr::MethodCall { base: first, .. }
            | Expr::ButWith { record: first, .. }
            | Expr::Pipeline { left: first, .. }
            | Expr::If { cond: first, .. }
            | Expr::DynamicCall { callee: first, .. } => {
                self.first(expr, first, cx)?
            }
            Expr::Argument { value: Some(value), .. } => Next::Eval(value, cx),
            Expr::Namespaces { bindings, body } => {
                let sc = cx.static_ctx.redeclare(bindings);
                let ctx = (*cx).clone().with_static(sc);
                Next::Eval(body, Cx::Made(Rc::new(ctx)))
            }
            Expr::Sequence(parts) => {
                self.comma(parts, Sequence::empty(), cx)?
            }
            Expr::Let { bindings, body } => {
                self.bind(bindings, body, cx.shared())?
            }
            Expr::FunctionCall { name, args } => {
                self.call_named(name, None, args, cx)?
            }
            Expr::Arrow { base, name, args } => {
                self.call_named(name, Some(base), args, cx)?
            }
            _ => Next::Value(eval_other(expr, &cx, host)?),
        })
    }

    fn resume(
        &mut self,
        frame: Frame<'a, 'd, 'g>,
        value: Sequence,
    ) -> Result<Next<'a, 'd, 'g>> {
        Ok(match frame {
            Frame::First(expr, cx) => self.after_first(expr, value, cx)?,
            Frame::Right(op, left, cx) => {
                Next::Value(combine(op, left, value, &cx)?)
            }
            Frame::Comma(parts, out, cx) => {
                self.comma(parts, out.concat(value), cx)?
            }
            Frame::Map(each, out) => self.map(each, out.concat(value)),
            Frame::Path(mut steps, cx) => {
                let (each, found) = &mut *steps;
                let item = each.items.get(each.at - 1);
                found.add(match item {
                    Some(item @ Item::JNode(_)) if each.keys => {
                        jnode::select(Axis::Child, item, &value, &cx)?
                    }
                    _ => value,
                });
                self.path(steps, cx)?
            }
            Frame::From(head, end, cx) => self.range(*head, value, end, cx)?,
            Frame::To(head, start, cx) => {
                let range = Items::Range(range_of(&start, &value, &cx)?);
                self.turn(Box::new(Loop::new(*head, range, cx)?))?
            }
            Frame::Input(head, cx) => {
                let items = Items::All(value);
                self.turn(Box::new(Loop::new(*head, items, cx)?))?
            }
            Frame::Loop(mut each) => match each.take(value)? {
                Some(value) => Next::Value(value),
                None => self.turn(each)?,
            },
            Frame::Sift(mut sift) => {
                sift.take(value)?;
                self.sift(sift)?
            }
            Frame::Let(name, rest, body, mut ctx) => {
                let name = ctx.static_ctx.resolve_var_name(name)?;
                Rc::make_mut(&mut ctx).bind_var(name, value);
                self.bind(rest, body, ctx)?
            }
            Frame::Call(mut call, cx) => {
                call.vals.push(value);
                self.arguments(call, cx)?
            }
            Frame::Apply(target, args, mut vals, cx) => {
                vals.push(value);
                self.apply(target, args, vals, cx)?
            }
            Frame::Returns(f, cx) => {
                let ret = declared_result(&f);
                Next::Value(function_conversion(&value, ret, &cx)?)
            }
            Frame::Library(f, cx) => {
                let ret = Some(&f.signature.ret);
                Next::Value(function_conversion(&value, ret, &cx)?)
            }
            Frame::Task(task, cx) => self.task(task, Some(value), cx)?,
            Frame::Work(mut work) => {
                let step = work.next(Some(value))?;
                self.work(work, step)?
            }
            #[cfg(feature = "xquery")]
            Frame::Host(host) => {
                self.host = host;
                Next::Value(value)
            }
        })
    }

    fn after_first(
        &mut self,
        expr: &'a Expr,
        value: Sequence,
        cx: Cx<'a, 'd, 'g>,
    ) -> Result<Next<'a, 'd, 'g>> {
        Ok(match expr {
            Expr::Binary { op, right, .. } => {
                match op {
                    BinaryOp::Or if value.effective_boolean_value()? => {
                        return Ok(Next::Value(Atomic::boolean(true).into()));
                    }
                    BinaryOp::And if !value.effective_boolean_value()? => {
                        return Ok(Next::Value(Atomic::boolean(false).into()));
                    }
                    BinaryOp::Otherwise if !value.is_empty() => {
                        return Ok(Next::Value(value));
                    }
                    BinaryOp::Otherwise => return Ok(Next::Eval(right, cx)),
                    BinaryOp::SimpleMap => {
                        let each = Each::new(right, value, &cx);
                        return Ok(self.map(Box::new(each), Sequence::empty()));
                    }
                    _ => {}
                }
                if let Some(right) = simple(right, &cx, self.host) {
                    return combine(*op, value, right?, &cx).map(Next::Value);
                }
                self.stack.push(Frame::Right(*op, value, cx.clone()));
                Next::Eval(right, cx)
            }
            Expr::Path { step, .. } => {
                let host = self.host;
                if matches!(**step, Expr::Step(_)) && is_leaf(step) {
                    return simple_path(value, step, &cx, |e, ctx| {
                        leaf(e, ctx, host)
                    })
                    .map(Next::Value);
                }
                let items = origins(value, &cx)?;
                let tree = items.iter().any(|i| matches!(i, Item::JNode(_)));
                let mut each = Each::new(step, items, &cx);
                each.keys = tree && !jnode::navigates(step);
                self.path(Box::new((each, Found::default())), cx)?
            }
            Expr::Filter { predicates, .. } => {
                let sift = Sift::new(value, predicates, false, cx);
                self.sift(Box::new(sift))?
            }
            Expr::DynamicStep { axis, predicates, .. } => {
                let item = cx.require_context_item()?;
                let found = jnode::select(*axis, item, &value, &cx)?;
                let sift = Sift::new(found, predicates, axis.is_reverse(), cx);
                self.sift(Box::new(sift))?
            }
            Expr::If { then_branch, else_branch, .. } => {
                if value.effective_boolean_value()? {
                    Next::Eval(then_branch, cx)
                } else {
                    Next::Eval(else_branch, cx)
                }
            }
            Expr::Pipeline { right, .. } => {
                let ctx = cx.with_context_value(value);
                Next::Eval(right, Cx::Made(Rc::new(ctx)))
            }
            Expr::DynamicCall { args, .. } => {
                match call_target(value, args, &cx, self.host)? {
                    Target::One(target) => {
                        let vals = Vec::with_capacity(args.len());
                        self.apply(target, args, vals, cx)?
                    }
                    Target::Done(value) => Next::Value(value),
                }
            }
            _ => Next::Value(eval_operand(expr, value, &cx, self.host)?),
        })
    }

    fn comma(
        &mut self,
        mut parts: &'a [Expr],
        mut out: Sequence,
        cx: Cx<'a, 'd, 'g>,
    ) -> Result<Next<'a, 'd, 'g>> {
        while let Some((part, rest)) = parts.split_first() {
            let Some(value) = simple(part, &cx, self.host) else {
                self.stack.push(Frame::Comma(rest, out, cx.clone()));
                return Ok(Next::Eval(part, cx));
            };
            out = out.concat(value?);
            parts = rest;
        }
        Ok(Next::Value(out))
    }

    fn map(
        &mut self,
        mut each: Box<Each<'a, 'd, 'g>>,
        out: Sequence,
    ) -> Next<'a, 'd, 'g> {
        let Some(next) = each.next() else { return Next::Value(out) };
        self.stack.push(Frame::Map(each, out));
        next
    }

    fn path(
        &mut self,
        mut steps: Box<(Each<'a, 'd, 'g>, Found)>,
        cx: Cx<'a, 'd, 'g>,
    ) -> Result<Next<'a, 'd, 'g>> {
        let Some(next) = steps.0.next() else {
            return steps.1.finish(&cx).map(Next::Value);
        };
        self.stack.push(Frame::Path(steps, cx));
        Ok(next)
    }

    /// Evaluates the input of a loop.
    fn input(
        &mut self,
        head: Head<'a>,
        mut input: &'a Expr,
        cx: Cx<'a, 'd, 'g>,
    ) -> Result<Next<'a, 'd, 'g>> {
        while let Expr::Sequence(parts) = input {
            let [part] = &parts[..] else { break };
            input = part;
        }
        let pairs =
            matches!(head.kind, Kind::Over(k, _) if k != ForEachKind::Item);
        if !pairs {
            if let Expr::Binary { op: BinaryOp::To, left, right } = input {
                if let Some(start) = simple(left, &cx, self.host) {
                    return self.range(head, start?, right, cx);
                }
                let head = Box::new(head);
                self.stack.push(Frame::From(head, right, cx.clone()));
                return Ok(Next::Eval(left, cx));
            }
            if let Some(range) = compact_range(input, &cx, self.host)? {
                let items = Items::Range(range);
                return self.turn(Box::new(Loop::new(head, items, cx)?));
            }
        }
        if let Some(value) = simple(input, &cx, self.host) {
            let items = Items::All(value?);
            return self.turn(Box::new(Loop::new(head, items, cx)?));
        }
        self.stack.push(Frame::Input(Box::new(head), cx.clone()));
        Ok(Next::Eval(input, cx))
    }

    /// Evaluates the end of the range that a loop goes through.
    fn range(
        &mut self,
        head: Head<'a>,
        start: Sequence,
        end: &'a Expr,
        cx: Cx<'a, 'd, 'g>,
    ) -> Result<Next<'a, 'd, 'g>> {
        let Some(end) = simple(end, &cx, self.host) else {
            self.stack.push(Frame::To(Box::new(head), start, cx.clone()));
            return Ok(Next::Eval(end, cx));
        };
        let items = Items::Range(range_of(&start, &end?, &cx)?);
        self.turn(Box::new(Loop::new(head, items, cx)?))
    }

    /// Goes on with the next item of a loop.
    fn turn(
        &mut self,
        mut each: Box<Loop<'a, 'd, 'g>>,
    ) -> Result<Next<'a, 'd, 'g>> {
        while each.next()? {
            let Head { kind, rest, body } = each.head;
            if rest.is_empty() {
                if let Some(value) = simple(body, &each.ctx, self.host) {
                    match each.take(value?)? {
                        Some(value) => return Ok(Next::Value(value)),
                        None => continue,
                    }
                }
            }
            let cx = Cx::Made(each.ctx.clone());
            self.stack.push(Frame::Loop(each));
            return Ok(match kind {
                Kind::Quantified(every, _) => {
                    let kind = |name| Kind::Quantified(every, name);
                    bindings_loop(kind, rest, body, cx)
                }
                _ => bindings_loop(Kind::For, rest, body, cx),
            });
        }
        Ok(Next::Value(each.finish()))
    }

    /// Goes on with the predicates of a filter or a step.
    fn sift(
        &mut self,
        mut sift: Box<Sift<'a, 'd, 'g>>,
    ) -> Result<Next<'a, 'd, 'g>> {
        let host = self.host;
        Ok(match sift.next(|e, ctx| simple(e, ctx, host))? {
            Some((predicate, cx)) => {
                self.stack.push(Frame::Sift(sift));
                Next::Eval(predicate, cx)
            }
            None => Next::Value(sift.finish()),
        })
    }

    fn bind(
        &mut self,
        mut bindings: &'a [(QNameRef, Expr)],
        body: &'a Expr,
        mut ctx: Rc<Context<'d, 'g>>,
    ) -> Result<Next<'a, 'd, 'g>> {
        while let Some(((name, expr), rest)) = bindings.split_first() {
            let Some(value) = simple(expr, &ctx, self.host) else {
                self.stack.push(Frame::Let(name, rest, body, ctx.clone()));
                return Ok(Next::Eval(expr, Cx::Made(ctx)));
            };
            let name = ctx.static_ctx.resolve_var_name(name)?;
            Rc::make_mut(&mut ctx).bind_var(name, value?);
            bindings = rest;
        }
        Ok(Next::Eval(body, Cx::Made(ctx)))
    }

    fn call_named(
        &mut self,
        name: &'a QNameRef,
        base: Option<&'a Expr>,
        args: &'a [Expr],
        cx: Cx<'a, 'd, 'g>,
    ) -> Result<Next<'a, 'd, 'g>> {
        let all = || base.into_iter().chain(args).collect::<Vec<_>>();
        if let Some(Expr::Argument { .. }) = args.last() {
            let value = eval_keyword_call(name, &all(), &cx, self.host)?;
            return Ok(Next::Value(value));
        }
        let count = args.len() + usize::from(base.is_some());
        let name = resolve_call(name, count, &cx, self.host)?;
        if has_shortcut(name.as_name()) {
            let local = name.as_name().local_name();
            if let Some(outcome) =
                call_shortcut(&name, local, &all(), &cx, self.host)?
            {
                return Ok(Next::Begin(outcome, cx));
            }
        }
        let vals = Vec::with_capacity(count);
        self.arguments(Box::new(Call { name, base, args, vals }), cx)
    }

    /// Evaluates the next argument, or calls the function.
    fn arguments(
        &mut self,
        mut call: Box<Call<'a>>,
        cx: Cx<'a, 'd, 'g>,
    ) -> Result<Next<'a, 'd, 'g>> {
        loop {
            let at = call.vals.len();
            let arg = match (call.base, at) {
                (Some(base), 0) => Some(base),
                (Some(_), _) => call.args.get(at - 1),
                (None, _) => call.args.get(at),
            };
            let Some(arg) = arg else { break };
            let Some(value) = simple(arg, &cx, self.host) else {
                self.stack.push(Frame::Call(call, cx.clone()));
                return Ok(Next::Eval(arg, cx));
            };
            call.vals.push(value?);
        }
        let Call { name, mut vals, .. } = *call;
        if cx.static_ctx.compat && name.as_name().uri() == FN_NS {
            vals = compat::arguments(name.as_name().local_name(), &vals, &cx)?;
        }
        Ok(match start_call(&name, &vals, &cx, self.host)? {
            Outcome::Need(Need::Done(value)) => Next::Value(value),
            outcome => Next::Begin(outcome, cx),
        })
    }

    /// Evaluates the next argument, or calls the function item.
    fn apply(
        &mut self,
        target: Item,
        args: &'a [Option<Expr>],
        mut vals: Vec<Sequence>,
        cx: Cx<'a, 'd, 'g>,
    ) -> Result<Next<'a, 'd, 'g>> {
        while let Some(Some(arg)) = args.get(vals.len()) {
            if let Some(value) = simple(arg, &cx, self.host) {
                vals.push(value?);
                continue;
            }
            self.stack.push(Frame::Apply(target, args, vals, cx.clone()));
            return Ok(Next::Eval(arg, cx));
        }
        Ok(Next::Call(target, vals, cx))
    }

    fn call(
        &mut self,
        f: Item,
        args: Vec<Sequence>,
        cx: Cx<'a, 'd, 'g>,
    ) -> Result<Next<'a, 'd, 'g>> {
        if let Some((body, ret, inner)) = enter_inline(&f, &args, &cx)? {
            let converts = ret.is_some();
            let body = self.body(body);
            let inner = Cx::Made(Rc::new(inner));
            if converts {
                self.stack.push(Frame::Returns(f, inner.clone()));
            }
            return Ok(Next::Eval(body, inner));
        }
        Ok(match call_item(&f, args, &cx, self.host)? {
            Called::Value(value) => Next::Value(value),
            Called::Named(outcome, ctx) => Next::Begin(outcome, Cx::Made(ctx)),
            Called::Coerced(target, args) => {
                self.stack.push(Frame::Returns(f, cx.clone()));
                Next::Call(target, args, cx)
            }
            Called::Again(target, args) => Next::Call(target, args, cx),
        })
    }

    fn begin(
        &mut self,
        outcome: Outcome<'d, 'g>,
        cx: Cx<'a, 'd, 'g>,
    ) -> Result<Next<'a, 'd, 'g>> {
        Ok(match outcome {
            Outcome::Need(Need::Done(value)) => Next::Value(value),
            Outcome::Need(Need::Call(f, args)) => Next::Call(f, args, cx),
            Outcome::Need(Need::Task(task)) => self.task(task, None, cx)?,
            Outcome::Body(f, ctx) => {
                let Some(body) = &f.body else {
                    return Ok(Next::Value(Sequence::empty()));
                };
                let body = self.body(body);
                self.stack.push(Frame::Library(f, cx));
                Next::Eval(body, Cx::Made(ctx))
            }
            #[cfg(feature = "xquery")]
            Outcome::Declared(call) => {
                let (instance, function) = self.declared(&call);
                let host: &'a dyn HostFunctions<'g> = instance;
                let same = self.host.is_some_and(|h| {
                    core::ptr::addr_eq(core::ptr::from_ref(h), instance)
                });
                if !same {
                    self.stack.push(Frame::Host(self.host));
                    self.host = Some(host);
                }
                let mut work = call.start(instance, function)?;
                let step = work.next(None)?;
                self.work(work, step)?
            }
        })
    }

    /// Evaluates what an expression needs, until that takes a frame.
    fn work(
        &mut self,
        mut work: Box<dyn Work<'a, 'd, 'g> + 'a>,
        mut step: Stage<'a, 'd, 'g>,
    ) -> Result<Next<'a, 'd, 'g>> {
        loop {
            let (expr, cx) = match step {
                Stage::Eval(expr, cx) => (expr, cx),
                #[cfg(feature = "xquery")]
                Stage::Last(expr, cx) => return Ok(Next::Eval(expr, cx)),
                Stage::Done(value) => return Ok(Next::Value(value)),
            };
            step = match simple(expr, &cx, self.host) {
                Some(Ok(value)) => work.next(Some(value))?,
                Some(Err(error)) => work.fail(error)?,
                None => {
                    self.stack.push(Frame::Work(work));
                    return Ok(Next::Eval(expr, cx));
                }
            };
        }
    }

    /// Gives an error to the frames, innermost first, until one of them
    /// goes on.
    fn unwind(&mut self, mut error: Error) -> Result<Next<'a, 'd, 'g>> {
        while let Some(frame) = self.stack.pop() {
            match frame {
                Frame::Work(mut work) => {
                    let step = work.fail(error);
                    match step.and_then(|step| self.work(work, step)) {
                        Ok(next) => return Ok(next),
                        Err(e) => error = e,
                    }
                }
                #[cfg(feature = "xquery")]
                Frame::Host(host) => self.host = host,
                _ => {}
            }
        }
        Err(error)
    }

    fn task(
        &mut self,
        mut task: Task,
        mut value: Option<Sequence>,
        cx: Cx<'a, 'd, 'g>,
    ) -> Result<Next<'a, 'd, 'g>> {
        loop {
            match task(value.take(), &cx)? {
                Need::Done(value) => return Ok(Next::Value(value)),
                Need::Task(next) => task = next,
                Need::Call(f, args) => {
                    self.stack.push(Frame::Task(task, cx.clone()));
                    return Ok(Next::Call(f, args, cx));
                }
            }
        }
    }

    /// The same body, for as long as the loop runs.
    fn body(&mut self, body: &Arc<Expr>) -> &'a Expr {
        let key = Arc::as_ptr(body).cast();
        match self.keep(key, || Kept::Body(body.clone())) {
            Kept::Body(body) => body,
            #[cfg(feature = "xquery")]
            _ => unreachable!("an address has one kind"),
        }
    }

    /// The query and the function of a call, for as long as the loop
    /// runs.
    #[cfg(feature = "xquery")]
    fn declared(
        &mut self,
        call: &crate::xquery::program::Invocation<'d, 'g>,
    ) -> (
        &'a crate::xquery::program::Instance,
        &'a crate::xquery::prolog::Function,
    ) {
        let key = Rc::as_ptr(&call.instance).cast();
        let instance =
            self.keep(key, || Kept::Instance(call.instance.clone()));
        let key = Rc::as_ptr(&call.function).cast();
        let function =
            self.keep(key, || Kept::Declared(call.function.clone()));
        match (instance, function) {
            (Kept::Instance(i), Kept::Declared(f)) => (i, f),
            _ => unreachable!("an address has one kind"),
        }
    }

    fn keep(
        &mut self,
        key: *const (),
        new: impl FnOnce() -> Kept,
    ) -> &'a Kept {
        if let Some((_, last)) = self.last.filter(|(k, _)| *k == key) {
            return last;
        }
        let kept = match self.known.get(&key) {
            Some(known) => known,
            None => {
                let kept = self
                    .free
                    .0
                    .get_or_init(|| Box::new((new(), List::default())));
                self.free = &kept.1;
                self.known.insert(key, &kept.0);
                &kept.0
            }
        };
        self.last = Some((key, kept));
        kept
    }
}

/// The loop for the first of the bindings, or the body after the last.
fn bindings_loop<'a, 'd, 'g>(
    kind: impl Fn(&'a QNameRef) -> Kind<'a>,
    bindings: &'a [(QNameRef, Expr)],
    body: &'a Expr,
    cx: Cx<'a, 'd, 'g>,
) -> Next<'a, 'd, 'g> {
    match bindings.split_first() {
        Some(((name, input), rest)) => {
            Next::Loop(Head { kind: kind(name), rest, body }, input, cx)
        }
        None => Next::Eval(body, cx),
    }
}

/// What the steps of a path found.
#[derive(Default)]
struct Found {
    nodes: Vec<Node>,
    /// JNodes and atomic items.
    others: Vec<Item>,
    jnodes: bool,
    atoms: bool,
}

impl Found {
    fn add(&mut self, value: Sequence) {
        for item in value {
            match item {
                Item::Node(n) => self.nodes.push(n),
                item => {
                    match item {
                        Item::JNode(_) => self.jnodes = true,
                        _ => self.atoms = true,
                    }
                    self.others.push(item);
                }
            }
        }
    }

    fn finish(mut self, ctx: &Context<'_, '_>) -> Result<Sequence> {
        if self.atoms && (self.jnodes || !self.nodes.is_empty()) {
            return Err(Error::new(
                ErrorCode::Xpty0018,
                "path step cannot mix nodes and atomic values",
            ));
        }
        if self.jnodes {
            self.others.extend(self.nodes.into_iter().map(Item::Node));
            Ok(jnode::sort(self.others, ctx))
        } else if self.atoms {
            Ok(self.others.into_iter().collect())
        } else {
            sort_and_dedup_nodes(&mut self.nodes, ctx);
            Ok(self.nodes.into_iter().map(Item::Node).collect())
        }
    }
}

/// A path that needs no frame, since its last step is an axis step
/// that `part` evaluates.
fn simple_path<'d, 'g>(
    base: Sequence,
    step: &Expr,
    ctx: &Context<'d, 'g>,
    part: impl Fn(&Expr, &Context<'d, 'g>) -> Result<Sequence>,
) -> Result<Sequence> {
    let base = origins(base, ctx)?;
    let nodes = base.iter().all(|i| matches!(i, Item::Node(_)));
    if let Expr::Step(Step { axis, test, predicates }) = step {
        if let (
            Axis::Child | Axis::Attribute,
            NodeTest::Name(NameTest::Name(q)),
        ) = (axis, test)
        {
            if nodes
                && predicates.is_empty()
                && !ctx.static_ctx.any_namespace(q)
            {
                return named_path(&base, *axis, q, ctx);
            }
        }
        // A single axis step already yields unique nodes in document
        // order, except that namespace bindings use declaration order.
        if let (1, Some(item)) = (base.len(), base.first()) {
            if nodes && *axis != Axis::Namespace {
                return part(step, &ctx.with_focus(item.clone(), 1, 1));
            }
        }
    }
    let mut found = Found::default();
    let mut inner = ctx.clone();
    inner.size = base.len();
    inner.context_value = None;
    for (i, item) in base.iter().enumerate() {
        inner.context_item = Some(item.clone());
        inner.position = i + 1;
        found.add(part(step, &inner)?);
    }
    found.finish(ctx)
}

/// What a dynamic call has left to do.
enum Target {
    /// Evaluate the arguments and call this function.
    One(Item),
    /// Nothing: this is the value.
    Done(Sequence),
}

/// The function that a dynamic call calls. Partial applications and
/// calls of several functions end here.
fn call_target<'g>(
    callee: Sequence,
    args: &[Option<Expr>],
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Target> {
    let callee = if callee.iter().any(|i| matches!(i, Item::JNode(_))) {
        callee.iter().flat_map(jvalues).collect()
    } else {
        callee
    };
    let target = match callee.first() {
        Some(target) if callee.len() == 1 => target.clone(),
        _ if !ctx.static_ctx.xpath31 => {
            return call_each(&callee, args, ctx, host).map(Target::Done);
        }
        _ => {
            return Err(Error::new(
                ErrorCode::Xpty0004,
                "dynamic call target must be a single function item",
            ));
        }
    };
    if args.iter().all(Option::is_some) {
        return Ok(Target::One(target));
    }
    if item_function_arity(&target)? != args.len() {
        return Err(Error::new(
            ErrorCode::Xpty0004,
            "partial application arity mismatch",
        ));
    }
    let mut bound = Vec::with_capacity(args.len());
    for a in args {
        bound.push(match a {
            Some(e) => Some(eval_expr(e, ctx, host)?),
            None => None,
        });
    }
    let open = bound.iter().filter(|b| b.is_none()).count();
    // A function with nothing bound keeps its name in XPath 4.0.
    let name = match &target {
        Item::Function(f) if !ctx.static_ctx.xpath31 && open == args.len() => {
            f.name().cloned()
        }
        _ => None,
    };
    let f = XdmFunction::new(name, open, Callable::Partial { target, bound });
    Ok(Target::Done(Sequence::one(Item::Function(f))))
}
