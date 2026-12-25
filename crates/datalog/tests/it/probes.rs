// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! `not` over rules, looked up row by row or worked out as a whole: the answers are the same,
//! and it's the quick way that is taken.

use std::time::{Duration, Instant};

use mentat_datalog::Db;
use mentat_turso_conn::TursoConn;

use super::{db, show};

type Database = Db<TursoConn>;

fn ask(db: &mut Database, query: &str) -> Vec<String> {
    show(&db.run(query).unwrap()[0].rows)
}

/// The answer, the same each way, and whether it looked row by row by itself.
fn both(db: &mut Database, query: &str) -> (Vec<String>, bool) {
    db.set_probes(false, false);
    let plain = ask(db, query);
    let before = db.probe_counts()[0];
    db.set_probes(true, true);
    assert_eq!(ask(db, query), plain, "{query}");
    assert!(db.probe_counts()[0] > before, "never looked: {query}");
    db.set_probes(true, false);
    let before = db.probe_counts()[0];
    assert_eq!(ask(db, query), plain, "{query}");
    (plain, db.probe_counts()[0] > before)
}

const FAILS: &str =
    "fails(P, Q) :- mon(P), mon(Q), stat(S), not (base(P, S, V), base(Q, S, W), V > W).";

/// 2 is better than 1 in every stat, 3 has no value for one, and 99 doesn't exist.
fn pokemon(stats: &str) -> Database {
    let mut db = db();
    db.run(&format!(
        ".rel mon(id: int) key id .rel stat(id: int) key id
         .rel base(p: int, s: int, v: int?) key p, s .rel duo(p: int, q: int)
         mon(1). mon(2). mon(3). {stats}
         base(1, 1, 10). base(1, 2, 10). base(2, 1, 20). base(2, 2, 20).
         base(3, 1, 30). base(3, 2, null).
         duo(1, 2). duo(2, 1). duo(3, 1). duo(1, 99). duo(99, 1). duo(99, 98).
         {FAILS}"
    ))
    .unwrap();
    db
}

#[test]
fn better_in_every_stat() {
    let named = "?- duo(P, Q), not fails(P, Q).";
    let inline = "?- duo(P, Q), not (stat(S), not (base(P, S, V), base(Q, S, W), V > W)).";
    let mut db = pokemon("stat(1). stat(2).");
    // `fails` is only about those that exist, so 99 never fails. The condition in brackets has
    // no such limit.
    let of = |rows: [&str; 4]| rows.map(String::from).to_vec();
    assert_eq!(
        both(&mut db, named),
        (of(["1|99", "2|1", "99|1", "99|98"]), true)
    );
    assert_eq!(both(&mut db, inline), (vec!["2|1".into()], true));
    // One pair, and all.
    assert_eq!(
        both(&mut db, "?- not fails(2, 1), mon(2)."),
        (vec!["".into()], true)
    );
    let all = "?- mon(P), mon(Q), not fails(P, Q).";
    assert_eq!(both(&mut db, all), (vec!["2|1".into()], true));
    // Without any stat, everybody is better than everybody.
    let mut db = pokemon("");
    assert_eq!(both(&mut db, named).0.len(), 6);
    assert_eq!(both(&mut db, inline).0.len(), 6);
    assert_eq!(both(&mut db, all).0.len(), 9);
}

/// The same relation in several places: each is decided by itself.
#[test]
fn several_places() {
    let mut db = pokemon("stat(1). stat(2).");
    db.run(".rel likes(who: int, p: int, q: int) likes(1, 1, 2). likes(2, 1, 2). likes(3, 2, 1).")
        .unwrap();
    // Next to each other, in one question. Two `not`s once made Turso lose rows.
    let two = "?- duo(P, Q), duo(Q, R), not fails(P, Q), not fails(Q, R).";
    assert_eq!(
        both(&mut db, two).0,
        ["1|99|1", "1|99|98", "2|1|99", "99|1|99"]
    );
    let positive = "?- duo(P, Q), fails(P, Q), not fails(Q, P).";
    assert_eq!(both(&mut db, positive).0, ["1|2"]);
    let rules = "a(P, Q) :- duo(P, Q), not fails(P, Q). b(W) :- likes(W, P, Q), not fails(P, Q).
        ?- b(W), a(P, Q), W = P.";
    assert_eq!(both(&mut db, rules).0, Vec::<String>::new());
    assert_eq!(
        both(&mut db, "?- likes(W, P, Q), not a(P, Q).").0,
        ["1|1|2", "2|1|2"]
    );
}

/// Where many rows ask for the same few values, or a search would read many rows for each, all
/// is worked out once.
#[test]
fn slow_searches_are_left_alone() {
    let mut db = db();
    let staff: String = (0..600)
        .map(|i| format!("emp({i}, {}). in({}, {i}). ", i % 3, i % 3))
        .collect();
    db.run(&format!(
        ".rel emp(id: int, dept: int) key id .rel in(dept: int, emp: int)
         .rel phone(emp: int, n: int, v: int) key emp, n
         .rel first(id: int) first(1). first(2).
         {staff}
         phone(1, 1, 5). phone(2, 1, 7). phone(2, 2, 9).
         late(D) :- in(D, E), E > 599.
         high(E) :- phone(E, _, V), V > 6."
    ))
    .unwrap();
    // Each department would be looked through 200 times.
    let (found, looked) = both(&mut db, "?- emp(E, D), E < 5, not late(D).");
    assert_eq!((found.len(), looked), (5, false));
    let why = db.explain("?- emp(E, D), not late(D).").unwrap();
    let says = "Works out all rows of `late` first, because the same values may come many times.";
    assert!(why.contains(says), "{why}");
    // All of a large table: a join is as good.
    let (found, looked) = both(&mut db, "?- emp(E, _), not high(E).");
    assert_eq!((found.len(), looked), (599, false));
    // Two, of many.
    let phones: String = (10..700).map(|i| format!("phone({i}, 1, 1). ")).collect();
    db.run(&phones).unwrap();
    let (found, looked) = both(&mut db, "?- first(E), not high(E).");
    assert_eq!((found, looked), (vec!["1".into()], true));
    let why = db.explain("?- first(E), not high(E).").unwrap();
    assert!(
        why.contains("Looks into `high` for one row at a time."),
        "{why}"
    );
}

/// What can't be looked into, and why.
#[test]
fn the_plain_way_and_why() {
    let mut db = pokemon("stat(1). stat(2).");
    db.run(
        "to(X, Y) :- duo(X, Y). to(X, Z) :- to(X, Y), duo(Y, Z).
         many(P) :- total(P, N), N > 1. total(P, count()) :- duo(P, _).
         far(P) :- base(P, _, V), V * 2 > 50.",
    )
    .unwrap();
    db.set_probes(true, true);
    for (rel, why) in [
        ("to(P, P)", "it is recursive"),
        ("many(P)", "it counts or sums"),
        ("far(P)", "it calculates"),
    ] {
        let q = format!("?- mon(P), not {rel}.");
        let text = db.explain(&q).unwrap();
        assert!(text.contains(&format!("first, because {why}.")), "{text}");
    }
    let loops = "ok(P) :- mon(P), P = 2. ok(Q) :- ok(P), duo(P, Q), not fails(P, Q). ?- ok(X).";
    // From 2 to 1, to 99, to 98.
    assert_eq!(ask(&mut db, loops), ["1", "2", "98", "99"]);
    let text = db.explain("?- ok(X).").unwrap();
    assert!(text.contains("it is read in a recursion"), "{text}");
}

/// Constraints and stored results decide by the rules as they are written.
#[test]
fn constraints_and_stored_results() {
    for always in [false, true] {
        let mut db = pokemon("stat(1). stat(2).");
        db.set_probes(true, always);
        db.set_twice(true);
        db.run(
            ".rel boss(p: int, q: int)
             :- boss(P, Q), fails(P, Q).
             :- boss(P, _), not (base(P, S, V), stat(S), V > 5).
             best(P, Q) :- duo(P, Q), not fails(P, Q). .store best
             ?- best(X, Y).",
        )
        .unwrap();
        db.run("boss(2, 1).").unwrap();
        assert!(db.run("boss(1, 2).").is_err());
        assert!(db.run("boss(99, 1).").is_err());
        // Now 2 isn't better any more.
        assert!(db.run("base[2, 1].v := 9.").is_err());
        db.run("-boss(2, 1). base[2, 1].v := 9.").unwrap();
        assert_eq!(ask(&mut db, "?- best(X, Y)."), ["1|99", "99|1", "99|98"]);
        // Without stats, all are.
        db.run("-stat(_).").unwrap();
        assert_eq!(ask(&mut db, "?- best(X, Y).").len(), 6);
    }
}

/// A prepared question is planned again once the tables have grown a lot.
#[test]
fn a_prepared_question_follows_the_size() {
    let mut db = db();
    db.run(
        ".rel a(id: int) key id .rel b(id: int) key id a(1). b(1).
         low(X) :- a(X), b(Y), Y < X.",
    )
    .unwrap();
    let mut asked = db.prepare("?- a(X), not low(X).").unwrap();
    db.run_prepared(&mut asked, &[]).unwrap();
    assert_eq!(db.probe_counts(), [1, 0]);
    for rel in ["a", "b"] {
        let all: String = (2..6_000).map(|i| format!("{rel}({i}). ")).collect();
        db.run(&all).unwrap();
    }
    db.run("-b(Y) :- b(Y), Y > 3.").unwrap();
    assert_eq!(db.run_prepared(&mut asked, &[]).unwrap()[0].rows.len(), 1);
    // It has been counted since, and then again.
    let [looked, _] = db.probe_counts();
    assert_eq!(looked, 1);
}

/// A side of an `or` that lacks a name gets it from the row it is about, and not every value
/// there is. That was 4 million rows here.
#[test]
fn a_side_of_an_or_is_about_the_same_row() {
    let mut db = db();
    let all: String = (0..2_000)
        .map(|i| format!("emp({i}, {i}). blocked({i}). "))
        .collect();
    db.run(&format!(
        ".rel emp(id: int, pay: int) key id .rel blocked(id: emp) key id {all} emp(9999, 7). emp(9998, 5000)."
    ))
    .unwrap();
    db.set_deadline(Some(Instant::now() + Duration::from_secs(20)));
    let (found, _) = both(&mut db, "?- emp(E, P), not (blocked(E) or P < 100).");
    assert_eq!(found, ["9998|5000"]);
    let (found, _) = both(
        &mut db,
        "?- emp(E, P), (blocked(E) or P < 100), P < 1, not (P > 5, blocked(E)).",
    );
    assert_eq!(found, ["0|0"]);
}
