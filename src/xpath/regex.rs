// src/xpath/regex.rs
//
// Zero-dependency no_std regular expression engine for XPath/XSLT 4.0
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Bounded-step `no_std + alloc` regular expression engine for
//! `fn:matches`, `fn:replace`, `fn:tokenize`, and `xsl:analyze-string`.
//!
//! Supports literals, `.`, `^`, `$`, character classes (`[a-z]`,
//! `[^...]`), escapes (`\d`, `\D`, `\w`, `\W`, `\s`, `\S`, `\n`, `\r`,
//! `\t`, and literal escapes), quantifiers (`*`, `+`, `?`, `*?`, `+?`,
//! `??`, `{m}`, `{m,}`, `{m,n}`), alternation (`|`), capture groups
//! (`(...)`), and flags `i`, `m`, `s`, `x`, `q`. XPath 4.0 adds named
//! groups (`(?<name>...)`, `\k<name>`), word boundaries (`\b`, `\B`),
//! lookahead and lookbehind (`(?=...)`, `(?!...)`, `(?<=...)`,
//! `(?<!...)` and their long names), scripts (`\p{Script=Greek}`) and
//! comments between `#` characters with flag `c`.
//!
//! Backtracking is bounded by a step budget so pathological patterns
//! fail with [`ErrorCode::LimitExceeded`] instead of hanging.

mod tables;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::{Error, ErrorCode, Result};

const MAX_STEPS: usize = 500_000;

/// Parsed regex flags (`i`, `m`, `s`, `x`, `c`).
///
/// ```
/// use exege::xpath::regex::RegexFlags;
/// let flags = RegexFlags::parse("sx")?;
/// assert!(flags.dot_all && flags.ignore_ws);
/// assert!(!flags.case_insensitive && !flags.multiline);
/// # Ok::<(), exege::Error>(())
/// ```
#[derive(Copy, Clone, Debug, Default)]
pub struct RegexFlags {
    pub case_insensitive: bool,
    pub multiline: bool,
    pub dot_all: bool,
    pub ignore_ws: bool,
    pub comments: bool,
}

impl RegexFlags {
    /// Parses XPath regex flags, rejecting unknown letters with
    /// [`ErrorCode::Forx0001`].
    ///
    /// ```
    /// use exege::xpath::regex::RegexFlags;
    /// use exege::ErrorCode;
    /// let f = RegexFlags::parse("im")?;
    /// assert!(f.case_insensitive && f.multiline && !f.dot_all);
    /// assert_eq!(RegexFlags::parse("z").unwrap_err().code(), ErrorCode::Forx0001);
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn parse(raw: &str) -> Result<Self> {
        let mut flags = RegexFlags::default();
        for ch in raw.chars() {
            match ch {
                'i' => flags.case_insensitive = true,
                'm' => flags.multiline = true,
                's' => flags.dot_all = true,
                'x' => flags.ignore_ws = true,
                'c' => flags.comments = true,
                'q' => (),
                other => {
                    return Err(Error::new(
                        ErrorCode::Forx0001,
                        format!("invalid regex flag {other:?}"),
                    ));
                }
            }
        }
        Ok(flags)
    }
}

/// A compiled regular expression.
///
/// ```
/// use exege::xpath::regex::Regex;
/// let re = Regex::compile(r"(\d+)-(\w+)", "")?;
/// assert!(re.is_match("id 42-abc!"));
/// assert!(!re.is_match("no match"));
/// # Ok::<(), exege::Error>(())
/// ```
#[derive(Clone, Debug)]
pub struct Regex {
    expr: Node,
    quoted: bool,
    xpath31: bool,
    flags: RegexFlags,
    group_count: usize,
    /// The group enclosing each group, 0 for none; index 0 unused.
    parents: Vec<usize>,
    names: Vec<(Box<str>, usize)>,
    /// Groups within a lookahead.
    ahead: Vec<usize>,
}

/// Char spans of a match's groups, `None` for a group that did not
/// take part.
pub(crate) type Spans = Vec<Option<(usize, usize)>>;

/// A single match span (char indices) and captured substrings.
///
/// ```
/// use exege::xpath::regex::Regex;
/// let found = Regex::compile("(é)|(x)", "")?.find_all("née")?;
/// // Positions count characters, not bytes.
/// assert_eq!((found[0].start, found[0].end), (1, 2));
/// // A group that took no part is `None`.
/// assert_eq!(found[0].groups.last(), Some(&None));
/// # Ok::<(), exege::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Match {
    pub start: usize,
    pub end: usize,
    pub groups: Vec<Option<Box<str>>>,
}

#[derive(Clone, Debug)]
enum Node {
    Empty,
    Seq(Vec<Node>),
    Alt(Vec<Node>),
    Atom(Atom),
    Quant {
        inner: Box<Node>,
        min: usize,
        max: Option<usize>,
        greedy: bool,
    },
    Group {
        index: usize,
        inner: Box<Node>,
    },
    Boundary(bool),
    Lookahead {
        positive: bool,
        inner: Box<Node>,
    },
    /// Each branch is a run of single characters.
    Lookbehind {
        positive: bool,
        branches: Vec<Vec<Atom>>,
    },
    StartAnchor,
    /// Whether a final newline ends the last line of the input, as in
    /// XPath 4.0, so that no empty line follows it.
    EndAnchor(bool),
    Backref(usize),
}

#[derive(Clone, Debug)]
enum Atom {
    Literal(char),
    Any,
    Class { negated: bool, items: Vec<ClassItem>, subtract: Option<Box<Atom>> },
}

#[derive(Clone, Debug)]
enum ClassItem {
    Single(char),
    Range(char, char),
    Escape(char),
    Category(String, bool),
    Block(u32, u32, bool),
    /// A script by its place in the table, and whether to use script
    /// extensions.
    Script(u16, bool, bool),
}

impl Regex {
    /// Compiles `pattern` with `flags`.
    ///
    /// Invalid flags return [`ErrorCode::Forx0001`] and invalid syntax
    /// returns [`ErrorCode::Forx0002`].
    ///
    /// ```
    /// use exege::xpath::regex::Regex;
    /// use exege::ErrorCode;
    /// assert!(Regex::compile("[a-z]+", "i").is_ok());
    /// assert_eq!(Regex::compile("(", "").unwrap_err().code(), ErrorCode::Forx0002);
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn compile(pattern: &str, flags: &str) -> Result<Self> {
        Self::compile_with(pattern, flags, false)
    }

    pub(crate) fn compile_with(
        pattern: &str,
        flags: &str,
        xpath31: bool,
    ) -> Result<Self> {
        let quoted = flags.contains('q');
        let flags = RegexFlags::parse(flags)?;
        if xpath31 && flags.comments {
            return Err(Error::new(
                ErrorCode::Forx0001,
                "regex flag 'c' requires XPath 4.0",
            ));
        }
        if quoted {
            let expr = Node::Seq(
                pattern
                    .chars()
                    .map(|c| Node::Atom(Atom::Literal(c)))
                    .collect(),
            );
            return Ok(Regex {
                expr,
                flags,
                group_count: 0,
                parents: vec![0],
                names: Vec::new(),
                ahead: Vec::new(),
                quoted,
                xpath31,
            });
        }
        let mut chars: Vec<char> = pattern.chars().collect();
        if flags.ignore_ws || flags.comments {
            let mut depth = 0usize;
            let mut escaped = false;
            let mut comment = false;
            chars.retain(|&c| {
                if comment {
                    comment = c != '#';
                    return false;
                }
                if flags.comments && c == '#' && depth == 0 && !escaped {
                    comment = true;
                    return false;
                }
                if flags.ignore_ws
                    && depth == 0
                    && matches!(c, ' ' | '\t' | '\r' | '\n')
                {
                    return false;
                }
                if escaped {
                    escaped = false;
                } else {
                    match c {
                        '\\' => escaped = true,
                        '[' => depth += 1,
                        ']' => depth = depth.saturating_sub(1),
                        _ => {}
                    }
                }
                true
            });
        }
        let mut p = Parser {
            xpath31,
            chars,
            pos: 0,
            group_count: 0,
            open: Vec::new(),
            parents: vec![0],
            names: Vec::new(),
            ahead: Vec::new(),
        };
        let expr = p.parse_alt()?;
        if p.pos != p.chars.len() {
            return Err(Error::new(
                ErrorCode::Forx0002,
                format!("unexpected regex character {:?}", p.chars[p.pos]),
            ));
        }
        Ok(Regex {
            expr,
            flags,
            group_count: p.group_count,
            parents: p.parents,
            names: p.names,
            ahead: p.ahead,
            quoted,
            xpath31,
        })
    }

    /// Tests whether the pattern matches anywhere in `input`.
    ///
    /// ```
    /// use exege::xpath::regex::Regex;
    /// let re = Regex::compile("^foo", "i")?;
    /// assert!(re.is_match("FOOBAR"));
    /// assert!(!re.is_match("xfoo"));
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn is_match(&self, input: &str) -> bool {
        self.find_from(&input.chars().collect::<Vec<_>>(), 0)
            .ok()
            .flatten()
            .is_some()
    }

    /// Finds every match that does not overlap the one before it, from
    /// left to right.
    ///
    /// ```
    /// use exege::xpath::regex::Regex;
    /// let re = Regex::compile("[0-9]+", "")?;
    /// let spans: Vec<_> =
    ///     re.find_all("a12b345")?.iter().map(|m| (m.start, m.end)).collect();
    /// assert_eq!(spans, [(1, 3), (4, 7)]);
    /// assert!(re.find_all("none")?.is_empty());
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn find_all(&self, input: &str) -> Result<Vec<Match>> {
        let chars: Vec<char> = input.chars().collect();
        let mut matches = Vec::new();
        let mut pos = 0usize;
        while pos <= chars.len() {
            let Some(m) = self.find_from(&chars, pos)? else {
                break;
            };
            let next = if m.end == m.start { m.end + 1 } else { m.end };
            matches.push(m);
            pos = next;
        }
        Ok(matches)
    }

    /// Replaces all matches in `input` using XPath replacement syntax
    /// (`$0`, `$1`..`$n`, `\$`, `\\`).
    ///
    /// ```
    /// use exege::xpath::regex::Regex;
    /// let re = Regex::compile(r"(\w+)=(\d+)", "")?;
    /// assert_eq!(re.replace("a=1 b=2", "$1:[$2]")?, "a:[1] b:[2]");
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn replace(&self, input: &str, replacement: &str) -> Result<String> {
        if !self.quoted {
            validate_replacement(replacement)?;
        }
        let chars: Vec<char> = input.chars().collect();
        let mut out = String::new();
        let mut cursor = 0usize;
        let matches = self.find_all(input)?;
        for m in matches {
            if m.start == m.end && self.xpath31 {
                return Err(Error::new(
                    ErrorCode::Forx0003,
                    "regex in fn:replace matches a zero-length string",
                ));
            }
            for &c in &chars[cursor..m.start] {
                out.push(c);
            }
            if self.quoted {
                out.push_str(replacement);
            } else {
                apply_replacement(replacement, &m, &mut out);
            }
            cursor = m.end;
        }
        for &c in &chars[cursor..] {
            out.push(c);
        }
        Ok(out)
    }

    /// Splits `input` at each match (`fn:tokenize`).
    ///
    /// ```
    /// use exege::xpath::regex::Regex;
    /// let re = Regex::compile(r",\s*", "")?;
    /// assert_eq!(re.tokenize("a, b,c")?, vec!["a", "b", "c"]);
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn tokenize(&self, input: &str) -> Result<Vec<String>> {
        if self.xpath31 && self.is_match("") {
            return Err(Error::new(
                ErrorCode::Forx0003,
                "token separator matches the empty string",
            ));
        }
        if input.is_empty() {
            return Ok(Vec::new());
        }
        let chars: Vec<char> = input.chars().collect();
        let matches = self.find_all(input)?;
        let mut out = Vec::new();
        let mut cursor = 0usize;
        for m in matches {
            if m.start == m.end && self.xpath31 {
                return Err(Error::new(
                    ErrorCode::Forx0003,
                    "regex in fn:tokenize matches a zero-length string",
                ));
            }
            let end = m.end;
            if m.start == end && (end == 0 || end == chars.len()) {
                // An empty match at either end separates nothing. The
                // text before one at the end is pushed below.
                continue;
            }
            out.push(chars[cursor..m.start].iter().collect());
            cursor = end;
        }
        out.push(chars[cursor..].iter().collect());
        Ok(out)
    }

    /// Each match with the char span of every group (index 0 the
    /// whole match), for `fn:analyze-string`.
    pub(crate) fn find_spans(&self, input: &str) -> Result<Vec<Spans>> {
        let chars: Vec<char> = input.chars().collect();
        let mut out = Vec::new();
        let mut pos = 0usize;
        while pos <= chars.len() {
            let Some((start, end, mut caps)) = self.find_caps(&chars, pos)?
            else {
                break;
            };
            caps[0] = Some((start, end));
            out.push(caps);
            pos = if end == start { end + 1 } else { end };
        }
        Ok(out)
    }

    pub(crate) fn group_name(&self, n: usize) -> Option<&str> {
        self.names
            .iter()
            .find(|(_, index)| *index == n)
            .map(|(name, _)| name.as_ref())
    }

    /// The number of groups.
    /// Like [`Regex::is_match`], but a search that takes too long is an
    /// error.
    pub(crate) fn test(&self, input: &str) -> Result<bool> {
        let chars: Vec<char> = input.chars().collect();
        Ok(self.find_caps(&chars, 0)?.is_some())
    }

    /// Whether group `n` is within a lookahead.
    pub(crate) fn group_ahead(&self, n: usize) -> bool {
        self.ahead.contains(&n)
    }

    pub(crate) fn is_xpath31(&self) -> bool {
        self.xpath31
    }

    pub(crate) fn group_total(&self) -> usize {
        self.group_count
    }

    /// The group enclosing group `n`, 0 for none.
    pub(crate) fn group_parent(&self, n: usize) -> usize {
        self.parents.get(n).copied().unwrap_or(0)
    }

    fn find_caps(
        &self,
        chars: &[char],
        from: usize,
    ) -> Result<Option<(usize, usize, Spans)>> {
        let mut steps = 0usize;
        for start in from..=chars.len() {
            let mut caps = vec![None; self.group_count + 1];
            if let Some(end) = match_node(
                &self.expr,
                chars,
                start,
                &self.flags,
                &mut caps,
                &mut steps,
                &|p, _, _| Ok(Some(p)),
            )? {
                return Ok(Some((start, end, caps)));
            }
        }
        Ok(None)
    }

    fn find_from(&self, chars: &[char], from: usize) -> Result<Option<Match>> {
        let Some((start, end, caps)) = self.find_caps(chars, from)? else {
            return Ok(None);
        };
        let mut groups = Vec::with_capacity(self.group_count + 1);
        let full: String = chars[start..end].iter().collect();
        groups.push(Some(full.into_boxed_str()));
        for cap in caps.into_iter().skip(1) {
            groups.push(cap.map(|(a, b)| {
                chars[a..b].iter().collect::<String>().into_boxed_str()
            }));
        }
        Ok(Some(Match { start, end, groups }))
    }
}

fn validate_replacement(rep: &str) -> Result<()> {
    let bytes = rep.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => {
                if i + 1 >= bytes.len()
                    || !matches!(bytes[i + 1], b'\\' | b'$')
                {
                    return Err(Error::new(
                        ErrorCode::Forx0004,
                        "invalid backslash escape in replacement string",
                    ));
                }
                i += 2;
            }
            b'$' => {
                if i + 1 >= bytes.len() || !bytes[i + 1].is_ascii_digit() {
                    return Err(Error::new(
                        ErrorCode::Forx0004,
                        "invalid '$' reference in replacement string",
                    ));
                }
                i += 2;
            }
            _ => i += 1,
        }
    }
    Ok(())
}

fn apply_replacement(rep: &str, m: &Match, out: &mut String) {
    let chars: Vec<char> = rep.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        match chars[i] {
            '\\' => {
                out.push(chars[i + 1]);
                i += 2;
            }
            '$' => {
                let mut idx = (chars[i + 1] as u8 - b'0') as usize;
                i += 2;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    let next = idx * 10 + (chars[i] as u8 - b'0') as usize;
                    if next < m.groups.len() {
                        idx = next;
                        i += 1;
                    } else {
                        break;
                    }
                }
                if let Some(Some(s)) = m.groups.get(idx) {
                    out.push_str(s);
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
}

fn charge_step(steps: &mut usize) -> Result<()> {
    *steps += 1;
    if *steps > MAX_STEPS {
        return Err(Error::new(
            ErrorCode::LimitExceeded,
            "regex backtracking limit exceeded",
        ));
    }
    Ok(())
}

type Cont<'a> = &'a dyn Fn(
    usize,
    &mut [Option<(usize, usize)>],
    &mut usize,
) -> Result<Option<usize>>;

fn match_seq(
    nodes: &[Node],
    chars: &[char],
    pos: usize,
    flags: &RegexFlags,
    caps: &mut [Option<(usize, usize)>],
    steps: &mut usize,
    cont: Cont<'_>,
) -> Result<Option<usize>> {
    // Literal runs, including quoted patterns, need no backtracking.
    let mut pos = pos;
    let mut nodes = nodes;
    while let Some((Node::Atom(atom), tail)) = nodes.split_first() {
        charge_step(steps)?;
        if !chars.get(pos).is_some_and(|&ch| atom_matches(atom, ch, flags)) {
            return Ok(None);
        }
        pos += 1;
        nodes = tail;
    }
    let Some((head, tail)) = nodes.split_first() else {
        return cont(pos, caps, steps);
    };
    match_node(head, chars, pos, flags, caps, steps, &|p, c, s| {
        match_seq(tail, chars, p, flags, c, s, cont)
    })
}

#[allow(clippy::too_many_arguments)]
fn match_node(
    node: &Node,
    chars: &[char],
    pos: usize,
    flags: &RegexFlags,
    caps: &mut [Option<(usize, usize)>],
    steps: &mut usize,
    cont: Cont<'_>,
) -> Result<Option<usize>> {
    charge_step(steps)?;
    match node {
        Node::Empty => cont(pos, caps, steps),
        Node::Backref(idx) => {
            let Some((start, end)) = caps[*idx] else {
                return cont(pos, caps, steps);
            };
            let len = end - start;
            if pos + len > chars.len() {
                return Ok(None);
            }
            for i in 0..len {
                charge_step(steps)?;
                if !char_eq(
                    chars[start + i],
                    chars[pos + i],
                    flags.case_insensitive,
                ) {
                    return Ok(None);
                }
            }
            cont(pos + len, caps, steps)
        }
        Node::Boundary(positive) => {
            let left = pos > 0 && is_word(chars[pos - 1]);
            let right = chars.get(pos).is_some_and(|c| is_word(*c));
            if (left != right) == *positive {
                cont(pos, caps, steps)
            } else {
                Ok(None)
            }
        }
        Node::Lookahead { positive, inner } => {
            let mut captures = caps.to_vec();
            let matched = match_node(
                inner,
                chars,
                pos,
                flags,
                &mut captures,
                steps,
                &|end, _, _| Ok(Some(end)),
            )?
            .is_some();
            if matched != *positive {
                return Ok(None);
            }
            if !positive {
                return cont(pos, caps, steps);
            }
            let result = cont(pos, &mut captures, steps)?;
            if result.is_some() {
                caps.copy_from_slice(&captures);
            }
            Ok(result)
        }
        Node::StartAnchor => {
            let ok = pos == 0
                || (flags.multiline
                    && pos < chars.len()
                    && chars.get(pos - 1) == Some(&'\n'));
            if ok { cont(pos, caps, steps) } else { Ok(None) }
        }
        Node::Lookbehind { positive, branches } => {
            let found = branches.iter().any(|atoms| {
                pos.checked_sub(atoms.len()).is_some_and(|start| {
                    let chars = &chars[start..pos];
                    atoms
                        .iter()
                        .zip(chars)
                        .all(|(a, ch)| atom_matches(a, *ch, flags))
                })
            });
            if found == *positive { cont(pos, caps, steps) } else { Ok(None) }
        }
        Node::EndAnchor(newline_ends) => {
            let last = flags.multiline
                && *newline_ends
                && chars.last() == Some(&'\n');
            let ok = (pos == chars.len() && !last)
                || (flags.multiline && chars.get(pos) == Some(&'\n'));
            if ok { cont(pos, caps, steps) } else { Ok(None) }
        }
        Node::Atom(atom) => {
            let Some(&ch) = chars.get(pos) else {
                return Ok(None);
            };
            if atom_matches(atom, ch, flags) {
                cont(pos + 1, caps, steps)
            } else {
                Ok(None)
            }
        }
        Node::Seq(nodes) => {
            match_seq(nodes, chars, pos, flags, caps, steps, cont)
        }
        Node::Alt(branches) => {
            let saved = caps.to_vec();
            for b in branches {
                caps.copy_from_slice(&saved);
                if let Some(end) =
                    match_node(b, chars, pos, flags, caps, steps, cont)?
                {
                    return Ok(Some(end));
                }
            }
            caps.copy_from_slice(&saved);
            Ok(None)
        }
        Node::Group { index, inner } => {
            let start = pos;
            let idx = *index;
            let prev = caps[idx];
            let res = match_node(
                inner,
                chars,
                pos,
                flags,
                caps,
                steps,
                &|p, c, s| {
                    c[idx] = Some((start, p));
                    cont(p, c, s)
                },
            )?;
            if res.is_none() {
                caps[idx] = prev;
            }
            Ok(res)
        }
        Node::Quant { inner, min, max, greedy } => match_quant(
            inner, *min, *max, *greedy, 0, chars, pos, flags, caps, steps,
            cont,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn match_quant(
    inner: &Node,
    min: usize,
    max: Option<usize>,
    greedy: bool,
    count: usize,
    chars: &[char],
    pos: usize,
    flags: &RegexFlags,
    caps: &mut [Option<(usize, usize)>],
    steps: &mut usize,
    cont: Cont<'_>,
) -> Result<Option<usize>> {
    charge_step(steps)?;
    // Repeating a single character needs no recursive capture state.
    if let Node::Atom(atom) = inner {
        let limit = max.unwrap_or(usize::MAX).min(chars.len() - pos);
        let mut n = 0;
        let saved = caps.to_vec();
        loop {
            charge_step(steps)?;
            if !greedy && n >= min {
                if let Some(end) = cont(pos + n, caps, steps)? {
                    return Ok(Some(end));
                }
                caps.copy_from_slice(&saved);
            }
            if n == limit || !atom_matches(atom, chars[pos + n], flags) {
                break;
            }
            n += 1;
        }
        if greedy {
            for len in (min..=n).rev() {
                charge_step(steps)?;
                if let Some(end) = cont(pos + len, caps, steps)? {
                    return Ok(Some(end));
                }
                caps.copy_from_slice(&saved);
            }
        }
        return Ok(None);
    }
    if max.is_some_and(|m| count >= m) {
        return cont(pos, caps, steps);
    }
    let can_stop = count >= min;
    let saved = caps.to_vec();
    if can_stop && !greedy {
        if let Some(end) = cont(pos, caps, steps)? {
            return Ok(Some(end));
        }
        caps.copy_from_slice(&saved);
    }
    let res =
        match_node(inner, chars, pos, flags, caps, steps, &|p, c, s| {
            if p == pos && count >= min {
                return Ok(None);
            }
            match_quant(
                inner,
                min,
                max,
                greedy,
                count + 1,
                chars,
                p,
                flags,
                c,
                s,
                cont,
            )
        })?;
    if res.is_some() {
        return Ok(res);
    }
    caps.copy_from_slice(&saved);
    if can_stop && greedy {
        return cont(pos, caps, steps);
    }
    Ok(None)
}

fn char_eq(a: char, b: char, ci: bool) -> bool {
    if a == b {
        return true;
    }
    ci && (a.to_lowercase().eq(b.to_lowercase())
        || a.to_uppercase().eq(b.to_uppercase()))
}

/// Whether a case variant of `ch` is in a range.
fn range_has_variant(ch: char, first: char, last: char) -> bool {
    let has = |c: char| (first..=last).contains(&c);
    let lower = |c: char| c.to_lowercase().next().unwrap_or(c);
    let upper = |c: char| c.to_uppercase().next().unwrap_or(c);
    // Characters that share a lower or upper case form with another.
    let rare = [
        'ı', 'İ', 'ſ', '\u{212a}', '\u{212b}', '\u{2126}', 'ẞ', 'ς', 'ϐ', 'ϑ',
        'ϕ', 'ϖ', 'ϰ', 'ϱ', 'ϵ', 'ẛ', 'ι', 'µ',
    ];
    has(lower(ch))
        || has(upper(ch))
        || has(upper(lower(ch)))
        || has(lower(upper(ch)))
        || rare.into_iter().any(|c| has(c) && char_eq(c, ch, true))
}

fn is_word(ch: char) -> bool {
    !matches!(category(ch)[0], b'P' | b'Z' | b'C')
}

fn atom_matches(atom: &Atom, ch: char, flags: &RegexFlags) -> bool {
    match atom {
        Atom::Literal(l) => char_eq(ch, *l, flags.case_insensitive),
        Atom::Any => flags.dot_all || (ch != '\n' && ch != '\r'),
        Atom::Class { negated, items, subtract } => {
            let hit = items.iter().any(|it| match it {
                ClassItem::Single(c) => {
                    char_eq(ch, *c, flags.case_insensitive)
                }
                ClassItem::Range(a, b) => {
                    (*a..=*b).contains(&ch)
                        || flags.case_insensitive
                            && range_has_variant(ch, *a, *b)
                }
                ClassItem::Escape(c) => {
                    let hit = match c.to_ascii_lowercase() {
                        's' => matches!(ch, ' ' | '\n' | '\t' | '\r'),
                        'w' => is_word(ch),
                        'd' => category(ch) == *b"Nd",
                        'i' => ch == ':' || super::lexer::is_ncname_start(ch),
                        'c' => ch == ':' || super::lexer::is_ncname_char(ch),
                        _ => unreachable!(),
                    };
                    hit != c.is_ascii_uppercase()
                }
                ClassItem::Category(name, neg) => {
                    category(ch).starts_with(name.as_bytes()) != *neg
                }
                ClassItem::Block(start, end, neg) => {
                    (*start..=*end).contains(&(ch as u32)) != *neg
                }
                ClassItem::Script(script, extended, neg) => {
                    has_script(ch, *script, *extended) != *neg
                }
            });
            hit != *negated
                && !subtract
                    .as_ref()
                    .is_some_and(|a| atom_matches(a, ch, flags))
        }
    }
}

fn has_script(ch: char, script: u16, extended: bool) -> bool {
    let ch = ch as u32;
    if extended {
        let i = tables::EXTENSIONS.partition_point(|(a, _, _)| *a <= ch);
        match tables::EXTENSIONS[..i].last() {
            Some((_, end, scripts)) if ch <= *end => {
                return scripts.contains(&script);
            }
            _ => {}
        }
    }
    let i = tables::SCRIPTS.partition_point(|(a, _, _)| *a <= ch);
    let found = match tables::SCRIPTS[..i].last() {
        Some((_, end, script)) if ch <= *end => Some(*script),
        _ => None,
    };
    // A character without a script has the script Unknown.
    found.map_or_else(
        || tables::SCRIPT_NAMES[usize::from(script)][0] == "Zzzz",
        |found| found == script,
    )
}

pub(crate) fn category(ch: char) -> [u8; 2] {
    let i =
        tables::CATEGORIES.partition_point(|(first, _)| *first <= ch as u32);
    tables::CATEGORIES[i - 1].1
}

/// Every general category, with repeats.
pub(crate) fn categories() -> impl Iterator<Item = [u8; 2]> {
    tables::CATEGORIES.iter().map(|(_, category)| *category)
}

fn syntax(msg: &'static str) -> Error {
    Error::new(ErrorCode::Forx0002, msg)
}

struct Parser {
    ahead: Vec<usize>,
    xpath31: bool,
    open: Vec<usize>,
    parents: Vec<usize>,
    names: Vec<(Box<str>, usize)>,
    chars: Vec<char>,
    pos: usize,
    group_count: usize,
}

impl Parser {
    fn peek(&mut self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn parse_alt(&mut self) -> Result<Node> {
        let mut branches = vec![self.parse_seq()?];
        while self.peek() == Some('|') {
            self.pos += 1;
            branches.push(self.parse_seq()?);
        }
        if branches.len() == 1 {
            Ok(branches.pop().unwrap())
        } else {
            Ok(Node::Alt(branches))
        }
    }

    fn parse_seq(&mut self) -> Result<Node> {
        let mut items = Vec::new();
        while let Some(ch) = self.peek() {
            if ch == '|' || ch == ')' {
                break;
            }
            items.push(self.parse_quantified()?);
        }
        match items.len() {
            0 => Ok(Node::Empty),
            1 => Ok(items.pop().unwrap()),
            _ => Ok(Node::Seq(items)),
        }
    }

    fn parse_quantified(&mut self) -> Result<Node> {
        let node = self.parse_primary()?;
        if !self.xpath31
            && matches!(
                node,
                Node::StartAnchor
                    | Node::EndAnchor(_)
                    | Node::Boundary(_)
                    | Node::Lookahead { .. }
                    | Node::Lookbehind { .. }
            )
            && matches!(self.peek(), Some('*' | '+' | '?' | '{'))
        {
            return Err(syntax("an assertion cannot be repeated"));
        }
        let (min, max) = match self.peek() {
            Some('*') => {
                self.pos += 1;
                (0, None)
            }
            Some('+') => {
                self.pos += 1;
                (1, None)
            }
            Some('?') => {
                self.pos += 1;
                (0, Some(1))
            }
            Some('{') => self.parse_brace_quant()?,
            _ => return Ok(node),
        };
        let greedy = if self.peek() == Some('?') {
            self.pos += 1;
            false
        } else {
            true
        };
        Ok(Node::Quant { inner: Box::new(node), min, max, greedy })
    }

    fn parse_brace_quant(&mut self) -> Result<(usize, Option<usize>)> {
        self.pos += 1; // '{'
        let min = self.read_uint()?;
        let max = match self.peek() {
            Some('}') => {
                self.pos += 1;
                Some(min)
            }
            Some(',') => {
                self.pos += 1;
                if self.peek() == Some('}') {
                    self.pos += 1;
                    None
                } else {
                    let m = self.read_uint()?;
                    if self.peek() != Some('}') {
                        return Err(Error::new(
                            ErrorCode::Forx0002,
                            "expected '}' in quantifier",
                        ));
                    }
                    self.pos += 1;
                    if m < min {
                        return Err(Error::new(
                            ErrorCode::Forx0002,
                            "quantifier max < min",
                        ));
                    }
                    Some(m)
                }
            }
            _ => {
                return Err(Error::new(
                    ErrorCode::Forx0002,
                    "invalid '{...}' quantifier",
                ));
            }
        };
        Ok((min, max))
    }

    fn read_uint(&mut self) -> Result<usize> {
        let start = self.pos;
        while self.pos < self.chars.len()
            && self.chars[self.pos].is_ascii_digit()
        {
            self.pos += 1;
        }
        if self.pos == start {
            return Err(Error::new(
                ErrorCode::Forx0002,
                "expected integer in regex quantifier",
            ));
        }
        let s: String = self.chars[start..self.pos].iter().collect();
        s.parse::<usize>().map_err(|_| {
            Error::new(ErrorCode::Forx0002, "regex quantifier overflow")
        })
    }

    fn parse_primary(&mut self) -> Result<Node> {
        let Some(ch) = self.peek() else {
            return Err(Error::new(
                ErrorCode::Forx0002,
                "unexpected end of regex",
            ));
        };
        self.pos += 1;
        match ch {
            '^' => Ok(Node::StartAnchor),
            '$' => Ok(Node::EndAnchor(!self.xpath31)),
            '.' => Ok(Node::Atom(Atom::Any)),
            '(' => {
                let mut lookahead = None;
                let mut capture = true;
                if !self.xpath31 {
                    for (long, short, positive) in [
                        ("*positive_lookbehind:", "?<=", true),
                        ("*negative_lookbehind:", "?<!", false),
                    ] {
                        if self.eat(long) || self.eat(short) {
                            return self.lookbehind(positive);
                        }
                    }
                    if self.eat("*positive_lookahead:") {
                        lookahead = Some(true);
                    } else if self.eat("*negative_lookahead:") {
                        lookahead = Some(false);
                    }
                    capture = lookahead.is_none();
                }
                if capture && self.chars.get(self.pos) == Some(&'?') {
                    self.pos += 1;
                    capture = false;
                    match self.take()? {
                        ':' => (),
                        c @ ('=' | '!') if !self.xpath31 => {
                            lookahead = Some(c == '=')
                        }
                        '<' if !self.xpath31 => {
                            let start = self.pos;
                            if !self.take()?.is_ascii_alphabetic() {
                                return Err(syntax("invalid capture name"));
                            }
                            while self
                                .chars
                                .get(self.pos)
                                .is_some_and(|c| c.is_ascii_alphanumeric())
                            {
                                self.pos += 1;
                            }
                            let name: String =
                                self.chars[start..self.pos].iter().collect();
                            if self.take()? != '>'
                                || self
                                    .names
                                    .iter()
                                    .any(|(n, _)| n.as_ref() == name)
                            {
                                return Err(syntax(
                                    "invalid or duplicate capture name",
                                ));
                            }
                            self.names.push((
                                name.into_boxed_str(),
                                self.group_count + 1,
                            ));
                            capture = true;
                        }
                        _ => return Err(syntax("invalid group prefix")),
                    }
                }
                let index = if !capture {
                    None
                } else {
                    self.group_count += 1;
                    self.parents.push(self.open.last().copied().unwrap_or(0));
                    self.open.push(self.group_count);
                    Some(self.group_count)
                };
                let first = self.group_count;
                let inner = self.parse_alt()?;
                if lookahead.is_some() {
                    self.ahead.extend(first + 1..=self.group_count);
                }
                if self.peek() != Some(')') {
                    return Err(Error::new(
                        ErrorCode::Forx0002,
                        "unclosed '(' in regex",
                    ));
                }
                self.pos += 1;
                Ok(match index {
                    Some(i) => {
                        self.open.pop();
                        Node::Group { index: i, inner: Box::new(inner) }
                    }
                    None => match lookahead {
                        Some(positive) => Node::Lookahead {
                            positive,
                            inner: Box::new(inner),
                        },
                        None => inner,
                    },
                })
            }
            '[' => self.parse_class(0).map(Node::Atom),
            '\\' => self.parse_escape_node(),
            '*' | '+' | '?' | '{' | '}' | ']' => Err(Error::new(
                ErrorCode::Forx0002,
                format!("unexpected regex metacharacter {ch:?}"),
            )),
            lit => Ok(Node::Atom(Atom::Literal(lit))),
        }
    }

    fn eat(&mut self, text: &str) -> bool {
        let n = text.chars().count();
        let found = self.chars[self.pos..]
            .get(..n)
            .is_some_and(|s| s.iter().copied().eq(text.chars()));
        if found {
            self.pos += n;
        }
        found
    }

    /// Parses the branches of a lookbehind, which are runs of single
    /// characters, up to and including the closing parenthesis.
    fn lookbehind(&mut self, positive: bool) -> Result<Node> {
        let mut branches = vec![Vec::new()];
        loop {
            let atom = match self.peek() {
                Some(')') => {
                    self.pos += 1;
                    return Ok(Node::Lookbehind { positive, branches });
                }
                Some('|') => {
                    self.pos += 1;
                    branches.push(Vec::new());
                    continue;
                }
                Some('(' | '^' | '$') => {
                    return Err(syntax("not allowed in a lookbehind"));
                }
                _ => match self.parse_primary()? {
                    Node::Atom(atom) => atom,
                    _ => return Err(syntax("not allowed in a lookbehind")),
                },
            };
            if let Some(branch) = branches.last_mut() {
                branch.push(atom);
            }
        }
    }

    fn take(&mut self) -> Result<char> {
        let ch = *self
            .chars
            .get(self.pos)
            .ok_or_else(|| syntax("incomplete regular expression"))?;
        self.pos += 1;
        Ok(ch)
    }

    fn parse_escape_node(&mut self) -> Result<Node> {
        if let Some(c @ ('b' | 'B')) = self.chars.get(self.pos) {
            if self.xpath31 {
                return Err(syntax("word boundaries require XPath 4.0"));
            }
            self.pos += 1;
            return Ok(Node::Boundary(*c == 'b'));
        }
        if !self.xpath31 && self.eat("k<") {
            let start = self.pos;
            while self.take()? != '>' {}
            let name: String =
                self.chars[start..self.pos - 1].iter().collect();
            let group = self.names.iter().find(|(n, _)| **n == *name);
            return match group {
                Some((_, n)) if !self.open.contains(n) => {
                    Ok(Node::Backref(*n))
                }
                _ => Err(syntax("invalid back-reference")),
            };
        }
        if self.chars.get(self.pos).is_some_and(char::is_ascii_digit) {
            let mut n = 0usize;
            while let Some(digit) =
                self.chars.get(self.pos).and_then(|c| c.to_digit(10))
            {
                let next = n.saturating_mul(10).saturating_add(digit as usize);
                if next == 0 || next > self.group_count {
                    break;
                }
                self.pos += 1;
                n = next;
            }
            if n == 0 || self.open.contains(&n) {
                return Err(syntax("invalid back-reference"));
            }
            return Ok(Node::Backref(n));
        }
        let item = self.escape()?;
        Ok(Node::Atom(match item {
            ClassItem::Single(ch) => Atom::Literal(ch),
            _ => Atom::Class {
                negated: false,
                items: vec![item],
                subtract: None,
            },
        }))
    }

    fn escape(&mut self) -> Result<ClassItem> {
        let ch = self.take()?;
        match ch {
            'n' => Ok(ClassItem::Single('\n')),
            'r' => Ok(ClassItem::Single('\r')),
            't' => Ok(ClassItem::Single('\t')),
            'p' | 'P' => self.property(ch == 'P'),
            c if "dDsSwWcCiI".contains(c) => Ok(ClassItem::Escape(c)),
            c if r"\|.-^?*+{}()[]$".contains(c) => Ok(ClassItem::Single(c)),
            '#' if !self.xpath31 => Ok(ClassItem::Single(ch)),
            _ => Err(syntax("invalid regular expression escape")),
        }
    }

    fn property(&mut self, neg: bool) -> Result<ClassItem> {
        if self.take()? != '{' {
            return Err(syntax("expected property name"));
        }
        let start = self.pos;
        while self.take()? != '}' {}
        let name: String = self.chars[start..self.pos - 1].iter().collect();
        let assigned = name.split_once('=').filter(|_| !self.xpath31);
        if let Some((property, script)) = assigned {
            let extended = match property {
                "Script" => false,
                "Script_Extensions" => true,
                _ => return Err(syntax("unknown Unicode property")),
            };
            return tables::SCRIPT_NAMES
                .iter()
                .position(|names| names.contains(&script))
                .and_then(|i| u16::try_from(i).ok())
                .map(|i| ClassItem::Script(i, extended, neg))
                .ok_or_else(|| syntax("unknown Unicode script"));
        }
        if let Some(block) = name.strip_prefix("Is") {
            let key = match block {
                "Greek" => "GreekandCoptic",
                "CombiningMarksforSymbols" => {
                    "CombiningDiacriticalMarksforSymbols"
                }
                "PrivateUse" => "PrivateUseArea",
                _ => block,
            };
            let &(_, first, last) = tables::BLOCKS
                .iter()
                .find(|(name, _, _)| *name == key)
                .ok_or_else(|| syntax("unknown Unicode block"))?;
            return Ok(ClassItem::Block(first, last, neg));
        }
        if name.is_empty()
            || !tables::CATEGORIES
                .iter()
                .any(|(_, cat)| cat.starts_with(name.as_bytes()))
        {
            return Err(syntax("unknown Unicode category"));
        }
        Ok(ClassItem::Category(name, neg))
    }

    fn class_item(&mut self) -> Result<ClassItem> {
        match self.take()? {
            '\\' => self.escape(),
            '[' | ']' => Err(syntax("unescaped bracket in character class")),
            c => Ok(ClassItem::Single(c)),
        }
    }

    fn parse_class(&mut self, depth: usize) -> Result<Atom> {
        if depth > 64 {
            return Err(Error::new(
                ErrorCode::LimitExceeded,
                "nested character classes",
            ));
        }
        let negated = self.chars.get(self.pos) == Some(&'^');
        self.pos += usize::from(negated);
        let mut items = Vec::new();
        let mut subtract = None;
        while self.chars.get(self.pos) != Some(&']') {
            if self.chars[self.pos..].starts_with(&['-', '[']) {
                self.pos += 2;
                subtract = Some(Box::new(self.parse_class(depth + 1)?));
                break;
            }
            let item = self.class_item()?;
            if self.chars.get(self.pos) == Some(&'-')
                && !matches!(self.chars.get(self.pos + 1), Some(']' | '['))
            {
                self.pos += 1;
                let (ClassItem::Single(a), ClassItem::Single(b)) =
                    (item, self.class_item()?)
                else {
                    return Err(syntax("expected character range endpoints"));
                };
                if a > b {
                    return Err(syntax("character class range out of order"));
                }
                items.push(ClassItem::Range(a, b));
            } else {
                items.push(item);
            }
        }
        if items.is_empty() || self.take()? != ']' {
            return Err(syntax("invalid character class"));
        }
        Ok(Atom::Class { negated, items, subtract })
    }
}

pub(crate) fn zero_digit(ch: char) -> Option<u32> {
    let i =
        tables::CATEGORIES.partition_point(|(first, _)| *first <= ch as u32);
    let (start, cat) = tables::CATEGORIES[i - 1];
    (cat == *b"Nd").then(|| ch as u32 - (ch as u32 - start) % 10)
}
