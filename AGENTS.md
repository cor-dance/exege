# AGENTS.md

This file is for LLM agents working on this repository. It covers how Arc
works, how the code is laid out, how to build and test it, the
relationship to `exi`, and what is still open.

## The project

- `exege` is a Rust crate targeting the W3C **XPath 4.0, XQuery 4.0,
  and XSLT 4.0** drafts, built on `exi`.
- Hosted at https://github.com/cor-dance/exege
- License `MIT OR Apache-2.0`.
- Edition 2024, `rust-version = "1.87"`.
- One crate with features, no workspace.
- The core is `no_std + alloc` and always compiled; `std` adds standard
  library conveniences.
- Immediate goal: XSLT 4.0 in Rust on `exi::dom::Document`, starting
  with XDM 4.0 and XPath 4.0. `exege` is purely a Rust crate for now.

## Relationship to `exi`

- `../exi` sits alongside this repository for code review and as a local
  path dependency.
- Claude Code and Codex are primarily responsible for `exi`.
- Do not edit `../exi` while working on `exege` unless Arc explicitly
  asks.
- Record any needed `exi` API additions or bugs in `target/LLM.Notes.md`
  or raise them with Arc.

## Coworking with Arc

- Consider Arc an expert in Python with more than 30 years of experience
  (starting with Python 1.2 on 68k NetBSD); framing in PEP-8 and PEP-20
  terms works well.
- Use direct, simple language.
- Avoid double negatives and nested conditions.
- Say what happens and why.
- Say plainly whether you are reporting what you changed, recommending a
  change, or asking a question. Keep those apart.
- Read the actual files before giving advice.
- Ask when something is unclear instead of guessing.
- Commit or push only when Arc asks.
- Arc edits doc comments and doctests himself before committing.
- Keep changes to comments small and in the existing style unless asked.
- Spec rules and their reasons belong in doc comments, next to the code
  they explain.
- Less is more in docs, but the reasons must not get lost. When removing
  doc text, check that any rationale it held survives somewhere.
- Several agents (Codex, Antigravity, Gemini, Claude) may work in this
  repo. Before editing, read `git status`, `git log`, and
  `target/LLM.Notes.md` (if present). Leave alone files another agent
  has uncommitted changes in, and write handoff notes in
  `target/LLM.Notes.md`.
- **Two-way doors**: most decisions are two-way doors that can be
  re-evaluated and changed later once code exists. Prefer moving forward
  with a clean, revisitable choice over trying to settle every detail
  before writing code. Pause to confirm up front only for rare one-way
  doors.

## How code is written here

- Test-driven, doctests first.
- Each public item gets a doctest (a Rust example in its rustdoc
  comment) that works as its unit test.
- Module docs cite the W3C specification sections they implement and
  carry tables of rules where helpful.
- `rustfmt.toml` enforces 79-column code and 72-column comments.
- Broken and private rustdoc intra-doc links are denied as errors.
- Linear only, no recursion. A function never calls itself, directly or
  through anything it calls: if A calls B, then nothing B calls may lead
  back to A. Code that walks an expression, a tree or a value uses a
  loop, with a `Vec` as its stack when it has to come back. Input then
  can't overflow the thread's stack, which aborts the program. Older
  code that still recurses is to be converted. Until then `MAX_NESTING`
  limits nested input, but not long chains such as `1+1+1`.

## Layout

| Path | What it holds |
|---|---|
| `Cargo.toml` | Package metadata, `exi` path dependency, and features |
| `src/lib.rs` | Crate docs, lints, and module list |
| `src/error.rs` | W3C error codes and `Error` type |
| `src/xdm/` | XDM 4.0 values, items, sequences, and `exi::dom::Document` adapter |
| `src/xpath/` | XPath 4.0 lexer, AST, parser, and evaluator |
| `src/xslt/` | XSLT 4.0 AVTs, patterns, compiler, and engine (feature `xslt`) |
| `src/xquery/` | XQuery (feature `xquery`). `parser.rs` expressions, `construct.rs` direct constructors, `prolog.rs` prologs and modules, `check.rs` static checks, `program.rs` linked modules and calls, `eval.rs`, `flwor.rs`, `build.rs` node construction |
| `src/cli/` | The `exege` command (feature `cli`). `main.rs` usage, dispatch and what the commands share, `args.rs` arguments, `files.rs` local files in and out, `entities.rs` entity files of a DOCTYPE, and one file per command |
| `tests/` | Integration tests for `xdm`, `xpath`, `xslt`, and `xquery`. `tests/w3c_*.rs` run the W3C catalogs; `tests/fots/` is what the XPath and XQuery runners share |
| `README.md` | Project overview, build commands, and status |
| `AGENTS.md` | Conventions, `exi` boundary, and open design questions |
| `rustfmt.toml` | Formatting rules matching `exi` |

## Features

Default: `std`, `xml`, `xslt`.

| Feature | Adds |
|---|---|
| `std` | Enables `exi/std`, standard library conveniences, and `math:*` |
| `xml` | Enables `exi/xml` for `fn:parse-xml` |
| `xslt` | Enables the XSLT 4.0 compiler and transformer (`src/xslt/`) |
| `html` | `fn:parse-html` and `fn:html-doc`; `html5ever` finds parse errors |
| `xquery` | Enables XQuery 3.1 with XPath 4.0 expressions (`src/xquery/`) |
| `cli` | The `exege` command (`src/cli/`), with every feature above |

XQuery layers onto XPath. The XPath parser calls the XQuery parser
where the grammars differ, and `Expr::XQuery` holds what only XQuery
has. An XPath expression can never contain one.

## Build and test

```sh
cargo test                                         # default features
cargo test --all-features                          # everything
cargo build --lib --no-default-features            # no_std + alloc crate
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --no-default-features
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features
cargo clippy --all-targets --all-features -- -D warnings
```

The W3C catalogs are not in the repo. README.md says how to fetch and
run them. They count failures, so compare totals with the last run.

`src/xpath/eval/library/` holds the F&O functions as `table.rs`, one row
each with the signature the spec gives, and one file per group.
`tools/unicode_tables.py UCD-DIR graphemes` writes `graphemes/tables.rs`.
`StaticContext::xpath31` marks what 4.0 changed. A sandboxed
`DynamicContext` has no resolvers: untrusted modules and stylesheets run
in one.

Feature-gated items can't be doc links from code that is always built.
Check `cargo doc` with features off when you add feature-gated items.

## Current design choices (two-way doors)

These choices can be revisited as code and tests teach us more:

- **Spec target**: W3C XPath 4.0, XQuery 4.0, and XSLT 4.0 drafts.
- **Tree model**: `exi::dom::Document` first. Streaming on `exi` Layer 1
  is a possible future goal.
- **Names**: resolve QNames against `Document::strings()` and match with
  `GlobalName` integers.
- **Values (`exi::Value` / XDM 4.0)**: XDM 4.0 `Item`/`Atomic` types
  reuse `exi`'s value types (`Decimal`, `DateTime`, `Name`/`GlobalName`).
  Default to Basic XSLT untyped atomization with a zero-parse fast path
  over `exi::Value`, plus opt-in typed mode. Because `exi` always has
  the schema, modifying or copying a document without changing its
  schema should preserve typed `exi::Value`.
- **Adjacent text nodes**: `exi` may be updated to merge successive
  string nodes (also useful when nodes use different character sets).
  Until then, `exege` handles unmerged text nodes cleanly.

## Future / Out of scope for now

- Streaming or event-based evaluation on `exi` Layer 1.
- C ABI or Python bindings.
- Full XSD validation beyond EXI typed values.
