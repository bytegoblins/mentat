// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Programs that are read, checked and compiled once, and run many times.
//!
//! [`Db::run`] goes the same way, with items it uses once.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use sql_traits::conn::SqlConn;

use crate::ast::{Arg, Ask, Atom, Literal, Op, Rule, Statement, Term, Value};
use crate::check::{Change, IrRule, Query, Rel, Schema};
use crate::compile::{Plan, Ways};
use crate::db::{fact_row, param, row_values, Answer, Db};
use crate::error::{Error, Pos, Result};
use crate::nest::{names_in, params, ready, ready_query, Around};
use crate::parse::parse;
use crate::things::{key_only, Check, Plain, Shown, Written};
use crate::warn::{warnings, Warning};

/// A program from [`Db::prepare`], to run with [`Db::run_prepared`].
pub struct Prepared {
    src: String,
    /// The rules and declarations it was checked against.
    state: u64,
    schema: Arc<Schema>,
    items: Vec<Item>,
    warnings: Vec<Warning>,
}

impl Prepared {
    /// As [`Db::warnings`], for this program. They are looked for again after rules or
    /// declarations have changed, when it runs.
    pub fn warnings(&self) -> &[Warning] {
        &self.warnings
    }
}

/// A statement other than a declaration or a rule. What we find out about it
/// stays right for as long as those do.
pub(crate) enum Item {
    Fact(Atom),
    Change {
        atom: Atom,
        body: Vec<Literal>,
        params: BTreeSet<String>,
        update: bool,
        /// The constraints that its lookups rely on.
        relies: BTreeSet<String>,
        /// Queries, and what is wrong if one finds something.
        checks: Vec<(Item, String)>,
        ready: Option<Ready<Change>>,
    },
    Put(Box<Put>),
    Query {
        body: Vec<Literal>,
        /// All that are written there, also in a condition that needn't be worked out.
        params: BTreeSet<String>,
        ask: Ask,
        /// The columns of the answer, for a query of our own.
        only: Option<BTreeSet<String>>,
        /// The row to show in the end.
        shown: Option<Shown>,
        relies: BTreeSet<String>,
        ready: Option<Ready<Query>>,
    },
}

/// `emp[9] := (…) :- …`
pub(crate) struct Put {
    rel: Rel,
    pos: Pos,
    /// Where the value for each column comes from.
    cells: Vec<Cell>,
    /// Finds the values, if there is anything to find.
    rows: Option<Item>,
    params: BTreeSet<String>,
    relies: BTreeSet<String>,
    checks: Vec<(Item, String)>,
    /// All of it as a change of rows, to check the types.
    types: (Atom, Vec<Literal>),
    fits: bool,
    /// A change of one row, with a parameter for each column.
    one: Item,
}

enum Cell {
    Const(Value),
    Param(String),
    /// This column of `rows`
    Found(String),
}

pub(crate) struct Ready<T> {
    pub it: T,
    /// Without and with starting from the caller's values.
    plans: [Option<Arc<Planned>>; 2],
}

pub(crate) struct Planned {
    /// With stored results as tables.
    schema: Arc<Schema>,
    /// The stored results it reads.
    stores: Vec<String>,
    pub plan: Plan,
    /// The tables may have grown a lot since.
    ways: Ways,
}

impl<T> Ready<T> {
    pub fn new(it: T) -> Ready<T> {
        Ready {
            it,
            plans: [None, None],
        }
    }
}

impl Item {
    /// Check it, unless that was done before.
    fn check(&mut self, schema: &Schema) -> Result<()> {
        match self {
            Item::Fact(_) => {}
            Item::Change {
                atom,
                body,
                update,
                checks,
                ready,
                ..
            } => {
                if ready.is_none() {
                    *ready = Some(Ready::new(schema.change(atom, body, *update)?));
                }
                checks.iter_mut().try_for_each(|(i, _)| i.check(schema))?;
            }
            Item::Put(p) => {
                if !p.fits {
                    schema.change(&p.types.0, &p.types.1, true)?;
                    p.fits = true;
                }
                p.one.check(schema)?;
                p.checks.iter_mut().try_for_each(|(i, _)| i.check(schema))?;
                p.rows.iter_mut().try_for_each(|i| i.check(schema))?;
            }
            Item::Query {
                body,
                ask,
                only,
                ready,
                ..
            } => {
                if ready.is_none() {
                    let q = match only {
                        Some(names) => schema.query_for(body, ask, &|v| names.contains(v))?,
                        None => schema.query(body, ask)?,
                    };
                    *ready = Some(Ready::new(q));
                }
            }
        }
        Ok(())
    }
}

/// What a change or removal of `atom` needs from its conditions. `row` gives them values.
fn change<'a>(atom: &Atom, row: &'a Atom) -> Around<'a> {
    Around {
        needed: names_in(atom),
        row: Some(row),
        ..Around::default()
    }
}

impl<C: SqlConn> Db<C> {
    /// Read and check a program once, to run it many times with
    /// [`Db::run_prepared`]. It can hold queries, facts and changes, with
    /// `$name` for what differs, but no declarations or rules.
    ///
    /// ```no_run
    /// # fn f<C: sql_traits::conn::SqlConn>(db: &mut mentat_datalog::Db<C>) -> mentat_datalog::Result<()> {
    /// let mut children = db.prepare("?- parent($who, X).")?;
    /// for who in ["ann", "bob"] {
    ///     let found = db.run_prepared(&mut children, &[("who", who.into())])?;
    /// }
    /// # Ok(()) }
    /// ```
    pub fn prepare(&mut self, src: &str) -> Result<Prepared> {
        // In a transaction, so that we know what other connections declared.
        self.atomic(|db| db.checked(src))
    }

    fn checked(&self, src: &str) -> Result<Prepared> {
        let (mut changes, mut queries) = (Vec::new(), Vec::new());
        let all = parse(src)?;
        for (s, _) in all.clone() {
            match s {
                Statement::Relation(_)
                | Statement::Reshape(..)
                | Statement::Rule(_)
                | Statement::Deny(..)
                | Statement::Allow(..)
                | Statement::Store(..) => {
                    return Err(Error::new(
                        "a prepared program can't hold declarations or rules: run those first",
                    ));
                }
                Statement::Query(..) => queries.push(s),
                s => changes.push(s),
            }
        }
        changes.append(&mut queries);
        let mut paths = BTreeMap::new();
        let mut items = self.items(changes, &mut paths)?;
        let schema = self.state.with_paths(paths)?;
        for i in &mut items {
            if let Item::Fact(a) = i {
                let rel = self.holds_facts(a)?;
                if !a.args.iter().any(|a| matches!(a.term, Term::Param(_))) {
                    fact_row(rel, a, &[], &mut BTreeSet::new())?;
                }
            }
            i.check(&schema)?;
        }
        Ok(Prepared {
            src: src.to_string(),
            state: self.state.id,
            warnings: (all.iter())
                .flat_map(|(s, src)| warnings(&schema, &self.state, s, src))
                .collect(),
            schema,
            items,
        })
    }

    /// Run a prepared program, as [`Db::run_with`] would. If the rules or
    /// declarations have changed since, it is checked again first.
    pub fn run_prepared(
        &mut self,
        program: &mut Prepared,
        params: &[(&str, Value)],
    ) -> Result<Vec<Answer>> {
        if !program.items.iter().all(|i| matches!(i, Item::Fact(_))) {
            self.refresh();
        }
        self.retry(|db| {
            db.atomic(|db| {
                if program.state != db.state.id {
                    *program = db.checked(&program.src)?;
                }
                db.execute(&mut program.items, &program.schema, params)
            })
        })
    }

    /// Statements other than declarations and rules, with the rules for paths
    /// that they need.
    pub(crate) fn items(
        &self,
        statements: Vec<Statement>,
        paths: &mut BTreeMap<String, Vec<Rule>>,
    ) -> Result<Vec<Item>> {
        let (rels, things) = (&self.state.schema.rels, &self.state.things);
        let mut out = Vec::new();
        for s in statements {
            out.push(match s {
                Statement::Fact(a) => Item::Fact(a),
                Statement::Remove(gone, body, pos) => {
                    let params = params_in(&body);
                    let p = things.gone(rels, &gone, &body, pos)?;
                    let ((atom, mut body), relies) = (p.it, p.relies);
                    ready(rels, &mut body, &change(&atom, &atom), paths)?;
                    Item::Change {
                        atom,
                        body,
                        params,
                        update: false,
                        checks: Vec::new(),
                        relies,
                        ready: None,
                    }
                }
                Statement::Set(all, body, _) => {
                    let mut params = params_in(&body);
                    for a in &all {
                        let both = [a.place.clone(), a.to.clone()];
                        params.extend(params_in(&both.map(|t| Literal::There(t, a.pos))));
                    }
                    let p = things.set(rels, &all, &body)?;
                    let (w, relies) = (p.it, p.relies);
                    let (atom, mut body) = (w.row, w.body);
                    let row = key_only(rels, &atom);
                    ready(rels, &mut body, &change(&atom, &row), paths)?;
                    let checks = self.checks(w.checks, &w.names, &relies, paths)?;
                    Item::Change {
                        atom,
                        body,
                        params,
                        update: true,
                        checks,
                        relies,
                        ready: None,
                    }
                }
                Statement::Put(at, values, body) => {
                    let row = Atom {
                        args: at.args.iter().chain(&values).cloned().collect(),
                        ..at.clone()
                    };
                    let mut params = params_in(&body);
                    params.extend(params_in(&[Literal::Is(row)]));
                    let p = things.put(rels, &at, &values, &body)?;
                    self.holds_facts(&p.it.row)?;
                    Item::Put(Box::new(self.put(p, params, paths)?))
                }
                Statement::Query(body, ask, _) => {
                    let params = params_in(&body);
                    let p = things.question(rels, &body)?;
                    let ((mut body, shown), relies) = (p.it, p.relies);
                    ready_query(rels, &mut body, paths)?;
                    Item::Query {
                        body,
                        params,
                        ask,
                        only: None,
                        shown,
                        relies,
                        ready: None,
                    }
                }
                _ => continue,
            });
        }
        Ok(out)
    }

    fn checks(
        &self,
        checks: Vec<Check>,
        names: &BTreeSet<String>,
        relies: &BTreeSet<String>,
        paths: &mut BTreeMap<String, Vec<Rule>>,
    ) -> Result<Vec<(Item, String)>> {
        let rels = &self.state.schema.rels;
        let mut out = Vec::new();
        for (mut body, says) in checks {
            ready(rels, &mut body, &needs(names), paths)?; // Without names, the answer is yes or no.
            let ask = Ask {
                limit: (!names.is_empty()).then_some(Term::Const(Value::Int(1))),
                ..Ask::default()
            };
            out.push((ask_for(body, ask, names.clone(), relies.clone()), says));
        }
        Ok(out)
    }

    fn put(
        &self,
        p: Plain<Written>,
        params: BTreeSet<String>,
        paths: &mut BTreeMap<String, Vec<Rule>>,
    ) -> Result<Put> {
        let rels = &self.state.schema.rels;
        let Plain {
            it:
                Written {
                    row,
                    body,
                    checks,
                    names,
                },
            relies,
            ..
        } = p;
        let rel = self.holds_facts(&row)?.clone();
        let mut finds = body.clone();
        let mut types = (row.clone(), body);
        let key = key_only(rels, &row);
        // First, for its errors.
        ready(rels, &mut types.1, &change(&row, &key), paths)?;
        let checks = self.checks(checks, &names, &relies, paths)?;
        let mut one = row.clone();
        let mut cells = Vec::new();
        for (i, c) in rel.cols.iter().enumerate() {
            let same = |a: &&mut Arg| a.column.as_ref() == Some(&c.name);
            let Some(a) = one.args.iter_mut().find(same) else {
                return Err(Error::at(row.pos, format!("give `{}`, too", c.name)));
            };
            let new = Term::Param(format!("{i}"));
            cells.push(match std::mem::replace(&mut a.term, new) {
                Term::Const(v) => Cell::Const(v),
                Term::Param(p) => Cell::Param(p),
                t => {
                    // No program can write such a name.
                    let name = format!("{}.{}", rel.name, c.name);
                    let v = Term::Var(name.clone());
                    finds.push(Literal::Compare(Op::Eq, v, t, a.pos));
                    Cell::Found(name)
                }
            });
        }
        let rows = match finds.is_empty() {
            true => None,
            false => {
                let found = cells.iter().filter_map(|c| match c {
                    Cell::Found(name) => Some(name.clone()),
                    _ => None,
                });
                let found = found.collect();
                ready(rels, &mut finds, &needs(&found), paths)?;
                Some(ask_for(finds, Ask::default(), found, BTreeSet::new()))
            }
        };
        Ok(Put {
            pos: types.0.pos,
            rel,
            cells,
            rows,
            params,
            relies,
            checks,
            types,
            fits: false,
            one: Item::Change {
                atom: one,
                body: Vec::new(),
                params: BTreeSet::new(),
                update: true,
                relies: BTreeSet::new(),
                checks: Vec::new(),
                ready: None,
            },
        })
    }

    /// Whether none of these queries finds anything.
    fn nothing_missing(
        &self,
        checks: &mut [(Item, String)],
        schema: &Arc<Schema>,
        params: &[(&str, Value)],
        used: &mut BTreeSet<String>,
    ) -> Result<()> {
        for (i, says) in checks {
            let Item::Query { ready: Some(r), .. } = i else {
                continue;
            };
            let a = self.query(r, None, schema, params, used)?;
            let Some(first) = a.rows.first() else {
                continue;
            };
            let named = a.columns.iter().zip(first);
            let named: Vec<String> = named.map(|(n, v)| format!("{n} = {v}")).collect();
            return Err(Error::new(match named.is_empty() {
                true => says.clone(),
                false => format!("{says} ({})", named.join(", ")),
            }));
        }
        Ok(())
    }

    /// Add these rows, or put them in the place of those with their keys. All of them are found
    /// before the first one changes.
    fn put_all(
        &self,
        p: &mut Put,
        schema: &Arc<Schema>,
        params: &[(&str, Value)],
        used: &mut BTreeSet<String>,
    ) -> Result<()> {
        let found = match &mut p.rows {
            None => Answer {
                columns: Vec::new(),
                rows: vec![Vec::new()],
            },
            Some(Item::Query { ready: Some(r), .. }) => {
                self.query(r, None, schema, params, used)?
            }
            Some(_) => return Ok(()),
        };
        let place = |c: &String| found.columns.iter().position(|x| x == c);
        let mut rows: BTreeMap<Vec<String>, Vec<Value>> = BTreeMap::new();
        for r in &found.rows {
            let mut row = Vec::new();
            for c in &p.cells {
                row.push(match c {
                    Cell::Const(v) => v.clone(),
                    Cell::Param(name) => param(name, params, used)?,
                    Cell::Found(c) => place(c).map_or(Value::Null, |i| r[i].clone()),
                });
            }
            let row = row_values(&p.rel, row).map_err(|e| e.or_at(p.pos))?;
            let key = p.rel.key.iter().map(|k| format!("{:?}", row[*k])).collect();
            if rows.get(&key).is_some_and(|old| *old != row) {
                let m = format!(
                    "this gives one row of `{}` two different values: make the condition narrower",
                    p.rel.name
                );
                return Err(Error::at(p.pos, m));
            }
            rows.insert(key, row);
        }
        let Item::Change {
            ready: Some(one), ..
        } = &mut p.one
        else {
            return Ok(());
        };
        let names: Vec<String> = (0..p.cells.len()).map(|i| i.to_string()).collect();
        let mut new = Vec::new();
        for row in rows.into_values() {
            let given = names.iter().map(String::as_str).zip(row.iter().cloned());
            let given: Vec<(&str, Value)> = given.collect();
            if self
                .apply(one, schema, &given, &mut BTreeSet::new())?
                .is_none()
            {
                new.push(row);
            }
        }
        self.insert_all(&p.rel, new.into_iter().map(Ok))?;
        Ok(())
    }

    /// Run the items in order, with neighbouring facts together.
    pub(crate) fn execute(
        &self,
        items: &mut [Item],
        schema: &Arc<Schema>,
        params: &[(&str, Value)],
    ) -> Result<Vec<Answer>> {
        let mut used = BTreeSet::new();
        let mut answers = Vec::new();
        let mut facts: Vec<&Atom> = Vec::new();
        for i in items.iter_mut() {
            if !matches!(i, Item::Fact(_)) {
                self.facts(&facts, params, &mut used)?;
                facts.clear();
                i.check(schema)?;
            }
            let relies = match &*i {
                Item::Change { relies, .. } | Item::Query { relies, .. } => Some(relies),
                Item::Put(p) => Some(&p.relies),
                Item::Fact(_) => None,
            };
            if let Some(relies) = relies {
                let at = match &*i {
                    Item::Query { ask, .. } => ask.at.as_ref(),
                    _ => None,
                };
                self.sure(relies, at, params, &mut used)?;
            }
            match i {
                Item::Fact(a) => facts.push(a),
                Item::Change {
                    checks,
                    ready: Some(r),
                    ..
                } => {
                    self.nothing_missing(checks, schema, params, &mut used)?;
                    self.change(r, schema, params, &mut used)?;
                }
                Item::Put(p) => {
                    self.nothing_missing(&mut p.checks, schema, params, &mut used)?;
                    self.put_all(p, schema, params, &mut used)?;
                }
                Item::Query {
                    ask,
                    shown,
                    ready: Some(r),
                    ..
                } => {
                    let at = ask.at.as_ref();
                    let mut a = self.query(r, at, schema, params, &mut used)?;
                    if let Some(shown) = shown {
                        self.whole_rows(&mut a, shown, at, params, &mut used)?;
                    }
                    answers.push(a);
                }
                _ => {}
            }
        }
        self.facts(&facts, params, &mut used)?;
        for i in items.iter() {
            match i {
                Item::Query { params, .. } | Item::Change { params, .. } => {
                    used.extend(params.iter().cloned());
                }
                Item::Put(p) => used.extend(p.params.iter().cloned()),
                Item::Fact(_) => {}
            }
        }
        if let Some((p, _)) = params.iter().find(|(p, _)| !used.contains(*p)) {
            return Err(Error::new(format!("the program has no parameter `${p}`")));
        }
        Ok(answers)
    }

    /// The plan for `rule`, which `make` gives the first time. The indexes and
    /// stored results it needs may have gone since, so we look every time.
    pub(crate) fn planned<T>(
        &self,
        ready: &mut Ready<T>,
        schema: &Arc<Schema>,
        rule: impl Fn(&T) -> &IrRule,
        make: impl Fn(&T, &Arc<Schema>) -> Plan,
    ) -> Result<Arc<Planned>> {
        let slot = &mut ready.plans[usize::from(self.push)];
        let ways = self.ways(self.push);
        let old = |p: &Arc<Planned>| {
            let same = p.ways.probe == ways.probe && Arc::ptr_eq(&p.ways.rows, &ways.rows);
            !p.plan.nots.is_empty() && !same
        };
        if slot.as_ref().is_some_and(old) {
            *slot = None;
        }
        let planned = match slot {
            Some(p) => {
                self.fill_stores(schema, &p.stores)?;
                p
            }
            None => {
                let (schema, stores) = self.with_stores(schema, rule(&ready.it))?;
                let plan = make(&ready.it, &schema);
                slot.insert(Arc::new(Planned {
                    schema,
                    stores,
                    plan,
                    ways,
                }))
            }
        };
        self.add_indexes(&planned.schema, &planned.plan, &[])?;
        Ok(Arc::clone(planned))
    }
}

fn needs<'a>(names: &BTreeSet<String>) -> Around<'a> {
    Around {
        needed: names.clone(),
        ..Around::default()
    }
}

/// A query of our own, with these columns.
fn ask_for(body: Vec<Literal>, ask: Ask, only: BTreeSet<String>, relies: BTreeSet<String>) -> Item {
    Item::Query {
        body,
        params: BTreeSet::new(),
        ask,
        only: Some(only),
        shown: None,
        relies,
        ready: None,
    }
}

fn params_in(body: &[Literal]) -> BTreeSet<String> {
    let mut all = Vec::new();
    body.iter().for_each(|l| params(l, &mut all));
    all.into_iter().cloned().collect()
}
