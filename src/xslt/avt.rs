// src/xslt/avt.rs
//
// XSLT 4.0 attribute and text value templates
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Attribute and text value templates (W3C XSLT 4.0 §5.6–§5.7).
//!
//! Braces interpolate XPath expressions (`{expr}`). Doubled braces
//! `{{` and `}}` emit literal `{` and `}`. String literals and nested
//! `(: ... :)` comments inside `{...}` do not terminate the
//! expression.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::xpath::{
    DynamicContext, Expr, HostFunctions, parse_nested, parser::MAX_NESTING,
};
use crate::{Error, ErrorCode, Result};

/// One segment of a parsed [`ValueTemplate`].
///
/// ```
/// use exege::xslt::ValueTemplate;
/// // All text is one literal part, so nothing needs evaluating.
/// assert!(ValueTemplate::parse("a {{b}}")?.is_literal());
/// assert!(!ValueTemplate::parse("a {b}")?.is_literal());
/// # Ok::<(), exege::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq)]
pub enum TemplatePart {
    Literal(Box<str>),
    Expr(Expr),
}

/// A compiled XSLT attribute value template (AVT) or text value
/// template (TVT).
///
/// ```
/// use exege::xdm::DocSet;
/// use exege::xpath::DynamicContext;
/// use exege::xslt::ValueTemplate;
/// let vt = ValueTemplate::parse("item-{1 + 2}-{{ok}}")?;
/// let ctx = DynamicContext::new(DocSet::new());
/// assert_eq!(vt.evaluate(&ctx)?, "item-3-{ok}");
/// # Ok::<(), exege::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct ValueTemplate {
    parts: Vec<TemplatePart>,
}

impl ValueTemplate {
    /// Parses an attribute or text value template string.
    ///
    /// An unclosed `{` is XTSE0350 and an unescaped `}` is XTSE0370.
    /// Braces around nothing, or only a comment, give nothing.
    ///
    /// ```
    /// use exege::ErrorCode;
    /// use exege::xslt::ValueTemplate;
    /// assert!(ValueTemplate::parse("plain")?.is_literal());
    /// assert_eq!(ValueTemplate::parse("{1 + 2").unwrap_err().code(), ErrorCode::Xtse0350);
    /// assert_eq!(ValueTemplate::parse("}").unwrap_err().code(), ErrorCode::Xtse0370);
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn parse(input: &str) -> Result<Self> {
        Self::parse_nested(input, MAX_NESTING)
    }

    pub(crate) fn parse_nested(input: &str, max: usize) -> Result<Self> {
        let mut parts = Vec::new();
        let mut lit = String::new();
        let bytes = input.as_bytes();
        let mut i = 0usize;

        while i < bytes.len() {
            match bytes[i] {
                b'{' => {
                    if i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                        lit.push('{');
                        i += 2;
                        continue;
                    }
                    if !lit.is_empty() {
                        parts.push(TemplatePart::Literal(
                            core::mem::take(&mut lit).into_boxed_str(),
                        ));
                    }
                    let expr_start = i + 1;
                    let expr_end = find_expr_end(input, expr_start)?;
                    let expr_src = &input[expr_start..expr_end];
                    if !crate::xslt::pattern::skip_comments(expr_src)
                        .is_empty()
                    {
                        parts.push(TemplatePart::Expr(parse_nested(
                            expr_src, max,
                        )?));
                    }
                    i = expr_end + 1;
                }
                b'}' => {
                    if i + 1 < bytes.len() && bytes[i + 1] == b'}' {
                        lit.push('}');
                        i += 2;
                    } else {
                        return Err(Error::new(
                            ErrorCode::Xtse0370,
                            format!("unmatched '}}' at byte {i}"),
                        ));
                    }
                }
                _ => {
                    let ch = input[i..].chars().next().expect("valid UTF-8");
                    lit.push(ch);
                    i += ch.len_utf8();
                }
            }
        }
        if !lit.is_empty() {
            parts.push(TemplatePart::Literal(lit.into_boxed_str()));
        }
        Ok(ValueTemplate { parts })
    }

    /// The expressions of the template.
    pub(crate) fn exprs(&self) -> impl Iterator<Item = &Expr> {
        self.parts.iter().filter_map(|p| match p {
            TemplatePart::Expr(e) => Some(e),
            TemplatePart::Literal(_) => None,
        })
    }

    /// Tests whether this template has no interpolated expressions.
    ///
    /// ```
    /// use exege::xslt::ValueTemplate;
    /// assert!(ValueTemplate::parse("static {{brace}}")?.is_literal());
    /// assert!(!ValueTemplate::parse("{1}")?.is_literal());
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn is_literal(&self) -> bool {
        self.parts.iter().all(|p| matches!(p, TemplatePart::Literal(_)))
    }

    /// Evaluates the template in `ctx`, joining sequence items with a
    /// single space (XSLT 4.0 §5.7.2).
    ///
    /// ```
    /// use exege::xdm::DocSet;
    /// use exege::xpath::DynamicContext;
    /// use exege::xslt::ValueTemplate;
    /// let vt = ValueTemplate::parse("nums={(1, 2, 3)}")?;
    /// let ctx = DynamicContext::new(DocSet::new());
    /// assert_eq!(vt.evaluate(&ctx)?, "nums=1 2 3");
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn evaluate(&self, ctx: &DynamicContext<'_, '_>) -> Result<String> {
        self.evaluate_inner(ctx, None)
    }

    pub(crate) fn evaluate_with_host<'g>(
        &self,
        ctx: &DynamicContext<'_, 'g>,
        host: &dyn HostFunctions<'g>,
    ) -> Result<String> {
        self.evaluate_inner(ctx, Some(host))
    }

    fn evaluate_inner<'g>(
        &self,
        ctx: &DynamicContext<'_, 'g>,
        host: Option<&dyn HostFunctions<'g>>,
    ) -> Result<String> {
        let mut out = String::new();
        for part in &self.parts {
            match part {
                TemplatePart::Literal(s) => out.push_str(s),
                TemplatePart::Expr(expr) => {
                    let seq = match host {
                        Some(h) => expr.evaluate_with_host(ctx, h)?,
                        None => expr.evaluate(ctx)?,
                    };
                    let atoms = ctx
                        .docs()
                        .atomize_sequence(&seq, ctx.atomization())?;
                    let compat = ctx.static_context().is_compat();
                    let count = if compat { 1 } else { atoms.len() };
                    for (idx, atom) in atoms.iter().take(count).enumerate() {
                        if idx > 0 {
                            out.push(' ');
                        }
                        out.push_str(&atom.to_xpath_string());
                    }
                }
            }
        }
        Ok(out)
    }
}

fn find_expr_end(input: &str, start: usize) -> Result<usize> {
    let bytes = input.as_bytes();
    let mut i = start;
    let mut comment_depth = 0usize;
    let mut in_quote: Option<u8> = None;
    // Braces of map constructors and the like inside the expression.
    let mut depth = 0usize;

    while i < bytes.len() {
        if let Some(q) = in_quote {
            if bytes[i] == q {
                if i + 1 < bytes.len() && bytes[i + 1] == q {
                    i += 2;
                } else {
                    in_quote = None;
                    i += 1;
                }
            } else {
                i += 1;
            }
            continue;
        }
        if comment_depth > 0 {
            if i + 1 < bytes.len() && bytes[i] == b'(' && bytes[i + 1] == b':'
            {
                comment_depth += 1;
                i += 2;
            } else if i + 1 < bytes.len()
                && bytes[i] == b':'
                && bytes[i + 1] == b')'
            {
                comment_depth -= 1;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        match bytes[i] {
            b'\'' | b'"' => {
                in_quote = Some(bytes[i]);
                i += 1;
            }
            b'(' if i + 1 < bytes.len() && bytes[i + 1] == b':' => {
                comment_depth = 1;
                i += 2;
            }
            b'{' => {
                depth += 1;
                i += 1;
            }
            b'}' if depth > 0 => {
                depth -= 1;
                i += 1;
            }
            b'}' => return Ok(i),
            _ => i += 1,
        }
    }
    Err(Error::new(
        ErrorCode::Xtse0350,
        format!("unclosed '{{' at byte {}", start.saturating_sub(1)),
    ))
}
