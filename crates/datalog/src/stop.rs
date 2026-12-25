// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Stopping what a [`Db`] does, from another thread or at a set time.
//!
//! All statements go through [`Watched`], which looks before each one whether to go on. The
//! connection looks too, while it works on a long one, if it can. What fails then is undone
//! like after any other error, and to end a transaction is never stopped halfway.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use sql_traits::conn::{Dialect, QueryRunStats, SqlConn, SqlError, SqlRow, SqlValue};

use crate::db::Db;
use crate::error::Result;

/// SQLite's code for a statement that was interrupted.
pub(crate) const STOPPED: i32 = 9;

#[derive(Default)]
struct Shared {
    asked: AtomicBool,
    deadline: Mutex<Option<Instant>>,
    /// Whether there is one, so that nobody has to wait for the lock.
    timed: AtomicBool,
    /// A transaction is being kept or undone, and has to finish that.
    ending: AtomicBool,
    /// For tests: stop at this look. Counts down, and 0 is never.
    at: AtomicU64,
}

impl Shared {
    /// Why to stop.
    fn why(&self) -> Option<&'static str> {
        if self.ending.load(Ordering::Relaxed) {
            return None;
        }
        if self.at.load(Ordering::Relaxed) > 0 && self.at.fetch_sub(1, Ordering::Relaxed) == 1 {
            self.asked.store(true, Ordering::Relaxed);
        }
        if self.asked.load(Ordering::Relaxed) {
            return Some("stopped");
        }
        let late = || {
            let deadline = *self.deadline.lock().unwrap_or_else(PoisonError::into_inner);
            deadline.is_some_and(|d| Instant::now() >= d)
        };
        (self.timed.load(Ordering::Relaxed) && late()).then_some("the deadline has passed")
    }
}

/// Stops what a [`Db`] is doing, from any thread. See [`Db::stopper`].
#[derive(Clone)]
pub struct Stopper(Arc<Shared>);

impl Stopper {
    /// The call that runs fails soon, and what it did is undone. So does every later one until
    /// [`Stopper::reset`], so it doesn't matter if this comes a moment too early.
    pub fn stop(&self) {
        self.0.asked.store(true, Ordering::Relaxed);
    }

    /// Go on with what comes next.
    pub fn reset(&self) {
        self.0.asked.store(false, Ordering::Relaxed);
    }

    /// Whether it was asked to stop, and not reset.
    pub fn asked(&self) -> bool {
        self.0.asked.load(Ordering::Relaxed)
    }

    /// Stop the `n`th time that somebody looks, from 1. For tests.
    #[doc(hidden)]
    pub fn stop_at(&self, n: u64) {
        self.0.at.store(n, Ordering::Relaxed);
    }
}

type EachRow<'a> = &'a mut dyn FnMut(&dyn SqlRow) -> std::result::Result<(), SqlError>;

/// A connection that stops when it's told to.
pub(crate) struct Watched<C> {
    pub(crate) inner: C,
    shared: Arc<Shared>,
    /// The connection looks by itself during a statement. Asked for only if somebody might stop.
    told: AtomicBool,
}

impl<C: SqlConn> Watched<C> {
    pub(crate) fn new(inner: C) -> Watched<C> {
        Watched {
            inner,
            shared: Arc::default(),
            told: AtomicBool::new(false),
        }
    }

    fn tell(&self) {
        if !self.told.swap(true, Ordering::Relaxed) {
            let shared = Arc::clone(&self.shared);
            self.inner
                .set_stop(Some(Box::new(move || shared.why().is_some())));
        }
    }

    /// An error if it's time to stop. For long work without a statement.
    pub(crate) fn go_on(&self) -> std::result::Result<(), SqlError> {
        match self.shared.why() {
            None => Ok(()),
            Some(why) => Err(SqlError {
                message: why.into(),
                sqlite_code: Some(STOPPED),
            }),
        }
    }

    fn look<R>(
        &self,
        run: impl FnOnce() -> std::result::Result<R, SqlError>,
    ) -> std::result::Result<R, SqlError> {
        self.go_on()?;
        run().map_err(|e| match self.go_on() {
            // The database only says that it was interrupted.
            Err(why) if e.sqlite_code == Some(STOPPED) => why,
            _ => e,
        })
    }
}

impl<C: SqlConn> SqlConn for Watched<C> {
    fn dialect(&self) -> Dialect {
        self.inner.dialect()
    }

    fn execute_batch(&self, sql: &str) -> std::result::Result<(), SqlError> {
        let undo = sql.starts_with("ROLLBACK");
        if !undo && sql != "COMMIT" {
            return self.look(|| self.inner.execute_batch(sql));
        }
        if !undo {
            self.go_on()?;
        }
        self.shared.ending.store(true, Ordering::Relaxed);
        let out = self.inner.execute_batch(sql);
        self.shared.ending.store(false, Ordering::Relaxed);
        out
    }

    fn execute(&self, sql: &str, params: &[SqlValue]) -> std::result::Result<usize, SqlError> {
        self.look(|| self.inner.execute(sql, params))
    }

    fn query(
        &self,
        sql: &str,
        params: &[SqlValue],
        f: EachRow,
    ) -> std::result::Result<(), SqlError> {
        self.look(|| self.inner.query(sql, params, f))
    }

    fn query_named(
        &self,
        sql: &str,
        params: &[(&str, SqlValue)],
        f: EachRow,
    ) -> std::result::Result<(), SqlError> {
        self.look(|| self.inner.query_named(sql, params, f))
    }

    fn query_named_stats(
        &self,
        sql: &str,
        params: &[(&str, SqlValue)],
    ) -> std::result::Result<Option<QueryRunStats>, SqlError> {
        self.look(|| self.inner.query_named_stats(sql, params))
    }

    fn max_variables(&self) -> usize {
        self.inner.max_variables()
    }

    fn column_count(&self, sql: &str) -> std::result::Result<usize, SqlError> {
        self.inner.column_count(sql)
    }

    fn query_cached(
        &self,
        sql: &str,
        params: &[SqlValue],
        f: EachRow,
    ) -> std::result::Result<(), SqlError> {
        self.look(|| self.inner.query_cached(sql, params, f))
    }

    fn execute_cached(
        &self,
        sql: &str,
        params: &[SqlValue],
    ) -> std::result::Result<usize, SqlError> {
        self.look(|| self.inner.execute_cached(sql, params))
    }

    fn query_named_cached(
        &self,
        sql: &str,
        params: &[(&str, SqlValue)],
        f: EachRow,
    ) -> std::result::Result<(), SqlError> {
        self.look(|| self.inner.query_named_cached(sql, params, f))
    }
}

impl<C: SqlConn> Db<C> {
    /// Something that stops this `Db` from another thread, for a program that takes too long
    /// or never ends. The call that was running fails with [`Error::stopped`] set, and what
    /// it did is undone. An open [`Transaction`] stays open, and can go on after
    /// [`Stopper::reset`].
    ///
    /// It takes effect between two statements of the database, and also during one if the
    /// connection can do that ([`SqlConn::set_stop`]), as Turso's can.
    ///
    /// [`Error::stopped`]: crate::Error::stopped
    /// [`Transaction`]: crate::Transaction
    pub fn stopper(&self) -> Stopper {
        self.conn.tell();
        Stopper(Arc::clone(&self.conn.shared))
    }

    /// When to stop by itself, as with [`Db::stopper`]. This goes for every call until it is
    /// changed: after that time, all of them fail. There is none at first.
    ///
    /// ```no_run
    /// # use std::time::{Duration, Instant};
    /// # fn f<C: sql_traits::conn::SqlConn>(db: &mut mentat_datalog::Db<C>) -> mentat_datalog::Result<()> {
    /// db.set_deadline(Some(Instant::now() + Duration::from_secs(5)));
    /// let found = db.run("?- path(1, X).");
    /// db.set_deadline(None);
    /// # found?; Ok(()) }
    /// ```
    pub fn set_deadline(&self, at: Option<Instant>) {
        self.conn.tell();
        let shared = &self.conn.shared;
        *shared
            .deadline
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = at;
        shared.timed.store(at.is_some(), Ordering::Relaxed);
    }

    /// Looks now and then whether to go on, in a loop without statements.
    pub(crate) fn every(&self, n: &mut u32) -> Result<()> {
        *n = n.wrapping_add(1);
        if n.is_multiple_of(4096) {
            self.conn.go_on()?;
        }
        Ok(())
    }
}
