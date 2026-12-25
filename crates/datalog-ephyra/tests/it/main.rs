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

mod both;
mod changes;
mod conditions;
mod declared;
mod denials;
mod engine;
mod gen;
mod groups;
mod model;
mod reference;
mod rest;
mod search;
mod shapes;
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

/// Stored results follow changes to the facts.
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

/// Rows after `.change` are the old ones, converted.
#[test]
fn shapes_match_the_reference() {
    let cfg = Config::default().tests(800).name("shapes");
    let files = Files::new();
    let cases = shapes::case.with_shrink(shapes::less);
    engine::report(check(&cfg, cases, |c| shapes::agrees(c, &files.next())));
}

/// A relation with facts and rules is one with rules that reads another with facts.
#[test]
fn facts_and_rules_are_two_relations() {
    let cfg = Config::default().tests(300).name("both");
    let cases = both::case.with_shrink(both::less);
    engine::report(check(&cfg, cases, both::agrees));
}

/// Ints and reals compare exactly, and add up as they should.
#[test]
fn numbers_match_the_reference() {
    let cfg = Config::default().tests(1500).name("numbers");
    let cases = rest::numbers.with_shrink(rest::less_numbers);
    engine::report(check(&cfg, cases, rest::numbers_agree));
}

/// Rules that calculate end, or say that they may not.
#[test]
fn endless_rules_are_stopped() {
    let cfg = Config::default().tests(800).name("endless");
    let cases = rest::endless.with_shrink(rest::less_endless);
    engine::report(check(&cfg, cases, rest::endless_ends));
}

/// A table that others write to and alter through the same connection.
#[test]
fn others_may_alter_a_table() {
    let cfg = Config::default().tests(400).name("outside");
    let cases = rest::outside.with_shrink(rest::less_outside);
    engine::report(check(&cfg, cases, rest::outside_agrees));
}

/// Triggers, foreign keys and second names change more than what we write.
#[test]
fn rows_may_change_on_the_side() {
    let cfg = Config::default().tests(1_000).name("side");
    let cases = rest::side.with_shrink(rest::less_side);
    engine::report(check(&cfg, cases, rest::side_agrees));
}

/// Enough rows for counts, indexes and temporary tables to matter.
#[test]
fn many_rows_match_the_reference() {
    let cfg = Config::default().tests(25).name("many");
    let cases = rest::many.with_shrink(rest::less_many);
    engine::report(check(&cfg, cases, rest::many_agree));
}

/// Values that are only passed on are the same however they are worked out.
#[test]
fn spreading_matches_the_loop() {
    let cfg = Config::default().tests(1_000).name("spreads");
    let cases = rest::spreads.with_shrink(rest::less_spreads);
    engine::report(check(&cfg, cases, rest::spreads_agree));
}

/// Two connections that take turns know what the other one did.
#[test]
fn two_connections_agree() {
    let cfg = Config::default().tests(300).name("shared");
    let files = Files::new();
    let cases = rest::shared.with_shrink(rest::less_shared);
    engine::report(check(&cfg, cases, |c| rest::shared_agree(c, &files.next())));
}

/// `pull` follows references as far as they go, now and in every earlier state.
#[test]
fn repeated_references_match_the_reference() {
    let cfg = Config::default().tests(500).name("bosses");
    let cases = rest::bosses.with_shrink(rest::less_bosses);
    engine::report(check(&cfg, cases, rest::bosses_agree));
}

/// Stored sums and counts of everything are the same as if they weren't stored.
#[test]
fn stored_totals_match() {
    let cfg = Config::default().tests(200).name("totals");
    let cases = rest::totals.with_shrink(rest::less_totals);
    engine::report(check(&cfg, cases, rest::totals_agree));
}

/// A commit succeeds if it breaks no constraint, and changes nothing otherwise.
#[test]
fn constraints_match_the_reference() {
    let cfg = Config::default().tests(1_500).name("denials");
    let cases = denials::case.with_shrink(denials::less);
    engine::report(check(&cfg, cases, denials::agrees));
}

/// The same with one constraint and many writes, almost all with short checks.
#[test]
fn constraints_hold_through_many_writes() {
    let cfg = Config::default().tests(600).name("long_denials");
    let cases = denials::long.with_shrink(denials::less);
    engine::report(check(&cfg, cases, denials::agrees));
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

/// Conditions in brackets, by hand: the answers, today's rules, and the evaluator.
#[test]
fn nested_conditions_have_the_meaning_written_down() {
    conditions::fixed_cases_are_right();
    conditions::pays_are_right();
    conditions::mistakes_are_noticed();
    conditions::wrong_errors_are_noticed();
}

/// And random ones: asked, named, counted, forbidden, and to change something.
#[test]
fn nested_conditions_match_the_reference() {
    let cfg = Config::default().tests(2_500).name("conditions");
    let cases = conditions::case.with_shrink(conditions::less);
    engine::report(check(&cfg, cases, conditions::agrees));
}

/// `count(…) per V` and `top 3 by E per V`, also with ties.
#[test]
fn groups_match_the_reference() {
    groups::fixed_cases_are_right();
    let cfg = Config::default().tests(2_000).name("groups");
    let cases = groups::case.with_shrink(groups::less);
    engine::report(check(&cfg, cases, groups::agrees));
}

/// `:=`, whole rows and `-`, one after the other.
#[test]
fn changes_match_the_reference() {
    let cfg = Config::default().tests(1_500).name("changes");
    let cases = changes::case.with_shrink(changes::less);
    engine::report(check(&cfg, cases, changes::agrees));
}

/// `unique`, references and `{ … }` in declarations.
#[test]
fn declared_constraints_match_the_reference() {
    let cfg = Config::default().tests(600).name("declared");
    let cases = declared::case.with_shrink(declared::less);
    engine::report(check(&cfg, cases, declared::agrees));
}
