//! Check the example's single-edit contract on Turso.
#![allow(clippy::unwrap_used)]

#[path = "../examples/contact_book/mod.rs"]
mod contact_book;

use mentat_datalog::{ConstraintState, Db, Value};
use mentat_turso_conn::TursoConn;

const ADA: &str = "ada@example.org";
const JO: &str = "jo@example.org";

fn book() -> Db<TursoConn> {
    contact_book::empty().unwrap()
}

#[test]
fn restored_history_shows_indirect_lookup_changes() {
    let mut db = contact_book::open().unwrap();
    assert_eq!(rows(&mut db, "?- target(I,K) as of 1.").len(), 5);
    assert_eq!(rows(&mut db, "?- link(N,T) as of 2."), [["team", ADA]]);
    assert_eq!(rows(&mut db, "?- lookup(desk,A) as of 3."), [[ADA]]);
    assert_eq!(rows(&mut db, "?- lookup(desk,A) as of 4."), [[ADA], [JO]]);
}

#[test]
fn address_book_cannot_bypass_constraints_by_writing_directly() {
    let mut db = book();
    db.run("link(team, \"ada@example.org\"). link(desk, team).")
        .unwrap();
    assert!(db.run("link(team, desk).").is_err());
    assert!(db.run("-link(team, _).").is_err());
    assert!(db.run("link(desk, \"jo@example.org\").").is_err());
    assert!(db
        .run("link(\"ada@example.org\", \"jo@example.org\").")
        .is_err());
    assert_eq!(db.run("?- lookup(desk,A).").unwrap()[0].rows.len(), 1);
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
        Delete => ("?- can_delete($n, $t).", "-link($n, $t)."),
    };
    let mut tx = db.begin().unwrap();
    if tx.run_with(guard, &params).unwrap()[0].rows.is_empty() {
        tx.rollback();
        return false;
    }
    tx.run_with(write, &params).unwrap();
    let checks = tx.violations(1).unwrap();
    // Its own five, and one for each end of a link.
    assert_eq!(checks.len(), 7);
    assert!(checks
        .iter()
        .all(|c| matches!(c.state, ConstraintState::Holds)));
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
    let err = db.run("-link(desk, _).").unwrap_err();
    assert!(err.violated.is_some(), "{err}");
    assert_eq!(rows(&mut db, "?- lookup(team,A)."), [[ADA], [JO]]);

    // A transaction can repair that same intermediate state before commit.
    let mut tx = db.begin().unwrap();
    tx.run("-link(desk, _).").unwrap();
    tx.run("link(desk, \"ada@example.org\").").unwrap();
    tx.commit().unwrap();
    assert_eq!(rows(&mut db, "?- lookup(team,A)."), [[ADA]]);
}
