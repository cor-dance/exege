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
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::cmp::Ordering;

use exi::OwnedName;
use exi::dom::{Document, NodeId};
use exi::strings::GlobalStrings;

use crate::xdm::tree::{SchemaType, strip_element_only};
use crate::xdm::{
    Atomic, AtomizationMode, Detached, DocId, DocSet, Item, JNode, Node,
    Sequence, TreeView, XdmArray, XdmMap, XdmNodeKind,
};
use crate::xpath::eval::XS_NS;
use crate::xpath::eval::equal_values;
use crate::xpath::{
    DynamicContext, Expr, HostFunctions, NameTest, QNameRef, StaticContext,
    TextResolver,
};
use crate::xslt::XSL_NS;
use crate::xslt::compile::{
    CatchClause, DocumentResolver, FunctionDecl, GlobalDecl, GroupSpec,
    Instruction, MergeSource, ModeName, OnNoMatch, OutputProperties,
    ParamDecl, SortKey, SpaceRule, Stylesheet, Template, TextMode, VarValue,
};
use crate::xslt::number;
use crate::xslt::package::{Kind, Symbol, Visibility};
use crate::xslt::pattern::Pattern;
use crate::xslt::sort::{self, Key, Order};
use crate::xslt::{Validation, ValidationSpec};
use crate::{Error, ErrorCode, Result};

const FN_NS: &str = "http://www.w3.org/2005/xpath-functions";
const ERR_NS: &str = "http://www.w3.org/2005/xqt-errors";
const DEFAULT_MAX_DEPTH: usize = 64;

/// The namespace of `exsl:node-set`. XSLT 1.0 stylesheets use it to
/// select within a temporary tree, which later versions allow without.
const EXSL_NS: &str = "http://exslt.org/common";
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
    messages: Option<MessageSink>,
    params: Vec<(OwnedName, Sequence)>,
    initial_mode: Option<OwnedName>,
    unnamed_mode: bool,
    initial_template: Option<OwnedName>,
    global_context: bool,
    atomization: AtomizationMode,
    max_depth: usize,
    max_output_nodes: usize,
    max_sequence_len: usize,
    assertions: bool,
}

impl Default for TransformOptions {
    fn default() -> Self {
        TransformOptions {
            base_output_uri: None,
            text: None,
            messages: None,
            params: Vec::new(),
            initial_mode: None,
            unnamed_mode: false,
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
            assertions: false,
        }
    }
}

/// What `fn:transform` hands on: its documents, and its resolver if it
/// trusts the stylesheet.
pub(crate) type Caller<'t, 'g> =
    (&'t DocSet<'t, 'g>, Option<Rc<dyn TextResolver + 't>>);

/// The resolver for `fn:unparsed-text` and `fn:json-doc`.
#[derive(Clone)]
struct TextSource(Rc<dyn TextResolver>);

impl core::fmt::Debug for TextSource {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("TextResolver")
    }
}

/// Receives the output of `xsl:message` and `xsl:assert`.
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xslt::{MessageListener, Stylesheet, TransformOptions};
/// use std::{cell::RefCell, rc::Rc};
///
/// #[derive(Default)]
/// struct Log(RefCell<Vec<String>>);
/// impl MessageListener for Log {
///     fn message(&self, xml: &str, _terminate: bool) {
///         self.0.borrow_mut().push(xml.into());
///     }
/// }
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
///   <xsl:template match="/"><xsl:message>at <b/></xsl:message><out/></xsl:template>
/// </xsl:stylesheet>"#;
/// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
/// let log = Rc::new(Log::default());
/// let opts = TransformOptions::new().with_message_listener(log.clone());
/// sheet.transform_with(&Document::parse_xml(&strings, b"<a/>")?, &opts)?;
/// assert_eq!(*log.0.borrow(), ["at <b/>"]);
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
pub trait MessageListener {
    /// Takes one message as XML text. `terminate` is set when the
    /// message ends the transformation.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::ErrorCode;
    /// use exege::xslt::{MessageListener, Stylesheet, TransformOptions};
    /// use std::{cell::RefCell, rc::Rc};
    ///
    /// #[derive(Default)]
    /// struct Log(RefCell<Vec<(String, bool)>>);
    /// impl MessageListener for Log {
    ///     fn message(&self, xml: &str, terminate: bool) {
    ///         self.0.borrow_mut().push((xml.into(), terminate));
    ///     }
    /// }
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    ///   <xsl:template match="/"><xsl:message>one</xsl:message>
    ///     <xsl:message terminate="yes">two</xsl:message></xsl:template>
    /// </xsl:stylesheet>"#;
    /// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
    /// let log = Rc::new(Log::default());
    /// let opts = TransformOptions::new().with_message_listener(log.clone());
    /// let src = Document::parse_xml(&strings, b"<a/>")?;
    /// let e = sheet.transform_with(&src, &opts).err().unwrap();
    /// assert_eq!(e.code(), ErrorCode::Xtmm9000);
    /// let log = log.0.borrow();
    /// assert_eq!(*log, [("one".into(), false), ("two".into(), true)]);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    fn message(&self, xml: &str, terminate: bool);
}

#[derive(Clone)]
struct MessageSink(Rc<dyn MessageListener>);

impl core::fmt::Debug for MessageSink {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("MessageListener")
    }
}

impl TransformOptions {
    /// Sends messages to `listener`. Without one they are dropped.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::{MessageListener, Stylesheet, TransformOptions};
    /// use std::{cell::Cell, rc::Rc};
    ///
    /// #[derive(Default)]
    /// struct Count(Cell<usize>);
    /// impl MessageListener for Count {
    ///     fn message(&self, _xml: &str, _terminate: bool) {
    ///         self.0.set(self.0.get() + 1);
    ///     }
    /// }
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    ///   <xsl:template match="a"><xsl:message select="."/><a/></xsl:template>
    /// </xsl:stylesheet>"#;
    /// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
    /// let src = Document::parse_xml(&strings, b"<a/>")?;
    /// let count = Rc::new(Count::default());
    /// let opts = TransformOptions::new().with_message_listener(count.clone());
    /// sheet.transform_with(&src, &opts)?;
    /// // The result is the same when nobody listens.
    /// assert_eq!(sheet.transform(&src)?.to_xml()?, "<a/>");
    /// assert_eq!(count.0.get(), 1);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn with_message_listener(
        mut self,
        listener: Rc<dyn MessageListener>,
    ) -> Self {
        self.messages = Some(MessageSink(listener));
        self
    }

    /// Supplies a parameter to the initial template or to the template
    /// rules the initial mode selects. `tunnel` passes it on through
    /// other templates.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{Atomic, Sequence};
    /// use exege::xslt::{Stylesheet, TransformOptions};
    /// use exi::OwnedName;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    ///   <xsl:template match="/">
    ///     <xsl:param name="n"/>
    ///     <o n="{$n}"><xsl:apply-templates/></o>
    ///   </xsl:template>
    ///   <xsl:template match="r">
    ///     <xsl:param name="n" select="'none'"/>
    ///     <xsl:param name="t" tunnel="yes"/>
    ///     <xsl:value-of select="$n, $t"/>
    ///   </xsl:template>
    /// </xsl:stylesheet>"#;
    /// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
    /// let int = |n| Sequence::from(Atomic::integer(n));
    /// let opts = TransformOptions::new()
    ///     .with_template_param(OwnedName::new("", "n"), int(1), false)
    ///     .with_template_param(OwnedName::new("", "t"), int(2), true);
    /// let src = Document::parse_xml(&strings, b"<r/>")?;
    /// let out = sheet.transform_with(&src, &opts)?;
    /// assert_eq!(out.to_xml()?, "<o n=\"1\">none 2</o>");
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn with_template_param(
        mut self,
        name: OwnedName,
        value: Sequence,
        tunnel: bool,
    ) -> Self {
        if tunnel {
            self.tunnel_params.push((name, value));
        } else {
            self.template_params.push((name, value));
        }
        self
    }

    /// Starts by calling a public `xsl:function` (XSLT 4.0 §2.4).
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{Atomic, Sequence};
    /// use exege::xslt::{Stylesheet, TransformOptions};
    /// use exi::OwnedName;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform" xmlns:a="urn:app" exclude-result-prefixes="a">
    ///   <xsl:function name="a:main" visibility="public">
    ///     <xsl:param name="n"/>
    ///     <o><xsl:value-of select="$n * 2"/></o>
    ///   </xsl:function>
    /// </xsl:stylesheet>"#;
    /// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
    /// let main = OwnedName::new("urn:app", "main");
    /// let args = vec![Sequence::from(Atomic::integer(21))];
    /// let opts = TransformOptions::new().with_initial_function(main, args);
    /// let src = Document::parse_xml(&strings, b"<r/>")?;
    /// let out = sheet.transform_with(&src, &opts)?;
    /// assert_eq!(out.to_xml()?, "<o>42</o>");
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn with_initial_function(
        mut self,
        name: OwnedName,
        args: Vec<Sequence>,
    ) -> Self {
        self.initial_function = Some((name, args));
        self
    }

    /// Starts by applying templates to `items` instead of the source
    /// document (the initial match selection, XSLT 4.0 §2.4). Nodes
    /// must belong to the documents given to [`Stylesheet::execute`].
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{Atomic, Sequence};
    /// use exege::xslt::{Stylesheet, TransformOptions};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    ///   <xsl:template match="."><o><xsl:value-of select=". + 1"/></o></xsl:template>
    /// </xsl:stylesheet>"#;
    /// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
    /// let opts = TransformOptions::new()
    ///     .with_initial_selection(Sequence::from(Atomic::integer(1)));
    /// let src = Document::parse_xml(&strings, b"<r/>")?;
    /// let out = sheet.transform_with(&src, &opts)?;
    /// assert_eq!(out.to_xml()?, "<o>2</o>");
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn with_initial_selection(mut self, items: Sequence) -> Self {
        self.initial_items = Some(items);
        self
    }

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

    /// Starts in the unnamed mode, whatever `default-mode` says.
    ///
    /// ```
    /// use exege::xslt::TransformOptions;
    /// let opts = TransformOptions::new().with_unnamed_mode();
    /// assert!(opts.initial_mode().is_none());
    /// ```
    pub fn with_unnamed_mode(mut self) -> Self {
        self.unnamed_mode = true;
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

    /// Turns `xsl:assert` on (XSLT 4.0 §23.2). It is off by default.
    ///
    /// ```
    /// use exege::xslt::TransformOptions;
    /// assert!(!TransformOptions::new().assertions());
    /// assert!(TransformOptions::new().with_assertions(true).assertions());
    /// ```
    pub fn with_assertions(mut self, on: bool) -> Self {
        self.assertions = on;
        self
    }

    /// Whether `xsl:assert` is checked.
    ///
    /// ```
    /// use exege::xslt::TransformOptions;
    /// assert!(!TransformOptions::new().assertions());
    /// ```
    pub fn assertions(&self) -> bool {
        self.assertions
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
    /// assert_eq!(TransformOptions::new().max_depth(), 64);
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

/// One result of [`Stylesheet::execute`].
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xdm::DocSet;
/// use exege::xslt::{Stylesheet, TransformOptions};
/// use exi::OwnedName;
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
///   <xsl:template name="go">
///     <main/>
///     <xsl:result-document href="n.json" method="json">
///       <xsl:sequence select="[1, 2]"/>
///     </xsl:result-document>
///   </xsl:template>
/// </xsl:stylesheet>"#;
/// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
/// let opts = TransformOptions::new()
///     .with_initial_template(OwnedName::new("", "go"))
///     .with_base_output_uri("http://example.com/out/");
/// let docs = DocSet::new().with_strings(&strings);
/// let out = sheet.execute(&docs, None, &opts)?;
/// assert_eq!(out[1].uri.as_deref(), Some("http://example.com/out/n.json"));
/// assert_eq!(out[1].output.method(), "json");
/// assert_eq!(out[1].serialize(&docs)?, "[1,2]");
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
#[derive(Clone, Debug)]
pub struct ResultDocument {
    /// The absolute URI of the result, if it has one.
    pub uri: Option<Box<str>>,
    /// A document node, or the items themselves when `build-tree="no"`.
    pub value: Sequence,
    /// How to serialize the result.
    pub output: OutputProperties,
}

impl ResultDocument {
    /// Serializes the result as its output definition says. `docs` are
    /// the documents given to [`Stylesheet::execute`].
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{DocSet, Node};
    /// use exege::xslt::{Stylesheet, TransformOptions};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    ///   <xsl:output method="text"/>
    ///   <xsl:template match="/"><a>x &amp; y</a></xsl:template>
    /// </xsl:stylesheet>"#;
    /// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
    /// let source = Document::parse_xml(&strings, b"<in/>")?;
    /// let mut docs = DocSet::new();
    /// let id = docs.add(&source);
    /// let node = Node::dom(id, source.document_node());
    /// let out = sheet.execute(&docs, Some(&node), &TransformOptions::new())?;
    /// assert_eq!(out[0].serialize(&docs)?, "x & y");
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn serialize(&self, docs: &DocSet<'_, '_>) -> Result<String> {
        crate::xpath::eval::serialize_output(
            &self.value,
            &self.output,
            None,
            &DynamicContext::new(docs.clone()),
        )
    }
}

pub(crate) enum Output<'g> {
    Document(Document<'g>),
    Raw(Sequence),
}

pub(crate) struct ResultValue<'g> {
    pub value: Output<'g>,
    pub output: OutputProperties,
}

pub(crate) struct Outputs<'g> {
    pub primary: ResultValue<'g>,
    pub secondary: Vec<(Box<str>, ResultValue<'g>)>,
}

impl<'g> Outputs<'g> {
    fn documents(self) -> TransformOutput<'g> {
        let document = |r: ResultValue<'g>| match r.value {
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
    /// The declaration that `name` means where `sc` applies: its name
    /// and its package.
    fn resolve(
        &self,
        kind: Kind,
        name: &OwnedName,
        arity: usize,
        sc: &StaticContext,
    ) -> (OwnedName, usize) {
        if let Some(original) = sc.original.as_deref() {
            if name.as_name().is(XSL_NS, "original") {
                return original.clone();
            }
        }
        let at = self.links.target(sc.package, kind, name, arity);
        (name.clone(), at)
    }

    /// The template that `name` means where `sc` applies.
    fn named_template(
        &self,
        name: &OwnedName,
        sc: &StaticContext,
    ) -> Result<&Template> {
        let (name, package) = self.resolve(Kind::Template, name, 0, sc);
        self.templates
            .iter()
            .filter(|t| t.static_ctx.package == package)
            .filter(|t| t.name.as_ref().is_some_and(|n| same_name(n, &name)))
            .max_by_key(|t| (t.precedence, t.order))
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::Xtde0040,
                    format!(
                        "template '{}' not found",
                        name.as_name().local_name()
                    ),
                )
            })
    }

    /// The stylesheet function that `name` means where `sc` applies.
    fn function(
        &self,
        name: &OwnedName,
        arity: usize,
        sc: &StaticContext,
    ) -> Option<&FunctionDecl> {
        let (name, package) = self.resolve(Kind::Function, name, arity, sc);
        self.functions
            .iter()
            .filter(|f| {
                f.static_ctx.package == package
                    && same_name(&f.name, &name)
                    && f.arities().contains(&arity)
            })
            .max_by_key(|f| (f.precedence, f.order))
    }

    /// The rules for whitespace in documents that `package` reads.
    fn space_rules(&self, package: usize) -> Vec<&SpaceRule> {
        self.space_rules
            .iter()
            .filter(|r| r.static_ctx.package == package)
            .collect()
    }

    fn is_component(&self, kind: Kind, name: &OwnedName, n: usize) -> bool {
        self.links.get(0, &Symbol::new(kind, name, n)).is_some()
    }

    /// Whether the caller of the transformation may start with a
    /// component (XSLT 4.0 §2.3).
    fn is_exposed(&self, kind: Kind, name: &OwnedName, arity: usize) -> bool {
        self.links
            .get(0, &Symbol::new(kind, name, arity))
            .is_some_and(|c| c.visibility.is_exposed())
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
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::{Stylesheet, TransformOptions};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    ///   <xsl:template match="/"><index/>
    ///     <xsl:for-each select="r/p"><xsl:result-document href="{@id}.xml">
    ///       <page><xsl:value-of select="."/></page>
    ///     </xsl:result-document></xsl:for-each>
    ///   </xsl:template>
    /// </xsl:stylesheet>"#;
    /// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
    /// let src = br#"<r><p id="a">A</p><p id="b">B</p></r>"#;
    /// let src = Document::parse_xml(&strings, src)?;
    /// let out = sheet.transform_full(&src, &TransformOptions::new())?;
    /// assert_eq!(out.primary.to_xml()?, "<index/>");
    /// let (uri, page) = &out.secondary[1];
    /// assert_eq!(uri.as_ref(), "b.xml");
    /// assert_eq!(page.to_xml()?, "<page>B</page>");
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn transform_full<'g>(
        &self,
        source: &Document<'g>,
        opts: &TransformOptions,
    ) -> Result<TransformOutput<'g>> {
        self.run_transform(source, opts, None, false, None, None)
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
        self.run_transform(source, opts, Some(resolver), false, None, None)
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
            .run_transform(source, opts, resolver, true, None, None)?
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

    /// Runs the stylesheet with `docs` as the available documents and
    /// `source` as the global context item. The principal result comes
    /// first, then those of `xsl:result-document`. Results that are
    /// trees may have any number of children, and all nodes belong to
    /// `docs`.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{DocSet, Node};
    /// use exege::xslt::{Stylesheet, TransformOptions};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    ///   <xsl:template match="/">text<a/><b/></xsl:template>
    /// </xsl:stylesheet>"#;
    /// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
    /// let src = Document::parse_xml(&strings, b"<in/>")?;
    /// let mut docs = DocSet::new();
    /// let id = docs.add(&src);
    /// let node = Node::dom(id, src.document_node());
    /// let out = sheet.execute(&docs, Some(&node), &TransformOptions::new())?;
    /// assert_eq!(out.len(), 1);
    /// let tree = out[0].value.first().unwrap().as_node().unwrap();
    /// let view = docs.get(tree.doc_id()).unwrap();
    /// let (_, root) = tree.as_dom().unwrap();
    /// assert_eq!(view.children(root).len(), 3);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn execute<'g>(
        &self,
        docs: &DocSet<'_, 'g>,
        source: Option<&Node>,
        opts: &TransformOptions,
    ) -> Result<Vec<ResultDocument>> {
        self.execute_as(docs, source, opts, None)
    }

    /// Like [`Stylesheet::execute`], with `tree` in place of the
    /// `build-tree` of every output definition.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::DocSet;
    /// use exege::xslt::{Stylesheet, TransformOptions};
    /// use exi::OwnedName;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    ///   <xsl:template name="go"><xsl:sequence select="1 to 3"/></xsl:template>
    /// </xsl:stylesheet>"#;
    /// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
    /// let opts = TransformOptions::new()
    ///     .with_initial_template(OwnedName::new("", "go"));
    /// let docs = DocSet::new().with_strings(&strings);
    /// let out = sheet.execute_as(&docs, None, &opts, Some(false))?;
    /// assert_eq!(out[0].value.len(), 3);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn execute_as<'g>(
        &self,
        docs: &DocSet<'_, 'g>,
        source: Option<&Node>,
        opts: &TransformOptions,
        tree: Option<bool>,
    ) -> Result<Vec<ResultDocument>> {
        let mut opts = opts.clone();
        let empty;
        let input = match source {
            Some(Node::Dom { doc, id }) => {
                let view = docs.get(*doc).ok_or_else(|| {
                    Error::new(ErrorCode::Xpty0004, "unknown source document")
                })?;
                opts.source_id = *doc;
                opts.source_fragment = view.fragment;
                if *id != view.document_node() {
                    opts.selection = Some(*id);
                    opts.global_node = Some(*id);
                }
                docs.get_doc(*doc).unwrap()
            }
            Some(_) => {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    "the source must be a tree node",
                ));
            }
            None => {
                opts = opts.without_global_context();
                empty = Document::new(docs.strings().ok_or_else(|| {
                    Error::new(ErrorCode::Xpdy0002, "no string pool")
                })?);
                &empty
            }
        };
        let mode_ok = opts.initial_items.is_some() || source.is_some();
        if !mode_ok
            && opts.initial_template.is_none()
            && opts.initial_function.is_none()
        {
            return Err(Error::new(
                ErrorCode::Xtde0044,
                "an initial mode needs an initial match selection",
            ));
        }
        let out =
            self.run_transform(input, &opts, None, false, Some(docs), tree)?;
        let deliver = |uri: Option<Box<str>>, r: ResultValue<'g>| {
            let value = match r.value {
                Output::Raw(v) => v,
                Output::Document(doc) => {
                    let root = doc.document_node();
                    let id = docs.store_created(doc, false, uri.as_deref());
                    Sequence::from(Node::dom(id, root))
                }
            };
            ResultDocument { uri, value, output: r.output }
        };
        let mut results = vec![deliver(
            opts.base_output_uri.as_deref().map(Box::from),
            out.primary,
        )];
        for (uri, r) in out.secondary {
            let uri = crate::xpath::eval::resolve_ref(
                &uri,
                opts.base_output_uri.as_deref(),
            )
            .map_or(uri, String::into_boxed_str);
            results.push(deliver(Some(uri), r));
        }
        Ok(results)
    }

    pub(crate) fn run_transform<'g>(
        &self,
        source: &Document<'g>,
        opts: &TransformOptions,
        doc_resolver: Option<&dyn DocumentResolver<'g>>,
        fragment: bool,
        docs: Option<&DocSet<'_, 'g>>,
        tree: Option<bool>,
    ) -> Result<Outputs<'g>> {
        let docs = docs.map(|docs| (docs, None));
        self.run_within(source, opts, doc_resolver, fragment, docs, tree)
    }

    /// Runs with the documents of a caller and its resolver for others.
    pub(crate) fn run_within<'t, 'g>(
        &self,
        source: &'t Document<'g>,
        opts: &TransformOptions,
        doc_resolver: Option<&'t dyn DocumentResolver<'g>>,
        fragment: bool,
        caller: Option<Caller<'t, 'g>>,
        tree: Option<bool>,
    ) -> Result<Outputs<'g>> {
        let text = caller.as_ref().and_then(|(_, text)| text.clone());
        let docs = caller.map(|(docs, _)| docs);
        let mut moved = opts.clone();
        let stripped;
        let rules = self.space_rules(0);
        let strips = rules.iter().any(|r| r.strip);
        let effective_source = if strips {
            let mut marks = vec![opts.selection, opts.global_node];
            for item in opts.initial_items.iter().flat_map(Sequence::iter) {
                marks.push(match item {
                    Item::Node(Node::Dom { doc, id })
                        if *doc == opts.source_id =>
                    {
                        Some(*id)
                    }
                    _ => None,
                });
            }
            let (doc, nodes) = strip_with(source, &rules, &marks)?;
            moved.selection = nodes[0];
            moved.global_node = nodes[1];
            if let Some(docs) = docs {
                moved.source_id = docs.store_created(
                    doc,
                    opts.source_fragment,
                    docs.get(opts.source_id).and_then(|v| v.base_uri),
                );
                moved.initial_items = opts.initial_items.as_ref().map(|s| {
                    s.iter()
                        .zip(&nodes[2..])
                        .map(|(item, copy)| match copy {
                            Some(id) => {
                                Item::from(Node::dom(moved.source_id, *id))
                            }
                            None => item.clone(),
                        })
                        .collect()
                });
                docs.get_doc(moved.source_id).unwrap()
            } else {
                stripped = doc;
                &stripped
            }
        } else {
            source
        };
        let opts = &moved;
        // How each result is delivered: `None` returns a document of
        // its own, `Some` puts a tree or the items themselves in
        // `docs`.
        let mut output = self.packages[0].outputs[0].1.clone();
        output.implicit_1_0 = self.version().trim().parse::<f64>() == Ok(1.0);
        let raw =
            docs.filter(|_| !tree.unwrap_or_else(|| output.build_tree()));

        let mut dst = Document::new(effective_source.strings());
        let doc_node = if fragment || docs.is_some() {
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
                inherit: true,
            }],
            sequence_root: raw.is_some(),
            raw: raw.is_some().then(RawSequence::default),
            separator: separator(
                &output,
                raw.is_some(),
                fragment || docs.is_some(),
            ),
            node_count: 0,
            made: Detached::default(),
            keep_types: true,
            text_modes: BTreeMap::new(),
            preserve: true,
            max_nodes: opts.max_output_nodes,
        };

        let source_id = if docs.is_some() { opts.source_id } else { DocId(0) };
        let mut base_ctx = if let Some(docs) = docs {
            let mut stripped;
            let ds = if self.strip_input_annotations {
                stripped = docs.clone();
                stripped.set_types(source_id, BTreeMap::new());
                &stripped
            } else {
                docs
            };
            let mut ctx = DynamicContext::new(ds.clone());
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
        if opts.source_fragment && docs.is_none() {
            base_ctx.docs_mut().mark_fragment(DocId(0));
        }
        base_ctx.transform_depth = opts.transform_depth;
        if let Some(decl) = &self.context {
            match (base_ctx.context_item().cloned(), decl.required) {
                (_, Some(false)) => {
                    base_ctx = base_ctx.without_context_item();
                }
                (None, Some(true)) => {
                    return Err(Error::new(
                        ErrorCode::Xtde3086,
                        "the global context item is missing",
                    ));
                }
                (Some(item), _) if decl.ty.is_some() => {
                    let sc = decl.scope.clone();
                    let item = convert_declared(
                        Sequence::one(item),
                        decl.ty.as_ref(),
                        &base_ctx.clone().with_static(sc),
                        ErrorCode::Xtte0590,
                    )?;
                    if let Some(item) = item.first() {
                        base_ctx = base_ctx
                            .with_context_item(item.clone())
                            .with_current_item(item.clone());
                    }
                }
                _ => {}
            }
        }
        if let Some(TextSource(text)) = &opts.text {
            base_ctx = base_ctx.with_text_resolver(text.clone());
        } else if let Some(text) = text {
            base_ctx = base_ctx.with_text_resolver(text);
        }
        let mut ext_docs: Vec<(Box<str>, DocId)> = Vec::new();
        if let Some(res) = doc_resolver {
            for (uri, doc) in res.preloaded() {
                let id = base_ctx.docs_mut().add(doc);
                ext_docs.push((uri.into(), id));
            }
        }
        // The highest (precedence, order) declaration of each global
        // variable or parameter, so importing modules override
        // imported ones.
        let mut globals: Vec<&GlobalDecl> = Vec::new();
        for g in &self.globals {
            let found = globals.iter_mut().find(|w| {
                same_name(&w.name, &g.name)
                    && w.static_ctx.package == g.static_ctx.package
            });
            match found {
                Some(cur) => {
                    if (g.precedence, g.order) > (cur.precedence, cur.order) {
                        *cur = g;
                    }
                }
                None => globals.push(g),
            }
        }
        let cache = TransformCache::default();
        base_ctx.output_uri = None;
        let host = XsltHost {
            sheet: self,
            messages: opts.messages.clone(),
            source: effective_source,
            globals: &globals,
            params: &opts.params,
            base: base_ctx.clone(),
            cache: &cache,
            output_base: opts.base_output_uri.as_deref(),
            ext_docs: &ext_docs,
            atomization: opts.atomization,
            max_depth: opts.max_depth,
            max_output_nodes: opts.max_output_nodes,
            max_sequence_len: opts.max_sequence_len,
            assertions: opts.assertions,
            ambient: RefCell::default(),
            temporary: Cell::new(false),
            secondary: RefCell::default(),
            delivery: docs.map(|_| tree),
            fragment,
        };
        // Variables wait for their first use. Parameters are checked
        // even when nothing refers to them.
        for g in &globals {
            if g.is_param {
                host.global(g, &base_ctx)?;
            }
        }
        let mode = match &opts.initial_mode {
            Some(m) => {
                // §2.4: the default mode and, without declared modes,
                // any mode in use may be the initial one.
                let own = matches!(&self.default_mode, ModeName::Named(d)
                        if same_name(d, m))
                    || self.open_modes && self.is_component(Kind::Mode, m, 0);
                if !own && !self.is_exposed(Kind::Mode, m, 0) {
                    return Err(Error::new(
                        ErrorCode::Xtde0045,
                        "the initial mode is unknown or private",
                    ));
                }
                ModeName::Named(m.clone())
            }
            None if opts.unnamed_mode => ModeName::Default,
            None => self.default_mode.clone(),
        };
        let mode = self.mode(0, &mode);

        base_ctx.output_uri = Some(opts.base_output_uri.clone());
        let mut engine = Engine {
            sheet: self,
            source: effective_source,
            host: &host,
            active_templates: Vec::new(),
            depth: 0,
            iteration: None,
        };
        if let Some((name, args)) = &opts.initial_function {
            let sc = base_ctx.static_context();
            let func = self
                .function(name, args.len(), sc)
                .filter(|_| self.is_exposed(Kind::Function, name, args.len()))
                .ok_or_else(|| {
                    Error::new(
                        ErrorCode::Xtde0041,
                        "initial function must exist and be public",
                    )
                })?;
            let seq = host.eval_user_function(func, args, &base_ctx)?;
            engine.emit_items(&seq, &base_ctx, &mode, &[], &mut builder)?;
        } else if let Some(name) = &opts.initial_template {
            let tmpl = self.named_template(name, base_ctx.static_context())?;
            if !name.as_name().is(XSL_NS, "initial-template")
                && !self.is_exposed(Kind::Template, name, 0)
            {
                return Err(Error::new(
                    ErrorCode::Xtde0040,
                    "the initial template is private",
                ));
            }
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
            // §18.2. The initial mode determines applicability for
            // the whole document, including calls in other modes.
            if !self.accumulators.is_empty() {
                let names = self
                    .mode_property(&mode, "use-accumulators")
                    .unwrap_or("");
                if names != "#all" {
                    let allowed: Vec<_> = names
                        .split_ascii_whitespace()
                        .filter_map(|n| {
                            base_ctx.static_context().eqname(n, "")
                        })
                        .map(|q| q.to_owned())
                        .collect();
                    for item in &items {
                        if let Item::Node(n) = item {
                            host.cache
                                .applicable
                                .borrow_mut()
                                .entry(n.doc_id())
                                .or_insert_with(|| allowed.clone());
                        }
                    }
                }
            }
            engine.apply_templates(
                &items,
                None,
                &mode,
                &opts.template_params,
                &opts.tunnel_params,
                &base_ctx,
                &mut builder,
            )?;
        }
        // §25.2: a result at the base output URI, as one without href,
        // is the principal result. Two results cannot share a URI.
        let mut secondary = host.secondary.take();
        let resolve = |uri: &str| {
            crate::xpath::eval::resolve_ref(uri, host.output_base)
                .unwrap_or_else(|_| uri.to_string())
        };
        let base_uri = resolve("");
        if let Some(at) =
            secondary.iter().position(|(uri, _)| resolve(uri) == base_uri)
        {
            if !builder.is_empty() {
                return Err(Error::new(
                    ErrorCode::Xtde1490,
                    "duplicate result URI",
                ));
            }
            let (_, primary) = secondary.remove(at);
            return Ok(Outputs { primary, secondary });
        }
        output.text_modes = core::mem::take(&mut builder.text_modes);
        let detached = builder.detached();
        let value = match (builder.raw.take(), docs) {
            (Some(parts), _) => Output::Raw(parts.finish(
                Some(&mut output),
                dst,
                detached,
                base_ctx.docs(),
                base_ctx.static_context().base_uri(),
                opts.max_sequence_len,
            )?),
            (None, Some(docs)) => Output::Raw(tree_result(
                &mut output,
                dst,
                detached,
                docs,
                opts.base_output_uri.as_deref(),
            )),
            (None, None) => Output::Document(dst),
        };
        let primary = ResultValue { value, output };
        Ok(Outputs { primary, secondary })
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
    package: usize,
    doc: DocId,
    // None while the key is being constructed, to catch cycles.
    entries: Option<Rc<[KeyEntry]>>,
}

/// An accumulator's value after each phase at each node.
/// An accumulator and document, a node and a phase.
type AccumulatorCall = ((usize, u32), NodeId, bool);
type NodeValues = BTreeMap<(NodeId, bool), Sequence>;

#[derive(Default)]
struct TransformCache {
    /// The copies `fn:copy-of` and `fn:snapshot` made, by document,
    /// with their originals.
    copies: RefCell<BTreeMap<DocId, (Node, Node)>>,
    /// Values of globals by declaration order; `None` while one is
    /// being evaluated.
    globals: RefCell<BTreeMap<usize, Option<Sequence>>>,
    /// Results of functions with `cache="yes"`, by declaration order
    /// and arguments.
    results: RefCell<BTreeMap<(usize, Vec<String>), Sequence>>,
    accumulated: RefCell<BTreeMap<(usize, u32), NodeValues>>,
    /// Only documents whose origin limits the applicable accumulators.
    applicable: RefCell<BTreeMap<DocId, Vec<OwnedName>>>,
    /// The accumulator values being computed, to find cycles.
    accumulating: RefCell<Vec<AccumulatorCall>>,
    keys: RefCell<Vec<KeyIndex>>,
    /// Copies without whitespace text, by document and the rules used:
    /// a package's, or one of the two below.
    stripped: RefCell<Vec<((DocId, usize), DocId)>>,
}

impl TransformCache {
    fn record_copy(&self, copy: &Item, source: &Item) {
        if let (Item::Node(to), Item::Node(from)) = (copy, source) {
            if to.doc_id() != from.doc_id() {
                self.copies
                    .borrow_mut()
                    .insert(to.doc_id(), (to.clone(), from.clone()));
            }
        }
    }
}

/// The rule of `doc()` with `strip-space`.
const STRIP_ALL: usize = usize::MAX;
const STRIP_NONE: usize = usize::MAX - 1;

struct XsltHost<'s, 'd, 'g> {
    messages: Option<MessageSink>,
    output_base: Option<&'s str>,
    sheet: &'s Stylesheet,
    source: &'d Document<'g>,
    /// The declarations in force, whose values are found on first use.
    globals: &'s [&'s GlobalDecl],
    params: &'s [(OwnedName, Sequence)],
    /// What globals are evaluated in: the global context item and no
    /// variables.
    base: DynamicContext<'d, 'g>,
    cache: &'s TransformCache,
    ext_docs: &'s [(Box<str>, DocId)],
    atomization: AtomizationMode,
    max_depth: usize,
    max_output_nodes: usize,
    assertions: bool,
    max_sequence_len: usize,
    /// What the instructions of nested constructors share with those
    /// around them.
    ambient: RefCell<Ambient>,
    /// Set in the bodies of variables, functions and the like, where
    /// no final results are made (XSLT 4.0 §25.2).
    temporary: Cell<bool>,
    /// The results of `xsl:result-document`.
    secondary: RefCell<Vec<(Box<str>, ResultValue<'g>)>>,
    /// Set when results go to the caller's documents, with the
    /// caller's choice of tree or items.
    delivery: Option<Option<bool>>,
    /// Whether the principal result may have any children.
    fragment: bool,
}

/// The current template rule, mode and tunnel parameters.
#[derive(Clone, Default)]
struct Ambient {
    rule: Option<ActiveTemplate>,
    mode: ModeName,
    /// What the rule was called with.
    params: Vec<(OwnedName, Sequence)>,
    tunnels: Vec<(OwnedName, Sequence)>,
}

impl<'g> XsltHost<'_, '_, 'g> {
    /// Runs `f` with another current template rule and mode.
    fn within<T>(
        &self,
        ambient: Ambient,
        f: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let outer = self.ambient.replace(ambient);
        let result = f();
        self.ambient.replace(outer);
        result
    }

    /// Runs `f` where no final results are made.
    fn temporarily<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        let outer = self.temporary.replace(true);
        let result = f();
        self.temporary.set(outer);
        result
    }
}

/// The `xsl:` system properties (XSLT 4.0 §20.4.1) and their values.
pub(crate) const SYSTEM_PROPERTIES: &[(&str, &str)] = &[
    ("version", "4.0"),
    ("vendor", "exege"),
    ("vendor-url", "https://github.com/cor-dance/exege"),
    ("product-name", "exege"),
    ("product-version", env!("CARGO_PKG_VERSION")),
    ("is-schema-aware", if cfg!(feature = "xml") { "yes" } else { "no" }),
    ("supports-serialization", "yes"),
    ("supports-backwards-compatibility", "yes"),
    ("supports-namespace-axis", "yes"),
    ("supports-streaming", "no"),
    ("supports-dynamic-evaluation", "yes"),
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
    let name = ctx.static_context().eqname(raw, "").ok_or_else(bad)?;
    let (uri, local) = (name.uri(), name.local_name());
    let value = SYSTEM_PROPERTIES
        .iter()
        .find(|(l, _)| uri == XSL_NS && *l == local)
        .map_or("", |(_, v)| v);
    Ok(Sequence::from(Atomic::string(value)))
}

impl<'g> HostFunctions<'g> for XsltHost<'_, '_, 'g> {
    fn parameter_names(
        &self,
        name: &OwnedName,
        arity: usize,
        sc: &StaticContext,
    ) -> Option<Vec<OwnedName>> {
        let f = self.sheet.function(name, arity, sc)?;
        Some(f.params.iter().take(arity).map(|p| p.name.clone()).collect())
    }

    fn variable(
        &self,
        name: &OwnedName,
        ctx: &DynamicContext<'_, 'g>,
    ) -> Option<Result<Sequence>> {
        let (name, package) =
            self.sheet.resolve(Kind::Variable, name, 0, ctx.static_context());
        let g = self.globals.iter().find(|g| {
            g.static_ctx.package == package && same_name(&g.name, &name)
        })?;
        Some(self.global(g, ctx))
    }

    fn call(
        &self,
        name: &OwnedName,
        args: &[Sequence],
        ctx: &DynamicContext<'_, 'g>,
    ) -> Option<Result<Sequence>> {
        if let ([tree], true) = (args, name.as_name().is(EXSL_NS, "node-set"))
        {
            return Some(Ok(tree.clone()));
        }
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
                (local @ ("copy-of" | "snapshot"), 0 | 1) => {
                    let one = |item: &Item| {
                        let copy = match local {
                            "copy-of" => {
                                copy_item(item, true, None, ctx, self.source)
                            }
                            _ => snapshot(item, ctx, self.source),
                        }?;
                        self.cache.record_copy(&copy, item);
                        Ok(copy)
                    };
                    return Some(match (args.first(), ctx.context_item()) {
                        (Some(items), _) => items.iter().map(one).collect(),
                        (None, Some(item)) => one(item).map(Sequence::one),
                        (None, None) => Err(Error::new(
                            ErrorCode::Xpdy0002,
                            "context item is absent",
                        )),
                    });
                }
                ("apply-templates", 1 | 2) => {
                    return Some(apply_templates_call(args, ctx, self));
                }
                ("map-for-key", 1 | 2) => {
                    return Some(self.map_for_key(args, ctx));
                }
                ("character-map", 1) => {
                    return Some(self.character_map(&args[0], ctx));
                }
                ("stream-available", 1) => {
                    let Some(arg) = args[0].first() else {
                        return Some(Ok(Sequence::from(Atomic::boolean(
                            false,
                        ))));
                    };
                    return Some(ctx.item_string(arg).map(|uri| {
                        Sequence::from(Atomic::boolean(
                            doc_node(&uri, ctx, self).is_ok(),
                        ))
                    }));
                }
                (
                    name @ ("unparsed-entity-uri"
                    | "unparsed-entity-public-id"),
                    1 | 2,
                ) => {
                    let uri = name == "unparsed-entity-uri";
                    return Some(unparsed_entity(args, uri, ctx));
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
        let key = match name.as_name().local_name() {
            "current-merge-key" => Some("key"),
            "current-merge-key-array" => Some("key array"),
            _ => None,
        }
        .filter(|_| name.as_name().uri() == FN_NS && args.is_empty());
        if let Some(key) = key {
            return Some(merge_var(key, ctx, self).ok_or_else(|| {
                Error::new(
                    ErrorCode::Xtde3510,
                    "current-merge-key() outside xsl:merge-action",
                )
            }));
        }
        let user = |uri: &str, local: &str, arity: Option<usize>| {
            let name = OwnedName::new(uri, local);
            let sc = ctx.static_context();
            let find = |n| self.sheet.function(&name, n, sc);
            let seen =
                |f: &FunctionDecl| f.visibility != Some(Visibility::Abstract);
            match arity {
                Some(n) => find(n).is_some_and(seen),
                None => (0..32).any(|n| find(n).is_some_and(seen)),
            }
        };
        if let Some(res) = static_call(name, args, ctx, &user) {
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
            let available = name.as_name().local_name() == "doc-available";
            #[cfg(not(feature = "xml"))]
            found?;
            if available {
                let yes = Sequence::from(Atomic::boolean(true));
                return found.map(|_| Ok(yes));
            }
            if found.is_none() && matches!(uri, None | Some(Err(_))) {
                return None;
            }
            return Some((|| {
                let id = match found {
                    Some((_, id)) => *id,
                    #[cfg(feature = "xml")]
                    None => {
                        let uri = uri.transpose()?.unwrap_or_default();
                        crate::xpath::eval::read_doc(&uri, ctx)?.doc_id()
                    }
                    #[cfg(not(feature = "xml"))]
                    None => unreachable!(),
                };
                let id = self.as_read(id, ctx)?;
                let root = ctx.view(id)?.document_node();
                Ok(Sequence::one(Item::Node(Node::dom(id, root))))
            })());
        }
        let func =
            self.sheet.function(name, args.len(), ctx.static_context())?;
        Some(self.eval_user_function(func, args, ctx))
    }
}

impl<'s, 'd, 'g> XsltHost<'s, 'd, 'g> {
    /// The value of a global variable or parameter, evaluated once. A
    /// global that needs its own value is circular (XSLT 4.0 §9.11).
    fn global(
        &self,
        g: &GlobalDecl,
        caller: &DynamicContext<'_, 'g>,
    ) -> Result<Sequence> {
        if let Some(value) = &g.value {
            return Ok(value.clone());
        }
        match self.cache.globals.borrow().get(&g.order) {
            Some(Some(value)) => return Ok(value.clone()),
            Some(None) => {
                return Err(Error::new(
                    ErrorCode::Xtde0640,
                    format!(
                        "${} depends on itself",
                        g.name.as_name().local_name()
                    ),
                ));
            }
            None => {}
        }
        self.cache.globals.borrow_mut().insert(g.order, None);
        let result =
            self.within(Ambient::default(), || self.global_value(g, caller));
        let mut values = self.cache.globals.borrow_mut();
        match &result {
            Ok(value) => values.insert(g.order, Some(value.clone())),
            Err(_) => values.remove(&g.order),
        };
        result
    }

    fn global_value(
        &self,
        g: &GlobalDecl,
        caller: &DynamicContext<'_, 'g>,
    ) -> Result<Sequence> {
        not_abstract(g.visibility)?;
        let package = g.static_ctx.package;
        let focus = |package: usize| match package {
            0 => self.base.clone(),
            // Only the top-level package has the global context item
            // (XSLT 4.0 §3.4.9).
            _ => self.base.without_context_item(),
        };
        let mut ctx = focus(package)
            .with_static(g.static_ctx.clone())
            .with_call_depth(caller.call_depth());
        let supplied = self
            .params
            .iter()
            .find(|(k, _)| g.is_param && same_name(k, &g.name));
        let given = self.sheet.package_params.iter().find(|(p, d)| {
            g.is_param && *p == package && same_name(&d.name, &g.name)
        });
        let ty = g.declared_type.as_ref();
        if let Some((_, value)) = supplied {
            return convert_declared(
                value.clone(),
                ty,
                &ctx,
                ErrorCode::Xtte0590,
            );
        }
        if let Some((_, ParamDecl { default: Some(v), static_ctx, .. })) =
            given
        {
            let mut from = focus(static_ctx.package)
                .with_static(static_ctx.clone())
                .with_call_depth(caller.call_depth());
            let value =
                eval_var_value(self.sheet, v, &mut from, self.source, self)?;
            return convert_declared(value, ty, &ctx, ErrorCode::Xtte0590);
        }
        let value = match &g.default {
            Some(v) => {
                eval_var_value(self.sheet, v, &mut ctx, self.source, self)?
            }
            None => Sequence::empty(),
        };
        convert_declared(value, ty, &ctx, ErrorCode::Xtte0600)
    }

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
                Some(id) => self.as_read(id, ctx)?,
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
        let key = (id, if strip { STRIP_ALL } else { STRIP_NONE });
        let rule = SpaceRule {
            test: NameTest::Wildcard,
            strip,
            precedence: 0,
            order: 0,
            static_ctx: StaticContext::new(),
        };
        self.stripped(key, &[&rule], stable, ctx)
    }

    fn stripped(
        &self,
        key: (DocId, usize),
        rules: &[&SpaceRule],
        stable: bool,
        ctx: &DynamicContext<'_, 'g>,
    ) -> Result<DocId> {
        let find = || {
            let cache = self.cache.stripped.borrow();
            cache.iter().find(|(k, _)| *k == key).map(|(_, id)| *id)
        };
        if let Some(copy) = find().filter(|_| stable) {
            return Ok(copy);
        }
        let copy = strip_document(ctx.view(key.0)?.document(), rules)?;
        let id = ctx.docs().add_created(copy);
        if stable {
            self.cache.stripped.borrow_mut().push((key, id));
        }
        Ok(id)
    }

    /// The document `id` as `xsl:strip-space` in the calling package
    /// leaves it (XSLT 4.0 §4.3).
    fn as_read(
        &self,
        id: DocId,
        ctx: &DynamicContext<'_, 'g>,
    ) -> Result<DocId> {
        let package = ctx.static_context().package;
        let rules = self.sheet.space_rules(package);
        // A copy, or a tree the transformation made, is not read again.
        let made = self.cache.stripped.borrow().iter().any(|(_, c)| *c == id);
        if made || !rules.iter().any(|r| r.strip) {
            return Ok(id);
        }
        self.stripped((id, package), &rules, true, ctx)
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
        let first = args[0].first().filter(|_| args[0].len() == 1);
        let first = first.ok_or_else(|| {
            Error::new(ErrorCode::Xpty0004, "expected key name")
        })?;
        let raw = ctx.item_string(first)?;
        let qn = match first {
            Item::Atomic(Atomic::QName(name)) => name.clone(),
            _ => parse_qname_in_sc(&raw, ctx.static_context()).map_err(
                |_| Error::new(ErrorCode::Xtde1260, "invalid key name"),
            )?,
        };
        let package = ctx.static_context().package;
        if !self.sheet.keys.iter().any(|k| {
            same_name(&k.name, &qn) && k.static_ctx.package == package
        }) {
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

    /// `fn:map-for-key`: the values of a key and the nodes they find.
    fn map_for_key(
        &self,
        args: &[Sequence],
        ctx: &DynamicContext<'_, 'g>,
    ) -> Result<Sequence> {
        let raw = args[0].first().map(|n| ctx.item_string(n));
        let raw = raw.transpose()?.unwrap_or_default();
        let bad =
            || Error::new(ErrorCode::Xtde1260, format!("unknown key {raw}"));
        let name = match args[0].first() {
            Some(Item::Atomic(Atomic::QName(name))) => name.clone(),
            _ => parse_qname_in_sc(&raw, ctx.static_context())
                .map_err(|_| bad())?,
        };
        let package = ctx.static_context().package;
        let decl = self
            .sheet
            .keys
            .iter()
            .find(|k| {
                same_name(&k.name, &name) && k.static_ctx.package == package
            })
            .ok_or_else(bad)?;
        if decl.composite
            || *decl.collation != *StaticContext::new().default_collation()
        {
            return Err(Error::new(
                ErrorCode::Xtde1260,
                "map-for-key() of a composite key or with a collation",
            ));
        }
        let top = args.get(1).and_then(|a| a.first()).cloned();
        let top = match top {
            Some(top) => Some(top),
            None => {
                let item = ctx.context_item().and_then(Item::as_node);
                let node = item.ok_or_else(|| {
                    Error::new(ErrorCode::Xpdy0002, "context item is absent")
                })?;
                let view = ctx.view(node.doc_id())?;
                let root = Node::dom(node.doc_id(), view.document_node());
                Some(Item::Node(root))
            }
        };
        let Some(Item::Node(node)) = &top else { return Err(bad()) };
        let mut map = XdmMap::new();
        let entries = self.key_entries(name.clone(), node.doc_id(), ctx)?;
        let name = Sequence::from(Atomic::QName(name));
        for (value, _) in entries.iter() {
            if map.get(value).is_some() {
                continue;
            }
            let found = self.eval_key(
                &[
                    name.clone(),
                    Sequence::from(value.clone()),
                    top.iter().cloned().collect(),
                ],
                ctx,
            )?;
            if !found.is_empty() {
                map.insert(value.clone(), found);
            }
        }
        Ok(Sequence::one(Item::Map(Rc::new(map))))
    }

    /// `fn:character-map`: the characters and strings of a declared
    /// character map.
    fn character_map(
        &self,
        name: &Sequence,
        ctx: &DynamicContext<'_, 'g>,
    ) -> Result<Sequence> {
        let Some(Item::Atomic(Atomic::QName(name))) = name.first() else {
            return Err(Error::new(
                ErrorCode::Xpty0004,
                "character-map() needs a QName",
            ));
        };
        let package = ctx.static_context().package;
        let Some(parts) = self.sheet.packages.get(package) else {
            return Ok(Sequence::empty());
        };
        let Some((_, chars)) =
            parts.character_maps.iter().find(|(n, _)| same_name(n, name))
        else {
            return Ok(Sequence::empty());
        };
        let mut map = XdmMap::new();
        for (c, s) in chars.iter() {
            map.insert(
                Atomic::string(&c.to_string()),
                Sequence::from(Atomic::string(s)),
            );
        }
        Ok(Sequence::one(Item::Map(Rc::new(map))))
    }

    fn key_entries(
        &self,
        name: OwnedName,
        doc: DocId,
        ctx: &DynamicContext<'_, 'g>,
    ) -> Result<Rc<[KeyEntry]>> {
        let keys = &self.cache.keys;
        let package = ctx.static_context().package;
        if let Some(index) = keys.borrow().iter().find(|i| {
            i.doc == doc && same_name(&i.name, &name) && i.package == package
        }) {
            return index.entries.clone().ok_or_else(|| {
                Error::new(ErrorCode::Xtde0640, "circular key dependency")
            });
        }
        let slot = keys.borrow().len();
        keys.borrow_mut().push(KeyIndex {
            name: name.clone(),
            package,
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
        for key in self.sheet.keys.iter().filter(|k| {
            same_name(&k.name, name)
                && k.static_ctx.package == ctx.static_context().package
        }) {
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

    /// Calls a function, or finds the result of an earlier call when
    /// the function has `cache="yes"` and every argument is atomic.
    fn eval_user_function(
        &self,
        func: &crate::xslt::compile::FunctionDecl,
        args: &[Sequence],
        caller: &DynamicContext<'_, 'g>,
    ) -> Result<Sequence> {
        let key = func.cache.then(|| {
            args.iter()
                .map(|arg| {
                    let mut key = String::new();
                    for item in arg.iter() {
                        let a = item.as_atomic()?;
                        key.push_str(&format!("{a:?} "));
                    }
                    Some(key)
                })
                .collect::<Option<Vec<_>>>()
        });
        let Some(Some(args_key)) = key else {
            return self.within(Ambient::default(), || {
                self.temporarily(|| self.call_function(func, args, caller))
            });
        };
        let key = (func.order, args_key);
        if let Some(v) = self.cache.results.borrow().get(&key) {
            return Ok(v.clone());
        }
        let result = self.within(Ambient::default(), || {
            self.temporarily(|| self.call_function(func, args, caller))
        })?;
        self.cache.results.borrow_mut().insert(key, result.clone());
        Ok(result)
    }

    fn call_function(
        &self,
        func: &crate::xslt::compile::FunctionDecl,
        args: &[Sequence],
        caller: &DynamicContext<'_, 'g>,
    ) -> Result<Sequence> {
        not_abstract(func.visibility)?;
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

/// Whether two names are one. Their prefixes do not matter.
fn same_name(a: &OwnedName, b: &OwnedName) -> bool {
    a.as_name() == b.as_name()
}

/// XTDE3052 for a use of an abstract component.
fn not_abstract(visibility: Option<Visibility>) -> Result<()> {
    if visibility == Some(Visibility::Abstract) {
        return Err(Error::new(
            ErrorCode::Xtde3052,
            "an abstract component has no implementation",
        ));
    }
    Ok(())
}

/// Functions the XSLT host defines, with their arities.
const XSLT_FUNCTIONS: &[(&str, &[usize])] = &[
    ("key", &[2, 3]),
    ("doc", &[1, 2]),
    ("doc-available", &[1, 2]),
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
    ("apply-templates", &[1, 2]),
    ("map-for-key", &[1, 2]),
    ("character-map", &[1]),
    ("stream-available", &[1]),
    ("type-available", &[1]),
    ("unparsed-entity-uri", &[1, 2]),
    ("unparsed-entity-public-id", &[1, 2]),
    ("current-merge-group", &[0, 1]),
    ("current-merge-key", &[0]),
    ("current-merge-key-array", &[0]),
    ("accumulator-before", &[1]),
    ("accumulator-after", &[1]),
];

/// `fn:unparsed-entity-uri` and `fn:unparsed-entity-public-id` (XSLT
/// 4.0 §20.3). Only the internal subset is known.
fn unparsed_entity(
    args: &[Sequence],
    uri: bool,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    let code = if uri { ErrorCode::Xtde1370 } else { ErrorCode::Xtde1380 };
    let absent = || Error::new(code, "the tree has no document node");
    let item = match args.get(1) {
        Some(node) => node.first(),
        None => ctx.context_item(),
    };
    let Some(Item::Node(node)) = item else { return Err(absent()) };
    let view = ctx.view(node.doc_id())?;
    let mut top = match node {
        Node::Dom { id, .. } => *id,
        Node::Namespace(ns) => ns.parent(),
    };
    while let Some(parent) = view.parent(top) {
        top = parent;
    }
    if view.kind(top) != Some(XdmNodeKind::Document) {
        return Err(absent());
    }
    let name = match args[0].first() {
        Some(name) => ctx.item_string(name)?,
        None => String::new(),
    };
    #[cfg(feature = "xml")]
    let found = view.document().doctype().and_then(|d| {
        crate::xpath::eval::library::dtd::unparsed(d.text, name.trim())
    });
    #[cfg(not(feature = "xml"))]
    let found: Option<(Option<String>, String)> = {
        let _ = name;
        None
    };
    let (public, system) = found.unwrap_or_default();
    if !uri {
        return Ok(Atomic::string(&public.unwrap_or_default()).into());
    }
    let base = crate::xpath::eval::base_uri(&view, top);
    let system = match system.as_str() {
        "" => system,
        s => crate::xpath::eval::resolve_ref(s, base.as_deref())
            .unwrap_or(system),
    };
    Ok(Atomic::AnyUri(system.into()).into())
}

/// The XSLT functions that need no transformation, so that `use-when`
/// can call them while the stylesheet is compiled: `system-property`,
/// `available-system-properties`, `function-available` and
/// `element-available`. `user` tells the stylesheet's own.
pub(crate) fn static_call(
    name: &OwnedName,
    args: &[Sequence],
    ctx: &DynamicContext<'_, '_>,
    user: &dyn Fn(&str, &str, Option<usize>) -> bool,
) -> Option<Result<Sequence>> {
    let name = name.as_name();
    if name.uri() != FN_NS {
        return None;
    }
    Some(match (name.local_name(), args.len()) {
        ("function-available", 1 | 2) => function_available(args, ctx, user),
        ("element-available", 1) => element_available(&args[0], ctx),
        ("type-available", 1) => type_available(&args[0], ctx),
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

/// Whether a function is one of XPath or XSLT, not a stylesheet's own.
pub(crate) fn is_builtin(name: &OwnedName, arity: usize) -> bool {
    let q = name.as_name();
    crate::xpath::eval::function_available(q.uri(), q.local_name(), arity)
        || q.uri() == FN_NS
            && (q.local_name() == "element-available" && arity == 1
                || XSLT_FUNCTIONS.iter().any(|(l, ns)| {
                    *l == q.local_name() && ns.contains(&arity)
                }))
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
    let name = ctx
        .static_context()
        .eqname(raw, ctx.static_context().default_element_namespace())
        .ok_or_else(bad)?;
    let (uri, local) = (name.uri(), name.local_name());
    let ok = uri == XSL_NS
        && crate::xslt::compile::XSLT_INSTRUCTIONS.contains(&local);
    Ok(Sequence::from(Atomic::boolean(ok)))
}

/// `fn:type-available`: whether a built-in type has the name.
fn type_available(
    arg: &Sequence,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    let bad = || Error::new(ErrorCode::Xtde1428, "invalid type name");
    let sc = ctx.static_context();
    let name = match arg.first().filter(|_| arg.len() == 1).ok_or_else(bad)? {
        Item::Atomic(Atomic::QName(name)) => name.clone(),
        item => {
            let raw = ctx.item_string(item)?;
            let raw = raw.trim();
            let name = parse_qname_in_sc(raw, sc).map_err(|_| bad())?;
            let local = name.as_name().local_name();
            if !crate::xpath::eval::ncname(local) {
                return Err(bad());
            }
            if raw.contains([':', '{']) {
                name
            } else {
                OwnedName::new(sc.default_element_namespace(), local)
            }
        }
    };
    let q = name.as_name();
    let known = q.uri() == "http://www.w3.org/2001/XMLSchema"
        && (matches!(
            q.local_name(),
            "anyType"
                | "anySimpleType"
                | "untyped"
                | "NMTOKENS"
                | "IDREFS"
                | "ENTITIES"
                | "error"
        ) || crate::xpath::eval::atomic_type_named(q.local_name()));
    Ok(Sequence::from(Atomic::boolean(known)))
}

/// `fn:function-available`: stylesheet functions, the functions of
/// XSLT and the built-in ones. A name that is not an EQName, or whose
/// prefix is not bound, raises XTDE1400.
fn function_available(
    args: &[Sequence],
    ctx: &DynamicContext<'_, '_>,
    user: &dyn Fn(&str, &str, Option<usize>) -> bool,
) -> Result<Sequence> {
    let bad = || Error::new(ErrorCode::Xtde1400, "invalid function name");
    let raw = match args[0].first().filter(|_| args[0].len() == 1) {
        Some(item) => ctx.item_string(item)?,
        None => return Err(bad()),
    };
    let raw = raw.trim();
    let name = ctx.static_context().eqname(raw, FN_NS).ok_or_else(bad)?;
    let (uri, local) = (name.uri(), name.local_name());
    let arity = match args.get(1).and_then(|a| a.first()) {
        Some(Item::Atomic(a)) => Some(a.to_f64()? as usize),
        _ => None,
    };
    let fits = |n: usize| arity.is_none_or(|a| a == n);
    let user = user(uri, local, arity);
    let xslt = uri == FN_NS
        && XSLT_FUNCTIONS
            .iter()
            .any(|(l, ns)| *l == local && ns.iter().any(|&n| fits(n)));
    let builtin = match arity {
        Some(n) => crate::xpath::eval::function_available(uri, local, n),
        None => (0..=16)
            .any(|n| crate::xpath::eval::function_available(uri, local, n)),
    };
    let node_set = name.is(EXSL_NS, "node-set") && fits(1);
    Ok(Sequence::from(Atomic::boolean(user || xslt || builtin || node_set)))
}

fn parse_qname_in_sc(raw: &str, sc: &StaticContext) -> Result<OwnedName> {
    let raw = raw.trim();
    let name = sc.eqname(raw, "").ok_or_else(|| {
        Error::new(ErrorCode::Xpst0081, format!("invalid name '{raw}'"))
    })?;
    Ok(name.to_owned())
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
/// Stores a result tree. It may have any number of children.
fn tree_result<'g>(
    output: &mut OutputProperties,
    doc: Document<'g>,
    detached: Detached,
    docs: &DocSet<'_, 'g>,
    uri: Option<&str>,
) -> Sequence {
    let root = doc.document_node();
    let id = docs.store_detached(doc, true, uri, detached);
    output.text_doc = Some(id);
    Sequence::from(Node::dom(id, root))
}

/// The values of JNodes, or `None` when there are none. They cannot
/// stand among other items.
fn jvalues(
    items: &Sequence,
    code: ErrorCode,
) -> Result<Option<Vec<Sequence>>> {
    let values: Vec<_> = items
        .iter()
        .filter_map(|i| match i {
            Item::JNode(n) => Some(n.value().clone()),
            _ => None,
        })
        .collect();
    if values.is_empty() {
        return Ok(None);
    }
    if values.len() != items.len() {
        return Err(Error::new(code, "JNodes among other items"));
    }
    Ok(Some(values))
}

fn fragment_root(doc: &mut Document<'_>) -> Result<NodeId> {
    let root = doc.new_element("_exege_fragment")?;
    doc.set_root(root)?;
    Ok(root)
}

/// The separator for [`ResultBuilder`]. A list of items has its own when
/// it is serialized, and a document without a fragment holds no text.
fn separator(
    output: &OutputProperties,
    raw: bool,
    fragment: bool,
) -> Option<Box<str>> {
    let text = output.get("item-separator")?;
    (!raw && fragment).then(|| text.into())
}

struct Frame {
    id: NodeId,
    is_doc: bool,
    last_atomic: bool,
    has_child: bool,
    /// Whether child elements inherit this one's namespaces.
    inherit: bool,
}

// A sequence constructor interleaves constructed nodes with arbitrary
// XDM items. Keep each insertion point until the tree is complete.
#[derive(Default)]
struct RawSequence(Vec<(Option<NodeId>, Sequence)>);

impl RawSequence {
    fn finish<'g>(
        self,
        output: Option<&mut OutputProperties>,
        mut doc: Document<'g>,
        detached: Detached,
        docs: &DocSet<'_, 'g>,
        base: Option<&str>,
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
        let doc_id = (!nodes.is_empty())
            .then(|| docs.store_detached(doc, false, base, detached));
        if let Some(output) = output {
            output.text_doc = doc_id;
        }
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
    sequence_root: bool,
    raw: Option<RawSequence>,
    /// The `item-separator` of a result that is built as a tree, which
    /// goes between the children of the document.
    separator: Option<Box<str>>,
    node_count: usize,
    max_nodes: usize,
    /// The types of the nodes, and the elements that do not inherit
    /// their parent's namespaces.
    made: Detached,
    /// Whether copied nodes keep their types.
    keep_types: bool,
    text_modes: BTreeMap<NodeId, TextMode>,
    /// Whether copied elements keep the namespaces their names do not
    /// use.
    preserve: bool,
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

    /// Starts a child of the current node, after the item separator
    /// when it is an item of the result.
    fn start_child(&mut self) -> Result<()> {
        if self.stack.len() == 1 && self.current().has_child {
            if let Some(text) = self.separator.clone() {
                self.charge_node()?;
                let node = self.dst.new_text(&text);
                self.dst.append_child(self.stack[0].id, node)?;
            }
        }
        self.charge_node()
    }

    fn open_element(&mut self, name: OwnedName) -> Result<NodeId> {
        self.start_child()?;
        let el = self.dst.new_element(name.as_name())?;
        let parent_id = self.current().id;
        if parent_id == self.dst.document_node() {
            self.dst.set_root(el)?;
        } else {
            self.dst.append_child(parent_id, el)?;
        }
        self.current_mut().last_atomic = false;
        self.current_mut().has_child = true;
        if !self.current().inherit {
            self.made.isolated.push(el);
            let own = self.dst.name(el).map(|n| {
                (n.prefix().map(str::to_string), n.uri().to_string())
            });
            if let Some((prefix, uri)) = own.filter(|(_, u)| !u.is_empty()) {
                let _ = self.dst.declare_ns(el, prefix.as_deref(), &uri);
            }
        }
        self.stack.push(Frame {
            id: el,
            is_doc: false,
            last_atomic: false,
            has_child: false,
            inherit: true,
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
        self.start_child()?;
        let node = self.dst.new_text(text);
        self.dst.append_child(parent_id, node)?;
        self.current_mut().last_atomic = false;
        self.current_mut().has_child = true;
        Ok(())
    }

    fn emit_atomic(&mut self, a: &Atomic) -> Result<()> {
        let separated = self.separator.is_some() && self.stack.len() == 1;
        if self.current().last_atomic && !separated {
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
        self.start_child()?;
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
        // It may replace an attribute that had a type.
        if let Some(id) = self.dst.attribute_node(parent_id, name.as_name()) {
            self.made.strip_types(self.dst, id);
        }
        Ok(())
    }

    /// Copies an attribute of another tree.
    fn copy_attribute(
        &mut self,
        view: &TreeView<'_, 'g>,
        id: NodeId,
    ) -> Result<()> {
        let Some(name) = view.node_name(id).map(|n| n.to_owned()) else {
            return Ok(());
        };
        let value = match view.exi_value(id) {
            Some(v) => v.to_owned(),
            None => {
                exi::OwnedValue::Str(view.string_value(id).into_boxed_str())
            }
        };
        self.emit_attribute(name.clone(), value)?;
        let parent = self.current().id;
        let copy = self.dst.attribute_node(parent, name.as_name());
        if let Some(copy) = copy.filter(|_| self.keep_types) {
            self.made.copy_types(view, id, self.dst, copy, false);
        }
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
        self.charge_node()?;
        if self.dst.search_ns(el, prefix) == Some(uri) {
            return Ok(());
        }
        let (el_uri, el_prefix) = match self.dst.name(el) {
            Some(n) => (n.uri().to_string(), n.prefix().map(str::to_string)),
            None => (String::new(), None),
        };
        if prefix.is_none() && el_uri.is_empty() {
            return Err(Error::new(
                ErrorCode::Xtde0440,
                "default namespace on an element in no namespace",
            ));
        }
        if el_prefix.as_deref() == prefix && el_uri != uri {
            // The namespace node keeps its prefix, and the element gets
            // another (§5.7.3).
            let local = self.dst.name(el).map(|n| n.local_name().to_string());
            let free = (0..)
                .map(|i| format!("ns{i}"))
                .find(|p| self.dst.search_ns(el, Some(p)).is_none());
            if let (Some(local), Some(p)) = (local, free) {
                let name = OwnedName::new(&el_uri, &local).with_prefix(&p);
                self.dst.rename(el, name.as_name())?;
            }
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
        self.start_child()?;
        let node = self.dst.new_comment(text);
        let parent = self.current().id;
        self.dst.append_child(parent, node)?;
        self.current_mut().last_atomic = false;
        self.current_mut().has_child = true;
        Ok(())
    }

    fn emit_pi(&mut self, target: &str, data: &str) -> Result<()> {
        self.start_child()?;
        let node = self.dst.new_pi(target, data);
        let parent = self.current().id;
        self.dst.append_child(parent, node)?;
        self.current_mut().last_atomic = false;
        self.current_mut().has_child = true;
        Ok(())
    }

    /// Copies a node of another tree, with the namespaces in scope
    /// there.
    fn import_subtree(
        &mut self,
        view: &TreeView<'_, 'g>,
        id: NodeId,
    ) -> Result<()> {
        self.start_child()?;
        let parent = self.current().id;
        let isolate = !self.current().inherit;
        let mut graft = Graft {
            dst: self.dst,
            made: &mut self.made,
            preserve: self.preserve,
        };
        let copy = graft.copy(view, id, Some(parent), isolate)?;
        if self.keep_types {
            self.made.copy_types(view, id, self.dst, copy, true);
        }
        self.current_mut().last_atomic = false;
        self.current_mut().has_child = true;
        Ok(())
    }

    /// Opens a copy of an element without its attributes and children.
    fn open_copy(
        &mut self,
        view: &TreeView<'_, 'g>,
        id: NodeId,
        namespaces: bool,
    ) -> Result<NodeId> {
        let name = view
            .node_name(id)
            .map_or_else(|| OwnedName::new("", "element"), |n| n.to_owned());
        let el = self.open_element(name)?;
        if namespaces {
            let isolate = self.made.isolated.contains(&el);
            Graft { dst: self.dst, made: &mut self.made, preserve: true }
                .declare(view, id, el, isolate)?;
        }
        Ok(el)
    }

    /// Whether nothing has been written.
    fn is_empty(&self) -> bool {
        let root = self.stack[0].id;
        self.dst.first_child(root).is_none()
            && self.dst.attributes(root).next().is_none()
            && self.raw.as_ref().is_none_or(|parts| {
                parts.0.iter().all(|(_, items)| items.is_empty())
            })
    }

    /// The tree's types and the elements that inherit no namespaces,
    /// for the document the tree becomes part of.
    fn detached(&mut self) -> Detached {
        core::mem::take(&mut self.made)
    }
}

/// Copies nodes into `dst` (XSLT 4.0 §11.9).
struct Graft<'r, 'g> {
    dst: &'r mut Document<'g>,
    /// Knows the elements that do not inherit their parent's namespaces.
    made: &'r mut Detached,
    /// Whether all namespaces are copied, or only those that names use.
    preserve: bool,
}

impl<'g> Graft<'_, 'g> {
    /// Copies the tree at `id` to the end of `parent`.
    fn copy(
        &mut self,
        view: &TreeView<'_, 'g>,
        id: NodeId,
        parent: Option<NodeId>,
        isolate: bool,
    ) -> Result<NodeId> {
        let element = view.kind(id) == Some(XdmNodeKind::Element);
        // The DOM's own copy knows nothing of isolated elements.
        let whole = !element || self.preserve && !view.has_isolated();
        let src = view.document();
        let copy = if whole {
            self.dst.import(src, id, true)?
        } else if self.preserve {
            self.dst.import(src, id, false)?
        } else {
            let name = src.name(id).map_or_else(
                || OwnedName::new("", "element"),
                |n| n.to_owned(),
            );
            let el = self.dst.new_element(name.as_name())?;
            // Without this the DOM could choose another prefix that
            // has the same namespace.
            let q = name.as_name();
            let known = parent.is_some_and(|p| {
                self.dst.kind(p) == exi::dom::NodeKind::Element
                    && self.dst.search_ns(p, q.prefix()) == Some(q.uri())
            });
            let named = !q.uri().is_empty() && q.prefix() != Some("xml");
            if named && (!known || isolate) {
                self.dst.declare_ns(el, q.prefix(), q.uri())?;
            }
            for a in view.attributes(id) {
                let Some(name) = src.name(a) else { continue };
                let value = src.value(a).map_or_else(
                    || exi::OwnedValue::Str(src.content(a).into_boxed_str()),
                    |v| v.to_owned(),
                );
                self.dst.set_attribute_value(
                    el,
                    name.to_owned().as_name(),
                    value,
                )?;
            }
            el
        };
        if let Some(parent) = parent {
            if parent == self.dst.document_node() && element {
                self.dst.set_root(copy)?;
            } else {
                self.dst.append_child(parent, copy)?;
            }
        }
        if element && isolate {
            self.made.isolated.push(copy);
        }
        if element && self.preserve {
            self.declare(view, id, copy, isolate)?;
        }
        if !whole {
            for child in src.children(id) {
                self.copy(view, child, Some(copy), view.isolated(child))?;
            }
        }
        Ok(copy)
    }

    /// Declares on `el` the namespaces in scope for `id`.
    fn declare(
        &mut self,
        view: &TreeView<'_, 'g>,
        id: NodeId,
        el: NodeId,
        isolate: bool,
    ) -> Result<()> {
        for ns in view.namespace_nodes(id) {
            let prefix = ns.prefix();
            if prefix == Some("xml") {
                continue;
            }
            let own = self
                .dst
                .namespaces(el)
                .iter()
                .any(|(p, u)| *p == prefix && *u == ns.uri());
            let known = own
                || !isolate
                    && self.dst.search_ns(el, prefix) == Some(ns.uri());
            if !known {
                // A prefix the copy's name took stays as it is.
                let _ = self.dst.declare_ns(el, prefix, ns.uri());
            }
        }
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
        let target = match item.as_node().and_then(Node::as_dom) {
            Some((doc, id)) => ctx.view(doc)?.node_name(id),
            None => None,
        };
        for i in self.sheet.template_index.candidates(target) {
            let tmpl = &self.sheet.templates[i];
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

    #[allow(clippy::too_many_arguments)]
    fn apply_templates(
        &mut self,
        items: &[Item],
        separator: Option<&str>,
        mode: &ModeName,
        passed_params: &[(OwnedName, Sequence)],
        tunnel_params: &[(OwnedName, Sequence)],
        ctx: &DynamicContext<'d, 'g>,
        builder: &mut ResultBuilder<'_, 'g>,
    ) -> Result<()> {
        let typed = self.sheet.mode_property(mode, "typed") == Some("yes");
        let size = items.len();
        for (idx, item) in items.iter().enumerate() {
            if let Some(text) = separator.filter(|_| idx > 0) {
                builder.emit_text(text)?;
            }
            if typed && ctx.atomization() == AtomizationMode::Untyped {
                if let Item::Node(Node::Dom { doc, id }) = item {
                    if matches!(
                        ctx.view(*doc)?.kind(*id),
                        Some(XdmNodeKind::Element | XdmNodeKind::Attribute)
                    ) {
                        return Err(Error::new(
                            ErrorCode::Xtte3100,
                            "typed mode received an untyped node",
                        ));
                    }
                }
            }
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
                self.builtin_item(
                    item,
                    mode,
                    passed_params,
                    tunnel_params,
                    &focus,
                    builder,
                )?;
            }
        }
        Ok(())
    }

    /// Applies the built-in rule. It passes its parameters on (XSLT 4.0
    /// §6.9).
    #[allow(clippy::too_many_arguments)]
    fn builtin_item(
        &mut self,
        item: &Item,
        mode: &ModeName,
        params: &[(OwnedName, Sequence)],
        tunnel_params: &[(OwnedName, Sequence)],
        ctx: &DynamicContext<'d, 'g>,
        builder: &mut ResultBuilder<'_, 'g>,
    ) -> Result<()> {
        if let Item::Node(node) = item {
            return self.run_builtin(
                node,
                mode,
                params,
                tunnel_params,
                ctx,
                builder,
            );
        }
        let rule = self.builtin_rule(mode)?;
        let children = match (item, rule) {
            (
                Item::Atomic(a),
                OnNoMatch::ShallowCopy | OnNoMatch::DeepCopy,
            ) => return builder.emit_atomic(a),
            (Item::Atomic(a), OnNoMatch::TextOnlyCopy) => {
                return builder.emit_text(&a.to_xpath_string());
            }
            (Item::JNode(n), OnNoMatch::ShallowCopy) => {
                return self.copy_jnode(
                    n,
                    None,
                    params,
                    ctx,
                    mode,
                    tunnel_params,
                    builder,
                );
            }
            (_, OnNoMatch::ShallowCopy | OnNoMatch::DeepCopy) => {
                return self.emit_items(
                    &Sequence::one(item.clone()),
                    ctx,
                    mode,
                    tunnel_params,
                    builder,
                );
            }
            (Item::JNode(n), OnNoMatch::TextOnlyCopy) => JNode::children(n),
            (Item::JNode(n), OnNoMatch::DeepSkip) if n.parent().is_none() => {
                JNode::children(n)
            }
            _ => Vec::new(),
        };
        let mut items: Vec<_> =
            children.into_iter().map(Item::JNode).collect();
        if let (
            Item::Array(a),
            OnNoMatch::TextOnlyCopy | OnNoMatch::ShallowSkip,
        ) = (item, rule)
        {
            items =
                a.members().iter().flat_map(|m| m.iter().cloned()).collect();
        }
        self.apply_templates(
            &items,
            None,
            mode,
            params,
            tunnel_params,
            ctx,
            builder,
        )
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
        not_abstract(tmpl.visibility)?;
        self.depth += 1;
        self.active_templates.push(active);
        let host = self.host;
        let ambient = Ambient {
            rule: active,
            mode: mode.clone(),
            params: passed_params.to_vec(),
            tunnels: tunnel_params.to_vec(),
        };
        let res = host.within(ambient, || {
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
        });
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

    #[allow(clippy::too_many_arguments)]
    fn run_builtin(
        &mut self,
        node: &Node,
        mode: &ModeName,
        params: &[(OwnedName, Sequence)],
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
        let namespaces =
            self.sheet.mode_property(mode, "copy-namespaces") != Some("no");
        if rule == OnNoMatch::DeepCopy && (document || element) {
            let old = core::mem::replace(&mut builder.preserve, namespaces);
            let result = if document {
                view.children(*id)
                    .into_iter()
                    .try_for_each(|child| builder.import_subtree(&view, child))
            } else {
                builder.import_subtree(&view, *id)
            };
            builder.preserve = old;
            return result;
        }
        if !document && !element {
            if matches!(rule, OnNoMatch::DeepCopy | OnNoMatch::ShallowCopy) {
                return self.exec_copy(
                    &Item::Node(node.clone()),
                    &[],
                    &[],
                    true,
                    &PRESERVE,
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
            builder.open_copy(&view, *id, namespaces)?;
        }
        let item = |c| Item::from(Node::dom(*doc, c));
        if element
            && matches!(rule, OnNoMatch::ShallowCopy | OnNoMatch::ShallowSkip)
        {
            let attrs: Vec<_> =
                view.attributes(*id).into_iter().map(item).collect();
            self.apply_templates(
                &attrs,
                None,
                mode,
                params,
                tunnel_params,
                ctx,
                builder,
            )?;
        }
        let children: Vec<_> =
            view.children(*id).into_iter().map(item).collect();
        self.apply_templates(
            &children,
            None,
            mode,
            params,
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
                    validation,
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
                    validate_node(
                        builder.dst,
                        &mut builder.made,
                        el,
                        validation,
                        true,
                        self.host,
                    )?;
                }
                Instruction::ValueOf {
                    cdata,
                    disable_escaping,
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
                        let seq = match seq.first() {
                            // As in XSLT 1.0 (XSLT 4.0 §11.4.3).
                            Some(first)
                                if separator.is_none()
                                    && static_ctx.is_compat() =>
                            {
                                Sequence::one(first.clone())
                            }
                            _ => seq,
                        };
                        join_seq(&seq, &sep, &ictx)?
                    } else {
                        let sep = match separator {
                            Some(avt) => {
                                avt.evaluate_with_host(&ictx, self.host)?
                            }
                            None => String::new(),
                        };
                        self.eval_body_text(body, &ictx, &sep)?
                    };
                    // §11.4.3: even cdata="no" takes precedence.
                    let unescaped = *disable_escaping && cdata.is_none();
                    let cdata = match cdata {
                        Some(avt) => super::compile::parse_xsl_bool(
                            &avt.evaluate_with_host(&ictx, self.host)?,
                            "cdata",
                        )?,
                        None => false,
                    };
                    builder.emit_text(&text)?;
                    if !text.is_empty() && (cdata || unescaped) {
                        let mode = if cdata {
                            TextMode::Cdata
                        } else {
                            TextMode::Unescaped
                        };
                        if let Some(id) =
                            builder.dst.last_child(builder.current().id)
                        {
                            builder.text_modes.insert(id, mode);
                        }
                    }
                }
                Instruction::ApplyTemplates {
                    separator,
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
                            Some(Item::JNode(n)) => JNode::children(n)
                                .into_iter()
                                .map(Item::JNode)
                                .collect(),
                            Some(i @ (Item::Map(_) | Item::Array(_))) => {
                                let root =
                                    JNode::root(Sequence::one(i.clone()));
                                JNode::children(&root)
                                    .into_iter()
                                    .map(Item::JNode)
                                    .collect()
                            }
                            _ => {
                                return Err(Error::new(
                                    ErrorCode::Xtte0510,
                                    "apply-templates requires a context node",
                                ));
                            }
                        },
                    };
                    sort_items(&mut items, sorts, &local_ctx, self.host)?;
                    let separator = iteration_separator(
                        separator.as_ref(),
                        items.len(),
                        &ictx,
                        self.host,
                    )?;
                    let (params, new_tunnels) =
                        self.eval_params(with_params, &mut local_ctx)?;
                    let eff_tunnels =
                        merge_params(tunnel_params, &new_tunnels);
                    let eff_mode = &match target_mode {
                        ModeName::Current => mode.clone(),
                        other => self.sheet.mode(static_ctx.package, other),
                    };
                    self.apply_templates(
                        &items,
                        separator.as_deref(),
                        eff_mode,
                        &params,
                        &eff_tunnels,
                        &local_ctx,
                        builder,
                    )?;
                }
                Instruction::ApplyImports {
                    with_params, implicit, ..
                }
                | Instruction::NextMatch { with_params, implicit, .. } => {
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
                    let (mut params, new_tunnels) =
                        self.eval_params(with_params, &mut local_ctx)?;
                    if *implicit {
                        let ambient = self.host.ambient.borrow();
                        params = merge_params(&ambient.params, &params);
                    }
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
                            &params,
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
                    static_ctx,
                } => {
                    let tmpl = match (
                        self.sheet.named_template(name, static_ctx),
                        fallback,
                    ) {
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
                Instruction::ForEach {
                    select,
                    separator,
                    sorts,
                    body,
                    static_ctx,
                } => {
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    let mut items: Vec<Item> = select
                        .evaluate_with_host(&ictx, self.host)?
                        .into_iter()
                        .collect();
                    sort_items(&mut items, sorts, &local_ctx, self.host)?;
                    let separator = iteration_separator(
                        separator.as_ref(),
                        items.len(),
                        &ictx,
                        self.host,
                    )?;
                    let size = items.len();
                    for (idx, item) in items.into_iter().enumerate() {
                        if let Some(text) =
                            separator.as_deref().filter(|_| idx > 0)
                        {
                            builder.emit_text(text)?;
                        }
                        let fctx = local_ctx
                            .with_focus(item.clone(), idx + 1, size)
                            .with_current_item(item);
                        self.active_templates.push(None);
                        let host = self.host;
                        let ambient = Ambient {
                            rule: None,
                            ..host.ambient.borrow().clone()
                        };
                        let result = host.within(ambient, || {
                            self.exec_body(
                                body,
                                &fctx,
                                mode,
                                tunnel_params,
                                builder,
                            )
                        });
                        self.active_templates.pop();
                        result?;
                    }
                }
                Instruction::ForEachGroup {
                    select,
                    spec,
                    composite,
                    collation,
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
                        *composite,
                        collation.as_ref(),
                        &ictx,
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
                    lang,
                    ordinal,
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
                    let mut nums = number::compute(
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
                        number::shift(&mut nums, &starts)?;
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
                    if let Some(lang) = lang {
                        number::check_language(
                            &lang.evaluate_with_host(&ictx, self.host)?,
                            ErrorCode::Xtde0030,
                        )?;
                    }
                    let ordinal = match ordinal {
                        Some(avt) => {
                            avt.evaluate_with_host(&ictx, self.host)?
                        }
                        None => String::new(),
                    };
                    let picture =
                        format.evaluate_with_host(&ictx, self.host)?;
                    builder.emit_text(&number::format(
                        &nums,
                        &picture,
                        group,
                        !ordinal.is_empty() && !ordinal.contains("cardinal"),
                    ))?;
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
                Instruction::NoInherit => {
                    builder.current_mut().inherit = false;
                }
                Instruction::Copy {
                    select,
                    use_attribute_sets,
                    validation,
                    body,
                    namespaces,
                    static_ctx,
                } => {
                    let selected;
                    let (item, cctx) = match select {
                        Some(select) => {
                            let ictx = local_ctx
                                .clone()
                                .with_static(static_ctx.clone());
                            let seq =
                                select.evaluate_with_host(&ictx, self.host)?;
                            if seq.len() > 1 {
                                return Err(Error::new(
                                    ErrorCode::Xtte3180,
                                    "xsl:copy selects several items",
                                ));
                            }
                            let Some(item) = seq.first().cloned() else {
                                continue;
                            };
                            selected = local_ctx
                                .with_focus(item.clone(), 1, 1)
                                .with_current_item(item.clone());
                            (item, &selected)
                        }
                        None => {
                            let item = local_ctx.context_item().cloned();
                            let item = item.ok_or_else(|| {
                                Error::new(
                                    ErrorCode::Xtte0945,
                                    "xsl:copy has no context item",
                                )
                            })?;
                            (item, &local_ctx)
                        }
                    };
                    // With select, there is no current template rule.
                    let host = self.host;
                    let mut ambient = host.ambient.borrow().clone();
                    if select.is_some() {
                        ambient.rule = None;
                        self.active_templates.push(None);
                    }
                    let result = host.within(ambient, || {
                        self.exec_copy(
                            &item,
                            use_attribute_sets,
                            body,
                            *namespaces,
                            validation,
                            cctx,
                            mode,
                            tunnel_params,
                            builder,
                        )
                    });
                    if select.is_some() {
                        self.active_templates.pop();
                    }
                    result?;
                }
                Instruction::CopyOf {
                    select,
                    namespaces,
                    validation,
                    static_ctx,
                    accumulators,
                } => {
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    let seq = select.evaluate_with_host(&ictx, self.host)?;
                    if checked(validation)
                        || builder.stack.len() == 1 && builder.raw.is_some()
                    {
                        let seq = self.copy_items(
                            &seq,
                            *namespaces,
                            *accumulators,
                            validation,
                            &ictx,
                            builder,
                        )?;
                        self.emit_items(
                            &seq,
                            &ictx,
                            mode,
                            tunnel_params,
                            builder,
                        )?;
                    } else {
                        let keep = validation.validation
                            == Some(Validation::Preserve);
                        let (ns, types) =
                            (builder.preserve, builder.keep_types);
                        builder.preserve = *namespaces;
                        builder.keep_types = keep;
                        let result = self.emit_items(
                            &seq,
                            &ictx,
                            mode,
                            tunnel_params,
                            builder,
                        );
                        builder.preserve = ns;
                        builder.keep_types = types;
                        result?;
                    }
                }
                Instruction::Sequence { select, static_ctx } => {
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    let seq = select.evaluate_with_host(&ictx, self.host)?;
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
                | Instruction::Record { .. }
                | Instruction::Evaluate(_)
                | Instruction::Array(_)
                | Instruction::ArrayMember { .. }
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
                Instruction::Document(body, validation) => {
                    self.emit_document(
                        body,
                        validation,
                        &local_ctx,
                        mode,
                        tunnel_params,
                        builder,
                    )?;
                }
                Instruction::SourceDocument {
                    accumulators,
                    href,
                    validation,
                    body,
                    static_ctx,
                } => {
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    let uri = href.evaluate_with_host(&ictx, self.host)?;
                    let node = source_document(
                        &uri,
                        accumulators,
                        validation,
                        &ictx,
                        self.host,
                    )?;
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
                    default_ns,
                    name,
                    namespace,
                    use_attribute_sets,
                    validation,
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
                        Some(default_ns),
                        static_ctx,
                    )?;
                    let el = builder.open_element(qname)?;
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
                    validate_node(
                        builder.dst,
                        &mut builder.made,
                        el,
                        validation,
                        true,
                        self.host,
                    )?;
                }
                Instruction::Attribute {
                    separator,
                    name,
                    namespace,
                    select,
                    validation,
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
                        None,
                        static_ctx,
                    )?;
                    let sep = match separator {
                        Some(avt) => {
                            avt.evaluate_with_host(&ictx, self.host)?
                        }
                        None if select.is_some() => " ".to_string(),
                        None => String::new(),
                    };
                    let val = if let Some(sel) = select {
                        join_seq(
                            &sel.evaluate_with_host(&ictx, self.host)?,
                            &sep,
                            &ictx,
                        )?
                    } else {
                        self.eval_body_text(body, &ictx, &sep)?
                    };
                    let parent = builder.current().id;
                    builder.emit_attribute(
                        qname.clone(),
                        exi::OwnedValue::Str(val.into_boxed_str()),
                    )?;
                    if let Some(id) =
                        builder.dst.attribute_node(parent, qname.as_name())
                    {
                        validate_node(
                            builder.dst,
                            &mut builder.made,
                            id,
                            validation,
                            true,
                            self.host,
                        )?;
                    }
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
                        self.eval_body_text(body, &ictx, " ")?
                    };
                    let mut safe = String::with_capacity(text.len());
                    for c in text.chars() {
                        if c == '-' && safe.ends_with('-') {
                            safe.push(' ');
                        }
                        safe.push(c);
                    }
                    if safe.ends_with('-') {
                        safe.push(' ');
                    }
                    builder.emit_comment(&safe)?;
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
                        self.eval_body_text(body, &ictx, " ")?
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
                    let data =
                        data.trim_start_matches([' ', '\t', '\n', '\r']);
                    builder.emit_pi(target, &data.replace("?>", "? >"))?;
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
                Instruction::Try { body, catches, .. } => {
                    // The body is built apart, so that nothing is left
                    // of it after an error.
                    let results = self.host.secondary.borrow().len();
                    let result = self.capture_body(
                        body,
                        &local_ctx,
                        mode,
                        tunnel_params,
                        builder.max_nodes.saturating_sub(builder.node_count),
                    );
                    let result = result.and_then(|seq| {
                        self.emit_items(
                            &seq,
                            &local_ctx,
                            mode,
                            tunnel_params,
                            builder,
                        )
                    });
                    if let Err(e) = result {
                        let Some(clause) = catching(catches, &e) else {
                            return Err(e);
                        };
                        self.host.secondary.borrow_mut().truncate(results);
                        let cctx = catch_context(&local_ctx, &e)
                            .with_static(clause.static_ctx.clone());
                        self.exec_body(
                            &clause.body,
                            &cctx,
                            mode,
                            tunnel_params,
                            builder,
                        )?;
                    }
                }
                Instruction::Assert { test, message, static_ctx } => {
                    if !self.host.assertions {
                        continue;
                    }
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    // An error in the test is a failure as well.
                    let holds = test
                        .evaluate_with_host(&ictx, self.host)
                        .and_then(|v| v.effective_boolean_value())
                        .unwrap_or(false);
                    if !holds {
                        self.exec_body(
                            core::slice::from_ref(message),
                            &local_ctx,
                            mode,
                            tunnel_params,
                            builder,
                        )?;
                    }
                }
                Instruction::Message {
                    select,
                    body,
                    terminate,
                    error_code,
                    static_ctx,
                } => {
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    let mut value = eval_seq_body(
                        body,
                        &mut local_ctx.clone(),
                        self.host,
                    )?;
                    if let Some(sel) = select {
                        value = sel
                            .evaluate_with_host(&ictx, self.host)?
                            .concat(value);
                    }
                    let term =
                        terminate.evaluate_with_host(&ictx, self.host)?;
                    let term = match term.trim() {
                        "yes" | "true" | "1" => true,
                        "no" | "false" | "0" => false,
                        _ => {
                            return Err(Error::new(
                                ErrorCode::Xtde0030,
                                "invalid terminate value",
                            ));
                        }
                    };
                    if let Some(MessageSink(sink)) = &self.host.messages {
                        sink.message(&message_xml(&value, &ictx), term);
                    }
                    if term {
                        let mut text = String::new();
                        for item in value.iter() {
                            text.push_str(
                                &ictx.item_string(item).unwrap_or_default(),
                            );
                        }
                        return Err(match error_code {
                            Some(code) => {
                                let code =
                                    code.evaluate_with_host(&ictx, self.host)?;
                                let q = parse_qname_in_sc(&code, static_ctx)
                                    .unwrap_or_else(|_| {
                                        OwnedName::new(ERR_NS, "XTMM9000")
                                    });
                                let q = q.as_name();
                                Error::named(q.uri(), q.local_name(), text)
                            }
                            None => Error::new(ErrorCode::Xtmm9000, text),
                        });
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
                    let re = crate::xpath::regex::Regex::compile(&pat, &fl)
                        .map_err(|e| match e.code() {
                            ErrorCode::Forx0001 => {
                                Error::new(ErrorCode::Xtde1145, e.to_string())
                            }
                            ErrorCode::Forx0002 => {
                                Error::new(ErrorCode::Xtde1140, e.to_string())
                            }
                            _ => e,
                        })?;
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
                Instruction::ResultDocument {
                    href,
                    format,
                    params,
                    use_maps,
                    validation,
                    body,
                    static_ctx,
                } => {
                    let ictx =
                        local_ctx.clone().with_static(static_ctx.clone());
                    let uri = href.evaluate_with_host(&ictx, self.host)?;
                    if local_ctx.output_uri.is_none() {
                        return Err(Error::new(
                            ErrorCode::Xtde1480,
                            "result-document in temporary output state",
                        ));
                    }
                    let mut output = self.result_output(
                        format.as_ref(),
                        params,
                        use_maps,
                        &ictx,
                    )?;
                    let resolve = |s: &str| {
                        crate::xpath::eval::resolve_ref(
                            s,
                            self.host.output_base,
                        )
                        .unwrap_or_else(|_| s.to_string())
                    };
                    if self.host.temporary.get() {
                        return Err(Error::new(
                            ErrorCode::Xtde1480,
                            "xsl:result-document in a temporary tree",
                        ));
                    }
                    let absolute = resolve(&uri);
                    let duplicate = || {
                        Error::new(ErrorCode::Xtde1490, "duplicate result URI")
                    };
                    if self
                        .host
                        .secondary
                        .borrow()
                        .iter()
                        .any(|(key, _)| resolve(key) == absolute)
                    {
                        return Err(duplicate());
                    }
                    let mut output_ctx = local_ctx.clone();
                    output_ctx.output_uri =
                        Some(Some(Rc::from(absolute.as_str())));
                    let mut sec_doc = Document::new(self.source.strings());
                    let raw = self.host.delivery.is_some_and(|tree| {
                        !tree.unwrap_or_else(|| output.build_tree())
                    });
                    let principal =
                        self.host.fragment && absolute == resolve("");
                    let doc_node = if self.host.delivery.is_some() || principal
                    {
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
                            inherit: true,
                        }],
                        sequence_root: raw,
                        raw: raw.then(RawSequence::default),
                        separator: separator(
                            &output,
                            raw,
                            self.host.delivery.is_some() || principal,
                        ),
                        node_count: 0,
                        made: Detached::default(),
                        keep_types: true,
                        text_modes: BTreeMap::new(),
                        preserve: true,
                        max_nodes: rem,
                    };
                    self.exec_body(
                        body,
                        &output_ctx,
                        mode,
                        tunnel_params,
                        &mut sec_builder,
                    )?;
                    validate_tree(
                        sec_builder.dst,
                        &mut sec_builder.made,
                        doc_node,
                        validation,
                        self.host,
                    )?;
                    if self
                        .host
                        .secondary
                        .borrow()
                        .iter()
                        .any(|(key, _)| resolve(key) == absolute)
                    {
                        return Err(duplicate());
                    }
                    builder.node_count = builder
                        .node_count
                        .saturating_add(sec_builder.node_count);
                    output.text_modes =
                        core::mem::take(&mut sec_builder.text_modes);
                    let detached = sec_builder.detached();
                    let value = match sec_builder.raw.take() {
                        Some(parts) => Output::Raw(parts.finish(
                            Some(&mut output),
                            sec_doc,
                            detached,
                            output_ctx.docs(),
                            output_ctx.static_context().base_uri(),
                            self.host.max_sequence_len,
                        )?),
                        None if self.host.delivery.is_some() => {
                            Output::Raw(tree_result(
                                &mut output,
                                sec_doc,
                                detached,
                                output_ctx.docs(),
                                Some(&absolute),
                            ))
                        }
                        None => Output::Document(sec_doc),
                    };
                    self.host.secondary.borrow_mut().push((
                        uri.into_boxed_str(),
                        ResultValue { value, output },
                    ));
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
            // xsl:original is another set than the one it stands in.
            if !name.as_name().is(XSL_NS, "original")
                && active.iter().any(|a| a.as_name() == name.as_name())
            {
                continue;
            }
            active.push(name.clone());
            let (name, package) = self.sheet.resolve(
                Kind::AttributeSet,
                name,
                0,
                ctx.static_context(),
            );
            let mut matching: Vec<_> = self
                .sheet
                .attribute_sets
                .iter()
                .filter(|s| {
                    s.static_ctx.package == package
                        && same_name(&s.name, &name)
                })
                .collect();
            matching.sort_by_key(|s| (s.precedence, s.order));
            for set in matching {
                not_abstract(set.visibility)?;
                // The attributes see global variables, not local ones.
                let mut sctx = ctx.clone().with_static(set.static_ctx.clone());
                sctx.clear_vars();
                self.apply_attribute_sets(
                    &set.use_attribute_sets,
                    &sctx,
                    mode,
                    tunnel_params,
                    builder,
                    active,
                )?;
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
        namespaces: bool,
        validation: &ValidationSpec,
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
                        validation,
                        ctx,
                        mode,
                        tunnel_params,
                        builder,
                    ),
                    Some(XdmNodeKind::Element) => {
                        let el = builder.open_copy(&view, *id, namespaces)?;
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
                        validate_node(
                            builder.dst,
                            &mut builder.made,
                            el,
                            validation,
                            true,
                            self.host,
                        )
                    }
                    Some(XdmNodeKind::Attribute) => {
                        builder.copy_attribute(&view, *id)?;
                        let parent = builder.current().id;
                        let copy = view.node_name(*id).and_then(|name| {
                            builder.dst.attribute_node(parent, name)
                        });
                        let Some(copy) = copy else { return Ok(()) };
                        validate_node(
                            builder.dst,
                            &mut builder.made,
                            copy,
                            validation,
                            false,
                            self.host,
                        )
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
            Item::JNode(node) => self.copy_jnode(
                node,
                Some(body),
                &[],
                ctx,
                mode,
                tunnel_params,
                builder,
            ),
            _ => self.emit_items(
                &Sequence::one(item.clone()),
                ctx,
                mode,
                tunnel_params,
                builder,
            ),
        }
    }

    /// `xsl:copy` of a JNode (XSLT 4.0 §11.9.1.2). Its array or map is
    /// rebuilt from what `body` gives, or else from applying templates
    /// to its children, as the built-in rule does. Any other value
    /// stays as it is: the items of a sequence too, since `xsl:copy` of
    /// an array or map returns it.
    #[allow(clippy::too_many_arguments)]
    fn copy_jnode(
        &mut self,
        node: &Rc<JNode>,
        body: Option<&[Instruction]>,
        params: &[(OwnedName, Sequence)],
        ctx: &DynamicContext<'d, 'g>,
        mode: &ModeName,
        tunnel_params: &[(OwnedName, Sequence)],
        builder: &mut ResultBuilder<'_, 'g>,
    ) -> Result<()> {
        let value = node.value();
        let single = value.first().filter(|_| value.len() == 1);
        let value = if let Some(Item::Map(_) | Item::Array(_)) = single {
            let limit = builder.max_nodes.saturating_sub(builder.node_count);
            let content = self.capture(ctx, limit, |engine, builder| {
                if let Some(body) = body {
                    return engine.exec_body(
                        body,
                        ctx,
                        mode,
                        tunnel_params,
                        builder,
                    );
                }
                let children: Vec<_> = JNode::children(node)
                    .into_iter()
                    .map(Item::JNode)
                    .collect();
                engine.apply_templates(
                    &children,
                    None,
                    mode,
                    params,
                    tunnel_params,
                    ctx,
                    builder,
                )
            })?;
            Sequence::one(if matches!(single, Some(Item::Map(_))) {
                // The copy of an entry has a key but no parent, and gives
                // that entry. Any other JNode stands for its own map.
                let entries = content.into_iter().map(|i| match &i {
                    Item::JNode(n)
                        if n.parent().is_none() && n.key().is_some() =>
                    {
                        let mut map = XdmMap::new();
                        if let Some(key) = n.key() {
                            map.insert(key.clone(), n.value().clone());
                        }
                        Item::Map(Rc::new(map))
                    }
                    _ => i,
                });
                let entries = Sequence::from_items(entries);
                let rule = Sequence::one(Atomic::string("use-last").into());
                let map = merge_maps(&entries, Some(&rule), ctx, self.host)?;
                Item::Map(Rc::new(map))
            } else {
                let members = content.iter().map(|i| match i {
                    Item::JNode(n) => n.value().clone(),
                    i => Sequence::one(i.clone()),
                });
                Item::Array(Rc::new(XdmArray::from_members(members.collect())))
            })
        } else {
            value.clone()
        };
        let copy = JNode::orphan(node.key().cloned(), value);
        self.emit_items(
            &Sequence::one(Item::JNode(copy)),
            ctx,
            mode,
            tunnel_params,
            builder,
        )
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
        namespaces: bool,
        accumulators: bool,
        validation: &ValidationSpec,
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
            if matches!(item, Item::Node(_)) {
                builder.charge_node()?;
            }
            let copy = copy_item(
                item,
                namespaces,
                Some((validation, self.host)),
                ctx,
                self.source,
            )?;
            if accumulators {
                self.host.cache.record_copy(&copy, item);
            }
            copies.push(copy);
        }
        Ok(copies)
    }

    fn emit_document(
        &mut self,
        body: &[Instruction],
        validation: &ValidationSpec,
        ctx: &DynamicContext<'d, 'g>,
        mode: &ModeName,
        tunnels: &[(OwnedName, Sequence)],
        builder: &mut ResultBuilder<'_, 'g>,
    ) -> Result<()> {
        let inside = builder.stack.len() != 1 || builder.raw.is_none();
        if inside && !checked(validation) {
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
                inherit: true,
            }],
            sequence_root: false,
            raw: None,
            separator: None,
            node_count: 0,
            made: Detached::default(),
            keep_types: true,
            text_modes: BTreeMap::new(),
            preserve: true,
            max_nodes: builder.max_nodes.saturating_sub(builder.node_count),
        };
        self.exec_body(body, ctx, mode, tunnels, &mut temp)?;
        validate_tree(temp.dst, &mut temp.made, id, validation, self.host)?;
        builder.node_count += temp.node_count;
        let detached = temp.detached();
        let root = doc.document_node();
        let id = ctx.docs().store_detached(
            doc,
            true,
            ctx.static_context().base_uri(),
            detached,
        );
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
        self.capture(ctx, max_nodes, |engine, builder| {
            engine.exec_body(body, ctx, mode, tunnel_params, builder)
        })
    }

    /// The items that `run` emits.
    fn capture(
        &mut self,
        ctx: &DynamicContext<'d, 'g>,
        max_nodes: usize,
        run: impl FnOnce(&mut Self, &mut ResultBuilder<'_, 'g>) -> Result<()>,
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
                inherit: true,
            }],
            sequence_root: true,
            raw: Some(RawSequence::default()),
            separator: None,
            node_count: 0,
            made: Detached::default(),
            keep_types: true,
            text_modes: BTreeMap::new(),
            preserve: true,
            max_nodes,
        };
        run(self, &mut tmp_builder)?;
        let parts = tmp_builder.raw.take().unwrap();
        let detached = tmp_builder.detached();
        let limit = self.host.max_sequence_len;
        parts.finish(
            None,
            tmp_doc,
            detached,
            ctx.docs(),
            ctx.static_context().base_uri(),
            limit,
        )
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
                            true,
                            &PRESERVE,
                            ctx,
                            mode,
                            tunnel_params,
                            builder,
                        )?;
                    } else if src_doc.kind(*id) == exi::dom::NodeKind::Document
                    {
                        let view = ctx.view(*doc)?;
                        for c in src_doc.children(view.child_container(*id)) {
                            builder.import_subtree(&view, c)?;
                        }
                    } else {
                        builder.import_subtree(&ctx.view(*doc)?, *id)?;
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
                Item::JNode(n) => self.emit_items(
                    n.value(),
                    ctx,
                    mode,
                    tunnel_params,
                    builder,
                )?,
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
        let detached;
        {
            let mut staged_builder = ResultBuilder {
                dst: &mut staged,
                stack: vec![Frame {
                    id: root,
                    is_doc: false,
                    last_atomic: false,
                    has_child: false,
                    inherit: true,
                }],
                sequence_root: false,
                raw: None,
                separator: None,
                node_count: 0,
                made: Detached::default(),
                keep_types: true,
                text_modes: BTreeMap::new(),
                preserve: true,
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
            detached = staged_builder.detached();
        }
        let view = TreeView::new(&staged).with_detached(&detached);
        for (prefix, uri) in staged.namespaces(root) {
            builder.emit_namespace(prefix, uri)?;
        }
        let attrs = view.attributes(root);
        let children: Vec<NodeId> = staged.children(root).collect();
        let made = !attrs.is_empty() || !children.is_empty();
        for attr in attrs {
            builder.copy_attribute(&view, attr)?;
        }
        for part in parts {
            match part {
                Part::Made(from, to) => {
                    for &c in &children[from..to] {
                        builder.import_subtree(&view, c)?;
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
                inherit: true,
            }],
            sequence_root: false,
            raw: None,
            separator: None,
            node_count: 0,
            made: Detached::default(),
            keep_types: true,
            text_modes: BTreeMap::new(),
            preserve: true,
            max_nodes: builder.max_nodes.saturating_sub(builder.node_count),
        };
        self.exec_body(body, ctx, mode, tunnel_params, &mut staged_builder)?;
        let detached = staged_builder.detached();
        let view = TreeView::new(&staged).with_detached(&detached);
        for (prefix, uri) in staged.namespaces(root) {
            builder.emit_namespace(prefix, uri)?;
        }
        for attr in view.attributes(root) {
            if !staged.content(attr).is_empty() {
                builder.copy_attribute(&view, attr)?;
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
                builder.import_subtree(&view, c)?;
            }
        }
        Ok(())
    }

    /// The output definition of one `xsl:result-document`: the named or
    /// unnamed `xsl:output`, overridden by the instruction's
    /// attributes.
    fn result_output(
        &self,
        format: Option<&crate::xslt::avt::ValueTemplate>,
        params: &[(Box<str>, crate::xslt::avt::ValueTemplate)],
        use_maps: &[OwnedName],
        ctx: &DynamicContext<'_, 'g>,
    ) -> Result<OutputProperties> {
        let sc = ctx.static_context();
        let parts = &self.sheet.packages[sc.package];
        let mut output = match format {
            None => parts.outputs[0].1.clone(),
            Some(f) => {
                let raw = f.evaluate_with_host(ctx, self.host)?;
                let bad = || {
                    Error::new(
                        ErrorCode::Xtde1460,
                        format!("unknown output definition {raw:?}"),
                    )
                };
                let name =
                    parse_qname_in_sc(raw.trim(), sc).map_err(|_| bad())?;
                parts
                    .outputs
                    .iter()
                    .find(|(n, _)| {
                        n.as_ref()
                            .is_some_and(|n| n.as_name() == name.as_name())
                    })
                    .ok_or_else(bad)?
                    .1
                    .clone()
            }
        };
        for (key, template) in params {
            let value = template.evaluate_with_host(ctx, self.host)?;
            if matches!(
                key.as_ref(),
                "cdata-section-elements" | "suppress-indentation"
            ) {
                for token in value.split_ascii_whitespace() {
                    let mut name = parse_qname_in_sc(token, sc)?;
                    if !token.contains([':', '{']) {
                        let uri = sc.namespace_uri("").unwrap_or("");
                        name = OwnedName::new(uri, token);
                    }
                    if key.as_ref() == "suppress-indentation" {
                        output.suppress.push(name);
                    } else {
                        output.cdata.push(name);
                    }
                }
                continue;
            }
            output.set(key, &value).map_err(|e| {
                Error::new(ErrorCode::Xtde0030, e.detail().to_string())
            })?;
        }
        for name in use_maps {
            let map = parts
                .character_maps
                .iter()
                .find(|(n, _)| n.as_name() == name.as_name())
                .ok_or_else(|| {
                    Error::new(ErrorCode::Xtse1590, "unknown character map")
                })?;
            output.replacements.extend(map.1.clone());
        }
        Ok(output)
    }

    fn eval_body_text(
        &mut self,
        body: &[Instruction],
        ctx: &DynamicContext<'d, 'g>,
        sep: &str,
    ) -> Result<String> {
        if let [Instruction::LiteralText(s)] = body {
            return Ok(s.to_string());
        }
        let ambient = self.host.ambient.borrow().clone();
        let seq = self.capture_body(
            body,
            ctx,
            &ambient.mode,
            &ambient.tunnels,
            self.host.max_output_nodes,
        )?;
        join_seq(&seq, sep, ctx)
    }
}

/// A message as XML text. Items that cannot be serialized as XML are
/// written with the `adaptive` method.
fn message_xml(value: &Sequence, ctx: &DynamicContext<'_, '_>) -> String {
    let mut output = OutputProperties::default();
    let _ = output.set("omit-xml-declaration", "yes");
    for method in ["xml", "adaptive"] {
        let _ = output.set("method", method);
        if let Ok(s) =
            crate::xpath::eval::serialize_output(value, &output, None, ctx)
        {
            return s;
        }
    }
    String::new()
}

/// The `xsl:catch` that handles `e`.
fn catching<'c>(
    catches: &'c [CatchClause],
    e: &Error,
) -> Option<&'c CatchClause> {
    if e.code() == ErrorCode::LimitExceeded {
        return None;
    }
    let name = e.qname();
    let name = name.as_name();
    catches.iter().find(|c| {
        c.errors.is_empty()
            || c.errors
                .iter()
                .any(|t| t.matches_name(name.uri(), name.local_name()))
    })
}

/// Binds the variables of `xsl:catch` (XSLT 4.0 §8.4). The location of
/// an error is not known.
fn catch_context<'d, 'g>(
    ctx: &DynamicContext<'d, 'g>,
    e: &Error,
) -> DynamicContext<'d, 'g> {
    let mut inner = ctx.clone();
    for (var, value) in [
        ("code", Sequence::from(Atomic::QName(e.qname()))),
        ("description", Sequence::from(Atomic::string(e.detail()))),
        ("value", ctx.take_error_value()),
        ("module", Sequence::empty()),
        ("line-number", Sequence::empty()),
        ("column-number", Sequence::empty()),
        ("stack-trace", Sequence::empty()),
        ("map", Sequence::empty()),
    ] {
        inner.bind_var(OwnedName::new(ERR_NS, var).with_prefix("err"), value);
    }
    inner
}

/// A copy of an item on its own (XSLT 4.0 §11.9.2): a node is the root
/// of a new tree, with the base URI it had.
///
/// `validation` says which types it has. `None` keeps them.
fn copy_item<'g>(
    item: &Item,
    namespaces: bool,
    validation: Option<(&ValidationSpec, &XsltHost<'_, '_, 'g>)>,
    ctx: &DynamicContext<'_, 'g>,
    source: &Document<'g>,
) -> Result<Item> {
    let Item::Node(node @ Node::Dom { doc, id }) = item else {
        return Ok(item.clone());
    };
    let view = ctx.view(*doc)?;
    let base = node_base(node, ctx)?;
    let mut dst = Document::new(source.strings());
    let mut made = Detached::default();
    let document = view.kind(*id) == Some(XdmNodeKind::Document);
    let root = if document { Some(fragment_root(&mut dst)?) } else { None };
    let nodes = if document { view.children(*id) } else { vec![*id] };
    let mut copy = dst.document_node();
    for node in nodes {
        let mut graft =
            Graft { dst: &mut dst, made: &mut made, preserve: namespaces };
        let isolate = document && view.isolated(node);
        let new = graft.copy(&view, node, root, isolate)?;
        made.copy_types(&view, node, &dst, new, true);
        if !document {
            copy = new;
        }
    }
    if let Some((spec, host)) = validation {
        match root {
            Some(root) => {
                validate_tree(&mut dst, &mut made, root, spec, host)?
            }
            None => {
                validate_node(&mut dst, &mut made, copy, spec, false, host)?;
            }
        }
    }
    let doc = ctx.docs().store_detached(dst, document, base.as_deref(), made);
    Ok(Item::Node(Node::dom(doc, copy)))
}

/// `fn:snapshot` of a node (XSLT 4.0 §18.3): a copy whose ancestors
/// have their attributes and namespaces, and no other children.
fn snapshot<'g>(
    item: &Item,
    ctx: &DynamicContext<'_, 'g>,
    source: &Document<'g>,
) -> Result<Item> {
    let Item::Node(node) = item else { return Ok(item.clone()) };
    let view = ctx.view(node.doc_id())?;
    // An attribute or namespace node comes with its element.
    let (pivot, attribute) = match node {
        Node::Dom { id, .. } => match view.kind(*id) {
            Some(XdmNodeKind::Attribute) => {
                (view.parent(*id).unwrap_or(*id), Some(*id))
            }
            _ => (*id, None),
        },
        Node::Namespace(ns) => (ns.parent(), None),
    };
    let deep = attribute.is_none() && matches!(node, Node::Dom { .. });
    let mut path = view.ancestors(pivot);
    if path.is_empty() && deep {
        return copy_item(item, true, None, ctx, source);
    }
    let mut dst = Document::new(source.strings());
    let mut made = Detached::default();
    let top = path.last().copied().unwrap_or(pivot);
    let document = view.kind(top) == Some(XdmNodeKind::Document);
    let mut at = if document { Some(fragment_root(&mut dst)?) } else { None };
    if document {
        path.pop();
    }
    path.reverse();
    if !deep {
        path.push(pivot);
    }
    for el in path {
        let name = view
            .node_name(el)
            .map_or_else(|| OwnedName::new("", "element"), |n| n.to_owned());
        let copy = dst.new_element(name.as_name())?;
        if let Some(at) = at {
            dst.append_child(at, copy)?;
        }
        Graft { dst: &mut dst, made: &mut made, preserve: true }
            .declare(&view, el, copy, false)?;
        for a in view.attributes(el) {
            let src = view.document();
            let Some(name) = src.name(a) else { continue };
            let value = src.value(a).map_or_else(
                || exi::OwnedValue::Str(src.content(a).into_boxed_str()),
                |v| v.to_owned(),
            );
            dst.set_attribute_value(copy, name.to_owned().as_name(), value)?;
        }
        made.copy_types(&view, el, &dst, copy, false);
        at = Some(copy);
    }
    let mut result = at.unwrap_or(dst.document_node());
    if deep {
        result = Graft { dst: &mut dst, made: &mut made, preserve: true }
            .copy(&view, pivot, at, false)?;
        made.copy_types(&view, pivot, &dst, result, true);
    }
    let name = attribute.and_then(|a| view.node_name(a));
    if let Some(name) = name {
        let found = dst.attributes(result).find(|&a| {
            dst.name(a).is_some_and(|n| {
                n.uri() == name.uri() && n.local_name() == name.local_name()
            })
        });
        result = found.unwrap_or(result);
    }
    let base = node_base(&Node::dom(node.doc_id(), top), ctx)?;
    let doc = ctx.docs().store_detached(dst, document, base.as_deref(), made);
    Ok(Item::Node(match node {
        Node::Namespace(ns) => {
            Node::namespace(doc, result, ns.prefix(), ns.uri())
        }
        _ => Node::dom(doc, result),
    }))
}

fn strip_document<'g>(
    source: &Document<'g>,
    rules: &[&SpaceRule],
) -> Result<Document<'g>> {
    Ok(strip_with(source, rules, &[])?.0)
}

/// Copies `source` without the whitespace text nodes `rules` strip, and
/// finds the copies of `nodes`.
fn strip_with<'g>(
    source: &Document<'g>,
    rules: &[&SpaceRule],
    nodes: &[Option<NodeId>],
) -> Result<(Document<'g>, Vec<Option<NodeId>>)> {
    let mut dst = Document::new(source.strings());
    if let Some(url) = source.url() {
        dst.set_url(url);
    }
    let view = TreeView::new(source);
    let doc_node = source.document_node();
    let mut copies = nodes
        .iter()
        .map(|n| (*n, n.filter(|n| *n == doc_node)))
        .collect::<Vec<_>>();
    for (_, copy) in &mut copies {
        *copy = copy.map(|_| dst.document_node());
    }
    for child in source.children(doc_node) {
        if let Some(copied) = copy_stripped_node(
            source,
            &mut dst,
            child,
            (false, false),
            rules,
            &view,
            &mut copies,
        )? {
            if source.kind(child) == exi::dom::NodeKind::Element {
                dst.set_root(copied)?;
            } else {
                dst.append_child(dst.document_node(), copied)?;
            }
        }
    }
    Ok((dst, copies.into_iter().map(|(_, c)| c).collect()))
}

fn should_strip_element(
    el: NodeId,
    rules: &[&SpaceRule],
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

/// Copies one node. `strip` says whether whitespace text is dropped
/// here, and whether `xml:space="preserve"` is in effect.
fn copy_stripped_node(
    src: &Document<'_>,
    dst: &mut Document<'_>,
    id: NodeId,
    strip: (bool, bool),
    rules: &[&SpaceRule],
    view: &TreeView<'_, '_>,
    copies: &mut [(Option<NodeId>, Option<NodeId>)],
) -> Result<Option<NodeId>> {
    use exi::dom::NodeKind;
    const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
    let copy = match src.kind(id) {
        NodeKind::Element => {
            let Some(name) = src.name(id) else { return Ok(None) };
            let el = dst.new_element(name)?;
            for (prefix, uri) in src.namespaces(id) {
                let _ = dst.declare_ns(el, prefix, uri);
            }
            for attr in src.attributes(id) {
                let Some(name) = src.name(attr) else { continue };
                let value = src
                    .value(attr)
                    .map(|v| v.to_owned())
                    .unwrap_or_else(|| {
                        exi::OwnedValue::Str(
                            src.content(attr).into_boxed_str(),
                        )
                    });
                dst.set_attribute_value(el, name, value)?;
                if copies.iter().any(|(n, _)| *n == Some(attr)) {
                    let new = dst.attributes(el).last();
                    for c in copies.iter_mut().filter(|c| c.0 == Some(attr)) {
                        c.1 = new;
                    }
                }
            }
            let preserve = match src.attribute(id, (XML_NS, "space")) {
                Some(v) if v.trim() == "preserve" => true,
                Some(v) if v.trim() == "default" => false,
                _ => strip.1,
            };
            let inner = (should_strip_element(id, rules, view), preserve);
            for child in src.children(id) {
                if let Some(c) = copy_stripped_node(
                    src, dst, child, inner, rules, view, copies,
                )? {
                    dst.append_child(el, c)?;
                }
            }
            el
        }
        NodeKind::Text => {
            if strip == (true, false)
                && view
                    .string_value(id)
                    .bytes()
                    .all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
            {
                return Ok(None);
            }
            match src.value(id) {
                Some(v) => dst.new_value(v.to_owned()),
                None => dst.new_text(&src.content(id)),
            }
        }
        NodeKind::Comment => dst.new_comment(&src.content(id)),
        NodeKind::ProcessingInstruction => {
            dst.new_pi(src.node_name(id), &src.content(id))
        }
        _ => return Ok(None),
    };
    for c in copies.iter_mut().filter(|c| c.0 == Some(id)) {
        c.1 = Some(copy);
    }
    Ok(Some(copy))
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
            Instruction::ValueOf {
                select,
                body,
                separator,
                static_ctx,
                ..
            } => {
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
            Instruction::ForEach {
                select,
                separator,
                sorts,
                body,
                static_ctx,
            } => {
                let ictx = ctx.clone().with_static(static_ctx.clone());
                let mut items: Vec<Item> = select
                    .evaluate_with_host(&ictx, host)?
                    .into_iter()
                    .collect();
                sort_items(&mut items, sorts, ctx, host)?;
                let separator = iteration_separator(
                    separator.as_ref(),
                    items.len(),
                    &ictx,
                    host,
                )?;
                let size = items.len();
                for (idx, item) in items.into_iter().enumerate() {
                    if let Some(text) =
                        separator.as_deref().filter(|_| idx > 0)
                    {
                        out.push(text_node(text, ctx));
                    }
                    let mut fctx = ctx
                        .with_focus(item.clone(), idx + 1, size)
                        .with_current_item(item);
                    let ambient = Ambient {
                        rule: None,
                        ..host.ambient.borrow().clone()
                    };
                    out = out.concat(host.within(ambient, || {
                        eval_seq_body(body, &mut fctx, host)
                    })?);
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
                let duplicates = duplicates
                    .as_ref()
                    .map(|f| f.evaluate_with_host(&ictx, host))
                    .transpose()?;
                let map = merge_maps(&seq, duplicates.as_ref(), &ictx, host)?;
                out.push(Item::Map(Rc::new(map)));
            }
            Instruction::Record { ty, map, static_ctx } => {
                let map = eval_seq_body(
                    core::slice::from_ref(map),
                    &mut ctx.clone(),
                    host,
                )?;
                let ictx = ctx.clone().with_static(static_ctx.clone());
                out = out.concat(convert_declared(
                    map,
                    Some(ty),
                    &ictx,
                    ErrorCode::Xpty0004,
                )?);
            }
            Instruction::Evaluate(spec) => {
                out = out.concat(evaluate(spec, ctx, host)?);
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
                let items = eval_seq_body(body, &mut ctx.clone(), host)?;
                let members = match jvalues(&items, ErrorCode::Xtte4060)? {
                    Some(members) => members,
                    None => items.into_iter().map(Sequence::one).collect(),
                };
                out.push(Item::Array(Rc::new(XdmArray::from_members(
                    members,
                ))));
            }
            Instruction::ArrayMember { body, each } => {
                let value = eval_seq_body(body, &mut ctx.clone(), host)?;
                let member = match jvalues(&value, ErrorCode::Xtte4060)? {
                    Some(values) if *each && values.len() != 1 => {
                        return Err(Error::new(
                            ErrorCode::Xtde4060,
                            "an item of xsl:array/@for-each gives one member",
                        ));
                    }
                    Some(values) => values
                        .into_iter()
                        .fold(Sequence::empty(), Sequence::concat),
                    None => value,
                };
                out.push(Item::JNode(JNode::root(member)));
            }
            Instruction::Document(body, validation) => {
                let mut doc = Document::new(host.source.strings());
                let doc_node = fragment_root(&mut doc)?;
                let mut builder = ResultBuilder {
                    dst: &mut doc,
                    stack: vec![Frame {
                        id: doc_node,
                        is_doc: true,
                        last_atomic: false,
                        has_child: false,
                        inherit: true,
                    }],
                    sequence_root: false,
                    raw: None,
                    separator: None,
                    node_count: 0,
                    made: Detached::default(),
                    keep_types: true,
                    text_modes: BTreeMap::new(),
                    preserve: true,
                    max_nodes: host.max_output_nodes,
                };
                let mut engine = Engine {
                    sheet: host.sheet,
                    source: host.source,
                    host,
                    active_templates: vec![host.ambient.borrow().rule],
                    depth: ctx.call_depth(),
                    iteration: None,
                };
                let ambient = host.ambient.borrow().clone();
                engine.exec_body(
                    body,
                    ctx,
                    &ambient.mode,
                    &ambient.tunnels,
                    &mut builder,
                )?;
                validate_tree(
                    builder.dst,
                    &mut builder.made,
                    doc_node,
                    validation,
                    host,
                )?;
                let detached = builder.detached();
                let root = doc.document_node();
                let id = ctx.docs().store_detached(
                    doc,
                    true,
                    ctx.static_context().base_uri(),
                    detached,
                );
                out.push(Item::Node(Node::dom(id, root)));
            }
            Instruction::SourceDocument {
                accumulators,
                href,
                validation,
                body,
                static_ctx,
            } => {
                let ictx = ctx.clone().with_static(static_ctx.clone());
                let uri = href.evaluate_with_host(&ictx, host)?;
                let node = source_document(
                    &uri,
                    accumulators,
                    validation,
                    &ictx,
                    host,
                )?;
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
                    active_templates: vec![host.ambient.borrow().rule],
                    depth: ctx.call_depth(),
                    iteration: None,
                };
                let ambient = host.ambient.borrow().clone();
                out = out.concat(engine.capture_body(
                    core::slice::from_ref(other),
                    ctx,
                    &ambient.mode,
                    &ambient.tunnels,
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

/// The node that `id`, in the tree of the copy `to`, is a copy of.
fn original(
    id: NodeId,
    to: &Node,
    from: &Node,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Option<(DocId, NodeId)>> {
    let (Some((to_doc, to)), Some((from_doc, from))) =
        (to.as_dom(), from.as_dom())
    else {
        return Ok(None);
    };
    let copy = ctx.view(to_doc)?;
    let source = ctx.view(from_doc)?;
    // Above the copied node, a snapshot has only its ancestors.
    if let Some(n) = copy.ancestors(to).iter().position(|&a| a == id) {
        let found = source.ancestors(from).get(n).copied();
        return Ok(found.map(|id| (from_doc, id)));
    }
    let mut steps = Vec::new();
    let mut at = id;
    while at != to {
        let Some(parent) = copy.parent(at) else { return Ok(None) };
        let attribute = copy.kind(at) == Some(XdmNodeKind::Attribute);
        let list = if attribute {
            copy.attributes(parent)
        } else {
            copy.children(parent)
        };
        let Some(n) = list.iter().position(|&c| c == at) else {
            return Ok(None);
        };
        steps.push((attribute, n));
        at = parent;
    }
    let mut at = from;
    for (attribute, n) in steps.into_iter().rev() {
        let list = if attribute {
            source.attributes(at)
        } else {
            source.children(at)
        };
        let Some(&next) = list.get(n) else { return Ok(None) };
        at = next;
    }
    Ok(Some((from_doc, at)))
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
    let name = ctx.static_context().eqname(raw, "").ok_or_else(unknown)?;
    let (uri, local) = (name.uri(), name.local_name());
    let acc = host
        .sheet
        .accumulators
        .iter()
        .filter(|a| {
            a.name.as_name().is(uri, local)
                && a.static_ctx.package == ctx.static_context().package
        })
        .max_by_key(|a| a.precedence)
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
    let node = ctx.context_item();
    if matches!(node, Some(Item::Node(Node::Namespace(_))))
        || ctx
            .docs()
            .get(doc)
            .is_some_and(|v| v.kind(target) == Some(XdmNodeKind::Attribute))
    {
        return Err(Error::new(
            ErrorCode::Xtte3360,
            "accumulator value of an attribute or a namespace",
        ));
    }
    // A copy fn:copy-of or fn:snapshot made has the original's values.
    let (mut doc, mut target) = (doc, target);
    while let Some((to, from)) = host.cache.copies.borrow().get(&doc).cloned()
    {
        let Some(found) = original(target, &to, &from, ctx)? else { break };
        (doc, target) = found;
    }
    if host
        .cache
        .applicable
        .borrow()
        .get(&doc)
        .is_some_and(|names| !names.iter().any(|n| n.as_name().is(uri, local)))
    {
        return Err(Error::new(
            ErrorCode::Xtde3362,
            format!("accumulator {raw} does not apply to this tree"),
        ));
    }
    let view = ctx.view(doc)?;
    let (target, after) = match view.kind(target) {
        Some(XdmNodeKind::Attribute | XdmNodeKind::Namespace) => {
            (view.parent(target).unwrap_or(target), false)
        }
        _ => (target, after),
    };
    let key = (acc.id, doc.0);
    let known = host
        .cache
        .accumulated
        .borrow()
        .get(&key)
        .and_then(|m| m.get(&(target, after)).cloned());
    if let Some(v) = known {
        return Ok(v);
    }
    let call = (key, target, after);
    if host.cache.accumulating.borrow().contains(&call) {
        return Err(Error::new(
            ErrorCode::Xtde3400,
            format!("accumulator {raw} depends on itself"),
        ));
    }
    host.cache.accumulating.borrow_mut().push(call);
    let root = view.ancestor_iter(target).last().unwrap_or(target);
    let item = Item::from(Node::dom(doc, root));
    let actx = ctx
        .with_focus(item.clone(), 1, 1)
        .with_current_item(item)
        .with_static(acc.static_ctx.clone());
    let walk = Walk { acc, doc, ctx, host };
    let result = (|| {
        let mut value = convert_declared(
            acc.initial.evaluate_with_host(&actx, host)?,
            acc.declared_type.as_ref(),
            &actx,
            ErrorCode::Xpty0004,
        )?;
        walk.visit(root, &view, &mut value)
    })();
    // One walk finds the values of every node. An error after the
    // target does not concern it.
    let found = host
        .cache
        .accumulated
        .borrow()
        .get(&key)
        .and_then(|m| m.get(&(target, after)).cloned());
    let result = match (found, result) {
        (Some(v), _) => Ok(v),
        (None, Err(e)) => Err(e),
        (None, Ok(())) => Ok(Sequence::empty()),
    };
    host.cache.accumulating.borrow_mut().pop();
    result
}

/// One walk of a document for [`accumulator_value`].
struct Walk<'a, 'c, 'd, 'g, 'h> {
    acc: &'a crate::xslt::compile::Accumulator,
    doc: DocId,
    ctx: &'c DynamicContext<'d, 'g>,
    host: &'h XsltHost<'h, 'd, 'g>,
}

impl<'g> Walk<'_, '_, '_, 'g, '_> {
    /// Visits `n` and its descendants.
    fn visit(
        &self,
        n: NodeId,
        view: &TreeView<'_, '_>,
        value: &mut Sequence,
    ) -> Result<()> {
        self.step(n, false, value)?;
        for c in view.children(n) {
            self.visit(c, view, value)?;
        }
        self.step(n, true, value)
    }

    /// The value after one phase at `n`, computed once for each node.
    fn step(&self, n: NodeId, end: bool, value: &mut Sequence) -> Result<()> {
        let key = (self.acc.id, self.doc.0);
        let known = self
            .host
            .cache
            .accumulated
            .borrow()
            .get(&key)
            .and_then(|m| m.get(&(n, end)).cloned());
        if let Some(v) = known {
            *value = v;
            return Ok(());
        }
        self.fire(n, end, value)?;
        self.host
            .cache
            .accumulated
            .borrow_mut()
            .entry(key)
            .or_default()
            .insert((n, end), value.clone());
        Ok(())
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
            *value = convert_declared(
                eval_seq_body(&rule.value, &mut rctx, self.host)?,
                self.acc.declared_type.as_ref(),
                &rctx,
                ErrorCode::Xpty0004,
            )?;
        }
        Ok(())
    }
}

/// Variables that carry the current merge group and key.
const MERGE_NS: &str = "urn:exege:xsl-merge";

/// Items with equal merge keys, each with the index of its source.
struct MergeGroup {
    items: Vec<(Item, usize)>,
    keys: Vec<Key>,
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
    let mut entries: Vec<(Vec<Key>, (Item, usize))> = Vec::new();
    let mut orders: Vec<Order> = Vec::new();
    for source in sources {
        let sctx = ctx.clone().with_static(source.static_ctx.clone());
        let own = source
            .keys
            .iter()
            .map(|k| k.order.resolve(&sctx, host))
            .collect::<Result<Vec<_>>>()?;
        if orders.is_empty() {
            orders = own;
        } else if !orders.iter().zip(&own).all(|(a, b)| a.same(b)) {
            return Err(Error::new(
                ErrorCode::Xtde2210,
                "merge sources have different key orders",
            ));
        }
    }
    let order = |a: &[Key], b: &[Key]| -> Result<Ordering> {
        for (o, (a, b)) in orders.iter().zip(a.iter().zip(b)) {
            match o.compare(a, b, ErrorCode::Xtte2230)? {
                Ordering::Equal => {}
                other => return Ok(other),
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
                        let node = source_document(
                            &sctx.item_string(uri)?,
                            &source.accumulators,
                            &source.validation,
                            &sctx,
                            host,
                        )?;
                        docs.push(Some(node));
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
                for (key, order) in source.keys.iter().zip(&orders) {
                    let seq = eval_seq_body(&key.value, &mut kctx, host)?;
                    keys.push(Key::new(&seq, order, ctx)?);
                }
                entries.push((keys, (item, si)));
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
    sort::sort(&mut entries, &orders, ErrorCode::Xtte2230)?;
    let mut groups: Vec<MergeGroup> = Vec::new();
    for (keys, (item, si)) in entries {
        match groups.last_mut() {
            Some(g) if order(&g.keys, &keys)? == Ordering::Equal => {
                g.items.push((item, si));
            }
            _ => groups.push(MergeGroup { items: vec![(item, si)], keys }),
        }
    }
    Ok(groups)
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
    let keys: Vec<Sequence> =
        group.keys.into_iter().map(Key::into_items).collect();
    gctx.bind_var(
        var("key"),
        keys.iter().cloned().reduce(Sequence::concat).unwrap_or_default(),
    );
    gctx.bind_var(
        var("key array"),
        Sequence::one(crate::xdm::XdmArray::from_members(keys).into()),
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
    let Some(name) = args.first().filter(|a| !a.is_empty()) else {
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

/// The documents of xsl:source-document and xsl:merge-source
/// restrict which accumulators apply (§18.2).
fn source_document<'g>(
    uri: &str,
    accumulators: &Option<Vec<OwnedName>>,
    validation: &ValidationSpec,
    ctx: &DynamicContext<'_, 'g>,
    host: &XsltHost<'_, '_, 'g>,
) -> Result<Item> {
    let mut node = doc_node(uri, ctx, host)?;
    let Item::Node(n) = &node else { return Ok(node) };
    let id = validated_document(n.doc_id(), validation, ctx, host)?;
    if id != n.doc_id() {
        let root = ctx.view(id)?.document().document_node();
        node = Node::dom(id, root).into();
    }
    if let Some(allowed) = accumulators {
        host.cache.applicable.borrow_mut().insert(id, allowed.clone());
    }
    Ok(node)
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
        Item::JNode(n) => n.value().is_empty(),
        Item::Function(_) => false,
    }
}

/// `fn:apply-templates` (XSLT 4.0 §6.6.4.1).
fn apply_templates_call<'d, 'g>(
    args: &[Sequence],
    ctx: &DynamicContext<'_, 'g>,
    host: &XsltHost<'_, 'd, 'g>,
) -> Result<Sequence> {
    let invalid = |what: &str| {
        Error::new(
            ErrorCode::Xpty0004,
            format!("apply-templates(): invalid {what}"),
        )
    };
    let options = match args.get(1).and_then(Sequence::first) {
        None => None,
        Some(Item::Map(map)) => Some(map),
        Some(_) => return Err(invalid("options")),
    };
    let option = |name| options.and_then(|m| m.get(&Atomic::string(name)));
    let params = |name| -> Result<Vec<(OwnedName, Sequence)>> {
        let Some(value) = option(name) else { return Ok(Vec::new()) };
        let Some(Item::Map(map)) = value.first() else {
            return Err(invalid(name));
        };
        map.entries()
            .iter()
            .map(|(k, v)| match k {
                Atomic::QName(k) => Ok((k.clone(), v.clone())),
                _ => Err(invalid(name)),
            })
            .collect()
    };
    let normal = params("params")?;
    let tunnels = params("tunnel-params")?;
    let ambient = host.ambient.borrow().clone();
    let package = ctx.static_context().package;
    let mode = match option("mode").and_then(Sequence::first) {
        None => ModeName::Default,
        Some(Item::Atomic(Atomic::QName(name))) => {
            let known = host
                .sheet
                .links
                .get(package, &Symbol::new(Kind::Mode, name, 0))
                .is_some_and(|c| c.visibility.is_exposed())
                || host.sheet.open_modes;
            if !known {
                return Err(Error::new(
                    ErrorCode::Xtde0565,
                    "apply-templates() needs a public mode",
                ));
            }
            ModeName::Named(name.clone())
        }
        Some(Item::Atomic(a)) => match a.to_xpath_string().as_str() {
            "#current" => ambient.mode.clone(),
            "#unnamed" => ModeName::Default,
            _ => return Err(invalid("mode")),
        },
        Some(_) => return Err(invalid("mode")),
    };
    let mode = host.sheet.mode(package, &mode);
    let mut doc = Document::new(host.source.strings());
    let root = fragment_root(&mut doc)?;
    let mut builder = ResultBuilder {
        dst: &mut doc,
        stack: vec![Frame {
            id: root,
            is_doc: false,
            last_atomic: false,
            has_child: false,
            inherit: true,
        }],
        sequence_root: true,
        raw: Some(RawSequence::default()),
        separator: None,
        node_count: 0,
        made: Detached::default(),
        keep_types: true,
        text_modes: BTreeMap::new(),
        preserve: true,
        max_nodes: host.max_output_nodes,
    };
    let mut engine = Engine {
        sheet: host.sheet,
        source: host.source,
        host,
        active_templates: vec![ambient.rule],
        depth: ctx.call_depth(),
        iteration: None,
    };
    let items: Vec<Item> = args[0].iter().cloned().collect();
    // The rules see the same documents as the caller, whose context
    // may live shorter than the transformation.
    let outer = host.base.clone().with_call_depth(ctx.call_depth());
    let tunnels = merge_params(&ambient.tunnels, &tunnels);
    engine.apply_templates(
        &items,
        None,
        &mode,
        &normal,
        &tunnels,
        &outer,
        &mut builder,
    )?;
    let parts = builder.raw.take().unwrap_or_default();
    let detached = builder.detached();
    parts.finish(
        None,
        doc,
        detached,
        ctx.docs(),
        ctx.static_context().base_uri(),
        host.max_sequence_len,
    )
}

/// `xsl:evaluate` (XSLT 4.0 §10.5). The expression sees the parameters
/// and the functions other packages may use, not the variables of the
/// stylesheet. Unless it is trusted, it reads no documents.
fn evaluate<'d, 'g>(
    spec: &crate::xslt::compile::EvaluateSpec,
    ctx: &DynamicContext<'d, 'g>,
    host: &XsltHost<'_, 'd, 'g>,
) -> Result<Sequence> {
    let ictx = ctx.clone().with_static(spec.static_ctx.clone());
    let one = |v: Sequence, code, message: &'static str| {
        if v.len() > 1 {
            return Err(Error::new(code, message));
        }
        Ok(v.first().cloned())
    };
    let target = convert_declared(
        spec.target.evaluate_with_host(&ictx, host)?,
        Some(&crate::xpath::parser::sequence_type("xs:string")?),
        &{
            let mut sc = StaticContext::new();
            sc.bind_namespace("xs", "http://www.w3.org/2001/XMLSchema");
            ictx.clone().with_static(sc)
        },
        ErrorCode::Xpty0004,
    )?;
    let target = join_seq(&target, "", &ictx)?;
    let flag = |t: &Option<crate::xslt::avt::ValueTemplate>| match t {
        None => Ok(false),
        Some(t) => match t.evaluate_with_host(&ictx, host)?.trim() {
            "yes" | "true" | "1" => Ok(true),
            "no" | "false" | "0" => Ok(false),
            _ => Err(Error::new(ErrorCode::Xtde0030, "invalid boolean")),
        },
    };
    let trusted = flag(&spec.trusted)?;
    flag(&spec.schema_aware)?;

    let mut sc = spec.static_ctx.clone();
    sc.set_compat(false);
    sc.set_bare_functions(alloc::sync::Arc::default());
    if let Some(base) = &spec.base_uri {
        let uri = base.evaluate_with_host(&ictx, host)?;
        let uri = crate::xpath::eval::resolve_ref(&uri, sc.base_uri())
            .unwrap_or(uri);
        sc.set_base_uri(Some(&uri));
    }
    if let Some(expr) = &spec.namespaces {
        let node = expr.evaluate_with_host(&ictx, host)?;
        let Some(Item::Node(Node::Dom { doc, id })) =
            node.first().filter(|_| node.len() == 1)
        else {
            return Err(Error::new(
                ErrorCode::Xtte3170,
                "namespace-context must be one node",
            ));
        };
        sc.clear_namespaces();
        sc.set_default_element_namespace("");
        let view = ctx.view(*doc)?;
        let el = match view.kind(*id) {
            Some(XdmNodeKind::Element) => Some(*id),
            Some(XdmNodeKind::Document) => None,
            _ => view.parent(*id),
        };
        for ns in el.map(|el| view.namespace_nodes(el)).unwrap_or_default() {
            match ns.prefix() {
                Some(p) => sc.bind_namespace(p, ns.uri()),
                None => sc.set_default_element_namespace(ns.uri()),
            }
        }
    }
    let mut inner = DynamicContext::new(ctx.docs().clone())
        .with_atomization(host.atomization)
        .with_max_call_depth(host.max_depth)
        .with_max_sequence_len(host.max_sequence_len)
        .with_call_depth(ctx.call_depth());
    inner.transform_depth = ctx.transform_depth;
    if let Some(text) = ctx.text_resolver().filter(|_| trusted) {
        inner = inner.with_text_resolver(text);
    }
    let mut names = Vec::new();
    for p in &spec.params {
        let mut pctx = ctx.clone().with_static(p.static_ctx.clone());
        let value = match &p.default {
            Some(v) => {
                eval_var_value(host.sheet, v, &mut pctx, host.source, host)?
            }
            None => Sequence::from(Atomic::string("")),
        };
        let value = convert_declared(
            value,
            p.declared_type.as_ref(),
            &pctx.with_static(p.static_ctx.clone()),
            ErrorCode::Xtte0590,
        )?;
        inner.bind_var(p.name.clone(), value);
        names.push(p.name.clone());
    }
    if let Some(expr) = &spec.with_params {
        let map = expr.evaluate_with_host(&ictx, host)?;
        let invalid = || {
            Error::new(
                ErrorCode::Xtte3165,
                "with-params must be one map with QName keys",
            )
        };
        let Some(Item::Map(map)) = map.first().filter(|_| map.len() == 1)
        else {
            return Err(invalid());
        };
        for (key, value) in map.entries() {
            let Atomic::QName(name) = key else { return Err(invalid()) };
            inner.bind_var(name.clone(), value.clone());
            names.push(name.clone());
        }
    }
    if let Some(expr) = &spec.context_item {
        let item = one(
            expr.evaluate_with_host(&ictx, host)?,
            ErrorCode::Xtte3210,
            "context-item selects several items",
        )?;
        if let Some(item) = item {
            inner = inner.with_focus(item, 1, 1);
        }
    }

    let invalid = |e: Error| {
        Error::new(ErrorCode::Xtde3160, format!("{target:?}: {}", e.detail()))
    };
    let expr = crate::xpath::parse_nested(&target, sc.max_nesting())
        .map_err(invalid)?;
    super::refs::walk(&expr, &sc, &mut |r| {
        use super::refs::Reference;
        let (ok, name) = match r {
            Reference::Variable(name) => {
                (names.iter().any(|n| same_name(n, &name)), name)
            }
            Reference::Function(name, n) => {
                let q = name.as_name();
                let own = host
                    .sheet
                    .links
                    .get(sc.package, &Symbol::new(Kind::Function, &name, n))
                    .is_some_and(|c| c.visibility.is_exposed());
                let ok = own
                    || crate::xpath::eval::function_available(
                        q.uri(),
                        q.local_name(),
                        n,
                    );
                (ok, name)
            }
        };
        if ok {
            return Ok(());
        }
        Err(Error::new(
            ErrorCode::Xpst0017,
            format!("{} is not known", name.as_name().local_name()),
        ))
    })
    .map_err(invalid)?;
    let result = expr.evaluate_with_host(&inner.with_static(sc), host)?;
    convert_declared(result, spec.ty.as_ref(), &ictx, ErrorCode::Xpty0004)
}

/// Merges the maps of `xsl:map`, or those that JNodes hold. A key in
/// two maps raises XTDE3365, unless `duplicates` gives a function to
/// combine the two values, or names a rule of `map:merge`.
fn merge_maps<'g>(
    seq: &Sequence,
    duplicates: Option<&Sequence>,
    ctx: &DynamicContext<'_, 'g>,
    host: &XsltHost<'_, '_, 'g>,
) -> Result<XdmMap> {
    let rule = match duplicates.and_then(Sequence::first) {
        Some(Item::Atomic(a)) => a.to_xpath_string(),
        Some(_) => "call".into(),
        None => "reject".into(),
    };
    let name = |n: &str| OwnedName::new("urn:exege:xsl-map", n);
    let var = |n: &str| {
        Expr::VarRef(QNameRef::Braced {
            uri: "urn:exege:xsl-map".into(),
            local: n.into(),
        })
    };
    let mut out = XdmMap::new();
    let mut items: Vec<&Item> = Vec::new();
    for item in seq.iter() {
        match item {
            Item::JNode(n) => items.extend(n.value().iter()),
            item => items.push(item),
        }
    }
    for item in items {
        let Item::Map(m) = item else {
            return Err(Error::new(
                ErrorCode::Xtte3375,
                "xsl:map content must be maps",
            ));
        };
        for (k, v) in m.entries() {
            let Some(old) = out.get(k) else {
                out.insert(k.clone(), v.clone());
                continue;
            };
            let value = match rule.as_str() {
                "use-first" | "use-any" => continue,
                "use-last" => v.clone(),
                "combine" => old.clone().concat(v.clone()),
                "call" => {
                    let mut dctx = ctx.clone();
                    let f = duplicates.cloned().unwrap_or_default();
                    dctx.bind_var(name("f"), f);
                    dctx.bind_var(name("a"), old.clone());
                    dctx.bind_var(name("b"), v.clone());
                    let call = Expr::DynamicCall {
                        callee: Box::new(var("f")),
                        args: vec![Some(var("a")), Some(var("b"))],
                    };
                    call.evaluate_with_host(&dctx, host)?
                }
                "reject" => {
                    return Err(Error::new(
                        ErrorCode::Xtde3365,
                        format!(
                            "duplicate key {} in xsl:map",
                            k.to_xpath_string()
                        ),
                    ));
                }
                _ => {
                    return Err(Error::new(
                        ErrorCode::Xpty0004,
                        format!("unknown rule for duplicates {rule:?}"),
                    ));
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
    host.temporarily(|| var_value(sheet, value, ctx, source, host))
}

fn var_value<'d, 'g>(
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
                    item: None,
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
                    inherit: true,
                }],
                sequence_root: false,
                raw: None,
                separator: None,
                node_count: 0,
                made: Detached::default(),
                keep_types: true,
                text_modes: BTreeMap::new(),
                preserve: true,
                max_nodes: host.max_output_nodes,
            };
            let mut engine = Engine {
                sheet,
                source,
                host,
                active_templates: vec![host.ambient.borrow().rule],
                depth: ctx.call_depth(),
                iteration: None,
            };
            let ambient = host.ambient.borrow().clone();
            engine.exec_body(
                body,
                ctx,
                &ambient.mode,
                &ambient.tunnels,
                &mut tmp_builder,
            )?;
            let detached = tmp_builder.detached();
            // Shared by every clone of the context, so the tree
            // outlives a function call that made it.
            let root = tmp_doc.document_node();
            let doc_id = ctx.docs().store_detached(
                tmp_doc,
                true,
                ctx.static_context().base_uri(),
                detached,
            );
            Ok(Sequence::from(Node::dom(doc_id, root)))
        }
    }
}

/// A group's key, absent with patterns and `split-when`, and its
/// members.
type GroupEntry = (Option<Sequence>, Vec<Item>);

fn same_group(
    a: &Sequence,
    b: &Sequence,
    collation: &crate::xpath::eval::Collation,
) -> bool {
    a.len() == b.len()
        && a.iter().zip(b.iter()).all(|(a, b)| {
            let (Item::Atomic(a), Item::Atomic(b)) = (a, b) else {
                return false;
            };
            use Atomic::{
                AnyUri, DerivedString, String as Str, UntypedAtomic,
            };
            match (a, b) {
                (
                    Str(x)
                    | DerivedString(x, _)
                    | AnyUri(x)
                    | UntypedAtomic(x),
                    Str(y)
                    | DerivedString(y, _)
                    | AnyUri(y)
                    | UntypedAtomic(y),
                ) => collation.compare(x, y) == Ordering::Equal,
                _ => equal_values(a, b),
            }
        })
}

fn compute_groups<'g>(
    items: &[Item],
    spec: &GroupSpec,
    composite: bool,
    collation: Option<&crate::xslt::avt::ValueTemplate>,
    ctx: &DynamicContext<'_, 'g>,
    host: &XsltHost<'_, '_, 'g>,
) -> Result<Vec<GroupEntry>> {
    let size = items.len();
    let uri = match collation {
        Some(t) => {
            let uri = t.evaluate_with_host(ctx, host)?;
            let base = ctx.static_context().base_uri();
            crate::xpath::eval::resolve_ref(&uri, base).unwrap_or(uri)
        }
        None => ctx.static_context().default_collation().into(),
    };
    let collation =
        crate::xpath::eval::Collation::resolve(&uri).map_err(|e| {
            Error::new(ErrorCode::Xtde1110, e.detail().to_string())
        })?;
    let focus = |item: &Item, idx: usize| {
        ctx.with_focus(item.clone(), idx + 1, size)
            .with_current_item(item.clone())
    };
    let matches = |pattern: &Pattern, item: &Item, idx: usize| {
        let mut fctx = focus(item, idx);
        fctx.clear_group();
        pattern
            .match_item(item, &fctx, ctx.static_context(), host)
            .map(|p| p.is_some())
    };
    let keys = |expr: &Expr, item: &Item, idx: usize| -> Result<Vec<Atomic>> {
        let value = expr.evaluate_with_host(&focus(item, idx), host)?;
        ctx.docs().atomize_sequence(&value, ctx.atomization())
    };
    let whole = |keys: Vec<Atomic>| -> Sequence {
        keys.into_iter().map(Item::Atomic).collect()
    };
    let mut groups: Vec<GroupEntry> = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        let new = match spec {
            GroupSpec::GroupBy(expr) => {
                let mut own: Vec<Sequence> = Vec::new();
                let found = keys(expr, item, idx)?;
                if composite {
                    own.push(whole(found));
                } else {
                    for key in found.into_iter().map(Sequence::from) {
                        // An item is in a group once.
                        if !own.iter().any(|k| same_group(k, &key, &collation))
                        {
                            own.push(key);
                        }
                    }
                }
                for key in own {
                    let group = groups.iter_mut().find(|(k, _)| {
                        k.as_ref()
                            .is_some_and(|k| same_group(k, &key, &collation))
                    });
                    match group {
                        Some((_, members)) => members.push(item.clone()),
                        None => groups.push((Some(key), vec![item.clone()])),
                    }
                }
                continue;
            }
            GroupSpec::GroupAdjacent(expr) => {
                let found = keys(expr, item, idx)?;
                if !composite && found.len() != 1 {
                    return Err(Error::new(
                        ErrorCode::Xtte1100,
                        "a group-adjacent key must be one item",
                    ));
                }
                let key = whole(found);
                match groups.last_mut() {
                    Some((Some(prev), members))
                        if same_group(prev, &key, &collation) =>
                    {
                        members.push(item.clone());
                    }
                    _ => groups.push((Some(key), vec![item.clone()])),
                }
                continue;
            }
            GroupSpec::GroupStartingWith(p) => matches(p, item, idx)?,
            GroupSpec::GroupEndingWith(p) => match idx.checked_sub(1) {
                Some(prev) => matches(p, &items[prev], prev)?,
                None => true,
            },
            GroupSpec::SplitWhen(expr) => match groups.last() {
                Some((_, members)) => {
                    let mut sctx = focus(item, idx);
                    let group = members.iter().cloned().collect();
                    sctx.bind_var(OwnedName::new("", "group"), group);
                    sctx.bind_var(
                        OwnedName::new("", "next"),
                        Sequence::one(item.clone()),
                    );
                    expr.evaluate_with_host(&sctx, host)?
                        .effective_boolean_value()?
                }
                None => true,
            },
        };
        match groups.last_mut() {
            Some((_, members)) if !new => members.push(item.clone()),
            _ => groups.push((None, vec![item.clone()])),
        }
    }
    Ok(groups)
}

fn sort_groups<'d, 'g>(
    groups: &mut Vec<GroupEntry>,
    sorts: &[SortKey],
    ctx: &DynamicContext<'d, 'g>,
    host: &XsltHost<'_, 'd, 'g>,
) -> Result<()> {
    let size = groups.len();
    let list = core::mem::take(groups);
    *groups = sort_by_keys(list, sorts, ctx, host, |(key, members), pos| {
        let first = members[0].clone();
        let group: Sequence = members.iter().cloned().collect();
        ctx.with_focus(first.clone(), pos, size)
            .with_current_item(first)
            .with_current_group(group, key.clone())
    })?;
    Ok(())
}

fn join_seq(
    seq: &Sequence,
    sep: &str,
    ctx: &DynamicContext<'_, '_>,
) -> Result<String> {
    let mut out = String::new();
    // §5.7.2 removes empty text nodes and merges adjacent text
    // before atomization. An empty atomic string still counts.
    let mut first = true;
    let mut previous_text = false;
    for item in seq.iter() {
        let text = match item {
            Item::Node(Node::Dom { doc, id }) => {
                ctx.view(*doc)?.kind(*id) == Some(XdmNodeKind::Text)
            }
            _ => false,
        };
        if text {
            let value = ctx.item_string(item)?;
            if value.is_empty() {
                continue;
            }
            if !first && !previous_text {
                out.push_str(sep);
            }
            out.push_str(&value);
            first = false;
        } else {
            let mut append = |atom: &Atomic| {
                if !first {
                    out.push_str(sep);
                }
                out.push_str(&atom.to_xpath_string());
                first = false;
            };
            if let Item::Atomic(a) = item {
                append(a);
            } else {
                for a in ctx.docs().atomize_item(item, ctx.atomization())? {
                    append(&a);
                }
            }
        }
        previous_text = text;
    }
    Ok(out)
}

/// Sorts `items` by `sorts`, which are evaluated in the context
/// `focus` gives for each item and its position.
fn sort_by_keys<'d, 'g, T>(
    items: Vec<T>,
    sorts: &[SortKey],
    ctx: &DynamicContext<'d, 'g>,
    host: &XsltHost<'_, 'd, 'g>,
    focus: impl Fn(&T, usize) -> DynamicContext<'d, 'g>,
) -> Result<Vec<T>> {
    if sorts.is_empty() {
        return Ok(items);
    }
    let orders = sorts
        .iter()
        .map(|s| {
            let sctx = ctx.clone().with_static(s.static_ctx.clone());
            s.order.resolve(&sctx, host)
        })
        .collect::<Result<Vec<Order>>>()?;
    let mut keyed = Vec::with_capacity(items.len());
    for (idx, item) in items.into_iter().enumerate() {
        let mut keys = Vec::with_capacity(sorts.len());
        for (s, order) in sorts.iter().zip(&orders) {
            let mut sctx = focus(&item, idx + 1);
            sctx.output_uri = None;
            sctx = sctx.with_static(s.static_ctx.clone());
            let value = eval_seq_body(&s.value, &mut sctx, host)?;
            keys.push(Key::new(&value, order, &sctx)?);
        }
        keyed.push((keys, item));
    }
    sort::sort(&mut keyed, &orders, ErrorCode::Xtde1030)?;
    Ok(keyed.into_iter().map(|(_, item)| item).collect())
}

/// XSLT 4.0 §§6.6.3, 7.1.1. Evaluate the separator in the outer
/// focus. It separates iterations even when a body returns nothing.
fn iteration_separator<'d, 'g>(
    separator: Option<&crate::xslt::avt::ValueTemplate>,
    size: usize,
    ctx: &DynamicContext<'d, 'g>,
    host: &XsltHost<'_, 'd, 'g>,
) -> Result<Option<String>> {
    separator
        .filter(|_| size > 1)
        .map(|avt| avt.evaluate_with_host(ctx, host))
        .transpose()
}

fn sort_items<'d, 'g>(
    items: &mut Vec<Item>,
    sorts: &[SortKey],
    ctx: &DynamicContext<'d, 'g>,
    host: &XsltHost<'_, 'd, 'g>,
) -> Result<()> {
    let size = items.len();
    let list = core::mem::take(items);
    *items = sort_by_keys(list, sorts, ctx, host, |item, pos| {
        ctx.with_focus(item.clone(), pos, size).with_current_item(item.clone())
    })?;
    Ok(())
}

/// The name that `xsl:element` or `xsl:attribute` computes. An element
/// without a prefix is in the namespace `default`; an attribute has
/// none.
fn build_dynamic_qname(
    raw: &str,
    ns_override: Option<&str>,
    default: Option<&str>,
    sc: &StaticContext,
) -> Result<OwnedName> {
    let attribute = default.is_none();
    let raw = raw.trim();
    let (prefix, local) =
        crate::xpath::eval::split_qname(raw).ok_or_else(|| {
            Error::new(
                if attribute {
                    ErrorCode::Xtde0850
                } else {
                    ErrorCode::Xtde0820
                },
                format!("invalid computed QName {raw:?}"),
            )
        })?;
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
            None => default.unwrap_or_default().into(),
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

/// Keeps the types of a copied node.
const PRESERVE: ValidationSpec =
    ValidationSpec { validation: Some(Validation::Preserve), type_name: None };

/// Whether a specification asks for validation.
fn checked(spec: &ValidationSpec) -> bool {
    spec.type_name.is_some()
        || matches!(
            spec.validation,
            Some(Validation::Strict | Validation::Lax)
        )
}

type AttributeType =
    (Option<OwnedName>, Option<exi::grammar::informed::SimpleTypeId>);

/// The type of an attribute, by the `type` or `validation` attribute
/// that made or copied it (XSLT 4.0 §25.4).
fn attribute_type(
    name: &OwnedName,
    value: &str,
    schema: Option<&Arc<exi::grammar::GrammarSet>>,
    spec: &ValidationSpec,
) -> Result<AttributeType> {
    let fail = |code, e: exi::Error| Error::new(code, e.to_string());
    let builtin;
    let set = match schema {
        Some(s) => &**s,
        None => {
            #[cfg(feature = "xml")]
            let types = exi::grammar::GrammarSet::builtin_types()
                .map_err(|e| fail(ErrorCode::Xtte1540, e))?;
            #[cfg(not(feature = "xml"))]
            let types = exi::grammar::GrammarSet::schemaless();
            builtin = types;
            &builtin
        }
    };
    // A name in the value would depend on namespaces.
    let named = |ty: &OwnedName| {
        let q = ty.as_name();
        let name = ["QName", "NOTATION"].into_iter().any(|n| {
            q.is(XS_NS, n)
                || set.derives_from(q.uri(), q.local_name(), XS_NS, n)
        });
        if !name {
            return Ok(());
        }
        Err(Error::new(
            ErrorCode::Xtte1545,
            "an attribute without an element cannot be validated as a name",
        ))
    };
    if let Some(ty) = &spec.type_name {
        named(ty)?;
        let q = ty.as_name();
        if let Some(id) = set.simple_type_id(q.uri(), q.local_name()) {
            set.check_simple_value(id, value)
                .map_err(|e| fail(ErrorCode::Xtte1540, e))?;
            return Ok((Some(ty.clone()), schema.map(|_| id)));
        }
        if q.uri() != XS_NS {
            return Err(Error::new(
                ErrorCode::Xtte1535,
                "the type of an attribute is a complex type",
            ));
        }
        if !matches!(
            q.local_name(),
            "anySimpleType" | "anyAtomicType" | "untypedAtomic"
        ) {
            Atomic::parse_xs(q.local_name(), value)
                .map_err(|e| Error::new(ErrorCode::Xtte1540, e.to_string()))?;
        }
        return Ok((Some(ty.clone()), None));
    }
    let strict = spec.validation == Some(Validation::Strict);
    let n = name.as_name();
    let Some((id, ty)) = set.global_attribute(n.uri(), n.local_name()) else {
        if strict {
            return Err(Error::new(
                ErrorCode::Xtte1512,
                "no global declaration for attribute",
            ));
        }
        return Ok((None, None));
    };
    if let Some(ty) = &ty {
        named(ty)?;
    }
    let code = if strict { ErrorCode::Xtte1510 } else { ErrorCode::Xtte1515 };
    set.check_simple_value(id, value).map_err(|e| fail(code, e))?;
    Ok((ty, schema.map(|_| id)))
}

/// Gives an element or attribute the types that `spec` asks for (XSLT
/// 4.0 §25.4.1). Without `spec` it is untyped. `new` is for a node that
/// an instruction made, and not copied with its content.
fn validate_node(
    doc: &mut Document<'_>,
    made: &mut Detached,
    id: NodeId,
    spec: &ValidationSpec,
    new: bool,
    host: &XsltHost<'_, '_, '_>,
) -> Result<()> {
    let attribute = match doc.kind(id) {
        exi::dom::NodeKind::Element => false,
        exi::dom::NodeKind::Attribute => true,
        _ => return Ok(()),
    };
    if spec.validation == Some(Validation::Preserve) {
        if new && !attribute {
            let any = OwnedName::new(XS_NS, "anyType").with_prefix("xs");
            made.types.insert(id, any);
        }
        return Ok(());
    }
    made.strip_types(doc, id);
    if !checked(spec) {
        return Ok(());
    }
    let schema = host.sheet.schema.as_ref();
    if attribute {
        let Some(name) = doc.name(id).map(|n| n.to_owned()) else {
            return Ok(());
        };
        let (name, ty) =
            attribute_type(&name, &doc.content(id), schema, spec)?;
        made.types.extend(name.map(|name| (id, name)));
        if let Some(ty) = ty {
            made.schema.clone_from(&host.sheet.schema);
            made.type_ids.insert(id, SchemaType::Simple(ty));
        }
        return Ok(());
    }
    if let Some(name) = checks_nothing(spec) {
        let simple = name.as_name().local_name().ends_with("Type")
            && name.as_name().local_name() != "anyType"
            || name.as_name().local_name() == "untypedAtomic";
        let element = exi::dom::NodeKind::Element;
        if simple && doc.children(id).any(|c| doc.kind(c) == element) {
            return Err(Error::new(
                ErrorCode::Xtte1540,
                "an element in the content of a simple type",
            ));
        }
        made.types.insert(id, name.clone());
        return Ok(());
    }
    let strings = host.source.strings();
    let found =
        validate_element(doc, id, schema.map(|s| &**s), spec, strings)?;
    made.add_types(Detached::validated(found, schema.cloned()));
    Ok(())
}

/// Gives the nodes of a document the types that `spec` asks for (XSLT
/// 4.0 §25.4.2). `root` holds the document's children.
fn validate_tree(
    doc: &mut Document<'_>,
    made: &mut Detached,
    root: NodeId,
    spec: &ValidationSpec,
    host: &XsltHost<'_, '_, '_>,
) -> Result<()> {
    use exi::dom::NodeKind::{Element, Text};
    let children = |doc: &Document<'_>, kind| -> Vec<NodeId> {
        doc.children(root).filter(|&n| doc.kind(n) == kind).collect()
    };
    let elements = children(doc, Element);
    if checked(spec)
        && (elements.len() != 1 || !children(doc, Text).is_empty())
    {
        return Err(Error::new(
            ErrorCode::Xtte1550,
            "a validated document needs one element and no text",
        ));
    }
    for el in elements {
        validate_node(doc, made, el, spec, false, host)?;
    }
    if checked(spec) {
        check_ids(doc, made)?;
    }
    Ok(())
}

/// Checks that each `xs:ID` in a validated document is unique, and that
/// each `xs:IDREF` has one.
fn check_ids(doc: &Document<'_>, made: &Detached) -> Result<()> {
    let is = |ty: &OwnedName, local: &str| {
        let q = ty.as_name();
        q.is(XS_NS, local)
            || made.schema.as_ref().is_some_and(|s| {
                s.derives_from(q.uri(), q.local_name(), XS_NS, local)
            })
    };
    let (mut ids, mut refs) = (BTreeMap::new(), Vec::new());
    for (&node, ty) in &made.types {
        if is(ty, "ID") {
            // Two nodes of one element may give the same ID.
            let owner = doc.parent(node);
            let id = doc.content(node).trim().to_string();
            if ids.insert(id, owner).is_some_and(|old| old != owner) {
                return Err(Error::new(ErrorCode::Xtte1555, "duplicate ID"));
            }
        } else if is(ty, "IDREF") || is(ty, "IDREFS") {
            refs.push(node);
        }
    }
    for node in refs {
        let text = doc.content(node);
        if text.split_ascii_whitespace().any(|r| !ids.contains_key(r)) {
            return Err(Error::new(
                ErrorCode::Xtte1555,
                "IDREF without an ID",
            ));
        }
    }
    Ok(())
}

/// The type that a specification names, if every element has it.
fn checks_nothing(spec: &ValidationSpec) -> Option<&OwnedName> {
    spec.type_name.as_ref().filter(|n| {
        let n = n.as_name();
        n.uri() == "http://www.w3.org/2001/XMLSchema"
            && matches!(
                n.local_name(),
                "untyped" | "anyType" | "anySimpleType" | "untypedAtomic"
            )
    })
}

/// Validates an element strictly, laxly or by type (XSLT 4.0 §25.1).
fn validate_element(
    doc: &mut Document<'_>,
    id: NodeId,
    schema: Option<&exi::grammar::GrammarSet>,
    spec: &ValidationSpec,
    strings: &GlobalStrings,
) -> Result<exi::validate::ValidationResult> {
    #[cfg(not(feature = "xml"))]
    {
        let _ = (doc, id, schema, spec, strings);
        return Err(Error::new(
            ErrorCode::Xtte1510,
            "schema validation requires feature xml",
        ));
    }
    #[cfg(feature = "xml")]
    {
        let builtin;
        let set = match schema {
            Some(s) => s,
            None => {
                builtin = exi::grammar::GrammarSet::builtin_types().map_err(
                    |e| Error::new(ErrorCode::Xtte1510, e.to_string()),
                )?;
                &builtin
            }
        };
        let grammars = set
            .attach(strings)
            .map_err(|e| Error::new(ErrorCode::Xtte1510, e.to_string()))?;
        let mode = match spec.validation {
            Some(Validation::Lax) => exi::validate::ValidationMode::Lax,
            _ => exi::validate::ValidationMode::Strict,
        };
        let expected_type = match &spec.type_name {
            Some(tname) => {
                let q = tname.as_name();
                let ty =
                    set.type_id(q.uri(), q.local_name()).ok_or_else(|| {
                        Error::new(
                            ErrorCode::Xtte1540,
                            format!("unknown schema type {}", q.local_name()),
                        )
                    })?;
                Some(ty)
            }
            None => None,
        };
        doc.validate_node(id, &grammars, mode, expected_type).map_err(|e| {
            let msg = e.to_string();
            let code = if expected_type.is_some() {
                ErrorCode::Xtte1540
            } else if mode == exi::validate::ValidationMode::Lax {
                ErrorCode::Xtte1515
            } else if msg.contains("undeclared root element") {
                ErrorCode::Xtte1512
            } else {
                ErrorCode::Xtte1510
            };
            Error::new(code, msg)
        })
    }
}

/// The document `id` as xsl:source-document and xsl:merge-source read
/// it (XSLT 4.0 §25.2): a copy with the types that validation gives, or
/// `id` when nothing is asked for.
fn validated_document<'g>(
    id: DocId,
    spec: &ValidationSpec,
    ctx: &DynamicContext<'_, 'g>,
    host: &XsltHost<'_, '_, 'g>,
) -> Result<DocId> {
    let view = ctx.view(id)?;
    match spec.validation {
        None if spec.type_name.is_none() => return Ok(id),
        Some(Validation::Preserve) => return Ok(id),
        Some(Validation::Strip) if !view.has_types() => return Ok(id),
        _ => {}
    }
    let source = view.document();
    let mut doc = source.try_clone()?;
    let mut detached = Detached::default();
    if spec.validation != Some(Validation::Strip) {
        let root = doc.document_node();
        validate_tree(&mut doc, &mut detached, root, spec, host)?;
        if let Some(schema) = &host.sheet.schema {
            let elements =
                detached.type_ids.iter().filter_map(|(&n, ty)| match ty {
                    SchemaType::Type(ty) => Some((n, *ty)),
                    SchemaType::Simple(_) => None,
                });
            strip_element_only(&mut doc, elements, schema);
        }
    }
    Ok(ctx.docs().store_detached(doc, false, None, detached))
}
