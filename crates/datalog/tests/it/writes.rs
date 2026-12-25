// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! `emp[7].pay := 80`, `emp[9] := (…)`, `-friend(…)` and `-emp[9]`, as in the table in
//! `docs/research_notes/constraints-and-changes.md`. `tests/it/changes.rs` of `datalog-ephyra`
//! has what they mean with any conditions.

use mentat_datalog::{Db, Value};
use mentat_turso_conn::TursoConn;
use sql_traits::conn::SqlConn;

fn db(src: &str) -> Db<TursoConn> {
    let mut db = Db::open(TursoConn::open(":memory:").unwrap()).unwrap();
    db.run(src).unwrap_or_else(|e| panic!("{src}: {e}"));
    db
}

fn found(db: &mut Db<TursoConn>, q: &str) -> Vec<String> {
    let all = db.run(q).unwrap_or_else(|e| panic!("{q}: {e}"));
    let row = |r: &Vec<Value>| r.iter().map(ToString::to_string).collect::<Vec<_>>();
    let rows = all.last().unwrap().rows.iter();
    let mut all: Vec<String> = rows.map(|r| row(r).join("|")).collect();
    all.sort();
    all
}

/// 3 has no pay, and 1 no boss.
const EMP: &str = "
    .rel emp(id: int, name: text, pay: int?, bonus: int?, boss: emp?, email: text?)
        key id unique email
    .rel friend(a: emp, b: emp)
    .rel base(p: emp, stat: int, v: int) key p, stat
    .rel seen(x: int)
    emp(1, ann, 90, 5, null, \"a@x\"). emp(2, bob, 60, null, 1, \"b@x\").
    emp(3, cy, null, 7, 2, null). emp(4, dee, 40, 1, 2, \"d@x\").
    friend(1, 2). friend(3, 4). base(1, 1, 7). base(2, 1, 8).
    P.speed = V :- base(P, 1, V).
";

const ROWS: &str = "?- E: emp, emp[E].";

/// What a program leaves in `emp`, written as `1 ann 90 5`, with `-` for no value.
fn after(src: &str) -> Result<Vec<String>, String> {
    let mut db = db(EMP);
    let before = found(&mut db, ROWS);
    if let Err(e) = db.run(src) {
        assert_eq!(found(&mut db, ROWS), before, "{src}");
        return Err(e.message);
    }
    let short = |r: &String| {
        let cells: Vec<&str> = r.split('|').skip(1).take(4).collect();
        cells.join(" ").replace("null", "-")
    };
    Ok(found(&mut db, ROWS).iter().map(short).collect())
}

#[track_caller]
fn leaves(src: &str, rows: [&str; 4]) {
    let after = after(src).unwrap_or_else(|e| panic!("{src}: {e}"));
    let rows: Vec<&str> = rows.into_iter().filter(|r| !r.is_empty()).collect();
    assert_eq!(after, rows, "{src}");
}

#[track_caller]
fn refused(src: &str, why: &str) {
    match after(src) {
        Ok(rows) => panic!("accepted: {src}: {rows:?}"),
        Err(e) => assert!(e.contains(why), "{src}: {e}"),
    }
}

const ANN: &str = "1 ann 90 5";
const BOB: &str = "2 bob 60 -";
const CY: &str = "3 cy - 7";
const DEE: &str = "4 dee 40 1";

#[test]
fn one_row() {
    leaves("emp[4].pay := 80.", [ANN, BOB, CY, "4 dee 80 1"]);
    leaves("emp[4].pay:=-5.", [ANN, BOB, CY, "4 dee -5 1"]);
    let two = "emp[4].pay := (3 + 4) * 2, emp[4].bonus := 9.";
    leaves(two, [ANN, BOB, CY, "4 dee 14 9"]);
    // By another column that says which row it is.
    leaves("emp[email: \"d@x\"].pay := 1.", [ANN, BOB, CY, "4 dee 1 1"]);
    leaves("emp[4].boss.pay := 61.", [ANN, "2 bob 61 -", CY, DEE]);
    // Rows without this in their key stay as they are.
    let mut db = db(EMP);
    let q = "base[2, 1].v := base[2, 1].v + 1. ?- base(P, S, V).";
    assert_eq!(found(&mut db, q), ["1|1|7", "2|1|9"]);
}

#[test]
fn setting_null_copying_nothing_and_no_such_row() {
    leaves("emp[4].pay := null.", [ANN, BOB, CY, "4 dee - 1"]);
    refused("emp[1].name := null.", "never null");
    // An empty value is not copied by accident.
    refused("emp[4].pay := emp[3].pay.", "`emp[3].pay` has no value");
    refused(
        "emp[3].pay := emp[3].pay + 5.",
        "`emp[3].pay + 5` has no value",
    );
    refused("E.pay := E.pay + 5 :- E: emp.", "has no value. Leave that out with a condition, or write `null` if there is to be none (E = 3)");
    leaves(
        "E.pay := E.pay + 5 :- E: emp, not (E.pay is null).",
        ["1 ann 95 5", "2 bob 65 -", CY, "4 dee 45 1"],
    );
    // A row that isn't there, with and without conditions.
    refused("emp[9].pay := 80.", "no row with this key");
    refused(
        "emp[email: \"no\"].pay := 80.",
        "there is no `emp[email: no]`",
    );
    refused("emp[1].boss.pay := 80.", "there is no `emp[emp[1].boss]`");
    refused("emp[X].pay := 80 :- X = 9.", "there is no `emp[X]` (X = 9)");
    refused(
        "emp[X].pay := 80 :- (X = 9 or X = 1).",
        "there is no `emp[X]` (X = 9)",
    );
    // `1 / 0` is a mistake, and dividing by a 0 that is found gives no value.
    refused("emp[1].pay := 1 / 0.", "divides by zero");
    refused(
        "emp[1].bonus := 0. emp[1].pay := 1 / emp[1].bonus.",
        "has no value",
    );
}

/// Everything on the right is as it was before the statement, and the next statement sees what
/// this one did.
#[test]
fn the_right_side_is_the_state_before() {
    let swap = "E.pay := E.bonus, E.bonus := E.pay :- E: emp, E.pay > 0, E.bonus > 0.";
    leaves(swap, ["1 ann 5 90", BOB, CY, "4 dee 1 40"]);
    let one_after_the_other = "emp[1].pay := emp[1].bonus. emp[1].bonus := emp[1].pay.";
    leaves(one_after_the_other, ["1 ann 5 5", BOB, CY, DEE]);
    let rows = "E.pay := P :- (E = 1, P = emp[4].pay or E = 4, P = emp[1].pay).";
    leaves(
        "E.pay := P :- ((E = emp[1], P = emp[4].pay) or (E = emp[4], P = emp[1].pay)).",
        ["1 ann 40 5", BOB, CY, "4 dee 90 1"],
    );
    refused(rows, "brackets");
    refused(
        "emp[1].pay := emp[4].pay, emp[4].pay := emp[1].pay.",
        "this changes `emp[1]` and `emp[4]` at once",
    );
    // Everybody gets what their boss had.
    leaves(
        "E.pay := E.boss.pay :- E: emp, not (E.boss is null).",
        [ANN, "2 bob 90 -", "3 cy 60 7", "4 dee 60 1"],
    );
}

#[test]
fn two_values_for_one_place() {
    let m = "this gives one row of `emp` two different values";
    refused("emp[1].pay := X :- base(_, _, X).", m);
    // The same twice is fine.
    leaves(
        "emp[1].pay := 3 :- base(_, _, _X).",
        ["1 ann 3 5", BOB, CY, DEE],
    );
    let put =
        "emp[9] := (name: N, pay: 1, bonus: 1, boss: null, email: null) :- E: emp, N = E.name.";
    refused(put, m);
    refused("emp[1].pay := 1, emp[1].pay := 2.", "`pay` is given twice");
}

#[test]
fn a_whole_row() {
    let row = "(name: kim, pay: 50, bonus: null, boss: 1, email: null)";
    let mut db = db(EMP);
    db.run(&format!("emp[9] := {row}.")).unwrap();
    assert_eq!(found(&mut db, "?- emp[9]."), ["9|kim|50|null|1|null"]);
    leaves(&format!("emp[2] := {row}."), [ANN, "2 kim 50 -", CY, DEE]);
    // Some are there, and one isn't.
    let some = "emp[E + 2] := (name: E.name, pay: 0, bonus: null, boss: null, email: null)
        :- E: emp, E < 3. -friend(_, _). -emp[4].";
    leaves(some, [ANN, BOB, "3 ann 0 -", ""]);
    // The names come from the state before all of it.
    let next = "emp[E] := (name: emp[E + 1].name, pay: 0, bonus: 0, boss: null, email: null)
        :- E: emp, E < 4.";
    leaves(next, ["1 bob 0 0", "2 cy 0 0", "3 dee 0 0", DEE]);
    refused(
        "emp[9] := (name: kim, pay: 50).",
        "give `bonus, boss, email`, too, or `null`",
    );
    refused(
        "emp[9] := (id: 9, name: kim).",
        "`id` is in the `[…]` already",
    );
    refused("emp[9] := (name: a, name: b).", "`name` is given twice");
    refused("emp[9] := (nome: a).", "has no column `nome`");
    refused(
        &format!("emp[email: \"a@x\"] := {row}."),
        "give its key: `emp[id] := (…)`",
    );
    let missing = "emp[9] := (name: kim, pay: emp[3].pay, bonus: 0, boss: 1, email: null).";
    refused(missing, "`emp[3].pay` has no value");
    let null = "emp[9] := (name: null, pay: 1, bonus: 0, boss: 1, email: null).";
    refused(null, "never null");
}

#[test]
fn removing() {
    let mut a = db(EMP);
    a.run("-friend(1, 2). -friend(9, 9). -base[2, 1]. -base[2, 1]. -emp[9].")
        .unwrap();
    assert_eq!(found(&mut a, "?- friend(X, Y)."), ["3|4"]);
    assert_eq!(found(&mut a, "?- base(X, _, _)."), ["1"]);
    let mut a = db(EMP);
    a.run("-friend(X, _) :- X: emp, X.pay is null.").unwrap();
    assert_eq!(found(&mut a, "?- friend(X, _)."), ["1"]);
    leaves(
        "-friend(3, _). -E :- E: emp, E.pay is null.",
        [ANN, BOB, DEE, ""],
    );
    leaves("-friend(_, _). -emp[email: \"d@x\"].", [ANN, BOB, CY, ""]);
    // Whose boss is nobody: nothing to remove for that one.
    refused("-emp[E.boss] :- E: emp.", "constraint violated");
    leaves(
        "-friend(_, _). -emp[E.boss] :- E: emp, E > 9.",
        [ANN, BOB, CY, DEE],
    );
    leaves(
        "-emp[E.boss] :- E: emp, E.boss is null.",
        [ANN, BOB, CY, DEE],
    );
    refused("-emp[1].pay.", "to empty a column, write `… := null`");
    refused("-E.", "say which row to remove");
    refused("-emp[1]. emp[1].pay := 5.", "no row with this key");
}

#[test]
fn what_cannot_change() {
    refused("E.id := 5 :- E: emp.", "`id` is the key of `emp`");
    refused("E.speed := 5 :- E: emp.", "`speed` comes from rules");
    refused("E.pay := 5.", "what is `E`?");
    refused("emp[X].pay := 5.", "`X` has no value here");
    refused("emp[1].pay := X.", "`X` has no value here");
    refused("emp[1].pay := _.", "write `null` for none");
    refused(
        "E.pay := sum(V) :- E: emp, base(E, _, V).",
        "say where that comes from",
    );
    refused("emp[1].pay := x.", "doesn't fit emp.pay, which is int");
    refused("emp[7] = 5.", "to change a value, write `:=`");
    refused("seen[1].x := 5.", "`seen` has no key");
    refused("friend(1, 2) := 5.", "`.`");
}

/// Constraints see the end, not what is between two statements.
#[test]
fn constraints_and_changes() {
    let mut db = db(EMP);
    db.run(":- E: emp, E.pay < 0.").unwrap();
    db.run("emp[1].pay := -1. emp[1].pay := 1.").unwrap();
    let e = db.run("emp[1].pay := -1.").unwrap_err();
    assert!(e.message.contains("constraint violated"), "{e}");
    // Also for rows that `:=` adds, and those it replaces.
    for id in [1, 9] {
        let row = "(name: x, pay: -1, bonus: null, boss: null, email: null)";
        let e = db.run(&format!("emp[{id}] := {row}.")).unwrap_err();
        assert!(e.message.contains("constraint violated"), "{e}");
    }
    // What is missing is looked for before the change, not after it.
    db.run("emp[3].pay := emp[3].bonus, emp[3].bonus := null.")
        .unwrap();
    assert_eq!(found(&mut db, "?- emp[3].pay."), ["7"]);
    let taken = "emp[1].email := \"b@x\".";
    assert!(db
        .run(taken)
        .unwrap_err()
        .message
        .contains("constraint violated"));
    // Two that change places.
    let swap =
        "E.email := M :- ((E = emp[1], M = emp[2].email) or (E = emp[2], M = emp[1].email)).";
    db.run(swap).unwrap();
    assert_eq!(found(&mut db, "?- emp[1].email."), ["b@x"]);
}

/// Prepared, with other values each time. A `$x` of null is written as `null` is.
#[test]
fn parameters() {
    let mut db = db(EMP);
    let mut set = db.prepare("emp[$e].pay := $x. ?- emp[$e].pay.").unwrap();
    for (e, x, pay) in [
        (1, Value::Int(3), vec!["3"]),
        (2, Value::Null, vec![]),
        (1, Value::Int(4), vec!["4"]),
    ] {
        let got = db
            .run_prepared(&mut set, &[("e", Value::Int(e)), ("x", x)])
            .unwrap();
        let got: Vec<String> = got[0].rows.iter().map(|r| r[0].to_string()).collect();
        assert_eq!(got, pay);
    }
    let row = "emp[$e] := (name: $n, pay: $x, bonus: $x, boss: null, email: null).";
    let mut put = db.prepare(row).unwrap();
    for (e, n) in [(7, "a"), (8, "b"), (7, "c")] {
        let given = [("e", Value::Int(e)), ("n", n.into()), ("x", Value::Null)];
        db.run_prepared(&mut put, &given).unwrap();
    }
    assert_eq!(
        found(&mut db, "?- E: emp, E > 4, E.name = N."),
        ["7|c", "8|b"]
    );
    let given = [("e", Value::Int(7)), ("n", Value::Null), ("x", Value::Null)];
    assert!(db.run_prepared(&mut put, &given).is_err());
    // Only as the new value: in a condition, nothing would match, without a word.
    let both = "E.pay := $x :- E: emp, E.bonus > $x.";
    let e = db.run_with(both, &[("x", Value::Null)]).unwrap_err();
    assert!(e.message.contains("must be int"), "{e}");
    // A calculation with it needs a value.
    let sum = db.run_with("emp[1].pay := $x + 1.", &[("x", Value::Null)]);
    assert!(sum.is_err());
}

/// What was there before can still be asked for, and only what differs is written.
#[test]
fn the_past() {
    let mut db = db(EMP);
    let at = db.log().unwrap().last().unwrap().0;
    db.run("emp[1].pay := 1. emp[2] := (name: bob, pay: 60, bonus: null, boss: 1, email: \"b@x\"). -emp[3] :- 1 = 2.")
        .unwrap();
    let was = format!("?- emp[1].pay as of {at}.");
    assert_eq!(found(&mut db, &was), ["90"]);
    let now = db.log().unwrap().last().unwrap().0;
    // Nothing changes, so there is no new transaction.
    db.run(
        "emp[1].pay := 1. emp[2] := (name: bob, pay: 60, bonus: null, boss: 1, email: \"b@x\").",
    )
    .unwrap();
    assert_eq!(db.log().unwrap().last().unwrap().0, now);
}

/// Lookups by a column that is only unique by a constraint count on it.
#[test]
fn what_a_lookup_relies_on() {
    let mut db = db(EMP);
    db.run("emp[email: \"b@x\"].pay := 1.").unwrap();
    assert_eq!(found(&mut db, "?- emp[2].pay."), ["1"]);
    // For a moment there are two of them.
    let two = "emp[2].email := \"a@x\".";
    let row = "bonus: null, boss: null, email: null";
    for change in [
        "emp[email: \"a@x\"].pay := 1.",
        "emp[4].pay := emp[email: \"a@x\"].pay.",
        &format!("emp[4] := (name: emp[email: \"a@x\"].name, pay: 1, {row})."),
        "-friend(emp[email: \"a@x\"], _).",
        "-emp[email: \"a@x\"].",
    ] {
        let fine = "emp[2].email := \"b@x\".";
        refused(&format!("{two} {change} {fine}"), "constraint violated");
        refused(&format!("{two} {change}"), "constraint violated");
    }
}

fn wrong(db: &mut Db<TursoConn>, src: &str) -> String {
    db.run(src).unwrap_err().to_string()
}

/// `update` and `delete` aren't words of the language, but SQL has them.
#[test]
fn the_words_of_sql() {
    let mut db = db(EMP);
    for (src, new) in [
        ("update emp(id: 1, pay: 3).", "write `emp[…].pay := …`"),
        ("update emp(1, 3) :- E: emp.", "write `emp[…].… := …`"),
        ("update emp set pay = 3.", "write `emp[…].… := …`"),
        ("delete friend(1, 2).", "write `-friend(…)`"),
        ("delete friend(1, X) :- X > 1.", "write `-friend(…)`"),
        ("delete from friend.", "write `-emp(…)`"),
        ("delete :- friend(X, X).", "write `- :- …`"),
        (".rel n(a: int) key a delete n(1).", "write `-n(…)`"),
    ] {
        let e = db.run(src).unwrap_err();
        assert!(e.message.contains(new), "{src}: {e}");
    }
    let names = "?- friend(delete, X).";
    assert!(!db.run(names).unwrap_err().message.contains("write"));
    for src in [".rel delete(a: int)", ".rel update(a: int)"] {
        let e = db.run(src).unwrap_err();
        assert!(e.message.contains("is a reserved word"), "{e}");
    }
}

/// A key that isn't written as it is.
#[test]
fn a_key_from_a_calculation() {
    let mut db = db(EMP);
    db.run("emp[day(D)].pay := 7 :- D = date(\"2026-01-04\").")
        .unwrap();
    db.run("emp[1 + 1].pay := 8.").unwrap();
    db.run("emp[5] := (name: eve, pay: 1, bonus: null, boss: null, email: null).")
        .unwrap();
    db.run("-emp[day(date(\"2026-01-05\"))].").unwrap();
    assert_eq!(
        found(&mut db, "?- E: emp, E.pay = P, P < 50."),
        ["2|8", "4|7"]
    );
    assert_eq!(found(&mut db, "?- E: emp."), ["1", "2", "3", "4"]);
    let e = wrong(&mut db, "emp[day(D)].pay := 7 :- D = date(\"2026-01-09\").");
    assert!(e.contains("there is no `emp[day(D)]`"), "{e}");
}

/// A constraint goes with a `-`, whatever its names are, and the same `-` again does nothing.
#[test]
fn a_constraint_can_be_removed() {
    let mut db = db(EMP);
    db.run(":- friend(X, X).").unwrap();
    wrong(&mut db, "friend(2, 2).");
    db.run("- :- friend(A, A). - :- friend(A, A). friend(2, 2).")
        .unwrap();
    assert!(db
        .source()
        .unwrap()
        .iter()
        .all(|c| !c.contains("friend(X, X)")));
    let e = wrong(&mut db, "- :- friend(X, $a).");
    assert!(e.contains("can't use parameter `$a`"), "{e}");
}

/// Tables from before the program, also one whose key the database doesn't know about.
#[test]
fn tables_of_others() {
    for table in [
        "CREATE TABLE old (id INTEGER PRIMARY KEY, name TEXT NOT NULL, pay REAL)",
        "CREATE TABLE old (id INT PRIMARY KEY, name TEXT NOT NULL, pay REAL)",
        "CREATE TABLE old (id INT NOT NULL UNIQUE, name TEXT NOT NULL, pay REAL, more TEXT DEFAULT 'm')",
    ] {
        let conn = TursoConn::open(":memory:").unwrap();
        conn.execute(table, &[]).unwrap();
        conn.execute("INSERT INTO old (id, name, pay) VALUES (1, 'a', 10), (2, 'b', NULL)", &[]).unwrap();
        let mut db = Db::open(conn).unwrap();
        db.run(".rel emp(id: int, name: text, pay: real?) key id table \"old\"").unwrap();
        let rows = "?- emp(I, N, _), not (I = 0).";
        let run = |db: &mut Db<TursoConn>, src: &str| {
            let before = found(db, "?- E: emp, emp[E].");
            let got = db.run(src).map(|_| ()).map_err(|e| e.message);
            if got.is_err() {
                // All or nothing.
                assert_eq!(found(db, "?- E: emp, emp[E]."), before, "{table}: {src}");
            }
            got
        };
        run(&mut db, "emp[1].pay := emp[1].pay * 2.").unwrap();
        assert_eq!(found(&mut db, "?- emp[1].pay."), ["20.0"], "{table}");
        run(&mut db, "emp[I] := (name: c, pay: 1.5) :- (I = 2 or I = 3).").unwrap();
        assert_eq!(found(&mut db, rows), ["1|a", "2|c", "3|c"], "{table}");
        run(&mut db, "-emp[2]. -emp[2]. -E :- E: emp, E.pay > 10.").unwrap();
        assert_eq!(found(&mut db, rows), ["3|c"], "{table}");
        assert!(run(&mut db, "emp[3].pay := 1. emp[8].pay := 1.").is_err());
        assert!(run(&mut db, "emp[E + 1] := (name: d, pay: E.pay / 0.0) :- E: emp.").is_err());
    }
}
