// tests/conformance.rs
//
// Data-driven W3C QT3 / XPath 4.0 / XSLT 4.0 / XQuery 4.0 conformance
// suite Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.

use exi::dom::Document;
use exi::strings::{GlobalConfig, GlobalStrings};

use exege::ErrorCode;
use exege::xpath::{DynamicContext, evaluate};

fn pool() -> GlobalStrings {
    GlobalStrings::new(GlobalConfig::new()).expect("GlobalStrings")
}

fn eval_str(expr: &str, doc: &Document<'_>) -> String {
    let seq = evaluate(expr, doc)
        .unwrap_or_else(|e| panic!("expr {expr:?} failed: {e}"));
    let ctx = DynamicContext::from_doc(doc);
    let mut parts = Vec::new();
    for item in seq.iter() {
        let s = match item {
            exege::xdm::Item::Atomic(a) => a.to_xpath_string(),
            exege::xdm::Item::Node(n) => {
                ctx.static_context();
                let view = exege::xdm::TreeView::new(doc);
                view.node_string_value(n).unwrap_or_default()
            }
            exege::xdm::Item::Map(_) => "<map>".into(),
            exege::xdm::Item::Array(_) => "<array>".into(),
            exege::xdm::Item::Function(_) => "<fn>".into(),
        };
        parts.push(s);
    }
    parts.join(",")
}

#[test]
fn qt3_xpath_conformance_values() {
    let strings = pool();
    let doc = Document::parse_xml(
        &strings,
        br#"<doc><item id="1" cat="a">10</item><item id="2" cat="b">20</item><item id="3" cat="a">30</item></doc>"#,
    )
    .unwrap();

    let cases: &[(&str, &str)] = &[
        // Arithmetic & precedence
        ("1 + 2 * 3", "7"),
        ("(1 + 2) * 3", "9"),
        ("10 idiv 3", "3"),
        ("10 mod 3", "1"),
        ("- -5", "5"),
        // Axes & predicates
        ("count(/doc/item)", "3"),
        ("/doc/item[@cat = 'a']/@id", "1,3"),
        ("/doc/item[last()]/@id", "3"),
        ("count(/doc/item[2]/preceding-sibling::item)", "1"),
        ("count(/doc/item[2]/following-sibling::item)", "1"),
        ("sum(/doc/item)", "60"),
        // FLWOR & quantifiers
        ("for $x in 1 to 4 return $x * 2", "2,4,6,8"),
        ("some $x in /doc/item satisfies $x > 25", "true"),
        ("every $x in /doc/item satisfies $x > 5", "true"),
        // HOFs & closures
        ("for-each(1 to 3, function($n) { $n + 10 })", "11,12,13"),
        ("filter(1 to 5, function($n) { $n > 3 })", "4,5"),
        ("fold-left(1 to 4, 1, function($a, $b) { $a * $b })", "24"),
        ("apply(concat#3, ['x', 'y', 'z'])", "xyz"),
        // Maps & arrays (including XPath 4.0 map:entries /
        // array:members)
        ("map:size(map { 'a': 1, 'b': 2 })", "2"),
        ("count(map:entries(map { 'a': 1, 'b': 2 }))", "2"),
        ("array:members([10, 20])[2]?value", "20"),
        // Types & casts
        ("42 instance of xs:integer", "true"),
        ("42 instance of xs:decimal", "true"),
        ("42 instance of xs:numeric", "true"),
        ("() instance of empty-sequence()", "true"),
        ("'99' cast as xs:integer + 1", "100"),
        ("'bad' castable as xs:integer", "false"),
        // Dates, times, and durations
        ("year-from-date(xs:date('2026-12-19'))", "2026"),
        ("month-from-date(xs:date('2026-12-19'))", "12"),
        ("day-from-date(xs:date('2026-12-19'))", "19"),
        ("hours-from-time(xs:time('08:30:15'))", "8"),
        ("minutes-from-time(xs:time('08:30:15'))", "30"),
        ("seconds-from-time(xs:time('08:30:15.5'))", "15.5"),
        (
            "days-from-duration(xs:date('2026-01-10') - xs:date('2026-01-01'))",
            "9",
        ),
        (
            "string(xs:date('2026-01-01') + xs:dayTimeDuration('P5D'))",
            "2026-01-06",
        ),
        (
            "string(xs:date('2026-01-31') + xs:yearMonthDuration('P1M'))",
            "2026-02-28",
        ),
        (
            "xs:dateTime('2026-01-01T12:00:00Z') = xs:dateTime('2026-01-01T14:00:00+02:00')",
            "true",
        ),
        ("days-from-duration(xs:dayTimeDuration('P2D') * 3)", "6"),
        ("xs:dayTimeDuration('PT6H') div xs:dayTimeDuration('PT2H')", "3"),
        ("years-from-duration(xs:duration('P2Y3M'))", "2"),
        ("months-from-duration(xs:duration('P2Y3M'))", "3"),
        ("hours-from-duration(xs:duration('PT4H5M6S'))", "4"),
        ("minutes-from-duration(xs:duration('PT4H5M6S'))", "5"),
        ("seconds-from-duration(xs:duration('PT4H5M6S'))", "6"),
        ("xs:anyURI('https://example.org') instance of xs:anyURI", "true"),
        // Regex
        ("matches('hello 42', '[a-z]+\\s+\\d+')", "true"),
        ("matches('HELLO', '^hello$', 'i')", "true"),
        ("matches('a\nb', 'a.b', 's')", "true"),
        ("matches('a\nb', '^b$', 'm')", "true"),
        ("replace('a=1 b=2', '(\\w+)=(\\d+)', '$1:[$2]')", "a:[1] b:[2]"),
        ("tokenize('  one   two\tthree  ')", "one,two,three"),
        ("tokenize('a, b,c', ',\\s*')", "a,b,c"),
        // JSON
        ("parse-json('{\"n\": 42, \"ok\": true}')?n", "42"),
        ("parse-json('[10, 20, 30]')?2", "20"),
        ("empty(parse-json('null'))", "true"),
        // F&O 4.0 extras
        ("distinct-values((3, 1, 3, 2, 1))", "3,1,2"),
        ("deep-equal([1, map { 'a': 2 }], [1, map { 'a': 2 }])", "true"),
        ("format-number(9876.5, '#,##0.00')", "9,876.50"),
    ];

    for (expr, expected) in cases {
        assert_eq!(eval_str(expr, &doc), *expected, "expr: {expr}");
    }
}

#[test]
fn qt3_xpath_conformance_errors() {
    let strings = pool();
    let doc = Document::parse_xml(&strings, br#"<r/>"#).unwrap();

    let cases: &[(&str, ErrorCode)] = &[
        ("1 idiv 0", ErrorCode::Foar0001),
        ("'bad' treat as xs:integer", ErrorCode::Xpdy0050),
        ("matches('a', 'a', 'z')", ErrorCode::Forx0001),
        ("matches('a', '(')", ErrorCode::Forx0002),
        ("replace('abc', 'a*', 'x')", ErrorCode::Forx0003),
        ("replace('abc', 'a', '$')", ErrorCode::Forx0004),
        ("tokenize('abc', 'a*')", ErrorCode::Forx0003),
        ("parse-json('{bad}')", ErrorCode::Fojs0001),
        ("zero-or-one((1, 2))", ErrorCode::Forg0003),
        ("one-or-more(())", ErrorCode::Forg0004),
        ("exactly-one((1, 2))", ErrorCode::Forg0005),
    ];

    for (expr, expected) in cases {
        let err = evaluate(expr, &doc).err().unwrap_or_else(|| {
            panic!("expected error {expected:?} for {expr:?}")
        });
        assert_eq!(err.code(), *expected, "expr: {expr}");
    }
}

#[cfg(feature = "xslt")]
#[test]
fn xslt_analyze_string_attrs_output_result_doc_and_doc_fn() {
    use exege::xslt::{
        CompileOptions, MemoryDocResolver, Stylesheet, TransformOptions,
    };

    let strings = pool();
    let src = Document::parse_xml(&strings, br#"<r>a=1, b=2</r>"#).unwrap();
    let lookup = Document::parse_xml(&strings, br#"<ext>EXT</ext>"#).unwrap();
    let mut docs = MemoryDocResolver::new();
    docs.add("ext.xml", &lookup);

    let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
      <xsl:output method="html" indent="yes" omit-xml-declaration="yes"/>
      <xsl:attribute-set name="base">
        <xsl:attribute name="role">item</xsl:attribute>
      </xsl:attribute-set>
      <xsl:attribute-set name="derived" use-attribute-sets="base">
        <xsl:attribute name="data-ok">yes</xsl:attribute>
      </xsl:attribute-set>
      <xsl:template match="/r">
        <out xsl:use-attribute-sets="derived" ext="{doc('ext.xml')/ext}" avail="{doc-available('ext.xml')}" miss="{doc-available('missing.xml')}">
          <xsl:analyze-string select="." regex="(\w+)=(\d+)">
            <xsl:matching-substring>
              <kv k="{regex-group(1)}" v="{regex-group(2)}"/>
            </xsl:matching-substring>
            <xsl:non-matching-substring>
              <sep><xsl:value-of select="."/></sep>
            </xsl:non-matching-substring>
          </xsl:analyze-string>
          <xsl:result-document href="side.xml"><side>ok</side></xsl:result-document>
        </out>
      </xsl:template>
    </xsl:stylesheet>"#;
    let sheet = Stylesheet::compile_with(
        &Document::parse_xml(&strings, xsl).unwrap(),
        &CompileOptions::new(),
    )
    .unwrap();
    assert_eq!(sheet.output_properties().method(), "html");
    assert!(sheet.output_properties().indent());
    assert!(sheet.output_properties().omit_xml_declaration());

    let out = sheet
        .transform_with_docs(&src, &TransformOptions::new(), &docs)
        .unwrap();
    assert_eq!(
        out.primary.to_xml().unwrap(),
        r#"<out role="item" data-ok="yes" ext="EXT" avail="true" miss="false"><kv k="a" v="1"/><sep>, </sep><kv k="b" v="2"/></out>"#
    );
    assert_eq!(out.secondary.len(), 1);
    assert_eq!(out.secondary[0].0.as_ref(), "side.xml");
    assert_eq!(out.secondary[0].1.to_xml().unwrap(), "<side>ok</side>");
}

#[cfg(all(feature = "xslt", feature = "std"))]
#[test]
fn dir_resolver_sandbox_and_symlink_escape() {
    use exege::xslt::{
        CompileOptions, DirResolver, ModuleResolver, Stylesheet,
    };
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    let nonce =
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let base = std::env::temp_dir().join(format!("exege_dir_test_{nonce}"));
    let styles = base.join("styles");
    let secret = base.join("secret.xsl");
    fs::create_dir_all(&styles).unwrap();
    fs::write(
        styles.join("lib.xsl"),
        br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
          <xsl:template match="item"><ok><xsl:value-of select="."/></ok></xsl:template>
        </xsl:stylesheet>"#,
    )
    .unwrap();
    fs::write(
        &secret,
        br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"/>"#,
    )
    .unwrap();
    #[cfg(unix)]
    let _ = std::os::unix::fs::symlink(&secret, styles.join("escape.xsl"));

    let strings = pool();
    let resolver = DirResolver::load_with(&styles, |bytes| {
        Ok(Document::parse_xml(&strings, bytes)?)
    })
    .unwrap();
    assert!(resolver.resolve("lib.xsl", Some("main.xsl")).is_ok());
    assert_eq!(
        resolver
            .resolve("../secret.xsl", Some("main.xsl"))
            .err()
            .unwrap()
            .code(),
        ErrorCode::Xtse0165
    );
    #[cfg(unix)]
    assert_eq!(
        resolver.resolve("escape.xsl", Some("main.xsl")).err().unwrap().code(),
        ErrorCode::Xtse0165
    );

    let main = Document::parse_xml(
        &strings,
        br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
          <xsl:import href="lib.xsl"/>
          <xsl:template match="/doc"><out><xsl:apply-templates select="item"/></out></xsl:template>
        </xsl:stylesheet>"#,
    )
    .unwrap();
    let src = Document::parse_xml(&strings, br#"<doc><item>hi</item></doc>"#)
        .unwrap();
    let sheet = Stylesheet::compile_with(
        &main,
        &CompileOptions::new()
            .with_resolver(&resolver)
            .with_base_uri("main.xsl"),
    )
    .unwrap();
    assert_eq!(
        sheet.transform(&src).unwrap().to_xml().unwrap(),
        "<out><ok>hi</ok></out>"
    );

    let _ = fs::remove_dir_all(&base);
}

#[cfg(feature = "xquery")]
#[test]
fn xquery_conformance_basics() {
    use exege::xquery::{Query, QueryOptions};

    let strings = pool();
    let src = Document::parse_xml(
        &strings,
        br#"<r xmlns="urn:out"><a>1</a><a>2</a></r>"#,
    )
    .unwrap();
    let q = Query::compile(
        r#"declare default element namespace "urn:out";
           <sum>{sum(/r/a)}</sum>"#,
    )
    .unwrap();
    let out = q.evaluate_to_doc(&src, &QueryOptions::new()).unwrap();
    let xml = out.to_xml().unwrap();
    assert!(xml.contains("3"), "unexpected xml: {xml}");
    assert!(xml.contains("urn:out"), "unexpected xml: {xml}");
}
