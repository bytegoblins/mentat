// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! `N = count(P) per V` and `… top 3 by E per V`, against a plain evaluator.
//!
//! - `per V` takes the other conditions of the list, all but those that ask about a result. For
//!   each V, the results are over the different values there. A V without any has no row.
//! - `top 3 by E` keeps a row if fewer than 3 different ones have a larger E, for the same names
//!   after `per` if there are any. So all ties are there. The rows are what a question shows. One
//!   without a value for E doesn't take part. If something that isn't shown gives a row several,
//!   its value is the largest, and the matches with another one are out.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;

use ephyra::{classify, Source};

use crate::conditions::{
    by_zero, cmp, columns, conditions, edits, fewer, given, is, justified, makes_sense, names,
    names_in, open, put, row, scoped, show, sorted, sum, term, written, Edit, Env, Facts, Name,
    Names, With, World, C, E, NAMES,
};

#[derive(Clone, Debug)]
pub enum End {
    /// `N = count(X) per V`, with these results, and conditions about them.
    Per(Vec<Name>, Vec<(Name, Name, Vec<E>)>, Vec<C>),
    Top(usize, E, Vec<Name>),
}

#[derive(Clone, Debug)]
pub struct Case {
    facts: Facts,
    body: Vec<C>,
    end: End,
    /// Of a rule, and whether its rows are stored. Else it's a question.
    head: Option<(Names, bool)>,
    /// Where the results stand among the conditions.
    turn: usize,
    pushdown: bool,
    /// Then the facts change, and the rule is asked again.
    then: Vec<Vec<Edit>>,
    /// The rule is asked for this value in one of its columns.
    bound: Option<(usize, i64)>,
    /// Nothing that the rule gives may have this in its first column, or, if this is set, the
    /// next number that isn't there now.
    forbid: Option<(bool, i64)>,
}

fn listed(names: &[Name]) -> String {
    match names.is_empty() {
        true => String::new(),
        false => format!(" per {}", names.join(", ")),
    }
}

impl Case {
    /// `X = Y + 1` with `per Y` says the same after the end, where X can be seen, if no other
    /// condition is about X.
    fn sorted_out(mut self) -> Case {
        let End::Per(by, results, after) = &mut self.end else {
            return self;
        };
        let mut seen: Names = by.iter().copied().collect();
        let mut what = Names::new();
        let all = results.iter().flat_map(|r| &r.2);
        all.for_each(|e| names_in(e, &mut what));
        loop {
            let i = (0..self.body.len()).find(|i| {
                let mut rest = self.body.clone();
                let c = rest.remove(*i);
                let used: Names = names(&rest).union(&what).copied().collect();
                let new: Names = names([&c]).difference(&seen).copied().collect();
                let alone = scoped(std::slice::from_ref(&c), &Names::new());
                let known = given(alone.iter(), &seen);
                new.is_disjoint(&used)
                    && known.difference(&seen).count() == 1
                    && matches!(c, C::Cmp(..))
            });
            let Some(i) = i else { return self };
            let c = self.body.remove(i);
            seen = given(
                scoped(std::slice::from_ref(&c), &Names::new()).iter(),
                &seen,
            );
            after.push(c);
        }
    }

    fn text(&self) -> String {
        match &self.end {
            End::Per(by, results, after) => {
                let mut all: Vec<String> = self
                    .body
                    .iter()
                    .map(|c| show(std::slice::from_ref(c)))
                    .collect();
                for (n, agg, what) in results {
                    let what: Vec<String> = what.iter().map(E::show).collect();
                    all.push(format!("{n} = {agg}({}){}", what.join(", "), listed(by)));
                }
                all.extend(after.iter().map(|c| show(std::slice::from_ref(c))));
                let turn = self.turn % all.len();
                all.rotate_left(turn);
                // At the end of a question, `t[3]` would show the row.
                all.join(", ") + ", 1 = 1"
            }
            End::Top(n, by, per) => {
                format!(
                    "{} top {n} by {}{}",
                    show(&self.body),
                    by.show(),
                    listed(per)
                )
            }
        }
    }

    /// What a question shows.
    fn shown(&self) -> Names {
        let mut out = columns(&self.body);
        if let End::Per(by, results, after) = &self.end {
            out = by
                .iter()
                .copied()
                .chain(results.iter().map(|r| r.0))
                .collect();
            out.extend(columns(after));
        }
        out.retain(|x| !x.starts_with('_'));
        out
    }

    fn asked(&self) -> Names {
        match &self.head {
            Some((names, _)) => names.clone(),
            None => self.shown(),
        }
    }

    /// The conditions with a name for each value that the end needs, the names from outside,
    /// and those of the values.
    fn whole(&self) -> (Vec<C>, Names, Vec<Vec<Name>>) {
        const VALUES: [[Name; 2]; 3] = [["#a", "#b"], ["#c", "#d"], ["#e", "#f"]];
        let mut parts = self.body.clone();
        let mut outside = Names::new();
        let mut of = Vec::new();
        let mut add = |what: &[E], i: usize| {
            let own = &VALUES[i][..what.len()];
            for (x, e) in own.iter().zip(what) {
                parts.push(C::Cmp(E::Var(x), vec![("=", e.clone())]));
            }
            of.push(own.to_vec());
        };
        match &self.end {
            End::Per(by, results, _) => {
                results.iter().enumerate().for_each(|(i, r)| add(&r.2, i));
                outside.extend(by);
            }
            End::Top(_, by, per) => {
                add(std::slice::from_ref(by), 0);
                outside.extend(per);
                outside.extend(self.shown());
                outside.extend(self.asked());
            }
        }
        // A count in a value has names of its own.
        let parts = scoped(&parts, &outside);
        let mut outside = names(&parts[self.body.len()..]);
        outside.extend(of.iter().flatten());
        if let End::Per(by, ..) = &self.end {
            outside.extend(by);
        } else {
            outside.extend(self.shown());
            outside.extend(self.asked());
            if let End::Top(.., per) = &self.end {
                outside.extend(per);
            }
        }
        (parts, outside, of)
    }

    pub fn makes_sense(&self) -> bool {
        let (parts, outside, _) = self.whole();
        if makes_sense(&parts, &outside, &Names::new()).is_err() {
            return false;
        }
        match &self.end {
            End::Per(by, results, after) => {
                let mut known: Names = by.iter().copied().collect();
                let new: Names = results.iter().map(|r| r.0).collect();
                let inside = names(&self.body);
                let hidden = |x: &Name| !by.contains(x) && inside.contains(x);
                if new.iter().any(|x| inside.contains(x) || by.contains(x))
                    || names(after).iter().chain(&self.asked()).any(hidden)
                {
                    return false;
                }
                known.extend(new);
                let outside = known.union(&self.asked()).copied().collect();
                makes_sense(after, &outside, &known).is_ok()
            }
            End::Top(.., per) => {
                let given = given(self.body.iter(), &Names::new());
                per.iter().all(|x| given.contains(x))
            }
        }
    }

    /// The answers, or nothing if a number got too large.
    fn answers(&self) -> Option<BTreeSet<Vec<i128>>> {
        let world = World::new(&self.facts);
        let (mut parts, mut outside, of) = self.whole();
        // One without a value for a result may still have one for another.
        let values = match &self.end {
            End::Per(..) => parts.split_off(self.body.len()),
            End::Top(..) => Vec::new(),
        };
        outside.retain(|x| values.is_empty() || !x.starts_with('#'));
        let envs = world.solve(&parts, &outside, &Env::new());
        let value = |x: &Name, env: &Env| {
            let mut all = values.iter();
            all.find_map(|c| match c {
                C::Cmp(E::Var(y), rest) if x == y => world.calc(&rest[0].1, env),
                _ => None,
            })
        };
        let asked = self.asked();
        let row =
            |env: &Env, names: &Names| -> Vec<i128> { names.iter().map(|x| env[x]).collect() };
        let out: BTreeSet<Vec<i128>> = match &self.end {
            End::Per(by, results, after) => {
                let by: Names = by.iter().copied().collect();
                let mut groups: BTreeMap<Vec<i128>, Vec<&Env>> = BTreeMap::new();
                for env in &envs {
                    groups.entry(row(env, &by)).or_default().push(env);
                }
                let mut out = BTreeSet::new();
                'group: for (key, envs) in groups {
                    let mut new: Env = by.iter().copied().zip(key).collect();
                    for ((n, agg, _), what) in results.iter().zip(&of) {
                        let all = envs.iter();
                        let all = all.map(|env| what.iter().map(|x| value(x, env)).collect());
                        let all: Vec<Option<Vec<i128>>> = all.collect();
                        let all: Vec<Vec<i128>> = all.into_iter().flatten().collect();
                        if all.is_empty() {
                            continue 'group;
                        }
                        new.insert(n, world.total(agg, all.into_iter()).expect("not empty"));
                    }
                    let outside = new.keys().chain(&asked).copied().collect();
                    let all = world.solve(after, &outside, &new);
                    out.extend(all.iter().map(|env| row(env, &asked)));
                }
                out
            }
            End::Top(n, _, per) => {
                let mut shown = self.shown();
                shown.extend(per);
                let per: Names = per.iter().copied().collect();
                // For each group, what each row has.
                let mut groups: BTreeMap<Vec<i128>, BTreeMap<Vec<i128>, BTreeSet<i128>>> =
                    BTreeMap::new();
                for env in &envs {
                    let group = groups.entry(row(env, &per)).or_default();
                    let values = group.entry(row(env, &shown)).or_default();
                    values.insert(env["#a"]);
                }
                let several = groups.values().flat_map(BTreeMap::values);
                classify(
                    several.clone().any(|v| v.len() > 1),
                    "a row with several values",
                );
                let kept = envs.iter().filter(|env| {
                    let (group, value) = (&groups[&row(env, &per)], env["#a"]);
                    let larger = |values: &BTreeSet<i128>| values.iter().any(|v| *v > value);
                    let above = group.values().filter(|v| larger(v)).count();
                    !larger(&group[&row(env, &shown)]) && above < *n
                });
                kept.map(|env| row(env, &asked)).collect()
            }
        };
        (!world.too_large.get()).then_some(out)
    }
}

pub fn case(g: &mut Source) -> Case {
    let mut facts = Facts::new();
    for _ in 0..g.int(0..14) {
        let (name, row) = row(g);
        put(&mut facts, name, row);
    }
    let with = With {
        counts: [0, 0, 0, 1][g.index(4)],
        params: false,
        things: g.bool_with(0.4),
    };
    let senseless = g.bool_with(0.07);
    let kind = g.int(0..3);
    // With few conditions, a change shows more often.
    let simple = g.bool_with(0.4);
    let mut out = None;
    for _ in 0..80 {
        let mut body = conditions(g, 1, with);
        if simple {
            body.truncate(usize::from(g.bool_with(0.3)));
        }
        if simple || g.bool_with(0.6) {
            body.insert(0, is(["e X Y", "k X Y", "r X Y", "t X Y _"][g.index(4)]));
        }
        let end = match kind {
            0 => {
                let by = [vec!["X"], vec!["Y"], vec!["X", "Y"], vec!["Z"]][g.index(4)].clone();
                let result = |n: Name, g: &mut Source| {
                    let agg = ["count", "sum", "min", "max"][g.index(4)];
                    let mut what = vec![sum(g, With { counts: 0, ..with })];
                    if agg == "sum" || g.bool_with(0.2) {
                        what.push(E::Var(NAMES[g.index(3)]));
                    }
                    (n, agg, what)
                };
                let mut all = vec![result("N", g)];
                if g.bool_with(0.3) {
                    all.push(result("M", g));
                }
                let mut after = Vec::new();
                for _ in 0..g.int(0..3) {
                    let more = ["N > 1", "N != X", "M < N", "S = N + 1", "S = N * X"];
                    if with.counts > 0 && g.bool_with(0.2) {
                        after.push(C::Cmp(term(g, With { ..with }), vec![("<", E::Var("N"))]));
                        continue;
                    }
                    after.push(match g.int(0..8) {
                        n @ 0..=4 => cmp(more[n]),
                        5 => C::Not(vec![is("p N")]),
                        6 => is("e N S"),
                        _ => C::Or(vec![vec![cmp("N = 1")], vec![is("q N"), is("q N")]]),
                    });
                }
                End::Per(by, all, after)
            }
            _ => {
                let per = [vec![], vec!["X"], vec!["Y"], vec!["_U"], vec!["X", "Y"]];
                let per = per[if g.bool() { 0 } else { g.index(5) }].clone();
                let mut by = sum(g, with);
                if g.bool_with(0.4) {
                    // Not shown, so a row may have several.
                    body.insert(0, is(["e X _U", "e Y _U", "k X _U", "r _U X"][g.index(4)]));
                    let hidden = E::Var("_U");
                    by = match g.int(0..4) {
                        0 => E::Calc('+', hidden.into(), by.into()),
                        1 => E::Calc('-', by.into(), hidden.into()),
                        _ => hidden,
                    };
                }
                End::Top(g.int(1..4), by, per)
            }
        };
        let head = g.bool_with(0.6).then(|| {
            let all = NAMES.into_iter().chain(["N", "M"]);
            let names = all.filter(|_| g.bool_with(0.35)).collect();
            (names, g.bool_with(0.3))
        });
        let c = Case {
            facts: facts.clone(),
            body,
            end,
            head,
            turn: g.int(0..6),
            then: Vec::new(),
            bound: g.bool_with(0.4).then(|| (g.index(3), g.int(0..5))),
            forbid: None,
            pushdown: g.bool_with(0.8),
        };
        let fine = c.clone().sorted_out().makes_sense() != senseless;
        out = Some(c);
        if fine {
            break;
        }
    }
    let mut out = out.unwrap();
    if out.head.as_ref().is_some_and(|h| !h.0.is_empty()) && g.bool_with(0.7) {
        let more = g.bool_with(0.8);
        out.forbid = Some((more, g.int(0..5)));
    }
    if out.forbid.is_some() || matches!(out.head, Some((_, true))) || g.bool_with(0.1) {
        for _ in 0..g.int(3..12) {
            let one = |_| {
                let mut new = row(g);
                // Those that the simple ones read.
                while g.bool_with(0.7) && ["p", "q"].contains(&new.0) {
                    new = row(g);
                }
                (g.bool_with(0.6), new.0, new.1)
            };
            out.then.push((0..2).map(one).collect());
        }
    }
    out
}

pub fn less(c: &Case, visit: &mut dyn FnMut(Case) -> ControlFlow<()>) -> ControlFlow<()> {
    fewer(&c.body, &mut |body| visit(Case { body, ..c.clone() }))?;
    if let End::Per(by, results, after) = &c.end {
        for i in 0..after.len() {
            let mut after = after.clone();
            after.remove(i);
            let end = End::Per(by.clone(), results.clone(), after);
            visit(Case { end, ..c.clone() })?;
        }
    }
    for i in 0..c.then.len() {
        let mut then = c.then.clone();
        then.remove(i);
        visit(Case { then, ..c.clone() })?;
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

pub fn agrees(c: Case) {
    if let Err(e) = follow(&c, c.clone().sorted_out()) {
        panic!(
            "{e}\n  {}\n  {:?}\n  {:?}\n  {}",
            c.text(),
            c.head,
            (&c.then, c.bound, c.forbid),
            written(&c.facts)
        );
    }
}

fn follow(as_is: &Case, mut c: Case) -> Result<(), String> {
    let mut db = open(&c.facts);
    db.set_pushdown(c.pushdown);
    let text = as_is.text();
    // Only with a value in every column of its own.
    let bound = c
        .bound
        .filter(|b| c.head.as_ref().is_some_and(|h| b.0 < h.0.len()));
    let program = match &c.head {
        None => format!("?- {text}."),
        Some((names, stored)) => {
            let head: Vec<&str> = match names.is_empty() {
                true => vec!["1"],
                false => names.iter().copied().collect(),
            };
            let head = head.join(", ");
            let store = if *stored { ".store out" } else { "" };
            let mut asked: Vec<String> = names.iter().map(|x| x.replace("_U", "Zu")).collect();
            if let Some((i, n)) = bound {
                asked[i] = n.to_string();
            }
            if asked.is_empty() {
                asked.push("1".into());
            }
            let asked = asked.join(", ");
            format!("out({head}) :- {text}. {store} ?- out({asked}).")
        }
    };
    let got = db.run(&program).map_err(|e| e.message);
    let (mut parts, ..) = c.whole();
    if let End::Per(_, _, after) = &c.end {
        parts.extend(after.clone());
    }
    let got = match got {
        Err(e) if justified(&e, &parts) => {
            classify(true, "an error, rightly");
            return Ok(());
        }
        got => got,
    };
    if by_zero(&parts) {
        return Ok(());
    }
    if !c.makes_sense() {
        let says = [
            "has no value",
            "what is `",
            "needs a value for",
            "appears only under `not`",
            "only that and the result",
            "is there twice",
            "say before what",
        ];
        return match got {
            Err(e) if says.iter().any(|s| e.contains(s)) => {
                classify(true, "refused, rightly");
                Ok(())
            }
            got => Err(format!("not refused: {got:?}")),
        };
    }
    let mut got = got;
    let question = match program.split_once("?- ") {
        Some((_, q)) => format!("?- {q}"),
        None => unreachable!(),
    };
    classify(matches!(c.end, End::Top(..)), "a `top`");
    let mut before = None;
    let (mut first, mut never) = (true, None::<i64>);
    let mut then = std::mem::take(&mut c.then).into_iter();
    loop {
        let rows = match got {
            Err(e) if justified(&e, &parts) => return Ok(()),
            Err(e) => return Err(format!("an error: {e}")),
            Ok(a) => sorted(&a[0]),
        };
        let rows: BTreeSet<Vec<i128>> = rows
            .iter()
            .map(|r| r.iter().map(|n| (*n).into()).collect())
            .collect();
        let Some(all) = c.answers() else {
            return Ok(());
        };
        let want: BTreeSet<Vec<i128>> = match bound {
            None => all.clone(),
            Some((i, n)) => {
                let mut rows = all.clone();
                rows.retain(|r| r[i] == n.into());
                rows.into_iter()
                    .map(|mut r| {
                        r.remove(i);
                        r
                    })
                    .collect()
            }
        };
        classify(!want.is_empty(), "some answers");
        classify(before.is_some_and(|b| b != want), "a change shows");
        if rows != want {
            return Err(format!(
                "wrong answers: {rows:?}, not {want:?}, with {}",
                written(&c.facts)
            ));
        }
        before = Some(want);
        // The first time, only the constraint is new.
        if let (Some((more, n)), true) = (c.forbid, first) {
            let there = |n: &i64| all.iter().any(|r| r[0] == (*n).into());
            never = (n..).find(|n| !more || !there(n));
        }
        let breaks =
            |all: &BTreeSet<Vec<i128>>| never.is_some_and(|n| all.iter().any(|r| r[0] == n.into()));
        if let (Some(n), true) = (never, first) {
            first = false;
            let width = c.head.as_ref().map_or(1, |h| h.0.len());
            let deny = format!(":- out(A{}), A = {n}.", ", _".repeat(width - 1));
            db.set_twice(true);
            match db.run(&deny) {
                Err(_) if breaks(&all) => return Ok(()),
                Ok(_) if !breaks(&all) => {}
                done => return Err(format!("{deny} {done:?} with {all:?}")),
            }
        }
        let Some(step) = then.next() else {
            return Ok(());
        };
        let old = c.facts.clone();
        let text = edits(&step, &mut c.facts);
        let Some(next) = c.answers() else {
            return Ok(());
        };
        match db.run(&text) {
            Err(e) if e.message.contains("too large") => return Ok(()),
            Err(e) if e.message.contains("constraint violated") && breaks(&next) => {
                classify(true, "a write is refused");
                c.facts = old;
            }
            Ok(_) if !breaks(&next) => classify(c.forbid.is_some(), "a write is accepted"),
            done => return Err(format!("{text}: {done:?}, with {next:?}")),
        }
        got = db.run(&question).map_err(|e| e.message);
    }
}

/// With the answers, and the same with rules that need nothing new.
pub fn fixed_cases_are_right() {
    let facts = |of: &[(Name, &[i64])]| {
        let mut out = Facts::new();
        for (name, row) in of {
            put(&mut out, name, row.iter().map(|n| Some(*n)).collect());
        }
        out
    };
    let one = facts(&[("k", &[1, 10]), ("k", &[2, 10]), ("k", &[3, 9])]);
    let two = facts(&[
        ("k", &[1, 10]),
        ("k", &[2, 9]),
        ("k", &[3, 9]),
        ("k", &[4, 8]),
    ]);
    let rel = |s| vec![is(s)];
    let top = |n, by, per: &[Name]| End::Top(n, E::Var(by), per.to_vec());
    let count = |by, n, agg, what: &[Name]| {
        let what = what.iter().map(|x| E::Var(x)).collect();
        End::Per(vec![by], vec![(n, agg, what)], Vec::new())
    };
    let pairs = facts(&[
        ("e", &[1, 5]),
        ("e", &[1, 7]),
        ("e", &[1, 6]),
        ("e", &[2, 3]),
        ("e", &[2, 3]),
    ]);
    // All that are above another, with one between them.
    const ABOVE: &str = "above(X, Z) :- k(X, A), k(Z, B), B > A.
        two(X) :- above(X, Y), above(X, Z), Y != Z.";
    let cases: [(&Facts, Vec<C>, End, &str, &str, &[&[i128]]); 7] = [
        (
            &one,
            rel("k X Y"),
            top(2, "Y", &[]),
            ABOVE,
            "k(X, Y), not two(X)",
            &[&[1, 10], &[2, 10]],
        ),
        (
            &two,
            rel("k X Y"),
            top(2, "Y", &[]),
            ABOVE,
            "k(X, Y), not two(X)",
            &[&[1, 10], &[2, 9], &[3, 9]],
        ),
        (
            &two,
            rel("k X Y"),
            top(1, "Y", &[]),
            ABOVE,
            "k(X, Y), not above(X, _)",
            &[&[1, 10]],
        ),
        // Of the numbers alone, 9 is there once.
        (
            &two,
            rel("k _ Y"),
            top(3, "Y", &[]),
            "",
            "k(_, Y)",
            &[&[8], &[9], &[10]],
        ),
        (
            &pairs,
            rel("e X Y"),
            top(1, "Y", &["X"]),
            "above(X, Y) :- e(X, Y), e(X, Z), Z > Y.",
            "e(X, Y), not above(X, Y)",
            &[&[1, 7], &[2, 3]],
        ),
        (
            &pairs,
            rel("e X Y"),
            count("X", "N", "count", &["Y"]),
            "h(X, count(Y)) :- e(X, Y).",
            "h(X, N)",
            // The columns are N and X.
            &[&[1, 2], &[3, 1]],
        ),
        (
            &two,
            rel("k X Y"),
            count("Y", "N", "sum", &["X", "X"]),
            "h(Y, sum(X)) :- k(X, Y).",
            "h(Y, N)",
            &[&[1, 10], &[4, 8], &[5, 9]],
        ),
    ];
    for (facts, body, end, rules, by_hand, want) in cases {
        let c = Case {
            facts: facts.clone(),
            body,
            end,
            head: None,
            turn: 0,
            then: Vec::new(),
            bound: None,
            forbid: None,
            pushdown: true,
        };
        let want: BTreeSet<Vec<i128>> = want.iter().map(|r| r.to_vec()).collect();
        assert_eq!(c.answers(), Some(want.clone()), "{}", c.text());
        let mut db = open(facts);
        db.run(rules).unwrap();
        for ask in [c.text(), by_hand.to_string()] {
            let got = sorted(&db.run(&format!("?- {ask}.")).unwrap()[0]);
            let row = |r: &Vec<i64>| r.iter().map(|n| i128::from(*n)).collect();
            let got: BTreeSet<Vec<i128>> = got.iter().map(row).collect();
            assert_eq!(got, want, "{ask}");
        }
    }
}
