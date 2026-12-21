// src/xquery/options.rs
//
// XQuery runtime options
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Options for one evaluation of a query.

use alloc::vec::Vec;

use exi::OwnedName;
use exi::dom::Document;

use crate::xdm::{AtomizationMode, Sequence};
use crate::xpath::DynamicContext;
#[cfg(doc)]
use crate::xquery::Query;

const DEFAULT_MAX_DEPTH: usize = 256;
const DEFAULT_MAX_SEQUENCE_LEN: usize = 1_000_000;

/// Runtime options for [`Query::evaluate_with`] and
/// [`Query::evaluate_to_doc`].
///
/// ```
/// use exege::xdm::{Atomic, AtomizationMode, Sequence};
/// use exege::xquery::QueryOptions;
/// let opts = QueryOptions::new()
///     .with_var(exi::OwnedName::new("", "n"), Sequence::from(Atomic::integer(5)))
///     .with_atomization(AtomizationMode::Typed)
///     .with_max_depth(64)
///     .with_max_sequence_len(1000);
/// assert_eq!(opts.max_depth(), 64);
/// assert_eq!(opts.max_sequence_len(), 1000);
/// assert_eq!(opts.atomization(), AtomizationMode::Typed);
/// ```
#[derive(Clone, Debug)]
pub struct QueryOptions {
    vars: Vec<(OwnedName, Sequence)>,
    atomization: AtomizationMode,
    max_depth: usize,
    max_sequence_len: usize,
}

impl Default for QueryOptions {
    fn default() -> Self {
        QueryOptions {
            vars: Vec::new(),
            atomization: AtomizationMode::default(),
            max_depth: DEFAULT_MAX_DEPTH,
            max_sequence_len: DEFAULT_MAX_SEQUENCE_LEN,
        }
    }
}

impl QueryOptions {
    /// Creates default options.
    ///
    /// ```
    /// use exege::xquery::QueryOptions;
    /// assert_eq!(QueryOptions::new().max_depth(), 256);
    /// ```
    pub fn new() -> Self {
        QueryOptions::default()
    }

    /// Supplies a value for an external variable.
    ///
    /// ```
    /// use exege::xdm::{Atomic, Sequence};
    /// use exege::xquery::QueryOptions;
    /// let opts = QueryOptions::new()
    ///     .with_var(exi::OwnedName::new("", "x"), Sequence::from(Atomic::integer(1)));
    /// assert_eq!(opts.vars().len(), 1);
    /// ```
    pub fn with_var(mut self, name: OwnedName, value: Sequence) -> Self {
        self.vars.push((name, value));
        self
    }

    /// Sets the [`AtomizationMode`].
    ///
    /// ```
    /// use exege::xdm::AtomizationMode;
    /// use exege::xquery::QueryOptions;
    /// assert_eq!(
    ///     QueryOptions::new().with_atomization(AtomizationMode::Typed).atomization(),
    ///     AtomizationMode::Typed
    /// );
    /// ```
    pub fn with_atomization(mut self, mode: AtomizationMode) -> Self {
        self.atomization = mode;
        self
    }

    /// Sets the maximum function recursion depth.
    ///
    /// ```
    /// use exege::xquery::QueryOptions;
    /// assert_eq!(QueryOptions::new().with_max_depth(16).max_depth(), 16);
    /// ```
    pub fn with_max_depth(mut self, max_depth: usize) -> Self {
        self.max_depth = max_depth;
        self
    }

    /// Sets the maximum sequence length allowed for range expressions.
    ///
    /// ```
    /// use exege::xquery::QueryOptions;
    /// assert_eq!(QueryOptions::new().with_max_sequence_len(50).max_sequence_len(), 50);
    /// ```
    pub fn with_max_sequence_len(mut self, max: usize) -> Self {
        self.max_sequence_len = max;
        self
    }

    /// Returns supplied external variables.
    ///
    /// ```
    /// use exege::xquery::QueryOptions;
    /// assert!(QueryOptions::new().vars().is_empty());
    /// ```
    pub fn vars(&self) -> &[(OwnedName, Sequence)] {
        &self.vars
    }

    /// Returns the active [`AtomizationMode`].
    ///
    /// ```
    /// use exege::xdm::AtomizationMode;
    /// use exege::xquery::QueryOptions;
    /// assert_eq!(QueryOptions::new().atomization(), AtomizationMode::Untyped);
    /// ```
    pub fn atomization(&self) -> AtomizationMode {
        self.atomization
    }

    /// Returns the configured maximum recursion depth.
    ///
    /// ```
    /// use exege::xquery::QueryOptions;
    /// assert_eq!(QueryOptions::new().max_depth(), 256);
    /// ```
    pub fn max_depth(&self) -> usize {
        self.max_depth
    }

    /// Returns the configured maximum sequence length.
    ///
    /// ```
    /// use exege::xquery::QueryOptions;
    /// assert_eq!(QueryOptions::new().max_sequence_len(), 1_000_000);
    /// ```
    pub fn max_sequence_len(&self) -> usize {
        self.max_sequence_len
    }

    pub(super) fn context<'d, 'g>(
        &self,
        doc: &'d Document<'g>,
    ) -> DynamicContext<'d, 'g> {
        let mut ctx = DynamicContext::from_doc(doc)
            .with_atomization(self.atomization)
            .with_max_call_depth(self.max_depth)
            .with_max_sequence_len(self.max_sequence_len);
        for (name, value) in &self.vars {
            ctx.bind_var(name.clone(), value.clone());
        }
        ctx
    }
}
