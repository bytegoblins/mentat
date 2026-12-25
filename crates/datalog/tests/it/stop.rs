// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Stopping a program that takes too long. What it did is undone, and the next one works.

use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use mentat_datalog::Db;
use mentat_turso_conn::TursoConn;
use sql_traits::conn::SqlConn;

use super::{db, show};

type Database = Db<TursoConn>;

fn ask(db: &mut Database, query: &str) -> Vec<String> {
    show(&db.run(query).unwrap()[0].rows)
}

/// Rows, a stored count and a constraint, and `n` facts.
fn filled(n: i64) -> Database {
    let mut db = db();
    let facts: String = (0..n).map(|i| format!("n({i}). ")).collect();
    db.run(&format!(
        ".rel n(a: int) .rel one(a: int) .rel e(a: int, b: int) no history {facts} one(1).
         size(count()) :- n(_). .store size
         :- n(X), X > 100000.
         ?- size(X)."
    ))
    .unwrap();
    db
}

/// Everything is as `filled` made it, for this `Db` and for a new one.
fn as_before(db: &mut Database, n: i64, what: &str) {
    let mut other = Db::open(db.conn().reconnect().unwrap()).unwrap();
    for db in [db, &mut other] {
        let fresh = "c(count()) :- n(_). ?- c(X). ?- size(X). ?- one(X).";
        let found = db.run(fresh).unwrap_or_else(|e| panic!("{what}: {e}"));
        let found: Vec<_> = found.iter().flat_map(|a| show(&a.rows)).collect();
        assert_eq!(found, [n.to_string(), n.to_string(), "1".into()], "{what}");
        db.run("n(5000). -n(5000).").unwrap();
        db.run("n(100001).").unwrap_err();
        assert_eq!(ask(db, "?- size(X)."), [n.to_string()], "{what}");
    }
}

/// None of these ends in this universe's lifetime, or in any time worth waiting for.
const ENDLESS: [(&str, &str); 8] = [
    ("a join", "?- n(A), n(B), n(C), n(D), A + B + C + D = -1."),
    (
        "a sum over a join",
        "s(sum(A)) :- n(A), n(B), n(C), n(D), A < B. ?- s(X).",
    ),
    (
        "rows that double",
        "g(X) :- one(X). g(Y) :- g(X), Y = X * 2. g(Y) :- g(X), Y = X * 3 + 1. ?- g(X).",
    ),
    (
        "all pairs",
        "g(X) :- one(X). g(Z) :- g(X), g(Y), Z = X + Y. ?- g(X).",
    ),
    (
        "a constraint",
        "g(X) :- one(X). g(Y) :- g(X), Y = X * 2. g(Y) :- g(X), Y = X * 3 + 1. :- g(X), X < 0.",
    ),
    (
        "a stored result",
        ".store m m(A, B, C, D) :- n(A), n(B), n(C), n(D). ?- m(1, 2, 3, 4).",
    ),
    (
        "a write before a join",
        "n(-7). one(2). -n(A) :- n(A), n(B), n(C), n(D), A + B + C + D = -100.",
    ),
    (
        "a write that a rule reads",
        "one(3). g(X) :- one(X). g(Y) :- g(X), Y = X * 2. g(Y) :- g(X), Y = X * 3 + 1. ?- g(X).",
    ),
];

#[test]
fn a_deadline_ends_anything() {
    for (what, program) in ENDLESS {
        let mut db = filled(1_000);
        for wait in [0, 30, 300] {
            let from = Instant::now();
            db.set_deadline(Some(from + Duration::from_millis(wait)));
            let e = db.run(program).unwrap_err();
            let took = from.elapsed();
            assert!(e.stopped, "{what}: {e}");
            assert!(
                e.message.starts_with("the deadline has passed"),
                "{what}: {e}"
            );
            assert!(
                took < Duration::from_millis(wait + 1_500),
                "{what}: {took:?}"
            );
            // It goes for all until it's changed.
            assert!(db.run("?- one(X).").unwrap_err().stopped, "{what}");
            db.set_deadline(Some(Instant::now() + Duration::from_secs(3_600)));
            as_before(&mut db, 1_000, what);
            db.set_deadline(None);
        }
    }
}

#[test]
fn another_thread_stops_anything() {
    for (what, program) in ENDLESS {
        let mut db = filled(1_000);
        let stopper = db.stopper();
        let (done, wait) = channel::<()>();
        let helper = std::thread::spawn(move || {
            let _ = wait.recv_timeout(Duration::from_millis(100));
            stopper.stop();
        });
        let e = db.run(program).unwrap_err();
        drop(done);
        helper.join().unwrap();
        assert!(e.stopped && e.message.starts_with("stopped"), "{what}: {e}");
        assert!(db.stopper().asked());
        db.stopper().reset();
        as_before(&mut db, 1_000, what);
    }
}

/// The error says what was being worked out.
#[test]
fn an_error_names_the_relation_and_the_constraint() {
    let mut db = filled(10);
    let mut error = |program: &str| {
        db.set_deadline(Some(Instant::now() + Duration::from_millis(100)));
        db.run(program).unwrap_err().to_string()
    };
    let e = error(ENDLESS[2].1);
    assert!(
        e.contains(", while round ") && e.contains(" of `g` was worked out"),
        "{e}"
    );
    let e = error(ENDLESS[4].1);
    assert!(
        e.ends_with("of `g` was worked out, for the constraint :- g(X), X < 0."),
        "{e}"
    );
}

/// Wherever it stops, all of a program is kept, or nothing. This goes through every place where
/// somebody looks, between statements and during them.
fn every_place_to_stop(program: &str) {
    let setup = ".rel e(a: int, b: int) .rel k(id: int, v: int) key id
        .rel d(x: int, n: int) key x merge min(n)
        k(1, 10). e(1, 2). e(2, 3). e(3, 4).
        total(sum(V)) :- k(_, V). .store total
        .store e+
        d(1, 0) :- e(1, _). d(Y, M) :- d(X, N), e(X, Y), M = N + 1.
        :- k(_, V), V < 0.
        :- e+(X, X).
        ?- total(X). ?- e+(X, Y).";
    let state = "?- k(X, Y). ?- e(X, Y). ?- total(X). ?- e+(X, Y). ?- d(X, Y).";
    // The same without what is stored.
    let again = "t(sum(V)) :- k(_, V). p(X, Y) :- e(X, Y). p(X, Z) :- p(X, Y), e(Y, Z).
        ?- k(X, Y). ?- e(X, Y). ?- t(X). ?- p(X, Y). ?- d(X, Y).";
    let all = |db: &mut Database, q: &str| -> Vec<Vec<String>> {
        let found = db.run(q).unwrap();
        found.iter().map(|a| show(&a.rows)).collect()
    };
    let mut stopped = 0;
    for n in 1.. {
        let mut db = db();
        db.run(setup).unwrap();
        db.set_twice(true);
        let before = all(&mut db, state);
        db.stopper().stop_at(n);
        let done = db.run(program);
        let reached = db.stopper().asked();
        db.stopper().stop_at(0);
        db.stopper().reset();
        let at = format!("{program} at {n}: {done:?}");
        if let Err(e) = &done {
            assert!(e.stopped, "{at}");
            assert_eq!(all(&mut db, state), before, "{at}");
            stopped += 1;
        }
        assert_eq!(all(&mut db, state), all(&mut db, again), "{at}");
        let mut other = Db::open(db.conn().reconnect().unwrap()).unwrap();
        assert_eq!(all(&mut other, state), all(&mut db, state), "{at}");
        db.run("k(7, 70).").unwrap();
        if !reached {
            assert!(done.is_ok(), "{at}");
            break;
        }
    }
    assert!(stopped > 5, "{program}: {stopped}");
}

#[test]
fn every_place_in_a_write_with_deletes() {
    every_place_to_stop("k(2, 20). e(4, 5). -e(1, 2).");
}

#[test]
fn every_place_in_an_update() {
    every_place_to_stop("k[1].v := 11. ?- total(X).");
}

#[test]
fn every_place_in_a_question() {
    every_place_to_stop("?- e+(1, X), not (k(X, _) or d(X, 3)). ?- d(X, N).");
}

#[test]
fn every_place_in_a_declaration() {
    every_place_to_stop(".rel new(x: int) new(1). new(2). :- new(X), X > 5.");
}

/// A call that is stopped undoes only itself, and the transaction can go on.
#[test]
fn a_transaction_goes_on() {
    let mut db = filled(1_000);
    let mut tx = db.begin().unwrap();
    tx.run("one(7).").unwrap();
    // Constraints are only checked at the end.
    for (what, program) in ENDLESS.into_iter().filter(|e| e.0 != "a constraint") {
        tx.set_deadline(Some(Instant::now() + Duration::from_millis(50)));
        let e = tx.run(program).unwrap_err();
        assert!(e.stopped, "{what}: {e}");
        tx.set_deadline(None);
        assert_eq!(
            show(&tx.run("?- one(X).").unwrap()[0].rows),
            ["1", "7"],
            "{what}"
        );
    }
    tx.commit().unwrap();
    assert_eq!(ask(&mut db, "?- one(X)."), ["1", "7"]);
    let mut tx = db.begin().unwrap();
    tx.run("one(9).").unwrap();
    tx.run(ENDLESS[4].1).unwrap();
    tx.set_deadline(Some(Instant::now() + Duration::from_millis(50)));
    let e = tx.commit().unwrap_err();
    assert!(e.stopped && e.message.contains("for the constraint"), "{e}");
    db.set_deadline(None);
    assert_eq!(ask(&mut db, "?- one(X)."), ["1", "7"]);
    // Too late to commit: nothing is kept.
    let mut tx = db.begin().unwrap();
    tx.run("one(8).").unwrap();
    tx.stopper().stop();
    assert!(tx.commit().unwrap_err().stopped);
    db.stopper().reset();
    assert_eq!(ask(&mut db, "?- one(X)."), ["1", "7"]);
}

/// Stopped in a file, and opened again.
#[test]
fn a_file_is_as_before() {
    let path = std::env::temp_dir().join(format!("dl-stop-{}.db", std::process::id()));
    let remove = || {
        for end in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{end}", path.display()));
        }
    };
    remove();
    let open = || Db::open(TursoConn::open(path.to_str().unwrap()).unwrap()).unwrap();
    open()
        .run(
            ".rel n(a: int) n(1). g(X) :- n(X). g(Z) :- g(X), Z = X * 2, Z < 1000. .store g
             ?- g(X).",
        )
        .unwrap();
    let mut db = open();
    db.set_deadline(Some(Instant::now() + Duration::from_millis(100)));
    let e = db
        .run("n(5). h(X) :- n(X). h(Z) :- h(X), h(Y), Z = X + Y. :- h(X), X < 0.")
        .unwrap_err();
    assert!(e.stopped, "{e}");
    drop(db);
    let mut db = open();
    assert_eq!(ask(&mut db, "?- n(X)."), ["1"]);
    assert_eq!(ask(&mut db, "?- g(X), X > 400."), ["512"]);
    db.run("n(3).").unwrap();
    assert_eq!(ask(&mut db, "?- g(X), X > 700."), ["768"]);
    remove();
}

/// To list what breaks the constraints ends too, and isn't "unknown" then.
#[test]
fn the_list_of_violations_stops() {
    let mut db = filled(1_000);
    let all = db.violations(1).unwrap().len();
    // Without rows of `e`, the join is over at once. The table is changed behind the engine.
    db.run(":- n(A), n(B), n(C), n(D), A + B + C + D = -1, e(A, B).")
        .unwrap();
    let rows = "INSERT INTO e SELECT x.a, y.a FROM n AS x, n AS y WHERE x.a < 100";
    db.conn().execute_batch(rows).unwrap();
    db.set_deadline(Some(Instant::now() + Duration::from_millis(100)));
    let e = db.violations(1).unwrap_err();
    assert!(e.stopped, "{e}");
    db.set_deadline(None);
    db.conn().execute_batch("DELETE FROM e").unwrap();
    assert_eq!(db.violations(1).unwrap().len(), all + 1);
}
