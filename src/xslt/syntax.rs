//! The syntax of XSLT elements.
//!
//! Every element of a module is checked against the Element Syntax
//! Summary (XSLT 4.0 Appendix C) before it is compiled.
//!
//! | Rule | Error |
//! |---|---|
//! | An element stands where it may, with what it needs | XTSE0010 |
//! | A fixed attribute value is one the attribute takes | XTSE0020 |
//! | An attribute belongs to its element | XTSE0090 |
//! | `version` is a decimal | XTSE0110 |
//! | The top level has no text and no elements without a namespace | XTSE0120, XTSE0130 |
//! | An empty element is empty | XTSE0260 |
//! | A template has `match` or `name` | XTSE0500 |
//! | `select` and content exclude each other | XTSE0620, XTSE3185, … |
//!
//! Parts written for a later version of XSLT are left alone (§3.9).

use alloc::{format, string::String, vec, vec::Vec};

use crate::error::{Error, ErrorCode, Result};
use crate::xdm::{TreeView, XdmNodeKind};
use exi::dom::NodeId;

use super::compile::{
    XSL_NS, forwards_compatible, has_content, is_xsl_element, ncname,
    parse_xsl_bool, reserved_namespace, resolve_attr_qname,
};

/// An element: its name, whether it is an instruction, its attributes
/// and its content.
///
/// An attribute is written `name[!]:[@]type`. `!` means required and
/// `@` a value template. The types are `b` boolean, `q` a name, `s`
/// names, `n` a name without prefix, `d` a decimal, `c` a character,
/// `=a,b` one of these and `~a,b` one of these or a name.
///
/// Content is a list of steps: `.` is a sequence constructor, and the
/// others are element names with `?`, `*` or `+`.
type Element = (&'static str, bool, &'static str, &'static str);

#[rustfmt::skip]
const ELEMENTS: &[Element] = &[
    ("accept", false, "component!: names!: \
         visibility!:=public,private,final,abstract,hidden", ""),
    ("accumulator", false, "name!:q initial-value!: as: streamable:b", "accumulator-rule+"),
    ("accumulator-rule", false, "match!: phase:=start,end select: capture:b", "."),
    ("analyze-string", true, "select!: regex:@ flags:@ compiled-regex:", "matching-substring? non-matching-substring? fallback*"),
    ("apply-imports", true, "", "with-param*"),
    ("apply-templates", true, "select: mode: separator:@", "sort|with-param*"),
    ("array", true, "for-each: select: use: composite:b", "."),
    ("array-member", true, "select:", "."),
    ("assert", true, "test!: select: error-code:@q", "."),
    ("attribute", true, "name!:@ namespace:@ select: separator:@ type:q \
         validation:=strict,lax,preserve,strip", "."),
    ("attribute-set", false, "name!:q use-attribute-sets:s \
         visibility:=public,private,final,abstract streamable:b", "attribute*"),
    ("break", true, "select:", "."),
    ("call-template", true, "name!:q", "with-param*"),
    ("catch", false, "errors: select:", "."),
    ("character-map", false, "name!:q use-character-maps:s", "output-character*"),
    ("choose", true, "", "when+ otherwise?"),
    ("comment", true, "select:", "."),
    ("context-item", false, "as: use:=required,optional,absent", ""),
    ("copy", true, "select: copy-namespaces:b inherit-namespaces:b \
         use-attribute-sets:s type:q \
         validation:=strict,lax,preserve,strip", "."),
    ("copy-of", true, "select!: copy-accumulators:b copy-namespaces:b type:q \
         validation:=strict,lax,preserve,strip", ""),
    ("decimal-format", false, "name:q decimal-separator: grouping-separator: infinity: \
         minus-sign: exponent-separator: NaN: percent: per-mille: \
         zero-digit:c digit:c pattern-separator:c", ""),
    ("document", true, "validation:=strict,lax,preserve,strip type:q", "."),
    ("element", true, "name!:@ namespace:@ inherit-namespaces:b \
         use-attribute-sets:s type:q \
         validation:=strict,lax,preserve,strip", "."),
    ("evaluate", true, "xpath!: as: base-uri:@ with-params: context-item: \
         namespace-context: schema-aware:@b trusted:@b", "with-param|fallback*"),
    ("expose", false, "component!: names!: \
         visibility!:=public,private,final,abstract", ""),
    ("fallback", true, "", "."),
    ("field", false, "name!: as: fixed:b required:b select:", "."),
    ("for-each", true, "select!: separator:@", "sort* ."),
    ("for-each-group", true, "select!: group-by: group-adjacent: group-starting-with: \
         group-ending-with: split-when: merge-when: composite:b \
         collation:@", "sort* ."),
    ("fork", true, "", "sequence|for-each-group|fallback*"),
    ("function", false, "name!:q as: visibility:=public,private,final,abstract \
         streamability:~unclassified,absorbing,inspection,filter,shallow-descent,deep-descent,ascent \
         override-extension-function:b override:b \
         new-each-time:=yes,true,1,no,false,0,maybe cache:b", "param* ."),
    ("global-context-item", false, "as: use:=required,optional,absent", ""),
    ("if", true, "test!: then: else:", "."),
    ("import", false, "href!:", ""),
    ("import-schema", false, "role:n namespace: schema-location:", "#any"),
    ("include", false, "href!:", ""),
    ("item-type", false, "name!:q as!: visibility:=private,public", ""),
    ("iterate", true, "select!:", "param* on-completion? ."),
    ("key", false, "name!:q match!: use: composite:b collation: range-key:", "."),
    ("map", true, "select: duplicates:", "."),
    ("map-entry", true, "key!: select:", "."),
    ("matching-substring", false, "select:", "."),
    ("merge", true, "", "merge-source+ merge-action fallback*"),
    ("merge-action", false, "", "."),
    ("merge-key", false, "select: lang:@ order:@=ascending,descending collation:@ \
         case-order:@=upper-first,lower-first \
         data-type:@~text,number", "."),
    ("merge-source", false, "name:n for-each-item: for-each-source: select!: \
         sort-before-merge:b streamable:b use-accumulators: \
         dtd-validation:b retain-location:b \
         strip-space:=all,none,conditional trust-external:b \
         validation:=strict,lax,preserve,strip type:q \
         use-xsi-schema-location:b xinclude:b", "merge-key+"),
    ("message", true, "select: terminate:@b error-code:@q", "."),
    ("mode", false, "name:q as: streamable:b use-accumulators: \
         on-no-match:=deep-copy,shallow-copy,deep-skip,shallow-skip,text-only-copy,fail \
         on-multiple-match:=use-last,fail warning-on-no-match:b \
         warning-on-multiple-match:b typed: copy-namespaces:b \
         visibility:=public,private,final", "template*"),
    ("namespace", true, "name!:@n select:", "."),
    ("namespace-alias", false, "stylesheet-prefix!: result-prefix!:", ""),
    ("next-iteration", true, "", "with-param*"),
    ("next-match", true, "", "with-param|fallback*"),
    ("non-matching-substring", false, "select:", "."),
    ("number", true, "value: select: level:=single,multiple,any count: from: \
         format:@ lang:@ letter-value:@=alphabetic,traditional \
         ordinal:@ start-at:@ grouping-separator:@c \
         grouping-size:@", ""),
    ("on-completion", false, "select:", "."),
    ("on-empty", true, "select:", "."),
    ("on-non-empty", true, "select:", "."),
    ("otherwise", false, "select:", "."),
    ("output", false, "name:q method:~xml,html,xhtml,text,json,csv,adaptive \
         allow-duplicate-names:b build-tree:b byte-order-mark:b \
         canonical:b cdata-section-elements:s csv-header:b \
         csv-quote-character: csv-separator: doctype-public: \
         doctype-system: encoding: escape-solidus:b \
         escape-uri-attributes:b html-version:d \
         include-content-type:b indent:b indent-attributes:b \
         indent-unit: item-separator: json-lines:b \
         json-node-output-method:~xml,html,xhtml,text \
         line-ending: media-type: normalization-form: \
         omit-xml-declaration:b parameter-document: \
         standalone:=yes,true,1,no,false,0,omit \
         suppress-indentation:s undeclare-prefixes:b \
         use-character-maps:s version:", ""),
    ("output-character", false, "character!:c string!:", ""),
    ("override", false, "", "template|function|variable|param|attribute-set*"),
    ("package", false, "id: name: package-version: version!:d \
         input-type-annotations:=preserve,strip,unspecified \
         declared-modes:b fixed-namespaces:", "#top"),
    ("package-location", false, "href!: path-in-archive: archive-type: is-priority:b \
         format:", ""),
    ("param", false, "name!:q select: as: required:b tunnel:b static:b", "."),
    ("perform-sort", true, "select:", "sort+ ."),
    ("preserve-space", false, "elements!:", ""),
    ("processing-instruction", true, "name!:@n select:", "."),
    ("record", true, "", "."),
    ("record-type", false, "name!:q extends:q constructor:b \
         visibility:=private,public where:", "field*"),
    ("result-document", true, "format:@q href:@ select: \
         validation:=strict,lax,preserve,strip type:q \
         method:@~xml,html,xhtml,text,json,csv,adaptive \
         allow-duplicate-names:@b build-tree:@b \
         byte-order-mark:@b canonical:@b \
         cdata-section-elements:@s csv-header:@b \
         csv-quote-character:@ csv-separator:@ doctype-public:@ \
         doctype-system:@ encoding:@ escape-solidus:@b \
         escape-uri-attributes:@b html-version:@d \
         include-content-type:@b indent:@b indent-attributes:@b \
         indent-unit:@ item-separator:@ json-lines:@b \
         json-node-output-method:@~xml,html,xhtml,text \
         line-ending:@ media-type:@ normalization-form:@ \
         omit-xml-declaration:@b parameter-document:@ \
         standalone:@=yes,true,1,no,false,0,omit \
         suppress-indentation:@s undeclare-prefixes:@b \
         use-character-maps:s output-version:@", "."),
    ("select", true, "as:", "#any"),
    ("sequence", true, "select: as:", "."),
    ("sort", false, "select: lang:@ order:@=ascending,descending collation:@ \
         stable:@b case-order:@=upper-first,lower-first \
         data-type:@~text,number", "."),
    ("source-document", true, "href!:@ dtd-validation:b retain-location:b stable:b \
         streamable:b strip-space:=all,none,conditional type:q \
         trust-external:b use-accumulators: \
         use-xsi-schema-location:b \
         validation:=strict,lax,preserve,strip xinclude:b", "."),
    ("strip-space", false, "elements!:", ""),
    ("stylesheet", false, "id: version!:d \
         input-type-annotations:=preserve,strip,unspecified \
         fixed-namespaces: main-module:", "#top"),
    ("switch", true, "select!:", "when+ otherwise? fallback*"),
    ("template", false, "match: name:q priority:d mode: as: \
         visibility:=public,private,final,abstract item-type:", "context-item? param* ."),
    ("text", true, "select: separator:@ cdata:@b disable-output-escaping:b", "."),
    ("transform", false, "id: version!:d \
         input-type-annotations:=preserve,strip,unspecified \
         fixed-namespaces: main-module:", "#top"),
    ("try", true, "select: rollback-output:b", ". catch catch|fallback*"),
    ("use-package", false, "name!: package-version:", "package-location|accept|override|with-param*"),
    ("value-of", true, "select: separator:@ cdata:@b disable-output-escaping:b", "."),
    ("variable", true, "name!:q select: as: static:b \
         visibility:=public,private,final,abstract", "."),
    ("when", false, "test!: select:", "."),
    ("where-populated", true, "", "."),
    ("with-param", false, "name!:q select: as: tunnel:b", "."),
];

/// Attributes every XSLT element takes (§3.6).
const STANDARD: &[&str] = &[
    "default-collation",
    "default-mode",
    "default-validation",
    "exclude-result-prefixes",
    "expand-text",
    "extension-element-prefixes",
    "schema-role",
    "use-when",
    "version",
    "xpath-default-namespace",
];

/// What the top level of a stylesheet holds (§3.7.1).
const DECLARATIONS: &[&str] = &[
    "accumulator",
    "attribute-set",
    "character-map",
    "decimal-format",
    "expose",
    "function",
    "global-context-item",
    "import",
    "import-schema",
    "include",
    "item-type",
    "key",
    "mode",
    "namespace-alias",
    "output",
    "param",
    "preserve-space",
    "record-type",
    "strip-space",
    "template",
    "use-package",
    "variable",
];

fn error(code: ErrorCode, message: String) -> Error {
    Error::new(code, message)
}

/// Checks `el` and everything in it.
pub(super) fn check(el: NodeId, view: &TreeView<'_, '_>) -> Result<()> {
    let mut pending = vec![el];
    while let Some(n) = pending.pop() {
        if view.kind(n) != Some(XdmNodeKind::Element)
            || is_xsl_element(n, view, "note")
        {
            continue;
        }
        let Some(name) = view.node_name(n) else { continue };
        if !forwards_compatible(n, view) {
            if name.uri() == XSL_NS {
                element(n, name.local_name(), view)?;
            } else {
                literal(n, view)?;
            }
        }
        pending.extend(view.children(n).into_iter().rev());
    }
    Ok(())
}

/// Checks the XSLT attributes of a literal result element (§11.1).
fn literal(el: NodeId, view: &TreeView<'_, '_>) -> Result<()> {
    for attr in view.attributes(el) {
        let Some(name) = view.node_name(attr) else { continue };
        let local = name.local_name();
        if name.uri() == XSL_NS
            && !STANDARD.contains(&local)
            && !matches!(
                local,
                "use-attribute-sets"
                    | "inherit-namespaces"
                    | "type"
                    | "validation"
                    | "on-empty"
                    | "on-non-empty"
            )
        {
            return Err(error(
                ErrorCode::Xtse0805,
                format!("no attribute xsl:{local} on a literal element"),
            ));
        }
        if name.uri() == XSL_NS && local == "inherit-namespaces" {
            parse_xsl_bool(&view.string_value(attr), local)?;
        }
    }
    for child in view.children(el) {
        let Some(name) = view.node_name(child) else { continue };
        if view.kind(child) == Some(XdmNodeKind::Element)
            && name.uri() == XSL_NS
            && name.local_name() != "note"
            && ELEMENTS.iter().any(|e| !e.1 && e.0 == name.local_name())
        {
            return Err(misplaced(name.local_name()));
        }
    }
    Ok(())
}

fn misplaced(local: &str) -> Error {
    let code = match local {
        "include" => ErrorCode::Xtse0170,
        "import" => ErrorCode::Xtse0190,
        _ => ErrorCode::Xtse0010,
    };
    error(code, format!("xsl:{local} may not stand here"))
}

fn element(el: NodeId, local: &str, view: &TreeView<'_, '_>) -> Result<()> {
    let Some(&(_, _, attributes, content)) =
        ELEMENTS.iter().find(|e| e.0 == local)
    else {
        return Err(error(
            ErrorCode::Xtse0010,
            format!("XSLT has no element xsl:{local}"),
        ));
    };
    check_attributes(el, local, attributes, view)?;
    match content {
        "#any" => {}
        "#top" => top_level(el, local, view)?,
        "" => {
            if has_content(el, view) {
                return Err(error(
                    ErrorCode::Xtse0260,
                    format!("xsl:{local} must be empty"),
                ));
            }
        }
        _ => check_content(el, local, content, view)?,
    }
    rules(el, local, view)
}

fn check_attributes(
    el: NodeId,
    local: &str,
    attributes: &str,
    view: &TreeView<'_, '_>,
) -> Result<()> {
    let known = || {
        attributes.split_ascii_whitespace().filter_map(|a| {
            let (name, ty) = a.split_once(':')?;
            Some(match name.strip_suffix('!') {
                Some(name) => (name, true, ty),
                None => (name, false, ty),
            })
        })
    };
    for attr in view.attributes(el) {
        let Some(name) = view.node_name(attr) else { continue };
        if !name.uri().is_empty() && name.uri() != XSL_NS {
            continue;
        }
        let key = name.local_name();
        // Forwards compatibility ends before XSLT 4.0, so a version
        // that is no number is always wrong.
        let value = view.string_value(attr);
        if local == "record" {
            if name.uri().is_empty() {
                continue;
            }
            if name.uri() == XSL_NS
                && (key == "duplicates" || STANDARD.contains(&key))
            {
                continue;
            }
        }
        if key == "version"
            && local != "output"
            && (value.trim().parse::<f64>().is_err()
                || value.contains(|c: char| c.is_ascii_alphabetic()))
        {
            return Err(error(
                ErrorCode::Xtse0110,
                format!("version {value:?} is not a number"),
            ));
        }
        if name.uri().is_empty() && key == "expand-text" {
            parse_xsl_bool(&value, key)?;
        }
        if let Some((_, _, ty)) =
            known().find(|k| name.uri().is_empty() && k.0 == key)
        {
            check_value(el, local, key, &value, ty, view)?;
        } else if !name.uri().is_empty() || !STANDARD.contains(&key) {
            return Err(error(
                ErrorCode::Xtse0090,
                format!("unexpected attribute {key} on xsl:{local}"),
            ));
        }
    }
    for (name, required, _) in known() {
        if required && view.document().attribute(el, name).is_none() {
            return Err(error(
                ErrorCode::Xtse0010,
                format!("xsl:{local} missing '{name}'"),
            ));
        }
    }
    Ok(())
}

fn check_value(
    el: NodeId,
    local: &str,
    key: &str,
    value: &str,
    ty: &str,
    view: &TreeView<'_, '_>,
) -> Result<()> {
    let (template, ty) = match ty.strip_prefix('@') {
        Some(ty) => (true, ty),
        None => (false, ty),
    };
    if template && value.contains(['{', '}']) {
        return Ok(());
    }
    let word = value.trim_matches([' ', '\t', '\r', '\n']);
    let invalid = || {
        error(
            ErrorCode::Xtse0020,
            format!("invalid value {value:?} for {key} of xsl:{local}"),
        )
    };
    let name = |raw: &str| resolve_attr_qname(raw, el, view).map(drop);
    let ok = match ty.as_bytes().first() {
        None => true,
        Some(b'b') => parse_xsl_bool(value, key).is_ok(),
        // A bad name made by a template is a dynamic error.
        Some(b'q') if template => true,
        Some(b'q') => {
            // Reported with codes of their own.
            if matches!(key, "type") {
                return Ok(());
            }
            name(word)?;
            true
        }
        Some(b's') if template || key == "use-attribute-sets" => true,
        Some(b's') => {
            for raw in word.split_ascii_whitespace() {
                if !raw.starts_with('#') {
                    name(raw)?;
                }
            }
            true
        }
        Some(b'n') => template || ncname(word),
        Some(b'd') if key == "version" => true,
        Some(b'd') => {
            let ok = word.parse::<f64>().is_ok()
                && word
                    .bytes()
                    .all(|b| b.is_ascii_digit() || b"+-.".contains(&b));
            if !ok && key == "priority" {
                return Err(error(
                    ErrorCode::Xtse0530,
                    format!("invalid priority {value:?}"),
                ));
            }
            ok
        }
        Some(b'c') => value.chars().count() == 1,
        Some(b'=') => ty[1..].split(',').any(|v| v == word),
        Some(b'~') => {
            ty[1..].split(',').any(|v| v == word)
                || (word.contains([':', '{'])) && name(word).is_ok()
        }
        _ => true,
    };
    if !ok && local == "output" && key == "method" {
        return Err(error(
            ErrorCode::Xtse1570,
            format!("invalid output method {value:?}"),
        ));
    }
    if ok { Ok(()) } else { Err(invalid()) }
}

/// The children of a stylesheet or package (§3.7).
fn top_level(el: NodeId, local: &str, view: &TreeView<'_, '_>) -> Result<()> {
    for child in view.children(el) {
        match view.kind(child) {
            Some(XdmNodeKind::Text)
                if !view.string_value(child).trim().is_empty() =>
            {
                return Err(error(
                    ErrorCode::Xtse0120,
                    format!("xsl:{local} holds text"),
                ));
            }
            Some(XdmNodeKind::Element) => {
                let Some(name) = view.node_name(child) else { continue };
                if name.uri().is_empty() {
                    return Err(error(
                        ErrorCode::Xtse0130,
                        format!(
                            "the top-level element {} has no namespace",
                            name.local_name()
                        ),
                    ));
                }
                let known = DECLARATIONS.contains(&name.local_name())
                    && (name.local_name() != "expose" || local == "package")
                    || name.local_name() == "note";
                if name.uri() == XSL_NS
                    && !known
                    && !forwards_compatible(child, view)
                {
                    return Err(misplaced(name.local_name()));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Matches the children of `el` with the steps of `content`.
fn check_content(
    el: NodeId,
    local: &str,
    content: &str,
    view: &TreeView<'_, '_>,
) -> Result<()> {
    let steps: Vec<(&str, u8)> = content
        .split_ascii_whitespace()
        .map(|s| match s.as_bytes()[s.len() - 1] {
            c @ (b'?' | b'*' | b'+') => (&s[..s.len() - 1], c),
            _ => (s, b'1'),
        })
        .collect();
    let missing = |step: &str| {
        // Two rules have codes of their own.
        error(ErrorCode::Xtse0010, format!("xsl:{local} needs xsl:{step}"))
    };
    let (mut at, mut count) = (0, 0);
    for child in view.children(el) {
        let text = match view.kind(child) {
            Some(XdmNodeKind::Element) => false,
            Some(XdmNodeKind::Text) => {
                if view.string_value(child).trim().is_empty() {
                    continue;
                }
                true
            }
            _ => continue,
        };
        let name = view.node_name(child).filter(|_| !text);
        let xsl = name.filter(|n| n.uri() == XSL_NS).map(|n| n.local_name());
        if xsl == Some("note") || !text && forwards_compatible(child, view) {
            continue;
        }
        loop {
            let Some(&(step, times)) = steps.get(at) else {
                return Err(match xsl {
                    Some(name) => misplaced(name),
                    None => error(
                        ErrorCode::Xtse0010,
                        format!("unexpected content in xsl:{local}"),
                    ),
                });
            };
            let hit = match xsl {
                _ if step == "." => xsl.is_none_or(|x| {
                    // An unknown element may have xsl:fallback.
                    !ELEMENTS.iter().any(|e| !e.1 && e.0 == x)
                }),
                Some(x) => step.split('|').any(|s| s == x),
                None => false,
            };
            if hit && (step == "." || count == 0 || b"*+".contains(&times)) {
                count += 1;
                break;
            }
            if count == 0 && step != "." && b"1+".contains(&times) {
                return Err(missing(step));
            }
            at += 1;
            count = 0;
        }
    }
    let rest = steps.iter().enumerate().skip(at);
    for (i, (step, times)) in rest {
        if *step != "." && b"1+".contains(times) && (i > at || count == 0) {
            return Err(missing(step));
        }
    }
    Ok(())
}

/// Rules for single elements that the summary does not show.
fn rules(el: NodeId, local: &str, view: &TreeView<'_, '_>) -> Result<()> {
    let doc = view.document();
    let has = |name: &str| doc.attribute(el, name).is_some();
    let element = |n: &NodeId| view.kind(*n) == Some(XdmNodeKind::Element);
    let holds = |name: &str| {
        view.children(el).iter().any(|&c| is_xsl_element(c, view, name))
    };
    // Whether there is content besides these elements.
    let content = |ignored: &[&str]| {
        view.children(el).into_iter().any(|c| {
            let ignore = ignored
                .iter()
                .chain(&["note"])
                .any(|l| is_xsl_element(c, view, l));
            match view.kind(c) {
                Some(XdmNodeKind::Element) => !ignore,
                Some(XdmNodeKind::Text) => {
                    !view.string_value(c).trim().is_empty()
                }
                _ => false,
            }
        })
    };
    let fail = |code, message: &str| {
        Err(error(code, format!("xsl:{local}: {message}")))
    };
    if let Some(raw) = doc.attribute(el, "name") {
        let named = matches!(
            local,
            "template"
                | "mode"
                | "attribute-set"
                | "key"
                | "decimal-format"
                | "variable"
                | "param"
                | "function"
                | "output"
                | "accumulator"
                | "character-map"
        );
        if named {
            let name = resolve_attr_qname(&raw, el, view)?;
            let q = name.as_name();
            if reserved_namespace(q.uri())
                && !(local == "template" && q.is(XSL_NS, "initial-template"))
            {
                return fail(
                    ErrorCode::Xtse0080,
                    "the name uses a reserved namespace",
                );
            }
        }
    }
    if matches!(local, "break" | "next-iteration") && !is_tail(el, view) {
        return fail(ErrorCode::Xtse3120, "not at the end of xsl:iterate");
    }
    if local == "next-iteration" {
        let mut iterate = el;
        while !is_xsl_element(iterate, view, "iterate") {
            let Some(parent) = view.parent(iterate) else { break };
            iterate = parent;
        }
        let named = |n: NodeId, kind: &str| -> Result<Vec<exi::OwnedName>> {
            view.children(n)
                .into_iter()
                .filter(|&c| is_xsl_element(c, view, kind))
                .filter_map(|c| {
                    let raw = doc.attribute(c, "name")?;
                    Some(
                        resolve_attr_qname(&raw, c, view)
                            .map(|n| n.as_name().to_owned()),
                    )
                })
                .collect()
        };
        let known = named(iterate, "param")?;
        let unknown = named(el, "with-param")?
            .into_iter()
            .any(|n| !known.iter().any(|k| k.as_name() == n.as_name()));
        if unknown {
            return fail(
                ErrorCode::Xtse3130,
                "xsl:iterate has no such parameter",
            );
        }
    }
    if local == "apply-imports" {
        let mut up = view.parent(el);
        while let Some(n) = up {
            if is_xsl_element(n, view, "override") {
                return fail(
                    ErrorCode::Xtse3460,
                    "an overriding rule has nothing to import",
                );
            }
            up = view.parent(n);
        }
    }
    match local {
        "template" => {
            if !has("match") {
                let mode = view
                    .parent(el)
                    .is_some_and(|p| is_xsl_element(p, view, "mode"));
                if mode {
                    return fail(ErrorCode::Xtse4010, "needs 'match'");
                }
                if !has("name") || has("mode") || has("priority") {
                    return fail(
                        ErrorCode::Xtse0500,
                        "needs 'match', or 'name' alone",
                    );
                }
            }
            if !has("name") && has("visibility") {
                return fail(ErrorCode::Xtse0500, "'visibility' needs 'name'");
            }
            let item = view
                .children(el)
                .into_iter()
                .find(|c| is_xsl_element(*c, view, "context-item"));
            if let Some(item) = item {
                let used = doc.attribute(item, "use");
                if !has("name")
                    && used.as_deref().map(str::trim) != Some("required")
                {
                    return fail(
                        ErrorCode::Xtse0020,
                        "a template rule requires its context item",
                    );
                }
            }
        }
        "context-item" | "global-context-item" => {
            let used = doc.attribute(el, "use");
            if used.as_deref().map(str::trim) == Some("absent") && has("as") {
                let code = if local == "context-item" {
                    ErrorCode::Xtse3088
                } else {
                    ErrorCode::Xtse3089
                };
                return fail(code, "'as' has no use with use=\"absent\"");
            }
        }
        "mode" => {
            let rules: Vec<NodeId> =
                view.children(el).into_iter().filter(element).collect();
            if rules.is_empty() {
                return Ok(());
            }
            let Some(mode) = doc.attribute(el, "name") else {
                return fail(ErrorCode::Xtse4005, "needs 'name'");
            };
            let mode = resolve_attr_qname(&mode, el, view)?;
            for n in core::iter::once(el).chain(rules.iter().copied()) {
                let Some(raw) = doc.attribute(n, "default-mode") else {
                    continue;
                };
                if !resolve_attr_qname(&raw, n, view)
                    .is_ok_and(|m| m.as_name() == mode.as_name())
                {
                    return fail(
                        ErrorCode::Xtse4015,
                        "'default-mode' names another mode",
                    );
                }
            }
            for n in rules {
                if doc.attribute(n, "name").is_some()
                    || doc.attribute(n, "mode").is_some()
                    || doc.attribute(n, "match").is_none()
                {
                    return fail(
                        ErrorCode::Xtse4010,
                        "holds a template with 'name' or 'mode'",
                    );
                }
            }
        }
        "analyze-string" => {
            if !holds("matching-substring") && !holds("non-matching-substring")
            {
                return fail(ErrorCode::Xtse1130, "needs a substring element");
            }
        }
        "call-template" | "apply-templates" | "apply-imports"
        | "next-match" | "next-iteration" | "evaluate" => {
            let mut names = Vec::new();
            for c in view.children(el) {
                if !is_xsl_element(c, view, "with-param") {
                    continue;
                }
                let Some(raw) = doc.attribute(c, "name") else { continue };
                let name = resolve_attr_qname(&raw, c, view)?;
                let name = name.as_name();
                let name = exi::OwnedName::new(name.uri(), name.local_name());
                if names.contains(&name) {
                    return fail(
                        ErrorCode::Xtse0670,
                        "two parameters with one name",
                    );
                }
                names.push(name.as_name().to_owned());
            }
        }
        "variable" | "param" | "with-param"
            if has("select") && content(&[]) =>
        {
            return fail(ErrorCode::Xtse0620, "'select' and content");
        }
        "try" if has("select") && content(&["catch", "fallback"]) => {
            return fail(ErrorCode::Xtse3140, "'select' and content");
        }
        "catch" if has("select") && content(&[]) => {
            return fail(ErrorCode::Xtse3150, "'select' and content");
        }
        "sequence"
        | "on-empty"
        | "on-non-empty"
        | "when"
        | "otherwise"
        | "matching-substring"
        | "non-matching-substring"
        | "map"
        | "map-entry"
        | "array"
        | "array-member"
        | "result-document"
        | "record"
            if has("select") && content(&["fallback"]) =>
        {
            return fail(ErrorCode::Xtse3185, "'select' and content");
        }
        "accumulator-rule" => {
            let flag = |name: &str| {
                doc.attribute(el, name)
                    .is_some_and(|v| parse_xsl_bool(&v, name) == Ok(true))
            };
            let phase = doc.attribute(el, "phase");
            if flag("capture")
                && phase.as_deref().map(str::trim) != Some("end")
            {
                return fail(
                    ErrorCode::Xtse3355,
                    "'capture' needs phase=\"end\"",
                );
            }
        }
        _ => {}
    }
    Ok(())
}

/// Whether nothing in the body of `xsl:iterate` follows `el`, which
/// ends it or one of its rounds (§8.2).
fn is_tail(el: NodeId, view: &TreeView<'_, '_>) -> bool {
    let any = |n: NodeId, names: &[&str]| {
        names.iter().any(|l| is_xsl_element(n, view, l))
    };
    let mut cur = el;
    loop {
        let Some(parent) = view.parent(cur) else { return false };
        // The other branches are not run after this one.
        let branches = any(parent, &["choose", "switch"]);
        let last = view
            .children(parent)
            .into_iter()
            .skip_while(|&n| n != cur)
            .skip(1)
            .all(|n| match view.kind(n) {
                Some(XdmNodeKind::Element) => {
                    branches || any(n, &["note", "catch", "fallback"])
                }
                Some(XdmNodeKind::Text) => {
                    view.string_value(n).trim().is_empty()
                }
                _ => true,
            });
        if !last {
            return false;
        }
        if any(parent, &["iterate"]) {
            return true;
        }
        if !any(
            parent,
            &["if", "choose", "when", "otherwise", "switch", "try", "catch"],
        ) {
            return false;
        }
        cur = parent;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use exi::dom::Document;
    use exi::strings::{GlobalConfig, GlobalStrings};

    fn code(body: &str) -> Option<ErrorCode> {
        let pool = GlobalStrings::new(GlobalConfig::new()).unwrap();
        let text = format!(
            "<xsl:stylesheet version='4.0' xmlns:xsl='{XSL_NS}'>\
             {body}</xsl:stylesheet>"
        );
        let doc = Document::parse_xml(&pool, text.as_bytes()).unwrap();
        check(doc.root().unwrap(), &TreeView::new(&doc))
            .err()
            .map(|e| e.code())
    }

    #[test]
    fn elements_follow_the_syntax_summary() {
        let named = |body: &str| {
            code(&format!("<xsl:template name='t'>{body}</xsl:template>"))
        };
        assert_eq!(named("<a><xsl:value-of select='1'/>b</a>"), None);
        assert_eq!(named("<xsl:when test='1'/>"), Some(ErrorCode::Xtse0010));
        assert_eq!(named("<xsl:value-of x='1'/>"), Some(ErrorCode::Xtse0090));
        assert_eq!(named("<xsl:choose/>"), Some(ErrorCode::Xtse0010));
        assert_eq!(
            named("<xsl:choose><xsl:when test='1'/>x</xsl:choose>"),
            Some(ErrorCode::Xtse0010)
        );
        assert_eq!(
            named("<xsl:copy-of select='1'>x</xsl:copy-of>"),
            Some(ErrorCode::Xtse0260)
        );
        assert_eq!(
            named("<xsl:try>x<xsl:catch/><xsl:catch/></xsl:try>"),
            None
        );
        assert_eq!(
            named("<xsl:element name='a' inherit-namespaces='maybe'/>"),
            Some(ErrorCode::Xtse0020)
        );
        assert_eq!(code("x"), Some(ErrorCode::Xtse0120));
        assert_eq!(code("<x/>"), Some(ErrorCode::Xtse0130));
        assert_eq!(code("<xsl:template/>"), Some(ErrorCode::Xtse0500));
        assert_eq!(code("<xsl:mode version='9' x='1'/>"), None);
    }
}
