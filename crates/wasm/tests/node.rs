//! The browser build, run in Node: `cargo test -p mentat_wasm --target wasm32-unknown-unknown`.
#![cfg(target_arch = "wasm32")]

use mentat_turso_conn::TursoConn;
use mentat_wasm::Datalog;
use serde_json::{json, Value as Json};
use wasm_bindgen_test::*;

#[path = "../../datalog/tests/it/page.rs"]
mod page;

const NOON: f64 = 1_766_664_000_000.0;

const PEOPLE: &str = "
    .rel person(id: text, born: int, mentor: person?) key id
      { born > 1900 }
    person(ada, 1961, null). person(ben, 1975, ada). person(cy, 1988, ben). person(dee, 1992, cy).";

fn run(db: &mut Datalog, src: &str) -> Json {
    serde_json::from_str(&db.run(src, "", NOON)).unwrap()
}

fn rows(db: &mut Datalog, src: &str) -> Json {
    let mut out = run(db, src);
    assert_eq!(out["error"], Json::Null, "{src}");
    out["answers"][0]["rows"].take()
}

fn people() -> Datalog {
    let mut db = Datalog::new().unwrap();
    assert_eq!(run(&mut db, PEOPLE)["changed"], 4);
    db
}

#[wasm_bindgen_test]
fn the_page_says_what_happens() {
    page::says_what_happens(|| TursoConn::open(":memory:").unwrap());
}

/// All that needs temporary tables.
#[wasm_bindgen_test]
fn paths_changes_and_the_past() {
    let mut db = people();
    let line = "?- person+(id: dee, mentor: P) order by P.";
    assert_eq!(rows(&mut db, line), json!([["ada"], ["ben"], ["cy"]]));
    let all = run(
        &mut db,
        "P.born := P.born + 1 :- P: person, not (P.mentor is null).",
    );
    assert_eq!((&all["changed"], &all["tx"]), (&json!(3), &json!(2)));
    let born = "?- person(id: P, born: B), B > 1980 order by P";
    let (now, then) = (
        json!([["cy", 1989], ["dee", 1993]]),
        json!([["cy", 1988], ["dee", 1992]]),
    );
    assert_eq!(rows(&mut db, &format!("{born}.")), now);
    assert_eq!(rows(&mut db, &format!("{born} as of 1.")), then);
    run(&mut db, "-person[dee].");
    assert_eq!(rows(&mut db, line), json!([]));
    assert_eq!(rows(&mut db, &format!("{born} as of 2.")), now);
    let most = "?- M: person, N = count(P | person(id: P, mentor: M)) top 1 by N.";
    assert_eq!(rows(&mut db, most), json!([["ada", 1], ["ben", 1]]));
}

#[wasm_bindgen_test]
fn searches() {
    let mut db = Datalog::new().unwrap();
    run(
        &mut db,
        r#".rel move(name: text) key name search name
           move("Thunder Punch"). move("Thunderbolt"). move("Ice Punch")."#,
    );
    let ask = r#"?- move(N), match(N, "thundr~1 punch")."#;
    assert_eq!(rows(&mut db, ask), json!([["Thunder Punch"]]));
}

#[wasm_bindgen_test]
fn a_program_that_breaks_a_constraint_does_nothing() {
    let mut db = people();
    let before = db.source().unwrap();
    let out = run(
        &mut db,
        "person(eli, 1980, ada).\nperson[ada].mentor := dee. :- person+(id: P, mentor: P).",
    );
    let violated = &out["error"]["violated"];
    assert_eq!(violated["constraint"], ":- person+(id: P, mentor: P).");
    assert!(!violated["found"].as_array().unwrap().is_empty());
    assert_eq!(
        rows(&mut db, "?- person(id: P, mentor: ada)."),
        json!([["ben"]])
    );
    assert_eq!(db.source().unwrap(), before);
    let out = run(&mut db, "\n  ?- nobody(X).");
    assert_eq!(
        (&out["error"]["line"], &out["error"]["column"]),
        (&json!(2), &json!(6))
    );
}

/// A page keeps the programs, and runs them again with the times they had.
#[wasm_bindgen_test]
fn what_is_kept_comes_back() {
    let programs = [
        PEOPLE,
        "?- person(P, _, _).",
        "person[ada].born := 1962.",
        ".change person(id: text, born: int, teacher was mentor: person?) key id",
        ":- person(id: P, teacher: P).",
        "older(A, B) :- person+(id: B, teacher: A).",
    ];
    let ask = [
        r#"?- person(id: P) as of "2025-12-25 12:00:01"."#,
        "?- older(ada, P) order by P.",
    ];
    let mut first = Datalog::new().unwrap();
    let mut kept = Vec::new();
    for (i, src) in programs.iter().enumerate() {
        let at = NOON + 1000.0 * i as f64;
        let out: Json = serde_json::from_str(&first.run(src, "", at)).unwrap();
        assert_eq!(out["error"], Json::Null, "{src}");
        if out["keep"] == true {
            kept.push((src, at));
        }
    }
    assert_eq!(kept.len(), programs.len() - 1);
    let mut second = Datalog::new().unwrap();
    for (src, at) in kept {
        second.run(src, "", at);
    }
    assert_eq!(first.source().unwrap(), second.source().unwrap());
    for ask in ask {
        assert_eq!(run(&mut first, ask), run(&mut second, ask));
    }
}

#[wasm_bindgen_test]
fn values_in_and_out() {
    let mut db = Datalog::new().unwrap();
    let all = r#".rel v(a: int, b: real?, c: bool, d: date, e: text) key a
        v($n, $r, $b, "2026-02-03", $t). ?- v(A, B, C, D, E)."#;
    let given = r#"{"n": 9007199254740993, "r": 5.0, "b": true, "t": "x"}"#;
    let out: Json = serde_json::from_str(&db.run(all, given, NOON)).unwrap();
    let answer = &out["answers"][0];
    let row = json!(["9007199254740993", 5.0, true, "2026-02-03", "x"]);
    assert_eq!(answer["rows"][0], row, "{out}");
    assert_eq!(
        answer["types"],
        json!(["int", "real", "bool", "date", "text"])
    );
    let out: Json = serde_json::from_str(&db.run("?- v(A, _, _, _, _).", "[1]", NOON)).unwrap();
    assert!(
        out["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("the values"),
        "{out}"
    );
}

/// The stack is smaller here than elsewhere.
#[wasm_bindgen_test]
fn the_deepest_programs() {
    let mut db = people();
    for n in [90, 5000] {
        let sum = format!(
            "?- person(id: P, born: B), B > {}1{}.",
            "(".repeat(n),
            ")".repeat(n)
        );
        let not = format!(
            "?- P: person, {}person(id: P){}.",
            "not (".repeat(n),
            ")".repeat(n)
        );
        let long = format!("?- person(id: P, born: B), B > 1{}.", " + 1".repeat(n));
        let or = format!("?- P: person, (P = ada{}).", " or P = ben".repeat(n));
        for src in [sum, not, long, or] {
            let out = run(&mut db, &src);
            assert!(!out["error"].is_null() || out["answers"].is_array());
        }
    }
    assert_eq!(
        rows(&mut db, "?- person(id: P, mentor: null)."),
        json!([["ada"]])
    );
}
