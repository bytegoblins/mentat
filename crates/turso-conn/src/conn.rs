// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! `SqlConn` over a `turso_core::Connection`.
//!
//! Every `turso_core` call lives in this module or in `vdbe`, because
//! `turso_core` is a pre-release and its API moves.
//!
//! The engine's `SqlConn` is synchronous, so each statement is driven to
//! completion here. `Statement::step` never parks waiting for a completion:
//! on `IO` / `Yield` / `Sleep` it returns with its program counter saved.
//! (With `UnixIO` the read/write syscall itself still runs inside `step`.)
//! This driver then calls `IO::step`, which waits for pending completions
//! (`submit_and_wait` on `UringIO`), and steps again. See
//! `docs/turso-backend.md` for where a non-blocking driver will replace it.

use std::borrow::Cow;
use std::num::NonZero;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use sql_traits::conn::{Dialect, QueryRunStats, SqlConn, SqlError, SqlRow, SqlValue, Stop};
use turso_core::dialect::ScalarFuncContext;
use turso_core::native_ext::{FunctionArity, ScalarCall, ScalarFunction};
use turso_core::types::IOResultOr;
use turso_core::{
    ConnectOpts, Connection, Database, DatabaseOpts, Double, ExternalFunc, IOResult, LimboError,
    Numeric, OpenOptions, PlatformIO, Register, SessionRole, Statement, StepResult, Value, IO,
};

use crate::distance::distance;

/// SQLite's default `SQLITE_MAX_VARIABLE_NUMBER` since 3.32.
const MAX_VARIABLES: usize = 32766;

/// How many steps of a statement to do before asking whether to stop.
const STEPS: u64 = 1000;

pub(crate) fn err(e: LimboError) -> SqlError {
    SqlError {
        sqlite_code: Some(e.sqlite_extended_result_code()),
        message: e.to_string(),
    }
}

/// Experimental Turso features a store may switch on.
#[derive(Clone, Copy, Debug, Default)]
pub struct TursoOptions {
    /// `CREATE MATERIALIZED VIEW` (DBSP incremental view maintenance).
    pub materialized_views: bool,
    /// `CREATE INDEX … USING <method>`, which the tantivy FTS index needs.
    pub index_methods: bool,
    /// Keep temporary tables in a database of their own in memory, attached as `scratch`. In the
    /// browser it is always so: Turso asks the system's clock when it makes its own database for
    /// them, and there is none. An attached one takes the clock of the main database.
    pub scratch: bool,
}

const BROWSER: bool = cfg!(all(target_arch = "wasm32", target_os = "unknown"));

/// `sql` with its temporary tables in `scratch`. What stands in quotes stays as it is.
fn in_scratch(sql: &str) -> String {
    const NEW: [(&str, &str); 3] = [
        (
            "CREATE TEMP TABLE IF NOT EXISTS ",
            "CREATE TABLE IF NOT EXISTS scratch.",
        ),
        ("CREATE TEMP TABLE ", "CREATE TABLE scratch."),
        ("temp.", "scratch."),
    ];
    let mut out = String::with_capacity(sql.len() + 32);
    let mut rest = sql;
    let mut before = ' ';
    while let Some(c) = rest.chars().next() {
        let quoted = match c {
            '\'' | '"' => rest[1..].find(c).map(|n| n + 2),
            _ => None,
        };
        let word = before.is_alphanumeric() || before == '_';
        let new = NEW.iter().find(|(old, _)| !word && rest.starts_with(old));
        let (from, to) = match (quoted, new) {
            (Some(n), _) => (n, &rest[..n]),
            (_, Some((old, new))) => (old.len(), *new),
            _ => (c.len_utf8(), &rest[..c.len_utf8()]),
        };
        out.push_str(to);
        before = to.chars().next_back().unwrap_or(' ');
        rest = &rest[from..];
    }
    out
}

/// A name for a database in memory that no other one has, since Turso may know them by their names.
fn own_name(what: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!("{what}-{}.db", NEXT.fetch_add(1, Ordering::Relaxed))
}

/// `edit_distance(a, b)` in SQL: see [`distance`]. Null unless both are text.
#[derive(Debug)]
struct EditDistance;

impl ScalarFunction for EditDistance {
    type Call = EditDistance;

    fn create_call(&self) -> turso_core::Result<EditDistance> {
        Ok(EditDistance)
    }
}

impl ScalarCall for EditDistance {
    type Output = Option<i64>;

    fn step(&mut self, _: &ScalarFuncContext<'_>, args: &[Register]) -> IOResultOr<Option<i64>> {
        Ok(IOResult::Done(match args {
            [a, b] => match (a.get_value(), b.get_value()) {
                (Value::Text(a), Value::Text(b)) => Some(distance(a.as_str(), b.as_str()) as i64),
                _ => None,
            },
            _ => None,
        }))
    }
}

/// Prepared statements to use again, the last used at the end.
#[derive(Default)]
struct Kept(Vec<(String, Statement)>);

impl Kept {
    const MOST: usize = 64;
    /// Bytes of SQL, for one statement and for all. What a statement compiles
    /// to is much larger, but grows with its text.
    const TEXT: usize = 16 << 10;
    const TEXTS: usize = 64 << 10;

    fn take(&mut self, sql: &str) -> Option<Statement> {
        let i = self.0.iter().rposition(|k| k.0 == sql)?;
        Some(self.0.remove(i).1)
    }

    fn put(&mut self, sql: &str, stmt: Statement) {
        if sql.len() > Self::TEXT {
            return;
        }
        self.0.push((sql.to_string(), stmt));
        let mut size: usize = self.0.iter().map(|k| k.0.len()).sum();
        while self.0.len() > Self::MOST || size > Self::TEXTS {
            size -= self.0.remove(0).0.len();
        }
    }
}

/// Whether kept statements are still right after `sql`. Turso compares the
/// schema's number with that of the statement each time, for temporary tables
/// too. But a rollback sets the number back, and later changes may then reach it
/// again, so kept statements have to go. New statistics give other plans.
fn harmless(sql: &str) -> bool {
    let known = [
        "BEGIN",
        "COMMIT",
        "SAVEPOINT",
        "RELEASE",
        "CREATE TEMP TABLE",
        "DROP TABLE temp.",
    ];
    known.iter().any(|k| sql.starts_with(k)) && !sql.contains("ROLLBACK")
}

/// One Turso database and one connection to it.
pub struct TursoConn {
    io: Arc<dyn IO>,
    // Kept alive for the connection's sake; also the handle for new connections.
    db: Arc<Database>,
    conn: Arc<Connection>,
    kept: Mutex<Kept>,
    scratch: bool,
}

/// In-memory IO. In the browser, its clock comes from JavaScript.
fn memory_io() -> Arc<dyn IO> {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    return Arc::new(crate::wasm_io::JsClockMemoryIO::new());
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    Arc::new(turso_core::MemoryIO::new())
}

impl TursoConn {
    /// Open (or create) the database file at `path`. `""` or `":memory:"`
    /// opens a private in-memory database.
    pub fn open(path: &str) -> Result<TursoConn, SqlError> {
        Self::open_with(path, TursoOptions::default())
    }

    pub fn open_with(path: &str, opts: TursoOptions) -> Result<TursoConn, SqlError> {
        let memory = path.is_empty() || path == ":memory:";
        if opts.scratch && !memory {
            return Err(SqlError::new("`scratch` is only for a database in memory"));
        }
        let io: Arc<dyn IO> = if memory {
            memory_io()
        } else {
            Arc::new(PlatformIO::new().map_err(err)?)
        };
        let path = match memory {
            // For `ATTACH`, Turso only takes our IO if this one has a name.
            true if opts.scratch || BROWSER => own_name("main"),
            true => ":memory:".into(),
            false => path.into(),
        };
        Self::open_on(io, &path, opts)
    }

    /// An in-memory database on the given IO. On wasm32 the caller supplies
    /// an IO whose clock works there (std's clock panics on that target).
    pub fn open_with_io(io: Arc<dyn IO>) -> Result<TursoConn, SqlError> {
        let path = match BROWSER {
            true => own_name("main"),
            false => ":memory:".into(),
        };
        Self::open_on(io, &path, TursoOptions::default())
    }

    fn open_on(io: Arc<dyn IO>, path: &str, opts: TursoOptions) -> Result<TursoConn, SqlError> {
        let db_opts = DatabaseOpts::new()
            .with_views(opts.materialized_views)
            .with_index_method(opts.index_methods)
            .with_attach(opts.scratch || BROWSER);
        let name = "edit_distance".to_string();
        let f = ExternalFunc::new_native_scalar(name, FunctionArity::Exact(2), true, EditDistance);
        let options = OpenOptions::new(Arc::new(turso_sqlite::SqliteDialect))
            .db_opts(db_opts)
            .extension_function(f.map_err(err)?);
        let db = Database::open(io.clone(), path, options).map_err(err)?;
        Self::connect(io, db, opts.scratch || BROWSER)
    }

    fn connect(io: Arc<dyn IO>, db: Arc<Database>, scratch: bool) -> Result<TursoConn, SqlError> {
        let conn = db
            .connect(ConnectOpts::new(SessionRole::Superuser))
            .map_err(err)?;
        if scratch {
            let sql = format!("ATTACH '{}' AS scratch", own_name("scratch"));
            conn.prepare_execute_batch(&sql).map_err(err)?;
        }
        Ok(TursoConn {
            io,
            db,
            conn,
            kept: Mutex::default(),
            scratch,
        })
    }

    /// A second connection to the same database.
    pub fn reconnect(&self) -> Result<TursoConn, SqlError> {
        Self::connect(self.io.clone(), self.db.clone(), self.scratch)
    }

    pub fn core(&self) -> &Arc<Connection> {
        &self.conn
    }

    fn sql<'a>(&self, sql: &'a str) -> Cow<'a, str> {
        match self.scratch {
            true => in_scratch(sql).into(),
            false => sql.into(),
        }
    }

    fn prepare(&self, sql: &str) -> Result<Statement, SqlError> {
        self.conn.prepare(&*self.sql(sql)).map_err(err)
    }

    /// Run a statement that is kept, or will be. It isn't in the list while it
    /// runs, since a callback may run the same one, and an error drops it.
    fn cached<R>(
        &self,
        sql: &str,
        run: impl FnOnce(&mut Statement) -> Result<R, SqlError>,
    ) -> Result<R, SqlError> {
        let kept = || self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        let old = kept().take(sql);
        let mut stmt = match old {
            Some(s) => s,
            None => self.prepare(sql)?,
        };
        let out = run(&mut stmt)?;
        stmt.reset().map_err(err)?;
        // They may hold large texts.
        stmt.clear_bindings();
        kept().put(sql, stmt);
        Ok(out)
    }

    /// Drive `stmt` to completion, calling `f` on every row.
    fn drive(
        &self,
        stmt: &mut Statement,
        f: &mut dyn FnMut(&dyn SqlRow) -> Result<(), SqlError>,
    ) -> Result<(), SqlError> {
        loop {
            match stmt.step_with_structured_errors().map_err(err)? {
                StepResult::Row => {
                    let row = stmt.row().ok_or_else(|| SqlError {
                        message: "no row after StepResult::Row".into(),
                        sqlite_code: None,
                    })?;
                    f(&TursoRow(row))?;
                }
                StepResult::Done => return Ok(()),
                // The statement saved its state; wait for IO, then resume.
                StepResult::IO | StepResult::Yield => self.io.step().map_err(err)?,
                StepResult::Sleep { duration } => {
                    // A busy handler asked to retry later. Pump IO first:
                    // the lock holder may be this process.
                    self.io.step().map_err(err)?;
                    std::thread::sleep(duration);
                }
                StepResult::Busy => return Err(err(LimboError::Busy)),
                StepResult::Interrupt => return Err(err(LimboError::Interrupt)),
            }
        }
    }

    /// Run a program built by [`crate::vdbe`], calling `f` on every row.
    pub fn query_program(
        &self,
        program: turso_core::vdbe::Program,
        f: &mut dyn FnMut(&dyn SqlRow) -> Result<(), SqlError>,
    ) -> Result<(), SqlError> {
        let mut stmt = crate::vdbe::statement(&self.conn, program)?;
        self.drive(&mut stmt, f)
    }

    fn bind_named(stmt: &mut Statement, params: &[(&str, SqlValue)]) -> Result<(), SqlError> {
        for (name, v) in params {
            let idx = stmt.parameter_index(name).ok_or_else(|| {
                SqlError::new(format!("no parameter named {name} in: {}", stmt.get_sql()))
            })?;
            stmt.bind_at(idx, to_turso(v)?).map_err(err)?;
        }
        Ok(())
    }

    fn bind_positional(stmt: &mut Statement, params: &[SqlValue]) -> Result<(), SqlError> {
        for (i, v) in params.iter().enumerate() {
            let idx = NonZero::<usize>::MIN.saturating_add(i);
            stmt.bind_at(idx, to_turso(v)?).map_err(err)?;
        }
        Ok(())
    }
}

/// One statement may hold several `;`-separated statements in
/// `execute_batch`; `Connection::prepare_execute_batch` runs them all.
impl SqlConn for TursoConn {
    fn dialect(&self) -> Dialect {
        Dialect::Turso
    }

    fn execute_batch(&self, sql: &str) -> Result<(), SqlError> {
        let forget = || {
            let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
            kept.0.clear();
        };
        if !harmless(sql) {
            forget();
        }
        let out = self
            .conn
            .prepare_execute_batch(&*self.sql(sql))
            .map_err(err);
        if out.is_err() {
            forget();
        }
        out
    }

    fn execute(&self, sql: &str, params: &[SqlValue]) -> Result<usize, SqlError> {
        let mut stmt = self.prepare(sql)?;
        Self::bind_positional(&mut stmt, params)?;
        self.drive(&mut stmt, &mut |_| Ok(()))?;
        Ok(stmt.n_change() as usize)
    }

    fn query(
        &self,
        sql: &str,
        params: &[SqlValue],
        f: &mut dyn FnMut(&dyn SqlRow) -> Result<(), SqlError>,
    ) -> Result<(), SqlError> {
        let mut stmt = self.prepare(sql)?;
        Self::bind_positional(&mut stmt, params)?;
        self.drive(&mut stmt, f)
    }

    fn query_named(
        &self,
        sql: &str,
        params: &[(&str, SqlValue)],
        f: &mut dyn FnMut(&dyn SqlRow) -> Result<(), SqlError>,
    ) -> Result<(), SqlError> {
        let mut stmt = self.prepare(sql)?;
        Self::bind_named(&mut stmt, params)?;
        self.drive(&mut stmt, f)
    }

    fn query_named_stats(
        &self,
        sql: &str,
        params: &[(&str, SqlValue)],
    ) -> Result<Option<QueryRunStats>, SqlError> {
        // `prepare` makes a new statement, so its metrics count this run only.
        let mut stmt = self.prepare(sql)?;
        Self::bind_named(&mut stmt, params)?;
        let mut n = 0u64;
        self.drive(&mut stmt, &mut |_| {
            n += 1;
            Ok(())
        })?;
        let m = stmt.metrics();
        let counters = vec![
            ("vm_step", m.insn_executed),
            ("rows_read", m.rows_read),
            ("fullscan_step", m.fullscan_steps),
            ("index_step", m.index_steps),
            ("btree_seek", m.btree_seeks),
            ("btree_deferred_seek", m.btree_deferred_seeks),
            ("btree_next", m.btree_next + m.btree_prev),
            ("sort", m.sort_operations),
        ];
        Ok(Some(QueryRunStats { rows: n, counters }))
    }

    fn query_cached(
        &self,
        sql: &str,
        params: &[SqlValue],
        f: &mut dyn FnMut(&dyn SqlRow) -> Result<(), SqlError>,
    ) -> Result<(), SqlError> {
        self.cached(sql, |stmt| {
            Self::bind_positional(stmt, params)?;
            self.drive(stmt, f)
        })
    }

    fn execute_cached(&self, sql: &str, params: &[SqlValue]) -> Result<usize, SqlError> {
        self.cached(sql, |stmt| {
            Self::bind_positional(stmt, params)?;
            self.drive(stmt, &mut |_| Ok(()))?;
            Ok(stmt.n_change() as usize)
        })
    }

    fn query_named_cached(
        &self,
        sql: &str,
        params: &[(&str, SqlValue)],
        f: &mut dyn FnMut(&dyn SqlRow) -> Result<(), SqlError>,
    ) -> Result<(), SqlError> {
        self.cached(sql, |stmt| {
            Self::bind_named(stmt, params)?;
            self.drive(stmt, f)
        })
    }

    fn set_stop(&self, stop: Option<Stop>) -> bool {
        self.conn.set_progress_handler(STEPS, stop);
        true
    }

    fn max_variables(&self) -> usize {
        MAX_VARIABLES
    }

    fn column_count(&self, sql: &str) -> Result<usize, SqlError> {
        Ok(self.prepare(sql)?.num_columns())
    }
}

struct TursoRow<'a>(&'a turso_core::Row);

impl SqlRow for TursoRow<'_> {
    fn get_value(&self, idx: usize) -> Result<SqlValue, SqlError> {
        if idx >= self.0.len() {
            return Err(SqlError::new(format!("column {idx} out of range")));
        }
        Ok(match self.0.get_value(idx) {
            Value::Null => SqlValue::Null,
            Value::Numeric(Numeric::Integer(i)) => SqlValue::Integer(*i),
            Value::Numeric(Numeric::Float(d)) => SqlValue::Real(f64::from(*d)),
            Value::Text(t) => SqlValue::Text(t.as_str().to_string()),
            Value::Blob(b) => SqlValue::Blob(b.to_vec()),
        })
    }

    fn column_count(&self) -> usize {
        self.0.len()
    }
}

fn to_turso(v: &SqlValue) -> Result<Value, SqlError> {
    Ok(match v {
        SqlValue::Null => Value::Null,
        SqlValue::Integer(i) => Value::from_i64(*i),
        SqlValue::Real(r) => Value::Numeric(Numeric::Float(Double::new(*r))),
        SqlValue::Text(s) => Value::from_text(s.clone()),
        SqlValue::Blob(b) => {
            Value::from_slice(b).map_err(|e| SqlError::new(format!("blob: {e}")))?
        }
    })
}

#[cfg(test)]
mod tests {
    use super::in_scratch;

    #[test]
    fn temporary_tables_go_to_scratch() {
        for (sql, want) in [
            (
                r#"INSERT INTO temp."a" SELECT x FROM main."a", temp.b"#,
                r#"INSERT INTO scratch."a" SELECT x FROM main."a", scratch.b"#,
            ),
            (
                "CREATE TEMP TABLE t (x); CREATE TEMP TABLE IF NOT EXISTS \"t.r\" (x)",
                "CREATE TABLE scratch.t (x); CREATE TABLE IF NOT EXISTS scratch.\"t.r\" (x)",
            ),
            // What only looks like one.
            (
                r#"SELECT 'temp.a', 'it''s temp.', "temp.b", attemp.c, é.temp"#,
                r#"SELECT 'temp.a', 'it''s temp.', "temp.b", attemp.c, é.temp"#,
            ),
        ] {
            assert_eq!(in_scratch(sql), want);
        }
    }
}
