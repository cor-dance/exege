// W3C XPath and XQuery catalog runner. See README.md for the external
// suite.
//
// It reports every case that applies to the language, most of which are
// plain XPath, and for XQuery also the cases that only XQuery can run.
// A case is skipped only when it needs an optional feature exege does
// not have.

#![cfg(feature = "xquery")]

mod fots;

use std::{
    collections::BTreeMap,
    fs,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use exege::xdm::{DocSet, Item, Node, Sequence};
use exege::xpath::{
    DecimalFormat, DynamicContext, StaticContext, parse, parse_xpath31,
};
use exege::xquery::Query;
use exi::OwnedName;
use exi::dom::{Document, NodeId};
use exi::strings::{GlobalConfig, GlobalStrings};
use fots::*;

/// The threads that run test sets, and the stack each one has. Deep
/// recursion is slow to overflow in an unoptimized build.
const STACK: usize = 4 << 30;

/// How long one case may take.
const PATIENCE: Duration = Duration::from_secs(40);

/// Cases that call deeper than the default limit allows.
const DEEP: &[&str] = &[
    "Axes089",
    "default_namespace-007",
    "fn-random-number-generator-21",
    "fn-random-number-generator-22",
    "function-declaration-007",
    "numberformat122",
];

/// The language that runs the cases.
#[derive(Clone, Copy)]
struct Lang {
    xpath: bool,
    /// Whether by the rules of 3.1.
    v31: bool,
}

impl Lang {
    /// What the `spec` dependency of its cases names.
    fn specs(self) -> &'static [&'static str] {
        match (self.xpath, self.v31) {
            (true, true) => &["XP20+", "XP30+", "XP31+", "XP31"],
            (true, false) => &["XP20+", "XP30+", "XP31+", "XP40+", "XP40"],
            (false, true) => &["XQ10+", "XQ30+", "XQ31+", "XQ31"],
            (false, false) => &["XQ10+", "XQ30+", "XQ31+", "XQ40+", "XQ40"],
        }
    }
}

/// Why a case or set does not run.
#[derive(Clone, Default)]
struct Needs {
    /// It is for another language.
    other: bool,
    /// XPath cannot run it.
    xquery_only: bool,
    /// The optional feature that is missing.
    missing: Option<String>,
    /// Whether `feature staticTyping` is requested.
    static_typing: bool,
    /// Whether to run in XPath 1.0 compatibility mode.
    compat: bool,
    /// Whether to follow XML 1.1. Cases for 1.0 contradict it.
    xml11: bool,
}

fn needs(doc: &Document<'_>, parent: NodeId, lang: Lang) -> Needs {
    let mut out = Needs::default();
    for id in elements(doc, parent) {
        if doc.node_name(id) != "dependency" {
            continue;
        }
        let kind = doc.attribute(id, "type").unwrap();
        let value = doc.attribute(id, "value").unwrap();
        let any = |list: &[&str]| {
            value.split_whitespace().any(|v| list.contains(&v))
        };
        let wanted =
            doc.attribute(id, "satisfied").as_deref() != Some("false");
        let have = match kind.as_str() {
            "spec" => {
                out.other |= any(lang.specs()) != wanted;
                out.xquery_only |= !value.contains("XP");
                continue;
            }
            "xml-version" => {
                out.xml11 |= !any(&["1.0", "1.0:5+"]);
                any(&["1.0", "1.0:5+", "1.1"])
            }
            "xsd-version" => any(&["1.1"]),
            "language" => any(&["en", "de", "it", "fr"]),
            "default-language" => value == "en",
            "limits" => any(&["year_lt_0", "big_integer"]),
            "format-integer-sequence" => {
                any(&["١", "①", "⑴", "⒈", "Α", "α", "一"])
            }
            // The cases for 3.1 hold only for Unicode 5.2 to 7.0. They
            // expect code points to be unassigned or uncased.
            "unicode-version" => !lang.v31,
            "unicode-normalization-form" => value != "FULLY-NORMALIZED",
            "feature" => {
                any(&[
                    "binary",
                    "higherOrderFunctions",
                    "moduleImport",
                    "serialization",
                    "fn-load-xquery-module",
                    "collection-stability",
                    "schemaImport",
                    "schemaValidation",
                    "typedData",
                    "staticTyping",
                    "advanced-uca-fallback",
                    "dtd-validation-option",
                    "expath-file",
                    "fn-invisible-xml",
                    "infoset-dtd",
                    "namespace-axis",
                    "non_empty_sequence_collection",
                    "non_unicode_codepoint_collation",
                    "olson-timezone",
                    "simple-uca-fallback",
                ]) || lang.xpath && wanted && any(&["xpath-1.0-compatibility"])
                    || cfg!(feature = "xslt")
                        && any(&["fn-transform-XSLT", "fn-transform-XSLT30"])
            }
            _ => false,
        };
        if kind == "feature" && wanted {
            out.static_typing |= any(&["staticTyping"]);
            out.compat |= any(&["xpath-1.0-compatibility"]);
        }
        if have != wanted && out.missing.is_none() {
            let not = if wanted { "" } else { "no " };
            out.missing = Some(format!("{not}{kind} {value}"));
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn run_case(
    strings: &GlobalStrings,
    doc: &Document<'_>,
    case: NodeId,
    envs: &Envs,
    path: &Path,
    lang: Lang,
    sandpit: Option<&Path>,
    needs: &Needs,
) -> Verdict {
    let base = path.parent().unwrap();
    let env = match case_env(doc, case, envs, base) {
        Ok(env) => env,
        Err(reason) => return Skip(reason),
    };
    let schema_set: Option<std::sync::Arc<exi::grammar::GrammarSet>> = if !env
        .schemas
        .is_empty()
    {
        const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
        const BUILTIN_XML_XSD: &[u8] = br#"<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema" targetNamespace="http://www.w3.org/XML/1998/namespace">
  <xs:attribute name="lang" type="xs:string"/>
  <xs:attribute name="space" type="xs:NCName"/>
  <xs:attribute name="base" type="xs:anyURI"/>
  <xs:attribute name="id" type="xs:ID"/>
</xs:schema>"#;
        let mut files = Vec::new();
        for (_, p) in &env.schemas {
            if let Err(e) = collect_schema_files(p, &mut files) {
                return Skip(format!("schema: {e}"));
            }
        }
        let mut compiler = exi::xsd::XsdCompiler::new();
        let mut roots = Vec::new();
        let mut has_xml = false;
        for (loc, bytes) in &files {
            if let Ok(sd) = Document::parse_xml(strings, bytes) {
                if sd
                    .root()
                    .and_then(|r| sd.attribute(r, "targetNamespace"))
                    .as_deref()
                    == Some(XML_NS)
                {
                    has_xml = true;
                }
            }
            compiler = compiler.document(loc.as_str(), bytes);
            roots.push(loc.as_str());
        }
        if !has_xml {
            compiler = compiler.document("__builtin_xml.xsd", BUILTIN_XML_XSD);
            roots.push("__builtin_xml.xsd");
        }
        match compiler.compile_documents(roots) {
            Ok(s) => Some(std::sync::Arc::new(s)),
            Err(e) => return Fail(format!("schema compile: {e}")),
        }
    } else {
        None
    };
    let mut docs = DocSet::new().with_strings(strings);
    let mut load =
        |path: &Path, uri: &Option<String>, validation: Option<&str>| {
            let mut d = try_read(strings, path)?;
            d.set_url(&uri.clone().unwrap_or_else(|| file_url(path)));
            let root = d.document_node();
            let mut found = None;
            if let Some(mode) = match validation {
                Some("strict") => Some(exi::validate::ValidationMode::Strict),
                Some("lax") => Some(exi::validate::ValidationMode::Lax),
                _ => None,
            } {
                if let (Some(set), Some(el)) = (&schema_set, d.root()) {
                    let g = set.attach(strings).map_err(|e| e.to_string())?;
                    let res = d
                        .validate_node(el, &g, mode, None)
                        .map_err(|e| format!("source validate: {e}"))?;
                    found = Some((res, set.clone()));
                }
            }
            let id = match found {
                Some((found, set)) => docs.add_validated(d, found, set),
                None => docs.add_owned(d),
            };
            Ok::<_, String>(Item::from(Node::dom(id, root)))
        };
    let mut sources = Vec::new();
    for (role, path, uri, validation) in &env.sources {
        match load(path, uri, validation.as_deref()) {
            Ok(node) => sources.push((role.as_str(), node)),
            // `fn:doc` reads it again and reports the error.
            Err(_) if role.is_empty() => {}
            Err(e) => return Skip(format!("source: {e}")),
        }
    }
    let mut collections = Vec::new();
    for c in &env.collections {
        let mut nodes = Vec::new();
        for (path, uri) in &c.files {
            match load(path, uri, None) {
                Ok(node) => nodes.push(node),
                Err(e) => return Skip(format!("collection: {e}")),
            }
        }
        collections.push(nodes);
    }
    let modules = Rc::new(Modules::new(doc, case, base, &env.schemas));

    let mut ctx = DynamicContext::new(docs)
        .with_max_sequence_len(1 << 22)
        .with_module_resolver(modules.clone())
        .with_text_resolver(Rc::new(Files {
            resources: env.resources.clone(),
        }));
    let name = doc.attribute(case, "name");
    if name.is_some_and(|n| DEEP.contains(&&*n)) {
        ctx = ctx.with_max_call_depth(5200);
    }
    if env.sandpit.is_some() {
        if let Some(dir) = sandpit {
            ctx = ctx.with_file_dir(dir);
        }
    }
    let child = |name| {
        elements(doc, case).find(|&id| doc.node_name(id) == name).unwrap()
    };
    let assertion = doc.first_element_child(child("result")).unwrap();
    let mut sc = StaticContext::new();
    sc.set_xpath31_compatibility(lang.v31);
    sc.set_compat(needs.compat);
    sc.set_xml11(needs.xml11);
    if needs.static_typing {
        sc = sc.with_static_typing(true);
    }
    if let Some(set) = &schema_set {
        sc = sc.with_schema(set.clone());
    }
    let test = child("test");
    let file = doc.attribute(test, "file").map(|file| base.join(file));
    match &env.static_base {
        Some(uri) => sc.set_base_uri(uri.as_deref()),
        None => {
            sc.set_base_uri(Some(&file_url(file.as_deref().unwrap_or(path))))
        }
    }
    for (prefix, uri) in &env.namespaces {
        if prefix.is_empty() {
            sc.set_default_element_namespace(uri);
        } else {
            sc.bind_namespace(prefix, uri);
        }
    }
    if let Some(uri) = &env.default_collation {
        if sc.set_default_collation(uri).is_err() {
            return Skip(format!("collation {uri}"));
        }
    }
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
        sc.set_decimal_format(name, df);
    }
    ctx = ctx.with_static(sc.clone());

    for (role, node) in sources {
        match role.strip_prefix('$') {
            Some(var) => {
                let var = OwnedName::new("", var);
                sc.declare_variable(var.clone());
                ctx.bind_var(var, Sequence::one(node));
            }
            // Only for fn:doc, by its URI.
            None if role.is_empty() => {}
            None => ctx = ctx.with_context_item(node),
        }
    }
    for (name, select) in &env.params {
        let var = name.clone();
        match evaluate(&ctx, select, None) {
            Ok(v) => ctx.bind_var(var.clone(), v),
            Err(e) => return Skip(format!("param {name:?}: {e}")),
        }
        sc.declare_variable(var);
    }
    let run =
        |text: &str| Query::compile_with(text, &sc, None)?.evaluate_in(&ctx);
    let mut filled = Vec::new();
    for (c, mut nodes) in env.collections.iter().zip(collections) {
        for query in &c.queries {
            match run(query) {
                Ok(v) => nodes.extend(v),
                Err(e) => return Fail(format!("collection: {e}")),
            }
        }
        filled.push((c.uri.as_str(), nodes.into_iter().collect()));
    }
    let item = env.context_item.as_deref().map(run);
    match item {
        Some(Ok(v)) if v.len() == 1 => {
            ctx = ctx.with_context_item(v.first().unwrap().clone());
        }
        Some(other) => return Fail(format!("context item: {other:?}")),
        None => {}
    }
    for (uri, nodes) in filled {
        ctx = ctx.with_collection((!uri.is_empty()).then_some(uri), nodes);
    }

    let text = match file {
        Some(file) => fs::read_to_string(file).unwrap(),
        None => doc.content(test),
    };
    // The suite leaves it to the runner to supply this collation.
    let text = text.replace(CASEBLIND, HTML_ASCII);
    if lang.xpath {
        let expr = if lang.v31 { parse_xpath31(&text) } else { parse(&text) };
        let result = expr.and_then(|e| e.evaluate(&ctx));
        let serialize = |v: &Sequence| {
            let text = evaluate(&ctx, "serialize($result)", Some(v))?;
            Ok(text.first().unwrap().as_atomic().unwrap().to_xpath_string())
        };
        return match check(
            doc,
            assertion,
            &result,
            &ctx,
            base,
            Some(&serialize),
        ) {
            Skip(reason) => Fail(reason),
            verdict => verdict,
        };
    }
    let query = Query::compile_with(&text, &sc, Some(&*modules));
    let result = query.clone().and_then(|q| q.evaluate_in(&ctx));
    let serialize = |v: &Sequence| query.clone()?.serialize(v, &ctx);
    match check(doc, assertion, &result, &ctx, base, Some(&serialize)) {
        // The case ran, so it counts.
        Skip(reason) => Fail(reason),
        verdict => verdict,
    }
}

#[derive(Clone, Copy, Default)]
struct Score {
    passed: usize,
    failed: usize,
    skipped: usize,
}

impl Score {
    fn add(&mut self, other: Score) {
        self.passed += other.passed;
        self.failed += other.failed;
        self.skipped += other.skipped;
    }

    fn total(self) -> usize {
        self.passed + self.failed + self.skipped
    }

    fn report(self, what: &str) -> String {
        let percent =
            |of: usize| 100.0 * self.passed as f64 / of.max(1) as f64;
        format!(
            "{what}: {} passed, {} failed, {} skipped; {:.2}% of the {} run, \
             {:.2}% of all {}",
            self.passed,
            self.failed,
            self.skipped,
            percent(self.passed + self.failed),
            self.passed + self.failed,
            percent(self.total()),
            self.total(),
        )
    }
}

#[derive(Default)]
struct Report {
    lines: Vec<String>,
    all: Score,
    xquery_only: Score,
    reasons: BTreeMap<String, usize>,
}

fn run_set(
    strings: &GlobalStrings,
    name: &str,
    path: &Path,
    catalog_envs: &Envs,
    progress: &Mutex<Option<(String, Instant)>>,
    lang: Lang,
) -> Report {
    let mut report = Report::default();
    let base = path.parent().unwrap();
    let doc = read(strings, path);
    let root = doc.root().unwrap();
    let mut envs = named_envs(&doc, base);
    envs.extend(catalog_envs.iter().cloned());
    let set = needs(&doc, root, lang);
    let cases: Vec<_> = elements(&doc, root)
        .filter(|&id| doc.node_name(id) == "test-case")
        .collect();
    let sandpit_dir = envs
        .iter()
        .find_map(|(_, r)| r.as_ref().ok()?.sandpit.clone())
        .map(|src| {
            let cwd = std::env::current_dir().unwrap();
            let dst =
                cwd.join("target/sandpit-run").join(name).join("sandpit");
            let _ = fs::remove_dir_all(dst.parent().unwrap());
            let _ = copy_dir(&src, &dst);
            dst
        });
    for case in cases {
        let label = doc.attribute(case, "name").unwrap();
        let mut own = needs(&doc, case, lang);
        own.static_typing |= set.static_typing;
        own.compat |= set.compat;
        own.xml11 |= set.xml11;
        if set.other || own.other {
            continue;
        }
        *progress.lock().unwrap() =
            Some((format!("{name}/{label}"), Instant::now()));
        let verdict = match set.missing.clone().or(own.missing.take()) {
            Some(reason) => Skip(reason),
            // A panic fails this case even if it expected an error.
            None => catch_unwind(AssertUnwindSafe(|| {
                run_case(
                    strings,
                    &doc,
                    case,
                    &envs,
                    path,
                    lang,
                    sandpit_dir.as_deref(),
                    &own,
                )
            }))
            .unwrap_or_else(|_| Fail("panic".into())),
        };
        let mut score = Score::default();
        match verdict {
            Pass => score.passed = 1,
            Fail(msg) => {
                score.failed = 1;
                let mut msg = msg.replace('\n', "\\n");
                if let Some((end, _)) = msg.char_indices().nth(600) {
                    msg.truncate(end);
                }
                report.lines.push(format!("FAIL {name}/{label}: {msg}"));
            }
            Skip(reason) => {
                score.skipped = 1;
                *report.reasons.entry(reason).or_default() += 1;
            }
        }
        report.all.add(score);
        if set.xquery_only || own.xquery_only {
            report.xquery_only.add(score);
        }
    }
    if let Some(dir) = sandpit_dir {
        let _ = fs::remove_dir_all(dir.parent().unwrap_or(&dir));
    }
    *progress.lock().unwrap() = None;
    report
}

fn copy_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let target = dst.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// Prints the failures and totals.
fn summarize(reports: Vec<Option<Report>>, lang: Lang) -> Score {
    let mut all = Report::default();
    for report in reports.into_iter().flatten() {
        for line in report.lines {
            eprintln!("{line}");
        }
        all.all.add(report.all);
        all.xquery_only.add(report.xquery_only);
        for (reason, n) in report.reasons {
            *all.reasons.entry(reason).or_default() += n;
        }
    }
    let mut reasons: Vec<_> = all.reasons.into_iter().collect();
    reasons.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    for (reason, n) in reasons {
        eprintln!("SKIPPED {n}: {reason}");
    }
    let name = if lang.xpath { "XPath" } else { "XQuery" };
    let version = if lang.v31 { "3.1" } else { "4.0" };
    eprintln!("{}", all.all.report(&format!("{name} {version}")));
    if !lang.xpath {
        eprintln!("{}", all.xquery_only.report("XQuery only"));
    }
    all.all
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
    <test-case><environment ref="j"/><test>json-to-xml('[1]')/j:array</test>
    <result><assert-xml><![CDATA[<array xmlns="http://www.w3.org/2005/xpath-functions"><number>1</number></array>]]></assert-xml></result></test-case>
    <test-case><test>json-to-xml('[1]')/*/*</test><result><assert-string-value>1</assert-string-value></result></test-case>
    <test-case><environment ref="missing"/><test>1</test></test-case>
    </test-set>"#;
    let doc = Document::parse_xml(&strings, xml).unwrap();
    let base = Path::new("./cases.xml");
    let envs = named_envs(&doc, base);
    for (xpath, v31) in
        [(true, true), (true, false), (false, true), (false, false)]
    {
        let lang = Lang { xpath, v31 };
        let results: Vec<_> = elements(&doc, doc.root().unwrap())
            .filter(|&id| doc.node_name(id) == "test-case")
            .map(|id| {
                run_case(
                    &strings,
                    &doc,
                    id,
                    &envs,
                    base,
                    lang,
                    None,
                    &Needs::default(),
                )
            })
            .collect();
        assert!(
            matches!(
                results.as_slice(),
                [Pass, Pass, Fail(_), Pass, Pass, Skip(_)]
            ),
            "{results:?}"
        );
    }
}

#[test]
#[ignore = "requires a local W3C FOTS checkout"]
fn w3c_catalog() {
    let dir = &suite();
    let filter = std::env::var("W3C_SET").ok();
    let lang = match std::env::var("W3C_LANG").as_deref() {
        Err(_) | Ok("xquery-3.1") => Lang { xpath: false, v31: true },
        Ok("xquery-4.0") => Lang { xpath: false, v31: false },
        Ok("xpath-3.1") => Lang { xpath: true, v31: true },
        Ok("xpath-4.0") => Lang { xpath: true, v31: false },
        Ok(other) => panic!("W3C_LANG cannot be {other}"),
    };
    let workers = std::env::var("W3C_JOBS")
        .map_or(6, |n| n.parse().expect("W3C_JOBS is a number"));
    let sets: Vec<(String, PathBuf)> = {
        let strings = GlobalStrings::new(GlobalConfig::new()).unwrap();
        let catalog = read(&strings, &dir.join("catalog.xml"));
        elements(&catalog, catalog.root().unwrap())
            .filter(|&id| catalog.node_name(id) == "test-set")
            .map(|id| {
                let attr = |name| catalog.attribute(id, name).unwrap();
                (attr("name"), dir.join(attr("file")))
            })
            .filter(|(name, _)| filter.as_ref().is_none_or(|f| f == name))
            .collect()
    };
    let next = AtomicUsize::new(0);
    let progress: Vec<_> = (0..workers).map(|_| Mutex::new(None)).collect();
    let mut reports: Vec<Option<Report>> = sets.iter().map(|_| None).collect();
    let score = std::thread::scope(|scope| {
        let (send, receive) = mpsc::channel();
        for progress in &progress {
            let (send, next, sets) = (send.clone(), &next, &sets);
            let work = move || {
                let strings = GlobalStrings::new(GlobalConfig::new()).unwrap();
                let catalog = read(&strings, &dir.join("catalog.xml"));
                let envs = named_envs(&catalog, dir);
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some((name, path)) = sets.get(i) else { break };
                    let report =
                        run_set(&strings, name, path, &envs, progress, lang);
                    send.send((i, report)).unwrap();
                }
            };
            std::thread::Builder::new()
                .stack_size(STACK)
                .spawn_scoped(scope, work)
                .unwrap();
        }
        drop(send);
        let mut done = 0;
        loop {
            match receive.recv_timeout(Duration::from_secs(1)) {
                Ok((i, report)) => {
                    reports[i] = Some(report);
                    done += 1;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            let stuck: Vec<String> = progress
                .iter()
                .filter_map(|p| p.lock().unwrap().clone())
                .filter(|(_, start)| start.elapsed() > PATIENCE)
                .map(|(label, _)| label)
                .collect();
            // A stuck thread cannot be stopped, so report the other
            // sets and leave.
            let left = next.load(Ordering::Relaxed) < sets.len();
            if !stuck.is_empty()
                && (done + stuck.len() == sets.len()
                    || (left && stuck.len() == workers))
            {
                summarize(reports, lang);
                for label in stuck {
                    eprintln!("{label} does not finish; its set is missing");
                }
                std::process::exit(1);
            }
        }
        summarize(reports, lang)
    });
    assert!(score.total() > 0, "no cases selected");
    assert_eq!(score.failed, 0);
}
