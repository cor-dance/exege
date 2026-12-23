// More map and array functions (F&O 4.0 §17.1, §17.3).
//
// | Function | Errors |
// |---|---|
// | `map:entry`, `map:find` | none |
// | `map:merge` | `duplicates`: `reject` (FOJS0003), `use-first` (default), `use-last`, `use-any`, `combine`; other values FOJS0005 |
// | `array:subarray` | start outside 1..=size+1 or end past the array: FOAY0001; negative length: FOAY0002 |
// | `array:remove`, `array:put` | position outside 1..=size: FOAY0001 |
// | `array:insert-before` | position outside 1..=size+1: FOAY0001 |
// | `array:join`, `array:for-each-pair` | none |
use super::*;

/// True if `map:{local}#{n}` is defined here.
pub(super) fn map_available(local: &str, n: usize) -> bool {
    matches!((local, n), ("entry" | "find", 2) | ("merge", 1 | 2))
}

/// True if `array:{local}#{n}` is defined here.
pub(super) fn array_available(local: &str, n: usize) -> bool {
    matches!(
        (local, n),
        ("subarray", 2 | 3)
            | ("remove", 2)
            | ("insert-before" | "put" | "for-each-pair", 3)
            | ("join", 1)
    )
}

pub(super) fn map_call<'g>(
    local: &str,
    vals: &[Sequence],
    ctx: &DynamicContext<'_, 'g>,
) -> Option<Result<Sequence>> {
    Some(match (local, vals) {
        ("entry", [k, v]) => single_atomic(k, ctx).map(|key| {
            let mut map = new_map(ctx);
            map.insert(key, v.clone());
            Sequence::from(Item::from(map))
        }),
        ("merge", [maps] | [maps, _]) => merge(maps, vals.get(1), ctx),
        ("find", [input, k]) => single_atomic(k, ctx).map(|key| {
            let mut found = Vec::new();
            find(input, &key, &mut found);
            Sequence::from(Item::from(XdmArray::from_members(found)))
        }),
        _ => return None,
    })
}

fn merge(
    maps: &Sequence,
    options: Option<&Sequence>,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    let mut rule = "use-first".to_string();
    if let Some(opts) = options {
        if let Some(v) = single_map(opts)?.get(&Atomic::string("duplicates")) {
            rule = match v.first().and_then(Item::as_atomic) {
                Some(
                    Atomic::String(s)
                    | Atomic::DerivedString(s, _)
                    | Atomic::UntypedAtomic(s),
                ) if v.len() == 1 => s.to_string(),
                _ => {
                    return Err(Error::new(
                        ErrorCode::Xpty0004,
                        "duplicates must be an xs:string",
                    ));
                }
            };
        }
    }
    if !matches!(
        rule.as_str(),
        "reject" | "use-first" | "use-last" | "use-any" | "combine"
    ) {
        return Err(Error::new(
            ErrorCode::Fojs0005,
            format!("unknown duplicates option '{rule}'"),
        ));
    }
    let mut out = new_map(ctx);
    for item in maps.iter() {
        let map = item.as_map().ok_or_else(|| {
            Error::new(ErrorCode::Xpty0004, "map:merge expects maps")
        })?;
        for (k, v) in map.entries() {
            let value = match (out.get(k), rule.as_str()) {
                (None, _) | (Some(_), "use-last") => v.clone(),
                (Some(_), "reject") => {
                    return Err(Error::new(
                        ErrorCode::Fojs0003,
                        "duplicate key in map:merge",
                    ));
                }
                (Some(old), "combine") => old.clone().concat(v.clone()),
                (Some(_), _) => continue,
            };
            out.insert(k.clone(), value);
        }
    }
    Ok(Sequence::from(Item::from(out)))
}

/// Collects the values of `key` in every map reachable from `input`
/// through maps and arrays, in order.
fn find(input: &Sequence, key: &Atomic, found: &mut Vec<Sequence>) {
    for item in input.iter() {
        match item {
            Item::Map(map) => {
                for (k, v) in map.entries() {
                    if k.same_key(key) {
                        found.push(v.clone());
                    }
                    find(v, key, found);
                }
            }
            Item::Array(array) => {
                for member in array.members() {
                    find(member, key, found);
                }
            }
            _ => (),
        }
    }
}

fn integer(seq: &Sequence, ctx: &DynamicContext<'_, '_>) -> Result<i64> {
    Ok(single_atomic(seq, ctx)?.to_f64()? as i64)
}

fn out_of_range(i: i64) -> Error {
    Error::new(ErrorCode::Foay0001, format!("array index {i} out of range"))
}

fn array(members: Vec<Sequence>) -> Sequence {
    Sequence::from(Item::from(XdmArray::from_members(members)))
}

pub(super) fn array_call<'g>(
    local: &str,
    vals: &[Sequence],
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Option<Result<Sequence>> {
    let run = || -> Result<Sequence> {
        match (local, vals) {
            ("subarray", [a, start] | [a, start, _]) => {
                let members = single_array(a)?.members();
                let size = members.len() as i64;
                let start = integer(start, ctx)?;
                if !ctx.static_ctx.xpath31 && (start < 1 || start > size + 1) {
                    return Err(Error::new(
                        ErrorCode::Foay0001,
                        "array position out of bounds",
                    ));
                }
                let len = match vals.get(2) {
                    Some(l) => integer(l, ctx)?,
                    None => size - start + 1,
                };
                if len < 0 {
                    return Err(Error::new(
                        ErrorCode::Foay0002,
                        "negative array length",
                    ));
                }
                if start < 1 || start + len > size + 1 {
                    return Err(out_of_range(start));
                }
                let from = (start - 1) as usize;
                Ok(array(members[from..from + len as usize].to_vec()))
            }
            ("remove", [a, positions]) => {
                let members = single_array(a)?.members();
                let mut drop = Vec::new();
                for p in positions.iter() {
                    let p = integer(&Sequence::one(p.clone()), ctx)?;
                    if p < 1 || p > members.len() as i64 {
                        return Err(out_of_range(p));
                    }
                    drop.push(p as usize - 1);
                }
                Ok(array(
                    members
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| !drop.contains(i))
                        .map(|(_, m)| m.clone())
                        .collect(),
                ))
            }
            ("insert-before" | "put", [a, pos, member]) => {
                let mut members = single_array(a)?.members().to_vec();
                let p = integer(pos, ctx)?;
                let last = members.len() as i64 + i64::from(local != "put");
                if p < 1 || p > last {
                    return Err(out_of_range(p));
                }
                let i = p as usize - 1;
                if local == "put" {
                    members[i] = member.clone();
                } else {
                    members.insert(i, member.clone());
                }
                Ok(array(members))
            }
            ("join", [arrays]) => {
                let mut members = Vec::new();
                for item in arrays.iter() {
                    let Item::Array(a) = item else {
                        return Err(Error::new(
                            ErrorCode::Xpty0004,
                            "array:join expects arrays",
                        ));
                    };
                    members.extend(a.members().iter().cloned());
                }
                Ok(array(members))
            }
            ("for-each-pair", [a1, a2, f]) => {
                let (a1, a2) = (single_array(a1)?, single_array(a2)?);
                let f = single_item(f)?;
                let mut members = Vec::new();
                for (x, y) in a1.members().iter().zip(a2.members()) {
                    members.push(eval_call_item(
                        f,
                        &[x.clone(), y.clone()],
                        ctx,
                        host,
                    )?);
                }
                Ok(array(members))
            }
            _ => {
                Err(Error::new(ErrorCode::Xpst0017, "unknown array function"))
            }
        }
    };
    array_available(local, vals.len()).then(run)
}
