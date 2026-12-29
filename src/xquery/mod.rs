// src/xquery/mod.rs
//
// W3C XQuery 4.0 core
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! W3C XQuery compiler and evaluator layered onto [`crate::xpath`] and
//! [`exi::dom::Document`] (feature `xquery`).
//!
//! It implements XQuery 3.1, with the XPath 4.0 expressions and
//! functions of [`crate::xpath`].
//!
//! | Part | Spec (XQuery 4.0) |
//! |---|---|
//! | Prologs, modules and imports | §5 |
//! | FLWOR with windows, grouping and ordering | §4.13 |
//! | Direct and computed constructors | §4.12 |
//! | `switch`, `typeswitch`, `try`/`catch` | §4.15 to §4.20 |
//! | String constructors, extension expressions | §4.10, §4.22 |
//!
//! Schema import and `validate` require feature `xml`; without it they
//! fail with XQST0009 and XQST0075.
//!
//! ```
//! # use exi::dom::Document;
//! # use exi::strings::{GlobalConfig, GlobalStrings};
//! use exege::xquery::{Query, QueryOptions};
//! # let strings = GlobalStrings::new(GlobalConfig::new())?;
//! let src = Document::parse_xml(
//!     &strings,
//!     br#"<books><book price="12">One</book><book price="25">Two</book></books>"#,
//! )?;
//! let q = Query::compile(
//!     r#"<expensive>{
//!          for $b in /books/book
//!          where $b/@price > 15
//!          return <title>{string($b)}</title>
//!        }</expensive>"#,
//! )?;
//! let out = q.evaluate_to_doc(&src, &QueryOptions::new())?;
//! assert_eq!(out.to_xml()?, "<expensive><title>Two</title></expensive>");
//! # Ok::<(), Box<dyn core::error::Error>>(())
//! ```

pub mod ast;
mod check;
mod construct;
pub(crate) mod eval;
mod flwor;
mod options;
pub(crate) mod parser;
pub(crate) mod program;
pub(crate) mod prolog;

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

use exi::OwnedName;
use exi::dom::Document;

use crate::Result;
use crate::xdm::{Item, Node, Sequence, XdmNodeKind};
use crate::xpath::{DynamicContext, StaticContext};

pub use options::QueryOptions;

/// Default namespace URI for `local:` functions in XQuery.
///
/// ```
/// use exege::xquery::{LOCAL_NS, Query};
/// let q = Query::compile(&format!(
///     "declare function local:f() {{ 7 }}; Q{{{LOCAL_NS}}}f()"
/// ))?;
/// # let strings = exi::strings::GlobalStrings::new(Default::default())?;
/// let v = q.evaluate(&exi::dom::Document::new(&strings))?;
/// assert_eq!(v.first().unwrap().as_atomic().unwrap().to_f64()?, 7.0);
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
pub const LOCAL_NS: &str = "http://www.w3.org/2005/xquery-local-functions";

/// The text of a library module.
///
/// ```
/// use exege::xquery::ModuleSource;
/// let m = ModuleSource {
///     location: Some("http://example.com/m.xqm".into()),
///     text: "module namespace m = 'urn:m';".into(),
/// };
/// assert!(m.text.starts_with("module"));
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleSource {
    /// Where the module came from: its static base URI. A module with
    /// the same location and text is loaded once.
    pub location: Option<Box<str>>,
    pub text: Box<str>,
}

/// Finds the modules that `import module` and
/// `fn:load-xquery-module` name.
///
/// A list of namespaces and module texts is a resolver:
///
/// ```
/// use exege::xpath::StaticContext;
/// use exege::xquery::Query;
/// let modules = vec![(
///     "urn:m".to_string(),
///     "module namespace m = 'urn:m';
///      declare function m:twice($n) { 2 * $n };".to_string(),
/// )];
/// let q = Query::compile_with(
///     "import module namespace m = 'urn:m'; m:twice(21)",
///     &StaticContext::new(),
///     Some(&modules),
/// )?;
/// # let strings = exi::strings::GlobalStrings::new(Default::default())?;
/// let doc = exi::dom::Document::new(&strings);
/// let v = q.evaluate(&doc)?;
/// assert_eq!(v.first().unwrap().as_atomic().unwrap().to_f64()?, 42.0);
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
pub trait ModuleResolver {
    /// Returns the modules whose target namespace is `uri`, or none
    /// if it knows of none. `hints` are the `at` locations, resolved
    /// against the importing module's base URI.
    ///
    /// ```
    /// use exege::xpath::StaticContext;
    /// use exege::xquery::{ModuleResolver, ModuleSource, Query};
    ///
    /// struct ByHint;
    /// impl ModuleResolver for ByHint {
    ///     fn modules(
    ///         &self,
    ///         uri: &str,
    ///         hints: &[String],
    ///     ) -> exege::Result<Vec<ModuleSource>> {
    ///         assert_eq!(uri, "urn:m");
    ///         Ok(hints
    ///             .iter()
    ///             .map(|at| ModuleSource {
    ///                 location: Some(at.as_str().into()),
    ///                 text: "module namespace m = 'urn:m';
    ///                        declare variable $m:v := 1;".into(),
    ///             })
    ///             .collect())
    ///     }
    /// }
    /// let compile = |at: &str| {
    ///     Query::compile_with(
    ///         &format!("import module namespace m = 'urn:m' {at}; $m:v"),
    ///         &StaticContext::new(),
    ///         Some(&ByHint),
    ///     )
    /// };
    /// assert!(compile("at 'http://example.com/m.xqm'").is_ok());
    /// // Without a hint this resolver finds nothing.
    /// assert!(compile("").is_err());
    /// ```
    fn modules(
        &self,
        uri: &str,
        hints: &[String],
    ) -> Result<Vec<ModuleSource>>;

    /// Returns XSD schema documents as `(location, bytes)` pairs for
    /// `import schema` and nested `xs:include`/`xs:import`. `hints` are
    /// the `at` locations resolved against the importing module's base
    /// URI.
    ///
    /// ```
    /// use exege::xquery::{ModuleResolver, ModuleSource};
    /// struct NoneResolver;
    /// impl ModuleResolver for NoneResolver {
    ///     fn modules(
    ///         &self,
    ///         _: &str,
    ///         _: &[String],
    ///     ) -> exege::Result<Vec<ModuleSource>> {
    ///         Ok(Vec::new())
    ///     }
    /// }
    /// assert!(NoneResolver.schemas("urn:s", &[]).unwrap().is_empty());
    /// ```
    fn schemas(
        &self,
        _uri: &str,
        _hints: &[String],
    ) -> Result<Vec<(String, Vec<u8>)>> {
        Ok(Vec::new())
    }
}

impl ModuleResolver for Vec<(String, String)> {
    fn modules(&self, uri: &str, _: &[String]) -> Result<Vec<ModuleSource>> {
        let found = self.iter().filter(|(u, _)| u == uri);
        Ok(found
            .map(|(_, text)| ModuleSource {
                location: None,
                text: text.as_str().into(),
            })
            .collect())
    }
}

/// A compiled XQuery main module and the modules it imports.
///
/// ```
/// use exege::xquery::Query;
/// let q = Query::compile("declare function local:sq($x) { $x * $x }; local:sq(7)")?;
/// assert_eq!(q.function_count(), 1);
/// # Ok::<(), exege::Error>(())
/// ```
#[derive(Clone, Debug)]
pub struct Query {
    program: Rc<program::Program>,
}

impl Query {
    /// Compiles an XQuery source string that imports no modules.
    ///
    /// ```
    /// use exege::xquery::Query;
    /// use exege::ErrorCode;
    /// assert!(Query::compile("1 + 2").is_ok());
    /// assert_eq!(Query::compile("").unwrap_err().code(), ErrorCode::Xpst0003);
    /// // Undeclared names are found before the query runs.
    /// assert_eq!(Query::compile("$x").unwrap_err().code(), ErrorCode::Xpst0008);
    /// ```
    pub fn compile(source: &str) -> Result<Self> {
        Self::compile_with(source, &StaticContext::new(), None)
    }

    /// Compiles `source` in the initial static context `statics`,
    /// finding imported modules with `resolver`.
    ///
    /// [`StaticContext::set_xpath31_compatibility`] selects XQuery 3.1
    /// rules where they differ from the 4.0 draft.
    ///
    /// ```
    /// use exege::xpath::StaticContext;
    /// use exege::xquery::Query;
    /// use exege::ErrorCode;
    /// let mut sc = StaticContext::new();
    /// sc.bind_namespace("m", "urn:m");
    /// let e = Query::compile_with("m:f()", &sc, None).unwrap_err();
    /// assert_eq!(e.code(), ErrorCode::Xpst0017);
    /// let e = Query::compile_with("import module 'urn:m'; 1", &sc, None);
    /// assert_eq!(e.unwrap_err().code(), ErrorCode::Xqst0059);
    /// ```
    pub fn compile_with(
        source: &str,
        statics: &StaticContext,
        resolver: Option<&dyn ModuleResolver>,
    ) -> Result<Self> {
        let program = program::compile(source, statics, resolver)?;
        Ok(Query { program: Rc::new(program) })
    }

    /// Returns the number of functions the query's own prolog
    /// declares.
    ///
    /// ```
    /// use exege::xquery::Query;
    /// assert_eq!(Query::compile("1")?.function_count(), 0);
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn function_count(&self) -> usize {
        self.program.own_functions
    }

    /// Returns the number of variables the query's own prolog
    /// declares.
    ///
    /// ```
    /// use exege::xquery::Query;
    /// assert_eq!(Query::compile("declare variable $x := 1; $x")?.var_count(), 1);
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn var_count(&self) -> usize {
        self.program.own_variables
    }

    /// Evaluates the query in `ctx`. Its context item is the query's,
    /// its variables supply the external ones, and the nodes the query
    /// makes are added to its [`DocSet`](crate::xdm::DocSet).
    ///
    /// ```
    /// # use exi::strings::GlobalStrings;
    /// use exege::xdm::{Atomic, DocSet, Sequence};
    /// use exege::xpath::DynamicContext;
    /// use exege::xquery::Query;
    /// # let strings = GlobalStrings::new(Default::default())?;
    /// let mut ctx = DynamicContext::new(DocSet::new().with_strings(&strings));
    /// ctx.bind_var(exi::OwnedName::new("", "n"), Sequence::from(Atomic::integer(3)));
    /// let q = Query::compile("declare variable $n external; <n>{$n}</n> + 1")?;
    /// let v = q.evaluate_in(&ctx)?;
    /// assert_eq!(v, Sequence::from(Atomic::double(4.0)));
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn evaluate_in(
        &self,
        ctx: &DynamicContext<'_, '_>,
    ) -> Result<Sequence> {
        let external = self.program.external(ctx);
        program::Instance::new(self.program.clone(), external).run(ctx)
    }

    /// Serializes a result of this query, with the parameters its
    /// `declare option output:` declarations set. Markup starts with an
    /// XML declaration unless `output:omit-xml-declaration` is `yes`.
    ///
    /// ```
    /// use exege::xdm::DocSet;
    /// use exege::xpath::DynamicContext;
    /// use exege::xquery::Query;
    /// let q = Query::compile(
    ///     "declare namespace output =
    ///          'http://www.w3.org/2010/xslt-xquery-serialization';
    ///      declare option output:method 'json';
    ///      map { 'a': 1 }",
    /// )?;
    /// let ctx = DynamicContext::new(DocSet::new());
    /// assert_eq!(q.serialize(&q.evaluate_in(&ctx)?, &ctx)?, r#"{"a":1}"#);
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn serialize(
        &self,
        value: &Sequence,
        ctx: &DynamicContext<'_, '_>,
    ) -> Result<String> {
        self.program.output.serialize(value, ctx)
    }

    /// Evaluates the query against `doc` with default [`QueryOptions`].
    ///
    /// Nodes the query makes are not part of `doc`. Use
    /// [`Self::evaluate_to_doc`] or [`Self::evaluate_in`] for those.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xquery::Query;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let doc = Document::parse_xml(&strings, br#"<n>21</n>"#)?;
    /// let q = Query::compile("/n * 2")?;
    /// let seq = q.evaluate(&doc)?;
    /// assert_eq!(seq.first().unwrap().as_atomic().unwrap().to_f64()?, 42.0);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn evaluate(&self, doc: &Document<'_>) -> Result<Sequence> {
        self.evaluate_with(doc, &QueryOptions::default())
    }

    /// Evaluates the query against `doc` with explicit
    /// [`QueryOptions`].
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::{Atomic, Sequence};
    /// use exege::xquery::{Query, QueryOptions};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let doc = Document::new(&strings);
    /// let q = Query::compile("declare variable $k external; $k + 1")?;
    /// let opts = QueryOptions::new()
    ///     .with_var(exi::OwnedName::new("", "k"), Sequence::from(Atomic::integer(9)));
    /// let seq = q.evaluate_with(&doc, &opts)?;
    /// assert_eq!(seq.first().unwrap().as_atomic().unwrap().to_f64()?, 10.0);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn evaluate_with(
        &self,
        doc: &Document<'_>,
        opts: &QueryOptions,
    ) -> Result<Sequence> {
        self.evaluate_in(&opts.context(doc))
    }

    /// Evaluates the query and returns the result's first node, if it
    /// is an element or document, as a new [`exi::dom::Document`]
    /// sharing `doc`'s string pool.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xquery::{Query, QueryOptions};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let src = Document::parse_xml(&strings, br#"<a><x>1</x><x>2</x></a>"#)?;
    /// let q = Query::compile("<out>{for $x in /a/x return <i v='{$x}'/>}</out>")?;
    /// let out = q.evaluate_to_doc(&src, &QueryOptions::new())?;
    /// assert_eq!(out.to_xml()?, r#"<out><i v="1"/><i v="2"/></out>"#);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn evaluate_to_doc<'g>(
        &self,
        doc: &Document<'g>,
        opts: &QueryOptions,
    ) -> Result<Document<'g>> {
        let ctx = opts.context(doc);
        let seq = self.evaluate_in(&ctx)?;
        let mut out = Document::new(doc.strings());
        let Some(Item::Node(Node::Dom { doc, id })) = seq.first() else {
            return Ok(out);
        };
        let view = ctx.view(*doc)?;
        let nodes = match view.kind(*id) {
            Some(XdmNodeKind::Document) => view.children(*id),
            _ => Vec::from([*id]),
        };
        for node in nodes {
            let copy = out.import(view.document(), node, true)?;
            match view.kind(node) {
                Some(XdmNodeKind::Element) if out.root().is_none() => {
                    out.set_root(copy)?;
                }
                Some(
                    XdmNodeKind::Comment | XdmNodeKind::ProcessingInstruction,
                ) => out.append_child(out.document_node(), copy)?,
                // A document has one element and no text.
                _ => {}
            }
        }
        Ok(out)
    }
}

impl program::Program {
    /// The values `ctx` has for the external variables.
    fn external(
        &self,
        ctx: &DynamicContext<'_, '_>,
    ) -> Vec<(OwnedName, Sequence)> {
        self.external_names()
            .filter_map(|n| Some((n.clone(), ctx.var(n)?)))
            .collect()
    }
}
