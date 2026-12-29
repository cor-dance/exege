// Compile reusable XPath expressions against a fixed static context.
use super::*;

/// An XPath expression with its static context and resolved step names.
/// Documents and variable values come from each evaluation.
///
/// `CompiledXPath` is `Send + Sync` so compiled guards can be shared
/// across worker threads.
///
/// ```
/// use exege::xpath::{CompiledXPath, StaticContext};
/// fn assert_send_sync<T: Send + Sync>() {}
/// assert_send_sync::<CompiledXPath>();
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
        let mut expression = parse_nested(source, self.max_nesting())?;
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
        let mut ctx = ctx.clone();
        ctx.static_ctx = self.scope.clone();
        eval_expr(&self.expression, &ctx, None)
    }

    /// Evaluates this expression as a boolean predicate (EBV) over a
    /// single document with no dynamic variables.
    ///
    /// ```
    /// use exege::xpath::StaticContext;
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let doc = Document::parse_xml(&strings, b"<iq type='get'><ping/></iq>")?;
    /// let guard = StaticContext::new().compile("/iq[@type='get']/ping")?;
    /// assert!(guard.matches_doc(&doc)?);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn matches_doc(&self, doc: &Document<'_>) -> Result<bool> {
        let mut ctx = DynamicContext::from_doc(doc);
        ctx.static_ctx = self.scope.clone();
        eval_expr(&self.expression, &ctx, None)?.effective_boolean_value()
    }

    /// Returns the compiled abstract syntax tree for inspection
    /// (for example, ACL checks, complexity limits, or fast-path key
    /// extraction).
    ///
    /// ```
    /// use exege::xpath::{Expr, StaticContext};
    /// let q = StaticContext::new().compile("/iq")?;
    /// assert!(matches!(q.expr(), Expr::Path { .. } | Expr::Step(_)));
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn expr(&self) -> &Expr {
        &self.expression
    }

    /// Returns the saved [`StaticContext`] used to compile and
    /// evaluate this expression.
    ///
    /// ```
    /// use exege::xpath::StaticContext;
    /// let mut sc = StaticContext::new();
    /// sc.bind_namespace("p", "urn:example");
    /// let q = sc.compile("/p:item")?;
    /// assert_eq!(q.static_context().namespace_uri("p"), Some("urn:example"));
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn static_context(&self) -> &StaticContext {
        &self.scope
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
        Expr::InlineFunction { body, .. } => {
            visit(alloc::sync::Arc::make_mut(body))
        }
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
