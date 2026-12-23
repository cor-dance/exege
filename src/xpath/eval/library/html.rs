// The parse errors of an HTML document, for the option `fail-on-error`
// of `fn:parse-html`. exi builds the document but does not report
// them. This tree keeps only the names, which the parser asks for.
use alloc::borrow::Cow;
use core::cell::RefCell;

use html5ever::interface::{ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::{Attribute, LocalName, Namespace, QualName};

use super::*;

/// The first parse error.
pub(super) fn error(text: &str) -> Option<String> {
    html5ever::parse_document(Errors::default(), <_>::default()).one(text)
}

#[derive(Default)]
struct Errors(RefCell<Option<String>>);

type Handle = Rc<QualName>;

fn unnamed() -> Handle {
    let (ns, local) = (Namespace::default(), LocalName::default());
    Rc::new(QualName::new(None, ns, local))
}

impl TreeSink for Errors {
    type Handle = Handle;
    type Output = Option<String>;
    type ElemName<'a> = &'a QualName;

    fn finish(self) -> Option<String> {
        self.0.into_inner()
    }
    fn parse_error(&self, message: Cow<'static, str>) {
        self.0.borrow_mut().get_or_insert_with(|| message.into_owned());
    }
    fn get_document(&self) -> Handle {
        unnamed()
    }
    fn elem_name<'a>(&'a self, target: &'a Handle) -> &'a QualName {
        target
    }
    fn create_element(
        &self,
        name: QualName,
        _: Vec<Attribute>,
        _: ElementFlags,
    ) -> Handle {
        Rc::new(name)
    }
    fn create_comment(&self, _: StrTendril) -> Handle {
        unnamed()
    }
    fn create_pi(&self, _: StrTendril, _: StrTendril) -> Handle {
        unnamed()
    }
    fn get_template_contents(&self, _: &Handle) -> Handle {
        unnamed()
    }
    fn same_node(&self, x: &Handle, y: &Handle) -> bool {
        Rc::ptr_eq(x, y)
    }
    fn append(&self, _: &Handle, _: NodeOrText<Handle>) {}
    fn append_based_on_parent_node(
        &self,
        _: &Handle,
        _: &Handle,
        _: NodeOrText<Handle>,
    ) {
    }
    fn append_doctype_to_document(
        &self,
        _: StrTendril,
        _: StrTendril,
        _: StrTendril,
    ) {
    }
    fn set_quirks_mode(&self, _: QuirksMode) {}
    fn append_before_sibling(&self, _: &Handle, _: NodeOrText<Handle>) {}
    fn add_attrs_if_missing(&self, _: &Handle, _: Vec<Attribute>) {}
    fn remove_from_parent(&self, _: &Handle) {}
    fn reparent_children(&self, _: &Handle, _: &Handle) {}
}
