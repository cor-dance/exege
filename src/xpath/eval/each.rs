// What the loop keeps while it goes through the items of a sequence:
// for `for`, `some` and `every` a `Loop`, and for predicates a `Sift`.
//
// Neither evaluates anything. The loop asks for the next item, and
// gives the value of the body or the predicate back.
use super::run::{Context, Cx};
use super::*;

/// What a loop is for, with the names it binds.
#[derive(Clone, Copy)]
pub(super) enum Kind<'a> {
    For(&'a QNameRef),
    /// `every`, or else `some`.
    Quantified(bool, &'a QNameRef),
    Over(ForEachKind, [Option<&'a QNameRef>; 3]),
}

/// A loop before its input has a value.
#[derive(Clone, Copy)]
pub(super) struct Head<'a> {
    pub(super) kind: Kind<'a>,
    /// The bindings after this one. Each makes a loop inside it.
    pub(super) rest: &'a [(QNameRef, Expr)],
    pub(super) body: &'a Expr,
}

/// The input of a loop. A range does not become a sequence.
pub(super) enum Items {
    All(Sequence),
    Range(ranges::Range),
}

enum Left {
    Items(Sequence),
    /// Whether the range goes on after the limit.
    Range(ranges::Range, bool),
    Pairs(alloc::vec::IntoIter<(Sequence, Sequence)>),
}

pub(super) struct Loop<'a, 'd, 'g> {
    pub(super) head: Head<'a>,
    names: [Option<OwnedName>; 3],
    left: Left,
    at: usize,
    outer: Cx<'a, 'd, 'g>,
    /// The context for the current item.
    pub(super) ctx: Rc<Context<'d, 'g>>,
    out: Sequence,
}

impl<'a, 'd, 'g> Loop<'a, 'd, 'g> {
    pub(super) fn new(
        head: Head<'a>,
        items: Items,
        outer: Cx<'a, 'd, 'g>,
    ) -> Result<Self> {
        let limit = outer.max_sequence_len;
        let left = match (items, head.kind) {
            (Items::Range(r), kind) => {
                let longer = ranges::is_longer(&r, limit);
                // Only `some` and `every` can stop before the limit.
                if longer && !matches!(kind, Kind::Quantified(..)) {
                    return Err(ranges::exceeded(limit));
                }
                Left::Range(ranges::end(r, limit, false), longer)
            }
            (Items::All(input), Kind::Over(ForEachKind::Member, _)) => {
                let mut out = Vec::new();
                for item in input.iter().flat_map(jvalues) {
                    let array = Sequence::one(item);
                    let members = single_array(&array)?.members();
                    out.extend(
                        members.iter().map(|m| (m.clone(), Sequence::empty())),
                    );
                }
                Left::Pairs(out.into_iter())
            }
            (Items::All(input), Kind::Over(ForEachKind::Entry, _)) => {
                let mut out = Vec::new();
                for item in input.iter().flat_map(jvalues) {
                    let map = Sequence::one(item);
                    let entries = single_map(&map)?.entries();
                    out.extend(
                        entries
                            .iter()
                            .map(|(k, v)| (k.clone().into(), v.clone())),
                    );
                }
                Left::Pairs(out.into_iter())
            }
            (Items::All(input), _) => Left::Items(input),
        };
        let bound = match head.kind {
            Kind::For(q) | Kind::Quantified(_, q) => [Some(q), None, None],
            Kind::Over(_, names) => names,
        };
        let mut names = [None, None, None];
        for (name, q) in names.iter_mut().zip(bound) {
            if let Some(q) = q {
                *name = Some(outer.static_ctx.resolve_var_name(q)?);
            }
        }
        let ctx = outer.shared();
        let out = Sequence::empty();
        Ok(Loop { head, names, left, at: 0, outer, ctx, out })
    }

    /// Binds the next item. Answers `false` after the last.
    pub(super) fn next(&mut self) -> Result<bool> {
        let (item, value) = match &mut self.left {
            Left::Items(items) => match items.get(self.at) {
                Some(item) => (Sequence::one(item.clone()), Sequence::empty()),
                None => return Ok(false),
            },
            Left::Range(range, longer) => match range.next() {
                Some(n) => (ranges::item(n)?, Sequence::empty()),
                None if *longer => {
                    return Err(ranges::exceeded(self.outer.max_sequence_len));
                }
                None => return Ok(false),
            },
            Left::Pairs(pairs) => match pairs.next() {
                Some(pair) => pair,
                None => return Ok(false),
            },
        };
        self.at += 1;
        let ctx = Rc::make_mut(&mut self.ctx);
        ctx.vars = self.outer.vars.clone();
        let [name, second, position] = &self.names;
        if let Some(name) = name {
            ctx.bind_var(name.clone(), item);
        }
        if let Some(name) = second {
            ctx.bind_var(name.clone(), value);
        }
        if let Some(name) = position {
            let at = Atomic::integer(self.at as i64);
            ctx.bind_var(name.clone(), at.into());
        }
        Ok(true)
    }

    /// Takes the value of the body. Gives the value of the loop if that
    /// decides it.
    pub(super) fn take(
        &mut self,
        value: Sequence,
    ) -> Result<Option<Sequence>> {
        if let Kind::Quantified(every, _) = self.head.kind {
            let answer = value.effective_boolean_value()?;
            let decides = answer != every;
            return Ok(decides.then(|| Atomic::boolean(answer).into()));
        }
        self.out = core::mem::take(&mut self.out).concat(value);
        Ok(None)
    }

    /// The value of the loop after the last item.
    pub(super) fn finish(self) -> Sequence {
        match self.head.kind {
            Kind::Quantified(every, _) => Atomic::boolean(every).into(),
            _ => self.out,
        }
    }
}

/// `E[P1][P2]…`, from the items of `E`.
pub(super) struct Sift<'a, 'd, 'g> {
    items: Sequence,
    at: usize,
    out: Sequence,
    predicates: &'a [Expr],
    /// Whether the predicate has the same value for all items, and is
    /// evaluated once.
    once: bool,
    /// Whether the items are in reverse document order.
    reverse: bool,
    outer: Cx<'a, 'd, 'g>,
    ctx: Option<Rc<Context<'d, 'g>>>,
}

impl<'a, 'd, 'g> Sift<'a, 'd, 'g> {
    pub(super) fn new(
        items: Sequence,
        predicates: &'a [Expr],
        reverse: bool,
        outer: Cx<'a, 'd, 'g>,
    ) -> Self {
        Sift {
            items,
            at: 0,
            out: Sequence::empty(),
            predicates,
            once: false,
            reverse,
            outer,
            ctx: None,
        }
    }

    /// The next predicate that `eval` cannot evaluate, and its context.
    pub(super) fn next(
        &mut self,
        eval: impl Fn(&Expr, &Context<'d, 'g>) -> Option<Result<Sequence>>,
    ) -> Result<Option<(&'a Expr, Cx<'a, 'd, 'g>)>> {
        while let Some((predicate, rest)) = self.predicates.split_first() {
            let Some(item) = self.items.get(self.at) else {
                self.items = core::mem::take(&mut self.out);
                self.at = 0;
                self.predicates = rest;
                continue;
            };
            let size = self.items.len();
            self.once = self.at == 0 && size > 1 && is_constant(predicate);
            let cx = if self.once {
                self.outer.clone()
            } else {
                let shared =
                    self.ctx.get_or_insert_with(|| self.outer.shared());
                let ctx = Rc::make_mut(shared);
                ctx.context_item = Some(item.clone());
                ctx.context_value = None;
                ctx.position = self.at + 1;
                ctx.size = size;
                Cx::Made(shared.clone())
            };
            match eval(predicate, &cx) {
                Some(value) => self.take(value?)?,
                None => return Ok(Some((predicate, cx))),
            }
        }
        Ok(None)
    }

    /// Takes the value of the predicate that `next` gave last.
    pub(super) fn take(&mut self, value: Sequence) -> Result<()> {
        let places = places(&value, &self.outer);
        if !self.once {
            self.at += 1;
            let keep = match places {
                Some(places) => places.contains(&(self.at as f64)),
                None => value.effective_boolean_value()?,
            };
            if let (true, Some(item)) = (keep, self.items.get(self.at - 1)) {
                self.out.push(item.clone());
            }
            return Ok(());
        }
        match places {
            Some(mut places) => {
                places.sort_by(f64::total_cmp);
                places.dedup();
                self.items = places
                    .into_iter()
                    .filter(|n| *n >= 1.0 && n % 1.0 == 0.0)
                    .filter_map(|n| self.items.get(n as usize - 1).cloned())
                    .collect();
            }
            None if value.effective_boolean_value()? => {}
            None => self.items = Sequence::empty(),
        }
        self.predicates = &self.predicates[1..];
        Ok(())
    }

    /// The items that are left, in document order.
    pub(super) fn finish(self) -> Sequence {
        if !self.reverse || self.items.len() < 2 {
            return self.items;
        }
        let mut items: Vec<_> = self.items.into_iter().collect();
        items.reverse();
        items.into_iter().collect()
    }
}

/// The positions that a predicate's value selects, if it is a number
/// or, in XPath 4.0, several numbers.
pub(super) fn places(
    value: &Sequence,
    ctx: &DynamicContext<'_, '_>,
) -> Option<Vec<f64>> {
    if value.is_empty() || value.len() > 1 && ctx.static_ctx.xpath31 {
        return None;
    }
    value
        .iter()
        .map(|item| match item {
            Item::Atomic(a) if a.atomic_type().is_numeric() => a.to_f64().ok(),
            _ => None,
        })
        .collect()
}

/// Whether an expression has the same value for every item. Only
/// common forms count.
pub(super) fn is_constant(e: &Expr) -> bool {
    let mut parts = Vec::new();
    let mut next = Some(e);
    while let Some(e) = next {
        match e {
            Expr::Literal(_) | Expr::VarRef(_) => {}
            Expr::Binary {
                op:
                    BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::To,
                left,
                right,
            } => parts.extend([&**left, &**right]),
            Expr::Sequence(items) => parts.extend(items),
            _ => return false,
        }
        next = parts.pop();
    }
    true
}
