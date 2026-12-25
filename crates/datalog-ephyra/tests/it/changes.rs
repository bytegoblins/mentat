// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! `T.n := …`, `t[3] := (…)`, `-t[3]` and `-e(X, Y)`, against what they mean:
//!
//! - For each match of the conditions, everything on the right and in `[…]` is worked out from
//!   the state before the statement.
//! - Without a row to change, or without a value on the right, the statement is an error, and
//!   nothing changes. `null` on the right means none.
//! - So are two different values for one row.
//! - `t[3] := (…)` adds the row if there is none. `-t[3]` does nothing then.
//!
//! The statements of a run follow each other. Then a stored result, a constraint and the past
//! have to be right as well.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;

use ephyra::{classify, Source};
use mentat_datalog::Value;

use crate::conditions::{
    conditions, fewer, justified, makes_sense, names_in, open, put, row, scoped_with, show, term,
    thing, written, Arg, Env, Facts, Name, Names, With, World, C, E,
};

#[derive(Clone, Debug, PartialEq)]
enum Change {
    /// `T.n := …, T.up := …`, and nothing for `null`.
    Set(E, Vec<(Name, Option<E>)>),
    /// `t[3] := (n: …, up: …)`
    Put(E, [Option<E>; 2]),
    /// `-T`, or `-t[3]`
    Gone(E),
    /// `-e(X, Y)`
    Rows([E; 2]),
}

#[derive(Clone, Debug)]
pub struct Case {
    facts: Facts,
    /// In each run, one after the other.
    runs: Vec<Vec<(Change, Vec<C>)>>,
    pushdown: bool,
}

fn or_null(e: &Option<E>) -> String {
    e.as_ref().map_or("null".into(), E::show)
}

impl Change {
    fn show(&self) -> String {
        match self {
            Change::Set(of, cols) => {
                let of = of.show();
                let one = |(c, e): &(Name, Option<E>)| format!("{of}.{c} := {}", or_null(e));
                cols.iter().map(one).collect::<Vec<_>>().join(", ")
            }
            Change::Put(key, [n, up]) => {
                format!(
                    "t[{}] := (up: {}, n: {})",
                    key.show(),
                    or_null(up),
                    or_null(n)
                )
            }
            Change::Gone(e) => format!("-{}", e.show()),
            Change::Rows([a, b]) => format!("-e({}, {})", a.show(), b.show()),
        }
    }

    /// Those outside of its counts.
    fn names(&self) -> Names {
        let mut out = Names::new();
        let mut own = self.clone();
        scoped_with(&[], own.values());
        own.values().into_iter().for_each(|e| names_in(e, &mut out));
        out
    }

    fn values(&mut self) -> Vec<&mut E> {
        let mut all: Vec<&mut E> = Vec::new();
        match self {
            Change::Set(of, cols) => {
                all.push(of);
                all.extend(cols.iter_mut().filter_map(|c| c.1.as_mut()));
            }
            Change::Put(key, new) => {
                all.push(key);
                all.extend(new.iter_mut().flatten());
            }
            Change::Gone(e) => all.push(e),
            Change::Rows(both) => all.extend(both),
        }
        all
    }

    /// The conditions, with the row itself for `-e(X, Y)`.
    fn with(&self, body: &[C]) -> Vec<C> {
        let mut out = body.to_vec();
        if let Change::Rows(both) = self {
            out.push(C::Is("e", both.clone().map(Arg::Is).into()));
        }
        // Nothing has this name, but its names need a value.
        let values = self
            .clone()
            .values()
            .iter()
            .map(|e| Arg::Is((**e).clone()))
            .collect();
        out.push(C::No("", values));
        out
    }

    /// What is wrong, or what there is afterwards.
    fn apply(
        &self,
        facts: &Facts,
        body: &[C],
    ) -> Result<Result<Facts, BTreeSet<&'static str>>, TooLarge> {
        let world = World::new(facts);
        let mut own = self.clone();
        let body = scoped_with(body, own.values());
        let envs = world.solve(&own.with(&body), &own.names(), &Env::new());
        let mut wrong = BTreeSet::new();
        let mut new: BTreeMap<i128, Vec<(usize, Option<i128>)>> = BTreeMap::new();
        let mut out = facts.clone();
        let there = |id: i128| {
            let rows = facts.get("t").into_iter().flatten();
            rows.clone().any(|r| r[0].map(i128::from) == Some(id))
        };
        let mut value = |e: &Option<E>, env: &Env| match e {
            None => None,
            Some(e) => {
                let v = world.calc(e, env);
                if v.is_none() {
                    wrong.insert("has no value");
                }
                v
            }
        };
        let mut missing = false;
        let mut two = false;
        for env in &envs {
            let (id, cols) = match &own {
                Change::Set(of, cols) => {
                    let id = world.calc(of, env);
                    let place = |c: Name| if c == "n" { 1 } else { 2 };
                    let cols: Vec<_> = cols
                        .iter()
                        .map(|(c, e)| (place(c), value(e, env)))
                        .collect();
                    match id.filter(|id| there(*id)) {
                        Some(id) => (id, cols),
                        None => {
                            missing = true;
                            continue;
                        }
                    }
                }
                Change::Put(key, [n, up]) => {
                    let id = value(&Some(key.clone()), env);
                    let cols = vec![(1, value(n, env)), (2, value(up, env))];
                    let Some(id) = id else { continue };
                    (id, cols)
                }
                Change::Gone(e) => {
                    // `-t[3]` is about the 3, and there may be no such row.
                    let id = match e {
                        E::At(k) => world.calc(k, env),
                        e => world.calc(e, env),
                    };
                    if let Some(rows) = out.get_mut("t") {
                        rows.retain(|r| r[0].map(i128::from) != id);
                    }
                    continue;
                }
                Change::Rows([a, b]) => {
                    let row = [world.calc(a, env), world.calc(b, env)];
                    if let Some(rows) = out.get_mut("e") {
                        rows.retain(|r| r.iter().zip(&row).any(|(x, y)| x.map(i128::from) != *y));
                    }
                    continue;
                }
            };
            let old = new.insert(id, cols.clone());
            two |= old.is_some_and(|old| old != cols);
        }
        if missing {
            wrong.insert("there is no `");
            wrong.insert("has no row with this key");
        }
        if two {
            wrong.insert("two different values");
        }
        if world.too_large.get() {
            return Err(TooLarge);
        }
        if !wrong.is_empty() {
            return Ok(Err(wrong));
        }
        for (id, cols) in new {
            let id = i64::try_from(id).map_err(|_| TooLarge)?;
            let rows = facts.get("t").into_iter().flatten();
            let old = rows.clone().find(|r| r[0] == Some(id)).cloned();
            let mut r = old.unwrap_or(vec![Some(id), None, None]);
            for (i, v) in cols {
                r[i] = v.map(i64::try_from).transpose().map_err(|_| TooLarge)?;
            }
            put(&mut out, "t", r);
        }
        Ok(Ok(out))
    }
}

/// For an int, so we don't know what comes out.
struct TooLarge;

fn text((change, body): &(Change, Vec<C>)) -> String {
    match body.is_empty() {
        true => format!("{}. ", change.show()),
        false => format!("{} :- {}. ", change.show(), show(body)),
    }
}

fn change(g: &mut Source) -> Change {
    let with = With {
        counts: 1,
        params: false,
        things: true,
    };
    let of = |g: &mut Source| match g.int(0..4) {
        0..=1 => E::Var("T"),
        _ => thing(g, 1),
    };
    let up = |g: &mut Source| g.bool_with(0.7).then(|| thing(g, 1));
    let n = |g: &mut Source| g.bool_with(0.8).then(|| term(g, with));
    // `t[…]` of what the name stands for.
    let key = |g: &mut Source| match g.int(0..6) {
        0..=1 => E::Var("T"),
        2 => E::Var("X"),
        3 => E::Calc('+', E::Var("T").into(), E::Const(1).into()),
        _ => E::Const(g.int(0..5)),
    };
    match g.int(0..10) {
        0..=4 => {
            let mut cols = Vec::new();
            if g.bool_with(0.7) {
                cols.push(("n", n(g)));
            }
            if cols.is_empty() || g.bool_with(0.4) {
                cols.push(("up", up(g)));
            }
            Change::Set(of(g), cols)
        }
        5..=7 => Change::Put(key(g), [n(g), up(g)]),
        8 => Change::Gone(match g.bool() {
            true => E::Var("T"),
            false => E::At(key(g).into()),
        }),
        _ => {
            let cell = |g: &mut Source| match g.bool_with(0.7) {
                true => E::Var(["X", "Y"][g.index(2)]),
                false => E::Const(g.int(0..4)),
            };
            Change::Rows([cell(g), cell(g)])
        }
    }
}

fn statement(g: &mut Source) -> (Change, Vec<C>) {
    let with = With {
        counts: 1,
        params: false,
        things: true,
    };
    let senseless = g.bool_with(0.05);
    let mut out = None;
    for _ in 0..60 {
        let c = change(g);
        let mut body = Vec::new();
        if !c.names().is_empty() || g.bool_with(0.3) {
            body = match g.bool_with(0.4) {
                true => Vec::new(),
                false => conditions(g, 1, with),
            };
            if c.names().contains("T") {
                body.insert(0, C::Kind(E::Var("T")));
            }
        }
        let fine = makes_sense(&c.with(&body), &c.names(), &Names::new()).is_ok() != senseless;
        out = Some((c, body));
        if fine {
            break;
        }
    }
    out.unwrap()
}

pub fn case(g: &mut Source) -> Case {
    let mut facts = Facts::new();
    for _ in 0..g.int(2..14) {
        let (name, row) = row(g);
        put(&mut facts, name, row);
    }
    let runs = (0..g.int(1..5)).map(|_| (0..g.int(1..3)).map(|_| statement(g)).collect());
    Case {
        facts,
        runs: runs.collect(),
        pushdown: g.bool_with(0.8),
    }
}

pub fn less(c: &Case, visit: &mut dyn FnMut(Case) -> ControlFlow<()>) -> ControlFlow<()> {
    for i in 0..c.runs.len() {
        let mut d = c.clone();
        d.runs.remove(i);
        visit(d)?;
        for j in 0..c.runs[i].len() {
            if c.runs[i].len() > 1 {
                let mut d = c.clone();
                d.runs[i].remove(j);
                visit(d)?;
            }
            fewer(&c.runs[i][j].1, &mut |body| {
                let mut d = c.clone();
                d.runs[i][j].1 = body;
                visit(d)
            })?;
            if let Change::Set(of, cols) = &c.runs[i][j].0 {
                if let [a, b] = &cols[..] {
                    for one in [a, b] {
                        let mut d = c.clone();
                        d.runs[i][j].0 = Change::Set(of.clone(), vec![one.clone()]);
                        visit(d)?;
                    }
                }
            }
        }
    }
    for (name, rows) in &c.facts {
        for row in rows {
            let mut d = c.clone();
            d.facts.get_mut(name).unwrap().remove(row);
            visit(d)?;
        }
    }
    ControlFlow::Continue(())
}

/// The pairs of a thing and what the one above it has.
const ABOVE: &str = "above(T, N) :- T: t, N = T.up.n. .store above
    :- T: t, T.n > 2, T.up.n < 1.
    :- e(X, X), t[X].n = X.";

fn state(
    db: &mut mentat_datalog::Db<mentat_turso_conn::TursoConn>,
    at: &str,
) -> Result<Facts, String> {
    let mut out = Facts::new();
    for (name, q) in [("t", "t[T]"), ("e", "e(X, Y)")] {
        let q = match name {
            "t" => format!("?- T: t, {q}{at}."),
            _ => format!("?- {q}{at}."),
        };
        let a = db.run(&q).map_err(|e| format!("{q} {e}"))?;
        for r in &a[0].rows {
            let cell = |v: &Value| match v {
                Value::Int(n) => Some(*n),
                Value::Null => None,
                v => panic!("{v:?}"),
            };
            let skip = usize::from(name == "t");
            let row = r.iter().skip(skip).map(cell).collect();
            out.entry(name).or_default().insert(row);
        }
    }
    Ok(out)
}

fn some_of(facts: &Facts) -> Facts {
    let kept = facts
        .iter()
        .filter(|(n, r)| ["t", "e"].contains(*n) && !r.is_empty());
    kept.map(|(n, r)| (*n, r.clone())).collect()
}

/// Whether the constraints hold, and what is to be stored.
fn follows(facts: &Facts) -> (bool, BTreeSet<Vec<i128>>) {
    let world = World::new(facts);
    let (t, up) = (
        || C::Kind(E::Var("T")),
        |c| {
            let up = E::Dot(E::Var("T").into(), "up", None);
            E::Dot(up.into(), c, None)
        },
    );
    let n = E::Dot(E::Var("T").into(), "n", None);
    let cmp = |a: &E, op, b: E| C::Cmp(a.clone(), vec![(op, b)]);
    let none = Names::new();
    let one = [
        t(),
        cmp(&n, ">", E::Const(2)),
        cmp(&up("n"), "<", E::Const(1)),
    ];
    let x = E::Var("X");
    let there = E::Dot(E::At(x.clone().into()).into(), "n", None);
    let edge = || C::Is("e", vec![Arg::Is(E::Var("X")), Arg::Is(E::Var("X"))]);
    let two = [edge(), cmp(&there, "=", x)];
    let holds = world.solve(&one, &none, &Env::new()).is_empty()
        && world.solve(&two, &none, &Env::new()).is_empty();
    let above = [t(), cmp(&E::Var("N"), "=", up("n"))];
    let above = world.solve(&above, &["T", "N"].into(), &Env::new());
    let above = above.iter().map(|e| vec![e["T"], e["N"]]);
    (holds, above.collect())
}

pub fn agrees(c: Case) {
    let mut done = Vec::new();
    if let Err(e) = follow(&c, &mut done) {
        panic!("{e}\n  {}\n  {}", done.join("\n  "), written(&c.facts));
    }
}

fn follow(c: &Case, done: &mut Vec<String>) -> Result<(), String> {
    if !follows(&c.facts).0 {
        return Ok(());
    }
    let mut db = open(&c.facts);
    db.run(ABOVE).map_err(|e| e.to_string())?;
    db.set_twice(true);
    db.set_pushdown(c.pushdown);
    let mut now = c.facts.clone();
    let last = |db: &mentat_datalog::Db<_>| db.log().unwrap().last().map(|l| l.0);
    let mut past = vec![(last(&db), now.clone())];
    for run in &c.runs {
        let program: String = run.iter().map(text).collect();
        done.push(program.clone());
        let got = db.run(&program).map(|_| ()).map_err(|e| e.message);
        let mut next = Ok(now.clone());
        // That is noticed before that statement runs, or before all of them.
        let sense =
            |(c, b): &(Change, Vec<C>)| makes_sense(&c.with(b), &c.names(), &Names::new()).is_ok();
        let fine = run.iter().take_while(|s| sense(s)).count();
        for (change, body) in &run[..fine] {
            let Ok(facts) = &next else { break };
            next = match change.apply(facts, body) {
                // Either an error or not, depending on what the database looks at first.
                Err(TooLarge) => return Ok(()),
                Ok(r) => r,
            };
        }
        if fine < run.len() {
            let mut why = next.err().unwrap_or_default();
            why.extend([
                "has no value",
                "what is `",
                "appears only under `not`",
                "needs a value",
                "which row to remove",
            ]);
            next = Err(why);
        }
        let mut reasons = BTreeSet::new();
        for (change, body) in run {
            if let Err(e) = &got {
                if justified(e, &change.with(body))
                    || e.contains("which row to remove") && !e.contains("`-t[T]`")
                {
                    reasons.insert("the types");
                }
            }
        }
        match (&next, &got) {
            (_, Err(_)) if !reasons.is_empty() => classify(true, "an error, rightly"),
            (Ok(next), got) => {
                let (holds, above) = follows(next);
                match (holds, got) {
                    (true, Ok(())) => {
                        let changed = some_of(next) != some_of(&now);
                        classify(changed, "something changes");
                        now = next.clone();
                        if changed {
                            past.push((last(&db), now.clone()));
                        }
                        let a = db.run("?- above(T, N).").map_err(|e| e.message)?;
                        let int = |v: &Value| match v {
                            Value::Int(n) => i128::from(*n),
                            v => panic!("{v:?}"),
                        };
                        let got: BTreeSet<Vec<i128>> = a[0]
                            .rows
                            .iter()
                            .map(|r| r.iter().map(int).collect())
                            .collect();
                        if got != above {
                            return Err(format!("stored: {got:?}, not {above:?}"));
                        }
                    }
                    (false, Err(e)) if e.contains("constraint violated") => {
                        classify(true, "a constraint refuses it");
                    }
                    (_, got) => return Err(format!("{got:?}, though it holds: {holds}")),
                }
            }
            (Err(why), Err(e)) if why.iter().any(|w| e.contains(w)) => {
                for w in why {
                    classify(true, *w);
                }
            }
            (Err(why), got) => return Err(format!("{got:?}, not {why:?}")),
        }
        let is = state(&mut db, "")?;
        if is != some_of(&now) {
            return Err(format!("wrong rows: {is:?}, not {:?}", some_of(&now)));
        }
    }
    for (at, then) in &past {
        let Some(at) = at else { continue };
        let was = match state(&mut db, &format!(" as of {at}")) {
            // The first rows of a relation have no history.
            Err(e) if e.contains("can't go back this far") && some_of(then).len() < 2 => continue,
            was => was?,
        };
        if was != some_of(then) {
            return Err(format!("as of {at}: {was:?}, not {:?}", some_of(then)));
        }
    }
    Ok(())
}
