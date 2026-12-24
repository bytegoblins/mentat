// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Two connections to one database, each with a `Db`.

use mentat_datalog::{Db, Value};
use mentat_turso::TursoConn;
use sql_traits::conn::SqlConn;

use crate::show;

fn two(src: &str) -> [Db<TursoConn>; 2] {
    let mut one = Db::open(TursoConn::open(":memory:").unwrap()).unwrap();
    one.run(src).unwrap();
    let two = Db::open(one.conn().reconnect().unwrap()).unwrap();
    [one, two]
}

fn ask(db: &mut Db<TursoConn>, q: &str) -> Vec<String> {
    show(&db.run(q).unwrap()[0].rows)
}

#[test]
fn stored_results_follow_the_other_one() {
    let [mut a, mut b] = two(".rel t(id: int, k: int) key id t(1, 1).
         n(count()) :- t(_, _). big(I) :- t(I, K), K > 5. .store n .store big");
    let q = "?- n(N), not big(_).";
    assert_eq!(
        (ask(&mut a, q), ask(&mut b, q)),
        (vec!["1".into()], vec!["1".into()])
    );
    // Not brought up to date by the one that changes it.
    a.run("t(2, 9).").unwrap();
    assert_eq!(ask(&mut b, "?- n(N)."), ["2"]);
    assert_eq!(ask(&mut b, "?- big(I)."), ["2"]);
    // Both have changes the other doesn't know.
    b.run("t(3, 9).").unwrap();
    a.run("delete t(2, _).").unwrap();
    assert_eq!(ask(&mut a, "?- big(I)."), ["3"]);
    assert_eq!(ask(&mut b, "?- big(I)."), ["3"]);
    assert_eq!(ask(&mut b, "?- n(N)."), ["2"]);
    assert_eq!(ask(&mut a, "?- n(N)."), ["2"]);
}

#[test]
fn rules_and_relations_of_the_other_one() {
    let [mut a, mut b] = two(".rel t(id: int, k: int) key id t(1, 1).");
    let mut old = b.prepare("?- t(1, K).").unwrap();
    a.run(".rel u(x: int) u(7). r(X) :- u(X).").unwrap();
    assert_eq!(ask(&mut b, "?- r(X)."), ["7"]);
    b.run("r(X) :- t(_, X).").unwrap();
    assert_eq!(ask(&mut a, "?- r(X)."), ["1", "7"]);
    a.drop_rules("r").unwrap();
    assert!(b.run("?- r(X).").is_err());
    a.run(".change t(id: int, was: text?, k: int) key id")
        .unwrap();
    assert_eq!(ask(&mut b, "?- t(id: I, k: K)."), ["1|1"]);
    // The place of `k` is another one now.
    assert!(b.run_prepared(&mut old, &[]).is_err());
    let mut tx = b.begin().unwrap();
    tx.run("update t(id: 1, k: 5).").unwrap();
    tx.rollback();
    a.run("update t(id: 1, k: 6).").unwrap();
    assert_eq!(ask(&mut b, "?- t(id: 1, k: K)."), ["6"]);
}

#[test]
fn searches_find_texts_of_the_other_one() {
    let [mut a, mut b] = two(".rel d(id: int, t: text) key id search t d(1, \"red fox\").");
    let q = "?- d(I, T), match(T, \"red\").";
    let n = |db: &mut Db<TursoConn>| db.run(q).unwrap()[0].rows.len();
    assert_eq!((n(&mut a), n(&mut b)), (1, 1));
    a.run("d(2, \"red hen\").").unwrap();
    assert_eq!((n(&mut b), n(&mut a)), (2, 2));
    b.run("d(3, \"red ant\"). delete d(1, _).").unwrap();
    a.run("d(4, \"red bee\").").unwrap();
    assert_eq!((n(&mut b), n(&mut a)), (3, 3));
}

#[test]
fn history_of_both() {
    let [mut a, mut b] = two(".rel t(id: int, k: int) key id t(1, 1).");
    for i in 2..5 {
        a.run(&format!("update t(1, {i}).")).unwrap();
        b.run(&format!("t({i}, 0).")).unwrap();
    }
    let log = a.log().unwrap();
    assert_eq!(log, b.log().unwrap());
    assert_eq!(log.len(), 7);
    for db in [&mut a, &mut b] {
        assert_eq!(ask(db, "?- t(1, K) as of 3."), ["2"]);
        assert_eq!(ask(db, "?- t(I, K) as of 4."), ["1|3", "2|0"]);
    }
}

/// Triggers tell us what others write to the file while we don't have it open, and
/// while we do. So what we noted about the rows is right after reopening.
#[test]
fn writes_of_others() {
    let file = std::env::temp_dir().join(format!("dl-seal-{}.db", std::process::id()));
    let path = file.to_str().unwrap();
    let open = || Db::open(TursoConn::open(path).unwrap()).unwrap();
    let total = |db: &mut Db<TursoConn>| show(&db.run("?- all(N, S).").unwrap()[0].rows);
    let found = |db: &mut Db<TursoConn>| {
        let q = "?- d(id: I, t: T), match(T, \"red\").";
        db.run(q).unwrap()[0].rows.len()
    };
    let triggers = |conn: &TursoConn| {
        let mut n = 0;
        let sql = "SELECT count(*) FROM sqlite_schema WHERE type = 'trigger'";
        conn.query(sql, &[], &mut |r| {
            n = r.get_i64(0)?;
            Ok(())
        })
        .unwrap();
        n
    };
    let raw = |sql: &str| {
        let conn = TursoConn::open(path).unwrap();
        conn.execute_batch(sql).unwrap();
    };
    raw("CREATE TABLE d(id INTEGER PRIMARY KEY, t TEXT); INSERT INTO d VALUES (1, 'red fox')");
    let mut db = open();
    db.run(
        ".rel d(id: int, t: text?) key id table \"d\" frozen search t
         .rel n(id: int, v: int) key id .rel other(a: int)
         all(count(), sum(V)) :- n(v: V). .store all
         n(1, 10). n(2, 20). other(1).",
    )
    .unwrap();
    assert_eq!((total(&mut db), found(&mut db)), (vec!["2|30".into()], 1));
    // Three for each table that something depends on.
    assert_eq!(triggers(db.conn()), 6);
    drop(db);
    // Our own changes: a few, some undone, and many.
    let mut db = open();
    assert_eq!(total(&mut db), ["2|30"]);
    assert_eq!(db.store_counts(), (0, 0));
    db.run("n(3, 5). update n(id: 1, v: 11).").unwrap();
    assert_eq!(total(&mut db), ["3|36"]);
    assert_eq!(db.store_counts(), (1, 0));
    db.begin().unwrap().run("n(4, 4).").unwrap();
    db.insert("n", (10..5000).map(|i| vec![Value::Int(i), Value::Int(1)]))
        .unwrap();
    assert_eq!(triggers(db.conn()), 6);
    // So many that it is made again.
    assert_eq!(total(&mut db), ["4993|5026"]);
    drop(db);
    let mut db = open();
    assert_eq!(total(&mut db), ["4993|5026"]);
    assert_eq!(db.store_counts(), (0, 0));
    drop(db);
    // As many rows as before, but others.
    raw("UPDATE n SET v = 21 WHERE id = 2; UPDATE d SET t = 'blue fox' WHERE id = 1");
    let mut db = open();
    assert_eq!(
        (total(&mut db), found(&mut db)),
        (vec!["4993|5027".into()], 0)
    );
    drop(db);
    // As the first thing after it, a change of ours.
    raw("UPDATE n SET v = 22 WHERE id = 2");
    let mut db = open();
    db.run("n(5, 2).").unwrap();
    assert_eq!(total(&mut db), ["4994|5030"]);
    drop(db);
    // Without the triggers.
    raw("DROP TRIGGER _dl_seal_update_n; UPDATE n SET v = 23 WHERE id = 2");
    let mut db = open();
    assert_eq!(total(&mut db), ["4994|5031"]);
    assert_eq!(triggers(db.conn()), 6);
    // Another connection, and ours, while the file is open.
    let other = db.conn().reconnect().unwrap();
    other
        .execute_batch("UPDATE n SET v = 24 WHERE id = 2")
        .unwrap();
    assert_eq!(total(&mut db), ["4994|5032"]);
    db.conn()
        .execute_batch("UPDATE n SET v = 25 WHERE id = 2")
        .unwrap();
    assert_eq!(total(&mut db), ["4994|5033"]);
    // Who takes a trigger away first.
    other
        .execute_batch("DROP TRIGGER _dl_seal_update_n; UPDATE n SET v = 27 WHERE id = 2")
        .unwrap();
    assert_eq!(total(&mut db), ["4994|5035"]);
    assert_eq!(triggers(db.conn()), 6);
    // Also between changes of ours.
    let mut tx = db.begin().unwrap();
    tx.run("n(6, 1).").unwrap();
    tx.conn()
        .execute_batch("UPDATE n SET v = 26 WHERE id = 2")
        .unwrap();
    tx.commit().unwrap();
    assert_eq!(total(&mut db), ["4995|5035"]);
    // Nothing depends on the rows any more.
    db.drop_rules("all").unwrap();
    db.run("n(7, 1).").unwrap();
    assert_eq!(triggers(db.conn()), 3);
    drop(db);
    for end in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{path}{end}"));
    }
}

/// Each call looks at the declarations of now, not at those from before the other
/// one's transaction.
#[test]
fn declarations_of_the_other_one() {
    let conn = TursoConn::open(":memory:").unwrap();
    let mut a = Db::open(conn.reconnect().unwrap()).unwrap();
    let mut b = Db::open(conn).unwrap();
    let row = |v: &[i64]| vec![v.iter().map(|n| Value::Int(*n)).collect::<Vec<_>>()];
    a.run(".rel t(a: int, b: int)").unwrap();
    b.insert("t", row(&[1, 2])).unwrap();
    b.run(".change t(b: int, a: int)").unwrap();
    // The first column is another one now.
    a.insert("t", row(&[4, 3])).unwrap();
    let all = |db: &mut Db<TursoConn>| show(&db.run("?- t(a: A, b: B).").unwrap()[0].rows);
    assert_eq!(all(&mut b), ["1|2", "3|4"]);
    a.run(".rel t(b: int, a: int) frozen").unwrap();
    let e = b.insert("t", row(&[5, 5])).unwrap_err().to_string();
    assert!(e.contains("frozen"), "{e}");
    a.run(".rel u(a: int)").unwrap();
    b.watch(&["u"], |_| {}).unwrap();
    a.run(".rel v(a: int) low(X) :- v(X), X < 3.").unwrap();
    b.prepare("?- low(X).").unwrap();
    a.run(".rel w(a: int)").unwrap();
    b.explain("?- w(X).").unwrap();
    a.run(".rel z(a: int)").unwrap();
    assert!(!b.propose().unwrap().contains("rel z("));
    a.run(".rel z2(a: int)").unwrap();
    b.analyze().unwrap();
    b.run("?- z2(X).").unwrap();
}

/// SQL in the middle of a transaction, whose own writes the triggers ignore.
#[test]
fn sql_inside_a_transaction() {
    let [mut a, _] = two(".rel t(id: int, k: int) key id
         all(sum(K)) :- t(_, K). .store all t(1, 1). t(2, 2).");
    let q = "?- all(S).";
    assert_eq!(ask(&mut a, q), ["3"]);
    let mut tx = a.begin().unwrap();
    tx.run("t(3, 3).").unwrap();
    assert_eq!(show(&tx.run(q).unwrap()[0].rows), ["6"]);
    let add = |tx: &Db<TursoConn>| {
        let sql = "UPDATE t SET k = k + 1 WHERE id = 1";
        tx.conn().execute_batch(sql).unwrap();
    };
    add(&tx);
    assert_eq!(show(&tx.run(q).unwrap()[0].rows), ["7"]);
    // Noticed by something that is undone.
    add(&tx);
    assert!(tx.run("t(4, 4). ?- all(S). t(1, 5).").is_err());
    assert_eq!(show(&tx.run(q).unwrap()[0].rows), ["8"]);
    tx.commit().unwrap();
    assert_eq!(ask(&mut a, q), ["8"]);
}

/// Nothing depends on a table for a while, so its triggers go away.
#[test]
fn stored_again() {
    let [mut a, b] = two(".rel t(id: int, k: int) key id t(1, 1). t(2, 2).");
    let rule = "all(sum(K)) :- t(_, K). .store all ?- all(S).";
    assert_eq!(ask(&mut a, rule), ["3"]);
    a.drop_rules("all").unwrap();
    a.run("t(3, 3).").unwrap();
    let sql = "UPDATE t SET k = 5 WHERE id = 1";
    b.conn().execute_batch(sql).unwrap();
    assert_eq!(ask(&mut a, rule), ["10"]);
    b.conn()
        .execute_batch("UPDATE t SET k = 6 WHERE id = 1")
        .unwrap();
    assert_eq!(ask(&mut a, "?- all(S)."), ["11"]);
}

/// Only the first of them writes down what it found.
#[test]
fn questions_write_nothing() {
    let [mut a, mut b] = two(
        ".rel t(id: int, k: int) key id .rel d(id: int, w: text) search w
         n(count()) :- t(_, _). .store n t(1, 1). d(1, \"red\").",
    );
    let q = "?- n(N), d(I, W), match(W, \"red\").";
    let state = |db: &Db<TursoConn>| {
        let mut found = Vec::new();
        for sql in ["SELECT n FROM _dl_version", "PRAGMA schema_version"] {
            db.conn()
                .query(sql, &[], &mut |r| {
                    found.push(r.get_i64(0)?);
                    Ok(())
                })
                .unwrap();
        }
        found
    };
    assert_eq!(ask(&mut a, q).len(), 1);
    let before = state(&a);
    for _ in 0..3 {
        assert_eq!((ask(&mut b, q).len(), ask(&mut a, q).len()), (1, 1));
        let mut new = Db::open(a.conn().reconnect().unwrap()).unwrap();
        assert_eq!(ask(&mut new, q).len(), 1);
    }
    assert_eq!(state(&a), before);
}

/// SQL as the last thing in a transaction that first makes a result, so there are no
/// triggers yet.
#[test]
fn sql_before_the_first_seal() {
    let [mut a, _] = two(".rel t(id: int, k: int) key id t(1, 1).
         .rel d(id: int, w: text) key id search w d(1, \"red\").
         all(sum(K)) :- t(_, K). .store all");
    let found = "?- d(id: I, w: W), match(W, \"red\").";
    let mut tx = a.begin().unwrap();
    assert_eq!(show(&tx.run("?- all(S).").unwrap()[0].rows), ["1"]);
    assert_eq!(tx.run(found).unwrap()[0].rows.len(), 1);
    let sql = "UPDATE t SET k = 9 WHERE id = 1; UPDATE d SET w = 'hen' WHERE id = 1";
    tx.conn().execute_batch(sql).unwrap();
    tx.commit().unwrap();
    assert_eq!(ask(&mut a, "?- all(S)."), ["9"]);
    assert_eq!(a.run(found).unwrap()[0].rows.len(), 0);
}

/// From tools/datalog-alloy/trust.als (`KeptWhenWritten`): the hash in the file is right for
/// the rows before our own transaction, but not in the middle of it.
#[test]
fn a_kept_hash_is_not_for_rows_of_our_own() {
    let mut db = crate::db();
    db.run(".rel t(id: int, v: real) key id t(1, 10.0). n(sum(V)) :- t(_, V). .store n ?- n(X).")
        .unwrap();
    // A sum of reals can't follow. So the file has the hash of these rows, but `n` is from
    // the ones before.
    db.run("update t(1, 20.0).").unwrap();
    let mut other = Db::open(db.conn().reconnect().unwrap()).unwrap();
    assert_eq!(ask(&mut other, "update t(1, 30.0). ?- n(X)."), ["30.0"]);
    // If `n` were noted as made from those with 20, it would be taken for right.
    let sql = "UPDATE t SET v = 20.0 WHERE id = 1";
    db.conn().execute_batch(sql).unwrap();
    for db in [&mut db, &mut other] {
        assert_eq!(ask(db, "?- n(X)."), ["20.0"]);
    }
}
