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
//! (`(...)`), and flags `i`, `m`, `s`, `x`.
//!
//! Backtracking is bounded by a step budget so pathological patterns
//! fail with [`ErrorCode::LimitExceeded`] instead of hanging.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::{Error, ErrorCode, Result};

const MAX_STEPS: usize = 500_000;

/// Parsed regex flags (`i`, `m`, `s`, `x`).
#[derive(Copy, Clone, Debug, Default)]
pub struct RegexFlags {
    pub case_insensitive: bool,
    pub multiline: bool,
    pub dot_all: bool,
    pub ignore_ws: bool,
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
    flags: RegexFlags,
    group_count: usize,
}

/// A single match span (char indices) and captured substrings.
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
    Quant { inner: Box<Node>, min: usize, max: Option<usize>, greedy: bool },
    Group { index: usize, inner: Box<Node> },
    StartAnchor,
    EndAnchor,
}

#[derive(Clone, Debug)]
enum Atom {
    Literal(char),
    Any,
    Class { negated: bool, items: Vec<ClassItem> },
}

#[derive(Clone, Debug)]
enum ClassItem {
    Single(char),
    Range(char, char),
    Digit,
    NonDigit,
    Word,
    NonWord,
    Space,
    NonSpace,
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
        let flags = RegexFlags::parse(flags)?;
        let chars: Vec<char> = pattern.chars().collect();
        let mut p = Parser { chars, pos: 0, flags, group_count: 0 };
        let expr = p.parse_alt()?;
        if p.pos != p.chars.len() {
            return Err(Error::new(
                ErrorCode::Forx0002,
                format!("unexpected regex character {:?}", p.chars[p.pos]),
            ));
        }
        Ok(Regex { expr, flags, group_count: p.group_count })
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

    /// Finds the leftmost match starting at or after character index
    /// `start`.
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
        validate_replacement(replacement)?;
        let chars: Vec<char> = input.chars().collect();
        let mut out = String::new();
        let mut cursor = 0usize;
        let matches = self.find_all(input)?;
        for m in matches {
            if m.start == m.end {
                return Err(Error::new(
                    ErrorCode::Forx0003,
                    "regex in fn:replace matches a zero-length string",
                ));
            }
            for &c in &chars[cursor..m.start] {
                out.push(c);
            }
            apply_replacement(replacement, &m, &mut out);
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
        if input.is_empty() {
            return Ok(Vec::new());
        }
        let chars: Vec<char> = input.chars().collect();
        let matches = self.find_all(input)?;
        let mut out = Vec::new();
        let mut cursor = 0usize;
        for m in matches {
            if m.start == m.end {
                return Err(Error::new(
                    ErrorCode::Forx0003,
                    "regex in fn:tokenize matches a zero-length string",
                ));
            }
            out.push(chars[cursor..m.start].iter().collect());
            cursor = m.end;
        }
        out.push(chars[cursor..].iter().collect());
        Ok(out)
    }

    fn find_from(&self, chars: &[char], from: usize) -> Result<Option<Match>> {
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
                let mut groups = Vec::with_capacity(self.group_count + 1);
                let full: String = chars[start..end].iter().collect();
                groups.push(Some(full.into_boxed_str()));
                for cap in caps.into_iter().skip(1) {
                    groups.push(cap.map(|(a, b)| {
                        chars[a..b].iter().collect::<String>().into_boxed_str()
                    }));
                }
                return Ok(Some(Match { start, end, groups }));
            }
        }
        Ok(None)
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
        Node::StartAnchor => {
            let ok = pos == 0
                || (flags.multiline && chars.get(pos - 1) == Some(&'\n'));
            if ok { cont(pos, caps, steps) } else { Ok(None) }
        }
        Node::EndAnchor => {
            let ok = pos == chars.len()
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
    ci && a.to_lowercase().eq(b.to_lowercase())
}

fn atom_matches(atom: &Atom, ch: char, flags: &RegexFlags) -> bool {
    match atom {
        Atom::Literal(l) => char_eq(ch, *l, flags.case_insensitive),
        Atom::Any => flags.dot_all || (ch != '\n' && ch != '\r'),
        Atom::Class { negated, items } => {
            let hit = items.iter().any(|it| match it {
                ClassItem::Single(c) => {
                    char_eq(ch, *c, flags.case_insensitive)
                }
                ClassItem::Range(a, b) => {
                    if flags.case_insensitive {
                        let lc = ch.to_lowercase().next().unwrap_or(ch);
                        let la = a.to_lowercase().next().unwrap_or(*a);
                        let lb = b.to_lowercase().next().unwrap_or(*b);
                        (la..=lb).contains(&lc)
                    } else {
                        (*a..=*b).contains(&ch)
                    }
                }
                ClassItem::Digit => ch.is_ascii_digit(),
                ClassItem::NonDigit => !ch.is_ascii_digit(),
                ClassItem::Word => ch.is_alphanumeric() || ch == '_',
                ClassItem::NonWord => !(ch.is_alphanumeric() || ch == '_'),
                ClassItem::Space => matches!(ch, ' ' | '\t' | '\r' | '\n'),
                ClassItem::NonSpace => !matches!(ch, ' ' | '\t' | '\r' | '\n'),
            });
            if *negated { !hit } else { hit }
        }
    }
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
    flags: RegexFlags,
    group_count: usize,
}

impl Parser {
    fn skip_ws(&mut self) {
        if self.flags.ignore_ws {
            while self.pos < self.chars.len()
                && matches!(self.chars[self.pos], ' ' | '\t' | '\r' | '\n')
            {
                self.pos += 1;
            }
        }
    }

    fn peek(&mut self) -> Option<char> {
        self.skip_ws();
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
        self.skip_ws();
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
            '$' => Ok(Node::EndAnchor),
            '.' => Ok(Node::Atom(Atom::Any)),
            '(' => {
                let non_capturing = self.chars.get(self.pos) == Some(&'?')
                    && self.chars.get(self.pos + 1) == Some(&':');
                let index = if non_capturing {
                    self.pos += 2;
                    None
                } else {
                    self.group_count += 1;
                    Some(self.group_count)
                };
                let inner = self.parse_alt()?;
                if self.peek() != Some(')') {
                    return Err(Error::new(
                        ErrorCode::Forx0002,
                        "unclosed '(' in regex",
                    ));
                }
                self.pos += 1;
                Ok(match index {
                    Some(i) => {
                        Node::Group { index: i, inner: Box::new(inner) }
                    }
                    None => inner,
                })
            }
            '[' => self.parse_class(),
            '\\' => self.parse_escape_node(),
            '*' | '+' | '?' | '{' | '}' | ']' => Err(Error::new(
                ErrorCode::Forx0002,
                format!("unexpected regex metacharacter {ch:?}"),
            )),
            lit => Ok(Node::Atom(Atom::Literal(lit))),
        }
    }

    fn parse_escape_node(&mut self) -> Result<Node> {
        let Some(&ch) = self.chars.get(self.pos) else {
            return Err(Error::new(
                ErrorCode::Forx0002,
                "trailing backslash in regex",
            ));
        };
        self.pos += 1;
        match ch {
            'd' => Ok(Node::Atom(Atom::Class {
                negated: false,
                items: vec![ClassItem::Digit],
            })),
            'D' => Ok(Node::Atom(Atom::Class {
                negated: false,
                items: vec![ClassItem::NonDigit],
            })),
            'w' => Ok(Node::Atom(Atom::Class {
                negated: false,
                items: vec![ClassItem::Word],
            })),
            'W' => Ok(Node::Atom(Atom::Class {
                negated: false,
                items: vec![ClassItem::NonWord],
            })),
            's' => Ok(Node::Atom(Atom::Class {
                negated: false,
                items: vec![ClassItem::Space],
            })),
            'S' => Ok(Node::Atom(Atom::Class {
                negated: false,
                items: vec![ClassItem::NonSpace],
            })),
            'n' => Ok(Node::Atom(Atom::Literal('\n'))),
            'r' => Ok(Node::Atom(Atom::Literal('\r'))),
            't' => Ok(Node::Atom(Atom::Literal('\t'))),
            other => Ok(Node::Atom(Atom::Literal(other))),
        }
    }

    fn parse_class(&mut self) -> Result<Node> {
        let negated = if self.chars.get(self.pos) == Some(&'^') {
            self.pos += 1;
            true
        } else {
            false
        };
        let mut items = Vec::new();
        while self.pos < self.chars.len() {
            let ch = self.chars[self.pos];
            if ch == ']' && !items.is_empty() {
                self.pos += 1;
                return Ok(Node::Atom(Atom::Class { negated, items }));
            }
            if ch == '\\' {
                self.pos += 1;
                let Some(&esc) = self.chars.get(self.pos) else {
                    return Err(Error::new(
                        ErrorCode::Forx0002,
                        "unclosed escape in character class",
                    ));
                };
                self.pos += 1;
                match esc {
                    'd' => items.push(ClassItem::Digit),
                    'D' => items.push(ClassItem::NonDigit),
                    'w' => items.push(ClassItem::Word),
                    'W' => items.push(ClassItem::NonWord),
                    's' => items.push(ClassItem::Space),
                    'S' => items.push(ClassItem::NonSpace),
                    'n' => items.push(ClassItem::Single('\n')),
                    'r' => items.push(ClassItem::Single('\r')),
                    't' => items.push(ClassItem::Single('\t')),
                    other => items.push(ClassItem::Single(other)),
                }
                continue;
            }
            self.pos += 1;
            if self.chars.get(self.pos) == Some(&'-')
                && self.chars.get(self.pos + 1).is_some_and(|&c| c != ']')
            {
                self.pos += 1; // '-'
                let end = self.chars[self.pos];
                self.pos += 1;
                let end_ch = if end == '\\' {
                    let Some(&e) = self.chars.get(self.pos) else {
                        return Err(Error::new(
                            ErrorCode::Forx0002,
                            "invalid range escape",
                        ));
                    };
                    self.pos += 1;
                    e
                } else {
                    end
                };
                if end_ch < ch {
                    return Err(Error::new(
                        ErrorCode::Forx0002,
                        "character class range out of order",
                    ));
                }
                items.push(ClassItem::Range(ch, end_ch));
            } else {
                items.push(ClassItem::Single(ch));
            }
        }
        Err(Error::new(ErrorCode::Forx0002, "unclosed '[' in regex"))
    }
}
