// src/xslt/eval.rs
//
// XSLT 4.0 transformation engine
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Executes a compiled [`Stylesheet`] against a source
//! [`exi::dom::Document`], producing a new [`exi::dom::Document`] that
//! shares the source's [`exi::strings::GlobalStrings`].
//!
//! Typed [`exi::Value`] payloads are preserved on `<xsl:copy>`,
//! `<xsl:copy-of>`, and built-in template text copying.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;

use exi::OwnedName;
use exi::dom::{Document, NodeId};

use crate::xdm::{
    Atomic, AtomizationMode, DocId, DocSet, Item, Node, Sequence, TreeView,
    XdmNodeKind,
};
use crate::xpath::{DynamicContext, Expr, HostFunctions, StaticContext};
use crate::xslt::compile::{
    GroupSpec, Instruction, ModeName, NumberLevel, ParamDecl, SortKey,
    Stylesheet, Template, VarValue,
};
use crate::xslt::pattern::Pattern;
use crate::{Error, ErrorCode, Result};

const FN_NS: &str = "http://www.w3.org/2005/xpath-functions";

/// Runtime options for [`Stylesheet::transform_with`].
///
/// ```
/// use exege::xdm::{Atomic, AtomizationMode, Sequence};
/// use exege::xslt::TransformOptions;
/// let opts = TransformOptions::new()
///     .with_param(exi::OwnedName::new("", "title"), Sequence::from(Atomic::string("Hi")))
///     .with_atomization(AtomizationMode::Typed);
/// assert_eq!(opts.atomization(), AtomizationMode::Typed);
/// ```
#[derive(Clone, Debug, Default)]
pub struct TransformOptions {
    params: Vec<(OwnedName, Sequence)>,
    initial_mode: Option<OwnedName>,
    atomization: AtomizationMode,
}

impl TransformOptions {
    /// Creates default transform options (`Untyped` atomization,
    /// default mode, no stylesheet parameters).
    ///
    /// ```
    /// use exege::xslt::TransformOptions;
    /// assert!(TransformOptions::new().initial_mode().is_none());
    /// ```
    pub fn new() -> Self {
        TransformOptions::default()
    }

    /// Supplies a global stylesheet parameter value.
    ///
    /// ```
    /// use exege::xdm::{Atomic, Sequence};
    /// use exege::xslt::TransformOptions;
    /// let opts = TransformOptions::new()
    ///     .with_param(exi::OwnedName::new("", "n"), Sequence::from(Atomic::integer(3)));
    /// assert_eq!(opts.params().len(), 1);
    /// ```
    pub fn with_param(mut self, name: OwnedName, value: Sequence) -> Self {
        self.params.push((name, value));
        self
    }

    /// Sets the initial template mode.
    ///
    /// ```
    /// use exege::xslt::TransformOptions;
    /// let opts = TransformOptions::new()
    ///     .with_mode(exi::OwnedName::new("", "summary"));
    /// assert!(opts.initial_mode().unwrap().as_name().is("", "summary"));
    /// ```
    pub fn with_mode(mut self, mode: OwnedName) -> Self {
        self.initial_mode = Some(mode);
        self
    }

    /// Sets the XDM [`AtomizationMode`] used while evaluating XPath
    /// expressions.
    ///
    /// ```
    /// use exege::xdm::AtomizationMode;
    /// use exege::xslt::TransformOptions;
    /// let opts = TransformOptions::new().with_atomization(AtomizationMode::Typed);
    /// assert_eq!(opts.atomization(), AtomizationMode::Typed);
    /// ```
    pub fn with_atomization(mut self, mode: AtomizationMode) -> Self {
        self.atomization = mode;
        self
    }

    /// Returns the supplied stylesheet parameters.
    ///
    /// ```
    /// use exege::xslt::TransformOptions;
    /// assert!(TransformOptions::new().params().is_empty());
    /// ```
    pub fn params(&self) -> &[(OwnedName, Sequence)] {
        &self.params
    }

    /// Returns the initial mode name, if overridden.
    ///
    /// ```
    /// use exege::xslt::TransformOptions;
    /// assert!(TransformOptions::new().initial_mode().is_none());
    /// ```
    pub fn initial_mode(&self) -> Option<&OwnedName> {
        self.initial_mode.as_ref()
    }

    /// Returns the configured [`AtomizationMode`].
    ///
    /// ```
    /// use exege::xdm::AtomizationMode;
    /// use exege::xslt::TransformOptions;
    /// assert_eq!(TransformOptions::new().atomization(), AtomizationMode::Untyped);
    /// ```
    pub fn atomization(&self) -> AtomizationMode {
        self.atomization
    }
}

impl Stylesheet {
    /// Transforms `source` using default [`TransformOptions`].
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::Stylesheet;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    ///   <xsl:template match="/"><out><xsl:value-of select="/in"/></out></xsl:template>
    /// </xsl:stylesheet>"#;
    /// let src = Document::parse_xml(&strings, br#"<in>hello</in>"#)?;
    /// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
    /// let out = sheet.transform(&src)?;
    /// assert_eq!(out.to_xml()?, "<out>hello</out>");
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn transform<'g>(
        &self,
        source: &Document<'g>,
    ) -> Result<Document<'g>> {
        self.transform_with(source, &TransformOptions::default())
    }

    /// Transforms `source` with explicit [`TransformOptions`].
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{Atomic, Sequence};
    /// use exege::xslt::{Stylesheet, TransformOptions};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    ///   <xsl:param name="who" select="'world'"/>
    ///   <xsl:template match="/"><hi><xsl:value-of select="$who"/></hi></xsl:template>
    /// </xsl:stylesheet>"#;
    /// let src = Document::parse_xml(&strings, br#"<r/>"#)?;
    /// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
    /// let opts = TransformOptions::new()
    ///     .with_param(exi::OwnedName::new("", "who"), Sequence::from(Atomic::string("exege")));
    /// let out = sheet.transform_with(&src, &opts)?;
    /// assert_eq!(out.to_xml()?, "<hi>exege</hi>");
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn transform_with<'g>(
        &self,
        source: &Document<'g>,
        opts: &TransformOptions,
    ) -> Result<Document<'g>> {
        let mut dst = Document::new(source.strings());
        let doc_node = dst.document_node();
        let mut builder = ResultBuilder {
            dst: &mut dst,
            stack: vec![Frame {
                id: doc_node,
                is_doc: true,
                has_child: false,
            }],
        };

        let mut base_ctx = DynamicContext::from_doc(source)
            .with_atomization(opts.atomization);
        for (name, val) in &opts.params {
            base_ctx.bind_var(name.clone(), val.clone());
        }

        // Pick the highest (precedence, order) declaration for each
        // global variable/param name so importing modules override
        // imported ones.
        let mut winning_globals: Vec<&crate::xslt::compile::GlobalDecl> =
            Vec::new();
        for g in &self.globals {
            if let Some(pos) = winning_globals
                .iter()
                .position(|w| w.name.as_name() == g.name.as_name())
            {
                let cur = winning_globals[pos];
                if (g.precedence, g.order) > (cur.precedence, cur.order) {
                    winning_globals[pos] = g;
                }
            } else {
                winning_globals.push(g);
            }
        }
        winning_globals.sort_by_key(|g| g.order);

        // Build global variables with a temporary host so globals can
        // invoke `xsl:function`.
        let mut globals: Vec<(OwnedName, Sequence)> = Vec::new();
        let mut key_index: Vec<(OwnedName, Vec<(Atomic, Node)>)> = Vec::new();
        for g in winning_globals {
            if g.is_param
                && let Some((_, supplied)) = opts
                    .params
                    .iter()
                    .find(|(k, _)| k.as_name() == g.name.as_name())
            {
                globals.push((g.name.clone(), supplied.clone()));
                continue;
            }
            let tmp_host = XsltHost {
                sheet: self,
                source,
                globals: &globals,
                key_index: &key_index,
                atomization: opts.atomization,
            };
            let val = match &g.default {
                Some(vv) => {
                    let gctx =
                        base_ctx.clone().with_static(g.static_ctx.clone());
                    eval_var_value(self, vv, &gctx, source, &tmp_host)?
                }
                None => Sequence::empty(),
            };
            base_ctx.bind_var(g.name.clone(), val.clone());
            globals.push((g.name.clone(), val));
        }

        if !self.keys.is_empty() {
            key_index = build_key_index(self, source, &base_ctx)?;
        }

        let host = XsltHost {
            sheet: self,
            source,
            globals: &globals,
            key_index: &key_index,
            atomization: opts.atomization,
        };
        let mode = match &opts.initial_mode {
            Some(m) => ModeName::Named(m.clone()),
            None => ModeName::Default,
        };
        let root_item = base_ctx.context_item().cloned().unwrap();
        let mut engine = Engine { sheet: self, source, host: &host };
        engine.apply_templates(
            &[root_item],
            &mode,
            &[],
            &base_ctx,
            &mut builder,
        )?;
        Ok(dst)
    }
}

type KeyEntry = (Atomic, Node);
type KeyIndex = Vec<(OwnedName, Vec<KeyEntry>)>;

struct XsltHost<'s, 'd, 'g> {
    sheet: &'s Stylesheet,
    source: &'d Document<'g>,
    globals: &'s [(OwnedName, Sequence)],
    key_index: &'s KeyIndex,
    atomization: AtomizationMode,
}

impl HostFunctions for XsltHost<'_, '_, '_> {
    fn call(
        &self,
        name: &OwnedName,
        args: &[Sequence],
        ctx: &DynamicContext<'_, '_>,
    ) -> Option<Result<Sequence>> {
        // `fn:key($name, $values)`
        if name.as_name().is(FN_NS, "key") && args.len() == 2 {
            return Some(self.eval_key(&args[0], &args[1], ctx));
        }
        // User-defined `xsl:function` matching `(name, arity)`,
        // picking the highest `(precedence, order)`.
        let func = self
            .sheet
            .functions
            .iter()
            .filter(|f| {
                f.name.as_name() == name.as_name()
                    && f.params.len() == args.len()
            })
            .max_by_key(|f| (f.precedence, f.order))?;
        Some(self.eval_user_function(func, args))
    }
}

impl<'s, 'd, 'g> XsltHost<'s, 'd, 'g> {
    fn eval_key(
        &self,
        name_seq: &Sequence,
        vals_seq: &Sequence,
        ctx: &DynamicContext<'_, '_>,
    ) -> Result<Sequence> {
        let raw_name = match name_seq.first() {
            Some(i) => ctx.item_string(i)?,
            None => {
                return Err(Error::new(
                    ErrorCode::Xtde1260,
                    "key() requires a key name",
                ));
            }
        };
        let qn = parse_qname_in_sc(&raw_name, ctx.static_context())?;
        let bucket = self
            .key_index
            .iter()
            .find(|(k, _)| k.as_name() == qn.as_name())
            .map(|(_, entries)| entries)
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::Xtde1260,
                    format!("unknown key '{}'", qn.as_name().local_name()),
                )
            })?;
        let docs = DocSet::from_doc(self.source);
        let lookup_vals = docs.atomize_sequence(vals_seq, self.atomization)?;
        let view = TreeView::new(self.source);
        let mut nodes: Vec<Node> = Vec::new();
        for (k, n) in bucket {
            if lookup_vals.iter().any(|lv| k.same_key(lv)) {
                nodes.push(n.clone());
            }
        }
        nodes.sort_by(|a, b| view.compare_nodes(a, b));
        nodes.dedup();
        Ok(nodes.into_iter().map(Item::Node).collect())
    }

    fn eval_user_function(
        &self,
        func: &crate::xslt::compile::FunctionDecl,
        args: &[Sequence],
    ) -> Result<Sequence> {
        let mut fctx = DynamicContext::new(DocSet::from_doc(self.source))
            .with_atomization(self.atomization)
            .with_static(func.static_ctx.clone());
        for (k, v) in self.globals {
            fctx.bind_var(k.clone(), v.clone());
        }
        for (param, val) in func.params.iter().zip(args.iter()) {
            fctx.bind_var(param.name.clone(), val.clone());
        }
        eval_seq_body(&func.body, &mut fctx, self)
    }
}

fn parse_qname_in_sc(raw: &str, sc: &StaticContext) -> Result<OwnedName> {
    let raw = raw.trim();
    if let Some((p, local)) = raw.split_once(':') {
        let uri = sc.namespace_uri(p).ok_or_else(|| {
            Error::new(ErrorCode::Xpst0081, format!("unbound prefix '{p}'"))
        })?;
        Ok(OwnedName::new(uri, local).with_prefix(p))
    } else {
        Ok(OwnedName::new("", raw))
    }
}

fn build_key_index(
    sheet: &Stylesheet,
    source: &Document<'_>,
    base_ctx: &DynamicContext<'_, '_>,
) -> Result<KeyIndex> {
    let view = TreeView::new(source);
    let doc_id = view.doc_id();
    let mut all_nodes: Vec<Node> =
        vec![Node::dom(doc_id, view.document_node())];
    collect_key_nodes(view.document_node(), &view, &mut all_nodes);

    let mut index: KeyIndex = Vec::new();
    for key in &sheet.keys {
        let slot = match index
            .iter_mut()
            .find(|(k, _)| k.as_name() == key.name.as_name())
        {
            Some((_, v)) => v,
            None => {
                index.push((key.name.clone(), Vec::new()));
                &mut index.last_mut().unwrap().1
            }
        };
        for node in &all_nodes {
            if key
                .match_pattern
                .matched_priority(node, base_ctx, &key.static_ctx)?
                .is_some()
            {
                let uctx = base_ctx
                    .with_focus(Item::Node(node.clone()), 1, 1)
                    .with_current_item(Item::Node(node.clone()))
                    .with_static(key.static_ctx.clone());
                let vals = key.use_expr.evaluate(&uctx)?;
                for atom in DocSet::from_doc(source)
                    .atomize_sequence(&vals, base_ctx.atomization())?
                {
                    slot.push((atom, node.clone()));
                }
            }
        }
    }
    Ok(index)
}

fn collect_key_nodes(
    id: NodeId,
    view: &TreeView<'_, '_>,
    out: &mut Vec<Node>,
) {
    let doc_id = view.doc_id();
    for attr in view.attributes(id) {
        out.push(Node::dom(doc_id, attr));
    }
    for child in view.children(id) {
        out.push(Node::dom(doc_id, child));
        if view.kind(child) == Some(XdmNodeKind::Element) {
            collect_key_nodes(child, view, out);
        }
    }
}

struct Frame {
    id: NodeId,
    is_doc: bool,
    has_child: bool,
}

struct ResultBuilder<'r, 'g> {
    dst: &'r mut Document<'g>,
    stack: Vec<Frame>,
}

impl<'r, 'g> ResultBuilder<'r, 'g> {
    fn current(&self) -> &Frame {
        self.stack.last().expect("non-empty frame stack")
    }

    fn current_mut(&mut self) -> &mut Frame {
        self.stack.last_mut().expect("non-empty frame stack")
    }

    fn open_element(&mut self, name: OwnedName) -> Result<NodeId> {
        let el = self.dst.new_element(name.as_name())?;
        let (parent_id, is_doc) = {
            let p = self.current();
            (p.id, p.is_doc)
        };
        if is_doc {
            self.dst.set_root(el)?;
        } else {
            self.dst.append_child(parent_id, el)?;
        }
        self.current_mut().has_child = true;
        self.stack.push(Frame { id: el, is_doc: false, has_child: false });
        Ok(el)
    }

    fn close_element(&mut self) {
        if self.stack.len() > 1 {
            self.stack.pop();
        }
    }

    fn emit_text(&mut self, text: &str) -> Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        let (parent_id, is_doc) = {
            let p = self.current();
            (p.id, p.is_doc)
        };
        if is_doc {
            if text.bytes().all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
            {
                return Ok(());
            }
            return Err(Error::new(
                ErrorCode::Xtde0410,
                "cannot emit text directly under document node",
            ));
        }
        let node = self.dst.new_text(text);
        self.dst.append_child(parent_id, node)?;
        self.current_mut().has_child = true;
        Ok(())
    }

    fn emit_value(&mut self, value: exi::OwnedValue) -> Result<()> {
        let (parent_id, is_doc) = {
            let p = self.current();
            (p.id, p.is_doc)
        };
        if is_doc {
            return Err(Error::new(
                ErrorCode::Xtde0410,
                "cannot emit value directly under document node",
            ));
        }
        let node = self.dst.new_value(value);
        self.dst.append_child(parent_id, node)?;
        self.current_mut().has_child = true;
        Ok(())
    }

    fn emit_attribute(
        &mut self,
        name: OwnedName,
        value: exi::OwnedValue,
    ) -> Result<()> {
        let (parent_id, is_doc, has_child) = {
            let p = self.current();
            (p.id, p.is_doc, p.has_child)
        };
        if is_doc {
            return Err(Error::new(
                ErrorCode::Xtde0410,
                "cannot add attribute to document node",
            ));
        }
        if has_child {
            return Err(Error::new(
                ErrorCode::Xtde0410,
                "cannot add attribute after child node",
            ));
        }
        self.dst.set_attribute_value(parent_id, name.as_name(), value)?;
        Ok(())
    }

    fn emit_comment(&mut self, text: &str) -> Result<()> {
        let node = self.dst.new_comment(text);
        let parent = self.current().id;
        self.dst.append_child(parent, node)?;
        self.current_mut().has_child = true;
        Ok(())
    }

    fn emit_pi(&mut self, target: &str, data: &str) -> Result<()> {
        let node = self.dst.new_pi(target, data);
        let parent = self.current().id;
        self.dst.append_child(parent, node)?;
        self.current_mut().has_child = true;
        Ok(())
    }

    fn import_subtree(
        &mut self,
        src: &Document<'_>,
        id: NodeId,
    ) -> Result<()> {
        let (parent_id, is_doc) = {
            let p = self.current();
            (p.id, p.is_doc)
        };
        let copy = self.dst.import(src, id, true)?;
        if is_doc {
            if src.kind(id) == exi::dom::NodeKind::Element {
                self.dst.set_root(copy)?;
            } else {
                self.dst.append_child(parent_id, copy)?;
            }
        } else {
            self.dst.append_child(parent_id, copy)?;
        }
        self.current_mut().has_child = true;
        Ok(())
    }
}

struct Engine<'s, 'd, 'g, 'h> {
    sheet: &'s Stylesheet,
    source: &'d Document<'g>,
    host: &'h XsltHost<'s, 'd, 'g>,
}

impl<'s, 'd, 'g, 'h> Engine<'s, 'd, 'g, 'h> {
    fn base_template_ctx(
        &self,
        item: Item,
        position: usize,
        size: usize,
        outer: &DynamicContext<'d, 'g>,
        sc: &StaticContext,
    ) -> DynamicContext<'d, 'g> {
        let mut ctx = outer
            .with_focus(item.clone(), position, size)
            .with_current_item(item)
            .with_static(sc.clone());
        ctx.clear_vars();
        for (k, v) in self.host.globals {
            ctx.bind_var(k.clone(), v.clone());
        }
        ctx
    }

    fn find_template(
        &self,
        node: &Node,
        mode: &ModeName,
        ctx: &DynamicContext<'d, 'g>,
    ) -> Result<Option<&'s Template>> {
        let mut best: Option<(&'s Template, usize, f64, usize)> = None;
        for tmpl in &self.sheet.templates {
            let Some(pat) = &tmpl.match_pattern else {
                continue;
            };
            if !tmpl.modes.iter().any(|m| m.matches(mode)) {
                continue;
            }
            if let Some(default_prio) = pat.matched_priority_with_host(
                node,
                ctx,
                &tmpl.static_ctx,
                self.host,
            )? {
                let eff = tmpl.priority.unwrap_or(default_prio);
                let replace = match best {
                    None => true,
                    Some((_, best_prec, best_prio, best_ord)) => {
                        tmpl.precedence > best_prec
                            || (tmpl.precedence == best_prec
                                && (eff > best_prio
                                    || (eff == best_prio
                                        && tmpl.order > best_ord)))
                    }
                };
                if replace {
                    best = Some((tmpl, tmpl.precedence, eff, tmpl.order));
                }
            }
        }
        Ok(best.map(|(t, _, _, _)| t))
    }

    fn apply_templates(
        &mut self,
        items: &[Item],
        mode: &ModeName,
        passed_params: &[(OwnedName, Sequence)],
        ctx: &DynamicContext<'d, 'g>,
        builder: &mut ResultBuilder<'_, 'g>,
    ) -> Result<()> {
        let size = items.len();
        for (idx, item) in items.iter().enumerate() {
            let pos = idx + 1;
            let focus = ctx
                .with_focus(item.clone(), pos, size)
                .with_current_item(item.clone());
            match item {
                Item::Node(node) => {
                    if let Some(tmpl) =
                        self.find_template(node, mode, &focus)?
                    {
                        self.run_template(
                            tmpl,
                            item.clone(),
                            pos,
                            size,
                            passed_params,
                            ctx,
                            builder,
                        )?;
                    } else {
                        self.run_builtin(node, mode, &focus, builder)?;
                    }
                }
                Item::Atomic(a) => {
                    builder.emit_text(&a.to_xpath_string())?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn run_template(
        &mut self,
        tmpl: &'s Template,
        item: Item,
        pos: usize,
        size: usize,
        passed_params: &[(OwnedName, Sequence)],
        outer: &DynamicContext<'d, 'g>,
        builder: &mut ResultBuilder<'_, 'g>,
    ) -> Result<()> {
        let mut tctx =
            self.base_template_ctx(item, pos, size, outer, &tmpl.static_ctx);
        for param in &tmpl.params {
            let val = if let Some((_, supplied)) = passed_params
                .iter()
                .find(|(k, _)| k.as_name() == param.name.as_name())
            {
                supplied.clone()
            } else if let Some(def) = &param.default {
                let pctx = tctx.clone().with_static(param.static_ctx.clone());
                eval_var_value(self.sheet, def, &pctx, self.source, self.host)?
            } else {
                Sequence::empty()
            };
            tctx.bind_var(param.name.clone(), val);
        }
        self.exec_body(&tmpl.body, &tctx, &ModeName::Default, builder)?;
        Ok(())
    }

    fn run_builtin(
        &mut self,
        node: &Node,
        mode: &ModeName,
        ctx: &DynamicContext<'d, 'g>,
        builder: &mut ResultBuilder<'_, 'g>,
    ) -> Result<()> {
        let view = ctx.view(node.doc_id())?;
        match node {
            Node::Dom { id, .. } => match view.kind(*id) {
                Some(XdmNodeKind::Document) | Some(XdmNodeKind::Element) => {
                    let children: Vec<Item> = view
                        .children(*id)
                        .into_iter()
                        .map(|c| Item::from(Node::dom(node.doc_id(), c)))
                        .collect();
                    self.apply_templates(&children, mode, &[], ctx, builder)
                }
                Some(XdmNodeKind::Text) | Some(XdmNodeKind::Attribute) => {
                    if let Some(v) = view.exi_value(*id) {
                        builder.emit_value(v.to_owned())
                    } else {
                        builder.emit_text(&view.string_value(*id))
                    }
                }
                _ => Ok(()),
            },
            Node::Namespace(_) => Ok(()),
        }
    }

    fn exec_body(
        &mut self,
        body: &[Instruction],
        ctx: &DynamicContext<'d, 'g>,
        mode: &ModeName,
        builder: &mut ResultBuilder<'_, 'g>,
    ) -> Result<()> {
        let mut local_ctx = ctx.clone();
        for instr in body {
            match instr {
                Instruction::LiteralText(t) => builder.emit_text(t)?,
                Instruction::TextTemplate { template, static_ctx } => {
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    builder.emit_text(
                        &template.evaluate_with_host(&ictx, self.host)?,
                    )?;
                }
                Instruction::LiteralElement {
                    name,
                    attrs,
                    namespaces,
                    body,
                    static_ctx,
                } => {
                    let el = builder.open_element(name.clone())?;
                    for (prefix, uri) in namespaces {
                        if prefix.is_none() && name.as_name().uri().is_empty()
                        {
                            continue;
                        }
                        if builder.dst.search_ns(el, prefix.as_deref())
                            != Some(uri.as_ref())
                        {
                            let _ = builder.dst.declare_ns(
                                el,
                                prefix.as_deref(),
                                uri,
                            );
                        }
                    }
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    for (aname, avt) in attrs {
                        let val = avt.evaluate_with_host(&ictx, self.host)?;
                        builder.emit_attribute(
                            aname.clone(),
                            exi::OwnedValue::Str(val.into_boxed_str()),
                        )?;
                    }
                    self.exec_body(body, &local_ctx, mode, builder)?;
                    builder.close_element();
                }
                Instruction::ValueOf {
                    select,
                    body,
                    separator,
                    static_ctx,
                } => {
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    let text = if let Some(sel) = select {
                        let sep = match separator {
                            Some(avt) => {
                                avt.evaluate_with_host(&ictx, self.host)?
                            }
                            None => " ".to_string(),
                        };
                        let seq = sel.evaluate_with_host(&ictx, self.host)?;
                        join_seq(&seq, &sep, &ictx)?
                    } else {
                        self.eval_body_text(body, &local_ctx)?
                    };
                    builder.emit_text(&text)?;
                }
                Instruction::ApplyTemplates {
                    select,
                    mode: target_mode,
                    sorts,
                    with_params,
                    static_ctx,
                } => {
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    let mut items: Vec<Item> = match select {
                        Some(sel) => sel
                            .evaluate_with_host(&ictx, self.host)?
                            .into_iter()
                            .collect(),
                        None => match ictx.context_item() {
                            Some(Item::Node(Node::Dom { doc, id })) => ictx
                                .view(*doc)?
                                .children(*id)
                                .into_iter()
                                .map(|c| Item::from(Node::dom(*doc, c)))
                                .collect(),
                            _ => Vec::new(),
                        },
                    };
                    sort_items(&mut items, sorts, &local_ctx, self.host)?;
                    let params = self.eval_params(with_params, &local_ctx)?;
                    self.apply_templates(
                        &items,
                        target_mode,
                        &params,
                        &local_ctx,
                        builder,
                    )?;
                }
                Instruction::CallTemplate {
                    name,
                    with_params,
                    static_ctx: _,
                } => {
                    let tmpl = self
                        .sheet
                        .templates
                        .iter()
                        .filter(|t| {
                            t.name
                                .as_ref()
                                .is_some_and(|n| n.as_name() == name.as_name())
                        })
                        .max_by_key(|t| (t.precedence, t.order))
                        .ok_or_else(|| {
                            Error::new(
                                ErrorCode::Xtde0040,
                                format!(
                                    "template '{}' not found",
                                    name.as_name().local_name()
                                ),
                            )
                        })?;
                    let params = self.eval_params(with_params, &local_ctx)?;
                    let item = local_ctx
                        .context_item()
                        .cloned()
                        .unwrap_or_else(|| {
                            Item::from(Node::dom(
                                DocId(0),
                                self.source.document_node(),
                            ))
                        });
                    self.run_template(
                        tmpl, item, 1, 1, &params, &local_ctx, builder,
                    )?;
                }
                Instruction::ForEach { select, sorts, body, static_ctx } => {
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    let mut items: Vec<Item> = select
                        .evaluate_with_host(&ictx, self.host)?
                        .into_iter()
                        .collect();
                    sort_items(&mut items, sorts, &local_ctx, self.host)?;
                    let size = items.len();
                    for (idx, item) in items.into_iter().enumerate() {
                        let fctx = local_ctx
                            .with_focus(item.clone(), idx + 1, size)
                            .with_current_item(item);
                        self.exec_body(body, &fctx, mode, builder)?;
                    }
                }
                Instruction::ForEachGroup {
                    select,
                    spec,
                    sorts,
                    body,
                    static_ctx,
                } => {
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    let items: Vec<Item> = select
                        .evaluate_with_host(&ictx, self.host)?
                        .into_iter()
                        .collect();
                    let mut groups = compute_groups(
                        &items,
                        spec,
                        &ictx,
                        self.source,
                        self.host,
                    )?;
                    sort_groups(&mut groups, sorts, &local_ctx, self.host)?;
                    let size = groups.len();
                    for (idx, (key, members)) in groups.into_iter().enumerate()
                    {
                        let first = members[0].clone();
                        let seq: Sequence = members.into_iter().collect();
                        let gctx = local_ctx
                            .with_focus(first.clone(), idx + 1, size)
                            .with_current_item(first)
                            .with_current_group(seq, key);
                        self.exec_body(body, &gctx, mode, builder)?;
                    }
                }
                Instruction::Number {
                    value,
                    count,
                    from,
                    level,
                    format,
                    static_ctx,
                } => {
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    let nums = compute_numbers(
                        value.as_ref(),
                        count.as_ref(),
                        from.as_ref(),
                        *level,
                        &ictx,
                        self.host,
                    )?;
                    let fmt_str =
                        format.evaluate_with_host(&ictx, self.host)?;
                    builder.emit_text(&format_numbers(&nums, &fmt_str))?;
                }
                Instruction::If { test, body, static_ctx } => {
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    if test
                        .evaluate_with_host(&ictx, self.host)?
                        .effective_boolean_value()?
                    {
                        self.exec_body(body, &local_ctx, mode, builder)?;
                    }
                }
                Instruction::Choose { when, otherwise } => {
                    let mut matched = false;
                    for (test, wbody, wsc) in when {
                        let wctx = local_ctx.clone().with_static(wsc.clone());
                        if test
                            .evaluate_with_host(&wctx, self.host)?
                            .effective_boolean_value()?
                        {
                            self.exec_body(wbody, &local_ctx, mode, builder)?;
                            matched = true;
                            break;
                        }
                    }
                    if !matched {
                        self.exec_body(otherwise, &local_ctx, mode, builder)?;
                    }
                }
                Instruction::Variable { name, value, static_ctx } => {
                    let vctx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    let val = eval_var_value(
                        self.sheet,
                        value,
                        &vctx,
                        self.source,
                        self.host,
                    )?;
                    local_ctx.bind_var(name.clone(), val);
                }
                Instruction::Copy { body } => {
                    if let Some(item) = local_ctx.context_item().cloned() {
                        self.exec_copy(
                            &item, body, &local_ctx, mode, builder,
                        )?;
                    }
                }
                Instruction::CopyOf { select, static_ctx } => {
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    let seq = select.evaluate_with_host(&ictx, self.host)?;
                    for item in seq.iter() {
                        match item {
                            Item::Node(Node::Dom { id, .. }) => {
                                if self.source.kind(*id)
                                    == exi::dom::NodeKind::Document
                                {
                                    for c in self.source.children(*id) {
                                        builder
                                            .import_subtree(self.source, c)?;
                                    }
                                } else {
                                    builder
                                        .import_subtree(self.source, *id)?;
                                }
                            }
                            Item::Atomic(a) => {
                                builder.emit_value(a.to_exi())?;
                            }
                            _ => {}
                        }
                    }
                }
                Instruction::Element { name, namespace, body, static_ctx } => {
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    let raw_name =
                        name.evaluate_with_host(&ictx, self.host)?;
                    let ns_opt = match namespace {
                        Some(vt) => {
                            Some(vt.evaluate_with_host(&ictx, self.host)?)
                        }
                        None => None,
                    };
                    let qname = build_dynamic_qname(
                        &raw_name,
                        ns_opt.as_deref(),
                        static_ctx,
                    )?;
                    builder.open_element(qname)?;
                    self.exec_body(body, &local_ctx, mode, builder)?;
                    builder.close_element();
                }
                Instruction::Attribute {
                    name,
                    namespace,
                    select,
                    body,
                    static_ctx,
                } => {
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    let raw_name =
                        name.evaluate_with_host(&ictx, self.host)?;
                    let ns_opt = match namespace {
                        Some(vt) => {
                            Some(vt.evaluate_with_host(&ictx, self.host)?)
                        }
                        None => None,
                    };
                    let qname = build_dynamic_qname(
                        &raw_name,
                        ns_opt.as_deref(),
                        static_ctx,
                    )?;
                    let val = if let Some(sel) = select {
                        join_seq(
                            &sel.evaluate_with_host(&ictx, self.host)?,
                            " ",
                            &ictx,
                        )?
                    } else {
                        self.eval_body_text(body, &local_ctx)?
                    };
                    builder.emit_attribute(
                        qname,
                        exi::OwnedValue::Str(val.into_boxed_str()),
                    )?;
                }
                Instruction::Comment { select, body, static_ctx } => {
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    let text = if let Some(sel) = select {
                        join_seq(
                            &sel.evaluate_with_host(&ictx, self.host)?,
                            " ",
                            &ictx,
                        )?
                    } else {
                        self.eval_body_text(body, &local_ctx)?
                    };
                    builder.emit_comment(&text)?;
                }
                Instruction::ProcessingInstruction {
                    name,
                    select,
                    body,
                    static_ctx,
                } => {
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    let target = name.evaluate_with_host(&ictx, self.host)?;
                    let data = if let Some(sel) = select {
                        join_seq(
                            &sel.evaluate_with_host(&ictx, self.host)?,
                            " ",
                            &ictx,
                        )?
                    } else {
                        self.eval_body_text(body, &local_ctx)?
                    };
                    builder.emit_pi(&target, &data)?;
                }
                Instruction::Sequence { select, static_ctx } => {
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    let seq = select.evaluate_with_host(&ictx, self.host)?;
                    for item in seq.iter() {
                        match item {
                            Item::Atomic(a) => {
                                builder.emit_value(a.to_exi())?
                            }
                            Item::Node(Node::Dom { id, .. }) => {
                                builder.import_subtree(self.source, *id)?;
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn exec_copy(
        &mut self,
        item: &Item,
        body: &[Instruction],
        ctx: &DynamicContext<'d, 'g>,
        mode: &ModeName,
        builder: &mut ResultBuilder<'_, 'g>,
    ) -> Result<()> {
        match item {
            Item::Node(Node::Dom { doc, id }) => {
                let view = ctx.view(*doc)?;
                match view.kind(*id) {
                    Some(XdmNodeKind::Document) => {
                        self.exec_body(body, ctx, mode, builder)
                    }
                    Some(XdmNodeKind::Element) => {
                        let name = view
                            .node_name(*id)
                            .map(|n| n.to_owned())
                            .unwrap_or_else(|| OwnedName::new("", "element"));
                        builder.open_element(name)?;
                        self.exec_body(body, ctx, mode, builder)?;
                        builder.close_element();
                        Ok(())
                    }
                    Some(XdmNodeKind::Attribute) => {
                        let name = view.node_name(*id).unwrap().to_owned();
                        let val = match view.exi_value(*id) {
                            Some(v) => v.to_owned(),
                            None => exi::OwnedValue::Str(
                                view.string_value(*id).into_boxed_str(),
                            ),
                        };
                        builder.emit_attribute(name, val)
                    }
                    Some(XdmNodeKind::Text) => {
                        if let Some(v) = view.exi_value(*id) {
                            builder.emit_value(v.to_owned())
                        } else {
                            builder.emit_text(&view.string_value(*id))
                        }
                    }
                    Some(XdmNodeKind::Comment) => {
                        builder.emit_comment(&view.string_value(*id))
                    }
                    Some(XdmNodeKind::ProcessingInstruction) => {
                        let target = view
                            .node_name(*id)
                            .map_or("", |n| n.local_name())
                            .to_string();
                        builder.emit_pi(&target, &view.string_value(*id))
                    }
                    _ => Ok(()),
                }
            }
            Item::Atomic(a) => builder.emit_value(a.to_exi()),
            _ => Ok(()),
        }
    }

    fn eval_params(
        &mut self,
        decls: &[ParamDecl],
        ctx: &DynamicContext<'d, 'g>,
    ) -> Result<Vec<(OwnedName, Sequence)>> {
        let mut out = Vec::with_capacity(decls.len());
        for p in decls {
            let val = match &p.default {
                Some(vv) => {
                    let pctx = ctx.clone().with_static(p.static_ctx.clone());
                    eval_var_value(
                        self.sheet,
                        vv,
                        &pctx,
                        self.source,
                        self.host,
                    )?
                }
                None => Sequence::empty(),
            };
            out.push((p.name.clone(), val));
        }
        Ok(out)
    }

    fn eval_body_text(
        &mut self,
        body: &[Instruction],
        ctx: &DynamicContext<'d, 'g>,
    ) -> Result<String> {
        let mut tmp_doc = Document::new(self.source.strings());
        let wrapper = tmp_doc.new_element("_exege_tmp")?;
        tmp_doc.set_root(wrapper)?;
        let mut tmp_builder = ResultBuilder {
            dst: &mut tmp_doc,
            stack: vec![Frame {
                id: wrapper,
                is_doc: false,
                has_child: false,
            }],
        };
        self.exec_body(body, ctx, &ModeName::Default, &mut tmp_builder)?;
        Ok(tmp_doc.content(wrapper))
    }
}

fn eval_seq_body(
    body: &[Instruction],
    ctx: &mut DynamicContext<'_, '_>,
    host: &XsltHost<'_, '_, '_>,
) -> Result<Sequence> {
    let mut out = Sequence::empty();
    for instr in body {
        match instr {
            Instruction::Variable { name, value, static_ctx } => {
                let vctx = ctx.clone().with_static(static_ctx.clone());
                let val = eval_var_value(
                    host.sheet,
                    value,
                    &vctx,
                    host.source,
                    host,
                )?;
                ctx.bind_var(name.clone(), val);
            }
            Instruction::Sequence { select, static_ctx } => {
                let ictx = ctx.clone().with_static(static_ctx.clone());
                out = out.concat(select.evaluate_with_host(&ictx, host)?);
            }
            Instruction::ValueOf { select, body, separator, static_ctx } => {
                let ictx = ctx.clone().with_static(static_ctx.clone());
                let text = if let Some(sel) = select {
                    let sep = match separator {
                        Some(avt) => avt.evaluate_with_host(&ictx, host)?,
                        None => " ".to_string(),
                    };
                    join_seq(
                        &sel.evaluate_with_host(&ictx, host)?,
                        &sep,
                        &ictx,
                    )?
                } else {
                    let s = eval_seq_body(body, &mut ictx.clone(), host)?;
                    join_seq(&s, "", &ictx)?
                };
                out.push(Item::from(Atomic::string(&text)));
            }
            Instruction::LiteralText(t) => {
                out.push(Item::from(Atomic::string(t)));
            }
            Instruction::TextTemplate { template, static_ctx } => {
                let ictx = ctx.clone().with_static(static_ctx.clone());
                out.push(Item::from(Atomic::string(
                    &template.evaluate_with_host(&ictx, host)?,
                )));
            }
            Instruction::If { test, body, static_ctx } => {
                let ictx = ctx.clone().with_static(static_ctx.clone());
                if test
                    .evaluate_with_host(&ictx, host)?
                    .effective_boolean_value()?
                {
                    out = out.concat(eval_seq_body(
                        body,
                        &mut ctx.clone(),
                        host,
                    )?);
                }
            }
            Instruction::Choose { when, otherwise } => {
                let mut matched = false;
                for (test, wbody, wsc) in when {
                    let wctx = ctx.clone().with_static(wsc.clone());
                    if test
                        .evaluate_with_host(&wctx, host)?
                        .effective_boolean_value()?
                    {
                        out = out.concat(eval_seq_body(
                            wbody,
                            &mut ctx.clone(),
                            host,
                        )?);
                        matched = true;
                        break;
                    }
                }
                if !matched {
                    out = out.concat(eval_seq_body(
                        otherwise,
                        &mut ctx.clone(),
                        host,
                    )?);
                }
            }
            Instruction::ForEach { select, sorts, body, static_ctx } => {
                let ictx = ctx.clone().with_static(static_ctx.clone());
                let mut items: Vec<Item> = select
                    .evaluate_with_host(&ictx, host)?
                    .into_iter()
                    .collect();
                sort_items(&mut items, sorts, ctx, host)?;
                let size = items.len();
                for (idx, item) in items.into_iter().enumerate() {
                    let mut fctx = ctx
                        .with_focus(item.clone(), idx + 1, size)
                        .with_current_item(item);
                    out = out.concat(eval_seq_body(body, &mut fctx, host)?);
                }
            }
            other => {
                let mut tmp_doc = Document::new(host.source.strings());
                let wrapper = tmp_doc.new_element("_exege_tmp")?;
                tmp_doc.set_root(wrapper)?;
                let mut tmp_builder = ResultBuilder {
                    dst: &mut tmp_doc,
                    stack: vec![Frame {
                        id: wrapper,
                        is_doc: false,
                        has_child: false,
                    }],
                };
                let mut engine =
                    Engine { sheet: host.sheet, source: host.source, host };
                engine.exec_body(
                    core::slice::from_ref(other),
                    ctx,
                    &ModeName::Default,
                    &mut tmp_builder,
                )?;
                let text = tmp_doc.content(wrapper);
                if !text.is_empty() {
                    out.push(Item::from(Atomic::string(&text)));
                }
            }
        }
    }
    Ok(out)
}

fn eval_var_value<'d, 'g>(
    sheet: &Stylesheet,
    value: &VarValue,
    ctx: &DynamicContext<'d, 'g>,
    source: &'d Document<'g>,
    host: &XsltHost<'_, 'd, 'g>,
) -> Result<Sequence> {
    match value {
        VarValue::Select(expr) => expr.evaluate_with_host(ctx, host),
        VarValue::Body(body) => {
            let mut engine = Engine { sheet, source, host };
            let text = engine.eval_body_text(body, ctx)?;
            Ok(Sequence::from(Atomic::string(&text)))
        }
    }
}

type GroupEntry = (Option<Atomic>, Vec<Item>);

fn compute_groups(
    items: &[Item],
    spec: &GroupSpec,
    ctx: &DynamicContext<'_, '_>,
    source: &Document<'_>,
    host: &XsltHost<'_, '_, '_>,
) -> Result<Vec<GroupEntry>> {
    let size = items.len();
    let docs = DocSet::from_doc(source);
    let mut groups: Vec<GroupEntry> = Vec::new();
    match spec {
        GroupSpec::GroupBy(expr) => {
            for (idx, item) in items.iter().enumerate() {
                let fctx = ctx
                    .with_focus(item.clone(), idx + 1, size)
                    .with_current_item(item.clone());
                let keys = docs.atomize_sequence(
                    &expr.evaluate_with_host(&fctx, host)?,
                    ctx.atomization(),
                )?;
                for key in keys {
                    if let Some((_, members)) =
                        groups.iter_mut().find(|(k, _)| {
                            k.as_ref().is_some_and(|ek| ek.same_key(&key))
                        })
                    {
                        members.push(item.clone());
                    } else {
                        groups.push((Some(key), vec![item.clone()]));
                    }
                }
            }
        }
        GroupSpec::GroupAdjacent(expr) => {
            for (idx, item) in items.iter().enumerate() {
                let fctx = ctx
                    .with_focus(item.clone(), idx + 1, size)
                    .with_current_item(item.clone());
                let keys = docs.atomize_sequence(
                    &expr.evaluate_with_host(&fctx, host)?,
                    ctx.atomization(),
                )?;
                let key = keys.into_iter().next();
                let same = match (&groups.last().map(|(k, _)| k), &key) {
                    (Some(Some(prev)), Some(cur)) => prev.same_key(cur),
                    (Some(None), None) => true,
                    _ => false,
                };
                if same {
                    groups.last_mut().unwrap().1.push(item.clone());
                } else {
                    groups.push((key, vec![item.clone()]));
                }
            }
        }
        GroupSpec::GroupStartingWith(pat) => {
            for (idx, item) in items.iter().enumerate() {
                let fctx = ctx.with_focus(item.clone(), idx + 1, size);
                let starts = match item {
                    Item::Node(n) => pat
                        .matched_priority_with_host(
                            n,
                            &fctx,
                            ctx.static_context(),
                            host,
                        )?
                        .is_some(),
                    _ => false,
                };
                if starts || groups.is_empty() {
                    groups.push((None, vec![item.clone()]));
                } else {
                    groups.last_mut().unwrap().1.push(item.clone());
                }
            }
        }
        GroupSpec::GroupEndingWith(pat) => {
            for (idx, item) in items.iter().enumerate() {
                if groups.is_empty() {
                    groups.push((None, Vec::new()));
                }
                groups.last_mut().unwrap().1.push(item.clone());
                let fctx = ctx.with_focus(item.clone(), idx + 1, size);
                let ends = match item {
                    Item::Node(n) => pat
                        .matched_priority_with_host(
                            n,
                            &fctx,
                            ctx.static_context(),
                            host,
                        )?
                        .is_some(),
                    _ => false,
                };
                if ends && idx + 1 < size {
                    groups.push((None, Vec::new()));
                }
            }
        }
    }
    Ok(groups)
}

fn sort_groups(
    groups: &mut [GroupEntry],
    sorts: &[SortKey],
    ctx: &DynamicContext<'_, '_>,
    host: &XsltHost<'_, '_, '_>,
) -> Result<()> {
    if sorts.is_empty() || groups.len() <= 1 {
        return Ok(());
    }
    let size = groups.len();
    let mut keyed: Vec<(Vec<SortKeyValue>, GroupEntry)> =
        Vec::with_capacity(size);
    for (idx, (k, members)) in groups.iter().cloned().enumerate() {
        let first = members[0].clone();
        let gseq: Sequence = members.iter().cloned().collect();
        let mut keys = Vec::with_capacity(sorts.len());
        for sk in sorts {
            let sctx = ctx
                .with_focus(first.clone(), idx + 1, size)
                .with_current_item(first.clone())
                .with_current_group(gseq.clone(), k.clone())
                .with_static(sk.static_ctx.clone());
            let seq = sk.select.evaluate_with_host(&sctx, host)?;
            if sk.numeric {
                let n = seq
                    .first()
                    .and_then(|i| sctx.item_f64(i).ok())
                    .unwrap_or(f64::NAN);
                keys.push((Some(n), String::new()));
            } else {
                let s = seq
                    .first()
                    .map(|i| sctx.item_string(i))
                    .transpose()?
                    .unwrap_or_default();
                keys.push((None, s));
            }
        }
        keyed.push((keys, (k, members)));
    }
    keyed.sort_by(|(ka, _), (kb, _)| cmp_sort_keys(ka, kb, sorts));
    for (slot, (_, entry)) in groups.iter_mut().zip(keyed) {
        *slot = entry;
    }
    Ok(())
}

fn compute_numbers(
    value: Option<&Expr>,
    count: Option<&Pattern>,
    from: Option<&Pattern>,
    level: NumberLevel,
    ctx: &DynamicContext<'_, '_>,
    host: &XsltHost<'_, '_, '_>,
) -> Result<Vec<u64>> {
    if let Some(vexpr) = value {
        let seq = vexpr.evaluate_with_host(ctx, host)?;
        let mut out = Vec::with_capacity(seq.len());
        for item in seq.iter() {
            let f = ctx.item_f64(item)?;
            if f.is_finite() && f >= 0.0 {
                out.push(f as u64);
            }
        }
        return Ok(out);
    }
    let Some(Item::Node(node @ Node::Dom { doc, id })) = ctx.context_item()
    else {
        return Ok(Vec::new());
    };
    let view = ctx.view(*doc)?;
    let matches_count = |n: &Node| -> Result<bool> {
        match count {
            Some(pat) => Ok(pat
                .matched_priority_with_host(
                    n,
                    ctx,
                    ctx.static_context(),
                    host,
                )?
                .is_some()),
            None => {
                let Node::Dom { id: cid, .. } = n else {
                    return Ok(false);
                };
                if view.kind(*cid) != view.kind(*id) {
                    return Ok(false);
                }
                Ok(view.global_name(*cid) == view.global_name(*id))
            }
        }
    };
    let matches_from = |n: &Node| -> Result<bool> {
        match from {
            Some(pat) => Ok(pat
                .matched_priority_with_host(
                    n,
                    ctx,
                    ctx.static_context(),
                    host,
                )?
                .is_some()),
            None => Ok(false),
        }
    };

    match level {
        NumberLevel::Single => {
            let mut cur = Some(*id);
            while let Some(cid) = cur {
                let cn = Node::dom(*doc, cid);
                if matches_from(&cn)? {
                    return Ok(Vec::new());
                }
                if matches_count(&cn)? {
                    let mut n = 1u64;
                    for sib in view.preceding_siblings(cid) {
                        if matches_count(&Node::dom(*doc, sib))? {
                            n += 1;
                        }
                    }
                    return Ok(vec![n]);
                }
                cur = view.parent(cid);
            }
            Ok(Vec::new())
        }
        NumberLevel::Multiple => {
            let mut nums = Vec::new();
            let mut cur = Some(*id);
            while let Some(cid) = cur {
                let cn = Node::dom(*doc, cid);
                if matches_from(&cn)? {
                    break;
                }
                if matches_count(&cn)? {
                    let mut n = 1u64;
                    for sib in view.preceding_siblings(cid) {
                        if matches_count(&Node::dom(*doc, sib))? {
                            n += 1;
                        }
                    }
                    nums.push(n);
                }
                cur = view.parent(cid);
            }
            nums.reverse();
            Ok(nums)
        }
        NumberLevel::Any => {
            let mut all = Vec::new();
            collect_key_nodes(view.document_node(), &view, &mut all);
            let mut count_val = 0u64;
            for n in all {
                if matches_from(&n)? {
                    count_val = 0;
                }
                if matches_count(&n)? {
                    count_val += 1;
                }
                if &n == node {
                    return if count_val > 0 {
                        Ok(vec![count_val])
                    } else {
                        Ok(Vec::new())
                    };
                }
            }
            Ok(Vec::new())
        }
    }
}

fn format_numbers(nums: &[u64], format: &str) -> String {
    if nums.is_empty() {
        return String::new();
    }
    let mut prefix = String::new();
    let mut tokens: Vec<&str> = Vec::new();
    let mut seps: Vec<String> = Vec::new();
    let mut i = 0usize;
    let bytes = format.as_bytes();
    while i < bytes.len()
        && !is_fmt_token_char(format[i..].chars().next().unwrap())
    {
        let ch = format[i..].chars().next().unwrap();
        prefix.push(ch);
        i += ch.len_utf8();
    }
    while i < bytes.len() {
        let t_start = i;
        while i < bytes.len()
            && is_fmt_token_char(format[i..].chars().next().unwrap())
        {
            i += format[i..].chars().next().unwrap().len_utf8();
        }
        tokens.push(&format[t_start..i]);
        let mut sep = String::new();
        while i < bytes.len()
            && !is_fmt_token_char(format[i..].chars().next().unwrap())
        {
            let ch = format[i..].chars().next().unwrap();
            sep.push(ch);
            i += ch.len_utf8();
        }
        seps.push(sep);
    }
    let suffix = if seps.len() > tokens.len() || tokens.is_empty() {
        String::new()
    } else if i == bytes.len() && !seps.last().is_some_and(|s| s.is_empty()) {
        seps.pop().unwrap_or_default()
    } else {
        String::new()
    };
    let default_sep = seps.last().map_or(".", |s| s.as_str());
    let mut out = prefix;
    for (idx, &n) in nums.iter().enumerate() {
        if idx > 0 {
            let sep = seps.get(idx - 1).map_or(default_sep, |s| s.as_str());
            out.push_str(if sep.is_empty() { "." } else { sep });
        }
        let tok =
            tokens.get(idx).or_else(|| tokens.last()).copied().unwrap_or("1");
        out.push_str(&format_one(n, tok));
    }
    out.push_str(&suffix);
    out
}

fn is_fmt_token_char(c: char) -> bool {
    c.is_alphanumeric()
}

fn format_one(n: u64, token: &str) -> String {
    match token {
        "a" => to_alpha(n, b'a'),
        "A" => to_alpha(n, b'A'),
        "i" => to_roman(n).to_lowercase(),
        "I" => to_roman(n),
        t if t.bytes().all(|b| b.is_ascii_digit()) => {
            format!("{n:0width$}", width = t.len())
        }
        _ => n.to_string(),
    }
}

fn to_alpha(mut n: u64, base: u8) -> String {
    if n == 0 {
        return "0".into();
    }
    let mut chars = Vec::new();
    while n > 0 {
        n -= 1;
        chars.push((base + (n % 26) as u8) as char);
        n /= 26;
    }
    chars.reverse();
    chars.into_iter().collect()
}

fn to_roman(mut n: u64) -> String {
    if n == 0 {
        return "0".into();
    }
    const TABLE: &[(u64, &str)] = &[
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    let mut out = String::new();
    for &(val, sym) in TABLE {
        while n >= val {
            out.push_str(sym);
            n -= val;
        }
    }
    out
}

fn join_seq(
    seq: &Sequence,
    sep: &str,
    ctx: &DynamicContext<'_, '_>,
) -> Result<String> {
    let mut out = String::new();
    for (idx, item) in seq.iter().enumerate() {
        if idx > 0 {
            out.push_str(sep);
        }
        out.push_str(&ctx.item_string(item)?);
    }
    Ok(out)
}

type SortKeyValue = (Option<f64>, String);
type SortEntry = (Vec<SortKeyValue>, Item);

fn sort_items(
    items: &mut [Item],
    sorts: &[SortKey],
    ctx: &DynamicContext<'_, '_>,
    host: &XsltHost<'_, '_, '_>,
) -> Result<()> {
    if sorts.is_empty() || items.len() <= 1 {
        return Ok(());
    }
    let size = items.len();
    let mut keyed: Vec<SortEntry> = Vec::with_capacity(size);
    for (idx, item) in items.iter().cloned().enumerate() {
        let mut keys = Vec::with_capacity(sorts.len());
        for sk in sorts {
            let sctx = ctx
                .with_focus(item.clone(), idx + 1, size)
                .with_static(sk.static_ctx.clone());
            let seq = sk.select.evaluate_with_host(&sctx, host)?;
            if sk.numeric {
                let n = seq
                    .first()
                    .and_then(|i| sctx.item_f64(i).ok())
                    .unwrap_or(f64::NAN);
                keys.push((Some(n), String::new()));
            } else {
                let s = seq
                    .first()
                    .map(|i| sctx.item_string(i))
                    .transpose()?
                    .unwrap_or_default();
                keys.push((None, s));
            }
        }
        keyed.push((keys, item));
    }
    keyed.sort_by(|(ka, _), (kb, _)| cmp_sort_keys(ka, kb, sorts));
    for (slot, (_, item)) in items.iter_mut().zip(keyed) {
        *slot = item;
    }
    Ok(())
}

fn cmp_sort_keys(
    ka: &[SortKeyValue],
    kb: &[SortKeyValue],
    sorts: &[SortKey],
) -> Ordering {
    for (i, sk) in sorts.iter().enumerate() {
        let ord = if sk.numeric {
            let a = ka[i].0.unwrap_or(f64::NAN);
            let b = kb[i].0.unwrap_or(f64::NAN);
            cmp_sort_f64(a, b)
        } else {
            ka[i].1.cmp(&kb[i].1)
        };
        if ord != Ordering::Equal {
            return if sk.descending { ord.reverse() } else { ord };
        }
    }
    Ordering::Equal
}

fn cmp_sort_f64(a: f64, b: f64) -> Ordering {
    match (a.is_nan(), b.is_nan()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => a.partial_cmp(&b).unwrap_or(Ordering::Equal),
    }
}

fn build_dynamic_qname(
    raw: &str,
    ns_override: Option<&str>,
    sc: &StaticContext,
) -> Result<OwnedName> {
    let raw = raw.trim();
    let (prefix, local) = match raw.split_once(':') {
        Some((p, l)) => (Some(p), l),
        None => (None, raw),
    };
    let uri: Box<str> = match ns_override {
        Some(u) => u.into(),
        None => match prefix {
            Some(p) => sc
                .namespace_uri(p)
                .ok_or_else(|| {
                    Error::new(
                        ErrorCode::Xpst0081,
                        format!("unbound prefix '{p}'"),
                    )
                })?
                .into(),
            None => "".into(),
        },
    };
    let mut q = OwnedName::new(&uri, local);
    if let Some(p) = prefix {
        q = q.with_prefix(p);
    }
    Ok(q)
}
