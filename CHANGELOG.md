# Changelog

All notable changes to `exege` are documented in this file.

## 0.1.0 — 2026-12-19

First tagged milestone of `exege`, built as a pure Rust (`no_std + alloc`
core, edition 2024, MSRV 1.87) crate against the sibling `../exi` path
dependency.

### Added

- **Errors (`error`)**: W3C error codes (`FORG0001`, `FORG0003`–`FORG0006`,
  `FOTY0012`–`FOTY0014`, `XPTY0004`, `FOAR0001`–`FOAR0002`,
  `FODT0001`–`FODT0002`, `FOAY0001`, `FOCA0002`, `XPST0003`, `XPST0008`,
  `XPST0017`, `XPST0081`, `XPDY0002`, `XPDY0050`, `XTSE0010`, `XTSE0020`,
  `XTSE0150`, `XTSE0165`, `XTSE0180`, `XTSE0200`, `XTSE0210`, `XTSE0340`,
  `XTSE0740`, `XTDE0040`, `XTDE0410`, `XTDE1260`, `XTMM9000`),
  `LimitExceeded`, and `Exi`.
- **XDM 4.0 (`xdm`)**:
  - `Atomic`, `AtomicType`, `Integer`, `DecimalValue`, `Duration`, and
    `exi::Value` conversions with zero-parse `fast_f64`.
  - `DocId`, `NamespaceNode`, `Node`, `XdmMap`, `XdmArray`,
    `XdmFunction`, `Item`, and `Sequence` (with EBV and `op:same-key`).
  - `TreeView` and `DocSet` (supporting both borrowed and owned temporary
    documents), `AtomizationMode` (`Untyped` default, `Typed` opt-in),
    unmerged/empty text node coalescing, `GlobalName` integer matching,
    and XDM §2.4 document order.
- **XPath 4.0 (`xpath`)**:
  - Lexer with nested comments, NCName hyphens/dots, `Q{uri}local`, and
    `#` function refs.
  - AST and recursive-descent parser for all 13 axes, node/kind tests,
    operators, `if`/`let`/`for`/`some`/`every`, `=>`, `!`, `||`, `to`,
    node-set ops, maps, arrays, `?` lookup, `instance of`, `treat as`,
    `cast as`, `castable as`, inline functions/closures, `name#arity`
    references, dynamic calls, and `?` partial function application.
  - Evaluator with `HostFunctions`, higher-order functions (`for-each`,
    `filter`, `fold-left`, `fold-right`, `for-each-pair`, `sort`,
    `apply`, `function-arity`, `function-name`, and `map:*`/`array:*`
    HOFs), core F&O 4.0 functions (including `distinct-values`,
    `deep-equal`, `index-of`, `insert-before`, `remove`, `zero-or-one`,
    `one-or-more`, `exactly-one`, `codepoints-to-string`,
    `string-to-codepoints`, `compare`, and `format-number`), and runtime
    `max_call_depth` / `max_sequence_len` limits.
- **XSLT 4.0 (`xslt`, default feature)**:
  - Attribute and text value templates (`ValueTemplate`) and match
    patterns (`Pattern`) with §6.5 default priorities.
  - `Stylesheet` compiler and transformer preserving typed `exi::Value`
    on `xsl:copy`, `xsl:copy-of`, and built-in template text copying.
  - Templates, modes (including `#current`), priorities, params (including
    `tunnel="yes"`), variables (including temporary trees), `sort`, `if`,
    `choose`, `for-each`, `for-each-group`, `number`, `xsl:key`/`key()`,
    `xsl:function`, `current()`, `xsl:apply-imports`, `xsl:next-match`,
    `xsl:strip-space` / `xsl:preserve-space`, `xsl:try`/`xsl:catch`,
    `xsl:message`, and dynamic node constructors.
  - Deny-by-default `xsl:include`/`xsl:import` via `ModuleResolver` and
    `MemoryResolver` with cycle detection, import precedence, and
    `max_depth`/`max_modules` limits.
  - Runtime `TransformOptions` limits (`max_depth`, `max_output_nodes`,
    `max_sequence_len`).
- **Tests & CI**:
  - Integration test suites for `xdm`, `xpath`, and `xslt` (32 tests) and
    231 doctests.
  - GitHub Actions CI covering tests, feature matrix, `rustfmt`, MSRV
    1.87, `clippy`, `rustdoc`, and `wasm32-unknown-unknown` builds.

### Notes

- `Cargo.toml` depends on `exi` via `path = "../exi"`; publishing to
  crates.io awaits a published `exi` release.
