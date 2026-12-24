// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! `.change`: other columns for a relation that has rows.

use mentat_datalog::{Db, Value};
use mentat_turso::TursoConn;
use sql_traits::conn::SqlConn;

use crate::{db, show};

const PEOPLE: &str = r#"
.rel person(id: int, name: text, phone: text?, age: text) key id
.rel knows(a: person, b: person)
person(1, ann, "555", "41"). person(2, bob, null, "7").
knows(1, 2). knows(2, 2).
"#;

const NEW: &str = r#"
.change person(id: int, full_name was name: text, email: text = "none", age: real) key id drop phone
"#;

type Turso = Db<TursoConn>;

fn ask(db: &mut Turso, q: &str) -> Vec<String> {
    show(&db.run(q).unwrap_or_else(|e| panic!("{q}: {e}"))[0].rows)
}

fn fails(db: &mut Turso, src: &str, want: &str) {
    let Err(e) = db.run(src) else {
        panic!("should be refused: {src}")
    };
    let e = e.to_string();
    assert!(e.contains(want), "{src}\n{e}");
}

/// No table or index of ours is left over, and the file is sound.
fn clean(db: &Turso) {
    let mut left = Vec::new();
    let sql = "SELECT name FROM sqlite_schema WHERE name LIKE '\\_dl\\_was%' ESCAPE '\\' \
               UNION ALL SELECT name FROM temp.sqlite_schema WHERE name LIKE '\\_dl\\_converted%' ESCAPE '\\'";
    let conn = db.conn();
    conn.query(sql, &[], &mut |r| {
        left.push(r.get_text(0)?);
        Ok(())
    })
    .unwrap();
    assert_eq!(left, Vec::<String>::new());
    conn.query("PRAGMA integrity_check", &[], &mut |r| {
        assert_eq!(r.get_text(0)?, "ok");
        Ok(())
    })
    .unwrap();
}

#[test]
fn columns_come_go_and_change() {
    let mut db = db();
    db.run(PEOPLE).unwrap();
    db.run("person(3, cat, \"1\", \"9\"). update person(id: 1, phone: \"556\").")
        .unwrap();
    db.run(NEW).unwrap();
    clean(&db);
    let all = "?- person(I, N, E, A).";
    let rows = ["1|ann|none|41.0", "2|bob|none|7.0", "3|cat|none|9.0"];
    assert_eq!(ask(&mut db, all), rows);
    assert_eq!(
        ask(&mut db, "?- person(id: 2, full_name: N), knows(X, 2)."),
        ["bob|1", "bob|2"]
    );
    // The past has the new columns too.
    let past = "?- person(I, N, E, A) as of 1.";
    assert_eq!(ask(&mut db, past), rows[..2]);
    // Again, and as a declaration.
    let n = db.log().unwrap().len();
    db.run(NEW).unwrap();
    db.run(".rel person(id: int, full_name: text, email: text, age: real) key id")
        .unwrap();
    assert_eq!(db.log().unwrap().len(), n);
    db.run("person(4, dan, \"d@x\", 1.5). delete person(id: 3).")
        .unwrap();
    assert_eq!(ask(&mut db, "?- person(I, _, E, _), E != none."), ["4|d@x"]);
    assert_eq!(
        ask(&mut db, "?- person(I, _, _, _) as of 2."),
        ["1", "2", "3"]
    );
    let old = "person(id: int, name: text, phone: text?, age: text) key id";
    fails(&mut db, &format!(".rel {old}"), "write `.change person(…)`");
}

#[test]
fn what_is_refused() {
    let mut db = db();
    db.run(PEOPLE).unwrap();
    db.run("old(N) :- person(_, N, _, A), A > \"5\".").unwrap();
    for (src, want) in [
        (".change dog(a: int)", "no relation `dog` to change"),
        (".change person(id: int, name: text, phone: text?) key id", "`age` is missing: to lose it"),
        (".change person(id: int, name: text, phone: text?, age: text, x: int) key id", "`x` is new"),
        (".change person(id: int, n was nam: text, phone: text?, age: text) key id", "no column `nam`"),
        (".change person(id: int, name: text, phone: text?, age: text, x: int = 0) key id drop zip", "no column `zip` to drop"),
        (".change person(id: int, name: text, phone: text?, age: text, x: int = 0) key id drop age", "`age` is new"),
        (".change person(id: int, a was name: text, b was name: text, phone: text?, age: text) key id", "can't both be"),
        (".change person(id: int, name: text, phone: text, age: text) key id", "person.phone is null in some rows"),
        (".change person(id: int, name: text, phone: text?, age: text, x: int = \"a\") key id", "doesn't fit person.x"),
        (".change person(id: int, name: text, phone: text?, age: text, x: int = null) key id", "expected a value"),
        (".change person(id: int, name: int, phone: text?, age: text) key id", "person.name: `ann`, text, can't become"),
        (".change person(id: time, name: text, phone: text?, age: text) key id", "`time as unix`"),
        (".change person(id: int, name: text, phone: text?, age: time as unix) key id", "`as` is for ints"),
        (".change person(id: int, name: text, phone: text?, age: text) key id table \"t\"", "no table `t`"),
        // Rules read it.
        (".change person(id: int, name: text, age: text) key id drop phone", "the rules for `old` don't work"),
        (".change person(id: int, name: text, phone: text?, age: int) key id", "the rules for `old` don't work"),
        (".change person(id: int, phone: text?, name: text, age: text) key id", "by their places"),
        (".rel person(id: int) key id", "declared twice"),
    ] {
        fails(&mut db, src, want);
        clean(&db);
        assert_eq!(ask(&mut db, "?- old(N)."), ["bob"], "{src}");
        assert_eq!(ask(&mut db, "?- person(I, _, _, _), not person(id: I, phone: null)."),
            ["1"], "{src}");
    }
    // With other rules it goes.
    let src = format!("{NEW} old(N) :- person(full_name: N, age: A), A > 5.");
    db.run(&src).unwrap();
    assert_eq!(ask(&mut db, "?- old(N)."), ["ann", "bob"]);
}

#[test]
fn types_change_exactly() {
    for (old, new, facts, want) in [
        ("a: int", "a: text", "t(1). t(-2).", Ok(&["-2", "1"][..])),
        ("a: int", "a: bool", "t(1). t(0).", Ok(&["false", "true"])),
        ("a: int", "a: bool", "t(2).", Err("`2`")),
        (
            "a: int",
            "a: real",
            "t(9007199254740993).",
            Err("can't become"),
        ),
        ("a: real", "a: int", "t(2.0).", Ok(&["2"])),
        ("a: real", "a: int", "t(2.5).", Err("`2.5`")),
        (
            "a: int",
            "a: time as unix",
            "t(0). t(86400).",
            Ok(&["1970-01-01 00:00:00", "1970-01-02 00:00:00"]),
        ),
        (
            "a: int",
            "a: time as unix_ms",
            "t(1500).",
            Ok(&["1970-01-01 00:00:01.5"]),
        ),
        (
            "a: int",
            "a: time as unix",
            "t(9000000000000).",
            Err("can't become"),
        ),
        (
            "a: text",
            "a: date",
            "t(\"2026-12-23\").",
            Ok(&["2026-12-23"]),
        ),
        (
            "a: text",
            "a: date",
            "t(\"2026-02-30\").",
            Err("`2026-02-30`"),
        ),
        (
            "a: date",
            "a: time",
            "t(\"2026-12-23\").",
            Ok(&["2026-12-23 00:00:00"]),
        ),
        (
            "a: time",
            "a: date",
            "t(\"2026-12-23 10:00\").",
            Err("can't become"),
        ),
        (
            "a: date",
            "a: int",
            "t(\"2026-12-23\").",
            Err("can't become"),
        ),
        (
            "a: bytes",
            "a: uuid",
            "t(bytes(\"00\")).",
            Err("can't become"),
        ),
        // Two texts become one int, and a set has it once.
        ("a: text", "a: int", "t(\"1\"). t(\"01\").", Ok(&["1"])),
    ] {
        let mut db = db();
        db.run(&format!(".rel t({old}) {facts}")).unwrap();
        let src = format!(".change t({new})");
        match want {
            Ok(want) => {
                db.run(&src)
                    .unwrap_or_else(|e| panic!("{src} {facts}: {e}"));
                assert_eq!(ask(&mut db, "?- t(A)."), want, "{src}");
            }
            Err(want) => fails(&mut db, &src, want),
        }
        clean(&db);
    }
}

#[test]
fn keys_and_history() {
    let mut db = db();
    db.run(".rel o(k: int, a: text?) key k\no(1, null). o(2, \"3\").")
        .unwrap();
    db.run(".change o(k: int, a: int = 5) key k").unwrap();
    assert_eq!(ask(&mut db, "?- o(K, A)."), ["1|5", "2|3"]);
    db.run(".rel t(a: int, b: int, c: int) key a, b\nt(1, 1, 5). t(1, 2, 6). t(2, 1, 7).")
        .unwrap();
    fails(
        &mut db,
        ".change t(a: int, b: int, c: int) key a",
        "two rows with key a: 1",
    );
    db.run("delete t(1, 2, _).").unwrap();
    // Now only the past has two.
    fails(
        &mut db,
        ".change t(a: int, b: int, c: int) key a",
        "in the past",
    );
    db.run(".change t(a: int, b: int, c: int) key a, b no history drop history")
        .unwrap();
    db.run(".change t(a: int, b: int, c: int) key a").unwrap();
    fails(&mut db, "t(1, 3, 3).", "key");
    db.run("update t(a: 1, c: 8).").unwrap();
    assert_eq!(ask(&mut db, "?- t(A, B, C)."), ["1|1|8", "2|1|7"]);
    // Equal rows are one, with a key or without.
    db.run(".change t(b: int = 1) key b drop a, c").unwrap();
    assert_eq!(ask(&mut db, "?- t(B)."), ["1"]);
    // A value is for a new column, not for nulls that came later.
    db.run(".change o(k: int, a: int, z: int? = 7) key k")
        .unwrap();
    db.run("update o(k: 1, z: null).").unwrap();
    db.run(".change o(k: int, a: real, z: int? = 7) key k")
        .unwrap();
    assert_eq!(ask(&mut db, "?- o(K, A, 7)."), ["2|3.0"]);
    clean(&db);
    // Dropping what told rows apart leaves one, there since the first.
    db.run(".rel s(a: int, b: int)").unwrap();
    db.run("s(1, 1).").unwrap();
    let first = db.log().unwrap().last().unwrap().0;
    db.run("s(1, 2). s(2, 2).").unwrap();
    db.run("delete s(1, 1).").unwrap();
    db.run(".change s(a: int) drop b").unwrap();
    assert_eq!(ask(&mut db, "?- s(A)."), ["1", "2"]);
    assert_eq!(ask(&mut db, &format!("?- s(A) as of {first}.")), ["1"]);
    let both = first + 1;
    assert_eq!(ask(&mut db, &format!("?- s(A) as of {both}.")), ["1", "2"]);
    clean(&db);
}

/// References have the type of the key.
#[test]
fn a_key_with_another_type() {
    let mut db = db();
    db.run(PEOPLE).unwrap();
    db.run("reach(A, B) :- knows(A, B). reach(A, C) :- reach(A, B), knows(B, C).\n.store reach")
        .unwrap();
    assert_eq!(ask(&mut db, "?- reach(1, X)."), ["2"]);
    db.run(".change person(id: text, name: text, phone: text?, age: text) key id")
        .unwrap();
    clean(&db);
    assert_eq!(
        ask(&mut db, "?- reach(\"1\", X), person(id: X, name: N)."),
        ["2|bob"]
    );
    db.run("person(\"x\", eve, null, \"1\"). knows(\"2\", \"x\").")
        .unwrap();
    assert_eq!(ask(&mut db, "?- reach(\"1\", X)."), ["2", "x"]);
    assert_eq!(ask(&mut db, "?- knows(A, B) as of 1."), ["1|2", "2|2"]);
}

/// Searches, prepared programs, watchers, transactions and other openings.
#[test]
fn everything_else_notices() {
    let name = format!(
        "{}/mentat_change_{}.db",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let gone = || {
        for end in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{name}{end}"));
        }
    };
    gone();
    let open = || Db::open(TursoConn::open(&name).unwrap()).unwrap();
    let mut db = open();
    db.run(".rel doc(id: int, body: text, n: int) key id search body\ndoc(1, \"red fox\", 1). doc(2, \"blue fox\", 2).")
        .unwrap();
    let find = "?- doc(I, B, _), match(B, red).";
    assert_eq!(ask(&mut db, find), ["1|red fox"]);
    let mut kept = db.prepare("?- doc(id: I, n: 2).").unwrap();
    assert_eq!(
        show(&db.run_prepared(&mut kept, &[]).unwrap()[0].rows),
        ["2"]
    );
    let change =
        ".change doc(id: int, more: text = \"red\", body: text, n: int) key id search body, more";
    // Undone with its transaction.
    let mut tx = db.begin().unwrap();
    tx.run(change).unwrap();
    assert_eq!(
        tx.run("?- doc(I, M, B, _), match(M, red), match(B, blue).")
            .unwrap()[0]
            .rows
            .len(),
        1
    );
    tx.rollback();
    clean(&db);
    assert_eq!(ask(&mut db, find), ["1|red fox"]);
    assert_eq!(
        show(&db.run_prepared(&mut kept, &[]).unwrap()[0].rows),
        ["2"]
    );

    let (tell, told) = std::sync::mpsc::channel();
    db.watch(&["doc"], move |c| tell.send(c.clone()).unwrap())
        .unwrap();
    let mut tx = db.begin().unwrap();
    tx.run("doc(3, \"red hen\", 3).").unwrap();
    let e = tx.run(change).unwrap_err().to_string();
    assert!(e.contains("commit it first"), "{e}");
    tx.commit().unwrap();
    assert_eq!(told.try_iter().count(), 1);
    db.run(change).unwrap();
    assert_eq!(told.try_iter().count(), 0, "no rows were added or removed");
    assert_eq!(
        show(&db.run_prepared(&mut kept, &[]).unwrap()[0].rows),
        ["2"]
    );
    db.run("doc(4, a, \"red ant\", 2).").unwrap();
    assert_eq!(told.try_iter().count(), 1);
    drop(db);
    for _ in 0..2 {
        let mut db = open();
        assert_eq!(
            ask(&mut db, "?- doc(I, M, B, _), match(B, red)."),
            ["1|red|red fox", "3|red|red hen", "4|a|red ant"]
        );
        db.run(change).unwrap();
        clean(&db);
    }
    gone();
}

#[test]
fn existing_tables() {
    let mut db = db();
    db.conn()
        .execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY, at INT, n TEXT); INSERT INTO t VALUES (1, 60, 'a')")
        .unwrap();
    db.run(".rel t(id: int, at: int?) key id table \"t\"")
        .unwrap();
    // It has to say what is in the table, which stays.
    fails(
        &mut db,
        ".change t(id: int, at: int?, x: int?) key id table \"t\"",
        "x",
    );
    fails(
        &mut db,
        ".change t(id: int, m was at: int?) key id table \"t\"",
        "",
    );
    db.run(".change t(id: int, at: time? as unix, n: text?) key id table \"t\"")
        .unwrap();
    assert_eq!(ask(&mut db, "?- t(I, A, N)."), ["1|1970-01-01 00:01:00|a"]);
    db.run("t(2, \"1970-01-02\", b).").unwrap();
    let sql = "SELECT at FROM t WHERE id = 2";
    db.conn()
        .query(sql, &[], &mut |r| {
            assert_eq!(r.get_i64(0)?, 86_400);
            Ok(())
        })
        .unwrap();
    assert_eq!(
        db.run("?- t(id: 2, at: A).").unwrap()[0].rows,
        [[Value::Time(86_400_000_000)]]
    );
}

#[test]
fn a_relation_that_rules_compute() {
    let mut db = db();
    db.run(
        ".rel e(a: int, b: int)\n.rel far(a: int, n: int) key a merge min(n)\ne(1, 2). e(2, 3).",
    )
    .unwrap();
    db.run("far(1, 0). far(B, N + 1) :- far(A, N), e(A, B).")
        .unwrap_err();
    db.run("far(X, 0) :- X = 1. far(B, N + 1) :- far(A, N), e(A, B).\n.store far")
        .unwrap();
    assert_eq!(ask(&mut db, "?- far(X, N)."), ["1|0", "2|1", "3|2"]);
    db.run(".change far(a: int, n: int) key a merge max(n)")
        .unwrap();
    db.run(".change far(a: int, n: int) key a merge min(n)")
        .unwrap();
    db.run(".change far(a: int, n: real) key a merge min(n)\nfar(X, 0.5) :- X = 1. far(B, N + 1.0) :- far(A, N), e(A, B).")
        .unwrap();
    assert_eq!(ask(&mut db, "?- far(X, N)."), ["1|0.5", "2|1.5", "3|2.5"]);
    fails(
        &mut db,
        ".change far(a: int, n: real) key a",
        "can't be added or taken away",
    );
    clean(&db);
}

/// Freezing goes with the shape, and history can start later.
#[test]
fn frozen_and_history_later() {
    let mut db = db();
    db.run(".rel t(a: int) no history\nt(1).").unwrap();
    db.run(".change t(a: int, b: int = 0) frozen").unwrap();
    fails(&mut db, "t(2, 2).", "frozen");
    db.run(".change t(a: int, b: int)").unwrap();
    db.run("t(2, 2).").unwrap();
    let last = db.log().unwrap().last().unwrap().0;
    db.run("delete t(1, _).").unwrap();
    assert_eq!(
        ask(&mut db, &format!("?- t(A, B) as of {last}.")),
        ["1|0", "2|2"]
    );
    assert_eq!(ask(&mut db, "?- t(A, B)."), ["2|2"]);
    clean(&db);
}

/// New rules replace the old ones of all relations that the change can reach.
#[test]
fn new_rules_for_all_that_follows() {
    let mut db = db();
    db.run(
        ".rel t(id: int) key id\n.rel u(r: t)\n.rel best(k: int, v: int) key k merge min(v)\n\
         t(3). t(9). u(3). u(9).\n\
         a(X) :- t(X). b(X) :- a(X), X > 5. c(X) :- u(X), X > 5. best(X, 1) :- t(X).\n\
         other(X) :- X = 1.",
    )
    .unwrap();
    fails(
        &mut db,
        ".change t(id: text) key id\n.change best(k: text, v: int) key k merge min(v)\nc(X) :- u(X).",
        "the rules for `b` don't work",
    );
    db.run(
        ".change t(id: text) key id\n.change best(k: text, v: int) key k merge min(v)\n\
         a(X) :- t(X), X != \"3\". b(X) :- a(X), X > \"5\". c(X) :- u(X), X < \"5\".\n\
         best(X, 2) :- t(X). other(X) :- X = 2.",
    )
    .unwrap();
    assert_eq!(ask(&mut db, "?- a(X)."), ["9"]);
    assert_eq!(ask(&mut db, "?- b(X)."), ["9"]);
    assert_eq!(ask(&mut db, "?- c(X)."), ["3"]);
    assert_eq!(ask(&mut db, "?- best(X, N)."), ["3|2", "9|2"]);
    // The change has nothing to do with this one, so the rule is one more.
    assert_eq!(ask(&mut db, "?- other(X)."), ["1", "2"]);
}

#[test]
fn a_key_that_becomes_a_time() {
    let mut db = db();
    db.run(".rel t(id: int, up: t?) key id\n.rel u(r: t, n: int)\n.rel w(r: u)")
        .unwrap_err();
    db.run(".rel t(id: int, up: t?) key id\n.rel u(r: t) key r\n.rel w(r: u)\nt(60, null). t(120, 60). u(60). w(60).")
        .unwrap();
    db.run(".change t(id: time as unix, up: t?) key id")
        .unwrap();
    let one = "1970-01-01 00:01:00";
    assert_eq!(ask(&mut db, "?- u(X)."), [one]);
    assert_eq!(ask(&mut db, "?- w(X)."), [one]);
    assert_eq!(
        ask(&mut db, "?- t(X, Y)."),
        [format!("1970-01-01 00:02:00|{one}")]
    );
    clean(&db);
}

#[test]
fn a_change_can_not_be_prepared() {
    let mut db = db();
    db.run(".rel t(a: int)").unwrap();
    assert!(db.prepare(".change t(a: text)").is_err());
    assert!(db.explain(".change t(a: text)").is_err());
}

/// `no history` doesn't delete a past without being told to.
#[test]
fn the_past_goes_only_when_asked() {
    let mut db = db();
    // Only a first load: there is nothing to lose.
    db.run(".rel t(a: int)\nt(1).").unwrap();
    db.run(".change t(a: int) no history").unwrap();
    // A row that came later, and one that is gone.
    for (more, now) in [("t(2).", "2"), ("delete t(1).", "0")] {
        let mut db = self::db();
        db.run(".rel t(a: int)\nt(1).").unwrap();
        db.run(more).unwrap();
        fails(
            &mut db,
            ".change t(a: int) no history",
            "add `drop history`",
        );
        fails(
            &mut db,
            ".change t(a: int, b: int = 0) drop history",
            "goes with `no history`",
        );
        assert_eq!(ask(&mut db, "?- t(X) as of 1."), ["1"]);
        for _ in 0..2 {
            db.run(".change t(a: int) no history drop history").unwrap();
        }
        assert_eq!(ask(&mut db, "?- t(X).").len().to_string(), now);
        fails(&mut db, "?- t(X) as of 1.", "history");
        clean(&db);
    }
    // A column of that name comes first, and doesn't take the past with it.
    db.run(".rel h(a: int, history: int)\nh(1, 1).").unwrap();
    db.run("h(2, 2).").unwrap();
    fails(
        &mut db,
        ".change h(a: int) no history drop history",
        "another name",
    );
    db.run(".change h(a: int) drop history").unwrap();
    assert_eq!(ask(&mut db, "?- h(X)."), ["1", "2"]);
    db.run(".change h(a: int) no history drop history").unwrap();
    clean(&db);
}
