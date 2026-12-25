// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! A connection that somebody else can tell to stop.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use mentat_turso::TursoConn;
use sql_traits::conn::{Dialect, SqlConn, SqlError, SqlRow, SqlValue};

struct Shared {
    asked: AtomicBool,
    /// A transaction is being kept or undone, and has to finish that.
    ending: Mutex<bool>,
    interrupt: Box<dyn Fn() + Send + Sync>,
}

/// Stops what a [`Conn`] is doing, from another thread.
#[derive(Clone)]
pub struct Stopper(Arc<Shared>);

impl Stopper {
    /// Everything but the end of a transaction fails from now on, so that it is undone.
    /// Call it again until it worked: between two statements there is nothing to interrupt.
    pub fn stop(&self) {
        self.0.asked.store(true, Ordering::SeqCst);
        let ending = self.0.ending.lock().unwrap_or_else(PoisonError::into_inner);
        if !*ending {
            (self.0.interrupt)();
        }
    }

    /// Before the next task.
    pub fn reset(&self) {
        self.0.asked.store(false, Ordering::SeqCst);
    }

    pub fn asked(&self) -> bool {
        self.0.asked.load(Ordering::SeqCst)
    }

    fn check(&self) -> Result<(), SqlError> {
        if self.asked() {
            return Err(SqlError::new("stopped"));
        }
        Ok(())
    }
}

pub struct Conn {
    conn: TursoConn,
    stopper: Stopper,
}

type EachRow<'a> = &'a mut dyn FnMut(&dyn SqlRow) -> Result<(), SqlError>;

impl Conn {
    pub fn open(path: &str) -> Result<Conn, SqlError> {
        let conn = TursoConn::open(path)?;
        let core = Arc::clone(conn.core());
        let shared = Shared {
            asked: AtomicBool::new(false),
            ending: Mutex::new(false),
            interrupt: Box::new(move || core.interrupt()),
        };
        Ok(Conn {
            conn,
            stopper: Stopper(Arc::new(shared)),
        })
    }

    pub fn stopper(&self) -> Stopper {
        self.stopper.clone()
    }

    fn rows(
        &self,
        f: EachRow,
        run: impl FnOnce(EachRow) -> Result<(), SqlError>,
    ) -> Result<(), SqlError> {
        self.stopper.check()?;
        run(&mut |row| {
            self.stopper.check()?;
            f(row)
        })
    }
}

impl SqlConn for Conn {
    fn dialect(&self) -> Dialect {
        self.conn.dialect()
    }

    fn execute_batch(&self, sql: &str) -> Result<(), SqlError> {
        let undo = sql.starts_with("ROLLBACK");
        if !undo {
            self.stopper.check()?;
        }
        if !undo && sql != "COMMIT" {
            return self.conn.execute_batch(sql);
        }
        let ending = |on| {
            let lock = &self.stopper.0.ending;
            *lock.lock().unwrap_or_else(PoisonError::into_inner) = on;
        };
        ending(true);
        let out = self.conn.execute_batch(sql);
        ending(false);
        out
    }

    fn execute(&self, sql: &str, params: &[SqlValue]) -> Result<usize, SqlError> {
        self.stopper.check()?;
        self.conn.execute(sql, params)
    }

    fn query(&self, sql: &str, params: &[SqlValue], f: EachRow) -> Result<(), SqlError> {
        self.rows(f, |f| self.conn.query(sql, params, f))
    }

    fn query_named(
        &self,
        sql: &str,
        params: &[(&str, SqlValue)],
        f: EachRow,
    ) -> Result<(), SqlError> {
        self.rows(f, |f| self.conn.query_named(sql, params, f))
    }

    fn max_variables(&self) -> usize {
        self.conn.max_variables()
    }

    fn column_count(&self, sql: &str) -> Result<usize, SqlError> {
        self.conn.column_count(sql)
    }

    fn query_cached(&self, sql: &str, params: &[SqlValue], f: EachRow) -> Result<(), SqlError> {
        self.rows(f, |f| self.conn.query_cached(sql, params, f))
    }

    fn execute_cached(&self, sql: &str, params: &[SqlValue]) -> Result<usize, SqlError> {
        self.stopper.check()?;
        self.conn.execute_cached(sql, params)
    }

    fn query_named_cached(
        &self,
        sql: &str,
        params: &[(&str, SqlValue)],
        f: EachRow,
    ) -> Result<(), SqlError> {
        self.rows(f, |f| self.conn.query_named_cached(sql, params, f))
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use crate::session::Session;

    /// Whatever it was doing, the next program finds the rows as before.
    #[test]
    fn stops_and_goes_on() {
        let mut s = Session::open(":memory:").unwrap();
        let facts: String = (0..2_000).map(|i| format!("n({i}). ")).collect();
        s.run(&format!(".rel n(a: int) {facts}")).unwrap();
        let slow = "?- n(A), n(B), n(C), A + B + C = -1.";
        // Rows that come one after the other, one long statement, many short ones, a write.
        for src in [
            slow,
            "?- n(A), n(B).",
            "up(X) :- n(X), X = 0. up(Y) :- up(X), Y = X + 1, Y < 9000000. ?- up(X), X < 0.",
            ".store m m(A, B) :- n(A), n(B). ?- m(1, 2).",
            "n(-7). delete n(A) :- n(A), A > 5. ?- n(A), n(B), n(C), n(D), A + B + C + D = -1.",
        ] {
            for wait in [0, 3, 40, 300] {
                s.stopper().reset();
                let stopper = s.stopper();
                let (send, done) = std::sync::mpsc::channel::<()>();
                let helper = std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(wait));
                    let t = Instant::now();
                    while done.recv_timeout(Duration::from_millis(5)).is_err() {
                        stopper.stop();
                    }
                    t.elapsed()
                });
                let out = s.run(src);
                send.send(()).unwrap();
                let took = helper.join().unwrap();
                assert!(took < Duration::from_secs(3), "{src} {took:?}");
                if wait < 40 || src == slow {
                    assert!(
                        out.is_err_and(|e| e.message.contains("stopped")
                            || e.message.to_lowercase().contains("interrupt")),
                        "{src}"
                    );
                }
                s.stopper().reset();
                s.run("n(5000). delete n(5000).").unwrap();
                let n = s.db.run("k(count()) :- n(_). ?- k(X).").unwrap();
                assert_eq!(n[0].rows[0][0].to_string(), "2000", "{src}");
                s.db.drop_rules("k").unwrap();
                s.db.drop_rules("m").ok();
                s.db.drop_rules("up").ok();
            }
        }
    }
}
