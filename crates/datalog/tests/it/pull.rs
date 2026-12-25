// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Rows by their keys, with what belongs to them.

use mentat_datalog::{Db, Node, Row, Value};
use mentat_turso_conn::TursoConn;
use sql_traits::conn::SqlConn;

fn db(src: &str) -> Db<TursoConn> {
    let mut db = Db::open(TursoConn::open(":memory:").unwrap()).unwrap();
    db.run(src).unwrap();
    db
}

/// A row in short: `name=ann boss=(name=bob)`.
fn short(r: &Row) -> String {
    let one = |(name, node): &(String, Node)| {
        let node = match node {
            Node::Value(v) => v.to_string(),
            Node::Row(r) => format!("({})", short(r)),
            Node::Rows(r) => format!("[{}]", r.iter().map(short).collect::<Vec<_>>().join("; ")),
        };
        format!("{name}={node}")
    };
    r.columns.iter().map(one).collect::<Vec<_>>().join(" ")
}

fn pull(db: &mut Db<TursoConn>, pattern: &str, keys: &[Value]) -> Vec<String> {
    let found = db
        .pull(pattern, keys)
        .unwrap_or_else(|e| panic!("{pattern}: {e}"));
    let show = |r: Option<Row>| r.as_ref().map_or("-".to_string(), short);
    found.into_iter().map(show).collect()
}

const PEOPLE: &str = "
    .rel person(id: int, name: text, boss: person?) key id unchecked
    .rel pet(name: text, owner: person, age: int?) key name unchecked
    .rel likes(who: person, what: text) unchecked
    person(1, ann, null). person(2, bob, 1). person(3, cat, 2). person(4, dan, 4).
    person(5, eve, 99).
    pet(rex, 1, 3). pet(tom, 2, null). pet(kit, 1, 1).
    likes(1, tea). likes(1, jam). likes(3, tea).";

#[test]
fn many_keys_and_what_belongs_to_them() {
    let mut db = db(PEOPLE);
    let ids = |v: &[i64]| -> Vec<Value> { v.iter().map(|i| Value::Int(*i)).collect() };
    let db = &mut db;
    // In the order asked, repeats too, and nothing for one that isn't there.
    assert_eq!(
        pull(db, "person(name)", &ids(&[3, 1, 7, 3])),
        ["name=cat", "name=ann", "-", "name=cat"]
    );
    assert!(pull(db, "person(name)", &ids(&[])).is_empty());
    assert_eq!(
        pull(
            db,
            "person(*, pet.owner(name, age), likes.who(what))",
            &ids(&[1, 2])
        ),
        [
            "id=1 name=ann boss=null pet.owner=[name=kit age=1; name=rex age=3] \
             likes.who=[what=jam; what=tea]",
            "id=2 name=bob boss=1 pet.owner=[name=tom age=null] likes.who=[]",
        ]
    );
    // References: to a row, null, to itself, and to none.
    assert_eq!(
        pull(db, "person(boss(name, boss(name)))", &ids(&[3, 1, 4, 5])),
        [
            "boss=(name=bob boss=(name=ann))",
            "boss=null",
            "boss=(name=dan boss=(name=dan))",
            "boss=99",
        ]
    );
    // The reference in place of its value, and there and back.
    assert_eq!(
        pull(
            db,
            "pet(*, owner(name, person.boss(name)))",
            &["tom".into()]
        ),
        ["name=tom owner=(name=bob person.boss=[name=cat]) age=null"]
    );
    // It sees the open transaction.
    let mut tx = db.begin().unwrap();
    tx.run("person[1].name := amy.").unwrap();
    let found = tx.pull("person(name)", &ids(&[1])).unwrap();
    assert_eq!(
        found[0].as_ref().unwrap().value("name"),
        Some(&"amy".into())
    );
    tx.rollback();
    assert_eq!(pull(db, "person(name)", &ids(&[1])), ["name=ann"]);
    let ann = db
        .pull("person(boss(name), pet.owner(name))", &ids(&[1, 2]))
        .unwrap();
    let bob = ann[1].as_ref().unwrap();
    assert_eq!(bob.row("boss").unwrap().value("name"), Some(&"ann".into()));
    assert_eq!(bob.rows("pet.owner").len(), 1);
    assert_eq!(bob.rows("boss").len(), 0);
}

#[test]
fn pull_refuses() {
    let mut db = db(PEOPLE);
    db.run(
        "old(X) :- pet(_, X, A), A > 2. .rel two(a: int, b: text, c: int) key a, b two(1, x, 5).",
    )
    .unwrap();
    let deep = format!("person{}name{}", "(boss".repeat(200), ")".repeat(200));
    for (pattern, want) in [
        ("nobody(name)", "unknown relation `nobody`"),
        ("old(*)", "`old` comes from rules"),
        ("likes(what)", "`likes` has no key"),
        ("person(nam)", "`person` has no column `nam`"),
        (
            "person(name(id))",
            "person.name doesn't refer to another relation",
        ),
        (
            "person(pet.name(age))",
            "pet.name doesn't refer to `person`",
        ),
        ("person(name, name)", "`name` is there twice"),
        ("person(pet.owner)", "expected `(`"),
        ("person()", "expected a column or `*`"),
        ("person(name) x", "expected the end"),
        (
            "two(c)",
            "the key of `two` has 2 columns, but this one has 1",
        ),
        (deep.as_str(), "too deep"),
    ] {
        let e = db.pull(pattern, &[Value::Int(1)]).unwrap_err().to_string();
        assert!(e.contains(want), "{pattern}: {e}");
    }
    let e = db.pull("person(name)", &[Value::from("ann")]).unwrap_err();
    assert!(
        e.message.contains("doesn't fit person.id, which is int"),
        "{e}"
    );
    let keys = [
        vec![Value::Int(1), "x".into()],
        vec![Value::Int(1), "y".into()],
        vec![Value::Int(1), Value::Null],
    ];
    let found = db.pull("two(c)", &keys).unwrap();
    assert_eq!(found[0].as_ref().unwrap().value("c"), Some(&Value::Int(5)));
    assert_eq!(found[1..], [None, None]);
}

/// More than one statement takes, and tables from before, whose keys may be
/// written in another way.
#[test]
fn pull_much_and_from_other_tables() {
    let conn = TursoConn::open(":memory:").unwrap();
    conn.execute_batch(
        "CREATE TABLE ev (at INTEGER PRIMARY KEY, what TEXT COLLATE NOCASE);
         CREATE TABLE seen (ev INTEGER, who TEXT);
         INSERT INTO ev VALUES (0, 'a'), (60, 'A');
         INSERT INTO seen VALUES (60, 'x'), (60, 'x'), (0, 'y'), (60, 'b');",
    )
    .unwrap();
    let mut db = Db::open(conn).unwrap();
    db.run(
        ".rel ev(at: time as unix, what: text) key at table \"ev\"
         .rel seen(ev: ev, who: text) table \"seen\"
         .rel n(id: int, next: n) key id",
    )
    .unwrap();
    assert_eq!(
        pull(
            &mut db,
            "ev(what, seen.ev(who))",
            &["1970-01-01 00:01".into(), "1970-01-01".into()]
        ),
        ["what=A seen.ev=[who=b; who=x]", "what=a seen.ev=[who=y]"]
    );
    let n = 1000;
    db.insert(
        "n",
        (0..n).map(|i| vec![Value::Int(i), Value::Int((i + 1) % n)]),
    )
    .unwrap();
    let keys: Vec<Value> = (0..n + 5).rev().map(Value::Int).collect();
    let found = db
        .pull("n(id, next(id, next(id)), n.next(id))", &keys)
        .unwrap();
    assert_eq!(found[..5], [None, None, None, None, None]);
    for (row, i) in found[5..].iter().zip((0..n).rev()) {
        let want = format!(
            "id={i} next=(id={} next=(id={})) n.next=[id={}]",
            (i + 1) % n,
            (i + 2) % n,
            (i + n - 1) % n
        );
        assert_eq!(short(row.as_ref().unwrap()), want);
    }
}

#[test]
fn as_far_as_references_go() {
    let mut db = db(PEOPLE);
    let db = &mut db;
    let ids: Vec<Value> = (1..=5).map(Value::Int).collect();
    // 4 is their own boss, and 99 isn't there.
    let bosses = [
        "boss+=[]",
        "boss+=[id=1]",
        "boss+=[id=2; id=1]",
        "boss+=[id=4]",
        "boss+=[]",
    ];
    assert_eq!(pull(db, "person(boss+(id))", &ids), bosses);
    db.run("person(6, fay, 1). person(7, gus, 2). person[1].boss := 7.")
        .unwrap();
    // 1, 7 and 2 go round in a circle.
    assert_eq!(
        pull(db, "person(person.boss+(id), boss+(id))", &ids[..3]),
        [
            "person.boss+=[id=2; id=6; id=3; id=7; id=1] boss+=[id=7; id=2; id=1]",
            "person.boss+=[id=3; id=7; id=1; id=2; id=6] boss+=[id=1; id=7; id=2]",
            "person.boss+=[] boss+=[id=2; id=1; id=7]",
        ]
    );
    // With what belongs to each.
    assert_eq!(
        pull(db, "person(boss+(name, pet.owner(name)))", &ids[2..3]),
        ["boss+=[name=bob pet.owner=[name=tom]; \
          name=ann pet.owner=[name=kit; name=rex]; name=gus pet.owner=[]]"]
    );
    for (pattern, why) in [
        ("person(name+(id))", "doesn't refer to another relation"),
        ("person(boss+)", "found `)`"),
        ("person(pet.owner+(name))", "can't be repeated"),
        ("person(*+)", "found `+`"),
        ("person(boss+(id), boss+(name))", "is there twice"),
    ] {
        let e = db.pull(pattern, &ids).unwrap_err().to_string();
        assert!(e.contains(why), "{pattern}: {e}");
    }
}

#[test]
fn earlier_states() {
    let mut db = db(PEOPLE);
    db.run("person[3].name := kat. person[2].boss := null. pet(zoe, 2, 1).")
        .unwrap();
    db.run("-person(1, _, _). -pet(rex, _, _). person(8, hal, 3).")
        .unwrap();
    db.run("person(1, ann2, 3).").unwrap();
    let ids: Vec<Value> = [1, 2, 3, 8].map(Value::Int).to_vec();
    let pattern = "person(name, boss(name), boss+(name), pet.owner(name))";
    let then = |db: &mut Db<TursoConn>, at: &str| pull(db, &format!("{pattern}{at}"), &ids);
    assert_eq!(
        then(&mut db, " as of 1"),
        [
            "name=ann boss=null boss+=[] pet.owner=[name=kit; name=rex]",
            "name=bob boss=(name=ann) boss+=[name=ann] pet.owner=[name=tom]",
            "name=cat boss=(name=bob) boss+=[name=bob; name=ann] pet.owner=[]",
            "-",
        ]
    );
    assert_eq!(
        then(&mut db, " as of 3"),
        [
            "-",
            "name=bob boss=null boss+=[] pet.owner=[name=tom; name=zoe]",
            "name=kat boss=(name=bob) boss+=[name=bob] pet.owner=[]",
            "name=hal boss=(name=kat) boss+=[name=kat; name=bob] pet.owner=[]",
        ]
    );
    let now = then(&mut db, "");
    assert_eq!(then(&mut db, " as of 4"), now);
    assert_eq!(then(&mut db, " as of \"2999-01-01\""), now);
    assert_ne!(then(&mut db, " as of 3"), now);
    db.run(".rel log(id: int, who: person) key id no history log(1, 1).")
        .unwrap();
    for (pattern, why) in [
        ("person(name) as of 9", "hasn't happened"),
        ("person(name) as of 1 limit 3", "the end"),
        ("person(name) as of $n", "needs a number"),
        ("person(log.who(id)) as of 4", "no history"),
        ("person(name) at 3", "the end"),
    ] {
        let e = db.pull(pattern, &ids).unwrap_err().to_string();
        assert!(e.contains(why), "{pattern}: {e}");
    }
    // In a transaction, what it did is there, and what came before it.
    let mut tx = db.begin().unwrap();
    tx.run("person[2].name := rob.").unwrap();
    let name = |r: Vec<Option<Row>>| r[0].as_ref().unwrap().value("name").cloned();
    assert_eq!(
        name(tx.pull("person(name)", &ids[1..2]).unwrap()),
        Some("rob".into())
    );
    assert_eq!(
        name(tx.pull("person(name) as of 4", &ids[1..2]).unwrap()),
        Some("bob".into())
    );
}

/// Our queries have names of their own, and a relation may have any of them.
#[test]
fn relations_with_short_names() {
    for r in ["k", "t", "n", "c0", "a", "keys", "new", "old", "then"] {
        let mut db = Db::open(TursoConn::open(":memory:").unwrap()).unwrap();
        let col = if r == "k" { "c0" } else { "k" };
        db.run(&format!(
            ".rel {r}(n: int, {col}: text?, t: {r}?) key n unique {col}
             {r}(1, a, null). {r}(2, b, 1)."
        ))
        .unwrap();
        db.run(&format!(
            "{r}[2].{col} := c, {r}[2].t := 2. {r}[3] := ({col}: d, t: 2). -{r}[1]."
        ))
        .unwrap_or_else(|e| panic!("{r}: {e}"));
        let whole = db
            .run(&format!(
                "?- {r}[2]. ?- {r}[2] as of 2. ?- X: {r}, X.t.t = Y."
            ))
            .unwrap();
        assert_eq!(
            whole[0].rows,
            [vec![Value::Int(2), "c".into(), Value::Int(2)]],
            "{r}"
        );
        assert_eq!(whole[1].rows.len(), 1, "{r}");
        assert_eq!(whole[2].rows.len(), 2, "{r}");
        assert_eq!(
            pull(
                &mut db,
                &format!("{r}({col}, t({col}), {r}.t(n))"),
                &[Value::Int(2)]
            )
            .len(),
            1
        );
    }
}
