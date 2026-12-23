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
//! have written to it in between (while we have it open, it can't).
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
use crate::check::{Col, IrAtom, IrRule, Rel, Schema, Type, L, T};
use crate::compile::{compile, quote, STORE};
use crate::db::Db;
use crate::error::{Error, Pos, Result};

/// Change this when stored rows made by an older version would be wrong.
const VERSION: i64 = 2;

pub(crate) const CATALOG: &str = "CREATE TABLE IF NOT EXISTS _dl_stored (
    rel TEXT PRIMARY KEY, rules INTEGER NOT NULL, data INTEGER NOT NULL)";

/// A `.store` directive.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Store {
    pub name: String,
    pub path: Option<Path>,
    pub pos: Pos,
}

impl Store {
    /// The relation's full name, such as `parent+`.
    pub fn rel(&self) -> String {
        format!("{}{}", self.name, self.path.map_or("", Path::sign))
    }
}

/// What we know since the database was opened.
#[derive(Clone, Default)]
pub(crate) struct Known {
    /// Stored relations whose rows are right.
    pub ready: RefCell<BTreeSet<String>>,
    /// Those that we looked at. If they aren't ready, they are out of date.
    pub checked: RefCell<BTreeSet<String>>,
    /// Of the rows of relations, and how many there are. Without those in `new`.
    pub hashes: RefCell<BTreeMap<String, (i64, usize)>>,
    /// Rows added since then to what ready results read, by rowid.
    pub new: RefCell<BTreeMap<String, Vec<i64>>>,
    /// How many results followed new facts, and how many were made.
    pub followed: Cell<usize>,
    pub made: Cell<usize>,
    /// Indexes for `match` that were up to date when we first looked.
    pub fresh: RefCell<BTreeSet<String>>,
}

impl Known {
    pub fn restore(&self, old: &Known) {
        self.ready.replace(old.ready.borrow().clone());
        self.checked.replace(old.checked.borrow().clone());
        self.hashes.replace(old.hashes.borrow().clone());
        self.new.replace(old.new.borrow().clone());
        self.fresh.replace(old.fresh.borrow().clone());
    }

    pub fn rules_changed(&self) {
        self.ready.borrow_mut().clear();
        self.checked.borrow_mut().clear();
        for rel in self.new.take().keys() {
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

fn types(schema: &Schema, rel: &str) -> Vec<Type> {
    match schema.rels.get(rel) {
        Some(r) => r.cols.iter().map(|c| c.ty.clone()).collect(),
        None => schema.derived.get(rel).cloned().unwrap_or_default(),
    }
}

/// The stored rows of `rel`, seen as a relation that holds facts.
pub(crate) fn saved(schema: &Schema, rel: &str) -> Rel {
    let types = types(schema, rel);
    let merge = schema.merge(rel).map(|m| m.0);
    let key: Vec<usize> = (0..types.len()).filter(|i| Some(*i) != merge).collect();
    let col = |(i, ty): (usize, &Type)| Col {
        name: format!("c{i}"),
        sql: format!("c{i}"),
        ty: ty.clone(),
        nullable: false,
        loose: false,
        is_ref: false,
    };
    let mut indexes = vec![key.clone()];
    let first = key.first().copied();
    indexes.extend(
        (0..types.len())
            .filter(|i| Some(*i) != first)
            .map(|i| vec![i]),
    );
    Rel {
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
            let m = format!("`{rel}` and `{}` differ only in case", o.rel());
            return Err(Error::at(s.pos, m));
        }
    }
    Ok(())
}

/// Of a row that has just these columns.
pub(crate) fn row_hash(r: &dyn SqlRow) -> std::result::Result<DefaultHasher, SqlError> {
    let mut h = DefaultHasher::new();
    for i in 0..r.column_count() {
        match r.get_value(i)? {
            SqlValue::Null => 0u8.hash(&mut h),
            SqlValue::Integer(n) => (1u8, n).hash(&mut h),
            SqlValue::Real(x) => (2u8, x.to_bits()).hash(&mut h),
            SqlValue::Text(s) => (3u8, s).hash(&mut h),
            SqlValue::Blob(b) => (4u8, b).hash(&mut h),
        }
    }
    Ok(h)
}

fn hash(v: impl Hash) -> i64 {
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
            let mut plan = compile(&inner, &all, self.push, false);
            self.add_indexes(&inner, &plan, &[])?;
            let insert = format!("INSERT INTO {table} ({}) ", names.join(", "));
            plan.each(&|p| p.query.text.insert_str(0, &insert));
            let mut used = BTreeSet::new();
            self.run_plan(&plan, HashMap::new(), &[], &mut used, &mut |_| Ok(()))?;
            for cols in &rel.indexes[1..] {
                self.index(&rel, cols, false)?;
            }
            let sql = "INSERT INTO _dl_stored VALUES (?, ?, ?)";
            self.conn
                .execute(sql, &[name.into(), rules.into(), data.into()])?;
        }
        self.known.ready.borrow_mut().insert(name.to_string());
        Ok(())
    }

    pub(crate) fn drop_store(&self, name: &str) -> Result<()> {
        self.known.ready.borrow_mut().remove(name);
        Arc::make_mut(&mut self.indexed.borrow_mut()).retain(|i| i.0 != name);
        let sql = format!("DROP TABLE IF EXISTS {}", quote(&table(name)));
        self.conn.execute_batch(&sql)?;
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
        let cols: Vec<String> = rel.cols.iter().map(|c| quote(&c.sql)).collect();
        let sql = format!("SELECT {} FROM {}", cols.join(", "), quote(&rel.table));
        let (mut sum, mut n) = (0i64, 0);
        self.conn.query(&sql, &[], &mut |r| {
            sum = sum.wrapping_add(row_hash(r)?.finish() as i64);
            n += 1;
            Ok(())
        })?;
        let mut hashes = self.known.hashes.borrow_mut();
        hashes.insert(rel.name.clone(), (sum, n));
        Ok(sum)
    }
}
