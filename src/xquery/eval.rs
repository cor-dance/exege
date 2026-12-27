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
        XQExpr::Validate { mode, expr } => {
            let value = eval_expr(expr, ctx, host)?;
            validate(mode, &value, ctx)
        }
    }
}

fn validate(
    mode: &ValidateMode,
    seq: &Sequence,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    #[cfg(not(feature = "xml"))]
    {
        let _ = (mode, seq, ctx);
        Err(error(ErrorCode::Xqst0075, "validation requires feature xml"))
    }
    #[cfg(feature = "xml")]
    {
        use alloc::collections::BTreeMap;
        use alloc::string::ToString;
        use alloc::vec::Vec;
        use crate::xdm::tree::Detached;
        use crate::xdm::{Item, Node, XdmNodeKind};
        use exi::dom::{Document, NodeId};
        use exi::grammar::GrammarSet;
        use exi::validate::ValidationMode;

        const XS_NS: &str = "http://www.w3.org/2001/XMLSchema";

        let Some(Item::Node(node)) = seq.first() else {
            return Err(error(
                ErrorCode::Xqty0030,
                "validate operand must be a document or element node",
            ));
        };
        if seq.len() != 1 {
            return Err(error(
                ErrorCode::Xqty0030,
                "validate operand must be a single node",
            ));
        }
        let Some((src_doc, src_node)) = node.as_dom() else {
            return Err(error(
                ErrorCode::Xqty0030,
                "validate operand must be a document or element node",
            ));
        };
        let Some(view) = ctx.docs().get(src_doc) else {
            return Err(error(
                ErrorCode::Xqty0030,
                "validate operand must be a document or element node",
            ));
        };
        let kind = view.kind(src_node);
        let is_doc = match kind {
            Some(XdmNodeKind::Document) => true,
            Some(XdmNodeKind::Element) => false,
            _ => {
                return Err(error(
                    ErrorCode::Xqty0030,
                    "validate operand must be a document or element node",
                ));
            }
        };
        let Some(strings) = ctx.docs().strings() else {
            return Err(error(ErrorCode::Xqdy0027, "no string table"));
        };
        let mut doc = Document::new(strings);
        if let Some(u) = view.base_uri {
            doc.set_url(u);
        }
        let (el_id, ret_id) = if is_doc {
            let mut el: Option<NodeId> = None;
            let mut doc_children = Vec::new();
            for child in view.children(src_node) {
                match view.kind(child) {
                    Some(XdmNodeKind::Element) => {
                        if el.is_some() {
                            return Err(error(
                                ErrorCode::Xqdy0061,
                                "validated document has multiple element children",
                            ));
                        }
                        el = Some(child);
                        doc_children.push(child);
                    }
                    Some(XdmNodeKind::Text) => {
                        let t = view.string_value(child);
                        if !t.bytes().all(|b| {
                            matches!(b, b' ' | b'\t' | b'\n' | b'\r')
                        }) {
                            return Err(error(
                                ErrorCode::Xqdy0061,
                                "validated document has non-whitespace text",
                            ));
                        }
                    }
                    Some(
                        XdmNodeKind::Comment
                        | XdmNodeKind::ProcessingInstruction,
                    ) => doc_children.push(child),
                    _ => {}
                }
            }
            let Some(orig_el) = el else {
                return Err(error(
                    ErrorCode::Xqdy0061,
                    "validated document has no element child",
                ));
            };
            let mut copied_el = None;
            for child in doc_children {
                let copy = doc.import(view.document(), child, true)?;
                if child == orig_el {
                    doc.set_root(copy)?;
                    copied_el = Some(copy);
                } else {
                    doc.append_child(doc.document_node(), copy)?;
                }
            }
            let copied_el = copied_el.unwrap();
            (copied_el, doc.document_node())
        } else {
            let copy = doc.import(view.document(), src_node, true)?;
            for ns in view.namespace_nodes(src_node) {
                let prefix = ns.prefix().unwrap_or("");
                if prefix != "xml"
                    && doc.search_ns(copy, (!prefix.is_empty()).then_some(prefix))
                        != Some(ns.uri())
                {
                    let _ = doc.declare_ns(
                        copy,
                        (!prefix.is_empty()).then_some(prefix),
                        ns.uri(),
                    );
                }
            }
            (copy, copy)
        };

        let builtin;
        let set = match ctx.static_context().schema() {
            Some(s) => s.as_ref(),
            None => {
                builtin = GrammarSet::builtin_types().map_err(|e| {
                    crate::Error::new(ErrorCode::Xqdy0027, e.to_string())
                })?;
                &builtin
            }
        };
        let grammars = set.attach(strings).map_err(|e| {
            crate::Error::new(ErrorCode::Xqdy0027, e.to_string())
        })?;
        let mut types = BTreeMap::new();
        let (vmode, expected_type) = match mode {
            ValidateMode::Strict => (ValidationMode::Strict, None),
            ValidateMode::Lax => (ValidationMode::Lax, None),
            ValidateMode::Type(q) => {
                let tname = ctx.static_context().resolve_element_name(q)?;
                let n = tname.as_name();
                if n.uri() == XS_NS
                    && matches!(
                        n.local_name(),
                        "untyped" | "anyType" | "anySimpleType"
                    )
                {
                    types.insert(el_id, tname);
                    let doc_id = ctx.docs().store_detached(
                        doc,
                        !is_doc,
                        None,
                        Detached {
                types,
                schema: ctx.static_context().schema().cloned(),
                ..Default::default()
            },
                    );
                    return Ok(Sequence::one(Item::from(Node::dom(
                        doc_id, ret_id,
                    ))));
                }
                let ty = set.type_id(n.uri(), n.local_name()).ok_or_else(
                    || {
                        error(
                            ErrorCode::Xqst0104,
                            "unknown type in validate expression",
                        )
                    },
                )?;
                (ValidationMode::Strict, Some(ty))
            }
        };
        let res = doc
            .validate_node(el_id, &grammars, vmode, expected_type)
            .map_err(|e| {
                let msg = e.to_string();
                let code = if expected_type.is_none()
                    && vmode == ValidationMode::Strict
                    && msg.contains("undeclared root element")
                {
                    ErrorCode::Xqdy0084
                } else {
                    ErrorCode::Xqdy0027
                };
                crate::Error::new(code, msg)
            })?;
        for (nid, tname) in
            res.element_types.into_iter().chain(res.attribute_types)
        {
            types.insert(nid, tname);
        }
        let doc_id = ctx.docs().store_detached(
            doc,
            false,
            None,
            Detached {
                types,
                schema: ctx.static_context().schema().cloned(),
                ..Default::default()
            },
        );
        Ok(Sequence::one(Item::from(Node::dom(doc_id, ret_id))))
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
                        inner.bind_var(
                            OwnedName::new(ERR_NS, "stack-trace"),
                            Sequence::empty(),
                        );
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
                        map.insert(
                            Atomic::string("stack-trace"),
                            Sequence::empty(),
                        );
                        let label = OwnedName::new(
                            "http://www.w3.org/2005/xpath-functions",
                            "error-details-record",
                        );
                        inner.bind_var(
                            OwnedName::new(ERR_NS, "map"),
                            Sequence::from(crate::xdm::Item::from(
                                map.with_label(label),
                            )),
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
        let fv = eval_expr(finally, ctx, host)?;
        if !fv.is_empty() {
            return Err(error(
                ErrorCode::Xqty0153,
                "finally clause must return an empty sequence",
            ));
        }
        if let Some(saved) = saved {
            ctx.set_error_value(saved);
        }
    }
    result
}
