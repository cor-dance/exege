//! JSON text: accepted exactly when serde_json accepts it, with the
//! same values, and the same after a trip through XML and through maps
//! and arrays.
#![no_main]

mod support;

use exege::ErrorCode;
use exege::xdm::TreeView;
use exege::xpath::json::{
    Duplicates, Json, JsonOptions, parse, to_document, xml_to_json,
};
use libfuzzer_sys::fuzz_target;
use serde::Deserialize;
use serde::de::{Deserializer, MapAccess, SeqAccess, Visitor};

/// A value as serde_json reads it, with every entry of an object.
struct Other(Json);

impl<'de> Deserialize<'de> for Other {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(Reader).map(Other)
    }
}

struct Reader;

impl<'de> Visitor<'de> for Reader {
    type Value = Json;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("JSON")
    }

    fn visit_unit<E>(self) -> Result<Json, E> {
        Ok(Json::Null)
    }

    fn visit_bool<E>(self, b: bool) -> Result<Json, E> {
        Ok(Json::Boolean(b))
    }

    fn visit_u64<E>(self, n: u64) -> Result<Json, E> {
        Ok(Json::Number(n.to_string()))
    }

    fn visit_i64<E>(self, n: i64) -> Result<Json, E> {
        Ok(Json::Number(n.to_string()))
    }

    fn visit_f64<E>(self, n: f64) -> Result<Json, E> {
        Ok(Json::Number(n.to_string()))
    }

    fn visit_str<E>(self, s: &str) -> Result<Json, E> {
        Ok(Json::String(s.into()))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Json, A::Error> {
        let mut out = Vec::new();
        while let Some(Other(v)) = a.next_element()? {
            out.push(v);
        }
        Ok(Json::Array(out))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Json, A::Error> {
        let mut out = Vec::new();
        while let Some((k, Other(v))) = a.next_entry()? {
            out.push((k, v));
        }
        Ok(Json::Object(out))
    }
}

fn other(text: &str) -> Option<Json> {
    let mut d = serde_json::Deserializer::from_str(text);
    d.disable_recursion_limit();
    Other::deserialize(&mut d).ok().map(|v| v.0)
}

/// Changes every string of `json`, names too.
fn each(json: Json, f: &dyn Fn(&str) -> String) -> Json {
    match json {
        Json::String(s) => Json::String(f(&s)),
        Json::Array(a) => {
            Json::Array(a.into_iter().map(|v| each(v, f)).collect())
        }
        Json::Object(o) => Json::Object(
            o.into_iter().map(|(k, v)| (f(&k), each(v, f))).collect(),
        ),
        json => json,
    }
}

/// The string without the escapes that `escape` keeps in it.
fn unescaped(s: &str) -> String {
    let quoted = format!("\"{}\"", s.replace('"', "\\\""));
    serde_json::from_str(&quoted).unwrap_or_else(|e| panic!("{e}: {s:?}"))
}

/// Whether `text` is JSON to serde_json, which here checks only syntax.
fn is_json(text: &str) -> bool {
    let mut d = serde_json::Deserializer::from_str(text);
    d.disable_recursion_limit();
    serde::de::IgnoredAny::deserialize(&mut d).is_ok() && d.end().is_ok()
}

/// Equal, where a number may be written another way.
fn same(a: &Json, b: &Json) -> bool {
    match (a, b) {
        (Json::Number(a), Json::Number(b)) => {
            a.parse::<f64>().unwrap() == b.parse::<f64>().unwrap()
        }
        (Json::Array(a), Json::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        (Json::Object(a), Json::Object(b)) => {
            a.len() == b.len()
                && a.iter().zip(b).all(|((k, a), (l, b))| k == l && same(a, b))
        }
        _ => a == b,
    }
}

fuzz_target!(|data: &[u8]| {
    let Some((flags, text)) = support::input(data) else { return };
    let options = JsonOptions {
        duplicates: match flags & 3 {
            0 => Duplicates::Reject,
            1 => Duplicates::UseFirst,
            2 => Duplicates::UseLast,
            _ => Duplicates::Retain,
        },
        escape: flags & 4 != 0,
        controls: flags & 8 != 0,
        ..JsonOptions::default()
    };
    let retain = options.duplicates == Duplicates::Retain;
    let read = |text: &str| parse(text, &options, &mut |_| Ok("?".into()));
    let strings = support::pool();
    let json = match read(text) {
        Ok(json) => json,
        Err(e) => {
            let valid = match e.code() {
                ErrorCode::LimitExceeded => return,
                ErrorCode::Fojs0003 => {
                    options.duplicates == Duplicates::Reject
                }
                _ => false,
            };
            let rest = text.strip_prefix('\u{feff}').unwrap_or(text);
            assert!(valid || !is_json(rest), "refused: {e}");
            return;
        }
    };
    let rest = text.strip_prefix('\u{feff}').unwrap_or(text);
    assert!(is_json(rest));
    // It refuses numbers beyond xs:double, and half a surrogate pair.
    if let Some(theirs) = other(rest).filter(|_| retain) {
        let ours = match options.escape {
            true => each(json.clone(), &unescaped),
            false => json.clone(),
        };
        let held = |c: char| match c {
            '\t' | '\n' | '\r' => true,
            '\0' | '\u{fffe}' | '\u{ffff}' => false,
            c => c >= ' ' || options.controls,
        };
        let theirs = each(theirs, &|s| {
            let keep = |c| if options.escape || held(c) { c } else { '?' };
            s.chars().map(keep).collect()
        });
        assert!(same(&ours, &theirs), "{ours:?}\n{theirs:?}");
    }
    if !options.controls && !retain {
        let doc = to_document(&json, &strings, options.escape).unwrap();
        let view = TreeView::new(&doc);
        let root = doc.document_node();
        let out = xml_to_json(&view, root, flags & 16 != 0).unwrap();
        let again = read(&out).unwrap();
        assert!(same(&json, &again), "{json:?}\n{again:?}\n{out}");
    }
    let mut x = support::Eval::new(&strings, Vec::new());
    x.text("text", text);
    let Ok(v) = x.run("parse-json($text)") else { return };
    x.bind("v", v);
    // Infinity has no JSON.
    if let Ok(out) = x.run("serialize($v, { 'method': 'json' })") {
        x.bind("out", out);
        x.check("deep-equal(parse-json($out), $v)");
    }
});
