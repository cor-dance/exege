// Collations (F&O 4.0 §5.3).
//
// | URI | Support |
// |---|---|
// | `…/collation/codepoint` | Exact (the caller's own code path) |
// | `…/collation/html-ascii-case-insensitive` | Exact |
// | `…/collation/unicode-case-insensitive` | Exact |
// | `http://www.w3.org/2013/collation/UCA` | A subset, below |
//
// The UCA collation has no DUCET tables. Each character gives one or
// more collation units of three weights:
//
// | Level | Weight |
// |---|---|
// | 1, primary | The base letter in lower case, digits by value, punctuation and symbols first |
// | 2, secondary | The accent: Latin-1 and Latin Extended-A letters, and combining marks after a letter |
// | 3, tertiary | Case: lower before upper, or upper first with `caseFirst=upper` |
//
// `Æ`, `Œ`, `Ĳ`, `Þ` and `ß` expand to two letters. Scripts other than
// Latin sort by code point within the letters. Parameters follow
// §5.3.3: `strength`, `alternate` (`blanked` and `shifted` make spaces
// and punctuation ignorable), `caseFirst`, `caseLevel`, `numeric`
// and `backwards` are applied; `normalization` is accepted. `lang`
// other than English or root, `version`, `reorder` and `maxVariable`
// are ignored, or raise FOCH0002 with `fallback=no`.
//
// Substring functions match collation units, so `contains("Straße",
// "SS", …)` holds at primary strength.
use core::cmp::Ordering;

use super::*;

pub(super) const CODEPOINT: &str =
    "http://www.w3.org/2005/xpath-functions/collation/codepoint";
const HTML_ASCII: &str = "http://www.w3.org/2005/xpath-functions/collation/html-ascii-case-insensitive";
const UNICODE_CASE: &str = "http://www.w3.org/2005/xpath-functions/collation/unicode-case-insensitive";
const UCA: &str = "http://www.w3.org/2013/collation/UCA";

/// Base letter and accent for U+00C0 to U+017F. `**` marks an
/// expansion, two spaces a character that is not a letter.
const LATIN: &str = concat!(
    "A1A2A3A4A5A6**C7E1E2E3E5I1I2I3I5D8N4O1O2O3O4O5  O8U1U2U3U5Y2****",
    "A1A2A3A4A5A6**C7E1E2E3E5I1I2I3I5D8N4O1O2O3O4O5  O8U1U2U3U5Y2**Y5",
    "A9A9AaAaAbAbC2C2C3C3CcCcCdCdDdDdD8D8E9E9EaEaEcEcEbEbEdEdG3G3GaGa",
    "GcGcG7G7H3H3H8H8I4I4I9I9IaIaIbIbIcIf****J3J3K7K7KfL2L2L7L7LdLdLc",
    "LcL8L8N2N2N7N7NdNdNfNfNfO9O9OaOaOeOe****R2R2R7R7RdRdS2S2S3S3S7S7",
    "SdSdT7T7TdTdT8T8U4U4U9U9UaUaU6U6UeUeUbUbW3W3Y3Y3Y5Z2Z2ZcZcZdZdSf",
);

/// The accent weight for a combining mark (U+0300 to U+036F), using
/// the codes of [`LATIN`] where they agree.
fn combining(c: char) -> Option<u16> {
    let code = match c as u32 {
        0x300 => 1,
        0x301 => 2,
        0x302 => 3,
        0x303 => 4,
        0x308 => 5,
        0x30A => 6,
        0x327 => 7,
        0x304 => 9,
        0x306 => 10,
        0x328 => 11,
        0x307 => 12,
        0x30C => 13,
        0x30B => 14,
        n @ 0x300..=0x36F => 32 + (n - 0x300) as u16,
        _ => return None,
    };
    Some(code)
}

#[derive(Clone, Copy, PartialEq)]
enum Alternate {
    NonIgnorable,
    Blanked,
    Shifted,
}

#[derive(Clone, PartialEq)]
pub(crate) struct Uca {
    strength: u8,
    alternate: Alternate,
    upper_first: bool,
    case_level: bool,
    numeric: bool,
    /// Accents count from the end of the string, as in French.
    backwards: bool,
    swedish: bool,
}

#[derive(Clone, PartialEq)]
pub(crate) enum Collation {
    Codepoint,
    AsciiCase,
    UnicodeCase,
    Uca(Uca),
}

/// One collation unit, with the bytes of the character it came from.
#[derive(Clone, Copy)]
struct Unit {
    p: u32,
    s: u16,
    t: u8,
    /// The quaternary weight under `alternate=shifted`.
    q: u32,
    start: usize,
    end: usize,
}

const VARIABLE: u32 = 0x1000_0000;
const DIGIT: u32 = 0x2000_0000;
const LETTER: u32 = 0x3000_0000;

fn unsupported(uri: &str) -> Error {
    Error::new(ErrorCode::Foch0002, format!("unsupported collation {uri}"))
}

/// True for a call that leaves out its last argument, a collation.
pub(super) fn takes_default(local: &str, n: usize) -> bool {
    match local {
        "contains" | "starts-with" | "ends-with" | "substring-before"
        | "substring-after" | "compare" | "deep-equal" | "index-of"
        | "contains-token" => n == 2,
        "distinct-values" | "min" | "max" | "sort" | "collation-key" => n == 1,
        _ => false,
    }
}

pub(super) fn resolve_arg(
    arg: &Sequence,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Collation> {
    let name = string_arg(arg, ctx)?;
    // The default of most calls, and absolute already.
    if name == CODEPOINT {
        return Ok(Collation::Codepoint);
    }
    let absolute = uri::resolve_ref(&name, ctx.static_ctx.base_uri())
        .map_err(|_| unsupported(&name))?;
    Collation::resolve(&absolute)
}

fn swedish(lang: &str) -> bool {
    lang.split('-').next().is_some_and(|s| s.eq_ignore_ascii_case("sv"))
}

impl Collation {
    /// The order for a language, with the case that comes first.
    #[cfg(feature = "xslt")]
    pub(crate) fn language(lang: &str, upper_first: bool) -> Self {
        Collation::Uca(Uca {
            strength: 3,
            alternate: Alternate::NonIgnorable,
            upper_first,
            case_level: false,
            numeric: false,
            backwards: false,
            swedish: swedish(lang),
        })
    }

    /// Resolves a collation URI.
    pub(crate) fn resolve(uri: &str) -> Result<Self> {
        if uri == CODEPOINT {
            return Ok(Collation::Codepoint);
        }
        if uri == HTML_ASCII {
            return Ok(Collation::AsciiCase);
        }
        if uri == UNICODE_CASE {
            return Ok(Collation::UnicodeCase);
        }
        let Some(query) = uri.strip_prefix(UCA) else {
            return Err(unsupported(uri));
        };
        let query = match query.strip_prefix('?') {
            Some(q) => q,
            None if query.is_empty() => "",
            None => return Err(unsupported(uri)),
        };
        let mut uca = Uca {
            strength: 3,
            alternate: Alternate::NonIgnorable,
            upper_first: false,
            case_level: false,
            numeric: false,
            backwards: false,
            swedish: false,
        };
        let params: Vec<(&str, &str)> = query
            .split(';')
            .filter(|p| !p.is_empty())
            .map(|p| p.split_once('=').unwrap_or((p, "")))
            .collect();
        let strict = params.iter().any(|&(k, v)| k == "fallback" && v == "no");
        for (key, value) in params {
            let ok = match key {
                "fallback" => matches!(value, "yes" | "no"),
                "strength" => {
                    let s = match value {
                        "primary" | "1" => 1,
                        "secondary" | "2" => 2,
                        "tertiary" | "3" => 3,
                        "quaternary" | "4" => 4,
                        "identical" | "5" => 5,
                        _ => 0,
                    };
                    uca.strength = if s == 0 { uca.strength } else { s };
                    s != 0
                }
                "alternate" => {
                    uca.alternate = match value {
                        "non-ignorable" => Alternate::NonIgnorable,
                        "blanked" => Alternate::Blanked,
                        "shifted" => Alternate::Shifted,
                        _ => uca.alternate,
                    };
                    matches!(value, "non-ignorable" | "blanked" | "shifted")
                }
                "caseFirst" => {
                    uca.upper_first = value == "upper";
                    matches!(value, "upper" | "lower")
                }
                "caseLevel" | "numeric" | "backwards" | "normalization" => {
                    let yes = value == "yes";
                    match key {
                        "caseLevel" => uca.case_level = yes,
                        "numeric" => uca.numeric = yes,
                        "backwards" => uca.backwards = yes,
                        _ => {}
                    }
                    matches!(value, "yes" | "no")
                }
                "lang" => {
                    uca.swedish = swedish(value);
                    !strict
                        || value.is_empty()
                        || value == "root"
                        || value == "en"
                        || value.starts_with("en-")
                }
                "version" | "reorder" | "maxVariable" => !strict,
                _ => false,
            };
            if !ok && strict {
                return Err(unsupported(uri));
            }
        }
        Ok(Collation::Uca(uca))
    }

    fn units(&self, s: &str) -> Vec<Unit> {
        let mut out: Vec<Unit> = Vec::with_capacity(s.len());
        let uca = match self {
            Collation::Uca(u) => u,
            Collation::UnicodeCase => {
                // The collation compares `fn:lower-case` of whole
                // strings, where the form of a sigma depends on its
                // place.
                let lower = s.to_lowercase();
                let mut lower = lower.chars();
                for (start, c) in s.char_indices() {
                    let end = start + c.len_utf8();
                    let n = c.to_lowercase().count();
                    out.extend(lower.by_ref().take(n).map(|c| {
                        let p = c as u32 + 1;
                        Unit { p, s: 0, t: 0, q: 0, start, end }
                    }));
                }
                return out;
            }
            _ => {
                for (start, c) in s.char_indices() {
                    out.push(Unit {
                        p: c.to_ascii_lowercase() as u32,
                        s: 0,
                        t: 0,
                        q: 0,
                        start,
                        end: start + c.len_utf8(),
                    });
                }
                return out;
            }
        };
        let mut chars = s.char_indices().peekable();
        while let Some((start, c)) = chars.next() {
            let end = start + c.len_utf8();
            let unit = |p, s, t| Unit { p, s, t, q: u32::MAX, start, end };
            if let Some(acc) = combining(c) {
                match out.last_mut().filter(|u| u.p >= LETTER) {
                    Some(prev) if prev.s == 0 => {
                        prev.s = acc;
                        prev.end = end;
                    }
                    _ => out.push(unit(0, acc, 0)),
                }
                continue;
            }
            let upper = c.is_uppercase();
            let case = if upper == uca.upper_first { 0 } else { 1 };
            if let Some(d) = c.to_digit(10) {
                if !uca.numeric {
                    out.push(unit(DIGIT + d, 0, 0));
                    continue;
                }
                let mut digits = vec![(d, end)];
                while let Some(&(i, n)) = chars.peek() {
                    let Some(d) = n.to_digit(10) else { break };
                    chars.next();
                    digits.push((d, i + n.len_utf8()));
                }
                let lead = digits.iter().position(|&(d, _)| d != 0);
                let digits = &digits[lead.unwrap_or(digits.len() - 1)..];
                let last = digits.last().map_or(end, |&(_, e)| e);
                out.push(Unit {
                    end: last,
                    ..unit(DIGIT + 0x100 + digits.len() as u32, 0, 0)
                });
                for &(d, _) in digits {
                    out.push(Unit { end: last, ..unit(DIGIT + d, 0, 0) });
                }
                continue;
            }
            if !c.is_alphanumeric() {
                let w = VARIABLE + c as u32;
                if uca.alternate == Alternate::NonIgnorable {
                    out.push(unit(w, 0, 0));
                } else {
                    out.push(Unit { q: w, ..unit(0, 0, 0) });
                }
                continue;
            }
            let cp = c as u32;
            let entry = (0xC0..0x180)
                .contains(&cp)
                .then(|| &LATIN[2 * (cp - 0xC0) as usize..][..2]);
            let lower = |b: char| LETTER + b.to_ascii_lowercase() as u32;
            match entry {
                Some("**") => {
                    let pair = match c {
                        'Æ' | 'æ' => "ae",
                        'Œ' | 'œ' => "oe",
                        'Ĳ' | 'ĳ' => "ij",
                        'Þ' | 'þ' => "th",
                        _ => "ss",
                    };
                    for b in pair.chars() {
                        out.push(unit(lower(b), 15, case));
                    }
                }
                Some(e) if e != "  " => {
                    let mut e = e.chars();
                    let base = e.next().unwrap();
                    let acc = e.next().unwrap().to_digit(16).unwrap_or(0);
                    out.push(unit(lower(base), acc as u16, case));
                }
                _ => {
                    let low = c.to_lowercase().next().unwrap_or(c);
                    out.push(unit(LETTER + low as u32, 0, case));
                }
            }
        }
        // Swedish orders å, ä and ö after z. Tailor the decomposed
        // weights so combining marks and precomposed letters agree.
        if uca.swedish {
            for unit in &mut out {
                let a = LETTER + u32::from('a');
                let o = LETTER + u32::from('o');
                let offset = match (unit.p, unit.s) {
                    (p, 6) if p == a => 1,
                    (p, 5) if p == a => 2,
                    (p, 5) if p == o => 3,
                    _ => continue,
                };
                unit.p = LETTER + u32::from('z') + offset;
                unit.s = 0;
            }
        }
        out
    }

    fn strength(&self) -> u8 {
        match self {
            Collation::Uca(u) => u.strength,
            _ => 1,
        }
    }

    /// The weights of `units` at `level`, ignorable ones left out.
    fn level(&self, units: &[Unit], level: u8) -> Vec<u32> {
        let mut out: Vec<u32> = units
            .iter()
            .filter(|u| u.p != 0 || (level == 2 && u.s != 0) || level == 4)
            .map(|u| match level {
                1 => u.p,
                2 => u32::from(u.s),
                3 => u32::from(u.t),
                _ => u.q,
            })
            .filter(|&w| level != 1 || w != 0)
            .collect();
        if level == 2 && matches!(self, Collation::Uca(u) if u.backwards) {
            out.reverse();
        }
        out
    }

    /// The levels compared, in order: 1, 2, the case level, 3, 4.
    /// The case level compares case at any strength, as in ICU.
    fn levels(&self) -> Vec<u8> {
        let mut out = vec![1];
        let Collation::Uca(u) = self else { return out };
        if u.strength >= 2 {
            out.push(2);
        }
        if u.case_level || u.strength >= 3 {
            out.push(3);
        }
        if u.strength >= 4 && u.alternate == Alternate::Shifted {
            out.push(4);
        }
        out
    }

    pub(crate) fn compare(&self, a: &str, b: &str) -> Ordering {
        if let Collation::Codepoint = self {
            return a.cmp(b);
        }
        let (ua, ub) = (self.units(a), self.units(b));
        for level in self.levels() {
            match self.level(&ua, level).cmp(&self.level(&ub, level)) {
                Ordering::Equal => {}
                other => return other,
            }
        }
        if self.strength() >= 5 { a.cmp(b) } else { Ordering::Equal }
    }

    /// A key whose byte order is this collation's order.
    pub(crate) fn key(&self, s: &str) -> Vec<u8> {
        let mut out = Vec::new();
        let push = |out: &mut Vec<u8>, w: u32| {
            out.extend_from_slice(&w.saturating_add(1).to_be_bytes());
        };
        if let Collation::Codepoint = self {
            for c in s.chars() {
                push(&mut out, c as u32);
            }
            return out;
        }
        if let Collation::UnicodeCase = self {
            return s.to_lowercase().into_bytes();
        }
        let units = self.units(s);
        for level in self.levels() {
            for w in self.level(&units, level) {
                push(&mut out, w);
            }
            out.extend_from_slice(&[0; 4]);
        }
        if self.strength() >= 5 {
            for c in s.chars() {
                push(&mut out, c as u32);
            }
        }
        out
    }

    /// Where the last occurrence of a string is, in bytes.
    pub(crate) fn find_last(&self, s: &str, sub: &str) -> Found {
        if let Collation::Codepoint = self {
            return match s.rfind(sub) {
                _ if sub.is_empty() => Found::Empty,
                Some(i) => Found::At(i, i + sub.len()),
                None => Found::Nothing,
            };
        }
        let hay = self.match_units(s);
        let needle = self.match_units(sub);
        if needle.is_empty() {
            return Found::Empty;
        }
        match find(&hay, &needle, true) {
            Some(i) => Found::At(hay[i].1, hay[i + needle.len() - 1].2),
            None => Found::Nothing,
        }
    }

    /// Units that take part in matching, with what makes them equal.
    fn match_units(&self, s: &str) -> Vec<(Vec<u32>, usize, usize)> {
        let levels = self.levels();
        self.units(s)
            .into_iter()
            .filter(|u| {
                u.p != 0
                    || levels.contains(&4)
                    || (u.s != 0 && levels.contains(&2))
            })
            .map(|u| {
                let key = levels
                    .iter()
                    .map(|&l| match l {
                        1 => u.p,
                        2 => u32::from(u.s),
                        3 => u32::from(u.t),
                        _ => u.q,
                    })
                    .collect();
                (key, u.start, u.end)
            })
            .collect()
    }
}

/// The place of a string in another.
pub(crate) enum Found {
    Nothing,
    /// The string sought has nothing to match.
    Empty,
    At(usize, usize),
}

type Units = Vec<(Vec<u32>, usize, usize)>;

fn find(hay: &Units, needle: &Units, from_end: bool) -> Option<usize> {
    if needle.len() > hay.len() {
        return None;
    }
    let fits = |i: usize| {
        hay[i..i + needle.len()].iter().zip(needle).all(|(a, b)| a.0 == b.0)
    };
    let last = hay.len() - needle.len();
    if from_end {
        (0..=last).rev().find(|&i| fits(i))
    } else {
        (0..=last).find(|&i| fits(i))
    }
}

/// True if `fn:{local}#{n}` is defined here.
pub(super) fn available(local: &str, n: usize) -> bool {
    local == "collation-key" && matches!(n, 1 | 2)
}

/// Calls a string function under a collation other than codepoint.
pub(super) fn call(
    local: &str,
    vals: &[Sequence],
    collation: &Collation,
    ctx: &DynamicContext<'_, '_>,
) -> Option<Result<Sequence>> {
    let text = |i: usize| opt_string(&vals[i], ctx);
    Some((|| match local {
        "contains-token" => {
            let token = string_arg(&vals[1], ctx)?;
            let token = token.trim_matches([' ', '\t', '\r', '\n']);
            for item in vals[0].iter() {
                if ctx
                    .item_string(item)?
                    .split_ascii_whitespace()
                    .any(|s| collation.compare(s, token) == Ordering::Equal)
                {
                    return Ok(Sequence::from(Atomic::boolean(true)));
                }
            }
            Ok(Sequence::from(Atomic::boolean(false)))
        }
        "collation-key" => {
            let key = collation.key(&text(0)?);
            Ok(Sequence::from(Atomic::Base64Binary(key.into())))
        }
        "contains" | "starts-with" | "ends-with" | "substring-before"
        | "substring-after" => {
            let s = text(0)?;
            let hay = collation.match_units(&s);
            let needle = collation.match_units(&text(1)?);
            let at = if needle.is_empty() {
                Some(0)
            } else {
                find(&hay, &needle, local == "ends-with")
            };
            let boolean = |b| Ok(Sequence::from(Atomic::boolean(b)));
            let string = |t: &str| Ok(Sequence::from(Atomic::string(t)));
            match (local, at) {
                ("contains", at) => boolean(at.is_some()),
                ("starts-with", at) => boolean(at == Some(0)),
                ("ends-with", at) => boolean(
                    needle.is_empty()
                        || at.is_some_and(|i| i + needle.len() == hay.len()),
                ),
                (_, None) => string(""),
                ("substring-before", _) if needle.is_empty() => string(""),
                ("substring-after", _) if needle.is_empty() => string(&s),
                ("substring-before", Some(i)) => string(&s[..hay[i].1]),
                (_, Some(i)) => string(&s[hay[i + needle.len() - 1].2..]),
            }
        }
        _ => Err(unsupported("for this function")),
    })())
}
