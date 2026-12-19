// Integration tests, one module per former tests/*.rs file, linked into a
// single binary: one link and one copy of the crate's dependencies instead of
// one per file. Run one module with `cargo test --test it <module>::`.

mod utils;

mod fulltext;
mod ground;
mod predicate;
mod type_reqs;
mod unsupported;
