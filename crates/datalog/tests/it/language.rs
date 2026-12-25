// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

use mentat_datalog::{Db, Value};
use mentat_turso::TursoConn;
use sql_traits::conn::SqlConn;

use crate::{db, show};

const FAMILY: &str = r#"
.rel parent(parent: text, child: text)
parent(ann, bob). parent(bob, cat). parent(cat, "Dan O'Neil").
grandparent(A, C) :- parent(A, B), parent(B, C).
"#;

const SHOP: &str = r#"
.rel item(id: int, name: text, price: real, parent: item?, sale: bool) key id
.rel stock(item: item, shop: text, n: int) key item, shop
item(1, tea, 2, null, true).
item(2, pot, 12.5, 1, false).
item(id: 3, name: cup, price: 4.0, sale: false).
stock(1, york, 5). stock(1, bath, 0). stock(2, york, -1).
"#;

/// The last query's answer.
fn ask(setup: &str, query: &str) -> Vec<String> {
    let mut db = db();
    db.run(setup).unwrap();
    show(&db.run(query).unwrap().last().unwrap().rows)
}

fn error(setup: &str, program: &str) -> String {
    let mut db = db();
    db.run(setup).unwrap();
    db.set_max_rounds(50);
    db.run(program).unwrap_err().to_string()
}

#[test]
fn facts_rules_and_queries() {
    assert_eq!(ask(FAMILY, "?- parent(ann, X)."), ["bob"]);
    assert_eq!(
        ask(FAMILY, "?- grandparent(X, Y)."),
        ["ann|cat", "bob|Dan O'Neil"]
    );
    assert_eq!(
        ask(FAMILY, "?- parent(X, Y), parent(Y, _)."),
        ["ann|bob", "bob|cat"]
    );
    // Two rules with one head mean "or".
    let either = "near(A, B) :- parent(A, B). near(A, B) :- parent(B, A).";
    assert_eq!(
        ask(FAMILY, &format!("{either} ?- near(bob, X).")),
        ["ann", "cat"]
    );
}

#[test]
fn answers_have_columns_and_types() {
    let mut db = db();
    db.run(SHOP).unwrap();
    let a = db.run("?- item(id: I, price: P, sale: S), I = 1.").unwrap();
    assert_eq!(a[0].columns, ["I", "P", "S"]);
    assert_eq!(
        a[0].rows,
        [[Value::Int(1), Value::Real(2.0), Value::Bool(true)]]
    );
    // A name that starts with `_` joins but isn't returned.
    let a = db
        .run("?- stock(_I, york, N), item(id: _I, name: X).")
        .unwrap();
    assert_eq!(a[0].columns, ["N", "X"]);
    assert_eq!(show(&a[0].rows), ["-1|pot", "5|tea"]);
}

#[test]
fn equality_keeps_the_column_type() {
    let mut db = db();
    db.run(SHOP).unwrap();
    let a = db.run("?- item(price: P), P = 2.").unwrap();
    assert_eq!(a[0].rows, [[Value::Real(2.0)]]);
    let a = db
        .run_with("?- item(price: P), P = $p.", &[("p", Value::Int(2))])
        .unwrap();
    assert_eq!(a[0].rows, [[Value::Real(2.0)]]);
    let rules = "two(P) :- item(price: P), P = 2. ?- two(P), item(price: P, name: N).";
    assert_eq!(ask(SHOP, rules), ["2.0|tea"]);
    let either = "v(P) :- item(price: P), P = 2. v(P) :- item(price: P), P > 5. ?- v(P).";
    assert_eq!(ask(SHOP, either), ["12.5", "2.0"]);
    let chain = "?- item(price: P, name: N), P = Q, Q = 2.";
    assert_eq!(ask(SHOP, chain), ["2.0|tea|2.0"]);
    assert_eq!(ask(SHOP, "?- X = 3."), ["3"]);
    assert!(ask(SHOP, "?- item(id: X), X = 1, X = 2.").is_empty());
    let e = error(SHOP, "?- item(price: P), P = tea.");
    assert!(e.contains("`tea` doesn't fit `P`, which is real"), "{e}");
}

#[test]
fn recursion() {
    let up = "up(A, B) :- parent(A, B). up(A, C) :- parent(A, B), up(B, C).";
    assert_eq!(
        ask(FAMILY, &format!("{up} ?- up(ann, X).")),
        ["Dan O'Neil", "bob", "cat"]
    );
    assert_eq!(
        ask(FAMILY, &format!("{up} ?- up(X, \"Dan O'Neil\").")),
        ["ann", "bob", "cat"]
    );
    assert_eq!(ask(FAMILY, &format!("{up} ?- up(cat, ann).")).len(), 0);
    // Through `not`, once the whole relation is known.
    let rows = ask(FAMILY, &format!("{up} ?- parent(_, X), not up(X, _)."));
    assert_eq!(rows, ["Dan O'Neil"]);
    // A rule that reads itself twice: 4 needs the new 3 on the right, and 5
    // needs the new 4 on the left.
    let mix = ".rel mix(a: int, b: int, c: int) mix(1, 2, 3). mix(1, 3, 4). mix(4, 1, 5).
        has(X) :- X = 1. has(X) :- X = 2. has(C) :- has(A), has(B), mix(A, B, C).";
    assert_eq!(ask(mix, "?- has(X)."), ["1", "2", "3", "4", "5"]);
    let cost = ".rel cost(x: int, d: int) key x merge min(d)
        cost(1, 1) :- X = 1. cost(2, 1) :- X = 1.
        cost(C, D) :- cost(A, E), cost(B, F), mix(A, B, C), D = E + F. ?- cost(X, D).";
    assert_eq!(ask(mix, cost), ["1|1", "2|1", "3|2", "4|3", "5|4"]);
    // A cycle ends too.
    let ring = "next(1, 2). next(2, 3). next(3, 1). ?- to(1, X).";
    let rules = ".rel next(a: int, b: int) to(A, B) :- next(A, B). to(A, C) :- to(A, B), to(B, C).";
    assert_eq!(ask(rules, ring), ["1", "2", "3"]);
    // Two relations through each other, and arithmetic.
    let count = "even(X) :- X = 0. even(Y) :- odd(X), Y = X + 1, Y < 7. \
                 odd(Y) :- even(X), Y = X + 1, Y < 7. ?- even(X).";
    assert_eq!(ask("", count), ["0", "2", "4", "6"]);
}

const ROADS: &str = ".rel road(a: text, b: text, km: real)
    .rel dist(from: text, to: text, km: real) key from, to merge min(km)
    .rel longest(km: real) merge max(km)
    road(a, b, 7). road(a, c, 1). road(c, b, 2.5). road(b, a, 1). road(b, d, 5).
    dist(A, A, 0) :- road(a: A).
    dist(A, C, D) :- dist(A, B, E), road(B, C, F), D = E + F.
    longest(D) :- dist(_, _, D).";

#[test]
fn merge_keeps_the_best_row() {
    let from_a = ["a|0.0", "b|3.5", "c|1.0", "d|8.5"];
    assert_eq!(ask(ROADS, "?- dist(a, X, D)."), from_a);
    let far = ask(ROADS, "?- dist(from: a, to: X, km: D), D > 3.");
    assert_eq!(far, ["b|3.5", "d|8.5"]);
    // A condition on the value applies to the minimum, not to the candidates.
    assert!(ask(ROADS, "?- dist(a, b, 7).").is_empty());
    assert_eq!(ask(ROADS, "?- longest(D)."), ["8.5"]);
    // Without recursion, and with nothing to merge.
    let near = ".rel near(a: text, km: real) key a merge min(km) near(A, D) :- road(A, _, D).";
    let near = |q: &str| ask(ROADS, &format!("{near} {q}"));
    assert_eq!(near("?- near(X, D)."), ["a|1.0", "b|1.0", "c|2.5"]);
    assert_eq!(near("?- near(X, D), D > 1."), ["c|2.5"]);
    assert!(ask(".rel none(x: int) merge min(x)", "?- none(X).").is_empty());
}

#[test]
fn recursive_queries_leave_nothing_behind() {
    let mut db = db();
    db.run(ROADS).unwrap();
    for _ in 0..3 {
        assert_eq!(db.run("?- dist(a, X, D).").unwrap()[0].rows.len(), 4);
        db.explain("?- dist(a, X, D).").unwrap();
    }
    db.set_max_rounds(1);
    let e = db.run("?- dist(a, X, D).").unwrap_err().to_string();
    assert!(e.contains("may never end"), "{e}");
    db.set_max_rounds(100);
    assert_eq!(db.run("?- dist(a, X, D).").unwrap()[0].rows.len(), 4);
    let mut tables = 0;
    db.conn()
        .query("SELECT count(*) FROM temp.sqlite_schema", &[], &mut |r| {
            tables = r.get_i64(0)?;
            Ok(())
        })
        .unwrap();
    assert_eq!(tables, 0);
}

#[test]
fn constants_start_the_recursion_where_that_is_safe() {
    let mut db = db();
    let rules = "down(A, B) :- parent(A, B). down(A, C) :- down(A, B), parent(B, C).";
    db.run(&format!("{FAMILY} {rules}")).unwrap();
    let mut fill = |q: &str| {
        let plan = db.explain(q).unwrap();
        plan.split("Until").next().unwrap().to_string()
    };
    // `A` stays the same all the way down. `C` doesn't, so the steps are taken
    // up from `dan`.
    assert!(fill("?- down(ann, X).").contains("WHERE t0.\"parent\" = $k0"));
    assert_eq!(
        show(&db.run("?- down(X, cat).").unwrap()[0].rows),
        ["ann", "bob"]
    );
    assert!(db
        .explain("?- down(X, dan).")
        .unwrap()
        .contains("Until `down#go"));
    assert!(!db.explain("?- down(X, Y).").unwrap().contains('#'));
    // The other direction has an index, although no key or reference asks for one.
    db.run("up(A, B) :- parent(A, B). up(A, C) :- parent(A, B), up(B, C).")
        .unwrap();
    let plan = db.explain("?- up(X, Y).").unwrap();
    assert!(plan.contains("INDEX _dl_parent.child (child=?)"), "{plan}");
    // A constant in the first column doesn't make the unique index enough.
    db.run(
        ".rel edge(kind: text, a: int, b: int)
         by(A, B) :- edge(road, A, B). by(A, C) :- edge(road, A, B), by(B, C).",
    )
    .unwrap();
    let plan = db.explain("?- by(X, Y).").unwrap();
    assert!(
        plan.contains("INDEX _dl_edge.b.kind (b=? AND kind=?)"),
        "{plan}"
    );
}

#[test]
fn paths() {
    assert_eq!(
        ask(FAMILY, "?- parent+(ann, X)."),
        ["Dan O'Neil", "bob", "cat"]
    );
    assert_eq!(ask(FAMILY, "?- parent+(X, cat)."), ["ann", "bob"]);
    assert_eq!(ask(FAMILY, "?- parent*(X, cat)."), ["ann", "bob", "cat"]);
    // No steps lead from `cat` to `cat`, but only a value that `parent` has.
    assert_eq!(
        ask(FAMILY, "?- parent*(\"Dan O'Neil\", X)."),
        ["Dan O'Neil"]
    );
    assert!(ask(FAMILY, "?- parent*(zoe, X).").is_empty());
    // Under `not`, along a rule, and in a rule.
    assert_eq!(
        ask(FAMILY, "?- parent(X, _), not parent+(ann, X)."),
        ["ann"]
    );
    assert_eq!(ask(FAMILY, "?- grandparent+(ann, X)."), ["cat"]);
    let q = "kin(A, B) :- parent*(C, A), parent*(C, B), A != B. ?- kin(cat, X).";
    assert_eq!(ask(FAMILY, q), ["Dan O'Neil", "ann", "bob"]);
    // Named columns, one of them optional; a row without links counts too.
    assert_eq!(ask(SHOP, "?- item+(id: X, parent: Y)."), ["2|1"]);
    assert_eq!(
        ask(SHOP, "?- item*(id: X, parent: Y)."),
        ["1|1", "2|1", "2|2", "3|3"]
    );
    // The other way round is another relation.
    assert_eq!(ask(SHOP, "?- item+(parent: X, id: Y)."), ["1|2"]);
    let mut db = db();
    db.run(FAMILY).unwrap();
    db.run("delete parent(A, B) :- parent+(bob, B), parent(A, B). parent(dee, eve).")
        .unwrap();
    assert_eq!(db.changed(), 3);
    assert_eq!(
        show(&db.run("?- parent+(X, Y).").unwrap()[0].rows),
        ["ann|bob", "dee|eve"]
    );
    let then = db.run("?- parent+(ann, X) as of 1.").unwrap();
    assert_eq!(show(&then[0].rows).len(), 3);
    assert!(db
        .explain("?- parent+(X, dee).")
        .unwrap()
        .contains("parent+#go"));
    // Dropping and adding rules forgets nothing that is needed.
    db.run("a(X, Y) :- parent(X, Y). ?- a+(X, Y).").unwrap();
    db.drop_rules("a").unwrap();
    assert!(db
        .run("?- a+(X, Y).")
        .unwrap_err()
        .to_string()
        .contains("unknown relation `a`"));
}

/// How many rows a query's plan reads from tables of stored results.
fn uses_store(db: &mut Db<TursoConn>, q: &str) -> bool {
    db.explain(q).unwrap().contains("_dl_store_")
}

#[test]
fn frozen() {
    let decl = ".rel link(a: int, b: int) frozen";
    let facts = "link(1, 2). link(2, 3).";
    let mut db = db();
    db.run(decl).unwrap();
    // The first load may take several statements, but one program.
    db.run(&format!("{facts} ?- link(X, _). link(3, 4)."))
        .unwrap();
    // Repeating it changes nothing, and that is fine.
    db.run(&format!("{decl} {facts}")).unwrap();
    db.run("delete link(7, _).").unwrap();
    for change in [
        "link(4, 5).",
        "delete link(1, _).",
        "link(1, 2). link(4, 5).",
    ] {
        let e = db.run(change).unwrap_err().to_string();
        assert!(e.contains("`link` is frozen"), "{change}: {e}");
    }
    assert!(db
        .insert("link", [vec![Value::Int(8), Value::Int(9)]])
        .is_err());
    assert_eq!(db.run("?- link(X, Y).").unwrap()[0].rows.len(), 3);
    db.run(".rel link(a: int, b: int) delete link(1, _).")
        .unwrap();
    db.run("link(4, 5).").unwrap();
    // It had a history all along.
    db.run(decl).unwrap();
    assert_eq!(db.run("?- link(X, Y) as of 1.").unwrap()[0].rows.len(), 3);
    assert!(db.run("link(9, 9).").is_err());
    let e = db
        .run(".rel link(a: int, b: text)")
        .unwrap_err()
        .to_string();
    assert!(e.contains("declared twice"), "{e}");
}

#[test]
fn stored_results() {
    let file = std::env::temp_dir().join(format!("dl-store-{}.db", std::process::id()));
    let path = file.to_str().unwrap();
    let open = || Db::open(TursoConn::open(path).unwrap()).unwrap();
    let mut db = open();
    let all = |db: &mut Db<TursoConn>, q: &str| show(&db.run(q).unwrap().pop().unwrap().rows);
    // Stored before there is anything to store.
    db.run(
        ".rel link(a: int, b: int) frozen
         to(A, B) :- link(A, B). to(A, C) :- link(A, B), to(B, C).
         .rel far(a: int, b: int, n: int) key a, b merge max(n)
         far(A, B, 1) :- link(A, B). far(A, C, N) :- far(A, B, M), link(B, C), N = M + 1.
         ends(count()) :- to(_, _).
         .store to .store far .store link+ .store ends",
    )
    .unwrap();
    assert!(all(&mut db, "?- to(X, Y).").is_empty());
    db.run("link(1, 2). link(2, 3). link(1, 3).").unwrap();
    assert_eq!(all(&mut db, "?- to(X, 3)."), ["1", "2"]);
    assert!(uses_store(&mut db, "?- to(X, 3)."));
    assert_eq!(all(&mut db, "?- far(1, X, N)."), ["2|1", "3|2"]);
    assert_eq!(all(&mut db, "?- link+(1, X), not to(X, 3)."), ["3"]);
    assert_eq!(all(&mut db, "?- ends(N)."), ["3"]);
    let made = |db: &Db<TursoConn>| {
        let mut n = Vec::new();
        let sql = "SELECT rel, data, rules FROM _dl_stored ORDER BY rel";
        db.conn()
            .query(sql, &[], &mut |r| {
                n.push((r.get_text(0)?, r.get_i64(1)?, r.get_i64(2)?));
                Ok(())
            })
            .unwrap();
        n
    };
    let first = made(&db);
    assert_eq!(first.len(), 4);
    drop(db);

    // Opened again, the rows are still right, so the table is used as it is:
    // here with a row that no rule gives.
    let mut db = open();
    db.conn()
        .execute_batch("INSERT INTO _dl_store_to VALUES (8, 8)")
        .unwrap();
    assert_eq!(all(&mut db, "?- to(X, 8)."), ["8"]);
    assert_eq!(made(&db), first);
    // New rules make new results.
    db.run("to(A, A) :- link(A, _).").unwrap();
    assert_eq!(
        all(&mut db, "?- to(X, Y)."),
        ["1|1", "1|2", "1|3", "2|2", "2|3"]
    );
    assert_eq!(all(&mut db, "?- ends(N)."), ["5"]);
    drop(db);

    // Another program changes what they were made from.
    let conn = TursoConn::open(path).unwrap();
    conn.execute_batch("UPDATE link SET b = 4 WHERE a = 2")
        .unwrap();
    drop(conn);
    let mut db = open();
    assert_eq!(all(&mut db, "?- to(1, X)."), ["1", "2", "3", "4"]);
    assert_eq!(all(&mut db, "?- link+(X, 4)."), ["1", "2"]);

    // A failed program leaves nothing half done.
    assert!(db
        .run("to(A, 9) :- link(A, _). ?- to(1, X). ?- nope(X).")
        .is_err());
    assert_eq!(all(&mut db, "?- to(1, X)."), ["1", "2", "3", "4"]);

    // Thawed, they stay. `as of` looks behind them.
    db.run(".rel link(a: int, b: int) delete link(1, 3).")
        .unwrap();
    assert!(uses_store(&mut db, "?- to(X, 3)."));
    assert_eq!(all(&mut db, "?- to(1, X)."), ["1", "2", "4"]);
    assert_eq!(all(&mut db, "?- to(1, X) as of 1."), ["1", "2", "3", "4"]);
    assert_eq!(all(&mut db, "?- to(1, X)."), ["1", "2", "4"]);
    // Rows that go back to how they were, after changes in one session.
    db.run("link(6, 7).").unwrap();
    assert_eq!(all(&mut db, "?- to(6, X)."), ["6", "7"]);
    let with = made(&db);
    db.run("delete link(6, 7).").unwrap();
    assert!(all(&mut db, "?- to(6, X).").is_empty());
    assert_ne!(made(&db), with);
    // Dropping the rules drops the result.
    db.run("?- to(1, X).").unwrap();
    db.drop_rules("ends").unwrap();
    db.drop_rules("to").unwrap();
    assert_eq!(made(&db).len(), 2);
    drop(db);
    for end in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{path}{end}"));
    }
}

/// `X = X` adds nothing, however X gets its value.
#[test]
fn equal_to_itself() {
    let facts = ".rel n(a: int) n(1). n(2).";
    assert_eq!(ask(facts, "?- X = 2, X = X."), ["2"]);
    assert_eq!(ask(facts, "?- X = X, X = 2."), ["2"]);
    assert_eq!(
        ask(facts, "?- n(X), Y = Y, Y = X + 1, Y = Y."),
        ["1|2", "2|3"]
    );
    assert_eq!(ask(facts, "?- X = X, X = Y, n(Y)."), ["1|1", "2|2"]);
    let e = db().run("?- X = X.").unwrap_err().to_string();
    assert_eq!(
        e,
        "line 1, column 4: `X` has no value: use it in a condition that isn't under `not`"
    );
}

#[test]
fn ints_right_after_a_colon() {
    let mut db = db();
    db.run(".rel n(a: int, b: int) n(a:-9223372036854775808, b:-5).")
        .unwrap();
    let got = db.run("?- n(a: X, b:-5).").unwrap();
    assert_eq!(show(&got[0].rows), ["-9223372036854775808"]);
    // Here `:-` starts a body.
    let got = db.run("r(X) :-5 > X, n(b: X). ?- r(X).").unwrap();
    assert_eq!(show(&got[0].rows), ["-5"]);
}

/// An error says where it is, also when no other condition is left.
#[test]
fn places_of_errors() {
    for (src, at) in [
        ("\n?- X = Y + 1.", "line 2, column 4: `Y` has no value"),
        ("?- X = Y / 0.", "line 1, column 4: "),
        ("r(X, Y) :- X = 1.", "line 1, column 12: `Y` has no value"),
    ] {
        let e = db().run(src).unwrap_err().to_string();
        assert!(e.starts_with(at), "{src}: {e}");
    }
}

/// `0 != 0` is false. It doesn't come from a division.
#[test]
fn zero_is_not_other_than_zero() {
    let facts = ".rel n(a: int) n(0). n(1).";
    for q in [
        "?- 0.0 != 0.0.",
        "?- 0 != 0, n(X).",
        "?- n(X), X = 0, X != 0.",
    ] {
        assert!(ask(facts, q).is_empty(), "{q}");
    }
    for q in ["?- X = 1 / Y, Y = 0.", "?- n(X), X = 0, Y = 1 / X, 0 != 0."] {
        let e = db().run(&format!("{facts} {q}")).unwrap_err();
        assert_eq!(e.message, "this divides by zero", "{q}");
    }
}

/// The rule that starts the recursion gives only pairs of equal values.
#[test]
fn doubling_from_a_repeated_variable() {
    let facts = ".rel n(a: int) n(0). n(1).
        p(N, N) :- n(N). p(A, C) :- p(A, B), p(B, C).
        .rel q(a: int, b: int, d: int) key a, b merge min(d)
        q(N, N, 1) :- n(N). q(A, C, D) :- q(A, B, E), q(B, C, F), D = E + F.";
    assert_eq!(ask(facts, "?- p(X, Y)."), ["0|0", "1|1"]);
    assert_eq!(ask(facts, "?- p(0, Y)."), ["0"]);
    assert_eq!(ask(facts, "?- q(X, Y, D)."), ["0|0|1", "1|1|1"]);
}

#[test]
fn arithmetic() {
    assert_eq!(ask("", "?- X = 2 + 3 * 4 - 6 / 2."), ["11"]);
    assert_eq!(ask("", "?- X = (2 + 3) * -4."), ["-20"]);
    assert_eq!(
        ask("", "?- X = 7 / 2, Y = -7 / 2, Z = 7 / 2.0."),
        ["3|-3|3.5"]
    );
    // A real column stays real, though its table holds 2 as a whole number.
    assert_eq!(
        ask(SHOP, "?- item(id: 1, price: P), Q = P / 4."),
        ["2.0|0.5"]
    );
    // No value, so no match, on either side of `not`.
    let n = ".rel n(a: int) n(0). n(2).";
    assert_eq!(ask(n, "?- n(X), Y = 4 / X."), ["2|2"]);
    assert_eq!(ask(n, "?- n(X), not n(Y), Y = 6 / X."), ["2|3"]);
    // Even if the result isn't used.
    assert_eq!(ask(n, "p(X) :- n(X), Y = 4 / X. ?- p(X)."), ["2"]);
    assert!(error(n, "p(X) :- n(X), Y = X / 0.").contains("divides by zero"));
}

const SALES: &str = "
    .rel sale(id: int, shop: text, item: text, n: int, price: real) key id
    .rel shop(name: text, town: text)
    sale(1, north, tea, 2, 1.5). sale(2, north, tea, 2, 1.5). sale(3, north, cake, 1, 4).
    sale(4, south, tea, 5, 1.5).
    shop(north, york). shop(north, leeds). shop(south, york).";

#[test]
fn sums_and_counts() {
    // Two sales of 2 are 4, though the values are the same.
    let q = "t(S, sum(N), count(), count(I)) :- sale(shop: S, item: I, n: N). ?- t(S, A, B, C).";
    assert_eq!(ask(SALES, q), ["north|5|3|2", "south|5|1|1"]);
    // Every way counts here, too, and it is always a real.
    let q = "t(S, avg(N), avg(P)) :- sale(shop: S, n: N, price: P). ?- t(S, A, B).";
    assert_eq!(
        ask(SALES, q),
        [
            "north|1.6666666666666667|2.3333333333333335",
            "south|5.0|1.5"
        ]
    );
    assert!(ask(SALES, "t(avg(N)) :- sale(item: jam, n: N). ?- t(N).").is_empty());
    let q = "t(sum(N * P), min(P), max(N)) :- sale(n: N, price: P). ?- t(A, B, C).";
    assert_eq!(ask(SALES, q), ["17.5|1.5|5"]);
    // A group with no matches has no row, not a zero.
    assert!(ask(SALES, "t(count()) :- sale(item: jam). ?- t(N).").is_empty());
    // Two stands in York must not double what north sold.
    let stands = ".rel stand(shop: text, town: text, n: int)
        stand(north, york, 1). stand(north, york, 2).";
    let q = format!("{stands} t(S, sum(N)) :- sale(shop: S, n: N). ?- t(S, N), stand(S, york, _).");
    assert_eq!(ask(SALES, &q), ["north|5"]);
    let q = "t(S, avg(N)) :- sale(shop: S, n: N). ?- t(S, A), A > 2.";
    assert_eq!(ask(SALES, q), ["south|5.0"]);
    // Nulls don't count.
    let q =
        ".rel n(a: int, b: int?) key a n(1, 2). n(2, null). n(3, 3). t(avg(B), count()) :- n(b: B).
             ?- t(A, B).";
    assert_eq!(ask("", q), ["2.5|2"]);
    let mut db = db();
    db.run(SALES).unwrap();
    db.run("t(S, sum(N)) :- sale(shop: S, n: N). many(S) :- t(S, N), N > 4.")
        .unwrap();
    assert!(db
        .explain("?- t(north, N).")
        .unwrap()
        .contains("\"shop\" = $k0"));
    assert_eq!(
        show(&db.run("?- many(S), not shop(S, leeds).").unwrap()[0].rows),
        ["south"]
    );
    // A limit on the sum is for the whole sum.
    assert!(db.run("?- t(S, 2).").unwrap()[0].rows.is_empty());
    let e = error(
        "",
        ".rel n(a: int) n(9223372036854775807). n(1). t(sum(N)) :- n(N). ?- t(N).",
    );
    assert!(e.contains("too large"), "{e}");
    // Not so for the average, unless what it is of has no room.
    let big = ".rel n(a: int) n(9223372036854775807). n(9223372036854775805).";
    let q = "t(avg(N)) :- n(N). ?- t(N).";
    assert_eq!(ask(big, q), ["9.223372036854776e18"]);
    let e = error("", &format!("{big} t(avg(N * 2)) :- n(N). ?- t(N)."));
    assert!(e.contains("too large"), "{e}");
    // It is a real for the rules that read it.
    let q = ".rel n(a: int) n(1). n(2). t(avg(N)) :- n(N). half(X) :- t(A), X = A / 2. ?- half(X).";
    assert_eq!(ask("", q), ["0.75"]);
}

#[test]
fn changes() {
    let mut db = db();
    db.run(SALES).unwrap();
    let mut run = |src: &str| {
        let a = db.run(src).unwrap();
        (
            db.changed(),
            a.first().map(|a| show(&a.rows)).unwrap_or_default(),
        )
    };
    assert_eq!(
        run("delete sale(item: cake). ?- sale(id: I)."),
        (1, vec!["1".into(), "2".into(), "4".into()])
    );
    assert_eq!(run("delete sale(item: cake).").0, 0);
    // By a condition, with values worked out from the old ones.
    let up =
        "update sale(id: I, price: Q) :- sale(id: I, shop: S, price: P), shop(S, leeds), Q = P * 2.
              ?- sale(id: I, price: P).";
    assert_eq!(
        run(up),
        (2, vec!["1|3.0".into(), "2|3.0".into(), "4|1.5".into()])
    );
    // The same values again change nothing.
    assert_eq!(run("update sale(id: 4, n: 5, price: 1.5).").0, 0);
    // In the order written: this replaces a row.
    let swap = "delete sale(id: 4). sale(4, south, jam, 1, 2). ?- sale(id: 4, item: X).";
    assert_eq!(run(swap), (2, vec!["jam".into()]));
    // By position, `_` leaves a column alone.
    let q = "update sale(4, _, tea, _, _). ?- sale(4, A, B, C, D).";
    assert_eq!(run(q), (1, vec!["south|tea|1|2.0".into()]));
    let a = db
        .run_with(
            "delete sale(id: $id). ?- sale(id: X).",
            &[("id", Value::Int(1))],
        )
        .unwrap();
    assert_eq!(show(&a[0].rows), ["2", "4"]);
}

#[test]
fn changes_to_many_rows() {
    let mut db = db();
    db.run(SHOP).unwrap();
    db.run(".rel other(id: int, v: int) key id other(1, 1). other(2, 2).")
        .unwrap();
    let mut run = |src: &str| {
        let a = db.run(src).map_err(|e| e.to_string())?;
        let rows = a.first().map(|a| show(&a.rows)).unwrap_or_default();
        Ok::<_, String>((db.changed(), rows))
    };
    // No condition, but the key is a variable, in part or all of it.
    let q = "update stock(item: 1, shop: S, n: 9). ?- stock(I, S, N).";
    let want = ["1|bath|9", "1|york|9", "2|york|-1"].map(String::from);
    assert_eq!(run(q), Ok((2, want.to_vec())));
    let q = "update item(id: I, name: x). ?- item(id: I, name: N).";
    let want = ["1|x", "2|x", "3|x"].map(String::from);
    assert_eq!(run(q), Ok((3, want.to_vec())));
    // A failed one leaves nothing for the next to pick up.
    let big = "update stock(I, S, M) :- stock(I, S, N), M = N * 9223372036854775807.";
    assert!(run(big).unwrap_err().contains("too large"));
    let two = "update stock(I, S, M) :- stock(I, S, _), other(M, _).";
    assert!(run(two).unwrap_err().contains("two different values"));
    let q = "update other(id: I, v: W) :- other(I, V), V > 1, W = V + 1. ?- other(I, V).";
    assert_eq!(run(q), Ok((1, vec!["1|1".into(), "2|3".into()])));
    // The same values again aren't a change.
    let q = "update other(id: I, v: V) :- other(I, V).";
    assert_eq!(run(q), Ok((0, Vec::new())));
    assert_eq!(run("?- stock(2, S, N)."), Ok((0, vec!["york|-1".into()])));
}

#[test]
fn looking_back() {
    let file = std::env::temp_dir().join(format!("dl-{}.db", std::process::id()));
    let path = file.to_str().unwrap();
    let mut db = Db::open(TursoConn::open(path).unwrap()).unwrap();
    db.run(FAMILY).unwrap();
    db.run("up(A, B) :- parent(A, B). up(A, C) :- parent(A, B), up(B, C).")
        .unwrap();
    db.run("parent(cat, eve). delete parent(ann, bob).")
        .unwrap();
    db.run("parent(ann, bob).").unwrap();
    // Nothing changed, so there is no transaction.
    db.run("parent(ann, bob). ?- parent(X, _).").unwrap();
    let log = db.log().unwrap();
    assert_eq!(log.iter().map(|l| l.0).collect::<Vec<_>>(), [1, 2, 3]);
    drop(db);
    let mut db = Db::open(TursoConn::open(path).unwrap()).unwrap();
    let mut at = |t: &str| show(&db.run(&format!("?- up(ann, X) as of {t}.")).unwrap()[0].rows);
    assert_eq!(at("1"), ["Dan O'Neil", "bob", "cat"]);
    assert!(at("2").is_empty());
    assert_eq!(at("3"), ["Dan O'Neil", "bob", "cat", "eve"]);
    assert_eq!(at(&format!("\"{}\"", log[2].1)).len(), 4);
    assert_eq!(at("\"2100-01-01\"").len(), 4);
    let first: Vec<_> = db
        .run_with("?- parent(_, X) as of $t.", &[("t", Value::Int(1))])
        .unwrap();
    assert_eq!(first[0].rows.len(), 3);
    let e = db
        .run("?- parent(_, X) as of \"2001-01-01\".")
        .unwrap_err()
        .to_string();
    assert!(e.contains("can't go back this far"), "{e}");
    // The first load costs no history rows.
    let mut past = 0;
    db.conn()
        .query("SELECT count(*) FROM _dl_history_parent", &[], &mut |r| {
            past = r.get_i64(0)?;
            Ok(())
        })
        .unwrap();
    assert_eq!(past, 1);
    drop(db);
    for end in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{path}{end}"));
    }
}

#[test]
fn existing_tables() {
    let conn = TursoConn::open(":memory:").unwrap();
    conn.execute_batch(
        "CREATE TABLE Artist (ArtistId INTEGER PRIMARY KEY NOT NULL, Name NVARCHAR(120));
         CREATE TABLE \"Order Details\" (\"OrderId\" INTEGER NOT NULL,
            Artist INT NOT NULL REFERENCES Artist (ArtistId), Price NUMERIC(10, 2), Pic BLOB,
            PRIMARY KEY (\"OrderId\", Artist));
         CREATE TABLE visit (who TEXT, at TEXT, note TEXT);
         INSERT INTO Artist VALUES (1, 'Ann'), (2, NULL);
         INSERT INTO \"Order Details\" VALUES (1, 1, 5, x'00'), (1, 2, 2.5, NULL), (2, 1, 1, NULL);
         INSERT INTO visit VALUES ('x', 'mon', NULL), ('x', 'mon', NULL), ('y', 'tue', 'hi');",
    )
    .unwrap();
    let mut db = Db::open(conn).unwrap();
    let text = db.propose().unwrap();
    assert_eq!(
        text,
        ".rel artist(artist_id \"ArtistId\": int, name \"Name\": text?) key artist_id table \"Artist\"\n\
         .rel order_details(\n    order_id \"OrderId\": int,\n    artist \"Artist\": artist,\n    \
         price \"Price\": real,\n    pic \"Pic\": bytes?\n) key order_id, artist table \"Order Details\"\n\
         .rel visit(who: text, at: text, note: text?) table \"visit\"\n"
    );
    db.run(&text).unwrap();
    assert_eq!(db.propose().unwrap(), "");
    let mut ask = |q: &str| show(&db.run(q).unwrap().pop().unwrap().rows);
    // 5 is stored as a whole number, yet half of it is 2.5.
    let half = "?- order_details(1, A, P, _), artist(A, N), H = P / 2.";
    assert_eq!(ask(half), ["1|5.0|Ann|2.5"]);
    // Repeated rows are one fact.
    assert_eq!(
        ask("n(W, count()) :- visit(who: W). ?- n(W, N)."),
        ["x|1", "y|1"]
    );
    assert_eq!(
        ask("visit(x, mon, null). visit(z, wed, null). ?- visit(who: W)."),
        ["x", "y", "z"]
    );
    assert_eq!(ask("delete visit(who: x). ?- visit(who: W)."), ["y", "z"]);
    let q = "artist(3, \"Cy\"). order_details(2, 3, 9, null). update artist(2, bo).
             ?- order_details(artist: A, price: P), artist(A, N).";
    assert_eq!(ask(q), ["1|1.0|Ann", "1|5.0|Ann", "2|2.5|bo", "3|9.0|Cy"]);
    // 1 / 2 isn't zero here, though the table holds whole numbers.
    let q = "update order_details(order_id: 2, artist: 1, price: 2). ?- order_details(2, 1, B, _), A = 1.0, C = 3 / (A / B).";
    assert_eq!(ask(q), ["2.0|1.0|6.0"]);
    let q = "?- order_details(2, 1, B, _), order_details(2, 3, A, _), C = 3 / (B / A), C > 13.";
    assert_eq!(ask(q), ["2.0|9.0|13.5"]);
    let e = db.run("?- artist(A, N) as of 1.").unwrap_err().to_string();
    assert!(e.contains("uses an existing table"), "{e}");

    // A declaration that the table contradicts.
    let mut refused = |decl: &str, why: &str| {
        let e = db.run(decl).unwrap_err().to_string();
        assert!(e.contains(why), "{decl}\n  gave: {e}");
    };
    refused(
        ".rel v(who: text, note: text) table \"visit\"",
        "a row with null; add `?`",
    );
    refused(
        ".rel v(who: text) key who table \"visit\"",
        "doesn't keep that key unique",
    );
    refused(
        ".rel v(who: int) table \"visit\"",
        "stores everything in that column as text",
    );
    refused(
        ".rel v(o \"OrderId\": int, p \"Price\": int) table \"Order Details\"",
        "a row with 2.5",
    );
    refused(
        ".rel artist2(name \"Nme\": text) table \"Artist\"",
        "no column `Nme`",
    );
    refused(".rel visit2(a: int) table \"_dl_source\"", "no column `a`");
}

/// The table compares texts without case. Datalog doesn't.
#[test]
fn existing_table_without_case() {
    let conn = TursoConn::open(":memory:").unwrap();
    conn.execute_batch(
        "CREATE TABLE who (id INTEGER PRIMARY KEY, name TEXT COLLATE NOCASE, boss TEXT);
         CREATE TABLE pair (a TEXT COLLATE NOCASE, b TEXT);
         CREATE INDEX by_name ON who (name);
         INSERT INTO who VALUES (1, 'ann', 'bo'), (2, 'Ann', 'ann'), (3, 'bo', 'Bo');
         INSERT INTO pair VALUES ('x', 'y'), ('X', 'y'), ('y', 'z'), ('Y', 'q'), ('x', 'y');",
    )
    .unwrap();
    let mut db = Db::open(conn).unwrap();
    db.run(
        ".rel who(id: int, name: text, boss: text) key id table \"who\"
         .rel pair(a: text, b: text) table \"pair\"
         n(count(), W) :- who(_, W, _).
         c(A, count()) :- pair(A, _).
         to(A, B) :- pair(A, B). to(A, C) :- to(A, B), pair(B, C).",
    )
    .unwrap();
    let mut ask = |q: &str| show(&db.run(q).unwrap().pop().unwrap().rows);
    assert_eq!(ask("?- who(I, ann, _)."), ["1"]);
    assert_eq!(ask("?- who(I, N, _), who(J, _, N)."), ["1|ann|2", "3|bo|1"]);
    assert_eq!(ask("?- n(C, W)."), ["1|Ann", "1|ann", "1|bo"]);
    assert_eq!(ask("?- c(W, C)."), ["X|1", "Y|1", "x|1", "y|1"]);
    assert_eq!(ask("?- to(x, B)."), ["y", "z"]);
    assert_eq!(ask("?- pair+(x, B)."), ["y", "z"]);
    assert_eq!(ask("?- who(I, N, _), not pair(N, _), N < a."), ["2|Ann"]);
    assert_eq!(ask("pair(\"X\", \"Y\"). ?- pair(X, \"Y\")."), ["X"]);
    assert_eq!(ask("update who(1, \"ANN\", _). ?- who(1, N, _)."), ["ANN"]);
    assert_eq!(
        ask("update who(I, bo, _) :- who(I, \"ANN\", _). ?- who(I, bo, _)."),
        ["1", "3"]
    );
    assert_eq!(
        ask("delete who(_, ann, _). delete who(_, \"Ann\", _). ?- who(I, _, _)."),
        ["1", "3"]
    );
}

/// An int that goes too far is refused in conditions too. SQL would go on with
/// a rounded real, which can be equal to another number.
#[test]
fn too_large_in_conditions() {
    let facts = ".rel n(a: int, b: int) n(-9223372036854775808, 1). n(9223372036854775807, 2).
        n(3, 4). less(X - 1) :- n(X, _).";
    for q in [
        "?- n(X, _), X <= X - 1.",
        "?- n(X, _), Y = X - 1, n(Y, _).",
        "?- n(X, _), Y = X - 1, not n(Y, _).",
        "?- less(X), n(X, _).",
        "?- 9223372036854775807 + 1 > 5.",
        "?- n(X, 2), n(Y, 4), X + Y > 5.",
    ] {
        let e = db().run(&format!("{facts} {q}")).unwrap_err();
        assert_eq!(
            e.message,
            "a calculation gave a number too large for an int, or a date or time outside the \
             years 1 to 9999",
            "{q}"
        );
    }
    let facts = ".rel n(a: int, b: int) n(9223372036854775806, 1). n(3, 4).";
    assert_eq!(
        ask(facts, "?- n(X, Y), X < X + 1."),
        ["3|4", "9223372036854775806|1"]
    );
    assert_eq!(ask(facts, "?- 5 < 1 + 5, n(X, Y), X + 1 = 4."), ["3|4"]);
    assert_eq!(
        ask(facts, "?- n(X, Y), Z = Y + 0.5, Z < 2."),
        ["9223372036854775806|1|1.5"]
    );
}

/// Going from 1 takes away too much on the way to 9, which doesn't lead to 0.
#[test]
fn too_large_only_from_the_caller() {
    let facts = ".rel g(a: int, b: int, w: int)
        g(1, 4, 2). g(4, 9, 9223372036854775807). g(0, 7, 1).
        .rel d(a: int, b: int, c: int) key a, b merge max(c)
        d(0, 0, 0) :- g(_, _, _). d(I, K, M - L) :- d(J, K, M), g(I, J, L).";
    assert!(ask(facts, "?- d(1, _, _).").is_empty());
}

/// The caller knows two columns that depend on each other, and the rule that
/// ends the recursion fixes one of them.
#[test]
fn two_known_columns() {
    let facts = ".rel g(k: text, a: int, b: int) g(b, 0, 3). g(c, 3, 3).
        d(0, 0, 3) :- g(_, _, _). d(J, 0, I) :- g(_, _, K), d(J, K, I).
        e(1) :- g(b, J, I), d(_, J, I).";
    assert_eq!(ask(facts, "?- g(b, J, I), d(_, J, I)."), ["0|3"]);
    assert_eq!(ask(facts, "?- e(X)."), ["1"]);
    assert!(ask(facts, "?- not e(_).").is_empty());
    assert!(ask(facts, "?- g(c, J, I), d(_, J, I).").is_empty());
}

#[test]
fn others_may_drop_an_index() {
    let file = std::env::temp_dir().join(format!("dl-index-{}.db", std::process::id()));
    let path = file.to_str().unwrap();
    let conn = TursoConn::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE link (a INTEGER, b INTEGER); CREATE INDEX theirs ON link (b);
         INSERT INTO link VALUES (1, 2), (2, 3);",
    )
    .unwrap();
    let mut db = Db::open(conn).unwrap();
    let rules = ".rel link(a: int, b: int) table \"link\"
                 to(A, B) :- link(A, B). to(A, C) :- link(A, B), to(B, C).";
    db.run(rules).unwrap();
    db.conn().execute_batch("DROP INDEX theirs").unwrap();
    drop(db);
    let mut db = Db::open(TursoConn::open(path).unwrap()).unwrap();
    assert_eq!(show(&db.run("?- to(1, X).").unwrap()[0].rows), ["2", "3"]);
    drop(db);
    for end in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{path}{end}"));
    }
}

#[test]
fn yes_no_queries() {
    assert_eq!(ask(FAMILY, "?- parent(ann, bob)."), [""]);
    assert!(ask(FAMILY, "?- parent(ann, cat).").is_empty());
    assert_eq!(ask(FAMILY, "?- not parent(ann, cat)."), [""]);
    assert!(ask(FAMILY, "?- not parent(_, _).").is_empty());
}

#[test]
fn not_and_comparisons() {
    assert_eq!(
        ask(FAMILY, "?- parent(_, X), not parent(X, _)."),
        ["Dan O'Neil"]
    );
    assert_eq!(
        ask(SHOP, "?- item(name: N, price: P), P < 5."),
        ["cup|4.0", "tea|2.0"]
    );
    assert_eq!(
        ask(SHOP, "?- stock(I, S, N), N >= 0, S != bath."),
        ["1|york|5"]
    );
    assert_eq!(ask(SHOP, "?- stock(item: I, n:-1)."), ["2"]);
    let unsold = "sold(I) :- stock(item: I). ?- item(id: I), not sold(I).";
    assert_eq!(ask(SHOP, unsold), ["3"]);
}

#[test]
fn repeated_variables_and_constants_in_heads() {
    let pairs = ".rel p(a: int, b: int) p(1, 1). p(1, 2). p(2, 2).";
    assert_eq!(ask(pairs, "?- p(X, X)."), ["1", "2"]);
    let heads = "same(X, X) :- p(X, _). tag(one, X) :- p(1, X). tag(two, X) :- p(2, X).";
    assert_eq!(ask(pairs, &format!("{heads} ?- same(1, X).")), ["1"]);
    assert!(ask(pairs, &format!("{heads} ?- same(1, 2).")).is_empty());
    assert_eq!(ask(pairs, &format!("{heads} ?- tag(two, X).")), ["2"]);
    assert!(ask(pairs, &format!("{heads} ?- tag(three, X).")).is_empty());
    assert_eq!(ask(pairs, "?- p(X, Y), X = Y, Y = 2."), ["2|2"]);
}

#[test]
fn nulls_are_never_variables() {
    assert_eq!(ask(SHOP, "?- item(id: I, parent: P)."), ["2|1"]);
    assert_eq!(ask(SHOP, "?- item(id: I, parent: null)."), ["1", "3"]);
    assert_eq!(ask(SHOP, "?- item(id: I, parent: _)."), ["1", "2", "3"]);
    assert_eq!(
        ask(SHOP, "?- item(id: I), not item(id: I, parent: null)."),
        ["2"]
    );
}

#[test]
fn relations_are_sets_and_keys_are_unique() {
    let mut db = db();
    db.run(FAMILY).unwrap();
    db.run(SHOP).unwrap();
    // Running a program again changes nothing.
    db.run(FAMILY).unwrap();
    db.run(SHOP).unwrap();
    assert_eq!(db.run("?- parent(_, X).").unwrap()[0].rows.len(), 3);

    let e = db.run("item(1, coffee, 2, null, true).").unwrap_err();
    assert!(
        e.to_string().contains("different row with key id: 1"),
        "{e}"
    );
    // Two such rows in one program, too.
    let e = db.run("stock(3, bath, 1). stock(3, bath, 2).").unwrap_err();
    assert!(e.to_string().contains("key item: 3, shop: bath"), "{e}");
    assert!(db.run("?- stock(3, _, N).").unwrap()[0].rows.is_empty());
}

#[test]
fn parameters() {
    let mut db = db();
    db.run(FAMILY).unwrap();
    let hostile = "x'); DROP TABLE parent; --";
    db.run_with(
        "parent($a, $b).",
        &[("a", hostile.into()), ("b", "eve".into())],
    )
    .unwrap();
    let a = db
        .run_with("?- parent($who, X).", &[("who", hostile.into())])
        .unwrap();
    assert_eq!(show(&a[0].rows), ["eve"]);
    let a = db
        .run_with("?- grandparent($who, X).", &[("who", "ann".into())])
        .unwrap();
    assert_eq!(show(&a[0].rows), ["cat"]);

    for (src, given, want) in [
        (
            "?- parent($who, X).",
            vec![],
            "no value was given for `$who`",
        ),
        (
            "?- parent($who, X).",
            vec![("who", Value::Int(1))],
            "`$who` must be text",
        ),
        (
            "?- parent(ann, X).",
            vec![("who", "ann".into())],
            "no parameter `$who`",
        ),
        (
            "r(X) :- parent($who, X).",
            vec![],
            "stored rule can't use a parameter",
        ),
    ] {
        let e = db.run_with(src, &given).unwrap_err().to_string();
        assert!(e.contains(want), "{src}: {e}");
    }
}

#[test]
fn everything_is_stored_and_a_failure_leaves_nothing() {
    let conn = TursoConn::open(":memory:").unwrap();
    let mut first = Db::open(conn.reconnect().unwrap()).unwrap();
    first.run(FAMILY).unwrap();
    let e = first
        .run(".rel extra(a: int) extra(1). lone(X) :- extra(X). parent(ann, zed). ?- nope(X).")
        .unwrap_err();
    assert!(e.to_string().contains("unknown relation `nope`"), "{e}");
    assert!(first.run("?- extra(X).").is_err());
    assert_eq!(
        show(&first.run("?- parent(ann, X).").unwrap()[0].rows),
        ["bob"]
    );
    // The failed names are free again.
    first.run(".rel lone(a: int) lone(7).").unwrap();
    drop(first);

    let mut again = Db::open(conn).unwrap();
    assert_eq!(
        show(&again.run("?- grandparent(ann, X).").unwrap()[0].rows),
        ["cat"]
    );
    assert_eq!(show(&again.run("?- lone(X).").unwrap()[0].rows), ["7"]);
    assert_eq!(again.drop_rules("grandparent").unwrap(), 1);
    assert!(again.run("?- grandparent(ann, X).").is_err());
}

#[test]
fn statement_order_does_not_matter() {
    let backwards = "?- g(ann, X). g(A, C) :- h(A, B), p(B, C). p(ann, bob). \
                     h(A, B) :- p(A, B). p(bob, cat). .rel p(a: text, b: text)";
    let a = db().run(backwards).unwrap();
    assert_eq!(show(&a[0].rows), ["cat"]);
}

#[test]
fn names_that_are_sql_words() {
    let s = r#".rel order(group: int, select: text, from: order?) key group
        order(1, "a", null). order(2, "b", 1).
        where(X) :- order(from: G, select: X), order(group: G)."#;
    assert_eq!(ask(s, "?- where(X)."), ["b"]);
}

#[test]
fn bulk_insert() {
    let mut db = db();
    db.run(SHOP).unwrap();
    let row = |i: i64| {
        vec![
            Value::Int(1),
            format!("s{}", i % 400).as_str().into(),
            Value::Int(7),
        ]
    };
    assert_eq!(db.insert("stock", (0..1000).map(row)).unwrap(), 400);
    assert_eq!(db.run("?- stock(1, S, 7).").unwrap()[0].rows.len(), 400);
    let bad = vec![vec![Value::Int(1), Value::Null, Value::Int(7)]];
    let e = db.insert("stock", bad).unwrap_err().to_string();
    assert!(e.contains("stock.shop needs a value"), "{e}");
}

#[test]
fn constants_reach_the_rules() {
    let mut db = db();
    db.run(
        ".rel move(id: int, name: text) key id
         .rel learns(who: int, move: move, level: int)
         can(P, M) :- learns(P, M, _).",
    )
    .unwrap();
    // The caller's atom that picks the move is in both callee and caller, and
    // the two calls share one table.
    let q = "?- can(A, M), can(B, M), A < B, move(id: M, name: surf).";
    let sql = db.explain(q).unwrap();
    assert_eq!(sql.matches("AS MATERIALIZED").count(), 1, "{sql}");
    assert_eq!(sql.matches("\"move\" AS t").count(), 2, "{sql}");
    db.set_pushdown(false);
    assert_eq!(db.explain(q).unwrap().matches("\"move\" AS t").count(), 1);
}

#[test]
fn errors_say_where_and_why() {
    let cases = [
        // Recursion.
        (
            "p(X) :- p(X), parent(X, _).",
            "every rule for `p` needs `p` to have rows already",
        ),
        (
            "p(X) :- parent(X, _), not q(X). q(X) :- p(X).",
            "`p` depends on `not q`, which depends on `p`",
        ),
        (
            "p(X) :- parent(X, _). p(1) :- p(_).",
            "column 1 of `p` is int here, but text in another rule",
        ),
        (
            "n(X) :- X = 1. n(Y) :- n(X), Y = X + 1. ?- n(X).",
            "`n` still had new rows after 50 rounds",
        ),
        // Merge.
        (".rel d(a: int, b: int) merge min(b)", "needs every column except `b` in the key"),
        (".rel d(a: int, b: bool) key a merge min(b)", "`b` can't be merged"),
        (
            ".rel d(a: int, b: int) key a merge min(b) d(1, 2).",
            "rules compute it and it can't hold facts",
        ),
        (
            ".rel d(a: int, b: int) key a merge min(b) .rel t(d: d)",
            "can't refer to `d`",
        ),
        (
            ".rel d(a: int, b: int) key a merge min(b) d(1, 0) :- X = 1. d(2, 5 - C) :- d(1, C).",
            "`C` may change to a smaller one",
        ),
        (
            ".rel d(a: int, b: int) key a merge min(b) d(1, 0) :- X = 1. d(2, 5) :- d(1, C), C > 3.",
            "be tested with `<` or `<=`",
        ),
        (
            ".rel d(a: int, b: int) key a merge max(b) d(1, 0) :- X = 1. d(C, 5) :- d(1, C).",
            "`C` may change to a larger one",
        ),
        (
            ".rel d(a: int, b: int) key a merge min(b) d(1, 0) :- X = 1. \
             d(X, 1) :- p(X). p(X) :- d(X, _).",
            "so `p` needs one too",
        ),
        // Arithmetic.
        ("?- stock(n: N), M = N / 0.", "divides by zero"),
        ("?- stock(n: N), M = (N + 1.", "expected `)`"),
        // Stored results.
        (".store parent", "holds facts, so it is stored already"),
        (".store item+", "write a rule for the path, and store that"),
        (".store nope", "there are no rules for `nope`"),
        (".rel d(a: int, n: int) key a merge min(n) frozen", "be frozen"),
        // Paths.
        ("?- stock+(X, Y).", "name the two to follow, as in `stock+(item: A, n: B)`"),
        ("?- item+(id: X, name: Y).", "can't take a second step"),
        ("?- parent+(X).", "give it two columns"),
        ("?- item+(id: X, boss: Y).", "has no column `boss`"),
        ("parent+(ann, bob).", "can only be a condition"),
        ("x+(A, B) :- parent(A, B).", "can only be a condition"),
        ("a(X, Y) :- parent(X, Y), not a+(X, Y).", "neither could be worked out first"),
        // Sums and counts.
        ("?- stock(n: sum(N)).", "sums and counts go in a rule's head"),
        ("t(sum(N)) :- item(name: N).", "`sum` needs numbers, not text"),
        ("t(avg(N)) :- item(name: N).", "`avg` needs numbers, not text"),
        ("t(avg(_)) :- parent(_, _).", "give the value to use"),
        ("?- stock(n: avg(N)).", "sums and counts go in a rule's head"),
        (
            "t(1.0) :- parent(_, _). t(avg(N)) :- t(N).",
            "a relation of its own with a single rule",
        ),
        ("t(count(_)) :- parent(_, _).", "or write `count()`"),
        (
            "t(count()) :- parent(_, _). t(sum(N)) :- stock(n: N).",
            "a relation of its own with a single rule",
        ),
        (
            "t(1) :- parent(_, _). t(sum(N)) :- t(N).",
            "a relation of its own with a single rule",
        ),
        (
            "s(1) :- parent(_, _). s(N) :- t(N). t(sum(N)) :- s(N).",
            "declare it with `merge`",
        ),
        // Changes.
        ("delete grandparent(ann, _).", "comes from rules"),
        ("delete parnt(ann, _).", "unknown relation `parnt`"),
        ("delete parent(X + 1, _).", "do arithmetic in a condition"),
        ("update parent(ann, bob).", "`parent` has no key"),
        ("update item(name: tea).", "give the key column `id`"),
        ("update item(id: 1).", "at least one column to change"),
        ("update item(id: 1, name: null).", "this column is never null"),
        ("update item(id: 9, name: tea).", "no row with this key"),
        (
            "update item(id: 1, name: N) :- parent(N, _).",
            "one row of `item` two different values",
        ),
        // Looking back.
        ("?- parent(X, _) as of 99.", "transaction 99 hasn't happened"),
        ("?- parent(X, _) as of 0.", "starts at transaction 1, so it can't go back"),
        ("?- parent(X, _) as of yesterday.", "isn't a time"),
        (
            ".rel n(a: int) no history n(1). ?- n(X) as of 1.",
            "declared with `no history`",
        ),
        (".rel n(a: int) table \"nope\"", "there is no table `nope`"),
        (".rel n(a \"A\": int)", "only for a column of an existing table"),
        (".rel n(a: int) table \"_dl_tx\"", "has no column `a`"),
        ("?- item(name: N), M = N + 1.", "`+` needs numbers, not text"),
        ("?- X = Y + 1.", "`Y` has no value"),
        ("?- item(id: N), stock(N + 1, _, _).", "do arithmetic in a condition of its own"),
        ("?- X = 9223372036854775807 + 1.", "too large for an int"),
        // Safety.
        ("r(X, Y) :- parent(X, _).", "`Y` has no value"),
        ("?- X < 3.", "`X` has no value"),
        ("?- X = X.", "`X` has no value"),
        (
            "?- item(id: X), not stock(X, S, _).",
            "`S` appears only under `not`",
        ),
        (
            "r(_) :- parent(_, _).",
            "`_` can't be used in a rule's head",
        ),
        ("parent(ann, X).", "a fact can't contain a variable"),
        // Types.
        (
            "?- stock(item: tea).",
            "which is an id of item (int). To pick one by its text",
        ),
        (
            "?- item(id: X, name: X).",
            "`X` is an id of item (int) elsewhere, but item.name is text",
        ),
        ("?- item(name: N), N < 3.", "can't compare text with int"),
        ("?- item(sale: S), S < true.", "no order"),
        (
            "item(9, x, cheap, null, true).",
            "`cheap` doesn't fit item.price, which is real",
        ),
        (
            "item(9, x, 1, null, 1).",
            "`1` doesn't fit item.sale, which is bool",
        ),
        ("item(id: 9).", "item.name needs a value"),
        (
            "v(1) :- parent(_, _). v(a) :- parent(_, _).",
            "column 1 of `v` is text here",
        ),
        // Names and shapes.
        ("?- parnt(X, Y).", "unknown relation `parnt`"),
        ("likes(ann, tea).", ".rel likes(…: text, …: text)"),
        ("?- parent(X).", "`parent` has 2 columns, but 1 are given"),
        (
            "?- item(cost: X).",
            "`item` has no column `cost`; it has id, name",
        ),
        ("?- grandparent(a: X).", "give its columns by position"),
        (
            "?- parent(ann, child: X).",
            "every column by name, or every column by position",
        ),
        ("?- item(name: null).", "this column is never null"),
        ("?- item(id: I, id: J).", "given twice"),
        (".rel parent(a: int)", "declared twice, differently"),
        (".rel paRent(a: int)", "differ only in case"),
        (".rel t(a: int?)", "has no key"),
        (".rel t(a: thing)", "unknown type `thing`"),
        (".rel t(a: stock)", "it needs a key of one column"),
        (
            ".rel a(x: b) key x .rel b(x: a) key x",
            "refers back to itself",
        ),
        // Syntax.
        (
            "?- parent(X, Y)",
            "expected `,`, `order by`, `limit`, `offset`, `as of` or `.`, found the end of the text",
        ),
        ("parent(ann, bob)", "expected `.` to end the fact"),
        ("p(X) :- parent(X, _); parent(_, X).", "write two rules"),
        ("p(X) :- \\+ parent(X, _).", "write `not`"),
        ("?- parent(X, \"open).", "never closed"),
        ("?- parent(f(X), Y).", "nested terms"),
        ("?- Parent(X, Y).", "starts with a lower-case letter"),
        ("?- item(id: 99999999999999999999).", "out of range"),
    ];
    for (program, want) in cases {
        let e = error(&format!("{FAMILY}{SHOP}"), program);
        assert!(e.contains(want), "{program}\n  gave: {e}\n  want: {want}");
    }
    let e = error(FAMILY, "% a comment\n?- parent(ann, X),\n   parnt(X, Y).");
    assert!(e.starts_with("line 3, column 4: "), "{e}");
}

const DEX: &str = r#"
.rel species(id: int, name: text, nick: text?) key id
species(1, jolteon, null). species(2, espeon, eon). species(3, entei, "%"). species(4, "Entei", "50%").
species(5, eon, "É").
"#;

#[test]
fn parts_of_texts() {
    let names = |cond: &str| ask(DEX, &format!("?- species(name: N), {cond}."));
    assert_eq!(names("ends_with(N, eon)"), ["eon", "espeon", "jolteon"]);
    assert_eq!(names("starts_with(N, e)"), ["entei", "eon", "espeon"]);
    assert_eq!(names("contains(N, te)"), ["Entei", "entei", "jolteon"]);
    assert_eq!(names("not contains(N, e)"), Vec::<String>::new());
    assert_eq!(names("not ends_with(N, eon), starts_with(N, e)"), ["entei"]);
    assert_eq!(names("starts_with(jolteon, N)"), ["jolteon"]);
    assert_eq!(
        names("ends_with(jolteon, N)"),
        ["eon", "jolteon"].map(String::from)
    );
    assert_eq!(names("contains(N, \"\")").len(), 5);
    // `%` is a character like any other. A null matches nothing.
    let nick = |cond: &str| ask(DEX, &format!("?- species(id: I, nick: K), {cond}."));
    assert_eq!(nick("contains(K, \"%\")"), ["3|%", "4|50%"]);
    assert_eq!(nick("not contains(K, \"%\")"), ["2|eon", "5|É"]);
    assert_eq!(nick("contains(K, \"é\")"), Vec::<String>::new());
    // Between two columns.
    let both = "?- species(id: I, name: N, nick: K), ends_with(N, K).";
    assert_eq!(ask(DEX, both), ["2|espeon|eon"]);
    assert_eq!(
        ask(DEX, "?- species(id: 3, name: N), B = contains(N, x)."),
        ["entei|false"]
    );
    assert_eq!(ask(DEX, "?- species(id: 1), contains(abc, b)."), [""]);
    assert_eq!(
        ask(DEX, "?- species(id: I), contains(abc, d)."),
        Vec::<String>::new()
    );
}

#[test]
fn typing_mistakes() {
    let near = |cond: &str| ask(DEX, &format!("?- species(name: N), {cond}."));
    assert_eq!(near("distance(N, enteii) <= 2"), ["Entei", "entei"]);
    assert_eq!(near("distance(N, netei) = 1"), ["entei"]);
    assert_eq!(
        near("D = distance(N, entei), D < 2"),
        ["Entei|1", "entei|0"]
    );
    assert_eq!(near("distance(N, entei) + 1 = 2"), ["Entei"]);
    assert_eq!(near("X = N, X != N"), Vec::<String>::new());
    // In rules, sums, recursion, and changes.
    let rules = "near(A, B, D) :- species(name: A), species(name: B), A < B, D = distance(A, B).
        best(A, min(D)) :- near(A, _, D).
        close(A, B) :- species(name: A), species(name: B), distance(A, B) <= 4.
        group(A, B) :- close(A, B).
        group(A, C) :- group(A, B), close(B, C), not contains(C, spe).";
    let q = |q: &str| ask(&format!("{DEX} {rules}"), q);
    assert_eq!(q("?- best(N, D), D < 3."), ["Entei|1"]);
    assert_eq!(q("?- near(entei, jolteon, D)."), ["5"]);
    assert_eq!(
        q("?- group(entei, X)."),
        ["Entei", "entei", "eon", "espeon", "jolteon"]
    );
    let change =
        "update species(id: I, nick: near) :- species(id: I, name: N), distance(N, entei) < 2.
        delete species(id: _, name: N) :- ends_with(N, eon).
        ?- species(id: I, name: N, nick: K).";
    assert_eq!(ask(DEX, change), ["3|entei|near", "4|Entei|near"]);
}

#[test]
fn functions_take_parameters() {
    let mut db = db();
    db.run(DEX).unwrap();
    let src = "?- species(name: N), distance(N, $name) <= $most, not starts_with(N, $not).";
    let mut p = db.prepare(src).unwrap();
    for (name, most, not, want) in [
        ("enteii", 1, "J", vec!["entei"]),
        ("enteii", 2, "E", vec!["entei"]),
        ("espeom", 1, "x", vec!["espeon"]),
    ] {
        let args = [
            ("name", name.into()),
            ("most", most.into()),
            ("not", not.into()),
        ];
        assert_eq!(show(&db.run_with(src, &args).unwrap()[0].rows), want);
        assert_eq!(show(&db.run_prepared(&mut p, &args).unwrap()[0].rows), want);
    }
}

#[test]
fn errors_about_functions() {
    let e = |program: &str| error(DEX, program);
    for (program, want) in [
        ("?- ends_with(N, eon).", "`N` has no value"),
        (
            "?- species(id: 1), not ends_with(N, eon).",
            "`N` has no value",
        ),
        (
            "?- species(id: 1), D = distance(N, eon).",
            "`N` has no value",
        ),
        (
            "?- species(id: I), contains(I, a).",
            "`contains` needs text, not int",
        ),
        (
            "?- species(name: N), contains(N, 5).",
            "`contains` needs text, not int",
        ),
        (
            "?- species(name: N), distance(N, a).",
            "`distance` is a number: compare it",
        ),
        (
            "?- species(name: N), not distance(N, a).",
            "`distance` is a number: compare it",
        ),
        (
            "?- species(name: N), distance(N, a) < b.",
            "can't compare int with text",
        ),
        (
            "?- species(name: N), contains(N, _).",
            "a function takes values and variables",
        ),
        ("?- species(name: N), contains(N).", "expected `,`"),
        (
            "?- species(id: distance(a, b)).",
            "a relation can't hold this",
        ),
        (
            "species(9, contains(a, b), null).",
            "a relation can't hold this",
        ),
        (".rel contains(a: text)", "`contains` is a reserved word"),
        (
            "match(X) :- species(name: X).",
            "`match` is a reserved word",
        ),
        (
            "f(X) :- species(name: N), X = contains(N, a) + 1.",
            "`+` needs numbers, not bool",
        ),
    ] {
        let got = e(program);
        assert!(got.contains(want), "{program}: {got}");
    }
    // What is still being worked out may only be passed on.
    let growing = ".rel best(a: text, b: text) key a merge min(b)
        best(A, B) :- species(name: A, nick: B).
        best(A, B) :- best(_, B), species(name: A), contains(B, A).";
    assert!(e(growing).contains("is still being worked out here"));
}

/// Without a cross product, however the rule is written.
#[test]
fn the_order_of_a_body() {
    let bodies = [
        "a(X), b(Z), e(X, Y), e(Y, Z)",
        "a(X), e(Y, Z), b(Z), e(X, Y)",
        "b(Z), a(X), e(X, Y), e(Y, Z)",
    ];
    for body in bodies {
        let mut db = db();
        db.run(".rel a(x: int) .rel b(x: int) .rel e(x: int, y: int)")
            .unwrap();
        let one = |i: i64| vec![Value::Int(i)];
        db.insert("a", (0..500).map(one)).unwrap();
        db.insert("b", (0..500).map(one)).unwrap();
        db.insert(
            "e",
            (0..500).map(|i| vec![Value::Int(i), Value::Int(i + 1)]),
        )
        .unwrap();
        db.run(&format!(
            "p(X, Z) :- {body}. p(X, Z) :- p(X, Y), p(Y, Z), X > 490."
        ))
        .unwrap();
        // Millions of steps if it pairs every `a` with every `b` and `e`.
        let n = db.run("?- p(X, Y).").unwrap()[0].rows.len();
        assert!(n > 498, "{n}");
    }
}

/// From most of the values, a recursion computes everything instead.
#[test]
fn many_starts() {
    let mut db = db();
    db.run(
        ".rel e(a: int, b: int) .rel tag(k: text, n: int)
         p(A, B) :- e(A, B). p(A, C) :- e(A, B), p(B, C).",
    )
    .unwrap();
    db.insert("e", (0..40).map(|i| vec![Value::Int(i), Value::Int(i + 1)]))
        .unwrap();
    for (k, n) in [("one", 1), ("some", 20), ("most", 21), ("all", 40)] {
        db.insert("tag", (0..n).map(|i| vec![k.into(), Value::Int(i)]))
            .unwrap();
    }
    let q = "?- tag($k, X), p(X, Y).";
    let mut p = db.prepare(q).unwrap();
    for (k, n) in [("one", 40), ("some", 610), ("most", 630), ("all", 820)] {
        // `delete` goes the same way.
        let gone = db
            .what_if(|tx| {
                tx.run_with(
                    "delete e(X, _) :- tag($k, X), p(X, 40).",
                    &[("k", k.into())],
                )?;
                Ok(tx.run("?- e(X, _).")?[0].rows.len())
            })
            .unwrap();
        for few in [0, 32, 1000] {
            db.set_few_starts(few);
            let found = db.run_prepared(&mut p, &[("k", k.into())]).unwrap();
            assert_eq!(found[0].rows.len(), n, "{k}");
        }
        let starts = db.run_with("?- tag($k, X).", &[("k", k.into())]).unwrap();
        assert_eq!(gone, 40 - starts[0].rows.len());
    }
    let plan = db.explain("?- tag(all, X), p(X, Y).").unwrap();
    assert!(plan.contains("more than half of \"a\" in \"e\""), "{plan}");
    // One value needs no counting.
    let plan = db.explain("?- p(7, Y).").unwrap();
    assert!(!plan.contains("more than half"), "{plan}");
    // The other part of a longer path is looked up, not read as a whole.
    db.run("q(A, B) :- e(A, B). q(A, D) :- q(A, B), e(B, C), q(C, D).")
        .unwrap();
    let plan = db.explain("?- q(X, Y).").unwrap();
    assert!(
        plan.contains("USING INDEX sqlite_autoindex__dl_t0_q_1 (c0=?)")
            || plan.contains("USING COVERING INDEX sqlite_autoindex__dl_t0_q_1 (c0=?)"),
        "{plan}"
    );
    // Rows of the past.
    db.set_few_starts(0);
    db.run("delete e(20, _).").unwrap();
    let then = db.run("?- tag(all, X), p(X, Y) as of 5.").unwrap();
    assert_eq!(then[0].rows.len(), 820);
}

#[test]
fn order_and_limit() {
    let mut db = db();
    db.run(
        ".rel item(id: int, name: text, price: real, old: bool?) key id
         item(1, b, 2.5, true). item(2, a, 10.0, false). item(3, \"B\", 2.5, null).
         item(4, \"é\", 0.5, true). item(5, a, 2.5, null).
         cheap(I, P) :- item(id: I, price: P), P < 5.0.
         .rel edge(a: int, b: int) edge(1, 2). edge(2, 3). edge(3, 4).",
    )
    .unwrap();
    let mut ask = |q: &str, params: &[(&str, Value)]| -> Result<Vec<String>, String> {
        let found = db.run_with(q, params).map_err(|e| e.message)?;
        let row = |r: &Vec<Value>| {
            let all: Vec<String> = r.iter().map(Value::to_string).collect();
            all.join("|")
        };
        Ok(found[0].rows.iter().map(row).collect())
    };
    let mut check = |q: &str, want: &[&str]| assert_eq!(ask(q, &[]).unwrap(), want, "{q}");
    // Capitals come first, as everywhere in SQL.
    check("?- item(name: N) order by N.", &["B", "a", "b", "é"]);
    check(
        "?- item(id: I, price: P) order by P desc, I desc limit 3.",
        &["2|10.0", "5|2.5", "3|2.5"],
    );
    // The other columns decide between equals.
    check(
        "?- item(id: I, price: P) limit 3 order by P.",
        &["4|0.5", "1|2.5", "3|2.5"],
    );
    check(
        "?- item(id: I, old: O) order by O asc, I desc.",
        &["2|false", "4|true", "1|true"],
    );
    check(
        "?- cheap(I, _), I != 1 order by I desc limit 2.",
        &["5", "4"],
    );
    check("?- edge+(1, X) order by X desc limit 2.", &["4", "3"]);
    check(
        "?- edge(X, Y), Z = X * Y order by Z desc limit 1.",
        &["3|4|12"],
    );
    check(
        "?- item(name: N), contains(N, a) order by N limit 1.",
        &["a"],
    );
    check("?- item(id: I) order by I limit 0.", &[]);
    // The rows after the first ones, with the words in any order.
    let by = "?- item(id: I, price: P) order by P desc, I desc";
    check(&format!("{by} limit 2 offset 1."), &["5|2.5", "3|2.5"]);
    check("?- item(id: I) offset 3 order by I.", &["4", "5"]);
    check("?- item(id: I) order by I offset 1.", &["2", "3", "4", "5"]);
    check("?- item(id: I) order by I limit 9 offset 4.", &["5"]);
    check("?- item(id: I) order by I limit 9 offset 5.", &[]);
    check("?- item(id: I) order by I limit 0 offset 1.", &[]);
    check("?- item(id: I) order by I offset 0 limit 1.", &["1"]);
    check(
        "?- edge(X, Y), Z = X * Y offset 1 limit 1 order by Z desc as of 1.",
        &["2|3|6"],
    );
    check(
        "?- item(name: N), contains(N, a) offset 0 order by N.",
        &["a"],
    );
    let most = i64::MAX;
    check(
        &format!("?- item(id: I) order by I limit {most} offset 3."),
        &["4", "5"],
    );
    check(
        &format!("?- item(id: I) order by I limit {most} offset {most}."),
        &[],
    );
    check("?- item(id: I) order by I limit 2 as of 1.", &["1", "2"]);
    assert_eq!(ask("?- item(id: I) limit 2.", &[]).unwrap().len(), 2);
    let n = |n: i64| [("n", Value::Int(n))];
    let q = "?- item(id: I) order by I desc limit $n.";
    assert_eq!(ask(q, &n(1)).unwrap(), ["5"]);
    assert_eq!(ask(q, &n(9)).unwrap().len(), 5);
    let mut fails = |q: &str, p: &[(&str, Value)], want: &str| {
        let e = ask(q, p).unwrap_err();
        assert!(e.contains(want), "{q}: {e}");
    };
    fails(q, &n(-1), "`limit` needs a number that isn't negative");
    fails(q, &[("n", "a".into())], "`$n` must be int");
    let page = "?- item(id: I) order by I limit $n offset $n.";
    let q2 = "?- item(id: I) order by I offset $n.";
    fails(q2, &n(-1), "`offset` needs a number that isn't negative");
    fails(q2, &[("n", "a".into())], "`$n` must be int");
    fails(
        "?- item(id: I) order by I offset -1.",
        &[],
        "`offset` needs a number that isn't negative",
    );
    fails(
        "?- item(id: I) limit 1 offset 1.",
        &[],
        "`offset` needs `order by`",
    );
    fails("?- item(id: 1) offset 1.", &[], "nothing to limit");
    fails(
        "?- item(id: I) order by I offset 1 offset 2.",
        &[],
        "`offset` is given twice",
    );
    fails(
        "?- item(id: I, name: $n) order by I offset $n.",
        &n(1),
        "`$n` is text elsewhere, but `offset`",
    );
    fails("?- item(id: I) limit -1.", &[], "isn't negative");
    fails("?- item(id: I) limit 1.5.", &[], "isn't negative");
    fails(
        "?- item(id: I) order by J.",
        &[],
        "`J` isn't a column of the answer",
    );
    fails("?- item(id: I) order by I, I.", &[], "`I` is there twice");
    fails(
        "?- item(id: I) order by id.",
        &[],
        "expected a variable to order by",
    );
    fails(
        "?- item(id: I) limit 1 limit 2.",
        &[],
        "`limit` is given twice",
    );
    fails("?- item(id: 1) limit 1.", &[], "nothing to limit");
    let q = "?- item(id: I, name: $n) limit $n.";
    fails(q, &n(1), "`$n` is text elsewhere");
    assert_eq!(ask(page, &n(2)).unwrap(), ["3", "4"]);
    // Prepared, with other numbers each time.
    let mut pages = db
        .prepare("?- item(id: I) order by I limit $n offset $from.")
        .unwrap();
    for (from, want) in [(0, "12"), (2, "34"), (4, "5"), (6, "")] {
        let params = [("n", Value::Int(2)), ("from", Value::Int(from))];
        let found = db.run_prepared(&mut pages, &params).unwrap();
        let ids: String = found[0].rows.iter().map(|r| r[0].to_string()).collect();
        assert_eq!(ids, want, "from {from}");
    }
}

/// Two databases with the same rules, one of which stores results.
struct Pair {
    with: Db<TursoConn>,
    without: Db<TursoConn>,
}

impl Pair {
    fn new(rules: &str, stores: &str) -> Pair {
        let (mut with, mut without) = (db(), db());
        with.run(&format!("{rules} {stores}")).unwrap();
        without.run(rules).unwrap();
        Pair { with, without }
    }

    /// Run `change` in both and compare what `queries` find. Returns how many
    /// results followed, and how many were made again.
    fn run(&mut self, change: &str, queries: &str) -> (usize, usize) {
        let before = self.with.store_counts();
        let a = self.with.run(change).map_err(|e| e.to_string());
        let b = self.without.run(change).map_err(|e| e.to_string());
        assert_eq!(a.is_ok(), b.is_ok(), "{change}: {a:?} {b:?}");
        for q in queries.split(';') {
            let a = self.with.run(q).map(|a| show(&a[0].rows));
            let b = self.without.run(q).map(|a| show(&a[0].rows));
            let text = |r: Result<Vec<String>, mentat_datalog::Error>| r.map_err(|e| e.to_string());
            assert_eq!(text(a), text(b), "{q} after {change}");
        }
        let after = self.with.store_counts();
        (after.0 - before.0, after.1 - before.1)
    }
}

#[test]
fn stored_results_follow() {
    let mut p = Pair::new(
        ".rel edge(a: int, b: int) .rel tag(a: int, k: text)
         left(A, B) :- edge(A, B). left(A, C) :- left(A, B), edge(B, C).
         both(A, B) :- edge(A, B). both(A, C) :- both(A, B), both(B, C).
         hop(A, B) :- edge(A, B), A != B. hop(A, B) :- edge(B, A).
         near(A, K) :- hop(A, B), tag(B, K).
         far(A, K) :- left(A, B), tag(B, K).",
        ".store left .store both .store near .store far",
    );
    let q = "?- left(X, Y).;?- both(X, Y).;?- near(X, Y).;?- far(X, Y).;?- left(1, X).";
    assert_eq!(p.run("edge(1, 2). edge(2, 3). tag(3, x).", q), (0, 4));
    // A step at the end, in front, between two parts, and a cycle.
    assert_eq!(p.run("edge(3, 4).", q), (4, 0));
    assert_eq!(p.run("edge(0, 1).", q), (4, 0));
    assert_eq!(p.run("edge(7, 8). edge(4, 7). edge(5, 5).", q), (4, 0));
    assert_eq!(p.run("edge(8, 1). tag(1, y).", q), (4, 0));
    // Only two read this one.
    assert_eq!(p.run("tag(8, z).", q), (2, 0));
    // Nothing new.
    assert_eq!(p.run("tag(8, z). edge(3, 4).", q), (0, 0));
    // Queries between changes, in one program.
    p.run("edge(8, 9). ?- left(1, 9). edge(9, 10). ?- left(1, 10).", q);
    // Rows that go or change.
    assert_eq!(p.run("delete edge(8, 1).", q), (4, 0));
    assert_eq!(
        p.run("edge(8, 1). delete edge(7, 8). edge(7, 8).", q),
        (4, 0)
    );
    assert_eq!(p.run("edge(20, 21).", q), (4, 0));
    // What is undone leaves nothing.
    p.run("edge(30, 31). ?- nope(X).", q);
    let undo = |db: &mut Db<TursoConn>| {
        db.what_if(|tx| Ok(tx.run("edge(40, 41). ?- left(40, X).")?.len()))
            .unwrap();
        let mut tx = db.begin().unwrap();
        tx.run("edge(50, 51).").unwrap();
        tx.run("edge(51, 52). ?- nope(X).").unwrap_err();
        tx.run("edge(51, 53).").unwrap();
        tx.commit().unwrap();
    };
    undo(&mut p.with);
    undo(&mut p.without);
    assert_eq!(p.run("edge(53, 54).", q), (4, 0));
    // Another rule, with rows added in the same program.
    p.run("edge(60, 61). left(A, A) :- tag(A, _). edge(61, 62).", q);
    assert_eq!(p.run("edge(62, 1). tag(62, w).", q), (4, 0));
    // Many rows: made again, instead.
    let many = || (100..3000).map(|i| vec![Value::Int(i), Value::Int(-i)]);
    p.with.insert("edge", many()).unwrap();
    p.without.insert("edge", many()).unwrap();
    assert_eq!(p.run("tag(-200, v).", q).1, 4);
}

/// A program that fails after a query brought results up to date.
#[test]
fn stored_results_undone_in_part() {
    let mut p = Pair::new(
        ".rel edge(a: int, b: int) .rel item(id: int, n: int) key id
         to(A, B) :- edge(A, B). to(A, C) :- to(A, B), edge(B, C).",
        ".store to",
    );
    let q = "?- to(X, Y).";
    p.run("edge(1, 2). item(1, 1).", q);
    for (k, commit) in [(10, true), (20, false), (30, true)] {
        for db in [&mut p.with, &mut p.without] {
            let mut tx = db.begin().unwrap();
            tx.run(&format!("edge(2, {k}).")).unwrap();
            // It adds rows of its own first, whose rowids others get later.
            let e = tx.run(&format!(
                "edge({k}, 5). edge(5, 6). ?- to(1, X). update item(9, 9). ?- to(1, X)."
            ));
            assert!(e.is_err());
            tx.run(&format!("edge({k}, 7).")).unwrap();
            if commit {
                tx.commit().unwrap();
            } else {
                tx.rollback();
            }
        }
        // First without a query of the rest.
        assert_eq!(p.run(&format!("edge(7, {}).", k + 1), q), (1, 0));
    }
    assert_eq!(p.with.store_counts().1, 1);
}

/// Rows that go or get new values.
#[test]
fn stored_results_lose_rows() {
    let mut p = Pair::new(
        ".rel edge(a: int, b: int) .rel road(id: int, a: int, b: int?, n: int) key id
         left(A, B) :- edge(A, B). left(A, C) :- left(A, B), edge(B, C).
         both(A, B) :- edge(A, B). both(A, C) :- both(A, B), both(B, C).
         two(A, C) :- edge(A, B), edge(B, C).
         odd(A, B) :- edge(A, B). odd(A, D) :- odd(A, B), odd(B, C), odd(C, D).
         mix(A, C) :- edge(A, B), road(a: B, b: C).
         .rel dist(a: int, b: int, n: int) key a, b merge min(n)
         dist(A, A, 0) :- road(a: A).
         dist(A, C, N) :- dist(A, B, M), road(a: B, b: C, n: K), N = M + K.
         .rel most(a: int, n: int) key a merge max(n)
         most(A, N) :- road(a: A, n: N).
         ends(A) :- edge(_, A), not edge(A, _).
         far(A, B) :- left(A, B), not two(A, B).",
        ".store left .store both .store two .store odd .store mix .store dist .store most .store ends
         .store far",
    );
    let q = "?- left(X, Y).;?- both(X, Y).;?- two(X, Y).;?- odd(X, Y).;?- mix(X, Y).;?- dist(X, Y, N).;\
             ?- most(X, N).;?- ends(X).;?- far(X, Y).";
    p.run(
        "edge(1, 2). edge(2, 3). edge(3, 4). edge(1, 3). edge(4, 5). edge(5, 3). edge(9, 9).
         road(1, 1, 2, 1). road(2, 2, 3, 1). road(3, 1, 3, 5). road(4, 3, 1, 0). road(5, 3, 4, 2).
         road(6, 7, null, 1). road(7, 2, 3, 4).",
        q,
    );
    // There is another way to some, and a cycle that only leads to itself.
    assert_eq!(p.run("delete edge(1, 3).", q), (7, 0));
    assert_eq!(p.run("delete edge(3, 4).", q), (7, 0));
    // Both facts that a row came from, and one of them with a new one.
    assert_eq!(p.run("delete edge(4, 5). delete edge(5, 3).", q), (7, 0));
    p.run("edge(4, 5). edge(5, 3). edge(3, 4).", q);
    p.run("delete edge(4, 5). edge(4, 6). edge(6, 5).", q);
    p.run("delete edge(2, 3). delete road(a: 3).", q);
    assert_eq!(p.run("delete edge(9, 9).", q), (7, 0));
    // The best way, one as good, and one that isn't the best.
    p.run("edge(2, 3). road(4, 3, 1, 0). road(5, 3, 4, 2).", q);
    assert_eq!(p.run("update road(id: 2, n: 3).", q), (3, 0));
    p.run("update road(id: 7, n: 3).", q);
    p.run("delete road(id: 2).", q);
    p.run("update road(id: 3, n: 9).", q);
    p.run(
        "update road(id: I, n: M) :- road(id: I, n: N), M = N * 2.",
        q,
    );
    p.run("update road(id: 7, b: null). update road(id: 6, b: 1).", q);
    // Changed twice, and back again.
    p.run("update road(id: 7, b: 4). update road(id: 7, b: 5).", q);
    p.run("update road(id: 7, n: 1). update road(id: 7, n: 6).", q);
    // Rows that came and went in one transaction, or got new values. Others may
    // take over their rowids.
    p.run("edge(50, 51). delete edge(50, 51). edge(52, 53).", q);
    p.run("road(50, 1, 7, 1). update road(id: 50, n: 2).", q);
    p.run(
        "road(51, 7, 8, 1). update road(id: 51, n: 2). delete road(id: 51).",
        q,
    );
    p.run("delete edge(52, _). edge(54, 55).", q);
    p.run("delete edge(54, _). ?- left(54, X). edge(56, 57).", q);
    // What is undone.
    for db in [&mut p.with, &mut p.without] {
        let mut tx = db.begin().unwrap();
        tx.run("delete edge(1, 2). update road(id: 7, n: 1).")
            .unwrap();
        tx.run("delete edge(2, 3). ?- left(1, X). ?- nope(X).")
            .unwrap_err();
        tx.what_if(|tx| tx.run("delete edge(3, 4). ?- left(1, X)."))
            .unwrap();
        tx.commit().unwrap();
    }
    p.run("edge(1, 2).", q);
    p.run("delete edge(_, _).", q);
    p.run("edge(1, 2). edge(2, 1). edge(2, 5).", q);
    p.run(
        "delete edge(1, _). delete edge(2, _). delete road(a: 1).",
        q,
    );
    assert_eq!(p.with.store_counts().1, 9);
}

/// Steps down and up that rounding makes into nothing hold each other up.
#[test]
fn stored_results_and_rounding() {
    let mut p = Pair::new(
        ".rel road(a: int, b: int, n: real)
         .rel dist(b: int, n: real) key b merge min(n)
         dist(0, 0.0) :- road(a: 0).
         dist(C, N) :- dist(B, M), road(B, C, K), N = M + K.",
        ".store dist",
    );
    let q = "?- dist(X, N).";
    p.run(
        "road(0, 1, 0.1). road(1, 2, 0.1). road(0, 3, 0.7). road(2, 3, 0.7).",
        q,
    );
    assert_eq!(p.run("delete road(0, 3, _).", q), (1, 0));
    assert_eq!(p.run("delete road(1, 2, _).", q), (1, 0));
    // 8, down to -1e16 with the 8 lost, and up to 0, which is less than 8.
    p.run("road(0, 4, 1.0). road(4, 5, -1e17). road(5, 4, 1e17).", q);
    assert_eq!(p.run("delete road(0, 4, _).", q), (0, 1));
    // The step comes from a table that has no index for it yet.
    let mut p = Pair::new(
        ".rel e(a: int, b: int) .rel g(a: int, b: int, n: real)
         .rel d(a: int, n: real) key a merge min(n)
         d(0, 0.0) :- g(0, _, _). d(0, N) :- g(X, B, K), d(X, M), e(0, B), N = M + K.",
        ".store d",
    );
    p.run(
        "e(0, 0). e(0, 1). g(0, 0, 1.0). g(2, 1, 0.5).",
        "?- d(X, N).",
    );
    assert_eq!(p.run("delete e(0, 0).", "?- d(X, N)."), (1, 0));
}

/// Taking out nearly everything would take longer than to begin again.
#[test]
fn stored_results_that_lose_too_much() {
    let mut p = Pair::new(
        ".rel edge(a: int, b: int)
         to(A, B) :- edge(A, B). to(A, C) :- to(A, B), edge(B, C).",
        ".store to",
    );
    let ring = || (0..60).map(|i| vec![Value::Int(i), Value::Int((i + 1) % 60)]);
    p.with.insert("edge", ring()).unwrap();
    p.without.insert("edge", ring()).unwrap();
    let q = "?- to(X, Y).";
    p.run("edge(100, 101).", q);
    assert_eq!(p.run("delete edge(100, 101).", q), (1, 0));
    assert_eq!(p.run("delete edge(5, 6).", q), (0, 1));
    assert_eq!(p.run("delete edge(57, 58).", q), (1, 0));
}

/// Rules that need another result, and those that calculate.
#[test]
fn stored_results_that_cannot_follow() {
    let mut p = Pair::new(
        ".rel edge(a: int, b: int) .rel off(a: int) .rel big(n: int)
         open(A, B) :- edge(A, B), not off(B).
         n(A, count(B)) :- edge(A, B).
         .rel dist(a: int, b: int, n: int) key a, b merge min(n)
         dist(A, B, 1) :- edge(A, B). dist(A, C, N) :- dist(A, B, M), edge(B, C), N = M + 1.
         some(X) :- edge(1, _), big(X).
         less(X, Y) :- big(X), Y = X - 1, X > 0. less(X, Y) :- less(X, Z), Z > 0, Y = Z - 1.
         close(A, B) :- dist(A, B, N), N < 3.",
        ".store open .store n .store dist .store some .store less .store close",
    );
    let q =
        "?- open(X, Y).;?- n(X, N).;?- dist(X, Y, N).;?- some(X).;?- less(X, Y).;?- close(X, Y).";
    p.run("edge(1, 2). edge(2, 3). edge(3, 4). edge(4, 5). off(9).", q);
    // All but `close`, which reads one whose rows change.
    assert_eq!(p.run("edge(5, 6).", q), (4, 1));
    // A shorter way changes rows.
    assert_eq!(p.run("edge(1, 4).", q), (4, 1));
    assert_eq!(p.run("off(4).", q), (1, 0));
    assert_eq!(p.run("delete off(4).", q), (1, 0));
    assert_eq!(p.run("big(3).", q), (2, 0));
    assert_eq!(p.run("big(4).", q), (2, 0));
    // More rounds than a rule that calculates may take: the fact stays, and
    // the query fails.
    p.with.set_max_rounds(20);
    p.without.set_max_rounds(20);
    p.run("big(50).", "?- big(X).;?- less(X, Y).");
    p.run("delete big(50).", q);
    assert_eq!(p.run("delete big(4).", q), (2, 0));
}

/// Tables that were there before, with rowids of their own.
#[test]
fn stored_results_of_other_tables() {
    let file = std::env::temp_dir().join(format!("dl-follow-{}.db", std::process::id()));
    let path = file.to_str().unwrap();
    let conn = TursoConn::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE person (id INTEGER PRIMARY KEY, boss INTEGER, name TEXT);
         INSERT INTO person VALUES (10, NULL, 'a'), (20, 10, 'b');",
    )
    .unwrap();
    let mut db = Db::open(conn).unwrap();
    db.run(
        ".rel person(id: int, boss: int?, name: text) key id table \"person\"
         over(A, B) :- person(id: B, boss: A).
         over(A, C) :- over(A, B), person(id: C, boss: B).
         .store over ?- over(X, Y).",
    )
    .unwrap();
    let ask = |db: &mut Db<TursoConn>| show(&db.run("?- over(X, Y).").unwrap()[0].rows);
    // A smaller rowid than those there.
    db.run("person(5, 20, c). person(3, 5, d).").unwrap();
    let all = ["10|20", "10|3", "10|5", "20|3", "20|5", "5|3"];
    assert_eq!(ask(&mut db), all);
    assert_eq!(db.store_counts(), (1, 1));
    drop(db);
    // Written at the end of the transaction, with the note that it is right.
    let mut db = Db::open(TursoConn::open(path).unwrap()).unwrap();
    assert_eq!(ask(&mut db), all);
    assert_eq!(db.store_counts(), (0, 0));
    // The first thing in a session is a change.
    drop(db);
    let mut db = Db::open(TursoConn::open(path).unwrap()).unwrap();
    db.run("person(30, 3, e).").unwrap();
    assert_eq!(ask(&mut db).len(), 10);
    assert_eq!(db.store_counts(), (1, 0));
    drop(db);
    for end in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{path}{end}"));
    }
}

/// For a table that seems to have one row, Turso may make an index of another
/// column and look for rowids in it.
#[test]
fn joins_by_rowid_on_small_tables() {
    let mut p = Pair::new(
        ".rel node(id: int, tag: int?, w: int) key id
         .rel d(a: int, n: int) key a merge min(n)
         d(0, 0) :- node(_, null, _). e(X, T) :- node(X, T, _).
         .rel doc(id: int, n: int, body: text) key id search body",
        ".store d .store e",
    );
    let q = "?- d(X, Y).;?- e(X, T).;?- node(X, T, W).;?- doc(X, N, B), match(B, \"red\").;\
             ?- node(X, T, W) as of 2.";
    p.run("node(1, 3, 0). doc(1, 3, \"a red cat\").", q);
    for db in [&mut p.with, &mut p.without] {
        db.analyze().unwrap();
        db.watch(&["node"], |_| {}).unwrap();
    }
    p.run("node(0, null, 0).", q);
    p.run(
        "node(2, null, 0). node(3, 1, 0). doc(2, 1, \"red\"). doc(3, 1, \"blue\").",
        q,
    );
    p.run(
        "update node(id: X, w: V) :- node(id: X, tag: T), V = X + T.",
        q,
    );
    p.run("update node(id: X, w: 9) :- node(id: X, tag: null).", q);
    let rows = |db: &mut Db<TursoConn>, q: &str| show(&db.run(q).unwrap()[0].rows);
    for db in [&mut p.with, &mut p.without] {
        assert_eq!(rows(db, "?- node(X, _, W)."), ["0|9", "1|4", "2|9", "3|4"]);
        assert_eq!(rows(db, "?- e(X, T)."), ["1|3", "3|1"]);
        assert_eq!(rows(db, "?- d(X, Y)."), ["0|0"]);
        let q = "?- doc(X, N, B), match(B, \"red\").";
        assert_eq!(rows(db, q), ["1|3|a red cat", "2|1|red"]);
    }
}

/// Only the groups that a change touches are worked out again.
#[test]
fn stored_sums_follow() {
    let mut p = Pair::new(
        ".rel sale(id: int, shop: text, day: int, n: int, price: real?) key id
         .rel shop(name: text, city: text) key name
         .rel closed(shop: text, day: int)
         total(S, sum(N), count(), count(D), min(N), max(N)) :- sale(shop: S, day: D, n: N).
         paid(sum(P), avg(P), S) :- sale(shop: S, price: P).
         city(C, sum(N)) :- sale(shop: S, n: N), shop(S, C).
         open(S, count()) :- sale(shop: S, day: D), not closed(S, D).
         big(S) :- total(S, N, _, _, _, _), N > 10.
         pair(A, count()) :- sale(shop: A, day: D), sale(shop: B, day: D), A != B.
         all(count()) :- sale(id: _).",
        ".store total .store paid .store city .store open .store big .store pair",
    );
    let q = "?- total(A, B, C, D, E, F).;?- paid(X, Y, Z).;?- city(X, Y).;?- open(X, Y).;\
             ?- big(X).;?- pair(X, Y).;?- all(X).;?- total(a, N, _, _, _, _).";
    let first = "sale(1, a, 1, 5, 0.5). sale(2, a, 1, 5, 1.5). sale(3, b, 1, 2, null).
                 sale(4, b, 2, 9, 2.0). shop(a, york). shop(b, york). shop(c, bath). closed(b, 2).";
    assert_eq!(p.run(first, q), (0, 6));
    for (change, n) in [
        // A new row in a group, a new group, and both.
        ("sale(5, a, 2, 1, 1.0).", 6),
        ("sale(6, c, 2, 20, null).", 6),
        ("sale(7, a, 3, 7, 0.0). sale(8, d, 3, 7, 0.5).", 6),
        // The smallest and the largest go, and one that isn't either.
        ("delete sale(5, _, _, _, _).", 6),
        ("delete sale(4, _, _, _, _).", 6),
        // The last of a group.
        ("delete sale(6, _, _, _, _).", 6),
        // Into another group, and only another value.
        ("update sale(id: 1, shop: b).", 6),
        ("update sale(id: 1, n: 50).", 6),
        (
            "update sale(id: 3, price: 4.5). update sale(id: 2, price: null).",
            6,
        ),
        // One that comes and goes at once, and one that changes nothing.
        ("sale(9, a, 1, 1, 1.0). delete sale(9, _, _, _, _).", 0),
        // Under `not`, and only one of two relations.
        ("closed(a, 1).", 1),
        ("delete closed(b, 2). closed(b, 1).", 1),
        ("update shop(b, bath).", 1),
        ("delete shop(a, _). sale(10, b, 9, 3, 1.0).", 6),
        ("delete sale(shop: b).", 6),
    ] {
        assert_eq!(p.run(change, q), (n, 0), "{change}");
    }
    p.run("delete sale(_, _, _, _, _).", q);
    p.run("sale(1, a, 1, 9223372036854775807, 1.0).", q);
    // Too large: the query says so, and it works again afterwards.
    p.run("sale(2, a, 1, 1, 1.0).", q);
    p.run("delete sale(1, _, _, _, _).", q);
    // What is undone.
    for db in [&mut p.with, &mut p.without] {
        db.what_if(|tx| tx.run("sale(3, a, 1, 1, 1.0). ?- total(a, N, _, _, _, _)."))
            .unwrap();
    }
    assert_eq!(p.run("sale(4, a, 1, 1, 1.0).", q), (6, 0));
}

/// Those that would read a large part of everything are left to the next query.
#[test]
fn stored_sums_over_much() {
    let mut p = Pair::new(
        ".rel n(id: int, k: int, v: int) key id
         every(K, sum(V)) :- n(k: K, v: V).
         all(count(), sum(V)) :- n(v: V).
         tens(X, count()) :- n(k: K), X = K / 10.
         few(X, count()) :- n(id: I), X = I / 5000.",
        ".store every .store all .store tens .store few",
    );
    let rows = || (0..9000).map(|i| vec![Value::Int(i), Value::Int(i % 900), Value::Int(i)]);
    p.with.insert("n", rows()).unwrap();
    p.without.insert("n", rows()).unwrap();
    let q = "?- every(3, X).;?- all(X, Y).;?- tens(3, X).;?- few(1, X).";
    assert_eq!(p.run("n(9000, 1, 1).", q), (0, 4));
    // The groups of `tens` are calculated, so no index leads to their rows.
    assert_eq!(p.run("n(9001, 1, 1).", q), (2, 2));
    assert_eq!(p.run("update n(id: 5, v: 7).", q), (2, 2));
    // Rows of 400 of 900 groups.
    assert_eq!(
        p.run("update n(id: I, v: 0) :- n(id: I), I < 400.", q),
        (1, 3)
    );
}

/// The rows that `ANALYZE` counted in each table.
fn counted(db: &Db<TursoConn>) -> Vec<(String, i64)> {
    let mut out = std::collections::BTreeMap::new();
    let sql = "SELECT tbl, stat FROM sqlite_stat1 WHERE tbl NOT LIKE '\\_dl%' ESCAPE '\\'";
    let _ = db.conn().query(sql, &[], &mut |r| {
        let stat = r.get_text(1)?;
        let n = stat.split(' ').next().unwrap().parse().unwrap();
        out.insert(r.get_text(0)?, n);
        Ok(())
    });
    out.into_iter().collect()
}

fn index_names(db: &Db<TursoConn>) -> Vec<String> {
    let mut out = Vec::new();
    let sql = "SELECT name FROM sqlite_schema WHERE type = 'index' AND name LIKE '\\_dl\\_%' \
               ESCAPE '\\' AND name LIKE '%.%' ORDER BY name";
    db.conn()
        .query(sql, &[], &mut |r| {
            out.push(r.get_text(0)?);
            Ok(())
        })
        .unwrap();
    out
}

#[test]
fn tables_are_counted_when_they_change_much() {
    let mut db = db();
    let own = |v: &[(&str, i64)]| -> Vec<(String, i64)> {
        v.iter().map(|(t, n)| (t.to_string(), *n)).collect()
    };
    db.run(".rel big(id: int, k: int) key id .rel small(k: int, t: text) key k small(1, a).")
        .unwrap();
    let rows = |a: i64, b: i64| (a..b).map(|i| vec![Value::Int(i), Value::Int(i % 50)]);
    db.insert("big", rows(0, 400)).unwrap();
    let q = "?- small(K, a), big(I, K).";
    db.run(q).unwrap();
    assert_eq!(counted(&db), []);
    db.insert("big", rows(400, 1000)).unwrap();
    // Facts alone don't need it, and in a transaction it can't be.
    db.run("small(2, b).").unwrap();
    assert_eq!(counted(&db), []);
    db.run(q).unwrap();
    // The small one too.
    assert_eq!(counted(&db), own(&[("big", 1000), ("small", 2)]));
    db.insert("big", rows(1000, 1900)).unwrap();
    db.run(q).unwrap();
    assert_eq!(counted(&db), own(&[("big", 1000), ("small", 2)]));
    db.insert("big", rows(1900, 2000)).unwrap();
    let mut tx = db.begin().unwrap();
    assert_eq!(tx.run(q).unwrap()[0].rows.len(), 40);
    tx.commit().unwrap();
    assert_eq!(counted(&db), own(&[("big", 2000), ("small", 2)]));
    // One that is new later, however small.
    db.run(".rel late(k: int) late(1).").unwrap();
    db.run("?- late(K), big(I, K).").unwrap();
    assert_eq!(
        counted(&db),
        own(&[("big", 2000), ("late", 1), ("small", 2)])
    );
}

#[test]
fn joins_get_indexes() {
    let mut db = db();
    db.run(
        ".rel big(id: int, k: int, t: text) key id .rel other(id: big, k: int) key id
         .rel tiny(k: int, t: text) key k tiny(1, a). tiny(2, b).",
    )
    .unwrap();
    let row = |i: i64| vec![Value::Int(i), Value::Int(i % 100)];
    let long = (0..2000).map(|i| [row(i), vec!["x".into()]].concat());
    db.insert("big", long).unwrap();
    db.insert("other", (0..1500).map(row)).unwrap();
    // Nothing to join, or the key leads there.
    for _ in 0..3 {
        db.run("?- big(k: 5, id: I). ?- other(I, _), big(I, _, _). ?- tiny(K, T), other(X, _), X = K + 0.")
            .unwrap();
    }
    assert!(index_names(&db).is_empty());
    let q = "?- tiny(K, a), big(I, K, x).";
    let first = show(&db.run(q).unwrap()[0].rows);
    db.run("?- tiny(K, _).").unwrap();
    assert!(index_names(&db).is_empty());
    db.run(q).unwrap();
    assert_eq!(show(&db.run(q).unwrap()[0].rows), first);
    assert_eq!(index_names(&db), ["_dl_big.k"]);
    assert_eq!(first.len(), 20);
    assert!(db.explain(q).unwrap().contains("_dl_big.k"));
    // Another query that it is good for, one with `not`, and one in a rule.
    db.run("lone(K) :- tiny(K, _), not other(k: K).").unwrap();
    for _ in 0..3 {
        db.run("?- tiny(K, b), big(I, K, T). ?- lone(K).").unwrap();
    }
    assert_eq!(index_names(&db), ["_dl_big.k", "_dl_other.k"]);
}

/// `as of` reads the present and the past together, or copies both. Both ways
/// find the same.
#[test]
fn as_of_in_parts() {
    let mut db = db();
    db.run(
        ".rel stock(id: int, shop: text, n: int?) key id .rel road(a: text, b: text)
         .rel shop(name: text, city: text) key name
         stock(1, a, 5). stock(2, a, null). stock(3, b, 7). stock(4, c, 9).
         road(a, b). road(b, c). shop(a, york). shop(b, york). shop(c, bath).",
    )
    .unwrap();
    db.run(
        "to(A, B) :- road(A, B). to(A, C) :- to(A, B), road(B, C).
         .rel near(b: text, n: int) key b merge min(n)
         near(a, 0) :- road(a, _). near(C, N) :- near(B, M), road(B, C), N = M + 1.
         total(S, sum(N), count()) :- stock(_, S, N).
         bare(S) :- shop(S, _), not stock(shop: S).
         each(S, count()) :- stock(_, S, _). every(count()) :- road(_, _).
         out(A, count(), min(B)) :- road(A, B). two(S, count(), sum(N)) :- stock(_, S, N), stock(_, S, _).
         none(C, count()) :- shop(S, C), not stock(shop: S, n: null).
         most(max(N), S) :- total(S, N, _), shop(S, _). dear(sum(N * 2)) :- stock(_, S, N), S != b.
         pair(I, J) :- stock(I, S, _), stock(J, S, _), I < J.
         far(I, C) :- stock(I, S, _), to(S, T), shop(T, C), not road(T, S).",
    )
    .unwrap();
    for change in [
        "update stock(id: 1, n: 6). delete stock(id: 4).",
        "road(c, a). delete road(a, b). road(a, d).",
        "update stock(id: 1, shop: c). stock(5, a, 1). update shop(b, bath).",
        "delete stock(id: 5). road(a, b).",
        "stock(4, c, 9). stock(5, b, 2). update stock(id: 1, n: null).",
        "delete stock(shop: a). delete road(_, _). shop(d, hull).",
    ] {
        db.run(change).unwrap();
    }
    let queries = [
        "stock(I, S, N)",
        "stock(I, S, null)",
        "stock(id: 1, shop: S)",
        "stock(id: 1)",
        "stock(I, S, _), shop(S, C)",
        "shop(S, C), not stock(shop: S)",
        "to(a, X)",
        "to(X, Y)",
        "near(X, N)",
        "total(S, N, C)",
        "bare(S)",
        "pair(I, J)",
        "far(I, C)",
        "stock(A, S, _), stock(B, S, _), stock(C, S, _), stock(D, S, _), A < B",
        "stock(I, S, N) order by N desc, I limit 2",
        "total(S, N, _), stock(I, S, _)",
        "each(S, C)",
        "each(a, C)",
        "every(C)",
        "out(A, C, B)",
        "two(S, C, N)",
        "none(C, N)",
        "most(N, S)",
        "dear(N)",
        "total(S, N, C), not each(S, C)",
    ];
    let mut seen = std::collections::BTreeSet::new();
    for at in 1..=7 {
        for q in queries {
            let q = format!("?- {q} as of $at.");
            let mut ask = |copies: bool| {
                db.set_copies(copies);
                let found = db.run_with(&q, &[("at", Value::Int(at))]);
                let rows = found
                    .unwrap_or_else(|e| panic!("{q} {at}: {e}"))
                    .remove(0)
                    .rows;
                match q.contains("order by") {
                    true => rows.iter().map(|r| format!("{r:?}")).collect(),
                    false => show(&rows),
                }
            };
            let copied = ask(true);
            assert_eq!(ask(false), copied, "{q} {at}");
            seen.insert((q.clone(), copied));
        }
    }
    // Most of them differ over time.
    assert!(seen.len() > 90, "{}", seen.len());
}

#[test]
fn rules_cannot_add_to_optional_columns() {
    let conn = TursoConn::open(":memory:").unwrap();
    conn.execute_batch("CREATE TABLE t (a INTEGER)").unwrap();
    let mut db = Db::open(conn).unwrap();
    let e = db
        .run(".rel t(a: int?) table \"t\" t(1) :- t(2).")
        .unwrap_err();
    assert!(e.message.contains("a column that can be null, `a`"), "{e}");
}

/// Rules for a relation that has facts too.
#[test]
fn rules_add_to_facts() {
    let mut db = db();
    let all = |db: &mut Db<TursoConn>, q: &str| {
        show(&db.run(q).unwrap_or_else(|e| panic!("{q}: {e}"))[0].rows)
    };
    db.run(
        ".rel friend(a: text, b: text) .rel person(name: text, boss: person?) key name
         .rel road(a: int, b: int) .rel knows(who: person, whom: person)
         friend(ann, bob). friend(cat, dan). friend(A, B) :- friend(B, A).
         person(ann, null). person(bob, ann). knows(ann, ann). knows(A, B) :- person(A, B).
         road(1, 2). road(2, 3). road(A, C) :- road(A, B), road(B, C).
         alone(P) :- person(P, _), not friend(a: P).
         n(A, count()) :- friend(A, _).",
    )
    .unwrap();
    let both = ["ann|bob", "bob|ann", "cat|dan", "dan|cat"];
    assert_eq!(all(&mut db, "?- friend(X, Y)."), both);
    assert_eq!(all(&mut db, "?- friend(b: ann, a: X)."), ["bob"]);
    assert_eq!(all(&mut db, "?- road(1, X)."), ["2", "3"]);
    assert_eq!(all(&mut db, "?- friend+(ann, X)."), ["ann", "bob"]);
    assert!(all(&mut db, "?- alone(X).").is_empty());
    assert_eq!(all(&mut db, "?- n(X, 1).").len(), 4);
    // A reference stays one.
    assert_eq!(
        all(&mut db, "?- knows(A, B), person(B, null)."),
        ["ann|ann", "bob|ann"]
    );
    // A fact that a rule gives too, and what is left when it goes.
    db.run("friend(bob, ann).").unwrap();
    assert_eq!(all(&mut db, "?- friend(X, Y)."), both);
    let log = db.log().unwrap().len();
    db.run("delete friend(ann, bob).").unwrap();
    assert_eq!(all(&mut db, "?- friend(X, Y)."), both);
    db.run("delete friend(X, Y) :- friend(Y, X), Y = ann.")
        .unwrap();
    assert_eq!(all(&mut db, "?- friend(X, Y)."), ["cat|dan", "dan|cat"]);
    assert_eq!(all(&mut db, "?- alone(X)."), ["ann", "bob"]);
    assert_eq!(all(&mut db, &format!("?- friend(X, Y) as of {log}.")), both);
    // Stored, also after it is opened again.
    let file = std::env::temp_dir().join(format!("dl-both-{}.db", std::process::id()));
    let open = || Db::open(TursoConn::open(file.to_str().unwrap()).unwrap()).unwrap();
    let mut db = open();
    db.run(".rel e(a: int, b: int) e(1, 2). e(A, B) :- e(B, A). .store e .store e")
        .unwrap();
    assert_eq!(all(&mut db, "?- e(X, Y)."), ["1|2", "2|1"]);
    db.run("e(5, 2).").unwrap();
    assert_eq!(all(&mut db, "?- e+(1, X)."), ["1", "2", "5"]);
    assert_eq!(db.store_counts(), (1, 1));
    drop(db);
    let mut db = open();
    assert_eq!(all(&mut db, "?- e(X, 2)."), ["1", "5"]);
    // Another shape needs its rule again.
    let e = db.run(".change e(b: int, a: int)").unwrap_err().to_string();
    assert!(e.contains("give those rules again"), "{e}");
    db.run(".change e(b: int, a: int) e(X, Y) :- e(b: Y, a: X), X > 1.")
        .unwrap();
    assert_eq!(all(&mut db, "?- e(a: X, b: Y)."), ["1|2", "2|5", "5|2"]);
    assert_eq!(db.drop_rules("e").unwrap(), 1);
    assert_eq!(all(&mut db, "?- e(a: X, b: Y)."), ["1|2", "5|2"]);
    drop(db);
    assert_eq!(all(&mut open(), "?- e(a: X, b: Y)."), ["1|2", "5|2"]);
    for end in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{end}", file.display()));
    }
}

#[test]
fn rules_that_cannot_add_to_facts() {
    for (src, want) in [
        (".rel t(a: int) key a t(1) :- t(2).", "it has a key"),
        (
            ".rel t(a: int) t(sum(X)) :- t(X).",
            "`t` must be a relation of its own",
        ),
        (
            ".rel t(a: int) t(X) :- s(X). s(X) :- t(X), not t(3).",
            "depends on `not t`",
        ),
        (
            ".rel t(a: int) t(1). t(b) :- t(1).",
            "doesn't fit t.a, which is int",
        ),
        (".rel t(a: int) t(1, 2) :- t(1).", "`t` has 1 columns"),
        (".rel t(a: int) t(X) :- t(1).", "`X`"),
        (".rel t(a: int) .rel u(b: text) t(X) :- u(X).", "t.a is int"),
    ] {
        let e = db().run(src).unwrap_err().to_string();
        assert!(e.contains(want) && !e.contains(" all`"), "{src}: {e}");
    }
}

/// A value that is only passed on, against a plain search from every start.
#[test]
fn the_smallest_value_spreads() {
    let mut x = 88_172_645_463_325_252u64;
    let mut die = |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x % n) as i64
    };
    for round in 0..60 {
        let n = 2 + die(14) as u64;
        let links: Vec<(i64, i64)> = (0..die(24)).map(|_| (die(n), die(n))).collect();
        let starts: Vec<(i64, i64)> = (0..n as i64)
            .map(|k| (k, die(9)))
            .filter(|s| s.1 < 6)
            .collect();
        let (both, max) = (round % 2 == 0, round % 3 == 0);
        let how = if max { "max" } else { "min" };
        let mut src = format!(
            ".rel link(a: text, b: text) .rel start(k: text, v: int) key k .rel stop(k: text)
             .rel got(v: int, k: text) key k merge {how}(v)
             got(V, K) :- start(K, V). got(V, B) :- got(V, A), link(A, B), not stop(B).
             total(count()) :- got(_, _)."
        );
        if both {
            src += "got(V, A) :- link(A, B), got(V, B), A != B, not stop(A).";
        }
        let stop = die(n);
        src += &format!("stop(k{stop}).");
        links
            .iter()
            .for_each(|(a, b)| src += &format!("link(k{a}, k{b})."));
        starts
            .iter()
            .for_each(|(k, v)| src += &format!("start(k{k}, {v})."));
        let mut want: std::collections::BTreeMap<i64, i64> = starts.iter().copied().collect();
        loop {
            let old = want.clone();
            for (a, b) in &links {
                let ways = [(*a, *b), (*b, *a)];
                for (a, b) in &ways[..if both { 2 } else { 1 }] {
                    if let (Some(v), true) = (want.get(a).copied(), *b != stop) {
                        let w = want.entry(*b).or_insert(v);
                        *w = if max { v.max(*w) } else { v.min(*w) };
                    }
                }
            }
            if old == want {
                break;
            }
        }
        let mut want: Vec<String> = want.iter().map(|(k, v)| format!("{v}|k{k}")).collect();
        want.sort();
        let mut db = db();
        db.set_spread_from(round % 3);
        if round % 5 == 0 {
            src += ".store got";
        }
        db.run(&src).unwrap();
        assert_eq!(
            show(&db.run("?- got(V, K).").unwrap()[0].rows),
            want,
            "{src}"
        );
        let one = show(&db.run("?- got(V, k1).").unwrap()[0].rows);
        let of: Vec<&str> = want.iter().filter_map(|w| w.strip_suffix("|k1")).collect();
        assert_eq!(one, of, "{src}");
        // A stored one goes on from there.
        db.run("start(k99, 3). link(k99, k0).").unwrap();
        let more = db.run("?- got(V, k99).").unwrap();
        if !both {
            assert_eq!(show(&more[0].rows), ["3"]);
        }
    }
}

/// The same for keys from tables that compare texts in their own way, or keep
/// whole numbers as reals.
#[test]
fn the_smallest_value_spreads_through_existing_tables() {
    let mut db = db();
    db.set_spread_from(0);
    db.conn()
        .execute_batch(
            "CREATE TABLE t (a TEXT COLLATE NOCASE NOT NULL, b TEXT COLLATE NOCASE NOT NULL);
             INSERT INTO t VALUES ('x', 'Y'), ('y', 'z'), ('Y', 'w');
             CREATE TABLE n (a REAL NOT NULL, b NUMERIC NOT NULL);
             INSERT INTO n VALUES (1, 2), (2, 3), (5, 6);",
        )
        .unwrap();
    // The same with a second recursive atom, which goes through the loop.
    for (table, ty) in [("t", "text"), ("n", "int")] {
        let src = format!(
            ".rel {table}(a: {ty}, b: {ty}) table \"{table}\"
             .rel p{table}(k: {ty}, c: {ty}) key k merge min(c)
             .rel q{table}(k: {ty}, c: {ty}) key k merge min(c)
             p{table}(A, A) :- {table}(A, _). p{table}(B, C) :- p{table}(A, C), {table}(A, B).
             q{table}(A, A) :- {table}(A, _). q{table}(B, C) :- q{table}(A, C), {table}(A, B).
             q{table}(B, C) :- q{table}(B, C), q{table}(B, _)."
        );
        if table == "n" {
            let e = db.run(&src).unwrap_err().to_string();
            assert!(e.contains("n.a is declared int"), "{e}");
            continue;
        }
        db.run(&src).unwrap();
        for of in ["p", "q"] {
            let found = db.run(&format!("?- {of}{table}(K, C).")).unwrap();
            let want = ["Y|Y", "w|Y", "x|x", "y|y", "z|y"];
            assert_eq!(show(&found[0].rows), want);
        }
    }
}

/// Keys that may be missing, keys and values of each type, and rules with more in
/// them, against the loop, which one more rule asks for.
#[test]
fn the_smallest_value_spreads_for_all_types() {
    let types: [(&str, [&str; 4]); 6] = [
        ("int", ["1", "2", "3", "4"]),
        ("text", ["\"a\"", "\"B\"", "\"b\"", "\"\""]),
        (
            "date",
            [
                "date(\"2024-01-01\")",
                "date(\"2024-01-02\")",
                "date(\"1969-12-31\")",
                "date(\"2030-05-05\")",
            ],
        ),
        (
            "time",
            [
                "time(\"2024-01-01T00:00:00Z\")",
                "time(\"2024-01-01T00:00:01Z\")",
                "time(\"1969-12-31T23:00:00Z\")",
                "time(\"2030-05-05T10:00:00Z\")",
            ],
        ),
        (
            "uuid",
            [
                "uuid(\"00000000-0000-0000-0000-000000000001\")",
                "uuid(\"00000000-0000-0000-0000-000000000002\")",
                "uuid(\"a0000000-0000-0000-0000-000000000003\")",
                "uuid(\"f0000000-0000-0000-0000-000000000004\")",
            ],
        ),
        ("real", ["0.1", "2.0", "-1.5", "1e300"]),
    ];
    let mut refused = Vec::new();
    for (kt, k) in &types {
        for (vt, v) in &types {
            for how in ["min", "max"] {
                let mut db = db();
                db.set_spread_from(0);
                let mut src = format!(
                    ".rel link(a: {kt}?, b: {kt}?, id: int) key id .rel start(k: {kt}, v: {vt}) .rel stop(k: {kt})\n"
                );
                for r in ["quick", "loop"] {
                    src += &format!(
                        ".rel {r}(k: {kt}, v: {vt}) key k merge {how}(v)
                         {r}(K, V) :- start(K, V).
                         {r}(B, V) :- {r}(A, V), link(A, B, _), not stop(B).
                         {r}({}, V) :- {r}(A, V), link(A, _, _), A != {}.\n",
                        k[3], k[1]
                    );
                }
                src += "loop(K, V) :- loop(K, V), loop(K, _).\n";
                for (a, b) in [
                    (k[0], k[1]),
                    (k[1], k[2]),
                    (k[2], k[0]),
                    ("null", k[1]),
                    (k[2], "null"),
                ] {
                    let id = src.len();
                    src += &format!("link({a}, {b}, {id}).\n");
                }
                src += &format!(
                    "start({}, {}). start({}, {}). stop({}).",
                    k[0], v[0], k[2], v[2], k[1]
                );
                if let Err(e) = db.run(&src) {
                    refused.push(format!("{kt} {vt}: {e}"));
                    continue;
                }
                let mut ask = |r: &str| show(&db.run(&format!("?- {r}(K, V).")).unwrap()[0].rows);
                let quick = ask("quick");
                assert_eq!(quick, ask("loop"), "{src}");
                assert!(quick.len() > 1, "{src}");
            }
        }
    }
    assert!(
        refused.is_empty(),
        "{} refused: {}",
        refused.len(),
        refused[0]
    );
}

/// An index that a query got goes when no query has used it for many changes, and
/// comes back.
#[test]
fn unused_indexes_go() {
    let mut db = db();
    db.run(
        ".rel big(id: int, k: int, t: text) key id .rel tiny(k: int, t: text) key k
         tiny(1, a).",
    )
    .unwrap();
    let row = |i: i64| vec![Value::Int(i), Value::Int(i % 100), "x".into()];
    db.insert("big", (0..2000).map(row)).unwrap();
    let join = "?- tiny(K, a), big(I, K, x).";
    let ask = |db: &mut Db<TursoConn>, q: &str| {
        for _ in 0..3 {
            assert_eq!(db.run(q).unwrap()[0].rows.len(), 20);
        }
    };
    ask(&mut db, join);
    let both = ["_dl_big.k"];
    db.conn()
        .execute_batch("CREATE INDEX \"_dl_big.mine\" ON big (t)")
        .unwrap();
    let both = [both[0], "_dl_big.mine"];
    assert_eq!(index_names(&db), both);
    let update = |db: &mut Db<TursoConn>| {
        db.run("update big(id: I, t: y) :- big(id: I), I < 600. update big(id: I, t: x) :- big(id: I), I < 600.")
            .unwrap();
        assert_eq!(db.changed(), 1200);
    };
    // Used between the changes, also by a query that would not ask for it.
    for q in [join, "?- big(I, 5, _)."] {
        db.run("update big(id: I, t: x) :- big(id: I), I < 900.")
            .unwrap();
        ask(&mut db, q);
    }
    let mut other = Db::open(db.conn().reconnect().unwrap()).unwrap();
    ask(&mut other, join);
    assert_eq!(index_names(&db), both);
    // Undone changes count for nothing.
    let mut tx = db.begin().unwrap();
    tx.run("update big(id: I, t: y) :- big(id: I), I >= 0.")
        .unwrap();
    tx.rollback();
    assert_eq!(index_names(&db), both);
    update(&mut db);
    assert_eq!(
        index_names(&db),
        ["_dl_big.mine"],
        "one that isn't ours stays"
    );
    // A connection that knew it notices.
    ask(&mut other, join);
    ask(&mut other, join);
    assert_eq!(index_names(&db), both);
    // How long it was idle is known after opening again.
    let first = "update big(id: I, t: y) :- big(id: I), I < 600.";
    other.run(first).unwrap();
    let mut again = Db::open(db.conn().reconnect().unwrap()).unwrap();
    assert_eq!(index_names(&db), both);
    again
        .run("update big(id: I, t: x) :- big(id: I), I < 600.")
        .unwrap();
    assert_eq!(index_names(&db), ["_dl_big.mine"]);
}

/// The database plans a rule again for everything that reads it.
#[test]
fn many_layers_of_rules() {
    let mut db = db();
    db.run(
        ".rel e(a: int, b: int) .rel n(a: int, b: int?) key a .rel w(a: int, x: real, t: text)
         e(1, 2). e(2, 3). e(3, 1). n(3, null). n(2, 5). w(1, 0.5, a). w(2, 1.5, b). w(3, 2.5, c).
         step0(X, Y) :- e(X, Y). gone0(X) :- n(X, null). sum0(X, V, T) :- w(X, V, T).",
    )
    .unwrap();
    for i in 1..=24 {
        let j = i - 1;
        // Two steps of the one before are 2^i steps on a circle of three.
        db.run(&format!(
            "step{i}(X, Z) :- step{j}(X, Y), step{j}(Y, Z).
             gone{i}(X) :- gone{j}(X), not step{j}(X, X), e(X, _). gone{i}(X) :- gone{j}(X), gone{j}(X).
             sum{i}(X, sum(V), max(T)) :- sum{j}(X, V, _), sum{j}(X, _, T), step{j}(X, _).",
        ))
        .unwrap();
    }
    let ask = |db: &mut Db<TursoConn>, q: &str| show(&db.run(q).unwrap()[0].rows);
    for n in [3, 8, 23, 24] {
        let far = |x: i64| (x - 1 + (1 << n) % 3) % 3 + 1;
        let all: Vec<String> = (1..=3).map(|x| format!("{x}|{}", far(x))).collect();
        assert_eq!(ask(&mut db, &format!("?- step{n}(X, Y).")), all, "{n}");
        assert_eq!(
            ask(&mut db, &format!("?- step{n}(2, Y).")),
            [far(2).to_string()]
        );
        let q = format!("?- e(X, _), not step{n}(X, 2).");
        assert_eq!(ask(&mut db, &q).len(), 2);
        assert_eq!(ask(&mut db, &format!("?- gone{n}(X).")), ["3"]);
        assert_eq!(
            ask(&mut db, &format!("?- sum{n}(X, V, T).")),
            ["1|0.5|a", "2|1.5|b", "3|2.5|c"]
        );
        let mut one = |x: i64| {
            let q = format!("?- step{n}($x, Y), sum{n}($x, V, _), V > $v.");
            let found = db.run_with(&q, &[("x", x.into()), ("v", 1.0.into())]);
            found.unwrap()[0].rows.len()
        };
        assert_eq!([one(1), one(3)], [0, 1]);
    }
    // Few layers need no table.
    assert!(!db.explain("?- step3(X, Y).").unwrap().contains("_dl_t"));
    assert!(db.explain("?- step9(X, Y).").unwrap().contains("_dl_t"));
}

/// A relation that only passes others on needs no table of its own in a recursion.
#[test]
fn circles_of_relations() {
    let mut db = db();
    db.run(
        ".rel e(a: int, b: int) .rel f(a: int, b: int) .rel g(a: int, b: int)
         e(1, 2). e(4, 5). e(4, 1). e(7, 8). f(2, 3). f(5, 6). f(2, 6). f(8, 9). g(3, 4). g(6, 7). g(9, 1).
         one(X, Y) :- e(X, Y). one(X, Y) :- three(X, Z), e(Z, Y).
         two(X, Y) :- one(X, Z), f(Z, Y), X != 4. two(X, Y) :- one(X, Z), f(Z, Y), X = 4.
         three(X, Y) :- two(X, Z), g(Z, Y).",
    )
    .unwrap();
    // The same in another way: steps of three.
    db.run(
        "step(X, Y) :- f(X, A), g(A, B), e(B, Y).
         right(X, Y) :- e(X, Y). right(X, Y) :- right(X, Z), step(Z, Y).
         right2(X, Y) :- right(X, Z), f(Z, Y). right3(X, Y) :- right2(X, Z), g(Z, Y).",
    )
    .unwrap();
    let pairs = [("one", "right"), ("two", "right2"), ("three", "right3")];
    for (a, b) in pairs {
        for args in ["X, Y", "1, Y", "X, 1"] {
            let of = |db: &mut Db<TursoConn>, r: &str| {
                show(&db.run(&format!("?- {r}({args}).")).unwrap()[0].rows)
            };
            let found = of(&mut db, a);
            assert!(args != "X, Y" || found.len() > 3, "{a} {found:?}");
            assert_eq!(found, of(&mut db, b), "{a}({args})");
        }
    }
    let tables = |db: &mut Db<TursoConn>, q: &str| {
        let plan = db.explain(q).unwrap();
        (["one", "two", "three"].iter())
            .filter(|r| plan.contains(&format!("_{r}\"")))
            .count()
    };
    // `two` has two rules, and only one reads it.
    assert_eq!(tables(&mut db, "?- one(X, Y)."), 2);
    // Both that are asked for need one.
    let both = "?- one(X, Y), two(X, Z), three(X, W).";
    assert_eq!(tables(&mut db, both), 3);
    let all = db.run(both).unwrap()[0].rows.len();
    let same = db
        .run("?- right(X, Y), right2(X, Z), right3(X, W).")
        .unwrap()[0]
        .rows
        .len();
    assert_eq!(all, same);
}

/// Nobody may ask for the number, but it is one that the rule can't give.
#[test]
fn a_number_too_large_in_a_circle_is_noticed() {
    for (reads, value) in [
        ("b(X, _)", "N * F"),
        ("b(X, M), M > 3", "N * F"),
        ("b(X, _)", "N + F"),
    ] {
        let calc = value.replace('F', "9000000000000000000");
        let mut db = db();
        db.run(&format!(
            ".rel e(a: int, b: int) a(X, N) :- e(X, N). a(X, N) :- c(X, N).
             b(X, M) :- a(X, N), M = {calc}. c(X, 1) :- {reads}. e(1, 0)."
        ))
        .unwrap();
        let e = db.run("e(2, 900000000000000000). ?- a(X, N).").unwrap_err();
        assert!(e.message.contains("too large"), "{e}");
    }
}

/// Whatever the keys are, it is the number of rows that counts.
#[test]
fn keys_say_nothing_about_the_number_of_rows() {
    let keys: [(&str, fn(i64) -> i64); 4] = [
        ("small", |i| i),
        ("negative", |i| i - 5_000),
        ("large", |i| i64::MAX - i),
        ("far apart", |i| (i - 1000) * 9_000_000_000_000_000),
    ];
    for (what, key) in keys {
        let mut db = db();
        db.run(".rel big(id: int, k: int, n: int) key id .rel tiny(k: int) tiny(1).")
            .unwrap();
        let row = |i: i64| vec![Value::Int(key(i)), Value::Int(i % 100), Value::Int(i + 1)];
        db.insert("big", (0..2000).map(row)).unwrap();
        for _ in 0..3 {
            let found = db.run("?- tiny(K), big(I, K, _).").unwrap();
            assert_eq!(found[0].rows.len(), 20);
        }
        let ours = ["_dl_big.k"];
        assert_eq!(index_names(&db), ours, "{what}");
        // Twice the other sign for 300 rows.
        let one = "update big(id: I, n: M) :- big(id: I, n: N), N > -301, N < 301, M = 0 - N. ";
        let some = &one.repeat(2);
        // 600 rows, then 1,200, of 2,000.
        db.run(some).unwrap();
        assert_eq!(db.changed(), 600, "{what}");
        assert_eq!(index_names(&db), ours, "{what}: dropped too early");
        db.run(some).unwrap();
        assert!(index_names(&db).is_empty(), "{what}: never dropped");
    }
}

/// `ANALYZE` counts only some rows for an index on some rows.
#[test]
fn a_partial_index_does_not_make_a_table_small() {
    let mut db = db();
    db.conn()
        .execute_batch(
            "CREATE TABLE big (id INTEGER PRIMARY KEY, k INTEGER NOT NULL);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 3000)
             INSERT INTO big SELECT i, i % 100 FROM n;
             CREATE INDEX all_of_it ON big (k, id);
             CREATE INDEX some_of_it ON big (id) WHERE k = 7;
             ANALYZE",
        )
        .unwrap();
    db.run(".rel big(id: int, k: int) table \"big\" key id .rel tiny(id: int) tiny(7).")
        .unwrap();
    let q = "?- tiny(I), big(I, K).";
    db.run(q).unwrap();
    // A table of 30 rows would be counted again after 500 changes.
    db.run("update big(id: I, k: 1) :- big(id: I), I <= 700.")
        .unwrap();
    let lines = |db: &Db<TursoConn>| {
        let sql = "SELECT stat FROM sqlite_stat1 WHERE idx = 'some_of_it'";
        let mut out = String::new();
        db.conn()
            .query(sql, &[], &mut |r| {
                out = r.get_text(0)?;
                Ok(())
            })
            .unwrap();
        out
    };
    assert!(lines(&db).starts_with("30 "), "{}", lines(&db));
    db.run(q).unwrap();
    assert!(lines(&db).starts_with("30 "), "{}", lines(&db));
}

/// Of everything, from the old total and the changes.
#[test]
fn stored_totals_follow() {
    let mut p = Pair::new(
        ".rel n(id: int, k: int, v: int?) key id .rel ok(k: int) key k
         .rel t(k: int, on: date, x: real)
         all(count(), sum(V)) :- n(v: V). rows(count()) :- n(id: _).
         only(sum(V)) :- n(v: V), V != 3. ends(min(V), max(V)) :- n(v: V).
         join(count(), sum(V * 2), max(K)) :- n(_, K, V), ok(K).
         bad(count()) :- n(_, K, _), not ok(K). self(count()) :- n(_, K, _), n(_, K, _).
         kinds(count(V)) :- n(v: V). reals(sum(X)) :- t(_, _, X). mean(avg(V)) :- n(v: V).
         days(min(D), max(D), max(X)) :- t(_, D, X).
         read(C) :- rows(C). some(X) :- ends(X, _).",
        ".store all .store rows .store only .store ends .store join .store bad
         .store self .store kinds .store reals .store mean .store days .store read .store some",
    );
    let q = "?- all(A, B).;?- rows(A).;?- only(A).;?- ends(A, B).;?- join(A, B, C).;\
             ?- bad(A).;?- self(A).;?- kinds(A).;?- reals(A).;?- mean(A).;?- days(A, B, C).;?- read(A).;?- some(A).";
    p.run("n(0, 0, 0). ok(0). t(1, date(\"2020-01-01\"), 0.1).", q);
    // All but `self`, `kinds`, `mean`, and what is not in a single atom.
    let (followed, made) = p.run("n(1, 0, 5).", q);
    assert!(followed >= 8 && made <= 3, "{followed} {made}");
    let mut x = 88_172_645_463_325_252u64;
    let mut die = |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x % n) as i64
    };
    let mut all = 0;
    for _ in 0..40 {
        let mut change = String::new();
        for _ in 0..=die(3) {
            let (id, k) = (die(6), die(3));
            let v = match die(6) {
                0 => "null".to_string(),
                v => (v - 3).to_string(),
            };
            change += &match die(8) {
                0..=2 => format!("delete n({id}, _, _). n({id}, {k}, {v}). "),
                3 => format!("delete n({id}, _, _). "),
                4 => format!("delete n(_, {k}, _). "),
                5 => format!("ok({k}). "),
                6 => format!("delete ok({k}). "),
                _ => format!(
                    "delete t({k}, _, _). t({k}, date(\"2020-01-0{}\"), {}.1). ",
                    id + 1,
                    k
                ),
            };
        }
        all += p.run(&change, q).0;
    }
    assert!(all > 160, "{all}");
    // Too large, and back again.
    p.run("n(7, 0, 9223372036854775807). n(8, 0, 9). n(9, 0, 9).", q);
    p.run("delete n(7, _, _).", q);
    p.run("delete n(_, _, _). delete t(_, _, _).", q);
    p.run("n(1, 1, 1).", q);
}

/// A count of nothing gives no row, also if something changed that it reads.
#[test]
fn stored_totals_of_nothing() {
    let mut p = Pair::new(
        ".rel n(id: int, k: int) key id .rel ok(k: int) key k
         c(count()) :- n(_, K), ok(K). s(sum(K)) :- n(_, K), ok(K).
         b(count()) :- n(_, K), K > 5. m(max(K), count()) :- n(_, K), ok(K).",
        ".store c .store s .store b .store m",
    );
    let q = "?- c(X).;?- s(X).;?- b(X).;?- m(X, Y).";
    p.run("ok(1).", q);
    for change in [
        "n(1, 0).",
        "n(2, 1).",
        "n(3, 9).",
        "delete n(2, _).",
        "update n(1, 1).",
        "delete ok(1).",
        "ok(0). ok(9).",
        "delete n(_, _).",
    ] {
        p.run(change, q);
    }
}

/// Refused, where they used to overflow the stack.
#[test]
fn calculations_have_an_end() {
    let mut db = db();
    let run = |db: &mut Db<_>, e: String| {
        db.run(&format!(
            ".rel q(a: int) q(1). p(Y) :- q(X), Y = {e}. ?- p(Y)."
        ))
    };
    let answer = run(&mut db, format!("X{}", " + 1".repeat(40))).unwrap();
    assert_eq!(answer.last().unwrap().rows, [[Value::Int(41)]]);
    let answer = run(&mut db, "year(date(\"2026-12-31\"))".into()).unwrap();
    // The first rule is still there.
    let both = [[Value::Int(41)], [Value::Int(2026)]];
    assert_eq!(answer.last().unwrap().rows, both);
    for (e, why) in [
        (format!("X{}", " + 1".repeat(100_000)), "too long"),
        (format!("X{}", " * 1".repeat(100_000)), "too long"),
        (
            format!("{}X{}", "(".repeat(100_000), ")".repeat(100_000)),
            "too long",
        ),
        (
            format!("{}X{}", "(1 - ".repeat(101), ")".repeat(101)),
            "too long",
        ),
        ("year(".repeat(100_000), "takes values and variables"),
    ] {
        let e = run(&mut db, e).unwrap_err();
        assert!(e.message.contains(why), "{e}");
    }
}

/// Variables are replaced by what they stand for, in whatever order they come.
#[test]
fn calculations_with_variables_have_an_end() {
    let mut db = db();
    db.run(".rel q(a: int) q(1).").unwrap();
    let mut run = |n: usize, step: &str, back: bool| {
        let step = |i: usize| format!("V{} = {}", i + 1, step.replace('V', &format!("V{i}")));
        let mut all: Vec<String> = (0..n).map(step).collect();
        if back {
            all.reverse();
        }
        let run =
            |db: &mut Db<_>, end: String| db.run(&format!("?- q(V0), {}, {end}.", all.join(", ")));
        let answer = run(&mut db, format!("V{n} > 0"));
        assert_eq!(run(&mut db, format!("not q(V{n})")).is_ok(), answer.is_ok());
        answer
    };
    for back in [false, true] {
        assert_eq!(run(30, "V + 1", back).unwrap()[0].rows.len(), 1);
        assert_eq!(run(8, "V + V", back).unwrap()[0].rows.len(), 1);
        for (n, step) in [(3_000, "V + 1"), (60, "V + V"), (60, "V * V")] {
            let e = run(n, step, back).unwrap_err();
            assert!(e.message.contains("too long: split"), "{step} {back} {e}");
        }
    }
}

/// Columns are counted on from the last token, also over strings and comments.
#[test]
fn errors_say_where() {
    for (src, line, col) in [
        ("é(1).", 1, 1),
        ("a(1). ;", 1, 7),
        ("a(\"éé\", 1). % é ;\n  a(\"é\"). ;", 2, 11),
        ("a(\"é\n é\", \"\n\"). b(1) ;", 3, 10),
        ("a(1).\n\n\n b(", 4, 4),
        ("a(1).\r\n b(", 2, 4),
    ] {
        let pos = mentat_datalog::parse(src).unwrap_err().pos.unwrap();
        assert_eq!((pos.line, pos.col), (line, col), "{src}");
    }
}

#[test]
fn a_database_knows_its_source() {
    let mut db = super::db();
    assert_eq!(db.source().unwrap(), Vec::<String>::new());
    db.run(".rel p(a: int)\n\n p(1). q(X) :- p(X). % why\n :- p(9). ?- q(X).")
        .unwrap();
    assert!(db.run(".rel r(a: int) r(1). p(9).").is_err());
    let all = db.source().unwrap();
    assert_eq!(all, [".rel p(a: int)", "q(X) :- p(X).", ":- p(9)."]);
    db.drop_rules("q").unwrap();
    assert_eq!(db.source().unwrap().len(), 2);
}
