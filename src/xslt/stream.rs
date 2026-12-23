// src/xslt/stream.rs
//
// Static streamability checks
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.

//! Some guaranteed-streamability rules (XSLT 4.0 §19). These concern
//! the stylesheet even when the actual input is an in-memory tree.

use super::compile::{Instruction, VarValue};
use crate::xpath::{Axis, BinaryOp, Expr, NodeTest, QNameRef};
use crate::{Error, ErrorCode, Result};

fn invalid(reason: &'static str) -> Error {
    Error::new(ErrorCode::Xtse3430, reason)
}

// A streamed element has to be read to the end to atomize it. Its
// attributes, name and position are available at the start tag.
fn predicate(expr: &Expr) -> Result<()> {
    match expr {
        Expr::Step(s)
            if matches!(
                s.axis,
                Axis::Child | Axis::Descendant | Axis::DescendantOrSelf
            ) =>
        {
            return Err(invalid("a streamed predicate reads descendants"));
        }
        Expr::FunctionCall {
            name: QNameRef::Prefixed { prefix: None, local },
            args,
        } => {
            if local.as_ref() == "last" {
                return Err(invalid(
                    "a streamed predicate needs the context size",
                ));
            }
            if matches!(
                local.as_ref(),
                "data"
                    | "string"
                    | "number"
                    | "normalize-space"
                    | "string-length"
            ) && matches!(args.as_slice(), [] | [Expr::ContextItem])
            {
                return Err(invalid(
                    "a streamed predicate atomizes its context",
                ));
            }
        }
        Expr::Binary {
            left,
            right,
            op:
                BinaryOp::GenEq
                | BinaryOp::GenNe
                | BinaryOp::GenLt
                | BinaryOp::GenLe
                | BinaryOp::GenGt
                | BinaryOp::GenGe
                | BinaryOp::ValEq
                | BinaryOp::ValNe
                | BinaryOp::ValLt
                | BinaryOp::ValLe
                | BinaryOp::ValGt
                | BinaryOp::ValGe,
            ..
        } if matches!(**left, Expr::ContextItem)
            || matches!(**right, Expr::ContextItem) =>
        {
            return Err(invalid("a streamed comparison atomizes its context"));
        }
        Expr::Binary { left, right, .. } => {
            predicate(left)?;
            return predicate(right);
        }
        Expr::Path { base, .. } | Expr::Filter { base, .. } => {
            return predicate(base);
        }
        _ => {}
    }
    if let Expr::FunctionCall { args, .. } = expr {
        for arg in args {
            predicate(arg)?;
        }
    }
    Ok(())
}

#[derive(Default)]
struct Sweep {
    consumes: bool,
    streamed: bool,
}

fn expression(expr: &Expr) -> Result<Sweep> {
    match expr {
        Expr::ContextItem | Expr::Root => {
            Ok(Sweep { consumes: false, streamed: true })
        }
        Expr::Step(step) => {
            let down = matches!(
                step.axis,
                Axis::Child | Axis::Descendant | Axis::DescendantOrSelf
            );
            let streamed = down
                && matches!(
                    step.test,
                    NodeTest::Name(_)
                        | NodeTest::AnyNode
                        | NodeTest::Element(_)
                );
            if streamed {
                for pred in &step.predicates {
                    predicate(pred)?;
                }
            }
            Ok(Sweep { consumes: down, streamed })
        }
        Expr::Path { base, step } => {
            let first = expression(base)?;
            if !first.streamed {
                return Ok(first);
            }
            let next = expression(step)?;
            Ok(Sweep { consumes: first.consumes || next.consumes, ..next })
        }
        Expr::Filter { base, predicates } => {
            let first = expression(base)?;
            if first.streamed && first.consumes {
                for pred in predicates {
                    predicate(pred)?;
                }
            }
            Ok(first)
        }
        // Set operations on downward paths can be read in a single
        // pass.
        Expr::Binary {
            op: BinaryOp::Union | BinaryOp::Intersect | BinaryOp::Except,
            left,
            right,
        } => {
            let a = expression(left)?;
            let b = expression(right)?;
            Ok(Sweep {
                consumes: a.consumes || b.consumes,
                streamed: a.streamed && b.streamed,
            })
        }
        Expr::Binary { op: BinaryOp::SimpleMap, left, right } => {
            let first = expression(left)?;
            if first.streamed {
                expression(right)?;
            }
            Ok(Sweep { streamed: false, ..first })
        }
        Expr::Binary { left, right, .. } => operands([&**left, &**right]),
        Expr::FunctionCall { args, .. } | Expr::Sequence(args) => {
            operands(args)
        }
        Expr::MapConstructor(entries) => operands(
            entries.iter().flat_map(|(k, v)| core::iter::once(k).chain(v)),
        ),
        Expr::InstanceOf { expr, .. }
        | Expr::TreatAs { expr, .. }
        | Expr::Unary { expr, .. } => expression(expr),
        _ => Ok(Sweep::default()),
    }
}

fn operands<'a>(items: impl IntoIterator<Item = &'a Expr>) -> Result<Sweep> {
    let mut result = Sweep::default();
    for item in items {
        if expression(item)?.consumes {
            if result.consumes {
                return Err(invalid("two operands consume the same stream"));
            }
            result.consumes = true;
        }
    }
    Ok(result)
}

pub(super) fn attributes(body: &[Instruction]) -> Result<()> {
    for item in body {
        if let Instruction::Attribute { select: Some(expr), .. } = item {
            predicate(expr)?;
        }
    }
    Ok(())
}

pub(super) fn check(
    body: &[Instruction],
    used: &mut dyn FnMut(&exi::OwnedName),
) -> Result<()> {
    use Instruction as I;
    for instr in body {
        match instr {
            I::ValueOf { select: Some(select), .. }
            | I::Attribute { select: Some(select), .. }
            | I::Variable { value: VarValue::Select(select), .. }
            | I::Sequence { select, .. }
            | I::CopyOf { select, .. }
            | I::ApplyTemplates { select: Some(select), .. } => {
                expression(select)?;
            }
            I::LiteralElement { use_attribute_sets, body, .. }
            | I::Element { use_attribute_sets, body, .. }
            | I::Copy { use_attribute_sets, body, .. } => {
                for name in use_attribute_sets {
                    used(name);
                }
                check(body, used)?;
            }
            I::ValueOf { body, .. }
            | I::Map { body, .. }
            | I::Document(body, _)
            | I::Array(body)
            | I::MapEntry { value: body, .. } => check(body, used)?,
            I::ForEach { select, body, .. }
            | I::Iterate { select, body, .. } => {
                if expression(select)?.streamed {
                    check(body, used)?;
                }
            }
            I::If { test, body, .. } => {
                expression(test)?;
                check(body, used)?;
            }
            _ => {}
        }
    }
    Ok(())
}
