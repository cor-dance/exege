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
//! | `catch` binds the `err:` variables. `err:value` is the third argument of `fn:error` | [`Try`] |
//! | Reaching a limit of the implementation is not caught | [`Try`] |

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use exi::OwnedName;

use super::ast::*;
use super::flwor::Flwor;
use super::parser::error;
use crate::xdm::{Atomic, Sequence, XdmMap};
use crate::xpath::eval::build::{self, joined, optional_atomic};
use crate::xpath::eval::run::Cx;
use crate::xpath::eval::work::{Stage, Work};
use crate::xpath::eval::{
    Collated, equal_values, function_conversion, matches_sequence_type,
};
use crate::xpath::{DynamicContext, Expr, NameTest, SequenceType};
use crate::{Error, ErrorCode, Result};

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

/// The state of an expression at its start.
pub(crate) fn start<'a, 'd, 'g>(
    expr: &'a XQExpr,
    cx: Cx<'a, 'd, 'g>,
) -> Box<dyn Work<'a, 'd, 'g> + 'a> {
    match expr {
        XQExpr::Flwor { clauses, ret } => {
            Box::new(Flwor::new(clauses, ret, cx))
        }
        XQExpr::Element(e) => Box::new(build::Elements::new(e, cx)),
        XQExpr::Node(n) => Box::new(build::One::new(n, cx)),
        XQExpr::Typeswitch { operand, cases } => {
            after(operand, cx, |value, cx| typeswitch(value, cases, cx))
        }
        XQExpr::Switch { operand, cases, default } => Box::new(Switch {
            operand,
            cases,
            default,
            cx,
            value: None,
            at: (0, 0),
        }),
        XQExpr::TryCatch { body, catches, finally } => Box::new(Try {
            body,
            catches,
            finally: finally.as_ref(),
            cx,
            state: Trying::Body,
        }),
        XQExpr::StringConstructor(parts) => {
            Box::new(Text { parts, at: 0, out: String::new(), cx })
        }
        XQExpr::Check { expr, ty, each } => {
            after(expr, cx, move |value, cx| {
                if !each {
                    return check_type(&value, ty, &cx).map(Stage::Done);
                }
                let mut out = Sequence::empty();
                for item in value {
                    out =
                        out.concat(check_type(&Sequence::one(item), ty, &cx)?);
                }
                Ok(Stage::Done(out))
            })
        }
        XQExpr::Validate { mode, expr } => {
            after(expr, cx, move |value, cx| {
                validate(mode, &value, &cx).map(Stage::Done)
            })
        }
    }
}

/// One expression, and what to do with its value.
struct After<'a, 'd, 'g, F> {
    expr: &'a Expr,
    cx: Cx<'a, 'd, 'g>,
    then: Option<F>,
}

fn after<'a, 'd, 'g, F>(
    expr: &'a Expr,
    cx: Cx<'a, 'd, 'g>,
    then: F,
) -> Box<dyn Work<'a, 'd, 'g> + 'a>
where
    F: FnOnce(Sequence, Cx<'a, 'd, 'g>) -> Result<Stage<'a, 'd, 'g>> + 'a,
{
    Box::new(After { expr, cx, then: Some(then) })
}

impl<'a, 'd, 'g, F> Work<'a, 'd, 'g> for After<'a, 'd, 'g, F>
where
    F: FnOnce(Sequence, Cx<'a, 'd, 'g>) -> Result<Stage<'a, 'd, 'g>>,
{
    fn next(&mut self, value: Option<Sequence>) -> Result<Stage<'a, 'd, 'g>> {
        let cx = self.cx.clone();
        match value.and_then(|v| Some((v, self.then.take()?))) {
            Some((value, then)) => then(value, cx),
            None => Ok(Stage::Eval(self.expr, cx)),
        }
    }
}

/// A string constructor.
struct Text<'a, 'd, 'g> {
    parts: &'a [Part],
    at: usize,
    out: String,
    cx: Cx<'a, 'd, 'g>,
}

impl<'a, 'd, 'g> Work<'a, 'd, 'g> for Text<'a, 'd, 'g> {
    fn next(&mut self, value: Option<Sequence>) -> Result<Stage<'a, 'd, 'g>> {
        if let Some(value) = value {
            self.out.push_str(&joined(&value, &self.cx)?);
        }
        while let Some(part) = self.parts.get(self.at) {
            self.at += 1;
            match part {
                Part::Text(t) => self.out.push_str(t),
                Part::Expr(e) => return Ok(Stage::Eval(e, self.cx.clone())),
            }
        }
        Ok(Stage::Done(Sequence::from(Atomic::string(&self.out))))
    }
}

struct Switch<'a, 'd, 'g> {
    operand: &'a Expr,
    cases: &'a [(Vec<Expr>, Expr)],
    default: &'a Expr,
    cx: Cx<'a, 'd, 'g>,
    value: Option<(Option<Atomic>, Collated)>,
    /// The case and its operand that wait for a value.
    at: (usize, usize),
}

impl Switch<'_, '_, '_> {
    /// Whether the value of a case's operand is that of the `switch`.
    fn matches(
        &self,
        value: &Option<Atomic>,
        collated: &Collated,
        option: &Sequence,
    ) -> Result<bool> {
        let ctx = &self.cx;
        let eq = |a: &Atomic, b: &Atomic| match collated.compare(a, b) {
            Some(order) => order.is_eq(),
            None => equal_values(a, b),
        };
        if ctx.static_context().is_xpath31() {
            return Ok(match (value, &optional_atomic(option, ctx)?) {
                (None, None) => true,
                (Some(a), Some(b)) => eq(a, b),
                _ => false,
            });
        }
        let atoms = ctx.docs().atomize_sequence(option, ctx.atomization())?;
        Ok(match value {
            None => atoms.is_empty(),
            Some(a) => atoms.iter().any(|b| eq(a, b)),
        })
    }
}

impl<'a, 'd, 'g> Work<'a, 'd, 'g> for Switch<'a, 'd, 'g> {
    fn next(&mut self, given: Option<Sequence>) -> Result<Stage<'a, 'd, 'g>> {
        let cx = self.cx.clone();
        let Some(given) = given else {
            return Ok(Stage::Eval(self.operand, cx));
        };
        match &self.value {
            None => {
                let value = optional_atomic(&given, &cx)?;
                self.value = Some((value, Collated::new(None, &cx)?));
            }
            Some((value, collated)) => {
                if self.matches(value, collated, &given)? {
                    return Ok(Stage::Last(&self.cases[self.at.0].1, cx));
                }
                self.at.1 += 1;
            }
        }
        while let Some((options, _)) = self.cases.get(self.at.0) {
            if let Some(option) = options.get(self.at.1) {
                return Ok(Stage::Eval(option, cx));
            }
            self.at = (self.at.0 + 1, 0);
        }
        Ok(Stage::Last(self.default, cx))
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
        use crate::xdm::tree::Detached;
        use crate::xdm::{Item, Node, XdmNodeKind};
        use alloc::collections::BTreeMap;
        use alloc::string::ToString;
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
                        if !t
                            .bytes()
                            .all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
                        {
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
                    && doc.search_ns(
                        copy,
                        (!prefix.is_empty()).then_some(prefix),
                    ) != Some(ns.uri())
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
                let ty =
                    set.type_id(n.uri(), n.local_name()).ok_or_else(|| {
                        error(
                            ErrorCode::Xqst0104,
                            "unknown type in validate expression",
                        )
                    })?;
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
        let schema = ctx.static_context().schema().cloned();
        let doc_id = ctx.docs().store_detached(
            doc,
            false,
            None,
            Detached::validated(res, schema),
        );
        Ok(Sequence::one(Item::from(Node::dom(doc_id, ret_id))))
    }
}

fn typeswitch<'a, 'd, 'g>(
    value: Sequence,
    cases: &'a [TypeCase],
    cx: Cx<'a, 'd, 'g>,
) -> Result<Stage<'a, 'd, 'g>> {
    for case in cases {
        let mut found = case.types.is_empty();
        for ty in &case.types {
            found |= matches_sequence_type(&value, ty, &cx)?;
        }
        if !found {
            continue;
        }
        let Some(var) = &case.var else {
            return Ok(Stage::Last(&case.body, cx));
        };
        let mut inner = (*cx).clone();
        inner.bind_var(var.clone(), value);
        return Ok(Stage::Last(&case.body, Cx::from(inner)));
    }
    Ok(Stage::Done(Sequence::empty()))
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

struct Try<'a, 'd, 'g> {
    body: &'a Expr,
    catches: &'a [(Vec<NameTest>, Expr)],
    finally: Option<&'a Expr>,
    cx: Cx<'a, 'd, 'g>,
    state: Trying,
}

/// The part of a `try` that is evaluated.
enum Trying {
    Body,
    Catch,
    /// `finally`, with the result so far. An error keeps its value.
    Finally(Result<Sequence>, Option<Sequence>),
}

/// The context of the handler for an error.
fn caught<'d, 'g>(
    ctx: &DynamicContext<'d, 'g>,
    name: &OwnedName,
    e: &Error,
) -> DynamicContext<'d, 'g> {
    let mut inner = ctx.clone();
    let err_val = ctx.take_error_value();
    for var in CATCH_VARS {
        let value = match var {
            "code" => Sequence::from(Atomic::QName(name.clone())),
            "description" => Sequence::from(Atomic::string(e.detail())),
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
                "code" => Sequence::from(Atomic::QName(name.clone())),
                "description" => Sequence::from(Atomic::string(e.detail())),
                "value" => err_val.clone(),
                _ => Sequence::empty(),
            };
            map.insert(Atomic::string(var), v);
        }
        map.insert(Atomic::string("stack-trace"), Sequence::empty());
        let label = OwnedName::new(
            "http://www.w3.org/2005/xpath-functions",
            "error-details-record",
        );
        inner.bind_var(
            OwnedName::new(ERR_NS, "map"),
            Sequence::from(crate::xdm::Item::from(map.with_label(label))),
        );
    }
    inner
}

impl<'a, 'd, 'g> Try<'a, 'd, 'g> {
    /// Goes on to `finally` with the result of the body or handler.
    fn settle(
        &mut self,
        result: Result<Sequence>,
    ) -> Result<Stage<'a, 'd, 'g>> {
        let limit = |e: &Error| e.code() == ErrorCode::LimitExceeded;
        match self.finally {
            Some(finally) if !result.as_ref().is_err_and(limit) => {
                let saved =
                    result.is_err().then(|| self.cx.take_error_value());
                self.state = Trying::Finally(result, saved);
                Ok(Stage::Eval(finally, self.cx.clone()))
            }
            _ => result.map(Stage::Done),
        }
    }
}

impl<'a, 'd, 'g> Work<'a, 'd, 'g> for Try<'a, 'd, 'g> {
    fn next(&mut self, value: Option<Sequence>) -> Result<Stage<'a, 'd, 'g>> {
        let Some(value) = value else {
            return Ok(Stage::Eval(self.body, self.cx.clone()));
        };
        match core::mem::replace(&mut self.state, Trying::Catch) {
            Trying::Finally(result, saved) => {
                if !value.is_empty() {
                    return Err(error(
                        ErrorCode::Xqty0153,
                        "finally clause must return an empty sequence",
                    ));
                }
                if let Some(saved) = saved {
                    self.cx.set_error_value(saved);
                }
                result.map(Stage::Done)
            }
            _ => self.settle(Ok(value)),
        }
    }

    fn fail(&mut self, e: Error) -> Result<Stage<'a, 'd, 'g>> {
        match core::mem::replace(&mut self.state, Trying::Catch) {
            Trying::Body if e.code() != ErrorCode::LimitExceeded => {
                let name = e.qname();
                let mut catches = self.catches.iter();
                let Some((_, handler)) = catches.find(|(tests, _)| {
                    tests.iter().any(|t| catches_name(t, &name))
                }) else {
                    return self.settle(Err(e));
                };
                let inner = caught(&self.cx, &name, &e);
                Ok(Stage::Eval(handler, Cx::from(inner)))
            }
            Trying::Finally(..) => Err(e),
            _ => self.settle(Err(e)),
        }
    }
}
