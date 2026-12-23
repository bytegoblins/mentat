// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Random programs and histories against a plain reference, with Ephyra:
//! `make test-ephyra`, or `make ephyra-campaign` for a long run. See README.md.

#![allow(clippy::unwrap_used, clippy::panic)]
#![allow(
    clippy::type_complexity,
    clippy::enum_variant_names,
    clippy::needless_range_loop
)]

mod engine;
mod gen;
mod model;
mod reference;
mod search;
mod syntax;

use ephyra::{check, check_shrinker, Config, GenExt};

use engine::Files;
use model::Case;

#[test]
fn cases_and_smaller_ones_make_sense() {
    let cfg = Config::default().tests(150).seed(1).no_regressions();
    let programs = gen::program.with_shrink(gen::shrink).boxed();
    check_shrinker(&cfg, programs, Case::valid, gen::size).assert_passed();
    let traces = gen::trace.with_shrink(gen::shrink).boxed();
    check_shrinker(&cfg, traces, Case::valid, gen::size).assert_passed();
    let stored = gen::stored.with_shrink(gen::shrink).boxed();
    check_shrinker(&cfg, stored, Case::valid, gen::size).assert_passed();
}

/// Every answer is the one that a plain evaluator finds.
#[test]
fn programs_match_the_reference() {
    let cfg = Config::default().tests(600).name("programs");
    let files = Files::new();
    let cases = gen::program.with_shrink(gen::shrink);
    engine::report(check(&cfg, cases, |c: Case| {
        engine::follow(&c, &files, false)
    }));
}

/// So is every state that a database goes through, and every refusal.
#[test]
fn histories_match_the_reference() {
    let cfg = Config::default().tests(600).name("histories");
    let files = Files::new();
    let cases = gen::trace.with_shrink(gen::shrink);
    engine::report(check(&cfg, cases, |c: Case| {
        engine::follow(&c, &files, true)
    }));
}

/// Stored results follow new facts.
#[test]
fn results_follow_the_reference() {
    let cfg = Config::default().tests(500).name("stored");
    let files = Files::new();
    let cases = gen::stored.with_shrink(gen::shrink);
    engine::report(check(&cfg, cases, |c: Case| {
        engine::follow(&c, &files, true)
    }));
}

#[test]
fn programs_parse_as_written() {
    let cfg = Config::default().tests(20_000).name("syntax");
    let cases = syntax::source.with_shrink(syntax::less_source);
    engine::report(check(&cfg, cases, syntax::parses_back));
}

#[test]
fn no_text_breaks_the_engine() {
    let cfg = Config::default().tests(3_000).name("wild");
    let cases = syntax::wild.with_shrink(syntax::less_wild);
    engine::report(check(&cfg, cases, syntax::never_breaks));
}

/// `match`, through every kind of change.
#[test]
fn searches_match_the_reference() {
    let cfg = Config::default().tests(1_500).name("searches");
    let cases = search::case.with_shrink(search::less);
    engine::report(check(&cfg, cases, search::agrees));
}

/// The lockfile here is a copy, so the tests could end up on an old Turso.
#[test]
fn both_lockfiles_name_the_same_turso() {
    let version = |path: &str| {
        let dir = env!("CARGO_MANIFEST_DIR");
        let lock = std::fs::read_to_string(format!("{dir}/{path}")).unwrap();
        let at = lock.find("name = \"turso_core\"").unwrap();
        lock[at..].lines().nth(1).unwrap().to_string()
    };
    assert_eq!(
        version("Cargo.lock"),
        version("../../Cargo.lock"),
        "see the end of README.md"
    );
}
