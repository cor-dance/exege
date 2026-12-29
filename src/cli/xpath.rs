// src/cli/xpath.rs
//
// The xpath command
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//

use exege::xpath::parse_nested;
use exi::dom::Document;

use crate::args::Args;
use crate::{Clock, NESTING, Res, context, files, lines, serialize, within};

pub(crate) fn run(a: &Args) -> Res<()> {
    let Some((text, inputs)) = a.files.split_first() else {
        return Err("xpath needs an expression".into());
    };
    let mut clock = Clock::new(a.time);
    let expr = parse_nested(text, NESTING)?;
    clock.lap("compiled");
    if inputs.is_empty() {
        let out = evaluate(a, &expr, None)?;
        clock.lap("evaluated");
        return files::write(a.out.as_deref(), out.as_bytes());
    }
    let mut out = String::new();
    for name in inputs {
        let doc = files::document(name)?;
        clock.lap("parsed");
        out.push_str(&within(name, evaluate(a, &expr, Some(doc)))?);
        clock.lap("evaluated");
    }
    files::write(a.out.as_deref(), out.as_bytes())
}

fn evaluate(
    a: &Args,
    expr: &exege::xpath::Expr,
    input: Option<Document<'static>>,
) -> Res<String> {
    let mut sc = crate::static_context()?;
    if let Some(doc) = &input {
        for (prefix, uri) in root_namespaces(doc) {
            sc.bind_namespace(&prefix, &uri);
        }
    }
    for (prefix, uri) in &a.namespaces {
        match prefix.as_str() {
            "" => sc.set_default_element_namespace(uri),
            prefix => sc.bind_namespace(prefix, uri),
        }
    }
    let ctx = context(a, sc, input)?;
    let value = expr.evaluate(&ctx)?;
    Ok(match &a.method {
        Some(m) => serialize(&value, m, &ctx)? + "\n",
        None => lines(&value, &ctx)?,
    })
}

/// The prefixes in scope on the root element.
fn root_namespaces(doc: &Document<'_>) -> Vec<(String, String)> {
    let Some(root) = doc.root() else { return Vec::new() };
    exege::xdm::TreeView::new(doc)
        .namespace_nodes(root)
        .into_iter()
        .filter_map(|ns| Some((ns.prefix()?.into(), ns.uri().into())))
        .filter(|(prefix, _): &(String, String)| prefix != "xml")
        .collect()
}
