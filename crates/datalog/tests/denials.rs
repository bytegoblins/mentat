//! Persistent integrity constraints on real Turso transactions.
#![allow(clippy::unwrap_used, clippy::panic)]

use mentat_datalog::{Constraint, ConstraintState, Db, Value, Violation};
use mentat_turso::TursoConn;
use sql_traits::conn::SqlConn;

fn db() -> Db<TursoConn> {
    Db::open(TursoConn::open(":memory:").unwrap()).unwrap()
}

const GRAPH: &str = ".rel edge(a: int, b: int)
    reach(A,B) :- edge(A,B).
    reach(A,C) :- reach(A,B), edge(B,C).
    :- reach(N,N).";

#[test]
fn violation_reports_a_binding_and_rolls_back_the_whole_program() {
    let mut db = db();
    db.run(GRAPH).unwrap();
    db.run("edge(1,2).").unwrap();
    let log = db.log().unwrap();
    let e = db.run("edge(2,3). edge(3,1).").unwrap_err();
    // The constraint is from another program.
    assert!(e.pos.is_none());
    assert!(
        e.message.contains(":- reach(N,N).") && e.message.contains("N = "),
        "{e}"
    );
    assert_eq!(db.log().unwrap(), log);
    assert_eq!(db.run("?- edge(A,B).").unwrap()[0].rows.len(), 1);
}

#[test]
fn check_once_at_outer_commit() {
    let mut db = db();
    db.run(GRAPH).unwrap();
    let mut tx = db.begin().unwrap();
    tx.run("edge(1,2). edge(2,1).").unwrap();
    tx.run("delete edge(2,1).").unwrap();
    tx.commit().unwrap();
    let mut tx = db.begin().unwrap();
    tx.run("edge(2,3).").unwrap();
    tx.run("edge(3,1).").unwrap();
    assert!(tx.commit().is_err());
    assert_eq!(db.run("?- edge(A,B).").unwrap()[0].rows.len(), 1);
}

#[test]
fn declarations_check_existing_rows_and_are_atomic() {
    let mut db = db();
    db.run(".rel flag(n: int) flag(1).").unwrap();
    assert!(db
        .run(":- flag(1).")
        .unwrap_err()
        .message
        .contains("constraint violated"));
    db.run("flag(2).").unwrap();
    db.run("delete flag(1). :- flag(1).").unwrap();
    assert!(db.run("flag(1).").is_err());
    assert!(db.run(":- flag($n).").is_err());
    assert!(db.run(":- not flag(X).").is_err());
    assert!(db.run(":- missing(X).").is_err());
    assert!(db.prepare(":- flag(3).").is_err());
}

#[test]
fn catalog_refresh_paths_and_prepared_writes() {
    let mut db = db();
    db.run(".rel edge(a: int,b: int) edge(1,2).").unwrap();
    let mut other = Db::open(db.conn().reconnect().unwrap()).unwrap();
    let mut insert = other.prepare("edge(2,$b).").unwrap();
    db.run(":- edge+(N,N). :- edge+(N, N).").unwrap();
    let err = other
        .run_prepared(&mut insert, &[("b", Value::Int(1))])
        .unwrap_err();
    assert!(err.message.contains("constraint violated"), "{err}");
    let mut reopened = Db::open(db.conn().reconnect().unwrap()).unwrap();
    assert!(reopened.run("edge(2,1).").is_err());
    reopened.run("edge(2,3).").unwrap();
}

#[test]
fn deletion_can_break_a_negative_condition() {
    let mut db = db();
    db.run(
        ".rel job(id: int) .rel done(id: int)
            job(1). done(1). :- job(I), not done(I).",
    )
    .unwrap();
    assert!(db.run("delete done(1).").is_err());
    assert_eq!(db.run("?- done(1).").unwrap()[0].rows.len(), 1);
}

#[test]
fn constraint_removal_is_transactional_and_survives_reopen() {
    let mut db = db();
    db.run(GRAPH).unwrap();
    db.run(":- reach(N, N).").unwrap();
    let mut tx = db.begin().unwrap();
    assert!(tx.drop_constraint(":- reach(N,N).").unwrap());
    tx.rollback();
    assert!(db.run("edge(1,1).").is_err());
    assert!(db.drop_constraint(":- reach(N, N).").unwrap());
    assert!(!db.drop_constraint(":- reach(N,N).").unwrap());
    let mut reopened = Db::open(db.conn().reconnect().unwrap()).unwrap();
    reopened.run("edge(1,1).").unwrap();
}

#[test]
fn store_and_rule_changes_cannot_bypass_a_denial() {
    let mut db = db();
    db.run(GRAPH).unwrap();
    db.run(".store reach edge(1,2). ?- reach(X,Y).").unwrap();
    assert!(db.run("edge(2,1).").is_err());
    assert!(db.drop_rules("reach").is_err());
    assert!(db.run("reach(X,X) :- edge(X,_).").is_err());
    assert_eq!(db.run("?- reach(X,Y).").unwrap()[0].rows.len(), 1);
}

#[test]
fn update_and_bulk_insert_follow_the_same_commit_path() {
    let mut db = db();
    db.run(
        ".rel person(id: int, name: text, boss: person?) key id
        person(1, ann, null). person(3, cat, 1).
        :- person+(id: N, boss: N).",
    )
    .unwrap();
    assert!(db.run("update person(id: 1, boss: 3).").is_err());
    assert!(db
        .insert(
            "person",
            [vec![Value::Int(4), Value::Text("d".into()), Value::Int(4)]]
        )
        .is_err());
    assert_eq!(db.run("?- person(1, ann, null).").unwrap()[0].rows.len(), 1);
    assert!(db.run("?- person(4,_,_).").unwrap()[0].rows.is_empty());
}

/// Reads `edge` by its second column, which has no index until a query needs it.
const BACK: &str = ".rel edge(a: int, b: int)
    back(X, Y) :- edge(X, Y).
    back(X, Z) :- edge(X, Y), back(Y, Z).";

#[test]
fn a_check_makes_the_indexes_it_needs() {
    for facts in ["", "edge(1, 2)."] {
        let mut db = db();
        db.run(&format!("{BACK} :- back(N, N). {facts}")).unwrap();
        db.run("edge(1, 2). edge(2, 3).").unwrap();
        let mut other = Db::open(db.conn().reconnect().unwrap()).unwrap();
        for db in [&mut db, &mut other] {
            let e = db.run("edge(3, 1).").unwrap_err().message;
            assert!(e.contains("constraint violated"), "{e}");
        }
        other.run("edge(3, 4).").unwrap();
    }
}

#[test]
fn a_dropped_index_is_made_again() {
    let mut db = db();
    // Indexes that go unused for a row are dropped.
    db.set_count_from(1);
    db.run(&format!("{BACK} .rel on(n: int) :- on(1), back(N, N)."))
        .unwrap();
    for i in 0..40 {
        db.run(&format!("edge({i}, {}).", i + 1)).unwrap();
        db.run(&format!("delete edge({i}, _). edge({i}, {}).", i + 1))
            .unwrap();
    }
    db.run("edge(40, 0).").unwrap();
    assert!(db.run("on(1).").is_err());
}

#[test]
fn a_check_starts_from_the_values_it_has() {
    let mut db = db();
    // All of `n` takes more rounds than allowed.
    db.run(
        ".rel t(v: int) t(1). t(19990).
        n(X, X) :- t(X). n(X, Z) :- n(X, Y), Y < 20000, Z = Y + 1.
        :- n(19990, 5).",
    )
    .unwrap();
    db.run("t(2).").unwrap();
    db.run(":- n(19990, 19995).").unwrap_err();
}

#[test]
fn errors_in_a_check_name_the_constraint() {
    let fails = |src: &str, write: &str, constraint: &str, why: &str| {
        let mut db = db();
        db.run(src).unwrap();
        let e = db.run(write).unwrap_err();
        assert!(e.pos.is_none(), "{e}");
        assert!(!e.message.contains("violated"), "{e}");
        assert!(e.message.contains(constraint), "{e}");
        assert!(e.message.contains(why), "{e}");
        assert!(db.run("?- t(K, V).").unwrap()[0].rows.is_empty());
    };
    fails(
        ".rel t(k: int, v: int) n(X) :- t(_, X). n(Y) :- n(X), Y = X + 1. :- n(X), X < 0.",
        "t(1, 1).",
        ":- n(X), X < 0.",
        "may never end",
    );
    fails(
        ".rel t(k: int, v: int) :- t(K, V), Z = V * 9223372036854775807.",
        "t(1, 3).",
        "Z = V * 9223372036854775807.",
        "too large for an int",
    );
    fails(
        ".rel t(k: int, v: real) :- t(K, V), Z = V * 1e308 - V * 1e308.",
        "t(1, 1e10).",
        "V * 1e308.",
        "gave no number",
    );
}

#[test]
fn a_check_does_without_the_start_if_that_makes_a_number_too_large() {
    let mut db = db();
    // From 4 backwards, no sum is too large. From 1 on, the first two costs together are.
    db.run(
        ".rel e(a: int, b: int, n: int) .rel end(x: int)
        .rel r(x: int, n: int) key x merge min(n)
        r(X, N) :- end(X), N = 0. r(X, N) :- e(X, Y, A), r(Y, B), N = A + B.
        :- r(1, N), N < 0.",
    )
    .unwrap();
    db.run(
        "e(1, 2, 5000000000000000000). e(2, 3, 5000000000000000000).
        e(3, 4, -5000000000000000000). end(4).",
    )
    .unwrap();
    // What the transaction did before the check is still there.
    assert_eq!(db.run("?- e(A, B, N).").unwrap()[0].rows.len(), 3);
    let e = db.run("e(1, 4, -1).").unwrap_err().message;
    assert!(e.contains("constraint violated"), "{e}");
}

#[test]
fn moving_columns_never_changes_what_a_constraint_means() {
    let tables = [
        ("", "id: int, age: int, x: int"),
        ("table \"t\"", "id: int, age: int, x: int"),
    ];
    for (table, cols) in tables {
        let mut db = db();
        if !table.is_empty() {
            let sql = "CREATE TABLE t (id INTEGER PRIMARY KEY, age INTEGER NOT NULL, \
                       x INTEGER NOT NULL)";
            db.conn().execute_batch(sql).unwrap();
        }
        db.run(&format!(
            ".rel p({cols}) key id {table} p(1, 5, -7). :- p(_, A, _), A < 0."
        ))
        .unwrap();
        let swap = format!(".change p(id: int, x: int, age: int) key id {table}");
        let e = db.run(&swap).unwrap_err().message;
        assert!(
            e.contains("the constraint :- p(_, A, _), A < 0.") && e.contains("by their places"),
            "{e}"
        );
        // It still means the age.
        assert!(db.run("p(2, -1, 0).").is_err());

        let mut tx = db.begin().unwrap();
        assert!(tx.drop_constraint(":- p(_, A, _), A < 0.").unwrap());
        tx.run(&format!("{swap} :- p(age: A), A < 0.")).unwrap();
        tx.commit().unwrap();
        db.run("p(id: 2, age: 1, x: -1).").unwrap();
        assert!(db.run("p(id: 3, age: -1, x: 1).").is_err());
        // Names go along.
        db.run(&format!(".change p({cols}) key id {table}"))
            .unwrap();
        assert!(db.run("p(id: 3, age: -1, x: 1).").is_err());
    }
}

#[test]
fn moving_columns_of_an_existing_table_needs_names_in_rules() {
    let mut db = db();
    let sql = "CREATE TABLE t (id INTEGER PRIMARY KEY, age INTEGER NOT NULL, x INTEGER NOT NULL)";
    db.conn().execute_batch(sql).unwrap();
    db.run(
        ".rel p(id: int, age: int, x: int) key id table \"t\" p(1, 5, -7).
         neg(I) :- p(I, A, _), A < 0.",
    )
    .unwrap();
    let swap = ".change p(id: int, x: int, age: int) key id table \"t\"";
    let e = db.run(swap).unwrap_err().message;
    assert!(e.contains("`neg` reads the columns of `p`"), "{e}");
    db.run(&format!("{swap} neg(I) :- p(id: I, age: A), A < 0."))
        .unwrap();
    assert!(db.run("?- neg(X).").unwrap()[0].rows.is_empty());
}

/// What the last write did: no check, a short one, or a full one.
fn way(db: &mut Db<TursoConn>, text: &str) -> (&'static str, Option<String>) {
    let before = db.check_counts();
    let e = db.run(text).err().map(|e| e.message);
    let n: Vec<usize> = (0..3).map(|i| db.check_counts()[i] - before[i]).collect();
    let which = match n.as_slice() {
        [1, 0, 0] => "none",
        [0, 1, 0] => "short",
        [0, 0, 1] => "full",
        n => panic!("{text} counts {n:?}"),
    };
    (which, e)
}

/// Run `ok`, which breaks nothing, and then `bad`, which does. `how`: the checks.
fn breaks(setup: &str, ok: &[(&str, &str)], bad: (&str, &str)) {
    for twice in [false, true] {
        let mut db = db();
        db.set_twice(twice);
        db.run(setup).unwrap();
        for (text, how) in ok {
            assert_eq!(way(&mut db, text), (*how, None), "{setup} {text}");
        }
        let (how, e) = way(&mut db, bad.0);
        let e = e.unwrap_or_else(|| panic!("{setup} {} is accepted", bad.0));
        assert!(e.starts_with("constraint violated: "), "{e}");
        assert_eq!(how, bad.1, "{setup} {}", bad.0);
    }
}

#[test]
fn only_what_can_break_a_constraint_is_checked() {
    let jobs = ".rel job(i: int) .rel done(i: int) .rel other(x: int) :- job(I), not done(I).
        done(1). job(1).";
    let ok = [
        ("other(1).", "none"),
        ("done(2).", "none"),
        ("job(2).", "short"),
        ("delete job(2).", "none"),
        ("delete done(2).", "short"),
        // Nothing is new.
        ("job(1).", "none"),
    ];
    let ok = |n| ok.iter().take(n).copied().collect::<Vec<_>>();
    // The last one writes nothing, so nobody looks at the constraints.
    breaks(jobs, &ok(5), ("job(3).", "short"));
    breaks(jobs, &ok(5), ("delete done(1).", "short"));

    let update = ".rel p(id: int, age: int, x: int) key id :- p(age: A), A < 0. p(1, 5, 5).";
    let ok = [
        ("update p(id: 1, x: 3).", "short"),
        ("p(2, 1, 1).", "short"),
    ];
    breaks(update, &ok, ("update p(id: 1, age: -1).", "short"));
    breaks(
        update,
        &ok,
        ("update p(id: I, age: -1) :- p(id: I), I > 1.", "short"),
    );
}

#[test]
fn a_new_edge_is_looked_at_from_both_ends() {
    let rules = [
        ("edge+", ""),
        (
            "walk",
            "walk(A, B) :- edge(A, B). walk(A, C) :- walk(A, B), edge(B, C).",
        ),
        (
            "walk",
            "walk(A, C) :- edge(A, B), walk(B, C). walk(X, Y) :- edge(X, Y).",
        ),
        (
            "walk",
            "walk(A, B) :- edge(A, B). walk(A, C) :- walk(B, C), walk(A, B).",
        ),
        (
            "walk",
            "step(A, B) :- edge(A, B). walk(A, B) :- step(A, B). walk(A, C) :- walk(A, B), step(B, C).",
        ),
    ];
    for (path, rules) in rules {
        let decl = format!(".rel edge(a: int, b: int) .rel bad(a: int, b: int) {rules}");
        let cycle = format!("{decl} :- {path}(N, N). edge(1, 2). edge(3, 4).");
        let ok = [("edge(2, 3).", "short"), ("delete edge(2, 3).", "none")];
        breaks(&cycle, &ok, ("edge(2, 3). edge(4, 1).", "short"));
        breaks(&cycle, &ok, ("edge(7, 7).", "short"));

        let ends = format!("{decl} :- bad(X, Y), {path}(X, Y). bad(1, 4). edge(1, 2). edge(3, 4).");
        let ok = [("edge(4, 1).", "short"), ("edge(3, 1).", "short")];
        // In the middle, at either end, and all of it.
        breaks(&ends, &ok, ("edge(2, 3).", "short"));
        breaks(&ends, &ok, ("bad(3, 2).", "short"));
        breaks(&ends, &ok, ("edge(5, 6). bad(5, 6).", "short"));
        breaks(
            &ends,
            &ok,
            (
                "bad(1, 6). edge(4, 5). edge(5, 6). edge(2, 7). edge(7, 3).",
                "short",
            ),
        );
        let fixed = format!("{decl} :- {path}(1, 4). edge(1, 2). edge(3, 4).");
        breaks(&fixed, &ok, ("edge(2, 3).", "short"));
        let first = format!("{decl} :- {path}(_, 9).");
        breaks(
            &first,
            &[("edge(9, 1).", "short")],
            ("edge(1, 9).", "short"),
        );
    }
    let star = ".rel edge(a: int, b: int) :- edge*(5, 5). edge(1, 2).";
    breaks(star, &[("edge(2, 3).", "short")], ("edge(3, 5).", "short"));
    let nodes = ".rel n(id: int) key id .rel edge(a: n, b: n) :- edge*(X, 5), X > 2. n(1).";
    breaks(nodes, &[("n(2). edge(1, 2).", "short")], ("n(5).", "short"));
}

#[test]
fn other_rules_are_checked_in_full() {
    let decl = ".rel edge(a: int, b: int) .rel on(x: int)";
    let deg = format!("{decl} deg(X, count(Y)) :- edge(X, Y). :- deg(X, 1), on(X). on(1).");
    let ok = [("edge(1, 2). edge(1, 3).", "full"), ("on(2).", "short")];
    // The count falls.
    breaks(&deg, &ok, ("delete edge(1, 2).", "full"));

    let cut = format!("{decl} :- on(X), not edge+(X, 4). edge(1, 2). edge(2, 4). on(1).");
    let ok = [("edge(1, 5).", "none"), ("delete edge(1, 5).", "short")];
    breaks(&cut, &ok, ("delete edge(2, 4).", "short"));
    breaks(&cut, &ok, ("on(5).", "short"));

    // A count under `not`.
    let few = format!(
        "{decl} deg(X, count(Y)) :- edge(X, Y). two(X) :- deg(X, N), N > 1. :- on(X), not two(X).
         edge(1, 2). edge(1, 3). edge(1, 4). on(1)."
    );
    let ok = [("delete edge(1, 4).", "full")];
    breaks(&few, &ok, ("delete edge(1, 2).", "full"));

    let mutual = format!(
        "{decl} odd(X, Y) :- edge(X, Y). odd(X, Z) :- even(X, Y), edge(Y, Z).
         even(X, Z) :- odd(X, Y), edge(Y, Z). :- even(X, X)."
    );
    breaks(&mutual, &[("edge(1, 2).", "full")], ("edge(2, 1).", "full"));

    // Alike, but not all paths: only those that end in an `on`.
    let not_all = format!(
        "{decl} to(X, Y) :- edge(X, Y), on(Y). to(X, Z) :- edge(X, Y), to(Y, Z). :- to(1, 3)."
    );
    breaks(
        &not_all,
        &[("edge(1, 2). edge(2, 3).", "full")],
        ("on(3).", "full"),
    );
}

#[test]
fn a_rule_that_goes_can_break_a_constraint() {
    let mut db = db();
    db.run(
        ".rel job(i: int) .rel done(i: int) .rel old(i: int) done(I) :- old(I).
         old(1). job(1). :- job(I), not done(I).",
    )
    .unwrap();
    let e = db.drop_rules("done").unwrap_err().message;
    assert!(e.contains("constraint violated"), "{e}");
    db.run("done(1).").unwrap();
    db.drop_rules("done").unwrap();
    assert!(db.run("delete done(1).").is_err());
}

#[test]
fn nothing_makes_a_transaction_forget_what_it_changed() {
    let setup = ".rel edge(a: int, b: int) .rel other(x: int) :- edge+(N, N).
        far(A, B) :- edge(A, B). far(A, C) :- far(A, B), edge(B, C). .store far
        edge(1, 2). ?- far(1, X).";
    type Act = fn(&mut mentat_datalog::Transaction<'_, TursoConn>);
    let acts: [Act; 5] = [
        // Stored results take in the changes.
        |tx| assert_eq!(tx.run("?- far(1, X).").unwrap()[0].rows.len(), 2),
        |tx| {
            tx.what_if(|tx| tx.run("edge(5, 6). delete edge(2, _)."))
                .unwrap();
        },
        |tx| assert!(tx.run("edge(5, 6). other(1). other(\"x\").").is_err()),
        // They get other rowids in between.
        |tx| {
            tx.what_if(|tx| tx.run(".change edge(b: int, c: int = 0, a: int)"))
                .unwrap_err();
            tx.what_if(|tx| tx.run(".change edge(a: int, b: int) no history drop history"))
                .unwrap();
        },
        |tx| {
            tx.run("other(1). delete other(_).").unwrap();
        },
    ];
    for (i, act) in acts.iter().enumerate() {
        for most in [0, 1, 1000] {
            let mut db = db();
            db.run(setup).unwrap();
            db.set_most_news(most);
            let mut tx = db.begin().unwrap();
            tx.run("edge(2, 1).").unwrap();
            act(&mut tx);
            let e = tx.commit().unwrap_err().message;
            assert!(e.contains("constraint violated"), "{i} {most} {e}");
            assert_eq!(db.run("?- edge(A, B).").unwrap()[0].rows.len(), 1);
            let (how, e) = way(&mut db, "edge(2, 3).");
            assert_eq!(e, None);
            // At most so many, and one row came.
            assert_eq!(how, if most == 0 { "full" } else { "short" }, "{i}");
        }
    }
}

#[test]
fn sql_in_a_transaction_leads_to_a_full_check() {
    let mut db = db();
    db.conn()
        .execute_batch(
            "CREATE TABLE t (x INTEGER NOT NULL); CREATE TABLE copy (x INTEGER NOT NULL);
             CREATE TRIGGER also AFTER INSERT ON t BEGIN INSERT INTO copy VALUES (NEW.x); END",
        )
        .unwrap();
    db.run(
        ".rel t(x: int) table \"t\" .rel same(x: int) table \"t\" .rel copy(x: int) table \"copy\"
         .rel other(x: int)
         :- same(X), X > 9. :- copy(X), X > 5.",
    )
    .unwrap();
    assert!(db.run("t(7).").unwrap_err().message.contains(":- copy(X)"));
    assert!(db.run("t(10).").is_err());
    db.run("t(1). delete t(1).").unwrap();

    let tx = db.begin().unwrap();
    tx.conn()
        .execute_batch("INSERT INTO copy VALUES (6)")
        .unwrap();
    assert!(tx.commit().is_err());

    // Outside of one we find it at the next write, to whatever.
    db.conn()
        .execute_batch("INSERT INTO copy VALUES (6)")
        .unwrap();
    db.run("?- t(X).").unwrap();
    for _ in 0..2 {
        assert!(db.run("other(1).").is_err());
    }
    db.conn()
        .execute_batch("DELETE FROM copy WHERE x = 6")
        .unwrap();
    db.run("other(1).").unwrap();
    let before = db.check_counts();
    db.run("other(2).").unwrap();
    assert_eq!(db.check_counts()[0], before[0] + 2);
}

#[test]
fn constraints_can_search_texts() {
    let setup = ".rel note(id: int, body: text) key id search body .rel on(id: int)
        note(1, \"fire and ice\"). note(2, \"water\"). on(2).
        :- note(id: I, body: B), match(B, \"fire\"), on(I).";
    let ok = [
        ("note(3, \"more ice\").", "full"),
        ("note(4, \"fire\").", "full"),
        ("on(3).", "short"),
        ("update note(id: 3, body: \"water\").", "full"),
    ];
    for n in 0..=ok.len() {
        let ok = &ok[..n];
        breaks(setup, ok, ("on(1).", "short"));
        breaks(setup, ok, ("note(5, \"the fire\"). on(5).", "full"));
        breaks(
            &setup,
            ok,
            ("update note(id: 2, body: \"on fire\").", "full"),
        );
    }
}

#[test]
fn constraints_like_those_of_sqlite() {
    let decl = ".rel person(id: int, email: text, age: int?, boss: person?) key id
        person(1, \"ann@x\", 40, null). person(2, \"bob@x\", null, 1).\n";
    let with = |c: &str| format!("{decl} {c}");
    let more = ("person(3, \"cat@x\", null, 2).", "short");

    let unique = with(":- person(id: A, email: E), person(id: B, email: E), A != B.");
    breaks(
        &unique,
        &[more],
        ("person(4, \"bob@x\", 1, null).", "short"),
    );
    breaks(
        &unique,
        &[more],
        ("update person(id: 1, email: \"bob@x\").", "short"),
    );

    let check = with(":- person(age: A), A < 0.");
    let ok = [more, ("update person(id: 1, age: null).", "short")];
    breaks(&check, &ok, ("update person(id: 2, age: -1).", "short"));

    let key = with(":- person(boss: B), not person(id: B).");
    let ok = [more, ("delete person(id: 3).", "short")];
    breaks(&key, &ok, ("delete person(id: 1).", "short"));
    breaks(&key, &ok, ("person(4, \"dan@x\", null, 9).", "short"));

    let cycle = with(":- person+(id: N, boss: N).");
    breaks(&cycle, &[more], ("update person(id: 1, boss: 3).", "short"));
}

#[test]
fn constraints_on_every_type() {
    let day = |d: u32| format!("2026-12-{d:02}");
    let types = [
        ("real", "1.5".to_string(), "2.5".to_string()),
        ("text", "\"it's\"".into(), "\"\"".into()),
        ("bool", "true".into(), "false".into()),
        ("bytes", "bytes(\"00ff\")".into(), "bytes(\"\")".into()),
        ("date", format!("\"{}\"", day(1)), format!("\"{}\"", day(2))),
        (
            "time",
            format!("\"{} 10:00\"", day(1)),
            format!("\"{} 10:00:00.5\"", day(1)),
        ),
        (
            "uuid",
            "\"00000000-0000-0000-0000-000000000001\"".into(),
            "\"00000000-0000-0000-0000-000000000002\"".into(),
        ),
    ];
    for (ty, a, b) in types {
        let setup = format!(
            ".rel p(id: int, v: {ty}?) key id .rel ok(v: {ty}) .rel no(v: {ty})
             ok({a}). ok({b}). no({b}). p(1, {a}). p(2, null).
             :- p(_, V), not ok(V). :- p(I, V), no(V), I > 5."
        );
        let run = |bad: String| {
            let mut db = db();
            db.set_twice(true);
            db.run(&setup).unwrap_or_else(|e| panic!("{ty} {e}"));
            db.run(&format!("p(3, {b}). p(6, {a}). p(7, null)."))
                .unwrap();
            let before = db.check_counts();
            let e = db.run(&bad).unwrap_err().message;
            assert!(e.starts_with("constraint violated"), "{ty} {bad} {e}");
            assert_eq!(db.check_counts()[2], before[2], "{ty} {bad}");
        };
        run(format!("delete ok({a})."));
        run(format!("delete ok({b})."));
        run(format!("p(8, {b})."));
        run(format!("no({a})."));
        run(format!("update p(id: 6, v: {b})."));
        run(format!("update p(id: 7, v: {b})."));
    }
}

#[test]
fn constraints_on_an_existing_table_see_its_values_as_we_do() {
    let mut db = db();
    db.conn()
        .execute_batch(
            "CREATE TABLE log (id INTEGER PRIMARY KEY, at INTEGER NOT NULL, size REAL);
             INSERT INTO log VALUES (1, 1764583200, 1.0)",
        )
        .unwrap();
    db.run(
        ".rel log(id: int, at: time as unix, size: real?) key id table \"log\"
         .rel closed(at: time) :- log(at: T), closed(T). :- log(size: S), S > 9.
         :- log(id: A, at: T), log(id: B, at: T), A < B.",
    )
    .unwrap();
    db.set_twice(true);
    db.run("closed(\"2025-12-01 11:00\"). log(2, \"2025-12-01 10:30\", null).")
        .unwrap();
    let before = db.check_counts();
    for bad in [
        "log(3, \"2025-12-01 11:00\", 1).",
        "log(3, \"2025-12-01 10:00\", 1).",
        "closed(\"2025-12-01 10:00\").",
        "log(3, \"2025-12-01 12:00\", 9.5).",
        "update log(id: 2, at: \"2025-12-01 10:00\").",
    ] {
        let e = db.run(bad).unwrap_err().message;
        assert!(e.starts_with("constraint violated"), "{bad} {e}");
    }
    assert_eq!(db.check_counts()[2], before[2]);
}

/// `holds`, `unknown`, or what is violated, for each constraint.
fn states(all: Result<Vec<Constraint>, mentat_datalog::Error>) -> Vec<String> {
    let state = |c: &Constraint| match &c.state {
        ConstraintState::Holds => "holds".to_string(),
        ConstraintState::Violated(v) => {
            assert_eq!(v.constraint, c.text);
            let mut found: Vec<String> = v.found.iter().map(shown).collect();
            found.sort();
            format!("{}{}", found.join("; "), if v.more { "; more" } else { "" })
        }
        ConstraintState::Unknown(e) => format!("unknown: {e}"),
    };
    all.unwrap().iter().map(state).collect()
}

fn shown(v: &Violation) -> String {
    let rows = v.matches.iter().map(|m| {
        let mut lines: Vec<String> = m.to_string().lines().map(str::to_string).collect();
        lines.sort();
        lines.join(" ")
    });
    rows.collect::<Vec<_>>().join(" + ")
}

#[test]
fn violations_show_whole_rows() {
    let mut db = db();
    db.run(
        ".rel t(id: int, v: int, note: text?) key id .rel node(id: int, w: int?) key id
         .rel link(a: int, b: int) .rel on(x: int)
         bad(X, Y) :- link(X, Y), X > 5.
         :- t(_, V, _), V < 0.
         :- link(_, X), not node(X, _).
         :- link+(N, N).
         :- bad(X, _), on(X).
         :- on(1), on(2).
         :- t(id: _I, v: 7).",
    )
    .unwrap();
    assert_eq!(states(db.violations(5)), ["holds"; 6]);
    // Not through a commit, since none of this could be committed.
    let mut tx = db.begin().unwrap();
    tx.run(
        "t(1, 1, null). t(2, -5, null). t(3, -5, \"a \\\"b\\\"\"). t(4, -6, x). t(5, 7, null).
         link(1, 2). link(2, 1). link(6, 9). link(7, 9). node(1, null). node(2, 3).
         on(1). on(2). on(6).",
    )
    .unwrap();
    assert_eq!(
        states(tx.violations(5)),
        [
            // The rows with a null in a column that the constraint doesn't name count too.
            "t(id: 2, v: -5, note: null) t(id: 3, v: -5, note: \"a \\\"b\\\"\"); \
             t(id: 4, v: -6, note: \"x\")",
            "link(a: 6, b: 9) link(a: 7, b: 9) + no node(id: 9, w: _)",
            "link+(1, 1); link+(2, 2)",
            "bad(6, _) + on(x: 6)",
            "on(x: 1) + on(x: 2)",
            "t(id: 5, v: 7, note: null)",
        ]
    );
    let few = states(tx.violations(1));
    assert!(few[0].ends_with("; more"), "{few:?}");
    assert!(
        few[1].contains("and more rows of `link`") && !few[1].contains("; more"),
        "{few:?}"
    );
    assert!(few[2].ends_with("; more"), "{few:?}");
    assert!(!few[4].contains("more"), "{few:?}");
    assert_eq!(states(tx.violations(0))[4], "; more");
    assert_eq!(states(tx.violations(usize::MAX)).len(), 6);
    // Looking changed nothing: it can be repaired, and is checked.
    assert!(tx.violations(3).is_ok());
    let e = tx.commit().unwrap_err();
    let v = e.violated.unwrap();
    assert_eq!(v.constraint, ":- t(_, V, _), V < 0.");
    assert!(!v.more && v.found.len() == 2, "{v}");
    assert_eq!(states(db.violations(5)), ["holds"; 6]);
}

#[test]
fn a_refused_write_says_which_rows() {
    let mut db = db();
    db.run(
        ".rel t(id: int, v: int, at: date) key id :- t(_, V, _), V < 0.
         t(1, 5, \"2024-01-01\").",
    )
    .unwrap();
    let e = db.run("t(2, -5, \"2024-02-03\").").unwrap_err();
    assert_eq!(
        e.message,
        "constraint violated: :- t(_, V, _), V < 0. (V = -5)\n  \
         t(id: 2, v: -5, at: \"2024-02-03\")"
    );
    let v = e.violated.unwrap();
    assert_eq!(v.found[0].values, [("V".to_string(), Value::Int(-5))]);
    assert_eq!(v.found[0].matches[0].columns, ["id", "v", "at"]);
    assert_eq!(v.found[0].matches[0].rows[0][0], Some(Value::Int(2)));
    // Not all of them.
    let many: String = (10..30)
        .map(|i| format!("t({i}, -{i}, \"2024-02-03\"). "))
        .collect();
    let e = db.run(&many).unwrap_err();
    assert!(e.message.ends_with("\nand more"), "{e}");
    assert_eq!(e.violated.unwrap().found.len(), 3);
    // Other errors have nothing of the kind.
    assert!(db.run("t(1).").unwrap_err().violated.is_none());
}

#[test]
fn violations_after_sql_from_outside() {
    let mut db = db();
    db.conn()
        .execute_batch("CREATE TABLE old (id INTEGER PRIMARY KEY, n, day)")
        .unwrap();
    db.run(
        ".rel old(id: int, n: int?, day: date? as \"YYYY-MM-DD\") key id table \"old\"
         .rel doc(id: int, body: text) key id search body
         .rel num(v: int)
         up(X) :- num(X).
         up(Y) :- up(X), Y = X + 1.
         :- old(id: I), I > 10.
         :- doc(id: _, body: B), match(B, \"secret\").
         :- up(X), X < 0.
         :- num(V), W = V * 9223372036854775807, W < 0.
         :- num(V), V > 100.
         doc(1, \"all is well\").",
    )
    .unwrap();
    // Uses the index for texts.
    db.run("?- doc(_, B), match(B, well).").unwrap();
    db.set_max_rounds(50);
    let other = db.conn().reconnect().unwrap();
    // Values that don't fit the columns, but the constraint doesn't read those.
    let sql = "INSERT INTO old VALUES (11, 'x', 'junk'), (12, 1e300, NULL);
        INSERT INTO doc (id, body) VALUES (2, 'a secret text');
        INSERT INTO num (v) VALUES (200), (3);";
    for by_us in [false, true] {
        match by_us {
            true => {
                other
                    .execute_batch("DELETE FROM old; DELETE FROM doc WHERE id = 2; DELETE FROM num")
                    .unwrap();
                assert!(states(db.violations(9)).iter().all(|s| s == "holds"));
                db.conn().execute_batch(sql).unwrap();
            }
            false => other.execute_batch(sql).unwrap(),
        }
        for _ in 0..2 {
            let s = states(db.violations(9));
            assert!(
                s[0].contains("old(id: 11, ") && s[0].contains("old(id: 12, "),
                "{s:?}"
            );
            assert_eq!(s[1], "doc(id: 2, body: \"a secret text\")");
            // One that can't be checked doesn't hide the others.
            assert!(
                s[2].starts_with("unknown: ") && s[2].contains("rounds"),
                "{s:?}"
            );
            assert!(
                s[3].starts_with("unknown: ") && s[3].contains("too large"),
                "{s:?}"
            );
            assert_eq!(s[4], "num(v: 200)");
        }
    }
}

#[test]
fn violations_change_nothing() {
    let mut db = db();
    db.run(".rel e(a: int, b: int) .rel f(x: int) :- e+(N, N). :- f(X), X < 0.")
        .unwrap();
    let log = db.log().unwrap();
    db.violations(5).unwrap();
    assert_eq!(db.log().unwrap(), log);
    let mut tx = db.begin().unwrap();
    tx.run("e(1, 2). e(2, 1).").unwrap();
    let broken = |s: &[String]| s.iter().map(|s| s != "holds").collect::<Vec<_>>();
    assert_eq!(broken(&states(tx.violations(1))), [true, false]);
    // It must not use up what the commit has to look at.
    assert!(tx.commit().is_err());
    let mut tx = db.begin().unwrap();
    tx.run("e(1, 2). e(2, 1).").unwrap();
    tx.violations(1).unwrap();
    tx.run("delete e(2, 1).").unwrap();
    assert_eq!(broken(&states(tx.violations(1))), [false, false]);
    tx.commit().unwrap();
    // In `what_if`, nothing is checked unless you ask.
    let s = db
        .what_if(|tx| {
            tx.run("f(-1).")?;
            Ok(states(tx.violations(3)))
        })
        .unwrap();
    assert_eq!(s, ["holds", "f(x: -1)"]);
    assert_eq!(states(db.violations(3)), ["holds", "holds"]);
}

#[test]
fn a_program_removes_constraints() {
    let mut db = db();
    db.run(
        ".rel t(a: int, b: int) .rel u(x: int) :- t+(N, N). :- t(X, Y), X > Y + 5. :- u(X), X < 0.",
    )
    .unwrap();
    // Any names and spaces, but not another meaning.
    db.run("delete :- t(X, X). delete :- t(X, Y), Y > X + 5. delete :- t(_, Y), Y > 1.")
        .unwrap();
    assert_eq!(db.violations(1).unwrap().len(), 3);
    db.run("delete :-  t+( M,M ) .").unwrap();
    assert_eq!(db.violations(1).unwrap().len(), 2);
    db.run("t(1, 2). t(2, 1).").unwrap();
    // The others are still checked, here and by others.
    assert!(db.run("t(10, 1).").is_err());
    assert!(db.run("u(-1).").is_err());
    let mut other = Db::open(db.conn().reconnect().unwrap()).unwrap();
    assert!(other.run("u(-1).").is_err());
    // It comes first, wherever it stands.
    db.run("t(10, 1). delete :- t(A, B), A > B + 5.").unwrap();
    other.run("t(11, 1).").unwrap();
    assert!(other.run("u(-1).").is_err());

    // Undone with the rest.
    assert!(db.run("delete :- u(X), X < 0. u(-1). nope(1).").is_err());
    assert!(db.run("u(-1).").is_err());
    let e = db
        .run("delete :- u(Y), Y < 0. :- u(X), X < 0.")
        .unwrap_err();
    assert!(e.message.contains("both deletes and declares"), "{e}");
    assert!(db.run("delete :- u($x).").is_err());
    assert!(db.prepare("delete :- u(X), X < 0.").is_err());

    // Two that are broken can go together.
    let raw = "INSERT INTO u (x) VALUES (-3)";
    db.run(":- u(X), X < -2.").unwrap();
    db.conn().execute_batch(raw).unwrap();
    db.run("delete :- u(X), X < -2. delete :- u(X), X < 0.")
        .unwrap();
    db.run("u(-1).").unwrap();
}

#[test]
fn names_of_variables_make_no_difference() {
    let mut db = db();
    db.run(
        ".rel e(a: int, b: int)
         :- e(X, Y), Y = X * 2, not e(Y, X). :- e(A, B), B = A * 2, not e(B, A).
         :- e(X, X). :- e(_, 3). :- e(X, 3).",
    )
    .unwrap();
    db.run(":- e(P, Q), Q = P * 2, not e(Q, P). :- e(X, Y), X = Y * 2, not e(Y, X).")
        .unwrap();
    let all: Vec<String> = db
        .violations(1)
        .unwrap()
        .into_iter()
        .map(|c| c.text)
        .collect();
    assert_eq!(all.len(), 5, "{all:?}");
    // From before we compared them this way.
    let sql = "INSERT INTO _dl_source (kind, name, source) VALUES ('deny', '', ':- e(Z, Z).')";
    db.conn().execute_batch(sql).unwrap();
    let mut db = Db::open(db.conn().reconnect().unwrap()).unwrap();
    assert_eq!(db.violations(1).unwrap().len(), 6);
    assert!(db.drop_constraint(":- e(K, K).").unwrap());
    assert!(!db.drop_constraint(":- e(X, X).").unwrap());
    db.run("e(4, 4).").unwrap();
    let mut db = Db::open(db.conn().reconnect().unwrap()).unwrap();
    assert_eq!(db.violations(1).unwrap().len(), 4);
}

#[test]
fn a_change_can_replace_a_constraint() {
    let mut db = db();
    db.run(".rel p(id: int, age: int) key id p(1, 5). :- p(age: A), A < 0. :- p(id: I), I < 0.")
        .unwrap();
    let rename = ".change p(id: int, years was age: int) key id";
    let e = db.run(rename).unwrap_err().message;
    assert!(
        e.contains("the constraint :- p(age: A), A < 0. doesn't work any more")
            && e.contains("no column `age`")
            && e.contains("delete :- p(age: A), A < 0."),
        "{e}"
    );
    // If the new one is wrong, that's another error.
    let e = db
        .run(&format!(
            "{rename} delete :- p(age: A), A < 0. :- p(yeers: A), A < 0."
        ))
        .unwrap_err();
    assert!(
        e.message.contains("no column `yeers`") && e.pos.is_some(),
        "{e}"
    );
    let whole = format!("{rename} delete :- p(age: A), A < 0. :- p(years: A), A < 0.");
    db.run(&whole).unwrap();
    db.run(&whole).unwrap();
    assert!(db.run("p(2, -1).").is_err());
    assert!(db.run("p(-2, 1).").is_err());
    assert_eq!(db.violations(1).unwrap().len(), 2);
    // The new one is checked against the rows that are there.
    let e = db
        .run("delete :- p(years: A), A < 0. :- p(years: A), A < 6.")
        .unwrap_err();
    assert!(e.message.contains("(A = 5)"), "{e}");

    // By place, a new one means the new columns.
    let mut db = self::db();
    db.run(".rel q(id: int, a: int, b: int) key id q(1, 2, -3). :- q(_, A, _), A < 0.")
        .unwrap();
    let swap = ".change q(id: int, b: int, a: int) key id";
    let e = db.run(swap).unwrap_err().message;
    assert!(e.contains("delete :- q(_, A, _), A < 0."), "{e}");
    db.run(&format!(
        "{swap} delete :- q(_, A, _), A < 0. :- q(_, _, A), A < 0."
    ))
    .unwrap();
    db.run("q(2, -1, 1).").unwrap();
    assert!(db.run("q(3, 1, -1).").is_err());
}

#[test]
fn rows_that_go_under_not_lead_back_to_the_constraint() {
    // A path under `not`, with more conditions, as for an address book.
    let book = ".rel link(a: int, b: int) .rel addr(x: int) .rel off(x: int)
        reach(X, Y) :- link(X, Y). reach(X, Z) :- reach(X, Y), link(Y, Z).
        lookup(X, A) :- reach(X, A), addr(A), not off(A).
        :- link(N, _), not lookup(N, _).
        addr(8). addr(9). addr(77). link(1, 2). link(2, 3). link(3, 8). link(2, 9). ";
    breaks(
        book,
        &[
            // Another way is left.
            ("delete link(2, 9).", "short"),
            ("link(2, 9).", "short"),
            ("delete addr(8). link(3, 9).", "short"),
            ("delete addr(77).", "short"),
            ("off(8).", "short"),
            ("delete off(8).", "none"),
            ("addr(8).", "none"),
        ],
        // 1 and 2 have it only through 3.
        ("delete link(2, 9). delete link(3, 9). off(8).", "short"),
    );
    breaks(book, &[], ("delete link(3, 8). link(3, 7).", "short"));
    breaks(book, &[], ("off(8). off(9).", "short"));
    breaks(book, &[], ("delete addr(8). delete addr(9).", "short"));

    // Two rules, two `not`s and a calculation.
    let nested = ".rel on(x: int) .rel a(x: int) .rel b(x: int, y: int) .rel c(y: int)
        good(X) :- a(X), not bad(X). good(X) :- b(X, 5).
        bad(X) :- b(X, Y), c(Y).
        :- on(X), not good(X).
        a(1). a(2). b(1, 3). b(2, 5). on(1). on(2). ";
    breaks(
        nested,
        &[
            ("c(4).", "short"),
            ("delete a(2).", "short"),
            ("a(3).", "none"),
            ("delete c(4).", "none"),
        ],
        ("c(3).", "short"),
    );
    breaks(
        nested,
        &[],
        ("c(5). b(1, 5). delete a(2). delete b(2, 5).", "short"),
    );
    let next = ".rel n(x: int) .rel on(x: int) after(Y) :- n(X), Y = X + 1.
        :- on(Y), not after(Y). n(1). n(2). on(2). ";
    breaks(
        next,
        &[("delete n(2).", "short")],
        ("delete n(1).", "short"),
    );
    // What goes says nothing about which rows it concerns.
    let any = ".rel on(x: int) .rel k(x: int, y: int) some(X) :- on(X), k(_, _).
        :- on(X), not some(X). k(1, 2). k(2, 2). on(3). ";
    breaks(
        any,
        &[("delete k(1, _).", "full")],
        ("delete k(2, _).", "full"),
    );
    // Rules within rules that use the same names for different things.
    let names = ".rel on(x: int) .rel k(x: int, y: int) .rel b(x: int)
        bad(X) :- k(X, Y), b(Y). good(X) :- k(X, Y), not bad(Y). :- on(X), not good(X).
        k(1, 2). k(2, 3). on(1). ";
    breaks(names, &[("b(2).", "short")], ("b(3).", "short"));
    // Not even if another rule does say so.
    let either = ".rel on(x: int) .rel k(x: int, y: int) some(X) :- k(X, _).
        some(X) :- on(X), k(_, _). :- on(X), not some(X). k(2, 5). k(3, 5). on(1). ";
    let ok = [("delete k(3, _).", "full")];
    breaks(either, &ok, ("delete k(2, _).", "full"));
}

#[test]
fn a_null_under_not_is_a_value_like_any_other() {
    let setup = ".rel on(x: int) .rel k(x: int, y: int?) key x .rel j(y: int)
        has(X) :- k(X, _). none(X) :- k(X, null). known(X) :- k(X, Y), j(Y).
        :- on(X), not has(X). k(1, null). k(2, 5). j(5). on(1). on(2). ";
    breaks(
        setup,
        &[("update k(x: 1, y: 7).", "short")],
        ("delete k(1, _).", "short"),
    );
    let none = format!("{setup} delete on(2). :- on(X), not none(X).");
    let mut db = db();
    db.run(&none).unwrap();
    assert!(db.run("update k(x: 1, y: 7).").is_err());
    db.run("delete on(1). :- on(X), not known(X). delete :- on(X), not none(X). on(2).")
        .unwrap();
    assert!(db.run("update k(x: 2, y: 6).").is_err());
    assert!(db.run("delete j(5).").is_err());
    db.run("j(6). update k(x: 2, y: 6). delete j(5).").unwrap();
}

/// Do many small changes. Each has to be accepted if the full check has nothing against it,
/// and refused otherwise. Returns how many were accepted and refused.
fn compare(program: &str, tables: &[(&str, usize)], steps: usize) -> [usize; 2] {
    let mut db = db();
    db.set_twice(true);
    db.run(program).unwrap_or_else(|e| panic!("{program}: {e}"));
    let (mut seed, mut done) = (7u64, [0; 2]);
    let mut next = |n: usize| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as usize % n
    };
    let mut there = std::collections::BTreeSet::<String>::new();
    for step in 0..steps {
        // For a while mostly more rows, then mostly fewer.
        let deletes = [2, 7][step / 8 % 2];
        let (mut text, mut then) = (String::new(), there.clone());
        for _ in 0..1 + next(2) {
            if next(10) < deletes && !then.is_empty() {
                let row = then.iter().nth(next(then.len())).unwrap().clone();
                text += &format!("delete {row}. ");
                then.remove(&row);
            } else {
                let (name, width) = tables[next(tables.len())];
                let row: Vec<String> = (0..width).map(|_| (1 + next(3)).to_string()).collect();
                let row = format!("{name}({})", row.join(", "));
                text += &format!("{row}. ");
                then.insert(row);
            }
        }
        let mut tx = db.begin().unwrap();
        tx.run(&text).unwrap();
        let broken = states(tx.violations(1)).iter().any(|s| s != "holds");
        match tx.commit() {
            Ok(_) => assert!(!broken, "{program} {text} is accepted"),
            Err(e) => {
                assert!(
                    e.message.starts_with("constraint violated"),
                    "{program} {text} {e}"
                );
                assert!(broken, "{program} {text} is refused: {e}");
            }
        }
        if !broken {
            there = then;
        }
        done[usize::from(broken)] += 1;
    }
    done
}

#[test]
fn what_looks_like_a_path_is_checked_right() {
    let rules = [
        // These are all paths.
        "p(X, Y) :- e(X, Y). p(X, Z) :- p(X, Y), e(Y, Z).",
        "p(X, Y) :- e(X, Y). p(X, Z) :- e(X, Y), p(Y, Z).",
        "p(X, Y) :- e(X, Y). p(X, Z) :- p(X, Y), p(Y, Z).",
        "p(X, Y) :- e(X, Y). p(X, Z) :- p(Y, Z), p(X, Y).",
        "p(X, Y) :- e(X, Y). p(X, Z) :- p(X, Y), e(Y, Z). p(X, Z) :- e(X, Y), p(Y, Z).",
        "p(X, X) :- e(X, _). p(X, Z) :- p(X, Y), e(Y, Z).",
        "p(X, Y) :- e(X, Y). p(X, X) :- on(X). p(X, Z) :- p(X, Y), e(Y, Z).",
        // These aren't, or not of `e`.
        "p(X, Y) :- e(X, Y). p(X, Z) :- p(X, Y), f(Y, Z).",
        "p(X, Y) :- e(X, Y). p(X, Z) :- f(X, Y), p(Y, Z).",
        "p(X, Y) :- e(X, Y). p(X, Z) :- p(X, Y), e(Y, Z). p(X, Z) :- f(X, Y), p(Y, Z).",
        "p(X, Y) :- e(X, Y). p(X, Z) :- p(X, Y), e(Z, Y).",
        "p(X, Y) :- e(X, Y). p(X, Z) :- p(Y, X), e(Y, Z).",
        "p(X, Y) :- e(X, Y). p(X, Z) :- p(X, Y), p(Z, Y).",
        "p(X, Y) :- e(X, Y). p(X, Z) :- p(Y, X), p(Y, Z).",
        "p(X, Y) :- e(X, Y). p(X, Z) :- p(X, Y), p(Y, Z), on(Y).",
        "p(X, Y) :- e(X, Y). p(X, Z) :- p(X, Y), e(Y, Z), on(X).",
        "p(X, Y) :- e(X, Y). p(X, Z) :- p(X, Y), e(Y, Z), on(Z).",
        "p(X, Y) :- e(X, Y). p(X, Z) :- p(X, _), e(_, Z).",
        "p(X, Y) :- e(X, Y). p(X, Z) :- p(X, X), e(X, Z).",
        "p(X, Y) :- e(X, Y). p(X, X) :- p(X, Y), e(Y, X).",
        "p(X, Y) :- e(X, Y). p(X, X) :- p(X, Y), p(Y, X).",
        "p(X, Y) :- e(X, Y). p(Y, X) :- p(X, Y).",
        "p(X, X) :- on(X). p(X, Z) :- p(X, Y), e(Y, Z).",
        "p(X, X) :- e(X, _). p(X, Z) :- e(X, Y), p(Y, Z).",
        "p(X, X) :- e(X, _). p(X, Z) :- p(X, Y), p(Y, Z).",
        "p(X, X) :- e(_, X). p(X, Z) :- p(X, Y), e(Y, Z).",
        "p(X, X) :- e(X, _). p(X, Z) :- p(X, Y), f(Y, Z).",
        // The step reads `e` twice, once through a count.
        "deg(X, count(Y)) :- e(X, Y). p(X, Y) :- e(X, Y), deg(Y, 2). \
         p(X, Z) :- p(X, Y), e(Y, Z), deg(Z, 2).",
        // Only the smallest that it leads to.
        ".rel p(a: int, b: int) key a merge min(b) p(X, Y) :- e(X, Y). \
         p(X, Z) :- e(X, Y), p(Y, Z).",
        // Steps of several conditions.
        "p(X, Y) :- e(X, Z), f(Z, Y). p(X, Z) :- p(X, Y), e(Y, W), f(W, Z).",
        "p(X, Y) :- e(X, Y), not f(X, Y). p(X, Z) :- p(X, Y), e(Y, Z), not f(Y, Z).",
        "p(X, Y) :- e(X, Y), X < Y. p(X, Z) :- p(X, Y), e(Y, Z), Y < Z.",
    ];
    let bodies = [
        ":- p(X, X), on(X).",
        ":- p(1, 3).",
        ":- on(X), p(X, Y), f(Y, _).",
        ":- on(X), not p(X, 3).",
        ":- on(Y), not p(1, Y).",
        ":- on(X), f(X, Y), not p(X, Y).",
        ":- on(X), not p(X, _).",
        ":- p(X, Y), on(Y).",
    ];
    let tables = [("e", 2), ("e", 2), ("f", 2), ("on", 1)];
    let mut all = [0; 2];
    for (i, r) in rules.iter().enumerate() {
        // Some of them each, and all in the end.
        for b in [bodies[i % 8], bodies[(i + 3) % 8]] {
            let program =
                format!(".rel e(a: int, b: int) .rel f(a: int, b: int) .rel on(x: int) {r} {b}");
            let done = compare(&program, &tables, 20);
            all = [all[0] + done[0], all[1] + done[1]];
        }
    }
    assert!(all[0] > 500 && all[1] > 80, "{all:?}");
}

#[test]
fn every_way_to_derive_something_counts() {
    let decl = ".rel on(x: int) .rel k(x: int, y: int) .rel a(x: int) .rel b(x: int)";
    let rules = [
        // A row of `k` that goes says which `X` in one rule, and not in the other.
        "some(X) :- k(X, _). some(X) :- on(X), k(_, 3). :- on(X), not some(X).",
        "some(X) :- on(X), k(_, 3). some(X) :- k(X, _). :- on(X), not some(X).",
        // One with a sum, and one without.
        "num(X, count(Y)) :- k(X, Y). some(X) :- num(X, N), N > 1. some(X) :- k(_, X). \
         :- on(X), not some(X).",
        // Names that occur again and again, also with other meanings.
        "one(X) :- k(X, Y), a(Y). two(Y) :- k(Y, X), not one(X). \
         some(X) :- k(Y, X), not two(Y). :- on(Y), not some(Y), a(X).",
        "one(Y, X) :- k(X, Y), a(X). two(X, Y) :- one(X, Y), b(X). two(X, Y) :- one(Y, X). \
         :- on(X), not two(X, _), b(Y), not one(Y, X).",
        "one(X, X) :- a(X). one(X, 2) :- b(X). :- on(X), k(X, Y), not one(X, Y).",
        "one(X) :- k(X, X). one(3) :- a(_). :- on(X), not one(X).",
        "one(Y) :- a(X), Y = X + 1. :- on(X), not one(X), b(X).",
        // Twice the same relation, and rules under two `not`s.
        "bad(X) :- k(X, Y), b(Y). good(X) :- k(X, Y), not bad(Y). :- on(X), not good(X).",
        "bad(X) :- a(X), b(X). good(X) :- k(X, Y), not bad(Y). :- on(X), not good(X).",
        "far(X, Y) :- k(X, Y). far(X, Z) :- far(X, Y), k(Y, Z). bad(X) :- far(X, Y), a(Y). \
         good(X) :- b(X), not bad(X). :- on(X), not good(X).",
        "far(X, Y) :- k(X, Y). far(X, Z) :- far(X, Y), k(Y, Z). \
         good(X) :- far(X, Y), far(Y, Z), b(Z). :- on(X), a(Y), not good(X), not far(Y, X).",
        "far(X, Y) :- k(X, Y). far(X, Z) :- k(X, Y), far(Y, Z). \
         :- on(X), far(X, Y), not far(Y, X).",
    ];
    let tables = [("on", 1), ("on", 1), ("k", 2), ("k", 2), ("a", 1), ("b", 1)];
    let mut all = [0; 2];
    for r in rules {
        let done = compare(&format!("{decl} {r}"), &tables, 50);
        assert!(done[0] > 2 && done[1] > 0, "{r} {done:?}");
        all = [all[0] + done[0], all[1] + done[1]];
    }
    assert!(all[0] > 300 && all[1] > 50, "{all:?}");
}

#[test]
fn a_number_that_gets_too_large_under_not_is_noticed() {
    let mut db = db();
    db.run(
        ".rel on(x: int) .rel n(x: int) big(Y) :- n(X), Y = X * 5000000000000000000.
         :- on(X), not big(X). n(1). on(5000000000000000000).",
    )
    .unwrap();
    // It takes no match away, but nobody can say what `big` has.
    let e = db.run("n(2).").unwrap_err().message;
    assert!(e.contains("can't check") && e.contains("too large"), "{e}");
    // The same in a condition.
    db.run(
        "delete :- on(X), not big(X). large(X) :- n(X), X * 5000000000000000000 > 0.
         .rel other(x: int) other(1). :- other(X), not large(X).",
    )
    .unwrap();
    let e = db.run("n(2).").unwrap_err().message;
    assert!(e.contains("can't check") && e.contains("too large"), "{e}");
}

#[test]
fn constraints_differ_in_more_than_names() {
    let bodies = [
        "e(X, Y), e(Y, Z)",
        "e(X, Y), e(Z, Y)",
        "e(X, Y), e(X, Z)",
        "e(X, Y), e(Z, X)",
        "e(X, Y), e(Y, X)",
        "e(X, Y), e(X, Y)",
        "e(X, X), e(Y, Y)",
        "e(X, Y), e(Y, _)",
        "e(X, Y), e(Z, Y), X < Z",
        "e(X, Y), e(Z, Y), Z < X",
        "e(X, Y), e(Z, Y), X + Z < Y",
        "e(X, Y), e(Z, Y), X + Y < Z",
    ];
    let mut db = db();
    db.run(".rel e(a: int, b: int)").unwrap();
    for b in bodies {
        db.run(&format!(":- {b}.")).unwrap();
        let other = b.replace('X', "W1").replace('Y', "X").replace('Z', "Y");
        db.run(&format!(":- {other}.")).unwrap();
    }
    assert_eq!(db.violations(1).unwrap().len(), bodies.len());
    for (n, b) in bodies.iter().enumerate() {
        let other = b.replace('X', "B").replace('Y', "A").replace('Z', "X");
        db.run(&format!("delete :- {other}.")).unwrap();
        assert_eq!(db.violations(1).unwrap().len(), bodies.len() - n - 1, "{b}");
    }
}

#[test]
fn a_list_of_constraints_can_be_read() {
    let mut db = db();
    db.run(
        ".rel t(id: int, v: int) key id .rel doc(id: int, body: text) key id search body
         big(X) :- t(_, V), X = V * 9223372036854775807.
         :- t(_, V), V < 0. :- t(I, _), I > 90. :- big(X), X > 1.
         :- doc(id: I, body: B), I > 5, not match(B, \"fine\").",
    )
    .unwrap();
    let other = db.conn().reconnect().unwrap();
    let rows: String = (0..12).map(|i| format!("({i}, -7), ")).collect();
    other
        .execute_batch(&format!(
            "INSERT INTO t (id, v) VALUES {rows} (50, 9); INSERT INTO doc (id, body) VALUES (7, 'bad')"
        ))
        .unwrap();
    let all = db.violations(2).unwrap();
    let text: Vec<String> = all.iter().map(ToString::to_string).collect();
    assert!(
        text[0].starts_with("violated: :- t(_, V), V < 0. (V = -7)\n  t(id: ")
            && text[0].ends_with("\n  and more rows of `t`"),
        "{text:?}"
    );
    assert_eq!(text[1], "holds: :- t(I, _), I > 90.");
    assert!(
        text[2].starts_with("can't be checked: :- big(X), X > 1.\n  ")
            && text[2].contains("too large"),
        "{text:?}"
    );
    // A search has no rows of its own.
    assert_eq!(
        text[3],
        "violated: :- doc(id: I, body: B), I > 5, not match(B, \"fine\"). (I = 7, B = bad)\n  \
         doc(id: 7, body: \"bad\")"
    );
    let ConstraintState::Unknown(e) = &all[2].state else {
        panic!("{all:?}")
    };
    assert!(e.pos.is_none());
    // Just as many as asked for, so there are no more.
    let text = db.violations(12).unwrap()[0].to_string();
    assert!(!text.contains("more"), "{text}");
}

#[test]
fn a_path_with_only_one_end_that_matters() {
    let decl = ".rel e(a: int, b: int) .rel on(x: int) .rel key_of(x: int, y: int) ";
    let ends = format!("{decl} :- e+(X, Y), on(Y). e(1, 2). on(1). ");
    breaks(&ends, &[("e(2, 3).", "short")], ("e(3, 1).", "short"));
    breaks(&ends, &[("on(5).", "short")], ("on(2).", "short"));
    let starts = format!("{decl} :- e+(X, Y), on(X). e(1, 2). on(2). ");
    breaks(&starts, &[("e(3, 2).", "short")], ("e(2, 4).", "short"));
    let any = format!("{decl} :- e+(X, Y), on(9). on(1). ");
    breaks(&any, &[], ("e(1, 2). on(9).", "short"));

    // What looks like a path, but keeps only the smallest.
    let least = ".rel e(a: int, b: int) .rel p(a: int, b: int) key a merge min(b)
        p(X, Y) :- e(X, Y). p(X, Z) :- e(X, Y), p(Y, Z). :- p(1, 3). ";
    breaks(
        least,
        &[("e(1, 2). e(2, 3).", "full")],
        ("delete e(1, 2). e(1, 4). e(4, 3).", "full"),
    );
    // An edge that makes another one count.
    let counted = ".rel e(a: int, b: int) deg(X, count(Y)) :- e(X, Y).
        p(X, Y) :- e(X, Y), deg(Y, 2). p(X, Z) :- p(X, Y), e(Y, Z), deg(Z, 2). :- p(1, 2). ";
    breaks(
        counted,
        &[("e(1, 2). e(2, 5).", "full")],
        ("e(2, 6).", "full"),
    );
}
