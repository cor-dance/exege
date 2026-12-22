// F&O §§4 and 14, numeric operations and aggregates.
use super::*;

fn overflow() -> Error {
    Error::new(ErrorCode::Foar0002, "numeric overflow")
}

fn fixed(a: &Atomic) -> Result<(i128, u32)> {
    match a {
        Atomic::Integer(Integer::Small(n)) => Ok((i128::from(*n), 0)),
        Atomic::Decimal(DecimalValue::Small(d)) => {
            let scale = u32::from(d.fraction_digits);
            let n = i128::from(d.integral)
                .checked_mul(10i128.pow(scale))
                .and_then(|n| n.checked_add(i128::from(d.fraction)))
                .ok_or_else(overflow)?;
            Ok((if d.negative { -n } else { n }, scale))
        }
        _ => {
            let s = a.to_xpath_string();
            let scale = s.split_once('.').map_or(0, |(_, frac)| frac.len());
            Ok((
                s.replace('.', "").parse().map_err(|_| overflow())?,
                scale as u32,
            ))
        }
    }
}

fn from_fixed(n: i128, scale: u32, integer: bool) -> Result<Atomic> {
    if integer {
        if let Ok(i) = i64::try_from(n) {
            return Ok(Atomic::integer(i));
        }
        return Ok(Atomic::Integer(Integer::parse(&n.to_string())?));
    }
    let mut digits =
        format!("{:0width$}", n.unsigned_abs(), width = scale as usize + 1);
    if scale != 0 {
        digits.insert(digits.len() - scale as usize, '.');
    }
    if n < 0 {
        digits.insert(0, '-');
    }
    Ok(Atomic::Decimal(DecimalValue::parse(&digits)?))
}

fn scale_up(n: i128, places: u32) -> Result<i128> {
    n.checked_mul(10i128.checked_pow(places).ok_or_else(overflow)?)
        .ok_or_else(overflow)
}

fn exact(op: BinaryOp, a: &Atomic, b: &Atomic) -> Result<Atomic> {
    let integer = matches!((a, b), (Atomic::Integer(_), Atomic::Integer(_)));
    let (x, s) = fixed(a)?;
    let (y, t) = fixed(b)?;
    if op == BinaryOp::Mul {
        return from_fixed(
            x.checked_mul(y).ok_or_else(overflow)?,
            s + t,
            integer,
        );
    }
    let scale = s.max(t);
    let x = scale_up(x, scale - s)?;
    let y = scale_up(y, scale - t)?;
    if y == 0 && matches!(op, BinaryOp::Div | BinaryOp::Idiv | BinaryOp::Mod) {
        return Err(Error::new(ErrorCode::Foar0001, "division by zero"));
    }
    let n = match op {
        BinaryOp::Add => x.checked_add(y),
        BinaryOp::Sub => x.checked_sub(y),
        BinaryOp::Mod => x.checked_rem(y),
        BinaryOp::Idiv => {
            return from_fixed(
                x.checked_div(y).ok_or_else(overflow)?,
                0,
                true,
            );
        }
        BinaryOp::Div => {
            let mut q = x.checked_div(y).ok_or_else(overflow)?;
            let mut r = x % y;
            let mut places = 0;
            // Keep up to 18 fractional places within i128 precision.
            while r != 0 && places < 18 {
                let rem = r.checked_mul(10).ok_or_else(overflow)?;
                let Some(next) =
                    q.checked_mul(10).and_then(|v| v.checked_add(rem / y))
                else {
                    break;
                };
                q = next;
                r = rem % y;
                places += 1;
            }
            if r.unsigned_abs() >= y.unsigned_abs().div_ceil(2) {
                q = q
                    .checked_add(x.signum() * y.signum())
                    .ok_or_else(overflow)?;
            }
            return from_fixed(q, places, false);
        }
        _ => unreachable!(),
    };
    from_fixed(n.ok_or_else(overflow)?, scale, integer)
}

/// `a` rounded to an integer, in decimal digits. `None` when it has no
/// such value.
#[cfg(feature = "xslt")]
pub(crate) fn rounded(a: &Atomic) -> Option<String> {
    if matches!(a, Atomic::Integer(_) | Atomic::Decimal(_)) {
        let n = unary("round", a.clone(), 0).ok()?.to_xpath_string();
        return Some(if n == "-0" { "0".into() } else { n });
    }
    let f = floor_f64(a.to_f64().ok()? + 0.5);
    f.is_finite().then(|| format!("{:.0}", if f == 0.0 { 0.0 } else { f }))
}

pub(crate) fn arith(op: BinaryOp, a: &Atomic, b: &Atomic) -> Result<Atomic> {
    for v in [a, b] {
        if !v.atomic_type().is_numeric()
            && !matches!(v, Atomic::UntypedAtomic(_))
        {
            return Err(Error::new(
                ErrorCode::Xpty0004,
                "expected numeric operand",
            ));
        }
    }
    let double = [a, b]
        .iter()
        .any(|v| matches!(v, Atomic::Double(_) | Atomic::UntypedAtomic(_)));
    if !double
        && !matches!(a, Atomic::Float(_))
        && !matches!(b, Atomic::Float(_))
    {
        return exact(op, a, b);
    }
    let (mut x, mut y) = (a.to_f64()?, b.to_f64()?);
    if !double {
        x = x as f32 as f64;
        y = y as f32 as f64;
    }
    let v = match op {
        BinaryOp::Add => x + y,
        BinaryOp::Sub => x - y,
        BinaryOp::Mul => x * y,
        BinaryOp::Div => x / y,
        BinaryOp::Mod => x % y,
        BinaryOp::Idiv => {
            if y == 0.0 {
                return Err(Error::new(
                    ErrorCode::Foar0001,
                    "division by zero",
                ));
            }
            if !(x / y).is_finite() {
                return Err(overflow());
            }
            return Ok(Atomic::Integer(Integer::parse(&format!(
                "{:.0}",
                trunc_f64(x / y)
            ))?));
        }
        _ => unreachable!(),
    };
    Ok(if double { Atomic::double(v) } else { Atomic::float(v as f32) })
}

pub(super) fn unary(name: &str, a: Atomic, precision: i64) -> Result<Atomic> {
    if matches!(a, Atomic::Decimal(_) | Atomic::Integer(_)) {
        let integer = matches!(a, Atomic::Integer(_));
        if name == "plus" {
            return Ok(a);
        }
        if matches!(name, "round" | "round-half-to-even" | "floor" | "ceiling")
            && integer
            && precision >= 0
        {
            return Ok(a);
        }
        let (x, scale) = fixed(&a)?;
        if name == "abs" || name == "minus" {
            let n =
                if name == "abs" { x.checked_abs() } else { x.checked_neg() };
            return from_fixed(n.ok_or_else(overflow)?, scale, integer);
        }
        let shift = i64::from(scale).saturating_sub(precision);
        if shift <= 0 {
            return Ok(a);
        }
        if shift > 38 {
            return from_fixed(0, 0, integer);
        }
        let factor = 10i128.pow(shift as u32);
        let mut q = x / factor;
        let rem = x % factor;
        let up = match name {
            "floor" => rem < 0,
            "ceiling" => rem > 0,
            _ => {
                rem.abs() > factor / 2
                    || (rem.abs() == factor / 2
                        && if name == "round" { x > 0 } else { q % 2 != 0 })
            }
        };
        if up {
            q += x.signum();
        }
        if precision < 0 {
            q = scale_up(q, (-precision) as u32)?;
        }
        return from_fixed(q, precision.max(0) as u32, integer);
    }
    if !matches!(
        a,
        Atomic::Double(_) | Atomic::Float(_) | Atomic::UntypedAtomic(_)
    ) {
        return Err(Error::new(
            ErrorCode::Xpty0004,
            "expected numeric operand",
        ));
    }
    let f = a.to_f64()?;
    let n = match name {
        "plus" => f,
        "minus" => -f,
        "abs" => abs_f64(f),
        "floor" => floor_f64(f),
        "ceiling" => ceil_f64(f),
        _ if !f.is_finite() || f == 0.0 || precision > 308 => f,
        _ if precision < -308 => 0.0f64.copysign(f),
        _ => {
            let factor = format!("1e{precision}").parse::<f64>().unwrap();
            let v = f * factor;
            if !v.is_finite() || abs_f64(v) >= 4_503_599_627_370_496.0 {
                return Ok(if matches!(a, Atomic::Float(_)) {
                    a
                } else {
                    Atomic::double(f)
                });
            }
            let rounded = if name == "round-half-to-even" {
                let t = trunc_f64(v);
                if abs_f64(v - t) == 0.5 && t % 2.0 == 0.0 {
                    t
                } else if abs_f64(v - t) == 0.5 {
                    t + 1.0f64.copysign(v)
                } else {
                    round_xpath_f64(v)
                }
            } else {
                round_xpath_f64(v)
            };
            rounded / factor
        }
    };
    Ok(if matches!(a, Atomic::Float(_)) {
        Atomic::float(n as f32)
    } else {
        Atomic::double(n)
    })
}

fn invalid() -> Error {
    Error::new(ErrorCode::Forg0006, "invalid aggregate operands")
}

pub(super) fn aggregate(
    name: &str,
    args: &[Sequence],
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    let mut values = ctx.docs.atomize_sequence(&args[0], ctx.atomization)?;
    if values.is_empty() {
        return Ok(if name == "sum" {
            args.get(1)
                .cloned()
                .unwrap_or_else(|| Sequence::from(Atomic::integer(0)))
        } else {
            Sequence::empty()
        });
    }
    let count = values.len();
    let extrema = matches!(name, "min" | "max");
    let mixed_uri = values
        .iter()
        .any(|v| matches!(v, Atomic::String(_) | Atomic::DerivedString(_, _)));
    let double = values
        .iter()
        .any(|v| matches!(v, Atomic::Double(_) | Atomic::UntypedAtomic(_)));
    let float = values.iter().any(|v| matches!(v, Atomic::Float(_)));
    for v in &mut values {
        if matches!(v, Atomic::UntypedAtomic(_))
            || (double && v.atomic_type().is_numeric())
        {
            *v = Atomic::double(v.to_f64()?);
        } else if float && v.atomic_type().is_numeric() {
            *v = Atomic::float(v.to_f64()? as f32);
        } else if extrema && mixed_uri && matches!(v, Atomic::AnyUri(_)) {
            *v = Atomic::string(&v.to_xpath_string());
        }
    }
    let mut iter = values.into_iter();
    let mut acc = iter.next().unwrap();
    if !acc.atomic_type().is_numeric()
        && !matches!(acc,Atomic::Duration(d) if d.kind!=DurationKind::Duration)
        && !(extrema
            && matches!(
                acc,
                Atomic::Boolean(_)
                    | Atomic::String(_)
                    | Atomic::DerivedString(_, _)
                    | Atomic::AnyUri(_)
                    | Atomic::DateTime(_)
                    | Atomic::HexBinary(_)
                    | Atomic::Base64Binary(_)
            ))
    {
        return Err(invalid());
    }
    for v in iter {
        if extrema {
            if let (Atomic::Duration(a), Atomic::Duration(b)) = (&acc, &v) {
                if a.kind != b.kind {
                    return Err(invalid());
                }
            }
            let ord =
                compare_atomic(&acc, &v, false).map_err(|_| invalid())?;
            if ord
                == Some(if name == "min" {
                    Ordering::Greater
                } else {
                    Ordering::Less
                })
                || (ord.is_none() && v.to_f64()?.is_nan())
            {
                acc = v;
            }
        } else if acc.atomic_type().is_numeric()
            && v.atomic_type().is_numeric()
        {
            acc = arith(BinaryOp::Add, &acc, &v)?;
        } else if matches!((&acc,&v),(Atomic::Duration(a),Atomic::Duration(b)) if a.kind==b.kind)
        {
            acc = eval_temporal_arith(BinaryOp::Add, &acc, &v)?
                .ok_or_else(invalid)?;
        } else {
            return Err(invalid());
        }
    }
    if name == "avg" {
        let n = Atomic::integer(count as i64);
        acc = if matches!(acc, Atomic::Duration(_)) {
            eval_temporal_arith(BinaryOp::Div, &acc, &n)?
                .ok_or_else(invalid)?
        } else {
            arith(BinaryOp::Div, &acc, &n)?
        };
    }
    Ok(Sequence::from(acc))
}

pub(super) fn bounds(
    a: Atomic,
    b: Atomic,
) -> Result<core::ops::RangeInclusive<i128>> {
    let bound = |a: Atomic| match a {
        Atomic::Integer(_) => fixed(&a).map(|(n, _)| n),
        Atomic::UntypedAtomic(s) => {
            fixed(&Atomic::Integer(Integer::parse(&s)?)).map(|(n, _)| n)
        }
        _ => Err(Error::new(
            ErrorCode::Xpty0004,
            "expected integer range bound",
        )),
    };
    Ok(bound(a)?..=bound(b)?)
}

pub(super) fn range(
    bounds: core::ops::RangeInclusive<i128>,
    limit: usize,
) -> Result<Sequence> {
    let (start, end) = bounds.into_inner();
    if start > end {
        return Ok(Sequence::empty());
    }
    if end.abs_diff(start) >= limit as u128 {
        return Err(Error::new(
            ErrorCode::LimitExceeded,
            format!("range exceeds limit {limit}"),
        ));
    }
    (start..=end).map(|n| from_fixed(n, 0, true).map(Item::from)).collect()
}

// Canonical decimal forms have neither redundant leading integer
// zeros nor trailing fractional zeros. Compare without rounding.
pub(super) fn compare(a: &Atomic, b: &Atomic) -> Ordering {
    let x = a.to_xpath_string();
    let y = b.to_xpath_string();
    let negative = x.starts_with('-');
    let other = y.starts_with('-');
    if negative != other {
        return other.cmp(&negative);
    }
    let x = x.trim_start_matches('-');
    let y = y.trim_start_matches('-');
    let whole = |s: &str| s.find('.').unwrap_or(s.len());
    let ord = whole(x).cmp(&whole(y)).then_with(|| x.cmp(y));
    if negative { ord.reverse() } else { ord }
}
