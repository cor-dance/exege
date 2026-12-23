//! Invisible XML: a grammar, NUL, and an input for it. The grammar as
//! text, and as the XML that the grammar of grammars makes of it, are
//! the same grammar.
#![no_main]

mod support;

use exege::ErrorCode;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    let (grammar, input) = text.split_once('\0').unwrap_or((text, ""));
    // An ambiguous grammar takes time in the cube of the input.
    if grammar.len() > 600 || input.len() > 60 {
        return;
    }
    // XML has no place for these, so the grammar has no XML form.
    if grammar.contains(|c: char| {
        c < ' ' && !c.is_ascii_whitespace()
            || matches!(c, '\x0c' | '\u{fffe}' | '\u{ffff}')
    }) {
        return;
    }
    let strings = support::pool();
    let mut x = support::Eval::new(&strings, Vec::new());
    x.text("grammar", grammar);
    x.text("input", input);
    let parser = x.run("invisible-xml($grammar)");
    let limited = |e: &exege::Error| e.code() == ErrorCode::LimitExceeded;
    if parser.as_ref().is_err_and(limited) {
        return;
    }
    let xml = x.run("invisible-xml()($grammar)").unwrap();
    x.bind("xml", xml);
    let other = x.run("invisible-xml($xml/*)");
    if other.as_ref().is_err_and(limited) {
        return;
    }
    let (parser, other) = match (parser, other) {
        (Ok(parser), Ok(other)) => (parser, other),
        (Err(_), Err(_)) => return,
        (a, b) => panic!("text: {:?}\nXML: {:?}", a.err(), b.err()),
    };
    x.bind("parser", parser);
    x.bind("other", other);
    match (x.run("$parser($input)"), x.run("$other($input)")) {
        (Ok(a), Ok(b)) => {
            x.bind("a", a);
            x.bind("b", b);
            x.check("deep-equal($a, $b)");
            x.check("deep-equal(parse-xml(serialize($a)), $a)");
        }
        (a, b) => panic!("text: {:?}\nXML: {:?}", a.err(), b.err()),
    }
});
