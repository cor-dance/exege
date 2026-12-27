// JSON functions and text resources (F&O 4.0 §14.8 and §17.5).
//
// | Function | Notes |
// |---|---|
// | `parse-json`, `json-doc` | Options `liberal`, `duplicates`, `escape`, `fallback`, `null`, `number-parser` |
// | `json-to-xml` | Options `liberal`, `duplicates` (default `retain`, no `use-last`), `escape`, `fallback`, `validate` |
// | `xml-to-json` | Option `indent` |
// | `unparsed-text`, `-lines`, `-available` | Through the context's `TextResolver` |
//
// Option values of the wrong type raise XPTY0004 and unknown values
// FOJS0005. Unknown option keys are ignored (§17.5.1). `escape` with
// `fallback` is FOJS0005, because the fallback is never called when
// escapes are kept. `validate` needs a schema-aware processor, which
// this is not, so `validate: true()` raises FOJS0004.
use super::*;
use crate::xpath::json::{self, Duplicates, Json, JsonOptions};

/// Runs a JSON or text resource function, or returns `None` for any
/// other name.
pub(super) fn call<'g>(
    local: &str,
    vals: &[Sequence],
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Option<Result<Sequence>> {
    Some(match (local, vals) {
        ("parse-json", [text] | [text, _]) => {
            parse_json(text, vals.get(1), ctx, host)
        }
        ("json-doc", [href] | [href, _]) => raw_text(href, None, ctx)
            .and_then(|text| match text {
                Some(text) => parse_json(
                    &Sequence::from(Atomic::string(&text)),
                    vals.get(1),
                    ctx,
                    host,
                ),
                None => Ok(Sequence::empty()),
            }),
        ("json-to-xml", [text] | [text, _]) => {
            json_to_xml(text, vals.get(1), ctx, host)
        }
        ("xml-to-json", [node] | [node, _]) => {
            xml_to_json(node, vals.get(1), ctx)
        }
        ("unparsed-text", [href] | [href, _]) => {
            text_arg(href, vals.get(1), ctx).map(|t| match t {
                Some(t) => Sequence::from(Atomic::string(&t)),
                None => Sequence::empty(),
            })
        }
        ("unparsed-text-lines", [href] | [href, _]) => {
            text_arg(href, vals.get(1), ctx).map(|t| {
                lines(&t.unwrap_or_default())
                    .map(|l| Item::from(Atomic::string(l)))
                    .collect()
            })
        }
        ("unparsed-text-available", [href] | [href, _]) => {
            match text_arg(href, vals.get(1), ctx) {
                Err(e)
                    if !matches!(
                        e.code(),
                        ErrorCode::Fout1170
                            | ErrorCode::Fout1190
                            | ErrorCode::Fout1200
                    ) =>
                {
                    Err(e)
                }
                result => Ok(Sequence::from(Atomic::boolean(matches!(
                    result,
                    Ok(Some(_))
                )))),
            }
        }
        _ => return None,
    })
}

/// Splits text into lines at CRLF, CR or LF. A final line ending
/// does not start another line.
fn lines(text: &str) -> impl Iterator<Item = &str> {
    let text = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix(['\n', '\r']))
        .unwrap_or(text);
    let mut rest = (!text.is_empty()).then_some(text);
    core::iter::from_fn(move || {
        let s = rest?;
        match s.find(['\r', '\n']) {
            Some(i) => {
                let skip = if s[i..].starts_with("\r\n") { 2 } else { 1 };
                rest = Some(&s[i + skip..]);
                Some(&s[..i])
            }
            None => {
                rest = None;
                Some(s)
            }
        }
    })
}

/// Fetches the text named by `href` through the context's resolver.
/// An empty `href` gives `None`.
/// The text a URI names, which a function returns as a string.
fn text_arg(
    href: &Sequence,
    encoding: Option<&Sequence>,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Option<String>> {
    let text = raw_text(href, encoding, ctx)?;
    if let Some(c) =
        text.as_ref().and_then(|t| t.chars().find(|&c| !is_xml_char(c as u32)))
    {
        return Err(Error::new(
            ErrorCode::Fout1190,
            format!("U+{:04X} is not an XML character", c as u32),
        ));
    }
    Ok(text)
}

/// The text a URI names. JSON has its own rules for the characters.
fn raw_text(
    href: &Sequence,
    encoding: Option<&Sequence>,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Option<String>> {
    let encoding = encoding.map(|e| string_arg(e, ctx)).transpose()?;
    if href.is_empty() {
        return Ok(None);
    }
    let uri = string_arg(href, ctx)?;
    // §14.8.1: a fragment identifier makes the URI invalid.
    if uri.contains('#') {
        return Err(Error::new(
            ErrorCode::Fout1170,
            format!("fragment in text URI {uri}"),
        ));
    }
    if ctx.sandboxed {
        return Err(super::untrusted(&uri));
    }
    let Some(resolver) = &ctx.text else {
        return Err(Error::new(
            ErrorCode::Fout1170,
            format!("no text resolver for {uri}"),
        ));
    };
    let uri = match ctx.static_ctx.base_uri() {
        Some(base) => uri::resolve_ref(&uri, Some(base))
            .map_err(|e| Error::new(ErrorCode::Fout1170, e.to_string()))?,
        None => uri,
    };
    let text = resolver.text(&uri, encoding.as_deref())?;
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(&text);
    Ok(Some(text.into()))
}

/// The options map, or `None` when absent or empty.
fn options(seq: Option<&Sequence>) -> Result<Option<&XdmMap>> {
    match seq {
        None => Ok(None),
        Some(s) if s.is_empty() => Ok(None),
        Some(s) => single_map(s).map(Some),
    }
}

fn get<'m>(map: Option<&'m XdmMap>, key: &str) -> Option<&'m Sequence> {
    map?.get(&Atomic::string(key))
}

fn type_error(key: &str, want: &str) -> Error {
    Error::new(ErrorCode::Xpty0004, format!("option '{key}' must be {want}"))
}

fn bool_option(map: Option<&XdmMap>, key: &str) -> Result<Option<bool>> {
    let Some(seq) = get(map, key) else {
        return Ok(None);
    };
    match seq.first().and_then(Item::as_atomic) {
        Some(Atomic::Boolean(b)) if seq.len() == 1 => Ok(Some(*b)),
        _ => Err(type_error(key, "an xs:boolean")),
    }
}

fn function_option<'m>(
    map: Option<&'m XdmMap>,
    key: &str,
) -> Result<Option<&'m Item>> {
    let Some(seq) = get(map, key) else {
        return Ok(None);
    };
    match seq.first() {
        Some(item @ (Item::Map(_) | Item::Array(_))) if seq.len() == 1 => {
            Ok(Some(item))
        }
        Some(item @ Item::Function(f)) if seq.len() == 1 && f.arity() == 1 => {
            Ok(Some(item))
        }
        _ => Err(type_error(key, "a function with one argument")),
    }
}

/// Reads the options shared by `parse-json` and `json-to-xml`.
fn json_options(
    map: Option<&XdmMap>,
    default: Duplicates,
) -> Result<(JsonOptions, Option<&Item>)> {
    let mut opts =
        JsonOptions { duplicates: default, ..JsonOptions::default() };
    if let Some(b) = bool_option(map, "liberal")? {
        opts.liberal = b;
    }
    if let Some(b) = bool_option(map, "escape")? {
        opts.escape = b;
    }
    if let Some(seq) = get(map, "duplicates") {
        let name = match seq.first().and_then(Item::as_atomic) {
            Some(
                Atomic::String(s)
                | Atomic::DerivedString(s, _)
                | Atomic::UntypedAtomic(s),
            ) if seq.len() == 1 => s.clone(),
            _ => return Err(type_error("duplicates", "an xs:string")),
        };
        opts.duplicates = Duplicates::from_name(&name).ok_or_else(|| {
            Error::new(
                ErrorCode::Fojs0005,
                format!("unknown duplicates option '{name}'"),
            )
        })?;
    }
    let fallback = function_option(map, "fallback")?;
    if opts.escape && fallback.is_some() {
        return Err(Error::new(
            ErrorCode::Fojs0005,
            "escape and fallback cannot be used together",
        ));
    }
    Ok((opts, fallback))
}

/// Parses `text` with `opts`, calling `fallback` as an XPath function.
fn parse_with<'g>(
    text: &str,
    opts: &JsonOptions,
    fallback: Option<&Item>,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Json> {
    let mut call = |escape: &str| -> Result<String> {
        let Some(f) = fallback else {
            return Ok(String::from("\u{FFFD}"));
        };
        let arg = Sequence::from(Atomic::string(escape));
        let out = eval_call_item(f, &[arg], ctx, host)?;
        if !ctx.static_ctx.xpath31 {
            return match out.first() {
                Some(Item::Map(_) | Item::Function(_)) if out.len() == 1 => {
                    Err(Error::new(
                        ErrorCode::Foty0013,
                        "the fallback function gave a function",
                    ))
                }
                _ => Ok(single_atomic(&out, ctx)?.to_xpath_string()),
            };
        }
        match out.first().and_then(Item::as_atomic) {
            Some(
                Atomic::String(s)
                | Atomic::DerivedString(s, _)
                | Atomic::UntypedAtomic(s),
            ) if out.len() == 1 => Ok(s.to_string()),
            _ => Err(type_error("fallback", "a function returning xs:string")),
        }
    };
    json::parse(text, opts, &mut call)
}

fn input_text(
    text: &Sequence,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Option<String>> {
    if text.is_empty() {
        return Ok(None);
    }
    Ok(Some(single_atomic(text, ctx)?.to_xpath_string()))
}

fn parse_json<'g>(
    text: &Sequence,
    options_seq: Option<&Sequence>,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    let checked = checked_options(options_seq, &PARSE_JSON, ctx)?;
    let map = options(checked.as_ref().or(options_seq))?;
    let (mut opts, fallback) = json_options(map, Duplicates::UseFirst)?;
    opts.controls = !ctx.static_ctx.xpath31;
    if opts.duplicates == Duplicates::Retain {
        return Err(Error::new(
            ErrorCode::Fojs0005,
            "parse-json cannot retain duplicate keys",
        ));
    }
    let number_parser = function_option(map, "number-parser")?;
    let null = get(map, "null").cloned().unwrap_or_default();
    let Some(text) = input_text(text, ctx)? else {
        return Ok(Sequence::empty());
    };
    let json = parse_with(&text, &opts, fallback, ctx, host)?;
    let format = get(map, "number-format")
        .and_then(Sequence::first)
        .and_then(Item::as_atomic)
        .map(Atomic::to_xpath_string);
    let mut number = |n: &str| match number_parser {
        None => {
            let decimal = !n.contains(['e', 'E']);
            let number = match format.as_deref() {
                Some("decimal") if !decimal => {
                    Atomic::Double(n.parse().map_err(|_| {
                        Error::new(ErrorCode::Fojs0001, "invalid JSON number")
                    })?)
                }
                Some("decimal" | "adaptive") if decimal => Atomic::string(n),
                _ => return json::double_value(n),
            };
            let number = cast::convert(number, "decimal", ctx)?;
            Ok(match Integer::parse(&number.to_xpath_string()) {
                Ok(n) => Atomic::Integer(n).into(),
                Err(_) => number.into(),
            })
        }
        Some(f) => {
            let arg = Sequence::from(Atomic::UntypedAtomic(n.into()));
            eval_call_item(f, &[arg], ctx, host)
        }
    };
    json::to_sequence(&json, &mut number, &null)
}

fn json_to_xml<'g>(
    text: &Sequence,
    options_seq: Option<&Sequence>,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    let checked = checked_options(options_seq, &JSON_TO_XML, ctx)?;
    let map = options(checked.as_ref().or(options_seq))?;
    let validate = bool_option(map, "validate")? == Some(true);
    let default_dups =
        if validate { Duplicates::Reject } else { Duplicates::Retain };
    let (mut opts, fallback) = json_options(map, default_dups)?;
    // XML 1.1 has these characters, but `fallback` replaces them.
    opts.controls = !ctx.static_ctx.xpath31 && fallback.is_none();
    // The XML form can repeat keys, so it has no use-last (§17.5.3).
    if opts.duplicates == Duplicates::UseLast {
        return Err(Error::new(
            ErrorCode::Fojs0005,
            "json-to-xml has no use-last option",
        ));
    }
    if validate && opts.duplicates == Duplicates::Retain {
        return Err(Error::new(
            ErrorCode::Fojs0005,
            "json-to-xml cannot retain duplicates when validate is true",
        ));
    }
    let Some(text) = input_text(text, ctx)? else {
        return Ok(Sequence::empty());
    };
    let json = parse_with(&text, &opts, fallback, ctx, host)?;
    let strings = ctx.docs.strings().ok_or_else(|| {
        Error::new(
            ErrorCode::Xpty0004,
            "no string pool for new documents; see DocSet::with_strings",
        )
    })?;
    let doc = json::to_document(&json, strings, opts.escape)?;
    let node = doc.document_node();
    if validate {
        let mut types = BTreeMap::new();
        let view = TreeView::new(&doc);
        for el in view.descendants(node) {
            if view.kind(el) == Some(XdmNodeKind::Element) {
                if let Some(n) = view.node_name(el) {
                    if n.uri() == FN_NS {
                        let ty = match n.local_name() {
                            "map" => "mapType",
                            "array" => "arrayType",
                            "string" => "stringType",
                            "number" => "numberType",
                            "boolean" => "booleanType",
                            "null" => "nullType",
                            _ => continue,
                        };
                        types.insert(el, OwnedName::new(FN_NS, ty));
                    }
                }
                for attr in view.attributes(el) {
                    if let Some(an) = view.node_name(attr) {
                        if an.uri().is_empty() {
                            let ty = match an.local_name() {
                                "key" => "string",
                                "escaped" | "escaped-key" => "boolean",
                                _ => continue,
                            };
                            types.insert(attr, OwnedName::new(XS_NS, ty));
                        }
                    }
                }
            }
        }
        let id = ctx.docs.store_detached(
            doc,
            false,
            ctx.static_ctx.base_uri(),
            crate::xdm::tree::Detached { holder: false, isolated: Vec::new(), types },
        );
        return Ok(Sequence::from(Node::dom(id, node)));
    }
    let id = ctx.docs.store_created(doc, false, ctx.static_ctx.base_uri());
    Ok(Sequence::from(Node::dom(id, node)))
}

fn xml_to_json(
    node: &Sequence,
    options_seq: Option<&Sequence>,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    let checked = checked_options(options_seq, &XML_TO_JSON, ctx)?;
    let map = options(checked.as_ref().or(options_seq))?;
    let solidus = bool_option(map, "escape-solidus")?.unwrap_or(true);
    let indent = bool_option(map, "indent")?.unwrap_or(false);
    if node.is_empty() {
        return Ok(Sequence::empty());
    }
    let Some(Item::Node(n)) = single_item(node).ok() else {
        return Err(Error::new(ErrorCode::Xpty0004, "expected a node"));
    };
    let Some((doc, id)) = n.as_dom() else {
        return Err(Error::new(
            ErrorCode::Fojs0006,
            "a namespace node is not JSON",
        ));
    };
    let view = ctx.view(doc)?;
    let xpath31 = ctx.static_ctx.xpath31;
    let text = json::xml_to_json_with(&view, id, indent, xpath31, solidus)?;
    Ok(Sequence::from(Atomic::string(&text)))
}

const PARSE_JSON: [(&str, &str); 6] = [
    ("liberal", "xs:boolean"),
    ("duplicates", "xs:string"),
    ("escape", "xs:boolean"),
    ("fallback", "(fn(xs:string) as xs:anyAtomicType)?"),
    ("null", "item()?"),
    ("number-format", "enum('double', 'decimal', 'adaptive')?"),
];

const JSON_TO_XML: [(&str, &str); 5] = [
    ("liberal", "xs:boolean"),
    ("duplicates", "xs:string"),
    ("validate", "xs:boolean"),
    ("escape", "xs:boolean"),
    ("fallback", "(fn(xs:string) as xs:anyAtomicType)?"),
];

const XML_TO_JSON: [(&str, &str); 2] =
    [("indent", "xs:boolean?"), ("escape-solidus", "xs:boolean?")];

/// The options by the conventions of XPath 4.0. An empty one counts as
/// left out. XPath 3.1 has other rules, so it gives `None`.
fn checked_options(
    given: Option<&Sequence>,
    spec: &[(&'static str, &str)],
    ctx: &DynamicContext<'_, '_>,
) -> Result<Option<Sequence>> {
    if ctx.static_ctx.xpath31 {
        return Ok(None);
    }
    let Some(Item::Map(map)) = given.and_then(Sequence::first) else {
        return Ok(None);
    };
    library::checked_options(map, spec, ctx)
        .map(|m| Some(Item::from(m).into()))
}

/// Checks the names and types of the options of `fn:parse-json`.
pub(super) fn check_options(
    given: &Sequence,
    ctx: &DynamicContext<'_, '_>,
) -> Result<()> {
    checked_options(Some(given), &PARSE_JSON, ctx).map(drop)
}
