// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! `count(F | friend(P, F))`, `N = count(P) per V` and `top 3 by E.pay`, next to the same as
//! rules written out by hand. `conditions.rs` and `groups.rs` of `datalog-ephyra` have what they
//! mean with any conditions.

use mentat_datalog::{Db, Value};
use mentat_turso_conn::TursoConn;

use crate::show;

const DATA: &str = "
    .rel emp(id: int, name: text, pay: int?, rate: real?, boss: emp?) key id
    .rel friend(a: emp, b: emp)
    .rel phone(e: emp, no: int)
    .rel won(p: emp, game: int, points: int)
    emp(1, ann, 100, 1.5, null). emp(2, bob, 50, 2.0, 1). emp(3, cy, null, null, 1).
    emp(4, dee, 50, 0.5, 2). emp(5, eve, 20, null, 2).
    friend(1, 2). friend(1, 3). friend(4, 1).
    phone(1, 11). phone(1, 12). phone(2, 21).
    won(1, 1, 10). won(1, 2, 10). won(2, 3, 10). won(2, 4, 9).
";

fn data() -> Db<TursoConn> {
    let mut db = crate::db();
    db.run(DATA).unwrap();
    db
}

fn found(db: &mut Db<TursoConn>, program: &str) -> Vec<String> {
    let all = db.run(program);
    let all = all.unwrap_or_else(|e| panic!("{program}: {e}"));
    show(&all.last().unwrap().rows)
}

fn error(db: &mut Db<TursoConn>, program: &str) -> String {
    match db.run(program) {
        Err(e) => e.message,
        Ok(a) => panic!("{program}: {a:?}"),
    }
}

/// Both give these rows.
fn same(new: &str, by_hand: &str, want: &[&str]) {
    for program in [new, by_hand] {
        assert_eq!(found(&mut data(), program), want, "{program}");
    }
}

#[test]
fn someone_with_two_phones_is_paid_once() {
    same(
        "?- S = sum(E.pay, E | phone(E, _)).",
        "paid(E, P) :- phone(E, _), emp(E, _, P, _, _). s(sum(P)) :- paid(E, P). ?- s(S).",
        &["150"],
    );
    // The older form takes each match, and says so. See `sums_over_a_join`.
    let old = "s(sum(P)) :- phone(E, _), emp(E, _, P, _, _). ?- s(S).";
    assert_eq!(found(&mut data(), old), ["250"]);
}

#[test]
fn nothing_to_count_is_zero() {
    same(
        "?- P: emp, N = count(G | won(P, G, _)).",
        "n(P, count(G)) :- won(P, G, _). m(P, N) :- n(P, N).
         m(P, 0) :- emp(P, _, _, _, _), not n(P, _). ?- m(P, N).",
        &["1|2", "2|2", "3|0", "4|0", "5|0"],
    );
    same(
        "?- P: emp, S = sum(V, G | won(P, G, V)), S < 20.",
        "s(P, sum(V)) :- won(P, _, V). ?- emp(P, _, _, _, _), (s(P, S) or (not s(P, _), S = 0)),
         S < 20.",
        &["2|19", "3|0", "4|0", "5|0"],
    );
    // Also of reals, where the zero has to be one as well.
    let mut db = data();
    let q = "?- P: emp, S = sum(F.rate, F | friend(P, F)), P < 3.";
    assert_eq!(found(&mut db, q), ["1|2.0", "2|0.0"]);
    // Only these two have a zero.
    for agg in ["min", "max"] {
        let q = format!("?- P: emp, X = {agg}(F.id | friend(P, F)).");
        let want = if agg == "min" { "1|2" } else { "1|3" };
        assert_eq!(found(&mut db, &q), [want, "4|1"]);
    }
    let q = "?- P: emp, X = avg(F.id, F | friend(P, F)).";
    assert_eq!(found(&mut db, q), ["1|2.5", "4|1.0"]);
    assert_eq!(
        found(&mut db, "?- N = count(E | E: emp, E.pay > 1000)."),
        ["0"]
    );
}

/// 3 has no pay: nobody is known to earn more, and it is still there.
#[test]
fn someone_without_a_value_stays() {
    same(
        "?- P: emp, N = count(Q | Q: emp, Q.pay > P.pay).",
        "above(P, Q) :- emp(P, _, A, _, _), emp(Q, _, B, _, _), B > A.
         n(P, count(Q)) :- above(P, Q). m(P, N) :- n(P, N).
         m(P, 0) :- emp(P, _, _, _, _), not n(P, _). ?- m(P, N).",
        &["1|0", "2|1", "3|0", "4|1", "5|3"],
    );
}

#[test]
fn several_in_one_rule() {
    let mut db = data();
    let q = "?- P: emp, count(F | friend(P, F)) = count(F | friend(F, P)).";
    assert_eq!(found(&mut db, q), ["5"]);
    let q = "?- P: emp, N = count(F | friend(P, F)), M = count(F | friend(F, P)), N > M.";
    assert_eq!(found(&mut db, q), ["1|2|1", "4|1|0"]);
    // Whoever has more friends.
    let q = "?- P: emp, N = count(Q | Q: emp, count(F | friend(Q, F)) > count(F | friend(P, F))).";
    assert_eq!(found(&mut db, q), ["1|0", "2|2", "3|2", "4|1", "5|2"]);
}

#[test]
fn groups() {
    same(
        "?- N = count(P) per V, P: emp, V = P.pay.",
        "n(V, count(P)) :- emp(P, _, V, _, _). ?- n(V, N).",
        &["100|1", "20|1", "50|2"],
    );
    same(
        "?- won(P, G, X), N = count(G) per P, S = sum(X, G) per P, S > N * 9 + 1.",
        "n(P, count(G)) :- won(P, G, _). s(P, sum(X)) :- won(P, _, X).
         ?- n(P, N), s(P, S), S > N * 9 + 1.",
        &["1|2|20"],
    );
    // What comes after them may be looked up.
    let q = "?- friend(P, F), N = count(F) per P, X = P.name.";
    assert_eq!(found(&mut data(), q), ["1|2|ann", "4|1|dee"]);
    for (q, m) in [
        (
            "?- friend(P, F), N = count(F) per P, N < F.",
            "only that and the result",
        ),
        // This F would be another one than those that were counted.
        (
            "?- friend(P, F), N = count(F) per P, N > count(F | won(P, F, _)).",
            "`F` may have several values",
        ),
        ("?- friend(P, F), N = count(F) per V.", "`V` has no value"),
        (
            "?- friend(P, F), N = count(F) per P, M = count(P) per F.",
            "all of these have to be `per P`",
        ),
        (
            "?- P: emp, not (N = count(P) per P).",
            "`per` stands beside",
        ),
    ] {
        let e = error(&mut data(), q);
        assert!(e.contains(m), "{q}: {e}");
    }
}

#[test]
fn the_best_with_all_ties() {
    let ask = |rows: &str, q: &str| {
        let mut db = crate::db();
        db.run(".rel score(who: text, n: int?) key who").unwrap();
        db.run(rows).unwrap();
        found(&mut db, q)
    };
    let one = "score(a, 10). score(b, 10). score(c, 9).";
    let two = "score(a, 10). score(b, 9). score(c, 9). score(d, 8). score(e, null).";
    let top = "?- score(P, N) top 2 by N.";
    assert_eq!(ask(one, top), ["a|10", "b|10"]);
    assert_eq!(ask(two, top), ["a|10", "b|9", "c|9"]);
    let by_hand = "above(P, Q) :- score(P, A), score(Q, B), B > A.
        two(P) :- above(P, Q), above(P, R), Q != R. ?- score(P, N), not two(P).";
    assert_eq!(ask(one, by_hand), ["a|10", "b|10"]);
    assert_eq!(ask(two, by_hand), ["a|10", "b|9", "c|9"]);
    // A row is what is shown: here there is one 9.
    assert_eq!(ask(two, "?- score(_, N) top 3 by N."), ["10", "8", "9"]);
    // Also if a rule needs more than that.
    let rule = "best(_P) :- score(_P, N) top 3 by N. ?- best(P).";
    assert_eq!(ask(two, rule), ["a", "b", "c", "d"]);
    assert_eq!(ask(two, "?- P: score top 1 by P.n."), ["a"]);
    assert_eq!(
        ask(two, "?- score(P, N), N < 10 top 1 by N."),
        ["b|9", "c|9"]
    );
    // A condition on what is asked for comes after the ranking.
    let rule = "best(P) :- score(P, N) top 1 by N. ?- best(b).";
    assert_eq!(ask(two, rule), Vec::<String>::new());
    let limit = "?- score(P, N) top 2 by N limit 1.";
    assert!(error(&mut crate::db(), limit).contains("shows all ties"));

    let q = "?- friend(P, F) top 1 by F per P.";
    assert_eq!(found(&mut data(), q), ["1|3", "4|1"]);
    let q = "?- P: emp, B = P.boss top 1 by P.pay per B.";
    assert_eq!(found(&mut data(), q), ["2|1", "4|2"]);
}

/// A row is what is shown, also if something else gives it several values. Then its largest
/// counts, as if that had been worked out before.
#[test]
fn the_best_by_what_is_not_shown() {
    let facts = ".rel score(g: text, p: text, n: int)
        score(x, a, 10). score(x, a, 9). score(x, b, 8). score(x, c, 8). score(x, d, 1).
        score(y, d, 7). score(y, d, 6). score(y, a, 5). score(y, b, 4).
        peak(P, max(N)) :- score(_, P, N). in(G, P, max(N)) :- score(G, P, N).";
    let make = || {
        let mut db = crate::db();
        db.run(facts).unwrap();
        db
    };
    for (q, by_hand, want) in [
        (
            "score(_, P, _N) top 2 by _N",
            "peak(P, _N) top 2 by _N",
            vec!["a", "b", "c"],
        ),
        (
            "score(_, P, _N) top 1 by _N",
            "peak(P, _N) top 1 by _N",
            vec!["a"],
        ),
        (
            "score(_, P, _N) top 4 by 2 * _N + 1",
            "peak(P, _N) top 4 by _N",
            vec!["a", "b", "c", "d"],
        ),
        (
            "score(G, P, _N) top 2 by _N per G",
            "in(G, P, _N) top 2 by _N per G",
            vec!["x|a", "x|b", "x|c", "y|a", "y|d"],
        ),
        // What isn't shown can still be asked for by a rule.
        (
            "score(_G, P, _N) top 2 by _N per _G",
            "in(_G, P, _N) top 2 by _N per _G",
            vec!["a", "b", "c", "d"],
        ),
        // Shown, each value makes a row.
        (
            "score(_, P, N) top 2 by N",
            "score(_, P, N) top 2 by N",
            vec!["a|10", "a|9"],
        ),
    ] {
        for q in [q, by_hand] {
            assert_eq!(found(&mut make(), &format!("?- {q}.")), want, "{q}");
        }
    }
    // Written in this order.
    let q = "?- score(G, P, _N), Z = 1, score(G, A, _) top 1 by _N.";
    let all = make().run(q).unwrap().pop().unwrap();
    assert_eq!(all.columns, ["G", "P", "Z", "A"]);

    // The match with the largest is the one that is left.
    let rule = "best(P, _N) :- score(_, P, _N) top 2 by _N.";
    for store in ["", ".store best"] {
        let mut db = make();
        db.run(rule).unwrap();
        db.run(store).unwrap();
        for (write, want) in [
            ("", vec!["a|10", "b|8", "c|8"]),
            ("-score(x, a, 10).", vec!["a|9", "b|8", "c|8"]),
            ("-score(x, a, 9).", vec!["b|8", "c|8"]),
            ("score(y, d, 20).", vec!["b|8", "c|8", "d|20"]),
            ("-score(_, b, _).", vec!["c|8", "d|20"]),
            ("-score(_, c, _).", vec!["a|5", "d|20"]),
        ] {
            db.run(write).unwrap();
            let mut got = found(&mut db, "?- best(P, N).");
            got.sort();
            assert_eq!(got, want, "{store} {write}");
        }
    }
}

/// Our own names inside are none that a program can have.
#[test]
fn names_like_ours() {
    let mut db = crate::db();
    db.run(".rel t(p: text, v: int, x: int) t(a, 1, 5). t(a, 2, 7). t(b, 1, 9).")
        .unwrap();
    for name in ["_value", "_by", "_least", "_key", "_w", "V"] {
        let sum = format!("s(P, {name}, N) :- t(P, {name}, _), N = sum(X | t(P, {name}, X)).");
        let sum = sum.replace("sum(X |", &format!("sum(X, {name} |"));
        let mut db2 = crate::db();
        db2.run(".rel t(p: text, v: int, x: int) t(a, 1, 5). t(a, 2, 7). t(b, 1, 9).")
            .unwrap();
        db2.run(&sum).unwrap();
        let got = found(&mut db2, "?- s(P, V, N).");
        assert_eq!(got, ["a|1|5", "a|2|7", "b|1|9"], "{name}");
        let top = format!("?- t(P, {name}, X) top 1 by X + {name}.");
        let want = if name == "V" { "b|1|9" } else { "b|9" };
        assert_eq!(found(&mut db, &top), [want], "{name}");
    }
}

/// In the same recursion, their rows aren't all known yet.
#[test]
fn not_through_themselves() {
    for src in [
        "r(X) :- friend(X, _), count(Y | r(Y)) < 5.",
        "r(X, N) :- friend(X, _), N = 1. r(X, N) :- friend(X, Y), r(Y, Z), N = count(Z) per X.",
        "r(X) :- friend(X, _). r(Y) :- r(X), friend(X, Y) top 1 by Y.",
        "P.up = N :- P: emp, N = max(Q.up | friend(P, Q)).",
    ] {
        let e = error(&mut data(), src);
        assert!(e.contains("depends on itself"), "{src}: {e}");
    }
}

/// The short check sees whoever is new, and whoever loses the last one.
#[test]
fn constraints() {
    let deny = ":- E: emp, count(F | friend(E, F)) < 1.";
    let mut db = data();
    assert!(error(&mut db, deny).contains("constraint violated"));
    db.run("friend(2, 1). friend(3, 1). friend(5, 1).").unwrap();
    db.run(deny).unwrap();
    for (write, fine) in [
        ("emp(6, flo, 1, null, null).", false),
        ("emp(6, flo, 1, null, null). friend(6, 1).", true),
        ("-friend(1, 2).", true),
        ("-friend(1, 3).", false),
        ("-friend(1, 3). friend(1, 4).", true),
        ("-friend(6, 1). -emp[6].", true),
        ("-friend(5, 1).", false),
    ] {
        let done = db.run(write);
        assert_eq!(done.is_ok(), fine, "{write}: {done:?}");
    }
    // No boss has more than two.
    db.run(":- B: emp, count(E | E: emp, E.boss = B) > 2.")
        .unwrap();
    assert!(error(&mut db, "emp[4].boss := 1.").contains("constraint violated"));
    db.run("emp[2].boss := null. emp[4].boss := 1.").unwrap();
}

/// Who is the best changes with somebody else's row, too.
#[test]
fn constraints_about_the_best() {
    let mut db = data();
    db.run("best(P) :- P: emp top 1 by P.pay. :- best(P), P = 3.")
        .unwrap();
    db.run("won(P, G, X) top 2 by X per P.").unwrap_err();
    let refused = |db: &mut Db<TursoConn>, write: &str| {
        let e = error(db, write);
        assert!(e.contains("constraint violated"), "{write}: {e}");
    };
    refused(&mut db, "emp[3].pay := 100.");
    db.run("emp[3].pay := 99.").unwrap();
    // The first one leaves, or earns less.
    refused(&mut db, "emp[1].pay := 5.");
    refused(&mut db, "emp[1].pay := null.");
    refused(
        &mut db,
        "-friend(_, 1). -friend(1, _). -phone(1, _). -won(1, _, _).
        E.boss := null :- E: emp. -emp[1].",
    );
    db.run("emp[5].pay := 200. emp[1].pay := 5.").unwrap();
    refused(&mut db, "emp[5].pay := 20.");

    let mut db = data();
    db.run("n(B, N) :- N = count(E) per B, E: emp, B = E.boss. :- n(B, N), N > 2.")
        .unwrap();
    refused(&mut db, "emp[1].boss := 1.");
    db.run("emp[1].boss := 2, emp[1].pay := 1.").unwrap_err();
    db.run("emp[2].boss := null. emp[1].boss := 1.").unwrap();
    refused(&mut db, "emp(6, flo, 1, null, 2).");
}

/// The 0 of a sum fits its numbers, and leaves others alone.
#[test]
fn a_sum_of_reals() {
    let mut db = data();
    let q = "?- P: emp, Y = 0, S = sum(Q.rate, Q | friend(P, Q), Q.id > Y), P < 3.";
    assert_eq!(found(&mut db, q), ["1|0|2.0", "2|0|0.0"]);
    for (n, want) in [(0, vec!["2|0.0", "3|0.0", "5|0.0"]), (2, vec!["1|2.0"])] {
        let q = format!("?- P: emp, S = {n}, S = sum(Q.rate, Q | friend(P, Q)).");
        assert_eq!(found(&mut db, &q), want);
        let q = format!("?- P: emp, Y = {n}, S = sum(Q.rate, Q | friend(P, Q)), S = Y, P != 9.");
        assert_eq!(found(&mut db, &q).len(), want.len());
    }
    db.run("s(P, S) :- P: emp, S = sum(Q.rate, Q | friend(P, Q)). .store s")
        .unwrap();
    db.run(":- E: emp, sum(Q.rate, Q | friend(E, Q)) > 4.0.")
        .unwrap();
    assert_eq!(found(&mut db, "?- s(P, S), P < 3."), ["1|2.0", "2|0.0"]);
    db.run("friend(2, 1). -friend(1, 2).").unwrap();
    assert_eq!(found(&mut db, "?- s(P, S), P < 3."), ["1|0.0", "2|1.5"]);
    assert!(error(
        &mut db,
        "friend(2, 2). friend(2, 4). friend(2, 3). emp[3].rate := 1.0."
    )
    .contains("constraint violated"));
}

/// In a rule's head it is always one more match, so this takes each once.
#[test]
fn an_average() {
    same(
        "?- A = avg(E.pay, E | phone(E, _)).",
        "paid(E, P) :- phone(E, _), emp(E, _, P, _, _). a(avg(P)) :- paid(E, P). ?- a(A).",
        &["75.0"],
    );
    same(
        "?- won(P, G, X), A = avg(X, G) per P.",
        "a(P, avg(X)) :- won(P, _, X). ?- a(P, A).",
        &["1|10.0", "2|9.5"],
    );
}

/// A column that only a count or a `top` uses can't go.
#[test]
fn changed_relations() {
    let less = ".change emp(id: int, name: text, rate: real?, boss: emp?) key id drop pay";
    let other =
        ".change emp(id: int, name: text, wage was pay: int?, rate: real?, boss: emp?) key id";
    for rule in [
        "n(N) :- N = count(E | E: emp, E.pay > 50).",
        "n(S) :- S = sum(E.pay, E | E: emp).",
        "n(E) :- E: emp top 1 by E.pay.",
        "n(N) :- E: emp, N = max(E.pay) per B, B = E.boss.",
        ":- count(E | E: emp, E.pay > 1000) > 3.",
        "emp(1, _, _, _, _).",
    ] {
        for change in [less, other] {
            let mut db = data();
            if rule.starts_with("emp") {
                db.run(change).unwrap();
                continue;
            }
            db.run(rule).unwrap();
            let e = error(&mut db, change);
            assert!(e.contains("pay"), "{rule} {change}: {e}");
        }
    }
}

#[test]
fn in_the_past() {
    let mut db = data();
    let before = db.log().unwrap().last().unwrap().0;
    db.run("friend(2, 1). emp[5].pay := 1000. -friend(1, 2).")
        .unwrap();
    for (q, then, now) in [
        (
            "P: emp, N = count(F | friend(P, F)), N > 0",
            vec!["1|2", "4|1"],
            vec!["1|1", "2|1", "4|1"],
        ),
        ("P: emp top 1 by P.pay", vec!["1"], vec!["5"]),
        (
            "friend(P, F), N = count(F) per P, N > 1",
            vec!["1|2"],
            vec![],
        ),
    ] {
        assert_eq!(
            found(&mut db, &format!("?- {q} as of {before}.")),
            then,
            "{q}"
        );
        assert_eq!(found(&mut db, &format!("?- {q}.")), now, "{q}");
    }
}

#[test]
fn stored_results_follow() {
    let rules = "n(P, N) :- P: emp, N = count(F | friend(P, F)).
        s(P, S) :- P: emp, S = sum(X, G | won(P, G, X)).
        best(P) :- P: emp top 1 by P.pay.
        by(V, N) :- P: emp, V = P.pay, N = count(P) per V.";
    let store = ".store n .store s .store best .store by";
    let (mut kept, mut fresh) = (data(), data());
    kept.run(rules).unwrap();
    kept.run(store).unwrap();
    fresh.run(rules).unwrap();
    for write in [
        "friend(5, 1).",
        "-friend(1, 2). -friend(4, 1).",
        "won(3, 9, 5). emp[5].pay := 1000.",
        "emp(6, flo, 1000, null, null). -won(1, 1, 10).",
        "emp[5].pay := null. emp[6].pay := 50.",
    ] {
        kept.run(write).unwrap();
        fresh.run(write).unwrap();
        for q in ["?- n(P, N).", "?- s(P, N).", "?- best(P).", "?- by(P, N)."] {
            assert_eq!(found(&mut kept, q), found(&mut fresh, q), "{write} {q}");
        }
    }
    assert_eq!(found(&mut kept, "?- best(P)."), ["1"]);
}

/// Who beats the most others in every one of the six numbers.
const POKEDEX: &str = "
    .rel pokemon(id: int, name: text, hp: int, atk: int, def: int, spa: int, spd: int, speed: int)
        key id
    pokemon(1, a, 9, 9, 9, 9, 9, 9). pokemon(2, b, 8, 8, 8, 8, 8, 10).
    pokemon(3, c, 1, 1, 1, 1, 1, 1). pokemon(4, d, 2, 2, 2, 2, 2, 2).
    dominates(P, Q) :- P: pokemon, Q: pokemon, P.hp > Q.hp, P.atk > Q.atk, P.def > Q.def,
        P.spa > Q.spa, P.spd > Q.spd, P.speed > Q.speed.
";

#[test]
fn the_most_dominating_pokemon() {
    let mut db = crate::db();
    db.run(POKEDEX).unwrap();
    db.run("P.wins = N :- P: pokemon, N = count(Q | dominates(P, Q)).")
        .unwrap();
    let q = "?- P: pokemon, X = P.name, N = P.wins top 1 by N.";
    let names = found(&mut db, q);
    assert_eq!(names, ["1|a|2", "2|b|2"]);
    assert_eq!(found(&mut db, "?- pokemon[4].wins = N."), ["1"]);
    let hand = "n(P, count(Q)) :- dominates(P, Q). m(max(N)) :- n(_, N). ?- n(P, N), m(N).";
    assert_eq!(found(&mut db, hand), ["1|2", "2|2"]);
}

/// One Pokémon's number doesn't need everyone's.
#[test]
fn one_count_is_worked_out_for_one() {
    let mut db = crate::db();
    db.run(POKEDEX).unwrap();
    db.run("P.wins = N :- P: pokemon, N = count(Q | dominates(P, Q)).")
        .unwrap();
    let sql = db.explain("?- pokemon[4].wins = N.").unwrap();
    let pairs = sql.lines().find(|l| l.contains("_dl_dominates")).unwrap();
    assert!(pairs.contains("t0.\"id\" = $"), "{sql}");
}

#[test]
fn mistakes() {
    for (src, m) in [
        (
            "?- N = sum(V | emp(_, _, V, _, _)).",
            "take equal values only once",
        ),
        ("?- N = count(P).", "say where that comes from"),
        (
            "?- N = count(P | P: emp) per P.",
            "either `|` with conditions",
        ),
        (
            "?- P: emp, not friend(2, Q), N = count(Q | friend(P, Q)).",
            "`Q`",
        ),
        ("?- P: emp top 0 by P.pay.", "from 1 on"),
        (":- P: emp top 1 by P.pay.", "give it a rule"),
        (
            "?- won(P, count(Q | Q: emp), _).",
            "in a condition of its own",
        ),
        (
            "f(E, count(F)) :- friend(E, F), 1 < count(G | friend(E, G)).",
            "in a rule with a sum or count",
        ),
        (
            ".rel m(a: int) { count(X | X: emp) > a }",
            "about one row by itself",
        ),
    ] {
        let e = error(&mut data(), src);
        assert!(e.contains(m), "{src}: {e}");
        assert!(
            !e.contains(['#', '|']) || e.contains("… |") || e.contains("`|`") || e.contains("| E"),
            "{src}: {e}"
        );
    }
}

#[test]
fn values_in_changes() {
    let mut db = data();
    db.run("emp[2].pay := count(F | friend(1, F)).").unwrap();
    assert_eq!(found(&mut db, "?- X = emp[2].pay."), ["2"]);
    db.run("E.pay := sum(X, G | won(E, G, X)) :- E: emp.")
        .unwrap();
    let q = "?- E: emp, X = E.pay.";
    assert_eq!(found(&mut db, q), ["1|20", "2|19", "3|0", "4|0", "5|0"]);
    let all: Vec<Value> = db.run("?- N = count(E | E: emp).").unwrap()[0].rows[0].clone();
    assert_eq!(all, [Value::Int(5)]);
}
