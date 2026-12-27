// src/xpath/eval/library/file.rs
//
// EXPath File Module (`http://expath.org/ns/file`), std-only and
// opt-in via `DynamicContext::with_file_dir`.
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.

use std::borrow::Cow;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use super::binary::{Encoding, decode_bytes, encode_str};
use super::native::Call;
use super::serialize;
use super::*;

/// The namespace of the EXPath File Module.
pub(crate) const FILE_NS: &str = "http://expath.org/ns/file";

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn file_err(local: &str, msg: impl Into<Cow<'static, str>>) -> Error {
    Error::named(FILE_NS, local, msg)
}

fn io_err(e: std::io::Error) -> Error {
    file_err("io-error", e.to_string())
}

fn file_enc(name: Option<String>) -> Result<Encoding> {
    let raw = name.unwrap_or_else(|| "UTF-8".into());
    Encoding::parse(&raw).map_err(|_| {
        file_err("unknown-encoding", format!("unknown encoding '{raw}'"))
    })
}

fn normalize_newlines(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(ch);
        }
    }
    out
}

fn is_valid_xml10_char(c: char) -> bool {
    matches!(
        c as u32,
        0x9 | 0xA | 0xD | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF
    )
}

fn is_valid_xml10(s: &str) -> bool {
    s.chars().all(is_valid_xml10_char)
}

fn replace_invalid_xml10(s: &str) -> String {
    s.chars()
        .map(|c| if is_valid_xml10_char(c) { c } else { '\u{FFFD}' })
        .collect()
}

fn is_cyclic_target(src: &Path, dst: &Path) -> bool {
    if !src.is_dir() {
        return false;
    }
    let Ok(src_canon) = fs::canonicalize(src) else {
        return false;
    };
    let mut cur = dst;
    loop {
        if cur.exists() {
            if let Ok(cur_canon) = fs::canonicalize(cur) {
                return cur_canon.starts_with(&src_canon)
                    && (cur != dst || cur_canon != src_canon);
            }
            return false;
        }
        match cur.parent() {
            Some(p) if p != cur => cur = p,
            _ => return false,
        }
    }
}

/// Converts a `file:` URI into a local filesystem path string, or
/// returns the original string if it is not a `file:` URI.
fn strip_file_uri(s: &str) -> Result<String> {
    let Some(rest) = s.strip_prefix("file:") else {
        return Ok(s.to_string());
    };
    let path_part = rest
        .strip_prefix("///")
        .map(|p| format!("/{p}"))
        .or_else(|| rest.strip_prefix("//localhost/").map(|p| format!("/{p}")))
        .or_else(|| rest.strip_prefix('/').map(|p| format!("/{p}")))
        .ok_or_else(|| {
            file_err("invalid-path", format!("invalid file URI '{s}'"))
        })?;
    let mut out = Vec::with_capacity(path_part.len());
    let bytes = path_part.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) =
                (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
            {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).map_err(|_| {
        file_err("invalid-path", format!("invalid UTF-8 in URI '{s}'"))
    })
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

fn resolve(base: &Path, raw: &str) -> Result<PathBuf> {
    if raw.contains('\0') {
        return Err(file_err("invalid-path", "path contains NUL byte"));
    }
    let decoded = strip_file_uri(raw)?;
    let p = Path::new(&decoded);
    let abs = if p.is_absolute() { p.to_path_buf() } else { base.join(p) };
    Ok(normalize(&abs))
}

fn path_to_uri(path: &Path) -> String {
    let abs = normalize(path);
    let s = abs.to_string_lossy();
    let mut out = String::from("file://");
    if !s.starts_with('/') {
        out.push('/');
    }
    for b in s.bytes() {
        if b.is_ascii_alphanumeric()
            || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~' | b':')
        {
            out.push(b as char);
        } else {
            out.push('%');
            let hi = b >> 4;
            let lo = b & 0x0F;
            out.push(
                (if hi < 10 { b'0' + hi } else { b'A' + hi - 10 }) as char,
            );
            out.push(
                (if lo < 10 { b'0' + lo } else { b'A' + lo - 10 }) as char,
            );
        }
    }
    if abs.is_dir() && !out.ends_with('/') {
        out.push('/');
    }
    out
}

fn dir_string(path: &Path) -> String {
    let mut s = path.to_string_lossy().into_owned();
    if !s.ends_with(std::path::MAIN_SEPARATOR) {
        s.push(std::path::MAIN_SEPARATOR);
    }
    s
}

fn str_seq(s: &str) -> Sequence {
    Sequence::from(Atomic::string(s))
}

fn require_path(c: &Call<'_, '_, '_>, i: usize) -> Result<String> {
    c.string(i)
        .ok_or_else(|| Error::new(ErrorCode::Xpty0004, "expected xs:string"))
}

fn require_parent_exists(target: &Path) -> Result<()> {
    if let Some(parent) = target.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            return Err(file_err(
                "no-dir",
                format!(
                    "parent directory does not exist: {}",
                    parent.display()
                ),
            ));
        }
    }
    Ok(())
}

fn check_not_dir(target: &Path) -> Result<()> {
    if target.is_dir() {
        return Err(file_err(
            "is-dir",
            format!("path is a directory: {}", target.display()),
        ));
    }
    Ok(())
}

fn check_exists_file(target: &Path) -> Result<()> {
    if !target.exists() {
        return Err(file_err(
            "not-found",
            format!("file not found: {}", target.display()),
        ));
    }
    check_not_dir(target)
}

fn check_exists_dir(target: &Path) -> Result<()> {
    if !target.exists() {
        return Err(file_err(
            "not-found",
            format!("directory not found: {}", target.display()),
        ));
    }
    if !target.is_dir() {
        return Err(file_err(
            "no-dir",
            format!("path is not a directory: {}", target.display()),
        ));
    }
    Ok(())
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let mut dp = vec![vec![false; t.len() + 1]; p.len() + 1];
    dp[0][0] = true;
    for i in 1..=p.len() {
        if p[i - 1] == '*' {
            dp[i][0] = dp[i - 1][0];
        }
    }
    for i in 1..=p.len() {
        for j in 1..=t.len() {
            dp[i][j] = match p[i - 1] {
                '*' => dp[i - 1][j] || dp[i][j - 1],
                '?' => dp[i - 1][j - 1],
                ch => dp[i - 1][j - 1] && ch == t[j - 1],
            };
        }
    }
    dp[p.len()][t.len()]
}

fn collect_list(
    root: &Path,
    dir: &Path,
    recursive: bool,
    pattern: Option<&str>,
    out: &mut Vec<String>,
) -> Result<()> {
    let entries = fs::read_dir(dir).map_err(io_err)?;
    for entry in entries {
        let entry = entry.map_err(io_err)?;
        let path = entry.path();
        let rel = path.strip_prefix(root).unwrap_or(&path);
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_dir = path.is_dir();
        if pattern.is_none_or(|p| glob_match(p, &name)) {
            let mut s = rel.to_string_lossy().into_owned();
            if is_dir && !s.ends_with(std::path::MAIN_SEPARATOR) {
                s.push(std::path::MAIN_SEPARATOR);
            }
            out.push(s);
        }
        if recursive && is_dir {
            collect_list(root, &path, true, pattern, out)?;
        }
    }
    Ok(())
}

fn collect_descendants(
    dir: &Path,
    max_depth: Option<i64>,
    depth: i64,
    filter: Option<&Item>,
    recurse: Option<&Item>,
    ctx: &DynamicContext<'_, '_>,
    out: &mut Vec<String>,
) -> Result<()> {
    if max_depth.is_some_and(|m| depth > m) {
        return Ok(());
    }
    let entries = fs::read_dir(dir).map_err(io_err)?;
    for entry in entries {
        let entry = entry.map_err(io_err)?;
        let path = entry.path();
        let is_dir = path.is_dir();
        let s = if is_dir {
            dir_string(&path)
        } else {
            path.to_string_lossy().into_owned()
        };
        let keep = match filter {
            None => true,
            Some(f) => {
                let res = eval_call_item(f, &[str_seq(&s)], ctx, None)?;
                matches!(
                    res.first().and_then(Item::as_atomic),
                    Some(Atomic::Boolean(true))
                )
            }
        };
        if keep {
            out.push(s.clone());
        }
        if is_dir && max_depth.is_none_or(|m| depth < m) {
            let should_recurse = match recurse {
                None => true,
                Some(f) => {
                    let res = eval_call_item(f, &[str_seq(&s)], ctx, None)?;
                    matches!(
                        res.first().and_then(Item::as_atomic),
                        Some(Atomic::Boolean(true))
                    )
                }
            };
            if should_recurse {
                collect_descendants(
                    &path,
                    max_depth,
                    depth + 1,
                    filter,
                    recurse,
                    ctx,
                    out,
                )?;
            }
        }
    }
    Ok(())
}

fn copy_recursive(src: &Path, dst: &Path) -> Result<()> {
    if src.is_dir() {
        let src_canon = fs::canonicalize(src).map_err(io_err)?;
        if dst.exists() {
            let dst_canon = fs::canonicalize(dst).map_err(io_err)?;
            if dst_canon.starts_with(&src_canon) && dst_canon != src_canon {
                return Err(file_err(
                    "cyclic",
                    "cannot copy directory into itself",
                ));
            }
        }
        if dst.is_file() {
            return Err(file_err("exists", "target is an existing file"));
        }
        fs::create_dir_all(dst).map_err(io_err)?;
        for entry in fs::read_dir(src).map_err(io_err)? {
            let entry = entry.map_err(io_err)?;
            let name = entry.file_name();
            copy_recursive(&entry.path(), &dst.join(name))?;
        }
    } else {
        fs::copy(src, dst).map_err(io_err)?;
    }
    Ok(())
}

fn bom_for(enc: Encoding) -> &'static [u8] {
    match enc {
        Encoding::Utf8 => &[0xEF, 0xBB, 0xBF],
        Encoding::Utf16 | Encoding::Utf16Be => &[0xFE, 0xFF],
        Encoding::Utf16Le => &[0xFF, 0xFE],
        _ => &[],
    }
}

fn serialize_items(
    items: &Sequence,
    params_arg: Option<&Sequence>,
    target_empty: bool,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Vec<u8>> {
    let mut args = vec![items.clone()];
    let mut enc_name = None;
    let mut want_bom = false;
    if let Some(seq) = params_arg {
        if !seq.is_empty() {
            if let Some(Item::Map(m)) = seq.first() {
                if let Some(v) = m.get(&Atomic::string("encoding")) {
                    enc_name = v
                        .first()
                        .and_then(Item::as_atomic)
                        .map(Atomic::to_xpath_string);
                }
                if let Some(v) = m.get(&Atomic::string("byte-order-mark")) {
                    want_bom = matches!(
                        v.first().and_then(Item::as_atomic),
                        Some(Atomic::Boolean(true))
                    );
                }
            }
            args.push(seq.clone());
        }
    }
    let text = serialize::call("serialize", &args, ctx)
        .transpose()?
        .and_then(|s| {
            s.first().and_then(Item::as_atomic).map(Atomic::to_xpath_string)
        })
        .unwrap_or_default();
    let enc = enc_name
        .as_deref()
        .map(|e| {
            Encoding::parse(e).map_err(|_| {
                file_err("unknown-encoding", format!("unknown encoding '{e}'"))
            })
        })
        .transpose()?
        .unwrap_or(Encoding::Utf8);
    let mut bytes = encode_str(&text, enc)?;
    if want_bom && target_empty {
        let bom = bom_for(enc);
        if !bom.is_empty() && !bytes.starts_with(bom) {
            let mut with_bom = Vec::with_capacity(bom.len() + bytes.len());
            with_bom.extend_from_slice(bom);
            with_bom.extend_from_slice(&bytes);
            bytes = with_bom;
        }
    }
    Ok(bytes)
}

fn write_bytes(target: &Path, data: &[u8], append: bool) -> Result<()> {
    check_not_dir(target)?;
    require_parent_exists(target)?;
    let mut file = if append {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(target)
            .map_err(io_err)?
    } else {
        fs::File::create(target).map_err(io_err)?
    };
    file.write_all(data).map_err(io_err)?;
    Ok(())
}

fn binary_arg<'a>(c: &'a Call<'_, '_, '_>, i: usize) -> Result<&'a [u8]> {
    match c.atomic(i) {
        Some(Atomic::Base64Binary(b) | Atomic::HexBinary(b)) => Ok(b),
        _ => Err(Error::new(ErrorCode::Xpty0004, "expected binary value")),
    }
}

fn read_text_file(
    target: &Path,
    enc: Option<Encoding>,
    norm: bool,
    fallback: bool,
) -> Result<String> {
    check_exists_file(target)?;
    let bytes = fs::read(target).map_err(io_err)?;
    let detected = match enc {
        Some(e) => e,
        None => {
            if bytes.starts_with(&[0xFE, 0xFF]) {
                Encoding::Utf16Be
            } else if bytes.starts_with(&[0xFF, 0xFE]) {
                Encoding::Utf16Le
            } else {
                Encoding::Utf8
            }
        }
    };
    let text = match decode_bytes(&bytes, detected) {
        Ok(s) => s,
        Err(_) if fallback => String::from_utf8_lossy(&bytes).into_owned(),
        Err(_) => {
            return Err(file_err(
                "io-error",
                "failed to decode file contents",
            ));
        }
    };
    let text = if !is_valid_xml10(&text) {
        if fallback {
            replace_invalid_xml10(&text)
        } else {
            return Err(file_err(
                "io-error",
                "file contains invalid XML 1.0 character",
            ));
        }
    } else {
        text
    };
    Ok(if norm { normalize_newlines(&text) } else { text })
}

struct ReadOpts {
    enc: Option<Encoding>,
    norm: bool,
    fallback: bool,
}

fn parse_read_opts(c: &Call<'_, '_, '_>) -> Result<ReadOpts> {
    let mut opts = ReadOpts { enc: None, norm: true, fallback: false };
    if let Some(first) = c.vals.get(1).and_then(Sequence::first) {
        match first {
            Item::Map(m) => {
                if let Some(v) = m.get(&Atomic::string("encoding")) {
                    if let Some(s) = v.first().and_then(Item::as_atomic) {
                        opts.enc = Some(file_enc(Some(s.to_xpath_string()))?);
                    }
                }
                if let Some(v) = m.get(&Atomic::string("normalize-newlines")) {
                    if let Some(Atomic::Boolean(b)) =
                        v.first().and_then(Item::as_atomic)
                    {
                        opts.norm = *b;
                    }
                }
                if let Some(v) = m.get(&Atomic::string("fallback")) {
                    if let Some(Atomic::Boolean(b)) =
                        v.first().and_then(Item::as_atomic)
                    {
                        opts.fallback = *b;
                    }
                }
            }
            Item::Atomic(a) => {
                opts.enc = Some(file_enc(Some(a.to_xpath_string()))?);
            }
            _ => {}
        }
    }
    if let Some(Atomic::Boolean(b)) = c.atomic(2) {
        opts.fallback = *b;
    }
    Ok(opts)
}

fn system_time_to_datetime(t: SystemTime) -> exi::DateTime {
    let secs = t
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_else(|e| -(e.duration().as_secs() as i64));
    // Convert Unix seconds to civil UTC date-time (Howard Hinnant algorithm).
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = (rem / 3600) as u8;
    let minute = ((rem % 3600) / 60) as u8;
    let second = (rem % 60) as u8;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = (y + if m <= 2 { 1 } else { 0 }) as i32;
    let iso =
        format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z");
    crate::xdm::parse_date_time(exi::DateTimeKind::DateTime, &iso)
        .unwrap_or_else(|_| {
            crate::xdm::parse_date_time(
                exi::DateTimeKind::DateTime,
                "1970-01-01T00:00:00Z",
            )
            .unwrap()
        })
}

fn resolve_path_preserve_slash(base: &Path, raw: &str) -> Result<String> {
    let trailing =
        raw.ends_with('/') || raw.ends_with(std::path::MAIN_SEPARATOR);
    let p = resolve(base, raw)?;
    Ok(if p.is_dir() || trailing {
        dir_string(&p)
    } else {
        p.to_string_lossy().into_owned()
    })
}

fn dir_size_recursive(dir: &Path) -> Result<u64> {
    let mut total = 0u64;
    for entry in fs::read_dir(dir).map_err(io_err)? {
        let entry = entry.map_err(io_err)?;
        let path = entry.path();
        if path.is_dir() {
            total += dir_size_recursive(&path)?;
        } else {
            total += fs::metadata(&path).map_err(io_err)?.len();
        }
    }
    Ok(total)
}

fn make_temp(
    base: &Path,
    prefix: &str,
    suffix: &str,
    dir: Option<&str>,
    is_dir: bool,
) -> Result<String> {
    let parent = match dir {
        Some(d) => {
            let p = resolve(base, d)?;
            check_exists_dir(&p)?;
            p
        }
        None => std::env::temp_dir(),
    };
    let pid = std::process::id();
    for _ in 0..1024 {
        let n = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let name = format!("{prefix}{pid}_{n}{suffix}");
        let candidate = parent.join(name);
        if candidate.exists() {
            continue;
        }
        if is_dir {
            match fs::create_dir(&candidate) {
                Ok(()) => return Ok(dir_string(&candidate)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    continue;
                }
                Err(e) => return Err(io_err(e)),
            }
        } else {
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(_) => return Ok(candidate.to_string_lossy().into_owned()),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    continue;
                }
                Err(e) => return Err(io_err(e)),
            }
        }
    }
    Err(file_err("io-error", "could not create unique temporary path"))
}

pub(super) fn call(name: &str, c: &Call<'_, '_, '_>) -> Result<Sequence> {
    if name == "resolve-path" {
        if let Some(b) = c.string(1) {
            let decoded = strip_file_uri(&b)?;
            if !Path::new(&decoded).is_absolute() {
                return Err(file_err(
                    "is-relative",
                    format!("base path is relative: {b}"),
                ));
            }
        }
    }
    let Some(base) = c.ctx.file_dir() else {
        return Err(untrusted("the file module"));
    };
    match name {
        "dir-separator" => Ok(str_seq(std::path::MAIN_SEPARATOR_STR)),
        "line-separator" => Ok(str_seq("\n")),
        "path-separator" => Ok(str_seq(if cfg!(windows) { ";" } else { ":" })),
        "temp-dir" => Ok(str_seq(&dir_string(&std::env::temp_dir()))),
        "current-dir" => Ok(str_seq(&dir_string(base))),
        "base-dir" => {
            if let Some(uri) = c.ctx.static_ctx.base_uri() {
                if let Ok(path_str) = strip_file_uri(uri) {
                    if uri.starts_with("file:") {
                        let p = Path::new(&path_str);
                        if let Some(parent) = p.parent() {
                            return Ok(str_seq(&dir_string(parent)));
                        }
                    }
                }
            }
            Ok(str_seq(&dir_string(base)))
        }
        "list-roots" => Ok(str_seq("/")),
        "is-absolute" => {
            let raw = require_path(c, 0)?;
            let decoded = strip_file_uri(&raw)?;
            Ok(Sequence::from(Atomic::boolean(
                Path::new(&decoded).is_absolute(),
            )))
        }
        "exists" => {
            let p = resolve(base, &require_path(c, 0)?)?;
            Ok(Sequence::from(Atomic::boolean(p.exists())))
        }
        "is-dir" => {
            let p = resolve(base, &require_path(c, 0)?)?;
            Ok(Sequence::from(Atomic::boolean(p.is_dir())))
        }
        "is-file" => {
            let p = resolve(base, &require_path(c, 0)?)?;
            Ok(Sequence::from(Atomic::boolean(p.is_file())))
        }
        "name" => {
            let raw = require_path(c, 0)?;
            let decoded = strip_file_uri(&raw)?;
            let p = Path::new(&decoded);
            let n = p
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .or_else(|| {
                    resolve(base, &raw).ok().and_then(|r| {
                        r.file_name().map(|s| s.to_string_lossy().into_owned())
                    })
                })
                .unwrap_or_default();
            Ok(str_seq(&n))
        }
        "parent" => {
            let p = resolve(base, &require_path(c, 0)?)?;
            match p.parent() {
                Some(parent) if !parent.as_os_str().is_empty() => {
                    Ok(str_seq(&dir_string(parent)))
                }
                _ => Ok(Sequence::empty()),
            }
        }
        "path-to-native" => {
            let raw = require_path(c, 0)?;
            let p = resolve(base, &raw)?;
            let canon = fs::canonicalize(&p).map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => file_err(
                    "not-found",
                    format!("path not found: {}", p.display()),
                ),
                _ => io_err(e),
            })?;
            Ok(str_seq(&if canon.is_dir() {
                dir_string(&canon)
            } else {
                canon.to_string_lossy().into_owned()
            }))
        }
        "path-to-uri" => {
            let p = resolve(base, &require_path(c, 0)?)?;
            Ok(str_seq(&path_to_uri(&p)))
        }
        "resolve-path" => {
            let raw = require_path(c, 0)?;
            let effective_base = match c.string(1) {
                Some(b) => {
                    let decoded = strip_file_uri(&b)?;
                    let bp = Path::new(&decoded);
                    if !bp.is_absolute() {
                        return Err(file_err(
                            "is-relative",
                            format!("base path is relative: {b}"),
                        ));
                    }
                    let norm = normalize(bp);
                    if !decoded.ends_with('/')
                        && !decoded.ends_with(std::path::MAIN_SEPARATOR)
                    {
                        norm.parent()
                            .map_or_else(|| norm.clone(), Path::to_path_buf)
                    } else {
                        norm
                    }
                }
                None => base.to_path_buf(),
            };
            Ok(str_seq(&resolve_path_preserve_slash(&effective_base, &raw)?))
        }
        "size" => {
            let p = resolve(base, &require_path(c, 0)?)?;
            let recursive = matches!(c.atomic(1), Some(Atomic::Boolean(true)));
            let meta = fs::metadata(&p).map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => file_err(
                    "not-found",
                    format!("path not found: {}", p.display()),
                ),
                _ => io_err(e),
            })?;
            let len = if meta.is_dir() {
                if recursive { dir_size_recursive(&p)? } else { 0 }
            } else {
                meta.len()
            };
            Ok(Sequence::from(Atomic::integer(len as i64)))
        }
        "last-modified" => {
            let p = resolve(base, &require_path(c, 0)?)?;
            let meta = fs::metadata(&p).map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => file_err(
                    "not-found",
                    format!("path not found: {}", p.display()),
                ),
                _ => io_err(e),
            })?;
            let mtime = meta.modified().map_err(io_err)?;
            Ok(Sequence::from(Atomic::DateTime(system_time_to_datetime(
                mtime,
            ))))
        }
        "children" => {
            let p = resolve(base, &require_path(c, 0)?)?;
            check_exists_dir(&p)?;
            let mut out = Vec::new();
            for entry in fs::read_dir(&p).map_err(io_err)? {
                let entry = entry.map_err(io_err)?;
                let path = entry.path();
                out.push(if path.is_dir() {
                    dir_string(&path)
                } else {
                    path.to_string_lossy().into_owned()
                });
            }
            out.sort();
            Ok(out
                .into_iter()
                .map(|s| Item::from(Atomic::string(&s)))
                .collect())
        }
        "list" => {
            let p = resolve(base, &require_path(c, 0)?)?;
            check_exists_dir(&p)?;
            let recursive = matches!(c.atomic(1), Some(Atomic::Boolean(true)));
            let pattern = c.string(2);
            let mut out = Vec::new();
            collect_list(&p, &p, recursive, pattern.as_deref(), &mut out)?;
            out.sort();
            Ok(out
                .into_iter()
                .map(|s| Item::from(Atomic::string(&s)))
                .collect())
        }
        "descendants" => {
            let p = resolve(base, &require_path(c, 0)?)?;
            check_exists_dir(&p)?;
            let mut max_depth = None;
            let mut filter = None;
            let mut recurse = None;
            if let Some(first) = c.vals.get(1).and_then(Sequence::first) {
                match first {
                    Item::Map(m) => {
                        if let Some(v) = m.get(&Atomic::string("depth")) {
                            if let Some(Atomic::Integer(n)) =
                                v.first().and_then(Item::as_atomic)
                            {
                                max_depth = n.as_i64();
                            }
                        }
                        if let Some(v) = m.get(&Atomic::string("filter")) {
                            filter = v.first().cloned();
                        }
                        if let Some(v) = m.get(&Atomic::string("recurse")) {
                            recurse = v.first().cloned();
                        }
                    }
                    Item::Atomic(Atomic::Integer(n)) => {
                        max_depth = n.as_i64();
                    }
                    _ => {}
                }
            }
            let mut out = Vec::new();
            if max_depth.is_none_or(|m| m >= 0) {
                collect_descendants(
                    &p,
                    max_depth,
                    0,
                    filter.as_ref(),
                    recurse.as_ref(),
                    c.ctx,
                    &mut out,
                )?;
            }
            out.sort();
            Ok(out
                .into_iter()
                .map(|s| Item::from(Atomic::string(&s)))
                .collect())
        }
        "read-binary" => {
            let p = resolve(base, &require_path(c, 0)?)?;
            check_exists_file(&p)?;
            let mut f = fs::File::open(&p).map_err(io_err)?;
            let len = f.metadata().map_err(io_err)?.len();
            let offset = c.integer(1).unwrap_or(0);
            if offset < 0 || (offset as u64) > len {
                return Err(file_err("out-of-range", "offset out of range"));
            }
            let count = match c.integer(2) {
                None => len - offset as u64,
                Some(n) if n < 0 => {
                    return Err(file_err("out-of-range", "negative length"));
                }
                Some(n) => {
                    if (offset as u64).saturating_add(n as u64) > len {
                        return Err(file_err(
                            "out-of-range",
                            "offset + length beyond file size",
                        ));
                    }
                    n as u64
                }
            };
            f.seek(SeekFrom::Start(offset as u64)).map_err(io_err)?;
            let mut buf = vec![0u8; count as usize];
            f.read_exact(&mut buf).map_err(io_err)?;
            Ok(Sequence::from(Atomic::Base64Binary(buf.into())))
        }
        "read-text" => {
            let p = resolve(base, &require_path(c, 0)?)?;
            let opts = parse_read_opts(c)?;
            let text = read_text_file(&p, opts.enc, opts.norm, opts.fallback)?;
            Ok(str_seq(&text))
        }
        "read-text-lines" => {
            let p = resolve(base, &require_path(c, 0)?)?;
            let opts = parse_read_opts(c)?;
            let text = read_text_file(&p, opts.enc, opts.norm, opts.fallback)?;
            Ok(text
                .lines()
                .map(|line| Item::from(Atomic::string(line)))
                .collect())
        }
        "write-binary" | "append-binary" => {
            let p = resolve(base, &require_path(c, 0)?)?;
            let bytes = binary_arg(c, 1)?;
            let append = name == "append-binary";
            if let Some(offset) = c.integer(2) {
                if append {
                    write_bytes(&p, bytes, true)?;
                } else {
                    if offset < 0 {
                        return Err(file_err(
                            "out-of-range",
                            "negative offset",
                        ));
                    }
                    check_not_dir(&p)?;
                    require_parent_exists(&p)?;
                    let mut f = OpenOptions::new()
                        .create(true)
                        .truncate(false)
                        .write(true)
                        .open(&p)
                        .map_err(io_err)?;
                    let len = f.metadata().map_err(io_err)?.len();
                    if (offset as u64) > len {
                        return Err(file_err(
                            "out-of-range",
                            "offset beyond file size",
                        ));
                    }
                    f.seek(SeekFrom::Start(offset as u64)).map_err(io_err)?;
                    f.write_all(bytes).map_err(io_err)?;
                }
            } else {
                write_bytes(&p, bytes, append)?;
            }
            Ok(Sequence::empty())
        }
        "write-text" | "append-text" => {
            let p = resolve(base, &require_path(c, 0)?)?;
            let value = c.string(1).unwrap_or_default();
            let enc = file_enc(c.string(2))?;
            let append = name == "append-text";
            let is_empty_target =
                !append || fs::metadata(&p).map_or(true, |m| m.len() == 0);
            let mut bytes = encode_str(&value, enc)?;
            if enc == Encoding::Utf16 && is_empty_target {
                let mut with_bom = Vec::with_capacity(2 + bytes.len());
                with_bom.extend_from_slice(&[0xFE, 0xFF]);
                with_bom.extend_from_slice(&bytes);
                bytes = with_bom;
            }
            write_bytes(&p, &bytes, append)?;
            Ok(Sequence::empty())
        }
        "write-text-lines" | "append-text-lines" => {
            let p = resolve(base, &require_path(c, 0)?)?;
            let enc = file_enc(c.string(2))?;
            let mut text = String::new();
            for item in c.vals[1].iter() {
                let line = item
                    .as_atomic()
                    .map(Atomic::to_xpath_string)
                    .unwrap_or_default();
                text.push_str(&line);
                text.push('\n');
            }
            let bytes = encode_str(&text, enc)?;
            write_bytes(&p, &bytes, name == "append-text-lines")?;
            Ok(Sequence::empty())
        }
        "write" | "append" => {
            let p = resolve(base, &require_path(c, 0)?)?;
            let append = name == "append";
            let target_empty =
                !append || fs::metadata(&p).map_or(true, |m| m.len() == 0);
            let bytes = serialize_items(
                &c.vals[1],
                c.vals.get(2),
                target_empty,
                c.ctx,
            )?;
            write_bytes(&p, &bytes, append)?;
            Ok(Sequence::empty())
        }
        "create-dir" => {
            let p = resolve(base, &require_path(c, 0)?)?;
            // Reject if target or any ancestor is a non-directory file.
            let mut cur = p.as_path();
            loop {
                if cur.exists() && !cur.is_dir() {
                    return Err(file_err(
                        "exists",
                        format!("file already exists: {}", cur.display()),
                    ));
                }
                match cur.parent() {
                    Some(parent)
                        if !parent.as_os_str().is_empty() && parent != cur =>
                    {
                        cur = parent;
                    }
                    _ => break,
                }
            }
            fs::create_dir_all(&p).map_err(io_err)?;
            Ok(Sequence::empty())
        }
        "create-temp-dir" => {
            let prefix = c.string(0).unwrap_or_default();
            let suffix = c.string(1).unwrap_or_default();
            let dir = c.string(2);
            Ok(str_seq(&make_temp(
                base,
                &prefix,
                &suffix,
                dir.as_deref(),
                true,
            )?))
        }
        "create-temp-file" => {
            let prefix = c.string(0).unwrap_or_default();
            let suffix = c.string(1).unwrap_or_default();
            let dir = c.string(2);
            Ok(str_seq(&make_temp(
                base,
                &prefix,
                &suffix,
                dir.as_deref(),
                false,
            )?))
        }
        "copy" => {
            let src = resolve(base, &require_path(c, 0)?)?;
            let mut dst = resolve(base, &require_path(c, 1)?)?;
            if !src.exists() {
                return Err(file_err(
                    "not-found",
                    format!("source not found: {}", src.display()),
                ));
            }
            if is_cyclic_target(&src, &dst) {
                return Err(file_err(
                    "cyclic",
                    "cannot copy directory into itself",
                ));
            }
            if dst.is_dir() {
                if let Some(name) = src.file_name() {
                    dst = dst.join(name);
                }
            }
            if let Some(parent) = dst.parent() {
                if !parent.as_os_str().is_empty() && !parent.exists() {
                    fs::create_dir_all(parent).map_err(io_err)?;
                }
            }
            if src == dst {
                return Ok(Sequence::empty());
            }
            copy_recursive(&src, &dst)?;
            Ok(Sequence::empty())
        }
        "move" => {
            let src = resolve(base, &require_path(c, 0)?)?;
            let mut dst = resolve(base, &require_path(c, 1)?)?;
            if !src.exists() {
                return Err(file_err(
                    "not-found",
                    format!("source not found: {}", src.display()),
                ));
            }
            if is_cyclic_target(&src, &dst) {
                return Err(file_err(
                    "cyclic",
                    "cannot move directory into itself",
                ));
            }
            if dst.is_dir() {
                if let Some(name) = src.file_name() {
                    dst = dst.join(name);
                }
            }
            if let Some(parent) = dst.parent() {
                if !parent.as_os_str().is_empty() && !parent.exists() {
                    fs::create_dir_all(parent).map_err(io_err)?;
                }
            }
            if dst.is_dir() && src.is_file() {
                return Err(file_err("is-dir", "target is a directory"));
            }
            if src == dst {
                return Ok(Sequence::empty());
            }
            if dst.exists() && dst.is_file() {
                let _ = fs::remove_file(&dst);
            }
            fs::rename(&src, &dst).or_else(|_| {
                copy_recursive(&src, &dst)?;
                if src.is_dir() {
                    fs::remove_dir_all(&src)
                } else {
                    fs::remove_file(&src)
                }
                .map_err(io_err)
            })?;
            Ok(Sequence::empty())
        }
        "delete" => {
            let p = resolve(base, &require_path(c, 0)?)?;
            let recursive = matches!(c.atomic(1), Some(Atomic::Boolean(true)));
            if !p.exists() {
                return Ok(Sequence::empty());
            }
            if p.is_dir() {
                if recursive {
                    fs::remove_dir_all(&p).map_err(io_err)?;
                } else if fs::read_dir(&p).map_err(io_err)?.next().is_some() {
                    return Err(file_err(
                        "is-dir",
                        format!("directory is not empty: {}", p.display()),
                    ));
                } else {
                    fs::remove_dir(&p).map_err(io_err)?;
                }
            } else {
                fs::remove_file(&p).map_err(io_err)?;
            }
            Ok(Sequence::empty())
        }
        _ => Err(Error::new(
            ErrorCode::Xpst0017,
            format!("unknown function file:{name}"),
        )),
    }
}
