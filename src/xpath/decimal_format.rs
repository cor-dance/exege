// src/xpath/decimal_format.rs
//
// W3C XPath 4.0 decimal formats
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Decimal formats for `fn:format-number` (F&O 4.0 §4.7.1, XPath 4.0
//! §2.1.1 "statically known decimal formats").
//!
//! | Property | Default | Value |
//! |---|---|---|
//! | `decimal-separator` | `.` | marker |
//! | `grouping-separator` | `,` | marker |
//! | `exponent-separator` | `e` | marker |
//! | `percent` | `%` | marker |
//! | `per-mille` | `‰` | marker |
//! | `zero-digit` | `0` | a character whose digit value is zero |
//! | `digit` | `#` | character |
//! | `pattern-separator` | `;` | character |
//! | `minus-sign` | `-` | string |
//! | `infinity` | `Infinity` | string |
//! | `NaN` | `NaN` | string |
//!
//! A marker is the character a picture uses, optionally followed by
//! `:` and the string written in its place, as 4.0 allows:
//! `decimal-separator=".:·"`. The characters a picture uses must all
//! differ (XQST0098), counting the ten digits from `zero-digit`.

use alloc::string::{String, ToString};

use crate::xpath::regex::zero_digit;
use crate::{Error, ErrorCode, Result};

/// A picture character and the string written for it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Marker {
    pub(crate) ch: char,
    pub(crate) out: String,
}

impl Marker {
    fn new(ch: char) -> Self {
        Marker { ch, out: ch.to_string() }
    }
}

/// The properties `fn:format-number` reads its picture with.
///
/// ```
/// use exege::xpath::DecimalFormat;
/// let mut df = DecimalFormat::new();
/// df.set("decimal-separator", ",")?;
/// df.set("grouping-separator", ".")?;
/// df.validate()?;
/// assert_eq!(df.get("decimal-separator").as_deref(), Some(","));
/// # Ok::<(), exege::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct DecimalFormat {
    pub(crate) decimal_separator: Marker,
    pub(crate) grouping_separator: Marker,
    pub(crate) exponent_separator: Marker,
    pub(crate) percent: Marker,
    pub(crate) per_mille: Marker,
    pub(crate) zero_digit: char,
    pub(crate) digit: char,
    pub(crate) pattern_separator: char,
    pub(crate) minus_sign: String,
    pub(crate) infinity: String,
    pub(crate) nan: String,
}

impl Default for DecimalFormat {
    fn default() -> Self {
        DecimalFormat::new()
    }
}

fn bad(property: &str, value: &str) -> Error {
    Error::new(
        ErrorCode::Xqst0097,
        alloc::format!("invalid {property} value {value:?}"),
    )
}

impl DecimalFormat {
    /// Creates the default decimal format.
    ///
    /// ```
    /// use exege::xpath::DecimalFormat;
    /// let df = DecimalFormat::new();
    /// assert_eq!(df.get("infinity").as_deref(), Some("Infinity"));
    /// ```
    pub fn new() -> Self {
        DecimalFormat {
            decimal_separator: Marker::new('.'),
            grouping_separator: Marker::new(','),
            exponent_separator: Marker::new('e'),
            percent: Marker::new('%'),
            per_mille: Marker::new('‰'),
            zero_digit: '0',
            digit: '#',
            pattern_separator: ';',
            minus_sign: "-".into(),
            infinity: "Infinity".into(),
            nan: "NaN".into(),
        }
    }

    /// Sets a property by its XSLT and XQuery name. An unknown
    /// property or a value it cannot take raises XQST0097.
    ///
    /// ```
    /// use exege::ErrorCode;
    /// use exege::xpath::DecimalFormat;
    /// let mut df = DecimalFormat::new();
    /// df.set("percent", "%:pc")?;
    /// assert_eq!(df.get("percent").as_deref(), Some("%:pc"));
    /// let err = df.set("zero-digit", "1").unwrap_err();
    /// assert_eq!(err.code(), ErrorCode::Xqst0097);
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn set(&mut self, property: &str, value: &str) -> Result<()> {
        let single = || {
            let mut chars = value.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => Ok(c),
                _ => Err(bad(property, value)),
            }
        };
        let marker = || {
            let mut chars = value.chars();
            let ch = chars.next().ok_or_else(|| bad(property, value))?;
            let rest = chars.as_str();
            match rest.strip_prefix(':') {
                _ if rest.is_empty() => Ok(Marker::new(ch)),
                Some(out) if !out.is_empty() => {
                    Ok(Marker { ch, out: out.into() })
                }
                _ => Err(bad(property, value)),
            }
        };
        match property {
            "decimal-separator" => self.decimal_separator = marker()?,
            "grouping-separator" => self.grouping_separator = marker()?,
            "exponent-separator" => self.exponent_separator = marker()?,
            "percent" => self.percent = marker()?,
            "per-mille" => self.per_mille = marker()?,
            "zero-digit" => {
                let c = single()?;
                if zero_digit(c) != Some(c as u32) {
                    return Err(bad(property, value));
                }
                self.zero_digit = c;
            }
            "digit" => self.digit = single()?,
            "pattern-separator" => self.pattern_separator = single()?,
            "minus-sign" => self.minus_sign = value.into(),
            "infinity" => self.infinity = value.into(),
            "NaN" => self.nan = value.into(),
            _ => return Err(bad(property, value)),
        }
        Ok(())
    }

    /// Returns a property as [`set`](Self::set) takes it.
    ///
    /// ```
    /// use exege::xpath::DecimalFormat;
    /// assert_eq!(DecimalFormat::new().get("digit").as_deref(), Some("#"));
    /// assert_eq!(DecimalFormat::new().get("colour"), None);
    /// ```
    pub fn get(&self, property: &str) -> Option<String> {
        let marker = |m: &Marker| {
            if m.out.chars().eq(core::iter::once(m.ch)) {
                m.out.clone()
            } else {
                alloc::format!("{}:{}", m.ch, m.out)
            }
        };
        Some(match property {
            "decimal-separator" => marker(&self.decimal_separator),
            "grouping-separator" => marker(&self.grouping_separator),
            "exponent-separator" => marker(&self.exponent_separator),
            "percent" => marker(&self.percent),
            "per-mille" => marker(&self.per_mille),
            "zero-digit" => self.zero_digit.to_string(),
            "digit" => self.digit.to_string(),
            "pattern-separator" => self.pattern_separator.to_string(),
            "minus-sign" => self.minus_sign.clone(),
            "infinity" => self.infinity.clone(),
            "NaN" => self.nan.clone(),
            _ => return None,
        })
    }

    /// Checks that the picture characters all differ, raising
    /// XQST0098 when two share a character.
    ///
    /// ```
    /// use exege::ErrorCode;
    /// use exege::xpath::DecimalFormat;
    /// let mut df = DecimalFormat::new();
    /// df.set("digit", "0")?;
    /// assert_eq!(df.validate().unwrap_err().code(), ErrorCode::Xqst0098);
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn validate(&self) -> Result<()> {
        let zero = self.zero_digit as u32;
        let chars = [
            self.decimal_separator.ch,
            self.grouping_separator.ch,
            self.exponent_separator.ch,
            self.percent.ch,
            self.per_mille.ch,
            self.digit,
            self.pattern_separator,
        ];
        for (i, &c) in chars.iter().enumerate() {
            let digit = (zero..zero + 10).contains(&(c as u32));
            if digit || chars[i + 1..].contains(&c) {
                return Err(Error::new(
                    ErrorCode::Xqst0098,
                    alloc::format!("{c:?} has two roles in a decimal format"),
                ));
            }
        }
        Ok(())
    }

    /// The value of digit `d` (0 to 9) in the zero-digit family.
    pub(crate) fn digit_char(&self, d: u8) -> char {
        char::from_u32(self.zero_digit as u32 + u32::from(d)).unwrap_or('?')
    }

    /// The digit value of `c` in the zero-digit family.
    pub(crate) fn digit_value(&self, c: char) -> Option<u8> {
        let v = (c as u32).checked_sub(self.zero_digit as u32)?;
        (v < 10).then_some(v as u8)
    }
}
