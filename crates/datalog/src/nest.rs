// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.
//! `not (…)` and `(… or …)`.
//!
//! A bracket that only compares values stays a condition. Any other becomes a relation of its
//! own, whose columns are the names it shares with what is around it:
//!
//! ```prolog
//! miss(P, Q) :- pair(P, Q), not (stat(S), not better(P, Q, S)).
//!
//! miss(P, Q)  :- pair(P, Q), not not#1(P, Q).
//! not#1(P, Q) :- pair(P, Q), stat(S), not better(P, Q, S).
//! ```
//!
//! `stat(S)` doesn't say what P and Q are, so the condition that does is taken along. It may
//! give the new relation more rows than needed, since the rule still has all of its own
//! conditions. `(A or B)` gets one rule for each side.
//!
//! After this, no bracket has a relation in it, so what comes next needs to look only at the
//! conditions themselves.

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash, Hasher};

use crate::ast::{Agg, Arg, Atom, Group, Literal, Op, Rule, Term, Top, Value};
use crate::check::{Rel, MATCH};
use crate::error::{Error, Pos, Result};
use crate::path::expand;

type Names = BTreeSet<String>;

/// The names of our relations start with these, which no program can write.
const OR: &str = "or#";
const NOT: &str = "not#";
/// What `count(… | …)` counts, and how many there are.
const OF: &str = "of#";
const COUNT: &str = "count#";
/// The rows that a `top` chooses from.
const TOP: &str = "top#";

/// What stands around some conditions.
#[derive(Default)]
pub(crate) struct Around<'a> {
    /// The names that something else needs a value for, such as the head of the rule.
    pub needed: Names,
    /// The row to change or remove. It gives names a value, too.
    pub row: Option<&'a Atom>,
    /// Relations that need the rule's own to be known first. Under `not`, to read one of these
    /// is an error, so only if nothing else gives a name its value.
    pub later: Names,
    /// The rule has sums or counts, which a bracket could change.
    pub sums: bool,
}

/// All that has to be done to conditions before `check` sees them.
pub(crate) fn ready(
    rels: &BTreeMap<String, Rel>,
    body: &mut Vec<Literal>,
    around: &Around,
    rules: &mut BTreeMap<String, Vec<Rule>>,
) -> Result<()> {
    expand(rels, body, rules)?;
    flatten(body, around, rules)
}

/// Those of a question.
pub(crate) fn ready_query(
    rels: &BTreeMap<String, Rel>,
    body: &mut Vec<Literal>,
    rules: &mut BTreeMap<String, Vec<Rule>>,
) -> Result<()> {
    let around = Around {
        needed: shown(body),
        ..Around::default()
    };
    ready(rels, body, &around, rules)
}

/// Those of a constraint. What has a value in every match is worth showing if there is one.
pub(crate) fn ready_denial(
    rels: &BTreeMap<String, Rel>,
    body: &mut Vec<Literal>,
    rules: &mut BTreeMap<String, Vec<Rule>>,
) -> Result<()> {
    let around = Around {
        needed: gives(body, &Names::new()),
        ..Around::default()
    };
    ready(rels, body, &around, rules)
}

/// Replace the brackets in `body` that read relations, and add the rules for that to `rules`.
pub(crate) fn flatten(
    body: &mut Vec<Literal>,
    around: &Around,
    rules: &mut BTreeMap<String, Vec<Rule>>,
) -> Result<()> {
    if !body.iter().any(is_bracket) {
        return Ok(());
    }
    let row = around.row.map(|a| Literal::Is(a.clone()));
    let mut all: Vec<Literal> = row.into_iter().collect();
    let own = all.len();
    all.append(body);
    let mut level = Level::new(all, around);
    level.atoms();
    level.ors(rules)?;
    level.nots(rules)?;
    *body = level.all.split_off(own);
    Ok(())
}

pub(crate) fn is_bracket(l: &Literal) -> bool {
    matches!(
        l,
        Literal::Without(..) | Literal::Or(..) | Literal::Group(..) | Literal::Top(_)
    )
}

/// The names that a question shows: those with a place outside of every `not`.
pub(crate) fn shown(body: &[Literal]) -> Names {
    let mut out = Names::new();
    for l in body {
        match l {
            Literal::Is(_) => names(l, &mut out),
            Literal::Compare(..) => out.extend(equals(l).map(|(x, _)| x.to_string())),
            Literal::Or(sides, _) => out.extend(sides.iter().flat_map(|s| shown(s))),
            Literal::Group(n, g) => {
                out.insert(n.clone());
                out.extend(g.per.iter().cloned());
            }
            Literal::Top(t) => out.extend(shown(&t.inside)),
            Literal::Not(_) | Literal::Without(..) | Literal::Kind(..) | Literal::There(..) => {}
        }
    }
    out.retain(|x| !x.starts_with('_'));
    out
}

/// Replace our names in an error by what the program wrote.
pub(crate) fn plain(message: &str) -> String {
    let mut out = String::new();
    let mut rest = message;
    while let Some(at) = rest.find('#') {
        let (before, after) = rest.split_at(at + 1);
        let end = after.find(|c: char| !c.is_ascii_hexdigit());
        let (hash, after) = after.split_at(end.unwrap_or(after.len()));
        let shown = [
            (OR, "this `or`"),
            (NOT, "this `not (…)`"),
            (OF, "this `(… | …)`"),
            (COUNT, "this sum or count"),
            (TOP, "this `top`"),
        ];
        let ours = shown.into_iter().find(|(sign, _)| before.ends_with(sign));
        match ours.filter(|_| hash.len() == 32) {
            Some((sign, words)) => {
                let before = &before[..before.len() - sign.len()];
                out += before.strip_suffix('`').unwrap_or(before);
                out += words;
                rest = after.strip_prefix('`').unwrap_or(after);
            }
            None => {
                out += before;
                out += hash;
                rest = after;
            }
        }
    }
    out + rest
}

/// Whether a relation is one of ours.
/// The 0 of a sum over nothing, if the numbers in these columns aren't integers.
pub(crate) fn real_zero(r: &Rule, columns: &[usize]) -> Option<Rule> {
    let none = |l: &Literal| matches!(l, Literal::Not(a) if a.name.starts_with(COUNT));
    if !r.head.name.starts_with(OR) || !r.body.iter().any(none) {
        return None;
    }
    let mut r = r.clone();
    let mut same = Names::new();
    for i in columns {
        vars(&r.head.args[*i].term, &mut same);
    }
    loop {
        let had = same.len();
        for l in &r.body {
            if let Literal::Compare(Op::Eq, Term::Var(x), Term::Var(y), _) = l {
                if same.contains(x) || same.contains(y) {
                    same.extend([x.clone(), y.clone()]);
                }
            }
        }
        if same.len() == had {
            break;
        }
    }
    // Also the 2 of `S = 2, S = sum(…)`.
    for l in &mut r.body {
        let Literal::Compare(Op::Eq, a, b, _) = l else {
            continue;
        };
        let (x, n) = match a {
            Term::Var(_) => (&*a, b),
            _ => (&*b, a),
        };
        if let (Term::Var(x), Term::Const(Value::Int(i))) = (x, &*n) {
            if same.contains(x) {
                *n = Term::Const(Value::Real(*i as f64));
            }
        }
    }
    Some(r)
}

pub(crate) fn is_ours(rel: &str) -> bool {
    [OR, NOT, OF, COUNT, TOP].iter().any(|s| rel.starts_with(s))
}

pub(crate) fn vars(t: &Term, out: &mut Names) {
    match t {
        Term::Var(v) => {
            out.insert(v.clone());
        }
        Term::Calc(_, a, b) => {
            vars(a, out);
            vars(b, out);
        }
        Term::Call(_, args) => args.iter().for_each(|t| vars(t, out)),
        Term::At(of) => of.args.iter().for_each(|a| vars(&a.term, out)),
        Term::Dot(of, what) => {
            vars(of, out);
            what.args.iter().for_each(|a| vars(&a.term, out));
        }
        // The others mean nothing outside of it.
        Term::Of(g) => out.extend(g.shared.iter().cloned()),
        Term::Any | Term::Const(_) | Term::Param(_) => {}
    }
}

pub(crate) fn names_in(a: &Atom) -> Names {
    let mut out = Names::new();
    a.args.iter().for_each(|a| vars(&a.term, &mut out));
    out
}

/// A `$parameter` in there.
pub(crate) fn param(l: &Literal) -> Option<&String> {
    let mut all = Vec::new();
    params(l, &mut all);
    all.first().copied()
}

/// All of its `$parameters`.
pub(crate) fn params<'a>(l: &'a Literal, out: &mut Vec<&'a String>) {
    match l {
        Literal::Is(a) | Literal::Not(a) => a.args.iter().for_each(|a| params_of(&a.term, out)),
        Literal::Compare(_, a, b, _) => {
            params_of(a, out);
            params_of(b, out);
        }
        Literal::Kind(t, ..) | Literal::There(t, _) => params_of(t, out),
        Literal::Without(inside, _) => inside.iter().for_each(|l| params(l, out)),
        Literal::Or(sides, _) => sides.iter().flatten().for_each(|l| params(l, out)),
        Literal::Group(_, g) => params_in(g, out),
        Literal::Top(t) => {
            t.inside.iter().for_each(|l| params(l, out));
            params_of(&t.by, out);
        }
    }
}

fn params_in<'a>(g: &'a Group, out: &mut Vec<&'a String>) {
    g.inside.iter().for_each(|l| params(l, out));
    g.what.iter().for_each(|t| params_of(t, out));
}

pub(crate) fn params_of<'a>(t: &'a Term, out: &mut Vec<&'a String>) {
    match t {
        Term::Param(p) => out.push(p),
        Term::Calc(_, a, b) => {
            params_of(a, out);
            params_of(b, out);
        }
        Term::Call(_, args) => args.iter().for_each(|t| params_of(t, out)),
        Term::At(of) => of.args.iter().for_each(|a| params_of(&a.term, out)),
        Term::Dot(of, what) => {
            params_of(of, out);
            what.args.iter().for_each(|a| params_of(&a.term, out));
        }
        Term::Of(g) => params_in(g, out),
        Term::Var(_) | Term::Any | Term::Const(_) => {}
    }
}

/// All names in it, also deep inside.
fn names(l: &Literal, out: &mut Names) {
    match l {
        Literal::Is(a) | Literal::Not(a) => a.args.iter().for_each(|a| vars(&a.term, out)),
        Literal::Compare(_, a, b, _) => {
            vars(a, out);
            vars(b, out);
        }
        Literal::Kind(t, ..) | Literal::There(t, _) => vars(t, out),
        Literal::Without(inside, _) => inside.iter().for_each(|l| names(l, out)),
        Literal::Or(sides, _) => sides.iter().flatten().for_each(|l| names(l, out)),
        Literal::Group(n, g) => {
            out.insert(n.clone());
            out.extend(g.per.iter().cloned());
            g.inside.iter().for_each(|l| names(l, out));
            g.what.iter().for_each(|t| vars(t, out));
        }
        Literal::Top(t) => {
            t.inside.iter().for_each(|l| names(l, out));
            vars(&t.by, out);
            out.extend(t.per.iter().cloned());
        }
    }
}

pub(crate) fn names_of(l: &Literal) -> Names {
    let mut out = Names::new();
    names(l, &mut out);
    out
}

/// `X = …`, both ways round, if this is one.
fn equals(l: &Literal) -> impl Iterator<Item = (&String, &Term)> {
    let both = match l {
        Literal::Compare(Op::Eq, a, b, _) => vec![(a, b), (b, a)],
        _ => vec![],
    };
    both.into_iter().filter_map(|(x, t)| match x {
        Term::Var(x) => Some((x, t)),
        _ => None,
    })
}

/// The names that a relation gives a value. `match` has to know the text.
fn given_by(a: &Atom) -> impl Iterator<Item = &String> {
    let first = if a.name == MATCH { 2 } else { 0 };
    a.args.iter().skip(first).filter_map(|a| match &a.term {
        Term::Var(v) => Some(v),
        _ => None,
    })
}

/// What has a value after `parts`, if `known` has one before.
pub(crate) fn gives(parts: &[Literal], known: &Names) -> Names {
    let mut known = known.clone();
    loop {
        let before = known.len();
        for l in parts {
            match l {
                Literal::Is(a) => known.extend(given_by(a).cloned()),
                Literal::Compare(..) => {
                    for (x, t) in equals(l) {
                        let mut from = Names::new();
                        vars(t, &mut from);
                        if from.is_subset(&known) {
                            known.insert(x.clone());
                        }
                    }
                }
                Literal::Or(sides, _) => known.extend(by_all(sides, &known)),
                Literal::Kind(Term::Var(x), ..) => {
                    known.insert(x.clone());
                }
                Literal::Group(n, g) => {
                    if !g.per.is_empty() || g.shared.is_subset(&known) {
                        known.insert(n.clone());
                        known.extend(g.per.iter().cloned());
                    }
                }
                Literal::Top(t) => known.extend(gives(&t.inside, &known)),
                _ => {}
            }
        }
        if known.len() == before {
            return known;
        }
    }
}

/// The names that every side gives.
fn by_all(sides: &[Vec<Literal>], known: &Names) -> Names {
    let mut each = sides.iter().map(|s| gives(s, known));
    let first = each.next().unwrap_or_default();
    each.fold(first, |a, b| a.intersection(&b).cloned().collect())
}

/// Whether it only compares.
fn compares(l: &Literal) -> bool {
    match l {
        Literal::Is(_) | Literal::Not(_) | Literal::Kind(..) | Literal::There(..) => false,
        Literal::Group(..) | Literal::Top(_) => false,
        Literal::Compare(..) => true,
        Literal::Without(inside, _) => inside.iter().all(compares),
        Literal::Or(sides, _) => sides.iter().flatten().all(compares),
    }
}

/// The texts that a `match` in there looks into.
fn texts(parts: &[Literal], out: &mut Names) {
    for l in parts {
        match l {
            Literal::Is(a) | Literal::Not(a) if a.name == MATCH => {
                a.args.iter().take(1).for_each(|a| vars(&a.term, out));
            }
            Literal::Without(inside, _) => texts(inside, out),
            Literal::Or(sides, _) => sides.iter().for_each(|s| texts(s, out)),
            Literal::Group(_, g) => texts(&g.inside, out),
            Literal::Top(t) => texts(&t.inside, out),
            _ => {}
        }
    }
}

/// Some conditions next to each other.
struct Level<'a> {
    all: Vec<Literal>,
    around: &'a Around<'a>,
    /// Which condition gives a name its value. It needs only names from before.
    known: BTreeMap<String, usize>,
    /// `around.later`, and those of our relations that read one of them.
    later: Names,
    /// The names of each, and in how many of them a name is.
    names: Vec<Names>,
    times: BTreeMap<String, usize>,
}

impl<'a> Level<'a> {
    fn new(all: Vec<Literal>, around: &'a Around<'a>) -> Level<'a> {
        let names: Vec<Names> = all.iter().map(names_of).collect();
        let mut times = BTreeMap::new();
        for n in names.iter().flatten() {
            *times.entry(n.clone()).or_default() += 1;
        }
        Level {
            later: around.later.clone(),
            all,
            around,
            known: BTreeMap::new(),
            names,
            times,
        }
    }

    /// The names of condition `i` that also stand somewhere else.
    fn shared(&self, i: usize) -> Names {
        let other = |n: &&String| self.times[*n] > 1 || self.around.needed.contains(*n);
        self.names[i].iter().filter(other).cloned().collect()
    }

    /// Whether one of them, also in brackets, needs our own relation to be known.
    fn is_late(&self, parts: &[Literal]) -> bool {
        let mut atoms = parts.iter().flat_map(Literal::atoms);
        atoms.any(|a| self.later.contains(&a.name))
    }

    fn is_known(&self, n: &String) -> bool {
        self.known.contains_key(n)
    }

    /// Values from relations, and what is equal to them. From those that can be known before our
    /// own relation is, if they have one.
    fn atoms(&mut self) {
        for later in [false, true] {
            for (i, l) in self.all.iter().enumerate() {
                let Literal::Is(a) = l else { continue };
                if self.later.contains(&a.name) == later {
                    for v in given_by(a) {
                        self.known.entry(v.clone()).or_insert(i);
                    }
                }
            }
            self.equal();
        }
    }

    fn equal(&mut self) {
        loop {
            let before = self.known.len();
            for (i, l) in self.all.iter().enumerate() {
                for (x, t) in equals(l) {
                    let mut from = Names::new();
                    vars(t, &mut from);
                    if !self.is_known(x) && from.iter().all(|n| self.is_known(n)) {
                        self.known.insert(x.clone(), i);
                    }
                }
            }
            if self.known.len() == before {
                return;
            }
        }
    }

    fn ors(&mut self, rules: &mut BTreeMap<String, Vec<Rule>>) -> Result<()> {
        for i in 0..self.all.len() {
            if let Literal::Top(t) = &self.all[i] {
                let t = t.clone();
                self.replace_top(i, *t, rules)?;
            }
        }
        self.equal();
        let ors = self.all.iter().enumerate();
        let ors = ors.filter(|(_, l)| matches!(l, Literal::Or(..) | Literal::Group(..)));
        let mut open: Vec<usize> = ors.map(|(i, _)| i).collect();
        while !open.is_empty() {
            // A count is ready once the names from outside have a value, and another `or` or
            // count may need the number.
            let ready = open.iter().position(|i| match &self.all[*i] {
                Literal::Group(n, g) => {
                    let mut shared = self.shared(*i).into_iter().filter(|s| s != n);
                    !g.per.is_empty() || shared.all(|n| self.is_known(&n))
                }
                _ => false,
            });
            if let Some(at) = ready {
                if self.replace_group(open[at], rules)? {
                    open.remove(at);
                }
                self.equal();
                continue;
            }
            // First those that don't have to give anything, then those with relations.
            let mut next: Option<(usize, usize)> = None;
            for (at, i) in open.iter().enumerate() {
                let Literal::Or(sides, _) = &self.all[*i] else {
                    continue;
                };
                let shared = self.shared(*i);
                // Better one that doesn't need our own relation: others may get names from it.
                let late = |s: &Vec<Literal>| self.is_late(&self.with(s, &shared));
                let late = usize::from(sides.iter().any(late));
                let rank = match shared.iter().all(|n| self.is_known(n)) {
                    true => 0,
                    false if !self.missing(sides, &shared).is_empty() => continue,
                    false => 1 + usize::from(compares(&self.all[*i])),
                };
                let rank = 2 * rank + late;
                if next.is_none_or(|n| rank < n.1) {
                    next = Some((at, rank));
                }
                if rank == 0 {
                    break;
                }
            }
            let Some((at, _)) = next else {
                return Err(self.stuck(&open));
            };
            let i = open.remove(at);
            self.replace_or(i, rules)?;
            self.equal();
        }
        Ok(())
    }

    /// The names that have no value after one of the sides, though they need one.
    fn missing(&self, sides: &[Vec<Literal>], shared: &Names) -> Names {
        let known = shared.iter().filter(|n| self.is_known(n)).cloned();
        let known: Names = known.collect();
        let given: Vec<Names> = sides.iter().map(|s| gives(s, &known)).collect();
        let lacks = |n: &&String| !given.iter().all(|g| g.contains(*n));
        shared.iter().filter(lacks).cloned().collect()
    }

    /// Whether one of the other `or`s that are left gives it on every side.
    fn another_gives(&self, name: &String, open: &[usize], this: usize) -> bool {
        open.iter().any(|i| match &self.all[*i] {
            Literal::Or(sides, _) => {
                let shared = self.shared(*i);
                *i != this && shared.contains(name) && !self.missing(sides, &shared).contains(name)
            }
            _ => false,
        })
    }

    /// Each `or` that is left lacks a value.
    fn stuck(&self, open: &[usize]) -> Error {
        let mut circle = None;
        let mut first = None;
        for i in open {
            let Literal::Or(sides, pos) = &self.all[*i] else {
                continue;
            };
            for name in self.missing(sides, &self.shared(*i)) {
                match self.another_gives(&name, open, *i) {
                    true => circle = circle.or(Some((name, *pos))),
                    false => first = first.or(Some((name, sides, *pos))),
                }
            }
        }
        let group = open.iter().find_map(|i| match &self.all[*i] {
            Literal::Group(n, g) => {
                let mut shared = self.shared(*i).into_iter();
                let name = shared.find(|s| s != n && !self.is_known(s))?;
                Some((name, g))
            }
            _ => None,
        });
        if let (None, Some((name, g))) = (&first, group) {
            let m = format!(
                "`{name}` has no value outside of this `{}(… | …)`: say there what it is, as in \
                 `{name}: emp`, or give it another name in here",
                g.agg.name()
            );
            return Error::at(g.pos, m);
        }
        let Some((name, sides, pos)) = first else {
            let Some((name, pos)) = circle else {
                return Error::new("these conditions wait for each other");
            };
            let m = format!(
                "this `or` needs a value for `{name}`, and the `or` that gives one needs a value \
                 from this one: put both in one, with a side for each case"
            );
            return Error::at(pos, m);
        };
        let anywhere = sides
            .iter()
            .any(|s| gives(s, &Names::new()).contains(&name));
        let m = match (anywhere, name.starts_with('_')) {
            (false, _) => {
                format!("`{name}` has no value: use it in a condition that isn't under `not`")
            }
            (true, true) => format!("`{name}` has no value on one side of this `or`"),
            (true, false) => format!(
                "`{name}` has no value on one side of this `or`: give it one there too, or, if \
                 it matters only on the other side, call it `_{name}`"
            ),
        };
        Error::at(pos, m)
    }

    /// `N = count(Q | …)` becomes a relation of what is to be counted, one of the numbers, and
    /// here a condition that reads the number, or that there is none, and N is 0. Returns
    /// whether it is done.
    fn replace_group(&mut self, i: usize, rules: &mut BTreeMap<String, Vec<Rule>>) -> Result<bool> {
        let Literal::Group(out, g) = self.all[i].clone() else {
            return Ok(true);
        };
        self.no_sums(&format!("{}(… | …)", g.agg.name()), g.pos)?;
        let per = !g.per.is_empty();
        let (shared, body): (Vec<String>, _) = match per {
            true => (g.per.clone(), g.inside.clone()),
            false => {
                let shared: Names = self.shared(i).into_iter().filter(|n| *n != out).collect();
                let body = self.with(&g.inside, &shared);
                (shared.into_iter().collect(), body)
            }
        };
        let late = self.is_late(&body);
        let keys = || shared.iter().cloned().map(Term::Var).map(|t| (None, t));
        let what = g.what.iter().cloned().map(|t| (None, t));
        let of = self.helper(OF, keys().chain(what).collect(), vec![body], g.pos, rules)?;
        // Each of them is one row now, however many ways there are to find it.
        let value = Term::Var("_value#0".into());
        let mut read = of.clone();
        for a in read.args.iter_mut().skip(shared.len()) {
            a.term = Term::Any;
        }
        let of_it = match g.agg {
            Agg::Count => Term::Any,
            _ => {
                read.args[shared.len()].term = value.clone();
                value
            }
        };
        let all = keys().chain([(Some(g.agg), of_it)]).collect();
        let number = self.helper(COUNT, all, vec![vec![Literal::Is(read)]], g.pos, rules)?;
        if late {
            self.later.extend([of.name, number.name.clone()]);
        }
        let read = |t: Term| {
            let mut a = number.clone();
            for a in &mut a.args {
                a.agg = None;
            }
            if let Some(last) = a.args.last_mut() {
                last.term = t;
            }
            a
        };
        let it = Literal::Is(read(Term::Var(out.clone())));
        self.names[i] = shared.iter().cloned().chain([out.clone()]).collect();
        if per || !matches!(g.agg, Agg::Count | Agg::Sum) {
            self.all[i] = it;
            for n in &self.names[i] {
                self.known.entry(n.clone()).or_insert(i);
            }
            return Ok(true);
        }
        let zero = Term::Const(Value::Int(0));
        let none = vec![
            Literal::Not(read(Term::Any)),
            Literal::Compare(Op::Eq, Term::Var(out), zero, g.pos),
        ];
        self.all[i] = Literal::Or(vec![vec![it], none], g.pos);
        Ok(false)
    }

    /// `… top 3 by E per K`: those whose E isn't smaller than the smallest of the 3 largest. A row
    /// that has several, since they come from something that it doesn't show, counts once, with
    /// its largest.
    fn replace_top(
        &mut self,
        i: usize,
        t: Top,
        rules: &mut BTreeMap<String, Vec<Rule>>,
    ) -> Result<()> {
        self.no_sums("top", t.pos)?;
        let given = gives(&t.inside, &Names::new());
        if let Some(n) = t.per.iter().find(|n| !given.contains(*n)) {
            let m = format!("`{n}` has no value before the `top`, so there is nothing to go by");
            return Err(Error::at(t.pos, m));
        }
        // What a question would show makes the rows that we count.
        let mut rows = shown(&t.inside);
        rows.extend(t.per.iter().cloned());
        let mut names = self.shared(i);
        names.retain(|n| given.contains(n));
        names.extend(rows.iter().cloned());
        // A question shows them in the order they are written.
        let mut order: Vec<String> = Vec::new();
        for mut l in t.inside.clone() {
            l.each_name(&mut |n| {
                if names.contains(n) && !order.contains(n) {
                    order.push(n.clone());
                }
            });
        }
        let [by, least] = ["_by#0", "_least#0"].map(|v| Term::Var(v.into()));
        let var = |n: &String| (None, Term::Var(n.clone()));
        let late = self.is_late(&t.inside);
        // Then a row has only one.
        let mut from = Names::new();
        vars(&t.by, &mut from);
        let only = from.is_subset(&rows);
        let args = order.iter().map(var).chain([(None, t.by)]).collect();
        let mut all = self.helper(TOP, args, vec![t.inside], t.pos, rules)?;
        if let Some(a) = all.args.last_mut() {
            a.term = by.clone();
        }
        let one = match names == rows && only {
            true => all.clone(),
            false => {
                let agg = (!only).then_some(Agg::Max);
                let shown = order.iter().filter(|n| rows.contains(*n)).map(var);
                let args = shown.chain([(agg, by.clone())]).collect();
                let body = vec![vec![Literal::Is(all.clone())]];
                let mut one = self.helper(TOP, args, body, t.pos, rules)?;
                one.args.iter_mut().for_each(|a| a.agg = None);
                one
            }
        };
        let mut read = one.clone();
        for a in &mut read.args {
            let kept = |v: &String| t.per.contains(v) || Term::Var(v.clone()) == by;
            if matches!(&a.term, Term::Var(v) if !kept(v)) {
                a.term = Term::Any;
            }
        }
        let agg = if t.n == 1 { Agg::Max } else { Agg::Nth(t.n) };
        let args = t
            .per
            .iter()
            .map(var)
            .chain([(Some(agg), by.clone())])
            .collect();
        let mut nth = self.helper(COUNT, args, vec![vec![Literal::Is(read)]], t.pos, rules)?;
        for a in &mut nth.args {
            a.agg = None;
        }
        if let Some(a) = nth.args.last_mut() {
            a.term = least.clone();
        }
        if late {
            let names = [&all, &one, &nth].map(|a| a.name.clone());
            self.later.extend(names);
        }
        let mut more = vec![Literal::Is(nth), Literal::Compare(Op::Ge, by, least, t.pos)];
        // With the largest for each.
        if names != rows && !only {
            more.push(Literal::Is(one.clone()));
        }
        self.all[i] = Literal::Is(if names == rows { one } else { all });
        self.names[i] = names_of(&self.all[i]);
        for l in more {
            for n in names_of(&l) {
                *self.times.entry(n).or_default() += 1;
            }
            self.names.push(names_of(&l));
            self.all.push(l);
        }
        for n in &self.names[i] {
            self.known.entry(n.clone()).or_insert(i);
        }
        Ok(())
    }

    fn replace_or(&mut self, i: usize, rules: &mut BTreeMap<String, Vec<Rule>>) -> Result<()> {
        let all_known = self.names[i].iter().all(|n| self.is_known(n));
        if all_known && compares(&self.all[i]) {
            return Ok(());
        }
        let shared = self.shared(i);
        let Literal::Or(sides, pos) = &self.all[i] else {
            return Ok(());
        };
        let pos = *pos;
        self.no_sums("or", pos)?;
        let bodies: Vec<Vec<Literal>> = sides.iter().map(|s| self.with(s, &shared)).collect();
        let late = bodies.iter().any(|b| self.is_late(b));
        let atom = self.relation(OR, &shared, bodies, pos, rules)?;
        if late {
            self.later.insert(atom.name.clone());
        }
        self.all[i] = Literal::Is(atom);
        if !late
            && self
                .known
                .values()
                .any(|i| self.is_late(&self.all[*i..=*i]))
        {
            // It may give a name that so far came from our own relation.
            self.known.clear();
            self.atoms();
        }
        for n in shared {
            self.known.entry(n).or_insert(i);
        }
        Ok(())
    }

    fn nots(&mut self, rules: &mut BTreeMap<String, Vec<Rule>>) -> Result<()> {
        for i in 0..self.all.len() {
            let Literal::Without(inside, pos) = &self.all[i] else {
                continue;
            };
            let (shared, pos) = (self.shared(i), *pos);
            if let Some(n) = shared.iter().find(|n| !self.is_known(n)) {
                let m = format!(
                    "`{n}` has no value outside of this `not (…)`: use it in a condition that \
                     isn't under `not`, or give it another name in here"
                );
                return Err(Error::at(pos, m));
            }
            let all_known = self.names[i].iter().all(|n| self.is_known(n));
            if all_known && compares(&self.all[i]) {
                continue;
            }
            self.no_sums("not (…)", pos)?;
            let body = self.with(inside, &shared);
            let atom = self.relation(NOT, &shared, vec![body], pos, rules)?;
            self.all[i] = Literal::Not(atom);
        }
        Ok(())
    }

    fn no_sums(&self, what: &str, pos: Pos) -> Result<()> {
        if !self.around.sums {
            return Ok(());
        }
        let m = format!(
            "in a rule with a sum or count, `{what}` can only compare values that the rule has \
             anyway: put the conditions in a rule of their own, and read that here"
        );
        Err(Error::at(pos, m))
    }

    /// `inside`, with those of our conditions that give its shared names a value. Not for names
    /// that a relation in there gives. A comparison there isn't enough: in `D = "2026-12-31"`,
    /// only the outside knows that D is a date.
    fn with(&self, inside: &[Literal], shared: &Names) -> Vec<Literal> {
        let atoms = inside.iter().filter_map(|l| match l {
            Literal::Is(a) => Some(given_by(a)),
            _ => None,
        });
        let own: Names = atoms.flatten().cloned().collect();
        let mut open: Vec<String> = shared.difference(&own).cloned().collect();
        let mut look = Names::new();
        texts(inside, &mut look);
        let (mut needed, mut take) = (Names::new(), BTreeSet::new());
        while let Some(n) = open.pop() {
            let Some(from) = self.known.get(&n).filter(|_| needed.insert(n.clone())) else {
                continue;
            };
            if take.insert(*from) {
                match &self.all[*from] {
                    // The score of a `match` needs its text.
                    Literal::Is(a) if a.name == MATCH => {
                        texts(std::slice::from_ref(&self.all[*from]), &mut look);
                        open.extend(self.names[*from].iter().cloned());
                    }
                    Literal::Is(_) => {}
                    l => open.extend(names_of(l)),
                }
            }
        }
        // `match` looks for a column that can be searched, so it gets all there are.
        for n in &look {
            for (i, l) in self.all.iter().enumerate() {
                if matches!(l, Literal::Is(a) if given_by(a).any(|v| v == n)) {
                    take.insert(i);
                    needed.insert(n.clone());
                }
            }
        }
        let taken = take.iter().map(|i| {
            let mut l = self.all[*i].clone();
            if let Literal::Is(a) = &mut l {
                if a.name != MATCH {
                    for a in &mut a.args {
                        // Nothing in here asks for the others. Without those that stand in here
                        // too, it would be for all values of one with all of the other.
                        let asked = |v: &String| needed.contains(v) || shared.contains(v);
                        if matches!(&a.term, Term::Var(v) if !asked(v)) {
                            a.term = Term::Any;
                        }
                    }
                }
            }
            l
        });
        taken.chain(inside.iter().cloned()).collect()
    }

    /// The atom for a new relation with a rule for each of `bodies`.
    fn relation(
        &self,
        sign: &str,
        shared: &Names,
        bodies: Vec<Vec<Literal>>,
        pos: Pos,
        rules: &mut BTreeMap<String, Vec<Rule>>,
    ) -> Result<Atom> {
        let args = shared.iter().map(|n| (None, Term::Var(n.clone())));
        self.helper(sign, args.collect(), bodies, pos, rules)
    }

    fn helper(
        &self,
        sign: &str,
        args: Vec<(Option<Agg>, Term)>,
        mut bodies: Vec<Vec<Literal>>,
        pos: Pos,
        rules: &mut BTreeMap<String, Vec<Rule>>,
    ) -> Result<Atom> {
        let mut needed = Names::new();
        args.iter().for_each(|(_, t)| vars(t, &mut needed));
        let around = Around {
            needed,
            later: self.later.clone(),
            ..Around::default()
        };
        for b in &mut bodies {
            flatten(b, &around, rules)?;
        }
        let arg = |(agg, term)| Arg {
            column: None,
            agg,
            term,
            pos,
        };
        let mut args: Vec<Arg> = args.into_iter().map(arg).collect();
        if args.is_empty() {
            // Just yes or no, but a relation needs a column.
            args.push(arg((None, Term::Const(Value::Int(1)))));
        }
        let mut head = Atom {
            name: String::new(),
            path: None,
            args,
            pos,
        };
        // The same brackets in several places share one relation, and it's called the same
        // whatever else the program has.
        head.name = format!("{sign}{}", digest(&head, &bodies));
        let rule = |body| Rule {
            head: head.clone(),
            body,
            property: false,
        };
        let new = bodies.into_iter().map(rule).collect();
        rules.entry(head.name.clone()).or_insert(new);
        Ok(head)
    }
}

/// 32 hexadecimal digits for what they say, wherever they stand.
fn digest(head: &Atom, bodies: &[Vec<Literal>]) -> String {
    let mut all = vec![vec![Literal::Is(head.clone())]];
    all.extend(bodies.iter().cloned());
    all.iter_mut().flatten().for_each(Literal::forget_places);
    let text = format!("{all:?}");
    [0u8, 1]
        .map(|seed| {
            let mut h = DefaultHasher::new();
            (seed, &text).hash(&mut h);
            format!("{:016x}", h.finish())
        })
        .concat()
}
