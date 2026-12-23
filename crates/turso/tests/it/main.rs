// Integration tests, one module per former tests/*.rs file, linked into a
// single binary: one link and one copy of the crate's dependencies instead of
// one per file. Run one module with `cargo test --test it <module>::`.

mod distance;
mod fts;
mod kept;
mod spike;
mod store;
mod vdbe;
