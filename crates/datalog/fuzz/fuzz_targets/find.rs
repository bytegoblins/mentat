//! Splitting texts into words, and finding what a query for `match` says in them. The first
//! line is the query and each of the others a text, so that seeds can be written by hand.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mentat_datalog::fuzz;

fuzz_target!(|text: &str| fuzz::query_and_texts(text));
