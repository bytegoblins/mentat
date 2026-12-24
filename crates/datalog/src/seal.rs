// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Noticing what others write.
//!
//! A stored result, or an index for `match` on an existing table, is right as long
//! as we see every change to the rows it was made from. Others can write to the
//! file while we don't have it open, and with SQL through another connection of this
//! program. To find out by reading all rows takes long for a large table. So each
//! table that something depends on gets three triggers, which are part of the file and
//! also run in SQLite. They write down in `_dl_seal` that something changed:
//!
//! - 0: nothing did, so what we kept in `_dl_rows` and in the indexes is right;
//! - 1: somebody else wrote. We look at the start of each transaction, and work with
//!   the rows as if we had never seen them;
//! - 2: our own open transaction writes. Then the triggers do nothing. Nobody else
//!   sees this, since only one can write at a time.
//!
//! For many rows our transaction takes the triggers off, and puts them back before
//! it ends. If they aren't there as we made them, we read all rows. So a crash, or
//! somebody who removes the triggers or makes the table again, costs time but no wrong
//! answer.

use std::collections::BTreeSet;

use sql_traits::conn::SqlConn;

use crate::check::Rel;
use crate::compile::quote;
use crate::db::Db;
use crate::error::Result;
use crate::store::hash;

pub(crate) const CATALOG: &str = "CREATE TABLE IF NOT EXISTS _dl_seal (
    rel TEXT PRIMARY KEY, changed INTEGER NOT NULL, triggers INTEGER NOT NULL)";

/// After so many rows, a transaction takes the triggers off.
const MANY: usize = 1000;

const EVENTS: [&str; 3] = ["insert", "update", "delete"];

/// What our transaction does to a sealed relation.
#[derive(Clone, Copy, Default)]
pub(crate) struct Ours {
    rows: usize,
    /// Whether the triggers are off.
    off: bool,
}

/// What writing to a table may do besides.
#[derive(Default)]
pub(crate) struct Side {
    /// Tables with triggers of others, or where a new row may push out another one. In
    /// lower case.
    tables: BTreeSet<String>,
    /// Those with temporary triggers, of which `schema` says nothing.
    temp: BTreeSet<String>,
    /// Foreign keys are enforced, so rows may go or change together with those that
    /// they refer to.
    keys: bool,
    /// The schema's version for which this is right.
    schema: i64,
}

/// The names of the triggers, and the SQL that makes them.
fn triggers(rel: &Rel) -> [(String, String); 3] {
    EVENTS.map(|event| {
        let name = format!("_dl_seal_{event}_{}", rel.name);
        let of = rel.name.replace('\'', "''");
        let sql = format!(
            "CREATE TRIGGER {} AFTER {event} ON {} \
             WHEN (SELECT changed FROM _dl_seal WHERE rel = '{of}') = 0 \
             BEGIN UPDATE _dl_seal SET changed = 1 WHERE rel = '{of}'; END",
            quote(&name),
            quote(&rel.table)
        );
        (name, sql)
    })
}

impl<C: SqlConn> Db<C> {
    /// Whether something that we keep depends on the rows of `rel`.
    fn needs_seal(&self, rel: &Rel) -> bool {
        !self.state.readers.of(&rel.name).is_empty() || !rel.search.is_empty()
    }

    /// Whether nobody else can have written to `rel` since we last kept something
    /// about it.
    pub(crate) fn is_sealed(&self, rel: &Rel) -> Result<bool> {
        if self.tx.strangers.borrow().contains(&rel.name) {
            return Ok(false);
        }
        if self.known.sealed.borrow().contains(&rel.name) {
            return Ok(true);
        }
        let intact = self.is_intact(rel)? == Some(true);
        if intact {
            self.known.sealed.borrow_mut().insert(rel.name.clone());
        }
        Ok(intact)
    }

    /// Whether the triggers are as we made them, if we did.
    fn is_intact(&self, rel: &Rel) -> Result<Option<bool>> {
        let sql = "SELECT triggers FROM _dl_seal WHERE rel = ?";
        let made = self.number(sql, &[rel.name.as_str().into()])?;
        Ok(match made {
            Some(made) => Some(made == self.triggers_hash(rel)?),
            None => None,
        })
    }

    /// Of the triggers that are there. The database keeps their SQL in its own words.
    fn triggers_hash(&self, rel: &Rel) -> Result<i64> {
        let mut found: Vec<Option<(String, String)>> = Vec::new();
        for (name, _) in triggers(rel) {
            let sql = "SELECT lower(tbl_name), sql FROM sqlite_schema \
                       WHERE type = 'trigger' AND name = ?";
            let mut one = None;
            self.conn.query_cached(sql, &[name.into()], &mut |r| {
                one = Some((r.get_text(0)?, r.get_text(1)?));
                Ok(())
            })?;
            found.push(one);
        }
        Ok(hash(found))
    }

    fn seal(&self, rel: &Rel) -> Result<Option<i64>> {
        let sql = "SELECT changed FROM _dl_seal WHERE rel = ?";
        self.number(sql, &[rel.name.as_str().into()])
    }

    /// At the start of a transaction, find out what others wrote to.
    pub(crate) fn notice(&self) -> Result<()> {
        let mut changed = Vec::new();
        let sql = "SELECT rel FROM _dl_seal WHERE changed <> 0";
        self.conn.query_cached(sql, &[], &mut |r| {
            changed.push(r.get_text(0)?);
            Ok(())
        })?;
        changed.iter().for_each(|rel| self.stranger(rel));
        // Somebody may have taken triggers away.
        let schema = self.number("PRAGMA schema_version", &[])?.unwrap_or(0);
        if self.known.sealed_at.replace(schema) != schema {
            self.known.sealed.borrow_mut().clear();
            for rel in self.state.schema.rels.values() {
                if self.is_intact(rel)? == Some(false) {
                    self.stranger(&rel.name);
                }
            }
        }
        Ok(())
    }

    /// The caller had the connection in the middle of our transaction, and the triggers
    /// may do nothing for what we write to.
    pub(crate) fn notice_raw(&self) {
        if self.lent.replace(false) {
            let rels = self.state.schema.rels.keys();
            rels.for_each(|rel| self.stranger(rel));
        }
    }

    /// After we wrote so many rows of `rel`: if that may have changed other rows than those
    /// we know of, look at all of them again. A trigger may do something even if we wrote
    /// none, because it runs before the database finds that a row is there already.
    pub(crate) fn side_effects(&self, rel: &Rel, rows: usize) -> Result<()> {
        if !self.looked.get() {
            self.look_aside()?;
        }
        let side = self.side.borrow();
        let table = rel.table.to_lowercase();
        let fires = side.tables.contains(&table) || side.temp.contains(&table);
        if fires {
            self.wrote();
        } else if rows == 0 {
            return Ok(());
        }
        let any = fires || side.keys;
        for other in self.state.schema.rels.values() {
            let same = other.table.eq_ignore_ascii_case(&rel.table) && other.name != rel.name;
            if any || same {
                self.stranger(&other.name);
            }
        }
        Ok(())
    }

    /// Once in each transaction, since others may add triggers.
    fn look_aside(&self) -> Result<()> {
        let schema = self.number("PRAGMA schema_version", &[])?.unwrap_or(0);
        let mut side = self.side.borrow_mut();
        side.keys = self.number("PRAGMA foreign_keys", &[])? == Some(1);
        side.temp.clear();
        let sql = "SELECT lower(tbl_name) FROM temp.sqlite_schema WHERE type = 'trigger'";
        self.conn.query_cached(sql, &[], &mut |r| {
            side.temp.insert(r.get_text(0)?);
            Ok(())
        })?;
        if side.schema != schema {
            side.tables.clear();
            let sql = "SELECT lower(tbl_name) FROM sqlite_schema \
                       WHERE type = 'trigger' AND name NOT LIKE '#_dl#_seal#_%' ESCAPE '#' \
                       OR type = 'table' AND sql LIKE '%conflict%replace%'";
            self.conn.query(sql, &[], &mut |r| {
                side.tables.insert(r.get_text(0)?);
                Ok(())
            })?;
            side.schema = schema;
        }
        self.looked.set(true);
        Ok(())
    }

    /// The next transaction can't rely on anything.
    pub(crate) fn forget_rows(&self) {
        let rels = self.state.schema.rels.keys();
        rels.for_each(|rel| self.stranger(rel));
        self.known.sealed.borrow_mut().clear();
    }

    /// Forget what we knew about the rows of `rel`.
    fn stranger(&self, rel: &str) {
        self.outdate(rel);
        self.known.kept.borrow_mut().remove(rel);
        let of = format!("{rel}.");
        let mut fresh = self.known.fresh.borrow_mut();
        fresh.retain(|index| !index.starts_with(&of));
        self.tx.written.borrow_mut().insert(rel.to_string());
        self.tx.strangers.borrow_mut().insert(rel.to_string());
    }

    /// Before we write to `rel` ourselves.
    pub(crate) fn ours(&self, rel: &Rel) -> Result<()> {
        if self.tx.ours.borrow().contains_key(&rel.name) {
            return Ok(());
        }
        let Some(changed) = self.seal(rel)? else {
            return Ok(());
        };
        if !self.needs_seal(rel) {
            return self.unseal(rel);
        }
        if changed != 0 && !self.tx.strangers.borrow().contains(&rel.name) {
            self.stranger(&rel.name);
        }
        self.set_seal(&rel.name, 2)?;
        let mut ours = self.tx.ours.borrow_mut();
        ours.insert(rel.name.clone(), Ours::default());
        Ok(())
    }

    fn set_seal(&self, rel: &str, changed: i64) -> Result<()> {
        let sql = "UPDATE _dl_seal SET changed = ? WHERE rel = ?";
        self.conn
            .execute_cached(sql, &[changed.into(), rel.into()])?;
        Ok(())
    }

    /// We wrote so many rows.
    pub(crate) fn wrote_sealed(&self, rel: &Rel, rows: usize) -> Result<()> {
        let mut ours = self.tx.ours.borrow_mut();
        let Some(o) = ours.get_mut(&rel.name) else {
            return Ok(());
        };
        o.rows += rows;
        if o.rows > MANY && !o.off {
            o.off = true;
            self.drop_triggers(rel)?;
        }
        Ok(())
    }

    fn drop_triggers(&self, rel: &Rel) -> Result<()> {
        for (name, _) in triggers(rel) {
            let sql = format!("DROP TRIGGER IF EXISTS {}", quote(&name));
            self.conn.execute_batch(&sql)?;
        }
        Ok(())
    }

    fn make_triggers(&self, rel: &Rel) -> Result<()> {
        self.drop_triggers(rel)?;
        for (_, sql) in triggers(rel) {
            self.conn.execute_batch(&sql)?;
        }
        Ok(())
    }

    /// The table is going to be another one, or nothing depends on it any more.
    pub(crate) fn unseal(&self, rel: &Rel) -> Result<()> {
        self.known.sealed.borrow_mut().remove(&rel.name);
        self.tx.ours.borrow_mut().remove(&rel.name);
        if self.seal(rel)?.is_some() {
            self.drop_triggers(rel)?;
            let sql = "DELETE FROM _dl_seal WHERE rel = ?";
            self.conn.execute_cached(sql, &[rel.name.as_str().into()])?;
        }
        Ok(())
    }

    /// Whether this transaction has read all rows of something that has no seal, so
    /// that the next one needn't.
    pub(crate) fn wants_seal(&self) -> Result<bool> {
        for rel in self.state.schema.rels.values() {
            if self.can_seal(rel)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether `rel` has no seal and should get one.
    fn can_seal(&self, rel: &Rel) -> Result<bool> {
        let (scanned, hashes) = (self.tx.scanned.borrow(), self.known.hashes.borrow());
        let hash = hashes.get(&rel.name);
        let index = |c: &usize| scanned.contains(&format!("{}.{}", rel.name, rel.cols[*c].name));
        let seen = match self.tx.wrote.get() {
            true => hash.is_some(),
            false => scanned.contains(&rel.name),
        };
        let made = seen || rel.search.iter().any(index);
        Ok(made && self.needs_seal(rel) && !self.is_sealed(rel)?)
    }

    /// At the end of a transaction that wrote something, before `keep_hashes`.
    pub(crate) fn settle(&self) -> Result<()> {
        let schema = &self.state.schema;
        let ours = self.tx.ours.borrow().clone();
        for (name, _) in ours.iter().filter(|o| o.1.off) {
            if let Some(rel) = schema.rels.get(name) {
                self.make_triggers(rel)?;
            }
        }
        if self.tx.raw.get() {
            // The caller had the connection in the middle of it. Not everything that we
            // found out has a seal yet, so forget all of it.
            self.forget_rows();
            self.conn
                .execute_cached("UPDATE _dl_seal SET changed = 1", &[])?;
            return Ok(());
        }
        let mut names: Vec<String> = ours.into_keys().collect();
        if self.tx.wrote.get() {
            names.extend(self.tx.strangers.borrow().iter().cloned());
        }
        names.sort();
        names.dedup();
        for name in names {
            let Some(rel) = schema.rels.get(&name) else {
                continue;
            };
            let stranger = self.tx.strangers.borrow().contains(&name);
            if stranger {
                // Drops the indexes that no longer fit.
                self.live(rel)?;
            }
            if self.is_intact(rel)? == Some(true) {
                self.set_seal(&name, 0)?;
            } else if stranger && self.can_seal(rel)? {
                self.make_seal(rel)?;
            } else {
                self.set_seal(&name, 1)?;
            }
        }
        if !self.tx.wrote.get() {
            return Ok(());
        }
        for rel in schema.rels.values() {
            if !self.tx.strangers.borrow().contains(&rel.name) && self.can_seal(rel)? {
                self.make_seal(rel)?;
            }
        }
        Ok(())
    }

    /// What we know about `rel` may be from an earlier transaction, and others may
    /// have written since. So look again.
    fn make_seal(&self, rel: &Rel) -> Result<()> {
        let seen = |name: &str| self.tx.scanned.borrow().contains(name);
        if !seen(&rel.name) && !self.same_hash(rel)? {
            // The next transaction makes it.
            self.stranger(&rel.name);
            self.live(rel)?;
            return Ok(());
        }
        for c in &rel.search {
            let index = format!("{}.{}", rel.name, rel.cols[*c].name);
            if !seen(&index) {
                self.known.fresh.borrow_mut().remove(&index);
            }
        }
        self.live(rel)?;
        self.make_triggers(rel)?;
        if !self.known.hashes.borrow().contains_key(&rel.name) {
            // From some time before.
            self.known.kept.borrow_mut().remove(&rel.name);
            let sql = "DELETE FROM _dl_rows WHERE rel = ?";
            self.conn.execute_cached(sql, &[rel.name.as_str().into()])?;
        }
        let sql = "INSERT INTO _dl_seal VALUES (?, 0, ?) ON CONFLICT (rel) DO UPDATE \
                   SET changed = 0, triggers = excluded.triggers";
        let made = self.triggers_hash(rel)?;
        self.conn
            .execute_cached(sql, &[rel.name.as_str().into(), made.into()])?;
        self.known.sealed.borrow_mut().insert(rel.name.clone());
        Ok(())
    }
}
