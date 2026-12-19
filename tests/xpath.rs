// tests/xpath.rs
//
// Integration tests for exege::xpath over exi::dom::Document
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.

use exi::OwnedValue;
use exi::dom::Document;
use exi::strings::{GlobalConfig, GlobalStrings};

use exege::ErrorCode;
use exege::xdm::{Atomic, AtomizationMode, DocSet};
use exege::xpath::{DynamicContext, StaticContext, evaluate, parse};

fn pool() -> GlobalStrings {
    GlobalStrings::new(GlobalConfig::new()).expect("GlobalStrings")
}

fn eval_str(expr: &str, doc: &Document<'_>) -> String {
    let seq = evaluate(expr, doc).unwrap_or_else(|e| panic!("{expr}: {e}"));
    let ctx = DynamicContext::from_doc(doc);
    let _ = ctx;
    seq.iter()
        .map(|i| match i {
            exege::xdm::Item::Atomic(a) => a.to_xpath_string(),
            exege::xdm::Item::Node(n) => {
                exege::xdm::TreeView::new(doc).node_string_value(n).unwrap()
            }
            _ => String::new(),
        })
        .collect::<Vec<_>>()
        .join(",")
}

#[test]
fn paths_axes_kind_tests_and_comments() {
    let strings = pool();
    let xml = br#"<root><!--note--><?pi ok?><a id="1"><x>one</x></a><b id="2"><x>two</x></b><c id="3">three</c></root>"#;
    let doc = Document::parse_xml(&strings, xml).unwrap();

    assert_eq!(eval_str("(: outer (: inner :) :) /root/a/x", &doc), "one");
    assert_eq!(eval_str("//x", &doc), "one,two");
    assert_eq!(eval_str("/root/b/@id", &doc), "2");
    assert_eq!(eval_str("/root/b/x/../../c", &doc), "three");
    assert_eq!(eval_str("/root/comment()", &doc), "note");
    assert_eq!(eval_str("/root/processing-instruction('pi')", &doc), "ok");
    assert_eq!(eval_str("/root/processing-instruction('no')", &doc), "");
    assert_eq!(eval_str("count(/root/node())", &doc), "5");
    assert_eq!(eval_str("count(/root/element())", &doc), "3");
    assert_eq!(eval_str("count(/root/attribute::*)", &doc), "0");
    assert_eq!(eval_str("count(/root/*/@*)", &doc), "3");
    assert_eq!(eval_str("count(/root/c/text())", &doc), "1");
    assert_eq!(eval_str("count(/root/a/following-sibling::*)", &doc), "2");
    assert_eq!(eval_str("count(/root/c/preceding-sibling::*)", &doc), "2");
    assert_eq!(eval_str("/root/c/preceding-sibling::*[1]/@id", &doc), "2");
    assert_eq!(eval_str("/root/b/x/ancestor::*[1]/@id", &doc), "2");
    assert_eq!(eval_str("count(/root/b/x/ancestor-or-self::*)", &doc), "3");
    assert_eq!(eval_str("count(/root/a/following::*)", &doc), "3");
    assert_eq!(eval_str("count(/root/c/preceding::*)", &doc), "4");
    assert_eq!(eval_str("/root/b/self::b/@id", &doc), "2");
    assert_eq!(
        eval_str("count(/root/namespace::*)", &doc),
        "1" // implicit `xml`
    );
}

#[test]
fn namespaces_braced_qnames_and_wildcards() {
    let strings = pool();
    let xml = br#"<root xmlns="urn:def" xmlns:a="urn:a" xmlns:b="urn:b"><item>d</item><a:item>a</a:item><b:other>b</b:other></root>"#;
    let doc = Document::parse_xml(&strings, xml).unwrap();

    let mut sc = StaticContext::new();
    sc.set_default_element_namespace("urn:def");
    sc.bind_namespace("nsA", "urn:a");
    let ctx = DynamicContext::from_doc(&doc).with_static(sc);

    let r = parse("/root/item").unwrap().evaluate(&ctx).unwrap();
    assert_eq!(r.len(), 1);
    let a = parse("/root/nsA:item").unwrap().evaluate(&ctx).unwrap();
    assert_eq!(a.len(), 1);
    let any_item = parse("/root/*:item").unwrap().evaluate(&ctx).unwrap();
    assert_eq!(any_item.len(), 2);
    let ns_a_star = parse("/root/nsA:*").unwrap().evaluate(&ctx).unwrap();
    assert_eq!(ns_a_star.len(), 1);
    let braced = parse("/root/Q{urn:b}other").unwrap().evaluate(&ctx).unwrap();
    assert_eq!(braced.len(), 1);
    let braced_star =
        parse("/root/Q{urn:b}*").unwrap().evaluate(&ctx).unwrap();
    assert_eq!(braced_star.len(), 1);
}

#[test]
fn untyped_vs_typed_atomization_on_exi_values() {
    let strings = pool();
    let mut doc = Document::new(&strings);
    let root = doc.new_element("item").unwrap();
    doc.set_root(root).unwrap();
    doc.set_attribute_value(root, "count", OwnedValue::Int(3)).unwrap();

    // Default Untyped mode: both string and numeric comparisons
    // succeed.
    assert_eq!(eval_str("/item/@count = '3'", &doc), "true");
    assert_eq!(eval_str("/item/@count + 1 = 4", &doc), "true");

    // Typed mode: numeric works, comparing xs:integer to xs:string is
    // XPTY0004.
    let typed_ctx = DynamicContext::from_doc(&doc)
        .with_atomization(AtomizationMode::Typed);
    assert_eq!(
        parse("/item/@count + 1 = 4")
            .unwrap()
            .evaluate(&typed_ctx)
            .unwrap()
            .first()
            .unwrap()
            .as_atomic(),
        Some(&Atomic::boolean(true))
    );
    assert_eq!(
        parse("/item/@count = '3'")
            .unwrap()
            .evaluate(&typed_ctx)
            .unwrap_err()
            .code(),
        ErrorCode::Xpty0004
    );
}

#[test]
fn operators_flwor_quantifiers_and_node_sets() {
    let strings = pool();
    let xml = br#"<r><n>1</n><n>2</n><n>3</n><n>4</n></r>"#;
    let doc = Document::parse_xml(&strings, xml).unwrap();

    assert_eq!(eval_str("1 + 2 * 3", &doc), "7");
    assert_eq!(eval_str("(1 + 2) * 3", &doc), "9");
    assert_eq!(eval_str("7 idiv 2", &doc), "3");
    assert_eq!(eval_str("7 mod 4", &doc), "3");
    assert_eq!(eval_str("10 div 4", &doc), "2.5");
    assert_eq!(eval_str("'a' || '-' || 'b'", &doc), "a-b");
    assert_eq!(eval_str("1 to 4", &doc), "1,2,3,4");
    assert_eq!(eval_str("(1, 2, 3) ! (. * .)", &doc), "1,4,9");
    assert_eq!(
        eval_str("'  hi  ' => normalize-space() => upper-case()", &doc),
        "HI"
    );
    assert_eq!(eval_str("if (1 eq 1) then 'yes' else 'no'", &doc), "yes");
    assert_eq!(
        eval_str("let $x := 5, $y := $x * 2 return $y + 1", &doc),
        "11"
    );
    assert_eq!(eval_str("for $i in 1 to 3 return $i * 10", &doc), "10,20,30");
    assert_eq!(eval_str("some $n in /r/n satisfies $n > 3", &doc), "true");
    assert_eq!(eval_str("every $n in /r/n satisfies $n > 0", &doc), "true");
    assert_eq!(eval_str("every $n in /r/n satisfies $n > 2", &doc), "false");

    // Node comparisons and set operators.
    assert_eq!(eval_str("/r/n[1] is /r/n[1]", &doc), "true");
    assert_eq!(eval_str("/r/n[1] << /r/n[2]", &doc), "true");
    assert_eq!(eval_str("/r/n[3] >> /r/n[1]", &doc), "true");
    assert_eq!(eval_str("count(/r/n[1] | /r/n[3] | /r/n[1])", &doc), "2");
    assert_eq!(
        eval_str(
            "count((/r/n[1] | /r/n[2]) intersect (/r/n[2] | /r/n[3]))",
            &doc
        ),
        "1"
    );
    assert_eq!(eval_str("/r/n except /r/n[. < 3]", &doc), "3,4");
    assert_eq!(eval_str("() eq 1", &doc), "");
}

#[test]
fn core_functions_and_unicode() {
    let strings = pool();
    let doc = Document::new(&strings);

    assert_eq!(eval_str("string-length('héllo')", &doc), "5");
    assert_eq!(eval_str("substring('héllo', 2, 3)", &doc), "éll");
    assert_eq!(eval_str("substring-before('a:b:c', ':')", &doc), "a");
    assert_eq!(eval_str("substring-after('a:b:c', ':')", &doc), "b:c");
    assert_eq!(eval_str("contains('abc', 'b')", &doc), "true");
    assert_eq!(eval_str("starts-with('abc', 'ab')", &doc), "true");
    assert_eq!(eval_str("ends-with('abc', 'bc')", &doc), "true");
    assert_eq!(eval_str("translate('bar', 'abc', 'ABC')", &doc), "BAr");
    assert_eq!(eval_str("string-join(('a', 'b', 'c'), '-')", &doc), "a-b-c");
    assert_eq!(eval_str("concat('x', 'y', 'z')", &doc), "xyz");
    assert_eq!(eval_str("normalize-space('  a\t\nb  ')", &doc), "a b");
    assert_eq!(eval_str("round(-1.5)", &doc), "-1");
    assert_eq!(eval_str("round(1.5)", &doc), "2");
    assert_eq!(eval_str("floor(-1.2)", &doc), "-2");
    assert_eq!(eval_str("ceiling(-1.2)", &doc), "-1");
    assert_eq!(eval_str("abs(-3.5)", &doc), "3.5");
    assert_eq!(eval_str("sum((1, 2, 3, 4))", &doc), "10");
    assert_eq!(eval_str("min((5, 2, 9))", &doc), "2");
    assert_eq!(eval_str("max((5, 2, 9))", &doc), "9");
    assert_eq!(eval_str("reverse((1, 2, 3))", &doc), "3,2,1");
    assert_eq!(eval_str("subsequence((10, 20, 30, 40), 2, 2)", &doc), "20,30");
    assert_eq!(eval_str("head((7, 8, 9))", &doc), "7");
    assert_eq!(eval_str("tail((7, 8, 9))", &doc), "8,9");
    assert_eq!(eval_str("empty(())", &doc), "true");
    assert_eq!(eval_str("exists(1)", &doc), "true");
    assert_eq!(eval_str("not(false())", &doc), "true");
    assert_eq!(eval_str("boolean('x')", &doc), "true");
    assert_eq!(eval_str("xs:integer('42')", &doc), "42");
    assert_eq!(eval_str("xs:boolean('1')", &doc), "true");
    assert_eq!(eval_str("xs:decimal('3.50')", &doc), "3.5");
}

#[test]
fn xpath_error_codes() {
    let strings = pool();
    let doc = Document::new(&strings);
    let empty_ctx = DynamicContext::new(DocSet::new());

    assert_eq!(parse("(: unclosed").unwrap_err().code(), ErrorCode::Xpst0003);
    assert_eq!(parse("1 +").unwrap_err().code(), ErrorCode::Xpst0003);
    assert_eq!(
        evaluate("$missing", &doc).unwrap_err().code(),
        ErrorCode::Xpst0008
    );
    assert_eq!(
        evaluate("no-such-fn()", &doc).unwrap_err().code(),
        ErrorCode::Xpst0017
    );
    assert_eq!(
        evaluate("unk:fn()", &doc).unwrap_err().code(),
        ErrorCode::Xpst0081
    );
    assert_eq!(
        parse(".").unwrap().evaluate(&empty_ctx).unwrap_err().code(),
        ErrorCode::Xpdy0002
    );
    assert_eq!(
        evaluate("1 idiv 0", &doc).unwrap_err().code(),
        ErrorCode::Foar0001
    );
}

#[test]
fn maps_arrays_and_lookup() {
    let strings = pool();
    let doc = Document::new(&strings);

    assert_eq!(eval_str("map { 'a': 1, 'b': 2 }?a", &doc), "1");
    assert_eq!(eval_str("map:size(map { 'a': 1, 'b': 2 })", &doc), "2");
    assert_eq!(eval_str("map:contains(map { 'a': 1 }, 'a')", &doc), "true");
    assert_eq!(eval_str("map:get(map:put(map {}, 'x', 9), 'x')", &doc), "9");
    assert_eq!(
        eval_str("map:size(map:remove(map { 'a': 1, 'b': 2 }, 'a'))", &doc),
        "1"
    );
    assert_eq!(
        eval_str(
            "map:size(map:merge((map { 'a': 1 }, map { 'b': 2 })))",
            &doc
        ),
        "2"
    );
    assert_eq!(eval_str("[1, (2, 3)] => array:size()", &doc), "2");
    assert_eq!(eval_str("array { 1 to 3 } => array:size()", &doc), "3");
    assert_eq!(eval_str("[10, 20, 30]?2", &doc), "20");
    assert_eq!(eval_str("array:get([10, 20], 1)", &doc), "10");
    assert_eq!(eval_str("array:flatten([1, [2, 3]])", &doc), "1,2,3");
    assert_eq!(eval_str("array:append([1], 2)?*", &doc), "1,2");
    assert_eq!(
        eval_str("(map { 'n': 'a' }, map { 'n': 'b' }) ! ?n", &doc),
        "a,b"
    );
    assert_eq!(eval_str("map { 'items': [100, 200] }?items?2", &doc), "200");
    assert_eq!(
        evaluate("[1, 2]?5", &doc).unwrap_err().code(),
        ErrorCode::Foay0001
    );
}
