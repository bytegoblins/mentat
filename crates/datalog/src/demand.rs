// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Recursion that starts from what the caller knows.
//!
//! A value that every recursive call passes on is simply filled in, which
//! `compile` does. This is for the others. In
//!
//! ```prolog
//! right(A, B) :- edge(A, B).
//! right(A, C) :- edge(A, B), right(B, C).
//! ?- right(1, C).
//! ```
//!
//! the first column changes with every step. But the steps can be taken from
//! 1, remembering where they started, and the rule that ends the recursion
//! then runs once for each value reached:
//!
//! ```prolog
//! go(1, 1).
//! go(S, B) :- go(S, A), edge(A, B).
//! right'(S, C) :- go(S, A), edge(A, C).
//! ```
//!
//! That needs rules where every other column is passed on untouched (or
//! belongs to rules that extend at the other end). Otherwise we find which
//! values are ever asked for, and limit every rule to those ("magic sets").

use std::collections::{BTreeMap, BTreeSet};

use crate::ast::{Arith, Merge, Value};
use crate::check::{subst, subst_body, Base, Col, IrAtom, IrRule, Rel, Schema, Type, L, T};
use crate::guard;
use crate::types::Form;

/// Different ways of calling a group's relations before we give up.
const MAX_CALLS: usize = 12;

/// Relations of ours have a `#` in their name, which a program can't write.
pub(crate) fn ours(rel: &str) -> bool {
    rel.contains('#')
}

/// What to read instead of a relation, from `demand`.
#[derive(Clone)]
pub(crate) struct Instead {
    pub rel: String,
    /// If the caller may start from many values: the relation that begins with
    /// them, and a stored one with a column that has all there could be.
    pub starts: Option<(String, (String, usize))>,
}

/// Where the values in column `i` of `rel` come from: a stored relation and its
/// column.
fn domain(schema: &Schema, rel: &str, i: usize) -> Option<(String, usize)> {
    schema.rules[rel].iter().find_map(|r| {
        r.body.iter().find_map(|l| {
            let L::Is(a) = l else { return None };
            let width = schema.stored(&a.rel)?.cols.len();
            let at = a.args.iter().position(|t| t.as_ref() == Some(&r.head[i]))?;
            (at < width && matches!(r.head[i], T::Var(_))).then(|| (a.rel.clone(), at))
        })
    })
}

/// Add relations that give the rows of `rel` a caller wants, and return the
/// one to read instead. `given` has the columns with a fixed value, and
/// `guards` conditions on the columns, written over `slot`s. `open` columns
/// are handled without us.
pub(crate) fn demand(
    schema: &mut Schema,
    rel: &str,
    given: &[Option<T>],
    guards: &[L],
    open: &[bool],
    slot: &dyn Fn(usize) -> String,
) -> Option<Instead> {
    let seed = Seed {
        given,
        guards,
        slot,
    };
    let merge = schema.merge(rel).map(|m| m.0);
    let mut all: Vec<usize> = (0..given.len())
        .filter(|i| Some(*i) != merge && seed.binds(*i))
        .collect();
    // With one value for the first column and a thousand possible ones for the second, start
    // from the one, and not from a thousand pairs.
    if all.iter().any(|i| seed.few(*i)) {
        all.retain(|i| seed.few(*i));
    }
    let new: Vec<usize> = all.iter().copied().filter(|i| !open[*i]).collect();
    if new.is_empty() {
        return None;
    }
    let fixed: Vec<usize> = new
        .iter()
        .copied()
        .filter(|i| given[*i].is_some())
        .collect();
    let mut tries = vec![all.clone(), new.clone(), fixed.clone()];
    tries.extend(fixed.iter().chain(&new).map(|i| vec![*i]));
    let id = schema.rules.len();
    let starts = |schema: &Schema, cols: &[usize], from: String| match cols {
        [i] if given[*i].is_none() => Some((from, domain(schema, rel, *i)?)),
        _ => None,
    };
    for cols in tries.iter().filter(|c| c.iter().any(|i| new.contains(i))) {
        if let Some((go, rel)) = walk(schema, rel, cols, &seed, id) {
            let starts = starts(schema, cols, go);
            return Some(Instead { rel, starts });
        }
    }
    let (ask, rel) = limit(schema, rel, &all, &seed, id)?;
    let starts = starts(schema, &all, ask);
    Some(Instead { rel, starts })
}

struct Seed<'a> {
    given: &'a [Option<T>],
    guards: &'a [L],
    slot: &'a dyn Fn(usize) -> String,
}

impl Seed<'_> {
    fn binds(&self, i: usize) -> bool {
        let var = T::Var((self.slot)(i));
        let has = |l: &L| matches!(l, L::Is(a) if a.args.iter().flatten().any(|t| *t == var));
        self.given[i].is_some() || self.guards.iter().any(has)
    }

    /// Whether there is one value for the column, or as many as rows that just changed.
    fn few(&self, i: usize) -> bool {
        let var = T::Var((self.slot)(i));
        let has = |l: &L| matches!(l, L::Is(a) if guard::starts(&a.rel) && a.args.iter().flatten().any(|t| *t == var));
        self.given[i].is_some() || self.guards.iter().any(has)
    }

    /// A value for each of `cols`, and the conditions it has to meet.
    fn rule(&self, cols: &[usize]) -> (Vec<T>, Vec<L>) {
        let vars: Vec<String> = cols.iter().map(|i| (self.slot)(*i)).collect();
        let foreign = |t: &T| {
            let mut out = false;
            t.each_var(&mut |v| out |= !vars.iter().any(|x| x == v));
            out
        };
        let mut body = Vec::new();
        for g in self.guards {
            match g {
                L::Is(a) => {
                    let mut a = a.clone();
                    for t in &mut a.args {
                        if t.as_ref().is_some_and(foreign) {
                            *t = None;
                        }
                    }
                    let linked = |t: &T| matches!(t, T::Var(_));
                    if a.args.iter().flatten().any(linked) {
                        body.push(L::Is(a));
                    }
                }
                L::Cmp(_, a, b) if !foreign(a) && !foreign(b) => body.push(g.clone()),
                _ => {}
            }
        }
        let mut head = Vec::new();
        for (i, v) in cols.iter().zip(&vars) {
            let t = match &self.given[*i] {
                Some(t) => t.clone(),
                None => T::Var(v.clone()),
            };
            subst_body(&mut body, v, &t);
            head.push(t);
        }
        (head, body)
    }
}

/// How often `var` is in the body, apart from atom `skip`, and in the head's
/// columns other than `col`.
fn elsewhere(rule: &IrRule, var: &str, skip: usize, col: usize) -> bool {
    let has = |t: &T| t.has(var);
    let body = rule.body.iter().enumerate().any(|(i, l)| match l {
        _ if i == skip => false,
        L::Is(a) | L::Not(a) => a.args.iter().flatten().any(has),
        L::Cmp(_, a, b) => has(a) || has(b),
    });
    let head = rule.head.iter().enumerate();
    body || head.filter(|(i, _)| *i != col).any(|(_, t)| has(t))
}

/// Whether column `i` goes from the recursive call to the head untouched, and
/// nothing else looks at it.
fn passes(rule: &IrRule, at: usize, i: usize) -> bool {
    let L::Is(a) = &rule.body[at] else {
        return false;
    };
    let Some(T::Var(v)) = &a.args[i] else {
        return false;
    };
    let twice = a.args.iter().flatten().filter(|t| t.has(v)).count() > 1;
    rule.head[i] == T::Var(v.clone()) && !twice && !elsewhere(rule, v, at, i)
}

/// Whether column `m` of the head is that of atom `at` with something added or
/// taken away, whatever its value.
pub(crate) fn adds_up(rule: &IrRule, at: usize, m: usize) -> bool {
    let L::Is(a) = &rule.body[at] else {
        return false;
    };
    let Some(T::Var(v)) = &a.args[m] else {
        return false;
    };
    let twice = a.args.iter().flatten().filter(|t| t.has(v)).count() > 1;
    !twice && !elsewhere(rule, v, at, m) && adds(&rule.head[m], v)
}

/// Whether `t` is `var` with something added or taken away.
fn adds(t: &T, var: &str) -> bool {
    match t {
        T::Var(v) => v == var,
        T::Calc(Arith::Add, a, b) => (adds(a, var) && !b.has(var)) || (adds(b, var) && !a.has(var)),
        T::Calc(Arith::Sub, a, b) => adds(a, var) && !b.has(var),
        _ => false,
    }
}

/// Whether positive atoms give every variable a value.
pub(crate) fn safe(rule: &IrRule) -> bool {
    let mut bound: BTreeSet<&str> = BTreeSet::new();
    for l in &rule.body {
        if let L::Is(a) = l {
            for t in a.args.iter().flatten() {
                if let T::Var(v) = t {
                    bound.insert(v);
                }
            }
        }
    }
    let mut ok = true;
    let mut check = |t: &T| t.each_var(&mut |v| ok &= bound.contains(v));
    rule.head.iter().for_each(&mut check);
    for l in &rule.body {
        match l {
            L::Is(a) | L::Not(a) => a.args.iter().flatten().for_each(&mut check),
            L::Cmp(_, a, b) => [a, b].into_iter().for_each(&mut check),
        }
    }
    ok
}

fn types(schema: &Schema, rel: &str) -> Vec<Type> {
    match schema.rels.get(rel) {
        Some(r) => r.cols.iter().map(|c| c.ty.clone()).collect(),
        None => schema.derived[rel].clone(),
    }
}

/// The relation that begins with the caller's values, and the one to read.
type Names = (String, String);

/// Take the steps from the caller's values in `cols` ("reached from").
fn walk(schema: &mut Schema, rel: &str, cols: &[usize], seed: &Seed, id: usize) -> Option<Names> {
    if schema.groups.get(rel)?.len() > 1 {
        return None;
    }
    let types = types(schema, rel);
    let merge = schema.merge(rel);
    let m = merge.map(|m| m.0);
    let rest: Vec<usize> = (0..types.len())
        .filter(|i| !cols.contains(i) && Some(*i) != m)
        .collect();
    let rules = schema.rules[rel].clone();

    // Rules that end the recursion, those that step from `cols`, and those
    // that extend at the other end.
    let (mut ends, mut steps, mut tails) = (Vec::new(), Vec::new(), Vec::new());
    for r in &rules {
        match schema.recursive_atoms(rel, r).as_slice() {
            [] => ends.push(r),
            [at] if rest.iter().all(|i| passes(r, *at, *i)) => steps.push((r, *at)),
            [at] if cols.iter().all(|i| passes(r, *at, *i)) => tails.push((r, *at)),
            _ => return None,
        }
    }
    // The merged column: each step must add the same whatever came before, and
    // reals would round differently in another order.
    let mut total = None;
    if let Some((m, how)) = merge {
        let value = |r: &IrRule, at: usize| -> Option<String> {
            let L::Is(a) = &r.body[at] else { return None };
            let Some(T::Var(v)) = &a.args[m] else {
                return None;
            };
            adds_up(r, at, m).then(|| v.clone())
        };
        let mut plain = true;
        for (r, at) in &steps {
            plain &= T::Var(value(r, *at)?) == r.head[m];
        }
        if !plain {
            if types[m].base != Base::Int {
                return None;
            }
            for (r, at) in &tails {
                value(r, *at)?;
            }
            total = Some((m, how));
        }
    }

    let start: Vec<T> = cols.iter().map(|i| T::Var(format!("#s{i}"))).collect();
    let sum = || T::Var("#a".to_string());
    let (go, out) = (format!("{rel}#go{id}"), format!("{rel}#{id}"));
    let reached = |at: Vec<T>| {
        let mut args: Vec<Option<T>> = start.iter().cloned().chain(at).map(Some).collect();
        if total.is_some() {
            args.push(Some(sum()));
        }
        L::Is(IrAtom {
            rel: go.clone(),
            args,
        })
    };
    let pick = |terms: &[T]| -> Vec<T> { cols.iter().map(|i| terms[*i].clone()).collect() };

    let (first, body) = seed.rule(cols);
    let mut head = [first.clone(), first].concat();
    head.extend(total.map(|_| T::Const(Value::Int(0))));
    let mut go_rules = vec![rule(head, body)];
    for (r, at) in &steps {
        let L::Is(a) = &r.body[*at] else { return None };
        let args: Option<Vec<T>> = cols.iter().map(|i| a.args[*i].clone()).collect();
        let mut head = [start.clone(), args?].concat();
        if let (Some((m, _)), Some(Some(T::Var(v)))) = (total, m.map(|m| &a.args[m])) {
            let mut t = r.head[m].clone();
            subst(&mut t, v, &sum());
            head.push(t);
        }
        let mut body = r.body.clone();
        body[*at] = reached(pick(&r.head));
        body.swap(0, *at);
        go_rules.push(rule(head, body));
    }
    let mut out_rules = Vec::new();
    for r in ends {
        let mut head = r.head.clone();
        for (i, s) in cols.iter().zip(&start) {
            head[*i] = s.clone();
        }
        if let Some((m, _)) = total {
            head[m] = match &r.head[m] {
                T::Const(Value::Int(0)) => sum(),
                t => T::Calc(Arith::Add, Box::new(sum()), Box::new(t.clone())),
            };
        }
        let mut body = vec![reached(pick(&r.head))];
        body.extend(r.body.iter().cloned());
        out_rules.push(rule(head, body));
    }
    for (r, at) in &tails {
        let mut r = (*r).clone();
        if let L::Is(a) = &mut r.body[*at] {
            a.rel = out.clone();
        }
        out_rules.push(r);
    }
    if !go_rules.iter().chain(&out_rules).all(safe) {
        return None;
    }

    let mut kinds: Vec<Type> = cols.iter().map(|i| types[*i].clone()).collect();
    kinds.extend(kinds.clone());
    kinds.extend(total.map(|(m, _)| types[m].clone()));
    let last = kinds.len() - 1;
    define(
        schema,
        &go,
        kinds,
        total.map(|(_, how)| (last, how)),
        go_rules,
    );
    schema.groups.insert(go.clone(), vec![go.clone()]);
    define(schema, &out, types, merge, out_rules);
    // A relation with a group gets a table. The caller joins it to its many
    // starts, and the database would read all of a CTE for each of them.
    let many = cols.iter().any(|i| seed.given[*i].is_none());
    if many || !tails.is_empty() {
        schema.groups.insert(out.clone(), vec![out.clone()]);
    }
    Some((go, out))
}

/// Limit the rules of `rel`'s group to the calls that `cols` lead to.
fn limit(schema: &mut Schema, rel: &str, cols: &[usize], seed: &Seed, id: usize) -> Option<Names> {
    type Call = (String, Vec<usize>);
    let group = schema.groups.get(rel)?.clone();
    let mut calls: Vec<Call> = vec![(rel.to_string(), cols.to_vec())];
    let mut asked: BTreeMap<usize, Vec<IrRule>> = BTreeMap::new();
    let mut found: BTreeMap<usize, Vec<IrRule>> = BTreeMap::new();
    let ask = |n: usize| format!("{rel}#ask{id}_{n}");
    let out = |n: usize| format!("{rel}#{id}_{n}");
    let (head, body) = seed.rule(cols);
    asked.entry(0).or_default().push(rule(head, body));

    let mut n = 0;
    while n < calls.len() {
        let (name, cols) = calls[n].clone();
        for r in &schema.rules[&name] {
            let wanted: Vec<T> = cols.iter().map(|i| r.head[*i].clone()).collect();
            // What the wanted values lead to through atoms outside the group.
            let mut bound: BTreeSet<&str> = BTreeSet::new();
            for t in &wanted {
                if let T::Var(v) = t {
                    bound.insert(v);
                }
            }
            let mut near: Vec<usize> = Vec::new();
            loop {
                let next = (0..r.body.len()).find(|i| {
                    let L::Is(a) = &r.body[*i] else { return false };
                    let known = |t: &T| matches!(t, T::Var(v) if bound.contains(v.as_str()));
                    !near.contains(i)
                        && !group.contains(&a.rel)
                        && a.args.iter().flatten().any(known)
                });
                let Some(i) = next else { break };
                near.push(i);
                if let L::Is(a) = &r.body[i] {
                    for t in a.args.iter().flatten() {
                        if let T::Var(v) = t {
                            bound.insert(v);
                        }
                    }
                }
            }
            let known = |t: &T| {
                let mut all = true;
                t.each_var(&mut |v| all &= bound.contains(v));
                all
            };
            let args = wanted.iter().map(|t| Some(t.clone()).filter(known));
            let mut from = vec![L::Is(IrAtom {
                rel: ask(n),
                args: args.collect(),
            })];
            from.extend(near.iter().map(|i| r.body[*i].clone()));
            from.extend(
                r.body
                    .iter()
                    .filter(|l| matches!(l, L::Cmp(_, a, b) if known(a) && known(b)))
                    .cloned(),
            );

            let mut body = vec![L::Is(IrAtom {
                rel: ask(n),
                args: wanted.iter().cloned().map(Some).collect(),
            })];
            for l in &r.body {
                let mut l = l.clone();
                if let L::Is(a) = &mut l {
                    if group.contains(&a.rel) {
                        let m = schema.merge(&a.rel).map(|m| m.0);
                        let value = |i: &usize| match &a.args[*i] {
                            Some(T::Var(v)) => bound.contains(v.as_str()),
                            Some(t) => t.fixed(),
                            None => false,
                        };
                        let cols: Vec<usize> = (0..a.args.len())
                            .filter(|i| Some(*i) != m && value(i))
                            .collect();
                        if cols.is_empty() {
                            return None;
                        }
                        let head = cols.iter().filter_map(|i| a.args[*i].clone()).collect();
                        let call = (a.rel.clone(), cols);
                        let to = match calls.iter().position(|c| *c == call) {
                            Some(i) => i,
                            None if calls.len() == MAX_CALLS => return None,
                            None => {
                                calls.push(call);
                                calls.len() - 1
                            }
                        };
                        // The same question again adds nothing.
                        if to != n || head != wanted {
                            asked.entry(to).or_default().push(rule(head, from.clone()));
                        }
                        a.rel = out(to);
                    }
                }
                body.push(l);
            }
            found.entry(n).or_default().push(rule(r.head.clone(), body));
        }
        n += 1;
    }
    if !asked.values().chain(found.values()).flatten().all(safe) {
        return None;
    }

    let (asks, outs): (Vec<String>, Vec<String>) = (0..n).map(|n| (ask(n), out(n))).unzip();
    for (n, (name, cols)) in calls.iter().enumerate() {
        let all = types(schema, name);
        let kinds = cols.iter().map(|i| all[*i].clone()).collect();
        let merge = schema.merge(name);
        define(
            schema,
            &asks[n],
            kinds,
            None,
            asked.remove(&n).unwrap_or_default(),
        );
        define(
            schema,
            &outs[n],
            all,
            merge,
            found.remove(&n).unwrap_or_default(),
        );
        schema.groups.insert(asks[n].clone(), asks.clone());
        schema.groups.insert(outs[n].clone(), outs.clone());
    }
    Some((ask(0), out(0)))
}

fn rule(head: Vec<T>, body: Vec<L>) -> IrRule {
    let aggs = Vec::new();
    IrRule { head, body, aggs }
}

fn define(
    schema: &mut Schema,
    name: &str,
    types: Vec<Type>,
    merge: Option<(usize, Merge)>,
    rules: Vec<IrRule>,
) {
    schema.rules.insert(name.to_string(), rules);
    let Some((m, _)) = merge else {
        schema.derived.insert(name.to_string(), types);
        return;
    };
    let col = |(i, ty): (usize, Type)| Col {
        name: format!("c{i}"),
        sql: format!("c{i}"),
        ty,
        nullable: false,
        loose: false,
        numeric: false,
        form: Form::Own,
        target: None,
    };
    let rel = Rel {
        then: None,
        copied: false,
        name: name.to_string(),
        key: (0..types.len()).filter(|i| *i != m).collect(),
        cols: types.into_iter().enumerate().map(col).collect(),
        merge,
        table: name.to_string(),
        adopted: false,
        history: false,
        frozen: false,
        search: Vec::new(),
        unique: true,
        indexes: Vec::new(),
    };
    schema.rels.insert(name.to_string(), rel);
}

/// `p(X, Z) :- p(X, Y), p(Y, Z).` finds each pair once for every point between
/// its ends. Putting the rules that start `p` in place of one of the two calls
/// gives the same rows, one step at a time.
pub(crate) fn one_step(
    rules: &[IrRule],
    rel: &str,
    merge: Option<(usize, Base)>,
) -> Option<Vec<IrRule>> {
    let own = |l: &L| matches!(l, L::Is(a) if a.rel == rel);
    let (twice, ends): (Vec<&IrRule>, Vec<&IrRule>) =
        rules.iter().partition(|r| r.body.iter().any(own));
    let [r] = twice.as_slice() else { return None };
    let [L::Is(a), L::Is(b)] = r.body.as_slice() else {
        return None;
    };
    if a.rel != rel || b.rel != rel {
        return None;
    }
    let vars = |a: &IrAtom| -> Option<Vec<String>> {
        let var = |t: &Option<T>| match t {
            Some(T::Var(v)) => Some(v.clone()),
            _ => None,
        };
        let v: Vec<String> = a.args.iter().map(var).collect::<Option<_>>()?;
        let distinct: BTreeSet<&String> = v.iter().collect();
        (distinct.len() == v.len()).then_some(v)
    };
    let (x, y) = (vars(a)?, vars(b)?);
    // The call that has the head's first changing column comes first.
    let m = merge.map(|m| m.0);
    let first = (0..x.len()).find(|i| Some(*i) != m && x[*i] != y[*i])?;
    let ((a, x), (b, y)) = if r.head[first] == T::Var(x[first].clone()) {
        ((a, x), (b, y))
    } else {
        ((b, y), (a, x))
    };
    let (mut left, mut right) = (Vec::new(), Vec::new());
    for i in (0..x.len()).filter(|i| Some(*i) != m) {
        let T::Var(h) = &r.head[i] else { return None };
        match (*h == x[i], *h == y[i]) {
            (true, true) => {}
            (true, false) => left.push(i),
            (false, true) => right.push(i),
            _ => return None,
        }
    }
    // `a` ends where `b` starts, and they share nothing else.
    let joined = left.iter().zip(&right).all(|(l, r)| y[*l] == x[*r]);
    let shared = x.iter().filter(|v| y.contains(v)).count();
    let same = (0..x.len()).filter(|i| x[*i] == y[*i]).count();
    if left.len() != right.len() || !joined || shared != left.len() + same {
        return None;
    }
    if let Some((m, base)) = merge {
        let ok = |t: &T, a: &str, b: &str| {
            matches!(t, T::Calc(Arith::Add, p, q)
                if **p == T::Var(a.into()) && **q == T::Var(b.into()))
        };
        let sum = ok(&r.head[m], &x[m], &y[m]) || ok(&r.head[m], &y[m], &x[m]);
        if x[m] == y[m] || base != Base::Int || !sum {
            return None;
        }
    }
    let _ = b;
    let mut out: Vec<IrRule> = ends.iter().map(|r| (*r).clone()).collect();
    for (n, e) in ends.iter().enumerate() {
        let mut e = (*e).clone();
        rename(&mut e, &format!("#{n}"));
        // Looked at before any gets its new name, or `p(N, N)` would lose the
        // condition that both are equal.
        let mut names: Vec<(usize, String)> = Vec::new();
        for i in (0..y.len()).filter(|i| Some(*i) != m) {
            match &e.head[i] {
                T::Var(v) if names.iter().all(|n| n.1 != *v) => names.push((i, v.clone())),
                _ => return None,
            }
        }
        for (i, v) in names {
            let to = T::Var(y[i].clone());
            subst_body(&mut e.body, &v, &to);
            e.head.iter_mut().for_each(|t| subst(t, &v, &to));
        }
        let mut head = r.head.clone();
        if let Some(m) = m {
            head.iter_mut().for_each(|t| subst(t, &y[m], &e.head[m]));
        }
        let mut body = vec![L::Is(a.clone())];
        body.append(&mut e.body);
        out.push(rule(head, body));
    }
    out.iter().all(safe).then_some(out)
}

fn rename(r: &mut IrRule, suffix: &str) {
    let mut names: BTreeSet<String> = BTreeSet::new();
    let mut add = |t: &T| {
        t.each_var(&mut |v| {
            names.insert(v.to_string());
        })
    };
    r.head.iter().for_each(&mut add);
    for l in &r.body {
        match l {
            L::Is(a) | L::Not(a) => a.args.iter().flatten().for_each(&mut add),
            L::Cmp(_, a, b) => [a, b].into_iter().for_each(&mut add),
        }
    }
    for v in names {
        let to = T::Var(format!("{v}{suffix}"));
        subst_body(&mut r.body, &v, &to);
        r.head.iter_mut().for_each(|t| subst(t, &v, &to));
    }
}
