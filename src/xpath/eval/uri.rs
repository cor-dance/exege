// URI functions (F&O 4.0 §8.1, §2.5, §2.6, §10.1).
//
// | Function | Result |
// |---|---|
// | `resolve-uri($rel, $base?)` | RFC 3986 §5.2 resolution against `$base` or the static base URI |
// | `static-base-uri()` | The static context's base URI, if any |
// | `base-uri($node?)` | The document's URI, adjusted by `xml:base` on the element and its ancestors |
// | `document-uri($node?)` | The URI of a document node, if it has one |
// | `doc($uri)`, `doc-available($uri)` | A document by URI (feature `xml`) |
//
// `doc` resolves its argument against the static base URI and first
// looks for a document with that URL in the `DocSet`, so one URI
// always gives the same document. Otherwise it reads the text through
// the `TextResolver`, parses it and keeps it. An invalid URI raises
// FODC0005; text that cannot be read or parsed, FODC0002.
//
// A document's URI is `exi::dom::Document::url`. A relative `$rel`
// with no base raises FONS0005; a base that is not absolute or has a
// fragment, or text that is not a URI reference, raises FORG0002.
use super::*;

/// True if `fn:{local}#{n}` is defined here.
pub(super) fn available(local: &str, n: usize) -> bool {
    match local {
        "resolve-uri" => matches!(n, 1 | 2),
        "static-base-uri" => n == 0,
        "base-uri" | "document-uri" => n <= 1,
        "doc" | "doc-available" => cfg!(feature = "xml") && n == 1,
        _ => false,
    }
}

pub(super) fn call(
    local: &str,
    vals: &[Sequence],
    ctx: &DynamicContext<'_, '_>,
) -> Option<Result<Sequence>> {
    if !available(local, vals.len()) {
        return None;
    }
    let uri = |s: Option<String>| match s {
        Some(s) => Sequence::from(Atomic::AnyUri(s.into())),
        None => Sequence::empty(),
    };
    Some(match local {
        "static-base-uri" => {
            Ok(uri(ctx.static_ctx.base_uri().map(str::to_string)))
        }
        "resolve-uri" => (|| {
            if vals[0].is_empty() {
                return Ok(Sequence::empty());
            }
            let rel = opt_string(&vals[0], ctx)?;
            let base = match vals.get(1) {
                Some(b) => Some(single_atomic(b, ctx)?.to_xpath_string()),
                None => ctx.static_ctx.base_uri().map(str::to_string),
            };
            let mut base = base.as_deref();
            if !ctx.static_ctx.xpath31 {
                // The base may have a fragment, which does not count.
                base = base.and_then(|b| b.split('#').next());
            }
            Ok(uri(Some(resolve_ref(&rel, base)?)))
        })(),
        "doc" | "doc-available" => (|| {
            if vals[0].is_empty() {
                return Ok(if local == "doc" {
                    Sequence::empty()
                } else {
                    Sequence::from(Atomic::boolean(false))
                });
            }
            let found = doc(&opt_string(&vals[0], ctx)?, ctx);
            Ok(match (local, found) {
                ("doc", found) => Sequence::from(found?),
                (_, found) => Sequence::from(Atomic::boolean(found.is_ok())),
            })
        })(),
        _ => node_arg(vals, ctx).and_then(|node| {
            let Some(Node::Dom { doc, id }) = node else {
                return Ok(Sequence::empty());
            };
            let view = ctx.view(doc)?;
            Ok(uri(if local == "base-uri" {
                base_uri(&view, id)
            } else {
                document_uri(&view, id)
            }))
        }),
    })
}

/// The document node for `uri`, loading it the first time.
pub(crate) fn doc(uri: &str, ctx: &DynamicContext<'_, '_>) -> Result<Node> {
    let unread = |msg: String| Error::new(ErrorCode::Fodc0002, msg);
    let uri =
        resolve_ref(uri, ctx.static_ctx.base_uri()).map_err(|e| {
            match e.code() {
                ErrorCode::Forg0002 => Error::new(
                    ErrorCode::Fodc0005,
                    format!("invalid URI {uri:?}"),
                ),
                _ => unread(format!("no base URI for {uri:?}")),
            }
        })?;
    let id = match ctx.docs.find_url(&uri) {
        Some(id) => id,
        None => load(&uri, ctx, unread)?,
    };
    let view = ctx.view(id)?;
    Ok(Node::dom(id, view.document_node()))
}

#[cfg(feature = "xml")]
fn load(
    uri: &str,
    ctx: &DynamicContext<'_, '_>,
    unread: impl Fn(String) -> Error,
) -> Result<DocId> {
    if ctx.sandboxed {
        return Err(untrusted(uri));
    }
    let resolver = ctx
        .text_resolver()
        .ok_or_else(|| unread(format!("no resolver for {uri}")))?;
    let mut text =
        resolver.text(uri, None).map_err(|e| unread(e.to_string()))?;
    if let Some(range) = nodefn::encoding_range(&text) {
        text.replace_range(range, "UTF-8");
    }
    let strings = ctx
        .docs
        .strings()
        .ok_or_else(|| unread("no string pool for new documents".into()))?;
    let mut doc = exi::dom::Document::parse_xml(strings, text.as_bytes())
        .map_err(|e| unread(format!("{uri}: {e}")))?;
    if let Some(name) = nodefn::undeclared_entity(&doc) {
        // XPath 4.0: the text of such an entity takes an option.
        if !ctx.static_ctx.xpath31
            && super::library::resources::is_external(&text)
        {
            return Err(Error::new(
                ErrorCode::Fodc0016,
                format!("{uri}: the entity &{name}; is in another file"),
            ));
        }
        return Err(unread(format!("{uri}: undeclared entity &{name};")));
    }
    doc.set_url(uri);
    Ok(ctx.docs.add_created(doc))
}

#[cfg(not(feature = "xml"))]
fn load(
    uri: &str,
    _: &DynamicContext<'_, '_>,
    unread: impl Fn(String) -> Error,
) -> Result<DocId> {
    Err(unread(format!("{uri}: no XML parser in this build")))
}

fn node_arg(
    vals: &[Sequence],
    ctx: &DynamicContext<'_, '_>,
) -> Result<Option<Node>> {
    match vals.first() {
        None => match ctx.require_context_item()? {
            Item::Node(n) => Ok(Some(n.clone())),
            _ => Err(Error::new(
                ErrorCode::Xpty0004,
                "context item is not a node",
            )),
        },
        Some(s) if s.is_empty() => Ok(None),
        Some(s) => match single_item(s)? {
            Item::Node(n) => Ok(Some(n.clone())),
            _ => Err(Error::new(ErrorCode::Xpty0004, "expected a node")),
        },
    }
}

fn document_uri(view: &TreeView<'_, '_>, id: NodeId) -> Option<String> {
    (view.kind(id) == Some(XdmNodeKind::Document))
        .then(|| view.document().url().map(str::to_string))
        .flatten()
}

/// The base URI of a node: `xml:base` on the element and its ancestors,
/// resolved against the document's URI. Nodes other than documents,
/// elements and processing instructions use their parent's.
pub(crate) fn base_uri(view: &TreeView<'_, '_>, id: NodeId) -> Option<String> {
    let start = match view.kind(id)? {
        XdmNodeKind::Document => {
            return view.base_uri.map(str::to_string);
        }
        XdmNodeKind::Element => id,
        XdmNodeKind::Namespace => return None,
        _ => view.parent(id)?,
    };
    let mut bases = Vec::new();
    let mut cur = Some(start);
    while let Some(n) = cur {
        if view.kind(n) == Some(XdmNodeKind::Element) {
            for a in view.attributes(n) {
                if view.node_name(a).is_some_and(|q| q.is(XML_NS, "base")) {
                    bases.push(view.string_value(a));
                }
            }
        }
        cur = view.parent(n);
    }
    let mut base = view.base_uri.map(str::to_string);
    for b in bases.iter().rev() {
        base = Some(match &base {
            Some(outer) => resolve_ref(b, Some(outer)).unwrap_or(b.clone()),
            None => b.clone(),
        });
    }
    base
}

fn forg0002(msg: &str) -> Error {
    Error::new(ErrorCode::Forg0002, msg.to_string())
}

/// A URI reference split by RFC 3986 appendix B.
struct Parts<'a> {
    scheme: Option<&'a str>,
    authority: Option<&'a str>,
    path: &'a str,
    query: Option<&'a str>,
    fragment: Option<&'a str>,
}

fn split(s: &str) -> Parts<'_> {
    let (s, fragment) = match s.split_once('#') {
        Some((a, f)) => (a, Some(f)),
        None => (s, None),
    };
    let (s, query) = match s.split_once('?') {
        Some((a, q)) => (a, Some(q)),
        None => (s, None),
    };
    let scheme_end = s.find(':').filter(|&i| {
        i > 0
            && !s[..i].contains(['/', '?', '#'])
            && s.as_bytes()[0].is_ascii_alphabetic()
            && s[..i]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
    });
    let (scheme, rest) = match scheme_end {
        Some(i) => (Some(&s[..i]), &s[i + 1..]),
        None => (None, s),
    };
    let (authority, path) = match rest.strip_prefix("//") {
        Some(r) => {
            let end = r.find('/').unwrap_or(r.len());
            (Some(&r[..end]), &r[end..])
        }
        None => (None, rest),
    };
    Parts { scheme, authority, path, query, fragment }
}

/// RFC 3986 §5.2.4.
fn remove_dot_segments(path: &str) -> String {
    let mut input = path.to_string();
    let mut out = String::new();
    while !input.is_empty() {
        if let Some(r) = input.strip_prefix("../") {
            input = r.to_string();
        } else if let Some(r) = input.strip_prefix("./") {
            input = r.to_string();
        } else if input.starts_with("/./") {
            input.replace_range(..3, "/");
        } else if input == "/." {
            input = "/".into();
        } else if input.starts_with("/../") || input == "/.." {
            let n = if input == "/.." { 3 } else { 4 };
            input.replace_range(..n, "/");
            match out.rfind('/') {
                Some(i) => out.truncate(i),
                None => out.clear(),
            }
        } else if input == "." || input == ".." {
            input.clear();
        } else {
            let start = usize::from(input.starts_with('/'));
            let end =
                input[start..].find('/').map_or(input.len(), |i| i + start);
            out.push_str(&input[..end]);
            input.replace_range(..end, "");
        }
    }
    out
}

/// True for text F&O accepts as a URI reference: no spaces or other
/// characters a URI cannot hold, and `%` only before two hex digits.
fn valid(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                if !(i + 2 < b.len()
                    && b[i + 1].is_ascii_hexdigit()
                    && b[i + 2].is_ascii_hexdigit())
                {
                    return false;
                }
                i += 3;
                continue;
            }
            b' ' | b'<' | b'>' | b'"' | b'{' | b'}' | b'|' | b'\\' | b'^'
            | b'`' => return false,
            c if c < 0x20 || c == 0x7F => return false,
            _ => {}
        }
        i += 1;
    }
    s.matches('#').count() <= 1
}

/// Resolves `rel` against `base` (RFC 3986 §5.2.2).
pub(crate) fn resolve_ref(rel: &str, base: Option<&str>) -> Result<String> {
    if !valid(rel) {
        return Err(forg0002("invalid relative URI"));
    }
    let r = split(rel);
    if r.scheme.is_some() {
        return Ok(rel.to_string());
    }
    // Without a scheme, a colon in the first segment is not allowed.
    if r.authority.is_none()
        && r.path.split('/').next().is_some_and(|seg| seg.contains(':'))
    {
        return Err(forg0002("invalid relative URI"));
    }
    let base = base.ok_or_else(|| {
        Error::new(ErrorCode::Fons0005, "no base URI to resolve against")
    })?;
    if !valid(base) {
        return Err(forg0002("invalid base URI"));
    }
    let b = split(base);
    let Some(scheme) = b.scheme.filter(|_| b.fragment.is_none()) else {
        return Err(forg0002("base URI is not absolute"));
    };
    let (authority, path, query) = if r.authority.is_some() {
        (r.authority, remove_dot_segments(r.path), r.query)
    } else if r.path.is_empty() {
        (b.authority, b.path.to_string(), r.query.or(b.query))
    } else if r.path.starts_with('/') {
        (b.authority, remove_dot_segments(r.path), r.query)
    } else {
        let merged = if b.authority.is_some() && b.path.is_empty() {
            format!("/{}", r.path)
        } else {
            match b.path.rfind('/') {
                Some(i) => format!("{}{}", &b.path[..=i], r.path),
                None => r.path.to_string(),
            }
        };
        (b.authority, remove_dot_segments(&merged), r.query)
    };
    let mut out = format!("{scheme}:");
    if let Some(a) = authority {
        out.push_str("//");
        out.push_str(a);
    }
    out.push_str(&path);
    if let Some(q) = query {
        out.push('?');
        out.push_str(q);
    }
    if let Some(f) = r.fragment {
        out.push('#');
        out.push_str(f);
    }
    Ok(out)
}
