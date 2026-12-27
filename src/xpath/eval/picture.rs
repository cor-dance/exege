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
    /// Digits over 9 are letters, in upper case if this is true.
    upper: bool,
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
            let value = b - b'0';
            out.push(match value {
                0..=9 => {
                    char::from_u32(self.zero.unwrap_or(48) + u32::from(value))
                        .unwrap()
                }
                _ if self.upper => char::from(b'A' + value - 10),
                _ => char::from(b'a' + value - 10),
            });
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

fn english(n: u64, ordinal: bool) -> String {
    const SMALL: [&str; 20] = [
        "zero",
        "one",
        "two",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
    ];
    const ORDINAL: [&str; 20] = [
        "zeroth",
        "first",
        "second",
        "third",
        "fourth",
        "fifth",
        "sixth",
        "seventh",
        "eighth",
        "ninth",
        "tenth",
        "eleventh",
        "twelfth",
        "thirteenth",
        "fourteenth",
        "fifteenth",
        "sixteenth",
        "seventeenth",
        "eighteenth",
        "nineteenth",
    ];
    const TENS: [&str; 10] = [
        "", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy",
        "eighty", "ninety",
    ];
    if n < 20 {
        return (if ordinal { ORDINAL } else { SMALL })[n as usize].into();
    }
    if n < 100 {
        let tens = TENS[(n / 10) as usize];
        if !n.is_multiple_of(10) {
            return format!("{tens}-{}", english(n % 10, ordinal));
        }
        return if ordinal {
            format!("{}ieth", tens.trim_end_matches('y'))
        } else {
            tens.into()
        };
    }
    let mut scale = 100;
    let mut unit = "hundred";
    for word in [
        "thousand",
        "million",
        "billion",
        "trillion",
        "quadrillion",
        "quintillion",
    ] {
        let next = if scale == 100 { 1000 } else { scale * 1000 };
        if n < next {
            break;
        }
        scale = next;
        unit = word;
    }
    let mut text = format!("{} {unit}", english(n / scale, false));
    if !n.is_multiple_of(scale) {
        text.push(' ');
        text.push_str(&english(n % scale, ordinal));
    } else if ordinal {
        text.push_str("th");
    }
    text
}

fn english_picture(value: u64, token: &str, ordinal: bool) -> String {
    let mut s = english(value, ordinal);
    if token == "W" {
        s.make_ascii_uppercase();
    }
    if token == "Ww" {
        let mut capital = true;
        s = s
            .chars()
            .map(|c| {
                let ch = if capital { c.to_ascii_uppercase() } else { c };
                capital = c == ' ' || c == '-';
                ch
            })
            .collect();
    }
    s
}

/// The digits of a decimal number in another radix, each added to `0`.
fn in_radix(raw: &str, radix: u32) -> String {
    let mut number: Vec<u32> =
        raw.bytes().map(|b| (b - b'0').into()).collect();
    let mut out = Vec::new();
    while !number.is_empty() {
        let mut rest = 0;
        for d in &mut number {
            let n = rest * 10 + *d;
            *d = n / radix;
            rest = n % radix;
        }
        out.push(char::from(b'0' + rest as u8));
        let zeros = number.iter().take_while(|d| **d == 0).count();
        number.drain(..zeros);
    }
    out.iter().rev().collect()
}

type Ranges = &'static [(u32, u32, u32)];

/// The first digit of each run of numbering symbols, with its value
/// and the length of the run. Unicode has gaps between some runs.
const SYMBOLS: &[(char, Ranges)] = &[
    (
        '\u{2460}',
        &[(0x24ea, 0, 1), (0x2460, 1, 20), (0x3251, 21, 15), (0x32b1, 36, 15)],
    ),
    ('\u{2474}', &[(0x2474, 1, 20)]),
    ('\u{2488}', &[(0x1f100, 0, 1), (0x2488, 1, 20)]),
    ('\u{2776}', &[(0x24ff, 0, 1), (0x2776, 1, 10), (0x24eb, 11, 10)]),
    ('\u{24f5}', &[(0x24f5, 1, 10)]),
    ('\u{2780}', &[(0x1f10b, 0, 1), (0x2780, 1, 10)]),
    ('\u{278a}', &[(0x1f10c, 0, 1), (0x278a, 1, 10)]),
    ('\u{3220}', &[(0x3220, 1, 10)]),
    ('\u{3280}', &[(0x3280, 1, 10)]),
    ('\u{10107}', &[(0x10107, 1, 10)]),
    ('\u{102e1}', &[(0x102e1, 1, 10)]),
    ('\u{10e60}', &[(0x10e60, 1, 10)]),
    ('\u{11052}', &[(0x11052, 1, 10)]),
    ('\u{111e1}', &[(0x111e1, 1, 10)]),
    ('\u{1d360}', &[(0x1d360, 1, 9)]),
    ('\u{1e8c7}', &[(0x1e8c7, 1, 9)]),
    ('\u{1f102}', &[(0x1f101, 0, 10)]),
];

/// The number `raw`, decimal digits without a sign, in the numbering
/// sequence `token` names other than decimal digits: words, letters,
/// Roman numerals or numbered symbols. `None` when the token names no
/// such sequence or the number is outside it, where §4.6.1 of the
/// functions specification asks for decimal digits.
pub(crate) fn sequence(
    raw: &str,
    token: &str,
    ordinal: bool,
) -> Option<String> {
    let n = raw.parse::<u64>().ok()?;
    if matches!(token, "w" | "W" | "Ww") {
        return Some(english_picture(n, token, ordinal));
    }
    let mut chars = token.chars();
    let first = chars.next().filter(|_| chars.next().is_none())?;
    let mut text = match first {
        'a' | 'A' if n > 0 => letters(n, false),
        'i' | 'I' if (1..=3999).contains(&n) => letters(n, true),
        '\u{3b1}' | '\u{391}' if n > 0 => {
            // Capital sigma has no final form.
            let size = if first == '\u{3b1}' { 25 } else { 24 };
            let (mut n, mut text) = (n, String::new());
            while n > 0 {
                n -= 1;
                let mut at = (n % size) as u32;
                if size == 24 && at >= 17 {
                    at += 1;
                }
                text.insert(0, char::from_u32(first as u32 + at)?);
                n /= size;
            }
            text
        }
        '\u{4e00}' if (1..=9999).contains(&n) => {
            const DIGITS: [char; 10] =
                ['零', '一', '二', '三', '四', '五', '六', '七', '八', '九'];
            let mut s = String::new();
            for (unit, sym) in [(1000, '千'), (100, '百'), (10, '十')] {
                let d = (n / unit) % 10;
                if d > 0 {
                    if d > 1 {
                        s.push(DIGITS[d as usize]);
                    }
                    s.push(sym);
                }
            }
            let ones = n % 10;
            if ones > 0 {
                s.push(DIGITS[ones as usize]);
            }
            s
        }
        _ => {
            let (_, runs) = SYMBOLS.iter().find(|(one, _)| *one == first)?;
            let n = u32::try_from(n).ok()?;
            let (base, from, _) = runs
                .iter()
                .find(|(_, from, len)| n >= *from && n - from < *len)?;
            char::from_u32(base + n - from)?.into()
        }
    };
    if matches!(token, "a" | "i") {
        text.make_ascii_lowercase();
    }
    Some(text)
}

/// Whether a sign stands before a radix, as in `+16^xx`.
fn radix_sign(token: &str) -> bool {
    token.split_once('^').is_some_and(|(r, t)| {
        r.starts_with(['+', '-'])
            && r[1..].parse::<u32>().is_ok()
            && t.contains(['x', 'X'])
    })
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
    // `o(-e)` names a form of the word, which English does not have.
    let plain = match (modifier.find('('), modifier.rfind(')')) {
        (Some(a @ 1), Some(b)) if b > a + 1 && !ctx.static_ctx.xpath31 => {
            format!("{}{}", &modifier[..a], &modifier[b + 1..])
        }
        _ => modifier.to_string(),
    };
    let modifier = plain.as_str();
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
    let words =
        matches!(token, "w" | "W" | "Ww") && raw.parse::<u64>().is_ok();
    if radix_sign(token) && !ctx.static_ctx.xpath31 {
        return Err(invalid());
    }
    let digits =
        token.chars().any(|c| crate::xpath::regex::zero_digit(c).is_some());
    let radix = token
        .split_once('^')
        .filter(|(r, t)| !r.starts_with('0') && t.contains(['x', 'X']))
        .filter(|(r, _)| r.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|(r, t)| Some((r.parse::<u32>().ok()?, t)))
        .filter(|(r, _)| !ctx.static_ctx.xpath31 && (2..=36).contains(r));
    let lang = args
        .get(2)
        .filter(|a| !a.is_empty())
        .map(|a| opt_string(a, ctx))
        .transpose()?;
    let mut out = if let Some((radix, token)) = radix {
        let mixed = token.contains('x') && token.contains('X');
        if mixed || token.contains(|c: char| c.is_ascii_digit()) {
            return Err(invalid());
        }
        let mut d = Digits::parse(&token.replace(['x', 'X'], "0"), false)?;
        d.upper = token.contains('X');
        let raw = in_radix(raw, radix);
        d.render(&format!("{raw:0>width$}", width = d.mandatory), false)
    } else if digits {
        let d = Digits::parse(token, false)?;
        d.render(&format!("{raw:0>width$}", width = d.mandatory), false)
    } else if words && modifier.starts_with('o') {
        let base = lang
            .as_deref()
            .and_then(|l| l.split('-').next())
            .unwrap_or("en")
            .to_ascii_lowercase();
        let word = match (base.as_str(), raw) {
            ("de", "1") => {
                if plain.contains("er") || picture.contains("-er") {
                    Some("erster")
                } else {
                    Some("erste")
                }
            }
            ("fr", "2") => Some("deuxième"),
            ("it", "5") => {
                if picture.contains("-a") {
                    Some("quinta")
                } else {
                    Some("quinto")
                }
            }
            _ => None,
        };
        if let Some(w) = word {
            match token {
                "W" => w.to_uppercase(),
                "Ww" => {
                    let mut c = w.chars();
                    c.next().map_or_else(String::new, |f| {
                        f.to_uppercase().chain(c).collect()
                    })
                }
                _ => w.to_string(),
            }
        } else {
            sequence(raw, token, true).unwrap_or_else(|| raw.into())
        }
    } else {
        sequence(raw, token, modifier.starts_with('o'))
            .unwrap_or_else(|| raw.into())
    };
    if !words && modifier.starts_with('o') {
        out.push_str(ordinal_suffix(raw));
    }
    if text.starts_with('-') {
        out.insert(0, '-');
    }
    Ok(Sequence::from(Atomic::string(&out)))
}

pub(crate) fn ordinal_suffix(raw: &str) -> &'static str {
    if raw.ends_with("11") || raw.ends_with("12") || raw.ends_with("13") {
        "th"
    } else {
        match raw.as_bytes().last() {
            Some(b'1') => "st",
            Some(b'2') => "nd",
            Some(b'3') => "rd",
            _ => "th",
        }
    }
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

// Week one starts on the Monday of the first Thursday. ISO week
// years can start in December. Month numbering restarts in the new
// month, with any days before week one counted in the previous month.
// In XPath 3.1 those days count from the month of the date itself.
fn iso_component(dt: &exi::DateTime, key: char, xpath31: bool) -> Result<u64> {
    use crate::xdm::atomic::{civil_from_days, days_from_civil};
    let day = days_from_civil(dt.year, dt.month, dt.day);
    let weekday = (day + 3).rem_euclid(7) + 1;
    if key == 'F' {
        return Ok(weekday as u64);
    }
    let thursday = day + 4 - weekday;
    let (year, month, _) = civil_from_days(thursday)?;
    let start = if key == 'W' {
        days_from_civil(year, 1, 1)
    } else if xpath31 {
        days_from_civil(year, month, 1)
            .min(days_from_civil(dt.year, dt.month, 1))
    } else {
        days_from_civil(year, month, 1)
    };
    Ok(((thursday - start) / 7 + 1) as u64)
}

/// Zones without a name of their own have one such as `+03`.
fn is_zone_name(name: &str) -> bool {
    name.bytes().all(|b| b.is_ascii_alphabetic())
}

fn zone_picture(
    offset: Option<i16>,
    key: char,
    token: &str,
) -> Result<String> {
    let Some(offset) = offset else {
        return Ok(if token == "Z" { "J" } else { "" }.into());
    };
    let hours = offset.unsigned_abs() / 60;
    let minutes = offset.unsigned_abs() % 60;
    if token == "Z" && minutes == 0 && hours <= 12 {
        let letters =
            if offset < 0 { b"ZNOPQRSTUVWXY" } else { b"ZABCDEFGHIKLM" };
        return Ok(char::from(letters[hours as usize]).to_string());
    }
    if offset == 0 && token.ends_with('t') {
        return Ok("Z".into());
    }
    let token = match token.strip_suffix('t').unwrap_or(token) {
        "" | "Z" | "N" | "n" | "Nn" => "01:01",
        t => t,
    };
    let digits = Digits::parse(token, false).map_err(|_| date_error())?;
    let width = match digits.total {
        1 | 2 => digits.total,
        3 | 4 => digits.total - 2,
        _ => return Err(date_error()),
    };
    let sep = match digits.separators.as_slice() {
        [] if digits.total <= 2 && minutes == 0 => None,
        [] if digits.total <= 2 => Some(":".to_string()),
        [] => Some(String::new()),
        [(pos, c)] if *pos == width => Some(c.to_string()),
        _ => return Err(date_error()),
    };
    let prefix = if key == 'z' { "GMT" } else { "" };
    let sign = if offset < 0 { '-' } else { '+' };
    let mut text = format!("{prefix}{sign}{hours:0width$}");
    if let Some(sep) = sep {
        text.push_str(&sep);
        text.push_str(&format!("{minutes:02}"));
    }
    let zero = digits.zero.unwrap_or(48);
    Ok(text
        .chars()
        .map(|ch| {
            if ch.is_ascii_digit() {
                char::from_u32(zero + ch as u32 - 48).unwrap()
            } else {
                ch
            }
        })
        .collect())
}

fn component(
    dt: &exi::DateTime,
    marker: &str,
    zone: Option<&str>,
    xpath31: bool,
    german: bool,
    iso_cal: bool,
) -> Result<String> {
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
    let ordinal = token.ends_with('o');
    let token = token.strip_suffix('o').unwrap_or(token);
    let value = match key {
        'Y' if dt.year <= 0 && !iso_cal && !xpath31 => (1 - dt.year) as u64,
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
        'Z' if token == "N" && zone.is_some_and(is_zone_name) => {
            return Ok(zone.unwrap_or_default().into());
        }
        'E' | 'C' => {
            let name = match key {
                'E' if dt.year > 0 => "AD",
                'E' => "BC",
                _ => "ISO",
            };
            return Ok(match token {
                "n" => name.to_ascii_lowercase(),
                "Nn" => format!("{}{}", &name[..1], name[1..].to_lowercase()),
                _ => name.into(),
            });
        }
        'Z' | 'z' => return zone_picture(dt.tz_minutes, key, token),
        'F' | 'w' | 'W' => iso_component(dt, key, xpath31)?,
        'f' => 0,
        _ => return Err(date_error()),
    };
    if key != 'f' && matches!(token, "w" | "W" | "Ww") {
        let text = english_picture(value, token, ordinal);
        return Ok(format!("{text:<min$}"));
    }
    if matches!(token, "N" | "n" | "Nn") && matches!(key, 'F' | 'M') {
        let names: &[&str] = match (german, key) {
            (true, 'F') => &[
                "Montag",
                "Dienstag",
                "Mittwoch",
                "Donnerstag",
                "Freitag",
                "Samstag",
                "Sonntag",
            ],
            (true, _) => &[
                "Januar",
                "Februar",
                "März",
                "April",
                "Mai",
                "Juni",
                "Juli",
                "August",
                "September",
                "Oktober",
                "November",
                "Dezember",
            ],
            (false, 'F') => &[
                "Monday",
                "Tuesday",
                "Wednesday",
                "Thursday",
                "Friday",
                "Saturday",
                "Sunday",
            ],
            (false, _) => &[
                "January",
                "February",
                "March",
                "April",
                "May",
                "June",
                "July",
                "August",
                "September",
                "October",
                "November",
                "December",
            ],
        };
        let mut text = names
            .get(value.wrapping_sub(1) as usize)
            .ok_or_else(date_error)?
            .to_string();
        if let Some(width) = max {
            let cap = if german && key == 'F' { 2 } else { 3 };
            let n = width.min(cap);
            if text.chars().count() > n {
                text = text.chars().take(n).collect();
            }
        }
        match token {
            "N" => text = text.to_uppercase(),
            "n" => text = text.to_lowercase(),
            _ => (),
        }
        return Ok(format!("{text:<min$}"));
    }
    if matches!(token, "i" | "I" | "a" | "A") {
        let value = match max {
            Some(n) if key == 'Y' && n < 20 => value % 10u64.pow(n as u32),
            _ => value,
        };
        let roman = matches!(token, "i" | "I");
        let mut text = if value == 0 || (roman && value > 3999) {
            value.to_string()
        } else {
            letters(value, roman)
        };
        if matches!(token, "a" | "i") {
            text.make_ascii_lowercase();
        }
        return Ok(format!("{text:<min$}"));
    }
    let token = match (key, token) {
        ('m' | 's', "") => "01",
        (_, "") => "1",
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
    let mut out = d.render(&text, frac);
    if ordinal {
        out.push_str(ordinal_suffix(&text));
    }
    Ok(out)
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
    let mut dt = timezone::read(&args[0], expected, ctx)?;
    for arg in &args[1..] {
        if !arg.is_empty()
            && !matches!(
                single_atomic(arg, ctx)?,
                Atomic::String(_)
                    | Atomic::DerivedString(_, _)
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
    // In a known place, a time is that of its clocks.
    let mut zone = None;
    if let Some(place) = args.get(4).filter(|p| !p.is_empty()) {
        let place = opt_string(place, ctx)?;
        if dt.tz_minutes.is_some() && dt.kind == DateTimeKind::DateTime {
            let at = datetime_to_utc_nanos(&dt).div_euclid(1_000_000_000);
            if let Some((offset, name)) = library::zone(&place, at as i64) {
                dt = timezone::moved(&dt, (offset / 60) as i16)?;
                zone = Some(name);
            }
        }
    }
    let picture = opt_string(&args[1], ctx)?;
    let mut out = String::new();
    let mut german = false;
    if let Some(lang) = args.get(2).filter(|s| !s.is_empty()) {
        let language = opt_string(lang, ctx)?;
        let primary = language.split('-').next().unwrap_or("");
        if primary.eq_ignore_ascii_case("de") {
            german = true;
        } else if !primary.eq_ignore_ascii_case("en") {
            out.push_str("[Language: en]");
        }
    }
    let mut iso_cal = false;
    if let Some(calendar) = args.get(3).filter(|v| !v.is_empty()) {
        let calendar = opt_string(calendar, ctx)?;
        let name = calendar.strip_prefix("Q{}").unwrap_or(&calendar);
        match name {
            "AD" => (),
            "ISO" => iso_cal = true,
            "AH" | "AME" | "AM" | "AP" | "AS" | "BE" | "CB" | "CE" | "CL"
            | "CS" | "EE" | "FE" | "JE" | "KE" | "KY" | "ME" | "MS" | "NS"
            | "OS" | "RS" | "SE" | "SH" | "SS" | "TE" | "VE" | "VS" => {
                out.push_str("[Calendar: AD]")
            }
            _ => {
                let calendar =
                    ctx.static_ctx.eqname(name, "").ok_or_else(date_error)?;
                if calendar.uri().is_empty() {
                    return Err(date_error());
                }
                out.push_str("[Calendar: AD]");
            }
        }
    }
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
            out.push_str(&component(
                &dt,
                marker,
                zone.as_deref(),
                ctx.static_ctx.xpath31,
                german,
                iso_cal,
            )?);
            rest = next;
        }
    }
    out.push_str(rest);
    Ok(Sequence::from(Atomic::string(&out)))
}
