// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Relations with facts and rules, against the same written as two: `x` has facts
//! and rules in one database, and in the other its facts are in `f`, with one more
//! rule, `x(A, B) :- f(A, B).`

use std::ops::ControlFlow;

use ephyra::{classify, signature, Source, TestResult};
use mentat_datalog::{Db, Value};
use mentat_turso::TursoConn;

const RULES: [&str; 9] = [
    "x(A, B) :- x(B, A).",
    "x(A, C) :- x(A, B), x(B, C).",
    "x(A, C) :- x(A, B), y(B, C).",
    "x(A, C) :- y(A, B), x(B, C).",
    "x(A, B) :- y(A, B), not y(B, A).",
    "x(A, 7) :- y(A, _).",
    "x(A, A) :- z(A), y(A, B), A < B.",
    "x(A, B) :- w(A, B), A != 2.",
    "x(3, 1) :- z(1).",
];

/// Others that read it.
const MORE: &str = "
    z(A) :- y(A, _). w(B, A) :- x(A, B), B < 3.
    n(A, count(), max(B)) :- x(A, B).
    v(avg(B), A) :- x(A, B).
    no(A) :- y(A, _), not x(A, A).
    p(A, B) :- x+(A, B), y(B, _).";

const QUERIES: [&str; 13] = [
    "x(A, B)",
    "x(1, B)",
    "x(a: A, b: 2)",
    "x(A, A)",
    "x(1, 2)",
    "x+(1, B)",
    "x*(A, 2)",
    "n(A, N, M)",
    "no(A)",
    "p(A, B)",
    "x(A, B), not y(A, B), x(B, _) order by B desc, A limit 3",
    "x(A, B) order by B, A limit 2 offset 2",
    "v(M, A)",
];

const STORES: [&str; 6] = ["x", "n", "p", "no", "w", "v"];

#[derive(Clone, Debug)]
pub struct Case {
    rules: Vec<usize>,
    stores: Vec<usize>,
    /// What to do, and with which numbers.
    steps: Vec<[u8; 3]>,
    direct: bool,
}

pub fn case(g: &mut Source) -> Case {
    let mut some = |most: usize, of: usize| -> Vec<usize> {
        let n = g.int(0..=most);
        (0..n).map(|_| g.index(of)).collect()
    };
    let (rules, stores) = (some(4, RULES.len()), some(3, STORES.len()));
    let n = g.int(1usize..=7);
    let mut step = || [g.int(0u8..=11), g.int(0u8..=4), g.int(0u8..=4)];
    let steps = (0..n).map(|_| step()).collect();
    Case {
        rules,
        stores,
        steps,
        direct: g.bool_with(0.5),
    }
}

pub fn less(c: &Case, visit: &mut dyn FnMut(Case) -> ControlFlow<()>) -> ControlFlow<()> {
    for i in 0..c.steps.len() {
        let mut d = c.clone();
        d.steps.remove(i);
        visit(d)?;
    }
    for i in 0..c.rules.len() {
        let mut d = c.clone();
        d.rules.remove(i);
        visit(d)?;
    }
    for i in 0..c.stores.len() {
        let mut d = c.clone();
        d.stores.remove(i);
        visit(d)?;
    }
    for i in 0..c.steps.len() {
        for k in 0..3 {
            if c.steps[i][k] > 0 {
                let mut d = c.clone();
                d.steps[i][k] -= 1;
                visit(d)?;
            }
        }
    }
    ControlFlow::Continue(())
}

/// `x` where it stands for the facts.
fn change([what, a, b]: [u8; 3], x: &str) -> String {
    match what {
        0..=3 => format!("{x}({a}, {b})."),
        4..=6 => format!("y({a}, {b})."),
        7 => format!("delete {x}({a}, _)."),
        8 => format!("delete {x}({a}, {b}). {x}({b}, {a})."),
        9 => format!("delete y({a}, _)."),
        // What goes depends on what the rules give.
        10 => format!("delete {x}(A, B) :- x(B, A), A > {a}."),
        _ => format!("{x}({a}, {b}). y({b}, {a}). delete {x}({b}, _)."),
    }
}

/// The second has no names for the columns.
fn plain(q: &str) -> String {
    q.replace("a: ", "").replace("b: ", "")
}

fn rows(db: &mut Db<TursoConn>, q: &str) -> Result<Vec<Vec<Value>>, String> {
    let mut rows = match db.run(&format!("?- {q}.")) {
        Ok(mut a) => a.remove(0).rows,
        Err(e) => return Err(e.to_string()),
    };
    if !q.contains("order by") {
        rows.sort_by_key(|r| format!("{r:?}"));
    }
    Ok(rows)
}

fn ask(one: &mut Db<TursoConn>, two: &mut Db<TursoConn>, q: &str) -> Result<(), String> {
    let (a, b) = (rows(one, q)?, rows(two, &plain(q))?);
    match a == b {
        true => Ok(()),
        false => Err(format!("{q}: {a:?} but {b:?}")),
    }
}

fn follow(c: &Case) -> Result<(), String> {
    let mut dbs = Vec::new();
    for x in ["x", "f"] {
        let mut db = Db::open(TursoConn::open(":memory:").unwrap()).unwrap();
        if c.direct {
            db.set_count_from(0);
            db.set_spread_from(1);
        }
        let mut src = format!(".rel {x}(a: int, b: int) .rel y(a: int, b: int) {MORE}\n");
        if x == "f" {
            src += "x(A, B) :- f(A, B).\n";
        }
        c.rules
            .iter()
            .for_each(|r| src += &format!("{}\n", RULES[*r]));
        for s in &c.stores {
            src += &format!(".store {}\n", STORES[*s]);
        }
        let done = db.run(&src).map(|_| ());
        dbs.push((db, x, done));
    }
    let [(one, _, a), (two, _, b)] = &mut dbs[..] else {
        unreachable!()
    };
    // Such as `not` in a circle.
    classify(a.is_err(), "refused");
    if a.is_err() || b.is_err() {
        return match (a, b) {
            // Without rules it isn't a relation of its own to store.
            (Err(e), Ok(())) if e.message.contains("is stored already") => Ok(()),
            (Err(_), Err(_)) => Ok(()),
            (a, b) => Err(format!("one refuses the rules: {a:?} {b:?}")),
        };
    }
    // Half of the time, a second connection takes turns with the first, and after some
    // steps a new one takes its place.
    let second = |db: &Db<TursoConn>| {
        let mut new = Db::open(db.conn().reconnect().unwrap()).unwrap();
        if c.direct {
            new.set_count_from(0);
            new.set_spread_from(1);
        }
        new
    };
    let mut other = c.rules.len().is_multiple_of(2).then(|| second(one));
    classify(other.is_some(), "two connections");
    let mut last = 0;
    for (n, s) in c.steps.iter().enumerate() {
        if let Some(o) = &mut other {
            std::mem::swap(&mut *one, o);
            if n % 3 == 2 {
                *o = second(one);
            }
        }
        let mut done = Vec::new();
        for (db, x) in [(&mut *one, "x"), (&mut *two, "f")] {
            let src = change(*s, x);
            db.run(&src).map_err(|e| format!("{src}: {e}"))?;
            done.push((db.changed(), db.log().unwrap().len()));
        }
        if done[0] != done[1] {
            return Err(format!("{s:?} changes {done:?}"));
        }
        last = done[0].1;
        for q in QUERIES {
            ask(one, two, q)?;
        }
    }
    // Every earlier state. There may be none for a relation that had no rows.
    for at in 1..=last {
        // Another few for each.
        let some = QUERIES.iter().take(10).skip(at % 3).step_by(3);
        for q in some {
            let (a, b) = (
                format!("{q} as of {at}"),
                format!("{} as of {at}", plain(q)),
            );
            match (rows(one, &a), rows(two, &b)) {
                (Ok(a), Ok(b)) if a == b => classify(!a.is_empty(), "finds rows of the past"),
                (Err(a), Err(b)) if a.contains("history") && b.contains("history") => {}
                (a, b) => return Err(format!("{q} as of {at}: {a:?} but {b:?}")),
            }
        }
    }
    Ok(())
}

pub fn agrees(c: Case) -> TestResult {
    match follow(&c) {
        Ok(()) => TestResult::Pass,
        Err(m) => {
            signature("facts and rules");
            TestResult::fail(m)
        }
    }
}
