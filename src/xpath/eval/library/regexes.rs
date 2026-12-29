// Regular expressions (F&O 4.0 §6).
use super::native::Call;
use super::*;
use crate::xpath::regex::Regex;

pub(super) fn call(name: &str, c: &Call<'_, '_, '_>) -> Result<Sequence> {
    let s = |i: usize| c.string(i).unwrap_or_default();
    match name {
        "replace" => replace(c),
        "matching-segments" => segments(&s(0), &Regex::compile(&s(1), &s(2))?),
        _ => {
            Regex::compile(&s(0), &s(1))?;
            let body = "{'pattern': $p, 'flags': $f, \
                'matches': fn($s as xs:string) as xs:boolean { \
                    matches($s, $p, $f) }, \
                'tokenize': fn($s as xs:string) as xs:string* { \
                    tokenize($s, $p, $f) }, \
                'replace': fn($s as xs:string, $r as (xs:string | \
                    fn(xs:untypedAtomic, map((xs:integer | xs:string), \
                    xs:untypedAtomic)) as item()?)?) as xs:string { \
                    replace($s, $p, $r, $f) }, \
                'analyze-string': fn($s as xs:string) \
                    as element(fn:analyze-string-result) { \
                    analyze-string($s, $p, $f) }, \
                'matching-segments': fn($s as xs:string) \
                    as fn:matching-segment-record* { \
                    matching-segments($s, $p, $f) }}";
            let vars =
                [("p", native::text(&s(0))), ("f", native::text(&s(1)))];
            let map = c.expression(body, &vars)?;
            let name = OwnedName::new(FN_NS, "compiled-regex-record");
            let map = single_map(&map)?.clone().with_label(name);
            Ok(Sequence::one(Item::from(map)))
        }
    }
}

fn group_key(re: &Regex, n: usize) -> Atomic {
    match re.group_name(n) {
        Some(name) => Atomic::string(name),
        None => Atomic::integer(n as i64),
    }
}

fn segments(s: &str, re: &Regex) -> Result<Sequence> {
    let chars: Vec<char> = s.chars().collect();
    let piece = |(a, b): (usize, usize)| {
        native::text(&chars[a..b].iter().collect::<String>())
    };
    let mut out = Sequence::empty();
    for spans in re.find_spans(s)? {
        let mut groups = XdmMap::new();
        for (n, span) in spans.iter().enumerate().skip(1) {
            let Some(span) = span else { continue };
            let name = re.group_name(n).map(native::text);
            let group = record(
                "captured-group-record",
                [
                    ("value", piece(*span)),
                    ("position", native::number(span.0 + 1)),
                    ("nr", native::number(n)),
                    ("name", name.unwrap_or_default()),
                ],
            );
            groups.insert(group_key(re, n), Sequence::one(group));
        }
        let Some(whole) = spans[0] else { continue };
        out.push(record(
            "matching-segment-record",
            [
                ("substring", piece(whole)),
                ("position", native::number(whole.0 + 1)),
                ("groups", Sequence::one(Item::from(groups))),
            ],
        ));
    }
    Ok(out)
}

/// A piece of a replacement string.
enum Piece {
    Char(char),
    Group(usize),
}

fn pieces(text: &str, re: &Regex) -> Result<Vec<Piece>> {
    let bad = |m: &str| Error::new(ErrorCode::Forx0004, m.to_string());
    let count = re.group_total();
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let next = chars.get(i + 1).copied();
        match (chars[i], next) {
            ('\\', Some(c @ ('\\' | '$'))) => {
                out.push(Piece::Char(c));
                i += 2;
            }
            ('\\', _) => return Err(bad("a stray '\\' in the replacement")),
            ('$', Some('<')) => {
                let end = chars[i..].iter().position(|c| *c == '>');
                let end = end.ok_or_else(|| bad("'$<' without '>'"))? + i;
                let name: String = chars[i + 2..end].iter().collect();
                let n = (1..=count)
                    .find(|n| re.group_name(*n) == Some(&name))
                    .ok_or_else(|| bad("no group has this name"))?;
                out.push(Piece::Group(n));
                i = end + 1;
            }
            ('$', Some(d)) if d.is_ascii_digit() => {
                let mut n = d as usize - '0' as usize;
                i += 2;
                while let Some(d) = chars.get(i).and_then(|c| c.to_digit(10)) {
                    let next = n * 10 + d as usize;
                    if next > count {
                        break;
                    }
                    n = next;
                    i += 1;
                }
                out.push(Piece::Group(n));
            }
            ('$', _) => return Err(bad("a stray '$' in the replacement")),
            (c, _) => {
                out.push(Piece::Char(c));
                i += 1;
            }
        }
    }
    Ok(out)
}

/// `replace` with a function that gives each replacement.
pub(super) fn replace_with(
    c: &Call<'_, '_, '_>,
) -> Result<Option<tasks::Task>> {
    let f = match c.vals.get(2).and_then(Sequence::first) {
        Some(f) if !matches!(f, Item::Atomic(_)) => f.clone(),
        _ => return Ok(None),
    };
    let s = c.string(0).unwrap_or_default();
    let flags = c.string(3).unwrap_or_default();
    let re = Regex::compile(&c.string(1).unwrap_or_default(), &flags)?;
    let chars: Vec<char> = s.chars().collect();
    let untyped = |(a, b): (usize, usize)| {
        let s: String = chars[a..b].iter().collect();
        Sequence::from(Atomic::UntypedAtomic(s.into()))
    };
    let mut calls = Vec::new();
    let mut at = 0;
    for spans in re.find_spans(&s)? {
        let Some((start, end)) = spans[0] else { continue };
        let before: String = chars[at..start].iter().collect();
        at = end;
        let mut groups = XdmMap::new();
        for (n, span) in spans.iter().enumerate().skip(1) {
            if let Some(span) = span {
                groups.insert(group_key(&re, n), untyped(*span));
            }
        }
        let groups = Sequence::one(Item::from(groups));
        calls.push((f.clone(), vec![untyped((start, end)), groups], before));
    }
    let rest: String = chars[at..].iter().collect();
    Ok(Some(tasks::each(
        calls.into_iter(),
        String::new(),
        |out, before, value, ctx| {
            *out += &before;
            for item in value.iter() {
                *out += &ctx.item_string(item)?;
            }
            Ok(true)
        },
        move |out, _| Ok(tasks::Need::Done(native::text(&(out + &rest)))),
    )))
}

fn replace(c: &Call<'_, '_, '_>) -> Result<Sequence> {
    let s = c.string(0).unwrap_or_default();
    let flags = c.string(3).unwrap_or_default();
    let re = Regex::compile(&c.string(1).unwrap_or_default(), &flags)?;
    let text = c.string(2).unwrap_or_default();
    let parts = if flags.contains('q') {
        text.chars().map(Piece::Char).collect()
    } else {
        pieces(&text, &re)?
    };
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut at = 0;
    for spans in re.find_spans(&s)? {
        let Some((start, end)) = spans[0] else { continue };
        out.extend(&chars[at..start]);
        at = end;
        for p in &parts {
            match p {
                Piece::Char(c) => out.push(*c),
                Piece::Group(n) => {
                    if let Some(Some((a, b))) = spans.get(*n) {
                        out.extend(&chars[*a..*b]);
                    }
                }
            }
        }
    }
    out.extend(&chars[at..]);
    Ok(native::text(&out))
}
