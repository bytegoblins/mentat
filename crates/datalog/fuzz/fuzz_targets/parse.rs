//! Programs and patterns.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mentat_datalog::fuzz;

fuzz_target!(|text: &str| fuzz::program(text));
