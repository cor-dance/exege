# Changelog

All notable changes to `exege` are documented in this file.

## Unreleased

### Added

- XSLT: `xsl:array/@for-each`, `item-separator` for results that are
  built as a tree, and `fn:unparsed-entity-uri` and
  `fn:unparsed-entity-public-id` for entities of the internal subset.
- XSLT: forwards-compatible mode ignores unknown declarations and uses
  `xsl:fallback` for unknown instructions.

### Changed

- XSLT: nodes that are copied keep their types, as `validation` and
  `default-validation` say. A result made without validation is untyped.
- XSLT: `xsl:array-member` returns a JNode. `xsl:array` takes the values
  of JNodes as its members.
- XSLT: an error in a pattern means that the pattern does not match.
- XSLT: built-in rules pass their parameters on. From version 4.0
  `xsl:next-match` and `xsl:apply-imports` pass those of the current
  rule.
- XSLT: a simplified stylesheet needs no `xsl:version`, can be an
  instruction such as `xsl:map`, matches any item, and has
  `expand-text="yes"` from version 4.0.
- XSLT: `xsl:copy` and the built-in rules work on JNodes, so that a mode
  with `on-no-match="shallow-copy"` can change parsed JSON.
  `xsl:apply-templates` without `select` processes the entries of a map
  or an array. `xsl:matching-substring` can have a `select`.
- XSLT: patterns such as `jnode('key', .)` match JNodes by key and value.
- XSLT: a variable without `as` holds the map or array that `xsl:map`,
  `xsl:array` or `xsl:select` gives. It was a document node.
- XSLT: `duplicates` of `xsl:map` and `xsl:record` takes `'use-first'`,
  `'use-last'`, `'use-any'`, `'combine'` and `'reject'`.

### Fixed

- XSLT: validation of documents and attributes, and the codes of its
  errors: `XTTE1510`, `XTTE1512`, `XTTE1515`, `XTTE1540`, `XTTE1545`,
  `XTTE1550` and `XTTE1555`.
- XSLT: patterns match a node without a parent as the `child-or-top`
  axis says, `//a` needs a document, and a type raises the default
  priority.
- XSLT: `xsl:element` without `namespace` puts a name without a prefix in
  the stylesheet's default namespace. It was in no namespace.
- XSLT: a comment in a text value template no longer splits it.
- XSLT: these errors have their own codes: XTDE0440, XTDE1140, XTDE1145,
  XTDE1360, XTSE0670, XTSE1520, XTSE1530, XTTE1535 and XTTE3360.
- XSLT: `xpath-default-namespace` applies to `use-when` and to the types
  that `type` names. Character maps can be named with any prefix.
- `document-node(element(a))` needs exactly one element and no text.

## 0.7.1 - 2026-12-29

### Fixed

- Depends on exi 0.7.0 instead of 0.6
- 0.7.0 Yanked from crates.io 

## 0.7.0 — 2026-12-29

### Added

- `xpath::parse_nested`, `StaticContext::set_max_nesting` and
  `CompileOptions::with_max_nesting` set how deep expressions may nest.

### Changed

- Calls of functions and templates may nest 64 deep by default. It was
  256, and 3,000 in the `exege` command. `with_max_call_depth`,
  `with_max_depth` and `exege --max-depth` raise it.

### Fixed

- An expression nested too deeply overflowed the stack and aborted the
  program. More than 100 levels are now a `LimitExceeded` error, in
  XPath, XQuery and XSLT. The `exege` command allows 2,000.
- Parsing a nested expression takes about half as much stack.
- A long chain such as `1+1+1…`, `a/b/c…` or `f() => g() => …`
  overflowed the stack when it was evaluated. A loop evaluates it now.
- Functions that call functions, such as `for-each`, `fold-left` and
  `sort`, use that loop too, and so do `for`, `some`, `every` and
  predicates in XPath. Recursion through them takes no stack.
- XQuery evaluates its functions, FLWOR expressions, `switch`,
  `typeswitch`, `try` and node constructors on that loop as well.

### Known problems

- XSLT does not use the loop yet. Templates and functions that call
  themselves can still overflow a small stack, and so can chains of
  many hundred operators in XQuery and XSLT.

## 0.6.0 — 2026-12-27

### Added

- XML 1.1: documents that declare it, `undeclare-prefixes` in output, and
  `StaticContext::set_xml11` for the rules that XPath and XQuery leave
  open.
- `tests/w3c_fots.rs` runs the W3C and QT4CG catalogues for XPath and
  XQuery, 3.1 and 4.0. It replaces `w3c_xpath.rs` and `w3c_xquery.rs`.
- `DocSet::add_validated` and `set_validation` take a document with what
  validating it found. Nodes then have the values that the schema gives
  them, an element of element-only content has none (`FOTY0012`), and
  `fn:schema-type`, `fn:node-type-annotation` and
  `fn:atomic-type-annotation` describe the types of the schema.
- `fn:element-to-map` uses the types of a schema: typed values, lists as
  arrays, and `#fn:null` for `xsi:nil`.

### Fixed

- XSLT: `xsl:source-document` and `xsl:merge-source` validate their
  documents when `validation` or `type` asks for it. Both were ignored.
- `schema-element(E)` looks at the declaration of the node's own name for
  `nillable` and the type, not at `E`, and does not match an untyped node
  when that type has no name.
- XPath 3.1: `xs:error` and `xs:dateTimeStamp` are known, a `let` clause
  cannot follow another without a comma, `castable` refuses functions
  with `FOTY0013`, `fn:format-integer` takes modifiers such as `o(-er)`,
  and the types of functions such as `fn:filter#2` are those of 3.1.
- `fn:element-with-id` found elements by any ID in a list. Only a list
  of one ID counts.
- `fn:abs` and unary minus failed for integers beyond 128 bits.
- `fn:doc` gave the first result again when called with other options.
- `xsl:import-schema` finds what a schema includes when the stylesheet's
  base is a `file:` or `http:` URI, and what an inline schema includes.
- `xsl:attribute` with `validation="strict"` or `"lax"` reports an
  invalid value as `XTTE1510` or `XTTE1515`. It was `XTTE1540`.
- Canonical XML wrote `>` in attribute values as `&gt;`.
- `following` and `preceding` from an attribute or namespace node were
  empty. They start from its element, whose children follow it.
- Stylesheets can call the functions that XPath 4.0 adds, such as
  `parse-csv` and `char`. They were `XPST0017`.
- Recursive stylesheet functions need about a quarter less stack in debug
  builds.

## 0.2.0 to 0.5.0 — 2026-12-21 to 2026-12-26

### Added

- **XPath 4.0**: the rest of the language and of the F&O 4.0 functions.
  New are JNodes (`Item::JNode`) and paths over maps and arrays, record
  and enumeration types, keyword arguments, pipelines, string templates,
  `fn:update`, `fn:element-to-map`, CSV, dates as records, hashes and
  `fn:invisible-xml` (Invisible XML 1.0).
- `xpath::parse_xpath31` reads an expression by the rules of 3.1.
- `fn:doc` and `fn:parse-xml` take options. `dtd-validation` checks a
  document against its DTD, and `trust-external` reads external DTDs and
  entities. `fn:id` and `fn:idref` use the ID types of a DTD.
- `html` feature: `fn:parse-html` and `fn:html-doc`.
- `fn:format-dateTime` knows time zones by name (Unix, with `std`).
- `tests/w3c_xpath.rs` runs the QT4CG catalogue for XPath 4.0.
- **The `exege` command (`cli` feature)**: `exege xpath`, `exege xslt`
  and `exege xquery` for XML and EXI files.
- XPath 1.0 compatibility mode, for stylesheets and elements with
  `version="1.0"`, and `exsl:node-set`.
- XSLT compile errors name the expression, the element and the module.
- **XQuery 3.1 (`xquery`)**: library modules and `ModuleResolver`,
  `fn:load-xquery-module`, windows, `group by`, `switch`, `typeswitch`,
  `try`/`catch`, string constructors, annotations, all computed
  constructors, `declare option output:` serialization, and the static
  checks of the prolog and of names.
- `Query::compile_with`, `evaluate_in` and `serialize`.
- `StaticContext::set_default_collation`, and
  `DynamicContext::with_collection` for `fn:collection`.
- `tests/w3c_xquery.rs` runs the W3C QT3 catalog as XQuery.
- `normalization-form` is applied when serializing, and character maps
  apply to JSON strings.

### Changed

- Maps share their entries, so `map:put` and `map:remove` no longer copy
  the map. `XdmMap::entries` returns an iterator, `Entries`, not a slice,
  and `XdmMap::remove` is new.
- `fn:sort` is about 1.4 times as fast as before XPath 4.0, and calls of
  functions and lookups of variables take less time.
- Ranges longer than the sequence limit work where their items are not
  all needed: in `fn:drop-while`, `fn:take-while`, `fn:tail`, `fn:trunk`,
  `fn:starts-with-subsequence`, `fn:ends-with-subsequence`, `some`,
  `every`, and folds that end with `if (…) then $acc else …`. A `for`
  over a range no longer builds the range.
- `Item` has the new variant `JNode`. A `match` on `Item` needs an arm
  for it.
- `parse` follows XPath 4.0 where it differs from 3.1. A step on
  something that is not a node is `XPTY0004`. Numbers compare exactly, so
  `1.1 eq 1.1e0` is false. The parameter types of function types are
  invariant. `fn:replace` accepts a pattern that matches nothing.
- Modules and stylesheets that `fn:load-xquery-module` and
  `fn:transform` load read no external resources, unless the option
  `trusted` is true. Before 4.0 this does not apply.
- The syntax tree in `xquery::ast` is new. `XQExpr` replaces the old
  types, and `xpath::Expr` has an `XQuery` variant with the feature on.
- Query results may be any mix of items. Constructed nodes live in the
  context's `DocSet`.

### Fixed

- Validating a document against a DTD takes little time however deeply a
  content model nests `+`. A model of 150 bytes could hang it.
- `trim-rows` of `fn:parse-csv` fails when it would add more fields than
  the sequence limit. 24 KB of text could take gigabytes of memory.
- JSON strings that hold U+FFFE or U+FFFF without an escape give them to
  `fallback`, as those with an escape do.
- Names in the grammars of `fn:invisible-xml` may end with a full stop.
- `dtd-validation` refuses what is not well-formed in a DTD, such as text
  after the name in a DOCTYPE or after the value of an entity.
- `fn:xml-to-json` takes keys that are different halves of a surrogate
  pair as different, and no longer compares every key with every other.
- `fn:format-number` wrote the smallest double as `5.0e-324`. The closest
  two digits are `4.9e-324`.
- `xsl:result-document` without `href` lost its result, and `exege xslt`
  refused to write it. It is the principal result now. Writing a main
  result as well is `XTDE1490`.
- `xsl:sort` was refused after `xsl:with-param` in
  `xsl:apply-templates`.
- Attributes of extension elements that are not XPath were compile
  errors. They are errors only if the element runs.
- `fn:doc` and `fn:parse-xml` dropped references to entities that only
  an external DTD declares. They are errors now.
- `fn:sort` and `array:sort` ignored their collation.
- `fn:min` and `fn:max` accepted durations of different types.
- `fn:id`, `fn:document-uri` and others kept no focus when used as
  function items.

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
