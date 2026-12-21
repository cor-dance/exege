// XSLT 4.0 catalog, https://github.com/qt4cg/xslt40-test
// git clone --depth 1 https://github.com/qt4cg/xslt40-test target/xslt40
// cargo test --release --test w3c_xslt -- --ignored --nocapture
// W3C_XSLT points to another checkout. W3C_SET and W3C_CASE select
// names.

#![cfg(feature = "xslt")]

use exege::xdm::{DocSet, Sequence, TreeView, XdmNodeKind};
use exege::xpath::{DynamicContext, TextResolver, parse};
use exege::xslt::{
    CompileOptions, MemoryDocResolver, MemoryResolver, Stylesheet,
    TransformOptions, TransformOutput, XSL_NS,
};
use exege::{Error, ErrorCode};
use exi::OwnedName;
use exi::dom::{Document, NodeId, NodeKind};
use exi::strings::{GlobalConfig, GlobalStrings};
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::rc::Rc;

#[derive(Debug)]
enum Issue {
    Fail(String),
    Skip(String),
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

fn child(d: &Document<'_>, p: NodeId, name: &str) -> Option<NodeId> {
    elements(d, p).find(|&n| d.node_name(n) == name)
}

fn required(d: &Document<'_>, n: NodeId, key: &str) -> Check<String> {
    d.attribute(n, key)
        .ok_or_else(|| Fail(format!("{} missing @{key}", d.node_name(n))))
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

/// Text files next to the stylesheet, for `unparsed-text`.
struct Texts {
    base: PathBuf,
    dir: PathBuf,
}

impl TextResolver for Texts {
    fn text(&self, uri: &str, _: Option<&str>) -> exege::Result<String> {
        let missing = |msg: String| Error::new(ErrorCode::Fout1170, msg);
        let data = match uri.strip_prefix("file://") {
            // Only files inside the test suite.
            Some(path)
                if std::fs::canonicalize(&self.base)
                    .is_ok_and(|base| Path::new(path).starts_with(base)) =>
            {
                std::fs::read(path)
                    .map_err(|_| missing(format!("no file {uri}")))?
            }
            _ if uri.contains(':') => {
                return Err(missing(format!("not a local file: {uri}")));
            }
            _ => load(&self.base, &self.dir, uri)
                .map_err(|_| missing(format!("no file {uri}")))?,
        };
        let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&data);
        String::from_utf8(data.to_vec())
            .map_err(|_| Error::new(ErrorCode::Fout1190, "not UTF-8"))
    }
}

fn xml<'g>(pool: &'g GlobalStrings, data: &[u8]) -> Check<Document<'g>> {
    let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
    let decoded: String;
    let mut body = data;
    if data.starts_with(b"<?xml ") {
        if let Some(i) = data.windows(2).position(|b| b == b"?>") {
            let header =
                String::from_utf8_lossy(&data[..i]).to_ascii_lowercase();
            if header.contains("ascii") && data.is_ascii() {
                body = &data[i + 2..];
            }
            if header.contains("iso-8859-1") {
                decoded =
                    data[i + 2..].iter().copied().map(char::from).collect();
                body = decoded.as_bytes();
            }
        }
    }
    Document::parse_xml(pool, body)
        .map_err(|e| Skip(format!("XML input: {e}")))
}

/// A `file:` URL for `path`.
fn file_url(path: &Path) -> String {
    let abs = std::fs::canonicalize(path.parent().unwrap_or(path))
        .map(|dir| dir.join(path.file_name().unwrap_or_default()))
        .unwrap_or_else(|_| path.to_path_buf());
    format!("file://{}", abs.display())
}

struct Set<'a, 'g> {
    base: &'a Path,
    dir: &'a Path,
    doc: &'a Document<'g>,
}

fn dependencies(doc: &Document<'_>, parent: NodeId) -> Check {
    let Some(deps) = child(doc, parent, "dependencies") else {
        return Ok(());
    };
    for n in elements(doc, deps) {
        let name = doc.node_name(n);
        let value = doc.attribute(n, "value").unwrap_or_default();
        let yes = !matches!(
            doc.attribute(n, "satisfied").as_deref(),
            Some("false" | "0")
        );
        let available = match name {
            "spec" => value.split_whitespace().any(|s| {
                matches!(
                    s,
                    "XSLT10+" | "XSLT20+" | "XSLT30+" | "XSLT40+" | "XSLT40"
                )
            }),
            "feature" => matches!(
                value.as_str(),
                "higher_order_functions" | "namespace_axis" | "XPath_3.1"
            ),
            _ => return Err(Skip(format!("dependency {name} {value}"))),
        };
        if available != yes {
            return Err(Skip(format!("dependency {name} {value}")));
        }
    }
    Ok(())
}

fn qname(doc: &Document<'_>, n: NodeId) -> Check<OwnedName> {
    let name = required(doc, n, "name")?;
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
    Ok(OwnedName::new("", &name))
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
        .map_err(|e| Skip(format!("catalog XPath {expr}: {e}")))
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

    fn run(&self, case: NodeId) -> Check {
        let d = self.doc;
        let pool = d.strings();
        let root = d.root().unwrap();
        dependencies(d, root)?;
        dependencies(d, case)?;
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
        let mut source = None;
        let mut docs = Vec::new();
        let mut modules = Vec::new();
        let mut principal = None;
        let mut initial = None;
        let mut opts = TransformOptions::new()
            .with_max_depth(64)
            .with_max_output_nodes(100000)
            .with_max_sequence_len(100000);
        for n in env.into_iter().chain([test]).flat_map(|p| elements(d, p)) {
            let role = d.attribute(n, "role").unwrap_or_default();
            let name = d.node_name(n);
            match name {
                "source" => {
                    if ["select", "defines-stylesheet", "dtd"]
                        .iter()
                        .any(|k| d.attribute(n, *k).is_some())
                        || matches!(
                            d.attribute(n, "streaming").as_deref(),
                            Some("true" | "yes")
                        )
                        || matches!(
                            d.attribute(n, "validation").as_deref(),
                            Some("strict" | "lax")
                        )
                    {
                        return Err(Skip("special source".into()));
                    }
                    let mut input = xml(pool, &self.bytes(n)?)?;
                    if let Some(file) = d.attribute(n, "file") {
                        input.set_url(&file_url(&self.dir.join(file)));
                    }
                    if role == "." && source.is_none() {
                        source = Some(input);
                    } else if role.is_empty() {
                        docs.push((
                            d.attribute(n, "uri")
                                .or_else(|| d.attribute(n, "file"))
                                .ok_or_else(|| {
                                    Skip("source without URI".into())
                                })?,
                            input,
                        ));
                    } else {
                        return Err(Skip(format!("source role {role}")));
                    }
                }
                "stylesheet" => {
                    let file = required(d, n, "file")?;
                    if role == "secondary" {
                        modules.push((file, xml(pool, &self.bytes(n)?)?));
                    } else if principal.replace((n, file)).is_some() {
                        return Err(Skip(
                            "multiple principal stylesheets".into(),
                        ));
                    }
                }
                "initial-template" if d.first_element_child(n).is_none() => {
                    initial = Some(if d.attribute(n, "name").is_none() {
                        OwnedName::new(XSL_NS, "initial-template")
                    } else {
                        qname(d, n)?
                    })
                }
                "initial-mode"
                    if d.attribute(n, "select").is_none()
                        && d.first_element_child(n).is_none() =>
                {
                    if !matches!(
                        d.attribute(n, "name").as_deref(),
                        Some("#default" | "#unnamed")
                    ) {
                        opts = opts.with_mode(qname(d, n)?);
                    }
                }
                "param"
                    if !matches!(
                        d.attribute(n, "static").as_deref(),
                        Some("yes" | "true" | "1")
                    ) =>
                {
                    let expr = required(d, n, "select")?;
                    let value = expression(
                        &expr,
                        d,
                        n,
                        DynamicContext::new(DocSet::new()),
                    )?;
                    opts = opts.with_param(qname(d, n)?, value);
                }
                "output"
                    if d.attribute(n, "tree").as_deref() != Some("no")
                        && d.attribute(n, "serialize").as_deref()
                            != Some("yes") =>
                {
                    if let Some(file) = d.attribute(n, "file") {
                        opts = opts.with_base_output_uri(&file_url(
                            &self.dir.join(file),
                        ));
                    }
                }
                _ => return Err(Skip(format!("setup {name}"))),
            }
        }
        let (id, path) =
            principal.ok_or_else(|| Skip("no principal stylesheet".into()))?;
        let mut style = xml(pool, &self.bytes(id)?)?;
        style.set_url(&file_url(&self.dir.join(&path)));
        if initial.is_none() && child(d, test, "initial-mode").is_none() {
            if let Some(root) = style.root() {
                if elements(&style, root).any(|t| {
                    style.name(t).is_some_and(|q| q.is(XSL_NS, "template"))
                        && qname(&style, t).is_ok_and(|q| {
                            q.as_name().is(XSL_NS, "initial-template")
                        })
                }) {
                    initial = Some(OwnedName::new(XSL_NS, "initial-template"));
                }
            }
        }
        if let Some(template) = initial {
            opts = opts.with_initial_template(template);
        }
        if source.is_none() {
            opts = opts.without_global_context();
        }
        let source = source.unwrap_or_else(|| Document::new(pool));
        // The catalog often lists only the principal module.
        let mut index = 0;
        while index <= modules.len() && modules.len() < 256 {
            let (file, m) = if index == 0 {
                (&path, &style)
            } else {
                let (file, m) = &modules[index - 1];
                (file, m)
            };
            index += 1;
            let Some(root) = m.root() else { continue };
            let dir = Path::new(file).parent().unwrap_or(Path::new(""));
            let refs: Vec<_> = elements(m, root)
                .filter(|&n| {
                    m.name(n).is_some_and(|q| {
                        q.is(XSL_NS, "include") || q.is(XSL_NS, "import")
                    })
                })
                .filter_map(|n| m.attribute(n, "href"))
                .map(|href| dir.join(href).to_string_lossy().into_owned())
                .collect();
            for file in refs {
                if modules.len() >= 256
                    || modules.iter().any(|(f, _)| f == &file)
                {
                    continue;
                }
                if let Ok(mut doc) = load(self.base, self.dir, &file)
                    .and_then(|data| xml(pool, &data))
                {
                    doc.set_url(&file_url(&self.dir.join(&file)));
                    modules.push((file, doc));
                }
            }
        }
        let mut resolver = MemoryResolver::new();
        for (file, m) in &modules {
            resolver.add(file, m);
        }
        // Preload literal document references next to the stylesheet.
        // Dynamic URIs must be supplied by the environment.
        let dir =
            self.dir.join(Path::new(&path).parent().unwrap_or(Path::new("")));
        opts = opts.with_text_resolver(Rc::new(Texts {
            base: self.base.to_path_buf(),
            dir: dir.clone(),
        }));
        let view = TreeView::new(&style);
        let mut pending = vec![style.document_node()];
        while let Some(el) = pending.pop() {
            pending.extend(elements(&style, el));
            for attr in view.attributes(el) {
                let value = view.string_value(attr);
                for call in ["document(", "doc(", "doc-available("] {
                    for arg in value.split(call).skip(1) {
                        let arg = arg.trim_start();
                        let Some(quote @ ('\'' | '"')) = arg.chars().next()
                        else {
                            continue;
                        };
                        let Some((uri, tail)) = arg[1..].split_once(quote)
                        else {
                            continue;
                        };
                        if !tail.trim_start().starts_with([')', ','])
                            || uri.is_empty()
                            || docs.len() >= 128
                            || docs.iter().any(|(k, _)| k == uri)
                        {
                            continue;
                        }
                        if let Ok(doc) = load(self.base, &dir, uri)
                            .and_then(|data| xml(pool, &data))
                        {
                            docs.push((uri.to_owned(), doc));
                        }
                    }
                }
            }
        }
        let mut external = MemoryDocResolver::new();
        external.add("", &style);
        for (uri, input) in &docs {
            external.add(uri, input);
        }
        let compile = CompileOptions::new()
            .with_base_uri(&path)
            .with_resolver(&resolver);
        let actual =
            Stylesheet::compile_with(&style, &compile).and_then(|sheet| {
                sheet.transform_fragment(&source, &opts, Some(&external))
            });
        self.check(result, actual.as_ref(), None)
    }

    fn check(
        &self,
        n: NodeId,
        actual: Result<
            &TransformOutput<'g, DynamicContext<'_, 'g>>,
            &exege::Error,
        >,
        secondary: Option<&str>,
    ) -> Check {
        let d = self.doc;
        let name = d.node_name(n);
        if matches!(name, "all-of" | "any-of") {
            let any = name == "any-of";
            let mut skip = None;
            let mut fail = None;
            for a in elements(d, n) {
                match self.check(a, actual, secondary) {
                    Ok(()) if any => return Ok(()),
                    Ok(()) => (),
                    Err(Fail(msg)) if !any => return Err(Fail(msg)),
                    Err(Fail(msg)) => fail = Some(msg),
                    Err(Skip(msg)) => skip = Some(msg),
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
        if name == "error" {
            let code = required(d, n, "code")?;
            return match actual {
                Err(e)
                    if code == e.code().as_str()
                        || user_code(e) == Some(code.as_str())
                        || code == "*"
                            && !matches!(
                                e.code(),
                                exege::ErrorCode::LimitExceeded
                                    | exege::ErrorCode::Exi
                            ) =>
                {
                    Ok(())
                }
                Err(e) => Err(Fail(format!("expected {code}, got {e}"))),
                Ok(_) => Err(Fail(format!("expected {code}, succeeded"))),
            };
        }
        if name == "assert-result-document" {
            let uri = required(d, n, "uri")?;
            return self.check(
                d.first_element_child(n)
                    .ok_or_else(|| Skip("secondary assertion".into()))?,
                actual,
                Some(&uri),
            );
        }
        if !matches!(name, "assert" | "assert-xml" | "assert-string-value") {
            return Err(Skip(format!("assertion {name}")));
        }
        let output = actual.map_err(|e| Fail(e.to_string()))?;
        let ctx = if let Some(uri) = secondary {
            DynamicContext::from_doc(
                &output
                    .secondary
                    .iter()
                    .find(|(key, _)| key.as_ref() == uri)
                    .ok_or_else(|| Fail(format!("missing result {uri}")))?
                    .1,
            )
        } else {
            output.primary.clone()
        };
        let node = ctx.context_item().unwrap().as_node().unwrap();
        let view = ctx.docs().get(node.doc_id()).unwrap();
        let doc = view.document();
        let ok = match name {
            "assert" => {
                let mut ctx = ctx.clone();
                ctx.bind_var(
                    OwnedName::new("", "result"),
                    Sequence::one(ctx.context_item().unwrap().clone()),
                );
                expression(&d.content(n), d, n, ctx)?
                    .effective_boolean_value()
                    .map_err(|e| Fail(e.to_string()))?
            }
            "assert-string-value" => {
                let norm = |s: String| {
                    if matches!(
                        d.attribute(n, "normalize-space").as_deref(),
                        Some("false" | "0")
                    ) {
                        s
                    } else {
                        s.split([' ', '\t', '\r', '\n'])
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join(" ")
                    }
                };
                norm(d.content(n))
                    == norm(view.string_value(doc.document_node()))
            }
            _ => {
                let bytes = self.bytes(n)?;
                let expected = xml(d.strings(), &bytes)
                    .map(|e| (e, false))
                    .or_else(|_| {
                        let s = String::from_utf8_lossy(&bytes);
                        xml(
                            d.strings(),
                            format!("<wrapper>{s}</wrapper>").as_bytes(),
                        )
                        .map(|e| (e, true))
                    })?;
                let (expected, wrapped) = expected;
                let parent = if wrapped {
                    expected.root().unwrap()
                } else {
                    expected.document_node()
                };
                events(&TreeView::new(&expected), parent, !wrapped)
                    == events(&view, doc.document_node(), !wrapped)
            }
        };
        if ok {
            Ok(())
        } else {
            let got = doc.to_xml().unwrap_or_default();
            Err(Fail(format!(
                "{name} {:?}, got {:?}",
                d.content(n).chars().take(100).collect::<String>(),
                got.chars().take(150).collect::<String>()
            )))
        }
    }
}

// Compare expanded names and coalesced text, independent of attribute
// order.
#[derive(PartialEq)]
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
    fn visit(
        v: &TreeView<'_, '_>,
        id: NodeId,
        out: &mut Vec<Event>,
        exterior: bool,
    ) {
        let doc = v.document();
        let name = |n| {
            doc.name(n)
                .map(|q| (q.uri().to_string(), q.local_name().to_string()))
                .unwrap_or_default()
        };
        for n in v.children(id) {
            if v.kind(n) == Some(XdmNodeKind::Element) {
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
            } else {
                // Parsing a well-formed XML document discards
                // whitespace outside the root. Preserve it for fragment
                // comparisons.
                if exterior
                    && doc.kind(n) == NodeKind::Text
                    && v.string_value(n)
                        .trim_matches([' ', '\t', '\r', '\n'])
                        .is_empty()
                {
                    continue;
                }
                out.push(Event::Value(
                    doc.kind(n),
                    name(n).1,
                    v.string_value(n),
                ));
            }
        }
    }
    let mut out = Vec::new();
    visit(view, root, &mut out, xml_document);
    out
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
    let set = Set { base: &path, dir: &path, doc: &d };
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
      <assert-json/>
    </result></test-set>"#).unwrap();
    let path = Path::new(".");
    let set = Set { base: path, dir: path, doc: &d };
    let result = xml(&pool, br#"<r a="1" b="2">x</r>"#).unwrap();
    let output = TransformOutput {
        primary: DynamicContext::from_doc(&result),
        secondary: vec![],
    };
    let mut cases =
        elements(&d, d.first_element_child(d.root().unwrap()).unwrap())
            .map(|n| set.check(n, Ok(&output), None));
    cases.next().unwrap().unwrap();
    assert!(matches!(cases.next(), Some(Err(Fail(_)))));
    assert!(matches!(cases.next(), Some(Err(Skip(_)))));
}

#[test]
#[ignore = "requires the QT4CG XSLT 4.0 checkout"]
fn w3c_catalog() {
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(run_catalog)
        .unwrap()
        .join()
        .unwrap_or_else(|e| std::panic::resume_unwind(e));
}

fn run_catalog() {
    let dir =
        std::env::var("W3C_XSLT").unwrap_or_else(|_| "target/xslt40".into());
    let base = Path::new(&dir).canonicalize().unwrap();
    let filter = std::env::var("W3C_SET").ok();
    let only = std::env::var("W3C_CASE").ok();
    let pool = GlobalStrings::new(GlobalConfig::new()).unwrap();
    let catalog =
        xml(&pool, &fs::read(base.join("catalog.xml")).unwrap()).unwrap();
    let mut total = [0; 3];
    for entry in elements(&catalog, catalog.root().unwrap())
        .filter(|&id| catalog.node_name(id) == "test-set")
    {
        let name = required(&catalog, entry, "name").unwrap();
        if filter.as_ref().is_some_and(|f| f != &name) {
            continue;
        }
        let file = required(&catalog, entry, "file").unwrap();
        let pool = GlobalStrings::new(GlobalConfig::new()).unwrap();
        let doc = xml(&pool, &load(&base, &base, &file).unwrap())
            .unwrap_or_else(|e| panic!("{file}: {e:?}"));
        let path = base.join(&file);
        let set = Set { base: &base, dir: path.parent().unwrap(), doc: &doc };
        let mut counts = [0; 3];
        for case in elements(&doc, doc.root().unwrap())
            .filter(|&id| doc.node_name(id) == "test-case")
        {
            let label = required(&doc, case, "name").unwrap();
            if only.as_ref().is_some_and(|f| f != &label) {
                continue;
            }
            let verdict = catch_unwind(AssertUnwindSafe(|| set.run(case)))
                .unwrap_or_else(|_| Err(Fail("panic".into())));
            match verdict {
                Ok(()) => counts[0] += 1,
                Err(Fail(msg)) => {
                    counts[1] += 1;
                    eprintln!("FAIL {name}/{label}: {msg}");
                }
                Err(Skip(msg)) => {
                    counts[2] += 1;
                    eprintln!("SKIP {name}/{label}: {msg}");
                }
            }
        }
        eprintln!(
            "SET {name} {} passed, {} failed, {} unsupported",
            counts[0], counts[1], counts[2]
        );
        for i in 0..3 {
            total[i] += counts[i];
        }
    }
    eprintln!(
        "TOTAL {} passed, {} failed, {} unsupported",
        total[0], total[1], total[2]
    );
    assert!(total.iter().sum::<usize>() > 0, "no matching cases");
    assert_eq!(total[1], 0);
}

/// The code of an error raised by `fn:error`, written as the catalog
/// writes it: a local name in the `err` namespace, otherwise an EQName.
fn user_code(e: &exege::Error) -> Option<&str> {
    let name = e.name()?;
    Some(
        name.strip_prefix("Q{http://www.w3.org/2005/xqt-errors}")
            .unwrap_or(name),
    )
}
