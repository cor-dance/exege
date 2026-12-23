//! CSV text: rows written with every field quoted read back the same,
//! and `csv-to-xml` has the same fields.
#![no_main]

mod support;

use libfuzzer_sys::fuzz_target;

const OPTIONS: &str = "{ 'separator': $separator, 'quote-character': $quote, \
    'comment-marker': $comment, 'trim-whitespace': $trim, \
    'trim-rows': $rows, 'header': $header }";

fuzz_target!(|data: &[u8]| {
    let Some((flags, text)) = support::input(data) else { return };
    let strings = support::pool();
    let mut x = support::Eval::new(&strings, Vec::new());
    x.text("text", text);
    x.text("separator", [",", ";", "\t", "é"][usize::from(flags & 3)]);
    x.text("quote", if flags & 4 == 0 { "\"" } else { "'" });
    x.flag("trim", flags & 8 != 0);
    x.flag("rows", flags & 16 != 0);
    x.flag("header", flags & 32 != 0);
    match flags & 64 {
        0 => x.bind("comment", exege::xdm::Sequence::empty()),
        _ => x.text("comment", "#"),
    }
    let Ok(csv) = x.run(&format!("parse-csv($text, {OPTIONS})")) else {
        return;
    };
    x.bind("csv", csv);
    x.text("nl", "\n");
    let written = x
        .run(
            "string-join(
                ([$csv?columns][$header], $csv?rows) ! (string-join(
                    ?* ! ($quote || replace(., $quote, $quote || $quote)
                        || $quote), $separator) || $nl))",
        )
        .unwrap();
    x.bind("written", written);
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
