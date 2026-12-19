// src/lib.rs
//
// Rust library
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! W3C XPath 4.0, XQuery 4.0, and XSLT 4.0 built on [`exi`].
//!
//! Work starts with XDM 4.0 and XPath 4.0 on `exi::dom::Document`
//! toward XSLT 4.0, with XQuery 4.0 planned to share the same core.
//! The doc comments are the specification the bodies are written from;
//! each public item gets examples that serve as its unit tests.

#![no_std]
#![forbid(unsafe_op_in_unsafe_fn)]
#![deny(rustdoc::broken_intra_doc_links, rustdoc::private_intra_doc_links)]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;
