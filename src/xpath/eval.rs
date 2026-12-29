// src/xpath/eval.rs
//
// XPath 4.0 evaluator over xdm::DocSet / xdm::TreeView
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Evaluator for the W3C XPath 4.0 draft over [`DocSet`] and
//! [`TreeView`].
//!
//! # Key behaviors
//!
//! - **Namespace matching**: [`NameTest::Name`] resolves to a
//!   [`exi::GlobalName`] via [`TreeView::lookup_name`] and matches
//!   elements and attributes as integers.
//! - **Reverse-axis predicates**: Predicates on reverse axes (`parent`,
//!   `ancestor`, `ancestor-or-self`, `preceding-sibling`, `preceding`)
//!   number `position()` outward from the context node (XPath 4.0
//!   §3.3.2.1).
//! - **Atomization**: Defaults to [`AtomizationMode::Untyped`] so XML
//!   and schema-informed EXI documents evaluate identically; callers
//!   can opt into [`AtomizationMode::Typed`].
//! - **Core F&O 4.0 library**: Built-in functions under `http://www.w3.org/2005/xpath-functions`
//!   and `xs:` constructors under `http://www.w3.org/2001/XMLSchema`.

mod analyze;
pub(crate) mod build;
mod cast;
use crate::xdm::lexical::{is_xml_char, normalize_space};
pub(crate) use crate::xdm::lexical::{ncname, split_qname};
mod collation;
mod compile;
#[cfg(feature = "xslt")]
pub(crate) use collation::Collation;
pub use compile::CompiledXPath;
mod coerce;
mod collections;
mod compat;
mod functions;
mod ietf;
mod jnode;
mod jsonfn;
pub(crate) mod library;
#[cfg(feature = "std")]
mod mathfn;
mod nodefn;
pub(crate) mod numeric;
pub(crate) mod picture;
mod ranges;
mod rng;
mod scope;
pub(crate) mod serialize;
mod signatures;
pub(crate) mod static_type;
#[cfg(feature = "xquery")]
pub(crate) use signatures::subtype as subtype_seq;
mod timezone;
#[cfg(feature = "xslt")]
pub(crate) mod transform;
mod unbounded;
mod uri;
#[cfg(feature = "xquery")]
pub(crate) use library::is_record;
#[cfg(feature = "xslt")]
pub(crate) use serialize::{parameter_document, serialize_output};
#[cfg(feature = "xslt")]
pub(crate) use uri::base_uri;
#[cfg(all(feature = "xslt", feature = "xml"))]
pub(crate) use uri::doc as read_doc;
#[cfg(any(feature = "xslt", feature = "xquery"))]
pub(crate) use uri::resolve_ref;

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;

use exi::dom::{Document, NodeId};
use exi::{DateTimeKind, OwnedName};

use crate::xdm::atomic::{
    add_months, datetime_from_utc_nanos, datetime_to_utc_nanos,
};
use crate::xdm::{
    Atomic, AtomicType, AtomizationMode, DecimalValue, DocId, DocSet,
    Duration, DurationKind, Integer, Item, JNode, Node, Sequence, TreeView,
    XdmArray, XdmFunction, XdmMap, XdmNodeKind, parse_date_time,
};
use crate::xpath::ast::{
    Axis, BinaryOp, Expr, ForEachKind, ItemType, JKey, LookupKey, NameTest,
    NodeTest, Occurrence, QNameRef, SequenceType, SingleType, Step, UnaryOp,
};
use crate::xpath::decimal_format::DecimalFormat;
use crate::xpath::parser::{MAX_NESTING, parse, parse_nested};
use crate::{Error, ErrorCode, Result};

const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
const XS_NS: &str = "http://www.w3.org/2001/XMLSchema";
pub(crate) const FN_NS: &str = "http://www.w3.org/2005/xpath-functions";
const MAP_NS: &str = "http://www.w3.org/2005/xpath-functions/map";
const ARRAY_NS: &str = "http://www.w3.org/2005/xpath-functions/array";

/// Hook for host languages (such as XSLT) to supply extra functions
/// like `xsl:function` definitions and `fn:key()`.
///
/// ```
/// use exege::xdm::{Atomic, DocSet, Sequence};
/// use exege::xpath::{parse, DynamicContext, HostFunctions};
/// use exege::Result;
/// use exi::OwnedName;
///
/// struct DoubleFn;
/// impl HostFunctions<'_> for DoubleFn {
///     fn call(
///         &self,
///         name: &OwnedName,
///         args: &[Sequence],
///         _ctx: &DynamicContext<'_, '_>,
///     ) -> Option<Result<Sequence>> {
///         if name.as_name().is("urn:ex", "double") && args.len() == 1 {
///             let n = args[0].first()?.as_atomic()?.to_f64().ok()?;
///             return Some(Ok(Sequence::from(Atomic::double(n * 2.0))));
///         }
///         None
///     }
/// }
///
/// let mut ctx = DynamicContext::new(DocSet::new());
/// ctx.bind_namespace("ex", "urn:ex");
/// let seq = parse("ex:double(21)")?.evaluate_with_host(&ctx, &DoubleFn)?;
/// assert_eq!(seq.first().unwrap().as_atomic().unwrap().to_f64()?, 42.0);
/// # Ok::<(), exege::Error>(())
/// ```
pub trait HostFunctions<'g> {
    /// Attempts to evaluate `name(args)` in `ctx`. Return `None` to
    /// fall through to [`ErrorCode::Xpst0017`].
    ///
    /// ```
    /// use exege::xdm::{Atomic, DocSet, Sequence};
    /// use exege::xpath::{DynamicContext, HostFunctions, parse};
    /// use exege::{ErrorCode, Result};
    /// use exi::OwnedName;
    ///
    /// struct Arity;
    /// impl HostFunctions<'_> for Arity {
    ///     fn call(
    ///         &self,
    ///         name: &OwnedName,
    ///         args: &[Sequence],
    ///         _: &DynamicContext<'_, '_>,
    ///     ) -> Option<Result<Sequence>> {
    ///         let n = Atomic::integer(args.len() as i64);
    ///         name.as_name().is("urn:h", "arity").then(|| Ok(n.into()))
    ///     }
    /// }
    /// let ctx = DynamicContext::new(DocSet::new());
    /// let run = |xpath| parse(xpath)?.evaluate_with_host(&ctx, &Arity);
    /// let n = run("Q{urn:h}arity((), 'a')")?;
    /// assert_eq!(n.first().unwrap().as_atomic(), Some(&Atomic::integer(2)));
    /// let e = run("Q{urn:h}other()").unwrap_err();
    /// assert_eq!(e.code(), ErrorCode::Xpst0017);
    /// # Ok::<(), exege::Error>(())
    /// ```
    fn call(
        &self,
        name: &OwnedName,
        args: &[Sequence],
        ctx: &DynamicContext<'_, 'g>,
    ) -> Option<Result<Sequence>>;

    /// The value of a variable that `ctx` does not bind, such as a
    /// global that is evaluated on first use. The default has none.
    ///
    /// ```
    /// use exege::Result;
    /// use exege::xdm::{Atomic, DocSet, Sequence};
    /// use exege::xpath::{DynamicContext, HostFunctions, parse};
    /// use exi::OwnedName;
    ///
    /// struct Globals;
    /// impl HostFunctions<'_> for Globals {
    ///     fn call(
    ///         &self,
    ///         _: &OwnedName,
    ///         _: &[Sequence],
    ///         _: &DynamicContext<'_, '_>,
    ///     ) -> Option<Result<Sequence>> {
    ///         None
    ///     }
    ///     fn variable(
    ///         &self,
    ///         name: &OwnedName,
    ///         _: &DynamicContext<'_, '_>,
    ///     ) -> Option<Result<Sequence>> {
    ///         let six = Atomic::integer(6);
    ///         name.as_name().is("", "six").then(|| Ok(six.into()))
    ///     }
    /// }
    /// let ctx = DynamicContext::new(DocSet::new());
    /// let v = parse("$six * 7")?.evaluate_with_host(&ctx, &Globals)?;
    /// assert_eq!(v.first().unwrap().as_atomic(), Some(&Atomic::integer(42)));
    /// # Ok::<(), exege::Error>(())
    /// ```
    fn variable(
        &self,
        _name: &OwnedName,
        _ctx: &DynamicContext<'_, 'g>,
    ) -> Option<Result<Sequence>> {
        None
    }

    /// The function item for a function of the host's own. Without one
    /// (the default), a reference is resolved by [`Self::call`] when
    /// it is invoked.
    ///
    /// ```
    /// use exege::Result;
    /// use exege::xdm::{Atomic, DocSet, Item, Sequence};
    /// use exege::xpath::{DynamicContext, HostFunctions, parse};
    /// use exi::OwnedName;
    ///
    /// struct Inc(Item);
    /// impl HostFunctions<'_> for Inc {
    ///     fn call(
    ///         &self,
    ///         _: &OwnedName,
    ///         _: &[Sequence],
    ///         _: &DynamicContext<'_, '_>,
    ///     ) -> Option<Result<Sequence>> {
    ///         None
    ///     }
    ///     fn function(&self, name: &OwnedName, arity: usize) -> Option<Item> {
    ///         (name.as_name().is("urn:h", "inc") && arity == 1)
    ///             .then(|| self.0.clone())
    ///     }
    /// }
    /// let ctx = DynamicContext::new(DocSet::new());
    /// let inc = parse("function($n) { $n + 1 }")?.evaluate(&ctx)?;
    /// let host = Inc(inc.first().unwrap().clone());
    /// let v = parse("for-each((1, 2), Q{urn:h}inc#1)[2]")?
    ///     .evaluate_with_host(&ctx, &host)?;
    /// assert_eq!(v.first().unwrap().as_atomic(), Some(&Atomic::integer(3)));
    /// # Ok::<(), exege::Error>(())
    /// ```
    fn function(&self, _name: &OwnedName, _arity: usize) -> Option<Item> {
        None
    }

    #[doc(hidden)]
    fn function_in(
        &self,
        name: &OwnedName,
        arity: usize,
        _ctx: &DynamicContext<'_, 'g>,
    ) -> Option<Item> {
        self.function(name, arity)
    }

    #[doc(hidden)]
    fn parameter_info(
        &self,
        _name: &OwnedName,
        _arg_count: usize,
        _sc: &StaticContext,
    ) -> Option<Vec<(OwnedName, bool)>> {
        None
    }

    #[doc(hidden)]
    fn call_with_defaults(
        &self,
        _name: &OwnedName,
        _args: &[Option<Sequence>],
        _ctx: &DynamicContext<'_, 'g>,
    ) -> Option<Result<Sequence>> {
        None
    }

    /// Parameter names in declaration order for keyword arguments.
    ///
    /// ```
    /// use exege::xdm::Sequence;
    /// use exege::xpath::{DynamicContext, HostFunctions, StaticContext};
    /// use exi::OwnedName;
    /// struct Host;
    /// impl HostFunctions<'_> for Host {
    ///     fn call(&self, _: &OwnedName, _: &[Sequence],
    ///         _: &DynamicContext<'_, '_>) -> Option<exege::Result<Sequence>> {
    ///         None
    ///     }
    /// }
    /// let name = OwnedName::new("urn:h", "test");
    /// assert!(Host.parameter_names(&name, 1, &StaticContext::new()).is_none());
    /// ```
    fn parameter_names(
        &self,
        _name: &OwnedName,
        _arity: usize,
        _sc: &StaticContext,
    ) -> Option<Vec<OwnedName>> {
        None
    }
}

/// Supplies text resources for `fn:unparsed-text` and `fn:json-doc`.
///
/// The core resolves references against the static base URI when
/// present. Without one, the host receives the original reference.
///
/// ```
/// use exege::xdm::{DocSet, Sequence};
/// use exege::xpath::{parse, DynamicContext, TextResolver};
/// use exege::{Error, ErrorCode, Result};
/// use std::rc::Rc;
///
/// struct One;
/// impl TextResolver for One {
///     fn text(&self, uri: &str, _encoding: Option<&str>) -> Result<String> {
///         match uri {
///             "data.json" => Ok("[1, 2]".into()),
///             _ => Err(Error::new(ErrorCode::Fout1170, "not found")),
///         }
///     }
/// }
///
/// let ctx = DynamicContext::new(DocSet::new()).with_text_resolver(Rc::new(One));
/// let seq = parse("json-doc('data.json')?2")?.evaluate(&ctx)?;
/// assert_eq!(seq.first().unwrap().as_atomic().unwrap().to_xpath_string(), "2");
/// # Ok::<(), exege::Error>(())
/// ```
pub trait TextResolver {
    /// Returns the text at `uri`, decoded from `encoding` if given.
    /// Fail with [`ErrorCode::Fout1170`] when there is none, and with
    /// [`ErrorCode::Fout1190`] when it cannot be decoded.
    ///
    /// ```
    /// use exege::xdm::DocSet;
    /// use exege::xpath::{DynamicContext, TextResolver, parse};
    /// use exege::{Error, ErrorCode, Result};
    /// use std::rc::Rc;
    ///
    /// struct Latin1;
    /// impl TextResolver for Latin1 {
    ///     fn text(&self, uri: &str, encoding: Option<&str>) -> Result<String> {
    ///         match (uri, encoding) {
    ///             ("a.txt", Some("iso-8859-1")) => {
    ///                 Ok(b"caf\xE9".iter().map(|&b| b as char).collect())
    ///             }
    ///             ("a.txt", _) => Err(Error::new(ErrorCode::Fout1190, "encoding")),
    ///             _ => Err(Error::new(ErrorCode::Fout1170, "not found")),
    ///         }
    ///     }
    /// }
    /// let ctx = DynamicContext::new(DocSet::new())
    ///     .with_text_resolver(Rc::new(Latin1));
    /// let run = |xpath| parse(xpath)?.evaluate(&ctx);
    /// let text = run("unparsed-text('a.txt', 'iso-8859-1')")?;
    /// let text = text.first().unwrap().as_atomic().unwrap();
    /// assert_eq!(text.to_xpath_string(), "café");
    /// let e = run("unparsed-text('b.txt')").unwrap_err();
    /// assert_eq!(e.code(), ErrorCode::Fout1170);
    /// # Ok::<(), exege::Error>(())
    /// ```
    fn text(&self, uri: &str, encoding: Option<&str>) -> Result<String>;

    /// Returns the bytes at `uri`, for `fn:unparsed-binary` and for
    /// text that may have bytes its encoding does not allow. A
    /// resolver without this has only text.
    ///
    /// ```
    /// use exege::xpath::TextResolver;
    /// use exege::{ErrorCode, Result};
    ///
    /// struct Empty;
    /// impl TextResolver for Empty {
    ///     fn text(&self, _: &str, _: Option<&str>) -> Result<String> {
    ///         Ok(String::new())
    ///     }
    /// }
    /// let missing = Empty.bytes("a.bin").unwrap_err();
    /// assert_eq!(missing.code(), ErrorCode::Fout1170);
    /// ```
    fn bytes(&self, uri: &str) -> Result<Vec<u8>> {
        Err(Error::new(
            ErrorCode::Fout1170,
            format!("no bytes are available for {uri}"),
        ))
    }

    /// The URIs of the documents in a collection, or in the default
    /// collection without a URI. `None` means there is no such
    /// collection.
    ///
    /// ```
    /// use exege::xdm::DocSet;
    /// use exege::xpath::{DynamicContext, TextResolver, parse};
    /// use exege::{Error, ErrorCode, Result};
    /// use std::rc::Rc;
    ///
    /// struct Shelf;
    /// impl TextResolver for Shelf {
    ///     fn text(&self, _: &str, _: Option<&str>) -> Result<String> {
    ///         Err(Error::new(ErrorCode::Fout1170, "not found"))
    ///     }
    ///     fn collection(&self, uri: Option<&str>) -> Option<Vec<String>> {
    ///         uri.is_none().then(|| vec!["a.xml".into(), "b.xml".into()])
    ///     }
    /// }
    /// let ctx = DynamicContext::new(DocSet::new())
    ///     .with_text_resolver(Rc::new(Shelf));
    /// let uris = parse("uri-collection()")?.evaluate(&ctx)?;
    /// assert_eq!(uris.len(), 2);
    /// assert!(parse("uri-collection('urn:x')")?.evaluate(&ctx).is_err());
    /// # Ok::<(), exege::Error>(())
    /// ```
    fn collection(&self, _uri: Option<&str>) -> Option<Vec<String>> {
        None
    }
}

/// An item type with a name: `xsl:item-type`, `xsl:record-type`,
/// `declare type`, or `declare record`.
#[derive(Clone, Debug)]
#[cfg_attr(not(any(feature = "xslt", feature = "xquery")), allow(dead_code))]
pub(crate) struct NamedType {
    pub name: OwnedName,
    pub ty: ItemType,
    /// The initial values of a record's fields, and whether they are
    /// fixed.
    pub fields: Vec<(Box<str>, Expr, bool)>,
    /// What an instance must satisfy.
    pub checks: Vec<Expr>,
    /// The static context of the declaration.
    pub scope: Option<alloc::sync::Arc<StaticContext>>,
    /// Whether this is a nominal labeled record type (`declare
    /// record`).
    pub labeled: bool,
    /// Unique nominal identity (`0` for structural/built-in types).
    pub id: u64,
    /// Supertype names declared with `extends`.
    pub parents: Vec<OwnedName>,
}

/// Functions in no namespace, with their arities.
#[cfg(any(feature = "xslt", feature = "xquery"))]
pub(crate) type BareFunctions =
    Vec<(Box<str>, core::ops::RangeInclusive<usize>)>;

/// Static context for namespace resolution during XPath evaluation.
///
/// Pre-binds `xml`, `xs`, and `fn`.
///
/// ```
/// use exege::xpath::{QNameRef, StaticContext};
/// let mut sc = StaticContext::new();
/// sc.bind_namespace("ex", "urn:example");
/// let q = QNameRef::Prefixed { prefix: Some("ex".into()), local: "item".into() };
/// let resolved = sc.resolve_element_name(&q)?;
/// assert!(resolved.as_name().is("urn:example", "item"));
/// # Ok::<(), exege::Error>(())
/// ```
#[derive(Clone)]
pub struct StaticContext {
    xpath31: bool,
    xml11: bool,
    static_typing: bool,
    max_nesting: usize,
    /// Shared, like the formats below.
    namespaces: alloc::sync::Arc<Vec<(Box<str>, Box<str>)>>,
    default_element_ns: alloc::sync::Arc<str>,
    default_collation: Option<alloc::sync::Arc<str>>,
    /// XPath 1.0 compatibility mode.
    compat: bool,
    /// Variables a query may use without declaring them.
    #[cfg(feature = "xquery")]
    pub(crate) variables: alloc::sync::Arc<Vec<OwnedName>>,
    /// Shared, because the evaluator clones static contexts often.
    decimal_formats: alloc::sync::Arc<Vec<(Option<OwnedName>, DecimalFormat)>>,
    base_uri: Option<alloc::sync::Arc<str>>,
    item_types: alloc::sync::Arc<Vec<NamedType>>,
    /// Imported XSD schema grammars for schema-aware checks and casts.
    schema: Option<alloc::sync::Arc<exi::grammar::GrammarSet>>,
    /// The stylesheet or query functions in no namespace, and their
    /// arities.
    #[cfg(any(feature = "xslt", feature = "xquery"))]
    bare_functions: alloc::sync::Arc<BareFunctions>,
    /// The XSLT package this belongs to.
    #[cfg(feature = "xslt")]
    pub(crate) package: usize,
    /// What `xsl:original` means: a name and its package.
    #[cfg(feature = "xslt")]
    pub(crate) original: Option<alloc::sync::Arc<(OwnedName, usize)>>,
}

impl core::fmt::Debug for StaticContext {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("StaticContext")
            .field("xpath31", &self.xpath31)
            .field("xml11", &self.xml11)
            .field("static_typing", &self.static_typing)
            .field("namespaces", &self.namespaces)
            .field("default_element_ns", &self.default_element_ns)
            .field("default_collation", &self.default_collation)
            .field("compat", &self.compat)
            .field("base_uri", &self.base_uri)
            .field("has_schema", &self.schema.is_some())
            .finish()
    }
}

impl Default for StaticContext {
    fn default() -> Self {
        StaticContext::new()
    }
}

impl StaticContext {
    /// Creates a static context with `xml`, `xs`, and `fn` bound.
    ///
    /// ```
    /// use exege::xpath::StaticContext;
    /// let sc = StaticContext::new();
    /// assert_eq!(sc.namespace_uri("fn"), Some("http://www.w3.org/2005/xpath-functions"));
    /// ```
    pub fn new() -> Self {
        use alloc::sync::Arc;
        StaticContext {
            namespaces: Arc::new(vec![
                ("xml".into(), XML_NS.into()),
                ("xs".into(), XS_NS.into()),
                ("err".into(), "http://www.w3.org/2005/xqt-errors".into()),
                ("fn".into(), FN_NS.into()),
                ("map".into(), MAP_NS.into()),
                ("array".into(), ARRAY_NS.into()),
                #[cfg(feature = "std")]
                ("math".into(), mathfn::MATH_NS.into()),
            ]),
            default_collation: None,
            compat: false,
            #[cfg(feature = "xquery")]
            variables: Arc::default(),
            default_element_ns: "".into(),
            decimal_formats: Arc::new(vec![(None, DecimalFormat::new())]),
            xpath31: false,
            xml11: false,
            static_typing: false,
            max_nesting: MAX_NESTING,
            base_uri: None,
            item_types: Arc::default(),
            schema: None,
            #[cfg(any(feature = "xslt", feature = "xquery"))]
            bare_functions: Arc::default(),
            #[cfg(feature = "xslt")]
            package: 0,
            #[cfg(feature = "xslt")]
            original: None,
        }
    }

    /// Declares the item types that types can use by name. Each must
    /// come from [`StaticContext::expand_type`].
    #[cfg(any(feature = "xslt", feature = "xquery"))]
    pub(crate) fn set_item_types(
        &mut self,
        types: alloc::sync::Arc<Vec<NamedType>>,
    ) {
        self.item_types = types;
    }

    #[cfg(feature = "xquery")]
    pub(crate) fn copy_host_tables(&mut self, other: &StaticContext) {
        if self.item_types.is_empty() && !other.item_types.is_empty() {
            self.item_types = other.item_types.clone();
        }
        if self.bare_functions.is_empty() && !other.bare_functions.is_empty() {
            self.bare_functions = other.bare_functions.clone();
        }
    }

    /// Attaches an [`exi::grammar::GrammarSet`] for schema-aware type
    /// checking, node tests, and simple-type casts.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use exege::xpath::StaticContext;
    /// use exi::grammar::GrammarSet;
    /// fn assert_send_sync<T: Send + Sync>() {}
    /// assert_send_sync::<StaticContext>();
    /// let sc = StaticContext::new()
    ///     .with_schema(Arc::new(GrammarSet::schemaless()));
    /// assert!(sc.schema().is_some());
    /// ```
    pub fn with_schema(
        mut self,
        schema: alloc::sync::Arc<exi::grammar::GrammarSet>,
    ) -> Self {
        self.schema = Some(schema);
        self
    }

    /// Returns the attached schema [`exi::grammar::GrammarSet`], if
    /// any.
    ///
    /// ```
    /// use exege::xpath::StaticContext;
    /// assert!(StaticContext::new().schema().is_none());
    /// ```
    pub fn schema(
        &self,
    ) -> Option<&alloc::sync::Arc<exi::grammar::GrammarSet>> {
        self.schema.as_ref()
    }

    /// Declares the functions that calls without a prefix prefer
    /// (XSLT 4.0 §10.3.1).
    #[cfg(any(feature = "xslt", feature = "xquery"))]
    pub(crate) fn set_bare_functions(
        &mut self,
        names: alloc::sync::Arc<BareFunctions>,
    ) {
        self.bare_functions = names;
    }

    /// Removes every namespace binding.
    #[cfg(feature = "xslt")]
    pub(crate) fn clear_namespaces(&mut self) {
        self.namespaces = alloc::sync::Arc::default();
    }

    /// The function a call of `q` with `arity` arguments names.
    pub(crate) fn resolve_call(
        &self,
        q: &QNameRef,
        arity: usize,
    ) -> Result<OwnedName> {
        #[cfg(any(feature = "xslt", feature = "xquery"))]
        if let QNameRef::Prefixed { prefix: None, local } = q {
            let own = self
                .bare_functions
                .iter()
                .any(|(n, arities)| n == local && arities.contains(&arity));
            if own {
                return Ok(OwnedName::new("", local));
            }
        }
        let _ = arity;
        self.resolve_function_name(q)
    }

    /// The declaration of the item type `name`.
    #[cfg(any(feature = "xslt", feature = "xquery"))]
    pub(crate) fn named_type(&self, name: &OwnedName) -> Option<&NamedType> {
        self.item_types.iter().find(|t| t.name.as_name() == name.as_name())
    }

    /// Replaces the names of declared item types in `ty` with what
    /// they stand for, so that `ty` can be declared in turn. Record
    /// fields keep the names, since a record type may contain itself.
    pub(crate) fn expand_type(&self, ty: &ItemType) -> Result<ItemType> {
        Ok(match ty {
            ItemType::Atomic(q) => match self.type_named(q) {
                Some(named) if !named.labeled => named.ty.clone(),
                _ => {
                    // A name keeps its meaning wherever it is used.
                    let name = self.resolve_element_name(q)?;
                    let q = name.as_name();
                    ItemType::Atomic(QNameRef::Braced {
                        uri: q.uri().into(),
                        local: q.local_name().into(),
                    })
                }
            },
            ItemType::Map { key, value } => ItemType::Map {
                key: Box::new(self.expand_type(key)?),
                value: Box::new(self.expand_sequence_type(value)?),
            },
            ItemType::Array(member) => {
                ItemType::Array(Box::new(self.expand_sequence_type(member)?))
            }
            ItemType::Choice(types) => ItemType::Choice(
                types
                    .iter()
                    .map(|t| self.expand_type(t))
                    .collect::<Result<_>>()?,
            ),
            ItemType::Record { fields, extensible } => ItemType::Record {
                fields: fields
                    .iter()
                    .map(|f| {
                        let mut f = f.clone();
                        let mut names = self.clone();
                        names.item_types = alloc::sync::Arc::default();
                        f.ty = names.expand_sequence_type(&f.ty)?;
                        Ok(f)
                    })
                    .collect::<Result<_>>()?,
                extensible: *extensible,
            },
            ItemType::Function { params, ret } => ItemType::Function {
                params: params
                    .iter()
                    .map(|t| self.expand_sequence_type(t))
                    .collect::<Result<_>>()?,
                ret: Box::new(self.expand_sequence_type(ret)?),
            },
            ItemType::Node(t) => ItemType::Node(self.expand_node_test(t)?),
            other => other.clone(),
        })
    }

    fn expand_node_test(&self, test: &NodeTest) -> Result<NodeTest> {
        Ok(match test {
            NodeTest::Element(Some(NameTest::Name(q))) => {
                let name = self.resolve_element_name(q)?;
                let q = name.as_name();
                NodeTest::Element(Some(NameTest::Name(QNameRef::Braced {
                    uri: q.uri().into(),
                    local: q.local_name().into(),
                })))
            }
            NodeTest::Element(Some(NameTest::PrefixWildcard(p))) => {
                let uri = self.namespace_uri(p).ok_or_else(|| {
                    Error::new(
                        ErrorCode::Xpst0081,
                        format!("unbound prefix '{p}'"),
                    )
                })?;
                NodeTest::Element(Some(NameTest::UriWildcard(uri.into())))
            }
            NodeTest::Document(Some(inner)) => NodeTest::Document(Some(
                Box::new(self.expand_node_test(inner)?),
            )),
            NodeTest::Choice(tests) => NodeTest::Choice(
                tests
                    .iter()
                    .map(|t| self.expand_node_test(t))
                    .collect::<Result<_>>()?,
            ),
            other => other.clone(),
        })
    }

    pub(crate) fn expand_sequence_type(
        &self,
        ty: &SequenceType,
    ) -> Result<SequenceType> {
        Ok(match ty {
            SequenceType::Items { item, occurrence } => SequenceType::Items {
                item: self.expand_type(item)?,
                occurrence: *occurrence,
            },
            SequenceType::Empty => SequenceType::Empty,
        })
    }

    /// The declared item type called `q`.
    fn item_type(&self, q: &QNameRef) -> Option<&ItemType> {
        self.type_named(q).map(|t| &t.ty)
    }

    fn type_named(&self, q: &QNameRef) -> Option<&NamedType> {
        if self.item_types.is_empty() {
            return None;
        }
        let name = self.resolve_element_name(q).ok()?;
        self.item_types.iter().find(|t| t.name.as_name() == name.as_name())
    }

    /// Enables or disables optional W3C static typing checks
    /// (`feature staticTyping`).
    ///
    /// ```
    /// use exege::xpath::StaticContext;
    /// let sc = StaticContext::new().with_static_typing(true);
    /// assert!(sc.is_static_typing());
    /// ```
    pub fn with_static_typing(mut self, enabled: bool) -> Self {
        self.static_typing = enabled;
        self
    }

    /// Returns whether optional W3C static typing checks are enabled.
    ///
    /// ```
    /// use exege::xpath::StaticContext;
    /// assert!(!StaticContext::new().is_static_typing());
    /// ```
    pub fn is_static_typing(&self) -> bool {
        self.static_typing
    }

    /// Binds a namespace `prefix` to `uri` (replacing any prior
    /// binding for `prefix`).
    ///
    /// ```
    /// use exege::xpath::StaticContext;
    /// let mut sc = StaticContext::new();
    /// sc.bind_namespace("p", "urn:p");
    /// assert_eq!(sc.namespace_uri("p"), Some("urn:p"));
    /// ```
    pub fn bind_namespace(&mut self, prefix: &str, uri: &str) {
        let list = alloc::sync::Arc::make_mut(&mut self.namespaces);
        match list.iter_mut().find(|(p, _)| p.as_ref() == prefix) {
            Some((_, slot)) => *slot = uri.into(),
            None => list.push((prefix.into(), uri.into())),
        }
    }

    /// Turns on XPath 1.0 compatibility mode (XPath 4.0 §2.2.1), which
    /// XSLT uses where the version is 1.0.
    ///
    /// ```
    /// use exege::xpath::StaticContext;
    /// let mut sc = StaticContext::new();
    /// sc.set_compat(true);
    /// assert!(sc.is_compat());
    /// ```
    pub fn set_compat(&mut self, on: bool) {
        self.compat = on;
    }

    /// True in XPath 1.0 compatibility mode.
    ///
    /// ```
    /// use exege::xpath::StaticContext;
    /// assert!(!StaticContext::new().is_compat());
    /// ```
    pub fn is_compat(&self) -> bool {
        self.compat
    }

    /// This context with the declarations before an expression applied
    /// (XPath 4.0 §4.1). An empty URI removes a prefix.
    pub(crate) fn redeclare(&self, bindings: &[(Box<str>, Box<str>)]) -> Self {
        let mut sc = self.clone();
        for (prefix, uri) in bindings {
            if prefix.is_empty() {
                sc.set_default_element_namespace(uri);
            } else if uri.is_empty() {
                sc.unbind_namespace(prefix);
            } else {
                sc.bind_namespace(prefix, uri);
            }
        }
        sc
    }

    /// Whether `q`, as the name of an element, matches in any
    /// namespace: the default namespace is `##any`.
    fn any_namespace(&self, q: &QNameRef) -> bool {
        &*self.default_element_ns == "##any"
            && matches!(q, QNameRef::Prefixed { prefix: None, .. })
    }

    pub(crate) fn function_exists(
        &self,
        name: &OwnedName,
        arity: usize,
    ) -> bool {
        let q = name.as_name();
        let (uri, local) = (q.uri(), q.local_name());
        if self.xpath31 {
            functions::available(uri, local, arity)
                || arity == 1
                    && self
                        .schema
                        .as_deref()
                        .and_then(|s| s.simple_type_id(uri, local))
                        .is_some()
        } else {
            library::available(uri, local, arity)
                || uri == XS_NS && arity <= 1 && cast::constructor(local)
                || arity <= 1
                    && self
                        .schema
                        .as_deref()
                        .and_then(|s| s.simple_type_id(uri, local))
                        .is_some()
        }
    }

    /// Removes the binding of `prefix`.
    pub(crate) fn unbind_namespace(&mut self, prefix: &str) {
        alloc::sync::Arc::make_mut(&mut self.namespaces)
            .retain(|(p, _)| p.as_ref() != prefix);
    }

    /// Lets an XQuery query use the variable `name` without declaring
    /// it. The dynamic context supplies its value.
    ///
    /// ```
    /// use exege::xdm::{Atomic, DocSet, Sequence};
    /// use exege::xpath::{DynamicContext, StaticContext};
    /// use exege::xquery::Query;
    /// use exi::OwnedName;
    /// let mut sc = StaticContext::new();
    /// sc.declare_variable(OwnedName::new("", "n"));
    /// let q = Query::compile_with("$n + 1", &sc, None)?;
    /// let mut ctx = DynamicContext::new(DocSet::new());
    /// ctx.bind_var(OwnedName::new("", "n"), Sequence::from(Atomic::integer(1)));
    /// let v = q.evaluate_in(&ctx)?;
    /// assert_eq!(v.first().unwrap().as_atomic(), Some(&Atomic::integer(2)));
    /// # Ok::<(), exege::Error>(())
    /// ```
    #[cfg(feature = "xquery")]
    pub fn declare_variable(&mut self, name: OwnedName) {
        alloc::sync::Arc::make_mut(&mut self.variables).push(name);
    }

    pub(crate) fn is_xpath31(&self) -> bool {
        self.xpath31
    }

    #[cfg(feature = "xquery")]
    pub(crate) fn is_xml11(&self) -> bool {
        self.xml11
    }

    /// Sets the collation that string functions and comparisons use
    /// when a call names none. A collation this crate does not
    /// support fails.
    ///
    /// ```
    /// use exege::xdm::{Atomic, DocSet};
    /// use exege::xpath::{parse, DynamicContext, StaticContext};
    /// let mut sc = StaticContext::new();
    /// sc.set_default_collation(
    ///     "http://www.w3.org/2005/xpath-functions/collation/html-ascii-case-insensitive",
    /// )?;
    /// let ctx = DynamicContext::new(DocSet::new()).with_static(sc);
    /// let same = parse("'A' eq 'a'")?.evaluate(&ctx)?;
    /// assert_eq!(same.first().unwrap().as_atomic(), Some(&Atomic::boolean(true)));
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn set_default_collation(&mut self, uri: &str) -> Result<()> {
        collation::Collation::resolve(uri)?;
        self.default_collation =
            (uri != collation::CODEPOINT).then(|| uri.into());
        Ok(())
    }

    /// Returns the default collation's URI.
    ///
    /// ```
    /// use exege::xpath::StaticContext;
    /// assert!(StaticContext::new().default_collation().ends_with("/codepoint"));
    /// ```
    pub fn default_collation(&self) -> &str {
        self.default_collation.as_deref().unwrap_or(collation::CODEPOINT)
    }

    /// Returns the URI bound to `prefix`, if any.
    ///
    /// ```
    /// use exege::xpath::StaticContext;
    /// let sc = StaticContext::new();
    /// assert_eq!(sc.namespace_uri("xs"), Some("http://www.w3.org/2001/XMLSchema"));
    /// assert_eq!(sc.namespace_uri("nope"), None);
    /// ```
    pub fn namespace_uri(&self, prefix: &str) -> Option<&str> {
        self.namespaces
            .iter()
            .find(|(p, _)| p.as_ref() == prefix)
            .map(|(_, u)| u.as_ref())
            // `xmlns:p=""` of XML 1.1 binds `p` to nothing.
            .filter(|u| !u.is_empty())
    }

    /// Sets the default element namespace for unprefixed element tests.
    ///
    /// ```
    /// use exege::xpath::{QNameRef, StaticContext};
    /// let mut sc = StaticContext::new();
    /// sc.set_default_element_namespace("urn:default");
    /// let name = sc.resolve_element_name(&QNameRef::unprefixed("p"))?;
    /// assert!(name.as_name().is("urn:default", "p"));
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn set_default_element_namespace(&mut self, uri: &str) {
        self.default_element_ns = uri.into();
    }

    /// Returns the default element namespace URI (empty string if
    /// none).
    ///
    /// ```
    /// use exege::xpath::StaticContext;
    /// let mut sc = StaticContext::new();
    /// assert_eq!(sc.default_element_namespace(), "");
    /// sc.set_default_element_namespace("urn:x");
    /// assert_eq!(sc.default_element_namespace(), "urn:x");
    /// ```
    pub fn default_element_namespace(&self) -> &str {
        &self.default_element_ns
    }

    /// Selects XPath 3.1 rules for regular expressions, `compare`,
    /// `filter`, `xml-to-json`, and numeric and array coercion.
    /// Other features retain 4.0 behavior.
    ///
    /// ```
    /// use exege::xpath::{StaticContext,DynamicContext,parse};
    /// use exege::xdm::DocSet;
    /// let mut sc = StaticContext::new();
    /// sc.set_xpath31_compatibility(true);
    /// let ctx = DynamicContext::new(DocSet::new()).with_static(sc);
    /// assert!(parse("compare(1, 2)")?.evaluate(&ctx).is_err());
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn set_xpath31_compatibility(&mut self, enabled: bool) {
        self.xpath31 = enabled;
    }

    /// Selects the rules of XML 1.1 and its namespaces, where XPath and
    /// XQuery leave the choice open (XQuery 4.0 §2.1, §A.3.3):
    ///
    /// | Rule | XML 1.0 | XML 1.1 |
    /// |---|---|---|
    /// | `xmlns:p=""` in a constructor | XQST0085 | takes the binding of `p` away |
    /// | `&#x1;` to `&#x1F;` in a query | XQST0090 | allowed |
    /// | NEL and LINE SEPARATOR in a query | kept | line ends |
    /// | Control characters in strings | only in XPath 4.0 | allowed |
    /// | `version` of a query's output, by default | `1.0` | `1.1` |
    ///
    /// Documents say their version themselves, so `fn:parse-xml` and
    /// `fn:serialize` do not depend on this.
    ///
    /// ```
    /// use exege::xpath::{StaticContext,DynamicContext,parse};
    /// use exege::xdm::DocSet;
    /// let control = |xml11| {
    ///     let mut sc = StaticContext::new();
    ///     sc.set_xpath31_compatibility(true);
    ///     sc.set_xml11(xml11);
    ///     let ctx = DynamicContext::new(DocSet::new()).with_static(sc);
    ///     parse("codepoints-to-string(1)")?.evaluate(&ctx)
    /// };
    /// assert!(control(false).is_err());
    /// assert!(control(true).is_ok());
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn set_xml11(&mut self, enabled: bool) {
        self.xml11 = enabled;
    }

    /// Sets how deep an expression or a query compiled with this may
    /// nest. The default is 100 levels, as for [`parse`]. See
    /// [`parse_nested`] before raising it.
    ///
    /// ```
    /// use exege::xpath::StaticContext;
    /// let deep = "(".repeat(20) + "1" + &")".repeat(20);
    /// let mut sc = StaticContext::new();
    /// assert!(sc.compile(&deep).is_ok());
    /// sc.set_max_nesting(10);
    /// assert!(sc.compile(&deep).is_err());
    /// ```
    ///
    /// [`parse`]: crate::xpath::parse
    /// [`parse_nested`]: crate::xpath::parse_nested
    pub fn set_max_nesting(&mut self, max: usize) {
        self.max_nesting = max;
    }

    pub(crate) fn max_nesting(&self) -> usize {
        self.max_nesting
    }

    /// Whether strings can hold the control characters of XML 1.1.
    fn controls(&self) -> bool {
        self.xml11 || !self.xpath31
    }

    /// Sets the static base URI, which `fn:static-base-uri` returns
    /// and `fn:resolve-uri` resolves against. `None` leaves it absent.
    ///
    /// ```
    /// use exege::xpath::StaticContext;
    /// let mut sc = StaticContext::new();
    /// assert_eq!(sc.base_uri(), None);
    /// sc.set_base_uri(Some("http://example.com/a/"));
    /// assert_eq!(sc.base_uri(), Some("http://example.com/a/"));
    /// ```
    pub fn set_base_uri(&mut self, uri: Option<&str>) {
        self.base_uri = uri.map(alloc::sync::Arc::from);
    }

    /// Returns the static base URI, if one is set.
    ///
    /// ```
    /// use exege::xpath::StaticContext;
    /// assert_eq!(StaticContext::new().base_uri(), None);
    /// ```
    pub fn base_uri(&self) -> Option<&str> {
        self.base_uri.as_deref()
    }

    /// Sets the decimal format called `name`, or the default one when
    /// `name` is `None`, for `fn:format-number`.
    ///
    /// ```
    /// use exege::xpath::{DecimalFormat, StaticContext};
    /// use exi::OwnedName;
    /// let mut df = DecimalFormat::new();
    /// df.set("decimal-separator", ",")?;
    /// df.set("grouping-separator", ".")?;
    /// let mut sc = StaticContext::new();
    /// sc.set_decimal_format(Some(OwnedName::new("", "de")), df.clone());
    /// assert_eq!(sc.decimal_format(Some(&OwnedName::new("", "de"))), Some(&df));
    /// assert_eq!(sc.decimal_format(None), Some(&DecimalFormat::new()));
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn set_decimal_format(
        &mut self,
        name: Option<OwnedName>,
        format: DecimalFormat,
    ) {
        let formats = alloc::sync::Arc::make_mut(&mut self.decimal_formats);
        let same = |n: &Option<OwnedName>| match (n, &name) {
            (None, None) => true,
            (Some(a), Some(b)) => {
                a.as_name().is(b.as_name().uri(), b.as_name().local_name())
            }
            _ => false,
        };
        match formats.iter_mut().find(|(n, _)| same(n)) {
            Some((_, slot)) => *slot = format,
            None => formats.push((name, format)),
        }
    }

    /// Returns the decimal format called `name`, or the default one
    /// when `name` is `None`. A name that was never set gives `None`.
    ///
    /// ```
    /// use exege::xpath::StaticContext;
    /// use exi::OwnedName;
    /// let sc = StaticContext::new();
    /// assert!(sc.decimal_format(None).is_some());
    /// assert!(sc.decimal_format(Some(&OwnedName::new("", "x"))).is_none());
    /// ```
    pub fn decimal_format(
        &self,
        name: Option<&OwnedName>,
    ) -> Option<&DecimalFormat> {
        self.find_decimal_format(name.map(OwnedName::as_name))
    }

    fn find_decimal_format(
        &self,
        name: Option<exi::Name<'_>>,
    ) -> Option<&DecimalFormat> {
        self.decimal_formats
            .iter()
            .find(|(n, _)| n.as_ref().map(OwnedName::as_name) == name)
            .map(|(_, df)| df)
    }

    // Resolve a lexical EQName without allocating. Each caller supplies
    // the namespace for unprefixed names and its own error code.
    pub(crate) fn eqname<'a>(
        &'a self,
        raw: &'a str,
        default: &'a str,
    ) -> Option<exi::Name<'a>> {
        if let Some(rest) = raw.strip_prefix("Q{") {
            let (uri, local) = rest.split_once('}')?;
            return (!uri.contains('{') && ncname(local))
                .then(|| exi::Name::new(uri, local));
        }
        let (prefix, local) = split_qname(raw)?;
        Some(match prefix {
            Some(p) => {
                exi::Name::new(self.namespace_uri(p)?, local).with_prefix(p)
            }
            None => exi::Name::new(default, local),
        })
    }

    /// Resolves an element QName using the default element namespace.
    ///
    /// ```
    /// use exege::xpath::{QNameRef, StaticContext};
    /// let sc = StaticContext::new();
    /// let n = sc.resolve_element_name(&QNameRef::unprefixed("div"))?;
    /// assert!(n.as_name().is("", "div"));
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn resolve_element_name(&self, q: &QNameRef) -> Result<OwnedName> {
        self.resolve_qname(q, &self.default_element_ns)
    }

    /// Resolves an attribute QName (unprefixed attributes are in no
    /// namespace).
    ///
    /// ```
    /// use exege::xpath::{QNameRef, StaticContext};
    /// let mut sc = StaticContext::new();
    /// sc.set_default_element_namespace("urn:default");
    /// let n = sc.resolve_attr_name(&QNameRef::unprefixed("id"))?;
    /// assert!(n.as_name().is("", "id"));
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn resolve_attr_name(&self, q: &QNameRef) -> Result<OwnedName> {
        self.resolve_qname(q, "")
    }

    /// Resolves a variable QName (unprefixed variables are in no
    /// namespace).
    ///
    /// ```
    /// use exege::xpath::{QNameRef, StaticContext};
    /// let sc = StaticContext::new();
    /// let n = sc.resolve_var_name(&QNameRef::unprefixed("x"))?;
    /// assert!(n.as_name().is("", "x"));
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn resolve_var_name(&self, q: &QNameRef) -> Result<OwnedName> {
        self.resolve_qname(q, "")
    }

    /// Resolves a function QName (unprefixed functions live in `fn:`).
    ///
    /// ```
    /// use exege::xpath::{QNameRef, StaticContext};
    /// let sc = StaticContext::new();
    /// let n = sc.resolve_function_name(&QNameRef::unprefixed("count"))?;
    /// assert!(n.as_name().is("http://www.w3.org/2005/xpath-functions", "count"));
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn resolve_function_name(&self, q: &QNameRef) -> Result<OwnedName> {
        self.resolve_qname(q, FN_NS)
    }

    fn resolve_qname(
        &self,
        q: &QNameRef,
        default_uri: &str,
    ) -> Result<OwnedName> {
        Ok(self.expanded_name(q, default_uri)?.to_owned())
    }

    fn expanded_name<'a>(
        &'a self,
        q: &'a QNameRef,
        default_uri: &'a str,
    ) -> Result<exi::Name<'a>> {
        let uri = match q {
            QNameRef::Braced { uri, .. } => uri,
            QNameRef::Prefixed { prefix: None, .. } => default_uri,
            QNameRef::Prefixed { prefix: Some(p), .. } => {
                self.namespace_uri(p).ok_or_else(|| {
                    Error::new(
                        ErrorCode::Xpst0081,
                        format!("unbound prefix '{p}'"),
                    )
                })?
            }
        };
        Ok(exi::Name::new(uri, q.local()))
    }
}

const DEFAULT_MAX_CALL_DEPTH: usize = 256;
const DEFAULT_MAX_SEQUENCE_LEN: usize = 1_000_000;

struct Capture {
    name: Option<Box<str>>,
    position: usize,
    value: Box<str>,
}

/// Dynamic evaluation context for XPath 4.0 expressions.
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xpath::{parse, DynamicContext};
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let doc = Document::parse_xml(&strings, br#"<a x="10"><b/></a>"#)?;
/// let ctx = DynamicContext::from_doc(&doc);
/// let seq = parse("/a/@x + 5")?.evaluate(&ctx)?;
/// assert_eq!(seq.first().unwrap().as_atomic().unwrap().to_xpath_string(), "15");
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
#[derive(Clone)]
pub struct DynamicContext<'d, 'g> {
    #[cfg(feature = "xslt")]
    pub(crate) transform_depth: usize,
    // None denotes temporary output. A final result may lack a URI.
    #[cfg(feature = "xslt")]
    pub(crate) output_uri: Option<Option<Rc<str>>>,
    #[cfg(all(feature = "std", not(target_os = "unknown")))]
    now: std::time::SystemTime,
    docs: DocSet<'d, 'g>,
    context_item: Option<Item>,
    /// A context value that is not one item (XPath 4.0 §2.1.2).
    context_value: Option<Sequence>,
    library: Rc<library::Cache>,
    current_item: Option<Item>,
    current_group: Option<Sequence>,
    current_grouping_key: Option<Sequence>,
    position: usize,
    size: usize,
    vars: scope::Vars,
    static_ctx: StaticContext,
    atomization: AtomizationMode,
    call_depth: usize,
    max_call_depth: usize,
    max_sequence_len: usize,
    regex_groups: Rc<[Option<Capture>]>,
    environment: Option<Rc<BTreeMap<String, String>>>,
    text: Option<Rc<dyn TextResolver + 'd>>,
    #[cfg(all(feature = "std", not(target_os = "unknown")))]
    file_dir: Option<std::path::PathBuf>,
    /// Whether this runs code that the caller does not trust. It sees
    /// the documents and collections of the caller, and nothing else.
    #[cfg_attr(
        not(any(feature = "xml", feature = "xquery", feature = "xslt")),
        allow(dead_code)
    )]
    sandboxed: bool,
    collections: Rc<Vec<(Option<Box<str>>, Sequence)>>,
    /// The third argument of the last `fn:error` call, which
    /// `catch` binds to `$err:value`.
    #[cfg(any(feature = "xquery", feature = "xslt"))]
    error_value: Rc<core::cell::RefCell<Sequence>>,
    #[cfg(feature = "xquery")]
    modules: Option<Rc<dyn crate::xquery::ModuleResolver + 'd>>,
}

/// What a sandbox refuses.
#[cfg_attr(
    not(any(feature = "xml", feature = "xquery", feature = "xslt")),
    allow(dead_code)
)]
pub(crate) fn untrusted(what: &str) -> Error {
    Error::new(
        ErrorCode::Fodc0016,
        format!("untrusted code cannot use {what}"),
    )
}

impl<'d, 'g> DynamicContext<'d, 'g> {
    /// Creates an empty context backed by `docs` with no context item.
    ///
    /// ```
    /// use exege::xdm::DocSet;
    /// use exege::xpath::DynamicContext;
    /// let ctx = DynamicContext::new(DocSet::new());
    /// assert!(ctx.context_item().is_none());
    /// ```
    pub fn new(docs: DocSet<'d, 'g>) -> Self {
        DynamicContext {
            #[cfg(all(feature = "std", not(target_os = "unknown")))]
            now: std::time::SystemTime::now(),
            docs,
            context_item: None,
            context_value: None,
            library: Rc::default(),
            current_item: None,
            #[cfg(feature = "xslt")]
            transform_depth: 0,
            #[cfg(feature = "xslt")]
            output_uri: None,
            current_group: None,
            current_grouping_key: None,
            position: 0,
            size: 0,
            vars: scope::Vars::default(),
            static_ctx: StaticContext::new(),
            atomization: AtomizationMode::Untyped,
            call_depth: 0,
            max_call_depth: DEFAULT_MAX_CALL_DEPTH,
            max_sequence_len: DEFAULT_MAX_SEQUENCE_LEN,
            regex_groups: Rc::default(),
            environment: None,
            text: None,
            #[cfg(all(feature = "std", not(target_os = "unknown")))]
            file_dir: None,
            sandboxed: false,
            collections: Rc::default(),
            #[cfg(any(feature = "xquery", feature = "xslt"))]
            error_value: Rc::default(),
            #[cfg(feature = "xquery")]
            modules: None,
        }
    }

    /// Creates a context focused on `doc`'s document node.
    ///
    /// ```
    /// # use exi::dom::Document;
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xpath::DynamicContext;
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let doc = Document::new(&strings);
    /// let ctx = DynamicContext::from_doc(&doc);
    /// assert!(ctx.context_item().is_some());
    /// # Ok::<(), exi::Error>(())
    /// ```
    pub fn from_doc(doc: &'d Document<'g>) -> Self {
        let mut docs = DocSet::new();
        let id = docs.add(doc);
        let root_doc = Node::dom(id, doc.document_node());
        DynamicContext {
            #[cfg(all(feature = "std", not(target_os = "unknown")))]
            now: std::time::SystemTime::now(),
            docs,
            context_item: Some(Item::Node(root_doc.clone())),
            context_value: None,
            library: Rc::default(),
            current_item: Some(Item::Node(root_doc)),
            #[cfg(feature = "xslt")]
            transform_depth: 0,
            #[cfg(feature = "xslt")]
            output_uri: None,
            current_group: None,
            current_grouping_key: None,
            position: 1,
            size: 1,
            vars: scope::Vars::default(),
            static_ctx: StaticContext::new(),
            atomization: AtomizationMode::Untyped,
            call_depth: 0,
            max_call_depth: DEFAULT_MAX_CALL_DEPTH,
            max_sequence_len: DEFAULT_MAX_SEQUENCE_LEN,
            regex_groups: Rc::default(),
            environment: None,
            text: None,
            #[cfg(all(feature = "std", not(target_os = "unknown")))]
            file_dir: None,
            sandboxed: false,
            collections: Rc::default(),
            #[cfg(any(feature = "xquery", feature = "xslt"))]
            error_value: Rc::default(),
            #[cfg(feature = "xquery")]
            modules: None,
        }
    }

    /// Sets the XSLT `current()` item.
    ///
    /// ```
    /// use exege::xdm::{Atomic, DocSet};
    /// use exege::xpath::{parse, DynamicContext};
    /// let ctx = DynamicContext::new(DocSet::new())
    ///     .with_current_item(Atomic::integer(5).into());
    /// assert_eq!(
    ///     parse("current()")?.evaluate(&ctx)?.first().unwrap().as_atomic(),
    ///     Some(&Atomic::integer(5))
    /// );
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn with_current_item(mut self, item: Item) -> Self {
        self.current_item = Some(item);
        self
    }

    /// The typed values of `seq`, one after another.
    #[cfg(feature = "xslt")]
    pub(crate) fn atomize(&self, seq: &Sequence) -> Result<Vec<Atomic>> {
        self.docs.atomize_sequence(seq, self.atomization)
    }

    /// Sets the XSLT `current-group()` and `current-grouping-key()`.
    ///
    /// ```
    /// use exege::xdm::{Atomic, DocSet, Sequence};
    /// use exege::xpath::{parse, DynamicContext};
    /// let ctx = DynamicContext::new(DocSet::new()).with_current_group(
    ///     Sequence::from(Atomic::integer(1)),
    ///     Some(Sequence::from(Atomic::string("g"))),
    /// );
    /// assert_eq!(
    ///     parse("current-grouping-key()")?.evaluate(&ctx)?.first().unwrap().as_atomic(),
    ///     Some(&Atomic::string("g"))
    /// );
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn with_current_group(
        mut self,
        group: Sequence,
        key: Option<Sequence>,
    ) -> Self {
        self.current_group = Some(group);
        self.current_grouping_key = key;
        self
    }

    /// Sets the context item (with position 1 and size 1).
    ///
    /// ```
    /// use exege::xdm::{Atomic, DocSet};
    /// use exege::xpath::{parse, DynamicContext};
    /// let ctx = DynamicContext::new(DocSet::new())
    ///     .with_context_item(Atomic::integer(7).into());
    /// assert_eq!(
    ///     parse(". * 2")?.evaluate(&ctx)?.first().unwrap().as_atomic(),
    ///     Some(&Atomic::integer(14))
    /// );
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn with_context_item(mut self, item: Item) -> Self {
        self.context_item = Some(item);
        self.position = 1;
        self.size = 1;
        self
    }

    /// The same context with nothing in focus.
    #[cfg(feature = "xslt")]
    pub(crate) fn without_context_item(&self) -> Self {
        let mut ctx = self.clone();
        ctx.context_item = None;
        ctx.current_item = None;
        ctx
    }

    /// Sets the [`AtomizationMode`].
    ///
    /// ```
    /// use exege::xdm::{AtomizationMode, DocSet};
    /// use exege::xpath::DynamicContext;
    /// let ctx = DynamicContext::new(DocSet::new())
    ///     .with_atomization(AtomizationMode::Typed);
    /// assert_eq!(ctx.atomization(), AtomizationMode::Typed);
    /// ```
    pub fn with_atomization(mut self, mode: AtomizationMode) -> Self {
        self.atomization = mode;
        self
    }

    /// Replaces the [`StaticContext`].
    ///
    /// ```
    /// use exege::xdm::DocSet;
    /// use exege::xpath::{DynamicContext, StaticContext};
    /// let mut sc = StaticContext::new();
    /// sc.bind_namespace("p", "urn:p");
    /// let ctx = DynamicContext::new(DocSet::new()).with_static(sc);
    /// assert_eq!(ctx.static_context().namespace_uri("p"), Some("urn:p"));
    /// ```
    pub fn with_static(mut self, static_ctx: StaticContext) -> Self {
        self.static_ctx = static_ctx;
        self
    }

    /// Binds a namespace prefix on this context's [`StaticContext`].
    ///
    /// ```
    /// use exege::xdm::DocSet;
    /// use exege::xpath::DynamicContext;
    /// let mut ctx = DynamicContext::new(DocSet::new());
    /// ctx.bind_namespace("svg", "http://www.w3.org/2000/svg");
    /// assert_eq!(ctx.static_context().namespace_uri("svg"), Some("http://www.w3.org/2000/svg"));
    /// ```
    pub fn bind_namespace(&mut self, prefix: &str, uri: &str) {
        self.static_ctx.bind_namespace(prefix, uri);
    }

    /// Sets a decimal format on this context's [`StaticContext`].
    ///
    /// ```
    /// use exege::xdm::{Atomic, DocSet};
    /// use exege::xpath::{DecimalFormat, DynamicContext, parse};
    /// let mut ctx = DynamicContext::new(DocSet::new());
    /// let mut df = DecimalFormat::new();
    /// df.set("decimal-separator", ",")?;
    /// df.set("grouping-separator", ".")?;
    /// ctx.set_decimal_format(None, df);
    /// let v = parse("format-number(1234.5, '#.##0,00')")?.evaluate(&ctx)?;
    /// let text = Atomic::string("1.234,50");
    /// assert_eq!(v.first().unwrap().as_atomic(), Some(&text));
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn set_decimal_format(
        &mut self,
        name: Option<OwnedName>,
        format: DecimalFormat,
    ) {
        self.static_ctx.set_decimal_format(name, format);
    }

    /// Binds a variable name to a [`Sequence`].
    ///
    /// ```
    /// use exege::xdm::{Atomic, DocSet, Sequence};
    /// use exege::xpath::{parse, DynamicContext};
    /// let mut ctx = DynamicContext::new(DocSet::new());
    /// ctx.bind_var(exi::OwnedName::new("", "n"), Sequence::from(Atomic::integer(9)));
    /// assert_eq!(
    ///     parse("$n + 1")?.evaluate(&ctx)?.first().unwrap().as_atomic(),
    ///     Some(&Atomic::integer(10))
    /// );
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn bind_var(&mut self, name: OwnedName, value: Sequence) {
        self.vars.bind(name, value);
    }

    /// Returns the current context item, if any.
    ///
    /// ```
    /// use exege::xdm::DocSet;
    /// use exege::xpath::DynamicContext;
    /// assert!(DynamicContext::new(DocSet::new()).context_item().is_none());
    /// ```
    pub fn context_item(&self) -> Option<&Item> {
        self.context_item.as_ref()
    }

    /// Returns the active [`AtomizationMode`].
    ///
    /// ```
    /// use exege::xdm::{AtomizationMode, DocSet};
    /// use exege::xpath::DynamicContext;
    /// assert_eq!(DynamicContext::new(DocSet::new()).atomization(), AtomizationMode::Untyped);
    /// ```
    pub fn atomization(&self) -> AtomizationMode {
        self.atomization
    }

    /// Sets the maximum dynamic function call depth.
    ///
    /// ```
    /// use exege::xdm::DocSet;
    /// use exege::xpath::DynamicContext;
    /// let ctx = DynamicContext::new(DocSet::new()).with_max_call_depth(32);
    /// assert_eq!(ctx.max_call_depth(), 32);
    /// ```
    pub fn with_max_call_depth(mut self, max: usize) -> Self {
        self.max_call_depth = max;
        self
    }

    /// Exposes a name and value to the XPath environment functions.
    /// The default environment is empty, even with `std`.
    ///
    /// ```
    /// use exege::xdm::{Atomic, DocSet, Sequence};
    /// use exege::xpath::{DynamicContext, parse};
    /// let ctx = DynamicContext::new(DocSet::new())
    ///     .with_environment_variable("LANG", "en");
    /// let lang = parse("environment-variable('LANG')")?.evaluate(&ctx)?;
    /// assert_eq!(lang, Sequence::from(Atomic::string("en")));
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn with_environment_variable(
        mut self,
        name: &str,
        value: &str,
    ) -> Self {
        Rc::make_mut(self.environment.get_or_insert_with(Rc::default))
            .insert(name.into(), value.into());
        self
    }

    /// Sets the resolver for `fn:unparsed-text` and `fn:json-doc`.
    /// Without one they raise [`ErrorCode::Fout1170`].
    ///
    /// ```
    /// use exege::xdm::DocSet;
    /// use exege::xpath::{parse, DynamicContext};
    /// use exege::ErrorCode;
    /// let ctx = DynamicContext::new(DocSet::new());
    /// let err = parse("unparsed-text('a.txt')")?.evaluate(&ctx).unwrap_err();
    /// assert_eq!(err.code(), ErrorCode::Fout1170);
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn with_text_resolver(
        mut self,
        resolver: Rc<dyn TextResolver + 'd>,
    ) -> Self {
        self.text = Some(resolver);
        self
    }

    #[cfg_attr(not(feature = "xslt"), allow(dead_code))]
    pub(crate) fn text_resolver(&self) -> Option<Rc<dyn TextResolver + 'd>> {
        self.text.clone()
    }

    /// Makes `items` available to `fn:collection` at `uri`, or as the
    /// default collection when `uri` is `None`.
    ///
    /// ```
    /// use exege::xdm::{Atomic, DocSet, Sequence};
    /// use exege::xpath::{parse, DynamicContext};
    /// let ctx = DynamicContext::new(DocSet::new())
    ///     .with_collection(Some("urn:c"), Sequence::from(Atomic::integer(1)));
    /// assert_eq!(parse("collection('urn:c')")?.evaluate(&ctx)?.len(), 1);
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn with_collection(
        mut self,
        uri: Option<&str>,
        items: Sequence,
    ) -> Self {
        Rc::make_mut(&mut self.collections).push((uri.map(Into::into), items));
        self
    }

    /// Sets the resolver `fn:load-xquery-module` finds modules with.
    ///
    /// ```
    /// use exege::xdm::DocSet;
    /// use exege::xpath::{parse, DynamicContext};
    /// use std::rc::Rc;
    /// let modules = vec![(
    ///     "urn:m".to_string(),
    ///     "module namespace m = 'urn:m'; declare variable $m:v := 7;".to_string(),
    /// )];
    /// let ctx = DynamicContext::new(DocSet::new())
    ///     .with_module_resolver(Rc::new(modules));
    /// let v = parse("load-xquery-module('urn:m')?variables?*")?.evaluate(&ctx)?;
    /// assert_eq!(v.first().unwrap().as_atomic().unwrap().to_xpath_string(), "7");
    /// # Ok::<(), exege::Error>(())
    /// ```
    #[cfg(feature = "xquery")]
    pub fn with_module_resolver(
        mut self,
        resolver: Rc<dyn crate::xquery::ModuleResolver + 'd>,
    ) -> Self {
        self.modules = Some(resolver);
        self
    }

    /// Grants access to the EXPath File Module rooted at `dir`.
    /// Relative paths resolve against `dir`. Without this (or inside a
    /// sandboxed context), all `file:*` calls raise `FODC0016`.
    ///
    /// ```
    /// use exege::xdm::DocSet;
    /// use exege::xpath::{parse, DynamicContext};
    /// let ctx = DynamicContext::new(DocSet::new())
    ///     .with_file_dir(".");
    /// let v = parse(
    ///     "Q{http://expath.org/ns/file}exists('Cargo.toml')",
    /// )?
    /// .evaluate(&ctx)?;
    /// assert_eq!(v.first().unwrap().as_atomic().unwrap().to_xpath_string(), "true");
    /// # Ok::<(), exege::Error>(())
    /// ```
    #[cfg(all(feature = "std", not(target_os = "unknown")))]
    pub fn with_file_dir(
        mut self,
        dir: impl Into<std::path::PathBuf>,
    ) -> Self {
        self.file_dir = Some(dir.into());
        self
    }

    #[cfg(all(feature = "std", not(target_os = "unknown")))]
    pub(crate) fn file_dir(&self) -> Option<&std::path::Path> {
        if self.sandboxed { None } else { self.file_dir.as_deref() }
    }

    /// Takes away the access to external resources (F&O 4.0 §1.8).
    pub(crate) fn sandbox(mut self) -> Self {
        self.sandboxed = true;
        self.text = None;
        self.environment = None;
        #[cfg(all(feature = "std", not(target_os = "unknown")))]
        {
            self.file_dir = None;
        }
        #[cfg(feature = "xquery")]
        {
            self.modules = None;
        }
        self
    }

    /// Reads the option `trusted`. Code in a sandbox cannot let other
    /// code out of it.
    #[cfg(any(feature = "xquery", feature = "xslt"))]
    pub(crate) fn trusts(&self, options: &XdmMap) -> Result<bool> {
        let trusted = match options.get(&Atomic::string("trusted")) {
            Some(v) if !v.is_empty() => v.effective_boolean_value()?,
            _ => false,
        };
        if trusted && self.sandboxed {
            return Err(untrusted("trusted"));
        }
        Ok(trusted || self.static_ctx.xpath31)
    }

    #[cfg(feature = "xquery")]
    pub(crate) fn module_resolver(
        &self,
    ) -> Option<Rc<dyn crate::xquery::ModuleResolver + 'd>> {
        self.modules.clone()
    }

    fn find_collection(&self, uri: Option<&str>) -> Option<&Sequence> {
        let absolute = uri.and_then(|u| {
            uri::resolve_ref(u, self.static_ctx.base_uri()).ok()
        });
        self.collections
            .iter()
            .find(|(u, _)| {
                u.as_deref() == uri
                    || (absolute.is_some()
                        && u.as_deref() == absolute.as_deref())
            })
            .map(|(_, items)| items)
    }

    /// Sets the maximum sequence length allowed for range expressions.
    ///
    /// ```
    /// use exege::xdm::DocSet;
    /// use exege::xpath::DynamicContext;
    /// let ctx = DynamicContext::new(DocSet::new()).with_max_sequence_len(100);
    /// assert_eq!(ctx.max_sequence_len(), 100);
    /// ```
    pub fn with_max_sequence_len(mut self, max: usize) -> Self {
        self.max_sequence_len = max;
        self
    }

    /// Returns the configured maximum dynamic call depth.
    ///
    /// ```
    /// use exege::xdm::DocSet;
    /// use exege::xpath::DynamicContext;
    /// assert_eq!(DynamicContext::new(DocSet::new()).max_call_depth(), 256);
    /// ```
    pub fn max_call_depth(&self) -> usize {
        self.max_call_depth
    }

    /// Returns the configured maximum sequence length.
    ///
    /// ```
    /// use exege::xdm::DocSet;
    /// use exege::xpath::DynamicContext;
    /// assert_eq!(DynamicContext::new(DocSet::new()).max_sequence_len(), 1_000_000);
    /// ```
    pub fn max_sequence_len(&self) -> usize {
        self.max_sequence_len
    }

    /// Returns the current dynamic call depth.
    ///
    /// ```
    /// use exege::xdm::DocSet;
    /// use exege::xpath::DynamicContext;
    /// assert_eq!(DynamicContext::new(DocSet::new()).call_depth(), 0);
    /// ```
    pub fn call_depth(&self) -> usize {
        self.call_depth
    }

    /// Sets the captured regex groups visible to `fn:regex-group()`.
    ///
    /// ```
    /// use exege::xdm::DocSet;
    /// use exege::xpath::{parse, DynamicContext};
    /// let ctx = DynamicContext::new(DocSet::new())
    ///     .with_regex_groups(vec![Some("42-a".into()), Some("42".into())]);
    /// assert_eq!(
    ///     parse("regex-group(1)")?.evaluate(&ctx)?.first().unwrap().as_atomic().unwrap().to_xpath_string(),
    ///     "42"
    /// );
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn with_regex_groups(
        mut self,
        groups: Vec<Option<alloc::boxed::Box<str>>>,
    ) -> Self {
        self.regex_groups = groups
            .into_iter()
            .map(|g| g.map(|value| Capture { name: None, position: 1, value }))
            .collect();
        self
    }

    #[cfg(feature = "xslt")]
    pub(crate) fn with_captures(
        mut self,
        re: &super::regex::Regex,
        chars: &[char],
        spans: &super::regex::Spans,
    ) -> Self {
        self.regex_groups = spans
            .iter()
            .enumerate()
            .map(|(n, span)| {
                span.map(|(start, end)| Capture {
                    name: re.group_name(n).map(Into::into),
                    position: start + 1,
                    value: chars[start..end]
                        .iter()
                        .collect::<String>()
                        .into_boxed_str(),
                })
            })
            .collect();
        self
    }

    /// Returns the [`StaticContext`].
    ///
    /// ```
    /// use exege::xdm::DocSet;
    /// use exege::xpath::DynamicContext;
    /// assert!(DynamicContext::new(DocSet::new()).static_context().namespace_uri("fn").is_some());
    /// ```
    pub fn static_context(&self) -> &StaticContext {
        &self.static_ctx
    }

    #[cfg_attr(not(feature = "xslt"), allow(dead_code))]
    /// Makes the current group absent, as in patterns and functions.
    #[cfg(feature = "xslt")]
    pub(crate) fn clear_group(&mut self) {
        self.current_group = None;
        self.current_grouping_key = None;
    }

    #[cfg(any(feature = "xslt", feature = "xquery"))]
    pub(crate) fn clear_vars(&mut self) {
        self.vars.clear();
    }

    /// Returns the documents this context can reach, including those
    /// built during evaluation.
    ///
    /// ```
    /// # use exi::strings::{GlobalConfig, GlobalStrings};
    /// use exege::xdm::DocSet;
    /// use exege::xpath::{parse, DynamicContext};
    /// # let strings = GlobalStrings::new(GlobalConfig::new())?;
    /// let ctx = DynamicContext::new(DocSet::new().with_strings(&strings));
    /// let seq = parse("json-to-xml('[]')")?.evaluate(&ctx)?;
    /// let node = seq.first().unwrap().as_node().unwrap();
    /// assert!(ctx.docs().get_doc(node.doc_id()).is_some());
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    pub fn docs(&self) -> &DocSet<'d, 'g> {
        &self.docs
    }

    #[cfg_attr(not(feature = "xslt"), allow(dead_code))]
    pub(crate) fn docs_mut(&mut self) -> &mut DocSet<'d, 'g> {
        &mut self.docs
    }

    #[cfg_attr(not(feature = "xslt"), allow(dead_code))]
    pub(crate) fn with_call_depth(mut self, depth: usize) -> Self {
        self.call_depth = depth;
        self
    }

    pub(crate) fn enter_call(&self) -> Result<Self> {
        let call_depth = self.deeper()?;
        let mut c = self.clone();
        c.call_depth = call_depth;
        Ok(c)
    }

    fn deeper(&self) -> Result<usize> {
        let next = self.call_depth.saturating_add(1);
        if next > self.max_call_depth {
            return Err(Error::new(
                ErrorCode::LimitExceeded,
                format!("maximum call depth {} exceeded", self.max_call_depth),
            ));
        }
        Ok(next)
    }

    /// The context of a function's body: no focus, and the variables
    /// and static context where the function was written. It copies
    /// only what the body can see, since folds and sorts call often.
    fn enter_body(
        &self,
        static_ctx: &StaticContext,
        vars: &scope::Vars,
    ) -> Result<Self> {
        Ok(DynamicContext {
            #[cfg(feature = "xslt")]
            transform_depth: self.transform_depth,
            #[cfg(feature = "xslt")]
            output_uri: self.output_uri.clone(),
            #[cfg(all(feature = "std", not(target_os = "unknown")))]
            now: self.now,
            docs: self.docs.clone(),
            context_item: None,
            context_value: None,
            library: self.library.clone(),
            current_item: self.current_item.clone(),
            current_group: self.current_group.clone(),
            current_grouping_key: self.current_grouping_key.clone(),
            position: 0,
            size: 0,
            vars: vars.clone(),
            static_ctx: static_ctx.clone(),
            atomization: self.atomization,
            call_depth: self.deeper()?,
            max_call_depth: self.max_call_depth,
            max_sequence_len: self.max_sequence_len,
            regex_groups: self.regex_groups.clone(),
            environment: self.environment.clone(),
            text: self.text.clone(),
            #[cfg(all(feature = "std", not(target_os = "unknown")))]
            file_dir: self.file_dir.clone(),
            sandboxed: self.sandboxed,
            collections: self.collections.clone(),
            #[cfg(any(feature = "xquery", feature = "xslt"))]
            error_value: self.error_value.clone(),
            #[cfg(feature = "xquery")]
            modules: self.modules.clone(),
        })
    }

    #[cfg(feature = "xslt")]
    pub(crate) fn focus_size(&self) -> (usize, usize) {
        (self.position, self.size)
    }

    pub(crate) fn with_focus(
        &self,
        item: Item,
        position: usize,
        size: usize,
    ) -> Self {
        let mut c = self.clone();
        c.context_item = Some(item);
        c.context_value = None;
        c.position = position;
        c.size = size;
        c
    }

    /// A copy with no focus: the context item is absent.
    pub(crate) fn without_focus(&self) -> Self {
        let mut c = self.clone();
        c.context_item = None;
        c.context_value = None;
        c.position = 0;
        c.size = 0;
        c
    }

    /// A copy whose context value is all of `value`: a fixed focus.
    pub(crate) fn with_context_value(&self, value: Sequence) -> Self {
        if let (1, Some(item)) = (value.len(), value.first()) {
            return self.with_focus(item.clone(), 1, 1);
        }
        let mut c = self.without_focus();
        c.context_value = Some(value);
        c.position = 1;
        c.size = 1;
        c
    }

    #[cfg(feature = "xquery")]
    pub(crate) fn context_value(&self) -> Option<Sequence> {
        self.context_value
            .clone()
            .or_else(|| self.context_item.clone().map(Sequence::one))
    }

    #[cfg(feature = "xquery")]
    pub(crate) fn focus_snapshot(&self) -> Option<(Sequence, usize, usize)> {
        self.context_value().map(|value| (value, self.position, self.size))
    }

    #[cfg(feature = "xquery")]
    pub(crate) fn with_focus_snapshot(
        &self,
        focus: Option<(Sequence, usize, usize)>,
    ) -> Self {
        match focus {
            Some((value, pos, size)) => {
                let mut c = self.without_focus();
                if let (1, Some(item)) = (value.len(), value.first()) {
                    c.context_item = Some(item.clone());
                } else {
                    c.context_value = Some(value);
                }
                c.position = pos;
                c.size = size;
                c
            }
            None => self.without_focus(),
        }
    }

    fn require_context_value(&self) -> Result<Sequence> {
        match &self.context_value {
            Some(value) => Ok(value.clone()),
            None => Ok(Sequence::one(self.require_context_item()?.clone())),
        }
    }

    #[cfg(feature = "xquery")]
    pub(crate) fn var(&self, name: &OwnedName) -> Option<Sequence> {
        self.vars.get(name.as_name()).cloned()
    }

    #[cfg(feature = "xquery")]
    pub(crate) fn with_static_rc(
        mut self,
        static_ctx: &alloc::sync::Arc<StaticContext>,
    ) -> Self {
        self.static_ctx = static_ctx.as_ref().clone();
        self
    }

    #[cfg(feature = "xquery")]
    pub(crate) fn is_sandboxed(&self) -> bool {
        self.sandboxed
    }

    #[cfg(any(feature = "xquery", feature = "xslt"))]
    pub(crate) fn take_error_value(&self) -> Sequence {
        self.error_value.take()
    }

    #[cfg(feature = "xquery")]
    pub(crate) fn set_error_value(&self, value: Sequence) {
        *self.error_value.borrow_mut() = value;
    }

    fn lookup_var(&self, name: &OwnedName) -> Result<Sequence> {
        self.vars.get(name.as_name()).cloned().ok_or_else(|| {
            Error::new(
                ErrorCode::Xpst0008,
                format!(
                    "undeclared variable ${}",
                    name.as_name().local_name()
                ),
            )
        })
    }

    fn require_context_item(&self) -> Result<&Item> {
        if self.context_value.is_some() {
            return Err(Error::new(
                ErrorCode::Xpty0004,
                "the context value is not one item",
            ));
        }
        self.context_item.as_ref().ok_or_else(|| {
            Error::new(ErrorCode::Xpdy0002, "context item is absent")
        })
    }

    fn require_context_node(&self) -> Result<&Node> {
        match self.require_context_item()? {
            Item::Node(n) => Ok(n),
            _ => Err(Error::new(
                ErrorCode::Xpty0004,
                "context item is not a node",
            )),
        }
    }

    pub(crate) fn view(&self, doc: DocId) -> Result<TreeView<'_, 'g>> {
        self.docs.get(doc).ok_or_else(|| {
            Error::new(ErrorCode::Xpty0004, "unknown document id")
        })
    }

    pub(crate) fn item_string(&self, item: &Item) -> Result<String> {
        match item {
            Item::JNode(n)
                if n.value().iter().any(|i| {
                    matches!(
                        i,
                        Item::Map(_) | Item::Array(_) | Item::Function(_)
                    )
                }) =>
            {
                Err(Error::new(
                    ErrorCode::Foty0014,
                    "a map or array has no string value",
                ))
            }
            Item::JNode(n) => {
                let atoms =
                    self.docs.atomize_sequence(n.value(), self.atomization)?;
                let words: Vec<_> =
                    atoms.iter().map(Atomic::to_xpath_string).collect();
                Ok(words.join(" "))
            }
            Item::Atomic(a) => Ok(a.to_xpath_string()),
            Item::Node(n) => {
                let view = self.view(n.doc_id())?;
                Ok(view.node_string_value(n).unwrap_or_default())
            }
            Item::Map(_) | Item::Array(_) | Item::Function(_) => {
                Err(Error::new(
                    ErrorCode::Foty0014,
                    "function item has no string value",
                ))
            }
        }
    }
}

/// Parses and evaluates `expr` against `doc`'s document node.
///
/// ```
/// # use exi::dom::Document;
/// # use exi::strings::{GlobalConfig, GlobalStrings};
/// use exege::xpath::evaluate;
/// # let strings = GlobalStrings::new(GlobalConfig::new())?;
/// let doc = Document::parse_xml(&strings, br#"<nums><n>2</n><n>5</n></nums>"#)?;
/// let seq = evaluate("sum(/nums/n)", &doc)?;
/// assert_eq!(seq.first().unwrap().as_atomic().unwrap().to_f64()?, 7.0);
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
pub fn evaluate(expr: &str, doc: &Document<'_>) -> Result<Sequence> {
    let parsed = parse(expr)?;
    parsed.evaluate(&DynamicContext::from_doc(doc))
}

impl Expr {
    /// Evaluates this expression in `ctx`.
    ///
    /// ```
    /// use exege::xdm::{Atomic, DocSet};
    /// use exege::xpath::{parse, DynamicContext};
    /// let ctx = DynamicContext::new(DocSet::new());
    /// let seq = parse("1 + 2 * 3")?.evaluate(&ctx)?;
    /// assert_eq!(seq.first().unwrap().as_atomic(), Some(&Atomic::integer(7)));
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn evaluate(&self, ctx: &DynamicContext<'_, '_>) -> Result<Sequence> {
        validate_names(self, &ctx.static_ctx)?;
        if ctx.static_ctx.is_static_typing() {
            static_type::check_expr(self, &ctx.static_ctx)?;
        }
        eval_expr(self, ctx, None)
    }

    /// Evaluates this expression in `ctx` with host-provided functions.
    ///
    /// ```
    /// use exege::xdm::{Atomic, DocSet, Sequence};
    /// use exege::xpath::{parse, DynamicContext, HostFunctions};
    /// use exege::Result;
    /// use exi::OwnedName;
    ///
    /// struct Answer;
    /// impl HostFunctions<'_> for Answer {
    ///     fn call(
    ///         &self,
    ///         name: &OwnedName,
    ///         _args: &[Sequence],
    ///         _ctx: &DynamicContext<'_, '_>,
    ///     ) -> Option<Result<Sequence>> {
    ///         if name.as_name().is("urn:h", "answer") {
    ///             return Some(Ok(Sequence::from(Atomic::integer(42))));
    ///         }
    ///         None
    ///     }
    /// }
    ///
    /// let mut ctx = DynamicContext::new(DocSet::new());
    /// ctx.bind_namespace("h", "urn:h");
    /// let seq = parse("h:answer()")?.evaluate_with_host(&ctx, &Answer)?;
    /// assert_eq!(seq.first().unwrap().as_atomic(), Some(&Atomic::integer(42)));
    /// # Ok::<(), exege::Error>(())
    /// ```
    pub fn evaluate_with_host<'g>(
        &self,
        ctx: &DynamicContext<'_, 'g>,
        host: &dyn HostFunctions<'g>,
    ) -> Result<Sequence> {
        validate_names(self, &ctx.static_ctx)?;
        if ctx.static_ctx.is_static_typing() {
            static_type::check_expr(self, &ctx.static_ctx)?;
        }
        eval_expr(self, ctx, Some(host))
    }
}

pub(crate) fn eval_expr<'g>(
    expr: &Expr,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    match expr {
        #[cfg(feature = "xquery")]
        Expr::XQuery(e) => crate::xquery::eval::eval(e, ctx, host),
        Expr::Literal(a) => Ok(Sequence::from(a.clone())),
        Expr::QName(q) => {
            let name = ctx.static_ctx.resolve_attr_name(q)?;
            let prefix = match q {
                QNameRef::Prefixed { prefix: Some(p), .. } => &**p,
                _ => "",
            };
            Ok(Sequence::from(Atomic::qname(name.with_prefix(prefix))))
        }
        Expr::Convert { expr, ty } => {
            let value = eval_expr(expr, ctx, host)?;
            function_conversion(&value, Some(ty), ctx)
        }
        Expr::ForEach { over, name, value, position, input, body } => {
            let input = eval_expr(input, ctx, host)?;
            let steps: Vec<(Sequence, Sequence)> = match over {
                ForEachKind::Item => input
                    .into_iter()
                    .map(|i| (Sequence::one(i), Sequence::empty()))
                    .collect(),
                ForEachKind::Member => {
                    let mut out = Vec::new();
                    for item in input.iter().flat_map(jvalues) {
                        let array = Sequence::one(item);
                        let members = single_array(&array)?.members();
                        out.extend(
                            members
                                .iter()
                                .map(|m| (m.clone(), Sequence::empty())),
                        );
                    }
                    out
                }
                ForEachKind::Entry => {
                    let mut out = Vec::new();
                    for item in input.iter().flat_map(jvalues) {
                        let map = Sequence::one(item);
                        let entries = single_map(&map)?.entries();
                        out.extend(entries.iter().map(|(k, v)| {
                            (Sequence::from(k.clone()), v.clone())
                        }));
                    }
                    out
                }
            };
            let mut out = Sequence::empty();
            for (i, (item, entry)) in steps.into_iter().enumerate() {
                let mut inner = ctx.clone();
                let at = Sequence::from(Atomic::integer(i as i64 + 1));
                let bound = [(name, item), (value, entry), (position, at)];
                for (q, value) in bound {
                    if let Some(q) = q {
                        let q = ctx.static_ctx.resolve_var_name(q)?;
                        inner.bind_var(q, value);
                    }
                }
                out = out.concat(eval_expr(body, &inner, host)?);
            }
            Ok(out)
        }
        Expr::ContextItem => ctx.require_context_value(),
        Expr::Root => {
            if let Some(value) = &ctx.context_value {
                return each_node(value, expr, ctx, host);
            }
            if let Some(Item::JNode(n)) = &ctx.context_item {
                return Ok(Sequence::one(Item::JNode(jnode::root(n))));
            }
            if let Some(item @ (Item::Map(_) | Item::Array(_))) =
                &ctx.context_item
            {
                if !ctx.static_ctx.xpath31 {
                    return Ok(jnode::origin(item)
                        .map(Sequence::one)
                        .unwrap_or_default());
                }
            }
            let node = ctx.require_context_node()?;
            let root = root_node(node, ctx)?;
            let kind = match &root {
                Node::Dom { doc, id } => ctx.view(*doc)?.kind(*id),
                Node::Namespace(_) => None,
            };
            if kind != Some(XdmNodeKind::Document) {
                return Err(Error::new(
                    ErrorCode::Xpdy0050,
                    "the root of this tree is not a document node",
                ));
            }
            Ok(Sequence::from(root))
        }
        Expr::VarRef(q) => {
            let name = ctx.static_ctx.expanded_name(q, "")?;
            if let Some(value) = ctx.vars.get(name) {
                return Ok(value.clone());
            }
            let name = name.to_owned();
            match host.and_then(|h| h.variable(&name, ctx)) {
                Some(value) => value,
                None => ctx.lookup_var(&name),
            }
        }
        Expr::Sequence(items) => {
            let mut out = Sequence::empty();
            for item in items {
                out = out.concat(eval_expr(item, ctx, host)?);
            }
            Ok(out)
        }
        Expr::MapConstructor(entries) => {
            let mut m = new_map(ctx);
            for (k_expr, v_expr) in entries {
                let mut k_seq = eval_expr(k_expr, ctx, host)?;
                let Some(v_expr) = v_expr else {
                    // The root of a JTree stands for its value.
                    let root = |i: &Item| matches!(i, Item::JNode(n) if n.key().is_none());
                    if k_seq.iter().any(root) {
                        k_seq = k_seq
                            .iter()
                            .flat_map(|i| match i {
                                Item::JNode(n) if n.key().is_none() => {
                                    n.value().clone()
                                }
                                i => Sequence::one(i.clone()),
                            })
                            .collect();
                    }
                    merge_entries(&k_seq, &mut m, ctx)?;
                    continue;
                };
                let key = single_atomic(&k_seq, ctx)?;
                let val = eval_expr(v_expr, ctx, host)?;
                let size = m.len();
                m.insert(key, val);
                if m.len() == size {
                    return Err(Error::new(
                        ErrorCode::Xqdy0137,
                        "duplicate map key",
                    ));
                }
            }
            Ok(Sequence::from(Item::from(m)))
        }
        Expr::ArrayConstructor { square, items } => {
            let members = if *square {
                let mut v = Vec::with_capacity(items.len());
                for item in items {
                    v.push(eval_expr(item, ctx, host)?);
                }
                v
            } else if items.is_empty() {
                Vec::new()
            } else {
                eval_expr(&items[0], ctx, host)?
                    .into_iter()
                    .map(Sequence::one)
                    .collect()
            };
            Ok(Sequence::from(Item::from(XdmArray::from_members(members))))
        }
        Expr::Lookup { base, key } => {
            let seq = eval_expr(base, ctx, host)?;
            eval_lookup(&seq, key, ctx, host)
        }
        Expr::UnaryLookup(key) => {
            eval_lookup(&ctx.require_context_value()?, key, ctx, host)
        }
        Expr::Unary { op, expr } => {
            let seq = eval_expr(expr, ctx, host)?;
            let atom = if ctx.static_ctx.compat {
                compat::operand(&seq, ctx)?
            } else if seq.is_empty() {
                return Ok(Sequence::empty());
            } else {
                single_atomic(&seq, ctx)?
            };
            if let Atomic::Integer(Integer::Small(i)) = atom {
                let res = match op {
                    UnaryOp::Plus => Some(i),
                    UnaryOp::Minus => i.checked_neg(),
                };
                if let Some(v) = res {
                    return Ok(Sequence::from(Atomic::integer(v)));
                }
            }
            let name = match op {
                UnaryOp::Plus => "plus",
                UnaryOp::Minus => "minus",
            };
            numeric::unary(name, atom, 0).map(Sequence::from)
        }
        Expr::Binary { op, left, right } => {
            eval_binary(*op, left, right, ctx, host)
        }
        Expr::Step(step) => match &ctx.context_value {
            Some(value) => each_node(value, expr, ctx, host),
            None => eval_step(step, ctx, host),
        },
        Expr::DynamicStep { axis, keys, predicates } => {
            match &ctx.context_value {
                Some(value) => each_node(value, expr, ctx, host),
                None => {
                    jnode::dynamic_step(*axis, keys, predicates, ctx, host)
                }
            }
        }
        Expr::Argument { value: Some(e), .. } => eval_expr(e, ctx, host),
        Expr::Argument { value: None, .. } => {
            Err(Error::new(ErrorCode::Xpst0003, "a stray placeholder"))
        }
        Expr::Pipeline { left, right } => {
            let value = eval_expr(left, ctx, host)?;
            eval_expr(right, &ctx.with_context_value(value), host)
        }
        Expr::ButWith { record, changes } => {
            let any = one_item(ItemType::AnyMap);
            let map = eval_expr(record, ctx, host)?;
            let map = coerce::sequence(&map, &any, ctx)?;
            let changes = eval_expr(changes, ctx, host)?;
            let changes = coerce::sequence(&changes, &any, ctx)?;
            let map = single_map(&map)?;
            if map.label().is_none() {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    "the map is no labeled record",
                ));
            }
            let mut out = map.clone();
            let change_map = single_map(&changes)?;
            if let Some(label) = map.label() {
                let q = QNameRef::Braced {
                    uri: label.as_name().uri().into(),
                    local: label.as_name().local_name().into(),
                };
                if let Some(named) = ctx.static_ctx.type_named(&q) {
                    for (name, _, fixed) in &named.fields {
                        if *fixed {
                            let key = Atomic::string(name);
                            if change_map.get(&key).is_none() {
                                out.remove(&key);
                            }
                        }
                    }
                }
            }
            for (key, value) in change_map.entries() {
                out = out.put(key.clone(), value.clone());
            }
            Ok(Sequence::one(match map.label() {
                Some(label) => coerce::relabel(out, label, ctx, host)?,
                None => Item::from(out),
            }))
        }
        Expr::MethodCall { base, name, args } => {
            let maps = eval_expr(base, ctx, host)?;
            let any = SequenceType::Items {
                item: ItemType::AnyMap,
                occurrence: Occurrence::ZeroOrMore,
            };
            let maps = coerce::sequence(&maps, &any, ctx)?;
            let mut vals = vec![Sequence::empty()];
            for a in args {
                vals.push(eval_expr(a, ctx, host)?);
            }
            let mut out = Sequence::empty();
            for map in maps.iter() {
                let one = Sequence::one(map.clone());
                let key = LookupKey::Name(name.clone());
                let methods = eval_lookup(&one, &key, ctx, host)?;
                vals[0] = one;
                for method in methods.iter() {
                    out =
                        out.concat(eval_call_item(method, &vals, ctx, host)?);
                }
            }
            Ok(out)
        }
        Expr::Construct { kind, name, content } => {
            build::computed(*kind, name, content, ctx, host)
        }
        Expr::Namespaces { bindings, body } => {
            let sc = ctx.static_ctx.redeclare(bindings);
            eval_expr(body, &ctx.clone().with_static(sc), host)
        }
        Expr::Path { base, step } => eval_path(base, step, ctx, host),
        Expr::Filter { base, predicates } => {
            if let Some((Expr::Literal(Atomic::Integer(pos)), rest)) =
                predicates.split_first()
            {
                if let Some(r) = compact_range(base, ctx, host)? {
                    let seq = range_position(r, pos, ctx.max_sequence_len)?;
                    return apply_predicates(seq, rest, false, ctx, host);
                }
            }
            let list = matches!(&**base, Expr::Sequence(e) if e.len() > 1);
            let lazy = list && !ctx.static_ctx.xpath31;
            let reach = if lazy || unbounded::starts(base, ctx) {
                unbounded::reach(predicates, ctx, host)?
            } else {
                None
            };
            let seq = match reach {
                Some(n) => unbounded::first(base, n, ctx, host)?,
                None => eval_expr(base, ctx, host)?,
            };
            apply_predicates(seq, predicates, false, ctx, host)
        }
        Expr::If { cond, then_branch, else_branch } => {
            if eval_expr(cond, ctx, host)?.effective_boolean_value()? {
                eval_expr(then_branch, ctx, host)
            } else {
                eval_expr(else_branch, ctx, host)
            }
        }
        Expr::Let { bindings, body } => {
            let mut inner = ctx.clone();
            for (name, val_expr) in bindings {
                let val = eval_expr(val_expr, &inner, host)?;
                let qn = inner.static_ctx.resolve_var_name(name)?;
                inner.bind_var(qn, val);
            }
            eval_expr(body, &inner, host)
        }
        Expr::For { bindings, body } => eval_for(bindings, body, ctx, host),
        Expr::Quantified { every, bindings, satisfies } => {
            let res = eval_quantified(*every, bindings, satisfies, ctx, host)?;
            Ok(Sequence::from(Atomic::boolean(res)))
        }
        Expr::FunctionCall { name, args } => eval_call(name, args, ctx, host),
        Expr::Arrow { base, name, args } => {
            let mut all_args = Vec::with_capacity(args.len() + 1);
            all_args.push(base.as_ref().clone());
            all_args.extend(args.iter().cloned());
            eval_call(name, &all_args, ctx, host)
        }
        Expr::InstanceOf { expr, ty } => {
            let seq = eval_expr(expr, ctx, host)?;
            let ok = matches_sequence_type(&seq, ty, ctx)?;
            Ok(Sequence::from(Atomic::boolean(ok)))
        }
        Expr::TreatAs { expr, ty } => {
            let seq = eval_expr(expr, ctx, host)?;
            if matches_sequence_type(&seq, ty, ctx)? {
                Ok(seq)
            } else {
                Err(Error::new(
                    ErrorCode::Xpdy0050,
                    "value does not match required sequence type",
                ))
            }
        }
        Expr::CastableAs { expr, ty } => {
            let seq = eval_expr(expr, ctx, host)?;
            match eval_cast_single(&seq, ty, ctx) {
                Err(e)
                    if matches!(
                        e.code(),
                        ErrorCode::Xpst0080
                            | ErrorCode::Xpst0051
                            | ErrorCode::Xpst0081
                            | ErrorCode::Xpst0003
                    ) || ctx.static_ctx.xpath31
                        && e.code() == ErrorCode::Foty0013 =>
                {
                    Err(e)
                }
                result => Ok(Sequence::from(Atomic::boolean(result.is_ok()))),
            }
        }
        Expr::CastAs { expr, ty } => {
            let seq = eval_expr(expr, ctx, host)?;
            eval_cast_single(&seq, ty, ctx)
        }
        Expr::NamedFunctionRef { name, arity } => {
            let qn = ctx.static_ctx.resolve_call(name, *arity)?;
            let q = qn.as_name();
            if let Some(f) = host.and_then(|h| h.function_in(&qn, *arity, ctx))
            {
                return Ok(Sequence::one(f));
            }
            // Host functions are resolved by the host on invocation.
            if (host.is_none()
                || matches!(q.uri(), XS_NS | MAP_NS | ARRAY_NS)
                || library::is_known(q.uri(), q.local_name()))
                && !ctx.static_ctx.function_exists(&qn, *arity)
            {
                return Err(Error::new(
                    ErrorCode::Xpst0017,
                    format!("unknown function {}#{}", q.local_name(), arity),
                ));
            }
            Ok(functions::named(qn, *arity, ctx))
        }
        Expr::InlineFunction { params, ret, body } => {
            let mut resolved = Vec::with_capacity(params.len());
            for (q, ty) in params {
                let name = ctx.static_ctx.resolve_var_name(q)?;
                if resolved.iter().any(|(n, _)| n == &name) {
                    return Err(Error::new(
                        ErrorCode::Xqst0039,
                        "duplicate function parameter",
                    ));
                }
                resolved.push((name, ty.clone()));
            }
            let arity = resolved.len();
            let f = XdmFunction::new(
                None,
                arity,
                Callable::Inline {
                    params: resolved,
                    ret: ret.clone(),
                    body: Rc::new(body.as_ref().clone()),
                    closure_vars: ctx.vars.clone(),
                    static_ctx: ctx.static_ctx.clone(),
                    sandboxed: ctx.sandboxed,
                },
            );
            Ok(Sequence::one(Item::Function(f)))
        }
        Expr::DynamicCall { callee, args } => {
            let target_seq = eval_expr(callee, ctx, host)?;
            let target_seq =
                if target_seq.iter().any(|i| matches!(i, Item::JNode(_))) {
                    target_seq.iter().flat_map(jvalues).collect()
                } else {
                    target_seq
                };
            if target_seq.len() != 1 && !ctx.static_ctx.xpath31 {
                return call_each(&target_seq, args, ctx, host);
            }
            if target_seq.len() != 1 {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    "dynamic call target must be a single function item",
                ));
            }
            let target = target_seq.first().unwrap().clone();
            let has_placeholder = args.iter().any(Option::is_none);
            if has_placeholder {
                if item_function_arity(&target)? != args.len() {
                    return Err(Error::new(
                        ErrorCode::Xpty0004,
                        "partial application arity mismatch",
                    ));
                }
                let mut bound = Vec::with_capacity(args.len());
                let mut open = 0usize;
                for a in args {
                    match a {
                        Some(e) => bound.push(Some(eval_expr(e, ctx, host)?)),
                        None => {
                            open += 1;
                            bound.push(None);
                        }
                    }
                }
                // A function with nothing bound keeps its name in
                // XPath 4.0.
                let name = match &target {
                    Item::Function(f)
                        if !ctx.static_ctx.xpath31
                            && bound.iter().all(Option::is_none) =>
                    {
                        f.name().cloned()
                    }
                    _ => None,
                };
                let f = XdmFunction::new(
                    name,
                    open,
                    Callable::Partial { target, bound },
                );
                Ok(Sequence::one(Item::Function(f)))
            } else {
                let mut vals = Vec::with_capacity(args.len());
                for e in args.iter().flatten() {
                    vals.push(eval_expr(e, ctx, host)?);
                }
                eval_call_item(&target, &vals, ctx, host)
            }
        }
    }
}

#[derive(Clone)]
enum Callable {
    Inline {
        params: Vec<(OwnedName, Option<SequenceType>)>,
        ret: Option<SequenceType>,
        body: Rc<Expr>,
        closure_vars: scope::Vars,
        static_ctx: StaticContext,
        sandboxed: bool,
    },
    Named {
        /// The context value, position and size.
        focus: Option<(Sequence, usize, usize)>,
        name: OwnedName,
        arity: usize,
        static_ctx: StaticContext,
        sandboxed: bool,
    },
    Coerced {
        target: Item,
        params: Vec<SequenceType>,
        ret: SequenceType,
    },
    Partial {
        target: Item,
        bound: Vec<Option<Sequence>>,
    },
    /// The constructor of a type without a name.
    Cast {
        schema: alloc::sync::Arc<exi::grammar::GrammarSet>,
        ty: exi::grammar::informed::SimpleTypeId,
    },
}

pub(super) fn function_annotations(
    item: &Item,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    let _ = ctx;
    let mut current = item;
    loop {
        match current {
            Item::Function(f) => {
                #[cfg(feature = "xquery")]
                if let Some(d) = f
                    .downcast_ref::<crate::xquery::program::DeclaredFunction>()
                {
                    return d.annotations(ctx);
                }
                match f.downcast_ref::<Callable>() {
                    Some(Callable::Partial { target, .. })
                    | Some(Callable::Coerced { target, .. }) => {
                        current = target;
                    }
                    _ => return Ok(Sequence::empty()),
                }
            }
            _ => return Ok(Sequence::empty()),
        }
    }
}

fn item_function_arity(item: &Item) -> Result<usize> {
    match item {
        Item::Function(f) => Ok(f.arity()),
        Item::Map(_) | Item::Array(_) => Ok(1),
        _ => Err(Error::new(ErrorCode::Xpty0004, "expected function item")),
    }
}

pub(crate) fn eval_call_item<'g>(
    callee: &Item,
    args: &[Sequence],
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    if let Item::Function(f) = callee {
        if let Some(Callable::Inline {
            params,
            ret,
            body,
            closure_vars,
            static_ctx,
            sandboxed,
        }) = f.downcast_ref::<Callable>()
        {
            let mut inner = ctx.enter_body(static_ctx, closure_vars)?;
            if *sandboxed {
                inner = inner.sandbox();
            }
            if args.len() != params.len() {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    format!(
                        "expected {} arguments, got {}",
                        params.len(),
                        args.len()
                    ),
                ));
            }
            for ((name, ty), arg) in params.iter().zip(args) {
                let value = function_conversion(arg, ty.as_ref(), &inner)?;
                inner.bind_var(name.clone(), value);
            }
            let res = eval_expr(body, &inner, host)?;
            return function_conversion(&res, ret.as_ref(), &inner);
        }
    }
    let call_ctx = ctx.enter_call()?;
    match callee {
        Item::Map(m) => {
            if args.len() != 1 {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    "map invocation expects 1 argument",
                ));
            }
            let key = single_atomic(&args[0], &call_ctx)?;
            match m.get(&key) {
                Some(v) => Ok(v.clone()),
                None if m.label().is_some() => Err(Error::new(
                    ErrorCode::Xpty0004,
                    "no such field in the record",
                )),
                None => Ok(Sequence::empty()),
            }
        }
        Item::Array(a) => {
            if args.len() != 1 {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    "array invocation expects 1 argument",
                ));
            }
            let idx =
                array_index(single_atomic(&args[0], &call_ctx)?, &call_ctx)?;
            array_get_1based(a, idx)
        }
        Item::Function(f) => {
            #[cfg(feature = "xquery")]
            if let Some(f) =
                f.downcast_ref::<crate::xquery::program::DeclaredFunction>()
            {
                return f.call(args, &call_ctx);
            }
            let Some(callable) = f.downcast_ref::<Callable>() else {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    "unsupported function item payload",
                ));
            };
            match callable {
                Callable::Inline { .. } => unreachable!("called above"),
                Callable::Cast { schema, ty } => {
                    let [value] = args else {
                        return Err(Error::new(
                            ErrorCode::Xpty0004,
                            "function arity mismatch",
                        ));
                    };
                    if value.is_empty() {
                        return Ok(Sequence::empty());
                    }
                    let atom = single_atomic(value, &call_ctx)?;
                    let text = atom.to_xpath_string();
                    cast_simple_id(
                        schema,
                        *ty,
                        &text,
                        Some(&atom),
                        &call_ctx,
                        0,
                    )
                }
                Callable::Named {
                    name,
                    arity,
                    static_ctx,
                    focus,
                    sandboxed,
                } => {
                    if args.len() != *arity {
                        return Err(Error::new(
                            ErrorCode::Xpty0004,
                            format!(
                                "expected {arity} arguments, got {}",
                                args.len()
                            ),
                        ));
                    }
                    let mut inner = match focus {
                        Some((value, pos, size)) => match value.first() {
                            Some(item) if value.len() == 1 => {
                                call_ctx.with_focus(item.clone(), *pos, *size)
                            }
                            _ => call_ctx.with_context_value(value.clone()),
                        },
                        None => call_ctx.without_focus(),
                    };
                    if *sandboxed {
                        inner = inner.sandbox();
                    }
                    inner.static_ctx = static_ctx.clone();
                    eval_resolved_call(name, args, &inner, host)
                }
                Callable::Coerced { target, params, ret } => {
                    if params.len() != args.len() {
                        return Err(Error::new(
                            ErrorCode::Xpty0004,
                            "function arity mismatch",
                        ));
                    }
                    let converted = args
                        .iter()
                        .zip(params)
                        .map(|(v, t)| {
                            function_conversion(v, Some(t), &call_ctx)
                        })
                        .collect::<Result<Vec<_>>>()?;
                    // XPath 4.0: a function can ignore the last
                    // arguments.
                    let n = item_function_arity(target)?.min(converted.len());
                    let result = eval_call_item(
                        target,
                        &converted[..n],
                        &call_ctx,
                        host,
                    )?;
                    function_conversion(&result, Some(ret), &call_ctx)
                }
                Callable::Partial { target, bound } => {
                    let expected =
                        bound.iter().filter(|s| s.is_none()).count();
                    if args.len() != expected {
                        return Err(Error::new(
                            ErrorCode::Xpty0004,
                            format!(
                                "expected {expected} arguments, got {}",
                                args.len()
                            ),
                        ));
                    }
                    let mut arg_iter = args.iter();
                    let mut full = Vec::with_capacity(bound.len());
                    for slot in bound {
                        match slot {
                            Some(v) => full.push(v.clone()),
                            None => {
                                full.push(arg_iter.next().unwrap().clone())
                            }
                        }
                    }
                    eval_call_item(target, &full, &call_ctx, host)
                }
            }
        }
        _ => Err(Error::new(
            ErrorCode::Xpty0004,
            "expression does not evaluate to a function item",
        )),
    }
}

fn eval_cast_single(
    seq: &Sequence,
    ty: &SingleType,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    if ctx.static_ctx.type_named(&ty.name).is_some() {
        return coerce::cast(
            seq,
            &ItemType::Atomic(ty.name.clone()),
            ty.optional,
            ctx,
        );
    }
    if let Some(item) = ty.item.as_deref() {
        if let ItemType::Choice(types) = item {
            for t in types {
                validate_cast_item(t, ctx)?;
            }
        }
        if !ctx.static_ctx.xpath31 {
            return coerce::cast(seq, item, ty.optional, ctx);
        }
        return cast_item(seq, item, ty.optional, ctx);
    }
    if let Some((name, _)) = library::record_type(&ty.name, ctx) {
        let name = QNameRef::Braced { uri: FN_NS.into(), local: name.into() };
        return coerce::cast(seq, &ItemType::Atomic(name), ty.optional, ctx);
    }
    let qn = ctx.static_ctx.resolve_element_name(&ty.name)?;
    if qn.as_name().uri() == XS_NS {
        match (qn.as_name().local_name(), seq.len()) {
            ("error", 0) if ty.optional => return Ok(Sequence::empty()),
            ("error", n) => {
                return Err(Error::new(
                    if n == 1 {
                        ErrorCode::Forg0001
                    } else {
                        ErrorCode::Xpty0004
                    },
                    "nothing is an xs:error",
                ));
            }
            ("dateTimeStamp", _) => {
                let optional = ty.optional;
                let ty = ItemType::Atomic(QNameRef::Braced {
                    uri: XS_NS.into(),
                    local: "dateTime".into(),
                });
                let v = coerce::cast(seq, &ty, optional, ctx)?;
                return match v.first() {
                    Some(Item::Atomic(Atomic::DateTime(d)))
                        if d.tz_minutes.is_none() =>
                    {
                        Err(Error::new(
                            ErrorCode::Forg0001,
                            "expected a time zone",
                        ))
                    }
                    _ => Ok(v),
                };
            }
            _ => {}
        }
    }
    if qn.as_name().uri() != XS_NS {
        if let Some(schema) = ctx.static_ctx.schema.as_deref() {
            if let Some(res) = cast_user_simple_type(
                schema,
                qn.as_name().uri(),
                qn.as_name().local_name(),
                seq,
                ty.optional,
                ctx,
            ) {
                return res;
            }
        }
        return Err(Error::new(
            ErrorCode::Xpst0051,
            format!("unknown cast target type {}", qn.as_name().local_name()),
        ));
    }
    if !(cast::constructor(qn.as_name().local_name())
        || matches!(qn.as_name().local_name(), "NOTATION" | "anyAtomicType"))
    {
        return Err(Error::new(
            ErrorCode::Xpst0051,
            format!("unknown cast target type {}", qn.as_name().local_name()),
        ));
    }
    if matches!(qn.as_name().local_name(), "NOTATION" | "anyAtomicType") {
        return Err(Error::new(ErrorCode::Xpst0080, "invalid cast target"));
    }
    if seq.is_empty() {
        if ty.optional {
            return Ok(Sequence::empty());
        }
        return Err(Error::new(
            ErrorCode::Xpty0004,
            "empty sequence cannot be cast to non-optional type",
        ));
    }
    eval_xs_cast(qn.as_name().local_name(), core::slice::from_ref(seq), ctx)
}

fn validate_cast_item(
    item: &ItemType,
    ctx: &DynamicContext<'_, '_>,
) -> Result<()> {
    match item {
        ItemType::Atomic(name) => {
            let qn = ctx.static_ctx.resolve_element_name(name)?;
            if qn.as_name().uri() == XS_NS
                && matches!(
                    qn.as_name().local_name(),
                    "NOTATION" | "anyAtomicType"
                )
            {
                return Err(Error::new(
                    ErrorCode::Xpst0080,
                    "invalid cast target",
                ));
            }
            Ok(())
        }
        ItemType::Choice(types) => {
            for t in types {
                validate_cast_item(t, ctx)?;
            }
            Ok(())
        }
        ItemType::Enum(_) => Ok(()),
        _ => Err(Error::new(ErrorCode::Xpst0080, "invalid cast target")),
    }
}

/// Casts to an XPath 4.0 item type: a choice, in the order given, an
/// enumeration, or a type the coercion rules convert to.
fn cast_item(
    seq: &Sequence,
    item: &ItemType,
    optional: bool,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    if let ItemType::Atomic(name) = item {
        let ty = SingleType { name: name.clone(), item: None, optional };
        return eval_cast_single(seq, &ty, ctx);
    }
    if let ItemType::Choice(types) = item {
        for t in types {
            validate_cast_item(t, ctx)?;
        }
    }
    if optional && seq.is_empty() {
        return Ok(Sequence::empty());
    }
    if let ItemType::Choice(types) = item {
        if let Some(item @ Item::Atomic(_)) = seq.first() {
            for t in types {
                if seq.len() == 1 && matches_item_type(item, t, ctx)? {
                    return Ok(seq.clone());
                }
            }
        }
        return types
            .iter()
            .find_map(|t| cast_item(seq, t, false, ctx).ok())
            .ok_or_else(|| {
                Error::new(ErrorCode::Forg0001, "no choice accepts the value")
            });
    }
    let one = |item: ItemType| SequenceType::Items {
        item,
        occurrence: Occurrence::One,
    };
    if matches!(item, ItemType::Enum(_)) {
        let text = Atomic::string(&single_atomic(seq, ctx)?.to_xpath_string());
        let text = Sequence::from(text);
        return if matches_sequence_type(&text, &one(item.clone()), ctx)? {
            Ok(text)
        } else {
            Err(Error::new(ErrorCode::Forg0001, "not in the enumeration"))
        };
    }
    function_conversion(seq, Some(&one(item.clone())), ctx)
}

/// The topmost ancestor of `node`: a document node, or the top of a
/// tree without one.
fn root_node(node: &Node, ctx: &DynamicContext<'_, '_>) -> Result<Node> {
    let doc = node.doc_id();
    let view = ctx.view(doc)?;
    let mut top = match node {
        Node::Dom { id, .. } => *id,
        Node::Namespace(ns) => ns.parent(),
    };
    while let Some(p) = view.parent(top) {
        top = p;
    }
    Ok(Node::dom(doc, top))
}

// Prefix resolution is static, including in branches never evaluated.
pub(crate) fn validate_names(expr: &Expr, ctx: &StaticContext) -> Result<()> {
    let name = |q: &QNameRef| -> Result<()> {
        if let QNameRef::Prefixed { prefix: Some(p), .. } = q {
            if ctx.namespace_uri(p).is_none() {
                return Err(Error::new(
                    ErrorCode::Xpst0081,
                    format!("unbound prefix '{p}'"),
                ));
            }
        }
        Ok(())
    };
    let visit = |e: &Expr| validate_names(e, ctx);
    match expr {
        Expr::Literal(_) | Expr::ContextItem | Expr::Root => Ok(()),
        // The XQuery parser resolves names itself.
        #[cfg(feature = "xquery")]
        Expr::XQuery(_) => Ok(()),
        Expr::VarRef(q)
        | Expr::QName(q)
        | Expr::NamedFunctionRef { name: q, .. } => name(q),
        Expr::ForEach { input, body, name: n, value, position, .. } => {
            let mut seen = Vec::new();
            for q in [n, value, position].into_iter().flatten() {
                name(q)?;
                let q = ctx.resolve_var_name(q)?;
                if seen.contains(&q) {
                    return Err(Error::new(
                        ErrorCode::Xqst0089,
                        "a variable is bound twice",
                    ));
                }
                seen.push(q);
            }
            visit(input)?;
            visit(body)
        }
        Expr::FunctionCall { name: q, args }
        | Expr::Arrow { name: q, args, .. } => {
            if let Expr::Arrow { base, .. } = expr {
                visit(base)?;
            }
            name(q)?;
            args.iter().try_for_each(visit)
        }
        Expr::Step(step) => {
            validate_node_test(&step.test, ctx)?;
            step.predicates.iter().try_for_each(visit)
        }
        Expr::Binary { left, right, .. }
        | Expr::Path { base: left, step: right } => {
            visit(left)?;
            visit(right)
        }
        Expr::Filter { base, predicates } => {
            visit(base)?;
            predicates.iter().try_for_each(visit)
        }
        Expr::MapConstructor(entries) => entries
            .iter()
            .flat_map(|(k, v)| core::iter::once(k).chain(v))
            .try_for_each(visit),
        Expr::Namespaces { bindings, body } => {
            validate_names(body, &ctx.redeclare(bindings))
        }
        Expr::Argument { .. }
        | Expr::Pipeline { .. }
        | Expr::ButWith { .. }
        | Expr::MethodCall { .. }
        | Expr::DynamicStep { .. }
        | Expr::Construct { .. } => {
            expr.parts().into_iter().try_for_each(visit)
        }
        Expr::Sequence(items) | Expr::ArrayConstructor { items, .. } => {
            items.iter().try_for_each(visit)
        }
        Expr::Lookup { key, .. } | Expr::UnaryLookup(key) => {
            if let Expr::Lookup { base, .. } = expr {
                visit(base)?;
            }
            if let LookupKey::Expr(e) = key {
                visit(e)?;
            }
            Ok(())
        }
        Expr::Unary { expr, .. } => visit(expr),
        Expr::If { cond, then_branch, else_branch } => {
            visit(cond)?;
            visit(then_branch)?;
            visit(else_branch)
        }
        Expr::Let { bindings, body }
        | Expr::For { bindings, body }
        | Expr::Quantified { bindings, satisfies: body, .. } => {
            for (q, value) in bindings {
                name(q)?;
                visit(value)?;
            }
            visit(body)
        }
        Expr::InstanceOf { expr, ty }
        | Expr::Convert { expr, ty }
        | Expr::TreatAs { expr, ty } => {
            validate_type(ty, ctx)?;
            visit(expr)
        }
        Expr::CastableAs { expr, ty } | Expr::CastAs { expr, ty } => {
            match &ty.item {
                Some(item) => coerce::validate_target(item, ctx)?,
                None => name(&ty.name)?,
            }
            visit(expr)
        }
        Expr::InlineFunction { params, ret, body } => {
            for (q, ty) in params {
                name(q)?;
                if let Some(t) = ty {
                    validate_type(t, ctx)?;
                }
            }
            if let Some(t) = ret {
                validate_type(t, ctx)?;
            }
            visit(body)
        }
        Expr::DynamicCall { callee, args } => {
            visit(callee)?;
            args.iter().flatten().try_for_each(visit)
        }
    }
}

pub(crate) fn validate_node_test(
    test: &NodeTest,
    ctx: &StaticContext,
) -> Result<()> {
    let name = match test {
        NodeTest::Name(n)
        | NodeTest::Element(Some(n))
        | NodeTest::Attribute(Some(n)) => n,
        NodeTest::SchemaElement(q) => {
            let name = ctx.resolve_element_name(q)?;
            let n = name.as_name();
            let ok = ctx
                .schema
                .as_deref()
                .and_then(|s| s.global_element(n.uri(), n.local_name()))
                .is_some();
            if !ok {
                return Err(Error::new(
                    ErrorCode::Xpst0008,
                    format!("no schema declaration for {}", q.local()),
                ));
            }
            return Ok(());
        }
        NodeTest::SchemaAttribute(q) => {
            let name = ctx.resolve_element_name(q)?;
            let n = name.as_name();
            let ok = ctx
                .schema
                .as_deref()
                .and_then(|s| s.global_attribute(n.uri(), n.local_name()))
                .is_some();
            if !ok {
                return Err(Error::new(
                    ErrorCode::Xpst0008,
                    format!("no schema declaration for {}", q.local()),
                ));
            }
            return Ok(());
        }
        NodeTest::Typed { test, type_name, .. } => {
            let name = ctx.resolve_element_name(type_name)?;
            let q = name.as_name();
            let builtin = q.uri() == XS_NS
                && (cast::constructor(q.local_name())
                    || matches!(
                        q.local_name(),
                        "anyType"
                            | "anySimpleType"
                            | "untyped"
                            | "anyAtomicType"
                            | "NOTATION"
                    ));
            let in_schema = ctx
                .schema
                .as_deref()
                .is_some_and(|s| s.has_type(q.uri(), q.local_name()));
            if !builtin && !in_schema {
                return Err(Error::new(
                    ErrorCode::Xpst0008,
                    "unknown schema type",
                ));
            }
            return validate_node_test(test, ctx);
        }
        NodeTest::Document(Some(t)) => {
            return validate_node_test(t, ctx);
        }
        NodeTest::Choice(tests) => {
            return tests.iter().try_for_each(|t| validate_node_test(t, ctx));
        }
        _ => return Ok(()),
    };
    match name {
        NameTest::Name(q) => {
            ctx.resolve_element_name(q)?;
        }
        NameTest::PrefixWildcard(p) if ctx.namespace_uri(p).is_none() => {
            return Err(Error::new(
                ErrorCode::Xpst0081,
                format!("unbound prefix '{p}'"),
            ));
        }
        _ => {}
    }
    Ok(())
}

/// Whether `local` names a built-in atomic type.
#[cfg(feature = "xslt")]
pub(crate) fn atomic_type_named(local: &str) -> bool {
    cast::constructor(local) || matches!(local, "anyAtomicType" | "NOTATION")
}

/// Whether `st` is a generalized atomic type (XPath 3.1/4.0 §2.5.4):
/// atomic, or a pure union whose members are generalized atomic types.
/// List types, unions containing lists, and restrictions of unions are
/// not generalized atomic types.
fn is_generalized_atomic(
    s: &exi::grammar::GrammarSet,
    st: exi::grammar::informed::SimpleTypeId,
    depth: usize,
) -> bool {
    if depth > 32 {
        return false;
    }
    if s.simple_list_item(st).is_some() {
        return false;
    }
    let members = s.simple_union_members(st);
    if !members.is_empty() {
        return members
            .iter()
            .all(|&m| is_generalized_atomic(s, m, depth + 1));
    }
    let mut cur = s.simple_base(st);
    for _ in 0..32 {
        let Some(base) = cur else { break };
        if s.simple_list_item(base).is_some()
            || !s.simple_union_members(base).is_empty()
        {
            return false;
        }
        cur = s.simple_base(base);
    }
    true
}

fn validate_atomic_type(q: &QNameRef, ctx: &StaticContext) -> Result<()> {
    if ctx.item_type(q).is_some() {
        return Ok(());
    }
    let name = ctx.resolve_element_name(q)?;
    let local = name.as_name().local_name();
    if !ctx.xpath31 && library::is_record(name.as_name().uri(), local) {
        return Ok(());
    }
    if name.as_name().uri() == XS_NS
        && !matches!(local, "NMTOKENS" | "IDREFS" | "ENTITIES")
        && (cast::constructor(local)
            || matches!(local, "anyAtomicType" | "NOTATION"))
    {
        return Ok(());
    }
    if let Some(s) = ctx.schema.as_deref() {
        if let Some(st) = s.simple_type_id(name.as_name().uri(), local) {
            if is_generalized_atomic(s, st, 0) {
                return Ok(());
            }
        }
    }
    Err(Error::new(
        ErrorCode::Xpst0051,
        format!("unknown atomic type {local}"),
    ))
}

fn is_atomic_key_type(item: &ItemType, ctx: &StaticContext) -> bool {
    match item {
        ItemType::Enum(_) => true,
        ItemType::Choice(types) => {
            types.iter().all(|t| is_atomic_key_type(t, ctx))
        }
        ItemType::Atomic(q) => match ctx.type_named(q) {
            Some(named) if named.labeled => false,
            Some(named) => is_atomic_key_type(&named.ty, ctx),
            None => true,
        },
        _ => false,
    }
}

pub(crate) fn validate_type(
    ty: &SequenceType,
    ctx: &StaticContext,
) -> Result<()> {
    let SequenceType::Items { item, .. } = ty else { return Ok(()) };
    validate_item_type(item, ctx)
}

pub(crate) fn validate_item_type(
    item: &ItemType,
    ctx: &StaticContext,
) -> Result<()> {
    match item {
        ItemType::Atomic(q) => validate_atomic_type(q, ctx),
        ItemType::Node(t) => validate_node_test(t, ctx),
        ItemType::Map { key, value } => {
            validate_item_type(key, ctx)?;
            if !is_atomic_key_type(key, ctx) {
                return Err(Error::new(
                    ErrorCode::Xpst0152,
                    "map key type must be atomic",
                ));
            }
            validate_type(value, ctx)
        }
        ItemType::Array(member) => validate_type(member, ctx),
        ItemType::Record { fields, .. } => {
            fields.iter().try_for_each(|f| validate_type(&f.ty, ctx))
        }
        ItemType::Choice(types) => {
            types.iter().try_for_each(|t| validate_item_type(t, ctx))
        }
        ItemType::Function { params, ret } => {
            for p in params {
                validate_type(p, ctx)?;
            }
            validate_type(ret, ctx)
        }
        _ => Ok(()),
    }
}

/// Gives the fields of a declared record type in `item` their initial
/// values (XSLT 4.0 §5.4.2.1), and puts them in order.
fn fill_record<'g>(
    item: &Item,
    named: &NamedType,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Item> {
    let (Item::Map(map), ItemType::Record { fields, .. }) = (item, &named.ty)
    else {
        return Ok(item.clone());
    };
    let mut out = XdmMap::new();
    for field in fields {
        let key = Atomic::string(&field.name);
        let init = named.fields.iter().find(|(n, ..)| *n == field.name);
        match (map.get(&key), init) {
            (Some(_), Some((_, init, true))) if map.label().is_some() => {
                out.insert(
                    key,
                    eval_expr(init, &record_scope(named, ctx), host)?,
                );
            }
            (Some(_), Some((.., true))) => {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    format!("the field {} is fixed", field.name),
                ));
            }
            (Some(v), _) => {
                out.insert(key, v.clone());
            }
            (None, Some((_, init, _))) => {
                out.insert(
                    key,
                    eval_expr(init, &record_scope(named, ctx), host)?,
                );
            }
            (None, None) => {}
        }
    }
    for (key, v) in map.entries() {
        if out.get(key).is_none() {
            out.insert(key.clone(), v.clone());
        }
    }
    Ok(Item::from(out))
}

/// The context of the expressions in a record type's declaration.
fn record_scope<'d, 'g>(
    named: &NamedType,
    ctx: &DynamicContext<'d, 'g>,
) -> DynamicContext<'d, 'g> {
    let mut scope = ctx.without_focus();
    if let Some(sc) = &named.scope {
        let mut sc = sc.as_ref().clone();
        sc.item_types = ctx.static_ctx.item_types.clone();
        scope = scope.with_static(sc);
    }
    scope
}

fn check_record<'g>(
    item: &Item,
    named: &NamedType,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<()> {
    for check in &named.checks {
        let scope = record_scope(named, ctx).with_focus(item.clone(), 1, 1);
        if !eval_expr(check, &scope, host)?.effective_boolean_value()? {
            return Err(Error::new(
                ErrorCode::Xpdy0157,
                "the record does not satisfy its type",
            ));
        }
    }
    Ok(())
}

#[cfg(feature = "xquery")]
pub(crate) fn relabel_record<'g>(
    map: XdmMap,
    name: &OwnedName,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Item> {
    coerce::relabel(map, name, ctx, host)
}

#[cfg(feature = "xquery")]
pub(crate) fn cast_to_item_type(
    value: &Sequence,
    ty: &ItemType,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    coerce::cast(value, ty, true, ctx)
}

pub(crate) fn function_conversion(
    value: &Sequence,
    ty: Option<&SequenceType>,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    let Some(ty) = ty else { return Ok(value.clone()) };
    if !ctx.static_ctx.xpath31 {
        return coerce::sequence(value, ty, ctx);
    }
    if ctx.static_ctx.xpath31
        && matches!(ty, SequenceType::Items { item: ItemType::Array(_), .. })
    {
        return if matches_sequence_type(value, ty, ctx)? {
            Ok(value.clone())
        } else {
            Err(Error::new(ErrorCode::Xpty0004, "incompatible array type"))
        };
    }
    if let SequenceType::Items { item, occurrence } = ty {
        if let ItemType::Atomic(q) = item {
            if let Some(named) = ctx.static_ctx.type_named(q) {
                let ty = SequenceType::Items {
                    item: named.ty.clone(),
                    occurrence: *occurrence,
                };
                if !matches!(named.ty, ItemType::Record { .. }) {
                    return function_conversion(value, Some(&ty), ctx);
                }
                let filled = value
                    .iter()
                    .map(|item| fill_record(item, named, ctx, None))
                    .collect::<Result<Sequence>>()?;
                let out = function_conversion(&filled, Some(&ty), ctx)?;
                for item in out.iter() {
                    check_record(item, named, ctx, None)?;
                }
                return Ok(out);
            }
        }
        if let ItemType::Choice(types) = item {
            return convert_choice(value, types, ty, ctx);
        }
    }
    let converted = if let SequenceType::Items {
        item: ItemType::Function { params, ret },
        ..
    } = ty
    {
        let mut result = Sequence::empty();
        for target in value.iter() {
            if item_function_arity(target)? != params.len() {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    "function arity mismatch",
                ));
            }
            let f = XdmFunction::new(
                None,
                params.len(),
                Callable::Coerced {
                    target: target.clone(),
                    params: params.clone(),
                    ret: *ret.clone(),
                },
            );
            result.push(Item::Function(f));
        }
        result
    } else if let SequenceType::Items {
        item: ItemType::Record { fields, extensible },
        ..
    } = ty
    {
        let mut result = Sequence::empty();
        for item in value.iter() {
            let Item::Map(map) = item else {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    "expected a record",
                ));
            };
            let mut record = XdmMap::new();
            for (key, v) in map.entries() {
                let field = fields
                    .iter()
                    .find(|f| key.same_key(&Atomic::string(&f.name)));
                if field.is_none() && !extensible {
                    return Err(Error::new(
                        ErrorCode::Xpty0004,
                        "unknown record field",
                    ));
                }
                let ty = field.map(|f| &f.ty);
                record.insert(key.clone(), function_conversion(v, ty, ctx)?);
            }
            for field in fields.iter().filter(|f| !f.optional) {
                let key = Atomic::string(&field.name);
                if record.get(&key).is_none() {
                    let empty = Sequence::empty();
                    let value =
                        function_conversion(&empty, Some(&field.ty), ctx)?;
                    record.insert(key, value);
                }
            }
            result.push(Item::from(record));
        }
        result
    } else if let SequenceType::Items {
        item: ItemType::Array(member), ..
    } = ty
    {
        let mut result = Sequence::empty();
        for item in value.iter() {
            let Item::Array(array) = item else {
                return Err(Error::new(ErrorCode::Xpty0004, "expected array"));
            };
            let members = array
                .members()
                .iter()
                .map(|v| function_conversion(v, Some(member), ctx))
                .collect::<Result<Vec<_>>>()?;
            result.push(Item::from(XdmArray::from_members(members)));
        }
        result
    } else if let SequenceType::Items {
        item: ItemType::AnyMap | ItemType::Map { .. } | ItemType::AnyArray,
        ..
    } = ty
    {
        value.clone()
    } else if let SequenceType::Items { item: ItemType::Enum(_), .. } = ty {
        ctx.docs
            .atomize_sequence(value, ctx.atomization)?
            .into_iter()
            .map(|a| match a {
                Atomic::UntypedAtomic(s) | Atomic::AnyUri(s) => {
                    Item::from(Atomic::String(s))
                }
                a => Item::from(a),
            })
            .collect()
    } else if let SequenceType::Items { item: ItemType::Atomic(q), .. } = ty {
        let local = q.local();
        let mut result = Sequence::empty();
        for a in ctx.docs.atomize_sequence(value, ctx.atomization)? {
            let atom = match a {
                Atomic::UntypedAtomic(_)
                    if matches!(local, "QName" | "NOTATION") =>
                {
                    return Err(Error::new(
                        ErrorCode::Xpty0117,
                        "xs:untypedAtomic does not convert to a \
                         namespace-sensitive type",
                    ));
                }
                Atomic::UntypedAtomic(_)
                    if !matches!(local, "anyAtomicType" | "untypedAtomic") =>
                {
                    cast::convert(a, local, ctx)?
                }
                Atomic::AnyUri(s) if local == "string" => Atomic::String(s),
                Atomic::Integer(_) | Atomic::Decimal(_)
                    if matches!(local, "double" | "float") =>
                {
                    cast::convert(a, local, ctx)?
                }
                Atomic::Double(_)
                    if local == "float" && !ctx.static_ctx.xpath31 =>
                {
                    cast::convert(a, local, ctx)?
                }
                Atomic::Integer(_)
                    if !ctx.static_ctx.xpath31
                        && !matches_atomic_type(&a, XS_NS, local)
                        && signatures::atomic_subtype(local, "integer") =>
                {
                    cast::convert(a, local, ctx)?
                }
                Atomic::Float(_) if local == "double" => {
                    cast::convert(a, local, ctx)?
                }
                _ => a,
            };
            result.push(Item::from(atom));
        }
        result
    } else {
        value.clone()
    };
    if matches_sequence_type(&converted, ty, ctx)? {
        Ok(converted)
    } else {
        Err(Error::new(
            ErrorCode::Xpty0004,
            match ty {
                SequenceType::Empty => "expected no items".into(),
                SequenceType::Items { item, .. } => format!(
                    "expected {}, got {} items",
                    coerce::describe(item),
                    converted.len()
                ),
            },
        ))
    }
}

/// Converts to a choice type. An item of one of the types is kept.
/// Any other is converted to the first type that takes it.
fn convert_choice(
    value: &Sequence,
    types: &[ItemType],
    ty: &SequenceType,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    let mut out = Sequence::empty();
    for item in value.iter() {
        let mut kept = false;
        for t in types {
            kept = kept || matches_item_type(item, t, ctx)?;
        }
        if kept {
            out.push(item.clone());
            continue;
        }
        let one = Sequence::one(item.clone());
        let converted = types.iter().find_map(|t| {
            let ty = SequenceType::Items {
                item: t.clone(),
                occurrence: Occurrence::ZeroOrMore,
            };
            function_conversion(&one, Some(&ty), ctx).ok()
        });
        out = out.concat(converted.ok_or_else(|| {
            Error::new(ErrorCode::Xpty0004, "no choice accepts the value")
        })?);
    }
    if matches_sequence_type(&out, ty, ctx)? {
        Ok(out)
    } else {
        Err(Error::new(ErrorCode::Xpty0004, "wrong number of items"))
    }
}

pub(crate) fn matches_sequence_type(
    seq: &Sequence,
    ty: &SequenceType,
    ctx: &DynamicContext<'_, '_>,
) -> Result<bool> {
    match ty {
        SequenceType::Empty => Ok(seq.is_empty()),
        SequenceType::Items { item, occurrence } => {
            let count = seq.len();
            let count_ok = match occurrence {
                Occurrence::One => count == 1,
                Occurrence::ZeroOrOne => count <= 1,
                Occurrence::ZeroOrMore => true,
                Occurrence::OneOrMore => count >= 1,
            };
            if !count_ok {
                return Ok(false);
            }
            for it in seq.iter() {
                if !matches_item_type(it, item, ctx)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
    }
}

pub(crate) fn matches_item_type(
    it: &Item,
    ty: &ItemType,
    ctx: &DynamicContext<'_, '_>,
) -> Result<bool> {
    match ty {
        ItemType::AnyItem => Ok(true),
        ItemType::Node(nt) => {
            if let Item::JNode(n) = it {
                return jnode::matches(nt, n, ctx);
            }
            let Item::Node(n) = it else {
                return Ok(false);
            };
            let view = ctx.view(n.doc_id())?;
            Ok(match_node_test(Axis::Child, nt, n, &view, &ctx.static_ctx))
        }
        ItemType::Choice(types) => {
            for t in types {
                if matches_item_type(it, t, ctx)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        ItemType::Enum(values) => Ok(matches!(
            it,
            Item::Atomic(a @ (Atomic::String(_) | Atomic::DerivedString(..)))
                if values.iter().any(|v| **v == *a.to_xpath_string())
        )),
        ItemType::Atomic(q) => {
            if let Some(named) = ctx.static_ctx.type_named(q) {
                if named.labeled {
                    let Item::Map(m) = it else { return Ok(false) };
                    let Some(label) = m.label() else { return Ok(false) };
                    if named.id != 0 {
                        if m.label_id() == named.id {
                            return Ok(true);
                        }
                        if m.label_id() != 0 {
                            let child = ctx
                                .static_ctx
                                .item_types
                                .iter()
                                .find(|t| t.id == m.label_id());
                            return Ok(child.is_some_and(|c| {
                                c.parents.iter().any(|p| {
                                    p.as_name() == named.name.as_name()
                                })
                            }));
                        }
                        return Ok(false);
                    }
                    return Ok(label.as_name() == named.name.as_name());
                }
                return matches_item_type(it, &named.ty, ctx);
            }
            if let Item::Map(m) = it {
                let Some(label) = m.label() else { return Ok(false) };
                let qn = ctx.static_ctx.resolve_element_name(q)?;
                return Ok(label.as_name() == qn.as_name());
            }
            let Item::Atomic(a) = it else {
                return Ok(false);
            };
            let qn = ctx.static_ctx.resolve_element_name(q)?;
            Ok(matches_atomic_type_with(
                a,
                qn.as_name().uri(),
                qn.as_name().local_name(),
                ctx.static_ctx.schema.as_deref(),
            ))
        }
        ItemType::AnyFunction => {
            Ok(matches!(it, Item::Function(_) | Item::Map(_) | Item::Array(_)))
        }
        ItemType::Function { params, ret } => {
            signatures::matches(it, params, ret, ctx)
        }
        ItemType::Record { fields, extensible } => {
            let Item::Map(m) = it else {
                return Ok(false);
            };
            let mut found = 0;
            for field in fields {
                match m.get(&Atomic::string(&field.name)) {
                    Some(v) => {
                        found += 1;
                        if !matches_sequence_type(v, &field.ty, ctx)? {
                            return Ok(false);
                        }
                    }
                    None if field.optional => {}
                    None => return Ok(false),
                }
            }
            Ok(*extensible || found == m.len())
        }
        ItemType::AnyMap => Ok(matches!(it, Item::Map(_))),
        ItemType::AnyRecord => {
            Ok(matches!(it, Item::Map(m) if m.label().is_some()))
        }
        ItemType::Map { key, value } => {
            let Item::Map(m) = it else {
                return Ok(false);
            };
            for (k, v) in m.entries() {
                if !matches_item_type(&k.clone().into(), key, ctx)? {
                    return Ok(false);
                }
                if !matches_sequence_type(v, value, ctx)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        ItemType::AnyArray => Ok(matches!(it, Item::Array(_))),
        ItemType::Array(member_ty) => {
            let Item::Array(a) = it else {
                return Ok(false);
            };
            for m in a.members() {
                if !matches_sequence_type(m, member_ty, ctx)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
    }
}

fn matches_atomic_type(atom: &Atomic, uri: &str, local: &str) -> bool {
    matches_atomic_type_with(atom, uri, local, None)
}

fn matches_atomic_type_with(
    atom: &Atomic,
    uri: &str,
    local: &str,
    schema: Option<&exi::grammar::GrammarSet>,
) -> bool {
    if uri != XS_NS {
        let Some(s) = schema else { return false };
        let Some(st) = s.simple_type_id(uri, local) else {
            return false;
        };
        if s.check_simple_value(st, &atom.to_xpath_string()).is_err() {
            return false;
        }
        let actual = atom.atomic_type().local_name();
        let members = s.simple_union_members(st);
        if !members.is_empty() {
            return members.iter().any(|&m| {
                if let Some(n) = s.simple_name(m) {
                    let q = n.as_name();
                    if q.uri() == XS_NS {
                        return signatures::atomic_subtype(
                            actual,
                            q.local_name(),
                        );
                    }
                    return matches_atomic_type_with(
                        atom,
                        q.uri(),
                        q.local_name(),
                        schema,
                    );
                }
                true
            });
        }
        let mut cur = s.simple_base(st);
        for _ in 0..32 {
            let Some(id) = cur else { break };
            if let Some(n) = s.simple_name(id) {
                let q = n.as_name();
                if q.uri() == XS_NS {
                    return signatures::atomic_subtype(actual, q.local_name());
                }
            }
            cur = s.simple_base(id);
        }
        return true;
    }
    if local == "dateTimeStamp" {
        return matches!(atom, Atomic::DateTime(dt)
            if dt.kind == DateTimeKind::DateTime && dt.tz_minutes.is_some());
    }
    signatures::atomic_subtype(atom.atomic_type().local_name(), local)
}

fn eval_lookup<'g>(
    seq: &Sequence,
    key: &LookupKey,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    let mut out = Sequence::empty();
    for item in seq.iter() {
        match item {
            Item::JNode(n) => {
                out = out.concat(eval_lookup(n.value(), key, ctx, host)?);
            }
            Item::Map(m) if m.label().is_some() => {
                let keys = match key {
                    LookupKey::Name(n) => vec![Atomic::string(n)],
                    LookupKey::Integer(i) => vec![Atomic::integer(*i)],
                    LookupKey::Wildcard => {
                        m.entries().iter().map(|(k, _)| k.clone()).collect()
                    }
                    LookupKey::Expr(e) => {
                        let ks = eval_expr(e, ctx, host)?;
                        ctx.docs.atomize_sequence(&ks, ctx.atomization)?
                    }
                };
                for key in keys {
                    let value = m.get(&key).ok_or_else(|| {
                        Error::new(
                            ErrorCode::Xpty0004,
                            format!("no field {}", key.to_xpath_string()),
                        )
                    })?;
                    out = out.concat(value.clone());
                }
            }
            Item::Map(m) => match key {
                LookupKey::Name(n) => {
                    if let Some(v) = m.get(&Atomic::string(n)) {
                        out = out.concat(v.clone());
                    }
                }
                LookupKey::Integer(i) => {
                    if let Some(v) = m.get(&Atomic::integer(*i)) {
                        out = out.concat(v.clone());
                    }
                }
                LookupKey::Wildcard => {
                    for (_, v) in m.entries() {
                        out = out.concat(v.clone());
                    }
                }
                LookupKey::Expr(e) => {
                    let ks = eval_expr(e, ctx, host)?;
                    for a in ctx.docs.atomize_sequence(&ks, ctx.atomization)? {
                        if let Some(v) = m.get(&a) {
                            out = out.concat(v.clone());
                        }
                    }
                }
            },
            Item::Array(arr) => match key {
                LookupKey::Integer(i) => {
                    out = out.concat(array_get_1based(arr, *i)?);
                }
                LookupKey::Wildcard => {
                    for mem in arr.members() {
                        out = out.concat(mem.clone());
                    }
                }
                LookupKey::Expr(e) => {
                    let ks = eval_expr(e, ctx, host)?;
                    for a in ctx.docs.atomize_sequence(&ks, ctx.atomization)? {
                        let idx = array_index(a, ctx)?;
                        out = out.concat(array_get_1based(arr, idx)?);
                    }
                }
                LookupKey::Name(_) => {
                    return Err(Error::new(
                        ErrorCode::Xpty0004,
                        "cannot look up NCName key in an array",
                    ));
                }
            },
            _ => {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    "lookup '?' requires a map or array",
                ));
            }
        }
    }
    Ok(out)
}

fn integer_argument(
    atom: Atomic,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Integer> {
    let atom = if matches!(atom, Atomic::UntypedAtomic(_)) {
        cast::convert(atom, "integer", ctx)?
    } else {
        atom
    };
    match atom {
        Atomic::Integer(i) => Ok(i),
        // Coercion takes a whole number of another type (XPath 4.0
        // §3.4.2).
        a if !ctx.static_ctx.xpath31 && a.atomic_type().is_numeric() => {
            let whole = cast::convert(a.clone(), "integer", ctx)?;
            let same = library::total_order(
                &a,
                &whole,
                &collation::Collation::Codepoint,
            )?;
            match whole {
                Atomic::Integer(i) if same.is_eq() => Ok(i),
                _ => {
                    Err(Error::new(ErrorCode::Xpty0004, "not a whole number"))
                }
            }
        }
        _ => Err(Error::new(ErrorCode::Xpty0004, "expected an integer")),
    }
}

fn array_index(atom: Atomic, ctx: &DynamicContext<'_, '_>) -> Result<i64> {
    integer_argument(atom, ctx)?.as_i64().ok_or_else(|| {
        Error::new(ErrorCode::Foay0001, "array index out of bounds")
    })
}

fn array_get_1based(arr: &XdmArray, index: i64) -> Result<Sequence> {
    if index < 1 || (index as usize) > arr.len() {
        return Err(Error::new(
            ErrorCode::Foay0001,
            format!("array index {index} out of bounds (size {})", arr.len()),
        ));
    }
    Ok(arr.get((index - 1) as usize).cloned().unwrap_or_default())
}

fn eval_for<'g>(
    bindings: &[(QNameRef, Expr)],
    body: &Expr,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    if bindings.is_empty() {
        return eval_expr(body, ctx, host);
    }
    let (name, seq_expr) = &bindings[0];
    let qn = ctx.static_ctx.resolve_var_name(name)?;
    let mut out = Sequence::empty();
    let mut inner = ctx.clone();
    ranges::each(seq_expr, false, ctx, host, &mut |item| {
        inner.vars = ctx.vars.clone();
        inner.bind_var(qn.clone(), item);
        let value = eval_for(&bindings[1..], body, &inner, host)?;
        out = core::mem::take(&mut out).concat(value);
        Ok(true)
    })?;
    Ok(out)
}

fn eval_quantified<'g>(
    every: bool,
    bindings: &[(QNameRef, Expr)],
    satisfies: &Expr,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<bool> {
    if bindings.is_empty() {
        return eval_expr(satisfies, ctx, host)?.effective_boolean_value();
    }
    let (name, seq_expr) = &bindings[0];
    let qn = ctx.static_ctx.resolve_var_name(name)?;
    let mut answer = every;
    let mut inner = ctx.clone();
    ranges::each(seq_expr, true, ctx, host, &mut |item| {
        inner.vars = ctx.vars.clone();
        inner.bind_var(qn.clone(), item);
        answer =
            eval_quantified(every, &bindings[1..], satisfies, &inner, host)?;
        Ok(answer == every)
    })?;
    Ok(answer)
}

fn resolve_axis_name<'a>(
    sc: &'a StaticContext,
    axis: Axis,
    q: &'a QNameRef,
) -> Result<exi::Name<'a>> {
    sc.expanded_name(
        q,
        if axis == Axis::Attribute {
            ""
        } else {
            sc.default_element_namespace()
        },
    )
}

// A simple name step needs no per-item focus. Global names belong
// to a string pool, so refresh the ID on document changes.
fn named_path(
    base_seq: &Sequence,
    axis: Axis,
    q: &QNameRef,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    let name = resolve_axis_name(&ctx.static_ctx, axis, q)?;
    let mut nodes = Vec::new();
    let mut last_doc = None;
    let mut wanted = None;
    for item in base_seq.iter() {
        let Item::Node(node) = item else {
            return Err(not_a_node(ctx));
        };
        let Node::Dom { doc, id } = node else { continue };
        let view = ctx.view(*doc)?;
        let d = view.document();
        if !matches!(
            view.kind(*id),
            Some(XdmNodeKind::Element | XdmNodeKind::Document)
        ) {
            continue;
        }
        if axis == Axis::Attribute {
            if let Some(attr) = d.attribute_node(*id, name) {
                nodes.push(Node::dom(*doc, attr));
            }
            continue;
        }
        if last_doc != Some(*doc) {
            wanted = view.lookup_name(name.uri(), name.local_name());
            last_doc = Some(*doc);
        }
        if let Some(gid) = wanted {
            let first = d.first_element_child(view.child_container(*id));
            for child in
                core::iter::successors(first, |&n| d.next_element_sibling(n))
            {
                if view.global_name(child) == Some(gid) {
                    nodes.push(Node::dom(*doc, child));
                }
            }
        }
    }

    if base_seq.len() > 1 {
        sort_and_dedup_nodes(&mut nodes, ctx);
    }
    Ok(nodes.into_iter().map(Item::Node).collect())
}

fn eval_path<'g>(
    base: &Expr,
    step: &Expr,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    // Resolve a step even if the path has no input nodes.
    if let Expr::FunctionCall { name, args } = step {
        resolve_call(name, args.len(), ctx, host)?;
    }
    let base_seq = eval_expr(base, ctx, host)?;
    let len = base_seq.len();
    if !base_seq.iter().all(|i| matches!(i, Item::Node(_))) {
        return tree_path(&base_seq, step, ctx, host);
    }
    if let Expr::Step(Step {
        axis: axis @ (Axis::Child | Axis::Attribute),
        test: NodeTest::Name(NameTest::Name(q)),
        predicates,
    }) = step
    {
        if predicates.is_empty() && !ctx.static_ctx.any_namespace(q) {
            return named_path(&base_seq, *axis, q, ctx);
        }
    }
    // A single axis step already yields unique nodes in document
    // order, except that namespace bindings use declaration order.
    if let (Some(item @ Item::Node(_)), Expr::Step(axis)) =
        (base_seq.first(), step)
    {
        if len == 1 && axis.axis != Axis::Namespace {
            return eval_step(axis, &ctx.with_focus(item.clone(), 1, 1), host);
        }
    }
    let mut nodes: Vec<Node> = Vec::new();
    let mut values: Vec<Item> = Vec::new();
    let mut saw_nodes = false;
    let mut saw_values = false;
    let mut sub_ctx = ctx.clone();
    sub_ctx.size = len;
    sub_ctx.context_value = None;
    let mut saw_jnodes = false;
    for (idx, item) in base_seq.iter().enumerate() {
        sub_ctx.context_item = Some(item.clone());
        sub_ctx.position = idx + 1;
        let res = eval_expr(step, &sub_ctx, host)?;
        for r in res.iter() {
            match r {
                Item::Node(n) => {
                    saw_nodes = true;
                    nodes.push(n.clone());
                }
                Item::JNode(_) => {
                    saw_jnodes = true;
                    values.push(r.clone());
                }
                other => {
                    saw_values = true;
                    values.push(other.clone());
                }
            }
        }
    }
    let saw_nodes = saw_nodes || saw_jnodes;
    if saw_nodes && saw_values {
        return Err(Error::new(
            ErrorCode::Xpty0018,
            "path step cannot mix nodes and atomic values",
        ));
    }
    if saw_jnodes {
        values.extend(nodes.into_iter().map(Item::Node));
        Ok(jnode::sort(values, ctx))
    } else if saw_nodes {
        sort_and_dedup_nodes(&mut nodes, ctx);
        Ok(nodes.into_iter().map(Item::Node).collect())
    } else {
        Ok(values.into_iter().collect())
    }
}

fn eval_step<'g>(
    step: &Step,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    let node = match ctx.require_context_item()? {
        Item::Node(node) => node,
        item => {
            let origin =
                jnode::origin(item).filter(|_| !ctx.static_ctx.xpath31);
            let Some(Item::JNode(node)) = origin else {
                return Err(Error::new(
                    if ctx.static_ctx.xpath31 {
                        ErrorCode::Xpty0020
                    } else {
                        ErrorCode::Xpty0004
                    },
                    "axis requires a node",
                ));
            };
            return jnode::step(step, &node, ctx, host);
        }
    };
    if step.axis == Axis::Item {
        return Err(Error::new(
            ErrorCode::Xpty0004,
            "the item axis requires a JNode",
        ));
    }
    let view = ctx.view(node.doc_id())?;
    let sc = &ctx.static_ctx;
    let wanted = match (&step.test, step.axis) {
        (NodeTest::Name(NameTest::Name(q)), axis)
            if axis != Axis::Namespace
                && (axis == Axis::Attribute || !sc.any_namespace(q)) =>
        {
            let name = resolve_axis_name(sc, axis, q)?;
            let Some(gid) = view.lookup_name(name.uri(), name.local_name())
            else {
                return Ok(Sequence::empty());
            };
            Some(gid)
        }
        _ => None,
    };
    let matches = |n: &Node| {
        if let Some(gid) = wanted {
            let kind = if step.axis == Axis::Attribute {
                XdmNodeKind::Attribute
            } else {
                XdmNodeKind::Element
            };
            return n.as_dom().is_some_and(|(_, id)| {
                view.kind(id) == Some(kind)
                    && view.global_name(id) == Some(gid)
            });
        }
        match_node_test(step.axis, &step.test, n, &view, sc)
    };
    // Only a leading integer predicate selects a position before
    // any other predicate can change the focus.
    let (mut position, predicates) = match step.predicates.split_first() {
        Some((Expr::Literal(Atomic::Integer(n)), tail)) => {
            let Some(pos) = n.as_i64().and_then(|n| usize::try_from(n).ok())
            else {
                return Ok(Sequence::empty());
            };
            if pos == 0 {
                return Ok(Sequence::empty());
            }
            (Some(pos), tail)
        }
        _ => (None, step.predicates.as_slice()),
    };
    let mut seq = Sequence::empty();
    visit_axis(step.axis, node, &view, |candidate| {
        if !matches(&candidate) {
            return true;
        }
        if let Some(remaining) = &mut position {
            *remaining -= 1;
            if *remaining > 0 {
                return true;
            }
        }
        seq.push(Item::Node(candidate));
        position.is_none()
    });
    let filtered =
        apply_predicates(seq, predicates, step.axis.is_reverse(), ctx, host)?;
    if step.axis.is_reverse() && filtered.len() > 1 {
        // Predicates preserve proximity order.
        let mut items: Vec<_> = filtered.into_iter().collect();
        items.reverse();
        Ok(items.into_iter().collect())
    } else {
        Ok(filtered)
    }
}

/// The positions that a predicate's value selects, if it is a number
/// or, in XPath 4.0, several numbers.
fn places(value: &Sequence, ctx: &DynamicContext<'_, '_>) -> Option<Vec<f64>> {
    if value.is_empty() || value.len() > 1 && ctx.static_ctx.xpath31 {
        return None;
    }
    value
        .iter()
        .map(|item| match item {
            Item::Atomic(a) if a.atomic_type().is_numeric() => a.to_f64().ok(),
            _ => None,
        })
        .collect()
}

/// Whether an expression has the same value for every item. Only
/// common forms count.
fn is_constant(e: &Expr) -> bool {
    match e {
        Expr::Literal(_) | Expr::VarRef(_) => true,
        Expr::Binary { op, left, right } => {
            matches!(
                op,
                BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::To
            ) && is_constant(left)
                && is_constant(right)
        }
        Expr::Sequence(items) => items.iter().all(is_constant),
        _ => false,
    }
}

pub(crate) fn apply_predicates<'g>(
    mut seq: Sequence,
    predicates: &[Expr],
    _reverse: bool,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    for pred in predicates {
        if seq.len() > 1 && is_constant(pred) {
            let v = eval_expr(pred, ctx, host)?;
            seq = match places(&v, ctx) {
                Some(mut places) => {
                    places.sort_by(f64::total_cmp);
                    places.dedup();
                    places
                        .into_iter()
                        .filter(|n| *n >= 1.0 && n % 1.0 == 0.0)
                        .filter_map(|n| seq.get(n as usize - 1).cloned())
                        .collect()
                }
                None if v.effective_boolean_value()? => seq,
                None => Sequence::empty(),
            };
            continue;
        }
        let size = seq.len();
        let mut out = Sequence::empty();
        let mut pctx = ctx.clone();
        pctx.size = size;
        pctx.context_value = None;
        for (idx, item) in seq.iter().enumerate() {
            let pos = idx + 1;
            pctx.context_item = Some(item.clone());
            pctx.position = pos;
            let res = eval_expr(pred, &pctx, host)?;
            let keep = match places(&res, ctx) {
                Some(places) => places.contains(&(pos as f64)),
                None => res.effective_boolean_value()?,
            };
            if keep {
                out.push(item.clone());
            }
        }
        seq = out;
    }
    Ok(seq)
}

/// Whether XPath 3.1 or 4.0 has the function with this many arguments.
#[cfg(any(feature = "xslt", feature = "xquery"))]
pub(crate) fn function_available(uri: &str, local: &str, n: usize) -> bool {
    functions::available(uri, local, n) || library::available(uri, local, n)
}

// Visit in proximity order. A false return stops the walk.
fn visit_axis(
    axis: Axis,
    node: &Node,
    view: &TreeView<'_, '_>,
    mut visit: impl FnMut(Node) -> bool,
) {
    let doc = view.doc_id();
    if matches!(
        axis,
        Axis::SelfAxis
            | Axis::AncestorOrSelf
            | Axis::DescendantOrSelf
            | Axis::FollowingOrSelf
            | Axis::PrecedingOrSelf
            | Axis::FollowingSiblingOrSelf
            | Axis::PrecedingSiblingOrSelf
    ) && !visit(node.clone())
    {
        return;
    }
    let axis = match axis {
        Axis::FollowingOrSelf => Axis::Following,
        Axis::PrecedingOrSelf => Axis::Preceding,
        Axis::FollowingSiblingOrSelf => Axis::FollowingSibling,
        Axis::PrecedingSiblingOrSelf => Axis::PrecedingSibling,
        axis => axis,
    };
    let mut emit = |id| visit(Node::dom(doc, id));
    if matches!(axis, Axis::Parent | Axis::Ancestor | Axis::AncestorOrSelf) {
        let mut parent = match node {
            Node::Dom { id, .. } => view.parent(*id),
            Node::Namespace(ns) => (!view.is_holder()).then(|| ns.parent()),
        };
        while let Some(id) = parent {
            if !emit(id) || axis == Axis::Parent {
                break;
            }
            parent = view.parent(id);
        }
        return;
    }
    if matches!(axis, Axis::Following | Axis::Preceding) {
        // The children of an element follow its attributes and
        // namespaces, which have no siblings.
        let (start, attached) = match node {
            Node::Dom { id, .. }
                if view.kind(*id) == Some(XdmNodeKind::Attribute) =>
            {
                let Some(owner) = view.parent(*id) else { return };
                (owner, true)
            }
            Node::Dom { id, .. } => (*id, false),
            Node::Namespace(_) if view.is_holder() => return,
            Node::Namespace(ns) => (ns.parent(), true),
        };
        if attached
            && axis == Axis::Following
            && !view.walk(start, true).all(&mut emit)
        {
            return;
        }
        for ancestor in
            core::iter::once(start).chain(view.ancestor_iter(start))
        {
            for sib in view.siblings(ancestor, axis.is_reverse()) {
                let more = if axis == Axis::Preceding {
                    view.reverse_subtree(sib).all(&mut emit)
                } else {
                    emit(sib) && view.walk(sib, true).all(&mut emit)
                };
                if !more {
                    return;
                }
            }
        }
        return;
    }
    let Node::Dom { id, .. } = *node else { return };
    match axis {
        Axis::Child | Axis::Descendant | Axis::DescendantOrSelf => {
            view.walk(id, axis != Axis::Child).all(emit);
        }
        Axis::Attribute => {
            view.document().attributes(id).all(emit);
        }
        Axis::Namespace => {
            for ns in view.namespace_nodes(id) {
                if !visit(Node::Namespace(Box::new(ns))) {
                    break;
                }
            }
        }
        Axis::FollowingSibling | Axis::PrecedingSibling => {
            view.siblings(id, axis.is_reverse()).all(emit);
        }
        _ => {}
    }
}

pub(crate) fn match_node_test(
    axis: Axis,
    test: &NodeTest,
    node: &Node,
    view: &TreeView<'_, '_>,
    sc: &StaticContext,
) -> bool {
    match test {
        NodeTest::AnyNode | NodeTest::XNode => true,
        NodeTest::JNode { .. } => false,
        NodeTest::Choice(tests) => {
            tests.iter().any(|t| match_node_test(axis, t, node, view, sc))
        }
        NodeTest::SchemaElement(q) => {
            let Node::Dom { id, .. } = node else { return false };
            if view.kind(*id) != Some(XdmNodeKind::Element) {
                return false;
            }
            let Ok(name) = sc.resolve_element_name(q) else { return false };
            let head = name.as_name();
            let Some(schema) = sc.schema.as_deref() else { return false };
            let Some(n) = view.node_name(*id) else { return false };
            if !schema.substitutes(
                n.uri(),
                n.local_name(),
                head.uri(),
                head.local_name(),
            ) {
                return false;
            }
            // The rest is about the declaration of the node's own name,
            // not of the head of the substitution group.
            let Some(decl) = schema.global_element(n.uri(), n.local_name())
            else {
                return false;
            };
            if view.is_nilled(*id) && !decl.nillable {
                return false;
            }
            match decl.type_name {
                // A type without a name is known by its id only.
                None => match view.schema_type(*id) {
                    Some((set, crate::xdm::tree::SchemaType::Type(ty))) => {
                        !core::ptr::eq(&**set, schema)
                            || core::iter::successors(Some(ty), |t| {
                                schema.type_base(*t)
                            })
                            .take(256)
                            .any(|t| t == decl.ty)
                    }
                    _ => view.may_have_lost_type(*id),
                },
                Some(expected) => type_derives_from(
                    view.type_annotation(*id),
                    &expected,
                    true,
                    Some(schema),
                ),
            }
        }
        NodeTest::SchemaAttribute(q) => {
            let Node::Dom { id, .. } = node else { return false };
            if view.kind(*id) != Some(XdmNodeKind::Attribute) {
                return false;
            }
            let Ok(name) = sc.resolve_element_name(q) else { return false };
            let n = name.as_name();
            let Some(schema) = sc.schema.as_deref() else { return false };
            let Some((_, expected)) =
                schema.global_attribute(n.uri(), n.local_name())
            else {
                return false;
            };
            let matches_name = view.node_name(*id).is_some_and(|vn| {
                vn.uri() == n.uri() && vn.local_name() == n.local_name()
            });
            if !matches_name {
                return false;
            }
            match expected {
                None => true,
                Some(expected) => type_derives_from(
                    view.type_annotation(*id),
                    &expected,
                    false,
                    Some(schema),
                ),
            }
        }
        NodeTest::Text => {
            matches!(node, Node::Dom { id, .. } if view.kind(*id) == Some(XdmNodeKind::Text))
        }
        NodeTest::Comment => {
            matches!(node, Node::Dom { id, .. } if view.kind(*id) == Some(XdmNodeKind::Comment))
        }
        NodeTest::NamespaceNode => matches!(node, Node::Namespace(_)),
        NodeTest::ProcessingInstruction(target) => {
            let Node::Dom { id, .. } = node else {
                return false;
            };
            if view.kind(*id) != Some(XdmNodeKind::ProcessingInstruction) {
                return false;
            }
            match target {
                None => true,
                Some(t) => view
                    .node_name(*id)
                    .is_some_and(|n| n.local_name() == t.as_ref()),
            }
        }
        NodeTest::Document(inner) => {
            let Node::Dom { id, .. } = node else {
                return false;
            };
            if view.kind(*id) != Some(XdmNodeKind::Document) {
                return false;
            }
            match inner {
                None => true,
                Some(sub) => view.children(*id).into_iter().any(|c| {
                    view.kind(c) == Some(XdmNodeKind::Element)
                        && match_node_test(
                            Axis::Child,
                            sub,
                            &Node::dom(view.doc_id(), c),
                            view,
                            sc,
                        )
                }),
            }
        }
        NodeTest::Typed { test, type_name, nillable } => {
            let Node::Dom { id, .. } = node else { return false };
            let Ok(t) = sc.resolve_element_name(type_name) else {
                return false;
            };
            let one = match &**test {
                NodeTest::Choice(tests) => tests.first(),
                test => Some(test),
            };
            let element = matches!(one, Some(NodeTest::Element(_)));
            if element && view.is_nilled(*id) && !*nillable {
                return false;
            }
            let fits = type_derives_from(
                view.type_annotation(*id),
                &t,
                element,
                sc.schema.as_deref(),
            );
            fits && match_node_test(axis, test, node, view, sc)
        }
        NodeTest::Element(name_test) => {
            let Node::Dom { id, .. } = node else {
                return false;
            };
            if view.kind(*id) != Some(XdmNodeKind::Element) {
                return false;
            }
            match name_test {
                None => true,
                Some(nt) => match_name_test(Axis::Child, nt, node, view, sc),
            }
        }
        NodeTest::Attribute(name_test) => {
            let Node::Dom { id, .. } = node else {
                return false;
            };
            if view.kind(*id) != Some(XdmNodeKind::Attribute) {
                return false;
            }
            match name_test {
                None => true,
                Some(nt) => {
                    match_name_test(Axis::Attribute, nt, node, view, sc)
                }
            }
        }
        NodeTest::Name(nt) => {
            let principal_ok = match axis {
                Axis::Attribute => {
                    matches!(node, Node::Dom { id, .. } if view.kind(*id) == Some(XdmNodeKind::Attribute))
                }
                Axis::Namespace => matches!(node, Node::Namespace(_)),
                _ => {
                    matches!(node, Node::Dom { id, .. } if view.kind(*id) == Some(XdmNodeKind::Element))
                }
            };
            principal_ok && match_name_test(axis, nt, node, view, sc)
        }
    }
}

fn match_name_test(
    axis: Axis,
    nt: &NameTest,
    node: &Node,
    view: &TreeView<'_, '_>,
    sc: &StaticContext,
) -> bool {
    if let Node::Namespace(ns) = node {
        let local = ns.prefix().unwrap_or("");
        return match nt {
            NameTest::Wildcard => true,
            NameTest::Name(QNameRef::Prefixed {
                prefix: None,
                local: want,
            }) => local == want.as_ref(),
            NameTest::UriWildcard(uri) => uri.trim().is_empty(),
            NameTest::LocalWildcard(want) => local == want.as_ref(),
            NameTest::Name(QNameRef::Braced { uri, local: want }) => {
                uri.is_empty() && local == want.as_ref()
            }
            _ => false,
        };
    }
    let Node::Dom { id, .. } = node else {
        return false;
    };
    match nt {
        NameTest::Wildcard => true,
        NameTest::Name(q)
            if axis != Axis::Attribute && sc.any_namespace(q) =>
        {
            view.node_name(*id).is_some_and(|n| n.local_name() == q.local())
        }
        NameTest::Name(q) => {
            let Ok(name) = resolve_axis_name(sc, axis, q) else {
                return false;
            };
            let Some(want_gid) =
                view.lookup_name(name.uri(), name.local_name())
            else {
                return false;
            };
            view.global_name(*id) == Some(want_gid)
        }
        NameTest::PrefixWildcard(prefix) => {
            let Some(uri) = sc.namespace_uri(prefix) else {
                return false;
            };
            view.node_name(*id).is_some_and(|n| n.uri() == uri)
        }
        NameTest::UriWildcard(uri) => {
            view.node_name(*id).is_some_and(|n| n.uri() == uri.as_ref())
        }
        NameTest::LocalWildcard(local) => view
            .node_name(*id)
            .is_some_and(|n| n.local_name() == local.as_ref()),
    }
}

fn sort_and_dedup_nodes(nodes: &mut Vec<Node>, ctx: &DynamicContext<'_, '_>) {
    nodes.sort_by(|a, b| {
        ctx.docs.compare_nodes(a, b).unwrap_or(Ordering::Equal)
    });
    nodes.dedup();
}

fn eval_binary<'g>(
    op: BinaryOp,
    left: &Expr,
    right: &Expr,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    match op {
        BinaryOp::Or => {
            let l = eval_expr(left, ctx, host)?.effective_boolean_value()?;
            if l {
                return Ok(Sequence::from(Atomic::boolean(true)));
            }
            let r = eval_expr(right, ctx, host)?.effective_boolean_value()?;
            Ok(Sequence::from(Atomic::boolean(r)))
        }
        BinaryOp::And => {
            let l = eval_expr(left, ctx, host)?.effective_boolean_value()?;
            if !l {
                return Ok(Sequence::from(Atomic::boolean(false)));
            }
            let r = eval_expr(right, ctx, host)?.effective_boolean_value()?;
            Ok(Sequence::from(Atomic::boolean(r)))
        }
        BinaryOp::Otherwise => {
            let value = eval_expr(left, ctx, host)?;
            if value.is_empty() {
                eval_expr(right, ctx, host)
            } else {
                Ok(value)
            }
        }
        BinaryOp::SimpleMap => {
            let lhs = eval_expr(left, ctx, host)?;
            let len = lhs.len();
            let mut out = Sequence::empty();
            for (idx, item) in lhs.iter().enumerate() {
                let sub = ctx.with_focus(item.clone(), idx + 1, len);
                out = out.concat(eval_expr(right, &sub, host)?);
            }
            Ok(out)
        }
        BinaryOp::Concat => {
            let l = eval_expr(left, ctx, host)?;
            let r = eval_expr(right, ctx, host)?;
            let mut s = String::new();
            append_concat(&mut s, &l, ctx)?;
            append_concat(&mut s, &r, ctx)?;
            Ok(Sequence::from(Atomic::string(&s)))
        }
        BinaryOp::To => numeric::range(
            range_bounds(left, right, ctx, host)?,
            ctx.max_sequence_len,
        ),
        BinaryOp::Union | BinaryOp::Intersect | BinaryOp::Except => {
            let l = eval_expr(left, ctx, host)?;
            let r = eval_expr(right, ctx, host)?;
            if l.iter().chain(r.iter()).any(|i| matches!(i, Item::JNode(_))) {
                return combine_nodes(op, l, r, ctx);
            }
            let mut l = extract_nodes(&l)?;
            let mut r = extract_nodes(&r)?;
            sort_and_dedup_nodes(&mut l, ctx);
            sort_and_dedup_nodes(&mut r, ctx);
            let mut left = l.into_iter().peekable();
            let mut right = r.into_iter().peekable();
            let mut out = Vec::new();
            while let (Some(a), Some(b)) = (left.peek(), right.peek()) {
                let order = ctx.docs.compare_nodes(a, b).ok_or_else(|| {
                    Error::new(ErrorCode::Xpty0004, "unknown document")
                })?;
                let (node, keep) = match order {
                    Ordering::Less => (left.next(), op != BinaryOp::Intersect),
                    Ordering::Greater => (right.next(), op == BinaryOp::Union),
                    Ordering::Equal => {
                        right.next();
                        (left.next(), op != BinaryOp::Except)
                    }
                };
                if keep {
                    out.extend(node);
                }
            }
            if op != BinaryOp::Intersect {
                out.extend(left);
            }
            if op == BinaryOp::Union {
                out.extend(right);
            }
            Ok(out.into_iter().map(Item::Node).collect())
        }
        BinaryOp::Is | BinaryOp::Precedes | BinaryOp::Follows => {
            let l = eval_expr(left, ctx, host)?;
            let r = eval_expr(right, ctx, host)?;
            if l.is_empty() || r.is_empty() {
                return Ok(Sequence::empty());
            }
            let ord = jnode::compare(single_item(&l)?, single_item(&r)?, ctx)?;
            let b = match op {
                BinaryOp::Is => ord == Ordering::Equal,
                BinaryOp::Precedes => ord == Ordering::Less,
                BinaryOp::Follows => ord == Ordering::Greater,
                _ => unreachable!(),
            };
            Ok(Sequence::from(Atomic::boolean(b)))
        }
        BinaryOp::Add
        | BinaryOp::Sub
        | BinaryOp::Mul
        | BinaryOp::Div
        | BinaryOp::Idiv
        | BinaryOp::Mod => eval_arith(op, left, right, ctx, host),
        BinaryOp::GenEq
        | BinaryOp::GenNe
        | BinaryOp::GenLt
        | BinaryOp::GenLe
        | BinaryOp::GenGt
        | BinaryOp::GenGe => eval_general_cmp(op, left, right, ctx, host),
        BinaryOp::ValEq
        | BinaryOp::ValNe
        | BinaryOp::ValLt
        | BinaryOp::ValLe
        | BinaryOp::ValGt
        | BinaryOp::ValGe => eval_value_cmp(op, left, right, ctx, host),
    }
}

fn eval_arith<'g>(
    op: BinaryOp,
    left: &Expr,
    right: &Expr,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    // A JNode or array can stand for no value.
    let empty = |s: &Sequence| -> Result<bool> {
        Ok(s.is_empty()
            || matches!(s.first(), Some(Item::JNode(_) | Item::Array(_)))
                && ctx.docs.atomize_sequence(s, ctx.atomization)?.is_empty())
    };
    let l = eval_expr(left, ctx, host)?;
    let r = eval_expr(right, ctx, host)?;
    let (la, ra) = if ctx.static_ctx.compat {
        (compat::operand(&l, ctx)?, compat::operand(&r, ctx)?)
    } else if empty(&l)? || empty(&r)? {
        return Ok(Sequence::empty());
    } else {
        (single_atomic(&l, ctx)?, single_atomic(&r, ctx)?)
    };
    let xpath31 = ctx.static_ctx.xpath31;
    if let Some(temporal) = eval_temporal_arith(op, &la, &ra, xpath31)? {
        return Ok(Sequence::from(temporal));
    }
    if let (
        Atomic::Integer(Integer::Small(a)),
        Atomic::Integer(Integer::Small(b)),
    ) = (&la, &ra)
    {
        match op {
            BinaryOp::Add => {
                if let Some(v) = a.checked_add(*b) {
                    return Ok(Sequence::from(Atomic::integer(v)));
                }
            }
            BinaryOp::Sub => {
                if let Some(v) = a.checked_sub(*b) {
                    return Ok(Sequence::from(Atomic::integer(v)));
                }
            }
            BinaryOp::Mul => {
                if let Some(v) = a.checked_mul(*b) {
                    return Ok(Sequence::from(Atomic::integer(v)));
                }
            }
            BinaryOp::Idiv => {
                if *b == 0 {
                    return Err(Error::new(
                        ErrorCode::Foar0001,
                        "integer division by zero",
                    ));
                }
                if let Some(v) = a.checked_div(*b) {
                    return Ok(Sequence::from(Atomic::integer(v)));
                }
            }
            BinaryOp::Mod => {
                if *b == 0 {
                    return Err(Error::new(
                        ErrorCode::Foar0001,
                        "modulo by zero",
                    ));
                }
                if let Some(v) = a.checked_rem(*b) {
                    return Ok(Sequence::from(Atomic::integer(v)));
                }
            }
            _ => {}
        }
    }
    numeric::arith(op, &la, &ra).map(Sequence::from)
}

fn range_bounds<'g>(
    left: &Expr,
    right: &Expr,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<core::ops::RangeInclusive<i128>> {
    let l = eval_expr(left, ctx, host)?;
    let r = eval_expr(right, ctx, host)?;
    if l.is_empty() || r.is_empty() {
        return Ok(empty_range());
    }
    numeric::bounds(single_atomic(&l, ctx)?, single_atomic(&r, ctx)?)
}

fn empty_range() -> core::ops::RangeInclusive<i128> {
    core::ops::RangeInclusive::new(1, 0)
}

// Keep positions one-based and the end exclusive, including infinities.
fn subsequence_window(
    start: &Sequence,
    len: Option<&Sequence>,
    ctx: &DynamicContext<'_, '_>,
) -> Result<(i128, i128)> {
    let position = |s: &Sequence| {
        let a = single_atomic(s, ctx)?;
        if !a.atomic_type().is_numeric()
            && !matches!(a, Atomic::UntypedAtomic(_))
        {
            return Err(Error::new(
                ErrorCode::Xpty0004,
                "expected numeric position",
            ));
        }
        Ok(a)
    };
    let start = position(start)?;
    let len = len.filter(|l| !l.is_empty()).map(position).transpose()?;
    if let Some(first) = numeric::position(&start) {
        let end = match &len {
            Some(l) => numeric::position(l).map(|l| first.saturating_add(l)),
            None => Some(i128::MAX),
        };
        if let Some(end) = end {
            return Ok((first.max(1), end.max(1)));
        }
    }
    let round = |a: &Atomic| Ok::<_, Error>(round_xpath_f64(a.to_f64()?));
    let first = round(&start)?;
    let end = match &len {
        Some(l) => first + round(l)?,
        None => f64::INFINITY,
    };
    if first.is_nan() || end.is_nan() {
        return Ok((1, 1));
    }
    Ok(((first as i128).max(1), (end as i128).max(1)))
}

fn range_position(
    range: core::ops::RangeInclusive<i128>,
    position: &Integer,
    limit: usize,
) -> Result<Sequence> {
    let (lo, hi) = range.into_inner();
    let pos = match position.as_i64() {
        Some(n) if n > 0 => n as u128,
        Some(_) => return Ok(Sequence::empty()),
        None => match position.to_string().parse::<u128>() {
            Ok(n) if n > 0 => n,
            _ => return Ok(Sequence::empty()),
        },
    };
    if hi < lo || pos - 1 > hi.abs_diff(lo) {
        return Ok(Sequence::empty());
    }
    let n = lo.wrapping_add_unsigned(pos - 1);
    numeric::range(n..=n, limit)
}

// Count and slice ranges before applying the materialized sequence
// limit.
/// As [`compact_range`], for uses where the order does not count.
fn any_order_range<'g>(
    expr: &Expr,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Option<core::ops::RangeInclusive<i128>>> {
    match expr {
        Expr::FunctionCall { name, args }
            if name.local() == "reverse"
                && args.len() == 1
                && ctx.static_ctx.resolve_call(name, 1)?.as_name().uri()
                    == FN_NS =>
        {
            compact_range(&args[0], ctx, host)
        }
        _ => compact_range(expr, ctx, host),
    }
}

fn compact_range<'g>(
    expr: &Expr,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Option<core::ops::RangeInclusive<i128>>> {
    match expr {
        Expr::Binary { op: BinaryOp::To, left, right } => {
            range_bounds(left, right, ctx, host).map(Some)
        }
        Expr::FunctionCall { name, args }
            if matches!(
                name.local(),
                "subsequence" | "tail" | "trunk" | "drop-while" | "take-while"
            ) && ctx
                .static_ctx
                .resolve_call(name, args.len())?
                .as_name()
                .uri()
                == FN_NS =>
        {
            ranges::select(name.local(), args, ctx, host)
        }
        Expr::Sequence(items) if items.len() == 1 => {
            compact_range(&items[0], ctx, host)
        }
        _ => Ok(None),
    }
}

fn slice_range<'g>(
    args: &[Expr],
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Option<core::ops::RangeInclusive<i128>>> {
    let Some(range) = compact_range(&args[0], ctx, host)? else {
        return Ok(None);
    };
    let start = eval_expr(&args[1], ctx, host)?;
    let len = args.get(2).map(|e| eval_expr(e, ctx, host)).transpose()?;
    let (first, end) = subsequence_window(&start, len.as_ref(), ctx)?;
    let (lo, hi) = range.into_inner();
    if end <= first || lo > hi || lo.abs_diff(hi) < (first - 1) as u128 {
        return Ok(Some(empty_range()));
    }
    let last = if len.is_none_or(|l| l.is_empty()) {
        hi
    } else {
        hi.min(lo.saturating_add(end - 2))
    };
    Ok(Some((lo + (first - 1))..=last))
}

fn eval_general_cmp<'g>(
    op: BinaryOp,
    left: &Expr,
    right: &Expr,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    if ctx.static_ctx.compat {
        let l = eval_expr(left, ctx, host)?;
        let r = eval_expr(right, ctx, host)?;
        let found = compat::compare(op, &l, &r, ctx)?;
        return Ok(Sequence::from(Atomic::boolean(found)));
    }
    // An existential comparison against an integer interval needs only
    // its endpoints and, for equality, a membership check.
    for (value, range, reverse) in [(left, right, false), (right, left, true)]
    {
        let Some(range) = any_order_range(range, ctx, host)? else {
            continue;
        };
        let values = ctx.docs.atomize_sequence(
            &eval_expr(value, ctx, host)?,
            ctx.atomization,
        )?;
        if !values.iter().all(|v| matches!(v, Atomic::Integer(_))) {
            break;
        }
        if range.is_empty() {
            return Ok(Sequence::from(Atomic::boolean(false)));
        }
        let start = Integer::parse(&range.start().to_string())?;
        let end = Integer::parse(&range.end().to_string())?;
        let found = values.iter().any(|v| {
            let Atomic::Integer(n) = v else { return false };
            let compare = |bound: &Integer| {
                let order = n.cmp_num(bound);
                if reverse { order.reverse() } else { order }
            };
            let (a, b) = (compare(&start), compare(&end));
            if op == BinaryOp::GenEq {
                a == Ordering::Equal || b == Ordering::Equal || a != b
            } else {
                matches_cmp(op, a) || matches_cmp(op, b)
            }
        });
        return Ok(Sequence::from(Atomic::boolean(found)));
    }
    let l = ctx
        .docs
        .atomize_sequence(&eval_expr(left, ctx, host)?, ctx.atomization)?;
    let r = ctx
        .docs
        .atomize_sequence(&eval_expr(right, ctx, host)?, ctx.atomization)?;
    for a in &l {
        for b in &r {
            if collated_comparison(op, a, b, true, ctx)? {
                return Ok(Sequence::from(Atomic::boolean(true)));
            }
        }
    }
    Ok(Sequence::from(Atomic::boolean(false)))
}

fn eval_value_cmp<'g>(
    op: BinaryOp,
    left: &Expr,
    right: &Expr,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    let value = |expr: &Expr| -> Result<Option<Atomic>> {
        let seq = eval_expr(expr, ctx, host)?;
        let mut atoms = ctx.docs.atomize_sequence(&seq, ctx.atomization)?;
        if atoms.len() > 1 {
            return Err(Error::new(
                ErrorCode::Xpty0004,
                "expected singleton comparison operand",
            ));
        }
        Ok(atoms.pop().map(|a| match a {
            Atomic::UntypedAtomic(s) => Atomic::String(s),
            a => a,
        }))
    };
    let (Some(a), Some(b)) = (value(left)?, value(right)?) else {
        return Ok(Sequence::empty());
    };
    let ok = collated_comparison(op, &a, &b, false, ctx)?;
    Ok(Sequence::from(Atomic::boolean(ok)))
}

// Sequence functions use the implicit timezone for equality. Map keys
// retain the distinction between an explicit and an absent timezone.
// Incomparable values and NaNs never match in index-of or xsl:key.
pub(crate) fn value_matches(a: &Atomic, b: &Atomic) -> bool {
    if a.atomic_type().is_numeric() && b.atomic_type().is_numeric() {
        return matches!(
            compare_atomic(a, b, false),
            Ok(Some(Ordering::Equal))
        );
    }
    equal_values(a, b)
}

// Grouping and deep equality also treat two NaNs as equivalent.
pub(crate) fn equal_values(a: &Atomic, b: &Atomic) -> bool {
    match (a, b) {
        (Atomic::DateTime(x), Atomic::DateTime(y)) => {
            x.kind == y.kind
                && datetime_to_utc_nanos(x) == datetime_to_utc_nanos(y)
        }
        _ if a.atomic_type().is_numeric() && b.atomic_type().is_numeric() => {
            matches!(compare_atomic(a, b, false), Ok(Some(Ordering::Equal)))
                || (a.to_f64().is_ok_and(f64::is_nan)
                    && b.to_f64().is_ok_and(f64::is_nan))
        }
        _ => a.same_key(b),
    }
}

/// Orders strings by a collation. It has nothing to say about other
/// values.
#[cfg(feature = "xquery")]
pub(crate) struct Collated(collation::Collation);

#[cfg(feature = "xquery")]
impl Collated {
    /// Uses the collation `uri`, or else the default collation.
    pub(crate) fn new(
        uri: Option<&str>,
        ctx: &DynamicContext<'_, '_>,
    ) -> Result<Self> {
        let uri = uri.unwrap_or(ctx.static_ctx.default_collation());
        collation::Collation::resolve(uri).map(Collated)
    }

    fn text(a: &Atomic) -> Option<&str> {
        match a {
            Atomic::String(s)
            | Atomic::DerivedString(s, _)
            | Atomic::AnyUri(s)
            | Atomic::UntypedAtomic(s) => Some(s),
            _ => None,
        }
    }

    /// Compares two strings; `None` if either is something else.
    pub(crate) fn compare(&self, a: &Atomic, b: &Atomic) -> Option<Ordering> {
        Some(self.0.compare(Self::text(a)?, Self::text(b)?))
    }

    /// A key that strings share when they are equal.
    pub(crate) fn key(&self, a: &Atomic) -> Option<Vec<u8>> {
        Self::text(a).map(|s| self.0.key(s))
    }
}

/// [`atomic_comparison`], with strings under the default collation.
fn collated_comparison(
    op: BinaryOp,
    a: &Atomic,
    b: &Atomic,
    general: bool,
    ctx: &DynamicContext<'_, '_>,
) -> Result<bool> {
    let xpath31 = ctx.static_ctx.xpath31;
    if general && !xpath31 {
        // §4.11.2: untyped values take the type of the number, or else
        // xs:double.
        let number = |a: &Atomic, other: &Atomic| {
            let exact = match other {
                Atomic::Double(_) => "double",
                Atomic::Float(_) => "float",
                _ => "decimal",
            };
            cast::convert(a.clone(), exact, ctx)
                .or_else(|_| cast::convert(a.clone(), "double", ctx))
        };
        match (a, b) {
            (Atomic::UntypedAtomic(_), b) if b.atomic_type().is_numeric() => {
                let a = number(a, b)?;
                return atomic_comparison(op, &a, b, false, xpath31);
            }
            (a, Atomic::UntypedAtomic(_)) if a.atomic_type().is_numeric() => {
                let b = number(b, a)?;
                return atomic_comparison(op, a, &b, false, xpath31);
            }
            _ => {}
        }
    }
    use Atomic::{AnyUri, DerivedString, String as Str, UntypedAtomic};
    match (a, b) {
        (UntypedAtomic(s), Atomic::QName(_)) if general => {
            let a = cast::qname(s.trim(), None, ctx)?;
            return atomic_comparison(op, &a, b, general, xpath31);
        }
        (Atomic::QName(_), UntypedAtomic(s)) if general => {
            let b = cast::qname(s.trim(), None, ctx)?;
            return atomic_comparison(op, a, &b, general, xpath31);
        }
        _ => {}
    }
    if let (
        Some(uri),
        Str(x) | DerivedString(x, _) | AnyUri(x) | UntypedAtomic(x),
        Str(y) | DerivedString(y, _) | AnyUri(y) | UntypedAtomic(y),
    ) = (&ctx.static_ctx.default_collation, a, b)
    {
        let order = collation::Collation::resolve(uri)?.compare(x, y);
        return Ok(matches_cmp(op, order));
    }
    atomic_comparison(op, a, b, general, xpath31)
}

fn atomic_comparison(
    op: BinaryOp,
    a: &Atomic,
    b: &Atomic,
    general: bool,
    xpath31: bool,
) -> Result<bool> {
    if general {
        match (a, b) {
            (
                Atomic::UntypedAtomic(_),
                Atomic::HexBinary(_) | Atomic::Base64Binary(_),
            ) => {
                return atomic_comparison(
                    op,
                    &cast::binary(a, matches!(b, Atomic::HexBinary(_)))?,
                    b,
                    false,
                    xpath31,
                );
            }
            (
                Atomic::HexBinary(_) | Atomic::Base64Binary(_),
                Atomic::UntypedAtomic(_),
            ) => {
                return atomic_comparison(
                    op,
                    a,
                    &cast::binary(b, matches!(a, Atomic::HexBinary(_)))?,
                    false,
                    xpath31,
                );
            }
            (Atomic::Duration(d), Atomic::UntypedAtomic(s)) => {
                return atomic_comparison(
                    op,
                    a,
                    &Atomic::Duration(Duration::parse(d.kind, s)?),
                    false,
                    xpath31,
                );
            }
            (Atomic::UntypedAtomic(s), Atomic::Duration(d)) => {
                return atomic_comparison(
                    op,
                    &Atomic::Duration(Duration::parse(d.kind, s)?),
                    b,
                    false,
                    xpath31,
                );
            }
            _ => {}
        }
    }
    let ne = matches!(op, BinaryOp::GenNe | BinaryOp::ValNe);
    let equality = ne || matches!(op, BinaryOp::GenEq | BinaryOp::ValEq);
    if !xpath31 {
        let numeric = |a: &Atomic| a.atomic_type().is_numeric();
        let binary = |a: &Atomic| {
            matches!(a, Atomic::HexBinary(_) | Atomic::Base64Binary(_))
        };
        let nan = |a: &Atomic| a.to_f64().is_ok_and(f64::is_nan);
        if numeric(a) && numeric(b) && (nan(a) || nan(b)) {
            return Ok(ne);
        }
        if numeric(a) && numeric(b) || binary(a) && binary(b) {
            let col = collation::Collation::Codepoint;
            let order = library::total_order(a, b, &col)?;
            return Ok(matches_cmp(op, order));
        }
    }
    if let (Atomic::Duration(x), Atomic::Duration(y)) = (a, b) {
        if equality {
            return Ok(a.same_key(b) != ne);
        }
        if !xpath31 {
            let col = collation::Collation::Codepoint;
            let order = library::total_order(a, b, &col)?;
            return Ok(matches_cmp(op, order));
        }
        if x.kind != y.kind || x.kind == DurationKind::Duration {
            return Err(Error::new(
                ErrorCode::Xpty0004,
                "incomparable durations",
            ));
        }
    }
    if xpath31 && !equality && matches!(a, Atomic::QName(_)) {
        return Err(Error::new(ErrorCode::Xpty0004, "type has no ordering"));
    }
    Ok(compare_atomic(a, b, general)?.map_or(ne, |ord| matches_cmp(op, ord)))
}

fn matches_cmp(op: BinaryOp, ord: Ordering) -> bool {
    match op {
        BinaryOp::GenEq | BinaryOp::ValEq => ord == Ordering::Equal,
        BinaryOp::GenNe | BinaryOp::ValNe => ord != Ordering::Equal,
        BinaryOp::GenLt | BinaryOp::ValLt => ord == Ordering::Less,
        BinaryOp::GenLe | BinaryOp::ValLe => ord != Ordering::Greater,
        BinaryOp::GenGt | BinaryOp::ValGt => ord == Ordering::Greater,
        BinaryOp::GenGe | BinaryOp::ValGe => ord != Ordering::Less,
        _ => false,
    }
}

pub(crate) fn compare_atomic(
    a: &Atomic,
    b: &Atomic,
    general: bool,
) -> Result<Option<Ordering>> {
    use Atomic::*;
    match (a, b) {
        (UntypedAtomic(s), other) | (other, UntypedAtomic(s))
            if other.atomic_type().is_numeric() =>
        {
            let sf = Atomic::untyped(s).to_f64()?;
            let of = other.to_f64()?;
            let ord = if matches!(a, UntypedAtomic(_)) {
                sf.partial_cmp(&of)
            } else {
                of.partial_cmp(&sf)
            };
            Ok(ord)
        }
        (UntypedAtomic(s), Boolean(bv)) => {
            let ab = Atomic::untyped(s).to_xpath_string();
            let parsed = parse_bool(&ab)?;
            Ok(Some(parsed.cmp(bv)))
        }
        (Boolean(bv), UntypedAtomic(s)) => {
            let ab = Atomic::untyped(s).to_xpath_string();
            let parsed = parse_bool(&ab)?;
            Ok(Some(bv.cmp(&parsed)))
        }
        (
            UntypedAtomic(sa) | String(sa) | DerivedString(sa, _) | AnyUri(sa),
            UntypedAtomic(sb) | String(sb) | DerivedString(sb, _) | AnyUri(sb),
        ) => Ok(Some(sa.cmp(sb))),
        (Boolean(ab), Boolean(bb)) => Ok(Some(ab.cmp(bb))),
        (Integer(ai), Integer(bi)) => {
            if let (
                crate::xdm::Integer::Small(x),
                crate::xdm::Integer::Small(y),
            ) = (ai, bi)
            {
                Ok(Some(x.cmp(y)))
            } else {
                Ok(Some(numeric::compare(a, b)))
            }
        }
        (Integer(_) | Decimal(_), Integer(_) | Decimal(_)) => {
            Ok(Some(numeric::compare(a, b)))
        }
        (x, y)
            if x.atomic_type().is_numeric()
                && y.atomic_type().is_numeric() =>
        {
            if !matches!(x, Double(_))
                && !matches!(y, Double(_))
                && (matches!(x, Float(_)) || matches!(y, Float(_)))
            {
                return Ok(
                    (x.to_f64()? as f32).partial_cmp(&(y.to_f64()? as f32))
                );
            }
            Ok(x.to_f64()?.partial_cmp(&y.to_f64()?))
        }
        (QName(qa), QName(qb)) => {
            Ok(Some(qa.as_name().uri().cmp(qb.as_name().uri()).then_with(
                || qa.as_name().local_name().cmp(qb.as_name().local_name()),
            )))
        }
        (Base64Binary(x), Base64Binary(y)) | (HexBinary(x), HexBinary(y)) => {
            Ok(Some(x.cmp(y)))
        }
        (UntypedAtomic(s), DateTime(dt)) if general => {
            compare_atomic(&DateTime(parse_date_time(dt.kind, s)?), b, false)
        }
        (DateTime(dt), UntypedAtomic(s)) if general => {
            compare_atomic(a, &DateTime(parse_date_time(dt.kind, s)?), false)
        }
        (DateTime(da), DateTime(db)) if da.kind == db.kind => {
            let na = datetime_to_utc_nanos(da);
            let nb = datetime_to_utc_nanos(db);
            Ok(Some(na.cmp(&nb)))
        }
        (Duration(da), Duration(db)) => {
            if da.months == 0 && db.months == 0 {
                let na = da.to_signed_nanos().unwrap_or(0);
                let nb = db.to_signed_nanos().unwrap_or(0);
                Ok(Some(na.cmp(&nb)))
            } else if da.seconds == 0
                && da.fraction.is_none()
                && db.seconds == 0
                && db.fraction.is_none()
            {
                let ma = if da.negative {
                    -(da.months as i128)
                } else {
                    da.months as i128
                };
                let mb = if db.negative {
                    -(db.months as i128)
                } else {
                    db.months as i128
                };
                Ok(Some(ma.cmp(&mb)))
            } else {
                Err(Error::new(
                    ErrorCode::Xpty0004,
                    "cannot order mixed durations",
                ))
            }
        }
        _ if general => Err(Error::new(
            ErrorCode::Xpty0004,
            format!(
                "cannot compare xs:{} with xs:{}",
                a.atomic_type().local_name(),
                b.atomic_type().local_name()
            ),
        )),
        _ => Err(Error::new(
            ErrorCode::Xpty0004,
            format!(
                "cannot compare xs:{} with xs:{}",
                a.atomic_type().local_name(),
                b.atomic_type().local_name()
            ),
        )),
    }
}

fn parse_bool(s: &str) -> Result<bool> {
    match s.trim_matches([' ', '\t', '\r', '\n']) {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        other => Err(Error::new(
            ErrorCode::Forg0001,
            format!("invalid xs:boolean: {other:?}"),
        )),
    }
}

pub(crate) fn single_atomic(
    seq: &Sequence,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Atomic> {
    if let (1, Some(Item::Atomic(a))) = (seq.len(), seq.first()) {
        return Ok(a.clone());
    }
    let atoms = ctx.docs.atomize_sequence(seq, ctx.atomization)?;
    if atoms.len() != 1 {
        return Err(Error::new(
            ErrorCode::Xpty0004,
            format!("expected single atomic value, got {}", atoms.len()),
        ));
    }
    Ok(atoms.into_iter().next().unwrap())
}

fn single_node(seq: &Sequence) -> Result<&Node> {
    if seq.len() != 1 {
        return Err(Error::new(
            ErrorCode::Xpty0004,
            format!("expected single node, got {}", seq.len()),
        ));
    }
    match seq.first() {
        Some(Item::Node(n)) => Ok(n),
        _ => Err(Error::new(ErrorCode::Xpty0004, "expected node")),
    }
}

fn extract_nodes(seq: &Sequence) -> Result<Vec<Node>> {
    let mut out = Vec::with_capacity(seq.len());
    for item in seq.iter() {
        match item {
            Item::Node(n) => out.push(n.clone()),
            _ => {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    "expected sequence of nodes",
                ));
            }
        }
    }
    Ok(out)
}

fn resolve_call<'g>(
    name: &QNameRef,
    arity: usize,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<OwnedName> {
    let qn = ctx.static_ctx.resolve_call(name, arity)?;
    let q = qn.as_name();
    // A host adds functions, but no arities to those known here.
    if (host.is_none() || library::is_known(q.uri(), q.local_name()))
        && matches!(q.uri(), FN_NS | XS_NS | MAP_NS | ARRAY_NS)
        && !ctx.static_ctx.function_exists(&qn, arity)
        && !match (q.uri(), q.local_name(), arity) {
            (FN_NS, "current", 0) => ctx.current_item.is_some(),
            (FN_NS, "current-group" | "current-grouping-key", 0) => {
                ctx.current_group.is_some()
            }
            (FN_NS, "current-output-uri" | "regex-groups", 0)
            | (FN_NS, "regex-group", 1) => true,
            _ => false,
        }
    {
        return Err(Error::new(
            ErrorCode::Xpst0017,
            format!("unknown function {}#{}", q.local_name(), arity),
        ));
    }
    Ok(qn)
}

fn eval_call<'g>(
    name: &QNameRef,
    args: &[Expr],
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    if let Some(Expr::Argument { .. }) = args.last() {
        return eval_keyword_call(name, args, ctx, host);
    }
    let qn = resolve_call(name, args.len(), ctx, host)?;
    if qn.as_name().uri() == FN_NS {
        match (qn.as_name().local_name(), args) {
            ("codepoints-to-string", [arg]) => {
                if let Some(r) = compact_range(arg, ctx, host)? {
                    let mut text = String::new();
                    for n in r {
                        text.push(xpath_codepoint(n, ctx)?);
                    }
                    return Ok(Sequence::from(Atomic::string(&text)));
                }
            }
            ("head", [arg]) if unbounded::starts(arg, ctx) => {
                return unbounded::first(arg, 1, ctx, host);
            }
            ("take-while", [arg, test]) if unbounded::starts(arg, ctx) => {
                return unbounded::take_while(arg, test, ctx, host);
            }
            ("subsequence", [arg, start, len])
                if unbounded::starts(arg, ctx) =>
            {
                let start = eval_expr(start, ctx, host)?;
                let len = eval_expr(len, ctx, host)?;
                let (_, end) = subsequence_window(&start, Some(&len), ctx)?;
                let n = usize::try_from(end - 1).unwrap_or(0);
                let seq = unbounded::first(arg, n, ctx, host)?;
                return eval_resolved_call(&qn, &[seq, start, len], ctx, host);
            }
            (local @ ("head" | "exists" | "empty"), [arg]) => {
                if let Some(r) = compact_range(arg, ctx, host)? {
                    if local == "head" {
                        return range_position(
                            r,
                            &Integer::Small(1),
                            ctx.max_sequence_len,
                        );
                    }
                    return Ok(Sequence::from(Atomic::boolean(
                        r.is_empty() == (local == "empty"),
                    )));
                }
            }
            ("count", [arg]) => {
                if let Some(r) = any_order_range(arg, ctx, host)? {
                    let count = if r.is_empty() {
                        0
                    } else {
                        r.end()
                            .abs_diff(*r.start())
                            .checked_add(1)
                            .ok_or_else(|| {
                                Error::new(
                                    ErrorCode::Foar0002,
                                    "range count overflow",
                                )
                            })?
                    };
                    return Ok(Sequence::from(Atomic::Integer(
                        Integer::parse(&count.to_string())?,
                    )));
                }
            }
            (
                local @ ("subsequence" | "tail" | "trunk" | "drop-while"
                | "take-while"),
                _,
            ) => {
                if let Some(r) = ranges::select(local, args, ctx, host)? {
                    return numeric::range(r, ctx.max_sequence_len);
                }
            }
            (
                local @ ("starts-with-subsequence" | "ends-with-subsequence"),
                [input, part, compare @ ..],
            ) => {
                if let Some(r) = compact_range(input, ctx, host)? {
                    let part = eval_expr(part, ctx, host)?;
                    let last = local.starts_with("ends");
                    let r = ranges::end(r, part.len(), last);
                    let mut vals =
                        vec![numeric::range(r, ctx.max_sequence_len)?, part];
                    for e in compare {
                        vals.push(eval_expr(e, ctx, host)?);
                    }
                    return eval_resolved_call(&qn, &vals, ctx, host);
                }
            }
            (local @ ("fold-left" | "fold-right"), [seq, zero, action]) => {
                if let Some(r) = compact_range(seq, ctx, host)? {
                    let zero = eval_expr(zero, ctx, host)?;
                    let action = eval_expr(action, ctx, host)?;
                    let right = local == "fold-right";
                    if let Some(v) =
                        ranges::fold(&r, right, &zero, &action, ctx, host)?
                    {
                        return Ok(v);
                    }
                    let seq = numeric::range(r, ctx.max_sequence_len)?;
                    let vals = [seq, zero, action];
                    return eval_resolved_call(&qn, &vals, ctx, host);
                }
            }
            _ => {}
        }
    }
    let mut vals = Vec::with_capacity(args.len());
    for a in args {
        vals.push(eval_expr(a, ctx, host)?);
    }
    if ctx.static_ctx.compat && qn.as_name().uri() == FN_NS {
        vals = compat::arguments(qn.as_name().local_name(), &vals, ctx)?;
    }
    eval_resolved_call(&qn, &vals, ctx, host)
}

/// A call with keyword arguments (XPath 4.0 §4.6.1.1).
fn eval_keyword_call<'g>(
    name: &QNameRef,
    args: &[Expr],
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    let qn = ctx.static_ctx.resolve_call(name, args.len())?;
    let mut given = Vec::with_capacity(args.len());
    for a in args {
        given.push(match a {
            Expr::Argument { name, value } => {
                (name.as_ref(), value.as_deref())
            }
            e => (None, Some(e)),
        });
    }
    if let Some(info) =
        host.and_then(|h| h.parameter_info(&qn, args.len(), &ctx.static_ctx))
    {
        let mut ordered = vec![None; info.len()];
        let mut places = Vec::new();
        for (index, (key, value)) in given.iter().enumerate() {
            let pos = if let Some(key) = key {
                let key = ctx.static_ctx.resolve_attr_name(key)?;
                let name = key.as_name();
                info.iter().position(|(p, _)| {
                    p.as_name().is(name.uri(), name.local_name())
                })
            } else {
                Some(index)
            };
            let pos = pos.filter(|&p| p < info.len()).ok_or_else(|| {
                Error::new(ErrorCode::Xpst0017, "unknown parameter")
            })?;
            if ordered[pos].replace(*value).is_some() {
                return Err(Error::new(
                    ErrorCode::Xpst0017,
                    "duplicate argument",
                ));
            }
            if value.is_none() {
                places.push(pos);
            }
        }
        let mut bound = Vec::with_capacity(info.len());
        for (arg, (_, has_default)) in ordered.into_iter().zip(&info) {
            match arg {
                Some(Some(e)) => {
                    bound.push(Some(Some(eval_expr(e, ctx, host)?)));
                }
                Some(None) => bound.push(Some(None)),
                None if *has_default => bound.push(None),
                None => {
                    return Err(Error::new(
                        ErrorCode::Xpst0017,
                        "missing argument",
                    ));
                }
            }
        }
        if !places.is_empty() {
            let params: Vec<_> =
                info.into_iter().map(|(name, _)| name).collect();
            return Ok(reordered_kw(name, &places, &params, bound, ctx));
        }
        let vals: Vec<Option<Sequence>> =
            bound.into_iter().map(|b| b.flatten()).collect();
        if let Some(res) =
            host.and_then(|h| h.call_with_defaults(&qn, &vals, ctx))
        {
            return res;
        }
        let plain: Vec<Sequence> = vals.into_iter().flatten().collect();
        return eval_resolved_call(&qn, &plain, ctx, host);
    }
    if let Some(params) =
        host.and_then(|h| h.parameter_names(&qn, args.len(), &ctx.static_ctx))
    {
        let mut ordered = vec![None; params.len()];
        let mut places = Vec::new();
        for (index, (key, value)) in given.into_iter().enumerate() {
            let pos = if let Some(key) = key {
                let key = ctx.static_ctx.resolve_attr_name(key)?;
                let name = key.as_name();
                params.iter().position(|p| {
                    p.as_name().is(name.uri(), name.local_name())
                })
            } else {
                Some(index)
            };
            let pos = pos.filter(|&p| p < params.len()).ok_or_else(|| {
                Error::new(ErrorCode::Xpst0017, "unknown parameter")
            })?;
            if ordered[pos].replace(value).is_some() {
                return Err(Error::new(
                    ErrorCode::Xpst0017,
                    "duplicate argument",
                ));
            }
            if value.is_none() {
                places.push(pos);
            }
        }
        let mut bound = Vec::new();
        for arg in ordered {
            let arg = arg.ok_or_else(|| {
                Error::new(ErrorCode::Xpst0017, "missing argument")
            })?;
            bound.push(arg.map(|e| eval_expr(e, ctx, host)).transpose()?);
        }
        if !places.is_empty() {
            return Ok(reordered(name, &places, &params, bound, ctx));
        }
        let vals: Vec<_> = bound.into_iter().flatten().collect();
        return eval_resolved_call(&qn, &vals, ctx, host);
    }
    // The placeholders of a partial call give the order of its
    // parameters, which can differ from that of the function.
    let order: Vec<(usize, Option<String>)> = given
        .iter()
        .enumerate()
        .filter(|(_, (_, value))| value.is_none())
        .map(|(i, (name, _))| (i, name.map(|n| n.local().to_string())))
        .collect();
    let args = library::arrange(&qn, given, ctx)?;
    if args.iter().all(Option::is_some) {
        let direct = resolve_call(name, args.len(), ctx, host);
        direct?;
    }
    let f = library::find(qn.as_name().uri(), qn.as_name().local_name(), ctx)?;
    let mut bound = Vec::with_capacity(args.len());
    for (i, a) in args.into_iter().enumerate() {
        bound.push(match (a, &f) {
            (Some(Some(e)), _) => Some(eval_expr(e, ctx, host)?),
            (Some(None), _) => None,
            (None, Some(f)) => Some(library::default(f, i, ctx)?),
            (None, None) => {
                return Err(Error::new(
                    ErrorCode::Xpst0017,
                    "a missing argument",
                ));
            }
        });
    }
    if bound.iter().all(Option::is_some) {
        let vals: Vec<_> = bound.into_iter().flatten().collect();
        return eval_resolved_call(&qn, &vals, ctx, host);
    }
    if let Some(f) = &f {
        let params = &f.signature.params;
        let places: Vec<usize> = order
            .iter()
            .filter_map(|(i, name)| match name {
                Some(n) => params.iter().position(|p| *p.name == **n),
                None => Some(*i),
            })
            .collect();
        if !places.is_sorted() {
            let names: Vec<_> =
                params.iter().map(|p| OwnedName::new("", &p.name)).collect();
            return Ok(reordered(name, &places, &names, bound, ctx));
        }
    }
    let whole = functions::named(qn, bound.len(), ctx);
    if bound.iter().all(Option::is_none) {
        return Ok(whole);
    }
    let open = bound.iter().filter(|b| b.is_none()).count();
    let target = single_item(&whole)?.clone();
    let f = XdmFunction::new(None, open, Callable::Partial { target, bound });
    Ok(Sequence::one(Item::Function(f)))
}

/// A partial call whose placeholders are in another order than the
/// parameters: a function that names them in the order of `places`.
fn reordered(
    name: &QNameRef,
    places: &[usize],
    params: &[OwnedName],
    bound: Vec<Option<Sequence>>,
    ctx: &DynamicContext<'_, '_>,
) -> Sequence {
    let mut inner = ctx.clone();
    let args = params
        .iter()
        .zip(bound)
        .map(|(p, value)| {
            if let Some(value) = value {
                inner.bind_var(p.clone(), value);
            }
            Expr::VarRef(QNameRef::Braced {
                uri: p.as_name().uri().into(),
                local: p.as_name().local_name().into(),
            })
        })
        .collect();
    let body = Rc::new(Expr::FunctionCall { name: name.clone(), args });
    Sequence::one(Item::Function(XdmFunction::new(
        None,
        places.len(),
        Callable::Inline {
            params: places
                .iter()
                .map(|i| (params[*i].clone(), None))
                .collect(),
            ret: None,
            body,
            closure_vars: inner.vars.clone(),
            static_ctx: ctx.static_ctx.clone(),
            sandboxed: ctx.sandboxed,
        },
    )))
}

/// Like [`reordered`], but skips omitted defaulted parameters by
/// emitting keyword arguments for the supplied and placeholder slots.
fn reordered_kw(
    name: &QNameRef,
    places: &[usize],
    params: &[OwnedName],
    bound: Vec<Option<Option<Sequence>>>,
    ctx: &DynamicContext<'_, '_>,
) -> Sequence {
    let mut inner = ctx.clone();
    let mut args = Vec::new();
    for (p, slot) in params.iter().zip(bound) {
        let Some(slot) = slot else { continue };
        if let Some(value) = slot {
            inner.bind_var(p.clone(), value);
        }
        let qname = QNameRef::Braced {
            uri: p.as_name().uri().into(),
            local: p.as_name().local_name().into(),
        };
        args.push(Expr::Argument {
            name: Some(qname.clone()),
            value: Some(Box::new(Expr::VarRef(qname))),
        });
    }
    let body = Rc::new(Expr::FunctionCall { name: name.clone(), args });
    Sequence::one(Item::Function(XdmFunction::new(
        None,
        places.len(),
        Callable::Inline {
            params: places
                .iter()
                .map(|i| (params[*i].clone(), None))
                .collect(),
            ret: None,
            body,
            closure_vars: inner.vars.clone(),
            static_ctx: ctx.static_ctx.clone(),
            sandboxed: ctx.sandboxed,
        },
    )))
}

/// Calls each of a sequence of functions with the same arguments
/// (XPath 4.0 §4.6.3).
fn call_each<'g>(
    targets: &Sequence,
    args: &[Option<Expr>],
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    let mut bound = Vec::with_capacity(args.len());
    for a in args {
        bound.push(match a {
            Some(e) => Some(eval_expr(e, ctx, host)?),
            None => None,
        });
    }
    let open = bound.iter().filter(|b| b.is_none()).count();
    let mut out = Sequence::empty();
    for target in targets.iter() {
        if open > 0 {
            if item_function_arity(target)? != args.len() {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    "partial application arity mismatch",
                ));
            }
            let (target, bound) = (target.clone(), bound.clone());
            out.push(Item::Function(XdmFunction::new(
                None,
                open,
                Callable::Partial { target, bound },
            )));
        } else {
            let vals: Vec<_> = bound.iter().flatten().cloned().collect();
            out = out.concat(eval_call_item(target, &vals, ctx, host)?);
        }
    }
    Ok(out)
}

fn one_item(item: ItemType) -> SequenceType {
    SequenceType::Items { item, occurrence: Occurrence::One }
}

pub(crate) fn jvalues(item: &Item) -> Vec<Item> {
    match item {
        Item::JNode(n) => n.value().iter().flat_map(jvalues).collect(),
        item => vec![item.clone()],
    }
}

/// Adds an entry without a value in a map constructor: maps, or JNodes
/// for the entries they came from (XPath 4.0 §4.15.1.1).
fn merge_entries(
    value: &Sequence,
    map: &mut XdmMap,
    ctx: &DynamicContext<'_, '_>,
) -> Result<()> {
    let mut put = |key: &Atomic, value: &Sequence| {
        let size = map.len();
        map.insert(key.clone(), value.clone());
        if map.len() == size {
            return Err(Error::new(ErrorCode::Xqdy0137, "duplicate map key"));
        }
        Ok(())
    };
    for item in value.iter() {
        match item {
            Item::JNode(n) if n.key().is_some() => {
                put(n.key().unwrap(), n.value())?;
            }
            item => {
                let any = one_item(ItemType::AnyMap);
                let one = Sequence::one(item.clone());
                let one = coerce::sequence(&one, &any, ctx)?;
                for (key, value) in single_map(&one)?.entries() {
                    put(key, value)?;
                }
            }
        }
    }
    Ok(())
}

fn not_a_node(ctx: &DynamicContext<'_, '_>) -> Error {
    Error::new(
        if ctx.static_ctx.xpath31 {
            ErrorCode::Xpty0019
        } else {
            ErrorCode::Xpty0004
        },
        "path step input contains a non-node item",
    )
}

/// Evaluates a step once for each item of a context value.
fn each_node<'g>(
    value: &Sequence,
    step: &Expr,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    let mut out = Vec::new();
    for (i, item) in value.iter().enumerate() {
        let inner = ctx.with_focus(item.clone(), i + 1, value.len());
        out.extend(eval_expr(step, &inner, host)?);
    }
    Ok(jnode::sort(out, ctx))
}

/// `E1/E2` where `E1` gives maps, arrays or JNodes (XPath 4.0 §4.7.3).
fn tree_path<'g>(
    base: &Sequence,
    step: &Expr,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    let mut found = Vec::new();
    let len = base.len();
    let navigates = jnode::navigates(step);
    for (i, item) in base.iter().enumerate() {
        let origin = jnode::origin(item).filter(|_| !ctx.static_ctx.xpath31);
        let Some(origin) = origin else { return Err(not_a_node(ctx)) };
        let is_jnode = matches!(origin, Item::JNode(_));
        let inner = ctx.with_focus(origin, i + 1, len);
        let part = if is_jnode && !navigates {
            jnode::dynamic_step(Axis::Child, step, &[], &inner, host)?
        } else {
            eval_expr(step, &inner, host)?
        };
        found.extend(part);
    }
    let nodes = |i: &Item| matches!(i, Item::Node(_) | Item::JNode(_));
    let count = found.iter().filter(|i| nodes(i)).count();
    if count == found.len() {
        Ok(jnode::sort(found, ctx))
    } else if count == 0 {
        Ok(found.into_iter().collect())
    } else {
        Err(Error::new(
            ErrorCode::Xpty0018,
            "path step cannot mix nodes and atomic values",
        ))
    }
}

fn combine_nodes(
    op: BinaryOp,
    left: Sequence,
    right: Sequence,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    let left = jnode::operand(left, ctx)?;
    let right = jnode::operand(right, ctx)?;
    let has = |nodes: &Sequence, n: &Item| -> bool {
        nodes.iter().any(|o| {
            jnode::compare(o, n, ctx).is_ok_and(|order| order.is_eq())
        })
    };
    let kept: Vec<Item> = match op {
        BinaryOp::Union => left.into_iter().chain(right).collect(),
        BinaryOp::Intersect => {
            left.into_iter().filter(|n| has(&right, n)).collect()
        }
        _ => left.into_iter().filter(|n| !has(&right, n)).collect(),
    };
    Ok(jnode::sort(kept, ctx))
}

fn eval_resolved_call<'g>(
    qn: &OwnedName,
    vals: &[Sequence],
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    let uri = qn.as_name().uri();
    let local = qn.as_name().local_name();

    // XPath 4.0 takes arguments and defaults from the signature. A
    // host's own functions come first.
    if let Some(f) = library::find(uri, local, ctx)? {
        let mut coerced = vals.to_vec();
        if matches!(local, "doc" | "doc-available") {
            if let Some(res) = host.and_then(|h| h.call(qn, vals, ctx)) {
                return res;
            }
        }
        if let Some(result) = library::call(&f, &mut coerced, ctx, host) {
            return result;
        }
        return eval_engine_call(qn, &coerced, ctx, host);
    }
    eval_engine_call(qn, vals, ctx, host)
}

/// Runs a function on the arguments as they are.
fn eval_engine_call<'g>(
    qn: &OwnedName,
    vals: &[Sequence],
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    let uri = qn.as_name().uri();
    let local = qn.as_name().local_name();

    if let Some(collation) = &ctx.static_ctx.default_collation {
        if uri == FN_NS && collation::takes_default(local, vals.len()) {
            let mut full = vals.to_vec();
            full.push(Sequence::from(Atomic::string(collation)));
            return eval_engine_call(qn, &full, ctx, host);
        }
    }
    if let (
        [arg],
        Some((_, ty @ ("dateTime" | "date" | "time" | "duration"))),
    ) = (vals, local.split_once("-from-"))
    {
        if uri == FN_NS && !arg.is_empty() {
            let atom = single_atomic(arg, ctx)?;
            if matches!(atom, Atomic::UntypedAtomic(_)) {
                let arg = Sequence::from(cast::convert(atom, ty, ctx)?);
                return eval_engine_call(qn, &[arg], ctx, host);
            }
        }
    }
    if uri == XS_NS {
        return eval_xs_cast(local, vals, ctx);
    }
    if vals.len() == 1 {
        if let Some(schema) = ctx.static_ctx.schema.as_deref() {
            if let Some(res) =
                cast_user_simple_type(schema, uri, local, &vals[0], true, ctx)
            {
                return res;
            }
        }
    }
    if uri == MAP_NS {
        return eval_map_fn(local, vals, ctx, host);
    }
    if uri == ARRAY_NS {
        return eval_array_fn(local, vals, ctx, host);
    }
    #[cfg(feature = "std")]
    if uri == mathfn::MATH_NS {
        return mathfn::call(local, vals, ctx);
    }
    if uri == rng::INTERNAL_NS {
        if local == library::ixml::PARSE {
            return library::ixml::parse(vals, ctx);
        }
        #[cfg(feature = "xml")]
        if local == library::resources::XSD_VALIDATE {
            return library::resources::xsd_validate(vals, ctx);
        }
        return rng::internal_call(local, vals, ctx);
    }
    if uri != FN_NS {
        if let Some(res) = host.and_then(|h| h.call(qn, vals, ctx)) {
            return res;
        }
        return Err(Error::new(
            ErrorCode::Xpst0017,
            format!("unknown function {{{uri}}}{local}/{}", vals.len()),
        ));
    }

    #[cfg(feature = "xquery")]
    if local == "load-xquery-module" && matches!(vals.len(), 1 | 2) {
        return crate::xquery::program::load_module(vals, ctx);
    }
    if let Some(res) = jsonfn::call(local, vals, ctx, host) {
        return res;
    }
    if let Some(res) = nodefn::call(local, vals, ctx, host) {
        return res;
    }
    if let Some(res) = analyze::call(local, vals, ctx) {
        return res;
    }
    if let Some(res) = serialize::call(local, vals, ctx) {
        return res;
    }
    // A host's own documents, such as a stylesheet's, come first.
    if matches!(local, "doc" | "doc-available") {
        if let Some(res) = host.and_then(|h| h.call(qn, vals, ctx)) {
            return res;
        }
    }
    if let Some(res) = uri::call(local, vals, ctx) {
        return res;
    }
    if local == "random-number-generator" && vals.len() <= 1 {
        return rng::call(vals, ctx);
    }
    eval_fn_call(qn, vals, ctx, host)
}

/// Runs one of the remaining functions in the `fn` namespace.
///
/// Apart from [`eval_engine_call`] because its stack frame is large, and
/// a host's recursive functions never need it.
#[inline(never)]
fn eval_fn_call<'g>(
    qn: &OwnedName,
    vals: &[Sequence],
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    let local = qn.as_name().local_name();
    match (local, vals) {
        ("position" | "last", []) if ctx.position == 0 => {
            Err(Error::new(ErrorCode::Xpdy0002, "focus is absent"))
        }
        #[cfg(all(feature = "std", not(target_os = "unknown")))]
        ("current-time" | "current-date" | "current-dateTime", []) => {
            let nanos = match ctx.now.duration_since(std::time::UNIX_EPOCH) {
                Ok(t) => t.as_nanos() as i128,
                Err(e) => -(e.duration().as_nanos() as i128),
            };
            let kind = match local {
                "current-time" => DateTimeKind::Time,
                "current-date" => DateTimeKind::Date,
                _ => DateTimeKind::DateTime,
            };
            Ok(Sequence::from(Atomic::DateTime(datetime_from_utc_nanos(
                kind,
                nanos,
                Some(0),
            )?)))
        }
        ("position", []) => {
            Ok(Sequence::from(Atomic::integer(ctx.position as i64)))
        }
        ("last", []) => Ok(Sequence::from(Atomic::integer(ctx.size as i64))),
        ("error", [] | [_] | [_, _] | [_, _, _]) => {
            #[cfg(any(feature = "xquery", feature = "xslt"))]
            ctx.error_value.replace(vals.get(2).cloned().unwrap_or_default());
            // F&O 4.0 §3.1.1: an absent code means FOER0000.
            let detail = match vals.get(1) {
                Some(d) if !d.is_empty() => {
                    single_atomic(d, ctx)?.to_xpath_string()
                }
                _ => String::from("fn:error()"),
            };
            match vals.first().filter(|c| !c.is_empty()) {
                None => Err(Error::new(ErrorCode::Foer0000, detail)),
                Some(code) => match single_atomic(code, ctx)? {
                    Atomic::QName(q) => {
                        let q = q.as_name();
                        Err(Error::named(q.uri(), q.local_name(), detail))
                    }
                    _ => Err(Error::new(
                        ErrorCode::Xpty0004,
                        "fn:error code must be an xs:QName",
                    )),
                },
            }
        }
        ("trace", [input] | [input, _]) => {
            if let Some(label) = vals.get(1) {
                if !matches!(
                    single_atomic(label, ctx)?,
                    Atomic::String(_)
                        | Atomic::DerivedString(_, _)
                        | Atomic::UntypedAtomic(_)
                        | Atomic::AnyUri(_)
                ) {
                    return Err(Error::new(
                        ErrorCode::Xpty0004,
                        "expected trace label",
                    ));
                }
            }
            // Hosts may supply a trace sink. The core has no output
            // stream.
            if let Some(result) = host.and_then(|h| h.call(qn, vals, ctx)) {
                result?;
            }
            Ok(input.clone())
        }
        ("true", []) => Ok(Sequence::from(Atomic::boolean(true))),
        ("false", []) => Ok(Sequence::from(Atomic::boolean(false))),
        ("root", []) => {
            let node = ctx.require_context_node()?;
            Ok(Sequence::from(root_node(node, ctx)?))
        }
        ("root", [arg]) => {
            if arg.is_empty() {
                return Ok(Sequence::empty());
            }
            Ok(Sequence::from(root_node(single_node(arg)?, ctx)?))
        }
        ("boolean", [arg]) => {
            Ok(Sequence::from(Atomic::boolean(arg.effective_boolean_value()?)))
        }
        ("not", [arg]) => Ok(Sequence::from(Atomic::boolean(
            !arg.effective_boolean_value()?,
        ))),
        ("count", [arg]) => {
            Ok(Sequence::from(Atomic::integer(arg.len() as i64)))
        }
        ("empty", [arg]) => {
            Ok(Sequence::from(Atomic::boolean(arg.is_empty())))
        }
        ("exists", [arg]) => {
            Ok(Sequence::from(Atomic::boolean(!arg.is_empty())))
        }
        ("head", [arg]) => {
            Ok(arg.first().cloned().map(Sequence::one).unwrap_or_default())
        }
        ("tail", [arg]) => Ok(arg.iter().skip(1).cloned().collect()),
        ("reverse", [arg]) => {
            let mut v: Vec<Item> = arg.iter().cloned().collect();
            v.reverse();
            Ok(v.into_iter().collect())
        }
        ("subsequence", [seq, start] | [seq, start, _]) => {
            let (first, end) = subsequence_window(start, vals.get(2), ctx)?;
            let offset = |p: i128| (p - 1).min(seq.len() as i128) as usize;
            Ok(seq
                .iter()
                .skip(offset(first))
                .take(offset(end).saturating_sub(offset(first)))
                .cloned()
                .collect())
        }
        ("string", []) => {
            let item = ctx.require_context_item()?;
            Ok(Sequence::from(Atomic::string(&ctx.item_string(item)?)))
        }
        ("string", [arg]) if arg.len() > 1 => Err(Error::new(
            ErrorCode::Xpty0004,
            "string expects at most one item",
        )),
        ("string", [arg])
            if matches!(arg.first(), Some(Item::JNode(n))
                if n.value().len() != 1) =>
        {
            let Some(Item::JNode(n)) = arg.first() else { unreachable!() };
            if n.value().is_empty() {
                return Ok(Sequence::from(Atomic::string("")));
            }
            Err(Error::new(
                ErrorCode::Xpty0004,
                "string expects at most one item",
            ))
        }
        ("string", [arg]) => match arg.first() {
            None => Ok(Sequence::from(Atomic::string(""))),
            Some(item) => {
                Ok(Sequence::from(Atomic::string(&ctx.item_string(item)?)))
            }
        },
        ("concat", list) if list.len() >= 2 => {
            let mut out = String::new();
            for seq in list {
                append_concat(&mut out, seq, ctx)?;
            }
            Ok(Sequence::from(Atomic::string(&out)))
        }
        ("string-join", [seq]) => {
            let mut out = String::new();
            for item in seq.iter() {
                out.push_str(&ctx.item_string(item)?);
            }
            Ok(Sequence::from(Atomic::string(&out)))
        }
        ("string-join", [seq, sep]) => {
            let sep_str = string_arg(sep, ctx)?;
            let mut out = String::new();
            for (idx, item) in seq.iter().enumerate() {
                if idx > 0 {
                    out.push_str(&sep_str);
                }
                out.push_str(&ctx.item_string(item)?);
            }
            Ok(Sequence::from(Atomic::string(&out)))
        }
        ("string-length", []) => {
            let s = ctx.item_string(ctx.require_context_item()?)?;
            Ok(Sequence::from(Atomic::integer(s.chars().count() as i64)))
        }
        ("string-length", [arg]) => {
            let s = opt_string(arg, ctx)?;
            Ok(Sequence::from(Atomic::integer(s.chars().count() as i64)))
        }
        ("normalize-space", []) => {
            let s = ctx.item_string(ctx.require_context_item()?)?;
            Ok(Sequence::from(Atomic::String(normalize_space(&s).into())))
        }
        ("normalize-space", [arg]) => {
            let s = opt_string(arg, ctx)?;
            Ok(Sequence::from(Atomic::String(normalize_space(&s).into())))
        }
        ("default-language", []) => Ok(Sequence::from(Atomic::DerivedString(
            "en".into(),
            crate::xdm::DerivedStringType::Language,
        ))),
        ("available-environment-variables", []) => Ok(ctx
            .environment
            .iter()
            .flat_map(|env| env.keys())
            .map(|key| Item::from(Atomic::string(key)))
            .collect()),
        ("environment-variable", [key]) => {
            let name = string_arg(key, ctx)?;
            Ok(ctx
                .environment
                .as_ref()
                .and_then(|env| env.get(&name))
                .map(|value| Sequence::from(Atomic::string(value)))
                .unwrap_or_default())
        }
        ("normalize-unicode", [_] | [_, _]) => {
            functions::normalize_unicode(vals, ctx)
        }
        ("collection" | "uri-collection", [] | [_]) => {
            let uri = match vals.first().filter(|arg| !arg.is_empty()) {
                Some(uri) => {
                    let raw = string_arg(uri, ctx)?;
                    let base = ctx.static_ctx.base_uri();
                    Some(uri::resolve_ref(&raw, base).map_err(|_| {
                        Error::new(
                            ErrorCode::Fodc0004,
                            format!("invalid collection URI {raw:?}"),
                        )
                    })?)
                }
                None => None,
            };
            if let Some(res) = host.and_then(|h| h.call(qn, vals, ctx)) {
                return res;
            }
            if let Some(items) = ctx.find_collection(uri.as_deref()) {
                if local == "collection" {
                    return Ok(items.clone());
                }
                let mut out = Sequence::empty();
                for node in items.iter().filter_map(Item::as_node) {
                    if let Some(u) = ctx.view(node.doc_id())?.document().url()
                    {
                        out.push(Item::from(Atomic::any_uri(u)));
                    }
                }
                return Ok(out);
            }
            if ctx.sandboxed {
                return Err(untrusted(uri.as_deref().unwrap_or("")));
            }
            let uris = ctx
                .text
                .as_ref()
                .and_then(|t| t.collection(uri.as_deref()))
                .ok_or_else(|| {
                    Error::new(ErrorCode::Fodc0002, "collection unavailable")
                })?;
            uris.iter()
                .map(|uri| {
                    if local == "uri-collection" {
                        return Ok(Item::from(Atomic::any_uri(uri)));
                    }
                    #[cfg(feature = "xml")]
                    return uri::doc(uri, ctx).map(Item::Node);
                    #[cfg(not(feature = "xml"))]
                    return ctx
                        .docs
                        .find_url(uri)
                        .and_then(|id| {
                            let root = ctx.docs.get(id)?.document_node();
                            Some(Item::Node(Node::dom(id, root)))
                        })
                        .ok_or_else(|| {
                            Error::new(ErrorCode::Fodc0002, "no document")
                        });
                })
                .collect()
        }
        ("function-lookup", [name, arity]) => {
            functions::lookup(name, arity, ctx, host)
        }
        (
            "local-name-from-QName"
            | "namespace-uri-from-QName"
            | "prefix-from-QName",
            [arg],
        ) => {
            if arg.is_empty() {
                return Ok(Sequence::empty());
            }
            let q = match single_atomic(arg, ctx)? {
                Atomic::QName(q) => q,
                Atomic::UntypedAtomic(_) => {
                    return Err(Error::new(
                        ErrorCode::Xpty0117,
                        "cannot promote untypedAtomic to QName",
                    ));
                }
                _ => {
                    return Err(Error::new(
                        ErrorCode::Xpty0004,
                        "expected QName",
                    ));
                }
            };
            let name = q.as_name();
            Ok(match local {
                "local-name-from-QName" => {
                    Sequence::from(Atomic::DerivedString(
                        name.local_name().into(),
                        crate::xdm::DerivedStringType::NcName,
                    ))
                }
                "namespace-uri-from-QName" => {
                    Sequence::from(Atomic::any_uri(name.uri()))
                }
                _ => name
                    .prefix()
                    .filter(|p| !p.is_empty())
                    .map(|s| {
                        Sequence::from(Atomic::DerivedString(
                            s.into(),
                            crate::xdm::DerivedStringType::NcName,
                        ))
                    })
                    .unwrap_or_default(),
            })
        }
        ("encode-for-uri" | "iri-to-uri" | "escape-html-uri", [arg]) => Ok(
            Sequence::from(functions::escape(local, &opt_string(arg, ctx)?)),
        ),
        (
            "contains" | "starts-with" | "ends-with" | "substring-before"
            | "substring-after" | "contains-token" | "deep-equal" | "index-of",
            [_, _, collation],
        )
        | (
            "min" | "max" | "distinct-values" | "collation-key",
            [_, collation],
        ) => match collation::resolve_arg(collation, ctx)? {
            collation::Collation::Codepoint => {
                eval_engine_call(qn, &vals[..vals.len() - 1], ctx, host)
            }
            other if local == "deep-equal" => {
                Ok(Sequence::from(Atomic::boolean(deep_equal_seq(
                    &vals[0], &vals[1], ctx, &other,
                )?)))
            }
            other => collation::call(local, vals, &other, ctx).unwrap_or_else(
                || {
                    Err(Error::new(
                        ErrorCode::Foch0002,
                        "unsupported collation",
                    ))
                },
            ),
        },
        ("collation-key", [_]) => {
            collation::call(local, vals, &collation::Collation::Codepoint, ctx)
                .unwrap_or_else(|| Ok(Sequence::empty()))
        }
        ("codepoint-equal", [a, b]) => {
            if a.is_empty() || b.is_empty() {
                return Ok(Sequence::empty());
            }
            Ok(Sequence::from(Atomic::boolean(
                opt_string(a, ctx)? == opt_string(b, ctx)?,
            )))
        }
        ("contains-token", [items, token]) => {
            let token = opt_string(token, ctx)?;
            let token = token.trim_matches([' ', '\t', '\n', '\r']);
            for i in items.iter() {
                if !token.is_empty()
                    && ctx
                        .item_string(i)?
                        .split([' ', '\t', '\n', '\r'])
                        .any(|s| s == token)
                {
                    return Ok(Sequence::from(Atomic::boolean(true)));
                }
            }
            Ok(Sequence::from(Atomic::boolean(false)))
        }
        ("contains", [hay, needle]) => {
            let h = opt_string(hay, ctx)?;
            let n = opt_string(needle, ctx)?;
            Ok(Sequence::from(Atomic::boolean(h.contains(&n))))
        }
        ("starts-with", [hay, prefix]) => {
            let h = opt_string(hay, ctx)?;
            let p = opt_string(prefix, ctx)?;
            Ok(Sequence::from(Atomic::boolean(h.starts_with(&p))))
        }
        ("ends-with", [hay, suffix]) => {
            let h = opt_string(hay, ctx)?;
            let s = opt_string(suffix, ctx)?;
            Ok(Sequence::from(Atomic::boolean(h.ends_with(&s))))
        }
        ("upper-case", [arg]) => {
            let s = opt_string(arg, ctx)?;
            Ok(Sequence::from(Atomic::string(&s.to_uppercase())))
        }
        ("lower-case", [arg]) => {
            let s = opt_string(arg, ctx)?;
            Ok(Sequence::from(Atomic::string(&s.to_lowercase())))
        }
        ("substring", [src, start] | [src, start, _])
            if !ctx.static_ctx.xpath31 =>
        {
            let s = opt_string(src, ctx)?;
            let (first, end) = subsequence_window(start, vals.get(2), ctx)?;
            let clamp = |n: i128| usize::try_from(n).unwrap_or(usize::MAX);
            let part: String = s
                .chars()
                .skip(clamp(first - 1))
                .take(clamp((end - first).max(0)))
                .collect();
            Ok(Sequence::from(Atomic::string(&part)))
        }
        ("substring", [src, start]) => {
            let s = opt_string(src, ctx)?;
            let st = round_xpath_f64(single_atomic(start, ctx)?.to_f64()?);
            Ok(Sequence::from(Atomic::string(&xpath_substring(&s, st, None))))
        }
        ("substring", [src, start, len]) => {
            let s = opt_string(src, ctx)?;
            let st = round_xpath_f64(single_atomic(start, ctx)?.to_f64()?);
            let l = round_xpath_f64(single_atomic(len, ctx)?.to_f64()?);
            Ok(Sequence::from(Atomic::string(&xpath_substring(
                &s,
                st,
                Some(l),
            ))))
        }
        ("substring-before", [src, delim]) => {
            let s = opt_string(src, ctx)?;
            let d = opt_string(delim, ctx)?;
            let res = if d.is_empty() {
                ""
            } else {
                s.split_once(&d).map_or("", |(b, _)| b)
            };
            Ok(Sequence::from(Atomic::string(res)))
        }
        ("substring-after", [src, delim]) => {
            let s = opt_string(src, ctx)?;
            let d = opt_string(delim, ctx)?;
            let res = if d.is_empty() {
                s.as_str()
            } else {
                s.split_once(&d).map_or("", |(_, a)| a)
            };
            Ok(Sequence::from(Atomic::string(res)))
        }
        ("translate", [src, map, trans]) => {
            let s = opt_string(src, ctx)?;
            let m: Vec<char> = string_arg(map, ctx)?.chars().collect();
            let t: Vec<char> = string_arg(trans, ctx)?.chars().collect();
            let mut out = String::with_capacity(s.len());
            for ch in s.chars() {
                if let Some(pos) = m.iter().position(|&c| c == ch) {
                    if let Some(&rep) = t.get(pos) {
                        out.push(rep);
                    }
                } else {
                    out.push(ch);
                }
            }
            Ok(Sequence::from(Atomic::string(&out)))
        }
        ("number", [] | [_]) => {
            let atoms = match vals.first() {
                Some(arg) => {
                    ctx.docs.atomize_sequence(arg, ctx.atomization)?
                }
                None => ctx.docs.atomize_item(
                    ctx.require_context_item()?,
                    ctx.atomization,
                )?,
            };
            let f = match atoms.as_slice() {
                [] => f64::NAN,
                [Atomic::Boolean(b)] => u8::from(*b) as f64,
                [a] => a.to_f64().unwrap_or(f64::NAN),
                _ => {
                    return Err(Error::new(
                        ErrorCode::Xpty0004,
                        "number expects at most one atomic value",
                    ));
                }
            };
            Ok(Sequence::from(Atomic::double(f)))
        }
        (
            "abs" | "floor" | "ceiling" | "round" | "round-half-to-even",
            [arg],
        )
        | ("round" | "round-half-to-even", [arg, _]) => {
            if arg.is_empty() {
                return Ok(Sequence::empty());
            }
            let precision = match vals.get(1) {
                None => 0,
                Some(p) => match single_atomic(p, ctx)? {
                    Atomic::Integer(i) => i.as_i64().ok_or_else(|| {
                        Error::new(ErrorCode::Foar0002, "precision overflow")
                    })?,
                    _ => {
                        return Err(Error::new(
                            ErrorCode::Xpty0004,
                            "expected integer precision",
                        ));
                    }
                },
            };
            numeric::unary(local, single_atomic(arg, ctx)?, precision)
                .map(Sequence::from)
        }
        ("sum" | "avg" | "min" | "max", [_]) | ("sum", [_, _]) => {
            numeric::aggregate(local, vals, ctx)
        }
        ("name", []) => node_name_str(ctx.require_context_node()?, ctx, true),
        ("name", [arg]) => match arg.first() {
            None => Ok(Sequence::from(Atomic::string(""))),
            Some(Item::Node(n)) => node_name_str(n, ctx, true),
            _ => Err(Error::new(ErrorCode::Xpty0004, "expected node")),
        },
        ("local-name", []) => {
            node_name_str(ctx.require_context_node()?, ctx, false)
        }
        ("local-name", [arg]) => match arg.first() {
            None => Ok(Sequence::from(Atomic::string(""))),
            Some(Item::Node(n)) => node_name_str(n, ctx, false),
            _ => Err(Error::new(ErrorCode::Xpty0004, "expected node")),
        },
        ("namespace-uri", []) => node_ns_uri(ctx.require_context_node()?, ctx),
        ("namespace-uri", [arg]) => match arg.first() {
            None => Ok(Sequence::from(Atomic::any_uri(""))),
            Some(Item::Node(n)) => node_ns_uri(n, ctx),
            _ => Err(Error::new(ErrorCode::Xpty0004, "expected node")),
        },
        ("data", []) => {
            let item = ctx.require_context_item()?;
            Ok(ctx
                .docs
                .atomize_item(item, ctx.atomization)?
                .into_iter()
                .map(Item::Atomic)
                .collect())
        }
        ("data", [arg]) => Ok(ctx
            .docs
            .atomize_sequence(arg, ctx.atomization)?
            .into_iter()
            .map(Item::Atomic)
            .collect()),
        ("current", []) => {
            let item = ctx.current_item.as_ref().ok_or_else(|| {
                Error::new(ErrorCode::Xpdy0002, "current() item is absent")
            })?;
            Ok(Sequence::one(item.clone()))
        }
        ("current-group", []) => ctx.current_group.clone().ok_or_else(|| {
            Error::new(ErrorCode::Xtde1061, "no current group")
        }),
        ("current-grouping-key", []) => {
            ctx.current_grouping_key.clone().ok_or_else(|| {
                Error::new(ErrorCode::Xtde1071, "no current grouping key")
            })
        }
        ("distinct-values", [arg]) => {
            let atoms = ctx.docs.atomize_sequence(arg, ctx.atomization)?;
            let mut out: Vec<Atomic> = Vec::new();
            // Strings and numbers are found by hash. Other types can be
            // equal in ways the hash does not cover, such as times in
            // different zones.
            let mut seen: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
            let mut rest: Vec<usize> = Vec::new();
            for a in atoms {
                let hashed = matches!(
                    a,
                    Atomic::String(_)
                        | Atomic::DerivedString(..)
                        | Atomic::UntypedAtomic(_)
                        | Atomic::AnyUri(_)
                ) || a.atomic_type().is_numeric();
                let known = if hashed {
                    // Equal numbers of any two types round to one
                    // float.
                    let hash = if a.atomic_type().is_numeric() {
                        let n = a.to_f64()? as f32;
                        u64::from(match n {
                            n if n.is_nan() => f32::NAN.to_bits(),
                            n => (n + 0.0).to_bits(),
                        })
                    } else {
                        crate::xdm::map::key_hash(&a)
                    };
                    seen.entry(hash).or_default()
                } else {
                    &mut rest
                };
                if !known.iter().any(|&i| equal_values(&out[i], &a)) {
                    known.push(out.len());
                    out.push(a);
                }
            }
            Ok(out.into_iter().map(Item::Atomic).collect())
        }
        ("index-of", [seq, search]) => {
            let target = single_atomic(search, ctx)?;
            let mut out = Sequence::empty();
            for (idx, atom) in ctx
                .docs
                .atomize_sequence(seq, ctx.atomization)?
                .iter()
                .enumerate()
            {
                if value_matches(atom, &target) {
                    out.push(Item::from(Atomic::integer((idx + 1) as i64)));
                }
            }
            Ok(out)
        }
        ("deep-equal", [a, b]) => {
            let ok =
                deep_equal_seq(a, b, ctx, &collation::Collation::Codepoint)?;
            Ok(Sequence::from(Atomic::boolean(ok)))
        }
        ("insert-before", [target, pos, inserts]) => {
            let p = single_atomic(pos, ctx)?.to_f64()? as i64;
            let idx =
                if p <= 1 { 0 } else { ((p - 1) as usize).min(target.len()) };
            let mut items: Vec<Item> = target.iter().cloned().collect();
            let ins: Vec<Item> = inserts.iter().cloned().collect();
            items.splice(idx..idx, ins);
            Ok(items.into_iter().collect())
        }
        ("remove", [target, pos]) => {
            let Some(p) =
                integer_argument(single_atomic(pos, ctx)?, ctx)?.as_i64()
            else {
                return Ok(target.clone());
            };
            if p < 1 || (p as usize) > target.len() {
                return Ok(target.clone());
            }
            let drop_idx = (p - 1) as usize;
            Ok(target
                .iter()
                .enumerate()
                .filter(|&(i, _)| i != drop_idx)
                .map(|(_, item)| item.clone())
                .collect())
        }
        ("zero-or-one", [arg]) => {
            if arg.len() > 1 {
                return Err(Error::new(
                    ErrorCode::Forg0003,
                    "fn:zero-or-one called with a sequence of more than one item",
                ));
            }
            Ok(arg.clone())
        }
        ("one-or-more", [arg]) => {
            if arg.is_empty() {
                return Err(Error::new(
                    ErrorCode::Forg0004,
                    "fn:one-or-more called with an empty sequence",
                ));
            }
            Ok(arg.clone())
        }
        ("exactly-one", [arg]) => {
            if arg.len() != 1 {
                return Err(Error::new(
                    ErrorCode::Forg0005,
                    "fn:exactly-one called with a sequence whose length is not 1",
                ));
            }
            Ok(arg.clone())
        }
        ("codepoints-to-string", [arg]) => {
            let mut s = String::new();
            for atom in ctx.docs.atomize_sequence(arg, ctx.atomization)? {
                let cp = integer_argument(atom, ctx)?.as_i64().ok_or_else(
                    || {
                        Error::new(
                            ErrorCode::Foch0001,
                            "codepoint out of range",
                        )
                    },
                )?;
                let ch = xpath_codepoint(i128::from(cp), ctx)?;
                s.push(ch);
            }
            Ok(Sequence::from(Atomic::string(&s)))
        }
        ("string-to-codepoints", [arg]) => {
            let s = opt_string(arg, ctx)?;
            Ok(s.chars()
                .map(|c| Item::from(Atomic::integer(c as u32 as i64)))
                .collect())
        }
        ("compare", [a, b] | [a, b, _]) => {
            let collation = match vals.get(2) {
                Some(uri) if !uri.is_empty() => {
                    collation::resolve_arg(uri, ctx)?
                }
                _ => collation::Collation::Codepoint,
            };
            if a.is_empty() || b.is_empty() {
                return Ok(Sequence::empty());
            }
            let a = single_atomic(a, ctx)?;
            let b = single_atomic(b, ctx)?;
            let order = if ctx.static_ctx.xpath31 {
                let string = |v: Atomic| match v {
                    Atomic::String(s)
                    | Atomic::DerivedString(s, _)
                    | Atomic::AnyUri(s)
                    | Atomic::UntypedAtomic(s) => Ok(s),
                    _ => Err(Error::new(
                        ErrorCode::Xpty0004,
                        "compare requires strings",
                    )),
                };
                collation.compare(&string(a)?, &string(b)?)
            } else if matches!(a, Atomic::DateTime(_))
                || matches!(b, Atomic::DateTime(_))
            {
                compare_atomic(&a, &b, false)?.ok_or_else(|| {
                    Error::new(ErrorCode::Xpty0004, "unordered values")
                })?
            } else {
                collation.compare(&a.to_xpath_string(), &b.to_xpath_string())
            };
            let ord = match order {
                Ordering::Less => -1,
                Ordering::Equal => 0,
                Ordering::Greater => 1,
            };
            Ok(Sequence::from(Atomic::integer(ord)))
        }
        ("format-integer", [_, _] | [_, _, _]) => picture::integer(vals, ctx),
        (
            "format-date" | "format-time" | "format-dateTime",
            [_, _] | [_, _, _, _, _],
        ) => picture::date(local, vals, ctx),
        ("format-number", [_, _] | [_, _, _]) => {
            picture::number::format_number(vals, ctx)
        }
        ("QName", [uri, name]) => {
            let uri = opt_string(uri, ctx)?;
            cast::qname(&string_arg(name, ctx)?, Some(&uri), ctx)
                .map(Sequence::from)
        }
        ("function-arity", [f]) => {
            let item = single_item(f)?;
            Ok(Sequence::from(Atomic::integer(
                item_function_arity(item)? as i64
            )))
        }
        ("function-name", [f]) => {
            let item = single_item(f)?;
            match item {
                Item::Function(func) => match func.name() {
                    Some(n) => Ok(Sequence::from(Atomic::QName(n.clone()))),
                    None => Ok(Sequence::empty()),
                },
                Item::Map(_) | Item::Array(_) => Ok(Sequence::empty()),
                _ => Err(Error::new(
                    ErrorCode::Xpty0004,
                    "expected function item",
                )),
            }
        }
        ("apply", [func, arr]) => {
            let fitem = single_item(func)?;
            let a = single_array(arr)?;
            let arity = item_function_arity(fitem)?;
            if arity < a.len() && !ctx.static_ctx.xpath31 {
                // Arguments beyond the last parameter do not count.
                let args = &a.members()[..arity];
                return eval_call_item(fitem, args, ctx, host);
            }
            if arity != a.len() {
                return Err(Error::new(
                    ErrorCode::Foap0001,
                    "argument array length differs from function arity",
                ));
            }
            eval_call_item(fitem, a.members(), ctx, host)
        }
        ("for-each", [seq, action]) => {
            let fitem = single_item(action)?;
            let mut out = Sequence::empty();
            for item in seq.iter() {
                let res = eval_call_item(
                    fitem,
                    &[Sequence::one(item.clone())],
                    ctx,
                    host,
                )?;
                out = out.concat(res);
            }
            Ok(out)
        }
        ("filter", [seq, pred]) => {
            let fitem = single_item(pred)?;
            let arity = item_function_arity(fitem)?;
            if arity > 2 || (ctx.static_ctx.xpath31 && arity != 1) {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    "filter predicate takes at most two arguments",
                ));
            }
            let mut out = Sequence::empty();
            for (index, item) in seq.iter().enumerate() {
                let args = [
                    Sequence::one(item.clone()),
                    Sequence::from(Atomic::integer(index as i64 + 1)),
                ];
                let res = eval_call_item(fitem, &args[..arity], ctx, host)?;
                if ctx.static_ctx.xpath31 && res.is_empty() {
                    return Err(Error::new(
                        ErrorCode::Xpty0004,
                        "filter predicate must return a boolean",
                    ));
                }
                if predicate_value(&res, ctx)? {
                    out.push(item.clone());
                }
            }
            Ok(out)
        }
        ("fold-left", [seq, zero, action]) => {
            let fitem = single_item(action)?;
            let mut acc = zero.clone();
            for item in seq.iter() {
                acc = eval_call_item(
                    fitem,
                    &[acc, Sequence::one(item.clone())],
                    ctx,
                    host,
                )?;
            }
            Ok(acc)
        }
        ("fold-right", [seq, zero, action]) => {
            let fitem = single_item(action)?;
            let mut acc = zero.clone();
            let items: Vec<&Item> = seq.iter().collect();
            for item in items.into_iter().rev() {
                acc = eval_call_item(
                    fitem,
                    &[Sequence::one(item.clone()), acc],
                    ctx,
                    host,
                )?;
            }
            Ok(acc)
        }
        ("for-each-pair", [s1, s2, action]) => {
            let fitem = single_item(action)?;
            let mut out = Sequence::empty();
            for (a, b) in s1.iter().zip(s2.iter()) {
                let res = eval_call_item(
                    fitem,
                    &[Sequence::one(a.clone()), Sequence::one(b.clone())],
                    ctx,
                    host,
                )?;
                out = out.concat(res);
            }
            Ok(out)
        }
        ("sort", [input]) => {
            let col = sort_collation(&Sequence::empty(), ctx)?;
            let mut items: Vec<Item> = input.iter().cloned().collect();
            sort_with_keys(&mut items, None, &col, ctx, host)?;
            Ok(items.into_iter().collect())
        }
        ("sort", [input, collation]) => {
            let col = sort_collation(collation, ctx)?;
            let mut items: Vec<Item> = input.iter().cloned().collect();
            sort_with_keys(&mut items, None, &col, ctx, host)?;
            Ok(items.into_iter().collect())
        }
        ("sort", [input, collation, key_fn]) => {
            let col = sort_collation(collation, ctx)?;
            let fitem = single_item(key_fn)?;
            let mut items: Vec<Item> = input.iter().cloned().collect();
            sort_with_keys(&mut items, Some(fitem), &col, ctx, host)?;
            Ok(items.into_iter().collect())
        }
        ("matches", [input, pat]) => {
            let s = opt_string(input, ctx)?;
            let p = single_atomic(pat, ctx)?.to_xpath_string();
            let re = crate::xpath::regex::Regex::compile_with(
                &p,
                "",
                ctx.static_ctx.xpath31,
            )?;
            Ok(Sequence::from(Atomic::boolean(re.test(&s)?)))
        }
        ("matches", [input, pat, flags]) => {
            let s = opt_string(input, ctx)?;
            let p = single_atomic(pat, ctx)?.to_xpath_string();
            let f = single_atomic(flags, ctx)?.to_xpath_string();
            let re = crate::xpath::regex::Regex::compile_with(
                &p,
                &f,
                ctx.static_ctx.xpath31,
            )?;
            Ok(Sequence::from(Atomic::boolean(re.test(&s)?)))
        }
        ("replace", [input, pat, rep]) => {
            let s = opt_string(input, ctx)?;
            let p = single_atomic(pat, ctx)?.to_xpath_string();
            let r = single_atomic(rep, ctx)?.to_xpath_string();
            let re = crate::xpath::regex::Regex::compile_with(
                &p,
                "",
                ctx.static_ctx.xpath31,
            )?;
            Ok(Sequence::from(Atomic::string(&re.replace(&s, &r)?)))
        }
        ("replace", [input, pat, rep, flags]) => {
            let s = opt_string(input, ctx)?;
            let p = single_atomic(pat, ctx)?.to_xpath_string();
            let r = single_atomic(rep, ctx)?.to_xpath_string();
            let f = single_atomic(flags, ctx)?.to_xpath_string();
            let re = crate::xpath::regex::Regex::compile_with(
                &p,
                &f,
                ctx.static_ctx.xpath31,
            )?;
            Ok(Sequence::from(Atomic::string(&re.replace(&s, &r)?)))
        }
        ("tokenize", [input, rest @ ..])
            if rest
                .first()
                .is_none_or(|p| p.is_empty() && !ctx.static_ctx.xpath31) =>
        {
            let s = opt_string(input, ctx)?;
            Ok(s.split([' ', '\t', '\r', '\n'])
                .filter(|t| !t.is_empty())
                .map(|t| Item::from(Atomic::string(t)))
                .collect())
        }
        ("tokenize", [input, pat]) => {
            let s = opt_string(input, ctx)?;
            let p = single_atomic(pat, ctx)?.to_xpath_string();
            let re = crate::xpath::regex::Regex::compile_with(
                &p,
                "",
                ctx.static_ctx.xpath31,
            )?;
            Ok(re
                .tokenize(&s)?
                .into_iter()
                .map(|t| Item::from(Atomic::string(&t)))
                .collect())
        }
        ("tokenize", [input, pat, flags]) => {
            let s = opt_string(input, ctx)?;
            let p = single_atomic(pat, ctx)?.to_xpath_string();
            let f = single_atomic(flags, ctx)?.to_xpath_string();
            let re = crate::xpath::regex::Regex::compile_with(
                &p,
                &f,
                ctx.static_ctx.xpath31,
            )?;
            Ok(re
                .tokenize(&s)?
                .into_iter()
                .map(|t| Item::from(Atomic::string(&t)))
                .collect())
        }
        ("regex-group", [arg]) => {
            let key = single_atomic(arg, ctx)?;
            let group = if key.atomic_type().is_numeric() {
                let index = key.to_f64()?;
                if index < 0.0 {
                    None
                } else {
                    ctx.regex_groups
                        .get(index as usize)
                        .and_then(Option::as_ref)
                }
            } else {
                let name = key.to_xpath_string();
                ctx.regex_groups
                    .iter()
                    .flatten()
                    .find(|c| c.name.as_deref() == Some(&name))
            };
            Ok(Sequence::from(Atomic::string(group.map_or("", |c| &c.value))))
        }
        ("regex-groups", []) => {
            let mut groups = XdmMap::new();
            for (i, capture) in ctx.regex_groups.iter().enumerate().skip(1) {
                let Some(c) = capture else {
                    continue;
                };
                let mut record = XdmMap::new();
                let nr = Atomic::integer(i as i64);
                let name = c.name.as_deref().map(Atomic::string);
                record.insert(
                    Atomic::string("value"),
                    Sequence::from(Atomic::string(&c.value)),
                );
                record.insert(
                    Atomic::string("position"),
                    Sequence::from(Atomic::integer(c.position as i64)),
                );
                record
                    .insert(Atomic::string("nr"), Sequence::from(nr.clone()));
                record.insert(
                    Atomic::string("name"),
                    name.clone().map_or_else(Sequence::empty, Sequence::from),
                );
                groups.insert(
                    name.unwrap_or(nr),
                    Sequence::from(Item::from(record)),
                );
            }
            Ok(Sequence::from(Item::from(groups)))
        }
        ("parse-ietf-date", [arg]) => ietf::parse_date(arg, ctx),
        ("dateTime", [date, time]) => timezone::combine(date, time, ctx),
        ("implicit-timezone", []) => timezone::offset(0),
        (
            "timezone-from-date"
            | "timezone-from-time"
            | "timezone-from-dateTime",
            [_],
        )
        | (
            "adjust-date-to-timezone"
            | "adjust-time-to-timezone"
            | "adjust-dateTime-to-timezone",
            [_] | [_, _],
        ) => timezone::apply(local, vals, ctx),
        (_, [Sequence { .. }])
            if local.ends_with("-from-dateTime")
                && !ctx.static_ctx.xpath31
                && lacks_part(local, &vals[0]) =>
        {
            Ok(Sequence::empty())
        }
        ("year-from-dateTime", [arg]) | ("year-from-date", [arg]) => {
            dt_component(arg, ctx, |dt| Atomic::integer(dt.year))
        }
        ("month-from-dateTime", [arg]) | ("month-from-date", [arg]) => {
            dt_component(arg, ctx, |dt| Atomic::integer(dt.month as i64))
        }
        ("day-from-dateTime", [arg]) | ("day-from-date", [arg]) => {
            dt_component(arg, ctx, |dt| Atomic::integer(dt.day as i64))
        }
        ("hours-from-dateTime", [arg]) | ("hours-from-time", [arg]) => {
            dt_component(arg, ctx, |dt| Atomic::integer(dt.hour as i64))
        }
        ("minutes-from-dateTime", [arg]) | ("minutes-from-time", [arg]) => {
            dt_component(arg, ctx, |dt| Atomic::integer(dt.minute as i64))
        }
        ("seconds-from-dateTime", [arg]) | ("seconds-from-time", [arg]) => {
            dt_component(arg, ctx, |dt| {
                seconds(dt.second.into(), dt.fraction, false)
            })
        }
        ("years-from-duration", [arg]) => dur_component(arg, ctx, |d| {
            let y = (d.months / 12) as i64;
            Atomic::integer(if d.negative { -y } else { y })
        }),
        ("months-from-duration", [arg]) => dur_component(arg, ctx, |d| {
            let m = (d.months % 12) as i64;
            Atomic::integer(if d.negative { -m } else { m })
        }),
        ("days-from-duration", [arg]) => dur_component(arg, ctx, |d| {
            let days = (d.seconds / 86_400) as i64;
            Atomic::integer(if d.negative { -days } else { days })
        }),
        ("hours-from-duration", [arg]) => dur_component(arg, ctx, |d| {
            let h = ((d.seconds % 86_400) / 3_600) as i64;
            Atomic::integer(if d.negative { -h } else { h })
        }),
        ("minutes-from-duration", [arg]) => dur_component(arg, ctx, |d| {
            let m = ((d.seconds % 3_600) / 60) as i64;
            Atomic::integer(if d.negative { -m } else { m })
        }),
        ("seconds-from-duration", [arg]) => dur_component(arg, ctx, |d| {
            seconds(d.seconds % 60, d.fraction, d.negative)
        }),
        _ => {
            if let Some(res) = host.and_then(|h| h.call(qn, vals, ctx)) {
                return res;
            }
            Err(Error::new(
                ErrorCode::Xpst0017,
                format!("unknown function fn:{local}/{}", vals.len()),
            ))
        }
    }
}

fn single_map(seq: &Sequence) -> Result<&XdmMap> {
    if seq.len() != 1 {
        return Err(Error::new(ErrorCode::Xpty0004, "expected map item"));
    }
    seq.first()
        .and_then(Item::as_map)
        .ok_or_else(|| Error::new(ErrorCode::Xpty0004, "expected map item"))
}

fn single_array(seq: &Sequence) -> Result<&XdmArray> {
    if seq.len() != 1 {
        return Err(Error::new(ErrorCode::Xpty0004, "expected array item"));
    }
    seq.first()
        .and_then(Item::as_array)
        .ok_or_else(|| Error::new(ErrorCode::Xpty0004, "expected array item"))
}

fn single_item(seq: &Sequence) -> Result<&Item> {
    if seq.len() != 1 {
        return Err(Error::new(
            ErrorCode::Xpty0004,
            format!("expected single item, got {}", seq.len()),
        ));
    }
    Ok(seq.first().unwrap())
}

fn eval_map_fn<'g>(
    local: &str,
    vals: &[Sequence],
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    match (local, vals) {
        ("size", [m]) => {
            Ok(Sequence::from(Atomic::integer(single_map(m)?.len() as i64)))
        }
        ("keys", [m]) => Ok(single_map(m)?
            .entries()
            .iter()
            .map(|(k, _)| Item::from(k.clone()))
            .collect()),
        ("contains", [m, k]) => {
            let key = single_atomic(k, ctx)?;
            Ok(Sequence::from(Atomic::boolean(
                single_map(m)?.contains_key(&key),
            )))
        }
        ("get", [m, k]) => {
            let key = single_atomic(k, ctx)?;
            Ok(single_map(m)?.get(&key).cloned().unwrap_or_default())
        }
        ("put", [m, k, v]) => {
            let key = single_atomic(k, ctx)?;
            Ok(Sequence::from(Item::from(single_map(m)?.put(key, v.clone()))))
        }
        ("remove", [m, ks]) => {
            let map = single_map(m)?;
            let remove_keys =
                ctx.docs.atomize_sequence(ks, ctx.atomization)?;
            let mut out = map.clone().without_label();
            for key in &remove_keys {
                out.remove(key);
            }
            Ok(Sequence::from(Item::from(out)))
        }
        ("merge", [maps]) => {
            let mut out = XdmMap::new();
            for item in maps.iter() {
                let m = item.as_map().ok_or_else(|| {
                    Error::new(
                        ErrorCode::Xpty0004,
                        "map:merge expects a sequence of maps",
                    )
                })?;
                for (k, v) in m.entries() {
                    if !out.contains_key(k) {
                        out.insert(k.clone(), v.clone());
                    }
                }
            }
            Ok(Sequence::from(Item::from(out)))
        }
        ("for-each", [m, action]) => {
            let map = single_map(m)?;
            let fitem = single_item(action)?;
            let mut out = Sequence::empty();
            for (k, v) in map.entries() {
                let res = eval_call_item(
                    fitem,
                    &[Sequence::from(k.clone()), v.clone()],
                    ctx,
                    host,
                )?;
                out = out.concat(res);
            }
            Ok(out)
        }
        ("filter", [m, pred]) => {
            let map = single_map(m)?;
            let fitem = single_item(pred)?;
            let mut out = XdmMap::new();
            for (k, v) in map.entries() {
                let res = eval_call_item(
                    fitem,
                    &[Sequence::from(k.clone()), v.clone()],
                    ctx,
                    host,
                )?;
                if res.effective_boolean_value()? {
                    out.insert(k.clone(), v.clone());
                }
            }
            Ok(Sequence::from(Item::from(out)))
        }
        ("entries", [m]) => {
            let map = single_map(m)?;
            Ok(map
                .entries()
                .iter()
                .map(|(k, v)| {
                    let mut entry = XdmMap::new();
                    entry.insert(k.clone(), v.clone());
                    Item::from(entry)
                })
                .collect())
        }
        _ => collections::map_call(local, vals, ctx).unwrap_or_else(|| {
            Err(Error::new(
                ErrorCode::Xpst0017,
                format!("unknown function map:{local}/{}", vals.len()),
            ))
        }),
    }
}

fn predicate_value(
    result: &Sequence,
    ctx: &DynamicContext<'_, '_>,
) -> Result<bool> {
    if result.is_empty() {
        return Ok(false);
    }
    match single_atomic(result, ctx)? {
        Atomic::Boolean(b) => Ok(b),
        Atomic::UntypedAtomic(s) => parse_bool(&s),
        _ => Err(Error::new(
            ErrorCode::Xpty0004,
            "filter predicate must return xs:boolean?",
        )),
    }
}

fn eval_array_fn<'g>(
    local: &str,
    vals: &[Sequence],
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    match (local, vals) {
        ("size", [a]) => {
            Ok(Sequence::from(Atomic::integer(single_array(a)?.len() as i64)))
        }
        ("get", [a, idx]) => {
            let i = array_index(single_atomic(idx, ctx)?, ctx)?;
            array_get_1based(single_array(a)?, i)
        }
        ("head", [a]) => array_get_1based(single_array(a)?, 1),
        ("tail", [a]) => {
            let arr = single_array(a)?;
            if arr.is_empty() {
                return Err(Error::new(
                    ErrorCode::Foay0001,
                    "array:tail on empty array",
                ));
            }
            Ok(Sequence::from(Item::from(XdmArray::from_members(
                arr.members()[1..].to_vec(),
            ))))
        }
        ("flatten", [seq]) => {
            let mut out = Sequence::empty();
            for item in seq.iter() {
                match item {
                    Item::Array(arr) => out = out.concat(arr.flatten()),
                    other => out.push(other.clone()),
                }
            }
            Ok(out)
        }
        ("reverse", [a]) => {
            let mut members = single_array(a)?.members().to_vec();
            members.reverse();
            Ok(Sequence::from(Item::from(XdmArray::from_members(members))))
        }
        ("append", [a, v]) => {
            let mut members = single_array(a)?.members().to_vec();
            members.push(v.clone());
            Ok(Sequence::from(Item::from(XdmArray::from_members(members))))
        }
        ("for-each", [a, action]) => {
            let arr = single_array(a)?;
            let fitem = single_item(action)?;
            let mut out = Vec::with_capacity(arr.len());
            for m in arr.members() {
                out.push(eval_call_item(
                    fitem,
                    core::slice::from_ref(m),
                    ctx,
                    host,
                )?);
            }
            Ok(Sequence::from(Item::from(XdmArray::from_members(out))))
        }
        ("filter", [a, pred]) => {
            let arr = single_array(a)?;
            let fitem = single_item(pred)?;
            let mut out = Vec::new();
            for m in arr.members() {
                let res = eval_call_item(
                    fitem,
                    core::slice::from_ref(m),
                    ctx,
                    host,
                )?;
                if predicate_value(&res, ctx)? {
                    out.push(m.clone());
                }
            }
            Ok(Sequence::from(Item::from(XdmArray::from_members(out))))
        }
        ("fold-left", [a, zero, action]) => {
            let arr = single_array(a)?;
            let fitem = single_item(action)?;
            let mut acc = zero.clone();
            for m in arr.members() {
                acc = eval_call_item(fitem, &[acc, m.clone()], ctx, host)?;
            }
            Ok(acc)
        }
        ("fold-right", [a, zero, action]) => {
            let arr = single_array(a)?;
            let fitem = single_item(action)?;
            let mut acc = zero.clone();
            for m in arr.members().iter().rev() {
                acc = eval_call_item(fitem, &[m.clone(), acc], ctx, host)?;
            }
            Ok(acc)
        }
        ("sort", [a]) | ("sort", [a, _]) => {
            let col = vals.get(1).cloned().unwrap_or_default();
            let col = sort_collation(&col, ctx)?;
            let mut members = single_array(a)?.members().to_vec();
            sort_seqs_with_keys(&mut members, None, &col, ctx, host)?;
            Ok(Sequence::from(Item::from(XdmArray::from_members(members))))
        }
        ("sort", [a, collation, key_fn]) => {
            let col = sort_collation(collation, ctx)?;
            let mut members = single_array(a)?.members().to_vec();
            let fitem = single_item(key_fn)?;
            sort_seqs_with_keys(&mut members, Some(fitem), &col, ctx, host)?;
            Ok(Sequence::from(Item::from(XdmArray::from_members(members))))
        }
        ("members", [a]) => {
            let arr = single_array(a)?;
            Ok(arr
                .members()
                .iter()
                .map(|mem| {
                    let mut entry = XdmMap::new();
                    entry.insert(Atomic::string("value"), mem.clone());
                    Item::from(entry)
                })
                .collect())
        }
        _ => collections::array_call(local, vals, ctx, host).unwrap_or_else(
            || {
                Err(Error::new(
                    ErrorCode::Xpst0017,
                    format!("unknown function array:{local}/{}", vals.len()),
                ))
            },
        ),
    }
}

/// The collation argument of a sort. Empty means the default.
fn sort_collation(
    arg: &Sequence,
    ctx: &DynamicContext<'_, '_>,
) -> Result<collation::Collation> {
    if arg.is_empty() {
        collation::Collation::resolve(ctx.static_ctx.default_collation())
    } else {
        collation::resolve_arg(arg, ctx)
    }
}

fn sort_with_keys<'g>(
    items: &mut [Item],
    key_fn: Option<&Item>,
    col: &collation::Collation,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<()> {
    let mut keyed: Vec<(Vec<Atomic>, Item)> = Vec::with_capacity(items.len());
    for it in items.iter() {
        let key_seq = match key_fn {
            Some(f) => {
                eval_call_item(f, &[Sequence::one(it.clone())], ctx, host)?
            }
            None => Sequence::one(it.clone()),
        };
        let keys = ctx.docs.atomize_sequence(&key_seq, ctx.atomization)?;
        keyed.push((keys, it.clone()));
    }
    sort_keys(&mut keyed, col)?;
    for (slot, (_, it)) in items.iter_mut().zip(keyed) {
        *slot = it;
    }
    Ok(())
}

fn sort_seqs_with_keys<'g>(
    members: &mut [Sequence],
    key_fn: Option<&Item>,
    col: &collation::Collation,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<()> {
    let mut keyed: Vec<(Vec<Atomic>, Sequence)> =
        Vec::with_capacity(members.len());
    for m in members.iter() {
        let key_seq = match key_fn {
            Some(f) => eval_call_item(f, core::slice::from_ref(m), ctx, host)?,
            None => m.clone(),
        };
        let keys = ctx.docs.atomize_sequence(&key_seq, ctx.atomization)?;
        keyed.push((keys, m.clone()));
    }
    sort_keys(&mut keyed, col)?;
    for (slot, (_, m)) in members.iter_mut().zip(keyed) {
        *slot = m;
    }
    Ok(())
}

// Pairwise numeric promotion can be non-transitive. Choose a
// common type for each key position before calling Rust's sort.
fn sort_keys<T>(
    keyed: &mut [(Vec<Atomic>, T)],
    col: &collation::Collation,
) -> Result<()> {
    use AtomicType::*;
    let mut types: Vec<AtomicType> = Vec::new();
    for (keys, _) in keyed.iter() {
        for (i, key) in keys.iter().enumerate() {
            let ty = match key.atomic_type() {
                UntypedAtomic | AnyUri => String,
                Integer => Decimal,
                QName | Duration => {
                    return Err(Error::new(
                        ErrorCode::Xpty0004,
                        "unordered sort key",
                    ));
                }
                ty => ty,
            };
            if i == types.len() {
                types.push(ty);
                continue;
            }
            let common = &mut types[i];
            if *common != ty {
                if !common.is_numeric() || !ty.is_numeric() {
                    return Err(Error::new(
                        ErrorCode::Xpty0004,
                        "incompatible sort keys",
                    ));
                }
                *common = if *common == Double || ty == Double {
                    Double
                } else {
                    Float
                };
            }
        }
    }
    for (keys, _) in keyed.iter_mut() {
        for (key, ty) in keys.iter_mut().zip(&types) {
            match ty {
                Double => *key = Atomic::double(key.to_f64()?),
                Float => *key = Atomic::float(key.to_f64()? as f32),
                _ => (),
            }
        }
    }
    keyed.sort_by(|(a, _), (b, _)| {
        for ((x, y), ty) in a.iter().zip(b).zip(&types) {
            let ord = match compare_atomic(x, y, false) {
                Ok(_) if *ty == String => {
                    col.compare(&x.to_xpath_string(), &y.to_xpath_string())
                }
                Ok(Some(order)) => order,
                // NaNs precede other numeric keys and compare equal to
                // each other.
                Ok(None) => y
                    .to_f64()
                    .is_ok_and(f64::is_nan)
                    .cmp(&x.to_f64().is_ok_and(f64::is_nan)),
                Err(_) => unreachable!("validated sort keys"),
            };
            if ord != Ordering::Equal {
                return ord;
            }
        }
        a.len().cmp(&b.len())
    });
    Ok(())
}

fn deep_equal_seq(
    a: &Sequence,
    b: &Sequence,
    ctx: &DynamicContext<'_, '_>,
    col: &collation::Collation,
) -> Result<bool> {
    if a.len() != b.len() {
        return Ok(false);
    }
    for (x, y) in a.iter().zip(b.iter()) {
        if !deep_equal_item(x, y, ctx, col)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn deep_equal_item(
    a: &Item,
    b: &Item,
    ctx: &DynamicContext<'_, '_>,
    col: &collation::Collation,
) -> Result<bool> {
    match (a, b) {
        (
            Item::Atomic(
                Atomic::String(x)
                | Atomic::DerivedString(x, _)
                | Atomic::AnyUri(x)
                | Atomic::UntypedAtomic(x),
            ),
            Item::Atomic(
                Atomic::String(y)
                | Atomic::DerivedString(y, _)
                | Atomic::AnyUri(y)
                | Atomic::UntypedAtomic(y),
            ),
        ) => Ok(col.compare(x, y) == Ordering::Equal),
        (Item::Atomic(x), Item::Atomic(y)) => Ok(equal_values(x, y)),
        (Item::Map(m1), Item::Map(m2)) => {
            if m1.len() != m2.len() {
                return Ok(false);
            }
            for (k, v1) in m1.entries() {
                let Some(v2) = m2.get(k) else {
                    return Ok(false);
                };
                if !deep_equal_seq(v1, v2, ctx, col)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        (Item::Array(a1), Item::Array(a2)) => {
            if a1.len() != a2.len() {
                return Ok(false);
            }
            for (m1, m2) in a1.members().iter().zip(a2.members().iter()) {
                if !deep_equal_seq(m1, m2, ctx, col)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        (Item::Node(n1), Item::Node(n2)) => deep_equal_node(n1, n2, ctx, col),
        (Item::Function(_), _) | (_, Item::Function(_)) => Err(Error::new(
            ErrorCode::Foty0015,
            "cannot apply deep-equal to a function item",
        )),
        _ => Ok(false),
    }
}

fn deep_equal_node(
    n1: &Node,
    n2: &Node,
    ctx: &DynamicContext<'_, '_>,
    col: &collation::Collation,
) -> Result<bool> {
    match (n1, n2) {
        (Node::Namespace(a), Node::Namespace(b)) => {
            Ok(a.prefix() == b.prefix() && a.uri() == b.uri())
        }
        (Node::Dom { doc: d1, id: id1 }, Node::Dom { doc: d2, id: id2 }) => {
            let v1 = ctx.view(*d1)?;
            let v2 = ctx.view(*d2)?;
            let k1 = v1.kind(*id1);
            let k2 = v2.kind(*id2);
            if k1 != k2 {
                return Ok(false);
            }
            match k1 {
                Some(XdmNodeKind::Text)
                | Some(XdmNodeKind::Comment)
                | Some(XdmNodeKind::Attribute) => {
                    if k1 == Some(XdmNodeKind::Attribute)
                        && v1.node_name(*id1) != v2.node_name(*id2)
                    {
                        return Ok(false);
                    }
                    Ok(col.compare(
                        &v1.node_string_value(n1).unwrap_or_default(),
                        &v2.node_string_value(n2).unwrap_or_default(),
                    ) == Ordering::Equal)
                }
                Some(XdmNodeKind::ProcessingInstruction) => {
                    Ok(v1.node_name(*id1) == v2.node_name(*id2)
                        && col.compare(
                            &v1.node_string_value(n1).unwrap_or_default(),
                            &v2.node_string_value(n2).unwrap_or_default(),
                        ) == Ordering::Equal)
                }
                Some(XdmNodeKind::Element) | Some(XdmNodeKind::Document) => {
                    if k1 == Some(XdmNodeKind::Element) {
                        if v1.node_name(*id1) != v2.node_name(*id2) {
                            return Ok(false);
                        }
                        let a1 = v1.attributes(*id1);
                        let a2 = v2.attributes(*id2);
                        if a1.len() != a2.len() {
                            return Ok(false);
                        }
                        for attr1 in &a1 {
                            let name1 = v1.node_name(*attr1);
                            let val1 =
                                v1.node_string_value(&Node::dom(*d1, *attr1));
                            let found = a2.iter().any(|attr2| {
                                v2.node_name(*attr2) == name1
                                    && col.compare(
                                        &v2.node_string_value(&Node::dom(
                                            *d2, *attr2,
                                        ))
                                        .unwrap_or_default(),
                                        val1.as_deref().unwrap_or_default(),
                                    ) == Ordering::Equal
                            });
                            if !found {
                                return Ok(false);
                            }
                        }
                    }
                    let c1: Vec<NodeId> = v1
                        .children(*id1)
                        .into_iter()
                        .filter(|c| {
                            !matches!(
                                v1.kind(*c),
                                Some(
                                    XdmNodeKind::Comment
                                        | XdmNodeKind::ProcessingInstruction
                                )
                            )
                        })
                        .collect();
                    let c2: Vec<NodeId> = v2
                        .children(*id2)
                        .into_iter()
                        .filter(|c| {
                            !matches!(
                                v2.kind(*c),
                                Some(
                                    XdmNodeKind::Comment
                                        | XdmNodeKind::ProcessingInstruction
                                )
                            )
                        })
                        .collect();
                    if c1.len() != c2.len() {
                        return Ok(false);
                    }
                    for (x, y) in c1.iter().zip(c2.iter()) {
                        if !deep_equal_node(
                            &Node::dom(*d1, *x),
                            &Node::dom(*d2, *y),
                            ctx,
                            col,
                        )? {
                            return Ok(false);
                        }
                    }
                    Ok(true)
                }
                _ => Ok(false),
            }
        }
        _ => Ok(false),
    }
}

fn type_derives_from(
    actual: Option<&OwnedName>,
    expected: &OwnedName,
    is_element: bool,
    schema: Option<&exi::grammar::GrammarSet>,
) -> bool {
    let e = expected.as_name();
    if e.uri() == XS_NS {
        if e.local_name() == "anyType" {
            return true;
        }
        if !is_element
            && matches!(e.local_name(), "anySimpleType" | "anyAtomicType")
        {
            return true;
        }
        let Some(act) = actual else {
            return if is_element {
                e.local_name() == "untyped"
            } else {
                e.local_name() == "untypedAtomic"
            };
        };
        let a = act.as_name();
        if a.uri() == XS_NS
            && (a.local_name() == e.local_name()
                || signatures::atomic_subtype(a.local_name(), e.local_name()))
        {
            return true;
        }
    }
    let Some(act) = actual else { return false };
    let a = act.as_name();
    if a.uri() == e.uri() && a.local_name() == e.local_name() {
        return true;
    }
    schema.is_some_and(|s| {
        s.derives_from(a.uri(), a.local_name(), e.uri(), e.local_name())
    })
}

fn cast_simple_id(
    schema: &exi::grammar::GrammarSet,
    st: exi::grammar::informed::SimpleTypeId,
    text: &str,
    atom: Option<&Atomic>,
    ctx: &DynamicContext<'_, '_>,
    depth: usize,
) -> Result<Sequence> {
    if depth > 32 {
        return Err(Error::new(
            ErrorCode::Forg0001,
            "simple type nesting limit exceeded",
        ));
    }
    let name = schema.simple_name(st);
    if let Some(n) = name {
        if n.as_name().uri() == XS_NS {
            let local = n.as_name().local_name();
            if let Some(a) = atom {
                return cast::convert(a.clone(), local, ctx)
                    .map(Sequence::from);
            }
            return cast::convert(Atomic::string(text), local, ctx)
                .map(Sequence::from);
        }
    }
    let members = schema.simple_union_members(st);
    if !members.is_empty() {
        for &m in members {
            if let Ok(seq) =
                cast_simple_id(schema, m, text, atom, ctx, depth + 1)
            {
                if schema.check_simple_value(st, text).is_ok() {
                    return Ok(seq);
                }
            }
        }
        let label =
            name.map(|n| n.as_name().local_name()).unwrap_or("union type");
        return Err(Error::new(
            ErrorCode::Forg0001,
            format!("invalid value for {label}"),
        ));
    }
    if let Some(item_ty) = schema.simple_list_item(st) {
        schema.check_simple_value(st, text).map_err(|_| {
            Error::new(ErrorCode::Forg0001, "invalid list value")
        })?;
        let mut out = Sequence::empty();
        for word in text.split_ascii_whitespace() {
            let seq =
                cast_simple_id(schema, item_ty, word, None, ctx, depth + 1)?;
            for item in seq {
                out.push(item);
            }
        }
        return Ok(out);
    }
    let owned = schema.check_simple_value(st, text).map_err(|_| {
        let label = name
            .map(|n| {
                format!(
                    "{{{}}}{}",
                    n.as_name().uri(),
                    n.as_name().local_name()
                )
            })
            .unwrap_or_else(|| "simple type".into());
        Error::new(ErrorCode::Forg0001, format!("invalid value for {label}"))
    })?;
    // Walk restriction chain to the nearest built-in xs:* type so
    // `instance of` and string formatting keep the XDM atomic type.
    let mut cur = schema.simple_base(st);
    let mut hops = 0;
    while let Some(id) = cur {
        hops += 1;
        if hops > 32 {
            break;
        }
        if let Some(bn) = schema.simple_name(id) {
            if bn.as_name().uri() == XS_NS {
                let local = bn.as_name().local_name();
                if cast::constructor(local) {
                    let src =
                        atom.cloned().unwrap_or_else(|| Atomic::string(text));
                    if let Ok(a) = cast::convert(src, local, ctx) {
                        return Ok(Sequence::from(a));
                    }
                    if let Ok(a) =
                        cast::convert(Atomic::string(text), local, ctx)
                    {
                        return Ok(Sequence::from(a));
                    }
                }
            }
        }
        cur = schema.simple_base(id);
    }
    let items = Atomic::from_exi(owned.as_value())?;
    Ok(items.into_iter().map(Item::from).collect())
}

fn cast_user_simple_type(
    schema: &exi::grammar::GrammarSet,
    uri: &str,
    local: &str,
    val: &Sequence,
    optional: bool,
    ctx: &DynamicContext<'_, '_>,
) -> Option<Result<Sequence>> {
    let st = schema.simple_type_id(uri, local)?;
    Some((|| {
        if val.is_empty() {
            if optional {
                return Ok(Sequence::empty());
            }
            return Err(Error::new(
                ErrorCode::Xpty0004,
                "empty sequence cannot be cast to non-optional type",
            ));
        }
        let atom = single_atomic(val, ctx)?;
        let text = atom.to_xpath_string();
        cast_simple_id(schema, st, &text, Some(&atom), ctx, 0)
    })())
}

fn eval_xs_cast(
    local: &str,
    vals: &[Sequence],
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    if vals.is_empty() && !ctx.static_ctx.xpath31 {
        let item = eval_expr(&Expr::ContextItem, ctx, None)?;
        let value = ctx.docs.atomize_sequence(&item, ctx.atomization)?;
        let value = value.into_iter().map(Item::Atomic).collect();
        return eval_xs_cast(local, &[value], ctx);
    }
    if vals.len() != 1 {
        return Err(Error::new(
            ErrorCode::Xpst0017,
            format!("unknown constructor xs:{local}/{}", vals.len()),
        ));
    }
    if vals[0].is_empty() {
        return Ok(Sequence::empty());
    }
    if matches!(local, "IDREFS" | "NMTOKENS" | "ENTITIES") {
        let text = string_arg(&vals[0], ctx)?;
        let member = match local {
            "IDREFS" => "IDREF",
            "NMTOKENS" => "NMTOKEN",
            _ => "ENTITY",
        };
        let mut seq = Sequence::empty();
        for word in text.split_ascii_whitespace() {
            seq.push(Item::from(cast::convert(
                Atomic::string(word),
                member,
                ctx,
            )?));
        }
        if seq.is_empty() {
            return Err(Error::new(ErrorCode::Forg0001, "empty list value"));
        }
        return Ok(seq);
    }
    let atom = single_atomic(&vals[0], ctx)?;
    cast::convert(atom, local, ctx).map(Sequence::from)
}

fn seconds(whole: u64, fraction: Option<(u64, u8)>, negative: bool) -> Atomic {
    let (val, digits) = fraction.unwrap_or((0, 0));
    Atomic::Decimal(DecimalValue::Small(exi::Decimal::new(
        negative && (whole != 0 || val != 0),
        whole,
        val,
        digits,
    )))
}

/// Whether a date lacks the component that `year-from-dateTime` and
/// the functions like it return.
fn lacks_part(local: &str, value: &Sequence) -> bool {
    use DateTimeKind::*;
    let Some(Item::Atomic(Atomic::DateTime(dt))) = value.first() else {
        return false;
    };
    !match local.split('-').next() {
        Some("year") => {
            matches!(dt.kind, DateTime | Date | GYear | GYearMonth)
        }
        Some("month") => matches!(
            dt.kind,
            DateTime | Date | GMonth | GYearMonth | GMonthDay
        ),
        Some("day") => {
            matches!(dt.kind, DateTime | Date | GDay | GMonthDay)
        }
        Some("hours" | "minutes" | "seconds") => {
            matches!(dt.kind, DateTime | Time)
        }
        _ => true,
    }
}

fn dt_component(
    arg: &Sequence,
    ctx: &DynamicContext<'_, '_>,
    extract: impl FnOnce(&exi::DateTime) -> Atomic,
) -> Result<Sequence> {
    if arg.is_empty() {
        return Ok(Sequence::empty());
    }
    let atom = single_atomic(arg, ctx)?;
    match atom {
        Atomic::DateTime(dt) => Ok(Sequence::from(extract(&dt))),
        _ => Err(Error::new(
            ErrorCode::Xpty0004,
            "expected xs:date, xs:time, or xs:dateTime",
        )),
    }
}

fn dur_component(
    arg: &Sequence,
    ctx: &DynamicContext<'_, '_>,
    extract: impl FnOnce(&Duration) -> Atomic,
) -> Result<Sequence> {
    if arg.is_empty() {
        return Ok(Sequence::empty());
    }
    let atom = single_atomic(arg, ctx)?;
    match atom {
        Atomic::Duration(d) => Ok(Sequence::from(extract(&d))),
        _ => Err(Error::new(ErrorCode::Xpty0004, "expected xs:duration")),
    }
}

fn duration_nanos(d: &Duration) -> Result<i128> {
    d.to_signed_nanos().ok_or_else(|| {
        Error::new(ErrorCode::Xpty0004, "expected dayTimeDuration")
    })
}

fn eval_temporal_arith(
    op: BinaryOp,
    la: &Atomic,
    ra: &Atomic,
    xpath31: bool,
) -> Result<Option<Atomic>> {
    match (op, la, ra) {
        (BinaryOp::Sub, Atomic::DateTime(a), Atomic::DateTime(b))
            if a.kind == b.kind =>
        {
            if !matches!(
                a.kind,
                DateTimeKind::Time
                    | DateTimeKind::Date
                    | DateTimeKind::DateTime
            ) {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    "cannot subtract partial dates",
                ));
            }
            let diff = datetime_to_utc_nanos(a) - datetime_to_utc_nanos(b);
            let duration =
                Duration::from_signed_nanos(DurationKind::DayTime, diff)
                    .map_err(|_| {
                        Error::new(
                            ErrorCode::Fodt0001,
                            "date difference overflow",
                        )
                    })?;
            Ok(Some(Atomic::Duration(duration)))
        }
        (BinaryOp::Add, Atomic::Duration(_), Atomic::DateTime(_)) => {
            eval_temporal_arith(op, ra, la, xpath31)
        }
        (
            BinaryOp::Add | BinaryOp::Sub,
            Atomic::DateTime(dt),
            Atomic::Duration(d),
        ) => {
            let sign =
                if (op == BinaryOp::Sub) != d.negative { -1 } else { 1 };
            let out = match (dt.kind, d.kind) {
                (
                    DateTimeKind::Date | DateTimeKind::DateTime,
                    DurationKind::YearMonth,
                ) => add_months(dt, sign * i128::from(d.months))?,
                (
                    DateTimeKind::Date
                    | DateTimeKind::DateTime
                    | DateTimeKind::Time,
                    DurationKind::DayTime,
                ) => {
                    let dn = duration_nanos(d)?;
                    let base = datetime_to_utc_nanos(dt);
                    datetime_from_utc_nanos(
                        dt.kind,
                        if op == BinaryOp::Sub {
                            base - dn
                        } else {
                            base + dn
                        },
                        dt.tz_minutes,
                    )?
                }
                _ => {
                    return Err(Error::new(
                        ErrorCode::Xpty0004,
                        "incompatible date and duration",
                    ));
                }
            };
            Ok(Some(Atomic::DateTime(out)))
        }
        (
            BinaryOp::Add | BinaryOp::Sub,
            Atomic::Duration(a),
            Atomic::Duration(b),
        ) => {
            let sign: i128 = if op == BinaryOp::Sub { -1 } else { 1 };
            if a.kind == DurationKind::DayTime
                && b.kind == DurationKind::DayTime
            {
                let sum = duration_nanos(a)? + duration_nanos(b)? * sign;
                Ok(Some(Atomic::Duration(Duration::from_signed_nanos(
                    DurationKind::DayTime,
                    sum,
                )?)))
            } else if a.kind == DurationKind::YearMonth
                && b.kind == DurationKind::YearMonth
            {
                let ma = if a.negative {
                    -(a.months as i128)
                } else {
                    a.months as i128
                };
                let mb = if b.negative {
                    -(b.months as i128)
                } else {
                    b.months as i128
                };
                let sum = ma + mb * sign;
                Ok(Some(Atomic::Duration(Duration::new(
                    DurationKind::YearMonth,
                    sum < 0,
                    u64::try_from(sum.unsigned_abs()).map_err(|_| {
                        Error::new(ErrorCode::Fodt0002, "months overflow")
                    })?,
                    0,
                    None,
                )?)))
            } else {
                Err(Error::new(
                    ErrorCode::Xpty0004,
                    "cannot add or subtract mixed durations",
                ))
            }
        }
        (BinaryOp::Mul | BinaryOp::Div, Atomic::Duration(d), n)
        | (BinaryOp::Mul, n, Atomic::Duration(d))
            if n.atomic_type().is_numeric() =>
        {
            if d.kind == DurationKind::Duration {
                if xpath31 {
                    return Err(Error::new(
                        ErrorCode::Xpty0004,
                        "expected a duration subtype",
                    ));
                }
                // XPath 4.0 scales the months and the seconds.
                let part = |kind, months, seconds, fraction| {
                    let d = Duration::new(
                        kind, d.negative, months, seconds, fraction,
                    )?;
                    let (a, b) = match la {
                        Atomic::Duration(_) => {
                            (Atomic::Duration(d), n.clone())
                        }
                        _ => (n.clone(), Atomic::Duration(d)),
                    };
                    match eval_temporal_arith(op, &a, &b, false)? {
                        Some(Atomic::Duration(d)) => Ok(d),
                        _ => Err(Error::new(
                            ErrorCode::Fodt0002,
                            "duration overflow",
                        )),
                    }
                };
                let m = part(DurationKind::YearMonth, d.months, 0, None)?;
                let s = part(DurationKind::DayTime, 0, d.seconds, d.fraction)?;
                let negative = m.negative || s.negative;
                return Ok(Some(Atomic::Duration(Duration::new(
                    DurationKind::Duration,
                    negative,
                    m.months,
                    s.seconds,
                    s.fraction,
                )?)));
            }
            if let (Atomic::Integer(n), BinaryOp::Mul, DurationKind::DayTime) =
                (n, op, d.kind)
            {
                let exact = n
                    .to_string()
                    .parse::<i128>()
                    .ok()
                    .and_then(|n| duration_nanos(d).ok()?.checked_mul(n));
                if let Some(nanos) = exact {
                    let d = Duration::from_signed_nanos(d.kind, nanos)?;
                    return Ok(Some(Atomic::Duration(d)));
                }
            }
            let f = n.to_f64()?;
            if f.is_nan() {
                return Err(Error::new(
                    ErrorCode::Foca0005,
                    "duration factor is NaN",
                ));
            }
            let divide = op == BinaryOp::Div;
            if (divide && f == 0.0) || (!divide && f.is_infinite()) {
                return Err(Error::new(
                    ErrorCode::Fodt0002,
                    "duration overflow",
                ));
            }
            let scale =
                |v: f64| round_xpath_f64(if divide { v / f } else { v * f });
            let out = if d.kind == DurationKind::DayTime {
                let nanos = scale(duration_nanos(d)? as f64);
                Duration::from_signed_nanos(d.kind, nanos as i128)?
            } else {
                let n = scale(if d.negative {
                    -(d.months as f64)
                } else {
                    d.months as f64
                });
                if abs_f64(n) >= u64::MAX as f64 {
                    return Err(Error::new(
                        ErrorCode::Fodt0002,
                        "duration months overflow",
                    ));
                }
                Duration::new(d.kind, n < 0.0, abs_f64(n) as u64, 0, None)?
            };
            Ok(Some(Atomic::Duration(out)))
        }
        (BinaryOp::Div, Atomic::Duration(a), Atomic::Duration(b)) => {
            if a.kind != b.kind || a.kind == DurationKind::Duration {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    "incompatible durations",
                ));
            }
            let units = |d: &Duration| {
                let n = if d.kind == DurationKind::DayTime {
                    duration_nanos(d)?
                } else if d.negative {
                    -i128::from(d.months)
                } else {
                    i128::from(d.months)
                };
                Integer::parse(&n.to_string()).map(Atomic::Integer)
            };
            numeric::arith(BinaryOp::Div, &units(a)?, &units(b)?).map(Some)
        }
        _ => Ok(None),
    }
}

/// Characters that XML 1.1 has and XML 1.0 does not are allowed in
/// XPath 4.0, and in 3.1 when it follows XML 1.1.
fn xpath_codepoint(n: i128, ctx: &DynamicContext<'_, '_>) -> Result<char> {
    match n {
        1..=0x1f if ctx.static_ctx.controls() => Ok(char::from(n as u8)),
        n => xml_codepoint(n),
    }
}

fn xml_codepoint(n: i128) -> Result<char> {
    u32::try_from(n)
        .ok()
        .and_then(char::from_u32)
        .filter(|&ch| is_xml_char(ch as u32))
        .ok_or_else(|| {
            Error::new(
                ErrorCode::Foch0001,
                format!("invalid Unicode codepoint: {n}"),
            )
        })
}

/// An empty map with the key rules of the XPath version.
fn new_map(ctx: &DynamicContext<'_, '_>) -> XdmMap {
    let map = XdmMap::new();
    if ctx.static_ctx.xpath31 { map.binary_apart() } else { map }
}

fn append_concat(
    out: &mut String,
    seq: &Sequence,
    ctx: &DynamicContext<'_, '_>,
) -> Result<()> {
    let atoms = ctx.docs.atomize_sequence(seq, ctx.atomization)?;
    if atoms.len() > 1 && ctx.static_ctx.xpath31 {
        return Err(Error::new(
            ErrorCode::Xpty0004,
            "concat expects at most one atomic value per argument",
        ));
    }
    for atom in atoms {
        out.push_str(&atom.to_xpath_string());
    }
    Ok(())
}

fn string_arg(seq: &Sequence, ctx: &DynamicContext<'_, '_>) -> Result<String> {
    match single_atomic(seq, ctx)? {
        Atomic::String(s)
        | Atomic::DerivedString(s, _)
        | Atomic::UntypedAtomic(s)
        | Atomic::AnyUri(s) => Ok(s.into()),
        _ => Err(Error::new(ErrorCode::Xpty0004, "expected a string")),
    }
}

fn opt_string(seq: &Sequence, ctx: &DynamicContext<'_, '_>) -> Result<String> {
    let atoms = ctx.docs.atomize_sequence(seq, ctx.atomization)?;
    match atoms.as_slice() {
        [] => Ok(String::new()),
        [
            Atomic::String(s)
            | Atomic::DerivedString(s, _)
            | Atomic::UntypedAtomic(s)
            | Atomic::AnyUri(s),
        ] => Ok(s.to_string()),
        _ => {
            Err(Error::new(ErrorCode::Xpty0004, "expected an optional string"))
        }
    }
}

fn xpath_substring(s: &str, start: f64, len: Option<f64>) -> String {
    if start.is_nan() {
        return String::new();
    }
    let end = match len {
        None => f64::INFINITY,
        Some(l) if l.is_nan() => return String::new(),
        Some(l) => start + l,
    };
    if end.is_nan() {
        return String::new();
    }
    let mut out = String::new();
    for (idx, ch) in s.chars().enumerate() {
        let pos = (idx + 1) as f64;
        if pos >= start && pos < end {
            out.push(ch);
        }
    }
    out
}

fn node_name_str(
    node: &Node,
    ctx: &DynamicContext<'_, '_>,
    full: bool,
) -> Result<Sequence> {
    match node {
        Node::Namespace(ns) => {
            Ok(Sequence::from(Atomic::string(ns.prefix().unwrap_or(""))))
        }
        Node::Dom { doc, id } => {
            let view = ctx.view(*doc)?;
            let s = match view.node_name(*id) {
                None => String::new(),
                Some(n) if full => match n.prefix() {
                    Some(p) if !p.is_empty() => {
                        format!("{p}:{}", n.local_name())
                    }
                    _ => n.local_name().to_string(),
                },
                Some(n) => n.local_name().to_string(),
            };
            Ok(Sequence::from(Atomic::string(&s)))
        }
    }
}

fn node_ns_uri(node: &Node, ctx: &DynamicContext<'_, '_>) -> Result<Sequence> {
    match node {
        Node::Namespace(_) => Ok(Sequence::from(Atomic::any_uri(""))),
        Node::Dom { doc, id } => {
            let view = ctx.view(*doc)?;
            let uri = view.node_name(*id).map_or("", |n| n.uri()).to_string();
            Ok(Sequence::from(Atomic::any_uri(&uri)))
        }
    }
}

// `no_std`-compatible floating-point helpers (`core` lacks libm).

fn abs_f64(x: f64) -> f64 {
    if x.is_nan() {
        f64::NAN
    } else if x.to_bits() >> 63 == 1 {
        -x
    } else {
        x
    }
}

fn trunc_f64(x: f64) -> f64 {
    if !x.is_finite() || abs_f64(x) >= 4_503_599_627_370_496.0 {
        return x;
    }
    let t = x as i64 as f64;
    if t == 0.0 && x.is_sign_negative() { -0.0 } else { t }
}

fn floor_f64(x: f64) -> f64 {
    let t = trunc_f64(x);
    if t > x { t - 1.0 } else { t }
}

fn ceil_f64(x: f64) -> f64 {
    let t = trunc_f64(x);
    if t < x { t + 1.0 } else { t }
}

/// XPath `fn:round` (half toward `+∞`, preserving `-0.0` on `[-0.5,
/// 0)`).
fn round_xpath_f64(x: f64) -> f64 {
    if !x.is_finite() || x == 0.0 {
        return x;
    }
    if (-0.5..0.0).contains(&x) {
        return -0.0;
    }
    floor_f64(x + 0.5)
}
