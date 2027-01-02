// tests/xslt.rs
//
// Integration tests for exege::xslt over exi::dom::Document
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.

#![cfg(feature = "xslt")]

use exi::dom::Document;
use exi::strings::{GlobalConfig, GlobalStrings};
use exi::{Decimal, OwnedName, OwnedValue, Value};

use exege::ErrorCode;
use exege::xdm::{Atomic, Sequence};
use exege::xslt::{
    CompileOptions, MemoryResolver, ModuleResolver, Stylesheet,
    TransformOptions,
};

fn pool() -> GlobalStrings {
    GlobalStrings::new(GlobalConfig::new()).expect("GlobalStrings")
}

#[test]
fn identity_transform_preserves_typed_exi_values() {
    let strings = pool();
    let mut src = Document::new(&strings);
    let root = src.new_element("order").unwrap();
    src.set_root(root).unwrap();
    src.set_attribute_value(root, "count", OwnedValue::Int(7)).unwrap();
    src.set_attribute_value(root, "paid", OwnedValue::Bool(true)).unwrap();
    let price = src.new_element("price").unwrap();
    let pv =
        src.new_value(OwnedValue::Decimal(Decimal::new(false, 19, 95, 2)));
    src.append_child(price, pv).unwrap();
    src.append_child(root, price).unwrap();

    let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
      <xsl:template match="@*|node()">
        <xsl:copy>
          <xsl:apply-templates select="@*|node()"/>
        </xsl:copy>
      </xsl:template>
    </xsl:stylesheet>"#;
    let sheet =
        Stylesheet::compile(&Document::parse_xml(&strings, xsl).unwrap())
            .unwrap();
    let out = sheet.transform(&src).unwrap();
    let out_root = out.root().unwrap();

    assert!(matches!(
        out.attribute_value(out_root, "count"),
        Some(Value::Int(7))
    ));
    assert!(matches!(
        out.attribute_value(out_root, "paid"),
        Some(Value::Bool(true))
    ));
    let out_price = out.first_element_child(out_root).unwrap();
    let out_pv = out.first_child(out_price).unwrap();
    assert!(matches!(
        out.value(out_pv),
        Some(Value::Decimal(d)) if d == Decimal::new(false, 19, 95, 2)
    ));
}

#[test]
fn report_transform_with_sort_if_choose_and_avt() {
    let strings = pool();
    let src = Document::parse_xml(
        &strings,
        br#"<items><item id="a" score="5">alpha</item><item id="b" score="20">beta</item><item id="c" score="10">gamma</item></items>"#,
    )
    .unwrap();
    let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
      <xsl:template match="/items">
        <report count="{count(item)}">
          <xsl:for-each select="item">
            <xsl:sort select="@score" data-type="number" order="descending"/>
            <row id="{@id}">
              <xsl:attribute name="tier">
                <xsl:choose>
                  <xsl:when test="@score >= 15">high</xsl:when>
                  <xsl:when test="@score >= 10">mid</xsl:when>
                  <xsl:otherwise>low</xsl:otherwise>
                </xsl:choose>
              </xsl:attribute>
              <xsl:value-of select="."/>
              <xsl:if test="position() = 1">*</xsl:if>
            </row>
          </xsl:for-each>
          <names><xsl:value-of select="item" separator="|"/></names>
        </report>
      </xsl:template>
    </xsl:stylesheet>"#;
    let sheet =
        Stylesheet::compile(&Document::parse_xml(&strings, xsl).unwrap())
            .unwrap();
    let out = sheet.transform(&src).unwrap();
    assert_eq!(
        out.to_xml().unwrap(),
        r#"<report count="3"><row id="b" tier="high">beta*</row><row id="c" tier="mid">gamma</row><row id="a" tier="low">alpha</row><names>alpha|beta|gamma</names></report>"#
    );
}

#[test]
fn expand_text_and_xsl_text() {
    let strings = pool();
    let src = Document::parse_xml(&strings, br#"<u name="Arc"/>"#).unwrap();
    let xsl = br#"<xsl:stylesheet version="4.0" expand-text="yes" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
      <xsl:template match="/u">
        <msg>Hello {upper-case(@name)} {{!}}<xsl:text expand-text="no"> {raw}</xsl:text></msg>
      </xsl:template>
    </xsl:stylesheet>"#;
    let sheet =
        Stylesheet::compile(&Document::parse_xml(&strings, xsl).unwrap())
            .unwrap();
    let out = sheet.transform(&src).unwrap();
    assert_eq!(out.to_xml().unwrap(), "<msg>Hello ARC {!} {raw}</msg>");
}

#[test]
fn named_templates_params_modes_and_priority() {
    let strings = pool();
    let src = Document::parse_xml(
        &strings,
        br#"<doc><item>one</item><item special="yes">two</item></doc>"#,
    )
    .unwrap();
    let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
      <xsl:param name="prefix" select="'def'"/>
      <xsl:template name="wrap">
        <xsl:param name="label" select="'item'"/>
        <xsl:param name="val"/>
        <w label="{$label}"><xsl:value-of select="$val"/></w>
      </xsl:template>
      <xsl:template match="/doc">
        <out p="{$prefix}">
          <xsl:apply-templates select="item"/>
        </out>
      </xsl:template>
      <xsl:template match="item">
        <xsl:call-template name="wrap">
          <xsl:with-param name="val" select="."/>
        </xsl:call-template>
      </xsl:template>
      <xsl:template match="item[@special='yes']" priority="2">
        <star><xsl:value-of select="."/></star>
      </xsl:template>
      <xsl:template match="/doc" mode="summary">
        <sum><xsl:value-of select="count(item)"/></sum>
      </xsl:template>
    </xsl:stylesheet>"#;
    let sheet =
        Stylesheet::compile(&Document::parse_xml(&strings, xsl).unwrap())
            .unwrap();

    let opts = TransformOptions::new().with_param(
        OwnedName::new("", "prefix"),
        Sequence::from(Atomic::string("cli")),
    );
    let out = sheet.transform_with(&src, &opts).unwrap();
    assert_eq!(
        out.to_xml().unwrap(),
        r#"<out p="cli"><w label="item">one</w><star>two</star></out>"#
    );

    let sum_opts =
        TransformOptions::new().with_mode(OwnedName::new("", "summary"));
    let sum_out = sheet.transform_with(&src, &sum_opts).unwrap();
    assert_eq!(sum_out.to_xml().unwrap(), "<sum>2</sum>");
}

#[test]
fn dynamic_constructors_and_copy_of_preserves_exi_values() {
    let strings = pool();
    let mut src = Document::new(&strings);
    let root = src.new_element("data").unwrap();
    src.set_root(root).unwrap();
    let num = src.new_element("n").unwrap();
    let nv = src.new_value(OwnedValue::Int(99));
    src.append_child(num, nv).unwrap();
    src.append_child(root, num).unwrap();

    let xsl = br#"<xsl:stylesheet version="4.0" exclude-result-prefixes="ex" xmlns:ex="urn:unused" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
      <xsl:template match="/data">
        <out>
          <xsl:comment>generated</xsl:comment>
          <xsl:processing-instruction name="target">info</xsl:processing-instruction>
          <xsl:element name="box">
            <xsl:attribute name="k">v</xsl:attribute>
            <xsl:copy-of select="n"/>
          </xsl:element>
        </out>
      </xsl:template>
    </xsl:stylesheet>"#;
    let sheet =
        Stylesheet::compile(&Document::parse_xml(&strings, xsl).unwrap())
            .unwrap();
    let out = sheet.transform(&src).unwrap();
    assert_eq!(
        out.to_xml().unwrap(),
        r#"<out><!--generated--><?target info?><box k="v"><n>99</n></box></out>"#
    );
    let out_root = out.root().unwrap();
    let box_el = out.last_element_child(out_root).unwrap();
    let n_el = out.first_element_child(box_el).unwrap();
    let n_val = out.first_child(n_el).unwrap();
    assert!(matches!(out.value(n_val), Some(Value::Int(99))));
}

#[test]
fn xslt_error_codes() {
    let strings = pool();
    let src = Document::parse_xml(&strings, br#"<r/>"#).unwrap();

    let bad_root = Document::parse_xml(
        &strings,
        br#"<k:key xmlns:k="http://www.w3.org/1999/XSL/Transform"/>"#,
    )
    .unwrap();
    assert_eq!(
        Stylesheet::compile(&bad_root).unwrap_err().code(),
        ErrorCode::Xtse0150
    );

    let no_ver = Document::parse_xml(
        &strings,
        br#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform"/>"#,
    )
    .unwrap();
    assert_eq!(
        Stylesheet::compile(&no_ver).unwrap_err().code(),
        ErrorCode::Xtse0010
    );

    let bad_pat = Document::parse_xml(
        &strings,
        br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:template match="1 + 2"/></xsl:stylesheet>"#,
    )
    .unwrap();
    assert_eq!(
        Stylesheet::compile(&bad_pat).unwrap_err().code(),
        ErrorCode::Xtse0340
    );

    let missing_tmpl = Document::parse_xml(
        &strings,
        br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:template match="/"><xsl:call-template name="nope"/></xsl:template></xsl:stylesheet>"#,
    )
    .unwrap();
    assert_eq!(
        Stylesheet::compile(&missing_tmpl).unwrap_err().code(),
        ErrorCode::Xtse0650
    );

    let late_attr = Document::parse_xml(
        &strings,
        br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:template match="/"><el><child/><xsl:attribute name="a">1</xsl:attribute></el></xsl:template></xsl:stylesheet>"#,
    )
    .unwrap();
    assert_eq!(
        Stylesheet::compile(&late_attr)
            .unwrap()
            .transform(&src)
            .err()
            .unwrap()
            .code(),
        ErrorCode::Xtde0410
    );
}

#[test]
fn current_and_xsl_key() {
    let strings = pool();
    let src = Document::parse_xml(
        &strings,
        br#"<doc><defs><def id="a">Alpha</def><def id="b">Beta</def></defs><refs><ref to="b"/><ref to="a"/></refs></doc>"#,
    )
    .unwrap();
    let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
      <xsl:key name="defs" match="def" use="@id"/>
      <xsl:key name="numeric" match="def" use="number('3.7')"/>
      <xsl:template match="/doc">
        <out>
          <numeric><xsl:value-of select="count(key('numeric',3.7))"/></numeric>
          <by-cur><xsl:for-each select="refs/ref"><xsl:value-of select="/doc/defs/def[@id = current()/@to]"/></xsl:for-each></by-cur>
          <by-key><xsl:for-each select="refs/ref"><xsl:value-of select="key('defs', @to)"/></xsl:for-each></by-key>
        </out>
      </xsl:template>
    </xsl:stylesheet>"#;
    let sheet =
        Stylesheet::compile(&Document::parse_xml(&strings, xsl).unwrap())
            .unwrap();
    let out = sheet.transform(&src).unwrap();
    assert_eq!(
        out.to_xml().unwrap(),
        "<out><numeric>2</numeric><by-cur>BetaAlpha</by-cur><by-key>BetaAlpha</by-key></out>"
    );

    let bad_key = Document::parse_xml(
        &strings,
        br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:template match="/"><x><xsl:value-of select="key('missing', '1')"/></x></xsl:template></xsl:stylesheet>"#,
    )
    .unwrap();
    assert_eq!(
        Stylesheet::compile(&bad_key)
            .unwrap()
            .transform(&src)
            .err()
            .unwrap()
            .code(),
        ErrorCode::Xtde1260
    );
}

#[test]
fn xsl_function_recursion_and_errors() {
    let strings = pool();
    let src = Document::parse_xml(&strings, br#"<r/>"#).unwrap();
    let xsl = br#"<xsl:stylesheet version="4.0" exclude-result-prefixes="f" xmlns:f="urn:f" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
      <xsl:function name="f:fact">
        <xsl:param name="n"/>
        <xsl:choose>
          <xsl:when test="$n &lt;= 1"><xsl:sequence select="1"/></xsl:when>
          <xsl:otherwise><xsl:sequence select="$n * f:fact($n - 1)"/></xsl:otherwise>
        </xsl:choose>
      </xsl:function>
      <xsl:function name="f:meta">
        <xsl:param name="k"/>
        <xsl:param name="v"/>
        <xsl:sequence select="map { $k: $v }"/>
      </xsl:function>
      <xsl:template match="/r">
        <out fact="{f:fact(5)}" m="{f:meta('ok', 7)?ok}"/>
      </xsl:template>
    </xsl:stylesheet>"#;
    let sheet =
        Stylesheet::compile(&Document::parse_xml(&strings, xsl).unwrap())
            .unwrap();
    let out = sheet.transform(&src).unwrap();
    assert_eq!(out.to_xml().unwrap(), r#"<out fact="120" m="7"/>"#);

    let bad_fn = Document::parse_xml(
        &strings,
        br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:function name="bare" visibility="public"><xsl:sequence select="1"/></xsl:function></xsl:stylesheet>"#,
    )
    .unwrap();
    assert_eq!(
        Stylesheet::compile(&bad_fn).unwrap_err().code(),
        ErrorCode::Xtse0740
    );
}

#[test]
fn xsl_for_each_group_and_number() {
    let strings = pool();
    let src = Document::parse_xml(
        &strings,
        br#"<doc>
          <item cat="b">b1</item>
          <item cat="a">a1</item>
          <item cat="b">b2</item>
          <item cat="a">a2</item>
          <item cat="a">a3</item>
          <sec><sub/><sub/></sec>
        </doc>"#,
    )
    .unwrap();
    let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
      <xsl:template match="/doc">
        <out>
          <by>
            <xsl:for-each-group select="item" group-by="@cat">
              <xsl:sort select="current-grouping-key()"/>
              <g key="{current-grouping-key()}" n="{count(current-group())}"/>
            </xsl:for-each-group>
          </by>
          <adj>
            <xsl:for-each-group select="item" group-adjacent="@cat">
              <g key="{current-grouping-key()}" n="{count(current-group())}"/>
            </xsl:for-each-group>
          </adj>
          <nums>
            <v><xsl:number value="3" format="01"/></v>
            <a><xsl:number value="2" format="a"/></a>
            <r><xsl:number value="9" format="I"/></r>
            <m><xsl:for-each select="sec/sub"><xsl:number level="multiple" count="sec|sub" format="1.1"/></xsl:for-each></m>
          </nums>
        </out>
      </xsl:template>
    </xsl:stylesheet>"#;
    let sheet =
        Stylesheet::compile(&Document::parse_xml(&strings, xsl).unwrap())
            .unwrap();
    let out = sheet.transform(&src).unwrap();
    assert_eq!(
        out.to_xml().unwrap(),
        r#"<out><by><g key="a" n="3"/><g key="b" n="2"/></by><adj><g key="b" n="1"/><g key="a" n="1"/><g key="b" n="1"/><g key="a" n="2"/></adj><nums><v>03</v><a>b</a><r>IX</r><m>1.11.2</m></nums></out>"#
    );
}

#[test]
fn include_import_precedence_and_resolver_security() {
    let strings = pool();
    let src = Document::parse_xml(
        &strings,
        br#"<doc><item kind="x">hi</item></doc>"#,
    )
    .unwrap();

    // Deny-by-default: no resolver rejects xsl:import and xsl:include.
    let no_res_imp = Document::parse_xml(
        &strings,
        br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
          <xsl:import href="lib.xsl"/>
        </xsl:stylesheet>"#,
    )
    .unwrap();
    assert_eq!(
        Stylesheet::compile(&no_res_imp).unwrap_err().code(),
        ErrorCode::Xtse0165
    );
    let no_res_inc = Document::parse_xml(
        &strings,
        br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
          <xsl:include href="lib.xsl"/>
        </xsl:stylesheet>"#,
    )
    .unwrap();
    assert_eq!(
        Stylesheet::compile(&no_res_inc).unwrap_err().code(),
        ErrorCode::Xtse0165
    );

    // Import precedence beats template priority and overrides named
    // templates, globals, and functions.
    let imported = Document::parse_xml(
        &strings,
        br#"<xsl:stylesheet version="4.0" exclude-result-prefixes="f" xmlns:f="urn:f" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
          <xsl:variable name="label" select="'imported'"/>
          <xsl:function name="f:tag"><xsl:sequence select="'old'"/></xsl:function>
          <xsl:template name="n"><n>old</n></xsl:template>
          <xsl:template match="item" priority="100"><imp><xsl:value-of select="."/></imp></xsl:template>
        </xsl:stylesheet>"#,
    )
    .unwrap();
    let main_imp = Document::parse_xml(
        &strings,
        br#"<xsl:stylesheet version="4.0" exclude-result-prefixes="f" xmlns:f="urn:f" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
          <xsl:import href="../shared/base.xsl"/>
          <xsl:variable name="label" select="'main'"/>
          <xsl:function name="f:tag"><xsl:sequence select="'new'"/></xsl:function>
          <xsl:template name="n"><n>new</n></xsl:template>
          <xsl:template match="/doc">
            <out label="{$label}" tag="{f:tag()}"><xsl:call-template name="n"/><xsl:apply-templates select="item"/></out>
          </xsl:template>
          <xsl:template match="item"><main><xsl:value-of select="."/></main></xsl:template>
        </xsl:stylesheet>"#,
    )
    .unwrap();
    let mut resolver = MemoryResolver::new();
    resolver.add("shared/base.xsl", &imported);
    let opts = CompileOptions::new()
        .with_resolver(&resolver)
        .with_base_uri("app/main.xsl");
    let sheet = Stylesheet::compile_with(&main_imp, &opts).unwrap();
    assert_eq!(
        sheet.transform(&src).unwrap().to_xml().unwrap(),
        r#"<out label="main" tag="new"><n>new</n><main>hi</main></out>"#
    );

    // Path traversal and URI schemes rejected uniformly with XTSE0165.
    assert_eq!(
        resolver
            .resolve("../../etc/passwd", Some("app/main.xsl"))
            .err()
            .unwrap()
            .code(),
        ErrorCode::Xtse0165
    );
    assert_eq!(
        resolver
            .resolve("file:///etc/passwd", Some("app/main.xsl"))
            .err()
            .unwrap()
            .code(),
        ErrorCode::Xtse0165
    );

    // xsl:include keeps the same precedence so higher priority wins.
    let inc_part = Document::parse_xml(
        &strings,
        br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
          <xsl:template match="item" priority="5"><hi-prio><xsl:value-of select="."/></hi-prio></xsl:template>
        </xsl:stylesheet>"#,
    )
    .unwrap();
    let main_inc = Document::parse_xml(
        &strings,
        br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
          <xsl:include href="part.xsl"/>
          <xsl:template match="/doc"><out><xsl:apply-templates select="item"/></out></xsl:template>
          <xsl:template match="item" priority="1"><lo-prio/></xsl:template>
        </xsl:stylesheet>"#,
    )
    .unwrap();
    let mut r_inc = MemoryResolver::new();
    r_inc.add("part.xsl", &inc_part);
    let inc_sheet = Stylesheet::compile_with(
        &main_inc,
        &CompileOptions::new().with_resolver(&r_inc).with_base_uri("main.xsl"),
    )
    .unwrap();
    assert_eq!(
        inc_sheet.transform(&src).unwrap().to_xml().unwrap(),
        "<out><hi-prio>hi</hi-prio></out>"
    );

    // Imports can follow local declarations from XSLT 3.0 onward.
    let late = Document::parse_xml(
        &strings,
        br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
          <xsl:template match="item"><local/></xsl:template>
          <xsl:import href="part.xsl"/>
        </xsl:stylesheet>"#,
    ).unwrap();
    let opts =
        CompileOptions::new().with_resolver(&r_inc).with_base_uri("main.xsl");
    let sheet = Stylesheet::compile_with(&late, &opts).unwrap();
    assert_eq!(sheet.transform(&src).unwrap().to_xml().unwrap(), "<local/>");

    // XSLT 2.0 requires imports first.
    let late_imp = Document::parse_xml(
        &strings,
        br#"<xsl:stylesheet version="2.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
          <xsl:template match="/"><a/></xsl:template>
          <xsl:import href="part.xsl"/>
        </xsl:stylesheet>"#,
    )
    .unwrap();
    assert_eq!(
        Stylesheet::compile_with(
            &late_imp,
            &CompileOptions::new()
                .with_resolver(&r_inc)
                .with_base_uri("main.xsl"),
        )
        .unwrap_err()
        .code(),
        ErrorCode::Xtse0200
    );
}

#[test]
fn include_import_cycles_diamonds_and_limits() {
    let strings = pool();

    // Circular xsl:include -> XTSE0180.
    let inc_a = Document::parse_xml(
        &strings,
        br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:include href="b.xsl"/></xsl:stylesheet>"#,
    )
    .unwrap();
    let inc_b = Document::parse_xml(
        &strings,
        br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:include href="a.xsl"/></xsl:stylesheet>"#,
    )
    .unwrap();
    let mut r_inc = MemoryResolver::new();
    r_inc.add("a.xsl", &inc_a);
    r_inc.add("b.xsl", &inc_b);
    assert_eq!(
        Stylesheet::compile_with(
            &inc_a,
            &CompileOptions::new()
                .with_resolver(&r_inc)
                .with_base_uri("a.xsl"),
        )
        .unwrap_err()
        .code(),
        ErrorCode::Xtse0180
    );

    // Circular xsl:import -> XTSE0210.
    let imp_a = Document::parse_xml(
        &strings,
        br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:import href="b.xsl"/></xsl:stylesheet>"#,
    )
    .unwrap();
    let imp_b = Document::parse_xml(
        &strings,
        br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:import href="a.xsl"/></xsl:stylesheet>"#,
    )
    .unwrap();
    let mut r_imp = MemoryResolver::new();
    r_imp.add("a.xsl", &imp_a);
    r_imp.add("b.xsl", &imp_b);
    assert_eq!(
        Stylesheet::compile_with(
            &imp_a,
            &CompileOptions::new()
                .with_resolver(&r_imp)
                .with_base_uri("a.xsl"),
        )
        .unwrap_err()
        .code(),
        ErrorCode::Xtse0210
    );

    // A module imported twice counts twice, each time with its own
    // import precedence (XSLT 4.0 §3.12.3).
    let common = Document::parse_xml(
        &strings,
        br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:template match="c"><c/></xsl:template></xsl:stylesheet>"#,
    )
    .unwrap();
    let left = Document::parse_xml(
        &strings,
        br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:import href="common.xsl"/><xsl:template match="l"><l/></xsl:template></xsl:stylesheet>"#,
    )
    .unwrap();
    let right = Document::parse_xml(
        &strings,
        br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:import href="common.xsl"/><xsl:template match="r"><r/></xsl:template></xsl:stylesheet>"#,
    )
    .unwrap();
    let top = Document::parse_xml(
        &strings,
        br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:import href="left.xsl"/><xsl:import href="right.xsl"/></xsl:stylesheet>"#,
    )
    .unwrap();
    let mut r_dia = MemoryResolver::new();
    r_dia.add("common.xsl", &common);
    r_dia.add("left.xsl", &left);
    r_dia.add("right.xsl", &right);
    let sheet = Stylesheet::compile_with(
        &top,
        &CompileOptions::new().with_resolver(&r_dia).with_base_uri("top.xsl"),
    )
    .unwrap();
    assert_eq!(sheet.template_count(), 4);

    // max_depth and max_modules limits -> XTSE0165.
    assert_eq!(
        Stylesheet::compile_with(
            &top,
            &CompileOptions::new()
                .with_resolver(&r_dia)
                .with_base_uri("top.xsl")
                .with_max_depth(1),
        )
        .unwrap_err()
        .code(),
        ErrorCode::Xtse0165
    );
    assert_eq!(
        Stylesheet::compile_with(
            &top,
            &CompileOptions::new()
                .with_resolver(&r_dia)
                .with_base_uri("top.xsl")
                .with_max_modules(2),
        )
        .unwrap_err()
        .code(),
        ErrorCode::Xtse0165
    );
}

#[test]
fn temporary_trees_and_strip_preserve_space() {
    let strings = pool();

    // Temporary tree in xsl:variable body supports XPath and copy-of.
    let xsl_tmp = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
      <xsl:template match="/">
        <xsl:variable name="tmp"><items><item>alpha</item><item>beta</item></items></xsl:variable>
        <out first="{$tmp/items/item[1]}" count="{count($tmp/items/item)}">
          <xsl:copy-of select="$tmp/items/item[2]"/>
        </out>
      </xsl:template>
    </xsl:stylesheet>"#;
    let src = Document::parse_xml(&strings, br#"<r/>"#).unwrap();
    let sheet =
        Stylesheet::compile(&Document::parse_xml(&strings, xsl_tmp).unwrap())
            .unwrap();
    assert_eq!(
        sheet.transform(&src).unwrap().to_xml().unwrap(),
        r#"<out first="alpha" count="2"><item>beta</item></out>"#
    );

    // strip-space / preserve-space with precedence & specificity
    let xsl_space = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
      <xsl:strip-space elements="*"/>
      <xsl:preserve-space elements="pre"/>
      <xsl:template match="/doc">
        <out doc-children="{count(node())}" pre-len="{string-length(pre)}">
          <xsl:copy-of select="item"/>
        </out>
      </xsl:template>
    </xsl:stylesheet>"#;
    let ws_src = Document::parse_xml(
        &strings,
        br#"<doc>
          <item>a</item>
          <pre>   </pre>
        </doc>"#,
    )
    .unwrap();
    let s_sheet = Stylesheet::compile(
        &Document::parse_xml(&strings, xsl_space).unwrap(),
    )
    .unwrap();
    assert_eq!(
        s_sheet.transform(&ws_src).unwrap().to_xml().unwrap(),
        r#"<out doc-children="2" pre-len="3"><item>a</item></out>"#
    );

    // strip-space preserves typed exi::Value payloads
    let mut typed_src = Document::new(&strings);
    let root = typed_src.new_element("doc").unwrap();
    typed_src.set_root(root).unwrap();
    let ws = typed_src.new_text("   \n  ");
    typed_src.append_child(root, ws).unwrap();
    let n = typed_src.new_element("n").unwrap();
    typed_src.append_child(root, n).unwrap();
    let val = typed_src.new_value(exi::OwnedValue::Int(7));
    typed_src.append_child(n, val).unwrap();
    let out = s_sheet.transform(&typed_src).unwrap();
    assert_eq!(
        out.to_xml().unwrap(),
        r#"<out doc-children="1" pre-len="0"/>"#
    );
}

#[test]
fn apply_imports_next_match_current_mode_and_tunnel() {
    let strings = pool();
    let src = Document::parse_xml(&strings, br#"<doc><item>x</item></doc>"#)
        .unwrap();

    // apply-imports
    let base = Document::parse_xml(
        &strings,
        br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
          <xsl:template match="item"><b><xsl:value-of select="."/></b></xsl:template>
        </xsl:stylesheet>"#,
    )
    .unwrap();
    let main = Document::parse_xml(
        &strings,
        br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
          <xsl:import href="base.xsl"/>
          <xsl:template match="/doc"><out><xsl:apply-templates select="item"/></out></xsl:template>
          <xsl:template match="item"><wrap><xsl:apply-imports/></wrap></xsl:template>
        </xsl:stylesheet>"#,
    )
    .unwrap();
    let mut r = MemoryResolver::new();
    r.add("base.xsl", &base);
    let sheet = Stylesheet::compile_with(
        &main,
        &CompileOptions::new().with_resolver(&r).with_base_uri("main.xsl"),
    )
    .unwrap();
    assert_eq!(
        sheet.transform(&src).unwrap().to_xml().unwrap(),
        "<out><wrap><b>x</b></wrap></out>"
    );

    // next-match
    let xsl_nm = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
      <xsl:template match="/doc"><out><xsl:apply-templates select="item"/></out></xsl:template>
      <xsl:template match="item" priority="1"><p1><xsl:next-match/></p1></xsl:template>
      <xsl:template match="item" priority="2"><p2><xsl:next-match/></p2></xsl:template>
    </xsl:stylesheet>"#;
    let nm_sheet =
        Stylesheet::compile(&Document::parse_xml(&strings, xsl_nm).unwrap())
            .unwrap();
    assert_eq!(
        nm_sheet.transform(&src).unwrap().to_xml().unwrap(),
        "<out><p2><p1>x</p1></p2></out>"
    );

    // mode="#current" and tunnel="yes"
    let xsl_mt = br##"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
      <xsl:template match="/doc">
        <out>
          <xsl:apply-templates select="mid" mode="m">
            <xsl:with-param name="t" select="'secret'" tunnel="yes"/>
          </xsl:apply-templates>
        </out>
      </xsl:template>
      <xsl:template match="mid" mode="m">
        <m><xsl:apply-templates select="leaf" mode="#current"/></m>
      </xsl:template>
      <xsl:template match="leaf" mode="m">
        <xsl:param name="t" tunnel="yes"/>
        <l><xsl:value-of select="$t"/></l>
      </xsl:template>
    </xsl:stylesheet>"##;
    let mt_src =
        Document::parse_xml(&strings, br#"<doc><mid><leaf/></mid></doc>"#)
            .unwrap();
    let mt_sheet =
        Stylesheet::compile(&Document::parse_xml(&strings, xsl_mt).unwrap())
            .unwrap();
    assert_eq!(
        mt_sheet.transform(&mt_src).unwrap().to_xml().unwrap(),
        "<out><m><l>secret</l></m></out>"
    );
}

#[test]
fn try_catch_message_hof_function_and_limits() {
    let strings = pool();
    let src = Document::parse_xml(&strings, br#"<r/>"#).unwrap();

    // xsl:try / xsl:catch rolls back partial output and binds $err:code
    let xsl_try = br#"<xsl:stylesheet version="4.0" exclude-result-prefixes="err" xmlns:err="http://www.w3.org/2005/xqt-errors" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
      <xsl:template match="/">
        <out>
          <xsl:try>
            <partial/>
            <xsl:value-of select="1 idiv 0"/>
            <xsl:catch errors="err:FOAR0001">
              <caught code="{$err:code}" desc="{$err:description}"/>
            </xsl:catch>
          </xsl:try>
        </out>
      </xsl:template>
    </xsl:stylesheet>"#;
    let try_sheet =
        Stylesheet::compile(&Document::parse_xml(&strings, xsl_try).unwrap())
            .unwrap();
    let out_xml = try_sheet.transform(&src).unwrap().to_xml().unwrap();
    assert!(!out_xml.contains("<partial"));
    assert!(out_xml.contains(r#"<caught code="err:FOAR0001""#));

    // xsl:message terminate="no" continues; terminate="yes" -> XTMM9000
    let xsl_msg_ok = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
      <xsl:template match="/"><ok><xsl:message terminate="no">note</xsl:message></ok></xsl:template>
    </xsl:stylesheet>"#;
    assert_eq!(
        Stylesheet::compile(
            &Document::parse_xml(&strings, xsl_msg_ok).unwrap()
        )
        .unwrap()
        .transform(&src)
        .unwrap()
        .to_xml()
        .unwrap(),
        "<ok/>"
    );
    let xsl_msg_die = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
      <xsl:template match="/"><ok><xsl:message terminate="yes">boom</xsl:message></ok></xsl:template>
    </xsl:stylesheet>"#;
    let err = Stylesheet::compile(
        &Document::parse_xml(&strings, xsl_msg_die).unwrap(),
    )
    .unwrap()
    .transform(&src)
    .err()
    .unwrap();
    assert_eq!(err.code(), ErrorCode::Xtmm9000);
    assert_eq!(err.detail(), "boom");

    // xsl:function passed as first-class HOF argument
    let xsl_hof = br#"<xsl:stylesheet version="4.0" exclude-result-prefixes="local" xmlns:local="urn:local" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
      <xsl:function name="local:sq"><xsl:param name="n"/><xsl:sequence select="$n * $n"/></xsl:function>
      <xsl:template match="/"><out><xsl:value-of select="for-each(1 to 4, local:sq#1)" separator=","/></out></xsl:template>
    </xsl:stylesheet>"#;
    assert_eq!(
        Stylesheet::compile(&Document::parse_xml(&strings, xsl_hof).unwrap())
            .unwrap()
            .transform(&src)
            .unwrap()
            .to_xml()
            .unwrap(),
        "<out>1,4,9,16</out>"
    );

    // Runtime limits: template recursion, xsl:function recursion,
    // output nodes
    let xsl_trec = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
      <xsl:template match="/"><xsl:call-template name="loop"/></xsl:template>
      <xsl:template name="loop"><xsl:call-template name="loop"/></xsl:template>
    </xsl:stylesheet>"#;
    let opts = TransformOptions::new().with_max_depth(8);
    assert_eq!(
        Stylesheet::compile(&Document::parse_xml(&strings, xsl_trec).unwrap())
            .unwrap()
            .transform_with(&src, &opts)
            .err()
            .unwrap()
            .code(),
        ErrorCode::LimitExceeded
    );

    let xsl_frec = br#"<xsl:stylesheet version="4.0" xmlns:local="urn:local" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
      <xsl:function name="local:inf"><xsl:sequence select="local:inf()"/></xsl:function>
      <xsl:template match="/"><out><xsl:value-of select="local:inf()"/></out></xsl:template>
    </xsl:stylesheet>"#;
    assert_eq!(
        Stylesheet::compile(&Document::parse_xml(&strings, xsl_frec).unwrap())
            .unwrap()
            .transform_with(&src, &opts)
            .err()
            .unwrap()
            .code(),
        ErrorCode::LimitExceeded
    );

    let xsl_nodes = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
      <xsl:template match="/"><out><xsl:for-each select="1 to 20"><i/></xsl:for-each></out></xsl:template>
    </xsl:stylesheet>"#;
    let node_opts = TransformOptions::new().with_max_output_nodes(5);
    assert_eq!(
        Stylesheet::compile(
            &Document::parse_xml(&strings, xsl_nodes).unwrap()
        )
        .unwrap()
        .transform_with(&src, &node_opts)
        .err()
        .unwrap()
        .code(),
        ErrorCode::LimitExceeded
    );
}

#[test]
fn named_entry_and_global_context() {
    let strings = pool();
    let src = Document::parse_xml(&strings, b"<input/>").unwrap();
    let xsl = Document::parse_xml(&strings, br#"<xsl:stylesheet version="4.0"
        xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
        <xsl:template match="/"><wrong/></xsl:template>
        <xsl:template name="main"><out><xsl:value-of select="name(/*)"/></out></xsl:template>
    </xsl:stylesheet>"#).unwrap();
    let sheet = Stylesheet::compile(&xsl).unwrap();
    let opts = TransformOptions::new()
        .with_initial_template(OwnedName::new("", "main"));
    assert_eq!(
        sheet.transform_with(&src, &opts).unwrap().to_xml().unwrap(),
        "<out>input</out>"
    );
    assert_eq!(
        sheet
            .transform_with(&src, &opts.clone().without_global_context())
            .err()
            .unwrap()
            .code(),
        ErrorCode::Xpdy0002
    );
    let other = opts.with_initial_template(OwnedName::new("", "missing"));
    assert_eq!(
        sheet.transform_with(&src, &other).err().unwrap().code(),
        ErrorCode::Xtde0040
    );
}

#[test]
fn function_copies_temporary_node() {
    let strings = pool();
    let src = Document::parse_xml(&strings, b"<input/>").unwrap();
    let xsl = br#"<xsl:stylesheet version="4.0" xmlns:f="urn:f"
      exclude-result-prefixes="f" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
      <xsl:function name="f:copy"><xsl:param name="node"/><xsl:copy-of select="$node"/></xsl:function>
      <xsl:template match="/"><xsl:variable name="in"><a><c>value</c></a></xsl:variable>
        <out><xsl:value-of select="f:copy($in//c)"/></out></xsl:template>
    </xsl:stylesheet>"#;
    let sheet =
        Stylesheet::compile(&Document::parse_xml(&strings, xsl).unwrap())
            .unwrap();
    assert_eq!(
        sheet.transform(&src).unwrap().to_xml().unwrap(),
        "<out>value</out>"
    );
}

#[test]
fn mode_builtins() {
    let strings = pool();
    let src =
        Document::parse_xml(&strings, br#"<a b="1"><c>text</c></a>"#).unwrap();
    for (rule, expected) in [
        ("shallow-copy", r#"<out><a b="1"><d/></a></out>"#),
        ("deep-copy", r#"<out><a b="1"><c>text</c></a></out>"#),
        ("shallow-skip", "<out><d/></out>"),
        ("deep-skip", "<out/>"),
        ("text-only-copy", "<out><d/></out>"),
        ("fail", ""),
    ] {
        let style = format!(
            r#"<xsl:stylesheet version="4.0" default-mode="m"
            xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
            <xsl:mode name="m" on-no-match="{rule}"/>
            <xsl:template match="/"><out><xsl:apply-templates/></out></xsl:template>
            <xsl:template match="c" mode="m"><d/></xsl:template>
          </xsl:stylesheet>"#
        );
        let result = Stylesheet::compile(
            &Document::parse_xml(&strings, style.as_bytes()).unwrap(),
        )
        .unwrap()
        .transform(&src);
        if rule == "fail" {
            assert_eq!(result.err().unwrap().code(), ErrorCode::Xtde0555);
        } else {
            assert_eq!(result.unwrap().to_xml().unwrap(), expected, "{rule}");
        }
    }
}

#[test]
fn simplified_stylesheet_sequences() {
    let strings = pool();
    let src = Document::parse_xml(&strings, br#"<doc a="abc"/>"#).unwrap();
    let style = br#"<out xsl:version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
        <xsl:sequence select="/*/@a"/>
        <xsl:sequence><xsl:sequence select="1 to 3"/></xsl:sequence>
        <xsl:copy-of select="4"/><b/><xsl:sequence select="5"/>
    </out>"#;
    let sheet =
        Stylesheet::compile(&Document::parse_xml(&strings, style).unwrap())
            .unwrap();
    assert_eq!(
        sheet.transform(&src).unwrap().to_xml().unwrap(),
        r#"<out a="abc">1 2 3 4<b/>5</out>"#
    );
}

#[test]
fn empty_constructor_fallback_and_simple_content() {
    let strings = pool();
    let src = Document::parse_xml(&strings, b"<doc/>").unwrap();
    let style = br#"<out xsl:version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
        <a><xsl:sequence select="()"/><xsl:on-empty select="1 to 2"/></a>
        <b><xsl:value-of><xsl:sequence select="1 to 3"/></xsl:value-of><xsl:on-empty>wrong</xsl:on-empty></b>
        <c><xsl:on-empty><xsl:text>ok</xsl:text></xsl:on-empty></c>
    </out>"#;
    let sheet =
        Stylesheet::compile(&Document::parse_xml(&strings, style).unwrap())
            .unwrap();
    assert_eq!(
        sheet.transform(&src).unwrap().to_xml().unwrap(),
        "<out><a>1 2</a><b>123</b><c>ok</c></out>"
    );
}

#[test]
fn ambiguous_mode() {
    let strings = pool();
    let src = Document::parse_xml(&strings, b"<doc/>").unwrap();
    let style = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
        <xsl:mode on-multiple-match="fail"/>
        <xsl:template match="/"><a/></xsl:template>
        <xsl:template match="/"><b/></xsl:template>
    </xsl:stylesheet>"#;
    let sheet =
        Stylesheet::compile(&Document::parse_xml(&strings, style).unwrap())
            .unwrap();
    assert_eq!(
        sheet.transform(&src).err().unwrap().code(),
        ErrorCode::Xtde0540
    );
}

#[test]
fn invalid_element_attribute() {
    let strings = pool();
    let style = br#"<out xsl:version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
        <xsl:element name="child" unknown="invalid"/>
    </out>"#;
    let doc = Document::parse_xml(&strings, style).unwrap();
    assert_eq!(
        Stylesheet::compile(&doc).err().unwrap().code(),
        ErrorCode::Xtse0090
    );
}

#[test]
fn xslt_four_branches_notes_and_extension_calls() {
    let strings = pool();
    let src = Document::parse_xml(&strings, b"<doc/>").unwrap();
    let style = br#"<xsl:stylesheet version="4.0" expand-text="yes"
        xmlns:xsl="http://www.w3.org/1999/XSL/Transform"
        xmlns:f="urn:f" extension-element-prefixes="f">
        <xsl:note>ignored</xsl:note>
        <xsl:template name="f:show"><xsl:param name="p"/>
            <xsl:if test="$p=1" then="error()" else="$p"/>
        </xsl:template>
        <xsl:template match="/">
            <out><f:missing><xsl:fallback><b/></xsl:fallback></f:missing>
                <f:show p="2+3"/><a>{7<xsl:note/>*6}</a>
                <xsl:choose><xsl:when test="false()" select="error()"/>
                <xsl:otherwise select="'ok'"/></xsl:choose>
            </out>
        </xsl:template>
    </xsl:stylesheet>"#;
    let sheet =
        Stylesheet::compile(&Document::parse_xml(&strings, style).unwrap())
            .unwrap();
    assert_eq!(
        sheet.transform(&src).unwrap().to_xml().unwrap(),
        "<out><b/>5<a>42</a>ok</out>"
    );
}

#[test]
fn stylesheet_space_and_text_constructors() {
    let strings = pool();
    let src = Document::parse_xml(&strings, b"<doc/>").unwrap();
    let style = br#"<xsl:stylesheet version="4.0"
        xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
        <xsl:template match="/">
            <out><xsl:if test="true()" xml:space="preserve"><a>  </a><xsl:if test="true()" xml:space="default">   </xsl:if> </xsl:if>
                <xsl:text select="1,2" separator="|"/>
                <xsl:text>  <xsl:value-of select="42"/>  </xsl:text>
            </out>
        </xsl:template>
    </xsl:stylesheet>"#;
    let doc = Document::parse_xml(&strings, style).unwrap();
    let sheet = Stylesheet::compile(&doc).unwrap();
    assert_eq!(
        sheet.transform(&src).unwrap().to_xml().unwrap(),
        "<out><a>  </a> 1|2  42  </out>"
    );
}

#[test]
fn switch_short_circuits_and_preserves_focus() {
    let strings = pool();
    let src = Document::parse_xml(&strings, b"<doc state='ready'/>").unwrap();
    let style = br#"<xsl:stylesheet version="4.0"
        xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
        <xsl:template match="/">
            <out><xsl:switch select="string(doc/@state)">
                <xsl:when test="('ready','queued')" select="name(doc)"/>
                <xsl:when test="error()" select="error()"/>
                <xsl:otherwise select="error()"/>
            </xsl:switch>
            <xsl:switch select="3">
                <xsl:when test="1 to 2" select="error()"/>
                <xsl:otherwise>!</xsl:otherwise>
                <xsl:fallback><xsl:sequence select="error()"/></xsl:fallback>
            </xsl:switch></out>
        </xsl:template>
    </xsl:stylesheet>"#;
    let doc = Document::parse_xml(&strings, style).unwrap();
    let sheet = Stylesheet::compile(&doc).unwrap();
    assert_eq!(
        sheet.transform(&src).unwrap().to_xml().unwrap(),
        "<out>doc!</out>"
    );
}

#[test]
fn attribute_set_ignores_indentation() {
    let strings = pool();
    let src = Document::parse_xml(&strings, b"<doc/>").unwrap();
    let style = br#"<xsl:stylesheet version="4.0"
        xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
        <xsl:attribute-set name="a" xml:space="preserve">
            <xsl:attribute name="id">1</xsl:attribute>
        </xsl:attribute-set>
        <xsl:template match="/"><out xsl:use-attribute-sets="a"/></xsl:template>
    </xsl:stylesheet>"#;
    let doc = Document::parse_xml(&strings, style).unwrap();
    let sheet = Stylesheet::compile(&doc).unwrap();
    assert_eq!(
        sheet.transform(&src).unwrap().to_xml().unwrap(),
        r#"<out id="1"/>"#
    );
}

#[test]
fn typed_sequence_constructors() {
    let strings = pool();
    let src = Document::parse_xml(&strings, b"<doc/>").unwrap();
    let style = br#"<xsl:stylesheet version="4.0"
        xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
        <xsl:variable name="numbers" as="item()*">
            <xsl:for-each select="1 to 3"><xsl:sequence select=". * 2"/></xsl:for-each>
        </xsl:variable>
        <xsl:template match="/">
            <xsl:variable name="empty" as="item()*">
                <xsl:switch select="1">
                    <xsl:when test="1" select="()"/>
                    <xsl:otherwise select="error()"/>
                </xsl:switch>
            </xsl:variable>
            <out count="{count($empty)}" n="{sum($numbers)}">
                <xsl:call-template name="show">
                    <xsl:with-param name="nodes" as="element()*"><a/><b/><c/></xsl:with-param>
                </xsl:call-template>
            </out>
        </xsl:template>
        <xsl:template name="show">
            <xsl:param name="nodes" as="element()*"/>
            <xsl:for-each select="$nodes"><xsl:value-of select="name()"/></xsl:for-each>
        </xsl:template>
    </xsl:stylesheet>"#;
    let doc = Document::parse_xml(&strings, style).unwrap();
    let sheet = Stylesheet::compile(&doc).unwrap();
    assert_eq!(
        sheet.transform(&src).unwrap().to_xml().unwrap(),
        r#"<out count="0" n="12">abc</out>"#
    );
}

#[test]
fn function_returns_detached_nodes() {
    let strings = pool();
    let src = Document::parse_xml(&strings, b"<doc/>").unwrap();
    let style = br#"<xsl:stylesheet version="4.0" xmlns:f="urn:f"
        exclude-result-prefixes="f" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
        <xsl:function name="f:make">
            <a><child/></a><xsl:text/><xsl:value-of select="1, 2"/>
        </xsl:function>
        <xsl:template match="/">
            <xsl:variable name="v" select="f:make()"/>
            <out nodes="{count($v)}" parents="{count($v/..)}"
                 texts="{count($v[self::text()])}"><xsl:copy-of select="$v"/></out>
        </xsl:template>
    </xsl:stylesheet>"#;
    let doc = Document::parse_xml(&strings, style).unwrap();
    let sheet = Stylesheet::compile(&doc).unwrap();
    assert_eq!(
        sheet.transform(&src).unwrap().to_xml().unwrap(),
        r#"<out nodes="3" parents="0" texts="2"><a><child/></a>1 2</out>"#
    );
}

#[test]
fn temporary_nodes_are_atomized_for_atomic_variables() {
    let strings = pool();
    let src = Document::parse_xml(&strings, b"<doc/>").unwrap();
    let style = br#"<xsl:stylesheet version="4.0" exclude-result-prefixes="xs"
        xmlns:xs="http://www.w3.org/2001/XMLSchema"
        xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
        <xsl:template match="/">
            <xsl:variable name="v" as="xs:integer*">
                <a>20</a><xsl:text>22</xsl:text>
            </xsl:variable>
            <xsl:variable name="s" as="xs:string">
                <xsl:apply-templates select="doc"/>
            </xsl:variable>
            <out n="{sum($v)}" empty-string="{$s instance of xs:string}">
                <xsl:copy select="doc"><xsl:value-of select="$v"/></xsl:copy>
            </out>
        </xsl:template>
        <xsl:template match="doc"><xsl:value-of select="''"/></xsl:template>
    </xsl:stylesheet>"#;
    let doc = Document::parse_xml(&strings, style).unwrap();
    let sheet = Stylesheet::compile(&doc).unwrap();
    assert_eq!(
        sheet.transform(&src).unwrap().to_xml().unwrap(),
        r#"<out n="42" empty-string="true"><doc>20 22</doc></out>"#
    );
}

#[cfg(feature = "xml")]
#[test]
fn copy_fragment_keeps_top_level_text() {
    let strings = pool();
    let style = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    <xsl:template match="/"><out><xsl:copy-of select="parse-xml-fragment('&lt;a/&gt;text&lt;b/&gt;')"/></out></xsl:template>
    </xsl:stylesheet>"#;
    let doc = Document::parse_xml(&strings, style).unwrap();
    let src = Document::parse_xml(&strings, b"<r/>").unwrap();
    let result = Stylesheet::compile(&doc).unwrap().transform(&src).unwrap();
    assert_eq!(result.to_xml().unwrap(), "<out><a/>text<b/></out>");
}

#[cfg(feature = "xml")]
#[test]
fn fragment_output_preserves_document_focus() {
    let strings = pool();
    let src = Document::parse_xml(&strings, b"<r/>").unwrap();
    let style = Document::parse_xml(&strings, br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    <xsl:template match="/"><xsl:text>before</xsl:text><a/><xsl:try><xsl:sequence select="1, 2"/><xsl:catch>caught</xsl:catch></xsl:try><b/>after</xsl:template>
    </xsl:stylesheet>"#).unwrap();
    let sheet = Stylesheet::compile(&style).unwrap();
    let out = sheet
        .transform_fragment(&src, &TransformOptions::new(), None)
        .unwrap();
    let check = exege::xpath::parse("count(/node()) = 5 and /a/parent::node() is . and /b/preceding-sibling::a and string(.) = 'before1 2after'").unwrap();
    assert!(
        check
            .evaluate(&out.primary)
            .unwrap()
            .effective_boolean_value()
            .unwrap()
    );
}

#[cfg(feature = "xml")]
#[test]
fn child_pattern_and_empty_text_boundaries() {
    let strings = pool();
    let src = Document::parse_xml(&strings, b"<r a='x'/>").unwrap();
    let style = Document::parse_xml(&strings, br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    <xsl:template match="node()">
        <out><xsl:sequence select="1, 2"/><xsl:value-of select="''"/><xsl:sequence select="3, 4"/><xsl:apply-templates select="@*"/></out>
    </xsl:template>
    </xsl:stylesheet>"#).unwrap();
    let result = Stylesheet::compile(&style).unwrap().transform(&src).unwrap();
    assert_eq!(result.to_xml().unwrap(), "<out>1 23 4x</out>");
}

#[cfg(feature = "xml")]
#[test]
fn filter_empty_items_before_atomic_spacing() {
    let strings = pool();
    let src = Document::parse_xml(&strings, b"<r/>").unwrap();
    let style = Document::parse_xml(&strings, br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    <xsl:template match="/"><out><xsl:where-populated>
      <xsl:sequence select="1, '', 2"/><xsl:value-of select="''"/><xsl:sequence select="3"/>
    </xsl:where-populated></out></xsl:template>
    </xsl:stylesheet>"#).unwrap();
    let result = Stylesheet::compile(&style).unwrap().transform(&src).unwrap();
    assert_eq!(result.to_xml().unwrap(), "<out>1 2 3</out>");
}

#[cfg(feature = "xml")]
#[test]
fn missing_and_supplied_parameters() {
    let strings = pool();
    let src = Document::parse_xml(&strings, b"<r/>").unwrap();
    let style = Document::parse_xml(&strings, br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    <xsl:param name="g" required="yes" tunnel="no"/>
    <xsl:template match="/"><xsl:param name="p" as="item()"/><out/></xsl:template>
    </xsl:stylesheet>"#).unwrap();
    let sheet = Stylesheet::compile(&style).unwrap();
    assert_eq!(
        sheet.transform(&src).err().unwrap().code().as_str(),
        "XTDE0050"
    );
    let opts = TransformOptions::new()
        .with_param(OwnedName::new("", "g"), Sequence::empty());
    assert_eq!(
        sheet.transform_with(&src, &opts).err().unwrap().code().as_str(),
        "XTDE0700"
    );
}

#[cfg(feature = "xml")]
#[test]
fn chained_pattern_positions_and_number_pictures() {
    let strings = pool();
    let src =
        Document::parse_xml(&strings, b"<r><x/><x a='1'/><x a='2'/><x/></r>")
            .unwrap();
    let style = Document::parse_xml(&strings, br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    <xsl:template match="/"><out><xsl:apply-templates select="r/x"/></out></xsl:template>
    <xsl:template match="x[@a][last()]">
      <xsl:number select="." start-at="0"/>
      <xsl:number value="1,2,3,4" format="[1+1-1]"/>
      <xsl:number value="999.6" grouping-size="3" grouping-separator=","/>
      <xsl:number value="()" format="[1]"/>
    </xsl:template>
    </xsl:stylesheet>"#).unwrap();
    let result = Stylesheet::compile(&style).unwrap().transform(&src).unwrap();
    assert_eq!(result.to_xml().unwrap(), "<out>2[1+2-3-4]1,000[]</out>");
}

#[cfg(feature = "xml")]
#[test]
fn atomic_next_match_and_grouped_paths() {
    let strings = pool();
    let src = Document::parse_xml(&strings, b"<r><a/><b/></r>").unwrap();
    let style = Document::parse_xml(&strings, br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform" xmlns:xs="http://www.w3.org/2001/XMLSchema" exclude-result-prefixes="xs">
    <xsl:template match="/"><out><xsl:apply-templates select="17, r/*"/></out></xsl:template>
    <xsl:template match=".[. instance of xs:integer]"><n><xsl:next-match/></n></xsl:template>
    <xsl:template match="r/(a|b)"><xsl:copy/></xsl:template>
    </xsl:stylesheet>"#).unwrap();
    let result = Stylesheet::compile(&style).unwrap().transform(&src).unwrap();
    assert_eq!(result.to_xml().unwrap(), "<out><n>17</n><a/><b/></out>");
}

#[cfg(feature = "xml")]
#[test]
fn declaration_errors_are_static() {
    let strings = pool();
    for (body, code) in [
        ("<xsl:template match='/' mode='a a'/>", "XTSE0550"),
        ("<xsl:template name='a/b'/>", "XTSE0020"),
        ("<xsl:template name='z:t'/>", "XTSE0280"),
        ("<xsl:template match='/'/>", "XTSE3085"),
        (
            "<xsl:mode on-no-match='fail'/><xsl:mode on-no-match='deep-copy'/>",
            "XTSE0545",
        ),
        (
            "<xsl:template name='a'><xsl:number value='1' count='x'/></xsl:template>",
            "XTSE0975",
        ),
    ] {
        let style = format!(
            "<xsl:package version='4.0' xmlns:xsl='http://www.w3.org/1999/XSL/Transform'>{body}</xsl:package>"
        );
        let doc = Document::parse_xml(&strings, style.as_bytes()).unwrap();
        assert_eq!(
            Stylesheet::compile(&doc).unwrap_err().code().as_str(),
            code,
            "{body}"
        );
    }
    assert!(exege::xslt::Pattern::parse("key('k',40+2)//a").is_err());
}

#[cfg(feature = "xml")]
#[test]
fn output_uris_and_computed_names() {
    let strings = pool();
    let src = Document::parse_xml(&strings, b"<r/>").unwrap();
    let style = Document::parse_xml(&strings, br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    <xsl:template match="/">
      <xsl:variable name="u" select="current-output-uri()"/>
      <out temp="{empty($u)}" uri="{current-output-uri()}"/>
      <xsl:result-document href="other.xml"><other uri="{current-output-uri()}"/></xsl:result-document>
    </xsl:template>
    </xsl:stylesheet>"#).unwrap();
    let opts =
        TransformOptions::new().with_base_output_uri("file:///tmp/main.xml");
    let result = Stylesheet::compile(&style)
        .unwrap()
        .transform_full(&src, &opts)
        .unwrap();
    assert_eq!(
        result.primary.to_xml().unwrap(),
        r#"<out temp="true" uri="file:///tmp/main.xml"/>"#
    );
    assert_eq!(
        result.secondary[0].1.to_xml().unwrap(),
        r#"<other uri="file:///tmp/other.xml"/>"#
    );
}

#[cfg(feature = "xml")]
#[test]
fn result_document_at_the_base_uri_is_the_principal_result() {
    use exege::xdm::{DocSet, Node};
    let strings = pool();
    let src = Document::parse_xml(&strings, b"<r/>").unwrap();
    let style = |body: &str| {
        let xsl = format!(
            r#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
            <xsl:template match="/">{body}</xsl:template></xsl:stylesheet>"#
        );
        let xsl = Document::parse_xml(&strings, xsl.as_bytes()).unwrap();
        Stylesheet::compile(&xsl).unwrap()
    };
    let none = TransformOptions::new();
    let based =
        TransformOptions::new().with_base_output_uri("file:///tmp/main.xml");
    let doc = |attrs: &str, body: &str| {
        format!("<xsl:result-document {attrs}>{body}</xsl:result-document>")
    };
    let other = doc("href='b.xml'", "<b/>");
    for (href, opts) in [
        ("", &none),
        ("", &based),
        ("href=''", &based),
        ("href='main.xml'", &based),
        ("href='file:///tmp/main.xml'", &based),
    ] {
        let sheet = style(&format!("{other}{}", doc(href, "<a/>")));
        let out = sheet.transform_full(&src, opts).unwrap();
        assert_eq!(out.primary.to_xml().unwrap(), "<a/>", "{href}");
        assert_eq!(out.secondary.len(), 1, "{href}");
        assert_eq!(out.secondary[0].0.as_ref(), "b.xml");
    }

    // Its own output definition applies.
    let sheet =
        style(&format!("{}{other}", doc("method='json' build-tree='no'", "")));
    let mut docs = DocSet::new().with_strings(&strings);
    let id = docs.add(&src);
    let node = Node::dom(id, src.document_node());
    let out = sheet.execute(&docs, Some(&node), &based).unwrap();
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].uri.as_deref(), Some("file:///tmp/main.xml"));
    assert_eq!(out[0].output.method(), "json");

    // A fragment may have any children.
    let sheet = style(&doc("", "text<a/><b/>"));
    let out = sheet.transform_fragment(&src, &based, None).unwrap();
    let test = exege::xpath::parse("count(/*) = 2 and /text() = 'text'");
    let found = test.unwrap().evaluate(&out.primary).unwrap();
    assert!(found.effective_boolean_value().unwrap());

    // Two results cannot have one URI.
    let a = doc("", "<a/>");
    for body in [format!("<x/>{a}"), format!("{a}<x/>"), a.repeat(2)] {
        let sheet = style(&body);
        for opts in [&none, &based] {
            let e = sheet.transform_full(&src, opts).err().unwrap();
            assert_eq!(e.code().as_str(), "XTDE1490", "{body}");
        }
    }
}

#[cfg(feature = "xml")]
#[test]
fn key_body_indexes_only_the_requested_subtree() {
    let strings = pool();
    let src = Document::parse_xml(&strings, b"<r><x id='z'/></r>").unwrap();
    let style = Document::parse_xml(&strings, br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    <xsl:key name="k" match="x"><xsl:sequence select="string(@id)"/></xsl:key>
    <xsl:template match="/">
      <xsl:variable name="t"><r><a><x id="z">A</x></a><x id="z">B</x></r></xsl:variable>
      <out><xsl:value-of select="key('k','z',$t/r/a)"/></out>
    </xsl:template>
    </xsl:stylesheet>"#).unwrap();
    let result = Stylesheet::compile(&style).unwrap().transform(&src).unwrap();
    assert_eq!(result.to_xml().unwrap(), "<out>A</out>");
}

#[cfg(feature = "xml")]
#[test]
fn document_options_and_base_node() {
    let strings = pool();
    let mut src = Document::parse_xml(&strings, b"<r/>").unwrap();
    src.set_url("file:///docs/main.xml");
    let data = Document::parse_xml(&strings, b"<a>  <b/>  </a>").unwrap();
    let mut docs = exege::xslt::MemoryDocResolver::new();
    docs.add("file:///docs/data.xml", &data);
    let style = Document::parse_xml(&strings, br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
    <xsl:template match="/">
      <out><xsl:value-of select="count(document('data.xml', /)/a/text()), count(document('data.xml', {'base-uri':base-uri(/),'strip-space':'all'})/a/text())"/></out>
    </xsl:template>
    </xsl:stylesheet>"#).unwrap();
    let result = Stylesheet::compile(&style)
        .unwrap()
        .transform_with_docs(&src, &TransformOptions::new(), &docs)
        .unwrap();
    assert_eq!(result.primary.to_xml().unwrap(), "<out>2 0</out>");
}

#[cfg(feature = "xml")]
#[test]
fn optional_function_arguments_use_caller_focus() {
    let strings = pool();
    let src = Document::parse_xml(&strings, b"<r value='7'/>").unwrap();
    let style = Document::parse_xml(&strings,br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform" xmlns:f="urn:f" exclude-result-prefixes="f">
    <xsl:function name="f:add">
        <xsl:param name="x"/>
        <xsl:param name="y" required="no" select="current()/@value"/>
        <xsl:sequence select="$x + $y"/>
    </xsl:function>
    <xsl:template match="r"><out><xsl:value-of select="f:add(3), f:add(3,4), function-available('f:add',1)"/></out></xsl:template>
    </xsl:stylesheet>"#).unwrap();
    let result = Stylesheet::compile(&style).unwrap().transform(&src).unwrap();
    assert_eq!(result.to_xml().unwrap(), "<out>10 7 true</out>");
}

#[cfg(feature = "xml")]
#[test]
fn absent_template_rule_and_group_errors() {
    let strings = pool();
    let src = Document::parse_xml(&strings, b"<r/>").unwrap();
    for (body, code) in [
        (
            "<xsl:for-each select='.'><xsl:next-match/></xsl:for-each>",
            "XTDE0560",
        ),
        ("<xsl:sequence select='current-group()'/>", "XTDE1061"),
        ("<xsl:sequence select='current-grouping-key()'/>", "XTDE1071"),
        ("<xsl:sequence select='true#0'/>", "XTDE0450"),
    ] {
        let style = format!(
            "<xsl:stylesheet version='4.0' xmlns:xsl='http://www.w3.org/1999/XSL/Transform'><xsl:template match='/'><out>{body}</out></xsl:template></xsl:stylesheet>"
        );
        let doc = Document::parse_xml(&strings, style.as_bytes()).unwrap();
        let sheet = Stylesheet::compile(&doc).unwrap();
        assert_eq!(sheet.transform(&src).err().unwrap().code().as_str(), code);
    }
}

#[cfg(feature = "xml")]
#[test]
fn declared_sequence_types() {
    let strings = pool();
    let source = Document::parse_xml(&strings, b"<a/>").unwrap();
    for (decl, body, code) in [
        (
            "",
            r#"<xsl:variable name="v" as="xs:integer" select="(1,2)"/>"#,
            "XTTE0570",
        ),
        (
            r#"<xsl:template name="t" as="xs:integer"><xsl:sequence select="'1'"/></xsl:template>"#,
            r#"<xsl:call-template name="t"/>"#,
            "XTTE0505",
        ),
        (
            r#"<xsl:template name="t"><xsl:param name="p" as="xs:boolean"/></xsl:template>"#,
            r#"<xsl:call-template name="t"><xsl:with-param name="p" select="1"/></xsl:call-template>"#,
            "XTTE0590",
        ),
        (
            r#"<xsl:function name="f:x" as="xs:string"><xsl:sequence select="1"/></xsl:function>"#,
            r#"<xsl:sequence select="f:x()"/>"#,
            "XTTE0780",
        ),
    ] {
        let xml = format!(
            r#"<xsl:stylesheet version="4.0" xmlns:f="urn:f" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">{decl}<xsl:template match="/"><out>{body}</out></xsl:template></xsl:stylesheet>"#
        );
        let sheet = Stylesheet::compile(
            &Document::parse_xml(&strings, xml.as_bytes()).unwrap(),
        )
        .unwrap();
        assert_eq!(
            sheet.transform(&source).err().unwrap().code().as_str(),
            code
        );
    }
}

/// Compiles `body` as a stylesheet and returns its result, or the code
/// of the error.
fn run_or_error(body: &str) -> Result<String, ErrorCode> {
    let strings = pool();
    let src = Document::parse_xml(
        &strings,
        b"<a xmlns:p='urn:p' x='1'><b><c/></b><b/></a>",
    )
    .unwrap();
    let style = format!(
        r##"<xsl:stylesheet version="4.0"
            xmlns:xsl="http://www.w3.org/1999/XSL/Transform"
            xmlns:xs="http://www.w3.org/2001/XMLSchema"
            xmlns:err="http://www.w3.org/2005/xqt-errors"
            exclude-result-prefixes="#all">{body}</xsl:stylesheet>"##
    );
    let doc = Document::parse_xml(&strings, style.as_bytes()).unwrap();
    let sheet = Stylesheet::compile(&doc).map_err(|e| e.code())?;
    let out = sheet.transform(&src).map_err(|e| e.code())?;
    Ok(out.to_xml().unwrap())
}

fn template(body: &str) -> Result<String, ErrorCode> {
    run_or_error(&format!(r#"<xsl:template match="/">{body}</xsl:template>"#))
}

#[test]
fn try_select_and_error_variables() {
    let out = template(
        r#"<o><xsl:try select="1 idiv 0">
            <xsl:catch errors="err:FOAR0001"
                select="local-name-from-QName($err:code)"/>
        </xsl:try></o>"#,
    );
    assert_eq!(out.unwrap(), "<o>FOAR0001</o>");
    // Nothing is left of a body that failed.
    let out = template(
        r#"<o><xsl:try><lost/><xsl:sequence select="error()"/>
            <xsl:catch><kept/></xsl:catch></xsl:try></o>"#,
    );
    assert_eq!(out.unwrap(), "<o><kept/></o>");
    let out = template(
        r#"<o><xsl:try select="1 idiv 0">
            <xsl:catch errors="err:FOTY0014"/></xsl:try></o>"#,
    );
    assert_eq!(out.unwrap_err(), ErrorCode::Foar0001);
}

#[test]
fn evaluate_sees_parameters_only() {
    let out = template(
        r#"<o><xsl:evaluate xpath="'$n + count(b)'" as="xs:integer"
            context-item="a"><xsl:with-param name="n" select="40"/>
        </xsl:evaluate></o>"#,
    );
    assert_eq!(out.unwrap(), "<o>42</o>");
    let out = template(
        r#"<xsl:variable name="hidden" select="1"/>
        <o><xsl:evaluate xpath="'$hidden'"/></o>"#,
    );
    assert_eq!(out.unwrap_err(), ErrorCode::Xtde3160);
}

#[test]
fn copies_are_new_trees() {
    let out = template(
        r#"<o><xsl:value-of select="exists(copy-of(a/b[1])/..),
            count(snapshot(a/b[1])/ancestor::node()),
            count(snapshot(a/b[1])/../node()),
            exists(snapshot(a/b[1])/../@x)"/></o>"#,
    );
    assert_eq!(out.unwrap(), "<o>false 2 1 true</o>");
}

#[test]
fn copies_keep_or_drop_namespaces() {
    let count = |attribute: &str| {
        template(&format!(
            r#"<xsl:variable name="v"><xsl:copy-of select="a" {attribute}/>
            </xsl:variable>
            <o><xsl:value-of select="count(in-scope-prefixes($v/a))"/></o>"#
        ))
        .unwrap()
    };
    assert_eq!(count(""), "<o>2</o>");
    assert_eq!(count(r#"copy-namespaces="no""#), "<o>1</o>");
}

#[test]
fn record_types_check_their_fields() {
    let types = r#"<xsl:record-type name="point" where="?x ge 0">
        <xsl:field name="x" as="xs:integer"/>
        <xsl:field name="y" as="xs:integer" select="7"/>
    </xsl:record-type>"#;
    let with = |select: &str| {
        run_or_error(&format!(
            r#"{types}<xsl:template match="/"><o><xsl:value-of
                select="{select}"/></o></xsl:template>"#
        ))
    };
    assert_eq!(with("point(3)?y").unwrap(), "<o>7</o>");
    assert!(with("point('a')?y").is_err());
    assert!(with("point(-1)?y").is_err());
}

#[test]
fn enclosed_modes_hold_their_rules() {
    let out = run_or_error(
        r#"<xsl:mode name="m"><xsl:template match="b"><in/></xsl:template>
        </xsl:mode>
        <xsl:template match="/"><o><xsl:apply-templates
            select="a/b" mode="m"/></o></xsl:template>"#,
    );
    assert_eq!(out.unwrap(), "<o><in/><in/></o>");
    let out = run_or_error(
        r#"<xsl:mode name="m"><xsl:template match="b"/></xsl:mode>
        <xsl:template match="b" mode="m"/>"#,
    );
    assert_eq!(out.unwrap_err(), ErrorCode::Xtse4020);
}

#[test]
fn declarations_are_checked() {
    let code = |body: &str| run_or_error(body).unwrap_err();
    assert_eq!(
        code(r#"<xsl:template match="b" nope="1"/>"#),
        ErrorCode::Xtse0090
    );
    assert_eq!(
        code(
            r#"<xsl:variable name="v" select="1"/>
            <xsl:variable name="v" select="2"/>"#
        ),
        ErrorCode::Xtse0630
    );
    assert_eq!(
        code(
            r#"<xsl:template name="t"/><xsl:template match="/">
            <xsl:call-template name="t"><xsl:with-param name="p"/>
            </xsl:call-template></xsl:template>"#
        ),
        ErrorCode::Xtse0680
    );
}

#[test]
fn key_lookups_merge_typed_and_repeated_values() {
    let strings = pool();
    let src = Document::parse_xml(
        &strings,
        b"<r><x id='b'>B</x><x id='a'>A</x><x id='b'>C</x><n>N</n></r>",
    )
    .unwrap();
    let style = Document::parse_xml(&strings, br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform" xmlns:xs="http://www.w3.org/2001/XMLSchema" exclude-result-prefixes="xs">
      <xsl:key name="k" match="x" use="@id"/>
      <xsl:key name="k" match="n" use="2"/>
      <xsl:template match="/">
        <out>
          <xsl:value-of select="key('k', ('a', xs:anyURI('b'), 'a', 2.0))" separator=""/>
          <xsl:text>|</xsl:text>
          <xsl:value-of select="key('k', ('missing', 'b', 'b', '2'))" separator=""/>
        </out>
      </xsl:template>
    </xsl:stylesheet>"#).unwrap();
    let out = Stylesheet::compile(&style).unwrap().transform(&src).unwrap();
    assert_eq!(out.to_xml().unwrap(), "<out>BACN|BC</out>");
}

#[test]
fn shared_eqname_resolution_preserves_default_namespaces_and_errors() {
    let strings = pool();
    let src =
        Document::parse_xml(&strings, b"<r><x id='v'>ok</x></r>").unwrap();
    let run = |expr: &str| {
        let xml = format!(
            r#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform" xmlns:p="urn:test" exclude-result-prefixes="p">
        <xsl:key name="p:k" match="x" use="@id"/>
        <xsl:template match="/"><out><xsl:value-of select="{expr}"/></out></xsl:template>
        </xsl:stylesheet>"#
        );
        let doc = Document::parse_xml(&strings, xml.as_bytes()).unwrap();
        let result = Stylesheet::compile(&doc).unwrap().transform(&src)?;
        Ok::<_, exege::Error>(result.content(result.root().unwrap()))
    };
    let names = "function-available('string'), \
                 element-available('xsl:value-of'), \
                 function-available('a·b')";
    assert_eq!(run(names).unwrap(), "true true false");
    assert_eq!(run("key('Q{urn:test}k','v')").unwrap(), "ok");
    for (expr, code) in [
        ("function-available('.bad')", ErrorCode::Xtde1400),
        ("element-available('xsl:1bad')", ErrorCode::Xtde1440),
        ("system-property('Q{bad{uri}name')", ErrorCode::Xtde1390),
        ("key('no:k','v')", ErrorCode::Xtde1260),
    ] {
        assert_eq!(run(expr).unwrap_err().code(), code, "{expr}");
    }
}

#[test]
fn dispatch_keeps_namespace_mode_priority_and_next_match() {
    let strings = pool();
    let src = Document::parse_xml(&strings, br#"<r xmlns:a="urn:a" xmlns:b="urn:b"><a:x id="i"/><b:x/><x/><y/></r>"#).unwrap();
    let xsl = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform" xmlns:a="urn:a" xmlns:b="urn:b" exclude-result-prefixes="a b">
      <xsl:template match="/"><out><xsl:apply-templates select="r/*" mode="m"/></out></xsl:template>
      <xsl:template match="a:x">wrong mode</xsl:template>
      <xsl:template match="*" mode="m">W</xsl:template>
      <xsl:template match="a:x" mode="m">A<xsl:apply-templates select="@*" mode="m"/></xsl:template>
      <xsl:template match="@id" mode="m">I</xsl:template>
      <xsl:template match="r/a:x[@id]" mode="m">P<xsl:next-match/></xsl:template>
      <xsl:template match="b:x|z" mode="m">B</xsl:template>
      <xsl:template match="x" mode="m">X</xsl:template>
      <xsl:template match="y" mode="m" priority="-1">wrong priority</xsl:template>
    </xsl:stylesheet>"#;
    let sheet =
        Stylesheet::compile(&Document::parse_xml(&strings, xsl).unwrap())
            .unwrap();
    let out = sheet.transform(&src).unwrap();
    assert_eq!(out.content(out.root().unwrap()), "PAIBXW");
}

/// Transforms `<r><a>3</a><a>x</a><b/></r>` with the body of `/`.
fn run_version(version: &str, body: &str) -> Result<String, exege::Error> {
    let strings = pool();
    let xml = format!(
        r#"<xsl:stylesheet version="{version}" xmlns:xsl="http://www.w3.org/1999/XSL/Transform" xmlns:e="http://exslt.org/common" xmlns:x="urn:x" extension-element-prefixes="x" exclude-result-prefixes="e">
        <xsl:template match="/"><o>{body}</o></xsl:template>
        <xsl:template match="a"><xsl:param name="p"/><xsl:value-of select="$p"/><xsl:value-of select="."/>;</xsl:template>
        </xsl:stylesheet>"#
    );
    let src =
        Document::parse_xml(&strings, b"<r><a>3</a><a>x</a><b/></r>").unwrap();
    let sheet = Document::parse_xml(&strings, xml.as_bytes()).unwrap();
    let out = Stylesheet::compile(&sheet)?.transform(&src)?;
    Ok(out.content(out.root().unwrap()))
}

#[test]
fn version_1_uses_xpath_1_compatibility_mode() {
    for (expr, value) in [
        // Comparisons.
        ("0 != '0'", "false"),
        ("//a = 3", "true"),
        ("//b = false()", "false"),
        ("//none = false()", "true"),
        ("'10' > '9'", "true"),
        ("'x' = 1", "false"),
        // Arithmetic.
        ("//a + 1", "4"),
        ("-//b", "NaN"),
        ("//none * 2", "NaN"),
        ("'2' * '3'", "6"),
        ("1 div 0", "INF"),
        // Function arguments.
        ("concat(//a, '-')", "3-"),
        ("string-length(12345)", "5"),
        ("contains(//none, '')", "true"),
        ("substring('abcd', '2')", "bcd"),
        ("floor(//b)", "NaN"),
        ("string(//a)", "3"),
        // xsl:value-of takes the first item.
        ("//a", "3"),
    ] {
        let body = format!(r#"<xsl:value-of select="{expr}"/>"#);
        assert_eq!(run_version("1.0", &body).unwrap(), value, "{expr}");
    }
    for expr in ["0 != '0'", "'2' * '3'", "substring(//a, 1)"] {
        let body = format!(r#"<xsl:value-of select="{expr}"/>"#);
        let e = run_version("3.0", &body).unwrap_err();
        assert_eq!(e.code(), ErrorCode::Xpty0004, "{expr}");
    }
    let list = r#"<xsl:value-of select="//a"/>"#;
    assert_eq!(run_version("3.0", list).unwrap(), "3 x");
    // An element may set the version for itself.
    let body = r#"<p xsl:version="1.0"><xsl:value-of select="//a"/></p>"#;
    assert_eq!(run_version("3.0", body).unwrap(), "3");
}

#[test]
fn node_set_returns_the_tree_and_is_available() {
    let body = r#"<xsl:variable name="t"><a>1</a></xsl:variable><xsl:value-of select="function-available('e:node-set')"/>:<xsl:value-of select="e:node-set($t)/a"/>"#;
    assert_eq!(run_version("1.0", body).unwrap(), "true:1");
}

#[test]
fn sorts_and_parameters_come_in_any_order() {
    let body = r#"<xsl:apply-templates select="//a"><xsl:with-param name="p" select="'-'"/><xsl:sort select="." order="descending"/></xsl:apply-templates>"#;
    assert_eq!(run_version("3.0", body).unwrap(), "-x;-3;");
}

#[test]
fn extension_attributes_may_be_anything() {
    let body = r#"<x:write file="not an %% expression"><xsl:fallback>ok</xsl:fallback></x:write>"#;
    assert_eq!(run_version("3.0", body).unwrap(), "ok");
}

#[test]
fn compile_errors_say_where() {
    let e = run_version("3.0", r#"<xsl:value-of select="1 +"/>"#).unwrap_err();
    let text = e.to_string();
    assert!(text.contains("1 +") && text.contains("value-of"), "{text}");
}

#[test]
fn for_each_separator_uses_outer_focus_even_between_empty_results() {
    let body = r#"<xsl:for-each select="3, 1, 2" separator="{name(/*)}">
        <xsl:sort select="."/>
        <xsl:if test=". != 2"><xsl:value-of select="."/></xsl:if>
    </xsl:for-each>"#;
    assert_eq!(run_version("4.0", body).unwrap(), "1rr3");
}

#[test]
fn for_each_separator_is_a_text_node() {
    let body = r#"<xsl:variable name="v" as="item()*">
        <xsl:for-each select="1 to 3" separator="|">
            <xsl:sequence select="."/>
        </xsl:for-each>
    </xsl:variable>
    <xsl:value-of select="count($v[. instance of text()])"/>"#;
    assert_eq!(run_version("4.0", body).unwrap(), "2");
}

#[test]
fn apply_templates_separator_follows_sort_order() {
    let body = r#"<xsl:apply-templates select="r/a" separator="{name(/*)}">
        <xsl:sort select="." order="descending"/>
    </xsl:apply-templates>"#;
    assert_eq!(run_version("4.0", body).unwrap(), "x;r3;");
}

#[test]
fn serialize_xhtml_and_csv() {
    use exege::xdm::DocSet;
    let strings = pool();
    let docs = DocSet::new().with_strings(&strings);
    let serialize = |options: &str, body: &str| {
        let xml = format!(
            r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="4.0">
            <xsl:output {options}/>
            <xsl:template name="go">{body}</xsl:template></xsl:stylesheet>"#
        );
        let doc = Document::parse_xml(&strings, xml.as_bytes()).unwrap();
        let opts = TransformOptions::new()
            .with_initial_template(OwnedName::new("", "go"));
        Stylesheet::compile(&doc).unwrap().execute(&docs, None, &opts).unwrap()
            [0]
        .serialize(&docs)
        .unwrap()
    };
    let html = serialize(
        r#"method="xhtml" byte-order-mark="yes" omit-xml-declaration="yes""#,
        r#"<html><head/><body><a href="café">x</a><br/></body></html>"#,
    );
    assert_eq!(
        html,
        "\u{feff}<!DOCTYPE html><html><head><meta charset=\"UTF-8\" /></head><body><a href=\"caf%C3%A9\">x</a><br /></body></html>"
    );
    let csv = serialize(
        r#"method="csv" csv-separator=";""#,
        r#"<xsl:sequence select="['a','b;c']"/>"#,
    );
    assert_eq!(csv.trim_end(), "a;\"b;c\"");
}

#[test]
fn temporary_tree_inherits_variable_base_uri() {
    let body = r#"<xsl:variable name="v" xml:base="https://example.org/main/">
        <e xml:base="../sub/"/>
    </xsl:variable>
    <xsl:value-of select="base-uri($v), base-uri($v/e), empty(document-uri($v))"/>"#;
    assert_eq!(
        run_version("4.0", body).unwrap(),
        "https://example.org/main/ https://example.org/sub/ true"
    );
}

#[test]
fn value_of_atomizes_nested_arrays_before_joining() {
    let body = r#"<xsl:value-of select="[1, [2, (), 3]], 4" separator="|"/>"#;
    assert_eq!(run_version("4.0", body).unwrap(), "1|2|3|4");
}

#[test]
fn streamed_predicates_must_be_motionless() {
    let check = |select: &str| {
        let strings = pool();
        let xml = format!(
            r#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
          <xsl:template match="/">
            <xsl:source-document streamable="yes" href="data.xml">
              <out><xsl:value-of select="{select}"/></out>
            </xsl:source-document>
          </xsl:template>
        </xsl:stylesheet>"#
        );
        let doc = Document::parse_xml(&strings, xml.as_bytes()).unwrap();
        Stylesheet::compile(&doc).map(|_| ()).map_err(|e| e.code())
    };
    for expr in [
        "count(a/b[last()])",
        "sum(a[b])",
        "sum(a[. gt 0])",
        "count(a) + count(b)",
    ] {
        assert_eq!(check(expr), Err(ErrorCode::Xtse3430), "{expr}");
    }
    for expr in [
        "sum(a[@price gt 0])",
        "count(a[position() eq 2])",
        "sum(copy-of(.)/a[b])",
        "count((1 to 5)[last()])",
    ] {
        assert_eq!(check(expr), Ok(()), "{expr}");
    }
}

#[test]
fn swedish_sort_places_ring_and_diaeresis_after_z() {
    let body = r#"<xsl:for-each select="'ö','a','z','ä','a&#x30a;'">
       <xsl:sort select="." lang="sv-SE"/>
       <xsl:value-of select="."/>
    </xsl:for-each>"#;
    assert_eq!(run_version("4.0", body).unwrap(), "aza\u{30a}äö");
}

#[test]
fn merge_keys_must_be_comparable() {
    let body = r#"<xsl:merge>
      <xsl:merge-source select="1 to 3">
        <xsl:merge-key select="if (. = 1) then 1 else 'a'"/>
      </xsl:merge-source>
      <xsl:merge-action/>
    </xsl:merge>"#;
    assert_eq!(template(body), Err(ErrorCode::Xtte2230));
}

#[test]
fn serialization_preserves_adjacent_text_modes() {
    use exege::xdm::DocSet;
    let strings = pool();
    let docs = DocSet::new().with_strings(&strings);
    let xml = br#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="4.0">
      <xsl:output omit-xml-declaration="yes"/>
      <xsl:template name="go">
        <r><xsl:text>&lt;</xsl:text><xsl:value-of cdata="{true()}" select="']]&gt;'"/><xsl:text disable-output-escaping="yes">&lt;b/&gt;</xsl:text></r>
      </xsl:template>
    </xsl:stylesheet>"#;
    let doc = Document::parse_xml(&strings, xml).unwrap();
    let opts = TransformOptions::new()
        .with_initial_template(OwnedName::new("", "go"));
    let sheet = Stylesheet::compile(&doc).unwrap();
    for tree in [false, true] {
        let out = sheet.execute_as(&docs, None, &opts, Some(tree)).unwrap();
        assert_eq!(
            out[0].serialize(&docs).unwrap(),
            "<r>&lt;<![CDATA[]]]]><![CDATA[>]]><b/></r>"
        );
    }
}

#[test]
fn simple_content_joins_after_merging_text() {
    let body = r#"<xsl:value-of separator="|">
        <xsl:sequence select="1 to 2"/>
        <xsl:text>a</xsl:text><xsl:text>b</xsl:text>
        <xsl:sequence select="3"/>
    </xsl:value-of>"#;
    assert_eq!(run_version("4.0", body).unwrap(), "1|2|ab|3");
}

#[test]
fn comment_and_pi_repair_delimiters() {
    let body = r#"<xsl:comment select="'a---b-'"/>
        <xsl:processing-instruction name="p" select="'  a?&gt;b'"/>"#;
    assert_eq!(template(body).unwrap(), "<!--a- - -b- --><?p a? >b?>");
}

#[test]
fn fixed_namespaces_apply_to_names_and_expressions() {
    let strings = pool();
    let xml = br##"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"
        fixed-namespaces="#standard p=urn:first p=urn:fixed">
      <xsl:function name="p:f">
        <xsl:param name="p:a"/><xsl:param name="p:b"/>
        <xsl:sequence select="10 * $p:a + $p:b"/>
      </xsl:function>
      <xsl:template match="/">
        <out xmlns:p="urn:local" n="{p:f(p:b := 2, p:a := 4)}"/>
      </xsl:template>
    </xsl:stylesheet>"##;
    let doc = Document::parse_xml(&strings, xml).unwrap();
    let sheet = Stylesheet::compile(&doc).unwrap();
    let out = sheet.transform(&doc).unwrap();
    let root = out.root().unwrap();
    assert_eq!(out.attribute(root, "n").as_deref(), Some("42"));
    assert_eq!(out.search_ns(root, Some("p")), Some("urn:local"));
}

#[test]
fn select_has_local_namespace_bindings() {
    let body =
        r#"<xsl:select>declare namespace z = 'urn:x'; z:f()</xsl:select>"#;
    let style = format!(
        r#"<xsl:function name="Q{{urn:x}}f">
       <xsl:sequence select="42"/>
    </xsl:function><xsl:template match="/"><out>{body}</out></xsl:template>"#
    );
    assert_eq!(run_or_error(&style).unwrap(), "<out>42</out>");
}

#[test]
fn namespace_node_suppresses_on_empty() {
    let body = r#"<xsl:namespace name="n">urn:n</xsl:namespace>
        <xsl:on-empty select="42"/>"#;
    assert_eq!(run_version("4.0", body).unwrap(), "");
}

#[test]
fn attribute_sets_are_checked_even_when_unused() {
    let cycle = r#"<xsl:attribute-set name="a" use-attribute-sets="b"/>
        <xsl:attribute-set name="b" use-attribute-sets="a"/>"#;
    assert_eq!(run_or_error(cycle), Err(ErrorCode::Xtse0720));
    let mixed = r#"<xsl:attribute-set name="a" streamable="yes" use-attribute-sets="b"/>
        <xsl:attribute-set name="b"/>"#;
    assert_eq!(run_or_error(mixed), Err(ErrorCode::Xtse0730));
    let consuming = r#"<xsl:attribute-set name="a" streamable="yes">
        <xsl:attribute name="x" select="last()"/>
    </xsl:attribute-set>"#;
    assert_eq!(run_or_error(consuming), Err(ErrorCode::Xtse3430));
}

#[test]
fn streamed_element_requires_streamable_attribute_sets() {
    let body = r#"<xsl:template match="/">
        <xsl:source-document streamable="yes" href="data.xml">
            <e xsl:use-attribute-sets="a"/>
        </xsl:source-document>
    </xsl:template>
    <xsl:attribute-set name="a"/>"#;
    assert_eq!(run_or_error(body), Err(ErrorCode::Xtse3430));
}

#[test]
fn initial_mode_controls_applicable_accumulators() {
    let style = r#"<xsl:mode use-accumulators=""/>
      <xsl:accumulator name="count" initial-value="0">
        <xsl:accumulator-rule match="*" select="$value + 1"/>
      </xsl:accumulator>
      <xsl:template match="/"><out>
        <xsl:value-of select="accumulator-after('count')"/>
      </out></xsl:template>"#;
    assert_eq!(run_or_error(style), Err(ErrorCode::Xtde3362));
    let all =
        style.replace("use-accumulators=\"\"", "use-accumulators=\"#all\"");
    assert_eq!(run_or_error(&all).unwrap(), "<out>4</out>");
}

#[test]
fn typed_mode_rejects_untyped_elements() {
    let style = r#"<xsl:mode typed="yes" on-no-match="shallow-copy"/>"#;
    assert_eq!(run_or_error(style), Err(ErrorCode::Xtte3100));
}

#[test]
fn accumulator_initial_focus_and_copy() {
    let style = r##"<xsl:mode use-accumulators="#all"/>
      <xsl:accumulator name="n" initial-value="count(/*/*)">
        <xsl:accumulator-rule match="*" select="$value + 1"/>
      </xsl:accumulator>
      <xsl:template match="/">
        <xsl:variable name="v" as="element()">
          <xsl:copy-of select="a/b[2]" copy-accumulators="yes"/>
        </xsl:variable>
        <out><xsl:value-of select="$v ! accumulator-before('n')"/></out>
      </xsl:template>"##;
    assert_eq!(run_or_error(style).unwrap(), "<out>6</out>");
}

#[test]
fn stylesheets_call_xpath_40_functions() {
    let style = r#"<xsl:template match="/"><out>
        <xsl:value-of select="char('amp'), foot((1, 2)), op('+')(1, 2),
          identity#1(4), function-available('parse-csv')"/>
      </out></xsl:template>"#;
    assert_eq!(run_or_error(style).unwrap(), "<out>&amp; 2 3 4 true</out>");
    // The arity still has to be right.
    let style = r#"<xsl:template match="/">
        <xsl:value-of select="char('amp', 1, 2)"/>
      </xsl:template>"#;
    assert_eq!(run_or_error(style), Err(ErrorCode::Xpst0017));
}

/// A schema and an inline schema include others beside the stylesheet.
#[test]
#[cfg(feature = "xml")]
fn schemas_include_others_by_uri() {
    let strings = pool();
    let xs = "xmlns:xs='http://www.w3.org/2001/XMLSchema'";
    let part = format!(
        "<xs:schema {xs}><xs:simpleType name='t'>\
         <xs:restriction base='xs:integer'/></xs:simpleType></xs:schema>"
    );
    let main = format!(
        "<xs:schema {xs}><xs:include schemaLocation='t.xsd'/></xs:schema>"
    );
    for import in [
        "<xsl:import-schema schema-location='xsd/main.xsd'/>".to_string(),
        format!(
            "<xsl:import-schema>{}</xsl:import-schema>",
            main.replace("t.xsd", "xsd/t.xsd")
        ),
    ] {
        let sheet = format!(
            "<xsl:stylesheet version='3.0' {xs} \
             xmlns:xsl='http://www.w3.org/1999/XSL/Transform'>{import}\
             <xsl:template match='/'><o><xsl:value-of \
             select=\"'7' castable as t, 'x' castable as t\"/></o>\
             </xsl:template></xsl:stylesheet>"
        );
        let sheet = Document::parse_xml(&strings, sheet.as_bytes()).unwrap();
        let opts = CompileOptions::new()
            .with_base_uri("file:///a/s.xsl")
            .with_schema("file:///a/xsd/main.xsd", main.as_bytes())
            .with_schema("file:///a/xsd/t.xsd", part.as_bytes());
        let sheet = Stylesheet::compile_with(&sheet, &opts).unwrap();
        let input = Document::parse_xml(&strings, b"<in/>").unwrap();
        let out = sheet.transform(&input).unwrap();
        let text = out.content(out.root().unwrap());
        assert_eq!(text, "true false");
    }
}

/// XSLT 4.0 §25: documents that an instruction reads are validated
/// when it asks for that, and only then.
#[cfg(feature = "xml")]
#[test]
fn source_documents_are_validated_on_request() {
    let run = |attrs: &str, data: &str, root: &str| {
        let strings = pool();
        let sheet = format!(
            "<xsl:stylesheet version='4.0' {root} \
             xmlns:xs='http://www.w3.org/2001/XMLSchema' \
             xmlns:xsl='http://www.w3.org/1999/XSL/Transform'>\
             <xsl:import-schema><xs:schema>\
             <xs:complexType name='t'><xs:sequence>\
             <xs:element name='d' type='xs:date' maxOccurs='9'/>\
             </xs:sequence></xs:complexType>\
             <xs:element name='r' type='t'/></xs:schema>\
             </xsl:import-schema>\
             <xsl:template match='/'><o>\
             <xsl:source-document href='d.xml' {attrs}><xsl:value-of \
             select='data(r/d) ! (. instance of xs:date)'/>\
             </xsl:source-document>\
             <xsl:merge><xsl:merge-source for-each-source=\"'d.xml'\" \
             select='r/d' {attrs}><xsl:merge-key select='1'/>\
             </xsl:merge-source><xsl:merge-action><xsl:value-of \
             select='data(current-merge-group()) ! (. instance of xs:date)'\
             /></xsl:merge-action></xsl:merge></o></xsl:template>\
             </xsl:stylesheet>"
        );
        let sheet = Document::parse_xml(&strings, sheet.as_bytes()).unwrap();
        let opts = CompileOptions::new().with_base_uri("file:///a/s.xsl");
        let sheet = Stylesheet::compile_with(&sheet, &opts)?;
        let input = Document::parse_xml(&strings, b"<in/>").unwrap();
        let data = Document::parse_xml(&strings, data.as_bytes()).unwrap();
        let mut docs = exege::xslt::MemoryDocResolver::new();
        docs.add("d.xml", &data);
        let out = sheet.transform_with_docs(
            &input,
            &TransformOptions::new(),
            &docs,
        )?;
        let out = out.primary;
        Ok::<_, exege::Error>(out.content(out.root().unwrap()))
    };
    let good = "<r><d>2026-01-02</d></r>";
    let bad = "<r><d>x</d></r>";
    let code = |attrs, data| run(attrs, data, "").unwrap_err().code();
    assert_eq!(run("validation='strict'", good, "").unwrap(), "truetrue");
    assert_eq!(run("type='t'", good, "").unwrap(), "truetrue");
    // Nothing asks, and `default-validation` has no effect.
    assert_eq!(run("", bad, "").unwrap(), "falsefalse");
    let keep = "default-validation='preserve'";
    assert_eq!(run("", bad, keep).unwrap(), "falsefalse");
    // `input-type-annotations` has no effect on such a document.
    let strip = "input-type-annotations='strip'";
    assert_eq!(run("validation='strict'", good, strip).unwrap(), "truetrue");
    assert_eq!(code("validation='strict'", bad), ErrorCode::Xtte1510);
    assert_eq!(code("type='t'", bad), ErrorCode::Xtte1540);
    assert_eq!(code("validation='lax' type='t'", good), ErrorCode::Xtse1505);
}

#[test]
fn nesting_has_a_limit() {
    // Debug builds use a lot of stack for each level.
    let test = || {
        let strings = pool();
        let deep = format!("{}1{}", "(".repeat(150), ")".repeat(150));
        for used in [
            format!("<xsl:sequence select='{deep}'/>"),
            format!("<a b='{{{deep}}}'/>"),
            format!("<a xsl:use-when='{deep}'/>"),
            format!("<a xsl:expand-text='yes'>{{{deep}}}</a>"),
            format!(
                "<xsl:for-each-group select='.' \
                 group-starting-with='a[{deep}]'/>"
            ),
        ] {
            let xsl = format!(
                "<xsl:stylesheet version='4.0' \
                 xmlns:xsl='http://www.w3.org/1999/XSL/Transform'>\
                 <xsl:template match='/'>{used}</xsl:template>\
                 </xsl:stylesheet>"
            );
            let xsl = Document::parse_xml(&strings, xsl.as_bytes()).unwrap();
            let e = Stylesheet::compile(&xsl).unwrap_err();
            assert_eq!(e.code(), ErrorCode::LimitExceeded, "{used}");
            let opts = CompileOptions::new().with_max_nesting(200);
            let sheet = Stylesheet::compile_with(&xsl, &opts);
            assert!(sheet.is_ok(), "{used}: {:?}", sheet.err());
        }
    };
    let thread = std::thread::Builder::new().stack_size(256 << 20);
    thread.spawn(test).unwrap().join().unwrap();
}

/// Runs a stylesheet of `body` on `input`, and returns the text of the
/// result.
#[cfg(feature = "xml")]
fn run_body(version: &str, body: &str, input: &str) -> exege::Result<String> {
    let strings = pool();
    let sheet = format!(
        "<xsl:stylesheet version='{version}' \
         xmlns:xs='http://www.w3.org/2001/XMLSchema' \
         xmlns:xsl='http://www.w3.org/1999/XSL/Transform'>{body}\
         </xsl:stylesheet>"
    );
    let sheet = Document::parse_xml(&strings, sheet.as_bytes()).unwrap();
    let input = Document::parse_xml(&strings, input.as_bytes()).unwrap();
    let out = Stylesheet::compile(&sheet)?.transform(&input)?;
    Ok(out.content(out.root().unwrap()))
}

/// XSLT 4.0 §25.4: copies keep their types as `validation` says, and an
/// error has the code of what was asked for.
#[cfg(feature = "xml")]
#[test]
fn copies_keep_types_and_validation_has_its_codes() {
    let run = |rest: &str| {
        let schema = "<xsl:import-schema><xs:schema>\
             <xs:element name='n' type='xs:integer'/>\
             <xs:attribute name='a' type='xs:integer'/>\
             </xs:schema></xsl:import-schema>";
        let body = format!(
            "{schema}<xsl:template match='/'><o>\
             <xsl:variable name='v' as='element()'>\
             <n xsl:validation='strict'>1</n></xsl:variable>\
             {rest}</o></xsl:template>"
        );
        run_body("4.0", &body, "<in/>")
    };
    let typed = "<xsl:value-of select='data($c) instance of xs:integer'/>";
    for (how, expected) in [
        ("validation='preserve'", "true"),
        ("validation='strict'", "true"),
        ("validation='strip'", "false"),
        ("", "false"),
    ] {
        let copy = format!(
            "<xsl:variable name='c' as='element()'>\
             <xsl:copy-of select='$v' {how}/></xsl:variable>{typed}"
        );
        assert_eq!(run(&copy).unwrap(), expected, "{how}");
    }
    let code = |rest: &str| run(rest).unwrap_err().code();
    for (made, expected) in [
        ("<n xsl:validation='strict'>x</n>", ErrorCode::Xtte1510),
        ("<n xsl:validation='lax'>x</n>", ErrorCode::Xtte1515),
        ("<n xsl:type='xs:integer'>x</n>", ErrorCode::Xtte1540),
        ("<m xsl:validation='strict'/>", ErrorCode::Xtte1512),
        ("<n xsl:type='xs:untypedAtomic'><b/></n>", ErrorCode::Xtte1540),
        (
            "<xsl:attribute name='a' validation='strict'>x</xsl:attribute>",
            ErrorCode::Xtte1510,
        ),
        (
            "<xsl:attribute name='b' validation='strict'>x</xsl:attribute>",
            ErrorCode::Xtte1512,
        ),
        (
            "<xsl:attribute name='b' type='xs:QName'>x</xsl:attribute>",
            ErrorCode::Xtte1545,
        ),
        (
            "<xsl:variable name='d'><xsl:document validation='strict'>\
             <n>1</n><n>2</n></xsl:document></xsl:variable>\
             <xsl:copy-of select='$d'/>",
            ErrorCode::Xtte1550,
        ),
    ] {
        assert_eq!(code(made), expected, "{made}");
    }
}

/// XSLT 4.0 §6.3: what a pattern matches in a tree without a document,
/// and that one which fails does not match.
#[cfg(feature = "xml")]
#[test]
fn patterns_match_nodes_without_a_parent() {
    let run = |pattern: &str, select: &str| {
        let body = format!(
            "<xsl:variable name='t' as='element()'><x><a/></x>\
             </xsl:variable>\
             <xsl:template match='/'><o>\
             <xsl:apply-templates select='{select}' mode='m'/></o>\
             </xsl:template>\
             <xsl:template match='{pattern}' mode='m'>1</xsl:template>\
             <xsl:template match='.' mode='m' priority='-9'>0\
             </xsl:template>"
        );
        run_body("4.0", &body, "<in/>").unwrap()
    };
    for (pattern, select, expected) in [
        ("x", "$t", "1"),
        ("//x", "$t", "0"),
        ("//a", "$t/a", "0"),
        ("x/(a|b)", "$t/a", "1"),
        ("* except a", "$t/a", "0"),
        ("* except b", "$t/a", "1"),
        ("* except b", "$t", "1"),
        ("descendant::a except child::a", "$t/a", "0"),
        (".[. eq 3]", "3", "1"),
        (".[. eq 3]", "\"x\"", "0"),
    ] {
        assert_eq!(run(pattern, select), expected, "{pattern} {select}");
    }
}

/// XSLT 4.0 §21.4: the members of an array.
#[cfg(feature = "xml")]
#[test]
fn array_members_are_the_values_of_jnodes() {
    let run = |array: &str| {
        let body = format!(
            "<xsl:template match='/'><xsl:variable name='a' as='array(*)'>\
             {array}</xsl:variable><o><xsl:value-of \
             select='array:for-each($a, count#1)?*' \
             xmlns:array='http://www.w3.org/2005/xpath-functions/array'/>\
             </o></xsl:template>"
        );
        run_body("4.0", &body, "<in/>")
    };
    let member = "<xsl:array-member select='1 to .'/>";
    for (array, expected) in [
        ("<xsl:array select='1 to 3'/>".to_string(), "1 1 1"),
        ("<xsl:array for-each='1 to 3' select='1 to .'/>".into(), "1 2 3"),
        (format!("<xsl:array for-each='1 to 2'>{member}</xsl:array>"), "1 2"),
        (
            format!(
                "<xsl:array><xsl:for-each select='2, 3'>{member}\
                 </xsl:for-each></xsl:array>"
            ),
            "2 3",
        ),
    ] {
        assert_eq!(run(&array).unwrap(), expected, "{array}");
    }
    let twice =
        format!("<xsl:array for-each='1'>{member}{member}</xsl:array>");
    assert_eq!(run(&twice).unwrap_err().code(), ErrorCode::Xtde4060);
    let mixed = format!(
        "<xsl:array for-each='1'>{member}<xsl:sequence select='1'/>\
         </xsl:array>"
    );
    assert_eq!(run(&mixed).unwrap_err().code(), ErrorCode::Xtte4060);
}

/// XSLT 4.0 §3.10: what a later version may add.
#[cfg(feature = "xml")]
#[test]
fn a_later_version_may_have_other_elements() {
    let body = "<xsl:new/><xsl:template match='/'><o><xsl:future>no\
                <xsl:fallback>a</xsl:fallback><xsl:fallback>b</xsl:fallback>\
                </xsl:future></o></xsl:template>";
    assert_eq!(run_body("9.0", body, "<in/>").unwrap(), "ab");
    let code = |v, body| run_body(v, body, "<in/>").unwrap_err().code();
    assert_eq!(code("4.0", body), ErrorCode::Xtse0010);
    let none = "<xsl:template match='/'><xsl:future/></xsl:template>";
    assert_eq!(code("9.0", none), ErrorCode::Xtse0010);
}

/// XSLT 4.0 §20.3: unparsed entities of the internal subset.
#[cfg(feature = "xml")]
#[test]
fn unparsed_entities_have_identifiers() {
    let input = "<!DOCTYPE in [<!NOTATION g SYSTEM 'g'>\
                 <!ENTITY p SYSTEM 'http://x.org/p.gif' NDATA g>\
                 <!ENTITY p SYSTEM 'http://x.org/late.gif' NDATA g>\
                 <!ENTITY q PUBLIC '-//Q  R//EN' 'http://x.org/q' NDATA g>\
                 <!ENTITY r 'text'>]><in/>";
    let body = "<xsl:template match='in'><o><xsl:value-of separator='|' \
                select=\"('p', 'q', 'r', 's') ! unparsed-entity-uri(., $n), \
                unparsed-entity-public-id('q')\"/></o></xsl:template>";
    let body = body.replace("$n", "$in");
    let body = format!("<xsl:variable name='in' select='/'/>{body}");
    assert_eq!(
        run_body("4.0", &body, input).unwrap(),
        "http://x.org/p.gif|http://x.org/q|||-//Q R//EN"
    );
}

/// XSLT 4.0 §6.9 and §6.10: which parameters a rule passes on.
#[cfg(feature = "xml")]
#[test]
fn rules_pass_parameters_on() {
    let run = |version: &str| {
        let body = "<xsl:template match='/'><o><xsl:apply-templates>\
             <xsl:with-param name='p' select='1'/>\
             <xsl:with-param name='q' select='2'/>\
             </xsl:apply-templates></o></xsl:template>\
             <xsl:template match='b' priority='2'><xsl:next-match>\
             <xsl:with-param name='q' select='3'/></xsl:next-match>\
             </xsl:template>\
             <xsl:template match='b'><xsl:param name='p' select='0'/>\
             <xsl:param name='q' select='0'/>\
             <xsl:value-of select='$p, $q'/></xsl:template>\
             <xsl:template match='c'><xsl:param name='p' select='0'/>\
             <xsl:value-of select='$p'/></xsl:template>";
        run_body(version, body, "<a><b/><c/></a>").unwrap()
    };
    assert_eq!(run("3.0"), "0 31");
    assert_eq!(run("4.0"), "1 31");
}

/// `xsl:map/@duplicates` names a rule or gives a function.
#[cfg(feature = "xml")]
#[test]
fn map_duplicates_by_name_or_function() {
    let run = |duplicates: &str| {
        let body = format!(
            "<xsl:template match='/'><xsl:variable name='m'>\
             <xsl:map {duplicates}><xsl:map-entry key='1' select='5'/>\
             <xsl:map-entry key='1' select='6'/></xsl:map></xsl:variable>\
             <o><xsl:value-of select='$m?1'/></o></xsl:template>"
        );
        run_body(
            "4.0",
            &body.replace("name='m'", "name='m' as='map(*)'"),
            "<a/>",
        )
    };
    for (rule, expected) in [
        ("\"'use-first'\"", "5"),
        ("\"'use-last'\"", "6"),
        ("\"'combine'\"", "5 6"),
        ("'op(\"+\")'", "11"),
    ] {
        let rule = format!("duplicates={rule}");
        assert_eq!(run(&rule).unwrap(), expected, "{rule}");
    }
    let code = |d| run(d).unwrap_err().code();
    assert_eq!(code(""), ErrorCode::Xtde3365);
    assert_eq!(code("duplicates=\"'reject'\""), ErrorCode::Xtde3365);
    assert_eq!(code("duplicates=\"'other'\""), ErrorCode::Xpty0004);
}

/// Names of types and character maps are resolved as names, whatever
/// their prefix.
#[cfg(feature = "xml")]
#[test]
fn names_do_not_depend_on_prefixes() {
    let body = "<xsl:template match='/' use-when=\"'a' instance of string\" \
                xpath-default-namespace='http://www.w3.org/2001/XMLSchema'>\
                <o>yes</o></xsl:template>\
                <xsl:character-map xmlns:a='urn:m' name='a:m'/>\
                <xsl:character-map xmlns:b='urn:m' name='n' \
                use-character-maps='b:m'/>\
                <xsl:output use-character-maps='n'/>";
    assert_eq!(run_body("4.0", body, "<a/>").unwrap(), "yes");
}

/// XSLT 4.0 §11.2.2: the default namespace of a computed element.
#[cfg(feature = "xml")]
#[test]
fn computed_elements_use_the_default_namespace() {
    let body = "<xsl:template match='/'><o xmlns='urn:d'>\
                <xsl:element name='e'><xsl:attribute name='a'/>\
                </xsl:element><xsl:variable name='v'>\
                <xsl:element name='e'><xsl:attribute name='a'/>\
                </xsl:element></xsl:variable>\
                <xsl:value-of select=\"$v/*!namespace-uri(), '|', \
                $v/*/@*!namespace-uri()\"/></o></xsl:template>";
    assert_eq!(run_body("3.0", body, "<a/>").unwrap(), "urn:d | ");
}

/// Comments do not split a text value template.
#[cfg(feature = "xml")]
#[test]
fn comments_do_not_split_text_value_templates() {
    let body = "<xsl:template match='/' expand-text='yes'>\
                <o>({1 <!-- plus -->+ <?and?>2})</o></xsl:template>";
    assert_eq!(run_body("3.0", body, "<a/>").unwrap(), "(3)");
}

/// XSLT 4.0 §3.7: a stylesheet that is one element.
#[cfg(feature = "xml")]
#[test]
fn simplified_stylesheets() {
    const XSL: &str = "xmlns:xsl='http://www.w3.org/1999/XSL/Transform'";
    let strings = pool();
    let src = Document::parse_xml(&strings, b"<a>7</a>").unwrap();
    let run = |sheet: &str| {
        let sheet = Document::parse_xml(&strings, sheet.as_bytes()).unwrap();
        let sheet = Stylesheet::compile(&sheet)?;
        sheet.transform(&src).map(|out| out.to_xml().unwrap())
    };
    assert_eq!(run("<o>{a + 1}</o>").unwrap(), "<o>8</o>");
    let old = format!("<o xsl:version='3.0' {XSL}>{{a}}</o>");
    assert!(run(&old).unwrap().contains("{a}"));
    let instruction =
        format!("<xsl:element name='o' {XSL}>{{a}}</xsl:element>");
    assert_eq!(run(&instruction).unwrap(), "<o>7</o>");
    let declaration = format!("<xsl:key name='o' {XSL}/>");
    assert_eq!(run(&declaration).unwrap_err().code(), ErrorCode::Xtse0150);
}

/// XSLT 4.0 §6.9.3: the shallow copy of a JTree, with one rule each to
/// drop and to change an entry.
#[cfg(feature = "xml")]
#[test]
fn json_is_copied_through_template_rules() {
    let body = "<xsl:mode on-no-match='shallow-copy'/>\
                <xsl:template match='/'><xsl:variable name='v' as='item()'>\
                <xsl:apply-templates select=\"jtree(parse-json(.))\"/>\
                </xsl:variable><o><xsl:value-of select=\"serialize(\
                jvalue($v), {'method': 'json'})\"/></o></xsl:template>\
                <xsl:template match=\"jnode('note', .*)\"/>\
                <xsl:template match=\"jnode('b', .)\">\
                <xsl:map-entry key=\"'c'\" select='jvalue(.) + 1'/>\
                </xsl:template>";
    let json = r#"<a>[{"a":[1,{"note":0}],"b":2,"note":3},[]]</a>"#;
    assert_eq!(
        run_body("4.0", body, json).unwrap(),
        r#"[{"a":[1,{}],"c":3},[]]"#
    );
}

/// XSLT 4.0 §11.9.1.2: what `xsl:copy` keeps and what it replaces.
#[cfg(feature = "xml")]
#[test]
fn copies_of_jnodes() {
    let run = |select: &str| {
        let body = format!(
            "<xsl:template match='/'><xsl:variable name='v' as='item()'>\
             <xsl:copy select=\"{select}\"><xsl:sequence \
             select='? * ! (. + 1)'/></xsl:copy></xsl:variable>\
             <o><xsl:value-of select=\"serialize(array {{jvalue($v)}}, \
             {{'method': 'json'}})\"/></o></xsl:template>"
        );
        run_body("4.0", &body, "<a/>").unwrap()
    };
    assert_eq!(run("jtree([1, 2])"), "[[2,3]]");
    assert_eq!(run("jtree(([1], 7, [2]))"), "[[1],7,[2]]");
    assert_eq!(run("jtree('x')"), r#"["x"]"#);
}
