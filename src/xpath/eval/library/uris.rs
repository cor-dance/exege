// Taking URIs apart and putting them together (F&O 4.0 §7.6).
use super::native::Call;
use super::strings::decode_uri;
use super::*;

const OPTIONS: [(&str, &str); 3] = [
    ("allow-deprecated-features", "xs:boolean?"),
    ("omit-default-ports", "xs:boolean?"),
    ("unc-path", "xs:boolean?"),
];

pub(super) fn call(name: &str, c: &Call<'_, '_, '_>) -> Result<Sequence> {
    if name == "build-uri" { build(c) } else { parse(c) }
}

fn default_port(scheme: &str) -> Option<&'static str> {
    Some(match &*scheme.to_ascii_lowercase() {
        "http" => "80",
        "https" => "443",
        "ftp" => "21",
        "ssh" => "22",
        _ => return None,
    })
}

/// Whether a scheme has an authority and a path of segments.
fn is_hierarchical(scheme: &str) -> Option<bool> {
    match &*scheme.to_ascii_lowercase() {
        "http" | "https" | "ftp" | "ssh" | "file" | "ldap" | "sftp"
        | "gopher" | "nntp" | "rtsp" | "ws" | "wss" | "jdbc-file" => {
            Some(true)
        }
        "mailto" | "news" | "tag" | "tel" | "urn" | "data" | "jar" => {
            Some(false)
        }
        _ => None,
    }
}

fn has_password(user: &str) -> bool {
    user.split_once(':').is_some_and(|(_, p)| !p.is_empty())
}

fn parse(c: &Call<'_, '_, '_>) -> Result<Sequence> {
    let Some(uri) = c.string(0) else { return Ok(Sequence::empty()) };
    let o = c.options(1, &OPTIONS)?;
    let unc = o.boolean("unc-path", false);
    let mut s = uri.replace('\\', "/");
    let mut take = |mark: char| {
        let (head, tail) = s.split_once(mark)?;
        let tail = tail.to_string();
        s = head.to_string();
        Some(tail).filter(|t| !t.is_empty())
    };
    let fragment = take('#').map(|f| decode_uri(&f));
    let query = take('?');
    let mut scheme = None;
    if let Some((head, tail)) = s.split_once(':') {
        let ok = head.len() > 1
            && head.starts_with(|c: char| c.is_ascii_alphabetic())
            && head.bytes().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')
            });
        if ok {
            scheme = Some(head.to_string());
            s = tail.to_string();
        }
    }
    let absolute = scheme.is_some() && fragment.is_none();
    let is_file = |s: &Option<String>| {
        s.as_ref().is_some_and(|s| s.eq_ignore_ascii_case("file"))
    };
    if scheme.is_none() || is_file(&scheme) {
        let rest = s.trim_start_matches('/');
        let b = rest.as_bytes();
        if b.len() > 1
            && b[0].is_ascii_alphabetic()
            && matches!(b[1], b':' | b'|')
        {
            scheme.get_or_insert_with(|| "file".into());
            s = format!("/{}:{}", &rest[..1], &rest[2..]);
        } else if unc && s.starts_with("//") {
            scheme = Some("file".into());
        }
    }
    let known = scheme.as_deref().and_then(is_hierarchical);
    let hierarchical = match known {
        Some(h) => Some(h),
        None if s.is_empty() => None,
        None => Some(s.starts_with('/')),
    };
    let absolute = absolute && hierarchical != Some(false);
    let mut authority = None;
    let mut filepath = None;
    if is_file(&scheme) {
        let rest = s.trim_start_matches('/');
        let slashes = s.len() - rest.len();
        let b = rest.as_bytes();
        if unc && slashes >= 2 && !rest.is_empty() {
            s = format!("//{rest}");
            filepath = Some(s.clone());
        } else if slashes > 0
            && b.len() > 2
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && b[2] == b'/'
        {
            filepath = Some(rest.to_string());
            s = format!("/{rest}");
        } else {
            if slashes > 0 {
                s = format!("/{rest}");
            }
            filepath = Some(s.clone());
        }
    } else if hierarchical == Some(true) {
        if let Some(rest) = s.strip_prefix("//") {
            let split = match rest.find('/') {
                Some(i) => Some((rest[..i].into(), rest[i..].into())),
                None if rest.is_empty() => None,
                None => Some((rest.to_string(), String::new())),
            };
            if let Some((a, p)) = split {
                authority =
                    Some(a).filter(|a| scheme.is_some() || !a.is_empty());
                s = p;
            }
        }
    }
    let mut user = None;
    let mut host = None;
    let mut port = None;
    if let Some(a) = &authority {
        let rest = match a.split_once('@') {
            Some((u, rest)) => {
                user = Some(u.to_string());
                rest
            }
            None => a,
        };
        if !o.boolean("allow-deprecated-features", false)
            && user.as_deref().is_some_and(has_password)
        {
            user = None;
        }
        let bad =
            || Error::new(ErrorCode::Four0001, "'[' without ']' in a URI");
        let (h, p) = if rest.starts_with('[') {
            let end = rest.find(']').ok_or_else(bad)? + 1;
            let (h, p) = rest.split_at(end);
            match p.strip_prefix(':') {
                Some(p) if !p.contains(':') => (h, Some(p)),
                None if p.is_empty() => (h, None),
                _ => return Err(bad()),
            }
        } else {
            match rest.split_once(':') {
                Some((_, p)) if p.contains(':') => ("", None),
                Some(("", _)) => ("", None),
                Some((h, p)) => (h, Some(p)),
                None => (rest, None),
            }
        };
        host = Some(h.to_string()).filter(|h| !h.is_empty());
        port = p.filter(|p| !p.is_empty()).map(ToString::to_string);
        if o.boolean("omit-default-ports", false)
            && port.as_deref() == scheme.as_deref().and_then(default_port)
        {
            port = None;
        }
    }
    if scheme.is_none() && !s.is_empty() {
        filepath = Some(s.clone());
    }
    let segments: Sequence = if s.is_empty() {
        Sequence::empty()
    } else {
        s.split('/')
            .map(|p| Item::from(Atomic::string(&decode_uri(p))))
            .collect()
    };
    let mut parameters = Sequence::empty();
    if let Some(q) = &query {
        let form = |s: &str| decode_uri(&s.replace('+', " "));
        let mut map = XdmMap::new();
        for token in q.split('&') {
            let (k, v) = token.split_once('=').unwrap_or(("", token));
            let key = Atomic::string(&form(k));
            let old = map.get(&key).cloned().unwrap_or_default();
            map.insert(key, old.concat(native::text(&form(v))));
        }
        parameters = Sequence::one(Item::from(map));
    }
    let text =
        |s: Option<String>| s.map(|s| native::text(&s)).unwrap_or_default();
    let port = match port {
        Some(p) => Integer::parse(&p)
            .map(|n| Sequence::from(Atomic::Integer(n)))
            .map_err(|_| Error::new(ErrorCode::Four0001, "a bad port"))?,
        None => Sequence::empty(),
    };
    let path = Some(s).filter(|s| !s.is_empty());
    Ok(Sequence::one(record(
        "uri-structure-record",
        [
            ("uri", native::text(&uri)),
            ("scheme", text(scheme)),
            (
                "absolute",
                if absolute { native::truth(true) } else { Sequence::empty() },
            ),
            (
                "hierarchical",
                hierarchical.map(native::truth).unwrap_or_default(),
            ),
            ("authority", text(authority)),
            ("userinfo", text(user)),
            ("host", text(host)),
            ("port", port),
            ("path", text(path)),
            ("query", text(query)),
            ("fragment", text(fragment)),
            ("path-segments", segments),
            ("query-parameters", parameters),
            ("filepath", text(filepath.map(|f| decode_uri(&f)))),
        ],
    )))
}

/// Escapes control characters, spaces and the characters in `also`.
fn escape(s: &str, also: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c <= ' ' || also.contains(c) {
            out += &format!("%{:02X}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    out
}

fn build(c: &Call<'_, '_, '_>) -> Result<Sequence> {
    let o = c.options(1, &OPTIONS)?;
    let parts = single_map(&c.vals[0])?;
    let get = |name: &str| {
        parts.get(&Atomic::string(name)).filter(|v| !v.is_empty())
    };
    let atom = |name: &str| get(name)?.first()?.as_atomic().cloned();
    let text = |name: &str| atom(name).map(|a| a.to_xpath_string());
    let scheme = text("scheme");
    let known = scheme.as_deref().and_then(is_hierarchical);
    let flat = atom("hierarchical") == Some(Atomic::Boolean(false))
        || known == Some(false);
    let mut out = String::new();
    if let Some(s) = &scheme {
        out += s;
        out += if flat { ":" } else { "://" };
    }
    let user = text("userinfo").filter(|u| {
        o.boolean("allow-deprecated-features", false) || !has_password(u)
    });
    let host = text("host");
    let port = text("port").filter(|p| {
        !o.boolean("omit-default-ports", false)
            || scheme.as_deref().and_then(default_port) != Some(p)
    });
    if user.is_some() || host.is_some() || port.is_some() {
        if let Some(u) = user {
            out += &format!("{u}@");
        }
        out += &host.unwrap_or_default();
        if let Some(p) = port {
            out += &format!(":{p}");
        }
    } else if let Some(a) = text("authority") {
        out += &a;
    }
    if let Some(segments) = get("path-segments") {
        let all: Vec<String> = segments
            .iter()
            .filter_map(Item::as_atomic)
            .map(|a| {
                let s = a.to_xpath_string();
                if flat { s } else { escape(&s, "%/?#[]") }
            })
            .collect();
        out += &all.join("/");
    } else {
        out += &text("path").unwrap_or_default();
    }
    let query = match get("query-parameters").and_then(Sequence::first) {
        Some(Item::Map(m)) => {
            let code = |a: &Atomic| escape(&a.to_xpath_string(), "%=&#+[]");
            let mut all = Vec::new();
            for (k, v) in m.entries() {
                let key = code(k);
                for v in v.iter().filter_map(Item::as_atomic) {
                    all.push(if key.is_empty() {
                        code(v)
                    } else {
                        format!("{key}={}", code(v))
                    });
                }
            }
            Some(all.join("&"))
        }
        _ => text("query"),
    };
    if let Some(q) = query.filter(|q| !q.is_empty()) {
        out += &format!("?{q}");
    }
    if let Some(f) = text("fragment") {
        out += &format!("#{}", escape(&f, "%#[]"));
    }
    Ok(native::text(&out))
}
