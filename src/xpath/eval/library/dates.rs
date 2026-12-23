// Dates and times in parts (F&O 4.0 §9.3 and §9.9).
use super::native::Call;
use super::*;
use crate::xdm::atomic::days_in_month;
#[cfg(all(feature = "std", unix))]
use crate::xdm::atomic::{civil_from_days, days_from_civil};

const FIELDS: [&str; 7] =
    ["year", "month", "day", "hours", "minutes", "seconds", "timezone"];

pub(super) fn call(name: &str, c: &Call<'_, '_, '_>) -> Result<Sequence> {
    match name {
        "seconds" => {
            let Some(a) = c.atomic(0) else { return Ok(Sequence::empty()) };
            let nanos = numeric::nanos(a)?;
            Duration::from_signed_nanos(DurationKind::DayTime, nanos)
                .map(|d| Sequence::from(Atomic::Duration(d)))
        }
        "days-in-month" => Ok(match c.atomic(0) {
            Some(Atomic::DateTime(dt)) => {
                native::number(days_in_month(dt.year, dt.month) as usize)
            }
            _ => Sequence::empty(),
        }),
        "parts-of-dateTime" => match c.atomic(0) {
            Some(Atomic::DateTime(dt)) => parts(dt, c),
            _ => Ok(Sequence::empty()),
        },
        "build-dateTime" => match c.vals[0].first() {
            Some(Item::Map(m)) => build(m),
            _ => Ok(Sequence::empty()),
        },
        _ => civil(c),
    }
}

fn parts(dt: &exi::DateTime, c: &Call<'_, '_, '_>) -> Result<Sequence> {
    use DateTimeKind::*;
    let int = |has: bool, n: i64| {
        if has {
            Sequence::from(Atomic::integer(n))
        } else {
            Sequence::empty()
        }
    };
    let k = dt.kind;
    let time = matches!(k, DateTime | Time);
    let date = matches!(k, DateTime | Date);
    let seconds = if time {
        let mut s = dt.second.to_string();
        if let Some((n, width)) = dt.fraction {
            s += &format!(".{n:0width$}", width = usize::from(width));
        }
        Sequence::from(Atomic::Decimal(crate::xdm::DecimalValue::parse(&s)?))
    } else {
        Sequence::empty()
    };
    let _ = c;
    let zone = match dt.tz_minutes {
        Some(m) => timezone::offset(m)?,
        None => Sequence::empty(),
    };
    let values = [
        int(date || matches!(k, GYear | GYearMonth), dt.year),
        int(
            date || matches!(k, GYearMonth | GMonth | GMonthDay),
            dt.month.into(),
        ),
        int(date || matches!(k, GDay | GMonthDay), dt.day.into()),
        int(time, dt.hour.into()),
        int(time, dt.minute.into()),
        seconds,
        zone,
    ];
    Ok(Sequence::one(record(
        "dateTime-record",
        FIELDS.into_iter().zip(values),
    )))
}

fn build(m: &XdmMap) -> Result<Sequence> {
    let field = |i: usize| {
        m.get(&Atomic::string(FIELDS[i]))
            .and_then(Sequence::first)
            .and_then(Item::as_atomic)
    };
    let zone = match field(6) {
        Some(Atomic::Duration(d)) => {
            let minutes = d.seconds / 60;
            if d.seconds > 14 * 3600
                || d.seconds % 60 != 0
                || d.fraction.is_some()
            {
                return Err(Error::new(
                    ErrorCode::Fodt0003,
                    "invalid timezone",
                ));
            }
            let sign = if d.negative { '-' } else { '+' };
            format!("{sign}{:02}:{:02}", minutes / 60, minutes % 60)
        }
        _ => String::new(),
    };
    let bad = || Error::new(ErrorCode::Forg0001, "a value out of range");
    let two = |i: usize| -> Result<String> {
        let s = field(i).map(Atomic::to_xpath_string).unwrap_or_default();
        if s.starts_with('-') || s.len() > 2 {
            return Err(bad());
        }
        Ok(format!("{s:0>2}"))
    };
    let year = || {
        let s = field(0).map(Atomic::to_xpath_string).unwrap_or_default();
        match s.strip_prefix('-') {
            Some(s) => format!("-{s:0>4}"),
            None => format!("{s:0>4}"),
        }
    };
    let time = || -> Result<String> {
        let s = field(5).map(Atomic::to_xpath_string).unwrap_or_default();
        let whole = s.split('.').next().unwrap_or_default().len();
        if s.starts_with('-') || whole > 2 || two(3)? == "24" {
            return Err(bad());
        }
        let zero = if whole < 2 { "0" } else { "" };
        Ok(format!("{}:{}:{zero}{s}", two(3)?, two(4)?))
    };
    let has: String =
        (0..6).map(|i| if field(i).is_some() { '1' } else { '0' }).collect();
    let (kind, text) = match &*has {
        "111111" => (
            DateTimeKind::DateTime,
            format!("{}-{}-{}T{}", year(), two(1)?, two(2)?, time()?),
        ),
        "111000" => {
            (DateTimeKind::Date, format!("{}-{}-{}", year(), two(1)?, two(2)?))
        }
        "100000" => (DateTimeKind::GYear, year()),
        "110000" => {
            (DateTimeKind::GYearMonth, format!("{}-{}", year(), two(1)?))
        }
        "010000" => (DateTimeKind::GMonth, format!("--{}", two(1)?)),
        "011000" => {
            (DateTimeKind::GMonthDay, format!("--{}-{}", two(1)?, two(2)?))
        }
        "001000" => (DateTimeKind::GDay, format!("---{}", two(2)?)),
        "000111" => (DateTimeKind::Time, time()?),
        _ => {
            return Err(Error::new(
                ErrorCode::Fodt0005,
                "these components make no date or time",
            ));
        }
    };
    let dt =
        parse_date_time(kind, &format!("{text}{zone}")).map_err(|_| bad())?;
    Ok(Sequence::from(Atomic::DateTime(dt)))
}

fn civil(c: &Call<'_, '_, '_>) -> Result<Sequence> {
    let Some(Atomic::DateTime(dt)) = c.atomic(0) else {
        return Ok(Sequence::empty());
    };
    // Without a default place, times are in the implicit timezone.
    let Some(place) = c.string(1) else { return timezone::offset(0) };
    let nanos = datetime_to_utc_nanos(dt);
    let seconds = nanos.div_euclid(1_000_000_000) as i64;
    let (offset, _) = zone(&place, seconds).ok_or_else(|| {
        Error::new(
            ErrorCode::Fodt0004,
            format!("no timezone information for '{place}'"),
        )
    })?;
    timezone::offset((offset / 60) as i16)
}

/// The offset in seconds and the zone name, such as `CEST`, of a place
/// in the system's IANA database.
#[cfg(all(feature = "std", unix))]
pub(in crate::xpath::eval) fn zone(
    place: &str,
    at: i64,
) -> Option<(i32, String)> {
    let plain = |s: &str| {
        !s.is_empty()
            && s.bytes().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+')
            })
    };
    if !place.split('/').all(plain) {
        return None;
    }
    let path = std::path::Path::new("/usr/share/zoneinfo").join(place);
    let data = std::fs::read(path).ok()?;
    tzif(&data, at)
}

#[cfg(not(all(feature = "std", unix)))]
pub(in crate::xpath::eval) fn zone(_: &str, _: i64) -> Option<(i32, String)> {
    None
}

/// Finds the offset at a time in a compiled zone file (RFC 8536).
#[cfg(all(feature = "std", unix))]
fn tzif(data: &[u8], at: i64) -> Option<(i32, String)> {
    let int = |i: usize| {
        let b = data.get(i..i + 4)?;
        Some(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    };
    let count = |start: usize, i: usize| {
        int(start + 20 + 4 * i).and_then(|n| usize::try_from(n).ok())
    };
    if data.get(..4)? != b"TZif" || *data.get(4)? < b'2' {
        return None;
    }
    // Skip the first block, which has 32-bit times.
    let n: Vec<usize> = (0..6).map(|i| count(0, i)).collect::<Option<_>>()?;
    let start = 44 + n[3] * 5 + n[4] * 6 + n[5] + n[2] * 8 + n[1] + n[0];
    let n: Vec<usize> =
        (0..6).map(|i| count(start, i)).collect::<Option<_>>()?;
    let times = start + 44;
    let kinds = times + n[3] * 8;
    let types = kinds + n[3];
    let end = types + n[4] * 6 + n[5] + n[2] * 12 + n[1] + n[0];
    let time = |i: usize| {
        let b = data.get(times + i * 8..times + i * 8 + 8)?;
        Some(i64::from_be_bytes(b.try_into().ok()?))
    };
    let mut kind = 0;
    let mut after = true;
    for i in 0..n[3] {
        if time(i)? > at {
            after = false;
            break;
        }
        kind = usize::from(*data.get(kinds + i)?);
    }
    if after {
        let rule = core::str::from_utf8(data.get(end..)?).ok()?;
        if let Some(offset) = posix(rule.trim_matches('\n'), at) {
            return Some(offset);
        }
    }
    let from =
        types + n[4] * 6 + usize::from(*data.get(types + kind * 6 + 5)?);
    let name = data.get(from..)?.split(|b| *b == 0).next()?;
    let name = core::str::from_utf8(name).ok()?.to_string();
    Some((int(types + kind * 6)?, name))
}

/// The offset by a POSIX rule such as `CET-1CEST,M3.5.0,M10.5.0/3`.
#[cfg(all(feature = "std", unix))]
fn posix(rule: &str, at: i64) -> Option<(i32, String)> {
    fn name(s: &str) -> Option<(&str, &str)> {
        if let Some(rest) = s.strip_prefix('<') {
            return rest.split_once('>');
        }
        let end = s.find(|c: char| !c.is_ascii_alphabetic());
        Some(s.split_at(end.unwrap_or(s.len())))
    }
    /// Reads `[+-]hh[:mm[:ss]]` as seconds.
    fn clock(s: &str) -> Option<(i64, &str)> {
        let end = s
            .find(|c: char| !matches!(c, '0'..='9' | ':' | '+' | '-'))
            .unwrap_or(s.len());
        let (text, rest) = s.split_at(end);
        let sign = if text.starts_with('-') { -1 } else { 1 };
        let mut total = 0;
        let mut unit = 3600;
        for part in text.trim_start_matches(['+', '-']).split(':') {
            total += part.parse::<i64>().ok()? * unit;
            unit /= 60;
        }
        Some((sign * total, rest))
    }
    let (usual, rest) = name(rule)?;
    let (standard, rest) = clock(rest)?;
    let standard = -standard;
    if rest.is_empty() {
        return Some((standard as i32, usual.into()));
    }
    let (other, rest) = name(rest)?;
    let (summer, rest) = if rest.starts_with(',') {
        (standard + 3600, rest)
    } else {
        let (s, rest) = clock(rest)?;
        (-s, rest)
    };
    let (year, ..) =
        civil_from_days(i128::from((at + standard).div_euclid(86400))).ok()?;
    // The second of the year's change, in local time.
    let change = |rule: &str| -> Option<i64> {
        let (day, time) = rule.split_once('/').unwrap_or((rule, "2"));
        let time = clock(time)?.0;
        let start = days_from_civil(year, 1, 1) as i64;
        let day = if let Some(m) = day.strip_prefix('M') {
            let mut p = m.split('.').map(str::parse::<i64>);
            let (m, w, d) =
                (p.next()?.ok()?, p.next()?.ok()?, p.next()?.ok()?);
            let first = days_from_civil(year, m as u8, 1) as i64;
            let weekday = (first + 4).rem_euclid(7);
            let mut day = first + (d - weekday).rem_euclid(7) + (w - 1) * 7;
            let len = i64::from(days_in_month(year, m as u8));
            while day >= first + len {
                day -= 7;
            }
            day
        } else if let Some(j) = day.strip_prefix('J') {
            let n: i64 = j.parse().ok()?;
            let leap = days_in_month(year, 2) == 29 && n > 59;
            start + n - 1 + i64::from(leap)
        } else {
            start + day.parse::<i64>().ok()?
        };
        Some(day * 86400 + time)
    };
    let mut rules = rest.trim_start_matches(',').split(',');
    let begin = change(rules.next()?)? - standard;
    let end = change(rules.next()?)? - summer;
    let in_summer = if begin < end {
        (begin..end).contains(&at)
    } else {
        !(end..begin).contains(&at)
    };
    Some(match in_summer {
        true => (summer as i32, other.into()),
        false => (standard as i32, usual.into()),
    })
}
