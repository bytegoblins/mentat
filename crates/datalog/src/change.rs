// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! `.change person(…)`: give a relation other columns, and keep its rows.
//!
//! The statement says what the relation looks like afterwards, so running it again
//! changes nothing. Its table is written anew, and so is the one with its past:
//! `as of` shows earlier rows with today's columns, as it uses today's rules.
//!
//! A reference has the type of the key it leads to. If that key's type changes, the
//! relations that refer to it are written anew too.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use sql_traits::conn::{SqlConn, SqlValue};

use crate::ast::{Atom, Literal, Relation, Rule, Shape, Statement, Value};
use crate::check::{Base, Col, Rel, Schema};
use crate::compile::quote;
use crate::db::{past, past_table, table_sql, value, Db, State};
use crate::error::{Error, Pos, Result};
use crate::follow::{gone_table, new_table};
use crate::guard;
use crate::past::past_name;
use crate::stats;
use crate::store::all_of;
use crate::things::{by_place, looks_up};
use crate::types::{self, Form};

/// The old table and the old past, while the new ones are being filled.
const OLD: &str = "_dl_was";
const OLD_PAST: &str = "_dl_was_history";

/// In `drop`, the past of the relation, unless it has a column of this name.
const HISTORY: &str = "history";

fn drops_history(old: &Rel, shape: &Shape) -> bool {
    shape.drop.iter().any(|d| d == HISTORY) && old.cols.iter().all(|c| c.name != HISTORY)
}

/// The values of a column that changes its type, old and new.
fn converted(i: usize) -> String {
    format!("temp._dl_converted{i}")
}

/// Where one new column gets its values.
struct Source {
    /// The old column.
    from: Option<usize>,
    fill: Option<Value>,
    /// Of the old ints, if they become times.
    form: Option<Form>,
}

/// How many rules and constraints there were before the program with the change.
pub(crate) struct Kept {
    pub rules: usize,
    pub denials: usize,
}

fn reads(r: &Rule) -> impl Iterator<Item = &Atom> {
    r.body.iter().flat_map(Literal::atoms)
}

impl State {
    /// `names`, what refers to them, and all rules that read any of these.
    fn reached(&self, names: impl Iterator<Item = String>) -> BTreeSet<String> {
        let mut out: BTreeSet<String> = names.collect();
        loop {
            let n = out.len();
            for d in &self.decls {
                if d.columns.iter().any(|c| out.contains(&c.ty)) {
                    out.insert(d.name.clone());
                }
            }
            for r in &self.plain {
                if reads(r).any(|a| out.contains(&a.name)) {
                    out.insert(r.head.name.clone());
                }
            }
            if out.len() == n {
                return out;
            }
        }
    }

    /// The rules, or the first `kept` constraints, don't fit the new shapes: say which.
    pub(crate) fn blame(
        &self,
        rels: &BTreeMap<String, Rel>,
        shapes: &[(Relation, Shape)],
        kept: usize,
        e: Error,
    ) -> Error {
        let heads = self.reached(shapes.iter().map(|s| s.0.name.clone()));
        // With what each needs, and those that need the least first.
        let mut all: Vec<(&String, BTreeSet<&str>)> = Vec::new();
        for h in &heads {
            let (mut open, mut needs) = (vec![h.as_str()], BTreeSet::new());
            while let Some(n) = open.pop() {
                if needs.insert(n) {
                    let rules = self.plain.iter().filter(|r| r.head.name == n);
                    open.extend(rules.flat_map(reads).map(|a| a.name.as_str()));
                }
            }
            all.push((h, needs));
        }
        all.sort_by_key(|(_, needs)| needs.len());
        for (h, needs) in all {
            let mut state = self.clone();
            state.rules.retain(|r| needs.contains(&*r.head.name));
            state.stores.clear();
            state.denials.clear();
            if let Err(e) = state.rebuild(rels.clone(), BTreeMap::new()) {
                return Error::new(format!(
                    "after this change, the rules for `{h}` don't work any more: {}. To replace \
                     them, give the new ones in the same program",
                    e.message
                ));
            }
        }
        for d in &self.denials[..kept] {
            let mut state = self.clone();
            state.stores.clear();
            state.denials = vec![d.clone()];
            if let Err(e) = state.rebuild(rels.clone(), BTreeMap::new()) {
                return Error::new(format!(
                    "after this change, the constraint {src} doesn't work any more: {}. To \
                     replace it, add `- {src}` and the new one to the same program",
                    e.message,
                    src = d.1
                ));
            }
        }
        e
    }

    /// What the ints of a relation's key counted that are times now.
    fn key_form(&self, shapes: &[(Relation, Shape)], rel: &str) -> Option<Form> {
        let d = self.decls.iter().find(|d| d.name == rel)?;
        let [key] = d.key.as_slice() else { return None };
        let given = shapes.iter().find(|s| s.0.name == rel);
        let given = given.and_then(|s| s.1.forms.iter().find(|f| f.0 == *key));
        if let Some((_, f)) = given {
            return int_form(f);
        }
        let ty = &d.columns.iter().find(|c| c.name == *key)?.ty;
        // A key can't refer to its own relation.
        (ty != rel).then(|| self.key_form(shapes, ty))?
    }
}

fn int_form(name: &str) -> Option<Form> {
    let known = [Form::Seconds, Form::Millis, Form::Own];
    known.into_iter().find(|k| k.name() == name)
}

impl<C: SqlConn> Db<C> {
    /// Take the `.change`s of a program into the declarations, and give back those
    /// that change something.
    pub(crate) fn new_shapes(
        &mut self,
        program: &[(Statement, String)],
        sources: &mut Vec<(&'static str, String, String)>,
    ) -> Result<Vec<(Relation, Shape)>> {
        let mut out: Vec<(Relation, Shape)> = Vec::new();
        for (stmt, src) in program {
            let Statement::Reshape(r, shape) = stmt else {
                continue;
            };
            let old = self.state.decls.iter().position(|d| d.name == r.name);
            let Some(at) = old else {
                // A program for new databases as well has a declaration too.
                let new =
                    |s: &(Statement, String)| matches!(&s.0, Statement::Relation(d) if d == r);
                if program.iter().any(new) {
                    continue;
                }
                let m = format!(
                    "there is no relation `{0}` to change: declare it with `.rel {0}(…)`",
                    r.name
                );
                return Err(Error::at(r.pos, m));
            };
            if self.state.decls[at] == *r {
                continue;
            }
            if out.iter().any(|o| o.0.name == r.name) {
                return Err(Error::at(r.pos, format!("`{}` is changed twice", r.name)));
            }
            // A rule's head gives columns by their places. With more of them, or
            // fewer, the check of the rules finds it.
            let was = |name: &str| {
                let was = shape.was.iter().find(|w| w.0 == name);
                was.map_or(name.to_string(), |w| w.1.clone())
            };
            let before = &self.state.decls[at].columns;
            let same = before.len() != r.columns.len()
                || before
                    .iter()
                    .zip(&r.columns)
                    .all(|(a, b)| a.name == was(&b.name));
            let adds = |x: &Rule| x.head.name == r.name;
            let given = |s: &(Statement, String)| matches!(&s.0, Statement::Rule(x) if adds(x));
            if !same && self.state.rules.iter().any(adds) && !program.iter().any(given) {
                let m = format!(
                    "rules add to `{}` by the places of its columns, and this moves them: give \
                     those rules again in the same program",
                    r.name
                );
                return Err(Error::at(r.pos, m));
            }
            Arc::make_mut(&mut self.state).decls[at] = r.clone();
            self.wrote();
            let sql = "DELETE FROM _dl_source WHERE kind = 'rel' AND name = ?";
            self.conn.execute(sql, &[r.name.as_str().into()])?;
            sources.push(("rel", r.name.clone(), src.clone()));
            out.push((r.clone(), shape.clone()));
        }
        if out.is_empty() {
            return Ok(out);
        }
        // New rules take the place of the old ones, for all that this can reach.
        let names = out.iter().map(|s| s.0.name.clone());
        let given: BTreeSet<&str> = program
            .iter()
            .filter_map(|(s, _)| match s {
                Statement::Rule(r) => Some(r.head.name.as_str()),
                _ => None,
            })
            .collect();
        let mut replaced = self.state.reached(names);
        replaced.retain(|h| given.contains(h.as_str()));
        for head in &replaced {
            self.wrote();
            let sql = "DELETE FROM _dl_source WHERE kind = 'rule' AND name = ?";
            self.conn.execute(sql, &[head.as_str().into()])?;
        }
        let state = Arc::make_mut(&mut self.state);
        state.rules.retain(|r| !replaced.contains(&r.head.name));
        Ok(out)
    }

    /// Say what is wrong with the shapes themselves, before looking at any rule.
    pub(crate) fn check_shapes(
        &self,
        before: &Schema,
        rels: &BTreeMap<String, Rel>,
        shapes: &[(Relation, Shape)],
        kept: &Kept,
    ) -> Result<()> {
        for (r, shape) in shapes {
            let (Some(old), Some(new)) = (before.rels.get(&r.name), rels.get(&r.name)) else {
                continue;
            };
            if (old.adopted, old.merge.is_some()) != (new.adopted, new.merge.is_some()) {
                let m = "`table` and `merge` can't be added or taken away: use another relation";
                return Err(Error::at(r.pos, m));
            }
            if !new.adopted && new.merge.is_none() {
                self.sources_of(old, new, shape, r.pos)?;
                if old.history && !new.history && !drops_history(old, shape) {
                    self.no_past(old).map_err(|e| e.or_at(r.pos))?;
                }
            }
            self.moved(&before.rels, old, new, shape, kept, r.pos)?;
        }
        Ok(())
    }

    /// Refuse if anything has changed since the first load: that would be lost.
    fn no_past(&self, rel: &Rel) -> Result<()> {
        let sql = format!(
            "SELECT EXISTS (SELECT 1 FROM {}) \
             OR EXISTS (SELECT 1 FROM {} WHERE _dl_tx IS NOT NULL)",
            past(rel),
            quote(&rel.table)
        );
        if self.number(&sql, &[])? != Some(1) {
            return Ok(());
        }
        let more = match rel.cols.iter().any(|c| c.name == HISTORY) {
            true => ", after giving the column `history` another name",
            false => "",
        };
        Err(Error::new(format!(
            "`no history` would delete the past of `{}`, which `as of` shows: to do that, add \
             `drop history`{more}",
            rel.name
        )))
    }

    /// Write the tables anew whose columns aren't as `before`.
    pub(crate) fn reshape(&self, before: &Schema, shapes: &[(Relation, Shape)]) -> Result<()> {
        if shapes.is_empty() {
            return Ok(());
        }
        let schema = Arc::clone(&self.state.schema);
        let mut changed: BTreeSet<&str> = BTreeSet::new();
        // Whether one changed that has no rows of its own, which only stored results hold.
        let mut merges = false;
        for (name, old) in &before.rels {
            let Some(new) = schema.rels.get(name) else {
                continue;
            };
            let shape = shapes.iter().find(|s| s.0.name == *name);
            let at = |e: Error| match shape {
                Some(s) => e.or_at(s.0.pos),
                None => e,
            };
            let same = |(a, b): (&Col, &Col)| a.ty.base == b.ty.base;
            let same = old.cols.iter().zip(&new.cols).all(same);
            if new.adopted {
                if shape.is_some() || !same {
                    self.adopt_again(old, new, shape.map(|s| &s.1))
                        .map_err(at)?;
                    changed.insert(name);
                }
                continue;
            }
            if new.merge.is_some() {
                merges |= shape.is_some();
                continue;
            }
            let mut from: Vec<Source> = match shape {
                Some(s) => self.sources_of(old, new, &s.1, s.0.pos)?,
                None if same => continue,
                // It refers to a key that has another type now.
                None => {
                    let one = |i| Source {
                        from: Some(i),
                        fill: None,
                        form: None,
                    };
                    (0..new.cols.len()).map(one).collect()
                }
            };
            // A reference counts what its key counted.
            let decl = self.state.decls.iter().find(|d| d.name == *name);
            for (s, c) in from.iter_mut().zip(decl.iter().flat_map(|d| &d.columns)) {
                s.form = s.form.or_else(|| self.state.key_form(shapes, &c.ty));
            }
            if self.write_anew(old, new, &from).map_err(at)? {
                changed.insert(name);
            }
        }
        for s in &self.state.stores {
            let name = s.rel();
            let sources = schema.sources(&all_of(&schema, &name));
            if merges || sources.iter().any(|r| changed.contains(r)) {
                self.drop_store(&name)?;
            }
        }
        Ok(())
    }

    /// What else we made for the old columns.
    fn forget(&self, old: &Rel) -> Result<()> {
        self.unseal(old)?;
        for c in &old.search {
            self.drop_search(&format!("{}.{}", old.name, old.cols[*c].name))?;
        }
        let was = past_name(&old.name);
        self.forget_indexes(&old.name)?;
        self.forget_indexes(&was)?;
        let ours = |i: &(String, Vec<usize>)| i.0 != old.name && i.0 != was;
        Arc::make_mut(&mut self.indexed.borrow_mut()).retain(ours);
        stats::renewed(&self.stats, old);
        stats::gone(&self.stats, &was, &past_table(&old.name));
        self.known.hashes.borrow_mut().remove(&old.name);
        self.tx.written.borrow_mut().insert(old.name.clone());
        self.known.changes.borrow_mut().remove(&old.name);
        self.note_unknown(old);
        let ours = [new_table(&old.name), gone_table(&old.name)];
        for t in ours.into_iter().chain(guard::tables(&old.name)) {
            let sql = format!("DROP TABLE IF EXISTS temp.{}", quote(&t));
            self.conn.execute_batch(&sql)?;
        }
        if self.has_news(&old.name) {
            return Err(Error::new(format!(
                "this transaction has already changed rows of `{}`, which a watcher will hear \
                 of: commit it first",
                old.name
            )));
        }
        Ok(())
    }

    /// We only look at an existing table, so there is nothing to write.
    fn adopt_again(&self, old: &Rel, new: &Rel, shape: Option<&Shape>) -> Result<()> {
        if shape.is_some_and(|s| *s != Shape::default()) {
            let m = format!(
                "`{}` uses an existing table, which stays as it is: leave out `was`, `drop` and \
                 values",
                new.name
            );
            return Err(Error::new(m));
        }
        self.forget(old)?;
        // Ours, with the old columns.
        let mut names = Vec::new();
        let sql = "SELECT name FROM sqlite_schema WHERE type = 'index' \
                   AND substr(name, 1, length(?1)) = ?1";
        let start = format!("_dl_{}.", old.name);
        self.conn.query(sql, &[start.as_str().into()], &mut |r| {
            names.push(r.get_text(0)?);
            Ok(())
        })?;
        for n in names {
            self.conn
                .execute_batch(&format!("DROP INDEX {}", quote(&n)))?;
        }
        self.create(new)
    }

    /// Where each new column gets its values. Nothing may be lost unseen.
    fn sources_of(&self, old: &Rel, new: &Rel, shape: &Shape, pos: Pos) -> Result<Vec<Source>> {
        let err = |m: String| Err(Error::at(pos, m));
        let find = |name: &str| old.cols.iter().position(|c| c.name == name);
        let mut used: BTreeSet<usize> = BTreeSet::new();
        let mut out = Vec::new();
        for (_, was) in &shape.was {
            let Some(i) = find(was) else {
                return err(format!("`{}` has no column `{was}`", old.name));
            };
            if !used.insert(i) {
                return err(format!("two columns can't both be what `{was}` was"));
            }
        }
        for d in &shape.drop {
            match find(d) {
                None if d == HISTORY && !new.history => {}
                None if d == HISTORY => {
                    return err("`drop history` goes with `no history`".to_string());
                }
                None => return err(format!("`{}` has no column `{d}` to drop", old.name)),
                Some(i) if !used.insert(i) => {
                    return err(format!("`{d}` is both dropped and used"));
                }
                _ => {}
            }
        }
        for c in &new.cols {
            let was = shape.was.iter().find(|w| w.0 == c.name);
            let from = match was {
                Some((_, was)) => find(was),
                None => find(&c.name).filter(|i| used.insert(*i)),
            };
            let place = format!("{}.{}", new.name, c.name);
            let fill = match shape.fill.iter().find(|f| f.0 == c.name) {
                None => None,
                Some((_, v)) => match c.ty.base.coerce(v.clone()) {
                    Some(v) => Some(v),
                    None => {
                        let base = c.ty.base;
                        let m = format!("`{v}` doesn't fit {place}, which is {}", base.name());
                        return err(m + types::hint(base));
                    }
                },
            };
            if from.is_none() && fill.is_none() && !c.nullable {
                return err(format!(
                    "`{}` is new: say what the rows that are there get, as in `= 0`, or make it \
                     optional with `?`. If it had another name, write `{0} was …`",
                    c.name
                ));
            }
            let form = match shape.forms.iter().find(|f| f.0 == c.name) {
                None => None,
                Some((_, f)) => {
                    let form = int_form(f);
                    let ints = from.is_some_and(|i| old.cols[i].ty.base == Base::Int);
                    if form.is_none() || c.ty.base != Base::Time || !ints {
                        return err(format!(
                            "`as` is for ints that become a time: `as unix`, `as unix_ms` or \
                             `as unix_us`, not for {place}"
                        ));
                    }
                    form
                }
            };
            // The rows that are there have a value, or chose to have none. A `= 0` that
            // stays in the program must not change them later.
            let settled = from.is_some_and(|i| c.nullable || !old.cols[i].nullable);
            let fill = fill.filter(|_| !settled);
            out.push(Source { from, fill, form });
        }
        if let Some(i) = (0..old.cols.len()).find(|i| !used.contains(i)) {
            let name = &old.cols[i].name;
            return err(format!(
                "`{name}` is missing: to lose it and all of its values, add `drop {name}`. If \
                 it has another name now, write `… was {name}`"
            ));
        }
        Ok(out)
    }

    /// Refuse if `base[2, 1]` or `emp[7]` in a rule or a constraint would mean another row.
    fn other_key(
        &self,
        rels: &BTreeMap<String, Rel>,
        old: &Rel,
        new: &Rel,
        was: &impl Fn(&Col) -> String,
        kept: &Kept,
        pos: Pos,
    ) -> Result<()> {
        let before: Vec<&String> = old.key.iter().map(|k| &old.cols[*k].name).collect();
        let now: Vec<String> = new.key.iter().map(|k| was(&new.cols[*k])).collect();
        let order = before.iter().zip(&now).all(|(a, b)| *a == b);
        if before.is_empty() || (before.len() == now.len() && order) {
            return Ok(());
        }
        let same = before.len() == now.len() && before.iter().all(|k| now.contains(k));
        let state = &self.state;
        // With other columns in the key, each lookup is about something else.
        let reads = |body: &[Literal]| {
            let mut all = body.iter().flat_map(Literal::atoms);
            all.any(|a| a.name == old.name)
        };
        let rule = state.rules[..kept.rules].iter().find(|r| match same {
            true => by_place(&r.body, &r.head.args, &old.name),
            false => {
                let plain = state.things.rule(rels, r);
                looks_up(&r.body, &r.head.args) && plain.is_ok_and(|p| reads(&p.it.body))
            }
        });
        let denial = state.denials[..kept.denials]
            .iter()
            .find(|(body, _)| match same {
                true => by_place(body, &[], &old.name),
                false => {
                    let plain = state.things.conditions(rels, body);
                    looks_up(body, &[]) && plain.is_ok_and(|p| reads(&p.it))
                }
            });
        let (who, then) = match (rule, denial) {
            (Some(r), _) => (
                format!("`{}` looks", r.head.name),
                "give its rules again in the same program".to_string(),
            ),
            (None, Some((_, src))) => (
                format!("the constraint {src} looks"),
                format!("add `- {src}` to the same program, and declare it again"),
            ),
            _ => return Ok(()),
        };
        let m = format!(
            "{who} up rows of `{}` by its key, which is another one now: {then}",
            old.name
        );
        Err(Error::at(pos, m))
    }

    /// Refuse if a rule or a constraint would silently mean another column. Those after
    /// the first `kept` constraints are from this program, and mean the new columns.
    fn moved(
        &self,
        rels: &BTreeMap<String, Rel>,
        old: &Rel,
        new: &Rel,
        shape: &Shape,
        kept: &Kept,
        pos: Pos,
    ) -> Result<()> {
        let was = |c: &Col| {
            let was = shape.was.iter().find(|w| w.0 == c.name);
            was.map_or(c.name.clone(), |w| w.1.clone())
        };
        self.other_key(rels, old, new, &was, kept, pos)?;
        let mut cols = old.cols.iter().zip(&new.cols);
        // With more columns or fewer, the check of the rules finds it.
        if old.cols.len() != new.cols.len() || cols.all(|(a, b)| a.name == was(b)) {
            return Ok(());
        }
        let by_place = |l: &Literal| {
            let mut atoms = l.atoms().into_iter();
            atoms.any(|a| a.name == old.name && a.args.iter().all(|a| a.column.is_none()))
        };
        let state = &self.state;
        let rule = state.rules[..kept.rules]
            .iter()
            .find(|r| r.body.iter().any(by_place));
        let path = |s: &&crate::store::Store| s.name == old.name && s.path.is_some();
        let path = state.stores.iter().find(path);
        let who = rule.map(|r| r.head.name.clone());
        let denial = state.denials[..kept.denials]
            .iter()
            .find(|d| d.0.iter().any(by_place));
        let (who, then) = match (who.or_else(|| path.map(|s| s.rel())), denial) {
            (Some(who), _) => (
                format!("`{who}`"),
                "name them there, and give its rules in the same program".to_string(),
            ),
            (None, Some((_, src))) => (
                format!("the constraint {src}"),
                format!(
                    "add `- {src}` to the same program, and declare it again with names \
                     for the columns"
                ),
            ),
            _ => return Ok(()),
        };
        let m = format!(
            "{who} reads the columns of `{}` by their places, and this moves them: {then}",
            old.name
        );
        Err(Error::at(pos, m))
    }

    /// Fill new tables from the old ones. Returns whether there was a need.
    fn write_anew(&self, old: &Rel, new: &Rel, from: &[Source]) -> Result<bool> {
        let base = |i: usize| old.cols[i].ty.base;
        let changes = |(i, s): (usize, &Source)| changes_type(old, new, i, s);
        let stays = from.iter().enumerate().all(|(i, s)| s.from == Some(i))
            && old.cols.len() == new.cols.len()
            && table_sql(old, false) == table_sql(new, false)
            && old.indexes == new.indexes;
        if stays && !from.iter().enumerate().any(changes) {
            for c in old.search.iter().filter(|c| !new.search.contains(c)) {
                self.drop_search(&format!("{}.{}", old.name, old.cols[*c].name))?;
            }
            return Ok(false);
        }
        self.forget(old)?;
        let keeps_past = old.history && new.history;
        let rename = |table: &str, to: &str| {
            let sql = format!("ALTER TABLE {table} RENAME TO {to}");
            self.conn.execute_batch(&sql)
        };
        rename(&quote(&old.table), OLD)?;
        if keeps_past {
            rename(&past(old), OLD_PAST)?;
            self.create_past(new)?;
        } else if old.history {
            self.forget_history(old)?;
        }
        let tables = &[OLD, OLD_PAST][..1 + usize::from(keeps_past)];

        let mut args: Vec<SqlValue> = Vec::new();
        let mut cols = Vec::new();
        for (i, s) in from.iter().enumerate() {
            let c = &new.cols[i];
            let place = format!("{}.{}", new.name, c.name);
            let mut col = match s.from {
                None => "NULL".to_string(),
                Some(f) => format!("t.{}", quote(&old.cols[f].sql)),
            };
            if changes((i, s)) {
                self.convert(
                    tables,
                    &col,
                    base(s.from.unwrap_or(0)),
                    c.ty.base,
                    i,
                    s.form,
                )
                .map_err(|e| Error {
                    message: format!("{place}: {}", e.message),
                    ..e
                })?;
                col = format!(
                    "(SELECT m.new FROM {} AS m WHERE m.old = {col})",
                    converted(i)
                );
            }
            if let Some(v) = &s.fill {
                args.push(v.to_sql());
                col = format!("coalesce({col}, ?{})", args.len());
            } else if !c.nullable && s.from.is_some_and(|f| old.cols[f].nullable) {
                for t in tables {
                    let sql = format!("SELECT 1 FROM {t} AS t WHERE {col} IS NULL LIMIT 1");
                    if self.number(&sql, &[])?.is_some() {
                        return Err(Error::new(format!(
                            "{place} is null in some rows{}: say what they get, as in `= 0`",
                            if *t == OLD { "" } else { " of the past" }
                        )));
                    }
                }
            }
            cols.push(col);
        }

        self.conn.execute_batch(&table_sql(new, false))?;
        let names: Vec<String> = new.cols.iter().map(|c| quote(&c.sql)).collect();
        let (names, all) = (names.join(", "), cols.join(", "));
        let (tx, old_tx) = match (new.history, old.history) {
            (false, _) => ("", ""),
            (true, false) => (", _dl_tx", ", NULL"),
            (true, true) => (", _dl_tx", ", t._dl_tx"),
        };
        // Without the column that told them apart, two rows are one. It has been there
        // since the first of them, which is null for the first load.
        let merges = new.key.is_empty() || !keeps_apart(old, new, from);
        let (since, end) = match merges {
            false => (old_tx, String::new()),
            true => {
                let all: Vec<String> = (1..=cols.len()).map(|i| i.to_string()).collect();
                let since = match new.history && old.history {
                    true => ", CASE WHEN count(*) = count(t._dl_tx) THEN min(t._dl_tx) END",
                    false => old_tx,
                };
                (since, format!(" GROUP BY {}", all.join(", ")))
            }
        };
        let table = quote(&new.table);
        let sql =
            format!("INSERT INTO {table} ({names}{tx}) SELECT {all}{since} FROM {OLD} AS t{end}");
        if let Err(e) = self.conn.execute(&sql, &args) {
            let e = Error::from(e);
            return Err(match e.message.contains("UNIQUE constraint failed") {
                true => self.same_key(new, &cols, &args)?,
                false => e,
            });
        }
        if keeps_past {
            let sql = format!(
                "INSERT INTO {} ({names}, _dl_since, _dl_until) \
                 SELECT {all}, t._dl_since, t._dl_until FROM {OLD_PAST} AS t \
                 ORDER BY t._dl_until",
                past(new)
            );
            self.conn.execute(&sql, &args)?;
            if !new.key.is_empty() && merges {
                self.check_past(new)?;
            }
        }
        for t in tables {
            self.conn.execute_batch(&format!("DROP TABLE {t}"))?;
        }
        for i in (0..from.len()).filter(|i| changes((*i, &from[*i]))) {
            let sql = format!("DROP TABLE {}", converted(i));
            self.conn.execute_batch(&sql)?;
        }
        self.create_indexes(new)?;
        if new.history && !old.history {
            self.create_past(new)?;
            self.start_history(new)?;
        }
        Ok(true)
    }

    /// List the values of a column, each with what it is as the new type.
    fn convert(
        &self,
        tables: &[&str],
        col: &str,
        old: Base,
        new: Base,
        i: usize,
        form: Option<Form>,
    ) -> Result<()> {
        let one = |t: &&str| format!("SELECT {col} FROM {t} AS t WHERE {col} IS NOT NULL");
        // Without repeats.
        let mut all: Vec<String> = tables.iter().map(one).collect();
        all.push(all[0].clone());
        let (mut pairs, mut bad) = (Vec::new(), None);
        self.conn.query(&all.join(" UNION "), &[], &mut |r| {
            let raw = r.get_value(0)?;
            let v = value(raw.clone(), old);
            match convert(&v, new, form) {
                Some(new) => pairs.extend([raw, new.to_sql()]),
                None => {
                    bad.get_or_insert(v);
                }
            }
            Ok(())
        })?;
        if let Some(v) = bad {
            let mut m = format!("`{v}`, {}, can't become {}", old.name(), new.name());
            if (old, new) == (Base::Int, Base::Time) {
                m += ": say what the ints count, as in `time as unix`";
            }
            return Err(Error::new(m));
        }
        let table = converted(i);
        // Of the same type, or looking a value up would read all of them.
        self.conn.execute_batch(&format!(
            "DROP TABLE IF EXISTS {table}; CREATE TEMP TABLE {} (old {} PRIMARY KEY, new)",
            table.trim_start_matches("temp."),
            old.sql()
        ))?;
        self.insert_rows(&table, 2, &pairs)
    }

    /// The error for rows that the new key doesn't keep apart.
    fn same_key(&self, rel: &Rel, cols: &[String], args: &[SqlValue]) -> Result<Error> {
        let all = cols.iter().enumerate();
        let all: Vec<String> = all.map(|(i, c)| format!("{c} AS c{i}")).collect();
        let keys: Vec<String> = rel.key.iter().map(|k| format!("c{k}")).collect();
        let (all, keys) = (all.join(", "), keys.join(", "));
        let sql = format!(
            "SELECT {keys} FROM (SELECT DISTINCT {all} FROM {OLD} AS t) \
             GROUP BY {keys} HAVING count(*) > 1 LIMIT 1"
        );
        let mut found = Vec::new();
        self.conn.query(&sql, args, &mut |r| {
            for (i, k) in rel.key.iter().enumerate() {
                found.push(value(r.get_value(i)?, rel.cols[*k].ty.base));
            }
            Ok(())
        })?;
        Ok(Error::new(format!(
            "`{}` would have two rows with key {}",
            rel.name,
            key_text(rel, &found)
        )))
    }

    /// `as of` shows one moment, so there two rows can't have one key.
    fn check_past(&self, rel: &Rel) -> Result<()> {
        let cols: Vec<String> = rel.cols.iter().map(|c| quote(&c.sql)).collect();
        let (all, n) = (cols.join(", "), cols.len());
        let mut order: Vec<String> = rel.key.iter().map(|k| (k + 1).to_string()).collect();
        order.push((n + 1).to_string());
        let sql = format!(
            "SELECT {all}, coalesce(_dl_tx, 0) AS since, {} AS until FROM {} \
             UNION ALL SELECT {all}, coalesce(_dl_since, 0), _dl_until FROM {} ORDER BY {}",
            i64::MAX,
            quote(&rel.table),
            past(rel),
            order.join(", ")
        );
        let key = |row: &[SqlValue]| -> Vec<SqlValue> {
            rel.key.iter().map(|k| row[*k].clone()).collect()
        };
        let mut last: Option<(Vec<SqlValue>, i64)> = None;
        let mut bad = None;
        self.conn.query(&sql, &[], &mut |r| {
            let mut row = Vec::with_capacity(n);
            for i in 0..n {
                row.push(r.get_value(i)?);
            }
            let (since, mut until) = (r.get_i64(n)?, r.get_i64(n + 1)?);
            if let Some((before, end)) = last.take() {
                if since < end && key(&before) == key(&row) {
                    // Equal ones are one row.
                    if before != row && bad.is_none() {
                        bad = Some(key(&row));
                    }
                    until = until.max(end);
                }
            }
            last = Some((row, until));
            Ok(())
        })?;
        let Some(key) = bad else { return Ok(()) };
        let key = key.into_iter().zip(&rel.key);
        let key: Vec<Value> = key.map(|(v, k)| value(v, rel.cols[*k].ty.base)).collect();
        Err(Error::new(format!(
            "`{}` had two rows with key {} in the past, which `as of` couldn't show. To forget \
             the past, change it to `no history drop history` first",
            rel.name,
            key_text(rel, &key)
        )))
    }
}

fn changes_type(old: &Rel, new: &Rel, i: usize, s: &Source) -> bool {
    s.from
        .is_some_and(|f| old.cols[f].ty.base != new.cols[i].ty.base)
}

/// Whether rows with different keys still have different ones afterwards.
fn keeps_apart(old: &Rel, new: &Rel, from: &[Source]) -> bool {
    let exact = |n: &&usize| !changes_type(old, new, **n, &from[**n]);
    let kept: Vec<Option<usize>> = new
        .key
        .iter()
        .filter(exact)
        .map(|n| from[*n].from)
        .collect();
    !old.key.is_empty() && old.key.iter().all(|k| kept.contains(&Some(*k)))
}

fn key_text(rel: &Rel, key: &[Value]) -> String {
    let one = |(k, v): (&usize, &Value)| format!("{}: {v}", rel.cols[*k].name);
    let all: Vec<String> = rel.key.iter().zip(key).map(one).collect();
    all.join(", ")
}

/// `v` as another type, if that says exactly the same.
fn convert(v: &Value, to: Base, form: Option<Form>) -> Option<Value> {
    let whole = |r: f64| (r.fract() == 0.0 && r.abs() < 9e18).then_some(r as i64);
    let new = match (v, to) {
        (v, Base::Text) => Value::Text(v.to_string()),
        (Value::Text(s), Base::Int) => Value::Int(s.parse().ok()?),
        (Value::Text(s), Base::Real) => Value::Real(s.parse().ok()?),
        (Value::Text(s), Base::Bool) => Value::Bool(s.parse().ok()?),
        (Value::Text(s), to) => types::parse(to, s)?,
        (Value::Int(n), Base::Real) if whole(*n as f64) == Some(*n) => Value::Real(*n as f64),
        (Value::Int(n), Base::Time) => {
            let by = match form? {
                Form::Seconds => 1_000_000,
                Form::Millis => 1000,
                _ => 1,
            };
            Value::Time(n.checked_mul(by)?)
        }
        (Value::Int(n @ (0 | 1)), Base::Bool) => Value::Bool(*n == 1),
        (Value::Bool(b), Base::Int) => Value::Int(i64::from(*b)),
        (Value::Real(r), Base::Int) => Value::Int(whole(*r)?),
        (Value::Date(n), Base::Time) => Value::Time(n * types::DAY),
        (Value::Time(n), Base::Date) if n % types::DAY == 0 => Value::Date(n / types::DAY),
        (Value::Uuid(b), Base::Bytes) => Value::Bytes(b.to_vec()),
        (Value::Bytes(b), Base::Uuid) => Value::Uuid(b.as_slice().try_into().ok()?),
        _ => return None,
    };
    // Dates have limits, and a real isn't infinite.
    match to.coerce(new)? {
        Value::Real(r) if !r.is_finite() => None,
        v => Some(v),
    }
}
