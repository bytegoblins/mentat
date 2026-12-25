// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! `not (…)`, `(… or …)` and `1 <= X <= 5`. The answers to random ones are in
//! `crates/datalog-ephyra/tests/it/conditions.rs`. Here is what those don't reach: rules that
//! read themselves, files, history, stored results, and what an error says.

use std::path::Path;

use mentat_datalog::{Db, Value};
use mentat_turso_conn::TursoConn;

use crate::{db, show};

type Database = Db<TursoConn>;

fn with(setup: &str) -> Database {
    let mut db = db();
    db.run(setup).unwrap();
    db
}

fn ask(db: &mut Database, query: &str) -> Vec<String> {
    show(&db.run(query).unwrap()[0].rows)
}

fn error(setup: &str, program: &str) -> String {
    let e = with(setup).run(program).unwrap_err();
    assert!(!e.message.contains('#'), "{e}");
    e.to_string()
}

const INPUT: &str = ".rel input(a: int) .rel blocked(v: int)
    input(0). input(1). input(2). blocked(1).";

#[test]
fn a_division_by_zero_stays_in_its_condition() {
    let mut db = with(INPUT);
    for (query, want) in [
        ("?- input(A), _V = 1 / A, not blocked(_V).", vec!["2"]),
        ("?- input(A), not (V = 1 / A, blocked(V)).", vec!["0", "2"]),
        ("?- input(A), (A = 0 or 1 / A > 0).", vec!["0", "1"]),
        ("?- input(A), (1 / A > 0 or A = 0).", vec!["0", "1"]),
        ("?- input(A), A = 0, (A = 0 or 1 / A > 0).", vec!["0"]),
        ("?- input(A), not (1 / A > 0).", vec!["0", "2"]),
    ] {
        assert_eq!(ask(&mut db, query), want, "{query}");
    }
    for a in [0, 1] {
        let query = "?- input(A), A = $a, (1 / $a > 5 or A < 9), not (1 / $a > 0).";
        let found = db.run_with(query, &[("a", Value::Int(a))]).unwrap();
        assert_eq!(found[0].rows.len(), usize::from(a == 0), "{a}");
    }
    // What isn't true for zero can be what a constraint forbids.
    let deny = ":- input(A), not (V = 1 / A, blocked(V)), A < 2.";
    let e = db.run(deny).unwrap_err().to_string();
    assert!(e.contains("(A = 0)\n  input(a: 0)"), "{e}");
    let e = error(INPUT, "?- input(A), (A = 1 or 1 / 0 > 0).");
    assert!(e.contains("this divides by zero"), "{e}");
}

/// A zero that a name stands for is like one from a row, wherever it's said. To add what is true
/// anyway, or to turn conditions around, changes nothing.
#[test]
fn a_known_zero_is_no_error() {
    let setup = ".rel s(i: int) .rel f(x: real) s(1). f(2.5).";
    let mut db = with(setup);
    for (query, want) in [
        ("?- A = 0, not (1 / A > 0).", 1),
        ("?- A = 0, not (s(1), 1 / A > 0).", 1),
        ("?- not (s(1), 1 / A > 0), A = 0.", 1),
        ("?- A = 0, ((s(1), 1 / A > 0) or A = 0).", 1),
        ("?- A = 0, ((s(1), 1 / A > 0) or A = 2).", 0),
        ("?- A = 0, 1 / A > 0.", 0),
        ("?- 1 / A > 0, A = 0.", 0),
        ("?- s(X), A = 0, B = 1 / A.", 0),
        ("?- s(X), A = 0, _B = 1 / A.", 0),
        ("?- s(X), A = X - 1, 1 / A > 0.", 0),
        ("?- f(X), A = 0.0, X / A > 1.0.", 0),
        ("?- s(X), A = 2, B = 4 / A.", 1),
    ] {
        assert_eq!(db.run(query).unwrap()[0].rows.len(), want, "{query}");
    }
    for query in [
        "?- s(X), 1 / $a > 0.",
        "?- s(X), A = $a, 1 / A > 0.",
        "?- s(X), A = $a, ((X = 2, A > 5) or (s(1), 1 / A > 0)).",
    ] {
        for a in [0, 1] {
            let found = db.run_with(query, &[("a", Value::Int(a))]).unwrap();
            assert_eq!(found[0].rows.len(), a as usize, "{query} {a}");
        }
    }
    for bad in [
        "?- 1 / 0 > 0.",
        "?- (s(1) or 1 / 0 > 0).",
        "?- s(X), not (s(X), 1 / 0 > 0).",
        "?- s(X), _B = X / 0.",
        "r(X, 1 / 0) :- s(X).",
        "?- f(X), X / 0.0 > 1.0.",
    ] {
        let e = error(setup, bad);
        assert!(e.contains("this divides by zero"), "{bad}: {e}");
    }
}

/// The same for a constraint that is stored.
#[test]
fn a_stored_constraint_may_divide_by_a_known_zero() {
    let path = std::env::temp_dir().join(format!("dl-zero-{}.db", std::process::id()));
    let remove = || {
        for end in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{end}", path.display()));
        }
    };
    remove();
    open(&path)
        .run(
            ".rel s(i: int) .rel t(i: int) s(1).
             :- A = 0, (A = 2 or (s(1), 1 / A > 0)).
             :- t(X), A = 0, not (s(X), 1 / A > 0), X > 5.
             :- t(X), X = 0, 1 / X > 0.",
        )
        .unwrap();
    for _ in 0..2 {
        let mut db = open(&path);
        db.set_twice(true);
        db.run("t(0). t(1). -t(0).").unwrap();
        let e = db.run("t(6).").unwrap_err();
        assert!(e.violated.is_some(), "{e}");
        assert_eq!(db.run("?- t(X).").unwrap()[0].rows.len(), 1);
    }
    remove();
}

/// Each way to match counts, however many sides of an `or` hold.
#[test]
fn a_comparison_in_brackets_keeps_the_count() {
    let phones = ".rel phone(e: int, n: int) phone(1, 111). phone(1, 222). phone(2, 333).";
    for more in ["", ", (E = 1 or E >= 1)", ", not (E < 1), 0 < E <= 2"] {
        let mut db = with(phones);
        let program = format!(
            "pairs(count()) :- phone(E, _), phone(E, _){more}.
             singles(count()) :- phone(E, _){more}.
             same(count()) :- phone(E, N), phone(E, N){more}.
             ?- pairs(A), singles(B), same(C)."
        );
        assert_eq!(ask(&mut db, &program), ["5|3|3"], "{more}");
    }
    for bad in [
        "n(count()) :- phone(E, _), (phone(E, 111) or phone(E, 222)).",
        "n(count()) :- phone(E, _), not (phone(E, N), N > 5).",
        "n(E, sum(X)) :- phone(E, _), (X = 1 or X = 2).",
    ] {
        let e = error(phones, bad);
        assert!(e.contains("in a rule with a sum or count, `"), "{bad}: {e}");
    }
}

/// A rule that reads itself may have a bracket that doesn't.
#[test]
fn recursion_goes_around_a_not() {
    let steps = ".rel seed(i: int) .rel edge(i: int, j: int) .rel stop(i: int)
        seed(1). edge(1, 2). edge(2, 3). edge(3, 4). edge(2, 5). stop(3).
        reach(X) :- seed(X).";
    for not in [
        "not stop(Y)",
        "not (stop(Y))",
        "not (stop(Y), Y >= 0)",
        // Only `edge` has to say what X and Y are.
        "not (stop(Z), Z = X + 1)",
        "not (stop(Z), Z = Y)",
        "not (not (Y < 3), Y < 5)",
    ] {
        let mut db = with(steps);
        let rule = format!("reach(Y) :- reach(X), edge(X, Y), {not}. ?- reach(Y).");
        let want: &[&str] = match not {
            "not (stop(Z), Z = X + 1)" => &["1", "2"],
            _ => &["1", "2", "5"],
        };
        assert_eq!(ask(&mut db, &rule), want, "{not}");
    }
    // A side of an `or` may be the way on.
    let mut db = with(steps);
    let or = "all(Y) :- (seed(Y) or (all(X), (edge(X, Y) or edge(Y, X)))). ?- all(Y).";
    assert_eq!(ask(&mut db, or), ["1", "2", "3", "4", "5"]);
    for circle in [
        "reach(Y) :- edge(_, Y), not (reach(Z), stop(Z)).",
        "reach(Y) :- edge(_, Y), not (edge(Y, Z), not (reach(Z))).",
        "deny(Y) :- reach(Y). reach(Y) :- edge(_, Y), (stop(Y) or not (deny(Z), Z > Y)).",
    ] {
        let e = error(steps, circle);
        let says = "`reach` depends on this `not (…)`, which depends on `reach`";
        let or = "this `or` depends on this `not (…)`";
        assert!(e.contains(says) || e.contains(or), "{circle}: {e}");
    }
    let best = ".rel far(x: int, n: int) key x merge min(n)";
    let e = error(
        steps,
        &format!("{best} far(1, 0) :- seed(1). far(Y, N) :- (far(X, M), N = M + 1), (edge(X, Y) or (far(X, _), edge(Y, X)))."),
    );
    assert!(e.contains("write a rule for each side"), "{e}");
}

fn open(path: &Path) -> Database {
    let mut db = Db::open(TursoConn::open(path.to_str().unwrap()).unwrap()).unwrap();
    db.set_twice(true);
    db
}

/// The last way to 4 goes only with the second deletion, and the check has to wait for all of
/// `path`, which steps of one length each would not find.
#[test]
fn a_constraint_sees_the_whole_recursion_after_reopening() {
    let path = std::env::temp_dir().join(format!("dl-late-{}.db", std::process::id()));
    let remove = || {
        for end in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{end}", path.display()));
        }
    };
    remove();
    open(&path)
        .run(
            ".rel edge(i: int, j: int)
             edge(1, 2). edge(2, 3). edge(3, 4). edge(1, 5). edge(5, 4).
             path(X, Y) :- edge(X, Y).
             path(X, Z) :- path(X, Y), path(Y, Z).
             :- not (path(1, Y), Y = 4).",
        )
        .unwrap();
    assert_eq!(open(&path).run("-edge(5, 4).").unwrap().len(), 0);
    let mut db = open(&path);
    let e = db.run("-edge(2, 3).").unwrap_err();
    let violated = e.violated.as_ref().unwrap();
    assert_eq!(violated.constraint, ":- not (path(1, Y), Y = 4).");
    drop(db);
    let mut db = open(&path);
    assert_eq!(
        db.run("?- edge(2, 3), path(1, 4).").unwrap()[0].rows.len(),
        1
    );
    // The same constraint, whatever its names are, and after that nothing holds it.
    db.run("- :- not (path(1, Other), Other = 4). -edge(2, 3).")
        .unwrap();
    drop(db);
    open(&path).run("-edge(1, 2).").unwrap();
    remove();
}

/// If an `or` can give a name its value without the recursion, a `not` gets it from there, as if
/// the `or` were a relation with a name.
#[test]
fn an_or_can_stand_between_a_recursion_and_a_not() {
    let setup = ".rel s(i: int) .rel t(i: int) .rel u(i: int) s(1). t(1). u(2).
        p(X) :- t(X). p(X) :- u(X). r(X) :- s(X).";
    let parts = |or, not| ["r(X)", "Y = X + 1", or, not];
    let mut same = Vec::new();
    for or in ["p(X)", "(t(X) or u(X))", "(u(X) or (t(X), X > 0))"] {
        for not in ["not (s(Z), Z = X + 1)", "not (s(Z), s(_), Z > X)"] {
            same.push(parts(or, not));
        }
    }
    same.push([
        "r(W), W = X",
        "Y = W + 1",
        "(t(X) or u(X))",
        "not (s(Z), Z = W + 1)",
    ]);
    // The first `or` needs X as well, but the second one has it.
    same.push([
        "r(X), ((X > 0, t(V)) or (X > 5, u(V)))",
        "Y = X + 1",
        "(t(X) or u(X))",
        "not (s(Z), Z = X + V)",
    ]);
    for p in same {
        for order in [[0, 1, 2, 3], [2, 0, 1, 3], [3, 2, 1, 0], [1, 3, 0, 2]] {
            let body = order.map(|i| p[i]).join(", ");
            let mut db = with(setup);
            let found = ask(&mut db, &format!("r(Y) :- {body}. ?- r(Y)."));
            assert_eq!(found, ["1", "2", "3"], "{body}");
        }
    }
    let not = "not (s(Z), Z = X + 1)";
    for (or, not) in [
        ("(t(X) or r(X))", not),
        ("(t(X) or v(X))", not),
        ("(t(X) or X > 1)", not),
        ("(t(X) or u(X))", "not (r(Z), Z = X + 1)"),
        ("t(_)", not),
    ] {
        let body = parts(or, not).join(", ");
        let e = error(setup, &format!("v(X) :- r(X). r(Y) :- {body}."));
        assert!(
            e.contains("neither could be worked out first"),
            "{body}: {e}"
        );
    }
}

/// An error about a chain is where the wrong end is.
#[test]
fn a_chain_has_a_place_for_each_part() {
    for (query, at) in [
        (
            "?- e(P), 1 <= P <= \"x\".",
            "line 1, column 35: can't compare int with text",
        ),
        (
            "?- e(P), \"x\" <= P <= 5.",
            "line 1, column 25: can't compare text with int",
        ),
        (
            "?- e(P), 1 <= P <= Q.",
            "line 1, column 35: `Q` has no value",
        ),
        (
            "?- e(P), 1 <= P <= 5 / 0.",
            "line 1, column 35: this divides by zero",
        ),
        (
            "?- e(P), not (1 <= P < 3 <= \"x\").",
            "line 1, column 44: can't compare int with text",
        ),
    ] {
        let e = error("", &format!(".rel e(p: int) {query}"));
        assert!(e.starts_with(at), "{query}: {e}");
    }
}

/// Each step of a recursion joins its new rows with all rows, and not only with the new ones.
/// With a length, this isn't one of the recursions that are worked out in another way.
#[test]
fn a_bracket_sees_every_step() {
    let mut db = with(
        ".rel edge(i: int, j: int)
         edge(1, 2). edge(2, 3). edge(3, 4). edge(4, 5). edge(5, 6). edge(6, 7).
         way(X, Y, 1) :- edge(X, Y).
         way(X, Z, N) :- way(X, Y, A), way(Y, Z, B), N = A + B.
         :- not (way(X, Y, N), N = 6, X + 6 = Y).",
    );
    let q = "?- way(X, Y, N), not (edge(X, Y) or N = 2).";
    assert_eq!(db.run(q).unwrap()[0].rows.len(), 4 + 3 + 2 + 1);
    let e = db.run("-edge(4, 5).").unwrap_err();
    let violated = e.violated.as_ref().unwrap();
    assert_eq!(
        violated.constraint,
        ":- not (way(X, Y, N), N = 6, X + 6 = Y)."
    );
}

/// What a check looks at depends on what changed, also through a bracket.
#[test]
fn checks_stay_short() {
    let mut db = with(
        ".rel project(p: int) .rel assigned(p: int, w: int) .rel certified(w: int)
         .rel other(x: int)
         project(1). assigned(1, 10). assigned(1, 11). certified(10). certified(11).
         :- project(P), not (assigned(P, W), certified(W)).
         :- assigned(P, W), (P > 90 or W > 90).",
    );
    db.set_twice(true);
    let counts = |db: &mut Database, program: &str, fine: bool| {
        let before = db.check_counts();
        assert_eq!(db.run(program).is_ok(), fine, "{program}");
        let after = db.check_counts();
        [0, 1, 2].map(|i| after[i] - before[i])
    };
    assert_eq!(counts(&mut db, "other(1).", true), [2, 0, 0]);
    // The second one of the two still is there, and then the last one goes.
    assert_eq!(counts(&mut db, "-certified(10).", true)[2], 0);
    assert_eq!(counts(&mut db, "-assigned(1, 11).", false)[2], 0);
    assert_eq!(counts(&mut db, "project(2).", false)[2], 0);
    assert_eq!(counts(&mut db, "project(2). assigned(2, 11).", true)[2], 0);
    assert_eq!(counts(&mut db, "assigned(2, 99).", false)[2], 0);
}

#[test]
fn a_change_reads_both_sides_first() {
    let staff = ".rel emp(id: int, pay: int) key id .rel a(x: int) .rel b(x: int)
        emp(1, 50). emp(2, 50). emp(3, 50). a(1). b(1). b(2).";
    let raise = "emp[X].pay := Q :- emp(X, P), (a(X) or b(X)), Q = P + 10.";
    let mut db = with(staff);
    db.run(raise).unwrap();
    let all = "?- emp(X, P).";
    assert_eq!(ask(&mut db, all), ["1|60", "2|60", "3|50"]);
    assert_eq!(
        ask(&mut db, "?- emp(X, P) as of 1."),
        ["1|50", "2|50", "3|50"]
    );
    db.run("emp[X].pay := Q :- ((a(X), Q = 70) or (b(X), Q = 70)).")
        .unwrap();
    assert_eq!(ask(&mut db, all), ["1|70", "2|70", "3|50"]);
    // Employee 2 alone would be fine, but it's all or nothing, in any order.
    for or in [
        "((a(X), Q = 1) or (b(X), Q = 2))",
        "((b(X), Q = 2) or (a(X), Q = 1))",
    ] {
        let e = db.run(&format!("emp[X].pay := Q :- {or}."));
        assert!(e.unwrap_err().message.contains("two different values"));
        assert_eq!(ask(&mut db, all), ["1|70", "2|70", "3|50"]);
    }
    // P comes from the row to delete.
    db.run("-emp(id: X, pay: P) :- not (P > 60, (a(X) or b(X))).")
        .unwrap();
    assert_eq!(ask(&mut db, all), ["1|70", "2|70"]);
    let past = "?- emp(X, P), (P = 50 or not (a(X) or b(X))) as of 1.";
    assert_eq!(ask(&mut db, past), ["1|50", "2|50", "3|50"]);
}

#[test]
fn brackets_work_with_everything_else() {
    let setup = ".rel doc(id: int, text: text, on: date) key id search text
        .rel hidden(id: doc) .rel edge(a: int, b: int)
        doc(1, \"red wine\", \"2026-01-01\"). doc(2, \"red paint\", \"2026-02-01\").
        doc(3, \"white wine\", \"2026-03-01\"). hidden(3). edge(1, 2). edge(2, 3).";
    let mut db = with(setup);
    for (query, want) in [
        // The text comes from the outside, or not.
        (
            "?- doc(I, T, _), not (match(T, \"red\")).",
            vec!["3|white wine"],
        ),
        (
            "?- doc(id: I), not (doc(id: I, text: T), match(T, \"red\"), not hidden(I)).",
            vec!["3"],
        ),
        (
            "?- doc(id: I, text: _T), (match(_T, \"paint\") or hidden(I)).",
            vec!["2", "3"],
        ),
        (
            "?- doc(id: I, on: D), (D = \"2026-01-01\" or (D > \"2026-02-15\", hidden(I))).",
            vec!["1|2026-01-01", "3|2026-03-01"],
        ),
        (
            "?- doc(id: I, on: D), \"2026-01-15\" <= D < \"2026-03-01\".",
            vec!["2|2026-02-01"],
        ),
        ("?- doc(id: I), not (edge+(1, I) or I = 1).", vec![]),
        ("?- doc(id: I), (edge*(2, I) or hidden(I)).", vec!["2", "3"]),
        (
            "?- doc(id: I, text: _T), (starts_with(_T, white) or not contains(_T, wine)).",
            vec!["2", "3"],
        ),
        (
            "?- (X = 1 or X = 2), (Y = X + 1 or Y = X).",
            vec!["1|1", "1|2", "2|2", "2|3"],
        ),
        (
            "?- (hidden(I) or doc(id: I)) order by I desc limit 1.",
            vec!["3"],
        ),
    ] {
        assert_eq!(ask(&mut db, query), want, "{query}");
    }
    db.run(
        "seen(I) :- doc(id: I), not (hidden(I) or edge(I, 2)). .store seen
         :- seen(9).",
    )
    .unwrap();
    assert_eq!(ask(&mut db, "?- seen(I)."), ["2"]);
    db.run("-hidden(3). -edge(1, 2).").unwrap();
    assert_eq!(ask(&mut db, "?- seen(I)."), ["1", "2", "3"]);
    // A new name for a column that a bracket uses.
    let e = db.run(".change doc(id: int, body was text: text, on: date) key id search body");
    assert!(e.is_ok(), "{e:?}");
    let e = db.run(".change edge(x was a: int, b: int)");
    assert!(e.is_ok(), "{e:?}");
    let mut named =
        with(".rel p(a: int?, k: int) key k r(K) :- p(k: K), not (p(k: K, a: A), A > 1).");
    let e = named
        .run(".change p(b was a: int?, k: int) key k")
        .unwrap_err();
    assert!(e.message.contains('a'), "{e}");
    // A parameter in a bracket, of a type that only the bracket knows.
    let mut ready = db
        .prepare("?- doc(id: I), (doc(id: I, on: $day) or I > $n).")
        .unwrap();
    for (day, n, want) in [("2026-02-01", 5, vec!["2"]), ("2026-02-02", 2, vec!["3"])] {
        let given = [("day", day.into()), ("n", Value::Int(n))];
        let found = db.run_prepared(&mut ready, &given).unwrap();
        assert_eq!(show(&found[0].rows), want);
    }
    let plan = db
        .explain("?- doc(id: I), not (hidden(I), I > 2).")
        .unwrap();
    assert!(plan.contains("NOT EXISTS"), "{plan}");
}

/// `(A or B), (C or D), …` isn't multiplied out.
#[test]
fn many_ors_stay_few_rules() {
    let mut sizes = Vec::new();
    for k in [4, 8, 16] {
        let mut setup = ".rel input(e: int) input(1). input(2).\n".to_string();
        let mut ors = Vec::new();
        for i in 0..k {
            setup += &format!(".rel l{i}(e: int) .rel r{i}(e: int) l{i}(1). r{i}(1).\n");
            if i + 1 < k {
                setup += &format!("l{i}(2).\n");
            }
            ors.push(format!("(l{i}(E) or r{i}(E))"));
        }
        let query = format!("?- input(E), {}.", ors.join(", "));
        let mut db = with(&setup);
        assert_eq!(ask(&mut db, &query), ["1"]);
        sizes.push(db.explain(&query).unwrap().len());
        // As a constraint, it finds the one side that is missing.
        db.run(&format!(
            "-input(2). :- input(E), not ({}).",
            ors.join(", ")
        ))
        .unwrap();
        db.set_twice(true);
        db.run("-l2(1).").unwrap();
        db.run("-r2(1).").unwrap_err();
    }
    let [a, b, c] = sizes[..] else { panic!() };
    // Twice as many, twice as long.
    assert!(b < a * 5 / 2 && c < b * 5 / 2, "{sizes:?}");
}

#[test]
fn errors_say_what_was_written() {
    let setup = ".rel emp(id: int, pay: int?) key id .rel mgr(x: emp, b: emp) .rel tag(x: int)
        .rel name(x: int, n: text) tag(1).";
    for (program, says) in [
        (
            "?- emp(X, P), P < 50 or P > 70.",
            "put brackets around what `or` joins",
        ),
        (
            "?- emp(X, P), (P < 5, X = 1 or P > 7).",
            "a comma and an `or` side by side",
        ),
        ("?- emp(X, P), 50 <= P > 70.", "a chain goes one way"),
        ("?- emp(X, P), 1 = P = 2.", "a chain goes one way"),
        ("?- emp(X, _), (mgr(X, B) or tag(X)).", "call it `_B`"),
        ("?- emp(X, _), (mgr(X, _B) or tag(X)), tag(_B).", ""),
        (
            "r(B) :- emp(X, _), (mgr(X, B) or tag(X)).",
            "`B` has no value on one side",
        ),
        ("?- emp(X, _), not (P > 3).", "`P` has no value"),
        (
            "?- emp(X, _), not (mgr(X, B)), not (tag(B)).",
            "give it another name in here",
        ),
        ("?- tag(X), _U = _W + 1.", "`_W` has no value"),
        ("?- tag(X), _U = _W.", "`_W` has no value"),
        (
            "?- (X = 1 or X = ann).",
            "`X` is text on one side of this `or`, but int",
        ),
        (
            "?- tag(X), (X = ann or X = 1).",
            "can't compare int with text",
        ),
        (
            "r(X) :- tag(X), not (mgr(X, Y), Y > $a).",
            "a stored rule can't use a parameter",
        ),
        (
            "?- (tag(X) or (tag(Y), X > 0)), (tag(X) or name(X, _)), tag(Y).",
            "",
        ),
        (
            "?- (name(Y, _) or (tag(Y), X > 0)), (mgr(X, Y) or (tag(X), Y > 0)).",
            "the `or` that gives one needs a value from this one",
        ),
        ("?- tag(X), not ().", "expected a value"),
        ("?- tag(X), (tag(X) or).", "expected a value"),
        ("?- tag(X), (tag(X).", "`,`, `or` or `)`"),
        ("?- tag(X); tag(1).", "write `or`"),
        (
            "r(X) :- (r(X) or (tag(X), r(X))).",
            "every rule for `r` needs `r`",
        ),
    ] {
        match says {
            "" => drop(with(setup).run(program).unwrap()),
            says => {
                let e = error(setup, program);
                assert!(e.contains(says), "{program}: {e}");
            }
        }
    }
    let mut db = with(setup);
    for query in ["?- tag(X), _U = $a.", "?- tag(X), not ($a = Y, Y > 5)."] {
        assert_eq!(
            db.run_with(query, &[("a", Value::Int(1))]).unwrap()[0]
                .rows
                .len(),
            1
        );
        assert!(db.run_with(query, &[("b", Value::Int(1))]).is_err());
    }
    let deep = |n| format!("?- {}tag(1){}.", "not (".repeat(n), ")".repeat(n));
    assert_eq!(with(setup).run(&deep(20)).unwrap()[0].rows.len(), 1);
    assert!(error(setup, &deep(21)).contains("too many brackets"));
    // `or` can still be a name.
    let mut db = with(".rel or(or: int) or(1). or(2).");
    assert_eq!(
        ask(&mut db, "?- or(X), (or(X) or (or(X), X > 5)), X != 2."),
        ["1"]
    );
    assert_eq!(ask(&mut db, "?- (X = or or X = not_)."), ["not_", "or"]);
}

/// The short check of a constraint writes out the rules it reads. Two of them once got the same
/// names for their variables, so a write that broke the constraint was accepted.
#[test]
fn written_out_rules_keep_their_own_names() {
    for constraint in [
        ":- s(_), not (not (e(X, Y))).",
        ":- s(_), not (not (r(X, Y))).",
        ":- s(A), not (not (e(X, Y), A < 9)).",
        "h(Z) :- z(Z), e(X, _). ok(Z) :- z(Z), not h(Z). :- s(_), z(Z), not ok(Z).",
        "h(Z) :- z(Z), t(Z). t(Z) :- z(Z), e(X, _). ok(Z) :- z(Z), not h(Z).
         :- s(_), z(Z), not ok(Z).",
    ] {
        let mut db = with(
            ".rel p(x: int) .rel q(x: int) .rel z(x: int) .rel e(x: int, y: int) p(1). z(2).
             r(X, Y) :- e(X, Y). r(X, Z) :- r(X, Y), e(Y, Z).
             s(X) :- p(X), not q(X).",
        );
        db.run(constraint).unwrap();
        let done = db.run("e(3, 0).");
        assert!(done.is_err(), "{constraint}");
        // Not what it's about: `s` has no rows then.
        db.run("q(1). e(3, 0).").unwrap();
        assert!(db.run("-q(1).").is_err(), "{constraint}");
    }
}
