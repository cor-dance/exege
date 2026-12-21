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
        for (name, expr, expected) in [
            ("descendant", "descendant::value", rows),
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
            let label = format!("{name} {rows}");
            if !filters.iter().all(|f| label.contains(f)) {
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
            sample(run);
            let mut times = [0.; 10];
            for time in &mut times {
                *time = sample(run);
            }
            times.sort_by(f64::total_cmp);
            let us = (times[4] + times[5]) / 2.;
            let rate = 1e6 / us;
            let spread = (times[9] / times[0] - 1.) * 100.;
            println!("{name:20} {rows:6} {us:12.3} {rate:12.1} {spread:7.1}%");
            writeln!(csv, "{name},{rows},{us:.6},{rate:.3},{spread:.2}")
                .unwrap();
        }
    }
    assert!(csv.lines().count() > 1, "no matching cases");
    std::fs::create_dir_all("target/bench").unwrap();
    std::fs::write("target/bench/xpath.csv", csv).unwrap();
}
