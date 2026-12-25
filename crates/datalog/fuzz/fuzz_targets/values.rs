//! Dates, times and UUIDs as text.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mentat_datalog::fuzz;

fuzz_target!(|text: &str| fuzz::value(text));
