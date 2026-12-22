// src/cli/xquery.rs
//
// The xquery command
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//

use exege::xdm::Item;
use exege::xquery::Query;

use crate::args::Args;
use crate::{Clock, Res, context, files, serialize, within};

pub(crate) fn run(a: &Args) -> Res<()> {
    let mut sc = crate::static_context()?;
    let (name, text, inputs) = match &a.expr {
        Some(text) => ("query", text.clone(), &a.files[..]),
        None => {
            let Some((name, inputs)) = a.files.split_first() else {
                return Err("xquery needs a query file or -e".into());
            };
            if name != "-" {
                sc.set_base_uri(Some(&files::uri(name)?));
            }
            (name.as_str(), files::text(name)?, inputs)
        }
    };
    let input = match inputs {
        [] => None,
        [one] => Some(one),
        _ => return Err("give one input file".into()),
    };
    let mut clock = Clock::new(a.time);
    let query = within(
        name,
        Query::compile_with(&text, &sc, Some(&*files::resolver())),
    )?;
    clock.lap("compiled");
    let input = input.map(|f| files::document(f)).transpose()?;
    clock.lap("parsed");
    let ctx = context(a, sc, input)?;
    let value = within(name, query.evaluate_in(&ctx))?;
    clock.lap("evaluated");
    let mut out = match &a.method {
        Some(m) => serialize(&value, m, &ctx)?,
        None => query.serialize(&value, &ctx)?,
    };
    // An XML declaration says nothing about a number or a string.
    if !matches!(value.first(), Some(Item::Node(_))) {
        if let Some((_, rest)) =
            out.strip_prefix("<?xml ").and_then(|s| s.split_once("?>"))
        {
            out = rest.to_owned();
        }
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    files::write(a.out.as_deref(), out.as_bytes())
}
