// benches/xpath.rs
//
// XPath evaluation throughput
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.

//! cargo bench --bench xpath [-- filter ...]
//!
//! Parse the XML and XPath once. Each case reports the median of ten
//! samples after warm-up and the spread from fastest to slowest.

use std::fmt::Write;
use std::hint::black_box;
use std::time::{Duration, Instant};

use exege::xpath::{DynamicContext, parse};
use exi::OwnedName;
use exi::dom::Document;
use exi::strings::{GlobalConfig, GlobalStrings};

fn sample(mut run: impl FnMut()) -> f64 {
    let start = Instant::now();
    let mut count = 0;
    loop {
        run();
        count += 1;
        let elapsed = start.elapsed();
        if elapsed >= Duration::from_millis(100) {
            return elapsed.as_secs_f64() * 1e6 / count as f64;
        }
    }
}

fn main() {
    let filters: Vec<_> =
        std::env::args().skip(1).filter(|s| s != "--bench").collect();
    let mut csv =
        String::from("case,rows,median_us,queries_per_sec,spread_pct\n");
    println!(
        "{:20} {:>6} {:>12} {:>12} {:>8}",
        "case", "rows", "median us", "queries/s", "spread"
    );
    for rows in [32, 2048] {
        let strings = GlobalStrings::new(GlobalConfig::new()).unwrap();
        let mut xml = String::from("<feed>");
        for i in 0..rows {
            write!(
                xml,
                r#"<row a="a" b="b" c="c" id="{i}"><value>{i}</value></row>"#
            )
            .unwrap();
        }
        xml.push_str("</feed>");
        let doc = Document::parse_xml(&strings, xml.as_bytes()).unwrap();
        let mut ctx = DynamicContext::from_doc(&doc);
        for (name, expr) in [
            ("first", "/feed/row[1]"),
            ("last", "/feed/row[last()]"),
            ("all", "/feed/row"),
            ("even", "/feed/row[position() mod 2 = 0]"),
        ] {
            let seq = parse(expr).unwrap().evaluate(&ctx).unwrap();
            ctx.bind_var(OwnedName::new("", name), seq);
        }
        let selected = |name: &str| {
            let label = format!("{name} {rows}");
            filters.iter().all(|f| label.contains(f))
        };
        for (name, expr, expected) in [
            ("descendant", "descendant::value", rows),
            ("first-value", "descendant::value[1]", 1),
            ("tenth-row", "/feed/row[10]", 1),
            ("all-text", "descendant::text()", rows),
            ("cousins", "$all/value", rows),
            ("missing", "descendant::missing", 0),
            ("path", "//value", rows),
            ("attributes", "$all/@id", rows),
            ("following", "$first/following-sibling::row[1]", 1),
            ("preceding", "$last/preceding-sibling::*[1]", 1),
            ("union", "$all | $even", rows),
            ("intersect", "$all intersect $even", rows / 2),
            ("except", "$all except $even", rows / 2),
            ("ordered", "/feed/row", rows),
        ] {
            if !selected(name) {
                continue;
            }
            let parsed = parse(expr).unwrap();
            let run = || {
                black_box(parsed.evaluate(black_box(&ctx)).unwrap());
            };
            assert_eq!(
                parsed.evaluate(&ctx).unwrap().len(),
                expected,
                "{expr}"
            );
            measure(&mut csv, name, rows, run);
        }
        #[cfg(feature = "xslt")]
        if selected("xslt-key") {
            use exege::xslt::Stylesheet;
            let style = br#"<xsl:stylesheet version="4.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
              <xsl:key name="ids" match="row" use="@id"/>
              <xsl:template match="/"><out><xsl:value-of
                select="sum(/feed/row ! count(key('ids', @id)))"/>
              </out></xsl:template>
            </xsl:stylesheet>"#;
            let sheet = Stylesheet::compile(
                &Document::parse_xml(&strings, style).unwrap(),
            )
            .unwrap();
            let out = sheet.transform(&doc).unwrap();
            assert_eq!(out.content(out.root().unwrap()), rows.to_string());
            measure(&mut csv, "xslt-key", rows, || {
                black_box(sheet.transform(black_box(&doc)).unwrap());
            });
        }
    }
    assert!(csv.lines().count() > 1, "no matching cases");
    std::fs::create_dir_all("target/bench").unwrap();
    std::fs::write("target/bench/xpath.csv", csv).unwrap();
}

fn measure(csv: &mut String, name: &str, rows: usize, run: impl Fn()) {
    sample(&run);
    let mut times = [0.; 10];
    for time in &mut times {
        *time = sample(&run);
    }
    times.sort_by(f64::total_cmp);
    let us = (times[4] + times[5]) / 2.;
    let rate = 1e6 / us;
    let spread = (times[9] / times[0] - 1.) * 100.;
    println!("{name:20} {rows:6} {us:12.3} {rate:12.1} {spread:7.1}%");
    writeln!(csv, "{name},{rows},{us:.6},{rate:.3},{spread:.2}").unwrap();
}
