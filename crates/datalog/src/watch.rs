// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Telling the program which rows a transaction added and removed.
//!
//! While a relation is watched, every write notes its rows in `events`. A
//! rollback cuts that list short, and a commit works out what is left of it.

use std::collections::HashMap;

use sql_traits::conn::{SqlConn, SqlError, SqlRow, SqlValue};

use crate::ast::Value;
use crate::check::{Col, Rel};
use crate::db::{reads, value, Db};
use crate::error::{Error, Result};
use crate::search::Row;

/// What one transaction did to the relations that someone watches.
#[derive(Clone, Debug, PartialEq)]
pub struct Changes {
    /// Its number, for `as of`. None if it changed only relations without
    /// history.
    pub tx: Option<i64>,
    /// Those with a change, by name.
    pub relations: Vec<RelationChanges>,
}

/// The rows of one relation that are new since the transaction started, and
/// those that are gone. A row with new values is in both, old and new.
#[derive(Clone, Debug, PartialEq)]
pub struct RelationChanges {
    pub relation: String,
    pub added: Vec<Vec<Value>>,
    pub removed: Vec<Vec<Value>>,
}

/// Names a watcher, for [`Db::unwatch`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WatchId(u64);

pub(crate) struct Watcher {
    id: WatchId,
    relations: Vec<String>,
    tell: Box<dyn FnMut(&Changes) + Send>,
}

pub(crate) struct Event {
    relation: String,
    row: Vec<Value>,
    added: bool,
}

/// Equal for rows that are the same to the database.
#[derive(PartialEq, Eq, Hash)]
enum Key {
    Null,
    Int(i64),
    Real(u64),
    Text(String),
    Bool(bool),
    Date(i64),
    Time(i64),
    Bytes(Vec<u8>),
}

fn key(row: &[Value]) -> Vec<Key> {
    let one = |v: &Value| match v {
        Value::Null => Key::Null,
        Value::Int(i) => Key::Int(*i),
        // -0.0 is 0.0.
        Value::Real(r) => Key::Real((*r + 0.0).to_bits()),
        Value::Text(s) => Key::Text(s.clone()),
        Value::Bool(b) => Key::Bool(*b),
        Value::Date(n) => Key::Date(*n),
        Value::Time(n) => Key::Time(*n),
        Value::Uuid(b) => Key::Bytes(b.to_vec()),
        Value::Bytes(b) => Key::Bytes(b.clone()),
    };
    row.iter().map(one).collect()
}

/// Leave out what was undone within the transaction.
fn net(events: Vec<Event>) -> Vec<RelationChanges> {
    let mut seen: HashMap<(String, Vec<Key>), usize> = HashMap::new();
    let mut rows: Vec<(Event, i64)> = Vec::new();
    for e in events {
        let n = if e.added { 1 } else { -1 };
        let i = *seen
            .entry((e.relation.clone(), key(&e.row)))
            .or_insert(rows.len());
        match rows.get_mut(i) {
            Some(r) => r.1 += n,
            None => rows.push((e, n)),
        }
    }
    let mut out: Vec<RelationChanges> = Vec::new();
    for (e, n) in rows.into_iter().filter(|r| r.1 != 0) {
        let at = out.iter().position(|r| r.relation == e.relation);
        let at = at.unwrap_or_else(|| {
            out.push(RelationChanges {
                relation: e.relation,
                added: Vec::new(),
                removed: Vec::new(),
            });
            out.len() - 1
        });
        if n > 0 {
            out[at].added.push(e.row);
        } else {
            out[at].removed.push(e.row);
        }
    }
    out.sort_by(|a, b| a.relation.cmp(&b.relation));
    out
}

/// Rows that one command adds, while the indexes for `match` don't have them. One
/// by one, their blocks would be written again and again.
pub(crate) struct NewRows {
    search: Vec<usize>,
    rows: Vec<Row>,
    /// How long their texts are.
    size: usize,
}

impl<C: SqlConn> Db<C> {
    /// Call `tell` after each transaction that changed rows of `relations`,
    /// with the rows added and removed. It isn't called for changes that were
    /// undone, or that cancel out.
    ///
    /// `tell` can't use this `Db`. To act on a change, send it to a channel and
    /// read that after the call that made it.
    ///
    /// Only relations that hold facts can be watched, not those that rules
    /// compute. What other programs write, or anyone through [`Db::conn`], goes
    /// unnoticed. The rows of a watched relation's changes are held in memory
    /// until the transaction ends, so start watching after a large load.
    pub fn watch(
        &mut self,
        relations: &[&str],
        tell: impl FnMut(&Changes) + Send + 'static,
    ) -> Result<WatchId> {
        if relations.is_empty() {
            return Err(Error::new("name at least one relation to watch"));
        }
        // In a transaction, so that we know what other connections declared.
        self.atomic(|db| {
            let schema = &db.state.schema;
            for r in relations {
                if schema.stored(r).is_none() {
                    let computed = schema.rules.contains_key(*r) || schema.rels.contains_key(*r);
                    return Err(Error::new(if computed {
                        format!("`{r}` comes from rules: watch the relations they read")
                    } else {
                        format!("unknown relation `{r}`")
                    }));
                }
            }
            Ok(())
        })?;
        self.watched += 1;
        let id = WatchId(self.watched);
        self.watchers.push(Watcher {
            id,
            relations: relations.iter().map(|r| r.to_string()).collect(),
            tell: Box::new(tell),
        });
        Ok(id)
    }

    /// Stop a watcher. Returns whether there was one.
    pub fn unwatch(&mut self, id: WatchId) -> bool {
        let n = self.watchers.len();
        self.watchers.retain(|w| w.id != id);
        self.watchers.len() < n
    }

    pub(crate) fn is_watched(&self, rel: &Rel) -> bool {
        self.watchers
            .iter()
            .any(|w| w.relations.contains(&rel.name))
    }

    /// Whether the open transaction has done something that a watcher will hear of.
    pub(crate) fn has_news(&self, rel: &str) -> bool {
        self.events.borrow().iter().any(|e| e.relation == rel)
    }

    /// Note rows that one statement added or removed. A table without a key can
    /// have a fact in several rows, which count once.
    fn note(&self, rel: &Rel, rows: Vec<Row>, added: bool) {
        if !self.is_watched(rel) {
            return;
        }
        let mut seen = std::collections::HashSet::new();
        let mut events = self.events.borrow_mut();
        for (_, row) in rows {
            if rel.unique || seen.insert(key(&row)) {
                events.push(Event {
                    relation: rel.name.clone(),
                    row,
                    added,
                });
            }
        }
    }

    /// Whether anyone needs to know which rows of `rel` change. `search`: the
    /// columns whose index has to follow.
    pub(crate) fn is_followed(&self, rel: &Rel, search: &[usize]) -> bool {
        !search.is_empty() || self.is_watched(rel)
    }

    /// Run a statement that changes rows of `rel`, and return how many. If
    /// someone needs them, also pass them on as they are now. `keep`: as for
    /// `execute_sql`.
    pub(crate) fn write(
        &self,
        rel: &Rel,
        search: &[usize],
        keep: bool,
        sql: &str,
        args: &[SqlValue],
    ) -> Result<usize> {
        if !self.is_followed(rel, search) {
            return self.execute_sql(keep, sql, args);
        }
        let sql = format!("{sql} RETURNING _rowid_, {}", reads(rel, ""));
        let rows = self.rows_of(rel, keep, &sql, args)?;
        let n = rows.len();
        self.add_rows(rel, search, &rows)?;
        self.note(rel, rows, true);
        Ok(n)
    }

    /// Before adding rows. Nothing may read the indexes until `index_new`.
    pub(crate) fn new_rows(&self, rel: &Rel) -> Result<NewRows> {
        Ok(NewRows {
            search: self.live(rel)?,
            rows: Vec::new(),
            size: 0,
        })
    }

    /// As `write`, for a statement that adds rows.
    pub(crate) fn add(
        &self,
        rel: &Rel,
        new: &mut NewRows,
        keep: bool,
        sql: &str,
        args: &[SqlValue],
    ) -> Result<usize> {
        let (read, guarded) = (self.is_read(rel), self.wants_rows(rel, true, false));
        let note = |ids: &[i64]| {
            if !ids.is_empty() {
                self.note_kinds(rel, true, false);
            }
            if guarded {
                self.note_rows(rel, ids, Vec::new());
            }
            if read {
                self.note_new(rel, ids.iter().copied());
            } else {
                self.known.hashes.borrow_mut().remove(&rel.name);
            }
        };
        if new.search.is_empty() && !self.is_watched(rel) {
            if !read && !guarded {
                let n = self.execute_sql(keep, sql, args)?;
                self.known.hashes.borrow_mut().remove(&rel.name);
                if n > 0 {
                    self.note_kinds(rel, true, false);
                }
                return Ok(n);
            }
            let mut ids = Vec::new();
            let sql = format!("{sql} RETURNING _rowid_");
            let mut each = |r: &dyn SqlRow| {
                ids.push(r.get_i64(0)?);
                Ok(())
            };
            if keep {
                self.conn.query_cached(&sql, args, &mut each)?;
            } else {
                self.conn.query(&sql, args, &mut each)?;
            }
            note(&ids);
            return Ok(ids.len());
        }
        let sql = format!("{sql} RETURNING _rowid_, {}", reads(rel, ""));
        let rows = self.rows_of(rel, keep, &sql, args)?;
        let n = rows.len();
        note(&rows.iter().map(|r| r.0).collect::<Vec<_>>());
        for (_, row) in &rows {
            let len = |c: &usize| match &row[*c] {
                Value::Text(s) => s.len(),
                _ => 0,
            };
            new.size += new.search.iter().map(len).sum::<usize>();
        }
        if self.is_watched(rel) {
            self.note(rel, rows.clone(), true);
        }
        if !new.search.is_empty() {
            new.rows.extend(rows);
        }
        // Splitting them takes some times their size.
        if new.size > self.limits.memory / 4 {
            self.index_new(rel, new)?;
        }
        Ok(n)
    }

    pub(crate) fn index_new(&self, rel: &Rel, new: &mut NewRows) -> Result<()> {
        self.add_rows(rel, &new.search, &new.rows)?;
        new.rows.clear();
        new.size = 0;
        Ok(())
    }

    /// Pass on rows that are about to change or go, or just did.
    pub(crate) fn gone(&self, rel: &Rel, search: &[usize], rows: Vec<Row>) -> Result<()> {
        self.remove_rows(rel, search, &rows)?;
        self.note(rel, rows, false);
        Ok(())
    }

    /// The rows of `rel` that `sql` gives: the rowid, then all columns in order.
    pub(crate) fn rows_of(
        &self,
        rel: &Rel,
        keep: bool,
        sql: &str,
        args: &[SqlValue],
    ) -> Result<Vec<Row>> {
        let mut out = Vec::new();
        let mut each = |r: &dyn SqlRow| {
            let one = |(i, c): (usize, &Col)| Ok(value(r.get_value(i + 1)?, c.ty.base));
            let row = rel.cols.iter().enumerate().map(one);
            let row = row.collect::<std::result::Result<_, SqlError>>()?;
            out.push((r.get_i64(0)?, row));
            Ok(())
        };
        if keep {
            self.conn.query_cached(sql, args, &mut each)?;
        } else {
            self.conn.query(sql, args, &mut each)?;
        }
        Ok(out)
    }

    /// After a commit: pass on what it changed.
    pub(crate) fn notify(&mut self, tx: Option<i64>) {
        let events = self.events.take();
        if events.is_empty() {
            return;
        }
        let all = net(events);
        for w in &mut self.watchers {
            let mine = |r: &&RelationChanges| w.relations.contains(&r.relation);
            let relations: Vec<RelationChanges> = all.iter().filter(mine).cloned().collect();
            if !relations.is_empty() {
                (w.tell)(&Changes { tx, relations });
            }
        }
    }
}
