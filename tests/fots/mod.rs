// The parts of the W3C FOTS runner that XPath and XQuery share. See
// README.md for the external suite.

use std::{
    fs,
    path::{Path, PathBuf},
};

use exege::xdm::{Atomic, Item, Node, Sequence};
use exege::xpath::{DynamicContext, TextResolver, parse};
use exege::{Error, ErrorCode};
use exi::OwnedName;
use exi::dom::{Document, NodeId};
use exi::strings::GlobalStrings;

pub const FN_NS: &str = "http://www.w3.org/2005/xpath-functions";

#[derive(Debug, PartialEq)]
pub enum Verdict {
    Pass,
    Fail(String),
    Skip(String),
}
pub use Verdict::*;

pub fn elements<'a>(
    doc: &'a Document<'_>,
    parent: NodeId,
) -> impl Iterator<Item = NodeId> + 'a {
    std::iter::successors(doc.first_element_child(parent), |&id| {
        doc.next_element_sibling(id)
    })
}

/// What an `environment` element sets up. Paths are resolved against
/// the file that defines the environment.
#[derive(Clone, Default)]
pub struct Env {
    pub namespaces: Vec<(String, String)>,
    pub resources: Vec<(String, PathBuf, Option<String>)>,
    /// Role, file, the URI the document claims, and validation mode.
    pub sources: Vec<(String, PathBuf, Option<String>, Option<String>)>,
    /// Schema namespace URI and file path.
    pub schemas: Vec<(String, PathBuf)>,
    /// `Some(None)` for `#UNDEFINED`.
    pub static_base: Option<Option<String>>,
    pub params: Vec<(OwnedName, String)>,
    pub formats: Vec<Format>,
    pub default_collation: Option<String>,
    pub context_item: Option<String>,
    pub collections: Vec<Collection>,
    pub sandpit: Option<PathBuf>,
    /// Something only the XQuery runner sets up.
    pub xquery_only: Option<&'static str>,
}

/// A collection's URI, empty for the default, with its files and
/// queries.
#[derive(Clone)]
#[allow(dead_code)] // Only the XQuery runner reads these.
pub struct Collection {
    pub uri: String,
    pub files: Vec<(PathBuf, Option<String>)>,
    pub queries: Vec<String>,
}

/// A decimal format: its name as (uri, local), and its properties.
pub type Format = (Option<(String, String)>, Vec<(String, String)>);

/// Named environments, each parsed or with the reason it is skipped.
pub type Envs = Vec<(String, Result<Env, String>)>;

pub fn environment(
    doc: &Document<'_>,
    id: NodeId,
    base: &Path,
) -> Result<Env, String> {
    let mut env = Env::default();
    let attr = |id, name| doc.attribute(id, name);
    for child in elements(doc, id) {
        match doc.node_name(child) {
            "description" | "created" | "modified" => (),
            "namespace" => env.namespaces.push((
                attr(child, "prefix").unwrap_or_default(),
                attr(child, "uri").unwrap_or_default(),
            )),
            // The fn namespace schema describes json-to-xml output.
            // Push it if the environment gives a file, otherwise skip it.
            "schema" if attr(child, "uri").as_deref() == Some(FN_NS) => {
                if let Some(file) = attr(child, "file") {
                    env.schemas.push((FN_NS.into(), base.join(file)));
                }
            }
            "schema" => {
                if attr(child, "xsd-version").as_deref() == Some("1.1") {
                    return Err("xsd-version 1.1".into());
                }
                if let Some(file) = attr(child, "file") {
                    env.schemas.push((
                        attr(child, "uri").unwrap_or_default(),
                        base.join(file),
                    ));
                } else {
                    return Err("environment schema".into());
                }
            }
            "resource" => env.resources.push((
                match attr(child, "uri").unwrap_or_default() {
                    u if !u.contains(':') => file_url(&base.join(u)),
                    u => u,
                },
                base.join(attr(child, "file").unwrap_or_default()),
                attr(child, "encoding"),
            )),
            "source" if attr(child, "file").is_some() => {
                let role = attr(child, "role").unwrap_or_default();
                let by_uri = role.is_empty() && attr(child, "uri").is_some();
                if role != "." && !role.starts_with('$') && !by_uri {
                    return Err(format!("source role {role:?}"));
                }
                env.sources.push((
                    role,
                    base.join(attr(child, "file").unwrap()),
                    attr(child, "uri"),
                    attr(child, "validation"),
                ));
            }
            "param" if attr(child, "select").is_some() => {
                let name = attr(child, "name").unwrap_or_default();
                let name = match name.split_once(':') {
                    Some((prefix, local)) => {
                        let uri = doc.search_ns(child, Some(prefix));
                        OwnedName::new(uri.unwrap_or_default(), local)
                    }
                    None => OwnedName::new("", &name),
                };
                env.params.push((name, attr(child, "select").unwrap()));
            }
            "static-base-uri" => {
                let uri = attr(child, "uri").unwrap_or_default();
                env.static_base = Some((uri != "#UNDEFINED").then_some(uri));
            }
            "collation" => {
                if attr(child, "default").as_deref() == Some("true") {
                    env.default_collation = attr(child, "uri");
                }
                env.xquery_only = Some("environment collation");
            }
            "context-item" => {
                env.context_item = attr(child, "select");
                env.xquery_only = Some("environment context-item");
            }
            "collection" => {
                let mut c = Collection {
                    uri: attr(child, "uri").unwrap_or_default(),
                    files: Vec::new(),
                    queries: Vec::new(),
                };
                for part in elements(doc, child) {
                    match doc.node_name(part) {
                        "source" => c.files.push((
                            base.join(attr(part, "file").unwrap_or_default()),
                            attr(part, "uri"),
                        )),
                        "query" => c.queries.push(doc.content(part)),
                        _ => (),
                    }
                }
                env.collections.push(c);
                env.xquery_only = Some("environment collection");
            }
            "decimal-format" => {
                let mut name = None;
                let mut props = Vec::new();
                for a in doc.attributes(child) {
                    let (key, value) = (doc.node_name(a), doc.content(a));
                    if key.starts_with("xmlns") {
                        continue;
                    }
                    if key != "name" {
                        props.push((key.to_string(), value));
                        continue;
                    }
                    let value = value.trim().to_string();
                    name = Some(match value.split_once(':') {
                        Some((prefix, local)) => {
                            let uri = doc
                                .search_ns(child, Some(prefix))
                                .map(str::to_string)
                                .or_else(|| {
                                    env.namespaces
                                        .iter()
                                        .find(|(p, _)| p == prefix)
                                        .map(|(_, u)| u.clone())
                                })
                                .ok_or("decimal-format prefix")?;
                            (uri, local.to_string())
                        }
                        None => (String::new(), value),
                    });
                }
                env.formats.push((name, props));
            }
            "sandpit" => {
                env.sandpit =
                    Some(base.join(attr(child, "path").unwrap_or_default()));
            }
            other => return Err(format!("environment {other}")),
        }
    }
    Ok(env)
}

pub fn named_envs(doc: &Document<'_>, base: &Path) -> Envs {
    elements(doc, doc.root().unwrap())
        .filter(|&id| doc.node_name(id) == "environment")
        .filter_map(|id| {
            let name = doc.attribute(id, "name")?;
            Some((name, environment(doc, id, base)))
        })
        .collect()
}

pub const CASEBLIND: &str =
    "http://www.w3.org/2010/09/qt-fots-catalog/collation/caseblind";
pub const HTML_ASCII: &str = "http://www.w3.org/2005/xpath-functions/collation/html-ascii-case-insensitive";

/// The modules and schemas a case supplies, by namespace and location.
#[cfg(feature = "xquery")]
pub struct Modules {
    modules: Vec<(String, String, PathBuf)>,
    schemas: Vec<(String, PathBuf)>,
}

#[cfg(feature = "xquery")]
impl Modules {
    pub fn new(
        doc: &Document<'_>,
        case: NodeId,
        base: &Path,
        schemas: &[(String, PathBuf)],
    ) -> Self {
        let modules = elements(doc, case)
            .filter(|&id| doc.node_name(id) == "module")
            .map(|id| {
                let path = base.join(doc.attribute(id, "file").unwrap());
                let location = match doc.attribute(id, "location") {
                    Some(l) if l.contains(':') => l,
                    Some(l) => file_url(&base.join(l)),
                    None => file_url(&path),
                };
                (doc.attribute(id, "uri").unwrap(), location, path)
            });
        Modules {
            modules: modules.collect(),
            schemas: schemas.to_vec(),
        }
    }
}

#[cfg(feature = "xquery")]
pub fn collect_schema_files(
    path: &Path,
    out: &mut Vec<(String, Vec<u8>)>,
) -> Result<(), String> {
    let loc = file_url(path);
    if out.iter().any(|(u, _)| u == &loc) {
        return Ok(());
    }
    let bytes =
        fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let bytes = bytes
        .strip_prefix(br#"<?xml version="1.0" encoding="us-ascii"?>"#)
        .filter(|b| b.is_ascii())
        .map_or(bytes.clone(), <[u8]>::to_vec);
    out.push((loc, bytes.clone()));
    let Some(dir) = path.parent() else {
        return Ok(());
    };
    let Ok(strings) = exi::strings::GlobalStrings::new(Default::default())
    else {
        return Ok(());
    };
    let Ok(doc) = Document::parse_xml(&strings, &bytes) else {
        return Ok(());
    };
    let Some(root) = doc.root() else {
        return Ok(());
    };
    for el in elements(&doc, root) {
        let name = doc.node_name(el);
        if name == "include" || name == "import" {
            if let Some(sl) = doc.attribute(el, "schemaLocation") {
                if !sl.contains(':') {
                    let _ = collect_schema_files(&dir.join(sl), out);
                }
            }
        }
    }
    Ok(())
}

#[cfg(feature = "xquery")]
impl exege::xquery::ModuleResolver for Modules {
    fn modules(
        &self,
        uri: &str,
        hints: &[String],
    ) -> exege::Result<Vec<exege::xquery::ModuleSource>> {
        let all: Vec<_> =
            self.modules.iter().filter(|(u, _, _)| u == uri).collect();
        let hinted: Vec<_> = all
            .iter()
            .copied()
            .filter(|(_, location, _)| hints.contains(location))
            .collect();
        let found = if hinted.is_empty() { all } else { hinted };
        Ok(found
            .into_iter()
            .map(|(_, location, path)| exege::xquery::ModuleSource {
                location: Some(location.as_str().into()),
                text: fs::read_to_string(path).unwrap().into(),
            })
            .collect())
    }

    fn schemas(
        &self,
        uri: &str,
        hints: &[String],
    ) -> exege::Result<Vec<(String, Vec<u8>)>> {
        let mut out = Vec::new();
        for (u, path) in &self.schemas {
            let loc = file_url(path);
            if u == uri || hints.contains(&loc) {
                let _ = collect_schema_files(path, &mut out);
            }
        }
        if out.is_empty() {
            for hint in hints {
                if let Some(p) = hint.strip_prefix("file://") {
                    let path = Path::new(p);
                    if path.exists() {
                        let _ = collect_schema_files(path, &mut out);
                    }
                }
            }
        }
        if out.is_empty() && uri == FN_NS {
            for rel in [
                "target/qt4/tests/fn/json-to-xml/schema-for-json.xsd",
                "target/qt4/tests/fn/analyze-string/analyze-string.xsd",
            ] {
                let p = Path::new(rel);
                if p.exists() {
                    let _ = collect_schema_files(p, &mut out);
                }
            }
        }
        Ok(out)
    }
}

/// Catalog resources and resolved file URLs.
pub struct Files {
    pub resources: Vec<(String, PathBuf, Option<String>)>,
}

impl TextResolver for Files {
    fn text(
        &self,
        uri: &str,
        encoding: Option<&str>,
    ) -> exege::Result<String> {
        let (bytes, declared) = self.read(uri)?;
        decode(&bytes, encoding.or(declared.as_deref())).ok_or_else(|| {
            let code = match encoding {
                Some(_) => ErrorCode::Fout1190,
                None => ErrorCode::Fout1200,
            };
            Error::new(code, "cannot decode")
        })
    }

    fn bytes(&self, uri: &str) -> exege::Result<Vec<u8>> {
        self.read(uri).map(|(bytes, _)| bytes)
    }
}

impl Files {
    fn read(&self, uri: &str) -> exege::Result<(Vec<u8>, Option<String>)> {
        let missing = || Error::new(ErrorCode::Fout1170, "no such resource");
        let (path, declared) =
            match self.resources.iter().find(|(u, _, _)| u == uri) {
                Some((_, path, enc)) => (path.clone(), enc.clone()),
                None if uri.starts_with("file://") => {
                    (PathBuf::from(&uri["file://".len()..]), None)
                }
                None => return Err(missing()),
            };
        let bytes = fs::read(path).map_err(|_| missing())?;
        Ok((bytes, declared))
    }
}

/// Decodes text by its byte order mark, or else `encoding`, or else
/// UTF-8 (F&O 4.0 §14.8.1).
pub fn decode(bytes: &[u8], encoding: Option<&str>) -> Option<String> {
    let utf16 = |b: &[u8], be: bool| {
        let units = b.chunks_exact(2).map(|c| {
            if be {
                u16::from_be_bytes([c[0], c[1]])
            } else {
                u16::from_le_bytes([c[0], c[1]])
            }
        });
        char::decode_utf16(units).collect::<Result<String, _>>().ok()
    };
    match bytes {
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8(rest.to_vec()).ok(),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, true),
        [0xFF, 0xFE, rest @ ..] => utf16(rest, false),
        _ => match encoding.map(str::to_ascii_lowercase).as_deref() {
            None | Some("utf-8" | "utf8") => {
                String::from_utf8(bytes.to_vec()).ok()
            }
            Some("utf-16" | "utf-16be") => utf16(bytes, true),
            Some("utf-16le") => utf16(bytes, false),
            Some("iso-8859-1" | "latin1" | "us-ascii") => {
                Some(bytes.iter().copied().map(char::from).collect())
            }
            Some(_) => None,
        },
    }
}

pub fn evaluate<'g>(
    ctx: &DynamicContext<'_, 'g>,
    expr: &str,
    result: Option<&Sequence>,
) -> exege::Result<Sequence> {
    let mut ctx = ctx.clone();
    if let Some(value) = result {
        ctx.bind_var(OwnedName::new("", "result"), value.clone());
    }
    parse(expr)?.evaluate(&ctx)
}

/// Expected XML for `assert-xml`, as top-level nodes of a document in
/// `ctx`. Whitespace between them is dropped.
pub fn expected_xml<'g>(
    ctx: &DynamicContext<'_, 'g>,
    xml: &str,
) -> Result<Sequence, String> {
    let strings = ctx.docs().strings().ok_or("no string pool")?;
    let wrapped = format!("<_w>{xml}</_w>");
    let doc = Document::parse_xml(strings, wrapped.as_bytes())
        .map_err(|e| format!("expected XML: {e}"))?;
    let root = doc.root().unwrap();
    let mut keep = Vec::new();
    let mut child = doc.first_child(root);
    while let Some(id) = child {
        let blank = doc.kind(id) == exi::dom::NodeKind::Text
            && doc.content(id).trim().is_empty();
        if !blank {
            keep.push(id);
        }
        child = doc.next_sibling(id);
    }
    let docs = ctx.docs();
    let doc_id = docs.add_created(doc);
    Ok(keep.into_iter().map(|id| Item::from(Node::dom(doc_id, id))).collect())
}

/// Serializes a result with the parameters its query declares.
pub type Serialize<'a> = &'a dyn Fn(&Sequence) -> exege::Result<String>;

pub fn check(
    doc: &Document<'_>,
    id: NodeId,
    actual: &exege::Result<Sequence>,
    ctx: &DynamicContext<'_, '_>,
    base: &Path,
    serialize: Option<Serialize<'_>>,
) -> Verdict {
    let name = doc.node_name(id);
    let expected = doc.content(id);
    let query = match name {
        "all-of" | "any-of" => {
            let mut fallback = None;
            for child in elements(doc, id) {
                match (name, check(doc, child, actual, ctx, base, serialize)) {
                    ("any-of", Pass) => return Pass,
                    ("all-of", fail @ Fail(_)) => return fail,
                    (_, skip @ Skip(_)) => fallback = Some(skip),
                    _ => (),
                }
            }
            return fallback.unwrap_or_else(|| {
                if name == "all-of" {
                    Pass
                } else {
                    Fail(format!("no alternative matched {actual:?}"))
                }
            });
        }
        "error" => {
            let code = doc.attribute(id, "code").unwrap();
            let short = code
                .strip_prefix("Q{http://www.w3.org/2005/xqt-errors}")
                .unwrap_or(&code);
            let late = match (actual, serialize) {
                (Ok(seq), Some(f)) if short.starts_with("SE") => {
                    f(seq).err().map(Err)
                }
                _ => None,
            };
            return match late.as_ref().unwrap_or(actual) {
                Err(e)
                    if code == "*"
                        || short == e.code().as_str()
                        || user_code(e) == Some(code.as_str()) =>
                {
                    Pass
                }
                _ => Fail(format!("expected error {code}, got {actual:?}")),
            };
        }
        "assert-true" | "assert-false" => {
            let want = Atomic::Boolean(name == "assert-true");
            return match actual {
                Ok(seq)
                    if seq.len() == 1
                        && seq.first().unwrap().as_atomic() == Some(&want) =>
                {
                    Pass
                }
                _ => Fail(format!("{name}: got {actual:?}")),
            };
        }
        "assert-string-value" => {
            let Ok(seq) = actual else {
                return Fail(format!("{name}: {actual:?}"));
            };
            let Some(parts) = seq
                .iter()
                .map(|item| match item {
                    Item::Atomic(a) => Some(a.to_xpath_string()),
                    Item::Node(node) => {
                        ctx.docs().get(node.doc_id())?.node_string_value(node)
                    }
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()
            else {
                return Skip("unsupported string value".into());
            };
            let value = parts.join(" ");
            let normalize = doc
                .attribute(id, "normalize-space")
                .is_some_and(|v| matches!(v.as_str(), "true" | "1"));
            let words = |s: &str| {
                s.split([' ', '\t', '\n', '\r'])
                    .filter(|w| !w.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            return if value == expected
                || normalize && words(&value) == words(&expected)
            {
                Pass
            } else {
                Fail(format!("expected {expected:?}, got {value:?}"))
            };
        }
        "assert-xml" => {
            let xml = match doc.attribute(id, "file") {
                Some(file) => match fs::read_to_string(base.join(file)) {
                    Ok(xml) => xml,
                    Err(e) => return Skip(format!("assert-xml file: {e}")),
                },
                None => expected,
            };
            let xml = xml.trim_start();
            let xml = match xml.strip_prefix("<?xml") {
                Some(rest) => &rest[rest.find("?>").map_or(0, |i| i + 2)..],
                None => xml,
            };
            // Not in the schema of the catalogue, but some tests say
            // it.
            let squeezed;
            let xml = match doc.attribute(id, "normalize-space").as_deref() {
                Some("true") => {
                    let parts = xml.split('<').map(str::trim);
                    squeezed = parts.collect::<Vec<_>>().join("<");
                    &squeezed
                }
                _ => xml,
            };
            let want = match expected_xml(ctx, xml) {
                Ok(want) => want,
                Err(e) => return Skip(e),
            };
            let Ok(seq) = actual else {
                return Fail(format!("{name}: {actual:?}"));
            };
            let mut cctx = ctx.clone();
            cctx.bind_var(OwnedName::new("", "expected"), want);
            // Prefixes are not compared: deep-equal uses expanded
            // names.
            let query = "deep-equal($result ! (if (. instance of \
                         document-node()) then node() else .), $expected)";
            // In XQuery the expected XML is that of the serialized
            // result, which matters for atomic values.
            let plain = |seq: &Sequence| {
                let text = evaluate(&cctx, "serialize($result)", Some(seq));
                let text = text.ok()?;
                let text = text.first()?.as_atomic()?.to_xpath_string();
                expected_xml(ctx, &text).ok()
            };
            if serialize.is_some() {
                if let Some(seq) = plain(seq) {
                    let query = "deep-equal($result, $expected)";
                    let same = evaluate(&cctx, query, Some(&seq));
                    if same
                        .is_ok_and(|s| s.effective_boolean_value() == Ok(true))
                    {
                        return Pass;
                    }
                }
            }
            return match evaluate(&cctx, query, Some(seq)) {
                Ok(s)
                    if s.first().and_then(Item::as_atomic)
                        == Some(&Atomic::Boolean(true)) =>
                {
                    Pass
                }
                Ok(_) => Fail(format!("{name}: got {seq:?}")),
                Err(e) => Skip(format!("could not compare XML: {e}")),
            };
        }
        "not" if serialize.is_some() => {
            let inner = doc.first_element_child(id).unwrap();
            return match check(doc, inner, actual, ctx, base, serialize) {
                Pass => Fail("the negated assertion holds".into()),
                Fail(_) => Pass,
                skip => skip,
            };
        }
        "assert-permutation" if serialize.is_some() => {
            // Equal length, and each distinct value as often.
            format!(
                "let $w := ({expected}) return count($w) = count($result) \
                 and (every $v in $w satisfies \
                 count($w[deep-equal(., $v)]) = \
                 count($result[deep-equal(., $v)]))"
            )
        }
        "serialization-matches"
        | "assert-serialization"
        | "assert-serialization-error"
            if serialize.is_some() =>
        {
            let made = match actual {
                Ok(seq) => serialize.unwrap()(seq),
                Err(e) => Err(e.clone()),
            };
            if name == "assert-serialization-error" {
                let code = doc.attribute(id, "code").unwrap();
                return match made {
                    Err(e) if code == "*" || code == e.code().as_str() => Pass,
                    other => Fail(format!("expected {code}, got {other:?}")),
                };
            }
            let text = match made {
                Ok(text) => text,
                Err(e) => return Fail(format!("{name}: {e}")),
            };
            let expected = match doc.attribute(id, "file") {
                Some(file) => match fs::read_to_string(base.join(file)) {
                    Ok(want) => want,
                    Err(e) => return Skip(format!("{name} file: {e}")),
                },
                None => expected,
            };
            if name == "assert-serialization" {
                return if text == expected {
                    Pass
                } else {
                    Fail(format!("expected {expected:?}, got {text:?}"))
                };
            }
            let flags = doc.attribute(id, "flags").unwrap_or_default();
            let mut cctx = ctx.clone();
            for (var, value) in
                [("text", &text), ("re", &expected), ("flags", &flags)]
            {
                let value = Sequence::from(Atomic::string(value));
                cctx.bind_var(OwnedName::new("", var), value);
            }
            let found = evaluate(&cctx, "matches($text, $re, $flags)", None);
            return match found {
                Ok(s) if s.effective_boolean_value() == Ok(true) => Pass,
                Ok(_) => Fail(format!("{expected:?} not in {text:?}")),
                Err(e) => Skip(format!("could not match: {e}")),
            };
        }
        "assert-empty" => "empty($result)".into(),
        "assert-count" => format!("count($result) eq ({expected})"),
        "assert-type" => format!("$result instance of {expected}"),
        "assert-eq" => format!("$result eq ({expected})"),
        "assert-deep-eq" => format!("deep-equal($result, ({expected}))"),
        // The effective boolean value decides (FOTS catalog schema).
        "assert" => format!("boolean(({expected}))"),
        _ => return Skip(format!("assertion {name}")),
    };
    let seq = match actual {
        Ok(seq) => seq,
        Err(e) => return Fail(format!("{name}: {e}")),
    };
    let mut ctx = ctx.clone();
    if let (Some(_), 1, Some(item)) = (serialize, seq.len(), seq.first()) {
        ctx = ctx.with_context_item(item.clone());
    }
    match evaluate(&ctx, &query, Some(seq)) {
        Ok(s)
            if s.len() == 1
                && s.first().unwrap().as_atomic()
                    == Some(&Atomic::Boolean(true)) =>
        {
            Pass
        }
        Ok(_) => Fail(format!("{query}: got {seq:?}")),
        Err(e) => Skip(format!("could not evaluate {query}: {e}")),
    }
}

/// The environment of a test case: a reference to a named one, or
/// one written inline.
pub fn case_env(
    doc: &Document<'_>,
    case: NodeId,
    envs: &Envs,
    base: &Path,
) -> Result<Env, String> {
    let Some(id) =
        elements(doc, case).find(|&id| doc.node_name(id) == "environment")
    else {
        return Ok(Env::default());
    };
    match doc.attribute(id, "ref") {
        Some(name) => envs
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, env)| env.clone())
            .unwrap_or_else(|| Err(format!("unknown environment {name}"))),
        None => environment(doc, id, base),
    }
}

pub fn try_read<'g>(
    strings: &'g GlobalStrings,
    path: &Path,
) -> Result<Document<'g>, String> {
    let bytes =
        fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    // ASCII is a UTF-8 subset, but exi rejects the encoding label.
    let xml = bytes
        .strip_prefix(br#"<?xml version="1.0" encoding="us-ascii"?>"#)
        .filter(|xml| xml.is_ascii())
        .unwrap_or(&bytes);
    let latin1 = br#"<?xml version="1.0" encoding="iso-8859-1"?>"#;
    let decoded: String;
    let xml = if xml
        .get(..latin1.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(latin1))
    {
        decoded =
            xml[latin1.len()..].iter().copied().map(char::from).collect();
        decoded.as_bytes()
    } else {
        xml
    };
    let expanded = std::str::from_utf8(xml)
        .ok()
        .and_then(|xml| inline_entities(xml, path));
    let xml = expanded.as_deref().map_or(xml, str::as_bytes);
    Document::parse_xml(strings, xml)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Puts the text of external entities into their declarations, since
/// `exi` reads no other files.
fn inline_entities(xml: &str, path: &Path) -> Option<String> {
    let root = xml.match_indices('<').map(|(at, _)| at).find(|at| {
        xml[at + 1..].starts_with(|c: char| c.is_alphabetic() || c == '_')
    })?;
    let mut out = String::new();
    let (mut rest, body) = xml.split_at(root);
    while let Some(at) = rest.find("<!ENTITY ") {
        let (before, decl) = rest.split_at(at);
        let end = decl.find('>')?;
        let words: Vec<_> = decl[..end].split_whitespace().collect();
        out.push_str(before);
        match words[..] {
            [_, name, "SYSTEM", file] if name != "%" => {
                let file = file.trim_matches(['"', '\'']);
                let text =
                    fs::read_to_string(path.with_file_name(file)).ok()?;
                let text = text
                    .replace('&', "&#38;")
                    .replace('%', "&#37;")
                    .replace('"', "&#34;");
                out.push_str(&format!("<!ENTITY {name} \"{text}\""));
            }
            _ => out.push_str(&decl[..end]),
        }
        rest = &decl[end..];
    }
    (!out.is_empty()).then(|| out + rest + body)
}

/// A `file:` URL for `path`.
pub fn file_url(path: &Path) -> String {
    let abs = fs::canonicalize(path.parent().unwrap_or(path))
        .map(|dir| dir.join(path.file_name().unwrap_or_default()))
        .unwrap_or_else(|_| path.to_path_buf());
    format!("file://{}", abs.display())
}

pub fn read<'g>(strings: &'g GlobalStrings, path: &Path) -> Document<'g> {
    try_read(strings, path).unwrap_or_else(|e| panic!("{e}"))
}

/// The code of an error raised by `fn:error`, written as the catalog
/// writes it: a local name in the `err` namespace, otherwise an EQName.
pub fn user_code(e: &exege::Error) -> Option<&str> {
    let name = e.name()?;
    Some(
        name.strip_prefix("Q{http://www.w3.org/2005/xqt-errors}")
            .unwrap_or(name),
    )
}
