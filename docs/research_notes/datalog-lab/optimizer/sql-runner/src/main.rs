//! Private fixture protocol for delegated.py. Only in-memory databases.
use mentat_turso_conn::TursoConn;
use rusqlite::{Connection, StatementStatus};
use serde_json::{json, Value};
use sql_traits::conn::SqlConn;
use std::{
    error::Error,
    io::{self, BufRead},
    time::Instant,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
enum Db {
    Sqlite(Connection),
    Turso(TursoConn),
}

impl Db {
    fn execute(&self, sql: &str) -> Result<()> {
        match self {
            Self::Sqlite(db) => db.execute_batch(sql)?,
            Self::Turso(db) => db.execute_batch(sql)?,
        }
        Ok(())
    }

    // A single text column, or the detail column of EXPLAIN QUERY PLAN.
    fn strings(&self, sql: &str, column: usize) -> Result<Vec<String>> {
        let mut out = vec![];
        match self {
            Self::Sqlite(db) => {
                let mut stmt = db.prepare(sql)?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    out.push(row.get(column)?);
                }
            }
            Self::Turso(db) => db.query(sql, &[], &mut |r| {
                out.push(r.get_text(column)?);
                Ok(())
            })?,
        }
        Ok(out)
    }

    fn measure(&self, sql: &str, expected: &[(i64, i64)]) -> Result<Value> {
        let mut answer: Vec<(i64, i64)> = Vec::new();
        let start = Instant::now();
        let prepared;
        let done;
        let counters = match self {
            Self::Sqlite(db) => {
                let mut stmt = db.prepare(sql)?;
                prepared = Instant::now();
                {
                    let mut rows = stmt.query([])?;
                    while let Some(row) = rows.next()? {
                        answer.push((row.get(0)?, row.get(1)?));
                    }
                }
                done = Instant::now();
                json!({"vm_steps":stmt.get_status(StatementStatus::VmStep),
                       "fullscan_steps":stmt.get_status(StatementStatus::FullscanStep),
                       "autoindex_rows":stmt.get_status(StatementStatus::AutoIndex),
                       "reprepares":stmt.get_status(StatementStatus::RePrepare)})
            }
            Self::Turso(db) => {
                let mut stmt = db.core().prepare(sql)?;
                prepared = Instant::now();
                stmt.run_with_row_callback(|row| {
                    answer.push((row.get(0)?, row.get(1)?));
                    Ok(())
                })?;
                done = Instant::now();
                let m = stmt.metrics();
                json!({"vm_steps":m.insn_executed, "fullscan_steps":m.fullscan_steps,
                       "btree_seeks":m.btree_seeks, "rows_read":m.rows_read})
            }
        };
        answer.sort_unstable();
        if answer != expected {
            return Err(format!(
                "incorrect rows for {sql}: expected {}, got {}",
                expected.len(),
                answer.len()
            )
            .into());
        }
        Ok(
            json!({"prepare_ns":(prepared-start).as_nanos(), "execute_ns":(done-prepared).as_nanos(),
                  "counters":counters}),
        )
    }
}

fn main() -> Result<()> {
    let db = match std::env::args().nth(1).as_deref() {
        Some("sqlite") => Db::Sqlite(Connection::open_in_memory()?),
        Some("turso") => Db::Turso(TursoConn::open(":memory:")?),
        _ => return Err("expected sqlite or turso".into()),
    };
    let mut expected = Vec::new();
    for line in io::stdin().lock().lines() {
        let req: Value = serde_json::from_str(&line?)?;
        let sql = req["sql"].as_str().unwrap_or_default();
        let reply = match req["action"].as_str() {
            Some("execute") => {
                db.execute(sql)?;
                Value::Null
            }
            Some("expect") => {
                expected = serde_json::from_value(req["rows"].clone())?;
                expected.sort_unstable();
                Value::Null
            }
            Some("strings") => json!(db.strings(sql, 0)?),
            Some("plan") => json!(db.strings(&format!("EXPLAIN QUERY PLAN {sql}"), 3)?),
            Some("run") => db.measure(sql, &expected)?,
            _ => return Err("invalid command".into()),
        };
        println!("{reply}");
    }
    Ok(())
}
