# Proserunner

Proserunner is a Rust 1.92+ prose linter and library. Read
`docs/development.md` before you change code. It describes the data
flow, the module boundaries, and the library API rules.

## Checks

Run every command before you say the work is done:

```console
$ cargo test
$ cargo clippy --all-targets -- -D warnings
$ cargo fmt --check
$ RUSTDOCFLAGS='-D warnings' cargo doc --no-deps
$ cargo check --manifest-path fuzz/Cargo.toml --bins
```

`cargo test` does not check doc links. It does not build the fuzz
targets. `unwrap`, `expect` and `panic!` are denied outside tests.

## Change gates

- A change to what a built-in rule finds: review `tests/snapshots/`
  with `cargo insta review`, then write the change under "Behaviour
  changes" in `CHANGELOG.md`.
- A change to the config, rule or ignore file types: regenerate the
  JSON Schemas with `PROSERUNNER_WRITE_SCHEMAS=1 cargo test json_schemas`.
- A new built-in rule: add `defaults/<name>.toml` with `bad` and `good`
  examples. `build.rs` embeds it.
- A new format, check or output: follow "Adding things" in
  `docs/development.md`.
- A change to `README.md` or `docs/`: keep it readable in a terminal.
  `proserunner guide` embeds these files in the binary.

## Run by hand

Use a scratch home, so the config and ignore lists in
`~/.config/proserunner/` don't change what a run finds:

```console
$ HOME=/tmp/pr XDG_CONFIG_HOME=/tmp/pr/.config XDG_CACHE_HOME=/tmp/pr/.cache target/debug/proserunner docs/
```

## Architecture

Keep I/O at the edges. `scan`, `lint`, `policy`, `check` and `report`
do no I/O, so other tools can use them as a library. Only
`src/commands/console.rs` prints. `docs/development.md` is the source
of truth for the module boundaries and the library conventions.
