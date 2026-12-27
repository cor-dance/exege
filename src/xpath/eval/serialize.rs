// fn:serialize (F&O 4.0 §14.1.6, Serialization 3.1).
//
// Parameters come as a map or as an `output:serialization-parameters`
// element. In a map, keys that are not strings and names this module
// does not know are ignored; a value of the wrong type raises XPTY0004
// and a method or character map it cannot use SEPM0016. In an element:
//
// | Fault | Error |
// |---|---|
// | Not `output:serialization-parameters` | XPTY0004 |
// | Unknown parameter in the output namespace, or in no namespace | SEPM0017 |
// | An attribute in no namespace on `serialization-parameters` | SEPM0017 |
// | An attribute other than `value`, or an invalid value | SEPM0017 |
// | The same parameter twice | SEPM0019 |
// | The same character twice in a character map | SEPM0018 |
//
// | Method | Output |
// |---|---|
// | `xml` (default), `xhtml` | Markup; `xhtml` writes `<br />` |
// | `html` | Void elements without end tags, raw `script` and `style`, a doctype for version 5, and a content type in `head` |
// | `text` | String values |
// | `json` | JSON; nodes are written with `json-node-output-method` |
// | `adaptive` | XPath-like text for any item |
//
// | `csv` | Comma-separated values (4.0) |
//
// `canonical` follows Canonical XML 1.1 for the markup methods and
// RFC 8785 for `json`. Newlines become the `line-ending` last of all.
//
// `omit-xml-declaration` defaults to true here, as F&O specifies.
// `indent` indents element-only content by the `indent-unit`, or two
// spaces. An encoding
// other than UTF-8 or UTF-16 writes characters beyond it as character
// references (or `\u` escapes in JSON); the result is still a string.
// `undeclare-prefixes` writes `xmlns:p=""` in XML 1.1.
// `media-type` is not fully supported.
use super::*;
use alloc::borrow::Cow;
use alloc::collections::BTreeSet;

pub(super) const OUTPUT_NS: &str =
    "http://www.w3.org/2010/xslt-xquery-serialization";
const XHTML_NS: &str = "http://www.w3.org/1999/xhtml";

/// True if `fn:{local}#{n}` is defined here.
pub(super) fn available(local: &str, n: usize) -> bool {
    local == "serialize" && matches!(n, 1 | 2)
}

pub(super) fn call(
    local: &str,
    vals: &[Sequence],
    ctx: &DynamicContext<'_, '_>,
) -> Option<Result<Sequence>> {
    available(local, vals.len()).then(|| {
        let params = match vals.get(1) {
            Some(p) => Params::from_arg(p, ctx)?,
            None => Params::default(),
        };
        if !ctx.static_ctx.xpath31 {
            params.needs_declaration()?;
        }
        let text = serialize(&vals[0], &params, ctx)?;
        Ok(Sequence::from(Atomic::string(&text)))
    })
}

/// Serializes `seq` as `output` says. `params` overrides it.
#[cfg(feature = "xslt")]
pub(crate) fn serialize_output(
    seq: &Sequence,
    output: &crate::xslt::OutputProperties,
    params: Option<&Sequence>,
    ctx: &DynamicContext<'_, '_>,
) -> Result<String> {
    let mut p = Params::from_output(output)?;
    if output.get("method").is_none() {
        p.method = default_method(seq, ctx)?;
        // An implicit XSLT 1.0 result defaults to XML for XHTML.
        if output.implicit_1_0 && p.method == Method::Xhtml {
            p.method = Method::Xml;
        }
        if p.method == Method::Html && output.get("indent").is_none() {
            p.indent = true;
        }
    }
    if let Some(params) = params {
        // Lists add to those of `xsl:output`, as the attributes of
        // `xsl:result-document` do. The first replacement for a
        // character counts.
        let (cdata, suppress, char_maps) = (
            core::mem::take(&mut p.cdata),
            core::mem::take(&mut p.suppress),
            core::mem::take(&mut p.char_maps),
        );
        p.apply_map(single_map(params)?, ctx)?;
        p.cdata.extend(cdata);
        p.suppress.extend(suppress);
        p.char_maps.extend(char_maps);
    }
    p.check(seq, ctx)?;
    if !p.canonical {
        if p.version == "1.0"
            && matches!(p.method, Method::Xml | Method::Xhtml)
            && output.get("undeclare-prefixes") == Some("yes")
        {
            return Err(sepm(
                ErrorCode::Sepm0010,
                "XML 1.0 cannot undeclare prefixes",
            ));
        }
        if !matches!(
            p.encoding.to_ascii_uppercase().as_str(),
            "UTF-8"
                | "UTF8"
                | "UTF-16"
                | "UTF-16LE"
                | "UTF-16BE"
                | "US-ASCII"
                | "ASCII"
                | "ISO-8859-1"
                | "LATIN1"
                | "LATIN-1"
        ) {
            return Err(sepm(ErrorCode::Sesu0007, "unsupported encoding"));
        }
        if !matches!(
            p.normalization.as_str(),
            "" | "NONE" | "NFC" | "NFD" | "NFKC" | "NFKD"
        ) {
            return Err(sepm(
                ErrorCode::Sesu0011,
                "unsupported normalization form",
            ));
        }
        if p.method == Method::Html
            && !matches!(p.html_version, 4.0 | 4.01 | 5.0)
        {
            return Err(sepm(ErrorCode::Sesu0013, "unsupported HTML version"));
        }
    }
    let mut text = serialize(seq, &p, ctx)?;
    if !p.canonical
        && p.bom
        && p.encoding.to_ascii_uppercase().starts_with("UTF")
    {
        text.insert(0, '\u{feff}');
    }
    Ok(text)
}

/// The method when `xsl:output` names none (XSLT 4.0 §26.2): `html` or
/// `xhtml` when the first element is `html` and only whitespace comes
/// before it.
#[cfg(feature = "xslt")]
fn default_method(
    seq: &Sequence,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Method> {
    let Some(Item::Node(Node::Dom { doc, id })) = seq.first() else {
        return Ok(Method::Xml);
    };
    let view = ctx.view(*doc)?;
    let nodes = match view.kind(*id) {
        Some(XdmNodeKind::Document) => view.children(*id),
        _ => vec![*id],
    };
    for n in nodes {
        match view.kind(n) {
            Some(XdmNodeKind::Element) => {
                let name = view.node_name(n).unwrap();
                return Ok(
                    if name.uri().is_empty()
                        && name.local_name().eq_ignore_ascii_case("html")
                    {
                        Method::Html
                    } else if name.is(XHTML_NS, "html") {
                        Method::Xhtml
                    } else {
                        Method::Xml
                    },
                );
            }
            Some(XdmNodeKind::Text)
                if !view.string_value(n).trim().is_empty() =>
            {
                break;
            }
            _ => {}
        }
    }
    Ok(Method::Xml)
}

/// Reads an `output:serialization-parameters` document for
/// `parameter-document` on `xsl:output`.
#[cfg(feature = "xslt")]
pub(crate) fn parameter_document(
    view: &TreeView<'_, '_>,
) -> Result<crate::xslt::OutputProperties> {
    let mut out = crate::xslt::OutputProperties::default();
    let Some(root) = view.document().root() else {
        return Err(type_error("parameters"));
    };
    Params::from_element(view, root)?;
    for child in view.children(root) {
        let Some(name) =
            view.node_name(child).filter(|n| n.uri() == OUTPUT_NS)
        else {
            continue;
        };
        let value = view.document().attribute(child, "value");
        match (kind(name.local_name()), value) {
            (Some(Kind::CharMap), _) => {
                out.replacements.extend(element_char_map(view, child)?);
            }
            (Some(Kind::Names), Some(v)) => {
                let Some(Val::Names(names)) =
                    element_value(view, child, Kind::Names, &v)
                else {
                    continue;
                };
                let names =
                    names.iter().map(|(u, l)| exi::OwnedName::new(u, l));
                if name.local_name() == "suppress-indentation" {
                    out.suppress.extend(names);
                } else {
                    out.cdata.extend(names);
                }
            }
            (Some(_), Some(v)) => out.set(name.local_name(), &v)?,
            _ => {}
        }
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Method {
    Xml,
    Xhtml,
    Html,
    Text,
    Json,
    Adaptive,
    Csv,
}

type QName = (String, String);

#[derive(Clone, Debug)]
struct Params {
    method: Method,
    indent: bool,
    omit_declaration: bool,
    standalone: Option<bool>,
    item_separator: Option<String>,
    cdata: Vec<QName>,
    suppress: Vec<QName>,
    char_maps: Vec<(char, String)>,
    normalization: String,
    json_nodes: Method,
    allow_duplicates: bool,
    doctype_system: Option<String>,
    doctype_public: Option<String>,
    version: String,
    undeclare: bool,
    encoding: String,
    html_version: f64,
    include_content_type: bool,
    escape_uri: bool,
    bom: bool,
    #[cfg(feature = "xslt")]
    text_doc: Option<crate::xdm::DocId>,
    #[cfg(feature = "xslt")]
    text_modes:
        alloc::collections::BTreeMap<NodeId, crate::xslt::compile::TextMode>,
    canonical: bool,
    escape_solidus: bool,
    json_lines: bool,
    indent_unit: String,
    line_ending: Option<String>,
    csv_separator: char,
    csv_quote: char,
    csv_header: bool,
}

impl Default for Params {
    fn default() -> Self {
        Params {
            method: Method::Xml,
            indent: false,
            omit_declaration: true,
            standalone: None,
            item_separator: None,
            cdata: Vec::new(),
            suppress: Vec::new(),
            char_maps: Vec::new(),
            normalization: String::new(),
            json_nodes: Method::Xml,
            allow_duplicates: false,
            doctype_system: None,
            doctype_public: None,
            version: "1.0".into(),
            undeclare: false,
            encoding: "UTF-8".into(),
            html_version: 5.0,
            include_content_type: true,
            escape_uri: true,
            bom: false,
            #[cfg(feature = "xslt")]
            text_doc: None,
            #[cfg(feature = "xslt")]
            text_modes: Default::default(),
            canonical: false,
            escape_solidus: true,
            json_lines: false,
            indent_unit: "  ".into(),
            line_ending: None,
            csv_separator: ',',
            csv_quote: '"',
            csv_header: false,
        }
    }
}

/// The serialization parameters a query's prolog declares (XQuery 4.0
/// §2.3.5). An option overrides the same parameter of the parameter
/// document. An XML declaration is written unless one of them omits it.
#[cfg(feature = "xquery")]
#[derive(Clone, Debug, Default)]
pub(crate) struct Output {
    options: Vec<(Box<str>, Val)>,
    document: Option<String>,
}

#[cfg(feature = "xquery")]
impl Output {
    /// Sets `name` from the text of its option declaration. Prefixes
    /// in it are those of the prolog.
    pub(crate) fn set(
        &mut self,
        name: &str,
        value: &str,
        statics: &StaticContext,
    ) -> Result<()> {
        if name == "parameter-document" {
            self.document =
                Some(uri::resolve_ref(value.trim(), statics.base_uri())?);
            return Ok(());
        }
        let k =
            kind(name).filter(|k| *k != Kind::CharMap).ok_or_else(|| {
                Error::new(ErrorCode::Xqst0109, "unknown output parameter")
            })?;
        let scope = |prefix: Option<&str>| match prefix {
            Some(p) => statics.namespace_uri(p).map(str::to_string),
            None => Some(statics.default_element_namespace().to_string()),
        };
        let val = text_value(k, value, &scope).ok_or_else(|| {
            sepm(ErrorCode::Sepm0016, "invalid output parameter value")
        })?;
        self.options.push((name.into(), val));
        Ok(())
    }

    pub(crate) fn serialize(
        &self,
        seq: &Sequence,
        ctx: &DynamicContext<'_, '_>,
    ) -> Result<String> {
        let mut p = Params { omit_declaration: false, ..Params::default() };
        if ctx.static_ctx.xml11 {
            p.version = "1.1".into();
        }
        if let Some(uri) = &self.document {
            let bad = |e| {
                Error::new(
                    ErrorCode::Xqst0119,
                    format!("unusable parameter document: {e}"),
                )
            };
            let node = uri::doc(uri, ctx).map_err(bad)?;
            let view = ctx.view(node.doc_id())?;
            let root = view
                .children(view.document_node())
                .into_iter()
                .find(|&n| view.kind(n) == Some(XdmNodeKind::Element));
            if let Some(root) = root {
                p = Params::from_element_over(p, &view, root)?;
            }
        }
        let mut explicit_html_version = false;
        let mut explicit_version = false;
        for (name, val) in &self.options {
            if name.as_ref() == "html-version" {
                explicit_html_version = true;
            } else if name.as_ref() == "version" {
                explicit_version = true;
            }
            p.apply(name, val.clone());
        }
        if explicit_version
            && !explicit_html_version
            && p.method == Method::Html
        {
            if let Ok(v) = p.version.parse::<f64>() {
                p.html_version = v;
            }
        }
        p.csv_characters()?;
        p.check(seq, ctx)?;
        serialize(seq, &p, ctx)
    }
}

/// How each parameter's value is typed.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Bool,
    /// `standalone`: a boolean, or empty (`omit`) for none.
    OptBool,
    Str,
    Names,
    Method,
    Decimal,
    CharMap,
    /// `indent-unit`: spaces or tabs.
    Unit,
    /// `line-ending`.
    Ending,
    /// One character other than a line end.
    Char,
}

fn kind(name: &str) -> Option<Kind> {
    Some(match name {
        "allow-duplicate-names"
        | "byte-order-mark"
        | "canonical"
        | "csv-header"
        | "escape-solidus"
        | "escape-uri-attributes"
        | "include-content-type"
        | "indent"
        | "indent-attributes"
        | "json-lines"
        | "omit-xml-declaration"
        | "undeclare-prefixes" => Kind::Bool,
        "standalone" => Kind::OptBool,
        "doctype-public" | "doctype-system" | "encoding"
        | "item-separator" | "media-type" | "normalization-form"
        | "version" => Kind::Str,
        "cdata-section-elements" | "suppress-indentation" => Kind::Names,
        "method" | "json-node-output-method" => Kind::Method,
        "indent-unit" => Kind::Unit,
        "line-ending" => Kind::Ending,
        "csv-separator" | "csv-quote-character" => Kind::Char,
        "html-version" => Kind::Decimal,
        "use-character-maps" => Kind::CharMap,
        _ => return None,
    })
}

#[derive(Clone, Debug)]
enum Val {
    Bool(Option<bool>),
    Str(Option<String>),
    Names(Vec<QName>),
    Method(Method),
    Num(f64),
    Map(Vec<(char, String)>),
}

fn type_error(name: &str) -> Error {
    Error::new(
        ErrorCode::Xpty0004,
        format!("wrong type for serialization parameter {name}"),
    )
}

fn sepm(code: ErrorCode, msg: &str) -> Error {
    Error::new(code, msg.to_string())
}

fn method(name: &str) -> Option<Method> {
    Some(match name.trim() {
        "xml" => Method::Xml,
        "xhtml" => Method::Xhtml,
        "html" => Method::Html,
        "text" => Method::Text,
        "json" => Method::Json,
        "adaptive" => Method::Adaptive,
        "csv" => Method::Csv,
        _ => return None,
    })
}

/// The value of a parameter that allows few strings, with `\\t`,
/// `\\n` and `\\r` read as the characters they stand for.
fn special(k: Kind, s: &str) -> Option<String> {
    let s = s.replace("\\t", "\t").replace("\\n", "\n").replace("\\r", "\r");
    let valid = match k {
        Kind::Unit => {
            s.chars().all(|c| c == ' ') || s.chars().all(|c| c == '\t')
        }
        Kind::Ending => matches!(&*s, "\n" | "\r" | "\r\n"),
        _ => s.chars().count() == 1 && !matches!(&*s, "\n" | "\r"),
    };
    valid.then_some(s)
}

fn yes_no(s: &str) -> Option<bool> {
    match s.trim() {
        "yes" | "true" | "1" => Some(true),
        "no" | "false" | "0" => Some(false),
        _ => None,
    }
}

impl Params {
    #[cfg(feature = "xslt")]
    fn from_output(output: &crate::xslt::OutputProperties) -> Result<Self> {
        let mut p = Params { omit_declaration: false, ..Params::default() };
        for (name, value) in &output.values {
            let name = name.as_ref();
            let flag = || Val::Bool(yes_no(value));
            let val = match kind(name) {
                Some(Kind::Bool) => flag(),
                Some(Kind::OptBool) => Val::Bool(match value.as_ref() {
                    "omit" => None,
                    v => yes_no(v),
                }),
                Some(Kind::Str) => Val::Str(Some(value.to_string())),
                Some(k @ (Kind::Unit | Kind::Ending | Kind::Char)) => {
                    Val::Str(Some(special(k, value).ok_or_else(|| {
                        sepm(
                            ErrorCode::Sepm0016,
                            "invalid serialization parameter",
                        )
                    })?))
                }
                Some(Kind::Decimal) => {
                    Val::Num(value.trim().parse().unwrap_or(5.0))
                }
                Some(Kind::Method) => {
                    Val::Method(method(value).ok_or_else(|| {
                        sepm(
                            ErrorCode::Sepm0016,
                            "unknown serialization method",
                        )
                    })?)
                }
                _ => continue,
            };
            p.apply(name, val);
        }
        // For HTML, `version` is the HTML version unless `html-version`
        // says otherwise.
        if let Some(v) =
            output.get("output-version").or_else(|| output.get("version"))
        {
            p.version = v.to_string();
            if output.get("html-version").is_none() && p.method == Method::Html
            {
                if let Ok(v) = v.parse() {
                    p.html_version = v;
                }
            }
        }
        let names = |q: &exi::OwnedName| {
            let q = q.as_name();
            (q.uri().to_string(), q.local_name().to_string())
        };
        p.text_doc = output.text_doc;
        p.text_modes.clone_from(&output.text_modes);
        p.cdata = output.cdata.iter().map(names).collect();
        p.suppress = output.suppress.iter().map(names).collect();
        p.char_maps =
            output.replacements.iter().map(|(k, v)| (*k, v.clone())).collect();
        Ok(p)
    }

    fn from_arg(arg: &Sequence, ctx: &DynamicContext<'_, '_>) -> Result<Self> {
        match arg.len() {
            0 => Ok(Params::default()),
            1 => match arg.first().unwrap() {
                Item::Map(m) => {
                    let mut p = Params::default();
                    p.apply_map(m, ctx)?;
                    Ok(p)
                }
                Item::Node(Node::Dom { doc, id }) => {
                    Params::from_element(&ctx.view(*doc)?, *id)
                }
                _ => Err(type_error("parameters")),
            },
            _ => Err(type_error("parameters")),
        }
    }

    fn apply_map(
        &mut self,
        map: &XdmMap,
        ctx: &DynamicContext<'_, '_>,
    ) -> Result<()> {
        for (key, value) in map.entries() {
            let (Atomic::String(name) | Atomic::DerivedString(name, _)) = key
            else {
                // A parameter of an implementation has a namespace.
                if let Atomic::QName(q) = key {
                    if q.as_name().uri().is_empty() && !ctx.static_ctx.xpath31
                    {
                        return Err(type_error(q.as_name().local_name()));
                    }
                }
                continue;
            };
            let Some(k) = kind(name) else {
                if !ctx.static_ctx.xpath31 {
                    return Err(type_error(name));
                }
                continue;
            };
            let strings = match k {
                Kind::CharMap if !ctx.static_ctx.xpath31 => {
                    let ty = library::map_of_strings();
                    Some(function_conversion(value, Some(&ty), ctx)?)
                }
                _ => None,
            };
            let val = map_value(name, k, strings.as_ref().unwrap_or(value))?;
            self.apply(name, val);
        }
        self.csv_characters()
    }

    fn from_element(view: &TreeView<'_, '_>, id: NodeId) -> Result<Self> {
        Self::from_element_over(Params::default(), view, id)
    }

    fn csv_characters(&self) -> Result<()> {
        if self.csv_separator == self.csv_quote {
            return Err(sepm(
                ErrorCode::Sepm0016,
                "the CSV separator and quote are the same",
            ));
        }
        if self.method == Method::Json && self.json_nodes == Method::Csv {
            return Err(sepm(
                ErrorCode::Sepm0016,
                "json-node-output-method cannot be csv",
            ));
        }
        Ok(())
    }

    /// Rejects parameters that contradict an omitted XML declaration
    /// (Serialization 4.0 §5.1.9).
    fn needs_declaration(&self) -> Result<()> {
        if matches!(self.method, Method::Xml | Method::Xhtml)
            && !self.canonical
            && self.omit_declaration
            && (self.standalone.is_some()
                || (self.version != "1.0" && self.doctype_system.is_some()))
        {
            return Err(sepm(
                ErrorCode::Sepm0009,
                "the parameters need an XML declaration",
            ));
        }
        Ok(())
    }

    /// Rejects parameters that contradict each other or the result
    /// (Serialization 4.0 §5).
    #[cfg(any(feature = "xquery", feature = "xslt"))]
    fn check(
        &self,
        seq: &Sequence,
        ctx: &DynamicContext<'_, '_>,
    ) -> Result<()> {
        if !matches!(self.method, Method::Xml | Method::Xhtml) {
            return Ok(());
        }
        self.needs_declaration()?;
        let doctype = self.doctype_system.is_some();
        if !doctype && self.standalone.is_none() {
            return Ok(());
        }
        let mut elements = 0;
        let mut text = false;
        for item in seq.iter() {
            let Item::Node(Node::Dom { doc, id }) = item else {
                text = true;
                continue;
            };
            let view = ctx.view(*doc)?;
            let nodes = match view.kind(*id) {
                Some(XdmNodeKind::Document) => view.children(*id),
                _ => vec![*id],
            };
            for n in nodes {
                match view.kind(n) {
                    Some(XdmNodeKind::Element) => elements += 1,
                    Some(XdmNodeKind::Text) => text = true,
                    _ => {}
                }
            }
        }
        if text || elements != 1 {
            return Err(sepm(
                ErrorCode::Sepm0004,
                "the result is not a well-formed document",
            ));
        }
        Ok(())
    }

    fn from_element_over(
        mut p: Params,
        view: &TreeView<'_, '_>,
        id: NodeId,
    ) -> Result<Self> {
        let named = view.node_name(id).filter(|n| {
            view.kind(id) == Some(XdmNodeKind::Element)
                && n.uri() == OUTPUT_NS
                && n.local_name() == "serialization-parameters"
        });
        if named.is_none() {
            return Err(type_error("parameters"));
        }
        let invalid = |msg| sepm(ErrorCode::Sepm0017, msg);
        let plain = |a: &NodeId| {
            view.node_name(*a).is_some_and(|n| n.uri().is_empty())
        };
        if view.attributes(id).iter().any(plain) {
            return Err(invalid("unexpected attribute"));
        }
        let mut seen: Vec<QName> = Vec::new();
        for child in view.children(id) {
            if view.kind(child) != Some(XdmNodeKind::Element) {
                continue;
            }
            let name = view.node_name(child).unwrap();
            let q = (name.uri().to_string(), name.local_name().to_string());
            if seen.contains(&q) {
                return Err(sepm(
                    ErrorCode::Sepm0019,
                    "serialization parameter given twice",
                ));
            }
            seen.push(q.clone());
            if q.0.is_empty() {
                return Err(invalid(
                    "serialization parameter in no namespace",
                ));
            }
            if q.0 != OUTPUT_NS {
                continue;
            }
            let k = kind(&q.1).ok_or_else(|| invalid("unknown parameter"))?;
            let mut value = None;
            for a in view.attributes(child) {
                let an = view.node_name(a).unwrap();
                if !an.uri().is_empty() {
                    continue;
                }
                if an.local_name() != "value" || k == Kind::CharMap {
                    return Err(invalid("unexpected attribute"));
                }
                value = Some(view.string_value(a));
            }
            let val = if k == Kind::CharMap {
                Val::Map(element_char_map(view, child)?)
            } else {
                let v = value.ok_or_else(|| invalid("missing value"))?;
                element_value(view, child, k, &v)
                    .ok_or_else(|| invalid("invalid parameter value"))?
            };
            p.apply(&q.1, val);
        }
        p.csv_characters()?;
        Ok(p)
    }

    fn apply(&mut self, name: &str, val: Val) {
        match (name, val) {
            ("method", Val::Method(m)) => self.method = m,
            ("json-node-output-method", Val::Method(m)) => self.json_nodes = m,
            ("indent", Val::Bool(Some(b))) => self.indent = b,
            ("omit-xml-declaration", Val::Bool(Some(b))) => {
                self.omit_declaration = b
            }
            ("allow-duplicate-names", Val::Bool(Some(b))) => {
                self.allow_duplicates = b
            }
            ("include-content-type", Val::Bool(Some(b))) => {
                self.include_content_type = b
            }
            ("byte-order-mark", Val::Bool(Some(b))) => self.bom = b,
            ("escape-uri-attributes", Val::Bool(Some(b))) => {
                self.escape_uri = b
            }
            ("canonical", Val::Bool(Some(b))) => self.canonical = b,
            ("escape-solidus", Val::Bool(Some(b))) => self.escape_solidus = b,
            ("json-lines", Val::Bool(Some(b))) => self.json_lines = b,
            ("csv-header", Val::Bool(Some(b))) => self.csv_header = b,
            ("indent-unit", Val::Str(Some(s))) => self.indent_unit = s,
            ("line-ending", Val::Str(s)) => self.line_ending = s,
            ("csv-separator", Val::Str(Some(s))) => {
                self.csv_separator = s.chars().next().unwrap_or(',');
            }
            ("csv-quote-character", Val::Str(Some(s))) => {
                self.csv_quote = s.chars().next().unwrap_or('"');
            }
            ("standalone", Val::Bool(b)) => self.standalone = b,
            ("item-separator", Val::Str(s)) => self.item_separator = s,
            ("doctype-system", Val::Str(s)) => self.doctype_system = s,
            ("doctype-public", Val::Str(s)) => self.doctype_public = s,
            ("version", Val::Str(Some(s))) => self.version = s,
            ("undeclare-prefixes", Val::Bool(Some(b))) => self.undeclare = b,
            ("normalization-form", Val::Str(Some(s))) => {
                self.normalization = s.trim().to_ascii_uppercase();
            }
            ("encoding", Val::Str(Some(s))) => self.encoding = s,
            ("cdata-section-elements", Val::Names(n)) => self.cdata = n,
            ("suppress-indentation", Val::Names(n)) => self.suppress = n,
            ("html-version", Val::Num(v)) => self.html_version = v,
            ("use-character-maps", Val::Map(m)) => self.char_maps = m,
            _ => {}
        }
    }

    /// The largest code point the encoding writes as itself.
    fn max_char(&self) -> u32 {
        match self.encoding.to_ascii_lowercase().as_str() {
            "us-ascii" | "ascii" => 0x7F,
            "iso-8859-1" | "latin1" | "latin-1" => 0xFF,
            _ => u32::MAX,
        }
    }
}

/// A parameter's value from a map.
fn map_value(name: &str, k: Kind, value: &Sequence) -> Result<Val> {
    let wrong = || type_error(name);
    let single = || -> Result<Option<Atomic>> {
        match value.len() {
            0 => Ok(None),
            1 => match value.first().unwrap() {
                Item::Atomic(a) => Ok(Some(a.clone())),
                _ => Err(wrong()),
            },
            _ => Err(wrong()),
        }
    };
    let text = |a: Atomic| match a {
        Atomic::String(s)
        | Atomic::DerivedString(s, _)
        | Atomic::UntypedAtomic(s)
        | Atomic::AnyUri(s) => Ok(s.to_string()),
        _ => Err(wrong()),
    };
    Ok(match k {
        Kind::Bool | Kind::OptBool => Val::Bool(match single()? {
            None if k == Kind::OptBool => None,
            None => return Err(wrong()),
            Some(Atomic::Boolean(b)) => Some(b),
            // Cast as xs:boolean would: `yes` and `no` are not allowed.
            Some(Atomic::UntypedAtomic(s)) => Some(match s.trim() {
                "true" | "1" => true,
                "false" | "0" => false,
                _ => return Err(wrong()),
            }),
            Some(_) => return Err(wrong()),
        }),
        Kind::Str => Val::Str(single()?.map(text).transpose()?),
        Kind::Unit | Kind::Ending | Kind::Char => {
            let s = single()?.map(text).transpose()?;
            let bad = || {
                sepm(ErrorCode::Sepm0016, &format!("invalid value for {name}"))
            };
            Val::Str(s.map(|s| special(k, &s).ok_or_else(bad)).transpose()?)
        }
        Kind::Names => {
            let mut names = Vec::new();
            for item in value.iter() {
                match item {
                    Item::Atomic(Atomic::QName(q)) => names.push((
                        q.as_name().uri().to_string(),
                        q.as_name().local_name().to_string(),
                    )),
                    Item::Array(a) => {
                        for m in a.members() {
                            match m.first() {
                                Some(Item::Atomic(Atomic::QName(q)))
                                    if m.len() == 1 =>
                                {
                                    names.push((
                                        q.as_name().uri().to_string(),
                                        q.as_name().local_name().to_string(),
                                    ));
                                }
                                _ => return Err(wrong()),
                            }
                        }
                    }
                    _ => return Err(wrong()),
                }
            }
            Val::Names(names)
        }
        Kind::Method => {
            let name = match single()?.ok_or_else(wrong)? {
                Atomic::QName(q) if q.as_name().uri().is_empty() => {
                    q.as_name().local_name().to_string()
                }
                Atomic::QName(_) => String::new(),
                a => text(a)?,
            };
            Val::Method(method(&name).ok_or_else(|| {
                sepm(ErrorCode::Sepm0016, "unknown serialization method")
            })?)
        }
        Kind::Decimal => match single()? {
            Some(a) if a.atomic_type().is_numeric() => Val::Num(a.to_f64()?),
            Some(Atomic::UntypedAtomic(s)) => {
                Val::Num(s.trim().parse().map_err(|_| wrong())?)
            }
            _ => return Err(wrong()),
        },
        Kind::CharMap => {
            let map = match value.first().filter(|_| value.len() == 1) {
                Some(Item::Map(m)) => m.clone(),
                _ => return Err(wrong()),
            };
            let mut out = Vec::new();
            for (key, v) in map.entries() {
                let key = match key {
                    Atomic::String(s)
                    | Atomic::DerivedString(s, _)
                    | Atomic::UntypedAtomic(s)
                    | Atomic::AnyUri(s) => s.to_string(),
                    _ => return Err(wrong()),
                };
                let mut chars = key.chars();
                let (Some(c), None) = (chars.next(), chars.next()) else {
                    return Err(sepm(
                        ErrorCode::Sepm0016,
                        "character map key is not one character",
                    ));
                };
                let value = match v.first().filter(|_| v.len() == 1) {
                    Some(Item::Atomic(a)) => text(a.clone())?,
                    _ => return Err(wrong()),
                };
                out.push((c, value));
            }
            Val::Map(out)
        }
    })
}

/// A parameter's value from its `value` attribute.
fn element_value(
    view: &TreeView<'_, '_>,
    el: NodeId,
    k: Kind,
    v: &str,
) -> Option<Val> {
    let scope = view.namespace_nodes(el);
    text_value(k, v, &|prefix| match prefix {
        Some(_) => scope
            .iter()
            .find(|n| n.prefix() == prefix)
            .map(|n| n.uri().to_string()),
        None => Some(String::new()),
    })
}

/// A parameter's value from its text. `scope` gives the URI of a
/// prefix, or of a name without one.
fn text_value(
    k: Kind,
    v: &str,
    scope: &dyn Fn(Option<&str>) -> Option<String>,
) -> Option<Val> {
    Some(match k {
        Kind::Bool => Val::Bool(Some(yes_no(v)?)),
        Kind::OptBool => Val::Bool(match v.trim() {
            "omit" => None,
            other => Some(yes_no(other)?),
        }),
        Kind::Str => Val::Str(Some(v.to_string())),
        Kind::Unit | Kind::Ending | Kind::Char => {
            Val::Str(Some(special(k, v)?))
        }
        Kind::Method => Val::Method(method(v)?),
        Kind::Decimal => Val::Num(v.trim().parse().ok()?),
        Kind::Names => {
            let mut names = Vec::new();
            for token in v.split_whitespace() {
                let braced =
                    token.strip_prefix("Q{").and_then(|t| t.split_once('}'));
                if let Some((uri, local)) = braced {
                    names.push((uri.to_string(), local.to_string()));
                    continue;
                }
                let q = match token.split_once(':') {
                    Some((prefix, local)) => {
                        (scope(Some(prefix))?, local.to_string())
                    }
                    None => (scope(None)?, token.to_string()),
                };
                names.push(q);
            }
            Val::Names(names)
        }
        Kind::CharMap => return None,
    })
}

fn element_char_map(
    view: &TreeView<'_, '_>,
    el: NodeId,
) -> Result<Vec<(char, String)>> {
    let invalid = || sepm(ErrorCode::Sepm0017, "invalid character map");
    let mut out: Vec<(char, String)> = Vec::new();
    for child in view.children(el) {
        if view.kind(child) != Some(XdmNodeKind::Element) {
            continue;
        }
        let name = view.node_name(child).unwrap();
        if name.uri() != OUTPUT_NS || name.local_name() != "character-map" {
            return Err(invalid());
        }
        let (mut ch, mut to) = (None, None);
        for a in view.attributes(child) {
            let an = view.node_name(a).unwrap();
            match (an.uri(), an.local_name()) {
                ("", "character") => ch = Some(view.string_value(a)),
                ("", "map-string") => to = Some(view.string_value(a)),
                ("", _) => return Err(invalid()),
                _ => {}
            }
        }
        let (Some(ch), Some(to)) = (ch, to) else { return Err(invalid()) };
        let mut chars = ch.chars();
        let (Some(c), None) = (chars.next(), chars.next()) else {
            return Err(invalid());
        };
        if out.iter().any(|(d, _)| *d == c) {
            return Err(sepm(ErrorCode::Sepm0018, "character mapped twice"));
        }
        out.push((c, to));
    }
    Ok(out)
}

/// Serializes `seq` with `p`.
fn serialize(
    seq: &Sequence,
    p: &Params,
    ctx: &DynamicContext<'_, '_>,
) -> Result<String> {
    let canonical;
    let p = if p.canonical {
        // Only these parameters count (§5.1.1, §9.3.1).
        canonical = Params {
            method: match p.method {
                Method::Xhtml => Method::Xml,
                m => m,
            },
            normalization: p.normalization.clone(),
            json_nodes: p.json_nodes,
            json_lines: p.json_lines,
            canonical: true,
            csv_separator: p.csv_separator,
            csv_quote: p.csv_quote,
            csv_header: p.csv_header,
            line_ending: p.line_ending.clone().filter(|_| {
                !matches!(p.method, Method::Xml | Method::Xhtml | Method::Json)
            }),
            ..Params::default()
        };
        &canonical
    } else {
        p
    };
    let mut w = Writer {
        p,
        ctx,
        out: String::new(),
        doctype_done: false,
        error: None,
    };
    match p.method {
        Method::Csv => w.csv(seq)?,
        Method::Json if p.json_lines => {
            // An item takes one line.
            let one = Params { indent: false, ..p.clone() };
            for (i, item) in seq.iter().enumerate() {
                let mut line = Writer {
                    p: &one,
                    ctx,
                    out: String::new(),
                    doctype_done: true,
                    error: None,
                };
                line.json(item, 0)?;
                if i > 0 {
                    w.out.push('\n');
                }
                w.out.push_str(&line.out);
            }
        }
        Method::Json => {
            let mut items = seq.iter();
            match (items.next(), items.next()) {
                (None, _) => w.out.push_str("null"),
                (Some(item), None) => w.json(item, 0)?,
                _ => return Err(sere0023()),
            }
        }
        Method::Xml if p.canonical => w.canonical(seq)?,
        Method::Adaptive => {
            let sep = p.item_separator.as_deref().unwrap_or("\n");
            for (i, item) in seq.iter().enumerate() {
                if i > 0 {
                    w.out.push_str(sep);
                }
                w.adaptive(item, true)?;
            }
        }
        _ => {
            if !p.omit_declaration
                && matches!(p.method, Method::Xml | Method::Xhtml)
            {
                w.out.push_str("<?xml version=\"");
                w.out.push_str(&p.version);
                w.out.push_str("\" encoding=\"");
                w.out.push_str(&p.encoding);
                w.out.push('"');
                if let Some(s) = p.standalone {
                    w.out.push_str(if s {
                        " standalone=\"yes\""
                    } else {
                        " standalone=\"no\""
                    });
                }
                w.out.push_str("?>");
            }
            w.markup_sequence(seq)?;
        }
    }
    if let Some(e) = w.error {
        return Err(e);
    }
    Ok(match &p.line_ending {
        Some(end) if end != "\n" => w.out.replace('\n', end),
        _ => w.out,
    })
}

/// A number as ECMAScript writes it, which RFC 8785 asks for.
fn canonical_number(v: f64) -> String {
    if v == 0.0 {
        return "0".into();
    }
    let mut text = format!("{:e}", v.abs());
    // Of two equally short and close numbers, take the even one.
    let places = text.find('e').unwrap_or(0).saturating_sub(2);
    let even = format!("{:.places$e}", v.abs());
    if even.parse() == Ok(v.abs()) {
        text = even;
    }
    let (digits, exp) = text.split_once('e').unwrap_or((&text, "0"));
    let digits = digits.replace('.', "");
    let point = exp.parse::<i32>().unwrap_or(0) + 1;
    let len = digits.len() as i32;
    let zeros = |n: i32| "0".repeat(n as usize);
    let number = match point {
        p if len <= p && p <= 21 => format!("{digits}{}", zeros(p - len)),
        p if 0 < p && p <= 21 => {
            let (whole, rest) = digits.split_at(p as usize);
            format!("{whole}.{rest}")
        }
        p if -6 < p && p <= 0 => format!("0.{}{digits}", zeros(-p)),
        p => {
            let (first, rest) = digits.split_at(1);
            let dot = if rest.is_empty() { "" } else { "." };
            format!("{first}{dot}{rest}e{:+}", p - 1)
        }
    };
    if v < 0.0 { format!("-{number}") } else { number }
}

fn sere0023() -> Error {
    Error::new(
        ErrorCode::Sere0023,
        "JSON output needs a single item at each place",
    )
}

struct Writer<'p, 'c, 'd, 'g> {
    p: &'p Params,
    ctx: &'c DynamicContext<'d, 'g>,
    out: String,
    doctype_done: bool,
    /// The first character that cannot be written.
    error: Option<Error>,
}

/// In-scope namespace bindings: prefix (empty for the default) and URI.
type Scope = Vec<(String, String)>;

fn is_void(lname: &str, html5: bool) -> bool {
    const COMMON: &[&str] = &[
        "area", "base", "br", "col", "embed", "hr", "img", "input", "link",
        "meta", "param",
    ];
    if COMMON.contains(&lname) {
        return true;
    }
    if html5 {
        matches!(lname, "command" | "keygen" | "source" | "track" | "wbr")
    } else {
        matches!(lname, "basefont" | "frame" | "isindex")
    }
}

impl Writer<'_, '_, '_, '_> {
    /// Writes `c` in text or an attribute value, applying character
    /// maps and the encoding's limit.
    fn char(&mut self, c: char, attr: bool, raw: bool) {
        if let Some((_, to)) = self.p.char_maps.iter().find(|(d, _)| *d == c) {
            self.out.push_str(&to.clone());
            return;
        }
        let text = self.p.method == Method::Text;
        match c {
            _ if text || raw => self.out.push(c),
            '&' => self.out.push_str("&amp;"),
            '<' => self.out.push_str("&lt;"),
            '>' if attr && self.p.canonical => self.out.push(c),
            '>' => self.out.push_str("&gt;"),
            '"' if attr => self.out.push_str("&quot;"),
            '\r' => self.out.push_str("&#xD;"),
            c if self.p.canonical => match c {
                '\n' if attr => self.out.push_str("&#xA;"),
                '\t' if attr => self.out.push_str("&#x9;"),
                c => self.out.push(c),
            },
            '\n' if attr => self.out.push_str("&#xA;"),
            '\t' if attr => self.out.push_str("&#x9;"),
            '\u{1}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' => {
                if self.p.method != Method::Html && self.p.version == "1.0" {
                    self.error.get_or_insert_with(|| {
                        Error::new(
                            ErrorCode::Sere0006,
                            format!("XML 1.0 has no character {}", c as u32),
                        )
                    });
                }
                self.out.push_str(&format!("&#x{:X};", c as u32));
            }
            // Line ends of XML 1.1, and controls a reader would lose.
            '\u{7f}'..='\u{9f}' | '\u{2028}' => {
                self.out.push_str(&format!("&#x{:X};", c as u32));
            }
            c if (c as u32) > self.p.max_char() => {
                self.out.push_str(&format!("&#x{:X};", c as u32));
            }
            c => self.out.push(c),
        }
    }

    fn text(&mut self, s: &str, attr: bool, raw: bool) {
        let s = &*self.normalized(s);
        for c in s.chars() {
            self.char(c, attr, raw);
        }
    }

    fn newline(&mut self, depth: usize) {
        self.out.push('\n');
        for _ in 0..depth {
            self.out.push_str(&self.p.indent_unit);
        }
    }

    /// Canonical XML 1.1, with comments.
    fn canonical(&mut self, seq: &Sequence) -> Result<()> {
        let bad = |why| Error::new(ErrorCode::Sere0024, why);
        let mut roots = 0;
        for item in seq.iter() {
            let Item::Node(Node::Dom { doc, id }) = item else {
                return Err(bad("canonical XML needs a document"));
            };
            let view = self.ctx.view(*doc)?;
            let nodes = match view.kind(*id) {
                Some(XdmNodeKind::Document) => view.children(*id),
                _ => vec![*id],
            };
            for n in nodes {
                if !self.out.is_empty() {
                    self.out.push('\n');
                }
                match view.kind(n) {
                    Some(XdmNodeKind::Element) => roots += 1,
                    Some(
                        XdmNodeKind::Comment
                        | XdmNodeKind::ProcessingInstruction,
                    ) => {}
                    _ => return Err(bad("text outside of an element")),
                }
                self.node(&view, n, &Vec::new(), 0, false)?;
            }
        }
        if roots != 1 {
            return Err(bad("canonical XML needs one document element"));
        }
        Ok(())
    }

    /// The CSV method (Serialization 4.0 §10).
    fn csv(&mut self, seq: &Sequence) -> Result<()> {
        let bad = || {
            Error::new(ErrorCode::Sere0025, "CSV output needs rows of values")
        };
        let seq: Sequence = seq.iter().flat_map(jvalues).collect();
        let rows = match seq.first() {
            Some(Item::Map(m)) if seq.len() == 1 => {
                let field = |name| {
                    m.get(&Atomic::string(name)).cloned().unwrap_or_default()
                };
                if self.p.csv_header {
                    let columns = field("columns");
                    if !columns.is_empty() {
                        self.csv_row(&columns)?;
                    }
                }
                field("rows")
            }
            _ => seq,
        };
        for row in rows.iter().flat_map(jvalues) {
            let Item::Array(row) = &row else { return Err(bad()) };
            let mut cells = Sequence::empty();
            for m in row.members() {
                if m.len() != 1 {
                    return Err(bad());
                }
                cells = cells.concat(m.clone());
            }
            self.csv_row(&cells)?;
        }
        Ok(())
    }

    fn csv_row(&mut self, cells: &Sequence) -> Result<()> {
        let bad =
            |_| Error::new(ErrorCode::Sere0025, "a CSV field needs a value");
        let (separator, quote) = (self.p.csv_separator, self.p.csv_quote);
        let cells = self
            .ctx
            .docs
            .atomize_sequence(cells, self.ctx.atomization)
            .map_err(bad)?;
        for (i, cell) in cells.iter().enumerate() {
            if i > 0 {
                self.out.push(separator);
            }
            let mut text = String::new();
            for c in self.normalized(&cell.to_xpath_string()).chars() {
                match self.p.char_maps.iter().find(|(d, _)| *d == c) {
                    Some((_, to)) => text.push_str(to),
                    None => text.push(c),
                }
            }
            let special = [separator, quote, '\n', '\r'];
            if text.contains(special) {
                let doubled = format!("{quote}{quote}");
                let text = text
                    .replace(quote, &doubled)
                    .replace("\r\n", "\n")
                    .replace('\r', "\n");
                self.out.push(quote);
                self.out.push_str(&text);
                self.out.push(quote);
            } else {
                self.out.push_str(&text);
            }
        }
        self.out.push('\n');
        Ok(())
    }

    /// Sequence normalization (Serialization 3.1 §2), then markup.
    fn markup_sequence(&mut self, seq: &Sequence) -> Result<()> {
        let mut flat = Vec::new();
        fn flatten(item: &Item, out: &mut Vec<Item>) {
            match item {
                Item::Array(a) => {
                    for m in a.members() {
                        for i in m.iter() {
                            flatten(i, out);
                        }
                    }
                }
                Item::JNode(j) => {
                    j.value().iter().for_each(|i| flatten(i, out));
                }
                other => out.push(other.clone()),
            }
        }
        for item in seq.iter() {
            flatten(item, &mut flat);
        }
        let sep = self.p.item_separator.clone();
        let mut prev_atomic = false;
        for (i, item) in flat.iter().enumerate() {
            if let Some(sep) = &sep {
                if i > 0 {
                    self.text(sep, false, false);
                }
            }
            match item {
                Item::Atomic(a) => {
                    if prev_atomic && sep.is_none() {
                        self.out.push(' ');
                    }
                    self.text(&a.to_xpath_string(), false, false);
                    prev_atomic = true;
                }
                Item::Node(Node::Dom { doc, id }) => {
                    prev_atomic = false;
                    let view = self.ctx.view(*doc)?;
                    match view.kind(*id) {
                        Some(
                            XdmNodeKind::Attribute | XdmNodeKind::Namespace,
                        ) => {
                            return Err(senr0001());
                        }
                        _ => self.node(&view, *id, &Vec::new(), 0, true)?,
                    }
                }
                _ => return Err(senr0001()),
            }
        }
        Ok(())
    }

    fn node(
        &mut self,
        view: &TreeView<'_, '_>,
        id: NodeId,
        scope: &Scope,
        depth: usize,
        indent: bool,
    ) -> Result<()> {
        let text = self.p.method == Method::Text;
        match view.kind(id) {
            Some(XdmNodeKind::Document) => {
                let kids = view.children(id);
                let indent = indent && self.p.indent && !text;
                let mut first = true;
                for child in kids {
                    let blank = view.kind(child) == Some(XdmNodeKind::Text)
                        && view.string_value(child).trim().is_empty();
                    if indent && blank {
                        continue;
                    }
                    if indent && !first {
                        self.out.push('\n');
                    }
                    first = false;
                    self.node(view, child, scope, depth, indent)?;
                }
            }
            Some(XdmNodeKind::Text) => {
                let raw = self.raw_text(view, id);
                let cdata = !text && self.in_cdata(view, id);
                #[cfg(feature = "xslt")]
                if !text
                    && !self.p.text_modes.is_empty()
                    && self.p.text_doc == Some(view.doc_id())
                {
                    return self.marked_text(view, id, cdata, raw);
                }
                let s = view.string_value(id);
                if cdata {
                    self.cdata(&s);
                } else {
                    self.text(&s, false, raw);
                }
            }
            Some(XdmNodeKind::Comment) if !text => {
                self.out.push_str("<!--");
                self.out.push_str(&view.string_value(id));
                self.out.push_str("-->");
            }
            Some(XdmNodeKind::ProcessingInstruction) if !text => {
                let target =
                    view.node_name(id).map(|n| n.local_name()).unwrap_or("");
                let data = view.string_value(id);
                if self.p.method == Method::Html && self.p.html_version >= 5.0
                {
                    self.out.push_str("<!--?");
                    self.out.push_str(target);
                    if !data.is_empty() {
                        self.out.push(' ');
                        let mut safe = data;
                        while safe.contains("--") {
                            safe = safe.replace("--", "- -");
                        }
                        self.out.push_str(&safe);
                    }
                    self.out.push_str("?-->");
                } else {
                    self.out.push_str("<?");
                    self.out.push_str(target);
                    if !data.is_empty() {
                        self.out.push(' ');
                        self.out.push_str(&data);
                    }
                    self.out.push_str(if self.p.method == Method::Html {
                        ">"
                    } else {
                        "?>"
                    });
                }
            }
            Some(XdmNodeKind::Element) if text => {
                for child in view.children(id) {
                    self.node(view, child, scope, depth, false)?;
                }
            }
            Some(XdmNodeKind::Element) => {
                self.element(view, id, scope, depth, indent)?
            }
            Some(XdmNodeKind::Attribute) => {
                let name = view.node_name(id).unwrap();
                let q = qualified(name.prefix(), name.local_name());
                let value = view.string_value(id);
                if self.p.method == Method::Html
                    && name.uri().is_empty()
                    && view
                        .parent(id)
                        .and_then(|n| view.node_name(n))
                        .is_some_and(|el| {
                            el.uri().is_empty() || el.uri() == XHTML_NS
                        })
                    && matches!(
                        name.local_name().to_ascii_lowercase().as_str(),
                        "checked"
                            | "compact"
                            | "declare"
                            | "defer"
                            | "disabled"
                            | "ismap"
                            | "multiple"
                            | "nohref"
                            | "noresize"
                            | "noshade"
                            | "nowrap"
                            | "readonly"
                            | "selected"
                    )
                    && value.eq_ignore_ascii_case(name.local_name())
                {
                    self.out.push_str(&q);
                    return Ok(());
                }
                self.out.push_str(&q);
                self.out.push_str("=\"");
                let escape = self.p.escape_uri
                    && matches!(self.p.method, Method::Html | Method::Xhtml)
                    && name.uri().is_empty()
                    && view
                        .parent(id)
                        .and_then(|n| view.node_name(n))
                        .is_some_and(|el| {
                            (el.uri().is_empty() || el.uri() == XHTML_NS)
                                && uri_attribute(
                                    el.local_name(),
                                    name.local_name(),
                                )
                        });
                if escape {
                    use unicode_normalization::UnicodeNormalization;
                    for c in value.nfc() {
                        if (' '..='~').contains(&c) {
                            self.char(c, true, false);
                        } else {
                            for b in c.encode_utf8(&mut [0; 4]).bytes() {
                                self.out.push_str(&format!("%{b:02X}"));
                            }
                        }
                    }
                } else {
                    self.text(&value, true, false);
                }
                self.out.push('"');
            }
            _ => {}
        }
        Ok(())
    }

    fn cdata(&mut self, s: &str) {
        let max = self.p.max_char();
        let mut start = 0;
        let section = |out: &mut String, part: &str| {
            if !part.is_empty() {
                out.push_str("<![CDATA[");
                out.push_str(&part.replace("]]>", "]]]]><![CDATA[>"));
                out.push_str("]]>");
            }
        };
        for (at, c) in s.char_indices() {
            if c as u32 > max {
                section(&mut self.out, &s[start..at]);
                self.out.push_str(&format!("&#x{:X};", c as u32));
                start = at + c.len_utf8();
            }
        }
        section(&mut self.out, &s[start..]);
    }

    // XDM coalesces adjacent text. The output instructions can still
    // request different escaping for parts of that one text node.
    #[cfg(feature = "xslt")]
    fn marked_text(
        &mut self,
        view: &TreeView<'_, '_>,
        id: NodeId,
        cdata: bool,
        raw: bool,
    ) -> Result<()> {
        use crate::xslt::compile::TextMode;
        let doc = view.document();
        let mut next = Some(id);
        let mut section = String::new();
        while let Some(n) = next {
            if doc.kind(n) != exi::dom::NodeKind::Text {
                break;
            }
            next = doc.next_sibling(n);
            let mode = self.p.text_modes.get(&n).copied();
            let value = doc.content(n);
            if mode == Some(TextMode::Cdata) || (mode.is_none() && cdata) {
                section.push_str(&value);
                continue;
            }
            self.cdata(&section);
            section.clear();
            match mode {
                Some(TextMode::Unescaped) => self.out.push_str(&value),
                _ => self.text(&value, false, raw),
            }
        }
        self.cdata(&section);
        Ok(())
    }

    fn raw_text(&self, view: &TreeView<'_, '_>, id: NodeId) -> bool {
        self.p.method == Method::Html
            && view.parent(id).and_then(|p| view.node_name(p)).is_some_and(
                |n| {
                    n.uri().is_empty()
                        && matches!(
                            n.local_name().to_ascii_lowercase().as_str(),
                            "script" | "style"
                        )
                },
            )
    }

    fn in_cdata(&self, view: &TreeView<'_, '_>, id: NodeId) -> bool {
        !self.p.cdata.is_empty()
            && view.parent(id).and_then(|p| view.node_name(p)).is_some_and(
                |n| {
                    if self.p.method == Method::Html
                        && (n.uri().is_empty() || n.uri() == XHTML_NS)
                    {
                        return false;
                    }
                    self.p
                        .cdata
                        .iter()
                        .any(|(u, l)| u == n.uri() && l == n.local_name())
                },
            )
    }

    fn element(
        &mut self,
        view: &TreeView<'_, '_>,
        id: NodeId,
        parent_scope: &Scope,
        depth: usize,
        indent: bool,
    ) -> Result<()> {
        let name = view.node_name(id).unwrap();
        let (uri, local) = (name.uri(), name.local_name());
        let prefix = name.prefix().unwrap_or("").to_string();
        let html = self.p.method == Method::Html
            && (uri.is_empty() || uri == XHTML_NS);
        let lname = local.to_ascii_lowercase();
        let xhtml = self.p.method == Method::Xhtml
            && (uri == XHTML_NS
                || (uri.is_empty() && self.p.html_version >= 5.0));
        if ((self.p.method == Method::Html
            && lname == "html"
            && self.p.doctype_public.is_none())
            || (xhtml && lname == "html"))
            && !self.doctype_done
            && self.p.html_version >= 5.0
            && self.p.doctype_system.is_none()
        {
            self.out.push_str("<!DOCTYPE ");
            self.out.push_str(if xhtml { local } else { "html" });
            self.out.push('>');
            self.doctype_done = true;
        } else if !self.doctype_done {
            if let Some(sys) = self.p.doctype_system.clone() {
                self.out.push_str("<!DOCTYPE ");
                self.out.push_str(&qualified(Some(&prefix), local));
                match self.p.doctype_public.clone() {
                    Some(public) => self
                        .out
                        .push_str(&format!(" PUBLIC \"{public}\" \"{sys}\"")),
                    None => self.out.push_str(&format!(" SYSTEM \"{sys}\"")),
                }
                self.out.push('>');
            } else if let Some(public) = self.p.doctype_public.clone() {
                if self.p.method == Method::Html {
                    self.out.push_str(&format!(
                        "<!DOCTYPE {} PUBLIC \"{public}\">",
                        qualified(Some(&prefix), local)
                    ));
                }
            }
            self.doctype_done = true;
        }
        let mut scope: Scope = parent_scope.clone();
        let mut decls: Scope = Vec::new();
        // Declares `p` as `u` unless the scope already says so. XML 1.0
        // cannot undeclare a prefix, only the default namespace.
        let bind = |scope: &mut Scope, decls: &mut Scope, p: &str, u: &str| {
            let current = scope
                .iter()
                .find(|(sp, _)| sp == p)
                .map(|(_, su)| su.as_str());
            let needed = match current {
                Some(c) => c != u,
                None => !u.is_empty(),
            };
            if needed && !(u.is_empty() && !p.is_empty()) {
                scope.retain(|(sp, _)| sp != p);
                scope.push((p.to_string(), u.to_string()));
                decls.push((p.to_string(), u.to_string()));
            }
        };
        for ns in view.namespace_nodes(id) {
            let p = ns.prefix().unwrap_or("");
            if p == "xml" {
                continue;
            }
            bind(&mut scope, &mut decls, p, ns.uri());
        }
        bind(&mut scope, &mut decls, &prefix, uri);
        let mut attrs = view.attributes(id);
        if self.p.canonical {
            attrs.sort_by_key(|a| {
                view.node_name(*a)
                    .map(|n| (n.uri().to_string(), n.local_name().to_string()))
            });
        }
        for &a in &attrs {
            let an = view.node_name(a).unwrap();
            if let Some(p) =
                an.prefix().filter(|p| !p.is_empty() && *p != "xml")
            {
                bind(&mut scope, &mut decls, p, an.uri());
            }
        }
        if self.p.undeclare
            && !self.p.canonical
            && self.p.version != "1.0"
            && matches!(self.p.method, Method::Xml | Method::Xhtml)
        {
            let nodes = view.namespace_nodes(id);
            for (p, u) in parent_scope {
                let kept = p.is_empty()
                    || u.is_empty()
                    || *p == prefix
                    || decls.iter().any(|(d, _)| d == p)
                    || nodes.iter().any(|n| n.prefix() == Some(p.as_str()));
                if !kept {
                    scope.retain(|(s, _)| s != p);
                    scope.push((p.clone(), String::new()));
                    decls.push((p.clone(), String::new()));
                }
            }
        }
        if self.p.canonical {
            decls.sort();
            let relative = |u: &str| {
                !u.is_empty()
                    && !u.split_once(':').is_some_and(|(s, _)| {
                        s.starts_with(|c: char| c.is_ascii_alphabetic())
                    })
            };
            if decls.iter().any(|(_, u)| relative(u)) {
                return Err(Error::new(
                    ErrorCode::Sere0024,
                    "a namespace URI is relative",
                ));
            }
        }
        self.out.push('<');
        let qname = qualified(Some(&prefix), local);
        self.out.push_str(&qname);
        for (p, u) in &decls {
            if p.is_empty() {
                self.out.push_str(" xmlns=\"");
            } else {
                self.out.push_str(" xmlns:");
                self.out.push_str(p);
                self.out.push_str("=\"");
            }
            self.text(u, true, false);
            self.out.push('"');
        }
        for &a in &attrs {
            self.out.push(' ');
            self.node(view, a, &scope, depth, false)?;
        }
        let kids = view.children(id);
        let head_meta =
            (html || xhtml) && lname == "head" && self.p.include_content_type;
        if kids.is_empty() && !head_meta {
            match self.p.method {
                Method::Html
                    if html && is_void(&lname, self.p.html_version >= 5.0) =>
                {
                    self.out.push('>');
                }
                Method::Html if !html => {
                    self.out.push_str("/>");
                }
                Method::Html => {
                    self.out.push_str("></");
                    self.out.push_str(&qname);
                    self.out.push('>');
                }
                Method::Xhtml
                    if xhtml
                        && is_void(&lname, self.p.html_version >= 5.0) =>
                {
                    self.out.push_str(" />");
                }
                Method::Xhtml => {
                    self.out.push_str("></");
                    self.out.push_str(&qname);
                    self.out.push('>');
                }
                _ if self.p.canonical => {
                    self.out.push_str("></");
                    self.out.push_str(&qname);
                    self.out.push('>');
                }
                _ => self.out.push_str("/>"),
            }
            return Ok(());
        }
        self.out.push('>');
        let suppressed =
            self.p.suppress.iter().any(|(u, l)| u == uri && l == local);
        let mixed = kids.iter().any(|&k| {
            view.kind(k) == Some(XdmNodeKind::Text)
                && !view.string_value(k).trim().is_empty()
        });
        let indent_here = indent && self.p.indent && !suppressed && !mixed;
        if head_meta {
            if indent_here {
                self.newline(depth + 1);
            }
            let close = if xhtml { " />" } else { ">" };
            if self.p.html_version >= 5.0 {
                self.out.push_str(&format!(
                    "<meta charset=\"{}\"{close}",
                    self.p.encoding
                ));
            } else {
                self.out.push_str(&format!(
                    "<meta http-equiv=\"Content-Type\" content=\"text/html; charset={}\"{close}",
                    self.p.encoding
                ));
            }
        }
        for &k in &kids {
            if head_meta
                && view.kind(k) == Some(XdmNodeKind::Element)
                && view.node_name(k).is_some_and(|n| {
                    (n.uri().is_empty() || n.uri() == XHTML_NS)
                        && n.local_name().eq_ignore_ascii_case("meta")
                })
                && view.attributes(k).into_iter().any(|a| {
                    view.node_name(a).is_some_and(|n| {
                        n.uri().is_empty()
                            && (n.local_name().eq_ignore_ascii_case("charset")
                                || (n
                                    .local_name()
                                    .eq_ignore_ascii_case("http-equiv")
                                    && view
                                        .string_value(a)
                                        .eq_ignore_ascii_case("content-type")))
                    })
                })
            {
                continue;
            }
            let blank = view.kind(k) == Some(XdmNodeKind::Text)
                && view.string_value(k).trim().is_empty();
            if indent_here {
                if blank {
                    continue;
                }
                self.newline(depth + 1);
            }
            self.node(
                view,
                k,
                &scope,
                depth + 1,
                indent_here || (indent && !mixed && !suppressed),
            )?;
        }
        if indent_here {
            self.newline(depth);
        }
        self.out.push_str("</");
        self.out.push_str(&qname);
        self.out.push('>');
        Ok(())
    }

    /// A node as markup, for JSON and adaptive output.
    fn node_markup(&self, node: &Node, method: Method) -> Result<String> {
        let mut p = self.p.clone();
        p.method = method;
        p.omit_declaration = true;
        p.item_separator = None;
        let mut w = Writer {
            p: &p,
            ctx: self.ctx,
            out: String::new(),
            doctype_done: true,
            error: None,
        };
        match node {
            Node::Dom { doc, id } => {
                let view = self.ctx.view(*doc)?;
                w.node(&view, *id, &Vec::new(), 0, false)?;
            }
            Node::Namespace(ns) => match ns.prefix() {
                Some(pf) => {
                    w.out.push_str(&format!("xmlns:{pf}=\"{}\"", ns.uri()))
                }
                None => w.out.push_str(&format!("xmlns=\"{}\"", ns.uri())),
            },
        }
        Ok(w.out)
    }

    /// Unicode normalization. Mapped characters are left as they are.
    fn normalized<'s>(&self, s: &'s str) -> Cow<'s, str> {
        use unicode_normalization::UnicodeNormalization;
        let form = self.p.normalization.as_str();
        if s.is_ascii() || !matches!(form, "NFC" | "NFD" | "NFKC" | "NFKD") {
            return Cow::Borrowed(s);
        }
        let mapped =
            |c: char| self.p.char_maps.iter().any(|(from, _)| *from == c);
        let mut out = String::with_capacity(s.len());
        for part in s.split_inclusive(mapped) {
            let last = part.chars().next_back().filter(|&c| mapped(c));
            let end = part.len() - last.map_or(0, char::len_utf8);
            let plain = &part[..end];
            match form {
                "NFC" => out.extend(plain.nfc()),
                "NFD" => out.extend(plain.nfd()),
                "NFKC" => out.extend(plain.nfkc()),
                _ => out.extend(plain.nfkd()),
            }
            out.extend(last);
        }
        Cow::Owned(out)
    }

    fn json_string(&mut self, s: &str) {
        self.out.push('"');
        let s = &*self.normalized(s);
        let canonical = self.p.canonical;
        for c in s.chars() {
            if let Some((_, to)) =
                self.p.char_maps.iter().find(|(d, _)| *d == c)
            {
                self.out.push_str(&to.clone());
                continue;
            }
            match c {
                '"' => self.out.push_str("\\\""),
                '\\' => self.out.push_str("\\\\"),
                '/' if self.p.escape_solidus && !canonical => {
                    self.out.push_str("\\/");
                }
                '\n' => self.out.push_str("\\n"),
                '\r' => self.out.push_str("\\r"),
                '\t' => self.out.push_str("\\t"),
                '\u{8}' => self.out.push_str("\\b"),
                '\u{c}' => self.out.push_str("\\f"),
                c if canonical && c as u32 >= 0x20 => self.out.push(c),
                c if canonical => {
                    self.out.push_str(&format!("\\u{:04x}", c as u32));
                }
                c if (c as u32) < 0x20
                    || (0x7F..=0x9F).contains(&(c as u32))
                    || (c as u32) > self.p.max_char() =>
                {
                    let mut buf = [0u16; 2];
                    for unit in c.encode_utf16(&mut buf) {
                        self.out.push_str(&format!("\\u{unit:04X}"));
                    }
                }
                c => self.out.push(c),
            }
        }
        self.out.push('"');
    }

    fn json_seq(&mut self, seq: &Sequence, depth: usize) -> Result<()> {
        let mut items = seq.iter();
        match (items.next(), items.next()) {
            (None, _) => {
                self.out.push_str("null");
                Ok(())
            }
            (Some(item), None) => self.json(item, depth),
            _ => Err(sere0023()),
        }
    }

    fn json(&mut self, item: &Item, depth: usize) -> Result<()> {
        let indent = self.p.indent;
        match item {
            Item::Map(m) => {
                self.out.push('{');
                let mut keys: BTreeSet<String> = BTreeSet::new();
                let mut entries: Vec<_> = m
                    .entries()
                    .iter()
                    // A record leaves out fields without a value.
                    .filter(|(_, v)| m.label().is_none() || !v.is_empty())
                    .collect();
                if self.p.canonical {
                    entries.sort_by_cached_key(|(k, _)| {
                        let k = k.to_xpath_string();
                        k.encode_utf16().collect::<Vec<_>>()
                    });
                }
                for (i, (k, v)) in entries.into_iter().enumerate() {
                    let key = k.to_xpath_string();
                    if !self.p.allow_duplicates && !keys.insert(key.clone()) {
                        return Err(Error::new(
                            ErrorCode::Sere0022,
                            format!("duplicate JSON key {key:?}"),
                        ));
                    }
                    if i > 0 {
                        self.out.push(',');
                    }
                    if indent {
                        self.newline(depth + 1);
                    }
                    self.json_string(&key);
                    self.out.push(':');
                    if indent {
                        self.out.push(' ');
                    }
                    self.json_seq(v, depth + 1)?;
                }
                if indent && !m.is_empty() {
                    self.newline(depth);
                }
                self.out.push('}');
            }
            Item::Array(a) => {
                self.out.push('[');
                for (i, m) in a.members().iter().enumerate() {
                    if i > 0 {
                        self.out.push(',');
                    }
                    if indent {
                        self.newline(depth + 1);
                    }
                    self.json_seq(m, depth + 1)?;
                }
                if indent && !a.is_empty() {
                    self.newline(depth);
                }
                self.out.push(']');
            }
            Item::Atomic(a) => match a {
                Atomic::Boolean(b) => {
                    self.out.push_str(if *b { "true" } else { "false" })
                }
                a if a.atomic_type().is_numeric() && self.p.canonical => {
                    let v = a.to_f64()?;
                    if !v.is_finite() {
                        return Err(Error::new(
                            ErrorCode::Sere0020,
                            "NaN or infinity in canonical JSON",
                        ));
                    }
                    self.out.push_str(&canonical_number(v));
                }
                Atomic::QName(q)
                    if q.as_name().is(FN_NS, "null")
                        && !self.ctx.static_ctx.xpath31 =>
                {
                    self.out.push_str("null");
                }
                Atomic::Integer(_) | Atomic::Decimal(_) => {
                    self.out.push_str(&a.to_xpath_string())
                }
                Atomic::Double(_) | Atomic::Float(_) => {
                    let v = a.to_f64()?;
                    if !v.is_finite() && !self.ctx.static_ctx.xpath31 {
                        self.out.push_str(match v {
                            v if v.is_nan() => "null",
                            v if v > 0.0 => "1e9999",
                            _ => "-1e9999",
                        });
                        return Ok(());
                    }
                    if !v.is_finite() {
                        return Err(Error::new(
                            ErrorCode::Sere0020,
                            "NaN or infinity in JSON output",
                        ));
                    }
                    self.out.push_str(&a.to_xpath_string());
                }
                other => self.json_string(&other.to_xpath_string()),
            },
            Item::Node(n) => {
                let lone = match n {
                    Node::Namespace(_) => true,
                    Node::Dom { doc, id } => {
                        self.ctx.view(*doc)?.kind(*id)
                            == Some(XdmNodeKind::Attribute)
                    }
                };
                if lone {
                    return Err(senr0001());
                }
                let text = self.node_markup(n, self.p.json_nodes)?;
                self.json_string(&text);
            }
            Item::JNode(n) => self.json_seq(n.value(), depth)?,
            Item::Function(_) => {
                return Err(Error::new(
                    ErrorCode::Sere0021,
                    "a function item cannot be written as JSON",
                ));
            }
        }
        Ok(())
    }

    fn adaptive_seq(&mut self, seq: &Sequence) -> Result<()> {
        if seq.len() == 1 {
            return self.adaptive(seq.first().unwrap(), false);
        }
        self.out.push('(');
        for (i, item) in seq.iter().enumerate() {
            if i > 0 {
                self.out.push(',');
            }
            self.adaptive(item, false)?;
        }
        self.out.push(')');
        Ok(())
    }

    fn adaptive(&mut self, item: &Item, _top: bool) -> Result<()> {
        match item {
            Item::Node(n) => {
                let text = self.node_markup(n, Method::Xml)?;
                self.out.push_str(&text);
            }
            Item::Atomic(a) => match a {
                Atomic::String(s)
                | Atomic::DerivedString(s, _)
                | Atomic::AnyUri(s)
                | Atomic::UntypedAtomic(s) => {
                    self.out.push('"');
                    self.out.push_str(&s.replace('"', "\"\""));
                    self.out.push('"');
                }
                Atomic::Boolean(b) => {
                    self.out.push_str(if *b { "true()" } else { "false()" })
                }
                Atomic::Integer(_) | Atomic::Decimal(_) => {
                    self.out.push_str(&a.to_xpath_string())
                }
                Atomic::Double(d) if d.is_finite() => {
                    // Always with an exponent: `1.0e0`.
                    let text = format!("{d:e}");
                    let (digits, exp) =
                        text.split_once('e').unwrap_or((&text, "0"));
                    let point = if digits.contains('.') { "" } else { ".0" };
                    self.out.push_str(&format!("{digits}{point}e{exp}"));
                }
                Atomic::Double(_) => {
                    self.out.push_str(&a.to_xpath_string());
                }
                Atomic::QName(q) => {
                    let n = q.as_name();
                    if self.ctx.static_ctx.xpath31 {
                        self.out.push_str(&format!(
                            "Q{{{}}}{}",
                            n.uri(),
                            n.local_name()
                        ));
                    } else {
                        let local = n.local_name();
                        match n.uri() {
                            "" => self.out.push_str(&format!("#{local}")),
                            XS_NS => {
                                self.out.push_str(&format!("#xs:{local}"))
                            }
                            FN_NS => {
                                self.out.push_str(&format!("#fn:{local}"))
                            }
                            "http://www.w3.org/2005/xpath-functions/math" => {
                                self.out.push_str(&format!("#math:{local}"))
                            }
                            MAP_NS => {
                                self.out.push_str(&format!("#map:{local}"))
                            }
                            ARRAY_NS => {
                                self.out.push_str(&format!("#array:{local}"))
                            }
                            uri => self
                                .out
                                .push_str(&format!("#Q{{{uri}}}{local}")),
                        }
                    }
                }
                other => {
                    // Subtypes are written as their primitive type.
                    let ty = match other {
                        Atomic::Duration(_) => "duration",
                        _ => other.atomic_type().local_name(),
                    };
                    let v = other.to_xpath_string().replace('"', "\"\"");
                    self.out.push_str(&format!("xs:{ty}(\"{v}\")"));
                }
            },
            Item::Map(m) => {
                self.out.push_str(if self.ctx.static_ctx.xpath31 {
                    "map{"
                } else {
                    "{"
                });
                for (i, (k, v)) in m.entries().iter().enumerate() {
                    if i > 0 {
                        self.out.push(',');
                    }
                    self.adaptive(&Item::Atomic(k.clone()), false)?;
                    self.out.push(':');
                    self.adaptive_seq(v)?;
                }
                self.out.push('}');
            }
            Item::Array(a) => {
                self.out.push('[');
                for (i, m) in a.members().iter().enumerate() {
                    if i > 0 {
                        self.out.push(',');
                    }
                    self.adaptive_seq(m)?;
                }
                self.out.push(']');
            }
            Item::JNode(n) => {
                match n.key() {
                    Some(key) => {
                        self.out.push_str("jnode(");
                        self.adaptive(&key.clone().into(), false)?;
                        self.out.push(':');
                    }
                    None => self.out.push_str("jtree("),
                }
                self.adaptive_seq(n.value())?;
                self.out.push(')');
            }
            Item::Function(f) => match f.name() {
                Some(n) => {
                    let n = n.as_name();
                    let prefix = match n.uri() {
                        FN_NS => "fn:".to_string(),
                        XS_NS => "xs:".to_string(),
                        MAP_NS => "map:".to_string(),
                        ARRAY_NS => "array:".to_string(),
                        uri => format!("Q{{{uri}}}"),
                    };
                    let local = n.local_name();
                    let arity = f.arity();
                    self.out.push_str(&format!("{prefix}{local}#{arity}"));
                }
                None => self
                    .out
                    .push_str(&format!("(anonymous-function)#{}", f.arity())),
            },
        }
        Ok(())
    }
}

// Serialization 4.0, Appendix D.
fn uri_attribute(element: &str, attr: &str) -> bool {
    matches!(
        (
            element.to_ascii_lowercase().as_str(),
            attr.to_ascii_lowercase().as_str()
        ),
        ("a" | "area" | "base" | "link", "href")
            | (
                "audio"
                    | "embed"
                    | "frame"
                    | "iframe"
                    | "img"
                    | "input"
                    | "script"
                    | "source"
                    | "track"
                    | "video",
                "src"
            )
            | ("blockquote" | "del" | "ins" | "q", "cite")
            | ("form", "action")
            | ("button" | "input", "formaction")
            | (
                "object",
                "classid" | "data" | "codebase" | "archive" | "usemap"
            )
            | ("applet", "codebase" | "archive")
            | ("video", "poster")
            | ("frame" | "iframe" | "img", "longdesc")
            | ("img" | "input", "usemap")
            | ("head", "profile")
            | ("body", "background")
            | ("script", "for")
    )
}

fn qualified(prefix: Option<&str>, local: &str) -> String {
    match prefix.filter(|p| !p.is_empty()) {
        Some(p) => format!("{p}:{local}"),
        None => local.to_string(),
    }
}

fn senr0001() -> Error {
    Error::new(
        ErrorCode::Senr0001,
        "an attribute, namespace or function item cannot be serialized here",
    )
}
