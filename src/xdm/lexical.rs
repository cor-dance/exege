// src/xdm/lexical.rs
//
// XML 1.0 character, name and whitespace rules
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//

use alloc::string::String;

/// True for characters an XML 1.0 document can hold.
pub(crate) fn is_xml_char(c: u32) -> bool {
    matches!(
        c,
        0x9 | 0xA
            | 0xD
            | 0x20..=0xD7FF
            | 0xE000..=0xFFFD
            | 0x10000..=0x10FFFF
    )
}

pub(crate) fn is_ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r')
}

pub(crate) fn trim_xml_ws(s: &str) -> &str {
    s.trim_matches(is_ws)
}

// XML whitespace excludes other Unicode space characters.
pub(crate) fn normalize_space(s: &str) -> String {
    let s = trim_xml_ws(s);
    let mut out = String::with_capacity(s.len());
    for word in s.split(is_ws).filter(|w| !w.is_empty()) {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

pub(crate) fn is_ncname_start(c: char) -> bool {
    // XML 1.0 NameStartChar, excluding the QName separator.
    matches!(c, 'A'..='Z' | '_' | 'a'..='z' | '\u{c0}'..='\u{d6}'
        | '\u{d8}'..='\u{f6}' | '\u{f8}'..='\u{2ff}' | '\u{370}'..='\u{37d}'
        | '\u{37f}'..='\u{1fff}' | '\u{200c}'..='\u{200d}' | '\u{2070}'..='\u{218f}'
        | '\u{2c00}'..='\u{2fef}' | '\u{3001}'..='\u{d7ff}' | '\u{f900}'..='\u{fdcf}'
        | '\u{fdf0}'..='\u{fffd}' | '\u{10000}'..='\u{effff}')
}

pub(crate) fn is_ncname_char(c: char) -> bool {
    is_ncname_start(c)
        || c.is_ascii_digit()
        || matches!(c,'-'|'.'|'\u{B7}'|'\u{0300}'..='\u{036F}'|'\u{203F}'..='\u{2040}')
}

pub(crate) fn ncname(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(is_ncname_start) && chars.all(is_ncname_char)
}

pub(crate) fn split_qname(s: &str) -> Option<(Option<&str>, &str)> {
    let (prefix, local) =
        s.split_once(':').map_or((None, s), |(p, l)| (Some(p), l));
    (ncname(local) && prefix.is_none_or(ncname)).then_some((prefix, local))
}
