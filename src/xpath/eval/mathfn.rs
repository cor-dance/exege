// Trigonometric and exponential functions (F&O 4.0 §4.8), `math:*`.
//
// `core` has no transcendental functions, so these need `std`. The
// `libm` crate would bring them to `no_std` builds.
//
// Arguments are `xs:double?`: an empty argument gives an empty result,
// and other numbers are converted to `xs:double`. Results follow IEEE
// 754 as Rust's `f64` methods do, which matches the special cases the
// specification lists (for example `math:pow(1, NaN)` is 1).
use super::*;

pub(super) const MATH_NS: &str = "http://www.w3.org/2005/xpath-functions/math";

/// True if `math:{local}#{n}` exists.
pub(super) fn available(local: &str, n: usize) -> bool {
    match local {
        "pi" | "e" => n == 0,
        "pow" | "atan2" => n == 2,
        "exp" | "exp10" | "log" | "log10" | "sqrt" | "sin" | "cos" | "tan"
        | "asin" | "acos" | "atan" | "sinh" | "cosh" | "tanh" => n == 1,
        _ => false,
    }
}

/// Runs `math:{local}`.
pub(super) fn call(
    local: &str,
    vals: &[Sequence],
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    if !available(local, vals.len()) {
        return Err(Error::new(
            ErrorCode::Xpst0017,
            format!("unknown function math:{local}/{}", vals.len()),
        ));
    }
    let double = |seq: &Sequence| -> Result<Option<f64>> {
        if seq.is_empty() {
            return Ok(None);
        }
        Ok(Some(single_atomic(seq, ctx)?.to_f64()?))
    };
    let one = |v: f64| Ok(Sequence::from(Atomic::double(v)));
    match (local, vals) {
        ("pi", []) => one(core::f64::consts::PI),
        ("e", []) => one(core::f64::consts::E),
        ("pow", [x, y]) => match double(x)? {
            None => Ok(Sequence::empty()),
            Some(x) => {
                let y = double(y)?.ok_or_else(|| {
                    Error::new(ErrorCode::Xpty0004, "math:pow needs $y")
                })?;
                one(x.powf(y))
            }
        },
        ("atan2", [y, x]) => {
            let (Some(y), Some(x)) = (double(y)?, double(x)?) else {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    "math:atan2 needs two numbers",
                ));
            };
            one(y.atan2(x))
        }
        (_, [x]) => {
            let Some(x) = double(x)? else {
                return Ok(Sequence::empty());
            };
            one(match local {
                "exp" => x.exp(),
                "exp10" => 10f64.powf(x),
                "log" => x.ln(),
                "log10" => x.log10(),
                "sqrt" => x.sqrt(),
                "sin" => x.sin(),
                "cos" => x.cos(),
                "tan" => x.tan(),
                "asin" => x.asin(),
                "acos" => x.acos(),
                "atan" => x.atan(),
                "sinh" => x.sinh(),
                "cosh" => x.cosh(),
                _ => x.tanh(),
            })
        }
        _ => Err(Error::new(ErrorCode::Xpst0017, "unknown math function")),
    }
}
