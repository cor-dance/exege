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
use exege::xpath::{
    DynamicContext, StaticContext, evaluate, parse, parse_nested,
};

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

#[test]
fn functions_closures_partial_and_dynamic_calls() {
    let strings = pool();
    let doc = Document::parse_xml(&strings, br#"<r/>"#).unwrap();

    // Inline functions & lexical closures
    assert_eq!(eval_str("(function($x) { $x * $x })(6)", &doc), "36");
    assert_eq!(
        eval_str(
            "let $k := 10, $add := function($x) { $x + $k } return $add(5)",
            &doc
        ),
        "15"
    );
    // Typed params and return
    assert_eq!(
        eval_str(
            "(function($x as xs:integer) as xs:integer { $x + 1 })(4)",
            &doc
        ),
        "5"
    );
    assert_eq!(
        evaluate(
            "(function($x as xs:integer) as xs:integer { $x + 1 })('bad')",
            &doc
        )
        .unwrap_err()
        .code(),
        ErrorCode::Xpty0004
    );
    assert_eq!(
        evaluate("(function($x) as xs:integer { 'oops' })(1)", &doc)
            .unwrap_err()
            .code(),
        ErrorCode::Xpty0004
    );

    // Named function refs, partial application, dynamic arrow,
    // map/array calls
    assert_eq!(
        eval_str("let $f := fn:upper-case#1 return $f('hi')", &doc),
        "HI"
    );
    assert_eq!(
        eval_str("let $f := xs:integer#1 return $f('42') + 1", &doc),
        "43"
    );
    assert_eq!(
        eval_str("let $p := concat('a', ?) return $p('b')", &doc),
        "ab"
    );
    assert_eq!(
        eval_str(
            "let $sub := function($a, $b) { $a - $b }, $f := $sub(?, 2) return $f(10)",
            &doc
        ),
        "8"
    );
    assert_eq!(
        eval_str(
            "let $dbl := function($x) { $x * 2 } return 7 => $dbl()",
            &doc
        ),
        "14"
    );
    assert_eq!(eval_str("map { 'k': 'v' }('k')", &doc), "v");
    assert_eq!(eval_str("[10, 20, 30](2)", &doc), "20");

    // Function introspection & errors
    assert_eq!(eval_str("function-arity(concat#3)", &doc), "3");
    assert_eq!(eval_str("function-arity(map {})", &doc), "1");
    assert_eq!(
        eval_str("string(function-name(fn:upper-case#1))", &doc),
        "upper-case"
    );
    assert_eq!(
        eval_str("exists(function-name(fn:upper-case#1))", &doc),
        "true"
    );
    assert_eq!(
        eval_str("empty(function-name(function($x) { $x }))", &doc),
        "true"
    );
    assert_eq!(
        evaluate("string(function($x) { $x })", &doc).unwrap_err().code(),
        ErrorCode::Foty0014
    );
    assert_eq!(
        evaluate("data(function($x) { $x })", &doc).unwrap_err().code(),
        ErrorCode::Foty0013
    );
}

#[test]
fn higher_order_functions() {
    let strings = pool();
    let doc = Document::parse_xml(&strings, br#"<r/>"#).unwrap();

    assert_eq!(
        eval_str("for-each(1 to 4, function($x) { $x * $x })", &doc),
        "1,4,9,16"
    );
    assert_eq!(
        eval_str("filter(1 to 6, function($x) { $x mod 2 = 0 })", &doc),
        "2,4,6"
    );
    assert_eq!(
        eval_str("fold-left(1 to 5, 0, function($a, $b) { $a + $b })", &doc),
        "15"
    );
    assert_eq!(
        eval_str(
            "fold-right(('a', 'b', 'c'), '', function($x, $acc) { $x || '-' || $acc })",
            &doc
        ),
        "a-b-c-"
    );
    assert_eq!(
        eval_str(
            "for-each-pair(1 to 3, 10 to 12, function($a, $b) { $a + $b })",
            &doc
        ),
        "11,13,15"
    );
    assert_eq!(eval_str("sort((3, 1, 2))", &doc), "1,2,3");
    assert_eq!(
        eval_str(
            "sort(('bbb', 'a', 'cc'), (), function($s) { string-length($s) })",
            &doc
        ),
        "a,cc,bbb"
    );
    assert_eq!(eval_str("apply(concat#3, ['a', 'b', 'c'])", &doc), "abc");

    // map:* and array:* HOFs
    assert_eq!(
        eval_str(
            "sort(map:for-each(map { 'a': 1, 'b': 2 }, function($k, $v) { $k || $v }))",
            &doc
        ),
        "a1,b2"
    );
    assert_eq!(
        eval_str(
            "map:size(map:filter(map { 'a': 1, 'b': 5 }, function($k, $v) { $v > 2 }))",
            &doc
        ),
        "1"
    );
    assert_eq!(
        eval_str(
            "array:for-each([1, 2, 3], function($x) { $x + 10 })?*",
            &doc
        ),
        "11,12,13"
    );
    assert_eq!(
        eval_str(
            "array:filter([1, 2, 3, 4], function($x) { $x > 2 })?*",
            &doc
        ),
        "3,4"
    );
    assert_eq!(
        eval_str(
            "array:fold-left([1, 2, 3], 0, function($a, $b) { $a + $b })",
            &doc
        ),
        "6"
    );
    assert_eq!(
        eval_str(
            "array:fold-right(['x', 'y'], '', function($x, $acc) { $x || $acc })",
            &doc
        ),
        "xy"
    );
    assert_eq!(eval_str("array:sort([3, 1, 2])?*", &doc), "1,2,3");
    assert_eq!(
        eval_str(
            "array:sort(['zz', 'a', 'mmm'], (), function($s) { string-length($s) })?*",
            &doc
        ),
        "a,zz,mmm"
    );
}

#[test]
fn type_expressions_and_casts() {
    let strings = pool();
    let doc =
        Document::parse_xml(&strings, br#"<root><n>1</n></root>"#).unwrap();

    // instance of
    assert_eq!(eval_str("42 instance of xs:integer", &doc), "true");
    assert_eq!(eval_str("42 instance of xs:decimal", &doc), "true");
    assert_eq!(eval_str("42 instance of xs:numeric", &doc), "true");
    assert_eq!(eval_str("42 instance of xs:string", &doc), "false");
    assert_eq!(eval_str("() instance of empty-sequence()", &doc), "true");
    assert_eq!(eval_str("() instance of xs:integer?", &doc), "true");
    assert_eq!(eval_str("(1, 2) instance of xs:integer+", &doc), "true");
    assert_eq!(eval_str("(1, 2) instance of xs:integer?", &doc), "false");
    assert_eq!(eval_str("(1, 'a') instance of item()*", &doc), "true");
    assert_eq!(eval_str("/root/n instance of element(n)", &doc), "true");
    assert_eq!(eval_str("/root/n instance of node()", &doc), "true");
    assert_eq!(
        eval_str(
            "map { 'a': 1 } instance of map(xs:string, xs:integer)",
            &doc
        ),
        "true"
    );
    assert_eq!(eval_str("[1, 2] instance of array(xs:integer)", &doc), "true");
    assert_eq!(
        eval_str("function($x) { $x } instance of function(*)", &doc),
        "true"
    );
    assert_eq!(eval_str("map {} instance of function(*)", &doc), "true");

    // treat as
    assert_eq!(eval_str("42 treat as xs:integer", &doc), "42");
    assert_eq!(
        evaluate("'hi' treat as xs:integer", &doc).unwrap_err().code(),
        ErrorCode::Xpdy0050
    );

    // cast as & castable as
    assert_eq!(eval_str("'123' cast as xs:integer", &doc), "123");
    assert_eq!(eval_str("() cast as xs:integer?", &doc), "");
    assert_eq!(
        evaluate("() cast as xs:integer", &doc).unwrap_err().code(),
        ErrorCode::Xpty0004
    );
    assert_eq!(
        evaluate("'abc' cast as xs:integer", &doc).unwrap_err().code(),
        ErrorCode::Forg0001
    );
    assert_eq!(eval_str("'123' castable as xs:integer", &doc), "true");
    assert_eq!(eval_str("'abc' castable as xs:integer", &doc), "false");
    assert_eq!(eval_str("() castable as xs:integer?", &doc), "true");
    assert_eq!(eval_str("() castable as xs:integer", &doc), "false");
}

#[test]
fn fo40_additions_and_runtime_limits() {
    let strings = pool();
    let doc = Document::parse_xml(
        &strings,
        br#"<r><a><x id="1">hi</x></a><b><x id="1">hi</x></b></r>"#,
    )
    .unwrap();

    assert_eq!(eval_str("distinct-values((1, 2, 1, 3, 2))", &doc), "1,2,3");
    assert_eq!(eval_str("index-of(('a', 'b', 'a', 'c'), 'a')", &doc), "1,3");
    assert_eq!(eval_str("deep-equal((1, 2), (1, 2))", &doc), "true");
    assert_eq!(
        eval_str("deep-equal(map { 'a': [1, 2] }, map { 'a': [1, 2] })", &doc),
        "true"
    );
    assert_eq!(eval_str("deep-equal(/r/a/x, /r/b/x)", &doc), "true");
    assert_eq!(eval_str("insert-before(('a', 'c'), 2, 'b')", &doc), "a,b,c");
    assert_eq!(eval_str("remove(('a', 'b', 'c'), 2)", &doc), "a,c");
    assert_eq!(eval_str("zero-or-one(5)", &doc), "5");
    assert_eq!(
        evaluate("zero-or-one((1, 2))", &doc).unwrap_err().code(),
        ErrorCode::Forg0003
    );
    assert_eq!(
        evaluate("one-or-more(())", &doc).unwrap_err().code(),
        ErrorCode::Forg0004
    );
    assert_eq!(
        evaluate("exactly-one((1, 2))", &doc).unwrap_err().code(),
        ErrorCode::Forg0005
    );
    assert_eq!(eval_str("codepoints-to-string((72, 105))", &doc), "Hi");
    assert_eq!(eval_str("string-to-codepoints('Hi')", &doc), "72,105");
    assert_eq!(eval_str("compare('a', 'b')", &doc), "-1");
    assert_eq!(eval_str("compare('b', 'b')", &doc), "0");
    assert_eq!(eval_str("compare('c', 'b')", &doc), "1");
    assert_eq!(
        eval_str("format-number(12345.6, '#,##0.00')", &doc),
        "12,345.60"
    );
    assert_eq!(eval_str("format-number(-42, '#,##0;(#,##0)')", &doc), "(42)");
    assert_eq!(eval_str("format-number(0.25, '0%')", &doc), "25%");

    // Runtime limits
    let limited_seq =
        DynamicContext::new(DocSet::new()).with_max_sequence_len(10);
    assert_eq!(
        parse("1 to 100").unwrap().evaluate(&limited_seq).unwrap_err().code(),
        ErrorCode::LimitExceeded
    );
    let limited_depth =
        DynamicContext::new(DocSet::new()).with_max_call_depth(5);
    assert_eq!(
        parse("let $f := function($x) { $x($x) } return $f($f)")
            .unwrap()
            .evaluate(&limited_depth)
            .unwrap_err()
            .code(),
        ErrorCode::LimitExceeded
    );
}

#[test]
fn date_arithmetic_boundaries() {
    let strings = pool();
    let doc = Document::parse_xml(&strings, b"<r/>").unwrap();
    let early = "xs:date('-25252734927766555-06-07+02:00')";
    let late = "xs:date('25252734927766555-07-28')";
    assert_eq!(eval_str(&format!("{early} lt {late}"), &doc), "true");
    assert_eq!(
        evaluate(&format!("{late} - {early}"), &doc).unwrap_err().code(),
        ErrorCode::Fodt0001
    );
    for (expr, expected) in [
        ("xs:date('2000-01-31') + xs:yearMonthDuration('P1M')", "2000-02-29"),
        ("xs:dayTimeDuration('PT1H') + xs:time('23:30:00Z')", "00:30:00Z"),
        ("xs:dateTime('1999-12-31T24:00:00Z')", "2000-01-01T00:00:00Z"),
        ("xs:yearMonthDuration('P0M') + xs:yearMonthDuration('P0M')", "P0M"),
    ] {
        assert_eq!(eval_str(expr, &doc), expected, "{expr}");
    }
}

#[test]
fn atomic_casts() {
    let strings = pool();
    let doc = Document::parse_xml(&strings, b"<r/>").unwrap();
    for (expr, expected) in [
        ("xs:unsignedLong('18446744073709551615')", "18446744073709551615"),
        ("'256' castable as xs:unsignedByte", "false"),
        ("xs:int(-1.9)", "-1"),
        ("xs:decimal(true())", "1"),
        ("xs:boolean(xs:float('NaN'))", "false"),
        ("xs:date(xs:dateTime('2000-01-01T12:00:00Z'))", "2000-01-01Z"),
        ("xs:gMonthDay('--02-29Z')", "--02-29Z"),
        ("xs:hexBinary(xs:base64Binary('YWJj'))", "616263"),
        ("'YR==' castable as xs:base64Binary", "false"),
        ("xs:date('2001-02-03') castable as xs:integer", "false"),
    ] {
        assert_eq!(eval_str(expr, &doc), expected, "{expr}");
    }
}

#[test]
fn timezone_operations() {
    let strings = pool();
    let doc = Document::parse_xml(&strings, b"<r/>").unwrap();
    for (expr, expected) in [
        (
            "adjust-date-to-timezone(xs:date('2000-01-01Z'),xs:dayTimeDuration('-PT1H'))",
            "1999-12-31-01:00",
        ),
        ("timezone-from-time(xs:time('00:00:00+05:30'))", "PT5H30M"),
        (
            "dateTime(xs:date('2024-02-29'),xs:time('24:00:00Z'))",
            "2024-02-29T00:00:00Z",
        ),
        ("adjust-time-to-timezone(xs:time('02:03:04Z'),())", "02:03:04"),
    ] {
        assert_eq!(eval_str(expr, &doc), expected, "{expr}");
    }
    assert_eq!(evaluate("adjust-time-to-timezone(xs:time('00:00:00'),xs:dayTimeDuration('PT1S'))",&doc).unwrap_err().code(),ErrorCode::Fodt0003);
}

#[test]
fn numeric_results_and_aggregates() {
    let strings = pool();
    let doc = Document::parse_xml(&strings, b"<r/>").unwrap();
    for (expr, expected) in [
        ("avg((1,2)) instance of xs:decimal", "true"),
        (
            "avg((xs:dayTimeDuration('P1D'),xs:dayTimeDuration('P2D')))",
            "P1DT12H",
        ),
        ("sum((0.1,0.2))", "0.3"),
        ("sum((),42)", "42"),
        ("sum((9223372036854775807,1))", "9223372036854775808"),
        ("min(('bb','aa'))", "aa"),
        ("floor(xs:float('2.9')) instance of xs:float", "true"),
        ("round-half-to-even(3.45,1)", "3.4"),
        ("round-half-to-even(-350,-2)", "-400"),
        ("round(-2.5)", "-2"),
        ("abs(-9223372036854775808)", "9223372036854775808"),
        ("xs:double('NaN') ne 1", "true"),
    ] {
        assert_eq!(eval_str(expr, &doc), expected, "{expr}");
    }
    assert_eq!(
        evaluate("1 div 0", &doc).unwrap_err().code(),
        ErrorCode::Foar0001
    );
}

#[test]
fn lookup_and_strings() {
    let strings = pool();
    let doc = Document::parse_xml(&strings, b"<r/>").unwrap();
    for (expr, expected) in [
        ("function-lookup(xs:QName('fn:upper-case'),1)('abc')", "ABC"),
        ("empty(function-lookup(xs:QName('fn:upper-case'),2))", "true"),
        ("empty(function-lookup(QName('urn:other','sum'),1))", "true"),
        ("encode-for-uri('a/ç %')", "a%2F%C3%A7%20%25"),
        ("iri-to-uri('a/ç %')", "a/%C3%A7%20%"),
        ("escape-html-uri('a/ç %')", "a/%C3%A7 %"),
        ("codepoint-equal((), 'a')", ""),
        ("contains-token(('a b','c'), ' b ')", "true"),
        (
            "18446744073709551616 to 18446744073709551617",
            "18446744073709551616,18446744073709551617",
        ),
    ] {
        assert_eq!(eval_str(expr, &doc), expected, "{expr}");
    }
}

#[cfg(all(feature = "std", not(target_os = "unknown")))]
#[test]
fn stable_time() {
    let ctx = DynamicContext::new(DocSet::new());
    let expr = parse("current-dateTime()").unwrap();
    let first = expr.evaluate(&ctx).unwrap();
    assert_eq!(
        first.first().unwrap().as_atomic(),
        expr.evaluate(&ctx).unwrap().first().unwrap().as_atomic()
    );
    assert_eq!(
        parse("position()").unwrap().evaluate(&ctx).unwrap_err().code(),
        ErrorCode::Xpdy0002
    );
}

#[test]
fn regex_unicode_and_subtraction() {
    use exege::xpath::regex::Regex;
    for (pat, input, expected) in [
        (r"^\p{IsBasicLatin}+$", "abc", true),
        (r"^\p{Lu}\p{Ll}\d$", "Ωδ٣", true),
        (r"^[\p{L}-[aeiou]]+$", "bc", true),
        (r"^[a-z-[aeiou]]+$", "abc", false),
        (r"^(.+)\1$", "δδ", true),
        (r"^\i\c*$", "tag-2", true),
    ] {
        assert_eq!(
            Regex::compile(pat, "").unwrap().is_match(input),
            expected,
            "{pat}"
        );
    }
    for pat in [r"\p{Bad}", r"\2", r"(\1)", r"[a-[b]c]"] {
        assert_eq!(
            Regex::compile(pat, "").unwrap_err().code(),
            ErrorCode::Forx0002
        );
    }
}

#[test]
fn cast_and_duration_errors() {
    let strings = pool();
    let doc = Document::parse_xml(&strings, b"<r/>").unwrap();
    for (expr, code) in [
        ("() castable as xs:NOTATION?", ErrorCode::Xpst0080),
        ("xs:language('en-')", ErrorCode::Forg0001),
        ("xs:yearMonthDuration('P1M') div 0", ErrorCode::Fodt0002),
        ("xs:dayTimeDuration('PT1S') * xs:double('NaN')", ErrorCode::Foca0005),
    ] {
        assert_eq!(evaluate(expr, &doc).unwrap_err().code(), code, "{expr}");
    }
    assert_eq!(
        eval_str("xs:duration('P1Y2D') eq xs:duration('P12M2D')", &doc),
        "true"
    );
    assert_eq!(eval_str("xs:token('  a   b  ')", &doc), "a b");
    assert_eq!(eval_str("xs:float(3.1) eq 3.1", &doc), "false");
}

#[test]
fn ietf_dates() {
    let strings = pool();
    let doc = Document::parse_xml(&strings, b"<r/>").unwrap();
    for (input, expected) in [
        ("Sunday, 06-Nov-94 08:49:37 GMT", "1994-11-06T08:49:37Z"),
        ("Nov 6 8:49:37.25 -530 (EST) 1994", "1994-11-06T08:49:37.25-05:30"),
        ("6 Nov 1994 8:49PST", "1994-11-06T08:49:00-08:00"),
    ] {
        assert_eq!(
            eval_str(&format!("parse-ietf-date('{input}')"), &doc),
            expected
        );
    }
    for input in
        ["29 feb 2023 2:05", "Mon,2 Mar 1994 01:03", "1 Aug 2026 11:23 +1401"]
    {
        assert_eq!(
            evaluate(&format!("parse-ietf-date('{input}')"), &doc)
                .unwrap_err()
                .code(),
            ErrorCode::Forg0010
        );
    }
}

#[test]
fn exact_comparisons_and_literals() {
    let strings = pool();
    let doc = Document::parse_xml(&strings, b"<r/>").unwrap();
    for (expr, expected) in [
        ("9223372036854775809 gt 9223372036854775808", "true"),
        ("-123456789012345.123456 lt -123456789012345.123455", "true"),
        (
            "seconds-from-time(xs:time('00:00:12.34')) instance of xs:decimal",
            "true",
        ),
        ("matches('abc','a.c','q')", "false"),
        ("replace('a.c','.','$1','q')", "a$1c"),
        ("'11:11:11++1:11' castable as xs:time", "false"),
    ] {
        assert_eq!(eval_str(expr, &doc), expected, "{expr}");
    }
    assert_eq!(
        evaluate("10div 3", &doc).unwrap_err().code(),
        ErrorCode::Xpst0003
    );
    assert_eq!(
        evaluate("xs:untypedAtomic('1') eq 1", &doc).unwrap_err().code(),
        ErrorCode::Xpty0004
    );
}

#[test]
fn temporal_and_integer_pictures() {
    let strings = pool();
    let doc = Document::parse_xml(&strings, b"<r/>").unwrap();
    for (expr, expected) in [
        (
            "format-date(xs:date('2024-02-29'), '[Y0001]-[M01]-[D01] ([d])')",
            "2024-02-29 (60)",
        ),
        (
            "format-time(xs:time('14:05:06.129'), '[h]:[m]:[s].[f01] [PN]')",
            "2:05:06.12 PM",
        ),
        ("format-time(xs:time('14:05:06.129'), '[f٠٠٠]')", "١٢٩"),
        ("format-integer(12345678,'00,00,000')", "123,45,678"),
        ("format-integer(12345678,'#,##0')", "12,345,678"),
        ("format-integer(27,'A')", "AA"),
        ("format-integer(1999,'i')", "mcmxcix"),
    ] {
        assert_eq!(eval_str(expr, &doc), expected, "{expr}");
    }
    assert_eq!(
        evaluate("format-time(xs:time('12:00:00'),'[Y]')", &doc)
            .unwrap_err()
            .code(),
        ErrorCode::Fofd1350
    );
}

#[test]
fn decimal_pictures() {
    let strings = pool();
    let doc = Document::parse_xml(&strings, b"<r/>").unwrap();
    for (expr, expected) in [
        (
            "format-number(123456789012345678,'0.00000000000000000e00')",
            "1.23456789012345678e17",
        ),
        ("format-number(12.345,'0.00')", "12.34"),
        ("format-number(9.999,'0.00')", "10.00"),
        ("format-number(0.002,'.000e0')", ".200e-2"),
        ("format-number(123456789,'####,###,##,0')", "123,456,78,9"),
        ("format-number(0,'#.##')", ".0"),
        (
            "format-number(1.10203040506070809,'0.00000000000000000%')",
            "110.20304050607080900%",
        ),
    ] {
        assert_eq!(eval_str(expr, &doc), expected, "{expr}");
    }
    assert_eq!(
        evaluate("format-number(1,'#,')", &doc).unwrap_err().code(),
        ErrorCode::Fodf1310
    );
}

#[test]
fn explicit_error_and_large_quantifiers() {
    let ctx = DynamicContext::new(DocSet::new());
    assert_eq!(
        parse("error()").unwrap().evaluate(&ctx).unwrap_err().code(),
        ErrorCode::Foer0000
    );
    let re = exege::xpath::regex::Regex::compile(r"^\p{L}+!$", "").unwrap();
    assert!(re.is_match(&format!("{}!", "λ".repeat(10_000))));
}

#[test]
fn mixed_numeric_sort() {
    let strings = pool();
    let doc = Document::parse_xml(&strings, b"<r/>").unwrap();
    let values =
        "(xs:float('1'), 1.000000001, 1.000000002, xs:double('1.000000001'))";
    let expr = format!(
        "count(trace(sort(for $i in 1 to 20 return {values}), 'sorted'))"
    );
    assert_eq!(eval_str(&expr, &doc), "80");
    assert_eq!(eval_str("sort((3,xs:double('NaN'),-1))", &doc), "NaN,-1,3");
    assert_eq!(
        evaluate("sort((1,'2'))", &doc).unwrap_err().code(),
        ErrorCode::Xpty0004
    );
}

#[test]
fn gregorian_ordering() {
    let strings = pool();
    let doc = Document::parse_xml(&strings, b"<r y='1999'/>").unwrap();
    for (ty, early, late) in [
        ("gYear", "-0002", "-0001"),
        ("gYearMonth", "1999-12", "2000-01"),
        ("gMonth", "--01", "--12"),
        ("gMonthDay", "--02-29", "--03-01"),
        ("gDay", "---02+14:00", "---01-12:00"),
    ] {
        let a = format!("xs:{ty}('{early}')");
        let b = format!("xs:{ty}('{late}')");
        for expr in [
            format!("{a} lt {b}"),
            format!("{b} > {a}"),
            format!("compare({b}, {a}) eq 1"),
            format!("sort(({b}, {a}))[1] eq {a}"),
            format!("max(({a}, {b})) eq {b}"),
        ] {
            assert_eq!(eval_str(&expr, &doc), "true", "{expr}");
        }
    }
    for expr in [
        "xs:gYear('2004') lt xs:gYear('2005')",
        "compare(xs:gYear('-0002'), xs:gYear('-0001'), \
         'http://www.w3.org/2005/xpath-functions/collation/html-ascii-case-insensitive') eq -1",
        "xs:gYear('2004+01:00') lt xs:gYear('2004Z')",
        "xs:gDay('---02+12:00') eq xs:gDay('---01-12:00')",
        "compare(xs:gYear('2004'), xs:gYear('2004Z')) eq 0",
        "xs:gMonthDay(xs:date('2024-02-29')) eq xs:gMonthDay('--02-29')",
        "count(distinct-values((xs:gYear('2000'), xs:gYear('2000Z')))) eq 1",
        "index-of((xs:gDay('---02+12:00')), xs:gDay('---01-12:00')) eq 1",
        "/r/@y < xs:gYear('2000')",
        "xs:gYear('2000') > /r/@y",
    ] {
        assert_eq!(eval_str(expr, &doc), "true", "{expr}");
    }
    for expr in [
        "xs:gYear('2004') lt xs:gYearMonth('2004-01')",
        "compare(xs:gYear('2004'), xs:date('2004-01-01'))",
        "/r/@y lt xs:gYear('2000')",
    ] {
        assert_eq!(
            evaluate(expr, &doc).unwrap_err().code(),
            ErrorCode::Xpty0004,
            "{expr}"
        );
    }
}

#[test]
fn gregorian_pictures() {
    let strings = pool();
    let doc = Document::parse_xml(&strings, b"<r/>").unwrap();
    for (date, picture, expected) in [
        ("2021-01-01", "[W]-[F01]", "53-05"),
        ("2018-12-31", "[W]", "1"),
        // The week belongs to the month of its Thursday.
        ("2006-01-30", "[w]", "1"),
        ("1004-02-01", "[Yi,3-3]", "iv "),
        ("2024-02-29", "[FNn] [D1o] [MN,3-3]", "Thursday 29th FEB"),
        ("2005-12-04", "[w]", "1"),
        ("1004-02-01", "[MI] [Yi,4-4]", "II miv "),
        ("2020-04-27", "[DA]", "AA"),
        (
            "2001-01-01+05:30",
            "[Z0] [z00~00] [Z٠٠:٠٠]",
            "+5:30 GMT+05~30 +٠٥:٣٠",
        ),
        ("2001-01-01-04:00", "[ZZ] [Z999] [z0]", "Q -400 GMT-4"),
        ("2001-01-01Z", "[Z0t] [ZZ]", "Z Z"),
        ("2001-01-01", "[ZZ]", "J"),
    ] {
        let expr = format!(
            "format-date(xs:date('{date}'), '{picture}', (), 'ISO', ())"
        );
        assert_eq!(eval_str(&expr, &doc), expected, "{expr}");
    }
    let expr = "format-date(xs:date('2020-01-01'), '[M]', (), 'Q{}BOGUS', ())";
    assert_eq!(evaluate(expr, &doc).unwrap_err().code(), ErrorCode::Fofd1340);
}

#[test]
fn gregorian_overflow() {
    let strings = pool();
    let doc = Document::parse_xml(&strings, b"<r/>").unwrap();
    for expr in [
        "xs:gYear('18446744073709551616')",
        "xs:gYearMonth('18446744073709551616-01')",
        "xs:date('18446744073709551616-01-01')",
        "adjust-date-to-timezone(xs:date('9223372036854775807-12-31-12:00'),xs:dayTimeDuration('PT12H'))",
    ] {
        assert_eq!(
            evaluate(expr, &doc).unwrap_err().code(),
            ErrorCode::Fodt0001,
            "{expr}"
        );
    }
}

#[test]
fn gregorian_map_keys() {
    let strings = pool();
    let doc = Document::parse_xml(&strings, b"<r/>").unwrap();
    for expr in [
        "map{xs:time('17:00:00Z'):1, xs:time('12:00:00-05:00'):2}",
        "map{xs:gDay('---01-12:00'):1, xs:gDay('---02+12:00'):2}",
        "map{xs:gYear('2000Z'):1, xs:gYear('2000+00:00'):2}",
    ] {
        assert_eq!(
            evaluate(expr, &doc).unwrap_err().code().as_str(),
            "XQDY0137"
        );
    }
    assert_eq!(
        eval_str(
            "map:size(map{xs:gYear('2000'):1, xs:gYear('2000Z'):2})",
            &doc
        ),
        "2"
    );
    assert_eq!(
        eval_str(
            "map:get(map{xs:time('12:00:00-05:00'):1}, xs:time('17:00:00Z'))",
            &doc
        ),
        "1"
    );
}

#[test]
fn named_functions_and_context_defaults() {
    let strings = pool();
    let doc = Document::parse_xml(&strings, b"<r a='1'/>").unwrap();
    for expr in ["filter#1", "unparsed-text#3", "nilled#2", "xs:numeric#2"] {
        assert_eq!(
            evaluate(expr, &doc).unwrap_err().code(),
            ErrorCode::Xpst0017,
            "{expr}"
        );
    }
    for (expr, expected) in [
        ("nilled(/r)", "false"),
        ("empty(nilled(/r/@a))", "true"),
        ("empty(nilled())", "true"),
        ("default-language()", "en"),
        ("empty(available-environment-variables())", "true"),
        ("empty(environment-variable('PATH'))", "true"),
        ("xs:numeric('2.5') instance of xs:double", "true"),
        ("xs:numeric(3) instance of xs:integer", "true"),
        ("true() cast as xs:numeric", "1"),
        ("exists(function-lookup(xs:QName('fn:nilled'),1))", "true"),
    ] {
        assert_eq!(eval_str(expr, &doc), expected, "{expr}");
    }
}

#[test]
fn filter_predicate_contract() {
    let strings = pool();
    let doc = Document::parse_xml(&strings, b"<r/>").unwrap();
    assert_eq!(
        eval_str("filter((10,20,30),function($v,$p){$p = 2})", &doc),
        "20"
    );
    assert_eq!(
        eval_str(
            "filter(1 to 3,function($i){if ($i eq 2) then () else true()})",
            &doc
        ),
        "1,3"
    );
    for expr in [
        "filter(1,string#1)",
        "filter(1,function($i){0})",
        "filter(1,function($i){(true(),false())})",
    ] {
        assert_eq!(
            evaluate(expr, &doc).unwrap_err().code(),
            ErrorCode::Xpty0004,
            "{expr}"
        );
    }
}

#[test]
fn unicode_ids_and_qualified_names() {
    let strings = pool();
    let doc = Document::parse_xml(&strings, br#"<r xmlns:p="urn:p"><a xml:id="first"/><b xml:id="second" id="other"/></r>"#).unwrap();
    for (expr, expected) in [
        ("normalize-unicode('Å')", "Å"),
        ("normalize-unicode('Å','nfd')", "A\u{30a}"),
        ("normalize-unicode('①','NFKC')", "1"),
        ("normalize-unicode('①','')", "①"),
        ("id('second first second') ! name()", "a,b"),
        ("empty(id('other'))", "true"),
        ("name(element-with-id('second',/r/a))", "b"),
        ("empty(idref('first'))", "true"),
        ("namespace-uri-from-QName(resolve-QName('p:a', /r/a))", "urn:p"),
        ("xs:IDREFS('first second')", "first,second"),
        ("xs:NMTOKENS('p:abc 12')", "p:abc,12"),
    ] {
        assert_eq!(eval_str(expr, &doc), expected, "{expr}");
    }
    for (expr, code) in [
        ("normalize-unicode('abc','xyz')", "FOCH0003"),
        ("normalize-unicode(1)", "XPTY0004"),
        ("resolve-QName('bad:x',/r)", "FONS0004"),
        ("resolve-QName('1:a',/r)", "FOCA0002"),
        ("xs:IDREFS('')", "FORG0001"),
        ("collection()", "FODC0002"),
    ] {
        assert_eq!(
            evaluate(expr, &doc).unwrap_err().code().as_str(),
            code,
            "{expr}"
        );
    }
}

#[cfg(feature = "xml")]
#[test]
fn xml_fragment_document_axes() {
    let strings = pool();
    let doc = Document::parse_xml(&strings, b"<r/>").unwrap();
    for (expr, expected) in [
        ("count(parse-xml-fragment('a<x/>b<y/>')/node())", "4"),
        ("parse-xml-fragment('<x/><y/>')/* ! name()", "x,y"),
        (
            "parse-xml-fragment('<x/>')/x/.. instance of document-node()",
            "true",
        ),
        ("count(parse-xml-fragment('<x><y/></x>')//y/ancestor::*)", "1"),
        ("string(parse-xml-fragment(' a<b>b</b>c '))", " abc "),
        ("empty(parse-xml-fragment('')/node())", "true"),
        ("serialize(parse-xml-fragment('<x/>abc<y/>'))", "<x/>abc<y/>"),
        ("string(parse-xml-fragment('<?xml encoding=\"UTF-8\"?>ok'))", "ok"),
    ] {
        assert_eq!(eval_str(expr, &doc), expected, "{expr}");
    }
    for text in [
        "<x>",
        "<?xml version=\"1.0\"?>",
        "<?xml encoding=\"UTF-8\" standalone=\"no\"?>",
        "</fragment><fragment>",
    ] {
        let expr = format!("parse-xml-fragment('{text}')");
        assert_eq!(
            evaluate(&expr, &doc).unwrap_err().code(),
            ErrorCode::Fodc0006,
            "{expr}"
        );
    }
}

#[test]
fn arrow_targets_and_static_names() {
    let strings = pool();
    let doc = Document::new(&strings);
    for (expr, expected) in [
        ("-1 => abs()", "1"),
        ("3 => (abs#1)()", "3"),
        ("let $f := 'a' => concat(?) return $f('b')", "ab"),
        ("let $Q{ a b }v := 4 return $Q{a   b}v", "4"),
        ("3 => (map{3:7})()", "7"),
        ("empty([1]?())", "true"),
        ("empty(map{1:2}[exists(?())])", "true"),
    ] {
        assert_eq!(eval_str(expr, &doc), expected, "{expr}");
    }
    for (expr, code) in [
        ("map#1", "XPST0003"),
        ("concat#2(1, ?, 3)", "XPTY0004"),
        ("apply(abs#1, [])", "FOAP0001"),
        ("(1,2)/count()", "XPST0017"),
        ("switch()", "XPST0003"),
        ("1/child::*", "XPTY0004"),
        ("1[..]", "XPTY0004"),
        ("missing:*", "XPST0081"),
        ("document-node(text())", "XPST0003"),
        ("schema-element(missing:name)", "XPST0081"),
        ("document-node(schema-element(a))", "XPST0008"),
        ("schema-attribute(id)", "XPST0008"),
        ("function($Q{ }x,$x){1}", "XQST0039"),
        ("() instance of map(xs:string, xs:missing)", "XPST0051"),
        ("1 castable as xs:missing", "XPST0051"),
        ("function($x as xs:NMTOKENS){$x}", "XPST0051"),
    ] {
        assert_eq!(
            evaluate(expr, &doc).unwrap_err().code().as_str(),
            code,
            "{expr}"
        );
    }
}

#[test]
fn inline_function_conversion() {
    let strings = pool();
    let doc = Document::new(&strings);
    for expr in [
        "function($x as xs:double){$x instance of xs:double}(1)",
        "function($x as xs:string){$x instance of xs:string}(xs:anyURI('a'))",
        "function() as xs:decimal {xs:untypedAtomic('2')}() instance of xs:decimal",
    ] {
        assert_eq!(eval_str(expr, &doc), "true", "{expr}");
    }
}

#[test]
fn builtin_argument_types_and_cardinality() {
    let strings = pool();
    let doc = Document::new(&strings);
    for expr in [
        "array:get([1], 1.5)",
        "remove((1,2), '1')",
        "translate('a', (), '')",
        "unparsed-text-available('a', 1)",
        "string-length(('a','b'))",
        "for-each((1,2), upper-case#1)",
        "codepoints-to-string('65')",
    ] {
        assert_eq!(
            evaluate(expr, &doc).unwrap_err().code(),
            ErrorCode::Xpty0004,
            "{expr}"
        );
    }
    assert_eq!(eval_str("upper-case(xs:anyURI('abc'))", &doc), "ABC");
    assert_eq!(
        eval_str("codepoints-to-string(xs:untypedAtomic('65'))", &doc),
        "A"
    );
}

#[test]
fn range_consumers_respect_materialization_limit() {
    let ctx = DynamicContext::new(DocSet::new()).with_max_sequence_len(5);
    for expr in [
        "count(1 to 3000000000) eq 3000000000",
        "count(subsequence(1 to 3000000000, 2000000001)) eq 1000000000",
        "deep-equal(subsequence(1 to 3000000000, 2147483648, 2), (2147483648,2147483649))",
        "empty(subsequence(1 to 3000000000, -10, 5))",
        "empty(subsequence(1 to 3000000000, xs:double('-INF'), xs:double('INF')))",
        "deep-equal(subsequence(2 to 9, 0, 3), (2,3))",
        "1000000000000000020001 = (1000000000000000000000 to 1000000000000010000003)",
        "not(12 = (20 to 2))",
    ] {
        assert!(
            parse(expr)
                .unwrap()
                .evaluate(&ctx)
                .unwrap()
                .effective_boolean_value()
                .unwrap(),
            "{expr}"
        );
    }
    assert_eq!(
        parse("subsequence(1 to 1000, 20, 6)")
            .unwrap()
            .evaluate(&ctx)
            .unwrap_err()
            .code(),
        ErrorCode::LimitExceeded
    );
}

#[test]
fn sequence_equality_and_map_keys() {
    let strings = pool();
    let doc = Document::new(&strings);
    for expr in [
        "index-of(xs:double('NaN'),xs:float('NaN')) = 1",
        "deep-equal(xs:double('NaN'),xs:float('NaN'))",
        "not(deep-equal(1.01,xs:float(1.01)))",
        "map:keys(map:put(map{3:'a'}, xs:float(3),'b')) instance of xs:float",
        "deep-equal(map{1:['a']},map{1:['A']},'http://www.w3.org/2013/collation/UCA?strength=primary')",
        "not(deep-equal(map{'a':1},map{'A':1},'http://www.w3.org/2013/collation/UCA?strength=primary'))",
    ] {
        assert_eq!(eval_str(expr, &doc), "true", "{expr}");
    }
}

#[test]
fn function_signature_variance() {
    let strings = pool();
    let doc = Document::new(&strings);
    for expr in [
        "not(function($x as xs:decimal) as xs:integer {1} instance of function(xs:integer) as xs:decimal)",
        "not(function($x as xs:integer) as xs:decimal {1} instance of function(xs:decimal) as xs:integer)",
        "not(name#1 instance of function(node()*) as xs:string)",
        "not(map{1:'x'} instance of function(xs:integer) as xs:string)",
        "map{1:'x'} instance of function(xs:anyAtomicType) as xs:string?",
        "not(map{1:1} instance of function(xs:integer) as xs:string?)",
        "not(function($x as (map(*))) as xs:integer {1} instance of function(map(xs:integer, xs:string)) as xs:integer)",
    ] {
        assert_eq!(eval_str(expr, &doc), "true", "{expr}");
    }
    assert_eq!(
        evaluate("1 ! (function(){.})()", &doc).unwrap_err().code(),
        ErrorCode::Xpdy0002
    );
}

#[test]
fn higher_order_argument_conversion_and_focus() {
    let strings = pool();
    let doc = Document::new(&strings);
    for expr in [
        "deep-equal((1,2,3)!position#0(),(1,2,3))",
        "function($f as function(item()) as xs:double){ $f(2) instance of xs:double }(function($v as xs:integer) as xs:integer {$v})",
        "matches('a b','a\\ sb','x')",
        "matches(' ','[ ]','x')",
        "not(map:contains(map{xs:double('1.1'):1}, xs:decimal('1.1')))",
        "map:contains(map{xs:double('1.5'):1}, xs:decimal('1.5'))",
    ] {
        assert_eq!(eval_str(expr, &doc), "true", "{expr}");
    }
}

#[test]
fn temporal_storage_boundaries() {
    let strings = pool();
    let doc = Document::new(&strings);
    for expr in [
        "xs:date('25252734927766555-07-29')",
        "xs:date('-25252734927766555-06-06')",
        "xs:dateTime('25252734927766555-07-28T24:00:00')",
        "xs:date('25252734927766555-07-28') + xs:yearMonthDuration('P1M')",
        "adjust-date-to-timezone(xs:date('-25252734927766555-06-07+02:00'),xs:dayTimeDuration('PT0S'))",
    ] {
        assert_eq!(
            evaluate(expr, &doc).unwrap_err().code(),
            ErrorCode::Fodt0001,
            "{expr}"
        );
    }
    assert_eq!(
        eval_str(
            "'P9223372036854775807M' castable as xs:yearMonthDuration",
            &doc
        ),
        "true"
    );
    assert_eq!(
        eval_str(
            "'P9223372036854775808M' castable as xs:yearMonthDuration",
            &doc
        ),
        "false"
    );
    assert_eq!(evaluate("avg((xs:yearMonthDuration('P9223372036854775807M'),xs:yearMonthDuration('P1M')))",&doc).unwrap_err().code(),ErrorCode::Fodt0002);
}

#[test]
fn static_text_resource_base() {
    struct Echo;
    impl exege::xpath::TextResolver for Echo {
        fn text(&self, uri: &str, _: Option<&str>) -> exege::Result<String> {
            Ok(uri.into())
        }
    }
    let mut sc = StaticContext::new();
    sc.set_base_uri(Some("https://example.org/path/data.txt"));
    let ctx = DynamicContext::new(DocSet::new())
        .with_static(sc)
        .with_text_resolver(std::rc::Rc::new(Echo));
    for (expr, expected) in [
        ("unparsed-text('../hello')", "https://example.org/hello"),
        ("unparsed-text('')", "https://example.org/path/data.txt"),
        ("unparsed-text-available('foo#fragment')", "false"),
    ] {
        let value = parse(expr).unwrap().evaluate(&ctx).unwrap();
        assert_eq!(
            value.first().unwrap().as_atomic().unwrap().to_xpath_string(),
            expected
        );
    }
}

#[test]
fn phase_four_conversions() {
    let strings = pool();
    let doc = Document::new(&strings);
    for (expr, expected) in [
        ("number(true())", "1"),
        ("number(false())", "0"),
        ("xs:dayTimeDuration('P1D')=xs:untypedAtomic('PT24H')", "true"),
        ("xs:untypedAtomic('FF') > xs:hexBinary('00')", "true"),
        ("max((xs:hexBinary('01'),xs:hexBinary('02')))", "02"),
        ("empty([] eq 3)", "true"),
        ("let $f := (1,2,3)!position#0 return $f[2]()", "2"),
    ] {
        assert_eq!(eval_str(expr, &doc), expected, "{expr}");
    }
}

#[cfg(feature = "xml")]
#[test]
fn parsed_document_base() {
    let strings = pool();
    let mut sc = StaticContext::new();
    sc.set_base_uri(Some("https://example.org/a"));
    let ctx = DynamicContext::new(DocSet::new().with_strings(&strings))
        .with_static(sc);
    for expr in [
        r#"let $d := parse-xml("<?xml version='1.0' encoding='iso-8859-1'?><r>é</r>") return base-uri($d/r) eq static-base-uri() and empty(document-uri($d)) and string($d) eq 'é'"#,
        "base-uri(json-to-xml('true')) eq static-base-uri()",
    ] {
        assert!(
            parse(expr)
                .unwrap()
                .evaluate(&ctx)
                .unwrap()
                .effective_boolean_value()
                .unwrap()
        );
    }
}

#[test]
fn derived_string_types() {
    let strings = pool();
    let doc = Document::new(&strings);
    for expr in [
        "let $id:=xs:ID('abc') return $id instance of xs:NCName and $id instance of xs:string",
        "not(xs:normalizedString('abc') instance of xs:token)",
        "not('abc' instance of xs:language)",
        "xs:token(' abc ') eq 'abc'",
        "map{xs:ID('a'):1}?a eq 1",
        "upper-case(xs:language('en')) eq 'EN'",
        "min((xs:NCName('a'),xs:token('b'))) instance of xs:NCName",
        "serialize(xs:NCName('abc'),map{'method':'json'}) eq '\"abc\"'",
    ] {
        assert_eq!(eval_str(expr, &doc), "true", "{expr}");
    }
}

#[test]
fn english_integer_words() {
    let strings = pool();
    let doc = Document::new(&strings);
    for (expr, expected) in [
        ("format-integer(11,'Ww','en')", "Eleven"),
        ("format-integer(0,'w;o')", "zeroth"),
        ("format-integer(100,'w;o')", "one hundredth"),
        ("format-integer(-25,'W;o')", "-TWENTY-FIFTH"),
        ("format-integer(2021,'w;o')", "two thousand twenty-first"),
    ] {
        assert_eq!(eval_str(expr, &doc), expected, "{expr}");
    }
}

#[test]
fn integer_subtypes_follow_declarations() {
    let strings = pool();
    let doc = Document::new(&strings);
    for expr in [
        "not(xs:long('1') instance of xs:positiveInteger)",
        "not(1 instance of xs:long)",
        "xs:byte(1) instance of xs:long",
        "xs:positiveInteger(1) instance of xs:nonNegativeInteger",
        "xs:unsignedLong('18446744073709551615') instance of xs:integer",
        "map{xs:int(4):'ok'}?4 eq 'ok'",
        "xs:int(2) + xs:byte(3) eq 5",
        "not(xs:integer(xs:long(1)) instance of xs:long)",
    ] {
        assert_eq!(eval_str(expr, &doc), "true", "{expr}");
    }
}

#[test]
fn static_errors_in_unused_expressions() {
    let strings = pool();
    let doc = Document::new(&strings);
    for expr in [
        "if (true()) then 1 else let $unbound:x := 2 return $unbound:x",
        "false() and exists($missing:x)",
        "for $x in () return missing:foo()",
    ] {
        assert_eq!(
            evaluate(expr, &doc).unwrap_err().code(),
            ErrorCode::Xpst0081,
            "{expr}"
        );
    }
    assert_eq!(
        evaluate("array:filter(['abc'],upper-case#1)", &doc)
            .unwrap_err()
            .code(),
        ErrorCode::Xpty0004
    );
}

#[cfg(feature = "xml")]
#[test]
fn xml_id_whitespace() {
    let strings = pool();
    let doc = Document::parse_xml(
        &strings,
        br#"<r xml:id="   abc   " id="   abc   "/>"#,
    )
    .unwrap();
    assert_eq!(eval_str("string(id('abc')/@xml:id)", &doc), "abc");
    assert_eq!(eval_str("string(/r/@id)", &doc), "   abc   ");
}

#[cfg(all(feature = "xml", feature = "xslt"))]
#[test]
fn transform_from_xpath() {
    let strings = pool();
    let doc = Document::parse_xml(&strings, b"<input>hello</input>").unwrap();
    let sheet = r#"<xsl:stylesheet version="3.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
      <xsl:param name="suffix"/>
      <xsl:template match="/"><out><xsl:value-of select="concat(input,$suffix)"/></out></xsl:template>
      <xsl:template name="main"><named/></xsl:template>
    </xsl:stylesheet>"#;
    let expr = format!(
        r#"transform#1(map {{
        'stylesheet-text':'{sheet}', 'source-node':.,
        'stylesheet-params':map {{QName('', 'suffix'):'!'}}
    }})?output/out/string()"#
    );
    assert_eq!(eval_str(&expr, &doc), "hello!");
    let expr = format!(
        r#"transform(map {{
        'stylesheet-node':parse-xml('{sheet}'),
        'initial-template':QName('', 'main'),
        'delivery-format':'serialized'
    }})?output"#
    );
    // omit-xml-declaration is "no" unless xsl:output says otherwise.
    assert_eq!(
        eval_str(&expr, &doc),
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><named/>"
    );
    assert_eq!(
        evaluate("transform(map{})", &doc).unwrap_err().code().as_str(),
        "FOXT0002"
    );
}

#[cfg(all(feature = "xml", feature = "xslt"))]
#[test]
fn transform_result_documents_and_parameters() {
    let strings = pool();
    let doc = Document::parse_xml(&strings, b"<input>hello</input>").unwrap();
    let expr = r#"let $r := transform(map {
        'stylesheet-text':'<xsl:stylesheet version="3.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
            <xsl:param name="prefix" static="yes" />
            <xsl:template match="input">
                <xsl:param name="suffix" tunnel="yes"/>
                <out><xsl:value-of select="concat($prefix, ., $suffix)"/></out>
                <xsl:result-document href="other.xml"><out>second</out></xsl:result-document>
            </xsl:template>
        </xsl:stylesheet>',
        'source-node':/input,
        'static-params':map {QName('', 'prefix'):'say '},
        'tunnel-params':map {QName('', 'suffix'):'!'},
        'base-output-uri':'https://example.org/main.xml',
        'post-process':function($uri, $doc){string($doc/out)}
    }) return ($r('https://example.org/main.xml'),$r('https://example.org/other.xml'))"#;
    assert_eq!(eval_str(expr, &doc), "say hello!,second");
}

#[cfg(all(feature = "xml", feature = "xslt"))]
#[test]
fn transform_result_document_without_href() {
    let strings = pool();
    let doc = Document::parse_xml(&strings, b"<r/>").unwrap();
    let expr = r#"let $r := transform(map {
        'stylesheet-text':'<xsl:stylesheet version="3.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
            <xsl:template match="/">
                <xsl:result-document><out>main</out></xsl:result-document>
            </xsl:template>
        </xsl:stylesheet>',
        'source-node':/}) return (map:keys($r), string($r?output))"#;
    assert_eq!(eval_str(expr, &doc), "output,main");
}

#[cfg(all(feature = "xml", feature = "xslt"))]
#[test]
fn transform_fragment_keeps_source_tree() {
    let strings = pool();
    let doc = Document::parse_xml(&strings, b"<r/>").unwrap();
    let expr = r#"let $src := parse-xml-fragment('<doc>text</doc><out xmlns:xsl="http://www.w3.org/1999/XSL/Transform" xsl:version="3.0"><xsl:value-of select="/doc"/></out>')
        return transform(map{'stylesheet-node':$src/out,'source-node':$src})?output/out/string()"#;
    assert_eq!(eval_str(expr, &doc), "text");
}

#[cfg(all(feature = "xml", feature = "xslt"))]
#[test]
fn transform_compiles_shadow_match() {
    let strings = pool();
    let doc = Document::parse_xml(&strings, b"<input/>").unwrap();
    let expr = r#"transform(map {
        'stylesheet-text':'<xsl:stylesheet version="3.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
            <xsl:param name="pattern" static="yes"/>
            <xsl:template _match="{$pattern}"><hit/></xsl:template>
        </xsl:stylesheet>',
        'source-node':.,
        'static-params':map {QName('', 'pattern'):'input'}
    })?output/hit/name()"#;
    assert_eq!(eval_str(expr, &doc), "hit");
    for bad in ["root($v)", "doc()", "doc((\"x\"))", "$missing", "bad:name"] {
        let expr = expr.replace("'input'", &format!("'{bad}'"));
        assert!(evaluate(&expr, &doc).is_err(), "{bad}");
    }
}

#[test]
fn date_words_and_regex_assertions() {
    let strings = pool();
    let doc = Document::new(&strings);
    assert_eq!(
        eval_str(
            "format-date(xs:date('2001-01-21'), '[DWwo] [Dw] [YW]')",
            &doc
        ),
        "Twenty-First twenty-one TWO THOUSAND ONE"
    );
    for expr in [
        r"matches(' α!', '\bα\b')",
        r"matches('æβ', 'æ\Bβ')",
        r"not(matches('abc', 'a\bb'))",
        r"matches('abc', 'a(?=bc)b(?!x)c')",
        r"not(matches('abc', 'a(?!bc)b'))",
        r"matches('abc', 'a(?=(b))\1c')",
        r"matches('abc', 'a(?<mid>b)c')",
    ] {
        assert_eq!(eval_str(expr, &doc), "true", "{expr}");
    }
}

#[cfg(all(feature = "xml", feature = "xslt"))]
#[test]
fn transform_raw_sequence() {
    let strings = pool();
    let doc = Document::parse_xml(&strings, b"<input/>").unwrap();
    let expr = r#"let $s := parse-xml('<src/>'),
    $r := transform(map{
        'stylesheet-text':'<xsl:stylesheet version="3.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
          <xsl:template match="/">
            <xsl:sequence select="(1, src)"/>
            <out>abc</out>
            <xsl:sequence select="map{&quot;num&quot;:2}"/>
            <xsl:result-document href="other"><xsl:sequence select="3"/></xsl:result-document>
          </xsl:template>
        </xsl:stylesheet>',
        'delivery-format':'raw','base-output-uri':'https://example.org/main','source-node':$s
    }),$v := $r('https://example.org/main')
    return ($v[1] instance of xs:integer, $v[2] is $s/src, $v[3]/string(), empty($v[3]/parent::node()), $v[4]?num, $r('https://example.org/other') instance of xs:integer)"#;
    assert_eq!(eval_str(expr, &doc), "true,true,abc,true,2,true");
}

#[test]
fn xpath31_function_compatibility_is_opt_in() {
    let strings = pool();
    let doc = Document::new(&strings);
    let mut sc = StaticContext::new();
    sc.set_xpath31_compatibility(true);
    let legacy = DynamicContext::from_doc(&doc).with_static(sc);
    for (expr, code) in [
        ("compare(1, 2)", ErrorCode::Xpty0004),
        ("filter(1, function($x){()})", ErrorCode::Xpty0004),
        (r"matches('a','\ba')", ErrorCode::Forx0002),
        ("matches('a','(?=a)')", ErrorCode::Forx0002),
        ("matches('a','(?<letter>a)')", ErrorCode::Forx0002),
    ] {
        let expr = parse(expr).unwrap();
        assert_eq!(expr.evaluate(&legacy).unwrap_err().code(), code);
        expr.evaluate(&DynamicContext::from_doc(&doc)).unwrap();
    }
}

#[test]
fn record_conversion_and_instance_tests() {
    let strings = pool();
    let doc = Document::new(&strings);
    let expr = r#"let $f := function($r as record(x as xs:double, y)) { $r },
        $map := map{'x':1}, $coerced := $f($map)
        return ($map instance of record(x as xs:double, y),
                $coerced instance of record(y, x as xs:double),
                map:contains($coerced,'y'), empty($coerced?y))"#;
    assert_eq!(eval_str(expr, &doc), "false,true,true,true");
    assert_eq!(
        parse("1 instance of record(x,x)").unwrap_err().code(),
        ErrorCode::Xpst0021
    );
    assert_eq!(
        evaluate("function($r as record(x)) { $r }(map{'x':1,'y':2})", &doc)
            .unwrap_err()
            .code(),
        ErrorCode::Xpty0004
    );
}

#[cfg(all(feature = "xml", feature = "xslt"))]
#[test]
fn transform_initial_function_and_serialization() {
    let strings = pool();
    let doc = Document::new(&strings);
    let expr = r#"let $sheet := '<xsl:stylesheet version="3.0" xmlns:f="urn:f" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
        <xsl:character-map name="chars">
          <xsl:output-character character="*" string="star"/>
          <xsl:output-character character="-" string="minus"/>
        </xsl:character-map>
        <xsl:output use-character-maps="chars" cdata-section-elements="a"/>
        <xsl:function name="f:x" visibility="public">
          <xsl:param name="n"/>
          <out><a>abc</a><b>def</b><c>*-</c><xsl:value-of select="$n"/></out>
        </xsl:function>
    </xsl:stylesheet>'
    return transform(map {
        'stylesheet-text':$sheet,
        'initial-function':QName('urn:f','x'), 'function-params':[42],
        'delivery-format':'serialized',
        'serialization-params': map{
           'cdata-section-elements': QName('','b'),
           'use-character-maps':map{'*':'override'}
        }
    })?output"#;
    let result = eval_str(expr, &doc);
    assert!(result.contains("<![CDATA[abc]]>"), "{result}");
    assert!(result.contains("<![CDATA[def]]>"), "{result}");
    assert!(result.contains("overrideminus</c>42"), "{result}");
    assert!(evaluate(&expr.replace("public", "private"), &doc).is_err());
}

#[test]
fn node_sets_merge_overlaps_in_document_order() {
    let strings = pool();
    let doc = Document::parse_xml(
        &strings,
        br#"<r a="A"><n>1</n><n>2</n><n>3</n><n>4</n><n>5</n></r>"#,
    )
    .unwrap();
    let left = "(/r/n[4], /r/n[2], /r/n[2], /r/@a)";
    let right = "(/r/n[5], /r/n[2], /r/n[1])";
    for (op, expected) in
        [("|", "A,1,2,4,5"), ("intersect", "2"), ("except", "A,4")]
    {
        assert_eq!(eval_str(&format!("{left} {op} {right}"), &doc), expected);
    }
    assert_eq!(
        eval_str("/r/n[5]/preceding-sibling::*[position() <= 2]", &doc),
        "3,4"
    );
    assert_eq!(eval_str("/r/n[1] | ()", &doc), "1");
    assert_eq!(eval_str("() except /r/n", &doc), "");
    assert_eq!(eval_str("(/r/n[4], /r/n[1], /r/n[4])/self::*", &doc), "1,4");
}

#[test]
fn named_steps_and_nearest_element_siblings() {
    let strings = pool();
    let doc = Document::parse_xml(&strings,
        br#"<r xmlns:p="urn:p"><p:a id="1" p:id="A"/>text<!--x--><b/><p:a id="2" p:id="B"/><p:a id="3"/></r>"#).unwrap();
    assert_eq!(eval_str("/r/*/@Q{urn:p}id", &doc), "A,B");
    assert_eq!(eval_str("/r/*/@id", &doc), "1,2,3");
    assert_eq!(eval_str("descendant::Q{urn:p}a/@id", &doc), "1,2,3");
    assert_eq!(eval_str("/r/b/preceding-sibling::*[1]/@id", &doc), "1");
    assert_eq!(
        eval_str("/r/b/following-sibling::Q{urn:p}a[1]/@id", &doc),
        "2"
    );
    assert_eq!(eval_str("/r/b/following-sibling::*[1][@id='3']", &doc), "");
    assert_eq!(
        eval_str("/r/b/following-sibling::*[@id='3'][1]/@id", &doc),
        "3"
    );
    assert_eq!(eval_str("/r/b/preceding-sibling::node()[1]", &doc), "x");
    assert_eq!(eval_str("/r/*/@id/following-sibling::*[1]", &doc), "");
    assert_eq!(eval_str("/r/*/missing", &doc), "");
}

#[test]
fn names_are_local_to_each_document_pool() {
    use exege::xdm::{Item, Node, Sequence};
    let (a, b) = (pool(), pool());
    let one = Document::parse_xml(&a, b"<r><name/></r>").unwrap();
    let two = Document::parse_xml(&b, b"<r><other/><name/></r>").unwrap();
    let mut docs = DocSet::new();
    let roots = [&one, &two]
        .into_iter()
        .map(|doc| Item::Node(Node::dom(docs.add(doc), doc.root().unwrap())))
        .collect::<Sequence>();
    let mut ctx = DynamicContext::new(docs);
    ctx.bind_var(exi::OwnedName::new("", "roots"), roots);
    let names =
        parse("$roots/name ! local-name()").unwrap().evaluate(&ctx).unwrap();
    assert_eq!(names.len(), 2);
    assert!(
        names.iter().all(|i| i.as_atomic() == Some(&Atomic::string("name")))
    );
}

#[test]
fn distinct_values_ignores_numeric_types() {
    let ctx = DynamicContext::new(DocSet::new());
    for (expr, n) in [
        // XPath 4.0 compares numbers exactly.
        ("count(distinct-values((1.2, xs:float('1.2'))))", 2),
        ("count(distinct-values((1, 1.0, 1e0, 2)))", 2),
        ("count(distinct-values(('a', xs:token('a'), xs:anyURI('a'))))", 1),
        ("count(distinct-values((number('NaN'), number('x'), 0, -0e0)))", 2),
    ] {
        let out = parse(expr).unwrap().evaluate(&ctx).unwrap();
        assert_eq!(
            out.first().unwrap().as_atomic(),
            Some(&Atomic::integer(n)),
            "{expr}"
        );
    }
}

#[test]
fn axis_positions_apply_in_proximity_order() {
    let strings = pool();
    let doc = Document::parse_xml(
        &strings,
        br#"<r><a><v>1</v><v>2</v></a><a><v>3</v></a><b>4</b></r>"#,
    )
    .unwrap();
    for (expr, want) in [
        ("descendant::v[2]", "2"),
        ("//v[1]", "1,3"),
        ("descendant::v[2][last() = 1]", "2"),
        ("descendant::v[. != 1][2]", "3"),
        ("descendant::v[0]", ""),
        ("descendant::v[99]", ""),
        ("/r/b/preceding::v[2]", "2"),
        ("/r/b/preceding::v", "1,2,3"),
        ("/r/a[1]/following::*[2]", "3"),
        ("/r/a[2]/descendant-or-self::*[1]/name()", "a"),
        ("/r/a/v/ancestor::*[2]/name()", "r"),
        ("/r/a[1]/descendant::text()", "1,2"),
        ("(/r/b, /r/a[2]/v, /r/a[1]/v[1], /r/a[1]/v[2])/self::*", "1,2,3,4"),
    ] {
        assert_eq!(eval_str(expr, &doc), want, "{expr}");
    }
}

#[test]
fn casts_need_an_atomic_type() {
    for expr in ["1 castable as node()", "'a' cast as item()"] {
        assert_eq!(parse(expr).unwrap_err().code(), ErrorCode::Xpst0003);
    }
}

#[test]
fn axis_text_runs_keep_the_first_nonempty_node() {
    let strings = pool();
    let mut doc = Document::new(&strings);
    let root = doc.new_element("r").unwrap();
    doc.set_root(root).unwrap();
    for text in ["", "one", "two", ""] {
        let t = doc.new_text(text);
        doc.append_child(root, t).unwrap();
    }
    let end = doc.new_element("end").unwrap();
    doc.append_child(root, end).unwrap();
    assert_eq!(eval_str("descendant::text()", &doc), "onetwo");
    assert_eq!(
        eval_str("/r/end/preceding-sibling::node()[1]", &doc),
        "onetwo"
    );
    assert_eq!(
        eval_str("/r/text()/following-sibling::node()[1]/name()", &doc),
        "end"
    );
}

#[test]
fn compiled_xpath_keeps_static_names_and_reads_dynamic_values() {
    let mut sc = StaticContext::new();
    sc.bind_namespace("p", "urn:a");
    sc.set_default_element_namespace("urn:r");
    let query =
        sc.compile("/r/p:n[@id=$id]/@v ! (xs:integer(.) + 2 * 3)").unwrap();
    sc.bind_namespace("p", "urn:b");
    for (id, expected) in [("a", 7), ("b", 8)] {
        let strings = pool();
        let doc = Document::parse_xml(&strings, br#"<r xmlns="urn:r" xmlns:a="urn:a"><a:n id="a" v="1"/><a:n id="b" v="2"/></r>"#).unwrap();
        let mut ctx = DynamicContext::from_doc(&doc).with_static(sc.clone());
        ctx.bind_var(exi::OwnedName::new("", "id"), Atomic::string(id).into());
        let result = query.evaluate(&ctx).unwrap();
        assert_eq!(
            result.first().unwrap().as_atomic(),
            Some(&Atomic::integer(expected))
        );
    }
    assert_eq!(
        sc.compile("if (true()) then 1 else missing:x").unwrap_err().code(),
        ErrorCode::Xpst0081
    );
    let ctx = DynamicContext::new(DocSet::new());
    let skipped = sc.compile("if (true()) then 7 else 1 idiv 0").unwrap();
    assert_eq!(
        skipped.evaluate(&ctx).unwrap().first().unwrap().as_atomic(),
        Some(&Atomic::integer(7))
    );
    assert_eq!(
        sc.compile("1 idiv 0").unwrap().evaluate(&ctx).unwrap_err().code(),
        ErrorCode::Foar0001
    );
}

#[test]
fn range_positions_do_not_materialize_unselected_items() {
    let ctx = DynamicContext::new(DocSet::new()).with_max_sequence_len(2);
    for expr in [
        "(10 to 3000000000)[3] eq 12",
        "(1 to 3000000000)[2999999999][1] eq 2999999999",
        "empty((1 to 3000000000)[0])",
        "empty((1 to 3000000000)[3000000001])",
        "empty((4 to 3)[1])",
        "head(42 to 3000000000) eq 42",
        "exists(1 to 3000000000)",
        "not(empty(1 to 3000000000))",
        "(1000000000000000000000 to 1000000000000000000042)[3] eq 1000000000000000000002",
    ] {
        assert!(
            parse(expr)
                .unwrap()
                .evaluate(&ctx)
                .unwrap()
                .effective_boolean_value()
                .unwrap(),
            "{expr}"
        );
    }
    assert_eq!(
        parse("1 to 3000000000").unwrap().evaluate(&ctx).unwrap_err().code(),
        ErrorCode::LimitExceeded
    );
}

#[test]
fn compiled_arithmetic_uses_xpath_1_compatibility_mode() {
    let mut sc = StaticContext::new();
    sc.set_compat(true);
    let ctx = DynamicContext::new(DocSet::new()).with_static(sc.clone());
    for expr in ["1 div 3", "9007199254740993 + 0", "1 div 0"] {
        let compiled = sc.compile(expr).unwrap().evaluate(&ctx).unwrap();
        let direct = parse(expr).unwrap().evaluate(&ctx).unwrap();
        assert_eq!(
            compiled.first().unwrap().as_atomic(),
            direct.first().unwrap().as_atomic(),
            "{expr}"
        );
    }
}

/// Evaluates to one string, or the code of the error.
#[cfg(feature = "xml")]
fn answer(expr: &str) -> String {
    let strings = pool();
    let ctx = DynamicContext::new(DocSet::new().with_strings(&strings));
    match parse(expr).and_then(|e| e.evaluate(&ctx)) {
        Ok(seq) => seq
            .iter()
            .map(|i| match i {
                exege::xdm::Item::Atomic(a) => a.to_xpath_string(),
                other => panic!("{expr}: {other:?}"),
            })
            .collect::<Vec<_>>()
            .join(","),
        Err(e) => e.code().to_string(),
    }
}

#[cfg(feature = "xml")]
fn check(cases: &[(&str, &str)]) {
    for (expr, want) in cases {
        assert_eq!(answer(expr), *want, "{expr}");
    }
}

#[test]
#[cfg(feature = "xml")]
fn invisible_xml() {
    check(&[
        (
            "serialize(invisible-xml('S: A+. A: [\"a\"-\"c\"].')('ab'))",
            "<S><A>a</A><A>b</A></S>",
        ),
        ("invisible-xml('S: \"a\".')('b')/*/@*:state ! string()", "failed"),
        (
            "invisible-xml('S: \"a\".', {'fail-on-error': true()})('b')",
            "FOIX0002",
        ),
        ("invisible-xml('S: T.')", "FOIX0001"),
    ]);
}

#[test]
#[cfg(feature = "xml")]
fn dtd_validation_and_id_types() {
    let doc = "<!DOCTYPE a [<!ELEMENT a (b*)><!ELEMENT b EMPTY>\
               <!ATTLIST b k ID #REQUIRED r IDREF #IMPLIED>]>";
    let parse = |body: &str| {
        format!("parse-xml('{doc}{body}', {{'dtd-validation': true()}})")
    };
    let good = parse("<a><b k=\"x\"/><b k=\"y\" r=\"x\"/></a>");
    check(&[
        (&format!("count({good}//b)"), "2"),
        (&format!("{good} ! id('x', .)/@k ! string()"), "x"),
        (&format!("{good} ! idref('x', .)/../@k ! string()"), "y"),
        (&parse("<a><c/></a>"), "FODC0007"),
    ]);
}

#[test]
#[cfg(feature = "xml")]
fn external_entities_need_trust() {
    check(&[(
        "parse-xml('<!DOCTYPE a [<!ENTITY e SYSTEM \"e.txt\">]><a>&e;</a>')",
        "FODC0016",
    )]);
}

#[test]
#[cfg(feature = "xml")]
fn placeholders_keep_the_order_of_the_parameters() {
    check(&[
        ("substring(length := ?, value := 'abcd', start := 2)(2)", "bc"),
        ("concat(?, 'b')('a')", "ab"),
    ]);
}

#[test]
#[cfg(feature = "xml")]
fn positions_are_found_without_the_rest() {
    check(&[
        ("(1, 2, error())[2]", "2"),
        ("('a', error())[position() = 1]", "a"),
        ("(1, 2, 3)[last()]", "3"),
        ("(1, 2, error())[4]", "FOER0000"),
    ]);
}

#[test]
#[cfg(feature = "xml")]
fn graphemes_follow_unicode() {
    check(&[
        ("count(graphemes('e&#x301;'))", "8"),
        ("count(graphemes(char(0x65) || char(0x301)))", "1"),
        // Two flags, a family, and a conjunct.
        ("graphemes(char(0x1F1EB) || char(0x1F1F7) || 'a') => count()", "2"),
        (
            "count(graphemes(char(0x1F468) || char(0x200D) \
             || char(0x1F469)))",
            "1",
        ),
        ("count(graphemes(char(0x915) || char(0x94D) || char(0x924)))", "1"),
        ("count(graphemes(char(0xAC01) || char(0xAC00)))", "2"),
    ]);
}

#[test]
#[cfg(feature = "xml")]
fn nodes_in_jnodes_and_instructions() {
    check(&[
        ("serialize(jtree(parse-xml('<a><b/></a>')))", "<a><b/></a>"),
        (
            "string(update(parse-xml('<a><?p v?></a>'), \
             fn { .//processing-instruction() }, \
             {'replace-value': ' y'})//processing-instruction())",
            " y",
        ),
        (
            "for $i in 1 to 2 return generate-id(jtree({'a': $i})/a) \
             => distinct-values() => count()",
            "1,1",
        ),
    ]);
}

#[test]
#[cfg(feature = "xml")]
fn backwards_accents_and_namespaces() {
    let uca = "http://www.w3.org/2013/collation/UCA?strength=tertiary";
    check(&[
        (&format!("compare('côte', 'coté', '{uca}')"), "1"),
        (&format!("compare('côte', 'coté', '{uca};backwards=yes')"), "-1"),
        ("count(parse-xml('<a xmlns:b=\"c\"/>')/*/namespace-node())", "2"),
    ]);
}

#[test]
#[cfg(all(feature = "html", feature = "xml"))]
fn strict_html() {
    check(&[
        (
            "parse-html('<!DOCTYPE html><p>a', {'fail-on-error': true()}) \
             => string()",
            "a",
        ),
        ("parse-html('<p>a</b>', {'fail-on-error': true()})", "FODC0011"),
    ]);
}

#[test]
#[cfg(all(feature = "xslt", feature = "xml"))]
fn untrusted_stylesheets_read_nothing() {
    use exege::xpath::TextResolver;
    struct One;
    impl TextResolver for One {
        fn text(&self, _: &str, _: Option<&str>) -> exege::Result<String> {
            Ok("read".into())
        }
    }
    let strings = pool();
    let ctx = DynamicContext::new(DocSet::new().with_strings(&strings))
        .with_text_resolver(std::rc::Rc::new(One));
    let run = |options: &str| {
        let expr = format!(
            "string(transform({{'stylesheet-text': '\
             <x:stylesheet version=\"4.0\" \
             xmlns:x=\"http://www.w3.org/1999/XSL/Transform\">\
             <x:template name=\"x:initial-template\"><a>\
             <x:value-of select=\"unparsed-text(&quot;urn:a&quot;)\"/>\
             </a></x:template></x:stylesheet>'{options}}})?output)"
        );
        parse(&expr)
            .and_then(|e| e.evaluate(&ctx))
            .map(|v| v.first().unwrap().as_atomic().unwrap().to_xpath_string())
            .map_err(|e| e.code())
    };
    assert_eq!(run(", 'trusted': true()"), Ok("read".to_string()));
    assert_eq!(run(""), Err(ErrorCode::Fout1170));
}

#[test]
#[cfg(feature = "xml")]
fn constructors_need_no_xquery() {
    check(&[
        (
            "serialize(element #a { attribute #b { 1 }, 'c' })",
            "<a b=\"1\">c</a>",
        ),
        (
            "serialize(update(parse-xml('<a><b>1</b></a>'), fn { .//b }, \
             {'replace-value': 2}))",
            "<a><b>2</b></a>",
        ),
    ]);
}

#[test]
fn long_ranges_are_not_built() {
    let strings = pool();
    let doc = Document::new(&strings);
    for (expr, want) in [
        ("head(drop-while(1 to 1000000000, fn { . lt 3 }))", "3"),
        (
            "count(drop-while(1 to 1000000000, fn($i, $p) { $p < 5 }))",
            "999999996",
        ),
        ("take-while(5 to 1000000000, fn { . lt 8 })", "5,6,7"),
        ("take-while(1 to 3, fn { true() })", "1,2,3"),
        ("count(drop-while(1 to 3, fn { true() }))", "0"),
        ("count(take-while(1 to 3, fn { () }))", "0"),
        ("count(tail(1 to 1000000000))", "999999999"),
        ("count(trunk(1 to 1000000000))", "999999999"),
        ("head(tail(1 to 1000000000))", "2"),
        ("count(tail(1 to 1))", "0"),
        ("count(tail(1 to 0))", "0"),
        ("trunk(1 to 3)", "1,2"),
        (
            "count(tail(170141183460469231731687303715884105727 to 170141183460469231731687303715884105727))",
            "0",
        ),
        (
            "count(drop-while(170141183460469231731687303715884105727 to 170141183460469231731687303715884105727, fn { true() }))",
            "0",
        ),
        (
            "count(trunk((-170141183460469231731687303715884105727) to (-170141183460469231731687303715884105727)))",
            "0",
        ),
        (
            "count(take-while((-170141183460469231731687303715884105727) to 0, fn { false() }))",
            "0",
        ),
        ("count(trunk(3 to 1))", "0"),
        ("head(subsequence(1 to 10, length := 3, start := 5))", "5"),
        ("starts-with-subsequence(1 to 1000000000, 1 to 10)", "true"),
        ("starts-with-subsequence(1 to 1000000000, -1)", "false"),
        ("starts-with-subsequence(1 to 1000000000, ())", "true"),
        ("starts-with-subsequence(1 to 2, 1 to 3)", "false"),
        ("starts-with-subsequence(1 to 1000000000, 2 to 3, op('<'))", "true"),
        (
            "ends-with-subsequence(1 to 1000000000, 999999990 to 1000000000)",
            "true",
        ),
        ("ends-with-subsequence(1 to 1000000000, 1)", "false"),
        ("ends-with-subsequence(1 to 2, 0 to 2)", "false"),
        ("some $i in 1 to 1000000000 satisfies $i > 5", "true"),
        ("every $i in 1 to 1000000000 satisfies $i < 5", "false"),
        ("some $i in 1 to 5, $j in $i to 5 satisfies $i + $j = 10", "true"),
        ("for $i in 1 to 2, $j in $i to 2 return $i * 10 + $j", "11,12,22"),
        ("fold-left(1 to 5, 0, fn($a, $i) { $a - $i })", "-15"),
        ("fold-right(1 to 5, 0, fn($i, $a) { $i - $a })", "3"),
    ] {
        assert_eq!(eval_str(expr, &doc), want, "{expr}");
    }
    // A loop has the limit that a sequence has.
    for expr in [
        "count(for $i in 1 to 1000000000 return ())",
        "some $i in 1 to 1000000000 satisfies $i < 0",
        "take-while(1 to 1000000000, fn { true() })",
        "fold-left(1 to 1000000000, 0, fn($a, $i) { $a })",
        "count(starts-with-subsequence(1, 1 to 1000000000))",
    ] {
        let parsed = parse(expr).unwrap();
        let ctx = DynamicContext::from_doc(&doc).with_max_sequence_len(1000);
        let e = parsed.evaluate(&ctx).unwrap_err();
        assert_eq!(e.code(), ErrorCode::LimitExceeded, "{expr}");
    }
}

#[test]
fn folds_over_ranges_end_when_nothing_can_change() {
    let strings = pool();
    let doc = Document::new(&strings);
    let n = "1 to 1000000000";
    for (call, want) in [
        (
            "fold-left(N, 0, fn($a, $i) { if ($a > 9) then $a else $a + $i })",
            "10",
        ),
        (
            "fold-left(N, 0, fn($a, $i) { if ($a < 9) then $a + $i else $a })",
            "10",
        ),
        (
            "fold-right(N, 0, fn($i, $a) { if ($a > 9) then $a else $a + 1 })",
            "10",
        ),
        (
            "let $m := 5 return fold-left(N, 0, fn($a, $i) { if ($a gt $m) then $a else $a + 1 })",
            "6",
        ),
        ("fold-left(N, (), fn($a, $i) { if (empty($a)) then $a else 1 })", ""),
    ] {
        assert_eq!(eval_str(&call.replace('N', n), &doc), want, "{call}");
    }
    // These return the same value once, and change it later.
    for (call, want) in [
        (
            "fold-left(1 to 9, 0, fn($a, $i) { if ($i < 5) then $a else $a + 1 })",
            "5",
        ),
        (
            "fold-left(1 to 9, 0, fn($a, $i) { if ($a > 1) then $a else if ($i < 5) then $a else $a + 1 })",
            "2",
        ),
        (
            "fold-right(1 to 9, 0, fn($i, $a) { if ($i > 5) then $a else $a + 1 })",
            "5",
        ),
    ] {
        assert_eq!(eval_str(call, &doc), want, "{call}");
    }
}

#[test]
fn format_number_near_zero() {
    let strings = pool();
    let doc = Document::new(&strings);
    for (expr, want) in [
        ("format-number(4.9E-324, '0.0e0')", "4.9e-324"),
        ("format-number(-4.9E-324, '0.0e0')", "-4.9e-324"),
        ("format-number(4.9E-324, '0e0')", "5e-324"),
        ("format-number(1E-310, '0.0###e0')", "1.0e-310"),
        ("format-number(1.234E-310, '0.0###e0')", "1.234e-310"),
        ("format-number(xs:float('1.4E-45'), '0.0e0')", "1.4e-45"),
        ("format-number(4.9E-324, '0.0')", "0.0"),
        ("format-number(5E-300, '0.0##e0')", "5.0e-300"),
    ] {
        assert_eq!(eval_str(expr, &doc), want, "{expr}");
    }
}

#[test]
fn sorts_are_stable_for_every_kind_of_key() {
    let strings = pool();
    let doc = Document::new(&strings);
    for (expr, want) in [
        ("sort((3, 1, 2))", "1,2,3"),
        ("sort((3, 1.5, 2e0, 1))", "1,1.5,2,3"),
        ("sort((9223372036854775808, 1, -5))", "-5,1,9223372036854775808"),
        ("sort(('b', 'a', 'B', ''))", ",B,a,b"),
        ("sort((25, 11, 32, 21, 13), (), fn { . mod 10 })", "11,21,32,13,25"),
        (
            "sort-by((25, 11, 32, 21, 13), { 'key': fn { . mod 10 }, \
             'order': 'descending' })",
            "25,13,32,11,21",
        ),
        (
            "sort-by(('bb', 'a', 'cc', 'd'), ({ 'key': string-length#1, \
             'order': 'descending' }, { 'order': 'descending' }))",
            "cc,bb,d,a",
        ),
        (
            "sort((1, 2, 3, 4, 5), (), fn { if (. < 3) then () else 1 })",
            "1,2,3,4,5",
        ),
        ("sort-with((5, 3, 4, 1, 2), fn($a, $b) { $a - $b })", "1,2,3,4,5"),
        // No order at all: any result, but no failure.
        ("count(sort-with(1 to 100, fn($a, $b) { 1 }))", "100"),
        ("array:sort([3, 1, 2]) ? *", "1,2,3"),
        ("count(sort(()))", "0"),
    ] {
        assert_eq!(eval_str(expr, &doc), want, "{expr}");
    }
    let e = evaluate("sort((1, 'a', 2))", &doc).unwrap_err();
    assert_eq!(e.code(), ErrorCode::Xpty0004);
}

#[cfg(feature = "xml")]
#[test]
fn dtd_content_models_match_in_little_time() {
    let strings = pool();
    let doc = Document::new(&strings);
    let valid = |model: &str, children: &str| {
        let children: String =
            children.chars().map(|c| format!("<{c}/>")).collect();
        let expr = format!(
            "parse-xml('<!DOCTYPE r [<!ELEMENT r {model}><!ELEMENT a EMPTY>\
             <!ELEMENT b EMPTY><!ELEMENT c EMPTY>]><r>{children}</r>', \
             {{ 'dtd-validation': true() }})"
        );
        match evaluate(&expr, &doc) {
            Ok(_) => true,
            Err(e) => {
                assert_eq!(e.code(), ErrorCode::Fodc0007, "{e}");
                false
            }
        }
    };
    for (model, yes, no) in [
        ("(a)", "a", "|aa|b"),
        ("(a?)", "|a", "aa|b"),
        ("(a*)", "|a|aaa", "b|ab"),
        ("(a+)", "a|aaa", "|ba"),
        ("(a,b?,c)", "ac|abc", "|ab|abbc|cab"),
        ("(a|b)*", "|abba", "c|abc"),
        ("(a|b)+", "a|bab", "|c"),
        ("((a,b)+|c?)", "|ab|abab|c", "a|aba|cc|abc"),
        ("((a*,b?)+,c)", "c|abc|baabc", "|ab|cc"),
        ("((a?,b?)*,(b,c)+)", "bc|bbc|abbcbc", "|b|bcb|c"),
    ] {
        for children in yes.split('|') {
            assert!(valid(model, children), "{model} {children}");
        }
        for children in no.split('|') {
            assert!(!valid(model, children), "{model} {children}");
        }
    }
    // Each level used to double the time.
    let model = format!("{}a{}", "(".repeat(30), ")+".repeat(30));
    assert!(valid(&model, &"a".repeat(60)));
    assert!(!valid(&model, &format!("{}b", "a".repeat(60))));
}

#[test]
fn csv_rows_are_not_padded_without_limit() {
    let strings = pool();
    let doc = Document::new(&strings);
    let table = |columns: usize, rows: usize| {
        let expr = format!(
            "let $nl := char('\\n') return parse-csv(
                string-join((1 to {columns}) ! ',')
                || string-join((1 to {rows}) ! ('x' || $nl)),
                {{ 'trim-rows': true() }})?rows => count()"
        );
        evaluate(&expr, &doc)
    };
    assert_eq!(table(50, 40).unwrap(), Atomic::integer(40).into());
    let e = table(4000, 4000).unwrap_err();
    assert_eq!(e.code(), ErrorCode::LimitExceeded);
}

#[test]
fn json_replaces_characters_xml_cannot_hold() {
    use exege::xpath::json::{Json, JsonOptions, parse};
    for text in ["\"a\u{ffff}\"", r#""a\uFFFF""#] {
        let read = |escape| {
            let options = JsonOptions { escape, ..JsonOptions::default() };
            parse(text, &options, &mut |s| Ok(format!("<{s}>"))).unwrap()
        };
        assert_eq!(read(false), Json::String(r"a<\uFFFF>".into()));
        assert_eq!(read(true), Json::String(r"a\uFFFF".into()));
    }
}

#[cfg(feature = "xml")]
#[test]
fn a_malformed_dtd_is_refused_while_validating() {
    let strings = pool();
    let doc = Document::new(&strings);
    let parse = |head: &str, subset: &str| {
        let xml = format!("<!DOCTYPE r{head} [{subset}<!ELEMENT r ANY>]><r/>")
            .replace('\'', "''");
        let o = "{ 'dtd-validation': true(), 'trust-external': true() }";
        evaluate(&format!("parse-xml('{xml}', {o})"), &doc)
    };
    for (head, subset) in
        [("", ""), (" ", "<!ENTITY % p 'x' ><!ENTITY e \"y\">")]
    {
        parse(head, subset).unwrap();
    }
    for (head, subset) in [
        (" junk", ""),
        (" SYSTEM 'a' junk", ""),
        (" SYSTEM junk 'a'", ""),
        ("", "<!ENTITY % p 'x' junk>"),
        ("", "<!ENTITY e junk 'x'>"),
        ("", "<!ENTITY e SYSTEM 'x' junk>"),
        ("", "<!ENTITYe 'x'>"),
        ("", "<!ENTITY %p 'x'>"),
        ("", "\u{a0}<!ENTITY p 'x'>"),
        ("\u{a0}SYSTEM 'a'", ""),
        ("", "<!-- a -- b -->"),
    ] {
        let e = parse(head, subset).unwrap_err();
        assert_eq!(e.code(), ErrorCode::Fodc0006, "{head} {subset}: {e}");
    }
    let e = evaluate(
        "parse-xml('<!DOCTYPEr [<!ELEMENT r ANY>]><r/>', \
         { 'dtd-validation': true() })",
        &doc,
    );
    assert_eq!(e.unwrap_err().code(), ErrorCode::Fodc0006);
}

#[test]
fn half_surrogate_pairs_are_different_keys() {
    let strings = pool();
    let doc = Document::new(&strings);
    let trip = |keys: &str| {
        evaluate(
            &format!(
                "xml-to-json(json-to-xml('{{\"{keys}\":2}}', \
                 {{ 'escape': true(), 'duplicates': 'retain' }}))"
            ),
            &doc,
        )
    };
    trip(r#"\uDD00":1,"\uDD01"#).unwrap();
    trip(r#"\\uDD00":1,"\uDD00"#).unwrap();
    let e = trip(r#"\uDD00":1,"\udd00"#).unwrap_err();
    assert_eq!(e.code(), ErrorCode::Fojs0006);
}

#[test]
fn ixml_names_may_end_with_a_full_stop() {
    let strings = pool();
    let doc = Document::new(&strings);
    for (grammar, xml) in [
        ("S.: 'a'.", "<S.>a</S.>"),
        ("S: A.. A.: 'a'.", "<S><A.>a</A.></S>"),
        ("S: A., B. A.: 'a'. B: .", "<S><A.>a</A.><B/></S>"),
        ("S: (A. {c})+ . A.='a'.", "<S><A.>a</A.></S>"),
        ("S: A. A: 'a'.", "<S><A>a</A></S>"),
        ("S: A. {c} -A: 'a'.", "<S>a</S>"),
    ] {
        let grammar = grammar.replace('\'', "''");
        let expr = format!("serialize(invisible-xml('{grammar}')('a'))");
        assert_eq!(eval_str(&expr, &doc), xml, "{grammar}");
    }
}

#[test]
#[cfg(feature = "xml")]
fn following_and_preceding_start_at_attributes_and_namespaces() {
    let strings = pool();
    let xml =
        br#"<r><p><q/></p><a xmlns:n="urn:n" x="1"><b/><c/></a><d/></r>"#;
    let doc = Document::parse_xml(&strings, xml).unwrap();
    // The children of the owner follow its attributes and namespaces.
    for from in ["//@x", "//a/namespace::n"] {
        for (axis, names) in [
            ("following", "b c d"),
            ("preceding", "p q"),
            ("following-or-self", "b c d"),
        ] {
            let expr = format!(
                "string-join({from}/{axis}::node()[self::*]/name(), ' ')"
            );
            assert_eq!(eval_str(&expr, &doc), names, "{expr}");
        }
        assert_eq!(
            eval_str(&format!("{from}/following::*[1]/name()"), &doc),
            "b"
        );
    }
    assert_eq!(eval_str("count(//a/following::*)", &doc), "1");
    let alone = "parse-xml('<e y=\"1\"><f/></e>')//@y/following::*/name()";
    assert_eq!(eval_str(alone, &doc), "f");
}

/// Evaluates by the rules of XPath 3.1: the value, or the error code.
fn answer31(expr: &str) -> String {
    let strings = pool();
    let mut sc = StaticContext::new();
    sc.set_xpath31_compatibility(true);
    let docs = DocSet::new().with_strings(&strings);
    let ctx = DynamicContext::new(docs).with_static(sc);
    match exege::xpath::parse_xpath31(expr).and_then(|e| e.evaluate(&ctx)) {
        Ok(v) => {
            let items = v.iter().map(|i| {
                i.as_atomic().map(Atomic::to_xpath_string).unwrap_or_default()
            });
            items.collect::<Vec<_>>().join(" ")
        }
        Err(e) => e.code().as_str().into(),
    }
}

#[test]
fn xpath_31_rules() {
    for (expr, want) in [
        // The types that XSD 1.1 adds.
        ("xs:dateTimeStamp('2026-01-01T00:00:00Z')", "2026-01-01T00:00:00Z"),
        ("'2026-01-01T00:00:00' castable as xs:dateTimeStamp", "false"),
        ("xs:error(())", ""),
        ("xs:error(1)", "FORG0001"),
        // A `let` clause does not follow another.
        ("let $a := 1, $b := $a return $b", "1"),
        ("let $a := 1 let $b := $a return $b", "XPST0003"),
        ("map{} castable as xs:integer", "FOTY0013"),
        ("format-integer(1, '1;o(-en)')", "1st"),
        ("format-integer(1, 'Ww;o(-er)', 'de')", "Erster"),
        (
            "filter#2 instance of function(function(*), item()*) as item()*",
            "false",
        ),
        (
            "filter#2 instance of \
             function(item()*, function(item()*) as xs:boolean) as item()*",
            "true",
        ),
    ] {
        assert_eq!(answer31(expr), want, "{expr}");
    }
}

#[test]
#[cfg(feature = "xml")]
fn long_integers_change_sign() {
    check(&[
        (
            "-340282349999999991754788743781432688640",
            "-340282349999999991754788743781432688640",
        ),
        (
            "abs(-340282349999999991754788743781432688640)",
            "340282349999999991754788743781432688640",
        ),
        ("-xs:short(5)", "-5"),
    ]);
}

#[test]
#[cfg(feature = "xml")]
fn canonical_attributes_keep_greater_than_signs() {
    check(&[(
        "serialize(parse-xml('<a b=\"&gt;\">&gt;</a>'), {'canonical': true()})",
        "<a b=\">\">&gt;</a>",
    )]);
}

/// Values of nodes, and what describes their types, come from the
/// schema that validated them.
#[test]
#[cfg(feature = "xml")]
fn types_that_a_schema_defines() {
    let xsd = br#"<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema">
      <xs:simpleType name="size"><xs:restriction base="xs:integer">
        <xs:maxInclusive value="99"/></xs:restriction></xs:simpleType>
      <xs:simpleType name="sizes"><xs:list itemType="size"/></xs:simpleType>
      <xs:simpleType name="either">
        <xs:union memberTypes="xs:integer xs:date"/></xs:simpleType>
      <xs:simpleType name="ids"><xs:list itemType="xs:ID"/></xs:simpleType>
      <xs:element name="r"><xs:complexType><xs:sequence>
        <xs:element name="one" type="size"/>
        <xs:element name="many" type="sizes"/>
        <xs:element name="day" type="either"/>
        <xs:element name="name" type="xs:QName"/>
        <xs:element name="id" type="ids" maxOccurs="2"/>
      </xs:sequence></xs:complexType></xs:element>
    </xs:schema>"#;
    let xml = br#"<r xmlns:p="urn:p"><one>7</one><many>1 2 3</many>
      <day>2026-01-02</day><name>p:n</name><id>x</id><id>y z</id></r>"#;
    let strings = pool();
    let set = exi::grammar::GrammarSet::from_xsd(xsd).unwrap();
    let set = std::sync::Arc::new(set);
    let doc = Document::parse_xml(&strings, xml).unwrap();
    let found = {
        let grammars = set.attach(&strings).unwrap();
        doc.validate(&grammars, exi::validate::ValidationMode::Strict)
    };
    let found = found.unwrap();
    let node = doc.document_node();
    let mut docs = DocSet::new().with_strings(&strings);
    let id = docs.add_validated(doc, found, set.clone());
    let ctx = DynamicContext::new(docs)
        .with_static(StaticContext::new().with_schema(set))
        .with_context_item(exege::xdm::Node::dom(id, node).into());
    for (expr, want) in [
        ("data(//one) instance of xs:integer", "true"),
        ("sum(//many)", "6"),
        ("data(//day) instance of xs:date", "true"),
        ("namespace-uri-from-QName(//name)", "urn:p"),
        // A list is an ID only when it has one item.
        ("count(element-with-id('x')), count(id('y'))", "1 0"),
        ("string(node-type-annotation(//one)?name)", "size"),
        ("string(atomic-type-annotation(//one)?name)", "size"),
        ("string(node-type-annotation(//one)?base-type()?name)", "xs:integer"),
        ("node-type-annotation(//one)?constructor('8')", "8"),
        ("node-type-annotation(//many)?variety", "list"),
        ("string(schema-type(#sizes)?members()?name)", "size"),
        ("count(schema-type(#either)?members())", "2"),
    ] {
        let value = parse(expr).and_then(|e| e.evaluate(&ctx));
        let value = value.unwrap_or_else(|e| panic!("{expr}: {e}"));
        let items: Vec<_> = value
            .iter()
            .map(|i| i.as_atomic().unwrap().to_xpath_string())
            .collect();
        assert_eq!(items.join(" "), want, "{expr}");
    }
}

/// F&O 4.0 §14.6.6: the types of a schema decide how elements are
/// converted.
#[cfg(all(feature = "std", feature = "xml"))]
#[test]
fn element_to_map_uses_schema_types() {
    let xsd = br#"<xs:schema
      xmlns:xs="http://www.w3.org/2001/XMLSchema">
      <xs:element name="r"><xs:complexType><xs:sequence>
        <xs:element name="flag" type="xs:boolean"/>
        <xs:element name="day" type="xs:date" nillable="true"
          maxOccurs="2"/>
        <xs:element name="many"><xs:simpleType>
          <xs:list itemType="xs:integer"/></xs:simpleType></xs:element>
      </xs:sequence><xs:attribute name="n" type="xs:string"/>
      </xs:complexType></xs:element>
    </xs:schema>"#;
    let xml = br#"<r n="7"
      xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"
      ><flag>0</flag><day>2026-01-02</day><day xsi:nil="true"
      /><many>5</many></r>"#;
    let strings = pool();
    let set = exi::grammar::GrammarSet::from_xsd(xsd).unwrap();
    let set = std::sync::Arc::new(set);
    let doc = Document::parse_xml(&strings, xml).unwrap();
    let found = {
        let grammars = set.attach(&strings).unwrap();
        doc.validate(&grammars, exi::validate::ValidationMode::Strict)
    };
    let found = found.unwrap();
    let node = doc.document_node();
    let mut docs = DocSet::new().with_strings(&strings);
    let id = docs.add_validated(doc, found, set.clone());
    let ctx = DynamicContext::new(docs)
        .with_static(StaticContext::new().with_schema(set))
        .with_context_item(exege::xdm::Node::dom(id, node).into());
    for (expr, want) in [
        ("element-to-map(//flag)", "{'flag': false()}"),
        ("element-to-map(//day[1])", "{'day': xs:date('2026-01-02')}"),
        ("element-to-map(//day[2])", "{'day': #fn:null}"),
        ("element-to-map(//many)", "{'many': [5]}"),
        // The string "7" is not taken for a number.
        ("element-to-map(/)?r(1)", "{'@n': '7'}"),
        // A plan for the name wins over the type, `*` does not.
        (
            "element-to-map(//flag, {'plan': {'flag':
               {'layout': 'simple', 'type': 'integer'}}})",
            "{'flag': 0}",
        ),
        (
            "element-to-map(//flag, {'plan': {'*': {'layout': 'xml'}}})",
            "{'flag': false()}",
        ),
    ] {
        let test = format!("deep-equal({expr}, {want})");
        let value = parse(&test).and_then(|e| e.evaluate(&ctx));
        let value = value.unwrap_or_else(|e| panic!("{expr}: {e}"));
        let same = value.first().unwrap().as_atomic().unwrap();
        assert_eq!(same.to_xpath_string(), "true", "{expr}");
    }
}

/// XPath 4.0, `schema-element()`: `nillable` counts where the node's own name is
/// declared, not at the head of its substitution group.
#[cfg(all(feature = "std", feature = "xml"))]
#[test]
fn schema_element_uses_the_declaration_of_the_node() {
    let xsd = br#"<xs:schema
      xmlns:xs="http://www.w3.org/2001/XMLSchema">
      <xs:element name="h1" type="xs:date" nillable="true"/>
      <xs:element name="h2" type="xs:date" nillable="true"/>
      <xs:element name="no" substitutionGroup="h1 h2" type="xs:date"/>
      <xs:element name="yes" substitutionGroup="h1 h2" type="xs:date"
        nillable="true"/>
      <xs:element name="own" substitutionGroup="h1 h2"><xs:simpleType>
        <xs:restriction base="xs:date"/></xs:simpleType></xs:element>
      <xs:element name="r"><xs:complexType><xs:sequence>
        <xs:element name="no" type="xs:date" nillable="true"/>
        <xs:element name="yes" type="xs:date" nillable="true"/>
      </xs:sequence></xs:complexType></xs:element>
    </xs:schema>"#;
    let xml = br#"<r xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
      <no xsi:nil="true"/><yes xsi:nil="true"/></r>"#;
    let strings = pool();
    let set = exi::grammar::GrammarSet::from_xsd(xsd).unwrap();
    let set = std::sync::Arc::new(set);
    let doc = Document::parse_xml(&strings, xml).unwrap();
    let found = {
        let grammars = set.attach(&strings).unwrap();
        doc.validate(&grammars, exi::validate::ValidationMode::Strict)
    };
    let found = found.unwrap();
    let node = doc.document_node();
    let mut docs = DocSet::new().with_strings(&strings);
    let id = docs.add_validated(doc, found, set.clone());
    let ctx = DynamicContext::new(docs)
        .with_static(StaticContext::new().with_schema(set))
        .with_context_item(exege::xdm::Node::dom(id, node).into());
    for head in ["h1", "h2"] {
        let expr = format!("//schema-element({head}) ! name()");
        let value = parse(&expr).unwrap().evaluate(&ctx).unwrap();
        let names: Vec<_> = value
            .iter()
            .map(|i| i.as_atomic().unwrap().to_xpath_string())
            .collect();
        assert_eq!(names, ["yes"], "{head}");
    }
    // Without validation, a node does not have the unnamed type.
    let expr = "parse-xml('<own>2026-01-02</own>')/schema-element(h1)";
    assert!(parse(expr).unwrap().evaluate(&ctx).unwrap().is_empty());
}

/// Debug builds use about 80 KB of stack for each nested call.
fn on_big_stack(f: impl FnOnce() + Send + 'static) {
    let thread = std::thread::Builder::new().stack_size(256 << 20);
    thread.spawn(f).unwrap().join().unwrap();
}

#[test]
fn nesting_has_a_limit() {
    on_big_stack(|| {
        for (open, inner, close) in [
            ("(", "1", ")"),
            ("[", "1", "]"),
            ("{ 1: ", "1", " }"),
            ("a[", "1", "]"),
            ("abs(", "1", ")"),
            ("1 => (", "abs#1", ")()"),
            ("[]?(", "1", ")"),
            ("fn() { ", "1", " }"),
            ("`{ ", "1", " }`"),
            ("-", "1", ""),
            ("if (1) then ", "1", " else 1"),
            ("let $a := 1 return ", "1", ""),
            ("1 instance of array(", "item()", ")"),
        ] {
            // The type stands inside one expression.
            let (first, rest) = match open.strip_prefix("1 instance of ") {
                Some(ty) => (open, ty),
                None => (open, open),
            };
            let nested = |n: usize| {
                let more = rest.repeat(n - 1);
                format!("{first}{more}{inner}{}", close.repeat(n))
            };
            assert!(parse(&nested(49)).is_ok(), "{open}");
            for n in [101, 5_000] {
                let e = parse(&nested(n)).unwrap_err();
                assert_eq!(e.code(), ErrorCode::LimitExceeded, "{open}");
            }
            assert!(parse_nested(&nested(101), 1_000).is_ok(), "{open}");
        }
        // The outermost expression is the first level.
        assert!(parse_nested("((1))", 3).is_ok());
        assert!(parse_nested("((1))", 2).is_err());
        // Neighbours do not add up.
        assert!(parse(&format!("(1){}", ", (1)".repeat(5_000))).is_ok());
        assert!(parse(&format!("1{}", " + (1)".repeat(200))).is_ok());
    });
}

#[test]
fn a_static_context_carries_the_nesting_limit() {
    on_big_stack(|| {
        let deep = format!("{}1{}", "(".repeat(150), ")".repeat(150));
        let mut sc = StaticContext::new();
        assert_eq!(
            sc.compile(&deep).unwrap_err().code(),
            ErrorCode::LimitExceeded
        );
        sc.set_max_nesting(200);
        assert!(sc.compile(&deep).is_ok());
    });
}

#[test]
fn a_long_chain_does_not_use_the_stack() {
    let ctx = DynamicContext::new(DocSet::new());
    for (first, link, last) in [
        ("1", " + 1", "2001"),
        ("1", " ! 1", "1"),
        ("1", " => abs()", "1"),
        ("()", " otherwise ()", ""),
        ("true()", " and true()", "true"),
        ("1", " ! fn($x) { $x }(.)", "1"),
        ("1", " -> (. + 1)", "2001"),
    ] {
        let source = format!("{first}{}", link.repeat(2000));
        let value = parse(&source).unwrap().evaluate(&ctx).unwrap();
        let text = value.first().and_then(|i| i.as_atomic());
        let text = text.map(|a| a.to_xpath_string()).unwrap_or_default();
        assert_eq!(text, last, "{link}");
    }
}

/// Each function here calls `$f` again, through a function of the
/// library, a loop or a predicate.
#[test]
fn recursion_does_not_use_the_stack() {
    let ctx = DynamicContext::new(DocSet::new()).with_max_call_depth(100_000);
    for call in [
        "$f($f, $n - 1)",
        "for-each($n - 1, fn($m) { $f($f, $m) })",
        "for-each-pair($n - 1, 1, fn($m, $o) { $f($f, $m) })",
        "fold-left(($n - 1), 0, fn($a, $m) { $f($f, $m) })",
        "fold-right(1 to 1, 0, fn($i, $a) { $f($f, $n - 1) })",
        "apply($f, [$f, $n - 1])",
        "sort((2, 1), (), fn($i) { if ($i = 1) then $f($f, $n - 1) else 9 })[1]
            - 1",
        "sort-with((2, 1), fn($a, $b) { $f($f, $n - 1) })[2]",
        "filter(0, fn($i) { $f($f, $n - 1) = 0 })",
        "highest(0, (), fn($i) { $f($f, $n - 1) })",
        "while-do($n, fn($m, $p) { $p = 1 }, fn($m) { $f($f, $m - 1) })",
        "do-until($n, fn($m) { $f($f, $m - 1) }, fn($m) { true() })",
        "map:for-each({ 1: 1 }, fn($k, $v) { $f($f, $n - 1) })",
        "map:build(0, (), fn($i) { $f($f, $n - 1) })?0",
        "array:for-each([1], fn($i) { $f($f, $n - 1) })?1",
        "array:fold-left([1], 0, fn($a, $m) { $f($f, $n - 1) })",
        // Loops and predicates.
        "for $i in $n - 1 return $f($f, $i)",
        "for $i in 1, $j in $n - 1 return $f($f, $j)",
        "for $i in 0 to $f($f, $n - 1) return $i",
        "for $i in $f($f, $n - 1) to 0 return $i",
        "for $i in $f($f, $n - 1) return $i",
        "for $i at $p in $n - 1 return $f($f, $i)",
        "for member $m in [$n - 1] return $f($f, $m)",
        "for key $k value $v in { 1: $n - 1 } return $f($f, $v)",
        "count((some $i in 1 satisfies $f($f, $n - 1) = 0)[not(.)])",
        "count((every $i in 1, $j in 1 satisfies $f($f, $n - 1) = 0)[not(.)])",
        "0[$f($f, $n - 1) = 0]",
        "count([0]/*[$f($f, $n - 1) = 1])",
        "count([0]/child::{ $f($f, $n - 1) })",
        "count([0]/($f($f, $n - 1)))",
    ] {
        let source = format!(
            "let $f := fn($f, $n) {{ if ($n = 0) then 0 else {call} }}
             return $f($f, 1000)"
        );
        let value = parse(&source).unwrap().evaluate(&ctx);
        let value = value.unwrap_or_else(|e| panic!("{call}: {e}"));
        let text = value.first().and_then(|i| i.as_atomic());
        assert!(text.is_some(), "{call}");
    }
}
