# exege

`exege` is a Rust crate targeting the W3C XPath 4.0, XQuery 4.0, and
XSLT 4.0 drafts, built on [`exi`](https://github.com/arcriley/exi).

## What it aims to do

- XSLT 4.0 in Rust on `exi::dom::Document` as the immediate goal,
  starting with XDM 4.0 and XPath 4.0.
- XQuery 4.0 sharing the same core later.
- A pure Rust crate for now, with a `no_std` core using `alloc` that
  matches `exi`.

## Features

The default feature is `std`.

| Feature | Adds |
|---|---|
| `std` | Enables `exi/std` and standard library conveniences |

## Building and testing

`Cargo.toml` currently points at the sibling `../exi` checkout as a
path dependency.

```sh
cargo test                                # default features
cargo build --lib --no-default-features   # the no_std + alloc crate
cargo doc --all-features --no-deps        # documentation
```

## Status

Early development. The basic crate layout is in place; XDM 4.0 and
XPath 4.0 on `exi::dom::Document` are next.

## License

`exege` is available under either the
[Apache License 2.0](LICENSE-APACHE) or the [MIT license](LICENSE-MIT),
at your choice.
