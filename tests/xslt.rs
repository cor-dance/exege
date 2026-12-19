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

    let bad_root = Document::parse_xml(&strings, br#"<foo/>"#).unwrap();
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
        Stylesheet::compile(&missing_tmpl)
            .unwrap()
            .transform(&src)
            .err()
            .unwrap()
            .code(),
        ErrorCode::Xtde0040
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
      <xsl:template match="/doc">
        <out>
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
        "<out><by-cur>BetaAlpha</by-cur><by-key>BetaAlpha</by-key></out>"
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
        br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:function name="bare"><xsl:sequence select="1"/></xsl:function></xsl:stylesheet>"#,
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

    // xsl:import after another declaration -> XTSE0200.
    let late_imp = Document::parse_xml(
        &strings,
        br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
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

    // Diamond import deduplicates `common.xsl`.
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
    assert_eq!(sheet.template_count(), 3);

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
