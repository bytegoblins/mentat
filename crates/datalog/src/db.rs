// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! A database: relations as tables, rules in a catalog, changes and queries.
//!
//! A relation with history has a column `_dl_tx`, the transaction that added
//! the row, or null for the first load. `_dl_history_<relation>` holds only
//! rows that were changed or deleted, with the transactions between which they
//! were there, so a load that nobody edits costs almost nothing extra.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use sql_traits::conn::{SqlConn, SqlError, SqlRow, SqlValue};

use crate::adopt;
use crate::ast::{Atom, Relation, Rule, Statement, Term, Value};
use crate::check::{self, Base, Rel, Schema, T};
use crate::compile::{compile, index_name, place, quote, Loop, Plan, Sql, Step, BY_ROWID};
use crate::error::{Error, Result};
use crate::follow::Readers;
use crate::parse::parse;
use crate::path::{any_path, expand};
use crate::prepare::Ready;
use crate::search;
use crate::store::{self, Known, Store};
use crate::watch::{Event, NewRows, Watcher};

/// Declarations and rules are stored as source text, and parsed again on open.
const CATALOG: &str = "CREATE TABLE IF NOT EXISTS _dl_source (
    id INTEGER PRIMARY KEY, kind TEXT NOT NULL, name TEXT NOT NULL, source TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS _dl_tx (id INTEGER PRIMARY KEY, at TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS _dl_start (rel TEXT PRIMARY KEY, tx INTEGER NOT NULL)";

/// Rounds after which a recursive rule that calculates is stopped.
const MAX_ROUNDS: usize = 10_000;

/// So few values to start a recursion from are never too many.
const FEW: i64 = 32;

/// Rows per `INSERT`.
const BATCH: usize = 128;

/// The rows a query found, without repeats and in no particular order. A
/// query with no named variables has no columns: one empty row means yes.
#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
}

#[derive(Clone, Default)]
pub(crate) struct State {
    /// Different for all rules and declarations there have been, also those
    /// that were undone.
    pub(crate) id: u64,
    decls: Vec<Relation>,
    rules: Vec<Rule>,
    pub(crate) stores: Vec<Store>,
    pub(crate) readers: Readers,
    pub(crate) schema: Arc<Schema>,
}

impl State {
    /// Work the schema out again, with `paths` from queries.
    fn rebuild(
        &mut self,
        rels: BTreeMap<String, Rel>,
        mut paths: BTreeMap<String, Vec<Rule>>,
    ) -> Result<()> {
        for s in &self.stores {
            if let Some(path) = s.path {
                if rels.get(&s.name).is_some_and(|r| r.cols.len() != 2) {
                    let m = format!(
                        "`{}` doesn't have two columns: write a rule for the path, and store that",
                        s.name
                    );
                    return Err(Error::at(s.pos, m));
                }
                expand(&rels, &mut [any_path(&s.name, path, s.pos)], &mut paths)?;
            }
        }
        static LAST: AtomicU64 = AtomicU64::new(0);
        self.id = LAST.fetch_add(1, Ordering::Relaxed) + 1;
        self.schema = Arc::new(Schema::new(rels, &self.rules, paths)?);
        store::check(&self.schema, &self.stores)?;
        let names: Vec<String> = self.stores.iter().map(Store::rel).collect();
        self.readers = Readers::new(&self.schema, &names);
        Ok(())
    }

    /// The schema with the rules for `paths` that a query needs.
    pub(crate) fn with_paths(&self, paths: BTreeMap<String, Vec<Rule>>) -> Result<Arc<Schema>> {
        if paths.keys().all(|p| self.schema.rules.contains_key(p)) {
            return Ok(Arc::clone(&self.schema));
        }
        let mut state = self.clone();
        state.rebuild(self.schema.rels.clone(), paths)?;
        Ok(state.schema)
    }
}

/// What the open transaction has done to relations with history.
#[derive(Clone, Default)]
pub(crate) struct Tx {
    id: Cell<Option<i64>>,
    /// Relations getting their first rows, which aren't recorded one by one.
    loading: RefCell<BTreeSet<String>>,
    /// Frozen relations, and whether they had rows before.
    frozen: RefCell<BTreeMap<String, bool>>,
    touched: RefCell<BTreeSet<String>>,
}

impl Tx {
    pub(crate) fn restore(&self, old: &Tx) {
        self.id.set(old.id.get());
        self.loading.replace(old.loading.borrow().clone());
        self.frozen.replace(old.frozen.borrow().clone());
        self.touched.replace(old.touched.borrow().clone());
    }
}

pub struct Db<C> {
    pub(crate) conn: C,
    pub(crate) state: Arc<State>,
    pub(crate) push: bool,
    max_rounds: usize,
    pub(crate) limits: search::Limits,
    few: i64,
    /// How many transactions are open, one inside the other.
    pub(crate) depth: Cell<usize>,
    /// The database gave up the open transaction.
    pub(crate) broken: Cell<bool>,
    pub(crate) tx: Tx,
    pub(crate) changed: Cell<usize>,
    /// Indexes that are there, by relation and columns.
    pub(crate) indexed: RefCell<Arc<BTreeSet<(String, Vec<usize>)>>>,
    pub(crate) known: Known,
    /// How many watchers there have been.
    pub(crate) watched: u64,
    pub(crate) watchers: Vec<Watcher>,
    /// What the open transaction did to watched relations.
    pub(crate) events: RefCell<Vec<Event>>,
}

impl<C: SqlConn> Db<C> {
    /// Use the database behind `conn`, adding the catalog table if it is new.
    pub fn open(conn: C) -> Result<Db<C>> {
        conn.execute_batch(CATALOG)?;
        conn.execute_batch(store::CATALOG)?;
        conn.execute_batch(search::CATALOG)?;
        let mut sources = Vec::new();
        let sql = "SELECT source FROM _dl_source ORDER BY id";
        conn.query(sql, &[], &mut |row| {
            sources.push(row.get_text(0)?);
            Ok(())
        })?;
        let mut state = State::default();
        for s in sources {
            for (stmt, _) in parse(&s)? {
                match stmt {
                    Statement::Relation(r) => state.decls.push(r),
                    Statement::Rule(r) => state.rules.push(r),
                    Statement::Store(name, path, pos) => {
                        state.stores.push(Store { name, path, pos });
                    }
                    _ => return Err(Error::new(format!("unexpected catalog entry: {s}"))),
                }
            }
        }
        state.rebuild(relations(&conn, &state.decls)?, BTreeMap::new())?;
        Ok(Db {
            conn,
            state: Arc::new(state),
            push: true,
            max_rounds: MAX_ROUNDS,
            limits: search::LIMITS,
            few: FEW,
            depth: Cell::new(0),
            broken: Cell::new(false),
            tx: Tx::default(),
            changed: Cell::new(0),
            indexed: RefCell::default(),
            known: Known::default(),
            watched: 0,
            watchers: Vec::new(),
            events: RefCell::default(),
        })
    }

    pub fn conn(&self) -> &C {
        &self.conn
    }

    /// Push callers' constants into rules (the default). Answers are the same
    /// without it; tests compare the two.
    #[doc(hidden)]
    pub fn set_pushdown(&mut self, on: bool) {
        self.push = on;
    }

    /// How many times a stored result was brought up to date with new facts,
    /// and how many times one was made. For tests.
    #[doc(hidden)]
    pub fn store_counts(&self) -> (usize, usize) {
        (self.known.followed.get(), self.known.made.get())
    }

    /// How many values a recursion may start from before we compare them with
    /// all there are. For tests, which have few.
    #[doc(hidden)]
    pub fn set_few_starts(&mut self, n: i64) {
        self.few = n;
    }

    /// Recursive rules that calculate, like `n(Y) :- n(X), Y = X + 1.`, can go
    /// on for ever, so they fail after this many rounds (10,000 at first). A
    /// path of `n` steps takes `n` rounds. Other rules always end.
    pub fn set_max_rounds(&mut self, n: usize) {
        self.max_rounds = n;
    }

    /// Run a program and return its queries' answers, in order. If any part
    /// fails, nothing is kept.
    pub fn run(&mut self, src: &str) -> Result<Vec<Answer>> {
        self.run_with(src, &[])
    }

    /// As [`Db::run`], with values for the program's `$name` parameters.
    pub fn run_with(&mut self, src: &str, params: &[(&str, Value)]) -> Result<Vec<Answer>> {
        self.retry(|db| {
            let program = parse(src)?;
            db.atomic(|db| db.program(program, params))
        })
    }

    /// Starting from the caller's values adds in another order, and may add
    /// what the answer doesn't need. So if a number gets too large, and all of
    /// `f` is undone, try without that.
    pub(crate) fn retry<R>(&mut self, mut f: impl FnMut(&mut Self) -> Result<R>) -> Result<R> {
        self.changed.set(0);
        match f(self) {
            Err(e) if self.push && e.message == TOO_LARGE => {
                self.push = false;
                let out = f(self);
                self.push = true;
                out
            }
            out => out,
        }
    }

    /// How many rows the last [`Db::run`] added, changed or deleted. An
    /// existing table without a key may have one fact in several rows, and
    /// each counts.
    pub fn changed(&self) -> usize {
        self.changed.get()
    }

    /// The transactions that changed a relation with history, oldest first:
    /// number, and time in UTC. Use either in `as of`.
    pub fn log(&self) -> Result<Vec<(i64, String)>> {
        let mut out = Vec::new();
        let sql = "SELECT id, at FROM _dl_tx ORDER BY id";
        self.conn.query(sql, &[], &mut |r| {
            out.push((r.get_i64(0)?, r.get_text(1)?));
            Ok(())
        })?;
        Ok(out)
    }

    /// Declarations for the tables in this database that no relation uses yet.
    /// Edit them if needed, then run them.
    pub fn propose(&self) -> Result<String> {
        let used: Vec<&str> = self
            .state
            .schema
            .rels
            .values()
            .map(|r| r.table.as_str())
            .collect();
        adopt::propose(&self.conn, &used)
    }

    /// Add rows, each with a value for every column in declared order. Returns
    /// how many were new.
    pub fn insert(
        &mut self,
        relation: &str,
        rows: impl IntoIterator<Item = Vec<Value>>,
    ) -> Result<usize> {
        let rel = self
            .state
            .schema
            .rels
            .get(relation)
            .cloned()
            .ok_or_else(|| Error::new(format!("unknown relation `{relation}`")))?;
        if rel.merge.is_some() {
            return Err(Error::new(computed(relation)));
        }
        self.atomic(|db| db.insert_all(&rel, rows.into_iter().map(|row| row_values(&rel, row))))
    }

    /// Remove every rule for `name`. Returns how many there were.
    pub fn drop_rules(&mut self, name: &str) -> Result<usize> {
        self.atomic(|db| {
            let state = Arc::make_mut(&mut db.state);
            let n = state.rules.len();
            state.rules.retain(|r| r.head.name != name);
            let n = n - state.rules.len();
            for s in db.state.stores.clone().iter().filter(|s| s.name == name) {
                db.unstore(&s.rel())?;
            }
            let rels = db.state.schema.rels.clone();
            Arc::make_mut(&mut db.state).rebuild(rels, BTreeMap::new())?;
            db.known.rules_changed();
            let sql = "DELETE FROM _dl_source WHERE kind = 'rule' AND name = ?";
            db.conn.execute(sql, &[name.into()])?;
            Ok(n)
        })
    }

    /// Update the statistics the query planner uses. Run it after loading
    /// many rows: without it, joins often start from the largest table.
    pub fn analyze(&self) -> Result<()> {
        Ok(self.conn.execute_batch("ANALYZE")?)
    }

    /// The SQL and the database's plan for a program holding one query.
    pub fn explain(&self, src: &str) -> Result<String> {
        let program = parse(src)?;
        let [(Statement::Query(body, _, _), _)] = program.as_slice() else {
            return Err(Error::new("explain takes one query"));
        };
        let (mut body, mut paths) = (body.clone(), BTreeMap::new());
        expand(&self.state.schema.rels, &mut body, &mut paths)?;
        let schema = self.state.with_paths(paths)?;
        let q = schema.query(&body)?;
        // The database can plan only for tables that exist.
        let saved = self.enter("BEGIN")?;
        let out = (|| {
            let (schema, _) = self.with_stores(&schema, &q.rule)?;
            let plan = compile(&schema, &q.rule, self.push, false);
            self.add_indexes(&schema, &plan, &[])?;
            for s in &plan.setup {
                self.conn.execute_batch(s)?;
            }
            let mut out = Vec::new();
            for s in &plan.steps {
                match s {
                    Step::Search { what, .. } => {
                        let words = match &what.words {
                            T::Const(v) => v.to_string(),
                            T::Param(p) => format!("${p}"),
                            t => format!("{t:?}"),
                        };
                        out.push(format!("Search `{}.{}` for {words}", what.rel, what.col));
                    }
                    Step::Fill(sql) => out.push(format!("Once:\n{}", self.plan(sql)?)),
                    Step::Count { of, .. } => out.push(format!(
                        "If those are more than half of {} in {}, stop and compute all rows.",
                        of.0, of.1
                    )),
                    Step::Loop(l) => {
                        let names: Vec<&str> = l.tables.iter().map(|t| t.1.as_str()).collect();
                        out.push(format!(
                            "Until `{}` has no new rows:",
                            names.join("` and `")
                        ));
                        for (_, sql) in &l.each {
                            out.push(self.plan(sql)?);
                        }
                    }
                }
            }
            if !out.is_empty() {
                out.push("Then:".into());
            }
            out.push(self.plan(&plan.query)?);
            Ok(out.join("\n"))
        })();
        self.back(&saved);
        out
    }

    fn plan(&self, sql: &Sql) -> Result<String> {
        let mut out = sql.text.clone();
        for (name, v) in &sql.consts {
            out += &format!("\n  {name} = {v}");
        }
        let plan = format!("EXPLAIN QUERY PLAN {}", sql.text);
        self.conn.query(&plan, &[], &mut |row| {
            out += &format!("\n{}", row.get_text(3)?);
            Ok(())
        })?;
        Ok(out)
    }

    fn program(
        &mut self,
        program: Vec<(Statement, String)>,
        params: &[(&str, Value)],
    ) -> Result<Vec<Answer>> {
        let (mut statements, mut queries) = (Vec::new(), Vec::new());
        let (mut new_rels, mut sources) = (Vec::new(), Vec::new());
        for (stmt, src) in program {
            match stmt {
                // Repeating a declaration or a rule changes nothing.
                Statement::Relation(r) => {
                    if self.freeze(&r)? {
                        sources.push(("rel", r.name.clone(), src));
                    } else if !self.state.decls.contains(&r) {
                        new_rels.push(r.name.clone());
                        sources.push(("rel", r.name.clone(), src));
                        Arc::make_mut(&mut self.state).decls.push(r);
                    }
                }
                Statement::Rule(r) => {
                    if !self.state.rules.contains(&r) {
                        sources.push(("rule", r.head.name.clone(), src));
                        Arc::make_mut(&mut self.state).rules.push(r);
                    }
                }
                Statement::Store(name, path, pos) => {
                    let s = Store { name, path, pos };
                    if !self.state.stores.contains(&s) {
                        sources.push(("store", s.rel(), src));
                        Arc::make_mut(&mut self.state).stores.push(s);
                    }
                }
                Statement::Query(..) => queries.push(stmt),
                stmt => statements.push(stmt),
            }
        }
        if !sources.is_empty() {
            let rels = relations(&self.conn, &self.state.decls)?;
            Arc::make_mut(&mut self.state).rebuild(rels, BTreeMap::new())?;
            self.known.rules_changed();
        }
        // Queries come last, wherever they stand.
        statements.append(&mut queries);
        let mut paths = BTreeMap::new();
        let mut items = self.items(statements, &mut paths)?;
        let schema = self.state.with_paths(paths)?;
        if !Arc::ptr_eq(&schema, &self.state.schema) {
            // Kept for the next query with these paths. The rules are the same.
            Arc::make_mut(&mut self.state).schema = Arc::clone(&schema);
        }
        for name in new_rels {
            if let Some(rel) = self.state.schema.stored(&name) {
                self.create(rel)?;
            }
        }
        for (kind, name, src) in sources {
            let sql = "INSERT INTO _dl_source (kind, name, source) VALUES (?, ?, ?)";
            self.conn
                .execute(sql, &[kind.into(), name.into(), src.into()])?;
        }

        self.execute(&mut items, &schema, params)
    }

    /// Replace a declaration if only `frozen` or `search` differ.
    fn freeze(&mut self, new: &Relation) -> Result<bool> {
        let decls = &self.state.decls;
        let Some(at) = decls.iter().position(|d| d.name == new.name) else {
            return Ok(false);
        };
        let old = &decls[at];
        let mut same = new.clone();
        same.frozen = old.frozen;
        same.search = old.search.clone();
        if *new == *old || same != *old {
            return Ok(false);
        }
        let no_index = old.search.iter().filter(|c| !new.search.contains(c));
        for c in no_index {
            self.drop_search(&format!("{}.{c}", new.name))?;
        }
        Arc::make_mut(&mut self.state).decls[at] = new.clone();
        let sql = "DELETE FROM _dl_source WHERE kind = 'rel' AND name = ?";
        self.conn.execute(sql, &[new.name.as_str().into()])?;
        Ok(true)
    }

    /// Undo a `.store`.
    fn unstore(&mut self, rel: &str) -> Result<()> {
        Arc::make_mut(&mut self.state)
            .stores
            .retain(|s| s.rel() != rel);
        let sql = "DELETE FROM _dl_source WHERE kind = 'store' AND name = ?";
        self.conn.execute(sql, &[rel.into()])?;
        self.drop_store(rel)
    }

    /// Add relations for the paths that no rule has used yet. They stay until
    /// the rules change, for the next query.
    fn create(&self, rel: &Rel) -> Result<()> {
        if rel.adopted {
            let mut others = self.state.schema.rels.values();
            let own = others.any(|r| !r.adopted && r.table.eq_ignore_ascii_case(&rel.table));
            if own || rel.table.to_ascii_lowercase().starts_with("_dl_") {
                return Err(Error::new(format!(
                    "`{}` can't use the table `{}`, which holds another relation",
                    rel.name, rel.table
                )));
            }
            return adopt::verify(&self.conn, rel);
        }
        let sql = "SELECT count(*) FROM sqlite_schema WHERE lower(name) = lower(?)";
        let mut exists = false;
        self.conn
            .query(sql, &[rel.name.as_str().into()], &mut |r| {
                exists = r.get_i64(0)? > 0;
                Ok(())
            })?;
        if exists {
            return Err(Error::new(format!(
                "the database already has a table called `{0}`. To use it, end the \
                 declaration with: table \"{0}\"",
                rel.name
            )));
        }
        self.conn.execute_batch(&table_sql(rel, false))?;
        // References that don't lead the unique index get their own, so joins
        // can start from either side.
        for cols in &rel.indexes[1..] {
            self.index(rel, cols, false)?;
        }
        if rel.history {
            let cols: Vec<String> = rel
                .cols
                .iter()
                .map(|c| format!("{} {}", quote(&c.sql), c.ty.base.sql()))
                .collect();
            self.conn.execute_batch(&format!(
                "CREATE TABLE {} ({}, _dl_since INTEGER, _dl_until INTEGER NOT NULL)",
                past(rel),
                cols.join(", ")
            ))?;
        }
        Ok(())
    }

    /// Make the indexes a plan names. Those on `shadows` are temporary too.
    pub(crate) fn add_indexes(
        &self,
        schema: &Schema,
        plan: &Plan,
        shadows: &[String],
    ) -> Result<()> {
        self.add_needs(schema, &plan.needs, shadows)
    }

    pub(crate) fn add_needs(
        &self,
        schema: &Schema,
        needs: &BTreeSet<(String, Vec<usize>)>,
        shadows: &[String],
    ) -> Result<()> {
        for (name, cols) in needs {
            let (rel, need) = (&schema.rels[name], (name.clone(), cols.clone()));
            if shadows.contains(name) {
                self.index(rel, cols, true)?;
            } else if !self.indexed.borrow().contains(&need) {
                self.index(rel, cols, false)?;
                Arc::make_mut(&mut self.indexed.borrow_mut()).insert(need);
            }
        }
        Ok(())
    }

    pub(crate) fn index(&self, rel: &Rel, cols: &[usize], temp: bool) -> Result<()> {
        let names: Vec<&str> = cols.iter().map(|i| rel.cols[*i].name.as_str()).collect();
        let index = index_name(&rel.name, &names);
        let cols: Vec<String> = cols.iter().map(|i| rel.cols[*i].exact()).collect();
        let (table, cols) = (quote(&rel.table), cols.join(", "));
        let temp = if temp { "temp." } else { "" };
        let sql = format!("CREATE INDEX IF NOT EXISTS {temp}{index} ON {table} ({cols})");
        Ok(self.conn.execute_batch(&sql)?)
    }

    /// One number, or nothing if there is no row or it is null.
    pub(crate) fn number(&self, sql: &str, args: &[SqlValue]) -> Result<Option<i64>> {
        let mut n = None;
        self.conn.query_cached(sql, args, &mut |r| {
            n = r.get_opt_i64(0)?;
            Ok(())
        })?;
        Ok(n)
    }

    /// This transaction's number, if changes to `rel` are recorded. They
    /// aren't while it gets its first rows.
    fn stamp(&self, rel: &Rel) -> Result<Option<i64>> {
        if !rel.history {
            return Ok(None);
        }
        let id = match self.tx.id.get() {
            Some(id) => id,
            None => {
                let last = self.number("SELECT max(id) FROM _dl_tx", &[])?;
                last.unwrap_or(0) + 1
            }
        };
        self.tx.id.set(Some(id));
        if self.tx.loading.borrow().contains(&rel.name) {
            return Ok(None);
        }
        if self.start(rel)?.is_none() {
            self.tx.loading.borrow_mut().insert(rel.name.clone());
            return Ok(None);
        }
        Ok(Some(id))
    }

    /// The transaction of `rel`'s first load.
    fn start(&self, rel: &Rel) -> Result<Option<i64>> {
        let sql = "SELECT tx FROM _dl_start WHERE rel = ?";
        self.number(sql, &[rel.name.as_str().into()])
    }

    /// Call before writing to `rel`, and `touch` after.
    fn before(&self, rel: &Rel) -> Result<()> {
        if rel.frozen && !self.tx.frozen.borrow().contains_key(&rel.name) {
            let sql = format!("SELECT 1 FROM {} LIMIT 1", quote(&rel.table));
            let had = self.number(&sql, &[])?.is_some();
            self.tx.frozen.borrow_mut().insert(rel.name.clone(), had);
        }
        self.check_stores(rel)
    }

    fn touch(&self, rel: &Rel, rows: usize) -> Result<()> {
        if rows > 0 && rel.frozen && self.tx.frozen.borrow().get(&rel.name) != Some(&false) {
            let m = format!(
                "`{}` is frozen, so its rows can't change: to allow that, declare it again \
                 without `frozen`",
                rel.name
            );
            return Err(Error::new(m));
        }
        self.changed.set(self.changed.get() + rows);
        if rows > 0 && rel.history {
            self.tx.touched.borrow_mut().insert(rel.name.clone());
        }
        Ok(())
    }

    /// Record the transaction, if it changed anything, and return its number.
    pub(crate) fn finish_tx(&self) -> Result<Option<i64>> {
        let touched = self.tx.touched.borrow();
        let (Some(id), false) = (self.tx.id.get(), touched.is_empty()) else {
            return Ok(None);
        };
        let sql = "INSERT INTO _dl_tx VALUES (?, strftime('%Y-%m-%d %H:%M:%f', 'now'))";
        self.conn.execute_cached(sql, &[id.into()])?;
        for rel in touched.intersection(&self.tx.loading.borrow()) {
            let sql = "INSERT INTO _dl_start VALUES (?, ?)";
            self.conn.execute(sql, &[rel.as_str().into(), id.into()])?;
        }
        Ok(Some(id))
    }

    /// The relation of a fact.
    pub(crate) fn holds_facts(&self, f: &Atom) -> Result<&Rel> {
        let schema = &self.state.schema;
        let Some(rel) = schema.rels.get(&f.name) else {
            let m = if schema.rules.contains_key(&f.name) {
                format!("`{}` comes from rules, so it can't hold facts", f.name)
            } else {
                let cols = vec!["…: text"; f.args.len()].join(", ");
                format!(
                    "unknown relation `{0}`: declare it first, as in .rel {0}({cols})",
                    f.name
                )
            };
            return Err(Error::at(f.pos, m));
        };
        if rel.merge.is_some() {
            return Err(Error::at(f.pos, computed(&f.name)));
        }
        Ok(rel)
    }

    pub(crate) fn facts(
        &self,
        facts: &[&Atom],
        params: &[(&str, Value)],
        used: &mut BTreeSet<String>,
    ) -> Result<()> {
        let mut by_rel: Vec<(&Rel, Vec<Vec<Value>>)> = Vec::new();
        let mut slot: HashMap<&str, usize> = HashMap::new();
        for f in facts {
            let rel = self.holds_facts(f)?;
            let row = fact_row(rel, f, params, used)?;
            let i = *slot.entry(&rel.name).or_insert_with(|| {
                by_rel.push((rel, Vec::new()));
                by_rel.len() - 1
            });
            by_rel[i].1.push(row);
        }
        for (rel, rows) in by_rel {
            self.insert_all(rel, rows.into_iter().map(Ok))?;
        }
        Ok(())
    }

    /// Returns how many of them are new.
    fn insert_all(
        &self,
        rel: &Rel,
        rows: impl Iterator<Item = Result<Vec<Value>>>,
    ) -> Result<usize> {
        let (mut n, mut batch, mut new) = (0, Vec::new(), None);
        let mut rows = rows.peekable();
        while let Some(row) = rows.next() {
            batch.push(row?);
            if batch.len() < BATCH && rows.peek().is_some() {
                continue;
            }
            let new = match &mut new {
                Some(new) => new,
                None => {
                    self.before(rel)?;
                    new.insert(self.new_rows(rel)?)
                }
            };
            n += self.insert_batch(rel, &batch, new)?;
            batch.clear();
        }
        if let Some(mut new) = new {
            self.index_new(rel, &mut new)?;
        }
        Ok(n)
    }

    fn insert_batch(&self, rel: &Rel, rows: &[Vec<Value>], new: &mut NewRows) -> Result<usize> {
        let table = quote(&rel.table);
        let stamp = self.stamp(rel)?;
        let mut cols = names(rel);
        let same: Vec<String> = rel
            .cols
            .iter()
            .map(|c| format!("{} IS ?", c.exact()))
            .collect();
        let same = same.join(" AND ");
        if !rel.unique {
            let sql = format!(
                "INSERT INTO {table} ({}) SELECT {} WHERE NOT EXISTS \
                 (SELECT 1 FROM {table} WHERE {same})",
                cols.join(", "),
                vec!["?"; cols.len()].join(", ")
            );
            let mut n = 0;
            for r in rows {
                let args: Vec<SqlValue> = r.iter().chain(r).map(to_sql).collect();
                n += self.add(rel, new, true, &sql, &args)?;
            }
            self.touch(rel, n)?;
            return Ok(n);
        }
        let mut row = vec!["?".to_string(); cols.len()];
        if rel.history {
            cols.push("_dl_tx".into());
            row.push("?".into());
        }
        let row = format!("({})", row.join(", "));
        let sql = format!(
            "INSERT INTO {table} ({}) VALUES {} ON CONFLICT ({}) DO NOTHING",
            cols.join(", "),
            vec![row; rows.len()].join(", "),
            conflict_target(rel)
        );
        let mut args: Vec<SqlValue> = Vec::with_capacity(rows.len() * cols.len());
        for r in rows {
            args.extend(r.iter().map(to_sql));
            args.extend(rel.history.then(|| number(stamp)));
        }
        let n = self.add(rel, new, common(rows.len()), &sql, &args)?;
        self.touch(rel, n)?;
        if n < rows.len() && !rel.key.is_empty() {
            // A skipped row is fine only if the same row is already there.
            let sql = format!("SELECT 1 FROM {table} WHERE {same}");
            for r in rows {
                let args: Vec<SqlValue> = r.iter().map(to_sql).collect();
                let mut found = false;
                self.conn.query_cached(&sql, &args, &mut |_| {
                    found = true;
                    Ok(())
                })?;
                if !found {
                    let key: Vec<String> = rel
                        .key
                        .iter()
                        .map(|k| format!("{}: {}", rel.cols[*k].name, r[*k]))
                        .collect();
                    return Err(Error::new(format!(
                        "`{}` already has a different row with key {}",
                        rel.name,
                        key.join(", ")
                    )));
                }
            }
        }
        Ok(n)
    }

    /// Apply a `delete` or an `update`.
    pub(crate) fn change(
        &self,
        ready: &mut Ready<check::Change>,
        schema: &Arc<Schema>,
        params: &[(&str, Value)],
        used: &mut BTreeSet<String>,
    ) -> Result<()> {
        let given = given(&ready.it.params, params, used)?;
        self.before(&ready.it.rel)?;
        let planned = self.planned(
            ready,
            schema,
            |c| &c.rule,
            |c, schema| {
                let mut plan = compile(schema, &c.rule, self.push, true);
                if !c.cols.is_empty() && !one_row(c) {
                    let (new, vals) = new_values(c);
                    let insert = format!("INSERT INTO temp.{new} (id, {vals}) ");
                    plan.each(&|p| p.query.text.insert_str(0, &insert));
                }
                plan
            },
        )?;
        let (c, plan) = (&ready.it, &planned.plan);
        let rel = &c.rel;
        // All of them are found before any changes.
        let table = quote(&rel.table);
        if !c.cols.is_empty() {
            let one = one_row(c);
            let n = if one {
                self.update_one(c, plan, given, params, used)?
            } else {
                self.update(c, plan, given, params, used)?
            };
            if n.is_none() && one {
                let m = format!("`{}` has no row with this key to update", rel.name);
                return Err(Error::at(c.pos, m));
            }
            let n = n.unwrap_or(0);
            if n > 0 {
                self.outdate(&rel.name);
            }
            return self.touch(rel, n);
        }
        let mut rows: Vec<SqlValue> = Vec::new();
        self.run_plan(plan, given, params, used, &mut |row| {
            rows.push(row.get_value(0)?);
            Ok(())
        })?;
        if rows.is_empty() {
            return Ok(());
        }
        let stamp = self.stamp(rel)?;
        let (mut n, mut gone) = (0, Vec::new());
        // Only now, because a `match` in the condition may have made the index.
        let search = self.live(rel)?;
        let followed = self.is_followed(rel, &search);
        for ids in rows.chunks(BATCH) {
            let marks: Vec<String> = (1..=ids.len()).map(|i| format!("?{i}")).collect();
            let cond = format!("rowid IN ({})", marks.join(", "));
            if let Some(tx) = stamp {
                // A row that this transaction added was never there for
                // anyone else.
                let cols = names(rel).join(", ");
                let at = ids.len() + 1;
                let sql = format!(
                    "INSERT INTO {} SELECT {cols}, _dl_tx, ?{at} FROM {table} \
                     WHERE {cond} AND _dl_tx IS NOT ?{at}",
                    past(rel)
                );
                let args: Vec<SqlValue> = ids.iter().cloned().chain([tx.into()]).collect();
                self.execute_sql(common(ids.len()), &sql, &args)?;
            }
            if followed {
                let sql = format!(
                    "SELECT rowid, {} FROM {table} WHERE {cond}",
                    names(rel).join(", ")
                );
                gone.append(&mut self.rows_of(rel, common(ids.len()), &sql, ids)?);
            }
            let sql = format!("DELETE FROM {table} WHERE {cond}");
            n += self.execute_sql(common(ids.len()), &sql, ids)?;
        }
        self.gone(rel, &search, gone)?;
        self.outdate(&rel.name);
        self.touch(rel, n)
    }

    /// The indexes that an update has to follow. It never changes a key, and so
    /// no rowid.
    fn changing(&self, c: &check::Change) -> Result<Vec<usize>> {
        let mut search = self.live(&c.rel)?;
        search.retain(|i| c.cols.contains(i));
        Ok(search)
    }

    /// As `update`, for one row at most. A temporary table would take longer than
    /// the change.
    fn update_one(
        &self,
        c: &check::Change,
        plan: &Plan,
        given: HashMap<String, SqlValue>,
        params: &[(&str, Value)],
        used: &mut BTreeSet<String>,
    ) -> Result<Option<usize>> {
        let rel = &c.rel;
        let mut row = None;
        self.run_plan(plan, given, params, used, &mut |r| {
            let all = (0..=c.cols.len()).map(|i| r.get_value(i));
            row = Some(all.collect::<std::result::Result<Vec<_>, _>>()?);
            Ok(())
        })?;
        let Some(row) = row else { return Ok(None) };
        for (v, i) in row[1..].iter().zip(&c.cols) {
            let col = &rel.cols[*i];
            match v {
                SqlValue::Real(_) if col.ty.base == Base::Int => {
                    return Err(Error::new(TOO_LARGE));
                }
                SqlValue::Null if !col.nullable => return Err(Error::new(NO_NUMBER)),
                _ => {}
            }
        }
        let table = quote(&rel.table);
        let each = |sep: &str| -> Vec<String> {
            let one = |(n, i): (usize, &usize)| {
                let col = match sep {
                    "IS" => rel.cols[*i].exact(),
                    _ => quote(&rel.cols[*i].sql),
                };
                format!("{col} {sep} ?{}", n + 2)
            };
            c.cols.iter().enumerate().map(one).collect()
        };
        let cond = format!("rowid = ?1 AND NOT ({})", each("IS").join(" AND "));
        let stamp = self.stamp(rel)?;
        let at = row.len() + 1;
        let stamped: Vec<SqlValue> = row.iter().cloned().chain([number(stamp)]).collect();
        if stamp.is_some() {
            let sql = format!(
                "INSERT INTO {} SELECT {}, _dl_tx, ?{at} FROM {table} \
                 WHERE {cond} AND _dl_tx IS NOT ?{at}",
                past(rel),
                names(rel).join(", ")
            );
            self.conn.execute_cached(&sql, &stamped)?;
        }
        let search = self.changing(c)?;
        if self.is_followed(rel, &search) {
            let sql = format!(
                "SELECT rowid, {} FROM {table} WHERE {cond}",
                names(rel).join(", ")
            );
            self.gone(rel, &search, self.rows_of(rel, true, &sql, &row)?)?;
        }
        let mut set = each("=");
        if rel.history {
            set.push(format!("_dl_tx = ?{at}"));
        }
        let sql = format!("UPDATE {table} SET {} WHERE {cond}", set.join(", "));
        let args = if rel.history { &stamped } else { &row };
        Ok(Some(self.write(rel, &search, true, &sql, args)?))
    }

    /// Give rows their new values, which `plan` finds next to their rowids.
    /// Returns how many changed, or nothing if there were none to change.
    fn update(
        &self,
        c: &check::Change,
        plan: &Plan,
        given: HashMap<String, SqlValue>,
        params: &[(&str, Value)],
        used: &mut BTreeSet<String>,
    ) -> Result<Option<usize>> {
        let rel = &c.rel;
        let table = quote(&rel.table);
        let (new, vals) = new_values(c);
        // The columns have no type, so values stay as they are.
        // The table stays for the next update, because making one takes longer
        // than changing a row.
        self.conn.execute_batch(&format!(
            "CREATE TEMP TABLE IF NOT EXISTS {new} (id INTEGER PRIMARY KEY, {vals})"
        ))?;
        let new = format!("temp.{new}");
        // In case the last update failed half way.
        self.conn
            .execute_cached(&format!("DELETE FROM {new}"), &[])?;
        self.run_plan(plan, given, params, used, &mut |_| Ok(()))
            .map_err(|e| match e.message.contains("UNIQUE constraint failed") {
                false => e,
                true => Error::at(
                    c.pos,
                    format!(
                        "this gives one row of `{}` two different values: make the condition \
                         narrower",
                        rel.name
                    ),
                ),
            })?;

        let (mut real, mut null) = (vec!["0".to_string()], vec!["0".to_string()]);
        for (v, i) in c.cols.iter().enumerate() {
            let col = &rel.cols[*i];
            if col.ty.base == Base::Int {
                real.push(format!("typeof(v{v}) = 'real'"));
            }
            if !col.nullable {
                null.push(format!("v{v} IS NULL"));
            }
        }
        let mut seen = [0i64; 3];
        let sql = format!(
            "SELECT count(*), max({}), max({}) FROM {new}",
            real.join(" OR "),
            null.join(" OR ")
        );
        self.conn.query(&sql, &[], &mut |r| {
            for (i, n) in seen.iter_mut().enumerate() {
                *n = r.get_opt_i64(i)?.unwrap_or(0);
            }
            Ok(())
        })?;
        let mut changed = None;
        if seen[1] != 0 {
            return Err(Error::new(TOO_LARGE));
        } else if seen[2] != 0 {
            return Err(Error::new(NO_NUMBER));
        } else if seen[0] > 0 {
            let pairs = |sep: &str| -> Vec<String> {
                let pair = |(i, c): (usize, &usize)| {
                    let col = match sep {
                        "IS" => rel.cols[*c].exact(),
                        _ => quote(&rel.cols[*c].sql),
                    };
                    format!("{col} {sep} n.v{i}")
                };
                c.cols.iter().enumerate().map(pair).collect()
            };
            let differs = format!("t.rowid = n.id AND NOT ({})", {
                let same: Vec<String> = pairs("IS").iter().map(|p| format!("t.{p}")).collect();
                same.join(" AND ")
            });
            let stamp = self.stamp(rel)?;
            let old: Vec<String> = names(rel).iter().map(|c| format!("t.{c}")).collect();
            let search = self.changing(c)?;
            if self.is_followed(rel, &search) {
                let sql = format!(
                    "SELECT t.rowid, {} FROM {new} AS n CROSS JOIN {table} AS t {BY_ROWID} WHERE {differs}",
                    old.join(", ")
                );
                self.gone(rel, &search, self.rows_of(rel, true, &sql, &[])?)?;
            }
            if let Some(tx) = stamp {
                let sql = format!(
                    "INSERT INTO {} SELECT {}, t._dl_tx, ?1 FROM {new} AS n \
                     CROSS JOIN {table} AS t {BY_ROWID} WHERE {differs} AND t._dl_tx IS NOT ?1",
                    past(rel),
                    old.join(", ")
                );
                self.conn.execute_cached(&sql, &[tx.into()])?;
            }
            let mut set = pairs("=");
            if rel.history {
                set.push("_dl_tx = ?1".into());
            }
            // Without the `IN`, the database reads the whole table. With `BY_ROWID`
            // it does too, and the `IN` is enough to find the right rows.
            let sql = format!(
                "UPDATE {table} AS t SET {} FROM {new} AS n \
                 WHERE {differs} AND t.rowid IN (SELECT id FROM {new})",
                set.join(", ")
            );
            let args = [number(stamp)];
            let args = &args[..usize::from(rel.history)];
            changed = Some(self.write(rel, &search, true, &sql, args)?);
        }
        self.conn
            .execute_cached(&format!("DELETE FROM {new}"), &[])?;
        Ok(changed)
    }

    /// The last transaction to include in an `as of`.
    fn moment(
        &self,
        at: &Term,
        params: &[(&str, Value)],
        used: &mut BTreeSet<String>,
    ) -> Result<i64> {
        let v = match at {
            Term::Const(v) => v.clone(),
            Term::Param(p) => param(p, params, used)?,
            _ => Value::Null,
        };
        match v {
            Value::Int(n) => {
                let last = self.number("SELECT max(id) FROM _dl_tx", &[])?.unwrap_or(0);
                if n > last {
                    let m = format!("transaction {n} hasn't happened: the last one is {last}");
                    return Err(Error::new(m));
                }
                Ok(n)
            }
            Value::Text(t) => {
                let sql = "SELECT strftime('%Y-%m-%d %H:%M:%f', ?1) IS NOT NULL, \
                           (SELECT max(id) FROM _dl_tx \
                            WHERE at <= strftime('%Y-%m-%d %H:%M:%f', ?1))";
                let mut out = (false, None);
                self.conn.query(sql, &[t.as_str().into()], &mut |r| {
                    out = (r.get_i64(0)? == 1, r.get_opt_i64(1)?);
                    Ok(())
                })?;
                if !out.0 {
                    let m = format!("`{t}` isn't a time: write it as \"2026-12-31 18:00\", in UTC");
                    return Err(Error::new(m));
                }
                Ok(out.1.unwrap_or(0))
            }
            _ => Err(Error::new(
                "`as of` needs a transaction number, or a time in quotes",
            )),
        }
    }

    /// Refuse to look back at a relation without history.
    fn has_past(&self, schema: &Schema, rule: &check::IrRule) -> Result<()> {
        for name in schema.sources(rule) {
            let rel = &schema.rels[name];
            if !rel.history {
                let why = if rel.adopted {
                    "uses an existing table, which others can change"
                } else {
                    "is declared with `no history`"
                };
                let m = format!("`{name}` {why}, so there is no earlier state to look at");
                return Err(Error::new(m));
            }
        }
        Ok(())
    }

    /// Put temporary tables, as they were after transaction `at`, in front of
    /// the relations that `rule` reads and that have changed since.
    fn rewind(&self, schema: &Schema, rule: &check::IrRule, at: i64) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for name in schema.sources(rule) {
            let rel = &schema.rels[name];
            let (table, past) = (quote(name), past(rel));
            let start = match self.start(rel)? {
                Some(s) => s,
                None => {
                    let sql = format!("SELECT 1 FROM main.{table} LIMIT 1");
                    if self.number(&sql, &[])?.is_none() {
                        continue;
                    }
                    // Loaded just now, or by another program.
                    i64::MAX
                }
            };
            if at < start {
                let when = if start == i64::MAX {
                    "has no recorded changes yet".to_string()
                } else {
                    format!("starts at transaction {start}")
                };
                let m = format!("the history of `{name}` {when}, so it can't go back this far");
                return Err(Error::new(m));
            }
            let sql = format!(
                "SELECT EXISTS (SELECT 1 FROM main.{table} WHERE _dl_tx > {at}) \
                 OR EXISTS (SELECT 1 FROM {past} WHERE _dl_until > {at})"
            );
            if self.number(&sql, &[])? != Some(1) {
                continue;
            }
            let cols = names(rel).join(", ");
            self.conn.execute_batch(&table_sql(rel, true))?;
            self.conn.execute_batch(&format!(
                "INSERT INTO temp.{table} ({cols}) \
                 SELECT {cols} FROM main.{table} WHERE _dl_tx IS NULL OR _dl_tx <= {at}"
            ))?;
            self.conn.execute_batch(&format!(
                "INSERT INTO temp.{table} ({cols}) SELECT {cols} FROM {past} \
                 WHERE _dl_until > {at} AND (_dl_since IS NULL OR _dl_since <= {at})"
            ))?;
            for ix in &rel.indexes[1..] {
                self.index(rel, ix, true)?;
            }
            out.push(name.to_string());
        }
        Ok(out)
    }

    pub(crate) fn query(
        &self,
        ready: &mut Ready<check::Query>,
        at: Option<&Term>,
        schema: &Arc<Schema>,
        params: &[(&str, Value)],
        used: &mut BTreeSet<String>,
    ) -> Result<Answer> {
        let given = given(&ready.it.params, params, used)?;
        let shadows = match at {
            None => Vec::new(),
            Some(at) => {
                let rule = &ready.it.rule;
                self.has_past(schema, rule)?;
                self.rewind(schema, rule, self.moment(at, params, used)?)?
            }
        };
        let (past, planned);
        let plan = if shadows.is_empty() {
            planned = self.planned(
                ready,
                schema,
                |q| &q.rule,
                |q, schema| compile(schema, &q.rule, self.push, false),
            )?;
            &planned.plan
        } else {
            // Stored results are about the rows of today.
            let mut plan = compile(schema, &ready.it.rule, self.push, false);
            plan.each(&|p| {
                p.keep = false;
                p.shadows = shadows.clone();
                for s in &mut p.steps {
                    if let Step::Search { what, temp, .. } = s {
                        *temp = shadows.contains(&what.rel);
                    }
                }
            });
            past = plan;
            self.add_indexes(schema, &past, &shadows)?;
            &past
        };
        let q = &ready.it;
        let mut rows = Vec::new();
        let mut bad = None;
        self.run_plan(plan, given, params, used, &mut |row| {
            let mut out = Vec::with_capacity(q.types.len());
            for (i, ty) in q.types.iter().enumerate() {
                let v = value(row.get_value(i)?, *ty);
                match v {
                    // Variables are never null, so a calculation made it.
                    Value::Null => bad = Some(NO_NUMBER),
                    Value::Real(_) if *ty == Base::Int => bad = Some(TOO_LARGE),
                    _ => {}
                }
                out.push(v);
            }
            rows.push(out);
            Ok(())
        })?;
        if let Some(m) = bad {
            return Err(Error::new(m));
        }
        for t in shadows {
            self.conn
                .execute_batch(&format!("DROP TABLE temp.{}", quote(&t)))?;
        }
        Ok(Answer {
            columns: q.columns.clone(),
            rows,
        })
    }

    /// Fill a plan's temporary tables, pass its rows to `f`, and drop them.
    pub(crate) fn run_plan(
        &self,
        plan: &Plan,
        mut given: HashMap<String, SqlValue>,
        params: &[(&str, Value)],
        used: &mut BTreeSet<String>,
        f: &mut dyn FnMut(&dyn SqlRow) -> std::result::Result<(), SqlError>,
    ) -> Result<()> {
        // Compared only with other parameters, so nothing gave them a type.
        let steps = plan.steps.iter().flat_map(|s| match s {
            Step::Fill(sql) => vec![sql],
            Step::Loop(l) => l.each.iter().map(|e| &e.1).collect(),
            Step::Search { .. } | Step::Count { .. } => vec![],
        });
        for name in steps.chain([&plan.query]).flat_map(|s| &s.params) {
            if !given.contains_key(name) {
                given.insert(name.clone(), to_sql(&param(name, params, used)?));
            }
        }
        for s in &plan.setup {
            self.conn.execute_batch(s)?;
        }
        let keep = plan.keep;
        for s in &plan.steps {
            match s {
                Step::Fill(sql) => {
                    self.statement(sql, &given, &HashMap::new(), keep, &mut |_| Ok(()))?
                }
                Step::Loop(l) => self.fixpoint(l, &given, keep, 0)?,
                Step::Count { starts, of } => {
                    let few = self.few(starts, of)?;
                    if let Some(other) = plan.other.as_ref().filter(|_| !few) {
                        self.drop_tables(plan)?;
                        self.add_indexes(&other.schema, other, &other.shadows)?;
                        return self.run_plan(other, given, params, used, f);
                    }
                }
                Step::Search { what, table, temp } => {
                    let words = match &what.words {
                        T::Const(v) => to_sql(v),
                        T::Param(p) => given.get(p).cloned().unwrap_or(SqlValue::Null),
                        _ => SqlValue::Null,
                    };
                    if let SqlValue::Text(words) = words {
                        self.search(what, &words, table, *temp)?;
                    }
                }
            }
        }
        self.statement(&plan.query, &given, &HashMap::new(), keep, f)?;
        self.drop_tables(plan)
    }

    fn drop_tables(&self, plan: &Plan) -> Result<()> {
        for t in &plan.tables {
            self.conn
                .execute_batch(&format!("DROP TABLE temp.{}", quote(t)))?;
        }
        Ok(())
    }

    /// Whether a recursion that begins with the rows of `starts` takes less time
    /// than from all values of a column. For chains, trees and random graphs,
    /// both take the same with about half of them.
    fn few(&self, starts: &str, (col, table): &(String, String)) -> Result<bool> {
        let sql = format!("SELECT count(*) FROM temp.{}", quote(starts));
        let n = self.number(&sql, &[])?.unwrap_or(0);
        if n < self.few {
            return Ok(true);
        }
        // Not all of them, since there may be very many.
        let sql = format!(
            "SELECT count(*) FROM (SELECT DISTINCT {col} FROM {table} LIMIT {})",
            2 * n
        );
        let mut all = 0;
        self.conn.query(&sql, &[], &mut |r| {
            all = r.get_i64(0)?;
            Ok(())
        })?;
        Ok(all >= 2 * n)
    }

    /// `keep`: the text is one that comes again.
    pub(crate) fn execute_sql(&self, keep: bool, sql: &str, args: &[SqlValue]) -> Result<usize> {
        Ok(if keep {
            self.conn.execute_cached(sql, args)?
        } else {
            self.conn.execute(sql, args)?
        })
    }

    /// Run a statement of a plan, with the values it asks for. `keep` is for
    /// when no temporary table stands in front of a relation.
    pub(crate) fn statement(
        &self,
        sql: &Sql,
        params: &HashMap<String, SqlValue>,
        marks: &HashMap<String, i64>,
        keep: bool,
        f: &mut dyn FnMut(&dyn SqlRow) -> std::result::Result<(), SqlError>,
    ) -> Result<()> {
        let mut args: Vec<(String, SqlValue)> = Vec::new();
        for (name, v) in &sql.consts {
            args.push((name.clone(), to_sql(v)));
        }
        for name in &sql.params {
            if let Some(v) = params.get(name.as_str()) {
                args.push((format!("$p_{name}"), v.clone()));
            }
        }
        for name in &sql.marks {
            if let Some(v) = marks.get(name) {
                args.push((name.clone(), SqlValue::Integer(*v)));
            }
        }
        let args: Vec<(&str, SqlValue)> =
            args.iter().map(|(n, v)| (n.as_str(), v.clone())).collect();
        let done = if keep {
            self.conn.query_named_cached(&sql.text, &args, f)
        } else {
            self.conn.query_named(&sql.text, &args, f)
        };
        done.map_err(|e| {
            // The temporary tables are STRICT, and an int that overflows
            // turns into a real.
            if e.message.contains("cannot store REAL value in INTEGER")
                || e.message.contains("integer overflow")
            {
                Error::new(TOO_LARGE)
            } else {
                e.into()
            }
        })
    }

    /// Repeat a recursive group's statements until they add nothing. `first`:
    /// the last rowid that isn't new, or with a `merge` the round of new rows.
    pub(crate) fn fixpoint(
        &self,
        l: &Loop,
        params: &HashMap<String, SqlValue>,
        keep: bool,
        first: i64,
    ) -> Result<()> {
        let one = |sql: &str| -> Result<i64> { Ok(self.number(sql, &[])?.unwrap_or(0)) };
        let mut lo = vec![first; l.tables.len()];
        for round in first.. {
            let mut marks: HashMap<String, i64> = HashMap::new();
            let mut new = Vec::new();
            for (i, (table, _)) in l.tables.iter().enumerate() {
                let table = place(table);
                if l.merge {
                    let sql = format!("SELECT 1 FROM {table} WHERE r = ? LIMIT 1");
                    new.push(self.number(&sql, &[round.into()])? == Some(1));
                } else {
                    let hi = one(&format!("SELECT max(rowid) FROM {table}"))?;
                    marks.insert(format!("$lo{i}"), lo[i]);
                    marks.insert(format!("$hi{i}"), hi);
                    new.push(hi > lo[i]);
                    lo[i] = hi;
                }
            }
            if !new.contains(&true) {
                break;
            }
            if l.grows && (round - first) as usize >= self.max_rounds {
                // Without the suffix of the relations that we add.
                let names = l.tables.iter().filter_map(|t| t.1.split('#').next());
                let names: Vec<&str> = names.collect::<BTreeSet<_>>().into_iter().collect();
                return Err(Error::new(format!(
                    "`{}` still had new rows after {} rounds, so it may never end: add a \
                     limit, such as `N < 100`, or raise the number of rounds",
                    names.join("` and `"),
                    round - first
                )));
            }
            marks.insert("$round".into(), round);
            marks.insert("$next".into(), round + 1);
            for (from, sql) in &l.each {
                if new[*from] {
                    self.statement(sql, params, &marks, keep, &mut |_| Ok(()))?;
                }
            }
        }
        Ok(())
    }
}

fn number(n: Option<i64>) -> SqlValue {
    n.map_or(SqlValue::Null, SqlValue::Integer)
}

/// Whether a statement for so many rows is worth keeping. Others differ each
/// time.
pub(crate) fn common(rows: usize) -> bool {
    rows == 1 || rows == BATCH
}

const TOO_LARGE: &str = "a calculation gave a number too large for an int";
const NO_NUMBER: &str = "a calculation gave no number, such as infinity minus infinity";

/// The declared relations, with what the database knows about adopted tables.
fn relations<C: SqlConn>(conn: &C, decls: &[Relation]) -> Result<BTreeMap<String, Rel>> {
    let mut rels = check::relations(decls)?;
    for r in rels.values_mut().filter(|r| r.adopted) {
        adopt::describe(conn, r)?;
    }
    Ok(rels)
}

/// What a column of this type means by `v`.
pub(crate) fn value(v: SqlValue, ty: Base) -> Value {
    match (v, ty) {
        (SqlValue::Integer(n), Base::Bool) => Value::Bool(n != 0),
        (SqlValue::Integer(n), Base::Real) => Value::Real(n as f64),
        (SqlValue::Integer(n), _) => Value::Int(n),
        (SqlValue::Real(r), _) => Value::Real(r),
        (SqlValue::Text(s), _) => Value::Text(s),
        (SqlValue::Null | SqlValue::Blob(_), _) => Value::Null,
    }
}

/// Whether an update changes one row at most, because the whole key is fixed.
fn one_row(c: &check::Change) -> bool {
    let fixed = |a: &check::IrAtom| {
        let fixed = |k: &usize| a.args[*k].as_ref().is_some_and(check::T::fixed);
        c.rel.key.iter().all(fixed)
    };
    c.alone && matches!(c.rule.body.first(), Some(check::L::Is(a)) if fixed(a))
}

/// The temporary table for an update's new values, and its columns.
fn new_values(c: &check::Change) -> (String, String) {
    let vals: Vec<String> = (0..c.cols.len()).map(|i| format!("v{i}")).collect();
    (format!("_dl_new{}", c.cols.len()), vals.join(", "))
}

pub(crate) fn names(rel: &Rel) -> Vec<String> {
    rel.cols.iter().map(|c| quote(&c.sql)).collect()
}

/// Where a relation's changed and deleted rows go.
fn past(rel: &Rel) -> String {
    quote(&format!("_dl_history_{}", rel.name))
}

/// `temp`: a copy that stands in front of the real table.
fn table_sql(rel: &Rel, temp: bool) -> String {
    let rowid_key = matches!(rel.key.as_slice(), [k] if rel.cols[*k].ty.base == Base::Int);
    let mut parts: Vec<String> = rel
        .cols
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let extra = if rowid_key && rel.key[0] == i {
                " PRIMARY KEY"
            } else if c.nullable {
                ""
            } else {
                " NOT NULL"
            };
            format!("{} {}{extra}", quote(&c.sql), c.ty.base.sql())
        })
        .collect();
    if rel.history && !temp {
        parts.push("_dl_tx INTEGER".into());
    }
    if !rowid_key {
        parts.push(format!("UNIQUE ({})", conflict_target(rel)));
    }
    let temp = if temp { "TEMP " } else { "" };
    format!(
        "CREATE {temp}TABLE {} ({})",
        quote(&rel.table),
        parts.join(", ")
    )
}

/// Values for the parameters whose type is known.
fn given(
    types: &BTreeMap<String, Base>,
    params: &[(&str, Value)],
    used: &mut BTreeSet<String>,
) -> Result<HashMap<String, SqlValue>> {
    let mut out = HashMap::new();
    for (name, base) in types {
        let v = param(name, params, used)?;
        let shown = v.to_string();
        let v = base.coerce(v).ok_or_else(|| {
            Error::new(format!("`${name}` must be {}, not `{shown}`", base.name()))
        })?;
        out.insert(name.clone(), to_sql(&v));
    }
    Ok(out)
}

fn computed(name: &str) -> String {
    format!(
        "`{name}` has a `merge`, so rules compute it and it can't hold facts: write a rule, \
         such as `{name}(X, 0) :- X = 1.`"
    )
}

fn conflict_target(rel: &Rel) -> String {
    if rel.key.is_empty() {
        return names(rel).join(", ");
    }
    let key: Vec<String> = rel.key.iter().map(|k| quote(&rel.cols[*k].sql)).collect();
    key.join(", ")
}

fn to_sql(v: &Value) -> SqlValue {
    match v {
        Value::Null => SqlValue::Null,
        Value::Int(i) => SqlValue::Integer(*i),
        Value::Real(r) => SqlValue::Real(*r),
        Value::Text(s) => SqlValue::Text(s.clone()),
        Value::Bool(b) => SqlValue::Integer(i64::from(*b)),
    }
}

fn param(name: &str, params: &[(&str, Value)], used: &mut BTreeSet<String>) -> Result<Value> {
    used.insert(name.to_string());
    params
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, v)| v.clone())
        .ok_or_else(|| Error::new(format!("no value was given for `${name}`")))
}

/// Check a row against its relation's column types.
fn row_values(rel: &Rel, row: Vec<Value>) -> Result<Vec<Value>> {
    if row.len() != rel.cols.len() {
        return Err(Error::new(format!(
            "`{}` has {} columns, but this row has {}",
            rel.name,
            rel.cols.len(),
            row.len()
        )));
    }
    row.into_iter()
        .zip(&rel.cols)
        .map(|(v, c)| {
            let (place, base) = (format!("{}.{}", rel.name, c.name), c.ty.base);
            if v == Value::Null {
                if c.nullable {
                    return Ok(v);
                }
                return Err(Error::new(format!("{place} needs a value")));
            }
            let shown = v.to_string();
            match base.coerce(v) {
                // SQL stores NaN as null.
                Some(Value::Real(r)) if r.is_nan() => {
                    Err(Error::new(format!("{place} can't hold NaN")))
                }
                Some(v) => Ok(v),
                None => Err(Error::new(format!(
                    "`{shown}` doesn't fit {place}, which is {}",
                    base.name()
                ))),
            }
        })
        .collect()
}

pub(crate) fn fact_row(
    rel: &Rel,
    f: &Atom,
    params: &[(&str, Value)],
    used: &mut BTreeSet<String>,
) -> Result<Vec<Value>> {
    let named = f.args.iter().any(|a| a.column.is_some());
    if !named && f.args.len() != rel.cols.len() {
        let m = format!(
            "`{}` has {} columns, but {} are given",
            rel.name,
            rel.cols.len(),
            f.args.len()
        );
        return Err(Error::at(f.pos, m));
    }
    let mut row = vec![Value::Null; rel.cols.len()];
    let mut given = BTreeSet::new();
    for (i, a) in f.args.iter().enumerate() {
        let i =
            match &a.column {
                None => i,
                Some(c) => rel.cols.iter().position(|x| x.name == *c).ok_or_else(|| {
                    Error::at(a.pos, format!("`{}` has no column `{c}`", rel.name))
                })?,
            };
        if !given.insert(i) {
            return Err(Error::at(a.pos, "this column is given twice"));
        }
        row[i] = match &a.term {
            Term::Const(v) => v.clone(),
            Term::Param(p) => param(p, params, used)?,
            Term::Var(v) => {
                let m = format!(
                    "a fact can't contain a variable: write `\"{v}\"` if you mean the text"
                );
                return Err(Error::at(a.pos, m));
            }
            Term::Any | Term::Calc(..) | Term::Call(..) => {
                return Err(Error::at(a.pos, "a fact needs a value here, not `_`"))
            }
        };
    }
    row_values(rel, row).map_err(|e| Error::at(f.pos, e.message))
}
