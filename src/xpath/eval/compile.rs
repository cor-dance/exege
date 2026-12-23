// Compile reusable XPath expressions against a fixed static context.
use super::*;

/// An XPath expression with its static context and resolved step names.
/// Documents and variable values come from each evaluation.
///
/// ```
/// use exege::xpath::{CompiledXPath, StaticContext};
/// let query: CompiledXPath = StaticContext::new().compile("1 + 2")?;
/// # Ok::<(), exege::Error>(())
/// ```
#[derive(Clone, Debug)]
pub struct CompiledXPath {
    expression: Expr,
    scope: StaticContext,
}

impl StaticContext {
    /// Parse once and check names against this static context. Dynamic
    /// errors, including arithmetic errors, remain evaluation errors.
    ///
    /// ```
    /// use exege::xpath::StaticContext;
    /// let mut sc = StaticContext::new();
    /// assert!(sc.compile("/p:book").is_err());
    /// sc.bind_namespace("p", "urn:books");
    /// let query = sc.compile("/p:book")?;
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn compile(&self, source: &str) -> Result<CompiledXPath> {
        let mut expression = parse(source)?;
        validate_names(&expression, self)?;
        prepare(&mut expression, self);
        Ok(CompiledXPath { expression, scope: self.clone() })
    }
}

impl CompiledXPath {
    /// Evaluate with the saved static context and the supplied focus,
    /// documents, variables and resource limits.
    ///
    /// ```
    /// use exege::xdm::{Atomic, DocSet};
    /// use exege::xpath::{DynamicContext, StaticContext};
    /// let query = StaticContext::new().compile("$n + 2 * 3")?;
    /// for n in [1, 4] {
    ///     let mut ctx = DynamicContext::new(DocSet::new());
    ///     ctx.bind_var(exi::OwnedName::new("", "n"), Atomic::integer(n).into());
    ///     let result = query.evaluate(&ctx)?;
    ///     assert_eq!(result.first().unwrap().as_atomic(), Some(&Atomic::integer(n + 6)));
    /// }
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn evaluate(&self, ctx: &DynamicContext<'_, '_>) -> Result<Sequence> {
        eval_expr(
            &self.expression,
            &ctx.clone().with_static(self.scope.clone()),
            None,
        )
    }
}

// Keep document-specific GlobalName IDs out of the compiled expression.
fn prepare(expr: &mut Expr, sc: &StaticContext) {
    let visit = |e: &mut Expr| prepare(e, sc);
    match expr {
        Expr::Step(step) => {
            if let NodeTest::Name(NameTest::Name(q)) = &mut step.test {
                // The name of a JNode depends on how it is written.
                if step.axis == Axis::Attribute {
                    if let Ok(n) = resolve_axis_name(sc, step.axis, q) {
                        *q = QNameRef::Braced {
                            uri: n.uri().into(),
                            local: n.local_name().into(),
                        };
                    }
                }
            }
            step.predicates.iter_mut().for_each(visit);
        }
        Expr::Binary { op, left, right } => {
            visit(left);
            visit(right);
            // XPath 1.0 compatibility mode computes in xs:double.
            if !sc.compat {
                if let Some(value) = fold(*op, left, right) {
                    *expr = Expr::Literal(value);
                }
            }
        }
        Expr::Path { base, step }
        | Expr::ForEach { input: base, body: step, .. } => {
            visit(base);
            visit(step);
        }
        Expr::Filter { base, predicates }
        | Expr::Arrow { base, args: predicates, .. } => {
            visit(base);
            predicates.iter_mut().for_each(visit);
        }
        Expr::FunctionCall { args, .. }
        | Expr::Sequence(args)
        | Expr::ArrayConstructor { items: args, .. } => {
            args.iter_mut().for_each(visit)
        }
        Expr::MapConstructor(entries) => {
            for (key, value) in entries {
                visit(key);
                value.iter_mut().for_each(visit);
            }
        }
        Expr::Lookup { base, key } => {
            visit(base);
            if let LookupKey::Expr(e) = key {
                visit(e);
            }
        }
        Expr::UnaryLookup(LookupKey::Expr(e))
        | Expr::Unary { expr: e, .. }
        | Expr::Convert { expr: e, .. }
        | Expr::InstanceOf { expr: e, .. }
        | Expr::TreatAs { expr: e, .. }
        | Expr::CastableAs { expr: e, .. }
        | Expr::CastAs { expr: e, .. } => visit(e),
        Expr::If { cond, then_branch, else_branch } => {
            visit(cond);
            visit(then_branch);
            visit(else_branch);
        }
        Expr::Let { bindings, body }
        | Expr::For { bindings, body }
        | Expr::Quantified { bindings, satisfies: body, .. } => {
            for (_, value) in bindings {
                visit(value);
            }
            visit(body);
        }
        Expr::DynamicCall { callee, args } => {
            visit(callee);
            args.iter_mut().flatten().for_each(visit);
        }
        Expr::InlineFunction { body, .. } => visit(Rc::make_mut(body)),
        Expr::Namespaces { bindings, body } => {
            prepare(body, &sc.redeclare(bindings));
        }
        _ => expr.parts_mut().into_iter().for_each(visit),
    }
}

// Failed operations stay in the tree so a skipped branch cannot raise
// an error. Never execute a function call during compilation.
fn fold(op: BinaryOp, left: &Expr, right: &Expr) -> Option<Atomic> {
    use BinaryOp::{Add, Div, Idiv, Mod, Mul, Sub};
    let (Expr::Literal(a), Expr::Literal(b)) = (left, right) else {
        return None;
    };
    if matches!(op, Add | Sub | Mul | Div | Idiv | Mod)
        && a.atomic_type().is_numeric()
        && b.atomic_type().is_numeric()
    {
        numeric::arith(op, a, b).ok()
    } else {
        None
    }
}
