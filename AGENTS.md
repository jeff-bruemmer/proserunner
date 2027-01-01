# Proserunner

Proserunner is a Rust 1.92+ prose linter and library. Read
`docs/development.md` before you change code. It is the source of truth
for the data flow, the module boundaries, the library API rules, and
how to add a rule, format, check or output.

## Done

Work is done when every command under "Checks" in
`docs/development.md` passes. `cargo test` alone checks neither doc
links nor the fuzz targets.

## Change gates

A change to any of these has a gate under "Snapshots, schemas and
built-in docs" in `docs/development.md`:

- What a built-in rule finds.
- The config, rule or ignore file types.
- `README.md` or `docs/`.
