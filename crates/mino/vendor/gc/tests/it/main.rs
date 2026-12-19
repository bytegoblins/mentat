// Integration tests, one module per former tests/*.rs file, linked into a
// single binary: one link and one copy of the crate's dependencies instead of
// one per file. Run one module with `cargo test --test it <module>::`.

mod deep_chains;
mod derive_bounds;
mod finalize;
mod from_box;
mod from_raw;
mod gc_cell_ref;
mod gc_semantics;
mod gymnastics_cycle;
mod i128;
mod ignore_trace;
mod phantom_data;
mod serde;
mod trace_impl;
mod unsized_types;
