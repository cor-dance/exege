// XPath 4.0 and F&O §19, casting to primitive and derived types.
use super::*;

fn invalid() -> Error {
    Error::new(ErrorCode::Forg0001, "invalid lexical value")
}

fn incompatible() -> Error {
    Error::new(ErrorCode::Xpty0004, "incompatible cast")
}

fn lexical(atom: &Atomic) -> Result<&str> {
    match atom {
        Atomic::String(s)
        | Atomic::DerivedString(s, _)
        | Atomic::UntypedAtomic(s) => {
            Ok(s.trim_matches([' ', '\t', '\r', '\n']))
        }
        _ => Err(incompatible()),
    }
}

fn integer_range(local: &str) -> Option<(i128, i128)> {
    Some(match local {
        "long" => (i64::MIN.into(), i64::MAX.into()),
        "int" => (i32::MIN.into(), i32::MAX.into()),
        "short" => (i16::MIN.into(), i16::MAX.into()),
        "byte" => (i8::MIN.into(), i8::MAX.into()),
        "unsignedLong" => (0, u64::MAX.into()),
        "unsignedInt" => (0, u32::MAX.into()),
        "unsignedShort" => (0, u16::MAX.into()),
        "unsignedByte" => (0, u8::MAX.into()),
        _ => return None,
    })
}

fn integer(atom: &Atomic, local: &str) -> Result<Atomic> {
    let i = match atom {
        Atomic::Integer(Integer::Derived(s, _)) => Integer::parse(s)?,
        Atomic::Integer(i) => i.clone(),
        Atomic::Boolean(b) => Integer::Small(i64::from(*b)),
        Atomic::Decimal(d) => {
            Integer::parse(d.to_xpath_string().split('.').next().unwrap())?
        }
        Atomic::Float(_) | Atomic::Double(_) => {
            let f = atom.to_f64()?;
            if !f.is_finite() {
                return Err(Error::new(
                    ErrorCode::Foca0002,
                    "non-finite integer",
                ));
            }
            Integer::parse(&format!("{:.0}", trunc_f64(f)))?
        }
        _ => Integer::parse(lexical(atom)?)?,
    };
    let negative = match &i {
        Integer::Small(n) => *n < 0,
        Integer::Big(s) | Integer::Derived(s, _) => s.starts_with('-'),
    };
    let valid = match local {
        "integer" => true,
        "positiveInteger" => !negative && !i.is_zero(),
        "negativeInteger" => negative,
        "nonPositiveInteger" => negative || i.is_zero(),
        "nonNegativeInteger" => !negative,
        _ => {
            let (lo, hi) = integer_range(local).unwrap();
            i.to_string().parse::<i128>().is_ok_and(|n| (lo..=hi).contains(&n))
        }
    };
    if !valid {
        return Err(invalid());
    }
    use crate::xdm::DerivedIntegerType::*;
    let kind = match local {
        "long" => Long,
        "int" => Int,
        "short" => Short,
        "byte" => Byte,
        "unsignedLong" => UnsignedLong,
        "unsignedInt" => UnsignedInt,
        "unsignedShort" => UnsignedShort,
        "unsignedByte" => UnsignedByte,
        "positiveInteger" => PositiveInteger,
        "negativeInteger" => NegativeInteger,
        "nonPositiveInteger" => NonPositiveInteger,
        "nonNegativeInteger" => NonNegativeInteger,
        _ => return Ok(Atomic::Integer(i)),
    };
    Ok(Atomic::Integer(Integer::Derived(i.to_string().into(), kind)))
}

pub(super) fn binary(atom: &Atomic, hex: bool) -> Result<Atomic> {
    let bytes = match atom {
        Atomic::HexBinary(b) | Atomic::Base64Binary(b) => b.clone(),
        _ if hex => {
            let s = lexical(atom)?;
            if s.len() % 2 != 0 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(invalid());
            }
            (0..s.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
                .collect()
        }
        _ => {
            let mut bytes = Vec::new();
            let mut bits = 0;
            let mut acc = 0u16;
            let mut pad = 0;
            for b in lexical(atom)?.bytes() {
                let digit = match b {
                    b' ' | b'\t' | b'\r' | b'\n' => continue,
                    b'=' if pad < 2 => {
                        pad += 1;
                        continue;
                    }
                    b'A'..=b'Z' => b - b'A',
                    b'a'..=b'z' => b - b'a' + 26,
                    b'0'..=b'9' => b - b'0' + 52,
                    b'+' => 62,
                    b'/' => 63,
                    _ => return Err(invalid()),
                };
                if pad != 0 {
                    return Err(invalid());
                }
                acc = (acc << 6) | u16::from(digit);
                bits += 6;
                if bits >= 8 {
                    bits -= 8;
                    bytes.push((acc >> bits) as u8);
                    acc &= (1 << bits) - 1;
                }
            }
            if bits != 2 * pad || acc != 0 {
                return Err(invalid());
            }
            bytes.into_boxed_slice()
        }
    };
    Ok(if hex {
        Atomic::HexBinary(bytes)
    } else {
        Atomic::Base64Binary(bytes)
    })
}

fn date(atom: &Atomic, kind: DateTimeKind) -> Result<Atomic> {
    use DateTimeKind::*;
    let Atomic::DateTime(dt) = atom else {
        return parse_date_time(kind, lexical(atom)?).map(Atomic::DateTime);
    };
    if !matches!(dt.kind, Date | DateTime) || (dt.kind == Date && kind == Time)
    {
        return Err(incompatible());
    }
    let mut out = *dt;
    out.kind = kind;
    if !matches!(kind, DateTime | Time) {
        out.hour = 0;
        out.minute = 0;
        out.second = 0;
        out.fraction = None;
    }
    if matches!(kind, Time | GMonthDay | GMonth | GDay) {
        out.year = if kind == Time { 0 } else { 2000 };
    }
    if matches!(kind, Time | GYear | GDay) {
        out.month = 1;
    }
    if matches!(kind, Time | GYear | GMonth | GYearMonth) {
        out.day = 1;
    }
    Ok(Atomic::DateTime(out))
}

fn duration(atom: &Atomic, kind: DurationKind) -> Result<Atomic> {
    let Atomic::Duration(d) = atom else {
        return Duration::parse(kind, lexical(atom)?).map(Atomic::Duration);
    };
    let months = if kind == DurationKind::DayTime { 0 } else { d.months };
    let (secs, frac) = if kind == DurationKind::YearMonth {
        (0, None)
    } else {
        (d.seconds, d.fraction)
    };
    Duration::new(kind, d.negative, months, secs, frac).map(Atomic::Duration)
}

pub(crate) fn ncname(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(crate::xpath::lexer::is_ncname_start)
        && chars.all(crate::xpath::lexer::is_ncname_char)
}

pub(super) fn qname(
    s: &str,
    uri: Option<&str>,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Atomic> {
    let (prefix, local) =
        s.split_once(':').map_or((None, s), |(p, l)| (Some(p), l));
    if !ncname(local) || prefix.is_some_and(|p| !ncname(p)) {
        return Err(Error::new(
            if uri.is_some() {
                ErrorCode::Foca0002
            } else {
                ErrorCode::Forg0001
            },
            "invalid QName",
        ));
    }
    let ns = match (uri, prefix) {
        (Some(""), Some(_)) => {
            return Err(Error::new(
                ErrorCode::Foca0002,
                "prefix requires namespace",
            ));
        }
        (Some(ns), _) => ns,
        (None, Some(p)) => {
            ctx.static_ctx.namespace_uri(p).ok_or_else(|| {
                Error::new(ErrorCode::Fons0004, "unknown prefix")
            })?
        }
        (None, None) => ctx.static_ctx.default_element_namespace(),
    };
    let mut name = OwnedName::new(ns, local);
    if let Some(p) = prefix {
        name = name.with_prefix(p);
    }
    Ok(Atomic::QName(name))
}

pub(super) fn convert(
    atom: Atomic,
    local: &str,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Atomic> {
    if atom.atomic_type().local_name() == local {
        return Ok(atom);
    }
    let res = match local {
        "normalizedString" | "token" | "language" | "Name" | "NCName"
        | "NMTOKEN" | "ID" | "IDREF" | "ENTITY" => {
            return derived_string(local, &atom.to_xpath_string());
        }
        "string" => Atomic::string(&atom.to_xpath_string()),
        "untypedAtomic" => Atomic::untyped(&atom.to_xpath_string()),
        "boolean" if atom.atomic_type().is_numeric() => {
            Atomic::boolean(atom.effective_boolean_value()?)
        }
        "boolean" => Atomic::boolean(parse_bool(lexical(&atom)?)?),
        "integer" | "negativeInteger" | "positiveInteger"
        | "nonNegativeInteger" | "nonPositiveInteger" => {
            return integer(&atom, local);
        }
        _ if integer_range(local).is_some() => return integer(&atom, local),
        "decimal" => {
            let s = match &atom {
                Atomic::Boolean(b) => u8::from(*b).to_string(),
                Atomic::Integer(i) => i.to_string(),
                Atomic::Float(_) | Atomic::Double(_)
                    if !atom.to_f64()?.is_finite() =>
                {
                    return Err(Error::new(
                        ErrorCode::Foca0002,
                        "non-finite decimal",
                    ));
                }
                Atomic::Float(f) => f.to_string(),
                Atomic::Double(f) => f.to_string(),
                _ => lexical(&atom)?.to_string(),
            };
            Atomic::Decimal(DecimalValue::parse(&s)?)
        }
        "numeric" if atom.atomic_type().is_numeric() => atom,
        "numeric" | "double" | "float" => {
            let f = match atom {
                Atomic::Boolean(b) => u8::from(b) as f64,
                _ => atom.to_f64()?,
            };
            if local != "float" {
                Atomic::double(f)
            } else {
                Atomic::float(f as f32)
            }
        }
        "anyURI" => Atomic::any_uri(&normalize_space(lexical(&atom)?)),
        "QName" => return qname(lexical(&atom)?, None, ctx),
        "hexBinary" | "base64Binary" => {
            return binary(&atom, local == "hexBinary");
        }
        "date" => return date(&atom, DateTimeKind::Date),
        "dateTime" => return date(&atom, DateTimeKind::DateTime),
        "time" => return date(&atom, DateTimeKind::Time),
        "gDay" => return date(&atom, DateTimeKind::GDay),
        "gMonth" => return date(&atom, DateTimeKind::GMonth),
        "gYear" => return date(&atom, DateTimeKind::GYear),
        "gMonthDay" => return date(&atom, DateTimeKind::GMonthDay),
        "gYearMonth" => return date(&atom, DateTimeKind::GYearMonth),
        "duration" => return duration(&atom, DurationKind::Duration),
        "yearMonthDuration" => {
            return duration(&atom, DurationKind::YearMonth);
        }
        "dayTimeDuration" => return duration(&atom, DurationKind::DayTime),
        _ => {
            return Err(Error::new(
                ErrorCode::Xpst0017,
                format!("unknown constructor xs:{local}/1"),
            ));
        }
    };
    Ok(res)
}

pub(super) fn constructor(local: &str) -> bool {
    integer_range(local).is_some()
        || matches!(
            local,
            "integer"
                | "positiveInteger"
                | "negativeInteger"
                | "nonNegativeInteger"
                | "nonPositiveInteger"
                | "decimal"
                | "numeric"
                | "IDREFS"
                | "NMTOKENS"
                | "ENTITIES"
                | "double"
                | "float"
                | "boolean"
                | "normalizedString"
                | "token"
                | "language"
                | "Name"
                | "NCName"
                | "NMTOKEN"
                | "ID"
                | "IDREF"
                | "ENTITY"
                | "string"
                | "untypedAtomic"
                | "QName"
                | "anyURI"
                | "date"
                | "dateTime"
                | "time"
                | "gDay"
                | "gMonth"
                | "gMonthDay"
                | "gYear"
                | "gYearMonth"
                | "duration"
                | "dayTimeDuration"
                | "yearMonthDuration"
                | "base64Binary"
                | "hexBinary"
        )
}

fn derived_string(local: &str, s: &str) -> Result<Atomic> {
    use crate::xdm::DerivedStringType::*;
    use crate::xpath::lexer::{is_ncname_char, is_ncname_start};
    let kind = match local {
        "normalizedString" => NormalizedString,
        "token" => Token,
        "language" => Language,
        "Name" => Name,
        "NCName" => NcName,
        "NMTOKEN" => NmToken,
        "ID" => Id,
        "IDREF" => IdRef,
        "ENTITY" => Entity,
        _ => return Err(invalid()),
    };
    let text = if kind == NormalizedString {
        s.replace(['\t', '\r', '\n'], " ")
    } else {
        normalize_space(s)
    };
    let valid = match local {
        "normalizedString" | "token" => true,
        "language" => text.split('-').enumerate().all(|(i, part)| {
            (1..=8).contains(&part.len())
                && part.bytes().all(|b| {
                    b.is_ascii_alphabetic() || (i != 0 && b.is_ascii_digit())
                })
        }),
        "Name" | "NMTOKEN" => {
            let first = text
                .chars()
                .next()
                .is_some_and(|c| c == ':' || is_ncname_start(c));
            !text.is_empty()
                && (local == "NMTOKEN" || first)
                && text.chars().all(|c| c == ':' || is_ncname_char(c))
        }
        _ => ncname(&text),
    };
    if !valid {
        return Err(invalid());
    }
    Ok(Atomic::DerivedString(text.into(), kind))
}
