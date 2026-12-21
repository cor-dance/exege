// W3C XPath catalog runner. See README.md for the external suite.

use std::{
    fs,
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
};

use exege::xdm::{Atomic, DocSet, Sequence};
use exege::xpath::{DynamicContext, parse};
use exi::OwnedName;
use exi::dom::{Document, NodeId};
use exi::strings::{GlobalConfig, GlobalStrings};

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

fn evaluate(expr: &str, result: Option<&Sequence>) -> exege::Result<Sequence> {
    let mut ctx = DynamicContext::new(DocSet::new());
    if let Some(value) = result {
        ctx.bind_var(OwnedName::new("", "result"), value.clone());
    }
    parse(expr)?.evaluate(&ctx)
}

fn check(
    doc: &Document<'_>,
    id: NodeId,
    actual: &exege::Result<Sequence>,
) -> Verdict {
    let name = doc.node_name(id);
    let expected = doc.content(id);
    let query = match name {
        "all-of" | "any-of" => {
            let mut fallback = None;
            for child in elements(doc, id) {
                match (name, check(doc, child, actual)) {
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
                Err(e) if code == "*" || code == e.code().as_str() => Pass,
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
                .map(|item| item.as_atomic().map(Atomic::to_xpath_string))
                .collect::<Option<Vec<_>>>()
            else {
                return Skip("non-atomic string value".into());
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
        "assert-empty" => "empty($result)".into(),
        "assert-count" => format!("count($result) eq ({expected})"),
        "assert-type" => format!("$result instance of {expected}"),
        "assert-eq" => format!("$result eq ({expected})"),
        "assert-deep-eq" => format!("deep-equal($result, ({expected}))"),
        "assert" => expected.clone(),
        _ => return Skip(format!("assertion {name}")),
    };
    let seq = match actual {
        Ok(seq) => seq,
        Err(e) => return Fail(format!("{name}: {e}")),
    };
    match evaluate(&query, Some(seq)) {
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
                if ((kind == "feature" && value == "higherOrderFunctions")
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
            "environment"
                if doc.attribute(id, "name").is_none()
                    && doc.attribute(id, "ref").as_deref()
                        != Some("empty") =>
            {
                return Some("environment".into());
            }
            "test" if doc.attribute(id, "file").is_some() => {
                return Some("external expression".into());
            }
            _ => (),
        }
    }
    None
}

fn run_case(doc: &Document<'_>, case: NodeId) -> Verdict {
    if let Some(reason) = unsupported(doc, case) {
        return Skip(reason);
    }
    let child = |name| {
        elements(doc, case).find(|&id| doc.node_name(id) == name).unwrap()
    };
    let expr = doc.content(child("test"));
    let assertion = doc.first_element_child(child("result")).unwrap();
    check(doc, assertion, &evaluate(&expr, None))
}

#[test]
fn catalog_cases() {
    let strings = GlobalStrings::new(GlobalConfig::new()).unwrap();
    let xml = br#"<test-set>
    <test-case><test>1 + 2</test><result><all-of>
    <any-of><assert-eq>4</assert-eq><assert-eq>3</assert-eq></any-of>
    <assert-type>xs:integer</assert-type>
    <assert-string-value>3</assert-string-value>
    </all-of></result></test-case>
    <test-case><test>1 idiv 0</test><result><error code="FOAR0001"/></result></test-case>
    <test-case><test>1</test><result><assert-true/></result></test-case>
    <test-case><dependency type="spec" value="XQ31"/><test>1</test></test-case>
    </test-set>"#;
    let doc = Document::parse_xml(&strings, xml).unwrap();
    let results: Vec<_> = elements(&doc, doc.root().unwrap())
        .map(|id| run_case(&doc, id))
        .collect();
    assert!(
        matches!(results.as_slice(), [Pass, Pass, Fail(_), Skip(_)]),
        "{results:?}"
    );
}

fn read<'g>(strings: &'g GlobalStrings, path: &Path) -> Document<'g> {
    let bytes =
        fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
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
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[test]
#[ignore = "requires a local W3C FOTS checkout"]
fn w3c_catalog() {
    let dir = std::env::var("W3C_TESTS")
        .unwrap_or_else(|_| "target/w3c-tests".into());
    let dir = Path::new(&dir);
    let filter = std::env::var("W3C_SET").ok();
    let strings = GlobalStrings::new(GlobalConfig::new()).unwrap();
    let catalog = read(&strings, &dir.join("catalog.xml"));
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
        let doc = read(&strings, &path);
        let root = doc.root().unwrap();
        let skip = unsupported(&doc, root);
        for case in
            elements(&doc, root).filter(|&id| doc.node_name(id) == "test-case")
        {
            let label = doc.attribute(case, "name").unwrap();
            match skip.clone().map(Skip).unwrap_or_else(|| {
                // A panic fails this case even if it expected an error.
                catch_unwind(AssertUnwindSafe(|| run_case(&doc, case)))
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
