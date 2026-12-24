//! Check the example's single-edit contract on Turso.
#![allow(clippy::unwrap_used)]

use mentat_datalog::{Db, Value};
use mentat_turso::TursoConn;

const ADA: &str = "ada@example.org";
const JO: &str = "jo@example.org";

fn book() -> Db<TursoConn> {
    let mut db = Db::open(TursoConn::open(":memory:").unwrap()).unwrap();
    db.run(include_str!("../examples/address_book.dl")).unwrap();
    db
}

enum Edit {
    Add,
    Delete,
}

use Edit::{Add, Delete};

// Evaluate the precondition and apply one change in the same transaction.
fn edit(db: &mut Db<TursoConn>, op: Edit, name: &str, target: &str) -> bool {
    let params = [
        ("n", Value::Text(name.into())),
        ("t", Value::Text(target.into())),
    ];
    let (guard, write) = match op {
        Add => ("?- can_add($n, $t).", "link($n, $t)."),
        Delete => ("?- can_delete($n, $t).", "delete link($n, $t)."),
    };
    let mut tx = db.begin().unwrap();
    if tx.run_with(guard, &params).unwrap()[0].rows.is_empty() {
        tx.rollback();
        return false;
    }
    tx.run_with(write, &params).unwrap();
    let checks = tx
        .run("?- cycle(N). ?- split_alias(N). ?- invalid_source(N). ?- unresolved(N).")
        .unwrap();
    assert!(checks.iter().all(|a| a.rows.is_empty()));
    tx.commit().unwrap();
    true
}

fn rows(db: &mut Db<TursoConn>, q: &str) -> Vec<Vec<String>> {
    let mut rows: Vec<_> = db.run(q).unwrap()[0]
        .rows
        .iter()
        .map(|r| r.iter().map(Value::to_string).collect::<Vec<_>>())
        .collect();
    rows.sort();
    rows
}

#[test]
fn four_books_disprove_unconditional_locality() {
    let mut db = book();
    assert!(edit(&mut db, Add, "team", ADA));
    assert!(edit(&mut db, Add, "desk", "team"));
    assert_eq!(rows(&mut db, "?- lookup(desk,A)."), [[ADA]]);
    assert!(!edit(&mut db, Delete, "team", ADA));
    assert!(edit(&mut db, Add, "team", JO));
    assert_eq!(rows(&mut db, "?- lookup(desk,A)."), [[ADA], [JO]]);
    assert!(edit(&mut db, Delete, "team", ADA));
    assert_eq!(rows(&mut db, "?- lookup(desk,A)."), [[JO]]);
}

#[test]
fn add_is_idempotent_and_deleting_a_fresh_binding_undoes_it() {
    let mut db = book();
    assert!(edit(&mut db, Add, "spare", JO));
    let before = rows(&mut db, "?- link(N,T).");
    assert!(edit(&mut db, Add, "team", ADA));
    let once = rows(&mut db, "?- link(N,T).");
    assert!(edit(&mut db, Add, "team", ADA));
    assert_eq!(rows(&mut db, "?- link(N,T)."), once);
    assert_eq!(rows(&mut db, "?- lookup(spare,A)."), [[JO]]);
    assert!(edit(&mut db, Delete, "team", ADA));
    assert_eq!(rows(&mut db, "?- link(N,T)."), before);
}

#[test]
fn reject_cycles_unbound_targets_and_alias_fanout() {
    let mut db = book();
    assert!(!edit(&mut db, Add, "desk", "team"));
    assert!(!edit(&mut db, Add, ADA, JO));
    assert!(edit(&mut db, Add, "team", ADA));
    assert!(edit(&mut db, Add, "desk", "team"));
    assert!(!edit(&mut db, Add, "desk", JO));
    assert!(!edit(&mut db, Add, "team", "desk"));
    assert!(!edit(&mut db, Add, "team", "team"));
    assert_eq!(
        rows(&mut db, "?- link(N,T)."),
        [["desk", "team"], ["team", ADA]]
    );
}

#[test]
fn direct_edits_cannot_leave_a_dangling_group_member() {
    let mut db = book();
    assert!(edit(&mut db, Add, "team", ADA));
    // A lookup of team still succeeds through Ada in both invalid states.
    assert!(!edit(&mut db, Add, "team", "desk"));
    let err = db.run("link(team,desk).").unwrap_err();
    assert!(err.violated.is_some(), "{err}");
    assert_eq!(rows(&mut db, "?- link(N,T)."), [["team", ADA]]);

    assert!(edit(&mut db, Add, "desk", JO));
    assert!(edit(&mut db, Add, "team", "desk"));
    assert!(!edit(&mut db, Delete, "desk", JO));
    let err = db.run("delete link(desk, _).").unwrap_err();
    assert!(err.violated.is_some(), "{err}");
    assert_eq!(rows(&mut db, "?- lookup(team,A)."), [[ADA], [JO]]);

    // A transaction can repair that same intermediate state before commit.
    let mut tx = db.begin().unwrap();
    tx.run("delete link(desk, _).").unwrap();
    tx.run("link(desk, \"ada@example.org\").").unwrap();
    tx.commit().unwrap();
    assert_eq!(rows(&mut db, "?- lookup(team,A)."), [[ADA]]);
}
