# exege

`exege` is a Rust crate targeting the W3C XPath 4.0, XQuery 4.0, and
XSLT 4.0 drafts, built on [`exi`](https://github.com/arcriley/exi).

## What it does

- **XDM 4.0 (`xdm`)**: Atomic values (reusing `exi::Decimal`,
  `exi::DateTime`, and `exi::Name`/`GlobalName`), items, maps, arrays,
  function items, sequences, and a `TreeView` / `DocSet` adapter over
  `exi::dom::Document` (supporting both borrowed and owned temporary
  documents) that handles unmerged text nodes and offers both default
  untyped atomization (with a zero-parse `fast_f64` fast path) and
  opt-in typed mode.
- **XPath 4.0 (`xpath`)**: The whole language and function library,
  except schema types (see [XPath 4.0 tests](#xpath-40-tests)). JNodes,
  records, `fn:update`, Invisible XML, DTD validation, and
  `parse_xpath31` for the rules of 3.1. Lexer (with nested comments, NCName hyphens,
  and `Q{uri}local`), AST for all 13 axes, recursive-descent parser,
  maps, arrays, `?` lookup, inline functions and closures, named
  function references (`name#arity`), partial function application,
  dynamic calls and arrow expressions, higher-order functions (`for-each`,
  `filter`, `fold-left`, `fold-right`, `for-each-pair`, `sort`, `apply`,
  plus `map:*`/`array:*` HOFs), type expressions (`instance of`,
  `treat as`, `cast as`, `castable as`), `HostFunctions`, runtime call
  depth and sequence length limits, `GlobalName` integer matching,
  dates/times/durations (constructors, comparisons, arithmetic,
  component extractors), zero-dependency `no_std` regex (`matches`,
  `replace`, `tokenize`, `regex-group`), RFC 8259 JSON (`parse-json`),
  `map:entries`, `array:members`, and core F&O 4.0 functions (including
  `distinct-values`, `deep-equal`, `index-of`, `format-number`, and
  cardinality helpers).
- **XSLT 4.0 (`xslt`, default feature)**: Attribute and text value
  templates, match patterns with §6.5 default priorities, stylesheet
  compiler, and transformer preserving typed `exi::Value` on `xsl:copy`
  and `xsl:copy-of`. Supports templates, modes (including `#current`),
  priorities, params (including `tunnel="yes"`), variables (including
  temporary trees), `sort`, `if`, `choose`, `for-each`,
  `for-each-group`, `number`, `xsl:key`/`key()`, `xsl:function`,
  `current()`, `xsl:include`/`xsl:import` (deny-by-default via
  `ModuleResolver`, `MemoryResolver`, or sandboxed `std` `DirResolver`),
  `fn:doc()`/`fn:doc-available()` (deny-by-default via
  `DocumentResolver`), `xsl:analyze-string`, `xsl:attribute-set`,
  `xsl:output`, `xsl:result-document`, `xsl:apply-imports`,
  `xsl:next-match`, `xsl:strip-space` / `xsl:preserve-space`,
  `xsl:try`/`xsl:catch`, `xsl:message`, dynamic node constructors, and
  runtime recursion / output node / sequence length limits.
- **XQuery 3.1 with XPath 4.0 expressions (`xquery` feature)**: Full
  prologs, library modules (deny-by-default via `ModuleResolver`) and
  `fn:load-xquery-module`, FLWOR with windows, `group by` and collations,
  direct and computed constructors, `switch`, `typeswitch`,
  `try`/`catch`, string constructors, annotations and `declare option
  output:` serialization.
- **Pure Rust, `no_std + alloc`**: Matches `exi`. Standalone
  `cargo-fuzz` targets live under `fuzz/`.

## Example

```rust
use exi::dom::Document;
use exi::strings::{GlobalConfig, GlobalStrings};
use exege::xpath::evaluate;
use exege::xslt::Stylesheet;

let strings = GlobalStrings::new(GlobalConfig::new())?;
let src = Document::parse_xml(
    &strings,
    br#"<list><item name="a">1</item><item name="b">2</item></list>"#,
)?;

assert_eq!(evaluate("count(/list/item)", &src)?.first().unwrap()
    .as_atomic().unwrap().to_xpath_string(), "2");

let xsl = br#"<xsl:stylesheet version="4.0"
    xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
  <xsl:template match="/list">
    <ul><xsl:apply-templates select="item"/></ul>
  </xsl:template>
  <xsl:template match="item">
    <li xsl:expand-text="yes">{@name}: {.}</li>
  </xsl:template>
</xsl:stylesheet>"#;
let sheet = Stylesheet::compile(&Document::parse_xml(&strings, xsl)?)?;
let out = sheet.transform(&src)?;
assert_eq!(out.to_xml()?, "<ul><li>a: 1</li><li>b: 2</li></ul>");
```

## Features

Default features: `std`, `xslt`.

| Feature | Adds |
|---|---|
| `std` | Enables `exi/std`, `DirResolver`, and standard library conveniences |
| `xslt` | Enables the XSLT 4.0 compiler and transformer (`src/xslt/`) |
| `xquery` | Enables the XQuery compiler and evaluator (`src/xquery/`) |
| `html` | `fn:parse-html` and `fn:html-doc`, through html5ever |
| `cli` | The `exege` command, with all of the above |

## Command line

```sh
cargo install --path . --features cli
exege xpath 'count(//item)' feed.xml
exege xslt -p title=News -o news.html feed.xsl feed.xml
exege xquery -m json -e 'map { "n": count(//item) }' feed.xml
```

Input is XML or EXI, from files or standard input (`-`). `exege help`
lists the options. The command reads local files only, and
`xsl:result-document` writes only below the output directory.

It runs the DocBook XSL 1.79 stylesheets for HTML, which are XSLT 1.0:

```sh
exege xslt -o book.html docbook-xsl/html/docbook.xsl book.xml
```

An external DTD is not read. If a document uses an entity that only the
DTD declares, `exege` reports an error. Declare the entity in the
document's DOCTYPE instead. EXSLT is not supported, except for
`exsl:node-set`, so stylesheets that write several files through it, such
as DocBook's `xhtml5`, do not work yet.

## Building and testing

`Cargo.toml` currently points at the sibling `../exi` checkout as a
path dependency.

```sh
cargo test                                         # default features
cargo test --no-default-features                   # XDM + XPath only
cargo test --all-features                          # everything
cargo build --lib --no-default-features            # no_std + alloc crate
cargo doc --all-features --no-deps                 # documentation
```

## XPath benchmarks

Run `cargo bench --bench xpath` for all cases or pass words to select
a subset, for example `cargo bench --bench xpath -- union 2048`.

The harness parses the documents and expressions once and checks each
result count before timing evaluation. It warms up each case and reports
the median of ten samples of at least 100 ms each. Spread is the percentage
by which the slowest sample exceeds the fastest. Each run replaces
`target/bench/xpath.csv`. Save a copy before changing revisions and use
the same Rust toolchain, `exi` checkout and machine for both runs.

## W3C XPath tests

The opt-in runner reads the W3C FOTS 3.1 catalog. To run one test set
from the repository root, use

```sh
git clone --depth 1 https://github.com/w3c/qt3tests.git target/w3c-tests
W3C_SET=fn-true cargo test --release --test w3c_xpath -- --ignored --nocapture
```

Set `W3C_TESTS` to use another checkout containing `catalog.xml`.
Omit `W3C_SET` to run the full catalog. Record the checkout revision
with `git -C target/w3c-tests rev-parse HEAD` when comparing runs.

The runner reports failures and skips by case name. Failures make the
command exit unsuccessfully. It supports inline XPath with an absent
context item. It skips unsupported environments, dependencies and
assertions. Some assertions use exege itself to evaluate XPath against
`$result`, so the counts are a compatibility baseline for the supported
subset. Normal Cargo tests use a small offline fixture.

## W3C XQuery tests

The XQuery runner reads the same catalog, with the same `W3C_TESTS` and
`W3C_SET` variables. It uses six threads unless `W3C_JOBS` says
otherwise.

```sh
cargo test --release --all-features --test w3c_xquery -- --ignored --nocapture
```

It reports two totals: every case that applies to XQuery 3.1, most of
which are plain XPath, and the cases only XQuery can run. Each comes as
a share of the cases run and of all that apply.

At revision `201a6e46`:

| Cases | Passed | Failed | Skipped | Of those run | Of all |
|---|---|---|---|---|---|
| All for XQuery 3.1 | 29983 | 96 | 1470 | 99.68% | 95.04% |
| XQuery only | 8120 | 91 | 964 | 98.89% | 88.50% |

Skipped cases need something `exege` does not have: schema import and
`validate`, static typing, XSD 1.1, XML 1.1 and a few others. The
runner lists them by reason. Two cases that change a large map once per
key count as failures without being run, because each change copies the
map.

## XPath 4.0 tests

`tests/w3c_xpath.rs` also runs the QT4CG catalogue, with

```sh
git clone --depth 1 https://github.com/qt4cg/qt4tests target/qt4/tests
W3C_TESTS=target/qt4/tests W3C_XPATH_VERSION=4.0 \
  cargo test --release --all-features --test w3c_xpath -- --ignored --nocapture
```

Set `W3C_SHARD` to `0/8` up to `7/8` to run it in parts.

At revision `9758615`, 32,370 cases pass and 31 fail. The runner skips
cases for XQuery only, for schema types, for XML 1.1 and for the EXPath
file and binary modules. What fails:

| Cases | Reason |
|---|---|
| 9 | Ranges of 10^8 items and more: sequences are not lazy, and have a limit |
| 1 | `map-to-element` with an `xml:` element name, which `exi` refuses |
| 12 | The case has character references that only XQuery expands, extra white space in the expected XML, or a missing file |
| 7 | The case expects something else than the current drafts or HTML say |
| 2 | The runner lacks an external entity, or the case wants an XSLT 2.0 processor |

## XSLT 4.0 tests

The opt-in runner reads the QT4CG XSLT 4.0 catalog, including earlier
tests applicable to 4.0. Run it from the repository root with

```sh
git clone --depth 1 https://github.com/qt4cg/xslt40-test target/xslt40
cargo test --release --test w3c_xslt -- --ignored --nocapture
```

Set `W3C_XSLT` to another checkout, `W3C_SET` to a set name, or
`W3C_CASE` to a case name. Record `git -C target/xslt40 rev-parse HEAD`
when comparing results. Failures make the command exit unsuccessfully.
Ordinary Cargo tests exercise offline fixtures.

The runner compares XML trees, string values, errors, XPath assertions
and secondary outputs. It preloads local modules and literal document
references. It reports unsupported dependencies, setup and assertions
separately. XPath assertions use exege itself. The totals measure
compatibility with this subset and depend on the catalog revision.

## Status

Early development. XDM 4.0, XPath 4.0, XSLT 4.0 core and XQuery
3.1 are in place with doctests and integration tests. The syntax that
XQuery 4.0 adds outside XPath is next on the roadmap.

## License

`exege` is available under either the
[Apache License 2.0](LICENSE-APACHE) or the [MIT license](LICENSE-MIT),
at your choice.
