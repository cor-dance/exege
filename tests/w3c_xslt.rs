// XSLT 4.0 catalog, https://github.com/qt4cg/xslt40-test
// git clone --depth 1 https://github.com/qt4cg/xslt40-test target/xslt40
// cargo test --release --test w3c_xslt -- --ignored --nocapture
// W3C_XSLT points to another checkout. W3C_SET and W3C_CASE select
// names, and W3C_JOBS sets the number of threads.
//
// | Verdict | Meaning |
// |---|---|
// | PASS | The assertion holds |
// | FAIL | It does not |
// | SKIP | exege lacks a feature the case needs, or this harness cannot run it |
// | N/A | The case is for another XSLT version, or for a processor without a feature exege has |
//
// The pass rate counts every case that is not N/A, so a skipped case
// counts against it. exege does not stream: a case that needs streaming
// runs without it, as XSLT 4.0 §2.11 allows.

#![cfg(feature = "xslt")]

use exege::xdm::{
    Atomic, DocSet, Item, Node, Sequence, TreeView, XdmNodeKind,
};
use exege::xpath::{DynamicContext, TextResolver, parse};
use exege::xslt::{
    CompileOptions, MessageListener, ModuleResolver, ResolvedModule,
    ResultDocument, Stylesheet, TransformOptions, XSL_NS,
};
use exege::{Error, ErrorCode};
use exi::OwnedName;
use exi::dom::{Document, NodeId, NodeKind};
use exi::strings::{GlobalConfig, GlobalStrings};
use std::cell::RefCell;
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Debug)]
enum Issue {
    Fail(String),
    Skip(String),
    Other(String),
}
use Issue::*;
type Check<T = ()> = Result<T, Issue>;

fn elements<'a>(
    d: &'a Document<'_>,
    p: NodeId,
) -> impl Iterator<Item = NodeId> + 'a {
    std::iter::successors(d.first_element_child(p), |&n| {
        d.next_element_sibling(n)
    })
}

/// Cases that call deeper than the default limit allows.
const DEEP: &[&str] = &[
    "call-template-1001",
    "call-template-ext-1001",
    "function-0701",
    "function-1031",
    "higher-order-functions-068",
];

fn child(d: &Document<'_>, p: NodeId, name: &str) -> Option<NodeId> {
    elements(d, p).find(|&n| d.node_name(n) == name)
}

fn required(d: &Document<'_>, n: NodeId, key: &str) -> Check<String> {
    d.attribute(n, key)
        .ok_or_else(|| Fail(format!("{} missing @{key}", d.node_name(n))))
}

fn flag(d: &Document<'_>, n: NodeId, key: &str) -> Option<bool> {
    d.attribute(n, key).map(|v| matches!(v.trim(), "yes" | "true" | "1"))
}

fn load(base: &Path, dir: &Path, file: &str) -> Check<Vec<u8>> {
    let path = dir
        .join(file)
        .canonicalize()
        .map_err(|e| Fail(format!("{file}: {e}")))?;
    if !path.starts_with(base) {
        return Err(Skip("outside catalog".into()));
    }
    fs::read(path).map_err(|e| Fail(format!("{file}: {e}")))
}

/// Text in UTF-8, UTF-16 or ISO 8859-1, by byte order mark, then
/// `encoding`, then the XML declaration.
fn decode(data: &[u8], encoding: Option<&str>) -> Option<String> {
    let wide = |data: &[u8], big: bool| {
        let units: Vec<u16> = data
            .chunks_exact(2)
            .map(|c| {
                let pair = [c[0], c[1]];
                if big {
                    u16::from_be_bytes(pair)
                } else {
                    u16::from_le_bytes(pair)
                }
            })
            .collect();
        String::from_utf16(&units).ok()
    };
    if let Some(rest) = data.strip_prefix(b"\xef\xbb\xbf") {
        return String::from_utf8(rest.to_vec()).ok();
    }
    if let Some(rest) = data.strip_prefix(b"\xff\xfe") {
        return wide(rest, false);
    }
    if let Some(rest) = data.strip_prefix(b"\xfe\xff") {
        return wide(rest, true);
    }
    if data.starts_with(b"<\0?\0") {
        return wide(data, false);
    }
    if data.starts_with(b"\0<\0?") {
        return wide(data, true);
    }
    let declared = data.starts_with(b"<?xml").then(|| {
        let end = data.windows(2).position(|w| w == b"?>").unwrap_or(0);
        String::from_utf8_lossy(&data[..end]).to_ascii_lowercase()
    });
    let name =
        encoding.map(str::to_ascii_lowercase).or(declared).unwrap_or_default();
    if name.contains("8859-1") || name.contains("latin1") {
        return Some(data.iter().copied().map(char::from).collect());
    }
    if name.contains("utf-16") {
        return wide(data, !name.contains("le"));
    }
    if let Some(e) = encoding {
        let e = e.to_ascii_lowercase();
        if !matches!(e.as_str(), "utf-8" | "utf8" | "us-ascii" | "ascii") {
            return None;
        }
    }
    String::from_utf8(data.to_vec()).ok()
}

/// Files of the suite by URI: the environment's resources, then the
/// file itself.
struct Texts {
    base: PathBuf,
    resources: Vec<(String, PathBuf, Option<String>)>,
    collections: Vec<(String, Vec<String>)>,
    /// Large XML files read, to be parsed once for the later cases.
    large: RefCell<Vec<String>>,
}

impl TextResolver for Texts {
    fn text(&self, uri: &str, enc: Option<&str>) -> exege::Result<String> {
        let missing = |msg: String| Error::new(ErrorCode::Fout1170, msg);
        let known = self.resources.iter().find(|(u, ..)| u == uri);
        let (path, enc) = match (known, uri.strip_prefix("file://")) {
            (Some((_, path, e)), _) => (path.clone(), enc.or(e.as_deref())),
            (None, Some(path)) => {
                let path = path.replace("%20", " ");
                let path = Path::new(&path)
                    .canonicalize()
                    .map_err(|_| missing(format!("no file {uri}")))?;
                if !path.starts_with(&self.base) {
                    return Err(missing(format!("outside catalog: {uri}")));
                }
                (path, enc)
            }
            _ => return Err(missing(format!("not a local file: {uri}"))),
        };
        let data =
            fs::read(path).map_err(|_| missing(format!("no file {uri}")))?;
        if data.len() > 100_000 && uri.ends_with(".xml") {
            self.large.borrow_mut().push(uri.into());
        }
        decode(&data, enc)
            .ok_or_else(|| Error::new(ErrorCode::Fout1190, "cannot decode"))
    }

    fn collection(&self, uri: Option<&str>) -> Option<Vec<String>> {
        let uri = uri.unwrap_or("");
        self.collections
            .iter()
            .find(|(u, _)| u == uri)
            .map(|(_, uris)| uris.clone())
    }
}

/// Every message, as XML text.
#[derive(Default)]
struct Messages(RefCell<Vec<String>>);

impl MessageListener for Messages {
    fn message(&self, xml: &str, _: bool) {
        self.0.borrow_mut().push(xml.into());
    }
}

/// Stylesheet modules and packages, by absolute URI.
struct Modules<'g>(Vec<(String, Rc<Document<'g>>)>);

impl<'g> ModuleResolver<'g> for Modules<'g> {
    fn resolve<'a>(
        &'a self,
        href: &str,
        base: Option<&str>,
    ) -> exege::Result<ResolvedModule<'a, 'g>> {
        let uri = join(base.unwrap_or(""), href);
        self.0
            .iter()
            .find(|(u, _)| *u == uri)
            .map(|(u, document)| ResolvedModule { uri: u, document })
            .ok_or_else(|| {
                Error::new(ErrorCode::Xtse0165, format!("no module {uri}"))
            })
    }

    fn packages<'a>(&'a self, name: &str) -> Vec<ResolvedModule<'a, 'g>> {
        self.0
            .iter()
            .filter(|(_, d)| {
                d.root().is_some_and(|r| {
                    d.name(r).is_some_and(|q| q.is(XSL_NS, "package"))
                        && d.attribute(r, "name").as_deref().map(str::trim)
                            == Some(name)
                })
            })
            .map(|(uri, document)| ResolvedModule { uri, document })
            .collect()
    }
}

/// Resolves a file reference against a `file:` URL.
fn join(base: &str, href: &str) -> String {
    if href.contains("://") || href.starts_with("urn:") {
        return href.to_string();
    }
    let dir = base.rsplit_once('/').map_or("", |(d, _)| d);
    let mut parts: Vec<&str> = dir.split('/').collect();
    if href.is_empty() {
        return base.to_string();
    }
    for seg in href.split('/') {
        match seg {
            "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

fn xml<'g>(pool: &'g GlobalStrings, data: &[u8]) -> Check<Document<'g>> {
    let text = decode(data, None)
        .ok_or_else(|| Skip("XML input: unknown encoding".into()))?;
    // The text is UTF-8 now, whatever its declaration says.
    let body = match text.strip_prefix("<?xml") {
        Some(rest) if rest.starts_with([' ', '\t', '\r', '\n']) => {
            rest.split_once("?>").map_or(text.as_str(), |(head, body)| {
                if head.contains("1.1") || head.contains("standalone") {
                    text.as_str()
                } else {
                    body
                }
            })
        }
        _ => &text,
    };
    Document::parse_xml(pool, body.as_bytes())
        .or_else(|e| match text.split_once("?>") {
            Some((h, rest)) if h.starts_with("<?xml") => {
                Document::parse_xml(pool, rest.as_bytes())
            }
            _ => Err(e),
        })
        .map_err(|e| Skip(format!("XML input: {e}")))
}

/// A `file:` URL for `path`.
fn file_url(path: &Path) -> String {
    let abs = fs::canonicalize(path.parent().unwrap_or(path))
        .map(|dir| dir.join(path.file_name().unwrap_or_default()))
        .unwrap_or_else(|_| path.to_path_buf());
    let abs = abs.canonicalize().unwrap_or(abs);
    format!("file://{}", abs.display())
}

struct Set<'a, 'g> {
    base: &'a Path,
    dir: &'a Path,
    doc: &'a Document<'g>,
    /// Sources by file and URL. Cases of a set share large ones.
    sources: RefCell<Vec<(String, String, Rc<Document<'g>>)>>,
}

/// Whether a case applies to exege.
fn dependency(name: &str, value: &str, yes: bool) -> Check {
    let text = format!(
        "dependency {name} {value}{}",
        if yes { "" } else { " false" }
    );
    let other = |applies: bool| {
        if applies { Ok(()) } else { Err(Other(text.clone())) }
    };
    match name {
        "spec" => other(
            value.split_whitespace().any(|s| {
                matches!(
                    s,
                    "XSLT10+" | "XSLT20+" | "XSLT30+" | "XSLT40+" | "XSLT40"
                )
            }) == yes,
        ),
        "feature" => match value {
            // Run without streaming, whatever the case asks for.
            "streaming" => Ok(()),
            "binary" if yes => Err(Skip(text)),
            "schema_aware" | "binary" => Ok(()),
            "HTML4" => other(!yes),
            _ => other(yes),
        },
        "on-multiple-match" => other(value == "recover"),
        "default_html_version" => other(value == "5"),
        "package_version_resolution" => {
            other(matches!(value, "highest_version"))
        }
        "ignore_doc_failure" => other(!yes),
        "available_documents" | "extension-function" => Err(Skip(text)),
        _ => other(yes),
    }
}

fn dependencies(doc: &Document<'_>, parent: NodeId) -> Check {
    let Some(deps) = child(doc, parent, "dependencies") else {
        return Ok(());
    };
    let mut result = Ok(());
    for n in elements(doc, deps) {
        let value = doc.attribute(n, "value").unwrap_or_default();
        let yes = flag(doc, n, "satisfied").unwrap_or(true);
        match dependency(doc.node_name(n), &value, yes) {
            Err(Other(msg)) => return Err(Other(msg)),
            Err(e) if result.is_ok() => result = Err(e),
            _ => {}
        }
    }
    result
}

fn qname(doc: &Document<'_>, n: NodeId) -> Check<OwnedName> {
    name_in(doc, n, &required(doc, n, "name")?)
}

fn name_in(doc: &Document<'_>, n: NodeId, name: &str) -> Check<OwnedName> {
    let name = name.trim();
    if let Some((ns, local)) =
        name.strip_prefix("Q{").and_then(|s| s.split_once('}'))
    {
        return Ok(OwnedName::new(ns, local));
    }
    if let Some((prefix, local)) = name.split_once(':') {
        let uri = doc
            .search_ns(n, Some(prefix))
            .or_else(|| (prefix == "xsl").then_some(XSL_NS))
            .ok_or_else(|| Skip(format!("unbound {prefix}")))?;
        return Ok(OwnedName::new(uri, local));
    }
    Ok(OwnedName::new("", name))
}

fn expression(
    expr: &str,
    doc: &Document<'_>,
    n: NodeId,
    mut ctx: DynamicContext<'_, '_>,
) -> Check<Sequence> {
    let mut here = Some(n);
    let mut scopes = Vec::new();
    while let Some(id) = here {
        scopes.push(id);
        here = doc.parent(id);
    }
    for id in scopes.into_iter().rev() {
        for (prefix, uri) in doc.namespaces(id) {
            if let Some(p) = prefix {
                ctx.bind_namespace(p, uri);
            }
        }
    }
    parse(expr)
        .and_then(|e| e.evaluate(&ctx))
        .map_err(|e| Fail(format!("catalog XPath {expr}: {e}")))
}

/// What a case produced.
struct Outcome<'d, 'g> {
    docs: DocSet<'d, 'g>,
    results: Result<Vec<ResultDocument>, Error>,
    messages: Vec<String>,
    /// The name `output/@result-var` binds.
    var: Option<OwnedName>,
    base: String,
    schema: Option<std::sync::Arc<exi::grammar::GrammarSet>>,
}

impl<'g> Set<'_, 'g> {
    fn bytes(&self, n: NodeId) -> Check<Vec<u8>> {
        if let Some(f) = self.doc.attribute(n, "file") {
            load(self.base, self.dir, &f)
        } else {
            Ok(self
                .doc
                .content(child(self.doc, n, "content").unwrap_or(n))
                .into_bytes())
        }
    }

    fn params(
        &self,
        n: NodeId,
        ctx: &DynamicContext<'_, 'g>,
    ) -> Check<Vec<(NodeId, Sequence)>> {
        elements(self.doc, n)
            .filter(|&p| self.doc.node_name(p) == "param")
            .map(|p| Ok((p, self.value(p, ctx)?)))
            .collect()
    }

    fn value(
        &self,
        p: NodeId,
        ctx: &DynamicContext<'_, 'g>,
    ) -> Check<Sequence> {
        match self.doc.attribute(p, "select") {
            Some(e) => expression(&e, self.doc, p, ctx.clone()),
            None => Ok(Sequence::from(Atomic::string(&self.doc.content(p)))),
        }
    }

    /// Adds the modules and packages `modules` refer to. The catalog
    /// often lists only the principal one.
    fn references(&self, modules: &mut Modules<'g>) {
        let pool = self.doc.strings();
        let mut index = 0;
        while index < modules.0.len() && modules.0.len() < 256 {
            let (base, m) = &modules.0[index];
            index += 1;
            let mut found = Vec::new();
            let mut pending = vec![m.document_node()];
            while let Some(el) = pending.pop() {
                pending.extend(elements(m, el));
                let is_xsl = m.name(el).is_some_and(|q| q.uri() == XSL_NS);
                let is_xs = m.name(el).is_some_and(|q| {
                    q.uri() == "http://www.w3.org/2001/XMLSchema"
                });
                if !is_xsl && !is_xs {
                    continue;
                }
                let xml_base = m.attribute(
                    el,
                    ("http://www.w3.org/XML/1998/namespace", "base"),
                );
                let base = match xml_base {
                    Some(b) => join(base, &b),
                    None => base.clone(),
                };
                if is_xsl {
                    if let Some(names) = m.attribute(el, "fixed-namespaces") {
                        for token in names.split_ascii_whitespace() {
                            if token.contains('/') && !token.contains('=') {
                                found.push(join(&base, token));
                            }
                        }
                    }
                    for key in [
                        "href",
                        "parameter-document",
                        "_href",
                        "schema-location",
                    ] {
                        if let Some(href) = m.attribute(el, key) {
                            found.push(join(&base, href.trim()));
                        }
                    }
                } else if let Some(loc) = m.attribute(el, "schemaLocation") {
                    found.push(join(&base, loc.trim()));
                }
            }
            for uri in found {
                if modules.0.iter().any(|(u, _)| *u == uri) {
                    continue;
                }
                let Some(path) = uri.strip_prefix("file://") else {
                    continue;
                };
                if let Ok(mut doc) = load(self.base, self.dir, path)
                    .and_then(|data| xml(pool, &data))
                {
                    doc.set_url(&uri);
                    modules.0.push((uri, Rc::new(doc)));
                }
            }
        }
    }

    fn run(&self, case: NodeId) -> Check {
        let d = self.doc;
        let pool = d.strings();
        let root = d.root().unwrap();
        // A case that does not apply is not a skipped one.
        match (dependencies(d, root), dependencies(d, case)) {
            (Err(Other(m)), _) | (_, Err(Other(m))) => return Err(Other(m)),
            (Err(e), _) | (_, Err(e)) => return Err(e),
            _ => {}
        }
        let test = child(d, case, "test")
            .ok_or_else(|| Fail("missing test".into()))?;
        let result = child(d, case, "result")
            .and_then(|r| d.first_element_child(r))
            .ok_or_else(|| Fail("missing result".into()))?;
        let mut env = child(d, case, "environment");
        if let Some(name) = env.and_then(|e| d.attribute(e, "ref")) {
            env = elements(d, root).find(|&id| {
                d.node_name(id) == "environment"
                    && d.attribute(id, "name").as_ref() == Some(&name)
            });
            if env.is_none() {
                return Err(Skip(format!("unknown environment {name}")));
            }
        }
        let setup: Vec<NodeId> = env
            .into_iter()
            .chain([test])
            .flat_map(|p| elements(d, p))
            .collect();
        let here = file_url(&self.dir.join("x"));
        let mut texts = Texts {
            base: self.base.to_path_buf(),
            resources: Vec::new(),
            collections: Vec::new(),
            large: RefCell::default(),
        };
        // Documents first: selections and parameters refer to them.
        let mut schemas: Vec<(String, Vec<u8>)> = Vec::new();
        for &n in &setup {
            if d.node_name(n) == "schema" {
                let file = d.attribute(n, "file");
                let uri = d
                    .attribute(n, "uri")
                    .or_else(|| file.clone())
                    .map(|u| join(&here, &u))
                    .unwrap_or_else(|| {
                        format!("__env_schema_{}.xsd", schemas.len())
                    });
                let bytes = match file {
                    Some(ref f) => load(self.base, self.dir, f)?,
                    None => self.bytes(n)?,
                };
                schemas.push((uri, bytes));
            }
        }
        let mut inputs: Vec<(NodeId, bool, Rc<Document<'g>>)> = Vec::new();
        let read = |n: NodeId| -> Check<Rc<Document<'g>>> {
            let file = d.attribute(n, "file");
            let url = d
                .attribute(n, "uri")
                .or_else(|| file.clone())
                .map(|u| join(&here, &u))
                .unwrap_or_default();
            if let Some(file) = &file {
                let known = self.sources.borrow();
                let found =
                    known.iter().find(|(f, u, _)| f == file && *u == url);
                if let Some((_, _, doc)) = found {
                    return Ok(doc.clone());
                }
            }
            let mut input = xml(pool, &self.bytes(n)?)?;
            if !url.is_empty() {
                input.set_url(&url);
            }
            let input = Rc::new(input);
            if let Some(file) = file {
                self.sources.borrow_mut().push((file, url, input.clone()));
            }
            Ok(input)
        };
        for &n in &setup {
            match d.node_name(n) {
                "source" => {
                    let role = d.attribute(n, "role").unwrap_or_default();
                    if role == "." || role.is_empty() {
                        inputs.push((n, role == ".", read(n)?));
                    } else {
                        return Err(Skip(format!("source role {role}")));
                    }
                }
                "resource" => {
                    let file = required(d, n, "file")?;
                    let uri = d.attribute(n, "uri").unwrap_or(file.clone());
                    texts.resources.push((
                        join(&here, &uri),
                        self.dir.join(&file),
                        d.attribute(n, "encoding"),
                    ));
                }
                "collection" => {
                    let uri = d.attribute(n, "uri").unwrap_or_default();
                    let uri =
                        if uri.is_empty() { uri } else { join(&here, &uri) };
                    let mut uris = Vec::new();
                    for s in elements(d, n) {
                        let input = read(s)?;
                        uris.push(input.url().unwrap_or_default().into());
                        if d.node_name(s) == "source" {
                            inputs.push((s, false, input));
                        }
                    }
                    texts.collections.push((uri, uris));
                }
                _ => {}
            }
        }
        let mut docs = DocSet::new().with_strings(pool);
        let mut source = None;
        let env_grammars = if inputs.iter().any(|(n, _, _)| {
            matches!(
                d.attribute(*n, "validation").as_deref(),
                Some("strict" | "lax")
            )
        }) {
            if schemas.is_empty() {
                exi::grammar::GrammarSet::builtin_types().ok()
            } else {
                const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
                const BUILTIN_XML_XSD: &[u8] = br#"<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema" targetNamespace="http://www.w3.org/XML/1998/namespace">
  <xs:attribute name="lang" type="xs:string"/>
  <xs:attribute name="space" type="xs:NCName"/>
  <xs:attribute name="base" type="xs:anyURI"/>
  <xs:attribute name="id" type="xs:ID"/>
</xs:schema>"#;
                let mut c = exi::xsd::XsdCompiler::new();
                let mut has_xml = false;
                for (u, b) in &schemas {
                    // Schemas that only import it do not define it.
                    let own = format!("targetNamespace=\"{XML_NS}\"");
                    if b.windows(own.len()).any(|w| w == own.as_bytes()) {
                        has_xml = true;
                    }
                    c = c.document(u, b);
                }
                let mut roots: Vec<&str> =
                    schemas.iter().map(|(u, _)| u.as_str()).collect();
                if !has_xml {
                    c = c.document("__builtin_xml.xsd", BUILTIN_XML_XSD);
                    roots.push("__builtin_xml.xsd");
                }
                c.compile_documents(roots)
                    .ok()
                    .or_else(|| exi::grammar::GrammarSet::builtin_types().ok())
            }
        } else {
            None
        }
        .map(std::sync::Arc::new);
        for (n, principal, input) in &inputs {
            let id = docs.add(input);
            if let Some(mode) = match d.attribute(*n, "validation").as_deref()
            {
                Some("strict") => Some(exi::validate::ValidationMode::Strict),
                Some("lax") => Some(exi::validate::ValidationMode::Lax),
                _ => None,
            } {
                let set = env_grammars.as_ref().ok_or_else(|| {
                    Fail("source validation without compiled schema".into())
                })?;
                let g = set
                    .attach(pool)
                    .map_err(|e| Fail(format!("attach schema: {e}")))?;
                let res = input
                    .validate(&g, mode)
                    .map_err(|e| Fail(format!("source validation: {e}")))?;
                docs.set_validation(id, res, set.clone());
            }
            if *principal && source.is_none() {
                source = Some((*n, Node::dom(id, input.document_node())));
            }
        }
        let shared: Vec<_> = {
            let known = self.sources.borrow();
            let large = known.iter().filter(|(f, u, _)| f == u);
            large.map(|(.., doc)| doc.clone()).collect()
        };
        for doc in &shared {
            docs.add(doc);
        }
        let texts = Rc::new(texts);
        let messages = Rc::new(Messages::default());
        let mut ctx = DynamicContext::new(docs.clone())
            .with_text_resolver(texts.clone());
        if let Some((_, node)) = &source {
            ctx = ctx.with_context_item(Item::Node(node.clone()));
        }
        let mut focus = source.as_ref().map(|(_, n)| n.clone());
        if let Some((n, _)) = &source {
            if let Some(e) = d.attribute(*n, "select") {
                let found = expression(&e, d, *n, ctx.clone())?;
                focus = found.first().and_then(Item::as_node).cloned();
                if let Some(item) = found.first() {
                    ctx = ctx.with_context_item(item.clone());
                }
            }
        }

        let mut modules = Modules(Vec::new());
        let mut principal = None;
        let mut initial = false;
        let mut tree = None;
        let mut var = None;
        let mut base_output = file_url(&self.dir.join("result.xml"));
        let mut opts = TransformOptions::new()
            .with_assertions(true)
            .with_max_output_nodes(400_000)
            .with_max_sequence_len(400_000)
            .with_message_listener(messages.clone())
            .with_text_resolver(texts.clone());
        let name = d.attribute(case, "name");
        if name.is_some_and(|n| DEEP.contains(&&*n)) {
            opts = opts.with_max_depth(700);
        }
        let mut compile_params = Vec::new();
        for &n in &setup {
            let role = d.attribute(n, "role").unwrap_or_default();
            let name = d.node_name(n);
            match name {
                "source" | "resource" | "collection" => {}
                "stylesheet" | "package" => {
                    let uri = match d.attribute(n, "file") {
                        Some(f) => file_url(&self.dir.join(f)),
                        None => here.clone(),
                    };
                    let mut doc = xml(pool, &self.bytes(n)?)?;
                    doc.set_url(&uri);
                    // An environment's stylesheet gives way to the
                    // case's own.
                    let main = if name == "package" {
                        role == "principal"
                    } else {
                        role != "secondary"
                    };
                    if main {
                        principal = Some(uri.clone());
                    }
                    if !modules.0.iter().any(|(u, _)| *u == uri) {
                        modules.0.push((uri, Rc::new(doc)));
                    }
                }
                "initial-template" => {
                    initial = true;
                    opts = opts.with_initial_template(
                        if d.attribute(n, "name").is_none() {
                            OwnedName::new(XSL_NS, "initial-template")
                        } else {
                            qname(d, n)?
                        },
                    );
                    for (p, value) in self.params(n, &ctx)? {
                        opts = opts.with_template_param(
                            qname(d, p)?,
                            value,
                            flag(d, p, "tunnel") == Some(true),
                        );
                    }
                }
                "initial-mode" => {
                    initial = true;
                    match d.attribute(n, "name").as_deref() {
                        None | Some("#default") => {}
                        Some("#unnamed") => opts = opts.with_unnamed_mode(),
                        Some(_) => opts = opts.with_mode(qname(d, n)?),
                    }
                    if let Some(e) = d.attribute(n, "select") {
                        opts = opts.with_initial_selection(expression(
                            &e,
                            d,
                            n,
                            ctx.clone(),
                        )?);
                    }
                    for (p, value) in self.params(n, &ctx)? {
                        opts = opts.with_template_param(
                            qname(d, p)?,
                            value,
                            flag(d, p, "tunnel") == Some(true),
                        );
                    }
                }
                "initial-function" => {
                    initial = true;
                    let args = self.params(n, &ctx)?;
                    opts = opts.with_initial_function(
                        qname(d, n)?,
                        args.into_iter().map(|(_, v)| v).collect(),
                    );
                    tree = Some(false);
                }
                "param" => {
                    let value = self.value(n, &ctx)?;
                    if flag(d, n, "static") == Some(true) {
                        compile_params.push((qname(d, n)?, value));
                    } else {
                        opts = opts.with_param(qname(d, n)?, value);
                    }
                }
                "output" => {
                    if let Some(t) = flag(d, n, "tree") {
                        tree = Some(t);
                    }
                    if let Some(v) = d.attribute(n, "result-var") {
                        var = Some(name_in(d, n, &v)?);
                    }
                    if let Some(file) = d.attribute(n, "file") {
                        base_output = if file == "#absent" {
                            String::new()
                        } else {
                            join(&here, &file)
                        };
                    }
                }
                "schema" => {}
                _ => return Err(Skip(format!("setup {name}"))),
            }
        }
        let mut embedded = None;
        if principal.is_none() {
            // The source names its stylesheet in a processing
            // instruction.
            let href = inputs.iter().find_map(|(_, _, doc)| {
                doc.children(doc.document_node())
                    .filter(|&n| doc.node_name(n) == "xml-stylesheet")
                    .find_map(|n| {
                        let data = doc.content(n);
                        let (_, rest) = data.split_once("href=")?;
                        let quote = rest.chars().next()?;
                        let href = rest[1..].split(quote).next()?;
                        Some((doc, href.to_owned()))
                    })
            });
            let (source, href) =
                href.ok_or_else(|| Skip("no principal stylesheet".into()))?;
            let (file, fragment) = href
                .split_once('#')
                .map_or((href.as_str(), None), |(f, id)| (f, Some(id)));
            let uri = join(source.url().unwrap_or_default(), file);
            let doc = if file.is_empty() {
                source.clone()
            } else {
                let mut doc = xml(
                    pool,
                    &load(
                        self.base,
                        self.dir,
                        uri.strip_prefix("file://").unwrap_or(&uri),
                    )?,
                )?;
                doc.set_url(&uri);
                Rc::new(doc)
            };
            if let Some(id) = fragment {
                let xml_id = ("http://www.w3.org/XML/1998/namespace", "id");
                embedded = Some(
                    TreeView::new(&doc)
                        .descendants(doc.document_node())
                        .into_iter()
                        .find(|&n| {
                            doc.attribute(n, xml_id).as_deref() == Some(id)
                                || doc.attribute(n, "id").as_deref()
                                    == Some(id)
                        })
                        .ok_or_else(|| Fail(format!("no stylesheet #{id}")))?,
                );
            }
            modules.0.push((uri.clone(), doc));
            principal = Some(uri);
        }
        let principal = principal.unwrap();
        self.references(&mut modules);
        let style =
            &modules.0.iter().find(|(u, _)| *u == principal).unwrap().1;
        if !base_output.is_empty() {
            opts = opts.with_base_output_uri(&base_output);
        }
        let mut compile = CompileOptions::new()
            .with_base_uri(&principal)
            .with_resolver(&modules);
        if let Some(root) = embedded {
            compile = compile.with_stylesheet_root(root);
        }
        for (uri, bytes) in &schemas {
            compile = compile.with_schema(uri.as_str(), bytes.clone());
        }
        for (name, value) in compile_params {
            compile = compile.with_static_param(name.clone(), value.clone());
        }
        let mut sheet_schema = None;
        let results =
            Stylesheet::compile_with(style, &compile).and_then(|sheet| {
                sheet_schema = sheet.schema().cloned();
                let start = OwnedName::new(XSL_NS, "initial-template");
                if !initial && sheet.has_template(&start) {
                    opts = opts.with_initial_template(start);
                }
                sheet.execute_as(&docs, focus.as_ref(), &opts, tree)
            });
        for uri in texts.large.take() {
            let mut known = self.sources.borrow_mut();
            if !known.iter().any(|(_, u, _)| *u == uri) {
                let path = uri.trim_start_matches("file://");
                if let Ok(mut doc) = load(self.base, self.dir, path)
                    .and_then(|data| xml(pool, &data))
                {
                    doc.set_url(&uri);
                    known.push((uri.clone(), uri, Rc::new(doc)));
                }
            }
        }
        let outcome = Outcome {
            docs,
            results,
            messages: messages.0.take(),
            var,
            base: base_output,
            schema: sheet_schema.or(env_grammars),
        };
        self.check(result, &outcome, None)
    }

    fn check(
        &self,
        n: NodeId,
        out: &Outcome<'_, 'g>,
        secondary: Option<&ResultDocument>,
    ) -> Check {
        let d = self.doc;
        let name = d.node_name(n);
        match name {
            "all-of" | "any-of" => {
                let any = name == "any-of";
                let mut skip = None;
                let mut fail = None;
                for a in elements(d, n) {
                    match self.check(a, out, secondary) {
                        Ok(()) if any => return Ok(()),
                        Ok(()) => (),
                        Err(Fail(msg)) if !any => return Err(Fail(msg)),
                        Err(Fail(msg)) => fail = Some(msg),
                        Err(Skip(msg) | Other(msg)) => skip = Some(msg),
                    }
                }
                return if let Some(s) = skip {
                    Err(Skip(s))
                } else if any {
                    Err(Fail(fail.unwrap_or_else(|| "no alternatives".into())))
                } else {
                    Ok(())
                };
            }
            "not" => {
                let inner = d
                    .first_element_child(n)
                    .ok_or_else(|| Skip("empty not".into()))?;
                return match self.check(inner, out, secondary) {
                    Ok(()) => Err(Fail("not: the assertion holds".into())),
                    Err(Fail(_)) if out.results.is_ok() => Ok(()),
                    Err(e) => Err(e),
                };
            }
            "error" | "assert-serialization-error" | "serialization-error" => {
                let code = required(d, n, "code")?;
                let code = name_in(d, n, &code)
                    .ok()
                    .filter(|q| !q.as_name().uri().is_empty())
                    .map(|q| {
                        let q = q.as_name();
                        format!("Q{{{}}}{}", q.uri(), q.local_name())
                    })
                    .unwrap_or(code);
                let code = code
                    .strip_prefix("Q{http://www.w3.org/2005/xqt-errors}")
                    .unwrap_or(&code)
                    .to_string();
                let serialized;
                let error = match &out.results {
                    Err(e) => Some(e),
                    Ok(list) => {
                        serialized = list
                            .iter()
                            .find_map(|r| r.serialize(&out.docs).err());
                        serialized.as_ref()
                    }
                };
                return match error {
                    Some(e)
                        if code == e.code().as_str()
                            || user_code(e) == Some(code.as_str())
                            || code == "*"
                                && !matches!(
                                    e.code(),
                                    ErrorCode::LimitExceeded | ErrorCode::Exi
                                ) =>
                    {
                        Ok(())
                    }
                    Some(e) => Err(Fail(format!("expected {code}, got {e}"))),
                    None => Err(Fail(format!("expected {code}, succeeded"))),
                };
            }
            "assert-message" => {
                let inner = d.first_element_child(n);
                let mut last = Fail("no message".into());
                for text in &out.messages {
                    let Some(inner) = inner else { return Ok(()) };
                    let mut ctx = DynamicContext::new(out.docs.clone());
                    if let Some(schema) = &out.schema {
                        let sc = ctx
                            .static_context()
                            .clone()
                            .with_schema(schema.clone());
                        ctx = ctx.with_static(sc);
                    }
                    ctx.bind_var(
                        OwnedName::new("", "message"),
                        Sequence::from(Atomic::string(text)),
                    );
                    let value =
                        expression("parse-xml-fragment($message)", d, n, ctx)
                            .unwrap_or_else(|_| {
                                Sequence::from(Atomic::string(text))
                            });
                    let mut output = exege::xslt::OutputProperties::default();
                    if let Ok([first, ..]) = out.results.as_deref() {
                        output = first.output.clone();
                    }
                    let message = ResultDocument { uri: None, value, output };
                    let found = Outcome {
                        docs: out.docs.clone(),
                        results: Ok(vec![message]),
                        messages: Vec::new(),
                        var: None,
                        base: out.base.clone(),
                        schema: out.schema.clone(),
                    };
                    match self.check(inner, &found, None) {
                        Ok(()) => return Ok(()),
                        Err(e) => last = e,
                    }
                }
                return Err(last);
            }
            "assert-warning" => return Err(Skip("assert-warning".into())),
            _ => {}
        }
        let results = out.results.as_ref().map_err(|e| Fail(e.to_string()))?;
        if name == "assert-result-document" {
            let uri = required(d, n, "uri")?;
            let absolute = join(&out.base, &uri);
            let found = results
                .iter()
                .find(|r| {
                    r.uri.as_deref().is_some_and(|u| u == absolute || u == uri)
                })
                .ok_or_else(|| Fail(format!("missing result {uri}")))?;
            for a in elements(d, n) {
                self.check(a, out, Some(found))?;
            }
            return Ok(());
        }
        let result = secondary.unwrap_or(&results[0]);
        let mut ctx = DynamicContext::new(out.docs.clone());
        if let Some(schema) = &out.schema {
            let sc = ctx.static_context().clone().with_schema(schema.clone());
            ctx = ctx.with_static(sc);
        }
        if let (Some(item), 1) = (result.value.first(), result.value.len()) {
            ctx = ctx.with_context_item(item.clone());
        }
        ctx.bind_var(OwnedName::new("", "result"), result.value.clone());
        if let Some(var) = &out.var {
            ctx.bind_var(var.clone(), result.value.clone());
        }
        let text = d.content(n);
        let test = |expr: &str| -> Check<bool> {
            expression(expr, d, n, ctx.clone())?
                .effective_boolean_value()
                .map_err(|e| Fail(e.to_string()))
        };
        let serialize =
            || result.serialize(&out.docs).map_err(|e| Fail(e.to_string()));
        let mut got = None;
        let ok = match name {
            "assert" => test(&text)?,
            "assert-type" => test(&format!("$result instance of {text}"))?,
            "assert-eq" => test(&format!("$result eq ({text})"))?,
            "assert-deep-eq" => {
                test(&format!("deep-equal($result, ({text}))"))?
            }
            "assert-count" => test(&format!("count($result) = ({text})"))?,
            "assert-empty" => result.value.is_empty(),
            "assert-true" => test("$result")?,
            "assert-false" => test("not($result)")?,
            "assert-string-value" => {
                let norm = |s: String| {
                    if flag(d, n, "normalize-space") == Some(false) {
                        s
                    } else {
                        s.split([' ', '\t', '\r', '\n'])
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join(" ")
                    }
                };
                let value = expression(
                    "string-join($result!string(), ' ')",
                    d,
                    n,
                    ctx.clone(),
                )?;
                let value = value
                    .first()
                    .and_then(Item::as_atomic)
                    .map(Atomic::to_xpath_string)
                    .unwrap_or_default();
                norm(text.clone()) == norm(value)
            }
            "serialization-matches" => {
                let actual = serialize()?;
                let mut ctx = ctx.clone();
                ctx.bind_var(
                    OwnedName::new("", "s"),
                    Sequence::from(Atomic::string(&actual)),
                );
                ctx.bind_var(
                    OwnedName::new("", "re"),
                    Sequence::from(Atomic::string(&text)),
                );
                ctx.bind_var(
                    OwnedName::new("", "flags"),
                    Sequence::from(Atomic::string(
                        &d.attribute(n, "flags").unwrap_or_default(),
                    )),
                );
                got = Some(actual);
                expression("matches($s, $re, $flags)", d, n, ctx)?
                    .effective_boolean_value()
                    .map_err(|e| Fail(e.to_string()))?
            }
            "assert-serialization" => {
                let expected = decode(
                    &self.bytes(n)?,
                    d.attribute(n, "encoding").as_deref(),
                )
                .ok_or_else(|| Skip("expected encoding".into()))?;
                let actual = serialize()?;
                let lines =
                    |s: &str| s.replace("\r\n", "\n").trim().to_string();
                let method = d.attribute(n, "method");
                got = first_difference(self, &expected, &actual);
                let markup = !matches!(
                    method.as_deref(),
                    Some("text" | "json" | "adaptive")
                );
                let same = lines(&expected) == lines(&actual)
                    || markup && self.same_xml(&expected, &actual);
                got = got.or(Some(actual));
                same
            }
            "assert-xml" => {
                let expected = self.bytes(n)?;
                let expected = decode(&expected, None)
                    .ok_or_else(|| Skip("expected encoding".into()))?;
                match result.value.first() {
                    Some(Item::Node(Node::Dom { doc, id }))
                        if result.value.len() == 1 =>
                    {
                        let view = out.docs.get(*doc).unwrap();
                        let (parsed, wrapped) = self.parse(&expected)?;
                        let parent = if wrapped {
                            parsed.root().unwrap()
                        } else {
                            parsed.document_node()
                        };
                        let expected =
                            events(&TreeView::new(&parsed), parent, !wrapped);
                        let list =
                            if view.kind(*id) == Some(XdmNodeKind::Document) {
                                events(&view, *id, !wrapped)
                            } else {
                                let mut list = Vec::new();
                                node_events(&view, *id, &mut list);
                                list
                            };
                        got = difference(&expected, &list);
                        expected == list
                    }
                    _ => {
                        let actual = serialize()?;
                        let same = self.same_xml(&expected, &actual);
                        got = Some(actual);
                        same
                    }
                }
            }
            _ => return Err(Skip(format!("assertion {name}"))),
        };
        if ok {
            Ok(())
        } else {
            let got = got
                .or_else(|| result.serialize(&out.docs).ok())
                .unwrap_or_default();
            Err(Fail(format!(
                "{name} {:?}, got {:?}",
                text.chars().take(160).collect::<String>(),
                got.chars().take(200).collect::<String>()
            )))
        }
    }

    /// Parses `text`, inside a wrapper element if it is a fragment.
    fn parse(&self, text: &str) -> Check<(Document<'g>, bool)> {
        let pool = self.doc.strings();
        if let Ok(doc) = xml(pool, text.as_bytes()) {
            return Ok((doc, false));
        }
        let body = match text.split_once("?>") {
            Some((h, rest)) if h.starts_with("<?xml ") => rest,
            _ => text,
        };
        xml(pool, format!("<wrapper>{body}</wrapper>").as_bytes())
            .map(|doc| (doc, true))
    }

    fn same_xml(&self, a: &str, b: &str) -> bool {
        let (Ok((a, wa)), Ok((b, wb))) = (self.parse(a), self.parse(b)) else {
            return false;
        };
        let list = |doc: &Document<'_>, wrapped: bool| {
            let root = if wrapped {
                doc.root().unwrap()
            } else {
                doc.document_node()
            };
            events(&TreeView::new(doc), root, !wrapped)
        };
        list(&a, wa) == list(&b, wb)
    }
}

// Compare expanded names and coalesced text, independent of attribute
// order.
#[derive(PartialEq, Debug)]
enum Event {
    Start(String, String),
    Attribute(String, String, String),
    End,
    Value(NodeKind, String, String),
}

fn events(
    view: &TreeView<'_, '_>,
    root: NodeId,
    xml_document: bool,
) -> Vec<Event> {
    let mut out = Vec::new();
    visit(view, root, &mut out, xml_document);
    out
}

/// The events of one node and its content.
fn node_events(v: &TreeView<'_, '_>, n: NodeId, out: &mut Vec<Event>) {
    let doc = v.document();
    let name = |n| {
        doc.name(n)
            .map(|q| (q.uri().to_string(), q.local_name().to_string()))
            .unwrap_or_default()
    };
    if v.kind(n) != Some(XdmNodeKind::Element) {
        out.push(Event::Value(doc.kind(n), name(n).1, v.string_value(n)));
        return;
    }
    let (uri, local) = name(n);
    out.push(Event::Start(uri, local));
    let mut attrs = v.attributes(n);
    attrs.sort_by_key(|&a| name(a));
    for a in attrs {
        let (uri, local) = name(a);
        out.push(Event::Attribute(uri, local, v.string_value(a)));
    }
    visit(v, n, out, false);
    out.push(Event::End);
}

fn visit(
    v: &TreeView<'_, '_>,
    id: NodeId,
    out: &mut Vec<Event>,
    exterior: bool,
) {
    let doc = v.document();
    for n in v.children(id) {
        // Parsing a well-formed XML document discards whitespace
        // outside the root. Preserve it for fragment comparisons.
        if exterior
            && doc.kind(n) == NodeKind::Text
            && v.string_value(n)
                .trim_matches([' ', '\t', '\r', '\n'])
                .is_empty()
        {
            continue;
        }
        node_events(v, n, out);
    }
}

#[test]
fn transform_catalog_case() {
    let pool = GlobalStrings::new(GlobalConfig::new()).unwrap();
    let path = std::env::temp_dir()
        .join(format!("exege-xslt-{}", std::process::id()));
    fs::create_dir(&path).unwrap();
    fs::write(path.join("data.xml"), "<data>abc</data>").unwrap();
    fs::write(path.join("main.xsl"), br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
        <xsl:include href="included.xsl"/>
        <xsl:param name="n"/>
    </xsl:stylesheet>"#).unwrap();
    fs::write(path.join("included.xsl"), br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
        <xsl:template name="go"><xsl:text> </xsl:text><out><xsl:value-of select="document('data.xml')/data, $n"/></out></xsl:template>
    </xsl:stylesheet>"#).unwrap();
    let d = xml(&pool, br#"<test-set><test-case>
        <environment><source file="data.xml" uri="data.xml"/></environment>
        <test><stylesheet file="main.xsl"/><initial-template name="go"/><param name="n" select="1+2"/></test>
        <result><all-of>
          <assert-xml><![CDATA[<out>abc 3</out>]]></assert-xml>
          <assert>count(/node()) = 2 and /text() = ' '</assert>
        </all-of></result>
    </test-case></test-set>"#).unwrap();
    let set =
        Set { base: &path, dir: &path, doc: &d, sources: RefCell::default() };
    let result = set.run(child(&d, d.root().unwrap(), "test-case").unwrap());
    fs::remove_dir_all(&path).unwrap();
    result.unwrap();
}

#[test]
fn inline_catalog() {
    let pool = GlobalStrings::new(GlobalConfig::new()).unwrap();
    let d = xml(&pool, br#"<test-set><result>
      <all-of><assert>/r</assert><assert-xml><![CDATA[<r b="2" a="1">x</r>]]></assert-xml></all-of>
      <assert-xml><![CDATA[<r/>]]></assert-xml>
      <not><assert-xml><![CDATA[<r/>]]></assert-xml></not>
      <assert-message><assert>. = 'late'</assert></assert-message>
      <assert-json/>
    </result></test-set>"#).unwrap();
    let path = Path::new(".");
    let set =
        Set { base: path, dir: path, doc: &d, sources: RefCell::default() };
    let result = xml(&pool, br#"<r a="1" b="2">x</r>"#).unwrap();
    let mut docs = DocSet::new();
    let id = docs.add(&result);
    let outcome = Outcome {
        docs,
        results: Ok(vec![ResultDocument {
            uri: None,
            value: Sequence::from(Node::dom(id, result.document_node())),
            output: Default::default(),
        }]),
        messages: vec!["early".into(), "late".into()],
        var: None,
        base: String::new(),
        schema: None,
    };
    let mut cases =
        elements(&d, d.first_element_child(d.root().unwrap()).unwrap())
            .map(|n| set.check(n, &outcome, None));
    cases.next().unwrap().unwrap();
    assert!(matches!(cases.next(), Some(Err(Fail(_)))));
    cases.next().unwrap().unwrap();
    cases.next().unwrap().unwrap();
    assert!(matches!(cases.next(), Some(Err(Skip(_)))));
}

#[test]
#[ignore = "requires the QT4CG XSLT 4.0 checkout"]
fn w3c_catalog() {
    let dir =
        std::env::var("W3C_XSLT").unwrap_or_else(|_| "target/xslt40".into());
    let base = Path::new(&dir).canonicalize().unwrap();
    let filter = std::env::var("W3C_SET").ok();
    let jobs = std::env::var("W3C_JOBS")
        .ok()
        .and_then(|j| j.parse().ok())
        .unwrap_or(10usize);
    let sets: Vec<(String, String)> = {
        let pool = GlobalStrings::new(GlobalConfig::new()).unwrap();
        let catalog =
            xml(&pool, &fs::read(base.join("catalog.xml")).unwrap()).unwrap();
        elements(&catalog, catalog.root().unwrap())
            .filter(|&id| catalog.node_name(id) == "test-set")
            .map(|id| {
                (
                    required(&catalog, id, "name").unwrap(),
                    required(&catalog, id, "file").unwrap(),
                )
            })
            .filter(|(name, _)| {
                filter.as_ref().is_none_or(|f| f.split(',').any(|f| f == name))
            })
            .collect()
    };
    // The sets with the longest cases go first, so that no thread is
    // left with one at the end.
    let heavy = ["catalog", "call-template", "json-to-xml", "array"];
    let mut order: Vec<usize> = (0..sets.len()).collect();
    order.sort_by_key(|&i| !heavy.contains(&sets[i].0.as_str()));
    let next = AtomicUsize::new(0);
    let done = Mutex::new(vec![None; sets.len()]);
    // A panic is reported as the case's failure.
    std::panic::set_hook(Box::new(|_| {}));
    std::thread::scope(|scope| {
        for _ in 0..jobs.clamp(1, sets.len().max(1)) {
            std::thread::Builder::new()
                .stack_size(256 * 1024 * 1024)
                .spawn_scoped(scope, || {
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(&i) = order.get(i) else { break };
                        let (name, file) = &sets[i];
                        let result = run_set(&base, name, file);
                        done.lock().unwrap()[i] = Some(result);
                    }
                })
                .unwrap();
        }
    });
    let _ = std::panic::take_hook();
    let mut total = [0; 4];
    for result in done.into_inner().unwrap() {
        let (report, counts) = result.expect("a set did not finish");
        eprint!("{report}");
        for (t, c) in total.iter_mut().zip(counts) {
            *t += c;
        }
    }
    let [passed, failed, skipped, other] = total;
    let applicable = passed + failed + skipped;
    eprintln!(
        "TOTAL {passed} passed, {failed} failed, {skipped} unsupported, \
         {other} not applicable: {:.2}% of {applicable}",
        100.0 * passed as f64 / applicable.max(1) as f64
    );
    assert!(total.iter().sum::<usize>() > 0, "no matching cases");
    assert_eq!(failed, 0);
}

fn run_set(base: &Path, name: &str, file: &str) -> (String, [usize; 4]) {
    use std::fmt::Write;
    let only = std::env::var("W3C_CASE").ok();
    let verbose = std::env::var_os("W3C_PASS").is_some();
    let pool = GlobalStrings::new(GlobalConfig::new()).unwrap();
    let doc = xml(&pool, &load(base, base, file).unwrap())
        .unwrap_or_else(|e| panic!("{file}: {e:?}"));
    let path = base.join(file);
    let set = Set {
        base,
        dir: path.parent().unwrap(),
        doc: &doc,
        sources: RefCell::default(),
    };
    let mut counts = [0; 4];
    let mut report = String::new();
    for case in elements(&doc, doc.root().unwrap())
        .filter(|&id| doc.node_name(id) == "test-case")
    {
        let label = required(&doc, case, "name").unwrap();
        if only.as_ref().is_some_and(|f| f != &label) {
            continue;
        }
        // A stack overflow ends the process; this names the case.
        if std::env::var_os("W3C_TRACE").is_some() {
            eprintln!("RUN {name}/{label}");
        }
        let start = std::time::Instant::now();
        let verdict = catch_unwind(AssertUnwindSafe(|| set.run(case)))
            .unwrap_or_else(|e| {
                let text = e
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| e.downcast_ref::<&str>().copied());
                Err(Fail(format!("panic: {}", text.unwrap_or_default())))
            });
        let ms = start.elapsed().as_millis();
        if ms > 1000 {
            eprintln!("SLOW {name}/{label}: {ms} ms");
        }
        let (i, word, msg) = match verdict {
            Ok(()) => (0, "PASS", String::new()),
            Err(Fail(msg)) => (1, "FAIL", msg),
            Err(Skip(msg)) => (2, "SKIP", msg),
            Err(Other(msg)) => (3, "N/A", msg),
        };
        counts[i] += 1;
        if i > 0 || verbose {
            let msg = msg.replace('\n', "\\n");
            writeln!(report, "{word} {name}/{label}: {msg}").unwrap();
        }
    }
    writeln!(
        report,
        "SET {name} {} passed, {} failed, {} unsupported, {} not applicable",
        counts[0], counts[1], counts[2], counts[3]
    )
    .unwrap();
    (report, counts)
}

/// Where two lists of events part.
fn difference(expected: &[Event], actual: &[Event]) -> Option<String> {
    let i = (0..expected.len().max(actual.len()))
        .find(|&i| expected.get(i) != actual.get(i))?;
    Some(format!(
        "at event {i}: expected {:?}, got {:?}",
        expected.get(i),
        actual.get(i)
    ))
}

fn first_difference(set: &Set, a: &str, b: &str) -> Option<String> {
    let (a, wa) = set.parse(a).ok()?;
    let (b, wb) = set.parse(b).ok()?;
    let list = |doc: &Document<'_>, wrapped: bool| {
        let root = if wrapped { doc.root()? } else { doc.document_node() };
        Some(events(&TreeView::new(doc), root, !wrapped))
    };
    difference(&list(&a, wa)?, &list(&b, wb)?)
}

/// The code of an error raised by `fn:error`, written as the catalog
/// writes it: a local name in the `err` namespace, otherwise an EQName.
fn user_code(e: &Error) -> Option<&str> {
    let name = e.name()?;
    Some(
        name.strip_prefix("Q{http://www.w3.org/2005/xqt-errors}")
            .unwrap_or(name),
    )
}
