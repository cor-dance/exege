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
use exege::xslt::{Stylesheet, TransformOptions};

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
