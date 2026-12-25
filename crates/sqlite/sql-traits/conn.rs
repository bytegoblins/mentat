// Copyright 2026 Greg Burd
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! The storage seam: the few SQL operations the mentat engine (transactor,
//! query runner, projector, pull) needs from a database, so the engine is not
//! tied to rusqlite.
//!
//! `mentat_sql::SqliteConn` implements [`SqlConn`] over a `rusqlite::Connection`,
//! keeping its statement cache, so the SQLite path runs the same SQL it always
//! has. Where another engine
//! needs different SQL, callers branch on [`SqlConn::dialect`].

use std::fmt;

/// A SQL value as the engine stores it: SQLite's five storage classes.
#[derive(Clone, Debug, PartialEq)]
pub enum SqlValue {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

impl From<i64> for SqlValue {
    fn from(v: i64) -> Self {
        SqlValue::Integer(v)
    }
}

impl From<i32> for SqlValue {
    fn from(v: i32) -> Self {
        SqlValue::Integer(v.into())
    }
}

impl From<bool> for SqlValue {
    fn from(v: bool) -> Self {
        SqlValue::Integer(v.into())
    }
}

impl From<&str> for SqlValue {
    fn from(v: &str) -> Self {
        SqlValue::Text(v.to_string())
    }
}

impl From<String> for SqlValue {
    fn from(v: String) -> Self {
        SqlValue::Text(v)
    }
}

impl SqlValue {
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            SqlValue::Integer(i) => Some(*i),
            _ => None,
        }
    }
}

/// Which SQL dialect a connection speaks. Turso parses SQLite's SQL; its
/// dialect differs only where its planner needs other hints (see
/// `query_sql::Constraint::IndexHint`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
    Sqlite,
    Turso,
}

/// An error from the underlying database, carried as text so the trait stays
/// engine-neutral. `sqlite_code` is set for SQLite errors that callers inspect
/// (e.g. a constraint violation).
#[derive(Clone, Debug, PartialEq)]
pub struct SqlError {
    pub message: String,
    pub sqlite_code: Option<i32>,
}

impl fmt::Display for SqlError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SqlError {}

impl SqlError {
    pub fn new(message: impl Into<String>) -> Self {
        SqlError {
            message: message.into(),
            sqlite_code: None,
        }
    }
}

/// One result row. Columns are 0-based.
pub trait SqlRow {
    fn get_value(&self, idx: usize) -> Result<SqlValue, SqlError>;

    fn column_count(&self) -> usize;

    fn get_i64(&self, idx: usize) -> Result<i64, SqlError> {
        match self.get_value(idx)? {
            SqlValue::Integer(i) => Ok(i),
            other => Err(SqlError::new(format!(
                "column {idx}: expected an integer, got {other:?}"
            ))),
        }
    }

    fn get_bool(&self, idx: usize) -> Result<bool, SqlError> {
        Ok(self.get_i64(idx)? != 0)
    }

    fn get_text(&self, idx: usize) -> Result<String, SqlError> {
        match self.get_value(idx)? {
            SqlValue::Text(s) => Ok(s),
            other => Err(SqlError::new(format!(
                "column {idx}: expected text, got {other:?}"
            ))),
        }
    }

    fn get_opt_i64(&self, idx: usize) -> Result<Option<i64>, SqlError> {
        match self.get_value(idx)? {
            SqlValue::Null => Ok(None),
            SqlValue::Integer(i) => Ok(Some(i)),
            other => Err(SqlError::new(format!(
                "column {idx}: expected an integer or NULL, got {other:?}"
            ))),
        }
    }
}

impl SqlRow for Vec<SqlValue> {
    fn get_value(&self, idx: usize) -> Result<SqlValue, SqlError> {
        self.get(idx)
            .cloned()
            .ok_or_else(|| SqlError::new(format!("column {idx} out of range")))
    }

    fn column_count(&self) -> usize {
        self.len()
    }
}

/// One run of a statement, as the engine counted it. Neither SQLite nor Turso
/// times individual plan steps (there is no Postgres-style `EXPLAIN
/// ANALYZE`), so this is the row count plus the engine's own counters, named
/// as the engine names them (`fullscan_step`, `rows_read`, ...).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueryRunStats {
    pub rows: u64,
    pub counters: Vec<(&'static str, u64)>,
}

/// The SQL operations the engine needs. Positional parameters are `?`; named
/// parameters (`$name`, used by the query builder) go through
/// [`SqlConn::query_named`].
pub trait SqlConn {
    fn dialect(&self) -> Dialect;

    /// Run statements with no parameters and no results.
    fn execute_batch(&self, sql: &str) -> Result<(), SqlError>;

    /// Run one statement; returns the number of rows changed.
    fn execute(&self, sql: &str, params: &[SqlValue]) -> Result<usize, SqlError>;

    /// Run a query, calling `f` for every row in order. `f` returning an error
    /// stops the scan and propagates it.
    fn query(
        &self,
        sql: &str,
        params: &[SqlValue],
        f: &mut dyn FnMut(&dyn SqlRow) -> Result<(), SqlError>,
    ) -> Result<(), SqlError>;

    /// As [`SqlConn::query`], with named parameters (`$name` -> value).
    fn query_named(
        &self,
        sql: &str,
        params: &[(&str, SqlValue)],
        f: &mut dyn FnMut(&dyn SqlRow) -> Result<(), SqlError>,
    ) -> Result<(), SqlError>;

    /// Run a query to completion on a freshly prepared statement, discarding
    /// its rows, and return the engine's counters for that one run (the
    /// `explain analyze` of `mentat_transaction::query::q_explain_on`).
    /// `None`: this engine has no per-statement counters.
    fn query_named_stats(
        &self,
        _sql: &str,
        _params: &[(&str, SqlValue)],
    ) -> Result<Option<QueryRunStats>, SqlError> {
        Ok(None)
    }

    /// Ask `stop` now and then while a statement runs. Once it says yes, the statement fails
    /// with the code 9 (`SQLITE_INTERRUPT`). Returns false if this connection can't do that.
    fn set_stop(&self, _stop: Option<Stop>) -> bool {
        false
    }

    /// The most bound parameters one statement may take.
    fn max_variables(&self) -> usize;

    /// Number of result columns of `sql` (prepared, not run).
    fn column_count(&self, sql: &str) -> Result<usize, SqlError>;

    /// As [`SqlConn::query`], but the connection may keep the statement
    /// prepared for reuse. For statements that run often with the same text, so
    /// with what varies as parameters.
    ///
    /// Where the connection keeps them, it notices changes to the tables that a
    /// statement names. It doesn't notice a new temporary table with the name of
    /// another one: don't call this while there is one, unless the statement
    /// says which database it means.
    fn query_cached(
        &self,
        sql: &str,
        params: &[SqlValue],
        f: &mut dyn FnMut(&dyn SqlRow) -> Result<(), SqlError>,
    ) -> Result<(), SqlError> {
        self.query(sql, params, f)
    }

    /// As [`SqlConn::execute`], cached under the rules of
    /// [`SqlConn::query_cached`].
    fn execute_cached(&self, sql: &str, params: &[SqlValue]) -> Result<usize, SqlError> {
        self.execute(sql, params)
    }

    /// As [`SqlConn::query_named`], cached under the rules of
    /// [`SqlConn::query_cached`].
    fn query_named_cached(
        &self,
        sql: &str,
        params: &[(&str, SqlValue)],
        f: &mut dyn FnMut(&dyn SqlRow) -> Result<(), SqlError>,
    ) -> Result<(), SqlError> {
        self.query_named(sql, params, f)
    }
}

/// Says whether to stop.
pub type Stop = Box<dyn Fn() -> bool + Send + Sync>;

/// Convenience helpers over any [`SqlConn`].
pub trait SqlConnExt: SqlConn {
    /// Collect every row (`f` maps one row).
    fn query_rows<T>(
        &self,
        sql: &str,
        params: &[SqlValue],
        mut f: impl FnMut(&dyn SqlRow) -> Result<T, SqlError>,
    ) -> Result<Vec<T>, SqlError> {
        let mut out = Vec::new();
        self.query(sql, params, &mut |row| {
            out.push(f(row)?);
            Ok(())
        })?;
        Ok(out)
    }

    /// The first row, if any.
    fn query_opt<T>(
        &self,
        sql: &str,
        params: &[SqlValue],
        mut f: impl FnMut(&dyn SqlRow) -> Result<T, SqlError>,
    ) -> Result<Option<T>, SqlError> {
        let mut out = None;
        self.query(sql, params, &mut |row| {
            if out.is_none() {
                out = Some(f(row)?);
            }
            Ok(())
        })?;
        Ok(out)
    }
}

impl<C: SqlConn + ?Sized> SqlConnExt for C {}
