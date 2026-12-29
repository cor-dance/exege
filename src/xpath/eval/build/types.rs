// What a node constructor is, for XPath and XQuery.
use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;

#[cfg(feature = "xquery")]
use exi::OwnedName;

#[cfg(feature = "xquery")]
use crate::xpath::Expr;
use crate::xpath::StaticContext;

/// Namespace bindings as prefix (empty for the default) and URI.
///
/// ```
/// # #[cfg(feature = "xquery")] {
/// use exege::xquery::Query;
/// let q = "<a xmlns='urn:a' xmlns:b='urn:b'/>";
/// assert!(Query::compile(q).is_ok());
/// # }
/// ```
pub type Bindings = Vec<(Box<str>, Box<str>)>;

/// Any other node constructor.
///
/// ```
/// # #[cfg(feature = "xquery")] {
/// use exege::xquery::Query;
/// let q = "element {'a'} { attribute b { 1 }, text { 'c' } }";
/// assert!(Query::compile(q).is_ok());
/// # }
/// ```
#[cfg(feature = "xquery")]
#[derive(Clone, Debug, PartialEq)]
pub struct NodeConstructor {
    pub kind: Constructor,
    /// `None` for the kinds without a name.
    pub name: Option<ConstructorName>,
    pub content: Option<Expr>,
    pub scope: Scope,
}

/// What a [`NodeConstructor`] makes.
///
/// ```
/// # #[cfg(feature = "xquery")] {
/// use exege::xquery::Query;
/// let q = "(comment { 'a' }, processing-instruction b { 'c' })";
/// assert!(Query::compile(q).is_ok());
/// # }
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Constructor {
    Document,
    Element,
    Attribute,
    Text,
    Comment,
    ProcessingInstruction,
    Namespace,
}

/// A constructor's name: written out, or computed.
///
/// ```
/// # #[cfg(feature = "xquery")] {
/// use exege::xquery::Query;
/// let q = "(element a {}, element { 'a' } {})";
/// assert!(Query::compile(q).is_ok());
/// # }
/// ```
#[cfg(feature = "xquery")]
#[derive(Clone, Debug, PartialEq)]
pub enum ConstructorName {
    Fixed(OwnedName),
    Computed(Expr),
}

/// What a constructor takes from its place in the query.
///
/// ```
/// # #[cfg(feature = "xquery")] {
/// use exege::xquery::Query;
/// let q = "declare copy-namespaces no-preserve, inherit; <a>{<b/>}</a>";
/// assert!(Query::compile(q).is_ok());
/// # }
/// ```
#[derive(Clone)]
pub struct Scope {
    pub(crate) statics: Arc<StaticContext>,
    /// Namespaces declared by the enclosing direct constructors.
    pub(crate) outer: Arc<Bindings>,
    pub(crate) preserve: bool,
    pub(crate) inherit: bool,
}

impl PartialEq for Scope {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.statics, &other.statics)
            && self.outer == other.outer
            && self.preserve == other.preserve
            && self.inherit == other.inherit
    }
}

impl core::fmt::Debug for Scope {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Scope")
            .field("outer", &self.outer)
            .field("preserve", &self.preserve)
            .field("inherit", &self.inherit)
            .finish()
    }
}
