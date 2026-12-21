// src/error.rs
//
// W3C XPath / XDM 4.0 errors
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Error codes and [`Error`] values for XDM, XPath, XQuery, and XSLT.
//!
//! Codes follow the W3C XPath and XQuery Functions and Operators 4.0
//! draft (`http://www.w3.org/2005/xqt-errors`). [`ErrorCode::Exi`]
//! wraps errors returned by [`exi`].

use alloc::borrow::Cow;
use alloc::boxed::Box;
use alloc::format;
use core::fmt;

/// The namespace of the W3C error codes.
const ERR_NS: &str = "http://www.w3.org/2005/xqt-errors";

/// A W3C error code or an [`exi`] error wrapper.
///
/// ```
/// use exege::ErrorCode;
/// assert_eq!(ErrorCode::Forg0001.as_str(), "FORG0001");
/// assert_eq!(ErrorCode::Forg0006.to_string(), "FORG0006");
/// assert_eq!(ErrorCode::Exi.as_str(), "EXI");
/// ```
#[non_exhaustive]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    /// `err:FORG0001`: invalid value for cast or constructor.
    Forg0001,
    /// `err:FORG0002`: invalid argument to fn:resolve-uri.
    Forg0002,
    /// `err:FONS0005`: base URI not defined in the static context.
    Fons0005,
    /// `err:FONS0004`: no namespace bound to prefix.
    Fons0004,
    /// `err:FOER0000`: unidentified error raised by `fn:error()`.
    Foer0000,
    /// `err:FORG0003`: `fn:zero-or-one` called with more than one item.
    Forg0003,
    /// `err:FORG0004`: `fn:one-or-more` called with an empty sequence.
    Forg0004,
    /// `err:FORG0005`: `fn:exactly-one` called with length != 1.
    Forg0005,
    /// `err:FORG0006`: invalid argument type.
    Forg0006,
    /// `err:FORG0008`: inconsistent date and time offsets.
    Forg0008,
    /// `err:FORG0010`: invalid IETF date.
    Forg0010,
    /// `err:FOTY0012`: atomizing a node with no typed value.
    Foty0012,
    /// `err:FOTY0013`: atomizing a function item (including a map).
    Foty0013,
    /// `err:FOTY0014`: string value of a function item.
    Foty0014,
    /// `err:FOTY0015`: function item in `fn:deep-equal`.
    Foty0015,
    /// `err:FOAP0001`: wrong number of arguments to `fn:apply`.
    Foap0001,
    /// `err:XPTY0004`: general type error.
    Xpty0004,
    /// `err:XPTY0117`: untyped value for a namespace-sensitive type.
    Xpty0117,
    /// `err:XQST0070`: reserved namespace URI.
    Xqst0070,
    /// `err:XQST0039`: duplicate function parameter.
    Xqst0039,
    /// `err:XPST0051`: unknown or invalid type name.
    Xpst0051,
    /// `err:XPTY0020`: axis context item is not a node.
    Xpty0020,
    /// `err:XPTY0019`: non-node input to a path step.
    Xpty0019,
    /// `err:XPTY0018`: mixed nodes and non-nodes in path result.
    Xpty0018,
    /// `err:XQDY0137`: duplicate key in a map constructor.
    Xqdy0137,
    /// `err:FOAR0001`: division by zero.
    Foar0001,
    /// `err:FOAR0002`: numeric overflow or underflow.
    Foar0002,
    /// `err:FODC0002`: error retrieving document via `fn:doc()`.
    Fodc0002,
    /// `err:FODC0001`: root is not a document node.
    Fodc0001,
    /// `err:FODC0005`: invalid URI for fn:doc.
    Fodc0005,
    /// `err:FODT0001`: overflow or underflow in date/time arithmetic.
    Fodt0001,
    /// `err:FODT0002`: overflow or underflow in duration arithmetic.
    Fodt0002,
    /// `err:FODT0003`: invalid timezone.
    Fodt0003,
    /// `err:FOFD1350`: missing date or time component.
    Fofd1350,
    /// `err:FOFD1340`: invalid date or time picture.
    Fofd1340,
    /// `err:FODF1310`: invalid integer picture.
    Fodf1310,
    /// `err:FODF1280`: unknown decimal format.
    Fodf1280,
    /// `err:FODF1290`: invalid decimal format in an options map.
    Fodf1290,
    /// `err:XQST0097`: invalid decimal-format property value.
    Xqst0097,
    /// `err:XQST0098`: two decimal-format properties share a character.
    Xqst0098,
    /// `err:SEPM0016`: invalid serialization parameter value.
    Sepm0016,
    /// `err:SEPM0017`: invalid serialization parameters element.
    Sepm0017,
    /// `err:SEPM0018`: a character mapped twice in a character map.
    Sepm0018,
    /// `err:SEPM0019`: a serialization parameter given twice.
    Sepm0019,
    /// `err:SENR0001`: an item that cannot be serialized.
    Senr0001,
    /// `err:SERE0020`: NaN or infinity in JSON output.
    Sere0020,
    /// `err:SERE0021`: an item JSON cannot represent.
    Sere0021,
    /// `err:SERE0022`: duplicate keys in JSON output.
    Sere0022,
    /// `err:SERE0023`: a sequence of more than one item in JSON output.
    Sere0023,
    /// `err:FOJS0001`: JSON syntax error in `fn:parse-json`.
    Fojs0001,
    /// `err:FOJS0003`: duplicate keys in JSON input.
    Fojs0003,
    /// `err:FOJS0004`: JSON validation needs a schema-aware processor.
    Fojs0004,
    /// `err:FOJS0005`: invalid JSON options.
    Fojs0005,
    /// `err:FOJS0006`: invalid XML representation of JSON.
    Fojs0006,
    /// `err:FOJS0007`: bad JSON escape sequence.
    Fojs0007,
    /// `err:FOUT1170`: invalid URI for `fn:unparsed-text`, or no
    /// resource at it.
    Fout1170,
    /// `err:FOUT1190`: cannot decode a text resource.
    Fout1190,
    /// `err:FOUT1200`: cannot detect a text resource's encoding.
    Fout1200,
    /// `err:FORX0001`: invalid regular expression flags.
    Forx0001,
    /// `err:FORX0002`: invalid regular expression syntax.
    Forx0002,
    /// `err:FORX0003`: regular expression matches a zero-length string.
    Forx0003,
    /// `err:FORX0004`: invalid replacement string in `fn:replace`.
    Forx0004,
    /// `err:FOAY0001`: array index out of bounds.
    Foay0001,
    /// `err:FOAY0002`: negative array length.
    Foay0002,
    /// `err:FOXT0001`: no suitable XSLT processor.
    Foxt0001,
    /// `err:FOXT0002`: invalid transformation options.
    Foxt0002,
    /// `err:FOXT0004`: transformation disabled.
    Foxt0004,
    /// `err:FODC0006`: string passed to `fn:parse-xml` is not XML.
    Fodc0006,
    /// `err:FOCA0002`: invalid lexical value.
    Foca0002,
    /// `err:FOCA0005`: NaN supplied as a duration factor.
    Foca0005,
    /// `err:FOCH0002`: unsupported collation.
    Foch0002,
    /// `err:FOCH0003`: unsupported Unicode normalization form.
    Foch0003,
    /// `err:FOCH0001`: invalid XML character.
    Foch0001,
    /// `err:XPST0003`: static syntax error.
    Xpst0003,
    /// `err:XPST0021`: duplicate field in a record type.
    Xpst0021,
    /// `err:XPST0008`: undeclared variable reference.
    Xpst0008,
    /// `err:XPST0017`: unknown function or wrong arity.
    Xpst0017,
    /// `err:XPST0081`: unbound namespace prefix.
    Xpst0081,
    /// `err:XPST0080`: invalid cast target.
    Xpst0080,
    /// `err:XPDY0002`: missing dynamic context item.
    Xpdy0002,
    /// `err:XPDY0050`: `treat as` sequence type check failed.
    Xpdy0050,
    /// `err:XTSE0010`: XSLT syntax or structure error.
    Xtse0010,
    /// `err:XTSE0020`: invalid attribute value on an XSLT element.
    Xtse0020,
    /// `err:XTSE0090`: attribute not allowed on an XSLT element.
    Xtse0090,
    /// `err:XTSE1300`: two decimal-format properties share a character.
    Xtse1300,
    /// `err:XTSE1040`: xsl:perform-sort with both select and content.
    Xtse1040,
    /// `err:XTSE3125`: xsl:break or xsl:on-completion with both select
    /// and content.
    Xtse3125,
    /// `err:XTSE0812`: xsl:namespace-alias names an unbound prefix.
    Xtse0812,
    /// `err:XTSE3120`: xsl:next-iteration or xsl:break not last.
    Xtse3120,
    /// `err:XTSE2200`: merge sources with different numbers of keys.
    Xtse2200,
    /// `err:XTSE3190`: two merge sources with one name.
    Xtse3190,
    /// `err:XTSE3195`: merge source with both for-each-item and
    /// for-each-source.
    Xtse3195,
    /// `err:XTSE3200`: merge key with both select and content.
    Xtse3200,
    /// `err:XTSE3350`: two accumulators with one name.
    Xtse3350,
    /// `err:XTSE3085`: a mode used in a package but not declared.
    Xtse3085,
    /// `err:XTDE2210`: merge keys that cannot be compared.
    Xtde2210,
    /// `err:XTDE2220`: merge input not in key order.
    Xtde2220,
    /// `err:XTDE3480`: current-merge-group outside xsl:merge-action.
    Xtde3480,
    /// `err:XTDE3490`: current-merge-group names no merge source.
    Xtde3490,
    /// `err:XTDE3510`: current-merge-key outside xsl:merge-action.
    Xtde3510,
    /// `err:XTDE3340`: no accumulator with that name applies.
    Xtde3340,
    /// `err:XTTE3360`: accumulator-before or -after on an item that is
    /// not a node.
    Xtte3360,
    /// `err:XTTE1020`: a sort or merge key that is not one atomic
    /// value.
    Xtte1020,
    /// `err:XTSE0580`: two parameters with one name.
    Xtse0580,
    /// `err:XTDE0050`: a required global parameter was omitted.
    Xtde0050,
    /// `err:XTDE0700`: a required parameter was omitted.
    Xtde0700,
    /// `err:XTSE0620`: a binding has both select and content.
    Xtse0620,
    /// `err:XTSE0975`: conflicting xsl:number attributes.
    Xtse0975,
    /// `err:XTDE0980`: invalid numbering value.
    Xtde0980,
    /// `err:XTTE0990`: numbering requires a context node.
    Xtte0990,
    /// `err:XTTE1000`: numbering select requires one node.
    Xtte1000,
    /// `err:XTDE0030`: invalid computed attribute value.
    Xtde0030,
    /// `err:XTTE0505`: wrong type for template result.
    Xtte0505,
    /// `err:XTTE0570`: wrong type for variable value.
    Xtte0570,
    /// `err:XTTE0590`: wrong type for template argument or context
    /// item.
    Xtte0590,
    /// `err:XTTE0600`: wrong type for parameter default.
    Xtte0600,
    /// `err:XTTE0780`: wrong type for function result.
    Xtte0780,
    /// `err:XTTE0790`: wrong type for function argument.
    Xtte0790,
    /// `err:XTTE3375`: wrong type for map constructor content.
    Xtte3375,
    /// `err:XTSE1580`: duplicate character map.
    Xtse1580,
    /// `err:XTSE1590`: unknown character map.
    Xtse1590,
    /// `err:XTSE1600`: circular character map reference.
    Xtse1600,
    /// `err:XTTE0510`: apply-templates without select requires a node.
    Xtte0510,
    /// `err:XTSE0280`: unbound prefix in a stylesheet QName.
    Xtse0280,
    /// `err:XTSE0545`: conflicting mode declarations.
    Xtse0545,
    /// `err:XTSE0500`: invalid template name or match attributes.
    Xtse0500,
    /// `err:XTSE0530`: invalid template priority.
    Xtse0530,
    /// `err:XTSE0550`: invalid template mode list.
    Xtse0550,
    /// `err:XTSE1650`: import-schema requires schema awareness.
    Xtse1650,
    /// `err:XTSE1660`: schema validation is unavailable.
    Xtse1660,
    /// `err:XTDE0820`: invalid computed element name.
    Xtde0820,
    /// `err:XTDE0830`: unbound element prefix.
    Xtde0830,
    /// `err:XTDE0835`: invalid computed element namespace.
    Xtde0835,
    /// `err:XTDE0850`: invalid computed attribute name.
    Xtde0850,
    /// `err:XTDE0855`: reserved attribute name.
    Xtde0855,
    /// `err:XTDE0860`: unbound attribute prefix.
    Xtde0860,
    /// `err:XTDE0865`: invalid computed attribute namespace.
    Xtde0865,
    /// `err:XTDE1480`: secondary result in temporary output state.
    Xtde1480,
    /// `err:XTDE1490`: duplicate result URI.
    Xtde1490,
    /// `err:XTDE1270`: key lookup requires a document tree.
    Xtde1270,
    /// `err:XTDE0640`: circular dependency during stylesheet
    /// evaluation.
    Xtde0640,
    /// `err:XTSE1205`: a key requires either use or content.
    Xtse1205,
    /// `err:XTSE0080`: reserved namespace in a declaration.
    Xtse0080,
    /// `err:XTSE0260`: declaration must be empty.
    Xtse0260,
    /// `err:XTSE0660`: duplicate named template.
    Xtse0660,
    /// `err:XTSE0760`: required function parameter has a default.
    Xtse0760,
    /// `err:XTSE0761`: required parameter follows an optional one.
    Xtse0761,
    /// `err:XTSE0770`: overlapping function arities.
    Xtse0770,
    /// `err:XTSE0805`: unknown XSLT attribute on a literal result.
    Xtse0805,
    /// `err:XTSE0808`: invalid excluded namespace prefix.
    Xtse0808,
    /// `err:XTSE0809`: no default namespace to exclude.
    Xtse0809,
    /// `err:XTSE0840`: attribute has select and content.
    Xtse0840,
    /// `err:XTSE0870`: value-of has select and content.
    Xtse0870,
    /// `err:XTSE0880`: processing instruction has select and content.
    Xtse0880,
    /// `err:XTDE0890`: invalid processing instruction target.
    Xtde0890,
    /// `err:XTDE0905`: invalid namespace URI.
    Xtde0905,
    /// `err:XTSE0910`: namespace has select and content.
    Xtse0910,
    /// `err:XTSE0940`: comment has select and content.
    Xtse0940,
    /// `err:XTDE0560`: no current template rule.
    Xtde0560,
    /// `err:XTDE0450`: function item in complex content.
    Xtde0450,
    /// `err:XTSE1080`: invalid grouping attributes.
    Xtse1080,
    /// `err:XTDE1061`: no current group.
    Xtde1061,
    /// `err:XTDE1071`: no current grouping key.
    Xtde1071,
    /// `err:XTSE0670`: two xsl:with-param with one name.
    Xtse0670,
    /// `err:XTDE1390`: a system property name that is not a QName.
    Xtde1390,
    /// `err:XTDE1400`: a function name that is not a QName.
    Xtde1400,
    /// `err:XTDE1440`: an element name that is not a QName.
    Xtde1440,
    /// `err:XTSE0150`: invalid stylesheet root element.
    Xtse0150,
    /// `err:XTSE0165`: failed to resolve included or imported module.
    Xtse0165,
    /// `err:XTSE0180`: circular `xsl:include`.
    Xtse0180,
    /// `err:XTSE0200`: `xsl:import` after another declaration.
    Xtse0200,
    /// `err:XTSE0210`: circular `xsl:import`.
    Xtse0210,
    /// `err:XTSE0340`: invalid XSLT match pattern or value template.
    Xtse0340,
    /// `err:XTSE0740`: invalid `xsl:function` declaration.
    Xtse0740,
    /// `err:XTDE0040`: named template not found.
    Xtde0040,
    /// `err:XTDE0540`: ambiguous template rule.
    Xtde0540,
    /// `err:XTDE0555`: no matching rule in a mode requiring a match.
    Xtde0555,
    /// `err:XTDE0410`: invalid result tree construction.
    Xtde0410,
    /// `err:XTDE0420`: namespace node added to a document node.
    Xtde0420,
    /// `err:XTDE0430`: two namespace nodes with one prefix and
    /// different URIs.
    Xtde0430,
    /// `err:XTDE0440`: default namespace on an element in no namespace.
    Xtde0440,
    /// `err:XTDE0920`: invalid namespace prefix.
    Xtde0920,
    /// `err:XTDE0925`: prefix xml bound to another URI, or the XML
    /// namespace to another prefix.
    Xtde0925,
    /// `err:XTDE0930`: empty namespace URI.
    Xtde0930,
    /// `err:XTDE3365`: duplicate key in xsl:map.
    Xtde3365,
    /// `err:XTDE1260`: unknown key name passed to `key()`.
    Xtde1260,
    /// `err:XTMM9000`: transformation terminated by `xsl:message`.
    Xtmm9000,
    /// Runtime recursion, sequence length, or output node limit hit.
    LimitExceeded,
    /// An error returned by [`exi`].
    Exi,
    /// A code outside this list, such as one raised by `fn:error`.
    /// [`Error::name`] holds it.
    User,
}

impl ErrorCode {
    /// Finds the code for a name in the `err` namespace, such as
    /// `"FORG0001"`. Codes this crate does not define give `None`.
    ///
    /// ```
    /// use exege::ErrorCode;
    /// assert_eq!(ErrorCode::from_name("XPTY0004"), Some(ErrorCode::Xpty0004));
    /// assert_eq!(ErrorCode::from_name("USER0001"), None);
    /// ```
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "FOER0000" => ErrorCode::Foer0000,
            "FORG0001" => ErrorCode::Forg0001,
            "FORG0002" => ErrorCode::Forg0002,
            "FONS0005" => ErrorCode::Fons0005,
            "FONS0004" => ErrorCode::Fons0004,
            "FORG0003" => ErrorCode::Forg0003,
            "FORG0004" => ErrorCode::Forg0004,
            "FORG0005" => ErrorCode::Forg0005,
            "FORG0006" => ErrorCode::Forg0006,
            "FORG0008" => ErrorCode::Forg0008,
            "FORG0010" => ErrorCode::Forg0010,
            "FOTY0012" => ErrorCode::Foty0012,
            "FOTY0013" => ErrorCode::Foty0013,
            "FOTY0014" => ErrorCode::Foty0014,
            "FOTY0015" => ErrorCode::Foty0015,
            "FOAP0001" => ErrorCode::Foap0001,
            "XPTY0004" => ErrorCode::Xpty0004,
            "XPTY0117" => ErrorCode::Xpty0117,
            "XQST0070" => ErrorCode::Xqst0070,
            "XQST0039" => ErrorCode::Xqst0039,
            "XPST0051" => ErrorCode::Xpst0051,
            "XPTY0020" => ErrorCode::Xpty0020,
            "XPTY0019" => ErrorCode::Xpty0019,
            "XPTY0018" => ErrorCode::Xpty0018,
            "XQDY0137" => ErrorCode::Xqdy0137,
            "FOAR0001" => ErrorCode::Foar0001,
            "FOAR0002" => ErrorCode::Foar0002,
            "FODC0002" => ErrorCode::Fodc0002,
            "FODC0001" => ErrorCode::Fodc0001,
            "FODC0005" => ErrorCode::Fodc0005,
            "FODT0001" => ErrorCode::Fodt0001,
            "FODT0002" => ErrorCode::Fodt0002,
            "FODT0003" => ErrorCode::Fodt0003,
            "FOFD1350" => ErrorCode::Fofd1350,
            "FOFD1340" => ErrorCode::Fofd1340,
            "FODF1280" => ErrorCode::Fodf1280,
            "FODF1290" => ErrorCode::Fodf1290,
            "FODF1310" => ErrorCode::Fodf1310,
            "XQST0097" => ErrorCode::Xqst0097,
            "XQST0098" => ErrorCode::Xqst0098,
            "SEPM0016" => ErrorCode::Sepm0016,
            "SEPM0017" => ErrorCode::Sepm0017,
            "SEPM0018" => ErrorCode::Sepm0018,
            "SEPM0019" => ErrorCode::Sepm0019,
            "SENR0001" => ErrorCode::Senr0001,
            "SERE0020" => ErrorCode::Sere0020,
            "SERE0021" => ErrorCode::Sere0021,
            "SERE0022" => ErrorCode::Sere0022,
            "SERE0023" => ErrorCode::Sere0023,
            "FOJS0001" => ErrorCode::Fojs0001,
            "FOJS0003" => ErrorCode::Fojs0003,
            "FOJS0004" => ErrorCode::Fojs0004,
            "FOJS0005" => ErrorCode::Fojs0005,
            "FOJS0006" => ErrorCode::Fojs0006,
            "FOJS0007" => ErrorCode::Fojs0007,
            "FOUT1170" => ErrorCode::Fout1170,
            "FOUT1190" => ErrorCode::Fout1190,
            "FOUT1200" => ErrorCode::Fout1200,
            "FORX0001" => ErrorCode::Forx0001,
            "FORX0002" => ErrorCode::Forx0002,
            "FORX0003" => ErrorCode::Forx0003,
            "FORX0004" => ErrorCode::Forx0004,
            "FOAY0001" => ErrorCode::Foay0001,
            "FOAY0002" => ErrorCode::Foay0002,
            "FOXT0001" => ErrorCode::Foxt0001,
            "FOXT0002" => ErrorCode::Foxt0002,
            "FOXT0004" => ErrorCode::Foxt0004,
            "FODC0006" => ErrorCode::Fodc0006,
            "FOCA0002" => ErrorCode::Foca0002,
            "FOCA0005" => ErrorCode::Foca0005,
            "FOCH0002" => ErrorCode::Foch0002,
            "FOCH0003" => ErrorCode::Foch0003,
            "FOCH0001" => ErrorCode::Foch0001,
            "XPST0021" => ErrorCode::Xpst0021,
            "XPST0003" => ErrorCode::Xpst0003,
            "XPST0008" => ErrorCode::Xpst0008,
            "XPST0017" => ErrorCode::Xpst0017,
            "XPST0081" => ErrorCode::Xpst0081,
            "XPST0080" => ErrorCode::Xpst0080,
            "XPDY0002" => ErrorCode::Xpdy0002,
            "XPDY0050" => ErrorCode::Xpdy0050,
            "XTSE0010" => ErrorCode::Xtse0010,
            "XTSE0020" => ErrorCode::Xtse0020,
            "XTSE0090" => ErrorCode::Xtse0090,
            "XTSE1300" => ErrorCode::Xtse1300,
            "XTSE1040" => ErrorCode::Xtse1040,
            "XTSE3125" => ErrorCode::Xtse3125,
            "XTSE0812" => ErrorCode::Xtse0812,
            "XTSE3120" => ErrorCode::Xtse3120,
            "XTSE2200" => ErrorCode::Xtse2200,
            "XTSE3190" => ErrorCode::Xtse3190,
            "XTSE3195" => ErrorCode::Xtse3195,
            "XTSE3200" => ErrorCode::Xtse3200,
            "XTSE3350" => ErrorCode::Xtse3350,
            "XTSE3085" => ErrorCode::Xtse3085,
            "XTDE2210" => ErrorCode::Xtde2210,
            "XTDE2220" => ErrorCode::Xtde2220,
            "XTDE3480" => ErrorCode::Xtde3480,
            "XTDE3490" => ErrorCode::Xtde3490,
            "XTDE3510" => ErrorCode::Xtde3510,
            "XTDE3340" => ErrorCode::Xtde3340,
            "XTTE3360" => ErrorCode::Xtte3360,
            "XTTE1020" => ErrorCode::Xtte1020,
            "XTSE0580" => ErrorCode::Xtse0580,
            "XTDE0050" => ErrorCode::Xtde0050,
            "XTDE0700" => ErrorCode::Xtde0700,
            "XTSE0620" => ErrorCode::Xtse0620,
            "XTSE0975" => ErrorCode::Xtse0975,
            "XTDE0980" => ErrorCode::Xtde0980,
            "XTTE0990" => ErrorCode::Xtte0990,
            "XTTE1000" => ErrorCode::Xtte1000,
            "XTDE0030" => ErrorCode::Xtde0030,
            "XTTE0505" => ErrorCode::Xtte0505,
            "XTTE0570" => ErrorCode::Xtte0570,
            "XTTE0590" => ErrorCode::Xtte0590,
            "XTTE0600" => ErrorCode::Xtte0600,
            "XTTE0780" => ErrorCode::Xtte0780,
            "XTTE0790" => ErrorCode::Xtte0790,
            "XTTE3375" => ErrorCode::Xtte3375,
            "XTSE1580" => ErrorCode::Xtse1580,
            "XTSE1590" => ErrorCode::Xtse1590,
            "XTSE1600" => ErrorCode::Xtse1600,
            "XTTE0510" => ErrorCode::Xtte0510,
            "XTSE0280" => ErrorCode::Xtse0280,
            "XTSE0545" => ErrorCode::Xtse0545,
            "XTSE0500" => ErrorCode::Xtse0500,
            "XTSE0530" => ErrorCode::Xtse0530,
            "XTSE0550" => ErrorCode::Xtse0550,
            "XTSE1650" => ErrorCode::Xtse1650,
            "XTSE1660" => ErrorCode::Xtse1660,
            "XTDE0820" => ErrorCode::Xtde0820,
            "XTDE0830" => ErrorCode::Xtde0830,
            "XTDE0835" => ErrorCode::Xtde0835,
            "XTDE0850" => ErrorCode::Xtde0850,
            "XTDE0855" => ErrorCode::Xtde0855,
            "XTDE0860" => ErrorCode::Xtde0860,
            "XTDE0865" => ErrorCode::Xtde0865,
            "XTDE1480" => ErrorCode::Xtde1480,
            "XTDE1490" => ErrorCode::Xtde1490,
            "XTDE1270" => ErrorCode::Xtde1270,
            "XTDE0640" => ErrorCode::Xtde0640,
            "XTSE1205" => ErrorCode::Xtse1205,
            "XTSE0080" => ErrorCode::Xtse0080,
            "XTSE0260" => ErrorCode::Xtse0260,
            "XTSE0660" => ErrorCode::Xtse0660,
            "XTSE0760" => ErrorCode::Xtse0760,
            "XTSE0761" => ErrorCode::Xtse0761,
            "XTSE0770" => ErrorCode::Xtse0770,
            "XTSE0805" => ErrorCode::Xtse0805,
            "XTSE0808" => ErrorCode::Xtse0808,
            "XTSE0809" => ErrorCode::Xtse0809,
            "XTSE0840" => ErrorCode::Xtse0840,
            "XTSE0870" => ErrorCode::Xtse0870,
            "XTSE0880" => ErrorCode::Xtse0880,
            "XTDE0890" => ErrorCode::Xtde0890,
            "XTDE0905" => ErrorCode::Xtde0905,
            "XTSE0910" => ErrorCode::Xtse0910,
            "XTSE0940" => ErrorCode::Xtse0940,
            "XTDE0560" => ErrorCode::Xtde0560,
            "XTDE0450" => ErrorCode::Xtde0450,
            "XTSE1080" => ErrorCode::Xtse1080,
            "XTDE1061" => ErrorCode::Xtde1061,
            "XTDE1071" => ErrorCode::Xtde1071,
            "XTSE0670" => ErrorCode::Xtse0670,
            "XTDE1390" => ErrorCode::Xtde1390,
            "XTDE1400" => ErrorCode::Xtde1400,
            "XTDE1440" => ErrorCode::Xtde1440,
            "XTSE0150" => ErrorCode::Xtse0150,
            "XTSE0165" => ErrorCode::Xtse0165,
            "XTSE0180" => ErrorCode::Xtse0180,
            "XTSE0200" => ErrorCode::Xtse0200,
            "XTSE0210" => ErrorCode::Xtse0210,
            "XTSE0340" => ErrorCode::Xtse0340,
            "XTSE0740" => ErrorCode::Xtse0740,
            "XTDE0540" => ErrorCode::Xtde0540,
            "XTDE0555" => ErrorCode::Xtde0555,
            "XTDE0040" => ErrorCode::Xtde0040,
            "XTDE0410" => ErrorCode::Xtde0410,
            "XTDE0420" => ErrorCode::Xtde0420,
            "XTDE0430" => ErrorCode::Xtde0430,
            "XTDE0440" => ErrorCode::Xtde0440,
            "XTDE0920" => ErrorCode::Xtde0920,
            "XTDE0925" => ErrorCode::Xtde0925,
            "XTDE0930" => ErrorCode::Xtde0930,
            "XTDE3365" => ErrorCode::Xtde3365,
            "XTDE1260" => ErrorCode::Xtde1260,
            "XTMM9000" => ErrorCode::Xtmm9000,
            _ => return None,
        })
    }

    /// Returns the specification code string, such as `"FORG0001"`.
    ///
    /// ```
    /// use exege::ErrorCode;
    /// assert_eq!(ErrorCode::Xpty0004.as_str(), "XPTY0004");
    /// assert_eq!(ErrorCode::Foty0013.as_str(), "FOTY0013");
    /// ```
    pub const fn as_str(self) -> &'static str {
        match self {
            ErrorCode::Foer0000 => "FOER0000",
            ErrorCode::Forg0001 => "FORG0001",
            ErrorCode::Forg0002 => "FORG0002",
            ErrorCode::Fons0005 => "FONS0005",
            ErrorCode::Fons0004 => "FONS0004",
            ErrorCode::Forg0003 => "FORG0003",
            ErrorCode::Forg0004 => "FORG0004",
            ErrorCode::Forg0005 => "FORG0005",
            ErrorCode::Forg0006 => "FORG0006",
            ErrorCode::Forg0008 => "FORG0008",
            ErrorCode::Forg0010 => "FORG0010",
            ErrorCode::Foty0012 => "FOTY0012",
            ErrorCode::Foty0013 => "FOTY0013",
            ErrorCode::Foty0014 => "FOTY0014",
            ErrorCode::Foty0015 => "FOTY0015",
            ErrorCode::Foap0001 => "FOAP0001",
            ErrorCode::Xpty0004 => "XPTY0004",
            ErrorCode::Xpty0117 => "XPTY0117",
            ErrorCode::Xqst0070 => "XQST0070",
            ErrorCode::Xqst0039 => "XQST0039",
            ErrorCode::Xpst0051 => "XPST0051",
            ErrorCode::Xpty0020 => "XPTY0020",
            ErrorCode::Xpty0019 => "XPTY0019",
            ErrorCode::Xpty0018 => "XPTY0018",
            ErrorCode::Xqdy0137 => "XQDY0137",
            ErrorCode::Foar0001 => "FOAR0001",
            ErrorCode::Foar0002 => "FOAR0002",
            ErrorCode::Fodc0002 => "FODC0002",
            ErrorCode::Fodc0001 => "FODC0001",
            ErrorCode::Fodc0005 => "FODC0005",
            ErrorCode::Fodt0001 => "FODT0001",
            ErrorCode::Fodt0002 => "FODT0002",
            ErrorCode::Fodt0003 => "FODT0003",
            ErrorCode::Fofd1350 => "FOFD1350",
            ErrorCode::Fofd1340 => "FOFD1340",
            ErrorCode::Fodf1280 => "FODF1280",
            ErrorCode::Fodf1290 => "FODF1290",
            ErrorCode::Fodf1310 => "FODF1310",
            ErrorCode::Xqst0097 => "XQST0097",
            ErrorCode::Xqst0098 => "XQST0098",
            ErrorCode::Sepm0016 => "SEPM0016",
            ErrorCode::Sepm0017 => "SEPM0017",
            ErrorCode::Sepm0018 => "SEPM0018",
            ErrorCode::Sepm0019 => "SEPM0019",
            ErrorCode::Senr0001 => "SENR0001",
            ErrorCode::Sere0020 => "SERE0020",
            ErrorCode::Sere0021 => "SERE0021",
            ErrorCode::Sere0022 => "SERE0022",
            ErrorCode::Sere0023 => "SERE0023",
            ErrorCode::Fojs0001 => "FOJS0001",
            ErrorCode::Fojs0003 => "FOJS0003",
            ErrorCode::Fojs0004 => "FOJS0004",
            ErrorCode::Fojs0005 => "FOJS0005",
            ErrorCode::Fojs0006 => "FOJS0006",
            ErrorCode::Fojs0007 => "FOJS0007",
            ErrorCode::Fout1170 => "FOUT1170",
            ErrorCode::Fout1190 => "FOUT1190",
            ErrorCode::Fout1200 => "FOUT1200",
            ErrorCode::Forx0001 => "FORX0001",
            ErrorCode::Forx0002 => "FORX0002",
            ErrorCode::Forx0003 => "FORX0003",
            ErrorCode::Forx0004 => "FORX0004",
            ErrorCode::Foay0001 => "FOAY0001",
            ErrorCode::Foay0002 => "FOAY0002",
            ErrorCode::Foxt0001 => "FOXT0001",
            ErrorCode::Foxt0002 => "FOXT0002",
            ErrorCode::Foxt0004 => "FOXT0004",
            ErrorCode::Fodc0006 => "FODC0006",
            ErrorCode::Foca0002 => "FOCA0002",
            ErrorCode::Foca0005 => "FOCA0005",
            ErrorCode::Foch0002 => "FOCH0002",
            ErrorCode::Foch0003 => "FOCH0003",
            ErrorCode::Foch0001 => "FOCH0001",
            ErrorCode::Xpst0021 => "XPST0021",
            ErrorCode::Xpst0003 => "XPST0003",
            ErrorCode::Xpst0008 => "XPST0008",
            ErrorCode::Xpst0017 => "XPST0017",
            ErrorCode::Xpst0081 => "XPST0081",
            ErrorCode::Xpst0080 => "XPST0080",
            ErrorCode::Xpdy0002 => "XPDY0002",
            ErrorCode::Xpdy0050 => "XPDY0050",
            ErrorCode::Xtse0010 => "XTSE0010",
            ErrorCode::Xtse0020 => "XTSE0020",
            ErrorCode::Xtse0090 => "XTSE0090",
            ErrorCode::Xtse1300 => "XTSE1300",
            ErrorCode::Xtse1040 => "XTSE1040",
            ErrorCode::Xtse3125 => "XTSE3125",
            ErrorCode::Xtse0812 => "XTSE0812",
            ErrorCode::Xtse3120 => "XTSE3120",
            ErrorCode::Xtse2200 => "XTSE2200",
            ErrorCode::Xtse3190 => "XTSE3190",
            ErrorCode::Xtse3195 => "XTSE3195",
            ErrorCode::Xtse3200 => "XTSE3200",
            ErrorCode::Xtse3350 => "XTSE3350",
            ErrorCode::Xtse3085 => "XTSE3085",
            ErrorCode::Xtde2210 => "XTDE2210",
            ErrorCode::Xtde2220 => "XTDE2220",
            ErrorCode::Xtde3480 => "XTDE3480",
            ErrorCode::Xtde3490 => "XTDE3490",
            ErrorCode::Xtde3510 => "XTDE3510",
            ErrorCode::Xtde3340 => "XTDE3340",
            ErrorCode::Xtte3360 => "XTTE3360",
            ErrorCode::Xtte1020 => "XTTE1020",
            ErrorCode::Xtse0580 => "XTSE0580",
            ErrorCode::Xtde0050 => "XTDE0050",
            ErrorCode::Xtde0700 => "XTDE0700",
            ErrorCode::Xtse0620 => "XTSE0620",
            ErrorCode::Xtse0975 => "XTSE0975",
            ErrorCode::Xtde0980 => "XTDE0980",
            ErrorCode::Xtte0990 => "XTTE0990",
            ErrorCode::Xtte1000 => "XTTE1000",
            ErrorCode::Xtde0030 => "XTDE0030",
            ErrorCode::Xtte0505 => "XTTE0505",
            ErrorCode::Xtte0570 => "XTTE0570",
            ErrorCode::Xtte0590 => "XTTE0590",
            ErrorCode::Xtte0600 => "XTTE0600",
            ErrorCode::Xtte0780 => "XTTE0780",
            ErrorCode::Xtte0790 => "XTTE0790",
            ErrorCode::Xtte3375 => "XTTE3375",
            ErrorCode::Xtse1580 => "XTSE1580",
            ErrorCode::Xtse1590 => "XTSE1590",
            ErrorCode::Xtse1600 => "XTSE1600",
            ErrorCode::Xtte0510 => "XTTE0510",
            ErrorCode::Xtse0280 => "XTSE0280",
            ErrorCode::Xtse0545 => "XTSE0545",
            ErrorCode::Xtse0500 => "XTSE0500",
            ErrorCode::Xtse0530 => "XTSE0530",
            ErrorCode::Xtse0550 => "XTSE0550",
            ErrorCode::Xtse1650 => "XTSE1650",
            ErrorCode::Xtse1660 => "XTSE1660",
            ErrorCode::Xtde0820 => "XTDE0820",
            ErrorCode::Xtde0830 => "XTDE0830",
            ErrorCode::Xtde0835 => "XTDE0835",
            ErrorCode::Xtde0850 => "XTDE0850",
            ErrorCode::Xtde0855 => "XTDE0855",
            ErrorCode::Xtde0860 => "XTDE0860",
            ErrorCode::Xtde0865 => "XTDE0865",
            ErrorCode::Xtde1480 => "XTDE1480",
            ErrorCode::Xtde1490 => "XTDE1490",
            ErrorCode::Xtde1270 => "XTDE1270",
            ErrorCode::Xtde0640 => "XTDE0640",
            ErrorCode::Xtse1205 => "XTSE1205",
            ErrorCode::Xtse0080 => "XTSE0080",
            ErrorCode::Xtse0260 => "XTSE0260",
            ErrorCode::Xtse0660 => "XTSE0660",
            ErrorCode::Xtse0760 => "XTSE0760",
            ErrorCode::Xtse0761 => "XTSE0761",
            ErrorCode::Xtse0770 => "XTSE0770",
            ErrorCode::Xtse0805 => "XTSE0805",
            ErrorCode::Xtse0808 => "XTSE0808",
            ErrorCode::Xtse0809 => "XTSE0809",
            ErrorCode::Xtse0840 => "XTSE0840",
            ErrorCode::Xtse0870 => "XTSE0870",
            ErrorCode::Xtse0880 => "XTSE0880",
            ErrorCode::Xtde0890 => "XTDE0890",
            ErrorCode::Xtde0905 => "XTDE0905",
            ErrorCode::Xtse0910 => "XTSE0910",
            ErrorCode::Xtse0940 => "XTSE0940",
            ErrorCode::Xtde0560 => "XTDE0560",
            ErrorCode::Xtde0450 => "XTDE0450",
            ErrorCode::Xtse1080 => "XTSE1080",
            ErrorCode::Xtde1061 => "XTDE1061",
            ErrorCode::Xtde1071 => "XTDE1071",
            ErrorCode::Xtse0670 => "XTSE0670",
            ErrorCode::Xtde1390 => "XTDE1390",
            ErrorCode::Xtde1400 => "XTDE1400",
            ErrorCode::Xtde1440 => "XTDE1440",
            ErrorCode::Xtse0150 => "XTSE0150",
            ErrorCode::Xtse0165 => "XTSE0165",
            ErrorCode::Xtse0180 => "XTSE0180",
            ErrorCode::Xtse0200 => "XTSE0200",
            ErrorCode::Xtse0210 => "XTSE0210",
            ErrorCode::Xtse0340 => "XTSE0340",
            ErrorCode::Xtse0740 => "XTSE0740",
            ErrorCode::Xtde0540 => "XTDE0540",
            ErrorCode::Xtde0555 => "XTDE0555",
            ErrorCode::Xtde0040 => "XTDE0040",
            ErrorCode::Xtde0410 => "XTDE0410",
            ErrorCode::Xtde0420 => "XTDE0420",
            ErrorCode::Xtde0430 => "XTDE0430",
            ErrorCode::Xtde0440 => "XTDE0440",
            ErrorCode::Xtde0920 => "XTDE0920",
            ErrorCode::Xtde0925 => "XTDE0925",
            ErrorCode::Xtde0930 => "XTDE0930",
            ErrorCode::Xtde3365 => "XTDE3365",
            ErrorCode::Xtde1260 => "XTDE1260",
            ErrorCode::Xtmm9000 => "XTMM9000",
            ErrorCode::LimitExceeded => "LIMIT_EXCEEDED",
            ErrorCode::Exi => "EXI",
            ErrorCode::User => "USER",
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An error with a W3C [`ErrorCode`] and a short description.
///
/// ```
/// use exege::{Error, ErrorCode};
/// let err = Error::new(ErrorCode::Forg0001, "invalid integer");
/// assert_eq!(err.code(), ErrorCode::Forg0001);
/// assert_eq!(err.detail(), "invalid integer");
/// assert_eq!(err.to_string(), "err:FORG0001: invalid integer");
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    code: ErrorCode,
    detail: Cow<'static, str>,
    name: Option<Box<str>>,
}

impl Error {
    /// Creates an error with `code` and a human-readable `detail`.
    ///
    /// ```
    /// use exege::{Error, ErrorCode};
    /// let err = Error::new(ErrorCode::Foar0001, "divide by zero");
    /// assert_eq!(err.code(), ErrorCode::Foar0001);
    /// ```
    pub fn new(code: ErrorCode, detail: impl Into<Cow<'static, str>>) -> Self {
        Error { code, detail: detail.into(), name: None }
    }

    /// Creates an error for the code `{uri}local`, as `fn:error` does.
    /// A code this crate defines in the `err` namespace keeps its
    /// [`ErrorCode`]; any other is [`ErrorCode::User`].
    ///
    /// ```
    /// use exege::{Error, ErrorCode};
    /// let err = Error::named("http://www.w3.org/2005/xqt-errors", "FORG0001", "");
    /// assert_eq!(err.code(), ErrorCode::Forg0001);
    /// let err = Error::named("urn:app", "late", "too late");
    /// assert_eq!(err.code(), ErrorCode::User);
    /// assert_eq!(err.name(), Some("Q{urn:app}late"));
    /// assert_eq!(err.to_string(), "Q{urn:app}late: too late");
    /// ```
    pub fn named(
        uri: &str,
        local: &str,
        detail: impl Into<Cow<'static, str>>,
    ) -> Self {
        let known = (uri == ERR_NS).then(|| ErrorCode::from_name(local));
        match known.flatten() {
            Some(code) => Error::new(code, detail),
            None => Error {
                code: ErrorCode::User,
                detail: detail.into(),
                name: Some(format!("Q{{{uri}}}{local}").into()),
            },
        }
    }

    /// Returns the code of an [`ErrorCode::User`] error as an EQName.
    ///
    /// ```
    /// use exege::{Error, ErrorCode};
    /// assert_eq!(Error::new(ErrorCode::Foer0000, "").name(), None);
    /// assert_eq!(Error::named("", "E1", "").name(), Some("Q{}E1"));
    /// ```
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// Returns the error's code.
    ///
    /// ```
    /// use exege::{Error, ErrorCode};
    /// let err = Error::new(ErrorCode::Foty0013, "cannot atomize map");
    /// assert_eq!(err.code(), ErrorCode::Foty0013);
    /// ```
    pub fn code(&self) -> ErrorCode {
        self.code
    }

    /// Returns the error's detail message.
    ///
    /// ```
    /// use exege::{Error, ErrorCode};
    /// let err = Error::new(ErrorCode::Foty0014, "no string value");
    /// assert_eq!(err.detail(), "no string value");
    /// ```
    pub fn detail(&self) -> &str {
        &self.detail
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.code {
            ErrorCode::Exi => write!(f, "EXI: {}", self.detail),
            ErrorCode::User => write!(
                f,
                "{}: {}",
                self.name.as_deref().unwrap_or("USER"),
                self.detail
            ),
            code => write!(f, "err:{code}: {}", self.detail),
        }
    }
}

impl core::error::Error for Error {}

impl From<exi::Error> for Error {
    /// Wraps an [`exi::Error`] as [`ErrorCode::Exi`].
    ///
    /// ```
    /// use exege::{Error, ErrorCode};
    /// let exi_err = exi::OwnedName::parse_clark("").unwrap_err();
    /// let err: Error = exi_err.into();
    /// assert_eq!(err.code(), ErrorCode::Exi);
    /// assert!(err.to_string().starts_with("EXI: "));
    /// ```
    fn from(err: exi::Error) -> Self {
        Error::new(ErrorCode::Exi, format!("{err}"))
    }
}

/// Alias for `core::result::Result<T, Error>`.
///
/// ```
/// use exege::{Error, ErrorCode, Result};
/// fn ok() -> Result<i64> {
///     Ok(42)
/// }
/// assert_eq!(ok(), Ok(42));
/// let fail: Result<()> = Err(Error::new(ErrorCode::Xpty0004, "bad"));
/// assert!(fail.is_err());
/// ```
pub type Result<T> = core::result::Result<T, Error>;
