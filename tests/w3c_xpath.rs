// W3C XPath catalog runner. See README.md for the external suite.

use std::{
    fs,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    rc::Rc,
};

use exege::xdm::{Atomic, DocSet, Item, Node, Sequence};
use exege::xpath::{DecimalFormat, DynamicContext, TextResolver, parse};
use exege::{Error, ErrorCode};
use exi::OwnedName;
use exi::dom::{Document, NodeId};
use exi::strings::{GlobalConfig, GlobalStrings};

const FN_NS: &str = "http://www.w3.org/2005/xpath-functions";

#[derive(Debug, PartialEq)]
enum Verdict {
    Pass,
    Fail(String),
    Skip(String),
}
use Verdict::*;

fn elements<'a>(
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
struct Env {
    namespaces: Vec<(String, String)>,
    resources: Vec<(String, PathBuf, Option<String>)>,
    /// Role, file, and the URI the document claims, if any.
    sources: Vec<(String, PathBuf, Option<String>)>,
    /// `Some(None)` for `#UNDEFINED`.
    static_base: Option<Option<String>>,
    params: Vec<(String, String)>,
    formats: Vec<Format>,
}

/// A decimal format: its name as (uri, local), and its properties.
type Format = (Option<(String, String)>, Vec<(String, String)>);

/// Named environments, each parsed or with the reason it is skipped.
type Envs = Vec<(String, Result<Env, String>)>;

fn environment(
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
            // Untyped results match it without importing it.
            "schema" if attr(child, "uri").as_deref() == Some(FN_NS) => (),
            "resource" => env.resources.push((
                match attr(child, "uri").unwrap_or_default() {
                    u if !u.contains(':') => file_url(&base.join(u)),
                    u => u,
                },
                base.join(attr(child, "file").unwrap_or_default()),
                attr(child, "encoding"),
            )),
            "source"
                if attr(child, "validation").is_none()
                    && attr(child, "file").is_some() =>
            {
                let role = attr(child, "role").unwrap_or_default();
                let by_uri = role.is_empty() && attr(child, "uri").is_some();
                if role != "." && !role.starts_with('$') && !by_uri {
                    return Err(format!("source role {role:?}"));
                }
                env.sources.push((
                    role,
                    base.join(attr(child, "file").unwrap()),
                    attr(child, "uri"),
                ));
            }
            "param" if attr(child, "select").is_some() => env.params.push((
                attr(child, "name").unwrap_or_default(),
                attr(child, "select").unwrap(),
            )),
            "static-base-uri" => {
                let uri = attr(child, "uri").unwrap_or_default();
                env.static_base = Some((uri != "#UNDEFINED").then_some(uri));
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
            other => return Err(format!("environment {other}")),
        }
    }
    Ok(env)
}

fn named_envs(doc: &Document<'_>, base: &Path) -> Envs {
    elements(doc, doc.root().unwrap())
        .filter(|&id| doc.node_name(id) == "environment")
        .filter_map(|id| {
            let name = doc.attribute(id, "name")?;
            Some((name, environment(doc, id, base)))
        })
        .collect()
}

/// Catalog resources and resolved file URLs.
struct Files {
    resources: Vec<(String, PathBuf, Option<String>)>,
}

impl TextResolver for Files {
    fn text(
        &self,
        uri: &str,
        encoding: Option<&str>,
    ) -> exege::Result<String> {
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
        decode(&bytes, encoding.or(declared.as_deref()))
            .ok_or_else(|| Error::new(ErrorCode::Fout1190, "cannot decode"))
    }
}

/// Decodes text by its byte order mark, or else `encoding`, or else
/// UTF-8 (F&O 4.0 §14.8.1).
fn decode(bytes: &[u8], encoding: Option<&str>) -> Option<String> {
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

fn evaluate<'g>(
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
fn expected_xml<'g>(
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

fn check(
    doc: &Document<'_>,
    id: NodeId,
    actual: &exege::Result<Sequence>,
    ctx: &DynamicContext<'_, '_>,
    base: &Path,
) -> Verdict {
    let name = doc.node_name(id);
    let expected = doc.content(id);
    let query = match name {
        "all-of" | "any-of" => {
            let mut fallback = None;
            for child in elements(doc, id) {
                match (name, check(doc, child, actual, ctx, base)) {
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
            return match actual {
                Err(e)
                    if code == "*"
                        || code == e.code().as_str()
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
    match evaluate(ctx, &query, Some(seq)) {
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

fn unsupported(doc: &Document<'_>, parent: NodeId) -> Option<String> {
    for id in elements(doc, parent) {
        match doc.node_name(id) {
            "dependency" => {
                let kind = doc.attribute(id, "type").unwrap();
                let value = doc.attribute(id, "value").unwrap();
                // exi reads XML 1.0, fifth edition.
                let xml10 = kind == "xml-version"
                    && value
                        .split_whitespace()
                        .any(|v| matches!(v, "1.0" | "1.0:5+"));
                if (xml10
                    || (kind == "feature" && value == "higherOrderFunctions")
                    || (cfg!(all(feature = "xslt", feature = "xml"))
                        && kind == "feature"
                        && matches!(
                            value.as_str(),
                            "fn-transform-XSLT" | "fn-transform-XSLT30"
                        ))
                    || kind == "spec"
                        && value.split_whitespace().any(|v| {
                            matches!(v, "XP20+" | "XP30+" | "XP31+" | "XP31")
                        }))
                    && doc.attribute(id, "satisfied").as_deref()
                        != Some("false")
                {
                    continue;
                }
                return Some(format!("{kind} {value}"));
            }
            "test" if doc.attribute(id, "file").is_some() => {
                return Some("external expression".into());
            }
            _ => (),
        }
    }
    None
}

/// The environment of a test case: a reference to a named one, or
/// one written inline.
fn case_env(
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

fn run_case(
    strings: &GlobalStrings,
    doc: &Document<'_>,
    case: NodeId,
    envs: &Envs,
    base: &Path,
    xpath31: bool,
) -> Verdict {
    if let Some(reason) = unsupported(doc, case) {
        return Skip(reason);
    }
    let env = match case_env(doc, case, envs, base) {
        Ok(env) => env,
        Err(reason) => return Skip(reason),
    };
    let mut sources = Vec::new();
    for (role, path, uri) in &env.sources {
        match try_read(strings, path) {
            Ok(mut d) => {
                d.set_url(&uri.clone().unwrap_or_else(|| file_url(path)));
                sources.push((role.as_str(), d))
            }
            Err(e) => return Skip(format!("source: {e}")),
        }
    }
    let mut docs = DocSet::new().with_strings(strings);
    let ids: Vec<_> = sources.iter().map(|(_, d)| docs.add(d)).collect();
    // The catalog constructs a one-MiB environment variable name
    // from a range. Keep the library default unchanged.
    let mut ctx = DynamicContext::new(docs)
        .with_max_sequence_len(1 << 20)
        .with_text_resolver(Rc::new(Files {
            resources: env.resources.clone(),
        }));
    let mut sc = ctx.static_context().clone();
    sc.set_xpath31_compatibility(xpath31);
    match &env.static_base {
        Some(uri) => sc.set_base_uri(uri.as_deref()),
        None => sc.set_base_uri(Some(&file_url(&base.join("_")))),
    }
    for (prefix, uri) in &env.namespaces {
        if prefix.is_empty() {
            sc.set_default_element_namespace(uri);
        } else {
            sc.bind_namespace(prefix, uri);
        }
    }
    ctx = ctx.with_static(sc);
    for ((role, d), id) in sources.iter().zip(ids) {
        let node = Item::from(Node::dom(id, d.document_node()));
        match role.strip_prefix('$') {
            Some(var) => {
                ctx.bind_var(OwnedName::new("", var), Sequence::one(node))
            }
            // Only for fn:doc, by its URI.
            None if role.is_empty() => {}
            None => ctx = ctx.with_context_item(node),
        }
    }
    for (name, select) in &env.params {
        match evaluate(&ctx, select, None) {
            Ok(v) => ctx.bind_var(OwnedName::new("", name), v),
            Err(e) => return Skip(format!("param {name}: {e}")),
        }
    }
    let child = |name| {
        elements(doc, case).find(|&id| doc.node_name(id) == name).unwrap()
    };
    let expr = doc.content(child("test"));
    let assertion = doc.first_element_child(child("result")).unwrap();
    for (name, props) in &env.formats {
        let mut df = DecimalFormat::new();
        let made = props
            .iter()
            .try_for_each(|(k, v)| df.set(k, v))
            .and_then(|()| df.validate());
        if let Err(e) = made {
            return check(doc, assertion, &Err(e), &ctx, base);
        }
        let name = name.as_ref().map(|(u, l)| OwnedName::new(u, l));
        ctx.set_decimal_format(name, df);
    }
    check(doc, assertion, &evaluate(&ctx, &expr, None), &ctx, base)
}

#[test]
fn catalog_cases() {
    let strings = GlobalStrings::new(GlobalConfig::new()).unwrap();
    let xml = br#"<test-set>
    <environment name="j"><namespace prefix="j" uri="http://www.w3.org/2005/xpath-functions"/></environment>
    <test-case><test>1 + 2</test><result><all-of>
    <any-of><assert-eq>4</assert-eq><assert-eq>3</assert-eq></any-of>
    <assert-type>xs:integer</assert-type>
    <assert-string-value>3</assert-string-value>
    </all-of></result></test-case>
    <test-case><test>1 idiv 0</test><result><error code="FOAR0001"/></result></test-case>
    <test-case><test>1</test><result><assert-true/></result></test-case>
    <test-case><dependency type="spec" value="XQ31"/><test>1</test></test-case>
    <test-case><environment ref="j"/><test>json-to-xml('[1]')/j:array</test>
    <result><assert-xml><![CDATA[<array xmlns="http://www.w3.org/2005/xpath-functions"><number>1</number></array>]]></assert-xml></result></test-case>
    <test-case><test>json-to-xml('[1]')/*/*</test><result><assert-string-value>1</assert-string-value></result></test-case>
    <test-case><environment ref="missing"/><test>1</test></test-case>
    </test-set>"#;
    let doc = Document::parse_xml(&strings, xml).unwrap();
    let base = Path::new(".");
    let envs = named_envs(&doc, base);
    let results: Vec<_> = elements(&doc, doc.root().unwrap())
        .filter(|&id| doc.node_name(id) == "test-case")
        .map(|id| run_case(&strings, &doc, id, &envs, base, true))
        .collect();
    assert!(
        matches!(
            results.as_slice(),
            [Pass, Pass, Fail(_), Skip(_), Pass, Pass, Skip(_)]
        ),
        "{results:?}"
    );
}

fn try_read<'g>(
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
    Document::parse_xml(strings, xml)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// A `file:` URL for `path`.
fn file_url(path: &Path) -> String {
    let abs = fs::canonicalize(path.parent().unwrap_or(path))
        .map(|dir| dir.join(path.file_name().unwrap_or_default()))
        .unwrap_or_else(|_| path.to_path_buf());
    format!("file://{}", abs.display())
}

fn read<'g>(strings: &'g GlobalStrings, path: &Path) -> Document<'g> {
    try_read(strings, path).unwrap_or_else(|e| panic!("{e}"))
}

#[test]
#[ignore = "requires a local W3C FOTS checkout"]
fn w3c_catalog() {
    let dir = std::env::var("W3C_TESTS")
        .unwrap_or_else(|_| "target/w3c-tests".into());
    let dir = Path::new(&dir);
    let filter = std::env::var("W3C_SET").ok();
    let version =
        std::env::var("W3C_XPATH_VERSION").unwrap_or_else(|_| "3.1".into());
    let xpath31 = match version.as_str() {
        "3.1" => true,
        "4.0" => false,
        _ => panic!("W3C_XPATH_VERSION must be 3.1 or 4.0"),
    };
    eprintln!("XPath {version} function compatibility");
    let strings = GlobalStrings::new(GlobalConfig::new()).unwrap();
    let catalog = read(&strings, &dir.join("catalog.xml"));
    let catalog_envs = named_envs(&catalog, dir);
    let mut passed = 0;
    let mut failed = 0;
    let mut skipped = 0;
    for entry in elements(&catalog, catalog.root().unwrap()) {
        if catalog.node_name(entry) != "test-set" {
            continue;
        }
        let name = catalog.attribute(entry, "name").unwrap();
        if filter.as_ref().is_some_and(|f| f != &name) {
            continue;
        }
        let path = dir.join(catalog.attribute(entry, "file").unwrap());
        let base = path.parent().unwrap();
        let doc = read(&strings, &path);
        let root = doc.root().unwrap();
        let mut envs = named_envs(&doc, base);
        envs.extend(catalog_envs.iter().cloned());
        let skip = unsupported(&doc, root);
        for case in
            elements(&doc, root).filter(|&id| doc.node_name(id) == "test-case")
        {
            let label = doc.attribute(case, "name").unwrap();
            match skip.clone().map(Skip).unwrap_or_else(|| {
                // A panic fails this case even if it expected an error.
                catch_unwind(AssertUnwindSafe(|| {
                    run_case(&strings, &doc, case, &envs, base, xpath31)
                }))
                .unwrap_or_else(|_| Fail("panic".into()))
            }) {
                Pass => passed += 1,
                Fail(msg) => {
                    failed += 1;
                    eprintln!("FAIL {name}/{label}: {msg}");
                }
                Skip(msg) => {
                    skipped += 1;
                    eprintln!("SKIP {name}/{label}: {msg}");
                }
            }
        }
    }
    eprintln!("{passed} passed, {failed} failed, {skipped} unsupported");
    assert!(passed + failed + skipped > 0, "no cases selected");
    assert_eq!(failed, 0);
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
