//! What the targets share: input made of a flags byte and text, and
//! calls of XPath functions on it.
#![allow(dead_code)]

use std::rc::Rc;

use exege::xdm::{Atomic, DocSet, Sequence};
use exege::xpath::{DynamicContext, TextResolver, parse};
use exege::{Error, ErrorCode, Result};
use exi::OwnedName;
use exi::strings::{GlobalConfig, GlobalStrings};

/// The flags byte and the text after it. `None` when it is not UTF-8.
pub fn input(data: &[u8]) -> Option<(u8, &str)> {
    let (flags, rest) = data.split_first()?;
    Some((*flags, std::str::from_utf8(rest).ok()?))
}

pub fn pool() -> GlobalStrings {
    GlobalStrings::new(GlobalConfig::new()).unwrap()
}

/// The files `a`, `b` and so on in `http://fuzz/`.
pub struct Files(pub Vec<String>);

impl TextResolver for Files {
    fn text(&self, uri: &str, _: Option<&str>) -> Result<String> {
        uri.strip_prefix("http://fuzz/")
            .filter(|name| name.len() == 1)
            .and_then(|name| name.bytes().next()?.checked_sub(b'a'))
            .and_then(|i| self.0.get(usize::from(i)).cloned())
            .ok_or_else(|| Error::new(ErrorCode::Fout1170, "no such file"))
    }
}

pub struct Eval<'g> {
    ctx: DynamicContext<'g, 'g>,
}

impl<'g> Eval<'g> {
    pub fn new(strings: &'g GlobalStrings, files: Vec<String>) -> Self {
        let docs = DocSet::new().with_strings(strings);
        let ctx = DynamicContext::new(docs)
            .with_text_resolver(Rc::new(Files(files)));
        Eval { ctx }
    }

    pub fn bind(&mut self, name: &str, value: impl Into<Sequence>) {
        self.ctx.bind_var(OwnedName::new("", name), value.into());
    }

    pub fn text(&mut self, name: &str, value: &str) {
        self.bind(name, Atomic::string(value));
    }

    pub fn flag(&mut self, name: &str, value: bool) {
        self.bind(name, Atomic::boolean(value));
    }

    pub fn run(&self, expr: &str) -> Result<Sequence> {
        parse(expr).unwrap().evaluate(&self.ctx)
    }

    /// Fails unless `expr`, which cannot fail, is true.
    #[track_caller]
    pub fn check(&self, expr: &str) {
        let v = self.run(expr).unwrap();
        assert!(v.effective_boolean_value().unwrap(), "{expr}");
    }
}
