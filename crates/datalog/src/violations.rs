// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! What breaks a constraint: [`Db::violations`], and the details in an error.
//!
//! A question for a constraint's body finds the values of its variables. With these, the
//! rows behind each of its conditions are looked up one relation at a time. To ask for all
//! columns in the question itself would leave out rows, since a variable is never null.

use std::collections::BTreeMap;
use std::fmt;

use sql_traits::conn::{SqlConn, SqlValue};

use crate::ast::{Atom, Literal, Path, Term, Value};
use crate::check::{Query, Rel, MATCH};
use crate::compile::quote;
use crate::db::{reads, value, Db};
use crate::error::{Error, Result};

/// How many violations an error shows, and how many rows of each relation.
pub(crate) const SHOWN: usize = 3;

/// With more violations than this, an index for finding their rows is worth it.
const WITHOUT_INDEX: usize = 8;

/// One constraint, from [`Db::violations`].
#[derive(Clone, Debug)]
pub struct Constraint {
    /// As it was declared, such as `:- edge+(N, N).`
    pub text: String,
    pub state: ConstraintState,
}

#[derive(Clone, Debug)]
pub enum ConstraintState {
    Holds,
    Violated(Violations),
    /// It can't be checked, for example because a number gets too large. It may be violated.
    Unknown(Error),
}

/// What breaks one constraint.
#[derive(Clone, Debug, PartialEq)]
pub struct Violations {
    /// The constraint, as it was declared.
    pub constraint: String,
    /// In no particular order, and not more than asked for.
    pub found: Vec<Violation>,
    /// Whether there are others.
    pub more: bool,
}

/// One match of a constraint's body.
#[derive(Clone, Debug, PartialEq)]
pub struct Violation {
    /// The constraint's variables, except those that start with `_`.
    pub values: Vec<(String, Value)>,
    /// One for each relation in the body, in that order.
    pub matches: Vec<Match>,
}

/// What a condition such as `edge(X, _)` or `not node(X, _)` found.
#[derive(Clone, Debug, PartialEq)]
pub struct Match {
    /// `edge`, or `edge+` for a path.
    pub relation: String,
    /// Whether the condition starts with `not`. Then there is no such row.
    pub not: bool,
    /// The names of the columns, if the relation is declared and this isn't a path.
    pub columns: Vec<String>,
    /// All rows that match, or one, if it comes from rules. A value is missing if the
    /// constraint has `_` there and we don't know more.
    pub rows: Vec<Vec<Option<Value>>>,
    /// Whether there are more rows.
    pub more: bool,
}

/// A value as a program would write it.
struct Literally<'a>(&'a Value);

impl fmt::Display for Literally<'_> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self.0 {
            Value::Text(s) => {
                let s = s.replace('\\', "\\\\").replace('"', "\\\"");
                write!(f, "\"{}\"", s.replace('\n', "\\n").replace('\t', "\\t"))
            }
            v @ (Value::Date(_) | Value::Time(_) | Value::Uuid(_)) => write!(f, "\"{v}\""),
            v @ Value::Bytes(_) => write!(f, "bytes(\"{v}\")"),
            v => write!(f, "{v}"),
        }
    }
}

/// A line for each row, such as `t(id: 2, v: -5)`.
impl fmt::Display for Match {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        for (n, row) in self.rows.iter().enumerate() {
            let line = if n > 0 { "\n" } else { "" };
            let no = if self.not { "no " } else { "" };
            write!(f, "{line}{no}{}(", self.relation)?;
            for (i, v) in row.iter().enumerate() {
                f.write_str(if i > 0 { ", " } else { "" })?;
                if let Some(name) = self.columns.get(i) {
                    write!(f, "{name}: ")?;
                }
                match v {
                    Some(v) => write!(f, "{}", Literally(v))?,
                    None => f.write_str("_")?,
                }
            }
            f.write_str(")")?;
        }
        if self.more {
            write!(f, "\nand more rows of `{}`", self.relation)?;
        }
        Ok(())
    }
}

impl Violation {
    /// ` (X = 1, Y = 2)`, or nothing.
    fn values(&self) -> String {
        if self.values.is_empty() {
            return String::new();
        }
        let each = self.values.iter().map(|(name, v)| format!("{name} = {v}"));
        format!(" ({})", each.collect::<Vec<_>>().join(", "))
    }

    fn rows(&self) -> String {
        let lines = self.matches.iter().map(|m| m.to_string());
        let lines: Vec<String> = lines
            .flat_map(|m| {
                m.lines()
                    .map(|l| format!("\n  {l}"))
                    .collect::<Vec<String>>()
            })
            .collect();
        lines.concat()
    }
}

/// The constraint and the first violation's values in a line, then its rows, then the others.
impl fmt::Display for Violations {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.constraint)?;
        for (i, v) in self.found.iter().enumerate() {
            f.write_str(if i > 0 { "\nand" } else { "" })?;
            write!(f, "{}{}", v.values(), v.rows())?;
        }
        if self.more {
            f.write_str("\nand more")?;
        }
        Ok(())
    }
}

impl fmt::Display for Constraint {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match &self.state {
            ConstraintState::Holds => write!(f, "holds: {}", self.text),
            ConstraintState::Violated(v) => write!(f, "violated: {v}"),
            ConstraintState::Unknown(e) => write!(f, "can't be checked: {}\n  {e}", self.text),
        }
    }
}

impl Constraint {
    /// What another part of the same one gave.
    fn add(&mut self, other: ConstraintState, limit: usize) {
        match (&mut self.state, other) {
            (_, ConstraintState::Holds) | (ConstraintState::Unknown(_), _) => {}
            (ConstraintState::Violated(v), ConstraintState::Violated(mut more)) => {
                v.found.append(&mut more.found);
                v.more |= more.more || v.found.len() > limit;
                v.found.truncate(limit);
            }
            (state, other) => *state = other,
        }
    }
}

/// Whether two bodies differ only in the names of their variables.
pub(crate) fn same(a: &[Literal], b: &[Literal]) -> bool {
    a.len() == b.len() && numbered(a) == numbered(b)
}

/// With the variables named after the order in which they come.
fn numbered(body: &[Literal]) -> Vec<Literal> {
    let (mut body, mut names) = (body.to_vec(), Vec::new());
    body.iter_mut().for_each(|l| {
        l.each_name(&mut |v| {
            let at = names.iter().position(|n| n == v).unwrap_or_else(|| {
                names.push(v.clone());
                names.len() - 1
            });
            *v = at.to_string();
        });
    });
    body
}

impl<C: SqlConn> Db<C> {
    /// Check all constraints in full, and list them with what breaks them: up to `limit`
    /// violations of each, with up to `limit` rows of each relation.
    ///
    /// Use it to find what SQL from outside has broken, and to see all that a repair has to
    /// change. It changes nothing. In a transaction it sees what that has done so far.
    ///
    /// ```no_run
    /// # fn f<C: sql_traits::conn::SqlConn>(db: &mut mentat_datalog::Db<C>) -> mentat_datalog::Result<()> {
    /// for c in db.violations(10)? {
    ///     println!("{c}");
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// prints
    ///
    /// ```text
    /// violated: :- t(_, V), V < 0. (V = -5)
    ///   t(id: 2, v: -5)
    /// and (V = -6)
    ///   t(id: 3, v: -6)
    /// holds: :- edge+(N, N).
    /// ```
    pub fn violations(&mut self, limit: usize) -> Result<Vec<Constraint>> {
        self.refresh();
        // Undone, with the indexes it makes. To commit them would check the constraints, and
        // so fail if one is violated.
        let tx = self.open_tx("BEGIN")?;
        let state = tx.state.clone();
        let mut out = Vec::new();
        for ((body, text), q) in state.constraints().zip(state.guards.queries()) {
            let state = match tx.violation(q, limit.saturating_add(1)) {
                Err(e) if e.stopped => return Err(e),
                Err(e) => ConstraintState::Unknown(Error { pos: None, ..e }),
                Ok(found) if found.is_empty() => ConstraintState::Holds,
                Ok(found) => {
                    let known = tx.details(body, text, q, found, limit, true);
                    ConstraintState::Violated(known)
                }
            };
            let new = Constraint {
                text: text.clone(),
                state,
            };
            // Those of a declaration may have several parts.
            match out
                .last_mut()
                .filter(|c: &&mut Constraint| c.text == new.text)
            {
                Some(c) => c.add(new.state, limit),
                None => out.push(new),
            }
        }
        // The last one may lack some rows.
        tx.conn.go_on()?;
        Ok(out)
    }

    /// The error for a commit that would break a constraint.
    pub(crate) fn violated(
        &self,
        body: &[Literal],
        text: &str,
        q: &Query,
        found: Vec<Vec<Value>>,
    ) -> Error {
        let v = self.details(body, text, q, found, SHOWN, false);
        Error {
            message: format!("constraint violated: {v}"),
            pos: None,
            violated: Some(Box::new(v)),
            stopped: false,
        }
    }

    /// `index`: whether we may make one, since all is undone afterwards.
    fn details(
        &self,
        body: &[Literal],
        text: &str,
        q: &Query,
        mut found: Vec<Vec<Value>>,
        limit: usize,
        index: bool,
    ) -> Violations {
        let more = found.len() > limit;
        found.truncate(limit);
        let index = index && found.len() > WITHOUT_INDEX;
        let mut out = Vec::new();
        for (n, row) in found.into_iter().enumerate() {
            let known: BTreeMap<&str, &Value> =
                q.columns.iter().map(String::as_str).zip(&row).collect();
            let mut matches = Vec::new();
            for l in body {
                let (a, not) = match l {
                    Literal::Is(a) if a.name != MATCH => (a, false),
                    Literal::Not(a) if a.name != MATCH => (a, true),
                    _ => continue,
                };
                matches.push(self.matched(a, not, &known, limit, index && n == 0));
            }
            let named = q.columns.iter().cloned().zip(row);
            out.push(Violation {
                values: named.filter(|(name, _)| !name.starts_with('_')).collect(),
                matches,
            });
        }
        Violations {
            constraint: text.to_string(),
            found: out,
            more,
        }
    }

    fn matched(
        &self,
        a: &Atom,
        not: bool,
        known: &BTreeMap<&str, &Value>,
        limit: usize,
        index: bool,
    ) -> Match {
        let rel = self.state.schema.rels.get(&a.name);
        // The columns of a path have the types of its relation, but it isn't one of its rows.
        let own = rel.filter(|_| a.path.is_none());
        let mut row = vec![None; own.map_or(a.args.len(), |r| r.cols.len())];
        for (i, arg) in a.args.iter().enumerate() {
            let by_name = |c: &String| own.and_then(|r| r.cols.iter().position(|x| x.name == *c));
            let i = arg.column.as_ref().and_then(by_name).unwrap_or(i);
            row[i] = match &arg.term {
                Term::Var(v) => known.get(v.as_str()).map(|v| (*v).clone()),
                Term::Const(v) => {
                    let col = rel.and_then(|r| r.cols.get(i));
                    let fits = col.and_then(|c| c.ty.base.coerce(v.clone()));
                    Some(fits.unwrap_or_else(|| v.clone()))
                }
                _ => None,
            };
        }
        let mut out = Match {
            relation: match a.path {
                None => a.name.clone(),
                Some(Path::Plus) => format!("{}+", a.name),
                Some(Path::Star) => format!("{}*", a.name),
            },
            not,
            columns: own.map_or(Vec::new(), |r| {
                r.cols.iter().map(|c| c.name.clone()).collect()
            }),
            rows: Vec::new(),
            more: false,
        };
        if let Some(rel) = own.filter(|r| !not && r.merge.is_none() && row.contains(&None)) {
            // The violation is certain, so an error here must not hide it.
            if let Ok(rows) = self.look_up(rel, &row, limit.saturating_add(1), index) {
                out.more = rows.len() > limit;
                out.rows = rows;
                out.rows.truncate(limit);
            }
        }
        if out.rows.is_empty() && !out.more {
            // Known without looking, or it comes from rules.
            out.rows.push(row);
        }
        out
    }

    /// The rows with these values, and any others where there is none.
    fn look_up(
        &self,
        rel: &Rel,
        row: &[Option<Value>],
        limit: usize,
        index: bool,
    ) -> Result<Vec<Vec<Option<Value>>>> {
        let (mut on, mut args, mut cols) = (Vec::new(), Vec::<SqlValue>::new(), Vec::new());
        for (i, (c, v)) in rel.cols.iter().zip(row).enumerate() {
            match v {
                None => {}
                Some(Value::Null) => on.push(format!("{} IS NULL", c.exact("t."))),
                Some(v) => {
                    on.push(format!("{} = ?", c.exact("t.")));
                    args.push(v.to_sql());
                    cols.push(i);
                }
            }
        }
        let has_index = rel
            .indexes
            .iter()
            .any(|i| i.iter().any(|c| cols.contains(c)));
        if index && !cols.is_empty() && !has_index {
            // Without it, this only takes longer.
            let _ = self.index(rel, &cols, false);
        }
        let on = match on.is_empty() {
            true => String::new(),
            false => format!(" WHERE {}", on.join(" AND ")),
        };
        let sql = format!(
            "SELECT {}{} FROM {} AS t{on} LIMIT {}",
            if rel.unique { "" } else { "DISTINCT " },
            reads(rel, "t."),
            quote(&rel.table),
            i64::try_from(limit).unwrap_or(i64::MAX),
        );
        let mut out = Vec::new();
        self.conn.query_cached(&sql, &args, &mut |r| {
            let mut row = Vec::with_capacity(rel.cols.len());
            for (i, c) in rel.cols.iter().enumerate() {
                row.push(Some(value(r.get_value(i)?, c.ty.base)));
            }
            out.push(row);
            Ok(())
        })?;
        Ok(out)
    }
}
