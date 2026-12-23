// src/xslt/refs.rs
//
// Static references of XPath expressions to variables and functions
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! What the expressions of a stylesheet refer to, so that a name with
//! no declaration is a static error (XPath 4.0 §2.4.1).

use alloc::vec::Vec;

use exi::OwnedName;

use crate::Result;
use crate::xpath::ast::SingleType;
use crate::xpath::eval::{validate_node_test, validate_type};
use crate::xpath::{Expr, LookupKey, QNameRef, StaticContext};

/// A name an expression uses but does not bind itself.
pub(crate) enum Reference {
    Variable(OwnedName),
    Function(OwnedName, usize),
}

/// Calls `found` for every free variable and every named function in
/// `expr`, and checks the names of types.
pub(crate) fn walk(
    expr: &Expr,
    sc: &StaticContext,
    found: &mut dyn FnMut(Reference) -> Result<()>,
) -> Result<()> {
    Walk { sc, scope: Vec::new(), found }.expr(expr)
}

struct Walk<'a> {
    sc: &'a StaticContext,
    scope: Vec<OwnedName>,
    found: &'a mut dyn FnMut(Reference) -> Result<()>,
}

impl Walk<'_> {
    fn all<'e>(
        &mut self,
        exprs: impl IntoIterator<Item = &'e Expr>,
    ) -> Result<()> {
        exprs.into_iter().try_for_each(|e| self.expr(e))
    }

    fn bind(&mut self, name: &QNameRef) -> Result<()> {
        self.scope.push(self.sc.resolve_var_name(name)?);
        Ok(())
    }

    fn function(&mut self, name: &QNameRef, arity: usize) -> Result<()> {
        let name = self.sc.resolve_call(name, arity)?;
        (self.found)(Reference::Function(name, arity))
    }

    fn key(&mut self, key: &LookupKey) -> Result<()> {
        match key {
            LookupKey::Expr(e) => self.expr(e),
            _ => Ok(()),
        }
    }

    fn single(&self, ty: &SingleType) -> Result<()> {
        match &ty.item {
            Some(item) => {
                crate::xpath::eval::validate_item_type(item, self.sc)
            }
            None => Ok(()),
        }
    }

    fn expr(&mut self, expr: &Expr) -> Result<()> {
        let bound = self.scope.len();
        match expr {
            Expr::Literal(_) | Expr::ContextItem | Expr::Root => {}
            Expr::Argument { .. }
            | Expr::Pipeline { .. }
            | Expr::ButWith { .. }
            | Expr::MethodCall { .. }
            | Expr::DynamicStep { .. }
            | Expr::Construct { .. } => self.all(expr.parts())?,
            Expr::Namespaces { bindings, body } => {
                let sc = self.sc.redeclare(bindings);
                Walk { sc: &sc, scope: self.scope.clone(), found: self.found }
                    .expr(body)?;
            }
            Expr::QName(q) => {
                self.sc.resolve_var_name(q)?;
            }
            Expr::VarRef(q) => {
                let name = self.sc.resolve_var_name(q)?;
                if !self.scope.contains(&name) {
                    (self.found)(Reference::Variable(name))?;
                }
            }
            Expr::NamedFunctionRef { name, arity } => {
                self.function(name, *arity)?;
            }
            Expr::FunctionCall { name, args } => {
                self.function(name, args.len())?;
                self.all(args)?;
            }
            Expr::Arrow { base, name, args } => {
                self.function(name, args.len() + 1)?;
                self.expr(base)?;
                self.all(args)?;
            }
            Expr::Step(step) => {
                validate_node_test(&step.test, self.sc)?;
                self.all(&step.predicates)?;
            }
            Expr::Binary { left, right, .. }
            | Expr::Path { base: left, step: right } => {
                self.expr(left)?;
                self.expr(right)?;
            }
            Expr::Filter { base, predicates } => {
                self.expr(base)?;
                self.all(predicates)?;
            }
            Expr::MapConstructor(entries) => {
                let parts = entries
                    .iter()
                    .flat_map(|(k, v)| core::iter::once(k).chain(v));
                self.all(parts)?;
            }
            Expr::Sequence(items) | Expr::ArrayConstructor { items, .. } => {
                self.all(items)?;
            }
            Expr::Lookup { base, key } => {
                self.expr(base)?;
                self.key(key)?;
            }
            Expr::UnaryLookup(key) => self.key(key)?,
            Expr::Unary { expr, .. } => self.expr(expr)?,
            Expr::If { cond, then_branch, else_branch } => {
                self.expr(cond)?;
                self.expr(then_branch)?;
                self.expr(else_branch)?;
            }
            Expr::Let { bindings, body }
            | Expr::For { bindings, body }
            | Expr::Quantified { bindings, satisfies: body, .. } => {
                for (name, value) in bindings {
                    self.expr(value)?;
                    self.bind(name)?;
                }
                self.expr(body)?;
            }
            Expr::ForEach { name, value, position, input, body, .. } => {
                self.expr(input)?;
                for name in [name, value, position].into_iter().flatten() {
                    self.bind(name)?;
                }
                self.expr(body)?;
            }
            Expr::InstanceOf { expr, ty }
            | Expr::Convert { expr, ty }
            | Expr::TreatAs { expr, ty } => {
                validate_type(ty, self.sc)?;
                self.expr(expr)?;
            }
            Expr::CastableAs { expr, ty } | Expr::CastAs { expr, ty } => {
                self.single(ty)?;
                self.expr(expr)?;
            }
            Expr::InlineFunction { params, ret, body } => {
                for ty in params.iter().filter_map(|(_, ty)| ty.as_ref()) {
                    validate_type(ty, self.sc)?;
                }
                ret.iter().try_for_each(|t| validate_type(t, self.sc))?;
                for (name, _) in params {
                    self.bind(name)?;
                }
                self.expr(body)?;
            }
            Expr::DynamicCall { callee, args } => {
                self.expr(callee)?;
                self.all(args.iter().flatten())?;
            }
            #[cfg(feature = "xquery")]
            Expr::XQuery(_) => {}
        }
        self.scope.truncate(bound);
        Ok(())
    }
}
