// fn:analyze-string (F&O 4.0 §5.6.6).
//
// The result is an `fn:analyze-string-result` element holding
// `fn:match` and `fn:non-match` elements in input order. Inside a
// match, each capturing group that took part is an `fn:group` element
// with its number in `nr`, nested as the groups nest in the regex.
// In XPath 3.1 a regex that matches the empty string raises FORX0003.
use exi::dom::Document;

use super::*;
use crate::xpath::regex::{Regex, Spans};

/// True if `fn:{local}#{n}` is defined here.
pub(super) fn available(local: &str, n: usize) -> bool {
    local == "analyze-string" && matches!(n, 2 | 3)
}

pub(super) fn call(
    local: &str,
    vals: &[Sequence],
    ctx: &DynamicContext<'_, '_>,
) -> Option<Result<Sequence>> {
    available(local, vals.len()).then(|| analyze(vals, ctx))
}

fn text(doc: &mut Document<'_>, parent: NodeId, chars: &[char]) -> Result<()> {
    if !chars.is_empty() {
        let t = doc.new_text(&chars.iter().collect::<String>());
        doc.append_child(parent, t)?;
    }
    Ok(())
}

/// Writes group `g` of `spans`, spanning `a..b`, into `parent`.
fn group(
    doc: &mut Document<'_>,
    parent: NodeId,
    re: &Regex,
    spans: &Spans,
    g: usize,
    chars: &[char],
) -> Result<()> {
    let Some((a, b)) = spans[g] else { return Ok(()) };
    // A repeated group can end up outside the group around it. It then
    // goes in the next one out that holds it.
    let holder = |n: usize, (from, to): (usize, usize)| {
        let mut g = re.group_parent(n);
        while g != 0 && !spans[g].is_some_and(|(a, b)| a <= from && to <= b) {
            g = re.group_parent(g);
        }
        g
    };
    let mut inner: Vec<(usize, usize, usize)> = spans
        .iter()
        .enumerate()
        .skip(1)
        .filter_map(|(n, span)| {
            let (from, to) = (*span)?;
            (n != g && !re.group_ahead(n) && holder(n, (from, to)) == g)
                .then_some((from, n, to))
        })
        .collect();
    inner.sort_unstable();
    let mut pos = a;
    for (ca, n, cb) in inner {
        if ca < pos || cb > b {
            continue;
        }
        text(doc, parent, &chars[pos..ca])?;
        let el = doc.new_element((FN_NS, "group"))?;
        doc.set_attribute(el, "nr", &n.to_string())?;
        if let Some(name) = re.group_name(n) {
            doc.set_attribute(el, "name", name)?;
        }
        doc.append_child(parent, el)?;
        group(doc, el, re, spans, n, chars)?;
        pos = cb;
    }
    text(doc, parent, &chars[pos..b])
}

fn analyze(
    vals: &[Sequence],
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    let input = opt_string(&vals[0], ctx)?;
    let pattern = opt_string(&vals[1], ctx)?;
    let flags = match vals.get(2) {
        Some(f) => opt_string(f, ctx)?,
        None => String::new(),
    };
    let re = Regex::compile_with(&pattern, &flags, ctx.static_ctx.xpath31)?;
    if re.is_xpath31() && re.is_match("") {
        return Err(Error::new(
            ErrorCode::Forx0003,
            "regex in fn:analyze-string matches a zero-length string",
        ));
    }
    let strings = ctx.docs.strings().ok_or_else(|| {
        Error::new(ErrorCode::Foer0000, "no string pool for new documents")
    })?;
    let chars: Vec<char> = input.chars().collect();
    let mut doc = Document::new(strings);
    let root = doc.new_element((FN_NS, "analyze-string-result"))?;
    doc.set_root(root)?;
    let mut cursor = 0;
    for spans in re.find_spans(&input)? {
        let Some((start, end)) = spans[0] else { continue };
        if cursor < start {
            let el = doc.new_element((FN_NS, "non-match"))?;
            doc.append_child(root, el)?;
            text(&mut doc, el, &chars[cursor..start])?;
        }
        let el = doc.new_element((FN_NS, "match"))?;
        doc.append_child(root, el)?;
        group(&mut doc, el, &re, &spans, 0, &chars)?;
        for (n, span) in spans.iter().enumerate().skip(1) {
            let Some((a, b)) = *span else { continue };
            if !re.group_ahead(n) {
                continue;
            }
            let ahead = doc.new_element((FN_NS, "lookahead-group"))?;
            doc.set_attribute(ahead, "nr", &n.to_string())?;
            if let Some(name) = re.group_name(n) {
                doc.set_attribute(ahead, "name", name)?;
            }
            let value: String = chars[a..b].iter().collect();
            doc.set_attribute(ahead, "value", &value)?;
            doc.set_attribute(ahead, "position", &(a + 1).to_string())?;
            doc.append_child(el, ahead)?;
        }
        cursor = end;
    }
    if cursor < chars.len() {
        let el = doc.new_element((FN_NS, "non-match"))?;
        doc.append_child(root, el)?;
        text(&mut doc, el, &chars[cursor..])?;
    }
    let mut types = BTreeMap::new();
    let view = TreeView::new(&doc);
    for el in core::iter::once(root).chain(view.descendants(root)) {
        if view.kind(el) != Some(XdmNodeKind::Element) {
            continue;
        }
        if let Some(n) = view.node_name(el) {
            if n.uri() == FN_NS {
                match n.local_name() {
                    "analyze-string-result" => {
                        types.insert(
                            el,
                            OwnedName::new(
                                FN_NS,
                                "analyze-string-result-type",
                            ),
                        );
                    }
                    "match" => {
                        types.insert(el, OwnedName::new(FN_NS, "match-type"));
                    }
                    "non-match" => {
                        types.insert(el, OwnedName::new(XS_NS, "string"));
                    }
                    "group" => {
                        types.insert(el, OwnedName::new(FN_NS, "group-type"));
                    }
                    "lookahead-group" => {
                        types.insert(
                            el,
                            OwnedName::new(FN_NS, "lookahead-group-type"),
                        );
                    }
                    _ => {}
                }
            }
        }
        for attr in view.attributes(el) {
            if let Some(an) = view.node_name(attr) {
                if an.uri().is_empty() && an.local_name() == "nr" {
                    types.insert(
                        attr,
                        OwnedName::new(XS_NS, "positiveInteger"),
                    );
                }
            }
        }
    }
    let id = ctx.docs.store_detached(
        doc,
        false,
        None,
        crate::xdm::tree::Detached { types, ..Default::default() },
    );
    Ok(Sequence::from(Node::dom(id, root)))
}
