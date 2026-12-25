// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! `match`: words, prefixes, phrases, typing mistakes and scores.

use mentat_datalog::{find_words, Db, Value};
use mentat_turso::TursoConn;
use sql_traits::conn::SqlConn;

use crate::{db, show};

const NOTES: &str = r#"
.rel note(id: int, title: text, body: text?) key id search body
note(1, a, "It spits purple fire at volcanoes. FIRE!").
note(2, b, "A volcano sleeps; the fire is purple").
note(3, c, "Fires, volcanos and x-rays").
note(4, d, null).
note(5, e, "Nothing here").
"#;

fn notes() -> Db<TursoConn> {
    let mut db = db();
    db.run(NOTES).unwrap();
    db
}

fn ids(db: &mut Db<TursoConn>, words: &str) -> Vec<String> {
    let q = "?- note(id: I, body: _b), match(_b, $q).";
    show(&db.run_with(q, &[("q", words.into())]).unwrap()[0].rows)
}

/// The ids, best first.
fn ranked(db: &mut Db<TursoConn>, words: &str) -> Vec<i64> {
    let q = "?- note(id: I, body: _b), match(_b, $q, S).";
    let mut rows = db.run_with(q, &[("q", words.into())]).unwrap()[0]
        .rows
        .clone();
    let score = |r: &Vec<Value>| match r[1] {
        Value::Real(s) => s,
        _ => panic!("{r:?}"),
    };
    rows.sort_by(|a, b| score(b).total_cmp(&score(a)));
    let id = |r: &Vec<Value>| match r[0] {
        Value::Int(i) => i,
        _ => panic!("{r:?}"),
    };
    rows.iter().map(id).collect()
}

fn count(db: &Db<TursoConn>, sql: &str) -> i64 {
    let mut n = 0;
    db.conn()
        .query(sql, &[], &mut |r| {
            n = r.get_i64(0)?;
            Ok(())
        })
        .unwrap();
    n
}

#[test]
fn words_prefixes_phrases_and_mistakes() {
    let mut db = notes();
    for (words, want) in [
        ("fire", &["1", "2"][..]),
        ("FIRE Purple", &["1", "2"]),
        ("fire nothing", &[]),
        ("fir*", &["1", "2", "3"]),
        ("volcano*", &["1", "2", "3"]),
        ("volcano", &["2"]),
        ("volcano~1", &["2", "3"]),
        ("volcano~2", &["1", "2", "3"]),
        ("volcaon~1", &["2"]),
        ("\"purple fire\"", &["1"]),
        ("\"fire purple\"", &[]),
        ("\"fire is purple\" sleeps", &["2"]),
        ("\"purple fir*\"", &["1"]),
        ("\"purpel~1 fire\" volcanoe~1", &["1"]),
        ("x-rays", &["3"]),
        ("rays-x", &[]),
        ("", &[]),
        ("- ?", &[]),
        ("fire -", &["1", "2"]),
        ("%", &[]),
    ] {
        assert_eq!(ids(&mut db, words), want, "{words}");
    }
}

#[test]
fn scores() {
    let mut db = notes();
    // Twice in a text of about the same length.
    assert_eq!(ranked(&mut db, "fire"), [1, 2]);
    // As typed, then one mistake, then two.
    assert_eq!(ranked(&mut db, "volcano~2"), [2, 3, 1]);
    // The formula, for a word that is twice among 7 in 2 of 4 texts.
    let rows = db
        .run("?- note(id: 1, body: _b), match(_b, fire, S).")
        .unwrap();
    let Value::Real(s) = rows[0].rows[0][0] else {
        panic!()
    };
    let average = (7.0 + 7.0 + 5.0 + 2.0) / 4.0;
    let want = 2f64.ln() * 2.0 * 2.2 / (2.0 + 1.2 * (0.25 + 0.75 * 7.0 / average));
    assert!((s - want).abs() < 1e-12, "{s} {want}");
    // An exact match has a score above 0, whatever else has one.
    let q = "?- note(id: I, body: _b), match(_b, \"volcano~2\", _s), _s > 0.";
    assert_eq!(show(&db.run(q).unwrap()[0].rows), ["2"]);
}

#[test]
fn in_programs() {
    let mut db = notes();
    let mut ask = |q: &str| show(&db.run(q).unwrap().last().unwrap().rows);
    assert_eq!(
        ask("?- note(id: I, body: _b), not match(_b, fire)."),
        ["3", "5"]
    );
    assert_eq!(
        ask("?- note(id: I, body: _b), match(_b, fire), not match(_b, sleeps)."),
        ["1"]
    );
    assert_eq!(
        ask("?- note(id: I, body: _b), match(_b, purple), match(_b, spits)."),
        ["1"]
    );
    assert_eq!(ask("?- note(id: 2, body: _b), match(_b, fire)."), [""]);
    assert_eq!(
        ask("?- note(id: 3, body: _b), match(_b, fire)."),
        Vec::<String>::new()
    );
    assert_eq!(
        ask("?- note(id: I, body: _b), _x = _b, _q = fire, match(_x, _q)."),
        ["1", "2"]
    );
    // Two texts, each with its own words.
    assert_eq!(
        ask(
            "?- note(id: I, body: _a), note(id: J, body: _b), match(_a, spits), match(_b, sleeps)."
        ),
        ["1|2"]
    );
    // In rules, with sums, and in recursion.
    let rules = "hot(I, S) :- note(id: I, body: B), match(B, fire, S).
        many(count()) :- note(body: B), match(B, \"fir*\").
        .rel next(a: note, b: note)
        next(1, 2). next(2, 3). next(3, 1). next(5, 1).
        go(X) :- X = 1. go(B) :- go(A), next(A, B), note(id: B, body: T), match(T, fire).
        ?- hot(I, _).";
    assert_eq!(ask(rules), ["1", "2"]);
    assert_eq!(ask("?- many(N)."), ["3"]);
    assert_eq!(ask("?- go(X)."), ["1", "2"]);
    assert_eq!(ask("?- hot(2, _), next(A, 2)."), ["1"]);
    assert_eq!(
        ask(
            "delete note(id: I) :- note(id: I, body: B), match(B, sleeps), not next(a: I).
             update note(id: I, title: hot) :- note(id: I, body: B), match(B, \"purple fire\").
             update note(id: 1, body: B) :- note(id: 5, body: B), match(B, nothing).
             ?- note(id: I, title: T, body: _b), match(_b, nothing)."
        ),
        ["1|hot", "5|e"]
    );
    let plan = db
        .explain("?- note(id: I, body: B), match(B, fire).")
        .unwrap();
    assert!(
        plan.contains("Search `note.body` for \"fire\"")
            || plan.contains("Search `note.body` for fire"),
        "{plan}"
    );
    assert!(
        plan.contains("SEARCH t1 USING INTEGER PRIMARY KEY"),
        "{plan}"
    );
}

#[test]
fn it_follows_every_change() {
    let mut db = notes();
    assert_eq!(ids(&mut db, "fire"), ["1", "2"]);
    db.run("note(6, f, \"new fire\"). delete note(id: 1).")
        .unwrap();
    assert_eq!(ids(&mut db, "fire"), ["2", "6"]);
    db.run("update note(id: 2, body: \"cold\"). update note(id: 6, title: x).")
        .unwrap();
    assert_eq!(ids(&mut db, "fire"), ["6"]);
    assert_eq!(ids(&mut db, "cold"), ["2"]);
    // Many rows at once.
    db.run("update note(id: I, body: \"all fire\") :- note(id: I), I > 1.")
        .unwrap();
    assert_eq!(ids(&mut db, "all"), ["2", "3", "4", "5", "6"]);
    db.run("update note(id: 2, body: null).").unwrap();
    assert_eq!(ids(&mut db, "all"), ["3", "4", "5", "6"]);
    // The index is as if it were new, but for words that are gone.
    let score = |db: &mut Db<TursoConn>| {
        let q = "?- note(id: 3, body: _b), match(_b, fire, S).";
        show(&db.run(q).unwrap()[0].rows)
    };
    let old = score(&mut db);
    db.conn()
        .execute_batch("UPDATE _dl_search SET version = 0")
        .unwrap();
    let mut db = Db::open(db.conn().reconnect().unwrap()).unwrap();
    assert_eq!(score(&mut db), old);
    assert_eq!(count(&db, "SELECT version > 0 FROM _dl_search"), 1);
    // What is undone, is undone here too.
    db.what_if(|tx| {
        tx.run("note(7, g, \"brief fire\"). delete note(id: 3).")?;
        assert_eq!(
            tx.run("?- note(id: I, body: _b), match(_b, brief).")?[0]
                .rows
                .len(),
            1
        );
        Ok(())
    })
    .unwrap();
    assert_eq!(ids(&mut db, "brief"), Vec::<String>::new());
    assert_eq!(ids(&mut db, "fire"), ["3", "4", "5", "6"]);
    assert_eq!(score(&mut db), old);
}

/// An index that is made inside a transaction goes with it.
#[test]
fn made_and_undone() {
    let mut db = notes();
    db.what_if(|tx| tx.run("?- note(id: I, body: _b), match(_b, fire)."))
        .unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM _dl_search"), 0);
    db.run("note(6, f, \"late fire\").").unwrap();
    assert_eq!(ids(&mut db, "fire"), ["1", "2", "6"]);
    // It may also be the change itself that needs it first.
    let mut db = notes();
    db.run("delete note(id: I) :- note(id: I, body: B), match(B, spits).")
        .unwrap();
    db.run("note(1, a, \"back again\").").unwrap();
    assert_eq!(ids(&mut db, "spits"), Vec::<String>::new());
    assert_eq!(ids(&mut db, "again"), ["1"]);
}

#[test]
fn looking_back() {
    let mut db = notes();
    db.run("delete note(id: 1).").unwrap();
    db.run("update note(id: 5, body: \"fire at last\").")
        .unwrap();
    let mut at = |t: i64| {
        let q = "?- note(id: I, body: _b), match(_b, fire, _), as of $t.";
        let q = q.replace(", as of", " as of");
        show(&db.run_with(&q, &[("t", t.into())]).unwrap()[0].rows)
    };
    assert_eq!(at(1), ["1", "2"]);
    assert_eq!(at(3), ["2", "5"]);
    assert_eq!(at(2), ["2"]);
    assert_eq!(ids(&mut db, "fire"), ["2", "5"]);
}

#[test]
fn declaring_it_later() {
    let mut db = db();
    let plain = NOTES.replace(" search body", "");
    db.run(&plain).unwrap();
    let decl = |s: &str| format!(".rel note(id: int, title: text, body: text?) key id {s}");
    let e = db.run("?- note(body: B), match(B, fire).").unwrap_err();
    assert!(e.to_string().contains("add `search body`"), "{e}");
    db.run(&decl("search body, title")).unwrap();
    assert_eq!(ids(&mut db, "fire"), ["1", "2"]);
    let title = "?- note(id: I, title: _t), match(_t, c).";
    assert_eq!(show(&db.run(title).unwrap()[0].rows), ["3"]);
    let tables = "SELECT count(*) FROM sqlite_schema WHERE type = 'table' AND name LIKE '%note.%'";
    assert_eq!(count(&db, tables), 8);
    db.run(&decl("search title")).unwrap();
    assert_eq!(count(&db, tables), 4);
    assert_eq!(show(&db.run(title).unwrap()[0].rows), ["3"]);
    let mut db = Db::open(db.conn().reconnect().unwrap()).unwrap();
    assert_eq!(show(&db.run(title).unwrap()[0].rows), ["3"]);
}

#[test]
fn existing_tables_and_stored_results() {
    let conn = TursoConn::open(":memory:").unwrap();
    conn.execute_batch(
        "CREATE TABLE Prose (lang TEXT, words TEXT COLLATE NOCASE);
         INSERT INTO Prose VALUES ('en', 'purple fire'), ('en', 'purple fire'), ('de', 'Feuer'),
             ('en', NULL), ('en', 'cold fire');",
    )
    .unwrap();
    let mut db = Db::open(conn).unwrap();
    let decl = ".rel prose(lang: text, body \"words\": text?) table \"Prose\" search body";
    let e = db.run(decl).unwrap_err().to_string();
    assert!(e.contains("`search` needs `frozen`"), "{e}");
    db.run(&format!("{decl} frozen")).unwrap();
    let mut ask = |q: &str| show(&db.run(q).unwrap().last().unwrap().rows);
    let q = "?- prose(lang: L, body: B), match(B, fire).";
    assert_eq!(ask(q), ["en|cold fire", "en|purple fire"]);
    // The same row twice is one fact.
    let sum = "n(L, count()) :- prose(L, B), match(B, fire). ?- n(L, N).";
    assert_eq!(ask(sum), ["en|2"]);
    let stored = "hot(B) :- prose(_, B), match(B, purple). .store hot ?- hot(B).";
    assert_eq!(ask(stored), ["purple fire"]);
    // Another program writes to it, and then compacts the file.
    let other = db.conn().reconnect().unwrap();
    drop(db);
    other
        .execute_batch("UPDATE Prose SET words = 'warm fire' WHERE lang = 'de'")
        .unwrap();
    let mut db = Db::open(other.reconnect().unwrap()).unwrap();
    let mut ask = |q: &str| show(&db.run(q).unwrap().last().unwrap().rows);
    assert_eq!(ask(q), ["de|warm fire", "en|cold fire", "en|purple fire"]);
    assert_eq!(ask("?- hot(B)."), ["purple fire"]);
}

/// Without an int as its key, a relation's rows may get other rowids.
#[test]
fn rows_that_move() {
    let mut db = db();
    db.run(".rel t(body: text) search body  t(one). t(two). t(three).")
        .unwrap();
    let ask = |db: &mut Db<TursoConn>, w: &str| {
        let q = "?- t(B), match(B, $w).";
        show(&db.run_with(q, &[("w", w.into())]).unwrap()[0].rows)
    };
    assert_eq!(ask(&mut db, "three"), ["three"]);
    db.run("delete t(one).").unwrap();
    // As `VACUUM` would do.
    let sql = "UPDATE t SET rowid = rowid - 1";
    db.conn().execute_batch(sql).unwrap();
    assert_eq!(ask(&mut db, "three"), ["three"]);
    assert_eq!(ask(&mut db, "two"), ["two"]);
    assert_eq!(ask(&mut db, "one"), Vec::<String>::new());
}

#[test]
fn errors() {
    let mut db = notes();
    db.run(".rel plain(t: text)  d(B) :- note(body: B).")
        .unwrap();
    for (program, want) in [
        (
            "?- match(B, fire).",
            "needs a text that comes straight from a relation",
        ),
        (
            "?- d(B), match(B, fire).",
            "needs a text that comes straight from a relation",
        ),
        (
            "?- plain(B), match(B, fire).",
            "add `search t` to the declaration of `plain`",
        ),
        (
            "?- note(body: B, title: T), match(B, T).",
            "needs to know the words before",
        ),
        (
            "?- note(body: B), match(B, Q).",
            "needs to know the words before",
        ),
        (
            "?- note(body: B), match(B, 5).",
            "words to look for as text",
        ),
        ("?- note(body: B), match(B, \"a~3\").", "takes 1 or 2"),
        ("?- note(body: B), match(B).", "write `match(Text"),
        ("?- note(body: B), match(B, _).", "not `_`"),
        ("?- note(body: B), match(B, a, null).", "never null"),
        ("?- note(body: B), match(B, a, S), S = b.", "real"),
        (
            "?- note(body: B), not match(B, a, S).",
            "`S` appears only under `not`",
        ),
        (".rel x(a: int) search a", "name text columns"),
        (".rel x(a: text) search b", "no such column"),
        (
            ".rel x(a: text, b: text) key a merge min(b) search a",
            "can't have `search`",
        ),
        (
            "r(B) :- note(body: B), match(B, $q).",
            "can't use a parameter",
        ),
    ] {
        let e = db.run(program).unwrap_err().to_string();
        assert!(e.contains(want), "{program}: {e}");
    }
    let q = "?- note(body: B), match(B, $q).";
    let e = db.run_with(q, &[("q", 5.into())]).unwrap_err().to_string();
    assert!(e.contains("must be text"), "{e}");
    let e = db
        .run_with(q, &[("q", "a~7".into())])
        .unwrap_err()
        .to_string();
    assert!(e.contains("takes 1 or 2"), "{e}");
}

/// The same rows, but each under another's rowid.
#[test]
fn others_write_the_rows_again() {
    let conn = TursoConn::open(":memory:").unwrap();
    conn.execute_batch("CREATE TABLE T (a TEXT); INSERT INTO T VALUES ('hot'), ('cold')")
        .unwrap();
    let q = "?- t(A), match(A, hot).";
    let mut db = Db::open(conn).unwrap();
    db.run(".rel t(a: text) table \"T\" frozen search a")
        .unwrap();
    assert_eq!(show(&db.run(q).unwrap()[0].rows), ["hot"]);
    let other = db.conn().reconnect().unwrap();
    drop(db);
    other
        .execute_batch("DELETE FROM T; INSERT INTO T VALUES ('cold'), ('hot')")
        .unwrap();
    let mut db = Db::open(other).unwrap();
    assert_eq!(show(&db.run(q).unwrap()[0].rows), ["hot"]);
}

/// The best texts are looked at first, but conditions may leave too few of them.
#[test]
fn best_texts() {
    let mut db = db();
    db.run(".rel note(id: int, body: text, kind: text?) key id search body")
        .unwrap();
    // Many as good as each other, around where the first ones end.
    let text = |i: i64| match i % 50 {
        0 => "fire fire",
        _ => "fire water",
    };
    let kind = |i: i64| if i % 7 == 3 { "x".into() } else { Value::Null };
    db.insert(
        "note",
        (0..1000).map(|i| vec![Value::Int(i), text(i).into(), kind(i)]),
    )
    .unwrap();
    for body in [
        "note(id: I, body: _b), match(_b, fire, S)",
        "note(id: I, body: _b, kind: x), match(_b, fire, S)",
        "note(id: I, body: _b, kind: null), match(_b, \"fire\", S), I > 900",
        "note(id: I, body: _b), match(_b, fire, S), not match(_b, water)",
        "note(id: I, body: _b), match(_b, fire, S), match(_b, water, T)",
        // One row for many texts.
        "note(body: B), match(B, fire, S)",
    ] {
        let all = db.run(&format!("?- {body} order by S desc.")).unwrap();
        for n in [0, 1, 3, 19, 20, 21, 90, 200, 2000] {
            let q = format!("?- {body} order by S desc limit {n}.");
            let some = db.run(&q).unwrap();
            let want = &all[0].rows[..all[0].rows.len().min(n)];
            assert_eq!(some[0].rows, want, "{q}");
            for skip in [1, 19, 200, 900] {
                let q = format!("?- {body} order by S desc limit {n} offset {skip}.");
                let some = db.run(&q).unwrap();
                let rest = all[0].rows.iter().skip(skip);
                let want: Vec<_> = rest.take(n).cloned().collect();
                assert_eq!(some[0].rows, want, "{q}");
            }
        }
    }
}

#[test]
fn words_in_a_text() {
    let mark = |text: &str, words: &str| {
        let (mut out, mut last) = (String::new(), 0);
        for at in find_words(text, words).unwrap() {
            out += &format!("{}[{}]", &text[last..at.start], &text[at.clone()]);
            last = at.end;
        }
        out + &text[last..]
    };
    let text = "It spits purple fire at Volcanoes. FIRE!";
    assert_eq!(
        mark(text, "fire vol*"),
        "It spits purple [fire] at [Volcanoes]. [FIRE]!"
    );
    assert_eq!(
        mark(text, "\"purple  fire\" spits"),
        "It [spits] [purple fire] at Volcanoes. FIRE!"
    );
    assert_eq!(mark(text, "\"fire purple\" water"), text);
    assert_eq!(
        mark(text, "\"purple fire\" \"fire at\" volcano~2"),
        "It spits [purple fire at] [Volcanoes]. FIRE!"
    );
    // Other lengths in lower case, a hidden hyphen, and an accent on its own.
    assert_eq!(
        mark("İİ x\u{ad}-ray, É!", "x-ray é"),
        "İİ [x\u{ad}-ray], [É]!"
    );
    assert_eq!(
        mark("ca\u{ad}fe cafe\u{301}", "cafe"),
        "[ca\u{ad}fe] cafe\u{301}"
    );
    assert_eq!(mark("", "a"), "");
    assert_eq!(mark("a b", ""), "a b");
    assert!(find_words("a", "a~3").is_err());
}

/// A `match` that finds much reads the whole relation. The answers are the same.
#[test]
fn broad_searches() {
    let mut db = db();
    db.run(
        ".rel hidden(id: int) .rel note(id: int, kind: int, body: text?) key id search body
         .rel plain(a: int, body: text) search body .rel by(id: int, who: text)
         hidden(3). hidden(8). by(1, ann). by(5, bob).",
    )
    .unwrap();
    for i in 0..40i64 {
        let body = match i % 5 {
            0 => Value::Null,
            1 => "red green".into(),
            2 => "red red blue".into(),
            3 => "green".into(),
            _ => "red".into(),
        };
        // Not in the order of the keys.
        db.insert(
            "note",
            [vec![
                Value::Int((i * 7) % 40),
                Value::Int(i % 3),
                body.clone(),
            ]],
        )
        .unwrap();
        if body != Value::Null {
            db.insert("plain", [vec![Value::Int(i % 4), body]]).unwrap();
        }
    }
    for q in [
        "note(id: I, body: B), match(B, \"red\", S)",
        "note(id: I, body: B), match(B, \"red\")",
        "note(I, K, B), match(B, \"red green\", S), K > 0, I != 7",
        "note(id: I, body: B), match(B, \"red\", S), not hidden(I)",
        "note(id: 7, body: B), match(B, $q, S)",
        // These can't.
        "note(kind: K, body: B), match(B, \"red\")",
        "note(id: I, body: B), match(B, \"red\", S), S > 0.5",
        "note(id: I, body: B), match(B, \"red\", S), by(I, W)",
        "note(id: I, body: B), match(B, \"red\", S), match(B, \"green\")",
        "note(id: I, body: B), match(B, \"nothing\", S)",
        "plain(A, B), match(B, \"red\", S)",
        "plain(A, _b), match(_b, \"red\", S)",
        "note(id: I, body: B), match(B, \"red\", S), X = S * 2",
    ] {
        let mut ask = |from: usize| {
            db.set_broad_from(from);
            let given = [("q", "red".into())];
            let given = if q.contains('$') { &given[..] } else { &[] };
            let found = db.run_with(&format!("?- {q}."), given);
            let mut rows = show(&found.unwrap_or_else(|e| panic!("{q}: {e}"))[0].rows);
            rows.sort();
            rows
        };
        assert_eq!(ask(0), ask(usize::MAX), "{q}");
    }
    let plan = |db: &mut Db<TursoConn>, q: &str| db.explain(q).unwrap();
    let broad = "read all rows instead";
    assert!(plan(&mut db, "?- note(id: I, body: B), match(B, \"red\", S).").contains(broad));
    let two = "?- note(id: I, body: B), match(B, \"red\", S), by(I, W).";
    assert!(!plan(&mut db, two).contains(broad));
}

/// Found by the property tests, whose generators have changed since then.
#[test]
fn undone_and_repeated_changes_to_small_blocks() {
    let found = |db: &mut Db<TursoConn>, w: &str| {
        let q = format!("?- note(id: I, body: _b), match(_b, \"{w}\").");
        show(&db.run(&q).unwrap()[0].rows)
    };
    let decl = ".rel note(id: int, body: text?) key id search body";
    let mut db = db();
    db.set_search_limits(7, 500, 2);
    db.run(decl).unwrap();
    db.run("note(0, \"frie, fire\ne \").").unwrap();
    db.run("note(5, \"B4'a \").").unwrap();
    db.run("note(3, \"frie \"). note(6, \"fire ice. \"). note(1, null).")
        .unwrap();
    db.run("delete note(id: I) :- note(id: I, body: B), match(B, ray).")
        .unwrap();
    let mut tx = db.begin().unwrap();
    tx.run("update note(5, \"e ray e \"). update note(1, \"fire frie, e Fire ray a'\").")
        .unwrap();
    tx.run("update note(5, \"B4, \").").unwrap();
    tx.run("delete note(id: I) :- note(id: I, body: B), match(B, fire).")
        .unwrap();
    tx.rollback();
    assert_eq!(found(&mut db, "fire"), ["0", "6"]);
    assert_eq!(found(&mut db, "frie"), ["0", "3"]);
    assert_eq!(found(&mut db, "ray").len(), 0);

    let mut db = crate::db();
    db.run(decl).unwrap();
    db.run("note(4, \"Fire ray ray, fir B4 fir \"). note(1, \"Fire é. x-ray. \").")
        .unwrap();
    for text in ["a'ray. x-ray B4 B4 x-ray\n", "B4, "] {
        let args = [("t", Value::Text(text.into()))];
        let q = "update note(id: I, body: $t) :- note(id: I, body: B), match(B, fire).";
        db.run_with(q, &args).unwrap();
        assert_eq!(found(&mut db, "fire").len(), 0);
        assert_eq!(found(&mut db, "ray"), ["1", "4"]);
        assert_eq!(found(&mut db, "x"), ["1", "4"]);
    }
}
