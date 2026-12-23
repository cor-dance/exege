// src/cli/files.rs
//
// Local files for the command-line tool
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//

use std::io::{Read, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::OnceLock;

use exege::xpath::TextResolver;
use exege::xquery::ModuleSource;
use exege::xslt::ResolvedModule;
use exege::{Error, ErrorCode, Result};
use exi::dom::{Document, DocumentBuilder, NodeKind};
use exi::grammar::GrammarSet;
use exi::header::{Sniff, sniff};
use exi::strings::GlobalStrings;
use exi::{Reader, ReaderConfig, Status};

use crate::{Res, entities};

/// The one string pool, which lasts as long as the process.
pub(crate) fn strings() -> &'static GlobalStrings {
    // A pool belongs to its thread, and all work is on one.
    thread_local! {
        static POOL: &'static GlobalStrings = Box::leak(Box::new(
            GlobalStrings::new(Default::default())
                .expect("the default configuration is valid"),
        ));
    }
    POOL.with(|p| *p)
}

/// Reads XML or EXI from a file, or from standard input for `-`.
pub(crate) fn document(name: &str) -> Res<Document<'static>> {
    let url = (name != "-").then(|| uri(name)).transpose()?;
    let bytes = bytes(name)?;
    let mut doc = crate::within(name, tree(&bytes, url.as_deref()))?;
    if let Some(url) = url {
        doc.set_url(&url);
    }
    Ok(doc)
}

/// The bytes of a file, or of standard input for `-`.
fn bytes(name: &str) -> Res<Vec<u8>> {
    if name == "-" {
        let mut out = Vec::new();
        std::io::stdin().lock().read_to_end(&mut out)?;
        return Ok(out);
    }
    crate::within(name, std::fs::read(name))
}

/// The text of a query.
pub(crate) fn text(name: &str) -> Res<String> {
    crate::within(name, decode(&bytes(name)?, None))
}

fn tree(bytes: &[u8], url: Option<&str>) -> Result<Document<'static>> {
    if !matches!(sniff(bytes), Sniff::Exi { .. }) {
        let text = prepared(bytes, url)?;
        let doc = Document::parse_xml(strings(), text.as_bytes())?;
        return match undeclared_entity(&doc) {
            None => Ok(doc),
            Some(name) => Err(Error::new(
                ErrorCode::Fodc0002,
                format!(
                    "&{name}; is not declared, and external DTDs are not \
                     read: declare it in the DOCTYPE"
                ),
            )),
        };
    }
    static SET: OnceLock<GrammarSet> = OnceLock::new();
    let grammars = SET.get_or_init(GrammarSet::schemaless);
    let grammars = grammars.attach(strings())?;
    let mut reader: Reader = Reader::new(ReaderConfig::new(&grammars))?;
    let mut builder = DocumentBuilder::new(strings());
    let mut rest = bytes;
    loop {
        rest = &rest[reader.feed(rest)..];
        if rest.is_empty() {
            reader.end_input();
        }
        if reader.drain(&mut builder)? == Status::End {
            return Ok(builder.finish()?);
        }
    }
}

/// The first entity reference exi left in the tree, whose text would be
/// missing from the result.
fn undeclared_entity(doc: &Document<'_>) -> Option<String> {
    let mut stack: Vec<_> = doc.root().into_iter().collect();
    while let Some(n) = stack.pop() {
        if doc.kind(n) == NodeKind::EntityReference {
            return Some(doc.node_name(n).into());
        }
        stack.extend(doc.children(n));
    }
    None
}

/// XML text in UTF-8, with the local entity files of its DOCTYPE. exi
/// reads UTF-8 and UTF-16, and no other file.
fn prepared(bytes: &[u8], url: Option<&str>) -> Result<String> {
    let mut text = decode(bytes, None)?;
    if let Some(range) = declared_encoding(text.as_bytes()) {
        text.replace_range(range, "UTF-8");
    }
    Ok(match entities::expand(&text, url) {
        Some(expanded) => expanded,
        None => text,
    })
}

/// The text of a local entity file.
pub(crate) fn entity(uri: &str) -> Option<String> {
    decode(&std::fs::read(path(uri).ok()?).ok()?, None).ok()
}

/// The file URI of `href`, relative to the document at `base`.
pub(crate) fn resolve(href: &str, base: Option<&str>) -> Option<String> {
    uri(relative(href, base).ok()?).ok()
}

/// Text in the encoding asked for, or the one its byte order mark or
/// XML declaration names, or UTF-8.
fn decode(bytes: &[u8], encoding: Option<&str>) -> Result<String> {
    let bad = |what: &str| Error::new(ErrorCode::Fout1190, what.to_owned());
    let utf16 = |bytes: &[u8], read: fn([u8; 2]) -> u16| {
        let units = bytes.chunks(2).map(|c| match c {
            [a, b] => read([*a, *b]),
            // Half a unit: an error, as a lone surrogate is.
            _ => 0xD800,
        });
        char::decode_utf16(units)
            .collect::<core::result::Result<String, _>>()
            .map_err(|_| bad("invalid UTF-16"))
    };
    match bytes {
        [0xFF, 0xFE, rest @ ..] => return utf16(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => return utf16(rest, u16::from_be_bytes),
        _ => {}
    }
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let declared = declared_encoding(bytes)
        .and_then(|range| std::str::from_utf8(&bytes[range]).ok());
    let name = encoding.or(declared).unwrap_or("utf-8");
    match name.to_ascii_lowercase().as_str() {
        "utf-8" | "utf8" | "us-ascii" | "ascii" => {
            String::from_utf8(bytes.to_vec()).map_err(|_| bad("invalid UTF-8"))
        }
        "iso-8859-1" | "latin1" => {
            Ok(bytes.iter().map(|&b| char::from(b)).collect())
        }
        "utf-16" | "utf-16be" => utf16(bytes, u16::from_be_bytes),
        "utf-16le" => utf16(bytes, u16::from_le_bytes),
        _ => Err(bad(&format!("unknown encoding {name}"))),
    }
}

/// Where an XML declaration names its encoding.
fn declared_encoding(bytes: &[u8]) -> Option<Range<usize>> {
    let end = bytes.windows(2).position(|w| w == b"?>")?;
    let decl = std::str::from_utf8(&bytes[..end]).ok()?;
    if !decl.starts_with("<?xml ") {
        return None;
    }
    let name = decl.find("encoding")?;
    let start = name + decl[name..].find(['"', '\''])? + 1;
    let quote = char::from(bytes[start - 1]);
    Some(start..start + decl[start..].find(quote)?)
}

/// The file URI of a path.
pub(crate) fn uri(path: impl AsRef<Path>) -> Res<String> {
    let path = std::path::absolute(path)?;
    let text = path.to_str().ok_or("a file name is not UTF-8")?;
    let mut out = String::from("file://");
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~!$&'()*+,;=:@".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    Ok(out)
}

/// The URI of a directory, which ends with a slash.
pub(crate) fn directory_uri(path: impl AsRef<Path>) -> Res<String> {
    let mut out = uri(path)?;
    if !out.ends_with('/') {
        out.push('/');
    }
    Ok(out)
}

/// The path a file URI names. Other schemes are refused, so nothing is
/// read from the network.
fn path(uri: &str) -> std::result::Result<PathBuf, String> {
    let refused = || format!("{uri}: only local files are read");
    let rest = uri.strip_prefix("file:").ok_or_else(refused)?;
    let rest = match rest.strip_prefix("//") {
        Some(rest) => rest.strip_prefix("localhost").unwrap_or(rest),
        None => rest,
    };
    if !rest.starts_with('/') {
        return Err(refused());
    }
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let mut out = Vec::new();
    let mut bytes = rest.bytes();
    while let Some(b) = bytes.next() {
        let hex = |b: Option<u8>| char::from(b?).to_digit(16);
        out.push(match b {
            b'%' => match (hex(bytes.next()), hex(bytes.next())) {
                (Some(a), Some(b)) => (a * 16 + b) as u8,
                _ => return Err(format!("{uri}: invalid escape")),
            },
            b => b,
        });
    }
    String::from_utf8(out)
        .map(PathBuf::from)
        .map_err(|_| format!("{uri}: not UTF-8"))
}

/// The path of `href`, relative to the module at `base`.
fn relative(
    href: &str,
    base: Option<&str>,
) -> std::result::Result<PathBuf, String> {
    let has_scheme = href
        .split_once(':')
        .is_some_and(|(s, _)| !s.is_empty() && !s.contains('/'));
    if has_scheme {
        return path(href);
    }
    let base = base.ok_or_else(|| format!("{href}: no base URI"))?;
    let dir = &base[..base.rfind('/').map_or(0, |i| i + 1)];
    path(&match href.starts_with('/') {
        true => format!("file://{href}"),
        false => format!("{dir}{href}"),
    })
}

/// Finds local files for stylesheets, queries and `fn:doc`.
pub(crate) struct Files;

pub(crate) fn resolver() -> Rc<Files> {
    Rc::new(Files)
}

impl TextResolver for Files {
    fn text(&self, uri: &str, encoding: Option<&str>) -> Result<String> {
        let none = |e: String| Error::new(ErrorCode::Fout1170, e);
        let path = path(uri).map_err(none)?;
        let bytes = std::fs::read(&path)
            .map_err(|e| none(format!("{}: {e}", path.display())))?;
        if matches!(sniff(&bytes), Sniff::Exi { .. }) {
            return Ok(tree(&bytes, None)?.to_xml()?);
        }
        let text = decode(&bytes, encoding)?;
        Ok(entities::expand(&text, Some(uri)).unwrap_or(text))
    }

    fn bytes(&self, uri: &str) -> Result<Vec<u8>> {
        let none = |e: String| Error::new(ErrorCode::Fout1170, e);
        let path = path(uri).map_err(none)?;
        std::fs::read(&path)
            .map_err(|e| none(format!("{}: {e}", path.display())))
    }

    /// The XML files of a directory, by name.
    fn collection(&self, uri: Option<&str>) -> Option<Vec<String>> {
        let dir = std::fs::read_dir(path(uri?).ok()?).ok()?;
        let mut out: Vec<_> = dir
            .filter_map(|entry| Some(entry.ok()?.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "xml"))
            .filter_map(|p| self::uri(p).ok())
            .collect();
        out.sort();
        Some(out)
    }
}

impl exege::xslt::ModuleResolver<'static> for Files {
    /// Modules are kept until the process ends, so one that several
    /// others include is parsed again each time.
    fn resolve<'a>(
        &'a self,
        href: &str,
        base_uri: Option<&str>,
    ) -> Result<ResolvedModule<'a, 'static>> {
        let fail = |e: String| Error::new(ErrorCode::Xtse0165, e);
        let path = relative(href, base_uri).map_err(fail)?;
        let path = std::fs::canonicalize(&path)
            .map_err(|e| fail(format!("{}: {e}", path.display())))?;
        let name = path.to_string_lossy();
        let doc = document(&name).map_err(|e| fail(e.to_string()))?;
        let doc: &'a Document<'static> = Box::leak(Box::new(doc));
        Ok(ResolvedModule {
            uri: doc.url().unwrap_or_default(),
            document: doc,
        })
    }
}

impl exege::xquery::ModuleResolver for Files {
    /// Reads the modules the `at` locations name.
    fn modules(&self, _: &str, hints: &[String]) -> Result<Vec<ModuleSource>> {
        hints
            .iter()
            .map(|at| {
                Ok(ModuleSource {
                    location: Some(at.as_str().into()),
                    text: self.text(at, None)?.into(),
                })
            })
            .collect()
    }
}

/// Writes the result to a file or standard output.
pub(crate) fn write(out: Option<&str>, bytes: &[u8]) -> Res<()> {
    match out {
        None | Some("-") => {
            let mut stdout = std::io::stdout().lock();
            match stdout.write_all(bytes).and_then(|()| stdout.flush()) {
                // The reader has all it wants, as `head` does.
                Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
                r => Ok(r?),
            }
        }
        Some(name) => crate::within(name, std::fs::write(name, bytes)),
    }
}

/// Writes the result document `uri`, which must be below `dir`.
pub(crate) fn write_below(dir: &Path, uri: &str, bytes: &[u8]) -> Res<()> {
    let outside = || format!("{uri}: outside the output directory");
    let path = path(uri)?;
    let dir = std::path::absolute(dir)?;
    let rest = path.strip_prefix(&dir).map_err(|_| outside())?;
    let plain = |c| matches!(c, std::path::Component::Normal(_));
    if rest.as_os_str().is_empty() || !rest.components().all(plain) {
        return Err(outside().into());
    }
    std::fs::create_dir_all(&dir)?;
    let real = std::fs::canonicalize(&dir)?;
    // A link in the directory may lead out of it.
    let mut at = dir;
    for part in rest.components() {
        at.push(part);
        if let Ok(p) = std::fs::canonicalize(&at) {
            if !p.starts_with(&real) {
                return Err(outside().into());
            }
        } else if at.symlink_metadata().is_ok() {
            return Err(outside().into());
        }
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    crate::within(&path.to_string_lossy(), std::fs::write(&path, bytes))
}
