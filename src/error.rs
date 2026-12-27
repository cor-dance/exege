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
    /// `err:FOCA0003`: an integer too large.
    Foca0003,
    /// `err:FOCA0006`: too many digits of precision.
    Foca0006,
    /// `err:FOCH0004`: a collation without collation units.
    Foch0004,
    /// `err:FOCV0001`: invalid CSV.
    Focv0001,
    /// `err:FOCV0002`: an invalid CSV delimiter.
    Focv0002,
    /// `err:FOCV0004`: a repeated CSV delimiter.
    Focv0004,
    /// `err:FODC0003`: a function not defined as deterministic.
    Fodc0003,
    /// `err:FODC0008`: an invalid value of a validation option.
    Fodc0008,
    /// `err:FODC0009`: no support for XSD validation.
    Fodc0009,
    /// `err:FODC0010`: no support for serialization.
    Fodc0010,
    /// `err:FODC0011`: HTML that cannot be parsed.
    Fodc0011,
    /// `err:FODC0013`: no XML parser with the options asked for.
    Fodc0013,
    /// `err:FODC0014`: a document invalid against its schema.
    Fodc0014,
    /// `err:FODC0015`: an invalid schema.
    Fodc0015,
    /// `err:FODC0016`: a resource that the call is not trusted to read.
    Fodc0016,
    /// `err:FODT0004`: no time zone information.
    Fodt0004,
    /// `err:FODT0005`: components that make no date or time.
    Fodt0005,
    /// `err:FOHA0001`: an unknown hash algorithm.
    Foha0001,
    /// `err:FOIX0001`: an invalid ixml grammar.
    Foix0001,
    /// `err:FOIX0002`: input that a grammar does not accept.
    Foix0002,
    /// `err:FOIX0003`: an ixml error.
    Foix0003,
    /// `err:FOJS0008`: an element that has no conversion.
    Fojs0008,
    /// `err:FOJS0009`: a value that has no element.
    Fojs0009,
    /// `err:FOJS0010`: an invalid conversion plan.
    Fojs0010,
    /// `err:FOPA0001`: an origin that is no ancestor.
    Fopa0001,
    /// `err:FORG0009`: a base URI that is not absolute.
    Forg0009,
    /// `err:FORG0011`: a radix outside 2 to 36.
    Forg0011,
    /// `err:FORG0012`: digits that the radix does not have.
    Forg0012,
    /// `err:FOUP0003`: an update of a node outside the tree.
    Foup0003,
    /// `err:FOUP0004`: an update of the wrong kind.
    Foup0004,
    /// `err:FOUR0001`: an invalid URI.
    Four0001,
    /// `err:XQST0155`: invalid record type `extends` base or cycle.
    Xqst0155,
    /// `err:XPST0152`: map key type is not atomic.
    Xpst0152,
    /// `err:XQST0146`: duplicate type name.
    Xqst0146,
    /// `err:XQST0140`: a type that refers to itself.
    Xqst0140,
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
    /// `err:SEPM0004`: a document type or `standalone` for a result
    /// that is no well-formed document.
    Sepm0004,
    /// `err:SEPM0009`: an XML declaration that is needed and omitted.
    Sepm0009,
    /// `err:SESU0013`: unsupported output version.
    Sesu0013,
    /// `err:SESU0011`: unsupported normalization form.
    Sesu0011,
    /// `err:SESU0007`: unsupported encoding.
    Sesu0007,
    /// `err:SEPM0010`: undeclaring prefixes in XML 1.0.
    Sepm0010,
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
    /// `err:SERE0006`: a character that the XML version of the output
    /// does not have.
    Sere0006,
    /// `err:SERE0024`: canonical output is not possible.
    Sere0024,
    /// `err:SERE0025`: the CSV output method was given something other
    /// than rows.
    Sere0025,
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
    /// `err:XPST0005`: expression has static type `empty-sequence()`.
    Xpst0005,
    /// `err:XPST0021`: duplicate field in a record type.
    Xpst0021,
    /// `err:XPST0008`: undeclared variable reference.
    Xpst0008,
    /// `err:XPST0017`: unknown function or wrong arity.
    Xpst0017,
    /// `err:XPST0081`: unbound namespace prefix.
    Xpst0081,
    /// `err:XPST0154`: a prefix after an empty `Q{}`.
    Xpst0154,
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
    /// [`Xtde0565`](https://www.w3.org/TR/xslt-40/#err-XTDE0565).
    Xtde0565,
    /// [`Xtse4055`](https://www.w3.org/TR/xslt-40/#err-XTSE4055).
    Xtse4055,
    /// [`Xtse4050`](https://www.w3.org/TR/xslt-40/#err-XTSE4050).
    Xtse4050,
    /// [`Xpdy0157`](https://www.w3.org/TR/xslt-40/#err-XPDY0157).
    Xpdy0157,
    /// [`Xtse3075`](https://www.w3.org/TR/xslt-40/#err-XTSE3075).
    Xtse3075,
    /// [`Xtse3012`](https://www.w3.org/TR/xslt-40/#err-XTSE3012).
    Xtse3012,
    /// [`Xtse3005`](https://www.w3.org/TR/xslt-40/#err-XTSE3005).
    Xtse3005,
    /// [`Xtse3003`](https://www.w3.org/TR/xslt-40/#err-XTSE3003).
    Xtse3003,
    /// [`Xtse3002`](https://www.w3.org/TR/xslt-40/#err-XTSE3002).
    Xtse3002,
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
    /// `err:XTSE3430`: a construct declared streamable is not
    /// streamable.
    Xtse3430,
    /// `err:XTTE1510`: strict validation of a constructed element
    /// failed.
    Xtte1510,
    /// `err:XTTE1540`: a constructed node is invalid against its type.
    Xtte1540,
    /// `err:XTDE3052`: a call to an abstract component.
    Xtde3052,
    /// `err:XTTE1512`: no declaration for strict validation.
    Xtte1512,
    /// `err:XTDE1350`: unsupported date picture component.
    Xtde1350,
    /// `err:XTSE3050`: two used components with one name.
    Xtse3050,
    /// `err:XTRE0540`: two template rules match with the same priority.
    Xtre0540,
    /// `err:XTDE0041`: the initial template is not public.
    Xtde0041,
    /// `err:XTDE0045`: the initial mode is not public or does not
    /// exist.
    Xtde0045,
    /// `err:XTDE1310`: invalid picture string.
    Xtde1310,
    /// `err:XTSE3010`: incompatible visibility in xsl:expose.
    Xtse3010,
    /// `err:XTDE3160`: the xsl:evaluate expression has a static error.
    Xtde3160,
    /// `err:XTTE1555`: a document does not have one element child for
    /// validation.
    Xtte1555,
    /// `err:XTSE3070`: an overriding component has another signature.
    Xtse3070,
    /// `err:XTTE1550`: a document is invalid.
    Xtte1550,
    /// `err:XTSE3020`: xsl:expose names an unknown component.
    Xtse3020,
    /// `err:XTDE3362`: a streamable accumulator is unavailable.
    Xtde3362,
    /// `err:XTSE3025`: xsl:expose makes a component abstract.
    Xtse3025,
    /// `err:XTDE0044`: an initial mode without an initial match
    /// selection.
    Xtde0044,
    /// `err:XTSE0220`: a declaration of a type that is defined twice.
    Xtse0220,
    /// `err:XTSE3060`: xsl:override changes a component that is not
    /// public or abstract.
    Xtse3060,
    /// `err:XTSE3080`: the top-level package has an abstract component.
    Xtse3080,
    /// `err:XTSE0710`: unknown attribute set.
    Xtse0710,
    /// `err:XTTE1545`: lax validation against an unknown type.
    Xtte1545,
    /// `err:XTRE1495`: a result document and an input share a URI.
    Xtre1495,
    /// `err:XTDE1460`: unknown output definition.
    Xtde1460,
    /// `err:XTTE0520`: xsl:apply-templates selects an item that is not
    /// a node.
    Xtte0520,
    /// `err:XTSE0630`: two global variables with one name and
    /// precedence.
    Xtse0630,
    /// `err:XTSE0720`: an attribute set uses itself.
    Xtse0720,
    /// `err:XTTE0945`: copying an element with namespace-sensitive
    /// content.
    Xtte0945,
    /// `err:XTDE1450`: unknown extension instruction without
    /// xsl:fallback.
    Xtde1450,
    /// `err:XTSE1520`: unknown type.
    Xtse1520,
    /// `err:XTTE2230`: merge input is sorted on incomparable keys.
    Xtte2230,
    /// `err:XTSE3058`: xsl:override names an unknown component.
    Xtse3058,
    /// `err:XTSE3185`: xsl:sequence has both select and content.
    Xtse3185,
    /// `err:XTSE3440`: a template rule in xsl:override has a wrong
    /// mode.
    Xtse3440,
    /// `err:XTSE3450`: a static variable differs between modules.
    Xtse3450,
    /// `err:XTMM9001`: xsl:assert failed.
    Xtmm9001,
    /// `err:XTDE0060`: the initial template has a required parameter.
    Xtde0060,
    /// `err:XTSE0650`: a call names an unknown template.
    Xtse0650,
    /// `err:XTSE0680`: a call supplies an undeclared parameter.
    Xtse0680,
    /// `err:XTDE1360`: the current item is absent.
    Xtde1360,
    /// `err:XTTE3100`: the xsl:apply-templates result has the wrong
    /// type.
    Xtte3100,
    /// `err:XTDE3400`: an accumulator depends on itself.
    Xtde3400,
    /// `err:XTSE3008`: a use-package chain contains itself.
    Xtse3008,
    /// `err:XTSE1220`: xsl:key has both use and content or neither.
    Xtse1220,
    /// `err:XTSE0120`: text at the top level of a stylesheet.
    Xtse0120,
    /// `err:XTSE0170`: xsl:include is not at the top level.
    Xtse0170,
    /// `err:XTSE0190`: xsl:import is not at the top level.
    Xtse0190,
    /// `err:XTSE0110`: invalid version number.
    Xtse0110,
    /// `err:XTDE0160`: backwards compatible behavior is unavailable.
    Xtde0160,
    /// `err:XTSE0215`: an imported schema has both a location and
    /// content.
    Xtse0215,
    /// `err:XTSE0270`: conflicting whitespace declarations.
    Xtse0270,
    /// `err:XTSE0350`: an unterminated value template.
    Xtse0350,
    /// `err:XTSE0690`: a call lacks a required parameter.
    Xtse0690,
    /// `err:XTTE0950`: copying a namespace-sensitive attribute alone.
    Xtte0950,
    /// `err:XTDE1030`: sort keys cannot be compared.
    Xtde1030,
    /// `err:XTTE1100`: composite grouping has no single grouping key.
    Xtte1100,
    /// `err:XTDE1150`: invalid regular expression in xsl:analyze-
    /// string.
    Xtde1150,
    /// `err:XTSE1210`: unknown collation in xsl:key.
    Xtse1210,
    /// `err:XTSE1222`: keys with one name differ in collation or
    /// composite.
    Xtse1222,
    /// `err:XTDE1280`: unknown decimal format name.
    Xtde1280,
    /// `err:XTSE1290`: conflicting decimal format values.
    Xtse1290,
    /// `err:XTSE1295`: a zero digit that is not a digit.
    Xtse1295,
    /// `err:XTSE1505`: both validation and type.
    Xtse1505,
    /// `err:XTTE1535`: a type annotation refers to a complex type.
    Xtte1535,
    /// `err:XTRE1620`: unsupported disabling of output escaping.
    Xtre1620,
    /// `err:XTSE3040`: an xsl:accept visibility is incompatible.
    Xtse3040,
    /// `err:XTSE3051`: xsl:accept names an overridden component.
    Xtse3051,
    /// `err:XTTE3090`: a required context item is absent.
    Xtte3090,
    /// `err:XTTE3180`: xsl:copy selects more than one item.
    Xtte3180,
    /// `err:XTSE3500`: invalid xsl:merge-source grouping.
    Xtse3500,
    /// `err:XTDE1340`: invalid date picture.
    Xtde1340,
    /// `err:XTSE3087`: two xsl:global-context-item declarations differ.
    Xtse3087,
    /// `err:XTSE4010`: invalid field names in xsl:record.
    Xtse4010,
    /// `err:XTSE4025`: an array or map member is misplaced.
    Xtse4025,
    /// `err:XTSE0130`: a top-level element without a namespace.
    Xtse0130,
    /// `err:XTSE0265`: conflicting input type annotations.
    Xtse0265,
    /// `err:XTDE0290`: a constructed QName has an unbound prefix.
    Xtde0290,
    /// `err:XTDE0610`: a required template parameter is missing.
    Xtde0610,
    /// `err:XTDE3175`: dynamic evaluation is disabled.
    Xtde3175,
    /// `err:XTSE0810`: two namespace aliases for one prefix.
    Xtse0810,
    /// `err:XTSE1017`: a sort key has stable after the first.
    Xtse1017,
    /// `err:XTDE1035`: unknown collation in a sort key.
    Xtde1035,
    /// `err:XTSE1060`: current-group used in a pattern.
    Xtse1060,
    /// `err:XTSE1070`: current-grouping-key used in a pattern.
    Xtse1070,
    /// `err:XTSE1090`: a collation without group-by or group-adjacent.
    Xtse1090,
    /// `err:XTTE1120`: a group-starting-with item is not a node.
    Xtte1120,
    /// `err:XTSE1130`: xsl:analyze-string has no matching children.
    Xtse1130,
    /// `err:XTDE1140`: invalid regular expression.
    Xtde1140,
    /// `err:XTDE1145`: invalid regular expression flags.
    Xtde1145,
    /// `err:XTDE1162`: no base URI for document().
    Xtde1162,
    /// `err:XTDE1370`: unparsed-entity-uri without a document.
    Xtde1370,
    /// `err:XTDE1380`: unparsed-entity-public-id without a document.
    Xtde1380,
    /// `err:XTDE1420`: an extension function's arguments cannot be
    /// converted.
    Xtde1420,
    /// `err:XTDE1425`: an extension function is unavailable.
    Xtde1425,
    /// `err:XTTE1515`: lax validation failed.
    Xtte1515,
    /// `err:XTSE1560`: conflicting output parameter values.
    Xtse1560,
    /// `err:XTSE3000`: no package matches the name and version.
    Xtse3000,
    /// `err:XTSE3030`: two xsl:accept tokens conflict.
    Xtse3030,
    /// `err:XTSE3105`: a streaming mode with a typed pattern conflict.
    Xtse3105,
    /// `err:XTTE3110`: document validation in a typed mode failed.
    Xtte3110,
    /// `err:XTSE3130`: xsl:break is misplaced.
    Xtse3130,
    /// `err:XTSE3155`: xsl:function with a streamable type and no
    /// parameters.
    Xtse3155,
    /// `err:XTTE3210`: a merge input item is unordered or ungrouped.
    Xtte3210,
    /// `err:XTSE3280`: a map entry is misplaced.
    Xtse3280,
    /// `err:XTSE3470`: current-merge-group used in a pattern.
    Xtse3470,
    /// `err:XTSE3520`: xsl:iterate parameter without a default.
    Xtse3520,
    /// `err:XTDE3530`: unknown array member.
    Xtde3530,
    /// `err:XTSE3088`: `xsl:context-item` has `use="absent"` and an
    /// `as` attribute.
    Xtse3088,
    /// `err:XTSE4015`: a record field is declared twice.
    Xtse4015,
    /// `err:XTDE0047`: invalid initial mode parameters.
    Xtde0047,
    /// `err:XTSE0125`: invalid default collation.
    Xtse0125,
    /// `err:XTSE0370`: an unmatched brace in a value template.
    Xtse0370,
    /// `err:XTSE0730`: a streamable attribute set uses another that is
    /// not.
    Xtse0730,
    /// `err:XTSE1015`: a sort key has both select and content.
    Xtse1015,
    /// `err:XTDE1110`: unknown collation in xsl:for-each-group.
    Xtde1110,
    /// `err:XTRE1160`: a URI fragment identifier cannot be used.
    Xtre1160,
    /// `err:XTDE1160`: invalid URI fragment identifier.
    Xtde1160,
    /// `err:XTDE1428`: unknown type name.
    Xtde1428,
    /// `err:XTSE1430`: unbound extension namespace prefix.
    Xtse1430,
    /// `err:XTDE1495`: a result document URI was already read.
    Xtde1495,
    /// `err:XTDE1500`: a document was written before it was read.
    Xtde1500,
    /// `err:XTSE1530`: an attribute has a complex type.
    Xtse1530,
    /// `err:XTSE1570`: unknown output method.
    Xtse1570,
    /// `err:XTRE1630`: output escaping cannot be disabled here.
    Xtre1630,
    /// `err:XTDE1665`: a node has an unsupported type annotation.
    Xtde1665,
    /// `err:XTSE3055`: an overridden component is declared twice.
    Xtse3055,
    /// `err:XTSE3140`: xsl:try has both select and content.
    Xtse3140,
    /// `err:XTSE3150`: xsl:catch has both select and content.
    Xtse3150,
    /// `err:XTTE3170`: the namespace context of xsl:evaluate is not one
    /// node.
    Xtte3170,
    /// `err:XTSE3460`: xsl:apply-imports inside xsl:override.
    Xtse3460,
    /// `err:XTSE0085`: reserved namespace for an extension.
    Xtse0085,
    /// `err:XQST0052`: unknown simple type.
    Xqst0052,
    /// `err:XTSE4030`: a type alias is declared twice.
    Xtse4030,
    /// `err:XTDE4060`: no template rule accepts a mode's result.
    Xtde4060,
    /// `err:XTTE4060`: a mode's result has the wrong type.
    Xtte4060,
    /// `err:XTTE3165`: the xsl:evaluate context item is not one item.
    Xtte3165,
    /// `err:XTSE4040`: a type alias refers to itself.
    Xtse4040,
    /// `err:XTSE3355`: `capture="yes"` on an accumulator rule whose
    /// phase is not `end`.
    Xtse3355,
    /// `err:XTSE0800`: a reserved namespace used as an extension.
    Xtse0800,
    /// `err:XTDE3245`: xsl:next-iteration names an unknown parameter.
    Xtde3245,
    /// `err:XQST0059`: a schema or module cannot be found.
    Xqst0059,
    /// `err:XTRE0270`: conflicting whitespace declarations.
    Xtre0270,
    /// `err:XTDE3350`: an accumulator is applied to an attribute.
    Xtde3350,
    /// `err:XTSE3089`: the global context item has a wrong use.
    Xtse3089,
    /// `err:XTDE3086`: the global context item is absent.
    Xtde3086,
    /// `err:XTSE3022`: xsl:expose matches a component more than once.
    Xtse3022,
    /// `err:XTSE4005`: an `xsl:mode` with template rules has no name.
    Xtse4005,
    /// `err:XTSE4020`: a record constructor has an unknown field.
    Xtse4020,
    /// `err:XTSE4045`: an item type is undefined.
    Xtse4045,
    /// `err:XTSE0813`: conflicting alias namespace.
    Xtse0813,
    /// `err:XTSE3032`: xsl:accept hides a needed component.
    Xtse3032,
    /// `err:XTSE3004`: a package is declared twice.
    Xtse3004,
    /// `err:FOQM0006`: no suitable XQuery processor.
    Foqm0006,
    /// `err:FODC0007`: invalid base URI for parsing.
    Fodc0007,
    /// `err:XTSE3300`: accumulator rules conflict.
    Xtse3300,
    /// `err:FODC0004`: invalid collection URI.
    Fodc0004,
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
    /// `err:XQST0009`: the schema import feature is not supported.
    Xqst0009,
    /// `err:XQST0012`: imported schemas are not valid.
    Xqst0012,
    /// `err:XQST0013`: a pragma this implementation cannot parse.
    Xqst0013,
    /// `err:XQST0022`: a namespace declaration attribute holds an
    /// enclosed expression.
    Xqst0022,
    /// `err:XQST0031`: an unsupported XQuery version.
    Xqst0031,
    /// `err:XQST0032`: more than one base URI declaration.
    Xqst0032,
    /// `err:XQST0033`: a prefix is declared twice in the prolog.
    Xqst0033,
    /// `err:XQST0034`: two functions have one name and arity.
    Xqst0034,
    /// `err:XQST0038`: the default collation is unknown or declared
    /// twice.
    Xqst0038,
    /// `err:XQST0040`: an element constructor names one attribute
    /// twice.
    Xqst0040,
    /// `err:XQST0045`: a declaration in a reserved namespace.
    Xqst0045,
    /// `err:XQST0046`: an invalid URI literal.
    Xqst0046,
    /// `err:XQST0047`: two module imports have one target namespace.
    Xqst0047,
    /// `err:XQST0048`: a declaration outside the module's target
    /// namespace.
    Xqst0048,
    /// `err:XQST0049`: two variables have one name.
    Xqst0049,
    /// `err:XQST0054`: a variable depends on itself (static).
    Xqst0054,
    /// `err:XQST0055`: more than one copy-namespaces declaration.
    Xqst0055,
    /// `err:XQST0057`: a schema import binds a prefix to no namespace.
    Xqst0057,
    /// `err:XQST0058`: two schema imports have one target namespace.
    Xqst0058,
    /// `err:XQST0060`: a function declared in no namespace.
    Xqst0060,
    /// `err:XQST0065`: more than one ordering mode declaration.
    Xqst0065,
    /// `err:XQST0066`: more than one default namespace declaration.
    Xqst0066,
    /// `err:XQST0067`: more than one construction declaration.
    Xqst0067,
    /// `err:XQST0068`: more than one boundary-space declaration.
    Xqst0068,
    /// `err:XQST0069`: more than one empty order declaration.
    Xqst0069,
    /// `err:XQST0071`: an element constructor declares one prefix
    /// twice.
    Xqst0071,
    /// `err:XQST0075`: the validation feature is not supported.
    Xqst0075,
    /// `err:XQST0076`: an unknown collation in `order by` or `group
    /// by`.
    Xqst0076,
    /// `err:XQST0079`: an extension expression with no usable content.
    Xqst0079,
    /// `err:XQST0085`: a prefix is undeclared in a constructor.
    Xqst0085,
    /// `err:XQST0087`: an invalid encoding in the version declaration.
    Xqst0087,
    /// `err:XQST0088`: an empty module target namespace.
    Xqst0088,
    /// `err:XQST0089`: one `for` clause binds a name twice.
    Xqst0089,
    /// `err:XQST0090`: an invalid character reference.
    Xqst0090,
    /// `err:XQST0094`: a grouping variable that no clause binds.
    Xqst0094,
    /// `err:XQST0099`: more than one context item declaration.
    Xqst0099,
    /// `err:XQST0103`: a window clause binds a name twice.
    Xqst0103,
    /// `err:XQST0104`: an unknown schema type in `validate`.
    Xqst0104,
    /// `err:XQST0106`: conflicting `%public` and `%private`
    /// annotations.
    Xqst0106,
    /// `err:XQST0108`: an output declaration in a library module.
    Xqst0108,
    /// `err:XQST0109`: an unknown serialization parameter.
    Xqst0109,
    /// `err:XQST0110`: a serialization parameter given twice.
    Xqst0110,
    /// `err:XQST0111`: a decimal format declared twice.
    Xqst0111,
    /// `err:XQST0113`: a library module gives the context item a value.
    Xqst0113,
    /// `err:XQST0114`: a decimal format property given twice.
    Xqst0114,
    /// `err:XQST0116`: conflicting variable annotations.
    Xqst0116,
    /// `err:XQST0118`: an end tag that does not match its start tag.
    Xqst0118,
    /// `err:XQST0119`: an unusable serialization parameter document.
    Xqst0119,
    /// `err:XQST0125`: a visibility annotation on an inline function.
    Xqst0125,
    /// `err:XQST0134`: the namespace axis is not supported.
    Xqst0134,
    /// `err:XQDY0025`: a constructed element gets one attribute twice.
    Xqdy0025,
    /// `err:XQDY0026`: a processing instruction holds `?>`.
    Xqdy0026,
    /// `err:XQDY0027`: validation failed.
    Xqdy0027,
    /// `err:XQDY0041`: an invalid processing instruction target.
    Xqdy0041,
    /// `err:XQDY0044`: an attribute constructor names a namespace
    /// declaration.
    Xqdy0044,
    /// `err:XQDY0054`: a variable or context item depends on itself.
    Xqdy0054,
    /// `err:XQDY0061`: validating a document without one element child.
    Xqdy0061,
    /// `err:XQDY0064`: a processing instruction named `xml`.
    Xqdy0064,
    /// `err:XQDY0072`: a comment holds `--` or ends in `-`.
    Xqdy0072,
    /// `err:XQDY0074`: a constructor name that is no QName.
    Xqdy0074,
    /// `err:XQDY0084`: the validated element has no declaration.
    Xqdy0084,
    /// `err:XQDY0096`: an element constructor uses a reserved
    /// namespace.
    Xqdy0096,
    /// `err:XQDY0101`: a namespace constructor binds a reserved name.
    Xqdy0101,
    /// `err:XQDY0102`: conflicting namespace nodes.
    Xqdy0102,
    /// `err:XQTY0024`: an attribute or namespace node after other
    /// content.
    Xqty0024,
    /// `err:XQTY0030`: the `validate` operand is not one document or
    /// element.
    Xqty0030,
    /// `err:XQTY0086`: copying namespace-sensitive content without
    /// namespaces.
    Xqty0086,
    /// `err:XQTY0105`: a function item in element content.
    Xqty0105,
    /// `err:XQTY0153`: a `finally` clause returned a non-empty sequence.
    Xqty0153,
    /// `err:XPDY0130`: an implementation limit was reached.
    Xpdy0130,
    /// `err:FOQM0001`: `fn:load-xquery-module` got an empty module URI.
    Foqm0001,
    /// `err:FOQM0002`: `fn:load-xquery-module` found no module.
    Foqm0002,
    /// `err:FOQM0003`: a module loaded at run time has a static error.
    Foqm0003,
    /// `err:FOQM0005`: a value of the wrong type for a loaded module.
    Foqm0005,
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
            "XQST0009" => ErrorCode::Xqst0009,
            "XQST0012" => ErrorCode::Xqst0012,
            "XQST0013" => ErrorCode::Xqst0013,
            "XQST0022" => ErrorCode::Xqst0022,
            "XQST0031" => ErrorCode::Xqst0031,
            "XQST0032" => ErrorCode::Xqst0032,
            "XQST0033" => ErrorCode::Xqst0033,
            "XQST0034" => ErrorCode::Xqst0034,
            "XQST0038" => ErrorCode::Xqst0038,
            "XQST0040" => ErrorCode::Xqst0040,
            "XQST0045" => ErrorCode::Xqst0045,
            "XQST0046" => ErrorCode::Xqst0046,
            "XQST0047" => ErrorCode::Xqst0047,
            "XQST0048" => ErrorCode::Xqst0048,
            "XQST0049" => ErrorCode::Xqst0049,
            "XQST0052" => ErrorCode::Xqst0052,
            "XQST0054" => ErrorCode::Xqst0054,
            "XQST0055" => ErrorCode::Xqst0055,
            "XQST0057" => ErrorCode::Xqst0057,
            "XQST0058" => ErrorCode::Xqst0058,
            "XQST0059" => ErrorCode::Xqst0059,
            "XQST0060" => ErrorCode::Xqst0060,
            "XQST0065" => ErrorCode::Xqst0065,
            "XQST0066" => ErrorCode::Xqst0066,
            "XQST0067" => ErrorCode::Xqst0067,
            "XQST0068" => ErrorCode::Xqst0068,
            "XQST0069" => ErrorCode::Xqst0069,
            "XQST0071" => ErrorCode::Xqst0071,
            "XQST0075" => ErrorCode::Xqst0075,
            "XQST0076" => ErrorCode::Xqst0076,
            "XQST0079" => ErrorCode::Xqst0079,
            "XQST0085" => ErrorCode::Xqst0085,
            "XQST0087" => ErrorCode::Xqst0087,
            "XQST0088" => ErrorCode::Xqst0088,
            "XQST0089" => ErrorCode::Xqst0089,
            "XQST0090" => ErrorCode::Xqst0090,
            "XQST0094" => ErrorCode::Xqst0094,
            "XQST0099" => ErrorCode::Xqst0099,
            "XQST0103" => ErrorCode::Xqst0103,
            "XQST0104" => ErrorCode::Xqst0104,
            "XQST0106" => ErrorCode::Xqst0106,
            "XQST0108" => ErrorCode::Xqst0108,
            "XQST0109" => ErrorCode::Xqst0109,
            "XQST0110" => ErrorCode::Xqst0110,
            "XQST0111" => ErrorCode::Xqst0111,
            "XQST0113" => ErrorCode::Xqst0113,
            "XQST0114" => ErrorCode::Xqst0114,
            "XQST0116" => ErrorCode::Xqst0116,
            "XQST0118" => ErrorCode::Xqst0118,
            "XQST0119" => ErrorCode::Xqst0119,
            "XQST0125" => ErrorCode::Xqst0125,
            "XQST0134" => ErrorCode::Xqst0134,
            "XQDY0025" => ErrorCode::Xqdy0025,
            "XQDY0026" => ErrorCode::Xqdy0026,
            "XQDY0027" => ErrorCode::Xqdy0027,
            "XQDY0041" => ErrorCode::Xqdy0041,
            "XQDY0044" => ErrorCode::Xqdy0044,
            "XQDY0054" => ErrorCode::Xqdy0054,
            "XQDY0061" => ErrorCode::Xqdy0061,
            "XQDY0064" => ErrorCode::Xqdy0064,
            "XQDY0072" => ErrorCode::Xqdy0072,
            "XQDY0074" => ErrorCode::Xqdy0074,
            "XQDY0084" => ErrorCode::Xqdy0084,
            "XQDY0096" => ErrorCode::Xqdy0096,
            "XQDY0101" => ErrorCode::Xqdy0101,
            "XQDY0102" => ErrorCode::Xqdy0102,
            "XQTY0024" => ErrorCode::Xqty0024,
            "XQTY0030" => ErrorCode::Xqty0030,
            "XQTY0086" => ErrorCode::Xqty0086,
            "XQTY0105" => ErrorCode::Xqty0105,
            "XQTY0153" => ErrorCode::Xqty0153,
            "XPDY0130" => ErrorCode::Xpdy0130,
            "FODC0004" => ErrorCode::Fodc0004,
            "FOQM0001" => ErrorCode::Foqm0001,
            "FOQM0002" => ErrorCode::Foqm0002,
            "FOQM0003" => ErrorCode::Foqm0003,
            "FOQM0005" => ErrorCode::Foqm0005,
            "FOQM0006" => ErrorCode::Foqm0006,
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
            "FOCA0003" => ErrorCode::Foca0003,
            "FOCA0006" => ErrorCode::Foca0006,
            "FOCH0004" => ErrorCode::Foch0004,
            "FOCV0001" => ErrorCode::Focv0001,
            "FOCV0002" => ErrorCode::Focv0002,
            "FOCV0004" => ErrorCode::Focv0004,
            "FODC0003" => ErrorCode::Fodc0003,
            "FODC0008" => ErrorCode::Fodc0008,
            "FODC0009" => ErrorCode::Fodc0009,
            "FODC0010" => ErrorCode::Fodc0010,
            "FODC0011" => ErrorCode::Fodc0011,
            "FODC0013" => ErrorCode::Fodc0013,
            "FODC0016" => ErrorCode::Fodc0016,
            "FODC0014" => ErrorCode::Fodc0014,
            "FODC0015" => ErrorCode::Fodc0015,
            "FODT0004" => ErrorCode::Fodt0004,
            "FODT0005" => ErrorCode::Fodt0005,
            "FOHA0001" => ErrorCode::Foha0001,
            "FOIX0001" => ErrorCode::Foix0001,
            "FOIX0002" => ErrorCode::Foix0002,
            "FOIX0003" => ErrorCode::Foix0003,
            "FOJS0008" => ErrorCode::Fojs0008,
            "FOJS0009" => ErrorCode::Fojs0009,
            "FOJS0010" => ErrorCode::Fojs0010,
            "FOPA0001" => ErrorCode::Fopa0001,
            "FORG0009" => ErrorCode::Forg0009,
            "FORG0011" => ErrorCode::Forg0011,
            "FORG0012" => ErrorCode::Forg0012,
            "FOUP0003" => ErrorCode::Foup0003,
            "FOUP0004" => ErrorCode::Foup0004,
            "FOUR0001" => ErrorCode::Four0001,
            "XQST0155" => ErrorCode::Xqst0155,
            "XPST0152" => ErrorCode::Xpst0152,
            "XQST0146" => ErrorCode::Xqst0146,
            "XQST0140" => ErrorCode::Xqst0140,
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
            "SEPM0004" => ErrorCode::Sepm0004,
            "SEPM0009" => ErrorCode::Sepm0009,
            "SESU0013" => ErrorCode::Sesu0013,
            "SESU0011" => ErrorCode::Sesu0011,
            "SESU0007" => ErrorCode::Sesu0007,
            "SEPM0010" => ErrorCode::Sepm0010,
            "SEPM0016" => ErrorCode::Sepm0016,
            "SEPM0017" => ErrorCode::Sepm0017,
            "SEPM0018" => ErrorCode::Sepm0018,
            "SEPM0019" => ErrorCode::Sepm0019,
            "SENR0001" => ErrorCode::Senr0001,
            "SERE0006" => ErrorCode::Sere0006,
            "SERE0024" => ErrorCode::Sere0024,
            "SERE0025" => ErrorCode::Sere0025,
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
            "XPST0005" => ErrorCode::Xpst0005,
            "XPST0008" => ErrorCode::Xpst0008,
            "XPST0017" => ErrorCode::Xpst0017,
            "XPST0081" => ErrorCode::Xpst0081,
            "XPST0154" => ErrorCode::Xpst0154,
            "XPST0080" => ErrorCode::Xpst0080,
            "XPDY0002" => ErrorCode::Xpdy0002,
            "XPDY0050" => ErrorCode::Xpdy0050,
            "XTSE0010" => ErrorCode::Xtse0010,
            "XTSE0020" => ErrorCode::Xtse0020,
            "XTDE0565" => ErrorCode::Xtde0565,
            "XTSE4055" => ErrorCode::Xtse4055,
            "XTSE4050" => ErrorCode::Xtse4050,
            "XPDY0157" => ErrorCode::Xpdy0157,
            "XTSE3075" => ErrorCode::Xtse3075,
            "XTSE3012" => ErrorCode::Xtse3012,
            "XTSE3005" => ErrorCode::Xtse3005,
            "XTSE3003" => ErrorCode::Xtse3003,
            "XTSE3002" => ErrorCode::Xtse3002,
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
            "XTSE3430" => ErrorCode::Xtse3430,
            "XTTE1510" => ErrorCode::Xtte1510,
            "XTTE1540" => ErrorCode::Xtte1540,
            "XTDE3052" => ErrorCode::Xtde3052,
            "XTTE1512" => ErrorCode::Xtte1512,
            "XTDE1350" => ErrorCode::Xtde1350,
            "XTSE3050" => ErrorCode::Xtse3050,
            "XTRE0540" => ErrorCode::Xtre0540,
            "XTDE0041" => ErrorCode::Xtde0041,
            "XTDE0045" => ErrorCode::Xtde0045,
            "XTDE1310" => ErrorCode::Xtde1310,
            "XTSE3010" => ErrorCode::Xtse3010,
            "XTDE3160" => ErrorCode::Xtde3160,
            "XTTE1555" => ErrorCode::Xtte1555,
            "XTSE3070" => ErrorCode::Xtse3070,
            "XTTE1550" => ErrorCode::Xtte1550,
            "XTSE3020" => ErrorCode::Xtse3020,
            "XTDE3362" => ErrorCode::Xtde3362,
            "XTSE3025" => ErrorCode::Xtse3025,
            "XTDE0044" => ErrorCode::Xtde0044,
            "XTSE0220" => ErrorCode::Xtse0220,
            "XTSE3060" => ErrorCode::Xtse3060,
            "XTSE3080" => ErrorCode::Xtse3080,
            "XTSE0710" => ErrorCode::Xtse0710,
            "XTTE1545" => ErrorCode::Xtte1545,
            "XTRE1495" => ErrorCode::Xtre1495,
            "XTDE1460" => ErrorCode::Xtde1460,
            "XTTE0520" => ErrorCode::Xtte0520,
            "XTSE0630" => ErrorCode::Xtse0630,
            "XTSE0720" => ErrorCode::Xtse0720,
            "XTTE0945" => ErrorCode::Xtte0945,
            "XTDE1450" => ErrorCode::Xtde1450,
            "XTSE1520" => ErrorCode::Xtse1520,
            "XTTE2230" => ErrorCode::Xtte2230,
            "XTSE3058" => ErrorCode::Xtse3058,
            "XTSE3185" => ErrorCode::Xtse3185,
            "XTSE3440" => ErrorCode::Xtse3440,
            "XTSE3450" => ErrorCode::Xtse3450,
            "XTMM9001" => ErrorCode::Xtmm9001,
            "XTDE0060" => ErrorCode::Xtde0060,
            "XTSE0650" => ErrorCode::Xtse0650,
            "XTSE0680" => ErrorCode::Xtse0680,
            "XTDE1360" => ErrorCode::Xtde1360,
            "XTTE3100" => ErrorCode::Xtte3100,
            "XTDE3400" => ErrorCode::Xtde3400,
            "XTSE3008" => ErrorCode::Xtse3008,
            "XTSE1220" => ErrorCode::Xtse1220,
            "XTSE0120" => ErrorCode::Xtse0120,
            "XTSE0170" => ErrorCode::Xtse0170,
            "XTSE0190" => ErrorCode::Xtse0190,
            "XTSE0110" => ErrorCode::Xtse0110,
            "XTDE0160" => ErrorCode::Xtde0160,
            "XTSE0215" => ErrorCode::Xtse0215,
            "XTSE0270" => ErrorCode::Xtse0270,
            "XTSE0350" => ErrorCode::Xtse0350,
            "XTSE0690" => ErrorCode::Xtse0690,
            "XTTE0950" => ErrorCode::Xtte0950,
            "XTDE1030" => ErrorCode::Xtde1030,
            "XTTE1100" => ErrorCode::Xtte1100,
            "XTDE1150" => ErrorCode::Xtde1150,
            "XTSE1210" => ErrorCode::Xtse1210,
            "XTSE1222" => ErrorCode::Xtse1222,
            "XTDE1280" => ErrorCode::Xtde1280,
            "XTSE1290" => ErrorCode::Xtse1290,
            "XTSE1295" => ErrorCode::Xtse1295,
            "XTSE1505" => ErrorCode::Xtse1505,
            "XTTE1535" => ErrorCode::Xtte1535,
            "XTRE1620" => ErrorCode::Xtre1620,
            "XTSE3040" => ErrorCode::Xtse3040,
            "XTSE3051" => ErrorCode::Xtse3051,
            "XTTE3090" => ErrorCode::Xtte3090,
            "XTTE3180" => ErrorCode::Xtte3180,
            "XTSE3500" => ErrorCode::Xtse3500,
            "XTDE1340" => ErrorCode::Xtde1340,
            "XTSE3087" => ErrorCode::Xtse3087,
            "XTSE4010" => ErrorCode::Xtse4010,
            "XTSE4025" => ErrorCode::Xtse4025,
            "XTSE0130" => ErrorCode::Xtse0130,
            "XTSE0265" => ErrorCode::Xtse0265,
            "XTDE0290" => ErrorCode::Xtde0290,
            "XTDE0610" => ErrorCode::Xtde0610,
            "XTDE3175" => ErrorCode::Xtde3175,
            "XTSE0810" => ErrorCode::Xtse0810,
            "XTSE1017" => ErrorCode::Xtse1017,
            "XTDE1035" => ErrorCode::Xtde1035,
            "XTSE1060" => ErrorCode::Xtse1060,
            "XTSE1070" => ErrorCode::Xtse1070,
            "XTSE1090" => ErrorCode::Xtse1090,
            "XTTE1120" => ErrorCode::Xtte1120,
            "XTSE1130" => ErrorCode::Xtse1130,
            "XTDE1140" => ErrorCode::Xtde1140,
            "XTDE1145" => ErrorCode::Xtde1145,
            "XTDE1162" => ErrorCode::Xtde1162,
            "XTDE1370" => ErrorCode::Xtde1370,
            "XTDE1380" => ErrorCode::Xtde1380,
            "XTDE1420" => ErrorCode::Xtde1420,
            "XTDE1425" => ErrorCode::Xtde1425,
            "XTTE1515" => ErrorCode::Xtte1515,
            "XTSE1560" => ErrorCode::Xtse1560,
            "XTSE3000" => ErrorCode::Xtse3000,
            "XTSE3030" => ErrorCode::Xtse3030,
            "XTSE3105" => ErrorCode::Xtse3105,
            "XTTE3110" => ErrorCode::Xtte3110,
            "XTSE3130" => ErrorCode::Xtse3130,
            "XTSE3155" => ErrorCode::Xtse3155,
            "XTTE3210" => ErrorCode::Xtte3210,
            "XTSE3280" => ErrorCode::Xtse3280,
            "XTSE3470" => ErrorCode::Xtse3470,
            "XTSE3520" => ErrorCode::Xtse3520,
            "XTDE3530" => ErrorCode::Xtde3530,
            "XTSE3088" => ErrorCode::Xtse3088,
            "XTSE4015" => ErrorCode::Xtse4015,
            "XTDE0047" => ErrorCode::Xtde0047,
            "XTSE0125" => ErrorCode::Xtse0125,
            "XTSE0370" => ErrorCode::Xtse0370,
            "XTSE0730" => ErrorCode::Xtse0730,
            "XTSE1015" => ErrorCode::Xtse1015,
            "XTDE1110" => ErrorCode::Xtde1110,
            "XTRE1160" => ErrorCode::Xtre1160,
            "XTDE1160" => ErrorCode::Xtde1160,
            "XTDE1428" => ErrorCode::Xtde1428,
            "XTSE1430" => ErrorCode::Xtse1430,
            "XTDE1495" => ErrorCode::Xtde1495,
            "XTDE1500" => ErrorCode::Xtde1500,
            "XTSE1530" => ErrorCode::Xtse1530,
            "XTSE1570" => ErrorCode::Xtse1570,
            "XTRE1630" => ErrorCode::Xtre1630,
            "XTDE1665" => ErrorCode::Xtde1665,
            "XTSE3055" => ErrorCode::Xtse3055,
            "XTSE3140" => ErrorCode::Xtse3140,
            "XTSE3150" => ErrorCode::Xtse3150,
            "XTTE3170" => ErrorCode::Xtte3170,
            "XTSE3460" => ErrorCode::Xtse3460,
            "XTSE0085" => ErrorCode::Xtse0085,
            "XTSE4030" => ErrorCode::Xtse4030,
            "XTDE4060" => ErrorCode::Xtde4060,
            "XTTE4060" => ErrorCode::Xtte4060,
            "XTTE3165" => ErrorCode::Xtte3165,
            "XTSE4040" => ErrorCode::Xtse4040,
            "XTSE3355" => ErrorCode::Xtse3355,
            "XTSE0800" => ErrorCode::Xtse0800,
            "XTDE3245" => ErrorCode::Xtde3245,
            "XTRE0270" => ErrorCode::Xtre0270,
            "XTDE3350" => ErrorCode::Xtde3350,
            "XTSE3089" => ErrorCode::Xtse3089,
            "XTDE3086" => ErrorCode::Xtde3086,
            "XTSE3022" => ErrorCode::Xtse3022,
            "XTSE4005" => ErrorCode::Xtse4005,
            "XTSE4020" => ErrorCode::Xtse4020,
            "XTSE4045" => ErrorCode::Xtse4045,
            "XTSE0813" => ErrorCode::Xtse0813,
            "XTSE3032" => ErrorCode::Xtse3032,
            "XTSE3004" => ErrorCode::Xtse3004,
            "FODC0007" => ErrorCode::Fodc0007,
            "XTSE3300" => ErrorCode::Xtse3300,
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
            ErrorCode::Xqst0009 => "XQST0009",
            ErrorCode::Xqst0012 => "XQST0012",
            ErrorCode::Xqst0013 => "XQST0013",
            ErrorCode::Xqst0022 => "XQST0022",
            ErrorCode::Xqst0031 => "XQST0031",
            ErrorCode::Xqst0032 => "XQST0032",
            ErrorCode::Xqst0033 => "XQST0033",
            ErrorCode::Xqst0034 => "XQST0034",
            ErrorCode::Xqst0038 => "XQST0038",
            ErrorCode::Xqst0040 => "XQST0040",
            ErrorCode::Xqst0045 => "XQST0045",
            ErrorCode::Xqst0046 => "XQST0046",
            ErrorCode::Xqst0047 => "XQST0047",
            ErrorCode::Xqst0048 => "XQST0048",
            ErrorCode::Xqst0049 => "XQST0049",
            ErrorCode::Xqst0052 => "XQST0052",
            ErrorCode::Xqst0054 => "XQST0054",
            ErrorCode::Xqst0055 => "XQST0055",
            ErrorCode::Xqst0057 => "XQST0057",
            ErrorCode::Xqst0058 => "XQST0058",
            ErrorCode::Xqst0059 => "XQST0059",
            ErrorCode::Xqst0060 => "XQST0060",
            ErrorCode::Xqst0065 => "XQST0065",
            ErrorCode::Xqst0066 => "XQST0066",
            ErrorCode::Xqst0067 => "XQST0067",
            ErrorCode::Xqst0068 => "XQST0068",
            ErrorCode::Xqst0069 => "XQST0069",
            ErrorCode::Xqst0071 => "XQST0071",
            ErrorCode::Xqst0075 => "XQST0075",
            ErrorCode::Xqst0076 => "XQST0076",
            ErrorCode::Xqst0079 => "XQST0079",
            ErrorCode::Xqst0085 => "XQST0085",
            ErrorCode::Xqst0087 => "XQST0087",
            ErrorCode::Xqst0088 => "XQST0088",
            ErrorCode::Xqst0089 => "XQST0089",
            ErrorCode::Xqst0090 => "XQST0090",
            ErrorCode::Xqst0094 => "XQST0094",
            ErrorCode::Xqst0099 => "XQST0099",
            ErrorCode::Xqst0103 => "XQST0103",
            ErrorCode::Xqst0104 => "XQST0104",
            ErrorCode::Xqst0106 => "XQST0106",
            ErrorCode::Xqst0108 => "XQST0108",
            ErrorCode::Xqst0109 => "XQST0109",
            ErrorCode::Xqst0110 => "XQST0110",
            ErrorCode::Xqst0111 => "XQST0111",
            ErrorCode::Xqst0113 => "XQST0113",
            ErrorCode::Xqst0114 => "XQST0114",
            ErrorCode::Xqst0116 => "XQST0116",
            ErrorCode::Xqst0118 => "XQST0118",
            ErrorCode::Xqst0119 => "XQST0119",
            ErrorCode::Xqst0125 => "XQST0125",
            ErrorCode::Xqst0134 => "XQST0134",
            ErrorCode::Xqdy0025 => "XQDY0025",
            ErrorCode::Xqdy0026 => "XQDY0026",
            ErrorCode::Xqdy0027 => "XQDY0027",
            ErrorCode::Xqdy0041 => "XQDY0041",
            ErrorCode::Xqdy0044 => "XQDY0044",
            ErrorCode::Xqdy0054 => "XQDY0054",
            ErrorCode::Xqdy0061 => "XQDY0061",
            ErrorCode::Xqdy0064 => "XQDY0064",
            ErrorCode::Xqdy0072 => "XQDY0072",
            ErrorCode::Xqdy0074 => "XQDY0074",
            ErrorCode::Xqdy0084 => "XQDY0084",
            ErrorCode::Xqdy0096 => "XQDY0096",
            ErrorCode::Xqdy0101 => "XQDY0101",
            ErrorCode::Xqdy0102 => "XQDY0102",
            ErrorCode::Xqty0024 => "XQTY0024",
            ErrorCode::Xqty0030 => "XQTY0030",
            ErrorCode::Xqty0086 => "XQTY0086",
            ErrorCode::Xqty0105 => "XQTY0105",
            ErrorCode::Xqty0153 => "XQTY0153",
            ErrorCode::Xpdy0130 => "XPDY0130",
            ErrorCode::Fodc0004 => "FODC0004",
            ErrorCode::Foqm0001 => "FOQM0001",
            ErrorCode::Foqm0002 => "FOQM0002",
            ErrorCode::Foqm0003 => "FOQM0003",
            ErrorCode::Foqm0005 => "FOQM0005",
            ErrorCode::Foqm0006 => "FOQM0006",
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
            ErrorCode::Foca0003 => "FOCA0003",
            ErrorCode::Foca0006 => "FOCA0006",
            ErrorCode::Foch0004 => "FOCH0004",
            ErrorCode::Focv0001 => "FOCV0001",
            ErrorCode::Focv0002 => "FOCV0002",
            ErrorCode::Focv0004 => "FOCV0004",
            ErrorCode::Fodc0003 => "FODC0003",
            ErrorCode::Fodc0008 => "FODC0008",
            ErrorCode::Fodc0009 => "FODC0009",
            ErrorCode::Fodc0010 => "FODC0010",
            ErrorCode::Fodc0011 => "FODC0011",
            ErrorCode::Fodc0013 => "FODC0013",
            ErrorCode::Fodc0016 => "FODC0016",
            ErrorCode::Fodc0014 => "FODC0014",
            ErrorCode::Fodc0015 => "FODC0015",
            ErrorCode::Fodt0004 => "FODT0004",
            ErrorCode::Fodt0005 => "FODT0005",
            ErrorCode::Foha0001 => "FOHA0001",
            ErrorCode::Foix0001 => "FOIX0001",
            ErrorCode::Foix0002 => "FOIX0002",
            ErrorCode::Foix0003 => "FOIX0003",
            ErrorCode::Fojs0008 => "FOJS0008",
            ErrorCode::Fojs0009 => "FOJS0009",
            ErrorCode::Fojs0010 => "FOJS0010",
            ErrorCode::Fopa0001 => "FOPA0001",
            ErrorCode::Forg0009 => "FORG0009",
            ErrorCode::Forg0011 => "FORG0011",
            ErrorCode::Forg0012 => "FORG0012",
            ErrorCode::Foup0003 => "FOUP0003",
            ErrorCode::Foup0004 => "FOUP0004",
            ErrorCode::Four0001 => "FOUR0001",
            ErrorCode::Xqst0140 => "XQST0140",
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
            ErrorCode::Sepm0004 => "SEPM0004",
            ErrorCode::Sepm0009 => "SEPM0009",
            ErrorCode::Sesu0013 => "SESU0013",
            ErrorCode::Sesu0011 => "SESU0011",
            ErrorCode::Sesu0007 => "SESU0007",
            ErrorCode::Sepm0010 => "SEPM0010",
            ErrorCode::Sepm0016 => "SEPM0016",
            ErrorCode::Sepm0017 => "SEPM0017",
            ErrorCode::Sepm0018 => "SEPM0018",
            ErrorCode::Sepm0019 => "SEPM0019",
            ErrorCode::Senr0001 => "SENR0001",
            ErrorCode::Sere0006 => "SERE0006",
            ErrorCode::Sere0024 => "SERE0024",
            ErrorCode::Sere0025 => "SERE0025",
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
            ErrorCode::Xpst0005 => "XPST0005",
            ErrorCode::Xpst0008 => "XPST0008",
            ErrorCode::Xpst0017 => "XPST0017",
            ErrorCode::Xpst0081 => "XPST0081",
            ErrorCode::Xqst0155 => "XQST0155",
            ErrorCode::Xpst0152 => "XPST0152",
            ErrorCode::Xqst0146 => "XQST0146",
            ErrorCode::Xpst0154 => "XPST0154",
            ErrorCode::Xpst0080 => "XPST0080",
            ErrorCode::Xpdy0002 => "XPDY0002",
            ErrorCode::Xpdy0050 => "XPDY0050",
            ErrorCode::Xtse0010 => "XTSE0010",
            ErrorCode::Xtse0020 => "XTSE0020",
            ErrorCode::Xtde0565 => "XTDE0565",
            ErrorCode::Xtse4055 => "XTSE4055",
            ErrorCode::Xtse4050 => "XTSE4050",
            ErrorCode::Xpdy0157 => "XPDY0157",
            ErrorCode::Xtse3075 => "XTSE3075",
            ErrorCode::Xtse3012 => "XTSE3012",
            ErrorCode::Xtse3005 => "XTSE3005",
            ErrorCode::Xtse3003 => "XTSE3003",
            ErrorCode::Xtse3002 => "XTSE3002",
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
            ErrorCode::Xtse3430 => "XTSE3430",
            ErrorCode::Xtte1510 => "XTTE1510",
            ErrorCode::Xtte1540 => "XTTE1540",
            ErrorCode::Xtde3052 => "XTDE3052",
            ErrorCode::Xtte1512 => "XTTE1512",
            ErrorCode::Xtde1350 => "XTDE1350",
            ErrorCode::Xtse3050 => "XTSE3050",
            ErrorCode::Xtre0540 => "XTRE0540",
            ErrorCode::Xtde0041 => "XTDE0041",
            ErrorCode::Xtde0045 => "XTDE0045",
            ErrorCode::Xtde1310 => "XTDE1310",
            ErrorCode::Xtse3010 => "XTSE3010",
            ErrorCode::Xtde3160 => "XTDE3160",
            ErrorCode::Xtte1555 => "XTTE1555",
            ErrorCode::Xtse3070 => "XTSE3070",
            ErrorCode::Xtte1550 => "XTTE1550",
            ErrorCode::Xtse3020 => "XTSE3020",
            ErrorCode::Xtde3362 => "XTDE3362",
            ErrorCode::Xtse3025 => "XTSE3025",
            ErrorCode::Xtde0044 => "XTDE0044",
            ErrorCode::Xtse0220 => "XTSE0220",
            ErrorCode::Xtse3060 => "XTSE3060",
            ErrorCode::Xtse3080 => "XTSE3080",
            ErrorCode::Xtse0710 => "XTSE0710",
            ErrorCode::Xtte1545 => "XTTE1545",
            ErrorCode::Xtre1495 => "XTRE1495",
            ErrorCode::Xtde1460 => "XTDE1460",
            ErrorCode::Xtte0520 => "XTTE0520",
            ErrorCode::Xtse0630 => "XTSE0630",
            ErrorCode::Xtse0720 => "XTSE0720",
            ErrorCode::Xtte0945 => "XTTE0945",
            ErrorCode::Xtde1450 => "XTDE1450",
            ErrorCode::Xtse1520 => "XTSE1520",
            ErrorCode::Xtte2230 => "XTTE2230",
            ErrorCode::Xtse3058 => "XTSE3058",
            ErrorCode::Xtse3185 => "XTSE3185",
            ErrorCode::Xtse3440 => "XTSE3440",
            ErrorCode::Xtse3450 => "XTSE3450",
            ErrorCode::Xtmm9001 => "XTMM9001",
            ErrorCode::Xtde0060 => "XTDE0060",
            ErrorCode::Xtse0650 => "XTSE0650",
            ErrorCode::Xtse0680 => "XTSE0680",
            ErrorCode::Xtde1360 => "XTDE1360",
            ErrorCode::Xtte3100 => "XTTE3100",
            ErrorCode::Xtde3400 => "XTDE3400",
            ErrorCode::Xtse3008 => "XTSE3008",
            ErrorCode::Xtse1220 => "XTSE1220",
            ErrorCode::Xtse0120 => "XTSE0120",
            ErrorCode::Xtse0170 => "XTSE0170",
            ErrorCode::Xtse0190 => "XTSE0190",
            ErrorCode::Xtse0110 => "XTSE0110",
            ErrorCode::Xtde0160 => "XTDE0160",
            ErrorCode::Xtse0215 => "XTSE0215",
            ErrorCode::Xtse0270 => "XTSE0270",
            ErrorCode::Xtse0350 => "XTSE0350",
            ErrorCode::Xtse0690 => "XTSE0690",
            ErrorCode::Xtte0950 => "XTTE0950",
            ErrorCode::Xtde1030 => "XTDE1030",
            ErrorCode::Xtte1100 => "XTTE1100",
            ErrorCode::Xtde1150 => "XTDE1150",
            ErrorCode::Xtse1210 => "XTSE1210",
            ErrorCode::Xtse1222 => "XTSE1222",
            ErrorCode::Xtde1280 => "XTDE1280",
            ErrorCode::Xtse1290 => "XTSE1290",
            ErrorCode::Xtse1295 => "XTSE1295",
            ErrorCode::Xtse1505 => "XTSE1505",
            ErrorCode::Xtte1535 => "XTTE1535",
            ErrorCode::Xtre1620 => "XTRE1620",
            ErrorCode::Xtse3040 => "XTSE3040",
            ErrorCode::Xtse3051 => "XTSE3051",
            ErrorCode::Xtte3090 => "XTTE3090",
            ErrorCode::Xtte3180 => "XTTE3180",
            ErrorCode::Xtse3500 => "XTSE3500",
            ErrorCode::Xtde1340 => "XTDE1340",
            ErrorCode::Xtse3087 => "XTSE3087",
            ErrorCode::Xtse4010 => "XTSE4010",
            ErrorCode::Xtse4025 => "XTSE4025",
            ErrorCode::Xtse0130 => "XTSE0130",
            ErrorCode::Xtse0265 => "XTSE0265",
            ErrorCode::Xtde0290 => "XTDE0290",
            ErrorCode::Xtde0610 => "XTDE0610",
            ErrorCode::Xtde3175 => "XTDE3175",
            ErrorCode::Xtse0810 => "XTSE0810",
            ErrorCode::Xtse1017 => "XTSE1017",
            ErrorCode::Xtde1035 => "XTDE1035",
            ErrorCode::Xtse1060 => "XTSE1060",
            ErrorCode::Xtse1070 => "XTSE1070",
            ErrorCode::Xtse1090 => "XTSE1090",
            ErrorCode::Xtte1120 => "XTTE1120",
            ErrorCode::Xtse1130 => "XTSE1130",
            ErrorCode::Xtde1140 => "XTDE1140",
            ErrorCode::Xtde1145 => "XTDE1145",
            ErrorCode::Xtde1162 => "XTDE1162",
            ErrorCode::Xtde1370 => "XTDE1370",
            ErrorCode::Xtde1380 => "XTDE1380",
            ErrorCode::Xtde1420 => "XTDE1420",
            ErrorCode::Xtde1425 => "XTDE1425",
            ErrorCode::Xtte1515 => "XTTE1515",
            ErrorCode::Xtse1560 => "XTSE1560",
            ErrorCode::Xtse3000 => "XTSE3000",
            ErrorCode::Xtse3030 => "XTSE3030",
            ErrorCode::Xtse3105 => "XTSE3105",
            ErrorCode::Xtte3110 => "XTTE3110",
            ErrorCode::Xtse3130 => "XTSE3130",
            ErrorCode::Xtse3155 => "XTSE3155",
            ErrorCode::Xtte3210 => "XTTE3210",
            ErrorCode::Xtse3280 => "XTSE3280",
            ErrorCode::Xtse3470 => "XTSE3470",
            ErrorCode::Xtse3520 => "XTSE3520",
            ErrorCode::Xtde3530 => "XTDE3530",
            ErrorCode::Xtse3088 => "XTSE3088",
            ErrorCode::Xtse4015 => "XTSE4015",
            ErrorCode::Xtde0047 => "XTDE0047",
            ErrorCode::Xtse0125 => "XTSE0125",
            ErrorCode::Xtse0370 => "XTSE0370",
            ErrorCode::Xtse0730 => "XTSE0730",
            ErrorCode::Xtse1015 => "XTSE1015",
            ErrorCode::Xtde1110 => "XTDE1110",
            ErrorCode::Xtre1160 => "XTRE1160",
            ErrorCode::Xtde1160 => "XTDE1160",
            ErrorCode::Xtde1428 => "XTDE1428",
            ErrorCode::Xtse1430 => "XTSE1430",
            ErrorCode::Xtde1495 => "XTDE1495",
            ErrorCode::Xtde1500 => "XTDE1500",
            ErrorCode::Xtse1530 => "XTSE1530",
            ErrorCode::Xtse1570 => "XTSE1570",
            ErrorCode::Xtre1630 => "XTRE1630",
            ErrorCode::Xtde1665 => "XTDE1665",
            ErrorCode::Xtse3055 => "XTSE3055",
            ErrorCode::Xtse3140 => "XTSE3140",
            ErrorCode::Xtse3150 => "XTSE3150",
            ErrorCode::Xtte3170 => "XTTE3170",
            ErrorCode::Xtse3460 => "XTSE3460",
            ErrorCode::Xtse0085 => "XTSE0085",
            ErrorCode::Xtse4030 => "XTSE4030",
            ErrorCode::Xtde4060 => "XTDE4060",
            ErrorCode::Xtte4060 => "XTTE4060",
            ErrorCode::Xtte3165 => "XTTE3165",
            ErrorCode::Xtse4040 => "XTSE4040",
            ErrorCode::Xtse3355 => "XTSE3355",
            ErrorCode::Xtse0800 => "XTSE0800",
            ErrorCode::Xtde3245 => "XTDE3245",
            ErrorCode::Xtre0270 => "XTRE0270",
            ErrorCode::Xtde3350 => "XTDE3350",
            ErrorCode::Xtse3089 => "XTSE3089",
            ErrorCode::Xtde3086 => "XTDE3086",
            ErrorCode::Xtse3022 => "XTSE3022",
            ErrorCode::Xtse4005 => "XTSE4005",
            ErrorCode::Xtse4020 => "XTSE4020",
            ErrorCode::Xtse4045 => "XTSE4045",
            ErrorCode::Xtse0813 => "XTSE0813",
            ErrorCode::Xtse3032 => "XTSE3032",
            ErrorCode::Xtse3004 => "XTSE3004",
            ErrorCode::Fodc0007 => "FODC0007",
            ErrorCode::Xtse3300 => "XTSE3300",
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

    /// Appends where the error is to its description.
    #[cfg(feature = "xslt")]
    pub(crate) fn with_context(mut self, place: &str) -> Self {
        self.detail = alloc::format!("{} at {place}", self.detail).into();
        self
    }

    /// The error's code as a QName, for `err:code`.
    #[cfg(any(feature = "xquery", feature = "xslt"))]
    pub(crate) fn qname(&self) -> exi::OwnedName {
        const ERR_NS: &str = "http://www.w3.org/2005/xqt-errors";
        let name = self
            .name
            .as_deref()
            .and_then(|n| n.strip_prefix("Q{")?.split_once('}'));
        let (uri, local) = name.unwrap_or((ERR_NS, self.code.as_str()));
        let name = exi::OwnedName::new(uri, local);
        if uri == ERR_NS { name.with_prefix("err") } else { name }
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
