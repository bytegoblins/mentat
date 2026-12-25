// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Each trap that `dl` warns about, next to something like it that is right.

use mentat_datalog::Db;
use mentat_turso_conn::TursoConn;

const START: &str = ".rel emp(id: int, name: text, pay: int?, boss: emp?) key id
.rel friend(a: emp, b: emp)
.rel phone(who: emp, number: text)
.rel blocked(id: emp) key id
.rel limits(id: int, most: int) key id
.rel size(s: text) .rel colour(c: text)
.rel edge(a: int, b: int, w: int)
.rel dist(a: int, b: int, n: int) key a, b merge min(n)
.rel step(n: int) .rel start(n: int) .rel seen(on: date, share: real, ok: bool)
friends(E, count(B)) :- friend(E, B).
calls(E, count()) :- phone(E, _).";

fn db() -> Db<TursoConn> {
    let mut db = Db::open(TursoConn::open(":memory:").unwrap()).unwrap();
    db.run(START).unwrap();
    assert_eq!(db.warnings(), []);
    db
}

fn said(src: &str) -> Vec<String> {
    let mut db = db();
    // Some of these never end.
    db.set_deadline(Some(
        std::time::Instant::now() + std::time::Duration::from_secs(20),
    ));
    db.run(src).unwrap_or_else(|e| panic!("{src}: {e}"));
    let all = db.warnings().into_iter().map(|w| {
        let p = w.pos.unwrap();
        assert!(src.contains(w.source.trim()), "{src}: {}", w.source);
        format!("{}:{} {}", p.line, p.col, w.message)
    });
    all.collect()
}

/// One warning, there and with these words.
fn warns(src: &str, at: &str, words: &str) {
    let all = said(src);
    let one = all.len() == 1 && all[0].starts_with(&format!("{at} ")) && all[0].contains(words);
    assert!(one, "{src}\n{all:#?}");
}

fn quiet(src: &str) {
    assert_eq!(said(src), [""; 0], "{src}");
}

#[test]
fn never_true() {
    let refuses = "never refuses anything";
    warns(":- emp(pay: P), P < 50, P > 100.", "1:25", refuses);
    quiet(":- emp(pay: P), (P < 50 or P > 100).");
    quiet(":- emp(pay: P), not (50 <= P <= 100).");
    quiet(":- emp(pay: P), P > 50, P < 100.");
    // Nothing between 5 and 6, but there is between 5.0 and 6.0.
    warns(":- emp(pay: P), P > 5, P < 6.", "1:24", refuses);
    quiet(":- seen(share: P), P > 5, P < 6.");
    warns(":- seen(share: P), P > 5, P <= 5.0.", "1:27", refuses);
    warns(
        "?- emp(name: N), N = ann, N = bob.",
        "1:27",
        "never a match",
    );
    warns(
        "rich(E) :- emp(id: E, pay: P), P = 1, P != 1.",
        "1:39",
        "never a match",
    );
    warns("?- emp(name: N), N < \"\".", "1:18", "never a match");
    warns(
        "?- seen(on: D), D > \"2026-01-31\", D < \"2026-02-01\".",
        "1:35",
        "never",
    );
    quiet("?- seen(on: D), D > \"2026-01-30\", D < \"2026-02-01\".");
    warns("?- seen(ok: B), B != true, B != false.", "1:28", "never");
    quiet("?- seen(ok: B), B != true.");
    // In brackets, together with what stands outside.
    let inside = "what is in these brackets is never true";
    warns(
        ":- emp(id: E, pay: P), not (P < 50, P > 100, blocked(E)).",
        "1:37",
        inside,
    );
    warns(
        ":- emp(id: E, pay: P), P < 50, ((blocked(E), P > 100) or P > 20).",
        "1:46",
        inside,
    );
    quiet(":- emp(id: E, pay: P), P < 50, ((blocked(E), P > 10) or P < 20).");
    // Always true, then, and not never.
    warns("?- not (edge(X, _, _), X < 2, X >= 2).", "1:31", inside);
    warns("-emp(id: E) :- E < 2, E > 2.", "1:23", "never a match");
    // Not known before it runs.
    let mut db = db();
    let q = db
        .prepare("?- emp(pay: P, id: 1), P < $low, P > 100.")
        .unwrap();
    assert_eq!(q.warnings(), []);
    // Two names, or a calculation: not seen, and nothing wrong is said.
    quiet(":- emp(pay: P), edge(P, Q, _), P < Q, Q < P.");
    quiet(":- emp(pay: P), P + 1 < 5, P > 100.");
}

#[test]
fn true_for_every_row() {
    let t = ".rel t(id: int, a: int?) key id";
    warns(
        &format!("{t} {{ a is null or not (a is null) }}"),
        "1:33",
        "true for every row",
    );
    warns(
        &format!("{t} {{ not (a is null, a > 5) }}"),
        "1:33",
        "true for every row",
    );
    quiet(&format!("{t} {{ a is null or a > 5 }}"));
}

#[test]
fn a_count_of_nothing() {
    let hint = "in `not (…)`";
    warns(":- friends(O, N), N < 1.", "1:19", hint);
    warns(":- calls(O, N), N = 0.", "1:17", hint);
    warns("?- friends(O, 0).", "1:15", hint);
    warns("?- emp(id: E), not friends(E, 0).", "1:31", hint);
    quiet(":- friends(O, N), N < 2.");
    quiet(":- friends(O, N), N > 100.");
    quiet("?- friends(O, 1).");
    // Not a count.
    quiet(":- edge(O, _, N), N < 1.");
    // What the hint says.
    quiet(":- emp(id: E), not (friend(E, _)).");
}

#[test]
fn an_underscore_and_null() {
    let hint = "also true for rows without a `pay`";
    warns("paid(E) :- emp(id: E, pay: _).", "1:23", hint);
    warns(
        "?- blocked(E), not emp(id: E, pay: _).",
        "1:31",
        "`not (emp(…, pay: _P))`",
    );
    warns(
        "?- blocked(E), not (emp(id: E, pay: _)).",
        "1:32",
        "write `pay: _P`",
    );
    warns("-emp(id: 1, pay: _).", "1:13", hint);
    // Both ways that the hint has, and by position, where something has to stand.
    quiet("paid(E) :- emp(id: E, pay: _P).");
    quiet("?- blocked(E), not (emp(id: E, pay: _P)).");
    quiet("?- blocked(E), not emp(id: E).");
    quiet("known(E) :- emp(E, _, _, _).");
    quiet("known(E) :- emp(id: E, name: _).");

    let mut db = db();
    db.run("emp(1, ann, 5, null). emp(2, bob, null, null). blocked(1). blocked(2).")
        .unwrap();
    let mut ask = |q: &str| db.run(q).unwrap()[0].rows.len();
    assert_eq!(ask("?- blocked(E), not emp(id: E, pay: _)."), 0);
    assert_eq!(ask("?- blocked(E), not (emp(id: E, pay: _P))."), 1);
}

#[test]
fn rows_without_a_value() {
    warns(
        "?- emp(E, N, P, B).",
        "1:14",
        "without a `pay` or `boss` aren't in this answer",
    );
    warns(
        "known(E) :- emp(E, _, P, _).",
        "1:23",
        "write `_` in its place",
    );
    warns(
        ":- emp(id: E, pay: P, boss: B), P > 100.",
        "1:23",
        "without a `boss` don't count",
    );
    warns(
        "?- blocked(E), not (emp(E, _, P, _)).",
        "1:31",
        "without a `pay` don't count",
    );
    // Asked for by name, or used, or said to be meant.
    quiet("?- emp(id: E, pay: P).");
    quiet("known(E) :- emp(id: E, pay: P).");
    quiet("known(E) :- emp(E, _, _P, _).");
    quiet("?- emp(E, N, P, _), P > 100.");
    quiet("?- emp(E, N, null, _).");
    quiet(":- emp(id: E, pay: P, boss: _B), P > 100.");
    quiet("total(sum(P)) :- emp(_, _, P, _).");

    warns(
        ":- emp(id: E, pay: null).",
        "1:15",
        "until the transaction ends",
    );
    quiet(":- emp(id: E, pay: null, boss: B), blocked(B).");
}

#[test]
fn parts_that_share_nothing() {
    let any = "only asks whether there is any such row";
    warns("bad(E) :- emp(id: E), blocked(X).", "1:23", any);
    warns(":- emp(id: E), blocked(X).", "1:16", any);
    warns("-emp(id: E) :- blocked(X).", "1:16", any);
    warns("bad(E) :- emp(id: E), not (blocked(X)).", "1:28", any);
    warns(
        "bad(E) :- emp(id: E), friend(X, Y), blocked(Y).",
        "1:23",
        "as in `_X`",
    );
    // Every size in every colour.
    quiet("variant(S, C) :- size(S), colour(C).");
    quiet("?- size(S), colour(C).");
    // Said to be meant.
    quiet("bad(E) :- emp(id: E), blocked(_).");
    quiet("bad(E) :- emp(id: E), blocked(_X).");
    // One row, for its limit.
    quiet(":- limits(1, M), emp(id: E, pay: P), P > M.");
    quiet(":- limits(1, M), friend(E, F).");
    // Connected by a comparison, or by brackets.
    quiet("?- emp(id: P), emp(id: Q), P != Q.");
    quiet("best(P) :- emp(id: P), emp(id: Q), not (friend(P, Q)).");
    quiet("best(P) :- emp(id: P), emp(id: Q), (friend(P, Q) or friend(Q, P)).");
    // Alone, it asks whether there is one, and that is all there is.
    quiet("emp(1, ann, 5, null). :- not (emp(id: E)).");
    quiet("?- not (emp(id: E)).");

    let again = "counts again for each of its rows";
    warns("n(D, count()) :- friend(D, _), blocked(X).", "1:32", again);
    warns("t(sum(P)) :- emp(pay: P), phone(_, _).", "1:27", again);
    warns("t(sum(P)) :- emp(pay: P), size(S).", "1:27", again);
    // One for each size.
    quiet("n(S, count()) :- size(S), colour(_).");
    quiet("t(S, sum(P)) :- emp(pay: P), size(S).");
    quiet("r(min(P), max(S)) :- emp(pay: P), size(S).");
}

/// Someone with two phones would be paid twice.
#[test]
fn sums_over_a_join() {
    let twice = "each value counts again for each row of `phone` that fits";
    warns(
        "t(sum(P)) :- emp(id: E, pay: P), phone(E, _).",
        "1:34",
        twice,
    );
    warns(
        "t(E, sum(P)) :- phone(E, N), emp(id: E, pay: P).",
        "1:17",
        twice,
    );
    warns(
        "t(avg(X)) :- emp(id: E, pay: P), phone(E, _), X = P * 2.",
        "1:34",
        "`avg(X, E | …)`",
    );
    // One row for each, by its key.
    quiet("t(B, sum(P)) :- emp(id: E, pay: P, boss: B), emp(id: B, name: _M).");
    quiet("t(N, sum(P)) :- phone(E, N), emp(id: E, pay: P, boss: B), emp(id: B, name: _M).");
    quiet("t(sum(P)) :- emp(id: E, pay: P), blocked(E).");
    quiet("n(E, count(N)) :- phone(E, N). t(sum(P)) :- emp(id: E, pay: P), n(E, _N).");
    quiet("t(S) :- S = sum(P, E | emp(id: E, pay: P), phone(E, _)).");
    // Each value of both.
    quiet(".rel n(x: int) n(1). n(2). t(sum(X)) :- n(A), n(B), X = A * B, A < B.");
}

#[test]
fn a_recursion_without_an_end() {
    let end = "may never end";
    let n = "n(X) :- start(X). ";
    warns(
        &format!("{n}n(Y) :- n(X), Y = X + 1."),
        "1:21",
        "such as `… < 100`",
    );
    warns(&format!("{n}n(X + 1) :- n(X)."), "1:21", end);
    warns(&format!("{n}n(X - 1) :- n(X)."), "1:21", "such as `… > 0`");
    // The wrong direction, and a limit that comes too late.
    warns(&format!("{n}n(X + 1) :- n(X), X > 0."), "1:21", end);
    warns(
        &format!("{n}n(X + 1) :- n(X). small(X) :- n(X), X < 9."),
        "1:21",
        end,
    );
    quiet(&format!("{n}n(X + 1) :- n(X), X < 100."));
    quiet(&format!("{n}n(Y) :- n(X), Y = X + 1, Y <= 100."));
    quiet(&format!("{n}n(Y) :- n(X), Y = X + 1, 100 > Y."));
    quiet(&format!("{n}n(X - 1) :- n(X), X > 0."));
    quiet(&format!("{n}n(X + 1) :- n(X), not (X >= 100)."));
    // One of the days there are.
    quiet(&format!("{n}n(Y) :- n(X), Y = X + 1, step(Y)."));
    // They come to an end on their own.
    quiet(&format!("{n}n(X / 2) :- n(X)."));
    quiet(&format!("{n}n(10 - X) :- n(X)."));
    quiet(&format!("{n}n(Y) :- n(X), edge(X, Y, _)."));
    // Over two rules. The limit may be in either.
    let two = "e(X) :- start(X). e(Y) :- o(Y). ";
    warns(&format!("{two}o(X + 1) :- e(X)."), "1:35", end);
    let two = "e(X) :- start(X). e(Y) :- o(Y), Y < 9. ";
    quiet(&format!("{two}o(X + 1) :- e(X)."));
    // In a circle, there is always a longer way. Not a shorter one.
    let far = "far(A, B, 1) :- edge(A, B, _). ";
    warns(
        &format!("{far}far(A, C, N + 1) :- far(A, B, N), edge(B, C, _)."),
        "1:42",
        end,
    );
    quiet(
        "dist(A, B, W) :- edge(A, B, W). dist(A, C, N + W) :- dist(A, B, N), edge(B, C, W), W > 0.",
    );
}

#[test]
fn where_they_are_said() {
    let path = std::env::temp_dir().join(format!("mentat-warn-{}.db", std::process::id()));
    let path = path.to_str().unwrap();
    let mut db = Db::open(TursoConn::open(path).unwrap()).unwrap();
    db.run(START).unwrap();

    // Again for what is given again, and nothing left of it after another program.
    for _ in 0..2 {
        db.run("\n:- friends(O, N), N < 1.").unwrap();
        assert_eq!(db.warnings().len(), 1);
        assert_eq!(db.warnings()[0].pos.unwrap().line, 2);
    }
    db.run("start(1).").unwrap();
    assert_eq!(db.warnings(), []);
    db.run("?- emp(E, N, P, B). ?- nowhere(X).").unwrap_err();
    assert_eq!(db.warnings(), []);

    // With a prepared question, also if a change makes it one.
    db.run(".rel n(a: int, c: int)").unwrap();
    let mut q = db.prepare("?- n(X, C), C < 1.").unwrap();
    assert_eq!(q.warnings(), []);
    db.run(".change n(a: int, c: int?) key a").unwrap();
    db.run_prepared(&mut q, &[]).unwrap();
    assert_eq!(q.warnings(), []);
    let q = db.prepare("?- n(A, C).").unwrap();
    assert_eq!(q.warnings().len(), 1);

    // What was fine before, until something else closed the circle.
    db.run("up(X + 1) :- down(X). down(X) :- start(X).")
        .unwrap();
    assert_eq!(db.warnings(), []);
    db.run("down(X) :- up(X).").unwrap();
    let all = db.warnings();
    assert_eq!(all.len(), 1);
    assert_eq!(
        (all[0].pos, all[0].source.trim()),
        (None, "up(X + 1) :- down(X).")
    );

    let review = db.review().unwrap();
    assert_eq!(review.len(), 2);
    drop(db);
    let db = Db::open(TursoConn::open(path).unwrap()).unwrap();
    assert_eq!(db.warnings(), review);
    assert!(review[0]
        .to_string()
        .ends_with("in: :- friends(O, N), N < 1."));
    for end in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{path}{end}"));
    }
}

/// What a solver is asked. A row that a rule gives need not be there if a `merge` has another one.
#[test]
fn a_solver_knows_that_merges_choose() {
    let about = |merge: &str, q: &str| {
        let mut db = Db::open(TursoConn::open(":memory:").unwrap()).unwrap();
        db.run(&format!(
            ".rel src(x: int, n: int) .rel best(x: int, n: int){merge} best(X, N) :- src(X, N).
             src(1, 10). src(1, 5)."
        ))
        .unwrap();
        let rows = db.run(q).unwrap()[0].rows.len();
        (rows, db.smt_question(q).unwrap().script.contains("(not "))
    };
    let (min, max) = (" key x merge min(n)", " key x merge max(n)");
    let ask = |n| format!("?- src(X, 10), src(X, 5), not best(X, {n}).");
    // Then it has to be there.
    assert_eq!(about("", &ask(10)), (0, true));
    for (merge, lost, won) in [(min, 10, 5), (max, 5, 10)] {
        assert_eq!(about(merge, &ask(lost)), (1, false));
        assert_eq!(about(merge, &ask(won)), (0, false));
    }
}
