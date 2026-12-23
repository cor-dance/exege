// Functions on strings and names (F&O 4.0 §4, §5, §10 and §7).
use super::entities::ENTITIES;
use super::native::Call;
use super::*;

pub(super) fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n')
}

/// A choice from the values of an option.
fn choice(
    o: &native::Options,
    name: &str,
    allowed: &[&str],
    default: &str,
) -> Result<String> {
    let v = o.string(name).unwrap_or_else(|| default.into());
    if allowed.contains(&&*v) {
        return Ok(v);
    }
    Err(Error::new(
        ErrorCode::Xpty0004,
        format!("'{v}' is not a value of the option '{name}'"),
    ))
}

pub(super) fn call(name: &str, c: &Call<'_, '_, '_>) -> Result<Sequence> {
    let vals = c.vals;
    let s = |i: usize| c.string(i).unwrap_or_default();
    match name {
        "char" => char(c),
        "characters" => Ok(s(0)
            .chars()
            .map(|ch| Item::from(Atomic::string(ch.encode_utf8(&mut [0; 4]))))
            .collect()),
        "graphemes" => Ok(super::graphemes::split(&s(0))
            .into_iter()
            .map(|g| Item::from(Atomic::string(g)))
            .collect()),
        "trim-space" => {
            let o = c.options(1, &[("side", "xs:string?")])?;
            let side = choice(&o, "side", &["start", "end", "both"], "both")?;
            let s = s(0);
            let mut t = &*s;
            if side != "end" {
                t = t.trim_start_matches(is_space);
            }
            if side != "start" {
                t = t.trim_end_matches(is_space);
            }
            Ok(native::text(t))
        }
        "pad-string" => pad(&s(0), c),
        "decode-from-uri" => Ok(native::text(&decode_uri(&s(0)))),
        "parse-integer" => {
            if vals[0].is_empty() {
                return Ok(Sequence::empty());
            }
            parse_integer(&s(0), c.integer(1).unwrap_or(10))
        }
        "index-of-substring" => {
            let (s, find): (Vec<char>, Vec<char>) =
                (s(0).chars().collect(), s(1).chars().collect());
            Ok((0..=s.len())
                .filter(|&i| s[i..].starts_with(&find))
                .map(|i| Item::from(Atomic::integer(i as i64 + 1)))
                .collect())
        }
        "substring-before-last" | "substring-after-last" => {
            let (text, find) = (s(0), s(1));
            let before = name == "substring-before-last";
            let found = c.collation(2)?.find_last(&text, &find);
            Ok(native::text(match found {
                collation::Found::Nothing => "",
                collation::Found::Empty if before => &text,
                collation::Found::Empty => "",
                collation::Found::At(a, _) if before => &text[..a],
                collation::Found::At(_, b) => &text[b..],
            }))
        }
        "parse-QName" => match c.string(0) {
            Some(s) => {
                parse_qname(s.trim_matches(is_space), c).map(Sequence::from)
            }
            None => Ok(Sequence::empty()),
        },
        "expanded-QName" => Ok(match c.atomic(0) {
            Some(Atomic::QName(q)) => {
                let q = q.as_name();
                native::text(&format!("Q{{{}}}{}", q.uri(), q.local_name()))
            }
            _ => Sequence::empty(),
        }),
        "collation" => collation_uri(c),
        "collation-available" => {
            Ok(native::truth(collation::resolve_arg(&vals[0], c.ctx).is_ok()))
        }
        "in-scope-namespaces" => {
            let mut map = XdmMap::new();
            if let Some(Item::Node(Node::Dom { doc, id })) = vals[0].first() {
                for n in c.ctx.view(*doc)?.namespace_nodes(*id) {
                    let key = if n.prefix().is_none() {
                        Atomic::string("")
                    } else {
                        Atomic::DerivedString(
                            n.prefix().unwrap_or_default().into(),
                            crate::xdm::DerivedStringType::NcName,
                        )
                    };
                    map.insert(key, Atomic::AnyUri(n.uri().into()).into());
                }
            }
            Ok(Sequence::one(Item::from(map)))
        }
        _ => Err(Error::new(
            ErrorCode::Xpst0017,
            format!("fn:{name} is not supported"),
        )),
    }
}

fn char(c: &Call<'_, '_, '_>) -> Result<Sequence> {
    let bad = || Error::new(ErrorCode::Foch0001, "not a permitted character");
    let mut buffer = [0; 4];
    if let Some(Atomic::Integer(_)) = c.atomic(0) {
        let ch = c
            .integer(0)
            .and_then(|n| u32::try_from(n).ok())
            .and_then(char::from_u32)
            .filter(|ch| !matches!(ch, '\0' | '\u{fffe}' | '\u{ffff}'))
            .ok_or_else(bad)?;
        return Ok(native::text(ch.encode_utf8(&mut buffer)));
    }
    let name = c.string(0).unwrap_or_default();
    let text = match &*name {
        "\\n" => "\n",
        "\\r" => "\r",
        "\\t" => "\t",
        "\\b" => "\u{8}",
        "\\f" => "\u{c}",
        name => {
            let i = ENTITIES
                .binary_search_by(|(n, _)| (*n).cmp(name))
                .map_err(|_| bad())?;
            ENTITIES[i].1
        }
    };
    Ok(native::text(text))
}

fn pad(s: &str, c: &Call<'_, '_, '_>) -> Result<Sequence> {
    let o =
        c.options(2, &[("padding", "xs:string?"), ("side", "xs:string?")])?;
    let side = choice(&o, "side", &["start", "end", "both"], "end")?;
    let padding = o.string("padding").unwrap_or_else(|| " ".into());
    if padding.is_empty() {
        return Err(Error::new(ErrorCode::Forg0001, "the padding is empty"));
    }
    let length = c.integer(1).unwrap_or(0).max(0) as u64;
    let need = length.saturating_sub(s.chars().count() as u64);
    if need > c.ctx.max_sequence_len as u64 {
        return Err(Error::new(
            ErrorCode::LimitExceeded,
            "the string is too long",
        ));
    }
    let need = need as usize;
    let run = |n: usize| padding.chars().cycle().take(n).collect::<String>();
    let (start, end) = match &*side {
        "start" => (need, 0),
        "end" => (0, need),
        _ => (need / 2, need - need / 2),
    };
    Ok(native::text(&format!("{}{s}{}", run(start), run(end))))
}

/// `fn:decode-from-uri`. The rules are about octets, not characters.
pub(super) fn decode_uri(s: &str) -> String {
    let given = s.as_bytes();
    let hex =
        |i: usize| given.get(i).and_then(|b| char::from(*b).to_digit(16));
    let mut bytes = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < given.len() {
        if given[i] != b'%' {
            bytes.push(given[i]);
            i += 1;
            continue;
        }
        match (hex(i + 1), hex(i + 2)) {
            (Some(a), Some(b)) => bytes.push((a * 16 + b) as u8),
            _ => bytes.extend("\u{fffd}".bytes()),
        }
        i += 3;
    }
    String::from_utf8_lossy(&bytes)
        .replace(['\0', '\u{fffe}', '\u{ffff}'], "\u{fffd}")
}

fn parse_integer(s: &str, radix: i64) -> Result<Sequence> {
    if !(2..=36).contains(&radix) {
        return Err(Error::new(
            ErrorCode::Forg0011,
            "the radix must be from 2 to 36",
        ));
    }
    let bad = || Error::new(ErrorCode::Forg0012, "not an integer");
    let s: String = s.chars().filter(|c| !is_space(*c) && *c != '_').collect();
    let (sign, digits) = match s.strip_prefix(['+', '-']) {
        Some(rest) if s.starts_with('-') => ("-", rest),
        Some(rest) => ("", rest),
        None => ("", &*s),
    };
    if digits.is_empty() {
        return Err(bad());
    }
    // Decimal digits in groups of nine, lowest first.
    const GROUP: u64 = 1_000_000_000;
    let mut groups = vec![0u64];
    for c in digits.chars() {
        let mut carry = u64::from(c.to_digit(radix as u32).ok_or_else(bad)?);
        for g in &mut groups {
            let n = *g * radix as u64 + carry;
            *g = n % GROUP;
            carry = n / GROUP;
        }
        if carry > 0 {
            groups.push(carry);
        }
    }
    let mut text = format!("{sign}{}", groups[groups.len() - 1]);
    for g in groups.iter().rev().skip(1) {
        text += &format!("{g:09}");
    }
    Integer::parse(&text)
        .map(|n| Sequence::from(Atomic::Integer(n)))
        .map_err(|_| Error::new(ErrorCode::Foca0003, "too large an integer"))
}

fn parse_qname(s: &str, c: &Call<'_, '_, '_>) -> Result<Atomic> {
    use crate::xdm::lexical::{is_ncname_char, is_ncname_start};
    let bad =
        || Error::new(ErrorCode::Foca0002, format!("'{s}' is not a name"));
    let ncname = |s: &str| {
        s.starts_with(is_ncname_start) && s.chars().all(is_ncname_char)
    };
    let split = |s: &str| -> Result<(Option<String>, String)> {
        let (prefix, local) = match s.split_once(':') {
            Some((p, l)) => (Some(p), l),
            None => (None, s),
        };
        if !ncname(local) || !prefix.is_none_or(ncname) {
            return Err(bad());
        }
        Ok((prefix.map(Into::into), local.into()))
    };
    if let Some(rest) = s.strip_prefix("Q{") {
        let (uri, name) = rest.split_once('}').ok_or_else(bad)?;
        if uri.contains('{') {
            return Err(bad());
        }
        let uri = uri.split_ascii_whitespace().collect::<Vec<_>>().join(" ");
        let (prefix, local) = split(name.trim_matches(is_space))?;
        if name.starts_with(is_space) || (prefix.is_some() && uri.is_empty()) {
            return Err(bad());
        }
        let name = OwnedName::new(&uri, &local);
        return Ok(Atomic::QName(match prefix {
            Some(p) => name.with_prefix(&p),
            None => name,
        }));
    }
    let (prefix, local) = split(s)?;
    let Some(prefix) = prefix else {
        return Ok(Atomic::QName(OwnedName::new("", &local)));
    };
    let uri = c
        .ctx
        .static_ctx
        .namespaces
        .iter()
        .rev()
        .find(|(p, _)| **p == *prefix)
        .map(|(_, u)| u)
        .ok_or_else(|| {
            Error::new(
                ErrorCode::Fons0004,
                format!("the prefix '{prefix}' has no namespace"),
            )
        })?;
    Ok(Atomic::QName(OwnedName::new(uri, &local).with_prefix(&prefix)))
}

fn collation_uri(c: &Call<'_, '_, '_>) -> Result<Sequence> {
    let map = single_map(&c.vals[0])?;
    let mut out = String::from("http://www.w3.org/2013/collation/UCA");
    for (key, value) in map.entries() {
        if !matches!(
            key,
            Atomic::String(_)
                | Atomic::DerivedString(..)
                | Atomic::AnyUri(_)
                | Atomic::UntypedAtomic(_)
        ) {
            return Err(Error::new(
                ErrorCode::Xpty0004,
                "an option that is not a string",
            ));
        }
        if value.is_empty() {
            continue;
        }
        let value = match single_atomic(value, c.ctx)? {
            Atomic::Boolean(true) => "yes".into(),
            Atomic::Boolean(false) => "no".into(),
            a => a.to_xpath_string(),
        };
        out.push(if out.contains('?') { ';' } else { '?' });
        out += &format!("{}={value}", key.to_xpath_string());
    }
    Ok(native::text(&out))
}
