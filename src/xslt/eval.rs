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

use crate::xdm::{Atomic, AtomizationMode, Item, Node, Sequence, XdmNodeKind};
use crate::xpath::{DynamicContext, StaticContext};
use crate::xslt::compile::{
    Instruction, ModeName, ParamDecl, SortKey, Stylesheet, Template, VarValue,
};
use crate::{Error, ErrorCode, Result};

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

        let mut globals = Vec::new();
        for (name, default, is_param, sc) in &self.globals {
            if *is_param
                && let Some((_, supplied)) = opts
                    .params
                    .iter()
                    .find(|(k, _)| k.as_name() == name.as_name())
            {
                globals.push((name.clone(), supplied.clone()));
                continue;
            }
            let val = match default {
                Some(vv) => {
                    let gctx = base_ctx.clone().with_static(sc.clone());
                    eval_var_value(self, vv, &gctx, source)?
                }
                None => Sequence::empty(),
            };
            base_ctx.bind_var(name.clone(), val.clone());
            globals.push((name.clone(), val));
        }

        let mode = match &opts.initial_mode {
            Some(m) => ModeName::Named(m.clone()),
            None => ModeName::Default,
        };
        let root_item = base_ctx.context_item().cloned().unwrap();
        let mut engine = Engine { sheet: self, source, globals };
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
        let parent = self.current();
        if parent.is_doc {
            self.dst.set_root(el)?;
        } else {
            self.dst.append_child(parent.id, el)?;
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
        let parent = self.current();
        if parent.is_doc {
            return Err(Error::new(
                ErrorCode::Xtde0410,
                "cannot add attribute to document node",
            ));
        }
        if parent.has_child {
            return Err(Error::new(
                ErrorCode::Xtde0410,
                "cannot add attribute after child node",
            ));
        }
        self.dst.set_attribute_value(parent.id, name.as_name(), value)?;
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

struct Engine<'s, 'd, 'g> {
    sheet: &'s Stylesheet,
    source: &'d Document<'g>,
    globals: Vec<(OwnedName, Sequence)>,
}

impl<'s, 'd, 'g> Engine<'s, 'd, 'g> {
    fn base_template_ctx(
        &self,
        item: Item,
        position: usize,
        size: usize,
        outer: &DynamicContext<'d, 'g>,
        sc: &StaticContext,
    ) -> DynamicContext<'d, 'g> {
        let mut ctx =
            outer.with_focus(item, position, size).with_static(sc.clone());
        ctx.clear_vars();
        for (k, v) in &self.globals {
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
        let mut best: Option<(&'s Template, f64, usize)> = None;
        for tmpl in &self.sheet.templates {
            let Some(pat) = &tmpl.match_pattern else {
                continue;
            };
            if !tmpl.modes.iter().any(|m| m.matches(mode)) {
                continue;
            }
            if let Some(default_prio) =
                pat.matched_priority(node, ctx, &tmpl.static_ctx)?
            {
                let eff = tmpl.priority.unwrap_or(default_prio);
                let replace = match best {
                    None => true,
                    Some((_, best_prio, best_ord)) => {
                        eff > best_prio
                            || (eff == best_prio && tmpl.order > best_ord)
                    }
                };
                if replace {
                    best = Some((tmpl, eff, tmpl.order));
                }
            }
        }
        Ok(best.map(|(t, _, _)| t))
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
            let focus = ctx.with_focus(item.clone(), pos, size);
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
                eval_var_value(self.sheet, def, &pctx, self.source)?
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
                Some(XdmNodeKind::Text) => {
                    if let Some(v) = view.exi_value(*id) {
                        builder.emit_value(v.to_owned())
                    } else {
                        builder.emit_text(&view.string_value(*id))
                    }
                }
                Some(XdmNodeKind::Attribute) => {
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
                    builder.emit_text(&template.evaluate(&ictx)?)?;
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
                        let val = avt.evaluate(&ictx)?;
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
                            Some(avt) => avt.evaluate(&ictx)?,
                            None => " ".to_string(),
                        };
                        let seq = sel.evaluate(&ictx)?;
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
                        Some(sel) => {
                            sel.evaluate(&ictx)?.into_iter().collect()
                        }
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
                    sort_items(&mut items, sorts, &local_ctx)?;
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
                    static_ctx,
                } => {
                    let _ = static_ctx;
                    let tmpl = self
                        .sheet
                        .templates
                        .iter()
                        .find(|t| {
                            t.name
                                .as_ref()
                                .is_some_and(|n| n.as_name() == name.as_name())
                        })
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
                                crate::xdm::DocId(0),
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
                    let mut items: Vec<Item> =
                        select.evaluate(&ictx)?.into_iter().collect();
                    sort_items(&mut items, sorts, &local_ctx)?;
                    let size = items.len();
                    for (idx, item) in items.into_iter().enumerate() {
                        let fctx = local_ctx.with_focus(item, idx + 1, size);
                        self.exec_body(body, &fctx, mode, builder)?;
                    }
                }
                Instruction::If { test, body, static_ctx } => {
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    if test.evaluate(&ictx)?.effective_boolean_value()? {
                        self.exec_body(body, &local_ctx, mode, builder)?;
                    }
                }
                Instruction::Choose { when, otherwise } => {
                    let mut matched = false;
                    for (test, wbody, wsc) in when {
                        let wctx = local_ctx.clone().with_static(wsc.clone());
                        if test.evaluate(&wctx)?.effective_boolean_value()? {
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
                    let val =
                        eval_var_value(self.sheet, value, &vctx, self.source)?;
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
                    let seq = select.evaluate(&ictx)?;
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
                    let raw_name = name.evaluate(&ictx)?;
                    let ns_opt = match namespace {
                        Some(vt) => Some(vt.evaluate(&ictx)?),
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
                    let raw_name = name.evaluate(&ictx)?;
                    let ns_opt = match namespace {
                        Some(vt) => Some(vt.evaluate(&ictx)?),
                        None => None,
                    };
                    let qname = build_dynamic_attr_qname(
                        &raw_name,
                        ns_opt.as_deref(),
                        static_ctx,
                    )?;
                    let val = if let Some(sel) = select {
                        join_seq(&sel.evaluate(&ictx)?, " ", &ictx)?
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
                        join_seq(&sel.evaluate(&ictx)?, " ", &ictx)?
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
                    let target = name.evaluate(&ictx)?;
                    let data = if let Some(sel) = select {
                        join_seq(&sel.evaluate(&ictx)?, " ", &ictx)?
                    } else {
                        self.eval_body_text(body, &local_ctx)?
                    };
                    builder.emit_pi(&target, &data)?;
                }
                Instruction::Sequence { select, static_ctx } => {
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    let seq = select.evaluate(&ictx)?;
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
                    eval_var_value(self.sheet, vv, &pctx, self.source)?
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

fn eval_var_value<'d, 'g>(
    sheet: &Stylesheet,
    value: &VarValue,
    ctx: &DynamicContext<'d, 'g>,
    source: &'d Document<'g>,
) -> Result<Sequence> {
    match value {
        VarValue::Select(expr) => expr.evaluate(ctx),
        VarValue::Body(body) => {
            let mut engine = Engine { sheet, source, globals: Vec::new() };
            let text = engine.eval_body_text(body, ctx)?;
            Ok(Sequence::from(Atomic::string(&text)))
        }
    }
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
            let seq = sk.select.evaluate(&sctx)?;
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
    keyed.sort_by(|(ka, _), (kb, _)| {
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
    });
    for (slot, (_, item)) in items.iter_mut().zip(keyed) {
        *slot = item;
    }
    Ok(())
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

fn build_dynamic_attr_qname(
    raw: &str,
    ns_override: Option<&str>,
    sc: &StaticContext,
) -> Result<OwnedName> {
    build_dynamic_qname(raw, ns_override, sc)
}
