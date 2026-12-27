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

## W3C XPath and XQuery tests

One opt-in runner reads both catalogs: the W3C's for 3.1 and the
QT4CG's for 4.0.

```sh
git clone --depth 1 https://github.com/w3c/qt3tests.git target/w3c-tests
git clone --depth 1 https://github.com/qt4cg/qt4tests target/qt4/tests
W3C_LANG=xpath-3.1 cargo test --release --all-features --test w3c_fots -- --ignored --nocapture
W3C_LANG=xpath-4.0 W3C_TESTS=target/qt4/tests \
  cargo test --release --all-features --test w3c_fots -- --ignored --nocapture
```

| Variable | Meaning |
|---|---|
| `W3C_LANG` | `xpath-3.1`, `xpath-4.0`, `xquery-3.1` (default) or `xquery-4.0` |
| `W3C_TESTS` | The checkout with `catalog.xml`, `target/w3c-tests` by default |
| `W3C_SET` | The name of one test set, such as `fn-true` |
| `W3C_JOBS` | Threads, six by default |

Failures make the command exit unsuccessfully, and the runner lists
skipped cases by reason. Some assertions use exege itself to evaluate
XPath against `$result`. Normal Cargo tests use a small offline fixture.

At revisions `201a6e46` (3.1) and `722ef047` (4.0):

| Cases | Passed | Failed | Skipped | Of those run |
|---|---|---|---|---|
| XPath 3.1 | 22404 | 8 | 68 | 99.96% |
| XPath 4.0 | 33719 | 27 | 68 | 99.92% |
| XQuery 3.1 | 31243 | 178 | 123 | 99.43% |
| XQuery 4.0 | 47254 | 350 | 889 | 99.26% |

What fails for XPath 4.0:

| Cases | Reason |
|---|---|
| 11 | `exi` does not say what a complex type contains, or name anonymous types |
| 2 | An element name with the prefix `xml`, which `exi` refuses |
| 14 | The case has a missing file or stray white space, or contradicts the drafts or HTML |

Skipped cases need something `exege` does not have, such as XML 1.1, or
need it to lack something it has. The XQuery totals
leave out the set `app-Demos`, whose case `itunes` does not finish.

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
