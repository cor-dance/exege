// src/xdm/atomic.rs
//
// XDM 4.0 atomic values
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Atomic values from the W3C XQuery and XPath Data Model (XDM) 4.0
//! draft (§2.7), with conversions to and from [`exi::Value`].
//!
//! # Spec rules implemented here
//!
//! - XDM 4.0 §2.7: Atomic values and built-in XSD primitive types.
//! - XPath 4.0 §2.4.3: Effective Boolean Value (`fn:boolean`).
//! - F&O 4.0 §19.1.2: Casting atomic values to `xs:string`.
//! - F&O 4.0 `op:same-key`: Key equality for maps (`NaN == NaN`, `-0.0
//!   == 0.0`, and string/untyped/URI share one value space).
//!
//! # Mapping from [`exi::Value`]
//!
//! | `exi::Value` | [`Atomic`] |
//! |---|---|
//! | `Str(s)` | `Atomic::String(s)` |
//! | `Bool(b)`, `BoolDigit(b)` | `Atomic::Boolean(b)` |
//! | `Int(i)`, `BigInt(s)` | `Atomic::Integer(_)` |
//! | `Decimal(d)`, `BigDecimal(s)` | `Atomic::Decimal(_)` |
//! | `Float(f)` | `Atomic::Double(_)` (EXI base-10 to IEEE `f64`) |
//! | `Binary(b, Base64)` | `Atomic::Base64Binary(b)` |
//! | `Binary(b, Hex)` | `Atomic::HexBinary(b)` |
//! | `DateTime(dt)` | `Atomic::DateTime(dt)` |
//! | `QName(n)` | `Atomic::QName(n)` |
//! | `Enum { text, .. }` | `Atomic::String(text)` |
//! | `List(items)` | Flattened `Vec<Atomic>` |
//!
//! `exi::Float` is base-10 (`mantissa × 10^exponent`), while XDM
//! `xs:float` and `xs:double` are IEEE 754 binary (`f32` and `f64`).
//! `exi` uses one float codec for both, so [`Atomic::from_exi`] maps
//! `exi::Value::Float` to `xs:double`.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;
use core::fmt;

use exi::{
    BinaryKind, DateTime, DateTimeKind, Decimal, Float, OwnedName, OwnedValue,
    Value,
};

use crate::{Error, ErrorCode, Result};

const POW10_U64: [u64; 20] = [
    1,
    10,
    100,
    1_000,
    10_000,
    100_000,
    1_000_000,
    10_000_000,
    100_000_000,
    1_000_000_000,
    10_000_000_000,
    100_000_000_000,
    1_000_000_000_000,
    10_000_000_000_000,
    100_000_000_000_000,
    1_000_000_000_000_000,
    10_000_000_000_000_000,
    100_000_000_000_000_000,
    1_000_000_000_000_000_000,
    10_000_000_000_000_000_000,
];

const POW10_F64: [f64; 20] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13,
    1e14, 1e15, 1e16, 1e17, 1e18, 1e19,
];

fn trim_xml_ws(s: &str) -> &str {
    s.trim_matches([' ', '\t', '\r', '\n'])
}

fn abs_f64(x: f64) -> f64 {
    if x < 0.0 { -x } else { x }
}

fn write_value_lexical(value: &Value<'_>) -> String {
    let mut stack = [0u8; 64];
    if let Ok(s) = value.write_lexical(&mut stack) {
        return s.to_string();
    }
    let mut size = 128usize;
    loop {
        let mut buf = vec![0u8; size];
        match value.write_lexical(&mut buf) {
            Ok(s) => return s.to_string(),
            Err(e) if e.kind() == exi::ErrorKind::BufferFull => {
                size *= 2;
            }
            Err(_) => return String::new(),
        }
    }
}

/// The XSD / XDM 4.0 type name of an [`Atomic`] value.
///
/// ```
/// use exege::xdm::AtomicType;
/// assert_eq!(AtomicType::UntypedAtomic.local_name(), "untypedAtomic");
/// assert!(AtomicType::Decimal.is_numeric());
/// assert!(!AtomicType::String.is_numeric());
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum AtomicType {
    UntypedAtomic,
    String,
    Boolean,
    Integer,
    Decimal,
    Float,
    Double,
    Duration,
    YearMonthDuration,
    DayTimeDuration,
    DateTime,
    Date,
    Time,
    GYearMonth,
    GYear,
    GMonthDay,
    GDay,
    GMonth,
    Base64Binary,
    HexBinary,
    AnyUri,
    QName,
}

impl AtomicType {
    /// Returns the local name in the `xs:` namespace.
    ///
    /// ```
    /// use exege::xdm::AtomicType;
    /// assert_eq!(AtomicType::DateTime.local_name(), "dateTime");
    /// assert_eq!(AtomicType::Base64Binary.local_name(), "base64Binary");
    /// ```
    pub const fn local_name(self) -> &'static str {
        match self {
            AtomicType::UntypedAtomic => "untypedAtomic",
            AtomicType::String => "string",
            AtomicType::Boolean => "boolean",
            AtomicType::Integer => "integer",
            AtomicType::Decimal => "decimal",
            AtomicType::Float => "float",
            AtomicType::Double => "double",
            AtomicType::Duration => "duration",
            AtomicType::YearMonthDuration => "yearMonthDuration",
            AtomicType::DayTimeDuration => "dayTimeDuration",
            AtomicType::DateTime => "dateTime",
            AtomicType::Date => "date",
            AtomicType::Time => "time",
            AtomicType::GYearMonth => "gYearMonth",
            AtomicType::GYear => "gYear",
            AtomicType::GMonthDay => "gMonthDay",
            AtomicType::GDay => "gDay",
            AtomicType::GMonth => "gMonth",
            AtomicType::Base64Binary => "base64Binary",
            AtomicType::HexBinary => "hexBinary",
            AtomicType::AnyUri => "anyURI",
            AtomicType::QName => "QName",
        }
    }

    /// Tests whether this type is numeric (`integer`, `decimal`,
    /// `float`, or `double`).
    ///
    /// ```
    /// use exege::xdm::AtomicType;
    /// assert!(AtomicType::Integer.is_numeric());
    /// assert!(AtomicType::Double.is_numeric());
    /// assert!(!AtomicType::Boolean.is_numeric());
    /// ```
    pub const fn is_numeric(self) -> bool {
        matches!(
            self,
            AtomicType::Integer
                | AtomicType::Decimal
                | AtomicType::Float
                | AtomicType::Double
        )
    }
}

/// An arbitrary-precision `xs:integer` value.
///
/// Values that fit in `i64` are always stored as [`Integer::Small`],
/// so `Small` and `Big` never overlap.
///
/// ```
/// use exege::xdm::Integer;
/// assert_eq!(Integer::parse("  -0042  ")?, Integer::Small(-42));
/// assert_eq!(Integer::parse("-0")?, Integer::Small(0));
/// let big = Integer::parse("0099999999999999999999999999")?;
/// assert_eq!(big.to_string(), "99999999999999999999999999");
/// assert!(big.as_i64().is_none());
/// # Ok::<(), exege::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Integer {
    Small(i64),
    Big(Box<str>),
}

impl Integer {
    /// Parses an `xs:integer` lexical form, normalizing leading zeros
    /// and `-0`.
    ///
    /// ```
    /// use exege::xdm::Integer;
    /// assert_eq!(Integer::parse("+7")?, Integer::from(7));
    /// assert!(Integer::parse("3.5").is_err());
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn parse(s: &str) -> Result<Self> {
        let s = trim_xml_ws(s);
        let (neg, rest) = match s.as_bytes().first() {
            Some(b'-') => (true, &s[1..]),
            Some(b'+') => (false, &s[1..]),
            _ => (false, s),
        };
        if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::new(
                ErrorCode::Forg0001,
                format!("invalid xs:integer: {s:?}"),
            ));
        }
        let digits = rest.trim_start_matches('0');
        if digits.is_empty() {
            return Ok(Integer::Small(0));
        }
        let canonical =
            if neg { format!("-{digits}") } else { digits.to_string() };
        if let Ok(i) = canonical.parse::<i64>() {
            Ok(Integer::Small(i))
        } else {
            Ok(Integer::Big(canonical.into_boxed_str()))
        }
    }

    /// Returns the `i64` value when it fits in `i64`.
    ///
    /// ```
    /// use exege::xdm::Integer;
    /// assert_eq!(Integer::from(12).as_i64(), Some(12));
    /// ```
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Integer::Small(i) => Some(*i),
            Integer::Big(_) => None,
        }
    }

    /// Tests whether the integer equals zero.
    ///
    /// ```
    /// use exege::xdm::Integer;
    /// assert!(Integer::from(0).is_zero());
    /// assert!(!Integer::from(-1).is_zero());
    /// ```
    pub fn is_zero(&self) -> bool {
        matches!(self, Integer::Small(0))
    }

    /// Converts the integer to `f64` (rounding if outside `f64`
    /// precision).
    ///
    /// ```
    /// use exege::xdm::Integer;
    /// assert_eq!(Integer::from(-5).to_f64(), -5.0);
    /// ```
    pub fn to_f64(&self) -> f64 {
        match self {
            Integer::Small(i) => *i as f64,
            Integer::Big(s) => s.parse::<f64>().unwrap_or(f64::NAN),
        }
    }

    /// Compares two integers numerically.
    fn cmp_num(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Integer::Small(a), Integer::Small(b)) => a.cmp(b),
            (Integer::Small(a), Integer::Big(b)) => {
                if b.starts_with('-') {
                    Ordering::Greater
                } else {
                    let _ = a;
                    Ordering::Less
                }
            }
            (Integer::Big(a), Integer::Small(_)) => {
                if a.starts_with('-') {
                    Ordering::Less
                } else {
                    Ordering::Greater
                }
            }
            (Integer::Big(a), Integer::Big(b)) => cmp_int_str(a, b),
        }
    }
}

impl From<i64> for Integer {
    fn from(value: i64) -> Self {
        Integer::Small(value)
    }
}

impl fmt::Display for Integer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Integer::Small(i) => write!(f, "{i}"),
            Integer::Big(s) => f.write_str(s),
        }
    }
}

fn cmp_int_str(a: &str, b: &str) -> Ordering {
    let (an, ad) = match a.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, a),
    };
    let (bn, bd) = match b.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, b),
    };
    match (an, bn) {
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => ad.len().cmp(&bd.len()).then_with(|| ad.cmp(bd)),
        (true, true) => bd.len().cmp(&ad.len()).then_with(|| bd.cmp(ad)),
    }
}

/// An exact base-10 `xs:decimal` value.
///
/// Small values reuse [`exi::Decimal`] in normalized form (trailing
/// fractional zeros removed and zero is non-negative).
///
/// ```
/// use exege::xdm::DecimalValue;
/// let d = DecimalValue::parse("003.500")?;
/// assert_eq!(d.to_xpath_string(), "3.5");
/// let whole = DecimalValue::parse("-4.00")?;
/// assert_eq!(whole.to_xpath_string(), "-4");
/// assert!(DecimalValue::parse("-0.0")?.is_zero());
/// assert_eq!(DecimalValue::parse("-0.0")?.to_xpath_string(), "0");
/// # Ok::<(), exege::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum DecimalValue {
    Small(Decimal),
    Big(Box<str>),
}

impl DecimalValue {
    /// Validates and normalizes an [`exi::Decimal`].
    ///
    /// ```
    /// use exege::xdm::DecimalValue;
    /// let d = DecimalValue::from_exi(exi::Decimal::new(false, 3, 50, 3))?;
    /// assert_eq!(d.as_exi(), Some(exi::Decimal::new(false, 3, 5, 2)));
    /// assert!(DecimalValue::from_exi(exi::Decimal::new(false, 1, 10, 1)).is_err());
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn from_exi(mut d: Decimal) -> Result<Self> {
        if d.fraction_digits > 19 {
            return Err(Error::new(
                ErrorCode::Forg0001,
                "decimal fraction_digits exceeds 19",
            ));
        }
        if d.fraction_digits < 19
            && d.fraction >= POW10_U64[d.fraction_digits as usize]
        {
            return Err(Error::new(
                ErrorCode::Forg0001,
                "decimal fraction exceeds fraction_digits",
            ));
        }
        while d.fraction_digits > 0 && d.fraction.is_multiple_of(10) {
            d.fraction /= 10;
            d.fraction_digits -= 1;
        }
        if d.fraction == 0 {
            d.fraction_digits = 0;
        }
        if d.integral == 0 && d.fraction == 0 {
            d.negative = false;
        }
        Ok(DecimalValue::Small(d))
    }

    /// Parses an `xs:decimal` lexical form into a normalized value.
    ///
    /// ```
    /// use exege::xdm::DecimalValue;
    /// let d = DecimalValue::parse("+12.050")?;
    /// assert_eq!(d.as_exi(), Some(exi::Decimal::new(false, 12, 5, 2)));
    /// let big = DecimalValue::parse("1234567890123456789012345.10")?;
    /// assert_eq!(big.to_xpath_string(), "1234567890123456789012345.1");
    /// assert!(big.as_exi().is_none());
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn parse(s: &str) -> Result<Self> {
        let s = trim_xml_ws(s);
        let (neg, rest) = match s.as_bytes().first() {
            Some(b'-') => (true, &s[1..]),
            Some(b'+') => (false, &s[1..]),
            _ => (false, s),
        };
        let (int_raw, frac_raw) = match rest.split_once('.') {
            Some((i, f)) => (i, f),
            None => (rest, ""),
        };
        if (int_raw.is_empty() && frac_raw.is_empty())
            || !int_raw.bytes().all(|b| b.is_ascii_digit())
            || !frac_raw.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(Error::new(
                ErrorCode::Forg0001,
                format!("invalid xs:decimal: {s:?}"),
            ));
        }
        let int_trim = int_raw.trim_start_matches('0');
        let frac_trim = frac_raw.trim_end_matches('0');
        let is_zero = int_trim.is_empty() && frac_trim.is_empty();
        if is_zero {
            return Ok(DecimalValue::Small(Decimal::new(false, 0, 0, 0)));
        }
        let int_part = if int_trim.is_empty() { "0" } else { int_trim };
        if frac_trim.len() <= 19 {
            if let Ok(integral) = int_part.parse::<u64>() {
                let fraction = if frac_trim.is_empty() {
                    0
                } else {
                    frac_trim.parse::<u64>().unwrap_or(0)
                };
                if frac_trim.is_empty()
                    || frac_trim.len() == 19
                    || fraction < POW10_U64[frac_trim.len()]
                {
                    return Ok(DecimalValue::Small(Decimal::new(
                        neg,
                        integral,
                        fraction,
                        frac_trim.len() as u8,
                    )));
                }
            }
        }
        let sign = if neg { "-" } else { "" };
        let canonical = if frac_trim.is_empty() {
            format!("{sign}{int_part}")
        } else {
            format!("{sign}{int_part}.{frac_trim}")
        };
        Ok(DecimalValue::Big(canonical.into_boxed_str()))
    }

    /// Returns the underlying [`exi::Decimal`] for small decimals.
    ///
    /// ```
    /// use exege::xdm::DecimalValue;
    /// let d = DecimalValue::parse("1.25")?;
    /// assert_eq!(d.as_exi(), Some(exi::Decimal::new(false, 1, 25, 2)));
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn as_exi(&self) -> Option<Decimal> {
        match self {
            DecimalValue::Small(d) => Some(*d),
            DecimalValue::Big(_) => None,
        }
    }

    /// Tests whether the decimal equals zero.
    ///
    /// ```
    /// use exege::xdm::DecimalValue;
    /// assert!(DecimalValue::parse("0.00")?.is_zero());
    /// assert!(!DecimalValue::parse("0.01")?.is_zero());
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn is_zero(&self) -> bool {
        match self {
            DecimalValue::Small(d) => d.integral == 0 && d.fraction == 0,
            DecimalValue::Big(_) => false,
        }
    }

    /// Converts the decimal to `f64` without allocating for small
    /// decimals within exact `u64` range.
    ///
    /// ```
    /// use exege::xdm::DecimalValue;
    /// assert_eq!(DecimalValue::parse("-3.25")?.to_f64(), -3.25);
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn to_f64(&self) -> f64 {
        match self {
            DecimalValue::Small(d) => exi_decimal_to_f64(*d),
            DecimalValue::Big(s) => s.parse::<f64>().unwrap_or(f64::NAN),
        }
    }

    /// Formats the decimal using F&O 4.0 §19.1.2 rules (omitting `.0`
    /// when the fractional part is zero).
    ///
    /// ```
    /// use exege::xdm::DecimalValue;
    /// assert_eq!(DecimalValue::parse("5.0")?.to_xpath_string(), "5");
    /// assert_eq!(DecimalValue::parse("-0.050")?.to_xpath_string(), "-0.05");
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn to_xpath_string(&self) -> String {
        match self {
            DecimalValue::Small(d) => {
                if d.integral == 0 && d.fraction == 0 {
                    return "0".to_string();
                }
                let sign = if d.negative { "-" } else { "" };
                if d.fraction_digits == 0 || d.fraction == 0 {
                    format!("{sign}{}", d.integral)
                } else {
                    let frac = format!(
                        "{:0width$}",
                        d.fraction,
                        width = d.fraction_digits as usize
                    );
                    let frac = frac.trim_end_matches('0');
                    format!("{sign}{}.{frac}", d.integral)
                }
            }
            DecimalValue::Big(s) => s.to_string(),
        }
    }

    fn parts(&self) -> (bool, String, String) {
        let s = self.to_xpath_string();
        let (neg, rest) = match s.strip_prefix('-') {
            Some(r) => (true, r),
            None => (false, s.as_str()),
        };
        let (i, f) = rest.split_once('.').unwrap_or((rest, ""));
        (neg, i.to_string(), f.to_string())
    }

    fn eq_num(&self, other: &Self) -> bool {
        self.to_xpath_string() == other.to_xpath_string()
    }

    fn eq_int(&self, int: &Integer) -> bool {
        match (self, int) {
            (DecimalValue::Small(d), Integer::Small(i)) => {
                d.fraction == 0
                    && d.negative == (*i < 0)
                    && d.integral == i.unsigned_abs()
            }
            _ => {
                let (neg, i_part, f_part) = self.parts();
                if !f_part.is_empty() {
                    return false;
                }
                let s = if neg { format!("-{i_part}") } else { i_part };
                s == int.to_string()
            }
        }
    }
}

impl fmt::Display for DecimalValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_xpath_string())
    }
}

/// Which XML Schema duration type a [`Duration`] represents.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum DurationKind {
    Duration,
    YearMonth,
    DayTime,
}

/// An `xs:duration`, `xs:yearMonthDuration`, or `xs:dayTimeDuration`.
///
/// ```
/// use exege::xdm::{Duration, DurationKind};
/// let d = Duration::new(DurationKind::YearMonth, false, 14, 0, None)?;
/// assert_eq!(d.to_xpath_string(), "P1Y2M");
/// let z = Duration::new(DurationKind::DayTime, true, 0, 0, None)?;
/// assert_eq!(z.to_xpath_string(), "PT0S");
/// # Ok::<(), exege::Error>(())
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct Duration {
    pub kind: DurationKind,
    pub negative: bool,
    pub months: u64,
    pub seconds: u64,
    pub fraction: Option<(u64, u8)>,
}

impl Duration {
    /// Creates a validated, normalized duration.
    ///
    /// ```
    /// use exege::xdm::{Duration, DurationKind};
    /// let dt = Duration::new(
    ///     DurationKind::DayTime,
    ///     true,
    ///     0,
    ///     90_061,
    ///     Some((500, 3)),
    /// )?;
    /// assert_eq!(dt.to_xpath_string(), "-P1DT1H1M1.5S");
    /// assert!(Duration::new(DurationKind::YearMonth, false, 1, 1, None).is_err());
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn new(
        kind: DurationKind,
        mut negative: bool,
        months: u64,
        seconds: u64,
        mut fraction: Option<(u64, u8)>,
    ) -> Result<Self> {
        if let Some((mut val, mut digits)) = fraction {
            if digits == 0 || digits > 19 {
                return Err(Error::new(
                    ErrorCode::Forg0001,
                    "duration fraction digits must be in 1..=19",
                ));
            }
            if digits < 19 && val >= POW10_U64[digits as usize] {
                return Err(Error::new(
                    ErrorCode::Forg0001,
                    "duration fraction exceeds digits",
                ));
            }
            while digits > 0 && val % 10 == 0 {
                val /= 10;
                digits -= 1;
            }
            fraction = if val == 0 { None } else { Some((val, digits)) };
        }
        match kind {
            DurationKind::YearMonth if seconds != 0 || fraction.is_some() => {
                return Err(Error::new(
                    ErrorCode::Forg0001,
                    "yearMonthDuration cannot have seconds",
                ));
            }
            DurationKind::DayTime if months != 0 => {
                return Err(Error::new(
                    ErrorCode::Forg0001,
                    "dayTimeDuration cannot have months",
                ));
            }
            _ => {}
        }
        if months == 0 && seconds == 0 && fraction.is_none() {
            negative = false;
        }
        Ok(Duration { kind, negative, months, seconds, fraction })
    }

    /// Formats the duration in canonical ISO 8601 form (F&O 4.0
    /// §19.1.2).
    ///
    /// ```
    /// use exege::xdm::{Duration, DurationKind};
    /// let d = Duration::new(DurationKind::Duration, false, 0, 0, None)?;
    /// assert_eq!(d.to_xpath_string(), "PT0S");
    /// let ym = Duration::new(DurationKind::YearMonth, false, 0, 0, None)?;
    /// assert_eq!(ym.to_xpath_string(), "P0M");
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn to_xpath_string(&self) -> String {
        if self.months == 0 && self.seconds == 0 && self.fraction.is_none() {
            return match self.kind {
                DurationKind::YearMonth => "P0M".to_string(),
                DurationKind::Duration | DurationKind::DayTime => {
                    "PT0S".to_string()
                }
            };
        }
        let mut out = String::new();
        if self.negative {
            out.push('-');
        }
        out.push('P');
        let years = self.months / 12;
        let rem_months = self.months % 12;
        if years > 0 {
            out.push_str(&format!("{years}Y"));
        }
        if rem_months > 0 {
            out.push_str(&format!("{rem_months}M"));
        }
        let days = self.seconds / 86_400;
        let rem = self.seconds % 86_400;
        let hours = rem / 3_600;
        let rem = rem % 3_600;
        let mins = rem / 60;
        let secs = rem % 60;
        if days > 0 {
            out.push_str(&format!("{days}D"));
        }
        if hours > 0 || mins > 0 || secs > 0 || self.fraction.is_some() {
            out.push('T');
            if hours > 0 {
                out.push_str(&format!("{hours}H"));
            }
            if mins > 0 {
                out.push_str(&format!("{mins}M"));
            }
            if secs > 0 || self.fraction.is_some() {
                out.push_str(&format!("{secs}"));
                if let Some((val, digits)) = self.fraction {
                    let frac =
                        format!("{val:0width$}", width = digits as usize);
                    let frac = frac.trim_end_matches('0');
                    if !frac.is_empty() {
                        out.push('.');
                        out.push_str(frac);
                    }
                }
                out.push('S');
            }
        }
        out
    }
}

impl fmt::Display for Duration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_xpath_string())
    }
}

/// An XDM 4.0 atomic value.
///
/// ```
/// use exege::xdm::{Atomic, AtomicType};
/// use exi::{Decimal, Value};
///
/// let ints = Atomic::from_exi(Value::Int(42))?;
/// assert_eq!(ints, [Atomic::integer(42)]);
/// assert_eq!(ints[0].atomic_type(), AtomicType::Integer);
/// assert_eq!(ints[0].to_xpath_string(), "42");
///
/// let dec = Atomic::decimal(Decimal::new(false, 10, 50, 2))?;
/// assert_eq!(dec.to_xpath_string(), "10.5");
/// # Ok::<(), exege::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq)]
pub enum Atomic {
    UntypedAtomic(Box<str>),
    String(Box<str>),
    Boolean(bool),
    Integer(Integer),
    Decimal(DecimalValue),
    Float(f32),
    Double(f64),
    Duration(Duration),
    DateTime(DateTime),
    Base64Binary(Box<[u8]>),
    HexBinary(Box<[u8]>),
    AnyUri(Box<str>),
    QName(OwnedName),
}

impl Atomic {
    /// Creates an `xs:untypedAtomic` value.
    ///
    /// ```
    /// use exege::xdm::{Atomic, AtomicType};
    /// let v = Atomic::untyped("12");
    /// assert_eq!(v.atomic_type(), AtomicType::UntypedAtomic);
    /// assert_eq!(v.to_f64()?, 12.0);
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn untyped(s: &str) -> Self {
        Atomic::UntypedAtomic(s.into())
    }

    /// Creates an `xs:string` value.
    ///
    /// ```
    /// use exege::xdm::{Atomic, AtomicType};
    /// let v = Atomic::string("hi");
    /// assert_eq!(v.atomic_type(), AtomicType::String);
    /// assert_eq!(v.to_xpath_string(), "hi");
    /// ```
    pub fn string(s: &str) -> Self {
        Atomic::String(s.into())
    }

    /// Creates an `xs:boolean` value.
    ///
    /// ```
    /// use exege::xdm::Atomic;
    /// assert_eq!(Atomic::boolean(true).to_xpath_string(), "true");
    /// assert_eq!(Atomic::boolean(false).to_xpath_string(), "false");
    /// ```
    pub fn boolean(b: bool) -> Self {
        Atomic::Boolean(b)
    }

    /// Creates an `xs:integer` value from `i64`.
    ///
    /// ```
    /// use exege::xdm::Atomic;
    /// assert_eq!(Atomic::integer(-7).to_xpath_string(), "-7");
    /// ```
    pub fn integer(i: i64) -> Self {
        Atomic::Integer(Integer::Small(i))
    }

    /// Creates a normalized `xs:decimal` value from [`exi::Decimal`].
    ///
    /// ```
    /// use exege::xdm::Atomic;
    /// let v = Atomic::decimal(exi::Decimal::new(false, 3, 0, 0))?;
    /// assert_eq!(v.to_xpath_string(), "3");
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn decimal(d: Decimal) -> Result<Self> {
        Ok(Atomic::Decimal(DecimalValue::from_exi(d)?))
    }

    /// Creates an `xs:float` value.
    ///
    /// ```
    /// use exege::xdm::{Atomic, AtomicType};
    /// assert_eq!(Atomic::float(1.5).atomic_type(), AtomicType::Float);
    /// ```
    pub fn float(f: f32) -> Self {
        Atomic::Float(f)
    }

    /// Creates an `xs:double` value.
    ///
    /// ```
    /// use exege::xdm::{Atomic, AtomicType};
    /// assert_eq!(Atomic::double(2.5).atomic_type(), AtomicType::Double);
    /// ```
    pub fn double(d: f64) -> Self {
        Atomic::Double(d)
    }

    /// Creates an `xs:anyURI` value.
    ///
    /// ```
    /// use exege::xdm::{Atomic, AtomicType};
    /// let u = Atomic::any_uri("https://example.org");
    /// assert_eq!(u.atomic_type(), AtomicType::AnyUri);
    /// ```
    pub fn any_uri(s: &str) -> Self {
        Atomic::AnyUri(s.into())
    }

    /// Creates an `xs:QName` value.
    ///
    /// ```
    /// use exege::xdm::{Atomic, AtomicType};
    /// let q = Atomic::qname(exi::OwnedName::new("urn:ex", "item"));
    /// assert_eq!(q.atomic_type(), AtomicType::QName);
    /// ```
    pub fn qname(n: OwnedName) -> Self {
        Atomic::QName(n)
    }

    /// Returns the XDM atomic type of this value.
    ///
    /// ```
    /// use exege::xdm::{Atomic, AtomicType};
    /// assert_eq!(Atomic::integer(1).atomic_type(), AtomicType::Integer);
    /// assert_eq!(Atomic::boolean(false).atomic_type(), AtomicType::Boolean);
    /// ```
    pub fn atomic_type(&self) -> AtomicType {
        match self {
            Atomic::UntypedAtomic(_) => AtomicType::UntypedAtomic,
            Atomic::String(_) => AtomicType::String,
            Atomic::Boolean(_) => AtomicType::Boolean,
            Atomic::Integer(_) => AtomicType::Integer,
            Atomic::Decimal(_) => AtomicType::Decimal,
            Atomic::Float(_) => AtomicType::Float,
            Atomic::Double(_) => AtomicType::Double,
            Atomic::Duration(d) => match d.kind {
                DurationKind::Duration => AtomicType::Duration,
                DurationKind::YearMonth => AtomicType::YearMonthDuration,
                DurationKind::DayTime => AtomicType::DayTimeDuration,
            },
            Atomic::DateTime(dt) => match dt.kind {
                DateTimeKind::GYear => AtomicType::GYear,
                DateTimeKind::GYearMonth => AtomicType::GYearMonth,
                DateTimeKind::Date => AtomicType::Date,
                DateTimeKind::DateTime => AtomicType::DateTime,
                DateTimeKind::GMonth => AtomicType::GMonth,
                DateTimeKind::GMonthDay => AtomicType::GMonthDay,
                DateTimeKind::GDay => AtomicType::GDay,
                DateTimeKind::Time => AtomicType::Time,
            },
            Atomic::Base64Binary(_) => AtomicType::Base64Binary,
            Atomic::HexBinary(_) => AtomicType::HexBinary,
            Atomic::AnyUri(_) => AtomicType::AnyUri,
            Atomic::QName(_) => AtomicType::QName,
        }
    }

    /// Converts an [`exi::Value`] into zero or more atomic values
    /// (`exi::Value::List` flattens recursively).
    ///
    /// ```
    /// use exege::xdm::Atomic;
    /// use exi::{ListRef, Value};
    /// let items = [Value::Int(1), Value::Bool(true)];
    /// let out = Atomic::from_exi(Value::List(ListRef::Values(&items)))?;
    /// assert_eq!(out, [Atomic::integer(1), Atomic::boolean(true)]);
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn from_exi(value: Value<'_>) -> Result<Vec<Atomic>> {
        let mut out = Vec::new();
        push_from_exi(value, &mut out)?;
        Ok(out)
    }

    /// Converts this atomic value to an [`exi::OwnedValue`], keeping
    /// typed representations for EXI output and DOM mutation.
    ///
    /// ```
    /// use exege::xdm::Atomic;
    /// assert_eq!(Atomic::integer(9).to_exi(), exi::OwnedValue::Int(9));
    /// assert_eq!(Atomic::boolean(true).to_exi(), exi::OwnedValue::Bool(true));
    /// ```
    pub fn to_exi(&self) -> OwnedValue {
        match self {
            Atomic::UntypedAtomic(s)
            | Atomic::String(s)
            | Atomic::AnyUri(s) => OwnedValue::Str(s.clone()),
            Atomic::Boolean(b) => OwnedValue::Bool(*b),
            Atomic::Integer(Integer::Small(i)) => OwnedValue::Int(*i),
            Atomic::Integer(Integer::Big(s)) => OwnedValue::BigInt(s.clone()),
            Atomic::Decimal(DecimalValue::Small(d)) => OwnedValue::Decimal(*d),
            Atomic::Decimal(DecimalValue::Big(s)) => {
                OwnedValue::BigDecimal(s.clone())
            }
            Atomic::Float(f) => OwnedValue::Float(f64_to_exi_float(*f as f64)),
            Atomic::Double(d) => OwnedValue::Float(f64_to_exi_float(*d)),
            Atomic::Duration(d) => {
                OwnedValue::Str(d.to_xpath_string().into_boxed_str())
            }
            Atomic::DateTime(dt) => OwnedValue::DateTime(*dt),
            Atomic::Base64Binary(b) => {
                OwnedValue::Binary(b.clone(), BinaryKind::Base64)
            }
            Atomic::HexBinary(b) => {
                OwnedValue::Binary(b.clone(), BinaryKind::Hex)
            }
            Atomic::QName(q) => OwnedValue::QName(q.clone()),
        }
    }

    /// Formats the value according to F&O 4.0 §19.1.2 (casting to
    /// `xs:string`).
    ///
    /// ```
    /// use exege::xdm::Atomic;
    /// assert_eq!(Atomic::double(0.0).to_xpath_string(), "0");
    /// assert_eq!(Atomic::double(-0.0).to_xpath_string(), "-0");
    /// assert_eq!(Atomic::double(f64::INFINITY).to_xpath_string(), "INF");
    /// assert_eq!(Atomic::double(f64::NAN).to_xpath_string(), "NaN");
    /// assert_eq!(Atomic::double(1e6).to_xpath_string(), "1E6");
    /// assert_eq!(Atomic::double(1e-7).to_xpath_string(), "1E-7");
    /// assert_eq!(Atomic::double(0.000_001).to_xpath_string(), "0.000001");
    /// ```
    pub fn to_xpath_string(&self) -> String {
        match self {
            Atomic::UntypedAtomic(s)
            | Atomic::String(s)
            | Atomic::AnyUri(s) => s.to_string(),
            Atomic::Boolean(b) => {
                if *b { "true" } else { "false" }.to_string()
            }
            Atomic::Integer(i) => i.to_string(),
            Atomic::Decimal(d) => d.to_xpath_string(),
            Atomic::Float(f) => format_xpath_f64(*f as f64),
            Atomic::Double(d) => format_xpath_f64(*d),
            Atomic::Duration(d) => d.to_xpath_string(),
            Atomic::DateTime(dt) => write_value_lexical(&Value::DateTime(*dt)),
            Atomic::Base64Binary(b) => {
                write_value_lexical(&Value::Binary(b, BinaryKind::Base64))
            }
            Atomic::HexBinary(b) => {
                write_value_lexical(&Value::Binary(b, BinaryKind::Hex))
            }
            Atomic::QName(q) => {
                write_value_lexical(&Value::QName(q.as_name()))
            }
        }
    }

    /// Converts numeric values, `xs:untypedAtomic`, or `xs:string` to
    /// `f64`.
    ///
    /// ```
    /// use exege::xdm::Atomic;
    /// use exege::ErrorCode;
    /// assert_eq!(Atomic::integer(7).to_f64()?, 7.0);
    /// assert_eq!(Atomic::untyped(" INF ").to_f64()?, f64::INFINITY);
    /// assert!(Atomic::string("NaN").to_f64()?.is_nan());
    /// assert_eq!(Atomic::string("nope").to_f64().unwrap_err().code(), ErrorCode::Forg0001);
    /// assert_eq!(Atomic::boolean(true).to_f64().unwrap_err().code(), ErrorCode::Xpty0004);
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn to_f64(&self) -> Result<f64> {
        match self {
            Atomic::Integer(i) => Ok(i.to_f64()),
            Atomic::Decimal(d) => Ok(d.to_f64()),
            Atomic::Float(f) => Ok(*f as f64),
            Atomic::Double(d) => Ok(*d),
            Atomic::UntypedAtomic(s) | Atomic::String(s) => parse_xpath_f64(s),
            _ => Err(Error::new(
                ErrorCode::Xpty0004,
                format!(
                    "cannot convert xs:{} to xs:double",
                    self.atomic_type().local_name()
                ),
            )),
        }
    }

    /// Computes the Effective Boolean Value (XPath 4.0 §2.4.3).
    ///
    /// ```
    /// use exege::xdm::Atomic;
    /// use exege::ErrorCode;
    /// assert!(Atomic::boolean(true).effective_boolean_value()?);
    /// assert!(!Atomic::string("").effective_boolean_value()?);
    /// assert!(Atomic::untyped("false").effective_boolean_value()?);
    /// assert!(!Atomic::double(f64::NAN).effective_boolean_value()?);
    /// assert!(!Atomic::integer(0).effective_boolean_value()?);
    /// assert!(Atomic::integer(1).effective_boolean_value()?);
    /// assert_eq!(
    ///     Atomic::qname(exi::OwnedName::new("", "a"))
    ///         .effective_boolean_value()
    ///         .unwrap_err()
    ///         .code(),
    ///     ErrorCode::Forg0006
    /// );
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn effective_boolean_value(&self) -> Result<bool> {
        match self {
            Atomic::Boolean(b) => Ok(*b),
            Atomic::String(s)
            | Atomic::UntypedAtomic(s)
            | Atomic::AnyUri(s) => Ok(!s.is_empty()),
            Atomic::Integer(i) => Ok(!i.is_zero()),
            Atomic::Decimal(d) => Ok(!d.is_zero()),
            Atomic::Float(f) => Ok(!f.is_nan() && *f != 0.0),
            Atomic::Double(d) => Ok(!d.is_nan() && *d != 0.0),
            _ => Err(Error::new(
                ErrorCode::Forg0006,
                format!(
                    "effective boolean value undefined for xs:{}",
                    self.atomic_type().local_name()
                ),
            )),
        }
    }

    /// Compares two atomic values under F&O 4.0 `op:same-key`.
    ///
    /// Strings, `xs:untypedAtomic`, and `xs:anyURI` share a value
    /// space. Numeric types compare numerically with `NaN == NaN` and
    /// `-0.0 == 0.0`.
    ///
    /// ```
    /// use exege::xdm::Atomic;
    /// assert!(Atomic::string("k").same_key(&Atomic::untyped("k")));
    /// assert!(Atomic::integer(2).same_key(&Atomic::double(2.0)));
    /// assert!(Atomic::double(f64::NAN).same_key(&Atomic::float(f32::NAN)));
    /// assert!(Atomic::double(-0.0).same_key(&Atomic::integer(0)));
    /// assert!(!Atomic::boolean(true).same_key(&Atomic::integer(1)));
    /// ```
    pub fn same_key(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Atomic::String(a)
                | Atomic::UntypedAtomic(a)
                | Atomic::AnyUri(a),
                Atomic::String(b)
                | Atomic::UntypedAtomic(b)
                | Atomic::AnyUri(b),
            ) => a == b,
            (Atomic::Boolean(a), Atomic::Boolean(b)) => a == b,
            (Atomic::Integer(a), Atomic::Integer(b)) => {
                a.cmp_num(b) == Ordering::Equal
            }
            (Atomic::Decimal(a), Atomic::Decimal(b)) => a.eq_num(b),
            (Atomic::Integer(i), Atomic::Decimal(d))
            | (Atomic::Decimal(d), Atomic::Integer(i)) => d.eq_int(i),
            (a, b)
                if a.atomic_type().is_numeric()
                    && b.atomic_type().is_numeric() =>
            {
                let (Ok(fa), Ok(fb)) = (a.to_f64(), b.to_f64()) else {
                    return false;
                };
                if fa.is_nan() && fb.is_nan() { true } else { fa == fb }
            }
            (Atomic::Duration(a), Atomic::Duration(b)) => {
                a.negative == b.negative
                    && a.months == b.months
                    && a.seconds == b.seconds
                    && a.fraction == b.fraction
            }
            (Atomic::DateTime(a), Atomic::DateTime(b)) => a == b,
            (Atomic::Base64Binary(a), Atomic::Base64Binary(b)) => a == b,
            (Atomic::HexBinary(a), Atomic::HexBinary(b)) => a == b,
            (Atomic::QName(a), Atomic::QName(b)) => a == b,
            _ => false,
        }
    }
}

impl fmt::Display for Atomic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_xpath_string())
    }
}

fn push_from_exi(value: Value<'_>, out: &mut Vec<Atomic>) -> Result<()> {
    match value {
        Value::Str(s) => out.push(Atomic::String(s.into())),
        Value::Bool(b) | Value::BoolDigit(b) => out.push(Atomic::Boolean(b)),
        Value::Int(i) => out.push(Atomic::Integer(Integer::Small(i))),
        Value::BigInt(s) => out.push(Atomic::Integer(Integer::parse(s)?)),
        Value::Decimal(d) => {
            out.push(Atomic::Decimal(DecimalValue::from_exi(d)?))
        }
        Value::BigDecimal(s) => {
            out.push(Atomic::Decimal(DecimalValue::parse(s)?))
        }
        Value::Float(f) => out.push(Atomic::Double(exi_float_to_f64(f))),
        Value::Binary(b, BinaryKind::Base64) => {
            out.push(Atomic::Base64Binary(b.into()))
        }
        Value::Binary(b, BinaryKind::Hex) => {
            out.push(Atomic::HexBinary(b.into()))
        }
        Value::DateTime(dt) => out.push(Atomic::DateTime(dt)),
        Value::QName(n) => out.push(Atomic::QName(n.to_owned())),
        Value::Enum { text, .. } => out.push(Atomic::String(text.into())),
        Value::List(items) => {
            for item in items.iter() {
                push_from_exi(item, out)?;
            }
        }
        _ => {
            return Err(Error::new(
                ErrorCode::Exi,
                "unsupported exi::Value variant",
            ));
        }
    }
    Ok(())
}

fn exi_decimal_to_f64(d: Decimal) -> f64 {
    if d.integral == 0 && d.fraction == 0 {
        return 0.0;
    }
    if d.fraction_digits == 0 || d.fraction == 0 {
        let v = d.integral as f64;
        return if d.negative { -v } else { v };
    }
    if d.integral <= (1u64 << 53)
        && (d.fraction_digits as usize) < POW10_F64.len()
    {
        let v = d.integral as f64
            + (d.fraction as f64) / POW10_F64[d.fraction_digits as usize];
        return if d.negative { -v } else { v };
    }
    DecimalValue::Small(d).to_xpath_string().parse::<f64>().unwrap_or(f64::NAN)
}

/// Converts an EXI base-10 [`Float`] to an IEEE 754 `f64`.
///
/// ```
/// use exege::xdm::exi_float_to_f64;
/// use exi::Float;
/// assert_eq!(exi_float_to_f64(Float { mantissa: 2153, exponent: -2 }), 21.53);
/// assert_eq!(exi_float_to_f64(Float::INFINITY), f64::INFINITY);
/// assert!(exi_float_to_f64(Float::NAN).is_nan());
/// ```
pub fn exi_float_to_f64(f: Float) -> f64 {
    if f.is_nan() {
        return f64::NAN;
    }
    if f.is_infinite() {
        return if f.mantissa > 0 { f64::INFINITY } else { f64::NEG_INFINITY };
    }
    if f.mantissa == 0 {
        return 0.0;
    }
    if (0..=19).contains(&f.exponent)
        && f.mantissa.unsigned_abs() <= (1u64 << 53)
    {
        return (f.mantissa as f64) * POW10_F64[f.exponent as usize];
    }
    if (-19..0).contains(&f.exponent)
        && f.mantissa.unsigned_abs() <= (1u64 << 53)
    {
        return (f.mantissa as f64) / POW10_F64[(-f.exponent) as usize];
    }
    format!("{}e{}", f.mantissa, f.exponent).parse::<f64>().unwrap_or(f64::NAN)
}

/// Converts an IEEE 754 `f64` to an EXI base-10 [`Float`].
///
/// ```
/// use exege::xdm::{exi_float_to_f64, f64_to_exi_float};
/// use exi::Float;
/// assert_eq!(f64_to_exi_float(21.53), Float { mantissa: 2153, exponent: -2 });
/// assert_eq!(f64_to_exi_float(f64::NEG_INFINITY), Float::NEG_INFINITY);
/// assert!(f64_to_exi_float(f64::NAN).is_nan());
/// assert_eq!(exi_float_to_f64(f64_to_exi_float(-1.25e-5)), -1.25e-5);
/// ```
pub fn f64_to_exi_float(x: f64) -> Float {
    if x.is_nan() {
        return Float::NAN;
    }
    if x.is_infinite() {
        return if x > 0.0 { Float::INFINITY } else { Float::NEG_INFINITY };
    }
    if x == 0.0 {
        return Float { mantissa: 0, exponent: 0 };
    }
    let s = format!("{x:e}");
    let (mant_str, exp_str) = s.split_once('e').unwrap_or((s.as_str(), "0"));
    let neg = mant_str.starts_with('-');
    let mant_unsigned = mant_str.strip_prefix('-').unwrap_or(mant_str);
    let mut digits = String::new();
    let mut frac_len: i32 = 0;
    if let Some((i, f)) = mant_unsigned.split_once('.') {
        digits.push_str(i);
        digits.push_str(f);
        frac_len = f.len() as i32;
    } else {
        digits.push_str(mant_unsigned);
    }
    let mut exp: i32 = exp_str.parse::<i32>().unwrap_or(0) - frac_len;
    while digits.len() > 1 && digits.ends_with('0') {
        digits.pop();
        exp += 1;
    }
    let mut mag: i128 = digits.parse::<i128>().unwrap_or(0);
    while mag > i64::MAX as i128 {
        mag /= 10;
        exp += 1;
    }
    if exp > Float::MAX_EXPONENT as i32 {
        return if neg { Float::NEG_INFINITY } else { Float::INFINITY };
    }
    if exp < Float::MIN_EXPONENT as i32 {
        return Float { mantissa: 0, exponent: 0 };
    }
    let mantissa = if neg { -(mag as i64) } else { mag as i64 };
    Float { mantissa, exponent: exp as i16 }
}

/// Zero-parse fast path converting numeric [`exi::Value`] variants to
/// `f64`.
///
/// Returns `None` for non-numeric variants such as `Value::Str`.
///
/// ```
/// use exege::xdm::exi_value_to_f64;
/// use exi::{Decimal, Float, Value};
/// assert_eq!(exi_value_to_f64(Value::Int(42)), Some(42.0));
/// assert_eq!(exi_value_to_f64(Value::Decimal(Decimal::new(false, 2, 5, 1))), Some(2.5));
/// assert_eq!(exi_value_to_f64(Value::Float(Float { mantissa: 5, exponent: -1 })), Some(0.5));
/// assert_eq!(exi_value_to_f64(Value::Str("42")), None);
/// ```
pub fn exi_value_to_f64(value: Value<'_>) -> Option<f64> {
    match value {
        Value::Int(i) => Some(i as f64),
        Value::BigInt(s) => s.parse::<f64>().ok(),
        Value::Decimal(d) => Some(exi_decimal_to_f64(d)),
        Value::BigDecimal(s) => s.parse::<f64>().ok(),
        Value::Float(f) => Some(exi_float_to_f64(f)),
        _ => None,
    }
}

fn parse_xpath_f64(s: &str) -> Result<f64> {
    let t = trim_xml_ws(s);
    match t {
        "INF" | "+INF" => return Ok(f64::INFINITY),
        "-INF" => return Ok(f64::NEG_INFINITY),
        "NaN" => return Ok(f64::NAN),
        "" => {
            return Err(Error::new(
                ErrorCode::Forg0001,
                "empty string is not a valid number",
            ));
        }
        _ => {}
    }
    if t.eq_ignore_ascii_case("inf")
        || t.eq_ignore_ascii_case("+inf")
        || t.eq_ignore_ascii_case("-inf")
        || t.eq_ignore_ascii_case("infinity")
        || t.eq_ignore_ascii_case("+infinity")
        || t.eq_ignore_ascii_case("-infinity")
        || t.eq_ignore_ascii_case("nan")
        || t.eq_ignore_ascii_case("+nan")
        || t.eq_ignore_ascii_case("-nan")
    {
        return Err(Error::new(
            ErrorCode::Forg0001,
            format!("invalid XPath number: {t:?}"),
        ));
    }
    t.parse::<f64>().map_err(|_| {
        Error::new(ErrorCode::Forg0001, format!("invalid XPath number: {t:?}"))
    })
}

fn format_xpath_f64(x: f64) -> String {
    if x.is_nan() {
        return "NaN".to_string();
    }
    if x.is_infinite() {
        return if x > 0.0 { "INF" } else { "-INF" }.to_string();
    }
    if x == 0.0 {
        return if x.is_sign_negative() { "-0" } else { "0" }.to_string();
    }
    let ax = abs_f64(x);
    if (1e-6..1e6).contains(&ax) {
        format!("{x}")
    } else {
        let s = format!("{x:e}");
        s.replace('e', "E")
    }
}
