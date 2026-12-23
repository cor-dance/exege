// src/xpath/eval/scope.rs
//
// Variable bindings of the dynamic context
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.

// Variable bindings as a shared list, so that a context clones in
// constant time however many variables are in scope.
use alloc::rc::Rc;

use exi::OwnedName;

use crate::xdm::Sequence;

struct Binding {
    name: OwnedName,
    value: Sequence,
    next: Option<Rc<Binding>>,
}

/// The variables in scope, innermost first.
#[derive(Clone, Default)]
pub(crate) struct Vars(Option<Rc<Binding>>);

impl Vars {
    /// Binds `name`. A binding of the same name that no other scope
    /// shares is replaced, so rebinding in a loop does not grow the
    /// list.
    pub(crate) fn bind(&mut self, name: OwnedName, value: Sequence) {
        let mut cur = self.0.as_mut();
        while let Some(binding) = cur.and_then(Rc::get_mut) {
            if binding.name.as_name() == name.as_name() {
                binding.value = value;
                return;
            }
            cur = binding.next.as_mut();
        }
        let next = self.0.take();
        self.0 = Some(Rc::new(Binding { name, value, next }));
    }

    pub(crate) fn get(&self, name: &OwnedName) -> Option<&Sequence> {
        let mut cur = self.0.as_deref();
        while let Some(binding) = cur {
            if binding.name.as_name() == name.as_name() {
                return Some(&binding.value);
            }
            cur = binding.next.as_deref();
        }
        None
    }

    /// The names bound, innermost first. One can appear twice.
    pub(crate) fn names(&self) -> impl Iterator<Item = &OwnedName> {
        core::iter::successors(self.0.as_deref(), |b| b.next.as_deref())
            .map(|b| &b.name)
    }

    #[cfg(any(feature = "xslt", feature = "xquery"))]
    pub(crate) fn clear(&mut self) {
        *self = Vars::default();
    }
}

impl Drop for Vars {
    /// Unlinks owned bindings one by one. Dropping a long list
    /// recursively could overflow the stack.
    fn drop(&mut self) {
        let mut cur = self.0.take();
        while let Some(mut binding) = cur.and_then(Rc::into_inner) {
            cur = binding.next.take();
        }
    }
}
