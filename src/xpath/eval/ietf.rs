// F&O fn:parse-ietf-date. Both date orders share the XDM calendar
// checks.
use super::*;

fn field(s: &str) -> Option<(&str, &str)> {
    let (value, rest) = s.split_at(s.find([' ', '-'])?);
    let rest = rest.trim_start_matches(' ');
    Some((
        value,
        rest.strip_prefix('-').unwrap_or(rest).trim_start_matches(' '),
    ))
}

fn zone_name(s: &str) -> Option<&'static str> {
    Some(match s {
        "ut" | "utc" | "gmt" => "Z",
        "edt" => "-04:00",
        "est" | "cdt" => "-05:00",
        "cst" | "mdt" => "-06:00",
        "mst" | "pdt" => "-07:00",
        "pst" => "-08:00",
        _ => return None,
    })
}

fn zone(s: &str) -> Option<String> {
    if s.is_empty() {
        return Some("Z".into());
    }
    if let Some(offset) = zone_name(s) {
        return Some(offset.into());
    }
    let (sign, body) = s.split_at_checked(1)?;
    if !matches!(sign, "+" | "-") {
        return None;
    }
    let offset = if let Some((offset, comment)) = body.split_once('(') {
        zone_name(comment.strip_suffix(')')?.trim_matches(' '))?;
        offset.trim_end_matches(' ')
    } else {
        body
    };
    let (hour, minute) = if let Some(pair) = offset.split_once(':') {
        pair
    } else if offset.len() > 2 {
        offset.split_at(offset.len() - 2)
    } else {
        (offset, "")
    };
    if !(1..=2).contains(&hour.len())
        || !matches!(minute.len(), 0 | 2)
        || !hour.bytes().chain(minute.bytes()).all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some(format!("{sign}{hour:0>2}:{minute:0>2}"))
}

fn parse_fields(input: &str) -> Option<exi::DateTime> {
    if !input.is_ascii() {
        return None;
    }
    let normalized = normalize_space(input).to_ascii_lowercase();
    let mut s = normalized.as_str();
    if let Some((word, rest)) = s.split_once(' ') {
        let label = word.strip_suffix(',').unwrap_or(word);
        if matches!(
            label,
            "mon"
                | "monday"
                | "tue"
                | "tuesday"
                | "wed"
                | "wednesday"
                | "thu"
                | "thursday"
                | "fri"
                | "friday"
                | "sat"
                | "saturday"
                | "sun"
                | "sunday"
        ) {
            s = rest;
        }
    }
    let (first, rest) = field(s)?;
    let (day, month, year, time) =
        if first.starts_with(|c: char| c.is_ascii_digit()) {
            let (month, rest) = field(rest)?;
            let (year, time) = rest.split_once(' ')?;
            (first, month, year, time)
        } else {
            let (day, rest) = rest.split_once(' ')?;
            let (time, year) = rest.rsplit_once(' ')?;
            (day, first, year, time)
        };
    let months = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct",
        "nov", "dec",
    ];
    let month = months.iter().position(|m| *m == month)? + 1;
    if !(1..=2).contains(&day.len())
        || !matches!(year.len(), 2 | 4)
        || !year.bytes().chain(day.bytes()).all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let century = if year.len() == 2 { "19" } else { "" };
    let end = time
        .find(|c: char| !c.is_ascii_digit() && c != ':' && c != '.')
        .unwrap_or(time.len());
    let (clock, offset) = time.split_at(end);
    let offset = zone(offset.trim_start_matches(' '))?;
    let (hour, rest) = clock.split_once(':')?;
    if !(1..=2).contains(&hour.len())
        || !hour.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let (minute, second) = rest.split_once(':').unwrap_or((rest, "00"));
    let iso = format!(
        "{century}{year}-{month:02}-{day:0>2}T{hour:0>2}:{minute}:{second}{offset}"
    );
    parse_date_time(DateTimeKind::DateTime, &iso).ok()
}

pub(super) fn parse_date(
    arg: &Sequence,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    if arg.is_empty() {
        return Ok(Sequence::empty());
    }
    let atom = single_atomic(arg, ctx)?;
    let (Atomic::String(s)
    | Atomic::DerivedString(s, _)
    | Atomic::UntypedAtomic(s)) = atom
    else {
        return Err(Error::new(ErrorCode::Xpty0004, "expected string"));
    };
    let dt = parse_fields(&s)
        .ok_or_else(|| Error::new(ErrorCode::Forg0010, "invalid IETF date"))?;
    Ok(Sequence::from(Atomic::DateTime(dt)))
}
