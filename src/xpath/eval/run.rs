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

use super::library::tasks::{Need, Task};
use super::*;

type Host<'a, 'g> = Option<&'a dyn HostFunctions<'g>>;
type Context<'d, 'g> = DynamicContext<'d, 'g>;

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

/// Whether [`leaf`] can evaluate an expression.
#[inline]
fn is_leaf(expr: &Expr) -> bool {
    match expr {
        Expr::Literal(_)
        | Expr::ContextItem
        | Expr::Root
        | Expr::VarRef(_)
        | Expr::Step(_) => true,
        Expr::FunctionCall { args, .. } => args.is_empty(),
        #[cfg(feature = "xquery")]
        Expr::XQuery(_) => true,
        _ => false,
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
        Expr::Literal(a) => Ok(Sequence::from(a.clone())),
        Expr::FunctionCall { name, .. } => {
            let name = resolve_call(name, 0, ctx, host)?;
            eval_resolved_call(&name, &[], ctx, host)
        }
        _ => eval_other(expr, ctx, host),
    }
}

/// The value of an expression that needs no frame: a leaf, or one
/// operator between leaves. Most operands are of this kind, and a frame
/// for each would cost more than its value.
#[inline]
fn simple<'g>(
    expr: &Expr,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Option<Result<Sequence>> {
    if is_leaf(expr) {
        return Some(leaf(expr, ctx, host));
    }
    match expr {
        Expr::Binary { op, left, right }
            if !matches!(
                op,
                BinaryOp::Or
                    | BinaryOp::And
                    | BinaryOp::Otherwise
                    | BinaryOp::SimpleMap
            ) && is_leaf(left)
                && is_leaf(right) =>
        {
            Some(
                leaf(left, ctx, host).and_then(|l| {
                    combine(*op, l, leaf(right, ctx, host)?, ctx)
                }),
            )
        }
        Expr::Path { base, step }
            if is_leaf(base) && matches!(**step, Expr::Step(_)) =>
        {
            leaf(base, ctx, host)
                .and_then(|base| simple_path(&base, step, ctx, host))
                .transpose()
        }
        _ => None,
    }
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

fn run<'a, 'd, 'g>(
    first: Next<'a, 'd, 'g>,
    host: Host<'a, 'g>,
) -> Result<Sequence> {
    let bodies = Bodies::default();
    let mut next = first;
    let mut run = Run {
        host,
        stack: Vec::new(),
        known: BTreeMap::new(),
        last: None,
        free: &bodies,
    };
    loop {
        next = match next {
            Next::Eval(expr, cx) => run.start(expr, cx)?,
            Next::Call(f, args, cx) => run.call(f, args, cx)?,
            Next::Begin(outcome, cx) => run.begin(outcome, cx)?,
            Next::Value(value) => match run.stack.pop() {
                Some(frame) => run.resume(frame, value)?,
                None => return Ok(value),
            },
        };
    }
}

/// The bodies of the functions that the loop runs. The list keeps them
/// alive, and frames borrow from it.
#[derive(Default)]
struct Bodies(OnceCell<Box<(Arc<Expr>, Bodies)>>);

impl Drop for Bodies {
    fn drop(&mut self) {
        let mut next = self.0.take();
        while let Some(mut body) = next {
            next = body.1.0.take();
        }
    }
}

/// The context of an expression: that of the caller, or one made here.
enum Cx<'a, 'd, 'g> {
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

impl<'d, 'g> Cx<'_, 'd, 'g> {
    fn shared(&self) -> Rc<Context<'d, 'g>> {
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
}

/// One expression, for each item of a sequence.
struct Each<'a, 'd, 'g> {
    expr: &'a Expr,
    items: Sequence,
    at: usize,
    ctx: Rc<Context<'d, 'g>>,
}

impl<'a, 'd, 'g> Each<'a, 'd, 'g> {
    fn new(expr: &'a Expr, items: Sequence, cx: &Cx<'a, 'd, 'g>) -> Self {
        Each { expr, items, at: 0, ctx: cx.shared() }
    }

    fn next(&mut self) -> Option<Next<'a, 'd, 'g>> {
        let item = self.items.get(self.at)?.clone();
        self.at += 1;
        // The last item's context is reused if nothing kept it.
        let ctx = Rc::make_mut(&mut self.ctx);
        ctx.context_item = Some(item);
        ctx.context_value = None;
        ctx.position = self.at;
        ctx.size = self.items.len();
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
    /// Where `Bodies` holds each body.
    known: BTreeMap<*const Expr, &'a Expr>,
    /// The body that was asked for last.
    last: Option<(*const Expr, &'a Expr)>,
    /// The end of the list of bodies.
    free: &'a Bodies,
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
                    Some(value) => Next::Value(value),
                    None => self.first(expr, base, cx)?,
                }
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
                steps.1.add(value);
                self.path(steps, cx)?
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
                if let Some(found) = simple_path(&value, step, &cx, self.host)?
                {
                    return Ok(Next::Value(found));
                }
                let each = Each::new(step, value, &cx);
                self.path(Box::new((each, Found::default())), cx)?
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
            let body = self.keep(body);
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
                let body = self.keep(body);
                self.stack.push(Frame::Library(f, cx));
                Next::Eval(body, Cx::Made(ctx))
            }
        })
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
    fn keep(&mut self, body: &Arc<Expr>) -> &'a Expr {
        let key = Arc::as_ptr(body);
        if let Some((_, last)) = self.last.filter(|(k, _)| *k == key) {
            return last;
        }
        if let Some(known) = self.known.get(&key) {
            self.last = Some((key, known));
            return known;
        }
        let kept = self
            .free
            .0
            .get_or_init(|| Box::new((body.clone(), Bodies::default())));
        self.free = &kept.1;
        self.known.insert(key, &kept.0);
        self.last = Some((key, &kept.0));
        &kept.0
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

/// A path that needs no frame: its last step is an axis step, or its
/// input is not all nodes.
fn simple_path<'g>(
    base: &Sequence,
    step: &Expr,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Option<Sequence>> {
    if !base.iter().all(|i| matches!(i, Item::Node(_))) {
        return tree_path(base, step, ctx, host).map(Some);
    }
    let Expr::Step(step) = step else { return Ok(None) };
    if let Step {
        axis: axis @ (Axis::Child | Axis::Attribute),
        test: NodeTest::Name(NameTest::Name(q)),
        predicates,
    } = step
    {
        if predicates.is_empty() && !ctx.static_ctx.any_namespace(q) {
            return named_path(base, *axis, q, ctx).map(Some);
        }
    }
    // A single axis step already yields unique nodes in document
    // order, except that namespace bindings use declaration order.
    if let (1, Some(item)) = (base.len(), base.first()) {
        if step.axis != Axis::Namespace {
            let ctx = ctx.with_focus(item.clone(), 1, 1);
            return eval_step(step, &ctx, host).map(Some);
        }
    }
    let mut found = Found::default();
    let mut inner = ctx.clone();
    inner.size = base.len();
    inner.context_value = None;
    for (i, item) in base.iter().enumerate() {
        inner.context_item = Some(item.clone());
        inner.position = i + 1;
        found.add(eval_step(step, &inner, host)?);
    }
    found.finish(ctx).map(Some)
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
