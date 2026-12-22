// XPath 1.0 compatibility mode (XPath 4.0 §2.2.1), for XSLT where the
// version is 1.0.
//
// | Where | Rule |
// |---|---|
// | Arithmetic | The first value as a double; an empty operand is NaN |
// | `=` and the like | One boolean makes both booleans. A number makes both sides of a pair numbers, and so do `<`, `<=`, `>` and `>=` |
// | Function arguments | The first item where one is wanted, then `fn:string` or `fn:number` |
use super::*;

/// `fn:number` of one value.
fn number(a: &Atomic) -> Atomic {
    Atomic::double(match a {
        Atomic::Boolean(b) => f64::from(u8::from(*b)),
        a => a.to_f64().unwrap_or(f64::NAN),
    })
}

/// An operand of an arithmetic operator.
pub(super) fn operand(
    seq: &Sequence,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Atomic> {
    let atoms = ctx.docs.atomize_sequence(seq, ctx.atomization)?;
    Ok(match atoms.first() {
        None => Atomic::double(f64::NAN),
        Some(
            a @ (Atomic::Boolean(_)
            | Atomic::String(_)
            | Atomic::DerivedString(..)
            | Atomic::UntypedAtomic(_)),
        ) => number(a),
        Some(a) if a.atomic_type().is_numeric() => number(a),
        Some(a) => a.clone(),
    })
}

/// A general comparison.
pub(super) fn compare(
    op: BinaryOp,
    l: &Sequence,
    r: &Sequence,
    ctx: &DynamicContext<'_, '_>,
) -> Result<bool> {
    let boolean = |s: &Sequence| {
        s.len() == 1
            && matches!(s.first(), Some(Item::Atomic(Atomic::Boolean(_))))
    };
    let atoms = |s: &Sequence| ctx.docs.atomize_sequence(s, ctx.atomization);
    let (l, r) = if boolean(l) || boolean(r) {
        let truth = |s: &Sequence| {
            s.effective_boolean_value().map(|b| vec![Atomic::boolean(b)])
        };
        (truth(l)?, truth(r)?)
    } else {
        (atoms(l)?, atoms(r)?)
    };
    let ordered = !matches!(op, BinaryOp::GenEq | BinaryOp::GenNe);
    for a in &l {
        for b in &r {
            let numbers = ordered
                || a.atomic_type().is_numeric()
                || b.atomic_type().is_numeric();
            let found = if numbers {
                collated_comparison(op, &number(a), &number(b), true, ctx)?
            } else {
                collated_comparison(op, a, b, true, ctx)?
            };
            if found {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// What a parameter of a function wants.
#[derive(Copy, Clone, PartialEq)]
enum Want {
    Any,
    One,
    Text,
    Number,
}

fn wants(local: &str, index: usize, count: usize) -> Want {
    use Want::*;
    match (local, index) {
        (
            "name" | "local-name" | "namespace-uri" | "string" | "number"
            | "generate-id" | "root" | "node-name" | "base-uri"
            | "document-uri" | "concat",
            _,
        ) => One,
        (
            "contains"
            | "starts-with"
            | "ends-with"
            | "substring-before"
            | "substring-after"
            | "translate"
            | "normalize-space"
            | "string-length"
            | "upper-case"
            | "lower-case"
            | "matches"
            | "replace"
            | "tokenize"
            | "encode-for-uri"
            | "iri-to-uri"
            | "escape-html-uri"
            | "system-property"
            | "element-available"
            | "string-to-codepoints"
            | "normalize-unicode"
            | "doc"
            | "doc-available"
            | "unparsed-entity-uri"
            | "unparsed-text"
            | "resolve-uri",
            _,
        ) => Text,
        ("function-available", 0) => Text,
        ("substring", 0) => Text,
        ("string-join", 1) => Text,
        ("lang", 0) => Text,
        ("key" | "format-number", _) if index == count => Any,
        ("key", 0) => Text,
        ("format-number", 0) => Number,
        ("format-number", _) => Text,
        ("substring" | "subsequence", 1 | 2) => Number,
        ("floor" | "ceiling" | "abs", _) => Number,
        ("round" | "round-half-to-even", 0) => Number,
        ("remove" | "insert-before", 1) => One,
        _ => Any,
    }
}

/// The arguments of a function in the `fn` namespace.
pub(super) fn arguments(
    local: &str,
    vals: &[Sequence],
    ctx: &DynamicContext<'_, '_>,
) -> Result<Vec<Sequence>> {
    let convert = |(i, v): (usize, &Sequence)| {
        let want = wants(local, i, vals.len());
        let first =
            || v.first().cloned().map_or_else(Sequence::empty, Sequence::one);
        Ok(match want {
            Want::Any => v.clone(),
            Want::One if v.len() < 2 => v.clone(),
            Want::One => first(),
            Want::Text => Sequence::from(Atomic::string(&match v.first() {
                Some(item) => ctx.item_string(item)?,
                None => String::new(),
            })),
            Want::Number => {
                let atoms =
                    ctx.docs.atomize_sequence(&first(), ctx.atomization)?;
                Sequence::from(match atoms.first() {
                    Some(a) => number(a),
                    None => Atomic::double(f64::NAN),
                })
            }
        })
    };
    vals.iter().enumerate().map(convert).collect()
}
