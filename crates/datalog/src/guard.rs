// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Constraints, checked only as far as a transaction can have broken them.
//!
//! One that held before is broken by a row that came or a row that went. In
//!
//! ```prolog
//! :- job(I), not done(I).
//! ```
//!
//! that is a new `job`, or a `done` that went. For each such place in the body there is a
//! rule that starts from the changed rows and reads everything else as it is now:
//!
//! ```prolog
//! came#job(I), not done(I).
//! went#done(I), job(I), not done(I).
//! ```
//!
//! What they find is always a real violation, so it does no harm if `came#job` has too
//! many rows. It must never have too few.
//!
//! # Paths
//!
//! A new path uses a new edge. For `:- edge+(X, Y), …` that is one of
//!
//! ```prolog
//! came#edge(X, Y).
//! came#edge(X, B), edge+(B, Y).
//! edge+(X, A), came#edge(A, Y).
//! edge+(X, A), came#edge(A, B), edge+(B, Y).
//! ```
//!
//! and for a cycle, `:- edge+(N, N).`, the first or the second. The same goes for rules of a
//! program that say the same as a path. They all read the facts: a stored result never
//! decides whether we accept a write.
//!
//! # Rows that go under `not`
//!
//! With `lookup(X, A) :- reach(X, A), addr(A).`, what can break
//! `:- listed(X), not lookup(X, _).`? If `X` had a `lookup` before and has none now, take the
//! first condition in its old derivation that is lost. Those before it still hold, and lead
//! from what is lost to `X`. In a path, the first condition lost is an edge, and the way up
//! to that edge is still there:
//!
//! ```prolog
//! went#link(X, _), listed(X), not lookup(X, _).
//! went#link(A, _), reach(X, A), listed(X), not lookup(X, _).
//! went#addr(A), reach(X, A), listed(X), not lookup(X, _).
//! ```
//!
//! The recursion in `lookup` has to start from the few `X` that this finds, so what comes
//! before it goes into a table of its own (`split`).
//!
//! # Not at all
//!
//! ```prolog
//! .rel road(a: town, b: town, km: int)
//! .rel dist(a: town, b: town, km: int) key a, b merge min(km)
//! dist(A, B, K) :- road(A, B, K).
//! dist(A, C, K + L) :- dist(A, B, K), road(B, C, L).
//! ```
//!
//! Each town in `dist` is one in `road`, whose own constraints say that it is there. So those
//! of `dist` can't be broken alone, and nobody has to work out all distances for them.
//!
//! # In full
//!
//! If we don't know the rows, or if the constraint may not have held before, we check
//! everything: after a change to rules or columns, after SQL that isn't ours, and after very
//! many changes. Also if a change reaches the constraint through another recursion, a sum or
//! a `match`, or if a row that goes says nothing about which rows it concerns.
//!
//! The rows we note are never forgotten before the transaction ends, not even if a part of
//! it is undone. `tools/datalog-alloy` has models of the rules above (`constraints.als`) and
//! of the notes (`constraint_record.als`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use sql_traits::conn::{SqlConn, SqlValue};

use crate::ast::{Op, Value};
use crate::check::{subst, subst_body, Col, IrAtom, IrRule, Query, Rel, Schema, Type, L, T};
use crate::compile::{compile, quote, Plan};
use crate::db::{limited, reads, Db};
use crate::demand::safe;
use crate::error::{Error, Result};
use crate::follow::{atom, inline, reads_tables, unfold};
use crate::search::Search;
use crate::types::Form;
use crate::violations::SHOWN;

/// Changed rows of one relation that we note.
pub(crate) const MOST: usize = 10_000;

/// Rules for one constraint that start from changed rows.
const MOST_RULES: usize = 64;

/// How many rowids to look up in one statement.
const LOOK_UP: [usize; 3] = [1, 16, 128];

/// How many violations to look for: one more than an error shows.
const SOME: usize = SHOWN + 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Came,
    Went,
}

impl Kind {
    fn rel(self, of: &str) -> String {
        match self {
            Kind::Came => format!("came#{of}"),
            Kind::Went => format!("went#{of}"),
        }
    }

    fn table(self, of: &str) -> String {
        match self {
            Kind::Came => format!("_dl_came_{of}"),
            Kind::Went => format!("_dl_went_{of}"),
        }
    }
}

/// Whether this relation has the changed rows of another.
pub(crate) fn starts(rel: &str) -> bool {
    rel.starts_with("came#") || rel.starts_with("went#")
}

/// The temporary tables with the changed rows of `rel`.
pub(crate) fn tables(rel: &str) -> [String; 2] {
    [Kind::Came.table(rel), Kind::Went.table(rel)]
}

/// The changed rows of `rel`, as a relation.
fn changed_rel(rel: &Rel, kind: Kind) -> Rel {
    let col = |(i, c): (usize, &Col)| Col {
        name: format!("c{i}"),
        sql: format!("c{i}"),
        loose: false,
        numeric: false,
        form: Form::Own,
        ..c.clone()
    };
    // A row can go twice.
    let unique = rel.unique && kind == Kind::Came;
    let key = match (unique, rel.key.is_empty()) {
        (false, _) => Vec::new(),
        (true, true) => (0..rel.cols.len()).collect(),
        (true, false) => rel.key.clone(),
    };
    Rel {
        name: kind.rel(&rel.name),
        cols: rel.cols.iter().enumerate().map(col).collect(),
        key,
        table: kind.table(&rel.name),
        adopted: false,
        history: false,
        unique,
        search: Vec::new(),
        // None, but there are few rows.
        indexes: (0..rel.cols.len()).map(|i| vec![i]).collect(),
        ..rel.clone()
    }
}

/// What can break a constraint: rows of a relation that came, or that went. With the rules
/// that find a violation from them, if we have some.
type Breaks = BTreeMap<(String, Kind), Option<Vec<IrRule>>>;

struct Guard {
    query: Query,
    breaks: Breaks,
    /// It holds if the others do.
    follows: bool,
}

/// All constraints, in the order in which they were declared.
#[derive(Default)]
pub(crate) struct Guards {
    each: Vec<Guard>,
    /// The relations with facts that they read, and whether new rows matter, and rows that
    /// go.
    reads: BTreeMap<String, (bool, bool)>,
    /// With what the short checks need.
    schema: Arc<Schema>,
}

/// What an open transaction did to a relation that constraints read.
#[derive(Default)]
pub(crate) struct News {
    came: bool,
    went: bool,
    /// We don't have the rows, or not all.
    many: bool,
    /// The rowids of new rows, and of rows with new values. Some may be gone again.
    new: BTreeSet<i64>,
    /// The values of rows that went, or have others now.
    gone: Vec<Vec<SqlValue>>,
}

/// How to check a constraint.
enum Way<'a> {
    Skip,
    /// With these, for each thing that happened.
    Short(Vec<(&'a (String, Kind), &'a Vec<IrRule>)>),
    Full,
}

impl Guards {
    pub fn new(schema: &Arc<Schema>, queries: Vec<Query>) -> Guards {
        if queries.is_empty() {
            return Guards::default();
        }
        let mut more = (**schema).clone();
        let mut out = Guards::default();
        let known: BTreeSet<Reference> =
            queries.iter().filter_map(|q| reference(&q.rule)).collect();
        for query in queries {
            let follows = follows(schema, &known, &query.rule);
            let breaks = match follows {
                true => Breaks::new(),
                false => breaks(schema, &query.rule, &mut more),
            };
            for (rel, kind) in breaks.keys() {
                let r = out.reads.entry(rel.clone()).or_default();
                match kind {
                    Kind::Came => r.0 = true,
                    Kind::Went => r.1 = true,
                }
            }
            out.each.push(Guard {
                query,
                breaks,
                follows,
            });
        }
        for name in out.reads.keys() {
            for kind in [Kind::Came, Kind::Went] {
                let rel = changed_rel(&schema.rels[name], kind);
                more.rels.insert(rel.name.clone(), rel);
            }
        }
        out.schema = Arc::new(more);
        out
    }
}

impl Guards {
    /// The constraints' bodies, in the order in which they were declared.
    pub fn queries(&self) -> impl Iterator<Item = &Query> {
        self.each.iter().map(|g| &g.query)
    }
}

impl Guard {
    fn way(&self, news: &BTreeMap<String, News>, strangers: &BTreeSet<String>) -> Way<'_> {
        let mut short = Vec::new();
        for (what, rules) in &self.breaks {
            let unknown = strangers.contains(&what.0);
            let n = news.get(&what.0);
            let happened = n.is_some_and(|n| match what.1 {
                Kind::Came => n.came,
                Kind::Went => n.went,
            });
            if !unknown && !happened {
                continue;
            }
            match rules {
                Some(rules) if !unknown && !n.is_some_and(|n| n.many) => short.push((what, rules)),
                _ => return Way::Full,
            }
        }
        match short.is_empty() {
            true => Way::Skip,
            false => Way::Short(short),
        }
    }
}

/// The values in this column of a relation are in that column of another one.
type Reference = ((String, usize), (String, usize));

/// If the constraint is `:- a(x: X), not b(y: X).`
fn reference(rule: &IrRule) -> Option<Reference> {
    let [L::Is(a), L::Not(b)] = rule.body.as_slice() else {
        return None;
    };
    let one = |a: &IrAtom| {
        let mut all = (a.args.iter().enumerate()).filter_map(|(i, t)| Some((i, t.as_ref()?)));
        match (all.next(), all.next()) {
            (Some((i, T::Var(v))), None) => Some((i, v.clone())),
            _ => None,
        }
    };
    let ((i, x), (j, y)) = (one(a)?, one(b)?);
    (x == y).then(|| ((a.rel.clone(), i), (b.rel.clone(), j)))
}

/// Whether the constraint is about a relation with a `merge`, and all that its rules can give comes
/// from where it holds: from the other relation itself, or from a column with such a constraint.
fn follows(schema: &Schema, known: &BTreeSet<Reference>, rule: &IrRule) -> bool {
    let Some((from, to)) = reference(rule) else {
        return false;
    };
    let mut all = From {
        schema,
        known,
        to,
        seen: Vec::new(),
        // So that many layers of rules don't take long.
        steps: 1_000,
    };
    schema.merge(&from.0).is_some() && all.rules(&from)
}

struct From<'a> {
    schema: &'a Schema,
    known: &'a BTreeSet<Reference>,
    to: (String, usize),
    /// Each row was made from rows that were there before it. So while we look at how they are
    /// made, those of the same relation may count as fine. That is also why two relations can
    /// rely on each other's constraints.
    seen: Vec<(String, usize)>,
    steps: usize,
}

impl From<'_> {
    fn column(&mut self, at: &(String, usize)) -> bool {
        *at == self.to
            || self.seen.contains(at)
            || self.known.contains(&(at.clone(), self.to.clone()))
            || !self.schema.rels.contains_key(&at.0) && self.rules(at)
    }

    fn rules(&mut self, at: &(String, usize)) -> bool {
        let Some(rules) = self.schema.rules.get(&at.0) else {
            return false;
        };
        self.seen.push(at.clone());
        let fine = rules.iter().all(|r| {
            let Some(T::Var(v)) = r.head.get(at.1) else {
                return false;
            };
            if r.aggs.get(at.1).is_some_and(Option::is_some) || self.steps == 0 {
                return false;
            }
            self.steps -= 1;
            r.body.iter().any(|l| {
                let L::Is(a) = l else { return false };
                let mut places = a.args.iter().enumerate();
                places.any(|(i, t)| {
                    matches!(t, Some(T::Var(x)) if x == v) && self.column(&(a.rel.clone(), i))
                })
            })
        });
        self.seen.pop();
        fine
    }
}

/// Everything that can break `rule`. Adds what the short checks read to `more`.
fn breaks(schema: &Schema, rule: &IrRule, more: &mut Schema) -> Breaks {
    let mut f = Finder {
        schema,
        more,
        names: 1_000_000,
        found: Vec::new(),
    };
    match unfold(schema, "", rule) {
        None => rule.body.iter().for_each(|l| f.unknown(l)),
        Some(rules) => {
            for r in &rules {
                for at in 0..r.body.len() {
                    f.place(r, at);
                }
            }
        }
    }
    let mut out = Breaks::new();
    for (what, rule) in f.found {
        let rules = out.entry(what).or_insert_with(|| Some(Vec::new()));
        match (rules, rule) {
            (Some(rules), Some(rule)) => rules.push(rule),
            // Another place in the body may need a full check.
            (rules, _) => *rules = None,
        }
    }
    if out.values().flatten().map(Vec::len).sum::<usize>() > MOST_RULES {
        out.values_mut().for_each(|rules| *rules = None);
    }
    out
}

type What = (String, Kind);

/// Finds the rules for the short checks of one constraint.
struct Finder<'a> {
    schema: &'a Schema,
    more: &'a mut Schema,
    /// For new names of variables. `unfold` uses smaller numbers.
    names: usize,
    /// Without a rule, the change needs a full check.
    found: Vec<(What, Option<IrRule>)>,
}

impl Finder<'_> {
    /// Whatever can make this literal true needs a full check.
    fn unknown(&mut self, l: &L) {
        let all = sources(self.schema, l).into_iter();
        self.found.extend(all.map(|what| (what, None)));
    }

    fn number(&mut self) -> usize {
        self.names += 1;
        self.names
    }

    /// Everything that can break the constraint at one place of its body.
    fn place(&mut self, rule: &IrRule, at: usize) {
        let before = self.found.len();
        self.now(rule, at);
        let mut new = self.found.split_off(before);
        for (_, r) in &mut new {
            *r = r.take().filter(safe).map(|r| self.split(r));
        }
        // Such as a row that makes a number too large, which takes no match away.
        let known: BTreeSet<What> = new.iter().map(|n| n.0.clone()).collect();
        let rest = sources(self.schema, &rule.body[at]);
        let rest = rest.into_iter().filter(|what| !known.contains(what));
        new.extend(rest.map(|what| (what, None)));
        self.found.extend(new);
    }

    /// Rules for the matches of `rule` for which literal `at` is true now and wasn't before.
    fn now(&mut self, rule: &IrRule, at: usize) {
        let l = &rule.body[at];
        let (L::Is(a) | L::Not(a)) = l else { return };
        if self.found.len() > MOST_RULES {
            return self.unknown(l);
        }
        if self.schema.stored(&a.rel).is_some() {
            let (what, r) = start(self.schema, rule, at).unzip();
            return match what {
                Some(what) => self.found.push((what, r)),
                None => self.unknown(l),
            };
        }
        if let L::Not(a) = l {
            return self.lost(rule, a);
        }
        if let Some(c) = closure(self.schema, &a.rel) {
            let new = c.found(self.more, rule, at, self.names);
            self.names += new.len();
            return self
                .found
                .extend(new.into_iter().map(|(what, r)| (what, Some(r))));
        }
        let mut rest = rule.clone();
        rest.body.remove(at);
        for (rest, ways) in self.derivations(&rest, a) {
            if ways.iter().any(|w| matches!(w, L::Is(b) if b.rel == a.rel)) {
                return self.unknown(l);
            }
            let n = ways.len();
            let mut r = rest;
            r.body.splice(0..0, ways);
            (0..n).for_each(|i| self.now(&r, i));
        }
    }

    /// Rules for the matches of `rule` for which `not a` is true now and wasn't before.
    ///
    /// Then `a` had a derivation, and in that some literal is the first that is lost. Those
    /// before it still hold, which leads from what is lost to the constraint's variables.
    fn lost(&mut self, rule: &IrRule, a: &IrAtom) {
        for (r, ways) in self.derivations(rule, a) {
            let (mut held, mut left) = (Vec::<L>::new(), ways);
            left.retain(|l| !matches!(l, L::Cmp(..)));
            while !left.is_empty() {
                let known = |v: &str| has(&r.body, v) || has(&held, v);
                // One with known values, and `not` when all of its variables have some.
                let score = |l: &L| match l {
                    L::Is(a) if linked(a, &known) => 0,
                    L::Is(_) => 1,
                    _ => 2,
                };
                let next = (0..left.len()).min_by_key(|i| score(&left[*i]));
                let l = left.remove(next.unwrap_or(0));
                let (L::Is(b) | L::Not(b)) = &l else { continue };
                let not = match &l {
                    L::Not(_) => L::Is(plain(b)),
                    _ => L::Not(b.clone()),
                };
                let mut new = r.clone();
                new.body.splice(0..0, held.iter().cloned());
                if !linked(b, &known) {
                    self.unknown(&not);
                } else if matches!(l, L::Not(_)) {
                    new.body.insert(0, not);
                    self.now(&new, 0);
                } else if let Some(s) = self.schema.stored(&b.rel) {
                    let first = atom(Kind::Went.rel(&s.name), plain(b).args);
                    new.body.insert(0, first);
                    self.found.push(((s.name.clone(), Kind::Went), Some(new)));
                } else if let Some(c) = closure(self.schema, &b.rel) {
                    if self.lost_path(&c, b, &new, &known).is_none() {
                        self.unknown(&not);
                    }
                } else {
                    self.unknown(&not);
                }
                held.push(l);
            }
        }
    }

    /// `rule` for each path `a` that may be lost: in the old one, take the first step that
    /// is gone. The way up to it is still there, and leads back to where the path starts.
    /// Or the last one, and the way from there to its end.
    fn lost_path(
        &mut self,
        c: &Closure,
        a: &IrAtom,
        rule: &IrRule,
        known: &dyn Fn(&str) -> bool,
    ) -> Option<()> {
        let [on, back] = c.walks(self.more);
        let a = plain(a);
        let usable = |t: &&T| match t {
            T::Var(v) => known(v),
            t => t.fixed(),
        };
        let mut out = Vec::new();
        for (s, step) in
            (c.steps.iter().map(|s| (s, true))).chain(c.selves.iter().map(|s| (s, false)))
        {
            let mut s = s.clone();
            rename(&mut s, &BTreeSet::new(), self.number());
            for l in &s.body {
                let (b, kind) = match l {
                    L::Is(b) => (b, Kind::Went),
                    L::Not(b) => (b, Kind::Came),
                    L::Cmp(..) => continue,
                };
                let rel = self.schema.stored(&b.rel)?;
                let there = |t: &T| t.fixed() || b.args.iter().flatten().any(|x| x == t);
                let (i, end) = (0..2).find_map(|i| {
                    let end = a.args[i].as_ref().filter(usable)?;
                    there(&s.head[i]).then_some((i, end))
                })?;
                let first = atom(kind.rel(&rel.name), plain(b).args);
                let what = (rel.name.clone(), kind);
                let mut add = |lits: Vec<L>| {
                    let mut new = rule.clone();
                    new.body.splice(0..0, lits);
                    out.push((what.clone(), Some(new)));
                };
                let mut same = vec![first.clone()];
                match &s.head[i] {
                    T::Var(v) => subst_body(&mut same, v, end),
                    t => same.push(L::Cmp(Op::Eq, end.clone(), t.clone())),
                }
                add(same);
                if step {
                    let (from, name) = (s.head[i].clone(), [&back, &on][i]);
                    let mut ends = [end.clone(), from];
                    if i == 1 {
                        ends.reverse();
                    }
                    add(vec![first, atom(name.clone(), ends.map(Some).to_vec())]);
                }
            }
        }
        self.found.extend(out);
        Some(())
    }

    /// The ways to derive `a`, as literals over the variables of `rule` and new ones, each
    /// with `rule`, where a variable may have got a value. Only `a` itself if that isn't
    /// possible.
    fn derivations(&mut self, rule: &IrRule, a: &IrAtom) -> Vec<(IrRule, Vec<L>)> {
        let vars = variables(rule);
        let one = IrRule {
            head: vars.iter().cloned().map(T::Var).collect(),
            body: vec![L::Is(plain(a))],
            aggs: Vec::new(),
        };
        let all = unfold(self.schema, "", &one).unwrap_or_else(|| vec![one]);
        let mut out = Vec::new();
        for mut way in all {
            rename(&mut way, &vars, self.number());
            let mut r = rule.clone();
            for (v, t) in vars.iter().zip(&way.head) {
                if *t != T::Var(v.clone()) {
                    r.head.iter_mut().for_each(|h| subst(h, v, t));
                    subst_body(&mut r.body, v, t);
                }
            }
            out.push((r, way.body));
        }
        out
    }

    /// The same rule, with a table of its own for what leads to a literal that reads rules.
    /// Those can start from the values in a table, but not from what a join gives.
    fn split(&mut self, rule: IrRule) -> IrRule {
        let derived = |l: &L| match l {
            L::Is(a) | L::Not(a) => self.schema.stored(&a.rel).is_none() && !starts(&a.rel),
            L::Cmp(..) => false,
        };
        let search = |l: &L| matches!(l, L::Is(a) | L::Not(a) if Search::of(&a.rel).is_some());
        let starts_well = matches!(rule.body.first(), Some(L::Is(a)) if starts(&a.rel));
        if !starts_well || rule.body.iter().any(search) || !rule.body[1..].iter().any(derived) {
            return rule;
        }
        let mut left = rule.body.clone();
        let mut done = vec![left.remove(0)];
        loop {
            let join = |l: &L| match l {
                L::Is(a) => !derived(l) && linked(a, &|v| has(&done, v)),
                l => !derived(l) && names(l).iter().all(|v| has(&done, v)),
            };
            if let Some(i) = left.iter().position(join) {
                done.push(left.remove(i));
                continue;
            }
            let path = |l: &L| matches!(l, L::Is(a) if derived(l) && linked(a, &|v| has(&done, v)));
            let next = left.iter().position(path);
            let reads: Vec<&L> = match next {
                Some(i) => vec![&left[i]],
                None => left.iter().filter(|l| derived(l)).collect(),
            };
            let far = |v: &String| has(&done, v) && !has(&done[..1], v);
            if reads.into_iter().flat_map(names).any(|v| far(&v)) {
                let mut later: BTreeSet<String> = left.iter().flat_map(names).collect();
                rule.head.iter().for_each(|t| {
                    t.each_var(&mut |v| {
                        later.insert(v.to_string());
                    })
                });
                later.retain(|v| has(&done, v));
                let Some(types) = later.iter().map(|v| self.type_of(&done, v)).collect() else {
                    return rule;
                };
                let head: Vec<T> = later.into_iter().map(T::Var).collect();
                // No program has a name with a space.
                let name = Kind::Came.rel(&format!(" {}", self.more.rules.len()));
                let args = head.iter().cloned().map(Some).collect();
                let body = std::mem::replace(&mut done, vec![atom(name.clone(), args)]);
                let aggs = Vec::new();
                let rules = vec![IrRule { head, body, aggs }];
                self.more.rules.insert(name.clone(), rules);
                self.more.derived.insert(name.clone(), types);
                self.more.groups.insert(name.clone(), vec![name]);
            }
            match next {
                Some(i) => done.push(left.remove(i)),
                None => break,
            }
        }
        done.extend(left);
        IrRule { body: done, ..rule }
    }

    /// Of a variable in one of the atoms.
    fn type_of(&self, body: &[L], var: &str) -> Option<Type> {
        body.iter().find_map(|l| {
            let L::Is(a) = l else { return None };
            let is = |t: &Option<T>| matches!(t, Some(T::Var(v)) if v == var);
            let i = a.args.iter().position(is)?;
            if let Some(types) = self.more.derived.get(&a.rel) {
                return types.get(i).cloned();
            }
            let name = a
                .rel
                .trim_start_matches("came#")
                .trim_start_matches("went#");
            Some(self.schema.rels.get(name)?.cols.get(i)?.ty.clone())
        })
    }
}

/// Without calculations, which a positive atom can't have. That gives more matches.
fn plain(a: &IrAtom) -> IrAtom {
    let simple = |t: &T| matches!(t, T::Var(_)) || t.fixed();
    IrAtom {
        rel: a.rel.clone(),
        args: a.args.iter().map(|t| t.clone().filter(simple)).collect(),
    }
}

/// Whether the atom has a known variable, or only fixed values.
fn linked(a: &IrAtom, known: &dyn Fn(&str) -> bool) -> bool {
    let vars: Vec<&String> = (a.args.iter().flatten())
        .filter_map(|t| match t {
            T::Var(v) => Some(v),
            _ => None,
        })
        .collect();
    match vars.is_empty() {
        true => a.args.iter().flatten().any(T::fixed),
        false => vars.iter().any(|v| known(v)),
    }
}

fn names(l: &L) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut note = |t: &T| {
        t.each_var(&mut |v| {
            out.insert(v.to_string());
        });
    };
    match l {
        L::Is(a) | L::Not(a) => a.args.iter().flatten().for_each(&mut note),
        L::Cmp(_, a, b) => [a, b].into_iter().for_each(&mut note),
    }
    out
}

fn variables(rule: &IrRule) -> BTreeSet<String> {
    let mut out: BTreeSet<String> = rule.body.iter().flat_map(names).collect();
    rule.head.iter().for_each(|t| {
        t.each_var(&mut |v| {
            out.insert(v.to_string());
        });
    });
    out
}

/// Give all variables new names, except these.
fn rename(rule: &mut IrRule, except: &BTreeSet<String>, n: usize) {
    for v in variables(rule).difference(except) {
        let new = T::Var(format!("{n}.{v}"));
        rule.head.iter_mut().for_each(|t| subst(t, v, &new));
        subst_body(&mut rule.body, v, &new);
    }
}

/// What can give the literal a match that it didn't have, as far as the signs tell.
fn sources(schema: &Schema, l: &L) -> BTreeSet<(String, Kind)> {
    let (mut out, mut seen) = (BTreeSet::new(), BTreeSet::new());
    let flip = |(came, went): (bool, bool)| (went, came);
    let mut open: Vec<(&L, (bool, bool))> = vec![(l, (true, false))];
    while let Some((l, sign)) = open.pop() {
        let (a, sign) = match l {
            L::Is(a) => (a, sign),
            L::Not(a) => (a, flip(sign)),
            L::Cmp(..) => continue,
        };
        // A score depends on all texts.
        let search = Search::of(&a.rel);
        let sign = if search.is_some() { (true, true) } else { sign };
        let name = search.as_ref().map_or(&a.rel, |s| &s.rel);
        if schema.stored(name).is_some() {
            if sign.0 {
                out.insert((name.clone(), Kind::Came));
            }
            if sign.1 {
                out.insert((name.clone(), Kind::Went));
            }
            continue;
        }
        if !seen.insert((name.clone(), sign)) {
            continue;
        }
        for r in schema.rules.get(name).into_iter().flatten() {
            let sums = !r.aggs.is_empty() || schema.merge(name).is_some();
            // A number that gets too large is an error, also where it takes a match away.
            let sign = match sums || sign.1 && calculates(r) {
                true => (true, true),
                false => sign,
            };
            open.extend(r.body.iter().map(|l| (l, sign)));
        }
    }
    out
}

/// Whether a rule works out new values, also only to compare them.
pub(crate) fn calculates(r: &IrRule) -> bool {
    let plain = |t: &T| matches!(t, T::Var(_) | T::Const(_) | T::Param(_));
    let calc = |t: &T| match t {
        T::Test(t) => {
            let mut calc = false;
            t.each(&mut |t| calc |= !plain(t));
            calc
        }
        t => !plain(t),
    };
    r.head.iter().any(calc)
        || r.body.iter().any(|l| match l {
            L::Is(a) | L::Not(a) => a.args.iter().flatten().any(calc),
            L::Cmp(_, a, b) => calc(a) || calc(b),
        })
}

/// `rule` for only the changed rows that literal `at` reads: new ones, or under `not` those
/// that went.
fn start(schema: &Schema, rule: &IrRule, at: usize) -> Option<((String, Kind), IrRule)> {
    let mut out = rule.clone();
    let (a, kind) = match &rule.body[at] {
        L::Is(a) => (a, Kind::Came),
        L::Not(a) => (a, Kind::Went),
        L::Cmp(..) => return None,
    };
    let rel = schema.stored(&a.rel)?;
    if kind == Kind::Came {
        out.body.remove(at);
    }
    let first = atom(kind.rel(&rel.name), a.args.clone());
    out.body.insert(0, first);
    Some(((rel.name.clone(), kind), out))
}

/// A recursive relation that has all paths of one or more steps, and perhaps some values
/// with themselves.
struct Closure<'a> {
    name: &'a str,
    /// Each gives the two ends of a step.
    steps: Vec<IrRule>,
    /// Each gives one value twice.
    selves: Vec<IrRule>,
}

/// `None` if `name` is anything else.
fn closure<'a>(schema: &Schema, name: &'a str) -> Option<Closure<'a>> {
    let two = schema.derived.get(name)?.len() == 2;
    if !two || schema.groups.get(name)?.len() != 1 || schema.merge(name).is_some() {
        return None;
    }
    let (mut steps, mut selves) = (Vec::new(), Vec::new());
    // Steps after a path, and before one. And whether a rule joins two paths.
    let (mut after, mut ahead, mut twice) = (Vec::new(), Vec::new(), false);
    for rule in &schema.rules[name] {
        for r in unfold(schema, name, rule)? {
            if !r.aggs.is_empty() || !reads_tables(schema, name, &r) {
                return None;
            }
            let [T::Var(x), T::Var(y)] = r.head.as_slice() else {
                return None;
            };
            let own: Vec<(usize, &IrAtom)> = (r.body.iter().enumerate())
                .filter_map(|(i, l)| match l {
                    L::Is(a) if a.rel == name => Some((i, a)),
                    _ => None,
                })
                .collect();
            let ends = |a: &IrAtom| match a.args.as_slice() {
                [Some(T::Var(u)), Some(T::Var(v))] if u != v => Some((u.clone(), v.clone())),
                _ => None,
            };
            match own.as_slice() {
                [] if x == y => selves.push(r),
                [] => steps.push(r),
                [(at, a)] if x != y => {
                    let (u, v) = ends(a)?;
                    let mut body = r.body.clone();
                    body.remove(*at);
                    let step = |from: &str, to: &str| {
                        let known = has(&body, from) && has(&body, to);
                        let head = vec![T::Var(from.into()), T::Var(to.into())];
                        known.then(|| IrRule {
                            head,
                            body: body.clone(),
                            aggs: Vec::new(),
                        })
                    };
                    if u == *x && v != *y && !has(&body, x) {
                        after.push(step(&v, y)?);
                    } else if v == *y && u != *x && !has(&body, y) {
                        ahead.push(step(x, &u)?);
                    } else {
                        return None;
                    }
                }
                [(_, a), (_, b)] if r.body.len() == 2 && x != y => {
                    let (a, b) = (ends(a)?, ends(b)?);
                    let joined = |a: &(String, String), b: &(String, String)| {
                        a.0 == *x && a.1 == b.0 && b.1 == *y
                    };
                    if !joined(&a, &b) && !joined(&b, &a) {
                        return None;
                    }
                    twice = true;
                }
                _ => return None,
            }
        }
    }
    let all = |rules: &[IrRule]| -> BTreeSet<String> { rules.iter().map(shape).collect() };
    if steps.is_empty() {
        // Then every first value of a step has to be there with itself. A step may ask that the
        // other value isn't null, or not.
        let selves = all(&selves);
        let from_self = |s: &IrRule| {
            let ([L::Is(a)], T::Var(to)) = (s.body.as_slice(), &s.head[1]) else {
                return false;
            };
            let mut any = a.clone();
            for t in &mut any.args {
                if t.as_ref() == Some(&T::Var(to.clone())) {
                    *t = None;
                }
            }
            [a.clone(), any].into_iter().any(|a| {
                let alone = IrRule {
                    head: vec![s.head[0].clone(), s.head[0].clone()],
                    body: vec![L::Is(a)],
                    aggs: Vec::new(),
                };
                selves.contains(&shape(&alone))
            })
        };
        if !ahead.is_empty() || twice || !after.iter().all(from_self) {
            return None;
        }
        steps = after;
    } else {
        let first = all(&steps);
        let same = |rules: &[IrRule]| rules.is_empty() || all(rules) == first;
        if !same(&after) || !same(&ahead) {
            return None;
        }
    }
    Some(Closure {
        name,
        steps,
        selves,
    })
}

fn has(body: &[L], var: &str) -> bool {
    body.iter().any(|l| match l {
        L::Is(a) | L::Not(a) => a.args.iter().flatten().any(|t| t.has(var)),
        L::Cmp(_, a, b) => a.has(var) || b.has(var),
    })
}

/// The same for rules that differ only in the names of variables.
fn shape(r: &IrRule) -> String {
    let mut names: Vec<String> = Vec::new();
    let mut note = |t: &T| {
        t.each_var(&mut |v| {
            if !names.iter().any(|n| n == v) {
                names.push(v.to_string());
            }
        });
    };
    r.head.iter().for_each(&mut note);
    for l in &r.body {
        match l {
            L::Is(a) | L::Not(a) => a.args.iter().flatten().for_each(&mut note),
            L::Cmp(_, a, b) => [a, b].into_iter().for_each(&mut note),
        }
    }
    let mut r = r.clone();
    for (i, n) in names.iter().enumerate() {
        // No program has a name with a dot, and `unfold` starts its own with a number.
        let new = T::Var(format!("v.{i}"));
        r.head.iter_mut().for_each(|t| subst(t, n, &new));
        subst_body(&mut r.body, n, &new);
    }
    format!("{:?} {:?}", r.head, r.body)
}

impl Closure<'_> {
    /// `rule` for only the new matches of its atom `at`, which reads this.
    fn found(
        &self,
        more: &mut Schema,
        rule: &IrRule,
        at: usize,
        names: usize,
    ) -> Vec<((String, Kind), IrRule)> {
        let L::Is(a) = &rule.body[at] else {
            return Vec::new();
        };
        let [walk, back] = self.walks(more);
        let var = |name: &str| T::Var(name.into());
        let path = |rel: &str, from: &T, to: &T| {
            atom(rel.to_string(), vec![Some(from.clone()), Some(to.clone())])
        };
        // Whether only the cycle counts, and not where on it we are.
        let cycle = match a.args.as_slice() {
            [Some(T::Var(x)), Some(T::Var(y))] if x == y => {
                let mut rest = rule.body.clone();
                rest.remove(at);
                !has(&rest, x)
            }
            _ => false,
        };
        let mut news: Vec<((String, Kind), IrRule)> = Vec::new();
        for s in &self.steps {
            for (what, s) in (0..s.body.len()).filter_map(|i| start(more, s, i)) {
                let (from, to) = (&s.head[0], &s.head[1]);
                let mut add = |head: [T; 2], more: Vec<L>| {
                    let mut new = s.clone();
                    new.head = head.to_vec();
                    new.body.extend(more);
                    news.push((what.clone(), new));
                };
                if cycle {
                    let same = L::Cmp(Op::Eq, from.clone(), to.clone());
                    add([from.clone(), from.clone()], vec![same]);
                    let back = path(&walk, to, from);
                    add([from.clone(), from.clone()], vec![back]);
                    continue;
                }
                // Where it leads doesn't matter if nobody asks.
                let before = [None, a.args[0].as_ref().map(|_| var("b.x"))];
                let after = [None, a.args[1].as_ref().map(|_| var("b.y"))];
                for (i, x) in before.iter().enumerate() {
                    for (j, y) in after.iter().enumerate() {
                        if i == 1 && x.is_none() || j == 1 && y.is_none() {
                            continue;
                        }
                        let first = x.as_ref().map(|x| path(&back, x, from));
                        let last = y.as_ref().map(|y| path(&walk, to, y));
                        add(
                            [
                                x.as_ref().unwrap_or(from).clone(),
                                y.as_ref().unwrap_or(to).clone(),
                            ],
                            first.into_iter().chain(last).collect(),
                        );
                    }
                }
            }
        }
        for s in &self.selves {
            news.extend((0..s.body.len()).filter_map(|i| start(more, s, i)));
        }
        let one = |(n, (what, new)): (usize, ((String, Kind), IrRule))| {
            let mut r = inline(rule, at, &new, names + 1 + n);
            let first = r
                .body
                .iter()
                .position(|l| matches!(l, L::Is(a) if starts(&a.rel)));
            if let Some(i) = first {
                let l = r.body.remove(i);
                r.body.insert(0, l);
            }
            (what, r)
        };
        news.into_iter().enumerate().map(one).collect()
    }

    /// All paths of one or more steps, twice: with rules that go on from a known start, and
    /// with rules that go back from a known end.
    fn walks(&self, more: &mut Schema) -> [String; 2] {
        // No program has a name with a space. A `#` would stand for something stored.
        let names = [format!("{} on", self.name), format!("{} back", self.name)];
        if more.rules.contains_key(&names[0]) {
            return names;
        }
        for (back, name) in names.iter().enumerate() {
            let mut rules = self.steps.clone();
            for s in &self.steps {
                let far = T::Var("w.far".into());
                let (from, to) = (s.head[0].clone(), s.head[1].clone());
                let mut body = s.body.clone();
                let (head, ends) = match back {
                    0 => (vec![far.clone(), to], [far, from]),
                    _ => (vec![from, far.clone()], [to, far]),
                };
                body.insert(0, atom(name.clone(), ends.map(Some).to_vec()));
                rules.push(IrRule {
                    head,
                    body,
                    aggs: Vec::new(),
                });
            }
            let types = more.derived.get(self.name).cloned().unwrap_or_default();
            more.rules.insert(name.clone(), rules);
            more.derived.insert(name.clone(), types);
            more.groups.insert(name.clone(), vec![name.clone()]);
        }
        names
    }
}

impl<C: SqlConn> Db<C> {
    /// Whether to note which rows of `rel` come or go.
    pub(crate) fn wants_rows(&self, rel: &Rel, came: bool, went: bool) -> bool {
        let Some(reads) = self.state.guards.reads.get(&rel.name) else {
            return false;
        };
        let news = self.news.borrow();
        let known = !news.get(&rel.name).is_some_and(|n| n.many)
            && !self.tx.strangers.borrow().contains(&rel.name);
        known && (came && reads.0 || went && reads.1)
    }

    /// Rows of `rel` came or went. If it `wants_rows`, pass them on with `note_rows`.
    pub(crate) fn note_kinds(&self, rel: &Rel, came: bool, went: bool) {
        if self.state.guards.reads.contains_key(&rel.name) {
            let mut news = self.news.borrow_mut();
            let n = news.entry(rel.name.clone()).or_default();
            n.came |= came;
            n.went |= went;
        }
    }

    /// The rowids of rows that came, and the values of rows that went.
    pub(crate) fn note_rows(&self, rel: &Rel, new: &[i64], gone: Vec<Vec<SqlValue>>) {
        let mut news = self.news.borrow_mut();
        let n = news.entry(rel.name.clone()).or_default();
        n.new.extend(new);
        n.gone.extend(gone);
        if n.new.len() + n.gone.len() > self.most_news.get() {
            n.many = true;
            n.new.clear();
            n.gone = Vec::new();
        }
    }

    /// Something happened to `rel`, and we don't know the rows.
    pub(crate) fn note_unknown(&self, rel: &Rel) {
        self.note_kinds(rel, true, true);
        if let Some(n) = self.news.borrow_mut().get_mut(&rel.name) {
            n.many = true;
        }
    }

    /// Nobody noted what we did to `rel`.
    pub(crate) fn check_noted(&self, rel: &Rel) {
        if !self.news.borrow().contains_key(&rel.name) {
            self.note_unknown(rel);
        }
    }

    /// Whether the facts, as they are now, break no constraint. A stored result must
    /// never decide whether we accept a write.
    ///
    /// Errors have no position: the constraint may be from another program.
    pub(crate) fn check_denials(&self) -> Result<()> {
        self.check_those(|_| true)
    }

    /// The constraints with these names.
    pub(crate) fn check_those(&self, which: impl Fn(&str) -> bool) -> Result<()> {
        let guards = Arc::clone(&self.state.guards);
        let all = self.tx.raw.get() || self.tx.anew.get() || self.unsure.get();
        let mut filled = BTreeSet::new();
        let mut follow = Vec::new();
        let all_of_them = self.state.constraints().zip(&guards.each);
        for ((body, src), g) in all_of_them.filter(|((_, name), _)| which(name)) {
            let failed = |e: Error| Error {
                message: match e.stopped {
                    true => format!("{}, for the constraint {src}", e.message),
                    false => format!("can't check the constraint {src} {}", e.message),
                },
                ..e
            };
            let news = self.news.borrow();
            let mut way = match all {
                true => Way::Full,
                false => g.way(&news, &self.tx.strangers.borrow()),
            };
            let mut found = Vec::new();
            if let Way::Short(rules) = &way {
                for (what, _) in rules {
                    if filled.insert((*what).clone()) {
                        self.put_changed(what, &news[&what.0])?;
                    }
                }
                let rules = rules.iter().flat_map(|r| r.1);
                match self.short_check(&guards.schema, &g.query, rules) {
                    Ok(f) => found = f,
                    Err(e) if e.stopped => return Err(failed(e)),
                    // Such as a number that gets too large. The full one says what it is, if
                    // it's true.
                    Err(e) => {
                        debug_assert!(
                            !e.message.starts_with("database error")
                                // From our tests.
                                || e.message.ends_with("injected failure"),
                            "the short check of {src}: {e}"
                        );
                        way = Way::Full;
                    }
                }
            }
            if matches!(way, Way::Full) {
                found = self.violation(&g.query, SOME).map_err(failed)?;
            }
            let mut n = self.checks.get();
            n[match way {
                Way::Skip => 0,
                Way::Short(_) => 1,
                Way::Full => 2,
            }] += 1;
            self.checks.set(n);
            if g.follows && !matches!(way, Way::Full) {
                // Of no use before we know about the others.
                follow.push((src, g));
                continue;
            }
            if self.twice.get() && !matches!(way, Way::Full) {
                // Where one of them can't tell, they need not agree.
                if let Ok(full) = self.violation(&g.query, 1) {
                    if full.is_empty() != found.is_empty() {
                        return Err(Error::new(format!(
                            "the short check of {src} gives {found:?}, and the full one {full:?}"
                        )));
                    }
                }
            }
            if !found.is_empty() {
                return Err(self.violated(body, src, &g.query, found));
            }
        }
        for (src, g) in follow.into_iter().filter(|_| self.twice.get()) {
            if let Ok(full) = self.violation(&g.query, 1) {
                if !full.is_empty() {
                    let m = format!("{src} should follow from the others, but {full:?}");
                    return Err(Error::new(m));
                }
            }
        }
        Ok(())
    }

    fn short_check<'a>(
        &self,
        schema: &Arc<Schema>,
        query: &Query,
        rules: impl Iterator<Item = &'a IrRule>,
    ) -> Result<Vec<Vec<Value>>> {
        let mut out = Vec::new();
        for rule in rules {
            let plan = limited(
                compile(schema, rule, &self.ways(self.push), false),
                query,
                SOME,
            );
            for found in self.try_match(query, &plan)? {
                // Two changed rows can lead to the same.
                if !out.contains(&found) {
                    out.push(found);
                }
            }
            if out.len() >= SOME {
                break;
            }
        }
        Ok(out)
    }

    /// If it fails, undo what it did, but not what the transaction did.
    pub(crate) fn try_match(&self, query: &Query, plan: &Plan) -> Result<Vec<Vec<Value>>> {
        if plan.steps.is_empty() {
            return self.first_matches(query, plan);
        }
        let saved = self.enter("BEGIN")?;
        let found = self.first_matches(query, plan);
        match &found {
            Ok(_) => {
                self.leave()?;
            }
            Err(_) => self.back(&saved),
        }
        found
    }

    /// Fill the temporary table with the rows that came or went.
    fn put_changed(&self, (name, kind): &(String, Kind), news: &News) -> Result<()> {
        let rel = &self.state.schema.rels[name];
        let changed = changed_rel(rel, *kind);
        self.empty_gone(&changed)?;
        let table = format!("temp.{}", quote(&changed.table));
        if *kind == Kind::Went {
            let values: Vec<SqlValue> = news.gone.iter().flatten().cloned().collect();
            return self.insert_rows(&table, changed.cols.len(), &values);
        }
        let ids: Vec<i64> = news.new.iter().copied().collect();
        let mut rest = ids.as_slice();
        while let Some(last) = rest.last() {
            // Few different statements, each filled up with a rowid that is there anyway.
            let size = LOOK_UP.iter().find(|n| **n >= rest.len());
            let size = *size.unwrap_or(&LOOK_UP[2]);
            let (part, more) = rest.split_at(size.min(rest.len()));
            let mut args: Vec<SqlValue> = part.iter().map(|i| SqlValue::Integer(*i)).collect();
            args.resize(size, SqlValue::Integer(*last));
            let marks = vec!["?"; size].join(", ");
            let sql = format!(
                "INSERT INTO {table} SELECT {} FROM {} WHERE _rowid_ IN ({marks})",
                reads(rel, ""),
                quote(&rel.table)
            );
            self.conn.execute_cached(&sql, &args)?;
            rest = more;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mentat_turso_conn::TursoConn;

    type Pairs = BTreeSet<(usize, usize)>;

    /// Facts about 0 to 3: `e` and `f` have pairs, `on` some of the values.
    struct Facts {
        e: Pairs,
        f: Pairs,
        on: BTreeSet<usize>,
    }

    /// What the rules in `rules` give for `p`, tried with every value of X, Y and Z. A rule
    /// is its head and its body, each atom a relation and two variables.
    type Atoms<'a> = &'a [(&'a str, usize, usize)];

    fn all(rules: &[((usize, usize), Atoms)], facts: &Facts) -> Pairs {
        let mut p = Pairs::new();
        loop {
            let before = p.len();
            for ((a, b), body) in rules {
                for n in 0..64 {
                    let v = [n % 4, n / 4 % 4, n / 16];
                    let holds = |(rel, a, b): &(&str, usize, usize)| match *rel {
                        "p" => p.contains(&(v[*a], v[*b])),
                        "e" => facts.e.contains(&(v[*a], v[*b])),
                        "f" => facts.f.contains(&(v[*a], v[*b])),
                        "<" => v[*a] < v[*b],
                        _ => facts.on.contains(&v[*a]),
                    };
                    if body.iter().all(holds) {
                        p.insert((v[*a], v[*b]));
                    }
                }
            }
            if p.len() == before {
                return p;
            }
        }
    }

    /// Every rule with `p` and one more atom, and perhaps a condition: what we take for
    /// paths has to be the same as paths.
    #[test]
    fn only_paths_are_taken_for_paths() {
        const X: usize = 0;
        const Y: usize = 1;
        const Z: usize = 2;
        let names = ["X", "Y", "Z"];
        // How it starts, and what is a step and a path of no steps in that case.
        type Start<'a> = &'a [((usize, usize), Atoms<'a>)];
        let starts: [Start; 6] = [
            &[((X, Y), &[("e", X, Y)])],
            &[((X, Y), &[("e", X, Y)]), ((X, X), &[("on", X, X)])],
            &[((X, X), &[("e", X, Y)])],
            &[((X, X), &[("e", Y, X)])],
            &[((X, X), &[("on", X, X)])],
            &[((X, Y), &[("e", X, Y), ("<", X, Y)])],
        ];
        let conditions: [&[(&str, usize, usize)]; 6] = [
            &[],
            &[("on", X, X)],
            &[("on", Y, Y)],
            &[("on", Z, Z)],
            &[("<", Y, Z)],
            &[("<", X, Y)],
        ];
        let mut seed = 5u64;
        let mut next = |n: usize| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        let facts: Vec<Facts> = (0..12)
            .map(|_| Facts {
                e: (0..5).map(|_| (next(4), next(4))).collect(),
                f: (0..3).map(|_| (next(4), next(4))).collect(),
                on: (0..2).map(|_| next(4)).collect(),
            })
            .collect();
        let atom = |(rel, a, b): &(&str, usize, usize)| match *rel {
            "<" => format!("{} < {}", names[*a], names[*b]),
            "on" => format!("on({})", names[*a]),
            _ => format!("{rel}({}, {})", names[*a], names[*b]),
        };
        let text = |name: &str, ((a, b), body): &((usize, usize), Atoms)| {
            let body: Vec<String> = body.iter().map(atom).collect();
            let rule = format!("p({}, {}) :- {}.", names[*a], names[*b], body.join(", "));
            rule.replace("p(", &format!("{name}("))
        };
        let (mut paths, mut others) = (0, 0);
        for start in starts {
            let mut tried = Vec::new();
            for n in 0..2 * 3 * 81 {
                let v = [n / 6 % 3, n / 18 % 3, n / 54 % 3, n / 162];
                let head = [(X, Z), (X, X)][n % 2];
                let own = [("p", v[0], v[1]), (["p", "e", "f"][n / 2 % 3], v[2], v[3])];
                for more in conditions {
                    let body: Vec<_> = own.iter().chain(more).copied().collect();
                    // Everything has to be in one of the first two.
                    if [head.0, head.1]
                        .iter()
                        .chain(more.iter().flat_map(|(_, a, b)| [a, b]))
                        .all(|x| v.contains(x))
                    {
                        tried.push((head, body));
                    }
                }
            }
            let mut db = Db::open(TursoConn::open(":memory:").unwrap()).unwrap();
            let mut program =
                String::from(".rel e(a: int, b: int) .rel f(a: int, b: int) .rel on(x: int) ");
            for (i, (head, body)) in tried.iter().enumerate() {
                for r in start.iter().chain([&(*head, body.as_slice())]) {
                    program += &(text(&format!("p{i}"), r) + " ");
                }
            }
            db.run(&program).unwrap();
            for (i, (head, body)) in tried.iter().enumerate() {
                let last = (*head, body.as_slice());
                if closure(&db.state.schema, &format!("p{i}")).is_none() {
                    others += 1;
                    continue;
                }
                paths += 1;
                for f in &facts {
                    let rules: Vec<_> = start.iter().copied().chain([last]).collect();
                    // The edges, their paths, and those of no steps.
                    let small = start.last().is_some_and(|r| r.1.len() > 1);
                    let edge = |x: &&(usize, usize)| !small || x.0 < x.1;
                    let mut want: Pairs = f.e.iter().filter(edge).copied().collect();
                    // Steps against the edges, such as `p(X, Z) :- p(X, Y), e(Z, Y).`, if
                    // nothing else says where they lead.
                    if start.iter().all(|r| r.0 .0 == r.0 .1) && body[1].1 == Z {
                        want = want.into_iter().map(|(a, b)| (b, a)).collect();
                    }
                    loop {
                        let longer: Vec<_> = want
                            .iter()
                            .flat_map(|a| want.iter().map(move |b| (a, b)))
                            .filter(|(a, b)| a.1 == b.0)
                            .map(|(a, b)| (a.0, b.1))
                            .collect();
                        let before = want.len();
                        want.extend(longer);
                        if want.len() == before {
                            break;
                        }
                    }
                    let selves: Vec<_> = start.iter().filter(|r| r.0 == (X, X)).copied().collect();
                    want.extend(all(&selves, f));
                    assert_eq!(all(&rules, f), want, "{}", text("p", &last));
                }
            }
        }
        // Not all of those that are the same as paths, but these.
        assert_eq!((paths, others), (14, 10_318));
    }
}
