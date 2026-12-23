// Extended grapheme clusters (UAX #29 §3.1.1), for `fn:graphemes`.
mod tables;

use self::tables::*;
use super::*;

/// Grapheme_Cluster_Break, by the names of the standard. `X` is a
/// character without a class.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Break {
    X,
    Control,
    Extend,
    Zwj,
    RegionalIndicator,
    Prepend,
    SpacingMark,
    L,
    V,
    T,
    Lv,
    Lvt,
}

fn class(c: char) -> Break {
    let n = u32::from(c);
    if let Some(n) = n.checked_sub(0xAC00).filter(|n| *n < 11172) {
        return if n % 28 == 0 { Break::Lv } else { Break::Lvt };
    }
    if matches!(c, '\r' | '\n') {
        return Break::Control;
    }
    let i = CLASSES.partition_point(|(_, end, _)| *end < n);
    match CLASSES.get(i) {
        Some((start, _, class)) if *start <= n => *class,
        _ => Break::X,
    }
}

fn has(table: &[(u32, u32)], c: char) -> bool {
    let n = u32::from(c);
    let i = table.partition_point(|(_, end)| *end < n);
    table.get(i).is_some_and(|(start, _)| *start <= n)
}

pub(super) fn split(s: &str) -> Vec<&str> {
    use Break::*;
    let mut out = Vec::new();
    let mut start = 0;
    let mut last = None;
    let mut flags = 0;
    // A picture with extenders, then one with a joiner as well.
    let (mut picture, mut joined) = (false, false);
    // A conjunct linker, and any extenders after it.
    let mut linked = false;
    for (i, c) in s.char_indices() {
        let class = class(c);
        let together = match (last, class) {
            (None, _) => true,
            (Some(('\r', _)), _) if c == '\n' => true,
            (Some((_, Control)), _) | (_, Control) => false,
            (Some((_, L)), L | V | Lv | Lvt)
            | (Some((_, Lv | V)), V | T)
            | (Some((_, Lvt | T)), T)
            | (_, Extend | Zwj | SpacingMark)
            | (Some((_, Prepend)), _) => true,
            (Some((_, RegionalIndicator)), RegionalIndicator) => {
                flags % 2 == 1
            }
            _ => joined && has(PICTURES, c) || linked && has(CONSONANTS, c),
        };
        if !together {
            out.push(&s[start..i]);
            start = i;
            flags = 0;
        }
        flags = if class == RegionalIndicator { flags + 1 } else { 0 };
        joined = picture && class == Zwj;
        picture = has(PICTURES, c) || (picture && class == Extend);
        linked = has(LINKERS, c) || (linked && matches!(class, Extend | Zwj));
        last = Some((c, class));
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}
