// F&O integer and date/time pictures. Decimal digits share one family
// within a presentation token.
pub(super) mod number;
use super::*;

fn invalid() -> Error {
    Error::new(ErrorCode::Fodf1310, "invalid integer picture")
}
fn date_error() -> Error {
    Error::new(ErrorCode::Fofd1340, "invalid date/time picture")
}

#[derive(Default)]
struct Digits {
    zero: Option<u32>,
    mandatory: usize,
    total: usize,
    separators: Vec<(usize, char)>,
}

impl Digits {
    fn parse(token: &str, frac: bool) -> Result<Self> {
        let d = Self::number_part(token, frac)?;
        if d.mandatory == 0 {
            return Err(invalid());
        }
        Ok(d)
    }

    fn number_part(token: &str, frac: bool) -> Result<Self> {
        let mut d = Self::default();
        let mut optional = false;
        let mut separator = true;
        for ch in token.chars() {
            if ch == '#' {
                if !frac && d.mandatory > 0 {
                    return Err(invalid());
                }
                optional = true;
            } else if let Some(z) = crate::xpath::regex::zero_digit(ch) {
                if (frac && optional) || d.zero.is_some_and(|prev| prev != z) {
                    return Err(invalid());
                }
                d.zero = Some(z);
                d.mandatory += 1;
            } else {
                if separator || ch.is_alphanumeric() {
                    return Err(invalid());
                }
                d.separators.push((d.total, ch));
                separator = true;
                continue;
            }
            d.total += 1;
            separator = false;
        }
        if separator && !token.is_empty() {
            return Err(invalid());
        }
        Ok(d)
    }

    fn render(&self, text: &str, frac: bool) -> String {
        let mut out = String::new();
        let mut sep = self.separators.iter().copied().peekable();
        let repeat = self.separators.last().and_then(|&(last, c)| {
            let step = self.total - last;
            let regular = self.separators.iter().rev().enumerate().all(
                |(i, &(at, s))| s == c && self.total - at == (i + 1) * step,
            );
            (regular && self.separators[0].0 <= step && !frac)
                .then_some((step, c))
        });
        for (i, b) in text.bytes().enumerate() {
            if let Some((step, c)) = repeat {
                if i > 0 && (text.len() - i).is_multiple_of(step) {
                    out.push(c);
                }
            } else {
                let at = if frac {
                    Some(i)
                } else {
                    (self.total + i).checked_sub(text.len())
                };
                if let Some(at) = at {
                    while sep.peek().is_some_and(|(j, _)| *j < at) {
                        sep.next();
                    }
                    if i > 0 && sep.peek().is_some_and(|(j, _)| *j == at) {
                        out.push(sep.next().unwrap().1);
                    }
                }
            }
            out.push(
                char::from_u32(self.zero.unwrap_or(48) + u32::from(b - b'0'))
                    .unwrap(),
            );
        }
        out
    }
}

fn letters(mut n: u64, roman: bool) -> String {
    let mut s = String::new();
    if roman {
        for (value, token) in [
            (1000, "M"),
            (900, "CM"),
            (500, "D"),
            (400, "CD"),
            (100, "C"),
            (90, "XC"),
            (50, "L"),
            (40, "XL"),
            (10, "X"),
            (9, "IX"),
            (5, "V"),
            (4, "IV"),
            (1, "I"),
        ] {
            while n >= value {
                s.push_str(token);
                n -= value;
            }
        }
    } else {
        while n > 0 {
            n -= 1;
            s.insert(0, (b'A' + (n % 26) as u8) as char);
            n /= 26;
        }
    }
    s
}

pub(super) fn integer(
    args: &[Sequence],
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    if args[0].is_empty() {
        return Ok(Sequence::from(Atomic::string("")));
    }
    let Atomic::Integer(n) = single_atomic(&args[0], ctx)? else {
        return Err(Error::new(ErrorCode::Xpty0004, "expected integer"));
    };
    let picture = opt_string(&args[1], ctx)?;
    let (token, modifier) = picture.rsplit_once(';').unwrap_or((&picture, ""));
    if token.is_empty()
        || !matches!(
            modifier,
            "" | "o" | "c" | "a" | "t" | "oa" | "ot" | "ca" | "ct"
        )
    {
        return Err(invalid());
    }
    let text = n.to_string();
    let raw = text.trim_start_matches('-');
    let mut out =
        if token.chars().any(|c| crate::xpath::regex::zero_digit(c).is_some())
        {
            let d = Digits::parse(token, false)?;
            d.render(&format!("{raw:0>width$}", width = d.mandatory), false)
        } else if matches!(token, "a" | "A" | "i" | "I") && raw != "0" {
            let roman = matches!(token, "i" | "I");
            let mut s = match raw.parse::<u64>() {
                Ok(v) if !roman || v <= 3999 => letters(v, roman),
                _ => raw.into(),
            };
            if matches!(token, "a" | "i") {
                s.make_ascii_lowercase();
            }
            s
        } else {
            raw.into()
        };
    if modifier.starts_with('o') {
        let suffix = if raw.ends_with("11")
            || raw.ends_with("12")
            || raw.ends_with("13")
        {
            "th"
        } else {
            match raw.as_bytes().last() {
                Some(b'1') => "st",
                Some(b'2') => "nd",
                Some(b'3') => "rd",
                _ => "th",
            }
        };
        out.push_str(suffix);
    }
    if text.starts_with('-') {
        out.insert(0, '-');
    }
    Ok(Sequence::from(Atomic::string(&out)))
}

fn width(text: &str) -> Result<Option<usize>> {
    if text == "*" {
        return Ok(None);
    }
    let n = text.parse::<usize>().map_err(|_| date_error())?;
    if n == 0 {
        return Err(date_error());
    }
    if n > 1000000 {
        return Err(Error::new(
            ErrorCode::LimitExceeded,
            "picture width exceeds one million digits",
        ));
    }
    Ok(Some(n))
}

fn component(dt: &exi::DateTime, marker: &str) -> Result<String> {
    let marker: String =
        marker.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let mut chars = marker.chars();
    let key = chars.next().ok_or_else(date_error)?;
    let (token, min, max) =
        if let Some((token, w)) = chars.as_str().rsplit_once(',') {
            let (a, b) = w.split_once('-').unwrap_or((w, "*"));
            let min = width(a)?.unwrap_or(1);
            let max = width(b)?;
            if max.is_some_and(|v| v < min) {
                return Err(date_error());
            }
            (token, min, max)
        } else {
            (chars.as_str(), 1, None)
        };
    if (dt.kind == DateTimeKind::Time && "YMDdFWwE".contains(key))
        || (dt.kind == DateTimeKind::Date && "HhPmsf".contains(key))
    {
        return Err(Error::new(
            ErrorCode::Fofd1350,
            "missing date/time component",
        ));
    }
    let value = match key {
        'Y' => dt.year.unsigned_abs(),
        'M' => dt.month.into(),
        'D' => dt.day.into(),
        'd' => {
            use crate::xdm::atomic::days_from_civil;
            (days_from_civil(dt.year, dt.month, dt.day)
                - days_from_civil(dt.year, 1, 1)
                + 1) as u64
        }
        'H' => dt.hour.into(),
        'h' => ((dt.hour + 11) % 12 + 1).into(),
        'm' => dt.minute.into(),
        's' => dt.second.into(),
        'P' => {
            let label = if dt.hour < 12 { "am" } else { "pm" };
            return Ok(match token {
                "N" => label.to_ascii_uppercase(),
                "Nn" => if dt.hour < 12 { "Am" } else { "Pm" }.into(),
                _ => label.into(),
            });
        }
        'Z' | 'z' => {
            let Some(offset) = dt.tz_minutes else {
                return Ok(String::new());
            };
            let prefix = if key == 'z' { "GMT" } else { "" };
            let sign = if offset < 0 { '-' } else { '+' };
            return Ok(format!(
                "{prefix}{sign}{:02}:{:02}",
                offset.unsigned_abs() / 60,
                offset.unsigned_abs() % 60
            ));
        }
        'f' => 0,
        _ => return Err(date_error()),
    };
    let token = match (key, token) {
        ('m' | 's', "") => "01",
        (_, "" | "i") => "1",
        _ => token,
    };
    let frac = key == 'f';
    let d = Digits::parse(token, frac).map_err(|_| date_error())?;
    let min = min.max(d.mandatory);
    let max = max
        .or_else(|| (d.total > 1).then_some(d.total))
        .unwrap_or(usize::MAX)
        .max(min);
    let mut text = if frac {
        let (v, places) = dt.fraction.unwrap_or((0, 1));
        let mut s = format!("{v:0width$}", width = places as usize);
        s.truncate(max);
        while s.len() > min && s.ends_with('0') {
            s.pop();
        }
        format!("{s:0<min$}")
    } else {
        format!("{value:0min$}")
    };
    if key == 'Y' && text.len() > max {
        text.drain(..text.len() - max);
    }
    Ok(d.render(&text, frac))
}

pub(super) fn date(
    local: &str,
    args: &[Sequence],
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    if args[0].is_empty() {
        return Ok(Sequence::empty());
    }
    let expected = match local {
        "format-date" => DateTimeKind::Date,
        "format-time" => DateTimeKind::Time,
        _ => DateTimeKind::DateTime,
    };
    let dt = timezone::read(&args[0], expected, ctx)?;
    for arg in &args[1..] {
        if !arg.is_empty()
            && !matches!(
                single_atomic(arg, ctx)?,
                Atomic::String(_)
                    | Atomic::UntypedAtomic(_)
                    | Atomic::AnyUri(_)
            )
        {
            return Err(Error::new(
                ErrorCode::Xpty0004,
                "expected string argument",
            ));
        }
    }
    let picture = opt_string(&args[1], ctx)?;
    let mut out = String::new();
    let mut rest = picture.as_str();
    while let Some(pos) = rest.find(['[', ']']) {
        out.push_str(&rest[..pos]);
        rest = &rest[pos..];
        if rest.starts_with("[[") || rest.starts_with("]]") {
            out.push(rest.as_bytes()[0] as char);
            rest = &rest[2..];
        } else {
            let (marker, next) = rest
                .strip_prefix('[')
                .and_then(|s| s.split_once(']'))
                .ok_or_else(date_error)?;
            out.push_str(&component(&dt, marker)?);
            rest = next;
        }
    }
    out.push_str(rest);
    Ok(Sequence::from(Atomic::string(&out)))
}
