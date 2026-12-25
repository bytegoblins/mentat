// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! What is allowed, but probably not what was meant. Looks only at the program as it was
//! written, never at the rows, and changes nothing.
//!
//! It says that something is never true only if that is certain. What it can't see is listed in
//! `docs/plans/datalog-language-overhaul.md`.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::ast::{
    Agg, Arg, Arith, Atom, Literal, Merge, Op, Relation, Rule, Statement, Term, Value,
};
use crate::check::{all_name, Base, Schema, MATCH};
use crate::db::State;
use crate::declared::constraints;
use crate::error::Pos;
use crate::nest::{names_in, names_of, shown, vars};
use crate::things::{readable, show};

type Names = BTreeSet<String>;

/// A note about a program that works, but may not do what was meant.
#[derive(Clone, Debug, PartialEq)]
pub struct Warning {
    pub message: String,
    /// The place in the program that was given. Nothing for a rule or constraint from before.
    pub pos: Option<Pos>,
    /// The statement.
    pub source: String,
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self.pos {
            Some(p) => write!(f, "{} (line {}, column {})", self.message, p.line, p.col),
            None => write!(f, "{}, in: {}", self.message, self.source.trim()),
        }
    }
}

/// All there is to say about `s`, which has been accepted.
pub(crate) fn warnings(
    schema: &Schema,
    state: &State,
    s_was: &Statement,
    source: &str,
) -> Vec<Warning> {
    let (s, notes) = state.things.plain(&schema.rels, s_was);
    let s = &s;
    let mut look = Look {
        schema,
        times: BTreeMap::new(),
        deny: matches!(s, Statement::Deny(..)),
        asks: matches!(s, Statement::Query(..)),
        found: notes,
    };
    look.statement(s, &state.plain);
    look.found.sort_by_key(|(p, _)| (p.line, p.col));
    look.found.dedup();
    let warning = |(pos, message): (Pos, String)| Warning {
        message: readable(&message),
        pos: Some(pos),
        source: source.to_string(),
    };
    look.found.into_iter().map(warning).collect()
}

struct Look<'a> {
    schema: &'a Schema,
    /// How often each name stands in the statement.
    times: BTreeMap<String, usize>,
    deny: bool,
    asks: bool,
    found: Vec<(Pos, String)>,
}

/// What stands around some conditions.
#[derive(Clone)]
struct Outside<'a> {
    /// Names that something else uses, such as the head.
    used: Names,
    /// Conditions that hold as well.
    also: Vec<&'a Literal>,
    /// In brackets, even if nothing stands beside them.
    deep: bool,
}

impl Look<'_> {
    fn statement(&mut self, s: &Statement, rules: &[Rule]) {
        let (head, body) = match s {
            Statement::Rule(r) => (Some(&r.head), &r.body),
            Statement::Query(body, ..) | Statement::Deny(body, _) => (None, body),
            Statement::Delete(a, body) | Statement::Update(a, body) => (Some(a), body),
            Statement::Relation(d) | Statement::Reshape(d, _) => return self.always(d),
            _ => return,
        };
        let terms = head.iter().flat_map(|a| &a.args);
        terms.for_each(|a| count(&a.term, &mut self.times));
        body.iter().for_each(|l| count_all(l, &mut self.times));

        let mut out = Outside {
            used: head.map(names_in).unwrap_or_default(),
            also: Vec::new(),
            deep: false,
        };
        if self.asks {
            out.used = shown(body);
        }
        let row = match s {
            Statement::Delete(a, _) | Statement::Update(a, _) => Some(Literal::Is(a.clone())),
            _ => None,
        };
        if let Some(Literal::Is(a)) = &row {
            self.any(a, false);
        }
        out.also.extend(&row);
        if let Statement::Rule(r) = s {
            self.endless(r, rules);
            if self.multiplies(r) {
                // Said once is enough.
                let parts = r.body.iter().flat_map(Literal::atoms);
                out.used.extend(parts.flat_map(names_in));
            } else {
                self.repeats(r);
            }
        }
        self.wants_a_value(body);
        self.level(body, &out);
    }

    /// A condition in braces that no row can break.
    fn always(&mut self, d: &Relation) {
        let Some(rel) = self.schema.rels.get(&d.name) else {
            return;
        };
        for c in &d.checks {
            let one = Relation {
                checks: vec![c.clone()],
                unique: Vec::new(),
                checked: Some(false),
                ..d.clone()
            };
            if constraints(&one, rel).is_ok_and(|all| all.is_empty()) {
                let m = "this is true for every row, so it never refuses anything";
                self.found.push((c.pos, m.to_string()));
            }
        }
    }

    /// Conditions next to each other, and those in their brackets.
    fn level(&mut self, all: &[Literal], out: &Outside) {
        self.parts(all, out);
        if self.never(all, out) {
            return;
        }
        for (i, l) in all.iter().enumerate() {
            let inside: Vec<&Vec<Literal>> = match l {
                Literal::Is(a) => {
                    self.any(a, false);
                    self.skips(a, !out.deep);
                    continue;
                }
                Literal::Not(a) => {
                    self.any(a, true);
                    continue;
                }
                Literal::Compare(..) | Literal::Kind(..) | Literal::There(..) => continue,
                Literal::Without(inside, _) => vec![inside],
                Literal::Or(sides, _) => sides.iter().collect(),
                Literal::Group(_, g) => vec![&g.inside],
                Literal::Top(t) => {
                    let mut around = out.clone();
                    vars(&t.by, &mut around.used);
                    self.level(&t.inside, &around);
                    continue;
                }
            };
            let mut around = out.clone();
            around.deep = true;
            for (_, l) in all.iter().enumerate().filter(|(j, _)| *j != i) {
                around.used.extend(names_of(l));
                around.also.push(l);
            }
            if let Literal::Group(_, g) = l {
                // Each pair is counted, or whatever it is.
                g.what.iter().for_each(|t| vars(t, &mut around.used));
            }
            inside.into_iter().for_each(|all| self.level(all, &around));
        }
    }

    /// The column that argument `i` is about, if the relation has a declaration.
    fn column(&self, a: &Atom, i: usize) -> Option<&crate::check::Col> {
        let rel = self.schema.rels.get(&a.name)?;
        match &a.args.get(i)?.column {
            Some(name) => rel.cols.iter().find(|c| c.name == *name),
            None => rel.cols.get(i),
        }
    }

    /// The columns that may be empty and whose argument is like that.
    fn empty(&self, a: &Atom, like: impl Fn(&Arg) -> bool) -> Vec<(Pos, String)> {
        let args = a.args.iter().enumerate();
        let args = args.filter(|(_, arg)| like(arg));
        let args = args.filter_map(|(i, arg)| Some((arg.pos, self.column(a, i)?)));
        let args = args.filter(|(_, c)| c.nullable);
        args.map(|(p, c)| (p, c.name.clone())).collect()
    }

    /// `pay: _`, where leaving it out says the same.
    fn any(&mut self, a: &Atom, not: bool) {
        for (pos, c) in self.empty(a, |arg| arg.column.is_some() && arg.term == Term::Any) {
            let one = named(&c);
            let how = match not {
                true => format!("write `not ({}(…, {c}: {one}))`", a.name),
                false => format!("write `{c}: {one}`"),
            };
            let m = format!(
                "`{c}: _` is also true for rows without a `{c}`: leave it out if that is meant, \
                 and to ask for one, {how}"
            );
            self.found.push((pos, m));
        }
    }

    /// A name that stands only here, but leaves out rows without a value. By name, in a rule or
    /// question, it was asked for. A constraint has names just to show them.
    fn skips(&mut self, a: &Atom, top: bool) {
        let alone = |arg: &Arg| match &arg.term {
            Term::Var(v) => {
                let written = arg.column.is_none() || (self.deny && top);
                written && !v.starts_with('_') && self.times.get(v) == Some(&1)
            }
            _ => false,
        };
        let cols = self.empty(a, alone);
        let Some((pos, _)) = cols.first() else {
            return;
        };
        let names: Vec<String> = cols.iter().map(|(_, c)| format!("`{c}`")).collect();
        let (rows, names) = (
            format!("rows of `{}` without a", a.name),
            names.join(" or "),
        );
        let m = match self.asks && top {
            true => {
                format!("{rows} {names} aren't in this answer: `null` in its place finds those")
            }
            false => format!(
                "{rows} {names} don't count here: write `_` in its place if they should, and \
                 start the name with `_` if not"
            ),
        };
        self.found.push((*pos, m));
    }

    /// `:- emp(pay: null).` and `pay: int?`.
    fn wants_a_value(&mut self, body: &[Literal]) {
        let [Literal::Is(a)] = body else { return };
        let fixed = |arg: &Arg| !matches!(arg.term, Term::Var(_) | Term::Any);
        if !self.deny || a.args.iter().filter(|a| fixed(a)).count() != 1 {
            return;
        }
        for (pos, c) in self.empty(a, |arg| arg.term == Term::Const(Value::Null)) {
            let m = format!(
                "`{c}` may be empty by its declaration, but not by this constraint. That is right \
                 if it is empty only until the transaction ends"
            );
            self.found.push((pos, m));
        }
    }

    // What can never be true.

    fn counts(&self, a: &Atom, i: usize) -> bool {
        let rule = self.schema.rules.get(&a.name).and_then(|r| r.first());
        let agg = rule.and_then(|r| r.aggs.get(i).copied().flatten());
        a.path.is_none() && matches!(agg, Some(Agg::Count | Agg::Distinct))
    }

    /// Whether it said that `all` can't be true together.
    fn never(&mut self, all: &[Literal], out: &Outside) -> bool {
        for l in all {
            let (Literal::Is(a) | Literal::Not(a)) = l else {
                continue;
            };
            for (i, arg) in a.args.iter().enumerate() {
                let zero = matches!(arg.term, Term::Const(Value::Int(n)) if n < 1);
                if zero && self.counts(a, i) {
                    self.found.push((arg.pos, no_zero(&a.name)));
                    return true;
                }
            }
        }
        // Each condition that is only about one name and fixed values.
        let mut about: BTreeMap<String, Vec<&Literal>> = BTreeMap::new();
        for l in all.iter().filter(|l| fixed(l)) {
            if let Some(n) = only(l) {
                about.entry(n).or_default().push(l);
            }
        }
        for (name, own) in about {
            let more = out.also.iter().copied();
            let more = more.filter(|l| fixed(l) && only(l).as_ref() == Some(&name));
            let conditions: Vec<&Literal> = own.iter().copied().chain(more).collect();
            let atoms = all.iter().chain(out.also.iter().copied());
            let Some((base, counted)) = self.kind(&name, atoms) else {
                continue;
            };
            let Some(tries) = tries(base, &conditions) else {
                continue;
            };
            let holds = |v: &&Value| conditions.iter().all(|l| holds(l, v));
            let mut good = tries.iter().filter(holds).peekable();
            let any = good.peek().is_some();
            let pos = own.last().map(|l| place(l)).unwrap_or_default();
            let m = match counted {
                Some(rel) if any => {
                    if good.any(|v| matches!(v, Value::Int(n) if *n >= 1)) {
                        continue;
                    }
                    no_zero(&rel)
                }
                _ if any => continue,
                _ => {
                    let what = match (self.deny, out.deep) {
                        (true, false) => "so this constraint never refuses anything",
                        (false, false) => "so there is never a match",
                        (_, true) => "so what is in these brackets is never true",
                    };
                    format!("no value of `{name}` fits all of these conditions, {what}")
                }
            };
            self.found.push((pos, m));
            return true;
        }
        false
    }

    /// What values `name` has, and the relation it comes from if that counts.
    fn kind<'b>(
        &self,
        name: &str,
        all: impl Iterator<Item = &'b Literal>,
    ) -> Option<(Base, Option<String>)> {
        let mut base = None;
        for l in all {
            let Literal::Is(a) = l else { continue };
            for (i, arg) in a.args.iter().enumerate() {
                if !matches!(&arg.term, Term::Var(v) if v == name) {
                    continue;
                }
                if self.counts(a, i) {
                    return Some((Base::Int, Some(a.name.clone())));
                }
                match self.column(a, i) {
                    // It may call different texts equal.
                    Some(c) if c.loose => return None,
                    Some(c) => base = Some(c.ty.base),
                    None => {
                        let types = self.schema.derived.get(&a.name);
                        base = base.or(types.and_then(|t| t.get(i)).map(|t| t.base));
                    }
                }
            }
        }
        base.map(|b| (b, None))
    }

    // Parts that share nothing.

    /// Whether an atom has at most one row.
    fn is_one(&self, a: &Atom) -> bool {
        let Some(rel) = self.schema.rels.get(&a.name) else {
            return false;
        };
        let given = |k: &usize| {
            let mut args = a.args.iter().enumerate();
            args.any(|(i, arg)| {
                let here = match &arg.column {
                    Some(n) => *n == rel.cols[*k].name,
                    None => i == *k,
                };
                here && matches!(arg.term, Term::Const(_) | Term::Param(_))
            })
        };
        a.path.is_none() && !rel.key.is_empty() && rel.key.iter().all(given)
    }

    /// The relations in each part of `all` that shares no name with the others, and its names.
    fn split<'b>(&self, all: &'b [Literal]) -> Vec<(Vec<&'b Atom>, Names)> {
        let mut parts: Vec<(Vec<&Atom>, Names)> = Vec::new();
        for l in all {
            let atom = match l {
                Literal::Is(a) => Some(a),
                _ => None,
            };
            let mut new = (atom.into_iter().collect::<Vec<_>>(), names_of(l));
            let (linked, rest) = parts.into_iter().partition(|p| !p.1.is_disjoint(&new.1));
            parts = rest;
            for p in linked {
                let p: (Vec<&Atom>, Names) = p;
                new.0.splice(0..0, p.0);
                new.1.extend(p.1);
            }
            parts.push(new);
        }
        parts.retain(|p| !p.0.iter().all(|a| self.is_one(a)));
        parts.sort_by_key(|p| p.0.first().map(|a| (a.pos.line, a.pos.col)));
        parts
    }

    fn parts(&mut self, all: &[Literal], out: &Outside) {
        let parts = self.split(all);
        let (tied, mut loose): (Vec<_>, Vec<_>) =
            parts.into_iter().partition(|p| !p.1.is_disjoint(&out.used));
        if tied.is_empty() && out.also.is_empty() && !loose.is_empty() {
            // The others have nothing to do with this one.
            loose.remove(0);
        }
        for (atoms, names) in loose {
            let Some((name, first)) = names
                .iter()
                .find(|n| !n.starts_with('_'))
                .zip(atoms.first())
            else {
                continue;
            };
            let m = format!(
                "nothing connects `{}` with the rest, so it only asks whether there is any such \
                 row. If that is meant, let its names start with `_`, as in `_{name}`",
                first.name
            );
            self.found.push((first.pos, m));
        }
    }

    /// Whether it said that a sum or count takes rows several times.
    fn multiplies(&mut self, r: &Rule) -> bool {
        let mut group = Names::new();
        let mut sums: Vec<Option<Names>> = Vec::new();
        for a in &r.head.args {
            let mut of = Names::new();
            vars(&a.term, &mut of);
            match a.agg {
                None => group.extend(of),
                Some(Agg::Count) => sums.push(None),
                Some(Agg::Sum | Agg::Avg) => sums.push(Some(of)),
                Some(Agg::Distinct | Agg::Min | Agg::Max | Agg::Nth(_)) => {}
            }
        }
        // One row for each group.
        let once = |arg: &Arg| match &arg.term {
            Term::Var(v) => group.contains(v),
            Term::Const(_) => true,
            _ => false,
        };
        let mut parts = self.split(&r.body);
        parts.retain(|p| {
            !p.0.iter()
                .all(|a| self.has_all(a) && a.args.iter().all(once))
        });
        let other = sums.iter().find_map(|of| match of {
            None => parts.get(1),
            Some(of) => parts.iter().find(|p| p.1.is_disjoint(of)),
        });
        let Some(first) = other.and_then(|p| p.0.first()) else {
            return false;
        };
        let m = format!(
            "nothing connects `{}` with the rest, so each match counts again for each of its rows",
            first.name
        );
        self.found.push((first.pos, m));
        true
    }

    /// A sum over a join: a value is there once for each match, so one person with two phones is
    /// paid twice.
    fn repeats(&mut self, r: &Rule) {
        let mut group = Names::new();
        for a in r.head.args.iter().filter(|a| a.agg.is_none()) {
            vars(&a.term, &mut group);
        }
        let atoms = r.body.iter().filter_map(|l| match l {
            Literal::Is(a) if a.name != MATCH => Some(a),
            _ => None,
        });
        let atoms: Vec<&Atom> = atoms.collect();
        let given: Vec<(&String, Names)> = (r.body.iter())
            .flat_map(|l| match l {
                Literal::Compare(Op::Eq, a, b, _) => vec![(a, b), (b, a)],
                _ => Vec::new(),
            })
            .filter_map(|(x, e)| match x {
                Term::Var(x) => {
                    let mut from = Names::new();
                    vars(e, &mut from);
                    Some((x, from))
                }
                _ => None,
            })
            .collect();
        for arg in &r.head.args {
            let Some(agg @ (Agg::Sum | Agg::Avg)) = arg.agg else {
                continue;
            };
            let mut of = Names::new();
            vars(&arg.term, &mut of);
            of.retain(|x| !group.contains(x));
            // What `X = Y * 2` makes comes from the row that gives Y.
            loop {
                let had = of.len();
                for (x, from) in &given {
                    let direct = atoms.iter().any(|a| names_in(a).contains(*x));
                    if of.contains(*x) && !direct {
                        of.extend(from.iter().cloned());
                    }
                }
                if of.len() == had {
                    break;
                }
            }
            // With one row for each of these, is there one for the others?
            let mut known = group.clone();
            let (from, mut others): (Vec<&Atom>, Vec<&Atom>) =
                atoms.iter().partition(|a| !names_in(a).is_disjoint(&of));
            if from.is_empty() {
                continue;
            }
            known.extend(from.iter().flat_map(|a| names_in(a)));
            loop {
                let had = (known.len(), others.len());
                for (x, from) in &given {
                    if from.is_subset(&known) {
                        known.insert((*x).clone());
                    }
                }
                others.retain(|a| {
                    let one = self.one_row(a, &known);
                    if one {
                        known.extend(names_in(a));
                    }
                    !one
                });
                if (known.len(), others.len()) == had {
                    break;
                }
            }
            let Some(first) = others.first() else {
                continue;
            };
            let (agg, of) = (agg.name(), show(&arg.term));
            let m = format!(
                "each value counts again for each row of `{}` that fits. To take it once, say what \
                 it is for, as in `{agg}({of}, E | …)`",
                first.name
            );
            self.found.push((first.pos, m));
        }
    }

    /// Whether at most one row fits if these names have a value.
    fn one_row(&self, a: &Atom, known: &Names) -> bool {
        let fixed = |arg: &Arg| match &arg.term {
            Term::Var(v) => known.contains(v),
            Term::Const(_) | Term::Param(_) => true,
            _ => false,
        };
        if self.has_all(a) && a.args.iter().all(fixed) {
            return true;
        }
        let rel = self.schema.rels.get(&a.name);
        let mut key: Vec<usize> = rel.map(|r| r.key.clone()).unwrap_or_default();
        // A sum has one value for each group.
        if let (true, Some([rule])) = (
            key.is_empty(),
            self.schema.rules.get(&a.name).map(|r| &r[..]),
        ) {
            let groups = rule.aggs.iter().enumerate().filter(|(_, g)| g.is_none());
            key = groups.map(|(i, _)| i).collect();
            if rule.aggs.iter().all(Option::is_none) {
                return false;
            }
        } else if key.is_empty() {
            return false;
        }
        let place = |i: usize| {
            a.args
                .iter()
                .enumerate()
                .find(|(n, arg)| match &arg.column {
                    Some(c) => rel.is_some_and(|r| r.cols[i].name == *c),
                    None => *n == i,
                })
        };
        key.into_iter()
            .all(|i| place(i).is_some_and(|(_, arg)| fixed(arg)))
    }

    /// Whether no column is left out.
    fn has_all(&self, a: &Atom) -> bool {
        let rel = self.schema.rels.get(&a.name);
        rel.is_none_or(|r| r.cols.len() == a.args.len())
    }

    // Recursion.

    /// New values in each round, and nothing that ends it.
    fn endless(&mut self, r: &Rule, rules: &[Rule]) {
        let groups = &self.schema.groups;
        let name = &r.head.name;
        let Some(group) = groups.get(name).or_else(|| groups.get(&all_name(name))) else {
            return;
        };
        let inside = |n: &str| group.iter().any(|g| *g == n || *g == all_name(n));
        let merged = self.schema.rels.get(name).and_then(|rel| rel.merge);
        for (i, arg) in r.head.args.iter().enumerate() {
            let column = match &arg.column {
                Some(n) => {
                    let rel = self.schema.rels.get(name);
                    rel.and_then(|rel| rel.cols.iter().position(|c| c.name == *n))
                }
                None => Some(i),
            };
            // `check` makes sure that only better ones come after.
            if merged.is_some_and(|(m, _): (usize, Merge)| Some(m) == column) {
                continue;
            }
            let Some(way) = grows(r, &arg.term, &inside) else {
                continue;
            };
            let others = rules.iter().filter(|o| *o != r && inside(&o.head.name));
            if others.into_iter().any(|o| limits(o, &inside)) {
                continue;
            }
            let limit = match way {
                Way::Up => ", such as `… < 100`",
                Way::Down => ", such as `… > 0`",
                Way::Any => "",
            };
            let m = format!(
                "this may never end: each round can calculate new values for `{name}`. Put a \
                 limit in this rule{limit}. One in a question comes too late"
            );
            self.found.push((arg.pos, m));
            return;
        }
    }
}

/// How a calculated value moves in each round.
#[derive(Clone, Copy, PartialEq)]
enum Way {
    Up,
    Down,
    Any,
}

/// Whether `t`, from the head of `r`, is calculated from a value of the recursion, without end.
fn grows(r: &Rule, t: &Term, inside: &dyn Fn(&str) -> bool) -> Option<Way> {
    let mut results = Names::new();
    // `Y = X + 1` and `p(Y)`.
    let mut t = t;
    while let Term::Var(v) = t {
        if !results.insert(v.clone()) {
            return None;
        }
        t = r.body.iter().find_map(|l| match l {
            Literal::Compare(Op::Eq, Term::Var(x), t, _) if x == v => Some(t),
            Literal::Compare(Op::Eq, t, Term::Var(x), _) if x == v => Some(t),
            _ => None,
        })?;
    }
    let mut from = Names::new();
    vars(t, &mut from);
    let (mut again, mut fixed) = (Names::new(), Names::new());
    for l in &r.body {
        if let Literal::Is(a) = l {
            match inside(&a.name) {
                true => again.extend(names_in(a)),
                false => fixed.extend(names_in(a)),
            }
        }
    }
    let moving: Names = from.intersection(&again).cloned().collect();
    let way = way(t, &moving)?;
    // One of finitely many.
    if !results.is_disjoint(&fixed) || moving.is_subset(&fixed) {
        return None;
    }
    let watched: Names = results.union(&moving).cloned().collect();
    let stops = |l: &Literal| match l {
        Literal::Is(_) => false,
        // Another name for the same, or an end that isn't so simple.
        Literal::Compare(op, a, b, _) => match (own(a, &watched), own(b, &watched)) {
            (false, false) => false,
            (true, true) => *op != Op::Eq,
            (left, _) => {
                let up = matches!(op, Op::Lt | Op::Le) == left;
                match op {
                    Op::Eq => defines(a, b, &results).is_none(),
                    Op::Ne => true,
                    _ if !simple(if left { a } else { b }) => true,
                    _ => way == Way::Any || up == (way == Way::Up),
                }
            }
        },
        _ => !names_of(l).is_disjoint(&watched),
    };
    match r.body.iter().any(stops) {
        true => None,
        false => Some(way),
    }
}

fn own(t: &Term, watched: &Names) -> bool {
    let mut of = Names::new();
    vars(t, &mut of);
    !of.is_disjoint(watched)
}

/// `Y = …`, which only gives Y its value.
fn defines<'a>(a: &'a Term, b: &'a Term, results: &Names) -> Option<&'a String> {
    [a, b].into_iter().find_map(|t| match t {
        Term::Var(v) if results.contains(v) => Some(v),
        _ => None,
    })
}

/// A name, or one with something added.
fn simple(t: &Term) -> bool {
    match t {
        Term::Var(_) => true,
        Term::Calc(Arith::Add, a, b) => match (&**a, &**b) {
            (Term::Const(_), t) | (t, Term::Const(_)) => simple(t),
            _ => false,
        },
        Term::Calc(Arith::Sub, a, b) => matches!(**b, Term::Const(_)) && simple(a),
        _ => false,
    }
}

/// Where `t` goes, if there is no end to it.
fn way(t: &Term, moving: &Names) -> Option<Way> {
    let Term::Calc(op, a, b) = t else { return None };
    if !own(t, moving) {
        return None;
    }
    let sign = |t: &Term| match t {
        Term::Const(Value::Int(n)) => Some(n.cmp(&0)),
        Term::Const(Value::Real(n)) => n.partial_cmp(&0.0),
        _ => None,
    };
    let to = |o: Ordering| match o {
        Ordering::Greater => Some(Way::Up),
        Ordering::Less => Some(Way::Down),
        // The same again.
        Ordering::Equal => way_of(a, b, moving),
    };
    match (op, sign(a), sign(b)) {
        (Arith::Add, Some(s), _) | (Arith::Add, _, Some(s)) if simple(t) => to(s),
        (Arith::Sub, _, Some(s)) if simple(t) => to(s.reverse()),
        // Back and forth between two values.
        (Arith::Sub, Some(_), None) if matches!(**b, Term::Var(_)) => None,
        (Arith::Mul, _, _) if [a, b].iter().any(|t| is_unit(t)) => way_of(a, b, moving),
        // Towards 0, if nothing is added.
        (Arith::Div, _, Some(_)) if shrinks(b) => way_of(a, b, moving),
        _ => Some(Way::Any),
    }
}

fn way_of(a: &Term, b: &Term, moving: &Names) -> Option<Way> {
    way(a, moving).or_else(|| way(b, moving))
}

fn is_unit(t: &Term) -> bool {
    match t {
        Term::Const(Value::Int(n)) => (-1..=1).contains(n),
        Term::Const(Value::Real(n)) => [-1.0, 0.0, 1.0].contains(n),
        _ => false,
    }
}

fn shrinks(t: &Term) -> bool {
    match t {
        Term::Const(Value::Int(n)) => *n != 0,
        Term::Const(Value::Real(n)) => n.abs() >= 1.0,
        _ => false,
    }
}

/// Whether another rule of the recursion compares its values. Where that ends isn't so simple.
fn limits(r: &Rule, inside: &dyn Fn(&str) -> bool) -> bool {
    let atoms = r.body.iter().filter_map(|l| match l {
        Literal::Is(a) if inside(&a.name) => Some(names_in(a)),
        _ => None,
    });
    let again: Names = atoms.flatten().collect();
    r.body.iter().any(|l| match l {
        Literal::Is(_) | Literal::Not(_) | Literal::Compare(Op::Eq, ..) => false,
        l => !names_of(l).is_disjoint(&again),
    })
}

fn no_zero(rel: &str) -> String {
    format!(
        "`{rel}` has no row where there is nothing to count, not a 0, so this is never true. To \
         ask for what has none, put the conditions that `{rel}` counts in `not (…)`"
    )
}

/// `P` for `pay`.
fn named(column: &str) -> String {
    let first = column.chars().next().filter(char::is_ascii_alphabetic);
    format!("_{}", first.unwrap_or('v').to_ascii_uppercase())
}

fn place(l: &Literal) -> Pos {
    match l {
        Literal::Is(a) | Literal::Not(a) => a.pos,
        Literal::Compare(.., pos)
        | Literal::Without(_, pos)
        | Literal::Or(_, pos)
        | Literal::Kind(.., pos)
        | Literal::There(_, pos) => *pos,
        Literal::Group(_, g) => g.pos,
        Literal::Top(t) => t.pos,
    }
}

fn count(t: &Term, times: &mut BTreeMap<String, usize>) {
    match t {
        Term::Var(v) => *times.entry(v.clone()).or_default() += 1,
        Term::Calc(_, a, b) => {
            count(a, times);
            count(b, times);
        }
        Term::Call(_, args) => args.iter().for_each(|t| count(t, times)),
        // `things.rs` has replaced these, also below.
        Term::At(_) | Term::Dot(..) | Term::Of(_) => {}
        Term::Any | Term::Const(_) | Term::Param(_) => {}
    }
}

fn count_all(l: &Literal, times: &mut BTreeMap<String, usize>) {
    match l {
        Literal::Is(a) | Literal::Not(a) => a.args.iter().for_each(|a| count(&a.term, times)),
        Literal::Compare(_, a, b, _) => {
            count(a, times);
            count(b, times);
        }
        Literal::Kind(..) | Literal::There(..) => {}
        Literal::Without(inside, _) => inside.iter().for_each(|l| count_all(l, times)),
        Literal::Or(sides, _) => sides.iter().flatten().for_each(|l| count_all(l, times)),
        Literal::Group(n, g) => {
            count(&Term::Var(n.clone()), times);
            g.inside.iter().for_each(|l| count_all(l, times));
            g.what.iter().for_each(|t| count(t, times));
        }
        Literal::Top(t) => {
            t.inside.iter().for_each(|l| count_all(l, times));
            count(&t.by, times);
        }
    }
}

// Conditions on one name.

/// Whether each comparison in there is between a name and a fixed value.
fn fixed(l: &Literal) -> bool {
    match l {
        Literal::Compare(_, a, b, _) => matches!(
            (a, b),
            (Term::Var(_), Term::Const(_)) | (Term::Const(_), Term::Var(_))
        ),
        Literal::Is(_) | Literal::Not(_) | Literal::Kind(..) | Literal::There(..) => false,
        Literal::Group(..) | Literal::Top(_) => false,
        Literal::Without(inside, _) => inside.iter().all(fixed),
        Literal::Or(sides, _) => sides.iter().flatten().all(fixed),
    }
}

fn only(l: &Literal) -> Option<String> {
    let mut names = names_of(l);
    let one = names.pop_first()?;
    names.is_empty().then_some(one)
}

fn holds(l: &Literal, v: &Value) -> bool {
    match l {
        Literal::Compare(op, a, b, _) => {
            let of = |t: &Term| match t {
                Term::Const(c) => Base::of(v).and_then(|b| b.coerce(c.clone())),
                _ => Some(v.clone()),
            };
            let order = of(a).zip(of(b)).and_then(|(a, b)| order(&a, &b));
            order.is_some_and(|o| match op {
                Op::Eq => o.is_eq(),
                Op::Ne => o.is_ne(),
                Op::Lt => o.is_lt(),
                Op::Le => o.is_le(),
                Op::Gt => o.is_gt(),
                Op::Ge => o.is_ge(),
            })
        }
        Literal::Is(_) | Literal::Not(_) | Literal::Kind(..) | Literal::There(..) => true,
        Literal::Group(..) | Literal::Top(_) => true,
        Literal::Without(inside, _) => !inside.iter().all(|l| holds(l, v)),
        Literal::Or(sides, _) => sides.iter().any(|s| s.iter().all(|l| holds(l, v))),
    }
}

fn order(a: &Value, b: &Value) -> Option<Ordering> {
    match (a, b) {
        (Value::Int(a), Value::Int(b))
        | (Value::Date(a), Value::Date(b))
        | (Value::Time(a), Value::Time(b)) => Some(a.cmp(b)),
        (Value::Real(a), Value::Real(b)) => a.partial_cmp(b),
        (Value::Text(a), Value::Text(b)) => Some(a.as_bytes().cmp(b.as_bytes())),
        (Value::Bool(a), Value::Bool(b)) => Some(a.cmp(b)),
        _ => None,
    }
}

/// Values of which one fits all conditions if any value does. Nothing if we don't know them.
fn tries(base: Base, all: &[&Literal]) -> Option<Vec<Value>> {
    let mut fixed = Vec::new();
    for l in all {
        constants(l, &mut |c| fixed.push(base.coerce(c.clone())));
    }
    let fixed: Vec<Value> = fixed.into_iter().collect::<Option<_>>()?;
    let mut out = Vec::new();
    for c in &fixed {
        let near = |n: i64, make: fn(i64) -> Value| {
            [n.checked_sub(1), Some(n), n.checked_add(1)]
                .into_iter()
                .flatten()
                .map(make)
                .collect::<Vec<_>>()
        };
        match c {
            Value::Int(n) => out.extend(near(*n, Value::Int)),
            Value::Date(n) => out.extend(near(*n, Value::Date)),
            Value::Time(n) => out.extend(near(*n, Value::Time)),
            Value::Real(n) if n.is_finite() => {
                out.extend([n.next_down(), *n, n.next_up()].map(Value::Real));
            }
            // The first text of all, and the next one after each.
            Value::Text(t) => {
                out.extend([String::new(), t.clone(), format!("{t}\0")].map(Value::Text));
            }
            Value::Bool(_) => out.extend([true, false].map(Value::Bool)),
            _ => return None,
        }
    }
    Some(out)
}

fn constants<'a>(l: &'a Literal, f: &mut dyn FnMut(&'a Value)) {
    match l {
        Literal::Compare(_, a, b, _) => {
            for t in [a, b] {
                if let Term::Const(c) = t {
                    f(c);
                }
            }
        }
        Literal::Is(_) | Literal::Not(_) | Literal::Kind(..) | Literal::There(..) => {}
        Literal::Group(..) | Literal::Top(_) => {}
        Literal::Without(inside, _) => inside.iter().for_each(|l| constants(l, f)),
        Literal::Or(sides, _) => sides.iter().flatten().for_each(|l| constants(l, f)),
    }
}
