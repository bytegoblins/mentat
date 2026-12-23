// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Stored results that follow new facts.
//!
//! While a stored result is right, we note the rowids of rows added to what it
//! reads. At the end of the transaction, or when a query needs the result
//! before that, we add what follows from them. In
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
//! That is right only if new facts never take a row away. They can under `not`
//! and in a count or sum. Rows that change or go could too. All of these leave
//! the result as it is, for the next query to make again. So does a rule that
//! needs another recursion or sum that isn't stored: working that out for each
//! transaction could take longer than asking once.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::Hasher;

use sql_traits::conn::{SqlConn, SqlValue};

use crate::ast::{Op, Value};
use crate::check::{subst, subst_body, Base, Col, IrAtom, IrRule, Rel, Schema, Type, L, T};
use crate::compile::{go_on, quote, Step, BY_ROWID};
use crate::db::Db;
use crate::demand::adds_up;
use crate::error::Result;
use crate::search::Search;
use crate::store::{all_of, row_hash, saved, table};

/// Rules that one rule may turn into when we put others into it.
const MOST_RULES: usize = 64;

/// What a transaction did to something that a stored result reads.
enum Change {
    /// Only added rows, which `new_table` has.
    Added,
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
fn new_table(rel: &str) -> String {
    format!("_dl_new_{rel}")
}

/// That table as a relation. Its name makes `compile` start from it.
fn new_rel(rel: &str) -> Rel {
    Rel {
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
            is_ref: false,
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

/// `rule`, with the rules of others in place of the atoms that read them. Atoms
/// stay if that isn't possible: `reads_tables` tells. `None` if there would be
/// too many.
fn unfold(schema: &Schema, own: &str, rule: &IrRule) -> Option<Vec<IrRule>> {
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
        if open.len() + done.len() > MOST_RULES {
            return None;
        }
    }
    Some(done)
}

/// `rule` with the body of `other` in place of atom `at`. `n`: a new number.
fn inline(rule: &IrRule, at: usize, other: &IrRule, n: usize) -> IrRule {
    let mut out = rule.clone();
    let mut other = other.clone();
    let mut vars = BTreeSet::new();
    let mut note = |t: &T| {
        t.each_var(&mut |v| {
            vars.insert(v.to_string());
        });
    };
    other.head.iter().for_each(&mut note);
    for l in &other.body {
        match l {
            L::Is(a) | L::Not(a) => a.args.iter().flatten().for_each(&mut note),
            L::Cmp(_, a, b) => [a, b].into_iter().for_each(&mut note),
        }
    }
    for v in vars {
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
fn reads_tables(schema: &Schema, own: &str, rule: &IrRule) -> bool {
    rule.body.iter().all(|l| match l {
        L::Is(a) => a.rel == own || schema.stored(&a.rel).is_some() && Search::of(&a.rel).is_none(),
        L::Not(a) => schema.stored(&a.rel).is_some(),
        L::Cmp(..) => true,
    })
}

/// The rules to go on with after rows were added to `changed`: those to run
/// once, and those to repeat.
struct Go {
    once: Vec<IrRule>,
    again: Vec<IrRule>,
}

/// `None` if new rows could take a row of `name` away, or if it would take
/// longer than it is worth.
fn plan(schema: &Schema, name: &str, changed: &BTreeSet<&str>) -> Option<Go> {
    let own = |l: &L| matches!(l, L::Is(a) if a.rel == name);
    if schema.groups.get(name).is_some_and(|g| g.len() > 1) {
        return None;
    }
    let touched = |rel: &str| match schema.stored(rel) {
        Some(_) => changed.contains(rel),
        None if rel == name || !schema.rules.contains_key(rel) => false,
        None => {
            let from = schema.sources(&all_of(schema, rel));
            from.iter().any(|s| changed.contains(s))
        }
    };
    let mut go = Go {
        once: Vec::new(),
        again: Vec::new(),
    };
    for rule in schema.rules.get(name)? {
        for r in unfold(schema, name, rule)? {
            let recursive = r.body.iter().any(own);
            let new: Vec<usize> = (0..r.body.len())
                .filter(|i| matches!(&r.body[*i], L::Is(a) if touched(&a.rel)))
                .collect();
            if r.body
                .iter()
                .any(|l| matches!(l, L::Not(a) if touched(&a.rel)))
            {
                return None;
            }
            if new.is_empty() && !recursive {
                continue;
            }
            if !r.aggs.is_empty() || !reads_tables(schema, name, &r) {
                return None;
            }
            if let Some((m, _)) = schema.merge(name) {
                // A better value must never lead to a worse one. And reals that
                // are added in another order are rounded differently.
                let atoms: Vec<usize> = (0..r.body.len()).filter(|i| own(&r.body[*i])).collect();
                let real = schema.rels[name].cols[m].ty.base == Base::Real;
                let copies = matches!(r.head[m], T::Var(_));
                if !atoms.iter().all(|at| adds_up(&r, *at, m)) || real && !copies && atoms.len() > 1
                {
                    return None;
                }
            }
            for i in new {
                let mut r = r.clone();
                let L::Is(a) = &mut r.body[i] else { continue };
                // The hidden column after the others is the rowid.
                let row = T::Var("#new".into());
                a.args.push(Some(row.clone()));
                let start = L::Is(IrAtom {
                    rel: new_rel(&a.rel).name,
                    args: vec![Some(row)],
                });
                r.body.insert(0, start);
                go.once.push(r);
            }
            if recursive {
                go.again.push(r);
            }
        }
    }
    Some(go)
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
        if rows.peek().is_none() {
            return;
        }
        let rows_before = self.known.hashes.borrow().get(&rel.name).map_or(0, |h| h.1);
        let mut new = self.known.new.borrow_mut();
        let list = new.entry(rel.name.clone()).or_default();
        list.extend(rows);
        // With so many, it takes as long to make the results again.
        if list.len() > rows_before / 4 + 1000 {
            drop(new);
            self.outdate(&rel.name);
        }
    }

    /// Rows of `rel` changed or went.
    pub(crate) fn outdate(&self, rel: &str) {
        for name in self.state.readers.of(rel) {
            self.known.ready.borrow_mut().remove(name);
            // It was right, so there is nothing to find out.
            self.known.checked.borrow_mut().insert(name.clone());
        }
        self.known.new.borrow_mut().remove(rel);
        self.known.hashes.borrow_mut().remove(rel);
    }

    /// Bring the stored results up to date with the rows noted so far.
    ///
    /// Those we can't do keep their rows and the note of what they were made
    /// from, which no longer fits the facts. So the next query makes them again.
    pub(crate) fn follow(&self) -> Result<()> {
        let new = self.known.new.take();
        if new.is_empty() {
            return Ok(());
        }
        let mut changed: BTreeMap<String, Change> = BTreeMap::new();
        for (rel, ids) in &new {
            self.put_new(rel, ids)?;
            self.add_hashes(rel, ids.len())?;
            changed.insert(rel.clone(), Change::Added);
        }
        let readers = &self.state.readers;
        let mut names: BTreeSet<&String> = new.keys().flat_map(|r| readers.of(r)).collect();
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
            let done = self.follow_one(name, &changed);
            let done = done.and_then(|d| self.leave().map(|_| d));
            match done {
                Ok(Some(None)) => self.known.followed.set(self.known.followed.get() + 1),
                Ok(Some(Some(c))) => {
                    self.known.followed.set(self.known.followed.get() + 1);
                    changed.insert(name.clone(), c);
                }
                other => {
                    if other.is_err() {
                        self.back(&saved);
                        if self.broken.get() {
                            return other.map(|_| ());
                        }
                    }
                    self.known.ready.borrow_mut().remove(name);
                    changed.insert(name.clone(), Change::Other);
                }
            }
        }
        for (rel, c) in &changed {
            if matches!(c, Change::Added) {
                let sql = format!("DELETE FROM temp.{}", quote(&new_table(rel)));
                self.conn.execute_cached(&sql, &[])?;
            }
        }
        Ok(())
    }

    /// Fill the table of new rowids. It stays for the next transaction.
    fn put_new(&self, rel: &str, ids: &[i64]) -> Result<()> {
        let table = quote(&new_table(rel));
        self.conn.execute_batch(&format!(
            "CREATE TEMP TABLE IF NOT EXISTS {table} (id INTEGER PRIMARY KEY)"
        ))?;
        let table = format!("temp.{table}");
        self.conn
            .execute_cached(&format!("DELETE FROM {table}"), &[])?;
        let ids: Vec<SqlValue> = ids.iter().map(|i| SqlValue::Integer(*i)).collect();
        self.insert_rows(&table, 1, &ids)
    }

    /// Bring what we know about a relation's rows up to date.
    fn add_hashes(&self, rel: &str, n: usize) -> Result<()> {
        let r = &self.state.schema.rels[rel];
        let cols: Vec<String> = r
            .cols
            .iter()
            .map(|c| format!("t.{}", quote(&c.sql)))
            .collect();
        let sql = format!(
            "SELECT {} FROM temp.{} AS n CROSS JOIN {} AS t {BY_ROWID} WHERE t.rowid = n.id",
            cols.join(", "),
            quote(&new_table(rel)),
            quote(&r.table)
        );
        let mut sum = 0i64;
        self.conn.query_cached(&sql, &[], &mut |r| {
            sum = sum.wrapping_add(row_hash(r)?.finish() as i64);
            Ok(())
        })?;
        if let Some(h) = self.known.hashes.borrow_mut().get_mut(rel) {
            *h = (h.0.wrapping_add(sum), h.1 + n);
        }
        Ok(())
    }

    /// `None` if it can't follow. Otherwise what happened to its own rows.
    fn follow_one(
        &self,
        name: &str,
        changed: &BTreeMap<String, Change>,
    ) -> Result<Option<Option<Change>>> {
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
        let names: BTreeSet<&str> = changed.keys().map(String::as_str).collect();
        let Some(go) = plan(&inner, name, &names) else {
            return Ok(None);
        };
        let merge = inner.merge(name).is_some();
        let own = saved(schema, name);
        let into = quote(&table(name));
        let last = if merge { "r" } else { "rowid" };
        // Not `max`, which may read all rows.
        let last = format!("SELECT {last} FROM {into} ORDER BY {last} DESC LIMIT 1");
        let before = self.number(&last, &[])?.unwrap_or(0);
        let first = before + i64::from(merge);
        if !go.once.is_empty() {
            let more = std::sync::Arc::make_mut(&mut inner);
            for rel in &names {
                more.rels.insert(new_rel(rel).name, new_rel(rel));
            }
            let steps = go_on(&inner, name, &table(name), &go.once, &go.again);
            let more = std::sync::Arc::make_mut(&mut inner);
            more.rels.insert(name.into(), own);
            self.add_needs(&inner, &steps.needs, &[])?;
            let marks = HashMap::from([("$next".to_string(), first)]);
            for s in &steps.steps {
                match s {
                    Step::Fill(sql) => {
                        self.statement(sql, &HashMap::new(), &marks, true, &mut |_| Ok(()))?;
                    }
                    Step::Loop(l) => self.fixpoint(l, &HashMap::new(), true, first)?,
                    _ => {}
                }
            }
        }
        let sql = "UPDATE _dl_stored SET data = ? WHERE rel = ?";
        let data = self.data_hash(schema, name)?;
        self.conn.execute_cached(sql, &[data.into(), name.into()])?;
        if self.number(&last, &[])?.unwrap_or(0) == before {
            return Ok(Some(None));
        }
        if merge {
            return Ok(Some(Some(Change::Other)));
        }
        if readers
            .uses
            .iter()
            .any(|(s, u)| s != name && u.contains(name))
        {
            let mut ids = Vec::new();
            let sql = format!("SELECT rowid FROM {into} WHERE rowid > ?");
            self.conn.query_cached(&sql, &[before.into()], &mut |r| {
                ids.push(r.get_i64(0)?);
                Ok(())
            })?;
            self.put_new(name, &ids)?;
            return Ok(Some(Some(Change::Added)));
        }
        Ok(Some(None))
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
