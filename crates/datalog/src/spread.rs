// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! The smallest value that reaches each key, for rules that pass it on, perhaps with
//! something added:
//!
//! ```prolog
//! .rel part(n: int, c: int) key n merge min(c)
//! part(A, A) :- edge(A, _).
//! part(B, C) :- part(A, C), edge(A, B).
//!
//! .rel far(a: int, b: int, km: int) key a, b merge min(km)
//! far(A, B, W) :- road(A, B, W).
//! far(A, C, D + W) :- far(A, B, D), road(B, C, W), D + W < 1000.
//! ```
//!
//! A loop of statements needs a round for each step of the longest way, and
//! corrects many rows again and again. Here the smallest value goes on first. If
//! nothing below zero is added, no later one can be smaller, so each key and each
//! link is looked at once (Dijkstra's algorithm). For `max` it is the other way
//! round.
//!
//! That needs all links in memory, at most about 20 bytes for each, and each
//! different key twice. So we begin with the loop, which is faster if a search
//! reaches few keys, and change over once it has seen many rows. Its rows until
//! then are right, though perhaps not the best, so they are where we start.

use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, HashMap};

use sql_traits::conn::{SqlConn, SqlValue};

use crate::ast::{Arith, Merge, Op, Value};
use crate::check::{Base, IrRule, Schema, L, T};
use crate::compile::{place, Sql};
use crate::db::{Db, TOO_LARGE};
use crate::error::{Error, Result};

/// Change over after so many rows of the loop, by default.
pub(crate) const FROM: i64 = 5_000;

/// With more links than this, go on with the loop.
const MOST: usize = 50_000_000;

/// Rows in one statement.
const BATCH: usize = 128;

pub(crate) struct Spread {
    pub table: String,
    /// The columns that all rules leave as they are, such as where a way starts.
    pub same: Vec<usize>,
    pub key: usize,
    pub value: usize,
    pub how: Merge,
    /// The type of the value.
    pub base: Base,
    /// Pairs of keys, and what a value gets on the way from the first to the
    /// second, if any rule adds something.
    pub links: Vec<Sql>,
    pub adds: bool,
    /// Go no further than this, and whether not even that far.
    pub limit: Option<(T, bool)>,
}

/// One rule, without the atom that reads its own relation.
struct Link {
    from: T,
    to: T,
    /// What it adds.
    more: Option<T>,
    body: Vec<L>,
    limit: Option<(T, bool)>,
}

fn is_var(t: &T, v: &str) -> bool {
    matches!(t, T::Var(x) if x == v)
}

fn plain(t: &T) -> bool {
    matches!(t, T::Var(_) | T::Const(_) | T::Param(_))
}

/// Of a sum, without the check that it fits.
fn bare(t: &T) -> &T {
    match t {
        T::Fits(Base::Int, t) => bare(t),
        t => t,
    }
}

/// What `t` adds to `v`: nothing, or something that can't fail.
fn added(t: &T, v: &str, base: Base) -> Option<Option<T>> {
    let zero = || match base {
        Base::Real => T::Const(Value::Real(0.0)),
        _ => T::Const(Value::Int(0)),
    };
    let more = match bare(t) {
        t if is_var(t, v) => return Some(None),
        T::Calc(Arith::Add, a, b) if is_var(a, v) => (**b).clone(),
        T::Calc(Arith::Add, a, b) if is_var(b, v) => (**a).clone(),
        T::Calc(Arith::Sub, a, b) if is_var(a, v) => {
            T::Calc(Arith::Sub, Box::new(zero()), b.clone())
        }
        _ => return None,
    };
    let fine = match &more {
        T::Calc(_, a, b) => plain(a) && plain(b),
        t => plain(t),
    };
    (fine && !more.has(v) && matches!(base, Base::Int | Base::Real)).then_some(Some(more))
}

fn link(
    schema: &Schema,
    rel: &str,
    rule: &IrRule,
    (same, key, value, how): (&[usize], usize, usize, Merge),
) -> Option<Link> {
    let [at] = schema.recursive_atoms(rel, rule)[..] else {
        return None;
    };
    let L::Is(own) = &rule.body[at] else {
        return None;
    };
    // The variables of `rel` must be different ones.
    let mut vars: Vec<&str> = Vec::new();
    for a in &own.args {
        match a {
            Some(T::Var(x)) if !vars.contains(&x.as_str()) => vars.push(x),
            _ => return None,
        }
    }
    let v = vars[value];
    let passed: Vec<&str> = same.iter().map(|c| vars[*c]).collect();
    let more = added(
        &rule.head[value],
        v,
        schema.rels.get(rel)?.cols[value].ty.base,
    )?;
    let mut body = rule.body.clone();
    body.remove(at);

    let mut limit = None;
    let total = bare(&rule.head[value]).clone();
    body.retain(|l| {
        let L::Cmp(op, a, b) = l else {
            return true;
        };
        let (op, a, b) = if *bare(b) == total {
            let op = match op {
                Op::Lt => Op::Gt,
                Op::Le => Op::Ge,
                Op::Gt => Op::Lt,
                Op::Ge => Op::Le,
                op => *op,
            };
            (op, b, a)
        } else {
            (*op, a, b)
        };
        let strict = match (how, op) {
            (Merge::Min, Op::Lt) | (Merge::Max, Op::Gt) => true,
            (Merge::Min, Op::Le) | (Merge::Max, Op::Ge) => false,
            _ => return true,
        };
        let ours = limit.is_none()
            && more.is_some()
            && *bare(a) == total
            && matches!(b, T::Const(_) | T::Param(_));
        if ours {
            limit = Some((b.clone(), strict));
        }
        !ours
    });

    let ours = |t: &T| t.has(v) || passed.iter().any(|p| t.has(p));
    let fine = |l: &L| match l {
        L::Is(a) | L::Not(a) => {
            a.rel != *rel && a.args.iter().flatten().all(|t| plain(t) && !ours(t))
        }
        // A calculation could fail for a key that nothing reaches.
        L::Cmp(_, a, b) => [a, b].iter().all(|t| plain(t) && !ours(t)),
    };
    let bound = |t: &T| {
        let mut ok = true;
        t.each_var(&mut |x| {
            ok &= body
                .iter()
                .any(|l| matches!(l, L::Is(a) if a.args.iter().flatten().any(|t| is_var(t, x))));
        });
        ok
    };
    let (from, to) = (T::Var(vars[key].to_string()), &rule.head[key]);
    let ok = matches!(to, T::Var(_) | T::Const(_))
        && [&from, to]
            .into_iter()
            .chain(&more)
            .all(|t| bound(t) && !ours(t))
        && body.iter().all(fine);
    ok.then(|| Link {
        from,
        to: to.clone(),
        more,
        body,
        limit,
    })
}

/// How to work out `rel` here, if all of its rules allow that. `sql` makes a
/// statement for the head of a rule.
pub(crate) fn spread(
    schema: &Schema,
    rel: &str,
    table: &str,
    sql: &mut dyn FnMut(&IrRule) -> Sql,
) -> Option<Spread> {
    let (value, how) = schema.merge(rel)?;
    if schema.groups.get(rel)?.len() > 1 {
        return None;
    }
    let cols = &schema.rels.get(rel)?.cols;
    let rules = schema.rules[rel].iter();
    let again: Vec<&IrRule> = rules
        .filter(|r| !schema.recursive_atoms(rel, r).is_empty())
        .collect();
    let stays = |c: usize| {
        again.iter().all(|r| {
            r.body.iter().all(|l| match l {
                L::Is(a) if a.rel == rel => {
                    matches!(&r.head[c], T::Var(_)) && a.args[c].as_ref() == Some(&r.head[c])
                }
                _ => true,
            })
        })
    };
    let (same, moves): (Vec<usize>, Vec<usize>) = (0..cols.len())
        .filter(|c| *c != value)
        .partition(|c| stays(*c));
    let [key] = moves[..] else {
        return None;
    };
    // Texts and the like are equal if they are the same, but 1 is 1.0.
    if cols[key].ty.base == Base::Real {
        return None;
    }
    let links: Option<Vec<Link>> = again
        .iter()
        .map(|r| link(schema, rel, r, (&same, key, value, how)))
        .collect();
    let links = links?;
    let limit = links.first()?.limit.clone();
    if links.iter().any(|l| l.limit != limit) {
        return None;
    }
    let adds = links.iter().any(|l| l.more.is_some());
    let none = T::Const(Value::Int(0));
    let links = links.into_iter().map(|l| {
        let mut head = vec![l.from, l.to];
        if adds {
            head.push(l.more.unwrap_or_else(|| none.clone()));
        }
        sql(&IrRule {
            head,
            body: l.body,
            aggs: Vec::new(),
        })
    });
    Some(Spread {
        links: links.collect(),
        table: table.to_string(),
        same,
        key,
        value,
        how,
        base: cols[value].ty.base,
        adds,
        limit,
    })
}

/// Small numbers for the keys.
#[derive(Default)]
struct Keys {
    ints: HashMap<i64, u32>,
    texts: HashMap<String, u32>,
    bytes: HashMap<Vec<u8>, u32>,
    all: Vec<SqlValue>,
}

impl Keys {
    fn number(&mut self, v: SqlValue) -> u32 {
        let next = self.all.len() as u32;
        let n = match &v {
            SqlValue::Integer(i) => *self.ints.entry(*i).or_insert(next),
            SqlValue::Text(s) => match self.texts.get(&**s) {
                Some(n) => *n,
                None => *self.texts.entry(s.to_string()).or_insert(next),
            },
            SqlValue::Blob(b) => match self.bytes.get(&b[..]) {
                Some(n) => *n,
                None => *self.bytes.entry(b.to_vec()).or_insert(next),
            },
            // The columns are neither.
            SqlValue::Null | SqlValue::Real(_) => next,
        };
        if n == next {
            self.all.push(v);
        }
        n
    }
}

/// Of two keys in one column.
fn order(a: &SqlValue, b: &SqlValue) -> Ordering {
    match (a, b) {
        (SqlValue::Integer(a), SqlValue::Integer(b)) => a.cmp(b),
        (SqlValue::Text(a), SqlValue::Text(b)) => a.cmp(b),
        (SqlValue::Blob(a), SqlValue::Blob(b)) => a.cmp(b),
        _ => Ordering::Equal,
    }
}

/// A value on the way, turned round for `max`, so that the smallest is best.
/// Sums of ints can't get too large for this one.
#[derive(Clone, Copy, PartialEq)]
enum Sum {
    Int(i128),
    Real(f64),
}

impl Sum {
    fn new(v: &SqlValue, base: Base, how: Merge) -> Option<Sum> {
        let max = how == Merge::Max;
        Some(match (v, base) {
            (SqlValue::Integer(i), Base::Int) => {
                let i = i128::from(*i);
                Sum::Int(if max { -i } else { i })
            }
            (SqlValue::Integer(i), Base::Real) => Sum::real(*i as f64, max),
            (SqlValue::Real(r), Base::Real) => Sum::real(*r, max),
            _ => return None,
        })
    }

    fn real(r: f64, max: bool) -> Sum {
        Sum::Real(if max { -r } else { r })
    }

    fn value(self, how: Merge) -> Result<SqlValue> {
        let max = how == Merge::Max;
        match self {
            Sum::Int(i) => i64::try_from(if max { -i } else { i })
                .map(SqlValue::Integer)
                .map_err(|_| Error::new(TOO_LARGE)),
            // Not minus zero.
            Sum::Real(r) => Ok(SqlValue::Real(if max { -r } else { r } + 0.0)),
        }
    }
}

impl Eq for Sum {}

impl PartialOrd for Sum {
    fn partial_cmp(&self, other: &Sum) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Sum {
    fn cmp(&self, other: &Sum) -> Ordering {
        match (self, other) {
            (Sum::Int(a), Sum::Int(b)) => a.cmp(b),
            (Sum::Real(a), Sum::Real(b)) => a.total_cmp(b),
            // They are all of one type.
            (Sum::Int(_), Sum::Real(_)) => Ordering::Less,
            (Sum::Real(_), Sum::Int(_)) => Ordering::Greater,
        }
    }
}

/// What the links add, turned round for `max`.
enum More {
    None,
    Int(Vec<i64>),
    Real(Vec<f64>),
}

impl More {
    /// Returns false if the value isn't a number to add, or could make a later
    /// value better.
    fn push(&mut self, v: &SqlValue, max: bool) -> bool {
        match (self, v) {
            (More::None, _) => true,
            // Kept as it is: the smallest int has no opposite.
            (More::Int(all), SqlValue::Integer(i)) => {
                all.push(*i);
                if max {
                    *i <= 0
                } else {
                    *i >= 0
                }
            }
            (More::Real(all), SqlValue::Integer(_) | SqlValue::Real(_)) => {
                let r = match v {
                    SqlValue::Real(r) => *r,
                    SqlValue::Integer(i) => *i as f64,
                    _ => f64::NAN,
                };
                let r = if max { -r } else { r };
                all.push(r);
                r >= 0.0
            }
            _ => false,
        }
    }

    fn add(&self, to: Sum, link: usize) -> Sum {
        match (self, to) {
            (More::Int(all), Sum::Int(n)) => Sum::Int(n + i128::from(all[link].unsigned_abs())),
            (More::Real(all), Sum::Real(r)) => Sum::Real(r + all[link]),
            (_, to) => to,
        }
    }
}

/// The links by where they start: those of `n` are from `first[n]` on.
struct Links {
    first: Vec<usize>,
    to: Vec<u32>,
    more: More,
}

impl Links {
    fn new(keys: usize, pairs: Vec<(u32, u32)>, more: More) -> Links {
        let mut first = vec![0usize; keys + 1];
        pairs.iter().for_each(|l| first[l.0 as usize + 1] += 1);
        for n in 1..first.len() {
            first[n] += first[n - 1];
        }
        let mut next = first.clone();
        let mut place = |from: u32| {
            let at = next[from as usize];
            next[from as usize] += 1;
            at
        };
        let mut to = vec![0u32; pairs.len()];
        let more = match more {
            More::None => {
                pairs.iter().for_each(|(a, b)| to[place(*a)] = *b);
                More::None
            }
            More::Int(old) => {
                let mut new = vec![0; old.len()];
                for ((a, b), m) in pairs.iter().zip(old) {
                    let at = place(*a);
                    (to[at], new[at]) = (*b, m);
                }
                More::Int(new)
            }
            More::Real(old) => {
                let mut new = vec![0.0; old.len()];
                for ((a, b), m) in pairs.iter().zip(old) {
                    let at = place(*a);
                    (to[at], new[at]) = (*b, m);
                }
                More::Real(new)
            }
        };
        Links { first, to, more }
    }

    fn of(&self, n: u32) -> std::ops::Range<usize> {
        self.first[n as usize]..self.first[n as usize + 1]
    }
}

/// A key and its value at the start.
type Start = (u32, SqlValue);

/// Those with the same values in the other columns.
type Group = (Vec<SqlValue>, Vec<Start>);

impl<C: SqlConn> Db<C> {
    /// Finish the work of the loop from the rows that are there. Returns false,
    /// with nothing done, if the loop has to go on: there are too many links, or
    /// values that could get better on the way.
    pub(crate) fn spread(
        &self,
        s: &Spread,
        params: &HashMap<String, SqlValue>,
        keep: bool,
    ) -> Result<bool> {
        let (max, base) = (s.how == Merge::Max, s.base);
        let limit = match &s.limit {
            None => None,
            Some((t, strict)) => {
                let v = match t {
                    T::Const(v) => v.to_sql(),
                    T::Param(p) => params.get(p).cloned().unwrap_or(SqlValue::Null),
                    _ => return Ok(false),
                };
                // An int could be rounded as a real.
                if base == Base::Real && matches!(v, SqlValue::Integer(_)) {
                    return Ok(false);
                }
                match Sum::new(&v, base, s.how) {
                    Some(l) => Some((l, *strict)),
                    None => return Ok(false),
                }
            }
        };
        let mut more = match (s.adds, base) {
            (false, _) => More::None,
            (true, Base::Int) => More::Int(Vec::new()),
            (true, _) => More::Real(Vec::new()),
        };
        let mut keys = Keys::default();
        let mut pairs: Vec<(u32, u32)> = Vec::new();
        let mut ok = true;
        for sql in &s.links {
            self.statement(sql, params, &HashMap::new(), keep, &mut |r| {
                ok &= pairs.len() <= MOST;
                if ok {
                    let from = keys.number(r.get_value(0)?);
                    pairs.push((from, keys.number(r.get_value(1)?)));
                    if s.adds {
                        ok &= more.push(&r.get_value(2)?, max);
                    }
                }
                Ok(())
            })?;
            if !ok {
                return Ok(false);
            }
        }

        let table = place(&s.table);
        let names =
            |cols: &[usize]| -> Vec<String> { cols.iter().map(|c| format!("c{c}")).collect() };
        let cols = names(&[&s.same[..], &[s.key, s.value]].concat());
        let mut by = names(&s.same);
        by.push(format!("c{}{}", s.value, if max { " DESC" } else { "" }));
        let sql = format!(
            "SELECT {} FROM {table} ORDER BY {}",
            cols.join(", "),
            by.join(", ")
        );
        let n = s.same.len();
        let mut groups: Vec<Group> = Vec::new();
        self.conn.query(&sql, &[], &mut |r| {
            let same: std::result::Result<Vec<SqlValue>, _> =
                (0..n).map(|i| r.get_value(i)).collect();
            let (same, start) = (same?, (keys.number(r.get_value(n)?), r.get_value(n + 1)?));
            match groups.last_mut() {
                Some(g) if g.0 == same => g.1.push(start),
                _ => groups.push((same, vec![start])),
            }
            Ok(())
        })?;
        let links = Links::new(keys.all.len(), pairs, more);

        // Writing all rows in order takes less time than changing many.
        self.conn.execute_batch(&format!("DELETE FROM {table}"))?;
        let mut out = Rows {
            db: self,
            table,
            cols: cols.join(", "),
            each: n + 2,
            args: Vec::new(),
        };
        let mut best: Vec<Option<u32>> = vec![None; if s.adds { 0 } else { keys.all.len() }];
        let mut sums: Vec<Option<Sum>> = vec![None; if s.adds { keys.all.len() } else { 0 }];
        let mut looks = 0;
        for (same, starts) in groups {
            let mut found: Vec<u32> = Vec::new();
            if s.adds {
                let starts: Option<Vec<(Sum, u32)>> = starts
                    .iter()
                    .map(|(k, v)| Some((Sum::new(v, base, s.how)?, *k)))
                    .collect();
                // The column has only values of its type.
                let starts = starts.ok_or_else(|| Error::new(TOO_LARGE))?;
                let look = &mut || self.every(&mut looks);
                nearest(&links, starts, limit, &mut sums, &mut found, look)?;
            } else {
                let look = &mut || self.every(&mut looks);
                reach(&links, &starts, &mut best, &mut found, look)?;
            }
            found.sort_unstable_by(|a, b| order(&keys.all[*a as usize], &keys.all[*b as usize]));
            for k in found {
                let i = k as usize;
                let value = match s.adds {
                    true => sums[i].take().map(|sum| sum.value(s.how)).transpose()?,
                    false => best[i].take().map(|at| starts[at as usize].1.clone()),
                };
                let row = [keys.all[i].clone(), value.unwrap_or(SqlValue::Null)];
                out.push(same.iter().cloned().chain(row))?;
            }
        }
        out.write()?;
        Ok(true)
    }
}

/// Nothing is added, so the best start that reaches a key decides.
fn reach(
    links: &Links,
    starts: &[Start],
    best: &mut [Option<u32>],
    found: &mut Vec<u32>,
    look: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    let mut open: Vec<u32> = Vec::new();
    for (i, (start, _)) in starts.iter().enumerate() {
        open.push(*start);
        while let Some(n) = open.pop() {
            look()?;
            if best[n as usize].is_none() {
                best[n as usize] = Some(i as u32);
                found.push(n);
                let next = links.to[links.of(n)].iter();
                open.extend(next.filter(|m| best[**m as usize].is_none()));
            }
        }
    }
    Ok(())
}

fn nearest(
    links: &Links,
    starts: Vec<(Sum, u32)>,
    limit: Option<(Sum, bool)>,
    sums: &mut [Option<Sum>],
    found: &mut Vec<u32>,
    look: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    let mut open = BinaryHeap::new();
    let reached = |sum: Sum,
                   k: u32,
                   sums: &mut [Option<Sum>],
                   open: &mut BinaryHeap<Reverse<(Sum, u32)>>,
                   found: &mut Vec<u32>| {
        let old = &mut sums[k as usize];
        if old.is_none() {
            found.push(k);
        }
        if old.is_none_or(|old| sum < old) {
            *old = Some(sum);
            open.push(Reverse((sum, k)));
        }
    };
    for (sum, k) in starts {
        reached(sum, k, sums, &mut open, found);
    }
    while let Some(Reverse((sum, n))) = open.pop() {
        look()?;
        // Otherwise it was here with a smaller one.
        if sums[n as usize] == Some(sum) {
            for l in links.of(n) {
                let next = links.more.add(sum, l);
                let near =
                    limit.is_none_or(|(most, strict)| next < most || (!strict && next == most));
                if near {
                    reached(next, links.to[l], sums, &mut open, found);
                }
            }
        }
    }
    Ok(())
}

/// Rows to write, a batch at a time.
struct Rows<'a, C> {
    db: &'a Db<C>,
    table: String,
    cols: String,
    /// Values in each.
    each: usize,
    args: Vec<SqlValue>,
}

impl<C: SqlConn> Rows<'_, C> {
    fn push(&mut self, row: impl Iterator<Item = SqlValue>) -> Result<()> {
        self.args.extend(row);
        if self.args.len() == BATCH * self.each {
            self.write()?;
        }
        Ok(())
    }

    fn write(&mut self) -> Result<()> {
        if self.args.is_empty() {
            return Ok(());
        }
        let marks = vec!["?"; self.each].join(", ");
        let n = self.args.len() / self.each;
        let sql = format!(
            "INSERT INTO {} ({}, r) VALUES {}",
            self.table,
            self.cols,
            vec![format!("({marks}, 0)"); n].join(", ")
        );
        self.db.execute_sql(n == BATCH, &sql, &self.args)?;
        self.args.clear();
        Ok(())
    }
}
