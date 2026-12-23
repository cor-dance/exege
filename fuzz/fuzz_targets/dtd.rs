//! Document type definitions: a flags byte, a document, and the files
//! `a` to `c` it may read, with a NUL before each. A valid document is
//! the same document as when it is not validated.
#![no_main]

mod support;

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((flags, text)) = support::input(data) else { return };
    let mut parts = text.split('\0').map(String::from);
    let document = parts.next().unwrap_or_default();
    let strings = support::pool();
    let mut x = support::Eval::new(&strings, parts.take(3).collect());
    x.text("text", &document);
    x.flag("strip", flags & 1 != 0);
    let parse = |validate: bool, trust: bool| {
        x.run(&format!(
            "parse-xml($text, {{ 'dtd-validation': {validate}(), \
             'trust-external': {trust}(), 'base-uri': 'http://fuzz/', \
             'strip-space': if ($strip) then 'all' else 'none' }})"
        ))
    };
    let (valid, plain) = (parse(true, true), parse(false, true));
    let internal = parse(true, false);
    if let Ok(v) = &plain {
        x.bind("plain", v.clone());
        // Reads the ID types of the DTD.
        x.run("$plain/id('a'), $plain/idref('a')").unwrap();
        x.run("serialize($plain)").unwrap();
    }
    let Ok(valid) = valid else {
        assert!(internal.is_err());
        return;
    };
    assert!(plain.is_ok(), "valid, but not read: {:?}", plain.err());
    x.bind("valid", valid);
    x.check("deep-equal($valid, $plain, { 'whitespace': 'strip' })");
});
