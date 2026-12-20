# Fuzzing `exege`

This directory is a standalone `cargo-fuzz` workspace matching `../exi/fuzz/`.

```sh
cargo +nightly fuzz run xpath
cargo +nightly fuzz run avt
cargo +nightly fuzz run pattern
cargo +nightly fuzz run xquery
```
