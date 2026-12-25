// Functions that read documents and text (F&O 4.0 §17).
use super::native::{Call, Options};
use super::*;

const PARSING: [(&str, &str); 9] = [
    ("trust-external", "xs:boolean?"),
    ("dtd-validation", "xs:boolean?"),
    ("stable", "xs:boolean?"),
    ("strip-space", "xs:string?"),
    ("xinclude", "xs:boolean?"),
    ("xsd-validation", "xs:string?"),
    ("use-xsi-schema-location", "xs:boolean?"),
    ("retain-location", "xs:boolean?"),
    ("base-uri", "xs:anyURI?"),
];

const TEXT: [(&str, &str); 3] = [
    ("encoding", "xs:string?"),
    ("normalize-newlines", "xs:boolean?"),
    ("fallback", "xs:boolean?"),
];

const TEXT_LINES: [(&str, &str); 2] =
    [("encoding", "xs:string?"), ("fallback", "xs:boolean?")];

const COLLECTION: [(&str, &str); 13] = [
    ("stable", "xs:boolean?"),
    ("form", "xs:string?"),
    ("recursive", "xs:boolean?"),
    ("ignore-errors", "xs:boolean?"),
    ("match", "xs:string?"),
    ("match-flags", "xs:string?"),
    ("file-extensions", "map(xs:string, xs:string)?"),
    ("xml-options", "map(*)?"),
    ("json-options", "map(*)?"),
    ("text-options", "map(*)?"),
    ("html-options", "map(*)?"),
    ("csv-options", "map(*)?"),
    ("encoding", "xs:string?"),
];

pub(super) fn call(name: &str, c: &Call<'_, '_, '_>) -> Result<Sequence> {
    let vals = c.vals;
    match name {
        "doc" => {
            let o = parsing(c, &["base-uri"])?;
            doc(c, &o)
        }
        "doc-available" => {
            let o = parsing(c, &["base-uri"])?;
            Ok(native::truth(doc(c, &o).is_ok_and(|d| !d.is_empty())))
        }
        "parse-xml" => {
            let o = parsing(c, &["stable"])?;
            let Some(text) = input(c, None)? else {
                return Ok(Sequence::empty());
            };
            document(&text, &o, false, None, c)
        }
        "parse-xml-fragment" => {
            let o = c.options(
                1,
                &[
                    ("base-uri", "xs:anyURI?"),
                    ("strip-space", "xs:string?"),
                    ("retain-location", "xs:boolean?"),
                ],
            )?;
            let Some(text) = input(c, None)? else {
                return Ok(Sequence::empty());
            };
            document(&text, &o, true, None, c)
        }
        "unparsed-text" => Ok(match text(c)? {
            Some(s) => native::text(&s),
            None => Sequence::empty(),
        }),
        "unparsed-text-lines" => {
            if let Some(Item::Map(m)) = vals[1].first() {
                native::options(m, &TEXT_LINES, c.ctx)?;
            }
            let s = text(c)?.unwrap_or_default();
            let s = s.replace("\r\n", "\n").replace('\r', "\n");
            let s = s.strip_suffix('\n').unwrap_or(&s);
            if s.is_empty() {
                return Ok(Sequence::empty());
            }
            Ok(s.split('\n').map(|l| Item::from(Atomic::string(l))).collect())
        }
        "unparsed-text-available" => match text(c) {
            Ok(s) => Ok(native::truth(s.is_some())),
            Err(e) => match e.code() {
                ErrorCode::Fout1170
                | ErrorCode::Fout1190
                | ErrorCode::Fout1200 => Ok(native::truth(false)),
                _ => Err(e),
            },
        },
        "unparsed-binary" => Ok(match c.string(0) {
            Some(uri) => Atomic::Base64Binary(bytes(&uri, c)?.into()).into(),
            None => Sequence::empty(),
        }),
        "json-doc" => {
            jsonfn::check_options(&vals[1], c.ctx)?;
            c.engine("json-doc", 2)
        }
        "collection" | "uri-collection" => {
            let o = c.options(1, &COLLECTION)?;
            let found = c.engine(name, usize::from(!vals[0].is_empty()))?;
            let Some(pattern) = o.string("match") else { return Ok(found) };
            let flags = o.string("match-flags").unwrap_or_default();
            let re = crate::xpath::regex::Regex::compile(&pattern, &flags)?;
            let mut out = Sequence::empty();
            for item in found.iter() {
                let uri = match item {
                    Item::Node(Node::Dom { doc, id }) => {
                        uri::base_uri(&c.ctx.view(*doc)?, *id)
                    }
                    item => Some(c.ctx.item_string(item)?),
                };
                if uri.is_some_and(|u| re.is_match(&u)) {
                    out.push(item.clone());
                }
            }
            Ok(out)
        }
        "parse-html" | "html-doc" => html(name, c),
        "invisible-xml" => ixml::call(c),
        "system-properties" => Ok(properties()),
        "xsd-validator" => {
            c.options(
                0,
                &[
                    ("trust-external", "xs:boolean?"),
                    ("use-imported-schema", "xs:boolean?"),
                    ("schema", "(document-node() | element())*"),
                    ("target-namespace", "xs:anyURI?"),
                    ("schema-location", "xs:anyURI*"),
                    ("use-xsi-schema-location", "xs:boolean?"),
                    ("xsd-version", "xs:string?"),
                    ("validation-mode", "xs:string?"),
                    ("type", "item()?"),
                    ("return-typed-node", "xs:boolean?"),
                    ("return-error-details", "xs:boolean?"),
                ],
            )?;
            Err(Error::new(
                ErrorCode::Fodc0009,
                "XSD validation is not supported",
            ))
        }
        _ => Err(Error::new(
            ErrorCode::Xpst0017,
            format!("fn:{name} is not supported"),
        )),
    }
}

/// Reads the options of an XML parser, which must be those that this
/// one can follow.
fn parsing(c: &Call<'_, '_, '_>, without: &[&str]) -> Result<Options> {
    let spec: Vec<_> =
        PARSING.into_iter().filter(|(n, _)| !without.contains(n)).collect();
    let o = c.options(1, &spec)?;
    if let Some(v) = o.string("xsd-validation") {
        let known = match v.strip_prefix("type ") {
            Some(name) => crate::xpath::eval::ncname(
                name.trim().rsplit([':', '}']).next().unwrap_or_default(),
            ),
            None => matches!(&*v, "strict" | "lax" | "skip"),
        };
        if !known {
            return Err(Error::new(
                ErrorCode::Fodc0008,
                format!("unknown xsd-validation '{v}'"),
            ));
        }
        if v != "skip" {
            return Err(Error::new(
                ErrorCode::Fodc0009,
                "XSD validation is not supported",
            ));
        }
    }
    Ok(o)
}

/// Whether to strip white space, from the `strip-space` option.
fn strips(o: &Options) -> Result<bool> {
    match o.string("strip-space").as_deref() {
        None | Some("none" | "conditional") => Ok(false),
        Some("all") => Ok(true),
        Some(v) => Err(Error::new(
            ErrorCode::Xpty0004,
            format!("unknown strip-space '{v}'"),
        )),
    }
}

/// Under what name to keep a document read with options. No URI has
/// a space in it.
fn variant(o: &Options, uri: &str) -> Result<String> {
    let on = |name| u8::from(o.boolean(name, false));
    Ok(format!(
        "{} {} {} {uri}",
        u8::from(strips(o)?),
        on("trust-external"),
        on("dtd-validation"),
    ))
}

fn doc(c: &Call<'_, '_, '_>, o: &Options) -> Result<Sequence> {
    let strip = strips(o)?;
    let Some(uri) = c.string(0) else { return Ok(Sequence::empty()) };
    let include = o.boolean("xinclude", false);
    let special = ["trust-external", "dtd-validation"]
        .into_iter()
        .any(|name| o.boolean(name, false));
    if !strip && !include && !special {
        return c.engine("doc", 1);
    }
    let invalid = |e: Error| Error::new(ErrorCode::Fodc0002, e.to_string());
    let base = c.ctx.static_ctx.base_uri();
    let uri = uri::resolve_ref(&uri, base).map_err(invalid)?;
    if let Some(id) = c.ctx.docs.find_url(&variant(o, &uri)?) {
        let node = c.ctx.view(id)?.document_node();
        return Ok(Node::dom(id, node).into());
    }
    let data = bytes(&uri, c).map_err(invalid)?;
    let text = decode(&data, None)
        .ok_or_else(|| Error::new(ErrorCode::Fodc0002, "bad encoding"))?;
    document(&text, o, false, Some(&uri), c).map_err(|e| match e.code() {
        ErrorCode::Fodc0006 => invalid(e),
        _ => e,
    })
}

/// The text of a string or of encoded bytes in the first argument.
fn input(
    c: &Call<'_, '_, '_>,
    encoding: Option<&str>,
) -> Result<Option<String>> {
    Ok(match c.atomic(0) {
        None => None,
        Some(Atomic::HexBinary(b) | Atomic::Base64Binary(b)) => {
            Some(decode(b, encoding).ok_or_else(|| {
                Error::new(ErrorCode::Fodc0006, "bytes that are not text")
            })?)
        }
        Some(a) => {
            let s = a.to_xpath_string();
            Some(s.strip_prefix('\u{feff}').unwrap_or(&s).into())
        }
    })
}

/// Decodes bytes by their byte order mark, the encoding given, or an
/// XML declaration. Otherwise they are UTF-8.
pub(super) fn decode(data: &[u8], encoding: Option<&str>) -> Option<String> {
    let wide = |data: &[u8], big: bool| {
        let units = data.chunks_exact(2).map(|b| {
            let b = [b[0], b[1]];
            if big { u16::from_be_bytes(b) } else { u16::from_le_bytes(b) }
        });
        (data.len() % 2 == 0).then_some(())?;
        char::decode_utf16(units).collect::<core::result::Result<_, _>>().ok()
    };
    match data {
        [0xef, 0xbb, 0xbf, rest @ ..] => {
            return String::from_utf8(rest.to_vec()).ok();
        }
        [0xfe, 0xff, rest @ ..] => return wide(rest, true),
        [0xff, 0xfe, rest @ ..] => return wide(rest, false),
        [0, b'<', ..] if encoding.is_none() => return wide(data, true),
        [b'<', 0, ..] if encoding.is_none() => return wide(data, false),
        _ => {}
    }
    let declared = || {
        let head = &data[..data.len().min(200)];
        let head: String = head.iter().map(|b| char::from(*b)).collect();
        let head = head.strip_prefix("<?xml")?;
        let (head, _) = head.split_once("?>")?;
        let (_, rest) = head.split_once("encoding")?;
        let rest = rest.trim_start_matches([' ', '=', '\t', '\n', '\r']);
        let quote = rest.chars().next()?;
        rest[1..].split_once(quote).map(|(name, _)| name.to_string())
    };
    let name = encoding.map(ToString::to_string).or_else(declared);
    let name = name.map(|n| n.to_ascii_lowercase());
    match name.as_deref().unwrap_or("utf-8") {
        "utf-8" | "utf8" => String::from_utf8(data.to_vec()).ok(),
        "us-ascii" | "ascii" => {
            data.is_ascii().then(|| String::from_utf8(data.to_vec()).ok())?
        }
        "iso-8859-1" | "latin1" | "latin-1" => {
            Some(data.iter().map(|b| char::from(*b)).collect())
        }
        "windows-1251" | "cp1251" => single_byte(data, &WINDOWS_1251),
        "windows-1252" | "cp1252" => single_byte(data, &WINDOWS_1252),
        "utf-16" | "utf-16be" => wide(data, true),
        "utf-16le" => wide(data, false),
        _ => None,
    }
}

/// The characters of the bytes from 0x80 on. 0 is a byte without one,
/// and the rest follow the last in order.
const WINDOWS_1251: [u16; 64] = [
    0x402, 0x403, 0x201A, 0x453, 0x201E, 0x2026, 0x2020, 0x2021, 0x20AC,
    0x2030, 0x409, 0x2039, 0x40A, 0x40C, 0x40B, 0x40F, 0x452, 0x2018, 0x2019,
    0x201C, 0x201D, 0x2022, 0x2013, 0x2014, 0, 0x2122, 0x459, 0x203A, 0x45A,
    0x45C, 0x45B, 0x45F, 0xA0, 0x40E, 0x45E, 0x408, 0xA4, 0x490, 0xA6, 0xA7,
    0x401, 0xA9, 0x404, 0xAB, 0xAC, 0xAD, 0xAE, 0x407, 0xB0, 0xB1, 0x406,
    0x456, 0x491, 0xB5, 0xB6, 0xB7, 0x451, 0x2116, 0x454, 0xBB, 0x458, 0x405,
    0x455, 0x457,
];
const WINDOWS_1252: [u16; 32] = [
    0x20AC, 0, 0x201A, 0x192, 0x201E, 0x2026, 0x2020, 0x2021, 0x2C6, 0x2030,
    0x160, 0x2039, 0x152, 0, 0x17D, 0, 0, 0x2018, 0x2019, 0x201C, 0x201D,
    0x2022, 0x2013, 0x2014, 0x2DC, 0x2122, 0x161, 0x203A, 0x153, 0, 0x17E,
    0x178,
];

fn single_byte(data: &[u8], high: &[u16]) -> Option<String> {
    // Where the bytes after the table continue.
    let next = if high.len() == 64 { 0x410 } else { 0xA0 };
    data.iter()
        .map(|&b| {
            let Some(i) = usize::from(b).checked_sub(0x80) else {
                return Some(char::from(b));
            };
            let code = match high.get(i) {
                Some(0) => return None,
                Some(code) => u32::from(*code),
                None => next + (i - high.len()) as u32,
            };
            char::from_u32(code)
        })
        .collect()
}

fn bytes(uri: &str, c: &Call<'_, '_, '_>) -> Result<Vec<u8>> {
    let bad = |m: String| Error::new(ErrorCode::Fout1170, m);
    if uri.contains('#') {
        return Err(bad(format!("fragment in text URI {uri}")));
    }
    if c.ctx.sandboxed {
        return Err(crate::xpath::eval::untrusted(uri));
    }
    let resolver = c
        .ctx
        .text
        .as_ref()
        .ok_or_else(|| bad(format!("no text resolver for {uri}")))?;
    let uri = match c.ctx.static_ctx.base_uri() {
        Some(base) => uri::resolve_ref(uri, Some(base))
            .map_err(|e| bad(e.to_string()))?,
        None => uri.into(),
    };
    resolver.bytes(&uri)
}

fn text(c: &Call<'_, '_, '_>) -> Result<Option<String>> {
    let mut map = XdmMap::new();
    match c.vals[1].first() {
        Some(Item::Map(m)) => map = XdmMap::clone(m),
        Some(item) => {
            map.insert(
                Atomic::string("encoding"),
                Sequence::one(item.clone()),
            );
        }
        None => {}
    }
    let o = native::options(&map, &TEXT, c.ctx)?;
    let Some(uri) = c.string(0) else { return Ok(None) };
    let encoding = o.string("encoding");
    if let Some(name) = &encoding {
        // A byte order mark of another encoding.
        if bytes(&uri, c).is_ok_and(|data| conflicts(&data, name)) {
            return Err(Error::new(
                ErrorCode::Fout1190,
                format!("the text is not in {name}"),
            ));
        }
    }
    let mut text = if o.boolean("fallback", false) {
        let data = bytes(&uri, c)?;
        let text = decode(&data, encoding.as_deref())
            .unwrap_or_else(|| String::from_utf8_lossy(&data).into_owned());
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        text.replace(['\0', '\u{fffe}', '\u{ffff}'], "\u{fffd}")
    } else {
        let name = OwnedName::new(FN_NS, "unparsed-text");
        let mut args = vec![c.vals[0].clone()];
        args.extend(encoding.as_deref().map(native::text));
        let v = eval_engine_call(&name, &args, c.ctx, c.host)?;
        single_atomic(&v, c.ctx)?.to_xpath_string()
    };
    if o.boolean("normalize-newlines", false) {
        text = text.replace("\r\n", "\n").replace('\r', "\n");
    }
    Ok(Some(text))
}

/// Whether the bytes start with the mark of another encoding.
fn conflicts(data: &[u8], encoding: &str) -> bool {
    let marked = match data {
        [0xef, 0xbb, 0xbf, ..] => "utf-8",
        [0xfe, 0xff, ..] => "utf-16be",
        [0xff, 0xfe, ..] => "utf-16le",
        _ => return false,
    };
    let name = encoding.to_ascii_lowercase();
    let name = if name == "utf8" { "utf-8" } else { &name };
    name != marked && (name != "utf-16" || marked == "utf-8")
}

/// Whether a document type declaration refers to another resource.
#[cfg(feature = "xml")]
pub(crate) fn is_external(text: &str) -> bool {
    let Some((head, rest)) = text.split_once("<!DOCTYPE") else {
        return false;
    };
    // An element before it means that this is text or a comment.
    let element = |c: char| c.is_alphabetic() || c == '_';
    if head.split('<').skip(1).any(|s| s.starts_with(element)) {
        return false;
    }
    let end = rest.find(['[', '>']).unwrap_or(rest.len());
    let has = |s: &str| {
        s.split(['"', '\'']).step_by(2).any(|s| {
            s.split_ascii_whitespace().any(|w| w == "SYSTEM" || w == "PUBLIC")
        })
    };
    if has(&rest[..end]) {
        return true;
    }
    if !rest[end..].starts_with('[') {
        return false;
    }
    let subset = rest[end..].split("]>").next().unwrap_or_default();
    subset.split("<!ENTITY").skip(1).any(|s| {
        let s = s.split('>').next().unwrap_or_default();
        has(s) && !s.contains("NDATA")
    })
}

#[cfg(feature = "xml")]
fn document(
    text: &str,
    o: &Options,
    fragment: bool,
    url: Option<&str>,
    c: &Call<'_, '_, '_>,
) -> Result<Sequence> {
    let strip = strips(o)?;
    let trusted = o.boolean("trust-external", false);
    if trusted && c.ctx.sandboxed {
        return Err(untrusted("trust-external"));
    }
    if !trusted && !fragment && is_external(text) {
        return Err(Error::new(
            ErrorCode::Fodc0016,
            "the document refers to other resources",
        ));
    }
    let base = match (url, o.string("base-uri")) {
        (Some(url), _) => Some(url.to_string()),
        (None, Some(b)) => Some(
            uri::resolve_ref(&b, c.ctx.static_ctx.base_uri()).unwrap_or(b),
        ),
        _ => c.ctx.static_ctx.base_uri().map(ToString::to_string),
    };
    let validate = o.boolean("dtd-validation", false);
    let trusted = trusted && is_external(text);
    let dtd = if validate || trusted {
        let fetch = |uri: &str| decode(&bytes(uri, c).ok()?, None);
        if !trusted {
            // Below, exi reads only what `dtd::read` makes of this.
            nodefn::parse(text, c.ctx, false)?;
        }
        dtd::read(text, base.as_deref(), &fetch)?
    } else {
        None
    };
    if validate && dtd.is_none() {
        return Err(Error::new(
            ErrorCode::Fodc0007,
            "a document without a DTD cannot be validated",
        ));
    }
    let text = dtd.as_ref().map_or(text, |d| &d.text);
    let mut doc = nodefn::parse(text, c.ctx, fragment)?;
    if o.boolean("xinclude", false) {
        const XI: &str = "http://www.w3.org/2001/XInclude";
        let view = TreeView::new(&doc);
        let includes = view
            .descendants(doc.document_node())
            .into_iter()
            .any(|i| view.node_name(i).is_some_and(|n| n.uri() == XI));
        if includes {
            return Err(Error::new(
                ErrorCode::Fodc0013,
                "XInclude is not supported",
            ));
        }
    }
    let mut blank = match &dtd {
        Some(dtd) if validate => dtd.validate(&TreeView::new(&doc))?,
        _ => Vec::new(),
    };
    if strip {
        blank.clear();
        blanks(&TreeView::new(&doc), doc.document_node(), &mut blank);
    }
    for id in blank {
        doc.unlink(id);
    }
    let node = doc.document_node();
    if let Some(url) = url {
        doc.set_url(url);
        let id = c.ctx.docs.add_variant(doc, &variant(o, url)?);
        return Ok(Node::dom(id, node).into());
    }
    let id = c.ctx.docs.store_created(doc, fragment, base.as_deref());
    Ok(Sequence::from(Node::dom(id, node)))
}

#[cfg(not(feature = "xml"))]
fn document(
    _: &str,
    _: &Options,
    _: bool,
    _: Option<&str>,
    _: &Call<'_, '_, '_>,
) -> Result<Sequence> {
    Err(Error::new(ErrorCode::Fodc0013, "no XML parser in this build"))
}

/// Finds text nodes of white space outside `xml:space="preserve"`.
#[cfg(feature = "xml")]
fn blanks(view: &TreeView<'_, '_>, id: NodeId, out: &mut Vec<NodeId>) {
    if view.kind(id) == Some(XdmNodeKind::Element)
        && deep_equal::space(view, id, false)
    {
        return;
    }
    for i in view.children(id) {
        if view.kind(i) == Some(XdmNodeKind::Text) {
            if view.string_value(i).chars().all(strings::is_space) {
                out.push(i);
            }
        } else {
            blanks(view, i, out);
        }
    }
}

const HTML: [(&str, &str); 2] =
    [("encoding", "xs:string?"), ("fail-on-error", "xs:boolean?")];

#[cfg(feature = "html")]
fn html(name: &str, c: &Call<'_, '_, '_>) -> Result<Sequence> {
    let bad = |m: String| Error::new(ErrorCode::Fodc0011, m);
    let o = c.options(1, &HTML)?;
    let encoding = o.string("encoding");
    let mut url = None;
    let text = if name == "html-doc" {
        let Some(uri) = c.string(0) else { return Ok(Sequence::empty()) };
        let missing =
            |e: Error| Error::new(ErrorCode::Fodc0002, e.to_string());
        let base = c.ctx.static_ctx.base_uri();
        let uri = uri::resolve_ref(&uri, base).map_err(missing)?;
        let data = bytes(&uri, c).map_err(missing)?;
        url = Some(uri);
        decode(&data, encoding.as_deref())
            .ok_or_else(|| bad("bytes that are not text".into()))?
    } else {
        match input(c, encoding.as_deref()).map_err(|e| bad(e.to_string()))? {
            Some(s) => s,
            None => return Ok(Sequence::empty()),
        }
    };
    let xhtml =
        exi::html::html_to_xhtml(&text).map_err(|e| bad(e.to_string()))?;
    if o.boolean("fail-on-error", false) {
        if let Some(e) = super::html::error(&text) {
            return Err(bad(e));
        }
    }
    let none = native::options(&XdmMap::new(), &[], c.ctx)?;
    document(&xhtml, &none, false, url.as_deref(), c)
}

#[cfg(not(feature = "html"))]
fn html(_: &str, c: &Call<'_, '_, '_>) -> Result<Sequence> {
    c.options(1, &HTML)?;
    if c.vals[0].is_empty() {
        return Ok(Sequence::empty());
    }
    Err(Error::new(ErrorCode::Fodc0011, "no HTML parser in this build"))
}

fn properties() -> Sequence {
    let mut map = XdmMap::new();
    let decimal = |s: &str| DecimalValue::parse(s).map(Atomic::Decimal).ok();
    let mut add = |name: &str, value: Option<Atomic>| {
        if let Some(value) = value {
            let name = Atomic::QName(OwnedName::new("", name));
            map.insert(name, value.into());
        }
    };
    add("xpath-version", decimal("4.0"));
    add("xsd-version", decimal("1.1"));
    add("product-name", Some(Atomic::string("exege")));
    add("product-version", Some(Atomic::string(env!("CARGO_PKG_VERSION"))));
    for (name, has) in [
        ("schema-aware", false),
        ("accepts-typed-data", false),
        ("supports-xinclude", false),
        ("supports-dtd-validation", cfg!(feature = "xml")),
        ("supports-dtd-attribute-typing", cfg!(feature = "xml")),
        ("supports-invisible-xml", true),
        ("supports-dynamic-xquery", cfg!(feature = "xquery")),
        ("supports-dynamic-xslt", cfg!(feature = "xslt")),
        ("supports-binary-library", false),
        ("supports-file-library", false),
        ("supports-arithmetic-mode-decimal", false),
    ] {
        add(name, Some(Atomic::boolean(has)));
    }
    Sequence::one(Item::from(map))
}
