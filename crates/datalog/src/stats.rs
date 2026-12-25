// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! What the database knows about its tables, and indexes for joins.
//!
//! For a query without recursion, the database chooses the order of the joins.
//! It does that well with `ANALYZE`, which counts the rows of a table and how many
//! share a value in each index. It never does so by itself, so we do:
//!
//! - when a table is first used, if nobody has;
//! - when as many rows have changed as the table had at the last count, so the
//!   time for it stays in proportion to that for the changes;
//! - when it gets another index.
//!
//! A table without counts is taken to have a million rows. So once one table has
//! been counted, the others are too, however small: otherwise the database would
//! start from the wrong end of a join between them.
//!
//! Turso (0.9.0-pre.9) only takes note of new counts outside of a transaction that
//! writes. So this happens before a transaction, for all until then.
//!
//! An index for a join is made when a query needs it for the second time. We name
//! the atom where the database will probably start, and take the columns that lead
//! from there to the others.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use sql_traits::conn::{SqlConn, SqlValue};

use crate::check::{Rel, Schema};
use crate::compile::{quote, Join};
use crate::db::Db;
use crate::error::Result;
use crate::probe::Rows;
use crate::store::saved;

/// Tables with fewer rows need no index and no counts of their own.
pub(crate) const MANY: i64 = 500;

/// Rows we expect of something that isn't a table.
const DERIVED: f64 = 1000.0;

/// How many rows we expect one known column to leave out of one, if it isn't a
/// key.
const FIXED: f64 = 10.0;

/// More tables than this are quicker to count all at once.
const EACH: usize = 8;

/// A relation, and the columns of an index for it.
type Wish = (String, Vec<usize>);

#[derive(Default)]
pub(crate) struct Stats {
    /// The rules and declarations when we last looked for new tables.
    state: u64,
    /// The rows that each table had at the last count.
    pub rows: Arc<Rows>,
    /// How many of them share a value in a column that an index starts with.
    share: BTreeMap<(String, String), i64>,
    /// Those that changed since.
    changed: BTreeMap<String, i64>,
    /// Tables that we haven't looked at.
    look: BTreeSet<String>,
    /// Small tables without counts, while no other has them.
    small: BTreeSet<String>,
    /// Whether any table has counts.
    any: bool,
    /// Indexes that queries could use, and how many did.
    wanted: BTreeMap<Wish, (Rel, u32)>,
}

/// Nothing if it is null.
fn text(v: SqlValue) -> Option<String> {
    match v {
        SqlValue::Text(s) => Some(s.to_string()),
        _ => None,
    }
}

/// Rows that changed in a table.
pub(crate) fn note(stats: &RefCell<Stats>, table: &str, rows: usize) {
    if rows > 0 {
        let mut s = stats.borrow_mut();
        *s.changed.entry(table.to_string()).or_default() += rows as i64;
    }
}

/// The same, for a table that only some queries read.
pub(crate) fn note_known(stats: &RefCell<Stats>, table: &str, rows: usize) {
    if stats.borrow().rows.of.contains_key(table) {
        note(stats, table, rows);
    }
}

/// Forget a relation and its table.
pub(crate) fn gone(stats: &RefCell<Stats>, rel: &str, table: &str) {
    let mut s = stats.borrow_mut();
    Arc::make_mut(&mut s.rows).of.remove(table);
    s.changed.remove(table);
    s.small.remove(table);
    s.look.remove(table);
    s.wanted.retain(|w, _| w.0 != rel);
}

/// The table is another one now.
pub(crate) fn renewed(stats: &RefCell<Stats>, rel: &Rel) {
    gone(stats, &rel.name, &rel.table);
    stats.borrow_mut().look.insert(rel.table.clone());
}

/// Read its counts again.
pub(crate) fn looked(stats: &RefCell<Stats>, rel: &Rel) {
    stats.borrow_mut().look.insert(rel.table.clone());
}

impl<C: SqlConn> Db<C> {
    /// Count what needs it and make the indexes that were asked for. It only makes
    /// queries faster, so if it can't, because another program is writing or the
    /// file can't be written, we go on without.
    pub(crate) fn refresh(&self) {
        if self.depth.get() > 0 {
            return;
        }
        // One that was stopped can do it next time.
        if self.count_tables().is_err_and(|e| !e.stopped) {
            let mut s = self.stats.borrow_mut();
            s.look.clear();
            s.changed.clear();
            s.wanted.clear();
        }
    }

    fn count_tables(&self) -> Result<()> {
        let state = &self.state;
        let mut s = self.stats.borrow_mut();
        let s = &mut *s;
        if s.state != state.id {
            s.state = state.id;
            let rels = state.schema.rels.values().filter(|r| r.merge.is_none());
            let new = rels.filter(|r| !s.rows.of.contains_key(&r.table));
            s.look.extend(new.map(|r| r.table.clone()));
        }
        // Another program may have filled or dropped it, or a rollback undone it.
        let mut count = BTreeSet::new();
        for (table, n) in &s.changed {
            match s.rows.of.get(table).copied().unwrap_or(0) {
                0 => {
                    s.look.insert(table.clone());
                }
                rows if *n >= rows.max(self.count_from) => {
                    count.insert(table.clone());
                }
                _ => {}
            }
        }
        if !s.look.is_empty() {
            let known = self.counts(s)?;
            s.any |= !known.is_empty();
            let mut large = false;
            for table in std::mem::take(&mut s.look) {
                let name = quote(&table);
                let had = known.get(&table.to_lowercase()).copied();
                let limit = had
                    .map_or(self.count_from, |n| 2 * n + self.count_from)
                    .max(1);
                let most = self.most_rows(&name)?;
                let rows = match had.is_some() && most < limit {
                    true => 0,
                    false => self.rows_up_to(&name, limit)?,
                };
                s.changed.remove(&table);
                Arc::make_mut(&mut s.rows)
                    .of
                    .insert(table.clone(), had.unwrap_or(rows));
                if rows >= limit {
                    large = true;
                    count.insert(table);
                } else if had.is_none() && most > 0 {
                    s.small.insert(table);
                }
            }
            s.any |= large;
        }
        s.any |= !count.is_empty();
        if s.any {
            count.append(&mut s.small);
        }

        let ready: Vec<Wish> = s
            .wanted
            .iter()
            .filter(|(_, (_, times))| *times > 1)
            .map(|(w, _)| w.clone())
            .collect();
        for wish in ready {
            if let Some((rel, _)) = s.wanted.remove(&wish) {
                self.index_for_query(&rel, &wish.1)?;
                let mut indexed = self.indexed.borrow_mut();
                Arc::make_mut(&mut indexed).insert(wish);
                count.insert(rel.table);
            }
        }

        if count.is_empty() {
            return Ok(());
        }
        if count.len() > EACH {
            self.conn.execute_batch("ANALYZE")?;
        } else {
            for table in &count {
                self.conn
                    .execute_batch(&format!("ANALYZE {}", quote(table)))?;
            }
        }
        let known = self.counts(s)?;
        for table in count {
            s.changed.remove(&table);
            let n = match known.get(&table.to_lowercase()) {
                Some(n) => *n,
                None => {
                    let sql = format!("SELECT count(*) FROM {}", quote(&table));
                    self.number(&sql, &[])?.unwrap_or(0)
                }
            };
            Arc::make_mut(&mut s.rows).of.insert(table, n);
        }
        Ok(())
    }

    /// Quick, and never less than there are. Far more if the rowids aren't close together.
    pub(crate) fn most_rows(&self, table: &str) -> Result<i64> {
        let end = |order: &str| {
            let sql = format!("SELECT _rowid_ FROM {table} ORDER BY _rowid_ {order} LIMIT 1");
            self.number(&sql, &[])
        };
        Ok(match (end("ASC")?, end("DESC")?) {
            (Some(first), Some(last)) => last.saturating_sub(first).saturating_add(1),
            _ => 0,
        })
    }

    /// The number of rows, or `n` if there are more.
    pub(crate) fn rows_up_to(&self, table: &str, n: i64) -> Result<i64> {
        let sql = format!("SELECT count(*) FROM (SELECT 1 FROM {table} LIMIT {n})");
        Ok(self.number(&sql, &[])?.unwrap_or(0))
    }

    /// The rows of each table at its last count. Also notes how many `share` a
    /// value in the first column of an index.
    fn counts(&self, s: &mut Stats) -> Result<BTreeMap<String, i64>> {
        let mut out: BTreeMap<String, i64> = BTreeMap::new();
        let sql = "SELECT 1 FROM sqlite_schema WHERE name = 'sqlite_stat1'";
        if self.number(sql, &[])?.is_none() {
            return Ok(out);
        }
        let sql = "SELECT lower(tbl), idx, stat FROM sqlite_stat1 WHERE stat IS NOT NULL";
        let mut indexes = Vec::new();
        self.conn.query(sql, &[], &mut |r| {
            let (table, stat) = (r.get_text(0)?, r.get_text(2)?);
            let mut stat = stat.split(' ').map_while(|n| n.parse::<i64>().ok());
            // There is a line for each index, and one of only some rows counts fewer.
            let rows = stat.next().unwrap_or(0);
            let most = out.entry(table.clone()).or_insert(rows);
            *most = rows.max(*most);
            if let Some(index) = text(r.get_value(1)?) {
                indexes.push((table, index, rows, stat.collect::<Vec<i64>>()));
            }
            Ok(())
        })?;
        let share = &mut s.share;
        share.clear();
        let mut single = BTreeSet::new();
        for (table, index, rows, each) in indexes {
            if out.get(&table) != Some(&rows) {
                continue;
            }
            let sql = format!("PRAGMA index_info({})", quote(&index));
            let mut cols = Vec::new();
            self.conn.query(&sql, &[], &mut |r| {
                // Without a name it is an expression.
                cols.push(text(r.get_value(2)?).map(|c| c.to_lowercase()));
                Ok(())
            })?;
            let cols: Vec<String> = cols.into_iter().map_while(|c| c).collect();
            if let (Some(col), Some(n)) = (cols.first(), each.first()) {
                let old = share.entry((table.clone(), col.clone())).or_insert(*n);
                *old = (*old).min(*n);
            }
            if let Some(n) = each.iter().take(cols.len()).position(|n| *n == 1) {
                single.insert((table, cols[..=n].iter().cloned().collect()));
            }
        }
        if s.rows.single != single {
            Arc::make_mut(&mut s.rows).single = single;
        }
        Ok(out)
    }

    /// Note which indexes would help the joins that the database orders.
    pub(crate) fn want(&self, schema: &Schema, joins: &[Join]) {
        if joins.is_empty() {
            return;
        }
        let mut wishes = Vec::new();
        let s = self.stats.borrow();
        for j in joins {
            let rows = |rel: &str| {
                let table = schema.stored(rel).map(|r| &r.table);
                table.and_then(|t| s.rows.of.get(t)).map(|n| *n as f64)
            };
            let cost = |i: &usize| {
                let start = &j.starts[*i];
                if start.one {
                    return 1.0;
                }
                let all = rows(&start.rel).unwrap_or(DERIVED);
                let guess = all / FIXED.powi(start.fixed.len() as i32);
                let rel = schema.stored(&start.rel);
                let known = rel.into_iter().flat_map(|r| {
                    let col = |c: &usize| r.cols.get(*c).map(|c| c.sql.to_lowercase());
                    let cols = start.fixed.iter().filter_map(col);
                    cols.filter_map(|c| s.share.get(&(r.table.to_lowercase(), c)))
                });
                known.fold(guess, |least, n| least.min(*n as f64))
            };
            let from = (0..j.starts.len()).min_by(|a, b| cost(a).total_cmp(&cost(b)));
            let Some(from) = from else { continue };
            for (name, cols) in &j.starts[from].needs {
                let Some(rel) = schema.stored(name) else {
                    continue;
                };
                wishes.push((rel, cols.clone()));
            }
        }
        drop(s);
        for (rel, cols) in wishes {
            self.wish(rel, cols);
        }
    }

    /// A query looks for rows with a key in the history `rel`.
    pub(crate) fn want_key(&self, rel: &Rel) {
        let key = match rel.key.is_empty() {
            true => vec![0],
            false => rel.key.clone(),
        };
        self.wish(rel, key);
    }

    /// A `pull` looks for rows by these columns.
    pub(crate) fn want_columns(&self, rel: &Rel, cols: &[usize]) {
        self.wish(rel, cols.to_vec());
    }

    fn wish(&self, rel: &Rel, cols: Vec<usize>) {
        self.uses(&cols.iter().map(|c| (rel.name.clone(), *c)).collect());
        let mut s = self.stats.borrow_mut();
        let Some(rows) = s.rows.of.get(&rel.table) else {
            s.look.insert(rel.table.clone());
            return;
        };
        let few = *rows < self.count_from.max(1);
        let leads = |ix: &Vec<usize>| ix.first().is_some_and(|c| cols.contains(c));
        let indexed = self.indexed.borrow();
        let mut ours = indexed.iter().filter(|i| i.0 == rel.name).map(|i| &i.1);
        if few || rel.indexes.iter().any(leads) || ours.any(leads) {
            return;
        }
        let wish = (rel.name.clone(), cols);
        s.wanted.entry(wish).or_insert_with(|| (rel.clone(), 0)).1 += 1;
    }

    /// A stored result was made, or `rows` of it changed.
    pub(crate) fn store_changed(&self, schema: &Schema, name: &str, rows: Option<usize>) {
        let rel = saved(schema, name);
        match rows {
            Some(n) => {
                note(&self.stats, &rel.table, n);
                self.wrote_rows(&rel.table, n);
            }
            None => renewed(&self.stats, &rel),
        }
    }
}
