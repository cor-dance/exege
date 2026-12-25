// src/xquery/eval.rs
//
// XQuery expression evaluator
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Evaluates the expressions XQuery adds to XPath (XQuery 4.0 §4).
//!
//! | Rule | Here |
//! |---|---|
//! | Under XPath 3.1 rules a type declaration only checks a binding. XQuery 4.0 converts the value as for a function argument | `check_type` |
//! | `catch` binds the `err:` variables. `err:value` is the third argument of `fn:error` | `try_catch` |
//! | Reaching a limit of the implementation is not caught | `try_catch` |

use alloc::string::String;

use exi::OwnedName;

use super::ast::*;
use super::flwor;
use super::parser::error;
use crate::xdm::{Atomic, Sequence, XdmMap};
use crate::xpath::eval::build::{self, Host, joined, optional_atomic};
use crate::xpath::eval::{
    Collated, equal_values, eval_expr, function_conversion,
    matches_sequence_type,
};
use crate::xpath::{DynamicContext, Expr, NameTest, SequenceType};
use crate::{ErrorCode, Result};

pub(super) const ERR_NS: &str = "http://www.w3.org/2005/xqt-errors";

/// The variables a `catch` clause binds, in [`ERR_NS`].
pub(super) const CATCH_VARS: [&str; 7] = [
    "code",
    "description",
    "value",
    "module",
    "line-number",
    "column-number",
    "additional",
];

/// Applies the declared type of a binding.
pub(super) fn check_type(
    value: &Sequence,
    ty: &SequenceType,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    if !ctx.static_context().is_xpath31() {
        return function_conversion(value, Some(ty), ctx);
    }
    if matches_sequence_type(value, ty, ctx)? {
        return Ok(value.clone());
    }
    Err(error(
        ErrorCode::Xpty0004,
        "the value does not match the declared type",
    ))
}

pub(crate) fn parts<'g>(
    parts: &[Part],
    ctx: &DynamicContext<'_, 'g>,
    host: Host<'_, 'g>,
) -> Result<String> {
    let mut out = String::new();
    for part in parts {
        match part {
            Part::Text(t) => out.push_str(t),
            Part::Expr(e) => {
                out.push_str(&joined(&eval_expr(e, ctx, host)?, ctx)?);
            }
        }
    }
    Ok(out)
}

pub(crate) fn eval<'g>(
    expr: &XQExpr,
    ctx: &DynamicContext<'_, 'g>,
    host: Host<'_, 'g>,
) -> Result<Sequence> {
    match expr {
        XQExpr::Flwor { clauses, ret } => flwor::eval(clauses, ret, ctx, host),
        XQExpr::Element(e) => build::element(e, ctx, host),
        XQExpr::Node(n) => build::node(n, ctx, host),
        XQExpr::Typeswitch { operand, cases } => {
            typeswitch(operand, cases, ctx, host)
        }
        XQExpr::Switch { operand, cases, default } => {
            let value = optional_atomic(&eval_expr(operand, ctx, host)?, ctx)?;
            let collated = Collated::new(None, ctx)?;
            let xpath31 = ctx.static_context().is_xpath31();
            let eq = |a: &Atomic, b: &Atomic| match collated.compare(a, b) {
                Some(order) => order.is_eq(),
                None => equal_values(a, b),
            };
            for (options, body) in cases {
                for option in options {
                    let option = eval_expr(option, ctx, host)?;
                    let same = if xpath31 {
                        let option = optional_atomic(&option, ctx)?;
                        match (&value, &option) {
                            (None, None) => true,
                            (Some(a), Some(b)) => eq(a, b),
                            _ => false,
                        }
                    } else {
                        let atoms = ctx
                            .docs()
                            .atomize_sequence(&option, ctx.atomization())?;
                        match &value {
                            None => atoms.is_empty(),
                            Some(a) => atoms.iter().any(|b| eq(a, b)),
                        }
                    };
                    if same {
                        return eval_expr(body, ctx, host);
                    }
                }
            }
            eval_expr(default, ctx, host)
        }
        XQExpr::TryCatch { body, catches, finally } => {
            try_catch(body, catches, finally.as_ref(), ctx, host)
        }
        XQExpr::StringConstructor(p) => {
            Ok(Sequence::from(Atomic::string(&parts(p, ctx, host)?)))
        }
        XQExpr::Check { expr, ty, each } => {
            let value = eval_expr(expr, ctx, host)?;
            if !each {
                return check_type(&value, ty, ctx);
            }
            let mut out = Sequence::empty();
            for item in value {
                out = out.concat(check_type(&Sequence::one(item), ty, ctx)?);
            }
            Ok(out)
        }
    }
}

fn typeswitch<'g>(
    operand: &Expr,
    cases: &[TypeCase],
    ctx: &DynamicContext<'_, 'g>,
    host: Host<'_, 'g>,
) -> Result<Sequence> {
    let value = eval_expr(operand, ctx, host)?;
    for case in cases {
        let mut found = case.types.is_empty();
        for ty in &case.types {
            found |= matches_sequence_type(&value, ty, ctx)?;
        }
        if !found {
            continue;
        }
        let Some(var) = &case.var else {
            return eval_expr(&case.body, ctx, host);
        };
        let mut inner = ctx.clone();
        inner.bind_var(var.clone(), value);
        return eval_expr(&case.body, &inner, host);
    }
    Ok(Sequence::empty())
}

fn catches_name(test: &NameTest, name: &OwnedName) -> bool {
    let n = name.as_name();
    match test {
        NameTest::Name(q) => super::parser::owned(q).as_name() == n,
        NameTest::Wildcard => true,
        NameTest::UriWildcard(uri) => n.uri() == uri.as_ref(),
        NameTest::LocalWildcard(local) => n.local_name() == local.as_ref(),
        NameTest::PrefixWildcard(_) => false,
    }
}

fn try_catch<'g>(
    body: &Expr,
    catches: &[(alloc::vec::Vec<NameTest>, Expr)],
    finally: Option<&Expr>,
    ctx: &DynamicContext<'_, 'g>,
    host: Host<'_, 'g>,
) -> Result<Sequence> {
    let result = match eval_expr(body, ctx, host) {
        Err(e) if e.code() != ErrorCode::LimitExceeded => {
            let name = e.qname();
            match catches.iter().find(|(tests, _)| {
                tests.iter().any(|t| catches_name(t, &name))
            }) {
                Some((_, handler)) => {
                    let mut inner = ctx.clone();
                    let err_val = ctx.take_error_value();
                    for var in CATCH_VARS {
                        let value = match var {
                            "code" => {
                                Sequence::from(Atomic::QName(name.clone()))
                            }
                            "description" => {
                                Sequence::from(Atomic::string(e.detail()))
                            }
                            "value" => err_val.clone(),
                            _ => Sequence::empty(),
                        };
                        inner.bind_var(OwnedName::new(ERR_NS, var), value);
                    }
                    if !ctx.static_context().is_xpath31() {
                        let mut map = XdmMap::new();
                        for var in CATCH_VARS {
                            let v = match var {
                                "code" => {
                                    Sequence::from(Atomic::QName(name.clone()))
                                }
                                "description" => {
                                    Sequence::from(Atomic::string(e.detail()))
                                }
                                "value" => err_val.clone(),
                                _ => Sequence::empty(),
                            };
                            map.insert(Atomic::string(var), v);
                        }
                        inner.bind_var(
                            OwnedName::new(ERR_NS, "map"),
                            Sequence::from(crate::xdm::Item::from(map)),
                        );
                    }
                    eval_expr(handler, &inner, host)
                }
                None => Err(e),
            }
        }
        other => other,
    };
    if matches!(&result, Err(e) if e.code() == ErrorCode::LimitExceeded) {
        return result;
    }
    if let Some(finally) = finally {
        let saved = result.is_err().then(|| ctx.take_error_value());
        eval_expr(finally, ctx, host)?;
        if let Some(saved) = saved {
            ctx.set_error_value(saved);
        }
    }
    result
}
