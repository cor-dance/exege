// src/xquery/check.rs
//
// XQuery static checks
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Finds undeclared names before a query runs (XQuery 4.0 §2.2.3).
//!
//! | Fault | Error |
//! |---|---|
//! | A variable no scope binds | XPST0008 |
//! | A function that is not declared, imported or built in | XPST0017 |
//! | An unknown atomic type | XPST0051 |
//! | A grouping variable this FLWOR expression does not bind | XQST0094 |
//! | The namespace axis | XQST0134 |

use alloc::format;
use alloc::vec::Vec;

use exi::OwnedName;

use super::ast::*;
use super::parser::{error, owned};
use crate::xpath::eval::{
    function_available, validate_node_test, validate_type,
};
use crate::xpath::{
    Axis, Expr, LookupKey, NodeTest, QNameRef, SequenceType, StaticContext,
};
use crate::{Error, ErrorCode, Result};

/// Checks the type a `cast` or `castable` expression names.
fn cast_target(name: &OwnedName, statics: &StaticContext) -> Result<()> {
    const XS_NS: &str = "http://www.w3.org/2001/XMLSchema";
    let xpath31 = statics.is_xpath31();
    let n = name.as_name();
    match (n.uri(), n.local_name()) {
        (XS_NS, "anySimpleType" | "anyAtomicType" | "NOTATION") => {
            Err(error(ErrorCode::Xpst0080, "not a type to cast to"))
        }
        (
            XS_NS,
            "NMTOKENS" | "IDREFS" | "ENTITIES" | "dateTimeStamp" | "error",
        ) => Ok(()),
        (XS_NS, local) if function_available(XS_NS, local, 1) => Ok(()),
        (uri, local)
            if statics
                .schema()
                .is_some_and(|s| s.simple_type_id(uri, local).is_some()) =>
        {
            Ok(())
        }
        (uri, local)
            if !xpath31 && crate::xpath::eval::is_record(uri, local) =>
        {
            Ok(())
        }
        _ if !xpath31 => {
            Err(error(ErrorCode::Xpst0051, "unknown type in a cast"))
        }
        _ => Err(error(ErrorCode::Xqst0052, "unknown type in a cast")),
    }
}

/// Checks the expressions of one module.
pub(super) struct Checker<'a> {
    pub(super) statics: &'a StaticContext,
    /// Whether the module sees a declared function of this arity.
    pub(super) function: &'a dyn Fn(&OwnedName, usize) -> bool,
    /// Whether the module sees a global variable.
    pub(super) variable: &'a dyn Fn(&OwnedName) -> bool,
    pub(super) scope: Vec<OwnedName>,
}

impl Checker<'_> {
    pub(super) fn ty(&self, ty: Option<&SequenceType>) -> Result<()> {
        ty.map_or(Ok(()), |t| validate_type(t, self.statics))
    }

    fn call_arity(&self, name: &QNameRef, arity: usize) -> Result<()> {
        let resolved = self
            .statics
            .resolve_call(name, arity)
            .unwrap_or_else(|_| owned(name));
        let n = resolved.as_name();
        if self.statics.function_exists(&resolved, arity)
            || (self.function)(&resolved, arity)
        {
            return Ok(());
        }
        Err(Error::new(
            ErrorCode::Xpst0017,
            format!(
                "unknown function Q{{{}}}{}#{arity}",
                n.uri(),
                n.local_name()
            ),
        ))
    }

    fn call_with_args(&self, name: &QNameRef, args: &[Expr]) -> Result<()> {
        let resolved = self
            .statics
            .resolve_call(name, args.len())
            .unwrap_or_else(|_| owned(name));
        let bare = owned(name);
        let n = resolved.as_name();
        let has_kw = args.iter().any(|a| matches!(a, Expr::Argument { .. }));
        if has_kw
            && (crate::xpath::eval::library::is_known(n.uri(), n.local_name())
                || (args.len()..=64).any(|k| {
                    (self.function)(&resolved, k) || (self.function)(&bare, k)
                }))
        {
            return Ok(());
        }
        if self.statics.function_exists(&resolved, args.len())
            || (self.function)(&resolved, args.len())
            || (self.function)(&bare, args.len())
        {
            return Ok(());
        }
        Err(Error::new(
            ErrorCode::Xpst0017,
            format!(
                "unknown function Q{{{}}}{}#{}",
                n.uri(),
                n.local_name(),
                args.len()
            ),
        ))
    }

    fn bound(&self, name: &OwnedName) -> Result<()> {
        if self.scope.contains(name) || (self.variable)(name) {
            return Ok(());
        }
        Err(Error::new(
            ErrorCode::Xpst0008,
            format!("undeclared variable ${}", name.as_name().local_name()),
        ))
    }

    fn all<'e>(
        &mut self,
        exprs: impl IntoIterator<Item = &'e Expr>,
    ) -> Result<()> {
        exprs.into_iter().try_for_each(|e| self.expr(e))
    }

    /// Checks with the scope restored afterwards.
    fn scoped(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
        let len = self.scope.len();
        let result = f(self);
        self.scope.truncate(len);
        result
    }

    pub(super) fn expr(&mut self, expr: &Expr) -> Result<()> {
        match expr {
            Expr::Literal(_)
            | Expr::ContextItem
            | Expr::Root
            | Expr::QName(_) => Ok(()),
            Expr::Argument { .. }
            | Expr::Pipeline { .. }
            | Expr::ButWith { .. }
            | Expr::MethodCall { .. }
            | Expr::DynamicStep { .. }
            | Expr::Construct { .. }
            | Expr::Namespaces { .. } => self.all(expr.parts()),
            Expr::ForEach { name, value, position, input, body, .. } => {
                self.expr(input)?;
                self.scoped(|c| {
                    let vars = [name, value, position];
                    c.scope.extend(vars.into_iter().flatten().map(owned));
                    c.expr(body)
                })
            }
            Expr::XQuery(e) => self.xq(e),
            Expr::VarRef(q) => self.bound(&owned(q)),
            Expr::NamedFunctionRef { name, arity } => {
                self.call_arity(name, *arity)
            }
            Expr::FunctionCall { name, args } => {
                self.call_with_args(name, args)?;
                self.all(args)
            }
            Expr::Arrow { base, name, args } => {
                self.call_arity(name, args.len() + 1)?;
                self.expr(base)?;
                self.all(args)
            }
            Expr::Step(step) => {
                // The default axis of namespace-node() is `namespace`.
                if self.statics.is_xpath31()
                    && (step.axis == Axis::Namespace
                        || (step.axis == Axis::Child
                            && step.test == NodeTest::NamespaceNode))
                {
                    return Err(error(
                        ErrorCode::Xqst0134,
                        "XQuery has no namespace axis",
                    ));
                }
                validate_node_test(&step.test, self.statics)?;
                self.all(&step.predicates)
            }
            Expr::Binary { left, right, .. }
            | Expr::Path { base: left, step: right } => {
                self.expr(left)?;
                self.expr(right)
            }
            Expr::Filter { base, predicates } => {
                self.expr(base)?;
                self.all(predicates)
            }
            Expr::MapConstructor(entries) => {
                let parts = entries
                    .iter()
                    .flat_map(|(k, v)| core::iter::once(k).chain(v));
                self.all(parts)
            }
            Expr::Sequence(items) | Expr::ArrayConstructor { items, .. } => {
                self.all(items)
            }
            Expr::Lookup { base, key } => {
                self.expr(base)?;
                self.key(key)
            }
            Expr::UnaryLookup(key) => self.key(key),
            Expr::Unary { expr, .. } => self.expr(expr),
            Expr::If { cond, then_branch, else_branch } => {
                self.expr(cond)?;
                self.expr(then_branch)?;
                self.expr(else_branch)
            }
            Expr::Let { bindings, body }
            | Expr::For { bindings, body }
            | Expr::Quantified { bindings, satisfies: body, .. } => self
                .scoped(|c| {
                    for (name, value) in bindings {
                        c.expr(value)?;
                        c.scope.push(owned(name));
                    }
                    c.expr(body)
                }),
            Expr::InstanceOf { expr, ty }
            | Expr::Convert { expr, ty }
            | Expr::TreatAs { expr, ty } => {
                self.ty(Some(ty))?;
                self.expr(expr)
            }
            Expr::CastableAs { expr, ty } | Expr::CastAs { expr, ty } => {
                if ty.item.is_none() {
                    let target = owned(&ty.name);
                    if self.statics.named_type(&target).is_none() {
                        cast_target(&target, self.statics)?;
                    }
                }
                self.expr(expr)
            }
            Expr::InlineFunction { params, ret, body } => {
                self.ty(ret.as_ref())?;
                self.scoped(|c| {
                    let start = c.scope.len();
                    for (name, ty) in params {
                        c.ty(ty.as_ref())?;
                        let name = owned(name);
                        if c.scope[start..].contains(&name) {
                            return Err(error(
                                ErrorCode::Xqst0039,
                                "duplicate function parameter",
                            ));
                        }
                        c.scope.push(name);
                    }
                    c.expr(body)
                })
            }
            Expr::DynamicCall { callee, args } => {
                self.expr(callee)?;
                self.all(args.iter().flatten())
            }
        }
    }

    fn key(&mut self, key: &LookupKey) -> Result<()> {
        match key {
            LookupKey::Expr(e) => self.expr(e),
            _ => Ok(()),
        }
    }

    fn parts(&mut self, parts: &[Part]) -> Result<()> {
        self.all(parts.iter().filter_map(|p| match p {
            Part::Expr(e) => Some(e),
            Part::Text(_) => None,
        }))
    }

    fn xq(&mut self, expr: &XQExpr) -> Result<()> {
        match expr {
            XQExpr::Flwor { clauses, ret } => self.scoped(|c| {
                let start = c.scope.len();
                for clause in clauses {
                    c.clause(clause, start)?;
                }
                c.expr(ret)
            }),
            XQExpr::Typeswitch { operand, cases } => {
                self.expr(operand)?;
                for case in cases {
                    for ty in &case.types {
                        self.ty(Some(ty))?;
                    }
                    self.scoped(|c| {
                        c.scope.extend(case.var.clone());
                        c.expr(&case.body)
                    })?;
                }
                Ok(())
            }
            XQExpr::Switch { operand, cases, default } => {
                self.expr(operand)?;
                for (values, body) in cases {
                    self.all(values)?;
                    self.expr(body)?;
                }
                self.expr(default)
            }
            XQExpr::TryCatch { body, catches, finally } => {
                self.expr(body)?;
                for (_, handler) in catches {
                    self.scoped(|c| {
                        c.scope.extend(
                            super::eval::CATCH_VARS.map(|n| {
                                OwnedName::new(super::eval::ERR_NS, n)
                            }),
                        );
                        if !c.statics.is_xpath31() {
                            c.scope.push(OwnedName::new(
                                super::eval::ERR_NS,
                                "stack-trace",
                            ));
                            c.scope.push(OwnedName::new(
                                super::eval::ERR_NS,
                                "map",
                            ));
                        }
                        c.expr(handler)
                    })?;
                }
                if let Some(finally) = finally {
                    self.expr(finally)?;
                }
                Ok(())
            }
            XQExpr::Element(e) => self.element(e),
            XQExpr::Node(n) => self.node(n),
            XQExpr::StringConstructor(parts) => self.parts(parts),
            XQExpr::Check { expr, ty, .. } => {
                self.ty(Some(ty))?;
                self.expr(expr)
            }
            XQExpr::Validate { mode, expr } => {
                if let ValidateMode::Type(q) = mode {
                    const XS_NS: &str = "http://www.w3.org/2001/XMLSchema";
                    let name = self.statics.resolve_element_name(q)?;
                    let n = name.as_name();
                    let builtin = n.uri() == XS_NS
                        && (matches!(
                            n.local_name(),
                            "untyped"
                                | "anyType"
                                | "anySimpleType"
                                | "anyAtomicType"
                                | "NMTOKENS"
                                | "IDREFS"
                                | "ENTITIES"
                                | "dateTimeStamp"
                                | "error"
                        ) || function_available(XS_NS, n.local_name(), 1));
                    let in_schema = self
                        .statics
                        .schema()
                        .is_some_and(|s| s.has_type(n.uri(), n.local_name()));
                    if !builtin && !in_schema {
                        return Err(error(
                            ErrorCode::Xqst0104,
                            "unknown type in validate expression",
                        ));
                    }
                }
                self.expr(expr)
            }
        }
    }

    fn element(&mut self, e: &DirElement) -> Result<()> {
        for (_, value) in &e.attributes {
            self.parts(value)?;
        }
        for c in &e.content {
            match c {
                DirContent::Text(_) => {}
                DirContent::Expr(e) => self.expr(e)?,
                DirContent::Element(e) => self.element(e)?,
                DirContent::Node(n) => self.node(n)?,
            }
        }
        Ok(())
    }

    fn node(&mut self, n: &NodeConstructor) -> Result<()> {
        if let Some(ConstructorName::Computed(e)) = &n.name {
            self.expr(e)?;
        }
        n.content.as_ref().map_or(Ok(()), |e| self.expr(e))
    }

    fn clause(&mut self, clause: &FlworClause, start: usize) -> Result<()> {
        match clause {
            FlworClause::For { var, ty, at, expr, .. } => {
                self.ty(ty.as_ref())?;
                self.expr(expr)?;
                self.scope.push(var.clone());
                self.scope.extend(at.clone());
            }
            FlworClause::ForMember { var, ty, at, expr } => {
                self.ty(ty.as_ref())?;
                self.expr(expr)?;
                self.scope.push(var.clone());
                self.scope.extend(at.clone());
            }
            FlworClause::ForMap { key, key_ty, value, value_ty, at, expr } => {
                self.ty(key_ty.as_ref())?;
                self.ty(value_ty.as_ref())?;
                self.expr(expr)?;
                self.scope.extend(key.clone());
                self.scope.extend(value.clone());
                self.scope.extend(at.clone());
            }
            FlworClause::Let { var, ty, expr } => {
                self.ty(ty.as_ref())?;
                self.expr(expr)?;
                self.scope.push(var.clone());
            }
            FlworClause::Window(w) => {
                self.ty(w.ty.as_ref())?;
                self.expr(&w.expr)?;
                for c in [Some(&w.start), w.end.as_ref()].into_iter().flatten()
                {
                    let vars = [&c.item, &c.at, &c.previous, &c.next];
                    self.scope.extend(vars.into_iter().flatten().cloned());
                    self.expr(&c.when)?;
                }
                self.scope.push(w.var.clone());
            }
            FlworClause::Where(e) | FlworClause::While(e) => self.expr(e)?,
            FlworClause::Trace { value, label } => {
                self.expr(value)?;
                if let Some(label) = label {
                    self.expr(label)?;
                }
            }
            FlworClause::Count(var) => self.scope.push(var.clone()),
            FlworClause::GroupBy(keys) => {
                for key in keys {
                    self.ty(key.ty.as_ref())?;
                    match &key.expr {
                        Some(e) => {
                            self.expr(e)?;
                            self.scope.push(key.var.clone());
                        }
                        None if !self.scope[start..].contains(&key.var) => {
                            return Err(error(
                                ErrorCode::Xqst0094,
                                "not a variable of this FLWOR expression",
                            ));
                        }
                        None => {}
                    }
                }
            }
            FlworClause::OrderBy(keys) => {
                self.all(keys.iter().map(|k| &k.expr))?;
            }
        }
        Ok(())
    }
}
