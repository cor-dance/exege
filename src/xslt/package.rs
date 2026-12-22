// src/xslt/package.rs
//
// XSLT packages: versions, visibility and references to components
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Packages (XSLT 4.0 §3.4).
//!
//! Every `xsl:use-package` compiles its package again, so each use has
//! components of its own. A package is known by its index, and the
//! static context of an expression says which one it belongs to.
//!
//! | Question | Answer |
//! |---|---|
//! | Which declaration does a name mean? | [`Links::target`]: the package's own table, then any overriding declarations |
//! | What does `xsl:original` mean? | The declaration that was overridden |
//! | Who may refer to a component? | [`Visibility`], set by the declaration, `xsl:expose` and `xsl:accept` |

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cmp::Ordering;

use exi::OwnedName;

use crate::{Error, ErrorCode, Result};

/// The kinds of component `xsl:expose` and `xsl:accept` name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Kind {
    Template,
    Function,
    AttributeSet,
    Variable,
    Mode,
    Type,
}

impl Kind {
    /// The kinds a `component` attribute selects.
    pub(crate) fn parse(raw: &str) -> Result<Vec<Kind>> {
        const ALL: [(&str, Kind); 7] = [
            ("template", Kind::Template),
            ("function", Kind::Function),
            ("attribute-set", Kind::AttributeSet),
            ("variable", Kind::Variable),
            ("mode", Kind::Mode),
            ("item-type", Kind::Type),
            ("record-type", Kind::Type),
        ];
        let raw = raw.trim();
        let kinds: Vec<Kind> = ALL
            .iter()
            .filter(|(name, _)| raw == "*" || raw == *name)
            .map(|(_, kind)| *kind)
            .collect();
        if kinds.is_empty() {
            return Err(invalid("component", raw));
        }
        Ok(kinds)
    }
}

fn invalid(attr: &str, raw: &str) -> Error {
    Error::new(ErrorCode::Xtse0020, format!("invalid {attr} {raw:?}"))
}

/// Who may refer to a component (§3.4.5.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Visibility {
    Public,
    Private,
    Final,
    Abstract,
    Hidden,
}

impl Visibility {
    pub(crate) fn parse(raw: &str) -> Result<Self> {
        Ok(match raw.trim() {
            "public" => Visibility::Public,
            "private" => Visibility::Private,
            "final" => Visibility::Final,
            "abstract" => Visibility::Abstract,
            "hidden" => Visibility::Hidden,
            _ => return Err(invalid("visibility", raw)),
        })
    }

    /// Whether `xsl:expose` or `xsl:accept` may give a component with
    /// this visibility the visibility `new`. `expose` also lets a
    /// private component stay private.
    pub(crate) fn allows(self, new: Visibility, expose: bool) -> bool {
        use Visibility::{Abstract, Final, Hidden, Private, Public};
        match self {
            Public => new != Abstract,
            Final => matches!(new, Private | Final | Hidden),
            Abstract => matches!(new, Abstract | Hidden),
            Private => expose && new == Private,
            Hidden => false,
        }
    }

    /// The visibility in a using package that says nothing about the
    /// component.
    pub(crate) fn accepted(self) -> Visibility {
        match self {
            Visibility::Public | Visibility::Final => Visibility::Private,
            _ => Visibility::Hidden,
        }
    }

    /// Whether a caller outside the package may use the component.
    pub(crate) fn is_exposed(self) -> bool {
        matches!(self, Visibility::Public | Visibility::Final)
    }
}

/// A component's symbolic identifier. Functions have one for each
/// number of arguments they take.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Symbol {
    pub kind: Kind,
    pub uri: Box<str>,
    pub local: Box<str>,
    pub arity: usize,
}

impl Symbol {
    pub(crate) fn new(kind: Kind, name: &OwnedName, arity: usize) -> Self {
        let q = name.as_name();
        Symbol {
            kind,
            uri: q.uri().into(),
            local: q.local_name().into(),
            arity,
        }
    }
}

/// A component as one package sees it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Component {
    pub visibility: Visibility,
    /// The package with its declaration.
    pub package: usize,
    /// Whether it is a stylesheet parameter, which is always private.
    pub param: bool,
}

/// The components of every package of a stylesheet.
#[derive(Clone, Debug, Default)]
pub(crate) struct Links {
    /// By package: what each name means there.
    pub components: Vec<BTreeMap<Symbol, Component>>,
    /// The package that overrides a component of another package.
    pub overridden: BTreeMap<(usize, Symbol), usize>,
}

impl Links {
    /// The package that declares what `package` calls `name`. A name
    /// it does not know is its own.
    pub(crate) fn target(
        &self,
        package: usize,
        kind: Kind,
        name: &OwnedName,
        arity: usize,
    ) -> usize {
        if self.components.len() < 2 {
            return package;
        }
        let symbol = Symbol::new(kind, name, arity);
        let mut at = self
            .components
            .get(package)
            .and_then(|c| c.get(&symbol))
            .map_or(package, |c| c.package);
        // Each step leads to a package that uses the one before.
        loop {
            match self.overridden.get(&(at, symbol.clone())) {
                Some(&by) => at = by,
                None => return at,
            }
        }
    }

    pub(crate) fn get(
        &self,
        package: usize,
        symbol: &Symbol,
    ) -> Option<Component> {
        self.components.get(package)?.get(symbol).copied()
    }
}

/// One token of the `names` attribute of `xsl:expose` or `xsl:accept`.
#[derive(Clone, Debug)]
pub(crate) struct NameToken {
    pub uri: Option<Box<str>>,
    pub local: Option<Box<str>>,
    pub arity: Option<usize>,
}

impl NameToken {
    /// Reads a token. `resolve` finds the namespace of a prefix.
    pub(crate) fn parse(
        raw: &str,
        resolve: &dyn Fn(&str) -> Result<String>,
    ) -> Result<Self> {
        let (name, arity) = match raw.rsplit_once('#') {
            Some((name, n)) => (
                name,
                Some(n.parse().map_err(|_| invalid("name token", raw))?),
            ),
            None => (raw, None),
        };
        let part = |s: &str| (s != "*").then(|| Box::from(s));
        let (uri, local) = if let Some(rest) = name.strip_prefix("Q{") {
            let (uri, local) = rest
                .split_once('}')
                .ok_or_else(|| invalid("name token", raw))?;
            (Some(Box::from(uri)), part(local))
        } else if let Some((prefix, local)) = name.split_once(':') {
            let uri = match prefix {
                "*" => None,
                p => Some(resolve(p)?.into_boxed_str()),
            };
            (uri, part(local))
        } else {
            (part(name).map(|_| "".into()), part(name))
        };
        if arity.is_some() && (uri.is_none() || local.is_none()) {
            return Err(invalid("name token", raw));
        }
        Ok(NameToken { uri, local, arity })
    }

    /// 2 for a name, 1 for a wildcard with a namespace or local name,
    /// 0 for `*`.
    pub(crate) fn rank(&self) -> usize {
        usize::from(self.uri.is_some()) + usize::from(self.local.is_some())
    }

    /// Whether the token matches a name that is not a component's.
    pub(crate) fn matches_name(&self, uri: &str, local: &str) -> bool {
        self.uri.as_ref().is_none_or(|u| **u == *uri)
            && self.local.as_ref().is_none_or(|l| **l == *local)
    }

    pub(crate) fn matches(&self, symbol: &Symbol) -> bool {
        let explicit = self.rank() == 2;
        self.uri.as_ref().is_none_or(|u| *u == symbol.uri)
            && self.local.as_ref().is_none_or(|l| *l == symbol.local)
            && match self.arity {
                Some(n) => symbol.kind == Kind::Function && n == symbol.arity,
                None => symbol.kind != Kind::Function || !explicit,
            }
    }
}

/// An `xsl:expose` or `xsl:accept` element.
#[derive(Clone, Debug)]
pub(crate) struct Rule {
    pub kinds: Vec<Kind>,
    pub names: Vec<NameToken>,
    pub visibility: Visibility,
}

impl Rule {
    /// The rank of the best token matching `symbol`.
    pub(crate) fn rank(&self, symbol: &Symbol) -> Option<usize> {
        self.names
            .iter()
            .filter(|n| self.kinds.contains(&symbol.kind) && n.matches(symbol))
            .map(NameToken::rank)
            .max()
    }
}

/// A part of a version number. A name comes before any integer.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Portion {
    Name(String),
    Number(u64),
}

/// A package version (§3.4.1).
#[derive(Clone, Debug)]
pub(crate) struct Version {
    /// Without trailing zeros: 2.0 and 2 are equal.
    parts: Vec<Portion>,
    written: Vec<Portion>,
}

impl Version {
    /// Reads `2.0.5` or `3.10-alpha`.
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        let (numbers, name) =
            raw.split_once('-').map_or((raw, None), |(n, s)| (n, Some(s)));
        let mut parts = Vec::new();
        for n in numbers.split('.') {
            if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            parts.push(Portion::Number(n.parse().ok()?));
        }
        let mut written = parts.clone();
        while parts.last() == Some(&Portion::Number(0)) {
            parts.pop();
        }
        if let Some(name) = name {
            if !crate::xpath::eval::ncname(name) {
                return None;
            }
            parts.push(Portion::Name(name.to_string()));
            written.push(Portion::Name(name.to_string()));
        }
        Some(Version { parts, written })
    }

    fn has_prefix(&self, prefix: &Version) -> bool {
        self.written.starts_with(&prefix.written)
    }
}

impl PartialEq for Version {
    fn eq(&self, other: &Self) -> bool {
        self.parts == other.parts
    }
}

impl Eq for Version {}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        let longer = |rest: &Portion| match rest {
            Portion::Number(_) => Ordering::Greater,
            Portion::Name(_) => Ordering::Less,
        };
        let (a, b) = (&self.parts, &other.parts);
        let n = a.len().min(b.len());
        a[..n].cmp(&b[..n]).then_with(|| match (a.get(n), b.get(n)) {
            (Some(p), _) => longer(p),
            (_, Some(p)) => longer(p).reverse(),
            _ => Ordering::Equal,
        })
    }
}

/// Whether `version` is in `range`, a `PackageVersionRange`. An
/// invalid range raises XTSE0020.
pub(crate) fn in_range(version: &Version, range: &str) -> Result<bool> {
    let bad = || invalid("package-version", range);
    let read = |s: &str| Version::parse(s).ok_or_else(bad);
    // Whether the version is no later than `end`, which may end in .*
    let until = |end: &str| {
        Ok::<_, Error>(match end.trim().strip_suffix(".*") {
            Some(p) => {
                let p = read(p)?;
                *version <= p || version.has_prefix(&p)
            }
            None => *version <= read(end)?,
        })
    };
    if range.trim() == "*" {
        return Ok(true);
    }
    let mut found = false;
    for one in range.split(',') {
        let one = one.trim();
        let words: Vec<&str> = one.split_ascii_whitespace().collect();
        found |= match words[..] {
            ["to", end] => until(end)?,
            [start, "to", end] => read(start)? <= *version && until(end)?,
            [v] => {
                if let Some(p) = v.strip_suffix(".*") {
                    version.has_prefix(&read(p)?)
                } else if let Some(p) = v.strip_suffix('+') {
                    *version >= read(p)?
                } else {
                    *version == read(v)?
                }
            }
            _ => return Err(bad()),
        };
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_ordered() {
        let v = |s| Version::parse(s).unwrap();
        let sorted = [
            "0-rc1",
            "0-rc2",
            "0",
            "1",
            "1.0.2",
            "1.0.3-rc1",
            "1.0.3",
            "1.0.3.2",
            "1.0.10",
        ];
        for w in sorted.windows(2) {
            assert!(v(w[0]) < v(w[1]), "{} < {}", w[0], w[1]);
        }
        assert_eq!(v("1"), v("1.0"));
        assert!(Version::parse("1..2").is_none());
        assert!(Version::parse("1-2").is_none());
    }

    #[test]
    fn version_ranges() {
        let is = |v, r| in_range(&Version::parse(v).unwrap(), r).unwrap();
        assert!(is("9.5.0.8", "9.5.0.8, 9.6+"));
        assert!(is("1.3-beta", "1.3.*"));
        assert!(!is("1.35", "1.3.*"));
        assert!(!is("1.3-beta", "1.3+"));
        assert!(is("4.0-beta", "to 4.0"));
        assert!(!is("4.0.1", "to 4.0"));
        assert!(is("3.3.4621", "to 3.3.*"));
        assert!(!is("3.4.0-beta", "to 3.3.*"));
        assert!(is("5.7.2", "1 to 5.*"));
        assert!(!is("1.0-alpha", "1.0-beta to 1.0"));
        assert!(in_range(&Version::parse("1").unwrap(), "x").is_err());
    }
}
