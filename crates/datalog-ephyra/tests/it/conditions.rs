// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Conditions inside conditions: `not (…)`, `(… or …)` and `1 <= X <= 5`, against a plain
//! evaluator over sets.
//!
//! What they mean is written down in `docs/research_notes/constraints-and-changes.md`. In short:
//!
//! - A bracket's *shared* names are those that also stand outside of it, in any other part
//!   around it or in what is asked for. All others are its own.
//! - Outside of a `not (…)`, its shared names need a value. It holds if the inside has no match
//!   for them.
//! - Every side of an `or` gives those of its shared names that have no value without it. It
//!   matches once for each choice of values, however many sides hold.
//! - `=` compares if both sides have a value. If one is a name without, it gets the value.
//! - A comparison without a value isn't true: with null, or divided by zero.
//! - `T.n` is what the row `T` of `t` has in `n`, looked up where it stands: no value if there
//!   is no such row or it is null. `T` needs a value from elsewhere. `t[3]` has a value if there
//!   is such a row. `T.n is null` holds if there is a row, or for a property from rules a `T`,
//!   without a value.
//! - Numbers have no limit. The engine may give an error where one gets too large, but never
//!   another answer.
//!
//! The evaluator goes by these, and knows nothing of helper rules, which is how the engine does
//! it. Fixed cases are also written out as rules by hand, and with their answers.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::ops::ControlFlow;
use std::process::{Command, Stdio};

use ephyra::{classify, signature, Source};
use mentat_datalog::{Answer, ConstraintState, Db, Value};
use mentat_turso_conn::TursoConn;

pub type Name = &'static str;
pub type Names = BTreeSet<Name>;
/// A null is `None`.
pub type Row = Vec<Option<i64>>;
pub type Facts = BTreeMap<Name, BTreeSet<Row>>;
/// Without a limit for numbers, or almost.
pub type Env = BTreeMap<Name, i128>;

#[derive(Clone, Debug, PartialEq)]
pub enum E {
    Var(Name),
    Const(i64),
    /// `$name`, and what it is.
    Param(Name, i64),
    Calc(char, Box<E>, Box<E>),
    /// `T.n`, or `T.plus[2]`.
    Dot(Box<E>, Name, Option<Box<E>>),
    /// `t[3]`
    At(Box<E>),
    /// `far[T].n`
    Far(Box<E>),
    /// `count(X | …)`, or `sum`, `min` or `max` of the first of several. The names are those that
    /// mean something only in there, which `scoped` finds out.
    Of(Name, Vec<E>, Vec<C>, Names),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Arg {
    Any,
    Null,
    Is(E),
}

/// One part of a condition.
#[derive(Clone, Debug, PartialEq)]
pub enum C {
    /// `name(…)`, or `name+(…)`.
    Is(Name, Vec<Arg>),
    /// `not name(…)`.
    No(Name, Vec<Arg>),
    /// `A < B`, or `A < B <= C`.
    Cmp(E, Vec<(&'static str, E)>),
    Not(Vec<C>),
    Or(Vec<Vec<C>>),
    /// `T: t`
    Kind(E),
    /// `T.n is null`
    Null(E),
    /// `t[3]`
    There(E),
}

// ---- Writing them down

fn value(s: &'static str) -> E {
    let inside = |s: &'static str| {
        let (_, s) = s.split_once('[').unwrap();
        Box::new(value(s.strip_suffix(']').unwrap()))
    };
    if let Some((of, name)) = s.rsplit_once('.') {
        return match of.strip_prefix("far[") {
            Some(_) if name == "n" => E::Far(inside(of)),
            _ => match name.split_once('[') {
                Some((base, _)) => E::Dot(value(of).into(), base, Some(inside(name))),
                None => E::Dot(value(of).into(), name, None),
            },
        };
    }
    if s.starts_with("t[") {
        return E::At(inside(s));
    }
    match s.parse() {
        Ok(n) => E::Const(n),
        Err(_) => E::Var(s),
    }
}

/// `edge X _` for `edge(X, _)`.
pub fn is(s: &'static str) -> C {
    let mut words = s.split(' ');
    let name = words.next().unwrap();
    let arg = |w| match w {
        "_" => Arg::Any,
        "null" => Arg::Null,
        w => Arg::Is(value(w)),
    };
    C::Is(name, words.map(arg).collect())
}

fn no(s: &'static str) -> C {
    match is(s) {
        C::Is(name, args) => C::No(name, args),
        _ => unreachable!(),
    }
}

/// `1 <= X + 1 <= 5`. Calculations have one step.
pub fn cmp(s: &'static str) -> C {
    let mut words = s.split(' ').peekable();
    let mut side = || {
        let a = value(words.next().unwrap());
        match words.next_if(|w| ["+", "-", "*", "/"].contains(w)) {
            None => (a, words.next()),
            Some(op) => {
                let b = value(words.next().unwrap());
                let op = op.chars().next().unwrap();
                (E::Calc(op, a.into(), b.into()), words.next())
            }
        }
    };
    let (first, mut op) = side();
    let mut rest = Vec::new();
    while let Some(o) = op {
        let (e, next) = side();
        rest.push((o, e));
        op = next;
    }
    C::Cmp(first, rest)
}

/// `N = count(X, Y | …)` for `of("N = count X Y", …)`.
fn of(s: &'static str, inside: Vec<C>) -> C {
    let mut words = s.split(' ');
    let mut next = || words.next().unwrap();
    let (first, op, agg) = (value(next()), next(), next());
    let what = words.map(value).collect();
    C::Cmp(first, vec![(op, E::Of(agg, what, inside, Names::new()))])
}

impl E {
    pub fn show(&self) -> String {
        match self {
            E::Var(v) => v.to_string(),
            E::Const(n) => n.to_string(),
            E::Param(p, _) => format!("${p}"),
            E::Calc(op, a, b) => format!("({} {op} {})", a.show(), b.show()),
            E::Dot(of, name, None) => format!("{}.{name}", of.show()),
            E::Dot(of, name, Some(k)) => format!("{}.{name}[{}]", of.show(), k.show()),
            E::At(k) => format!("t[{}]", k.show()),
            E::Far(k) => format!("far[{}].n", k.show()),
            E::Of(agg, what, inside, _) => {
                let what: Vec<String> = what.iter().map(E::show).collect();
                format!("{agg}({} | {})", what.join(", "), show(inside))
            }
        }
    }
}

pub fn show(parts: &[C]) -> String {
    let atom = |name: &str, args: &[Arg]| {
        let arg = |a: &Arg| match a {
            Arg::Any => "_".to_string(),
            Arg::Null => "null".to_string(),
            Arg::Is(e) => e.show(),
        };
        let args: Vec<String> = args.iter().map(arg).collect();
        format!("{name}({})", args.join(", "))
    };
    let one = |c: &C| match c {
        C::Is(name, args) => atom(name, args),
        C::No(name, args) => format!("not {}", atom(name, args)),
        C::Cmp(a, rest) => {
            let rest = rest.iter().map(|(op, e)| format!(" {op} {}", e.show()));
            a.show() + &rest.collect::<String>()
        }
        C::Not(inside) => format!("not ({})", show(inside)),
        C::Kind(e) => format!("{}: t", e.show()),
        C::Null(e) => format!("{} is null", e.show()),
        C::There(e) => e.show(),
        C::Or(sides) => {
            let side = |s: &Vec<C>| match s.len() {
                1 => show(s),
                _ => format!("({})", show(s)),
            };
            let sides: Vec<String> = sides.iter().map(side).collect();
            format!("({})", sides.join(" or "))
        }
    };
    parts.iter().map(one).collect::<Vec<_>>().join(", ")
}

// ---- Which names have a value where

pub fn names_in(e: &E, out: &mut Names) {
    match e {
        E::Var(v) => {
            out.insert(v);
        }
        E::Const(_) | E::Param(..) => {}
        E::Calc(_, a, b) => {
            names_in(a, out);
            names_in(b, out);
        }
        E::Dot(of, _, key) => {
            names_in(of, out);
            key.iter().for_each(|k| names_in(k, out));
        }
        E::At(k) | E::Far(k) => names_in(k, out),
        E::Of(_, what, inside, own) => {
            let mut all = names(inside);
            what.iter().for_each(|e| names_in(e, &mut all));
            out.extend(all.difference(own));
        }
    }
}

/// The terms of a condition, but not those in its brackets.
fn terms(c: &mut C) -> Vec<&mut E> {
    let args = |args| -> Vec<&mut E> {
        let args: &mut Vec<Arg> = args;
        let is = args.iter_mut().filter_map(|a| match a {
            Arg::Is(e) => Some(e),
            _ => None,
        });
        is.collect()
    };
    match c {
        C::Is(_, all) | C::No(_, all) => args(all),
        C::Cmp(a, rest) => std::iter::once(a)
            .chain(rest.iter_mut().map(|(_, e)| e))
            .collect(),
        C::Kind(e) | C::Null(e) | C::There(e) => vec![e],
        C::Not(_) | C::Or(_) => Vec::new(),
    }
}

/// Each count in it, but not those in others.
fn counts_in<'a>(e: &'a mut E, out: &mut Vec<&'a mut E>) {
    match e {
        E::Of(..) => out.push(e),
        E::Var(_) | E::Const(_) | E::Param(..) => {}
        E::Calc(_, a, b) => {
            counts_in(a, out);
            counts_in(b, out);
        }
        E::Dot(of, _, key) => {
            counts_in(of, out);
            key.iter_mut().for_each(|k| counts_in(k, out));
        }
        E::At(k) | E::Far(k) => counts_in(k, out),
    }
}

/// Those of a condition, without the ones in its brackets.
fn counts(c: &mut C) -> Vec<&mut E> {
    let mut out = Vec::new();
    for e in terms(c) {
        counts_in(e, &mut out);
    }
    out
}

/// And with them.
fn all_counts(c: &mut C) -> Vec<&mut E> {
    match c {
        C::Not(inside) => inside.iter_mut().flat_map(all_counts).collect(),
        C::Or(sides) => sides.iter_mut().flatten().flat_map(all_counts).collect(),
        c => counts(c),
    }
}

/// The names outside of all counts.
pub fn outer(parts: &[C]) -> Names {
    let mut parts = parts.to_vec();
    for c in &mut parts {
        all_counts(c).into_iter().for_each(|e| *e = E::Const(0));
    }
    names(&parts)
}

fn renamed(e: &mut E, new: &BTreeMap<Name, Name>) {
    match e {
        E::Var(x) => *x = new.get(x).unwrap_or(x),
        E::Const(_) | E::Param(..) => {}
        E::Calc(_, a, b) => {
            renamed(a, new);
            renamed(b, new);
        }
        E::Dot(of, _, key) => {
            renamed(of, new);
            key.iter_mut().for_each(|k| renamed(k, new));
        }
        E::At(k) | E::Far(k) => renamed(k, new),
        E::Of(_, what, inside, _) => {
            what.iter_mut().for_each(|e| renamed(e, new));
            all_renamed(inside, new);
        }
    }
}

fn all_renamed(parts: &mut [C], new: &BTreeMap<Name, Name>) {
    for c in parts {
        match c {
            C::Not(inside) => all_renamed(inside, new),
            C::Or(sides) => sides.iter_mut().for_each(|s| all_renamed(s, new)),
            c => terms(c).into_iter().for_each(|e| renamed(e, new)),
        }
    }
}

/// A new name each time, the same ones in each run.
fn another(x: Name, n: usize) -> Name {
    thread_local! {
        static MADE: std::cell::RefCell<BTreeMap<(Name, usize), Name>> = Default::default();
    }
    MADE.with_borrow_mut(|all| {
        let new = || Box::leak(format!("{x}'{n}").into_boxed_str()) as Name;
        *all.entry((x, n)).or_insert_with(new)
    })
}

/// With other names for those that stand only in one count: they mean something only there.
pub fn scoped(parts: &[C], around: &Names) -> Vec<C> {
    fn each(parts: &mut [C], around: &Names, n: &mut usize) {
        for c in parts {
            for e in all_counts(c) {
                one(e, around, n);
            }
        }
    }
    fn one(e: &mut E, around: &Names, n: &mut usize) {
        let E::Of(_, what, inside, own) = e else {
            unreachable!()
        };
        // They have been here before.
        if !own.is_empty() {
            return;
        }
        *n += 1;
        let asked = C::Is("", what.iter().cloned().map(Arg::Is).collect());
        let mut all = outer(inside);
        all.extend(outer(&[asked]));
        let mine = all.difference(around);
        let new: BTreeMap<Name, Name> = mine.map(|x| (*x, another(x, *n))).collect();
        what.iter_mut().for_each(|e| renamed(e, &new));
        all_renamed(inside, &new);
        own.extend(new.values());
        let around: Names = around.union(own).copied().collect();
        each(inside, &around, n);
        for e in what {
            let mut inner = Vec::new();
            counts_in(e, &mut inner);
            inner.into_iter().for_each(|e| one(e, &around, n));
        }
    }
    let around = outer(parts).union(around).copied().collect();
    let mut parts = parts.to_vec();
    each(&mut parts, &around, &mut 0);
    parts
}

/// The same for conditions with values beside them, such as those of a change.
pub fn scoped_with(parts: &[C], values: Vec<&mut E>) -> Vec<C> {
    let beside = C::No("", values.iter().map(|e| Arg::Is((**e).clone())).collect());
    let mut all = parts.to_vec();
    all.push(beside);
    let mut all = scoped(&all, &Names::new());
    let mut beside = all.pop().unwrap();
    for (e, new) in values.into_iter().zip(terms(&mut beside)) {
        *e = new.clone();
    }
    all
}

/// All names in it, also deep inside.
pub fn names<'a>(parts: impl IntoIterator<Item = &'a C>) -> Names {
    let mut out = Names::new();
    for c in parts {
        match c {
            C::Is(_, args) | C::No(_, args) => {
                for a in args {
                    if let Arg::Is(e) = a {
                        names_in(e, &mut out);
                    }
                }
            }
            C::Cmp(a, rest) => {
                names_in(a, &mut out);
                rest.iter().for_each(|(_, e)| names_in(e, &mut out));
            }
            C::Not(inside) => out.extend(names(inside)),
            C::Or(sides) => out.extend(sides.iter().flat_map(names)),
            C::Kind(e) | C::Null(e) | C::There(e) => names_in(e, &mut out),
        }
    }
    out
}

/// The names that a relation gives a value.
fn direct(c: &C) -> Names {
    let var = |e: &E| match e {
        E::Var(v) => Some(*v),
        _ => None,
    };
    match c {
        C::Is(_, args) => {
            let all = args.iter().filter_map(|a| match a {
                Arg::Is(e) => var(e),
                _ => None,
            });
            all.collect()
        }
        C::Kind(e) => var(e).into_iter().collect(),
        _ => Names::new(),
    }
}

/// `X = …`, both ways round, if this is one.
fn gives(c: &C) -> Vec<(Name, &E)> {
    let mut out = Vec::new();
    if let C::Cmp(a, rest) = c {
        if let [("=", b)] = rest.as_slice() {
            for (x, e) in [(a, b), (b, a)] {
                if let E::Var(x) = x {
                    out.push((*x, e));
                }
            }
        }
    }
    out
}

/// What has a value after these, if `known` has one before.
pub fn given<'a>(parts: impl Iterator<Item = &'a C> + Clone, known: &Names) -> Names {
    let mut known = known.clone();
    loop {
        let before = known.len();
        for c in parts.clone() {
            match c {
                C::Is(..) | C::Kind(_) => known.extend(direct(c)),
                C::Cmp(..) => {
                    for (x, e) in gives(c) {
                        let mut from = Names::new();
                        names_in(e, &mut from);
                        if from.is_subset(&known) {
                            known.insert(x);
                        }
                    }
                }
                C::Or(sides) => {
                    let mut each = sides.iter().map(|s| given(s.iter(), &known));
                    let first = each.next().unwrap();
                    let all = each.fold(first, |a, b| a.intersection(&b).copied().collect());
                    known.extend(all);
                }
                C::No(..) | C::Not(_) | C::Null(_) | C::There(_) => {}
            }
        }
        if known.len() == before {
            return known;
        }
    }
}

fn others(parts: &[C], i: usize) -> impl Iterator<Item = &C> + Clone {
    let rest = parts.iter().enumerate();
    rest.filter(move |(j, _)| *j != i).map(|(_, c)| c)
}

/// The names that part `i` shares with the rest and with `outside`.
fn shared(parts: &[C], i: usize, outside: &Names) -> Names {
    let around: Names = names(others(parts, i)).union(outside).copied().collect();
    names([&parts[i]]).intersection(&around).copied().collect()
}

/// Whether each name has a value where it needs one, or the first that has none.
pub fn makes_sense(parts: &[C], outside: &Names, known: &Names) -> Result<(), Name> {
    let around = outside.union(known).copied().collect();
    let done = has_values(&scoped(parts, &around), outside, known);
    done.map_err(|x| x.split('\'').next().unwrap())
}

fn has_values(parts: &[C], outside: &Names, known: &Names) -> Result<(), Name> {
    let all = given(parts.iter(), known);
    let need = |names: &Names, have: &Names| match names.difference(have).next() {
        Some(x) => Err(*x),
        None => Ok(()),
    };
    need(outside, &all)?;
    for (i, c) in parts.iter().enumerate() {
        for e in counts(&mut c.clone()) {
            let from = names([&C::There(e.clone())]);
            need(&from, &all)?;
            let E::Of(_, what, inside, _) = e else {
                unreachable!()
            };
            let mut asked = from.clone();
            what.iter().for_each(|e| names_in(e, &mut asked));
            // What it takes needs a value from in there.
            let args = what.iter().cloned().map(Arg::Is).collect();
            let mut inside = inside.clone();
            inside.push(C::No("", args));
            has_values(&inside, &asked, &from)?;
        }
        match c {
            C::Is(..) | C::Kind(_) | C::Null(_) | C::There(_) | C::No(..) | C::Cmp(..) => {
                need(&names([c]), &all)?;
            }
            C::Not(inside) => {
                let shared = shared(parts, i, outside);
                need(&shared, &all)?;
                has_values(inside, &shared, &shared)?;
            }
            C::Or(_) => {}
        }
    }
    // Some order has to work: each `or` can use what the ones before it give.
    let flat = parts.iter().filter(|c| !matches!(c, C::Or(_)));
    let mut have = given(flat.clone(), known);
    let mut open: Vec<usize> = (0..parts.len()).collect();
    open.retain(|i| matches!(parts[*i], C::Or(_)));
    while !open.is_empty() {
        let mut first = None;
        let next = open.iter().position(|i| {
            let C::Or(sides) = &parts[*i] else {
                unreachable!()
            };
            let shared = shared(parts, *i, outside);
            let from: Names = shared.intersection(&have).copied().collect();
            let all = sides.iter().try_for_each(|s| has_values(s, &shared, &from));
            all.map_err(|x| first.get_or_insert(x)).is_ok()
        });
        let Some(next) = next else {
            return Err(first.unwrap());
        };
        have.extend(shared(parts, open.remove(next), outside));
        have = given(flat.clone(), &have);
    }
    Ok(())
}

/// What a question shows: its names that have a place outside of every `not`. Those that start
/// with `_` are left out.
pub fn columns(parts: &[C]) -> Names {
    let mut out = Names::new();
    for c in parts {
        match c {
            C::Is(..) | C::Kind(_) => out.extend(direct(c)),
            C::Cmp(..) => out.extend(gives(c).iter().map(|(x, _)| *x)),
            C::Or(sides) => out.extend(sides.iter().flat_map(|s| columns(s))),
            C::No(..) | C::Not(_) | C::Null(_) | C::There(_) => {}
        }
    }
    out.retain(|x| !x.starts_with('_'));
    out
}

// ---- What matches

/// Mistakes that the fixed cases must notice.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Bug {
    /// Inside a `not (…)`, a shared name may be anyone.
    LosesConnection,
    /// `k(X, _)` doesn't see a row with a null.
    NullIsNoRow,
    /// A null is 0.
    NullIsZero,
    /// Without a value, a comparison is true.
    NoValueIsTrue,
    /// Of an `or`, only the first side that holds counts.
    FirstSide,
    /// `T.n is null` also holds if there is no `T`.
    MissingIsNull,
    /// `t[9]` has a value though there is no such row.
    AnyKey,
    /// A count takes each way to find something.
    CountsTwice,
    /// Or has no value if there is nothing.
    NoZero,
}

pub struct World<'a> {
    facts: &'a Facts,
    /// Even for the evaluator, so its answer may be wrong.
    pub too_large: Cell<bool>,
    bug: Option<Bug>,
}

impl World<'_> {
    pub fn new(facts: &Facts) -> World<'_> {
        World {
            facts,
            too_large: Cell::new(false),
            bug: None,
        }
    }

    fn column(&self, id: i128, i: usize) -> Option<Option<i128>> {
        let rows = self.rows("t");
        let row = rows.iter().find(|r| r[0].map(i128::from) == Some(id))?;
        Some(row[i].map(i128::from))
    }

    fn is_null(&self, e: &E, env: &Env) -> bool {
        let E::Dot(of, name, _) = e else {
            panic!("{}", e.show())
        };
        let missing = self.bug == Some(Bug::MissingIsNull);
        let Some(id) = self.calc(of, env) else {
            return missing;
        };
        match *name {
            "n" => self.column(id, 1).map_or(missing, |v| v.is_none()),
            "up" => self.column(id, 2).map_or(missing, |v| v.is_none()),
            _ => self.calc(e, env).is_none(),
        }
    }

    /// Nothing if it's divided by zero, or if there is no such value.
    pub fn calc(&self, e: &E, env: &Env) -> Option<i128> {
        match e {
            E::Var(v) => Some(env[v]),
            E::Const(n) | E::Param(_, n) => Some((*n).into()),
            E::At(k) => {
                let id = self.calc(k, env)?;
                let there = self.column(id, 0).is_some() || self.bug == Some(Bug::AnyKey);
                there.then_some(id)
            }
            E::Far(k) => {
                let mut id = self.calc(k, env)?;
                let mut seen = BTreeSet::new();
                while seen.insert(id) {
                    match self.column(id, 2)? {
                        Some(up) => id = up,
                        None => return Some(seen.len() as i128 - 1),
                    }
                }
                None
            }
            E::Dot(of, name, key) => {
                let id = self.calc(of, env)?;
                let n = || self.column(id, 1).flatten();
                match *name {
                    "id" => self.column(id, 0).flatten(),
                    "n" => n(),
                    "up" => self.column(id, 2).flatten(),
                    "twice" => n().map(|n| n * 2),
                    "side" => n().map(|n| if n > 1 { 1 } else { 2 }),
                    "plus" => {
                        let k = self.calc(key.as_ref().unwrap(), env)?;
                        let p = self.rows("p").contains(&vec![Some(k.try_into().ok()?)]);
                        (p && self.column(id, 0).is_some()).then_some(k + 1)
                    }
                    name => panic!("{name}"),
                }
            }
            E::Of(agg, what, inside, _) => {
                let mut asked = Names::new();
                names_in(e, &mut asked);
                let from: Env = asked.iter().map(|x| (*x, env[x])).collect();
                what.iter().for_each(|e| names_in(e, &mut asked));
                let all = self.matching(inside, &asked, &from);
                let one = |env: &Env| what.iter().map(|e| self.calc(e, env)).collect();
                let all: Vec<Option<Vec<i128>>> = all.iter().map(one).collect();
                self.total(agg, all.into_iter().flatten())
            }
            E::Calc(op, a, b) => {
                let (a, b) = (self.calc(a, env)?, self.calc(b, env)?);
                let out = match op {
                    '+' => a.checked_add(b),
                    '-' => a.checked_sub(b),
                    '*' => a.checked_mul(b),
                    '/' if b == 0 => return None,
                    '/' => a.checked_div(b),
                    op => panic!("{op}"),
                };
                if out.is_none() {
                    self.too_large.set(true);
                }
                out
            }
        }
    }

    /// The number of different ones, or a value from the first of each.
    pub fn total(&self, agg: &str, all: impl Iterator<Item = Vec<i128>>) -> Option<i128> {
        let twice = self.bug == Some(Bug::CountsTwice);
        let mut rows: Vec<Vec<i128>> = all.collect();
        rows.sort();
        if !twice {
            rows.dedup();
        }
        if rows.is_empty() && self.bug == Some(Bug::NoZero) {
            return None;
        }
        let first = rows.iter().map(|r| r[0]);
        match agg {
            "count" => Some(rows.len() as i128),
            "sum" => first.reduce(|a, b| a.checked_add(b).unwrap()).or(Some(0)),
            "min" => first.min(),
            "max" => first.max(),
            agg => panic!("{agg}"),
        }
    }

    fn compares(&self, op: &str, a: &E, b: &E, env: &Env) -> bool {
        let (Some(a), Some(b)) = (self.calc(a, env), self.calc(b, env)) else {
            return false;
        };
        match op {
            "=" => a == b,
            "!=" => a != b,
            "<" => a < b,
            "<=" => a <= b,
            ">" => a > b,
            ">=" => a >= b,
            op => panic!("{op}"),
        }
    }

    fn rows(&self, name: &str) -> BTreeSet<Row> {
        match name {
            "r" => return self.rows("e+"),
            "s" => {
                return self
                    .rows("p")
                    .difference(&self.rows("q"))
                    .cloned()
                    .collect()
            }
            _ => {}
        }
        let Some(name) = name.strip_suffix('+') else {
            return self.facts.get(name).cloned().unwrap_or_default();
        };
        let steps = self.rows(name);
        let mut all = steps.clone();
        loop {
            let more = all.iter().flat_map(|a| {
                let next = steps.iter().filter(|b| b[0] == a[1]);
                next.map(|b| vec![a[0], b[1]])
            });
            let more: Vec<Row> = more.collect();
            let before = all.len();
            all.extend(more);
            if all.len() == before {
                return all;
            }
        }
    }

    /// `env` with what each matching row adds.
    fn matches(&self, name: &str, args: &[Arg], env: &Env) -> Vec<Env> {
        let mut out = Vec::new();
        'row: for row in self.rows(name) {
            assert_eq!(row.len(), args.len(), "{name}");
            let mut env = env.clone();
            // First the names, since `T.n` may need one that comes later.
            let direct = |a: &Arg| matches!(a, Arg::Is(E::Var(_)));
            let mut all: Vec<_> = args.iter().zip(&row).collect();
            all.sort_by_key(|(a, _)| !direct(a));
            for (a, cell) in all {
                let cell = match cell {
                    None if self.bug == Some(Bug::NullIsZero) => &Some(0),
                    cell => cell,
                };
                let ok = match (a, cell) {
                    (Arg::Any, None) => self.bug != Some(Bug::NullIsNoRow),
                    (Arg::Any, _) | (Arg::Null, None) => true,
                    (Arg::Null, Some(_)) | (Arg::Is(_), None) => false,
                    (Arg::Is(E::Var(v)), Some(n)) => {
                        let n = i128::from(*n);
                        *env.entry(v).or_insert(n) == n
                    }
                    (Arg::Is(e), Some(n)) => self.calc(e, &env) == Some((*n).into()),
                };
                if !ok {
                    continue 'row;
                }
            }
            out.push(env);
        }
        out
    }

    /// Every way for all of `parts` to hold, with a value for each name in `outside`. They must
    /// make sense, with what `env` has.
    pub fn solve(&self, parts: &[C], outside: &Names, env: &Env) -> Vec<Env> {
        let known = env.keys().copied().collect();
        let parts = scoped(parts, &outside.union(&known).copied().collect());
        self.matching(&parts, outside, env)
    }

    fn matching(&self, parts: &[C], outside: &Names, env: &Env) -> Vec<Env> {
        let mut open: Vec<usize> = (0..parts.len()).collect();
        let mut known: Names = env.keys().copied().collect();
        let mut envs = vec![env.clone()];
        while !open.is_empty() {
            let all = |c: &C, known: &Names| names([c]).is_subset(known);
            // An `or` gives values only if nothing else does.
            let first = open.iter().position(|i| match &parts[*i] {
                c @ (C::Is(..) | C::Kind(_)) => {
                    let later = |x: &Name| !known.contains(x) && !direct(c).contains(x);
                    !names([c]).iter().any(later)
                }
                c @ (C::No(..) | C::Null(_) | C::There(_)) => all(c, &known),
                c @ C::Cmp(..) => all(c, &known) || given([c].into_iter(), &known) != known,
                C::Not(_) => shared(parts, *i, outside).is_subset(&known),
                C::Or(_) => false,
            });
            let next = first.or_else(|| {
                open.iter().position(|i| {
                    let C::Or(sides) = &parts[*i] else {
                        return false;
                    };
                    let shared = shared(parts, *i, outside);
                    let from: Names = shared.intersection(&known).copied().collect();
                    let ok = |s: &Vec<C>| has_values(s, &shared, &from).is_ok();
                    sides.iter().all(ok)
                })
            });
            let Some(next) = next else {
                // In `e(Y, T.n)`, others may need `Y` first, and give `T`.
                let more = |c: &C| matches!(c, C::Is(..)) && !direct(c).is_subset(&known);
                let c = open.iter().map(|i| &parts[*i]).find(|c| more(c));
                let C::Is(name, args) = c.expect("makes sense") else {
                    unreachable!()
                };
                let open_one = |a: &Arg| match a {
                    Arg::Is(e) if !matches!(e, E::Var(_)) => Arg::Any,
                    a => a.clone(),
                };
                let args: Vec<Arg> = args.iter().map(open_one).collect();
                let found = envs.iter().flat_map(|env| self.matches(name, &args, env));
                envs = found.collect::<BTreeSet<_>>().into_iter().collect();
                known.extend(c.map(direct).unwrap_or_default());
                continue;
            };
            let i = open.remove(next);
            let c = &parts[i];
            let only = |env: &Env, of: &Names| -> Env {
                let some = env.iter().filter(|(x, _)| of.contains(*x));
                some.map(|(x, n)| (*x, *n)).collect()
            };
            match c {
                C::Is(name, args) => {
                    envs = (envs.iter())
                        .flat_map(|env| self.matches(name, args, env))
                        .collect();
                }
                C::Kind(e) => {
                    let args = [Arg::Is(e.clone()), Arg::Any, Arg::Any];
                    envs = (envs.iter())
                        .flat_map(|env| self.matches("t", &args, env))
                        .collect();
                }
                C::Null(e) => envs.retain(|env| self.is_null(e, env)),
                C::There(e) => envs.retain(|env| self.calc(e, env).is_some()),
                C::No(name, args) => {
                    envs.retain(|env| self.matches(name, args, env).is_empty());
                }
                C::Cmp(..) if !all(c, &known) => {
                    let (x, e) = gives(c)
                        .into_iter()
                        .find(|(x, _)| !known.contains(x))
                        .unwrap();
                    envs = (envs.into_iter())
                        .filter_map(|mut env| {
                            let n = self.calc(e, &env)?;
                            env.insert(x, n);
                            Some(env)
                        })
                        .collect();
                }
                C::Cmp(a, rest) => envs.retain(|env| {
                    let mut left = a;
                    rest.iter().all(|(op, right)| {
                        let before = std::mem::replace(&mut left, right);
                        let ok = self.compares(op, before, right, env);
                        ok || self.bug == Some(Bug::NoValueIsTrue)
                            && self.calc(before, env).is_none()
                    })
                }),
                C::Not(inside) => {
                    let around = shared(parts, i, outside);
                    let mut shared = around.clone();
                    if self.bug == Some(Bug::LosesConnection) {
                        // A name may get another value inside, if it gets one there at all.
                        let own = given(inside.iter(), &Names::new());
                        shared.retain(|x| !own.contains(x));
                    }
                    envs.retain(|env| {
                        let from = only(env, &shared);
                        self.matching(inside, &around, &from).is_empty()
                    });
                }
                C::Or(sides) => {
                    let shared = shared(parts, i, outside);
                    let mut out = Vec::new();
                    for env in &envs {
                        let mut found = BTreeSet::new();
                        for s in sides {
                            let more = self.matching(s, &shared, &only(env, &shared));
                            found.extend(more.iter().map(|e| only(e, &shared)));
                            if self.bug == Some(Bug::FirstSide) && !found.is_empty() {
                                break;
                            }
                        }
                        out.extend(found.into_iter().map(|more| {
                            let mut env = env.clone();
                            env.extend(more);
                            env
                        }));
                    }
                    envs = out;
                    known.extend(&shared);
                }
            }
            known = given([c].into_iter(), &known);
        }
        envs
    }

    /// The answers to a question, or a name without a value.
    pub fn ask(&self, parts: &[C]) -> Result<BTreeSet<Vec<i64>>, Name> {
        let shown = columns(parts);
        makes_sense(parts, &shown, &Names::new())?;
        let all = self.solve(parts, &shown, &Env::new());
        Ok(all
            .iter()
            .map(|env| shown.iter().map(|x| env[x].try_into().unwrap()).collect())
            .collect())
    }
}

// ---- Fixed cases

struct Fixed {
    about: &'static str,
    facts: Facts,
    body: Vec<C>,
    /// The same with rules that today's engine knows, for the names in `columns`.
    rules: &'static str,
    by_hand: &'static str,
    /// The answers, or the name that has no value.
    want: Result<Vec<Vec<i64>>, Name>,
}

const SCHEMA: &str = ".rel p(x: int) .rel q(x: int) .rel e(x: int, y: int)
    .rel k(x: int, y: int?) key x
    .rel project(p: int) .rel assigned(p: int, w: int) .rel certified(w: int)
    .rel pair(p: int, q: int) .rel stat(s: int) .rel mon(p: int)
    .rel base(p: int, s: int, v: int) key p, s
    .rel t(id: int, n: int?, up: t?) key id unchecked
    T.twice = N :- t(T, M, _), N = M * 2.
    T.side = 1 :- T: t, T.n > 1.
    T.side = 2 :- T: t, T.n <= 1.
    T.plus[X] = Y :- T: t, p(X), Y = X + 1.
    .rel far(x: t, n: int) key x merge min(n)
    far(T, 0) :- T: t, T.up is null.
    far(T, far[T.up].n + 1) :- T: t.
    r(X, Y) :- e(X, Y). r(X, Z) :- r(X, Y), e(Y, Z).
    s(X) :- p(X), not q(X).\n";

/// `p 1; k 1 null`.
fn facts(s: &'static str) -> Facts {
    let mut out = Facts::new();
    for row in s.split("; ").filter(|r| !r.is_empty()) {
        let mut words = row.split(' ');
        let rel = out.entry(words.next().unwrap()).or_default();
        rel.insert(words.map(|w| w.parse().ok()).collect());
    }
    out
}

pub fn written(facts: &Facts) -> String {
    let mut out = String::new();
    for (name, rows) in facts {
        for row in rows {
            let cell = |c: &Option<i64>| c.map_or("null".to_string(), |n| n.to_string());
            let cells: Vec<String> = row.iter().map(cell).collect();
            out += &format!("{name}({}). ", cells.join(", "));
        }
    }
    out
}

fn fixed() -> Vec<Fixed> {
    let mut out = Vec::new();
    let mut add = |about, data, body, rules, by_hand, want: Result<&[&[i64]], Name>| {
        out.push(Fixed {
            about,
            facts: facts(data),
            body,
            rules,
            by_hand,
            want: want.map(|rows| rows.iter().map(|r| r.to_vec()).collect()),
        });
    };

    // Worker 10 is assigned to project 1, and 11 is certified, but nobody is both.
    add(
        "one person for both conditions",
        "project 1; project 2; assigned 1 10; assigned 2 11; certified 11",
        vec![
            is("project P"),
            C::Not(vec![is("assigned P W"), is("certified W")]),
        ],
        "staffed(P) :- assigned(P, W), certified(W).",
        "project(P), not staffed(P)",
        Ok(&[&[1]]),
    );

    let better = || vec![is("base P S A"), is("base Q S B"), cmp("A > B")];
    let wins = || vec![is("pair P Q"), C::Not(vec![is("stat S"), C::Not(better())])];
    const BETTER: &str = "better(P, Q, S) :- base(P, S, A), base(Q, S, B), A > B.
         miss(P, Q) :- pair(P, Q), stat(S), not better(P, Q, S).";
    const MON: &str = "pair 1 2; pair 2 1; pair 1 99; mon 1; mon 2; stat 1; stat 2; \
         base 1 1 60; base 1 2 60; base 2 1 50; base 2 2 50";
    add(
        "nothing to check",
        "pair 1 2; pair 1 99; base 1 1 60; base 2 1 70",
        wins(),
        BETTER,
        "pair(P, Q), not miss(P, Q)",
        Ok(&[&[1, 2], &[1, 99]]),
    );
    add(
        "nobody knows 99, so it isn't beaten",
        MON,
        wins(),
        BETTER,
        "pair(P, Q), not miss(P, Q)",
        Ok(&[&[1, 2]]),
    );
    let known = vec![is("mon P"), is("mon Q"), is("stat S"), C::Not(better())];
    add(
        "nobody knows 99, so nothing speaks against it",
        MON,
        vec![is("pair P Q"), C::Not(known)],
        "better(P, Q, S) :- base(P, S, A), base(Q, S, B), A > B.
         miss(P, Q) :- mon(P), mon(Q), stat(S), not better(P, Q, S).",
        "pair(P, Q), not miss(P, Q)",
        Ok(&[&[1, 2], &[1, 99]]),
    );
    add(
        "one value is missing",
        "pair 1 2; stat 1; stat 2; base 1 1 60; base 1 2 60; base 2 1 50",
        wins(),
        BETTER,
        "pair(P, Q), not miss(P, Q)",
        Ok(&[]),
    );

    // The table in N1.
    const K: &str = "p 1; p 2; p 3; k 1 null; k 2 5; k 0 0";
    let outside = |inside| vec![is("p X"), C::Not(vec![inside])];
    add(
        "no row",
        K,
        outside(is("k X _")),
        "",
        "p(X), not k(X, _)",
        Ok(&[&[3]]),
    );
    add(
        "no row with null",
        K,
        vec![is("p X"), no("k X null")],
        "",
        "p(X), not k(X, null)",
        Ok(&[&[2], &[3]]),
    );
    add(
        "no row with a value",
        K,
        outside(is("k X Y")),
        "has(X) :- k(X, Y).",
        "p(X), not has(X)",
        Ok(&[&[1], &[3]]),
    );
    add(
        "a null is never picked",
        K,
        vec![is("k X Y"), C::Not(vec![cmp("1 <= Y <= 9")])],
        "",
        "k(X, Y), Y < 1",
        Ok(&[&[0, 0]]),
    );
    add(
        "nor is a missing row",
        K,
        vec![is("p X"), C::Not(vec![is("k X Y"), cmp("1 <= Y <= 9")])],
        "good(X) :- k(X, Y), 1 <= Y, Y <= 9.",
        "p(X), not good(X)",
        Ok(&[&[1], &[3]]),
    );

    let or = |a: &'static str, b: &'static str| C::Or(vec![vec![cmp(a)], vec![cmp(b)]]);
    add(
        "two values",
        "",
        vec![or("X = 1", "X = 2")],
        "h(X) :- X = 1. h(X) :- X = 2.",
        "h(X)",
        Ok(&[&[1], &[2]]),
    );
    add(
        "one value twice",
        "",
        vec![or("X = 1", "X = 1")],
        "h(X) :- X = 1. h(X) :- X = 1.",
        "h(X)",
        Ok(&[&[1]]),
    );
    add(
        "a value from outside is only compared",
        "p 1; p 3",
        vec![or("X = 1", "X = 2"), is("p X")],
        "h(X) :- p(X), X = 1. h(X) :- p(X), X = 2.",
        "h(X)",
        Ok(&[&[1]]),
    );
    add(
        "each side works out a value",
        "p 1; p 3",
        vec![or("Y = X + 1", "Y = X - 1"), is("p X")],
        "h(X, Y) :- p(X), Y = X + 1. h(X, Y) :- p(X), Y = X - 1.",
        "h(X, Y)",
        Ok(&[&[1, 0], &[1, 2], &[3, 2], &[3, 4]]),
    );
    add(
        "one `or` needs what another gives",
        "p 1; p 3",
        vec![or("Y = X + 1", "Y = X * 2"), or("X = 1", "X = 2")],
        "h(X) :- X = 1. h(X) :- X = 2. i(X, Y) :- h(X), Y = X + 1. i(X, Y) :- h(X), Y = X * 2.",
        "i(X, Y)",
        Ok(&[&[1, 2], &[2, 3], &[2, 4]]),
    );
    add(
        "a side that doesn't give the name",
        "p 1; p 3; k 1 5",
        vec![
            is("p X"),
            C::Or(vec![vec![is("k X Y")], vec![cmp("X = 3")]]),
        ],
        "h(X, Y) :- p(X), k(X, Y). h(X, Y) :- p(X), X = 3.",
        "h(X, Y)",
        Err("Y"),
    );
    add(
        "a name of one side only",
        "p 1; p 2; p 3; k 1 5; k 2 null",
        vec![
            is("p X"),
            C::Or(vec![vec![is("k X _Y")], vec![cmp("X = 3")]]),
        ],
        "h(X) :- k(X, Y). h(X) :- p(X), X = 3.",
        "p(X), h(X)",
        Ok(&[&[1], &[3]]),
    );
    add(
        "each side has its own",
        "p 1; p 2; p 3; e 1 5; e 6 2; e 2 2",
        vec![
            is("p X"),
            C::Or(vec![
                vec![is("e X _Y"), cmp("_Y = 5")],
                vec![is("e _Y X"), cmp("_Y = 6")],
            ]),
        ],
        "h(X) :- e(X, Y), Y = 5. h(X) :- e(Y, X), Y = 6.",
        "p(X), h(X)",
        Ok(&[&[1], &[2]]),
    );
    add(
        "neither holds",
        "p 1; p 2; p 3; p 4; q 1; e 2 7",
        vec![
            is("p X"),
            C::Not(vec![C::Or(vec![vec![is("q X")], vec![is("e X Y")]])]),
        ],
        "h(X) :- q(X). h(X) :- e(X, _).",
        "p(X), not h(X)",
        Ok(&[&[3], &[4]]),
    );
    add(
        "a name in two `not`s has no value",
        "p 1; q 1",
        vec![
            is("p X"),
            C::Not(vec![is("e X Y")]),
            C::Not(vec![is("q Y")]),
        ],
        "",
        "p(X), not e(X, Y), not q(Y)",
        Err("Y"),
    );
    add(
        "nor has one that is only inside",
        "p 1",
        vec![is("p X"), C::Not(vec![cmp("Y > 3")])],
        "h(X) :- p(X), Y > 3.",
        "p(X), not h(X)",
        Err("Y"),
    );

    for (about, data, want) in [
        ("yes: nothing there", "", &[&[][..]][..]),
        ("yes: only nulls", "k 1 null; k 2 null", &[&[]]),
        ("no: two values", "k 1 5; k 2 6; k 3 null", &[]),
    ] {
        let body = vec![C::Not(vec![is("k _ Y")])];
        add(
            about,
            data,
            body,
            "any(1) :- k(_, Y).",
            "not any(1)",
            Ok(want),
        );
    }
    add(
        "yes: one side holds",
        "q 1",
        vec![C::Or(vec![vec![is("p 1")], vec![is("q 1")]])],
        "h(1) :- p(1). h(1) :- q(1).",
        "h(1)",
        Ok(&[&[]]),
    );

    const A: &str = "p 0; p 1; p 5; q 2; q 10";
    add(
        "divided by zero isn't true",
        A,
        vec![is("p X"), C::Not(vec![cmp("10 / X > 2")])],
        "h(X) :- p(X), 10 / X > 2.",
        "p(X), not h(X)",
        Ok(&[&[0], &[5]]),
    );
    add(
        "even if it is known to be zero",
        A,
        vec![is("p X"), cmp("X = 0"), or("X = 0", "10 / X > 2")],
        "h(X) :- p(X), X = 0.",
        "h(X)",
        Ok(&[&[0]]),
    );
    add(
        "also where it comes from outside",
        "e 0 1; k 2 1",
        vec![
            is("e Y X"),
            cmp("0 = Y"),
            C::Not(vec![is("k _ X"), C::Not(vec![cmp("X >= Y / Y")])]),
        ],
        "g(X, Y) :- e(Y, X), X >= Y / Y. h(X, Y) :- e(Y, X), k(_, X), not g(X, Y).",
        "e(Y, X), Y = 0, not h(X, Y)",
        Ok(&[]),
    );
    add(
        "but the other side may be",
        A,
        vec![is("p X"), or("X = 0", "10 / X > 2")],
        "h(X) :- p(X), X = 0. h(X) :- p(X), 10 / X > 2.",
        "h(X)",
        Ok(&[&[0], &[1]]),
    );
    add(
        "a name without a value",
        A,
        vec![is("p X"), cmp("Y = 10 / X"), C::Not(vec![is("q Y")])],
        "",
        "p(X), Y = 10 / X, not q(Y)",
        Ok(&[]),
    );
    add(
        "the same inside",
        A,
        vec![is("p X"), C::Not(vec![cmp("Y = 10 / X"), is("q Y")])],
        "h(X) :- p(X), Y = 10 / X, q(Y).",
        "p(X), not h(X)",
        Ok(&[&[0]]),
    );
    // 2 has no number, 3 refers to nothing, and there is no 9.
    const T: &str = "t 1 5 null; t 2 null 1; t 3 7 9; t 4 0 2; p 1; p 5";
    let t = || C::Kind(value("T"));
    let null = |s| C::Null(value(s));
    add(
        "a column without a value isn't in range",
        T,
        vec![t(), C::Not(vec![cmp("5 <= T.n <= 6")])],
        "h(T) :- t(T, N, _), 5 <= N, N <= 6.",
        "t(T, _, _), not h(T)",
        Ok(&[&[2], &[3], &[4]]),
    );
    add(
        "a lookup in one side",
        T,
        vec![t(), C::Or(vec![vec![null("T.n")], vec![cmp("T.n > 6")]])],
        "h(T) :- t(T, null, _). h(T) :- t(T, N, _), N > 6.",
        "h(T)",
        Ok(&[&[2], &[3]]),
    );
    add(
        "two steps",
        T,
        vec![t(), cmp("X = T.up.n")],
        "h(T, X) :- t(T, _, U), t(U, X, _).",
        "h(T, X)",
        Ok(&[&[2, 5]]),
    );
    add(
        "two steps, which may lead nowhere",
        T,
        vec![t(), C::Not(vec![cmp("T.up.n > 3")])],
        "h(T) :- t(T, _, U), t(U, N, _), N > 3.",
        "t(T, _, _), not h(T)",
        Ok(&[&[1], &[3], &[4]]),
    );
    add(
        "the same one under two `not`s",
        T,
        vec![
            t(),
            C::Not(vec![cmp("T.n < 5")]),
            C::Not(vec![cmp("T.n > 5")]),
        ],
        "h(T) :- t(T, N, _), N < 5. h(T) :- t(T, N, _), N > 5.",
        "t(T, _, _), not h(T)",
        Ok(&[&[1], &[2]]),
    );
    add(
        "a lookup in a relation",
        T,
        vec![t(), is("p T.n")],
        "h(T) :- t(T, N, _), p(N).",
        "h(T)",
        Ok(&[&[1]]),
    );
    add(
        "and in one that isn't there",
        T,
        vec![t(), no("p T.n")],
        "h(T) :- t(T, N, _), p(N).",
        "t(T, _, _), not h(T)",
        Ok(&[&[2], &[3], &[4]]),
    );
    add(
        "nothing to look up",
        T,
        vec![cmp("T.n > 5")],
        "h(T) :- T > 5.",
        "h(T)",
        Err("T"),
    );
    add(
        "properties",
        T,
        vec![
            t(),
            cmp("X = T.twice"),
            cmp("Y = T.side"),
            cmp("Z = T.plus[5]"),
        ],
        "h(T, N * 2, 1, 6) :- t(T, N, _), N > 1, p(5). h(T, N * 2, 2, 6) :- t(T, N, _), N <= 1, p(5).",
        "h(T, X, Y, Z)",
        Ok(&[&[1, 10, 1, 6], &[3, 14, 1, 6], &[4, 0, 2, 6]]),
    );
    add(
        "no property",
        T,
        vec![t(), null("T.side")],
        "",
        "t(T, _, _), not side(T, _)",
        Ok(&[&[2]]),
    );
    add(
        "the way up",
        T,
        vec![t(), cmp("X = far[T].n")],
        "",
        "far(T, X)",
        Ok(&[&[1, 0], &[2, 1], &[4, 2]]),
    );
    for (about, body, by_hand, want) in [
        (
            "9: there",
            vec![C::There(value("t[9]"))],
            "t(9, _, _)",
            false,
        ),
        ("9: null", vec![null("t[9].n")], "t(9, null, _)", false),
        (
            "9: no property",
            vec![null("t[9].side")],
            "t(9, _, _), not side(9, _)",
            false,
        ),
        (
            "9: compared",
            vec![cmp("t[9].n < 50")],
            "t(9, N, _), N < 50",
            false,
        ),
        (
            "9: not",
            vec![C::Not(vec![cmp("t[9].n < 50")])],
            "not t(9, _, _)",
            true,
        ),
        (
            "9: its key",
            vec![cmp("t[9].id = 9")],
            "t(9, _, _), 9 = 9",
            false,
        ),
        (
            "2: there",
            vec![C::There(value("t[2]"))],
            "t(2, _, _)",
            true,
        ),
        ("2: null", vec![null("t[2].n")], "t(2, null, _)", true),
        (
            "2: no property",
            vec![null("t[2].side")],
            "t(2, _, _), not side(2, _)",
            true,
        ),
        (
            "2: compared",
            vec![cmp("t[2].n >= 0")],
            "t(2, N, _), N >= 0, 1 = 1",
            false,
        ),
        (
            "2: not",
            vec![C::Not(vec![cmp("t[2].n >= 0")])],
            "t(2, null, _)",
            true,
        ),
        (
            "4: refers to 2",
            vec![cmp("t[4].up = t[2]")],
            "t(4, _, 2), t(2, _, _)",
            true,
        ),
        (
            "3: refers to 9",
            vec![cmp("t[3].up = 9")],
            "t(3, _, 9)",
            true,
        ),
        (
            "but not to t[9]",
            vec![cmp("t[3].up = t[9]")],
            "t(3, _, 9), t(9, _, _)",
            false,
        ),
    ] {
        // The names in what is written by hand aren't asked for.
        let rules: &'static str = Box::leak(format!("h(1) :- {by_hand}.").into_boxed_str());
        add(
            about,
            T,
            body,
            rules,
            "h(1)",
            Ok(if want { &[&[]] } else { &[] }),
        );
    }
    const E: &str = "p 1; p 2; p 3; e 1 2; e 1 3; e 2 1; e 4 1; k 1 7; k 2 7; k 3 null; k 4 5";
    add(
        "nobody is counted, too",
        E,
        vec![is("p X"), of("N = count Y", vec![is("e X Y")])],
        "c(X, count(Y)) :- e(X, Y). h(X, N) :- p(X), c(X, N). h(X, 0) :- p(X), not c(X, _).",
        "h(X, N)",
        Ok(&[&[2, 1], &[1, 2], &[0, 3]]),
    );
    add(
        "or asked for",
        E,
        vec![is("p X"), of("1 > count Y", vec![is("e X Y")])],
        "",
        "p(X), not e(X, _)",
        Ok(&[&[3]]),
    );
    add(
        "one with two phones is paid once",
        E,
        vec![of("N = sum Y X", vec![is("e X _"), is("k X Y")])],
        "a(X, Y) :- e(X, _), k(X, Y). h(sum(Y)) :- a(X, Y).",
        "h(N)",
        Ok(&[&[19]]),
    );
    add(
        "equal values are one",
        E,
        vec![of("N = count Y", vec![is("k X Y")])],
        "h(count(Y)) :- k(X, Y).",
        "h(N)",
        Ok(&[&[2]]),
    );
    add(
        "a sum of nothing",
        E,
        vec![of("N = sum Y X", vec![is("k X Y"), cmp("Y > 50")])],
        "",
        "N = 0",
        Ok(&[&[0]]),
    );
    add(
        "but there is no smallest",
        E,
        vec![is("p X"), of("N = min Y", vec![is("e X Y")])],
        "h(X, min(Y)) :- p(X), e(X, Y).",
        "h(X, N)",
        Ok(&[&[2, 1], &[1, 2]]),
    );
    add(
        "each has its own names",
        E,
        vec![
            is("p X"),
            of("N = count Y", vec![is("e X Y")]),
            of("N > count Y", vec![is("e Y X"), is("p Y")]),
        ],
        "a(X, count(Y)) :- p(X), e(X, Y). b(X, count(Y)) :- p(X), e(Y, X), p(Y).
         h(X, N) :- a(X, N), b(X, M), N > M. h(X, N) :- a(X, N), not b(X, _).",
        "h(X, N)",
        Ok(&[&[2, 1]]),
    );
    add(
        "a name that stands outside is the same",
        E,
        vec![is("p X"), is("e X Y"), of("N = count Y", vec![is("e Y X")])],
        "h(X, Y, 1) :- p(X), e(X, Y), e(Y, X). h(X, Y, 0) :- p(X), e(X, Y), not e(Y, X).",
        "h(X, Y, N)",
        Ok(&[&[1, 1, 2], &[0, 1, 3], &[1, 2, 1]]),
    );
    add(
        "and needs a value there",
        E,
        vec![
            C::Not(vec![is("e 3 Y")]),
            of("1 < count Y", vec![is("p Y")]),
        ],
        "",
        "not e(3, Y)",
        Err("Y"),
    );
    add(
        "a count in a count",
        E,
        vec![of(
            "N = count X",
            vec![is("p X"), of("1 <= count Y", vec![is("e Y X")])],
        )],
        "h(count(X)) :- p(X), e(_, X).",
        "h(N)",
        Ok(&[&[3]]),
    );
    add(
        "with others inside",
        E,
        vec![
            is("p X"),
            of(
                "N = count Y",
                vec![
                    C::Or(vec![vec![is("e X Y")], vec![is("e Y X")]]),
                    C::Not(vec![is("k Y _Z")]),
                ],
            ),
        ],
        "a(X, Y) :- e(X, Y), k(Y, null). a(X, Y) :- e(Y, X), k(Y, null).
         h(1, 1) :- a(1, 3). h(0, X) :- p(X), not a(X, _).",
        "h(N, X)",
        Ok(&[&[1, 1], &[0, 2], &[0, 3]]),
    );
    add(
        "in both sides of an `or`",
        E,
        vec![
            is("p X"),
            C::Or(vec![
                vec![of("1 < count Y", vec![is("e X Y")])],
                vec![of("0 = count Y", vec![is("e X Y")])],
            ]),
        ],
        "",
        "p(X), X != 2",
        Ok(&[&[1], &[3]]),
    );
    add(
        "none of them",
        E,
        vec![
            is("p X"),
            C::Not(vec![of("Z = count Y", vec![is("e X Y")]), is("p Z")]),
        ],
        "",
        "p(X), not e(X, _)",
        Ok(&[&[3]]),
    );
    add(
        "paths",
        "p 1; p 2; p 3; e 1 2; e 2 3; e 3 2",
        vec![
            is("p X"),
            C::Not(vec![is("e+ X Y"), is("e+ Y Y"), cmp("Y != X")]),
        ],
        "h(X) :- e+(X, Y), e+(Y, Y), Y != X.",
        "p(X), not h(X)",
        Ok(&[]),
    );
    out
}

pub fn open(facts: &Facts) -> Db<TursoConn> {
    let mut db = Db::open(TursoConn::open(":memory:").unwrap()).unwrap();
    db.run(SCHEMA).unwrap();
    db.run(&written(facts)).unwrap();
    db
}

/// The answers, with the columns in the order of their names.
fn answers(db: &mut Db<TursoConn>, body: &str) -> Result<BTreeSet<Vec<i64>>, String> {
    let all = db.run(&format!("?- {body}.")).map_err(|e| e.message)?;
    Ok(sorted(&all[0]))
}

pub fn sorted(a: &Answer) -> BTreeSet<Vec<i64>> {
    let mut order: Vec<usize> = (0..a.columns.len()).collect();
    order.sort_by_key(|i| &a.columns[*i]);
    let int = |v: &Value| match v {
        Value::Int(n) => *n,
        v => panic!("{v:?}"),
    };
    let rows = a.rows.iter();
    rows.map(|r| order.iter().map(|i| int(&r[*i])).collect())
        .collect()
}

/// As a question. At its end, `t[3]` would show the row.
fn question(body: &[C]) -> String {
    let end = match body.last() {
        Some(C::There(_)) => ", 1 = 1",
        _ => "",
    };
    show(body) + end
}

/// Today's engine agrees with the answers, by rules, and so does the evaluator, in any order.
pub fn fixed_cases_are_right() {
    for f in fixed() {
        let mut db = open(&f.facts);
        let want = f.want.clone().map(|rows| rows.into_iter().collect());
        let by_hand = match db.run(f.rules) {
            Ok(_) => answers(&mut db, f.by_hand),
            Err(e) => Err(e.message),
        };
        match (&want, by_hand) {
            (Ok(want), got) => assert_eq!(got.as_ref(), Ok(want), "{}: by hand", f.about),
            (Err(x), Err(e)) => assert!(e.contains(&format!("`{x}`")), "{}: {e}", f.about),
            (Err(_), got) => panic!("{}: by hand, it gives {got:?}", f.about),
        }
        for turn in 0..f.body.len() {
            let mut body = f.body.clone();
            body.rotate_left(turn);
            match (&want, answers(&mut db, &question(&body))) {
                (Ok(want), got) => assert_eq!(got.as_ref(), Ok(want), "{}", show(&body)),
                (Err(x), Err(e)) => assert!(e.contains(&format!("`{x}`")), "{}: {e}", show(&body)),
                (Err(_), got) => panic!("{}: it gives {got:?}", show(&body)),
            }
            let world = World::new(&f.facts);
            assert_eq!(world.ask(&body), want, "{}: {}", f.about, show(&body));
        }
    }
}

/// Everyone's pay is from 50 to 1000, or empty.
const PAY: &str = "50 <= P <= 1000";
const PAY_IN: &str = "k(_, P), not (50 <= P <= 1000)";
const PAY_OUT: &str = "k(_, P), (P < 50 or P > 1000)";

/// All states of two people, of whom each has no row, no pay, or one of these.
fn pays() -> Vec<(Facts, bool)> {
    let each = [
        None,
        Some(None),
        Some(Some(49)),
        Some(Some(50)),
        Some(Some(1000)),
        Some(Some(1001)),
    ];
    let mut out = Vec::new();
    for a in each {
        for b in each {
            let mut facts = Facts::new();
            for (id, pay) in [(1, a), (2, b)] {
                if let Some(pay) = pay {
                    facts.entry("k").or_default().insert(vec![Some(id), pay]);
                }
            }
            let bad = |x: Option<Option<i64>>| matches!(x, Some(Some(49 | 1001)));
            out.push((facts, !bad(a) && !bad(b)));
        }
    }
    out
}

pub fn pays_are_right() {
    let body = [is("k E P"), C::Not(vec![cmp(PAY)])];
    let all = pays();
    assert_eq!(all.iter().filter(|(_, ok)| *ok).count(), 16);
    assert_eq!(all.len(), 36);
    for (facts, ok) in &all {
        let found = World::new(facts).ask(&body).unwrap();
        assert_eq!(found.is_empty(), *ok, "{facts:?}");
        let mut db = open(&Facts::new());
        db.run(":- k(_, P), P < 50. :- k(_, P), P > 1000.").unwrap();
        let done = db.run(&written(facts));
        assert_eq!(done.is_ok(), *ok, "by hand: {facts:?}: {done:?}");
        for body in [PAY_IN, PAY_OUT] {
            let mut db = open(&Facts::new());
            db.run(&format!(":- {body}.")).unwrap();
            let done = db.run(&written(facts));
            assert_eq!(done.is_ok(), *ok, "{body}: {facts:?}: {done:?}");
        }
    }
}

fn faulty(facts: &Facts, bug: Bug) -> World<'_> {
    World {
        bug: Some(bug),
        ..World::new(facts)
    }
}

/// Each planted mistake shows in some case.
pub fn mistakes_are_noticed() {
    let bugs = [
        Bug::LosesConnection,
        Bug::NullIsNoRow,
        Bug::NullIsZero,
        Bug::NoValueIsTrue,
        Bug::FirstSide,
        Bug::MissingIsNull,
        Bug::AnyKey,
        Bug::CountsTwice,
        Bug::NoZero,
    ];
    let body = [is("k E P"), C::Not(vec![cmp(PAY)])];
    for bug in bugs {
        let mut noticed = Vec::new();
        for f in fixed() {
            let want = f.want.map(|rows| rows.into_iter().collect());
            if faulty(&f.facts, bug).ask(&f.body) != want {
                noticed.push(f.about.to_string());
            }
        }
        let wrong =
            |(facts, ok): &&(Facts, bool)| faulty(facts, bug).ask(&body).unwrap().is_empty() != *ok;
        match pays().iter().filter(wrong).count() {
            0 => {}
            n => noticed.push(format!("{n} pays")),
        }
        println!("{bug:?}: {}", noticed.join(", "));
        assert!(!noticed.is_empty(), "{bug:?} goes unnoticed");
    }
}

// ---- Random conditions

/// What to do with a condition.
#[derive(Clone, Debug)]
enum Use {
    Ask,
    /// `$a` and `$b` in place of some numbers, prepared and run twice.
    Prepared,
    /// `out(…) :- body`, with these names, and whether its rows are stored.
    Rule(Names, bool),
    /// `n(count()) :- body.`
    Count,
    /// `:- body.`, and then the facts come in these transactions.
    Forbid(Vec<Vec<Edit>>),
    /// `-e(X, Y) :- body.`
    Delete,
    /// `k[X].y := Y :- body, k(X, _).`
    Update,
}

/// Add a row, or take it away.
pub type Edit = (bool, Name, Row);

#[derive(Clone, Debug)]
pub struct Case {
    facts: Facts,
    body: Vec<C>,
    how: Use,
    pushdown: bool,
    /// See `set_probes`.
    probes: (bool, bool),
}

pub const NAMES: [Name; 5] = ["X", "Y", "Z", "W", "_U"];
/// These stand for rows of `t`.
const THINGS: [Name; 2] = ["T", "V"];
const BIG: i64 = 1 << 62;

/// What a random condition may have in it.
#[derive(Clone, Copy)]
pub struct With {
    /// `count(… | …)`, so many inside each other.
    pub counts: usize,
    pub params: bool,
    pub things: bool,
}

pub fn thing(g: &mut Source, depth: usize) -> E {
    match g.int(0..10) {
        0..=5 => E::Var(THINGS[g.index(2)]),
        6 => E::At(E::Const(g.int(0..5)).into()),
        7 => E::At(E::Var(["Z", "W"][g.index(2)]).into()),
        _ if depth == 0 => E::Var("T"),
        8 => E::At(thing(g, depth - 1).into()),
        _ => E::Dot(thing(g, depth - 1).into(), "up", None),
    }
}

/// A column or property of a thing.
fn lookup(g: &mut Source) -> E {
    match g.int(0..10) {
        0..=3 => E::Dot(thing(g, 2).into(), "n", None),
        4 => E::Dot(thing(g, 1).into(), "id", None),
        5 => E::Dot(thing(g, 1).into(), "twice", None),
        6 => E::Dot(thing(g, 1).into(), "side", None),
        7 => {
            let key = match g.bool() {
                true => E::Var(NAMES[g.index(2)]),
                false => E::Const(g.int(0..4)),
            };
            E::Dot(thing(g, 1).into(), "plus", Some(key.into()))
        }
        8 => E::Far(thing(g, 1).into()),
        _ => E::Dot(thing(g, 1).into(), "up", None),
    }
}

/// `count(A | e(X, A), …)`. The names may be the same as outside, or as in others.
fn count(g: &mut Source, with: With) -> E {
    const OWN: [Name; 4] = ["A", "B", "X", "Y"];
    let with = With {
        counts: with.counts - 1,
        ..with
    };
    let one = OWN[g.index(3)];
    let agg = ["count", "count", "sum", "min", "max"][g.index(5)];
    let mut what = match g.int(0..5) {
        0 => vec![sum(g, with)],
        _ => vec![E::Var(one)],
    };
    if agg == "sum" || g.bool_with(0.2) {
        what.push(E::Var(OWN[g.index(4)]));
    }
    let mut inside = match g.int(0..8) {
        0 | 1 => vec![C::Is("p", vec![Arg::Is(E::Var(one))])],
        2 if with.things => vec![C::Kind(E::Var(one))],
        6.. => Vec::new(),
        n => {
            let mut both = [one, NAMES[g.index(3)]].map(|x| Arg::Is(E::Var(x)));
            both.rotate_left((n % 2) as usize);
            vec![C::Is(["e", "k", "r"][g.index(3)], both.to_vec())]
        }
    };
    if inside.is_empty() || g.bool_with(0.4) {
        inside.extend(conditions(g, 1, with));
    }
    E::Of(agg, what, inside, Names::new())
}

pub fn term(g: &mut Source, with: With) -> E {
    if with.counts > 0 && g.bool_with(0.12) {
        return count(g, with);
    }
    if with.things && g.bool_with(0.35) {
        return lookup(g);
    }
    let params = with.params;
    match g.int(0..10) {
        0..=6 => {
            let n = if g.bool_with(0.7) { 2 } else { NAMES.len() };
            E::Var(NAMES[g.index(n)])
        }
        7 if params => {
            let i = g.index(2);
            E::Param(["a", "b"][i], [1, 3][i])
        }
        _ => E::Const(g.int(0..5)),
    }
}

pub fn sum(g: &mut Source, params: With) -> E {
    if g.bool_with(0.75) {
        return term(g, params);
    }
    let op = ['+', '-', '*', '/'][g.index(4)];
    let b = match (op, term(g, params)) {
        ('*', _) if g.bool_with(0.1) => E::Const(BIG),
        // An error for the whole program.
        ('/', _) if g.bool_with(0.1) => E::Const(0),
        ('/', E::Const(0)) => E::Const(2),
        (_, b) => b,
    };
    E::Calc(op, term(g, params).into(), b.into())
}

fn about_things(g: &mut Source) -> C {
    match g.int(0..10) {
        0..=3 => C::Kind(E::Var(THINGS[g.index(2)])),
        4 => C::Kind(thing(g, 1)),
        5 => {
            let cell = |e: E, g: &mut Source| match g.int(0..4) {
                0 => Arg::Null,
                1 => Arg::Any,
                _ => Arg::Is(e),
            };
            let id = Arg::Is(E::Var(THINGS[g.index(2)]));
            let (n, up) = (E::Var(NAMES[g.index(2)]), thing(g, 0));
            C::Is("t", vec![id, cell(n, g), cell(up, g)])
        }
        6 | 7 => {
            let name = ["n", "up", "twice", "side"][g.index(4)];
            C::Null(E::Dot(thing(g, 1).into(), name, None))
        }
        8 => C::There(E::At(thing(g, 0).into())),
        _ => {
            let op = ["=", "!="][g.index(2)];
            C::Cmp(thing(g, 1), vec![(op, thing(g, 1))])
        }
    }
}

fn condition(g: &mut Source, depth: usize, params: With) -> C {
    if params.things && g.bool_with(0.35) {
        return about_things(g);
    }
    let kinds = if depth == 0 { 7 } else { 11 };
    match g.int(0..kinds) {
        n @ 0..=4 => {
            let all = [
                ("p", 1),
                ("q", 1),
                ("e", 2),
                ("k", 2),
                ("e+", 2),
                ("r", 2),
                ("s", 1),
            ];
            let (name, width) = all[g.index(all.len())];
            let arg = |i| match g.int(0..8) {
                0 | 1 => Arg::Any,
                2 if name == "k" && i == 1 => Arg::Null,
                // Counts go into a condition of their own, like calculations.
                _ => Arg::Is(term(
                    g,
                    With {
                        counts: 0,
                        ..params
                    },
                )),
            };
            let args = (0..width).map(arg).collect();
            match n {
                4 => C::No(name, args),
                _ => C::Is(name, args),
            }
        }
        5 | 6 => {
            let a = sum(g, params);
            if g.bool_with(0.2) {
                let ops = [["<", "<="], [">=", ">"]][g.index(2)];
                let (b, c) = (sum(g, params), sum(g, params));
                return C::Cmp(a, vec![(ops[0], b), (ops[1], c)]);
            }
            let op = ["=", "=", "=", "!=", "<", "<=", ">", ">="][g.index(8)];
            C::Cmp(a, vec![(op, sum(g, params))])
        }
        7 | 8 => C::Not(conditions(g, depth - 1, params)),
        _ => {
            let n = if g.bool_with(0.8) { 2 } else { 3 };
            C::Or((0..n).map(|_| conditions(g, depth - 1, params)).collect())
        }
    }
}

pub fn conditions(g: &mut Source, depth: usize, params: With) -> Vec<C> {
    let n = g.int(1usize..=3);
    (0..n).map(|_| condition(g, depth, params)).collect()
}

pub fn row(g: &mut Source) -> (Name, Row) {
    let mut value = || Some(g.int(0..4));
    let (a, b) = (value(), value());
    match g.int(0..10) {
        7.. => {
            let n = b.filter(|_| g.bool_with(0.7));
            let up = g.bool_with(0.6).then(|| g.int(0..5));
            ("t", vec![a, n, up])
        }
        0 | 1 => ("p", vec![a]),
        2 => ("q", vec![a]),
        3 | 4 => ("e", vec![a, b]),
        _ => ("k", vec![a, b.filter(|_| g.bool_with(0.7))]),
    }
}

/// By its first column.
fn keyed(name: Name) -> bool {
    ["k", "t"].contains(&name)
}

/// One row for each key.
pub fn put(facts: &mut Facts, name: Name, row: Row) {
    let rows = facts.entry(name).or_default();
    if keyed(name) {
        rows.retain(|r| r[0] != row[0]);
    }
    rows.insert(row);
}

fn edge() -> C {
    is("e X Y")
}

impl Case {
    /// The conditions with the row that a change is about, and the names needed outside.
    fn whole(&self) -> (Vec<C>, Names) {
        let mut parts = self.body.clone();
        let needed = match &self.how {
            Use::Ask | Use::Prepared => columns(&parts),
            Use::Rule(names, _) => names.clone(),
            Use::Count | Use::Forbid(_) => Names::new(),
            Use::Delete => {
                parts.push(edge());
                ["X", "Y"].into()
            }
            Use::Update => {
                parts.push(is("k X _"));
                ["X", "Y"].into()
            }
        };
        (parts, needed)
    }

    fn sense(&self) -> Result<(), Name> {
        let (parts, needed) = self.whole();
        makes_sense(&parts, &needed, &Names::new())
    }
}

pub fn case(g: &mut Source) -> Case {
    let mut facts = Facts::new();
    for _ in 0..g.int(0..12) {
        let (name, row) = row(g);
        put(&mut facts, name, row);
    }
    let kind = g.int(0..12);
    let mut found = None;
    let things = g.bool_with(0.6);
    let counts = [0, 0, 1, 1, 2][g.index(5)];
    // Most of them don't make sense, but these are over soon.
    let senseless = g.bool_with(0.1);
    for _ in 0..60 {
        let how = match kind {
            0..=2 => Use::Ask,
            3 => Use::Prepared,
            4 | 5 => {
                let all = NAMES
                    .into_iter()
                    .chain(THINGS.into_iter().filter(|_| things));
                let names = all.filter(|_| g.bool_with(0.4)).collect();
                Use::Rule(names, g.bool_with(0.3))
            }
            6 => Use::Count,
            7..=9 => Use::Forbid(Vec::new()),
            10 => Use::Delete,
            _ => Use::Update,
        };
        let params = matches!(how, Use::Prepared);
        let c = Case {
            facts: facts.clone(),
            body: conditions(
                g,
                2,
                With {
                    counts,
                    params,
                    things,
                },
            ),
            how,
            pushdown: g.bool_with(0.8),
            probes: (g.bool_with(0.8), g.bool_with(0.6)),
        };
        let nested = |c: &C| !matches!(c, C::Is(..) | C::No(..));
        let fine = c.sense().is_ok() != senseless && c.body.iter().any(nested);
        found = Some(c);
        if fine {
            break;
        }
    }
    let mut c = found.unwrap();
    if let Use::Forbid(steps) = &mut c.how {
        for _ in 0..g.int(1..10) {
            let edits = (0..g.int(1..3)).map(|_| {
                let (name, row) = row(g);
                (g.bool_with(0.6), name, row)
            });
            steps.push(edits.collect());
        }
    }
    c
}

pub fn fewer(parts: &[C], visit: &mut dyn FnMut(Vec<C>) -> ControlFlow<()>) -> ControlFlow<()> {
    for i in 0..parts.len() {
        let with = |new: Vec<C>| {
            let mut out = parts.to_vec();
            out.splice(i..=i, new);
            out
        };
        if parts.len() > 1 {
            visit(with(vec![]))?;
        }
        for n in 0..counts(&mut parts[i].clone()).len() {
            let other = |e: E| {
                let mut c = parts[i].clone();
                *counts(&mut c).swap_remove(n) = e;
                with(vec![c])
            };
            visit(other(E::Const(1)))?;
            let mut c = parts[i].clone();
            if let E::Of(agg, what, inside, _) = counts(&mut c).swap_remove(n) {
                fewer(inside, &mut |new| {
                    visit(other(E::Of(agg, what.clone(), new, Names::new())))
                })?;
            }
        }
        match &parts[i] {
            C::Not(inside) => {
                visit(with(inside.clone()))?;
                fewer(inside, &mut |new| visit(with(vec![C::Not(new)])))?;
            }
            C::Or(sides) => {
                for (n, s) in sides.iter().enumerate() {
                    visit(with(s.clone()))?;
                    let mut rest = sides.clone();
                    rest.remove(n);
                    if rest.len() > 1 {
                        visit(with(vec![C::Or(rest)]))?;
                    }
                    fewer(s, &mut |new| {
                        let mut sides = sides.clone();
                        sides[n] = new;
                        visit(with(vec![C::Or(sides)]))
                    })?;
                }
            }
            _ => {}
        }
    }
    ControlFlow::Continue(())
}

pub fn less(c: &Case, visit: &mut dyn FnMut(Case) -> ControlFlow<()>) -> ControlFlow<()> {
    fewer(&c.body, &mut |body| visit(Case { body, ..c.clone() }))?;
    for (name, rows) in &c.facts {
        for row in rows {
            let mut d = c.clone();
            d.facts.get_mut(name).unwrap().remove(row);
            visit(d)?;
        }
    }
    if let Use::Forbid(steps) = &c.how {
        for i in 0..steps.len() {
            let mut fewer = steps.clone();
            fewer.remove(i);
            let how = Use::Forbid(fewer);
            visit(Case { how, ..c.clone() })?;
            for j in 0..steps[i].len() {
                let mut fewer = steps.clone();
                fewer[i].remove(j);
                let how = Use::Forbid(fewer);
                visit(Case { how, ..c.clone() })?;
            }
        }
    }
    ControlFlow::Continue(())
}

fn looks_up(e: &E) -> bool {
    match e {
        E::Dot(..) | E::At(_) | E::Far(_) | E::Of(..) => true,
        E::Calc(_, a, b) => looks_up(a) || looks_up(b),
        _ => false,
    }
}

/// Whether a bracket reads a relation, or has names of its own.
fn reads(parts: &[C]) -> bool {
    fn atoms(c: &C) -> bool {
        match c {
            C::Is(..) | C::No(..) | C::Kind(_) | C::Null(_) | C::There(_) => true,
            C::Cmp(a, rest) => looks_up(a) || rest.iter().any(|(_, e)| looks_up(e)),
            C::Not(inside) => inside.iter().any(atoms),
            C::Or(sides) => sides.iter().flatten().any(atoms),
        }
    }
    let brackets = |c: &C| matches!(c, C::Not(_) | C::Or(_));
    let flat: Vec<C> = parts.iter().filter(|c| !brackets(c)).cloned().collect();
    let known = given(flat.iter(), &Names::new());
    let own = |c: &C| !names([c]).is_subset(&known);
    // What is looked up for a `not p(T.n)` belongs under the `not`.
    let looks = |a: &Arg| matches!(a, Arg::Is(e) if looks_up(e));
    let inside = |c: &C| matches!(c, C::No(_, args) if args.iter().any(looks));
    let any = |c: &C| !counts(&mut c.clone()).is_empty();
    (parts.iter()).any(|c| any(c) || brackets(c) && (atoms(c) || own(c)) || inside(c))
}

/// Each comparison of `parts`, without those in brackets.
fn pairs(parts: &[C]) -> Vec<[&E; 2]> {
    let mut out = Vec::new();
    for c in parts {
        let C::Cmp(a, rest) = c else { continue };
        let mut left = a;
        for (_, right) in rest {
            out.push([left, right]);
            left = right;
        }
    }
    out
}

fn brackets(parts: &[C]) -> Vec<&[C]> {
    fn of<'a>(e: &'a E, out: &mut Vec<&'a [C]>) {
        match e {
            E::Of(_, what, inside, _) => {
                out.push(inside);
                what.iter().for_each(|e| of(e, out));
            }
            E::Var(_) | E::Const(_) | E::Param(..) => {}
            E::Calc(_, a, b) => [a, b].into_iter().for_each(|e| of(e, out)),
            E::Dot(e, _, key) => std::iter::once(e).chain(key).for_each(|e| of(e, out)),
            E::At(e) | E::Far(e) => of(e, out),
        }
    }
    let mut out: Vec<&[C]> = Vec::new();
    for c in parts {
        match c {
            C::Is(_, args) | C::No(_, args) => args.iter().for_each(|a| {
                if let Arg::Is(e) = a {
                    of(e, &mut out);
                }
            }),
            C::Cmp(a, rest) => {
                of(a, &mut out);
                rest.iter().for_each(|(_, e)| of(e, &mut out));
            }
            C::Kind(e) | C::Null(e) | C::There(e) => of(e, &mut out),
            C::Not(inside) => out.push(inside),
            C::Or(sides) => out.extend(sides.iter().map(Vec::as_slice)),
        }
    }
    out
}

fn leaves<'a>(e: &'a E, out: &mut Vec<&'a E>) {
    match e {
        E::Calc(_, a, b) => [a, b].into_iter().for_each(|e| leaves(e, out)),
        e => out.push(e),
    }
}

/// Whether `/ 0` is written there. A 0 that a name or parameter stands for is another matter:
/// then only the comparison isn't true.
pub fn by_zero(parts: &[C]) -> bool {
    // The 0 of `t[0].id` is written there.
    fn zero(e: &E) -> bool {
        match e {
            E::Dot(of, "id", None) => matches!(&**of, E::At(k) if zero(k)),
            e => *e == E::Const(0),
        }
    }
    fn there(e: &E) -> bool {
        match e {
            E::Calc('/', _, b) if zero(b) => true,
            E::Calc(_, a, b) => there(a) || there(b),
            E::Of(_, what, ..) => what.iter().any(there),
            _ => false,
        }
    }
    let in_terms = |c: &C| terms(&mut c.clone()).into_iter().any(|e| there(e));
    parts.iter().any(in_terms) || brackets(parts).iter().any(|b| by_zero(b))
}

/// The names that relations give a type, also `deep` inside of brackets.
fn columns_of(parts: &[C], deep: bool) -> Names {
    let mut out = Names::new();
    for c in parts {
        // Lookups say what a name is as well.
        if !matches!(c, C::Is(..) | C::No(..) | C::Cmp(..) | C::Not(_) | C::Or(_)) {
            out.extend(names([c]));
        }
        if let C::Is(_, args) | C::No(_, args) = c {
            for a in args {
                if let Arg::Is(e) = a {
                    names_in(e, &mut out);
                }
            }
        }
    }
    if deep {
        out.extend(brackets(parts).iter().flat_map(|b| columns_of(b, true)));
    }
    out
}

/// Whether some parameter has no type in one of the brackets, or outside: it's only compared or
/// calculated with others like it. `around` and `typed` are the comparisons and the names with a
/// type that a bracket gets from outside. It doesn't learn from the other brackets there.
fn untyped<'a>(parts: &'a [C], around: &[[&'a E; 2]], typed: &Names) -> bool {
    let mut all = around.to_vec();
    all.extend(pairs(parts));
    let own: Names = typed.union(&columns_of(parts, false)).copied().collect();
    let mut known: Names = typed.union(&columns_of(parts, true)).copied().collect();
    let columns = known.clone();
    let has = |of: &[&E], known: &Names| {
        of.iter().any(|e| match e {
            E::Const(_) | E::Dot(..) | E::At(_) | E::Far(_) | E::Of(..) => true,
            E::Var(x) => known.contains(x),
            _ => false,
        })
    };
    let of = |es: &[&'a E]| {
        let mut out = Vec::new();
        es.iter().for_each(|e| leaves(e, &mut out));
        out
    };
    loop {
        let before = known.len();
        for pair in &all {
            let leaves = of(pair);
            if has(&leaves, &known) {
                leaves.iter().for_each(|e| names_in(e, &mut known));
            }
        }
        if known.len() == before {
            break;
        }
    }
    let open =
        |leaves: &[&E]| !has(leaves, &known) && leaves.iter().any(|e| matches!(e, E::Param(..)));
    // What a calculation is compared with doesn't always help it.
    let calc = |e: &&'a E| {
        let own = of(&[*e]);
        let sure = |e: &&E| !matches!(e, E::Param(..) | E::Var(_)) || has(&[*e], &columns);
        matches!(e, E::Calc(..))
            && own.iter().any(|e| matches!(e, E::Param(..)))
            && !own.iter().any(sure)
    };
    let mut parts_of = parts.to_vec();
    let alone = parts_of.iter_mut().flat_map(counts).any(|e| match e {
        E::Of(_, what, ..) => what.iter().any(|e| {
            let mut all = Vec::new();
            leaves(e, &mut all);
            all.iter().any(|e| matches!(e, E::Param(..)))
                && !all.iter().any(|e| !matches!(e, E::Param(..) | E::Var(_)))
        }),
        _ => false,
    });
    // `Y = $b` and nothing else for Y here, but a bracket or a count reads it.
    let mut inside = Names::new();
    for c in &mut parts.to_vec() {
        for e in counts(c) {
            names_in(e, &mut inside);
        }
        if matches!(c, C::Not(_) | C::Or(_)) {
            inside.extend(names([&*c]));
        }
    }
    let given = |p: &[&E; 2]| match p {
        [E::Var(x), E::Param(..)] | [E::Param(..), E::Var(x)] => {
            inside.contains(x) && !own.contains(x)
        }
        _ => false,
    };
    alone
        || pairs(parts).iter().any(given)
        || all.iter().any(|p| open(&of(p)) || p.iter().any(calc))
        || brackets(parts).iter().any(|b| untyped(b, &all, &own))
}

/// Whether the engine may refuse `parts` with this error, though they make sense.
pub fn justified(error: &str, parts: &[C]) -> bool {
    error.contains("too large") && show(parts).contains(&BIG.to_string())
        || error.contains("divides by zero") && by_zero(parts)
        || error.contains("can't tell the type") && untyped(parts, &[], &Names::new())
        || error.contains("what is `") && !known_things(parts, error)
        // `k` and `t` have keys of their own, which don't meet.
        || error.contains("is an id of k") && error.contains("is an id of t")
}

/// Whether the first list says of the name in this error that it is a row of `t`. If only a
/// bracket or a comparison does, that isn't always enough.
fn known_things(parts: &[C], error: &str) -> bool {
    parts.iter().any(|c| {
        let id = match c {
            C::Kind(E::Var(x)) => x,
            C::Is("t", args) => match &args[0] {
                Arg::Is(E::Var(x)) => x,
                _ => return false,
            },
            _ => return false,
        };
        error.contains(&format!("what is `{id}`"))
    })
}

/// Errors that would be wrong are noticed.
pub fn wrong_errors_are_noticed() {
    let param = |op, b| C::Cmp(E::Param("a", 1), vec![(op, b)]);
    let zero = "this divides by zero";
    let large = "a calculation gave a number too large for an int";
    let no_type = "can't tell the type of `$a` here";
    let big = E::Calc('*', E::Var("X").into(), E::Const(BIG).into());
    for (error, body, right) in [
        (zero, vec![is("p X"), cmp("1 / 0 > X")], true),
        (
            zero,
            vec![C::Not(vec![is("p X"), cmp("1 <= X / 0 <= 2")])],
            true,
        ),
        (zero, vec![is("p X"), cmp("1 / 2 < X")], false),
        (zero, vec![cmp("X = 0"), cmp("1 / X > 0")], false),
        (zero, vec![is("p X"), cmp("0 / 1 < X")], false),
        (
            large,
            vec![is("p X"), C::Cmp(big, vec![("<", E::Const(1))])],
            true,
        ),
        (large, vec![is("p X"), cmp("X * 4 < 5")], false),
        (no_type, vec![param("<", E::Param("b", 3))], true),
        (no_type, vec![cmp("X = Y"), param("=", E::Var("X"))], true),
        (no_type, vec![is("p X"), param("<", E::Var("X"))], false),
        (
            no_type,
            vec![param("=", E::Var("X")), C::Or(vec![vec![is("p X")]])],
            true,
        ),
        (
            no_type,
            vec![
                is("p X"),
                param("=", E::Var("X")),
                C::Or(vec![vec![cmp("X < 2")]]),
            ],
            false,
        ),
        (
            no_type,
            vec![param("<", E::Const(3)), cmp("1 / 2 < 3")],
            false,
        ),
        ("disk I/O error", vec![cmp("1 / 0 > 1")], false),
    ] {
        assert_eq!(justified(error, &body), right, "{error}: {}", show(&body));
    }
}

pub fn edits(edits: &[Edit], facts: &mut Facts) -> String {
    let mut out = String::new();
    for (add, name, row) in edits {
        let cell = |c: &Option<i64>| c.map_or("null".to_string(), |n| n.to_string());
        let mut cells: Vec<String> = row.iter().map(cell).collect();
        let all = format!("{name}({}). ", cells.join(", "));
        if keyed(name) {
            cells[1..].fill("_".into());
        }
        let gone = format!("-{name}({}). ", cells.join(", "));
        // Both ways to write it have to be noticed.
        let new = row.iter().flatten().sum::<i64>() % 2 == 0;
        let all = match new && *add && keyed(name) {
            true => {
                let rest = if *name == "k" {
                    vec!["y"]
                } else {
                    vec!["n", "up"]
                };
                let rest = rest.iter().zip(row[1..].iter().map(cell));
                let rest: Vec<String> = rest.map(|(c, v)| format!("{c}: {v}")).collect();
                format!("{name}[{}] := ({}). ", cell(&row[0]), rest.join(", "))
            }
            false if *add && keyed(name) => gone + &all,
            false if *add => all,
            false if new => gone,
            false => gone,
        };
        out += &all;
        let rows = facts.entry(name).or_default();
        rows.retain(|r| {
            if keyed(name) {
                r[0] != row[0]
            } else {
                r != row
            }
        });
        if *add {
            rows.insert(row.clone());
        }
    }
    out
}

/// What the engine does, and whether it may fail with a number that is too large.
pub fn agrees(c: Case) {
    let mut looked = 0;
    let done = follow(&c, &mut looked);
    classify(looked > 0, "looks into a `not` row by row");
    if let Err(e) = done {
        signature(e.split(':').next().unwrap_or_default().to_string());
        panic!(
            "{e}\n  {}\n  {:?}\n  {}",
            show(&c.body),
            c.how,
            written(&c.facts)
        );
    }
}

fn follow(c: &Case, looked: &mut usize) -> Result<(), String> {
    let mut db = open(&c.facts);
    let done = compared(c, &mut db);
    *looked = db.probe_counts()[0];
    done?;
    never(c, &mut db)
}

/// Only if `Z3` is the path of that program: what it says if it finds that nothing can match. See
/// `docs/research_notes/smt-trial.md`.
fn solver(c: &Case, db: &Db<TursoConn>) -> Option<String> {
    let z3 = std::env::var("Z3").ok()?;
    let q = db.smt_question(&format!("?- {}.", show(&c.body))).ok()?;
    let mut run = Command::new(z3)
        .args(["-in", "-t:1000", "-memory:1000"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut to = run.stdin.take().unwrap();
    to.write_all(q.script.as_bytes()).unwrap();
    drop(to);
    let out = String::from_utf8(run.wait_with_output().unwrap().stdout).unwrap();
    let says: Vec<&str> = out.lines().collect();
    let known = |s: &&str| ["sat", "unsat", "unknown"].contains(s);
    assert!(
        says.iter().all(known) && says.len() == q.ways,
        "{out}\n{}",
        q.script
    );
    classify(true, "asked Z3");
    classify(says.contains(&"unknown"), "Z3 doesn't know");
    let never = q.ways > 0 && says.iter().all(|s| *s == "unsat");
    classify(never, "Z3 finds what our warnings don't");
    never.then(|| format!("by Z3, for\n{}", q.script))
}

/// If a warning says that nothing can match, nothing does.
fn never(c: &Case, db: &mut Db<TursoConn>) -> Result<(), String> {
    let Ok(q) = db.prepare(&format!("?- {}.", show(&c.body))) else {
        return Ok(());
    };
    let says = |w: &&mentat_datalog::Warning| w.message.contains("there is never a match");
    let own = q.warnings().iter().find(says).map(ToString::to_string);
    classify(own.is_some(), "warns that nothing can match");
    let by_z3 = own.is_none();
    let Some(w) = own.or_else(|| solver(c, db)) else {
        return Ok(());
    };
    // It says so for all facts there can be, so try some others.
    let mut seed = 7u64;
    let mut next = |n: u64| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        i64::try_from((seed >> 33) % n).unwrap()
    };
    for _ in 0..if by_z3 { 60 } else { 0 } {
        let mut facts = Facts::new();
        for (name, width, most) in [
            ("p", 1, 4),
            ("q", 1, 4),
            ("e", 2, 8),
            ("k", 2, 5),
            ("t", 3, 5),
        ] {
            for _ in 0..next(most) {
                let mut row: Row = (0..width).map(|_| Some(next(12) - 4)).collect();
                if keyed(name) && next(3) == 0 {
                    row[1] = None;
                }
                put(&mut facts, name, row);
            }
        }
        let world = World::new(&facts);
        let found = world.solve(&c.body, &columns(&c.body), &Env::new());
        if !found.is_empty() && !world.too_large.get() {
            return Err(format!("wrong: {w}\nwith {}", written(&facts)));
        }
    }
    let world = World::new(&c.facts);
    match world
        .solve(&c.body, &columns(&c.body), &Env::new())
        .is_empty()
    {
        true => Ok(()),
        false => Err(format!("wrong warning: {w}")),
    }
}

fn compared(c: &Case, db: &mut Db<TursoConn>) -> Result<(), String> {
    let (parts, needed) = c.whole();
    let body = match c.how {
        Use::Ask | Use::Prepared => question(&c.body),
        _ => show(&c.body),
    };
    db.set_pushdown(c.pushdown);
    db.set_probes(c.probes.0, c.probes.1);

    let may_fail = |e: &str| justified(e, &parts);
    let sense = c.sense();
    let refused = |e: &str| match &sense {
        Ok(()) => false,
        Err(_) => {
            let says = [
                "has no value",
                "what is `",
                "needs a value for",
                "appears only under `not`",
                "in a rule with a sum",
            ];
            says.iter().any(|s| e.contains(s))
        }
    };
    let ran = |r: Result<Vec<Answer>, mentat_datalog::Error>| r.map_err(|e| e.message);
    if by_zero(&parts) {
        let program = match &c.how {
            Use::Ask | Use::Prepared => format!("?- {body}."),
            Use::Rule(..) => format!("out(1) :- {body}."),
            Use::Count => format!("n(count()) :- {body}."),
            Use::Forbid(_) => format!(":- {body}."),
            Use::Delete => format!("-e(X, Y) :- {body}."),
            Use::Update => format!("k[X].y := Y :- {body}, k(X, _)."),
        };
        let got = match &c.how {
            Use::Prepared => db.prepare(&program).map(|_| ()).map_err(|e| e.message),
            _ => ran(db.run(&program)).map(|_| ()),
        };
        classify(true, "divides by a written zero");
        return match got {
            Err(e) if may_fail(&e) || refused(&e) || e.contains("in a rule with a sum") => Ok(()),
            got => Err(format!("a written zero: {got:?}")),
        };
    }
    // Either an error, or the answer that there would be without a limit for numbers. Which of
    // the two depends on where the database looks first.
    let matches = |facts: &Facts| {
        let world = World::new(facts);
        let all = world.solve(&parts, &needed, &Env::new());
        classify(world.too_large.get(), "too large even for the reference");
        (!world.too_large.get()).then_some(all)
    };
    // As they are, also if the engine couldn't give them.
    let rows = |all: &[Env], names: &Names| -> BTreeSet<Vec<i128>> {
        let row = |env: &Env| names.iter().map(|x| env[x]).collect();
        all.iter().map(row).collect()
    };
    let exact = |got: &BTreeSet<Vec<i64>>| -> BTreeSet<Vec<i128>> {
        let row = |r: &Vec<i64>| r.iter().map(|n| (*n).into()).collect();
        got.iter().map(row).collect()
    };
    // Compare what came out with the reference, if there is an answer.
    let check = |got: Result<BTreeSet<Vec<i64>>, String>, names: &Names| match got {
        Err(e) if refused(&e) => {
            classify(true, "refused, rightly");
            Ok(())
        }
        Err(e) if may_fail(&e) => {
            classify(true, "an error, rightly");
            Ok(())
        }
        Err(e) => Err(format!("an error: {e}")),
        Ok(got) => {
            if let Err(x) = sense {
                return Err(format!(
                    "not refused: `{x}` has no value, but it gives {got:?}"
                ));
            }
            match matches(&c.facts) {
                None => Ok(()),
                Some(all) => {
                    let want = rows(&all, names);
                    classify(!want.is_empty(), "some answers");
                    match want == exact(&got) {
                        true => Ok(()),
                        false => Err(format!("wrong answers: {got:?}, not {want:?}")),
                    }
                }
            }
        }
    };
    let shown = |a: &Answer| -> Result<(), String> {
        let found: Vec<&str> = a.columns.iter().map(String::as_str).collect();
        match found.len() == needed.len() && found.iter().all(|x| needed.contains(x)) {
            true => Ok(()),
            false => Err(format!("wrong columns: {found:?}")),
        }
    };

    match &c.how {
        Use::Ask => {
            let got = ran(db.run(&format!("?- {body}.")));
            if let Ok(a) = &got {
                shown(&a[0])?;
            }
            check(got.map(|a| sorted(&a[0])), &needed)
        }
        Use::Prepared => {
            let mut ready = match db.prepare(&format!("?- {body}.")) {
                Ok(p) => p,
                Err(e) => return check(Err(e.message), &needed),
            };
            let all = [("a", Value::Int(1)), ("b", Value::Int(3))];
            let used = all
                .into_iter()
                .filter(|(p, _)| body.contains(&format!("${p}")));
            let used: Vec<(&str, Value)> = used.collect();
            for _ in 0..2 {
                let got = ran(db.run_prepared(&mut ready, &used));
                check(got.map(|a| sorted(&a[0])), &needed)?;
            }
            Ok(())
        }
        Use::Rule(names, stored) => {
            let head: Vec<&str> = match names.is_empty() {
                true => vec!["1"],
                false => names.iter().copied().collect(),
            };
            let head = head.join(", ");
            let store = if *stored { ".store out" } else { "" };
            // A question leaves out names with a `_`.
            let asked = head.replace("_U", "Zu");
            let program = format!("out({head}) :- {body}. {store} ?- out({asked}).");
            check(ran(db.run(&program)).map(|a| sorted(&a[0])), names)
        }
        Use::Count => {
            let got = ran(db.run(&format!("n(count()) :- {body}. ?- n(N).")));
            if sense.is_ok() && reads(&parts) {
                return match got {
                    Err(e) if e.contains("in a rule with a sum") || may_fail(&e) => Ok(()),
                    // What is looked up outside is only compared inside.
                    Ok(a) if show(&parts).contains(['.', '[']) => {
                        let n = matches(&c.facts).map_or(0, |all| all.len());
                        let got = sorted(&a[0]);
                        match got.first().map_or(0, |r| r[0]) == n as i64 {
                            true => Ok(()),
                            false => Err(format!("wrong count: {got:?}, not {n}")),
                        }
                    }
                    got => Err(format!("counted: {got:?}")),
                };
            }
            match got {
                Ok(a) if sense.is_ok() => {
                    let Some(all) = matches(&c.facts) else {
                        return Ok(());
                    };
                    let want: BTreeSet<Vec<i64>> = match all.len() {
                        0 => [].into(),
                        n => [vec![n as i64]].into(),
                    };
                    let got = sorted(&a[0]);
                    match got == want {
                        true => Ok(()),
                        false => Err(format!("wrong count: {got:?}, not {want:?}")),
                    }
                }
                got => check(got.map(|a| sorted(&a[0])), &needed),
            }
        }
        Use::Forbid(steps) => {
            db.set_twice(true);
            let deny = format!(":- {body}.");
            // Whether it's fine with these facts, and else what an error has to say.
            let holds =
                |facts: &Facts, done: Result<Vec<Answer>, String>| match (matches(facts), done) {
                    (_, Err(e)) if may_fail(&e) => Ok(false),
                    (None, _) => Ok(false),
                    (Some(all), Ok(_)) if all.is_empty() => Ok(true),
                    (Some(_), Ok(_)) => Err("accepted".into()),
                    (Some(all), Err(e)) if !all.is_empty() && e.contains("constraint violated") => {
                        Ok(false)
                    }
                    (Some(all), Err(e)) => Err(format!("refused: {e}, with {all:?}")),
                };
            let done = ran(db.run(&deny));
            if sense.is_err() {
                return check(done.map(|_| BTreeSet::new()), &needed);
            }
            let mut now = c.facts.clone();
            if !holds(&now, done)? {
                classify(true, "violated from the start");
                return Ok(());
            }
            for s in steps {
                let mut next = now.clone();
                let text = edits(s, &mut next);
                let done = ran(db.run(&text));
                let fine = holds(&next, done).map_err(|e| format!("{e}\n  after {text}"))?;
                classify(!fine, "a write is refused");
                classify(fine, "a write is accepted");
                if fine {
                    now = next;
                }
                let all = db.violations(2).map_err(|e| e.message)?;
                if !matches!(
                    all[0].state,
                    ConstraintState::Holds | ConstraintState::Unknown(_)
                ) {
                    return Err(format!("violations: {all:?}"));
                }
            }
            // With other names, it's the same constraint.
            let mut other = deny.clone();
            for x in NAMES.into_iter().chain(THINGS).chain(["A", "B"]) {
                other = other.replace(x, &format!("{x}n"));
            }
            ran(db.run(&format!("- {other}")))?;
            let left = db.violations(1).map_err(|e| e.message)?;
            match left.iter().all(|c| c.text.starts_with('`')) {
                true => Ok(()),
                false => Err(format!("still there: {other}")),
            }
        }
        Use::Delete => {
            let got = ran(db.run(&format!("-e(X, Y) :- {body}. ?- e(X, Y).")));
            let gone = |left: BTreeSet<Vec<i64>>| -> BTreeSet<Vec<i64>> {
                let all = c.facts.get("e").into_iter().flatten();
                let all = all.map(|r| r.iter().map(|c| c.unwrap()).collect::<Vec<i64>>());
                all.filter(|r| !left.contains(r)).collect()
            };
            check(got.map(|a| gone(sorted(&a[0]))), &needed)
        }
        Use::Update => {
            let got = ran(db.run(&format!("k[X].y := Y :- {body}, k(X, _). ?- k(X, Y).")));
            let (Ok(a), Ok(())) = (&got, &sense) else {
                let two = |all: &[Env]| {
                    let all = rows(all, &needed);
                    let keys: BTreeSet<i128> = all.iter().map(|r| r[0]).collect();
                    keys.len() < all.len()
                };
                return match (&got, sense.is_ok().then(|| matches(&c.facts)).flatten()) {
                    // Two values for one row.
                    (Err(e), Some(all)) if !may_fail(e) && two(&all) => Ok(()),
                    _ => check(got.map(|a| sorted(&a[0])), &needed),
                };
            };
            let Some(all) = matches(&c.facts) else {
                return Ok(());
            };
            let mut want: BTreeMap<i128, i128> = BTreeMap::new();
            for r in c.facts.get("k").into_iter().flatten() {
                if let [Some(x), Some(y)] = r[..] {
                    want.insert(x.into(), y.into());
                }
            }
            for r in rows(&all, &needed) {
                want.insert(r[0], r[1]);
            }
            let want: BTreeSet<Vec<i128>> = want.into_iter().map(|(x, y)| vec![x, y]).collect();
            classify(!all.is_empty(), "some updates");
            let got = sorted(&a[0]);
            match exact(&got) == want {
                true => Ok(()),
                false => Err(format!("wrong update: {got:?}, not {want:?}")),
            }
        }
    }
}
