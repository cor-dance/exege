// src/cli/entities.rs
//
// Local external entities in a DOCTYPE
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! exi never reads a file that a DOCTYPE names. Stylesheets such as
//! DocBook's keep declarations in one:
//!
//! ```text
//! <!DOCTYPE xsl:stylesheet [
//!   <!ENTITY % common SYSTEM "entities.ent">
//!   %common;
//! ]>
//! ```
//!
//! This puts the text of such a file where `%common;` stands. The
//! external subset (`<!DOCTYPE a SYSTEM "a.dtd">`) is not read.

use std::collections::BTreeMap;

use crate::files;

/// The most text the files may add, and how deeply they may nest.
const MAX_TEXT: usize = 16 << 20;
const MAX_DEPTH: usize = 16;

/// Replaces references to external parameter entities in the internal
/// subset of `xml`, which `base` locates. `None` changes nothing.
pub(crate) fn expand(xml: &str, base: Option<&str>) -> Option<String> {
    let start = subset(xml)?;
    let mut e = Expander { known: BTreeMap::new(), added: 0, changed: false };
    let mut out = xml[..start].to_owned();
    let used = e.declarations(&xml[start..], base, 0, &mut out)?;
    e.changed.then(|| out + &xml[start + used..])
}

/// Where the internal subset starts: after the `[` of the DOCTYPE.
fn subset(xml: &str) -> Option<usize> {
    let mut at = 0;
    loop {
        let rest = &xml[at..];
        let space = rest.len() - rest.trim_start().len();
        at += space;
        let rest = &rest[space..];
        if rest.starts_with("<!DOCTYPE") {
            let open = unquoted(rest, &['[', '>'])?;
            return rest[open..].starts_with('[').then_some(at + open + 1);
        }
        at += markup(rest)?;
    }
}

/// The length of the comment or processing instruction `s` starts with.
fn markup(s: &str) -> Option<usize> {
    let (open, close) = match s {
        _ if s.starts_with("<!--") => (4, "-->"),
        _ if s.starts_with("<?") => (2, "?>"),
        _ => return None,
    };
    Some(open + s[open..].find(close)? + close.len())
}

/// The position of the first of `ends` outside quotes.
fn unquoted(s: &str, ends: &[char]) -> Option<usize> {
    let mut quote = None;
    s.char_indices().find_map(|(i, c)| match quote {
        Some(q) => {
            if c == q {
                quote = None;
            }
            None
        }
        None if c == '"' || c == '\'' => {
            quote = Some(c);
            None
        }
        None => ends.contains(&c).then_some(i),
    })
}

struct Expander {
    /// The URIs of external parameter entities. The first declaration
    /// of a name counts.
    known: BTreeMap<String, Option<String>>,
    added: usize,
    changed: bool,
}

impl Expander {
    /// Copies declarations up to `]` or the end, and returns how much
    /// of `s` that is.
    fn declarations(
        &mut self,
        s: &str,
        base: Option<&str>,
        depth: usize,
        out: &mut String,
    ) -> Option<usize> {
        let mut at = 0;
        while let Some(c) = s[at..].chars().next() {
            let rest = &s[at..];
            let len = match c {
                ']' if depth == 0 => break,
                '<' => match markup(rest) {
                    Some(len) => len,
                    None => {
                        let len = unquoted(rest, &['>'])? + 1;
                        self.declare(&rest[..len], base);
                        len
                    }
                },
                '%' => {
                    let len = rest.find(';')? + 1;
                    let uri = self.known.get(&rest[1..len - 1]).cloned();
                    if let Some(uri) = uri.flatten() {
                        self.include(&uri, depth, out)?;
                        at += len;
                        continue;
                    }
                    len
                }
                c => c.len_utf8(),
            };
            out.push_str(&rest[..len]);
            at += len;
        }
        Some(at)
    }

    fn include(
        &mut self,
        uri: &str,
        depth: usize,
        out: &mut String,
    ) -> Option<()> {
        let text = files::entity(uri)?;
        self.added += text.len();
        if depth == MAX_DEPTH || self.added > MAX_TEXT {
            return None;
        }
        // A text declaration belongs to the file, not to its text.
        let body = match text.starts_with("<?xml") {
            true => &text[markup(&text)?..],
            false => &text,
        };
        self.changed = true;
        self.declarations(body, Some(uri), depth + 1, out).map(|_| ())
    }

    /// Notes `<!ENTITY % name SYSTEM "uri">`.
    fn declare(&mut self, decl: &str, base: Option<&str>) {
        let Some(rest) = decl.strip_prefix("<!ENTITY") else { return };
        let Some(rest) = rest.trim_start().strip_prefix('%') else { return };
        let rest = rest.trim_start();
        let Some((name, id)) = rest.split_once(char::is_whitespace) else {
            return;
        };
        let id = id.trim_start();
        let skip = match id {
            _ if id.starts_with("SYSTEM") => 0,
            _ if id.starts_with("PUBLIC") => 1,
            // Its text is in the declaration, which exi reads.
            _ => {
                self.known.entry(name.to_owned()).or_insert(None);
                return;
            }
        };
        let uri = literals(id).nth(skip);
        let uri = uri.and_then(|u| files::resolve(u, base));
        self.known.entry(name.to_owned()).or_insert(uri);
    }
}

/// The quoted strings in `s`.
fn literals(mut s: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        let start = s.find(['"', '\''])?;
        let quote = s[start..].chars().next()?;
        let (text, rest) = s[start + 1..].split_once(quote)?;
        s = rest;
        Some(text)
    })
}
