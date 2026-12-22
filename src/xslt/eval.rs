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
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::cmp::Ordering;

use exi::OwnedName;
use exi::dom::{Document, NodeId};

use crate::xdm::{
    Atomic, AtomizationMode, DocId, DocSet, Item, Node, Sequence, TreeView,
    XdmArray, XdmMap, XdmNodeKind,
};
use crate::xpath::eval::equal_values;
use crate::xpath::{
    DynamicContext, Expr, HostFunctions, NameTest, QNameRef, StaticContext,
    TextResolver,
};
use crate::xslt::XSL_NS;
use crate::xslt::compile::{
    DocumentResolver, GroupSpec, Instruction, MergeSource, ModeName,
    NumberLevel, OnNoMatch, ParamDecl, SortKey, SpaceRule, Stylesheet,
    Template, VarValue,
};
use crate::xslt::pattern::Pattern;
use crate::{Error, ErrorCode, Result};

const FN_NS: &str = "http://www.w3.org/2005/xpath-functions";
const ERR_NS: &str = "http://www.w3.org/2005/xqt-errors";
const DEFAULT_MAX_DEPTH: usize = 256;
const DEFAULT_MAX_OUTPUT_NODES: usize = 1_000_000;
const DEFAULT_MAX_SEQUENCE_LEN: usize = 1_000_000;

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
#[derive(Clone, Debug)]
pub struct TransformOptions {
    pub(crate) transform_depth: usize,
    pub(crate) source_fragment: bool,
    pub(crate) selection: Option<NodeId>,
    pub(crate) initial_items: Option<Sequence>,
    pub(crate) initial_function: Option<(OwnedName, Vec<Sequence>)>,
    pub(crate) source_id: DocId,
    pub(crate) global_node: Option<NodeId>,
    pub(crate) template_params: Vec<(OwnedName, Sequence)>,
    pub(crate) tunnel_params: Vec<(OwnedName, Sequence)>,
    base_output_uri: Option<Rc<str>>,
    text: Option<TextSource>,
    params: Vec<(OwnedName, Sequence)>,
    initial_mode: Option<OwnedName>,
    initial_template: Option<OwnedName>,
    global_context: bool,
    atomization: AtomizationMode,
    max_depth: usize,
    max_output_nodes: usize,
    max_sequence_len: usize,
}

impl Default for TransformOptions {
    fn default() -> Self {
        TransformOptions {
            base_output_uri: None,
            text: None,
            params: Vec::new(),
            initial_mode: None,
            initial_template: None,
            global_context: true,
            atomization: AtomizationMode::default(),
            transform_depth: 0,
            source_fragment: false,
            selection: None,
            initial_items: None,
            initial_function: None,
            source_id: DocId(0),
            global_node: None,
            template_params: Vec::new(),
            tunnel_params: Vec::new(),
            max_depth: DEFAULT_MAX_DEPTH,
            max_output_nodes: DEFAULT_MAX_OUTPUT_NODES,
            max_sequence_len: DEFAULT_MAX_SEQUENCE_LEN,
        }
    }
}

/// The resolver for `fn:unparsed-text` and `fn:json-doc`.
#[derive(Clone)]
struct TextSource(Rc<dyn TextResolver>);

impl core::fmt::Debug for TextSource {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("TextResolver")
    }
}

impl TransformOptions {
    /// Sets the resolver for `fn:unparsed-text` and `fn:json-doc`.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xpath::TextResolver;
    /// use exege::xslt::{Stylesheet, TransformOptions};
    /// use std::rc::Rc;
    ///
    /// struct Fixed;
    /// impl TextResolver for Fixed {
    ///     fn text(&self, _: &str, _: Option<&str>) -> exege::Result<String> {
    ///         Ok(r#"{"n": 3}"#.into())
    ///     }
    /// }
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    ///   <xsl:template match="/"><n><xsl:value-of select="json-doc('n.json')?n"/></n></xsl:template>
    /// </xsl:stylesheet>"#;
    /// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
    /// let opts = TransformOptions::new().with_text_resolver(Rc::new(Fixed));
    /// let src = Document::parse_xml(&strings, b"<r/>")?;
    /// let out = sheet.transform_with(&src, &opts)?;
    /// assert_eq!(out.to_xml()?, "<n>3</n>");
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn with_text_resolver(
        mut self,
        resolver: Rc<dyn TextResolver>,
    ) -> Self {
        self.text = Some(TextSource(resolver));
        self
    }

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

    /// Sets the base URI for principal and secondary output.
    /// The transformation still returns all results in memory.
    ///
    /// ```
    /// use exege::xslt::TransformOptions;
    /// let opts = TransformOptions::new()
    ///     .with_base_output_uri("file:///tmp/main.xml");
    /// ```
    pub fn with_base_output_uri(mut self, uri: &str) -> Self {
        self.base_output_uri = Some(Rc::from(uri));
        self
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

    /// Starts execution at a named template (XSLT §2.3).
    ///
    /// ```
    /// use exege::xslt::TransformOptions;
    /// let opts = TransformOptions::new()
    ///     .with_initial_template(exi::OwnedName::new("", "main"));
    /// ```
    pub fn with_initial_template(mut self, name: OwnedName) -> Self {
        self.initial_template = Some(name);
        self
    }

    /// Leaves the global context item absent. The source still
    /// supplies the string pool and the initial match selection.
    ///
    /// ```
    /// use exege::xslt::TransformOptions;
    /// let opts = TransformOptions::new().without_global_context();
    /// ```
    pub fn without_global_context(mut self) -> Self {
        self.global_context = false;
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

    /// Sets the maximum template and `xsl:function` recursion depth.
    ///
    /// ```
    /// use exege::xslt::TransformOptions;
    /// let opts = TransformOptions::new().with_max_depth(32);
    /// assert_eq!(opts.max_depth(), 32);
    /// ```
    pub fn with_max_depth(mut self, max_depth: usize) -> Self {
        self.max_depth = max_depth;
        self
    }

    /// Sets the maximum number of output nodes created during a
    /// transformation.
    ///
    /// ```
    /// use exege::xslt::TransformOptions;
    /// let opts = TransformOptions::new().with_max_output_nodes(500);
    /// assert_eq!(opts.max_output_nodes(), 500);
    /// ```
    pub fn with_max_output_nodes(mut self, max_output_nodes: usize) -> Self {
        self.max_output_nodes = max_output_nodes;
        self
    }

    /// Sets the maximum sequence length allowed for XPath ranges.
    ///
    /// ```
    /// use exege::xslt::TransformOptions;
    /// let opts = TransformOptions::new().with_max_sequence_len(1000);
    /// assert_eq!(opts.max_sequence_len(), 1000);
    /// ```
    pub fn with_max_sequence_len(mut self, max_sequence_len: usize) -> Self {
        self.max_sequence_len = max_sequence_len;
        self
    }

    /// Returns the maximum template/`xsl:function` recursion depth.
    ///
    /// ```
    /// use exege::xslt::TransformOptions;
    /// assert_eq!(TransformOptions::new().max_depth(), 256);
    /// ```
    pub fn max_depth(&self) -> usize {
        self.max_depth
    }

    /// Returns the maximum number of output nodes allowed.
    ///
    /// ```
    /// use exege::xslt::TransformOptions;
    /// assert_eq!(TransformOptions::new().max_output_nodes(), 1_000_000);
    /// ```
    pub fn max_output_nodes(&self) -> usize {
        self.max_output_nodes
    }

    /// Returns the maximum XPath sequence length allowed.
    ///
    /// ```
    /// use exege::xslt::TransformOptions;
    /// assert_eq!(TransformOptions::new().max_sequence_len(), 1_000_000);
    /// ```
    pub fn max_sequence_len(&self) -> usize {
        self.max_sequence_len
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

/// Primary and secondary (`xsl:result-document`) outputs from
/// [`Stylesheet::transform_full`].
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xslt::{Stylesheet, TransformOptions};
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
///   <xsl:template match="/">
///     <main/>
///     <xsl:result-document href="extra.xml"><extra/></xsl:result-document>
///   </xsl:template>
/// </xsl:stylesheet>"#;
/// let src = Document::parse_xml(&strings, br#"<r/>"#)?;
/// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
/// let out = sheet.transform_full(&src, &TransformOptions::new())?;
/// assert_eq!(out.primary.to_xml()?, "<main/>");
/// assert_eq!(out.secondary.len(), 1);
/// assert_eq!(out.secondary[0].0.as_ref(), "extra.xml");
/// assert_eq!(out.secondary[0].1.to_xml()?, "<extra/>");
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
pub struct TransformOutput<'g, P = Document<'g>> {
    pub primary: P,
    pub secondary: Vec<(Box<str>, Document<'g>)>,
}

pub(crate) enum Output<'g> {
    Document(Document<'g>),
    Raw(Sequence),
}

pub(crate) struct Outputs<'g> {
    pub primary: Output<'g>,
    pub secondary: Vec<(Box<str>, Output<'g>)>,
}

impl<'g> Outputs<'g> {
    fn documents(self) -> TransformOutput<'g> {
        let document = |value| match value {
            Output::Document(doc) => doc,
            Output::Raw(_) => unreachable!("document delivery requested"),
        };
        TransformOutput {
            primary: document(self.primary),
            secondary: self
                .secondary
                .into_iter()
                .map(|(uri, out)| (uri, document(out)))
                .collect(),
        }
    }
}

impl Stylesheet {
    fn named_template(&self, name: &OwnedName) -> Result<&Template> {
        let q = name.as_name();
        self.templates
            .iter()
            .filter(|t| {
                t.name
                    .as_ref()
                    .is_some_and(|n| n.as_name().is(q.uri(), q.local_name()))
            })
            .max_by_key(|t| (t.precedence, t.order))
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::Xtde0040,
                    format!("template '{}' not found", q.local_name()),
                )
            })
    }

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
        Ok(self.transform_full(source, opts)?.primary)
    }

    /// Transforms `source` with explicit [`TransformOptions`],
    /// returning both the primary result document and any secondary
    /// `xsl:result-document` outputs.
    pub fn transform_full<'g>(
        &self,
        source: &Document<'g>,
        opts: &TransformOptions,
    ) -> Result<TransformOutput<'g>> {
        self.run_transform(source, opts, None, false, None)
            .map(Outputs::documents)
    }

    /// Transforms `source` with explicit [`TransformOptions`] and a
    /// capability-based [`DocumentResolver`] for `fn:doc()` and
    /// `fn:doc-available()`.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::{MemoryDocResolver, Stylesheet, TransformOptions};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let lookup = Document::parse_xml(&strings, br#"<info>hello</info>"#)?;
    /// let mut docs = MemoryDocResolver::new();
    /// docs.add("info.xml", &lookup);
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    ///   <xsl:template match="/"><out><xsl:value-of select="doc('info.xml')/info"/></out></xsl:template>
    /// </xsl:stylesheet>"#;
    /// let src = Document::parse_xml(&strings, br#"<r/>"#)?;
    /// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
    /// let out = sheet.transform_with_docs(&src, &TransformOptions::new(), &docs)?;
    /// assert_eq!(out.primary.to_xml()?, "<out>hello</out>");
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn transform_with_docs<'g>(
        &self,
        source: &Document<'g>,
        opts: &TransformOptions,
        resolver: &dyn DocumentResolver<'g>,
    ) -> Result<TransformOutput<'g>> {
        self.run_transform(source, opts, Some(resolver), false, None)
            .map(Outputs::documents)
    }

    /// Builds the primary result as an XDM document, allowing text
    /// and multiple elements at the top level. The returned XPath
    /// context is focused on that document. Secondary results still
    /// use the single-root EXI DOM.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::{Stylesheet, TransformOptions};
    /// use exege::xpath::parse;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xsl = br#"<xsl:stylesheet version="4.0"
    ///   xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    ///   <xsl:template match="/">hello<a/><b/></xsl:template>
    /// </xsl:stylesheet>"#;
    /// let style = Document::parse_xml(&strings, xsl)?;
    /// let sheet = Stylesheet::compile(&style)?;
    /// let src = Document::parse_xml(&strings, b"<r/>")?;
    /// let out = sheet.transform_fragment(
    ///     &src, &TransformOptions::new(), None,
    /// )?;
    /// let test = parse("count(/*) = 2 and /text() = 'hello'")?;
    /// assert!(test.evaluate(&out.primary)?.effective_boolean_value()?);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn transform_fragment<'g>(
        &self,
        source: &Document<'g>,
        opts: &TransformOptions,
        resolver: Option<&dyn DocumentResolver<'g>>,
    ) -> Result<TransformOutput<'g, DynamicContext<'g, 'g>>> {
        let out = self
            .run_transform(source, opts, resolver, true, None)?
            .documents();
        let docs = DocSet::new();
        let root = out.primary.document_node();
        let id = docs.add_fragment(out.primary);
        let item = Item::Node(Node::dom(id, root));
        let primary = DynamicContext::new(docs)
            .with_current_item(item.clone())
            .with_context_item(item);
        Ok(TransformOutput { primary, secondary: out.secondary })
    }

    pub(crate) fn run_transform<'g>(
        &self,
        source: &Document<'g>,
        opts: &TransformOptions,
        doc_resolver: Option<&dyn DocumentResolver<'g>>,
        fragment: bool,
        raw: Option<&DocSet<'_, 'g>>,
    ) -> Result<Outputs<'g>> {
        let stripped;
        let effective_source = if self.space_rules.iter().any(|r| r.strip) {
            if raw.is_some()
                || opts.selection.is_some()
                || opts.global_node.is_some()
            {
                return Err(Error::new(
                    ErrorCode::Foxt0001,
                    "subtree selection with whitespace stripping",
                ));
            }
            stripped = strip_document(source, &self.space_rules)?;
            &stripped
        } else {
            source
        };

        let mut dst = Document::new(effective_source.strings());
        let doc_node = if fragment || raw.is_some() {
            fragment_root(&mut dst)?
        } else {
            dst.document_node()
        };
        let mut builder = ResultBuilder {
            dst: &mut dst,
            stack: vec![Frame {
                id: doc_node,
                is_doc: raw.is_none(),
                last_atomic: false,
                has_child: false,
            }],
            simple_content: false,
            sequence_root: raw.is_some(),
            raw: raw.is_some().then(RawSequence::default),
            node_count: 0,
            max_nodes: opts.max_output_nodes,
        };

        let source_id = if raw.is_some() { opts.source_id } else { DocId(0) };
        let mut base_ctx = if let Some(docs) = raw {
            let mut ctx = DynamicContext::new(docs.clone());
            if opts.global_context {
                let root = Item::from(Node::dom(
                    source_id,
                    effective_source.document_node(),
                ));
                ctx = ctx
                    .with_context_item(root.clone())
                    .with_current_item(root);
            }
            ctx
        } else if opts.global_context {
            DynamicContext::from_doc(effective_source)
        } else {
            let mut docs = DocSet::new();
            docs.add(effective_source);
            DynamicContext::new(docs)
        }
        .with_atomization(opts.atomization)
        .with_max_call_depth(opts.max_depth)
        .with_max_sequence_len(opts.max_sequence_len);
        if let Some(node) = opts.global_node {
            let item = Item::from(Node::dom(source_id, node));
            base_ctx = base_ctx
                .with_context_item(item.clone())
                .with_current_item(item);
        }
        if opts.source_fragment && raw.is_none() {
            base_ctx.docs_mut().mark_fragment(DocId(0));
        }
        base_ctx.transform_depth = opts.transform_depth;
        if let Some(TextSource(text)) = &opts.text {
            base_ctx = base_ctx.with_text_resolver(text.clone());
        }
        let mut ext_docs: Vec<(Box<str>, DocId)> = Vec::new();
        if let Some(res) = doc_resolver {
            for (uri, doc) in res.preloaded() {
                let id = base_ctx.docs_mut().add(doc);
                ext_docs.push((uri.into(), id));
            }
        }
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
        let cache = TransformCache::default();
        for g in winning_globals {
            if g.is_param {
                let supplied = opts
                    .params
                    .iter()
                    .find(|(k, _)| k.as_name() == g.name.as_name());
                if let Some((_, supplied)) = supplied {
                    let value = convert_declared(
                        supplied.clone(),
                        g.declared_type.as_ref(),
                        &base_ctx.clone().with_static(g.static_ctx.clone()),
                        ErrorCode::Xtte0590,
                    )?;
                    base_ctx.bind_var(g.name.clone(), value.clone());
                    globals.push((g.name.clone(), value));
                    continue;
                }
            }
            let tmp_host = XsltHost {
                sheet: self,
                source: effective_source,
                globals: &globals,
                cache: &cache,
                output_base: opts.base_output_uri.as_deref(),
                ext_docs: &ext_docs,
                atomization: opts.atomization,
                max_depth: opts.max_depth,
                max_output_nodes: opts.max_output_nodes,
                max_sequence_len: opts.max_sequence_len,
            };
            let val = match &g.default {
                Some(vv) => {
                    let mut gctx =
                        base_ctx.clone().with_static(g.static_ctx.clone());
                    let v = eval_var_value(
                        self,
                        vv,
                        &mut gctx,
                        effective_source,
                        &tmp_host,
                    )?;
                    // Carry any owned temporary docs created for this
                    // global.
                    base_ctx = gctx;
                    v
                }
                None => Sequence::empty(),
            };
            let val = convert_declared(
                val,
                g.declared_type.as_ref(),
                &base_ctx.clone().with_static(g.static_ctx.clone()),
                ErrorCode::Xtte0600,
            )?;
            base_ctx.bind_var(g.name.clone(), val.clone());
            globals.push((g.name.clone(), val));
        }

        let host = XsltHost {
            sheet: self,
            source: effective_source,
            globals: &globals,
            cache: &cache,
            output_base: opts.base_output_uri.as_deref(),
            ext_docs: &ext_docs,
            atomization: opts.atomization,
            max_depth: opts.max_depth,
            max_output_nodes: opts.max_output_nodes,
            max_sequence_len: opts.max_sequence_len,
        };
        let mode = match &opts.initial_mode {
            Some(m) => ModeName::Named(m.clone()),
            None => self.default_mode.clone(),
        };

        base_ctx.output_uri = Some(opts.base_output_uri.clone());
        let mut engine = Engine {
            sheet: self,
            source: effective_source,
            host: &host,
            active_templates: Vec::new(),
            depth: 0,
            secondary: Vec::new(),
            raw_secondary: raw.is_some(),
            iteration: None,
        };
        if let Some((name, args)) = &opts.initial_function {
            let func = self
                .functions
                .iter()
                .filter(|f| {
                    f.name.as_name() == name.as_name()
                        && f.arities().contains(&args.len())
                })
                .max_by_key(|f| (f.precedence, f.order))
                .filter(|f| f.exposed)
                .ok_or_else(|| {
                    Error::new(
                        ErrorCode::Foxt0002,
                        "initial function must exist and be public",
                    )
                })?;
            let seq = host.eval_user_function(func, args, &base_ctx)?;
            engine.emit_items(&seq, &base_ctx, &mode, &[], &mut builder)?;
        } else if let Some(name) = &opts.initial_template {
            let tmpl = self.named_template(name)?;
            engine.run_template(
                tmpl,
                None,
                &mode,
                base_ctx.context_item().cloned(),
                1,
                1,
                &opts.template_params,
                &opts.tunnel_params,
                &base_ctx,
                &mut builder,
            )?;
        } else {
            let root_item = Item::from(Node::dom(
                source_id,
                opts.selection
                    .unwrap_or_else(|| effective_source.document_node()),
            ));
            let items: Vec<_> = match &opts.initial_items {
                Some(items) => {
                    if items.len() > opts.max_sequence_len {
                        return Err(Error::new(
                            ErrorCode::LimitExceeded,
                            "initial selection too large",
                        ));
                    }
                    items.iter().cloned().collect()
                }
                None => vec![root_item],
            };
            engine.apply_templates(
                &items,
                &mode,
                &opts.template_params,
                &opts.tunnel_params,
                &base_ctx,
                &mut builder,
            )?;
        }
        let primary = match builder.raw.take() {
            Some(parts) => Output::Raw(parts.finish(
                dst,
                base_ctx.docs(),
                opts.max_sequence_len,
            )?),
            None => Output::Document(dst),
        };
        Ok(Outputs { primary, secondary: engine.secondary })
    }
}

type KeyEntry = (Atomic, Node);

// These types share string equality in Atomic::same_key. Keep the
// other keys together for type-specific comparisons and promotion.
fn key_text(value: &Atomic) -> Option<&str> {
    match value {
        Atomic::String(s)
        | Atomic::DerivedString(s, _)
        | Atomic::UntypedAtomic(s)
        | Atomic::AnyUri(s) => Some(s),
        _ => None,
    }
}

struct KeyIndex {
    name: OwnedName,
    doc: DocId,
    // None while the key is being constructed, to catch cycles.
    entries: Option<Rc<[KeyEntry]>>,
}

#[derive(Default)]
struct TransformCache {
    keys: RefCell<Vec<KeyIndex>>,
    stripped: RefCell<Vec<(DocId, DocId)>>,
}

struct XsltHost<'s, 'd, 'g> {
    output_base: Option<&'s str>,
    sheet: &'s Stylesheet,
    source: &'d Document<'g>,
    globals: &'s [(OwnedName, Sequence)],
    cache: &'s TransformCache,
    ext_docs: &'s [(Box<str>, DocId)],
    atomization: AtomizationMode,
    max_depth: usize,
    max_output_nodes: usize,
    max_sequence_len: usize,
}

/// The `xsl:` system properties (XSLT 4.0 §20.4.1) and their values.
pub(crate) const SYSTEM_PROPERTIES: &[(&str, &str)] = &[
    ("version", "4.0"),
    ("vendor", "exege"),
    ("vendor-url", "https://github.com/arcriley/exege"),
    ("product-name", "exege"),
    ("product-version", env!("CARGO_PKG_VERSION")),
    ("is-schema-aware", "no"),
    ("supports-serialization", "yes"),
    ("supports-backwards-compatibility", "no"),
    ("supports-namespace-axis", "yes"),
    ("supports-streaming", "no"),
    ("supports-dynamic-evaluation", "no"),
    ("supports-higher-order-functions", "yes"),
    ("xpath-version", "4.0"),
    ("xsd-version", "1.1"),
];

/// `fn:system-property`: the value of an `xsl:` property, or the empty
/// string for any other name. A name that is not a QName, or whose
/// prefix is not bound, raises XTDE1390.
fn system_property(
    arg: &Sequence,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    let bad =
        || Error::new(ErrorCode::Xtde1390, "invalid system property name");
    let raw = match arg.first().filter(|_| arg.len() == 1) {
        Some(item) => ctx.item_string(item)?,
        None => return Err(bad()),
    };
    let raw = raw.trim();
    let (uri, local) = if let Some(rest) = raw.strip_prefix("Q{") {
        rest.split_once('}').ok_or_else(bad)?
    } else if let Some((prefix, local)) = raw.split_once(':') {
        let uri =
            ctx.static_context().namespace_uri(prefix).ok_or_else(bad)?;
        (uri, local)
    } else {
        ("", raw)
    };
    let name_char =
        |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.');
    if local.is_empty()
        || local.starts_with(|c: char| c.is_ascii_digit() || c == '-')
        || !local.chars().all(name_char)
    {
        return Err(bad());
    }
    let value = SYSTEM_PROPERTIES
        .iter()
        .find(|(l, _)| uri == XSL_NS && *l == local)
        .map_or("", |(_, v)| v);
    Ok(Sequence::from(Atomic::string(value)))
}

impl<'g> HostFunctions<'g> for XsltHost<'_, '_, 'g> {
    fn call(
        &self,
        name: &OwnedName,
        args: &[Sequence],
        ctx: &DynamicContext<'_, 'g>,
    ) -> Option<Result<Sequence>> {
        if name.as_name().uri() == FN_NS {
            match (name.as_name().local_name(), args.len()) {
                ("current-output-uri", 0) => {
                    let value = ctx
                        .output_uri
                        .as_ref()
                        .and_then(|v| v.as_deref())
                        .map(|s| Sequence::from(Atomic::any_uri(s)))
                        .unwrap_or_else(Sequence::empty);
                    return Some(Ok(value));
                }
                // Without streaming, a copy is the node itself.
                ("copy-of" | "snapshot", 1) => {
                    return Some(Ok(args[0].clone()));
                }
                ("copy-of" | "snapshot", 0) => {
                    return Some(
                        ctx.context_item()
                            .cloned()
                            .map(Sequence::one)
                            .ok_or_else(|| {
                                Error::new(
                                    ErrorCode::Xpdy0002,
                                    "context item is absent",
                                )
                            }),
                    );
                }
                // exi keeps no unparsed entities.
                (
                    "unparsed-entity-uri" | "unparsed-entity-public-id",
                    1 | 2,
                ) => {
                    return Some(Ok(Sequence::from(Atomic::string(""))));
                }
                _ => {}
            }
        }
        if name.as_name().is(FN_NS, "current-merge-group") && args.len() <= 1 {
            return Some(current_merge_group(args, ctx, self));
        }
        if (name.as_name().is(FN_NS, "accumulator-before")
            || name.as_name().is(FN_NS, "accumulator-after"))
            && args.len() == 1
        {
            let after = name.as_name().local_name() == "accumulator-after";
            return Some(accumulator_value(&args[0], after, ctx, self));
        }
        if name.as_name().is(FN_NS, "current-merge-key") && args.is_empty() {
            return Some(merge_var("key", ctx, self).ok_or_else(|| {
                Error::new(
                    ErrorCode::Xtde3510,
                    "current-merge-key() outside xsl:merge-action",
                )
            }));
        }
        if let Some(res) = static_call(name, args, ctx, &self.sheet.functions)
        {
            return Some(res);
        }
        if name.as_name().is(FN_NS, "key") && matches!(args.len(), 2 | 3) {
            return Some(self.eval_key(args, ctx));
        }
        let document = name.as_name().is(FN_NS, "document");
        if document && matches!(args.len(), 1 | 2)
            || name.as_name().is(FN_NS, "doc") && args.len() == 2
        {
            return Some(self.documents(args, ctx, document));
        }
        // `fn:doc` and `fn:doc-available` for the documents given with
        // the transformation. Others are left to the built-in `fn:doc`.
        if (name.as_name().is(FN_NS, "doc")
            || name.as_name().is(FN_NS, "doc-available"))
            && args.len() == 1
        {
            let uri = args[0].first().map(|item| ctx.item_string(item));
            let found = match &uri {
                Some(Ok(uri)) => {
                    self.ext_docs.iter().find(|(k, _)| k.as_ref() == uri)
                }
                _ => None,
            };
            let (_, doc_id) = found?;
            if name.as_name().local_name() == "doc-available" {
                return Some(Ok(Sequence::from(Atomic::boolean(true))));
            }
            return Some(ctx.view(*doc_id).map(|view| {
                Sequence::one(Item::Node(Node::dom(
                    *doc_id,
                    view.document_node(),
                )))
            }));
        }
        // User-defined `xsl:function` matching `(name, arity)`,
        // picking the highest `(precedence, order)`.
        let func = self
            .sheet
            .functions
            .iter()
            .filter(|f| {
                f.name.as_name() == name.as_name()
                    && f.arities().contains(&args.len())
            })
            .max_by_key(|f| (f.precedence, f.order))?;
        Some(self.eval_user_function(func, args, ctx))
    }
}

impl<'s, 'd, 'g> XsltHost<'s, 'd, 'g> {
    fn documents(
        &self,
        args: &[Sequence],
        ctx: &DynamicContext<'_, 'g>,
        document: bool,
    ) -> Result<Sequence> {
        let invalid =
            || Error::new(ErrorCode::Xpty0004, "invalid document arguments");
        if !document && args[0].len() > 1 {
            return Err(invalid());
        }
        let mut base = None;
        let mut strip = false;
        let mut stable = true;
        if let Some(options) = args.get(1) {
            if options.len() > 1 {
                return Err(invalid());
            }
            match options.first() {
                None => (),
                Some(Item::Node(node)) if document => {
                    base = node_base(node, ctx)?;
                }
                Some(Item::Map(map)) => {
                    for (k, v) in map.entries() {
                        let option = k.to_xpath_string();
                        let value = v
                            .first()
                            .filter(|_| v.len() == 1)
                            .ok_or_else(invalid)?;
                        match option.as_str() {
                            "base-uri" => base = Some(ctx.item_string(value)?),
                            "strip-space" => {
                                strip = match ctx.item_string(value)?.as_str()
                                {
                                    "all" => true,
                                    "none" => false,
                                    _ => return Err(invalid()),
                                }
                            }
                            "stable" => match value.as_atomic() {
                                Some(Atomic::Boolean(b)) => stable = *b,
                                _ => return Err(invalid()),
                            },
                            "dtd-validation" | "xinclude"
                                if value.as_atomic()
                                    != Some(&Atomic::Boolean(false)) =>
                            {
                                return Err(Error::new(
                                    ErrorCode::Fodc0002,
                                    "external XML processing unavailable",
                                ));
                            }
                            "xsd-validation"
                                if ctx.item_string(value)? != "skip" =>
                            {
                                return Err(Error::new(
                                    ErrorCode::Fodc0002,
                                    "schema validation unavailable",
                                ));
                            }
                            _ => (),
                        }
                    }
                }
                _ => return Err(invalid()),
            }
        }
        let mut result = Sequence::empty();
        let mut seen = Vec::new();
        for item in args[0].iter() {
            let raw = ctx.item_string(item)?;
            let node_uri = match item {
                Item::Node(n) if document && base.is_none() => {
                    node_base(n, ctx)?
                }
                _ => None,
            };
            let origin = base
                .as_deref()
                .or(node_uri.as_deref())
                .or(ctx.static_context().base_uri());
            let absolute = crate::xpath::eval::resolve_ref(&raw, origin).ok();
            let lookup = |uri: &str| {
                self.ext_docs
                    .iter()
                    .find(|(k, _)| k.as_ref() == uri)
                    .map(|(_, id)| *id)
            };
            let id = match absolute
                .as_deref()
                .and_then(lookup)
                .or_else(|| lookup(&raw))
            {
                Some(id) => id,
                None => {
                    doc_node(absolute.as_deref().unwrap_or(&raw), ctx, self)?
                        .as_node()
                        .ok_or_else(invalid)?
                        .doc_id()
                }
            };
            if seen.contains(&id) {
                continue;
            }
            seen.push(id);
            let id = if strip || !stable {
                self.document_copy(id, strip, stable, ctx)?
            } else {
                id
            };
            result.push(Item::Node(Node::dom(
                id,
                ctx.view(id)?.document_node(),
            )));
        }
        Ok(result)
    }

    fn document_copy(
        &self,
        id: DocId,
        strip: bool,
        stable: bool,
        ctx: &DynamicContext<'_, 'g>,
    ) -> Result<DocId> {
        if stable {
            if let Some((_, copy)) =
                self.cache.stripped.borrow().iter().find(|(d, _)| *d == id)
            {
                return Ok(*copy);
            }
        }
        let rule = SpaceRule {
            test: NameTest::Wildcard,
            strip,
            precedence: 0,
            order: 0,
            static_ctx: StaticContext::new(),
        };
        let copy = strip_document(ctx.view(id)?.document(), &[rule])?;
        let copy_id = ctx.docs().add_created(copy);
        if stable {
            self.cache.stripped.borrow_mut().push((id, copy_id));
        }
        Ok(copy_id)
    }

    fn eval_key(
        &self,
        args: &[Sequence],
        ctx: &DynamicContext<'_, 'g>,
    ) -> Result<Sequence> {
        let invalid = || {
            Error::new(
                ErrorCode::Xtde1270,
                "key requires a node rooted at a document",
            )
        };
        let raw = ctx.item_string(
            args[0].first().filter(|_| args[0].len() == 1).ok_or_else(
                || Error::new(ErrorCode::Xpty0004, "expected key name"),
            )?,
        )?;
        let qn =
            parse_qname_in_sc(&raw, ctx.static_context()).map_err(|_| {
                Error::new(ErrorCode::Xtde1260, "invalid key name")
            })?;
        if !self.sheet.keys.iter().any(|k| k.name.as_name() == qn.as_name()) {
            return Err(Error::new(
                ErrorCode::Xtde1260,
                format!("unknown key {raw}"),
            ));
        }
        let item = match args.get(2) {
            Some(s) => s.first().filter(|_| s.len() == 1),
            None => ctx.context_item(),
        };
        let node = item.and_then(Item::as_node).ok_or_else(invalid)?;
        let doc = node.doc_id();
        let view = ctx.view(doc)?;
        let anchor = match node {
            Node::Dom { id, .. } => *id,
            Node::Namespace(ns) => ns.parent(),
        };
        let root = view.document_node();
        if anchor != root && !view.ancestor_iter(anchor).any(|n| n == root) {
            return Err(invalid());
        }
        let mut values =
            ctx.docs().atomize_sequence(&args[1], self.atomization)?;
        let entries = self.key_entries(qn, doc, ctx)?;
        let mut nodes = Vec::new();
        let mut add = |n: &Node| {
            if args.len() == 3 && anchor != root && n != node {
                let Some((_, id)) = n.as_dom() else { return };
                if !view.ancestor_iter(id).any(|p| p == anchor) {
                    return;
                }
            }
            nodes.push(n.clone());
        };
        // Probe each distinct string once, even for repeated arguments.
        values.sort_unstable_by(|a, b| key_text(a).cmp(&key_text(b)));
        let mut previous = None;
        for text in values.iter().filter_map(key_text) {
            if previous == Some(text) {
                continue;
            }
            previous = Some(text);
            let start =
                entries.partition_point(|(k, _)| key_text(k) < Some(text));
            for (k, n) in &entries[start..] {
                if key_text(k) != Some(text) {
                    break;
                }
                add(n);
            }
        }
        let typed = values.partition_point(|v| key_text(v).is_none());
        if typed > 0 {
            for (k, n) in
                entries.iter().take_while(|(k, _)| key_text(k).is_none())
            {
                // XSLT keys distinguish absent and explicit timezones.
                if values[..typed].iter().any(|v| match k {
                    Atomic::DateTime(_) => k.same_key(v),
                    _ => crate::xpath::eval::value_matches(k, v),
                }) {
                    add(n);
                }
            }
        }
        nodes.sort_by(|a, b| view.compare_nodes(a, b));
        nodes.dedup();
        Ok(nodes.into_iter().map(Item::Node).collect())
    }

    fn key_entries(
        &self,
        name: OwnedName,
        doc: DocId,
        ctx: &DynamicContext<'_, 'g>,
    ) -> Result<Rc<[KeyEntry]>> {
        let keys = &self.cache.keys;
        if let Some(index) = keys
            .borrow()
            .iter()
            .find(|i| i.doc == doc && i.name.as_name() == name.as_name())
        {
            return index.entries.clone().ok_or_else(|| {
                Error::new(ErrorCode::Xtde0640, "circular key dependency")
            });
        }
        let slot = keys.borrow().len();
        keys.borrow_mut().push(KeyIndex {
            name: name.clone(),
            doc,
            entries: None,
        });
        let result = self.build_key(&name, doc, ctx);
        match result {
            Ok(entries) => {
                keys.borrow_mut()[slot].entries = Some(entries.clone());
                Ok(entries)
            }
            Err(e) => {
                keys.borrow_mut().remove(slot);
                Err(e)
            }
        }
    }

    fn build_key(
        &self,
        name: &OwnedName,
        doc: DocId,
        ctx: &DynamicContext<'_, 'g>,
    ) -> Result<Rc<[KeyEntry]>> {
        let view = ctx.view(doc)?;
        let mut all = vec![Node::dom(doc, view.document_node())];
        collect_key_nodes(view.document_node(), &view, &mut all);
        let mut entries = Vec::new();
        let mut base = ctx.clone();
        base.output_uri = None;
        base.clear_vars();
        for (k, v) in self.globals {
            base.bind_var(k.clone(), v.clone());
        }
        for key in self
            .sheet
            .keys
            .iter()
            .filter(|k| k.name.as_name() == name.as_name())
        {
            for node in &all {
                if key
                    .match_pattern
                    .matched_priority_with_host(
                        node,
                        &base,
                        &key.static_ctx,
                        self,
                    )?
                    .is_none()
                {
                    continue;
                }
                let mut focus = base
                    .with_focus(node.clone().into(), 1, 1)
                    .with_current_item(node.clone().into())
                    .with_static(key.static_ctx.clone());
                let seq = eval_var_value(
                    self.sheet,
                    &key.use_expr,
                    &mut focus,
                    self.source,
                    self,
                )?;
                for atom in
                    ctx.docs().atomize_sequence(&seq, self.atomization)?
                {
                    entries.push((atom, node.clone()));
                }
            }
        }
        entries.sort_by(|(a, _), (b, _)| key_text(a).cmp(&key_text(b)));
        Ok(entries.into())
    }

    fn eval_user_function(
        &self,
        func: &crate::xslt::compile::FunctionDecl,
        args: &[Sequence],
        caller: &DynamicContext<'_, 'g>,
    ) -> Result<Sequence> {
        let next_depth = caller.call_depth().saturating_add(1);
        if next_depth > self.max_depth {
            return Err(Error::new(
                ErrorCode::LimitExceeded,
                format!("maximum recursion depth {} exceeded", self.max_depth),
            ));
        }
        let mut fctx = DynamicContext::new(caller.docs().clone())
            .with_atomization(self.atomization)
            .with_static(func.static_ctx.clone())
            .with_max_call_depth(self.max_depth)
            .with_max_sequence_len(self.max_sequence_len)
            .with_call_depth(next_depth);
        fctx.transform_depth = caller.transform_depth;
        if let Some(text) = caller.text_resolver() {
            fctx = fctx.with_text_resolver(text);
        }
        for (k, v) in self.globals {
            fctx.bind_var(k.clone(), v.clone());
        }
        for (i, param) in func.params.iter().enumerate() {
            let val = if let Some(arg) = args.get(i) {
                arg.clone()
            } else {
                // Defaults see the caller's focus and globals, without
                // the caller's locals or earlier function arguments.
                let mut defaults = caller
                    .clone()
                    .with_static(param.static_ctx.clone())
                    .with_call_depth(next_depth);
                defaults.clear_vars();
                for (name, value) in self.globals {
                    defaults.bind_var(name.clone(), value.clone());
                }
                let init = param.default.as_ref().ok_or_else(|| {
                    Error::new(
                        ErrorCode::Xpst0017,
                        "missing function argument",
                    )
                })?;
                eval_var_value(
                    self.sheet,
                    init,
                    &mut defaults,
                    self.source,
                    self,
                )?
            };
            let code = if matches!(
                param.declared_type,
                Some(crate::xpath::SequenceType::Items {
                    item: crate::xpath::ItemType::Function { .. },
                    ..
                })
            ) {
                ErrorCode::Xpty0004
            } else if i < args.len() {
                ErrorCode::Xtte0790
            } else {
                ErrorCode::Xtte0600
            };
            let val = convert_declared(
                val,
                param.declared_type.as_ref(),
                &fctx,
                code,
            )?;
            fctx.bind_var(param.name.clone(), val);
        }
        let result = eval_seq_body(&func.body, &mut fctx, self)?;
        convert_declared(
            result,
            func.result_type.as_ref(),
            &fctx.with_static(func.static_ctx.clone()),
            ErrorCode::Xtte0780,
        )
    }
}

/// Functions the XSLT host defines, with their arities.
const XSLT_FUNCTIONS: &[(&str, &[usize])] = &[
    ("key", &[2, 3]),
    ("document", &[1, 2]),
    ("current", &[0]),
    ("current-output-uri", &[0]),
    ("current-group", &[0]),
    ("current-grouping-key", &[0]),
    ("regex-group", &[1]),
    ("regex-groups", &[0]),
    ("system-property", &[1]),
    ("available-system-properties", &[0]),
    ("function-available", &[1, 2]),
    ("copy-of", &[0, 1]),
    ("snapshot", &[0, 1]),
    ("unparsed-entity-uri", &[1, 2]),
    ("unparsed-entity-public-id", &[1, 2]),
    ("current-merge-group", &[0, 1]),
    ("current-merge-key", &[0]),
    ("accumulator-before", &[1]),
    ("accumulator-after", &[1]),
];

/// The XSLT functions that need no transformation, so that `use-when`
/// can call them while the stylesheet is compiled: `system-property`,
/// `available-system-properties`, `function-available` and
/// `element-available`. `functions` are the stylesheet's own.
pub(crate) fn static_call(
    name: &OwnedName,
    args: &[Sequence],
    ctx: &DynamicContext<'_, '_>,
    functions: &[crate::xslt::compile::FunctionDecl],
) -> Option<Result<Sequence>> {
    let name = name.as_name();
    if name.uri() != FN_NS {
        return None;
    }
    Some(match (name.local_name(), args.len()) {
        ("function-available", 1 | 2) => {
            function_available(args, ctx, functions)
        }
        ("element-available", 1) => element_available(&args[0], ctx),
        ("system-property", 1) => system_property(&args[0], ctx),
        ("available-system-properties", 0) => Ok(SYSTEM_PROPERTIES
            .iter()
            .map(|(local, _)| {
                Item::from(Atomic::qname(
                    OwnedName::new(XSL_NS, local).with_prefix("xsl"),
                ))
            })
            .collect()),
        _ => return None,
    })
}

/// `fn:element-available`: whether an XSLT instruction is supported. A
/// name that is not a QName raises XTDE1440.
fn element_available(
    arg: &Sequence,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    let bad = || Error::new(ErrorCode::Xtde1440, "invalid element name");
    let raw = match arg.first().filter(|_| arg.len() == 1) {
        Some(item) => ctx.item_string(item)?,
        None => return Err(bad()),
    };
    let raw = raw.trim();
    let (uri, local) = if let Some(rest) = raw.strip_prefix("Q{") {
        rest.split_once('}').ok_or_else(bad)?
    } else if let Some((prefix, local)) = raw.split_once(':') {
        (ctx.static_context().namespace_uri(prefix).ok_or_else(bad)?, local)
    } else {
        (ctx.static_context().default_element_namespace(), raw)
    };
    if local.is_empty() || local.contains([':', ' ']) {
        return Err(bad());
    }
    let ok = uri == XSL_NS
        && crate::xslt::compile::XSLT_INSTRUCTIONS.contains(&local);
    Ok(Sequence::from(Atomic::boolean(ok)))
}

/// `fn:function-available`: stylesheet functions, the functions of
/// XSLT and the built-in ones. A name that is not an EQName, or whose
/// prefix is not bound, raises XTDE1400.
fn function_available(
    args: &[Sequence],
    ctx: &DynamicContext<'_, '_>,
    functions: &[crate::xslt::compile::FunctionDecl],
) -> Result<Sequence> {
    let bad = || Error::new(ErrorCode::Xtde1400, "invalid function name");
    let raw = match args[0].first().filter(|_| args[0].len() == 1) {
        Some(item) => ctx.item_string(item)?,
        None => return Err(bad()),
    };
    let raw = raw.trim();
    let (uri, local) = if let Some(rest) = raw.strip_prefix("Q{") {
        rest.split_once('}').ok_or_else(bad)?
    } else if let Some((prefix, local)) = raw.split_once(':') {
        let uri =
            ctx.static_context().namespace_uri(prefix).ok_or_else(bad)?;
        (uri, local)
    } else {
        (FN_NS, raw)
    };
    let name_char =
        |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.');
    if local.is_empty()
        || local.starts_with(|c: char| c.is_ascii_digit() || c == '-')
        || !local.chars().all(name_char)
    {
        return Err(bad());
    }
    let arity = match args.get(1).and_then(|a| a.first()) {
        Some(Item::Atomic(a)) => Some(a.to_f64()? as usize),
        _ => None,
    };
    let fits = |n: usize| arity.is_none_or(|a| a == n);
    let user = functions
        .iter()
        .any(|f| f.name.as_name().is(uri, local) && f.arities().any(fits));
    let xslt = uri == FN_NS
        && XSLT_FUNCTIONS
            .iter()
            .any(|(l, ns)| *l == local && ns.iter().any(|&n| fits(n)));
    let builtin = match arity {
        Some(n) => crate::xpath::eval::function_available(uri, local, n),
        None => (0..=16)
            .any(|n| crate::xpath::eval::function_available(uri, local, n)),
    };
    Ok(Sequence::from(Atomic::boolean(user || xslt || builtin)))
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

fn node_base(
    node: &Node,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Option<String>> {
    let view = ctx.view(node.doc_id())?;
    let id = match node {
        Node::Dom { id, .. } => *id,
        Node::Namespace(ns) => ns.parent(),
    };
    Ok(crate::xpath::eval::base_uri(&view, id))
}

fn collect_key_nodes(
    id: NodeId,
    view: &TreeView<'_, '_>,
    out: &mut Vec<Node>,
) {
    let doc = view.doc_id();
    for node in core::iter::once(id).chain(view.walk(id, true)) {
        if node != id {
            out.push(Node::dom(doc, node));
        }
        out.extend(
            view.document().attributes(node).map(|a| Node::dom(doc, a)),
        );
    }
}

// TreeView hides this container while the builder still enforces
// document-level attribute and namespace constraints.
fn fragment_root(doc: &mut Document<'_>) -> Result<NodeId> {
    let root = doc.new_element("_exege_fragment")?;
    doc.set_root(root)?;
    Ok(root)
}

struct Frame {
    id: NodeId,
    is_doc: bool,
    last_atomic: bool,
    has_child: bool,
}

// A sequence constructor interleaves constructed nodes with arbitrary
// XDM items. Keep each insertion point until the tree is complete.
#[derive(Default)]
struct RawSequence(Vec<(Option<NodeId>, Sequence)>);

impl RawSequence {
    fn finish<'g>(
        self,
        mut doc: Document<'g>,
        docs: &DocSet<'_, 'g>,
        limit: usize,
    ) -> Result<Sequence> {
        let root = doc.root().unwrap();
        let nodes: Vec<_> =
            doc.attributes(root).chain(doc.children(root)).collect();
        let mut len = nodes.len();
        for (_, seq) in &self.0 {
            len = len.saturating_add(seq.len());
        }
        if len > limit {
            return Err(Error::new(
                ErrorCode::LimitExceeded,
                "result sequence too large",
            ));
        }
        for &id in &nodes {
            doc.unlink(id);
        }
        let doc_id = (!nodes.is_empty()).then(|| docs.add_created(doc));
        let mut parts = self.0.into_iter().peekable();
        let mut out = Sequence::empty();
        for anchor in core::iter::once(None).chain(nodes.into_iter().map(Some))
        {
            if let Some(id) = anchor {
                out.push(Item::from(Node::dom(doc_id.unwrap(), id)));
            }
            while parts.peek().is_some_and(|(after, _)| *after == anchor) {
                out = out.concat(parts.next().unwrap().1);
            }
        }
        Ok(out)
    }
}

struct ResultBuilder<'r, 'g> {
    dst: &'r mut Document<'g>,
    stack: Vec<Frame>,
    simple_content: bool,
    sequence_root: bool,
    raw: Option<RawSequence>,
    node_count: usize,
    max_nodes: usize,
}

impl<'r, 'g> ResultBuilder<'r, 'g> {
    fn charge_node(&mut self) -> Result<()> {
        let next = self.node_count.saturating_add(1);
        if next > self.max_nodes {
            return Err(Error::new(
                ErrorCode::LimitExceeded,
                format!("maximum output nodes {} exceeded", self.max_nodes),
            ));
        }
        self.node_count = next;
        Ok(())
    }

    fn current(&self) -> &Frame {
        self.stack.last().expect("non-empty frame stack")
    }

    fn current_mut(&mut self) -> &mut Frame {
        self.stack.last_mut().expect("non-empty frame stack")
    }

    fn open_element(&mut self, name: OwnedName) -> Result<NodeId> {
        self.charge_node()?;
        let el = self.dst.new_element(name.as_name())?;
        let parent_id = self.current().id;
        if parent_id == self.dst.document_node() {
            self.dst.set_root(el)?;
        } else {
            self.dst.append_child(parent_id, el)?;
        }
        self.current_mut().last_atomic = false;
        self.current_mut().has_child = true;
        self.stack.push(Frame {
            id: el,
            is_doc: false,
            last_atomic: false,
            has_child: false,
        });
        Ok(el)
    }

    fn close_element(&mut self) {
        if self.stack.len() > 1 {
            self.stack.pop();
        }
    }

    fn emit_text(&mut self, text: &str) -> Result<()> {
        // Empty text nodes survive in sequences until tree
        // construction.
        if text.is_empty() && !(self.sequence_root && self.stack.len() == 1) {
            // Even an empty text node breaks a run of atomic values.
            self.current_mut().last_atomic = false;
            return Ok(());
        }
        let parent_id = self.current().id;
        if parent_id == self.dst.document_node() {
            if text.bytes().all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
            {
                return Ok(());
            }
            return Err(Error::new(
                ErrorCode::Xtde0410,
                "cannot emit text directly under document node",
            ));
        }
        self.charge_node()?;
        let node = self.dst.new_text(text);
        self.dst.append_child(parent_id, node)?;
        self.current_mut().last_atomic = false;
        self.current_mut().has_child = true;
        Ok(())
    }

    fn emit_atomic(&mut self, a: &Atomic) -> Result<()> {
        if self.current().last_atomic
            && !(self.simple_content && self.stack.len() == 1)
        {
            self.emit_text(" ")?;
        }
        self.emit_text(&a.to_xpath_string())?;
        self.current_mut().last_atomic = true;
        Ok(())
    }

    fn emit_value(&mut self, value: exi::OwnedValue) -> Result<()> {
        let parent_id = self.current().id;
        if parent_id == self.dst.document_node() {
            return Err(Error::new(
                ErrorCode::Xtde0410,
                "cannot emit value directly under document node",
            ));
        }
        self.charge_node()?;
        let node = self.dst.new_value(value);
        self.dst.append_child(parent_id, node)?;
        self.current_mut().last_atomic = false;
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
                ErrorCode::Xtde0420,
                "cannot add attribute to document node",
            ));
        }
        if has_child {
            return Err(Error::new(
                ErrorCode::Xtde0410,
                "cannot add attribute after child node",
            ));
        }
        self.charge_node()?;
        self.dst.set_attribute_value(parent_id, name.as_name(), value)?;
        Ok(())
    }

    /// Declares a namespace on the open element (`xsl:namespace`).
    fn emit_namespace(
        &mut self,
        prefix: Option<&str>,
        uri: &str,
    ) -> Result<()> {
        let (el, is_doc, has_child) = {
            let p = self.current();
            (p.id, p.is_doc, p.has_child)
        };
        if is_doc || self.sequence_root && self.stack.len() == 1 {
            return Err(Error::new(
                ErrorCode::Xtde0420,
                "namespace node outside an element",
            ));
        }
        if has_child {
            return Err(Error::new(
                ErrorCode::Xtde0410,
                "namespace node after child node",
            ));
        }
        if self.dst.search_ns(el, prefix) == Some(uri) {
            return Ok(());
        }
        let (el_uri, el_prefix) = match self.dst.name(el) {
            Some(n) => (n.uri().to_string(), n.prefix().map(str::to_string)),
            None => (String::new(), None),
        };
        if el_prefix.as_deref() == prefix && el_uri != uri {
            return Err(Error::new(
                ErrorCode::Xtde0430,
                "namespace conflicts with the element's own",
            ));
        }
        if prefix.is_none() && el_uri.is_empty() {
            return Err(Error::new(
                ErrorCode::Xtde0440,
                "default namespace on an element in no namespace",
            ));
        }
        self.dst.declare_ns(el, prefix, uri).map_err(|_| {
            Error::new(
                ErrorCode::Xtde0430,
                "two namespace nodes with one prefix and different URIs",
            )
        })?;
        Ok(())
    }

    fn emit_comment(&mut self, text: &str) -> Result<()> {
        self.charge_node()?;
        let node = self.dst.new_comment(text);
        let parent = self.current().id;
        self.dst.append_child(parent, node)?;
        self.current_mut().last_atomic = false;
        self.current_mut().has_child = true;
        Ok(())
    }

    fn emit_pi(&mut self, target: &str, data: &str) -> Result<()> {
        self.charge_node()?;
        let node = self.dst.new_pi(target, data);
        let parent = self.current().id;
        self.dst.append_child(parent, node)?;
        self.current_mut().last_atomic = false;
        self.current_mut().has_child = true;
        Ok(())
    }

    fn import_subtree(
        &mut self,
        src: &Document<'_>,
        id: NodeId,
    ) -> Result<()> {
        self.charge_node()?;
        let parent_id = self.current().id;
        let copy = self.dst.import(src, id, true)?;
        if parent_id == self.dst.document_node()
            && src.kind(id) == exi::dom::NodeKind::Element
        {
            self.dst.set_root(copy)?;
        } else {
            self.dst.append_child(parent_id, copy)?;
        }
        self.current_mut().last_atomic = false;
        self.current_mut().has_child = true;
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct ActiveTemplate {
    precedence: usize,
    priority: f64,
    order: usize,
}

struct Engine<'s, 'd, 'g, 'h> {
    sheet: &'s Stylesheet,
    source: &'d Document<'g>,
    host: &'h XsltHost<'s, 'd, 'g>,
    active_templates: Vec<Option<ActiveTemplate>>,
    depth: usize,
    secondary: Vec<(Box<str>, Output<'g>)>,
    raw_secondary: bool,
    /// Set by `xsl:next-iteration` or `xsl:break`, which come last, so
    /// the bodies around them stop until `xsl:iterate` reads it.
    iteration: Option<Step>,
}

/// What ends one pass of `xsl:iterate`.
enum Step {
    Next(Vec<(OwnedName, Sequence)>),
    Break,
}

fn merge_params(
    base: &[(OwnedName, Sequence)],
    overrides: &[(OwnedName, Sequence)],
) -> Vec<(OwnedName, Sequence)> {
    let mut out = base.to_vec();
    for (name, val) in overrides {
        if let Some((_, slot)) =
            out.iter_mut().find(|(k, _)| k.as_name() == name.as_name())
        {
            *slot = val.clone();
        } else {
            out.push((name.clone(), val.clone()));
        }
    }
    out
}

impl<'s, 'd, 'g, 'h> Engine<'s, 'd, 'g, 'h> {
    fn base_template_ctx(
        &self,
        item: Option<Item>,
        position: usize,
        size: usize,
        outer: &DynamicContext<'d, 'g>,
        sc: &StaticContext,
    ) -> DynamicContext<'d, 'g> {
        let mut ctx = match item {
            Some(item) => outer
                .with_focus(item.clone(), position, size)
                .with_current_item(item),
            None => outer.clone(),
        }
        .with_static(sc.clone());
        ctx.clear_vars();
        for (k, v) in self.host.globals {
            ctx.bind_var(k.clone(), v.clone());
        }
        ctx
    }

    fn find_template_filtered(
        &self,
        item: &Item,
        mode: &ModeName,
        ctx: &DynamicContext<'d, 'g>,
        max_rank: Option<(usize, f64, usize)>,
        strictly_lower_prec: Option<usize>,
    ) -> Result<Option<(&'s Template, ActiveTemplate)>> {
        let mut ambiguous = false;
        let mut best: Option<(&'s Template, usize, f64, usize)> = None;
        for tmpl in &self.sheet.templates {
            let Some(pat) = &tmpl.match_pattern else {
                continue;
            };
            if !tmpl.modes.iter().any(|m| m.matches(mode)) {
                continue;
            }
            if strictly_lower_prec.is_some_and(|p| tmpl.precedence >= p) {
                continue;
            }
            if let Some(default_prio) =
                pat.match_item(item, ctx, &tmpl.static_ctx, self.host)?
            {
                let eff = tmpl.priority.unwrap_or(default_prio);
                if let Some((mp, mpr, mo)) = max_rank {
                    let lower = tmpl.precedence < mp
                        || (tmpl.precedence == mp
                            && (eff < mpr || (eff == mpr && tmpl.order < mo)));
                    if !lower {
                        continue;
                    }
                }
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
                if best.is_some_and(|(_, prec, prio, _)| {
                    prec == tmpl.precedence && prio == eff
                }) {
                    ambiguous = true;
                } else if replace {
                    ambiguous = false;
                }
                if replace {
                    best = Some((tmpl, tmpl.precedence, eff, tmpl.order));
                }
            }
        }
        if ambiguous
            && self
                .sheet
                .multiple_match
                .iter()
                .rev()
                .find(|(m, _)| m.matches(mode))
                .is_some_and(|(_, fail)| *fail)
        {
            return Err(Error::new(
                ErrorCode::Xtde0540,
                "ambiguous template rule",
            ));
        }
        Ok(best.map(|(t, precedence, priority, order)| {
            (t, ActiveTemplate { precedence, priority, order })
        }))
    }

    fn apply_templates(
        &mut self,
        items: &[Item],
        mode: &ModeName,
        passed_params: &[(OwnedName, Sequence)],
        tunnel_params: &[(OwnedName, Sequence)],
        ctx: &DynamicContext<'d, 'g>,
        builder: &mut ResultBuilder<'_, 'g>,
    ) -> Result<()> {
        let size = items.len();
        for (idx, item) in items.iter().enumerate() {
            let pos = idx + 1;
            let focus = ctx
                .with_focus(item.clone(), pos, size)
                .with_current_item(item.clone());
            if let Some((tmpl, active)) =
                self.find_template_filtered(item, mode, &focus, None, None)?
            {
                self.run_template(
                    tmpl,
                    Some(active),
                    mode,
                    Some(item.clone()),
                    pos,
                    size,
                    passed_params,
                    tunnel_params,
                    ctx,
                    builder,
                )?;
            } else {
                self.builtin_item(item, mode, tunnel_params, &focus, builder)?;
            }
        }
        Ok(())
    }

    fn builtin_item(
        &mut self,
        item: &Item,
        mode: &ModeName,
        tunnel_params: &[(OwnedName, Sequence)],
        ctx: &DynamicContext<'d, 'g>,
        builder: &mut ResultBuilder<'_, 'g>,
    ) -> Result<()> {
        if let Item::Node(node) = item {
            return self.run_builtin(node, mode, tunnel_params, ctx, builder);
        }
        let rule = self.builtin_rule(mode)?;
        if let Item::Atomic(a) = item {
            match rule {
                OnNoMatch::ShallowSkip | OnNoMatch::DeepSkip => (),
                OnNoMatch::ShallowCopy | OnNoMatch::DeepCopy => {
                    builder.emit_atomic(a)?
                }
                _ => builder.emit_text(&a.to_xpath_string())?,
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn run_template(
        &mut self,
        tmpl: &'s Template,
        active: Option<ActiveTemplate>,
        mode: &ModeName,
        item: Option<Item>,
        pos: usize,
        size: usize,
        passed_params: &[(OwnedName, Sequence)],
        tunnel_params: &[(OwnedName, Sequence)],
        outer: &DynamicContext<'d, 'g>,
        builder: &mut ResultBuilder<'_, 'g>,
    ) -> Result<()> {
        if self.depth >= self.host.max_depth {
            return Err(Error::new(
                ErrorCode::LimitExceeded,
                format!(
                    "maximum template recursion depth {} exceeded",
                    self.host.max_depth
                ),
            ));
        }
        self.depth += 1;
        self.active_templates.push(active);
        let res = (|| {
            let mut tctx = self.base_template_ctx(
                item,
                pos,
                size,
                outer,
                &tmpl.static_ctx,
            );
            tctx = tctx.with_call_depth(self.depth);
            if let (Some(ty), Some(item)) =
                (&tmpl.context_type, tctx.context_item())
            {
                if !crate::xpath::eval::matches_sequence_type(
                    &Sequence::one(item.clone()),
                    ty,
                    &tctx,
                )? {
                    return Err(Error::new(
                        ErrorCode::Xtte0590,
                        "template context item has wrong type",
                    ));
                }
            }
            for param in &tmpl.params {
                let pool =
                    if param.tunnel { tunnel_params } else { passed_params };
                let mut code = ErrorCode::Xtte0600;
                let val = if let Some((_, supplied)) = pool
                    .iter()
                    .find(|(k, _)| k.as_name() == param.name.as_name())
                {
                    code = ErrorCode::Xtte0590;
                    supplied.clone()
                } else if let Some(def) = &param.default {
                    let mut pctx =
                        tctx.clone().with_static(param.static_ctx.clone());
                    let v = eval_var_value(
                        self.sheet,
                        def,
                        &mut pctx,
                        self.source,
                        self.host,
                    )?;
                    tctx = pctx;
                    v
                } else {
                    Sequence::empty()
                };
                let val = convert_declared(
                    val,
                    param.declared_type.as_ref(),
                    &tctx.clone().with_static(param.static_ctx.clone()),
                    code,
                )?;
                tctx.bind_var(param.name.clone(), val);
            }
            if let Some(ty) = &tmpl.result_type {
                let seq = self.capture_body(
                    &tmpl.body,
                    &tctx,
                    mode,
                    tunnel_params,
                    builder.max_nodes.saturating_sub(builder.node_count),
                )?;
                let seq = convert_declared(
                    seq,
                    Some(ty),
                    &tctx.clone().with_static(tmpl.static_ctx.clone()),
                    ErrorCode::Xtte0505,
                )?;
                self.emit_items(&seq, &tctx, mode, tunnel_params, builder)
            } else {
                self.exec_body(&tmpl.body, &tctx, mode, tunnel_params, builder)
            }
        })();
        self.active_templates.pop();
        self.depth -= 1;
        res
    }

    fn builtin_rule(&self, mode: &ModeName) -> Result<OnNoMatch> {
        let rule = self
            .sheet
            .modes
            .iter()
            .rev()
            .find(|(m, _)| m.matches(mode))
            .map_or(OnNoMatch::TextOnlyCopy, |(_, rule)| *rule);
        if rule == OnNoMatch::Fail {
            return Err(Error::new(
                ErrorCode::Xtde0555,
                "no matching template rule",
            ));
        }
        Ok(rule)
    }

    fn run_builtin(
        &mut self,
        node: &Node,
        mode: &ModeName,
        tunnel_params: &[(OwnedName, Sequence)],
        ctx: &DynamicContext<'d, 'g>,
        builder: &mut ResultBuilder<'_, 'g>,
    ) -> Result<()> {
        let rule = self.builtin_rule(mode)?;
        let Node::Dom { doc, id } = node else { return Ok(()) };
        let view = ctx.view(*doc)?;
        let kind = view.kind(*id);
        let element = kind == Some(XdmNodeKind::Element);
        let document = kind == Some(XdmNodeKind::Document);
        if rule == OnNoMatch::DeepSkip && !document {
            return Ok(());
        }
        if rule == OnNoMatch::DeepCopy && (document || element) {
            if document {
                for child in view.children(*id) {
                    builder.import_subtree(view.document(), child)?;
                }
                return Ok(());
            }
            return builder.import_subtree(view.document(), *id);
        }
        if !document && !element {
            if matches!(rule, OnNoMatch::DeepCopy | OnNoMatch::ShallowCopy) {
                return self.exec_copy(
                    &Item::Node(node.clone()),
                    &[],
                    &[],
                    ctx,
                    mode,
                    tunnel_params,
                    builder,
                );
            }
            if rule == OnNoMatch::TextOnlyCopy
                && matches!(
                    kind,
                    Some(XdmNodeKind::Text | XdmNodeKind::Attribute)
                )
            {
                return match view.exi_value(*id) {
                    Some(v) => builder.emit_value(v.to_owned()),
                    None => builder.emit_text(&view.string_value(*id)),
                };
            }
            return Ok(());
        }
        let copy = element && rule == OnNoMatch::ShallowCopy;
        if copy {
            let el = builder
                .open_element(view.node_name(*id).unwrap().to_owned())?;
            for ns in view.namespace_nodes(*id) {
                if ns.prefix() != Some("xml") {
                    builder.dst.declare_ns(el, ns.prefix(), ns.uri())?;
                }
            }
        }
        let item = |c| Item::from(Node::dom(*doc, c));
        if element
            && matches!(rule, OnNoMatch::ShallowCopy | OnNoMatch::ShallowSkip)
        {
            let attrs: Vec<_> =
                view.attributes(*id).into_iter().map(item).collect();
            self.apply_templates(
                &attrs,
                mode,
                &[],
                tunnel_params,
                ctx,
                builder,
            )?;
        }
        let children: Vec<_> =
            view.children(*id).into_iter().map(item).collect();
        self.apply_templates(
            &children,
            mode,
            &[],
            tunnel_params,
            ctx,
            builder,
        )?;
        if copy {
            builder.close_element();
        }
        Ok(())
    }

    fn exec_body(
        &mut self,
        body: &[Instruction],
        ctx: &DynamicContext<'d, 'g>,
        mode: &ModeName,
        tunnel_params: &[(OwnedName, Sequence)],
        builder: &mut ResultBuilder<'_, 'g>,
    ) -> Result<()> {
        if body.iter().any(|i| matches!(i, Instruction::OnNonEmpty(_))) {
            return self.exec_on_non_empty(
                body,
                ctx,
                mode,
                tunnel_params,
                builder,
            );
        }
        let mut local_ctx = ctx.clone();
        let initial_count = builder.node_count;
        let mut empty = None;
        for instr in body {
            if self.iteration.is_some() {
                break;
            }
            match instr {
                // Handled by exec_on_non_empty.
                Instruction::OnNonEmpty(_) => {}
                Instruction::Merge { sources, action } => {
                    let groups = merge_groups(sources, &local_ctx, self.host)?;
                    let n = groups.len();
                    for (i, group) in groups.into_iter().enumerate() {
                        let gctx =
                            merge_context(&local_ctx, sources, group, i, n);
                        self.exec_body(
                            action,
                            &gctx,
                            mode,
                            tunnel_params,
                            builder,
                        )?;
                    }
                }
                Instruction::OnEmpty(fallback) => {
                    if *empty
                        .get_or_insert(builder.node_count == initial_count)
                    {
                        self.exec_body(
                            fallback,
                            &local_ctx,
                            mode,
                            tunnel_params,
                            builder,
                        )?;
                    }
                }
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
                    use_attribute_sets,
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
                    let mut seen_sets = Vec::new();
                    self.apply_attribute_sets(
                        use_attribute_sets,
                        &local_ctx,
                        mode,
                        tunnel_params,
                        builder,
                        &mut seen_sets,
                    )?;
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    for (aname, avt) in attrs {
                        let val = avt.evaluate_with_host(&ictx, self.host)?;
                        builder.emit_attribute(
                            aname.clone(),
                            exi::OwnedValue::Str(val.into_boxed_str()),
                        )?;
                    }
                    self.exec_body(
                        body,
                        &local_ctx,
                        mode,
                        tunnel_params,
                        builder,
                    )?;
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
                            Some(Item::Node(_)) => Vec::new(),
                            _ => {
                                return Err(Error::new(
                                    ErrorCode::Xtte0510,
                                    "apply-templates requires a context node",
                                ));
                            }
                        },
                    };
                    sort_items(&mut items, sorts, &local_ctx, self.host)?;
                    let (params, new_tunnels) =
                        self.eval_params(with_params, &mut local_ctx)?;
                    let eff_tunnels =
                        merge_params(tunnel_params, &new_tunnels);
                    let eff_mode = match target_mode {
                        ModeName::Current => mode,
                        other => other,
                    };
                    self.apply_templates(
                        &items,
                        eff_mode,
                        &params,
                        &eff_tunnels,
                        &local_ctx,
                        builder,
                    )?;
                }
                Instruction::ApplyImports { with_params, .. }
                | Instruction::NextMatch { with_params, .. } => {
                    let missing = || {
                        Error::new(
                            ErrorCode::Xtde0560,
                            "no current template rule",
                        )
                    };
                    let active = self
                        .active_templates
                        .last()
                        .copied()
                        .flatten()
                        .ok_or_else(missing)?;
                    let item = local_ctx
                        .context_item()
                        .cloned()
                        .ok_or_else(missing)?;
                    let (params, new_tunnels) =
                        self.eval_params(with_params, &mut local_ctx)?;
                    let eff_tunnels =
                        merge_params(tunnel_params, &new_tunnels);
                    let (rank, prec) =
                        if matches!(instr, Instruction::NextMatch { .. }) {
                            (
                                Some((
                                    active.precedence,
                                    active.priority,
                                    active.order,
                                )),
                                None,
                            )
                        } else {
                            (None, Some(active.precedence))
                        };
                    if let Some((tmpl, next_active)) = self
                        .find_template_filtered(
                            &item, mode, &local_ctx, rank, prec,
                        )?
                    {
                        let (pos, size) = local_ctx.focus_size();
                        self.run_template(
                            tmpl,
                            Some(next_active),
                            mode,
                            Some(item),
                            pos,
                            size,
                            &params,
                            &eff_tunnels,
                            &local_ctx,
                            builder,
                        )?;
                    } else {
                        self.builtin_item(
                            &item,
                            mode,
                            &eff_tunnels,
                            &local_ctx,
                            builder,
                        )?;
                    }
                }
                Instruction::CallTemplate {
                    fallback,
                    name,
                    with_params,
                    static_ctx: _,
                } => {
                    let tmpl =
                        match (self.sheet.named_template(name), fallback) {
                            (Ok(tmpl), _) => tmpl,
                            (Err(_), Some(body)) => {
                                self.exec_body(
                                    body,
                                    &local_ctx,
                                    mode,
                                    tunnel_params,
                                    builder,
                                )?;
                                continue;
                            }
                            (Err(e), None) => return Err(e),
                        };
                    let (params, new_tunnels) =
                        self.eval_params(with_params, &mut local_ctx)?;
                    let eff_tunnels =
                        merge_params(tunnel_params, &new_tunnels);
                    let item = local_ctx.context_item().cloned();
                    let active =
                        self.active_templates.last().copied().flatten();
                    let (pos, size) = local_ctx.focus_size();
                    self.run_template(
                        tmpl,
                        active,
                        mode,
                        item,
                        pos,
                        size,
                        &params,
                        &eff_tunnels,
                        &local_ctx,
                        builder,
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
                        self.active_templates.push(None);
                        let result = self.exec_body(
                            body,
                            &fctx,
                            mode,
                            tunnel_params,
                            builder,
                        );
                        self.active_templates.pop();
                        result?;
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
                        self.exec_body(
                            body,
                            &gctx,
                            mode,
                            tunnel_params,
                            builder,
                        )?;
                    }
                }
                Instruction::Number {
                    select,
                    start_at,
                    grouping,
                    value,
                    count,
                    from,
                    level,
                    format,
                    static_ctx,
                } => {
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    let selected;
                    let focus = if let Some(expr) = select {
                        let seq = expr.evaluate_with_host(&ictx, self.host)?;
                        let Some(item @ Item::Node(_)) =
                            seq.first().filter(|_| seq.len() == 1)
                        else {
                            return Err(Error::new(
                                ErrorCode::Xtte1000,
                                "number select requires one node",
                            ));
                        };
                        selected = ictx.with_focus(item.clone(), 1, 1);
                        &selected
                    } else {
                        &ictx
                    };
                    let mut nums = compute_numbers(
                        value.as_ref(),
                        count.as_ref(),
                        from.as_ref(),
                        *level,
                        focus,
                        self.host,
                    )?;
                    if let Some(avt) = start_at {
                        let starts = super::compile::parse_starts(
                            &avt.evaluate_with_host(&ictx, self.host)?,
                            ErrorCode::Xtde0030,
                        )?;
                        for (idx, n) in nums.iter_mut().enumerate() {
                            let offset =
                                starts[idx.min(starts.len() - 1)] as i128 - 1;
                            *n = u64::try_from(*n as i128 + offset).map_err(
                                |_| {
                                    Error::new(
                                        ErrorCode::Xtde0980,
                                        "number out of range",
                                    )
                                },
                            )?;
                        }
                    }
                    let group = if let Some((size, sep)) = grouping {
                        let size =
                            size.evaluate_with_host(&ictx, self.host)?;
                        let sep = sep.evaluate_with_host(&ictx, self.host)?;
                        size.trim()
                            .parse::<usize>()
                            .ok()
                            .filter(|&n| n > 0)
                            .zip(sep.chars().next())
                    } else {
                        None
                    };
                    let fmt_str =
                        format.evaluate_with_host(&ictx, self.host)?;
                    builder
                        .emit_text(&format_numbers(&nums, &fmt_str, group))?;
                }
                Instruction::If { test, body, static_ctx } => {
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    if test
                        .evaluate_with_host(&ictx, self.host)?
                        .effective_boolean_value()?
                    {
                        self.exec_body(
                            body,
                            &local_ctx,
                            mode,
                            tunnel_params,
                            builder,
                        )?;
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
                            self.exec_body(
                                wbody,
                                &local_ctx,
                                mode,
                                tunnel_params,
                                builder,
                            )?;
                            matched = true;
                            break;
                        }
                    }
                    if !matched {
                        self.exec_body(
                            otherwise,
                            &local_ctx,
                            mode,
                            tunnel_params,
                            builder,
                        )?;
                    }
                }
                Instruction::Variable { name, value, static_ctx } => {
                    let mut vctx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    let val = eval_var_value(
                        self.sheet,
                        value,
                        &mut vctx,
                        self.source,
                        self.host,
                    )?;
                    local_ctx = vctx;
                    local_ctx.bind_var(name.clone(), val);
                }
                Instruction::Copy { use_attribute_sets, body } => {
                    if let Some(item) = local_ctx.context_item().cloned() {
                        self.exec_copy(
                            &item,
                            use_attribute_sets,
                            body,
                            &local_ctx,
                            mode,
                            tunnel_params,
                            builder,
                        )?;
                    }
                }
                Instruction::CopyOf { select, static_ctx }
                | Instruction::Sequence { select, static_ctx } => {
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    let seq = select.evaluate_with_host(&ictx, self.host)?;
                    let seq = if matches!(instr, Instruction::CopyOf { .. })
                        && builder.stack.len() == 1
                        && builder.raw.is_some()
                    {
                        self.copy_items(&seq, &ictx, builder)?
                    } else {
                        seq
                    };
                    self.emit_items(
                        &seq,
                        &ictx,
                        mode,
                        tunnel_params,
                        builder,
                    )?;
                }
                Instruction::PerformSort { .. }
                | Instruction::Map { .. }
                | Instruction::MapEntry { .. }
                | Instruction::Array(_)
                | Instruction::ArrayMember(_)
                | Instruction::Namespace { .. } => {
                    let seq = eval_seq_body(
                        core::slice::from_ref(instr),
                        &mut local_ctx.clone(),
                        self.host,
                    )?;
                    self.emit_items(
                        &seq,
                        &local_ctx,
                        mode,
                        tunnel_params,
                        builder,
                    )?;
                }
                Instruction::Document(body) => {
                    self.emit_document(
                        body,
                        &local_ctx,
                        mode,
                        tunnel_params,
                        builder,
                    )?;
                }
                Instruction::SourceDocument { href, body, static_ctx } => {
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    let node = source_document(href, &ictx, self.host)?;
                    let fctx = ictx.with_focus(node, 1, 1);
                    self.exec_body(body, &fctx, mode, tunnel_params, builder)?;
                }
                Instruction::Iterate {
                    select,
                    params,
                    on_completion,
                    body,
                    static_ctx,
                } => {
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    let items: Vec<Item> = select
                        .evaluate_with_host(&ictx, self.host)?
                        .into_iter()
                        .collect();
                    let (mut values, _) =
                        self.eval_params(params, &mut ictx.clone())?;
                    let outer = self.iteration.take();
                    let size = items.len();
                    let mut broke = false;
                    for (idx, item) in items.into_iter().enumerate() {
                        let mut fctx = local_ctx
                            .with_focus(item.clone(), idx + 1, size)
                            .with_current_item(item);
                        for (n, v) in &values {
                            fctx.bind_var(n.clone(), v.clone());
                        }
                        self.exec_body(
                            body,
                            &fctx,
                            mode,
                            tunnel_params,
                            builder,
                        )?;
                        match self.iteration.take() {
                            Some(Step::Break) => {
                                broke = true;
                                break;
                            }
                            Some(Step::Next(updates)) => {
                                for (n, v) in updates {
                                    if let Some(slot) = values
                                        .iter_mut()
                                        .find(|(k, _)| *k == n)
                                    {
                                        slot.1 = v;
                                    }
                                }
                            }
                            None => {}
                        }
                    }
                    if let (false, Some(done)) = (broke, on_completion) {
                        let mut cctx = local_ctx.without_focus();
                        for (n, v) in &values {
                            cctx.bind_var(n.clone(), v.clone());
                        }
                        self.exec_body(
                            done,
                            &cctx,
                            mode,
                            tunnel_params,
                            builder,
                        )?;
                    }
                    self.iteration = outer;
                }
                Instruction::NextIteration(with_params) => {
                    let (updates, _) =
                        self.eval_params(with_params, &mut local_ctx.clone())?;
                    self.iteration = Some(Step::Next(updates));
                }
                Instruction::Break(body) => {
                    self.exec_body(
                        body,
                        &local_ctx,
                        mode,
                        tunnel_params,
                        builder,
                    )?;
                    self.iteration = Some(Step::Break);
                }
                Instruction::WherePopulated(body) => {
                    self.exec_where_populated(
                        body,
                        &local_ctx,
                        mode,
                        tunnel_params,
                        builder,
                    )?;
                }
                Instruction::Element {
                    name,
                    namespace,
                    use_attribute_sets,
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
                        false,
                        static_ctx,
                    )?;
                    builder.open_element(qname)?;
                    let mut seen_sets = Vec::new();
                    self.apply_attribute_sets(
                        use_attribute_sets,
                        &local_ctx,
                        mode,
                        tunnel_params,
                        builder,
                        &mut seen_sets,
                    )?;
                    self.exec_body(
                        body,
                        &local_ctx,
                        mode,
                        tunnel_params,
                        builder,
                    )?;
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
                        true,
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
                    let target = target.trim();
                    if !crate::xpath::eval::ncname(target)
                        || target.eq_ignore_ascii_case("xml")
                    {
                        return Err(Error::new(
                            ErrorCode::Xtde0890,
                            "invalid processing instruction target",
                        ));
                    }
                    builder.emit_pi(target, &data)?;
                }
                Instruction::SequenceBody(body) => {
                    self.exec_body(
                        body,
                        &local_ctx,
                        mode,
                        tunnel_params,
                        builder,
                    )?;
                }
                Instruction::Try { body, catches, static_ctx: _ } => {
                    let is_doc = builder.current().is_doc;
                    let mut staged = Document::new(self.source.strings());
                    let (root_id, rem_nodes) = (
                        if builder.current().id == builder.dst.document_node()
                        {
                            staged.document_node()
                        } else {
                            let w = staged.new_element("_exege_try")?;
                            staged.set_root(w)?;
                            w
                        },
                        builder.max_nodes.saturating_sub(builder.node_count),
                    );
                    let mut staged_builder = ResultBuilder {
                        dst: &mut staged,
                        stack: vec![Frame {
                            id: root_id,
                            is_doc,
                            last_atomic: false,
                            has_child: false,
                        }],
                        simple_content: false,
                        sequence_root: false,
                        raw: None,
                        node_count: 0,
                        max_nodes: rem_nodes,
                    };
                    match self.exec_body(
                        body,
                        &local_ctx,
                        mode,
                        tunnel_params,
                        &mut staged_builder,
                    ) {
                        Ok(()) => {
                            if !is_doc {
                                let staged_view = TreeView::new(&staged);
                                for attr in staged_view.attributes(root_id) {
                                    if let Some(aname) =
                                        staged_view.node_name(attr)
                                    {
                                        let val = staged
                                            .value(attr)
                                            .map(|v| v.to_owned())
                                            .unwrap_or_else(|| {
                                                exi::OwnedValue::Str(
                                                    staged
                                                        .content(attr)
                                                        .into_boxed_str(),
                                                )
                                            });
                                        builder.emit_attribute(
                                            aname.to_owned(),
                                            val,
                                        )?;
                                    }
                                }
                            }
                            for c in staged.children(root_id) {
                                builder.import_subtree(&staged, c)?;
                            }
                        }
                        Err(err) => {
                            let matched = catches.iter().find(|c| {
                                catch_matches(&c.errors, err.code())
                            });
                            let Some(clause) = matched else {
                                return Err(err);
                            };
                            let mut cctx = local_ctx
                                .clone()
                                .with_static(clause.static_ctx.clone());
                            cctx.bind_var(
                                OwnedName::new(ERR_NS, "code")
                                    .with_prefix("err"),
                                Sequence::from(Atomic::QName(
                                    OwnedName::new(
                                        ERR_NS,
                                        err.code().as_str(),
                                    )
                                    .with_prefix("err"),
                                )),
                            );
                            cctx.bind_var(
                                OwnedName::new(ERR_NS, "description")
                                    .with_prefix("err"),
                                Sequence::from(Atomic::string(err.detail())),
                            );
                            self.exec_body(
                                &clause.body,
                                &cctx,
                                mode,
                                tunnel_params,
                                builder,
                            )?;
                        }
                    }
                }
                Instruction::Message {
                    select,
                    body,
                    terminate,
                    static_ctx,
                } => {
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    let msg = if let Some(sel) = select {
                        join_seq(
                            &sel.evaluate_with_host(&ictx, self.host)?,
                            " ",
                            &ictx,
                        )?
                    } else {
                        self.eval_body_text(body, &local_ctx)?
                    };
                    let term =
                        terminate.evaluate_with_host(&ictx, self.host)?;
                    if matches!(term.trim(), "yes" | "true" | "1") {
                        return Err(Error::new(ErrorCode::Xtmm9000, msg));
                    }
                }
                Instruction::AnalyzeString {
                    select,
                    regex,
                    flags,
                    matching,
                    non_matching,
                    static_ctx,
                } => {
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    let seq = select.evaluate_with_host(&ictx, self.host)?;
                    let input = join_seq(&seq, "", &ictx)?;
                    let pat = regex.evaluate_with_host(&ictx, self.host)?;
                    let fl = flags.evaluate_with_host(&ictx, self.host)?;
                    let re = crate::xpath::regex::Regex::compile(&pat, &fl)?;
                    let chars: Vec<char> = input.chars().collect();
                    let mut segments = Vec::new();
                    let mut cursor = 0;
                    for spans in re.find_spans(&input)? {
                        let Some((start, end)) = spans[0] else {
                            continue;
                        };
                        if start > cursor {
                            segments.push((cursor, start, None));
                        }
                        segments.push((start, end, Some(spans)));
                        cursor = end;
                    }
                    if cursor < chars.len() {
                        segments.push((cursor, chars.len(), None));
                    }
                    let size = segments.len();
                    for (i, (start, end, spans)) in
                        segments.into_iter().enumerate()
                    {
                        let text: String = chars[start..end].iter().collect();
                        let focus = local_ctx.with_focus(
                            Item::from(Atomic::string(&text)),
                            i + 1,
                            size,
                        );
                        let (body, ctx) = match spans {
                            Some(s) => (
                                matching,
                                focus.with_captures(&re, &chars, &s),
                            ),
                            None => (
                                non_matching,
                                focus.with_regex_groups(Vec::new()),
                            ),
                        };
                        self.exec_body(
                            body,
                            &ctx,
                            mode,
                            tunnel_params,
                            builder,
                        )?;
                    }
                }
                Instruction::ResultDocument { href, body, static_ctx } => {
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    let uri = href.evaluate_with_host(&ictx, self.host)?;
                    if local_ctx.output_uri.is_none() {
                        return Err(Error::new(
                            ErrorCode::Xtde1480,
                            "result-document in temporary output state",
                        ));
                    }
                    let resolve = |s: &str| {
                        crate::xpath::eval::resolve_ref(
                            s,
                            self.host.output_base,
                        )
                        .unwrap_or_else(|_| s.to_string())
                    };
                    let absolute = resolve(&uri);
                    let duplicate = || {
                        Error::new(ErrorCode::Xtde1490, "duplicate result URI")
                    };
                    if self
                        .secondary
                        .iter()
                        .any(|(key, _)| resolve(key) == absolute)
                    {
                        return Err(duplicate());
                    }
                    let mut output_ctx = local_ctx.clone();
                    output_ctx.output_uri =
                        Some(Some(Rc::from(absolute.as_str())));
                    let mut sec_doc = Document::new(self.source.strings());
                    let raw = self.raw_secondary;
                    let doc_node = if raw {
                        fragment_root(&mut sec_doc)?
                    } else {
                        sec_doc.document_node()
                    };
                    let rem =
                        builder.max_nodes.saturating_sub(builder.node_count);
                    let mut sec_builder = ResultBuilder {
                        dst: &mut sec_doc,
                        stack: vec![Frame {
                            id: doc_node,
                            is_doc: !raw,
                            last_atomic: false,
                            has_child: false,
                        }],
                        simple_content: false,
                        sequence_root: raw,
                        raw: raw.then(RawSequence::default),
                        node_count: 0,
                        max_nodes: rem,
                    };
                    self.exec_body(
                        body,
                        &output_ctx,
                        mode,
                        tunnel_params,
                        &mut sec_builder,
                    )?;
                    if self
                        .secondary
                        .iter()
                        .any(|(key, _)| resolve(key) == absolute)
                    {
                        return Err(duplicate());
                    }
                    builder.node_count = builder
                        .node_count
                        .saturating_add(sec_builder.node_count);
                    let value = match sec_builder.raw.take() {
                        Some(parts) => Output::Raw(parts.finish(
                            sec_doc,
                            output_ctx.docs(),
                            self.host.max_sequence_len,
                        )?),
                        None => Output::Document(sec_doc),
                    };
                    self.secondary.push((uri.into_boxed_str(), value));
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_attribute_sets(
        &mut self,
        names: &[OwnedName],
        ctx: &DynamicContext<'d, 'g>,
        mode: &ModeName,
        tunnel_params: &[(OwnedName, Sequence)],
        builder: &mut ResultBuilder<'_, 'g>,
        active: &mut Vec<OwnedName>,
    ) -> Result<()> {
        for name in names {
            if active.iter().any(|a| a.as_name() == name.as_name()) {
                continue;
            }
            active.push(name.clone());
            let mut matching: Vec<_> = self
                .sheet
                .attribute_sets
                .iter()
                .filter(|s| s.name.as_name() == name.as_name())
                .collect();
            matching.sort_by_key(|s| (s.precedence, s.order));
            for set in matching {
                self.apply_attribute_sets(
                    &set.use_attribute_sets,
                    ctx,
                    mode,
                    tunnel_params,
                    builder,
                    active,
                )?;
                let sctx = ctx.clone().with_static(set.static_ctx.clone());
                self.exec_body(
                    &set.attrs,
                    &sctx,
                    mode,
                    tunnel_params,
                    builder,
                )?;
            }
            active.pop();
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_copy(
        &mut self,
        item: &Item,
        use_attribute_sets: &[OwnedName],
        body: &[Instruction],
        ctx: &DynamicContext<'d, 'g>,
        mode: &ModeName,
        tunnel_params: &[(OwnedName, Sequence)],
        builder: &mut ResultBuilder<'_, 'g>,
    ) -> Result<()> {
        match item {
            Item::Node(Node::Dom { doc, id }) => {
                let view = ctx.view(*doc)?;
                match view.kind(*id) {
                    Some(XdmNodeKind::Document) => self.emit_document(
                        body,
                        ctx,
                        mode,
                        tunnel_params,
                        builder,
                    ),
                    Some(XdmNodeKind::Element) => {
                        let name = view
                            .node_name(*id)
                            .map(|n| n.to_owned())
                            .unwrap_or_else(|| OwnedName::new("", "element"));
                        builder.open_element(name)?;
                        let mut seen_sets = Vec::new();
                        self.apply_attribute_sets(
                            use_attribute_sets,
                            ctx,
                            mode,
                            tunnel_params,
                            builder,
                            &mut seen_sets,
                        )?;
                        self.exec_body(
                            body,
                            ctx,
                            mode,
                            tunnel_params,
                            builder,
                        )?;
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
            Item::Atomic(a) => builder.emit_atomic(a),
            _ => Ok(()),
        }
    }

    #[allow(clippy::type_complexity)]
    fn eval_params(
        &mut self,
        decls: &[ParamDecl],
        ctx: &mut DynamicContext<'d, 'g>,
    ) -> Result<(Vec<(OwnedName, Sequence)>, Vec<(OwnedName, Sequence)>)> {
        let mut normal = Vec::new();
        let mut tunnel = Vec::new();
        for p in decls {
            let val = match &p.default {
                Some(vv) => {
                    let mut pctx =
                        ctx.clone().with_static(p.static_ctx.clone());
                    let v = eval_var_value(
                        self.sheet,
                        vv,
                        &mut pctx,
                        self.source,
                        self.host,
                    )?;
                    *ctx = pctx;
                    v
                }
                None => Sequence::empty(),
            };
            let val = convert_declared(
                val,
                p.declared_type.as_ref(),
                &ctx.clone().with_static(p.static_ctx.clone()),
                ErrorCode::Xtte0570,
            )?;
            if p.tunnel {
                tunnel.push((p.name.clone(), val));
            } else {
                normal.push((p.name.clone(), val));
            }
        }
        Ok((normal, tunnel))
    }

    /// Adds the items of `seq` to the result: nodes are copied, atomic
    /// values become text.
    fn copy_items(
        &self,
        seq: &Sequence,
        ctx: &DynamicContext<'_, 'g>,
        builder: &mut ResultBuilder<'_, 'g>,
    ) -> Result<Sequence> {
        if seq.len() > self.host.max_sequence_len {
            return Err(Error::new(
                ErrorCode::LimitExceeded,
                "copy sequence too large",
            ));
        }
        let mut copies = Sequence::empty();
        for item in seq.iter() {
            let Item::Node(Node::Dom { doc, id }) = item else {
                copies.push(item.clone());
                continue;
            };
            let view = ctx.view(*doc)?;
            let mut dst = Document::new(self.source.strings());
            builder.charge_node()?;
            let node = if view.kind(*id) == Some(XdmNodeKind::Document) {
                let root = fragment_root(&mut dst)?;
                for child in view.children(*id) {
                    let node = dst.import(view.document(), child, true)?;
                    dst.append_child(root, node)?;
                }
                let id = dst.document_node();
                Node::dom(ctx.docs().add_fragment(dst), id)
            } else {
                let node = dst.import(view.document(), *id, true)?;
                Node::dom(ctx.docs().add_created(dst), node)
            };
            copies.push(Item::from(node));
        }
        Ok(copies)
    }

    fn emit_document(
        &mut self,
        body: &[Instruction],
        ctx: &DynamicContext<'d, 'g>,
        mode: &ModeName,
        tunnels: &[(OwnedName, Sequence)],
        builder: &mut ResultBuilder<'_, 'g>,
    ) -> Result<()> {
        if builder.stack.len() != 1 || builder.raw.is_none() {
            return self.exec_body(body, ctx, mode, tunnels, builder);
        }
        let mut doc = Document::new(self.source.strings());
        let id = fragment_root(&mut doc)?;
        let mut temp = ResultBuilder {
            dst: &mut doc,
            stack: vec![Frame {
                id,
                is_doc: true,
                last_atomic: false,
                has_child: false,
            }],
            simple_content: false,
            sequence_root: false,
            raw: None,
            node_count: 0,
            max_nodes: builder.max_nodes.saturating_sub(builder.node_count),
        };
        self.exec_body(body, ctx, mode, tunnels, &mut temp)?;
        builder.node_count += temp.node_count;
        let root = doc.document_node();
        let id = ctx.docs().add_fragment(doc);
        self.emit_items(
            &Sequence::from(Node::dom(id, root)),
            ctx,
            mode,
            tunnels,
            builder,
        )
    }

    fn capture_body(
        &mut self,
        body: &[Instruction],
        ctx: &DynamicContext<'d, 'g>,
        mode: &ModeName,
        tunnel_params: &[(OwnedName, Sequence)],
        max_nodes: usize,
    ) -> Result<Sequence> {
        let mut tmp_doc = Document::new(self.source.strings());
        let wrapper = tmp_doc.new_element("_exege_tmp")?;
        tmp_doc.set_root(wrapper)?;
        let mut tmp_builder = ResultBuilder {
            dst: &mut tmp_doc,
            stack: vec![Frame {
                id: wrapper,
                is_doc: false,
                last_atomic: false,
                has_child: false,
            }],
            simple_content: false,
            sequence_root: true,
            raw: Some(RawSequence::default()),
            node_count: 0,
            max_nodes,
        };
        self.exec_body(body, ctx, mode, tunnel_params, &mut tmp_builder)?;
        let parts = tmp_builder.raw.take().unwrap();
        parts.finish(tmp_doc, ctx.docs(), self.host.max_sequence_len)
    }

    fn emit_items(
        &mut self,
        seq: &Sequence,
        ctx: &DynamicContext<'d, 'g>,
        mode: &ModeName,
        tunnel_params: &[(OwnedName, Sequence)],
        builder: &mut ResultBuilder<'_, 'g>,
    ) -> Result<()> {
        if builder.stack.len() == 1 {
            if let Some(raw) = &mut builder.raw {
                let anchor = builder.dst.last_child(builder.stack[0].id);
                raw.0.push((anchor, seq.clone()));
                return Ok(());
            }
        }
        for item in seq.iter() {
            match item {
                Item::Node(Node::Dom { doc, id }) => {
                    let src_doc =
                        ctx.docs().get_doc(*doc).ok_or_else(|| {
                            Error::new(
                                ErrorCode::Xpty0004,
                                "unknown node document",
                            )
                        })?;
                    if src_doc.kind(*id) == exi::dom::NodeKind::Attribute {
                        self.exec_copy(
                            item,
                            &[],
                            &[],
                            ctx,
                            mode,
                            tunnel_params,
                            builder,
                        )?;
                    } else if src_doc.kind(*id) == exi::dom::NodeKind::Document
                    {
                        for c in src_doc
                            .children(ctx.view(*doc)?.child_container(*id))
                        {
                            builder.import_subtree(src_doc, c)?;
                        }
                    } else {
                        builder.import_subtree(src_doc, *id)?;
                    }
                }
                Item::Atomic(a) => {
                    builder.emit_atomic(a)?;
                }
                Item::Node(Node::Namespace(ns)) => {
                    builder.emit_namespace(ns.prefix(), ns.uri())?;
                }
                Item::Array(array) => {
                    for member in array.members() {
                        self.emit_items(
                            member,
                            ctx,
                            mode,
                            tunnel_params,
                            builder,
                        )?;
                    }
                }
                Item::Map(_) | Item::Function(_) => {
                    return Err(Error::new(
                        ErrorCode::Xtde0450,
                        "function item in complex content",
                    ));
                }
            }
        }
        Ok(())
    }

    /// A sequence constructor with `xsl:on-non-empty`: builds the other
    /// instructions apart, noting what each one made, then copies that
    /// back in order. `xsl:on-non-empty` runs in its place when
    /// anything was made, and `xsl:on-empty` when nothing was.
    fn exec_on_non_empty(
        &mut self,
        body: &[Instruction],
        ctx: &DynamicContext<'d, 'g>,
        mode: &ModeName,
        tunnel_params: &[(OwnedName, Sequence)],
        builder: &mut ResultBuilder<'_, 'g>,
    ) -> Result<()> {
        enum Part<'i, 'd, 'g> {
            Made(usize, usize),
            Later(&'i [Instruction], Box<DynamicContext<'d, 'g>>, bool),
        }
        let mut staged = Document::new(self.source.strings());
        let root = staged.new_element("_exege_on_non_empty")?;
        staged.set_root(root)?;
        let mut parts = Vec::new();
        let mut local_ctx = ctx.clone();
        {
            let mut staged_builder = ResultBuilder {
                dst: &mut staged,
                stack: vec![Frame {
                    id: root,
                    is_doc: false,
                    last_atomic: false,
                    has_child: false,
                }],
                simple_content: false,
                sequence_root: false,
                raw: None,
                node_count: 0,
                max_nodes: builder
                    .max_nodes
                    .saturating_sub(builder.node_count),
            };
            for instr in body {
                match instr {
                    Instruction::OnNonEmpty(b) => {
                        parts.push(Part::Later(
                            b,
                            Box::new(local_ctx.clone()),
                            true,
                        ));
                    }
                    Instruction::OnEmpty(b) => {
                        parts.push(Part::Later(
                            b,
                            Box::new(local_ctx.clone()),
                            false,
                        ));
                    }
                    Instruction::Variable { name, value, static_ctx } => {
                        let mut vctx =
                            local_ctx.clone().with_static(static_ctx.clone());
                        let val = eval_var_value(
                            self.sheet,
                            value,
                            &mut vctx,
                            self.source,
                            self.host,
                        )?;
                        local_ctx = vctx;
                        local_ctx.bind_var(name.clone(), val);
                    }
                    _ => {
                        let before = staged_builder.dst.children(root).count();
                        self.exec_body(
                            core::slice::from_ref(instr),
                            &local_ctx,
                            mode,
                            tunnel_params,
                            &mut staged_builder,
                        )?;
                        let after = staged_builder.dst.children(root).count();
                        parts.push(Part::Made(before, after));
                    }
                }
            }
        }
        let view = TreeView::new(&staged);
        let attrs = view.attributes(root);
        let children: Vec<NodeId> = staged.children(root).collect();
        let made = !attrs.is_empty() || !children.is_empty();
        for attr in attrs {
            if let Some(name) = view.node_name(attr) {
                builder.emit_attribute(
                    name.to_owned(),
                    exi::OwnedValue::Str(
                        staged.content(attr).into_boxed_str(),
                    ),
                )?;
            }
        }
        for part in parts {
            match part {
                Part::Made(from, to) => {
                    for &c in &children[from..to] {
                        builder.import_subtree(&staged, c)?;
                    }
                }
                Part::Later(b, c, when_made) if when_made == made => {
                    self.exec_body(b, &c, mode, tunnel_params, builder)?;
                }
                Part::Later(..) => {}
            }
        }
        Ok(())
    }

    /// `xsl:where-populated`: builds the body apart, then keeps the
    /// nodes that are not empty. Documents and elements without
    /// children, and other nodes with an empty string value, are empty.
    fn exec_where_populated(
        &mut self,
        body: &[Instruction],
        ctx: &DynamicContext<'d, 'g>,
        mode: &ModeName,
        tunnel_params: &[(OwnedName, Sequence)],
        builder: &mut ResultBuilder<'_, 'g>,
    ) -> Result<()> {
        // Filter items before constructing text so discarded items
        // cannot introduce or suppress spaces between atomic values.
        if body.iter().all(|i| {
            matches!(
                i,
                Instruction::Sequence { .. }
                    | Instruction::ValueOf { .. }
                    | Instruction::LiteralText(_)
                    | Instruction::TextTemplate { .. }
            )
        }) {
            let seq = eval_seq_body(body, &mut ctx.clone(), self.host)?;
            let kept = seq
                .into_iter()
                .filter(|item| !is_empty_item(item, ctx))
                .collect();
            return self.emit_items(&kept, ctx, mode, tunnel_params, builder);
        }
        let mut staged = Document::new(self.source.strings());
        let root = staged.new_element("_exege_where")?;
        staged.set_root(root)?;
        let mut staged_builder = ResultBuilder {
            dst: &mut staged,
            stack: vec![Frame {
                id: root,
                is_doc: false,
                last_atomic: false,
                has_child: false,
            }],
            simple_content: false,
            sequence_root: false,
            raw: None,
            node_count: 0,
            max_nodes: builder.max_nodes.saturating_sub(builder.node_count),
        };
        self.exec_body(body, ctx, mode, tunnel_params, &mut staged_builder)?;
        let view = TreeView::new(&staged);
        for attr in view.attributes(root) {
            let value = staged.content(attr);
            if let (Some(name), false) =
                (view.node_name(attr), value.is_empty())
            {
                builder.emit_attribute(
                    name.to_owned(),
                    exi::OwnedValue::Str(value.into_boxed_str()),
                )?;
            }
        }
        for c in staged.children(root) {
            let empty = match staged.kind(c) {
                exi::dom::NodeKind::Element => {
                    staged.children(c).next().is_none()
                }
                _ => staged.content(c).is_empty(),
            };
            if !empty {
                builder.import_subtree(&staged, c)?;
            }
        }
        Ok(())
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
                last_atomic: false,
                has_child: false,
            }],
            simple_content: true,
            sequence_root: false,
            raw: None,
            node_count: 0,
            max_nodes: self.host.max_output_nodes,
        };
        self.exec_body(body, ctx, &ModeName::Default, &[], &mut tmp_builder)?;
        Ok(tmp_doc.content(wrapper))
    }
}

fn catch_matches(errors: &[Box<str>], code: ErrorCode) -> bool {
    if errors.is_empty() {
        return true;
    }
    let code_str = code.as_str();
    errors.iter().any(|pat| {
        let p = pat.as_ref();
        if p == "*" || p == "err:*" || p == code_str {
            return true;
        }
        if let Some(local) = p.strip_prefix("err:") {
            return local == "*" || local == code_str;
        }
        let braced = p.strip_prefix("Q{").and_then(|r| r.split_once('}'));
        if let Some((uri, local)) = braced {
            return (uri == ERR_NS || uri == "*")
                && (local == "*" || local == code_str);
        }
        false
    })
}

fn strip_document<'g>(
    source: &Document<'g>,
    rules: &[SpaceRule],
) -> Result<Document<'g>> {
    let mut dst = Document::new(source.strings());
    if let Some(url) = source.url() {
        dst.set_url(url);
    }
    let view = TreeView::new(source);
    let doc_node = source.document_node();
    for child in source.children(doc_node) {
        if let Some(copied) =
            copy_stripped_node(source, &mut dst, child, false, rules, &view)?
        {
            if source.kind(child) == exi::dom::NodeKind::Element {
                dst.set_root(copied)?;
            } else {
                dst.append_child(dst.document_node(), copied)?;
            }
        }
    }
    Ok(dst)
}

fn should_strip_element(
    el: NodeId,
    rules: &[SpaceRule],
    view: &TreeView<'_, '_>,
) -> bool {
    let Some(name) = view.node_name(el) else {
        return false;
    };
    let mut best: Option<(bool, usize, f64, usize)> = None;
    for r in rules {
        let (matched, spec) = match &r.test {
            NameTest::Wildcard => (true, -0.5),
            NameTest::PrefixWildcard(p) => {
                let ok = r
                    .static_ctx
                    .namespace_uri(p)
                    .is_some_and(|uri| name.uri() == uri);
                (ok, -0.25)
            }
            NameTest::UriWildcard(u) => (name.uri() == u.as_ref(), -0.25),
            NameTest::LocalWildcard(l) => {
                (name.local_name() == l.as_ref(), -0.25)
            }
            NameTest::Name(q) => {
                let ok = match q {
                    QNameRef::Braced { uri, local } => {
                        name.uri() == uri.as_ref()
                            && name.local_name() == local.as_ref()
                    }
                    QNameRef::Prefixed { prefix: None, local } => {
                        name.uri().is_empty()
                            && name.local_name() == local.as_ref()
                    }
                    QNameRef::Prefixed { prefix: Some(p), local } => {
                        r.static_ctx.namespace_uri(p).is_some_and(|uri| {
                            name.uri() == uri
                                && name.local_name() == local.as_ref()
                        })
                    }
                };
                (ok, 0.0)
            }
        };
        if !matched {
            continue;
        }
        let replace = match best {
            None => true,
            Some((_, bp, bs, bo)) => {
                r.precedence > bp
                    || (r.precedence == bp
                        && (spec > bs || (spec == bs && r.order > bo)))
            }
        };
        if replace {
            best = Some((r.strip, r.precedence, spec, r.order));
        }
    }
    best.is_some_and(|(strip, _, _, _)| strip)
}

fn copy_stripped_node(
    src: &Document<'_>,
    dst: &mut Document<'_>,
    id: NodeId,
    strip_text: bool,
    rules: &[SpaceRule],
    view: &TreeView<'_, '_>,
) -> Result<Option<NodeId>> {
    use exi::dom::NodeKind;
    match src.kind(id) {
        NodeKind::Element => {
            let name = view
                .node_name(id)
                .map(|n| n.to_owned())
                .unwrap_or_else(|| OwnedName::new("", "element"));
            let new_el = dst.new_element(name.as_name())?;
            for ns in view.namespace_nodes(id) {
                if ns.prefix() == Some("xml") {
                    continue;
                }
                if ns.prefix().is_none() && name.as_name().uri().is_empty() {
                    continue;
                }
                let _ = dst.declare_ns(new_el, ns.prefix(), ns.uri());
            }
            for attr in view.attributes(id) {
                if let Some(aname) = view.node_name(attr) {
                    let val = src
                        .value(attr)
                        .map(|v| v.to_owned())
                        .unwrap_or_else(|| {
                            exi::OwnedValue::Str(
                                src.content(attr).into_boxed_str(),
                            )
                        });
                    dst.set_attribute_value(new_el, aname, val)?;
                }
            }
            let child_strip = should_strip_element(id, rules, view);
            for child in src.children(id) {
                if let Some(copied) = copy_stripped_node(
                    src,
                    dst,
                    child,
                    child_strip,
                    rules,
                    view,
                )? {
                    dst.append_child(new_el, copied)?;
                }
            }
            Ok(Some(new_el))
        }
        NodeKind::Text => {
            if let Some(val) = src.value(id) {
                if strip_text {
                    let s = src.content(id);
                    if s.bytes()
                        .all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
                    {
                        return Ok(None);
                    }
                }
                Ok(Some(dst.new_value(val.to_owned())))
            } else {
                let s = src.content(id);
                if strip_text
                    && s.bytes()
                        .all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
                {
                    return Ok(None);
                }
                Ok(Some(dst.new_text(&s)))
            }
        }
        NodeKind::Comment => Ok(Some(dst.new_comment(&src.content(id)))),
        NodeKind::ProcessingInstruction => {
            let target = view
                .node_name(id)
                .map(|n| n.local_name().to_string())
                .unwrap_or_default();
            Ok(Some(dst.new_pi(&target, &src.content(id))))
        }
        _ => Ok(None),
    }
}

fn eval_seq_body<'d, 'g>(
    body: &[Instruction],
    ctx: &mut DynamicContext<'d, 'g>,
    host: &XsltHost<'_, 'd, 'g>,
) -> Result<Sequence> {
    let mut out = Sequence::empty();
    let text_node = |text: &str, ctx: &DynamicContext<'d, 'g>| {
        let mut doc = Document::new(host.source.strings());
        let id = doc.new_text(text);
        Item::Node(Node::dom(ctx.docs().add_created(doc), id))
    };
    if body.iter().any(|i| matches!(i, Instruction::OnNonEmpty(_))) {
        return seq_on_non_empty(body, ctx, host);
    }
    let mut empty = None;
    for instr in body {
        match instr {
            Instruction::OnNonEmpty(_) => {}
            Instruction::Merge { sources, action } => {
                let groups = merge_groups(sources, ctx, host)?;
                let n = groups.len();
                for (i, group) in groups.into_iter().enumerate() {
                    let mut gctx = merge_context(ctx, sources, group, i, n);
                    out = out.concat(eval_seq_body(action, &mut gctx, host)?);
                }
            }
            Instruction::Variable { name, value, static_ctx } => {
                let mut vctx = ctx.clone().with_static(static_ctx.clone());
                let val = eval_var_value(
                    host.sheet,
                    value,
                    &mut vctx,
                    host.source,
                    host,
                )?;
                *ctx = vctx;
                ctx.bind_var(name.clone(), val);
            }
            Instruction::OnEmpty(body) => {
                if *empty.get_or_insert(out.is_empty()) {
                    out = out.concat(eval_seq_body(
                        body,
                        &mut ctx.clone(),
                        host,
                    )?);
                }
            }
            Instruction::SequenceBody(body) => {
                out = out.concat(eval_seq_body(body, &mut ctx.clone(), host)?);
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
                    let sep = match separator {
                        Some(avt) => avt.evaluate_with_host(&ictx, host)?,
                        None => String::new(),
                    };
                    join_seq(&s, &sep, &ictx)?
                };
                out.push(text_node(&text, ctx));
            }
            Instruction::LiteralText(t) => {
                out.push(text_node(t, ctx));
            }
            Instruction::TextTemplate { template, static_ctx } => {
                let ictx = ctx.clone().with_static(static_ctx.clone());
                out.push(text_node(
                    &template.evaluate_with_host(&ictx, host)?,
                    ctx,
                ));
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
            Instruction::PerformSort { select, sorts, body, static_ctx } => {
                let ictx = ctx.clone().with_static(static_ctx.clone());
                let seq = match select {
                    Some(sel) => sel.evaluate_with_host(&ictx, host)?,
                    None => eval_seq_body(body, &mut ctx.clone(), host)?,
                };
                let mut items: Vec<Item> = seq.into_iter().collect();
                sort_items(&mut items, sorts, ctx, host)?;
                out = out.concat(Sequence::from_items(items));
            }
            Instruction::Map { body, duplicates, static_ctx } => {
                let seq = eval_seq_body(body, &mut ctx.clone(), host)?;
                let ictx = ctx.clone().with_static(static_ctx.clone());
                let map = merge_maps(&seq, duplicates.as_ref(), &ictx, host)?;
                out.push(Item::Map(Rc::new(map)));
            }
            Instruction::MapEntry { key, value, static_ctx } => {
                let ictx = ctx.clone().with_static(static_ctx.clone());
                let keys = ctx.docs().atomize_sequence(
                    &key.evaluate_with_host(&ictx, host)?,
                    ctx.atomization(),
                )?;
                let [key] = <[Atomic; 1]>::try_from(keys).map_err(|_| {
                    Error::new(
                        ErrorCode::Xpty0004,
                        "xsl:map-entry key must be one atomic value",
                    )
                })?;
                let mut map = XdmMap::new();
                map.insert(key, eval_seq_body(value, &mut ctx.clone(), host)?);
                out.push(Item::Map(Rc::new(map)));
            }
            Instruction::Array(body) => {
                let mut members = Vec::new();
                for part in body {
                    match part {
                        Instruction::ArrayMember(value) => members.push(
                            eval_seq_body(value, &mut ctx.clone(), host)?,
                        ),
                        _ => members.extend(
                            eval_seq_body(
                                core::slice::from_ref(part),
                                &mut ctx.clone(),
                                host,
                            )?
                            .into_iter()
                            .map(Sequence::one),
                        ),
                    }
                }
                out.push(Item::Array(Rc::new(XdmArray::from_members(
                    members,
                ))));
            }
            Instruction::ArrayMember(value) => {
                let member = eval_seq_body(value, &mut ctx.clone(), host)?;
                out.push(Item::Array(Rc::new(XdmArray::from_members(vec![
                    member,
                ]))));
            }
            Instruction::Document(body) => {
                let mut doc = Document::new(host.source.strings());
                let doc_node = fragment_root(&mut doc)?;
                let mut builder = ResultBuilder {
                    dst: &mut doc,
                    stack: vec![Frame {
                        id: doc_node,
                        is_doc: true,
                        last_atomic: false,
                        has_child: false,
                    }],
                    simple_content: false,
                    sequence_root: false,
                    raw: None,
                    node_count: 0,
                    max_nodes: host.max_output_nodes,
                };
                let mut engine = Engine {
                    sheet: host.sheet,
                    source: host.source,
                    host,
                    active_templates: Vec::new(),
                    depth: ctx.call_depth(),
                    secondary: Vec::new(),
                    raw_secondary: false,
                    iteration: None,
                };
                engine.exec_body(
                    body,
                    ctx,
                    &ModeName::Default,
                    &[],
                    &mut builder,
                )?;
                let root = doc.document_node();
                let id = ctx.docs().add_fragment(doc);
                out.push(Item::Node(Node::dom(id, root)));
            }
            Instruction::SourceDocument { href, body, static_ctx } => {
                let ictx = ctx.clone().with_static(static_ctx.clone());
                let node = source_document(href, &ictx, host)?;
                let mut fctx = ctx.with_focus(node, 1, 1);
                out = out.concat(eval_seq_body(body, &mut fctx, host)?);
            }
            Instruction::Namespace { name, value, static_ctx } => {
                let ictx = ctx.clone().with_static(static_ctx.clone());
                let prefix = name.evaluate_with_host(&ictx, host)?;
                let seq = eval_seq_body(value, &mut ctx.clone(), host)?;
                let uri = join_seq(&seq, "", &ictx)?;
                check_namespace(&prefix, &uri)?;
                let mut doc = Document::new(host.source.strings());
                let el = doc.new_element("_exege_ns")?;
                doc.set_root(el)?;
                let id = ctx.docs().add_created(doc);
                let prefix = Some(prefix.as_str()).filter(|p| !p.is_empty());
                out.push(Item::Node(Node::namespace(id, el, prefix, &uri)));
            }
            Instruction::WherePopulated(body) => {
                for item in eval_seq_body(body, &mut ctx.clone(), host)? {
                    if !is_empty_item(&item, ctx) {
                        out.push(item);
                    }
                }
            }
            other => {
                let mut engine = Engine {
                    sheet: host.sheet,
                    source: host.source,
                    host,
                    active_templates: Vec::new(),
                    depth: ctx.call_depth(),
                    secondary: Vec::new(),
                    raw_secondary: false,
                    iteration: None,
                };
                out = out.concat(engine.capture_body(
                    core::slice::from_ref(other),
                    ctx,
                    &ModeName::Default,
                    &[],
                    host.max_output_nodes,
                )?);
            }
        }
    }
    Ok(out)
}

/// [`Engine::exec_on_non_empty`] for a sequence: the items of the
/// other instructions in order, with `xsl:on-non-empty` in its place
/// when there are any, and `xsl:on-empty` when there are none.
fn seq_on_non_empty<'d, 'g>(
    body: &[Instruction],
    ctx: &mut DynamicContext<'d, 'g>,
    host: &XsltHost<'_, 'd, 'g>,
) -> Result<Sequence> {
    // Each instruction's items, or an xsl:on-non-empty (true) or
    // xsl:on-empty (false) body to run later.
    type Part<'i> = (Sequence, Option<(&'i [Instruction], bool)>);
    let mut parts: Vec<Part<'_>> = Vec::new();
    for instr in body {
        match instr {
            Instruction::OnNonEmpty(b) => {
                parts.push((Sequence::empty(), Some((b, true))));
            }
            Instruction::OnEmpty(b) => {
                parts.push((Sequence::empty(), Some((b, false))));
            }
            Instruction::Variable { .. } => {
                eval_seq_body(core::slice::from_ref(instr), ctx, host)?;
            }
            _ => parts.push((
                eval_seq_body(
                    core::slice::from_ref(instr),
                    &mut ctx.clone(),
                    host,
                )?,
                None,
            )),
        }
    }
    let made = parts.iter().any(|(s, _)| !s.is_empty());
    let mut out = Sequence::empty();
    for (seq, later) in parts {
        out = match later {
            Some((b, when_made)) if when_made == made => {
                out.concat(eval_seq_body(b, &mut ctx.clone(), host)?)
            }
            Some(_) => out,
            None => out.concat(seq),
        };
    }
    Ok(out)
}

/// `fn:accumulator-before` and `fn:accumulator-after` (XSLT 4.0 §18.2).
/// Without streaming, the value is found by walking the context node's
/// document in order from its start, firing at each node the best
/// matching rule for the phase, chosen as template rules are. Nothing
/// is cached, so each call walks the document again. An attribute or
/// namespace node has its element's value on entry.
fn accumulator_value<'g>(
    name: &Sequence,
    after: bool,
    ctx: &DynamicContext<'_, 'g>,
    host: &XsltHost<'_, '_, 'g>,
) -> Result<Sequence> {
    let raw = join_seq(name, "", ctx)?;
    let raw = raw.trim();
    let unknown =
        || Error::new(ErrorCode::Xtde3340, format!("no accumulator {raw:?}"));
    let (uri, local) = if let Some(rest) = raw.strip_prefix("Q{") {
        rest.split_once('}').ok_or_else(unknown)?
    } else if let Some((prefix, local)) = raw.split_once(':') {
        let uri =
            ctx.static_context().namespace_uri(prefix).ok_or_else(unknown)?;
        (uri, local)
    } else {
        ("", raw)
    };
    let acc = host
        .sheet
        .accumulators
        .iter()
        .find(|a| a.name.as_name().is(uri, local))
        .ok_or_else(unknown)?;
    let (doc, target) = match ctx.context_item() {
        Some(Item::Node(Node::Dom { doc, id })) => (*doc, *id),
        Some(Item::Node(Node::Namespace(ns))) => (ns.doc_id(), ns.parent()),
        Some(_) => {
            return Err(Error::new(
                ErrorCode::Xtte3360,
                "accumulator value of an item that is not a node",
            ));
        }
        None => {
            return Err(Error::new(
                ErrorCode::Xpdy0002,
                "context item is absent",
            ));
        }
    };
    let view = ctx.view(doc)?;
    let (target, after) = match view.kind(target) {
        Some(XdmNodeKind::Attribute | XdmNodeKind::Namespace) => {
            (view.parent(target).unwrap_or(target), false)
        }
        _ => (target, after),
    };
    let actx = ctx.without_focus().with_static(acc.static_ctx.clone());
    let mut value = acc.initial.evaluate_with_host(&actx, host)?;
    let walk = Walk { acc, doc, target, after, ctx, host };
    Ok(walk.visit(view.document_node(), &view, &mut value)?.unwrap_or(value))
}

/// One walk of a document for [`accumulator_value`].
struct Walk<'a, 'c, 'd, 'g, 'h> {
    acc: &'a crate::xslt::compile::Accumulator,
    doc: DocId,
    target: NodeId,
    after: bool,
    ctx: &'c DynamicContext<'d, 'g>,
    host: &'h XsltHost<'h, 'd, 'g>,
}

impl<'g> Walk<'_, '_, '_, 'g, '_> {
    /// Visits `n` and its descendants; `Some` once the target's value
    /// is known.
    fn visit(
        &self,
        n: NodeId,
        view: &TreeView<'_, '_>,
        value: &mut Sequence,
    ) -> Result<Option<Sequence>> {
        self.fire(n, false, value)?;
        if n == self.target && !self.after {
            return Ok(Some(value.clone()));
        }
        for c in view.children(n) {
            if let Some(v) = self.visit(c, view, value)? {
                return Ok(Some(v));
            }
        }
        self.fire(n, true, value)?;
        Ok((n == self.target).then(|| value.clone()))
    }

    /// Fires the best rule of the phase that matches `n`, if any.
    fn fire(&self, n: NodeId, end: bool, value: &mut Sequence) -> Result<()> {
        let node = Node::dom(self.doc, n);
        let mut best: Option<(f64, &crate::xslt::compile::AccumulatorRule)> =
            None;
        for rule in self.acc.rules.iter().filter(|r| r.end == end) {
            let p = rule.pattern.matched_priority_with_host(
                &node,
                self.ctx,
                &rule.static_ctx,
                self.host,
            )?;
            if let Some(p) = p {
                if best.is_none_or(|(b, _)| p >= b) {
                    best = Some((p, rule));
                }
            }
        }
        if let Some((_, rule)) = best {
            let mut rctx = self
                .ctx
                .with_focus(Item::Node(node), 1, 1)
                .with_static(rule.static_ctx.clone());
            rctx.bind_var(OwnedName::new("", "value"), value.clone());
            *value = eval_seq_body(&rule.value, &mut rctx, self.host)?;
        }
        Ok(())
    }
}

/// Variables that carry the current merge group and key.
const MERGE_NS: &str = "urn:exege:xsl-merge";

/// Items with equal merge keys, each with the index of its source.
struct MergeGroup {
    items: Vec<(Item, usize)>,
    keys: Vec<Vec<Atomic>>,
}

/// Reads every merge source and groups its items by key (XSLT 4.0
/// §15). Without streaming, the inputs are put in source order and
/// sorted stably, so equal keys keep source order, then input order.
/// An input not already in key order raises XTDE2220, unless
/// `sort-before-merge` is set.
fn merge_groups<'g>(
    sources: &[MergeSource],
    ctx: &DynamicContext<'_, 'g>,
    host: &XsltHost<'_, '_, 'g>,
) -> Result<Vec<MergeGroup>> {
    let mut entries: Vec<(Vec<Vec<Atomic>>, Item, usize)> = Vec::new();
    let order = |a: &[Vec<Atomic>], b: &[Vec<Atomic>]| -> Result<Ordering> {
        for (k, (x, y)) in sources[0].keys.iter().zip(a.iter().zip(b)) {
            let mut o = x.len().cmp(&y.len());
            for (x, y) in x.iter().zip(y) {
                match compare_merge_keys(x, y, k.numeric, ctx)? {
                    Ordering::Equal => {}
                    other => {
                        o = other;
                        break;
                    }
                }
            }
            let o = if k.descending { o.reverse() } else { o };
            if o != Ordering::Equal {
                return Ok(o);
            }
        }
        Ok(Ordering::Equal)
    };
    for (si, source) in sources.iter().enumerate() {
        let sctx = ctx.clone().with_static(source.static_ctx.clone());
        let anchors: Vec<Option<Item>> =
            match (&source.for_each_item, &source.for_each_source) {
                (Some(e), _) => e
                    .evaluate_with_host(&sctx, host)?
                    .into_iter()
                    .map(Some)
                    .collect(),
                (_, Some(e)) => {
                    let mut docs = Vec::new();
                    for uri in e.evaluate_with_host(&sctx, host)?.iter() {
                        docs.push(Some(doc_node(
                            &sctx.item_string(uri)?,
                            &sctx,
                            host,
                        )?));
                    }
                    docs
                }
                _ => vec![None],
            };
        for anchor in anchors {
            let actx = match anchor {
                Some(item) => sctx.with_focus(item, 1, 1),
                None => sctx.clone(),
            };
            let items: Vec<Item> = source
                .select
                .evaluate_with_host(&actx, host)?
                .into_iter()
                .collect();
            let n = items.len();
            let start = entries.len();
            for (i, item) in items.into_iter().enumerate() {
                let mut kctx = actx.with_focus(item.clone(), i + 1, n);
                let mut keys = Vec::new();
                for key in &source.keys {
                    let seq = eval_seq_body(&key.value, &mut kctx, host)?;
                    // XSLT 4.0: a key is a sequence, compared item by
                    // item, the shorter first.
                    keys.push(
                        ctx.docs()
                            .atomize_sequence(&seq, ctx.atomization())?,
                    );
                }
                entries.push((keys, item, si));
            }
            if !source.sort {
                for w in entries[start..].windows(2) {
                    if order(&w[0].0, &w[1].0)? == Ordering::Greater {
                        return Err(Error::new(
                            ErrorCode::Xtde2220,
                            "merge input is not in key order",
                        ));
                    }
                }
            }
        }
    }
    let mut error = None;
    entries.sort_by(|a, b| {
        order(&a.0, &b.0).unwrap_or_else(|e| {
            error.get_or_insert(e);
            Ordering::Equal
        })
    });
    if let Some(e) = error {
        return Err(e);
    }
    let mut groups: Vec<MergeGroup> = Vec::new();
    for (keys, item, si) in entries {
        match groups.last_mut() {
            Some(g) if order(&g.keys, &keys)? == Ordering::Equal => {
                g.items.push((item, si));
            }
            _ => groups.push(MergeGroup { items: vec![(item, si)], keys }),
        }
    }
    Ok(groups)
}

/// Compares two merge keys: as numbers with `data-type="number"`,
/// otherwise with the XPath `eq` and `lt` operators, so each type has
/// its own order. Keys that cannot be compared raise XTDE2210.
fn compare_merge_keys(
    a: &Atomic,
    b: &Atomic,
    numeric: bool,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Ordering> {
    if numeric {
        let (x, y) = (a.to_f64()?, b.to_f64()?);
        return Ok(x.partial_cmp(&y).unwrap_or(Ordering::Equal));
    }
    let test = |op: crate::xpath::BinaryOp, x: &Atomic, y: &Atomic| {
        Expr::Binary {
            op,
            left: Box::new(Expr::Literal(x.clone())),
            right: Box::new(Expr::Literal(y.clone())),
        }
        .evaluate(ctx)
        .and_then(|r| r.effective_boolean_value())
        .map_err(|_| {
            Error::new(ErrorCode::Xtde2210, "merge keys cannot be compared")
        })
    };
    use crate::xpath::BinaryOp::{ValEq, ValLt};
    Ok(if test(ValEq, a, b)? {
        Ordering::Equal
    } else if test(ValLt, a, b)? {
        Ordering::Less
    } else {
        Ordering::Greater
    })
}

/// The context of `xsl:merge-action` for one group: the first item in
/// focus, and the group, its key and each named source's items bound
/// for `current-merge-group` and `current-merge-key`.
fn merge_context<'d, 'g>(
    ctx: &DynamicContext<'d, 'g>,
    sources: &[MergeSource],
    group: MergeGroup,
    index: usize,
    count: usize,
) -> DynamicContext<'d, 'g> {
    let first = group.items[0].0.clone();
    let mut gctx = ctx.with_focus(first, index + 1, count);
    let var = |local: &str| OwnedName::new(MERGE_NS, local);
    let names: Vec<Item> = sources
        .iter()
        .filter_map(|s| s.name.as_deref())
        .map(|n| Item::from(Atomic::string(n)))
        .collect();
    gctx.bind_var(var("names"), Sequence::from_items(names));
    for (si, source) in sources.iter().enumerate() {
        if let Some(name) = &source.name {
            let items = group
                .items
                .iter()
                .filter(|(_, s)| *s == si)
                .map(|(item, _)| item.clone());
            gctx.bind_var(
                var(&format!("source {name}")),
                Sequence::from_items(items),
            );
        }
    }
    gctx.bind_var(
        var("group"),
        Sequence::from_items(group.items.into_iter().map(|(item, _)| item)),
    );
    gctx.bind_var(
        var("key"),
        Sequence::from_items(group.keys.into_iter().flatten().map(Item::from)),
    );
    gctx
}

/// A merge variable, or `None` outside `xsl:merge-action`.
fn merge_var<'g>(
    local: &str,
    ctx: &DynamicContext<'_, 'g>,
    host: &XsltHost<'_, '_, 'g>,
) -> Option<Sequence> {
    Expr::VarRef(QNameRef::Braced {
        uri: MERGE_NS.into(),
        local: local.into(),
    })
    .evaluate_with_host(ctx, host)
    .ok()
}

/// `fn:current-merge-group($source?)`.
fn current_merge_group<'g>(
    args: &[Sequence],
    ctx: &DynamicContext<'_, 'g>,
    host: &XsltHost<'_, '_, 'g>,
) -> Result<Sequence> {
    let outside = || {
        Error::new(
            ErrorCode::Xtde3480,
            "current-merge-group() outside xsl:merge-action",
        )
    };
    let Some(name) = args.first() else {
        return merge_var("group", ctx, host).ok_or_else(outside);
    };
    let names = merge_var("names", ctx, host).ok_or_else(outside)?;
    let name = join_seq(name, "", ctx)?;
    let known = names
        .iter()
        .any(|n| matches!(n, Item::Atomic(a) if a.to_xpath_string() == name));
    if !known {
        return Err(Error::new(
            ErrorCode::Xtde3490,
            format!("no merge source named {name:?}"),
        ));
    }
    merge_var(&format!("source {name}"), ctx, host).ok_or_else(outside)
}

/// The document node at `uri`, through `fn:doc` so that the host's
/// documents come first.
fn doc_node<'g>(
    uri: &str,
    ctx: &DynamicContext<'_, 'g>,
    host: &XsltHost<'_, '_, 'g>,
) -> Result<Item> {
    let call = Expr::FunctionCall {
        name: QNameRef::Braced { uri: FN_NS.into(), local: "doc".into() },
        args: vec![Expr::Literal(Atomic::string(uri))],
    };
    call.evaluate_with_host(ctx, host)?
        .first()
        .cloned()
        .ok_or_else(|| Error::new(ErrorCode::Fodc0002, "no document"))
}

/// The document node `xsl:source-document` reads: `fn:doc` of its
/// `href`, so the host's documents come first.
fn source_document<'g>(
    href: &crate::xslt::avt::ValueTemplate,
    ctx: &DynamicContext<'_, 'g>,
    host: &XsltHost<'_, '_, 'g>,
) -> Result<Item> {
    let uri = href.evaluate_with_host(ctx, host)?;
    let call = Expr::FunctionCall {
        name: QNameRef::Braced { uri: FN_NS.into(), local: "doc".into() },
        args: vec![Expr::Literal(Atomic::string(&uri))],
    };
    call.evaluate_with_host(ctx, host)?
        .first()
        .cloned()
        .ok_or_else(|| Error::new(ErrorCode::Fodc0002, "no document"))
}

/// Checks a namespace node made by `xsl:namespace`.
fn check_namespace(prefix: &str, uri: &str) -> Result<()> {
    const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
    let ncname = prefix.chars().enumerate().all(|(i, c)| {
        c.is_alphabetic()
            || c == '_'
            || i > 0 && (c.is_alphanumeric() || matches!(c, '-' | '.'))
    });
    if !ncname || prefix == "xmlns" {
        return Err(Error::new(
            ErrorCode::Xtde0920,
            format!("invalid namespace prefix {prefix:?}"),
        ));
    }
    if uri == "http://www.w3.org/2000/xmlns/" || uri.matches('#').count() > 1 {
        return Err(Error::new(ErrorCode::Xtde0905, "invalid namespace URI"));
    }
    if (prefix == "xml") != (uri == XML_NS) {
        return Err(Error::new(
            ErrorCode::Xtde0925,
            "the xml and xmlns namespaces are reserved",
        ));
    }
    if uri.is_empty() {
        return Err(Error::new(ErrorCode::Xtde0930, "empty namespace URI"));
    }
    Ok(())
}

/// Whether `xsl:where-populated` drops `item`.
fn is_empty_item(item: &Item, ctx: &DynamicContext<'_, '_>) -> bool {
    match item {
        Item::Node(Node::Dom { doc, id }) => {
            let Some(view) = ctx.docs().get(*doc) else { return false };
            let d = view.document();
            match d.kind(*id) {
                exi::dom::NodeKind::Element | exi::dom::NodeKind::Document => {
                    d.children(view.child_container(*id)).next().is_none()
                }
                _ => d.content(*id).is_empty(),
            }
        }
        Item::Node(Node::Namespace(ns)) => ns.uri().is_empty(),
        Item::Atomic(a) => a.to_xpath_string().is_empty(),
        Item::Map(m) => m.is_empty(),
        Item::Array(a) => a.is_empty(),
        Item::Function(_) => false,
    }
}

/// Merges the maps of `xsl:map`. A key in two maps raises XTDE3365,
/// unless `duplicates` gives a function to combine the two values.
fn merge_maps<'g>(
    seq: &Sequence,
    duplicates: Option<&Expr>,
    ctx: &DynamicContext<'_, 'g>,
    host: &XsltHost<'_, '_, 'g>,
) -> Result<XdmMap> {
    let mut out = XdmMap::new();
    for item in seq.iter() {
        let Item::Map(m) = item else {
            return Err(Error::new(
                ErrorCode::Xtte3375,
                "xsl:map content must be maps",
            ));
        };
        for (k, v) in m.entries() {
            let value = match (out.get(k), duplicates) {
                (None, _) => v.clone(),
                (Some(_), None) => {
                    return Err(Error::new(
                        ErrorCode::Xtde3365,
                        format!(
                            "duplicate key {} in xsl:map",
                            k.to_xpath_string()
                        ),
                    ));
                }
                (Some(old), Some(f)) => {
                    let var = |n: &str| {
                        Expr::VarRef(QNameRef::Braced {
                            uri: "urn:exege:xsl-map".into(),
                            local: n.into(),
                        })
                    };
                    let mut dctx = ctx.clone();
                    dctx.bind_var(
                        OwnedName::new("urn:exege:xsl-map", "a"),
                        old.clone(),
                    );
                    dctx.bind_var(
                        OwnedName::new("urn:exege:xsl-map", "b"),
                        v.clone(),
                    );
                    let call = Expr::DynamicCall {
                        callee: Box::new(f.clone()),
                        args: vec![Some(var("a")), Some(var("b"))],
                    };
                    call.evaluate_with_host(&dctx, host)?
                }
            };
            out.insert(k.clone(), value);
        }
    }
    Ok(out)
}

fn convert_declared(
    value: Sequence,
    ty: Option<&crate::xpath::SequenceType>,
    ctx: &DynamicContext<'_, '_>,
    code: ErrorCode,
) -> Result<Sequence> {
    if ty.is_none() {
        return Ok(value);
    }
    crate::xpath::eval::function_conversion(&value, ty, ctx).map_err(|e| {
        match e.code() {
            ErrorCode::Xpty0004
            | ErrorCode::Forg0001
            | ErrorCode::Foty0013 => Error::new(code, e.detail().to_string()),
            _ => e,
        }
    })
}

fn eval_var_value<'d, 'g>(
    sheet: &Stylesheet,
    value: &VarValue,
    ctx: &mut DynamicContext<'d, 'g>,
    source: &'d Document<'g>,
    host: &XsltHost<'_, 'd, 'g>,
) -> Result<Sequence> {
    let mut temp = ctx.clone();
    temp.output_uri = None;
    let ctx = &mut temp;
    match value {
        VarValue::Typed(inner, ty) => {
            let val = eval_var_value(sheet, inner, ctx, source, host)?;
            convert_declared(val, Some(ty), ctx, ErrorCode::Xtte0570)
        }
        VarValue::Required(code) => {
            Err(Error::new(*code, "missing required parameter"))
        }
        VarValue::Select(expr) => expr.evaluate_with_host(ctx, host),
        VarValue::Sequence(body, atomic) => {
            let seq = eval_seq_body(body, &mut ctx.clone(), host)?;
            let Some(name) = atomic else { return Ok(seq) };
            let cast = Expr::CastAs {
                expr: Box::new(Expr::ContextItem),
                ty: crate::xpath::SingleType {
                    name: name.clone(),
                    optional: false,
                },
            };
            let mut out = Sequence::empty();
            for a in ctx.docs().atomize_sequence(&seq, ctx.atomization())? {
                if name.local() != "anyAtomicType"
                    && a.atomic_type() == crate::xdm::AtomicType::UntypedAtomic
                {
                    let focus = ctx.with_focus(Item::from(a), 1, 1);
                    out = out.concat(cast.evaluate_with_host(&focus, host)?);
                } else {
                    out.push(Item::from(a));
                }
            }
            Ok(out)
        }
        VarValue::Body(body) => {
            // Without as or select a nonempty constructor builds a
            // temporary document, even if it only emits atomic values.
            if body.is_empty() {
                return Ok(Sequence::from(Atomic::string("")));
            }
            let mut tmp_doc = Document::new(source.strings());
            let doc_node = fragment_root(&mut tmp_doc)?;
            let mut tmp_builder = ResultBuilder {
                dst: &mut tmp_doc,
                stack: vec![Frame {
                    id: doc_node,
                    is_doc: true,
                    last_atomic: false,
                    has_child: false,
                }],
                simple_content: false,
                sequence_root: false,
                raw: None,
                node_count: 0,
                max_nodes: host.max_output_nodes,
            };
            let mut engine = Engine {
                sheet,
                source,
                host,
                active_templates: Vec::new(),
                depth: ctx.call_depth(),
                secondary: Vec::new(),
                raw_secondary: false,
                iteration: None,
            };
            engine.exec_body(
                body,
                ctx,
                &ModeName::Default,
                &[],
                &mut tmp_builder,
            )?;
            // Shared by every clone of the context, so the tree
            // outlives a function call that made it.
            let root = tmp_doc.document_node();
            let doc_id = ctx.docs().add_fragment(tmp_doc);
            Ok(Sequence::from(Node::dom(doc_id, root)))
        }
    }
}

type GroupEntry = (Option<Atomic>, Vec<Item>);

fn compute_groups<'g>(
    items: &[Item],
    spec: &GroupSpec,
    ctx: &DynamicContext<'_, 'g>,
    source: &Document<'_>,
    host: &XsltHost<'_, '_, 'g>,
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
                            k.as_ref().is_some_and(|ek| equal_values(ek, &key))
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
                    (Some(Some(prev)), Some(cur)) => equal_values(prev, cur),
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

fn sort_groups<'g>(
    groups: &mut [GroupEntry],
    sorts: &[SortKey],
    ctx: &DynamicContext<'_, 'g>,
    host: &XsltHost<'_, '_, 'g>,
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
            let mut sctx = ctx
                .with_focus(first.clone(), idx + 1, size)
                .with_current_item(first.clone())
                .with_current_group(gseq.clone(), k.clone())
                .with_static(sk.static_ctx.clone());
            sctx.output_uri = None;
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

fn compute_numbers<'g>(
    value: Option<&Expr>,
    count: Option<&Pattern>,
    from: Option<&Pattern>,
    level: NumberLevel,
    ctx: &DynamicContext<'_, 'g>,
    host: &XsltHost<'_, '_, 'g>,
) -> Result<Vec<u64>> {
    if let Some(vexpr) = value {
        let seq = vexpr.evaluate_with_host(ctx, host)?;
        let mut out = Vec::with_capacity(seq.len());
        for item in seq.iter() {
            let invalid =
                || Error::new(ErrorCode::Xtde0980, "invalid xsl:number value");
            let f = ctx.item_f64(item).map_err(|_| invalid())?;
            if !f.is_finite() || f < -0.5 || f >= u64::MAX as f64 {
                return Err(invalid());
            }
            let n = f as u64;
            out.push(n + u64::from(f - n as f64 >= 0.5));
        }
        return Ok(out);
    }
    let Some(Item::Node(node @ Node::Dom { doc, id })) = ctx.context_item()
    else {
        return Err(Error::new(
            ErrorCode::Xtte0990,
            "numbering requires a context node",
        ));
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
            let mut all = vec![Node::dom(*doc, view.document_node())];
            collect_key_nodes(view.document_node(), &view, &mut all);
            let mut count_val = 0u64;
            for n in all {
                if &n != node
                    && matches!(&n, Node::Dom { id, .. } if view.kind(*id)==Some(XdmNodeKind::Attribute))
                {
                    continue;
                }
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

fn format_numbers(
    nums: &[u64],
    format: &str,
    group: Option<(usize, char)>,
) -> String {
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
    let suffix = if tokens.is_empty() {
        prefix.clone()
    } else {
        seps.pop().unwrap_or_default()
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
        out.push_str(&format_one(n, tok, group));
    }
    out.push_str(&suffix);
    out
}

fn is_fmt_token_char(c: char) -> bool {
    c.is_alphanumeric()
}

fn format_one(n: u64, token: &str, group: Option<(usize, char)>) -> String {
    match token {
        "a" => to_alpha(n, b'a'),
        "A" => to_alpha(n, b'A'),
        "i" => to_roman(n).to_lowercase(),
        "I" => to_roman(n),
        _ => {
            use crate::xpath::regex::zero_digit;
            let zero =
                token.chars().next().and_then(zero_digit).filter(|&z| {
                    token.chars().all(|c| zero_digit(c) == Some(z))
                });
            let width = if zero.is_some() { token.chars().count() } else { 1 };
            let raw = format!("{n:0width$}");
            let mut out = String::new();
            for (i, b) in raw.bytes().enumerate() {
                if let Some((size, sep)) = group {
                    if i > 0 && (raw.len() - i) % size == 0 {
                        out.push(sep);
                    }
                }
                out.push(
                    char::from_u32(zero.unwrap_or(48) + u32::from(b - b'0'))
                        .unwrap(),
                );
            }
            out
        }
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
    if n > 3999 {
        return n.to_string();
    }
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

fn sort_items<'g>(
    items: &mut [Item],
    sorts: &[SortKey],
    ctx: &DynamicContext<'_, 'g>,
    host: &XsltHost<'_, '_, 'g>,
) -> Result<()> {
    if sorts.is_empty() || items.len() <= 1 {
        return Ok(());
    }
    let size = items.len();
    let mut keyed: Vec<SortEntry> = Vec::with_capacity(size);
    for (idx, item) in items.iter().cloned().enumerate() {
        let mut keys = Vec::with_capacity(sorts.len());
        for sk in sorts {
            let mut sctx = ctx
                .with_focus(item.clone(), idx + 1, size)
                .with_static(sk.static_ctx.clone());
            sctx.output_uri = None;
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
    attribute: bool,
    sc: &StaticContext,
) -> Result<OwnedName> {
    let raw = raw.trim();
    let (prefix, local) = match raw.split_once(':') {
        Some((p, l)) => (Some(p), l),
        None => (None, raw),
    };
    if !crate::xpath::eval::ncname(local)
        || prefix.is_some_and(|p| !crate::xpath::eval::ncname(p))
    {
        return Err(Error::new(
            if attribute { ErrorCode::Xtde0850 } else { ErrorCode::Xtde0820 },
            format!("invalid computed QName {raw:?}"),
        ));
    }
    if attribute && raw == "xmlns" && ns_override.is_none() {
        return Err(Error::new(
            ErrorCode::Xtde0855,
            "reserved attribute name",
        ));
    }
    let uri: Box<str> = match ns_override {
        Some(u) => u.into(),
        None => match prefix {
            Some(p) => sc
                .namespace_uri(p)
                .ok_or_else(|| {
                    Error::new(
                        if attribute {
                            ErrorCode::Xtde0860
                        } else {
                            ErrorCode::Xtde0830
                        },
                        format!("unbound prefix '{p}'"),
                    )
                })?
                .into(),
            None => "".into(),
        },
    };
    if uri.as_ref() == "http://www.w3.org/2000/xmlns/" {
        return Err(Error::new(
            if attribute { ErrorCode::Xtde0865 } else { ErrorCode::Xtde0835 },
            "reserved namespace URI",
        ));
    }
    let prefix = prefix.filter(|p| !uri.is_empty() && *p != "xmlns");
    let mut q = OwnedName::new(&uri, local);
    if let Some(p) = prefix {
        q = q.with_prefix(p);
    }
    Ok(q)
}
