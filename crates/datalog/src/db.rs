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
use crate::ast::{Atom, Literal, Relation, Rule, Statement, Term, Value};
use crate::change::Kept;
use crate::check::{self, Base, Rel, Schema, L, T};
use crate::compile::{
    broad, compile, index_name, place, quote, Broad, Loop, Plan, Probing, Sql, Step, Ways, BY_ROWID,
};
use crate::declared;
use crate::error::{Error, Result};
use crate::follow::Readers;
use crate::guard::{self, Guards, News};
use crate::idle;
use crate::nest::{self, ready_denial, ready_query};
use crate::parse::parse;
use crate::past::{rewound, to_copy, was, Then};
use crate::path::{any_path, expand};
use crate::prepare::Ready;
use crate::seal::{self, Ours, Side};
use crate::search::{self, Scored, Search};
use crate::spread;
use crate::stats::{self, Stats};
use crate::stop::Watched;
use crate::store::{self, Known, Store};
use crate::things::Things;
use crate::types::{self, Form};
use crate::violations::same;
use crate::warn::{warnings, Warning};
use crate::watch::{Event, NewRows, Watcher};

/// Declarations and rules are stored as source text, and parsed again on open.
const CATALOG: &str = "CREATE TABLE IF NOT EXISTS _dl_source (
    id INTEGER PRIMARY KEY, kind TEXT NOT NULL, name TEXT NOT NULL, source TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS _dl_tx (id INTEGER PRIMARY KEY, at TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS _dl_start (rel TEXT PRIMARY KEY, tx INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS _dl_last (rel TEXT PRIMARY KEY, tx INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS _dl_version (id INTEGER PRIMARY KEY, n INTEGER NOT NULL)";

/// Rounds after which a recursive rule that calculates is stopped.
const MAX_ROUNDS: usize = 10_000;

/// So few values to start a recursion from are never too many.
const FEW: i64 = 32;

/// At least so many of the best texts are tried first for a `limit`.
const MANY: usize = 100;

/// Fewer matches than this go through a table.
const BROAD: usize = 500;

/// Rows per `INSERT`.
const BATCH: usize = 128;

/// A plan that stops after `n` matches.
pub(crate) fn limited(mut plan: Plan, q: &check::Query, n: usize) -> Plan {
    // Otherwise there is one row at most.
    if !q.columns.is_empty() {
        let limit = i64::try_from(n).unwrap_or(i64::MAX).to_string();
        plan.each(&|p| p.query = std::mem::take(&mut p.query).limit(&limit));
    }
    plan
}

/// The rows a query found, without repeats, and in no particular order unless it
/// says `order by`. A query with no named variables has no columns: one empty row means yes.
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
    pub(crate) decls: Vec<Relation>,
    /// As they were written.
    pub(crate) rules: Vec<Rule>,
    /// Each with its text.
    pub(crate) denials: Vec<(Vec<Literal>, String)>,
    /// The same without lookups. See `things.rs`.
    pub(crate) plain: Vec<Rule>,
    pub(crate) plain_denials: Vec<(Vec<Literal>, String)>,
    pub(crate) things: Arc<Things>,
    /// The constraints in the declarations, with a name for each. See `declared.rs`.
    pub(crate) declared: Vec<(Vec<Literal>, String)>,
    pub(crate) guards: Arc<Guards>,
    pub(crate) stores: Vec<Store>,
    pub(crate) readers: Readers,
    pub(crate) schema: Arc<Schema>,
}

impl State {
    /// The rules and declarations in the catalog.
    fn load(conn: &impl SqlConn) -> Result<State> {
        let mut sources = Vec::new();
        let sql = "SELECT source FROM _dl_source ORDER BY id";
        conn.query(sql, &[], &mut |row| {
            sources.push(row.get_text(0)?);
            Ok(())
        })?;
        let mut state = State::default();
        for s in sources {
            for (stmt, src) in parse(&s)? {
                match stmt {
                    Statement::Relation(r) | Statement::Reshape(r, _) => state.decls.push(r),
                    Statement::Rule(r) => state.rules.push(r),
                    Statement::Deny(body, _) => state.denials.push((body, src)),
                    Statement::Store(name, path, pos) => {
                        state.stores.push(Store::new(name, path, pos));
                    }
                    _ => return Err(Error::new(format!("unexpected catalog entry: {s}"))),
                }
            }
        }
        state.rebuild(relations(conn, &state.decls)?, BTreeMap::new())?;
        Ok(state)
    }

    /// All constraints with their texts, in the order of `guards`.
    pub(crate) fn constraints(&self) -> impl Iterator<Item = &(Vec<Literal>, String)> {
        self.plain_denials.iter().chain(&self.declared)
    }

    /// Work the schema out again, with `paths` from queries.
    pub(crate) fn rebuild(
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
        self.declared.clear();
        for d in &self.decls {
            if let Some(rel) = rels.get(&d.name) {
                self.declared.extend(declared::constraints(d, rel)?);
            }
        }
        let mut things = Things::new(&rels, &self.decls, &self.rules)?;
        let (mut plain, mut relies) = (Vec::new(), Vec::new());
        for r in &self.rules {
            let p = things.rule(&rels, r)?;
            plain.push(p.it);
            relies.push(p.relies);
        }
        self.declared.extend(things.promises(&rels, &plain));
        things.learn_relies(&plain, relies);
        self.plain = plain;
        self.plain_denials.clear();
        for (body, text) in &self.denials {
            let p = things.conditions(&rels, body)?;
            self.plain_denials.push((p.it, text.clone()));
        }
        self.things = Arc::new(things);
        let mut bodies = Vec::new();
        for (body, _) in self.constraints() {
            let mut body = body.clone();
            ready_denial(&rels, &mut body, &mut paths)?;
            bodies.push(body);
        }
        static LAST: AtomicU64 = AtomicU64::new(0);
        self.id = LAST.fetch_add(1, Ordering::Relaxed) + 1;
        self.schema = Arc::new(Schema::new(rels, &self.plain, paths)?);
        let queries = bodies
            .iter()
            .map(|body| self.schema.denial(body))
            .collect::<Result<_>>()?;
        self.guards = Arc::new(Guards::new(&self.schema, queries));
        for s in &mut self.stores {
            s.all = s.path.is_none() && self.schema.both.contains(&s.name);
        }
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
    /// Whether another connection has to look at the file again.
    pub(crate) wrote: Cell<bool>,
    /// Relations whose rows are not what `_dl_rows` says.
    pub(crate) written: RefCell<BTreeSet<String>>,
    /// See `seal.rs`: sealed relations that we write to, and those that others wrote to.
    pub(crate) ours: RefCell<BTreeMap<String, Ours>>,
    pub(crate) strangers: RefCell<BTreeSet<String>>,
    /// Relations, and indexes for `match`, compared with all rows.
    pub(crate) scanned: RefCell<BTreeSet<String>>,
    /// The caller got hold of the connection.
    pub(crate) raw: Cell<bool>,
    /// Rules, columns or constraints changed, so a constraint need not have held before.
    pub(crate) anew: Cell<bool>,
}

impl Tx {
    pub(crate) fn restore(&self, old: &Tx) {
        self.id.set(old.id.get());
        self.loading.replace(old.loading.borrow().clone());
        self.frozen.replace(old.frozen.borrow().clone());
        self.touched.replace(old.touched.borrow().clone());
        self.wrote.set(old.wrote.get());
        self.written.replace(old.written.borrow().clone());
        self.ours.replace(old.ours.borrow().clone());
        self.strangers.replace(old.strangers.borrow().clone());
        self.scanned.replace(old.scanned.borrow().clone());
        self.raw.set(old.raw.get());
        self.anew.set(old.anew.get());
    }
}

pub struct Db<C> {
    pub(crate) conn: Watched<C>,
    pub(crate) state: Arc<State>,
    pub(crate) push: bool,
    pub(crate) probe: Probing,
    /// How many `not`s over rules were looked up row by row, and how many as a whole.
    pub(crate) probed: Cell<[usize; 2]>,
    max_rounds: usize,
    pub(crate) limits: search::Limits,
    few: i64,
    many: usize,
    spread_from: i64,
    /// How many of the best texts a `match` is to find, and whether there were
    /// more.
    pub(crate) best: Cell<usize>,
    pub(crate) cut: Cell<bool>,
    /// How many transactions are open, one inside the other.
    pub(crate) depth: Cell<usize>,
    /// The database gave up the open transaction.
    pub(crate) broken: Cell<bool>,
    pub(crate) tx: Tx,
    /// See `wrote`.
    version: Cell<i64>,
    pub(crate) changed: Cell<usize>,
    /// See `warnings`.
    warned: RefCell<Vec<Warning>>,
    /// Indexes that are there, by relation and columns.
    pub(crate) indexed: RefCell<Arc<BTreeSet<(String, Vec<usize>)>>>,
    pub(crate) known: Known,
    pub(crate) stats: RefCell<Stats>,
    /// How many rows make a table worth counting.
    pub(crate) count_from: i64,
    copies: bool,
    broad_from: usize,
    /// The caller got hold of the connection since the last call.
    pub(crate) lent: Cell<bool>,
    pub(crate) side: RefCell<Side>,
    /// Whether `side` is right in this transaction.
    pub(crate) looked: Cell<bool>,
    /// How many watchers there have been.
    pub(crate) watched: u64,
    pub(crate) watchers: Vec<Watcher>,
    /// What the open transaction did to watched relations.
    pub(crate) events: RefCell<Vec<Event>>,
    /// What it did to relations that constraints read, also in parts of it that were undone.
    pub(crate) news: RefCell<BTreeMap<String, News>>,
    /// The caller may have broken a constraint with SQL outside of a transaction.
    pub(crate) unsure: Cell<bool>,
    /// See `set_most_news` and `set_twice`.
    pub(crate) most_news: Cell<usize>,
    pub(crate) twice: Cell<bool>,
    pub(crate) checks: Cell<[usize; 3]>,
}

/// How many transactions wrote something, through any `Db`.
fn version(conn: &impl SqlConn) -> Result<i64> {
    let mut n = 0;
    let sql = "SELECT n FROM _dl_version WHERE id = 1";
    conn.query_cached(sql, &[], &mut |r| {
        n = r.get_i64(0)?;
        Ok(())
    })?;
    Ok(n)
}

/// What a `Db` knows from the catalog.
fn load(conn: &impl SqlConn) -> Result<Loaded> {
    // First, since we may not even understand one from the future.
    let language = crate::language::version(conn)?;
    Ok(Loaded {
        state: State::load(conn)?,
        version: version(conn)?,
        made: idle::load(conn)?,
        language,
    })
}

pub(crate) struct Loaded {
    state: State,
    version: i64,
    made: idle::Indexes,
    /// See [`Db::upgrade`].
    language: Option<i64>,
}

/// Do `f` in a transaction of its own.
fn snapshot<R>(conn: &impl SqlConn, f: impl FnOnce() -> Result<R>) -> Result<R> {
    conn.execute_batch("BEGIN")?;
    let done = f().and_then(|r| {
        conn.execute_batch("COMMIT")?;
        Ok(r)
    });
    if done.is_err() {
        // The first error is the useful one.
        let _ = conn.execute_batch("ROLLBACK");
    }
    done
}

impl<C: SqlConn> Db<C> {
    /// Use the database behind `conn`, adding the catalog table if it is new.
    pub fn open(conn: C) -> Result<Db<C>> {
        conn.execute_batch(CATALOG)?;
        conn.execute_batch(store::CATALOG)?;
        conn.execute_batch(search::CATALOG)?;
        conn.execute_batch(idle::CATALOG)?;
        conn.execute_batch(seal::CATALOG)?;
        // Together, or another connection may write in between.
        let Loaded {
            state,
            version,
            made,
            language,
        } = snapshot(&conn, || load(&conn))?;
        let mut db = Db {
            conn: Watched::new(conn),
            state: Arc::new(state),
            push: true,
            probe: Probing::Quick,
            probed: Cell::default(),
            max_rounds: MAX_ROUNDS,
            limits: search::LIMITS,
            few: FEW,
            spread_from: spread::FROM,
            many: MANY,
            best: Cell::new(usize::MAX),
            cut: Cell::new(false),
            depth: Cell::new(0),
            broken: Cell::new(false),
            tx: Tx::default(),
            version: Cell::new(version),
            changed: Cell::new(0),
            warned: RefCell::default(),
            indexed: RefCell::default(),
            known: Known {
                made_indexes: RefCell::new(made),
                ..Known::default()
            },
            stats: RefCell::default(),
            count_from: stats::MANY,
            copies: false,
            lent: Cell::new(false),
            side: RefCell::default(),
            looked: Cell::new(false),
            broad_from: BROAD,
            watched: 0,
            watchers: Vec::new(),
            events: RefCell::default(),
            news: RefCell::default(),
            unsure: Cell::new(false),
            most_news: Cell::new(guard::MOST),
            twice: Cell::new(false),
            checks: Cell::default(),
        };
        let mut all = db.upgrade(language)?;
        all.extend(db.review()?);
        *db.warned.borrow_mut() = all;
        Ok(db)
    }

    /// The connection, for SQL of your own. Relations with history, and those that rules
    /// or `match` read, are better changed by a program.
    ///
    /// Inside a transaction, we no longer trust what we know about the rows after this.
    /// So stored results are compared with all of them, or made again.
    pub fn conn(&self) -> &C {
        self.looked.set(false);
        if self.depth.get() > 0 {
            self.tx.raw.set(true);
            self.lent.set(true);
        } else {
            self.unsure.set(true);
        }
        &self.conn.inner
    }

    /// Push callers' constants into rules (the default). Answers are the same
    /// without it; tests compare the two.
    #[doc(hidden)]
    pub fn set_pushdown(&mut self, on: bool) {
        self.push = on;
    }

    /// Look into a `not` over rules for one row at a time where that is quicker (the default).
    /// Without it, all of the rules' rows are always worked out first. With `always`, wherever
    /// that is right, quick or not. For tests, which compare them.
    #[doc(hidden)]
    pub fn set_probes(&mut self, on: bool, always: bool) {
        self.probe = match (on, always) {
            (false, _) => Probing::Never,
            (true, false) => Probing::Quick,
            (true, true) => Probing::Always,
        };
    }

    /// How many `not`s over rules were looked up row by row in all, and how many weren't. For
    /// tests.
    #[doc(hidden)]
    pub fn probe_counts(&self) -> [usize; 2] {
        self.probed.get()
    }

    pub(crate) fn ways(&self, push: bool) -> Ways {
        Ways {
            push,
            probe: self.probe,
            rows: Arc::clone(&self.stats.borrow().rows),
        }
    }

    /// How many times a stored result was brought up to date with changes,
    /// and how many times one was made. For tests.
    #[doc(hidden)]
    pub fn store_counts(&self) -> (usize, usize) {
        (self.known.followed.get(), self.known.made.get())
    }

    /// How many times a constraint needed no check, a short one, and a full one. For tests.
    #[doc(hidden)]
    pub fn check_counts(&self) -> [usize; 3] {
        self.checks.get()
    }

    /// Compare each short check of a constraint with the full one. For tests.
    #[doc(hidden)]
    pub fn set_twice(&mut self, on: bool) {
        self.twice.set(on);
    }

    /// After how many changed rows of a relation to check constraints in full. For tests.
    #[doc(hidden)]
    pub fn set_most_news(&mut self, n: usize) {
        self.most_news.set(n);
    }

    /// After how many rows of a loop to finish it in memory. For tests.
    #[doc(hidden)]
    pub fn set_spread_from(&mut self, n: i64) {
        self.spread_from = n;
    }

    /// How many values a recursion may start from before we compare them with
    /// all there are. For tests, which have few.
    #[doc(hidden)]
    pub fn set_few_starts(&mut self, n: i64) {
        self.few = n;
    }

    /// How many of the best texts to try first, at least. For tests.
    #[doc(hidden)]
    pub fn set_many_best(&mut self, n: usize) {
        self.many = n;
    }

    /// How many rows a table has before we count them for the database, and make
    /// indexes for joins. For tests.
    #[doc(hidden)]
    pub fn set_count_from(&mut self, n: i64) {
        self.count_from = n;
    }

    /// How many texts a `match` has to find before we read the relation as a whole. With 0,
    /// always. For tests.
    #[doc(hidden)]
    pub fn set_broad_from(&mut self, n: usize) {
        self.broad_from = n;
    }

    /// Whether `as of` always copies the relations that have changed. For tests.
    #[doc(hidden)]
    pub fn set_copies(&mut self, on: bool) {
        self.copies = on;
    }

    /// Recursive rules that calculate, like `n(Y) :- n(X), Y = X + 1.`, can go
    /// on for ever, so they fail after this many rounds (10,000 at first). A
    /// path of `n` steps takes `n` rounds. Other rules always end.
    ///
    /// This doesn't limit the time: if each round doubles the rows, a few dozen already take
    /// longer than anybody waits. For that, see [`Db::set_deadline`] and [`Db::stopper`].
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
        self.changed.set(0);
        let program = parse(src)?;
        let asks = |s: &(Statement, String)| {
            matches!(
                s.0,
                Statement::Query(..)
                    | Statement::Set(..)
                    | Statement::Put(..)
                    | Statement::Remove(..)
            )
        };
        self.warned.borrow_mut().clear();
        if program.iter().any(asks) {
            self.refresh();
        }
        let done = self.retry(|db| {
            let program = program.clone();
            db.atomic(|db| db.program(program, params))
        });
        if done.is_err() {
            self.warned.borrow_mut().clear();
        }
        done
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

    /// What the last [`Db::run`] was given that is allowed, but probably not meant. Also what
    /// it made of the rules and constraints from before. Before the first one, it is what there
    /// is to say about those that the database holds, as from [`Db::review`].
    pub fn warnings(&self) -> Vec<Warning> {
        self.warned.borrow().clone()
    }

    /// The same for all rules and constraints that this database holds.
    pub fn review(&self) -> Result<Vec<Warning>> {
        self.about_stored(&self.state)
    }

    fn about_stored(&self, state: &State) -> Result<Vec<Warning>> {
        let mut out = Vec::new();
        for src in self.source()? {
            for (s, src) in parse(&src)? {
                out.extend(warnings(&state.schema, state, &s, &src));
            }
        }
        out.iter_mut().for_each(|w| w.pos = None);
        Ok(out)
    }

    /// `schema` has the paths of the questions in `program`, too.
    fn warn(
        &self,
        old: &State,
        program: &[(Statement, String)],
        schema: &Schema,
        same: bool,
    ) -> Result<Vec<Warning>> {
        let mut out = Vec::new();
        for (s, src) in program {
            out.extend(warnings(schema, &self.state, s, src));
        }
        if !same {
            let had = self.about_stored(old)?;
            let mut now = self.about_stored(&self.state)?;
            // Nor what this program just said again.
            now.retain(|w| {
                let said = |o: &Warning| o.message == w.message && o.source == w.source;
                !had.contains(w) && !out.iter().any(said)
            });
            out.append(&mut now);
        }
        Ok(out)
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

    /// The declarations, rules and constraints that this database holds, each as it was
    /// written, oldest first. [`parse`] reads them.
    pub fn source(&self) -> Result<Vec<String>> {
        let mut out = Vec::new();
        let sql = "SELECT source FROM _dl_source ORDER BY id";
        self.conn.query(sql, &[], &mut |r| {
            out.push(r.get_text(0)?);
            Ok(())
        })?;
        Ok(out)
    }

    /// Declarations for the tables in this database that no relation uses yet.
    /// Edit them if needed, then run them.
    pub fn propose(&mut self) -> Result<String> {
        self.atomic(|db| {
            let rels = db.state.schema.rels.values();
            let used: Vec<&str> = rels.map(|r| r.table.as_str()).collect();
            adopt::propose(&db.conn, &used)
        })
    }

    /// Add rows, each with a value for every column in declared order. Returns
    /// how many were new.
    pub fn insert(
        &mut self,
        relation: &str,
        rows: impl IntoIterator<Item = Vec<Value>>,
    ) -> Result<usize> {
        self.atomic(|db| {
            // Another connection may just have changed what it is.
            let rel = db.state.schema.rels.get(relation).cloned();
            let rel = rel.ok_or_else(|| Error::new(format!("unknown relation `{relation}`")))?;
            if rel.merge.is_some() {
                return Err(Error::new(computed(relation)));
            }
            db.insert_all(&rel, rows.into_iter().map(|row| row_values(&rel, row)))
        })
    }

    /// Remove a constraint, given as it was declared: `:- edge+(N, N).` Spaces, comments
    /// and the names of variables don't matter. Returns false if there is none like that.
    ///
    /// In a program, that is `- :- edge+(N, N).`
    pub fn drop_constraint(&mut self, src: &str) -> Result<bool> {
        let program = parse(src)?;
        let [(Statement::Deny(body, _), _)] = program.as_slice() else {
            return Err(Error::new("expected one headless rule starting with `:-`"));
        };
        self.atomic(|db| {
            if !db.allow(body)? {
                return Ok(false);
            }
            let state = Arc::make_mut(&mut db.state);
            state.rebuild(state.schema.rels.clone(), BTreeMap::new())?;
            Ok(true)
        })
    }

    /// Remove a constraint. The caller has to rebuild the state if there was one.
    fn allow(&mut self, body: &[Literal]) -> Result<bool> {
        let old = std::mem::take(&mut Arc::make_mut(&mut self.state).denials);
        let (gone, kept): (Vec<_>, Vec<_>) = old.into_iter().partition(|(b, _)| same(b, body));
        Arc::make_mut(&mut self.state).denials = kept;
        // Two, if the file is older than `same`.
        for (_, text) in &gone {
            self.wrote();
            let sql = "DELETE FROM _dl_source WHERE kind = 'deny' AND source = ?";
            self.conn.execute(sql, &[text.as_str().into()])?;
        }
        Ok(!gone.is_empty())
    }

    /// Remove every rule for `name`. Returns how many there were.
    pub fn drop_rules(&mut self, name: &str) -> Result<usize> {
        self.atomic(|db| {
            let state = Arc::make_mut(&mut db.state);
            let n = state.rules.len();
            state.rules.retain(|r| r.head.name != name);
            let n = n - state.rules.len();
            db.tx.anew.set(true);
            for s in db.state.stores.clone().iter().filter(|s| s.name == name) {
                db.unstore(s)?;
            }
            let rels = db.state.schema.rels.clone();
            Arc::make_mut(&mut db.state).rebuild(rels, BTreeMap::new())?;
            db.known.rules_changed();
            db.wrote();
            let sql = "DELETE FROM _dl_source WHERE kind = 'rule' AND name = ?";
            db.conn.execute(sql, &[name.into()])?;
            Ok(n)
        })
    }

    /// Count all tables again, for the database to find good orders for joins.
    ///
    /// Before a query we do that ourselves for tables that are new or have
    /// changed much. That can't be in the middle of a transaction, and doesn't
    /// notice what other programs wrote while this one had the database open.
    pub fn analyze(&self) -> Result<()> {
        self.conn.execute_batch("ANALYZE")?;
        for rel in self.state.schema.rels.values() {
            if rel.merge.is_none() {
                stats::looked(&self.stats, rel);
            }
        }
        Ok(())
    }

    /// The SQL and the database's plan for a program holding one query.
    pub fn explain(&mut self, src: &str) -> Result<String> {
        // To know what other connections declared.
        self.atomic(|_| Ok(()))?;
        self.explained(src)
    }

    fn explained(&self, src: &str) -> Result<String> {
        let program = parse(src)?;
        let [(Statement::Query(body, ask, _), _)] = program.as_slice() else {
            return Err(Error::new("explain takes one query"));
        };
        let p = (self.state.things).question(&self.state.schema.rels, body)?;
        let ((mut body, _), mut paths) = (p.it, BTreeMap::new());
        ready_query(&self.state.schema.rels, &mut body, &mut paths)?;
        let schema = self.state.with_paths(paths)?;
        let q = schema.query(&body, ask)?;
        // The database can plan only for tables that exist.
        let saved = self.enter("BEGIN")?;
        let out = (|| {
            let then = match &ask.at {
                Some(Term::Param(p)) => {
                    let m = format!("explain needs to know what `${p}` is: write the time itself");
                    return Err(Error::new(m));
                }
                Some(at) => self.then(at, &schema, &q.rule, &[], &mut BTreeSet::new())?,
                None => None,
            };
            let plan = match then {
                Some((at, changed)) => self.past_plan(&q, &schema, at, changed)?,
                None => {
                    let (schema, _) = self.with_stores(&schema, &q.rule)?;
                    let plan = self.ask(&q, &schema);
                    self.add_indexes(&schema, &plan, &[])?;
                    plan
                }
            };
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
                        if let Some(b) = &plan.broad {
                            out.push(format!(
                                "If a third of all texts have them, read all rows instead:\n{}",
                                self.plan(&b.query)?
                            ));
                        }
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
                        if let Some(s) = &l.spread {
                            out.push(format!(
                                "But after {} rows, pass the {} on in memory, along:",
                                self.spread_from,
                                if s.how == crate::ast::Merge::Max {
                                    "largest"
                                } else {
                                    "smallest"
                                }
                            ));
                            for sql in &s.links {
                                out.push(self.plan(sql)?);
                            }
                        }
                    }
                }
            }
            for (rel, why) in &plan.nots {
                let not = nest::plain(&format!("`{rel}`"));
                out.push(match why {
                    None => format!("Looks into {not} for one row at a time."),
                    Some(why) => format!("Works out all rows of {not} first, because {why}."),
                });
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
        mut program: Vec<(Statement, String)>,
        params: &[(&str, Value)],
    ) -> Result<Vec<Answer>> {
        let mut unchecked = Vec::new();
        for (s, src) in &mut program {
            if let Statement::Relation(r) | Statement::Reshape(r, _) = s {
                unchecked.extend(self.keep_checked(r, src));
            }
        }
        let (mut statements, mut queries) = (Vec::new(), Vec::new());
        let (mut new_rels, mut sources) = (Vec::new(), Vec::new());
        let before = Arc::clone(&self.state.schema);
        let old = Arc::clone(&self.state);
        let written = program
            .iter()
            .filter(|(s, _)| !matches!(s, Statement::Fact(_)));
        let written: Vec<(Statement, String)> = written.cloned().collect();
        // First, so that a program can replace those that a `.change` doesn't go with.
        let mut allowed = false;
        for (stmt, _) in &program {
            if let Statement::Allow(body, pos) = stmt {
                let again = |s: &(Statement, String)| matches!(&s.0, Statement::Deny(b, _) if same(b, body));
                if program.iter().any(again) {
                    let m = "this program both removes and declares this constraint";
                    return Err(Error::at(*pos, m));
                }
                allowed |= self.allow(body)?;
            }
        }
        let shapes = self.new_shapes(&program, &mut sources)?;
        // Those after these are from this program.
        let kept = Kept {
            rules: self.state.rules.len(),
            denials: self.state.denials.len(),
        };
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
                Statement::Deny(body, _) => {
                    if !self.state.denials.iter().any(|(old, _)| same(old, &body)) {
                        sources.push(("deny", String::new(), src.clone()));
                        Arc::make_mut(&mut self.state).denials.push((body, src));
                    }
                }
                Statement::Rule(r) => {
                    if !self.state.rules.contains(&r) {
                        sources.push(("rule", r.head.name.clone(), src));
                        Arc::make_mut(&mut self.state).rules.push(r);
                    }
                }
                Statement::Store(name, path, pos) => {
                    let s = Store::new(name, path, pos);
                    if !self.state.stores.iter().any(|o| o.same(&s)) {
                        sources.push(("store", s.shown(), src));
                        Arc::make_mut(&mut self.state).stores.push(s);
                    }
                }
                Statement::Reshape(..) | Statement::Allow(..) => {}
                Statement::Query(..) => queries.push(stmt),
                stmt => statements.push(stmt),
            }
        }
        if !sources.is_empty() || allowed {
            // Without a constraint, the others hold as before.
            self.tx.anew.set(self.tx.anew.get() || !sources.is_empty());
            let rels = relations(&self.conn, &self.state.decls)?;
            self.check_shapes(&before, &rels, &shapes, &kept)?;
            let state = Arc::make_mut(&mut self.state);
            if let Err(e) = state.rebuild(rels.clone(), BTreeMap::new()) {
                return Err(match shapes.is_empty() {
                    true => e,
                    false => state.blame(&rels, &shapes, kept.denials, e),
                });
            }
            self.known.rules_changed();
            self.reshape(&before, &shapes)?;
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
        unchecked.append(&mut self.warn(&old, &written, &schema, sources.is_empty())?);
        *self.warned.borrow_mut() = unchecked;
        if !sources.is_empty() {
            self.mark_version()?;
        }
        for (kind, name, src) in sources {
            self.wrote();
            let sql = "INSERT INTO _dl_source (kind, name, source) VALUES (?, ?, ?)";
            self.conn
                .execute(sql, &[kind.into(), name.into(), src.into()])?;
        }

        self.execute(&mut items, &schema, params)
    }

    /// A declaration that doesn't say whether references are checked leaves that as it is. An
    /// older program doesn't know of it, and may run at every start.
    fn keep_checked(&self, new: &mut Relation, src: &mut String) -> Option<Warning> {
        let old = self.state.decls.iter().find(|d| d.name == new.name)?;
        if new.checked.is_some() {
            return None;
        }
        new.checked = Some(old.checked?);
        let source = src.clone();
        *src += if new.is_checked() {
            "\nchecked"
        } else {
            "\nunchecked"
        };
        (!new.is_checked() && new.table.is_none()).then(|| Warning {
            message: format!(
                "the references of `{0}` aren't checked, as declared before: add `checked` to \
                 change that, or `unchecked` if it is meant",
                new.name
            ),
            pos: Some(new.pos),
            source,
        })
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
        // Only on. To switch it off is for `.change`.
        if new.is_checked() {
            same.checked = old.checked;
        }
        if *new == *old || same != *old {
            return Ok(false);
        }
        let no_index = old.search.iter().filter(|c| !new.search.contains(c));
        for c in no_index {
            self.drop_search(&format!("{}.{c}", new.name))?;
        }
        Arc::make_mut(&mut self.state).decls[at] = new.clone();
        self.wrote();
        let sql = "DELETE FROM _dl_source WHERE kind = 'rel' AND name = ?";
        self.conn.execute(sql, &[new.name.as_str().into()])?;
        Ok(true)
    }

    /// Undo a `.store`.
    fn unstore(&mut self, store: &Store) -> Result<()> {
        Arc::make_mut(&mut self.state)
            .stores
            .retain(|s| !s.same(store));
        self.wrote();
        let sql = "DELETE FROM _dl_source WHERE kind = 'store' AND name = ?";
        self.conn.execute(sql, &[store.shown().into()])?;
        self.drop_store(&store.rel())
    }

    /// Add relations for the paths that no rule has used yet. They stay until
    /// the rules change, for the next query.
    pub(crate) fn create(&self, rel: &Rel) -> Result<()> {
        if rel.adopted {
            let mut others = self.state.schema.rels.values();
            let own = others.any(|r| !r.adopted && r.table.eq_ignore_ascii_case(&rel.table));
            if own || rel.table.to_ascii_lowercase().starts_with("_dl_") {
                return Err(Error::new(format!(
                    "`{}` can't use the table `{}`, which holds another relation",
                    rel.name, rel.table
                )));
            }
            adopt::verify(&self.conn, rel)?;
            // The table's own indexes don't have the values as we read them.
            for cols in &rel.indexes {
                if cols.iter().any(|c| rel.cols[*c].form != Form::Own) {
                    self.index(rel, cols, false)?;
                }
            }
            return Ok(());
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
        self.create_indexes(rel)?;
        if rel.history {
            self.create_past(rel)?;
        }
        Ok(())
    }

    /// References that don't lead the unique index get their own, so joins can
    /// start from either side.
    pub(crate) fn create_indexes(&self, rel: &Rel) -> Result<()> {
        let mut rest = rel.indexes[1..].iter();
        rest.try_for_each(|cols| self.index(rel, cols, false))
    }

    pub(crate) fn create_past(&self, rel: &Rel) -> Result<()> {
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
        Ok(())
    }

    /// Record changes from now on. The rows that are there count as a first load.
    pub(crate) fn start_history(&self, rel: &Rel) -> Result<()> {
        let sql = format!("SELECT 1 FROM {} LIMIT 1", quote(&rel.table));
        if self.number(&sql, &[])?.is_some() {
            self.stamp(rel)?;
            self.tx.touched.borrow_mut().insert(rel.name.clone());
        }
        Ok(())
    }

    pub(crate) fn forget_history(&self, rel: &Rel) -> Result<()> {
        self.forget_indexes(&crate::past::past_name(&rel.name))?;
        self.conn
            .execute_batch(&format!("DROP TABLE {}", past(rel)))?;
        for sql in [
            "DELETE FROM _dl_start WHERE rel = ?",
            "DELETE FROM _dl_last WHERE rel = ?",
        ] {
            self.conn.execute(sql, &[rel.name.as_str().into()])?;
        }
        self.tx.loading.borrow_mut().remove(&rel.name);
        self.tx.touched.borrow_mut().remove(&rel.name);
        Ok(())
    }

    /// Make the indexes a plan names. Those on `shadows` are temporary too.
    pub(crate) fn add_indexes(
        &self,
        schema: &Schema,
        plan: &Plan,
        shadows: &[String],
    ) -> Result<()> {
        if shadows.is_empty() {
            self.want(schema, &plan.joins);
        }
        self.uses(&plan.uses);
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
                self.index_for_query(rel, cols)?;
                Arc::make_mut(&mut self.indexed.borrow_mut()).insert(need);
            }
        }
        Ok(())
    }

    pub(crate) fn index(&self, rel: &Rel, cols: &[usize], temp: bool) -> Result<()> {
        let names: Vec<&str> = cols.iter().map(|i| rel.cols[*i].name.as_str()).collect();
        let index = index_name(&rel.name, &names);
        let cols: Vec<String> = cols.iter().map(|i| rel.cols[*i].exact("")).collect();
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
        self.ours(rel)?;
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
        if rows > 0 {
            self.wrote();
            self.check_noted(rel);
            self.tx.written.borrow_mut().insert(rel.name.clone());
            self.wrote_sealed(rel, rows)?;
        }
        self.side_effects(rel, rows)?;
        stats::note(&self.stats, &rel.table, rows);
        self.wrote_rows(&rel.table, rows);
        if rel.history {
            self.wrote_rows(&past_table(&rel.name), rows);
            stats::note_known(&self.stats, &past_table(&rel.name), rows);
        }
        if rows > 0 && rel.history {
            self.tx.touched.borrow_mut().insert(rel.name.clone());
        }
        Ok(())
    }

    /// The open transaction writes something that another connection's `Db` may
    /// think it knows: facts, stored results, indexes for `match`, or the catalog.
    pub(crate) fn wrote(&self) {
        self.tx.wrote.set(true);
    }

    /// Tell the others, before the commit.
    pub(crate) fn count_version(&self) -> Result<Option<i64>> {
        if !self.tx.wrote.get() {
            return Ok(None);
        }
        self.drop_idle()?;
        self.keep_hashes()?;
        let n = self.version.get() + 1;
        let sql = "INSERT INTO _dl_version VALUES (1, ?) \
                   ON CONFLICT (id) DO UPDATE SET n = excluded.n";
        self.conn.execute_cached(sql, &[n.into()])?;
        Ok(Some(n))
    }

    pub(crate) fn set_version(&self, n: i64) {
        self.version.set(n);
    }

    /// Whether another connection has written since we last looked.
    pub(crate) fn behind(&self) -> Result<bool> {
        Ok(version(&self.conn)? != self.version.get())
    }

    /// Then read the catalog again, and forget the rest of what we knew.
    pub(crate) fn catch_up(&mut self) -> Result<()> {
        let new = snapshot(&self.conn, || self.look_again())?;
        self.start_from(new);
        Ok(())
    }

    pub(crate) fn start_from(&mut self, new: Loaded) {
        self.state = Arc::new(new.state);
        self.known.restore(&Known {
            made_indexes: RefCell::new(new.made),
            ..Known::default()
        });
        self.indexed = RefCell::default();
        self.stats = RefCell::default();
        self.version.set(new.version);
    }

    pub(crate) fn look_again(&self) -> Result<Loaded> {
        // Temporary tables that we keep have the columns of the relations as they
        // were.
        let mut temp = Vec::new();
        let sql = "SELECT name FROM temp.sqlite_schema \
                   WHERE type = 'table' AND name LIKE '#_dl#_%' ESCAPE '#'";
        self.conn.query(sql, &[], &mut |r| {
            temp.push(r.get_text(0)?);
            Ok(())
        })?;
        for t in temp {
            let sql = format!("DROP TABLE temp.{}", quote(&t));
            self.conn.execute_batch(&sql)?;
        }
        load(&self.conn)
    }

    /// The variables of up to `n` matches.
    pub(crate) fn violation(&self, q: &check::Query, n: usize) -> Result<Vec<Vec<Value>>> {
        let plan = self.check_plan(q, self.push, n);
        match self.try_match(q, &plan) {
            // As in `retry`, but without undoing what the transaction did.
            Err(e) if self.push && !plan.steps.is_empty() && e.message == TOO_LARGE => {
                self.try_match(q, &self.check_plan(q, false, n))
            }
            found => found,
        }
    }

    fn check_plan(&self, q: &check::Query, push: bool, n: usize) -> Plan {
        limited(
            compile(&self.state.schema, &q.rule, &self.ways(push), false),
            q,
            n,
        )
    }

    pub(crate) fn first_matches(&self, q: &check::Query, plan: &Plan) -> Result<Vec<Vec<Value>>> {
        self.add_indexes(&plan.schema, plan, &[])?;
        let (mut found, mut bad) = (Vec::new(), None);
        self.run_plan(
            plan,
            HashMap::new(),
            &[],
            &mut BTreeSet::new(),
            &mut |row| {
                let mut values = Vec::with_capacity(q.types.len());
                let mut wrong = None;
                for (i, ty) in q.types.iter().enumerate() {
                    let v = value(row.get_value(i)?, *ty);
                    wrong = wrong.or(not_a_value(&v, *ty));
                    values.push(v);
                }
                match wrong {
                    Some(m) => bad = Some(m),
                    None => found.push(values),
                }
                Ok(())
            },
        )?;
        match bad {
            // One real match is enough.
            Some(m) if found.is_empty() => Err(Error::new(m)),
            _ => Ok(found),
        }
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
        for rel in touched.iter() {
            let sql = "INSERT INTO _dl_last VALUES (?, ?) ON CONFLICT (rel) DO UPDATE SET tx = excluded.tx";
            self.conn
                .execute_cached(sql, &[rel.as_str().into(), id.into()])?;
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
    pub(crate) fn insert_all(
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
            .map(|c| format!("{} IS ?", c.exact("")))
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
                let mut args = stored(rel, r)?;
                args.extend(r.iter().map(Value::to_sql));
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
            args.append(&mut stored(rel, r)?);
            args.extend(rel.history.then(|| number(stamp)));
        }
        let n = self.add(rel, new, common(rows.len()), &sql, &args)?;
        self.touch(rel, n)?;
        if n < rows.len() && !rel.key.is_empty() {
            // A skipped row is fine only if the same row is already there.
            let sql = format!("SELECT 1 FROM {table} WHERE {same}");
            for r in rows {
                let args: Vec<SqlValue> = r.iter().map(Value::to_sql).collect();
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

    /// Remove rows, or change some of their columns.
    pub(crate) fn change(
        &self,
        ready: &mut Ready<check::Change>,
        schema: &Arc<Schema>,
        params: &[(&str, Value)],
        used: &mut BTreeSet<String>,
    ) -> Result<()> {
        match self.apply(ready, schema, params, used)? {
            Some(_) => Ok(()),
            None => {
                let c = &ready.it;
                let m = format!("`{}` has no row with this key to update", c.rel.name);
                Err(Error::at(c.pos, m))
            }
        }
    }

    /// Returns how many rows have changed, or nothing if it is to change one row by its key and
    /// there is none.
    pub(crate) fn apply(
        &self,
        ready: &mut Ready<check::Change>,
        schema: &Arc<Schema>,
        params: &[(&str, Value)],
        used: &mut BTreeSet<String>,
    ) -> Result<Option<usize>> {
        let c = &ready.it;
        let given = given(&c.params, &c.empty, params, used)?;
        self.before(&c.rel)?;
        let planned = self.planned(
            ready,
            schema,
            |c| &c.rule,
            |c, schema| {
                let mut plan = compile(schema, &c.rule, &self.ways(self.push), true);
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
                return Ok(None);
            }
            let n = n.unwrap_or(0);
            if n > 0 && !self.is_read(rel) {
                self.outdate(&rel.name);
            }
            self.touch(rel, n)?;
            return Ok(Some(n));
        }
        let mut rows: Vec<SqlValue> = Vec::new();
        self.run_plan(plan, given, params, used, &mut |row| {
            rows.push(row.get_value(0)?);
            Ok(())
        })?;
        if rows.is_empty() {
            return Ok(Some(0));
        }
        let stamp = self.stamp(rel)?;
        let (mut n, mut gone) = (0, Vec::new());
        // Only now, because a `match` in the condition may have made the index.
        let search = self.live(rel)?;
        let followed = self.is_followed(rel, &search);
        for ids in rows.chunks(BATCH) {
            let marks: Vec<String> = (1..=ids.len()).map(|i| format!("?{i}")).collect();
            let cond = format!("_rowid_ IN ({})", marks.join(", "));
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
            let sql = format!(
                "SELECT _rowid_, {} FROM {table} WHERE {cond}",
                reads(rel, "")
            );
            self.note_old(rel, false, common(ids.len()), &sql, ids)?;
            if followed {
                gone.append(&mut self.rows_of(rel, common(ids.len()), &sql, ids)?);
            }
            let sql = format!("DELETE FROM {table} WHERE {cond}");
            n += self.execute_sql(common(ids.len()), &sql, ids)?;
        }
        self.gone(rel, &search, gone)?;
        if !self.is_read(rel) {
            self.outdate(&rel.name);
        }
        self.touch(rel, n)?;
        Ok(Some(n))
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
                SqlValue::Real(_) if col.ty.base.counts() => {
                    return Err(Error::new(TOO_LARGE));
                }
                SqlValue::Null if !col.nullable => return Err(Error::new(NO_NUMBER)),
                _ => {
                    let v = value(v.clone(), col.ty.base);
                    if col.store(&v).is_none() {
                        return Err(Error::new(coarse(rel, col, &v.to_string())));
                    }
                }
            }
        }
        let table = quote(&rel.table);
        let each = |sep: &str| -> Vec<String> {
            let one = |(n, i): (usize, &usize)| {
                let (col, v) = (&rel.cols[*i], format!("?{}", n + 2));
                match sep {
                    "IS" => format!("{} IS {v}", col.exact("")),
                    _ => format!("{} = {}", quote(&col.sql), col.form.write(&v)),
                }
            };
            c.cols.iter().enumerate().map(one).collect()
        };
        let cond = format!("_rowid_ = ?1 AND NOT ({})", each("IS").join(" AND "));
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
        let sql = format!(
            "SELECT _rowid_, {} FROM {table} WHERE {cond}",
            reads(rel, "")
        );
        self.note_old(rel, true, true, &sql, &row)?;
        if self.is_followed(rel, &search) {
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
            if col.ty.base.counts() {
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
        for (v, i) in c.cols.iter().enumerate() {
            let col = &rel.cols[*i];
            if col.numeric {
                let sql = format!("SELECT v{v} FROM {new} WHERE typeof(v{v}) = 'text'");
                let mut bad = None;
                self.conn.query(&sql, &[], &mut |r| {
                    let v = value(r.get_value(0)?, col.ty.base);
                    if bad.is_none() && col.store(&v).is_none() {
                        bad = Some(v.to_string());
                    }
                    Ok(())
                })?;
                if let Some(v) = bad {
                    return Err(Error::new(coarse(rel, col, &v)));
                }
            }
            if col.form == Form::Own {
                continue;
            }
            let again = col.form.read(&col.form.write(&format!("v{v}")));
            let sql = format!("SELECT v{v} FROM {new} WHERE {again} IS NOT v{v} LIMIT 1");
            let mut bad = None;
            self.conn.query(&sql, &[], &mut |r| {
                bad = Some(value(r.get_value(0)?, col.ty.base));
                Ok(())
            })?;
            if let Some(v) = bad {
                return Err(Error::new(coarse(rel, col, &v.to_string())));
            }
        }
        let mut changed = None;
        if seen[1] != 0 {
            return Err(Error::new(TOO_LARGE));
        } else if seen[2] != 0 {
            return Err(Error::new(NO_NUMBER));
        } else if seen[0] > 0 {
            let pairs = |sep: &str| -> Vec<String> {
                let pair = |(i, c): (usize, &usize)| {
                    let (col, v) = (&rel.cols[*c], format!("n.v{i}"));
                    match sep {
                        "IS" => format!("{} IS {v}", col.exact("t.")),
                        _ => format!("{} = {}", quote(&col.sql), col.form.write(&v)),
                    }
                };
                c.cols.iter().enumerate().map(pair).collect()
            };
            let differs = format!("t._rowid_ = n.id AND NOT ({})", {
                pairs("IS").join(" AND ")
            });
            let stamp = self.stamp(rel)?;
            let old: Vec<String> = names(rel).iter().map(|c| format!("t.{c}")).collect();
            let search = self.changing(c)?;
            let sql = format!(
                "SELECT t._rowid_, {} FROM {new} AS n CROSS JOIN {table} AS t {BY_ROWID} \
                 WHERE {differs}",
                reads(rel, "t.")
            );
            self.note_old(rel, true, true, &sql, &[])?;
            if self.is_followed(rel, &search) {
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
                 WHERE {differs} AND t._rowid_ IN (SELECT id FROM {new})",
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
    pub(crate) fn moment(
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
            Value::Text(_) | Value::Date(_) | Value::Time(_) => {
                let t = v.to_string();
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
    pub(crate) fn has_past(&self, schema: &Schema, rule: &check::IrRule) -> Result<()> {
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

    /// The relations that `rule` reads and that have changed after transaction
    /// `at`, and whether rows of their history were there then.
    pub(crate) fn since(
        &self,
        schema: &Schema,
        rule: &check::IrRule,
        at: i64,
    ) -> Result<BTreeMap<String, bool>> {
        let mut out = BTreeMap::new();
        for name in schema.sources(rule) {
            let rel = &schema.rels[name];
            let table = quote(name);
            let start = match self.start(rel)? {
                Some(s) => s,
                None => {
                    let sql = format!("SELECT 1 FROM {table} LIMIT 1");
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
            let sql = "SELECT tx FROM _dl_last WHERE rel = ?";
            let changed = match self.number(sql, &[name.into()])? {
                _ if self.tx.touched.borrow().contains(name) => true,
                Some(last) => last > at,
                // By a version of this crate that didn't note it.
                None => {
                    let sql = format!(
                        "SELECT EXISTS (SELECT 1 FROM {table} WHERE _dl_tx > {at}) \
                         OR EXISTS (SELECT 1 FROM {} WHERE _dl_until > {at})",
                        past(rel)
                    );
                    self.number(&sql, &[])? == Some(1)
                }
            };
            if changed {
                // Its rows come in the order in which they went.
                let sql = format!(
                    "SELECT _dl_until FROM {} ORDER BY _rowid_ DESC LIMIT 1",
                    past(rel)
                );
                let last = self.number(&sql, &[])?;
                out.insert(name.to_string(), last.is_some_and(|t| t > at));
            }
        }
        Ok(out)
    }

    /// Make temporary tables of these relations, as they were after transaction `at`.
    fn copy_past(&self, schema: &Schema, names: &BTreeSet<String>, at: i64) -> Result<()> {
        for name in names {
            let rel = &schema.rels[name];
            let (table, past) = (quote(name), past(rel));
            let cols = self::names(rel).join(", ");
            let then = |past| Then { at, past }.sql("t", &at.to_string());
            self.conn.execute_batch(&table_sql(rel, true))?;
            self.conn.execute_batch(&format!(
                "INSERT INTO temp.{table} ({cols}) SELECT {cols} FROM main.{table} AS t WHERE {}",
                then(false)
            ))?;
            self.conn.execute_batch(&format!(
                "INSERT INTO temp.{table} ({cols}) SELECT {cols} FROM {past} AS t WHERE {} \
                 ON CONFLICT DO NOTHING",
                then(true)
            ))?;
            for ix in &rel.indexes[1..] {
                self.index(rel, ix, true)?;
            }
        }
        Ok(())
    }

    /// The plan for a query, with its order and limit.
    fn ask(&self, q: &check::Query, schema: &Arc<Schema>) -> Plan {
        let mut plan = compile(schema, &q.rule, &self.ways(self.push), false);
        if q.order.is_empty() && q.limit.is_none() {
            plan.broad = broad(schema, &q.rule);
        }
        let mut end = String::new();
        if !q.order.is_empty() {
            // The other columns too, so that a limit always takes the same rows.
            let rest = (0..q.columns.len()).filter(|i| q.order.iter().all(|o| o.0 != *i));
            let all = q.order.iter().copied().chain(rest.map(|i| (i, false)));
            let all = all.map(|(i, down)| format!("{}{}", i + 1, if down { " DESC" } else { "" }));
            end = format!(" ORDER BY {}", all.collect::<Vec<_>>().join(", "));
        }
        plan.each(&|p| {
            p.query.text += &end;
            let mut number = |t: &Option<T>| match t {
                Some(T::Const(n)) => Some(n.to_string()),
                Some(T::Param(name)) => {
                    if !p.query.params.contains(name) {
                        p.query.params.push(name.clone());
                    }
                    Some(format!("$p_{name}"))
                }
                _ => None,
            };
            let (limit, offset) = (number(&q.limit), number(&q.offset));
            match (limit, offset) {
                (None, None) => {}
                (Some(n), None) if q.order.is_empty() => {
                    p.query = std::mem::take(&mut p.query).limit(&n);
                }
                // The order has to be in the same query.
                (limit, offset) => {
                    // In SQL, `OFFSET` can't be without `LIMIT`, and -1 is no limit.
                    p.query.text += &format!(" LIMIT {}", limit.as_deref().unwrap_or("-1"));
                    if let Some(n) = offset {
                        p.query.text += &format!(" OFFSET {n}");
                    }
                }
            }
        });
        plan
    }

    /// Whether each lookup finds one row at most, as these constraints promise. They hold after
    /// each transaction, but not always within one. And an earlier state may be older than they
    /// are.
    pub(crate) fn sure(
        &self,
        relies: &BTreeSet<String>,
        at: Option<&Term>,
        params: &[(&str, Value)],
        used: &mut BTreeSet<String>,
    ) -> Result<()> {
        if relies.is_empty() {
            return Ok(());
        }
        let why = |e: Error| Error {
            message: match e.violated {
                Some(_) => format!("a lookup finds several rows here: {}", e.message),
                None => e.message,
            },
            ..e
        };
        let Some(at) = at else {
            return self.check_those(|name| relies.contains(name)).map_err(why);
        };
        let schema = &self.state.schema;
        let all = self.state.constraints().zip(self.state.guards.queries());
        for ((body, text), q) in all.filter(|((_, text), _)| relies.contains(text)) {
            let found = match self.then(at, schema, &q.rule, params, used)? {
                Some((at, changed)) => {
                    let mut plan = self.past_plan(q, schema, at, changed)?;
                    plan = limited(plan, q, 1);
                    self.try_match(q, &plan)?
                }
                None => self.violation(q, 1)?,
            };
            if let Some(first) = found.first() {
                let named = q.columns.iter().zip(first);
                let named = named.filter(|(name, _)| !name.starts_with('_'));
                let named: Vec<String> = named.map(|(n, v)| format!("{n} = {v}")).collect();
                let _ = body;
                return Err(Error::new(format!(
                    "a lookup finds several rows at that time, when this didn't hold: {text} ({})",
                    named.join(", ")
                )));
            }
        }
        Ok(())
    }

    /// Which transaction `at` means, and which relations have changed since. Nothing if
    /// none did.
    fn then(
        &self,
        at: &Term,
        schema: &Schema,
        rule: &check::IrRule,
        params: &[(&str, Value)],
        used: &mut BTreeSet<String>,
    ) -> Result<Option<(i64, BTreeMap<String, bool>)>> {
        self.has_past(schema, rule)?;
        let at = self.moment(at, params, used)?;
        let changed = self.since(schema, rule, at)?;
        Ok((!changed.is_empty()).then_some((at, changed)))
    }

    /// The plan for a query about the state after transaction `at`.
    fn past_plan(
        &self,
        q: &check::Query,
        schema: &Arc<Schema>,
        at: i64,
        mut changed: BTreeMap<String, bool>,
    ) -> Result<Plan> {
        let copy = match self.copies {
            true => changed.keys().cloned().collect(),
            false => to_copy(schema, &q.rule, &changed),
        };
        self.copy_past(schema, &copy, at)?;
        changed.retain(|name, _| !copy.contains(name));
        for name in changed.iter().filter(|c| *c.1).map(|c| c.0) {
            self.want_key(&was(&schema.rels[name], at));
        }
        let (mut schema, rule) = rewound(schema, &q.rule, &q.types, &changed, at);
        for name in &copy {
            if let Some(rel) = Arc::make_mut(&mut schema).rels.get_mut(name) {
                rel.copied = true;
            }
        }
        let q = check::Query { rule, ..q.clone() };
        let shadows: Vec<String> = copy.into_iter().collect();
        // Stored results are about the rows of today.
        let mut plan = self.ask(&q, &schema);
        plan.each(&|p| {
            p.keep = shadows.is_empty();
            p.shadows = shadows.clone();
            for s in &mut p.steps {
                if let Step::Search { what, temp, .. } = s {
                    *temp = shadows.contains(&what.rel);
                }
            }
        });
        self.add_indexes(&schema, &plan, &shadows)?;
        Ok(plan)
    }

    pub(crate) fn query(
        &self,
        ready: &mut Ready<check::Query>,
        at: Option<&Term>,
        schema: &Arc<Schema>,
        params: &[(&str, Value)],
        used: &mut BTreeSet<String>,
    ) -> Result<Answer> {
        let given = given(&ready.it.params, &BTreeSet::new(), params, used)?;
        let number = |t: &Option<T>| match t {
            Some(T::Const(Value::Int(n))) => Some(*n),
            Some(T::Param(p)) => match given.get(p) {
                Some(SqlValue::Integer(n)) => Some(*n),
                _ => None,
            },
            _ => None,
        };
        let (limit, offset) = (number(&ready.it.limit), number(&ready.it.offset));
        for (word, n) in [("limit", limit), ("offset", offset)] {
            // SQL takes that for no limit, and for no offset.
            if n.is_some_and(|n| n < 0) {
                return Err(check::no_number(word));
            }
        }
        let then = match at {
            None => None,
            Some(at) => self.then(at, schema, &ready.it.rule, params, used)?,
        };
        let (past, planned);
        let plan = if let Some((at, changed)) = then {
            past = self.past_plan(&ready.it, schema, at, changed)?;
            &past
        } else {
            planned = self.planned(ready, schema, |q| &q.rule, |q, schema| self.ask(q, schema))?;
            &planned.plan
        };
        let q = &ready.it;
        let (mut rows, mut bad) = (Vec::new(), None);
        let mut run = |given, used: &mut BTreeSet<String>, rows: &mut Vec<Vec<Value>>| {
            self.run_plan(plan, given, params, used, &mut |row| {
                let mut out = Vec::with_capacity(q.types.len());
                for (i, ty) in q.types.iter().enumerate() {
                    let v = value(row.get_value(i)?, *ty);
                    bad = not_a_value(&v, *ty).or(bad);
                    out.push(v);
                }
                rows.push(out);
                Ok(())
            })
        };
        // Those with the best scores may be enough. If a condition leaves too few
        // of them, take all.
        let limit = limit.filter(|_| best_first(schema, q));
        let limit = limit.and_then(|n| usize::try_from(n).ok());
        if let Some(n) = limit {
            let skip = usize::try_from(offset.unwrap_or(0)).unwrap_or(usize::MAX);
            let n = n.saturating_add(skip);
            self.best.set(n.saturating_mul(4).max(self.many));
        }
        self.cut.set(false);
        let done = run(given.clone(), used, &mut rows);
        self.best.set(usize::MAX);
        done?;
        if self.cut.get() && limit.is_some_and(|n| rows.len() < n) {
            rows.clear();
            run(given, used, &mut rows)?;
        }
        if let Some(m) = bad {
            return Err(Error::new(m));
        }
        for t in &plan.shadows {
            self.conn
                .execute_batch(&format!("DROP TABLE temp.{}", quote(t)))?;
        }
        Ok(Answer {
            columns: q.columns.clone(),
            rows,
        })
    }

    /// Make the indexes that a plan names, fill its temporary tables, pass its rows to
    /// `f`, and drop the tables.
    pub(crate) fn count_nots(&self, plan: &Plan) {
        let [mut one, mut all] = self.probed.get();
        for (_, why) in &plan.nots {
            *(if why.is_none() { &mut one } else { &mut all }) += 1;
        }
        self.probed.set([one, all]);
    }

    pub(crate) fn run_plan(
        &self,
        plan: &Plan,
        mut given: HashMap<String, SqlValue>,
        params: &[(&str, Value)],
        used: &mut BTreeSet<String>,
        f: &mut dyn FnMut(&dyn SqlRow) -> std::result::Result<(), SqlError>,
    ) -> Result<()> {
        self.add_needs(&plan.schema, &plan.needs, &plan.shadows)?;
        self.count_nots(plan);
        // Compared only with other parameters, so nothing gave them a type.
        let steps = plan.steps.iter().flat_map(|s| match s {
            Step::Fill(sql) => vec![sql],
            Step::Loop(l) => l.each.iter().map(|e| &e.1).collect(),
            Step::Search { .. } | Step::Count { .. } => vec![],
        });
        for name in steps.chain([&plan.query]).flat_map(|s| &s.params) {
            if !given.contains_key(name) {
                given.insert(name.clone(), param(name, params, used)?.to_sql());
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
                Step::Loop(l) => {
                    self.fixpoint(l, &given, keep, 0, i64::MAX)?;
                }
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
                        T::Const(v) => v.to_sql(),
                        T::Param(p) => given.get(p).cloned().unwrap_or(SqlValue::Null),
                        _ => SqlValue::Null,
                    };
                    if let SqlValue::Text(words) = words {
                        let hits = self.search(what, &words, *temp)?;
                        let n = hits.rows.len();
                        let much = n >= self.broad_from
                            && (n as f64 * 3.0 >= hits.texts || self.broad_from == 0);
                        if let Some(b) = plan.broad.as_ref().filter(|_| much && !temp) {
                            self.read_all(b, &hits.rows, &given, keep, f)?;
                            return self.drop_tables(plan);
                        }
                        self.put_hits(&hits.rows, table)?;
                    }
                }
            }
        }
        self.statement(&plan.query, &given, &HashMap::new(), keep, f)?;
        self.drop_tables(plan)
    }

    /// Read all rows of the relation that was searched, and pass on those among
    /// `found`. That takes less time than putting many of them in a table.
    fn read_all(
        &self,
        broad: &Broad,
        found: &[(i64, f64)],
        given: &HashMap<String, SqlValue>,
        keep: bool,
        f: &mut dyn FnMut(&dyn SqlRow) -> std::result::Result<(), SqlError>,
    ) -> Result<()> {
        // Mostly they come in order.
        let mut next = 0;
        self.statement(&broad.query, given, &HashMap::new(), keep, &mut |row| {
            let id = row.get_i64(0)?;
            let row_at = |i: usize| found.get(i).map(|r| r.0);
            let at = if row_at(next) == Some(id) {
                next
            } else if row_at(next).is_none_or(|r| r > id)
                && (next == 0 || row_at(next - 1) < Some(id))
            {
                return Ok(());
            } else {
                match found.binary_search_by_key(&id, |r| r.0) {
                    Ok(at) => at,
                    Err(at) => {
                        next = at;
                        return Ok(());
                    }
                }
            };
            next = at + 1;
            f(&Scored {
                row,
                scores: &broad.scores,
                score: found[at].1,
            })
        })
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
        let lost = |what: &str, name: &str| {
            Error::new(format!("internal error: the {what} `{name}` has no value"))
        };
        if let Some(name) = &sql.unbound {
            return Err(lost("variable", name));
        }
        let mut args: Vec<(String, SqlValue)> = Vec::new();
        for (name, v) in &sql.consts {
            args.push((name.clone(), v.to_sql()));
        }
        for name in &sql.params {
            let v = params
                .get(name.as_str())
                .ok_or_else(|| lost("parameter", name))?;
            args.push((format!("$p_{name}"), v.clone()));
        }
        for name in &sql.marks {
            let v = marks.get(name).ok_or_else(|| lost("mark", name))?;
            args.push((name.clone(), SqlValue::Integer(*v)));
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
    /// False if it stopped because a table without one has over `most` rows.
    pub(crate) fn fixpoint(
        &self,
        l: &Loop,
        params: &HashMap<String, SqlValue>,
        keep: bool,
        first: i64,
        most: i64,
    ) -> Result<bool> {
        let mut round = first;
        let done = self.rounds(l, params, keep, &mut round, most);
        done.map_err(|mut e| {
            if e.stopped {
                let n = round - first + 1;
                e.message += &format!(", while round {n} of `{}` was worked out", named(l));
            }
            e
        })
    }

    fn rounds(
        &self,
        l: &Loop,
        params: &HashMap<String, SqlValue>,
        keep: bool,
        now: &mut i64,
        most: i64,
    ) -> Result<bool> {
        let first = *now;
        let one = |sql: &str| -> Result<i64> { Ok(self.number(sql, &[])?.unwrap_or(0)) };
        let mut lo = vec![first; l.tables.len()];
        let mut spread = l.spread.as_ref();
        let mut seen = 0;
        for round in first.. {
            *now = round;
            let mut marks: HashMap<String, i64> = HashMap::new();
            let mut new = Vec::new();
            for (i, (table, _)) in l.tables.iter().enumerate() {
                let table = place(table);
                if l.merge {
                    let sql = format!("SELECT 1 FROM {table} WHERE r = ? LIMIT 1");
                    new.push(self.number(&sql, &[round.into()])? == Some(1));
                } else {
                    let hi = one(&format!("SELECT max(_rowid_) FROM {table}"))?;
                    marks.insert(format!("$lo{i}"), lo[i]);
                    marks.insert(format!("$hi{i}"), hi);
                    new.push(hi > lo[i]);
                    lo[i] = hi;
                    if hi > most {
                        return Ok(false);
                    }
                }
            }
            if !new.contains(&true) {
                break;
            }
            if let Some(s) = spread {
                let sql = format!(
                    "SELECT count(*) FROM (SELECT 1 FROM {} WHERE r = ? LIMIT {})",
                    place(&s.table),
                    self.spread_from.max(1)
                );
                seen += self.number(&sql, &[round.into()])?.unwrap_or(0);
                if seen >= self.spread_from {
                    if self.spread(s, params, keep)? {
                        return Ok(true);
                    }
                    spread = None;
                }
            }
            if l.grows && (round - first) as usize >= self.max_rounds {
                return Err(Error::new(format!(
                    "`{}` still had new rows after {} rounds, so it may never end: add a \
                     limit, such as `N < 100`, or raise the number of rounds",
                    named(l),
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
        Ok(true)
    }
}

/// The relations of a loop, as in "`a` and `b`" without the outer quotes. Without the suffix of
/// those that we add.
fn named(l: &Loop) -> String {
    let names = l.tables.iter().filter_map(|t| t.1.split('#').next());
    let names: Vec<&str> = names.collect::<BTreeSet<_>>().into_iter().collect();
    names.join("` and `")
}

/// Whether the rows that `q` wants first are those with the best score of its one
/// `match`, which nothing else reads.
fn best_first(schema: &Schema, q: &check::Query) -> bool {
    let Some(&(first, true)) = q.order.first() else {
        return false;
    };
    let mut scores = Vec::new();
    for l in &q.rule.body {
        match l {
            L::Is(a) if Search::of(&a.rel).is_some() => scores.push(a.args.get(1)),
            L::Is(a) | L::Not(a) if schema.stored(&a.rel).is_none() => return false,
            _ => {}
        }
    }
    matches!(&scores[..], [Some(Some(s))] if matches!(s, T::Var(_)) && *s == q.rule.head[first])
}

fn number(n: Option<i64>) -> SqlValue {
    n.map_or(SqlValue::Null, SqlValue::Integer)
}

/// Whether a statement for so many rows is worth keeping. Others differ each
/// time.
pub(crate) fn common(rows: usize) -> bool {
    rows == 1 || rows == BATCH
}

pub(crate) const TOO_LARGE: &str =
    "a calculation gave a number too large for an int, or a date or time \
                         outside the years 1 to 9999";
/// What went wrong in a calculation that gave `v`. Variables are never null.
fn not_a_value(v: &Value, ty: Base) -> Option<&'static str> {
    match v {
        Value::Null => Some(NO_NUMBER),
        Value::Real(_) if ty.counts() => Some(TOO_LARGE),
        _ => None,
    }
}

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
        (SqlValue::Integer(n), Base::Date) => Value::Date(n),
        (SqlValue::Integer(n), Base::Time) => Value::Time(n),
        (SqlValue::Integer(n), _) => Value::Int(n),
        (SqlValue::Real(r), _) => Value::Real(r),
        (SqlValue::Text(s), _) => Value::Text(s),
        (SqlValue::Blob(b), Base::Uuid) => b.try_into().map_or(Value::Null, Value::Uuid),
        (SqlValue::Blob(b), _) => Value::Bytes(b),
        (SqlValue::Null, _) => Value::Null,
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

/// The columns' values, for a `SELECT`. `of`: as for [`check::Col::read`].
pub(crate) fn reads(rel: &Rel, of: &str) -> String {
    let cols: Vec<String> = rel.cols.iter().map(|c| c.read(of)).collect();
    cols.join(", ")
}

pub(crate) fn names(rel: &Rel) -> Vec<String> {
    rel.cols.iter().map(|c| quote(&c.sql)).collect()
}

/// Where a relation's changed and deleted rows go.
pub(crate) fn past(rel: &Rel) -> String {
    quote(&past_table(&rel.name))
}

pub(crate) fn past_table(rel: &str) -> String {
    format!("_dl_history_{rel}")
}

/// `temp`: a copy that stands in front of the real table.
pub(crate) fn table_sql(rel: &Rel, temp: bool) -> String {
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
    empty: &BTreeSet<String>,
    params: &[(&str, Value)],
    used: &mut BTreeSet<String>,
) -> Result<HashMap<String, SqlValue>> {
    let mut out = HashMap::new();
    for (name, base) in types {
        let v = param(name, params, used)?;
        if v == Value::Null && empty.contains(name) {
            out.insert(name.clone(), SqlValue::Null);
            continue;
        }
        let shown = v.to_string();
        let v = base.coerce(v).ok_or_else(|| {
            let m = format!("`${name}` must be {}, not `{shown}`", base.name());
            Error::new(m + types::hint(*base))
        })?;
        out.insert(name.clone(), v.to_sql());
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

/// A row to write into the table of `rel`.
fn stored(rel: &Rel, row: &[Value]) -> Result<Vec<SqlValue>> {
    let one = |(v, c): (&Value, &check::Col)| {
        c.store(v)
            .ok_or_else(|| Error::new(coarse(rel, c, &v.to_string())))
    };
    row.iter().zip(&rel.cols).map(one).collect()
}

fn coarse(rel: &Rel, c: &check::Col, v: &str) -> String {
    if c.numeric {
        return format!(
            "{}.{} can't hold the text {v}: its table would turn that into a number",
            rel.name, c.name
        );
    }
    format!(
        "{}.{} can't hold {v}: its table writes a {} as {}",
        rel.name,
        c.name,
        c.ty.base.name(),
        c.form.name()
    )
}

pub(crate) fn param(
    name: &str,
    params: &[(&str, Value)],
    used: &mut BTreeSet<String>,
) -> Result<Value> {
    used.insert(name.to_string());
    params
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, v)| v.clone())
        .ok_or_else(|| Error::new(format!("no value was given for `${name}`")))
}

/// Check a row against its relation's column types.
pub(crate) fn row_values(rel: &Rel, row: Vec<Value>) -> Result<Vec<Value>> {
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
                None => {
                    let m = format!("`{shown}` doesn't fit {place}, which is {}", base.name());
                    Err(Error::new(m + types::hint(base)))
                }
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
            Term::At(_) | Term::Dot(..) | Term::Of(_) => {
                let m = "a fact can't look anything up: write the value itself";
                return Err(Error::at(a.pos, m));
            }
            Term::Any | Term::Calc(..) | Term::Call(..) => {
                return Err(Error::at(a.pos, "a fact needs a value here, not `_`"))
            }
        };
    }
    row_values(rel, row).map_err(|e| Error::at(f.pos, e.message))
}
