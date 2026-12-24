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

use crate::ast::{Ask, Atom, Literal, Rule, Statement, Term, Value};
use crate::check::{Change, IrRule, Query, Schema};
use crate::compile::Plan;
use crate::db::{fact_row, Answer, Db};
use crate::error::{Error, Result};
use crate::parse::parse;
use crate::path::expand;

/// A program from [`Db::prepare`], to run with [`Db::run_prepared`].
pub struct Prepared {
    src: String,
    /// The rules and declarations it was checked against.
    state: u64,
    schema: Arc<Schema>,
    items: Vec<Item>,
}

/// A statement other than a declaration or a rule. What we find out about it
/// stays right for as long as those do.
pub(crate) enum Item {
    Fact(Atom),
    Change {
        atom: Atom,
        body: Vec<Literal>,
        update: bool,
        ready: Option<Ready<Change>>,
    },
    Query {
        body: Vec<Literal>,
        ask: Ask,
        ready: Option<Ready<Query>>,
    },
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
                ready,
            } => {
                if ready.is_none() {
                    *ready = Some(Ready::new(schema.change(atom, body, *update)?));
                }
            }
            Item::Query { body, ask, ready } => {
                if ready.is_none() {
                    *ready = Some(Ready::new(schema.query(body, ask)?));
                }
            }
        }
        Ok(())
    }
}

impl<C: SqlConn> Db<C> {
    /// Read and check a program once, to run it many times with
    /// [`Db::run_prepared`]. It can hold queries, facts, `delete` and `update`,
    /// with `$name` for what differs, but no declarations or rules.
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
        for (s, _) in parse(src)? {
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
        let rels = &self.state.schema.rels;
        let mut out = Vec::new();
        for s in statements {
            out.push(match s {
                Statement::Fact(a) => Item::Fact(a),
                Statement::Delete(atom, mut body) => {
                    expand(rels, &mut body, paths)?;
                    Item::Change {
                        atom,
                        body,
                        update: false,
                        ready: None,
                    }
                }
                Statement::Update(atom, mut body) => {
                    expand(rels, &mut body, paths)?;
                    Item::Change {
                        atom,
                        body,
                        update: true,
                        ready: None,
                    }
                }
                Statement::Query(mut body, ask, _) => {
                    expand(rels, &mut body, paths)?;
                    Item::Query {
                        body,
                        ask,
                        ready: None,
                    }
                }
                _ => continue,
            });
        }
        Ok(out)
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
        for i in items {
            if !matches!(i, Item::Fact(_)) {
                self.facts(&facts, params, &mut used)?;
                facts.clear();
                i.check(schema)?;
            }
            match i {
                Item::Fact(a) => facts.push(a),
                Item::Change { ready: Some(r), .. } => {
                    self.change(r, schema, params, &mut used)?;
                }
                Item::Query {
                    ask,
                    ready: Some(r),
                    ..
                } => answers.push(self.query(r, ask.at.as_ref(), schema, params, &mut used)?),
                _ => {}
            }
        }
        self.facts(&facts, params, &mut used)?;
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
                }))
            }
        };
        self.add_indexes(&planned.schema, &planned.plan, &[])?;
        Ok(Arc::clone(planned))
    }
}
