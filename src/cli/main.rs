// src/cli/main.rs
//
// Command line exege tool
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! `exege`: XPath, XSLT and XQuery from the command line.
//!
//! ```text
//! cargo install --path . --features cli
//! exege help
//! ```
//!
//! The library reads no files by itself. This tool gives it the local
//! files a program names, and nothing from the network.

use std::fmt::Write as _;
use std::process::ExitCode;
use std::time::Instant;

use exege::xdm::{Atomic, DocSet, Item, Node, Sequence, XdmNodeKind};
use exege::xpath::{DynamicContext, StaticContext, parse};
use exi::OwnedName;
use exi::dom::Document;

mod args;
mod entities;
mod files;
mod xpath;
mod xquery;
mod xslt;

use args::Args;

const USAGE: &str = "\
exege: XPath, XSLT and XQuery

usage:
  exege xpath [options] EXPR [IN ...]        evaluate an expression
  exege xslt [options] STYLE.xsl [IN]        transform a document
  exege xquery [options] QUERY.xq [IN]       run a query
  exege xquery [options] -e QUERY [IN]
  exege help | --version

IN is XML or EXI, and `-` is standard input. Without IN there is no
context item, and a stylesheet starts at its template named
xsl:initial-template. xpath takes several files and evaluates the
expression for each.

options:
  -o, --output FILE        write the result here instead of standard output
  -p, --param NAME=VALUE   set a parameter or variable to text, which
                           converts to the type it is declared with
  -x, --expr-param NAME=XPATH
                           set it to the value of an XPath expression
      --max-depth N        how deeply calls may nest (default 3000)
      --time               say how long each step took

xpath options:
  -n, --namespace PREFIX=URI
                           bind a prefix; `=URI` is the namespace of
                           elements without one. The prefixes of the root
                           element of IN are bound already.

xpath and xquery options:
  -m, --method NAME        write the result as xml, xhtml, html, text,
                           json or adaptive

xslt options:
  -t, --template NAME      start at this named template
      --mode NAME          start in this mode
  -d, --output-dir DIR     where xsl:result-document writes (default: the
                           directory of --output, or the current one).
                           Results outside it are refused.
      --assert             check xsl:assert

NAME is a local name or Q{URI}local. Options that take a value also
take it as `--name=value`.

  exege xpath 'count(//item)' feed.xml
  exege xslt -p title=News -o news.html feed.xsl feed.xml
  exege xquery -m json -e 'map { \"n\": count(//item) }' feed.xml
";

type Res<T> = Result<T, Box<dyn std::error::Error>>;

/// Room for deep recursion. Pages are only used as they are touched.
const STACK: usize =
    if cfg!(target_pointer_width = "64") { 1 << 30 } else { 256 << 20 };

/// How deep expressions may nest on that stack.
const NESTING: usize = 2_000;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let work = move || match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("exege: {e}");
            ExitCode::FAILURE
        }
    };
    match std::thread::Builder::new().stack_size(STACK).spawn(work) {
        Ok(thread) => thread.join().unwrap_or(ExitCode::FAILURE),
        Err(e) => {
            eprintln!("exege: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Res<()> {
    let Some(cmd) = args.first() else {
        return Err(format!("no command given\n\n{USAGE}").into());
    };
    let rest = &args[1..];
    match cmd.as_str() {
        "xpath" => xpath::run(&Args::parse(rest, "xpath")?),
        "xslt" => xslt::run(&Args::parse(rest, "xslt")?),
        "xquery" => xquery::run(&Args::parse(rest, "xquery")?),
        "help" | "-h" | "--help" => {
            print!("{USAGE}");
            Ok(())
        }
        "version" | "--version" => {
            println!("exege {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        other => {
            Err(format!("unknown command `{other}` (try `exege help`)").into())
        }
    }
}

/// Says how long steps take, with `--time`.
struct Clock(Option<Instant>);

impl Clock {
    fn new(on: bool) -> Self {
        Clock(on.then(Instant::now))
    }

    fn lap(&mut self, step: &str) {
        if let Some(t) = &mut self.0 {
            eprintln!("exege: {step} {:.1?}", t.elapsed());
            *t = Instant::now();
        }
    }
}

/// Names the file an error is about.
fn within<T>(name: &str, r: Result<T, impl std::fmt::Display>) -> Res<T> {
    r.map_err(|e| format!("{name}: {e}").into())
}

/// The context for an expression or query: `input`, the parameters and
/// access to local files.
fn context(
    a: &Args,
    sc: StaticContext,
    input: Option<Document<'static>>,
) -> Res<DynamicContext<'static, 'static>> {
    let mut docs = DocSet::new().with_strings(files::strings());
    let item = input.map(|doc| {
        let root = doc.document_node();
        Item::Node(Node::dom(docs.add_owned(doc), root))
    });
    let mut ctx = DynamicContext::new(docs)
        .with_static(sc)
        .with_text_resolver(files::resolver())
        .with_module_resolver(files::resolver())
        .with_max_call_depth(a.max_depth)
        .with_max_sequence_len(usize::MAX);
    if let Some(item) = item {
        ctx = ctx.with_context_item(item);
    }
    for (name, value) in params(a)? {
        ctx.bind_var(name, value);
    }
    Ok(ctx)
}

/// The values of `--param` and `--expr-param`.
fn params(a: &Args) -> Res<Vec<(OwnedName, Sequence)>> {
    let mut out = Vec::new();
    for (name, value, is_expr) in &a.params {
        let value = if *is_expr {
            let ctx = DynamicContext::new(
                DocSet::new().with_strings(files::strings()),
            )
            .with_static(static_context()?);
            within(name, parse(value).and_then(|e| e.evaluate(&ctx)))?
        } else {
            Sequence::from(Atomic::untyped(value))
        };
        out.push((args::name(name)?, value));
    }
    Ok(out)
}

/// A static context with the current directory as its base URI.
fn static_context() -> Res<StaticContext> {
    let mut sc = StaticContext::new();
    sc.set_base_uri(Some(&files::directory_uri(".")?));
    sc.set_max_nesting(NESTING);
    Ok(sc)
}

/// Writes a sequence with a serialization method.
fn serialize(
    value: &Sequence,
    method: &str,
    ctx: &DynamicContext<'_, '_>,
) -> exege::Result<String> {
    let mut ctx = ctx.clone();
    ctx.bind_var(OwnedName::new("urn:exege:cli", "v"), value.clone());
    let text = parse(&format!(
        "serialize($Q{{urn:exege:cli}}v, map {{ 'method': '{method}' }})"
    ))?
    .evaluate(&ctx)?;
    let text = text.first().and_then(Item::as_atomic);
    Ok(text.map(Atomic::to_xpath_string).unwrap_or_default())
}

/// Writes items one to a line, for people to read: trees as XML, atomic
/// values as text and everything else in the adaptive form.
fn lines(
    value: &Sequence,
    ctx: &DynamicContext<'_, '_>,
) -> exege::Result<String> {
    let mut out = String::new();
    for item in value.iter() {
        let text = match item {
            Item::Atomic(a) => a.to_xpath_string(),
            Item::Node(n) if is_tree(n, ctx) => {
                serialize(&Sequence::one(item.clone()), "xml", ctx)?
            }
            _ => serialize(&Sequence::one(item.clone()), "adaptive", ctx)?,
        };
        let _ = writeln!(out, "{text}");
    }
    Ok(out)
}

fn is_tree(node: &Node, ctx: &DynamicContext<'_, '_>) -> bool {
    let Some((doc, id)) = node.as_dom() else { return false };
    ctx.docs()
        .get(doc)
        .is_some_and(|v| v.kind(id) != Some(XdmNodeKind::Attribute))
}
