// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Indexes that we made for a query, and when to drop them again.
//!
//! Each row that is written has to go into each index of its table too. So an index
//! that no query looks into any more should go. It comes back if queries want it.
//!
//! Keeping it costs something for each row, and making it again costs about the same
//! for each row of the table. So it goes once as many rows have changed, since a query
//! could last use it, as half of what the table has now. Then we never waste much more
//! than the best choice would have.
//!
//! That is counted in memory, and written with the changes themselves once it is
//! worth it. Declared indexes, and those that others made, stay.

use std::collections::BTreeMap;
use std::sync::Arc;

use sql_traits::conn::{SqlConn, SqlValue};

use crate::check::Rel;
use crate::compile::{index_name, quote, Uses};
use crate::db::Db;
use crate::error::Result;

pub(crate) const CATALOG: &str = "CREATE TABLE IF NOT EXISTS _dl_index (
    name TEXT PRIMARY KEY, rel TEXT NOT NULL, tbl TEXT NOT NULL, first INTEGER NOT NULL,
    idle INTEGER NOT NULL)";

/// Rows that may go uncounted if the program ends.
const LOST: i64 = 100;

#[derive(Clone, Debug)]
pub(crate) struct Made {
    rel: String,
    table: String,
    /// The column it starts with.
    first: usize,
    /// Rows that changed since a query could use it, and what the file says.
    idle: i64,
    written: i64,
    /// What `idle` was when we last counted the table's rows.
    counted: i64,
}

/// By name.
pub(crate) type Indexes = BTreeMap<String, Made>;

pub(crate) fn load(conn: &impl SqlConn) -> Result<Indexes> {
    let mut out = Indexes::new();
    let sql = "SELECT name, rel, tbl, first, idle FROM _dl_index";
    conn.query(sql, &[], &mut |r| {
        let made = Made {
            rel: r.get_text(1)?,
            table: r.get_text(2)?,
            first: r.get_i64(3)? as usize,
            idle: r.get_i64(4)?,
            written: r.get_i64(4)?,
            counted: 0,
        };
        out.insert(r.get_text(0)?, made);
        Ok(())
    })?;
    Ok(out)
}

impl<C: SqlConn> Db<C> {
    /// Make an index because of a query.
    pub(crate) fn index_for_query(&self, rel: &Rel, cols: &[usize]) -> Result<()> {
        self.index(rel, cols, false)?;
        if rel.indexes.iter().any(|i| i == cols) {
            return Ok(());
        }
        let names: Vec<&str> = cols.iter().map(|i| rel.cols[*i].name.as_str()).collect();
        // With quotes.
        let name = index_name(&rel.name, &names);
        let made = Made {
            rel: rel.name.clone(),
            table: rel.table.clone(),
            first: cols[0],
            idle: 0,
            written: 0,
            counted: 0,
        };
        let sql = "INSERT OR REPLACE INTO _dl_index VALUES (?, ?, ?, ?, 0)";
        let args: [SqlValue; 4] = [
            name.as_str().into(),
            rel.name.as_str().into(),
            rel.table.as_str().into(),
            (cols[0] as i64).into(),
        ];
        self.conn.execute(sql, &args)?;
        self.known.made_indexes.borrow_mut().insert(name, made);
        Ok(())
    }

    /// A query looks for rows by these columns.
    pub(crate) fn uses(&self, uses: &Uses) {
        for m in self.known.made_indexes.borrow_mut().values_mut() {
            if uses.contains(&(m.rel.clone(), m.first)) {
                (m.idle, m.counted) = (0, 0);
            }
        }
    }

    pub(crate) fn wrote_rows(&self, table: &str, rows: usize) {
        for m in self.known.made_indexes.borrow_mut().values_mut() {
            if m.table == table {
                m.idle += rows as i64;
            }
        }
    }

    /// Before the commit of a transaction that wrote something: drop what isn't worth
    /// its keep, and write down the rest.
    pub(crate) fn drop_idle(&self) -> Result<()> {
        let mut gone = Vec::new();
        for (name, m) in self.known.made_indexes.borrow_mut().iter_mut() {
            if m.idle >= self.count_from.max(1) && m.idle > m.written {
                let (table, half) = (quote(&m.table), m.idle.saturating_mul(2));
                let mut few = self.most_rows(&table)? <= half;
                if !few && m.idle >= 2 * m.counted {
                    // The rowids may be far apart. Seldom enough that all the counts
                    // together don't read many more rows than were written.
                    m.counted = m.idle;
                    few = self.rows_up_to(&table, half.saturating_add(1))? <= half;
                }
                if few {
                    gone.push(name.clone());
                    continue;
                }
            }
            if (m.idle == 0 && m.written > 0) || m.idle >= 2 * m.written + LOST {
                let sql = "UPDATE _dl_index SET idle = ? WHERE name = ?";
                self.conn
                    .execute_cached(sql, &[m.idle.into(), name.as_str().into()])?;
                m.written = m.idle;
            }
        }
        for name in gone {
            let sql = format!("DROP INDEX IF EXISTS {name}");
            self.conn.execute_batch(&sql)?;
            self.forget_index(&name)?;
        }
        Ok(())
    }

    fn forget_index(&self, name: &str) -> Result<()> {
        let made = self.known.made_indexes.borrow_mut().remove(name);
        let sql = "DELETE FROM _dl_index WHERE name = ?";
        self.conn.execute(sql, &[name.into()])?;
        if let Some(m) = made {
            let mut indexed = self.indexed.borrow_mut();
            let same = |i: &(String, Vec<usize>)| i.0 == m.rel && i.1.first() == Some(&m.first);
            Arc::make_mut(&mut indexed).retain(|i| !same(i));
        }
        Ok(())
    }

    /// The table of `rel` is gone, or another one now.
    pub(crate) fn forget_indexes(&self, rel: &str) -> Result<()> {
        let of = self.known.made_indexes.borrow();
        let names: Vec<String> = of
            .iter()
            .filter(|(_, m)| m.rel == rel)
            .map(|(n, _)| n.clone())
            .collect();
        drop(of);
        names.iter().try_for_each(|n| self.forget_index(n))
    }
}
