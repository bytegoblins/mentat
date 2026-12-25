// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Rows by their keys, with the rows they refer to and those that refer to them.
//!
//! Each level of a pattern takes one statement for up to 64 rows of the level
//! above. That is quicker than one for each row, and unlike a join it doesn't
//! repeat a row for each combination of what belongs to it.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use sql_traits::conn::{SqlConn, SqlValue};

use crate::ast::{Item, Pattern, Term, Value};
use crate::check::{IrAtom, IrRule, Rel, Schema, L};
use crate::compile::quote;
use crate::db::{value, Answer, Db};
use crate::error::{Error, Pos, Result};
use crate::parse::parse_pattern;
use crate::past::{was, Then};
use crate::things::Shown;
use crate::types;

/// Keys in one statement. More aren't quicker.
const BATCH: usize = 64;

/// A row from [`Db::pull`], with its columns in the order of the pattern.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub columns: Vec<(String, Node)>,
}

/// What a [`Row`] has in one place.
#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    /// A column. Also a reference that is null or that leads to no row.
    Value(Value),
    /// The row that a reference leads to.
    Row(Row),
    /// The rows that refer to this one.
    Rows(Vec<Row>),
}

impl Row {
    /// What stands under a name, as the pattern has it: `name`, `boss` or
    /// `pet.owner`.
    pub fn get(&self, name: &str) -> Option<&Node> {
        self.columns.iter().find(|c| c.0 == name).map(|c| &c.1)
    }

    /// The value of a column.
    pub fn value(&self, name: &str) -> Option<&Value> {
        match self.get(name) {
            Some(Node::Value(v)) => Some(v),
            _ => None,
        }
    }

    /// The row that a reference leads to.
    pub fn row(&self, name: &str) -> Option<&Row> {
        match self.get(name) {
            Some(Node::Row(r)) => Some(r),
            _ => None,
        }
    }

    /// The rows under a name such as `pet.owner`, or none.
    pub fn rows(&self, name: &str) -> &[Row] {
        match self.get(name) {
            Some(Node::Rows(r)) => r,
            _ => &[],
        }
    }
}

/// A key for [`Db::pull`]: a value, or a list of them where the key has several
/// columns.
pub trait Key {
    fn values(&self) -> &[Value];
}

impl Key for Value {
    fn values(&self) -> &[Value] {
        std::slice::from_ref(self)
    }
}

impl Key for Vec<Value> {
    fn values(&self) -> &[Value] {
        self
    }
}

/// What to read of a relation, checked.
struct Wanted<'a> {
    rel: &'a Rel,
    parts: Vec<Part<'a>>,
}

struct Part<'a> {
    name: String,
    /// From a `*`, so something else may take its place.
    all: bool,
    from: From<'a>,
}

enum From<'a> {
    Column(usize),
    /// Through the reference in a column.
    To(usize, Wanted<'a>),
    /// Rows whose column refers to this one's key, which is in the first column.
    Back(usize, usize, Wanted<'a>),
    /// The same again from each row that this gives. What it wants ends with a
    /// column to go on from.
    Far(Box<From<'a>>),
}

/// The state to read, and the relations that have changed since, with whether rows
/// of their history count.
type Past = Option<(i64, BTreeMap<String, bool>)>;

/// The relations in a pattern.
fn read<'a>(what: &Wanted<'a>, out: &mut Vec<&'a str>) {
    fn from<'a>(f: &From<'a>, out: &mut Vec<&'a str>) {
        match f {
            From::Column(_) => {}
            From::To(_, w) | From::Back(_, _, w) => read(w, out),
            From::Far(f) => from(f, out),
        }
    }
    out.push(&what.rel.name);
    what.parts.iter().for_each(|p| from(&p.from, out));
}

fn table<'a>(schema: &'a Schema, name: &str, pos: Pos) -> Result<&'a Rel> {
    let facts = schema.stored(name).filter(|_| !schema.both.contains(name));
    facts.ok_or_else(|| {
        let known = schema.rules.contains_key(name) || schema.rels.contains_key(name);
        Error::at(
            pos,
            match known {
                true => format!("`{name}` comes from rules: `pull` reads only facts"),
                false => format!("unknown relation `{name}`"),
            },
        )
    })
}

fn wanted<'a>(schema: &'a Schema, rel: &'a Rel, items: &[Item]) -> Result<Wanted<'a>> {
    let column = |rel: &Rel, name: &str, pos: Pos| {
        let at = rel.cols.iter().position(|c| c.name == name);
        at.ok_or_else(|| Error::at(pos, format!("`{}` has no column `{name}`", rel.name)))
    };
    let mut parts: Vec<Part> = Vec::new();
    for i in items {
        let (i, far) = match i {
            Item::Far(i) => (&**i, true),
            i => (i, false),
        };
        let mut new = match i {
            // The parser makes no such thing.
            Item::Far(_) => continue,
            Item::All => {
                for (i, c) in rel.cols.iter().enumerate() {
                    if !parts.iter().any(|p| p.name == c.name) {
                        parts.push(Part {
                            name: c.name.clone(),
                            all: true,
                            from: From::Column(i),
                        });
                    }
                }
                continue;
            }
            Item::Column(name, None, pos) => Part {
                name: name.clone(),
                all: false,
                from: From::Column(column(rel, name, *pos)?),
            },
            Item::Column(name, Some(items), pos) => {
                let at = column(rel, name, *pos)?;
                let col = &rel.cols[at];
                let Some(to) = col.ty.of.as_ref().filter(|_| col.target.is_some()) else {
                    let m = format!("{}.{name} doesn't refer to another relation", rel.name);
                    return Err(Error::at(*pos, m));
                };
                let to = table(schema, to, *pos)?;
                Part {
                    name: name.clone(),
                    all: false,
                    from: From::To(at, wanted(schema, to, items)?),
                }
            }
            Item::Back(other, name, items, pos) => {
                let other = table(schema, other, *pos)?;
                let at = column(other, name, *pos)?;
                let col = &other.cols[at];
                let (true, [key]) = (
                    col.target.is_some() && col.ty.of.as_ref() == Some(&rel.name),
                    &rel.key[..],
                ) else {
                    let m = format!("{}.{name} doesn't refer to `{}`", other.name, rel.name);
                    return Err(Error::at(*pos, m));
                };
                Part {
                    name: format!("{}.{name}", other.name),
                    all: false,
                    from: From::Back(*key, at, wanted(schema, other, items)?),
                }
            }
        };
        if far {
            let (Item::Column(_, _, pos) | Item::Back(_, _, _, pos)) = i else {
                continue;
            };
            let (what, next) = match &mut new.from {
                // From the row that it leads to, to the next one.
                From::To(col, what) => (what, *col),
                // From a row that refers here, to those that refer to that one.
                From::Back(key, _, what) => (what, *key),
                _ => continue,
            };
            if what.rel.name != rel.name {
                let m = format!(
                    "`{}` leads from `{}` to `{}`, so it can't be repeated with `+`",
                    new.name, rel.name, what.rel.name
                );
                return Err(Error::at(*pos, m));
            }
            what.parts.push(Part {
                name: String::new(),
                all: false,
                from: From::Column(next),
            });
            new.name.push('+');
            new.from = From::Far(Box::new(new.from));
        }
        // `*` and then a reference: the row instead of its key.
        match parts.iter_mut().find(|p| p.name == new.name) {
            None => parts.push(new),
            Some(old) if old.all => *old = new,
            Some(_) => {
                let m = format!("`{}` is there twice", new.name);
                let pos = match i {
                    Item::Column(_, _, pos) | Item::Back(_, _, _, pos) => *pos,
                    Item::All | Item::Far(_) => Pos::default(),
                };
                return Err(Error::at(pos, m));
            }
        }
    }
    Ok(Wanted { rel, parts })
}

/// Lists without repeats, and where each of `all` is in it. Those with a null
/// lead nowhere.
fn distinct(all: Vec<Vec<Value>>) -> (Vec<Vec<Value>>, Vec<Option<usize>>) {
    let mut seen: HashMap<String, usize> = HashMap::new();
    let (mut once, mut at) = (Vec::new(), Vec::new());
    for k in all {
        if k.contains(&Value::Null) {
            at.push(None);
            continue;
        }
        let n = *seen.entry(format!("{k:?}")).or_insert_with(|| {
            once.push(k);
            once.len() - 1
        });
        at.push(Some(n));
    }
    (once, at)
}

impl<C: SqlConn> Db<C> {
    /// Look up rows by their keys, with what they refer to and what refers to
    /// them:
    ///
    /// ```no_run
    /// # fn f<C: sql_traits::conn::SqlConn>(db: &mut mentat_datalog::Db<C>) -> mentat_datalog::Result<()> {
    /// # use mentat_datalog::Value;
    /// // .rel person(id: int, name: text, boss: person?) key id
    /// // .rel pet(name: text, owner: person) key name
    /// let found = db.pull(
    ///     "person(name, boss(name, boss(name)), pet.owner(*))",
    ///     &[Value::Int(7), Value::Int(9)],
    /// )?;
    /// for person in found.iter().flatten() {
    ///     let boss = person.row("boss").and_then(|b| b.value("name"));
    ///     println!("{:?} {boss:?}, {} pets", person.value("name"), person.rows("pet.owner").len());
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// There is one row for each key, in the same order, or `None` if the relation
    /// doesn't have it. `*` stands for all columns. A reference with a list gives
    /// the row it leads to, and its plain value if it is null or there is no such
    /// row. `pet.owner(…)` gives the rows of `pet` whose `owner` is this one, in the
    /// order of their keys. The pattern says how deep to go, so rows that refer to
    /// each other are no problem.
    ///
    /// With `+`, a reference between rows of one relation is followed as far as it
    /// goes: `boss+(name)` gives the boss, the boss of that one, and so on, and
    /// `person.boss+(name)` all people below someone, the nearest first. Each comes
    /// once, also if the references go round in a circle.
    ///
    /// `person(name, boss(name)) as of 5` gives the rows of an earlier state, by the
    /// number of a transaction or a time in quotes, as in a query.
    pub fn pull<K: Key>(&mut self, pattern: &str, keys: &[K]) -> Result<Vec<Option<Row>>> {
        let Pattern {
            rel,
            items,
            at: then,
            pos,
        } = parse_pattern(pattern)?;
        self.refresh();
        self.atomic(|db| {
            let schema = &db.state.schema;
            let rel = table(schema, &rel, pos)?;
            if rel.key.is_empty() {
                let m = format!("`{}` has no key to look up its rows by", rel.name);
                return Err(Error::at(pos, m));
            }
            let what = wanted(schema, rel, &items)?;
            let keys: Result<_> = keys.iter().map(|k| key(rel, k.values())).collect();
            let (once, at) = distinct(keys?);
            let past = match &then {
                None => None,
                Some(then) => db.past_of(&what, then, &[], &mut BTreeSet::new())?,
            };
            let mut found = db.level(&what, &rel.key, &once, &past)?;
            let mut left = vec![0; once.len()];
            at.iter().flatten().for_each(|n| left[*n] += 1);
            let row = |n: Option<usize>| {
                let n = n?;
                left[n] -= 1;
                match left[n] {
                    0 => found[n].pop(),
                    _ => found[n].first().cloned(),
                }
            };
            Ok(at.into_iter().map(row).collect())
        })
    }

    fn past_of(
        &self,
        what: &Wanted,
        then: &Term,
        params: &[(&str, Value)],
        used: &mut BTreeSet<String>,
    ) -> Result<Past> {
        let schema = &self.state.schema;
        let mut rels = Vec::new();
        read(what, &mut rels);
        let atom = |rel: &&str| {
            L::Is(IrAtom {
                rel: rel.to_string(),
                args: Vec::new(),
            })
        };
        let all = IrRule {
            head: Vec::new(),
            body: rels.iter().map(atom).collect(),
            aggs: Vec::new(),
        };
        self.has_past(schema, &all)?;
        let then = self.moment(then, params, used)?;
        Ok(Some((then, self.since(schema, &all, then)?)))
    }

    /// For `?- emp[7].`, all columns of the row in place of its key, also those without a value.
    pub(crate) fn whole_rows(
        &self,
        a: &mut Answer,
        shown: &Shown,
        at: Option<&Term>,
        params: &[(&str, Value)],
        used: &mut BTreeSet<String>,
    ) -> Result<()> {
        let schema = &self.state.schema;
        let rel = table(schema, &shown.rel, Pos::default())?;
        let what = wanted(schema, rel, &[Item::All])?;
        let past = match at {
            None => None,
            Some(at) => self.past_of(&what, at, params, used)?,
        };
        let own: Vec<usize> = shown
            .keys
            .iter()
            .filter_map(|k| a.columns.iter().position(|c| c == k))
            .collect();
        let keys = a.rows.iter();
        let keys = keys.map(|r| own.iter().map(|i| r[*i].clone()).collect());
        let (once, whose) = distinct(keys.collect());
        let found = self.level(&what, &rel.key, &once, &past)?;
        let rest: Vec<usize> = (0..a.columns.len()).filter(|i| !own.contains(i)).collect();
        let mut rows = Vec::new();
        for (r, n) in a.rows.iter().zip(whose) {
            // A reference may lead nowhere.
            let Some(row) = n.and_then(|n| found[n].first()) else {
                continue;
            };
            let mut out: Vec<Value> = rest.iter().map(|i| r[*i].clone()).collect();
            out.extend(row.columns.iter().map(|(_, n)| match n {
                Node::Value(v) => v.clone(),
                _ => Value::Null,
            }));
            rows.push(out);
        }
        let mut columns: Vec<String> = rest.iter().map(|i| a.columns[*i].clone()).collect();
        columns.extend(rel.cols.iter().map(|c| c.name.clone()));
        *a = Answer { columns, rows };
        Ok(())
    }

    /// For each of `keys`, the rows with these values in `cols`.
    fn level(
        &self,
        what: &Wanted,
        cols: &[usize],
        keys: &[Vec<Value>],
        past: &Past,
    ) -> Result<Vec<Vec<Row>>> {
        let rel = what.rel;
        if cols != rel.key {
            self.want_columns(rel, cols);
        }
        // Where the rows are, and which of them count.
        let mut places = vec![(rel.table.clone(), String::new())];
        if let Some((at, changed)) = past {
            if let Some(twice) = changed.get(&rel.name) {
                let then = |past| {
                    let then = Then { at: *at, past };
                    format!(" AND {}", then.sql("t", &at.to_string()))
                };
                places[0].1 = then(false);
                if *twice {
                    let was = was(rel, *at);
                    self.want_columns(&was, cols);
                    places.push((was.table, then(true)));
                }
            }
        }
        let read: Vec<String> = rel.cols.iter().map(|c| c.read("t.")).collect();
        let on = |(i, c): (usize, &usize)| format!("{} = _dl_keys.c{i}", rel.cols[*c].exact("t."));
        let on: Vec<String> = cols.iter().enumerate().map(on).collect();
        let order: Vec<String> = match rel.key.is_empty() {
            true => (0..rel.cols.len()).map(|i| (i + 2).to_string()).collect(),
            false => rel.key.iter().map(|i| (i + 2).to_string()).collect(),
        };
        let one = |i: usize| {
            let each = (0..cols.len()).map(|c| format!(", ?{}", i * cols.len() + c + 1));
            format!("({i}{})", each.collect::<String>())
        };
        let names: String = (0..cols.len()).map(|i| format!(", c{i}")).collect();
        let part = |(table, then): &(String, String)| {
            format!(
                "SELECT {}_dl_keys.n, {} FROM _dl_keys CROSS JOIN {} AS t WHERE {}{then}",
                if rel.unique { "" } else { "DISTINCT " },
                read.join(", "),
                quote(table),
                on.join(" AND "),
            )
        };
        let parts: Vec<String> = places.iter().map(part).collect();
        let sql = |n: usize| {
            format!(
                "WITH _dl_keys(n{names}) AS (VALUES {}) {} ORDER BY 1, {}",
                (0..n).map(one).collect::<Vec<_>>().join(", "),
                parts.join(" UNION "),
                order.join(", ")
            )
        };

        // The rows of all keys, and whose they are.
        let (mut rows, mut of) = (Vec::new(), Vec::new());
        for (b, batch) in keys.chunks(BATCH).enumerate() {
            // Few texts, so that the database can keep the statements.
            let n = batch.len().next_power_of_two();
            let mut args: Vec<SqlValue> = batch.iter().flatten().map(Value::to_sql).collect();
            args.resize(n * cols.len(), SqlValue::Null);
            self.conn.query_cached(&sql(n), &args, &mut |r| {
                of.push(b * BATCH + r.get_i64(0)? as usize);
                let get =
                    |(i, c): (usize, &crate::check::Col)| Ok(value(r.get_value(i + 1)?, c.ty.base));
                let row: std::result::Result<Vec<Value>, sql_traits::conn::SqlError> =
                    rel.cols.iter().enumerate().map(get).collect();
                rows.push(row?);
                Ok(())
            })?;
        }

        let mut out: Vec<Row> = rows.iter().map(|_| Row::default()).collect();
        let through = |col: usize, what: &Wanted, cols: &[usize]| {
            let (once, at) = distinct(rows.iter().map(|r| vec![r[col].clone()]).collect());
            Ok::<_, Error>((self.level(what, cols, &once, past)?, at))
        };
        for p in &what.parts {
            let nodes: Vec<Node> = match &p.from {
                From::Column(c) => rows.iter().map(|r| Node::Value(r[*c].clone())).collect(),
                From::To(c, to) => {
                    let (found, at) = through(*c, to, &to.rel.key)?;
                    let node = |(r, n): (&Vec<Value>, Option<usize>)| match n
                        .and_then(|n| found[n].first())
                    {
                        Some(row) => Node::Row(row.clone()),
                        None => Node::Value(r[*c].clone()),
                    };
                    rows.iter().zip(at).map(node).collect()
                }
                From::Back(key, col, from) => {
                    let (found, at) = through(*key, from, &[*col])?;
                    let node =
                        |n: Option<usize>| Node::Rows(n.map_or(Vec::new(), |n| found[n].clone()));
                    at.into_iter().map(node).collect()
                }
                From::Far(step) => {
                    let from = match &**step {
                        From::To(c, _) | From::Back(c, ..) | From::Column(c) => *c,
                        From::Far(_) => continue,
                    };
                    let starts: Vec<&Value> = rows.iter().map(|r| &r[from]).collect();
                    let found = self.far(step, &starts, past)?;
                    found.into_iter().map(Node::Rows).collect()
                }
            };
            for (row, node) in out.iter_mut().zip(nodes) {
                row.columns.push((p.name.clone(), node));
            }
        }
        let mut all = vec![Vec::new(); keys.len()];
        for (n, row) in of.into_iter().zip(out) {
            all[n].push(row);
        }
        Ok(all)
    }
}

impl<C: SqlConn> Db<C> {
    /// The rows that `step` leads to from each of `starts`, once or more often.
    fn far(&self, step: &From, starts: &[&Value], past: &Past) -> Result<Vec<Vec<Row>>> {
        let (what, cols) = match step {
            From::To(_, what) => (what, what.rel.key.clone()),
            From::Back(_, col, what) => (what, vec![*col]),
            _ => return Ok(vec![Vec::new(); starts.len()]),
        };
        // The number of each place to go on from, and the rows one step from there:
        // with where each of them leads.
        let mut number: HashMap<String, usize> = HashMap::new();
        let mut places: Vec<Vec<(usize, Row)>> = Vec::new();
        let mut open: Vec<Vec<Value>> = Vec::new();
        let mut place = |v: &Value, open: &mut Vec<Vec<Value>>| {
            let n = number.len();
            *number.entry(format!("{v:?}")).or_insert_with(|| {
                open.push(vec![v.clone()]);
                n
            })
        };
        let from: Vec<usize> = starts.iter().map(|v| place(v, &mut open)).collect();
        while !open.is_empty() {
            let mut next = Vec::new();
            // A null leads nowhere, as in SQL.
            for rows in self.level(what, &cols, &open, past)? {
                let mut to = Vec::with_capacity(rows.len());
                for mut row in rows {
                    if let Some((_, Node::Value(v))) = row.columns.pop() {
                        to.push((place(&v, &mut next), row));
                    }
                }
                places.push(to);
            }
            open = next;
        }
        // Going to a row by its key, all that lead there have the same number. Going
        // back, each row has its own. So this visits each row once.
        let one = |start: &usize| {
            let (mut out, mut seen) = (Vec::new(), BTreeSet::from([*start]));
            let mut open = VecDeque::from([*start]);
            while let Some(n) = open.pop_front() {
                for (to, row) in &places[n] {
                    out.push((*to, row.clone()));
                    if seen.insert(*to) {
                        open.push_back(*to);
                    }
                }
            }
            out
        };
        let back = matches!(step, From::Back(..));
        let alone = |rows: Vec<(usize, Row)>| {
            // In a circle, the last step comes back to the first row.
            let mut seen = BTreeSet::new();
            let rows = rows.into_iter();
            rows.filter(|(to, _)| !back || seen.insert(*to))
                .map(|r| r.1)
                .collect()
        };
        Ok(from.iter().map(one).map(alone).collect())
    }
}

/// A key's values, as the columns have them.
fn key(rel: &Rel, values: &[Value]) -> Result<Vec<Value>> {
    if values.len() != rel.key.len() {
        return Err(Error::new(format!(
            "the key of `{}` has {} columns, but this one has {}",
            rel.name,
            rel.key.len(),
            values.len()
        )));
    }
    let one = |(v, i): (&Value, &usize)| {
        let col = &rel.cols[*i];
        if *v == Value::Null {
            return Ok(Value::Null);
        }
        col.ty.base.coerce(v.clone()).ok_or_else(|| {
            let base = col.ty.base;
            let m = format!(
                "`{v}` doesn't fit {}.{}, which is {}",
                rel.name,
                col.name,
                base.name()
            );
            Error::new(m + types::hint(base))
        })
    };
    values.iter().zip(&rel.key).map(one).collect()
}
