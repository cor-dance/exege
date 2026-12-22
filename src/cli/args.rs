// src/cli/args.rs
//
// Command-line arguments
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//

use exi::OwnedName;

use crate::Res;

pub(crate) struct Args {
    pub(crate) files: Vec<String>,
    pub(crate) out: Option<String>,
    pub(crate) out_dir: Option<String>,
    /// Name, value, and whether the value is an expression.
    pub(crate) params: Vec<(String, String, bool)>,
    pub(crate) namespaces: Vec<(String, String)>,
    pub(crate) method: Option<String>,
    pub(crate) expr: Option<String>,
    pub(crate) template: Option<OwnedName>,
    pub(crate) mode: Option<OwnedName>,
    pub(crate) assert: bool,
    pub(crate) max_depth: usize,
    pub(crate) time: bool,
}

const METHODS: [&str; 6] =
    ["xml", "xhtml", "html", "text", "json", "adaptive"];

impl Args {
    /// Reads the arguments of the command `cmd`.
    pub(crate) fn parse(args: &[String], cmd: &str) -> Res<Args> {
        let mut a = Args {
            files: Vec::new(),
            out: None,
            out_dir: None,
            params: Vec::new(),
            namespaces: Vec::new(),
            method: None,
            expr: None,
            template: None,
            mode: None,
            assert: false,
            max_depth: 3000,
            time: false,
        };
        let mut it = args.iter();
        while let Some(arg) = it.next() {
            if arg == "--" {
                a.files.extend(it.by_ref().cloned());
                break;
            }
            if arg == "-" || !arg.starts_with('-') {
                a.files.push(arg.clone());
                continue;
            }
            // `--name=value` is `--name value`.
            let (x, mut inline) = match arg.split_once('=') {
                Some((k, v)) if k.starts_with("--") => (k, Some(v.to_owned())),
                _ => (arg.as_str(), None),
            };
            let mut value = || match inline.take() {
                Some(v) => Ok(v),
                None => it
                    .next()
                    .cloned()
                    .ok_or_else(|| format!("{x} needs a value")),
            };
            match (x, cmd) {
                ("-o" | "--output", _) => a.out = Some(value()?),
                ("-p" | "--param", _) => {
                    let (name, v) = pair(x, value()?)?;
                    a.params.push((name, v, false));
                }
                ("-x" | "--expr-param", _) => {
                    let (name, v) = pair(x, value()?)?;
                    a.params.push((name, v, true));
                }
                ("--max-depth", _) => {
                    a.max_depth = value()?
                        .parse()
                        .map_err(|_| "--max-depth needs a number")?;
                }
                ("--time", _) => a.time = true,
                ("-n" | "--namespace", "xpath") => {
                    a.namespaces.push(pair(x, value()?)?);
                }
                ("-m" | "--method", "xpath" | "xquery") => {
                    let m = value()?;
                    if !METHODS.contains(&m.as_str()) {
                        return Err(format!(
                            "unknown method `{m}`: use {}",
                            METHODS.join(", ")
                        )
                        .into());
                    }
                    a.method = Some(m);
                }
                ("-e" | "--expr", "xquery") => a.expr = Some(value()?),
                ("-t" | "--template", "xslt") => {
                    a.template = Some(name(&value()?)?);
                }
                ("--mode", "xslt") => a.mode = Some(name(&value()?)?),
                ("-d" | "--output-dir", "xslt") => {
                    a.out_dir = Some(value()?);
                }
                ("--assert", "xslt") => a.assert = true,
                _ => {
                    return Err(format!(
                        "exege {cmd} has no option `{x}` (try `exege help`)"
                    )
                    .into());
                }
            }
            if inline.is_some() {
                return Err(format!("{x} takes no value").into());
            }
        }
        Ok(a)
    }
}

/// Splits `NAME=VALUE`. A `Q{URI}` may hold `=` itself.
fn pair(option: &str, text: String) -> Res<(String, String)> {
    let from = match text.starts_with("Q{") {
        true => text.find('}').unwrap_or(0),
        false => 0,
    };
    let Some(at) = text[from..].find('=') else {
        return Err(format!("{option} needs NAME=VALUE, not `{text}`").into());
    };
    let at = from + at;
    Ok((text[..at].to_owned(), text[at + 1..].to_owned()))
}

/// Reads `local` or `Q{URI}local`.
pub(crate) fn name(text: &str) -> Res<OwnedName> {
    let (uri, local) = match text.strip_prefix("Q{") {
        Some(rest) => rest
            .split_once('}')
            .ok_or_else(|| format!("`{text}` has no `}}`"))?,
        None => ("", text),
    };
    if local.is_empty() || local.contains([':', '{', '}', ' ']) {
        return Err(format!(
            "`{text}` is not a name: use local or Q{{URI}}local"
        )
        .into());
    }
    Ok(OwnedName::new(uri, local))
}
