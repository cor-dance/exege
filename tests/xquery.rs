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
use exege::xdm::{Atomic, Sequence};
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
