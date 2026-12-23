//! CSV text: rows written with every field quoted read back the same,
//! and `csv-to-xml` has the same fields.
#![no_main]

mod support;

use exege::xdm::{Atomic, Item, Sequence};
use libfuzzer_sys::fuzz_target;

const OPTIONS: &str = "{ 'separator': $separator, 'quote-character': $quote, \
    'comment-marker': $comment, 'trim-whitespace': $trim, \
    'trim-rows': $rows, 'header': $header }";

/// The table as CSV text, with every field quoted.
fn written(
    csv: &Sequence,
    separator: &str,
    quote: &str,
    header: bool,
) -> String {
    let csv = csv.first().and_then(Item::as_map).unwrap();
    let get = |name| csv.get(&Atomic::string(name)).unwrap();
    let twice = quote.repeat(2);
    let field = |item: &Item| {
        let text = item.as_atomic().unwrap().to_xpath_string();
        format!("{quote}{}{quote}", text.replace(quote, &twice))
    };
    let line = |fields: Vec<String>| fields.join(separator) + "\n";
    let mut out = String::new();
    if header {
        out += &line(get("columns").iter().map(field).collect());
    }
    for row in get("rows").iter() {
        let row = row.as_array().unwrap().members().iter();
        out += &line(row.map(|f| field(f.first().unwrap())).collect());
    }
    out
}

fuzz_target!(|data: &[u8]| {
    let Some((flags, text)) = support::input(data) else { return };
    let strings = support::pool();
    let mut x = support::Eval::new(&strings, Vec::new());
    x.text("text", text);
    let separator = [",", ";", "\t", "é"][usize::from(flags & 3)];
    let quote = if flags & 4 == 0 { "\"" } else { "'" };
    x.text("separator", separator);
    x.text("quote", quote);
    x.flag("trim", flags & 8 != 0);
    x.flag("rows", flags & 16 != 0);
    x.flag("header", flags & 32 != 0);
    match flags & 64 {
        0 => x.bind("comment", Sequence::empty()),
        _ => x.text("comment", "#"),
    }
    let Ok(csv) = x.run(&format!("parse-csv($text, {OPTIONS})")) else {
        return;
    };
    let written = written(&csv, separator, quote, flags & 32 != 0);
    x.bind("csv", csv);
    x.text("written", &written);
    let again = x.run(&format!("parse-csv($written, {OPTIONS})")).unwrap();
    x.bind("again", again);
    x.check("deep-equal($csv?rows, $again?rows)");
    x.check("deep-equal($csv?columns, $again?columns)");
    // The names lead to the first column that has each.
    x.check(
        "every $n in map:keys($csv?column-index) satisfies \
         index-of($csv?columns, $n)[1] = $csv?column-index($n)",
    );
    // XML has no place for most control characters.
    let control = |c: char| c < ' ' || matches!(c, '\u{fffe}' | '\u{ffff}');
    let xml = x.run(&format!("csv-to-xml($text, {OPTIONS})")).unwrap();
    if !text.contains(control) {
        x.bind("xml", xml);
        x.check(
            "deep-equal($csv?rows ! string-join(?*, '|'), \
             $xml//*:row ! string-join(*:field, '|'))",
        );
    }
});
