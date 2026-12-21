// W3C XQuery catalog runner. See README.md for the external suite.
//
// It reports two numbers. The first covers every case that applies to
// XQuery 3.1, most of which are plain XPath. The second covers the
// cases that only XQuery can run. A case is skipped only when it needs
// an optional feature exege does not have.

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
use exege::xpath::{DecimalFormat, DynamicContext, StaticContext};
use exege::xquery::{ModuleResolver, ModuleSource, Query};
use exi::OwnedName;
use exi::dom::{Document, NodeId};
use exi::strings::{GlobalConfig, GlobalStrings};
use fots::*;

/// The threads that run test sets, and the stack each one has. Deep
/// recursion is slow to overflow in an unoptimized build.
const STACK: usize = 4 << 30;

const CASEBLIND: &str =
    "http://www.w3.org/2010/09/qt-fots-catalog/collation/caseblind";
const HTML_ASCII: &str = "http://www.w3.org/2005/xpath-functions/collation/html-ascii-case-insensitive";

/// Cases that change a large map once per key, which copies the map
/// each time. They count as failures.
const TOO_SLOW: [&str; 2] =
    ["op-same-key/same-key-023", "op-same-key/same-key-024"];

/// How long one case may take.
const PATIENCE: Duration = Duration::from_secs(40);

/// Why a case or set does not run.
#[derive(Clone, Default)]
struct Needs {
    /// It is for another language.
    other: bool,
    /// XPath cannot run it.
    xquery_only: bool,
    /// The optional feature that is missing.
    missing: Option<String>,
}

fn needs(doc: &Document<'_>, parent: NodeId) -> Needs {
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
                out.other |=
                    any(&["XQ10+", "XQ30+", "XQ31+", "XQ31"]) != wanted;
                out.xquery_only |= !value.contains("XP");
                continue;
            }
            "xml-version" => any(&["1.0", "1.0:5+"]),
            "language" | "default-language" => value == "en",
            "feature" => {
                any(&[
                    "higherOrderFunctions",
                    "moduleImport",
                    "serialization",
                    "fn-load-xquery-module",
                    "collection-stability",
                ]) || cfg!(feature = "xslt")
                    && any(&["fn-transform-XSLT", "fn-transform-XSLT30"])
            }
            _ => false,
        };
        if have != wanted && out.missing.is_none() {
            let not = if wanted { "" } else { "no " };
            out.missing = Some(format!("{not}{kind} {value}"));
        }
    }
    out
}

/// The modules a case supplies, by namespace and location.
struct Modules(Vec<(String, String, PathBuf)>);

impl ModuleResolver for Modules {
    fn modules(
        &self,
        uri: &str,
        hints: &[String],
    ) -> exege::Result<Vec<ModuleSource>> {
        let all: Vec<_> = self.0.iter().filter(|(u, _, _)| u == uri).collect();
        let hinted: Vec<_> = all
            .iter()
            .copied()
            .filter(|(_, location, _)| hints.contains(location))
            .collect();
        let found = if hinted.is_empty() { all } else { hinted };
        Ok(found
            .into_iter()
            .map(|(_, location, path)| ModuleSource {
                location: Some(location.as_str().into()),
                text: fs::read_to_string(path).unwrap().into(),
            })
            .collect())
    }
}

fn run_case(
    strings: &GlobalStrings,
    doc: &Document<'_>,
    case: NodeId,
    envs: &Envs,
    path: &Path,
) -> Verdict {
    let base = path.parent().unwrap();
    let env = match case_env(doc, case, envs, base) {
        Ok(env) => env,
        Err(reason) => return Skip(reason),
    };
    let mut docs = DocSet::new().with_strings(strings);
    let mut load = |path: &Path, uri: &Option<String>| {
        let mut d = try_read(strings, path)?;
        d.set_url(&uri.clone().unwrap_or_else(|| file_url(path)));
        let root = d.document_node();
        Ok::<_, String>(Item::from(Node::dom(docs.add_owned(d), root)))
    };
    let mut sources = Vec::new();
    for (role, path, uri) in &env.sources {
        match load(path, uri) {
            Ok(node) => sources.push((role.as_str(), node)),
            Err(e) => return Skip(format!("source: {e}")),
        }
    }
    let mut collections = Vec::new();
    for c in &env.collections {
        let mut nodes = Vec::new();
        for (path, uri) in &c.files {
            match load(path, uri) {
                Ok(node) => nodes.push(node),
                Err(e) => return Skip(format!("collection: {e}")),
            }
        }
        collections.push(nodes);
    }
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
        })
        .collect();
    let modules = Rc::new(Modules(modules));

    let mut ctx = DynamicContext::new(docs)
        .with_max_sequence_len(1 << 20)
        .with_max_call_depth(5200)
        .with_module_resolver(modules.clone())
        .with_text_resolver(Rc::new(Files {
            resources: env.resources.clone(),
        }));
    let child = |name| {
        elements(doc, case).find(|&id| doc.node_name(id) == name).unwrap()
    };
    let assertion = doc.first_element_child(child("result")).unwrap();
    let mut sc = StaticContext::new();
    sc.set_xpath31_compatibility(true);
    match &env.static_base {
        Some(uri) => sc.set_base_uri(uri.as_deref()),
        None => sc.set_base_uri(Some(&file_url(path))),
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

    let test = child("test");
    let text = match doc.attribute(test, "file") {
        Some(file) => fs::read_to_string(base.join(file)).unwrap(),
        None => doc.content(test),
    };
    // The suite leaves it to the runner to supply this collation.
    let text = text.replace(CASEBLIND, HTML_ASCII);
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
) -> Report {
    let mut report = Report::default();
    let base = path.parent().unwrap();
    let doc = read(strings, path);
    let root = doc.root().unwrap();
    let mut envs = named_envs(&doc, base);
    envs.extend(catalog_envs.iter().cloned());
    let set = needs(&doc, root);
    let cases =
        elements(&doc, root).filter(|&id| doc.node_name(id) == "test-case");
    for case in cases {
        let label = doc.attribute(case, "name").unwrap();
        let own = needs(&doc, case);
        if set.other || own.other {
            continue;
        }
        *progress.lock().unwrap() =
            Some((format!("{name}/{label}"), Instant::now()));
        let slow = TOO_SLOW.contains(&&*format!("{name}/{label}"));
        let verdict = match set.missing.clone().or(own.missing) {
            Some(reason) => Skip(reason),
            None if slow => Fail("too slow to run".into()),
            // A panic fails this case even if it expected an error.
            None => catch_unwind(AssertUnwindSafe(|| {
                run_case(strings, &doc, case, &envs, path)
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
    *progress.lock().unwrap() = None;
    report
}

/// Prints the failures and totals.
fn summarize(reports: Vec<Option<Report>>) -> Score {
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
    eprintln!("{}", all.all.report("XQuery 3.1"));
    eprintln!("{}", all.xquery_only.report("XQuery only"));
    all.all
}

#[test]
#[ignore = "requires a local W3C FOTS checkout"]
fn w3c_catalog() {
    let dir = std::env::var("W3C_TESTS")
        .unwrap_or_else(|_| "target/w3c-tests".into());
    let dir = Path::new(&dir);
    let filter = std::env::var("W3C_SET").ok();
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
                        run_set(&strings, name, path, &envs, progress);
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
                summarize(reports);
                for label in stuck {
                    eprintln!("{label} does not finish; its set is missing");
                }
                std::process::exit(1);
            }
        }
        summarize(reports)
    });
    assert!(score.total() > 0, "no cases selected");
    assert_eq!(score.failed, 0);
}
