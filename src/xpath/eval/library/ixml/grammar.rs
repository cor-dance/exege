// Invisible XML grammars, read from text or from XML.
use super::super::super::*;
use crate::xpath::regex::category;

/// How deeply groups may nest.
const MAX_DEPTH: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mark {
    Element,
    Attribute,
    Hidden,
}

/// A set of characters: `['a'-'z'; Nd; "_"]`, or `~[…]` without them.
#[derive(Clone, Debug, Default)]
pub(super) struct Set {
    pub(super) not: bool,
    pub(super) ranges: Vec<(char, char)>,
    /// Unicode categories, of one or two letters.
    pub(super) classes: Vec<String>,
}

impl Set {
    pub(super) fn has(&self, c: char) -> bool {
        let class = || {
            let cat = category(c);
            self.classes.iter().any(|k| match k.as_bytes() {
                b"LC" => matches!(&cat, b"Lu" | b"Ll" | b"Lt"),
                k => cat.starts_with(k),
            })
        };
        let found = self.ranges.iter().any(|&(a, b)| a <= c && c <= b)
            || !self.classes.is_empty() && class();
        found != self.not
    }

    fn add_class(&mut self, code: &str) -> Result<()> {
        let known = code == "LC"
            || crate::xpath::regex::categories()
                .any(|cat| cat.starts_with(code.as_bytes()));
        if !known || code.is_empty() {
            return Err(bad(format!("unknown character class '{code}'")));
        }
        self.classes.push(code.into());
        Ok(())
    }

    fn add_range(&mut self, a: char, b: char) -> Result<()> {
        if a > b {
            return Err(bad("a range that ends before it starts".into()));
        }
        self.ranges.push((a, b));
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub(super) enum Factor {
    Literal {
        text: String,
        shown: bool,
    },
    Set {
        set: Set,
        shown: bool,
    },
    Name {
        name: String,
        mark: Option<Mark>,
        alias: Option<String>,
    },
    Insert(String),
    Group(Vec<Vec<Factor>>),
    Option(Box<Factor>),
    /// `f*`, `f+`, `f**sep` and `f++sep`.
    Repeat {
        factor: Box<Factor>,
        sep: Option<Box<Factor>>,
        empty: bool,
    },
}

#[derive(Clone, Debug)]
pub(super) struct Rule {
    pub(super) name: String,
    pub(super) mark: Option<Mark>,
    pub(super) alias: Option<String>,
    pub(super) alts: Vec<Vec<Factor>>,
}

pub(super) fn bad(why: String) -> Error {
    Error::new(ErrorCode::Foix0001, format!("invalid grammar: {why}"))
}

fn is_name_start(c: char) -> bool {
    c == '_' || category(c)[0] == b'L'
}

fn is_name(c: char) -> bool {
    is_name_start(c)
        || matches!(c, '-' | '.' | '·' | '‿' | '⁀')
        || matches!(&category(c), b"Nd" | b"Mn")
}

fn mark(c: char) -> Option<Mark> {
    Some(match c {
        '^' => Mark::Element,
        '@' => Mark::Attribute,
        '-' => Mark::Hidden,
        _ => return None,
    })
}

fn hex(digits: &str) -> Result<char> {
    u32::from_str_radix(digits, 16)
        .ok()
        .filter(|_| digits.bytes().all(|b| b.is_ascii_hexdigit()))
        .and_then(char::from_u32)
        .ok_or_else(|| bad(format!("#{digits} is not a character")))
}

/// Reads a grammar in its text form.
pub(super) fn parse(text: &str) -> Result<Vec<Rule>> {
    let mut p = Text { chars: text.chars().collect(), pos: 0, depth: 0 };
    p.space()?;
    p.version()?;
    let mut rules = Vec::new();
    loop {
        rules.push(p.rule()?);
        let spaced = p.space()?;
        if p.pos == p.chars.len() {
            return Ok(rules);
        }
        if !spaced {
            return Err(p.wrong("space between rules"));
        }
    }
}

struct Text {
    chars: Vec<char>,
    pos: usize,
    depth: usize,
}

impl Text {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn eat(&mut self, c: char) -> bool {
        let found = self.peek() == Some(c);
        self.pos += usize::from(found);
        found
    }

    /// Eats a character and the space after it.
    fn sign(&mut self, c: char) -> Result<bool> {
        let found = self.eat(c);
        if found {
            self.space()?;
        }
        Ok(found)
    }

    fn wrong(&self, expected: &str) -> Error {
        bad(format!("expected {expected} at character {}", self.pos + 1))
    }

    /// Skips white space and comments, which nest.
    fn space(&mut self) -> Result<bool> {
        let start = self.pos;
        let mut depth = 0usize;
        while let Some(c) = self.peek() {
            match c {
                '{' => depth += 1,
                '}' if depth > 0 => depth -= 1,
                '\t' | '\n' | '\r' => {}
                _ if depth > 0 || category(c) == *b"Zs" => {}
                _ => break,
            }
            self.pos += 1;
        }
        if depth > 0 {
            return Err(self.wrong("the end of a comment"));
        }
        Ok(self.pos > start)
    }

    /// `ixml version "1.0".`
    fn version(&mut self) -> Result<()> {
        let start = self.pos;
        for word in ["ixml", "version"] {
            let end = self.pos + word.len();
            let found = self.chars.get(self.pos..end);
            if !found.is_some_and(|w| w.iter().copied().eq(word.chars())) {
                self.pos = start;
                return Ok(());
            }
            self.pos = end;
            if !self.space()? {
                self.pos = start;
                return Ok(());
            }
        }
        self.string()?;
        self.space()?;
        if !self.eat('.') || !self.space()? {
            return Err(self.wrong("'.' and space after the version"));
        }
        Ok(())
    }

    fn rule(&mut self) -> Result<Rule> {
        let (name, mark, alias) = self.naming()?;
        if !self.eat('=') && !self.eat(':') {
            return Err(self.wrong("'=' or ':'"));
        }
        self.space()?;
        let alts = self.alts()?;
        if !self.eat('.') {
            return Err(self.wrong("'.' at the end of a rule"));
        }
        Ok(Rule { name, mark, alias, alts })
    }

    fn naming(&mut self) -> Result<(String, Option<Mark>, Option<String>)> {
        let mark = self.peek().and_then(mark);
        if mark.is_some() {
            self.pos += 1;
            self.space()?;
        }
        let name = self.name()?;
        self.space()?;
        let mut alias = None;
        if self.sign('>')? {
            alias = Some(self.name()?);
            self.space()?;
        }
        Ok((name, mark, alias))
    }

    fn name(&mut self) -> Result<String> {
        if !self.peek().is_some_and(is_name_start) {
            return Err(self.wrong("a name"));
        }
        let start = self.pos;
        while self.peek().is_some_and(is_name) {
            self.pos += 1;
        }
        // A name may end with a full stop. It ends the rule instead
        // when nothing after it goes on with the rule.
        let end = self.pos;
        if self.chars[end - 1] == '.' {
            self.space()?;
            let goes_on =
                self.peek().is_some_and(|c| "=:>,;|)?*+.".contains(c));
            self.pos = if goes_on { end } else { end - 1 };
        }
        Ok(self.chars[start..self.pos].iter().collect())
    }

    fn alts(&mut self) -> Result<Vec<Vec<Factor>>> {
        let mut alts = Vec::from([self.alt()?]);
        while self.sign(';')? || self.sign('|')? {
            alts.push(self.alt()?);
        }
        Ok(alts)
    }

    fn alt(&mut self) -> Result<Vec<Factor>> {
        let mut out = Vec::new();
        if matches!(self.peek(), None | Some('.' | ';' | '|' | ')')) {
            return Ok(out);
        }
        loop {
            out.push(self.term()?);
            if !self.sign(',')? {
                return Ok(out);
            }
        }
    }

    fn term(&mut self) -> Result<Factor> {
        let factor = Box::new(self.factor()?);
        if self.sign('?')? {
            return Ok(Factor::Option(factor));
        }
        for (c, empty) in [('*', true), ('+', false)] {
            if self.eat(c) {
                let twice = self.eat(c);
                self.space()?;
                let sep = match twice {
                    true => Some(Box::new(self.factor()?)),
                    false => None,
                };
                return Ok(Factor::Repeat { factor, sep, empty });
            }
        }
        Ok(*factor)
    }

    fn factor(&mut self) -> Result<Factor> {
        if self.sign('(')? {
            self.depth += 1;
            if self.depth > MAX_DEPTH {
                return Err(bad("groups nest too deeply".into()));
            }
            let alts = self.alts()?;
            self.depth -= 1;
            if !self.sign(')')? {
                return Err(self.wrong("')'"));
            }
            return Ok(Factor::Group(alts));
        }
        if self.sign('+')? {
            let text = self.characters()?;
            self.space()?;
            return Ok(Factor::Insert(text));
        }
        let start = self.pos;
        let sign = self.peek().and_then(mark);
        if sign.is_some() {
            self.pos += 1;
            self.space()?;
        }
        let shown = sign != Some(Mark::Hidden);
        let factor = match self.peek() {
            Some('"' | '\'' | '#') if sign != Some(Mark::Attribute) => {
                Factor::Literal { text: self.characters()?, shown }
            }
            Some('[' | '~') if sign != Some(Mark::Attribute) => {
                let not = self.sign('~')?;
                Factor::Set { set: self.set(not)?, shown }
            }
            _ => {
                self.pos = start;
                let (name, mark, alias) = self.naming()?;
                return Ok(Factor::Name { name, mark, alias });
            }
        };
        self.space()?;
        Ok(factor)
    }

    /// A string or `#` and the number of a character.
    fn characters(&mut self) -> Result<String> {
        if !self.eat('#') {
            return self.string();
        }
        let start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_hexdigit()) {
            self.pos += 1;
        }
        let digits: String = self.chars[start..self.pos].iter().collect();
        hex(&digits).map(String::from)
    }

    fn string(&mut self) -> Result<String> {
        let quote = self
            .peek()
            .filter(|c| matches!(c, '"' | '\''))
            .ok_or_else(|| self.wrong("a string"))?;
        self.pos += 1;
        let mut out = String::new();
        while let Some(c) = self.peek() {
            self.pos += 1;
            match c {
                '\n' | '\r' => break,
                c if c == quote && !self.eat(quote) => {
                    if out.is_empty() {
                        break;
                    }
                    return Ok(out);
                }
                c => out.push(c),
            }
        }
        Err(self.wrong("one or more characters and a closing quote"))
    }

    fn set(&mut self, not: bool) -> Result<Set> {
        let mut set = Set { not, ..Set::default() };
        if !self.sign('[')? {
            return Err(self.wrong("'['"));
        }
        if self.eat(']') {
            return Ok(set);
        }
        loop {
            match self.peek() {
                Some('"' | '\'' | '#') => {
                    let from = self.characters()?;
                    self.space()?;
                    if self.sign('-')? {
                        let to = self.characters()?;
                        self.space()?;
                        set.add_range(one(&from)?, one(&to)?)?;
                    } else {
                        set.ranges.extend(from.chars().map(|c| (c, c)));
                    }
                }
                _ => {
                    let start = self.pos;
                    while self.peek().is_some_and(|c| c.is_ascii_alphabetic())
                    {
                        self.pos += 1;
                    }
                    let code: String =
                        self.chars[start..self.pos].iter().collect();
                    set.add_class(&code)?;
                    self.space()?;
                }
            }
            if self.eat(']') {
                return Ok(set);
            }
            if !self.sign(';')? && !self.sign('|')? {
                return Err(self.wrong("';' or ']'"));
            }
        }
    }
}

fn one(s: &str) -> Result<char> {
    let mut chars = s.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => Ok(c),
        _ => Err(bad(format!("'{s}' in a range is not one character"))),
    }
}

/// Reads a grammar in its XML form, from the `ixml` element.
pub(super) fn from_xml(
    view: &TreeView<'_, '_>,
    root: NodeId,
) -> Result<Vec<Rule>> {
    let x = Xml { view };
    let mut rules = Vec::new();
    for (el, name) in x.elements(root) {
        match name.as_str() {
            "comment" | "prolog" => {}
            "rule" => {
                let alts = x.alts(el, 0)?;
                rules.push(Rule {
                    name: x.name(el)?,
                    mark: x.mark(el, "mark")?,
                    alias: x.get(el, "alias"),
                    alts,
                });
            }
            name => return Err(bad(format!("unexpected element {name}"))),
        }
    }
    if rules.is_empty() {
        return Err(bad("there are no rules".into()));
    }
    Ok(rules)
}

struct Xml<'a, 'd, 'g> {
    view: &'a TreeView<'d, 'g>,
}

impl Xml<'_, '_, '_> {
    fn elements(&self, id: NodeId) -> Vec<(NodeId, String)> {
        self.view
            .children(id)
            .into_iter()
            .filter(|c| self.view.kind(*c) == Some(XdmNodeKind::Element))
            .filter_map(|c| {
                Some((c, self.view.node_name(c)?.local_name().to_string()))
            })
            .filter(|(_, name)| name != "comment")
            .collect()
    }

    fn get(&self, el: NodeId, name: &str) -> Option<String> {
        let found = self.view.attributes(el).into_iter().find(|a| {
            self.view.node_name(*a).is_some_and(|n| n.is("", name))
        })?;
        Some(self.view.string_value(found))
    }

    fn name(&self, el: NodeId) -> Result<String> {
        self.get(el, "name")
            .filter(|n| n.starts_with(is_name_start) && n.chars().all(is_name))
            .ok_or_else(|| bad("a rule without a proper name".into()))
    }

    fn mark(&self, el: NodeId, name: &str) -> Result<Option<Mark>> {
        let Some(s) = self.get(el, name) else { return Ok(None) };
        one(&s)
            .ok()
            .and_then(mark)
            .map(Some)
            .ok_or_else(|| bad(format!("unknown mark '{s}'")))
    }

    fn shown(&self, el: NodeId) -> Result<bool> {
        match self.mark(el, "tmark")? {
            Some(Mark::Attribute) => Err(bad("unknown mark '@'".into())),
            mark => Ok(mark != Some(Mark::Hidden)),
        }
    }

    fn alts(&self, el: NodeId, depth: usize) -> Result<Vec<Vec<Factor>>> {
        if depth > MAX_DEPTH {
            return Err(bad("groups nest too deeply".into()));
        }
        let mut out = Vec::new();
        for (alt, name) in self.elements(el) {
            if name != "alt" {
                return Err(bad(format!("{name} where alt is expected")));
            }
            let terms = self.elements(alt).into_iter();
            out.push(
                terms
                    .map(|(t, name)| self.term(t, &name, depth))
                    .collect::<Result<_>>()?,
            );
        }
        if out.is_empty() {
            return Err(bad("a rule needs an alt element".into()));
        }
        Ok(out)
    }

    /// The text in `string` or the character in `hex`.
    fn text(&self, el: NodeId) -> Result<Option<String>> {
        match (self.get(el, "string"), self.get(el, "hex")) {
            (Some(s), None) => Ok(Some(s)),
            (None, Some(h)) => hex(&h).map(|c| Some(c.into())),
            _ => Ok(None),
        }
    }

    fn term(&self, el: NodeId, kind: &str, depth: usize) -> Result<Factor> {
        let text = || {
            self.text(el)?
                .ok_or_else(|| bad(format!("{kind} without a string")))
        };
        let inner = |id: NodeId| {
            if depth > MAX_DEPTH {
                return Err(bad("groups nest too deeply".into()));
            }
            let parts = self.elements(id);
            let (first, name) = parts
                .first()
                .ok_or_else(|| bad(format!("{kind} without content")))?;
            self.term(*first, name, depth + 1).map(Box::new)
        };
        Ok(match kind {
            "nonterminal" => Factor::Name {
                name: self.name(el)?,
                mark: self.mark(el, "mark")?,
                alias: self.get(el, "alias"),
            },
            "literal" => {
                Factor::Literal { text: text()?, shown: self.shown(el)? }
            }
            "insertion" => Factor::Insert(text()?),
            "inclusion" | "exclusion" => {
                let mut set =
                    Set { not: kind == "exclusion", ..Set::default() };
                for (m, name) in self.elements(el) {
                    if name != "member" {
                        return Err(bad(format!("{name} in a set")));
                    }
                    self.member(m, &mut set)?;
                }
                Factor::Set { set, shown: self.shown(el)? }
            }
            "alts" => Factor::Group(self.alts(el, depth + 1)?),
            "option" => Factor::Option(inner(el)?),
            "repeat0" | "repeat1" => {
                let parts = self.elements(el);
                let sep = match parts.get(1) {
                    Some((sep, name)) if name == "sep" => Some(inner(*sep)?),
                    Some(_) => {
                        return Err(bad(format!("two terms in {kind}")));
                    }
                    None => None,
                };
                let empty = kind == "repeat0";
                Factor::Repeat { factor: inner(el)?, sep, empty }
            }
            kind => return Err(bad(format!("unexpected element {kind}"))),
        })
    }

    fn member(&self, el: NodeId, set: &mut Set) -> Result<()> {
        if let Some(text) = self.text(el)? {
            set.ranges.extend(text.chars().map(|c| (c, c)));
            return Ok(());
        }
        if let Some(code) = self.get(el, "code") {
            return set.add_class(&code);
        }
        let end = |name| {
            let s = self
                .get(el, name)
                .ok_or_else(|| bad("a member without characters".into()))?;
            match s.strip_prefix('#') {
                Some(digits) if !digits.is_empty() => hex(digits),
                _ => one(&s),
            }
        };
        set.add_range(end("from")?, end("to")?)
    }
}

/// The grammar of grammars (Invisible XML 1.0 §4), for a call without a
/// grammar.
pub(super) const IXML: &str = r##"
ixml: s, prolog?, rule++RS, s.
-s: (whitespace; comment)*.
-RS: (whitespace; comment)+.
-whitespace: -[Zs]; -#9; -#a; -#d.
comment: -"{", (cchar; comment)*, -"}".
-cchar: ~["{}"].
prolog: version, RS.
version: -"ixml", RS, -"version", RS, string, s, -".".
rule: naming, -["=:"], s, -alts, -".".
@mark: ["@^-"].
-naming: (mark, s)?, name, s, (-">", s, alias, s)?.
@name: namestart, namefollower*.
@alias: namestart, namefollower*.
-namestart: ["_"; L].
-namefollower: namestart; ["-.·‿⁀"; Nd; Mn].
alts: alt++(-[";|"], s).
alt: term**(-",", s).
-term: factor; option; repeat0; repeat1.
-factor: terminal; nonterminal; insertion; -"(", s, alts, -")", s.
repeat0: factor, (-"*", s; -"**", s, sep).
repeat1: factor, (-"+", s; -"++", s, sep).
option: factor, -"?", s.
sep: factor.
nonterminal: naming.
-terminal: literal; charset.
literal: quoted; encoded.
-quoted: (tmark, s)?, string, s.
-encoded: (tmark, s)?, -"#", hex, s.
@tmark: ["^-"].
@string: -'"', dchar+, -'"'; -"'", schar+, -"'".
-dchar: ~['"'; #a; #d]; '"', -'"'.
-schar: ~["'"; #a; #d]; "'", -"'".
@hex: ["0"-"9"; "a"-"f"; "A"-"F"]+.
-charset: inclusion; exclusion.
inclusion: (tmark, s)?, set.
exclusion: (tmark, s)?, -"~", s, set.
-set: -"[", s, (member, s)**(-[";|"], s), -"]", s.
member: string; -"#", hex; range; class.
-range: from, s, -"-", s, to.
@from: character.
@to: character.
-character: -'"', dchar, -'"'; -"'", schar, -"'"; "#", hexes.
-hexes: ["0"-"9"; "a"-"f"; "A"-"F"]+.
-class: code.
@code: ["A"-"Z"], ["A"-"Z"; "a"-"z"]?.
insertion: -"+", s, (string; -"#", hex), s.
"##;
