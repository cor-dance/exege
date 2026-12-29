// src/cli/xslt.rs
//
// The xslt command
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//

use std::path::Path;
use std::rc::Rc;

use exege::xdm::{DocSet, Item, Node};
use exege::xslt::{
    CompileOptions, MessageListener, OutputProperties, ResultDocument,
    Stylesheet, TransformOptions,
};

use exi::OwnedName;

use crate::args::Args;
use crate::{Clock, NESTING, Res, files, within};

/// Writes messages to standard error.
struct Messages;

impl MessageListener for Messages {
    fn message(&self, xml: &str, _terminate: bool) {
        eprintln!("{xml}");
    }
}

pub(crate) fn run(a: &Args) -> Res<()> {
    let (style, input) = match a.files.as_slice() {
        [] => return Err("xslt needs a stylesheet".into()),
        [style] => (style, None),
        [style, input] => (style, Some(input)),
        _ => return Err("give one stylesheet and one input file".into()),
    };
    let mut clock = Clock::new(a.time);
    let sheet = {
        let doc = files::document(style)?;
        let modules = files::Files;
        let mut opts = CompileOptions::new()
            .with_resolver(&modules)
            .with_max_nesting(NESTING);
        if let Some(url) = doc.url() {
            opts = opts.with_base_uri(url);
        }
        for (name, value) in crate::params(a)? {
            opts = opts.with_static_param(name, value);
        }
        within(style, Stylesheet::compile_with(&doc, &opts))?
    };
    clock.lap("compiled");

    let mut docs = DocSet::new().with_strings(files::strings());
    let source = match input {
        Some(name) => {
            let doc = files::document(name)?;
            let root = doc.document_node();
            Some(Node::dom(docs.add_owned(doc), root))
        }
        None => None,
    };
    clock.lap("parsed");

    let out = a.out.as_deref().filter(|o| *o != "-");
    let dir = match (&a.out_dir, out) {
        (Some(dir), _) => Path::new(dir),
        (None, Some(out)) => match Path::new(out).parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        },
        _ => Path::new("."),
    };
    let mut opts = TransformOptions::new()
        .with_text_resolver(files::resolver())
        .with_message_listener(Rc::new(Messages))
        .with_base_output_uri(&files::directory_uri(dir)?)
        .with_assertions(a.assert)
        .with_max_depth(a.max_depth)
        .with_max_output_nodes(usize::MAX)
        .with_max_sequence_len(usize::MAX);
    for (name, value) in crate::params(a)? {
        opts = opts.with_param(name, value);
    }
    if let Some(name) = &a.template {
        opts = opts.with_initial_template(name.clone());
    } else if source.is_none() && a.mode.is_none() {
        let xsl = "http://www.w3.org/1999/XSL/Transform";
        let name = OwnedName::new(xsl, "initial-template");
        opts = opts.with_initial_template(name);
    }
    if let Some(name) = &a.mode {
        opts = opts.with_mode(name.clone());
    }
    let results = within(style, sheet.execute(&docs, source.as_ref(), &opts))?;
    clock.lap("transformed");

    let Some((main, others)) = results.split_first() else { return Ok(()) };
    for other in others {
        let uri = other.uri.as_deref().ok_or("a result has no URI")?;
        files::write_below(dir, uri, &bytes(other, &docs)?)?;
    }
    // A stylesheet that only writes other results has no main one.
    if others.is_empty() || !is_empty(main, &docs) {
        let mut text = bytes(main, &docs)?;
        if a.out.is_none() && text.last().is_some_and(|b| *b != b'\n') {
            text.push(b'\n');
        }
        files::write(a.out.as_deref(), &text)?;
    }
    clock.lap("written");
    Ok(())
}

fn is_empty(result: &ResultDocument, docs: &DocSet<'_, '_>) -> bool {
    match (result.value.len(), result.value.first()) {
        (0, _) => true,
        (1, Some(Item::Node(node))) => node.as_dom().is_some_and(|(d, id)| {
            docs.get(d).is_some_and(|v| v.children(id).is_empty())
        }),
        _ => false,
    }
}

/// A result in the encoding its output definition names. The
/// serializer has written what does not fit as character references.
fn bytes(result: &ResultDocument, docs: &DocSet<'_, '_>) -> Res<Vec<u8>> {
    Ok(encode(result.serialize(docs)?, &result.output)?)
}

fn encode(text: String, output: &OutputProperties) -> Result<Vec<u8>, String> {
    let name = output.get("encoding").unwrap_or("UTF-8");
    let limit = match name.to_ascii_lowercase().as_str() {
        "utf-8" | "utf8" => return Ok(text.into_bytes()),
        "utf-16" | "utf-16be" | "utf-16le" => {
            let little = name.eq_ignore_ascii_case("utf-16le");
            let mark = (name.len() == 6).then_some(0xFEFF);
            let units = mark.into_iter().chain(text.encode_utf16());
            return Ok(units
                .flat_map(|u| match little {
                    true => u.to_le_bytes(),
                    false => u.to_be_bytes(),
                })
                .collect());
        }
        "iso-8859-1" | "latin1" => 0xFF,
        "us-ascii" | "ascii" => 0x7F,
        _ => return Err(format!("cannot write the encoding {name}")),
    };
    text.chars()
        .map(|c| match u32::from(c) {
            n if n <= limit => Ok(n as u8),
            _ => Err(format!("{name} has no {c:?}")),
        })
        .collect()
}
