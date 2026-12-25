// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! `.store reach`: keep a relation's rows instead of working them out for
//! every query.
//!
//! Its table is filled when a query first needs it. Next to it we note what it
//! was made from: the rules, and a hash of the rows they read. Those are
//! compared once each time the database is opened, because another program may
//! have written to it in between. The hash is kept as well, and `seal.rs` tells
//! whether it still holds, so that we needn't read the rows for it.
//!
//! What this one writes, `follow` takes into the table if it can. Otherwise the
//! note doesn't fit the facts any more, and the next query fills it again. The
//! note and the table always belong together.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use sql_traits::conn::{SqlConn, SqlError, SqlRow, SqlValue};

use crate::ast::Path;
use crate::check::{all_name, Col, IrAtom, IrRule, Rel, Schema, Type, L, T};
use crate::compile::{compile, quote, STORE};
use crate::db::{reads, Db};
use crate::error::{Error, Pos, Result};
use crate::follow::{gone_table, groups_table, Changed};
use crate::idle::Indexes;
use crate::types::Form;

/// Change this when stored rows made by an older version would be wrong.
const VERSION: i64 = 3;

pub(crate) const CATALOG: &str = "CREATE TABLE IF NOT EXISTS _dl_stored (
    rel TEXT PRIMARY KEY, rules INTEGER NOT NULL, data INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS _dl_rows (rel TEXT PRIMARY KEY, source INTEGER NOT NULL,
    hash INTEGER NOT NULL, n INTEGER NOT NULL)";

/// A `.store` directive.
#[derive(Clone, Debug)]
pub(crate) struct Store {
    pub name: String,
    pub path: Option<Path>,
    pub pos: Pos,
    /// Rules add to the facts of this relation. Known when the rules are.
    pub all: bool,
}

impl Store {
    pub fn new(name: String, path: Option<Path>, pos: Pos) -> Store {
        Store {
            name,
            path,
            pos,
            all: false,
        }
    }

    /// As a program writes it, such as `parent+`.
    pub fn shown(&self) -> String {
        format!("{}{}", self.name, self.path.map_or("", Path::sign))
    }

    /// The relation's full name.
    pub fn rel(&self) -> String {
        match self.all {
            true => all_name(&self.name),
            false => self.shown(),
        }
    }

    pub fn same(&self, other: &Store) -> bool {
        (&self.name, self.path) == (&other.name, other.path)
    }
}

/// What we know since the database was opened.
#[derive(Clone, Default)]
pub(crate) struct Known {
    /// Stored relations whose rows are right.
    pub ready: RefCell<BTreeSet<String>>,
    /// Those that we looked at. If they aren't ready, they are out of date.
    pub checked: RefCell<BTreeSet<String>>,
    /// Of the rows of relations, and how many there are, before `changes`.
    pub hashes: RefCell<BTreeMap<String, (i64, usize)>>,
    /// Those that are in `_dl_rows`, as far as we know.
    pub kept: RefCell<BTreeMap<String, (i64, usize)>>,
    /// Relations with triggers that are as we made them.
    pub sealed: RefCell<BTreeSet<String>>,
    /// `PRAGMA schema_version` when they were.
    pub sealed_at: Cell<i64>,
    /// What was done since then to relations that ready results read.
    pub changes: RefCell<BTreeMap<String, Arc<Changed>>>,
    /// How many results followed changes, and how many were made.
    pub followed: Cell<usize>,
    pub made: Cell<usize>,
    /// Indexes for `match` that were up to date when we first looked.
    pub fresh: RefCell<BTreeSet<String>>,
    pub made_indexes: RefCell<Indexes>,
}

impl Known {
    pub fn restore(&self, old: &Known) {
        self.ready.replace(old.ready.borrow().clone());
        self.checked.replace(old.checked.borrow().clone());
        self.hashes.replace(old.hashes.borrow().clone());
        self.kept.replace(old.kept.borrow().clone());
        self.sealed.replace(old.sealed.borrow().clone());
        self.sealed_at.set(old.sealed_at.get());
        self.changes.replace(old.changes.borrow().clone());
        self.fresh.replace(old.fresh.borrow().clone());
        self.made_indexes.replace(old.made_indexes.borrow().clone());
    }

    pub fn rules_changed(&self) {
        self.ready.borrow_mut().clear();
        self.checked.borrow_mut().clear();
        for rel in self.changes.take().keys() {
            self.hashes.borrow_mut().remove(rel);
        }
    }
}

pub(crate) fn table(rel: &str) -> String {
    format!("{STORE}{rel}")
}

/// A rule that reads all of `rel`.
pub(crate) fn all_of(schema: &Schema, rel: &str) -> IrRule {
    let vars: Vec<T> = (0..types(schema, rel).len())
        .map(|i| T::Var(format!("C{i}")))
        .collect();
    IrRule {
        body: vec![L::Is(IrAtom {
            rel: rel.to_string(),
            args: vars.iter().cloned().map(Some).collect(),
        })],
        head: vars,
        aggs: Vec::new(),
    }
}

/// Of the columns of any relation.
pub(crate) fn types(schema: &Schema, rel: &str) -> Vec<Type> {
    match schema.rels.get(rel) {
        Some(r) => r.cols.iter().map(|c| c.ty.clone()).collect(),
        None => schema.derived.get(rel).cloned().unwrap_or_default(),
    }
}

/// The stored rows of `rel`, seen as a relation that holds facts.
pub(crate) fn saved(schema: &Schema, rel: &str) -> Rel {
    let types = types(schema, rel);
    let merge = schema.merge(rel).map(|m| m.0);
    // Of a sum or count, there is one row for each group.
    let rules = schema.rules.get(rel).and_then(|r| r.first());
    let sums = |i: usize| rules.is_some_and(|r| matches!(r.aggs.get(i), Some(Some(_))));
    let key = (0..types.len()).filter(|i| Some(*i) != merge && !sums(*i));
    let key: Vec<usize> = key.collect();
    let col = |(i, ty): (usize, &Type)| Col {
        name: format!("c{i}"),
        sql: format!("c{i}"),
        ty: ty.clone(),
        nullable: false,
        loose: false,
        numeric: false,
        form: Form::Own,
        target: None,
    };
    let mut indexes = vec![key.clone()];
    let first = key.first().copied();
    indexes.extend(
        (0..types.len())
            .filter(|i| Some(*i) != first)
            .map(|i| vec![i]),
    );
    Rel {
        then: None,
        copied: false,
        name: rel.to_string(),
        cols: types.iter().enumerate().map(col).collect(),
        key,
        merge: None,
        table: table(rel),
        adopted: false,
        history: false,
        frozen: true,
        unique: true,
        search: Vec::new(),
        indexes,
    }
}

/// Every `.store` must name rules.
pub(crate) fn check(schema: &Schema, stores: &[Store]) -> Result<()> {
    for (i, s) in stores.iter().enumerate() {
        let rel = s.rel();
        if schema.stored(&rel).is_some() {
            let m = format!("`{rel}` holds facts, so it is stored already");
            return Err(Error::at(s.pos, m));
        }
        if !schema.rules.contains_key(&rel) {
            return Err(Error::at(s.pos, format!("there are no rules for `{rel}`")));
        }
        let same = |o: &&Store| o.rel().eq_ignore_ascii_case(&rel);
        if let Some(o) = stores[..i].iter().find(same) {
            let m = format!("`{}` and `{}` differ only in case", s.shown(), o.shown());
            return Err(Error::at(s.pos, m));
        }
    }
    Ok(())
}

fn hash_value(v: SqlValue, h: &mut DefaultHasher) {
    match v {
        SqlValue::Null => 0u8.hash(h),
        SqlValue::Integer(n) => (1u8, n).hash(h),
        SqlValue::Real(x) => (2u8, x.to_bits()).hash(h),
        SqlValue::Text(s) => (3u8, s).hash(h),
        SqlValue::Blob(b) => (4u8, b).hash(h),
    }
}

/// Of a row that has just these columns.
pub(crate) fn row_hash(r: &dyn SqlRow) -> std::result::Result<DefaultHasher, SqlError> {
    let mut h = DefaultHasher::new();
    for i in 0..r.column_count() {
        hash_value(r.get_value(i)?, &mut h);
    }
    Ok(h)
}

/// The same, of a row that was read before.
pub(crate) fn values_hash(row: &[SqlValue]) -> i64 {
    let mut h = DefaultHasher::new();
    row.iter().for_each(|v| hash_value(v.clone(), &mut h));
    h.finish() as i64
}

pub(crate) fn hash(v: impl Hash) -> i64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish() as i64
}

impl<C: SqlConn> Db<C> {
    /// The schema for reading `rule`, in which stored relations are tables, and
    /// those relations. Fills those that need it.
    pub(crate) fn with_stores(
        &self,
        schema: &Arc<Schema>,
        rule: &IrRule,
    ) -> Result<(Arc<Schema>, Vec<String>)> {
        self.stores_for(schema, rule, &mut Vec::new())
    }

    /// `busy`: those being filled, which have to use their rules.
    pub(crate) fn stores_for(
        &self,
        schema: &Arc<Schema>,
        rule: &IrRule,
        busy: &mut Vec<String>,
    ) -> Result<(Arc<Schema>, Vec<String>)> {
        let mut found = Vec::new();
        if self.state.stores.is_empty() {
            return Ok((Arc::clone(schema), found));
        }
        let mut out = (**schema).clone();
        let names: Vec<String> = self.state.stores.iter().map(Store::rel).collect();
        let (mut open, mut seen) = (vec![rule], BTreeSet::new());
        while let Some(r) = open.pop() {
            for l in &r.body {
                let (L::Is(a) | L::Not(a)) = l else { continue };
                if !seen.insert(a.rel.as_str()) {
                    continue;
                }
                if !names.contains(&a.rel) || busy.contains(&a.rel) {
                    open.extend(schema.rules.get(&a.rel).into_iter().flatten());
                    continue;
                }
                self.fill(schema, &a.rel, busy)?;
                out.rules.remove(&a.rel);
                out.derived.remove(&a.rel);
                out.groups.remove(&a.rel);
                for g in out.groups.values_mut() {
                    g.retain(|n| *n != a.rel);
                }
                out.rels.insert(a.rel.clone(), saved(schema, &a.rel));
                found.push(a.rel.clone());
            }
        }
        Ok((Arc::new(out), found))
    }

    pub(crate) fn fill_stores(&self, schema: &Arc<Schema>, stores: &[String]) -> Result<()> {
        for s in stores {
            self.fill(schema, s, &mut Vec::new())?;
        }
        Ok(())
    }

    fn fill(&self, schema: &Arc<Schema>, name: &str, busy: &mut Vec<String>) -> Result<()> {
        self.follow()?;
        if self.known.ready.borrow().contains(name) {
            return Ok(());
        }
        let all = all_of(schema, name);
        if !self.is_right(schema, name)? {
            let (rules, data) = self.made_from(schema, name)?;
            self.drop_store(name)?;
            self.known.made.set(self.known.made.get() + 1);
            self.store_changed(schema, name, None);
            let rel = saved(schema, name);
            busy.push(name.to_string());
            let inner = self.stores_for(schema, &all, busy);
            busy.pop();
            let (inner, _) = inner?;
            let cols: Vec<String> = rel
                .cols
                .iter()
                .map(|c| format!("{} {} NOT NULL", c.sql, c.ty.base.sql()))
                .collect();
            let names: Vec<&str> = rel.cols.iter().map(|c| c.sql.as_str()).collect();
            let key: Vec<&str> = rel.key.iter().map(|i| names[*i]).collect();
            // As the temporary table of a recursion, to go on with it later.
            let merge = schema.merge(name).is_some();
            let round = if merge {
                ", r INTEGER NOT NULL DEFAULT 0"
            } else {
                ""
            };
            let unique = match key.is_empty() {
                true => ", one INTEGER NOT NULL DEFAULT 1, UNIQUE (one)".to_string(),
                false => format!(", UNIQUE ({})", key.join(", ")),
            };
            let table = quote(&rel.table);
            self.conn.execute_batch(&format!(
                "CREATE TABLE {table} ({}{round}{unique}) STRICT",
                cols.join(", ")
            ))?;
            if merge {
                let index = quote(&format!("_dl_{name}.r"));
                self.conn
                    .execute_batch(&format!("CREATE INDEX {index} ON {table} (r)"))?;
            }
            let mut plan = compile(&inner, &all, &self.ways(self.push), false);
            self.add_indexes(&inner, &plan, &[])?;
            let insert = format!("INSERT INTO {table} ({}) ", names.join(", "));
            plan.each(&|p| p.query.text.insert_str(0, &insert));
            let mut used = BTreeSet::new();
            self.run_plan(&plan, HashMap::new(), &[], &mut used, &mut |_| Ok(()))?;
            for cols in &rel.indexes[1..] {
                self.index(&rel, cols, false)?;
            }
            self.wrote();
            let sql = "INSERT INTO _dl_stored VALUES (?, ?, ?)";
            self.conn
                .execute(sql, &[name.into(), rules.into(), data.into()])?;
        }
        self.known.ready.borrow_mut().insert(name.to_string());
        Ok(())
    }

    pub(crate) fn drop_store(&self, name: &str) -> Result<()> {
        self.forget_indexes(name)?;
        self.known.ready.borrow_mut().remove(name);
        Arc::make_mut(&mut self.indexed.borrow_mut()).retain(|i| i.0 != name);
        let sql = format!("DROP TABLE IF EXISTS {}", quote(&table(name)));
        self.conn.execute_batch(&sql)?;
        // The next one may have other columns.
        for t in [gone_table(name), groups_table(name)] {
            let sql = format!("DROP TABLE IF EXISTS temp.{}", quote(&t));
            self.conn.execute_batch(&sql)?;
        }
        self.wrote();
        let sql = "DELETE FROM _dl_stored WHERE rel = ?";
        self.conn.execute(sql, &[name.into()])?;
        Ok(())
    }

    /// Whether its table is there, made with these rules from these rows.
    pub(crate) fn is_right(&self, schema: &Schema, name: &str) -> Result<bool> {
        let mut made = None;
        let sql = "SELECT rules, data FROM _dl_stored WHERE rel = ?";
        self.conn.query_cached(sql, &[name.into()], &mut |r| {
            made = Some((r.get_i64(0)?, r.get_i64(1)?));
            Ok(())
        })?;
        // Without one, there is no need to read any rows.
        Ok(made.is_some() && made == Some(self.made_from(schema, name)?))
    }

    /// Hashes of the rules that `name` is made with, and of the rows they read.
    fn made_from(&self, schema: &Schema, name: &str) -> Result<(i64, i64)> {
        let (mut open, mut seen) = (vec![name], BTreeSet::new());
        let mut text = format!("{VERSION}");
        while let Some(n) = open.pop() {
            if !seen.insert(n) {
                continue;
            }
            text += &format!("\n{n} {:?}", types(schema, n));
            if let Some(r) = schema.stored(n) {
                text += &format!(" {:?}", r.table);
                r.cols.iter().for_each(|c| text += &format!(" {:?}", c.sql));
                continue;
            }
            text += &format!(" {:?}", schema.merge(n));
            for r in schema.rules.get(n).into_iter().flatten() {
                text += &format!("\n{r:?}");
                for l in &r.body {
                    if let L::Is(a) | L::Not(a) = l {
                        open.push(&a.rel);
                    }
                }
            }
        }
        Ok((hash(text), self.data_hash(schema, name)?))
    }

    pub(crate) fn data_hash(&self, schema: &Schema, name: &str) -> Result<i64> {
        let mut data = Vec::new();
        for source in schema.sources(&all_of(schema, name)) {
            data.push((source, self.rows_hash(&schema.rels[source])?));
        }
        Ok(hash(data))
    }

    /// The same for the same rows, in whatever order they come.
    fn rows_hash(&self, rel: &Rel) -> Result<i64> {
        if let Some(h) = self.known.hashes.borrow().get(&rel.name) {
            return Ok(h.0);
        }
        let sql = format!("SELECT {} FROM {}", reads(rel, ""), quote(&rel.table));
        if let Some(h) = self.kept_hash(rel, hash(&sql))? {
            debug_assert_eq!(h, self.count_rows(&sql)?, "kept hash of `{}`", rel.name);
            self.known.hashes.borrow_mut().insert(rel.name.clone(), h);
            return Ok(h.0);
        }
        let h = self.count_rows(&sql)?;
        self.tx.scanned.borrow_mut().insert(rel.name.clone());
        self.known.hashes.borrow_mut().insert(rel.name.clone(), h);
        Ok(h.0)
    }

    /// Whether the rows are still those that we know the hash of, if we do.
    pub(crate) fn same_hash(&self, rel: &Rel) -> Result<bool> {
        let known = self.known.hashes.borrow().get(&rel.name).copied();
        let sql = format!("SELECT {} FROM {}", reads(rel, ""), quote(&rel.table));
        Ok(match known {
            Some(h) => h == self.count_rows(&sql)?,
            None => true,
        })
    }

    /// The hash of all rows that `sql` gives, and how many there are.
    fn count_rows(&self, sql: &str) -> Result<(i64, usize)> {
        let (mut sum, mut n) = (0i64, 0);
        self.conn.query(sql, &[], &mut |r| {
            sum = sum.wrapping_add(row_hash(r)?.finish() as i64);
            n += 1;
            Ok(())
        })?;
        Ok((sum, n))
    }

    /// What was kept, if nobody else may have written and it is for all rows of now.
    /// `from`: a hash of how the rows are read.
    fn kept_hash(&self, rel: &Rel, from: i64) -> Result<Option<(i64, usize)>> {
        if self.tx.written.borrow().contains(&rel.name) || !self.is_sealed(rel)? {
            return Ok(None);
        }
        let mut kept = None;
        let sql = "SELECT hash, n FROM _dl_rows WHERE rel = ? AND source = ?";
        self.conn
            .query_cached(sql, &[rel.name.as_str().into(), from.into()], &mut |r| {
                kept = Some((r.get_i64(0)?, r.get_i64(1)?));
                Ok(())
            })?;
        let Some((hash, n)) = kept else {
            return Ok(None);
        };
        let now = self.number(&format!("SELECT count(*) FROM {}", quote(&rel.table)), &[])?;
        Ok((now == Some(n)).then_some((hash, n as usize)))
    }

    /// At the end of a transaction that wrote something, keep the hashes that we have,
    /// and forget those of relations whose rows changed otherwise.
    pub(crate) fn keep_hashes(&self) -> Result<()> {
        let hashes = self.known.hashes.borrow();
        let mut kept = self.known.kept.borrow_mut();
        for rel in self.tx.written.borrow().iter() {
            if !hashes.contains_key(rel) {
                kept.remove(rel);
                let sql = "DELETE FROM _dl_rows WHERE rel = ?";
                self.conn.execute_cached(sql, &[rel.as_str().into()])?;
            }
        }
        for (name, h) in hashes.iter() {
            let Some(rel) = self.state.schema.rels.get(name) else {
                continue;
            };
            if kept.get(name) == Some(h) {
                continue;
            }
            let from = format!("SELECT {} FROM {}", reads(rel, ""), quote(&rel.table));
            let row = [
                name.as_str().into(),
                hash(&from).into(),
                h.0.into(),
                (h.1 as i64).into(),
            ];
            let sql = "INSERT INTO _dl_rows VALUES (?, ?, ?, ?) ON CONFLICT (rel) DO UPDATE \
                       SET source = excluded.source, hash = excluded.hash, n = excluded.n";
            self.conn.execute_cached(sql, &row)?;
            kept.insert(name.clone(), *h);
        }
        Ok(())
    }
}
