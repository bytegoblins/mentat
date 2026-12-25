// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Tables, triggers and failures that could make an answer wrong without anyone noticing.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use mentat_datalog::{Db, Error, Value};
use mentat_turso_conn::TursoConn;
use sql_traits::conn::{Dialect, SqlConn, SqlError, SqlRow, SqlValue};

use super::{db, show};

fn ask<C: SqlConn>(db: &mut Db<C>, q: &str) -> Vec<String> {
    show(&db.run(q).unwrap().pop().unwrap().rows)
}

fn sql<C: SqlConn>(db: &Db<C>, sql: &str) {
    db.conn().execute_batch(sql).unwrap();
}

fn message<T>(r: Result<T, Error>) -> String {
    r.err().unwrap().message
}

/// All rows have the same value in it, so whoever takes it for the rows' identity
/// changes all of them.
#[test]
fn a_column_named_rowid() {
    let make = || {
        let mut db = db();
        db.run(
            ".rel t(key: int, rowid: int, val: int) key key
             t(1, 2, 10). t(2, 2, 20). t(3, 2, 30).
             n(sum(V)) :- t(_, _, V). .store n ?- n(X).",
        )
        .unwrap();
        db
    };
    for (what, rows, sum) in [
        ("t[1].val := 42.", vec!["1|42", "2|20", "3|30"], "92"),
        (
            "t[K].val := V + 1 :- t(K, _, V), K < 3.",
            vec!["1|11", "2|21", "3|30"],
            "62",
        ),
        ("-t(1, _, _).", vec!["2|20", "3|30"], "50"),
        ("-t(K, _, V) :- t(K, _, V), V < 25.", vec!["3|30"], "30"),
    ] {
        let mut db = make();
        db.run(what).unwrap();
        assert_eq!(ask(&mut db, "?- t(K, _, V)."), rows, "{what}");
        assert_eq!(ask(&mut db, "?- n(X)."), [sum], "{what}");
        let past = ask(&mut db, "?- t(K, _, V) as of 1.");
        assert_eq!(past, ["1|10", "2|20", "3|30"], "{what}");
    }
    let mut db = db();
    sql(
        &db,
        "CREATE TABLE src (id INTEGER PRIMARY KEY, v INT, RowId INT);
         INSERT INTO src VALUES (1, 10, 2), (2, 20, 2)",
    );
    db.run(".rel s(id: int, v: int?) key id table \"src\"")
        .unwrap();
    db.run("s[1].v := 42.").unwrap();
    assert_eq!(ask(&mut db, "?- s(I, V)."), ["1|42", "2|20"]);
}

#[test]
fn a_table_that_hides_its_rowids() {
    let mut db = db();
    sql(
        &db,
        "CREATE TABLE src (id INTEGER PRIMARY KEY, _RowId_ INT)",
    );
    let m = message(db.run(".rel s(id: int) key id table \"src\""));
    assert!(m.contains("a column of that name"), "{m}");
    let p = db.propose().unwrap();
    assert!(
        p.contains("left out all of it") && !p.contains(".rel"),
        "{p}"
    );
}

/// Each pair: what is there, and a fact or change. `n` counts and adds up the rows
/// of `a`, which has other rows afterwards than those that we wrote.
#[test]
fn rows_that_change_on_the_side() {
    let table = "CREATE TABLE src (id INTEGER PRIMARY KEY, v INT NOT NULL); \
                 CREATE TABLE other (id INTEGER PRIMARY KEY); \
                 INSERT INTO src VALUES (1, 10), (2, 20); INSERT INTO other VALUES (1), (2);";
    let foreign = "PRAGMA foreign_keys = ON; CREATE TABLE other (id INTEGER PRIMARY KEY); \
                   CREATE TABLE src (id INTEGER PRIMARY KEY, v INT NOT NULL \
                   REFERENCES other(id) ON DELETE CASCADE); \
                   INSERT INTO other VALUES (1), (2); INSERT INTO src VALUES (1, 1), (2, 2);";
    let replaces = "CREATE TABLE src (id INTEGER PRIMARY KEY, v INT NOT NULL, \
                    UNIQUE (v) ON CONFLICT REPLACE); CREATE TABLE other (id INTEGER PRIMARY KEY); \
                    INSERT INTO src VALUES (1, 10), (2, 20);";
    let bump = "CREATE TRIGGER z AFTER INSERT ON src BEGIN UPDATE src SET v = 99 WHERE id = 1; END";
    let across =
        "CREATE TRIGGER z AFTER INSERT ON other BEGIN INSERT INTO src VALUES (new.id, 7); END";
    let first =
        "CREATE TRIGGER z BEFORE INSERT ON src BEGIN UPDATE src SET v = v + 100 WHERE id = 1; END";
    let instead =
        "CREATE TRIGGER z BEFORE DELETE ON src BEGIN DELETE FROM src WHERE id = old.id; END";
    let before_across =
        "CREATE TRIGGER z BEFORE INSERT ON other BEGIN UPDATE src SET v = v + 100; END";
    let gone = "CREATE TRIGGER z AFTER DELETE ON src BEGIN DELETE FROM src; END";
    for (make, later, write) in [
        (table, bump, "a(3, 30)."),
        (table, across, "b(3)."),
        (table, gone, "-a(1, _)."),
        // These insert nothing, because the same row is there.
        (table, first, "a(2, 20)."),
        (table, before_across, "b(2)."),
        (table, instead, "-a(1, _)."),
        (foreign, "", "-b(1)."),
        (replaces, "", "a(3, 10)."),
        (table, "", "twin[1].v := 11."),
        (table, "", "twin(3, 30)."),
    ] {
        // The trigger is there before we count, or somebody makes it afterwards.
        for before in [true, false] {
            let mut db = db();
            sql(&db, make);
            if before && !later.is_empty() {
                sql(&db, later);
            }
            db.run(
                ".rel a(id: int, v: int) key id table \"src\" .rel b(id: int) key id table \"other\"
                 .rel twin(id: int, v: int) key id table \"SRC\"
                 n(count(), sum(V)) :- a(_, V). .store n ?- n(N, S). ?- n(N, S).",
            )
            .unwrap();
            ask(&mut db, "?- n(N, S).");
            if !before && !later.is_empty() {
                sql(&db, later);
            }
            // It has asked before, so it thinks that it knows.
            let mut other = Db::open(db.conn().reconnect().unwrap()).unwrap();
            ask(&mut other, "?- n(N, S).");
            let fresh = "f(count(), sum(V)) :- a(_, V). ?- f(N, S).";
            for end in ["?- n(N, S).", ""] {
                let own = db.run(&format!("{write} {end}")).unwrap().pop();
                let want = ask(&mut db, fresh);
                if !end.is_empty() {
                    assert_eq!(
                        show(&own.unwrap().rows),
                        want,
                        "{write} {before}, same call"
                    );
                }
                assert_eq!(ask(&mut db, "?- n(N, S)."), want, "{write} {before}");
                assert_eq!(
                    ask(&mut other, "?- n(N, S)."),
                    want,
                    "{write} {before}, elsewhere"
                );
                let mut again = Db::open(db.conn().reconnect().unwrap()).unwrap();
                assert_eq!(
                    ask(&mut again, "?- n(N, S)."),
                    want,
                    "{write} {before}, reopened"
                );
            }
        }
    }
}

#[test]
fn a_trigger_that_changes_texts() {
    let mut db = db();
    db.run(".rel a(id: int, v: text) key id search v a(1, red).")
        .unwrap();
    assert_eq!(ask(&mut db, "?- a(I, V), match(V, \"red\")."), ["1|red"]);
    sql(
        &db,
        "CREATE TRIGGER z AFTER INSERT ON a BEGIN UPDATE a SET v = 'blue' WHERE id = 1; END",
    );
    for reopen in [false, true] {
        db.run("a(2, green).").unwrap();
        if reopen {
            db = Db::open(db.conn().reconnect().unwrap()).unwrap();
        }
        assert_eq!(ask(&mut db, "?- a(I, V), match(V, \"red\").").len(), 0);
        assert_eq!(ask(&mut db, "?- a(I, V), match(V, \"blue\")."), ["1|blue"]);
        db.run("-a(2, _). a[1].v := red.").unwrap();
        assert_eq!(ask(&mut db, "?- a(I, V), match(V, \"red\")."), ["1|red"]);
    }
}

/// A column for numbers turns some texts into numbers. We refuse exactly those.
#[test]
fn texts_in_a_column_for_numbers() {
    let texts = [
        "001",
        "1",
        "1.0",
        "1e3",
        ".5",
        "5.",
        "+5",
        "-0",
        " 7",
        "7 ",
        "1e",
        "e1",
        "inf",
        "nan",
        "infinity",
        "0x10",
        "1_0",
        "abc",
        "",
        " ",
        "1 2",
        "12a",
        "9223372036854775808",
        "1e999",
    ];
    for decl in [
        "INTEGER",
        "REAL",
        "NUMERIC",
        "DATETIME",
        "STRING",
        "TEXT",
        "VARCHAR(9)",
        "",
    ] {
        let mut db = db();
        sql(
            &db,
            &format!("CREATE TABLE src (id INTEGER PRIMARY KEY, v {decl})"),
        );
        sql(&db, &format!("CREATE TABLE raw (v {decl})"));
        db.run(
            ".rel a(id: int, v: text) key id table \"src\" .rel t(id: int, v: text) key id
             a(1, x). a(2, x).",
        )
        .unwrap();
        for s in texts {
            let args: &[SqlValue] = &[s.into()];
            sql(&db, "DELETE FROM raw");
            db.conn()
                .execute("INSERT INTO raw VALUES (?)", args)
                .unwrap();
            let mut kept = false;
            db.conn()
                .query("SELECT typeof(v) = 'text' FROM raw", &[], &mut |r| {
                    kept = r.get_i64(0)? == 1;
                    Ok(())
                })
                .unwrap();
            let v = [("s", Value::Text(s.into()))];
            db.run_with("t(1, $s).", &v).ok();
            db.run_with("t[1].v := $s.", &v).unwrap();
            for write in [
                "a(3, $s).",
                "a[1].v := $s.",
                "a[I].v := S :- a(I, _), I = 2, t(1, S).",
            ] {
                let given = if write.contains('$') { &v[..] } else { &[] };
                let done = db.run_with(write, given);
                assert_eq!(done.is_ok(), kept, "{write} {s:?} in {decl:?}: {done:?}");
                if let Err(e) = done {
                    assert!(e.message.contains("into a number"), "{}", e.message);
                }
            }
            let rows = db.run("?- a(_, V).").unwrap().pop().unwrap().rows;
            let text = |v: &Vec<Value>| matches!(v[0], Value::Text(_));
            assert!(rows.iter().all(text), "{s:?} in {decl:?}: {rows:?}");
            db.run("-a(3, _).").unwrap();
        }
    }
}

/// Two rows that `.change` made equal, one of which was deleted.
#[test]
fn pull_gives_equal_past_rows_once() {
    for (key, change, pets) in [
        ("id", "pet(owner: person) drop id, info", vec!["1"]),
        (
            "id, info",
            "pet(owner: person, info: text) drop id",
            vec!["1|a", "1|b"],
        ),
    ] {
        let mut db = db();
        db.run(&format!(
            ".rel person(id: int) key id .rel pet(id: int, owner: person, info: text) key {key}
             person(1). pet(1, 1, a). pet(2, 1, b). pet(3, 1, b)."
        ))
        .unwrap();
        db.run("-pet(2, _, _). -pet(3, _, _).").unwrap();
        db.run(&format!(".change {change}")).unwrap();
        let got = db
            .pull("person(pet.owner(*)) as of 1", &[Value::Int(1)])
            .unwrap();
        let rows = got[0].as_ref().unwrap().rows("pet.owner").len();
        assert_eq!(rows, pets.len());
        let all = if pets.len() == 1 {
            "?- pet(X) as of 1."
        } else {
            "?- pet(X, Y) as of 1."
        };
        assert_eq!(ask(&mut db, all), pets);
    }
}

#[test]
fn explain_looks_at_the_past() {
    let mut db = db();
    db.run(".rel t(id: int, v: int) key id t(1, 1).").unwrap();
    db.run("t[1].v := 2.").unwrap();
    let now = db.explain("?- t(1, V).").unwrap();
    let then = db.explain("?- t(1, V) as of 1.").unwrap();
    assert!(
        !now.contains("_dl_history_t") && then.contains("_dl_history_t"),
        "{then}"
    );
    let m = message(db.explain("?- t(1, V) as of 9."));
    assert!(m.contains("hasn't happened"), "{m}");
    let m = message(db.explain("?- t(1, V) as of $t."));
    assert!(m.contains("write the time itself"), "{m}");
    assert_eq!(ask(&mut db, "?- t(1, V) as of 1."), ["1"]);
}

/// Each layer reads the one below twice, so putting all of them into one rule doubles
/// it each time. The largest ones are made anew instead.
#[test]
fn many_layers_of_rules() {
    let mut src = ".rel e(a: int, b: int) e(1, 1). h0(X, Y) :- e(X, Y).".to_string();
    for i in 1..=10 {
        src += &format!(" h{i}(X, Y) :- h{0}(X, Z), h{0}(Z, Y).", i - 1);
    }
    for top in [3, 6, 10] {
        let mut db = db();
        db.run(&format!("{src} .store h{top}")).unwrap();
        let ask_top = format!("?- h{top}(X, Y).");
        ask(&mut db, &ask_top);
        db.run("e(1, 2).").unwrap();
        assert_eq!(ask(&mut db, &ask_top), ["1|1", "1|2"]);
        db.run("-e(1, 1).").unwrap();
        assert_eq!(ask(&mut db, &ask_top).len(), 0);
    }
}

/// Passes everything on to Turso, except one call that fails, and tells when one was
/// about to be made.
struct Shaky {
    inner: TursoConn,
    calls: Rc<Cell<usize>>,
    fail: Rc<Cell<usize>>,
    /// Runs after a call whose SQL has this in it.
    after: RefCell<Option<(&'static str, Db<TursoConn>)>>,
    /// Runs before a call whose SQL has this in it.
    before: RefCell<Option<(&'static str, Box<dyn FnOnce()>)>>,
}

impl Shaky {
    fn new(inner: TursoConn) -> Self {
        Shaky {
            inner,
            calls: Rc::default(),
            fail: Rc::new(Cell::new(usize::MAX)),
            after: RefCell::default(),
            before: RefCell::default(),
        }
    }

    fn call<R>(&self, s: &str, f: impl FnOnce() -> Result<R, SqlError>) -> Result<R, SqlError> {
        let n = self.calls.get();
        self.calls.set(n + 1);
        let now = self
            .before
            .borrow()
            .as_ref()
            .is_some_and(|b| s.contains(b.0));
        let before = if now { self.before.take() } else { None };
        if let Some((_, f)) = before {
            f();
        }
        // A program can do nothing about a ROLLBACK that fails.
        if n == self.fail.get() && !s.starts_with("ROLLBACK") {
            return Err(SqlError::new("injected failure"));
        }
        let out = f()?;
        let mut after = self.after.borrow_mut();
        if after.as_ref().is_some_and(|a| s.contains(a.0)) {
            let (_, mut other) = after.take().unwrap();
            other.run("result(X) :- b(X).").unwrap();
        }
        Ok(out)
    }
}

type Each<'a> = &'a mut dyn FnMut(&dyn SqlRow) -> Result<(), SqlError>;

impl SqlConn for Shaky {
    fn dialect(&self) -> Dialect {
        self.inner.dialect()
    }
    fn execute_batch(&self, s: &str) -> Result<(), SqlError> {
        self.call(s, || self.inner.execute_batch(s))
    }
    fn execute(&self, s: &str, a: &[SqlValue]) -> Result<usize, SqlError> {
        self.call(s, || self.inner.execute(s, a))
    }
    fn query(&self, s: &str, a: &[SqlValue], f: Each) -> Result<(), SqlError> {
        self.call(s, || self.inner.query(s, a, f))
    }
    fn query_named(&self, s: &str, a: &[(&str, SqlValue)], f: Each) -> Result<(), SqlError> {
        self.call(s, || self.inner.query_named(s, a, f))
    }
    fn max_variables(&self) -> usize {
        self.inner.max_variables()
    }
    fn column_count(&self, s: &str) -> Result<usize, SqlError> {
        self.inner.column_count(s)
    }
}

/// Another connection adds a rule while this one opens the database.
#[test]
fn opening_sees_one_state() {
    for at in ["FROM _dl_source", "FROM _dl_index", "FROM _dl_version"] {
        let mut first = db();
        first
            .run(".rel a(x: int) .rel b(x: int) a(1). b(2). result(X) :- a(X).")
            .unwrap();
        let conn = Shaky::new(first.conn().reconnect().unwrap());
        conn.after.replace(Some((at, first)));
        let mut db = Db::open(conn).unwrap();
        assert!(db.conn().after.borrow().is_none(), "{at} was never read");
        assert_eq!(ask(&mut db, "?- result(X)."), ["1", "2"], "{at}");
    }
}

/// Whichever call fails: a write that succeeds is there afterwards, one that fails
/// isn't, and the next ones work.
fn any_call_may_fail(write: &str) {
    let mut failed = 0;
    for behind in [false, true] {
        for n in 0.. {
            let mut other = db();
            other
                .run(
                    ".rel t(id: int, v: int) key id t(1, 10). total(sum(V)) :- t(_, V).
                     .store total ?- total(X).",
                )
                .unwrap();
            let conn = Shaky::new(other.conn().reconnect().unwrap());
            let (calls, fail) = (Rc::clone(&conn.calls), Rc::clone(&conn.fail));
            let mut db = Db::open(conn).unwrap();
            if behind {
                // So that the next call has to read the catalog again.
                other.run("more(X) :- t(X, _).").unwrap();
            }
            fail.set(calls.get() + n);
            let done = db.run(write);
            let reached = calls.get() > fail.get();
            fail.set(usize::MAX);
            let at = format!("{write} behind {behind}, call {n}: {done:?}");
            let own = db
                .run("?- t(X, Y).")
                .unwrap_or_else(|e| panic!("{at}: {e}"));
            let later = db.run("t(5, 50).");
            assert!(later.is_ok(), "{at}: then {later:?}");
            let mut fresh = Db::open(db.conn().inner.reconnect().unwrap()).unwrap();
            let mut want = show(&own[0].rows);
            want.push("5|50".into());
            assert_eq!(ask(&mut fresh, "?- t(X, Y)."), want, "{at}");
            let changed = show(&own[0].rows) != ["1|10"];
            let changes = ["t(", "t[", "-t("].iter().any(|w| write.starts_with(w));
            assert_eq!(changed, changes && done.is_ok(), "{at}");
            let sum = "s(sum(V)) :- t(_, V). ?- s(X).";
            for db in [&mut other, &mut fresh] {
                assert_eq!(ask(db, "?- total(X)."), ask(db, sum), "{at}");
            }
            assert_eq!(ask(&mut db, "?- total(X)."), ask(&mut db, sum), "{at}");
            if !reached {
                assert!(done.is_ok(), "{at}");
                break;
            }
            failed += usize::from(done.is_err());
        }
    }
    assert!(failed > 20, "{failed}");
}

#[test]
fn any_call_of_a_fact_may_fail() {
    any_call_may_fail("t(2, 20).");
}

#[test]
fn any_call_of_an_update_may_fail() {
    any_call_may_fail("t[1].v := 11.");
}

#[test]
fn any_call_of_a_delete_may_fail() {
    any_call_may_fail("-t(1, _).");
}

#[test]
fn any_call_of_a_query_may_fail() {
    any_call_may_fail("?- total(X).");
}

#[test]
fn any_call_of_a_declaration_may_fail() {
    any_call_may_fail(".rel u(x: int) u(1).");
}

/// The catalog is rewritten when an older database is opened. Whatever fails, also reading the
/// new one: it is all there as it was, or all new, and opening it again works.
#[test]
fn any_call_of_an_upgrade_may_fail() {
    let catalog = |c: &TursoConn| {
        let mut out = Vec::new();
        for sql in [
            "SELECT kind || '|' || name || '|' || source FROM _dl_source ORDER BY id",
            "SELECT 'version ' || n FROM _dl_version WHERE id = 2",
        ] {
            c.query(sql, &[], &mut |r| {
                out.push(r.get_text(0)?);
                Ok(())
            })
            .unwrap();
        }
        out
    };
    let make = || {
        let mut db = db();
        db.run(
            ".rel a(id: int) key id .rel e(x: a, y: a) unchecked .rel t(id: a, w: text) key id
             .rel raw(x: int) .rel far(x: a, n: int) key x merge min(n) unchecked
             far(X, 1) :- raw(X). far(X, N + 1) :- far(X, N), N < 2.
             a(1). a(2). e(1, 2). e(2, 9). raw(9).",
        )
        .unwrap();
        let texts = [
            ("rule", "r", "r(X, Y) :- e*(X, Y)."),
            ("store", "e*", ".store e*"),
        ];
        for (kind, name, text) in texts {
            let sql = "INSERT INTO _dl_source (kind, name, source) VALUES (?, ?, ?)";
            let args = [kind.into(), name.into(), text.into()];
            db.conn().execute(sql, &args).unwrap();
        }
        let old = "UPDATE _dl_source SET source = replace(source, ' unchecked', '');
                   DELETE FROM _dl_version WHERE id = 2";
        sql(&db, old);
        db
    };
    let whole = {
        let old = make();
        Db::open(old.conn().reconnect().unwrap()).unwrap();
        catalog(old.conn())
    };
    assert!(whole.contains(&"rule|r|r(X, Y) :- e_or_self(X, Y).".to_string()));
    let (mut failed, mut later) = (0, 0);
    for n in 0.. {
        let old = make();
        let before = catalog(old.conn());
        let conn = Shaky::new(old.conn().reconnect().unwrap());
        conn.fail.set(n);
        let calls = Rc::clone(&conn.calls);
        let done = Db::open(conn);
        let after = catalog(old.conn());
        let at = format!("call {n}: {:?}", done.as_ref().err());
        let reached = calls.get() > n;
        match &done {
            Err(_) => {
                failed += 1;
                // What comes after the commit only reads.
                later += usize::from(after == whole);
                assert!(after == before || after == whole, "{at}: {after:?}");
            }
            // The rule, the stored one, and two references that lead nowhere.
            Ok(db) => assert_eq!(db.warnings().len(), 4, "{at}"),
        }
        drop(done);
        for again in [false, true] {
            let mut db = Db::open(old.conn().reconnect().unwrap()).unwrap();
            assert_eq!(ask(&mut db, "?- r(1, Y)."), ["1", "2", "9"], "{at}");
            db.run("e(1, 7). -e(1, 7).").unwrap();
            if again {
                assert_eq!(db.warnings(), [], "{at}");
            }
            assert_eq!(catalog(db.conn()), whole, "{at}");
        }
        if !reached {
            break;
        }
    }
    assert!(failed > 40 && later < 5, "{failed} {later}");
}

/// Two programs open it at the same time, and the other one is faster.
#[test]
fn an_upgrade_by_somebody_else() {
    let old = db();
    let mut old = {
        let mut db = old;
        db.run(
            ".rel n(id: int) key id .rel e(x: n, y: n)
             n(1). n(2). n(3). n(4). e(1, 2). e(2, 3).",
        )
        .unwrap();
        sql(
            &db,
            "INSERT INTO _dl_source (kind, name, source) VALUES ('rule', 'r', 'r(X, Y) :- e*(X, Y).');
             UPDATE _dl_version SET n = 2 WHERE id = 2",
        );
        db
    };
    for newer in [false, true] {
        let conn = Shaky::new(old.conn().reconnect().unwrap());
        let other = old.conn().reconnect().unwrap();
        *conn.before.borrow_mut() = Some((
            "BEGIN IMMEDIATE",
            Box::new(move || {
                let mut db = Db::open(other).unwrap();
                db.run("later(X) :- r(X, _).").unwrap();
                if newer {
                    sql(&db, "UPDATE _dl_version SET n = 99 WHERE id = 2");
                }
            }),
        ));
        let opened = Db::open(conn);
        if newer {
            assert!(message(opened).contains("a newer version"));
            continue;
        }
        let mut db = opened.unwrap();
        assert!(db.conn().before.borrow().is_none());
        assert_eq!(db.warnings(), []);
        assert_eq!(ask(&mut db, "?- later(X)."), ["1", "2", "3", "4"]);
        assert_eq!(ask(&mut db, "?- r(1, Y)."), ["1", "2", "3"]);
        drop(db);
        old.run("e(3, 4).").unwrap();
        sql(&old, "UPDATE _dl_version SET n = 2 WHERE id = 2");
    }
    // Or somebody with an older program changes it.
    let mut old = db();
    old.run(".rel n(id: int) key id n(7). n(8). n(9).").unwrap();
    sql(&old, "UPDATE _dl_version SET n = 2 WHERE id = 2");
    let conn = Shaky::new(old.conn().reconnect().unwrap());
    let change = move || {
        old.run(".rel f(x: n, y: n) f(7, 8).").unwrap();
        sql(
            &old,
            "INSERT INTO _dl_source (kind, name, source) VALUES ('rule', 'r', 'r(X, Y) :- f*(X, Y).');
             UPDATE _dl_version SET n = 2 WHERE id = 2",
        );
    };
    *conn.before.borrow_mut() = Some(("BEGIN IMMEDIATE", Box::new(change)));
    let mut db = Db::open(conn).unwrap();
    assert!(db.conn().before.borrow().is_none());
    assert_eq!(db.warnings().len(), 1);
    assert_eq!(ask(&mut db, "?- r(X, Y)."), ["7|7", "7|8", "8|8", "9|9"]);
    assert!(db.source().unwrap().concat().contains("f_or_self"));
}

#[test]
fn another_version_while_it_is_open() {
    let mut old = db();
    old.run(".rel e(x: int, y: int)").unwrap();
    let mut other = Db::open(old.conn().reconnect().unwrap()).unwrap();
    other.run(".rel later(x: int)").unwrap();
    sql(&other, "UPDATE _dl_version SET n = 99 WHERE id = 2");
    assert!(message(old.run("e(5, 6).")).contains("a newer version"));
}

// Found by the property tests, whose generators have changed since then.

#[test]
fn stored_rows_from_nulls_that_come_later() {
    let mut db = db();
    db.run(
        ".rel node(id: int, tag: text?, w: real) key id node(1, a, 0.0).
         .rel d(a: int, b: int, c: int) key a, b merge min(c)
         d(0, 0, 0) :- node(_, null, _). .store d",
    )
    .unwrap();
    assert_eq!(ask(&mut db, "?- d(A, B, C).").len(), 0);
    db.analyze().unwrap();
    db.run("node(0, null, 0.0).").unwrap();
    assert_eq!(ask(&mut db, "?- d(A, B, C)."), ["0|0|0"]);
}

#[test]
fn stored_rows_without_their_facts() {
    let mut db = db();
    db.run(
        ".rel node(id: int) key id .rel e(a: node, b: node) unchecked
         .rel g(k: text, a: int, b: int, w: int)
         .rel d(a: int, b: int, c: real) key a, b merge min(c)
         e(0, 0).
         d(I, 0, 0.0) :- g(_, _, I, _).
         d(0, 0, O + 0) :- g(_, K, N, _), d(_, K, O), e(0, N).
         .store d ?- d(A, B, C).",
    )
    .unwrap();
    db.run("-e(_, _).").unwrap();
    assert_eq!(ask(&mut db, "?- d(A, B, C).").len(), 0);
}

/// Of those the schema says nothing.
#[test]
fn a_temporary_trigger() {
    let mut db = db();
    db.run(".rel a(id: int, v: int) key id a(1, 10). n(sum(V)) :- a(_, V). .store n ?- n(X).")
        .unwrap();
    sql(
        &db,
        "CREATE TEMP TRIGGER z AFTER INSERT ON a BEGIN UPDATE a SET v = 100 WHERE id = 1; END",
    );
    db.run("a(2, 20).").unwrap();
    assert_eq!(
        ask(&mut db, "?- n(X)."),
        ask(&mut db, "f(sum(V)) :- a(_, V). ?- f(X).")
    );
}

/// Turso answers a `not` without an index with a hash join, and then loses rows if there is
/// another `not` and an earlier table.
#[test]
fn two_nots_next_to_another_table() {
    let mut db = db();
    db.run(
        ".rel p(x: int) .rel q(x: int) .rel k(x: int, y: int) key x .rel m(x: int, y: int) key x
         p(1). p(2). p(3). p(4). p(5). q(4). k(1, 5). e(X, Y) :- k(X, Y). e(X, Z) :- e(X, Y), k(Y, Z).",
    )
    .unwrap();
    for (query, want) in [
        ("?- p(Y), not k(_, Y), not q(Y), p(2).", vec!["1", "2", "3"]),
        ("?- p(2), p(Y), not q(Y), not k(_, Y).", vec!["1", "2", "3"]),
        (
            "?- p(Y), not k(_, Y), not m(_, Y), p(2).",
            vec!["1", "2", "3", "4"],
        ),
        ("?- p(Y), not e(_, Y), not q(Y), p(2).", vec!["1", "2", "3"]),
        (
            "?- p(Y), p(X), X < 2, not k(_, Y), not q(X), not m(Y, X).",
            vec!["1|1", "2|1", "3|1", "4|1"],
        ),
        (
            "?- p(Y), not k(_, Y), not q(Y), p(2) as of 1.",
            vec!["1", "2", "3"],
        ),
    ] {
        assert_eq!(ask(&mut db, query), want, "{query}");
    }
}

/// Turso takes the index it makes for one `not` for that of another, if both call their table
/// the same. That was an internal error, about a column that the other one doesn't have.
#[test]
fn two_nots_have_names_of_their_own() {
    let mut db = db();
    db.run(
        ".rel p(x: int) .rel e(x: int, y: int)
         r(X, Y) :- e(X, Y). r(X, Z) :- r(X, Y), e(Y, Z).
         :- not (e(_, Y)), not e+(_, X), (p(Y) or Z = Y), 1 <= X + 1, r(Z, X).",
    )
    .unwrap();
    db.run("p(1). p(2). e(1, 2). e(2, 3).").unwrap();
    let rows = ask(
        &mut db,
        "?- r(Z, X), (p(Y) or Z = Y), not (e(_, Y)), not e+(X, _).",
    );
    assert_eq!(rows, ["1|3|1", "2|3|1"]);
}
