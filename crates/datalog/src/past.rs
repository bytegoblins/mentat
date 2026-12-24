// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Queries about an earlier state.
//!
//! The rows of a relation after transaction `at` are in two places: those of today
//! that are as old as that, and those in its history that were there then. So a
//! rule with an atom that reads the relation becomes two, one for each place, and
//! `not` becomes two of them. Both use the indexes there are, so a question about a
//! few rows then takes about as long as one about today.
//!
//! That finds every row once or more, which is right for everything but a sum or
//! count. So those read a relation in between, with one row for each choice of rows
//! that they add up: the values of the variables, and the key of each row.
//!
//! To add up all groups that way takes longer than to copy the rows first, and `match`
//! would need to look into two indexes. For relations read by such rules, and in rules
//! that would become too many, a temporary table with all rows of then stands in front
//! of the real one.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::ast::Value;
use crate::check::{Base, IrAtom, IrRule, Rel, Schema, Type, L, T};
use crate::db::past_table;
use crate::search::Search;
use crate::store::types;

/// A rule may become up to two to the power of this.
const MOST: usize = 3;

/// Which rows of a table count.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Then {
    pub at: i64,
    /// It is a history, not the relation itself.
    pub past: bool,
}

impl Then {
    /// The condition, with `at` for the transaction and `of` for the table.
    pub fn sql(&self, of: &str, at: &str) -> String {
        match self.past {
            false => format!("({of}._dl_tx IS NULL OR {of}._dl_tx <= {at})"),
            true => format!(
                "{of}._dl_until > {at} AND ({of}._dl_since IS NULL OR {of}._dl_since <= {at})"
            ),
        }
    }
}

/// The history of a relation as one. A program can't write the name.
pub(crate) fn was(rel: &Rel, at: i64) -> Rel {
    Rel {
        name: past_name(&rel.name),
        table: past_table(&rel.name),
        indexes: Vec::new(),
        then: Some(Then { at, past: true }),
        ..rel.clone()
    }
}

pub(crate) fn past_name(rel: &str) -> String {
    format!("{rel} was")
}

/// The rules that `rule` leads to, by relation.
fn reached<'a>(schema: &'a Schema, rule: &'a IrRule) -> BTreeMap<&'a str, &'a [IrRule]> {
    let mut out = BTreeMap::new();
    let mut open = vec![rule];
    while let Some(r) = open.pop() {
        for l in &r.body {
            let (L::Is(a) | L::Not(a)) = l else { continue };
            if schema.stored(&a.rel).is_some() {
                continue;
            }
            if let Some((name, rules)) = schema.rules.get_key_value(&a.rel) {
                if out.insert(name.as_str(), &rules[..]).is_none() {
                    open.extend(rules);
                }
            }
        }
    }
    out
}

/// Those of the relations in `changed` that need a table of their own. The value
/// is whether rows of its history count.
pub(crate) fn to_copy(
    schema: &Schema,
    rule: &IrRule,
    changed: &BTreeMap<String, bool>,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let rules = reached(schema, rule);
    // Whether all questions about a sum or count are about one group. To add up all
    // of them, it is quicker to read a copy.
    let one_group = |name: &str, sum: &IrRule| {
        let mut all = rules.values().flat_map(|r| r.iter()).chain([rule]);
        all.all(|r| {
            r.body.iter().all(|l| match l {
                L::Is(a) | L::Not(a) if a.rel == name => (0..a.args.len()).any(|i| {
                    let group = sum.aggs.get(i).is_some_and(Option::is_none);
                    group && a.args[i].as_ref().is_some_and(T::fixed)
                }),
                _ => true,
            })
        })
    };
    let named = rules
        .iter()
        .flat_map(|(name, r)| r.iter().map(|r| (*name, r)));
    for (name, r) in named.chain([("", rule)]) {
        let search = |l: &L| matches!(l, L::Is(a) if Search::of(&a.rel).is_some());
        let twice = |l: &&L| matches!(l, L::Is(a) if changed.get(&a.rel) == Some(&true));
        let whole = (!r.aggs.is_empty() && !one_group(name, r))
            || r.body.iter().any(search)
            || r.body.iter().filter(twice).count() > MOST;
        if whole {
            let read = r.body.iter().filter_map(|l| match l {
                L::Is(a) | L::Not(a) => Some(&a.rel),
                L::Cmp(..) => None,
            });
            out.extend(read.filter(|r| changed.contains_key(*r)).cloned());
        }
    }
    out
}

/// The rules that together give what `rule` gave then.
fn split(rule: &IrRule, changed: &BTreeMap<String, bool>) -> Vec<IrRule> {
    let twice = |a: &IrAtom| changed.get(&a.rel) == Some(&true);
    let other = |a: &IrAtom| IrAtom {
        rel: past_name(&a.rel),
        args: a.args.clone(),
    };
    let mut out = vec![IrRule {
        body: Vec::new(),
        ..rule.clone()
    }];
    for l in &rule.body {
        let mut more = Vec::new();
        for r in &mut out {
            match l {
                L::Is(a) if twice(a) => {
                    let mut then = r.clone();
                    then.body.push(L::Is(other(a)));
                    more.push(then);
                }
                L::Not(a) if twice(a) => r.body.push(L::Not(other(a))),
                _ => {}
            }
            r.body.push(l.clone());
        }
        out.append(&mut more);
    }
    out
}

/// For a rule with sums or counts: what they are of, as rules for a relation of its
/// own with these column types, and the rule that adds up its rows. A relation has a
/// row once however many rules find it.
fn summands(
    schema: &Schema,
    rule: &IrRule,
    name: &str,
    changed: &BTreeMap<String, bool>,
) -> (Vec<Type>, Vec<IrRule>, IrRule) {
    let mut rule = rule.clone();
    let (mut vars, mut cols): (Vec<T>, Vec<Type>) = (Vec::new(), Vec::new());
    let mut fresh = 0;
    for l in &mut rule.body {
        let L::Is(a) = l else { continue };
        let types = types(schema, &a.rel);
        let key = schema.rels.get(&a.rel).map(|r| &r.key);
        for (i, t) in a.args.iter_mut().enumerate() {
            // `_` counts each row. A column that can be null is never in the key.
            if t.is_none() && key.is_none_or(|k| k.is_empty() || k.contains(&i)) {
                *t = Some(T::Var(format!("#r{fresh}")));
                fresh += 1;
            }
            if let Some(v @ T::Var(_)) = t {
                if !vars.contains(v) {
                    vars.push(v.clone());
                    cols.push(types[i].clone());
                }
            }
        }
    }
    let of = IrRule {
        head: vars.clone(),
        body: std::mem::take(&mut rule.body),
        aggs: Vec::new(),
    };
    rule.body.push(L::Is(IrAtom {
        rel: name.to_string(),
        args: vars.into_iter().map(Some).collect(),
    }));
    (cols, split(&of, changed), rule)
}

/// The schema and the rule for the state after transaction `at`. `types`: of the
/// rule's head.
pub(crate) fn rewound(
    schema: &Arc<Schema>,
    rule: &IrRule,
    types: &[Base],
    changed: &BTreeMap<String, bool>,
    at: i64,
) -> (Arc<Schema>, IrRule) {
    let mut out = Schema::clone(schema);
    for (name, twice) in changed {
        if let Some(rel) = out.rels.get_mut(name) {
            rel.then = Some(Then { at, past: false });
            let was = was(rel, at);
            if *twice {
                out.rels.insert(was.name.clone(), was);
            }
        }
    }
    for (name, rules) in reached(schema, rule) {
        let mut then = Vec::new();
        for (i, r) in rules.iter().enumerate() {
            let rules = split(r, changed);
            if r.aggs.is_empty() || rules.len() == 1 {
                then.extend(rules);
                continue;
            }
            let of = format!("{name} of {i}");
            let (types, rules, sum) = summands(schema, r, &of, changed);
            out.derived.insert(of.clone(), types);
            out.rules.insert(of, rules);
            then.push(sum);
        }
        out.rules.insert(name.to_string(), then);
    }
    let mut rules = split(rule, changed);
    if rules.len() == 1 {
        return (Arc::new(out), rules.remove(0));
    }
    // One relation for all, so that an order and a limit are for all.
    let name = "as of".to_string();
    let plain = |base: &Base| Type {
        base: *base,
        of: None,
    };
    let mut types: Vec<Type> = types.iter().map(plain).collect();
    let head: Vec<T> = (0..rule.head.len())
        .map(|i| T::Var(format!("A{i}")))
        .collect();
    let mut args: Vec<Option<T>> = head.iter().cloned().map(Some).collect();
    if head.is_empty() {
        // A yes or no.
        types.push(plain(&Base::Int));
        args.push(None);
        for r in &mut rules {
            r.head.push(T::Const(Value::Int(1)));
        }
    }
    out.derived.insert(name.clone(), types);
    out.rules.insert(name.clone(), rules);
    let rule = IrRule {
        head,
        body: vec![L::Is(IrAtom { rel: name, args })],
        aggs: Vec::new(),
    };
    (Arc::new(out), rule)
}
