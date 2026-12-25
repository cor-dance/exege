// W3C XPath catalog runner. See README.md for the external suite.

mod fots;

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use exege::xdm::{Atomic, DocSet, Item, Node, Sequence};
use exege::xpath::{
    DecimalFormat, DynamicContext, HostFunctions, parse, parse_xpath31,
};
use exi::OwnedName;
use exi::dom::{Document, NodeId};
use exi::strings::{GlobalConfig, GlobalStrings};
use fots::*;

fn unsupported(
    doc: &Document<'_>,
    parent: NodeId,
    xpath31: bool,
) -> Option<String> {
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
                    || !xpath31 && supported(&kind, &value)
                    || (cfg!(all(feature = "xslt", feature = "xml"))
                        && kind == "feature"
                        && matches!(
                            value.as_str(),
                            "fn-transform-XSLT" | "fn-transform-XSLT30"
                        ))
                    || kind == "spec"
                        && value.split_whitespace().any(|v| {
                            matches!(v, "XP20+" | "XP30+" | "XP31+")
                                || v == if xpath31 { "XP31" } else { "XP40" }
                                || v == "XP40+" && !xpath31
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

/// What exege has beyond the features every 3.1 processor needs.
fn supported(kind: &str, value: &str) -> bool {
    match kind {
        "language" | "default-language" => value == "en",
        "unicode-version" => true,
        "unicode-normalization-form" => value != "FULLY-NORMALIZED",
        "feature" if value == "fn-load-xquery-module" => {
            cfg!(feature = "xquery")
        }
        "feature" => matches!(
            value,
            "advanced-uca-fallback"
                | "collection-stability"
                | "dtd-validation-option"
                | "fn-invisible-xml"
                | "infoset-dtd"
                | "namespace-axis"
                | "non_empty_sequence_collection"
                | "non_unicode_codepoint_collation"
                | "olson-timezone"
                | "serialization"
                | "simple-uca-fallback"
        ),
        _ => false,
    }
}

/// The functions of the EXPath binary module that tests call to make
/// their input.
struct Binary;

const BINARY: &str = "http://expath.org/ns/binary";

impl HostFunctions<'_> for Binary {
    fn call(
        &self,
        name: &OwnedName,
        args: &[Sequence],
        _: &DynamicContext<'_, '_>,
    ) -> Option<exege::Result<Sequence>> {
        let name = name.as_name();
        if name.uri() != BINARY {
            return None;
        }
        let value = match (name.local_name(), args.first()?.first()?) {
            (
                "unpack-double",
                Item::Atomic(Atomic::HexBinary(b) | Atomic::Base64Binary(b)),
            ) => {
                let bytes = b.get(..8)?.try_into().ok()?;
                Atomic::Double(f64::from_be_bytes(bytes))
            }
            ("encode-string", Item::Atomic(a)) => {
                let bytes = a.to_xpath_string().into_bytes();
                Atomic::Base64Binary(bytes.into())
            }
            _ => return None,
        };
        Some(Ok(value.into()))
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
    if let Some(reason) = unsupported(doc, case, xpath31) {
        return Skip(reason);
    }
    let env = match case_env(doc, case, envs, base) {
        Ok(env) => env,
        Err(reason) => return Skip(reason),
    };
    if let Some(reason) = env.xquery_only.filter(|_| xpath31) {
        return Skip(reason.into());
    }
    let mut sources = Vec::new();
    for (role, path, uri, _) in &env.sources {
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
    let mut collections = Vec::new();
    for c in &env.collections {
        let mut nodes = Vec::new();
        for (path, uri) in &c.files {
            let mut d = match try_read(strings, path) {
                Ok(d) => d,
                Err(e) => return Skip(format!("collection: {e}")),
            };
            d.set_url(&uri.clone().unwrap_or_else(|| file_url(path)));
            let root = d.document_node();
            nodes.push(Item::from(Node::dom(docs.add_owned(d), root)));
        }
        collections.push(nodes);
    }
    // The catalog constructs a one-MiB environment variable name
    // from a range. Keep the library default unchanged.
    let mut ctx = DynamicContext::new(docs)
        .with_max_sequence_len(1 << 22)
        .with_text_resolver(Rc::new(Files {
            resources: env.resources.clone(),
        }));
    #[cfg(feature = "xquery")]
    {
        ctx = ctx
            .with_module_resolver(Rc::new(Modules::new(doc, case, base, &[])));
    }
    let mut sc = ctx.static_context().clone();
    if let Some(uri) = &env.default_collation {
        if sc.set_default_collation(uri).is_err() {
            return Skip(format!("collation {uri}"));
        }
    }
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
            Ok(v) => ctx.bind_var(name.clone(), v),
            Err(e) => return Skip(format!("param {name:?}: {e}")),
        }
    }
    for (c, mut nodes) in env.collections.iter().zip(collections) {
        for query in &c.queries {
            match evaluate(&ctx, query, None) {
                Ok(v) => nodes.extend(v),
                Err(e) => return Skip(format!("collection: {e}")),
            }
        }
        let uri = (!c.uri.is_empty()).then_some(c.uri.as_str());
        ctx = ctx.with_collection(uri, nodes.into_iter().collect());
    }
    if let Some(select) = &env.context_item {
        match evaluate(&ctx, select, None) {
            Ok(v) if v.len() == 1 => {
                ctx = ctx.with_context_item(v.first().unwrap().clone());
            }
            other => return Skip(format!("context item: {other:?}")),
        }
    }
    let child = |name| {
        elements(doc, case).find(|&id| doc.node_name(id) == name).unwrap()
    };
    // The suite leaves it to the runner to supply this collation.
    let expr = doc.content(child("test")).replace(CASEBLIND, HTML_ASCII);
    let assertion = doc.first_element_child(child("result")).unwrap();
    for (name, props) in &env.formats {
        let mut df = DecimalFormat::new();
        let made = props
            .iter()
            .try_for_each(|(k, v)| df.set(k, v))
            .and_then(|()| df.validate());
        if let Err(e) = made {
            return check(doc, assertion, &Err(e), &ctx, base, None);
        }
        let name = name.as_ref().map(|(u, l)| OwnedName::new(u, l));
        ctx.set_decimal_format(name, df);
    }
    let parsed = if xpath31 { parse_xpath31(&expr) } else { parse(&expr) };
    // Without a host, unknown functions are static errors.
    let actual = parsed.and_then(|e| match expr.contains(BINARY) {
        true => e.evaluate_with_host(&ctx, &Binary),
        false => e.evaluate(&ctx),
    });
    let serialize = |v: &Sequence| {
        let text = evaluate(&ctx, "serialize($result)", Some(v))?;
        Ok(text.first().and_then(Item::as_atomic).unwrap().to_xpath_string())
    };
    let serialize: Option<Serialize<'_>> = match xpath31 {
        true => None,
        false => Some(&serialize),
    };
    check(doc, assertion, &actual, &ctx, base, serialize)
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

/// Stops the program if a case does not end, and names it.
fn watch(running: Arc<Mutex<(String, Instant)>>) {
    let limit = std::env::var("W3C_TIMEOUT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(60);
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let (name, start) = running.lock().unwrap().clone();
            if start.elapsed() > Duration::from_secs(limit) {
                eprintln!("HANG {name}");
                std::process::exit(1);
            }
        }
    });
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
    // `W3C_SHARD=1/4` runs every fourth case, starting with the second.
    let shard = std::env::var("W3C_SHARD").ok().map(|s| {
        let (i, n) = s.split_once('/').expect("W3C_SHARD is like 0/4");
        (i.parse::<usize>().unwrap(), n.parse::<usize>().unwrap())
    });
    let mut count = 0;
    let running = Arc::new(Mutex::new((String::new(), Instant::now())));
    watch(running.clone());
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
        let skip = unsupported(&doc, root, xpath31);
        for case in
            elements(&doc, root).filter(|&id| doc.node_name(id) == "test-case")
        {
            count += 1;
            if shard.is_some_and(|(i, n)| count % n != i) {
                continue;
            }
            let label = doc.attribute(case, "name").unwrap();
            *running.lock().unwrap() =
                (format!("{name}/{label}"), Instant::now());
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
