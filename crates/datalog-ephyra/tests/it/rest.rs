// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! What the larger model leaves out, each against a few lines of Rust: numbers
//! that need rounding or are too large for a real, rules that may never end, a
//! table that others alter meanwhile, and many rows.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;

use ephyra::{classify, signature, Source, TestResult};
use mentat_datalog::{Db, Value};
use mentat_turso_conn::TursoConn;
use sql_traits::conn::SqlConn;

type Rows = Vec<Vec<Value>>;

fn db() -> Db<TursoConn> {
    Db::open(TursoConn::open(":memory:").unwrap()).unwrap()
}

fn ask(db: &mut Db<TursoConn>, q: &str) -> Result<Rows, String> {
    let found = db.run(q).map_err(|e| format!("{q}: {e}"))?;
    Ok(found.into_iter().next().map_or(Vec::new(), |a| a.rows))
}

fn done(name: &str, r: Result<(), String>) -> TestResult {
    match r {
        Ok(()) => TestResult::Pass,
        Err(m) => {
            signature(name);
            TestResult::fail(m)
        }
    }
}

/// Without one of its parts at a time.
fn fewer<T: Clone>(all: &[T]) -> impl Iterator<Item = Vec<T>> + '_ {
    (0..all.len()).map(|i| [&all[..i], &all[i + 1..]].concat())
}

// --------------------------------------------------------------------- numbers

const INTS: [i64; 14] = [
    0,
    1,
    -1,
    3,
    10,
    (1 << 53) - 1,
    1 << 53,
    (1 << 53) + 1,
    -(1 << 53) - 1,
    (1 << 62) + 1,
    i64::MAX - 1,
    i64::MAX,
    i64::MIN + 1,
    i64::MIN,
];

const REALS: [f64; 16] = [
    0.0,
    0.1,
    0.2,
    0.3,
    0.30000000000000004,
    -0.1,
    1.0,
    3.0,
    1e-300,
    1e16,
    1e300,
    9007199254740992.0,
    9007199254740994.0,
    9223372036854775807.0,
    -9223372036854775808.0,
    4611686018427387904.0,
];

pub type Numbers = (Vec<usize>, Vec<usize>);

pub fn numbers(g: &mut Source) -> Numbers {
    let mut some = |of: usize| -> Vec<usize> {
        let n = g.int(1usize..=7);
        (0..n).map(|_| g.index(of)).collect()
    };
    (some(INTS.len()), some(REALS.len()))
}

pub fn less_numbers(
    c: &Numbers,
    visit: &mut dyn FnMut(Numbers) -> ControlFlow<()>,
) -> ControlFlow<()> {
    for a in fewer(&c.0) {
        visit((a, c.1.clone()))?;
    }
    for b in fewer(&c.1) {
        visit((c.0.clone(), b))?;
    }
    ControlFlow::Continue(())
}

/// Exactly, where `i as f64` could round.
fn compare(i: i64, r: f64) -> Ordering {
    if r >= 9223372036854775808.0 {
        return Ordering::Less;
    }
    if r < -9223372036854775808.0 {
        return Ordering::Greater;
    }
    let whole = r.trunc() as i64;
    i.cmp(&whole)
        .then_with(|| 0.0f64.partial_cmp(&(r - r.trunc())).unwrap())
}

fn sorted(mut rows: Rows) -> Vec<String> {
    let mut out: Vec<String> = rows.drain(..).map(|r| format!("{r:?}")).collect();
    out.sort();
    out
}

pub fn numbers_agree((ints, reals): Numbers) -> TestResult {
    done("numbers", check_numbers(&ints, &reals))
}

fn check_numbers(ints: &[usize], reals: &[usize]) -> Result<(), String> {
    let mut db = db();
    db.run(
        ".rel i(id: int, n: int) key id .rel r(id: int, x: real) key id
         total(sum(X), count(X), min(X), max(X)) :- r(_, X).",
    )
    .unwrap();
    let ints: Vec<i64> = ints.iter().map(|i| INTS[*i]).collect();
    let reals: Vec<f64> = reals.iter().map(|i| REALS[*i]).collect();
    let row = |i: usize, v: Value| vec![Value::Int(i as i64), v];
    db.insert(
        "i",
        ints.iter().enumerate().map(|(i, n)| row(i, Value::Int(*n))),
    )
    .unwrap();
    db.insert(
        "r",
        reals
            .iter()
            .enumerate()
            .map(|(i, x)| row(i, Value::Real(*x))),
    )
    .unwrap();
    let pairs = || {
        let ints = ints.iter().enumerate();
        ints.flat_map(|a| reals.iter().enumerate().map(move |b| (a, b)))
    };
    // `=` between the two types is refused.
    for (op, holds) in [
        ("<", [true, false, false]),
        ("<=", [true, true, false]),
        ("!=", [true, false, true]),
        (">=", [false, true, true]),
    ] {
        let found = ask(&mut db, &format!("?- i(I, N), r(J, X), N {op} X."))?;
        let want: Rows = pairs()
            .filter(|((_, n), (_, x))| holds[(compare(**n, **x) as i8 + 1) as usize])
            .map(|((i, n), (j, x))| {
                let id = |i: usize| Value::Int(i as i64);
                vec![id(i), Value::Int(*n), id(j), Value::Real(*x)]
            })
            .collect();
        if sorted(found.clone()) != sorted(want.clone()) {
            return Err(format!("N {op} X: {found:?} but {want:?}"));
        }
    }
    for (op, f) in [
        ("+", (|a, b| a + b) as fn(f64, f64) -> f64),
        ("-", |a, b| a - b),
        ("*", |a, b| a * b),
    ] {
        let found = ask(&mut db, &format!("?- i(I, N), r(J, X), Y = N {op} X."));
        let want: Vec<f64> = pairs().map(|((_, n), (_, x))| f(*n as f64, *x)).collect();
        // Too large even for a real.
        if want.iter().any(|w| !w.is_finite()) {
            continue;
        }
        let mut found: Vec<String> = found?.iter().map(|r| format!("{:?}", r[4])).collect();
        let mut want: Vec<String> = want
            .iter()
            .map(|w| format!("{:?}", Value::Real(*w)))
            .collect();
        // Minus zero is zero.
        for v in found.iter_mut().chain(&mut want) {
            *v = v.replace("(-0.0)", "(0.0)");
        }
        found.sort();
        want.sort();
        if found != want {
            return Err(format!("N {op} X: {found:?} but {want:?}"));
        }
    }
    let found = ask(&mut db, "?- total(S, C, A, B).")?;
    let of = |v: &Value| match v {
        Value::Real(r) => *r,
        Value::Int(i) => *i as f64,
        _ => f64::NAN,
    };
    let sum: f64 = reals.iter().sum();
    let size: f64 = reals.iter().map(|r| r.abs()).sum();
    let different: BTreeSet<u64> = reals.iter().map(|r| r.to_bits()).collect();
    let least = reals.iter().copied().fold(f64::INFINITY, f64::min);
    let most = reals.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let row = &found[0];
    // The order isn't fixed, so the last digits aren't either.
    let near = (of(&row[0]) - sum).abs() <= size * 1e-14;
    if !near
        || row[1] != Value::Int(different.len() as i64)
        || (of(&row[2]), of(&row[3])) != (least, most)
    {
        return Err(format!(
            "{row:?} but {sum} {} {least} {most}",
            different.len()
        ));
    }
    let found = ask(&mut db, "?- r(J, X) order by X, J.")?;
    let mut want: Vec<(f64, usize)> = reals
        .iter()
        .copied()
        .enumerate()
        .map(|(i, x)| (x, i))
        .collect();
    want.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let ids: Vec<Value> = want.iter().map(|w| Value::Int(w.1 as i64)).collect();
    if found.iter().map(|r| r[0].clone()).collect::<Vec<_>>() != ids {
        return Err(format!("order by X: {found:?}"));
    }
    Ok(())
}

// ---------------------------------------------------------------- endless rules

/// Start, what each rule does to a number, and the limits if any.
#[derive(Clone, Debug)]
pub struct Endless {
    start: i64,
    /// `X * a + b`
    rules: Vec<(i64, i64)>,
    limit: Option<i64>,
}

pub fn endless(g: &mut Source) -> Endless {
    let n = g.int(1usize..=3);
    Endless {
        start: g.int(-3i64..=3),
        rules: (0..n)
            .map(|_| (g.int(-1i64..=2), g.int(-3i64..=3)))
            .collect(),
        limit: g.bool_with(0.6).then(|| g.int(0i64..=40)),
    }
}

pub fn less_endless(
    c: &Endless,
    visit: &mut dyn FnMut(Endless) -> ControlFlow<()>,
) -> ControlFlow<()> {
    for rules in fewer(&c.rules).filter(|r| !r.is_empty()) {
        visit(Endless { rules, ..c.clone() })?;
    }
    if c.start != 0 {
        visit(Endless {
            start: 0,
            ..c.clone()
        })?;
    }
    if let Some(l) = c.limit.filter(|l| *l > 0) {
        visit(Endless {
            limit: Some(l / 2),
            ..c.clone()
        })?;
    }
    ControlFlow::Continue(())
}

/// Few, since rules that double can double the rows as well.
const ROUNDS: usize = 10;

pub fn endless_ends(c: Endless) -> TestResult {
    done("endless", check_endless(&c))
}

fn check_endless(c: &Endless) -> Result<(), String> {
    let mut db = db();
    db.set_max_rounds(ROUNDS);
    let mut src = format!(".rel s(n: int) s({}). n(X) :- s(X).\n", c.start);
    for (a, b) in &c.rules {
        src += &format!("n(Y) :- n(X), Y = X * {a} + {b}");
        if let Some(l) = c.limit {
            src += &format!(", Y < {l}, Y > -{l}");
        }
        src += ".\n";
    }
    db.run(&src).map_err(|e| format!("{src}{e}"))?;
    let (mut all, mut new) = (BTreeSet::from([c.start]), vec![c.start]);
    let mut rounds = 0;
    while !new.is_empty() && rounds <= ROUNDS + 1 {
        rounds += 1;
        let next = new
            .iter()
            .flat_map(|x| c.rules.iter().map(move |(a, b)| x * a + b));
        let next: Vec<i64> = next
            .filter(|y| c.limit.is_none_or(|l| *y < l && *y > -l))
            .collect();
        new = next.into_iter().filter(|y| all.insert(*y)).collect();
    }
    let ends = new.is_empty();
    classify(!ends, "goes on for ever, or long");
    match ask(&mut db, "?- n(X).") {
        Ok(found) => {
            let want: Rows = all.iter().map(|n| vec![Value::Int(*n)]).collect();
            match ends && sorted(found.clone()) == sorted(want.clone()) {
                true => Ok(()),
                false => Err(format!("{src}{found:?} but {want:?}, in {rounds} rounds")),
            }
        }
        // The last round finds nothing new. Which one that is may differ by one.
        Err(e) if e.contains("may never end") && rounds + 1 >= ROUNDS => {
            // It is as it was, and other questions work.
            let s = ask(&mut db, "?- s(X).")?;
            match s == vec![vec![Value::Int(c.start)]] {
                true => Ok(()),
                false => Err(format!("{src}then s has {s:?}")),
            }
        }
        Err(e) => Err(format!("{src}{e}, but it ends after {rounds} rounds")),
    }
}

// ------------------------------------------------------- others alter the table

pub type Outside = Vec<(u8, i64, i64)>;

pub fn outside(g: &mut Source) -> Outside {
    let n = g.int(1usize..=12);
    (0..n)
        .map(|_| (g.int(0u8..=9), g.int(0i64..=5), g.int(0i64..=5)))
        .collect()
}

pub fn less_outside(
    c: &Outside,
    visit: &mut dyn FnMut(Outside) -> ControlFlow<()>,
) -> ControlFlow<()> {
    fewer(c).try_for_each(visit)
}

pub fn outside_agrees(c: Outside) -> TestResult {
    done("outside", check_outside(&c))
}

fn check_outside(steps: &Outside) -> Result<(), String> {
    let mut db = db();
    db.set_count_from(0);
    let sql = |db: &Db<TursoConn>, s: &str| {
        let done = db.conn().execute_batch(s);
        done.map_err(|e| format!("{s}: {e}"))
    };
    sql(
        &db,
        "CREATE TABLE t (id INTEGER PRIMARY KEY, k INTEGER NOT NULL)",
    )?;
    db.run(
        ".rel t(id: int, k: int) key id table \"t\" .rel u(k: int) key k
         u(1). u(3). u(4).
         n(K, count()) :- t(_, K). far(A, B) :- t(A, B). far(A, C) :- far(A, B), t(B, C).",
    )
    .unwrap();
    let mut both = db.prepare("?- t(I, K), u(K).").unwrap();
    let mut rows: BTreeMap<i64, i64> = BTreeMap::new();
    let mut more = 0;
    for (what, a, b) in steps {
        match what {
            0..=2 => {
                sql(
                    &db,
                    &format!("INSERT OR REPLACE INTO t (id, k) VALUES ({a}, {b})"),
                )?;
                rows.insert(*a, *b);
            }
            3 => {
                sql(&db, &format!("DELETE FROM t WHERE k = {b}"))?;
                rows.retain(|_, k| k != b);
            }
            4 => {
                more += 1;
                sql(&db, &format!("ALTER TABLE t ADD COLUMN more{more} TEXT"))?;
            }
            5 => {
                more += 1;
                sql(&db, &format!("CREATE INDEX i{more} ON t (k, id)"))?;
            }
            6 if more > 0 => {
                // The newest of either kind.
                let gone = sql(&db, &format!("DROP INDEX i{more}"));
                if gone.is_err() {
                    sql(&db, &format!("ALTER TABLE t DROP COLUMN more{more}"))?;
                }
                more -= 1;
            }
            7 => {
                // Written anew, with columns in another order.
                sql(
                    &db,
                    "CREATE TABLE new (k INTEGER NOT NULL, id INTEGER PRIMARY KEY);
                     INSERT INTO new SELECT k, id FROM t; DROP TABLE t;
                     ALTER TABLE new RENAME TO t",
                )?;
                more = 0;
            }
            _ => {
                let src = match rows.contains_key(a) {
                    true => format!("t[{a}].k := {b}."),
                    false => format!("t({a}, {b})."),
                };
                db.run(&src).map_err(|e| format!("{src}: {e}"))?;
                rows.insert(*a, *b);
            }
        }
        let pair = |a: i64, b: i64| vec![Value::Int(a), Value::Int(b)];
        let all: Rows = rows.iter().map(|(a, b)| pair(*a, *b)).collect();
        let joined = rows.iter().filter(|r| [1, 3, 4].contains(r.1));
        let joined: Rows = joined.map(|(a, b)| pair(*a, *b)).collect();
        let mut n: BTreeMap<i64, i64> = BTreeMap::new();
        rows.values().for_each(|k| *n.entry(*k).or_default() += 1);
        let mut far = BTreeSet::new();
        for a in rows.keys() {
            let mut at = *a;
            while let Some(b) = rows.get(&at).filter(|b| !far.contains(&(*a, **b))) {
                far.insert((*a, *b));
                at = *b;
            }
        }
        for (q, want) in [
            ("?- t(I, K).", all),
            ("?- n(K, N).", n.iter().map(|(a, b)| pair(*a, *b)).collect()),
            (
                "?- far(A, B).",
                far.iter().map(|(a, b)| pair(*a, *b)).collect(),
            ),
        ] {
            let found = ask(&mut db, q)?;
            if sorted(found.clone()) != sorted(want.clone()) {
                return Err(format!("{q} after {what}: {found:?} but {want:?}"));
            }
        }
        let found = db.run_prepared(&mut both, &[]).map_err(|e| e.to_string())?;
        if sorted(found[0].rows.clone()) != sorted(joined.clone()) {
            return Err(format!(
                "t, u after {what}: {:?} but {joined:?}",
                found[0].rows
            ));
        }
    }
    Ok(())
}

// ------------------------------------------------------------ changes on the side

/// Whether the tables are ours, delete along references, or replace rows with an equal
/// value, and the steps.
pub type Side = (u8, Vec<(u8, i64, i64)>);

const TRIGGERS: [&str; 7] = [
    "BEFORE INSERT ON a BEGIN UPDATE a SET v = v + 1 WHERE id = 1; END",
    "BEFORE DELETE ON a BEGIN DELETE FROM a WHERE id = old.id; END",
    "BEFORE INSERT ON b BEGIN DELETE FROM a WHERE v = new.id; END",
    "AFTER INSERT ON a BEGIN UPDATE a SET v = v + 1 WHERE id = 1; END",
    "AFTER DELETE ON b BEGIN DELETE FROM a WHERE v = old.id; END",
    "AFTER INSERT ON b BEGIN INSERT OR IGNORE INTO a VALUES (new.id + 10, 2, new.id); END",
    "AFTER UPDATE ON a BEGIN UPDATE b SET v = v + 1 WHERE id = new.id; END",
];

pub fn side(g: &mut Source) -> Side {
    let n = g.int(1usize..=10);
    let steps = (0..n)
        .map(|_| (g.int(0u8..=13), g.int(0i64..=6), g.int(0i64..=4)))
        .collect();
    (g.int(0u8..=3), steps)
}

pub fn less_side(c: &Side, visit: &mut dyn FnMut(Side) -> ControlFlow<()>) -> ControlFlow<()> {
    if c.0 > 0 {
        visit((c.0 - 1, c.1.clone()))?;
    }
    fewer(&c.1).try_for_each(|s| visit((c.0, s)))
}

pub fn side_agrees(c: Side) -> TestResult {
    done("side", check_side(&c))
}

fn check_side((kind, steps): &Side) -> Result<(), String> {
    let mut db = db();
    let sql = |db: &Db<TursoConn>, s: &str| {
        let done = db.conn().execute_batch(s);
        done.map_err(|e| format!("{s}: {e}"))
    };
    let v = match kind {
        1 => {
            "PRAGMA foreign_keys = ON; CREATE TABLE a (id INTEGER PRIMARY KEY, rowid INT, \
              v INT NOT NULL REFERENCES b(id) ON DELETE CASCADE)"
        }
        2 => {
            "CREATE TABLE a (id INTEGER PRIMARY KEY, rowid INT, v INT NOT NULL, \
              UNIQUE (v) ON CONFLICT REPLACE)"
        }
        _ => "CREATE TABLE a (id INTEGER PRIMARY KEY, rowid INT, v INT NOT NULL)",
    };
    let ours = *kind == 0;
    let (mut a, mut b, mut twin) = ("", "", "");
    if !ours {
        sql(
            &db,
            "CREATE TABLE b (id INTEGER PRIMARY KEY, v INT NOT NULL)",
        )?;
        sql(&db, v)?;
        (a, b) = (" table \"a\"", " table \"b\"");
        twin = ".rel twin(id: int, rowid: int, v: int) key id table \"A\"";
    }
    let more = if ours { " no history" } else { "" };
    let mut src = format!(
        ".rel a(id: int, rowid: int, v: int) key id{a}{more}
         .rel b(id: int, v: int) key id{b}{more} {twin}\n"
    );
    // Stored, and worked out each time.
    for p in ["", "new_"] {
        src += &format!(
            "{p}n(count(), sum(V)) :- a(_, _, V).
             {p}j(X, W) :- a(X, _, V), b(V, W).
             {p}none(X) :- b(X, _), not a(_, _, X).
             {p}far(X, Y) :- a(X, _, Y). {p}far(X, Z) :- {p}far(X, Y), a(Y, _, Z).\n"
        );
    }
    let asks = [("n", "X, Y"), ("j", "X, Y"), ("none", "X"), ("far", "X, Y")];
    for (name, _) in asks {
        src += &format!(".store {name}\n");
    }
    db.run(&src).map_err(|e| format!("{src}{e}"))?;
    db.run("b(0, 1). b(1, 2). b(2, 0). b(3, 9). a(0, 2, 1). a(1, 2, 2). a(2, 2, 3).")
        .map_err(|e| e.to_string())?;
    let same = |own: Rows, db: &mut Db<TursoConn>, q: &str, at: &str| {
        let want = ask(db, &format!("?- new_{q}."))?;
        match sorted(own.clone()) == sorted(want.clone()) {
            true => Ok(()),
            false => Err(format!("{q} {at}: {own:?} but {want:?}")),
        }
    };
    let (mut made, mut refused) = (0, false);
    for (i, (what, x, y)) in steps.iter().enumerate() {
        let put = |rel: &str, rest: &str| {
            // Whatever is there: one of them does nothing or is refused.
            format!(
                "-{rel}({x}, {}). {rel}({x}, {rest}).",
                rest.replace(|c: char| c.is_ascii_digit(), "_")
            )
        };
        let twin = if ours { "a" } else { "twin" };
        let src = match what {
            0..=2 => put("a", &format!("2, {y}")),
            3 if y % 2 == 0 => format!("a[{x}].v := {y}."),
            3 => format!("a[{x}].v := {y}."),
            4 if x % 2 == 0 => format!("A.v := A.v + 1 :- A: a, A.v > {y}."),
            4 => format!("a[I].v := V + 1 :- a(I, _, V), V > {y}."),
            5 => format!("-a(_, _, {y})."),
            6 => put("b", &y.to_string()),
            7 => format!("-b({x}, _)."),
            8 => put(twin, &format!("2, {y}")),
            9 if x % 2 == 0 => format!("{twin}[{x}].v := {y}."),
            9 => format!("{twin}[{x}].v := {y}."),
            10 => {
                made += 1;
                let t = TRIGGERS[*x as usize % TRIGGERS.len()];
                sql(&db, &format!("CREATE TRIGGER t{made} {t}"))?;
                continue;
            }
            // Rows that are there already.
            11 | 12 => {
                let rel = if *what == 11 { "a(X, R, V)" } else { "b(X, V)" };
                let rows = ask(&mut db, &format!("?- {rel}."))?;
                let name = &rel[..1];
                let one = |r: &Vec<Value>| {
                    let r: Vec<String> = r.iter().map(Value::to_string).collect();
                    format!("{name}({}).", r.join(", "))
                };
                rows.iter().take(1 + *x as usize % 2).map(one).collect()
            }
            _ => {
                let gone = db.begin().and_then(|mut tx| {
                    tx.run(&format!("-a({x}, _, _). -b({y}, _)."))?;
                    tx.rollback();
                    Ok(())
                });
                gone.map_err(|e| e.to_string())?;
                String::new()
            }
        };
        // In the same call, and in the next one.
        let (name, args) = asks[(i + *x as usize) % asks.len()];
        let q = format!("{name}({args})");
        match db.run(&format!("{src} ?- {q}.")) {
            Ok(mut own) => same(own.remove(0).rows, &mut db, &q, &format!("with {src}"))?,
            Err(e) => {
                let e = e.to_string();
                let known = [
                    "no row with this key",
                    "constraint",
                    "FOREIGN KEY",
                    "different value",
                    "a different row",
                ];
                refused = true;
                if !known.iter().any(|k| e.contains(k)) {
                    return Err(format!("{src}: {e}"));
                }
            }
        }
        for (name, args) in asks {
            let q = format!("{name}({args})");
            let own = ask(&mut db, &format!("?- {q}."))?;
            same(own, &mut db, &q, &format!("after {src}"))?;
        }
    }
    classify(made > 0, "with triggers");
    classify(refused, "refused");
    Ok(())
}

// -------------------------------------------------------------------- many rows

pub type Many = (u64, Vec<(u8, i64)>);

pub fn many(g: &mut Source) -> Many {
    let steps = g.int(1usize..=5);
    let seed = g.int(1u64..=1 << 40);
    let step = |g: &mut Source| (g.int(0u8..=4), g.int(0i64..=199));
    (seed, (0..steps).map(|_| step(g)).collect())
}

pub fn less_many(c: &Many, visit: &mut dyn FnMut(Many) -> ControlFlow<()>) -> ControlFlow<()> {
    fewer(&c.1).try_for_each(|s| visit((c.0, s)))
}

pub fn many_agree(c: Many) -> TestResult {
    done("many", check_many(&c))
}

type Sales = BTreeMap<i64, (i64, i64)>;

/// What the queries of `check_many` find: a sum and a count for each shop, and the
/// sales in cities with an even number.
fn summed(sales: &Sales) -> (Rows, Rows) {
    let mut sums: BTreeMap<i64, (i64, i64)> = BTreeMap::new();
    for (shop, n) in sales.values() {
        let s = sums.entry(*shop).or_default();
        *s = (s.0 + n, s.1 + 1);
    }
    let ints = |v: &[i64]| v.iter().copied().map(Value::Int).collect::<Vec<_>>();
    let sums = sums.iter().map(|(k, (s, n))| ints(&[*k, *s, *n]));
    let even = sales.iter().filter(|(_, (shop, _))| shop % 7 == 2);
    (
        sums.collect(),
        even.map(|(id, (shop, _))| ints(&[*id, *shop])).collect(),
    )
}

fn check_many((seed, steps): &Many) -> Result<(), String> {
    let mut x = *seed;
    let mut die = |n: i64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x % n as u64) as i64
    };
    let mut db = db();
    db.run(
        ".rel sale(id: int, shop: int, n: int) key id .rel shop(id: int, city: int) key id
         total(S, sum(N), count()) :- sale(_, S, N).
         .store total",
    )
    .unwrap();
    let ints = |v: &[i64]| v.iter().copied().map(Value::Int).collect::<Vec<_>>();
    let mut sales: Sales = (0..12_000).map(|i| (i, (die(200), die(1000)))).collect();
    let load = sales.iter().map(|(i, (s, n))| ints(&[*i, *s, *n]));
    db.insert("sale", load.collect::<Vec<_>>()).unwrap();
    db.insert("shop", (0..200).map(|s| ints(&[s, s % 7])))
        .unwrap();
    let mut past = vec![(db.log().unwrap().len(), sales.clone())];
    for (what, a) in std::iter::once(&(9, 0)).chain(steps) {
        let src = match what {
            0 => {
                sales.retain(|_, s| s.0 != *a);
                format!("-sale(shop: {a}).")
            }
            1 => {
                for (_, s) in sales.iter_mut().filter(|(i, _)| **i % 200 == *a) {
                    s.1 = 7;
                }
                format!("sale[I].n := 7 :- sale(id: I), J = I / 200, I = J * 200 + {a}.")
            }
            2 => {
                let id = 100_000 + past.len() as i64;
                sales.insert(id, (*a, 5));
                format!("sale({id}, {a}, 5).")
            }
            3 => {
                // Too many for the stored sums to follow.
                sales.retain(|i, _| *i % 3 != 0);
                "-sale(id: I) :- sale(id: I), J = I / 3, I = J * 3.".to_string()
            }
            4 => {
                let new = (0..3000).map(|i| (200_000 + i, (die(200), i)));
                let new: Vec<_> = new.filter(|n| !sales.contains_key(&n.0)).collect();
                sales.extend(new.iter().copied());
                let rows = new.iter().map(|(i, (s, n))| ints(&[*i, *s, *n]));
                db.insert("sale", rows.collect::<Vec<_>>())
                    .map_err(|e| e.to_string())?;
                String::new()
            }
            _ => String::new(),
        };
        db.run(&src).map_err(|e| format!("{src}: {e}"))?;
        let log = db.log().unwrap().len();
        if past.last().is_some_and(|p| p.0 != log) {
            past.push((log, sales.clone()));
        }
        let (sums, even) = summed(&sales);
        // Twice more, for indexes that are made on the way.
        for _ in 0..3 {
            for (q, want) in [
                ("?- total(S, N, C).", &sums),
                ("?- shop(S, 2), sale(I, S, _).", &even),
            ] {
                let mut found = ask(&mut db, q)?;
                if q.contains("shop(") {
                    found.iter_mut().for_each(|r| r.reverse());
                }
                if sorted(found) != sorted(want.clone()) {
                    return Err(format!("{q} after {what} {a}"));
                }
            }
        }
    }
    for (at, sales) in &past {
        let (sums, even) = summed(sales);
        let found = ask(&mut db, &format!("?- total(S, N, C) as of {at}."))?;
        let mut joined = ask(
            &mut db,
            &format!("?- shop(S, 2), sale(I, S, _) as of {at}."),
        )?;
        joined.iter_mut().for_each(|r| r.reverse());
        if sorted(found) != sorted(sums) || sorted(joined) != sorted(even) {
            return Err(format!("as of {at}"));
        }
    }
    classify(past.len() > 2, "has several earlier states");
    Ok(())
}

// --------------------------------------------------------------------- spreading

/// Values that are passed on, perhaps with something added, are settled in
/// memory once there are many. One more rule that adds nothing keeps that from
/// happening, so both ways must give the same.
#[derive(Clone, Debug)]
pub struct Spreads {
    max: bool,
    text: bool,
    both_ways: bool,
    stored: bool,
    /// With where the way starts as another column.
    from: bool,
    /// Whether links add something, and as what.
    adds: Option<bool>,
    limit: Option<i64>,
    /// After how many rows it changes over.
    after: i64,
    links: Vec<(i64, i64, i64)>,
    starts: Vec<(i64, i64)>,
    /// Links and starts that are added afterwards.
    later: Vec<(bool, i64, i64, i64)>,
}

pub fn spreads(g: &mut Source) -> Spreads {
    let (links, starts, later) = (g.int(0usize..=18), g.int(0usize..=6), g.int(0usize..=3));
    // Some below zero in a few cases, so that it can't change over, but may end.
    let least = if g.bool_with(0.1) { -1 } else { 0 };
    Spreads {
        max: g.bool(),
        text: g.bool(),
        both_ways: g.bool(),
        stored: g.bool_with(0.3),
        from: g.bool(),
        adds: g.bool_with(0.7).then(|| g.bool()),
        limit: g.bool().then(|| g.int(0i64..=9)),
        after: *g.pick(&[0, 0, 2, 5]),
        links: (0..links)
            .map(|_| (g.int(0i64..=9), g.int(0i64..=9), g.int(least..=5)))
            .collect(),
        starts: (0..starts)
            .map(|_| (g.int(0i64..=9), g.int(-3i64..=3)))
            .collect(),
        later: (0..later)
            .map(|_| (g.bool(), g.int(0i64..=9), g.int(0i64..=9), g.int(0i64..=5)))
            .collect(),
    }
}

pub fn less_spreads(
    c: &Spreads,
    visit: &mut dyn FnMut(Spreads) -> ControlFlow<()>,
) -> ControlFlow<()> {
    for links in fewer(&c.links) {
        visit(Spreads { links, ..c.clone() })?;
    }
    for starts in fewer(&c.starts) {
        visit(Spreads {
            starts,
            ..c.clone()
        })?;
    }
    for later in fewer(&c.later) {
        visit(Spreads { later, ..c.clone() })?;
    }
    for plainer in [
        Spreads {
            limit: None,
            ..c.clone()
        },
        Spreads {
            from: false,
            ..c.clone()
        },
        Spreads {
            both_ways: false,
            ..c.clone()
        },
        Spreads {
            stored: false,
            ..c.clone()
        },
        Spreads {
            text: false,
            ..c.clone()
        },
    ] {
        if format!("{plainer:?}") != format!("{c:?}") {
            visit(plainer)?;
        }
    }
    ControlFlow::Continue(())
}

pub fn spreads_agree(c: Spreads) -> TestResult {
    done("spreads", check_spreads(&c))
}

fn check_spreads(c: &Spreads) -> Result<(), String> {
    let mut db = db();
    db.set_spread_from(c.after);
    db.set_max_rounds(40);
    let how = if c.max { "max" } else { "min" };
    let key = |k: i64| {
        if c.text {
            format!("k{k}")
        } else {
            k.to_string()
        }
    };
    let ty = if c.text { "text" } else { "int" };
    let real = c.adds == Some(true);
    // Reals that have to be rounded.
    let num = |n: i64| match real {
        true => format!("{:?}", n as f64 / 10.0),
        false => n.to_string(),
    };
    let vt = if real { "real" } else { "int" };
    let mut src = format!(".rel link(a: {ty}, b: {ty}, w: {vt}) .rel start(k: {ty}, v: {vt})\n");
    let (sign, less, far) = if c.max { ("-", ">", -1) } else { ("+", "<", 1) };
    let next = if c.adds.is_some() {
        format!("V {sign} W")
    } else {
        "V".into()
    };
    let limit = match c.limit {
        Some(l) if c.adds.is_some() => format!(", {next} {less} {}", num(l * far)),
        _ => String::new(),
    };
    let (f, fk, fs) = if c.from {
        ("F, ", format!("f: {ty}, "), "K, ")
    } else {
        ("", String::new(), "")
    };
    let keys = if c.from { "f, k" } else { "k" };
    for r in ["quick", "loop"] {
        src += &format!(
            ".rel {r}({fk}k: {ty}, v: {vt}) key {keys} merge {how}(v)
             {r}({fs}K, V) :- start(K, V).
             {r}({f}B, {next}) :- {r}({f}A, V), link(A, B, W){limit}.\n"
        );
        if c.both_ways {
            src += &format!("{r}({f}A, {next}) :- {r}({f}B, V), link(A, B, W), A != B{limit}.\n");
        }
    }
    src += &format!("loop({f}K, V) :- loop({f}K, V), loop({f}K, _).\n");
    if c.stored {
        src += ".store quick\n";
    }
    let link = |a, b, w| format!("link({}, {}, {}).\n", key(a), key(b), num(w));
    let start = |k, v| format!("start({}, {}).\n", key(k), num(v));
    c.links
        .iter()
        .for_each(|(a, b, w)| src += &link(*a, *b, *w));
    c.starts.iter().for_each(|(k, v)| src += &start(*k, *v));
    let later = c.later.iter().map(|(is_link, a, b, w)| match is_link {
        true => link(*a, *b, *w),
        false => start(*a, *b),
    });
    for src in std::iter::once(src).chain(later) {
        db.run(&src).map_err(|e| format!("{src}{e}"))?;
        let (one, six) = (key(1), key(6));
        let asked = match c.from {
            true => vec![
                "(F, K, V)".to_string(),
                format!("({one}, K, V)"),
                format!("(F, {one}, V)"),
                format!("({one}, {six}, V)"),
            ],
            false => vec!["(K, V)".to_string(), format!("({one}, V)")],
        };
        for args in asked {
            let found = |db: &mut Db<TursoConn>, r: &str| {
                let rows = ask(db, &format!("?- {r}{args}."));
                rows.map(sorted).map_err(|e| {
                    // It names the relation.
                    let ends = e.contains("may never end");
                    if ends {
                        "endless".to_string()
                    } else {
                        e
                    }
                })
            };
            let quick = found(&mut db, "quick");
            let slow = found(&mut db, "loop");
            classify(quick.is_err(), "endless");
            classify(
                quick.as_ref().is_ok_and(|q| q.len() > 3),
                "reaches several keys",
            );
            // The rules differ, so they may start from different ends, and only one
            // of them come to a way that gets better for ever.
            let endless = |r: &Result<_, String>| matches!(r, Err(e) if e == "endless");
            let better = c.links.iter().any(|l| l.2 < 0);
            if better && (endless(&quick) || endless(&slow)) {
                continue;
            }
            if quick != slow {
                return Err(format!(
                    "{src}{args}: {quick:?} but the loop finds {slow:?}"
                ));
            }
        }
    }
    Ok(())
}

// ------------------------------------------------------------- two connections

/// Which of the two, what, and with which numbers.
pub type Shared = Vec<(bool, u8, i64, i64)>;

pub fn shared(g: &mut Source) -> Shared {
    let n = g.int(1usize..=14);
    (0..n)
        .map(|_| (g.bool(), g.int(0u8..=17), g.int(0i64..=4), g.int(0i64..=4)))
        .collect()
}

pub fn less_shared(
    c: &Shared,
    visit: &mut dyn FnMut(Shared) -> ControlFlow<()>,
) -> ControlFlow<()> {
    fewer(c).try_for_each(visit)
}

pub fn shared_agree(c: Shared, path: &str) -> TestResult {
    done("shared", check_shared(&c, path))
}

const ASKED: [&str; 7] = [
    "t(I, K)",
    "far(A, B)",
    "n(K, C)",
    "far(1, B)",
    "u(id: I, w: _b), match(_b, \"red\")",
    "more(X)",
    "t(I, K) as of 1",
];

/// Someone writes with SQL, and may do something to the triggers.
fn stranger(conn: &TursoConn, a: i64, b: i64) -> Result<(), String> {
    let run = |sql: &str| conn.execute_batch(sql).map_err(|e| format!("{sql}: {e:?}"));
    if a == 3 {
        run("DROP TRIGGER IF EXISTS _dl_seal_update_t")?;
    }
    match a {
        0 => run(&format!("DELETE FROM t WHERE k = {b}")),
        1 => run(&format!("INSERT OR REPLACE INTO t (id, k) VALUES ({b}, 1)")),
        // As many rows as before.
        2 | 3 => run(&format!("UPDATE t SET k = (k + {b}) % 5")),
        _ => run(&format!("UPDATE u SET w = 'hen {b}' WHERE id = {b}")),
    }
}

fn check_shared(steps: &Shared, path: &str) -> Result<(), String> {
    let open = |conn: &TursoConn| Db::open(conn.reconnect().unwrap()).map_err(|e| e.to_string());
    let mut conn = TursoConn::open(path).unwrap();
    let mut dbs = [open(&conn)?, open(&conn)?];
    dbs[0]
        .run(
            ".rel t(id: int, k: int) key id .rel u(id: int, w: text) key id search w
             t(0, 0). u(0, \"red\").
             far(A, B) :- t(A, B). far(A, C) :- far(A, B), t(B, C).
             n(K, count()) :- t(_, K). .store far .store n",
        )
        .map_err(|e| e.to_string())?;
    let last = |r: mentat_datalog::Result<Vec<mentat_datalog::Answer>>| match r {
        Ok(a) => Ok(a.last().map(|a| sorted(a.rows.clone()))),
        Err(e) => Err(e.message),
    };
    let answer = |db: &mut Db<TursoConn>, q: &str| last(db.run(q));
    for (second, what, a, b) in steps {
        let src = match what {
            0..=2 => format!("-t({a}, _). t({a}, {b})."),
            3 => format!("-t(_, {b})."),
            4 => format!("-u({a}, _). u({a}, \"red hen {b}\")."),
            5 => format!("-u({a}, _)."),
            6 => format!("more(X) :- t(X, {b})."),
            7 => ".store more".into(),
            8 => ".store far".into(),
            9 => format!(".change t(id: int, k: int, x{b}: int?) key id"),
            10 => ".change t(id: int, k: int) key id".into(),
            11..=13 => format!("?- {}.", ASKED[(a + b) as usize % ASKED.len()]),
            14 => {
                // Someone else, while nobody has it open.
                drop(dbs);
                drop(conn);
                conn = TursoConn::open(path).unwrap();
                stranger(&conn, *a, *b)?;
                drop(conn);
                conn = TursoConn::open(path).unwrap();
                dbs = [open(&conn)?, open(&conn)?];
                "?- t(I, K).".into()
            }
            15 => {
                // While we have it open.
                stranger(&conn, *a, *b)?;
                "?- t(I, K).".into()
            }
            16 => {
                // In the middle of a transaction, which may be undone.
                let db = &mut dbs[usize::from(*second)];
                if b % 3 == 1 {
                    // Written anew, so without triggers and stored results.
                    let past = [" no history drop history", ""][*a as usize % 2];
                    let _ = db.run(&format!(".change t(id: int, k: int) key id{past}"));
                }
                let mut tx = db.begin().unwrap();
                let _ = tx.run(&format!("-t({a}, _). ?- far(A, B), n(K, C)."));
                stranger(tx.conn(), *a, *b)?;
                // Or the SQL is the last thing in it.
                if b % 3 != 1 {
                    if b % 2 == 0 {
                        // Undone, as the key is there twice.
                        let _ = tx.run("t(7, 7). ?- n(K, C). t(7, 8).");
                    }
                    let n = last(tx.run("?- n(K, C)."));
                    let same = last(tx.run("m(K, count()) :- t(_, K). ?- m(K, C)."));
                    if n != same {
                        return Err(format!("in a transaction: {n:?} but {same:?}"));
                    }
                }
                match b % 2 {
                    0 => drop(tx),
                    _ => drop(tx.commit().map_err(|e| e.to_string())?),
                }
                "?- t(I, K).".into()
            }
            // Many rows, for which the triggers go away for a while.
            _ => {
                let rows = (100..1200).map(|i| vec![Value::Int(i), Value::Int(100 + b)]);
                let db = &mut dbs[usize::from(*second)];
                let _ = db.insert("t", rows);
                "-t(_, K) :- K >= 100.".into()
            }
        };
        // `t` may have three columns now, or there may be no `more`: any of them
        // would refuse the same.
        let at = usize::from(*second);
        let one = answer(&mut dbs[at], &src);
        classify(one.is_err(), "refused");
        for q in ASKED.iter().skip((*a as usize) % 2).step_by(2) {
            let q = format!("?- {q}.");
            // Whoever answers first repairs what is stored for the other.
            let early = ((a + b) % 2 == 1).then(|| answer(&mut dbs[at], &q));
            let other = answer(&mut dbs[1 - at], &q);
            let same = early.unwrap_or_else(|| answer(&mut dbs[at], &q));
            let new = answer(&mut open(&conn)?, &q);
            if other != new || same != new {
                return Err(format!(
                    "{q} after {src} ({one:?}): {new:?} but {same:?}, and the other {other:?}"
                ));
            }
        }
    }
    Ok(())
}

// -------------------------------------------------- references again and again

/// What, with whom, and whose boss they get.
pub type Bosses = Vec<(u8, i64, i64)>;

pub fn bosses(g: &mut Source) -> Bosses {
    let n = g.int(1usize..=16);
    (0..n)
        .map(|_| (g.int(0u8..=6), g.int(0i64..=6), g.int(0i64..=7)))
        .collect()
}

pub fn less_bosses(
    c: &Bosses,
    visit: &mut dyn FnMut(Bosses) -> ControlFlow<()>,
) -> ControlFlow<()> {
    fewer(c).try_for_each(visit)
}

pub fn bosses_agree(c: Bosses) -> TestResult {
    done("bosses", check_bosses(&c))
}

type People = BTreeMap<i64, Option<i64>>;

fn check_bosses(steps: &Bosses) -> Result<(), String> {
    let mut db = db();
    db.set_count_from(0);
    db.run(".rel person(id: int, boss: person?) key id unchecked person(0, null).")
        .unwrap();
    let mut now = People::from([(0, None)]);
    let mut past = vec![now.clone()];
    for (what, a, b) in steps {
        // Seven is nobody, but may be a boss.
        let boss = (*what > 0).then_some(*b);
        let src = match what {
            0..=4 => {
                let shown = boss.map_or("null".to_string(), |b| b.to_string());
                match now.insert(*a, boss) {
                    None => format!("person({a}, {shown})."),
                    Some(_) => format!("person[{a}].boss := {shown}."),
                }
            }
            _ => {
                now.remove(a);
                format!("-person({a}, _).")
            }
        };
        db.run(&src).map_err(|e| format!("{src}: {e}"))?;
        let last = db.log().unwrap().len();
        past.resize(last, now.clone());
    }
    let keys: Vec<Value> = (0..=7).map(Value::Int).collect();
    let mut circle = false;
    let states = past
        .iter()
        .enumerate()
        .map(|(i, p)| (format!(" as of {}", i + 1), p));
    for (then, people) in states.chain([(String::new(), &now)]) {
        let pattern = format!("person(boss+(id, boss), person.boss+(id)){then}");
        let found = db
            .pull(&pattern, &keys)
            .map_err(|e| format!("{pattern}: {e}"))?;
        for (id, found) in (0..=7).zip(found) {
            let ids = |name: &str| {
                let rows = found.as_ref().map(|r| r.rows(name).to_vec());
                rows.map(|r| r.iter().map(|r| r.value("id").cloned()).collect::<Vec<_>>())
            };
            let int = |v: &Vec<i64>| v.iter().map(|i| Some(Value::Int(*i))).collect::<Vec<_>>();
            let mut up = Vec::new();
            let mut at = people.get(&id).copied().flatten();
            while let Some(b) = at.filter(|b| people.contains_key(b) && !up.contains(b)) {
                up.push(b);
                at = people[&b];
            }
            circle |= up.contains(&id);
            let mut down: Vec<i64> = Vec::new();
            let mut open = vec![id];
            while !open.is_empty() {
                let mut next = Vec::new();
                for o in open {
                    for (p, _) in people.iter().filter(|p| *p.1 == Some(o)) {
                        if !down.contains(p) {
                            down.push(*p);
                            next.push(*p);
                        }
                    }
                }
                open = next;
            }
            let there = people.contains_key(&id);
            let want = (there.then(|| int(&up)), there.then(|| int(&down)));
            let got = (ids("boss+"), ids("person.boss+"));
            if got != want {
                return Err(format!("{pattern} of {id}: {got:?} but {want:?}"));
            }
        }
    }
    classify(circle, "has a circle");
    Ok(())
}

// ----------------------------------------------- totals of everything, stored

/// What to do, with which row, which kind, and which value; and how it ends: every
/// seventh change begins a new transaction, and some are undone.
pub type Totals = Vec<(u8, i64, i64, u8)>;

pub fn totals(g: &mut Source) -> Totals {
    let n = g.int(1usize..=30);
    (0..n)
        .map(|_| {
            (
                g.int(0u8..=11),
                g.int(0i64..=6),
                g.int(0i64..=3),
                g.int(0u8..=9),
            )
        })
        .collect()
}

pub fn less_totals(
    c: &Totals,
    visit: &mut dyn FnMut(Totals) -> ControlFlow<()>,
) -> ControlFlow<()> {
    fewer(c).try_for_each(visit)
}

pub fn totals_agree(c: Totals) -> TestResult {
    done("totals", check_totals(&c))
}

/// The rules, and which of their results to store.
const TOTALS: [&str; 16] = [
    "a(count(), sum(V)) :- n(v: V)",
    "b(count()) :- n(id: _)",
    "c(sum(V)) :- n(v: V), V != 2",
    "d(min(V), max(V)) :- n(v: V)",
    "e(count(), sum(V * 3), max(K)) :- n(_, K, V), ok(K)",
    "f(count()) :- n(_, K, _), not ok(K)",
    "g(count(), min(K)) :- n(I, K, _), n(_, K, J), I != J",
    "h(count(V), max(V)) :- n(v: V)",
    "i(sum(X), min(X)) :- t(_, _, X)",
    "j(min(D), max(D), count()) :- t(_, D, _)",
    "k(min(S), max(S)) :- w(S)",
    "l(X, Y) :- a(X, Y), d(Y, _)",
    "m(count(), max(B)) :- to+(_, B)",
    "o(sum(C)) :- b(C)",
    "p(avg(V), count()) :- n(v: V)",
    "q(avg(X), max(K)) :- t(K, _, X)",
];

/// The stored sums of `n` are what its rows add up to.
fn exact(db: &mut Db<TursoConn>) -> Result<(), String> {
    let int = |v: &Value| match v {
        Value::Int(i) => i128::from(*i),
        _ => 0,
    };
    let rows = ask(db, "?- n(I, K, V).")?;
    let ok: Vec<Value> = ask(db, "?- ok(K).")?.concat();
    let sum = |rows: &mut dyn Iterator<Item = &Vec<Value>>| rows.map(|r| int(&r[2])).sum::<i128>();
    let all = sum(&mut rows.iter());
    let not = sum(&mut rows.iter().filter(|r| r[2] != Value::Int(2)));
    let some = 3 * sum(&mut rows.iter().filter(|r| ok.contains(&r[1])));
    for (q, want) in [
        ("?- a(_, S).", all),
        ("?- c(S).", not),
        ("?- e(_, S, _).", some),
    ] {
        // Refused, or of nothing.
        let Ok(found) = ask(db, q) else { continue };
        if let Some(row) = found.first() {
            if int(&row[0]) != want {
                return Err(format!("{q}: {row:?} instead of {want}"));
            }
        }
    }
    // Never too large, unlike a sum.
    let n = rows.len();
    let want = (n > 0).then(|| vec![Value::Real(all as f64 / n as f64), Value::Int(n as i64)]);
    let found = ask(db, "?- p(M, N).")?;
    if found.first() != want.as_ref() {
        return Err(format!("the average: {found:?} instead of {want:?}"));
    }
    Ok(())
}

fn check_totals(steps: &Totals) -> Result<(), String> {
    let decl = ".rel n(id: int, k: int, v: int?) key id .rel ok(k: int) key k
                .rel t(k: int, on: date, x: real) .rel w(s: text) .rel to(a: int, b: int)";
    let mut dbs = [db(), db()];
    let names: Vec<&str> = TOTALS.iter().map(|r| &r[..1]).collect();
    for (i, d) in dbs.iter_mut().enumerate() {
        let mut src = format!("{decl} {}. ", TOTALS.join(". "));
        if i == 0 {
            names.iter().for_each(|n| src += &format!(".store {n} "));
            src += ".store to+ ";
        }
        d.set_count_from(0);
        d.run(&src).map_err(|e| e.to_string())?;
    }
    let asks: Vec<String> = TOTALS
        .iter()
        .map(|r| {
            let args = r[2..r.find(") :-").unwrap_or(2)].split(", ").count();
            let args: Vec<String> = (0..args).map(|i| format!("X{i}")).collect();
            format!("?- {}({}).", &r[..1], args.join(", "))
        })
        .collect();
    let write = |(what, id, k, v): &(u8, i64, i64, u8)| {
        let int = match v {
            0 => "null".to_string(),
            1 => i64::MAX.to_string(),
            2 => (i64::MIN + 1).to_string(),
            v => (i64::from(*v) - 5).to_string(),
        };
        match what {
            0..=3 => format!("-n({id}, _, _). n({id}, {k}, {int})."),
            4 => format!("-n({id}, _, _)."),
            5 => format!("-n(_, {k}, _)."),
            6 => format!("ok({k})."),
            7 => format!("-ok({k})."),
            8 => format!("t({k}, date(\"2020-01-0{}\"), {v}.1).", id + 1),
            9 => format!("-t({k}, _, _). -w(\"x{v}\")."),
            10 => format!("w(\"x{v}\"). to({id}, {k})."),
            _ => format!("-to({id}, _)."),
        }
    };
    let before = dbs[0].store_counts().0;
    let mut large = false;
    for (n, part) in steps.chunks(3).enumerate() {
        let undone = part[0].3 == 9;
        for d in &mut dbs {
            let mut tx = d.begin().unwrap();
            for s in part {
                tx.run(&write(s)).map_err(|e| format!("{s:?}: {e}"))?;
                // Follows in the middle of a transaction.
                if s.2 == 0 {
                    let _ = tx.run(&asks[usize::from(s.3)]);
                }
            }
            if undone {
                tx.rollback();
            } else {
                tx.commit().map_err(|e| e.to_string())?;
            }
        }
        exact(&mut dbs[0])?;
        for ask in &asks {
            let [a, b] = &mut dbs;
            let same = |r: Result<Rows, String>| {
                r.map(|mut r| {
                    r.sort_by_key(|r| format!("{r:?}"));
                    // Reals may be added in another order.
                    let show = |v: &Value| match v {
                        Value::Real(x) => format!("{x:.6}"),
                        v => format!("{v:?}"),
                    };
                    r.iter()
                        .map(|r| r.iter().map(show).collect())
                        .collect::<Vec<Vec<_>>>()
                })
            };
            let (a, b) = (same(self::ask(a, ask)), same(self::ask(b, ask)));
            large |= b.is_err();
            // The database adds up one by one, and gives up if a part of the sum is too
            // large. A stored one may still be right, which `exact` looks at.
            if a.is_ok() && b.as_ref().is_err_and(|e| e.contains("too large")) {
                continue;
            }
            if a != b {
                return Err(format!("after {n}, {ask} stored: {a:?}, but {b:?}"));
            }
        }
    }
    classify(large, "too large");
    classify(dbs[0].store_counts().0 > before, "follows");
    Ok(())
}
