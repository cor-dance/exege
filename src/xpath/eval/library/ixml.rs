// Invisible XML 1.0 (F&O 4.0 §17.6).
//
// | Step | Where |
// |---|---|
// | Read a grammar from text or XML | `grammar.rs` |
// | Match the input | `earley.rs` |
// | Build a document from the match | here |
//
// An input that matches in several ways gives one of the results, with
// `ixml:state="ambiguous"`.
mod earley;
mod grammar;

use self::earley::{Grammar, Parse, Symbol};
use self::grammar::Mark;
use super::native::Call;
use super::*;
use crate::xdm::lexical::is_xml_char;

const NS: &str = "http://invisiblexml.org/NS";

/// The internal function that parses, as `rng.rs` has them.
pub(in crate::xpath::eval) const PARSE: &str = "ixml-parse";

pub(super) fn call(c: &Call<'_, '_, '_>) -> Result<Sequence> {
    let o = c.options(1, &[("fail-on-error", "xs:boolean")])?;
    let rules = match c.vals[0].first() {
        None => grammar::parse(grammar::IXML)?,
        Some(Item::Node(Node::Dom { doc, id })) => {
            grammar::from_xml(&c.ctx.view(*doc)?, *id)?
        }
        Some(_) => grammar::parse(&c.string(0).unwrap_or_default())?,
    };
    let g = XdmFunction::new(None, 1, Grammar::new(&rules)?);
    let strict = native::truth(o.boolean("fail-on-error", false));
    let bound = vec![Some(Item::Function(g).into()), Some(strict), None];
    let name = OwnedName::new(rng::INTERNAL_NS, PARSE);
    let target = Item::Function(XdmFunction::new(
        Some(name.clone()),
        3,
        Callable::Named {
            name,
            arity: 3,
            static_ctx: StaticContext::new(),
            focus: None,
            sandboxed: false,
        },
    ));
    let target = Item::Function(XdmFunction::new(
        None,
        1,
        Callable::Partial { target, bound },
    ));
    Ok(Sequence::one(Item::Function(XdmFunction::new(
        None,
        1,
        Callable::Coerced {
            target,
            params: vec![sequence_type_of("xs:string")?],
            ret: sequence_type_of("item()")?,
        },
    ))))
}

/// Calls the function that `fn:invisible-xml` returned, with the
/// grammar and `fail-on-error` first.
pub(in crate::xpath::eval) fn parse(
    vals: &[Sequence],
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    let g = vals[0]
        .first()
        .and_then(Item::as_function)
        .and_then(|f| f.downcast_ref::<Grammar>())
        .ok_or_else(|| Error::new(ErrorCode::Xpty0004, "not a grammar"))?;
    let input: Vec<char> = opt_string(&vals[2], ctx)?.chars().collect();
    let strings = ctx.docs.strings().ok_or_else(|| {
        Error::new(ErrorCode::Foix0003, "no string pool for new documents")
    })?;
    let mut doc = Document::new(strings);
    let failure = match earley::parse(g, &input)? {
        Ok(mut parse) => {
            let mut b = Builder {
                doc: &mut doc,
                open: Vec::new(),
                text: String::new(),
                attribute: None,
            };
            match b.build(g, &mut parse, &input) {
                Ok(root) => {
                    if parse.ambiguous {
                        state(&mut doc, root, "ambiguous")?;
                    }
                    return Ok(stored(doc, ctx));
                }
                Err(f) => f,
            }
        }
        Err(at) => Failure {
            code: None,
            message: match input.get(at) {
                Some(c) => format!("unexpected {c:?} at character {}", at + 1),
                None => "unexpected end of the input".into(),
            },
            at: Some(at),
        },
    };
    if vals[1].effective_boolean_value()? {
        return Err(Error::new(ErrorCode::Foix0002, failure.message));
    }
    failed(Document::new(strings), &failure, &input)
        .map(|doc| stored(doc, ctx))
}

fn stored<'g>(doc: Document<'g>, ctx: &DynamicContext<'_, 'g>) -> Sequence {
    let node = doc.document_node();
    let base = ctx.static_ctx.base_uri().map(ToString::to_string);
    let id = ctx.docs.store_created(doc, false, base.as_deref());
    Sequence::from(Node::dom(id, node))
}

fn state(doc: &mut Document<'_>, root: NodeId, state: &str) -> Result<()> {
    let name = OwnedName::new(NS, "state").with_prefix("ixml");
    doc.set_attribute(root, &name, state)?;
    Ok(())
}

/// Why there is no document for an input.
struct Failure {
    /// The error code of Invisible XML.
    code: Option<&'static str>,
    message: String,
    /// The first character that does not fit.
    at: Option<usize>,
}

fn problem(code: &'static str, message: impl Into<String>) -> Failure {
    Failure { code: Some(code), message: message.into(), at: None }
}

/// The document that reports a failure.
fn failed<'g>(
    mut doc: Document<'g>,
    failure: &Failure,
    input: &[char],
) -> Result<Document<'g>> {
    let root = doc.new_element("fail")?;
    doc.set_root(root)?;
    state(&mut doc, root, "failed")?;
    if let Some(code) = failure.code {
        let name = OwnedName::new(NS, "error-code").with_prefix("ixml");
        doc.set_attribute(root, &name, code)?;
    }
    let mut parts = vec![("message", failure.message.clone())];
    if let Some(at) = failure.at {
        let before = &input[..at];
        let line = before.iter().filter(|c| **c == '\n').count();
        let column = before.iter().rev().take_while(|c| **c != '\n').count();
        parts.push(("line", (line + 1).to_string()));
        parts.push(("column", (column + 1).to_string()));
        parts.push(("pos", (at + 1).to_string()));
    }
    for (name, value) in parts {
        let el = doc.new_element(name)?;
        doc.append_child(root, el)?;
        let text = doc.new_text(&value);
        doc.append_child(el, text)?;
    }
    Ok(doc)
}

/// Builds the document that a match describes (Invisible XML §3.5).
struct Builder<'a, 'g> {
    doc: &'a mut Document<'g>,
    open: Vec<NodeId>,
    text: String,
    /// The name of the attribute whose value `text` is.
    attribute: Option<String>,
}

enum Task<'a> {
    Symbol(&'a Symbol, usize, usize),
    /// The end of the element or attribute that is open.
    End,
}

impl Builder<'_, '_> {
    /// Works through a list of tasks, since long repetitions nest
    /// deeper than the call stack.
    fn build<'p>(
        &mut self,
        g: &'p Grammar,
        parse: &mut Parse<'p>,
        input: &[char],
    ) -> core::result::Result<NodeId, Failure> {
        let first = Symbol::Rule { id: 0, mark: None, alias: None };
        let mut tasks = vec![Task::Symbol(&first, 0, input.len())];
        let mut root = None;
        while let Some(task) = tasks.pop() {
            let (symbol, start, end) = match task {
                Task::Symbol(symbol, start, end) => (symbol, start, end),
                Task::End => {
                    match self.attribute.take() {
                        Some(name) => self.end_attribute(&name)?,
                        None => {
                            self.flush()?;
                            root = self.open.pop();
                        }
                    }
                    continue;
                }
            };
            match symbol {
                Symbol::Char { shown, .. } | Symbol::Set { shown, .. } => {
                    if *shown {
                        self.text.extend(&input[start..end]);
                    }
                }
                Symbol::Insert(text) => self.text.push_str(text),
                Symbol::Rule { id, mark, alias } => {
                    let named = &g.names[*id];
                    // All of what an attribute matches is its value.
                    let mark = match mark.unwrap_or(named.mark) {
                        _ if self.attribute.is_some() => Mark::Hidden,
                        mark => mark,
                    };
                    let name = alias.as_ref().unwrap_or(&named.name);
                    if mark == Mark::Attribute {
                        if self.open.is_empty() {
                            return Err(problem(
                                "D05",
                                format!("the attribute {name} is the root"),
                            ));
                        }
                        self.flush()?;
                        self.attribute = Some(name.clone());
                    } else if mark == Mark::Element {
                        self.start_element(name, root.is_some())?;
                    }
                    if mark != Mark::Hidden {
                        tasks.push(Task::End);
                    }
                    // The last part comes first and goes in first.
                    let parts = parse.parts(*id, start, end);
                    tasks.extend(
                        parts
                            .into_iter()
                            .map(|p| Task::Symbol(p.symbol, p.start, p.end)),
                    );
                }
            }
        }
        self.flush()?;
        root.ok_or_else(|| problem("D06", "the result has no element"))
    }

    fn start_element(
        &mut self,
        name: &str,
        second: bool,
    ) -> core::result::Result<(), Failure> {
        self.flush()?;
        if self.open.is_empty() && second {
            return Err(problem("D06", "the result has several elements"));
        }
        if !super::super::ncname(name) {
            return Err(problem("D03", format!("{name} is not an XML name")));
        }
        let el = self.doc.new_element(name).map_err(internal)?;
        match self.open.last() {
            Some(parent) => self.doc.append_child(*parent, el),
            None => self.doc.set_root(el).map(|_| ()),
        }
        .map_err(internal)?;
        self.open.push(el);
        Ok(())
    }

    fn end_attribute(
        &mut self,
        name: &str,
    ) -> core::result::Result<(), Failure> {
        let value = core::mem::take(&mut self.text);
        valid(&value)?;
        let el = self.open[self.open.len() - 1];
        if name == "xmlns" {
            return Err(problem("D07", "an attribute cannot be xmlns"));
        }
        if !super::super::ncname(name) {
            return Err(problem("D03", format!("{name} is not an XML name")));
        }
        if self.doc.attribute(el, name).is_some() {
            return Err(problem("D02", format!("two attributes {name}")));
        }
        self.doc.set_attribute(el, name, value.as_str()).map_err(internal)?;
        Ok(())
    }

    /// Adds the text read so far to the open element.
    fn flush(&mut self) -> core::result::Result<(), Failure> {
        if self.text.is_empty() {
            return Ok(());
        }
        valid(&self.text)?;
        let Some(el) = self.open.last() else {
            return Err(problem("D06", "the result has text at the root"));
        };
        let text = self.doc.new_text(&self.text);
        self.doc.append_child(*el, text).map_err(internal)?;
        self.text.clear();
        Ok(())
    }
}

fn valid(text: &str) -> core::result::Result<(), Failure> {
    match text.chars().find(|c| !is_xml_char(*c as u32)) {
        Some(c) => {
            Err(problem("D04", format!("{c:?} is not an XML character")))
        }
        None => Ok(()),
    }
}

fn internal(e: exi::Error) -> Failure {
    Failure { code: None, message: e.to_string(), at: None }
}
