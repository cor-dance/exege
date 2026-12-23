// Comma-separated values (F&O 4.0 §17.5).
use super::native::Call;
use super::strings::is_space;
use super::*;

const NAMES: &[(&str, &str)] = &[
    ("separator", "xs:string?"),
    ("quote-character", "xs:string?"),
    ("comment-marker", "xs:string?"),
    ("trim-whitespace", "xs:boolean?"),
    ("header", "(xs:boolean | xs:string)*"),
    ("select-columns", "xs:integer*"),
    ("trim-rows", "xs:boolean?"),
];

struct Table {
    columns: Vec<String>,
    /// Whether the caller or the data gives names.
    named: bool,
    rows: Vec<Vec<String>>,
}

pub(super) fn call(name: &str, c: &Call<'_, '_, '_>) -> Result<Sequence> {
    let text = if name == "csv-doc" {
        let source = &c.vals[..1];
        let name = OwnedName::new(FN_NS, "unparsed-text");
        let v = eval_engine_call(&name, source, c.ctx, c.host)?;
        if v.is_empty() {
            return Ok(v);
        }
        single_atomic(&v, c.ctx)?.to_xpath_string()
    } else {
        match c.string(0) {
            Some(s) => s,
            None => return Ok(Sequence::empty()),
        }
    };
    let table = parse(&text, c)?;
    if name == "csv-to-xml" {
        return to_xml(&table, c);
    }
    let mut index = XdmMap::new();
    for (i, name) in table.columns.iter().enumerate() {
        let key = Atomic::string(name);
        if !name.is_empty() && index.get(&key).is_none() {
            index.insert(key, native::number(i + 1));
        }
    }
    let strings = |row: &[String]| -> Vec<Sequence> {
        row.iter().map(|s| native::text(s)).collect()
    };
    let columns: Sequence =
        strings(&table.columns).into_iter().flatten().collect();
    let rows: Sequence =
        table.rows.iter().flat_map(|r| native::array(strings(r))).collect();
    let index = Sequence::one(Item::from(index));
    let get = c.expression(
        "fn($r as xs:integer, $c as (xs:integer | xs:string)) as xs:string { \
            let $n := if ($c instance of xs:integer) then $c \
                else if (map:contains($index, $c)) then $index($c) \
                else error(QName('http://www.w3.org/2005/xqt-errors', 'err:FOCV0004'), 'no column ' || $c) \
            return array:get($rows[$r] otherwise [], $n, '') }",
        &[("rows", rows.clone()), ("index", index.clone())],
    )?;
    Ok(Sequence::one(record(
        "parsed-csv-structure-record",
        [
            ("columns", columns),
            ("column-index", index),
            ("rows", rows),
            ("get", get),
        ],
    )))
}

fn parse(text: &str, c: &Call<'_, '_, '_>) -> Result<Table> {
    let o = c.options(1, NAMES)?;
    let bad = |m: String| Error::new(ErrorCode::Focv0002, m);
    let one = |name: &str, default: Option<char>| -> Result<Option<char>> {
        let Some(s) = o.string(name) else { return Ok(default) };
        let mut chars = s.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) if c != '\n' => Ok(Some(c)),
            _ => Err(bad(format!("'{name}' must be one character"))),
        }
    };
    let separator = one("separator", Some(','))?;
    let quote = one("quote-character", Some('"'))?;
    let comment = one("comment-marker", None)?;
    if separator == quote || comment == separator || comment == quote {
        return Err(bad("one character has two roles".into()));
    }
    let trim = o.boolean("trim-whitespace", false);
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut rows = split(&text, separator, quote, comment, trim)?;
    let header = o.get("header").cloned().unwrap_or_default();
    let mut names = Vec::new();
    let mut named = false;
    let mut from_data = false;
    match header.first() {
        Some(Item::Atomic(Atomic::Boolean(b))) if header.len() == 1 => {
            from_data = *b;
        }
        _ => {
            for i in header.iter().filter_map(Item::as_atomic) {
                if let Atomic::Boolean(_) = i {
                    return Err(Error::new(
                        ErrorCode::Xpty0004,
                        "'header' mixes booleans and names",
                    ));
                }
                names.push(i.to_xpath_string());
                named = true;
            }
        }
    }
    let pick: Vec<i64> = o
        .get("select-columns")
        .into_iter()
        .flat_map(Sequence::iter)
        .filter_map(|i| match i {
            Item::Atomic(Atomic::Integer(n)) => Some(n.as_i64().unwrap_or(0)),
            _ => None,
        })
        .collect();
    if !pick.is_empty() {
        for row in &mut rows {
            *row = pick
                .iter()
                .map(|n| {
                    usize::try_from(n - 1)
                        .ok()
                        .and_then(|i| row.get(i).cloned())
                        .unwrap_or_default()
                })
                .collect();
        }
    } else if o.boolean("trim-rows", false) {
        let width = rows.first().map_or(0, Vec::len);
        // One wide row and many short ones make a table much larger
        // than the text.
        let short = rows.iter().map(|r| width.saturating_sub(r.len()));
        if short.sum::<usize>() > c.ctx.max_sequence_len() {
            return Err(Error::new(
                ErrorCode::LimitExceeded,
                "'trim-rows' adds too many fields",
            ));
        }
        for row in &mut rows {
            row.resize(width, String::new());
        }
    }
    if from_data && !rows.is_empty() {
        named = true;
        names = rows
            .remove(0)
            .into_iter()
            .map(|s| s.trim_matches(is_space).to_string())
            .collect();
    }
    Ok(Table { columns: names, named, rows })
}

fn split(
    text: &str,
    separator: Option<char>,
    quote: Option<char>,
    comment: Option<char>,
    trim: bool,
) -> Result<Vec<Vec<String>>> {
    let bad = |m: &str| Error::new(ErrorCode::Focv0001, m.to_string());
    let mut rows = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(first) = chars.peek().copied() {
        if Some(first) == comment {
            for c in chars.by_ref() {
                if c == '\n' {
                    break;
                }
            }
            continue;
        }
        let mut row = Vec::new();
        let mut quoted = false;
        let mut blank = false;
        loop {
            let mut field = String::new();
            if chars.peek().copied() == quote && quote.is_some() {
                quoted = true;
                chars.next();
                loop {
                    let c = chars
                        .next()
                        .ok_or_else(|| bad("a quoted field has no end"))?;
                    if Some(c) != quote {
                        field.push(c);
                    } else if chars.peek().copied() == quote {
                        chars.next();
                        field.push(c);
                    } else {
                        break;
                    }
                }
                let next = chars.peek().copied();
                if next.is_some() && next != Some('\n') && next != separator {
                    return Err(bad("text follows a quoted field"));
                }
            } else {
                while let Some(c) =
                    chars.next_if(|c| *c != '\n' && Some(*c) != separator)
                {
                    field.push(c);
                }
                if trim {
                    field = field.trim_matches(is_space).to_string();
                    // A blank last line is no row.
                    let last = chars.peek().is_none();
                    if last && row.is_empty() && field.is_empty() {
                        blank = true;
                        break;
                    }
                }
            }
            row.push(field);
            match chars.next() {
                Some('\n') | None => break,
                _ => {}
            }
        }
        if blank {
            break;
        }
        if row.len() == 1 && row[0].is_empty() && !quoted {
            row.clear();
        }
        rows.push(row);
    }
    Ok(rows)
}

fn to_xml(table: &Table, c: &Call<'_, '_, '_>) -> Result<Sequence> {
    let escape = |s: &str| {
        let mut out = String::new();
        for c in s.chars() {
            match c {
                '&' => out += "&amp;",
                '<' => out += "&lt;",
                '>' => out += "&gt;",
                '"' => out += "&quot;",
                '\t' | '\n' | '\r' => {
                    out += &format!("&#{};", u32::from(c));
                }
                '\0'..='\u{1f}' | '\u{fffe}' | '\u{ffff}' => {
                    out.push('\u{fffd}');
                }
                c => out.push(c),
            }
        }
        out
    };
    let mut out = format!("<csv xmlns=\"{FN_NS}\">");
    let last = table.columns.iter().rposition(|n| !n.is_empty());
    if let Some(last) = last.filter(|_| table.named) {
        out += "<columns>";
        for name in &table.columns[..=last] {
            out += &format!("<column>{}</column>", escape(name));
        }
        out += "</columns>";
    }
    out += "<rows>";
    for row in &table.rows {
        out += "<row>";
        for (i, field) in row.iter().enumerate() {
            match table.columns.get(i).filter(|n| !n.is_empty()) {
                Some(n) => out += &format!("<field column=\"{}\">", escape(n)),
                None => out += "<field>",
            }
            out += &escape(field);
            out += "</field>";
        }
        out += "</row>";
    }
    out += "</rows></csv>";
    let name = OwnedName::new(FN_NS, "parse-xml");
    eval_engine_call(&name, &[native::text(&out)], c.ctx, c.host)
}
