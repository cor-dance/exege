// src/xslt/number.rs
//
// Numbering: xsl:number
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Numbering for `xsl:number` (W3C XSLT 4.0 §12).
//!
//! | Rule | Section |
//! |---|---|
//! | `value` items are rounded to integers of any size | §12.2 |
//! | `level` and the ancestor-or-self `from` boundary | §12.3 |
//! | `format` is prefix, tokens, separators, suffix | §12.4 |
//!
//! Numbers are kept as decimal digits, because an `xs:integer` has no
//! upper limit.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::compile::NumberLevel;
use super::pattern::Pattern;
use crate::xdm::{Atomic, Integer, Item, Node, Sequence, XdmNodeKind};
use crate::xpath::eval::{numeric, picture};
use crate::xpath::{BinaryOp, DynamicContext, Expr, HostFunctions};
use crate::{Error, ErrorCode, Result};

fn invalid(detail: &str) -> Error {
    Error::new(ErrorCode::Xtde0980, detail.to_string())
}

/// Checks that `lang` is empty or an `xs:language`.
pub(super) fn check_language(lang: &str, code: ErrorCode) -> Result<()> {
    let valid = lang.split('-').enumerate().all(|(i, part)| {
        (1..=8).contains(&part.len())
            && part.bytes().all(|b| {
                b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit())
            })
    });
    if lang.is_empty() || valid {
        Ok(())
    } else {
        Err(Error::new(code, "xsl:number lang is not a language"))
    }
}

/// The numbers the instruction formats, as decimal digits. In XPath
/// 1.0 compatibility mode a value that is no number gives `NaN`.
pub(super) fn compute<'g>(
    value: Option<&Expr>,
    count: Option<&Pattern>,
    from: Option<&Pattern>,
    level: NumberLevel,
    ctx: &DynamicContext<'_, 'g>,
    host: &dyn HostFunctions<'g>,
) -> Result<Vec<String>> {
    if let Some(value) = value {
        return values(value.evaluate_with_host(ctx, host)?, ctx);
    }
    let Some(Item::Node(node)) = ctx.context_item() else {
        return Err(Error::new(
            ErrorCode::Xtte0990,
            "numbering requires a context node",
        ));
    };
    let Node::Dom { doc, id } = node else {
        return Ok(Vec::new());
    };
    let view = ctx.view(*doc)?;
    let matches = |pattern: &Pattern, id| -> Result<bool> {
        let node = Node::dom(*doc, id);
        let ctx = ctx.clone().with_current_item(node.clone().into());
        let sc = ctx.static_context();
        Ok(pattern
            .matched_priority_with_host(&node, &ctx, sc, host)?
            .is_some())
    };
    let counted = |other| -> Result<bool> {
        match count {
            Some(pattern) => matches(pattern, other),
            None => Ok(view.kind(other) == view.kind(*id)
                && view.global_name(other) == view.global_name(*id)),
        }
    };
    let position = |id| -> Result<String> {
        let mut n = 1u64;
        for sibling in view.preceding_siblings(id) {
            n += u64::from(counted(sibling)?);
        }
        Ok(n.to_string())
    };
    if level == NumberLevel::Any {
        // Everything before the node in document order, and the node.
        let mut root = *id;
        while let Some(parent) = view.parent(root) {
            root = parent;
        }
        let mut n = 0u64;
        let mut next = Some(root);
        while let Some(at) = next {
            if let Some(from) = from {
                if matches(from, at)? {
                    n = 0;
                }
            }
            n += u64::from(counted(at)?);
            if at == *id {
                break;
            }
            next = if view.kind(*id) == Some(XdmNodeKind::Attribute)
                && view.parent(*id) == Some(at)
            {
                Some(*id)
            } else {
                following(&view, at)
            };
        }
        return Ok(if n > 0 {
            alloc::vec![n.to_string()]
        } else {
            Vec::new()
        });
    }
    let mut nums = Vec::new();
    let mut next = Some(*id);
    while let Some(at) = next {
        if counted(at)? && (level == NumberLevel::Multiple || nums.is_empty())
        {
            nums.push(position(at)?);
        }
        if let Some(from) = from {
            if matches(from, at)? {
                break;
            }
        }
        next = view.parent(at);
    }
    nums.reverse();
    Ok(nums)
}

/// The node after `id` in document order, without attributes.
fn following(
    view: &crate::xdm::TreeView<'_, '_>,
    mut id: exi::dom::NodeId,
) -> Option<exi::dom::NodeId> {
    let doc = view.document();
    if let Some(child) = doc.first_child(id) {
        return Some(child);
    }
    loop {
        if let Some(next) = doc.next_sibling(id) {
            return Some(next);
        }
        id = doc.parent(id)?;
    }
}

fn values(seq: Sequence, ctx: &DynamicContext<'_, '_>) -> Result<Vec<String>> {
    let compat = ctx.static_context().is_compat();
    let mut items = ctx.atomize(&seq)?;
    if compat {
        items.truncate(1);
        if items.is_empty() {
            return Ok(alloc::vec!["NaN".into()]);
        }
    }
    let mut out = Vec::with_capacity(items.len());
    for item in &items {
        match numeric::rounded(item) {
            Some(n) if !n.starts_with('-') => out.push(n),
            _ if compat => out.push("NaN".into()),
            _ => return Err(invalid("invalid xsl:number value")),
        }
    }
    Ok(out)
}

/// Adds `start-at` offsets. The last one repeats.
pub(super) fn shift(nums: &mut [String], starts: &[i64]) -> Result<()> {
    for (i, n) in nums.iter_mut().enumerate() {
        let offset = starts[i.min(starts.len() - 1)] - 1;
        if offset == 0 || n == "NaN" {
            continue;
        }
        let sum = numeric::arith(
            BinaryOp::Add,
            &Atomic::Integer(Integer::parse(n)?),
            &Atomic::integer(offset),
        )?
        .to_xpath_string();
        if sum.starts_with('-') {
            return Err(invalid("number out of range"));
        }
        *n = sum;
    }
    Ok(())
}

/// Formats `nums` with the picture `format`.
pub(super) fn format(
    nums: &[String],
    format: &str,
    group: Option<(usize, char)>,
    ordinal: bool,
) -> String {
    // Alternating runs: punctuation first, which may be empty.
    let mut runs = alloc::vec![String::new()];
    for c in format.chars() {
        if c.is_alphanumeric() == (runs.len() % 2 == 1) {
            runs.push(String::new());
        }
        runs.last_mut().unwrap().push(c);
    }
    let prefix = runs[0].clone();
    let suffix = if runs.len() == 1 {
        prefix.clone()
    } else if runs.len() % 2 == 1 {
        runs.pop().unwrap()
    } else {
        String::new()
    };
    let mut out = prefix;
    let last = (runs.len() / 2).saturating_sub(1);
    for (i, n) in nums.iter().enumerate() {
        if i > 0 {
            out.push_str(match runs.get(2 * i.min(last)) {
                Some(sep) if last > 0 => sep,
                _ => ".",
            });
        }
        let token = runs.get(2 * i.min(last) + 1).map_or("1", |t| t);
        out.push_str(&one(n, token, group, ordinal));
    }
    out.push_str(&suffix);
    out
}

fn one(
    n: &str,
    token: &str,
    group: Option<(usize, char)>,
    ordinal: bool,
) -> String {
    use crate::xpath::regex::zero_digit;
    if n == "NaN" {
        return n.into();
    }
    if let Some(text) = picture::sequence(n, token, ordinal) {
        return text;
    }
    let zero = token
        .chars()
        .next()
        .and_then(zero_digit)
        .filter(|&z| token.chars().all(|c| zero_digit(c) == Some(z)));
    let width = if zero.is_some() { token.chars().count() } else { 1 };
    let raw = alloc::format!("{n:0>width$}");
    let mut out = String::new();
    for (i, b) in raw.bytes().enumerate() {
        if let Some((size, sep)) = group {
            if i > 0 && (raw.len() - i) % size == 0 {
                out.push(sep);
            }
        }
        let digit = zero.unwrap_or(48) + u32::from(b - b'0');
        out.extend(char::from_u32(digit));
    }
    if ordinal {
        out.push_str(picture::ordinal_suffix(n));
    }
    out
}
