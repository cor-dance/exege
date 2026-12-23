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

use super::lexical::trim_xml_ws;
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

fn abs_f64(x: f64) -> f64 {
    if x < 0.0 { -x } else { x }
}

// Reserve the encoded size once. Repeatedly retrying write_lexical
// re-encodes the entire prefix on every buffer growth.
fn write_value_lexical(value: Value<'_>) -> String {
    let size = match value {
        Value::Binary(bytes, BinaryKind::Hex) => bytes.len() * 2,
        Value::Binary(bytes, BinaryKind::Base64) => {
            bytes.len().div_ceil(3) * 4
        }
        Value::QName(n) => {
            n.local_name().len()
                + n.prefix()
                    .filter(|p| !p.is_empty())
                    .map_or(0, |p| p.len() + 1)
        }
        // A signed i64 year, full time, 19 fractional digits and
        // offset.
        Value::DateTime(_) => 64,
        _ => unreachable!(),
    };
    if size <= 64 {
        return value.write_lexical(&mut [0; 64]).unwrap_or_default().into();
    }
    let mut buf = vec![0; size];
    let Ok(text) = value.write_lexical(&mut buf) else { return String::new() };
    let len = text.len();
    buf.truncate(len);
    String::from_utf8(buf).expect("EXI lexical UTF-8")
}

/// The built-in XSD types derived from `xs:integer`.
///
/// ```
/// use exege::xdm::{AtomicType, DerivedIntegerType};
/// let ty = AtomicType::DerivedInteger(DerivedIntegerType::Long);
/// assert_eq!(ty.local_name(), "long");
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum DerivedIntegerType {
    Long,
    Int,
    Short,
    Byte,
    UnsignedLong,
    UnsignedInt,
    UnsignedShort,
    UnsignedByte,
    PositiveInteger,
    NegativeInteger,
    NonPositiveInteger,
    NonNegativeInteger,
}

/// The built-in XSD types derived from `xs:string`.
///
/// ```
/// use exege::xdm::{AtomicType, DerivedStringType};
/// let ty = AtomicType::DerivedString(DerivedStringType::NcName);
/// assert_eq!(ty.local_name(), "NCName");
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum DerivedStringType {
    NormalizedString,
    Token,
    Language,
    Name,
    NcName,
    NmToken,
    Id,
    IdRef,
    Entity,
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
    DerivedInteger(DerivedIntegerType),
    DerivedString(DerivedStringType),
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
            AtomicType::DerivedString(t) => match t {
                DerivedStringType::NormalizedString => "normalizedString",
                DerivedStringType::Token => "token",
                DerivedStringType::Language => "language",
                DerivedStringType::Name => "Name",
                DerivedStringType::NcName => "NCName",
                DerivedStringType::NmToken => "NMTOKEN",
                DerivedStringType::Id => "ID",
                DerivedStringType::IdRef => "IDREF",
                DerivedStringType::Entity => "ENTITY",
            },
            AtomicType::Boolean => "boolean",
            AtomicType::Integer => "integer",
            AtomicType::DerivedInteger(t) => match t {
                DerivedIntegerType::Long => "long",
                DerivedIntegerType::Int => "int",
                DerivedIntegerType::Short => "short",
                DerivedIntegerType::Byte => "byte",
                DerivedIntegerType::UnsignedLong => "unsignedLong",
                DerivedIntegerType::UnsignedInt => "unsignedInt",
                DerivedIntegerType::UnsignedShort => "unsignedShort",
                DerivedIntegerType::UnsignedByte => "unsignedByte",
                DerivedIntegerType::PositiveInteger => "positiveInteger",
                DerivedIntegerType::NegativeInteger => "negativeInteger",
                DerivedIntegerType::NonPositiveInteger => "nonPositiveInteger",
                DerivedIntegerType::NonNegativeInteger => "nonNegativeInteger",
            },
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
                | AtomicType::DerivedInteger(_)
                | AtomicType::Decimal
                | AtomicType::Float
                | AtomicType::Double
        )
    }
}

/// An arbitrary-precision `xs:integer` value.
///
/// Plain integers use `Small` when they fit in `i64`. Derived integers
/// retain their declared type and canonical digits.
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
    Derived(Box<str>, DerivedIntegerType),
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
            Integer::Derived(s, _) => s.parse().ok(),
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
        self.as_i64() == Some(0)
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
            Integer::Big(s) | Integer::Derived(s, _) => {
                s.parse::<f64>().unwrap_or(f64::NAN)
            }
        }
    }

    /// Compares two integers numerically.
    pub(crate) fn cmp_num(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Integer::Small(a), Integer::Small(b)) => a.cmp(b),
            (Integer::Derived(..), _) | (_, Integer::Derived(..)) => {
                cmp_int_str(&self.to_string(), &other.to_string())
            }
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
            Integer::Big(s) | Integer::Derived(s, _) => f.write_str(s),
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
///
/// ```
/// use exege::xdm::{Duration, DurationKind};
/// // The kind decides how zero is written.
/// let zero = |kind| Duration::new(kind, false, 0, 0, None);
/// assert_eq!(zero(DurationKind::YearMonth)?.to_xpath_string(), "P0M");
/// assert_eq!(zero(DurationKind::DayTime)?.to_xpath_string(), "PT0S");
/// # Ok::<(), exege::Error>(())
/// ```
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
        if months > i64::MAX as u64 {
            return Err(Error::new(
                ErrorCode::Fodt0002,
                "duration months overflow",
            ));
        }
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

    /// Parses an ISO 8601 duration string for `kind`.
    ///
    /// ```
    /// use exege::xdm::{Duration, DurationKind};
    /// let d = Duration::parse(DurationKind::Duration, "P1Y2M3DT4H5M6.5S")?;
    /// assert_eq!(d.months, 14);
    /// assert_eq!(d.seconds, 3 * 86_400 + 4 * 3_600 + 5 * 60 + 6);
    /// assert_eq!(d.to_xpath_string(), "P1Y2M3DT4H5M6.5S");
    /// assert!(Duration::parse(DurationKind::DayTime, "P1M").is_err());
    /// assert!(Duration::parse(DurationKind::YearMonth, "PT1S").is_err());
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn parse(kind: DurationKind, s: &str) -> Result<Self> {
        let raw = trim_xml_ws(s);
        let (negative, rest) = if let Some(r) = raw.strip_prefix('-') {
            (true, r)
        } else {
            (false, raw)
        };
        let Some(rest) = rest.strip_prefix('P') else {
            return Err(Error::new(
                ErrorCode::Forg0001,
                format!("invalid duration: {s:?}"),
            ));
        };
        let (date_part, time_part) = match rest.split_once('T') {
            Some((d, t)) => {
                if t.is_empty() {
                    return Err(Error::new(
                        ErrorCode::Forg0001,
                        format!("trailing 'T' in duration: {s:?}"),
                    ));
                }
                (d, Some(t))
            }
            None => (rest, None),
        };
        if date_part.is_empty() && time_part.is_none() {
            return Err(Error::new(
                ErrorCode::Forg0001,
                format!("empty duration: {s:?}"),
            ));
        }

        let mut years: u64 = 0;
        let mut months: u64 = 0;
        let mut days: u64 = 0;
        let mut stage = 0u8;
        let mut idx = 0usize;
        while idx < date_part.len() {
            let start = idx;
            while idx < date_part.len()
                && date_part.as_bytes()[idx].is_ascii_digit()
            {
                idx += 1;
            }
            if idx == start || idx >= date_part.len() {
                return Err(Error::new(
                    ErrorCode::Forg0001,
                    format!("invalid duration date part: {s:?}"),
                ));
            }
            let num: u64 = date_part[start..idx].parse().map_err(|_| {
                Error::new(ErrorCode::Fodt0002, "duration overflow")
            })?;
            let unit = date_part.as_bytes()[idx] as char;
            idx += 1;
            match unit {
                'Y' if stage < 1 => {
                    years = num;
                    stage = 1;
                }
                'M' if stage < 2 => {
                    months = num;
                    stage = 2;
                }
                'D' if stage < 3 => {
                    days = num;
                    stage = 3;
                }
                _ => {
                    return Err(Error::new(
                        ErrorCode::Forg0001,
                        format!("invalid duration designator: {unit:?}"),
                    ));
                }
            }
        }

        let mut hours: u64 = 0;
        let mut mins: u64 = 0;
        let mut secs: u64 = 0;
        let mut fraction: Option<(u64, u8)> = None;
        if let Some(tp) = time_part {
            let mut tstage = 0u8;
            let mut tidx = 0usize;
            while tidx < tp.len() {
                let start = tidx;
                while tidx < tp.len() && tp.as_bytes()[tidx].is_ascii_digit() {
                    tidx += 1;
                }
                if tidx == start || tidx >= tp.len() {
                    return Err(Error::new(
                        ErrorCode::Forg0001,
                        format!("invalid duration time part: {s:?}"),
                    ));
                }
                let num: u64 = tp[start..tidx].parse().map_err(|_| {
                    Error::new(ErrorCode::Fodt0002, "duration overflow")
                })?;
                if tp.as_bytes()[tidx] == b'.' {
                    if tstage >= 3 {
                        return Err(Error::new(
                            ErrorCode::Forg0001,
                            format!("invalid fractional time: {s:?}"),
                        ));
                    }
                    tidx += 1;
                    let fstart = tidx;
                    while tidx < tp.len()
                        && tp.as_bytes()[tidx].is_ascii_digit()
                    {
                        tidx += 1;
                    }
                    if tidx == fstart || tidx >= tp.len() {
                        return Err(Error::new(
                            ErrorCode::Forg0001,
                            format!("invalid duration fraction: {s:?}"),
                        ));
                    }
                    let mut fstr = &tp[fstart..tidx];
                    fstr = fstr.trim_end_matches('0');
                    if fstr.len() > 9 {
                        fstr = &fstr[..9];
                    }
                    if !fstr.is_empty() {
                        let fv: u64 = fstr.parse().map_err(|_| {
                            Error::new(
                                ErrorCode::Fodt0002,
                                "duration fraction overflow",
                            )
                        })?;
                        fraction = Some((fv, fstr.len() as u8));
                    }
                    if tp.as_bytes()[tidx] != b'S' {
                        return Err(Error::new(
                            ErrorCode::Forg0001,
                            format!("expected 'S' after fraction: {s:?}"),
                        ));
                    }
                    tidx += 1;
                    secs = num;
                    tstage = 3;
                } else {
                    let unit = tp.as_bytes()[tidx] as char;
                    tidx += 1;
                    match unit {
                        'H' if tstage < 1 => {
                            hours = num;
                            tstage = 1;
                        }
                        'M' if tstage < 2 => {
                            mins = num;
                            tstage = 2;
                        }
                        'S' if tstage < 3 => {
                            secs = num;
                            tstage = 3;
                        }
                        _ => {
                            return Err(Error::new(
                                ErrorCode::Forg0001,
                                format!(
                                    "invalid duration time unit: {unit:?}"
                                ),
                            ));
                        }
                    }
                }
            }
        }

        let total_months = years
            .checked_mul(12)
            .and_then(|y| y.checked_add(months))
            .ok_or_else(|| {
                Error::new(ErrorCode::Fodt0002, "duration months overflow")
            })?;
        let total_seconds = days
            .checked_mul(86_400)
            .and_then(|d| {
                hours.checked_mul(3_600).and_then(|h| d.checked_add(h))
            })
            .and_then(|s| mins.checked_mul(60).and_then(|m| s.checked_add(m)))
            .and_then(|s| s.checked_add(secs))
            .ok_or_else(|| {
                Error::new(ErrorCode::Fodt0002, "duration seconds overflow")
            })?;
        Duration::new(kind, negative, total_months, total_seconds, fraction)
    }

    /// Returns the signed total seconds including fractional nanos for
    /// `DayTime` durations.
    pub(crate) fn to_signed_nanos(self) -> Option<i128> {
        if self.months != 0 {
            return None;
        }
        let mut nanos = (self.seconds as i128) * 1_000_000_000;
        if let Some((val, digits)) = self.fraction {
            let scale = 9i32 - (digits as i32);
            let frac_ns = if scale >= 0 {
                (val as i128) * (POW10_U64[scale as usize] as i128)
            } else {
                (val as i128) / (POW10_U64[(-scale) as usize] as i128)
            };
            nanos += frac_ns;
        }
        Some(if self.negative { -nanos } else { nanos })
    }

    /// Builds a `Duration` from signed total nanoseconds.
    pub(crate) fn from_signed_nanos(
        kind: DurationKind,
        total_nanos: i128,
    ) -> Result<Self> {
        let negative = total_nanos < 0;
        let abs = total_nanos.unsigned_abs();
        let secs = u64::try_from(abs / 1_000_000_000).map_err(|_| {
            Error::new(ErrorCode::Fodt0002, "duration seconds overflow")
        })?;
        let rem = (abs % 1_000_000_000) as u64;
        let fraction = if rem == 0 { None } else { Some((rem, 9)) };
        Duration::new(kind, negative, 0, secs, fraction)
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
    DerivedString(Box<str>, DerivedStringType),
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
            Atomic::DerivedString(_, t) => AtomicType::DerivedString(*t),
            Atomic::Boolean(_) => AtomicType::Boolean,
            Atomic::Integer(Integer::Derived(_, t)) => {
                AtomicType::DerivedInteger(*t)
            }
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

    /// Parses a lexical value according to a built-in XSD atomic type
    /// local name (such as `"int"`, `"decimal"`, `"date"`, `"string"`).
    pub(crate) fn parse_xs(local: &str, text: &str) -> Result<Atomic> {
        let t = trim_xml_ws(text);
        let bad = || {
            Error::new(
                ErrorCode::Forg0001,
                format!("invalid xs:{local}: {t:?}"),
            )
        };
        let atom = match local {
            "string" => Atomic::string(text),
            "untypedAtomic" => Atomic::untyped(text),
            "anyURI" => {
                Atomic::AnyUri(super::lexical::normalize_space(t).into())
            }
            "boolean" => match t {
                "true" | "1" => Atomic::boolean(true),
                "false" | "0" => Atomic::boolean(false),
                _ => return Err(bad()),
            },
            "decimal" => Atomic::Decimal(DecimalValue::parse(t)?),
            "float" => Atomic::float(parse_xpath_f64(t)? as f32),
            "double" => Atomic::double(parse_xpath_f64(t)?),
            "integer" => Atomic::Integer(Integer::parse(t)?),
            "long" | "int" | "short" | "byte" | "unsignedLong"
            | "unsignedInt" | "unsignedShort" | "unsignedByte"
            | "positiveInteger" | "negativeInteger" | "nonPositiveInteger"
            | "nonNegativeInteger" => {
                let i = Integer::parse(t)?;
                let kind = match local {
                    "long" => DerivedIntegerType::Long,
                    "int" => DerivedIntegerType::Int,
                    "short" => DerivedIntegerType::Short,
                    "byte" => DerivedIntegerType::Byte,
                    "unsignedLong" => DerivedIntegerType::UnsignedLong,
                    "unsignedInt" => DerivedIntegerType::UnsignedInt,
                    "unsignedShort" => DerivedIntegerType::UnsignedShort,
                    "unsignedByte" => DerivedIntegerType::UnsignedByte,
                    "positiveInteger" => DerivedIntegerType::PositiveInteger,
                    "negativeInteger" => DerivedIntegerType::NegativeInteger,
                    "nonPositiveInteger" => {
                        DerivedIntegerType::NonPositiveInteger
                    }
                    _ => DerivedIntegerType::NonNegativeInteger,
                };
                Atomic::Integer(Integer::Derived(i.to_string().into(), kind))
            }
            "date" => {
                Atomic::DateTime(parse_date_time(DateTimeKind::Date, t)?)
            }
            "dateTime" | "dateTimeStamp" => {
                Atomic::DateTime(parse_date_time(DateTimeKind::DateTime, t)?)
            }
            "time" => {
                Atomic::DateTime(parse_date_time(DateTimeKind::Time, t)?)
            }
            "gDay" => {
                Atomic::DateTime(parse_date_time(DateTimeKind::GDay, t)?)
            }
            "gMonth" => {
                Atomic::DateTime(parse_date_time(DateTimeKind::GMonth, t)?)
            }
            "gYear" => {
                Atomic::DateTime(parse_date_time(DateTimeKind::GYear, t)?)
            }
            "gMonthDay" => {
                Atomic::DateTime(parse_date_time(DateTimeKind::GMonthDay, t)?)
            }
            "gYearMonth" => {
                Atomic::DateTime(parse_date_time(DateTimeKind::GYearMonth, t)?)
            }
            "duration" => {
                Atomic::Duration(Duration::parse(DurationKind::Duration, t)?)
            }
            "yearMonthDuration" => {
                Atomic::Duration(Duration::parse(DurationKind::YearMonth, t)?)
            }
            "dayTimeDuration" => {
                Atomic::Duration(Duration::parse(DurationKind::DayTime, t)?)
            }
            "hexBinary" => Atomic::HexBinary(
                exi::lexical::parse_hex(t).map_err(|_| bad())?.into(),
            ),
            "base64Binary" => Atomic::Base64Binary(
                exi::lexical::parse_base64(t).map_err(|_| bad())?.into(),
            ),
            "normalizedString" | "token" | "language" | "Name" | "NCName"
            | "NMTOKEN" | "ID" | "IDREF" | "ENTITY" => {
                let kind = match local {
                    "normalizedString" => DerivedStringType::NormalizedString,
                    "token" => DerivedStringType::Token,
                    "language" => DerivedStringType::Language,
                    "Name" => DerivedStringType::Name,
                    "NCName" => DerivedStringType::NcName,
                    "NMTOKEN" => DerivedStringType::NmToken,
                    "ID" => DerivedStringType::Id,
                    "IDREF" => DerivedStringType::IdRef,
                    _ => DerivedStringType::Entity,
                };
                let s = if kind == DerivedStringType::NormalizedString {
                    text.replace(['\t', '\r', '\n'], " ")
                } else {
                    super::lexical::normalize_space(text)
                };
                Atomic::DerivedString(s.into(), kind)
            }
            _ => return Err(bad()),
        };
        Ok(atom)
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
            | Atomic::DerivedString(s, _)
            | Atomic::AnyUri(s) => OwnedValue::Str(s.clone()),
            Atomic::Boolean(b) => OwnedValue::Bool(*b),
            Atomic::Integer(Integer::Small(i)) => OwnedValue::Int(*i),
            Atomic::Integer(Integer::Big(s)) => OwnedValue::BigInt(s.clone()),
            Atomic::Integer(Integer::Derived(s, _)) => s
                .parse()
                .map(OwnedValue::Int)
                .unwrap_or_else(|_| OwnedValue::BigInt(s.clone())),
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
    /// assert_eq!(Atomic::double(1e6).to_xpath_string(), "1.0E6");
    /// assert_eq!(Atomic::double(1e-7).to_xpath_string(), "1.0E-7");
    /// assert_eq!(Atomic::double(0.000_001).to_xpath_string(), "0.000001");
    /// ```
    pub fn to_xpath_string(&self) -> String {
        match self {
            Atomic::UntypedAtomic(s)
            | Atomic::String(s)
            | Atomic::DerivedString(s, _)
            | Atomic::AnyUri(s) => s.to_string(),
            Atomic::Boolean(b) => {
                if *b { "true" } else { "false" }.to_string()
            }
            Atomic::Integer(i) => i.to_string(),
            Atomic::Decimal(d) => d.to_xpath_string(),
            Atomic::Float(f) => format_xpath_float(*f, 1e-6_f32 as f64),
            Atomic::Double(d) => format_xpath_float(*d, 1e-6),
            Atomic::Duration(d) => d.to_xpath_string(),
            Atomic::DateTime(dt) => write_value_lexical(Value::DateTime(*dt)),
            Atomic::Base64Binary(b) => {
                write_value_lexical(Value::Binary(b, BinaryKind::Base64))
            }
            Atomic::HexBinary(b) => {
                write_value_lexical(Value::Binary(b, BinaryKind::Hex))
            }
            Atomic::QName(q) => write_value_lexical(Value::QName(q.as_name())),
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
            Atomic::UntypedAtomic(s)
            | Atomic::String(s)
            | Atomic::DerivedString(s, _) => parse_xpath_f64(s),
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
            | Atomic::DerivedString(s, _)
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
    /// `-0.0 == 0.0`. The two binary types share a value space too, as
    /// in XPath 4.0; the maps of XPath 3.1 keep them apart.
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
                | Atomic::DerivedString(a, _)
                | Atomic::UntypedAtomic(a)
                | Atomic::AnyUri(a),
                Atomic::String(b)
                | Atomic::DerivedString(b, _)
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
            (
                exact @ (Atomic::Integer(_) | Atomic::Decimal(_)),
                approx @ (Atomic::Float(_) | Atomic::Double(_)),
            )
            | (
                approx @ (Atomic::Float(_) | Atomic::Double(_)),
                exact @ (Atomic::Integer(_) | Atomic::Decimal(_)),
            ) => {
                let Ok(f) = approx.to_f64() else {
                    return false;
                };
                if !f.is_finite() {
                    return false;
                }
                if f == 0.0 {
                    return exact.to_xpath_string() == "0";
                }
                // A binary fraction with denominator 2^n needs n
                // decimal places. Compare without rounding the exact
                // key to f64.
                let bits = f.to_bits();
                let exponent = ((bits >> 52) & 0x7ff) as usize;
                let mantissa = (bits & ((1 << 52) - 1))
                    | (u64::from(exponent != 0) << 52);
                let places = 1075usize.saturating_sub(
                    exponent.max(1) + mantissa.trailing_zeros() as usize,
                );
                exact.to_xpath_string() == format!("{f:.places$}")
            }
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
            (Atomic::DateTime(a), Atomic::DateTime(b)) => {
                a.kind == b.kind
                    && a.tz_minutes.is_some() == b.tz_minutes.is_some()
                    && datetime_to_utc_nanos(a) == datetime_to_utc_nanos(b)
            }
            (
                Atomic::Base64Binary(a) | Atomic::HexBinary(a),
                Atomic::Base64Binary(b) | Atomic::HexBinary(b),
            ) => a == b,
            (Atomic::QName(a), Atomic::QName(b)) => {
                a.as_name().is(b.as_name().uri(), b.as_name().local_name())
            }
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

/// Parses an XSD `xs:date`, `xs:time`, or `xs:dateTime` lexical value
/// into an [`exi::DateTime`].
///
/// ```
/// use exege::xdm::parse_date_time;
/// use exi::DateTimeKind;
/// let d = parse_date_time(DateTimeKind::Date, "2026-12-19Z")?;
/// assert_eq!((d.year, d.month, d.day, d.tz_minutes), (2026, 12, 19, Some(0)));
/// let dt = parse_date_time(DateTimeKind::DateTime, "2026-12-19T08:30:15.5+02:00")?;
/// assert_eq!((dt.hour, dt.minute, dt.second, dt.tz_minutes), (8, 30, 15, Some(120)));
/// let t = parse_date_time(DateTimeKind::Time, "14:05:00")?;
/// assert_eq!((t.hour, t.minute, t.second, t.tz_minutes), (14, 5, 0, None));
/// # Ok::<(), exege::Error>(())
/// ```
pub fn parse_date_time(kind: DateTimeKind, s: &str) -> Result<DateTime> {
    let raw = trim_xml_ws(s);
    match kind {
        DateTimeKind::Date => {
            let (date_str, tz) = split_tz(raw)?;
            let (year, month, day) = parse_date_part(date_str)?;
            Ok(DateTime {
                kind,
                year,
                month,
                day,
                hour: 0,
                minute: 0,
                second: 0,
                fraction: None,
                tz_minutes: tz,
            })
        }
        DateTimeKind::Time => {
            let (time_str, tz) = split_tz(raw)?;
            let (hour, minute, second, fraction) = parse_time_part(time_str)?;
            Ok(DateTime {
                kind,
                year: 0,
                month: 1,
                day: 1,
                hour: hour % 24,
                minute,
                second,
                fraction,
                tz_minutes: tz,
            })
        }
        DateTimeKind::DateTime => {
            let Some((date_str, rest)) = raw.split_once('T') else {
                return Err(Error::new(
                    ErrorCode::Forg0001,
                    format!("invalid xs:dateTime: {s:?}"),
                ));
            };
            let (time_str, tz) = split_tz(rest)?;
            let (year, month, day) = parse_date_part(date_str)?;
            let (hour, minute, second, fraction) = parse_time_part(time_str)?;
            let (year, month, day) = if hour == 24 {
                civil_from_days(days_from_civil(year, month, day) + 1)?
            } else {
                (year, month, day)
            };
            Ok(DateTime {
                kind,
                year,
                month,
                day,
                hour: hour % 24,
                minute,
                second,
                fraction,
                tz_minutes: tz,
            })
        }
        _ => {
            let (text, tz_minutes) = split_tz(raw)?;
            let invalid =
                || Error::new(ErrorCode::Forg0001, "invalid Gregorian date");
            let full = match kind {
                DateTimeKind::GYear => format!("{text}-01-01"),
                DateTimeKind::GYearMonth => format!("{text}-01"),
                DateTimeKind::GMonth => format!(
                    "2000-{}-01",
                    text.strip_prefix("--").ok_or_else(invalid)?
                ),
                DateTimeKind::GMonthDay => format!(
                    "2000-{}",
                    text.strip_prefix("--").ok_or_else(invalid)?
                ),
                DateTimeKind::GDay => format!(
                    "2000-01-{}",
                    text.strip_prefix("---").ok_or_else(invalid)?
                ),
                _ => unreachable!(),
            };
            let (year, month, day) = parse_date_part(&full)?;
            Ok(DateTime {
                kind,
                year,
                month,
                day,
                hour: 0,
                minute: 0,
                second: 0,
                fraction: None,
                tz_minutes,
            })
        }
    }
}

fn split_tz(s: &str) -> Result<(&str, Option<i16>)> {
    if let Some(base) = s.strip_suffix('Z') {
        return Ok((base, Some(0)));
    }
    if s.len() >= 6 {
        let sign_idx = s.len() - 6;
        let sign = s.as_bytes()[sign_idx];
        if (sign == b'+' || sign == b'-') && s.as_bytes()[sign_idx + 3] == b':'
        {
            if !s.as_bytes()[sign_idx + 1..sign_idx + 3]
                .iter()
                .chain(&s.as_bytes()[sign_idx + 4..])
                .all(u8::is_ascii_digit)
            {
                return Err(Error::new(
                    ErrorCode::Forg0001,
                    "invalid timezone digits",
                ));
            }
            let h: i16 =
                s[sign_idx + 1..sign_idx + 3].parse().map_err(|_| {
                    Error::new(ErrorCode::Forg0001, "invalid timezone hour")
                })?;
            let m: i16 = s[sign_idx + 4..].parse().map_err(|_| {
                Error::new(ErrorCode::Forg0001, "invalid timezone minute")
            })?;
            if h > 14 || m > 59 || (h == 14 && m != 0) {
                return Err(Error::new(
                    ErrorCode::Forg0001,
                    "timezone out of range",
                ));
            }
            let total = h * 60 + m;
            return Ok((
                &s[..sign_idx],
                Some(if sign == b'-' { -total } else { total }),
            ));
        }
    }
    Ok((s, None))
}

fn parse_date_part(s: &str) -> Result<(i64, u8, u8)> {
    let (neg, rest) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s),
    };
    let mut parts = rest.split('-');
    let (Some(ys), Some(ms), Some(ds), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(Error::new(
            ErrorCode::Forg0001,
            format!("invalid date: {s:?}"),
        ));
    };
    if ys.len() < 4
        || ms.len() != 2
        || ds.len() != 2
        || (ys.len() > 4 && ys.starts_with('0'))
        || !ys
            .bytes()
            .chain(ms.bytes())
            .chain(ds.bytes())
            .all(|c| c.is_ascii_digit())
    {
        return Err(Error::new(
            ErrorCode::Forg0001,
            format!("invalid date digits: {s:?}"),
        ));
    }
    let y: i64 = ys
        .parse()
        .map_err(|_| Error::new(ErrorCode::Fodt0001, "year overflow"))?;
    let m: u8 = ms.parse().map_err(|_| {
        Error::new(ErrorCode::Forg0001, format!("invalid month: {ms:?}"))
    })?;
    let d: u8 = ds.parse().map_err(|_| {
        Error::new(ErrorCode::Forg0001, format!("invalid day: {ds:?}"))
    })?;
    let year = if neg { -y } else { y };
    if !(1..=12).contains(&m) || d < 1 || d > days_in_month(year, m) {
        return Err(Error::new(
            ErrorCode::Forg0001,
            format!("date out of range: {s:?}"),
        ));
    }
    check_day(days_from_civil(year, m, d))?;
    Ok((year, m, d))
}

type TimePart = (u8, u8, u8, Option<(u64, u8)>);

fn parse_time_part(s: &str) -> Result<TimePart> {
    let (hms, frac_str) = match s.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (s, None),
    };
    let mut parts = hms.split(':');
    let (Some(hs), Some(ms), Some(ss), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(Error::new(
            ErrorCode::Forg0001,
            format!("invalid time: {s:?}"),
        ));
    };
    if hs.len() != 2
        || ms.len() != 2
        || ss.len() != 2
        || !hs
            .bytes()
            .chain(ms.bytes())
            .chain(ss.bytes())
            .all(|c| c.is_ascii_digit())
    {
        return Err(Error::new(
            ErrorCode::Forg0001,
            format!("invalid time digits: {s:?}"),
        ));
    }
    let h: u8 = hs.parse().map_err(|_| {
        Error::new(ErrorCode::Forg0001, format!("invalid hour: {hs:?}"))
    })?;
    let m: u8 = ms.parse().map_err(|_| {
        Error::new(ErrorCode::Forg0001, format!("invalid minute: {ms:?}"))
    })?;
    let sec: u8 = ss.parse().map_err(|_| {
        Error::new(ErrorCode::Forg0001, format!("invalid second: {ss:?}"))
    })?;
    if h > 24
        || (h == 24
            && (m != 0
                || sec != 0
                || frac_str.is_some_and(|v| v.bytes().any(|c| c != b'0'))))
        || m > 59
        || sec > 59
    {
        return Err(Error::new(
            ErrorCode::Forg0001,
            format!("time out of range: {s:?}"),
        ));
    }
    let fraction = if let Some(fs) = frac_str {
        if fs.is_empty() || !fs.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::new(
                ErrorCode::Forg0001,
                format!("invalid fractional seconds: {s:?}"),
            ));
        }
        let mut trimmed = fs.trim_end_matches('0');
        if trimmed.len() > 9 {
            trimmed = &trimmed[..9];
        }
        if trimmed.is_empty() {
            None
        } else {
            let v: u64 = trimmed.parse().map_err(|_| {
                Error::new(ErrorCode::Forg0001, "fraction overflow")
            })?;
            Some((v, trimmed.len() as u8))
        }
    } else {
        None
    };
    Ok((h, m, sec, fraction))
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

pub(crate) fn days_in_month(year: i64, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Converts a Gregorian civil date `(y, m, d)` to days since
/// 1970-01-01 (Howard Hinnant's algorithm).
pub(crate) fn days_from_civil(y: i64, m: u8, d: u8) -> i128 {
    let y = i128::from(y);
    let m = m as i128;
    let d = d as i128;
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = m + if m > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

// Bound each era to a signed 64-bit day count. Year zero is 1 BCE.
// Keep intermediate arithmetic in i128 so overflow is reported.
fn check_day(day: i128) -> Result<()> {
    let epoch = days_from_civil(
        if day < days_from_civil(0, 1, 1) { 0 } else { 1 },
        1,
        1,
    );
    if day.abs_diff(epoch) > i64::MAX as u128 {
        return Err(Error::new(ErrorCode::Fodt0001, "date exceeds day range"));
    }
    Ok(())
}

/// Converts days since 1970-01-01 back to Gregorian `(y, m, d)`.
pub(crate) fn civil_from_days(z: i128) -> Result<(i64, u8, u8)> {
    check_day(z)?;
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = checked_year(if m <= 2 { y + 1 } else { y })?;
    Ok((year, m as u8, d as u8))
}

fn checked_year(year: i128) -> Result<i64> {
    i64::try_from(year)
        .map_err(|_| Error::new(ErrorCode::Fodt0001, "year overflow"))
}

/// Converts an [`exi::DateTime`] to UTC nanoseconds since Unix epoch.
pub(crate) fn datetime_to_utc_nanos(dt: &DateTime) -> i128 {
    // F&O 4.0 fn:compare fills absent Gregorian fields from
    // 1972-01-01T00:00:00. Ignore unused fields in typed EXI values.
    use DateTimeKind::*;
    let days = match dt.kind {
        Time => 0,
        Date | DateTime => days_from_civil(dt.year, dt.month, dt.day),
        GYear => days_from_civil(dt.year, 1, 1),
        GYearMonth => days_from_civil(dt.year, dt.month, 1),
        GMonth => days_from_civil(1972, dt.month, 1),
        GMonthDay => days_from_civil(1972, dt.month, dt.day),
        GDay => days_from_civil(1972, 1, dt.day),
    };
    let tz_secs = (dt.tz_minutes.unwrap_or(0) as i128) * 60;
    if !matches!(dt.kind, Time | DateTime) {
        return (days * 86_400 - tz_secs) * 1_000_000_000;
    }
    let secs = days * 86_400
        + (dt.hour as i128) * 3_600
        + (dt.minute as i128) * 60
        + (dt.second as i128)
        - tz_secs;
    let frac_ns = match dt.fraction {
        Some((val, digits)) => {
            let scale = 9i32 - (digits as i32);
            if scale >= 0 {
                (val as i128) * (POW10_U64[scale as usize] as i128)
            } else {
                (val as i128) / (POW10_U64[(-scale) as usize] as i128)
            }
        }
        None => 0,
    };
    secs * 1_000_000_000 + frac_ns
}

/// Reconstructs an [`exi::DateTime`] from UTC nanoseconds since Unix
/// epoch, preserving `kind` and `tz_minutes`.
pub(crate) fn datetime_from_utc_nanos(
    kind: DateTimeKind,
    utc_nanos: i128,
    tz_minutes: Option<i16>,
) -> Result<DateTime> {
    let local_nanos =
        utc_nanos + (tz_minutes.unwrap_or(0) as i128) * 60_000_000_000;
    let total_secs = local_nanos.div_euclid(1_000_000_000);
    let rem_nanos = local_nanos.rem_euclid(1_000_000_000) as u64;
    let days = total_secs.div_euclid(86_400);
    let day_secs = total_secs.rem_euclid(86_400) as u64;
    let (year, month, day) = if kind == DateTimeKind::Time {
        (0, 1, 1)
    } else {
        civil_from_days(days)?
    };
    let hour = (day_secs / 3_600) as u8;
    let minute = ((day_secs % 3_600) / 60) as u8;
    let second = (day_secs % 60) as u8;
    let fraction = if rem_nanos == 0 || kind == DateTimeKind::Date {
        None
    } else {
        let mut val = rem_nanos;
        let mut digits = 9u8;
        while digits > 0 && val.is_multiple_of(10) {
            val /= 10;
            digits -= 1;
        }
        Some((val, digits))
    };
    Ok(DateTime {
        kind,
        year,
        month,
        day,
        hour: if kind == DateTimeKind::Date { 0 } else { hour },
        minute: if kind == DateTimeKind::Date { 0 } else { minute },
        second: if kind == DateTimeKind::Date { 0 } else { second },
        fraction,
        tz_minutes,
    })
}

/// Adds signed months to a date/dateTime, clamping the day of month.
pub(crate) fn add_months(
    dt: &DateTime,
    delta_months: i128,
) -> Result<DateTime> {
    let total =
        i128::from(dt.year) * 12 + (dt.month as i128 - 1) + delta_months;
    let year = checked_year(total.div_euclid(12))?;
    let month = (total.rem_euclid(12) + 1) as u8;
    let day = dt.day.min(days_in_month(year, month));
    check_day(days_from_civil(year, month, day))?;
    Ok(DateTime { year, month, day, ..*dt })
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

fn format_xpath_float<
    T: Into<f64> + Copy + core::fmt::Display + core::fmt::LowerExp,
>(
    value: T,
    low: f64,
) -> String {
    let x = value.into();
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
    if (low..1e6).contains(&ax) {
        format!("{value}")
    } else {
        let s = format!("{value:e}");
        let (mantissa, exp) = s.split_once('e').unwrap();
        let suffix = if mantissa.contains('.') { "" } else { ".0" };
        format!("{mantissa}{suffix}E{exp}")
    }
}
