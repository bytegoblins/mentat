# Contributing

## Development environment

You need a Rust toolchain. `rust-toolchain.toml` pins the version, and
rustup installs it on the first `cargo` command. With
[Nix](https://nixos.org/), `nix develop` opens a shell with the same
toolchain.

The browser build also needs the `wasm32-unknown-unknown` target and
`wasm-bindgen-cli` (the version in `.github/workflows/ci.yml`), and its tests
run in Node.

## Building and testing

```bash
cargo build                    # the default workspace members
cargo test                     # their tests
cargo test -p mentatdb --features mino     # with scripting
cargo test -p mino-rs          # the interpreter
cargo test -p mentat_turso     # the Turso store
cargo test -p mentat_wasm --target wasm32-unknown-unknown   # the browser build, in Node
cargo build -p mentat_sqlite_ext && crates/sqlite/ext/test/smoke.sh   # the SQLite extension
```

`crates/turso`, `crates/wasm` and `crates/sqlite/ext` are workspace members
but not default members, so a plain `cargo test` skips them.

## Project structure

See [Architecture](architecture.md#crate-map) for the crate map. In short:
`crates/edn`, `core-traits` and `core` parse and model values; the
`crates/sqlite/query-*` crates compile Datalog to SQL; `crates/sqlite/db` is
the transactor and SQLite storage; `crates/sqlite/mentat` is the public
`Store` API; `crates/turso` and `crates/wasm` are the Turso store and its
browser build.

## Code style

The workspace's Clippy settings (`[workspace.lints.clippy]` in `Cargo.toml`)
deny `dbg!`, `todo!`, `unimplemented!`, printing to stdout or stderr, and
`std::process::exit`. CI runs:

```bash
cargo fmt --all --check
cargo clippy --workspace --exclude mentat_sqlite_ext -- -D warnings
```

## Submitting changes

1. Open an issue or comment on one before significant work.
2. Write tests for new behaviour; a bug fix gets a test that fails without
   it.
3. Make sure tests, `cargo fmt` and Clippy pass.
4. Send a pull request to [Codeberg](https://codeberg.org/gregburd/mentat),
   the canonical repository (GitHub is a mirror).

## License

mentat is licensed under Apache-2.0 (the `crates/mino` interpreter keeps its
MIT license). By contributing, you agree that your contributions are licensed
under the same terms.
