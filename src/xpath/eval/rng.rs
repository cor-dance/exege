// fn:random-number-generator (F&O 4.0 §5.7).
//
// The result is a map with `number` (an `xs:double` in [0, 1)), `next`
// (a function returning the next such map), `permute` (a function
// returning its argument in a random order) and, in XPath 4.0, `take`
// (a function returning as many numbers as asked for). The generator is
// SplitMix64. Its state travels in partial applications of two
// internal functions, so `next` and `permute` are ordinary function
// items.
//
// The function is deterministic: the same seed gives the same maps.
// Without a seed, the seed comes from the context's current time,
// which stays fixed for one evaluation.
use super::*;

/// Namespace of the internal functions behind `next` and `permute`.
/// They are not listed for `function-lookup`.
pub(super) const INTERNAL_NS: &str = "urn:exege:internal";

fn splitmix(state: u64) -> (u64, u64) {
    let state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    (state, z ^ (z >> 31))
}

/// The seed for `random-number-generator($seed)`.
fn seed(vals: &[Sequence], ctx: &DynamicContext<'_, '_>) -> Result<u64> {
    let text = match vals.first().filter(|s| !s.is_empty()) {
        Some(s) => single_atomic(s, ctx)?.to_xpath_string(),
        None => {
            #[cfg(all(feature = "std", not(target_os = "unknown")))]
            {
                let t = ctx.now.duration_since(std::time::UNIX_EPOCH);
                format!("{}", t.map(|d| d.as_nanos()).unwrap_or(0))
            }
            #[cfg(not(all(feature = "std", not(target_os = "unknown"))))]
            {
                String::new()
            }
        }
    };
    // FNV-1a of the seed's string value.
    Ok(text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    }))
}

fn internal(local: &str, arity: usize, state: u64) -> Item {
    let name = OwnedName::new(INTERNAL_NS, local);
    let target = Item::Function(XdmFunction::new(
        Some(name.clone()),
        arity,
        Callable::Named {
            name,
            arity,
            static_ctx: StaticContext::new(),
            focus: None,
            sandboxed: false,
        },
    ));
    let mut bound = vec![Some(Sequence::from(Atomic::integer(state as i64)))];
    bound.resize(arity, None);
    Item::Function(XdmFunction::new(
        None,
        arity - 1,
        Callable::Partial { target, bound },
    ))
}

/// A number in [0, 1).
fn fraction(value: u64) -> f64 {
    (value >> 11) as f64 / (1u64 << 53) as f64
}

/// The map for generator `state`.
fn generator(state: u64, xpath31: bool) -> Sequence {
    let (next, value) = splitmix(state);
    let number = fraction(value);
    let mut map = XdmMap::new();
    map.insert(
        Atomic::string("number"),
        Sequence::from(Atomic::double(number)),
    );
    map.insert(
        Atomic::string("next"),
        Sequence::one(internal("rng-next", 1, next)),
    );
    map.insert(
        Atomic::string("permute"),
        Sequence::one(internal("rng-permute", 2, next)),
    );
    if !xpath31 {
        map.insert(
            Atomic::string("take"),
            Sequence::one(internal("rng-take", 2, state)),
        );
        let label = OwnedName::new(FN_NS, "random-number-generator-record");
        map = map.with_label(label);
    }
    Sequence::from(Item::from(map))
}

pub(super) fn call(
    vals: &[Sequence],
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    Ok(generator(seed(vals, ctx)?, ctx.static_ctx.xpath31))
}

/// Runs `rng-next`, `rng-permute` or `rng-take` with the state bound
/// first.
pub(super) fn internal_call(
    local: &str,
    vals: &[Sequence],
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    let state = match vals.first().map(|s| single_atomic(s, ctx)) {
        Some(Ok(Atomic::Integer(i))) => i.as_i64().unwrap_or(0) as u64,
        _ => {
            return Err(Error::new(
                ErrorCode::Xpty0004,
                "bad generator state",
            ));
        }
    };
    match (local, vals) {
        ("rng-next", [_]) => Ok(generator(state, ctx.static_ctx.xpath31)),
        ("rng-take", [_, count]) => {
            let ty = library::sequence_type_of("xs:nonNegativeInteger")?;
            let count = function_conversion(count, Some(&ty), ctx)?;
            let Atomic::Integer(count) = single_atomic(&count, ctx)? else {
                return Ok(Sequence::empty());
            };
            let count = count.as_i64().unwrap_or(i64::MAX) as usize;
            if count > ctx.max_sequence_len {
                return Err(Error::new(
                    ErrorCode::LimitExceeded,
                    "the sequence is too long",
                ));
            }
            let mut state = state;
            Ok((0..count)
                .map(|_| {
                    let (next, value) = splitmix(state);
                    state = next;
                    Item::from(Atomic::double(fraction(value)))
                })
                .collect())
        }
        ("rng-permute", [_, seq]) => {
            // Fisher-Yates.
            let mut items: Vec<Item> = seq.iter().cloned().collect();
            let mut s = state;
            for i in (1..items.len()).rev() {
                let (n, r) = splitmix(s);
                s = n;
                items.swap(i, (r % (i as u64 + 1)) as usize);
            }
            Ok(items.into_iter().collect())
        }
        _ => Err(Error::new(
            ErrorCode::Xpst0017,
            format!("unknown function {{{INTERNAL_NS}}}{local}"),
        )),
    }
}
