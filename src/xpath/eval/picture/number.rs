// F&O fn:format-number with the default decimal format.
use super::*;

struct Picture<'a> {
    prefix: &'a str,
    suffix: &'a str,
    whole: Digits,
    frac: Digits,
    exponent: usize,
    scale: usize,
    shift: usize,
}

impl<'a> Picture<'a> {
    fn parse(s: &'a str) -> Result<Self> {
        let active =
            |c: char| c.is_ascii_digit() || matches!(c, '#' | '.' | ',');
        let start = s.find(active).ok_or_else(invalid)?;
        let end = s.rfind(active).unwrap() + 1;
        let body = &s[start..end];
        let shift = match (s.matches('%').count(), s.matches('‰').count()) {
            (0, 0) => 0,
            (1, 0) => 2,
            (0, 1) => 3,
            _ => return Err(invalid()),
        };
        let (mantissa, exponent) = if let Some((m, e)) = body.split_once('e') {
            if shift != 0
                || e.is_empty()
                || !e.bytes().all(|b| b.is_ascii_digit())
            {
                return Err(invalid());
            }
            (m, e.len())
        } else {
            (body, 0)
        };
        if !mantissa.chars().all(active) {
            return Err(invalid());
        }
        let (integer, fraction) =
            mantissa.split_once('.').unwrap_or((mantissa, ""));
        if fraction.contains('.') {
            return Err(invalid());
        }
        let mut whole = if let Some(tail) = integer.strip_prefix(',') {
            if tail.is_empty() {
                return Err(invalid());
            }
            let mut d = Digits::number_part(tail, false)?;
            d.separators.insert(0, (0, ','));
            d
        } else {
            Digits::number_part(integer, false)?
        };
        let mut frac = Digits::number_part(fraction, true)?;
        if whole.total + frac.total == 0 {
            return Err(invalid());
        }
        let scale = whole.mandatory;
        if whole.mandatory == 0 && frac.total == 0 {
            if exponent == 0 {
                whole.mandatory = 1;
            } else {
                frac.total = 1;
            }
        }
        if exponent > 0 && whole.total > 0 {
            whole.mandatory = whole.mandatory.max(1);
        }
        if whole.mandatory == 0 && frac.mandatory == 0 {
            frac.mandatory = 1;
        }
        Ok(Self {
            prefix: &s[..start],
            suffix: &s[end..],
            whole,
            frac,
            exponent,
            scale,
            shift,
        })
    }

    fn render(&self, raw: &str, minus: bool) -> String {
        let mut out = String::new();
        if minus {
            out.push('-');
        }
        out.push_str(self.prefix);
        if raw == "inf" {
            out.push_str("Infinity");
            out.push_str(self.suffix);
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
        let kept = point + self.frac.total;
        let mut rounded = round_even(&digits, kept);
        point += rounded.len() - kept;
        let mut frac = rounded.split_off(point);
        let whole = rounded.trim_start_matches('0');
        let whole = format!("{whole:0>width$}", width = self.whole.mandatory);
        out.push_str(&self.whole.render(&whole, false));
        while frac.len() > self.frac.mandatory && frac.ends_with('0') {
            frac.pop();
        }
        if !frac.is_empty() {
            out.push('.');
            out.push_str(&self.frac.render(&frac, true));
        }
        if self.exponent > 0 {
            out.push('e');
            if exp < 0 {
                out.push('-');
            }
            out.push_str(&format!(
                "{:0width$}",
                exp.unsigned_abs(),
                width = self.exponent
            ));
        }
        out.push_str(self.suffix);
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

pub(in crate::xpath::eval) fn format_number(
    args: &[Sequence],
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    if args.get(2).is_some_and(|name| !name.is_empty()) {
        return Err(Error::new(ErrorCode::Fodf1280, "unknown decimal format"));
    }
    let picture = opt_string(&args[1], ctx)?;
    let mut parts = picture.split(';');
    let positive = Picture::parse(parts.next().unwrap())?;
    let negative = parts.next().map(Picture::parse).transpose()?;
    if parts.next().is_some() {
        return Err(invalid());
    }
    let value = if args[0].is_empty() {
        Atomic::double(f64::NAN)
    } else {
        single_atomic(&args[0], ctx)?
    };
    let text = match value {
        Atomic::Decimal(_) | Atomic::Integer(_) => value.to_xpath_string(),
        Atomic::Float(n) => n.to_string(),
        Atomic::Double(n) => n.to_string(),
        Atomic::UntypedAtomic(_) => value.to_f64()?.to_string(),
        _ => return Err(Error::new(ErrorCode::Xpty0004, "expected number")),
    };
    if text == "NaN" {
        return Ok(Sequence::from(Atomic::string("NaN")));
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
    Ok(Sequence::from(Atomic::string(&spec.render(raw, minus))))
}
