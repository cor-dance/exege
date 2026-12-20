// src/xquery/eval.rs
//
// XQuery 4.0 evaluator
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Executes compiled [`Query`] modules against [`exi::dom::Document`].

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cmp::Ordering;

use exi::OwnedName;
use exi::dom::{Document, NodeId};

use crate::xdm::{Atomic, AtomizationMode, Item, Node, Sequence};
use crate::xpath::{DynamicContext, HostFunctions};
use crate::xquery::{DirContent, DirElement, FlworClause, FunctionDecl, Query, XQExpr};
use crate::{Error, ErrorCode, Result};

const DEFAULT_MAX_DEPTH: usize = 256;
const DEFAULT_MAX_SEQUENCE_LEN: usize = 1_000_000;

/// Runtime options for [`Query::evaluate_with`] and
/// [`Query::evaluate_to_doc`].
///
/// ```
/// use exege::xdm::{Atomic, AtomizationMode, Sequence};
/// use exege::xquery::QueryOptions;
/// let opts = QueryOptions::new()
///     .with_var(exi::OwnedName::new("", "n"), Sequence::from(Atomic::integer(5)))
///     .with_atomization(AtomizationMode::Typed)
///     .with_max_depth(64)
///     .with_max_sequence_len(1000);
/// assert_eq!(opts.max_depth(), 64);
/// assert_eq!(opts.max_sequence_len(), 1000);
/// assert_eq!(opts.atomization(), AtomizationMode::Typed);
/// ```
#[derive(Clone, Debug)]
pub struct QueryOptions {
    vars: Vec<(OwnedName, Sequence)>,
    atomization: AtomizationMode,
    max_depth: usize,
    max_sequence_len: usize,
}

impl Default for QueryOptions {
    fn default() -> Self {
        QueryOptions {
            vars: Vec::new(),
            atomization: AtomizationMode::default(),
            max_depth: DEFAULT_MAX_DEPTH,
            max_sequence_len: DEFAULT_MAX_SEQUENCE_LEN,
        }
    }
}

impl QueryOptions {
    /// Creates default options.
    ///
    /// ```
    /// use exege::xquery::QueryOptions;
    /// assert_eq!(QueryOptions::new().max_depth(), 256);
    /// ```
    pub fn new() -> Self {
        QueryOptions::default()
    }

    /// Supplies a value for an external variable.
    ///
    /// ```
    /// use exege::xdm::{Atomic, Sequence};
    /// use exege::xquery::QueryOptions;
    /// let opts = QueryOptions::new()
    ///     .with_var(exi::OwnedName::new("", "x"), Sequence::from(Atomic::integer(1)));
    /// assert_eq!(opts.vars().len(), 1);
    /// ```
    pub fn with_var(mut self, name: OwnedName, value: Sequence) -> Self {
        self.vars.push((name, value));
        self
    }

    /// Sets the [`AtomizationMode`].
    ///
    /// ```
    /// use exege::xdm::AtomizationMode;
    /// use exege::xquery::QueryOptions;
    /// assert_eq!(
    ///     QueryOptions::new().with_atomization(AtomizationMode::Typed).atomization(),
    ///     AtomizationMode::Typed
    /// );
    /// ```
    pub fn with_atomization(mut self, mode: AtomizationMode) -> Self {
        self.atomization = mode;
        self
    }

    /// Sets the maximum function recursion depth.
    ///
    /// ```
    /// use exege::xquery::QueryOptions;
    /// assert_eq!(QueryOptions::new().with_max_depth(16).max_depth(), 16);
    /// ```
    pub fn with_max_depth(mut self, max_depth: usize) -> Self {
        self.max_depth = max_depth;
        self
    }

    /// Sets the maximum sequence length allowed for range expressions.
    ///
    /// ```
    /// use exege::xquery::QueryOptions;
    /// assert_eq!(QueryOptions::new().with_max_sequence_len(50).max_sequence_len(), 50);
    /// ```
    pub fn with_max_sequence_len(mut self, max: usize) -> Self {
        self.max_sequence_len = max;
        self
    }

    /// Returns supplied external variables.
    ///
    /// ```
    /// use exege::xquery::QueryOptions;
    /// assert!(QueryOptions::new().vars().is_empty());
    /// ```
    pub fn vars(&self) -> &[(OwnedName, Sequence)] {
        &self.vars
    }

    /// Returns the active [`AtomizationMode`].
    ///
    /// ```
    /// use exege::xdm::AtomizationMode;
    /// use exege::xquery::QueryOptions;
    /// assert_eq!(QueryOptions::new().atomization(), AtomizationMode::Untyped);
    /// ```
    pub fn atomization(&self) -> AtomizationMode {
        self.atomization
    }

    /// Returns the configured maximum recursion depth.
    ///
    /// ```
    /// use exege::xquery::QueryOptions;
    /// assert_eq!(QueryOptions::new().max_depth(), 256);
    /// ```
    pub fn max_depth(&self) -> usize {
        self.max_depth
    }

    /// Returns the configured maximum sequence length.
    ///
    /// ```
    /// use exege::xquery::QueryOptions;
    /// assert_eq!(QueryOptions::new().max_sequence_len(), 1_000_000);
    /// ```
    pub fn max_sequence_len(&self) -> usize {
        self.max_sequence_len
    }
}

impl Query {
    /// Evaluates the query against `doc` with default [`QueryOptions`].
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xquery::Query;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let doc = Document::parse_xml(&strings, br#"<n>21</n>"#)?;
    /// let q = Query::compile("/n * 2")?;
    /// let seq = q.evaluate(&doc)?;
    /// assert_eq!(seq.first().unwrap().as_atomic().unwrap().to_f64()?, 42.0);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn evaluate<'g>(&self, doc: &Document<'g>) -> Result<Sequence> {
        self.evaluate_with(doc, &QueryOptions::default())
    }

    /// Evaluates the query against `doc` with explicit [`QueryOptions`].
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{Atomic, Sequence};
    /// use exege::xquery::{Query, QueryOptions};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let doc = Document::new(&strings);
    /// let q = Query::compile("declare variable $k external; $k + 1")?;
    /// let opts = QueryOptions::new()
    ///     .with_var(exi::OwnedName::new("", "k"), Sequence::from(Atomic::integer(9)));
    /// let seq = q.evaluate_with(&doc, &opts)?;
    /// assert_eq!(seq.first().unwrap().as_atomic().unwrap().to_f64()?, 10.0);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn evaluate_with<'g>(
        &self,
        doc: &Document<'g>,
        opts: &QueryOptions,
    ) -> Result<Sequence> {
        let (seq, _out) = self.run(doc, opts)?;
        Ok(seq)
    }

    /// Evaluates the query and returns the result as a new
    /// [`exi::dom::Document`] sharing `doc`'s string pool.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xquery::{Query, QueryOptions};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let src = Document::parse_xml(&strings, br#"<a><x>1</x><x>2</x></a>"#)?;
    /// let q = Query::compile("<out>{for $x in /a/x return <i v='{$x}'/>}</out>")?;
    /// let out = q.evaluate_to_doc(&src, &QueryOptions::new())?;
    /// assert_eq!(out.to_xml()?, r#"<out><i v="1"/><i v="2"/></out>"#);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn evaluate_to_doc<'g>(
        &self,
        doc: &Document<'g>,
        opts: &QueryOptions,
    ) -> Result<Document<'g>> {
        let (seq, mut out_doc) = self.run(doc, opts)?;
        if out_doc.root().is_none()
            && let Some(Item::Node(Node::Dom { doc: d_id, id })) = seq.first()
            && *d_id == crate::xdm::DocId(0)
            && doc.kind(*id) == exi::dom::NodeKind::Element
        {
            let copied = out_doc.import(doc, *id, true)?;
            out_doc.set_root(copied)?;
        }
        Ok(out_doc)
    }

    fn run<'g>(
        &self,
        doc: &Document<'g>,
        opts: &QueryOptions,
    ) -> Result<(Sequence, Document<'g>)> {
        let mut ctx = DynamicContext::from_doc(doc)
            .with_static(self.static_ctx.clone())
            .with_atomization(opts.atomization)
            .with_max_call_depth(opts.max_depth)
            .with_max_sequence_len(opts.max_sequence_len);
        let mut globals: Vec<(OwnedName, Sequence)> = Vec::new();
        let mut out_doc = Document::new(doc.strings());

        for vd in &self.vars {
            let val = if vd.external {
                if let Some((_, supplied)) = opts
                    .vars
                    .iter()
                    .find(|(k, _)| k.as_name() == vd.name.as_name())
                {
                    supplied.clone()
                } else if let Some(def) = &vd.expr {
                    let host = XQHost {
                        query: self,
                        globals: &globals,
                        source: doc,
                        opts,
                    };
                    eval_xq(def, &mut ctx, &host, &mut out_doc, None)?
                } else {
                    return Err(Error::new(
                        ErrorCode::Xpst0008,
                        format!(
                            "external variable ${} not supplied",
                            vd.name.as_name().local_name()
                        ),
                    ));
                }
            } else {
                let host = XQHost {
                    query: self,
                    globals: &globals,
                    source: doc,
                    opts,
                };
                eval_xq(
                    vd.expr.as_ref().unwrap(),
                    &mut ctx,
                    &host,
                    &mut out_doc,
                    None,
                )?
            };
            ctx.bind_var(vd.name.clone(), val.clone());
            globals.push((vd.name.clone(), val));
        }

        let host = XQHost { query: self, globals: &globals, source: doc, opts };
        let seq = eval_xq(&self.body, &mut ctx, &host, &mut out_doc, None)?;
        Ok((seq, out_doc))
    }
}

struct XQHost<'q, 'd, 'g, 'o> {
    query: &'q Query,
    globals: &'q [(OwnedName, Sequence)],
    source: &'d Document<'g>,
    opts: &'o QueryOptions,
}

impl HostFunctions for XQHost<'_, '_, '_, '_> {
    fn call(
        &self,
        name: &OwnedName,
        args: &[Sequence],
        ctx: &DynamicContext<'_, '_>,
    ) -> Option<Result<Sequence>> {
        let f: &FunctionDecl = self
            .query
            .functions
            .iter()
            .find(|fd| {
                fd.name.as_name() == name.as_name()
                    && fd.params.len() == args.len()
            })?;
        let next_depth = ctx.call_depth().saturating_add(1);
        if next_depth > self.opts.max_depth {
            return Some(Err(Error::new(
                ErrorCode::LimitExceeded,
                format!(
                    "maximum recursion depth {} exceeded",
                    self.opts.max_depth
                ),
            )));
        }
        let mut fctx = DynamicContext::from_doc(self.source)
            .with_static(self.query.static_ctx.clone())
            .with_atomization(self.opts.atomization)
            .with_max_call_depth(self.opts.max_depth)
            .with_max_sequence_len(self.opts.max_sequence_len)
            .with_call_depth(next_depth);
        for (k, v) in self.globals {
            fctx.bind_var(k.clone(), v.clone());
        }
        for (p, v) in f.params.iter().zip(args.iter()) {
            fctx.bind_var(p.clone(), v.clone());
        }
        let mut tmp = Document::new(self.source.strings());
        Some(eval_xq(&f.body, &mut fctx, self, &mut tmp, None))
    }
}

fn eval_xq<'d, 'g>(
    expr: &XQExpr,
    ctx: &mut DynamicContext<'d, 'g>,
    host: &XQHost<'_, 'd, 'g, '_>,
    dst: &mut Document<'g>,
    parent: Option<NodeId>,
) -> Result<Sequence> {
    match expr {
        XQExpr::XPath(e) => {
            let seq = e.evaluate_with_host(ctx, host)?;
            if let Some(pid) = parent {
                let mut first = true;
                for item in seq.iter() {
                    match item {
                        Item::Atomic(a) => {
                            if !first {
                                let sp = dst.new_text(" ");
                                dst.append_child(pid, sp)?;
                            }
                            let t = dst.new_text(&a.to_xpath_string());
                            dst.append_child(pid, t)?;
                            first = false;
                        }
                        Item::Node(Node::Dom { doc: d_id, id }) => {
                            let src_doc = ctx
                                .docs()
                                .get_doc(*d_id)
                                .unwrap_or(host.source);
                            let c = dst.import(src_doc, *id, true)?;
                            dst.append_child(pid, c)?;
                            first = true;
                        }
                        _ => {}
                    }
                }
            }
            Ok(seq)
        }
        XQExpr::Sequence(items) => {
            let mut out = Sequence::empty();
            for it in items {
                out = out.concat(eval_xq(it, ctx, host, dst, parent)?);
            }
            Ok(out)
        }
        XQExpr::Flwor { clauses, ret } => {
            eval_flwor(clauses, ret, ctx, host, dst, parent)
        }
        XQExpr::DirectElement(el) => {
            let id = build_dir_element(el, ctx, host, dst, parent)?;
            Ok(Sequence::one(Item::Node(Node::dom(
                crate::xdm::DocId(0),
                id,
            ))))
        }
        XQExpr::ComputedElement { name, body } => {
            let nseq = name.evaluate_with_host(ctx, host)?;
            let nstr = nseq
                .first()
                .map(|i| ctx.item_string(i))
                .transpose()?
                .unwrap_or_default();
            let qn = resolve_dynamic_name(&nstr, ctx)?;
            let el = dst.new_element(qn.as_name())?;
            if let Some(pid) = parent {
                dst.append_child(pid, el)?;
            } else {
                dst.set_root(el)?;
            }
            eval_xq(body, ctx, host, dst, Some(el))?;
            Ok(Sequence::one(Item::Node(Node::dom(
                crate::xdm::DocId(0),
                el,
            ))))
        }
        XQExpr::ComputedAttribute { name, body } => {
            let nseq = name.evaluate_with_host(ctx, host)?;
            let nstr = nseq
                .first()
                .map(|i| ctx.item_string(i))
                .transpose()?
                .unwrap_or_default();
            let qn = resolve_dynamic_name(&nstr, ctx)?;
            let mut tmp = Document::new(dst.strings());
            let val_seq = eval_xq(body, ctx, host, &mut tmp, None)?;
            let val = join_seq_str(&val_seq, ctx)?;
            if let Some(pid) = parent {
                dst.set_attribute_value(
                    pid,
                    qn.as_name(),
                    exi::OwnedValue::Str(val.clone().into_boxed_str()),
                )?;
            }
            Ok(Sequence::from(Atomic::string(&val)))
        }
        XQExpr::ComputedText(body) => {
            let mut tmp = Document::new(dst.strings());
            let val_seq = eval_xq(body, ctx, host, &mut tmp, None)?;
            let val = join_seq_str(&val_seq, ctx)?;
            if let Some(pid) = parent
                && !val.is_empty()
            {
                let t = dst.new_text(&val);
                dst.append_child(pid, t)?;
            }
            Ok(Sequence::from(Atomic::string(&val)))
        }
        XQExpr::ComputedComment(body) => {
            let mut tmp = Document::new(dst.strings());
            let val_seq = eval_xq(body, ctx, host, &mut tmp, None)?;
            let val = join_seq_str(&val_seq, ctx)?;
            let c = dst.new_comment(&val);
            if let Some(pid) = parent {
                dst.append_child(pid, c)?;
            } else {
                dst.append_child(dst.document_node(), c)?;
            }
            Ok(Sequence::empty())
        }
        XQExpr::ComputedPI { name, body } => {
            let nseq = name.evaluate_with_host(ctx, host)?;
            let target = nseq
                .first()
                .map(|i| ctx.item_string(i))
                .transpose()?
                .unwrap_or_default();
            let mut tmp = Document::new(dst.strings());
            let val_seq = eval_xq(body, ctx, host, &mut tmp, None)?;
            let data = join_seq_str(&val_seq, ctx)?;
            let pi = dst.new_pi(&target, &data);
            if let Some(pid) = parent {
                dst.append_child(pid, pi)?;
            } else {
                dst.append_child(dst.document_node(), pi)?;
            }
            Ok(Sequence::empty())
        }
    }
}

fn build_dir_element<'d, 'g>(
    el: &DirElement,
    ctx: &mut DynamicContext<'d, 'g>,
    host: &XQHost<'_, 'd, 'g, '_>,
    dst: &mut Document<'g>,
    parent: Option<NodeId>,
) -> Result<NodeId> {
    let node = dst.new_element(el.name.as_name())?;
    if let Some(pid) = parent {
        dst.append_child(pid, node)?;
    } else {
        dst.set_root(node)?;
    }
    for (aname, parts) in &el.attrs {
        let mut val = String::new();
        for part in parts {
            match part {
                DirContent::Text(t) => val.push_str(t),
                DirContent::Expr(e) => {
                    let mut tmp = Document::new(dst.strings());
                    let seq = eval_xq(e, ctx, host, &mut tmp, None)?;
                    val.push_str(&join_seq_str(&seq, ctx)?);
                }
                DirContent::Element(_) => {}
            }
        }
        dst.set_attribute_value(
            node,
            aname.as_name(),
            exi::OwnedValue::Str(val.into_boxed_str()),
        )?;
    }
    for item in &el.content {
        match item {
            DirContent::Text(t) => {
                if !t.is_empty() {
                    let tn = dst.new_text(t);
                    dst.append_child(node, tn)?;
                }
            }
            DirContent::Element(child) => {
                build_dir_element(child, ctx, host, dst, Some(node))?;
            }
            DirContent::Expr(e) => {
                eval_xq(e, ctx, host, dst, Some(node))?;
            }
        }
    }
    Ok(node)
}

fn eval_flwor<'d, 'g>(
    clauses: &[FlworClause],
    ret: &XQExpr,
    ctx: &mut DynamicContext<'d, 'g>,
    host: &XQHost<'_, 'd, 'g, '_>,
    dst: &mut Document<'g>,
    parent: Option<NodeId>,
) -> Result<Sequence> {
    // Build tuple stream incrementally.
    let mut tuples: Vec<DynamicContext<'d, 'g>> = alloc::vec![ctx.clone()];
    let mut order_keys: Vec<(crate::xpath::Expr, bool)> = Vec::new();
    let flush_order = |tuples: &mut Vec<DynamicContext<'d, 'g>>,
                       keys: &mut Vec<(crate::xpath::Expr, bool)>|
     -> Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        type SortKeyVal = (String, Option<f64>);
        let mut keyed: Vec<(Vec<SortKeyVal>, DynamicContext<'d, 'g>)> =
            Vec::with_capacity(tuples.len());
        for t in tuples.drain(..) {
            let mut ks = Vec::with_capacity(keys.len());
            for (kexpr, _) in keys.iter() {
                let seq = kexpr.evaluate_with_host(&t, host)?;
                let s = join_seq_str(&seq, &t)?;
                let n = seq.first().and_then(|i| t.item_f64(i).ok());
                ks.push((s, n));
            }
            keyed.push((ks, t));
        }
        keyed.sort_by(|(ka, _), (kb, _)| {
            for (idx, (_, desc)) in keys.iter().enumerate() {
                let (sa, na) = &ka[idx];
                let (sb, nb) = &kb[idx];
                let ord = match (na, nb) {
                    (Some(a), Some(b)) => {
                        a.partial_cmp(b).unwrap_or(Ordering::Equal)
                    }
                    _ => sa.cmp(sb),
                };
                if ord != Ordering::Equal {
                    return if *desc { ord.reverse() } else { ord };
                }
            }
            Ordering::Equal
        });
        *tuples = keyed.into_iter().map(|(_, t)| t).collect();
        keys.clear();
        Ok(())
    };
    for clause in clauses {
        match clause {
            FlworClause::For { var, pos_var, expr } => {
                flush_order(&mut tuples, &mut order_keys)?;
                let mut next = Vec::new();
                for t in tuples {
                    let seq = expr.evaluate_with_host(&t, host)?;
                    for (idx, item) in seq.into_iter().enumerate() {
                        let mut nt = t.clone();
                        nt.bind_var(var.clone(), Sequence::one(item));
                        if let Some(pv) = pos_var {
                            nt.bind_var(
                                pv.clone(),
                                Sequence::from(Atomic::integer(
                                    (idx + 1) as i64,
                                )),
                            );
                        }
                        next.push(nt);
                    }
                }
                tuples = next;
            }
            FlworClause::Let { var, expr } => {
                flush_order(&mut tuples, &mut order_keys)?;
                for t in &mut tuples {
                    let mut tmp = Document::new(dst.strings());
                    let val = eval_xq(expr, t, host, &mut tmp, None)?;
                    t.bind_var(var.clone(), val);
                }
            }
            FlworClause::Where(cond) => {
                flush_order(&mut tuples, &mut order_keys)?;
                let mut next = Vec::new();
                for t in tuples {
                    if cond
                        .evaluate_with_host(&t, host)?
                        .effective_boolean_value()?
                    {
                        next.push(t);
                    }
                }
                tuples = next;
            }
            FlworClause::OrderBy { expr, descending } => {
                order_keys.push((expr.clone(), *descending));
            }
            FlworClause::Count(var) => {
                flush_order(&mut tuples, &mut order_keys)?;
                for (idx, t) in tuples.iter_mut().enumerate() {
                    t.bind_var(
                        var.clone(),
                        Sequence::from(Atomic::integer((idx + 1) as i64)),
                    );
                }
            }
        }
    }
    flush_order(&mut tuples, &mut order_keys)?;

    let mut out = Sequence::empty();
    for mut t in tuples {
        out = out.concat(eval_xq(ret, &mut t, host, dst, parent)?);
    }
    Ok(out)
}

fn resolve_dynamic_name(
    raw: &str,
    ctx: &DynamicContext<'_, '_>,
) -> Result<OwnedName> {
    let raw = raw.trim();
    if let Some((prefix, local)) = raw.split_once(':') {
        let uri =
            ctx.static_context().namespace_uri(prefix).ok_or_else(|| {
                Error::new(
                    ErrorCode::Xpst0081,
                    format!("unbound namespace prefix '{prefix}'"),
                )
            })?;
        Ok(OwnedName::new(uri, local).with_prefix(prefix))
    } else {
        Ok(OwnedName::new(
            ctx.static_context().default_element_namespace(),
            raw,
        ))
    }
}

fn join_seq_str(seq: &Sequence, ctx: &DynamicContext<'_, '_>) -> Result<String> {
    let mut out = String::new();
    for (idx, item) in seq.iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        out.push_str(&ctx.item_string(item)?);
    }
    Ok(out)
}
