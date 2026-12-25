// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! `not` over rules, looked up for one row at a time.
//!
//! The plain way finds all rows of a rule's relation first, and then those that aren't among
//! them. In
//!
//! ```prolog
//! best(P, Q) :- pair(P, Q), not (stat(S), not (base(P, S, V), base(Q, S, W), V > W)).
//! ```
//!
//! that is a row for every two that lose somewhere, and before that one for every two and each
//! stat. Instead, the body can stand in the `NOT EXISTS`. Then the search ends at the first
//! stat that is lost, and looks at nothing but the pairs asked for.
//!
//! All conditions of the rule stay, also those that only say which values it is about.
//!
//! This is only for speed, so if in doubt, we take the plain way. It is much slower if the same
//! values come again and again, or if a search has to read many rows. So the work must have a
//! bound: each atom finds at most one row by its key, except for one. That one may find several
//! if each of its rows is found only once in all, or reads all rows of a small table.
//!
//! The checks for recursion, constraints and stored results never see any of this.

use std::collections::{BTreeMap, BTreeSet};

use crate::check::{IrAtom, IrRule, Schema, Test, L, T};
use crate::compile::{join_order, once};
use crate::follow::inline;
use crate::guard;
use crate::search::Search;

/// What the last count of the stored tables found.
#[derive(Clone, Debug, Default)]
pub(crate) struct Rows {
    /// The rows of each.
    pub of: BTreeMap<String, i64>,
    /// Columns of an index that no two rows had the same values in. In lower case, as is the
    /// table.
    pub single: BTreeSet<(String, BTreeSet<String>)>,
}

/// A search may read all rows of a table for each row outside, if that makes fewer than this.
const MOST_READ: f64 = (1u64 << 25) as f64;

/// Bodies for one `not`, and conditions in each.
const MOST_BODIES: usize = 8;
const MOST_LITERALS: usize = 16;

/// `not`s inside of each other.
const MOST_DEEP: usize = 4;

/// Changed rows that a constraint starts from.
const CHANGED: f64 = 10.0;

/// One body to look into.
#[derive(Clone, Debug)]
pub(crate) struct Goal {
    /// How deep the rule around it is.
    pub depth: usize,
    /// Without a head. The values from outside are parameters, see `outer`.
    pub rule: IrRule,
    /// How to look into its own `not`s over rules, by their place.
    pub nots: BTreeMap<usize, Vec<Goal>>,
    /// It reads all rows of a table.
    scans: bool,
}

/// The parameter for a variable of the rule around a goal. No program has a `#` in a name.
pub(crate) fn outer(depth: usize, var: &str) -> String {
    format!("#{depth}.{var}")
}

type Why = &'static str;

pub(crate) struct Probe<'a> {
    pub schema: &'a Schema,
    pub rows: &'a Rows,
    /// Also if it could be slow. For tests.
    pub always: bool,
}

/// The rules around a goal, as one.
struct Around {
    /// With the variables called like their parameters.
    all: IrRule,
    depth: usize,
}

impl Around {
    fn add(&self, rule: &IrRule) -> Around {
        let depth = self.depth + 1;
        let mut body = rule.body.clone();
        for t in body.iter_mut().flat_map(terms_mut) {
            rename(t, depth);
        }
        let mut all = self.all.clone();
        all.body.extend(body);
        Around { all, depth }
    }
}

fn terms_mut(l: &mut L) -> Vec<&mut T> {
    match l {
        L::Is(a) | L::Not(a) => a.args.iter_mut().flatten().collect(),
        L::Cmp(_, a, b) => vec![a, b],
    }
}

fn terms(l: &L) -> Vec<&T> {
    match l {
        L::Is(a) | L::Not(a) => a.args.iter().flatten().collect(),
        L::Cmp(_, a, b) => vec![a, b],
    }
}

fn rename(t: &mut T, depth: usize) {
    match t {
        T::Var(v) => *v = outer(depth, v),
        T::Param(p) if p.starts_with('#') => *t = T::Var(std::mem::take(p)),
        _ => {}
    }
}

/// Nothing to calculate. Whether a calculation goes too far must not depend on where a search
/// ends.
fn plain(t: &T) -> bool {
    match t {
        T::Var(_) | T::Const(_) | T::Param(_) => true,
        T::Test(t) => simple(t),
        T::Calc(..) | T::Call(..) | T::As(..) | T::Fits(..) => false,
    }
}

fn simple(t: &Test) -> bool {
    match t {
        Test::All(of) | Test::Any(of) => of.iter().all(simple),
        Test::Not(t) => simple(t),
        Test::Cmp(_, a, b, _) => [a, b]
            .iter()
            .all(|t| matches!(t, T::Var(_) | T::Const(_) | T::Param(_))),
    }
}

impl Probe<'_> {
    /// What to look into for `call`, a `not` in `rule`. Or why to take the plain way.
    pub fn goals(&self, rule: &IrRule, call: &IrAtom) -> Result<Vec<Goal>, Why> {
        let none = IrRule {
            head: Vec::new(),
            body: Vec::new(),
            aggs: Vec::new(),
        };
        // Like the others, so that the names are those of the parameters.
        let start = Around {
            all: none,
            depth: 0,
        };
        let goals = self.into(&start.add(rule), call)?;
        // Joins of whole tables are quick, so the plain way is as good if there is nothing to
        // stop early and all is asked for.
        let deep = |g: &Goal| !g.nots.is_empty() || g.scans;
        if !self.always && !goals.iter().any(deep) {
            let outside = self.size(&start.add(rule).all);
            let inside = goals.iter().flat_map(|g| &g.rule.body);
            let inside = inside.filter_map(|l| match l {
                L::Is(a) => self.rows(&a.rel),
                _ => None,
            });
            let most = inside.fold(0.0, f64::max);
            if outside.is_none_or(|n| n * 4.0 > most) {
                return Err("all its rows together are as quick");
            }
        }
        Ok(goals)
    }

    fn into(&self, around: &Around, call: &IrAtom) -> Result<Vec<Goal>, Why> {
        if around.depth > MOST_DEEP {
            return Err("it is too deep");
        }
        self.single(&call.rel)?;
        let mut call = call.clone();
        for t in call.args.iter_mut().flatten() {
            match t {
                T::Const(crate::ast::Value::Null) => return Err("it asks for null"),
                T::Var(v) => *t = T::Param(outer(around.depth, v)),
                T::Const(_) | T::Param(_) => {}
                _ => return Err("it calculates"),
            }
        }
        let mut goals = Vec::new();
        for rule in self.bodies(call)? {
            goals.push(self.goal(around, rule)?);
        }
        Ok(goals)
    }

    /// Whether its rules can be written out.
    fn single(&self, rel: &str) -> Result<(), Why> {
        if self.schema.groups.contains_key(rel) {
            return Err("it is recursive");
        }
        let merge = self.schema.merge(rel).is_some();
        match self.schema.rules.get(rel) {
            _ if merge => Err("it keeps the best value"),
            None => Err("it has no rules"),
            Some(rules) if rules.iter().any(|r| !r.aggs.is_empty()) => Err("it counts or sums"),
            Some(_) => Ok(()),
        }
    }

    /// With the rules of other relations written out, until there are only tables.
    fn bodies(&self, call: IrAtom) -> Result<Vec<IrRule>, Why> {
        let mut open = vec![IrRule {
            head: Vec::new(),
            body: vec![L::Is(call)],
            aggs: Vec::new(),
        }];
        let (mut done, mut n) = (Vec::new(), 0);
        while let Some(rule) = open.pop() {
            let derived = |l: &L| {
                matches!(l, L::Is(a)
                    if self.schema.stored(&a.rel).is_none() && Search::of(&a.rel).is_none())
            };
            let Some(at) = rule.body.iter().position(derived) else {
                done.push(rule);
                continue;
            };
            let L::Is(a) = &rule.body[at] else { continue };
            self.single(&a.rel)?;
            for r in &self.schema.rules[&a.rel] {
                n += 1;
                open.push(inline(&rule, at, r, n));
            }
            if open.len() + done.len() > MOST_BODIES
                || open.iter().any(|r| r.body.len() > MOST_LITERALS)
            {
                return Err("it is too long");
            }
        }
        Ok(done)
    }

    fn goal(&self, around: &Around, rule: IrRule) -> Result<Goal, Why> {
        if !rule.body.iter().flat_map(terms).all(plain) {
            return Err("it calculates");
        }
        let (order, missing) = join_order(self.schema, &rule, None);
        if !self.always && !missing.is_empty() {
            return Err("it has no index for that");
        }
        let mut known: BTreeSet<&str> = BTreeSet::new();
        let (mut several, mut scans) = (false, false);
        for i in order {
            let L::Is(a) = &rule.body[i] else { continue };
            let Some(r) = self.schema.stored(&a.rel) else {
                return Err("it searches texts");
            };
            if r.then.is_some() {
                return Err("it is about the past");
            }
            let has: Vec<usize> = (0..a.args.len())
                .filter(|i| match &a.args[*i] {
                    Some(T::Var(v)) => known.contains(v.as_str()),
                    Some(T::Const(crate::ast::Value::Null)) | None => false,
                    Some(_) => true,
                })
                .collect();
            if !self.always && !self.one(a, &has) {
                if std::mem::replace(&mut several, true) {
                    return Err("it would read too much");
                }
                let from = |t: &&T| matches!(t, T::Param(p) if p.starts_with('#'));
                let head: Vec<T> = a.args.iter().flatten().filter(from).cloned().collect();
                if head.is_empty() {
                    scans = true;
                    let all = self.size(&around.all).zip(self.rows(&a.rel));
                    if all.is_none_or(|(n, m)| n * m > MOST_READ) {
                        return Err("it would read too much");
                    }
                } else {
                    let whole = |ix: &Vec<usize>| {
                        has.iter().all(|c| ix.contains(c))
                            && ix.iter().take(has.len()).all(|c| has.contains(c))
                    };
                    if !r.indexes.iter().any(whole) {
                        return Err("it has no index for that");
                    }
                    let mut all = around.all.clone();
                    all.head = head;
                    all.head.iter_mut().for_each(|t| rename(t, 0));
                    if !once(self.schema, &all, false) {
                        return Err("the same values may come many times");
                    }
                }
            }
            for t in a.args.iter().flatten() {
                if let T::Var(v) = t {
                    known.insert(v);
                }
            }
        }
        let mut nots = BTreeMap::new();
        let inner = around.add(&rule);
        for (i, l) in rule.body.iter().enumerate() {
            let L::Not(a) = l else { continue };
            match self.schema.stored(&a.rel) {
                None if Search::of(&a.rel).is_some() => return Err("it searches texts"),
                None => {
                    nots.insert(i, self.into(&inner, a)?);
                }
                Some(r) => {
                    let has: Vec<usize> =
                        (0..a.args.len()).filter(|i| a.args[*i].is_some()).collect();
                    let whole = |ix: &Vec<usize>| {
                        has.iter().all(|c| ix.contains(c))
                            && ix.iter().take(has.len()).all(|c| has.contains(c))
                    };
                    if r.then.is_some() {
                        return Err("it is about the past");
                    }
                    if !self.always && !self.one(a, &has) && !r.indexes.iter().any(whole) {
                        return Err("it has no index for that");
                    }
                }
            }
        }
        Ok(Goal {
            depth: around.depth,
            rule,
            nots,
            scans,
        })
    }

    /// Whether these columns lead to at most one row, or did when we counted.
    fn one(&self, a: &IrAtom, has: &[usize]) -> bool {
        self.schema.stored(&a.rel).is_some_and(|r| {
            let by_row = has.contains(&r.cols.len());
            by_row
                || match r.key.is_empty() {
                    false => r.key.iter().all(|c| has.contains(c)),
                    true => r.unique && (0..r.cols.len()).all(|c| has.contains(&c)),
                }
                || r.key.is_empty() && {
                    let names = has.iter().filter_map(|c| r.cols.get(*c));
                    let names: BTreeSet<String> = names.map(|c| c.sql.to_lowercase()).collect();
                    let single = self.rows.single.iter();
                    let table = r.table.to_lowercase();
                    single
                        .filter(|s| s.0 == table)
                        .any(|s| s.1.is_subset(&names))
                }
        })
    }

    fn rows(&self, rel: &str) -> Option<f64> {
        if guard::starts(rel) {
            return Some(CHANGED);
        }
        let r = self.schema.stored(rel)?;
        self.rows.of.get(&r.table).map(|n| *n as f64)
    }

    /// No fewer rows than a body has.
    fn size(&self, rule: &IrRule) -> Option<f64> {
        self.size_in(rule, 0)
    }

    fn size_in(&self, rule: &IrRule, deep: usize) -> Option<f64> {
        let mut known: BTreeSet<&str> = BTreeSet::new();
        let mut n = 1.0;
        for i in join_order(self.schema, rule, None).0 {
            let L::Is(a) = &rule.body[i] else { continue };
            let has: Vec<usize> = (0..a.args.len())
                .filter(|i| match &a.args[*i] {
                    Some(T::Var(v)) => known.contains(v.as_str()),
                    t => t.is_some(),
                })
                .collect();
            if !self.one(a, &has) {
                n *= match self.rows(&a.rel) {
                    Some(n) => n,
                    // All that its rules can have.
                    None if deep < MOST_DEEP && self.single(&a.rel).is_ok() => {
                        let rules = self.schema.rules[&a.rel].iter();
                        rules
                            .map(|r| self.size_in(r, deep + 1))
                            .sum::<Option<f64>>()?
                    }
                    None => return None,
                };
            }
            for t in a.args.iter().flatten() {
                if let T::Var(v) = t {
                    known.insert(v);
                }
            }
        }
        Some(n)
    }
}
