// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Constraints in a declaration: references, `unique` and `{ … }`.

use mentat_datalog::{Db, Result};
use mentat_turso_conn::TursoConn;
use sql_traits::conn::SqlConn;

fn db(src: &str) -> Db<TursoConn> {
    let mut db = Db::open(TursoConn::open(":memory:").unwrap()).unwrap();
    db.run(src).unwrap_or_else(|e| panic!("{src}: {e}"));
    db
}

fn wrong(db: &mut Db<TursoConn>, src: &str) -> String {
    match db.run(src) {
        Ok(_) => panic!("accepted: {src}"),
        Err(e) => e.message,
    }
}

fn found(db: &mut Db<TursoConn>, q: &str) -> Vec<String> {
    let rows = &db.run(q).unwrap()[0].rows;
    let row = |r: &Vec<_>| {
        r.iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("|")
    };
    let mut all: Vec<String> = rows.iter().map(row).collect();
    all.sort();
    all
}

const EMP: &str =
    ".rel emp(id: int, name: text, pay: int?, boss: emp?, phone: text?, email: text?) key id
    unique phone, email unique name
    { pay is null or 50 <= pay <= 100 }
";

/// The note's example, with each kind of constraint broken once, and by each kind of change.
#[test]
fn an_employee() {
    let mut db = db(EMP);
    // In any order: what counts is the end.
    db.run("emp(1, ann, 60, 2, \"5\", \"a@x\"). emp(2, bob, null, null, null, \"b@x\").")
        .unwrap();

    let e = wrong(&mut db, "emp(3, cat, 40, null, null, null).");
    let says =
        "constraint violated: `emp` has `{ pay is null or 50 <= pay <= 100 }` (id = 3, pay = 40)";
    assert!(e.starts_with(says), "{e}");
    assert!(
        e.contains("\n  emp(id: 3, name: \"cat\", pay: 40, boss: null"),
        "{e}"
    );
    let e = wrong(&mut db, "emp(3, cat, null, 9, null, null).");
    assert!(
        e.starts_with("constraint violated: `emp.boss` refers to `emp` (boss = 9)\n  emp(id: 3,"),
        "{e}"
    );
    assert!(e.contains("\n  no emp(id: 9"), "{e}");
    let e = wrong(&mut db, "emp(3, ann, null, null, null, null).");
    assert!(
        e.starts_with("constraint violated: `emp` has `unique name` (name = ann)\n  emp(id: 1,"),
        "{e}"
    );
    assert!(e.contains("\n  emp(id: 3,"), "{e}");

    wrong(&mut db, "emp[1].pay := 101.");
    wrong(&mut db, "-emp(id: 2).");
    wrong(&mut db, "emp[2].name := ann.");
    // Both together have to be the same, and nothing is the same as null.
    db.run("emp(3, cat, null, null, \"5\", \"c@x\"). emp(4, dan, null, null, \"5\", null).")
        .unwrap();
    db.run("emp(5, eve, null, null, \"5\", null).").unwrap();
    let e = wrong(&mut db, "emp[5].email := \"c@x\".");
    assert!(
        e.starts_with(
            "constraint violated: `emp` has `unique phone, email` (phone = 5, email = c@x)"
        ),
        "{e}"
    );
    assert_eq!(found(&mut db, "?- emp(id: E)."), ["1", "2", "3", "4", "5"]);

    let all = db.violations(5).unwrap();
    let all: Vec<String> = all.iter().map(ToString::to_string).collect();
    assert_eq!(
        all,
        [
            "holds: `emp.boss` refers to `emp`",
            "holds: `emp` has `unique phone, email`",
            "holds: `emp` has `unique name`",
            "holds: `emp` has `{ pay is null or 50 <= pay <= 100 }`",
        ]
    );
}

/// Over several calls of `run`, too.
#[test]
fn only_the_end_counts() {
    let mut db = db(EMP);
    db.run("emp(1, ann, 60, null, \"5\", \"a@x\"). emp(2, bob, 60, 1, \"5\", \"b@x\").")
        .unwrap();
    let mut tx = db.begin().unwrap();
    tx.run("emp[1].email := \"b@x\", emp[1].name := bob.")
        .unwrap();
    tx.run("emp[2].email := \"a@x\", emp[2].name := ann.")
        .unwrap();
    tx.commit().unwrap();
    assert_eq!(
        found(&mut db, "?- emp(id: E, name: N, email: M)."),
        ["1|bob|b@x", "2|ann|a@x"]
    );

    let mut tx = db.begin().unwrap();
    tx.run("-emp(id: 1).").unwrap();
    tx.run("emp(1, new, 10, null, null, null).").unwrap();
    tx.run("emp[1].pay := 50.").unwrap();
    tx.commit().unwrap();

    let mut tx = db.begin().unwrap();
    tx.run("-emp(id: 1).").unwrap();
    let e = tx.commit().unwrap_err().message;
    assert!(e.contains("`emp.boss` refers to `emp` (boss = 1)"), "{e}");
    assert_eq!(found(&mut db, "?- emp(id: E)."), ["1", "2"]);
}

/// What a condition says about a row, with and without a value.
#[test]
fn rows_and_null() {
    // The condition, and which of a: null, 1, 5 with b: null, 1, 5 are right.
    let cases = [
        ("a > 2", "5- 51 55"),
        ("a is null or a > 2", "-- -1 -5 5- 51 55"),
        ("not (a > 2)", "-- -1 -5 1- 11 15"),
        ("not (a is null)", "1- 11 15 5- 51 55"),
        ("a is null, b is null", "--"),
        ("(a is null, b is null) or a = b", "-- 11 55"),
        ("a = b", "11 55"),
        ("not (a != b)", "-- -1 -5 1- 11 5- 55"),
        ("a is null or b is null or a < b", "-- -1 -5 1- 15 5-"),
        ("not (a is null, not (b = 5))", "-5 1- 11 15 5- 51 55"),
        ("2 < b <= 5, not (a + b = 6)", "-5 55"),
        // It has no value for 0, and is an error for none of them.
        ("b is null or 4 / (b - 1) = 1", "-- -5 1- 15 5- 55"),
        ("starts_with(c, \"x\") or a = 1", "1- 11 15"),
    ];
    for (check, right) in cases {
        let mut ok = Vec::new();
        let mut db = db(&format!(
            ".rel t(id: int, a: int?, b: int?, c: text) key id {{ {check} }}"
        ));
        for (i, (a, b)) in [None, Some(1), Some(5)]
            .into_iter()
            .flat_map(|a| [None, Some(1), Some(5)].map(|b| (a, b)))
            .enumerate()
        {
            let show = |v: Option<i64>, none: &str| v.map_or(none.to_string(), |v| v.to_string());
            let row = format!("t({i}, {}, {}, a).", show(a, "null"), show(b, "null"));
            let done = db.run(&row);
            // The way over an update sees the same.
            let mut other = self::db(&format!(
                ".rel t(id: int, a: int?, b: int?, c: text) key id t({i}, {}, {}, a).",
                show(a, "null"),
                show(b, "null")
            ));
            let changed = other.run(&format!(
                ".change t(id: int, a: int?, b: int?, c: text) key id {{ {check} }}"
            ));
            assert_eq!(done.is_ok(), changed.is_ok(), "{check} {row}");
            match done {
                Ok(_) => ok.push(show(a, "-") + &show(b, "-")),
                Err(e) => assert!(
                    e.message.starts_with("constraint violated: `t` has `{ "),
                    "{e}"
                ),
            }
        }
        assert_eq!(ok.join(" "), right, "{check}");
    }
}

#[test]
fn columns_by_their_names() {
    // A word that isn't a column is a text, and one in quotes always is.
    let mut db = db(".rel p(name: text, kind: text, on: date, ok: bool) { kind = cat or kind = \"name\", ok = true, on >= \"2026-01-01\" }"
        .replace("kind = cat or kind = \"name\"", "(kind = cat or kind = \"name\")").as_str());
    db.run("p(tom, cat, \"2026-01-01\", true). p(x, name, \"2026-01-01\", true).")
        .unwrap();
    for bad in [
        "p(a, dog, \"2026-01-01\", true).",
        "p(a, cat, \"2025-12-31\", true).",
        "p(a, cat, \"2026-01-01\", false).",
    ] {
        wrong(&mut db, bad);
    }
}

#[test]
fn what_is_refused() {
    let bad = [
        ("{ pay is null }", "`pay` always has a value"),
        ("{ pay = null }", "write `pay is null`"),
        (
            "{ pay is 5 }",
            "for the opposite, write `not (pay is null)`",
        ),
        ("{ pay > 1 is null }", ""),
        ("{ P > 5 }", "a column stands there by its name"),
        ("{ pay > $low }", "can't use a parameter"),
        ("{ blocked(id) }", "about one row by itself"),
        ("{ not blocked(id) }", "about one row by itself"),
        ("{ salary > 5 }", "can't compare text with int"),
        ("{ }", ""),
        ("{ pay > 1", "`}`"),
        ("{ pay > 1, name = a or name = b }", "side by side"),
        ("{ 1 / 0 > pay }", "zero"),
        ("unique id", "its key says so"),
        ("unique id, name", "its key says so"),
        ("unique salary", "no such column"),
        ("unique name, name", "names `name` twice"),
        ("checked unchecked", "expected `key`"),
    ];
    for (end, says) in bad {
        let mut db = Db::open(TursoConn::open(":memory:").unwrap()).unwrap();
        let e = wrong(
            &mut db,
            &format!(
                ".rel blocked(id: int) key id .rel e(id: int, name: text, pay: int) key id {end}"
            ),
        );
        assert!(e.contains(says), "{end}: {e}");
    }
    let mut db = Db::open(TursoConn::open(":memory:").unwrap()).unwrap();
    let e = wrong(&mut db, ".rel p(a: int, b: int) unique b, a");
    assert!(e.contains("it has no row twice"), "{e}");
    let e = wrong(
        &mut db,
        ".rel p(a: int, b: int?) key a ?- p(A, B), B is null.",
    );
    assert!(e.contains("write `null` in the column's place"), "{e}");
    // One column more, and it says something.
    db.run(".rel p(a: int, b: int, c: int) unique a, b p(1, 2, 3).")
        .unwrap();
    wrong(&mut db, "p(1, 2, 4).");
    db.run(
        ".rel q(a: int, b: int, c: int, d: int) key a, b unique c q(1, 1, 1, 1). q(1, 2, 2, 1).",
    )
    .unwrap();
    wrong(&mut db, "q(2, 1, 1, 1).");
}

/// Switched on and off for rows that are there.
#[test]
fn changes() {
    let mut db =
        db(".rel a(id: int) key id .rel b(x: a, y: int?) key x unchecked b(7, 1). b(8, 1).");
    // By saying it. Off only by `.change`.
    let e = wrong(&mut db, ".rel b(x: a, y: int?) key x checked");
    assert!(
        e.contains("`b.x` refers to `a` (x = 7)") && e.contains("and (x = 8)"),
        "{e}"
    );
    db.run("a(7). a(8). .rel b(x: a, y: int?) key x checked")
        .unwrap();
    wrong(&mut db, "b(9, 1).");
    let e = wrong(&mut db, ".rel b(x: a, y: int?) key x unchecked");
    assert!(e.contains("`.change b(…)`"), "{e}");
    db.run(".change b(x: a, y: int?) key x unchecked").unwrap();
    db.run("b(9, 2).").unwrap();

    let e = wrong(&mut db, ".change b(x: a, y: int?) key x unchecked unique y");
    assert!(e.contains("`b` has `unique y` (y = 1)"), "{e}");
    db.run("b[8].y := 3. .change b(x: a, y: int?) key x unchecked unique y { y is null or y > 0 }")
        .unwrap();
    wrong(&mut db, "b[9].y := 3.");
    wrong(&mut db, "b[9].y := 0.");
    // Written another way, it is the same. And a new name goes along.
    db.run(".rel b(x: a, y: int?) key x unchecked unique y {y is null\n or y>0}")
        .unwrap();
    db.run(".change b(x: a, z was y: int?) key x unchecked { z is null or z > 0 }")
        .unwrap();
    db.run("b[9].z := 3.").unwrap();
    wrong(&mut db, "b[9].z := 0.");
    let texts = db.violations(1).unwrap().into_iter().map(|c| c.text);
    assert_eq!(
        texts.collect::<Vec<_>>(),
        ["`b` has `{ z is null or z > 0 }`"]
    );
}

/// What a checked reference leads to gets another name, type or key.
#[test]
fn another_key() {
    let mut db = db(
        ".rel a(id: int, n: int) key id unique n .rel b(x: a, y: a?) key x
        a(1, 10). a(2, 20). b(1, 2). b(2, null).",
    );
    db.run(".change a(code was id: int, n: int) key code unique n")
        .unwrap();
    wrong(&mut db, "b(3, 1).");
    wrong(&mut db, "-a(1, _).");
    db.run(".change a(code: text, n: int) key code unique n")
        .unwrap();
    assert_eq!(found(&mut db, "?- b(X, Y)."), ["1|2"]);
    wrong(&mut db, "b(\"3\", \"1\").");
    wrong(&mut db, "-a(\"2\", _).");
    db.run("a(\"3\", 30). b(\"3\", \"1\"). -b(\"2\", _). -b(\"1\", _). -a(\"2\", _).")
        .unwrap();
    // With another column as the key, the rows would refer to nothing.
    let e = wrong(&mut db, ".change a(code: text, n: int) key n");
    assert!(e.contains("`b.x` refers to `a` (x = 3)"), "{e}");
    assert_eq!(found(&mut db, "?- b(X, Y)."), ["3|1"]);
}

/// Rules that add to a relation are checked with the facts.
#[test]
fn rows_from_rules() {
    let mut db = db(".rel a(id: int) key id .rel b(x: a) .rel c(n: int) b(X) :- c(X). a(1). c(1).");
    let e = wrong(&mut db, "c(2).");
    assert!(e.contains("`b.x` refers to `a` (x = 2)"), "{e}");
    db.run("a(2). c(2).").unwrap();
    wrong(&mut db, "-a(2).");
    // Those that only rules work out read checked ones.
    db.run(".rel d(x: a, n: int) key x merge min(n) { n >= 1 } d(X, 1) :- b(X).")
        .unwrap();
    wrong(&mut db, "d(X, 0) :- b(X).");
}

/// The Pokédex's table of types, on its own.
#[test]
fn an_existing_table() {
    let conn = TursoConn::open(":memory:").unwrap();
    conn.execute_batch(
        "CREATE TABLE types (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE);
         CREATE TABLE pokemon (id INTEGER PRIMARY KEY, name TEXT NOT NULL);
         CREATE TABLE pokemon_types (pokemon_id INTEGER NOT NULL REFERENCES pokemon(id),
             type_id INTEGER NOT NULL REFERENCES types(id), slot INTEGER NOT NULL,
             PRIMARY KEY (pokemon_id, slot));
         INSERT INTO types VALUES (13, 'electric'), (5, 'ground');
         INSERT INTO pokemon VALUES (25, 'pikachu');
         INSERT INTO pokemon_types VALUES (25, 13, 1);",
    )
    .unwrap();
    let mut db = Db::open(conn).unwrap();
    let text = db.propose().unwrap();
    assert!(text.contains("% Add `checked` to a declaration"), "{text}");
    assert!(
        text.contains("key id unique name table \"types\""),
        "{text}"
    );
    db.run(&text).unwrap();
    // By itself, its references aren't looked at.
    db.run("pokemon_types(25, 999, 2). -pokemon_types(slot: 2).")
        .unwrap();
    wrong(&mut db, "types(6, ground).");

    let all = mentat_datalog::parse(&text).unwrap();
    let decl = &all
        .iter()
        .find(|(_, s)| s.starts_with(".rel pokemon_types"))
        .unwrap()
        .1;
    db.run(&format!("{decl} checked")).unwrap();
    let e = wrong(&mut db, "pokemon_types(25, 999, 2).");
    let says = "constraint violated: `pokemon_types.type_id` refers to `types` (type_id = 999)\n  \
                pokemon_types(pokemon_id: 25, type_id: 999, slot: 2)\n  no types(id: 999";
    assert!(e.starts_with(says), "{e}");
    db.run("pokemon_types(25, 5, 2).").unwrap();
    wrong(&mut db, "-types(id: 5).");
    assert_eq!(
        found(&mut db, "?- pokemon_types(P, T, S)."),
        ["25|13|1", "25|5|2"]
    );
}

#[test]
fn proposals_say_what_is_missing() {
    let conn = TursoConn::open(":memory:").unwrap();
    conn.execute_batch(
        "CREATE TABLE a (id INTEGER PRIMARY KEY);
         CREATE TABLE b (id INTEGER PRIMARY KEY, a INTEGER REFERENCES a(id));
         INSERT INTO a VALUES (1); INSERT INTO b VALUES (1, 1), (2, 7), (3, 8), (4, NULL);",
    )
    .unwrap();
    let mut db = Db::open(conn).unwrap();
    let text = db.propose().unwrap();
    assert!(
        text.contains("% b: 2 rows have an `a` that isn't in `a`"),
        "{text}"
    );
    db.run(&text).unwrap();
}

/// Whatever the columns are called, also if one is what somebody may make out of another.
#[test]
fn unique_with_any_names() {
    for [a, b] in [
        ["id", "other"],
        ["id", "id_2"],
        ["id_2", "id"],
        ["a0", "b0"],
        ["email_2", "id_2_2"],
    ] {
        for key in [format!("key {a}, {b}"), String::new()] {
            let make = || {
                db(&format!(
                    ".rel t({a}: int, {b}: int, email: text, pay: int) {key} unique email"
                ))
            };
            let what = format!("{a} {b} {key:?}");
            // At once, and in a second transaction.
            let rows = ["t(1, 10, x, 5).", "t(2, 20, x, 7)."];
            wrong(&mut make(), &rows.join(" "));
            let mut db = make();
            db.run(rows[0]).unwrap();
            for twin in ["t(2, 20, x, 7).", "t(10, 1, x, 7).", "t(1, 11, x, 5)."] {
                let e = wrong(&mut db, twin);
                assert!(
                    e.starts_with("constraint violated: `t` has `unique email` (email = x)"),
                    "{what}: {e}"
                );
            }
            // For a moment, there may be two, but nobody finds "the" row.
            let mut tx = db.begin().unwrap();
            tx.run(rows[1]).unwrap();
            let asks = ["?- X = t[email: x].pay.", "t[email: x].pay := 9."];
            // Without a key, no row can be changed in its place.
            for ask in asks.iter().take(if key.is_empty() { 1 } else { 2 }) {
                let e = tx.run(ask).err().unwrap().message;
                assert!(e.contains("a lookup finds several rows"), "{what}: {e}");
            }
            tx.run("-t(1, _, _, _).").unwrap();
            tx.commit().unwrap();
            assert_eq!(found(&mut db, "?- t(A, B, C, D)."), ["2|20|x|7"], "{what}");
            let mut tx = db.begin().unwrap();
            tx.run(rows[0]).unwrap();
            tx.commit().err().unwrap();
            assert_eq!(found(&mut db, "?- t(A, B, C, D)."), ["2|20|x|7"], "{what}");
        }
    }
}

/// References of a relation with `merge` are checked, as if the constraint had been written by hand.
#[test]
fn references_with_a_merge() {
    let start = ".rel person(id: int) key id .rel raw(x: int) .rel likely(x: person) unchecked
        .rel sure(x: person)";
    let declare = ".rel dist(a: person, n: int) key a merge min(n)";
    let by_hand = "unchecked :- dist(P, _), not person(P).";
    for rule in [
        "dist(X, 1) :- raw(X).",
        "dist(X, 1) :- likely(X), raw(X).",
        "dist(99, X) :- raw(X).",
        "dist(X, 5) :- raw(X). dist(X, 3) :- raw(X). dist(Y, N + 1) :- dist(X, N), Y = X, N < 2.",
        // Not all of them come from there.
        "dist(X, 1) :- sure(X). dist(X, 2) :- raw(X).",
        "h(X) :- sure(X). h(X) :- raw(X). dist(X, 1) :- h(X).",
        "h(max(X)) :- raw(X). dist(X, 1) :- h(X).",
        "h(X) :- raw(X), not sure(X). dist(X, 1) :- h(X).",
    ] {
        for (store, word) in [("", ""), ("", by_hand), (".store dist", "checked")] {
            let mut db = db(&format!("{start} {declare} {word} {rule} {store}"));
            db.set_twice(true);
            let what = format!("{rule} {store} {word}");
            for (write, fine) in [
                ("raw(99). likely(99).", false),
                // Later in the same transaction.
                ("raw(99). likely(99). person(99).", true),
                ("?- dist(P, N).", true),
                ("-person[99].", false),
                ("-person[99]. person(99).", true),
                ("-raw(99). -person[99].", true),
                ("raw(99). likely(99).", false),
            ] {
                let e = db.run(write).err();
                assert_eq!(e.is_none(), fine, "{what}: {write}");
                assert!(
                    e.as_ref().is_none_or(|e| e.violated.is_some()),
                    "{what}: {write} {e:?}"
                );
            }
            assert_eq!(found(&mut db, "?- dist(P, N)."), Vec::<String>::new());
        }
        let mut db = db(&format!("{start} {declare} unchecked {rule}"));
        db.run("raw(99). likely(99).").unwrap();
        assert_eq!(found(&mut db, "?- dist(P, _)."), ["99"]);
        // Then it says what is in the way.
        let e = wrong(&mut db, &format!("{declare} checked"));
        assert!(e.contains("`dist.a` refers to `person` (a = 99)"), "{e}");
    }
}

/// If what the rules read is checked, nobody works out all rows for it. How often constraints were
/// skipped, checked for the changed rows, and in full.
#[test]
fn references_that_follow() {
    let town = ".rel town(id: int) key id .rel road(a: town, b: town, km: int)
        .rel far(a: town, b: town) unchecked .rel dist(a: town, b: town, km: int) key a, b merge min(km)
        town(1). town(2). town(3). road(1, 2, 5).";
    let step = "dist(A, C, K + L) :- dist(A, B, K), road(B, C, L).";
    for (rules, full) in [
        (format!("dist(A, B, K) :- road(A, B, K). {step}"), false),
        (format!("dist(A, A, 0) :- A: town. {step}"), false),
        (
            format!("e(A, B, K) :- road(A, B, K). e(A, B, K) :- road(B, A, K). dist(A, B, K) :- e(A, B, K). {step}"),
            false,
        ),
        // A number of towns is no town.
        (
            "n(count(A)) :- road(A, _, _). dist(A, A, 1) :- n(A).".to_string(),
            true,
        ),
        // One of two columns is known, and the other isn't.
        (format!("dist(A, B, 1) :- road(A, _, _), far(_, B). {step}"), true),
        ("dist(A, B, K) :- far(A, B), road(_, _, K).".to_string(), true),
    ] {
        let mut db = db(town);
        db.run(&rules).unwrap();
        db.run("town(4).").unwrap();
        let before = db.check_counts();
        db.run("road(2, 3, 5).").unwrap();
        assert_eq!(db.check_counts()[2] > before[2], full, "{rules}");
        // Whose fault it is.
        let e = wrong(&mut db, "road(3, 9, 5).");
        assert!(e.contains("`road.b` refers to `town` (b = 9)"), "{e}");
        db.set_twice(true);
        for (write, fine) in [
            ("road(3, 4, 5).", true),
            ("-town[4].", false),
            ("-town[4]. -road(3, 4, _).", true),
            ("road(3, 4, 5).", false),
            ("road(3, 4, 5). town(4).", true),
        ] {
            let done = db.run(write);
            assert_eq!(done.is_ok(), fine, "{rules} {write} {:?}", done.err());
        }
        // Not any more.
        db.run(".change road(a: town, b: town, km: int) unchecked").unwrap();
        if !full {
            let e = wrong(&mut db, "road(1, 9, 1).");
            assert!(e.contains("`dist.") && e.contains("refers to `town`"), "{rules} {e}");
        }
    }
}

/// Two that take their rows from each other.
#[test]
fn references_around_a_circle() {
    let start = ".rel a(id: int) key id .rel raw(x: int) .rel sure(x: a)
        .rel p(x: a, n: int) key x merge min(n) .rel q(x: a, n: int) key x merge min(n)
        p(X, N) :- q(X, N).";
    for (base, fine) in [("sure", true), ("raw", false)] {
        let mut db = db(start);
        db.set_twice(true);
        db.run(&format!("q(X, 1) :- {base}(X). q(X, N) :- p(X, N)."))
            .unwrap();
        wrong(&mut db, &format!("{base}(9)."));
        db.run(&format!("a(9). {base}(9).")).unwrap();
        assert_eq!(found(&mut db, "?- p(X, N)."), ["9|1"], "{fine}");
        wrong(&mut db, "-a[9].");
    }
}

/// What an older version didn't notice is said when the database is opened, until it is right.
/// Nobody relies on it before.
#[test]
fn rows_that_an_older_version_let_in() -> Result<()> {
    let path = std::env::temp_dir().join(format!("dl-let-in-{}.db", std::process::id()));
    let path = path.to_str().unwrap();
    let open = || Db::open(TursoConn::open(path).unwrap());
    let mut db = open()?;
    db.run(
        ".rel t(id: int, id_2: int, email: text, pay: int) key id, id_2 unique email
         .rel other(x: int) t(1, 10, a, 5). t(2, 20, b, 7).",
    )?;
    db.conn()
        .execute_batch("UPDATE t SET email = 'a'; UPDATE _dl_version SET n = 3 WHERE id = 2")?;
    drop(db);
    for _ in 0..2 {
        let mut db = open()?;
        let said = db.warnings();
        assert_eq!(said.len(), 1, "{said:?}");
        let m = "`t` has `unique email`, but some rows break that";
        assert!(said[0].message.starts_with(m), "{said:?}");
        for program in [
            "?- X = t[email: a].pay.",
            "t[email: a].pay := 9.",
            "other(1).",
        ] {
            let e = wrong(&mut db, program);
            assert!(e.contains("`t` has `unique email` (email = a)"), "{e}");
        }
        assert_eq!(found(&mut db, "?- t(A, B, C, D).").len(), 2);
    }
    let mut db = open()?;
    db.run("t[2, 20].email := b.")?;
    assert_eq!(found(&mut db, "?- X = t[email: a].pay."), ["5"]);
    drop(db);
    for _ in 0..2 {
        let mut db = open()?;
        assert_eq!(db.warnings(), []);
        db.run("other(1).")?;
        wrong(&mut db, "t(3, 30, a, 1).");
    }
    for end in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{path}{end}"));
    }
    Ok(())
}

/// Those of a relation with `merge` weren't checked. What leads nowhere stays, and is said once.
#[test]
fn merges_of_an_older_version() -> Result<()> {
    let path = std::env::temp_dir().join(format!("dl-merge-{}.db", std::process::id()));
    let path = path.to_str().unwrap();
    let open = || Db::open(TursoConn::open(path).unwrap());
    let mut db = open()?;
    let far = ".rel far(x: a, n: int) key x merge min(n)";
    db.run(&format!(
        ".rel a(id: int) key id .rel raw(x: int) .rel e(x: a)
         {far} unchecked far(X, 1) :- raw(X). .rel fine(x: a, n: int) key x merge min(n)
         fine(X, 1) :- raw(X), X < 5. a(1). raw(1). raw(9)."
    ))?;
    db.conn().execute_batch(
        "UPDATE _dl_source SET source = replace(source, ' unchecked', '');
         UPDATE _dl_version SET n = 3 WHERE id = 2",
    )?;
    drop(db);
    let mut db = open()?;
    let said = db.warnings();
    assert_eq!(said.len(), 1, "{said:?}");
    let m = "`far.x` refers to `a`, but some rows refer to nothing";
    assert!(said[0].message.starts_with(m), "{said:?}");
    db.run("raw(8).")?;
    wrong(&mut db, "raw(2).");
    wrong(&mut db, "e(2).");
    // The program from then may run at every start.
    db.run(far)?;
    drop(db);
    let mut db = open()?;
    assert_eq!(db.warnings(), []);
    db.run("raw(7).")?;
    wrong(&mut db, &format!("{far} checked"));
    db.run(&format!("a(7). a(8). a(9). {far} checked"))?;
    wrong(&mut db, "raw(6).");
    for end in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{path}{end}"));
    }
    Ok(())
}

/// A database from before references were checked opens with what it has.
/// `x*` had everybody, and those who lead nowhere.
#[test]
fn stars_of_an_older_database() -> Result<()> {
    let path = std::env::temp_dir().join(format!("dl-star-{}.db", std::process::id()));
    let path = path.to_str().unwrap();
    let open = || Db::open(TursoConn::open(path).unwrap());
    for version in [1, 2] {
        let mut db = open()?;
        // The star of `plain` means the same as before.
        db.run(
            ".rel person(id: int, name: text) key id
             .rel edge(a: person, b: person)
             .rel item(id: int, n: int, up: int?) key id
             .rel plain(a: int, b: int)
             .rel here(x: int)
             person(1, ann). person(2, cat). person(9, kim). edge(1, 2).
             item(1, 0, null). item(2, 0, 1). item(3, 0, null). plain(5, 6). here(5).
             edge_or_self(X, Y) :- here(1), X = 1, Y = 1.",
        )?;
        let texts = [
            ("rule", "over", "over(A, B) :- edge*(A, B)."),
            (
                "rule",
                "ups",
                "ups(A, B) :- % edge*(1, 2)\n item* ( up : B,\n id:A), A != 7.",
            ),
            (
                "rule",
                "most",
                "most(N) :- N = count(X | edge*(X, _), not item*(id: X, up: 3)).",
            ),
            ("rule", "flat", "flat(A, B) :- plain*(A, B)."),
            ("deny", "", ":- person(id: P), not edge*(P, P)."),
            ("store", "edge*", ".store edge*"),
            ("store", "plain*", ".store plain*"),
        ];
        for (kind, name, text) in texts {
            let sql = "INSERT INTO _dl_source (kind, name, source) VALUES (?, ?, ?)";
            db.conn()
                .execute(sql, &[kind.into(), name.into(), text.into()])?;
        }
        db.conn().execute_batch(match version {
            1 => "DELETE FROM _dl_version WHERE id = 2",
            _ => "UPDATE _dl_version SET n = 2 WHERE id = 2",
        })?;
        drop(db);

        for again in [false, true] {
            let mut db = open()?;
            let said = db.warnings();
            let about: Vec<_> = (said.iter())
                .filter(|w| w.message.contains("only has what is in a pair"))
                .map(|w| w.source.as_str())
                .collect();
            let old: Vec<&str> = texts.iter().map(|t| t.2).collect();
            match again {
                false => assert_eq!(about, [old[0], old[1], old[2], old[4], old[5]]),
                true => assert!(about.is_empty(), "{about:?}"),
            }
            assert_eq!(
                found(&mut db, "?- over(X, Y)."),
                ["1|1", "1|2", "2|2", "9|9"]
            );
            // From `up` to `id`, as written.
            assert_eq!(
                found(&mut db, "?- ups(A, B)."),
                ["1|1", "2|1", "2|2", "3|3"]
            );
            assert_eq!(found(&mut db, "?- most(N)."), ["3"]);
            assert_eq!(found(&mut db, "?- flat(X, Y)."), ["5|5", "5|6", "6|6"]);
            // A new question has the new meaning.
            assert_eq!(found(&mut db, "?- edge*(X, X)."), ["1", "2"]);
            // The constraint holds, also for somebody new.
            let n = if again { 20 } else { 10 };
            db.run(&format!("person({n}, new)."))?;
            db.run(&format!("-person[{n}]."))?;
            let stores = db.source()?;
            let stores: Vec<&str> = (stores.iter())
                .filter(|s| s.starts_with(".store"))
                .map(String::as_str)
                .collect();
            assert_eq!(stores, [".store edge_or_self_2", ".store plain*"]);
            db.run("-here(5). here(5).")?;
            // The program from then may run at every start. Its rules come in as new ones, next to
            // those that were kept, so nothing is lost.
            db.run(old[0])?;
            db.run(old[1])?;
            assert_eq!(found(&mut db, "?- over(9, Y)."), ["9"]);
            // Under `not`, that adds something. As a constraint, it is refused if a row is in
            // the way. Its text needs the rule that the warning names.
            let e = wrong(&mut db, old[4]);
            assert!(e.contains("not edge*(P, P)") && e.contains("P = 9"), "{e}");
            db.run(":- person(id: P), not edge_or_self_2(P, P).")?;
            db.run("alone(P) :- person(id: P), not edge_or_self_2(P, P).")?;
            let before = found(&mut db, "?- alone(P).");
            assert_eq!(before.is_empty(), !again);
            db.run("alone(P) :- person(id: P), not edge*(P, P).")?;
            assert_eq!(found(&mut db, "?- alone(P)."), ["9"]);
        }
        for end in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{path}{end}"));
        }
    }
    Ok(())
}

#[test]
fn an_older_database() -> Result<()> {
    let path = std::env::temp_dir().join(format!("dl-old-{}.db", std::process::id()));
    let path = path.to_str().unwrap();
    let open = || Db::open(TursoConn::open(path).unwrap());
    let mut db = open()?;
    db.run(
        ".rel a(id: int) key id
            .rel good(x: a) % a comment
            .rel bad(x: a) unchecked
            a(1). good(1). bad(1). bad(2). r(X) :- bad(X).",
    )?;
    let raw = db.conn();
    raw.execute_batch(
        "UPDATE _dl_source SET source = replace(source, ' unchecked', ' % why') WHERE name = 'bad';
         DELETE FROM _dl_version WHERE id = 2",
    )?;
    drop(db);

    let mut db = open()?;
    let said = db.warnings();
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0]
        .message
        .contains("`bad.x` refers to `a`, but some rows refer to nothing"));
    assert!(
        db.source()?
            .iter()
            .any(|s| s == ".rel bad(x: a)\nunchecked"),
        "{:?}",
        db.source()?
    );
    // As before for these, and checked for the others.
    db.run("bad(3).")?;
    assert_eq!(found(&mut db, "?- r(X)."), ["1", "2", "3"]);
    wrong(&mut db, "good(2).");
    drop(db);

    // Only once.
    let mut db = open()?;
    assert_eq!(db.warnings(), []);
    db.run("bad(4).")?;
    // The program from then may run at every start.
    for src in [".rel bad(x: a)", ".rel good(x: a)", ".change bad(x: a)"] {
        db.run(src)?;
        let said = db.warnings();
        assert_eq!(said.len(), usize::from(src.contains("bad")), "{said:?}");
    }
    db.run("bad(4).")?;
    // Another shape, and it stays like that also after opening it again.
    db.run(".change bad(y was x: a) search y").unwrap_err();
    db.run(".change bad(y was x: a)")?;
    drop(db);
    let mut db = open()?;
    db.run("bad(5).")?;
    // Now it says which rows are in the way.
    let e = wrong(&mut db, ".rel bad(y: a) checked");
    assert!(e.contains("`bad.y` refers to `a` (y = 2)"), "{e}");
    db.run("a(2). a(3). a(4). a(5). .rel bad(y: a) checked")?;
    wrong(&mut db, "bad(6).");
    db.run(".rel bad(y: a)")?;
    assert_eq!(db.warnings(), []);
    wrong(&mut db, "bad(6).");

    // One from the future.
    db.conn()
        .execute_batch("UPDATE _dl_version SET n = 99 WHERE id = 2")?;
    drop(db);
    let e = open().err().unwrap().message;
    assert!(e.contains("a newer version"), "{e}");
    for end in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{path}{end}"));
    }
    Ok(())
}
