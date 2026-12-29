// tests/xquery.rs
//
// Integration tests for exege::xquery (XQuery 4.0)
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.

#![cfg(feature = "xquery")]

use exi::dom::Document;
use exi::strings::{GlobalConfig, GlobalStrings};

use exege::ErrorCode;
use exege::xdm::{Atomic, DocSet, Sequence};
use exege::xpath::{DynamicContext, StaticContext};
use exege::xquery::{Query, QueryOptions};

fn pool() -> GlobalStrings {
    GlobalStrings::new(GlobalConfig::new()).expect("GlobalStrings")
}

#[test]
fn prolog_functions_and_external_vars() {
    let strings = pool();
    let doc = Document::new(&strings);
    let q = Query::compile(
        r#"
        xquery version "4.0";
        declare namespace m = "urn:math";
        declare variable $offset external := 10;
        declare function m:fact($n) {
            if ($n <= 1) then 1 else $n * m:fact($n - 1)
        };
        m:fact(5) + $offset
        "#,
    )
    .unwrap();
    assert_eq!(q.function_count(), 1);
    assert_eq!(q.var_count(), 1);
    assert_eq!(
        q.evaluate(&doc)
            .unwrap()
            .first()
            .unwrap()
            .as_atomic()
            .unwrap()
            .to_f64()
            .unwrap(),
        130.0
    );
    let opts = QueryOptions::new().with_var(
        exi::OwnedName::new("", "offset"),
        Sequence::from(Atomic::integer(0)),
    );
    assert_eq!(
        q.evaluate_with(&doc, &opts)
            .unwrap()
            .first()
            .unwrap()
            .as_atomic()
            .unwrap()
            .to_f64()
            .unwrap(),
        120.0
    );
}

#[test]
fn flwor_and_direct_constructors() {
    let strings = pool();
    let src = Document::parse_xml(
        &strings,
        br#"<books>
          <book price="30">Rust</book>
          <book price="12">Old</book>
          <book price="45">XML</book>
        </books>"#,
    )
    .unwrap();
    let q = Query::compile(
        r#"
        <catalog>{
          for $b in /books/book
          let $p := $b/@price
          where $p > 15
          order by $p descending
          count $i
          return <entry rank="{$i}" price="{$p}">{string($b)}</entry>
        }</catalog>
        "#,
    )
    .unwrap();
    let out = q.evaluate_to_doc(&src, &QueryOptions::new()).unwrap();
    assert_eq!(
        out.to_xml().unwrap(),
        r#"<catalog><entry rank="1" price="45">XML</entry><entry rank="2" price="30">Rust</entry></catalog>"#
    );
}

#[test]
fn computed_constructors_and_limits() {
    let strings = pool();
    let doc = Document::new(&strings);
    let q = Query::compile(
        r#"element root {
             attribute kind { 'demo' },
             element note { text { 'hello' } }
           }"#,
    )
    .unwrap();
    let out = q.evaluate_to_doc(&doc, &QueryOptions::new()).unwrap();
    assert_eq!(
        out.to_xml().unwrap(),
        r#"<root kind="demo"><note>hello</note></root>"#
    );

    let inf =
        Query::compile("declare function local:f() { local:f() }; local:f()")
            .unwrap();
    assert_eq!(
        inf.evaluate_with(&doc, &QueryOptions::new().with_max_depth(8))
            .unwrap_err()
            .code(),
        ErrorCode::LimitExceeded
    );
}

/// The result as text, without an XML declaration.
fn text(query: &str) -> Result<String, ErrorCode> {
    let strings = pool();
    let ctx = DynamicContext::new(DocSet::new().with_strings(&strings));
    let run = || {
        let q = Query::compile(query)?;
        q.serialize(&q.evaluate_in(&ctx)?, &ctx)
    };
    let out = run().map_err(|e: exege::Error| e.code())?;
    Ok(match out.split_once("?>") {
        Some((_, body)) => body.into(),
        None => out,
    })
}

#[test]
fn grouping_and_windows() {
    let grouped = "for $x in 1 to 6 group by $odd := $x mod 2 = 1
                   return concat($odd, ':', sum($x))";
    assert_eq!(text(grouped).unwrap(), "true:9 false:12");
    // The last binding of a grouping variable decides.
    let twice = "count(for $y in 1 to 10
                 group by $y := $y, $y := $y mod 2 return $y)";
    assert_eq!(text(twice).unwrap(), "2");
    let window = "for tumbling window $w in 1 to 5
                  start at $s when true() only end at $e when $e - $s = 1
                  return <w>{$w}</w>";
    assert_eq!(text(window).unwrap(), "<w>1 2</w><w>3 4</w>");
}

#[test]
fn try_catch_and_errors() {
    let ns = "declare namespace err = 'http://www.w3.org/2005/xqt-errors';";
    let caught = "try { 1 div 0 }
                  catch err:FOAR0001 { local-name-from-QName($err:code) }";
    assert_eq!(text(&format!("{ns}{caught}")).unwrap(), "FOAR0001");
    let missed = "try { 1 div 0 } catch err:FORG0001 { 'no' }";
    assert_eq!(text(&format!("{ns}{missed}")), Err(ErrorCode::Foar0001));
    assert_eq!(text("1 cast as xs:nothing"), Err(ErrorCode::Xpst0051));
    let twice = "declare namespace a = 'urn:x';
                 <e xmlns:b='urn:x' a:n='1' b:n='2'/>";
    assert_eq!(text(twice), Err(ErrorCode::Xqst0040));
}

#[test]
fn constructed_nodes() {
    // The parentless attribute keeps its prefix and has no parent.
    let lone = "let $a := attribute { QName('urn:p', 'p:a') } { 1 }
                return (name($a), empty($a/..))";
    assert_eq!(text(lone).unwrap(), "p:a true");
    // A namespace node takes the prefix from the element's own name.
    let clash = "let $e := element { QName('urn:2', 'p:e') }
                               { namespace p { 'urn:1' } }
                 return (namespace-uri($e),
                         namespace-uri-for-prefix('p', $e))";
    assert_eq!(text(clash).unwrap(), "urn:2 urn:1");
    let copy = |mode: &str| {
        text(&format!(
            "declare copy-namespaces preserve, {mode};
             let $in := <in/>
             return in-scope-prefixes(<out xmlns:p='urn:p'>{{$in}}</out>/in)
                    = 'p'"
        ))
    };
    assert_eq!(copy("inherit").unwrap(), "true");
    assert_eq!(copy("no-inherit").unwrap(), "false");
}

#[test]
fn modules_and_serialization() {
    let modules = vec![(
        "urn:m".to_string(),
        "module namespace m = 'urn:m';
         declare function m:twice($n) { 2 * $n };"
            .to_string(),
    )];
    let q = Query::compile_with(
        "import module namespace m = 'urn:m';
         declare namespace o = 'http://www.w3.org/2010/xslt-xquery-serialization';
         declare option o:method 'json';
         declare option o:normalization-form 'NFC';
         [m:twice(21), 'e&#x301;']",
        &StaticContext::new(),
        Some(&modules),
    )
    .unwrap();
    let ctx = DynamicContext::new(DocSet::new());
    let v = q.evaluate_in(&ctx).unwrap();
    assert_eq!(q.serialize(&v, &ctx).unwrap(), "[42,\"\u{e9}\"]");
}

#[test]
fn sorting_uses_the_collation() {
    let uri = "http://www.w3.org/2005/xpath-functions/collation/\
               html-ascii-case-insensitive";
    let words = "('Red', 'green', 'blUE')";
    let given = format!("sort({words}, '{uri}')");
    assert_eq!(text(&given).unwrap(), "blUE green Red");
    let default = format!(
        "declare default collation '{uri}'; sort({words}, (), data#1)"
    );
    assert_eq!(text(&default).unwrap(), "blUE green Red");
    assert_eq!(text(&format!("sort({words})")).unwrap(), "Red blUE green");
    let array = format!("array:sort(['b', 'A', 'C'], '{uri}')?*");
    assert_eq!(text(&array).unwrap(), "A b C");
}

#[test]
fn xquery_40_features() {
    // 4.0 literals, thin arrow, string templates, and JNode paths.
    assert_eq!(text("0x41 + 1_000").unwrap(), "1065");
    assert_eq!(text("let $m := {'a': {'b': 1}} return $m/a/b").unwrap(), "1");
    assert_eq!(
        text("let $x := 'world' return `hi {$x}`").unwrap(),
        "hi world"
    );
    assert_eq!(text("() -> base-uri()").unwrap(), "");

    // FLWOR 4.0 clauses and destructuring let.
    assert_eq!(
        text("for member $x in [[1, 2], [3]] while $x < 3 return $x").unwrap(),
        "1 2"
    );
    assert_eq!(
        text("for key $k value $v in {'a': 1, 'b': 2} return `{$k}={$v}`")
            .unwrap(),
        "a=1 b=2"
    );
    assert_eq!(
        text("let ${$a, $b} := {'a': 2, 'b': 3}, $[$c, $d] := [4, 5] return $a + $b + $c + $d")
            .unwrap(),
        "14"
    );
    assert_eq!(text("let $x := 3 trace 'x' return $x + 1").unwrap(), "4");
    assert_eq!(text("try { 42 } finally { () }").unwrap(), "42");
    // What `finally` returns must be empty (XQTY0153).
    assert_eq!(text("try { 42 } finally { 99 }"), Err(ErrorCode::Xqty0153));
    assert_eq!(
        text(
            "try { 1 idiv 0 } catch * { local-name-from-QName($err:map?code) }"
        )
        .unwrap(),
        "FOAR0001"
    );

    // Context value, default params, declare type, declare record,
    // braced switch/typeswitch.
    assert_eq!(
        text("declare context value := (1, 2, 3); sum(.)").unwrap(),
        "6"
    );
    assert_eq!(
        text("declare function local:add($x, $y := 10) { $x + $y }; local:add(5)")
            .unwrap(),
        "15"
    );
    assert_eq!(
        text("declare type local:n as xs:integer; local:n('7') + 1").unwrap(),
        "8"
    );
    assert_eq!(
        text(
            "declare record Base (%fixed kind as xs:string := 'b', x as xs:integer);
             declare record Sub extends Base (y as xs:integer) where ?x < ?y;
             let $s := Sub(1, 2) but with {'y': 5}
             return ($s?kind, $s?x, $s?y, $s instance of Base)"
        )
        .unwrap(),
        "b 1 5 true"
    );
    assert_eq!(
        text(
            "switch () { case false() return 'no' case true() return 'yes' }"
        )
        .unwrap(),
        "yes"
    );
    assert_eq!(
        text("typeswitch (1) { case xs:integer return 'int' }").unwrap(),
        "int"
    );
}

/// XQuery leaves the choice between XML 1.0 and 1.1 open.
#[test]
fn xml_1_1_rules() {
    let strings = pool();
    let run = |query: &str, xml11: bool| {
        let mut sc = StaticContext::new();
        sc.set_xml11(xml11);
        let ctx = DynamicContext::new(DocSet::new().with_strings(&strings))
            .with_static(sc.clone());
        let run = || {
            let q = Query::compile_with(query, &sc, None)?;
            q.serialize(&q.evaluate_in(&ctx)?, &ctx)
        };
        run().map_err(|e: exege::Error| e.code())
    };
    let undeclared = r#"declare option output:undeclare-prefixes "yes";
        <a xmlns:p="urn:p"><b xmlns:p=""><c/></b></a>"#;
    assert_eq!(run(undeclared, false), Err(ErrorCode::Xqst0085));
    let out = run(undeclared, true).unwrap();
    assert!(out.starts_with(r#"<?xml version="1.1""#), "{out}");
    assert!(
        out.ends_with(r#"<a xmlns:p="urn:p"><b xmlns:p=""><c/></b></a>"#),
        "{out}"
    );
    let unbound = r#"<a xmlns:p="urn:p"><b xmlns:p="" p:c=""/></a>"#;
    assert_eq!(run(unbound, true), Err(ErrorCode::Xpst0081));

    let control = "<a>&#x1;</a>";
    assert_eq!(run(control, false), Err(ErrorCode::Xqst0090));
    assert!(run(control, true).unwrap().ends_with("<a>&#x1;</a>"));

    let ends = "string-to-codepoints('\r\u{85}\u{2028}')";
    assert!(run(ends, false).unwrap().ends_with("10 133 8232"));
    assert!(run(ends, true).unwrap().ends_with("10 10"));
}

#[test]
fn nesting_has_a_limit() {
    // Debug builds use a lot of stack for each level.
    let test = || {
        let nested = |open: &str, close: &str, n: usize| {
            format!("{}1{}", open.repeat(n), close.repeat(n))
        };
        for (open, close) in [
            ("<a>", "</a>"),
            ("<a>{ ", " }</a>"),
            ("element a { ", " }"),
            ("for $a in 1 where 1 return ", ""),
            ("try { ", " } catch * { 1 }"),
            ("switch (1) case 1 return ", " default return 1"),
            ("``[`{ ", " }`]``"),
            ("`{ ", " }`"),
        ] {
            assert!(Query::compile(&nested(open, close, 49)).is_ok());
            let deep = nested(open, close, 101);
            let e = Query::compile(&deep).unwrap_err();
            assert_eq!(e.code(), ErrorCode::LimitExceeded, "{open}");
            let mut sc = StaticContext::new();
            sc.set_max_nesting(1_000);
            let q = Query::compile_with(&deep, &sc, None);
            assert!(q.is_ok(), "{open}");
        }
    };
    let thread = std::thread::Builder::new().stack_size(256 << 20);
    thread.spawn(test).unwrap().join().unwrap();
}

/// Each function here calls itself through another kind of expression.
#[test]
fn recursion_does_not_use_the_stack() {
    let strings = pool();
    for call in [
        "f:f($n - 1)",
        "f:f#1($n - 1)",
        "let $f := f:f(?) return $f($n - 1)",
        "for $i in $n - 1 return f:f($i)",
        "for $i in f:f($n - 1) where $i = 0 return $i",
        "for $i in 1 where f:f($n - 1) = 0 return 0",
        "let $i := f:f($n - 1) return $i",
        "for $i in 1 while f:f($n - 1) = 0 return 0",
        "for $i in 1 group by $k := f:f($n - 1) return $k",
        "for $i in 1 order by f:f($n - 1) return 0",
        "for $i in 0 count $c return f:f($n - $c)",
        "for member $m in [$n - 1] return f:f($m)",
        "for key $k value $v in { 1: $n - 1 } return f:f($v)",
        "for tumbling window $w in 0 start when f:f($n - 1) = 0 return $w",
        "for sliding window $w in 0 start when true()
         end when f:f($n - 1) = 0 return $w",
        "switch (f:f($n - 1)) case 0 return 0 default return 1",
        "switch (0) case f:f($n - 1) return 0 default return 1",
        "switch (1) case 0 return 1 default return f:f($n - 1)",
        "typeswitch (1) case $i as xs:integer return f:f($n - $i)
         default return 1",
        "try { f:f($n - 1) } catch * { 1 }",
        "try { error() } catch * { f:f($n - 1) }",
        "try { 0 } catch * { 1 } finally { f:f($n - 1)[. = 1] }",
        "xs:integer(<a>{ f:f($n - 1) }</a>)",
        "xs:integer(<a b='{ f:f($n - 1) }'/>/@b)",
        "xs:integer(<a><b><!--x--><c>{ f:f($n - 1) }</c></b></a>)",
        "xs:integer(element a { f:f($n - 1) })",
        "xs:integer(text { f:f($n - 1) })",
        "xs:integer(string(attribute { 'a' } { f:f($n - 1) }))",
        "xs:integer(``[`{ f:f($n - 1) }`]``)",
        "$n ! g:g()",
        "h:h()($n)",
    ] {
        let q = format!(
            "declare namespace f = 'f';
             declare namespace g = 'g';
             declare namespace h = 'h';
             declare function g:g($x := f:f(. - 1)) {{ $x }};
             declare function h:h() {{ f:f(?) => (fn($f) {{
                 fn($n) {{ $f($n - 1) }} }})() }};
             declare function f:f($n) as xs:integer {{
                 if ($n = 0) then 0 else {call} }};
             f:f(1000)"
        );
        let q = Query::compile(&q).unwrap_or_else(|e| panic!("{call}: {e}"));
        let ctx = DynamicContext::new(DocSet::new().with_strings(&strings))
            .with_max_call_depth(100_000);
        let value = q.evaluate_in(&ctx);
        let value = value.unwrap_or_else(|e| panic!("{call}: {e}"));
        let zero = Atomic::integer(0);
        assert_eq!(value.first().unwrap().as_atomic(), Some(&zero), "{call}");
    }
}

#[test]
fn try_goes_on_from_any_depth() {
    for (query, result) in [
        ("try { error() } catch * { 'a' }", "a"),
        ("try { (1, (2, abs('x'))) ! string() } catch * { 'a' }", "a"),
        (
            "try { for $i in 1 to 3 return 1 div (3 - $i) } catch * { 'a' }",
            "a",
        ),
        (
            "try { try { error() } catch err:XPTY0004 { 1 } } catch * { 2 }",
            "2",
        ),
        (
            "try { try { error() } catch * { error((), 'b') } }
          catch * { $err:description }",
            "b",
        ),
        (
            "try { try { 1 } catch * { 2 } finally { error((), 'c') } }
          catch * { $err:description }",
            "c",
        ),
        (
            "try { try { error((), 'd') } catch * { error((), 'e') }
          finally { () } } catch * { $err:description }",
            "e",
        ),
        ("(try { error() } catch * { 1 }, 2) ! (. + 1)", "2 3"),
        ("<a>{ try { <b>{ error() }</b> } catch * { 'f' } }</a>", "<a>f</a>"),
    ] {
        assert_eq!(text(query).as_deref(), Ok(result), "{query}");
    }
}
