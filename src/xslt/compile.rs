// src/xslt/compile.rs
//
// XSLT 4.0 stylesheet compiler
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Compiles an XSLT 4.0 stylesheet from an [`exi::dom::Document`] into
//! executable [`Instruction`] and [`Template`] trees.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use exi::OwnedName;
use exi::dom::{Document, NodeId};

use crate::xdm::{TreeView, XdmNodeKind};
use crate::xpath::eval::ncname;
use crate::xpath::{
    BinaryOp, DecimalFormat, DynamicContext, Expr, HostFunctions, NameTest,
    QNameRef, SequenceType, StaticContext, parse,
};
use crate::xslt::avt::ValueTemplate;
use crate::xslt::pattern::Pattern;
use crate::{Error, ErrorCode, Result};

/// The XSLT namespace URI.
pub const XSL_NS: &str = "http://www.w3.org/1999/XSL/Transform";

/// A template mode selector (`#default`, named QName, `#all`, or
/// `#current`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModeName {
    Default,
    Named(OwnedName),
    All,
    Current,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OnNoMatch {
    TextOnlyCopy,
    ShallowCopy,
    DeepCopy,
    ShallowSkip,
    DeepSkip,
    Fail,
}

impl ModeName {
    /// Tests whether a template mode matches an active mode.
    pub(crate) fn matches(&self, active: &ModeName) -> bool {
        match (self, active) {
            (ModeName::All, _) | (_, ModeName::All) => true,
            (ModeName::Default, ModeName::Default) => true,
            (ModeName::Named(a), ModeName::Named(b)) => {
                a.as_name().is(b.as_name().uri(), b.as_name().local_name())
            }
            _ => false,
        }
    }
}

/// A compiled `<xsl:sort>` key.
#[derive(Clone, Debug)]
pub struct SortKey {
    pub select: Expr,
    pub descending: bool,
    pub numeric: bool,
    pub static_ctx: StaticContext,
}

/// A compiled `<xsl:accumulator>`.
#[derive(Clone, Debug)]
pub struct Accumulator {
    pub name: OwnedName,
    pub initial: Expr,
    pub rules: Vec<AccumulatorRule>,
    pub static_ctx: StaticContext,
}

/// A compiled `<xsl:accumulator-rule>`.
#[derive(Clone, Debug)]
pub struct AccumulatorRule {
    pub pattern: Pattern,
    /// Fires when the node is left (`phase="end"`), not entered.
    pub end: bool,
    pub value: Vec<Instruction>,
    pub static_ctx: StaticContext,
}

/// A compiled `<xsl:merge-source>`.
#[derive(Clone, Debug)]
pub struct MergeSource {
    pub name: Option<Box<str>>,
    pub for_each_item: Option<Expr>,
    pub for_each_source: Option<Expr>,
    pub select: Expr,
    /// Whether to sort the input first; otherwise it must be sorted.
    pub sort: bool,
    pub keys: Vec<MergeKey>,
    pub static_ctx: StaticContext,
}

/// A compiled `<xsl:merge-key>`.
#[derive(Clone, Debug)]
pub struct MergeKey {
    pub value: Vec<Instruction>,
    pub descending: bool,
    pub numeric: bool,
}

/// A variable or parameter initializer.
#[derive(Clone, Debug)]
pub enum VarValue {
    Typed(Box<VarValue>, Box<SequenceType>),
    /// Raise this error if no value is supplied by the caller.
    Required(ErrorCode),
    Select(Expr),
    Body(Vec<Instruction>),
    Sequence(Vec<Instruction>, Option<QNameRef>),
}

/// A compiled `<xsl:param>` or `<xsl:with-param>`.
#[derive(Clone, Debug)]
pub struct ParamDecl {
    pub declared_type: Option<SequenceType>,
    pub name: OwnedName,
    pub default: Option<VarValue>,
    pub tunnel: bool,
    pub static_ctx: StaticContext,
}

/// A compiled `<xsl:catch>` clause inside `<xsl:try>`.
#[derive(Clone, Debug)]
pub struct CatchClause {
    pub errors: Vec<Box<str>>,
    pub body: Vec<Instruction>,
    pub static_ctx: StaticContext,
}

/// A compiled `<xsl:strip-space>` or `<xsl:preserve-space>` rule.
#[derive(Clone, Debug)]
pub(crate) struct SpaceRule {
    pub test: NameTest,
    pub strip: bool,
    pub precedence: usize,
    pub order: usize,
    pub static_ctx: StaticContext,
}

/// A compiled `<xsl:key>` declaration.
#[derive(Clone, Debug)]
pub struct KeyDecl {
    pub name: OwnedName,
    pub match_pattern: Pattern,
    pub use_expr: VarValue,
    pub static_ctx: StaticContext,
}

/// A compiled `<xsl:function>` declaration.
#[derive(Clone, Debug)]
pub struct FunctionDecl {
    pub result_type: Option<SequenceType>,
    pub exposed: bool,
    pub name: OwnedName,
    pub precedence: usize,
    pub order: usize,
    pub params: Vec<ParamDecl>,
    pub body: Vec<Instruction>,
    pub static_ctx: StaticContext,
}

impl FunctionDecl {
    pub(crate) fn arities(&self) -> core::ops::RangeInclusive<usize> {
        let min =
            self.params.iter().take_while(|p| p.default.is_none()).count();
        min..=self.params.len()
    }
}

/// Grouping criteria for `<xsl:for-each-group>`.
#[derive(Clone, Debug)]
pub enum GroupSpec {
    GroupBy(Expr),
    GroupAdjacent(Expr),
    GroupStartingWith(Pattern),
    GroupEndingWith(Pattern),
}

/// Counting level for `<xsl:number>`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum NumberLevel {
    Single,
    Multiple,
    Any,
}

/// A compiled `<xsl:template>`.
#[derive(Clone, Debug)]
pub struct Template {
    pub result_type: Option<SequenceType>,
    pub context_type: Option<SequenceType>,
    pub match_pattern: Option<Pattern>,
    pub name: Option<OwnedName>,
    pub modes: Vec<ModeName>,
    pub priority: Option<f64>,
    pub precedence: usize,
    pub order: usize,
    pub params: Vec<ParamDecl>,
    pub body: Vec<Instruction>,
    pub static_ctx: StaticContext,
}

/// A compiled `<xsl:output>` declaration.
///
/// ```
/// use exege::xslt::OutputProperties;
/// let props = OutputProperties::default();
/// assert_eq!(props.method(), "xml");
/// assert!(!props.indent());
/// assert!(!props.omit_xml_declaration());
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputProperties {
    pub method: Box<str>,
    pub indent: bool,
    pub omit_xml_declaration: bool,
}

impl Default for OutputProperties {
    fn default() -> Self {
        OutputProperties {
            method: "xml".into(),
            indent: false,
            omit_xml_declaration: false,
        }
    }
}

impl OutputProperties {
    /// Returns the output method (default `"xml"`).
    ///
    /// ```
    /// use exege::xslt::OutputProperties;
    /// assert_eq!(OutputProperties::default().method(), "xml");
    /// ```
    pub fn method(&self) -> &str {
        &self.method
    }

    /// Returns whether indentation was requested (`indent="yes"`).
    ///
    /// ```
    /// use exege::xslt::OutputProperties;
    /// assert!(!OutputProperties::default().indent());
    /// ```
    pub fn indent(&self) -> bool {
        self.indent
    }

    /// Returns whether `omit-xml-declaration="yes"` was requested.
    ///
    /// ```
    /// use exege::xslt::OutputProperties;
    /// assert!(!OutputProperties::default().omit_xml_declaration());
    /// ```
    pub fn omit_xml_declaration(&self) -> bool {
        self.omit_xml_declaration
    }
}

/// A compiled `<xsl:attribute-set>` declaration.
#[derive(Clone, Debug)]
pub(crate) struct AttributeSetDecl {
    pub name: OwnedName,
    pub use_attribute_sets: Vec<OwnedName>,
    pub attrs: Vec<Instruction>,
    pub precedence: usize,
    pub order: usize,
    pub static_ctx: StaticContext,
}

/// A single compiled XSLT instruction.
#[derive(Clone, Debug)]
pub enum Instruction {
    LiteralElement {
        name: OwnedName,
        attrs: Vec<(OwnedName, ValueTemplate)>,
        use_attribute_sets: Vec<OwnedName>,
        namespaces: Vec<(Option<Box<str>>, Box<str>)>,
        body: Vec<Instruction>,
        static_ctx: StaticContext,
    },
    LiteralText(Box<str>),
    TextTemplate {
        template: ValueTemplate,
        static_ctx: StaticContext,
    },
    ValueOf {
        select: Option<Expr>,
        body: Vec<Instruction>,
        separator: Option<ValueTemplate>,
        static_ctx: StaticContext,
    },
    ApplyTemplates {
        select: Option<Expr>,
        mode: ModeName,
        sorts: Vec<SortKey>,
        with_params: Vec<ParamDecl>,
        static_ctx: StaticContext,
    },
    CallTemplate {
        fallback: Option<Vec<Instruction>>,
        name: OwnedName,
        with_params: Vec<ParamDecl>,
        static_ctx: StaticContext,
    },
    ForEach {
        select: Expr,
        sorts: Vec<SortKey>,
        body: Vec<Instruction>,
        static_ctx: StaticContext,
    },
    If {
        test: Expr,
        body: Vec<Instruction>,
        static_ctx: StaticContext,
    },
    Choose {
        when: Vec<(Expr, Vec<Instruction>, StaticContext)>,
        otherwise: Vec<Instruction>,
    },
    Variable {
        name: OwnedName,
        value: VarValue,
        static_ctx: StaticContext,
    },
    Copy {
        use_attribute_sets: Vec<OwnedName>,
        body: Vec<Instruction>,
    },
    CopyOf {
        select: Expr,
        static_ctx: StaticContext,
    },
    Element {
        name: ValueTemplate,
        namespace: Option<ValueTemplate>,
        use_attribute_sets: Vec<OwnedName>,
        body: Vec<Instruction>,
        static_ctx: StaticContext,
    },
    Attribute {
        name: ValueTemplate,
        namespace: Option<ValueTemplate>,
        select: Option<Expr>,
        body: Vec<Instruction>,
        static_ctx: StaticContext,
    },
    Comment {
        select: Option<Expr>,
        body: Vec<Instruction>,
        static_ctx: StaticContext,
    },
    ProcessingInstruction {
        name: ValueTemplate,
        select: Option<Expr>,
        body: Vec<Instruction>,
        static_ctx: StaticContext,
    },
    SequenceBody(Vec<Instruction>),
    OnEmpty(Vec<Instruction>),
    /// `xsl:merge`: the action once for each group of items with equal
    /// keys, taken from every source in key order.
    Merge {
        sources: Vec<MergeSource>,
        action: Vec<Instruction>,
    },
    /// `xsl:on-non-empty`: output in its place only when the other
    /// instructions of its sequence constructor give something.
    OnNonEmpty(Vec<Instruction>),
    Sequence {
        select: Expr,
        static_ctx: StaticContext,
    },
    ForEachGroup {
        select: Expr,
        spec: GroupSpec,
        sorts: Vec<SortKey>,
        body: Vec<Instruction>,
        static_ctx: StaticContext,
    },
    Number {
        value: Option<Expr>,
        select: Option<Expr>,
        start_at: Option<ValueTemplate>,
        grouping: Option<(ValueTemplate, ValueTemplate)>,
        count: Option<Pattern>,
        from: Option<Pattern>,
        level: NumberLevel,
        format: ValueTemplate,
        static_ctx: StaticContext,
    },
    ApplyImports {
        with_params: Vec<ParamDecl>,
        static_ctx: StaticContext,
    },
    NextMatch {
        with_params: Vec<ParamDecl>,
        static_ctx: StaticContext,
    },
    Try {
        body: Vec<Instruction>,
        catches: Vec<CatchClause>,
        static_ctx: StaticContext,
    },
    Message {
        select: Option<Expr>,
        body: Vec<Instruction>,
        terminate: ValueTemplate,
        static_ctx: StaticContext,
    },
    AnalyzeString {
        select: Expr,
        regex: ValueTemplate,
        flags: ValueTemplate,
        matching: Vec<Instruction>,
        non_matching: Vec<Instruction>,
        static_ctx: StaticContext,
    },
    ResultDocument {
        href: ValueTemplate,
        body: Vec<Instruction>,
        static_ctx: StaticContext,
    },
    /// `xsl:perform-sort`: the items of `select`, or of the body,
    /// sorted.
    PerformSort {
        select: Option<Expr>,
        sorts: Vec<SortKey>,
        body: Vec<Instruction>,
        static_ctx: StaticContext,
    },
    /// `xsl:map`: the maps the body returns, merged. Without
    /// `duplicates`, a key in two of them raises XTDE3365.
    Map {
        body: Vec<Instruction>,
        duplicates: Option<Expr>,
        static_ctx: StaticContext,
    },
    /// `xsl:map-entry`: a map of one key.
    MapEntry {
        key: Expr,
        value: Vec<Instruction>,
        static_ctx: StaticContext,
    },
    /// `xsl:array`: each item of the body is a member, except that
    /// `xsl:array-member` gives one member of any length.
    Array(Vec<Instruction>),
    /// `xsl:array-member`, inside `xsl:array`.
    ArrayMember(Vec<Instruction>),
    /// `xsl:document`: a new document node.
    Document(Vec<Instruction>),
    /// `xsl:source-document`: the body with the document at `href` as
    /// the context item.
    SourceDocument {
        href: ValueTemplate,
        body: Vec<Instruction>,
        static_ctx: StaticContext,
    },
    /// `xsl:namespace`: a namespace node.
    Namespace {
        name: ValueTemplate,
        value: Vec<Instruction>,
        static_ctx: StaticContext,
    },
    /// `xsl:where-populated`: the body without its empty nodes.
    WherePopulated(Vec<Instruction>),
    /// `xsl:iterate`: the body once for each item of `select`, with
    /// `params` carried from one item to the next.
    Iterate {
        select: Expr,
        params: Vec<ParamDecl>,
        on_completion: Option<Vec<Instruction>>,
        body: Vec<Instruction>,
        static_ctx: StaticContext,
    },
    /// `xsl:next-iteration`: the parameters for the next item.
    NextIteration(Vec<ParamDecl>),
    /// `xsl:break`: its content, then the end of `xsl:iterate`.
    Break(Vec<Instruction>),
}

/// A stylesheet module returned by a [`ModuleResolver`].
///
/// `uri` must be a canonical identifier for the module so circular
/// includes/imports and diamond imports are detected accurately even
/// when referenced through different relative `href` spellings.
#[derive(Copy, Clone)]
pub struct ResolvedModule<'a, 'g> {
    pub uri: &'a str,
    pub document: &'a Document<'g>,
}

/// Capability-based resolver for `xsl:include` and `xsl:import`.
///
/// `exege` never accesses the filesystem or network directly. Callers
/// decide which stylesheet modules an untrusted stylesheet may load.
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xslt::{CompileOptions, MemoryResolver, Stylesheet};
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let lib = Document::parse_xml(
///     &strings,
///     br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
///       <xsl:template match="b"><strong><xsl:apply-templates/></strong></xsl:template>
///     </xsl:stylesheet>"#,
/// )?;
/// let main = Document::parse_xml(
///     &strings,
///     br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
///       <xsl:import href="lib.xsl"/>
///       <xsl:template match="/"><div><xsl:apply-templates/></div></xsl:template>
///     </xsl:stylesheet>"#,
/// )?;
/// let mut resolver = MemoryResolver::new();
/// resolver.add("lib.xsl", &lib);
/// let opts = CompileOptions::new()
///     .with_resolver(&resolver)
///     .with_base_uri("main.xsl");
/// let sheet = Stylesheet::compile_with(&main, &opts)?;
/// assert_eq!(sheet.template_count(), 2);
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
pub trait ModuleResolver<'g> {
    /// Resolves `href` relative to `base_uri` and returns the module
    /// document and its canonical URI.
    fn resolve<'a>(
        &'a self,
        href: &str,
        base_uri: Option<&str>,
    ) -> Result<ResolvedModule<'a, 'g>>;
}

/// An in-memory [`ModuleResolver`] with pure-string relative path
/// resolution and traversal protection.
///
/// Rejects URI schemes (containing `:`), null bytes, and `..` segments
/// that escape above the root.
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::ErrorCode;
/// use exege::xslt::{MemoryResolver, ModuleResolver};
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let doc = Document::new(&strings);
/// let mut resolver = MemoryResolver::new();
/// resolver.add("shared/common.xsl", &doc);
/// assert_eq!(
///     resolver.resolve("../shared/common.xsl", Some("pages/main.xsl"))?.uri,
///     "shared/common.xsl"
/// );
/// assert_eq!(
///     resolver.resolve("../../secret.xsl", Some("pages/main.xsl")).err().unwrap().code(),
///     ErrorCode::Xtse0165
/// );
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
#[derive(Default)]
pub struct MemoryResolver<'a, 'g> {
    modules: Vec<(Box<str>, &'a Document<'g>)>,
}

impl<'a, 'g> MemoryResolver<'a, 'g> {
    /// Creates an empty in-memory module resolver.
    ///
    /// ```
    /// use exege::xslt::MemoryResolver;
    /// let r: MemoryResolver<'_, '_> = MemoryResolver::new();
    /// assert!(r.is_empty());
    /// ```
    pub fn new() -> Self {
        MemoryResolver { modules: Vec::new() }
    }

    /// Returns true if no modules are registered.
    ///
    /// ```
    /// use exege::xslt::MemoryResolver;
    /// let r: MemoryResolver<'_, '_> = MemoryResolver::new();
    /// assert!(r.is_empty());
    /// ```
    pub fn is_empty(&self) -> bool {
        self.modules.is_empty()
    }

    /// Registers a parsed stylesheet document under a canonical `uri`.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::MemoryResolver;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let doc = Document::new(&strings);
    /// let mut r = MemoryResolver::new();
    /// r.add("lib.xsl", &doc);
    /// assert!(!r.is_empty());
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn add(&mut self, uri: &str, doc: &'a Document<'g>) {
        let key = normalize_relative_path(uri, None)
            .unwrap_or_else(|_| uri.to_string())
            .into_boxed_str();
        if let Some((_, slot)) =
            self.modules.iter_mut().find(|(k, _)| *k == key)
        {
            *slot = doc;
        } else {
            self.modules.push((key, doc));
        }
    }
}

impl<'g> ModuleResolver<'g> for MemoryResolver<'_, 'g> {
    fn resolve<'b>(
        &'b self,
        href: &str,
        base_uri: Option<&str>,
    ) -> Result<ResolvedModule<'b, 'g>> {
        let key = normalize_relative_path(href, base_uri)?;
        self.modules
            .iter()
            .find(|(k, _)| k.as_ref() == key.as_str())
            .map(|(k, doc)| ResolvedModule { uri: k.as_ref(), document: doc })
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::Xtse0165,
                    "module not found or not permitted",
                )
            })
    }
}

/// Capability-based resolver for `fn:doc()` and `fn:doc-available()`.
///
/// `exege` never accesses the filesystem or network directly. Callers
/// pass an explicit [`DocumentResolver`] to
/// `Stylesheet::transform_with_docs` to allow specific document URIs.
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xslt::{DocumentResolver, MemoryDocResolver};
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let doc = Document::parse_xml(&strings, br#"<data>ok</data>"#)?;
/// let mut r = MemoryDocResolver::new();
/// r.add("data.xml", &doc);
/// assert!(r.resolve("data.xml").is_ok());
/// assert!(r.resolve("secret.xml").is_err());
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
pub trait DocumentResolver<'g> {
    /// Resolves `uri` to a borrowed [`Document`], or returns
    /// [`ErrorCode::Fodc0002`].
    fn resolve<'a>(&'a self, uri: &str) -> Result<&'a Document<'g>>;

    /// Returns any preloaded `(uri, doc)` pairs so `fn:doc()` can
    /// register them into the XPath [`DocSet`](crate::xdm::DocSet) up
    /// front for path navigation.
    fn preloaded(&self) -> Vec<(&str, &Document<'g>)> {
        Vec::new()
    }
}

/// In-memory [`DocumentResolver`] for `fn:doc()` and
/// `fn:doc-available()`.
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xslt::{DocumentResolver, MemoryDocResolver};
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let doc = Document::new(&strings);
/// let mut r = MemoryDocResolver::new();
/// assert!(r.is_empty());
/// r.add("a.xml", &doc);
/// assert!(!r.is_empty());
/// assert!(r.resolve("a.xml").is_ok());
/// # Ok::<(), exi::Error>(())
/// ```
#[derive(Default)]
pub struct MemoryDocResolver<'a, 'g> {
    docs: Vec<(Box<str>, &'a Document<'g>)>,
}

impl<'a, 'g> MemoryDocResolver<'a, 'g> {
    /// Creates an empty in-memory document resolver.
    ///
    /// ```
    /// use exege::xslt::MemoryDocResolver;
    /// let r: MemoryDocResolver<'_, '_> = MemoryDocResolver::new();
    /// assert!(r.is_empty());
    /// ```
    pub fn new() -> Self {
        MemoryDocResolver { docs: Vec::new() }
    }

    /// Returns true if no documents are registered.
    ///
    /// ```
    /// use exege::xslt::MemoryDocResolver;
    /// let r: MemoryDocResolver<'_, '_> = MemoryDocResolver::new();
    /// assert!(r.is_empty());
    /// ```
    pub fn is_empty(&self) -> bool {
        self.docs.is_empty()
    }

    /// Registers a document under `uri`.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::MemoryDocResolver;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let doc = Document::new(&strings);
    /// let mut r = MemoryDocResolver::new();
    /// r.add("items.xml", &doc);
    /// assert!(!r.is_empty());
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn add(&mut self, uri: &str, doc: &'a Document<'g>) {
        if let Some((_, slot)) =
            self.docs.iter_mut().find(|(k, _)| k.as_ref() == uri)
        {
            *slot = doc;
        } else {
            self.docs.push((uri.into(), doc));
        }
    }
}

impl<'g> DocumentResolver<'g> for MemoryDocResolver<'_, 'g> {
    fn resolve<'b>(&'b self, uri: &str) -> Result<&'b Document<'g>> {
        self.docs
            .iter()
            .find(|(k, _)| k.as_ref() == uri)
            .map(|(_, d)| *d)
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::Fodc0002,
                    format!("document not available: {uri}"),
                )
            })
    }

    fn preloaded(&self) -> Vec<(&str, &Document<'g>)> {
        self.docs.iter().map(|(k, d)| (k.as_ref(), *d)).collect()
    }
}

/// Sandboxed directory-backed [`ModuleResolver`] (feature `std`).
///
/// Preloads files beneath a canonicalized root directory using a
/// caller-supplied parser closure, ensuring zero filesystem I/O occurs
/// during compilation. Symlinks pointing outside `root`, URI schemes,
/// null bytes, and `..` escapes are rejected uniformly with
/// [`ErrorCode::Xtse0165`].
///
/// ```no_run
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xslt::{DirResolver, ModuleResolver};
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let resolver = DirResolver::load_with("stylesheets", |bytes| {
///     Ok(Document::parse_xml(&strings, bytes)?)
/// })?;
/// let _module = resolver.resolve("common.xsl", Some("main.xsl"))?;
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
#[cfg(feature = "std")]
pub struct DirResolver<'g> {
    root: std::path::PathBuf,
    modules: Vec<(Box<str>, Document<'g>)>,
}

#[cfg(feature = "std")]
impl<'g> DirResolver<'g> {
    /// Recursively preloads stylesheet files under `root` using
    /// `parse` (supporting XML, EXI, or schema-informed EXI).
    ///
    /// ```no_run
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::DirResolver;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let resolver = DirResolver::load_with("styles", |bytes| {
    ///     Ok(Document::parse_xml(&strings, bytes)?)
    /// })?;
    /// assert!(resolver.root().is_absolute());
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn load_with(
        root: impl AsRef<std::path::Path>,
        mut parse: impl FnMut(&[u8]) -> Result<Document<'g>>,
    ) -> Result<Self> {
        let canon_root =
            std::fs::canonicalize(root.as_ref()).map_err(|_| {
                Error::new(
                    ErrorCode::Xtse0165,
                    "module root directory is not accessible",
                )
            })?;
        let mut modules = Vec::new();
        load_dir_recursive(
            &canon_root,
            &canon_root,
            &mut parse,
            &mut modules,
        )?;
        Ok(DirResolver { root: canon_root, modules })
    }

    /// Returns the canonicalized root directory path.
    ///
    /// ```no_run
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::DirResolver;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let resolver = DirResolver::load_with("styles", |bytes| {
    ///     Ok(Document::parse_xml(&strings, bytes)?)
    /// })?;
    /// assert!(resolver.root().exists());
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn root(&self) -> &std::path::Path {
        &self.root
    }

    /// Returns the number of preloaded modules.
    ///
    /// ```no_run
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::DirResolver;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let resolver = DirResolver::load_with("styles", |bytes| {
    ///     Ok(Document::parse_xml(&strings, bytes)?)
    /// })?;
    /// let _count = resolver.len();
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn len(&self) -> usize {
        self.modules.len()
    }

    /// Returns true if no modules were loaded.
    ///
    /// ```no_run
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::DirResolver;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let resolver = DirResolver::load_with("styles", |bytes| {
    ///     Ok(Document::parse_xml(&strings, bytes)?)
    /// })?;
    /// let _empty = resolver.is_empty();
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn is_empty(&self) -> bool {
        self.modules.is_empty()
    }
}

#[cfg(feature = "std")]
fn load_dir_recursive<'g>(
    root: &std::path::Path,
    dir: &std::path::Path,
    parse: &mut impl FnMut(&[u8]) -> Result<Document<'g>>,
    out: &mut Vec<(Box<str>, Document<'g>)>,
) -> Result<()> {
    let entries = std::fs::read_dir(dir).map_err(|_| {
        Error::new(ErrorCode::Xtse0165, "failed to read module directory")
    })?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(canon) = std::fs::canonicalize(&path) else {
            continue;
        };
        if !canon.starts_with(root) {
            continue;
        }
        if canon.is_dir() {
            load_dir_recursive(root, &canon, parse, out)?;
        } else if canon.is_file() {
            let Ok(rel) = canon.strip_prefix(root) else {
                continue;
            };
            let rel_str = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            if rel_str.is_empty() {
                continue;
            }
            let Ok(bytes) = std::fs::read(&canon) else {
                continue;
            };
            if let Ok(doc) = parse(&bytes) {
                out.push((rel_str.into_boxed_str(), doc));
            }
        }
    }
    Ok(())
}

#[cfg(feature = "std")]
impl<'g> ModuleResolver<'g> for DirResolver<'g> {
    fn resolve<'b>(
        &'b self,
        href: &str,
        base_uri: Option<&str>,
    ) -> Result<ResolvedModule<'b, 'g>> {
        let key = normalize_relative_path(href, base_uri)?;
        let candidate = self.root.join(&key);
        let canon = std::fs::canonicalize(&candidate).map_err(|_| {
            Error::new(
                ErrorCode::Xtse0165,
                "module not found or not permitted",
            )
        })?;
        if !canon.starts_with(&self.root) {
            return Err(Error::new(
                ErrorCode::Xtse0165,
                "module not found or not permitted",
            ));
        }
        self.modules
            .iter()
            .find(|(k, _)| k.as_ref() == key.as_str())
            .map(|(k, doc)| ResolvedModule { uri: k.as_ref(), document: doc })
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::Xtse0165,
                    "module not found or not permitted",
                )
            })
    }
}

fn normalize_relative_path(
    href: &str,
    base_uri: Option<&str>,
) -> Result<String> {
    if href.is_empty() || href.contains('\0') || href.contains(':') {
        return Err(Error::new(
            ErrorCode::Xtse0165,
            "module not found or not permitted",
        ));
    }
    let mut parts: Vec<&str> = Vec::new();
    let base = base_uri.filter(|_| !href.starts_with('/'));
    if let Some((dir, _)) = base.and_then(|b| b.rsplit_once('/')) {
        for seg in dir.split('/') {
            if seg.is_empty() || seg == "." {
                continue;
            }
            if seg == ".." {
                if parts.pop().is_none() {
                    return Err(Error::new(
                        ErrorCode::Xtse0165,
                        "module not found or not permitted",
                    ));
                }
            } else {
                parts.push(seg);
            }
        }
    }
    for seg in href.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if parts.pop().is_none() {
                return Err(Error::new(
                    ErrorCode::Xtse0165,
                    "module not found or not permitted",
                ));
            }
        } else {
            parts.push(seg);
        }
    }
    if parts.is_empty() {
        return Err(Error::new(
            ErrorCode::Xtse0165,
            "module not found or not permitted",
        ));
    }
    Ok(parts.join("/"))
}

/// Options for [`Stylesheet::compile_with`].
///
/// By default there is no [`ModuleResolver`], so any `xsl:include` or
/// `xsl:import` fails with [`ErrorCode::Xtse0165`].
///
/// ```
/// use exege::xslt::CompileOptions;
/// let opts: CompileOptions<'_, '_> = CompileOptions::new()
///     .with_max_depth(8)
///     .with_max_modules(16);
/// assert_eq!(opts.max_depth(), 8);
/// assert_eq!(opts.max_modules(), 16);
/// ```
#[derive(Clone)]
pub struct CompileOptions<'r, 'g> {
    pub(crate) root: Option<NodeId>,
    pub(crate) static_params: Vec<(OwnedName, crate::xdm::Sequence)>,
    resolver: Option<&'r dyn ModuleResolver<'g>>,
    base_uri: Option<Box<str>>,
    max_depth: usize,
    max_modules: usize,
}

impl<'r, 'g> Default for CompileOptions<'r, 'g> {
    fn default() -> Self {
        CompileOptions::new()
    }
}

impl<'r, 'g> CompileOptions<'r, 'g> {
    /// Creates default compile options (no resolver, `max_depth = 32`,
    /// `max_modules = 64`).
    ///
    /// ```
    /// use exege::xslt::CompileOptions;
    /// let opts: CompileOptions<'_, '_> = CompileOptions::new();
    /// assert_eq!(opts.max_depth(), 32);
    /// assert_eq!(opts.max_modules(), 64);
    /// ```
    pub fn new() -> Self {
        CompileOptions {
            root: None,
            static_params: Vec::new(),
            resolver: None,
            base_uri: None,
            max_depth: 32,
            max_modules: 64,
        }
    }

    /// Sets the [`ModuleResolver`] used for `xsl:include` and
    /// `xsl:import`.
    ///
    /// ```
    /// use exege::xslt::{CompileOptions, MemoryResolver};
    /// let r: MemoryResolver<'_, '_> = MemoryResolver::new();
    /// let _opts = CompileOptions::new().with_resolver(&r);
    /// ```
    pub fn with_resolver(
        mut self,
        resolver: &'r dyn ModuleResolver<'g>,
    ) -> Self {
        self.resolver = Some(resolver);
        self
    }

    /// Sets the base URI of the root stylesheet module.
    ///
    /// ```
    /// use exege::xslt::CompileOptions;
    /// let opts: CompileOptions<'_, '_> =
    ///     CompileOptions::new().with_base_uri("app/main.xsl");
    /// assert_eq!(opts.base_uri(), Some("app/main.xsl"));
    /// ```
    pub fn with_base_uri(mut self, uri: &str) -> Self {
        self.base_uri = Some(uri.into());
        self
    }

    /// Sets the maximum include/import nesting depth.
    ///
    /// ```
    /// use exege::xslt::CompileOptions;
    /// let opts: CompileOptions<'_, '_> = CompileOptions::new().with_max_depth(4);
    /// assert_eq!(opts.max_depth(), 4);
    /// ```
    pub fn with_max_depth(mut self, max_depth: usize) -> Self {
        self.max_depth = max_depth;
        self
    }

    /// Sets the maximum total number of modules loaded per stylesheet.
    ///
    /// ```
    /// use exege::xslt::CompileOptions;
    /// let opts: CompileOptions<'_, '_> =
    ///     CompileOptions::new().with_max_modules(10);
    /// assert_eq!(opts.max_modules(), 10);
    /// ```
    pub fn with_max_modules(mut self, max_modules: usize) -> Self {
        self.max_modules = max_modules;
        self
    }

    /// Returns the configured root base URI, if any.
    ///
    /// ```
    /// use exege::xslt::CompileOptions;
    /// let opts: CompileOptions<'_, '_> = CompileOptions::new();
    /// assert_eq!(opts.base_uri(), None);
    /// ```
    pub fn base_uri(&self) -> Option<&str> {
        self.base_uri.as_deref()
    }

    /// Returns the maximum include/import nesting depth.
    ///
    /// ```
    /// use exege::xslt::CompileOptions;
    /// let opts: CompileOptions<'_, '_> = CompileOptions::new();
    /// assert_eq!(opts.max_depth(), 32);
    /// ```
    pub fn max_depth(&self) -> usize {
        self.max_depth
    }

    /// Returns the maximum total number of modules loaded.
    ///
    /// ```
    /// use exege::xslt::CompileOptions;
    /// let opts: CompileOptions<'_, '_> = CompileOptions::new();
    /// assert_eq!(opts.max_modules(), 64);
    /// ```
    pub fn max_modules(&self) -> usize {
        self.max_modules
    }
}

/// A compiled global `xsl:variable` or `xsl:param`.
#[derive(Clone, Debug)]
pub(crate) struct GlobalDecl {
    pub declared_type: Option<SequenceType>,
    pub name: OwnedName,
    pub default: Option<VarValue>,
    pub is_param: bool,
    pub precedence: usize,
    pub order: usize,
    pub static_ctx: StaticContext,
}

/// A compiled XSLT 4.0 stylesheet ready to run against source
/// [`exi::dom::Document`]s.
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xslt::Stylesheet;
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
///   <xsl:template match="/"><ok/></xsl:template>
/// </xsl:stylesheet>"#;
/// let xsl_doc = Document::parse_xml(&strings, xsl)?;
/// let sheet = Stylesheet::compile(&xsl_doc)?;
/// assert_eq!(sheet.template_count(), 1);
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
#[derive(Clone, Debug)]
pub struct Stylesheet {
    pub(crate) multiple_match: Vec<(ModeName, bool)>,
    pub(crate) modes: Vec<(ModeName, OnNoMatch)>,
    pub(crate) default_mode: ModeName,
    pub(crate) version: Box<str>,
    pub(crate) templates: Vec<Template>,
    pub(crate) keys: Vec<KeyDecl>,
    pub(crate) functions: Vec<FunctionDecl>,
    pub(crate) globals: Vec<GlobalDecl>,
    pub(crate) space_rules: Vec<SpaceRule>,
    pub(crate) attribute_sets: Vec<AttributeSetDecl>,
    pub(crate) output: OutputProperties,
    pub(crate) serialization: Serialization,
    pub(crate) accumulators: Vec<Accumulator>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Serialization {
    pub cdata: Vec<OwnedName>,
    pub suppress: Vec<OwnedName>,
    pub replacements: BTreeMap<char, String>,
}

struct CharacterMap {
    name: OwnedName,
    precedence: usize,
    uses: Vec<OwnedName>,
    replacements: BTreeMap<char, String>,
}

fn resolve_character_map(
    name: &OwnedName,
    maps: &[CharacterMap],
    active: &mut Vec<usize>,
    cache: &mut [Option<BTreeMap<char, String>>],
) -> Result<usize> {
    let (index, map) = maps
        .iter()
        .enumerate()
        .filter(|(_, m)| m.name == *name)
        .max_by_key(|(_, m)| m.precedence)
        .ok_or_else(|| {
            Error::new(ErrorCode::Xtse1590, "unknown character map")
        })?;
    if cache[index].is_some() {
        return Ok(index);
    }
    if active.contains(&index) {
        return Err(Error::new(
            ErrorCode::Xtse1600,
            "circular character map reference",
        ));
    }
    if active.len() >= 64 {
        return Err(Error::new(
            ErrorCode::LimitExceeded,
            "character map nesting limit",
        ));
    }
    active.push(index);
    let mut chars = BTreeMap::new();
    for parent in &map.uses {
        let i = resolve_character_map(parent, maps, active, cache)?;
        chars.extend(cache[i].as_ref().unwrap().clone());
    }
    active.pop();
    chars.extend(map.replacements.clone());
    cache[index] = Some(chars);
    Ok(index)
}

struct ModeProperty {
    mode: ModeName,
    name: String,
    value: String,
    precedence: usize,
    conflict: bool,
}

struct ModuleCompiler<'r, 'g> {
    properties: Vec<ModeProperty>,
    opts: &'r CompileOptions<'r, 'g>,
    active_stack: Vec<Box<str>>,
    visited: Vec<Box<str>>,
    multiple_match: Vec<(ModeName, bool)>,
    modes: Vec<(ModeName, OnNoMatch)>,
    default_mode: ModeName,
    loaded_modules: usize,
    next_precedence: usize,
    templates: Vec<Template>,
    keys: Vec<KeyDecl>,
    functions: Vec<FunctionDecl>,
    globals: Vec<GlobalDecl>,
    space_rules: Vec<SpaceRule>,
    attribute_sets: Vec<AttributeSetDecl>,
    output: OutputProperties,
    serialization: Serialization,
    character_maps: Vec<CharacterMap>,
    use_maps: Vec<OwnedName>,
    accumulators: Vec<Accumulator>,
    /// Every module's `xsl:decimal-format` declarations so far.
    decimal_formats: Vec<NamedFormat>,
    /// Every module's `xsl:namespace-alias` declarations so far.
    aliases: Vec<Alias>,
    /// Static parameters and variables so far, for `use-when`.
    statics: Vec<(OwnedName, crate::xdm::Sequence)>,
}

/// A namespace alias: the stylesheet URI, and the result prefix and URI
/// that replace it.
type Alias = (Box<str>, Option<Box<str>>, Box<str>);

/// A decimal format and its name, `None` for the default one.
type NamedFormat = (Option<OwnedName>, DecimalFormat);

impl<'r, 'g> ModuleCompiler<'r, 'g> {
    /// Adds or extends a decimal format from `xsl:decimal-format`.
    /// Declarations with one name combine, later ones winning. A bad
    /// value raises XTSE0020; two properties sharing a character,
    /// XTSE1300.
    fn add_decimal_format(
        &mut self,
        el: NodeId,
        view: &TreeView<'_, '_>,
    ) -> Result<()> {
        let name = match view.document().attribute(el, "name") {
            Some(raw) => Some(resolve_attr_qname(&raw, el, view)?),
            None => None,
        };
        let same = |n: &Option<OwnedName>| match (n, &name) {
            (None, None) => true,
            (Some(a), Some(b)) => {
                a.as_name().is(b.as_name().uri(), b.as_name().local_name())
            }
            _ => false,
        };
        let mut df = self
            .decimal_formats
            .iter()
            .find(|(n, _)| same(n))
            .map(|(_, d)| d.clone())
            .unwrap_or_default();
        for a in view.attributes(el) {
            let Some(an) = view.node_name(a) else { continue };
            if !an.uri().is_empty() || an.local_name() == "name" {
                continue;
            }
            df.set(an.local_name(), &view.string_value(a)).map_err(|e| {
                Error::new(ErrorCode::Xtse0020, e.detail().to_string())
            })?;
        }
        df.validate().map_err(|e| {
            Error::new(ErrorCode::Xtse1300, e.detail().to_string())
        })?;
        self.decimal_formats.retain(|(n, _)| !same(n));
        self.decimal_formats.push((name, df));
        Ok(())
    }

    fn compile_module(
        &mut self,
        doc: &Document<'g>,
        base_uri: Option<&str>,
        forced_precedence: Option<usize>,
        root: Option<NodeId>,
    ) -> Result<Box<str>> {
        if self.active_stack.len() > self.opts.max_depth {
            return Err(Error::new(
                ErrorCode::Xtse0165,
                "include/import nesting exceeds max_depth",
            ));
        }
        let view = TreeView::new(doc);
        let Some(root) = root.or_else(|| doc.root()) else {
            return Err(Error::new(
                ErrorCode::Xtse0150,
                "stylesheet document has no root element",
            ));
        };
        let Some(root_name) = view.node_name(root) else {
            return Err(Error::new(
                ErrorCode::Xtse0150,
                "stylesheet root has no name",
            ));
        };
        let base_state = CompileState {
            declared_modes: None,
            default_mode: ModeName::Default,
            expand_text: false,
            extension_uris: Vec::new(),
            excluded_uris: vec![XSL_NS.into()],
            default_xpath_ns: "".into(),
            decimal_formats: Rc::from(self.decimal_formats.clone()),
            aliases: Rc::from(self.aliases.clone()),
            in_iterate: false,
            statics: Rc::from(self.statics.clone()),
            base_uri: doc.url().or(base_uri).map(Rc::from),
        };
        if root_name.uri() != XSL_NS {
            if let Some(version) = doc.attribute(root, (XSL_NS, "version")) {
                let precedence = forced_precedence.unwrap_or_else(|| {
                    let prec = self.next_precedence;
                    self.next_precedence += 1;
                    prec
                });
                self.templates.push(Template {
                    result_type: None,
                    context_type: None,
                    match_pattern: Some(Pattern::parse("/")?),
                    name: None,
                    modes: vec![ModeName::Default],
                    priority: None,
                    precedence,
                    order: self.templates.len(),
                    params: Vec::new(),
                    body: vec![compile_literal_element(
                        root,
                        root_name.to_owned(),
                        &view,
                        &base_state,
                    )?],
                    static_ctx: build_static_context(root, &view, &base_state),
                });
                return Ok(version.into_boxed_str());
            }
        }
        // Without xsl:use-package, a package is read as a stylesheet.
        let package = root_name.local_name() == "package";
        if root_name.uri() != XSL_NS
            || !matches!(
                root_name.local_name(),
                "stylesheet" | "transform" | "package"
            )
        {
            return Err(Error::new(
                ErrorCode::Xtse0150,
                "root element must be xsl:stylesheet or xsl:transform",
            ));
        }
        let version = doc.attribute(root, "version").ok_or_else(|| {
            Error::new(ErrorCode::Xtse0010, "missing version attribute")
        })?;
        check_booleans(root, &view)?;
        if !forwards_compatible(root, &view) {
            check_package_version(root, &view, package, &base_state)?;
        }
        let mut root_state = update_state(root, &view, &base_state, true)?;
        for child in view.children(root) {
            let early =
                ["decimal-format", "namespace-alias", "param", "variable"]
                    .iter()
                    .any(|l| is_xsl_element(child, &view, l));
            if !early || !use_when(child, &view, &root_state)? {
                continue;
            }
            if is_xsl_element(child, &view, "decimal-format") {
                self.add_decimal_format(child, &view)?;
            }
            if (is_xsl_element(child, &view, "param")
                || is_xsl_element(child, &view, "variable"))
                && doc
                    .attribute(child, "static")
                    .is_some_and(|v| parse_xsl_bool(&v, "static") == Ok(true))
            {
                let raw = doc.attribute(child, "name").unwrap_or_default();
                let name = resolve_attr_qname(&raw, child, &view)?;
                let supplied =
                    self.opts.static_params.iter().find(|(n, _)| *n == name);
                let value = match supplied {
                    Some((_, v)) if is_xsl_element(child, &view, "param") => {
                        v.clone()
                    }
                    _ => static_value(child, &view, &root_state)?,
                };
                self.statics.retain(|(n, _)| *n != name);
                self.statics.push((name, value));
                root_state.statics = Rc::from(self.statics.clone());
            }
            if is_xsl_element(child, &view, "namespace-alias") {
                let alias = namespace_alias(child, &view)?;
                self.aliases.retain(|a| a.0 != alias.0);
                self.aliases.push(alias);
            }
        }
        root_state.decimal_formats = Rc::from(self.decimal_formats.clone());
        root_state.aliases = Rc::from(self.aliases.clone());

        if self.loaded_modules == 1 {
            self.default_mode = root_state.default_mode.clone();
        }
        if package
            && doc
                .attribute(root, "declared-modes")
                .map(|v| parse_xsl_bool(&v, "declared-modes"))
                .transpose()?
                .unwrap_or(true)
        {
            let mut declared = Vec::new();
            for child in view.children(root) {
                if is_xsl_element(child, &view, "mode")
                    && use_when(child, &view, &root_state)?
                {
                    declared.push(mode_name(child, &view)?);
                }
            }
            root_state.declared_modes = Some(declared.into());
        }

        let mut seen_non_import = false;
        let mut my_precedence: Option<usize> = forced_precedence;

        for child in view.children(root) {
            if view.kind(child) != Some(XdmNodeKind::Element)
                || !use_when(child, &view, &root_state)?
            {
                continue;
            }
            let Some(name) = view.node_name(child) else {
                continue;
            };
            if name.uri() != XSL_NS {
                continue;
            }
            let local = name.local_name();
            if local == "note" {
                continue;
            }
            if !forwards_compatible(child, &view) {
                let attrs: &[&str] = match local {
                    "import" | "include" => &["href"],
                    "key" => &[
                        "name",
                        "match",
                        "use",
                        "composite",
                        "collation",
                        "range-key",
                    ],
                    "attribute-set" => &[
                        "name",
                        "use-attribute-sets",
                        "visibility",
                        "streamable",
                    ],
                    "strip-space" | "preserve-space" => &["elements"],
                    "template" => &[
                        "name",
                        "match",
                        "mode",
                        "priority",
                        "as",
                        "visibility",
                        "item-type",
                    ],
                    "import-schema" => {
                        return Err(Error::new(
                            ErrorCode::Xtse1650,
                            "schema import requires schema awareness",
                        ));
                    }
                    _ => &[],
                };
                if !attrs.is_empty() {
                    check_attributes(child, &view, attrs)?;
                }
            }
            if matches!(
                local,
                "import" | "include" | "strip-space" | "preserve-space"
            ) && has_content(child, &view)
            {
                return Err(Error::new(
                    ErrorCode::Xtse0260,
                    "declaration must be empty",
                ));
            }
            if local == "import" {
                if seen_non_import {
                    return Err(Error::new(
                        ErrorCode::Xtse0200,
                        "xsl:import must precede other declarations",
                    ));
                }
                let href = doc.attribute(child, "href").ok_or_else(|| {
                    Error::new(
                        ErrorCode::Xtse0010,
                        "xsl:import missing 'href'",
                    )
                })?;
                let resolver = self.opts.resolver.ok_or_else(|| {
                    Error::new(
                        ErrorCode::Xtse0165,
                        "xsl:import requires a ModuleResolver",
                    )
                })?;
                let resolved = resolver.resolve(&href, base_uri)?;
                if self.active_stack.iter().any(|u| u.as_ref() == resolved.uri)
                {
                    return Err(Error::new(
                        ErrorCode::Xtse0210,
                        format!("circular xsl:import of '{}'", resolved.uri),
                    ));
                }
                if self.visited.iter().any(|u| u.as_ref() == resolved.uri) {
                    continue;
                }
                if self.loaded_modules >= self.opts.max_modules {
                    return Err(Error::new(
                        ErrorCode::Xtse0165,
                        "stylesheet exceeds max_modules",
                    ));
                }
                self.loaded_modules += 1;
                let uri_box: Box<str> = resolved.uri.into();
                self.active_stack.push(uri_box.clone());
                self.visited.push(uri_box.clone());
                let res = self.compile_module(
                    resolved.document,
                    Some(resolved.uri),
                    None,
                    None,
                );
                self.active_stack.pop();
                res?;
                root_state.decimal_formats =
                    Rc::from(self.decimal_formats.clone());
                root_state.aliases = Rc::from(self.aliases.clone());
                root_state.statics = Rc::from(self.statics.clone());
                continue;
            }

            seen_non_import = true;
            let prec = *my_precedence.get_or_insert_with(|| {
                let p = self.next_precedence;
                self.next_precedence += 1;
                p
            });

            if local == "include" {
                let href = doc.attribute(child, "href").ok_or_else(|| {
                    Error::new(
                        ErrorCode::Xtse0010,
                        "xsl:include missing 'href'",
                    )
                })?;
                let resolver = self.opts.resolver.ok_or_else(|| {
                    Error::new(
                        ErrorCode::Xtse0165,
                        "xsl:include requires a ModuleResolver",
                    )
                })?;
                let resolved = resolver.resolve(&href, base_uri)?;
                if self.active_stack.iter().any(|u| u.as_ref() == resolved.uri)
                {
                    return Err(Error::new(
                        ErrorCode::Xtse0180,
                        format!("circular xsl:include of '{}'", resolved.uri),
                    ));
                }
                if self.visited.iter().any(|u| u.as_ref() == resolved.uri) {
                    continue;
                }
                if self.loaded_modules >= self.opts.max_modules {
                    return Err(Error::new(
                        ErrorCode::Xtse0165,
                        "stylesheet exceeds max_modules",
                    ));
                }
                self.loaded_modules += 1;
                let uri_box: Box<str> = resolved.uri.into();
                self.active_stack.push(uri_box.clone());
                self.visited.push(uri_box.clone());
                let res = self.compile_module(
                    resolved.document,
                    Some(resolved.uri),
                    Some(prec),
                    None,
                );
                self.active_stack.pop();
                res?;
                root_state.decimal_formats =
                    Rc::from(self.decimal_formats.clone());
                root_state.aliases = Rc::from(self.aliases.clone());
                root_state.statics = Rc::from(self.statics.clone());
                continue;
            }

            let st = update_state(child, &view, &root_state, true)?;
            let sc = build_static_context(child, &view, &st);
            match local {
                "template" => {
                    let order = self.templates.len();
                    self.templates.push(compile_template(
                        child, &view, &st, &sc, prec, order,
                    )?);
                }
                "key" => {
                    self.keys.push(compile_key(child, &view, &st, &sc)?);
                }
                "function" => {
                    let order = self.functions.len();
                    self.functions.push(compile_function(
                        child, &view, &st, &sc, prec, order,
                    )?);
                }
                "variable" => {
                    let order = self.globals.len();
                    let (vname, val) = compile_var(child, &view, &st)?;
                    self.globals.push(GlobalDecl {
                        name: vname,
                        declared_type: None,
                        default: Some(val),
                        is_param: false,
                        precedence: prec,
                        order,
                        static_ctx: sc,
                    });
                }
                "param" => {
                    let order = self.globals.len();
                    let p = compile_param(child, &view, &st, &sc)?;
                    self.globals.push(GlobalDecl {
                        name: p.name,
                        declared_type: p.declared_type,
                        default: p.default,
                        is_param: true,
                        precedence: prec,
                        order,
                        static_ctx: p.static_ctx,
                    });
                }
                "mode" => {
                    check_attributes(
                        child,
                        &view,
                        &[
                            "name",
                            "streamable",
                            "use-accumulators",
                            "copy-namespaces",
                            "on-no-match",
                            "on-multiple-match",
                            "warning-on-no-match",
                            "warning-on-multiple-match",
                            "typed",
                            "visibility",
                            "as",
                        ],
                    )?;
                    for flag in [
                        "warning-on-multiple-match",
                        "warning-on-no-match",
                        "streamable",
                    ] {
                        if let Some(value) = doc.attribute(child, flag) {
                            parse_xsl_bool(&value, flag)?;
                        }
                    }

                    let mode = mode_name(child, &view)?;
                    check_mode(
                        child,
                        &view,
                        &mode,
                        prec,
                        &mut self.properties,
                    )?;
                    if let Some(rule) =
                        doc.attribute(child, "on-multiple-match")
                    {
                        let fail = match rule.trim() {
                            "fail" => true,
                            "use-last" => false,
                            _ => {
                                return Err(Error::new(
                                    ErrorCode::Xtse0020,
                                    "invalid on-multiple-match",
                                ));
                            }
                        };
                        self.multiple_match.push((mode.clone(), fail));
                    }
                    if let Some(rule) = doc.attribute(child, "on-no-match") {
                        let rule = match rule.trim() {
                            "text-only-copy" => OnNoMatch::TextOnlyCopy,
                            "deep-copy" => OnNoMatch::DeepCopy,
                            "shallow-copy" => OnNoMatch::ShallowCopy,
                            "deep-skip" => OnNoMatch::DeepSkip,
                            "shallow-skip" => OnNoMatch::ShallowSkip,
                            "fail" => OnNoMatch::Fail,
                            _ => {
                                return Err(Error::new(
                                    ErrorCode::Xtse0020,
                                    "invalid on-no-match",
                                ));
                            }
                        };
                        self.modes.push((mode, rule));
                    }
                }
                "character-map" => {
                    let raw =
                        doc.attribute(child, "name").ok_or_else(|| {
                            Error::new(
                                ErrorCode::Xtse0010,
                                "character map needs a name",
                            )
                        })?;
                    let name = resolve_attr_qname(&raw, child, &view)?;
                    if self
                        .character_maps
                        .iter()
                        .any(|m| m.name == name && m.precedence == prec)
                    {
                        return Err(Error::new(
                            ErrorCode::Xtse1580,
                            "duplicate character map",
                        ));
                    }
                    let uses = parse_qname_list(
                        doc.attribute(child, "use-character-maps"),
                        child,
                        &view,
                    )?;
                    let mut replacements = BTreeMap::new();
                    for el in view.children(child) {
                        if view.kind(el) != Some(XdmNodeKind::Element) {
                            continue;
                        }
                        if !is_xsl_element(el, &view, "output-character") {
                            return Err(Error::new(
                                ErrorCode::Xtse0010,
                                "expected xsl:output-character",
                            ));
                        }
                        let invalid = || {
                            Error::new(
                                ErrorCode::Xtse0020,
                                "expected one character and a replacement string",
                            )
                        };
                        let raw = doc
                            .attribute(el, "character")
                            .ok_or_else(invalid)?;
                        let mut chars = raw.chars();
                        let c = chars.next().ok_or_else(invalid)?;
                        if chars.next().is_some() {
                            return Err(invalid());
                        }
                        replacements.insert(
                            c,
                            doc.attribute(el, "string").ok_or_else(invalid)?,
                        );
                    }
                    self.character_maps.push(CharacterMap {
                        name,
                        precedence: prec,
                        uses,
                        replacements,
                    });
                }
                "output" => {
                    let doc = view.document();
                    if doc.attribute(child, "name").is_some() {
                        continue;
                    }
                    self.serialization.cdata.extend(parse_qname_list(
                        doc.attribute(child, "cdata-section-elements"),
                        child,
                        &view,
                    )?);
                    self.serialization.suppress.extend(parse_qname_list(
                        doc.attribute(child, "suppress-indentation"),
                        child,
                        &view,
                    )?);
                    self.use_maps.extend(parse_qname_list(
                        doc.attribute(child, "use-character-maps"),
                        child,
                        &view,
                    )?);
                    if let Some(m) = doc.attribute(child, "method") {
                        self.output.method = m.into_boxed_str();
                    }
                    if let Some(ind) = doc.attribute(child, "indent") {
                        self.output.indent = parse_xsl_bool(&ind, "indent")?;
                    }
                    if let Some(omit) =
                        doc.attribute(child, "omit-xml-declaration")
                    {
                        self.output.omit_xml_declaration =
                            parse_xsl_bool(&omit, "omit-xml-declaration")?;
                    }
                }
                "accumulator" => {
                    let acc = compile_accumulator(child, &view, &st, &sc)?;
                    if self.accumulators.iter().any(|a| a.name == acc.name) {
                        return Err(Error::new(
                            ErrorCode::Xtse3350,
                            "two xsl:accumulator with one name",
                        ));
                    }
                    self.accumulators.push(acc);
                }
                "attribute-set" => {
                    let doc = view.document();
                    let raw_name =
                        doc.attribute(child, "name").ok_or_else(|| {
                            Error::new(
                                ErrorCode::Xtse0010,
                                "xsl:attribute-set missing 'name'",
                            )
                        })?;
                    let name = resolve_attr_qname(&raw_name, child, &view)?;
                    let use_attribute_sets = parse_qname_list(
                        doc.attribute(child, "use-attribute-sets"),
                        child,
                        &view,
                    )?;
                    let attrs = compile_body(child, &view, &st)?;
                    if attrs
                        .iter()
                        .any(|a| !matches!(a, Instruction::Attribute { .. }))
                    {
                        return Err(Error::new(
                            ErrorCode::Xtse0010,
                            "expected xsl:attribute in attribute set",
                        ));
                    }
                    let order = self.attribute_sets.len();
                    self.attribute_sets.push(AttributeSetDecl {
                        name,
                        use_attribute_sets,
                        attrs,
                        precedence: prec,
                        order,
                        static_ctx: sc.clone(),
                    });
                }
                // Read before the other declarations.
                "decimal-format" | "namespace-alias" => {}
                "strip-space" | "preserve-space" => {
                    let strip = local == "strip-space";
                    let raw = view
                        .document()
                        .attribute(child, "elements")
                        .unwrap_or_default();
                    for tok in raw.split([' ', '\t', '\r', '\n']) {
                        if tok.is_empty() {
                            continue;
                        }
                        let test = parse_space_name_test(tok)?;
                        let order = self.space_rules.len();
                        self.space_rules.push(SpaceRule {
                            test,
                            strip,
                            precedence: prec,
                            order,
                            static_ctx: sc.clone(),
                        });
                    }
                }
                // Visibility does not matter without other packages.
                "expose" => {}
                other => {
                    return Err(Error::new(
                        ErrorCode::Xtse0010,
                        format!("unsupported top-level xsl:{other}"),
                    ));
                }
            }
        }
        Ok(version.into_boxed_str())
    }
}

impl Stylesheet {
    /// Compiles an XSLT stylesheet with default [`CompileOptions`] (no
    /// module resolver; `xsl:include` and `xsl:import` are denied).
    ///
    /// Returns [`ErrorCode::Xtse0150`] if the root element is not
    /// `xsl:stylesheet` or `xsl:transform`, and
    /// [`ErrorCode::Xtse0010`] if `version` is missing.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::ErrorCode;
    /// use exege::xslt::Stylesheet;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let bad = Document::parse_xml(&strings, br#"<not-xslt/>"#)?;
    /// assert_eq!(Stylesheet::compile(&bad).unwrap_err().code(), ErrorCode::Xtse0150);
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn compile(doc: &Document<'_>) -> Result<Self> {
        Stylesheet::compile_with(doc, &CompileOptions::new())
    }

    /// Compiles an XSLT stylesheet with explicit [`CompileOptions`]
    /// (module resolver, base URI, depth and module limits).
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::{CompileOptions, MemoryResolver, Stylesheet};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let base = Document::parse_xml(
    ///     &strings,
    ///     br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    ///       <xsl:template match="/"><base/></xsl:template>
    ///     </xsl:stylesheet>"#,
    /// )?;
    /// let main = Document::parse_xml(
    ///     &strings,
    ///     br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    ///       <xsl:import href="base.xsl"/>
    ///     </xsl:stylesheet>"#,
    /// )?;
    /// let mut resolver = MemoryResolver::new();
    /// resolver.add("base.xsl", &base);
    /// let opts = CompileOptions::new()
    ///     .with_resolver(&resolver)
    ///     .with_base_uri("main.xsl");
    /// let sheet = Stylesheet::compile_with(&main, &opts)?;
    /// assert_eq!(sheet.template_count(), 1);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn compile_with<'g>(
        doc: &Document<'g>,
        opts: &CompileOptions<'_, 'g>,
    ) -> Result<Self> {
        let mut active_stack = Vec::new();
        let mut visited = Vec::new();
        if let Some(root_uri) = opts.base_uri.as_deref() {
            let norm = normalize_relative_path(root_uri, None)
                .unwrap_or_else(|_| root_uri.to_string())
                .into_boxed_str();
            active_stack.push(norm.clone());
            visited.push(norm);
        }
        let mut compiler = ModuleCompiler {
            opts,
            active_stack,
            visited,
            properties: Vec::new(),
            multiple_match: Vec::new(),
            modes: Vec::new(),
            default_mode: ModeName::Default,
            loaded_modules: 1,
            next_precedence: 0,
            templates: Vec::new(),
            keys: Vec::new(),
            functions: Vec::new(),
            globals: Vec::new(),
            space_rules: Vec::new(),
            attribute_sets: Vec::new(),
            output: OutputProperties::default(),
            serialization: Serialization::default(),
            character_maps: Vec::new(),
            use_maps: Vec::new(),
            accumulators: Vec::new(),
            decimal_formats: Vec::new(),
            aliases: Vec::new(),
            statics: Vec::new(),
        };
        let version = compiler.compile_module(
            doc,
            opts.base_uri.as_deref(),
            None,
            opts.root,
        )?;
        if let Some(prop) = compiler.properties.iter().find(|p| p.conflict) {
            return Err(Error::new(
                ErrorCode::Xtse0545,
                format!("conflicting mode property {}", prop.name),
            ));
        }
        for (i, t) in compiler.templates.iter().enumerate() {
            if let Some(pattern) = &t.match_pattern {
                pattern.validate(&t.static_ctx, &compiler.globals)?;
            }
            if let Some(name) = &t.name {
                if compiler.templates.iter().any(|other| {
                    other.precedence > t.precedence
                        && other
                            .name
                            .as_ref()
                            .is_some_and(|n| n.as_name() == name.as_name())
                }) {
                    continue;
                }
                if compiler.templates[..i].iter().any(|other| {
                    other.precedence == t.precedence
                        && other
                            .name
                            .as_ref()
                            .is_some_and(|n| n.as_name() == name.as_name())
                }) {
                    return Err(Error::new(
                        ErrorCode::Xtse0660,
                        "duplicate named template",
                    ));
                }
            }
        }
        for (i, f) in compiler.functions.iter().enumerate() {
            if compiler.functions[..i].iter().any(|other| {
                other.precedence == f.precedence
                    && other.name.as_name() == f.name.as_name()
                    && other.arities().start() <= f.arities().end()
                    && f.arities().start() <= other.arities().end()
            }) {
                return Err(Error::new(
                    ErrorCode::Xtse0770,
                    "overlapping function arities",
                ));
            }
        }
        let maps = &compiler.character_maps;
        let mut cache = vec![None; maps.len()];
        let mut active = Vec::new();
        for map in maps {
            resolve_character_map(&map.name, maps, &mut active, &mut cache)?;
        }
        for name in &compiler.use_maps {
            let i =
                resolve_character_map(name, maps, &mut active, &mut cache)?;
            compiler
                .serialization
                .replacements
                .extend(cache[i].as_ref().unwrap().clone());
        }
        Ok(Stylesheet {
            version,
            multiple_match: compiler.multiple_match,
            modes: compiler.modes,
            default_mode: compiler.default_mode,
            templates: compiler.templates,
            keys: compiler.keys,
            functions: compiler.functions,
            globals: compiler.globals,
            space_rules: compiler.space_rules,
            attribute_sets: compiler.attribute_sets,
            output: compiler.output,
            serialization: compiler.serialization,
            accumulators: compiler.accumulators,
        })
    }

    /// Returns the stylesheet's `version` attribute value.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::Stylesheet;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"/>"#;
    /// let doc = Document::parse_xml(&strings, xsl)?;
    /// assert_eq!(Stylesheet::compile(&doc)?.version(), "4.0");
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Returns the number of compiled templates.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::Stylesheet;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"/>"#;
    /// let doc = Document::parse_xml(&strings, xsl)?;
    /// assert_eq!(Stylesheet::compile(&doc)?.template_count(), 0);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn template_count(&self) -> usize {
        self.templates.len()
    }

    /// Returns the number of compiled `<xsl:key>` declarations.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::Stylesheet;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    ///   <xsl:key name="by-id" match="item" use="@id"/>
    /// </xsl:stylesheet>"#;
    /// let doc = Document::parse_xml(&strings, xsl)?;
    /// assert_eq!(Stylesheet::compile(&doc)?.key_count(), 1);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn key_count(&self) -> usize {
        self.keys.len()
    }

    /// Returns the number of compiled `<xsl:function>` declarations.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::Stylesheet;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform" xmlns:f="urn:f">
    ///   <xsl:function name="f:id"><xsl:param name="x"/><xsl:sequence select="$x"/></xsl:function>
    /// </xsl:stylesheet>"#;
    /// let doc = Document::parse_xml(&strings, xsl)?;
    /// assert_eq!(Stylesheet::compile(&doc)?.function_count(), 1);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn function_count(&self) -> usize {
        self.functions.len()
    }

    /// Returns the parsed `<xsl:output>` properties.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::Stylesheet;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    ///   <xsl:output method="html" indent="yes" omit-xml-declaration="yes"/>
    /// </xsl:stylesheet>"#;
    /// let doc = Document::parse_xml(&strings, xsl)?;
    /// let out = Stylesheet::compile(&doc)?.output_properties().clone();
    /// assert_eq!(out.method(), "html");
    /// assert!(out.indent());
    /// assert!(out.omit_xml_declaration());
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn output_properties(&self) -> &OutputProperties {
        &self.output
    }
}

#[derive(Clone)]
struct CompileState {
    declared_modes: Option<Rc<[ModeName]>>,
    default_mode: ModeName,
    expand_text: bool,
    extension_uris: Vec<Box<str>>,
    excluded_uris: Vec<Box<str>>,
    default_xpath_ns: Box<str>,
    decimal_formats: Rc<[NamedFormat]>,
    aliases: Rc<[Alias]>,
    /// Inside the body of `xsl:iterate`.
    in_iterate: bool,
    /// Static parameters and variables so far, for `use-when`.
    statics: Rc<[(OwnedName, crate::xdm::Sequence)]>,
    base_uri: Option<Rc<str>>,
}

/// Whether `n` is the XSLT element `local`.
fn is_xsl_element(n: NodeId, view: &TreeView<'_, '_>, local: &str) -> bool {
    view.kind(n) == Some(XdmNodeKind::Element)
        && view
            .node_name(n)
            .is_some_and(|q| q.uri() == XSL_NS && q.local_name() == local)
}

fn update_state(
    el: NodeId,
    view: &TreeView<'_, '_>,
    parent: &CompileState,
    is_xsl: bool,
) -> Result<CompileState> {
    let doc = view.document();
    let mut state = parent.clone();
    let attr = |name: &str| {
        if is_xsl {
            doc.attribute(el, name)
        } else {
            doc.attribute(el, (XSL_NS, name))
        }
    };
    let constructs = !is_xsl
        || matches!(
            doc.node_name(el),
            "element"
                | "attribute"
                | "copy"
                | "copy-of"
                | "document"
                | "result-document"
        );
    if matches!(attr("default-validation").as_deref(), Some("strict"))
        || constructs
            && (attr("type").is_some()
                || matches!(attr("validation").as_deref(), Some("strict")))
    {
        return Err(Error::new(
            ErrorCode::Xtse1660,
            "schema validation requires schema awareness",
        ));
    }

    let default_mode = if is_xsl {
        doc.attribute(el, "default-mode")
    } else {
        doc.attribute(el, (XSL_NS, "default-mode"))
    };
    if let Some(name) = default_mode {
        state.default_mode = match name.trim() {
            "#unnamed" => ModeName::Default,
            q => ModeName::Named(resolve_attr_qname(q, el, view)?),
        };
    }
    let expand_attr = if is_xsl {
        doc.attribute(el, "expand-text")
    } else {
        doc.attribute(el, (XSL_NS, "expand-text"))
    };
    if let Some(val) = expand_attr {
        state.expand_text = parse_xsl_bool(&val, "expand-text")?;
    }

    let xpath_ns_attr = if is_xsl {
        doc.attribute(el, "xpath-default-namespace")
    } else {
        doc.attribute(el, (XSL_NS, "xpath-default-namespace"))
    };
    if let Some(uri) = xpath_ns_attr {
        state.default_xpath_ns = uri.into_boxed_str();
    }

    let extensions = if is_xsl {
        doc.attribute(el, "extension-element-prefixes")
    } else {
        doc.attribute(el, (XSL_NS, "extension-element-prefixes"))
    };
    if let Some(list) = extensions {
        for prefix in list.split_ascii_whitespace() {
            let prefix = (prefix != "#default").then_some(prefix);
            if let Some(uri) = doc.search_ns(el, prefix) {
                state.extension_uris.push(uri.into());
                state.excluded_uris.push(uri.into());
            }
        }
    }
    let excl_attr = if is_xsl {
        doc.attribute(el, "exclude-result-prefixes")
    } else {
        doc.attribute(el, (XSL_NS, "exclude-result-prefixes"))
    };
    if let Some(list) = excl_attr {
        if list.split_ascii_whitespace().any(|s| s == "#all")
            && list.trim() != "#all"
        {
            return Err(Error::new(
                ErrorCode::Xtse0808,
                "#all must appear alone",
            ));
        }
        for tok in list.split([' ', '\t', '\r', '\n']) {
            if tok.is_empty() {
                continue;
            }
            if tok == "#all" {
                for ns in view.namespace_nodes(el) {
                    if !state
                        .excluded_uris
                        .iter()
                        .any(|u| u.as_ref() == ns.uri())
                    {
                        state.excluded_uris.push(ns.uri().into());
                    }
                }
            } else if tok == "#default" {
                if let Some(uri) = doc.search_ns(el, None) {
                    if !state.excluded_uris.iter().any(|u| u.as_ref() == uri) {
                        state.excluded_uris.push(uri.into());
                    }
                } else {
                    return Err(Error::new(
                        ErrorCode::Xtse0809,
                        "no default namespace to exclude",
                    ));
                }
            } else if let Some(uri) = doc.search_ns(el, Some(tok)) {
                if !state.excluded_uris.iter().any(|u| u.as_ref() == uri) {
                    state.excluded_uris.push(uri.into());
                }
            } else {
                return Err(Error::new(
                    ErrorCode::Xtse0808,
                    format!("unbound excluded prefix {tok}"),
                ));
            }
        }
    }

    Ok(state)
}

fn build_static_context(
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
) -> StaticContext {
    let mut sc = StaticContext::new();
    for ns in view.namespace_nodes(el) {
        if let Some(p) = ns.prefix() {
            sc.bind_namespace(p, ns.uri());
        }
    }
    sc.set_default_element_namespace(&state.default_xpath_ns);
    sc.set_base_uri(static_base_uri(el, view, state).as_deref());
    for (name, df) in state.decimal_formats.iter() {
        sc.set_decimal_format(name.clone(), df.clone());
    }
    sc
}

/// The static base URI of expressions on `el`: the module's URI,
/// adjusted by `xml:base` on `el` and its ancestors (XSLT 4.0 §5.6).
fn static_base_uri(
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
) -> Option<String> {
    const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
    let mut bases = Vec::new();
    let mut cur = Some(el);
    while let Some(n) = cur {
        if let Some(b) = view.document().attribute(n, (XML_NS, "base")) {
            bases.push(b);
        }
        cur = view.parent(n);
    }
    let mut base = state.base_uri.as_deref().map(String::from);
    for b in bases.iter().rev() {
        base = Some(
            crate::xpath::eval::resolve_ref(b, base.as_deref())
                .unwrap_or_else(|_| b.clone()),
        );
    }
    base
}

fn parse_xsl_bool(raw: &str, attr: &str) -> Result<bool> {
    match raw.trim_matches([' ', '\t', '\r', '\n']) {
        "yes" | "true" | "1" => Ok(true),
        "no" | "false" | "0" => Ok(false),
        other => Err(Error::new(
            ErrorCode::Xtse0020,
            format!("invalid boolean {other:?} for '{attr}'"),
        )),
    }
}

fn resolve_attr_qname(
    raw: &str,
    el: NodeId,
    view: &TreeView<'_, '_>,
) -> Result<OwnedName> {
    let raw = raw.trim_matches([' ', '\t', '\r', '\n']);
    let invalid =
        || Error::new(ErrorCode::Xtse0020, format!("invalid QName {raw:?}"));
    if let Some((uri, local)) =
        raw.strip_prefix("Q{").and_then(|q| q.split_once('}'))
    {
        if !ncname(local) || uri.contains('{') {
            return Err(invalid());
        }
        return Ok(OwnedName::new(uri, local));
    }
    if let Some((prefix, local)) = raw.split_once(':') {
        if !ncname(prefix) || !ncname(local) {
            return Err(invalid());
        }
        let uri =
            view.document().search_ns(el, Some(prefix)).ok_or_else(|| {
                Error::new(
                    ErrorCode::Xtse0280,
                    format!("unbound namespace prefix '{prefix}'"),
                )
            })?;
        Ok(OwnedName::new(uri, local).with_prefix(prefix))
    } else {
        if !ncname(raw) {
            return Err(invalid());
        }
        Ok(OwnedName::new("", raw))
    }
}

fn check_package_version(
    root: NodeId,
    view: &TreeView<'_, '_>,
    package: bool,
    state: &CompileState,
) -> Result<()> {
    let doc = view.document();
    let version = doc.attribute(root, "package-version");
    if doc.attribute(root, (XSL_NS, "package-version")).is_some()
        || (!package && version.is_some())
    {
        return Err(Error::new(
            ErrorCode::Xtse0090,
            "unexpected package-version",
        ));
    }
    let shadow = doc.attribute(root, "_package-version");
    let version = if let Some(raw) = shadow {
        let avt = ValueTemplate::parse(&raw)?;
        let mut ctx = DynamicContext::new(crate::xdm::DocSet::from_doc(doc))
            .with_static(build_static_context(root, view, state));
        ctx.transform_depth = crate::xpath::eval::transform::MAX_DEPTH;
        for (name, value) in state.statics.iter() {
            ctx.bind_var(name.clone(), value.clone());
        }
        avt.evaluate_with_host(&ctx, &StaticHost)?
    } else if let Some(v) = version {
        v
    } else {
        return Ok(());
    };
    let ver = version.trim();
    let (numbers, suffix) =
        ver.split_once('-').map_or((ver, None), |(n, s)| (n, Some(s)));
    if numbers
        .split('.')
        .any(|n| n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()))
        || suffix.is_some_and(|s| !ncname(s))
    {
        return Err(Error::new(
            ErrorCode::Xtse0020,
            "invalid package version",
        ));
    }
    Ok(())
}

fn mode_name(el: NodeId, view: &TreeView<'_, '_>) -> Result<ModeName> {
    match view.document().attribute(el, "name") {
        None => Ok(ModeName::Default),
        Some(s) => resolve_attr_qname(&s, el, view).map(ModeName::Named),
    }
}

fn check_declared_mode(state: &CompileState, m: &ModeName) -> Result<()> {
    if let Some(declared) = &state.declared_modes {
        if !matches!(m, ModeName::All | ModeName::Current)
            && !declared.contains(m)
        {
            return Err(Error::new(
                ErrorCode::Xtse3085,
                "mode is not declared with xsl:mode",
            ));
        }
    }
    Ok(())
}

fn check_mode(
    el: NodeId,
    view: &TreeView<'_, '_>,
    mode: &ModeName,
    precedence: usize,
    seen: &mut Vec<ModeProperty>,
) -> Result<()> {
    for a in view.attributes(el) {
        let Some(q) = view.node_name(a) else {
            continue;
        };
        if !q.uri().is_empty() {
            continue;
        }
        let name = q.local_name();
        let raw = view.string_value(a);
        let v = raw.trim();
        let value = match name {
            "visibility" => {
                if !matches!(v, "public" | "private" | "final")
                    || (*mode == ModeName::Default && v != "private")
                {
                    return Err(Error::new(
                        ErrorCode::Xtse0020,
                        "invalid mode visibility",
                    ));
                }
                v
            }
            "typed" if matches!(v, "strict" | "lax" | "unspecified") => v,
            "typed"
            | "copy-namespaces"
            | "streamable"
            | "warning-on-no-match"
            | "warning-on-multiple-match" => {
                if parse_xsl_bool(v, name)? {
                    "yes"
                } else {
                    "no"
                }
            }
            "on-no-match" | "on-multiple-match" => v,
            _ => continue,
        };
        if let Some(old) =
            seen.iter_mut().find(|p| &p.mode == mode && p.name == name)
        {
            if precedence > old.precedence {
                old.precedence = precedence;
                old.value = value.into();
                old.conflict = false;
            } else if precedence == old.precedence && old.value != value {
                old.conflict = true;
            }
        } else {
            seen.push(ModeProperty {
                mode: mode.clone(),
                name: name.into(),
                value: value.into(),
                precedence,
                conflict: false,
            });
        }
    }
    Ok(())
}

fn parse_modes(
    default: &ModeName,
    raw: Option<String>,
    el: NodeId,
    view: &TreeView<'_, '_>,
) -> Result<Vec<ModeName>> {
    let Some(s) = raw else {
        return Ok(vec![default.clone()]);
    };
    let mut out = Vec::new();
    for tok in s.split([' ', '\t', '\r', '\n']) {
        if tok.is_empty() {
            continue;
        }
        match tok {
            "#default" => out.push(default.clone()),
            "#unnamed" => out.push(ModeName::Default),
            "#all" => out.push(ModeName::All),
            "#current" => out.push(ModeName::Current),
            q => out.push(ModeName::Named(resolve_attr_qname(q, el, view)?)),
        }
    }
    if out.is_empty() {
        out.push(ModeName::Default);
    }
    Ok(out)
}

fn reserved_namespace(uri: &str) -> bool {
    matches!(
        uri,
        XSL_NS
            | "http://www.w3.org/XML/1998/namespace"
            | "http://www.w3.org/2001/XMLSchema"
            | "http://www.w3.org/2001/XMLSchema-instance"
            | "http://www.w3.org/2005/xpath-functions"
            | "http://www.w3.org/2005/xpath-functions/map"
            | "http://www.w3.org/2005/xpath-functions/array"
            | "http://www.w3.org/2005/xpath-functions/math"
    )
}

fn has_content(el: NodeId, view: &TreeView<'_, '_>) -> bool {
    view.children(el).into_iter().any(|id| match view.kind(id) {
        Some(XdmNodeKind::Element) => !is_xsl_element(id, view, "note"),
        Some(XdmNodeKind::Text) => {
            preserve_space(el, view)
                || !view
                    .string_value(id)
                    .trim_matches([' ', '\t', '\r', '\n'])
                    .is_empty()
        }
        _ => false,
    })
}

fn compile_template(
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
    sc: &StaticContext,
    precedence: usize,
    order: usize,
) -> Result<Template> {
    let doc = view.document();
    let match_pattern =
        match (doc.attribute(el, "match"), doc.attribute(el, "_match")) {
            (Some(_), Some(_)) => {
                return Err(Error::new(
                    ErrorCode::Xtse0090,
                    "duplicate match attribute",
                ));
            }
            (Some(m), None) => Some(Pattern::parse(&m)?),
            (None, Some(raw)) => {
                let mut ctx =
                    DynamicContext::new(crate::xdm::DocSet::from_doc(doc))
                        .with_static(sc.clone());
                ctx.transform_depth = crate::xpath::eval::transform::MAX_DEPTH;
                for (name, value) in state.statics.iter() {
                    ctx.bind_var(name.clone(), value.clone());
                }
                let m = ValueTemplate::parse(&raw)?
                    .evaluate_with_host(&ctx, &StaticHost)?;
                Some(Pattern::parse(&m)?)
            }
            _ => None,
        };
    let name = match doc.attribute(el, "name") {
        Some(n) => Some(resolve_attr_qname(&n, el, view)?),
        None => None,
    };
    if name.as_ref().is_some_and(|n| {
        reserved_namespace(n.as_name().uri())
            && !n.as_name().is(XSL_NS, "initial-template")
    }) {
        return Err(Error::new(ErrorCode::Xtse0080, "reserved template name"));
    }
    if match_pattern.is_none()
        && (name.is_none()
            || doc.attribute(el, "mode").is_some()
            || doc.attribute(el, "priority").is_some())
    {
        return Err(Error::new(
            ErrorCode::Xtse0500,
            "invalid template name or match attributes",
        ));
    }
    let raw = doc.attribute(el, "mode");
    let invalid =
        || Error::new(ErrorCode::Xtse0550, "invalid template mode list");
    if raw.as_ref().is_some_and(|m| m.trim().is_empty()) {
        return Err(invalid());
    }
    let modes =
        parse_modes(&state.default_mode, raw, el, view).map_err(|e| {
            if e.code() == ErrorCode::Xtse0020 { invalid() } else { e }
        })?;
    for (i, m) in modes.iter().enumerate() {
        if modes[..i].contains(m)
            || *m == ModeName::Current
            || (*m == ModeName::All && modes.len() != 1)
        {
            return Err(invalid());
        }
    }
    if match_pattern.is_some() {
        for m in &modes {
            check_declared_mode(state, m)?;
        }
    }

    let priority = match doc.attribute(el, "priority") {
        Some(p) => Some(
            p.trim()
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite() && !p.contains(['e', 'E']))
                .ok_or_else(|| {
                    Error::new(
                        ErrorCode::Xtse0530,
                        format!("invalid priority {p:?}"),
                    )
                })?,
        ),
        None => None,
    };
    let mut params = Vec::new();
    let mut body = Vec::new();
    for child in view.children(el) {
        if is_xsl_element(child, view, "param") {
            // Whitespace before a parameter is stripped even under
            // xml:space="preserve".
            if body.iter().all(|instr| matches!(instr,Instruction::LiteralText(t) if t.trim().is_empty())){
                body.clear();
            } else {
                return Err(Error::new(
                    ErrorCode::Xtse0010,
                    "parameters must precede the body",
                ));
            }
            let pst = update_state(child, view, state, true)?;
            let psc = build_static_context(child, view, &pst);
            params.push(compile_param(child, view, &pst, &psc)?);
            continue;
        }
        if let Some(instr) = compile_node(child, view, state)? {
            body.push(instr);
        }
    }
    if has_duplicate(params.iter().map(|p| &p.name)) {
        return Err(Error::new(
            ErrorCode::Xtse0580,
            "duplicate parameter name",
        ));
    }
    let context_type = view
        .children(el)
        .into_iter()
        .find(|&c| is_xsl_element(c, view, "context-item"))
        .map(|c| declared_type(doc, c))
        .transpose()?
        .flatten();
    Ok(Template {
        result_type: declared_type(doc, el)?,
        context_type,
        match_pattern,
        name,
        modes,
        priority,
        precedence,
        order,
        params,
        body,
        static_ctx: sc.clone(),
    })
}

fn declared_type(
    doc: &Document<'_>,
    el: NodeId,
) -> Result<Option<SequenceType>> {
    doc.attribute(el, "as")
        .map(|ty| crate::xpath::parser::sequence_type(&ty))
        .transpose()
}

fn compile_var(
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
) -> Result<(OwnedName, VarValue)> {
    let doc = view.document();
    let raw_name = doc.attribute(el, "name").ok_or_else(|| {
        Error::new(ErrorCode::Xtse0010, "xsl:variable missing 'name'")
    })?;
    let name = resolve_attr_qname(&raw_name, el, view)?;
    let value = binding_value(el, view, state)?
        .unwrap_or_else(|| VarValue::Body(Vec::new()));
    let value = match declared_type(doc, el)? {
        Some(ty) => VarValue::Typed(Box::new(value), Box::new(ty)),
        None => value,
    };
    Ok((name, value))
}

fn binding_value(
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
) -> Result<Option<VarValue>> {
    let doc = view.document();
    if !forwards_compatible(el, view) {
        let global = view.parent(el).and_then(|p| view.parent(p))
            == Some(view.document_node());
        let allowed: &[&str] = match doc.node_name(el) {
            "with-param" => &["name", "select", "as", "tunnel"],
            "param" if global => {
                &["name", "select", "as", "static", "required", "tunnel"]
            }
            "param"
                if view
                    .parent(el)
                    .is_some_and(|p| is_xsl_element(p, view, "template")) =>
            {
                &["name", "select", "as", "required", "tunnel"]
            }
            // Function and iteration parameters have their own rules.
            "param" => &[],
            "variable" if global => {
                if matches!(
                    doc.attribute(el, "static").as_deref().map(str::trim),
                    Some("yes" | "true" | "1")
                ) {
                    &["name", "select", "as", "static"]
                } else {
                    &["name", "select", "as", "static", "visibility"]
                }
            }
            _ => &["name", "select", "as"],
        };
        if !allowed.is_empty() {
            check_attributes(el, view, allowed)?;
        }
    }
    let body = compile_body(el, view, state)?;
    if let Some(sel) = doc.attribute(el, "select") {
        if !body.is_empty() {
            return Err(Error::new(
                ErrorCode::Xtse0620,
                "binding has both select and content",
            ));
        }
        return Ok(Some(VarValue::Select(parse(&sel)?)));
    }
    if body.is_empty()
        && (!is_xsl_element(el, view, "variable")
            || doc.attribute(el, "as").is_none())
    {
        return Ok(None);
    }
    Ok(Some(match doc.attribute(el, "as") {
        Some(_) => VarValue::Sequence(body, None),
        None => VarValue::Body(body),
    }))
}

fn compile_param(
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
    sc: &StaticContext,
) -> Result<ParamDecl> {
    let doc = view.document();
    let raw_name = doc.attribute(el, "name").ok_or_else(|| {
        Error::new(ErrorCode::Xtse0010, "xsl:param/with-param missing 'name'")
    })?;
    let name = resolve_attr_qname(&raw_name, el, view)?;
    let mut default = binding_value(el, view, state)?;
    let parent = view.parent(el);
    let global =
        parent.and_then(|p| view.parent(p)) == Some(view.document_node());
    if is_xsl_element(el, view, "param")
        && (global
            || parent.is_some_and(|p| is_xsl_element(p, view, "template")))
    {
        let required = doc
            .attribute(el, "required")
            .map(|v| parse_xsl_bool(&v, "required"))
            .transpose()?
            .unwrap_or(false);
        if required && default.is_some() {
            return Err(Error::new(
                ErrorCode::Xtse0010,
                "required parameter has a default",
            ));
        }
        // An implicit empty sequence must satisfy the declared type.
        let implicit = default.is_none()
            && doc.attribute(el, "as").is_some_and(|ty| {
                let ty = ty.trim();
                !ty.ends_with(['?', '*']) && ty != "empty-sequence()"
            });
        if required || implicit {
            default = Some(VarValue::Required(if required && global {
                ErrorCode::Xtde0050
            } else {
                ErrorCode::Xtde0700
            }));
        }
    }
    let tunnel = match doc.attribute(el, "tunnel") {
        Some(v) => parse_xsl_bool(&v, "tunnel")?,
        None => false,
    };
    if global && tunnel {
        return Err(Error::new(
            ErrorCode::Xtse0020,
            "a global parameter cannot be tunnelled",
        ));
    }
    Ok(ParamDecl {
        declared_type: declared_type(doc, el)?,
        name,
        default,
        tunnel,
        static_ctx: sc.clone(),
    })
}

fn compile_body(
    parent: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
) -> Result<Vec<Instruction>> {
    let mut out = Vec::new();
    let mut children = view.children(parent).into_iter().peekable();
    while let Some(child) = children.next() {
        if view.kind(child) == Some(XdmNodeKind::Text) {
            // Remove notes before whitespace stripping and TVT parsing.
            let mut text = view.string_value(child);
            while let Some(&next) = children.peek() {
                if view.kind(next) == Some(XdmNodeKind::Text) {
                    text.push_str(&view.string_value(next));
                } else if !is_xsl_element(next, view, "note") {
                    break;
                }
                children.next();
            }
            if let Some(instr) = compile_text(text, parent, view, state)? {
                out.push(instr);
            }
        } else if let Some(instr) = compile_node(child, view, state)? {
            out.push(instr);
        }
    }
    check_tail(&out)?;
    Ok(out)
}

/// `xsl:next-iteration` and `xsl:break` must come last (XTSE3120).
fn check_tail(body: &[Instruction]) -> Result<()> {
    let early = body.iter().rev().skip(1).any(|i| {
        matches!(i, Instruction::NextIteration(_) | Instruction::Break(_))
    });
    if early {
        return Err(Error::new(
            ErrorCode::Xtse3120,
            "xsl:next-iteration and xsl:break must come last",
        ));
    }
    Ok(())
}

fn preserve_space(mut el: NodeId, view: &TreeView<'_, '_>) -> bool {
    const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
    if is_xsl_element(el, view, "attribute-set") {
        return false;
    }
    if is_xsl_element(el, view, "text") {
        return true;
    }
    loop {
        match view.document().attribute(el, (XML_NS, "space")).as_deref() {
            Some("preserve") => return true,
            Some("default") => return false,
            _ => {}
        }
        let Some(parent) = view.parent(el) else { return false };
        el = parent;
    }
}

fn compile_text(
    text: String,
    parent: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
) -> Result<Option<Instruction>> {
    if text.bytes().all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        && !preserve_space(parent, view)
    {
        return Ok(None);
    }
    if state.expand_text {
        Ok(Some(Instruction::TextTemplate {
            template: ValueTemplate::parse(&text)?,
            static_ctx: build_static_context(parent, view, state),
        }))
    } else {
        Ok(Some(Instruction::LiteralText(text.into_boxed_str())))
    }
}

fn compile_node(
    node: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
) -> Result<Option<Instruction>> {
    match view.kind(node) {
        Some(XdmNodeKind::Text) => compile_text(
            view.string_value(node),
            view.parent(node).unwrap_or(node),
            view,
            state,
        ),
        Some(XdmNodeKind::Element) => {
            let Some(name) = view.node_name(node) else {
                return Ok(None);
            };
            if !use_when(node, view, state)? {
                return Ok(None);
            }
            if name.uri() == XSL_NS {
                if name.local_name() == "note" {
                    return Ok(None);
                }
                compile_xsl_instr(node, name.local_name(), view, state)
            } else {
                compile_literal_element(node, name.to_owned(), view, state)
                    .map(Some)
            }
        }
        _ => Ok(None),
    }
}

fn compile_literal_element(
    el: NodeId,
    name: OwnedName,
    view: &TreeView<'_, '_>,
    parent_state: &CompileState,
) -> Result<Instruction> {
    let doc = view.document();
    let state = update_state(el, view, parent_state, false)?;
    let sc = build_static_context(el, view, &state);
    if state.extension_uris.iter().any(|u| u.as_ref() == name.as_name().uri())
    {
        let (_, mut with_params) = compile_sorts_and_params(el, view, &state)?;
        for attr in view.attributes(el) {
            let Some(q) = view.node_name(attr) else { continue };
            if q.uri() == XSL_NS {
                continue;
            }
            with_params.push(ParamDecl {
                declared_type: None,
                name: q.to_owned(),
                tunnel: false,
                default: Some(VarValue::Select(parse(&doc.content(attr))?)),
                static_ctx: sc.clone(),
            });
        }
        let mut fallback = None;
        for child in view.children(el) {
            if is_xsl_element(child, view, "fallback") {
                let local = update_state(child, view, &state, true)?;
                fallback
                    .get_or_insert_with(Vec::new)
                    .extend(compile_body(child, view, &local)?);
            }
        }
        return Ok(Instruction::CallTemplate {
            fallback,
            name,
            with_params,
            static_ctx: sc,
        });
    }
    let mut attrs = Vec::new();
    for attr_id in view.attributes(el) {
        let Some(aname) = view.node_name(attr_id) else {
            continue;
        };
        if aname.uri() == XSL_NS {
            let local = aname.local_name().trim_start_matches('_');
            if !matches!(
                local,
                "version"
                    | "expand-text"
                    | "use-when"
                    | "type"
                    | "validation"
                    | "use-attribute-sets"
                    | "exclude-result-prefixes"
                    | "extension-element-prefixes"
                    | "xpath-default-namespace"
                    | "default-mode"
                    | "default-collation"
                    | "default-validation"
                    | "inherit-namespaces"
                    | "schema-role"
            ) && !forwards_compatible(el, view)
            {
                return Err(Error::new(
                    ErrorCode::Xtse0805,
                    format!("unknown XSLT attribute {local}"),
                ));
            }
            continue;
        }
        let val = doc.content(attr_id);
        attrs.push((aname.to_owned(), ValueTemplate::parse(&val)?));
    }
    let namespaces: Vec<(Option<Box<str>>, Box<str>)> = view
        .namespace_nodes(el)
        .into_iter()
        .filter(|ns| {
            ns.prefix() != Some("xml")
                && !state.excluded_uris.iter().any(|u| u.as_ref() == ns.uri())
        })
        .map(|ns| (ns.prefix().map(Into::into), ns.uri().into()))
        .collect();
    let body = compile_body(el, view, &state)?;
    let use_attribute_sets = parse_qname_list(
        doc.attribute(el, (XSL_NS, "use-attribute-sets")),
        el,
        view,
    )?;
    let find = |uri: &str| state.aliases.iter().find(|a| a.0.as_ref() == uri);
    let alias_name = |n: OwnedName| match find(n.as_name().uri()) {
        Some((_, prefix, uri)) => {
            let out = OwnedName::new(uri, n.as_name().local_name());
            match prefix {
                Some(p) if !uri.is_empty() => out.with_prefix(p),
                _ => out,
            }
        }
        None => n,
    };
    let name = alias_name(name);
    // Unprefixed attributes are in no namespace and never aliased.
    let attrs = attrs
        .into_iter()
        .map(|(n, v)| match n.as_name().uri() {
            "" => (n, v),
            _ => (alias_name(n), v),
        })
        .collect();
    let namespaces = namespaces
        .into_iter()
        .filter_map(|(prefix, uri)| match find(&uri) {
            Some((_, _, u)) if u.is_empty() => None,
            Some((_, p, u)) => Some((p.clone(), u.clone())),
            None => Some((prefix, uri)),
        })
        .collect();
    Ok(Instruction::LiteralElement {
        name,
        attrs,
        use_attribute_sets,
        namespaces,
        body,
        static_ctx: sc,
    })
}

fn parse_qname_list(
    raw: Option<String>,
    el: NodeId,
    view: &TreeView<'_, '_>,
) -> Result<Vec<OwnedName>> {
    let Some(s) = raw else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for tok in s.split([' ', '\t', '\r', '\n']) {
        if !tok.is_empty() {
            out.push(resolve_attr_qname(tok, el, view)?);
        }
    }
    Ok(out)
}

/// The attributes of XSLT 4.0 instructions, besides the standard
/// ones. Others raise XTSE0090.
const INSTRUCTION_ATTRIBUTES: &[(&str, &[&str])] = &[
    ("analyze-string", &["select", "regex", "flags"]),
    ("apply-imports", &[]),
    ("apply-templates", &["select", "mode"]),
    ("array", &["select", "for-each", "use", "composite"]),
    ("array-member", &["select"]),
    (
        "attribute",
        &["name", "namespace", "select", "separator", "type", "validation"],
    ),
    ("break", &["select"]),
    ("call-template", &["name"]),
    ("choose", &[]),
    ("comment", &["select"]),
    ("context-item", &["as", "use"]),
    (
        "copy",
        &[
            "select",
            "copy-namespaces",
            "inherit-namespaces",
            "use-attribute-sets",
            "type",
            "validation",
        ],
    ),
    (
        "copy-of",
        &[
            "select",
            "copy-accumulators",
            "copy-namespaces",
            "type",
            "validation",
        ],
    ),
    ("document", &["validation", "type"]),
    (
        "element",
        &[
            "name",
            "namespace",
            "inherit-namespaces",
            "use-attribute-sets",
            "type",
            "validation",
        ],
    ),
    ("fallback", &[]),
    ("for-each", &["select"]),
    (
        "for-each-group",
        &[
            "select",
            "group-by",
            "group-adjacent",
            "group-starting-with",
            "group-ending-with",
            "split-when",
            "composite",
            "collation",
        ],
    ),
    ("fork", &[]),
    ("if", &["test", "then", "else"]),
    ("iterate", &["select"]),
    ("map", &["select", "duplicates"]),
    ("map-entry", &["key", "select"]),
    ("merge", &[]),
    ("message", &["select", "terminate", "error-code"]),
    ("namespace", &["name", "select"]),
    ("next-iteration", &[]),
    ("next-match", &[]),
    (
        "number",
        &[
            "value",
            "select",
            "level",
            "count",
            "from",
            "format",
            "lang",
            "letter-value",
            "ordinal",
            "start-at",
            "grouping-separator",
            "grouping-size",
        ],
    ),
    ("on-completion", &["select"]),
    ("on-empty", &["select"]),
    ("on-non-empty", &["select"]),
    ("perform-sort", &["select"]),
    ("processing-instruction", &["name", "select"]),
    ("sequence", &["select", "as"]),
    (
        "source-document",
        &["href", "streamable", "use-accumulators", "validation", "type"],
    ),
    ("text", &["select", "separator", "disable-output-escaping"]),
    ("try", &["select", "rollback-output"]),
    ("value-of", &["select", "separator", "disable-output-escaping"]),
    ("variable", &["name", "select", "as", "static", "visibility"]),
    ("where-populated", &[]),
];

/// The XSLT instructions this compiler supports, for
/// `fn:element-available`.
pub(crate) const XSLT_INSTRUCTIONS: &[&str] = &[
    "analyze-string",
    "apply-imports",
    "apply-templates",
    "array",
    "array-member",
    "attribute",
    "break",
    "call-template",
    "choose",
    "comment",
    "copy",
    "copy-of",
    "document",
    "element",
    "fallback",
    "for-each",
    "for-each-group",
    "fork",
    "if",
    "iterate",
    "map",
    "map-entry",
    "merge",
    "message",
    "namespace",
    "next-iteration",
    "next-match",
    "number",
    "on-empty",
    "on-non-empty",
    "perform-sort",
    "processing-instruction",
    "result-document",
    "select",
    "sequence",
    "source-document",
    "text",
    "try",
    "value-of",
    "variable",
    "where-populated",
];

/// The functions `use-when` may call while the stylesheet is compiled.
struct StaticHost;

impl<'g> HostFunctions<'g> for StaticHost {
    fn call(
        &self,
        name: &OwnedName,
        args: &[crate::xdm::Sequence],
        ctx: &DynamicContext<'_, 'g>,
    ) -> Option<Result<crate::xdm::Sequence>> {
        crate::xslt::eval::static_call(name, args, ctx, &[])
    }
}

/// Whether `el` is compiled: its `use-when` (`xsl:use-when` on a
/// literal result element) is true, evaluated with the element's
/// namespaces and no context item (XSLT 4.0 §3.13.1). Stylesheet
/// functions and static parameters are not available to it yet.
fn use_when(
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
) -> Result<bool> {
    let doc = view.document();
    let raw = match view.node_name(el) {
        Some(q) if q.uri() == XSL_NS => doc.attribute(el, "use-when"),
        Some(_) => doc.attribute(el, (XSL_NS, "use-when")),
        None => None,
    };
    let Some(raw) = raw else { return Ok(true) };
    static_eval(&raw, el, view, state)?.effective_boolean_value()
}

/// Evaluates `raw` at compile time, as `use-when` and static
/// parameters are: the element's namespaces, the static parameters so
/// far, and no context item.
fn static_eval(
    raw: &str,
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
) -> Result<crate::xdm::Sequence> {
    let sc = build_static_context(el, view, state);
    let mut ctx = DynamicContext::new(
        crate::xdm::DocSet::new().with_strings(view.document().strings()),
    )
    .with_static(sc);
    // Static evaluation starts a fresh context outside runtime limits.
    ctx.transform_depth = crate::xpath::eval::transform::MAX_DEPTH;
    for (name, value) in state.statics.iter() {
        ctx.bind_var(name.clone(), value.clone());
    }
    parse(raw)?.evaluate_with_host(&ctx, &StaticHost)
}

/// The value of a static `xsl:param` or `xsl:variable`: its `select`,
/// or the empty string without one.
fn static_value(
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
) -> Result<crate::xdm::Sequence> {
    match view.document().attribute(el, "select") {
        Some(raw) => static_eval(&raw, el, view, state),
        None => Ok(crate::xdm::Sequence::from(crate::xdm::Atomic::string(""))),
    }
}

/// Whether `el` is in forwards-compatible mode: the nearest `version`
/// (`xsl:version` on a literal result element) is above 4.0, and
/// unknown attributes are then ignored.
fn forwards_compatible(el: NodeId, view: &TreeView<'_, '_>) -> bool {
    let doc = view.document();
    let mut cur = Some(el);
    while let Some(n) = cur {
        let version = match view.node_name(n) {
            Some(q) if q.uri() == XSL_NS => doc.attribute(n, "version"),
            Some(_) => doc.attribute(n, (XSL_NS, "version")),
            None => None,
        };
        if let Some(v) = version {
            return v.trim().parse::<f64>().is_ok_and(|v| v > 4.0);
        }
        cur = view.parent(n);
    }
    false
}

/// Checks the yes/no attributes of every XSLT element under `el`
/// (XTSE0020). Value templates and forwards-compatible parts are left
/// alone.
fn check_booleans(el: NodeId, view: &TreeView<'_, '_>) -> Result<()> {
    const BOOLEANS: &[&str] = &[
        "composite",
        "copy-namespaces",
        "disable-output-escaping",
        "inherit-namespaces",
        "override",
        "override-extension-function",
        "required",
        "sort-before-merge",
        "stable",
        "static",
        "streamable",
        "tunnel",
    ];
    let mut pending = vec![el];
    while let Some(n) = pending.pop() {
        for c in view.children(n) {
            if view.kind(c) == Some(XdmNodeKind::Element) {
                pending.push(c);
            }
        }
        if !view.node_name(n).is_some_and(|q| q.uri() == XSL_NS)
            || forwards_compatible(n, view)
        {
            continue;
        }
        for attr in view.attributes(n) {
            let Some(name) = view.node_name(attr) else { continue };
            if !name.uri().is_empty() || !BOOLEANS.contains(&name.local_name())
            {
                continue;
            }
            let value = view.string_value(attr);
            if !value.contains('{') {
                parse_xsl_bool(&value, name.local_name())?;
            }
        }
    }
    Ok(())
}

fn check_attributes(
    el: NodeId,
    view: &TreeView<'_, '_>,
    allowed: &[&str],
) -> Result<()> {
    for attr in view.attributes(el) {
        let Some(name) = view.node_name(attr) else { continue };
        if !name.uri().is_empty() && name.uri() != XSL_NS {
            continue;
        }
        let local = name.local_name();
        let key = local.strip_prefix('_').unwrap_or(local);
        if name.uri().is_empty()
            && (allowed.contains(&key)
                || matches!(
                    key,
                    "version"
                        | "default-collation"
                        | "default-mode"
                        | "default-validation"
                        | "exclude-result-prefixes"
                        | "expand-text"
                        | "extension-element-prefixes"
                        | "schema-role"
                        | "use-when"
                        | "xpath-default-namespace"
                ))
        {
            continue;
        }
        return Err(Error::new(
            ErrorCode::Xtse0090,
            format!(
                "unexpected attribute {local} on {}",
                view.document().node_name(el)
            ),
        ));
    }
    Ok(())
}

/// Reads `xsl:accumulator`: a name, `initial-value`, and one or more
/// `xsl:accumulator-rule`.
fn compile_accumulator(
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
    sc: &StaticContext,
) -> Result<Accumulator> {
    let doc = view.document();
    let missing = |what: &str| {
        Error::new(
            ErrorCode::Xtse0010,
            format!("xsl:accumulator missing '{what}'"),
        )
    };
    let raw = doc.attribute(el, "name").ok_or_else(|| missing("name"))?;
    let name = resolve_attr_qname(&raw, el, view)?;
    let initial = doc
        .attribute(el, "initial-value")
        .ok_or_else(|| missing("initial-value"))?;
    let mut rules = Vec::new();
    for child in view.children(el) {
        if view.kind(child) != Some(XdmNodeKind::Element) {
            continue;
        }
        if !is_xsl_element(child, view, "accumulator-rule") {
            return Err(Error::new(
                ErrorCode::Xtse0010,
                "xsl:accumulator holds only xsl:accumulator-rule",
            ));
        }
        let rst = update_state(child, view, state, true)?;
        let rsc = build_static_context(child, view, &rst);
        let pattern =
            doc.attribute(child, "match").ok_or_else(|| missing("match"))?;
        let end = match doc.attribute(child, "phase").as_deref().map(str::trim)
        {
            None | Some("start") => false,
            Some("end") => true,
            Some(other) => {
                return Err(Error::new(
                    ErrorCode::Xtse0020,
                    format!("invalid phase {other:?}"),
                ));
            }
        };
        rules.push(AccumulatorRule {
            pattern: Pattern::parse(&pattern)?,
            end,
            value: compile_branch(child, "select", view, &rst, &rsc)?,
            static_ctx: rsc,
        });
    }
    if rules.is_empty() {
        return Err(missing("xsl:accumulator-rule"));
    }
    Ok(Accumulator {
        name,
        initial: parse(&initial)?,
        rules,
        static_ctx: sc.clone(),
    })
}

/// Reads `xsl:merge`: one or more `xsl:merge-source`, each with one or
/// more `xsl:merge-key`, then `xsl:merge-action`. The sources' keys
/// must agree in number (XTSE2200).
fn compile_merge(
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
) -> Result<Instruction> {
    let doc = view.document();
    let misplaced = |what: &str| {
        Error::new(
            ErrorCode::Xtse0010,
            format!("misplaced {what} in xsl:merge"),
        )
    };
    let mut sources: Vec<MergeSource> = Vec::new();
    let mut action = None;
    for child in view.children(el) {
        match view.kind(child) {
            Some(XdmNodeKind::Element) => {}
            Some(XdmNodeKind::Text)
                if view.string_value(child).trim().is_empty() =>
            {
                continue;
            }
            Some(XdmNodeKind::Text) => return Err(misplaced("text")),
            _ => continue,
        }
        let st = update_state(child, view, state, true)?;
        let sc = build_static_context(child, view, &st);
        if is_xsl_element(child, view, "merge-source") {
            if action.is_some() {
                return Err(misplaced("xsl:merge-source"));
            }
            let expr = |name: &str| -> Result<Option<Expr>> {
                doc.attribute(child, name).map(|s| parse(&s)).transpose()
            };
            let (for_each_item, for_each_source) =
                (expr("for-each-item")?, expr("for-each-source")?);
            if for_each_item.is_some() && for_each_source.is_some() {
                return Err(Error::new(
                    ErrorCode::Xtse3195,
                    "both for-each-item and for-each-source",
                ));
            }
            let name: Option<Box<str>> =
                doc.attribute(child, "name").map(|n| n.trim().into());
            if name.is_some() && sources.iter().any(|s| s.name == name) {
                return Err(Error::new(
                    ErrorCode::Xtse3190,
                    "two xsl:merge-source with one name",
                ));
            }
            let mut keys = Vec::new();
            for k in view.children(child) {
                if view.kind(k) != Some(XdmNodeKind::Element) {
                    continue;
                }
                if !is_xsl_element(k, view, "merge-key") {
                    return Err(misplaced("element in xsl:merge-source"));
                }
                let kst = update_state(k, view, &st, true)?;
                let ksc = build_static_context(k, view, &kst);
                let attr = |n: &str| {
                    doc.attribute(k, n).map(|v| v.trim().to_string())
                };
                keys.push(MergeKey {
                    value: compile_branch(k, "select", view, &kst, &ksc)
                        .map_err(|e| {
                            Error::new(
                                ErrorCode::Xtse3200,
                                e.detail().to_string(),
                            )
                        })?,
                    descending: attr("order").as_deref() == Some("descending"),
                    numeric: attr("data-type").as_deref() == Some("number"),
                });
            }
            if keys.is_empty() {
                return Err(misplaced(
                    "xsl:merge-source without xsl:merge-key",
                ));
            }
            sources.push(MergeSource {
                name,
                for_each_item,
                for_each_source,
                select: expr("select")?.ok_or_else(|| {
                    Error::new(
                        ErrorCode::Xtse0010,
                        "xsl:merge-source missing 'select'",
                    )
                })?,
                sort: matches!(
                    doc.attribute(child, "sort-before-merge")
                        .as_deref()
                        .map(str::trim),
                    Some("yes" | "true" | "1")
                ),
                keys,
                static_ctx: sc,
            });
        } else if is_xsl_element(child, view, "merge-action") {
            if action.is_some() || sources.is_empty() {
                return Err(misplaced("xsl:merge-action"));
            }
            action = Some(compile_body(child, view, &st)?);
        } else if is_xsl_element(child, view, "fallback") {
            continue;
        } else {
            return Err(misplaced("element"));
        }
    }
    let Some(action) = action else {
        return Err(misplaced("xsl:merge without xsl:merge-action"));
    };
    let n = sources[0].keys.len();
    if sources.iter().any(|s| s.keys.len() != n) {
        return Err(Error::new(
            ErrorCode::Xtse2200,
            "merge sources have different numbers of keys",
        ));
    }
    Ok(Instruction::Merge { sources, action })
}

/// Reads `xsl:namespace-alias`. `#default` names the default
/// namespace, or no namespace when there is none.
fn namespace_alias(el: NodeId, view: &TreeView<'_, '_>) -> Result<Alias> {
    let doc = view.document();
    let uri_of = |attr: &str| -> Result<(Option<Box<str>>, Box<str>)> {
        let raw = doc.attribute(el, attr).ok_or_else(|| {
            Error::new(
                ErrorCode::Xtse0010,
                format!("xsl:namespace-alias missing '{attr}'"),
            )
        })?;
        let raw = raw.trim();
        let prefix = (raw != "#default").then_some(raw);
        match doc.search_ns(el, prefix) {
            Some(uri) => Ok((prefix.map(Into::into), uri.into())),
            None if prefix.is_none() => Ok((None, "".into())),
            None => Err(Error::new(
                ErrorCode::Xtse0812,
                format!("no namespace is bound to prefix {raw:?}"),
            )),
        }
    };
    let (_, from) = uri_of("stylesheet-prefix")?;
    let (prefix, to) = uri_of("result-prefix")?;
    Ok((from, prefix, to))
}

/// XTSE3125 in place of XTSE0010 for `xsl:break` and
/// `xsl:on-completion`.
fn both_select_and_content(e: Error) -> Error {
    match e.code() {
        ErrorCode::Xtse0010 => {
            Error::new(ErrorCode::Xtse3125, e.detail().to_string())
        }
        _ => e,
    }
}

fn has_duplicate<'a>(names: impl Iterator<Item = &'a OwnedName>) -> bool {
    let names: Vec<_> = names.collect();
    names.iter().enumerate().any(|(i, n)| names[..i].contains(n))
}

fn compile_branch(
    el: NodeId,
    attr: &str,
    view: &TreeView<'_, '_>,
    state: &CompileState,
    sc: &StaticContext,
) -> Result<Vec<Instruction>> {
    let body = compile_body(el, view, state)?;
    let Some(raw) = view.document().attribute(el, attr) else {
        return Ok(body);
    };
    if !body.is_empty() {
        return Err(Error::new(
            ErrorCode::Xtse0010,
            "branch has both expression and content",
        ));
    }
    Ok(vec![Instruction::Sequence {
        select: parse(&raw)?,
        static_ctx: sc.clone(),
    }])
}

pub(super) fn parse_starts(s: &str, code: ErrorCode) -> Result<Vec<i64>> {
    let invalid = || Error::new(code, "invalid start-at list");
    let starts = s
        .split_ascii_whitespace()
        .map(|n| n.parse().map_err(|_| invalid()))
        .collect::<Result<Vec<_>>>()?;
    if starts.is_empty() {
        return Err(invalid());
    }
    Ok(starts)
}

fn compile_xsl_instr(
    el: NodeId,
    local: &str,
    view: &TreeView<'_, '_>,
    parent_state: &CompileState,
) -> Result<Option<Instruction>> {
    let doc = view.document();
    if let Some((_, allowed)) =
        INSTRUCTION_ATTRIBUTES.iter().find(|(name, _)| *name == local)
    {
        if !forwards_compatible(el, view) {
            check_attributes(el, view, allowed)?;
        }
    }
    let state = update_state(el, view, parent_state, true)?;
    let sc = build_static_context(el, view, &state);

    let conflict = match local {
        "attribute" => Some(ErrorCode::Xtse0840),
        "value-of" => Some(ErrorCode::Xtse0870),
        "processing-instruction" => Some(ErrorCode::Xtse0880),
        "namespace" => Some(ErrorCode::Xtse0910),
        "comment" => Some(ErrorCode::Xtse0940),
        _ => None,
    };
    if let Some(code) = conflict {
        if doc.attribute(el, "select").is_some() && has_content(el, view) {
            return Err(Error::new(
                code,
                format!("xsl:{local} has select and content"),
            ));
        }
    }
    let instr = match local {
        "text" | "value-of" => {
            let select =
                doc.attribute(el, "select").map(|s| parse(&s)).transpose()?;
            let separator = doc
                .attribute(el, "separator")
                .map(|s| ValueTemplate::parse(&s))
                .transpose()?;
            let body = if select.is_none() {
                compile_body(el, view, &state)?
            } else {
                Vec::new()
            };
            if local == "text"
                && select.is_none()
                && body.len() == 1
                && matches!(
                    body[0],
                    Instruction::LiteralText(_)
                        | Instruction::TextTemplate { .. }
                )
            {
                return Ok(body.into_iter().next());
            }
            Instruction::ValueOf { select, body, separator, static_ctx: sc }
        }
        "apply-templates" => {
            let select =
                doc.attribute(el, "select").map(|s| parse(&s)).transpose()?;
            let modes = parse_modes(
                &state.default_mode,
                doc.attribute(el, "mode"),
                el,
                view,
            )?;
            let mode = modes.into_iter().next().unwrap_or(ModeName::Default);
            check_declared_mode(&state, &mode)?;
            let (sorts, with_params) =
                compile_sorts_and_params(el, view, &state)?;
            Instruction::ApplyTemplates {
                select,
                mode,
                sorts,
                with_params,
                static_ctx: sc,
            }
        }
        "call-template" => {
            let raw_name = doc.attribute(el, "name").ok_or_else(|| {
                Error::new(
                    ErrorCode::Xtse0010,
                    "xsl:call-template missing 'name'",
                )
            })?;
            let name = resolve_attr_qname(&raw_name, el, view)?;
            let (_, with_params) = compile_sorts_and_params(el, view, &state)?;
            Instruction::CallTemplate {
                fallback: None,
                name,
                with_params,
                static_ctx: sc,
            }
        }
        "for-each" => {
            let raw_sel = doc.attribute(el, "select").ok_or_else(|| {
                Error::new(
                    ErrorCode::Xtse0010,
                    "xsl:for-each missing 'select'",
                )
            })?;
            let select = parse(&raw_sel)?;
            let mut sorts = Vec::new();
            let mut body = Vec::new();
            for child in view.children(el) {
                if is_xsl_element(child, view, "sort") {
                    if !body.is_empty() {
                        return Err(Error::new(
                            ErrorCode::Xtse0010,
                            "sort must precede the body",
                        ));
                    }
                    let sst = update_state(child, view, &state, true)?;
                    let ssc = build_static_context(child, view, &sst);
                    sorts.push(compile_sort(child, view, &ssc)?);
                    continue;
                }
                if let Some(i) = compile_node(child, view, &state)? {
                    body.push(i);
                }
            }
            Instruction::ForEach { select, sorts, body, static_ctx: sc }
        }
        "if" => {
            let raw_test = doc.attribute(el, "test").ok_or_else(|| {
                Error::new(ErrorCode::Xtse0010, "xsl:if missing 'test'")
            })?;
            let test = parse(&raw_test)?;
            let body = compile_branch(el, "then", view, &state, &sc)?;
            if let Some(raw) = doc.attribute(el, "else") {
                let otherwise = vec![Instruction::Sequence {
                    select: parse(&raw)?,
                    static_ctx: sc.clone(),
                }];
                Instruction::Choose { when: vec![(test, body, sc)], otherwise }
            } else {
                Instruction::If { test, body, static_ctx: sc }
            }
        }
        "choose" | "switch" => {
            // Bind once in a nested scope. The internal name cannot
            // occur as a variable name in a stylesheet.
            const KEY: &str = "#switch";
            let selector = if local == "switch" {
                let raw = doc.attribute(el, "select").ok_or_else(|| {
                    Error::new(
                        ErrorCode::Xtse0010,
                        "xsl:switch missing 'select'",
                    )
                })?;
                Some(parse(&raw)?)
            } else {
                None
            };
            let mut fallback = false;
            let mut when = Vec::new();
            let mut otherwise = None;
            for child in view.children(el) {
                if view.kind(child) != Some(XdmNodeKind::Element) {
                    continue;
                }
                let Some(cn) = view.node_name(child) else {
                    continue;
                };
                if is_xsl_element(child, view, "note") {
                    continue;
                }
                if selector.is_some()
                    && is_xsl_element(child, view, "fallback")
                {
                    fallback = true;
                    continue;
                }
                if fallback || otherwise.is_some() || cn.uri() != XSL_NS {
                    return Err(Error::new(
                        ErrorCode::Xtse0010,
                        format!("misplaced child of xsl:{local}"),
                    ));
                }
                let cst = update_state(child, view, &state, true)?;
                let csc = build_static_context(child, view, &cst);
                match cn.local_name() {
                    "when" => {
                        let raw =
                            doc.attribute(child, "test").ok_or_else(|| {
                                Error::new(
                                    ErrorCode::Xtse0010,
                                    "xsl:when missing 'test'",
                                )
                            })?;
                        let test = parse(&raw)?;
                        let test = if selector.is_some() {
                            Expr::Binary {
                                op: BinaryOp::GenEq,
                                left: Box::new(Expr::VarRef(
                                    QNameRef::unprefixed(KEY),
                                )),
                                right: Box::new(test),
                            }
                        } else {
                            test
                        };
                        when.push((
                            test,
                            compile_branch(child, "select", view, &cst, &csc)?,
                            csc,
                        ));
                    }
                    "otherwise" => {
                        otherwise = Some(compile_branch(
                            child, "select", view, &cst, &csc,
                        )?);
                    }
                    other => {
                        return Err(Error::new(
                            ErrorCode::Xtse0010,
                            format!(
                                "unexpected xsl:{other} inside xsl:{local}"
                            ),
                        ));
                    }
                }
            }
            if when.is_empty() {
                return Err(Error::new(
                    ErrorCode::Xtse0010,
                    format!("xsl:{local} requires xsl:when"),
                ));
            }
            let choose = Instruction::Choose {
                when,
                otherwise: otherwise.unwrap_or_default(),
            };
            if let Some(select) = selector {
                Instruction::SequenceBody(vec![
                    Instruction::Variable {
                        name: OwnedName::new("", KEY),
                        value: VarValue::Select(select),
                        static_ctx: sc,
                    },
                    choose,
                ])
            } else {
                choose
            }
        }
        "variable" => {
            let (name, value) = compile_var(el, view, &state)?;
            Instruction::Variable { name, value, static_ctx: sc }
        }
        "copy" => {
            let use_attribute_sets = parse_qname_list(
                doc.attribute(el, "use-attribute-sets"),
                el,
                view,
            )?;
            let copy = Instruction::Copy {
                use_attribute_sets,
                body: compile_body(el, view, &state)?,
            };
            match doc.attribute(el, "select") {
                Some(raw) => Instruction::ForEach {
                    select: parse(&raw)?,
                    sorts: Vec::new(),
                    body: vec![copy],
                    static_ctx: sc,
                },
                None => copy,
            }
        }
        "copy-of" => {
            let raw_sel = doc.attribute(el, "select").ok_or_else(|| {
                Error::new(ErrorCode::Xtse0010, "xsl:copy-of missing 'select'")
            })?;
            Instruction::CopyOf { select: parse(&raw_sel)?, static_ctx: sc }
        }
        "element" => {
            check_attributes(
                el,
                view,
                &[
                    "name",
                    "namespace",
                    "inherit-namespaces",
                    "use-attribute-sets",
                    "type",
                    "validation",
                ],
            )?;
            let raw_name = doc.attribute(el, "name").ok_or_else(|| {
                Error::new(ErrorCode::Xtse0010, "xsl:element missing 'name'")
            })?;
            let namespace = doc
                .attribute(el, "namespace")
                .map(|s| ValueTemplate::parse(&s))
                .transpose()?;
            let use_attribute_sets = parse_qname_list(
                doc.attribute(el, "use-attribute-sets"),
                el,
                view,
            )?;
            Instruction::Element {
                name: ValueTemplate::parse(&raw_name)?,
                namespace,
                use_attribute_sets,
                body: compile_body(el, view, &state)?,
                static_ctx: sc,
            }
        }
        "attribute" => {
            let raw_name = doc.attribute(el, "name").ok_or_else(|| {
                Error::new(ErrorCode::Xtse0010, "xsl:attribute missing 'name'")
            })?;
            let namespace = doc
                .attribute(el, "namespace")
                .map(|s| ValueTemplate::parse(&s))
                .transpose()?;
            let select =
                doc.attribute(el, "select").map(|s| parse(&s)).transpose()?;
            let body = if select.is_none() {
                compile_body(el, view, &state)?
            } else {
                Vec::new()
            };
            Instruction::Attribute {
                name: ValueTemplate::parse(&raw_name)?,
                namespace,
                select,
                body,
                static_ctx: sc,
            }
        }
        "comment" => {
            let select =
                doc.attribute(el, "select").map(|s| parse(&s)).transpose()?;
            let body = if select.is_none() {
                compile_body(el, view, &state)?
            } else {
                Vec::new()
            };
            Instruction::Comment { select, body, static_ctx: sc }
        }
        "processing-instruction" => {
            let raw_name = doc.attribute(el, "name").ok_or_else(|| {
                Error::new(
                    ErrorCode::Xtse0010,
                    "xsl:processing-instruction missing 'name'",
                )
            })?;
            let select =
                doc.attribute(el, "select").map(|s| parse(&s)).transpose()?;
            let body = if select.is_none() {
                compile_body(el, view, &state)?
            } else {
                Vec::new()
            };
            Instruction::ProcessingInstruction {
                name: ValueTemplate::parse(&raw_name)?,
                select,
                body,
                static_ctx: sc,
            }
        }
        "on-empty" => {
            if view.following_siblings(el).into_iter().any(|n| {
                match view.kind(n) {
                    Some(XdmNodeKind::Element) => {
                        !is_xsl_element(n, view, "on-empty")
                            && !is_xsl_element(n, view, "fallback")
                    }
                    Some(XdmNodeKind::Text) => {
                        !view.string_value(n).trim().is_empty()
                    }
                    _ => false,
                }
            }) {
                return Err(Error::new(
                    ErrorCode::Xtse0010,
                    "xsl:on-empty must come last",
                ));
            }
            let body = match doc.attribute(el, "select") {
                Some(raw) => vec![Instruction::Sequence {
                    select: parse(&raw)?,
                    static_ctx: sc,
                }],
                None => compile_body(el, view, &state)?,
            };
            Instruction::OnEmpty(body)
        }
        "merge" => compile_merge(el, view, &state)?,
        "on-non-empty" => Instruction::OnNonEmpty(compile_branch(
            el, "select", view, &state, &sc,
        )?),
        "sequence" => match doc.attribute(el, "select") {
            Some(raw) => {
                Instruction::Sequence { select: parse(&raw)?, static_ctx: sc }
            }
            None => Instruction::SequenceBody(compile_body(el, view, &state)?),
        },
        "for-each-group" => {
            let raw_sel = doc.attribute(el, "select").ok_or_else(|| {
                Error::new(
                    ErrorCode::Xtse0010,
                    "xsl:for-each-group missing 'select'",
                )
            })?;
            let select = parse(&raw_sel)?;
            let gb = doc.attribute(el, "group-by");
            let ga = doc.attribute(el, "group-adjacent");
            let gs = doc.attribute(el, "group-starting-with");
            let ge = doc.attribute(el, "group-ending-with");
            let count =
                [gb.is_some(), ga.is_some(), gs.is_some(), ge.is_some()]
                    .into_iter()
                    .filter(|b| *b)
                    .count();
            if count != 1 {
                return Err(Error::new(
                    ErrorCode::Xtse1080,
                    "xsl:for-each-group requires exactly one grouping attribute",
                ));
            }
            let spec = if let Some(s) = gb {
                GroupSpec::GroupBy(parse(&s)?)
            } else if let Some(s) = ga {
                GroupSpec::GroupAdjacent(parse(&s)?)
            } else if let Some(s) = gs {
                GroupSpec::GroupStartingWith(Pattern::parse(&s)?)
            } else {
                GroupSpec::GroupEndingWith(Pattern::parse(&ge.unwrap())?)
            };
            let mut sorts = Vec::new();
            let mut body = Vec::new();
            for child in view.children(el) {
                if is_xsl_element(child, view, "sort") {
                    let sst = update_state(child, view, &state, true)?;
                    let ssc = build_static_context(child, view, &sst);
                    sorts.push(compile_sort(child, view, &ssc)?);
                    continue;
                }
                if let Some(i) = compile_node(child, view, &state)? {
                    body.push(i);
                }
            }
            Instruction::ForEachGroup {
                select,
                spec,
                sorts,
                body,
                static_ctx: sc,
            }
        }
        "number" => {
            let value =
                doc.attribute(el, "value").map(|s| parse(&s)).transpose()?;
            let count = doc
                .attribute(el, "count")
                .map(|s| Pattern::parse(&s))
                .transpose()?;
            let from = doc
                .attribute(el, "from")
                .map(|s| Pattern::parse(&s))
                .transpose()?;
            let level = match doc.attribute(el, "level").as_deref() {
                None | Some("single") => NumberLevel::Single,
                Some("multiple") => NumberLevel::Multiple,
                Some("any") => NumberLevel::Any,
                Some(other) => {
                    return Err(Error::new(
                        ErrorCode::Xtse0020,
                        format!("invalid xsl:number level {other:?}"),
                    ));
                }
            };
            let fmt_raw =
                doc.attribute(el, "format").unwrap_or_else(|| "1".into());
            if value.is_some()
                && ["select", "count", "from", "level"]
                    .iter()
                    .any(|&a| doc.attribute(el, a).is_some())
            {
                return Err(Error::new(
                    ErrorCode::Xtse0975,
                    "value conflicts with node numbering",
                ));
            }
            let select =
                doc.attribute(el, "select").map(|s| parse(&s)).transpose()?;
            let start_at = doc
                .attribute(el, "start-at")
                .map(|s| {
                    if !s.contains('{') {
                        parse_starts(&s, ErrorCode::Xtse0020)?;
                    }
                    ValueTemplate::parse(&s)
                })
                .transpose()?;
            let grouping = match (
                doc.attribute(el, "grouping-size"),
                doc.attribute(el, "grouping-separator"),
            ) {
                (Some(size), Some(sep)) => Some((
                    ValueTemplate::parse(&size)?,
                    ValueTemplate::parse(&sep)?,
                )),
                _ => None,
            };
            Instruction::Number {
                select,
                start_at,
                grouping,
                value,
                count,
                from,
                level,
                format: ValueTemplate::parse(&fmt_raw)?,
                static_ctx: sc,
            }
        }
        "apply-imports" => {
            let (_, with_params) = compile_sorts_and_params(el, view, &state)?;
            Instruction::ApplyImports { with_params, static_ctx: sc }
        }
        "next-match" => {
            let (_, with_params) = compile_sorts_and_params(el, view, &state)?;
            Instruction::NextMatch { with_params, static_ctx: sc }
        }
        "try" => {
            let mut body = Vec::new();
            let mut catches = Vec::new();
            for child in view.children(el) {
                if is_xsl_element(child, view, "catch") {
                    let cst = update_state(child, view, &state, true)?;
                    let csc = build_static_context(child, view, &cst);
                    let raw_errs = doc
                        .attribute(child, "errors")
                        .unwrap_or_else(|| "*".into());
                    let errors: Vec<Box<str>> = raw_errs
                        .split([' ', '\t', '\r', '\n'])
                        .filter(|s| !s.is_empty())
                        .map(Into::into)
                        .collect();
                    let cbody = compile_body(child, view, &cst)?;
                    catches.push(CatchClause {
                        errors,
                        body: cbody,
                        static_ctx: csc,
                    });
                    continue;
                }
                if let Some(i) = compile_node(child, view, &state)? {
                    body.push(i);
                }
            }
            Instruction::Try { body, catches, static_ctx: sc }
        }
        "message" => {
            let select =
                doc.attribute(el, "select").map(|s| parse(&s)).transpose()?;
            let body = if select.is_none() {
                compile_body(el, view, &state)?
            } else {
                Vec::new()
            };
            let term_raw =
                doc.attribute(el, "terminate").unwrap_or_else(|| "no".into());
            Instruction::Message {
                select,
                body,
                terminate: ValueTemplate::parse(&term_raw)?,
                static_ctx: sc,
            }
        }
        "analyze-string" => {
            let raw_sel = doc.attribute(el, "select").ok_or_else(|| {
                Error::new(
                    ErrorCode::Xtse0010,
                    "xsl:analyze-string missing 'select'",
                )
            })?;
            let raw_regex = doc.attribute(el, "regex").ok_or_else(|| {
                Error::new(
                    ErrorCode::Xtse0010,
                    "xsl:analyze-string missing 'regex'",
                )
            })?;
            let flags_raw = doc.attribute(el, "flags").unwrap_or_default();
            let mut matching = Vec::new();
            let mut non_matching = Vec::new();
            for child in view.children(el) {
                if view.kind(child) != Some(XdmNodeKind::Element) {
                    continue;
                }
                let Some(cn) = view.node_name(child) else {
                    continue;
                };
                if cn.uri() != XSL_NS {
                    continue;
                }
                let cst = update_state(child, view, &state, true)?;
                match cn.local_name() {
                    "matching-substring" => {
                        matching = compile_body(child, view, &cst)?;
                    }
                    "non-matching-substring" => {
                        non_matching = compile_body(child, view, &cst)?;
                    }
                    other => {
                        return Err(Error::new(
                            ErrorCode::Xtse0010,
                            format!(
                                "unexpected xsl:{other} in xsl:analyze-string"
                            ),
                        ));
                    }
                }
            }
            Instruction::AnalyzeString {
                select: parse(&raw_sel)?,
                regex: ValueTemplate::parse(&raw_regex)?,
                flags: ValueTemplate::parse(&flags_raw)?,
                matching,
                non_matching,
                static_ctx: sc,
            }
        }
        "result-document" => {
            let raw_href = doc.attribute(el, "href").unwrap_or_default();
            Instruction::ResultDocument {
                href: ValueTemplate::parse(&raw_href)?,
                body: compile_body(el, view, &state)?,
                static_ctx: sc,
            }
        }
        "perform-sort" => {
            let mut sorts = Vec::new();
            let mut body = Vec::new();
            for child in view.children(el) {
                if is_xsl_element(child, view, "sort") {
                    if !body.is_empty() {
                        return Err(Error::new(
                            ErrorCode::Xtse0010,
                            "xsl:sort must come first in xsl:perform-sort",
                        ));
                    }
                    let sst = update_state(child, view, &state, true)?;
                    let ssc = build_static_context(child, view, &sst);
                    sorts.push(compile_sort(child, view, &ssc)?);
                } else if let Some(i) = compile_node(child, view, &state)? {
                    body.push(i);
                }
            }
            let select =
                doc.attribute(el, "select").map(|s| parse(&s)).transpose()?;
            if select.is_some() && !body.is_empty() {
                return Err(Error::new(
                    ErrorCode::Xtse1040,
                    "xsl:perform-sort has both select and content",
                ));
            }
            Instruction::PerformSort { select, sorts, body, static_ctx: sc }
        }
        "map" => Instruction::Map {
            body: compile_branch(el, "select", view, &state, &sc)?,
            duplicates: doc
                .attribute(el, "duplicates")
                .map(|s| parse(&s))
                .transpose()?,
            static_ctx: sc,
        },
        "map-entry" => {
            let raw = doc.attribute(el, "key").ok_or_else(|| {
                Error::new(ErrorCode::Xtse0010, "xsl:map-entry missing 'key'")
            })?;
            Instruction::MapEntry {
                key: parse(&raw)?,
                value: compile_branch(el, "select", view, &state, &sc)?,
                static_ctx: sc,
            }
        }
        "array" => Instruction::Array(compile_branch(
            el, "select", view, &state, &sc,
        )?),
        "array-member" => Instruction::ArrayMember(compile_branch(
            el, "select", view, &state, &sc,
        )?),
        "document" => Instruction::Document(compile_body(el, view, &state)?),
        "source-document" => {
            let href = doc.attribute(el, "href").ok_or_else(|| {
                Error::new(
                    ErrorCode::Xtse0010,
                    "xsl:source-document missing 'href'",
                )
            })?;
            Instruction::SourceDocument {
                href: ValueTemplate::parse(&href)?,
                body: compile_body(el, view, &state)?,
                static_ctx: sc,
            }
        }
        "namespace" => {
            let name = doc.attribute(el, "name").ok_or_else(|| {
                Error::new(ErrorCode::Xtse0010, "xsl:namespace missing 'name'")
            })?;
            Instruction::Namespace {
                name: ValueTemplate::parse(&name)?,
                value: compile_branch(el, "select", view, &state, &sc)?,
                static_ctx: sc,
            }
        }
        "where-populated" => {
            Instruction::WherePopulated(compile_body(el, view, &state)?)
        }
        "iterate" => {
            let raw = doc.attribute(el, "select").ok_or_else(|| {
                Error::new(ErrorCode::Xtse0010, "xsl:iterate missing 'select'")
            })?;
            let mut params = Vec::new();
            let mut on_completion = None;
            let mut body = Vec::new();
            let inner = CompileState { in_iterate: true, ..state.clone() };
            for child in view.children(el) {
                if is_xsl_element(child, view, "param") {
                    if !body.is_empty() || on_completion.is_some() {
                        return Err(Error::new(
                            ErrorCode::Xtse0010,
                            "xsl:param must come first in xsl:iterate",
                        ));
                    }
                    let pst = update_state(child, view, &state, true)?;
                    let psc = build_static_context(child, view, &pst);
                    params.push(compile_param(child, view, &pst, &psc)?);
                } else if is_xsl_element(child, view, "on-completion") {
                    let cst = update_state(child, view, &state, true)?;
                    let csc = build_static_context(child, view, &cst);
                    on_completion = Some(
                        compile_branch(child, "select", view, &cst, &csc)
                            .map_err(both_select_and_content)?,
                    );
                } else if view.kind(child) == Some(XdmNodeKind::Text) {
                    let text = view.string_value(child);
                    if let Some(i) = compile_text(text, el, view, &inner)? {
                        body.push(i);
                    }
                } else if let Some(i) = compile_node(child, view, &inner)? {
                    body.push(i);
                }
            }
            check_tail(&body)?;
            if has_duplicate(params.iter().map(|p| &p.name)) {
                return Err(Error::new(
                    ErrorCode::Xtse0580,
                    "two xsl:param with one name",
                ));
            }
            Instruction::Iterate {
                select: parse(&raw)?,
                params,
                on_completion,
                body,
                static_ctx: sc,
            }
        }
        "next-iteration" | "break" if !state.in_iterate => {
            return Err(Error::new(
                ErrorCode::Xtse0010,
                format!("xsl:{local} outside xsl:iterate"),
            ));
        }
        "next-iteration" => {
            let (_, with_params) = compile_sorts_and_params(el, view, &state)?;
            if has_duplicate(with_params.iter().map(|p| &p.name)) {
                return Err(Error::new(
                    ErrorCode::Xtse0670,
                    "two xsl:with-param with one name",
                ));
            }
            Instruction::NextIteration(with_params)
        }
        "break" => Instruction::Break(
            compile_branch(el, "select", view, &state, &sc)
                .map_err(both_select_and_content)?,
        ),
        // Without streaming, xsl:fork is its children in order.
        "fork" => Instruction::SequenceBody(compile_body(el, view, &state)?),
        // XSLT 4.0: the content is an XPath expression.
        "select" => {
            if view
                .children(el)
                .into_iter()
                .any(|c| view.kind(c) == Some(XdmNodeKind::Element))
            {
                return Err(Error::new(
                    ErrorCode::Xtse0010,
                    "xsl:select may only hold an expression",
                ));
            }
            Instruction::Sequence {
                select: parse(&view.string_value(el))?,
                static_ctx: sc,
            }
        }
        // Only first in xsl:template.
        "context-item" => {
            let first = view.parent(el).filter(|&p| {
                is_xsl_element(p, view, "template")
                    && view
                        .children(p)
                        .into_iter()
                        .take_while(|&c| c != el)
                        .all(|c| match view.kind(c) {
                            Some(XdmNodeKind::Text) => {
                                view.string_value(c).trim().is_empty()
                            }
                            Some(XdmNodeKind::Element) => false,
                            _ => true,
                        })
            });
            if first.is_none() {
                return Err(Error::new(
                    ErrorCode::Xtse0010,
                    "xsl:context-item must come first in xsl:template",
                ));
            }
            return Ok(None);
        }
        "fallback" => return Ok(None),
        other => {
            return Err(Error::new(
                ErrorCode::Xtse0010,
                format!("unsupported XSLT instruction xsl:{other}"),
            ));
        }
    };
    Ok(Some(instr))
}

fn compile_sorts_and_params(
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
) -> Result<(Vec<SortKey>, Vec<ParamDecl>)> {
    let mut sorts = Vec::new();
    let mut params = Vec::new();
    let xsl = view.node_name(el).is_some_and(|n| n.uri() == XSL_NS);
    let apply = is_xsl_element(el, view, "apply-templates");
    let invalid = || {
        Error::new(
            ErrorCode::Xtse0010,
            "invalid content in template invocation",
        )
    };
    for child in view.children(el) {
        if view.kind(child) == Some(XdmNodeKind::Text)
            && xsl
            && !view.string_value(child).trim().is_empty()
        {
            return Err(invalid());
        }
        if view.kind(child) != Some(XdmNodeKind::Element)
            || !use_when(child, view, state)?
            || is_xsl_element(child, view, "note")
        {
            continue;
        }
        let cst = update_state(child, view, state, true)?;
        let csc = build_static_context(child, view, &cst);
        if apply && is_xsl_element(child, view, "sort") && params.is_empty() {
            sorts.push(compile_sort(child, view, &csc)?);
        } else if is_xsl_element(child, view, "with-param") {
            params.push(compile_param(child, view, &cst, &csc)?);
        } else if is_xsl_element(el, view, "next-match")
            && is_xsl_element(child, view, "fallback")
        {
            continue;
        } else if xsl && !forwards_compatible(el, view) {
            return Err(invalid());
        }
    }
    if has_duplicate(params.iter().map(|p| &p.name)) {
        return Err(Error::new(
            ErrorCode::Xtse0670,
            "duplicate parameter in call",
        ));
    }
    Ok((sorts, params))
}

fn compile_sort(
    el: NodeId,
    view: &TreeView<'_, '_>,
    sc: &StaticContext,
) -> Result<SortKey> {
    let doc = view.document();
    let select = match doc.attribute(el, "select") {
        Some(s) => parse(&s)?,
        None => Expr::ContextItem,
    };
    let descending = match doc.attribute(el, "order").as_deref() {
        None | Some("ascending") => false,
        Some("descending") => true,
        Some(other) => {
            return Err(Error::new(
                ErrorCode::Xtse0020,
                format!("invalid sort order {other:?}"),
            ));
        }
    };
    let numeric = match doc.attribute(el, "data-type").as_deref() {
        None | Some("text") => false,
        Some("number") => true,
        Some(other) => {
            return Err(Error::new(
                ErrorCode::Xtse0020,
                format!("invalid sort data-type {other:?}"),
            ));
        }
    };
    Ok(SortKey { select, descending, numeric, static_ctx: sc.clone() })
}

fn compile_key(
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
    sc: &StaticContext,
) -> Result<KeyDecl> {
    let doc = view.document();
    let raw_name = doc.attribute(el, "name").ok_or_else(|| {
        Error::new(ErrorCode::Xtse0010, "xsl:key missing 'name'")
    })?;
    let name = resolve_attr_qname(&raw_name, el, view)?;
    let raw_match = doc.attribute(el, "match").ok_or_else(|| {
        Error::new(ErrorCode::Xtse0010, "xsl:key missing 'match'")
    })?;
    let match_pattern = Pattern::parse(&raw_match)?;
    let body = compile_body(el, view, state)?;
    let use_expr = match (doc.attribute(el, "use"), body.is_empty()) {
        (Some(raw), true) => VarValue::Select(parse(&raw)?),
        (None, false) => VarValue::Sequence(body, None),
        _ => {
            return Err(Error::new(
                ErrorCode::Xtse1205,
                "key requires exactly one of use or content",
            ));
        }
    };
    Ok(KeyDecl { name, match_pattern, use_expr, static_ctx: sc.clone() })
}

fn compile_function(
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
    sc: &StaticContext,
    precedence: usize,
    order: usize,
) -> Result<FunctionDecl> {
    let doc = view.document();
    let raw_name = doc.attribute(el, "name").ok_or_else(|| {
        Error::new(ErrorCode::Xtse0740, "xsl:function missing 'name'")
    })?;
    let name = resolve_attr_qname(&raw_name, el, view)?;
    if reserved_namespace(name.as_name().uri()) {
        return Err(Error::new(ErrorCode::Xtse0080, "reserved function name"));
    }
    if name.as_name().uri().is_empty() {
        return Err(Error::new(
            ErrorCode::Xtse0740,
            "xsl:function name must be in a namespace",
        ));
    }
    if let (Some(a), Some(b)) = (
        doc.attribute(el, "override"),
        doc.attribute(el, "override-extension-function"),
    ) {
        if parse_xsl_bool(&a, "override")?
            != parse_xsl_bool(&b, "override-extension-function")?
        {
            return Err(Error::new(
                ErrorCode::Xtse0020,
                "conflicting override attributes",
            ));
        }
    }
    if let Some(v) = doc.attribute(el, "new-each-time") {
        if v.trim() != "maybe" {
            parse_xsl_bool(&v, "new-each-time")?;
        }
    }
    let mut params = Vec::new();
    let mut body = Vec::new();
    for child in view.children(el) {
        if is_xsl_element(child, view, "param") {
            // Whitespace before a parameter is stripped even under
            // xml:space="preserve".
            if body.iter().all(|instr| matches!(instr,Instruction::LiteralText(t) if t.trim().is_empty())){
                body.clear();
            } else {
                return Err(Error::new(
                    ErrorCode::Xtse0010,
                    "parameters must precede the body",
                ));
            }
            let pst = update_state(child, view, state, true)?;
            let psc = build_static_context(child, view, &pst);
            let mut p = compile_param(child, view, &pst, &psc)?;
            let required = doc
                .attribute(child, "required")
                .map(|v| parse_xsl_bool(&v, "required"))
                .transpose()?
                .unwrap_or(true);
            if required {
                if p.default.is_some() {
                    return Err(Error::new(
                        ErrorCode::Xtse0760,
                        "required argument has a default",
                    ));
                }
                if params
                    .last()
                    .is_some_and(|last: &ParamDecl| last.default.is_some())
                {
                    return Err(Error::new(
                        ErrorCode::Xtse0761,
                        "required argument follows an optional argument",
                    ));
                }
            } else if p.default.is_none() {
                p.default = Some(VarValue::Sequence(Vec::new(), None));
            }
            params.push(p);
            continue;
        }
        if let Some(instr) = compile_node(child, view, state)? {
            body.push(instr);
        }
    }
    if has_duplicate(params.iter().map(|p| &p.name)) {
        return Err(Error::new(
            ErrorCode::Xtse0580,
            "duplicate parameter name",
        ));
    }
    Ok(FunctionDecl {
        result_type: declared_type(doc, el)?,
        exposed: matches!(
            doc.attribute(el, "visibility").as_deref(),
            Some("public" | "final")
        ),
        name,
        precedence,
        order,
        params,
        body,
        static_ctx: sc.clone(),
    })
}

fn parse_space_name_test(tok: &str) -> Result<NameTest> {
    if tok == "*" {
        return Ok(NameTest::Wildcard);
    }
    if let Some(prefix) = tok.strip_suffix(":*") {
        return Ok(NameTest::PrefixWildcard(prefix.into()));
    }
    if let Some(local) = tok.strip_prefix("*:") {
        return Ok(NameTest::LocalWildcard(local.into()));
    }
    let braced = tok.strip_prefix("Q{").and_then(|r| r.split_once('}'));
    if let Some((uri, local)) = braced {
        if local == "*" {
            return Ok(NameTest::UriWildcard(uri.into()));
        }
        return Ok(NameTest::Name(QNameRef::Braced {
            uri: uri.into(),
            local: local.into(),
        }));
    }
    if let Some((prefix, local)) = tok.split_once(':') {
        Ok(NameTest::Name(QNameRef::Prefixed {
            prefix: Some(prefix.into()),
            local: local.into(),
        }))
    } else {
        Ok(NameTest::Name(QNameRef::Prefixed {
            prefix: None,
            local: tok.into(),
        }))
    }
}
