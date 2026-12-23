// An Earley parser for Invisible XML grammars.
use alloc::collections::BTreeMap;

use super::super::super::*;
use super::grammar::{Factor, Mark, Rule, Set, bad};

/// The most items a parse may use, about 40 bytes each.
const MAX_ITEMS: usize = 1 << 25;

#[derive(Clone, Debug)]
pub(super) enum Symbol {
    Char { c: char, shown: bool },
    Set { set: Set, shown: bool },
    Rule { id: usize, mark: Option<Mark>, alias: Option<String> },
    Insert(String),
}

/// What a nonterminal builds. Groups and repetitions become hidden
/// ones.
pub(super) struct Named {
    pub(super) name: String,
    pub(super) mark: Mark,
    /// Indexes of the productions.
    rules: Vec<usize>,
    /// The production that matches the empty string, and whether
    /// others do too.
    empty: Option<(usize, bool)>,
}

pub(super) struct Grammar {
    pub(super) names: Vec<Named>,
    /// The nonterminal and symbols of each production.
    rules: Vec<(usize, Vec<Symbol>)>,
}

impl Grammar {
    pub(super) fn new(source: &[Rule]) -> Result<Self> {
        let mut ids = BTreeMap::new();
        let mut g = Grammar { names: Vec::new(), rules: Vec::new() };
        for r in source {
            let name = r.alias.as_ref().unwrap_or(&r.name).clone();
            let id = g.name(name, r.mark.unwrap_or(Mark::Element));
            if ids.insert(r.name.as_str(), id).is_some() {
                return Err(bad(format!("two rules for {}", r.name)));
            }
        }
        for (id, r) in source.iter().enumerate() {
            g.alts(id, &r.alts, &ids)?;
        }
        g.empties();
        Ok(g)
    }

    fn name(&mut self, name: String, mark: Mark) -> usize {
        let rules = Vec::new();
        self.names.push(Named { name, mark, rules, empty: None });
        self.names.len() - 1
    }

    fn rule(&mut self, id: usize, symbols: Vec<Symbol>) {
        self.names[id].rules.push(self.rules.len());
        self.rules.push((id, symbols));
    }

    /// A hidden nonterminal, and the symbol that stands for it.
    fn hidden(&mut self) -> (usize, Symbol) {
        let id = self.name(String::new(), Mark::Hidden);
        (id, Symbol::Rule { id, mark: None, alias: None })
    }

    fn alts(
        &mut self,
        id: usize,
        alts: &[Vec<Factor>],
        ids: &BTreeMap<&str, usize>,
    ) -> Result<()> {
        for alt in alts {
            let mut out = Vec::new();
            for f in alt {
                self.factor(f, ids, &mut out)?;
            }
            self.rule(id, out);
        }
        Ok(())
    }

    fn factor(
        &mut self,
        f: &Factor,
        ids: &BTreeMap<&str, usize>,
        out: &mut Vec<Symbol>,
    ) -> Result<()> {
        match f {
            Factor::Literal { text, shown } => out.extend(
                text.chars().map(|c| Symbol::Char { c, shown: *shown }),
            ),
            Factor::Set { set, shown } => {
                out.push(Symbol::Set { set: set.clone(), shown: *shown });
            }
            Factor::Insert(text) => out.push(Symbol::Insert(text.clone())),
            Factor::Name { name, mark, alias } => {
                let id = *ids
                    .get(name.as_str())
                    .ok_or_else(|| bad(format!("no rule for {name}")))?;
                let alias = alias.clone();
                out.push(Symbol::Rule { id, mark: *mark, alias });
            }
            Factor::Group(alts) => {
                let (id, symbol) = self.hidden();
                self.alts(id, alts, ids)?;
                out.push(symbol);
            }
            Factor::Option(f) => {
                let (id, symbol) = self.hidden();
                let mut one = Vec::new();
                self.factor(f, ids, &mut one)?;
                self.rule(id, Vec::new());
                self.rule(id, one);
                out.push(symbol);
            }
            // Left recursion takes constant time for each step.
            Factor::Repeat { factor, sep, empty } => {
                let (id, symbol) = self.hidden();
                let mut one = Vec::new();
                self.factor(factor, ids, &mut one)?;
                let mut more = Vec::from([symbol.clone()]);
                if let Some(sep) = sep {
                    self.factor(sep, ids, &mut more)?;
                }
                more.extend(one.iter().cloned());
                self.rule(id, one);
                self.rule(id, more);
                if !*empty {
                    out.push(symbol);
                    return Ok(());
                }
                let (outer, optional) = self.hidden();
                self.rule(outer, Vec::new());
                self.rule(outer, Vec::from([symbol]));
                out.push(optional);
            }
        }
        Ok(())
    }

    /// Finds the nonterminals that match the empty string. Each one's
    /// production uses only those found before it, so that following
    /// them ends.
    fn empties(&mut self) {
        loop {
            let mut found = false;
            for r in 0..self.rules.len() {
                let id = self.rules[r].0;
                if self.names[id].empty.is_none() && self.is_empty(r) {
                    self.names[id].empty = Some((r, false));
                    found = true;
                }
            }
            if !found {
                break;
            }
        }
        for id in 0..self.names.len() {
            let rules = self.names[id].rules.iter();
            let several = rules.filter(|r| self.is_empty(**r)).count() > 1;
            if let Some((_, many)) = &mut self.names[id].empty {
                *many = several;
            }
        }
    }

    fn is_empty(&self, rule: usize) -> bool {
        self.rules[rule].1.iter().all(|s| match s {
            Symbol::Char { .. } | Symbol::Set { .. } => false,
            Symbol::Insert(_) => true,
            Symbol::Rule { id, .. } => self.names[*id].empty.is_some(),
        })
    }
}

/// A production matched up to `dot`, from the input position `origin`.
#[derive(Clone, Copy)]
struct Item {
    rule: usize,
    dot: usize,
    origin: usize,
    /// Where the last symbol before the dot starts.
    back: usize,
    /// Whether it can start elsewhere too.
    several: bool,
}

/// The items that end at one input position.
#[derive(Default)]
struct Column {
    items: Vec<Item>,
    index: BTreeMap<(usize, usize, usize), usize>,
    /// The items that wait for a nonterminal.
    waiting: BTreeMap<usize, Vec<usize>>,
    /// The first production found for a nonterminal and origin, and
    /// whether there are others.
    done: BTreeMap<(usize, usize), (usize, bool)>,
}

impl Column {
    fn add(&mut self, rule: usize, dot: usize, origin: usize, back: usize) {
        match self.index.get(&(rule, dot, origin)) {
            Some(&i) => {
                let item = &mut self.items[i];
                item.several |= item.back != back;
            }
            None => {
                self.index.insert((rule, dot, origin), self.items.len());
                let several = false;
                self.items.push(Item { rule, dot, origin, back, several });
            }
        }
    }
}

/// Part of a derivation: a symbol and the input it matches.
pub(super) struct Part<'a> {
    pub(super) symbol: &'a Symbol,
    pub(super) start: usize,
    pub(super) end: usize,
}

/// A successful parse.
///
/// The first way found to build an item only uses items built before
/// it. So following the first ways ends, even in a grammar where a
/// nonterminal can derive itself.
pub(super) struct Parse<'a> {
    grammar: &'a Grammar,
    columns: Vec<Column>,
    /// Whether the parts read so far had alternatives.
    pub(super) ambiguous: bool,
}

/// Parses with the first rule. The error is how much of the input the
/// grammar can start with.
pub(super) fn parse<'a>(
    g: &'a Grammar,
    input: &[char],
) -> Result<core::result::Result<Parse<'a>, usize>> {
    let mut columns: Vec<Column> = Vec::with_capacity(input.len() + 1);
    let mut next = Column::default();
    for &r in &g.names[0].rules {
        next.add(r, 0, 0, 0);
    }
    let mut used = 0;
    for j in 0..=input.len() {
        let mut col = core::mem::take(&mut next);
        if col.items.is_empty() {
            return Ok(Err(j.saturating_sub(1)));
        }
        let mut i = 0;
        while i < col.items.len() {
            let Item { rule, dot, origin, .. } = col.items[i];
            let (id, symbols) = &g.rules[rule];
            match symbols.get(dot) {
                // What matches nothing was stepped over already.
                None if origin == j => {}
                None => match col.done.get_mut(&(*id, origin)) {
                    Some((_, several)) => *several = true,
                    None => {
                        col.done.insert((*id, origin), (rule, false));
                        let from: &Column = &columns[origin];
                        for &w in from.waiting.get(id).into_iter().flatten() {
                            let w = from.items[w];
                            col.add(w.rule, w.dot + 1, w.origin, origin);
                        }
                    }
                },
                Some(Symbol::Insert(_)) => col.add(rule, dot + 1, origin, j),
                Some(Symbol::Rule { id, .. }) => {
                    let first = !col.waiting.contains_key(id);
                    col.waiting.entry(*id).or_default().push(i);
                    if first {
                        for &r in &g.names[*id].rules {
                            col.add(r, 0, j, j);
                        }
                    }
                    if g.names[*id].empty.is_some() {
                        col.add(rule, dot + 1, origin, j);
                    }
                }
                Some(symbol) => {
                    let fits = input.get(j).is_some_and(|c| match symbol {
                        Symbol::Char { c: want, .. } => c == want,
                        Symbol::Set { set, .. } => set.has(*c),
                        _ => false,
                    });
                    if fits {
                        next.add(rule, dot + 1, origin, j);
                    }
                }
            }
            i += 1;
        }
        used += col.items.len();
        if used > MAX_ITEMS {
            return Err(Error::new(
                ErrorCode::LimitExceeded,
                "the input needs too much memory to parse",
            ));
        }
        columns.push(col);
    }
    let end = input.len();
    let whole = if end == 0 {
        g.names[0].empty.is_some()
    } else {
        columns[end].done.contains_key(&(0, 0))
    };
    if !whole {
        return Ok(Err(end));
    }
    Ok(Ok(Parse { grammar: g, columns, ambiguous: false }))
}

impl<'a> Parse<'a> {
    /// The parts of a nonterminal between two positions, last first.
    pub(super) fn parts(
        &mut self,
        id: usize,
        start: usize,
        end: usize,
    ) -> Vec<Part<'a>> {
        let g = self.grammar;
        if start == end {
            let Some((rule, several)) = g.names[id].empty else {
                return Vec::new();
            };
            self.ambiguous |= several;
            let symbols = g.rules[rule].1.iter().rev();
            return symbols
                .map(|symbol| Part { symbol, start, end })
                .collect();
        }
        let (rule, several) = self.columns[end].done[&(id, start)];
        self.ambiguous |= several;
        let symbols = &g.rules[rule].1;
        let mut out = Vec::with_capacity(symbols.len());
        let mut end = end;
        for dot in (1..=symbols.len()).rev() {
            let col = &self.columns[end];
            let item = col.items[col.index[&(rule, dot, start)]];
            self.ambiguous |= item.several;
            let symbol = &symbols[dot - 1];
            out.push(Part { symbol, start: item.back, end });
            end = item.back;
        }
        out
    }
}
