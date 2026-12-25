// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Stored results that follow changes to the facts.
//!
//! While a stored result is right, we note what is done to the relations it
//! reads: the rowids of new rows, and the values of rows that went. A row with new
//! values is in both. At the end of the transaction, or when a query needs the
//! result before that, we work this into the result. In
//!
//! ```prolog
//! path(A, B) :- edge(A, B).
//! path(A, C) :- path(A, B), edge(B, C).
//! .store path
//! ```
//!
//! every new row of `path` comes from a new `edge` or from another new `path`.
//! So each rule runs once for each of its atoms that has new rows, reading only
//! those there and everything elsewhere. Then the recursion goes on from the
//! rows that this added to the table, as if it had never stopped.
//!
//! # Rows that go
//!
//! If an `edge` goes, some rows of `path` may have another way to follow, but
//! only one that doesn't lead through themselves, so counting the ways isn't
//! enough. Instead ("delete and rederive"):
//!
//! 1. Find all rows with a way that used a row that went, or a row found like
//!    this (`lost`, `lost_again`). Nothing is taken out yet, so `path` still
//!    has its old rows. For the facts we have only the new ones and those that
//!    went. So where several atoms read facts that changed, there is a rule for
//!    each choice of them to read rows that went, and the others read the
//!    present ones.
//! 2. Take them out.
//! 3. Put those back that follow from what is left (`back`), and go on as with
//!    new facts.
//!
//! Under `not`, a new fact is one that takes rows away, and one that goes may
//! bring some.
//!
//! With a `merge`, only a row's own value counts in step 1: a way to a worse one
//! doesn't matter. A row that is left then has a way to its value that doesn't
//! lead through itself, because every step changes the value by a fixed amount.
//! For reals that is not so, since they are rounded: a cycle of steps down and
//! up could hold itself up. So those follow only if no step makes a value better.
//!
//! # Sums and counts
//!
//! Of these we find the groups that a change can touch, by the rule without its
//! sums: those of ways that used a row that went, and of ways that use a new one.
//! They are taken out and worked out again from all of their rows, but no others.
//!
//! One for everything there is has no groups. If a single atom of its rule reads
//! something that changed, we add up only what the new rows bring and what those that
//! went had, and the old total does for the rest. That is right for counts, for sums of
//! ints, and for `min` and `max` unless the best value may have gone. Reals would be
//! rounded in another order.
//!
//! # What can't follow
//!
//! Rules that need another recursion or sum that isn't stored: working that out
//! for each transaction could take longer than asking once. Neither can a result
//! that would lose many of its rows, as it does where nearly everything is
//! connected with everything. All of these
//! keep their old rows, for the next query to make again.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::Hasher;
use std::sync::Arc;

use sql_traits::conn::{SqlConn, SqlError, SqlRow, SqlValue};

use crate::ast::{Agg, Merge, Op, Value};
use crate::check::{subst, subst_body, Base, Col, IrAtom, IrRule, Rel, Schema, Type, L, T};
use crate::compile::{compile, go_on, quote, GoOn, Step, Ways, BY_ROWID};
use crate::db::Db;
use crate::demand::adds_up;
use crate::error::Result;
use crate::search::Search;
use crate::store::{all_of, row_hash, saved, values_hash};
use crate::types::Form;

/// Rules that one rule may turn into when we put others into it.
const MOST_RULES: usize = 64;

/// And how many literals such a rule may have. It doubles with each layer of rules that
/// use the one below twice, and the database joins at most 64 tables.
const MOST_LITERALS: usize = 40;

/// Positive atoms of one rule that read rows that went. Each choice of them is
/// a rule of its own.
const MOST_GONE: usize = 4;

/// What was done to a relation, apart from what cancels out.
#[derive(Clone, Default)]
pub(crate) struct Changed {
    /// The rowids of new rows, and of rows with new values.
    new: BTreeSet<i64>,
    /// Old values of rows that went or have new ones, and their hash.
    gone: Vec<(i64, Vec<SqlValue>)>,
}

/// What happened to something that a stored result reads.
#[derive(Clone, Copy)]
enum Change {
    /// `new_table` has its new rows, if there are any, and `gone_table` those
    /// that went.
    Rows {
        new: bool,
        gone: bool,
    },
    Other,
}

/// The stored results, and what they read.
#[derive(Clone, Default)]
pub(crate) struct Readers {
    /// For each relation with facts, the stored results made from it.
    of: BTreeMap<String, Vec<String>>,
    /// The stored results that each one reads, also through others.
    uses: BTreeMap<String, BTreeSet<String>>,
}

impl Readers {
    pub fn new(schema: &Schema, stores: &[String]) -> Readers {
        let mut out = Readers::default();
        for s in stores {
            for source in schema.sources(&all_of(schema, s)) {
                out.of.entry(source.into()).or_default().push(s.clone());
            }
            let (mut open, mut seen) = (vec![s], BTreeSet::new());
            while let Some(r) = open.pop() {
                for l in schema
                    .rules
                    .get(r)
                    .into_iter()
                    .flatten()
                    .flat_map(|r| &r.body)
                {
                    if let L::Is(a) | L::Not(a) = l {
                        if seen.insert(a.rel.clone()) {
                            open.push(&a.rel);
                        }
                    }
                }
            }
            seen.retain(|r| stores.contains(r));
            out.uses.insert(s.clone(), seen);
        }
        out
    }

    pub fn of(&self, rel: &str) -> &[String] {
        self.of.get(rel).map_or(&[], Vec::as_slice)
    }
}

/// The temporary table with the rowids of a relation's new rows.
pub(crate) fn new_table(rel: &str) -> String {
    format!("_dl_new_{rel}")
}

/// That table as a relation. Its name makes `compile` start from it.
fn new_rel(rel: &str) -> Rel {
    Rel {
        then: None,
        copied: false,
        name: format!("new#{rel}"),
        cols: vec![Col {
            name: "id".into(),
            sql: "id".into(),
            ty: Type {
                base: Base::Int,
                of: None,
            },
            nullable: false,
            loose: false,
            numeric: false,
            form: Form::Own,
            target: None,
        }],
        key: vec![0],
        merge: None,
        table: new_table(rel),
        adopted: false,
        history: false,
        frozen: true,
        unique: true,
        search: Vec::new(),
        indexes: vec![vec![0]],
    }
}

/// The temporary table with the rows of a relation that went.
pub(crate) fn gone_table(rel: &str) -> String {
    format!("_dl_gone_{rel}")
}

/// That table as a relation, for `rel` or a stored result.
fn gone_rel(rel: &Rel) -> Rel {
    let col = |(i, c): (usize, &Col)| Col {
        name: format!("c{i}"),
        sql: format!("c{i}"),
        loose: false,
        numeric: false,
        form: Form::Own,
        ..c.clone()
    };
    Rel {
        name: format!("gone#{}", rel.name),
        cols: rel.cols.iter().enumerate().map(col).collect(),
        key: Vec::new(),
        table: gone_table(&rel.name),
        adopted: false,
        history: false,
        search: Vec::new(),
        // None, but there are few rows.
        indexes: (0..rel.cols.len()).map(|i| vec![i]).collect(),
        ..rel.clone()
    }
}

/// The temporary table with the groups of a sum that a change touches.
pub(crate) fn groups_table(rel: &str) -> String {
    format!("_dl_groups_{rel}")
}

/// That table as a relation.
fn groups_rel(own: &Rel) -> Rel {
    let cols: Vec<Col> = own.key.iter().map(|i| own.cols[*i].clone()).collect();
    let key: Vec<usize> = (0..cols.len()).collect();
    Rel {
        name: format!("groups#{}", own.name),
        cols,
        key: key.clone(),
        table: groups_table(&own.name),
        indexes: vec![key],
        ..own.clone()
    }
}

/// The rowids of a stored result's rows that may have to go: the relation, and
/// its temporary table.
fn lost(name: &str) -> (String, String) {
    (format!("lost#{name}"), format!("_dl_lost_{name}"))
}

/// `rule`, with the rules of others in place of the atoms that read them. Atoms
/// stay if that isn't possible: `reads_tables` tells. `None` if there would be
/// too many.
pub(crate) fn unfold(schema: &Schema, own: &str, rule: &IrRule) -> Option<Vec<IrRule>> {
    let (mut open, mut done, mut n) = (vec![rule.clone()], Vec::new(), 0);
    while let Some(r) = open.pop() {
        let into = |l: &L| -> Option<&Vec<IrRule>> {
            let L::Is(a) = l else { return None };
            let null = |t: &T| *t == T::Const(Value::Null);
            let known = a.rel == own
                || schema.stored(&a.rel).is_some()
                || schema.merge(&a.rel).is_some()
                || schema.groups.contains_key(&a.rel)
                || a.args.iter().flatten().any(null);
            let rules = schema.rules.get(&a.rel).filter(|_| !known)?;
            rules.iter().all(|r| r.aggs.is_empty()).then_some(rules)
        };
        match r
            .body
            .iter()
            .enumerate()
            .find_map(|(i, l)| Some((i, into(l)?)))
        {
            None => done.push(r),
            Some((i, rules)) => {
                for other in rules {
                    n += 1;
                    open.push(inline(&r, i, other, n));
                }
            }
        }
        let long = open.last().is_some_and(|r| r.body.len() > MOST_LITERALS);
        if long || open.len() + done.len() > MOST_RULES {
            return None;
        }
    }
    Some(done)
}

fn variables(rule: &IrRule) -> BTreeSet<String> {
    let mut vars = BTreeSet::new();
    let mut note = |t: &T| {
        t.each_var(&mut |v| {
            vars.insert(v.to_string());
        });
    };
    rule.head.iter().for_each(&mut note);
    for l in &rule.body {
        match l {
            L::Is(a) | L::Not(a) => a.args.iter().flatten().for_each(&mut note),
            L::Cmp(_, a, b) => [a, b].into_iter().for_each(&mut note),
        }
    }
    vars
}

/// `rule` with the body of `other` in place of atom `at`. `n`: a number for the names of its
/// variables, or a later one if `rule` has such names. It may have been written out before.
pub(crate) fn inline(rule: &IrRule, at: usize, other: &IrRule, mut n: usize) -> IrRule {
    let mut out = rule.clone();
    let mut other = other.clone();
    let there = variables(rule);
    while there.iter().any(|v| v.starts_with(&format!("{n}."))) {
        n += 1;
    }
    for v in variables(&other) {
        // No program has a name with a dot.
        let new = T::Var(format!("{n}.{v}"));
        other.head.iter_mut().for_each(|t| subst(t, &v, &new));
        subst_body(&mut other.body, &v, &new);
    }
    let call = out.body.remove(at);
    out.body.splice(at..at, other.body);
    let L::Is(call) = call else { return out };
    let mut pairs: Vec<(T, T)> = call
        .args
        .into_iter()
        .zip(other.head)
        .filter_map(|(a, h)| Some((a?, h)))
        .collect();
    pairs.reverse();
    while let Some((a, h)) = pairs.pop() {
        let (v, to) = match (&a, &h) {
            _ if a == h => continue,
            (_, T::Var(v)) if !a.has(v) => (v.clone(), a),
            (T::Var(v), _) if !h.has(v) => (v.clone(), h),
            _ => {
                out.body.push(L::Cmp(Op::Eq, a, h));
                continue;
            }
        };
        for (a, h) in &mut pairs {
            subst(a, &v, &to);
            subst(h, &v, &to);
        }
        out.head.iter_mut().for_each(|t| subst(t, &v, &to));
        subst_body(&mut out.body, &v, &to);
    }
    out
}

/// Whether nothing in the body has to be worked out first, apart from `own`.
pub(crate) fn reads_tables(schema: &Schema, own: &str, rule: &IrRule) -> bool {
    rule.body.iter().all(|l| match l {
        L::Is(a) => a.rel == own || schema.stored(&a.rel).is_some() && Search::of(&a.rel).is_none(),
        L::Not(a) => schema.stored(&a.rel).is_some(),
        L::Cmp(..) => true,
    })
}

/// The rules to work changes into a result with.
#[derive(Default)]
struct Go {
    /// Each finds a sign that rounding could make the result wrong.
    signs: Vec<IrRule>,
    /// Find the rowids of rows that may have to go: once, and again.
    lost: Vec<IrRule>,
    lost_again: Vec<IrRule>,
    /// Put those back that still follow.
    back: Vec<IrRule>,
    /// Add rows: once, and again.
    once: Vec<IrRule>,
    again: Vec<IrRule>,
}

pub(crate) fn atom(rel: String, args: Vec<Option<T>>) -> L {
    L::Is(IrAtom { rel, args })
}

/// `a` as an atom that reads only new rows: one that finds their rowids, and one
/// that looks them up.
fn only_new(a: &IrAtom) -> [L; 2] {
    // The hidden column after the others is the rowid.
    let row = Some(T::Var("#new".into()));
    let args = a.args.iter().cloned().chain([row.clone()]).collect();
    [
        atom(format!("new#{}", a.rel), vec![row]),
        atom(a.rel.clone(), args),
    ]
}

/// The body for each choice of the atoms `gone` to read rows that went. Those
/// come first.
fn choices(body: &[L], gone: &[usize]) -> Vec<Vec<L>> {
    let one = |choice: usize| {
        let (mut first, mut rest) = (Vec::new(), Vec::new());
        for (i, l) in body.iter().enumerate() {
            let at = gone.iter().position(|g| *g == i);
            match l {
                L::Is(a) if at.is_some_and(|n| choice & (1 << n) != 0) => {
                    first.push(atom(format!("gone#{}", a.rel), a.args.clone()));
                }
                l => rest.push(l.clone()),
            }
        }
        first.append(&mut rest);
        first
    };
    (0..1 << gone.len()).map(one).collect()
}

/// Which literals of a body read something that changed.
struct Touched {
    /// Positive atoms with new rows, and those with rows that went.
    new: Vec<usize>,
    gone: Vec<usize>,
    /// The same under `not`.
    not_new: Vec<usize>,
    not_gone: Vec<usize>,
}

impl Touched {
    fn of(r: &IrRule, touched: &dyn Fn(&str) -> (bool, bool)) -> Touched {
        let at = |f: &dyn Fn(&L) -> bool| -> Vec<usize> {
            (0..r.body.len()).filter(|i| f(&r.body[*i])).collect()
        };
        Touched {
            new: at(&|l| matches!(l, L::Is(a) if touched(&a.rel).0)),
            gone: at(&|l| matches!(l, L::Is(a) if touched(&a.rel).1)),
            not_new: at(&|l| matches!(l, L::Not(a) if touched(&a.rel).0)),
            not_gone: at(&|l| matches!(l, L::Not(a) if touched(&a.rel).1)),
        }
    }

    fn none(&self) -> bool {
        let all = [&self.new, &self.gone, &self.not_new, &self.not_gone];
        all.iter().all(|v| v.is_empty())
    }

    /// Bodies that match in every way that the old rows had and that is gone, and
    /// perhaps in others.
    fn lost(&self, r: &IrRule) -> Vec<Vec<L>> {
        // The old rows were found without the new ones.
        let mut old = r.body.clone();
        let mut keep = (0..r.body.len()).map(|i| !self.not_new.contains(&i));
        old.retain(|_| keep.next().unwrap_or(true));
        let shift = |i: &usize| i - self.not_new.iter().filter(|n| *n < i).count();
        let gone: Vec<usize> = self.gone.iter().map(shift).collect();
        let starts = self.not_new.iter().filter_map(|i| match &r.body[*i] {
            L::Not(a) => Some(only_new(a).to_vec()),
            _ => None,
        });
        let mut out = Vec::new();
        for start in [Vec::new()].into_iter().chain(starts) {
            for mut body in choices(&old, &gone) {
                if start.is_empty() && !body.iter().any(is_gone) {
                    continue;
                }
                body.splice(0..0, start.iter().cloned());
                out.push(body);
            }
        }
        out
    }

    /// Bodies that match in every way that is new.
    fn found(&self, r: &IrRule) -> Vec<Vec<L>> {
        let mut out = Vec::new();
        for i in &self.new {
            let mut body = r.body.clone();
            let L::Is(a) = &r.body[*i] else { continue };
            let [start, look] = only_new(a);
            body[*i] = look;
            body.insert(0, start);
            out.push(body);
        }
        for i in &self.not_gone {
            let mut body = r.body.clone();
            let L::Not(a) = &r.body[*i] else { continue };
            body.insert(0, atom(format!("gone#{}", a.rel), a.args.clone()));
            out.push(body);
        }
        out
    }
}

/// Whether rows of `rel` are new and whether some went, also for what rules make
/// of relations that `changed`.
fn touched(
    schema: &Schema,
    name: &str,
    changed: &BTreeMap<&str, (bool, bool)>,
    rel: &str,
) -> (bool, bool) {
    match schema.stored(rel) {
        Some(_) => changed.get(rel).copied().unwrap_or_default(),
        None if rel == name || !schema.rules.contains_key(rel) => (false, false),
        None => {
            let from = schema.sources(&all_of(schema, rel));
            let all = from.iter().filter_map(|s| changed.get(s));
            all.fold((false, false), |a, b| (a.0 | b.0, a.1 | b.1))
        }
    }
}

/// `None` if the result can't follow, or if it would take longer than it is
/// worth. `changed`: whether rows of a relation are new, and whether some went.
fn plan(schema: &Schema, name: &str, changed: &BTreeMap<&str, (bool, bool)>) -> Option<Go> {
    if schema.groups.get(name).is_some_and(|g| g.len() > 1) {
        return None;
    }
    let touched = |rel: &str| touched(schema, name, changed, rel);
    let mut rules = Vec::new();
    for rule in schema.rules.get(name)? {
        rules.append(&mut unfold(schema, name, rule)?);
    }
    let loses = rules.iter().flat_map(|r| &r.body).any(|l| match l {
        L::Is(a) => touched(&a.rel).1,
        L::Not(a) => touched(&a.rel).0,
        L::Cmp(..) => false,
    });
    let merge = schema.merge(name);
    let mut go = Go::default();
    for r in rules {
        let own: Vec<usize> = (0..r.body.len())
            .filter(|i| matches!(&r.body[*i], L::Is(a) if a.rel == name))
            .collect();
        let at = Touched::of(&r, &touched);
        if at.none() && own.is_empty() && !loses {
            continue;
        }
        if !r.aggs.is_empty() || !reads_tables(schema, name, &r) || at.gone.len() > MOST_GONE {
            return None;
        }
        if let Some((m, how)) = merge.filter(|_| !own.is_empty()) {
            // A better value must never lead to a worse one. And reals that are
            // added in another order are rounded differently.
            let real = schema.rels[name].cols[m].ty.base == Base::Real;
            let sums = real && !matches!(r.head[m], T::Var(_));
            if !own.iter().all(|at| adds_up(&r, *at, m)) || sums && own.len() > 1 {
                return None;
            }
            if sums && loses {
                go.signs.append(&mut signs(&r, own[0], m, how, &at.gone)?);
            }
        }

        // A row of the result, and its rowid.
        let row = |r: &IrRule| {
            let row = T::Var("#row".into());
            let args = r.head.iter().cloned().chain([row.clone()]).map(Some);
            (vec![row], atom(name.to_string(), args.collect()))
        };
        if loses {
            for mut body in at.lost(&r) {
                let (head, last) = row(&r);
                body.push(last);
                go.lost.push(IrRule {
                    head,
                    body,
                    aggs: Vec::new(),
                });
            }
            for i in &own {
                let L::Is(a) = &r.body[*i] else { continue };
                let (head, last) = row(&r);
                let from = T::Var("#from".into());
                let mut body = r.body.clone();
                let args = a.args.iter().cloned().chain([Some(from.clone())]);
                body[*i] = atom(name.to_string(), args.collect());
                body.insert(0, atom(self::lost(name).0, vec![Some(from)]));
                body.push(last);
                go.lost_again.push(IrRule {
                    head,
                    body,
                    aggs: Vec::new(),
                });
            }
            // The facts come first: a result often has very many rows for one
            // value, and by then more is known of the one we need.
            let args = r.head.iter().enumerate();
            let args = args.map(|(i, t)| (merge.map(|m| m.0) != Some(i)).then(|| t.clone()));
            let mut body = vec![atom(format!("gone#{name}"), args.collect())];
            let (mine, facts): (Vec<_>, Vec<_>) = r
                .body
                .iter()
                .cloned()
                .enumerate()
                .partition(|(i, _)| own.contains(i));
            body.extend(facts.into_iter().chain(mine).map(|l| l.1));
            if !linked(&body) {
                return None;
            }
            go.back.push(IrRule { body, ..r.clone() });
        }
        for body in at.found(&r) {
            go.once.push(IrRule { body, ..r.clone() });
        }
        if !own.is_empty() {
            go.again.push(r);
        }
    }
    Some(go)
}

/// The body of a sum's rule, for some groups only.
fn of_groups(own: &Rel, rule: &IrRule) -> Vec<L> {
    let args = own.key.iter().map(|i| Some(rule.head[*i].clone()));
    let mut body = vec![atom(format!("groups#{}", own.name), args.collect())];
    body.extend(rule.body.iter().cloned());
    body
}

fn is_gone(l: &L) -> bool {
    matches!(l, L::Is(a) if a.rel.starts_with("gone#"))
}

/// Whether each atom shares a variable with those before it, or has a constant.
/// Otherwise we would read all its rows for each row we want.
fn linked(body: &[L]) -> bool {
    let mut atoms: Vec<&IrAtom> = body
        .iter()
        .filter_map(|l| match l {
            L::Is(a) => Some(a),
            _ => None,
        })
        .collect();
    let mut bound: BTreeSet<&str> = BTreeSet::new();
    let mut first = true;
    while !atoms.is_empty() {
        let next = atoms.iter().position(|a| {
            first
                || a.args.iter().flatten().any(|t| {
                    let mut known = false;
                    t.each_var(&mut |v| known |= bound.contains(v));
                    known || t.fixed()
                })
        });
        let Some(next) = next else { return false };
        for t in atoms.remove(next).args.iter().flatten() {
            if let T::Var(v) = t {
                bound.insert(v);
            }
        }
        first = false;
    }
    true
}

/// Rules that find a step to a better value, for a rule that adds something to
/// column `m` of its own atom.
fn signs(rule: &IrRule, own: usize, m: usize, how: Merge, gone: &[usize]) -> Option<Vec<IrRule>> {
    let L::Is(a) = &rule.body[own] else {
        return None;
    };
    let Some(T::Var(v)) = &a.args[m] else {
        return None;
    };
    let zero = T::Const(Value::Real(0.0));
    let mut step = rule.head[m].clone();
    subst(&mut step, v, &zero);
    let better = match how {
        Merge::Min => Op::Lt,
        Merge::Max => Op::Gt,
    };
    let mut out: Vec<IrRule> = Vec::new();
    for mut body in choices(&rule.body, gone) {
        // Only what the step is made of. Without the recursive atom, others may
        // have nothing in common.
        let mut vars = BTreeSet::new();
        step.each_var(&mut |v| {
            vars.insert(v.to_string());
        });
        body.retain(|l| {
            let has = |a: &IrAtom| {
                let mut args = a.args.iter().flatten();
                args.any(|t| vars.iter().any(|v| t.has(v)))
            };
            matches!(l, L::Is(b) if b.rel != a.rel && has(b))
        });
        let mut known = true;
        step.each_var(&mut |v| {
            let has = |l: &L| matches!(l, L::Is(a) if a.args.iter().flatten().any(|t| t.has(v)));
            known &= body.iter().any(has);
        });
        if !known {
            return None;
        }
        body.push(L::Cmp(better, step.clone(), zero.clone()));
        if out.iter().any(|r| r.body == body) {
            continue;
        }
        out.push(IrRule {
            head: Vec::new(),
            body,
            aggs: Vec::new(),
        });
    }
    Some(out)
}

fn values(r: &dyn SqlRow, n: usize) -> std::result::Result<Vec<SqlValue>, SqlError> {
    (0..n).map(|i| r.get_value(i)).collect()
}

/// A total from the old one, that of the rows that came, and that of those that went.
/// `None` if they don't tell.
fn combine(
    agg: Agg,
    old: Option<SqlValue>,
    new: Option<SqlValue>,
    gone: Option<SqlValue>,
) -> Option<SqlValue> {
    if matches!(agg, Agg::Sum | Agg::Count) {
        let int = |v: Option<SqlValue>| match v {
            None => Some(0),
            Some(SqlValue::Integer(i)) => Some(i128::from(i)),
            Some(_) => None,
        };
        let sum = int(old)? + int(new)? - int(gone)?;
        return i64::try_from(sum).ok().map(SqlValue::Integer);
    }
    let better = |a: &SqlValue, b: &SqlValue| {
        let o = match (a, b) {
            (SqlValue::Integer(a), SqlValue::Integer(b)) => a.cmp(b),
            (SqlValue::Real(a), SqlValue::Real(b)) => a.partial_cmp(b)?,
            (SqlValue::Text(a), SqlValue::Text(b)) => a.cmp(b),
            (SqlValue::Blob(a), SqlValue::Blob(b)) => a.cmp(b),
            _ => return None,
        };
        Some(if agg == Agg::Min {
            o.is_lt()
        } else {
            o.is_gt()
        })
    };
    match (old, new, gone) {
        (Some(old), _, Some(gone)) if !better(&old, &gone)? => None,
        (Some(old), Some(new), _) => Some(if better(&new, &old)? { new } else { old }),
        (old, new, _) => old.or(new),
    }
}

impl<C: SqlConn> Db<C> {
    /// Before the first change to `rel`: see which results are right, because
    /// afterwards we couldn't tell.
    pub(crate) fn check_stores(&self, rel: &Rel) -> Result<()> {
        for name in self.state.readers.of(&rel.name) {
            if self.known.ready.borrow().contains(name)
                || !self.known.checked.borrow_mut().insert(name.clone())
            {
                continue;
            }
            if self.is_right(&self.state.schema, name)? {
                self.known.ready.borrow_mut().insert(name.clone());
            }
        }
        Ok(())
    }

    /// Whether new rows of `rel` have to be noted.
    pub(crate) fn is_read(&self, rel: &Rel) -> bool {
        let ready = self.known.ready.borrow();
        let mut readers = self.state.readers.of(&rel.name).iter();
        readers.any(|s| ready.contains(s))
    }

    /// Note new rows, for a relation that `is_read`.
    pub(crate) fn note_new(&self, rel: &Rel, rows: impl Iterator<Item = i64>) {
        let mut rows = rows.peekable();
        if rows.peek().is_some() {
            self.note_change(rel, |c| c.new.extend(rows));
        }
    }

    /// Before rows of `rel` change or go, note their values, if a result or a
    /// constraint reads them. `sql` gives the rowid, then all columns. `stay`: they get new ones.
    pub(crate) fn note_old(
        &self,
        rel: &Rel,
        stay: bool,
        keep: bool,
        sql: &str,
        args: &[SqlValue],
    ) -> Result<()> {
        self.note_kinds(rel, stay, true);
        let (read, guarded) = (self.is_read(rel), self.wants_rows(rel, stay, true));
        if !read && !guarded {
            return Ok(());
        }
        let mut rows: Vec<(i64, Vec<SqlValue>)> = Vec::new();
        let mut each = |r: &dyn SqlRow| {
            let row = (1..=rel.cols.len()).map(|i| r.get_value(i));
            rows.push((r.get_i64(0)?, row.collect::<std::result::Result<_, _>>()?));
            Ok(())
        };
        if keep {
            self.conn.query_cached(sql, args, &mut each)?;
        } else {
            self.conn.query(sql, args, &mut each)?;
        }
        if rows.is_empty() {
            return Ok(());
        }
        if guarded {
            let new: Vec<i64> = rows.iter().filter(|_| stay).map(|r| r.0).collect();
            let gone = rows.iter().map(|r| r.1.clone()).collect();
            self.note_rows(rel, &new, gone);
        }
        if !read {
            return Ok(());
        }
        self.note_change(rel, |c| {
            for (id, row) in rows {
                // One that came in this transaction was never in the result.
                let ours = if stay {
                    !c.new.insert(id)
                } else {
                    c.new.remove(&id)
                };
                if !ours {
                    c.gone.push((values_hash(&row), row));
                }
            }
        });
        Ok(())
    }

    fn note_change(&self, rel: &Rel, f: impl FnOnce(&mut Changed)) {
        let rows = self.known.hashes.borrow().get(&rel.name).map_or(0, |h| h.1);
        let mut changes = self.known.changes.borrow_mut();
        let c = Arc::make_mut(changes.entry(rel.name.clone()).or_default());
        f(c);
        // With so many, it takes as long to make the results again.
        if c.new.len() + c.gone.len() > rows / 4 + 1000 {
            drop(changes);
            self.outdate(&rel.name);
        }
    }

    /// Rows of `rel` changed, and we don't know which.
    pub(crate) fn outdate(&self, rel: &str) {
        for name in self.state.readers.of(rel) {
            self.known.ready.borrow_mut().remove(name);
            // It was right, so there is nothing to find out.
            self.known.checked.borrow_mut().insert(name.clone());
        }
        self.known.changes.borrow_mut().remove(rel);
        self.known.hashes.borrow_mut().remove(rel);
    }

    /// Bring the stored results up to date with the changes noted so far.
    ///
    /// Those we can't do keep their rows and the note of what they were made
    /// from, which no longer fits the facts. So the next query makes them again.
    pub(crate) fn follow(&self) -> Result<()> {
        let noted = self.known.changes.take();
        if noted.is_empty() {
            return Ok(());
        }
        let mut changed: BTreeMap<String, Change> = BTreeMap::new();
        for (rel, c) in &noted {
            if !c.new.is_empty() {
                self.put_new(rel, c.new.iter().copied())?;
            }
            if !c.gone.is_empty() {
                let r = gone_rel(&self.state.schema.rels[rel]);
                self.empty_gone(&r)?;
                let values: Vec<SqlValue> = c.gone.iter().flat_map(|r| &r.1).cloned().collect();
                let table = format!("temp.{}", quote(&r.table));
                self.insert_rows(&table, r.cols.len(), &values)?;
            }
            self.change_hashes(rel, c)?;
            let (new, gone) = (!c.new.is_empty(), !c.gone.is_empty());
            if new || gone {
                changed.insert(rel.clone(), Change::Rows { new, gone });
            }
        }
        let readers = &self.state.readers;
        let mut names: BTreeSet<&String> = changed.keys().flat_map(|r| readers.of(r)).collect();
        // Those that others use come first. If two use each other, neither does.
        while !names.is_empty() {
            let waits = |n: &String| readers.uses[n].iter().any(|u| u != n && names.contains(u));
            let next = names.iter().copied().find(|n| !waits(n));
            let Some(name) = next else {
                for n in names {
                    self.known.ready.borrow_mut().remove(n);
                }
                break;
            };
            names.remove(name);
            if !self.known.ready.borrow().contains(name) {
                changed.insert(name.clone(), Change::Other);
                continue;
            }
            // The facts are fine even if a rule fails on them. The next query
            // that needs the result will say so.
            let saved = self.enter("BEGIN")?;
            let done = match self.follow_one(name, &changed) {
                Ok(Some(c)) => self.leave().map(|_| Some(c)),
                // It may have begun.
                other => {
                    // Such as a number that gets too large, but no bug of ours.
                    debug_assert!(
                        !matches!(&other, Err(e) if e.message.starts_with("database error")
                            // From our tests.
                            && !e.message.ends_with("injected failure")),
                        "following `{name}`: {:?}",
                        other.err()
                    );
                    self.back(&saved);
                    if self.broken.get() || other.as_ref().is_err_and(|e| e.stopped) {
                        return other.map(|_| ());
                    }
                    Ok(None)
                }
            };
            match done? {
                Some(c) => {
                    self.known.followed.set(self.known.followed.get() + 1);
                    if !matches!(
                        c,
                        Change::Rows {
                            new: false,
                            gone: false
                        }
                    ) {
                        changed.insert(name.clone(), c);
                    }
                }
                None => {
                    self.known.ready.borrow_mut().remove(name);
                    changed.insert(name.clone(), Change::Other);
                }
            }
        }
        for (rel, c) in &changed {
            let Change::Rows { new, gone } = c else {
                continue;
            };
            if *new {
                self.empty(&new_table(rel))?;
            }
            if *gone {
                self.empty(&gone_table(rel))?;
            }
        }
        Ok(())
    }

    /// Our temporary tables stay for the next transaction.
    fn empty(&self, table: &str) -> Result<()> {
        let sql = format!("DELETE FROM temp.{}", quote(table));
        self.conn.execute_cached(&sql, &[])?;
        Ok(())
    }

    /// Make the table for rows that went, or empty it.
    pub(crate) fn empty_gone(&self, gone: &Rel) -> Result<()> {
        let cols: Vec<String> = gone
            .cols
            .iter()
            .map(|c| format!("{} {}", c.sql, c.ty.base.sql()))
            .collect();
        self.conn.execute_batch(&format!(
            "CREATE TEMP TABLE IF NOT EXISTS {} ({})",
            quote(&gone.table),
            cols.join(", ")
        ))?;
        self.empty(&gone.table)
    }

    /// Fill the table of new rowids.
    fn put_new(&self, rel: &str, ids: impl Iterator<Item = i64>) -> Result<()> {
        let table = new_table(rel);
        self.conn.execute_batch(&format!(
            "CREATE TEMP TABLE IF NOT EXISTS {} (id INTEGER PRIMARY KEY)",
            quote(&table)
        ))?;
        self.empty(&table)?;
        let ids: Vec<SqlValue> = ids.map(SqlValue::Integer).collect();
        self.insert_rows(&format!("temp.{}", quote(&table)), 1, &ids)
    }

    /// Bring what we know about a relation's rows up to date.
    fn change_hashes(&self, rel: &str, c: &Changed) -> Result<()> {
        let r = &self.state.schema.rels[rel];
        let cols: Vec<String> = r.cols.iter().map(|c| c.read("t.")).collect();
        let sql = format!(
            "SELECT {} FROM temp.{} AS n CROSS JOIN {} AS t {BY_ROWID} WHERE t._rowid_ = n.id",
            cols.join(", "),
            quote(&new_table(rel)),
            quote(&r.table)
        );
        let gone = |sum: i64, r: &(i64, _)| sum.wrapping_sub(r.0);
        let mut sum = c.gone.iter().fold(0, gone);
        if !c.new.is_empty() {
            self.conn.query_cached(&sql, &[], &mut |r| {
                sum = sum.wrapping_add(row_hash(r)?.finish() as i64);
                Ok(())
            })?;
        }
        if let Some(h) = self.known.hashes.borrow_mut().get_mut(rel) {
            *h = (
                h.0.wrapping_add(sum),
                (h.1 + c.new.len()).saturating_sub(c.gone.len()),
            );
        }
        Ok(())
    }

    /// `None` if it can't follow: then undo what this did. Otherwise what
    /// happened to its own rows.
    fn follow_one(&self, name: &str, changed: &BTreeMap<String, Change>) -> Result<Option<Change>> {
        let readers = &self.state.readers;
        let other = |u: &String| u == name || matches!(changed.get(u), Some(Change::Other));
        // Its own name is there if it is recursive.
        if readers.uses[name]
            .iter()
            .any(|u| u != name && (other(u) || readers.uses[u].contains(name)))
        {
            return Ok(None);
        }
        let schema = &self.state.schema;
        let (mut inner, _) =
            self.stores_for(schema, &all_of(schema, name), &mut vec![name.into()])?;
        let kinds: BTreeMap<&str, (bool, bool)> = changed
            .iter()
            .filter_map(|(n, c)| match c {
                Change::Rows { new, gone } => Some((n.as_str(), (*new, *gone))),
                Change::Other => None,
            })
            .collect();
        let own = saved(schema, name);
        let more = Arc::make_mut(&mut inner);
        for rel in kinds.keys() {
            if let Some(r) = more.rels.get(*rel).cloned() {
                more.rels.insert(new_rel(rel).name, new_rel(rel));
                let gone = gone_rel(&r);
                more.rels.insert(gone.name.clone(), gone);
            }
        }
        let gone = gone_rel(&own);
        more.rels.insert(gone.name.clone(), gone);
        let groups = groups_rel(&own);
        more.rels.insert(groups.name.clone(), groups);

        let merge = inner.merge(name).is_some();
        let into = quote(&own.table);
        let last = if merge { "r" } else { "_rowid_" };
        // Not `max`, which may read all rows.
        let last = format!("SELECT {last} FROM {into} ORDER BY {last} DESC LIMIT 1");
        let (lost, before);
        let sum = inner.rules[name].iter().find(|r| !r.aggs.is_empty());
        if let Some(rule) = sum {
            if own.key.is_empty() {
                let Some((n, row)) = self.take_total(&inner, &own, rule, &kinds)? else {
                    return Ok(None);
                };
                lost = n;
                before = self.number(&last, &[])?.unwrap_or(0);
                if let Some(row) = row {
                    let names: Vec<&str> = own.cols.iter().map(|c| c.sql.as_str()).collect();
                    let table = format!("{into} ({})", names.join(", "));
                    self.insert_rows(&table, own.cols.len(), &row)?;
                }
            } else {
                let Some(n) = self.take_groups(&inner, &own, rule, &kinds)? else {
                    return Ok(None);
                };
                lost = n;
                before = self.number(&last, &[])?.unwrap_or(0);
                self.redo_groups(&inner, &own, rule)?;
            }
        } else {
            let Some(go) = plan(&inner, name, &kinds) else {
                return Ok(None);
            };
            lost = match go.lost.is_empty() {
                true => 0,
                false => match self.take_out(&inner, &own, &go)? {
                    Some(n) => n,
                    None => return Ok(None),
                },
            };
            before = self.number(&last, &[])?.unwrap_or(0);
            let first = before + i64::from(merge);
            let back = if lost > 0 { &go.back[..] } else { &[] };
            if !go.once.is_empty() || !back.is_empty() {
                let steps = go_on(&inner, name, &own.table, back, &go.once, &go.again);
                let more = Arc::make_mut(&mut inner);
                more.rels.insert(name.into(), own.clone());
                self.go(&inner, &steps, first, i64::MAX)?;
            }
        }
        self.wrote();
        let sql = "UPDATE _dl_stored SET data = ? WHERE rel = ?";
        let data = self.data_hash(schema, name)?;
        self.conn.execute_cached(sql, &[data.into(), name.into()])?;
        let after = self.number(&last, &[])?.unwrap_or(0);
        let grew = after != before;
        let rows = lost + usize::try_from(after - before).unwrap_or(0);
        self.store_changed(schema, name, Some(rows));
        let mut out = Change::Rows {
            new: grew,
            gone: lost > 0,
        };
        let mut uses = readers.uses.iter();
        if !uses.any(|(s, u)| s != name && u.contains(name)) {
            // Nobody needs to know.
            if lost > 0 {
                self.empty(&gone_table(name))?;
            }
            return Ok(Some(Change::Rows {
                new: false,
                gone: false,
            }));
        }
        if merge {
            return Ok(Some(if grew || lost > 0 { Change::Other } else { out }));
        }
        if let Change::Rows { new, gone } = &mut out {
            // Leave out what went and came back.
            let same = |a: &str, b: &str| {
                let one = |c: &Col| format!("{a}.{0} = {b}.{0}", c.sql);
                own.cols.iter().map(one).collect::<Vec<_>>().join(" AND ")
            };
            let went = format!("temp.{}", quote(&gone_table(name)));
            if grew {
                let mut ids = BTreeSet::new();
                let sql = format!("SELECT _rowid_ FROM {into} WHERE _rowid_ > ?");
                let mut note = |r: &dyn SqlRow| {
                    ids.insert(r.get_i64(0)?);
                    Ok(())
                };
                self.conn.query_cached(&sql, &[before.into()], &mut note)?;
                if lost > 0 {
                    let sql = format!(
                        "SELECT t._rowid_, g._rowid_ FROM {went} AS g CROSS JOIN {into} AS t WHERE {}",
                        same("t", "g")
                    );
                    let mut back: Vec<SqlValue> = Vec::new();
                    self.conn.query_cached(&sql, &[], &mut |r| {
                        ids.remove(&r.get_i64(0)?);
                        back.push(r.get_value(1)?);
                        Ok(())
                    })?;
                    let sql = format!("DELETE FROM {went} WHERE _rowid_ = ?");
                    *gone = back.len() < lost;
                    if *gone {
                        for id in back {
                            self.conn.execute_cached(&sql, &[id])?;
                        }
                    } else {
                        self.empty(&gone_table(name))?;
                    }
                }
                *new = !ids.is_empty();
                self.put_new(name, ids.into_iter())?;
            }
        }
        Ok(Some(out))
    }

    /// Work out the one row of `own`, a sum or count of everything, from the old one
    /// and the changes. If it is another one, take the old one out of its table and
    /// into the one for rows that went. Returns how many went, and the new row to put
    /// in, or `None` if that can't be known.
    fn take_total(
        &self,
        schema: &Arc<Schema>,
        own: &Rel,
        rule: &IrRule,
        changed: &BTreeMap<&str, (bool, bool)>,
    ) -> Result<Option<(usize, Option<Vec<SqlValue>>)>> {
        let at = Touched::of(rule, &|rel| touched(schema, &own.name, changed, rel));
        let once = |l: &L| match l {
            L::Is(a) | L::Not(a) => schema.stored(&a.rel).is_some_and(|r| r.unique),
            L::Cmp(..) => true,
        };
        let aggs: Vec<Agg> = rule.aggs.iter().flatten().copied().collect();
        let int = |i: usize| own.cols[i].ty.base == Base::Int;
        let adds = aggs.iter().enumerate().all(|(i, a)| match a {
            Agg::Sum => int(i),
            Agg::Count | Agg::Min | Agg::Max => true,
            // From an average alone, nobody can tell the next one.
            Agg::Distinct | Agg::Avg => false,
            Agg::Nth(_) => false,
        });
        let atoms: BTreeSet<usize> = at.new.iter().chain(&at.gone).copied().collect();
        let one = atoms.len() == 1 && at.not_new.is_empty() && at.not_gone.is_empty();
        if !one
            || !adds
            || aggs.len() != own.cols.len()
            || !reads_tables(schema, &own.name, rule)
            || !rule.body.iter().all(once)
        {
            return Ok(None);
        }

        let total = |body: Vec<L>| {
            let rule = IrRule {
                body,
                ..rule.clone()
            };
            self.first(schema, &rule)
        };
        let mut parts = [None, None];
        for (part, bodies) in parts.iter_mut().zip([at.found(rule), at.lost(rule)]) {
            if let Some(body) = bodies.into_iter().next() {
                *part = total(body)?;
            }
        }
        let [new, gone] = parts;
        let names: Vec<&str> = own.cols.iter().map(|c| c.sql.as_str()).collect();
        let (names, into) = (names.join(", "), quote(&own.table));
        let mut old = None;
        self.conn
            .query_cached(&format!("SELECT {names} FROM {into}"), &[], &mut |r| {
                old = Some(values(r, own.cols.len())?);
                Ok(())
            })?;
        let mut row = Vec::new();
        for (i, agg) in aggs.iter().enumerate() {
            let at = |r: &Option<Vec<SqlValue>>| r.as_ref().map(|r| r[i].clone());
            match combine(*agg, at(&old), at(&new), at(&gone)) {
                Some(v) => row.push(v),
                None => return Ok(None),
            }
        }
        let mut row = Some(row);
        if gone.is_some() {
            // Of nothing there is no row, rather than one with 0.
            let any = IrRule {
                head: vec![T::Const(Value::Int(1))],
                body: rule.body.clone(),
                aggs: Vec::new(),
            };
            let count = aggs.iter().position(|a| *a == Agg::Count);
            let none = match (count, &row) {
                (Some(i), Some(row)) => row[i] == SqlValue::Integer(0),
                _ => self.first(schema, &any)?.is_none(),
            };
            if none {
                row = None;
            }
        }
        if row.is_none() && old.is_none() || row == old || (new.is_none() && gone.is_none()) {
            return Ok(Some((0, None)));
        }
        let Some(old) = old else {
            return Ok(Some((0, row)));
        };
        let went = gone_rel(own);
        self.empty_gone(&went)?;
        let table = format!("temp.{}", quote(&went.table));
        self.insert_rows(&table, own.cols.len(), &old)?;
        self.conn
            .execute_cached(&format!("DELETE FROM {into}"), &[])?;
        Ok(Some((1, row)))
    }

    /// The first row that `rule` gives, which reads only tables.
    fn first(&self, schema: &Arc<Schema>, rule: &IrRule) -> Result<Option<Vec<SqlValue>>> {
        let mut plan = compile(schema, rule, &Ways::default(), false);
        self.add_indexes(schema, &plan, &[])?;
        plan.query.text += " LIMIT 1";
        let mut out = None;
        let none = HashMap::new();
        self.statement(&plan.query, &none, &HashMap::new(), true, &mut |r| {
            let row = values(r, rule.head.len())?;
            // SQL gives a sum of nothing as null.
            out = Some(row).filter(|r| !r.contains(&SqlValue::Null));
            Ok(())
        })?;
        Ok(out)
    }

    /// Find the groups of the sum `own` that the changes touch, and take their
    /// rows out of its table and into the one for rows that went. Returns how many,
    /// or `None` if it isn't worth it.
    fn take_groups(
        &self,
        schema: &Arc<Schema>,
        own: &Rel,
        rule: &IrRule,
        changed: &BTreeMap<&str, (bool, bool)>,
    ) -> Result<Option<usize>> {
        let at = Touched::of(rule, &|rel| touched(schema, &own.name, changed, rel));
        let once = |l: &L| match l {
            L::Is(a) | L::Not(a) => schema.stored(&a.rel).is_some_and(|r| r.unique),
            L::Cmp(..) => true,
        };
        if own.key.is_empty()
            || at.gone.len() > MOST_GONE
            || !reads_tables(schema, &own.name, rule)
            || !rule.body.iter().all(once)
            || !linked(&of_groups(own, rule))
        {
            return Ok(None);
        }
        let groups = groups_rel(own);
        let names: Vec<&str> = groups.cols.iter().map(|c| c.sql.as_str()).collect();
        let (names, table) = (names.join(", "), quote(&groups.table));
        let cols: Vec<String> = groups
            .cols
            .iter()
            .map(|c| format!("{} {} NOT NULL", c.sql, c.ty.base.sql()))
            .collect();
        self.conn.execute_batch(&format!(
            "CREATE TEMP TABLE IF NOT EXISTS {table} ({}, UNIQUE ({names})) STRICT",
            cols.join(", ")
        ))?;
        self.empty(&groups.table)?;
        for body in at.lost(rule).into_iter().chain(at.found(rule)) {
            let find = IrRule {
                head: own.key.iter().map(|i| rule.head[*i].clone()).collect(),
                body,
                aggs: Vec::new(),
            };
            let insert = format!("INSERT INTO temp.{table} ({names}) ");
            self.insert_from(schema, &find, &insert, " ON CONFLICT DO NOTHING")?;
        }

        // Of so many groups, taking all may be quicker. Those that have more rows
        // than others cost more than this expects.
        let into = quote(&own.table);
        let count = |t: &str| self.number(&format!("SELECT count(*) FROM {t}"), &[]);
        let some = count(&format!("temp.{table}"))?.unwrap_or(0) as f64;
        let all = (count(&into)?.unwrap_or(0) as f64).max(some).max(1.0);
        let hashes = self.known.hashes.borrow();
        let sources = self.state.schema.sources(rule);
        let rows = sources.iter().filter_map(|s| hashes.get(*s)).map(|h| h.1);
        let rows = rows.max().unwrap_or(0) as f64;
        if rows * some / all > rows / 4.0 + 1000.0 {
            return Ok(None);
        }

        let gone = gone_rel(own);
        self.empty_gone(&gone)?;
        let cols: Vec<String> = own.cols.iter().map(|c| format!("t.{}", c.sql)).collect();
        let same = own.key.iter().map(|i| &own.cols[*i].sql);
        let same: Vec<String> = same.map(|c| format!("t.{c} = g.{c}")).collect();
        let rows = format!(
            "FROM temp.{table} AS g CROSS JOIN {into} AS t WHERE {}",
            same.join(" AND ")
        );
        let sql = format!(
            "INSERT INTO temp.{} SELECT {} {rows}",
            quote(&gone.table),
            cols.join(", ")
        );
        self.conn.execute_cached(&sql, &[])?;
        let sql = format!("DELETE FROM {into} WHERE _rowid_ IN (SELECT t._rowid_ {rows})");
        self.conn.execute_cached(&sql, &[])?;
        let n = count(&format!("temp.{}", quote(&gone.table)))?;
        Ok(Some(n.unwrap_or(0) as usize))
    }

    /// Work out the groups that `take_groups` found.
    fn redo_groups(&self, schema: &Arc<Schema>, own: &Rel, rule: &IrRule) -> Result<()> {
        let names: Vec<&str> = own.cols.iter().map(|c| c.sql.as_str()).collect();
        let insert = format!("INSERT INTO {} ({}) ", quote(&own.table), names.join(", "));
        let rule = IrRule {
            body: of_groups(own, rule),
            ..rule.clone()
        };
        self.insert_from(schema, &rule, &insert, "")?;
        self.empty(&groups_table(&own.name))
    }

    /// Run `rule`, which reads only tables, inside an `INSERT`.
    fn insert_from(
        &self,
        schema: &Arc<Schema>,
        rule: &IrRule,
        insert: &str,
        end: &str,
    ) -> Result<()> {
        let mut plan = compile(schema, rule, &Ways::default(), false);
        self.add_indexes(schema, &plan, &[])?;
        plan.query.text = format!("{insert}{}{end}", plan.query.text);
        let none = HashMap::new();
        self.statement(&plan.query, &none, &HashMap::new(), true, &mut |_| Ok(()))
    }

    /// Take the rows of `own` that may have to go out of its table and into the
    /// one for rows that went. Returns how many, or `None` if it isn't worth it.
    fn take_out(&self, schema: &Arc<Schema>, own: &Rel, go: &Go) -> Result<Option<usize>> {
        let mut inner = Arc::clone(schema);
        let more = Arc::make_mut(&mut inner);
        // Here it is a table like others.
        more.rules.remove(&own.name);
        more.groups.remove(&own.name);
        more.rels.insert(own.name.clone(), own.clone());
        for r in &go.signs {
            let sign = compile(&inner, r, &Ways::default(), false);
            self.add_indexes(&inner, &sign, &[])?;
            let mut found = false;
            self.statement(
                &sign.query,
                &HashMap::new(),
                &HashMap::new(),
                true,
                &mut |_| {
                    found = true;
                    Ok(())
                },
            )?;
            if found {
                return Ok(None);
            }
        }
        let (rel, table) = lost(&own.name);
        self.conn.execute_batch(&format!(
            "CREATE TEMP TABLE IF NOT EXISTS {} (c0 INTEGER NOT NULL, UNIQUE (c0))",
            quote(&table)
        ))?;
        self.empty(&table)?;
        let into = quote(&own.table);
        let last = format!("SELECT _rowid_ FROM {into} ORDER BY _rowid_ DESC LIMIT 1");
        let most = self.number(&last, &[])?.unwrap_or(0) / 4 + 1000;
        let mut steps = go_on(&inner, &rel, &table, &[], &go.lost, &go.lost_again);
        for s in &mut steps.steps {
            if let Step::Loop(l) = s {
                // It ends, because it finds only rows that are there.
                l.grows = false;
            }
        }
        if !self.go(&inner, &steps, 0, most)? {
            return Ok(None);
        }
        let ids = format!("temp.{}", quote(&table));
        let n = self.number(&format!("SELECT count(*) FROM {ids}"), &[])?;
        let n = n.unwrap_or(0);
        if n > most {
            return Ok(None);
        }
        let n = n as usize;
        if n > 0 {
            let gone = gone_rel(own);
            self.empty_gone(&gone)?;
            let cols: Vec<String> = own.cols.iter().map(|c| format!("t.{}", c.sql)).collect();
            let sql = format!(
                "INSERT INTO temp.{} SELECT {} FROM {ids} AS n \
                 CROSS JOIN {into} AS t {BY_ROWID} WHERE t._rowid_ = n.c0",
                quote(&gone.table),
                cols.join(", ")
            );
            self.conn.execute_cached(&sql, &[])?;
            let sql = format!("DELETE FROM {into} WHERE _rowid_ IN (SELECT c0 FROM {ids})");
            self.conn.execute_cached(&sql, &[])?;
        }
        self.empty(&table)?;
        Ok(Some(n))
    }

    /// Run the steps, as `fixpoint` does with `first` and `most`.
    fn go(&self, schema: &Schema, steps: &GoOn, first: i64, most: i64) -> Result<bool> {
        self.uses(&steps.uses);
        self.add_needs(schema, &steps.needs, &[])?;
        let marks = HashMap::from([("$next".to_string(), first)]);
        for s in &steps.steps {
            match s {
                Step::Fill(sql) => {
                    self.statement(sql, &HashMap::new(), &marks, true, &mut |_| Ok(()))?;
                }
                Step::Loop(l) => {
                    if !self.fixpoint(l, &HashMap::new(), true, first, most)? {
                        return Ok(false);
                    }
                }
                _ => {}
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(rel: &str, args: &[T]) -> L {
        L::Is(IrAtom {
            rel: rel.into(),
            args: args.iter().cloned().map(Some).collect(),
        })
    }

    #[test]
    fn inlining() {
        let v = |s: &str| T::Var(s.into());
        let one = T::Const(Value::Int(1));
        let rule = |head: &[T], body: Vec<L>| IrRule {
            head: head.to_vec(),
            body,
            aggs: Vec::new(),
        };
        // d(X, X) and d(X, 1), read as d(A, B), d(A, A) and d(1, B).
        let twice = rule(&[v("X"), v("X")], vec![atom("e", &[v("X")])]);
        let fixed = rule(&[v("X"), one.clone()], vec![atom("e", &[v("X")])]);
        let show = |args: &[T], d: &IrRule| {
            let r = rule(args, vec![atom("d", args), atom("f", args)]);
            let r = inline(&r, 0, d, 7);
            format!("{:?} {:?}", r.head, r.body)
        };
        let want = |head: &[T], body: Vec<L>| format!("{head:?} {body:?}");
        assert_eq!(
            show(&[v("A"), v("B")], &twice),
            want(
                &[v("B"), v("B")],
                vec![atom("e", &[v("B")]), atom("f", &[v("B"), v("B")])]
            )
        );
        assert_eq!(
            show(&[v("A"), v("A")], &fixed),
            want(
                &[one.clone(), one.clone()],
                vec![
                    atom("e", &[one.clone()]),
                    atom("f", &[one.clone(), one.clone()])
                ]
            )
        );
        assert_eq!(
            show(&[one.clone(), v("B")], &fixed),
            want(
                &[one.clone(), one.clone()],
                vec![
                    atom("e", &[one.clone()]),
                    atom("f", &[one.clone(), one.clone()])
                ]
            )
        );
        // The caller's X isn't theirs.
        assert_eq!(
            show(&[v("X"), v("Y")], &fixed),
            want(
                &[v("X"), one.clone()],
                vec![atom("e", &[v("X")]), atom("f", &[v("X"), one])]
            )
        );
    }
}
