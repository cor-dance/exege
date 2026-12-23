# Fuzzing exege

Fuzz targets for `cargo fuzz` (libFuzzer, nightly Rust), in a workspace
of their own as in `../exi/fuzz/`.

```sh
cargo install cargo-fuzz                # once
python3 fuzz/seed.py [QT4 tests]        # from the repository root
cd fuzz
cargo +nightly fuzz run ixml -- -max_total_time=3600 -rss_limit_mb=2048 -timeout=10 -max_len=4096
```

The corpus and `artifacts/` are not in git. To replay a failure, give its
file instead of the options.

Leave out `-O`: it is faster, but turns off overflow checks and debug
assertions, and so hides bugs that panic in a debug build.

Every target must fail cleanly on bad input: an error, never a panic, a
hang or memory growth past the limit. Those for the parsers that
XPath 4.0 adds also check that two ways of doing the same thing agree:

| Target | Input | Checks |
|---|---|---|
| `xpath` | XPath expression | parses or fails |
| `avt` | attribute value template | parses or fails |
| `pattern` | XSLT match pattern | parses or fails |
| `xquery` | XQuery module | compiles or fails |
| `json` | flags byte, JSON text | accepted exactly when serde_json accepts it, apart from the nesting limit and duplicate keys, with the same values; the same after `json-to-xml` and `xml-to-json`, and after `serialize` and `parse-json` |
| `csv` | flags byte, CSV text | rows written with every field quoted read back the same; `csv-to-xml` has the same fields; the names lead to their columns |
| `ixml` | grammar, NUL, input | the grammar as text, and as the XML that `invisible-xml()` makes of it, are accepted alike and give the same result |
| `dtd` | flags byte, document, then up to three files, NUL between | a valid document is the same document as when it is not validated |

The first byte chooses the options. `ixml` skips grammars over 600 bytes
and inputs over 60, because an ambiguous grammar takes time in the cube
of the input.
