// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! `unique`, references and `{ … }` in declarations, against conditions over plain maps.
//!
//! What they mean: at the end of a transaction, no two rows have the same values in the columns
//! of a `unique`, where null is never the same; what a column refers to is there, if it has a
//! value; and each condition in braces is true for each row. A comparison without a value isn't
//! true, `not (…)` of that is, and `is null` always knows.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;

use ephyra::{classify, signature, Source};
use mentat_datalog::{ConstraintState, Db};
use mentat_turso_conn::TursoConn;

type Val = Option<i64>;

/// A number in a condition: a column of `t`, one with something done to it, or itself.
#[derive(Clone, Debug, PartialEq)]
enum E {
    Col(usize),
    Plus(usize, i64),
    /// Has no value for 0.
    Under(i64, usize),
    Const(i64),
}

#[derive(Clone, Debug, PartialEq)]
enum K {
    Null(usize),
    Cmp(&'static str, E, E),
    Not(Vec<K>),
    Or(Vec<Vec<K>>),
}

/// `t(id, x, y, r, s)`: r refers to `a`, and s to `t`.
type T = [Val; 4];
const COLS: [&str; 4] = ["x", "y", "r", "s"];

#[derive(Clone, Debug, Default, PartialEq)]
struct Facts {
    a: BTreeSet<i64>,
    t: BTreeMap<i64, T>,
    /// `p(t, q, a)`, a set of rows, whose columns may have other names. A rule may add those of
    /// `m`.
    p: BTreeSet<(i64, i64, i64)>,
    m: BTreeSet<(i64, i64, i64)>,
}

/// What `t` and `p` are declared with.
#[derive(Clone, Debug, Default, PartialEq)]
struct Decl {
    unique: Vec<Vec<usize>>,
    checks: Vec<Vec<K>>,
    unchecked: bool,
    /// Of `p`: its first column, its second, or both of the last ones.
    p_unique: Option<usize>,
    p_unchecked: bool,
    /// The names of its columns. They change nothing.
    names: Names,
}

type Names = [&'static str; 3];

/// The columns and what is in them.
type Unique = (&'static [usize], fn(&(i64, i64, i64)) -> (i64, i64));

const P_UNIQUE: [Unique; 3] = [
    (&[0], |r| (r.0, 0)),
    (&[1], |r| (r.1, 0)),
    (&[1, 2], |r| (r.1, r.2)),
];

/// Other names, such as those that somebody may make out of these.
const P_NAMES: [Names; 6] = [
    ["t", "q", "a"],
    ["c", "x", "c_2"],
    ["c_2", "x", "c"],
    ["c", "c_2", "c_2_2"],
    ["c_2", "c_3", "c_1"],
    ["value", "a0", "least"],
];

fn p_unique(names: &Names, u: usize) -> String {
    let cols: Vec<&str> = P_UNIQUE[u].0.iter().map(|c| names[*c]).collect();
    cols.join(", ")
}

#[derive(Clone, Debug, PartialEq)]
enum Act {
    PutA(i64),
    DropA(i64),
    /// In place of the one with this id.
    PutT(i64, T),
    DropT(i64),
    Set(i64, usize, Val),
    PutP(i64, i64, i64),
    DropP(i64),
    PutM(i64, i64, i64),
    DropM(i64),
}

#[derive(Clone, Debug, PartialEq)]
enum Step {
    /// A transaction with several programs, and whether to look at the constraints before the end.
    Write(Vec<Vec<Act>>, bool),
    Change(Decl),
}

#[derive(Clone, Debug)]
pub struct Case {
    decl: Decl,
    ruled: bool,
    /// Whether `best(a: a, q: int) key a merge min(q)` is checked, and whether it's of the rows in
    /// `m`, whose columns are numbers. Else it's of those in `p`, and then it can hold by itself.
    merged: (bool, bool),
    /// See `Db::set_twice`.
    twice: bool,
    steps: Vec<Step>,
}

// ---- Writing them down

fn number(e: &E) -> String {
    match e {
        E::Col(c) => COLS[*c].to_string(),
        E::Plus(c, n) => format!("{} + {n}", COLS[*c]),
        E::Under(n, c) => format!("{n} / {}", COLS[*c]),
        E::Const(n) => n.to_string(),
    }
}

fn show(all: &[K]) -> String {
    let one = |k: &K| match k {
        K::Null(c) => format!("{} is null", COLS[*c]),
        K::Cmp(op, a, b) => format!("{} {op} {}", number(a), number(b)),
        K::Not(all) => format!("not ({})", show(all)),
        K::Or(sides) => {
            let side = |s: &Vec<K>| match s.len() {
                1 => show(s),
                _ => format!("({})", show(s)),
            };
            let sides: Vec<String> = sides.iter().map(side).collect();
            format!("({})", sides.join(" or "))
        }
    };
    all.iter().map(one).collect::<Vec<_>>().join(", ")
}

fn list(cols: &[usize]) -> String {
    let cols: Vec<&str> = cols.iter().map(|c| COLS[*c]).collect();
    cols.join(", ")
}

impl Decl {
    fn text(&self, word: &str) -> String {
        // To change nothing is what no word would do.
        let on = if word == "change" { " checked" } else { "" };
        let mut t = format!(".{word} t(id: int, x: int?, y: int?, r: a?, s: t?) key id");
        for u in &self.unique {
            t += &format!(" unique {}", list(u));
        }
        for c in &self.checks {
            t += &format!(" {{ {} }}", show(c));
        }
        t += if self.unchecked { " unchecked" } else { on };
        let [a, b, c] = self.names;
        t += &format!("\n.{word} p({a}: t, {b}: int, {c}: a)");
        if let Some(u) = self.p_unique {
            t += &format!(" unique {}", p_unique(&self.names, u));
        }
        t + if self.p_unchecked { " unchecked" } else { on }
    }
}

fn act(a: &Act) -> String {
    let v = |v: &Val| v.map_or("null".to_string(), |n| n.to_string());
    match a {
        Act::PutA(n) => format!("a({n})."),
        Act::DropA(n) => format!("-a({n})."),
        Act::PutT(id, [x, y, r, s]) => {
            let all = [x, y, r, s].map(v);
            if (x.unwrap_or(1) + y.unwrap_or(1)) % 2 == 0 {
                let all = COLS.iter().zip(&all).map(|(c, v)| format!("{c}: {v}"));
                return format!("t[{id}] := ({}).", all.collect::<Vec<_>>().join(", "));
            }
            format!("-t(id: {id}). t({id}, {}).", all.join(", "))
        }
        Act::DropT(id) => format!("-t[{id}]."),
        // As a rule, it is no error if there is no such row.
        Act::Set(id, c, to) => {
            let (c, to) = (COLS[*c], v(to));
            match id % 2 {
                0 => format!("t[I].{c} := {to} :- t(id: I), I = {id}."),
                _ => format!("T.{c} := {to} :- T: t, T = {id}."),
            }
        }
        Act::PutP(t, q, a) => format!("p({t}, {q}, {a})."),
        Act::DropP(t) => format!("-p({t}, _, _)."),
        Act::PutM(t, q, a) => format!("m({t}, {q}, {a})."),
        Act::DropM(t) => format!("-m({t}, _, _)."),
    }
}

// ---- What they mean

fn value(e: &E, row: &T) -> Val {
    match e {
        E::Col(c) => row[*c],
        E::Plus(c, n) => row[*c].map(|v| v + n),
        E::Under(n, c) => row[*c].filter(|v| *v != 0).map(|v| n / v),
        E::Const(n) => Some(*n),
    }
}

fn holds(all: &[K], row: &T) -> bool {
    all.iter().all(|k| match k {
        K::Null(c) => row[*c].is_none(),
        K::Cmp(op, a, b) => match (value(a, row), value(b, row)) {
            (Some(a), Some(b)) => match *op {
                "=" => a == b,
                "!=" => a != b,
                "<" => a < b,
                "<=" => a <= b,
                ">" => a > b,
                _ => a >= b,
            },
            _ => false,
        },
        K::Not(all) => !holds(all, row),
        K::Or(sides) => sides.iter().any(|s| holds(s, row)),
    })
}

fn twice<X: Ord>(mut all: impl Iterator<Item = X>) -> bool {
    let mut seen = BTreeSet::new();
    all.any(|x| !seen.insert(x))
}

impl Facts {
    fn apply(&mut self, a: &Act) {
        match a {
            Act::PutA(n) => {
                self.a.insert(*n);
            }
            Act::DropA(n) => {
                self.a.remove(n);
            }
            Act::PutT(id, row) => {
                self.t.insert(*id, *row);
            }
            Act::DropT(id) => {
                self.t.remove(id);
            }
            Act::Set(id, c, to) => {
                if let Some(row) = self.t.get_mut(id) {
                    row[*c] = *to;
                }
            }
            Act::PutP(t, q, a) => {
                self.p.insert((*t, *q, *a));
            }
            Act::DropP(t) => self.p.retain(|r| r.0 != *t),
            Act::PutM(t, q, a) => {
                self.m.insert((*t, *q, *a));
            }
            Act::DropM(t) => self.m.retain(|r| r.0 != *t),
        }
    }

    /// The names of all constraints, and whether each is broken.
    fn state(&self, d: &Decl, ruled: bool, merged: (bool, bool)) -> BTreeMap<String, bool> {
        let mut out = BTreeMap::new();
        let t = || self.t.values();
        if !d.unchecked {
            let r = t().any(|r| r[2].is_some_and(|a| !self.a.contains(&a)));
            out.insert("`t.r` refers to `a`".to_string(), r);
            let s = t().any(|r| r[3].is_some_and(|t| !self.t.contains_key(&t)));
            out.insert("`t.s` refers to `t`".to_string(), s);
        }
        for u in &d.unique {
            let same = t().filter_map(|r| u.iter().map(|c| r[*c]).collect::<Option<Vec<_>>>());
            out.insert(format!("`t` has `unique {}`", list(u)), twice(same));
        }
        for c in &d.checks {
            let bad = t().any(|r| !holds(c, r));
            // Twice the same is one.
            *out.entry(format!("`t` has `{{ {} }}`", show(c)))
                .or_default() |= bad;
        }
        let more = self.m.iter().filter(|_| ruled);
        let p: BTreeSet<_> = self.p.iter().chain(more).copied().collect();
        if !d.p_unchecked {
            let t = p.iter().any(|r| !self.t.contains_key(&r.0));
            out.insert(format!("`p.{}` refers to `t`", d.names[0]), t);
            let a = p.iter().any(|r| !self.a.contains(&r.2));
            out.insert(format!("`p.{}` refers to `a`", d.names[2]), a);
        }
        if merged.0 {
            let from = if merged.1 { &self.m } else { &p };
            let a = from.iter().any(|r| !self.a.contains(&r.2));
            out.insert("`best.a` refers to `a`".to_string(), a);
        }
        if let Some(u) = d.p_unique {
            let (name, key) = (p_unique(&d.names, u), P_UNIQUE[u].1);
            out.insert(format!("`p` has `unique {name}`"), twice(p.iter().map(key)));
        }
        out
    }
}

// ---- Random ones

fn expr(g: &mut Source) -> E {
    // The ids can't be compared with numbers.
    let c = g.index(2);
    match g.int(0..10) {
        0..=5 => E::Col(c),
        6 => E::Plus(c, g.int(1..3)),
        7 => E::Under(4, c),
        _ => E::Const(g.int(0..4)),
    }
}

fn condition(g: &mut Source, depth: usize) -> K {
    match g.int(0..if depth == 0 { 6 } else { 10 }) {
        0 | 1 => K::Null(g.index(4)),
        2..=5 => {
            let op = ["=", "!=", "<", "<=", ">", ">="][g.index(6)];
            let (a, b) = (expr(g), expr(g));
            K::Cmp(op, a, b)
        }
        6 | 7 => K::Not(conditions(g, depth - 1)),
        _ => K::Or((0..2).map(|_| conditions(g, depth - 1)).collect()),
    }
}

fn conditions(g: &mut Source, depth: usize) -> Vec<K> {
    let n = if g.bool_with(0.7) { 1 } else { 2 };
    (0..n).map(|_| condition(g, depth)).collect()
}

fn decl(g: &mut Source) -> Decl {
    let all: [&[usize]; 6] = [&[0], &[1], &[0, 1], &[1, 2], &[3], &[0, 2, 3]];
    let mut unique: Vec<Vec<usize>> = Vec::new();
    for _ in 0..g.int(0usize..=2) {
        let u = all[g.index(all.len())].to_vec();
        if !unique.contains(&u) {
            unique.push(u);
        }
    }
    let mut checks: Vec<Vec<K>> = Vec::new();
    for _ in 0..g.int(0usize..=2) {
        // Mostly one that some rows fit.
        let mut c = conditions(g, 2);
        if g.bool_with(0.5) {
            let null = vec![K::Null(g.index(2))];
            c = vec![K::Or(vec![null, c])];
        }
        checks.push(c);
    }
    Decl {
        unique,
        checks,
        unchecked: g.bool_with(0.2),
        p_unique: g.bool_with(0.5).then(|| g.index(3)),
        p_unchecked: g.bool_with(0.2),
        names: P_NAMES[if g.bool_with(0.4) { 0 } else { g.index(6) }],
    }
}

fn one(g: &mut Source) -> Act {
    let mut small = || g.int(0..4i64);
    let (a, b, c) = (small(), small(), small());
    match g.int(0..16) {
        0..=2 => Act::PutA(a),
        3 => Act::DropA(a),
        4..=7 => {
            let mut v = |of: f64| g.bool_with(of).then(|| g.int(0..4i64));
            Act::PutT(a, [v(0.7), v(0.7), v(0.4), v(0.3)])
        }
        8 => Act::DropT(a),
        9 | 10 => {
            let to = g.bool_with(0.7).then_some(b);
            Act::Set(a, g.index(4), to)
        }
        11..=13 => Act::PutP(a, b, c),
        14 if g.bool() => Act::DropP(a),
        14 => Act::DropM(a),
        _ => Act::PutM(a, b, c),
    }
}

pub fn case(g: &mut Source) -> Case {
    let first = decl(g);
    let names = first.names;
    let step = |g: &mut Source| {
        if g.bool_with(0.15) {
            return Step::Change(Decl { names, ..decl(g) });
        }
        let runs = (0..g.int(1usize..=3))
            .map(|_| (0..g.int(1usize..=4)).map(|_| one(g)).collect())
            .collect();
        Step::Write(runs, g.bool_with(0.3))
    };
    let mut steps: Vec<Step> = (0..g.int(1usize..=8)).map(|_| step(g)).collect();
    if g.bool_with(0.7) {
        // Something to refer to.
        let a = (0..4).map(Act::PutA);
        let t = (0..4).map(|id| Act::PutT(id, [None; 4]));
        steps.insert(0, Step::Write(vec![a.chain(t).collect()], false));
    }
    Case {
        decl: first,
        ruled: g.bool_with(0.4),
        merged: (g.bool_with(0.7), g.bool_with(0.3)),
        twice: g.bool_with(0.5),
        steps,
    }
}

pub fn less(c: &Case, visit: &mut dyn FnMut(Case) -> ControlFlow<()>) -> ControlFlow<()> {
    fn fewer(d: &Decl, visit: &mut dyn FnMut(Decl) -> ControlFlow<()>) -> ControlFlow<()> {
        for i in 0..d.unique.len() {
            let mut d = d.clone();
            d.unique.remove(i);
            visit(d)?;
        }
        for i in 0..d.checks.len() {
            let mut e = d.clone();
            e.checks.remove(i);
            visit(e)?;
            let inner: Vec<Vec<K>> = match d.checks[i].as_slice() {
                [K::Not(all)] => vec![all.clone()],
                [K::Or(sides)] => sides.clone(),
                [_] => vec![],
                all => all.iter().map(|k| vec![k.clone()]).collect(),
            };
            for c in inner {
                let mut e = d.clone();
                e.checks[i] = c;
                visit(e)?;
            }
        }
        for flag in 0..3 {
            let mut e = d.clone();
            match flag {
                0 => e.unchecked = true,
                1 => e.p_unchecked = true,
                _ => e.p_unique = None,
            }
            if e != *d {
                visit(e)?;
            }
        }
        ControlFlow::Continue(())
    }
    for i in 0..c.steps.len() {
        let mut d = c.clone();
        d.steps.remove(i);
        visit(d)?;
        match &c.steps[i] {
            Step::Change(old) => fewer(old, &mut |new| {
                let mut d = c.clone();
                d.steps[i] = Step::Change(new);
                visit(d)
            })?,
            Step::Write(runs, look) => {
                for (r, acts) in runs.iter().enumerate() {
                    for n in 0..acts.len() {
                        let mut runs = runs.clone();
                        runs[r].remove(n);
                        runs.retain(|r| !r.is_empty());
                        let mut d = c.clone();
                        d.steps[i] = Step::Write(runs, *look);
                        visit(d)?;
                    }
                }
            }
        }
    }
    fewer(&c.decl, &mut |decl| visit(Case { decl, ..c.clone() }))?;
    let now = (c.ruled, c.twice, c.merged);
    for less in [
        (false, c.twice, c.merged),
        (c.ruled, false, c.merged),
        (c.ruled, c.twice, (false, c.merged.1)),
    ] {
        if less != now {
            let (ruled, twice, merged) = less;
            visit(Case {
                ruled,
                twice,
                merged,
                ..c.clone()
            })?;
        }
    }
    ControlFlow::Continue(())
}

// ---- Both

fn list_of(db: Vec<mentat_datalog::Constraint>) -> Result<BTreeMap<String, bool>, String> {
    let mut out = BTreeMap::new();
    for c in db {
        let broken = match c.state {
            ConstraintState::Holds => false,
            ConstraintState::Violated(_) => true,
            ConstraintState::Unknown(e) => return Err(format!("can't check: {} {e}", c.text)),
        };
        *out.entry(c.text).or_default() |= broken;
    }
    Ok(out)
}

fn rows(db: &mut Db<TursoConn>, q: &str) -> Result<BTreeSet<Vec<String>>, String> {
    let all = db.run(q).map_err(|e| format!("a question: {e}"))?;
    let rows = all[0].rows.iter();
    let row = |r: &Vec<_>| r.iter().map(ToString::to_string).collect();
    Ok(rows.map(row).collect())
}

fn same_rows(db: &mut Db<TursoConn>, now: &Facts, ruled: bool) -> Result<(), String> {
    let text = |all: &[i64]| all.iter().map(ToString::to_string).collect::<Vec<_>>();
    let more = now.m.iter().filter(|_| ruled);
    let p = now.p.iter().chain(more).map(|r| text(&[r.0, r.1, r.2]));
    if rows(db, "?- p(T, Q, A).")? != p.collect() {
        return Err("other rows in p".into());
    }
    if rows(db, "?- t(id: I).")? != now.t.keys().map(|id| text(&[*id])).collect() {
        return Err("other rows in t".into());
    }
    for (i, c) in COLS.iter().enumerate() {
        let want = now.t.iter().filter_map(|(id, r)| Some(text(&[*id, r[i]?])));
        if rows(db, &format!("?- t(id: I, {c}: C)."))? != want.collect() {
            return Err(format!("other values in {c}"));
        }
    }
    Ok(())
}

fn follow(c: &Case) -> Result<(), String> {
    let mut db = Db::open(TursoConn::open(":memory:").unwrap()).unwrap();
    db.set_twice(c.twice);
    let rule = if c.ruled {
        "p(T, Q, A) :- m(T, Q, A)."
    } else {
        ""
    };
    let start = format!(
        ".rel a(id: int) key id\n{}\n.rel m(t: int, q: int, a: int)\n{rule}
        .rel best(a: a, q: int) key a merge min(q){}\nbest(A, Q) :- {}(_, Q, A).",
        c.decl.text("rel"),
        if c.merged.0 { "" } else { " unchecked" },
        if c.merged.1 { "m" } else { "p" }
    );
    db.run(&start).map_err(|e| format!("declared: {e}"))?;
    let (mut now, mut decl) = (Facts::default(), c.decl.clone());
    for step in &c.steps {
        let (mut then, mut new) = (now.clone(), decl.clone());
        let done = match step {
            Step::Change(d) => {
                new = d.clone();
                classify(true, "a change of the declaration");
                db.run(&d.text("change")).map(|_| ())
            }
            Step::Write(runs, look) => {
                runs.iter().flatten().for_each(|a| then.apply(a));
                let mut tx = db.begin().map_err(|e| e.to_string())?;
                for r in runs {
                    let text: Vec<String> = r.iter().map(act).collect();
                    tx.run(&text.join(" "))
                        .map_err(|e| format!("a write: {e}"))?;
                }
                if *look {
                    let got = list_of(tx.violations(2).map_err(|e| e.to_string())?)?;
                    let mut want = then.state(&decl, c.ruled, c.merged);
                    // What is true for any row isn't there.
                    want.retain(|name, bad| *bad || !name.contains('{') || got.contains_key(name));
                    if got != want {
                        return Err(format!("the list: {got:?}, not {want:?}"));
                    }
                }
                tx.commit().map(|_| ())
            }
        };
        let state = then.state(&new, c.ruled, c.merged);
        let broken: Vec<&String> = state.iter().filter(|s| *s.1).map(|s| s.0).collect();
        match (done, broken.is_empty()) {
            (Ok(()), true) => (now, decl) = (then, new),
            (Ok(()), false) => return Err(format!("accepted, but broken: {broken:?}")),
            (Err(e), true) => return Err(format!("refused: {e}")),
            (Err(e), false) => {
                classify(true, "refused");
                let Some(v) = e.violated else {
                    return Err(format!("another error: {}", e.message));
                };
                if !broken.contains(&&v.constraint) {
                    return Err(format!("blames {}, not {broken:?}", v.constraint));
                }
            }
        }
        same_rows(&mut db, &now, c.ruled)?;
    }
    classify(
        !now.t.is_empty() && !now.p.is_empty(),
        "rows in both at the end",
    );
    Ok(())
}

pub fn agrees(c: Case) {
    if let Err(e) = follow(&c) {
        signature(e.split(':').next().unwrap_or_default().to_string());
        let steps = c.steps.iter().map(|s| match s {
            Step::Change(d) => d.text("change"),
            Step::Write(runs, _) => {
                let run = |r: &Vec<Act>| r.iter().map(act).collect::<Vec<_>>().join(" ");
                runs.iter().map(run).collect::<Vec<_>>().join("\n      ")
            }
        });
        let steps: Vec<String> = steps.collect();
        panic!(
            "{e}\n  {} ruled: {} merged: {:?} twice: {}\n  - {}",
            c.decl.text("rel"),
            c.ruled,
            c.merged,
            c.twice,
            steps.join("\n  - ")
        );
    }
}
