// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Runs an annotated SQL script on the pinned Turso, for schema and fixpoint
//! experiments. See `docs/research_notes/datalog-lab/README.md`.
//!
//!     schema_lab DB SCRIPT [TIMEOUT_SECS]
//!
//! A script is a list of blocks, each opened by a directive line:
//!
//! - `--@ exec LABEL`: run the statements once, report the total time.
//! - `--@ query LABEL`: one query; best time of up to 3 runs, rows read, and an
//!   order-independent hash of the result, to compare schemas.
//! - `--@ plan LABEL`: `EXPLAIN QUERY PLAN` of one query.
//! - `--@ rounds LABEL`: repeat the statements until the last one changes no
//!   rows. `{r}` / `{r1}` are the current and next round, from 0.
//! - `--@ rowid TABLE LABEL`: repeat until TABLE stops growing. `{lo}` / `{hi}`
//!   bound the rowids added by the previous round (`rowid > {lo} AND rowid <=
//!   {hi}`), so an insert-only relation is its own delta.

use std::collections::hash_map::DefaultHasher;
use std::error::Error;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use mentat_turso_conn::{TursoConn, TursoOptions};
use sql_traits::conn::{SqlConn, SqlValue};

type Res<T> = Result<T, Box<dyn Error>>;

fn split(sql: &str) -> Vec<&str> {
    // Scripts keep `;` at line ends only.
    sql.split(";\n")
        .map(|s| s.trim().trim_end_matches(';'))
        .filter(|s| !s.is_empty())
        .collect()
}

fn rows(conn: &TursoConn, sql: &str) -> Res<Vec<String>> {
    let mut out = Vec::new();
    conn.query(sql, &[], &mut |row| {
        let mut cells = Vec::new();
        for i in 0..row.column_count() {
            cells.push(match row.get_value(i)? {
                SqlValue::Null => "∅".to_string(),
                SqlValue::Integer(n) => n.to_string(),
                SqlValue::Real(r) => r.to_string(),
                SqlValue::Text(t) => t,
                SqlValue::Blob(b) => format!("{b:?}"),
            });
        }
        out.push(cells.join("|"));
        Ok(())
    })?;
    Ok(out)
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}

fn scalar(conn: &TursoConn, sql: &str) -> Res<i64> {
    Ok(rows(conn, sql)?
        .first()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0))
}

fn query(conn: &TursoConn, label: &str, sql: &str) -> Res<()> {
    let mut best = Duration::MAX;
    let mut result = Vec::new();
    for _ in 0..3 {
        let t = Instant::now();
        result = rows(conn, sql)?;
        best = best.min(t.elapsed());
        if t.elapsed() > Duration::from_secs(2) {
            break;
        }
    }
    result.sort();
    let mut h = DefaultHasher::new();
    result.hash(&mut h);
    let read = if best < Duration::from_secs(2) {
        conn.query_named_stats(sql, &[])?
            .and_then(|s| s.counters.iter().find(|c| c.0 == "rows_read").map(|c| c.1))
            .map_or("-".to_string(), |n| n.to_string())
    } else {
        "-".to_string()
    };
    println!(
        "query  {label:<34} {:>10.2} ms  rows={:<8} read={read:<10} hash={:08x}",
        ms(best),
        result.len(),
        h.finish() as u32
    );
    if std::env::var_os("LAB_SHOW").is_some() {
        result
            .iter()
            .take(12)
            .for_each(|r| println!("         {r}"));
    }
    Ok(())
}

fn block(conn: &TursoConn, kind: &str, label: &str, body: &str) -> Res<()> {
    let stmts = split(body);
    let t = Instant::now();
    match kind {
        "exec" => {
            for s in &stmts {
                conn.execute(s, &[])?;
            }
            println!("exec   {label:<34} {:>10.2} ms", ms(t.elapsed()));
        }
        "query" => {
            for s in &stmts {
                query(conn, label, s)?;
            }
        }
        "plan" => {
            for s in &stmts {
                println!("plan   {label}");
                for r in rows(conn, &format!("EXPLAIN QUERY PLAN {s}"))? {
                    println!("         {r}");
                }
            }
        }
        "rounds" => {
            conn.execute_batch("BEGIN")?;
            let mut r = 0;
            loop {
                let mut changed = 0;
                for s in &stmts {
                    let s = s
                        .replace("{r1}", &(r + 1).to_string())
                        .replace("{r}", &r.to_string());
                    changed = conn.execute(&s, &[])?;
                }
                r += 1;
                if changed == 0 {
                    break;
                }
            }
            conn.execute_batch("COMMIT")?;
            println!(
                "fix    {label:<34} {:>10.2} ms  rounds={r}",
                ms(t.elapsed())
            );
        }
        "rowid" => {
            let (table, label) = label.split_once(' ').ok_or("rowid TABLE LABEL")?;
            let max = format!("SELECT max(rowid) FROM {table}");
            conn.execute_batch("BEGIN")?;
            let (mut lo, mut hi, mut n) = (0, scalar(conn, &max)?, 0);
            while hi > lo {
                for s in &stmts {
                    let s = s
                        .replace("{lo}", &lo.to_string())
                        .replace("{hi}", &hi.to_string());
                    conn.execute(&s, &[])?;
                }
                n += 1;
                (lo, hi) = (hi, scalar(conn, &max)?);
            }
            conn.execute_batch("COMMIT")?;
            println!(
                "fix    {label:<34} {:>10.2} ms  rounds={n}",
                ms(t.elapsed())
            );
        }
        other => return Err(format!("unknown directive {other}").into()),
    }
    Ok(())
}

fn main() -> Res<()> {
    let args: Vec<String> = std::env::args().collect();
    let [_, db, script, rest @ ..] = args.as_slice() else {
        return Err("usage: schema_lab DB SCRIPT [TIMEOUT_SECS]".into());
    };
    let timeout = rest.first().map_or(Ok(20), |s| s.parse())?;
    let conn = TursoConn::open_with(
        db,
        TursoOptions {
            materialized_views: true,
            index_methods: true,
            ..TursoOptions::default()
        },
    )?;
    conn.core().set_query_timeout(Duration::from_secs(timeout));

    let text = std::fs::read_to_string(script)?;
    for b in text.split("--@ ").skip(1) {
        let (head, body) = b.split_once('\n').ok_or("directive without a body")?;
        let (kind, label) = head
            .trim()
            .split_once(' ')
            .ok_or("directive without a label")?;
        let t = Instant::now();
        if let Err(e) = block(&conn, kind, label, body) {
            println!("FAIL   {label:<34} {:>10.2} ms  {e}", ms(t.elapsed()));
            // A failed fixpoint leaves its transaction open.
            let _ = conn.execute_batch("ROLLBACK");
        }
    }
    Ok(())
}
