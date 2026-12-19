// Integration tests, one module per former tests/*.rs file, linked into a
// single binary: one link and one copy of the crate's dependencies instead of
// one per file. Run one module with `cargo test --test it <module>::`.

#[macro_use]
extern crate mentat;

mod api;
mod auto_index;
mod cache;
mod count;
mod datomic_tx_tempid;
mod entity_builder;
mod enum_idents;
mod external_test;
mod get_else;
mod history_and_inputs;
mod ident_upsert;
mod mino_script;
mod offset;
mod ordered_list_doc;
mod pull;
mod query;
mod recursive_rules;
mod resolve_avs;
mod scale_regressions;
mod script_model;
mod stale_store;
mod tempid_not_an_entity;
mod tx_fns;
mod unique_move;
mod vocabulary;
