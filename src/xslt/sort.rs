// src/xslt/sort.rs
//
// Copyright © 2026 Arc Riley <arcriley@gmail.com>
//
// Licensed under the Apache License, Version 2.0
// <https://apache.org> or the MIT License
// <https://opensource.org>, at your option.
// This file may not be copied, modified, or distributed except
// according to those terms. This program is distributed without
// warranty of any kind.

//! Sorting for `xsl:sort` (XSLT 4.0 §13) and the key order of
//! `xsl:merge` (§15).
//!
//! | Rule | Here |
//! |---|---|
//! | `lang`, `order`, `collation`, `case-order` and `data-type` are value templates, evaluated once for a sort | [`OrderSpec::resolve`] |
//! | A wrong value is XTSE0020 when it is fixed, XTDE0030 when it is computed | `checked` |
//! | An unknown collation is XTDE1035 | [`OrderSpec::resolve`] |
//! | An empty key comes before every other, and NaN before every other number | [`Order::compare`] |
//! | A key can be a sequence, as XSLT 4.0 allows | [`Key`] |
//! | Keys that `lt` cannot compare are XTDE1030, or XTDE2210 for a merge | [`Order::compare`] |

use alloc::borrow::ToOwned;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cmp::Ordering;

use exi::dom::Document;
use exi::dom::NodeId;

use crate::xdm::{Atomic, Item, Sequence};
use crate::xpath::eval::{Collation, compare_atomic, resolve_ref};
use crate::xpath::{DynamicContext, HostFunctions};
use crate::xslt::avt::ValueTemplate;
use crate::{Error, ErrorCode, Result};

/// The ordering attributes of `xsl:sort` or `xsl:merge-key`.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct OrderSpec {
    order: Option<ValueTemplate>,
    data_type: Option<ValueTemplate>,
    case_order: Option<ValueTemplate>,
    lang: Option<ValueTemplate>,
    collation: Option<ValueTemplate>,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Auto,
    Text,
    Number,
}

/// The evaluated order of one sort key.
#[derive(Clone)]
pub(crate) struct Order {
    pub descending: bool,
    kind: Kind,
    collation: Collation,
}

/// The value of one sort key: a sequence, compared item by item, the
/// shorter first.
#[derive(Clone, Debug)]
pub(crate) struct Key(Vec<Part>);

#[derive(Clone, Debug)]
enum Part {
    Number(f64),
    /// A value, and for a string its collation key unless the order is
    /// by codepoint. Comparing keys is much faster than collating.
    Value(Atomic, Option<Vec<u8>>),
}

fn checked(name: &str, value: &str, code: ErrorCode) -> Result<()> {
    let ok = match name {
        "order" => matches!(value, "ascending" | "descending"),
        "case-order" => matches!(value, "upper-first" | "lower-first"),
        // A QName in a namespace is an extension, which sorts as text.
        "data-type" => {
            matches!(value, "text" | "number")
                || value
                    .split_once(':')
                    .is_some_and(|(p, l)| !p.is_empty() && !l.is_empty())
        }
        "lang" => {
            value.is_empty()
                || value.split('-').enumerate().all(|(i, part)| {
                    (1..=8).contains(&part.len())
                        && part.chars().all(|c| {
                            c.is_ascii_alphabetic()
                                || i > 0 && c.is_ascii_digit()
                        })
                })
        }
        _ => true,
    };
    if ok {
        return Ok(());
    }
    Err(Error::new(code, format!("invalid {name} {value:?}")))
}

impl OrderSpec {
    /// Reads the attributes of `el`.
    pub(crate) fn compile(doc: &Document<'_>, el: NodeId) -> Result<Self> {
        let read = |name: &str| -> Result<Option<ValueTemplate>> {
            let Some(raw) = doc.attribute(el, name) else {
                return Ok(None);
            };
            let template = ValueTemplate::parse(&raw)?;
            if template.is_literal() {
                checked(name, raw.trim(), ErrorCode::Xtse0020)?;
            }
            Ok(Some(template))
        };
        Ok(OrderSpec {
            order: read("order")?,
            data_type: read("data-type")?,
            case_order: read("case-order")?,
            lang: read("lang")?,
            collation: read("collation")?,
        })
    }

    /// Evaluates the attributes in the context of the instruction.
    pub(crate) fn resolve<'g>(
        &self,
        ctx: &DynamicContext<'_, 'g>,
        host: &dyn HostFunctions<'g>,
    ) -> Result<Order> {
        let read = |name: &str,
                    template: &Option<ValueTemplate>|
         -> Result<Option<String>> {
            let Some(t) = template else { return Ok(None) };
            let value = t.evaluate_with_host(ctx, host)?.trim().to_owned();
            checked(name, &value, ErrorCode::Xtde0030)?;
            Ok(Some(value))
        };
        let order = read("order", &self.order)?;
        let kind = match read("data-type", &self.data_type)?.as_deref() {
            None => Kind::Auto,
            Some("number") => Kind::Number,
            Some(_) => Kind::Text,
        };
        let case_order = read("case-order", &self.case_order)?;
        let lang = read("lang", &self.lang)?;
        let collation = match read("collation", &self.collation)? {
            Some(uri) => {
                let unknown = || {
                    Error::new(
                        ErrorCode::Xtde1035,
                        format!("unknown collation {uri:?}"),
                    )
                };
                let base = ctx.static_context().base_uri();
                let absolute =
                    resolve_ref(&uri, base).map_err(|_| unknown())?;
                Collation::resolve(&absolute).map_err(|_| unknown())?
            }
            None if case_order.is_some() || lang.is_some() => {
                Collation::language(
                    lang.as_deref().unwrap_or_default(),
                    case_order.as_deref() == Some("upper-first"),
                )
            }
            None => {
                Collation::resolve(ctx.static_context().default_collation())?
            }
        };
        Ok(Order {
            descending: order.as_deref() == Some("descending"),
            kind,
            collation,
        })
    }
}

impl Key {
    /// The key as `fn:current-merge-key` gives it.
    pub(crate) fn into_items(self) -> Sequence {
        self.0
            .into_iter()
            .map(|part| match part {
                Part::Number(n) => Item::from(Atomic::double(n)),
                Part::Value(v, _) => Item::from(v),
            })
            .collect()
    }

    /// The key `value` gives under `order`. XSLT 1.0 takes the first
    /// item only.
    pub(crate) fn new(
        value: &Sequence,
        order: &Order,
        ctx: &DynamicContext<'_, '_>,
    ) -> Result<Key> {
        let mut atoms =
            ctx.docs().atomize_sequence(value, ctx.atomization())?;
        if ctx.static_context().is_compat() {
            atoms.truncate(1);
        }
        if atoms.is_empty() && order.kind == Kind::Number {
            return Ok(Key(alloc::vec![Part::Number(f64::NAN)]));
        }
        let part = |atom: Atomic| match order.kind {
            Kind::Number => Part::Number(atom.to_f64().unwrap_or(f64::NAN)),
            Kind::Text => order.value(Atomic::string(&atom.to_xpath_string())),
            Kind::Auto => match atom {
                Atomic::UntypedAtomic(s) => order.value(Atomic::string(&s)),
                other => order.value(other),
            },
        };
        Ok(Key(atoms.into_iter().map(part).collect()))
    }
}

impl Order {
    fn value(&self, atom: Atomic) -> Part {
        let key = text(&atom)
            .filter(|_| self.collation != Collation::Codepoint)
            .map(|s| self.collation.key(s));
        Part::Value(atom, key)
    }

    /// Whether two merge sources put keys in one order.
    pub(crate) fn same(&self, other: &Order) -> bool {
        self.descending == other.descending
            && self.kind == other.kind
            && self.collation == other.collation
    }

    /// Compares two keys. `code` is the error for keys of types that
    /// have no common order.
    pub(crate) fn compare(
        &self,
        a: &Key,
        b: &Key,
        code: ErrorCode,
    ) -> Result<Ordering> {
        let mut order = a.0.len().cmp(&b.0.len());
        for (a, b) in a.0.iter().zip(&b.0) {
            let one = match (a, b) {
                (Part::Number(x), Part::Number(y)) => numbers(*x, *y),
                (Part::Value(_, Some(x)), Part::Value(_, Some(y))) => x.cmp(y),
                (Part::Value(x, _), Part::Value(y, _)) => {
                    self.values(x, y, code)?
                }
                _ => return Err(incomparable(code)),
            };
            if one != Ordering::Equal {
                order = one;
                break;
            }
        }
        Ok(if self.descending { order.reverse() } else { order })
    }

    fn values(
        &self,
        a: &Atomic,
        b: &Atomic,
        code: ErrorCode,
    ) -> Result<Ordering> {
        if let (Some(x), Some(y)) = (text(a), text(b)) {
            return Ok(self.collation.compare(x, y));
        }
        let nan = |v: &Atomic| {
            v.atomic_type().is_numeric()
                && v.to_f64().is_ok_and(|n| n.is_nan())
        };
        if a.atomic_type().is_numeric() && b.atomic_type().is_numeric() {
            match (nan(a), nan(b)) {
                (true, true) => return Ok(Ordering::Equal),
                (true, false) => return Ok(Ordering::Less),
                (false, true) => return Ok(Ordering::Greater),
                _ => {}
            }
        }
        compare_atomic(a, b, false)
            .ok()
            .flatten()
            .ok_or_else(|| incomparable(code))
    }
}

fn incomparable(code: ErrorCode) -> Error {
    Error::new(code, "sort keys cannot be compared")
}

fn text(a: &Atomic) -> Option<&str> {
    match a {
        Atomic::String(s)
        | Atomic::DerivedString(s, _)
        | Atomic::UntypedAtomic(s)
        | Atomic::AnyUri(s) => Some(s),
        _ => None,
    }
}

fn numbers(a: f64, b: f64) -> Ordering {
    match (a.is_nan(), b.is_nan()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => a.partial_cmp(&b).unwrap_or(Ordering::Equal),
    }
}

/// Sorts `entries` stably by their keys.
pub(crate) fn sort<T>(
    entries: &mut [(Vec<Key>, T)],
    orders: &[Order],
    code: ErrorCode,
) -> Result<()> {
    let mut error = None;
    entries.sort_by(|(a, _), (b, _)| {
        for (order, (a, b)) in orders.iter().zip(a.iter().zip(b)) {
            match order.compare(a, b, code) {
                Ok(Ordering::Equal) => {}
                Ok(other) => return other,
                Err(e) => {
                    error.get_or_insert(e);
                    return Ordering::Equal;
                }
            }
        }
        Ordering::Equal
    });
    error.map_or(Ok(()), Err)
}
