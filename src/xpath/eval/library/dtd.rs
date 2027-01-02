// Document type definitions (XML 1.0 §2.8 to §4.2), for the options
// `trust-external` and `dtd-validation` of `fn:doc` and `fn:parse-xml`.
//
// exi reads the internal subset of a DOCTYPE and no other file. So this
// writes one internal subset that says all that the DTD says: parameter
// entities and conditional sections are resolved, and external entities
// are declared by their text. exi then supplies entities and default
// attributes as if the document held them.
use alloc::collections::{BTreeMap, BTreeSet};

use super::super::*;
use super::strings::is_space;

/// The most text a DTD may grow to, and how deeply its files, entities
/// and content models may nest.
const MAX_TEXT: usize = 16 << 20;
const MAX_DEPTH: usize = 32;

/// Reads a file, given an absolute URI.
type Fetch<'a> = &'a dyn Fn(&str) -> Option<String>;

fn invalid(why: impl Into<String>) -> Error {
    Error::new(ErrorCode::Fodc0007, why.into())
}

fn malformed(why: impl Into<String>) -> Error {
    Error::new(ErrorCode::Fodc0006, why.into())
}

/// The DTD of a document.
pub(super) struct Dtd {
    /// The document, with its whole DTD in the internal subset.
    pub(super) text: String,
    root: String,
    declarations: Vec<String>,
}

/// A parameter entity: its text, or the file that has it.
enum Parameter {
    Text(String),
    File(Option<String>),
}

struct Reader<'a> {
    fetch: Fetch<'a>,
    parameters: BTreeMap<String, Parameter>,
    /// General entities declared so far. The first declaration counts.
    entities: BTreeSet<String>,
    declarations: Vec<String>,
    size: usize,
}

/// Reads the DTD of `xml`. `None` when it has no DOCTYPE.
pub(super) fn read(
    xml: &str,
    base: Option<&str>,
    fetch: Fetch<'_>,
) -> Result<Option<Dtd>> {
    let Some(start) = doctype(xml) else { return Ok(None) };
    let end = || malformed("a DOCTYPE without an end");
    let head = &xml[start + "<!DOCTYPE".len()..];
    if !head.starts_with(is_space) {
        return Err(malformed("no space after <!DOCTYPE"));
    }
    let open = unquoted(head, &['[', '>']).ok_or_else(end)?;
    let mut words = head[..open].trim_matches(is_space).splitn(2, is_space);
    let root = words.next().unwrap_or_default().to_string();
    let external =
        words.next().unwrap_or_default().trim_start_matches(is_space);
    let external = match system(external) {
        Some((uri, "")) => Some(uri),
        None if external.is_empty() => None,
        _ => return Err(malformed("text after the name in a DOCTYPE")),
    };
    let mut r = Reader {
        fetch,
        parameters: BTreeMap::new(),
        entities: BTreeSet::new(),
        declarations: Vec::new(),
        size: 0,
    };
    // The internal subset comes first, so that it wins.
    let mut rest = &head[open..];
    if let Some(subset) = rest.strip_prefix('[') {
        let used = r.subset(subset, base, false, 0)?;
        rest = subset[used..]
            .strip_prefix(']')
            .ok_or_else(end)?
            .trim_start_matches(is_space);
    }
    let rest = rest.strip_prefix('>').ok_or_else(end)?;
    if let Some(uri) = external {
        let (text, uri) = r
            .file(uri, base)
            .ok_or_else(|| invalid(format!("cannot read the DTD {uri}")))?;
        r.subset(&text, Some(&uri), true, 0)?;
    }
    let mut text = String::from(&xml[..start]);
    text.push_str("<!DOCTYPE ");
    text.push_str(&root);
    text.push_str(" [\n");
    for d in &r.declarations {
        text.push_str(d);
        text.push('\n');
    }
    text.push_str("]>");
    text.push_str(rest);
    Ok(Some(Dtd { text, root, declarations: r.declarations }))
}

/// Where the DOCTYPE starts, after comments and processing
/// instructions.
fn doctype(xml: &str) -> Option<usize> {
    let mut at = 0;
    loop {
        let rest = xml[at..]
            .trim_start_matches(['\u{feff}', ' ', '\t'])
            .trim_start_matches(is_space);
        at = xml.len() - rest.len();
        if rest.starts_with("<!DOCTYPE") {
            return Some(at);
        }
        at += markup(rest)?;
    }
}

/// The length of the comment or processing instruction `s` starts with.
fn markup(s: &str) -> Option<usize> {
    let (open, close) = match s {
        _ if s.starts_with("<!--") => (4, "-->"),
        _ if s.starts_with("<?") => (2, "?>"),
        _ => return None,
    };
    Some(open + s[open..].find(close)? + close.len())
}

/// The position of the first of `ends` outside quotes.
fn unquoted(s: &str, ends: &[char]) -> Option<usize> {
    let mut quote = None;
    for (i, c) in s.char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None if ends.contains(&c) => return Some(i),
            None => {}
        }
    }
    None
}

/// The quoted string that `s` starts with, and what follows it.
fn literal(s: &str) -> Option<(&str, &str)> {
    let s = s.trim_start_matches(is_space);
    let quote = s.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    s[1..].split_once(quote)
}

/// The system identifier in `SYSTEM "uri"` or `PUBLIC "id" "uri"`, and
/// what follows it.
fn system(id: &str) -> Option<(&str, &str)> {
    let id = id.trim_start_matches(is_space);
    if let Some(id) = id.strip_prefix("PUBLIC") {
        return literal(literal(id)?.1);
    }
    literal(id.strip_prefix("SYSTEM")?)
}

/// Replaces character references, as in the value of an entity.
fn characters(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some((before, after)) = rest.split_once("&#") {
        out.push_str(before);
        let found = after.split_once(';').and_then(|(n, tail)| {
            let c = match n.strip_prefix('x') {
                Some(n) => u32::from_str_radix(n, 16),
                None => n.parse(),
            };
            Some((char::from_u32(c.ok()?)?, tail))
        });
        match found {
            Some((c, tail)) => {
                out.push(c);
                rest = tail;
            }
            None => {
                out.push_str("&#");
                rest = after;
            }
        }
    }
    out + rest
}

impl Reader<'_> {
    fn file(&self, uri: &str, base: Option<&str>) -> Option<(String, String)> {
        let uri = uri::resolve_ref(uri, base).ok()?;
        let text = (self.fetch)(&uri)?;
        // A text declaration belongs to the file, not to its text.
        let body = match text.strip_prefix("<?xml") {
            Some(t) if t.starts_with(is_space) => t.split_once("?>")?.1,
            _ => &text,
        };
        Some((body.to_string(), uri))
    }

    /// Reads declarations up to `]` or the end, and returns how much of
    /// `s` that is.
    fn subset(
        &mut self,
        s: &str,
        base: Option<&str>,
        external: bool,
        depth: usize,
    ) -> Result<usize> {
        self.size += s.len();
        if depth > MAX_DEPTH || self.size > MAX_TEXT {
            return Err(Error::new(
                ErrorCode::LimitExceeded,
                "the DTD is too large",
            ));
        }
        let mut at = 0;
        loop {
            at = s.len() - s[at..].trim_start_matches(is_space).len();
            let rest = &s[at..];
            if rest.is_empty() || rest.starts_with(']') {
                return Ok(at);
            }
            if let Some(len) = markup(rest) {
                at += len;
            } else if let Some(rest) = rest.strip_prefix('%') {
                let (name, _) = rest
                    .split_once(';')
                    .ok_or_else(|| malformed("'%' without a name"))?;
                at += name.len() + 2;
                let (text, base, outside) = self.parameter(name, base)?;
                let external = external || outside;
                self.subset(&text, base.as_deref(), external, depth + 1)?;
            } else if rest.starts_with("<![") && external {
                at += self.section(rest, base, depth)?;
            } else if rest.starts_with("<!") {
                let (text, len) = self.declaration(rest, base, external)?;
                self.declare(text, base)?;
                at += len;
            } else {
                return Err(malformed("text between declarations"));
            }
        }
    }

    /// The text of a parameter entity, its base URI, and whether it
    /// comes from a file.
    fn parameter(
        &mut self,
        name: &str,
        base: Option<&str>,
    ) -> Result<(String, Option<String>, bool)> {
        let found = match self.parameters.get(name) {
            Some(Parameter::Text(t)) => {
                (t.clone(), base.map(ToString::to_string), false)
            }
            Some(Parameter::File(Some(uri))) => {
                let (text, uri) = self
                    .file(uri, None)
                    .ok_or_else(|| invalid(format!("cannot read {uri}")))?;
                (text, Some(uri), true)
            }
            _ => return Err(invalid(format!("undeclared entity %{name};"))),
        };
        self.size += found.0.len();
        if self.size > MAX_TEXT {
            return Err(Error::new(
                ErrorCode::LimitExceeded,
                "the DTD is too large",
            ));
        }
        Ok(found)
    }

    /// `<![INCLUDE[…]]>` or `<![IGNORE[…]]>`.
    fn section(
        &mut self,
        s: &str,
        base: Option<&str>,
        depth: usize,
    ) -> Result<usize> {
        let end = || malformed("a conditional section without an end");
        let open = s[3..].find('[').ok_or_else(end)? + 3;
        let mut word = s[3..open].trim_matches(is_space).to_string();
        if let Some(name) = word.strip_prefix('%') {
            let name = name.trim_end_matches(';').to_string();
            word = self
                .parameter(&name, base)?
                .0
                .trim_matches(is_space)
                .to_string();
        }
        let mut level = 1;
        let mut at = open + 1;
        while level > 0 {
            let next = |mark| s[at..].find(mark).map(|i| at + i);
            let close = next("]]>").ok_or_else(end)?;
            match next("<![").filter(|i| *i < close) {
                Some(i) => {
                    level += 1;
                    at = i + 3;
                }
                None => {
                    level -= 1;
                    at = close + 3;
                }
            }
        }
        match word.as_str() {
            "IGNORE" => {}
            "INCLUDE" => {
                let body = &s[open + 1..at - 3];
                self.subset(body, base, true, depth + 1)?;
            }
            _ => return Err(malformed("expected INCLUDE or IGNORE")),
        }
        Ok(at)
    }

    /// One declaration with its parameter entities replaced, and its
    /// length in `s`. Outside a file they are allowed only between
    /// declarations (XML 1.0 §2.8).
    fn declaration(
        &mut self,
        s: &str,
        base: Option<&str>,
        external: bool,
    ) -> Result<(String, usize)> {
        let end = || malformed("a declaration without an end");
        let len = unquoted(s, &['>']).ok_or_else(end)? + 1;
        if !external || !s[..len].contains('%') {
            return Ok((s[..len].to_string(), len));
        }
        let entity = s.starts_with("<!ENTITY");
        let mut out = String::new();
        let mut quote = None;
        // Text still to read, the last piece first.
        let mut input = Vec::from([s[..len].to_string()]);
        while let Some(piece) = input.pop() {
            for (i, c) in piece.char_indices() {
                let reference = piece[i..]
                    .strip_prefix('%')
                    .filter(|_| quote.is_none() || entity)
                    .and_then(|r| r.split_once(';'))
                    .filter(|(name, _)| {
                        !name.is_empty() && !name.contains(is_space)
                    });
                if let Some((name, rest)) = reference {
                    let text = self.parameter(name, base)?.0;
                    if input.len() > MAX_DEPTH {
                        return Err(malformed("an entity within itself"));
                    }
                    input.push(rest.to_string());
                    input.push(match quote {
                        None => format!(" {text} "),
                        Some(_) => {
                            text.replace('"', "&#34;").replace('\'', "&#39;")
                        }
                    });
                    break;
                }
                match quote {
                    Some(q) if c == q => quote = None,
                    None if c == '"' || c == '\'' => quote = Some(c),
                    _ => {}
                }
                out.push(c);
            }
        }
        Ok((out, len))
    }

    /// Notes a parameter entity, or keeps any other declaration.
    fn declare(&mut self, text: String, base: Option<&str>) -> Result<()> {
        let Some(entity) = text.strip_prefix("<!ENTITY") else {
            self.declarations.push(text);
            return Ok(());
        };
        let bad = || malformed("an entity without a value");
        let spaced = entity.starts_with(is_space);
        let entity = entity.trim_start_matches(is_space);
        let parameter = entity.strip_prefix('%');
        if !spaced || parameter.is_some_and(|p| !p.starts_with(is_space)) {
            return Err(malformed("no space before the name of an entity"));
        }
        let parameter = parameter.map(|s| s.trim_start_matches(is_space));
        let (name, value) = parameter
            .unwrap_or(entity)
            .split_once(is_space)
            .ok_or_else(bad)?;
        let value = value
            .trim_matches(is_space)
            .trim_end_matches('>')
            .trim_end_matches(is_space);
        let file = system(value);
        let after = file.or_else(|| literal(value)).ok_or_else(bad)?.1;
        let unparsed = after.trim_start_matches(is_space).starts_with("NDATA")
            && file.is_some()
            && parameter.is_none();
        if !after.is_empty() && !unparsed {
            return Err(malformed("text after the value of an entity"));
        }
        if parameter.is_some() {
            if !self.parameters.contains_key(name) {
                let value = match file {
                    Some((uri, _)) => {
                        Parameter::File(uri::resolve_ref(uri, base).ok())
                    }
                    None => Parameter::Text(characters(
                        literal(value).ok_or_else(bad)?.0,
                    )),
                };
                self.parameters.insert(name.into(), value);
            }
            return Ok(());
        }
        if !self.entities.insert(name.into()) {
            return Ok(());
        }
        // One that can't be read is an error where it is used.
        let inline = file
            .filter(|_| !unparsed)
            .and_then(|(uri, _)| self.file(uri, base))
            .map(|(text, _)| {
                let text = text
                    .replace("&#", "&#38;#")
                    .replace('%', "&#37;")
                    .replace('"', "&#34;");
                format!("<!ENTITY {name} \"{text}\">")
            });
        self.size += inline.as_ref().map_or(0, String::len);
        self.declarations.push(inline.unwrap_or(text));
        Ok(())
    }
}

/// What an element may contain.
enum Content {
    Empty,
    Any,
    Mixed(Vec<String>),
    Children(Model),
}

/// Part of a content model, and `?`, `*` or `+` after it.
struct Model {
    kind: ModelKind,
    repeat: Option<char>,
}

enum ModelKind {
    Name(String),
    Sequence(Vec<Model>),
    Choice(Vec<Model>),
}

/// A content model as a machine. The states it can be in are few,
/// however its parts nest and repeat, so the time to match is at most
/// their number times that of the children.
struct Machine<'a>(Vec<State<'a>>);

enum State<'a> {
    Name(&'a str, usize),
    /// Goes on from each of these.
    Any(Vec<usize>),
    End,
}

impl<'a> Machine<'a> {
    /// Adds the states of `model`, which goes on at `next`, and returns
    /// the first of them.
    fn add(&mut self, model: &'a Model, next: usize) -> usize {
        let Some(repeat) = model.repeat else { return self.once(model, next) };
        // The state after one match, from where another may start.
        let after = self.push(State::Any(Vec::from([next])));
        let first = self.once(model, after);
        if repeat != '?' {
            self.0[after] = State::Any(Vec::from([next, first]));
        }
        match repeat {
            '+' => first,
            _ => self.push(State::Any(Vec::from([next, first]))),
        }
    }

    fn once(&mut self, model: &'a Model, next: usize) -> usize {
        match &model.kind {
            ModelKind::Name(name) => self.push(State::Name(name, next)),
            ModelKind::Sequence(parts) => parts
                .iter()
                .rev()
                .fold(next, |next, part| self.add(part, next)),
            ModelKind::Choice(parts) => {
                let firsts = parts.iter().map(|p| self.add(p, next)).collect();
                self.push(State::Any(firsts))
            }
        }
    }

    fn push(&mut self, state: State<'a>) -> usize {
        self.0.push(state);
        self.0.len() - 1
    }
}

impl Model {
    /// Whether the children `names` are what this model says.
    fn fits(&self, names: &[String]) -> bool {
        let mut machine = Machine(Vec::from([State::End]));
        let mut from = Vec::from([machine.add(self, 0)]);
        let states = &machine.0;
        for i in 0..=names.len() {
            let mut seen = Vec::from_iter(states.iter().map(|_| false));
            let mut next = Vec::new();
            while let Some(at) = from.pop() {
                if core::mem::replace(&mut seen[at], true) {
                    continue;
                }
                match &states[at] {
                    State::Any(others) => from.extend(others),
                    State::Name(name, after) => {
                        if names.get(i).is_some_and(|n| n == name) {
                            next.push(*after);
                        }
                    }
                    State::End if i == names.len() => return true,
                    State::End => {}
                }
            }
            from = next;
        }
        false
    }
}

/// Reads a content model, and moves `s` past it.
fn model(s: &mut &str, depth: usize) -> Option<Model> {
    if depth > MAX_DEPTH {
        return None;
    }
    *s = s.trim_start_matches(is_space);
    let kind = if let Some(rest) = s.strip_prefix('(') {
        *s = rest;
        let mut parts = Vec::from([model(s, depth + 1)?]);
        let mut sign = None;
        loop {
            *s = s.trim_start_matches(is_space);
            let c = s.chars().next()?;
            *s = &s[c.len_utf8()..];
            match c {
                ')' => break,
                ',' | '|' if sign.is_none_or(|sign| sign == c) => {
                    sign = Some(c);
                    parts.push(model(s, depth + 1)?);
                }
                _ => return None,
            }
        }
        match sign {
            Some('|') => ModelKind::Choice(parts),
            _ => ModelKind::Sequence(parts),
        }
    } else {
        let end = s.find(|c| is_space(c) || "()|,?*+".contains(c))?;
        let (name, rest) = s.split_at(end);
        *s = rest;
        (!name.is_empty()).then(|| ModelKind::Name(name.into()))?
    };
    let repeat = s.chars().next().filter(|c| "?*+".contains(*c));
    *s = &s[usize::from(repeat.is_some())..];
    Some(Model { kind, repeat })
}

fn content(s: &str) -> Option<Content> {
    let s = s.trim_matches(is_space);
    match s {
        "EMPTY" => return Some(Content::Empty),
        "ANY" => return Some(Content::Any),
        _ => {}
    }
    let inner = s.strip_prefix('(')?.trim_start_matches(is_space);
    if let Some(rest) = inner.strip_prefix("#PCDATA") {
        let names = rest
            .trim_end_matches('*')
            .trim_end_matches(is_space)
            .strip_suffix(')')?;
        let names = names.split('|').map(|s| s.trim_matches(is_space));
        let names = names.filter(|n| !n.is_empty()).map(Into::into);
        return Some(Content::Mixed(names.collect()));
    }
    let mut rest = s;
    let model = model(&mut rest, 0)?;
    rest.trim_matches(is_space).is_empty().then_some(Content::Children(model))
}

struct Attribute {
    name: String,
    /// `CDATA`, `ID` and so on, or empty for a list of values.
    kind: String,
    values: Vec<String>,
    required: bool,
    fixed: Option<String>,
}

/// Reads the attributes of an `ATTLIST` declaration.
fn attributes(mut s: &str) -> Option<Vec<Attribute>> {
    fn word<'a>(s: &mut &'a str) -> Option<&'a str> {
        *s = s.trim_start_matches(is_space);
        let end = s.find(|c| is_space(c) || c == '(').unwrap_or(s.len());
        let (word, rest) = s.split_at(end);
        *s = rest;
        (!word.is_empty()).then_some(word)
    }
    let mut out = Vec::new();
    while !s.trim_start_matches(is_space).is_empty() {
        let name = word(&mut s)?.to_string();
        s = s.trim_start_matches(is_space);
        let mut kind = String::new();
        if !s.starts_with('(') {
            kind = word(&mut s)?.into();
        }
        let mut values = Vec::new();
        s = s.trim_start_matches(is_space);
        if let Some((list, rest)) = s
            .strip_prefix('(')
            .filter(|_| kind.is_empty() || kind == "NOTATION")
            .and_then(|s| s.split_once(')'))
        {
            values = list
                .split('|')
                .map(|v| v.trim_matches(is_space).to_string())
                .collect();
            s = rest.trim_start_matches(is_space);
        }
        let mut fixed = None;
        let mut required = false;
        let mut is_fixed = false;
        if s.starts_with('#') {
            match word(&mut s)? {
                "#REQUIRED" => required = true,
                "#IMPLIED" => {}
                "#FIXED" => is_fixed = true,
                _ => return None,
            }
        }
        if is_fixed || s.starts_with(['"', '\'']) {
            let (value, rest) = literal(s)?;
            fixed = is_fixed.then(|| characters(value));
            s = rest;
        }
        out.push(Attribute { name, kind, values, required, fixed });
    }
    Some(out)
}

fn lexical(name: exi::Name<'_>) -> String {
    match name.prefix() {
        Some(p) if !p.is_empty() => format!("{p}:{}", name.local_name()),
        _ => name.local_name().to_string(),
    }
}

fn is_nmtoken(s: &str) -> bool {
    // Any name character may start one, and a name may not start with
    // each of them.
    !s.is_empty()
        && s.split(':')
            .all(|p| p.is_empty() || super::super::ncname(&format!("_{p}")))
}

fn is_name(s: &str) -> bool {
    !s.starts_with(':')
        && s.split(':').all(|p| p.is_empty() || is_nmtoken(p))
        && super::super::ncname(s.split(':').next().unwrap_or_default())
}

/// The attributes that a DTD declares as `ID`, `IDREF` or `IDREFS`, by
/// element and name. The value is whether they are references.
pub(in crate::xpath::eval) struct IdTypes(BTreeMap<(String, String), bool>);

impl IdTypes {
    pub(in crate::xpath::eval) fn kind(
        &self,
        view: &TreeView<'_, '_>,
        element: NodeId,
        attribute: NodeId,
    ) -> Option<bool> {
        let name = |id| view.node_name(id).map(lexical);
        self.0.get(&(name(element)?, name(attribute)?)).copied()
    }
}

/// Reads the ID types of an internal subset. `None` when it has none.
pub(in crate::xpath::eval) fn ids(subset: &str) -> Option<IdTypes> {
    if !subset.contains("ID") {
        return None;
    }
    let mut r = Reader {
        fetch: &|_| None,
        parameters: BTreeMap::new(),
        entities: BTreeSet::new(),
        declarations: Vec::new(),
        size: 0,
    };
    // A file that is missing hides what comes after it.
    let _ = r.subset(subset, None, false, 0);
    let mut out = BTreeMap::new();
    for d in &r.declarations {
        let Some(s) = d.strip_prefix("<!ATTLIST") else { continue };
        let s = s.strip_suffix('>')?.trim_start_matches(is_space);
        let (element, rest) = s.split_once(is_space)?;
        for a in attributes(rest)? {
            let is_ref = match a.kind.as_str() {
                "ID" => Some(false),
                "IDREF" | "IDREFS" => Some(true),
                _ => None,
            };
            out.entry((element.to_string(), a.name)).or_insert(is_ref);
        }
    }
    let typed = out.into_iter().filter_map(|(k, v)| Some((k, v?)));
    let typed: BTreeMap<_, _> = typed.collect();
    (!typed.is_empty()).then_some(IdTypes(typed))
}

/// The public and system identifiers of an unparsed entity that an
/// internal subset declares.
#[cfg(feature = "xslt")]
pub(crate) fn unparsed(
    subset: &str,
    name: &str,
) -> Option<(Option<String>, String)> {
    let mut r = Reader {
        fetch: &|_| None,
        parameters: BTreeMap::new(),
        entities: BTreeSet::new(),
        declarations: Vec::new(),
        size: 0,
    };
    let _ = r.subset(subset, None, false, 0);
    // The reader keeps the first declaration of a name.
    r.declarations.iter().find_map(|d| {
        let s = d.strip_prefix("<!ENTITY")?.trim_start_matches(is_space);
        let id = s.strip_prefix(name)?;
        let id = id.strip_prefix(is_space)?.trim_start_matches(is_space);
        let (uri, after) = system(id)?;
        if !after.trim_start_matches(is_space).starts_with("NDATA") {
            return None;
        }
        let public = id.strip_prefix("PUBLIC").and_then(literal);
        let public = public.map(|(p, _)| {
            p.split_ascii_whitespace().collect::<Vec<_>>().join(" ")
        });
        Some((public, uri.to_string()))
    })
}

/// Names seen while validating.
#[derive(Default)]
struct Ids {
    known: BTreeSet<String>,
    used: Vec<String>,
}

impl Dtd {
    /// Checks a document against its DTD (XML 1.0 §2.8, "valid").
    /// Returns the white space that stands where only elements may.
    pub(super) fn validate(
        &self,
        view: &TreeView<'_, '_>,
    ) -> Result<Vec<NodeId>> {
        let mut elements = BTreeMap::new();
        let mut lists: BTreeMap<&str, Vec<Attribute>> = BTreeMap::new();
        let mut unparsed = BTreeSet::new();
        for d in &self.declarations {
            let bad = || malformed(format!("bad declaration {d}"));
            let body = d.strip_suffix('>').unwrap_or(d);
            let split = |s: &'_ str| -> Option<(usize, usize)> {
                let start = s.len() - s.trim_start_matches(is_space).len();
                let len = s[start..].find(|c| is_space(c) || c == '(');
                Some((start, start + len.unwrap_or(s.len() - start)))
            };
            if let Some(s) = body.strip_prefix("<!ELEMENT") {
                let (from, to) = split(s).ok_or_else(bad)?;
                let content = content(&s[to..]).ok_or_else(bad)?;
                if elements.insert(&s[from..to], content).is_some() {
                    return Err(invalid(format!(
                        "two declarations of element {}",
                        &s[from..to]
                    )));
                }
            } else if let Some(s) = body.strip_prefix("<!ATTLIST") {
                let (from, to) = split(s).ok_or_else(bad)?;
                let list = lists.entry(&s[from..to]).or_default();
                for a in attributes(&s[to..]).ok_or_else(bad)? {
                    // The first declaration counts.
                    if !list.iter().any(|b| b.name == a.name) {
                        list.push(a);
                    }
                }
            } else if let Some(s) = body.strip_prefix("<!ENTITY") {
                let (from, to) = split(s).ok_or_else(bad)?;
                if s.contains("NDATA") && system(&s[to..]).is_some() {
                    unparsed.insert(&s[from..to]);
                }
            }
        }
        let mut blank = Vec::new();
        let mut ids = Ids::default();
        let top = view.children(view.document_node());
        let root = top
            .into_iter()
            .find(|c| view.kind(*c) == Some(XdmNodeKind::Element))
            .ok_or_else(|| invalid("no root element"))?;
        let name = |id| view.node_name(id).map(lexical).unwrap_or_default();
        if name(root) != self.root {
            return Err(invalid(format!(
                "the root element is {}, not {}",
                name(root),
                self.root
            )));
        }
        let mut open = Vec::from([root]);
        while let Some(el) = open.pop() {
            let tag = name(el);
            let content = elements
                .get(tag.as_str())
                .ok_or_else(|| invalid(format!("undeclared element {tag}")))?;
            let wrong = || invalid(format!("wrong content in element {tag}"));
            let children = view.children(el);
            let mut names = Vec::new();
            for &c in &children {
                match view.kind(c) {
                    Some(XdmNodeKind::Element) => {
                        names.push(name(c));
                        open.push(c);
                    }
                    Some(XdmNodeKind::Text)
                        if matches!(content, Content::Children(_)) =>
                    {
                        if !view.string_value(c).chars().all(is_space) {
                            return Err(wrong());
                        }
                        blank.push(c);
                    }
                    _ => {}
                }
            }
            let fits = match content {
                Content::Any => true,
                Content::Empty => children.is_empty(),
                Content::Mixed(allowed) => {
                    names.iter().all(|n| allowed.contains(n))
                }
                Content::Children(model) => model.fits(&names),
            };
            if !fits {
                return Err(wrong());
            }
            let list = lists.get(tag.as_str()).map_or(&[][..], |l| l);
            let mut found = Vec::new();
            for a in view.attributes(el) {
                let name = name(a);
                let value = view.string_value(a);
                let Some(a) = list.iter().find(|d| d.name == name) else {
                    return Err(invalid(format!(
                        "undeclared attribute {name} on {tag}"
                    )));
                };
                a.check(&value, &mut ids, &unparsed)?;
                found.push(name);
            }
            for a in list.iter().filter(|a| a.required) {
                // exi keeps namespace declarations apart.
                if !found.contains(&a.name) && !a.name.starts_with("xmlns") {
                    return Err(invalid(format!(
                        "no attribute {} on {tag}",
                        a.name
                    )));
                }
            }
        }
        match ids.used.iter().find(|i| !ids.known.contains(*i)) {
            Some(id) => Err(invalid(format!("no element has the ID {id}"))),
            None => Ok(blank),
        }
    }
}

impl Attribute {
    fn check(
        &self,
        value: &str,
        ids: &mut Ids,
        unparsed: &BTreeSet<&str>,
    ) -> Result<()> {
        let wrong = || {
            invalid(format!(
                "wrong value '{value}' for attribute {}",
                self.name
            ))
        };
        if self.kind == "CDATA" {
            let same = self.fixed.as_ref().is_none_or(|f| f == value);
            return if same { Ok(()) } else { Err(wrong()) };
        }
        let words: Vec<&str> =
            value.split(is_space).filter(|w| !w.is_empty()).collect();
        let one = words.len() == 1;
        let names = words.iter().all(|w| is_name(w));
        let fits = match self.kind.as_str() {
            "ID" => one && names && ids.known.insert(words[0].to_string()),
            "IDREF" | "IDREFS" => {
                ids.used.extend(words.iter().map(ToString::to_string));
                names && (one || self.kind == "IDREFS" && !words.is_empty())
            }
            "ENTITY" | "ENTITIES" => {
                words.iter().all(|w| unparsed.contains(w))
                    && (one || self.kind == "ENTITIES" && !words.is_empty())
            }
            "NMTOKEN" => one && is_nmtoken(words[0]),
            "NMTOKENS" => {
                !words.is_empty() && words.iter().all(|w| is_nmtoken(w))
            }
            _ => one && self.values.iter().any(|v| v == words[0]),
        };
        let fixed = self.fixed.as_ref().is_none_or(|f| {
            f.split(is_space).filter(|w| !w.is_empty()).eq(words)
        });
        if fits && fixed { Ok(()) } else { Err(wrong()) }
    }
}
