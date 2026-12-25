// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! `E: emp`, `emp[7]`, `E.pay` and properties. `tests/it/conditions.rs` of `datalog-ephyra` has
//! what they mean within other conditions.

use mentat_datalog::{ConstraintState, Db, Result, Value};
use mentat_turso_conn::TursoConn;

fn db(src: &str) -> Db<TursoConn> {
    let mut db = Db::open(TursoConn::open(":memory:").unwrap()).unwrap();
    db.run(src).unwrap_or_else(|e| panic!("{src}: {e}"));
    db
}

fn wrong(db: &mut Db<TursoConn>, src: &str) -> String {
    match db.run(src) {
        Ok(a) => panic!("accepted: {src}: {a:?}"),
        Err(e) => e.message,
    }
}

fn found(db: &mut Db<TursoConn>, q: &str) -> Vec<String> {
    let all = db.run(q).unwrap_or_else(|e| panic!("{q}: {e}"));
    let row = |r: &Vec<Value>| {
        r.iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("|")
    };
    let mut all: Vec<String> = all.last().unwrap().rows.iter().map(row).collect();
    all.sort();
    all
}

/// 3 has no pay and no mail, and the boss of 1 is nobody.
const EMP: &str = "
    .rel emp(id: int, name: text, pay: int?, boss: emp?, email: text?) key id unique email
    .rel friend(a: emp, b: emp)
    .rel base(p: emp, stat: int, v: int) key p, stat
    emp(1, ann, 90, null, \"a@x\"). emp(2, bob, 60, 1, \"b@x\").
    emp(3, cy, null, 2, null). emp(4, dee, 40, 2, \"d@x\").
    friend(1, 2). friend(3, 4).
    base(1, 1, 7). base(2, 1, 8). base(2, 2, 9).
    P.speed = V :- base(P, 1, V).
    P.stat[S] = V :- base(P, S, V).
    P.tag = big :- P: emp, P.pay > 50.
    P.tag = small :- P: emp, P.pay <= 50.
    P.friends = count(Q) :- friend(P, Q).
    rich(E) :- E: emp, E.pay >= 60.
";

#[test]
fn questions() {
    let mut db = db(EMP);
    let bob = "2|bob|60|1|b@x";
    for (q, want) in [
        // The whole row at the end, or one column of it.
        ("emp[2]", vec![bob]),
        ("emp[3]", vec!["3|cy|null|2|null"]),
        ("emp[99]", vec![]),
        ("emp[99].id = N", vec![]),
        ("emp[2].id = N", vec!["2"]),
        ("(E: emp or friend(_, E)), E.pay = 40", vec!["4"]),
        ("E: emp, E.pay = 60, E", vec!["2|2|bob|60|1|b@x"]),
        ("emp[4].boss", vec![bob]),
        ("emp[1].boss", vec![]),
        ("emp[2].name", vec!["bob"]),
        ("emp[3].pay", vec![]),
        ("E: rich, E.speed", vec!["1|7", "2|8"]),
        ("base[2, 1]", vec!["2|1|8"]),
        ("base[2, 1].v", vec!["8"]),
        ("base[stat: 1, p: 2].v", vec!["8"]),
        // In the middle, it only has to be there.
        ("emp[2], 1 = 1", vec![""]),
        ("not emp[99]", vec![""]),
        ("not emp[2]", vec![]),
        ("E: emp", vec!["1", "2", "3", "4"]),
        ("not E: rich, friend(E, _)", vec!["3"]),
        ("E: emp, E.boss.boss.name = ann", vec!["3", "4"]),
        ("E: emp, E.pay > emp[4].pay", vec!["1", "2"]),
        ("E: emp, E.boss = emp[1]", vec!["2"]),
        ("E: emp, E.pay is null", vec!["3"]),
        (
            "E: emp, not (E.pay is null), E.name",
            vec!["1|ann", "2|bob", "4|dee"],
        ),
        ("emp[99].pay is null", vec![]),
        ("emp[email: \"d@x\"].name", vec!["dee"]),
        ("E = emp[email: \"d@x\"], E.boss.name = N", vec!["4|bob"]),
        ("friend(emp[1], F), F.name = N", vec!["2|bob"]),
        ("rich(E), E.name = N", vec!["1|ann", "2|bob"]),
        ("emp[1 + 1].name", vec!["bob"]),
        ("E: emp, E.pay - 10 > 40", vec!["1", "2"]),
        // Properties.
        ("E: emp, E.speed = V", vec!["1|7", "2|8"]),
        ("E: emp, E.speed is null", vec!["3", "4"]),
        ("E: emp, E.stat[1] > 7, E.stat[2] = X", vec!["2|9"]),
        ("E: emp, E.tag = T", vec!["1|big", "2|big", "4|small"]),
        ("E: emp, E.friends = N", vec!["1|1", "3|1"]),
        ("speed(E, V)", vec!["1|7", "2|8"]),
        (
            "base(P, S, _), P.stat[S] = V, V > 7",
            vec!["2|1|8", "2|2|9"],
        ),
    ] {
        assert_eq!(found(&mut db, &format!("?- {q}.")), want, "{q}");
    }
    let a = db.run("?- E: rich, E.").unwrap();
    assert_eq!(a[0].columns, ["E", "id", "name", "pay", "boss", "email"]);
    let a = db.run("?- E: rich, E.name.").unwrap();
    assert_eq!(a[0].columns, ["E", "name"]);
}

#[test]
fn what_is_refused() {
    let mut db = db(EMP);
    for (src, says) in [
        ("?- E.pay > 5.", "what is `E`? To look up `E.pay`"),
        ("?- emp[X].pay > 5.", "`X` has no value here"),
        ("?- E: emp, E.nme = 5.", "`emp` has no column `nme`"),
        ("?- E: emp, E.pay = null.", "write `is null`"),
        (
            "?- E: emp, E.name is null.",
            "`emp.name` always has a value",
        ),
        (
            "?- E: emp, E.pay, E.name = x.",
            "`E.pay` alone says nothing",
        ),
        ("?- E: emp, E.pay.foo = 3.", "what is `E.pay`?"),
        (
            "?- E: emp, E.pay[1] = 3.",
            "`pay` is a column: write it without",
        ),
        (
            "?- E: emp, E.speed[1] = 3.",
            "`speed` has no key of its own",
        ),
        ("?- E: emp, E.stat = 3.", "`stat` needs 1 values"),
        ("?- X = base[2, 1].", "its key isn't one column"),
        ("?- base[2].v = X.", "the key of `base` is `p, stat`"),
        (
            "?- emp[name: bob].pay = X.",
            "several rows of `emp` may have the same `name`",
        ),
        ("?- emp[nam: bob].pay = X.", "`emp` has no column `nam`"),
        ("?- rich[1].", "`rich` comes from rules"),
        ("?- X: friend.", "`friend` has no key"),
        ("?- X: base.", "the key of `base` has several columns"),
        ("?- X: nothing.", "unknown relation `nothing`"),
        ("?- 5: emp.", "write a name before `: emp`"),
        (
            "?- E: emp, not friend(E.boss, F).",
            "`F` appears only under `not`",
        ),
        (
            "?- (E: emp or friend(1, E) or E = 5), E.pay = 3.",
            "what is `E`?",
        ),
        ("P.x = 5.", "a property comes from a rule"),
        (
            "P.pay = V :- base(P, 1, V).",
            "`emp` has a column `pay` already",
        ),
        ("P.x = V :- friend(_, V), P = 5.", "what is `P`?"),
        ("speed(P, V) :- base(P, 2, V).", "`speed` is a property"),
        ("P.base = 5 :- P: emp.", "`base` is a relation"),
        (
            "P.two = V :- base(P, _, V).",
            "`two` gives one value for each",
        ),
        ("friend(emp[1], 3).", "a fact can't look anything up"),
        // It would need itself to be done first.
        ("P.a = 1 :- P: emp, P.a is null.", "`a`"),
    ] {
        let e = wrong(&mut db, src);
        assert!(e.contains(says), "{src}\n  {e}");
        assert!(!e.contains('#'), "{src}\n  {e}");
    }
    assert_eq!(found(&mut db, "?- E: rich.").len(), 2);
}

/// A name may stand for a row of two relations.
#[test]
fn of_two_relations() {
    let mut db = db("
        .rel person(id: int, name: text) key id
        .rel worker(id: person, pay: int, name: text) key id
        person(1, ann). person(2, bob). worker(1, 50, annie).");
    let e = wrong(&mut db, "?- W: worker, W.name = N.");
    assert!(
        e.contains("write `person[W].name` or `worker[W].name`"),
        "{e}"
    );
    let q = "?- W: worker, person[W].name = N, worker[W].name = M.";
    assert_eq!(found(&mut db, q), ["1|ann|annie"]);
    assert_eq!(found(&mut db, "?- worker[1].name."), ["annie"]);
    // Not each person is a worker, so this has to be said.
    let e = wrong(&mut db, "?- W: person, W.pay = P.");
    assert!(e.contains("`person` has no column `pay`"), "{e}");
}

/// The ways around and through rules: recursion, a stored result, a short check.
#[test]
fn through_rules() {
    let mut db = db(EMP);
    db.run(
        "under(E, B) :- E: emp, B = E.boss.
         under(E, B) :- under(E, M), B = M.boss.
         .rel far(e: emp, n: int) key e merge min(n)
         far(E, 0) :- E: emp, E.boss is null.
         far(E, far[E.boss].n + 1) :- E: emp.
         named(E, N) :- E: emp, N = E.boss.name.
         .store named
         :- E: emp, E.pay > E.boss.pay.",
    )
    .unwrap();
    // The smallest isn't known before the recursion is over.
    let e = wrong(
        &mut db,
        ".rel near(e: emp, n: int) key e merge min(n)
         near(E, 0) :- E: emp, E.boss is null.
         near(E, 1) :- E: emp, near[E.boss].n > 0.",
    );
    assert!(e.contains("min"), "{e}");
    let under = ["2|1", "3|1", "3|2", "4|1", "4|2"];
    assert_eq!(found(&mut db, "?- under(E, B)."), under);
    assert_eq!(
        found(&mut db, "?- E: emp, far[E].n = N."),
        ["1|0", "2|1", "3|2", "4|2"]
    );
    assert_eq!(
        found(&mut db, "?- named(E, N)."),
        ["2|ann", "3|bob", "4|bob"]
    );

    // The row that changes is only looked up.
    let e = wrong(&mut db, "emp[1].pay := 50.");
    assert!(
        e.starts_with("constraint violated: :- E: emp, E.pay > E.boss.pay. (E = 2)"),
        "{e}"
    );
    db.run("emp[1].pay := null, emp[1].name := anna. emp[4].boss := 1.")
        .unwrap();
    assert_eq!(
        found(&mut db, "?- named(E, N)."),
        ["2|anna", "3|bob", "4|anna"]
    );
    assert_eq!(found(&mut db, "?- far[4].n."), ["1"]);

    // What it's about can't be lost.
    let without = ".change emp(id: int, name: text, boss: emp?, email: text?) key id unique email \
                   drop pay";
    let e = wrong(&mut db, without);
    assert!(
        e.contains("doesn't work any more") || e.contains("don't work any more"),
        "{e}"
    );
}

/// Both read `E.pay`, and become part of one constraint.
#[test]
fn the_same_lookup_in_several_rules() {
    let mut db = db(EMP);
    db.run(
        "low(E) :- E: emp, E.pay < 50.
         high(E) :- E: emp, E.pay > 80.
         :- friend(A, B), low(A), high(B).
         :- low(E), E: emp, E.pay < 10.",
    )
    .unwrap();
    db.run("friend(4, 2).").unwrap();
    wrong(&mut db, "friend(4, 1).");
    wrong(&mut db, "emp[2].pay := 85.");
    wrong(&mut db, "emp[4].pay := 5.");
    db.run("emp[4].pay := 50. friend(4, 1).").unwrap();
}

#[test]
fn changes() {
    let mut db = db(EMP);
    db.run("emp[E].pay := E.pay * 2 :- E: emp, E.pay < 50.")
        .unwrap();
    assert_eq!(found(&mut db, "?- emp[4].pay."), ["80"]);
    db.run("emp[E].pay := E.boss.pay :- E: emp, E.pay is null.")
        .unwrap();
    assert_eq!(found(&mut db, "?- emp[3].pay."), ["60"]);
    db.run("-friend(E, F) :- E.pay > F.pay.").unwrap();
    assert_eq!(found(&mut db, "?- friend(A, B)."), ["3|4"]);
}

/// Within a transaction, two rows may share what is to be unique, and a property may have two
/// values. Then a lookup doesn't pick one.
#[test]
fn several_rows_for_a_moment() -> Result<()> {
    let mut db = db(EMP);
    db.run("P.val = V :- base(P, S, V), S != 2. of(E) :- E = emp[email: \"b@x\"].")?;
    let several = "a lookup finds several rows here";
    let mut t = db.begin()?;
    t.run("emp[1].email := \"b@x\". base(2, 3, 5).")?;
    for q in [
        "?- emp[email: \"b@x\"].name.",
        // Also through a rule, and in a change.
        "?- of(E).",
        "?- E: emp, E.val = V.",
        "-friend(E, _) :- E = emp[email: \"b@x\"].",
    ] {
        let e = t.run(q).unwrap_err().message;
        assert!(e.contains(several), "{q}: {e}");
    }
    // Any lookup by email waits until they are unique again, but no other question does.
    assert!(t.run("?- emp[email: \"d@x\"].pay.").is_err());
    assert_eq!(t.run("?- val(2, V).")?[0].rows.len(), 2);
    assert_eq!(t.run("?- emp[2].name.")?[0].rows.len(), 1);
    t.run("emp[2].email := \"c@x\". -base(2, 3, _).")?;
    assert_eq!(t.run("?- emp[email: \"b@x\"].name.")?[0].rows.len(), 1);
    t.commit()?;
    assert_eq!(found(&mut db, "?- emp[email: \"b@x\"].name."), ["ann"]);
    Ok(())
}

#[test]
fn in_the_past() -> Result<()> {
    let mut db = db(".rel p(id: int, mail: text, up: p?) key id");
    db.run("p(1, a, null). p(2, a, 1).")?;
    db.run("p[2].mail := b.")?;
    db.run(".change p(id: int, mail: text, up: p?) key id unique mail")?;
    db.run("P.val = V :- P: p, V = P.up.mail.")?;
    let first = found(&mut db, "?- p(1, M, _) as of 1.");
    assert_eq!(first, ["a"]);
    // Before that, `unique` didn't hold.
    let e = wrong(&mut db, "?- p[mail: a].id as of 1.");
    assert!(
        e.contains("a lookup finds several rows at that time"),
        "{e}"
    );
    assert_eq!(found(&mut db, "?- p[mail: a].id as of 2."), ["1"]);
    assert_eq!(found(&mut db, "?- p[2] as of 1."), ["2|a|1"]);
    assert_eq!(found(&mut db, "?- p[2] as of 2."), ["2|b|1"]);
    assert_eq!(found(&mut db, "?- p[2].up.mail as of 1."), ["a"]);
    Ok(())
}

#[test]
fn prepared() -> Result<()> {
    let mut db = db(EMP);
    let mut q = db.prepare("?- emp[$id].")?;
    let mut n = db.prepare("?- emp[$id].boss.name = N.")?;
    for (id, row, boss) in [(2, 1, 1), (1, 1, 0), (9, 0, 0)] {
        let id = [("id", Value::Int(id))];
        assert_eq!(db.run_prepared(&mut q, &id)?[0].rows.len(), row);
        assert_eq!(db.run_prepared(&mut n, &id)?[0].rows.len(), boss);
    }
    // A new column shows up.
    db.run(
        ".change emp(id: int, name: text, pay: int?, boss: emp?, email: text?, on: bool?) key id \
         unique email",
    )?;
    let id = [("id", Value::Int(2))];
    assert_eq!(db.run_prepared(&mut q, &id)?[0].columns.len(), 6);
    Ok(())
}

/// `base[2, 1]` goes by the order of the key, and `emp[7]` by what the key is.
#[test]
fn another_key() {
    let base = ".rel base(p: int, s: int, v: int) key p, s base(2, 1, 8). base(1, 2, 5).";
    let turned = ".change base(p: int, s: int, v: int) key s, p";
    let fine = ".change base(s: int, p: int, v: int) key p, s";
    for by_place in [
        "r(X) :- X = base[2, 1].v.",
        "r(base[2, 1].v) :- base(p: 2).",
        "r(1) :- not (1 = 1, (base[2, 1] or 1 = 2)).",
        ":- base[2, 1].v > 9.",
    ] {
        let mut db = db(base);
        db.run(by_place).unwrap();
        let e = wrong(&mut db, turned);
        assert!(
            e.contains("up rows of `base` by its key"),
            "{by_place}: {e}"
        );
        db.run(fine).unwrap();
    }
    let mut db = db(&format!(
        "{base} r(X) :- X = base[2, 1].v. :- base[p: 1, s: 2].v > 9."
    ));
    db.run(&format!("{turned} r(X) :- X = base[1, 2].v."))
        .unwrap();
    assert_eq!(found(&mut db, "?- r(X)."), ["8"]);

    let two = ".rel t(id: int, code: int, n: int) key id t(1, 2, 10). t(2, 1, 20).";
    let other = ".change t(id: int, code: int, n: int) key code";
    for by_key in ["r(X) :- X = t[1].n.", "r(E) :- E: t.", ":- t[1].n > 10."] {
        let mut db = self::db(two);
        db.run(by_key).unwrap();
        let e = wrong(&mut db, other);
        assert!(e.contains("up rows of `t` by its key"), "{by_key}: {e}");
        // Another name is still the same key.
        db.run(".change t(it was id: int, code: int, n: int) key it")
            .unwrap();
    }
    let mut db = self::db(two);
    db.run("r(X) :- t(id: X).").unwrap();
    db.run(other).unwrap();
}

/// The text is what is kept.
#[test]
fn opened_again() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("mentat-things-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.db");
    let path = path.to_str().unwrap();
    {
        let mut db = Db::open(TursoConn::open(path)?)?;
        db.run(EMP)?;
        db.run(":- E: emp, E.pay > E.boss.pay.")?;
    }
    for _ in 0..2 {
        let mut db = Db::open(TursoConn::open(path)?)?;
        assert_eq!(found(&mut db, "?- E: rich, E.speed."), ["1|7", "2|8"]);
        assert!(wrong(&mut db, "emp[4].pay := 99.").contains("E.boss.pay"));
        let all = db.violations(3)?;
        assert!(all
            .iter()
            .all(|c| matches!(c.state, ConstraintState::Holds)));
    }
    std::fs::remove_dir_all(&dir).unwrap();
    Ok(())
}

#[test]
fn warnings_about_empty_columns() {
    let mut db = db(EMP);
    let mut says = |q: &str| {
        let q = db.prepare(q).unwrap();
        let all: Vec<String> = q.warnings().iter().map(|w| w.message.clone()).collect();
        assert!(!all.join(" ").contains('#'), "{all:?}");
        all
    };
    let all = says("?- E: emp, not (50 <= E.pay <= 100).");
    assert_eq!(all.len(), 1);
    assert!(
        all[0].starts_with("this holds if `E.pay` is empty, too"),
        "{all:?}"
    );
    for fine in [
        "?- E: emp, (E.pay is null or not (50 <= E.pay <= 100)).",
        "?- E: emp, not (E.pay is null), not (50 <= E.pay <= 100).",
        "?- E: emp, E.pay > 3, not (50 <= E.pay <= 100).",
        "?- E: emp, not (E.name = ann).",
        "?- E: emp, not (friend(E, F), F.pay > 50).",
    ] {
        assert_eq!(says(fine), Vec::<String>::new(), "{fine}");
    }
}
