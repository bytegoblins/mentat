// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Transactions of several calls, trying things out, watching, and prepared
//! programs.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::{channel, Receiver};

use mentat_datalog::{Changes, Db, Error, Value};
use mentat_turso::TursoConn;
use sql_traits::conn::SqlConn;

use crate::{db, show};

type Database = Db<TursoConn>;

const STOCK: &str = ".rel item(id: int, name: text, n: int) key id
    item(1, tea, 5). item(2, pot, 1). item(3, cup, 0).
    low(X) :- item(name: X, n: N), N < 2.";

fn with(setup: &str) -> Database {
    let mut db = db();
    db.run(setup).unwrap();
    db
}

fn ask(db: &mut Database, query: &str) -> Vec<String> {
    show(&db.run(query).unwrap()[0].rows)
}

#[test]
fn several_calls_are_one_transaction() {
    let mut db = with(STOCK);
    let mut tx = db.begin().unwrap();
    let found = tx.run("?- item(id: 1, n: N).").unwrap();
    let Value::Int(n) = found[0].rows[0][0] else {
        panic!("{found:?}")
    };
    tx.run_with("update item(id: 1, n: $n).", &[("n", Value::Int(n - 4))])
        .unwrap();
    tx.insert("item", [vec![4.into(), "jug".into(), 9.into()]])
        .unwrap();
    // It sees its own changes, but `as of` only what is committed.
    let now = tx.run("?- item(I, _, N). ?- item(I, _, N) as of 1.");
    let now = now.unwrap();
    assert_eq!(show(&now[0].rows), ["1|1", "2|1", "3|0", "4|9"]);
    assert_eq!(show(&now[1].rows), ["1|5", "2|1", "3|0"]);
    assert_eq!(tx.log().unwrap().len(), 1);
    assert!(tx.explain("?- low(X).").unwrap().contains("item"));
    assert_eq!(tx.commit().unwrap(), Some(2));
    assert_eq!(db.log().unwrap().len(), 2);
    assert_eq!(ask(&mut db, "?- low(X)."), ["cup", "pot", "tea"]);

    // Nothing changed, so there is no number.
    let mut tx = db.begin().unwrap();
    tx.run("?- low(X).").unwrap();
    assert_eq!(tx.commit().unwrap(), None);
    assert_eq!(db.log().unwrap().len(), 2);
}

#[test]
fn undone_unless_committed() {
    let mut db = with(STOCK);
    let change = ".rel gone(a: int) gone(1). few(X) :- low(X). delete item(id: 1).";
    db.begin().unwrap().run(change).unwrap();
    let mut tx = db.begin().unwrap();
    tx.run(change).unwrap();
    tx.drop_rules("low").unwrap_err();
    tx.drop_rules("few").unwrap();
    tx.drop_rules("low").unwrap();
    tx.rollback();
    assert_eq!(ask(&mut db, "?- low(X)."), ["cup", "pot"]);
    assert_eq!(ask(&mut db, "?- item(id: 1)."), [""]);
    for q in ["?- gone(X).", "?- few(X)."] {
        let e = db.run(q).unwrap_err();
        assert!(e.message.contains("unknown relation"), "{e}");
    }
    assert_eq!(db.log().unwrap().len(), 1);
    // The name is free again.
    db.run(".rel gone(b: text) gone(x).").unwrap();
    assert_eq!(ask(&mut db, "?- gone(X)."), ["x"]);
}

#[test]
fn a_failed_call_undoes_only_itself() {
    let mut db = with(STOCK);
    let mut tx = db.begin().unwrap();
    tx.run("item(4, jug, 1).").unwrap();
    for (bad, why) in [
        (
            ".rel r(a: int) r(1). item(5, a, 1). item(1, b, 1).",
            "different row",
        ),
        ("item(6, c, 1). ?- nosuch(X).", "unknown relation"),
        // This stops with temporary tables half filled.
        (
            ".rel big(n: int) big(9223372036854775800).
             up(X) :- big(X). up(Y) :- up(X), Y = X + 1. ?- up(X).",
            "too large",
        ),
    ] {
        let e = tx.run(bad).unwrap_err();
        assert!(e.message.contains(why), "{e}");
        let now = tx.run("?- item(X, _, _). ?- low(jug).").unwrap();
        assert_eq!(show(&now[0].rows), ["1", "2", "3", "4"]);
        assert_eq!(now[1].rows.len(), 1);
    }
    // Refused at first, then answered without starting from the caller's value.
    let facts = ".rel g(a: int, b: int, w: int)
        g(1, 4, 2). g(4, 9, 9223372036854775807). g(0, 7, 1).
        .rel d(a: int, b: int, c: int) key a, b merge max(c)
        d(0, 0, 0) :- g(_, _, _). d(I, K, M - L) :- d(J, K, M), g(I, J, L).";
    tx.run(facts).unwrap();
    assert!(tx.run("?- d(1, _, _).").unwrap()[0].rows.is_empty());
    let mut one = tx.prepare("?- d($a, _, C).").unwrap();
    assert!(tx.run_prepared(&mut one, &[("a", 1.into())]).unwrap()[0]
        .rows
        .is_empty());
    tx.commit().unwrap();
    assert_eq!(ask(&mut db, "?- item(X, _, _)."), ["1", "2", "3", "4"]);
    let ok = db.run_prepared(&mut one, &[("a", 0.into())]).unwrap();
    assert_eq!(show(&ok[0].rows), ["0"]);
}

/// One transaction may load a frozen relation in several calls.
#[test]
fn frozen_until_the_end_of_the_first_load() {
    let mut db = with(".rel road(a: int, b: int) frozen .store road+");
    let mut tx = db.begin().unwrap();
    tx.run("road(1, 2).").unwrap();
    tx.run("road(2, 3).").unwrap();
    assert_eq!(tx.run("?- road+(1, X).").unwrap()[0].rows.len(), 2);
    tx.commit().unwrap();
    let mut tx = db.begin().unwrap();
    let e = tx.run("road(3, 4).").unwrap_err();
    assert!(e.message.contains("is frozen"), "{e}");
    tx.commit().unwrap();
    assert_eq!(ask(&mut db, "?- road+(1, X)."), ["2", "3"]);
}

#[test]
fn trying_things_out() {
    let mut db = with(STOCK);
    let try_it = "update item(id: 1, n: 0). ?- low(X).";
    let found = db.what_if(|tx| tx.run(try_it)).unwrap();
    assert_eq!(show(&found[0].rows), ["cup", "pot", "tea"]);
    assert_eq!(ask(&mut db, "?- low(X)."), ["cup", "pot"]);

    // Inside a transaction, only its own part is undone.
    let mut tx = db.begin().unwrap();
    tx.run("delete item(id: 2).").unwrap();
    let found = tx
        .what_if(|tx| {
            tx.run("delete item(id: 3).")?;
            tx.what_if(|tx| tx.run("delete item(id: 1)."))?;
            tx.run("?- item(X, _, _).")
        })
        .unwrap();
    assert_eq!(show(&found[0].rows), ["1"]);
    let e = tx.what_if(|tx| tx.run("?- nosuch(X).")).unwrap_err();
    assert!(e.message.contains("unknown relation"), "{e}");
    tx.commit().unwrap();
    assert_eq!(ask(&mut db, "?- item(X, _, _)."), ["1", "3"]);
}

/// A stored result that is first needed in a transaction goes with it.
#[test]
fn stored_results_in_undone_transactions() {
    let mut db = with(
        ".rel road(a: int, b: int) frozen road(1, 2). road(2, 3).
         .store road+",
    );
    let q = "?- road+(1, X).";
    let mut all = db.prepare(q).unwrap();
    for _ in 0..2 {
        let found = db.what_if(|tx| tx.run_prepared(&mut all, &[])).unwrap();
        assert_eq!(show(&found[0].rows), ["2", "3"]);
    }
    assert_eq!(ask(&mut db, q), ["2", "3"]);
    let found = db.run_prepared(&mut all, &[]).unwrap();
    assert_eq!(show(&found[0].rows), ["2", "3"]);
}

/// A panic in the caller's code leaves no transaction open.
#[test]
fn panics_undo_too() {
    let mut db = with(STOCK);
    let rows = (4..9).map(|i: i64| -> Vec<Value> {
        assert!(i < 6, "enough");
        vec![i.into(), "x".into(), 0.into()]
    });
    let inserted = catch_unwind(AssertUnwindSafe(|| db.insert("item", rows)));
    assert!(inserted.is_err());
    let tried = catch_unwind(AssertUnwindSafe(|| {
        db.what_if(|tx| -> Result<(), Error> {
            tx.run("delete item(id: 1).")?;
            panic!("enough")
        })
    }));
    assert!(tried.is_err());
    db.run("item(4, jug, 1).").unwrap();
    assert_eq!(ask(&mut db, "?- item(X, _, _)."), ["1", "2", "3", "4"]);
    // It is really committed.
    assert!(db.conn().execute_batch("COMMIT").is_err());
}

fn watched(db: &mut Database, relations: &[&str]) -> Receiver<Changes> {
    let (tell, told) = channel();
    db.watch(relations, move |c| tell.send(c.clone()).unwrap())
        .unwrap();
    told
}

/// The number, then `name +added -removed` of each relation.
fn news(told: &Receiver<Changes>) -> Vec<String> {
    told.try_iter()
        .map(|c| {
            let mut out = format!("{:?}:", c.tx);
            for r in &c.relations {
                out += &format!(" {}", r.relation);
                show(&r.added).iter().for_each(|x| out += &format!(" +{x}"));
                show(&r.removed)
                    .iter()
                    .for_each(|x| out += &format!(" -{x}"));
            }
            out
        })
        .collect()
}

#[test]
fn watching() {
    let mut db = with(STOCK);
    db.run(".rel seen(url: text, new: bool?) key url no history")
        .unwrap();
    let told = watched(&mut db, &["item", "seen"]);
    let other = watched(&mut db, &["seen"]);
    let mut check = |program: &str, want: &[&str]| {
        db.run(program).unwrap();
        assert_eq!(news(&told), want, "{program}");
    };
    check("?- item(X, _, _).", &[]);
    check("item(1, tea, 5).", &[]);
    check("item(4, jug, 7).", &["Some(2): item +4|jug|7"]);
    check("update item(id: 4, n: 7).", &[]);
    check(
        "update item(id: 4, n: 8).",
        &["Some(3): item +4|jug|8 -4|jug|7"],
    );
    check(
        "update item(id: I, n: M) :- item(id: I, n: N), N < 2, M = N + 1.",
        &["Some(4): item +2|pot|2 +3|cup|1 -2|pot|1 -3|cup|0"],
    );
    check(
        "delete item(id: 3). seen(a, null). seen(b, true).",
        &["Some(5): item -3|cup|1 seen +a|null +b|true"],
    );
    check("delete seen(url: a).", &["None: seen -a|null"]);
    // The steps in between don't count.
    check(
        "item(5, x, 1). update item(id: 5, n: 2). update item(id: 5, n: 3).",
        &["Some(6): item +5|x|3"],
    );
    check("delete item(id: 5). item(5, x, 3).", &[]);
    assert_eq!(
        news(&other),
        ["Some(5): seen +a|null +b|true", "None: seen -a|null"]
    );

    // One message for a transaction, and none for what was undone.
    let mut tx = db.begin().unwrap();
    tx.run("delete item(id: 4).").unwrap();
    tx.run("item(6, y, 1). ?- nosuch(X).").unwrap_err();
    tx.what_if(|tx| tx.run("delete item(id: 1).")).unwrap();
    tx.insert("seen", [vec!["c".into(), Value::Null]]).unwrap();
    assert!(news(&told).is_empty());
    tx.commit().unwrap();
    let want = ["Some(8): item -4|jug|8 seen +c|null"];
    assert_eq!(news(&told), want);
    db.what_if(|tx| tx.run("delete item(_, _, _).")).unwrap();
    assert!(news(&told).is_empty());

    for (name, why) in [
        ("low", "comes from rules"),
        ("nosuch", "unknown relation"),
        ("item+", "unknown relation"),
    ] {
        let e = db.watch(&["item", name], |_| {}).unwrap_err();
        assert!(e.message.contains(why), "{e}");
    }
    assert!(db.watch(&[], |_| {}).is_err());
    let (tell, told) = channel();
    let id = db
        .watch(&["item"], move |_| tell.send(()).unwrap())
        .unwrap();
    assert!(db.unwatch(id));
    assert!(!db.unwatch(id));
    db.run("delete item(id: 1).").unwrap();
    assert_eq!(told.try_iter().count(), 0);
}

/// A fact that a table has twice counts once.
#[test]
fn sums_over_repeated_rows() {
    let conn = TursoConn::open(":memory:").unwrap();
    conn.execute_batch(
        "CREATE TABLE t (a INT, b INT);
         INSERT INTO t VALUES (1, 2), (1, 2), (1, 2), (2, 5), (3, NULL);",
    )
    .unwrap();
    let mut db = Db::open(conn).unwrap();
    let q = ".rel t(a: int, b: int?) table \"t\"
             s(sum(B), avg(B), count()) :- t(b: B). ?- s(S, A, N).
             m(avg(B)) :- t(b: B). ?- m(A).";
    let found = db.run(q).unwrap();
    let all = [Value::Int(7), Value::Real(3.5), Value::Int(2)];
    assert_eq!(found[0].rows, [all]);
    assert_eq!(found[1].rows, [[Value::Real(3.5)]]);
}

/// Tables without a key can have a fact twice, and names like our own.
#[test]
fn watching_existing_tables() {
    let conn = TursoConn::open(":memory:").unwrap();
    conn.execute_batch(
        "CREATE TABLE t (a INT, b TEXT);
         INSERT INTO t VALUES (1, 'x'), (1, 'x'), (2, 'y');
         CREATE TABLE odd (id TEXT PRIMARY KEY, v0 NUMERIC, v1 INT);
         INSERT INTO odd VALUES ('p', 1, 2), ('q', 2, 3);",
    )
    .unwrap();
    let mut db = Db::open(conn).unwrap();
    db.run(
        ".rel t(a: int, b: text) table \"t\"
         .rel odd(id: text, v0: real, v1: int) key id table \"odd\"",
    )
    .unwrap();
    let told = watched(&mut db, &["t", "odd"]);
    db.run("delete t(1, x).").unwrap();
    assert_eq!(news(&told), ["None: t -1|x"]);
    db.run("t(1, x). t(1, x).").unwrap();
    assert_eq!(news(&told), ["None: t +1|x"]);
    db.conn()
        .execute_batch("INSERT INTO t VALUES (1, 'x')")
        .unwrap();
    db.run("delete t(1, _). t(1, x). t(3, z).").unwrap();
    assert_eq!(news(&told), ["None: t +3|z"]);
    db.run("update odd(id: I, v0: W, v1: 7) :- odd(id: I, v0: V), W = V + 0.5.")
        .unwrap();
    assert_eq!(
        news(&told),
        ["None: odd +p|1.5|7 +q|2.5|7 -p|1.0|2 -q|2.0|3"]
    );
    db.run("update odd(id: p, v0: 3.0).").unwrap();
    assert_eq!(news(&told), ["None: odd +p|3.0|7 -p|1.5|7"]);
}

#[test]
fn prepared_programs() {
    let mut db = with(STOCK);
    let mut run = db
        .prepare(
            "item($i, $name, 0). update item(id: $i, n: $n). delete item(id: J) :- J = $i - 1.
             ?- item(X, _, _). ?- low(X). ?- item(X, _, _) as of $at.",
        )
        .unwrap();
    let mut go = |i: i64, name: &str, n: i64| {
        let params = [
            ("i", i.into()),
            ("name", name.into()),
            ("n", n.into()),
            ("at", 1.into()),
        ];
        let out = db.run_prepared(&mut run, &params).unwrap();
        assert_eq!(show(&out[2].rows), ["1", "2", "3"]);
        [show(&out[0].rows), show(&out[1].rows)]
    };
    assert_eq!(
        go(10, "a", 1),
        [vec!["1", "10", "2", "3"], vec!["a", "cup", "pot"]]
    );
    assert_eq!(
        go(11, "b", 9),
        [vec!["1", "11", "2", "3"], vec!["cup", "pot"]]
    );

    // What is wrong with the program shows at once, or when it runs.
    for (src, why) in [
        ("?- nosuch(X).", "unknown relation"),
        ("low(tea).", "comes from rules"),
        ("item(1, tea).", "3 columns"),
        ("item(1, tea, X).", "can't contain a variable"),
        ("?- item(X, X, _).", "X"),
        (".rel a(b: int)", "can't hold declarations or rules"),
        ("a(X) :- low(X).", "can't hold declarations or rules"),
        (".store low", "can't hold declarations or rules"),
        ("?- item(X", "expected"),
    ] {
        let e = db.prepare(src).err().unwrap();
        assert!(e.message.contains(why), "{src}: {e}");
    }
    let mut q = db.prepare("?- item(id: $i, name: X).").unwrap();
    for (params, why) in [
        (vec![], "no value was given for `$i`"),
        (vec![("i", "a".into())], "must be int"),
        (vec![("i", 1.into()), ("j", 1.into())], "no parameter `$j`"),
    ] {
        let e = db.run_prepared(&mut q, &params).unwrap_err();
        assert!(e.message.contains(why), "{e}");
    }
    let found = db.run_prepared(&mut q, &[("i", 1.into())]).unwrap();
    assert_eq!(show(&found[0].rows), ["tea"]);
    // Another database is just another set of declarations.
    let mut other = with(".rel item(name: text, id: int) item(mug, 1).");
    let found = other.run_prepared(&mut q, &[("i", 1.into())]).unwrap();
    assert_eq!(show(&found[0].rows), ["mug"]);
}

#[test]
fn prepared_programs_follow_the_rules() {
    let mut db = with(STOCK);
    let mut q = db.prepare("?- low(X).").unwrap();
    let mut low = |db: &mut Database| show(&db.run_prepared(&mut q, &[]).unwrap()[0].rows);
    assert_eq!(low(&mut db), ["cup", "pot"]);
    // A rule that was undone, then another, with as many changes.
    db.what_if(|tx| {
        tx.run("low(X) :- item(_, X, 5).")?;
        let found = tx.run("?- low(X).")?;
        assert_eq!(found[0].rows.len(), 3);
        Ok(())
    })
    .unwrap();
    assert_eq!(low(&mut db), ["cup", "pot"]);
    let mut again = db.prepare("?- low(X).").unwrap();
    db.what_if(|tx| {
        tx.run("low(any) :- item(_, X, 5).")?;
        let found = tx.run_prepared(&mut again, &[])?;
        assert_eq!(show(&found[0].rows), ["any", "cup", "pot"]);
        Ok(())
    })
    .unwrap();
    db.run("low(other) :- item(_, X, 5).").unwrap();
    let found = db.run_prepared(&mut again, &[]).unwrap();
    assert_eq!(show(&found[0].rows), ["cup", "other", "pot"]);
    assert_eq!(low(&mut db), ["cup", "other", "pot"]);
    db.drop_rules("low").unwrap();
    let e = db.run_prepared(&mut again, &[]).unwrap_err();
    assert!(e.message.contains("unknown relation"), "{e}");
    db.run("low(back) :- item(_, X, 5).").unwrap();
    let found = db.run_prepared(&mut again, &[]).unwrap();
    assert_eq!(show(&found[0].rows), ["back"]);
}

#[test]
fn can_go_to_another_thread() {
    fn sends<T: Send>() {}
    sends::<Database>();
    sends::<mentat_datalog::Prepared>();
}

#[test]
fn others_cannot_write_during_a_transaction() {
    let mut db = with(STOCK);
    let mut other = Db::open(db.conn().reconnect().unwrap()).unwrap();
    // Before the first write, too.
    let tx = db.begin().unwrap();
    other.run("delete item(id: 1).").unwrap_err();
    tx.commit().unwrap();
    other.run("delete item(id: 1).").unwrap();
    assert_eq!(ask(&mut db, "?- item(X, _, _)."), ["2", "3"]);
}

/// The connection keeps statements, and `as of` puts a table in front of `t`.
#[test]
fn the_same_query_now_and_then() {
    let mut db = db();
    db.run(".rel t(id: int, a: text) key id  t(1, old).")
        .unwrap();
    db.run("update t(id: 1, a: new).").unwrap();
    let (mut now, mut then) = (
        db.prepare("?- t(id: 1, a: A).").unwrap(),
        db.prepare("?- t(id: 1, a: A) as of 1.").unwrap(),
    );
    for _ in 0..3 {
        assert_eq!(
            show(&db.run_prepared(&mut now, &[]).unwrap()[0].rows),
            ["new"]
        );
        assert_eq!(
            show(&db.run_prepared(&mut then, &[]).unwrap()[0].rows),
            ["old"]
        );
    }
}
