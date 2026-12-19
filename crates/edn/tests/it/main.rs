// Integration tests, one module per former tests/*.rs file, linked into a
// single binary: one link and one copy of the crate's dependencies instead of
// one per file. Run one module with `cargo test --test it <module>::`.

mod parse_contract;
mod query_tests;
mod serde_support;
mod tests;
