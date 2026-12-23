// F&O 4.0 fn:format-number (§4.7).
//
// The picture is read with a decimal format (`DecimalFormat`): the
// default one, one named by the third argument, or one built from an
// options map (4.0). Pictures are checked by the rules of §4.7.3:
//
// | Rule | Error |
// |---|---|
// | At most two sub-pictures | FODF1310 |
// | At most one decimal separator, one exponent, one of `%` and `‰` | FODF1310 |
// | At least one digit or optional digit | FODF1310 |
// | No passive character between active ones | FODF1310 |
// | No grouping separator next to the decimal separator, at the end of the integer part, or next to another | FODF1310 |
// | No optional digit after a mandatory one in the integer part, nor before one in the fraction | FODF1310 |
// | An exponent is followed by digits only, and not used with `%` or `‰` | FODF1310 |
//
// The exponent separator only counts as one between active characters,
// so `#e` reads as a number with the suffix `e`.
use alloc::borrow::Cow;

use super::*;
use crate::xpath::DecimalFormat;

#[derive(Clone, Copy, PartialEq)]
enum Class {
    Mandatory,
    Optional,
    Decimal,
    Group,
    Exp,
    Passive,
}

struct Picture {
    prefix: String,
    suffix: String,
    /// Separators in the integer part, by digits to their right.
    int_groups: Vec<usize>,
    /// The step when integer grouping repeats.
    regular: Option<usize>,
    /// Separators in the fraction, by digits to their left.
    frac_groups: Vec<usize>,
    min_int: usize,
    min_frac: usize,
    max_frac: usize,
    exponent: usize,
    scale: usize,
    shift: usize,
}

/// The prefix or suffix as written, with `%` and `‰` replaced by
/// their renditions.
fn passive(chars: &[char], df: &DecimalFormat) -> String {
    let mut out = String::new();
    for &c in chars {
        if c == df.percent.ch {
            out.push_str(&df.percent.out);
        } else if c == df.per_mille.ch {
            out.push_str(&df.per_mille.out);
        } else {
            out.push(c);
        }
    }
    out
}

impl Picture {
    fn parse(s: &str, df: &DecimalFormat) -> Result<Self> {
        let chars: Vec<char> = s.chars().collect();
        let mut class: Vec<Class> = chars
            .iter()
            .map(|&c| {
                if df.digit_value(c).is_some() {
                    Class::Mandatory
                } else if c == df.digit {
                    Class::Optional
                } else if c == df.decimal_separator.ch {
                    Class::Decimal
                } else if c == df.grouping_separator.ch {
                    Class::Group
                } else if c == df.exponent_separator.ch {
                    Class::Exp
                } else {
                    Class::Passive
                }
            })
            .collect();
        let active = |k: &Class| !matches!(k, Class::Passive | Class::Exp);
        for i in 0..class.len() {
            if class[i] == Class::Exp
                && !(class[..i].iter().any(active)
                    && class[i + 1..].iter().any(active))
            {
                class[i] = Class::Passive;
            }
        }
        let (Some(start), Some(last)) = (
            class.iter().position(|k| *k != Class::Passive),
            class.iter().rposition(|k| *k != Class::Passive),
        ) else {
            return Err(invalid());
        };
        let end = last + 1;
        let body = &class[start..end];
        if body.contains(&Class::Passive) {
            return Err(invalid());
        }
        let (prefix, suffix) = (&chars[..start], &chars[end..]);
        let count =
            |m: char| prefix.iter().chain(suffix).filter(|&&c| c == m).count();
        let shift = match (count(df.percent.ch), count(df.per_mille.ch)) {
            (0, 0) => 0,
            (1, 0) => 2,
            (0, 1) => 3,
            _ => return Err(invalid()),
        };
        let (mantissa, exponent) =
            match body.iter().position(|k| *k == Class::Exp) {
                Some(e) => {
                    let exp = &body[e + 1..];
                    if shift != 0
                        || exp.is_empty()
                        || exp.iter().any(|k| *k != Class::Mandatory)
                    {
                        return Err(invalid());
                    }
                    (&body[..e], exp.len())
                }
                None => (body, 0),
            };
        let is_digit =
            |k: &Class| matches!(k, Class::Mandatory | Class::Optional);
        if !mantissa.iter().any(is_digit) {
            return Err(invalid());
        }
        let point = mantissa.iter().position(|k| *k == Class::Decimal);
        let (int, frac) = match point {
            Some(p) => (&mantissa[..p], &mantissa[p + 1..]),
            None => (mantissa, &[][..]),
        };
        if frac.contains(&Class::Decimal)
            || frac.first() == Some(&Class::Group)
            || int.last() == Some(&Class::Group)
            || mantissa.windows(2).any(|w| w == [Class::Group, Class::Group])
        {
            return Err(invalid());
        }
        let mut int_groups = Vec::new();
        let mut seen = 0;
        for k in int.iter().rev() {
            match k {
                Class::Group => int_groups.push(seen),
                _ => seen += 1,
            }
        }
        let int_total = seen;
        let mut after_mandatory = false;
        for k in int {
            match k {
                Class::Mandatory => after_mandatory = true,
                Class::Optional if after_mandatory => return Err(invalid()),
                _ => {}
            }
        }
        let mut frac_groups = Vec::new();
        let (mut max_frac, mut min_frac) = (0, 0);
        let mut optional = false;
        for k in frac {
            match k {
                Class::Group => frac_groups.push(max_frac),
                Class::Mandatory if optional => return Err(invalid()),
                Class::Mandatory => {
                    min_frac += 1;
                    max_frac += 1;
                }
                _ => {
                    optional = true;
                    max_frac += 1;
                }
            }
        }
        let mut min_int =
            int.iter().filter(|k| **k == Class::Mandatory).count();
        let regular = int_groups.iter().min().copied().filter(|&g| {
            int_groups.iter().all(|p| p % g == 0)
                && (1..)
                    .map(|k| k * g)
                    .take_while(|&p| p < int_total)
                    .all(|p| int_groups.contains(&p))
        });
        let scale = min_int;
        if min_int == 0 && max_frac == 0 {
            if exponent == 0 {
                min_int = 1;
            } else {
                max_frac = 1;
            }
        }
        if exponent > 0 && int_total > 0 {
            min_int = min_int.max(1);
        }
        if min_int == 0 && min_frac == 0 {
            min_frac = 1;
        }
        Ok(Self {
            prefix: passive(prefix, df),
            suffix: passive(suffix, df),
            int_groups,
            regular,
            frac_groups,
            min_int,
            min_frac,
            max_frac,
            exponent,
            scale,
            shift,
        })
    }

    fn render(&self, raw: &str, minus: bool, df: &DecimalFormat) -> String {
        let mut out = String::new();
        if minus {
            out.push_str(&df.minus_sign);
        }
        out.push_str(&self.prefix);
        if raw == "inf" {
            out.push_str(&df.infinity);
            out.push_str(&self.suffix);
            return out;
        }
        let mut point = raw.find('.').unwrap_or(raw.len()) + self.shift;
        let mut digits = raw.replace('.', "");
        let mut exp = 0;
        if self.exponent > 0 {
            if let Some(start) = digits.find(|c| c != '0') {
                exp = point as i64 - start as i64 - self.scale as i64;
                digits.drain(..start);
                point = self.scale;
            }
        }
        let kept = point + self.max_frac;
        let mut rounded = round_even(&digits, kept);
        point += rounded.len() - kept;
        let mut frac = rounded.split_off(point);
        let whole = rounded.trim_start_matches('0');
        let whole = format!("{whole:0>width$}", width = self.min_int);
        let n = whole.len();
        for (i, b) in whole.bytes().enumerate() {
            let left = n - i;
            let group = match self.regular {
                Some(g) => left.is_multiple_of(g),
                None => self.int_groups.contains(&left),
            };
            if i > 0 && group {
                out.push_str(&df.grouping_separator.out);
            }
            out.push(df.digit_char(b - b'0'));
        }
        while frac.len() > self.min_frac && frac.ends_with('0') {
            frac.pop();
        }
        if !frac.is_empty() {
            out.push_str(&df.decimal_separator.out);
            for (i, b) in frac.bytes().enumerate() {
                if i > 0 && self.frac_groups.contains(&i) {
                    out.push_str(&df.grouping_separator.out);
                }
                out.push(df.digit_char(b - b'0'));
            }
        }
        if self.exponent > 0 {
            out.push_str(&df.exponent_separator.out);
            if exp < 0 {
                out.push_str(&df.minus_sign);
            }
            let text = format!(
                "{:0width$}",
                exp.unsigned_abs(),
                width = self.exponent
            );
            for b in text.bytes() {
                out.push(df.digit_char(b - b'0'));
            }
        }
        out.push_str(&self.suffix);
        out
    }
}

fn round_even(digits: &str, kept: usize) -> String {
    if digits.len() <= kept {
        return format!("{digits:0<kept$}");
    }
    let (head, tail) = digits.split_at(kept);
    let mut out = head.to_string();
    let odd = head.as_bytes().last().is_some_and(|b| b % 2 == 1);
    let first = tail.as_bytes()[0];
    if first > b'5'
        || (first == b'5' && (odd || tail[1..].contains(|c| c != '0')))
    {
        while out.ends_with('9') {
            out.pop();
        }
        let Some(digit) = out.pop() else {
            return format!("1{:0<kept$}", "");
        };
        out.push((digit as u8 + 1) as char);
        while out.len() < kept {
            out.push('0');
        }
    }
    out
}

fn unknown(name: &str) -> Error {
    Error::new(ErrorCode::Fodf1280, format!("unknown decimal format {name:?}"))
}

/// Finds the decimal format named by `name`: an EQName, a lexical
/// QName resolved in the static context, or a local name in no
/// namespace.
fn named<'c>(
    name: &str,
    ctx: &'c DynamicContext<'_, '_>,
) -> Result<&'c DecimalFormat> {
    let name = name.trim();
    let qname =
        ctx.static_ctx.eqname(name, "").ok_or_else(|| unknown(name))?;
    ctx.static_ctx
        .find_decimal_format(Some(qname))
        .ok_or_else(|| unknown(name))
}

/// The decimal format the third argument selects.
fn format_for<'c>(
    arg: Option<&Sequence>,
    ctx: &'c DynamicContext<'_, '_>,
) -> Result<Cow<'c, DecimalFormat>> {
    let default = || match ctx.static_ctx.decimal_format(None) {
        Some(df) => Cow::Borrowed(df),
        None => Cow::Owned(DecimalFormat::new()),
    };
    let Some(arg) = arg.filter(|a| !a.is_empty()) else {
        return Ok(default());
    };
    let Some(Item::Map(options)) = arg.first().filter(|_| arg.len() == 1)
    else {
        return named(&single_atomic(arg, ctx)?.to_xpath_string(), ctx)
            .map(Cow::Borrowed);
    };
    let name =
        options.get(&Atomic::string("format-name")).filter(|v| !v.is_empty());
    let mut df = match name {
        Some(v) => match single_atomic(v, ctx)? {
            Atomic::QName(q) => {
                let q = q.as_name();
                let name = format!("Q{{{}}}{}", q.uri(), q.local_name());
                named(&name, ctx)?.clone()
            }
            name => named(&name.to_xpath_string(), ctx)?.clone(),
        },
        None => default().into_owned(),
    };
    for (key, value) in options.entries() {
        let key = key.to_xpath_string();
        if key != "format-name" {
            let value = single_atomic(value, ctx)?.to_xpath_string();
            df.set(&key, &value).map_err(|e| {
                Error::new(ErrorCode::Fodf1290, e.detail().to_string())
            })?;
        }
    }
    df.validate().map_err(|e| {
        Error::new(ErrorCode::Fodf1290, e.detail().to_string())
    })?;
    Ok(Cow::Owned(df))
}

/// The digits of a number near zero. Its shortest form may have one
/// digit, as `5e-324` does for 4.94e-324. The closest two digits,
/// `4.9e-324`, mean the same double and are nearer.
fn plain(shortest: String, two: &str) -> String {
    let digits = shortest.trim_start_matches(['-', '0', '.']);
    let Some((digit, zero)) = digits
        .chars()
        .next()
        .filter(|_| digits.len() == 1)
        .and_then(|_| two.trim_start_matches('-').split_once('.'))
        .and_then(|(a, b)| Some((a, b.split_once('e')?)))
    else {
        return shortest;
    };
    let zeros = zero.1.trim_start_matches('-').parse().unwrap_or(1) - 1;
    let sign = if shortest.starts_with('-') { "-" } else { "" };
    format!("{sign}0.{:0<zeros$}{digit}{}", "", zero.0)
}

pub(in crate::xpath::eval) fn format_number(
    args: &[Sequence],
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    let value = if args[0].is_empty() {
        Atomic::double(f64::NAN)
    } else {
        single_atomic(&args[0], ctx)?
    };
    let text = match value {
        Atomic::Decimal(_) | Atomic::Integer(_) => value.to_xpath_string(),
        Atomic::Float(n) if n.is_subnormal() => {
            plain(n.to_string(), &format!("{n:.1e}"))
        }
        Atomic::Float(n) => n.to_string(),
        Atomic::Double(_) | Atomic::UntypedAtomic(_) => {
            let n = value.to_f64()?;
            if n.is_subnormal() {
                plain(n.to_string(), &format!("{n:.1e}"))
            } else {
                n.to_string()
            }
        }
        _ => return Err(Error::new(ErrorCode::Xpty0004, "expected number")),
    };
    let picture = match single_atomic(&args[1], ctx)? {
        a @ (Atomic::String(_)
        | Atomic::DerivedString(_, _)
        | Atomic::UntypedAtomic(_)
        | Atomic::AnyUri(_)) => a.to_xpath_string(),
        _ => {
            return Err(Error::new(
                ErrorCode::Xpty0004,
                "picture must be a string",
            ));
        }
    };
    let df = format_for(args.get(2), ctx)?;
    let mut parts = picture.split(df.pattern_separator);
    let positive = Picture::parse(parts.next().unwrap(), &df)?;
    let negative = parts.next().map(|p| Picture::parse(p, &df)).transpose()?;
    if parts.next().is_some() {
        return Err(invalid());
    }
    if text == "NaN" {
        return Ok(Sequence::from(Atomic::string(&df.nan)));
    }
    let neg = text.starts_with('-');
    let minus = neg && negative.is_none();
    let mut spec = if neg { negative.unwrap_or(positive) } else { positive };
    let mut scaled = text;
    if spec.shift > 0
        && matches!(
            value,
            Atomic::Double(_) | Atomic::Float(_) | Atomic::UntypedAtomic(_)
        )
    {
        let factor = if spec.shift == 2 { 100.0 } else { 1000.0 };
        scaled = match value {
            Atomic::Float(n) => (n * factor as f32).to_string(),
            _ => (value.to_f64()? * factor).to_string(),
        };
        spec.shift = 0;
    }
    let raw = scaled.trim_start_matches('-');
    Ok(Sequence::from(Atomic::string(&spec.render(raw, minus, &df))))
}
