// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Transactions. One [`Db::run`] is a transaction, and so are several calls
//! between [`Db::begin`] and [`Transaction::commit`]. Inside that, each call is
//! a savepoint, so one that fails leaves the calls before it alone.

use std::collections::BTreeSet;
use std::ops::Deref;
use std::sync::Arc;

use sql_traits::conn::SqlConn;

use crate::ast::Value;
use crate::db::{Answer, Db, State, Tx};
use crate::error::{Error, Result};
use crate::prepare::Prepared;
use crate::pull::{Key, Row};
use crate::store::Known;
use crate::violations::Constraint;
use crate::warn::Warning;

/// What to go back to if a level fails. The database undoes the rows, and this
/// is what we know about them.
pub(crate) struct Saved {
    /// How many levels were open.
    depth: usize,
    state: Arc<State>,
    tx: Tx,
    changed: usize,
    indexed: Arc<BTreeSet<(String, Vec<usize>)>>,
    known: Known,
    events: usize,
}

/// Several calls that are kept or undone together, from [`Db::begin`].
///
/// Dropping it undoes them, as [`Transaction::rollback`] does. A call that
/// fails undoes only itself, and the transaction can go on.
///
/// The methods of [`Db`] that change nothing work here too.
pub struct Transaction<'a, C: SqlConn> {
    db: &'a mut Db<C>,
    /// Empty once it is committed.
    saved: Option<Saved>,
}

impl<C: SqlConn> Db<C> {
    /// Start a transaction with `begin`, or a savepoint inside one.
    pub(crate) fn enter(&self, begin: &str) -> Result<Saved> {
        if self.broken.get() {
            return Err(Error::new(BROKEN));
        }
        let depth = self.depth.get();
        let saved = Saved {
            depth,
            state: Arc::clone(&self.state),
            tx: self.tx.clone(),
            changed: self.changed.get(),
            indexed: Arc::clone(&self.indexed.borrow()),
            known: self.known.clone(),
            events: self.events.borrow().len(),
        };
        if depth == 0 {
            self.conn.execute_batch(begin)?;
            self.looked.set(false);
            self.news.borrow_mut().clear();
        } else {
            self.conn.execute_batch(&format!("SAVEPOINT _dl_{depth}"))?;
        }
        self.depth.set(depth + 1);
        Ok(saved)
    }

    /// Keep what was done since `enter`. The outermost level commits, and
    /// returns the transaction's number if it has one.
    pub(crate) fn leave(&self) -> Result<Option<i64>> {
        if self.broken.get() {
            return Err(Error::new(BROKEN));
        }
        let depth = self.depth.get() - 1;
        let mut id = None;
        if depth == 0 {
            let checks = self.state.constraints().next().is_some()
                && (self.tx.wrote.get() || self.tx.raw.get());
            if checks {
                self.notice_raw();
                self.check_denials()?;
            }
            self.follow()?;
            id = self.finish_tx()?;
            let reads =
                !self.tx.wrote.get() && !self.tx.raw.get() && self.tx.ours.borrow().is_empty();
            if !reads {
                self.settle()?;
                self.commit_all()?;
            } else if self.wants_seal()? {
                // If somebody else is writing, that has to wait. Nothing is lost.
                self.wrote();
                if self.settle().and_then(|_| self.commit_all()).is_err() {
                    let _ = self.conn.execute_batch("ROLLBACK");
                    self.forget_rows();
                }
            } else {
                self.conn.execute_batch("COMMIT")?;
            }
            self.tx.restore(&Tx::default());
            if checks {
                self.unsure.set(false);
            }
        } else {
            self.conn.execute_batch(&format!("RELEASE _dl_{depth}"))?;
        }
        self.depth.set(depth);
        Ok(id)
    }

    fn commit_all(&self) -> Result<()> {
        let version = self.count_version()?;
        self.conn.execute_batch("COMMIT")?;
        if let Some(n) = version {
            self.set_version(n);
        }
        Ok(())
    }

    /// Undo what was done since `enter`, except in `state`, which only the
    /// callers that change it put back.
    pub(crate) fn back(&self, saved: &Saved) {
        let depth = saved.depth;
        self.depth.set(depth);
        // The error that brought us here is the useful one.
        if depth == 0 {
            let _ = self.conn.execute_batch("ROLLBACK");
            self.broken.set(false);
        } else {
            let sql = format!("ROLLBACK TO _dl_{depth}; RELEASE _dl_{depth}");
            if self.conn.execute_batch(&sql).is_err() {
                // The database gave up the whole transaction.
                self.broken.set(true);
            }
        }
        // What the caller wrote before `enter` is still there, but no longer noticed.
        self.lent.set(depth > 0 && saved.tx.raw.get());
        self.tx.restore(&saved.tx);
        self.changed.set(saved.changed);
        *self.indexed.borrow_mut() = Arc::clone(&saved.indexed);
        self.known.restore(&saved.known);
        self.events.borrow_mut().truncate(saved.events);
    }

    pub(crate) fn open_tx(&mut self, begin: &str) -> Result<Transaction<'_, C>> {
        let mut saved = self.enter(begin)?;
        while saved.depth == 0 && self.behind().inspect_err(|_| self.back(&saved))? {
            // By itself, so that undoing this transaction doesn't undo it.
            self.back(&saved);
            self.catch_up()?;
            saved = self.enter(begin)?;
        }
        let first = saved.depth == 0;
        let tx = Transaction {
            db: self,
            saved: Some(saved),
        };
        if first {
            tx.db.lent.set(false);
            tx.db.notice()?;
        }
        tx.db.notice_raw();
        Ok(tx)
    }

    /// Do all of `f` or nothing.
    pub(crate) fn atomic<R>(&mut self, f: impl FnOnce(&mut Self) -> Result<R>) -> Result<R> {
        let tx = self.open_tx("BEGIN")?;
        let out = f(tx.db)?;
        tx.commit()?;
        Ok(out)
    }

    /// Start a transaction of several calls, with your own code in between:
    ///
    /// ```no_run
    /// # fn f<C: sql_traits::conn::SqlConn>(db: &mut mentat_datalog::Db<C>) -> mentat_datalog::Result<()> {
    /// let mut tx = db.begin()?;
    /// let stock = tx.run("?- item(id: 7, stock: S).")?;
    /// if !stock[0].rows.is_empty() {
    ///     tx.run("item[7].stock := 0.")?;
    /// }
    /// tx.commit()?;
    /// # Ok(()) }
    /// ```
    ///
    /// No other connection can write until it ends. It counts as one
    /// transaction in [`Db::log`], and `as of` sees it only once committed.
    pub fn begin(&mut self) -> Result<Transaction<'_, C>> {
        self.refresh();
        // At once, so that nobody writes between our first read and write.
        self.open_tx("BEGIN IMMEDIATE")
    }

    /// Try something and undo it. Returns what `f` does, such as the answers
    /// to queries it ran after its changes.
    ///
    /// ```no_run
    /// # fn f<C: sql_traits::conn::SqlConn>(db: &mut mentat_datalog::Db<C>) -> mentat_datalog::Result<()> {
    /// let late = db.what_if(|tx| tx.run("-road(a, b). ?- road+(a, X)."))?;
    /// # Ok(()) }
    /// ```
    ///
    /// Constraints are checked at a commit, and here there is none. So a change that they
    /// would refuse works here. To see what it would break, ask for that:
    ///
    /// ```no_run
    /// # fn f<C: sql_traits::conn::SqlConn>(db: &mut mentat_datalog::Db<C>) -> mentat_datalog::Result<()> {
    /// let broken = db.what_if(|tx| {
    ///     tx.run("road(b, a).")?;
    ///     tx.violations(10)
    /// })?;
    /// # Ok(()) }
    /// ```
    pub fn what_if<R>(
        &mut self,
        f: impl FnOnce(&mut Transaction<'_, C>) -> Result<R>,
    ) -> Result<R> {
        f(&mut self.begin()?)
    }
}

const BROKEN: &str = "the database ended this transaction after an earlier error: start it again";

impl<C: SqlConn> Transaction<'_, C> {
    /// As [`Db::run`].
    pub fn run(&mut self, src: &str) -> Result<Vec<Answer>> {
        self.db.run(src)
    }

    /// As [`Db::run_with`].
    pub fn run_with(&mut self, src: &str, params: &[(&str, Value)]) -> Result<Vec<Answer>> {
        self.db.run_with(src, params)
    }

    /// As [`Db::warnings`].
    pub fn warnings(&self) -> Vec<Warning> {
        self.db.warnings()
    }

    /// As [`Db::prepare`].
    pub fn prepare(&mut self, src: &str) -> Result<Prepared> {
        self.db.prepare(src)
    }

    /// As [`Db::explain`].
    pub fn explain(&mut self, src: &str) -> Result<String> {
        self.db.explain(src)
    }

    /// As [`Db::run_prepared`].
    pub fn run_prepared(
        &mut self,
        program: &mut Prepared,
        params: &[(&str, Value)],
    ) -> Result<Vec<Answer>> {
        self.db.run_prepared(program, params)
    }

    /// As [`Db::pull`].
    pub fn pull<K: Key>(&mut self, pattern: &str, keys: &[K]) -> Result<Vec<Option<Row>>> {
        self.db.pull(pattern, keys)
    }

    /// As [`Db::insert`].
    pub fn insert(
        &mut self,
        relation: &str,
        rows: impl IntoIterator<Item = Vec<Value>>,
    ) -> Result<usize> {
        self.db.insert(relation, rows)
    }

    /// As [`Db::drop_constraint`].
    pub fn drop_constraint(&mut self, src: &str) -> Result<bool> {
        self.db.drop_constraint(src)
    }

    /// As [`Db::violations`], with what this transaction has done so far. Constraints are
    /// checked only when it commits, so this shows beforehand whether that will work.
    pub fn violations(&mut self, limit: usize) -> Result<Vec<Constraint>> {
        self.db.violations(limit)
    }

    /// As [`Db::drop_rules`].
    pub fn drop_rules(&mut self, name: &str) -> Result<usize> {
        self.db.drop_rules(name)
    }

    /// As [`Db::what_if`]: undoes what `f` does, and nothing before it.
    pub fn what_if<R>(
        &mut self,
        f: impl FnOnce(&mut Transaction<'_, C>) -> Result<R>,
    ) -> Result<R> {
        self.db.what_if(f)
    }

    /// Keep everything. Returns the transaction's number, for `as of`, if it
    /// changed a relation with history. After an error nothing is kept.
    pub fn commit(mut self) -> Result<Option<i64>> {
        let id = self.db.leave()?;
        self.saved = None;
        if self.db.depth.get() == 0 {
            self.db.notify(id);
        }
        Ok(id)
    }

    /// Undo everything.
    pub fn rollback(self) {}
}

impl<C: SqlConn> Drop for Transaction<'_, C> {
    fn drop(&mut self) {
        if let Some(saved) = self.saved.take() {
            self.db.back(&saved);
            self.db.state = saved.state;
        }
    }
}

impl<C: SqlConn> Deref for Transaction<'_, C> {
    type Target = Db<C>;

    fn deref(&self) -> &Db<C> {
        self.db
    }
}
