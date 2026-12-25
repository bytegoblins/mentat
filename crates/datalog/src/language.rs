// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! The version of the language that a database was written with.
//!
//! A database keeps its declarations and rules as text. If a text comes to mean something else,
//! [`Db::open`] writes those of an older database anew, all of them or none, so that they mean
//! what they meant. Version 2 checks references by itself: what doesn't hold already gets an
//! `unchecked`. In version 3, `name*` only has what is in a pair: where that makes a difference, a
//! rule takes its place.

use std::collections::{BTreeMap, BTreeSet};

use sql_traits::conn::SqlConn;

use crate::ast::{Literal, Statement};
use crate::db::Db;
use crate::error::{Error, Result};
use crate::parse::{parse, without_stars};
use crate::path::old_star;
use crate::warn::Warning;

/// What this version writes.
const NOW: i64 = 4;

/// Its place in `_dl_version`, next to the number of the last change.
const PLACE: i64 = 2;

/// The version that the database has, or none if nothing was declared yet. An error if it is from
/// the future.
pub(crate) fn version(conn: &impl SqlConn) -> Result<Option<i64>> {
    let sql = format!(
        "SELECT (SELECT n FROM _dl_version WHERE id = {PLACE}), EXISTS (SELECT 1 FROM _dl_source)"
    );
    let (mut n, mut any) = (None, false);
    conn.query(&sql, &[], &mut |r| {
        (n, any) = (r.get_opt_i64(0)?, r.get_i64(1)? != 0);
        Ok(())
    })?;
    if n.is_some_and(|n| n > NOW) {
        let m = "this database was used by a newer version of this program, which may mean other \
                 things by its rules: open it with that one";
        return Err(Error::new(m));
    }
    Ok(n.or(any.then_some(1)))
}

impl<C: SqlConn> Db<C> {
    /// Before anything else is done with it. `had` is the version that the catalog had when we
    /// read it. Returns what there is to say about it.
    pub(crate) fn upgrade(&mut self, had: Option<i64>) -> Result<Vec<Warning>> {
        // `mark_version` comes with the first declaration.
        if had.is_none_or(|n| n == NOW) {
            return Ok(Vec::new());
        }
        // As a level of its own, so that looking for what is broken can have others inside.
        let saved = self.enter("BEGIN IMMEDIATE")?;
        // What we make of it has to load before it counts.
        let done = self.rewrite().and_then(|w| {
            let new = self.look_again()?;
            self.conn.execute_batch("COMMIT")?;
            Ok((w, new))
        });
        let (out, new) = done.inspect_err(|_| self.back(&saved))?;
        self.depth.set(0);
        self.start_from(new);
        Ok(out)
    }

    fn rewrite(&mut self) -> Result<Vec<Warning>> {
        // As it is now that nobody else can change it. Somebody may have been faster.
        let old = version(&self.conn)?.unwrap_or(NOW);
        let now = self.look_again()?;
        self.start_from(now);
        let mut out = Vec::new();
        if old == NOW {
            return Ok(out);
        }
        if old < 4 {
            // Before 2, there were no checked references, and before 4, none with a `merge`.
            out.append(&mut self.keep_references(old >= 2)?);
        }
        if old < 3 {
            out.append(&mut self.keep_stars()?);
        }
        let now = self.look_again()?;
        self.start_from(now);
        let broken = self.unnoticed()?;
        // If there is something, we look again next time.
        self.mark(if broken.is_empty() { NOW } else { NOW - 1 })?;
        out.extend(broken);
        // Tell the others.
        self.conn
            .execute_batch("UPDATE _dl_version SET n = n + 1 WHERE id = 1")?;
        Ok(out)
    }

    pub(crate) fn mark_version(&self) -> Result<()> {
        self.mark(NOW)
    }

    fn mark(&self, n: i64) -> Result<()> {
        let sql = "INSERT OR REPLACE INTO _dl_version (id, n) VALUES (?, ?)";
        self.conn.execute(sql, &[PLACE.into(), n.into()])?;
        Ok(())
    }

    /// The constraints from declarations that don't hold. Before version 4, a `unique` could miss
    /// some rows, because of the names of the columns, and `checked` did nothing with a `merge`.
    fn unnoticed(&self) -> Result<Vec<Warning>> {
        let mut out = Vec::new();
        let all = self.state.constraints().zip(self.state.guards.queries());
        let declared = self.state.plain_denials.len();
        for ((_, text), q) in all.skip(declared) {
            if self.violation(q, 1)?.is_empty() {
                continue;
            }
            out.push(Warning {
                message: format!(
                    "{text}, but some rows break that, which an older version didn't notice. \
                     `.violations` lists them. Until they are right, nothing else can be written"
                ),
                pos: None,
                source: text.clone(),
            });
        }
        // So that lookups and writes don't trust what is there.
        if !out.is_empty() {
            self.unsure.set(true);
        }
        Ok(out)
    }

    /// Rules for each `name*` that would mean something else now.
    fn keep_stars(&self) -> Result<Vec<Warning>> {
        let schema = &self.state.schema;
        // The two columns, and the name and the text of the rules.
        let mut made: BTreeMap<(String, [Option<String>; 2]), Option<(String, String)>> =
            BTreeMap::new();
        let mut taken: BTreeSet<String> = schema.rels.keys().cloned().collect();
        taken.extend(schema.rules.keys().cloned());
        let mut out = Vec::new();
        for (id, kind, src) in self.source_rows()? {
            let mut old = Vec::new();
            let new = without_stars(&src, &mut |name, ends| {
                let rel = schema.rels.get(name)?;
                let named = |i: usize| ends[i].or(Some(rel.cols.get(i)?.name.as_str()));
                let ends = [named(0), named(1)];
                let key = (name.to_string(), ends.map(|c| c.map(str::to_string)));
                let new = made.entry(key).or_insert_with(|| {
                    let all = (1..).map(|n| match n {
                        1 => format!("{name}_or_self"),
                        n => format!("{name}_or_self_{n}"),
                    });
                    let new = all.into_iter().find(|n| !taken.contains(n))?;
                    let rules = old_star(rel, ends, &schema.rels, &new)?;
                    taken.insert(new.clone());
                    Some((new, rules))
                });
                let new = new.as_ref()?.0.clone();
                old.push((format!("{name}*"), new.clone()));
                Some(new)
            })?;
            let Some((star, name)) = old.first() else {
                continue;
            };
            out.push(Warning {
                message: format!(
                    "`{star}` only has what is in a pair of its relation from now on. This \
                     reads `{name}` instead, a new rule that means what `{star}` did before"
                ),
                pos: None,
                source: src.clone(),
            });
            let sql = "UPDATE _dl_source SET source = ? WHERE id = ?";
            self.conn.execute(sql, &[new.as_str().into(), id.into()])?;
            if kind == "store" {
                let sql = "UPDATE _dl_source SET name = ? WHERE id = ?";
                self.conn.execute(sql, &[name.as_str().into(), id.into()])?;
                self.drop_store(star)?;
            }
        }
        for (name, rules) in made.into_values().flatten() {
            for (_, src) in parse(&rules)? {
                let sql = "INSERT INTO _dl_source (kind, name, source) VALUES ('rule', ?, ?)";
                self.conn
                    .execute(sql, &[name.as_str().into(), src.as_str().into()])?;
            }
        }
        Ok(out)
    }

    fn source_rows(&self) -> Result<Vec<(i64, String, String)>> {
        let mut out = Vec::new();
        let sql = "SELECT id, kind, source FROM _dl_source ORDER BY id";
        self.conn.query(sql, &[], &mut |r| {
            out.push((r.get_i64(0)?, r.get_text(1)?, r.get_text(2)?));
            Ok(())
        })?;
        Ok(out)
    }

    /// A reference of `rel` that leads nowhere.
    fn broken_reference(&self, rel: &str) -> Result<Option<String>> {
        let all = self.state.constraints().zip(self.state.guards.queries());
        for ((body, text), q) in all.skip(self.state.plain_denials.len()) {
            let of = matches!(body.as_slice(), [Literal::Is(a), Literal::Not(_)] if a.name == rel);
            if of && !self.violation(q, 1)?.is_empty() {
                return Ok(Some(text.clone()));
            }
        }
        Ok(None)
    }

    /// Those that lead nowhere were fine before. With `merges`, only for these.
    fn keep_references(&self, merges: bool) -> Result<Vec<Warning>> {
        let mut out = Vec::new();
        for src in self.source()? {
            for (s, text) in parse(&src)? {
                let (Statement::Relation(d) | Statement::Reshape(d, _)) = s else {
                    continue;
                };
                // Who wrote `checked` wants to know.
                if d.checked.is_some() || (merges && d.merge.is_none()) {
                    continue;
                }
                let Some(what) = self.broken_reference(&d.name)? else {
                    continue;
                };
                // On a line of its own, as a comment may stand before it.
                let new = format!("{text}\nunchecked");
                let sql = "UPDATE _dl_source SET source = ? WHERE source = ?";
                self.conn
                    .execute(sql, &[new.as_str().into(), src.as_str().into()])?;
                out.push(Warning {
                    message: format!(
                        "{what}, but some rows refer to nothing. This is checked from now on \
                         except for `{}`, which is `unchecked` now. When its rows are right, \
                         declare it with `checked`",
                        d.name
                    ),
                    pos: None,
                    source: text,
                });
            }
        }
        Ok(out)
    }
}
