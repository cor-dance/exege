// Named function references and F&O function lookup.
use super::*;

pub(super) fn named(
    name: OwnedName,
    arity: usize,
    ctx: &DynamicContext<'_, '_>,
) -> Sequence {
    let f = XdmFunction::new(
        Some(name.clone()),
        arity,
        Callable::Named { name, arity, static_ctx: ctx.static_ctx.clone() },
    );
    Sequence::one(Item::Function(f))
}

pub(super) fn lookup(
    name: &Sequence,
    arity: &Sequence,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    let (Atomic::QName(qn), Atomic::Integer(n)) =
        (single_atomic(name, ctx)?, single_atomic(arity, ctx)?)
    else {
        return Err(Error::new(
            ErrorCode::Xpty0004,
            "expected QName and integer",
        ));
    };
    let Some(n) = n.as_i64().and_then(|v| usize::try_from(v).ok()) else {
        return Ok(Sequence::empty());
    };
    let q = qn.as_name();
    if available(q.uri(), q.local_name(), n) {
        Ok(named(qn, n, ctx))
    } else {
        Ok(Sequence::empty())
    }
}

fn available(uri: &str, local: &str, n: usize) -> bool {
    match uri {
        MAP_NS => matches!(
            (local, n),
            ("size" | "keys" | "merge" | "entries", 1)
                | ("contains" | "get" | "remove" | "for-each" | "filter", 2)
                | ("put", 3)
        ),
        ARRAY_NS => matches!(
            (local, n),
            ("size" | "head" | "tail" | "flatten" | "reverse" | "members", 1)
                | ("get" | "append" | "for-each" | "filter", 2)
                | ("sort", 1..=3)
                | ("fold-left" | "fold-right", 3)
        ),
        XS_NS => n == 1 && cast::constructor(local),
        FN_NS => match local {
            #[cfg(all(feature = "std", not(target_os = "unknown")))]
            "current-date" | "current-dateTime" | "current-time" => n == 0,
            "position" | "last" | "error" | "true" | "false"
            | "implicit-timezone" => n == 0,
            "root" | "string" | "string-length" | "normalize-space"
            | "number" | "name" | "local-name" | "namespace-uri" | "data" => {
                n <= 1
            }
            "boolean"
            | "not"
            | "count"
            | "empty"
            | "exists"
            | "head"
            | "tail"
            | "reverse"
            | "upper-case"
            | "lower-case"
            | "abs"
            | "floor"
            | "ceiling"
            | "avg"
            | "zero-or-one"
            | "one-or-more"
            | "exactly-one"
            | "codepoints-to-string"
            | "string-to-codepoints"
            | "function-name"
            | "function-arity"
            | "parse-json"
            | "parse-ietf-date"
            | "year-from-dateTime"
            | "year-from-date"
            | "month-from-dateTime"
            | "month-from-date"
            | "day-from-dateTime"
            | "day-from-date"
            | "hours-from-dateTime"
            | "hours-from-time"
            | "minutes-from-dateTime"
            | "minutes-from-time"
            | "seconds-from-dateTime"
            | "seconds-from-time"
            | "years-from-duration"
            | "months-from-duration"
            | "days-from-duration"
            | "hours-from-duration"
            | "minutes-from-duration"
            | "seconds-from-duration"
            | "timezone-from-date"
            | "timezone-from-time"
            | "timezone-from-dateTime"
            | "encode-for-uri"
            | "iri-to-uri"
            | "escape-html-uri"
            | "local-name-from-QName"
            | "namespace-uri-from-QName"
            | "prefix-from-QName" => n == 1,
            "min"
            | "trace"
            | "max"
            | "distinct-values"
            | "string-join"
            | "round"
            | "round-half-to-even"
            | "sum"
            | "adjust-date-to-timezone"
            | "adjust-time-to-timezone"
            | "adjust-dateTime-to-timezone" => matches!(n, 1 | 2),
            "sort" | "tokenize" => matches!(n, 1..=3),
            "concat" => n >= 2,
            "format-integer" | "format-number" => matches!(n, 2 | 3),
            "format-date" | "format-time" | "format-dateTime" => {
                matches!(n, 2 | 5)
            }
            "apply" | "for-each" | "filter" | "remove" | "function-lookup"
            | "QName" | "dateTime" | "codepoint-equal" => n == 2,
            "subsequence" | "substring" | "contains" | "starts-with"
            | "ends-with" | "substring-before" | "substring-after"
            | "compare" | "contains-token" | "deep-equal" | "index-of"
            | "matches" => matches!(n, 2 | 3),
            "insert-before" | "fold-left" | "fold-right" | "for-each-pair" => {
                n == 3
            }
            "replace" => matches!(n, 3 | 4),
            _ => false,
        },
        _ => false,
    }
}

pub(super) fn escape(local: &str, s: &str) -> Atomic {
    use core::fmt::Write;
    let mut out = String::new();
    for b in s.bytes() {
        let keep = match local {
            "encode-for-uri" => {
                b.is_ascii_alphanumeric() || b"-._~".contains(&b)
            }
            "iri-to-uri" => {
                b.is_ascii_graphic() && !b"\"<>\\^\x60{|}".contains(&b)
            }
            _ => (32..=126).contains(&b),
        };
        if keep {
            out.push(b as char);
        } else {
            write!(out, "%{b:02X}").unwrap();
        }
    }
    Atomic::string(&out)
}
