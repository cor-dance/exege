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
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use exi::OwnedName;
use exi::dom::{Document, NodeId};

use crate::xdm::{TreeView, XdmNodeKind};
pub(super) use crate::xpath::eval::ncname;
use crate::xpath::eval::{BareFunctions, NamedType};
use crate::xpath::{
    BinaryOp, DecimalFormat, DynamicContext, Expr, HostFunctions, NameTest,
    QNameRef, SequenceType, StaticContext, parse, parse_nested,
    parser::{MAX_NESTING, parse_xslt},
};
use crate::xslt::avt::ValueTemplate;
use crate::xslt::package::{
    Component, Kind, Links, NameToken, Rule, Symbol, Version, Visibility,
    in_range,
};
use crate::xslt::pattern::Pattern;
use crate::xslt::refs::{self, Reference};
use crate::xslt::sort::OrderSpec;
use crate::{Error, ErrorCode, Result};

/// The XSLT namespace URI.
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xslt::{Stylesheet, XSL_NS};
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let xml = format!(
///     r#"<t:transform version="4.0" xmlns:t="{XSL_NS}">
///          <t:template match="/"><ok/></t:template>
///        </t:transform>"#
/// );
/// let doc = Document::parse_xml(&strings, xml.as_bytes())?;
/// assert_eq!(Stylesheet::compile(&doc)?.template_count(), 1);
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
pub const XSL_NS: &str = "http://www.w3.org/1999/XSL/Transform";

/// A template mode selector (`#default`, named QName, `#all`, or
/// `#current`).
///
/// ```
/// use exege::xslt::{ModeName, TransformOptions};
/// use exi::OwnedName;
/// assert_eq!(ModeName::default(), ModeName::Default);
/// let toc = ModeName::Named(OwnedName::new("", "toc"));
/// assert_ne!(toc, ModeName::Default);
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ModeName {
    #[default]
    Default,
    Named(OwnedName),
    All,
    Current,
    /// A mode of a used package. `None` is its unnamed mode.
    In(usize, Option<OwnedName>),
    /// Every mode of a used package.
    AllIn(usize),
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
            (ModeName::All, ModeName::In(..)) => false,
            (ModeName::All, _) | (_, ModeName::All) => true,
            (ModeName::AllIn(a), ModeName::In(b, _)) => a == b,
            (ModeName::In(a, m), ModeName::In(b, n)) => {
                a == b
                    && m.as_ref().map(OwnedName::as_name)
                        == n.as_ref().map(OwnedName::as_name)
            }
            (ModeName::Default, ModeName::Default) => true,
            (ModeName::Named(a), ModeName::Named(b)) => {
                a.as_name().is(b.as_name().uri(), b.as_name().local_name())
            }
            _ => false,
        }
    }
}

/// A compiled `<xsl:sort>` key.
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xslt::Stylesheet;
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
///   <xsl:template match="/r"><o><xsl:for-each select="n">
///     <xsl:sort select="." data-type="number" order="descending"/>
///     <xsl:value-of select="." separator=""/><xsl:text>;</xsl:text>
///   </xsl:for-each></o></xsl:template>
/// </xsl:stylesheet>"#;
/// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
/// let src = Document::parse_xml(&strings, b"<r><n>9</n><n>10</n><n>1</n></r>")?;
/// assert_eq!(sheet.transform(&src)?.to_xml()?, "<o>10;9;1;</o>");
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
#[derive(Clone, Debug)]
pub struct SortKey {
    pub value: Vec<Instruction>,
    pub(crate) order: OrderSpec,
    pub static_ctx: StaticContext,
}

/// A compiled `<xsl:accumulator>`.
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xslt::Stylesheet;
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
///   <xsl:mode use-accumulators="depth"/>
///   <xsl:accumulator name="depth" initial-value="0">
///     <xsl:accumulator-rule match="s" select="$value + 1"/>
///     <xsl:accumulator-rule match="s" phase="end" select="$value - 1"/>
///   </xsl:accumulator>
///   <xsl:template match="/"><o><xsl:value-of
///     select="//s ! accumulator-before('depth')"/></o></xsl:template>
/// </xsl:stylesheet>"#;
/// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
/// let src = Document::parse_xml(&strings, b"<s><s/><s><s/></s></s>")?;
/// assert_eq!(sheet.transform(&src)?.to_xml()?, "<o>1 2 2 3</o>");
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
#[derive(Clone, Debug)]
pub struct Accumulator {
    pub name: OwnedName,
    pub(crate) id: usize,
    pub(crate) precedence: usize,
    pub declared_type: Option<SequenceType>,
    pub initial: Expr,
    pub rules: Vec<AccumulatorRule>,
    pub static_ctx: StaticContext,
}

/// A compiled `<xsl:accumulator-rule>`.
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xslt::Stylesheet;
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
///   <xsl:mode use-accumulators="words"/>
///   <xsl:accumulator name="words" initial-value="0">
///     <xsl:accumulator-rule match="w" phase="end" select="$value + 1"/>
///   </xsl:accumulator>
///   <xsl:template match="/"><o><xsl:value-of select="
///     (//w)[1] ! (accumulator-before('words'), accumulator-after('words'))"
///     /></o></xsl:template>
/// </xsl:stylesheet>"#;
/// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
/// let src = Document::parse_xml(&strings, b"<r><w/><w/></r>")?;
/// assert_eq!(sheet.transform(&src)?.to_xml()?, "<o>0 1</o>");
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
#[derive(Clone, Debug)]
pub struct AccumulatorRule {
    pub pattern: Pattern,
    /// Fires when the node is left (`phase="end"`), not entered.
    pub end: bool,
    pub value: Vec<Instruction>,
    pub static_ctx: StaticContext,
}

/// A compiled `<xsl:merge-source>`.
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xslt::Stylesheet;
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform" xmlns:xs="http://www.w3.org/2001/XMLSchema" exclude-result-prefixes="xs">
///   <xsl:template match="/r"><o><xsl:merge>
///     <xsl:merge-source name="a" select="a/n">
///       <xsl:merge-key select="xs:integer(.)"/>
///     </xsl:merge-source>
///     <xsl:merge-source name="b" select="b/n" sort-before-merge="yes">
///       <xsl:merge-key select="xs:integer(.)"/>
///     </xsl:merge-source>
///     <xsl:merge-action><k n="{count(current-merge-group('b'))}"/></xsl:merge-action>
///   </xsl:merge></o></xsl:template>
/// </xsl:stylesheet>"#;
/// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
/// let src = Document::parse_xml(&strings, b"<r><a><n>1</n><n>2</n></a><b><n>3</n><n>2</n></b></r>")?;
/// assert_eq!(sheet.transform(&src)?.to_xml()?, "<o><k n=\"0\"/><k n=\"1\"/><k n=\"1\"/></o>");
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
#[derive(Clone, Debug)]
pub struct MergeSource {
    pub(crate) accumulators: Option<Vec<OwnedName>>,
    pub(crate) validation: ValidationSpec,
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
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xslt::Stylesheet;
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform" xmlns:xs="http://www.w3.org/2001/XMLSchema" exclude-result-prefixes="xs">
///   <xsl:template match="/r"><o><xsl:merge>
///     <xsl:merge-source name="a" select="a/n">
///       <xsl:merge-key select="xs:integer(.)" order="descending"/>
///     </xsl:merge-source>
///     <xsl:merge-source name="b" select="b/n">
///       <xsl:merge-key select="xs:integer(.)" order="descending"/>
///     </xsl:merge-source>
///     <xsl:merge-action><k n="{current-merge-key()}"/></xsl:merge-action>
///   </xsl:merge></o></xsl:template>
/// </xsl:stylesheet>"#;
/// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
/// let src = Document::parse_xml(&strings, b"<r><a><n>10</n><n>2</n></a><b><n>9</n></b></r>")?;
/// assert_eq!(sheet.transform(&src)?.to_xml()?, "<o><k n=\"10\"/><k n=\"9\"/><k n=\"2\"/></o>");
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
#[derive(Clone, Debug)]
pub struct MergeKey {
    pub value: Vec<Instruction>,
    pub(crate) order: OrderSpec,
}

/// A variable or parameter initializer. Without `as`, content makes one
/// document node; with it, a sequence.
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xslt::Stylesheet;
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
///   <xsl:template match="/">
///     <xsl:variable name="tree"><n>1</n><n>2</n></xsl:variable>
///     <xsl:variable name="items" as="element()*"><n>1</n><n>2</n></xsl:variable>
///     <o><xsl:value-of select="count($tree), count($items)"/></o>
///   </xsl:template>
/// </xsl:stylesheet>"#;
/// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
/// let src = Document::parse_xml(&strings, b"<r/>")?;
/// assert_eq!(sheet.transform(&src)?.to_xml()?, "<o>1 2</o>");
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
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
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xslt::Stylesheet;
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
///   <xsl:template match="/r"><o><xsl:apply-templates>
///     <xsl:with-param name="t" select="'seen'" tunnel="yes"/>
///   </xsl:apply-templates></o></xsl:template>
///   <xsl:template match="a"><xsl:apply-templates/></xsl:template>
///   <xsl:template match="b">
///     <xsl:param name="t" tunnel="yes"/>
///     <xsl:param name="n" select="1"/>
///     <xsl:value-of select="$t, $n"/>
///   </xsl:template>
/// </xsl:stylesheet>"#;
/// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
/// let src = Document::parse_xml(&strings, b"<r><a><b/></a></r>")?;
/// assert_eq!(sheet.transform(&src)?.to_xml()?, "<o>seen 1</o>");
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
#[derive(Clone, Debug)]
pub struct ParamDecl {
    pub declared_type: Option<SequenceType>,
    pub name: OwnedName,
    pub default: Option<VarValue>,
    /// Whether `required="yes"` is written.
    pub(crate) explicit: bool,
    pub tunnel: bool,
    pub static_ctx: StaticContext,
}

/// A compiled `<xsl:catch>` clause inside `<xsl:try>`.
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xslt::Stylesheet;
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform" xmlns:err="http://www.w3.org/2005/xqt-errors" exclude-result-prefixes="err">
///   <xsl:template match="/"><o><xsl:try select="1 div 0">
///     <xsl:catch errors="err:XPTY0004">type</xsl:catch>
///     <xsl:catch errors="*"><xsl:value-of
///       select="local-name-from-QName($err:code)"/></xsl:catch>
///   </xsl:try></o></xsl:template>
/// </xsl:stylesheet>"#;
/// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
/// let src = Document::parse_xml(&strings, b"<r/>")?;
/// assert_eq!(sheet.transform(&src)?.to_xml()?, "<o>FOAR0001</o>");
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
#[derive(Clone, Debug)]
pub struct CatchClause {
    pub(crate) errors: Vec<NameToken>,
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
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xslt::Stylesheet;
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
///   <xsl:key name="by-id" match="p" use="@id"/>
///   <xsl:template match="/"><o><xsl:value-of
///     select="key('by-id', 'b')"/></o></xsl:template>
/// </xsl:stylesheet>"#;
/// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
/// let src = Document::parse_xml(&strings, b"<r><p id='a'>A</p><p id='b'>B</p></r>")?;
/// assert_eq!(sheet.transform(&src)?.to_xml()?, "<o>B</o>");
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
#[derive(Clone, Debug)]
pub struct KeyDecl {
    pub name: OwnedName,
    pub match_pattern: Pattern,
    pub use_expr: VarValue,
    pub(crate) composite: bool,
    pub(crate) collation: Box<str>,
    pub static_ctx: StaticContext,
}

/// A compiled `<xsl:function>` declaration.
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xslt::Stylesheet;
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform" xmlns:xs="http://www.w3.org/2001/XMLSchema" exclude-result-prefixes="xs f" xmlns:f="urn:f">
///   <xsl:function name="f:add" as="xs:integer">
///     <xsl:param name="a" as="xs:integer"/>
///     <xsl:param name="b" as="xs:integer" required="no" select="1"/>
///     <xsl:sequence select="$a + $b"/>
///   </xsl:function>
///   <xsl:template match="/"><o><xsl:value-of
///     select="f:add(1), f:add(1, 5)"/></o></xsl:template>
/// </xsl:stylesheet>"#;
/// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
/// let src = Document::parse_xml(&strings, b"<r/>")?;
/// assert_eq!(sheet.transform(&src)?.to_xml()?, "<o>2 6</o>");
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
#[derive(Clone, Debug)]
pub struct FunctionDecl {
    pub(crate) cache: bool,
    pub(crate) visibility: Option<Visibility>,
    pub result_type: Option<SequenceType>,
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
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xslt::Stylesheet;
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
///   <xsl:template match="/r"><o>
///     <xsl:for-each-group select="n" group-by=". mod 2">
///       <by><xsl:value-of select="current-group()"/></by>
///     </xsl:for-each-group>
///     <xsl:for-each-group select="n" split-when="$next != $group[last()] + 1">
///       <run><xsl:value-of select="current-group()"/></run>
///     </xsl:for-each-group>
///   </o></xsl:template>
/// </xsl:stylesheet>"#;
/// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
/// let src = Document::parse_xml(&strings, b"<r><n>1</n><n>2</n><n>5</n></r>")?;
/// assert_eq!(sheet.transform(&src)?.to_xml()?, "<o><by>1 5</by><by>2</by><run>1 2</run><run>5</run></o>");
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
#[derive(Clone, Debug)]
pub enum GroupSpec {
    GroupBy(Expr),
    GroupAdjacent(Expr),
    GroupStartingWith(Pattern),
    GroupEndingWith(Pattern),
    /// `split-when`, with `$group` and `$next`.
    SplitWhen(Expr),
}

/// Counting level for `<xsl:number>`.
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xslt::Stylesheet;
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
///   <xsl:template match="/"><o><xsl:apply-templates select="//p"/></o></xsl:template>
///   <xsl:template match="p">
///     <p><xsl:number/>, <xsl:number level="any"/>, <xsl:number
///       level="multiple" count="s|p" format="1.1"/></p>
///   </xsl:template>
/// </xsl:stylesheet>"#;
/// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
/// let src = Document::parse_xml(&strings, b"<r><s><p/></s><s><p/><p/></s></r>")?;
/// assert_eq!(sheet.transform(&src)?.to_xml()?, "<o><p>1, 1, 1.1</p><p>1, 2, 2.1</p><p>2, 3, 2.2</p></o>");
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum NumberLevel {
    Single,
    Multiple,
    Any,
}

/// A compiled `<xsl:template>`.
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xslt::Stylesheet;
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
///   <xsl:template match="*"><any/></xsl:template>
///   <xsl:template match="b" priority="2"><b><xsl:next-match/></b></xsl:template>
///   <xsl:template match="/r" priority="1"><o><xsl:apply-templates/></o></xsl:template>
/// </xsl:stylesheet>"#;
/// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
/// let src = Document::parse_xml(&strings, b"<r><a/><b/></r>")?;
/// assert_eq!(sheet.transform(&src)?.to_xml()?, "<o><any/><b><any/></b></o>");
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
#[derive(Clone, Debug)]
pub struct Template {
    pub(crate) visibility: Option<Visibility>,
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

#[derive(Clone, Debug, Default)]
pub(super) struct TemplateIndex {
    // Local name, namespace URI, then stylesheet order.
    named: BTreeMap<Box<str>, BTreeMap<Box<str>, Vec<usize>>>,
    general: Vec<usize>,
}

impl TemplateIndex {
    fn build(templates: &[Template]) -> Self {
        let mut index = Self::default();
        for (i, template) in templates.iter().enumerate() {
            let Some(pattern) = &template.match_pattern else { continue };
            if let Some(name) = pattern.target_name(&template.static_ctx) {
                let name = name.as_name();
                index
                    .named
                    .entry(name.local_name().into())
                    .or_default()
                    .entry(name.uri().into())
                    .or_default()
                    .push(i);
            } else {
                index.general.push(i);
            }
        }
        index
    }

    // Preserve the original order for ties, predicate errors and
    // next-match. No allocation per dispatched item.
    pub(super) fn candidates(
        &self,
        name: Option<exi::Name<'_>>,
    ) -> impl Iterator<Item = usize> + '_ {
        let mut specific = name
            .and_then(|n| self.named.get(n.local_name())?.get(n.uri()))
            .into_iter()
            .flatten()
            .copied()
            .peekable();
        let mut general = self.general.iter().copied().peekable();
        core::iter::from_fn(move || match (specific.peek(), general.peek()) {
            (Some(a), Some(b)) if a < b => specific.next(),
            (_, Some(_)) => general.next(),
            _ => specific.next(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextMode {
    Cdata,
    Unescaped,
}

/// An output definition: the `<xsl:output>` declarations with one name,
/// merged (XSLT 4.0 §26.2).
///
/// ```
/// use exege::xslt::OutputProperties;
/// let props = OutputProperties::default();
/// assert_eq!(props.method(), "xml");
/// assert!(!props.indent());
/// assert!(!props.omit_xml_declaration());
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OutputProperties {
    /// Parameters with simple values, by attribute name.
    pub(crate) values: BTreeMap<Box<str>, Box<str>>,
    pub(crate) implicit_1_0: bool,
    pub(crate) text_doc: Option<crate::xdm::DocId>,
    pub(crate) text_modes: BTreeMap<NodeId, TextMode>,
    pub(crate) cdata: Vec<OwnedName>,
    pub(crate) suppress: Vec<OwnedName>,
    pub(crate) use_maps: Vec<OwnedName>,
    pub(crate) replacements: BTreeMap<char, String>,
}

impl OutputProperties {
    /// Returns the output method (default `"xml"`).
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::Stylesheet;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    ///   <xsl:output method="json"/>
    /// </xsl:stylesheet>"#;
    /// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
    /// let out = sheet.output_properties();
    /// assert_eq!(out.method(), "json");
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn method(&self) -> &str {
        self.get("method").unwrap_or("xml")
    }

    /// Returns whether indentation was requested (`indent="yes"`).
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::Stylesheet;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    ///   <xsl:output indent="yes"/>
    /// </xsl:stylesheet>"#;
    /// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
    /// let out = sheet.output_properties();
    /// assert!(out.indent());
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn indent(&self) -> bool {
        self.flag("indent").unwrap_or(false)
    }

    /// Returns whether `omit-xml-declaration="yes"` was requested.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::Stylesheet;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    ///   <xsl:output omit-xml-declaration="yes"/>
    /// </xsl:stylesheet>"#;
    /// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
    /// let out = sheet.output_properties();
    /// assert!(out.omit_xml_declaration());
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn omit_xml_declaration(&self) -> bool {
        self.flag("omit-xml-declaration").unwrap_or(false)
    }

    /// Returns the declared value of a serialization parameter.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::Stylesheet;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    ///   <xsl:output encoding="UTF-8"/>
    /// </xsl:stylesheet>"#;
    /// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
    /// let out = sheet.output_properties();
    /// assert_eq!(out.get("encoding"), Some("UTF-8"));
    /// assert_eq!(out.get("media-type"), None);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn get(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(|v| v.as_ref())
    }

    /// Whether the result is a tree. The `json`, `csv` and `adaptive`
    /// methods serialize the sequence itself (XSLT 4.0 §26.2).
    pub(crate) fn build_tree(&self) -> bool {
        self.flag("build-tree")
            .unwrap_or(!matches!(self.method(), "json" | "adaptive" | "csv"))
    }

    fn flag(&self, name: &str) -> Option<bool> {
        self.get(name).and_then(|v| parse_xsl_bool(v, name).ok())
    }

    /// Sets one parameter after checking its value.
    pub(crate) fn set(&mut self, name: &str, raw: &str) -> Result<()> {
        let value = output_value(name, raw)?;
        match value {
            Some(v) => self.values.insert(name.into(), v),
            None => self.values.remove(name),
        };
        Ok(())
    }
}

/// Serialization parameters `xsl:output` and `xsl:result-document`
/// take with simple values.
pub(crate) const OUTPUT_VALUES: &[&str] = &[
    "allow-duplicate-names",
    "build-tree",
    "byte-order-mark",
    "canonical",
    "csv-header",
    "csv-quote-character",
    "csv-separator",
    "indent-unit",
    "line-ending",
    "doctype-public",
    "doctype-system",
    "encoding",
    "escape-solidus",
    "escape-uri-attributes",
    "html-version",
    "include-content-type",
    "indent",
    "item-separator",
    "json-lines",
    "json-node-output-method",
    "media-type",
    "method",
    "normalization-form",
    "omit-xml-declaration",
    "standalone",
    "undeclare-prefixes",
];

/// Checks a parameter's value. An absent value, such as an empty
/// `doctype-system`, is `None`.
fn output_value(name: &str, raw: &str) -> Result<Option<Box<str>>> {
    let trimmed = raw.trim_matches([' ', '\t', '\r', '\n']);
    let invalid = |code| {
        Err(Error::new(code, format!("invalid value {raw:?} for '{name}'")))
    };
    let flag = |b: bool| Ok(Some(if b { "yes".into() } else { "no".into() }));
    match name {
        "allow-duplicate-names"
        | "build-tree"
        | "byte-order-mark"
        | "canonical"
        | "csv-header"
        | "escape-solidus"
        | "escape-uri-attributes"
        | "include-content-type"
        | "indent"
        | "json-lines"
        | "omit-xml-declaration"
        | "undeclare-prefixes" => flag(parse_xsl_bool(raw, name)?),
        "standalone" if trimmed == "omit" => Ok(Some("omit".into())),
        "standalone" => flag(parse_xsl_bool(raw, name)?),
        "method" | "json-node-output-method" => {
            let known = matches!(
                trimmed,
                "xml"
                    | "html"
                    | "xhtml"
                    | "text"
                    | "json"
                    | "adaptive"
                    | "csv"
            );
            // A prefixed method is the implementation's own.
            let extension = trimmed.starts_with("Q{")
                || trimmed
                    .split_once(':')
                    .is_some_and(|(p, l)| ncname(p) && ncname(l));
            if known
                && (name == "method" || !matches!(trimmed, "adaptive" | "csv"))
                || extension
            {
                Ok(Some(trimmed.into()))
            } else {
                invalid(ErrorCode::Xtse1570)
            }
        }
        "html-version" => {
            if trimmed.parse::<f64>().is_ok_and(f64::is_finite) {
                Ok(Some(trimmed.into()))
            } else {
                invalid(ErrorCode::Xtse0020)
            }
        }
        "item-separator" if raw == "#absent" => Ok(None),
        "item-separator"
        | "csv-separator"
        | "csv-quote-character"
        | "indent-unit"
        | "line-ending" => Ok(Some(raw.into())),
        "doctype-public" | "doctype-system" if raw.is_empty() => Ok(None),
        "doctype-public" | "doctype-system" => Ok(Some(raw.into())),
        _ => Ok(Some(trimmed.into())),
    }
}

/// Copies a stylesheet module, so that static evaluation can change it.
/// `root` selects a simplified or embedded stylesheet element.
///
/// A simplified stylesheet gets the `version` and `expand-text` that
/// the draft gives it (XSLT 4.0 §3.7). Only the `principal` module may
/// go without a version: another document that `xsl:include` finds is
/// more likely to be a mistake.
fn module_copy<'g>(
    doc: &Document<'g>,
    root: Option<NodeId>,
    principal: bool,
) -> Result<Document<'g>> {
    let mut copy = Document::new(doc.strings());
    let view = TreeView::new(doc);
    let url = root
        .and_then(|r| crate::xpath::eval::base_uri(&view, r))
        .or_else(|| doc.url().map(String::from));
    if let Some(url) = url {
        copy.set_url(&url);
    }
    if let Some(id) = root.or_else(|| doc.root()) {
        let el = copy.import(doc, id, true)?;
        copy.set_root(el)?;
        for ns in view.namespace_nodes(id) {
            if ns.prefix() != Some("xml")
                && copy.search_ns(el, ns.prefix()) != Some(ns.uri())
            {
                copy.declare_ns(el, ns.prefix(), ns.uri())?;
            }
        }
        if let Some(xsl) = simplified(el, &TreeView::new(&copy)) {
            let uri = if xsl { "" } else { XSL_NS };
            let mut version = copy.attribute(el, (uri, "version"));
            if version.is_none() && principal {
                copy.set_attribute(el, (uri, "version"), "4.0")?;
                version = Some("4.0".into());
            }
            let expand = version
                .and_then(|v| v.trim().parse::<f64>().ok())
                .is_some_and(|v| v > 3.0);
            if expand && copy.attribute(el, (uri, "expand-text")).is_none() {
                copy.set_attribute(el, (uri, "expand-text"), "yes")?;
            }
        }
    }
    Ok(copy)
}

/// Whether `el` is the one instruction or literal result element of a
/// simplified stylesheet, and if so whether it is an instruction.
fn simplified(el: NodeId, view: &TreeView<'_, '_>) -> Option<bool> {
    let name = view.node_name(el)?;
    if name.uri() != XSL_NS {
        return Some(false);
    }
    XSLT_INSTRUCTIONS.contains(&name.local_name()).then_some(true)
}

fn same_static(a: &crate::xdm::Sequence, b: &crate::xdm::Sequence) -> bool {
    a.len() == b.len()
        && a.iter().zip(b.iter()).all(|(x, y)| match (x, y) {
            (crate::xdm::Item::Atomic(x), crate::xdm::Item::Atomic(y)) => {
                crate::xpath::eval::equal_values(x, y)
            }
            _ => true,
        })
}

/// Resolves the shadow attributes and `use-when` of one element.
/// Returns whether the element stays.
fn prepare_element(
    doc: &mut Document<'_>,
    el: NodeId,
    state: &CompileState,
) -> Result<bool> {
    let is_xsl = doc.name(el).is_some_and(|q| q.uri() == XSL_NS);
    let mut shadows = Vec::new();
    if is_xsl {
        let view = TreeView::new(doc);
        for a in view.attributes(el) {
            let Some(name) = view.node_name(a) else { continue };
            if let Some(local) = name
                .local_name()
                .strip_prefix('_')
                .filter(|_| name.uri().is_empty())
            {
                let sc = use_when_context(el, &view, state);
                let mut ctx = DynamicContext::new(
                    crate::xdm::DocSet::new().with_strings(doc.strings()),
                )
                .with_static(sc);
                ctx.transform_depth = crate::xpath::eval::transform::MAX_DEPTH;
                for (name, value) in state.statics.iter() {
                    ctx.bind_var(name.clone(), value.clone());
                }
                let value = ValueTemplate::parse_nested(
                    &view.string_value(a),
                    state.max_nesting,
                )?
                .evaluate_with_host(&ctx, &StaticHost)?;
                shadows.push((local.to_string(), value));
            }
        }
    }
    for (local, value) in shadows {
        doc.remove_attribute(el, format!("_{local}").as_str());
        doc.set_attribute(el, local.as_str(), &value)?;
    }
    let keep = use_when(el, &TreeView::new(doc), state)?;
    if keep {
        if is_xsl {
            doc.remove_attribute(el, "use-when");
        } else {
            doc.remove_attribute(el, (XSL_NS, "use-when"));
        }
    }
    Ok(keep)
}

fn prepare_tree(
    doc: &mut Document<'_>,
    el: NodeId,
    state: &CompileState,
    depth: usize,
) -> Result<bool> {
    if depth > 1024 {
        return Err(Error::new(
            ErrorCode::LimitExceeded,
            "stylesheet nesting limit",
        ));
    }
    if !prepare_element(doc, el, state)? {
        return Ok(false);
    }
    let mut next = doc.first_child(el);
    while let Some(child) = next {
        next = doc.next_sibling(child);
        if doc.kind(child) == exi::dom::NodeKind::Element
            && !prepare_tree(doc, child, state, depth + 1)?
        {
            doc.remove(child);
        }
    }
    Ok(true)
}

/// One `xsl:output` before merging.
struct OutputDecl {
    name: Option<OwnedName>,
    precedence: usize,
    values: Vec<(Box<str>, Option<Box<str>>)>,
    cdata: Vec<OwnedName>,
    suppress: Vec<OwnedName>,
    use_maps: Vec<OwnedName>,
    replacements: BTreeMap<char, String>,
}

/// Merges declarations by name. For one parameter the highest import
/// precedence wins, and two values with that precedence conflict.
fn merge_outputs(
    mut decls: Vec<OutputDecl>,
) -> Result<Vec<(Option<OwnedName>, OutputProperties)>> {
    decls.sort_by_key(|d| d.precedence);
    let mut out: Vec<(Option<OwnedName>, OutputProperties)> =
        vec![(None, OutputProperties::default())];
    type Setting =
        (Option<OwnedName>, Box<str>, usize, Option<Box<str>>, bool);
    let mut settings: Vec<Setting> = Vec::new();
    for d in decls {
        let i = match out.iter().position(|(n, _)| *n == d.name) {
            Some(i) => i,
            None => {
                out.push((d.name.clone(), OutputProperties::default()));
                out.len() - 1
            }
        };
        let props = &mut out[i].1;
        for (k, v) in d.values {
            match &v {
                Some(v) => props.values.insert(k.clone(), v.clone()),
                None => props.values.remove(&k),
            };
            match settings.iter_mut().find(|s| s.0 == d.name && s.1 == k) {
                Some(s) => {
                    s.4 = s.2 == d.precedence && (s.4 || s.3 != v);
                    (s.2, s.3) = (d.precedence, v);
                }
                None => {
                    settings.push((d.name.clone(), k, d.precedence, v, false))
                }
            }
        }
        props.cdata.extend(d.cdata);
        props.suppress.extend(d.suppress);
        props.use_maps.extend(d.use_maps);
        props.replacements.extend(d.replacements);
    }
    if let Some(s) = settings.iter().find(|s| s.4) {
        return Err(Error::new(
            ErrorCode::Xtse1560,
            format!("conflicting values for output parameter {}", s.1),
        ));
    }
    Ok(out)
}

/// A compiled `<xsl:attribute-set>` declaration.
#[derive(Clone, Debug)]
pub(crate) struct AttributeSetDecl {
    streamable: bool,
    pub visibility: Option<Visibility>,
    pub name: OwnedName,
    pub use_attribute_sets: Vec<OwnedName>,
    pub attrs: Vec<Instruction>,
    pub precedence: usize,
    pub order: usize,
    pub static_ctx: StaticContext,
}

/// The attributes and parameters of `xsl:evaluate` (XSLT 4.0 §10.5).
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xslt::Stylesheet;
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
///   <xsl:template match="/r"><o><xsl:evaluate xpath="@test" context-item=".">
///     <xsl:with-param name="max" select="3"/>
///   </xsl:evaluate></o></xsl:template>
/// </xsl:stylesheet>"#;
/// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
/// let src = Document::parse_xml(&strings, b"<r test='count(n) le $max'><n/><n/></r>")?;
/// assert_eq!(sheet.transform(&src)?.to_xml()?, "<o>true</o>");
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
#[derive(Clone, Debug)]
pub struct EvaluateSpec {
    pub target: Expr,
    pub ty: Option<SequenceType>,
    pub base_uri: Option<ValueTemplate>,
    pub with_params: Option<Expr>,
    pub context_item: Option<Expr>,
    pub namespaces: Option<Expr>,
    pub trusted: Option<ValueTemplate>,
    pub schema_aware: Option<ValueTemplate>,
    pub params: Vec<ParamDecl>,
    pub static_ctx: StaticContext,
}

/// A single compiled XSLT instruction.
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xslt::Stylesheet;
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
///   <xsl:template match="/r"><o>
///     <xsl:choose>
///       <xsl:when test="n > 5"><big/></xsl:when>
///       <xsl:otherwise><small/></xsl:otherwise>
///     </xsl:choose>
///     <xsl:iterate select="1 to 9">
///       <i><xsl:value-of select="."/></i>
///       <xsl:if test=". eq 3"><xsl:break/></xsl:if>
///     </xsl:iterate>
///   </o></xsl:template>
/// </xsl:stylesheet>"#;
/// let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
/// let src = Document::parse_xml(&strings, b"<r><n>2</n></r>")?;
/// assert_eq!(sheet.transform(&src)?.to_xml()?, "<o><small/><i>1</i><i>2</i><i>3</i></o>");
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
/// How constructed or read nodes are validated against a schema.
///
/// ```
/// use exege::xslt::Validation;
/// assert_ne!(Validation::Strict, Validation::Strip);
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Validation {
    Strict,
    Lax,
    Preserve,
    Strip,
}

/// Optional `validation` / `type` specification on a constructing
/// instruction.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ValidationSpec {
    pub validation: Option<Validation>,
    pub type_name: Option<OwnedName>,
}

#[derive(Clone, Debug)]
pub enum Instruction {
    LiteralElement {
        name: OwnedName,
        attrs: Vec<(OwnedName, ValueTemplate)>,
        use_attribute_sets: Vec<OwnedName>,
        namespaces: Vec<(Option<Box<str>>, Box<str>)>,
        validation: ValidationSpec,
        body: Vec<Instruction>,
        static_ctx: StaticContext,
    },
    LiteralText(Box<str>),
    TextTemplate {
        template: ValueTemplate,
        static_ctx: StaticContext,
    },
    ValueOf {
        cdata: Option<ValueTemplate>,
        disable_escaping: bool,
        select: Option<Expr>,
        body: Vec<Instruction>,
        separator: Option<ValueTemplate>,
        static_ctx: StaticContext,
    },
    ApplyTemplates {
        select: Option<Expr>,
        mode: ModeName,
        separator: Option<ValueTemplate>,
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
        separator: Option<ValueTemplate>,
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
        select: Option<Expr>,
        use_attribute_sets: Vec<OwnedName>,
        validation: ValidationSpec,
        body: Vec<Instruction>,
        /// Whether an element's namespaces are copied.
        namespaces: bool,
        static_ctx: StaticContext,
    },
    /// Comes first in an element whose children do not inherit its
    /// namespaces.
    NoInherit,
    CopyOf {
        select: Expr,
        namespaces: bool,
        accumulators: bool,
        validation: ValidationSpec,
        static_ctx: StaticContext,
    },
    Element {
        /// The namespace of a name without a prefix (§11.2.2).
        default_ns: Box<str>,
        name: ValueTemplate,
        namespace: Option<ValueTemplate>,
        use_attribute_sets: Vec<OwnedName>,
        validation: ValidationSpec,
        body: Vec<Instruction>,
        static_ctx: StaticContext,
    },
    Attribute {
        separator: Option<ValueTemplate>,
        name: ValueTemplate,
        namespace: Option<ValueTemplate>,
        select: Option<Expr>,
        validation: ValidationSpec,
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
        /// Whether a key of several items is one key.
        composite: bool,
        collation: Option<ValueTemplate>,
        sorts: Vec<SortKey>,
        body: Vec<Instruction>,
        static_ctx: StaticContext,
    },
    Number {
        value: Option<Expr>,
        select: Option<Expr>,
        start_at: Option<ValueTemplate>,
        grouping: Option<(ValueTemplate, ValueTemplate)>,
        lang: Option<ValueTemplate>,
        ordinal: Option<ValueTemplate>,
        count: Option<Pattern>,
        from: Option<Pattern>,
        level: NumberLevel,
        format: ValueTemplate,
        static_ctx: StaticContext,
    },
    /// `implicit` passes on the parameters of the current template
    /// rule too, as from version 4.0 (§6.10).
    ApplyImports {
        with_params: Vec<ParamDecl>,
        implicit: bool,
        static_ctx: StaticContext,
    },
    NextMatch {
        with_params: Vec<ParamDecl>,
        implicit: bool,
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
        error_code: Option<ValueTemplate>,
        static_ctx: StaticContext,
    },
    /// `xsl:assert`: the message when `test` is not true.
    Assert {
        test: Expr,
        message: Box<Instruction>,
        static_ctx: StaticContext,
    },
    /// `xsl:evaluate`: the value of an expression made at run time.
    Evaluate(Box<EvaluateSpec>),
    /// `xsl:record`: a map made an instance of a record type.
    Record {
        ty: SequenceType,
        map: Box<Instruction>,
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
        /// The named output definition to start from.
        format: Option<ValueTemplate>,
        /// Serialization attributes, which override the definition.
        params: Vec<(Box<str>, ValueTemplate)>,
        use_maps: Vec<OwnedName>,
        validation: ValidationSpec,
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
    /// `xsl:array`: each item of the body is a member, or each JNode's
    /// value.
    Array(Vec<Instruction>),
    /// `xsl:array-member`: a JNode that holds one member of any length.
    /// `each` is for an item of `xsl:array/@for-each`, which gives one
    /// member.
    ArrayMember {
        body: Vec<Instruction>,
        each: bool,
    },
    /// `xsl:document`: a new document node.
    Document(Vec<Instruction>, ValidationSpec),
    /// `xsl:source-document`: the body with the document at `href` as
    /// the context item.
    SourceDocument {
        accumulators: Option<Vec<OwnedName>>,
        href: ValueTemplate,
        validation: ValidationSpec,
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
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xslt::{MemoryResolver, ModuleResolver};
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let lib = Document::parse_xml(&strings, b"<lib/>")?;
/// let mut modules = MemoryResolver::new();
/// modules.add("lib.xsl", &lib);
/// // Both spellings name one module.
/// let a = modules.resolve("lib.xsl", Some("main.xsl"))?;
/// let b = modules.resolve("./lib.xsl", Some("main.xsl"))?;
/// assert_eq!(a.uri, b.uri);
/// assert!(core::ptr::eq(a.document, b.document));
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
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
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::{CompileOptions, ModuleResolver, ResolvedModule, Stylesheet};
    /// use exege::{Error, ErrorCode, Result};
    ///
    /// struct One<'g>(Document<'g>);
    /// impl<'g> ModuleResolver<'g> for One<'g> {
    ///     fn resolve<'a>(
    ///         &'a self,
    ///         href: &str,
    ///         _base_uri: Option<&str>,
    ///     ) -> Result<ResolvedModule<'a, 'g>> {
    ///         match href {
    ///             "lib.xsl" => Ok(ResolvedModule { uri: "urn:lib", document: &self.0 }),
    ///             _ => Err(Error::new(ErrorCode::Xtse0165, "not found")),
    ///         }
    ///     }
    /// }
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let lib = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    ///   <xsl:template match="b"/>
    /// </xsl:stylesheet>"#;
    /// let modules = One(Document::parse_xml(&strings, lib)?);
    /// let opts = CompileOptions::new().with_resolver(&modules);
    /// let compile = |href: &str| {
    ///     let xsl = format!(
    ///         r#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    ///              <xsl:import href="{href}"/>
    ///            </xsl:stylesheet>"#
    ///     );
    ///     let doc = Document::parse_xml(&strings, xsl.as_bytes()).unwrap();
    ///     Stylesheet::compile_with(&doc, &opts)
    /// };
    /// assert_eq!(compile("lib.xsl")?.template_count(), 1);
    /// let e = compile("x.xsl").unwrap_err();
    /// assert_eq!(e.code(), ErrorCode::Xtse0165);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    fn resolve<'a>(
        &'a self,
        href: &str,
        base_uri: Option<&str>,
    ) -> Result<ResolvedModule<'a, 'g>>;

    /// The packages called `name`, in any version, for
    /// `xsl:use-package`. By default there are none.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::{CompileOptions, ModuleResolver, ResolvedModule, Stylesheet};
    /// use exege::{Error, ErrorCode, Result};
    ///
    /// struct One<'g>(Document<'g>);
    /// impl<'g> ModuleResolver<'g> for One<'g> {
    ///     fn resolve<'a>(
    ///         &'a self,
    ///         _href: &str,
    ///         _base_uri: Option<&str>,
    ///     ) -> Result<ResolvedModule<'a, 'g>> {
    ///         Err(Error::new(ErrorCode::Xtse0165, "not found"))
    ///     }
    ///     fn packages<'a>(&'a self, name: &str) -> Vec<ResolvedModule<'a, 'g>> {
    ///         let found = (name == "urn:lib")
    ///             .then_some(ResolvedModule { uri: "urn:lib", document: &self.0 });
    ///         found.into_iter().collect()
    ///     }
    /// }
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let lib = br#"<xsl:package name="urn:lib" package-version="1.0" version="4.0"
    ///     xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    ///   <xsl:template name="hi" visibility="public"><hi/></xsl:template>
    /// </xsl:package>"#;
    /// let modules = One(Document::parse_xml(&strings, lib)?);
    /// let opts = CompileOptions::new().with_resolver(&modules);
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    ///   <xsl:use-package name="urn:lib"/>
    ///   <xsl:template match="/"><xsl:call-template name="hi"/></xsl:template>
    /// </xsl:stylesheet>"#;
    /// let xsl = Document::parse_xml(&strings, xsl)?;
    /// let sheet = Stylesheet::compile_with(&xsl, &opts)?;
    /// let src = Document::parse_xml(&strings, b"<r/>")?;
    /// assert_eq!(sheet.transform(&src)?.to_xml()?, "<hi/>");
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    fn packages<'a>(&'a self, _name: &str) -> Vec<ResolvedModule<'a, 'g>> {
        Vec::new()
    }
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
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::ErrorCode;
    /// use exege::xslt::{DocumentResolver, MemoryDocResolver};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let doc = Document::parse_xml(&strings, b"<data/>")?;
    /// let mut docs = MemoryDocResolver::new();
    /// docs.add("data.xml", &doc);
    /// assert_eq!(docs.resolve("data.xml")?.to_xml()?, "<data/>");
    /// let e = docs.resolve("other.xml").err().unwrap();
    /// assert_eq!(e.code(), ErrorCode::Fodc0002);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    fn resolve<'a>(&'a self, uri: &str) -> Result<&'a Document<'g>>;

    /// Returns any preloaded `(uri, doc)` pairs so `fn:doc()` can
    /// register them into the XPath [`DocSet`](crate::xdm::DocSet) up
    /// front for path navigation.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::{DocumentResolver, MemoryDocResolver};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let doc = Document::parse_xml(&strings, b"<data/>")?;
    /// let mut docs = MemoryDocResolver::new();
    /// docs.add("data.xml", &doc);
    /// let uris: Vec<_> = docs.preloaded().into_iter().map(|(u, _)| u).collect();
    /// assert_eq!(uris, ["data.xml"]);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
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

/// Where a schema document is: a URI when `base` is one, so that a
/// resolver knows it again as the base of what the schema includes.
#[cfg(feature = "xml")]
fn schema_uri(href: &str, base: Option<&str>) -> Box<str> {
    crate::xpath::eval::resolve_ref(href, base)
        .or_else(|_| normalize_relative_path(href, base))
        .unwrap_or_else(|_| href.into())
        .into()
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
    max_nesting: usize,
    schemas: Vec<(Box<str>, Vec<u8>)>,
}

impl<'r, 'g> Default for CompileOptions<'r, 'g> {
    fn default() -> Self {
        CompileOptions::new()
    }
}

impl<'r, 'g> CompileOptions<'r, 'g> {
    /// Creates default compile options (no resolver, `max_depth = 32`,
    /// `max_modules = 256`).
    ///
    /// ```
    /// use exege::xslt::CompileOptions;
    /// let opts: CompileOptions<'_, '_> = CompileOptions::new();
    /// assert_eq!(opts.max_depth(), 32);
    /// assert_eq!(opts.max_modules(), 256);
    /// ```
    pub fn new() -> Self {
        CompileOptions {
            root: None,
            static_params: Vec::new(),
            resolver: None,
            base_uri: None,
            max_depth: 32,
            max_modules: 256,
            max_nesting: MAX_NESTING,
            schemas: Vec::new(),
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

    /// Selects an embedded stylesheet element in the document passed
    /// to [`Stylesheet::compile_with`].
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::{CompileOptions, Stylesheet};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xml = br#"<doc xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    ///   <xsl:stylesheet version="4.0"/>
    /// </doc>"#;
    /// let doc = Document::parse_xml(&strings, xml)?;
    /// let root = doc.first_element_child(doc.root().unwrap()).unwrap();
    /// let opts = CompileOptions::new().with_stylesheet_root(root);
    /// Stylesheet::compile_with(&doc, &opts)?;
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn with_stylesheet_root(mut self, root: NodeId) -> Self {
        self.root = Some(root);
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

    /// Supplies the value of a static `xsl:param` (XSLT 4.0 §9.7).
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{Atomic, Sequence};
    /// use exege::xslt::{CompileOptions, Stylesheet};
    /// use exi::OwnedName;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    ///   <xsl:param name="debug" static="yes" select="false()"/>
    ///   <xsl:template match="/"><o><debug xsl:use-when="$debug"/></o></xsl:template>
    /// </xsl:stylesheet>"#;
    /// let xsl = Document::parse_xml(&strings, xsl)?;
    /// let debug = Sequence::from(Atomic::boolean(true));
    /// let opts = CompileOptions::new()
    ///     .with_static_param(OwnedName::new("", "debug"), debug);
    /// let src = Document::parse_xml(&strings, b"<r/>")?;
    /// let out = Stylesheet::compile_with(&xsl, &opts)?.transform(&src)?;
    /// assert_eq!(out.to_xml()?, "<o><debug/></o>");
    /// let out = Stylesheet::compile(&xsl)?.transform(&src)?;
    /// assert_eq!(out.to_xml()?, "<o/>");
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn with_static_param(
        mut self,
        name: OwnedName,
        value: crate::xdm::Sequence,
    ) -> Self {
        self.static_params.push((name, value));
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

    /// Sets how deep an expression in the stylesheet may nest. The
    /// default is 100 levels. See [`parse_nested`] before raising it.
    ///
    /// ```
    /// use exege::xslt::CompileOptions;
    /// let _opts = CompileOptions::new().with_max_nesting(200);
    /// ```
    ///
    /// [`parse_nested`]: crate::xpath::parse_nested
    pub fn with_max_nesting(mut self, max: usize) -> Self {
        self.max_nesting = max;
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

    /// Registers an XSD schema document (by URI or location) for
    /// `xsl:import-schema` and `xs:include`/`xs:import`.
    ///
    /// ```
    /// use exege::xslt::CompileOptions;
    /// let opts: CompileOptions<'_, '_> = CompileOptions::new()
    ///     .with_schema("types.xsd", b"<xs:schema xmlns:xs='http://www.w3.org/2001/XMLSchema'/>");
    /// assert!(opts.base_uri().is_none());
    /// ```
    pub fn with_schema(
        mut self,
        uri: impl Into<Box<str>>,
        xsd: impl Into<Vec<u8>>,
    ) -> Self {
        self.schemas.push((uri.into(), xsd.into()));
        self
    }

    /// Returns the maximum total number of modules loaded.
    ///
    /// ```
    /// use exege::xslt::CompileOptions;
    /// let opts: CompileOptions<'_, '_> = CompileOptions::new();
    /// assert_eq!(opts.max_modules(), 256);
    /// ```
    pub fn max_modules(&self) -> usize {
        self.max_modules
    }
}

/// A compiled global `xsl:variable` or `xsl:param`.
#[derive(Clone, Debug)]
pub(crate) struct GlobalDecl {
    pub visibility: Option<Visibility>,
    pub declared_type: Option<SequenceType>,
    pub name: OwnedName,
    pub default: Option<VarValue>,
    /// The value of a static variable or parameter.
    pub value: Option<crate::xdm::Sequence>,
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
#[derive(Clone)]
pub struct Stylesheet {
    pub(crate) multiple_match: Vec<(ModeName, bool)>,
    pub(crate) modes: Vec<(ModeName, OnNoMatch)>,
    pub(crate) default_mode: ModeName,
    /// Whether modes may go undeclared.
    pub(crate) open_modes: bool,
    pub(crate) version: Box<str>,
    pub(super) template_index: TemplateIndex,
    pub(crate) templates: Vec<Template>,
    pub(crate) keys: Vec<KeyDecl>,
    pub(crate) functions: Vec<FunctionDecl>,
    pub(crate) globals: Vec<GlobalDecl>,
    pub(crate) space_rules: Vec<SpaceRule>,
    pub(crate) attribute_sets: Vec<AttributeSetDecl>,
    pub(crate) accumulators: Vec<Accumulator>,
    /// What each package keeps to itself. The top-level one is first.
    pub(crate) packages: Vec<PackageParts>,
    pub(crate) links: Links,
    pub(crate) context: Option<ContextDecl>,
    /// Parameters that `xsl:use-package` sets, by package.
    pub(crate) package_params: Vec<(usize, ParamDecl)>,
    /// Compiled XSD grammars from `xsl:import-schema`, if any.
    pub(crate) schema: Option<alloc::sync::Arc<exi::grammar::GrammarSet>>,
    /// Whether `input-type-annotations="strip"` was set.
    pub(crate) strip_input_annotations: bool,
}

impl core::fmt::Debug for Stylesheet {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Stylesheet")
            .field("version", &self.version)
            .field("templates", &self.templates.len())
            .field("functions", &self.functions.len())
            .field("has_schema", &self.schema.is_some())
            .finish()
    }
}

/// The output definitions and character maps of one package.
#[derive(Clone, Debug, Default)]
pub(crate) struct PackageParts {
    properties: Vec<ModeProperty>,
    /// The unnamed one comes first.
    pub outputs: Vec<(Option<OwnedName>, OutputProperties)>,
    pub character_maps: Vec<(OwnedName, BTreeMap<char, String>)>,
}

impl Stylesheet {
    pub(crate) fn mode_property(
        &self,
        mode: &ModeName,
        name: &str,
    ) -> Option<&str> {
        let (package, local) = match mode {
            ModeName::In(i, Some(n)) => (*i, ModeName::Named(n.clone())),
            ModeName::In(i, None) => (*i, ModeName::Default),
            _ => (0, mode.clone()),
        };
        self.packages[package]
            .properties
            .iter()
            .find(|p| p.name == name && p.mode.matches(&local))
            .map(|p| p.value.as_str())
    }

    /// The mode `package` means by `mode`.
    pub(crate) fn mode(&self, package: usize, mode: &ModeName) -> ModeName {
        mode_in(&self.links, package, mode)
    }
}

/// The mode `package` means by `mode`, which may belong to a package
/// it uses.
fn mode_in(links: &Links, package: usize, mode: &ModeName) -> ModeName {
    let at = match mode {
        ModeName::Named(n) => links.target(package, Kind::Mode, n, 0),
        _ => package,
    };
    match mode {
        _ if at == 0 => mode.clone(),
        ModeName::Default => ModeName::In(at, None),
        ModeName::Named(n) => ModeName::In(at, Some(n.clone())),
        ModeName::All => ModeName::AllIn(at),
        _ => mode.clone(),
    }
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
        .filter(|(_, m)| m.name.as_name() == name.as_name())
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

#[derive(Clone, Debug)]
struct ModeProperty {
    mode: ModeName,
    name: String,
    value: String,
    precedence: usize,
    conflict: bool,
}

struct ModuleCompiler<'r, 'g> {
    /// The package being compiled.
    local: Local<'g>,
    /// The finished parts of every package.
    packages: Vec<PackageParts>,
    links: Links,
    package_params: Vec<(usize, ParamDecl)>,
    /// The packages that led here, to find cycles.
    active_packages: Vec<Box<str>>,
    opts: &'r CompileOptions<'r, 'g>,
    multiple_match: Vec<(ModeName, bool)>,
    modes: Vec<(ModeName, OnNoMatch)>,
    loaded_modules: usize,
    next_precedence: usize,
    templates: Vec<Template>,
    keys: Vec<KeyDecl>,
    functions: Vec<FunctionDecl>,
    globals: Vec<GlobalDecl>,
    space_rules: Vec<SpaceRule>,
    attribute_sets: Vec<AttributeSetDecl>,
    accumulators: Vec<Accumulator>,
    #[cfg_attr(not(feature = "xml"), allow(dead_code))]
    schema_docs: Vec<(Box<str>, Vec<u8>)>,
    #[cfg_attr(not(feature = "xml"), allow(dead_code))]
    schema_roots: Vec<Box<str>>,
}

/// What belongs to one package while it is compiled.
struct Local<'g> {
    /// The index of the package.
    id: usize,
    /// Whether it is written as `xsl:package`.
    explicit: bool,
    /// Whether modes must be declared.
    strict_modes: bool,
    properties: Vec<ModeProperty>,
    active_stack: Vec<Box<str>>,
    default_mode: ModeName,
    outputs: Vec<OutputDecl>,
    character_maps: Vec<CharacterMap>,
    /// Modes declared with `xsl:mode`, and their visibility.
    declared_modes: Vec<(ModeName, Option<Visibility>, usize)>,
    exposed: Vec<Rule>,
    /// The `xsl:use-package` elements read so far: the module, the
    /// element and the package they stand for.
    uses: Vec<(Box<str>, NodeId, usize)>,
    /// Components of used packages that this one overrides.
    originals: BTreeMap<Symbol, Component>,
    refs: Rc<RefCell<BTreeSet<(Symbol, bool)>>>,
    streamed_sets: Rc<RefCell<BTreeSet<Symbol>>>,
    item_types: Vec<NamedType>,
    /// The item types declared here and their visibility.
    type_names: Vec<(OwnedName, Option<Visibility>)>,
    /// The functions in no namespace.
    bare_functions: Vec<(Box<str>, core::ops::RangeInclusive<usize>)>,
    calls: Rc<RefCell<Vec<Call>>>,
    context: Option<ContextDecl>,
    /// How deep in `xsl:import` the static phase is.
    import_depth: usize,
    /// The modes that hold their own template rules.
    enclosing: Vec<OwnedName>,
    /// The modes of the other template rules.
    open_rules: Vec<ModeName>,
    /// `input-type-annotations="strip"` (true) or `"preserve"`.
    annotations: Option<bool>,
    /// Compiled XSD grammars from `xsl:import-schema`, if any.
    schema: Option<alloc::sync::Arc<exi::grammar::GrammarSet>>,
    /// Values for static parameters.
    static_params: Vec<(OwnedName, crate::xdm::Sequence)>,
    /// Every module's `xsl:decimal-format` declarations so far.
    decimal_formats: Vec<NamedFormat>,
    /// Every module's `xsl:namespace-alias` declarations so far.
    aliases: Vec<Alias>,
    /// Static parameters and variables so far, for `use-when`.
    statics: Vec<(OwnedName, crate::xdm::Sequence)>,
    /// Modules after static evaluation, by URI.
    prepared: Vec<(Box<str>, Rc<Document<'g>>)>,
}

impl Local<'_> {
    fn new(
        id: usize,
        active_stack: Vec<Box<str>>,
        static_params: Vec<(OwnedName, crate::xdm::Sequence)>,
    ) -> Self {
        Local {
            id,
            explicit: false,
            strict_modes: false,
            properties: Vec::new(),
            active_stack,
            default_mode: ModeName::Default,
            outputs: Vec::new(),
            character_maps: Vec::new(),
            declared_modes: Vec::new(),
            exposed: Vec::new(),
            uses: Vec::new(),
            originals: BTreeMap::new(),
            refs: Rc::default(),
            streamed_sets: Rc::default(),
            item_types: Vec::new(),
            type_names: Vec::new(),
            bare_functions: Vec::new(),
            calls: Rc::default(),
            context: None,
            import_depth: 0,
            enclosing: Vec::new(),
            open_rules: Vec::new(),
            annotations: None,
            schema: None,
            static_params,
            decimal_formats: Vec::new(),
            aliases: Vec::new(),
            statics: Vec::new(),
            prepared: Vec::new(),
        }
    }

    fn state(
        &self,
        base_uri: Option<Rc<str>>,
        max_nesting: usize,
    ) -> CompileState {
        CompileState {
            package: self.id,
            original: None,
            refs: self.refs.clone(),
            streamed_sets: self.streamed_sets.clone(),
            item_types: alloc::sync::Arc::new(self.item_types.clone()),
            bare_functions: alloc::sync::Arc::new(self.bare_functions.clone()),
            calls: self.calls.clone(),
            default_mode: ModeName::Default,
            expand_text: false,
            extension_uris: Vec::new(),
            excluded_uris: Vec::new(),
            default_xpath_ns: "".into(),
            collation: None,
            decimal_formats: Rc::from(self.decimal_formats.clone()),
            aliases: Rc::from(self.aliases.clone()),
            in_iterate: false,
            in_catch: false,
            enclosed: false,
            statics: Rc::from(self.statics.clone()),
            base_uri,
            schema: self.schema.clone(),
            default_validation: None,
            max_nesting,
        }
    }
}

/// An `xsl:call-template`: the template, and its parameters that are
/// not tunnel parameters.
#[derive(Clone, Debug)]
struct Call {
    name: OwnedName,
    params: Vec<OwnedName>,
    /// Whether unknown parameters are ignored, as in XSLT 1.0.
    old: bool,
}

/// `xsl:global-context-item` (XSLT 4.0 §3.4.9).
#[derive(Clone, Debug)]
pub(crate) struct ContextDecl {
    pub scope: StaticContext,
    pub ty: Option<SequenceType>,
    /// `true` for `required`, `false` for `absent`.
    pub required: Option<bool>,
}

impl PartialEq for ContextDecl {
    fn eq(&self, other: &Self) -> bool {
        self.ty == other.ty && self.required == other.required
    }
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
            .local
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
        self.local.decimal_formats.retain(|(n, _)| !same(n));
        self.local.decimal_formats.push((name, df));
        Ok(())
    }

    /// The module at `uri` after static evaluation.
    fn module(
        &mut self,
        uri: &str,
        doc: &Document<'g>,
    ) -> Result<Rc<Document<'g>>> {
        if let Some((_, m)) =
            self.local.prepared.iter().find(|(u, _)| u.as_ref() == uri)
        {
            return Ok(m.clone());
        }
        let mut copy = module_copy(doc, None, false)?;
        self.prepare(&mut copy, Some(uri))?;
        let copy = Rc::new(copy);
        self.local.prepared.push((uri.into(), copy.clone()));
        Ok(copy)
    }

    /// §3.6.1. Expand the tokens once on the private module copy.
    /// Native bindings still govern literal result names and
    /// namespaces.
    fn fix_namespaces(
        &self,
        doc: &mut Document<'g>,
        root: NodeId,
        base: Option<&str>,
        raw: &str,
    ) -> Result<()> {
        const STANDARD: &str = "xsl xml xs xsi fn math map array err";
        let defaults = StaticContext::new();
        let mut bindings = BTreeMap::<String, String>::new();
        for token in raw.split_ascii_whitespace() {
            if let Some((prefix, uri)) = token
                .split_once('=')
                .filter(|(p, u)| ncname(p) && !u.is_empty())
            {
                bindings.insert(prefix.into(), uri.into());
                continue;
            }
            if token == "#standard"
                || ncname(token)
                    && (doc.search_ns(root, Some(token)).is_some()
                        || STANDARD
                            .split_ascii_whitespace()
                            .any(|p| p == token))
            {
                let names =
                    if token == "#standard" { STANDARD } else { token };
                for p in names.split_ascii_whitespace() {
                    let uri =
                        doc.search_ns(root, Some(p)).or_else(|| match p {
                            "xsl" => Some(XSL_NS),
                            "xsi" => Some(
                                "http://www.w3.org/2001/XMLSchema-instance",
                            ),
                            "math" => Some(
                                "http://www.w3.org/2005/xpath-functions/math",
                            ),
                            _ => defaults.namespace_uri(p),
                        });
                    if let Some(uri) = uri {
                        bindings.insert(p.into(), uri.into());
                    }
                }
                continue;
            }
            let resolver = self.opts.resolver.ok_or_else(|| {
                Error::new(
                    ErrorCode::Xtse0165,
                    "fixed-namespaces needs a module resolver",
                )
            })?;
            let found = resolver.resolve(token, doc.url().or(base))?;
            if let Some(el) = found.document.root() {
                for ns in TreeView::new(found.document).namespace_nodes(el) {
                    if let Some(p) = ns.prefix() {
                        bindings.insert(p.into(), ns.uri().into());
                    }
                }
            }
        }
        let list = bindings
            .iter()
            .map(|(p, u)| format!("{p}={u}"))
            .collect::<Vec<_>>()
            .join(" ");
        doc.set_attribute(root, "fixed-namespaces", &list)?;
        Ok(())
    }

    /// The static phase (XSLT 4.0 §3.13): evaluates static variables,
    /// `use-when` and shadow attributes in document order, following
    /// `xsl:include` and `xsl:import` where they stand.
    fn prepare(
        &mut self,
        doc: &mut Document<'g>,
        base_uri: Option<&str>,
    ) -> Result<()> {
        let Some(root) = doc.root() else { return Ok(()) };
        if doc.name(root).is_some_and(|n| n.uri() == XSL_NS) {
            if let Some(raw) = doc.attribute(root, "fixed-namespaces") {
                self.fix_namespaces(doc, root, base_uri, &raw)?;
            }
        }
        let base = |doc: &Document<'g>| doc.url().or(base_uri).map(Rc::from);
        let st = self.local.state(base(doc), self.opts.max_nesting);
        if !prepare_element(doc, root, &st)? {
            while let Some(child) = doc.first_child(root) {
                doc.remove(child);
            }
            return Ok(());
        }
        let is_xsl = doc.name(root).is_some_and(|q| q.uri() == XSL_NS);
        let mut next = doc.first_child(root);
        while let Some(child) = next {
            next = doc.next_sibling(child);
            if doc.kind(child) != exi::dom::NodeKind::Element {
                continue;
            }
            let st = self.local.state(base(doc), self.opts.max_nesting);
            if !prepare_tree(doc, child, &st, 0)? {
                doc.remove(child);
                continue;
            }
            let Some(name) = doc.name(child).filter(|_| is_xsl) else {
                continue;
            };
            if name.uri() != XSL_NS {
                continue;
            }
            let local = name.local_name().to_string();
            let view = TreeView::new(doc);
            match local.as_str() {
                "import" | "include" => {
                    let Some(href) = doc.attribute(child, "href") else {
                        continue;
                    };
                    let Some(resolver) = self.opts.resolver else {
                        continue;
                    };
                    let base = module_base(child, &view, &st, base_uri);
                    let found = resolver.resolve(&href, base.as_deref())?;
                    let uri: Box<str> = found.uri.into();
                    if self.local.active_stack.contains(&uri)
                        || self.local.active_stack.len() > self.opts.max_depth
                    {
                        // Reported when the module is compiled.
                        continue;
                    }
                    let import = usize::from(local == "import");
                    self.local.active_stack.push(uri.clone());
                    self.local.import_depth += import;
                    let res = self.module(&uri, found.document);
                    self.local.import_depth -= import;
                    self.local.active_stack.pop();
                    res?;
                }
                "use-package" => {
                    self.use_package(child, &view, &st, base_uri)?;
                }
                "import-schema" => {
                    self.collect_schema(child, &view, &st, base_uri)?;
                }
                "function" => {
                    self.bare_function(child, &view);
                }
                "item-type" | "record-type" => {
                    let st = update_state(child, &view, &st, true)?;
                    self.item_type(child, &view, &st)?;
                }
                "param" | "variable" => {
                    let is_static =
                        doc.attribute(child, "static").is_some_and(|v| {
                            parse_xsl_bool(&v, "static") == Ok(true)
                        });
                    if !is_static {
                        continue;
                    }
                    let raw =
                        doc.attribute(child, "name").ok_or_else(|| {
                            Error::new(ErrorCode::Xtse0010, "missing 'name'")
                        })?;
                    let name = resolve_attr_qname(&raw, child, &view)?;
                    self.static_variable(
                        child,
                        name,
                        local == "param",
                        &view,
                        &st,
                    )?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Notes a function in no namespace, which calls without a prefix
    /// prefer to the built-in ones (§10.3.1).
    fn bare_function(&mut self, el: NodeId, view: &TreeView<'_, '_>) {
        let Ok(symbols) = declared_symbols(el, view) else { return };
        let (Some(first), Some(last)) = (symbols.first(), symbols.last())
        else {
            return;
        };
        if first.uri.is_empty() {
            self.local
                .bare_functions
                .push((first.local.clone(), first.arity..=last.arity));
        }
    }

    /// The value the static phase gave a static declaration.
    fn static_result(
        &self,
        el: NodeId,
        view: &TreeView<'_, '_>,
        name: &OwnedName,
    ) -> Option<crate::xdm::Sequence> {
        let raw = view.document().attribute(el, "static")?;
        if parse_xsl_bool(&raw, "static") != Ok(true) {
            return None;
        }
        self.local
            .statics
            .iter()
            .find(|(n, _)| n.as_name() == name.as_name())
            .map(|(_, v)| v.clone())
            // Nodes belong to the documents of the static phase, so
            // the transformation makes its own.
            .filter(|v| v.iter().all(|i| i.as_atomic().is_some()))
    }

    fn static_variable(
        &mut self,
        el: NodeId,
        name: OwnedName,
        is_param: bool,
        view: &TreeView<'_, '_>,
        state: &CompileState,
    ) -> Result<()> {
        if has_content(el, view) {
            return Err(Error::new(
                ErrorCode::Xtse0010,
                "a static variable takes its value from select",
            ));
        }
        let doc = view.document();
        let st = update_state(el, view, state, true)?;
        let supplied = self
            .local
            .static_params
            .iter()
            .find(|(n, _)| is_param && n.as_name() == name.as_name());
        let required = doc
            .attribute(el, "required")
            .is_some_and(|v| parse_xsl_bool(&v, "required") == Ok(true));
        let mut value = match supplied {
            Some((_, v)) => v.clone(),
            None if is_param && required => {
                return Err(Error::new(
                    ErrorCode::Xtde0050,
                    "a required static parameter has no value",
                ));
            }
            None if is_param && doc.attribute(el, "select").is_none() => {
                if doc.attribute(el, "as").is_some() {
                    crate::xdm::Sequence::empty()
                } else {
                    crate::xdm::Sequence::from(crate::xdm::Atomic::string(""))
                }
            }
            None => static_value(el, view, &st)?,
        };
        if let Some(ty) = declared_type(doc, el)? {
            let sc = build_static_context(el, view, &st);
            let ctx = DynamicContext::new(
                crate::xdm::DocSet::new().with_strings(doc.strings()),
            )
            .with_static(sc);
            value = crate::xpath::eval::function_conversion(
                &value,
                Some(&ty),
                &ctx,
            )
            .map_err(|e| {
                let code = if supplied.is_some() {
                    ErrorCode::Xtte0590
                } else {
                    ErrorCode::Xtte0570
                };
                Error::new(code, e.detail().to_string())
            })?;
        }
        match self
            .local
            .statics
            .iter()
            .find(|(n, _)| n.as_name() == name.as_name())
        {
            // The same module may be read twice, and an importing
            // module may repeat a static declaration with the same
            // value.
            Some((_, old)) if !is_param && !same_static(old, &value) => {
                Err(Error::new(
                    ErrorCode::Xtse3450,
                    "a static variable has two different values",
                ))
            }
            Some(_) => Ok(()),
            None => {
                self.local.statics.push((name, value));
                Ok(())
            }
        }
    }

    fn output_decl(
        &self,
        el: NodeId,
        view: &TreeView<'_, '_>,
        precedence: usize,
        state: &CompileState,
        base_uri: Option<&str>,
    ) -> Result<OutputDecl> {
        let doc = view.document();
        let names =
            |key: &str| element_names(doc.attribute(el, key), el, view, state);
        let mut decl = OutputDecl {
            name: doc
                .attribute(el, "name")
                .map(|raw| resolve_attr_qname(&raw, el, view))
                .transpose()?,
            precedence,
            values: Vec::new(),
            cdata: names("cdata-section-elements")?,
            suppress: names("suppress-indentation")?,
            use_maps: parse_qname_list(
                doc.attribute(el, "use-character-maps"),
                el,
                view,
            )?,
            replacements: BTreeMap::new(),
        };
        if let Some(href) = doc.attribute(el, "parameter-document") {
            let base = module_base(el, view, state, base_uri);
            let found = self
                .opts
                .resolver
                .ok_or_else(|| {
                    Error::new(
                        ErrorCode::Xtse0090,
                        "parameter-document requires a ModuleResolver",
                    )
                })?
                .resolve(&href, base.as_deref())?;
            let props = crate::xpath::eval::parameter_document(
                &TreeView::new(found.document),
            )?;
            decl.values
                .extend(props.values.into_iter().map(|(k, v)| (k, Some(v))));
            decl.cdata.extend(props.cdata);
            decl.suppress.extend(props.suppress);
            decl.replacements = props.replacements;
        }
        for a in view.attributes(el) {
            let Some(an) = view.node_name(a) else { continue };
            // On xsl:output, `version` is the output version.
            let key = match an.local_name() {
                "version" | "output-version" => "output-version",
                k => k,
            };
            if !an.uri().is_empty()
                || !(OUTPUT_VALUES.contains(&key) || key == "output-version")
            {
                continue;
            }
            let value = output_value(key, &view.string_value(a))?;
            decl.values.retain(|(k, _)| k.as_ref() != key);
            decl.values.push((key.into(), value));
        }
        Ok(decl)
    }

    fn compile_module(
        &mut self,
        doc: &Document<'g>,
        base_uri: Option<&str>,
        forced_precedence: Option<usize>,
    ) -> Result<Box<str>> {
        if self.local.active_stack.len() > self.opts.max_depth {
            return Err(Error::new(
                ErrorCode::Xtse0165,
                "include/import nesting exceeds max_depth",
            ));
        }
        let view = TreeView::new(doc);
        let Some(root) = doc.root() else {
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
        let mut base_state = self.local.state(
            doc.url().or(base_uri).map(Rc::from),
            self.opts.max_nesting,
        );
        base_state.excluded_uris.push(XSL_NS.into());
        if let Some(xsl) = simplified(root, &view) {
            let uri = if xsl { "" } else { XSL_NS };
            if let Some(version) = doc.attribute(root, (uri, "version")) {
                super::syntax::check(root, &view)?;
                let precedence = forced_precedence.unwrap_or_else(|| {
                    let prec = self.next_precedence;
                    self.next_precedence += 1;
                    prec
                });
                self.templates.push(Template {
                    visibility: None,
                    result_type: None,
                    context_type: None,
                    match_pattern: Some(Pattern::parse(".")?),
                    name: None,
                    modes: vec![ModeName::Default],
                    priority: None,
                    precedence,
                    order: self.templates.len(),
                    params: Vec::new(),
                    body: compile_node(root, &view, &base_state)?
                        .into_iter()
                        .collect(),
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
        super::syntax::check(root, &view)?;
        let version = doc.attribute(root, "version").ok_or_else(|| {
            Error::new(ErrorCode::Xtse0010, "missing version attribute")
        })?;
        if !forwards_compatible(root, &view) {
            check_package_version(root, &view, package, &base_state)?;
        }
        let mut root_state = update_state(root, &view, &base_state, true)?;
        if let Some(v) = doc.attribute(root, "input-type-annotations") {
            let strip = match v.trim() {
                "strip" => Some(true),
                "preserve" => Some(false),
                _ => None,
            };
            if strip.is_some() {
                if self.local.annotations.is_some_and(|a| Some(a) != strip) {
                    return Err(Error::new(
                        ErrorCode::Xtse0265,
                        "modules differ in input-type-annotations",
                    ));
                }
                self.local.annotations = strip;
            }
        }
        // What this module says of decimal formats and aliases.
        let mut formats: Vec<(Option<OwnedName>, String, String)> = Vec::new();
        let mut aliases: Vec<Alias> = Vec::new();
        for child in view.children(root) {
            let early = ["decimal-format", "namespace-alias"]
                .iter()
                .any(|l| is_xsl_element(child, &view, l));
            if !early || !use_when(child, &view, &root_state)? {
                continue;
            }
            if is_xsl_element(child, &view, "decimal-format") {
                let name = doc
                    .attribute(child, "name")
                    .map(|raw| resolve_attr_qname(&raw, child, &view))
                    .transpose()?
                    .map(|n| n.as_name().to_owned());
                for a in view.attributes(child) {
                    let Some(key) = view
                        .node_name(a)
                        .filter(|n| n.uri().is_empty())
                        .map(|n| n.local_name().to_string())
                        .filter(|k| k != "name")
                    else {
                        continue;
                    };
                    let value = view.string_value(a);
                    if key == "zero-digit"
                        && value.chars().any(|c| !is_zero_digit(c))
                    {
                        return Err(Error::new(
                            ErrorCode::Xtse1295,
                            "zero-digit is not a zero",
                        ));
                    }
                    let clash = formats.iter().any(|(n, k, v)| {
                        n.as_ref().map(OwnedName::as_name)
                            == name.as_ref().map(OwnedName::as_name)
                            && *k == key
                            && *v != value
                    });
                    if clash {
                        return Err(Error::new(
                            ErrorCode::Xtse1290,
                            format!("two values for {key}"),
                        ));
                    }
                    formats.push((name.clone(), key, value));
                }
                self.add_decimal_format(child, &view)?;
            }
            if is_xsl_element(child, &view, "namespace-alias") {
                let alias = namespace_alias(child, &view)?;
                if aliases.iter().any(|a| a.0 == alias.0 && a.2 != alias.2) {
                    return Err(Error::new(
                        ErrorCode::Xtse0810,
                        "a namespace has two aliases",
                    ));
                }
                aliases.push(alias.clone());
                self.local.aliases.retain(|a| a.0 != alias.0);
                self.local.aliases.push(alias);
            }
        }
        root_state.decimal_formats =
            Rc::from(self.local.decimal_formats.clone());
        root_state.aliases = Rc::from(self.local.aliases.clone());

        if self.local.active_stack.len() <= 1 {
            self.local.default_mode = root_state.default_mode.clone();
        }
        // The package manifest is the first module read.
        if self.local.active_stack.len() <= 1 {
            self.local.explicit = package;
            self.local.strict_modes = package
                && doc
                    .attribute(root, "declared-modes")
                    .map(|v| parse_xsl_bool(&v, "declared-modes"))
                    .transpose()?
                    .unwrap_or(true);
        }

        let mut used = Vec::new();
        let mut seen_non_import = false;
        let mut my_precedence: Option<usize> = forced_precedence;

        // From XSLT 3.0, an import may follow local declarations.
        // Allocate import precedence first, retaining order within
        // each group.
        let mut declarations = view.children(root);
        if version.trim().parse::<f64>().is_ok_and(|v| v >= 3.0) {
            declarations.sort_by_key(|&n| !is_xsl_element(n, &view, "import"));
        }
        for child in declarations {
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
            if local == "import-schema" && !forwards_compatible(child, &view) {
                #[cfg(not(feature = "xml"))]
                return Err(Error::new(
                    ErrorCode::Xtse1650,
                    "schema import requires feature xml",
                ));
                #[cfg(feature = "xml")]
                continue;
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
                let base = module_base(child, &view, &root_state, base_uri);
                let resolved = resolver.resolve(&href, base.as_deref())?;
                if self
                    .local
                    .active_stack
                    .iter()
                    .any(|u| u.as_ref() == resolved.uri)
                {
                    return Err(Error::new(
                        ErrorCode::Xtse0210,
                        format!("circular xsl:import of '{}'", resolved.uri),
                    ));
                }
                if self.loaded_modules >= self.opts.max_modules {
                    return Err(Error::new(
                        ErrorCode::Xtse0165,
                        "stylesheet exceeds max_modules",
                    ));
                }
                self.loaded_modules += 1;
                let uri_box: Box<str> = resolved.uri.into();
                self.local.active_stack.push(uri_box.clone());
                let module = self.module(&uri_box, resolved.document)?;
                let res = self.compile_module(&module, Some(&uri_box), None);
                self.local.active_stack.pop();
                res?;
                root_state.decimal_formats =
                    Rc::from(self.local.decimal_formats.clone());
                root_state.aliases = Rc::from(self.local.aliases.clone());
                root_state.statics = Rc::from(self.local.statics.clone());
                continue;
            }

            // Overriding declarations outrank the package they override
            // whatever their place, and imports may still follow.
            if local == "use-package" {
                used.push(child);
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
                let base = module_base(child, &view, &root_state, base_uri);
                let resolved = resolver.resolve(&href, base.as_deref())?;
                if self
                    .local
                    .active_stack
                    .iter()
                    .any(|u| u.as_ref() == resolved.uri)
                {
                    return Err(Error::new(
                        ErrorCode::Xtse0180,
                        format!("circular xsl:include of '{}'", resolved.uri),
                    ));
                }
                if self.loaded_modules >= self.opts.max_modules {
                    return Err(Error::new(
                        ErrorCode::Xtse0165,
                        "stylesheet exceeds max_modules",
                    ));
                }
                self.loaded_modules += 1;
                let uri_box: Box<str> = resolved.uri.into();
                self.local.active_stack.push(uri_box.clone());
                let module = self.module(&uri_box, resolved.document)?;
                let res =
                    self.compile_module(&module, Some(&uri_box), Some(prec));
                self.local.active_stack.pop();
                res?;
                root_state.decimal_formats =
                    Rc::from(self.local.decimal_formats.clone());
                root_state.aliases = Rc::from(self.local.aliases.clone());
                root_state.statics = Rc::from(self.local.statics.clone());
                continue;
            }

            let st = update_state(child, &view, &root_state, true)?;
            self.declaration(child, local, &view, &st, prec, base_uri)?;
        }
        if !used.is_empty() {
            let prec = my_precedence.unwrap_or(self.next_precedence);
            self.next_precedence = self.next_precedence.max(prec + 1);
            for child in used {
                let st = update_state(child, &view, &root_state, true)?;
                self.overrides(child, &view, &st, prec, base_uri)?;
            }
        }
        Ok(version.into_boxed_str())
    }

    /// Reads `xsl:item-type` or `xsl:record-type` (XSLT 4.0 §5.4): a
    /// name for an item type.
    fn item_type(
        &mut self,
        el: NodeId,
        view: &TreeView<'_, '_>,
        state: &CompileState,
    ) -> Result<()> {
        let doc = view.document();
        let missing = |what: &str| {
            Error::new(
                ErrorCode::Xtse0010,
                format!("type declaration missing '{what}'"),
            )
        };
        let raw = doc.attribute(el, "name").ok_or_else(|| missing("name"))?;
        let name = type_name(&raw, el, view, state)?;
        if reserved_namespace(name.as_name().uri()) {
            return Err(Error::new(
                ErrorCode::Xtse4030,
                "the type name uses a reserved namespace",
            ));
        }
        let scope = build_static_context(el, view, state);
        let named = if is_xsl_element(el, view, "record-type") {
            self.record_type(el, name, scope, view, state)?
        } else {
            let ty = doc.attribute(el, "as").ok_or_else(|| missing("as"))?;
            let ty = crate::xpath::parser::sequence_type(&ty)?;
            let SequenceType::Items { item, .. } = ty else {
                return Err(Error::new(
                    ErrorCode::Xtse0020,
                    "xsl:item-type needs an item type",
                ));
            };
            NamedType {
                ty: scope.expand_type(&item)?,
                name,
                fields: Vec::new(),
                checks: Vec::new(),
                scope: None,
                labeled: false,
                id: 0,
                parents: Vec::new(),
            }
        };
        let visibility = declared_visibility(
            el,
            view,
            &[Visibility::Public, Visibility::Private],
        )?;
        self.local.type_names.push((named.name.clone(), visibility));
        let q = named.name.as_name();
        if let crate::xpath::ItemType::Record { fields, .. } = &named.ty {
            // Calls of a constructor in no namespace need no prefix.
            let init =
                |name: &str| named.fields.iter().find(|(n, ..)| **n == *name);
            let made = flag(doc.attribute(el, "constructor"), true)?
                && is_xsl_element(el, view, "record-type");
            let params =
                fields.iter().filter(|f| init(&f.name).is_none_or(|i| !i.2));
            let needed =
                params.clone().take_while(|f| init(&f.name).is_none()).count();
            if made && q.uri().is_empty() {
                self.local
                    .bare_functions
                    .push((q.local_name().into(), needed..=params.count()));
            }
        }
        // An importing module comes after what it imports.
        self.local.item_types.retain(|t| t.name.as_name() != q);
        self.local.item_types.push(named);
        Ok(())
    }

    fn record_type(
        &self,
        el: NodeId,
        name: OwnedName,
        scope: StaticContext,
        view: &TreeView<'_, '_>,
        state: &CompileState,
    ) -> Result<NamedType> {
        let doc = view.document();
        let invalid = |code, message: &str| {
            Err(Error::new(code, format!("xsl:record-type: {message}")))
        };
        let mut fields: Vec<crate::xpath::ast::RecordField> = Vec::new();
        let mut inits = Vec::new();
        let mut checks = Vec::new();
        if let Some(raw) = doc.attribute(el, "extends") {
            let base = type_name(&raw, el, view, state)?;
            let base = self
                .local
                .item_types
                .iter()
                .find(|t| t.name.as_name() == base.as_name());
            let Some((
                crate::xpath::ItemType::Record { fields: old, .. },
                base,
            )) = base.map(|b| (&b.ty, b))
            else {
                return invalid(
                    ErrorCode::Xtse4055,
                    "'extends' names no record type",
                );
            };
            fields.clone_from(old);
            inits.clone_from(&base.fields);
            checks.clone_from(&base.checks);
        }
        let base = fields.len();
        for child in view.children(el) {
            if !is_xsl_element(child, view, "field") {
                continue;
            }
            let st = update_state(child, view, state, true)?;
            let raw = doc.attribute(child, "name").unwrap_or_default();
            let raw = raw.trim();
            if !ncname(raw) {
                return invalid(
                    ErrorCode::Xtse0010,
                    "a field name is no NCName",
                );
            }
            let any = "item()*";
            let ty = doc.attribute(child, "as");
            let ty = crate::xpath::parser::sequence_type(
                ty.as_deref().unwrap_or(any),
            )?;
            // Types are looked up when they are used, so that one
            // record type may name another or itself.
            let mut sc = build_static_context(child, view, &st);
            sc.set_item_types(alloc::sync::Arc::default());
            let ty = match sc
                .expand_type(&crate::xpath::ItemType::Array(Box::new(ty)))?
            {
                crate::xpath::ItemType::Array(ty) => *ty,
                _ => unreachable!(),
            };
            let fixed = doc
                .attribute(child, "fixed")
                .map(|v| parse_xsl_bool(&v, "fixed"))
                .transpose()?
                .unwrap_or(false);
            let required = doc
                .attribute(child, "required")
                .map(|v| parse_xsl_bool(&v, "required"))
                .transpose()?
                .unwrap_or(true);
            let init = doc.attribute(child, "select");
            let content = has_content(child, view);
            if init.is_some() && content {
                return invalid(ErrorCode::Xtse0010, "'select' and content");
            }
            if content {
                return Err(Error::new(
                    ErrorCode::Xtse0010,
                    "content in xsl:field",
                ));
            }
            if fixed && init.is_none() {
                return invalid(
                    ErrorCode::Xtse0010,
                    "a fixed field needs 'select'",
                );
            }
            let field = crate::xpath::ast::RecordField {
                name: raw.into(),
                ty,
                optional: !required,
            };
            match fields.iter().position(|f| *f.name == *raw) {
                Some(i) if i < base => {
                    let was = inits.iter().any(
                        |(n, _, f): &(Box<str>, Expr, bool)| **n == *raw && *f,
                    );
                    if !was || !fixed {
                        return invalid(
                            ErrorCode::Xtse4055,
                            "only fixed fields can be redefined",
                        );
                    }
                    fields[i] = field;
                    inits.retain(|(n, ..)| **n != *raw);
                }
                Some(_) => {
                    return invalid(
                        ErrorCode::Xtse4050,
                        "two fields with one name",
                    );
                }
                None => fields.push(field),
            }
            if let Some(raw_init) = init {
                inits.push((raw.into(), parse(&raw_init)?, fixed));
            }
        }
        if let Some(raw) = doc.attribute(el, "where") {
            checks.push(parse(&raw)?);
        }
        Ok(NamedType {
            name,
            ty: crate::xpath::ItemType::Record { fields, extensible: false },
            fields: inits,
            checks,
            scope: Some(alloc::sync::Arc::new(scope)),
            labeled: false,
            id: 0,
            parents: Vec::new(),
        })
    }

    /// The function that makes instances of a record type (§5.4.2.2).
    fn constructor(
        &self,
        el: NodeId,
        view: &TreeView<'_, '_>,
        state: &CompileState,
        precedence: usize,
    ) -> Result<Option<FunctionDecl>> {
        let doc = view.document();
        if doc
            .attribute(el, "constructor")
            .is_some_and(|v| parse_xsl_bool(&v, "constructor") == Ok(false))
        {
            return Ok(None);
        }
        let raw = doc.attribute(el, "name").unwrap_or_default();
        let name = type_name(&raw, el, view, state)?;
        let sc = build_static_context(el, view, state);
        let Some(NamedType {
            ty: crate::xpath::ItemType::Record { fields, .. },
            fields: inits,
            ..
        }) = sc.named_type(&name)
        else {
            return Ok(None);
        };
        let q = |n: &str| crate::xpath::QNameRef::Braced {
            uri: "".into(),
            local: n.into(),
        };
        let mut params = Vec::new();
        let mut body = Vec::new();
        for f in fields {
            let init = inits.iter().find(|(n, ..)| *n == f.name);
            if init.is_some_and(|i| i.2) {
                continue;
            }
            params.push(ParamDecl {
                name: OwnedName::new("", &f.name),
                explicit: false,
                default: init.map(|i| VarValue::Select(i.1.clone())),
                tunnel: false,
                declared_type: Some(f.ty.clone()),
                static_ctx: sc.clone(),
            });
            body.push(Instruction::MapEntry {
                key: Expr::Literal(crate::xdm::Atomic::string(&f.name)),
                value: vec![Instruction::Sequence {
                    select: Expr::VarRef(q(&f.name)),
                    static_ctx: sc.clone(),
                }],
                static_ctx: sc.clone(),
            });
        }
        let ty = SequenceType::Items {
            item: crate::xpath::ItemType::Atomic(
                crate::xpath::QNameRef::Braced {
                    uri: name.as_name().uri().into(),
                    local: name.as_name().local_name().into(),
                },
            ),
            occurrence: crate::xpath::Occurrence::One,
        };
        Ok(Some(FunctionDecl {
            cache: false,
            visibility: declared_visibility(
                el,
                view,
                &[Visibility::Public, Visibility::Private],
            )?,
            result_type: Some(ty),
            name,
            precedence,
            order: self.functions.len(),
            params,
            body: vec![Instruction::Map {
                body,
                duplicates: None,
                static_ctx: sc.clone(),
            }],
            static_ctx: sc,
        }))
    }

    /// The package `xsl:use-package` asks for (§3.4.3): the first
    /// location that is found, or the highest version the resolver
    /// knows.
    fn locate_package(
        &self,
        el: NodeId,
        view: &TreeView<'_, '_>,
        name: &str,
        base: Option<&str>,
    ) -> Result<ResolvedModule<'r, 'g>> {
        let doc = view.document();
        let range = doc.attribute(el, "package-version");
        let range = range.as_deref().unwrap_or("*");
        let version = |m: &ResolvedModule<'r, 'g>| -> Result<Version> {
            let v = m
                .document
                .root()
                .and_then(|r| m.document.attribute(r, "package-version"));
            let v = v.as_deref().unwrap_or("1");
            Version::parse(v).ok_or_else(|| {
                Error::new(ErrorCode::Xtse0020, "invalid package version")
            })
        };
        in_range(&Version::parse("1").unwrap(), range)?;
        let resolver = self.opts.resolver.ok_or_else(|| {
            Error::new(
                ErrorCode::Xtse3000,
                "xsl:use-package requires a ModuleResolver",
            )
        })?;
        let location = |priority: bool| -> Result<Option<_>> {
            for loc in view.children(el) {
                if !is_xsl_element(loc, view, "package-location") {
                    continue;
                }
                let high = match doc.attribute(loc, "is-priority") {
                    Some(v) => parse_xsl_bool(&v, "is-priority")?,
                    None => true,
                };
                let archive = doc.attribute(loc, "path-in-archive");
                if doc
                    .attribute(loc, "archive-type")
                    .is_some_and(|t| archive.is_none() || t.trim() != "zip")
                {
                    return Err(Error::new(
                        ErrorCode::Xtse3004,
                        "invalid archive-type",
                    ));
                }
                let href = doc.attribute(loc, "href").unwrap_or_default();
                if high != priority || archive.is_some() {
                    continue;
                }
                let Ok(found) = resolver.resolve(&href, base) else {
                    continue;
                };
                let root = found.document.root();
                let is_package = root.is_some_and(|r| {
                    found
                        .document
                        .name(r)
                        .is_some_and(|q| q.is(XSL_NS, "package"))
                });
                if !is_package {
                    return Err(Error::new(
                        ErrorCode::Xtse3002,
                        "the package location holds no package",
                    ));
                }
                let its =
                    root.and_then(|r| found.document.attribute(r, "name"));
                if its.as_deref().map(str::trim) != Some(name)
                    || !in_range(&version(&found)?, range)?
                {
                    return Err(Error::new(
                        ErrorCode::Xtse3003,
                        "the package has another name or version",
                    ));
                }
                return Ok(Some(found));
            }
            Ok(None)
        };
        if let Some(found) = location(true)? {
            return Ok(found);
        }
        let mut best: Option<(Version, ResolvedModule<'r, 'g>)> = None;
        for found in resolver.packages(name) {
            let v = version(&found)?;
            if in_range(&v, range)?
                && best.as_ref().is_none_or(|(b, _)| v > *b)
            {
                best = Some((v, found));
            }
        }
        if let Some((_, found)) = best {
            return Ok(found);
        }
        location(false)?.ok_or_else(|| {
            Error::new(ErrorCode::Xtse3000, format!("no package {name}"))
        })
    }

    /// Compiles the package `xsl:use-package` names, and settles what
    /// this package sees of its components (§3.4.5.2).
    fn use_package(
        &mut self,
        el: NodeId,
        view: &TreeView<'_, '_>,
        state: &CompileState,
        base_uri: Option<&str>,
    ) -> Result<()> {
        let doc = view.document();
        let state = update_state(el, view, state, true)?;
        if self.local.import_depth > 0 {
            return Err(Error::new(
                ErrorCode::Xtse3008,
                "xsl:use-package in an imported module",
            ));
        }
        let name = doc.attribute(el, "name").ok_or_else(|| {
            Error::new(ErrorCode::Xtse0010, "xsl:use-package missing 'name'")
        })?;
        let name = name.trim();
        let base = module_base(el, view, &state, base_uri);
        let found = self.locate_package(el, view, name, base.as_deref())?;
        let uri: Box<str> = found.uri.into();
        if self.active_packages.contains(&uri) {
            return Err(Error::new(
                ErrorCode::Xtse3005,
                format!("package {name} depends on itself"),
            ));
        }
        if self.loaded_modules >= self.opts.max_modules
            || self.active_packages.len() > self.opts.max_depth
        {
            return Err(Error::new(
                ErrorCode::Xtse0165,
                "stylesheet exceeds max_modules",
            ));
        }
        self.loaded_modules += 1;
        let id = self.links.components.len();
        let me = self.local.id;
        let mut statics = Vec::new();
        for child in view.children(el) {
            if !is_xsl_element(child, view, "with-param") {
                continue;
            }
            let st = update_state(child, view, &state, true)?;
            let sc = build_static_context(child, view, &st);
            let param = compile_param(child, view, &st, &sc)?;
            // Only a static parameter reads this value, and it needs a
            // static expression (XTSE3012).
            let value = match doc.attribute(child, "select") {
                Some(raw) => static_eval(&raw, child, view, &st).ok(),
                None => None,
            };
            if let Some(value) = value {
                statics.push((param.name.clone(), value));
            }
            self.package_params.push((id, param));
        }
        self.links.components.push(BTreeMap::new());
        self.packages.push(PackageParts::default());
        self.active_packages.push(uri.clone());
        let inner = Local::new(id, vec![uri.clone()], statics);
        let outer = core::mem::replace(&mut self.local, inner);
        let result = (|| {
            let mut copy = module_copy(found.document, None, false)?;
            self.prepare(&mut copy, Some(&uri))?;
            self.compile_module(&copy, Some(&uri), None)?;
            self.finish_package()
        })();
        let inner = core::mem::replace(&mut self.local, outer);
        self.active_packages.pop();
        result?;
        let types = inner.item_types;

        let module = Box::from(base_uri.unwrap_or(""));
        self.local.uses.push((module, el, id));
        let mut rules = Vec::new();
        let mut overriding = BTreeMap::new();
        for child in view.children(el) {
            if is_xsl_element(child, view, "accept") {
                rules.push(component_rule(child, view, false)?);
            } else if is_xsl_element(child, view, "override") {
                for d in view.children(child) {
                    if view.kind(d) != Some(XdmNodeKind::Element) {
                        continue;
                    }
                    for symbol in declared_symbols(d, view)? {
                        let vis = declared_visibility(
                            d,
                            view,
                            &[
                                Visibility::Public,
                                Visibility::Private,
                                Visibility::Final,
                                Visibility::Abstract,
                            ],
                        )?;
                        let vis = vis.unwrap_or(Visibility::Private);
                        if overriding.insert(symbol, vis).is_some() {
                            return Err(Error::new(
                                ErrorCode::Xtse3055,
                                "two overriding declarations of one name",
                            ));
                        }
                    }
                }
            } else if view.kind(child) == Some(XdmNodeKind::Element)
                && !["with-param", "package-location", "note"]
                    .iter()
                    .any(|l| is_xsl_element(child, view, l))
                || view.kind(child) == Some(XdmNodeKind::Text)
                    && !view.string_value(child).trim().is_empty()
            {
                return Err(Error::new(
                    ErrorCode::Xtse0010,
                    "unexpected content in xsl:use-package",
                ));
            }
        }
        let theirs = self.links.components[id].clone();
        for (rule, token) in
            rules.iter().flat_map(|r| r.names.iter().map(move |t| (r, t)))
        {
            if token.rank() < 2 {
                continue;
            }
            let hit =
                |s: &Symbol| rule.kinds.contains(&s.kind) && token.matches(s);
            if overriding.keys().any(hit) {
                return Err(Error::new(
                    ErrorCode::Xtse3051,
                    "xsl:accept names an overridden component",
                ));
            }
            if !theirs.iter().any(|(s, c)| hit(s) && !c.param) {
                return Err(Error::new(
                    ErrorCode::Xtse3030,
                    "xsl:accept names no component of the package",
                ));
            }
        }
        for (symbol, vis) in overriding {
            let Some(old) = theirs.get(&symbol).copied() else {
                return Err(Error::new(
                    ErrorCode::Xtse3058,
                    format!("{} overrides nothing", symbol.local),
                ));
            };
            if !matches!(
                old.visibility,
                Visibility::Public | Visibility::Abstract
            ) {
                return Err(Error::new(
                    ErrorCode::Xtse3060,
                    format!("{} cannot be overridden", symbol.local),
                ));
            }
            self.links.overridden.insert((old.package, symbol.clone()), me);
            self.local.originals.insert(symbol.clone(), old);
            let new = Component { visibility: vis, package: me, param: false };
            self.accept(symbol, new)?;
        }
        for (symbol, old) in theirs {
            if self
                .local
                .originals
                .get(&symbol)
                .is_some_and(|o| o.package == old.package)
            {
                continue;
            }
            let pick = |rank: usize| {
                rules.iter().rev().find(|r| r.rank(&symbol) == Some(rank))
            };
            let mut vis = old.visibility.accepted();
            if !old.param && old.visibility != Visibility::Hidden {
                if let Some(rule) = pick(2) {
                    if !old.visibility.allows(rule.visibility, false) {
                        return Err(Error::new(
                            ErrorCode::Xtse3040,
                            format!(
                                "{} cannot be accepted this way",
                                symbol.local
                            ),
                        ));
                    }
                    vis = rule.visibility;
                } else if let Some(rule) = [1, 0]
                    .into_iter()
                    .filter_map(pick)
                    .find(|r| old.visibility.allows(r.visibility, false))
                {
                    vis = rule.visibility;
                }
            }
            self.accept(symbol, Component { visibility: vis, ..old })?;
        }
        for ty in types {
            let symbol = Symbol::new(Kind::Type, &ty.name, 0);
            let seen = self.links.get(me, &symbol);
            if seen.is_some_and(|c| c.visibility != Visibility::Hidden) {
                self.local.item_types.push(ty);
            }
        }
        Ok(())
    }

    /// Adds a component of a used package to this one.
    fn accept(&mut self, symbol: Symbol, new: Component) -> Result<()> {
        let mine = &mut self.links.components[self.local.id];
        let hidden = |c: &Component| c.visibility == Visibility::Hidden;
        match mine.get(&symbol) {
            Some(old) if !hidden(old) => {
                if hidden(&new) {
                    return Ok(());
                }
                return Err(Error::new(
                    ErrorCode::Xtse3050,
                    format!("two packages provide {}", symbol.local),
                ));
            }
            _ => mine.insert(symbol, new),
        };
        Ok(())
    }

    /// Compiles the overriding declarations of `xsl:use-package`
    /// (§3.4.5.3, §3.4.6).
    fn overrides(
        &mut self,
        el: NodeId,
        view: &TreeView<'_, '_>,
        state: &CompileState,
        precedence: usize,
        base_uri: Option<&str>,
    ) -> Result<()> {
        for wrapper in view.children(el) {
            if !is_xsl_element(wrapper, view, "override") {
                continue;
            }
            let state = update_state(wrapper, view, state, true)?;
            for child in view.children(wrapper) {
                if view.kind(child) != Some(XdmNodeKind::Element)
                    || is_xsl_element(child, view, "note")
                {
                    continue;
                }
                let name = view.node_name(child).unwrap();
                let local = name.local_name();
                if name.uri() != XSL_NS
                    || !matches!(
                        local,
                        "template"
                            | "function"
                            | "variable"
                            | "param"
                            | "attribute-set"
                    )
                {
                    return Err(Error::new(
                        ErrorCode::Xtse0010,
                        "unexpected declaration in xsl:override",
                    ));
                }
                let mut st = update_state(child, view, &state, true)?;
                if view.document().attribute(child, "name").is_some() {
                    let symbols = declared_symbols(child, view)?;
                    let old = symbols
                        .first()
                        .and_then(|s| self.local.originals.get(s));
                    if let (Some(old), Some(symbol)) = (old, symbols.first()) {
                        let name = OwnedName::new(&symbol.uri, &symbol.local);
                        // xsl:original cannot name an abstract
                        // component (XTSE3075).
                        let at = match old.visibility {
                            Visibility::Abstract => usize::MAX,
                            _ => old.package,
                        };
                        st.original = Some(alloc::sync::Arc::new((name, at)));
                    }
                }
                self.declaration(
                    child, local, view, &st, precedence, base_uri,
                )?;
                match local {
                    "template" => self.check_override_template(st.package)?,
                    "function" => self.check_override_function(st.package)?,
                    "variable" | "param" => {
                        self.check_override_variable(st.package)?
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    fn incompatible(&self, name: &OwnedName) -> Error {
        Error::new(
            ErrorCode::Xtse3070,
            format!(
                "{} has another signature than what it overrides",
                name.as_name().local_name()
            ),
        )
    }

    /// Checks the template just compiled against the one it overrides,
    /// and its modes against the package they come from.
    fn check_override_template(&self, me: usize) -> Result<()> {
        let new = self.templates.last().unwrap();
        if new.match_pattern.is_some() {
            for mode in &new.modes {
                let ModeName::Named(name) = mode else {
                    return Err(Error::new(
                        ErrorCode::Xtse3440,
                        "an overriding template rule needs a named mode",
                    ));
                };
                let symbol = Symbol::new(Kind::Mode, name, 0);
                let used = self.local.uses.last().map(|u| u.2);
                let theirs = used.and_then(|id| self.links.get(id, &symbol));
                let code = match theirs.map(|c| c.visibility) {
                    Some(Visibility::Public) => continue,
                    Some(Visibility::Hidden) | None => ErrorCode::Xtse3440,
                    _ => ErrorCode::Xtse3060,
                };
                return Err(Error::new(
                    code,
                    "the mode accepts no overriding template rules",
                ));
            }
        }
        let (Some(name), Some(original)) =
            (&new.name, &new.static_ctx.original)
        else {
            return Ok(());
        };
        let _ = me;
        let at = self.original_package(Kind::Template, &original.0);
        let Some(old) = self
            .templates
            .iter()
            .filter(|t| t.static_ctx.package == at)
            .filter(|t| {
                t.name.as_ref().is_some_and(|n| n.as_name() == name.as_name())
            })
            .max_by_key(|t| (t.precedence, t.order))
        else {
            return Ok(());
        };
        let required =
            |p: &ParamDecl| matches!(p.default, Some(VarValue::Required(_)));
        let find = |t: &'_ Template, name: &OwnedName| {
            t.params.iter().position(|p| p.name.as_name() == name.as_name())
        };
        let mut same = same_type(&old.result_type, &new.result_type)
            && same_type(&old.context_type, &new.context_type);
        for p in &old.params {
            same &= match find(new, &p.name) {
                Some(i) => {
                    let q = &new.params[i];
                    p.tunnel == q.tunnel
                        && same_type(&p.declared_type, &q.declared_type)
                        && (p.tunnel || required(p) == required(q))
                }
                None => p.tunnel,
            };
        }
        for q in &new.params {
            same &= find(old, &q.name).is_some() || !required(q);
        }
        if same { Ok(()) } else { Err(self.incompatible(name)) }
    }

    /// The package that declares what an overriding component
    /// overrides, even when it is abstract.
    fn original_package(&self, kind: Kind, name: &OwnedName) -> usize {
        let q = name.as_name();
        self.local
            .originals
            .iter()
            .find(|(s, _)| {
                s.kind == kind
                    && *s.uri == *q.uri()
                    && *s.local == *q.local_name()
            })
            .map_or(usize::MAX, |(_, c)| c.package)
    }

    fn check_override_function(&self, _me: usize) -> Result<()> {
        let new = self.functions.last().unwrap();
        let at = self.original_package(Kind::Function, &new.name);
        let Some(old) = self
            .functions
            .iter()
            .filter(|f| {
                f.static_ctx.package == at
                    && f.name.as_name() == new.name.as_name()
            })
            .filter(|f| f.arities().contains(&new.params.len()))
            .max_by_key(|f| (f.precedence, f.order))
        else {
            return Ok(());
        };
        let same =
            old.arities() == new.arities()
                && same_type(&old.result_type, &new.result_type)
                && old.params.iter().zip(&new.params).all(|(p, q)| {
                    same_type(&p.declared_type, &q.declared_type)
                });
        if same { Ok(()) } else { Err(self.incompatible(&new.name)) }
    }

    fn check_override_variable(&self, _me: usize) -> Result<()> {
        let new = self.globals.last().unwrap();
        let at = self.original_package(Kind::Variable, &new.name);
        let Some(old) = self
            .globals
            .iter()
            .filter(|g| {
                g.static_ctx.package == at
                    && g.name.as_name() == new.name.as_name()
            })
            .max_by_key(|g| (g.precedence, g.order))
        else {
            return Ok(());
        };
        if same_type(&global_type(old), &global_type(new)) {
            Ok(())
        } else {
            Err(self.incompatible(&new.name))
        }
    }

    /// Check the graph after all declarations, including forward
    /// references and multiple declarations of the same set, are known.
    fn check_attribute_sets(&self) -> Result<()> {
        let symbol =
            |name: &OwnedName| Symbol::new(Kind::AttributeSet, name, 0);
        let sets = self
            .attribute_sets
            .iter()
            .filter(|a| a.static_ctx.package == self.local.id);
        let mut users: BTreeMap<Symbol, Vec<Symbol>> = BTreeMap::new();
        let mut degree = BTreeMap::<Symbol, usize>::new();
        let mut ordinary = BTreeSet::new();
        for set in sets.clone() {
            let name = symbol(&set.name);
            if !set.streamable {
                ordinary.insert(name.clone());
            }
            degree.entry(name).or_default();
        }
        for set in sets {
            let name = symbol(&set.name);
            for dependency in set.use_attribute_sets.iter().map(symbol) {
                if set.streamable && ordinary.contains(&dependency) {
                    return Err(Error::new(
                        ErrorCode::Xtse0730,
                        "a streamable attribute set uses a non-streamable set",
                    ));
                }
                if degree.contains_key(&dependency) {
                    *degree.get_mut(&name).unwrap() += 1;
                    users.entry(dependency).or_default().push(name.clone());
                }
            }
        }
        // Remove leaves first. A cycle has no last leaf to remove.
        let mut ready: Vec<_> = degree
            .iter()
            .filter(|(_, n)| **n == 0)
            .map(|(name, _)| name.clone())
            .collect();
        while let Some(name) = ready.pop() {
            degree.remove(&name);
            for user in users.remove(&name).unwrap_or_default() {
                let count = degree.get_mut(&user).unwrap();
                *count -= 1;
                if *count == 0 {
                    ready.push(user);
                }
            }
        }
        if !degree.is_empty() {
            return Err(Error::new(
                ErrorCode::Xtse0720,
                "circular attribute sets",
            ));
        }
        if !ordinary.is_disjoint(&self.local.streamed_sets.borrow()) {
            return Err(Error::new(
                ErrorCode::Xtse3430,
                "non-streamable attribute set in streamed content",
            ));
        }
        Ok(())
    }

    /// Settles the visibility of the package's own components, checks
    /// its references, and gathers its output definitions.
    fn finish_package(&mut self) -> Result<()> {
        self.check_attribute_sets()?;
        let me = self.local.id;
        let implicit = !self.local.explicit;
        // Declarations by import precedence, so that the last counts.
        let mut own: Vec<(usize, Symbol, Option<Visibility>, bool)> =
            Vec::new();
        for t in &self.templates {
            if let Some(name) = &t.name {
                if t.static_ctx.package == me
                    && t.static_ctx.original.is_none()
                {
                    let symbol = Symbol::new(Kind::Template, name, 0);
                    own.push((t.precedence, symbol, t.visibility, false));
                }
            }
        }
        for f in &self.functions {
            if f.static_ctx.package == me && f.static_ctx.original.is_none() {
                for n in f.arities() {
                    let symbol = Symbol::new(Kind::Function, &f.name, n);
                    own.push((f.precedence, symbol, f.visibility, false));
                }
            }
        }
        for g in &self.globals {
            if g.static_ctx.package == me && g.static_ctx.original.is_none() {
                let symbol = Symbol::new(Kind::Variable, &g.name, 0);
                own.push((g.precedence, symbol, g.visibility, g.is_param));
            }
        }
        for a in &self.attribute_sets {
            if a.static_ctx.package == me && a.static_ctx.original.is_none() {
                let symbol = Symbol::new(Kind::AttributeSet, &a.name, 0);
                own.push((a.precedence, symbol, a.visibility, false));
            }
        }
        for (mode, visibility, precedence) in &self.local.declared_modes {
            if let ModeName::Named(name) = mode {
                let symbol = Symbol::new(Kind::Mode, name, 0);
                own.push((*precedence, symbol, *visibility, false));
            }
        }
        for (name, visibility) in &self.local.type_names {
            let symbol = Symbol::new(Kind::Type, name, 0);
            own.push((0, symbol, *visibility, false));
        }
        own.sort_by_key(|d| d.0);
        let mut mine: BTreeMap<Symbol, (Option<Visibility>, bool)> =
            BTreeMap::new();
        for (_, symbol, visibility, param) in own {
            mine.insert(symbol, (visibility, param));
        }
        let refs = self.local.refs.borrow().clone();
        if !self.local.strict_modes {
            for (symbol, _) in &refs {
                let known = self.links.get(me, symbol);
                if symbol.kind == Kind::Mode
                    && *symbol.local != *""
                    && known.is_none_or(|c| c.visibility == Visibility::Hidden)
                {
                    mine.entry(symbol.clone()).or_insert((None, false));
                }
            }
        }
        let rules = core::mem::take(&mut self.local.exposed);
        for (symbol, (declared, param)) in &mine {
            let rule = rules.iter().rev().find(|r| r.rank(symbol) == Some(2));
            let (Some(rule), Some(old), false) = (rule, declared, param)
            else {
                continue;
            };
            if !old.allows(rule.visibility, true) {
                return Err(Error::new(
                    ErrorCode::Xtse3010,
                    format!(
                        "xsl:expose conflicts with the visibility of {}",
                        symbol.local
                    ),
                ));
            }
        }
        for rule in &rules {
            for token in rule.names.iter().filter(|t| t.rank() == 2) {
                if !mine.iter().any(|(s, (_, param))| {
                    !param && rule.kinds.contains(&s.kind) && token.matches(s)
                }) {
                    return Err(Error::new(
                        ErrorCode::Xtse3020,
                        "xsl:expose names no component of the package",
                    ));
                }
            }
        }
        for (symbol, (declared, param)) in mine {
            let pick = |rank: usize| {
                rules.iter().rev().find(|r| r.rank(&symbol) == Some(rank))
            };
            let explicit = pick(2).filter(|_| !param);
            let visibility = match (explicit, declared) {
                _ if param => Visibility::Private,
                (Some(rule), Some(_)) => rule.visibility,
                (None, Some(old)) => old,
                (rule, None) => {
                    let rule = rule.or_else(|| pick(1)).or_else(|| pick(0));
                    let implied = implicit
                        && matches!(symbol.kind, Kind::Template | Kind::Mode);
                    match rule {
                        Some(r) if r.visibility == Visibility::Abstract => {
                            return Err(Error::new(
                                ErrorCode::Xtse3025,
                                "xsl:expose cannot make a component abstract",
                            ));
                        }
                        Some(r) => r.visibility,
                        None if implied => Visibility::Public,
                        None => Visibility::Private,
                    }
                }
            };
            let new = Component { visibility, package: me, param };
            if let Some(old) = self.links.get(me, &symbol) {
                if old.visibility != Visibility::Hidden {
                    let code = if old.package == me {
                        ErrorCode::Xtse3055
                    } else {
                        ErrorCode::Xtse3050
                    };
                    return Err(Error::new(
                        code,
                        format!("{} is also declared here", symbol.local),
                    ));
                }
            }
            self.links.components[me].insert(symbol, new);
        }
        self.check_references(&refs)?;
        self.check_calls()?;
        self.check_declarations()?;
        self.finish_output()
    }

    /// Checks the parameters of each `xsl:call-template` against the
    /// template it calls (§10.1).
    fn check_calls(&self) -> Result<()> {
        for call in self.local.calls.borrow().iter() {
            let q = call.name.as_name();
            let at = self.links.target(
                self.local.id,
                Kind::Template,
                &call.name,
                0,
            );
            let Some(target) = self
                .templates
                .iter()
                .filter(|t| t.static_ctx.package == at)
                .filter(|t| t.name.as_ref().is_some_and(|n| n.as_name() == q))
                .max_by_key(|t| (t.precedence, t.order))
            else {
                continue;
            };
            let known: Vec<&ParamDecl> =
                target.params.iter().filter(|p| !p.tunnel).collect();
            if let Some(name) = call.params.iter().find(|n| {
                !call.old
                    && !known.iter().any(|p| p.name.as_name() == n.as_name())
            }) {
                return Err(Error::new(
                    ErrorCode::Xtse0680,
                    format!(
                        "template {} has no parameter {}",
                        q.local_name(),
                        name.as_name().local_name()
                    ),
                ));
            }
            let missing = known.iter().find(|p| {
                matches!(p.default, Some(VarValue::Required(_)))
                    && p.explicit
                    && !call
                        .params
                        .iter()
                        .any(|n| n.as_name() == p.name.as_name())
            });
            if let Some(p) = missing {
                return Err(Error::new(
                    ErrorCode::Xtse0690,
                    format!(
                        "the call of {} needs parameter {}",
                        q.local_name(),
                        p.name.as_name().local_name()
                    ),
                ));
            }
        }
        Ok(())
    }

    /// Checks declarations of this package that share a name.
    fn check_declarations(&self) -> Result<()> {
        let me = self.local.id;
        let fail =
            |code, message: &str| Err(Error::new(code, message.to_string()));
        for (i, a) in self.globals.iter().enumerate() {
            if a.static_ctx.package != me {
                continue;
            }
            let same = |b: &&GlobalDecl| {
                b.static_ctx.package == me
                    && b.name.as_name() == a.name.as_name()
            };
            let twice = self.globals[..i]
                .iter()
                .filter(same)
                .any(|b| b.precedence == a.precedence);
            let outranked = self
                .globals
                .iter()
                .filter(same)
                .any(|b| b.precedence > a.precedence);
            if twice && !outranked {
                return fail(
                    ErrorCode::Xtse0630,
                    "two global variables with one name",
                );
            }
        }
        for (i, a) in self.space_rules.iter().enumerate() {
            let twin = self.space_rules[..i].iter().any(|b| {
                a.static_ctx.package == me
                    && b.static_ctx.package == me
                    && a.precedence == b.precedence
                    && a.strip != b.strip
                    && same_test(a, b)
            });
            if twin {
                return fail(
                    ErrorCode::Xtse0270,
                    "a name is both in xsl:strip-space and \
                     xsl:preserve-space",
                );
            }
        }
        for (i, a) in self.keys.iter().enumerate() {
            for b in &self.keys[..i] {
                if a.static_ctx.package != me
                    || b.static_ctx.package != me
                    || a.name.as_name() != b.name.as_name()
                {
                    continue;
                }
                if a.composite != b.composite {
                    return fail(
                        ErrorCode::Xtse1222,
                        "keys with one name differ in 'composite'",
                    );
                }
                if a.collation != b.collation {
                    return fail(
                        ErrorCode::Xtse1220,
                        "keys with one name differ in 'collation'",
                    );
                }
            }
        }
        for mode in &self.local.open_rules {
            let ModeName::Named(name) = mode else { continue };
            if self
                .local
                .enclosing
                .iter()
                .any(|e| e.as_name() == name.as_name())
            {
                return fail(
                    ErrorCode::Xtse4020,
                    "a template rule for a mode that holds its own",
                );
            }
        }
        Ok(())
    }

    /// Checks that everything the package refers to is visible in it.
    fn check_references(&self, refs: &BTreeSet<(Symbol, bool)>) -> Result<()> {
        let me = self.local.id;
        let declared = |name: &ModeName| {
            self.local.declared_modes.iter().any(|(m, ..)| m == name)
        };
        for (symbol, fallback) in refs {
            let seen = self
                .links
                .get(me, symbol)
                .is_some_and(|c| c.visibility != Visibility::Hidden);
            if seen || *fallback {
                continue;
            }
            let code = match symbol.kind {
                Kind::Template => ErrorCode::Xtse0650,
                Kind::Function => {
                    if symbol.arity == 1
                        && self
                            .local
                            .schema
                            .as_deref()
                            .and_then(|s| {
                                s.simple_type_id(&symbol.uri, &symbol.local)
                            })
                            .is_some()
                    {
                        continue;
                    }
                    ErrorCode::Xpst0017
                }
                Kind::AttributeSet => ErrorCode::Xtse0710,
                Kind::Variable => ErrorCode::Xpst0008,
                Kind::Type => ErrorCode::Xpst0051,
                Kind::Mode => {
                    if !self.local.strict_modes
                        || *symbol.local == *"" && declared(&ModeName::Default)
                    {
                        continue;
                    }
                    ErrorCode::Xtse3085
                }
            };
            return Err(Error::new(
                code,
                format!(
                    "no {:?} {}{}",
                    symbol.kind,
                    symbol.local,
                    match symbol.kind {
                        Kind::Function => format!("#{}", symbol.arity),
                        _ => String::new(),
                    }
                ),
            ));
        }
        Ok(())
    }

    /// Resolves character maps and merges output definitions.
    fn finish_output(&mut self) -> Result<()> {
        if let Some(prop) = self.local.properties.iter().find(|p| p.conflict) {
            return Err(Error::new(
                ErrorCode::Xtse0545,
                format!("conflicting mode property {}", prop.name),
            ));
        }
        let maps = &self.local.character_maps;
        let mut cache = vec![None; maps.len()];
        let mut active = Vec::new();
        for map in maps {
            resolve_character_map(&map.name, maps, &mut active, &mut cache)?;
        }
        let mut outputs =
            merge_outputs(core::mem::take(&mut self.local.outputs))?;
        for (_, output) in &mut outputs {
            for name in &output.use_maps {
                let i = resolve_character_map(
                    name,
                    maps,
                    &mut active,
                    &mut cache,
                )?;
                output.replacements.extend(cache[i].clone().unwrap());
            }
        }
        // `xsl:result-document` may name any character map.
        let mut character_maps: Vec<(OwnedName, BTreeMap<char, String>)> =
            Vec::new();
        for map in maps {
            let i = resolve_character_map(
                &map.name,
                maps,
                &mut active,
                &mut cache,
            )?;
            if !character_maps.iter().any(|(n, _)| *n == map.name) {
                character_maps
                    .push((map.name.clone(), cache[i].clone().unwrap()));
            }
        }
        self.packages[self.local.id] = PackageParts {
            outputs,
            character_maps,
            properties: core::mem::take(&mut self.local.properties),
        };
        Ok(())
    }

    /// Compiles one declaration.
    fn declaration(
        &mut self,
        child: NodeId,
        local: &str,
        view: &TreeView<'_, '_>,
        st: &CompileState,
        prec: usize,
        base_uri: Option<&str>,
    ) -> Result<()> {
        let doc = view.document();
        let sc = build_static_context(child, view, st);
        match local {
            "template" => {
                let order = self.templates.len();
                let template =
                    compile_template(child, view, st, &sc, prec, order)?;
                if !st.enclosed
                    && st.original.is_none()
                    && template.match_pattern.is_some()
                {
                    let modes = template.modes.iter().cloned();
                    self.local.open_rules.extend(modes);
                }
                self.templates.push(template);
            }
            "key" => {
                self.keys.push(compile_key(child, view, st, &sc)?);
            }
            "function" => {
                let order = self.functions.len();
                self.functions.push(compile_function(
                    child, view, st, &sc, prec, order,
                )?);
            }
            "variable" => {
                let order = self.globals.len();
                let (vname, val) = compile_var(child, view, st)?;
                self.globals.push(GlobalDecl {
                    value: self.static_result(child, view, &vname),
                    name: vname,
                    visibility: declared_visibility(
                        child,
                        view,
                        &[
                            Visibility::Public,
                            Visibility::Private,
                            Visibility::Final,
                            Visibility::Abstract,
                        ],
                    )?,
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
                let p = compile_param(child, view, st, &sc)?;
                self.globals.push(GlobalDecl {
                    value: self.static_result(child, view, &p.name),
                    name: p.name,
                    visibility: None,
                    declared_type: p.declared_type,
                    default: p.default,
                    is_param: true,
                    precedence: prec,
                    order,
                    static_ctx: p.static_ctx,
                });
            }
            "mode" => {
                let mode = mode_name(child, view)?;
                let same = |m: &ModeName| match (m, &mode) {
                    (ModeName::Named(a), ModeName::Named(b)) => {
                        a.as_name() == b.as_name()
                    }
                    _ => false,
                };
                let rules: Vec<NodeId> = view
                    .children(child)
                    .into_iter()
                    .filter(|&c| is_xsl_element(c, view, "template"))
                    .collect();
                let twice = self
                    .local
                    .declared_modes
                    .iter()
                    .any(|(m, _, p)| same(m) && *p == prec);
                let enclosed = |n: &OwnedName| {
                    self.local
                        .enclosing
                        .iter()
                        .any(|e| e.as_name() == n.as_name())
                };
                if let ModeName::Named(n) = &mode {
                    if twice && (!rules.is_empty() || enclosed(n)) {
                        return Err(Error::new(
                            ErrorCode::Xtse4025,
                            "a mode with its own rules is declared twice",
                        ));
                    }
                    if !rules.is_empty() {
                        self.local.enclosing.push(n.clone());
                    }
                }
                for rule in rules {
                    let mut st = update_state(rule, view, st, true)?;
                    st.default_mode = mode.clone();
                    st.enclosed = true;
                    self.declaration(
                        rule, "template", view, &st, prec, base_uri,
                    )?;
                }
                self.local.declared_modes.push((
                    mode.clone(),
                    declared_visibility(
                        child,
                        view,
                        &[
                            Visibility::Public,
                            Visibility::Private,
                            Visibility::Final,
                        ],
                    )?,
                    prec,
                ));
                check_mode(
                    child,
                    view,
                    &mode,
                    prec,
                    &mut self.local.properties,
                )?;
                if let Some(rule) = doc.attribute(child, "on-multiple-match") {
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
                    self.multiple_match.push((
                        mode_in(&Links::default(), st.package, &mode),
                        fail,
                    ));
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
                    self.modes.push((
                        mode_in(&Links::default(), st.package, &mode),
                        rule,
                    ));
                }
            }
            "character-map" => {
                let raw = doc.attribute(child, "name").ok_or_else(|| {
                    Error::new(
                        ErrorCode::Xtse0010,
                        "character map needs a name",
                    )
                })?;
                let name = resolve_attr_qname(&raw, child, view)?;
                if self
                    .local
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
                    view,
                )?;
                let mut replacements = BTreeMap::new();
                for el in view.children(child) {
                    if view.kind(el) != Some(XdmNodeKind::Element) {
                        continue;
                    }
                    if !is_xsl_element(el, view, "output-character") {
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
                    let raw =
                        doc.attribute(el, "character").ok_or_else(invalid)?;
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
                self.local.character_maps.push(CharacterMap {
                    name,
                    precedence: prec,
                    uses,
                    replacements,
                });
            }
            "output" => {
                let decl =
                    self.output_decl(child, view, prec, st, base_uri)?;
                self.local.outputs.push(decl);
            }
            "accumulator" => {
                let mut acc = compile_accumulator(child, view, st, &sc)?;
                acc.id = self.accumulators.len();
                acc.precedence = prec;
                if self
                    .accumulators
                    .iter()
                    .any(|a| a.name == acc.name && a.precedence == prec)
                {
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
                let name = resolve_attr_qname(&raw_name, child, view)?;
                let use_attribute_sets = attribute_sets(
                    doc.attribute(child, "use-attribute-sets"),
                    child,
                    view,
                    st,
                )?;
                let attrs = compile_body(child, view, st)?;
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
                let streamable =
                    flag(doc.attribute(child, "streamable"), false)?;
                if streamable {
                    super::stream::attributes(&attrs)?;
                }
                self.attribute_sets.push(AttributeSetDecl {
                    streamable,
                    visibility: declared_visibility(
                        child,
                        view,
                        &[
                            Visibility::Public,
                            Visibility::Private,
                            Visibility::Final,
                            Visibility::Abstract,
                        ],
                    )?,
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
            "expose" => {
                let rule = component_rule(child, view, true)?;
                self.local.exposed.push(rule);
            }
            // Read in the static phase.
            "item-type" => {}
            "record-type" => {
                if let Some(f) = self.constructor(child, view, st, prec)? {
                    self.functions.push(f);
                }
            }
            "global-context-item" => {
                let used = doc.attribute(child, "use");
                let decl = ContextDecl {
                    scope: sc,
                    ty: declared_type(doc, child)?,
                    required: match used.as_deref().map(str::trim) {
                        Some("required") => Some(true),
                        Some("absent") => Some(false),
                        _ => None,
                    },
                };
                if self.local.context.as_ref().is_some_and(|c| *c != decl) {
                    return Err(Error::new(
                        ErrorCode::Xtse3087,
                        "inconsistent xsl:global-context-item",
                    ));
                }
                if self.local.id > 0 && decl.required == Some(true) {
                    return Err(Error::new(
                        ErrorCode::Xtte0590,
                        "a library package has no global context item",
                    ));
                }
                self.local.context = Some(decl);
            }
            // A later version may define it (§3.10).
            _ if forwards_compatible(child, view) => {}
            other => {
                return Err(Error::new(
                    ErrorCode::Xtse0010,
                    format!("unsupported top-level xsl:{other}"),
                ));
            }
        }
        Ok(())
    }
}

impl Stylesheet {
    /// Compiles an XSLT stylesheet with default [`CompileOptions`] (no
    /// module resolver; `xsl:include` and `xsl:import` are denied).
    ///
    /// The root element can also be an instruction or a literal result
    /// element: the body of the only template, matching any item
    /// (XSLT 4.0 §3.7). Returns [`ErrorCode::Xtse0150`] for other XSLT
    /// elements, and [`ErrorCode::Xtse0010`] if `xsl:stylesheet` has no
    /// `version`.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::ErrorCode;
    /// use exege::xslt::Stylesheet;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let bad = br#"<key xmlns="http://www.w3.org/1999/XSL/Transform"/>"#;
    /// let bad = Document::parse_xml(&strings, bad)?;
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
        if let Some(root_uri) = opts.base_uri.as_deref() {
            let norm = normalize_relative_path(root_uri, None)
                .unwrap_or_else(|_| root_uri.to_string())
                .into_boxed_str();
            active_stack.push(norm);
        }
        let mut compiler = ModuleCompiler {
            opts,
            local: Local::new(0, active_stack, opts.static_params.clone()),
            packages: vec![PackageParts::default()],
            links: Links {
                components: vec![BTreeMap::new()],
                overridden: BTreeMap::new(),
            },
            package_params: Vec::new(),
            active_packages: opts
                .base_uri
                .iter()
                .map(|u| Box::from(u.as_ref()))
                .collect(),
            multiple_match: Vec::new(),
            modes: Vec::new(),
            loaded_modules: 1,
            next_precedence: 0,
            templates: Vec::new(),
            keys: Vec::new(),
            functions: Vec::new(),
            globals: Vec::new(),
            space_rules: Vec::new(),
            attribute_sets: Vec::new(),
            accumulators: Vec::new(),
            schema_docs: Vec::new(),
            schema_roots: Vec::new(),
        };
        let mut doc = module_copy(doc, opts.root, true)?;
        compiler.prepare(&mut doc, opts.base_uri.as_deref())?;
        #[cfg(feature = "xml")]
        if !compiler.schema_roots.is_empty() {
            let schema = compile_schemas(
                &compiler.schema_docs,
                &compiler.schema_roots,
                &opts.schemas,
            )?;
            compiler.local.schema = Some(alloc::sync::Arc::new(schema));
        }
        let version =
            compiler.compile_module(&doc, opts.base_uri.as_deref(), None)?;
        compiler.finish_package()?;
        if compiler.links.components[0]
            .values()
            .any(|c| c.visibility == Visibility::Abstract)
        {
            return Err(Error::new(
                ErrorCode::Xtse3080,
                "the top-level package has an abstract component",
            ));
        }
        for t in &mut compiler.templates {
            let package = t.static_ctx.package;
            for mode in &mut t.modes {
                *mode = mode_in(&compiler.links, package, mode);
            }
        }
        for (i, t) in compiler.templates.iter().enumerate() {
            if let Some(pattern) = &t.match_pattern {
                pattern.validate(&t.static_ctx)?;
            }
            if let Some(name) = &t.name {
                if compiler.templates.iter().any(|other| {
                    other.static_ctx.package == t.static_ctx.package
                        && other.precedence > t.precedence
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
                    && other.static_ctx.package == f.static_ctx.package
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
        Ok(Stylesheet {
            version,
            multiple_match: compiler.multiple_match,
            modes: compiler.modes,
            default_mode: compiler.local.default_mode,
            open_modes: !compiler.local.strict_modes,
            template_index: TemplateIndex::build(&compiler.templates),
            templates: compiler.templates,
            keys: compiler.keys,
            functions: compiler.functions,
            globals: compiler.globals,
            space_rules: compiler.space_rules,
            attribute_sets: compiler.attribute_sets,
            accumulators: compiler.accumulators,
            packages: compiler.packages,
            context: compiler.local.context,
            links: compiler.links,
            package_params: compiler.package_params,
            schema: compiler.local.schema,
            strip_input_annotations: compiler.local.annotations == Some(true),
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

    /// Returns the compiled schema [`exi::grammar::GrammarSet`] from
    /// `xsl:import-schema`, if any.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::Stylesheet;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"/>"#;
    /// let doc = Document::parse_xml(&strings, xsl)?;
    /// assert!(Stylesheet::compile(&doc)?.schema().is_none());
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn schema(
        &self,
    ) -> Option<&alloc::sync::Arc<exi::grammar::GrammarSet>> {
        self.schema.as_ref()
    }

    /// Whether there is a template with this name.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xslt::Stylesheet;
    /// use exi::OwnedName;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:template name="go"/></xsl:stylesheet>"#;
    /// let doc = Document::parse_xml(&strings, xsl)?;
    /// let sheet = Stylesheet::compile(&doc)?;
    /// assert!(sheet.has_template(&OwnedName::new("", "go")));
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn has_template(&self, name: &OwnedName) -> bool {
        self.templates.iter().any(|t| {
            t.name.as_ref().is_some_and(|n| n.as_name() == name.as_name())
        })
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
        &self.packages[0].outputs[0].1
    }
}

#[derive(Clone)]
struct CompileState {
    /// The package this belongs to.
    package: usize,
    /// In an overriding declaration, the component it overrides and
    /// the package that declares it.
    original: Option<alloc::sync::Arc<(OwnedName, usize)>>,
    /// The components this package refers to. The flag marks a
    /// reference that has a fallback.
    refs: Rc<RefCell<BTreeSet<(Symbol, bool)>>>,
    streamed_sets: Rc<RefCell<BTreeSet<Symbol>>>,
    item_types: alloc::sync::Arc<Vec<NamedType>>,
    bare_functions: alloc::sync::Arc<BareFunctions>,
    /// The `xsl:call-template` instructions of this package.
    calls: Rc<RefCell<Vec<Call>>>,
    default_mode: ModeName,
    expand_text: bool,
    extension_uris: Vec<Box<str>>,
    excluded_uris: Vec<Box<str>>,
    default_xpath_ns: Box<str>,
    /// The first of `default-collation` that is known.
    collation: Option<Rc<str>>,
    decimal_formats: Rc<[NamedFormat]>,
    aliases: Rc<[Alias]>,
    /// Inside the body of `xsl:iterate`.
    in_iterate: bool,
    /// Inside `xsl:catch`, where the `err:` variables exist.
    in_catch: bool,
    /// Inside an `xsl:mode`.
    enclosed: bool,
    /// Static parameters and variables so far, for `use-when`.
    statics: Rc<[(OwnedName, crate::xdm::Sequence)]>,
    base_uri: Option<Rc<str>>,
    schema: Option<alloc::sync::Arc<exi::grammar::GrammarSet>>,
    default_validation: Option<Validation>,
    max_nesting: usize,
}

impl CompileState {
    fn refer(&self, kind: Kind, name: &OwnedName, n: usize, fallback: bool) {
        // xsl:original means the component this one overrides.
        let symbol = Symbol::new(kind, name, n);
        self.refs.borrow_mut().insert((symbol, fallback));
    }

    /// Records a use of `mode`. The unnamed mode has no name.
    fn mode(&self, mode: &ModeName) {
        match mode {
            ModeName::Named(name) => self.refer(Kind::Mode, name, 0, false),
            ModeName::Default => {
                let unnamed = Symbol {
                    kind: Kind::Mode,
                    uri: "".into(),
                    local: "".into(),
                    arity: 0,
                };
                self.refs.borrow_mut().insert((unnamed, false));
            }
            _ => {}
        }
    }

    /// Checks that `xsl:original` may stand here, if `name` is that.
    fn original(&self, name: &OwnedName) -> Result<bool> {
        if !name.as_name().is(XSL_NS, "original") {
            return Ok(false);
        }
        match &self.original {
            Some(o) if o.1 != usize::MAX => Ok(true),
            Some(_) => Err(Error::new(
                ErrorCode::Xtse3075,
                "xsl:original names an abstract component",
            )),
            None => Ok(false),
        }
    }

    /// Records the references of `exprs`, found on `el`.
    fn check<'e>(
        &self,
        exprs: impl IntoIterator<Item = &'e Expr>,
        el: NodeId,
        view: &TreeView<'_, '_>,
    ) -> Result<()> {
        self.check_at(exprs, el, el, view)
    }

    /// The same for expressions in the text node `at` of `el`.
    fn check_at<'e>(
        &self,
        exprs: impl IntoIterator<Item = &'e Expr>,
        at: NodeId,
        el: NodeId,
        view: &TreeView<'_, '_>,
    ) -> Result<()> {
        let mut exprs = exprs.into_iter().peekable();
        if exprs.peek().is_none() || forwards_compatible(el, view) {
            return Ok(());
        }
        let sc = build_static_context(el, view, self);
        for expr in exprs {
            refs::walk(expr, &sc, &mut |r| {
                match r {
                    Reference::Variable(name) => {
                        if !self.original(&name)? && !in_scope(at, &name, view)
                        {
                            self.refer(Kind::Variable, &name, 0, false);
                        }
                    }
                    Reference::Function(name, n) => {
                        if !self.original(&name)?
                            && !crate::xslt::eval::is_builtin(&name, n)
                        {
                            // XTDE1425 takes over with 1.0 behavior.
                            let old = effective_version(el, view)
                                .is_some_and(|v| v < 2.0);
                            self.refer(Kind::Function, &name, n, old);
                        }
                    }
                }
                Ok(())
            })?;
        }
        Ok(())
    }
}

/// Adds the text and the place of an expression to an error in it.
fn located(
    e: Error,
    raw: &str,
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
) -> Error {
    let raw = raw.trim();
    let end = raw.char_indices().nth(80).map_or(raw.len(), |(i, _)| i);
    let more = if end < raw.len() { "..." } else { "" };
    let name = view.node_name(el).map_or_else(String::new, |n| {
        let xsl = if n.uri() == XSL_NS { "xsl:" } else { "" };
        format!(", {xsl}{}", n.local_name())
    });
    let base = state.base_uri.as_deref();
    let base = base.map_or_else(String::new, |b| format!(" in {b}"));
    e.with_context(&format!("`{}{more}`{name}{base}", &raw[..end]))
}

/// Parses an expression on `el` and records what it refers to.
fn xpath(
    raw: &str,
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
) -> Result<Expr> {
    let expr = parse_xslt(raw, state.max_nesting)
        .map_err(|e| located(e, raw, el, view, state))?;
    state.check([&expr], el, view)?;
    Ok(expr)
}

/// Parses a value template on `el` and records what it refers to.
fn avt(
    raw: &str,
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
) -> Result<ValueTemplate> {
    let template = ValueTemplate::parse_nested(raw, state.max_nesting)
        .map_err(|e| located(e, raw, el, view, state))?;
    state.check(template.exprs(), el, view)?;
    Ok(template)
}

/// Parses a pattern on `el` and records what it refers to.
fn pattern(
    raw: &str,
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
) -> Result<Pattern> {
    check_group_pattern(raw)?;
    let pattern = Pattern::parse_nested(raw, state.max_nesting)
        .map_err(|e| located(e, raw, el, view, state))?;
    state.check(pattern.exprs(), el, view)?;
    Ok(pattern)
}

/// Whether a local variable called `name` is in scope on `el`
/// (XSLT 4.0 §9.9): it is declared by an earlier sibling of `el` or of
/// one of its ancestors, or by the instruction itself.
fn in_scope(el: NodeId, name: &OwnedName, view: &TreeView<'_, '_>) -> bool {
    let doc = view.document();
    let q = name.as_name();
    let mut cur = el;
    loop {
        let own: &[&str] = match view.node_name(cur) {
            Some(n) if n.uri() == XSL_NS => match n.local_name() {
                "for-each-group" => &["group", "next"],
                "accumulator-rule" => &["value"],
                "catch" => {
                    if q.uri() == "http://www.w3.org/2005/xqt-errors" {
                        return true;
                    }
                    &[]
                }
                _ => &[],
            },
            _ => &[],
        };
        if q.uri().is_empty() && own.contains(&q.local_name()) {
            return true;
        }
        let Some(parent) = view.parent(cur) else { return false };
        // The top level holds declarations, not local variables.
        if view.kind(parent) != Some(XdmNodeKind::Element)
            || ["stylesheet", "transform", "package", "override"]
                .iter()
                .any(|l| is_xsl_element(parent, view, l))
        {
            return false;
        }
        let declares = |n: NodeId| {
            (is_xsl_element(n, view, "variable")
                || is_xsl_element(n, view, "param"))
                && doc.attribute(n, "name").is_some_and(|raw| {
                    resolve_attr_qname(&raw, n, view)
                        .is_ok_and(|n| n.as_name() == q)
                })
        };
        if view
            .children(parent)
            .into_iter()
            .take_while(|&n| n != cur)
            .any(declares)
        {
            return true;
        }
        cur = parent;
    }
}

/// Reads the `visibility` attribute of a declaration.
fn declared_visibility(
    el: NodeId,
    view: &TreeView<'_, '_>,
    allowed: &[Visibility],
) -> Result<Option<Visibility>> {
    let Some(raw) = view.document().attribute(el, "visibility") else {
        return Ok(None);
    };
    let visibility = Visibility::parse(&raw)?;
    if !allowed.contains(&visibility) {
        return Err(Error::new(
            ErrorCode::Xtse0020,
            format!("invalid visibility {raw:?}"),
        ));
    }
    Ok(Some(visibility))
}

/// The namespace of a prefix in a list of names.
fn token_prefix(
    prefix: &str,
    el: NodeId,
    view: &TreeView<'_, '_>,
) -> Result<String> {
    static_prefix(prefix, el, view).ok_or_else(|| {
        Error::new(
            ErrorCode::Xtse0020,
            format!("unbound namespace prefix '{prefix}'"),
        )
    })
}

/// Reads `xsl:expose` or `xsl:accept`.
fn component_rule(
    el: NodeId,
    view: &TreeView<'_, '_>,
    expose: bool,
) -> Result<Rule> {
    let doc = view.document();
    check_attributes(el, view, &["component", "names", "visibility"])?;
    let attr = |name: &str| {
        doc.attribute(el, name).ok_or_else(|| {
            Error::new(ErrorCode::Xtse0010, format!("missing '{name}'"))
        })
    };
    let component = attr("component")?;
    let visibility = Visibility::parse(&attr("visibility")?)?;
    if expose && visibility == Visibility::Hidden {
        return Err(Error::new(
            ErrorCode::Xtse0020,
            "xsl:expose cannot hide a component",
        ));
    }
    let resolve = |prefix: &str| token_prefix(prefix, el, view);
    let names = attr("names")?
        .split_ascii_whitespace()
        .map(|raw| NameToken::parse(raw, &resolve))
        .collect::<Result<Vec<_>>>()?;
    if component.trim() == "*" && names.iter().any(|n| n.rank() == 2) {
        return Err(Error::new(
            if expose { ErrorCode::Xtse3022 } else { ErrorCode::Xtse3032 },
            "component=\"*\" needs wildcards in names",
        ));
    }
    Ok(Rule { kinds: Kind::parse(&component)?, names, visibility })
}

/// The symbolic identifiers of a declaration with a name.
fn declared_symbols(
    el: NodeId,
    view: &TreeView<'_, '_>,
) -> Result<Vec<Symbol>> {
    let doc = view.document();
    let Some(raw) = doc.attribute(el, "name") else { return Ok(Vec::new()) };
    let name = resolve_attr_qname(&raw, el, view)?;
    let kind = match view.node_name(el).map(|n| n.local_name()) {
        Some("template") => Kind::Template,
        Some("attribute-set") => Kind::AttributeSet,
        Some("variable" | "param") => Kind::Variable,
        Some("function") => {
            let params: Vec<NodeId> = view
                .children(el)
                .into_iter()
                .filter(|&c| is_xsl_element(c, view, "param"))
                .collect();
            let optional = params
                .iter()
                .filter(|&&p| {
                    doc.attribute(p, "required").is_some_and(|v| {
                        parse_xsl_bool(&v, "required") == Ok(false)
                    })
                })
                .count();
            return Ok((params.len() - optional..=params.len())
                .map(|n| Symbol::new(Kind::Function, &name, n))
                .collect());
        }
        _ => return Ok(Vec::new()),
    };
    Ok(vec![Symbol::new(kind, &name, 0)])
}

/// Whether two declared types are the same. No type is `item()*`.
fn same_type(a: &Option<SequenceType>, b: &Option<SequenceType>) -> bool {
    let any = SequenceType::Items {
        item: crate::xpath::ItemType::AnyItem,
        occurrence: crate::xpath::Occurrence::ZeroOrMore,
    };
    let (a, b) = (a.as_ref().unwrap_or(&any), b.as_ref().unwrap_or(&any));
    a == b
}

/// The declared type of a global variable (§3.4.5.3).
fn global_type(g: &GlobalDecl) -> Option<SequenceType> {
    let named = |ty| crate::xpath::parser::sequence_type(ty).ok();
    match &g.default {
        _ if g.declared_type.is_some() => g.declared_type.clone(),
        Some(VarValue::Typed(_, ty)) => Some(ty.as_ref().clone()),
        Some(VarValue::Select(_)) => None,
        Some(VarValue::Body(body)) if body.is_empty() => named("xs:string"),
        Some(VarValue::Body(_)) => named("document-node()"),
        _ => None,
    }
}

/// Whether `c` is a decimal digit with the value zero.
fn is_zero_digit(c: char) -> bool {
    crate::xpath::regex::zero_digit(c) == Some(c as u32)
}

/// Whether two whitespace rules are about the same names.
fn same_test(a: &SpaceRule, b: &SpaceRule) -> bool {
    let expand = |r: &SpaceRule| match &r.test {
        NameTest::PrefixWildcard(p) => {
            Some((r.static_ctx.namespace_uri(p).map(String::from), None))
        }
        NameTest::LocalWildcard(l) => Some((None, Some(l.to_string()))),
        NameTest::Name(q) => {
            r.static_ctx.resolve_element_name(q).ok().map(|n| {
                let n = n.as_name();
                (Some(n.uri().into()), Some(n.local_name().into()))
            })
        }
        NameTest::Wildcard => Some((None, None)),
        _ => None,
    };
    let (a, b) = (expand(a), expand(b));
    a.is_some() && a == b
}

/// The name of a declared item type (§5.1.2): without a prefix, it is
/// in the default namespace for types.
fn type_name(
    raw: &str,
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
) -> Result<OwnedName> {
    let name = resolve_attr_qname(raw, el, view)?;
    if name.as_name().uri().is_empty() && !raw.contains('{') {
        return Ok(OwnedName::new(&state.default_xpath_ns, raw.trim()));
    }
    Ok(name)
}

/// Whether `n` is the XSLT element `local`.
pub(super) fn is_xsl_element(
    n: NodeId,
    view: &TreeView<'_, '_>,
    local: &str,
) -> bool {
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
    let is_xsl = is_xsl && doc.node_name(el) != "record";
    let mut state = parent.clone();
    let attr = |name: &str| {
        if is_xsl {
            doc.attribute(el, name)
        } else {
            doc.attribute(el, (XSL_NS, name))
        }
    };
    if let Some(dv) = attr("default-validation") {
        state.default_validation = Some(parse_validation(&dv)?);
    }
    #[cfg(not(feature = "xml"))]
    {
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

    if let Some(list) = attr("default-collation") {
        let base = static_base_uri(el, view, &state);
        let known = list.split_ascii_whitespace().find_map(|uri| {
            let mut sc = StaticContext::new();
            sc.set_base_uri(base.as_deref());
            sc.set_default_collation(uri).ok()?;
            Some(Rc::from(sc.default_collation()))
        });
        if known.is_none() {
            return Err(Error::new(
                ErrorCode::Xtse0125,
                "no known URI in default-collation",
            ));
        }
        state.collation = known;
    }

    let extensions = if is_xsl {
        doc.attribute(el, "extension-element-prefixes")
    } else {
        doc.attribute(el, (XSL_NS, "extension-element-prefixes"))
    };
    if let Some(list) = extensions {
        for prefix in list.split_ascii_whitespace() {
            let prefix = (prefix != "#default").then_some(prefix);
            let Some(uri) = doc.search_ns(el, prefix) else {
                return Err(Error::new(
                    ErrorCode::Xtse1430,
                    "an extension prefix is not bound",
                ));
            };
            if reserved_namespace(uri) {
                return Err(Error::new(
                    ErrorCode::Xtse0085,
                    "an extension namespace is reserved",
                ));
            }
            state.extension_uris.push(uri.into());
            state.excluded_uris.push(uri.into());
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
    if let Some(fixed) = fixed_namespaces(view.document()) {
        sc.clear_namespaces();
        for (p, u) in
            fixed.split_ascii_whitespace().filter_map(|s| s.split_once('='))
        {
            sc.bind_namespace(p, u);
        }
    } else {
        for ns in view.namespace_nodes(el) {
            if let Some(p) = ns.prefix() {
                sc.bind_namespace(p, ns.uri());
            }
        }
    }
    sc.set_default_element_namespace(&state.default_xpath_ns);
    sc.set_base_uri(static_base_uri(el, view, state).as_deref());
    sc.set_compat(effective_version(el, view).is_some_and(|v| v < 2.0));
    if let Some(uri) = &state.collation {
        // Known, since update_state looked it up.
        let _ = sc.set_default_collation(uri);
    }
    sc.set_item_types(state.item_types.clone());
    sc.set_bare_functions(state.bare_functions.clone());
    if let Some(schema) = &state.schema {
        sc = sc.with_schema(schema.clone());
    }
    sc.set_max_nesting(state.max_nesting);
    sc.package = state.package;
    sc.original.clone_from(&state.original);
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

/// The base of a reference to another module: `base_uri`, the name the
/// resolver knows this module by, unless `xml:base` changes it.
fn module_base(
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
    base_uri: Option<&str>,
) -> Option<String> {
    const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
    let mut cur = Some(el);
    while let Some(n) = cur {
        if view.document().attribute(n, (XML_NS, "base")).is_some() {
            return static_base_uri(el, view, state);
        }
        cur = view.parent(n);
    }
    base_uri.map(String::from)
}

pub(super) fn parse_xsl_bool(raw: &str, attr: &str) -> Result<bool> {
    match raw.trim_matches([' ', '\t', '\r', '\n']) {
        "yes" | "true" | "1" => Ok(true),
        "no" | "false" | "0" => Ok(false),
        other => Err(Error::new(
            ErrorCode::Xtse0020,
            format!("invalid boolean {other:?} for '{attr}'"),
        )),
    }
}

fn fixed_namespaces(doc: &Document<'_>) -> Option<String> {
    let root = doc.root()?;
    if doc.name(root)?.uri() != XSL_NS {
        return None;
    }
    doc.attribute(root, "fixed-namespaces")
}

fn static_prefix(
    prefix: &str,
    el: NodeId,
    view: &TreeView<'_, '_>,
) -> Option<String> {
    if let Some(fixed) = fixed_namespaces(view.document()) {
        return fixed
            .split_ascii_whitespace()
            .filter_map(|s| s.split_once('='))
            .find(|(p, _)| *p == prefix)
            .map(|(_, u)| u.to_string());
    }
    view.document().search_ns(el, Some(prefix)).map(String::from)
}

pub(super) fn resolve_attr_qname(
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
    let (prefix, local) =
        crate::xpath::eval::split_qname(raw).ok_or_else(invalid)?;
    if let Some(prefix) = prefix {
        let uri = static_prefix(prefix, el, view).ok_or_else(|| {
            Error::new(
                ErrorCode::Xtse0280,
                format!("unbound namespace prefix '{prefix}'"),
            )
        })?;
        Ok(OwnedName::new(&uri, local).with_prefix(prefix))
    } else {
        Ok(OwnedName::new("", local))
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
        let avt = ValueTemplate::parse_nested(&raw, state.max_nesting)?;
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

/// None denotes #all. The empty list selects no accumulators.
fn applicable(
    el: NodeId,
    view: &TreeView<'_, '_>,
) -> Result<Option<Vec<OwnedName>>> {
    let raw = view.document().attribute(el, "use-accumulators");
    if raw.as_deref().map(str::trim) == Some("#all") {
        return Ok(None);
    }
    parse_qname_list(raw, el, view).map(Some)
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
        let normalized;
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
            "use-accumulators" if v != "#all" => {
                let names = parse_qname_list(Some(raw.clone()), el, view)?;
                let mut keys: Vec<_> = names
                    .iter()
                    .map(|n| {
                        let q = n.as_name();
                        format!("Q{{{}}}{}", q.uri(), q.local_name())
                    })
                    .collect();
                keys.sort_unstable();
                keys.dedup();
                normalized = keys.join(" ");
                &normalized
            }
            "on-no-match" | "on-multiple-match" | "use-accumulators" => v,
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

pub(super) fn reserved_namespace(uri: &str) -> bool {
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

pub(super) fn has_content(el: NodeId, view: &TreeView<'_, '_>) -> bool {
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
            (Some(m), None) => Some(pattern(&m, el, view, state)?),
            (None, Some(raw)) => {
                let mut ctx =
                    DynamicContext::new(crate::xdm::DocSet::from_doc(doc))
                        .with_static(sc.clone());
                ctx.transform_depth = crate::xpath::eval::transform::MAX_DEPTH;
                for (name, value) in state.statics.iter() {
                    ctx.bind_var(name.clone(), value.clone());
                }
                let m = ValueTemplate::parse_nested(&raw, state.max_nesting)?
                    .evaluate_with_host(&ctx, &StaticHost)?;
                Some(pattern(&m, el, view, state)?)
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
        modes.iter().for_each(|m| state.mode(m));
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
        visibility: declared_visibility(
            el,
            view,
            &[
                Visibility::Public,
                Visibility::Private,
                Visibility::Final,
                Visibility::Abstract,
            ],
        )?,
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
        let global = view.parent(el).is_some_and(|p| {
            is_xsl_element(p, view, "override")
                || view.parent(p) == Some(view.document_node())
        });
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
        return Ok(Some(VarValue::Select(xpath(&sel, el, view, state)?)));
    }
    if body.is_empty()
        && (!is_xsl_element(el, view, "variable")
            || doc.attribute(el, "as").is_none())
    {
        return Ok(None);
    }
    // These give no content for a document node (§9.4).
    let raw = view.children(el).into_iter().any(|c| {
        ["map", "map-entry", "array", "array-member", "select"]
            .iter()
            .any(|n| is_xsl_element(c, view, n))
    });
    Ok(Some(match doc.attribute(el, "as") {
        Some(_) => VarValue::Sequence(body, None),
        None if raw => VarValue::Sequence(body, None),
        None => VarValue::Body(body),
    }))
}

/// Whether the declared type of a parameter excludes `()`.
fn needs_value(doc: &Document<'_>, el: NodeId) -> bool {
    doc.attribute(el, "as").is_some_and(|ty| {
        let ty = ty.trim();
        !ty.ends_with(['?', '*']) && ty != "empty-sequence()"
    })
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
        let implicit = default.is_none() && needs_value(doc, el);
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
    let explicit = doc
        .attribute(el, "required")
        .is_some_and(|v| parse_xsl_bool(&v, "required") == Ok(true));
    Ok(ParamDecl {
        declared_type: declared_type(doc, el)?,
        explicit,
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
            // Remove notes, comments and processing instructions before
            // whitespace stripping and TVT parsing (§4.4.1).
            let mut text = view.string_value(child);
            while let Some(&next) = children.peek() {
                if view.kind(next) == Some(XdmNodeKind::Text) {
                    text.push_str(&view.string_value(next));
                } else if view.kind(next) == Some(XdmNodeKind::Element)
                    && !is_xsl_element(next, view, "note")
                {
                    break;
                }
                children.next();
            }
            if let Some(instr) =
                compile_text(text, child, parent, view, state)?
            {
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
    node: NodeId,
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
            template: {
                let template =
                    ValueTemplate::parse_nested(&text, state.max_nesting)?;
                state.check_at(template.exprs(), node, parent, view)?;
                template
            },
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
            node,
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
            // Another processor's extension may give its attributes
            // any syntax, so an error waits until the element runs.
            let value = xpath(&doc.content(attr), el, view, &state)
                .map_or_else(
                    |e| VarValue::Required(e.code()),
                    VarValue::Select,
                );
            with_params.push(ParamDecl {
                explicit: false,
                declared_type: None,
                name: q.to_owned(),
                tunnel: false,
                default: Some(value),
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
        attrs.push((aname.to_owned(), avt(&val, el, view, &state)?));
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
    let mut body = compile_body(el, view, &state)?;
    let use_attribute_sets = attribute_sets(
        doc.attribute(el, (XSL_NS, "use-attribute-sets")),
        el,
        view,
        &state,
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
    let inherit = doc.attribute(el, (XSL_NS, "inherit-namespaces"));
    if !flag(inherit, true)? {
        body.insert(0, Instruction::NoInherit);
    }
    let validation = parse_validation_spec(el, false, view, &state)?;
    Ok(Instruction::LiteralElement {
        name,
        attrs,
        use_attribute_sets,
        namespaces,
        validation,
        body,
        static_ctx: sc,
    })
}

/// Element names, where a name without a prefix takes the default
/// namespace.
fn element_names(
    list: Option<String>,
    el: NodeId,
    view: &TreeView<'_, '_>,
    _state: &CompileState,
) -> Result<Vec<OwnedName>> {
    let default = view.document().search_ns(el, None).unwrap_or("");
    Ok(parse_qname_list(list.clone(), el, view)?
        .into_iter()
        .zip(list.unwrap_or_default().split_ascii_whitespace())
        .map(|(name, raw)| {
            if raw.contains([':', '{']) {
                name
            } else {
                OwnedName::new(default, name.as_name().local_name())
            }
        })
        .collect())
}

/// A `yes-or-no` attribute.
fn flag(raw: Option<String>, default: bool) -> Result<bool> {
    raw.map_or(Ok(default), |v| parse_xsl_bool(&v, "attribute"))
}

/// The body of an instruction that makes an element, whose attribute
/// `inherit` tells whether its children inherit its namespaces.
fn element_body(
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
    inherit: &str,
) -> Result<Vec<Instruction>> {
    let mut body = compile_body(el, view, state)?;
    if !flag(view.document().attribute(el, inherit), true)? {
        body.insert(0, Instruction::NoInherit);
    }
    Ok(body)
}

/// Reads `use-attribute-sets`.
fn attribute_sets(
    raw: Option<String>,
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
) -> Result<Vec<OwnedName>> {
    let names = parse_qname_list(raw, el, view)?;
    for name in &names {
        if !state.original(name)? {
            state.refer(Kind::AttributeSet, name, 0, false);
        }
    }
    Ok(names)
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

/// The XSLT instructions this compiler supports, for
/// `fn:element-available`.
pub(crate) const XSLT_INSTRUCTIONS: &[&str] = &[
    "assert",
    "evaluate",
    "record",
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
        crate::xslt::eval::static_call(name, args, ctx, &|_, _, _| false)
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

/// The static context of a static expression on `el`. The elements
/// around it are not compiled yet, so that `state` does not have their
/// `xpath-default-namespace`.
fn use_when_context(
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
) -> StaticContext {
    let mut sc = build_static_context(el, view, state);
    let doc = view.document();
    let mut next = Some(el);
    while let Some(el) = next {
        let xsl = view.node_name(el).is_some_and(|q| q.uri() == XSL_NS);
        let uri = match xsl {
            true => doc.attribute(el, "xpath-default-namespace"),
            false => doc.attribute(el, (XSL_NS, "xpath-default-namespace")),
        };
        if let Some(uri) = uri {
            sc.set_default_element_namespace(&uri);
            break;
        }
        next = view.parent(el);
    }
    sc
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
    let sc = use_when_context(el, view, state);
    let mut ctx = DynamicContext::new(
        crate::xdm::DocSet::new().with_strings(view.document().strings()),
    )
    .with_static(sc);
    // Static evaluation starts a fresh context outside runtime limits.
    ctx.transform_depth = crate::xpath::eval::transform::MAX_DEPTH;
    for (name, value) in state.statics.iter() {
        ctx.bind_var(name.clone(), value.clone());
    }
    parse_nested(raw, state.max_nesting)?.evaluate_with_host(&ctx, &StaticHost)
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
pub(super) fn forwards_compatible(
    el: NodeId,
    view: &TreeView<'_, '_>,
) -> bool {
    effective_version(el, view).is_some_and(|v| v > 4.0)
}

/// The version in force on `el` (§3.9).
fn effective_version(el: NodeId, view: &TreeView<'_, '_>) -> Option<f64> {
    let doc = view.document();
    let mut cur = Some(el);
    while let Some(n) = cur {
        let version = match view.node_name(n) {
            // The version of xsl:output is that of the output.
            Some(q) if q.uri() == XSL_NS && q.local_name() != "output" => {
                doc.attribute(n, "version")
            }
            Some(q) if q.uri() == XSL_NS => None,
            Some(_) => doc.attribute(n, (XSL_NS, "version")),
            None => None,
        };
        if let Some(v) = version {
            return v.trim().parse::<f64>().ok();
        }
        cur = view.parent(n);
    }
    None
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
        let raw_match =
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
            pattern: pattern(&raw_match, child, view, &rst)?,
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
        id: 0,
        precedence: 0,
        declared_type: declared_type(doc, el)?,
        initial: xpath(&initial, el, view, state)?,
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
                doc.attribute(child, name)
                    .map(|s| xpath(&s, child, view, &st))
                    .transpose()
            };
            let (for_each_item, for_each_source) =
                (expr("for-each-item")?, expr("for-each-source")?);
            if for_each_item.is_some() && for_each_source.is_some() {
                return Err(Error::new(
                    ErrorCode::Xtse3195,
                    "both for-each-item and for-each-source",
                ));
            }
            let validation = source_validation(child, view, &st)?;
            if for_each_source.is_none()
                && validation != ValidationSpec::default()
            {
                return Err(Error::new(
                    ErrorCode::Xtse0020,
                    "validation without for-each-source",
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
                keys.push(MergeKey {
                    value: compile_branch(k, "select", view, &kst, &ksc)
                        .map_err(|e| {
                            Error::new(
                                ErrorCode::Xtse3200,
                                e.detail().to_string(),
                            )
                        })?,
                    order: OrderSpec::compile(doc, k)?,
                });
            }
            if keys.is_empty() {
                return Err(misplaced(
                    "xsl:merge-source without xsl:merge-key",
                ));
            }
            sources.push(MergeSource {
                accumulators: applicable(child, view)?,
                validation,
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
    names
        .iter()
        .enumerate()
        .any(|(i, n)| names[..i].iter().any(|m| m.as_name() == n.as_name()))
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
        select: xpath(&raw, el, view, state)?,
        static_ctx: sc.clone(),
    }])
}

/// Compiles the `xsl:sort` children of `el`, and the rest of it.
fn sorted_body(
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
) -> Result<(Vec<SortKey>, Vec<Instruction>)> {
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
            let sst = update_state(child, view, state, true)?;

            sorts.push(compile_sort(child, view, &sst, sorts.is_empty())?);
            continue;
        }
        if let Some(i) = compile_node(child, view, state)? {
            body.push(i);
        }
    }
    Ok((sorts, body))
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
    let separator = || {
        doc.attribute(el, "separator")
            .map(|s| avt(&s, el, view, &state))
            .transpose()
    };
    let instr = match local {
        "text" | "value-of" => {
            let select = doc
                .attribute(el, "select")
                .map(|s| xpath(&s, el, view, &state))
                .transpose()?;
            let separator = separator()?;
            let body = if select.is_none() {
                compile_body(el, view, &state)?
            } else {
                Vec::new()
            };
            if local == "text"
                && doc.attribute(el, "cdata").is_none()
                && doc.attribute(el, "disable-output-escaping").is_none()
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
            Instruction::ValueOf {
                cdata: doc
                    .attribute(el, "cdata")
                    .map(|s| avt(&s, el, view, &state))
                    .transpose()?,
                disable_escaping: flag(
                    doc.attribute(el, "disable-output-escaping"),
                    false,
                )?,
                select,
                body,
                separator,
                static_ctx: sc,
            }
        }
        "apply-templates" => {
            let select = doc
                .attribute(el, "select")
                .map(|s| xpath(&s, el, view, &state))
                .transpose()?;
            let modes = parse_modes(
                &state.default_mode,
                doc.attribute(el, "mode"),
                el,
                view,
            )?;
            let mode = modes.into_iter().next().unwrap_or(ModeName::Default);
            state.mode(&mode);
            let (sorts, with_params) =
                compile_sorts_and_params(el, view, &state)?;
            Instruction::ApplyTemplates {
                separator: separator()?,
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
            if !state.original(&name)? {
                state.refer(Kind::Template, &name, 0, false);
                state.calls.borrow_mut().push(Call {
                    name: name.clone(),
                    params: with_params
                        .iter()
                        .filter(|p| !p.tunnel)
                        .map(|p| p.name.clone())
                        .collect(),
                    old: effective_version(el, view).is_some_and(|v| v < 2.0),
                });
            }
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
            let select = xpath(&raw_sel, el, view, &state)?;
            let (sorts, body) = sorted_body(el, view, &state)?;
            Instruction::ForEach {
                select,
                separator: separator()?,
                sorts,
                body,
                static_ctx: sc,
            }
        }
        "if" => {
            let raw_test = doc.attribute(el, "test").ok_or_else(|| {
                Error::new(ErrorCode::Xtse0010, "xsl:if missing 'test'")
            })?;
            let test = xpath(&raw_test, el, view, &state)?;
            let body = compile_branch(el, "then", view, &state, &sc)?;
            if let Some(raw) = doc.attribute(el, "else") {
                let otherwise = vec![Instruction::Sequence {
                    select: xpath(&raw, el, view, &state)?,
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
                Some(xpath(&raw, el, view, &state)?)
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
                        let test = xpath(&raw, child, view, &cst)?;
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
            let use_attribute_sets = attribute_sets(
                doc.attribute(el, "use-attribute-sets"),
                el,
                view,
                &state,
            )?;
            let validation = parse_validation_spec(el, true, view, &state)?;
            Instruction::Copy {
                select: doc
                    .attribute(el, "select")
                    .map(|raw| xpath(&raw, el, view, &state))
                    .transpose()?,
                use_attribute_sets,
                validation,
                body: element_body(el, view, &state, "inherit-namespaces")?,
                namespaces: flag(doc.attribute(el, "copy-namespaces"), true)?,
                static_ctx: sc,
            }
        }
        "copy-of" => {
            let raw_sel = doc.attribute(el, "select").ok_or_else(|| {
                Error::new(ErrorCode::Xtse0010, "xsl:copy-of missing 'select'")
            })?;
            let validation = parse_validation_spec(el, true, view, &state)?;
            Instruction::CopyOf {
                select: xpath(&raw_sel, el, view, &state)?,
                namespaces: flag(doc.attribute(el, "copy-namespaces"), true)?,
                accumulators: flag(
                    doc.attribute(el, "copy-accumulators"),
                    false,
                )?,
                validation,
                static_ctx: sc,
            }
        }
        "element" => {
            let raw_name = doc.attribute(el, "name").ok_or_else(|| {
                Error::new(ErrorCode::Xtse0010, "xsl:element missing 'name'")
            })?;
            let namespace = doc
                .attribute(el, "namespace")
                .map(|s| avt(&s, el, view, &state))
                .transpose()?;
            let use_attribute_sets = attribute_sets(
                doc.attribute(el, "use-attribute-sets"),
                el,
                view,
                &state,
            )?;
            let validation = parse_validation_spec(el, true, view, &state)?;
            Instruction::Element {
                default_ns: view
                    .namespace_nodes(el)
                    .iter()
                    .find(|ns| ns.prefix().is_none())
                    .map_or("", |ns| ns.uri())
                    .into(),
                name: avt(&raw_name, el, view, &state)?,
                namespace,
                use_attribute_sets,
                validation,
                body: element_body(el, view, &state, "inherit-namespaces")?,
                static_ctx: sc,
            }
        }
        "attribute" => {
            let raw_name = doc.attribute(el, "name").ok_or_else(|| {
                Error::new(ErrorCode::Xtse0010, "xsl:attribute missing 'name'")
            })?;
            let namespace = doc
                .attribute(el, "namespace")
                .map(|s| avt(&s, el, view, &state))
                .transpose()?;
            let select = doc
                .attribute(el, "select")
                .map(|s| xpath(&s, el, view, &state))
                .transpose()?;
            let body = if select.is_none() {
                compile_body(el, view, &state)?
            } else {
                Vec::new()
            };
            let validation = parse_validation_spec(el, true, view, &state)?;
            let complex = validation.type_name.as_ref().is_some_and(|t| {
                let (uri, local) =
                    (t.as_name().uri(), t.as_name().local_name());
                if uri == "http://www.w3.org/2001/XMLSchema" {
                    return matches!(local, "anyType" | "untyped");
                }
                let schema = state.schema.as_deref();
                schema.is_some_and(|s| s.simple_type_id(uri, local).is_none())
            });
            if complex {
                return Err(Error::new(
                    ErrorCode::Xtse1530,
                    "the type of an attribute is a complex type",
                ));
            }
            Instruction::Attribute {
                separator: separator()?,
                name: avt(&raw_name, el, view, &state)?,
                namespace,
                select,
                validation,
                body,
                static_ctx: sc,
            }
        }
        "comment" => {
            let select = doc
                .attribute(el, "select")
                .map(|s| xpath(&s, el, view, &state))
                .transpose()?;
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
            let select = doc
                .attribute(el, "select")
                .map(|s| xpath(&s, el, view, &state))
                .transpose()?;
            let body = if select.is_none() {
                compile_body(el, view, &state)?
            } else {
                Vec::new()
            };
            Instruction::ProcessingInstruction {
                name: avt(&raw_name, el, view, &state)?,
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
                    select: xpath(&raw, el, view, &state)?,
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
            Some(raw) => Instruction::Sequence {
                select: xpath(&raw, el, view, &state)?,
                static_ctx: sc,
            },
            None => Instruction::SequenceBody(compile_body(el, view, &state)?),
        },
        "for-each-group" => {
            let raw_sel = doc.attribute(el, "select").ok_or_else(|| {
                Error::new(
                    ErrorCode::Xtse0010,
                    "xsl:for-each-group missing 'select'",
                )
            })?;
            let select = xpath(&raw_sel, el, view, &state)?;
            let gb = doc.attribute(el, "group-by");
            let ga = doc.attribute(el, "group-adjacent");
            let gs = doc.attribute(el, "group-starting-with");
            let ge = doc.attribute(el, "group-ending-with");
            let split = doc.attribute(el, "split-when");
            let count = [&gb, &ga, &gs, &ge, &split]
                .map(Option::is_some)
                .into_iter()
                .filter(|b| *b)
                .count();
            if count != 1 {
                return Err(Error::new(
                    ErrorCode::Xtse1080,
                    "xsl:for-each-group requires exactly one grouping attribute",
                ));
            }
            let composite = match doc.attribute(el, "composite") {
                Some(v) => parse_xsl_bool(&v, "composite")?,
                None => false,
            };
            let collation = doc
                .attribute(el, "collation")
                .map(|v| avt(&v, el, view, &state))
                .transpose()?;
            if (doc.attribute(el, "composite").is_some()
                || collation.is_some())
                && gb.is_none()
                && ga.is_none()
            {
                return Err(Error::new(
                    ErrorCode::Xtse1090,
                    "collation or composite without a grouping key",
                ));
            }
            for pattern in gs.iter().chain(&ge) {
                check_group_pattern(pattern)?;
            }
            let spec = if let Some(s) = split {
                GroupSpec::SplitWhen(xpath(&s, el, view, &state)?)
            } else if let Some(s) = gb {
                GroupSpec::GroupBy(xpath(&s, el, view, &state)?)
            } else if let Some(s) = ga {
                GroupSpec::GroupAdjacent(xpath(&s, el, view, &state)?)
            } else if let Some(s) = gs {
                GroupSpec::GroupStartingWith(pattern(&s, el, view, &state)?)
            } else {
                GroupSpec::GroupEndingWith(pattern(
                    &ge.unwrap(),
                    el,
                    view,
                    &state,
                )?)
            };
            let mut sorts = Vec::new();
            let mut body = Vec::new();
            for child in view.children(el) {
                if is_xsl_element(child, view, "sort") {
                    let sst = update_state(child, view, &state, true)?;

                    sorts.push(compile_sort(
                        child,
                        view,
                        &sst,
                        sorts.is_empty(),
                    )?);
                    continue;
                }
                if let Some(i) = compile_node(child, view, &state)? {
                    body.push(i);
                }
            }
            Instruction::ForEachGroup {
                select,
                spec,
                composite,
                collation,
                sorts,
                body,
                static_ctx: sc,
            }
        }
        "number" => {
            for a in ["count", "from"] {
                if let Some(p) = doc.attribute(el, a) {
                    check_group_pattern(&p)?;
                }
            }
            let value = doc
                .attribute(el, "value")
                .map(|s| xpath(&s, el, view, &state))
                .transpose()?;
            let count = doc
                .attribute(el, "count")
                .map(|s| pattern(&s, el, view, &state))
                .transpose()?;
            let from = doc
                .attribute(el, "from")
                .map(|s| pattern(&s, el, view, &state))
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
            let select = doc
                .attribute(el, "select")
                .map(|s| xpath(&s, el, view, &state))
                .transpose()?;
            let start_at = doc
                .attribute(el, "start-at")
                .map(|s| {
                    if !s.contains('{') {
                        parse_starts(&s, ErrorCode::Xtse0020)?;
                    }
                    avt(&s, el, view, &state)
                })
                .transpose()?;
            let grouping = match (
                doc.attribute(el, "grouping-size"),
                doc.attribute(el, "grouping-separator"),
            ) {
                (Some(size), Some(sep)) => Some((
                    avt(&size, el, view, &state)?,
                    avt(&sep, el, view, &state)?,
                )),
                _ => None,
            };
            if let Some(lang) =
                doc.attribute(el, "lang").filter(|s| !s.contains('{'))
            {
                super::number::check_language(&lang, ErrorCode::Xtse0020)?;
            }
            let template = |name: &str| {
                doc.attribute(el, name)
                    .map(|s| avt(&s, el, view, &state))
                    .transpose()
            };
            Instruction::Number {
                select,
                start_at,
                grouping,
                lang: template("lang")?,
                ordinal: template("ordinal")?,
                value,
                count,
                from,
                level,
                format: avt(&fmt_raw, el, view, &state)?,
                static_ctx: sc,
            }
        }
        "apply-imports" => {
            let (_, with_params) = compile_sorts_and_params(el, view, &state)?;
            Instruction::ApplyImports {
                with_params,
                implicit: effective_version(el, view)
                    .is_some_and(|v| v >= 4.0),
                static_ctx: sc,
            }
        }
        "next-match" => {
            let (_, with_params) = compile_sorts_and_params(el, view, &state)?;
            Instruction::NextMatch {
                with_params,
                implicit: effective_version(el, view)
                    .is_some_and(|v| v >= 4.0),
                static_ctx: sc,
            }
        }
        "try" => {
            let mut body = Vec::new();
            let mut catches = Vec::new();
            if let Some(raw) = doc.attribute(el, "select") {
                body.push(Instruction::Sequence {
                    select: xpath(&raw, el, view, &state)?,
                    static_ctx: sc.clone(),
                });
            }
            for child in view.children(el) {
                if is_xsl_element(child, view, "catch") {
                    let cst = update_state(child, view, &state, true)?;
                    let csc = build_static_context(child, view, &cst);
                    let raw_errs = doc
                        .attribute(child, "errors")
                        .unwrap_or_else(|| "*".into());
                    let errors = raw_errs
                        .split_ascii_whitespace()
                        .map(|t| {
                            NameToken::parse(t, &|prefix| {
                                token_prefix(prefix, child, view)
                            })
                        })
                        .collect::<Result<Vec<_>>>()?;
                    let mut cst = cst;
                    cst.in_catch = true;
                    let cbody =
                        compile_branch(child, "select", view, &cst, &csc)?;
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
            let select = doc
                .attribute(el, "select")
                .map(|s| xpath(&s, el, view, &state))
                .transpose()?;
            let body = compile_body(el, view, &state)?;
            let term_raw =
                doc.attribute(el, "terminate").unwrap_or_else(|| "no".into());
            Instruction::Message {
                select,
                body,
                terminate: avt(&term_raw, el, view, &state)?,
                error_code: doc
                    .attribute(el, "error-code")
                    .map(|v| avt(&v, el, view, &state))
                    .transpose()?,
                static_ctx: sc,
            }
        }
        "assert" => {
            let raw = doc.attribute(el, "test").unwrap_or_default();
            let test = xpath(&raw, el, view, &state)?;
            let select = doc
                .attribute(el, "select")
                .map(|s| xpath(&s, el, view, &state))
                .transpose()?;
            let body = compile_body(el, view, &state)?;
            let code = doc.attribute(el, "error-code").unwrap_or_else(|| {
                "Q{{http://www.w3.org/2005/xqt-errors}}XTMM9001".into()
            });
            Instruction::Assert {
                test,
                message: Box::new(Instruction::Message {
                    select,
                    body,
                    terminate: ValueTemplate::parse("yes")?,
                    error_code: Some(avt(&code, el, view, &state)?),
                    static_ctx: sc.clone(),
                }),
                static_ctx: sc,
            }
        }
        "evaluate" => {
            let expr = |name: &str| {
                doc.attribute(el, name)
                    .map(|s| xpath(&s, el, view, &state))
                    .transpose()
            };
            let Some(target) = expr("xpath")? else {
                return Err(Error::new(
                    ErrorCode::Xtse0010,
                    "xsl:evaluate missing 'xpath'",
                ));
            };
            let template = |name: &str| {
                doc.attribute(el, name)
                    .map(|s| avt(&s, el, view, &state))
                    .transpose()
            };
            Instruction::Evaluate(Box::new(EvaluateSpec {
                target,
                ty: declared_type(doc, el)?,
                base_uri: template("base-uri")?,
                with_params: expr("with-params")?,
                context_item: expr("context-item")?,
                namespaces: expr("namespace-context")?,
                trusted: template("trusted")?,
                schema_aware: template("schema-aware")?,
                params: compile_sorts_and_params(el, view, &state)?.1,
                static_ctx: sc,
            }))
        }
        "record" => {
            let mut body = Vec::new();
            let mut duplicates = None;
            for attr in view.attributes(el) {
                let Some(aname) = view.node_name(attr) else { continue };
                if aname.uri() == XSL_NS && aname.local_name() == "duplicates"
                {
                    let raw = view.string_value(attr);
                    duplicates = Some(xpath(&raw, el, view, &state)?);
                    continue;
                }
                if !aname.uri().is_empty() {
                    continue;
                }
                let raw_key = aname.local_name();
                let key_name = raw_key.strip_prefix('_').unwrap_or(raw_key);
                let val_src = view.string_value(attr);
                let select = xpath(&val_src, el, view, &state)?;
                body.push(Instruction::MapEntry {
                    key: Expr::Literal(crate::xdm::Atomic::string(key_name)),
                    value: vec![Instruction::Sequence {
                        select,
                        static_ctx: sc.clone(),
                    }],
                    static_ctx: sc.clone(),
                });
            }
            body.extend(compile_body(el, view, &state)?);
            Instruction::Map { body, duplicates, static_ctx: sc }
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
                        matching = compile_branch(
                            child,
                            "select",
                            view,
                            &cst,
                            &build_static_context(child, view, &cst),
                        )?;
                    }
                    "non-matching-substring" => {
                        non_matching = compile_branch(
                            child,
                            "select",
                            view,
                            &cst,
                            &build_static_context(child, view, &cst),
                        )?;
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
                select: xpath(&raw_sel, el, view, &state)?,
                regex: avt(&raw_regex, el, view, &state)?,
                flags: avt(&flags_raw, el, view, &state)?,
                matching,
                non_matching,
                static_ctx: sc,
            }
        }
        "result-document" => {
            let raw_href = doc.attribute(el, "href").unwrap_or_default();
            let mut params = Vec::new();
            for a in view.attributes(el) {
                let Some(an) = view.node_name(a) else { continue };
                let key = an.local_name();
                if an.uri().is_empty()
                    && (OUTPUT_VALUES.contains(&key)
                        || matches!(
                            key,
                            "output-version"
                                | "cdata-section-elements"
                                | "suppress-indentation"
                        ))
                {
                    let template =
                        avt(&view.string_value(a), el, view, &state)?;
                    if template.is_literal() && OUTPUT_VALUES.contains(&key) {
                        output_value(key, &view.string_value(a))?;
                    }
                    params.push((key.into(), template));
                }
            }
            let validation = parse_validation_spec(el, true, view, &state)?;
            Instruction::ResultDocument {
                href: avt(&raw_href, el, view, &state)?,
                format: doc
                    .attribute(el, "format")
                    .map(|v| avt(&v, el, view, &state))
                    .transpose()?,
                params,
                use_maps: parse_qname_list(
                    doc.attribute(el, "use-character-maps"),
                    el,
                    view,
                )?,
                validation,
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

                    sorts.push(compile_sort(
                        child,
                        view,
                        &sst,
                        sorts.is_empty(),
                    )?);
                } else if let Some(i) = compile_node(child, view, &state)? {
                    body.push(i);
                }
            }
            let select = doc
                .attribute(el, "select")
                .map(|s| xpath(&s, el, view, &state))
                .transpose()?;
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
                .map(|s| xpath(&s, el, view, &state))
                .transpose()?,
            static_ctx: sc,
        },
        "map-entry" => {
            let raw = doc.attribute(el, "key").ok_or_else(|| {
                Error::new(ErrorCode::Xtse0010, "xsl:map-entry missing 'key'")
            })?;
            Instruction::MapEntry {
                key: xpath(&raw, el, view, &state)?,
                value: compile_branch(el, "select", view, &state, &sc)?,
                static_ctx: sc,
            }
        }
        "array" => match doc.attribute(el, "for-each") {
            None => Instruction::Array(compile_branch(
                el, "select", view, &state, &sc,
            )?),
            Some(raw) => {
                let (sorts, mut body) = sorted_body(el, view, &state)?;
                if let Some(raw) = doc.attribute(el, "select") {
                    if !body.is_empty() {
                        return Err(Error::new(
                            ErrorCode::Xtse0010,
                            "xsl:array has both 'select' and content",
                        ));
                    }
                    body.push(Instruction::Sequence {
                        select: xpath(&raw, el, view, &state)?,
                        static_ctx: sc.clone(),
                    });
                }
                Instruction::Array(vec![Instruction::ForEach {
                    select: xpath(&raw, el, view, &state)?,
                    separator: None,
                    sorts,
                    body: vec![Instruction::ArrayMember { body, each: true }],
                    static_ctx: sc,
                }])
            }
        },
        "array-member" => Instruction::ArrayMember {
            body: compile_branch(el, "select", view, &state, &sc)?,
            each: false,
        },
        "document" => {
            let validation = parse_validation_spec(el, true, view, &state)?;
            Instruction::Document(compile_body(el, view, &state)?, validation)
        }
        "source-document" => {
            let href = doc.attribute(el, "href").ok_or_else(|| {
                Error::new(
                    ErrorCode::Xtse0010,
                    "xsl:source-document missing 'href'",
                )
            })?;
            let body = compile_body(el, view, &state)?;
            if flag(doc.attribute(el, "streamable"), false)? {
                super::stream::check(&body, &mut |name| {
                    state.streamed_sets.borrow_mut().insert(Symbol::new(
                        Kind::AttributeSet,
                        name,
                        0,
                    ));
                })?;
            }
            let validation = source_validation(el, view, &state)?;
            Instruction::SourceDocument {
                accumulators: applicable(el, view)?,
                href: avt(&href, el, view, &state)?,
                validation,
                body,
                static_ctx: sc,
            }
        }
        "namespace" => {
            let name = doc.attribute(el, "name").ok_or_else(|| {
                Error::new(ErrorCode::Xtse0010, "xsl:namespace missing 'name'")
            })?;
            Instruction::Namespace {
                name: avt(&name, el, view, &state)?,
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
                    let p = compile_param(child, view, &pst, &psc)?;
                    // Without a default, () must be of the type.
                    if p.default.is_none() && needs_value(doc, child) {
                        return Err(Error::new(
                            ErrorCode::Xtse3520,
                            "a parameter of xsl:iterate needs a value",
                        ));
                    }
                    params.push(p);
                } else if is_xsl_element(child, view, "on-completion") {
                    let cst = update_state(child, view, &state, true)?;
                    let csc = build_static_context(child, view, &cst);
                    on_completion = Some(
                        compile_branch(child, "select", view, &cst, &csc)
                            .map_err(both_select_and_content)?,
                    );
                } else if view.kind(child) == Some(XdmNodeKind::Text) {
                    let text = view.string_value(child);
                    if let Some(i) =
                        compile_text(text, child, el, view, &inner)?
                    {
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
                select: xpath(&raw, el, view, &state)?,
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
                select: xpath(&view.string_value(el), el, view, &state)?,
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
        // Its fallbacks stand in for an instruction of a later version
        // (§3.10).
        other if forwards_compatible(el, view) => {
            let fallbacks: Vec<_> = view
                .children(el)
                .into_iter()
                .filter(|&c| is_xsl_element(c, view, "fallback"))
                .collect();
            if fallbacks.is_empty() {
                return Err(Error::new(
                    ErrorCode::Xtse0010,
                    format!("xsl:{other} is unknown and has no xsl:fallback"),
                ));
            }
            let mut body = Vec::new();
            for child in fallbacks {
                body.extend(compile_body(child, view, &state)?);
            }
            Instruction::SequenceBody(body)
        }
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
        if apply && is_xsl_element(child, view, "sort") {
            sorts.push(compile_sort(child, view, &cst, sorts.is_empty())?);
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

/// A pattern cannot use the current group (XTSE1060, XTSE1070).
fn check_group_pattern(pattern: &str) -> Result<()> {
    use crate::xpath::lexer::{TokenKind, tokenize};
    let Ok(tokens) = tokenize(pattern) else { return Ok(()) };
    for w in tokens.windows(2) {
        if w[1].kind != TokenKind::LParen {
            continue;
        }
        let TokenKind::Name(name) = &w[0].kind else { continue };
        let code = match name.strip_prefix("fn:").unwrap_or(name) {
            "current-group" => ErrorCode::Xtse1060,
            "current-grouping-key" => ErrorCode::Xtse1070,
            "current-merge-group" => ErrorCode::Xtse3470,
            "current-merge-key" | "current-merge-key-array" => {
                ErrorCode::Xtse3500
            }
            "current-output-uri" => ErrorCode::Xtde1370,
            _ => continue,
        };
        return Err(Error::new(code, format!("{name}() in a pattern")));
    }
    Ok(())
}

fn compile_sort(
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
    first: bool,
) -> Result<SortKey> {
    let doc = view.document();
    let sc = build_static_context(el, view, state);
    let select = doc.attribute(el, "select").is_some();
    if select && has_content(el, view) {
        return Err(Error::new(
            ErrorCode::Xtse1015,
            "xsl:sort has both select and content",
        ));
    }
    if let Some(stable) = doc.attribute(el, "stable") {
        if !first {
            return Err(Error::new(
                ErrorCode::Xtse1017,
                "only the first xsl:sort can have 'stable'",
            ));
        }
        if !stable.contains('{') {
            parse_xsl_bool(&stable, "stable")?;
        }
    }
    let value = if select || has_content(el, view) {
        compile_branch(el, "select", view, state, &sc)?
    } else {
        vec![Instruction::Sequence {
            select: Expr::ContextItem,
            static_ctx: sc.clone(),
        }]
    };
    Ok(SortKey { value, order: OrderSpec::compile(doc, el)?, static_ctx: sc })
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
    let match_pattern = pattern(&raw_match, el, view, state)?;
    let body = compile_body(el, view, state)?;
    let use_expr = match (doc.attribute(el, "use"), body.is_empty()) {
        (Some(raw), true) => VarValue::Select(xpath(&raw, el, view, state)?),
        (None, false) => VarValue::Sequence(body, None),
        _ => {
            return Err(Error::new(
                ErrorCode::Xtse1205,
                "key requires exactly one of use or content",
            ));
        }
    };
    let collation = match doc.attribute(el, "collation") {
        Some(raw) => {
            let mut known = sc.clone();
            known.set_default_collation(&raw).map_err(|e| {
                Error::new(ErrorCode::Xtse1210, e.detail().to_string())
            })?;
            known.default_collation().into()
        }
        None => sc.default_collation().into(),
    };
    let composite = doc
        .attribute(el, "composite")
        .map(|v| parse_xsl_bool(&v, "composite"))
        .transpose()?
        .unwrap_or(false);
    Ok(KeyDecl {
        name,
        match_pattern,
        use_expr,
        composite,
        collation,
        static_ctx: sc.clone(),
    })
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
    if name.as_name().uri().is_empty()
        && doc
            .attribute(el, "visibility")
            .is_some_and(|v| v.trim() != "private")
    {
        return Err(Error::new(
            ErrorCode::Xtse0740,
            "a function in no namespace must be private",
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
    if params.is_empty()
        && doc
            .attribute(el, "streamability")
            .is_some_and(|s| s.trim() != "unclassified")
    {
        return Err(Error::new(
            ErrorCode::Xtse3155,
            "a streamable function needs a first parameter",
        ));
    }
    let cache = match doc.attribute(el, "cache") {
        Some(v) => parse_xsl_bool(&v, "cache")?,
        None => false,
    };
    Ok(FunctionDecl {
        cache,
        result_type: declared_type(doc, el)?,
        visibility: declared_visibility(
            el,
            view,
            &[
                Visibility::Public,
                Visibility::Private,
                Visibility::Final,
                Visibility::Abstract,
            ],
        )?,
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

fn parse_validation(raw: &str) -> Result<Validation> {
    match raw.trim() {
        "strict" => Ok(Validation::Strict),
        "lax" => Ok(Validation::Lax),
        "preserve" => Ok(Validation::Preserve),
        "strip" => Ok(Validation::Strip),
        _ => Err(Error::new(
            ErrorCode::Xtse0020,
            format!("invalid validation mode '{raw}'"),
        )),
    }
}

/// The validation of xsl:source-document and xsl:merge-source, on
/// which `default-validation` has no effect (XSLT 4.0 §25.1).
fn source_validation(
    el: NodeId,
    view: &TreeView<'_, '_>,
    state: &CompileState,
) -> Result<ValidationSpec> {
    let state = CompileState { default_validation: None, ..state.clone() };
    parse_validation_spec(el, true, view, &state)
}

fn parse_validation_spec(
    el: NodeId,
    is_xsl: bool,
    view: &TreeView<'_, '_>,
    state: &CompileState,
) -> Result<ValidationSpec> {
    let doc = view.document();
    let attr = |name: &str| {
        if is_xsl {
            doc.attribute(el, name)
        } else {
            doc.attribute(el, (XSL_NS, name))
        }
    };
    let val_attr = attr("validation");
    let type_attr = attr("type");
    if val_attr.is_some() && type_attr.is_some() {
        return Err(Error::new(
            ErrorCode::Xtse1505,
            "cannot specify both 'validation' and 'type'",
        ));
    }
    let validation = match val_attr {
        Some(v) => Some(parse_validation(&v)?),
        None if type_attr.is_none() => state.default_validation,
        None => None,
    };
    let type_name = match type_attr {
        Some(raw) => {
            let name = type_name(&raw, el, view, state)
                .map_err(|e| Error::new(ErrorCode::Xtse1520, e.to_string()))?;
            let n = name.as_name();
            let builtin = n.uri() == "http://www.w3.org/2001/XMLSchema"
                && (crate::xpath::eval::atomic_type_named(n.local_name())
                    || matches!(
                        n.local_name(),
                        "anyType" | "anySimpleType" | "untyped"
                    ));
            let in_schema = state
                .schema
                .as_deref()
                .is_some_and(|s| s.has_type(n.uri(), n.local_name()));
            if !builtin && !in_schema {
                return Err(Error::new(
                    ErrorCode::Xtse1520,
                    format!("unknown schema type {}", n.local_name()),
                ));
            }
            Some(name)
        }
        None => None,
    };
    Ok(ValidationSpec { validation, type_name })
}

#[cfg(feature = "xml")]
fn schema_target_namespace(bytes: &[u8]) -> Option<String> {
    let strings =
        exi::strings::GlobalStrings::new(exi::strings::GlobalConfig::new())
            .ok()?;
    let doc = Document::parse_xml(&strings, bytes).ok()?;
    let root = doc.root()?;
    doc.attribute(root, "targetNamespace")
}

#[cfg(feature = "xml")]
fn serialize_subtree(doc: &Document<'_>, el: NodeId) -> Result<Vec<u8>> {
    let mut w = exi::xml::XmlWriter::new(
        Vec::new(),
        exi::xml::XmlWriterConfig::new()
            .prefixes(exi::xml::PrefixPolicy::FromEvents),
    );
    doc.write_subtree(el, &mut w)?;
    w.end_document()?;
    Ok(w.into_sink())
}

#[cfg(feature = "xml")]
const BUILTIN_XML_XSD: &[u8] = br#"<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema" targetNamespace="http://www.w3.org/XML/1998/namespace">
  <xs:attribute name="lang">
    <xs:simpleType>
      <xs:union memberTypes="xs:language">
        <xs:simpleType>
          <xs:restriction base="xs:string">
            <xs:enumeration value=""/>
          </xs:restriction>
        </xs:simpleType>
      </xs:union>
    </xs:simpleType>
  </xs:attribute>
  <xs:attribute name="space">
    <xs:simpleType>
      <xs:restriction base="xs:NCName">
        <xs:enumeration value="default"/>
        <xs:enumeration value="preserve"/>
      </xs:restriction>
    </xs:simpleType>
  </xs:attribute>
  <xs:attribute name="base" type="xs:anyURI"/>
  <xs:attribute name="id" type="xs:ID"/>
</xs:schema>"#;

#[cfg(feature = "xml")]
fn compile_schemas(
    docs: &[(Box<str>, Vec<u8>)],
    roots: &[Box<str>],
    extra: &[(Box<str>, Vec<u8>)],
) -> Result<exi::grammar::GrammarSet> {
    const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
    let mut compiler = exi::xsd::XsdCompiler::new();
    let mut has_xml = false;
    for (uri, bytes) in docs {
        if schema_target_namespace(bytes).as_deref() == Some(XML_NS) {
            has_xml = true;
        }
        compiler = compiler.document(uri, bytes);
    }
    for (uri, bytes) in extra {
        if !docs.iter().any(|(u, _)| u == uri) {
            if schema_target_namespace(bytes).as_deref() == Some(XML_NS) {
                has_xml = true;
            }
            compiler = compiler.document(uri, bytes);
        }
    }
    let mut root_refs: Vec<&str> = roots.iter().map(Box::as_ref).collect();
    if !has_xml {
        compiler = compiler.document("__builtin_xml.xsd", BUILTIN_XML_XSD);
        root_refs.push("__builtin_xml.xsd");
    }
    compiler
        .compile_documents(root_refs)
        .map_err(|e| Error::new(ErrorCode::Xtse0210, e.to_string()))
}

impl<'r, 'g> ModuleCompiler<'r, 'g> {
    fn collect_schema(
        &mut self,
        el: NodeId,
        view: &TreeView<'_, '_>,
        state: &CompileState,
        base_uri: Option<&str>,
    ) -> Result<()> {
        #[cfg(not(feature = "xml"))]
        {
            let _ = (el, view, state, base_uri);
            return Err(Error::new(
                ErrorCode::Xtse1650,
                "schema import requires feature xml",
            ));
        }
        #[cfg(feature = "xml")]
        {
            const XS_NS: &str = "http://www.w3.org/2001/XMLSchema";
            let doc = view.document();
            let loc = doc.attribute(el, "schema-location");
            let ns = doc.attribute(el, "namespace");
            let inline = view.children(el).into_iter().find(|&c| {
                view.node_name(c).is_some_and(|n| {
                    n.uri() == XS_NS && n.local_name() == "schema"
                })
            });
            if loc.is_some() && inline.is_some() {
                return Err(Error::new(
                    ErrorCode::Xtse0215,
                    "xsl:import-schema cannot have both schema-location and inline xs:schema",
                ));
            }
            if let Some(schema_el) = inline {
                let tns = doc
                    .attribute(schema_el, "targetNamespace")
                    .unwrap_or_default();
                if let Some(ref want) = ns {
                    if want != &tns {
                        return Err(Error::new(
                            ErrorCode::Xtse0220,
                            "schema targetNamespace does not match namespace attribute",
                        ));
                    }
                }
                let bytes = serialize_subtree(doc, schema_el)?;
                // Beside the stylesheet, so that what it includes is
                // found there.
                let id =
                    format!("__inline_schema_{}.xsd", self.schema_docs.len());
                let base = module_base(schema_el, view, state, base_uri);
                let id = schema_uri(&id, base.as_deref());
                self.schema_docs.push((id.clone(), bytes.clone()));
                self.collect_schema_refs(&id, &bytes);
                self.schema_roots.push(id);
                return Ok(());
            }
            if let Some(href) = loc {
                let base = module_base(el, view, state, base_uri);
                let norm = schema_uri(&href, base.as_deref());
                let bytes = if let Some((_, b)) = self
                    .opts
                    .schemas
                    .iter()
                    .find(|(u, _)| u == &norm || u.as_ref() == href)
                {
                    b.clone()
                } else if let Some(resolver) = self.opts.resolver {
                    let found = resolver.resolve(&href, base.as_deref())?;
                    found
                        .document
                        .to_xml()
                        .map_err(|e| {
                            Error::new(ErrorCode::Xtse0165, e.to_string())
                        })?
                        .into_bytes()
                } else {
                    return Err(Error::new(
                        ErrorCode::Xtse0165,
                        format!("cannot resolve schema-location '{href}'"),
                    ));
                };
                if let Some(ref want) = ns {
                    let tns =
                        schema_target_namespace(&bytes).unwrap_or_default();
                    if want != &tns {
                        return Err(Error::new(
                            ErrorCode::Xtse0220,
                            "schema targetNamespace does not match namespace attribute",
                        ));
                    }
                }
                if !self.schema_docs.iter().any(|(u, _)| u == &norm) {
                    self.schema_docs.push((norm.clone(), bytes.clone()));
                    self.collect_schema_refs(&norm, &bytes);
                }
                if !self.schema_roots.contains(&norm) {
                    self.schema_roots.push(norm);
                }
                return Ok(());
            }
            if let Some(want) = ns {
                if want == XS_NS {
                    return Ok(());
                }
                let mut found = false;
                for (uri, bytes) in &self.opts.schemas {
                    let tns =
                        schema_target_namespace(bytes).unwrap_or_default();
                    if tns == want {
                        found = true;
                        if !self.schema_docs.iter().any(|(u, _)| u == uri) {
                            self.schema_docs
                                .push((uri.clone(), bytes.clone()));
                            self.collect_schema_refs(uri, bytes);
                        }
                        if !self.schema_roots.contains(uri) {
                            self.schema_roots.push(uri.clone());
                        }
                    }
                }
                let uri = "__builtin_xml.xsd";
                let xml = want == "http://www.w3.org/XML/1998/namespace";
                if xml
                    && !found
                    && !self.schema_roots.iter().any(|r| **r == *uri)
                {
                    self.schema_docs
                        .push((uri.into(), BUILTIN_XML_XSD.into()));
                    self.schema_roots.push(uri.into());
                }
            }
            Ok(())
        }
    }

    #[cfg(feature = "xml")]
    fn collect_schema_refs(&mut self, base: &str, bytes: &[u8]) {
        const XS_NS: &str = "http://www.w3.org/2001/XMLSchema";
        let Ok(strings) = exi::strings::GlobalStrings::new(
            exi::strings::GlobalConfig::new(),
        ) else {
            return;
        };
        let Ok(doc) = Document::parse_xml(&strings, bytes) else {
            return;
        };
        let Some(root) = doc.root() else { return };
        let mut stack = vec![root];
        while let Some(el) = stack.pop() {
            for c in doc.children(el) {
                if doc.kind(c) == exi::dom::NodeKind::Element {
                    stack.push(c);
                }
            }
            let Some(name) = doc.name(el) else { continue };
            if name.uri() != XS_NS
                || !matches!(
                    name.local_name(),
                    "include" | "import" | "redefine"
                )
            {
                continue;
            }
            let Some(loc) = doc.attribute(el, "schemaLocation") else {
                continue;
            };
            let norm = schema_uri(&loc, Some(base));
            if self.schema_docs.iter().any(|(u, _)| u == &norm) {
                continue;
            }
            let loaded = if let Some((_, b)) = self
                .opts
                .schemas
                .iter()
                .find(|(u, _)| u == &norm || u.as_ref() == loc)
            {
                Some(b.clone())
            } else if let Some(resolver) = self.opts.resolver {
                resolver
                    .resolve(&loc, Some(base))
                    .ok()
                    .and_then(|found| found.document.to_xml().ok())
                    .map(String::into_bytes)
            } else {
                None
            };
            if let Some(sub) = loaded {
                self.schema_docs.push((norm.clone(), sub.clone()));
                self.collect_schema_refs(&norm, &sub);
            }
        }
    }
}
