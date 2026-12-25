// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Things: `E: emp`, `emp[7]`, `E.pay`, and properties such as `P.speed = V :- …`.
//!
//! They are taken apart here, before anything else looks at a program:
//!
//! ```prolog
//! :- E: emp, not (E.pay < E.boss.pay).
//!
//! :- emp(id: E), not (emp(id: E, pay: P, boss: B), emp(id: B, pay: Q), P < Q).
//! ```
//!
//! A column is looked up in the list of conditions where it stands. If it has no value there,
//! that list has no match, which is what "a comparison without a value isn't true" means. So a
//! row without a boss doesn't disappear from the outside. Within one list, and from further out
//! if nothing can be missing there, what is known of a row is used again.
//!
//! - **What `E` is** comes from `E: emp`, from the columns that refer to `emp`, from lookups and
//!   from the columns of rules. We never guess it from the name of a column.
//! - **`E` needs a value** from somewhere else. `emp[E]` alone doesn't go through all rows.
//! - `E.pay is null` finds the rows without one. If rules give the property, it means that they
//!   give none.
//! - A lookup promises that there is at most one row. A key keeps that at any time. For a
//!   `unique` and for a property, there is a constraint, which may be broken for a moment. So we
//!   note who relies on it, and look before a question or a change does.

use std::collections::{BTreeMap, BTreeSet};

use crate::ast::{
    Agg, Arg, Arith, Assign, Atom, Gone, Group, Literal, Op, Relation, Rule, Statement, Term, Top,
    Value,
};
use crate::check::Rel;
use crate::declared::unique_text;
use crate::error::{Error, Pos, Result};
use crate::nest::{gives, names_in, names_of, vars};

type Names = BTreeSet<String>;
/// The relations that a name is the key of.
type Kinds = BTreeSet<String>;
type Env = BTreeMap<String, Kinds>;
type Rels = BTreeMap<String, Rel>;

/// What the declarations and rules say about names.
#[derive(Clone, Default)]
pub(crate) struct Things {
    /// For each column of a relation from rules, what it is the key of.
    heads: BTreeMap<String, Vec<Kinds>>,
    /// The columns after each `unique`.
    uniques: BTreeMap<String, Vec<Vec<String>>>,
    /// The properties from rules.
    properties: Names,
    /// The constraints that the rules for each relation rely on, also through others.
    relies: BTreeMap<String, Names>,
}

/// A statement without lookups.
pub(crate) struct Plain<T> {
    pub it: T,
    /// The constraints that have to hold for each lookup to find one row.
    pub relies: Names,
    pub notes: Vec<(Pos, String)>,
}

/// A question that must not have an answer before a change, and what is wrong if it does.
pub(crate) type Check = (Vec<Literal>, String);

/// A `:=` without lookups.
pub(crate) struct Written {
    /// The key and the new values.
    pub row: Atom,
    pub body: Vec<Literal>,
    pub checks: Vec<Check>,
    /// The names in `row` as it was written.
    pub names: Names,
}

/// What a question shows at its end: a row of this relation, with its key in these columns of
/// the answer.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Shown {
    pub rel: String,
    pub keys: Vec<String>,
}

pub(crate) fn one_value(property: &str) -> String {
    format!("`{property}` gives one value for each")
}

fn arg(column: Option<&str>, term: Term, pos: Pos) -> Arg {
    Arg {
        column: column.map(str::to_string),
        agg: None,
        term,
        pos,
    }
}

fn atom(name: &str, args: Vec<Arg>, pos: Pos) -> Atom {
    Atom {
        name: name.to_string(),
        path: None,
        args,
        pos,
    }
}

/// As a program would write it.
pub(crate) fn show(t: &Term) -> String {
    let list = |a: &Atom| {
        let one = |a: &Arg| match &a.column {
            Some(c) => format!("{c}: {}", show(&a.term)),
            None => show(&a.term),
        };
        let all: Vec<String> = a.args.iter().map(one).collect();
        match all.is_empty() {
            true => a.name.clone(),
            false => format!("{}[{}]", a.name, all.join(", ")),
        }
    };
    match t {
        Term::Var(v) => written(v).unwrap_or(plain_name(v)).to_string(),
        Term::Any => "_".into(),
        Term::Const(v) => v.to_string(),
        Term::Param(p) => format!("${p}"),
        Term::Calc(op, a, b) => format!("{} {} {}", show(a), op.sql(), show(b)),
        Term::Call(f, args) => {
            let all: Vec<String> = args.iter().map(show).collect();
            format!("{}({})", f.name(), all.join(", "))
        }
        Term::At(a) => list(a),
        Term::Dot(t, a) => format!("{}.{}", show(t), list(a)),
        Term::Of(g) => {
            let all: Vec<String> = g.what.iter().map(show).collect();
            let (name, all) = (g.agg.name(), all.join(", "));
            match g.per.is_empty() {
                true => format!("{name}({all} | …)"),
                false => format!("{name}({all}) per {}", g.per.join(", ")),
            }
        }
    }
}

/// `E.pay` for our name `_E.pay#3`, which no program can write.
fn written(name: &str) -> Option<&str> {
    let (what, n) = name.strip_prefix('_')?.rsplit_once('#')?;
    (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).then_some(what)
}

/// `Q` for our `Q|2`, which is one that means something only inside of a count.
fn plain_name(name: &str) -> &str {
    name.split_once('|').map_or(name, |(what, _)| what)
}

/// An error with what the program wrote in place of our names.
pub(crate) fn readable(message: &str) -> String {
    let mut plain = String::new();
    let mut parts = message.split('|');
    plain += parts.next().unwrap_or_default();
    for part in parts {
        // Nobody else writes `Q|2` without a space.
        let digits = part.bytes().take_while(u8::is_ascii_digit).count();
        let word = plain.ends_with(|c: char| c.is_alphanumeric() || c == '_');
        if digits == 0 || !word {
            plain.push('|');
        }
        plain += &part[if word { digits } else { 0 }..];
    }
    let mut out = String::new();
    let mut rest = &plain[..];
    while let Some(at) = rest.find('`') {
        let (before, after) = rest.split_at(at + 1);
        out += before;
        let end = after.find('`').unwrap_or(after.len());
        out += written(&after[..end]).unwrap_or(&after[..end]);
        rest = &after[end..];
        // The one that ends it doesn't start another.
        if let Some(more) = rest.strip_prefix('`') {
            out.push('`');
            rest = more;
        }
    }
    out + rest
}

/// Whether there is anything to do in it.
fn in_term(t: &Term) -> bool {
    match t {
        Term::At(_) | Term::Dot(..) | Term::Of(_) => true,
        Term::Calc(_, a, b) => in_term(a) || in_term(b),
        Term::Call(_, args) => args.iter().any(in_term),
        Term::Var(_) | Term::Any | Term::Const(_) | Term::Param(_) => false,
    }
}

fn in_atom(a: &Atom) -> bool {
    a.args.iter().any(|a| in_term(&a.term))
}

fn in_literal(l: &Literal) -> bool {
    match l {
        Literal::Is(a) | Literal::Not(a) => in_atom(a),
        Literal::Compare(_, a, b, _) => in_term(a) || in_term(b),
        Literal::Without(all, _) => all.iter().any(in_literal),
        Literal::Or(sides, _) => sides.iter().flatten().any(in_literal),
        Literal::Kind(..) | Literal::There(..) | Literal::Group(..) | Literal::Top(_) => true,
    }
}

/// Whether anything is looked up there.
pub(crate) fn looks_up(body: &[Literal], head: &[Arg]) -> bool {
    body.iter().any(in_literal) || head.iter().any(|a| in_term(&a.term))
}

/// Whether there is a `rel[2, 1]`, which goes by the order of the key.
pub(crate) fn by_place(body: &[Literal], head: &[Arg], rel: &str) -> bool {
    fn term(t: &Term, rel: &str) -> bool {
        let inside = |a: &Atom| a.args.iter().any(|a| term(&a.term, rel));
        match t {
            Term::At(a) => a.name == rel && a.args.iter().all(|a| a.column.is_none()) || inside(a),
            Term::Dot(of, a) => term(of, rel) || inside(a),
            Term::Calc(_, a, b) => term(a, rel) || term(b, rel),
            Term::Call(_, args) => args.iter().any(|t| term(t, rel)),
            Term::Of(g) => by_place(&g.inside, &[], rel) || g.what.iter().any(|t| term(t, rel)),
            Term::Var(_) | Term::Any | Term::Const(_) | Term::Param(_) => false,
        }
    }
    let of = |args: &[Arg]| args.iter().any(|a| term(&a.term, rel));
    of(head)
        || body.iter().any(|l| match l {
            Literal::Is(a) | Literal::Not(a) => of(&a.args),
            Literal::Compare(_, a, b, _) => term(a, rel) || term(b, rel),
            Literal::Kind(t, ..) | Literal::There(t, _) => term(t, rel),
            Literal::Without(all, _) => by_place(all, &[], rel),
            Literal::Or(sides, _) => sides.iter().any(|s| by_place(s, &[], rel)),
            Literal::Group(_, g) => term(&Term::Of(g.clone()), rel),
            Literal::Top(t) => by_place(&t.inside, &[], rel) || term(&t.by, rel),
        })
}

fn is_null(t: &Term) -> bool {
    *t == Term::Const(Value::Null)
}

/// All columns that are asked for `is null` in there.
fn asked_null(all: &[Literal], out: &mut Vec<String>) {
    for l in all {
        each_group(l, &mut |g| asked_null(&g.inside, out));
        match l {
            Literal::Top(t) => asked_null(&t.inside, out),
            Literal::Compare(_, t @ Term::Dot(..), n, _) if is_null(n) => out.push(show(t)),
            Literal::Without(inside, _) => asked_null(inside, out),
            Literal::Or(sides, _) => sides.iter().for_each(|s| asked_null(s, out)),
            _ => {}
        }
    }
}

/// Each count in the terms of `l`, but not those in brackets or in other counts.
fn each_group(l: &Literal, f: &mut dyn FnMut(&Group)) {
    fn term(t: &Term, f: &mut dyn FnMut(&Group)) {
        match t {
            Term::Of(g) => f(g),
            Term::Calc(_, a, b) => {
                term(a, f);
                term(b, f);
            }
            Term::Call(_, args) => args.iter().for_each(|t| term(t, f)),
            Term::At(a) => a.args.iter().for_each(|a| term(&a.term, f)),
            Term::Dot(of, a) => {
                term(of, f);
                a.args.iter().for_each(|a| term(&a.term, f));
            }
            Term::Var(_) | Term::Any | Term::Const(_) | Term::Param(_) => {}
        }
    }
    match l {
        Literal::Is(a) | Literal::Not(a) => a.args.iter().for_each(|a| term(&a.term, f)),
        Literal::Compare(_, a, b, _) => {
            term(a, f);
            term(b, f);
        }
        Literal::Kind(t, ..) | Literal::There(t, _) => term(t, f),
        Literal::Group(_, g) => f(g),
        Literal::Top(t) => term(&t.by, f),
        Literal::Without(..) | Literal::Or(..) => {}
    }
}

/// Each count in there, also in brackets, but not those in other counts.
fn each_count(all: &mut [Literal], f: &mut dyn FnMut(&mut Group)) {
    for l in all {
        match l {
            Literal::Is(a) | Literal::Not(a) => {
                a.args.iter_mut().for_each(|a| count_in(&mut a.term, f));
            }
            Literal::Compare(_, a, b, _) => {
                count_in(a, f);
                count_in(b, f);
            }
            Literal::Kind(t, ..) | Literal::There(t, _) => count_in(t, f),
            Literal::Without(inside, _) => each_count(inside, f),
            Literal::Or(sides, _) => sides.iter_mut().for_each(|s| each_count(s, f)),
            Literal::Group(_, g) => f(g),
            Literal::Top(t) => {
                each_count(&mut t.inside, f);
                count_in(&mut t.by, f);
            }
        }
    }
}

fn count_in(t: &mut Term, f: &mut dyn FnMut(&mut Group)) {
    match t {
        Term::Of(g) => f(g),
        Term::Calc(_, a, b) => {
            count_in(a, f);
            count_in(b, f);
        }
        Term::Call(_, args) => args.iter_mut().for_each(|t| count_in(t, f)),
        Term::At(a) => a.args.iter_mut().for_each(|a| count_in(&mut a.term, f)),
        Term::Dot(of, a) => {
            count_in(of, f);
            a.args.iter_mut().for_each(|a| count_in(&mut a.term, f));
        }
        Term::Var(_) | Term::Any | Term::Const(_) | Term::Param(_) => {}
    }
}

/// The names in there, but not those in counts, which may mean something else.
fn outside(all: &[Literal]) -> Names {
    let mut out = Names::new();
    for l in all {
        match l {
            Literal::Group(n, g) => {
                out.insert(n.clone());
                out.extend(g.per.iter().cloned());
            }
            Literal::Without(inside, _) => out.extend(outside(inside)),
            Literal::Or(sides, _) => sides.iter().for_each(|s| out.extend(outside(s))),
            Literal::Top(t) => {
                out.extend(outside(&t.inside));
                vars(&t.by, &mut out);
                out.extend(t.per.iter().cloned());
            }
            l => out.extend(names_of(l)),
        }
    }
    out
}

/// A name in a count that nothing around it has means something only in there: in
/// `count(Q | x(Q)) > count(Q | y(Q))`, these are two. So each gets its own.
fn own_names(g: &mut Group, around: &Names, made: &mut usize) {
    let mut names = outside(&g.inside);
    g.what.iter().for_each(|t| vars(t, &mut names));
    *made += 1;
    let n = *made;
    let own: Names = names.difference(around).cloned().collect();
    let rename = |v: &mut String| {
        if own.contains(v) {
            *v = format!("{v}|{n}");
        }
    };
    g.inside
        .iter_mut()
        .for_each(|l| l.each_name(&mut { rename }));
    g.what.iter_mut().for_each(|t| t.each_name(&mut { rename }));
    let mut all: Names = names.intersection(around).cloned().collect();
    all.extend(own.iter().map(|v| format!("{v}|{n}")));
    let mut around: Names = around.clone();
    around.extend(all.iter().cloned());
    let mut deeper = |inner: &mut Group| {
        own_names(inner, &around, made);
        all.extend(inner.shared.iter().cloned());
    };
    each_count(&mut g.inside, &mut deeper);
    g.what.iter_mut().for_each(|t| count_in(t, &mut deeper));
    all.retain(|v| !v.ends_with(&format!("|{n}")));
    g.shared = all;
}

/// With those that mean something only in a count.
fn all_names(l: &Literal) -> Names {
    let mut out = Names::new();
    l.clone().each_name(&mut |n| {
        out.insert(n.clone());
    });
    out
}

/// `N = count(P) per V` takes all other conditions of its list with it, but for those that ask
/// about N.
fn per(all: &[Literal]) -> Result<Vec<Literal>> {
    let mut found: Vec<(String, Group)> = Vec::new();
    let mut rest = Vec::new();
    for l in all {
        let (name, g) = match l {
            Literal::Compare(Op::Eq, Term::Var(n), Term::Of(g), _)
            | Literal::Compare(Op::Eq, Term::Of(g), Term::Var(n), _) => (n, g),
            l => {
                rest.push(l.clone());
                continue;
            }
        };
        if g.per.is_empty() {
            rest.push(l.clone());
            continue;
        }
        found.push((name.clone(), (**g).clone()));
    }
    let Some((_, first)) = found.first() else {
        return Ok(rest);
    };
    let by = first.per.clone();
    if let Some((_, g)) = found.iter().find(|(_, g)| g.per != by) {
        let m = format!(
            "all of these have to be `per {}`: give the others a rule of their own",
            by.join(", ")
        );
        return Err(Error::at(g.pos, m));
    }
    let results: Names = found.iter().map(|f| f.0.clone()).collect();
    if let Some((n, g)) = found.iter().find(|(n, g)| {
        g.per.contains(n)
            || results.len() < found.len() && found.iter().filter(|f| f.0 == *n).count() > 1
    }) {
        return Err(Error::at(g.pos, format!("`{n}` is there twice")));
    }
    // Whatever is worked out from a result comes after it, too.
    let (mut before, mut after): (Vec<Literal>, Vec<Literal>) = (rest, Vec::new());
    loop {
        let given = gives(&before, &Names::new());
        let late = |l: &Literal| {
            let names = outside(std::slice::from_ref(l));
            let compares = matches!(l, Literal::Compare(..));
            !all_names(l).is_disjoint(&results) || compares && !names.is_subset(&given)
        };
        let Some(i) = before.iter().position(late) else {
            break;
        };
        after.push(before.remove(i));
    }
    // `X = P.name` with `per P` is the same before and after, and there it can be seen.
    let mut what = Names::new();
    for (_, g) in &found {
        let mut g = g.clone();
        g.what.iter_mut().for_each(|t| {
            t.each_name(&mut |n| {
                what.insert(n.clone());
            });
        });
    }
    let (mut seen, mut i): (Names, usize) = (by.iter().cloned().collect(), 0);
    while i < before.len() {
        let one = match &before[i] {
            Literal::Compare(Op::Eq, a, b, _) => [(a, b), (b, a)].into_iter().find_map(|(x, e)| {
                let Term::Var(x) = x else { return None };
                let mut from = Names::new();
                vars(e, &mut from);
                (from.is_subset(&seen) && !seen.contains(x)).then_some(x)
            }),
            _ => None,
        };
        let alone = one.filter(|_| {
            // Also a name that only a count in there has.
            let mut own = all_names(&before[i]);
            own.retain(|n| !seen.contains(n));
            let mut others = before.iter().enumerate().filter(|(j, _)| *j != i);
            own.is_disjoint(&what) && !others.any(|(_, l)| !own.is_disjoint(&all_names(l)))
        });
        match alone.cloned() {
            Some(x) => {
                seen.insert(x);
                after.push(before.remove(i));
                i = 0;
            }
            None => i += 1,
        }
    }
    let given = gives(&before, &Names::new());
    if let Some(n) = by.iter().find(|n| !given.contains(*n)) {
        let m = format!("`{n}` has no value here: add a condition that says what it is");
        return Err(Error::at(first.pos, m));
    }
    let hidden: Names = before.iter().flat_map(all_names).chain(what).collect();
    let mut names = after.iter().flat_map(all_names);
    if let Some(n) = names.find(|n| hidden.contains(n) && !by.contains(n)) {
        let m = format!(
            "`{n}` may have several values for each `{0}`: only that and the result are there \
             after `per {0}`",
            by.join(", ")
        );
        return Err(Error::at(first.pos, m));
    }
    let new = found.into_iter().map(|(n, mut g)| {
        g.inside.clone_from(&before);
        Literal::Group(n, Box::new(g))
    });
    Ok(new.chain(after).collect())
}

impl Things {
    pub fn new(rels: &Rels, decls: &[Relation], rules: &[Rule]) -> Result<Things> {
        let unique = |d: &Relation| (d.name.clone(), d.unique.clone());
        let mut out = Things {
            uniques: decls.iter().map(unique).collect(),
            ..Things::default()
        };
        for r in rules.iter().filter(|r| r.property) {
            out.properties.insert(r.head.name.clone());
        }
        out.learn_heads(rels, rules);
        out.check_properties(rels, rules)?;
        Ok(out)
    }

    /// What all rules for a relation agree on. We start from "anything", which is what a rule
    /// that reads its own relation says, and only ever take away, so this ends.
    fn learn_heads(&mut self, rels: &Rels, rules: &[Rule]) {
        let mut heads: BTreeMap<&str, Vec<Option<Kinds>>> = BTreeMap::new();
        let mut of: Vec<Vec<&Rule>> = Vec::new();
        let mut at: BTreeMap<&str, usize> = BTreeMap::new();
        for r in rules {
            let name = r.head.name.as_str();
            heads.insert(name, vec![None; r.head.args.len()]);
            let at = *at.entry(name).or_insert_with(|| {
                of.push(Vec::new());
                of.len() - 1
            });
            of[at].push(r);
        }
        // Rules mostly come after those that they read, or before them.
        for forward in [true, false].into_iter().cycle() {
            let mut same = true;
            for i in 0..of.len() {
                let rules = &of[if forward { i } else { of.len() - 1 - i }];
                let name = rules[0].head.name.as_str();
                let old = heads[name].clone();
                let mut new = old.clone();
                for r in rules {
                    let look = Look {
                        things: self,
                        rels,
                        heads: Some(&heads),
                    };
                    let mut env = Env::new();
                    look.learn(&r.body, &mut env);
                    for (a, c) in r.head.args.iter().zip(&mut new) {
                        let kinds = match a.agg {
                            None => look.kinds(&a.term, &env),
                            Some(_) => Some(Kinds::new()),
                        };
                        *c = match (c.take(), kinds) {
                            (Some(a), Some(b)) => Some(a.intersection(&b).cloned().collect()),
                            (a, b) => a.or(b),
                        };
                    }
                }
                if new != old {
                    same = false;
                    heads.insert(name, new);
                }
            }
            if same {
                break;
            }
        }
        let known = |c: Vec<Option<Kinds>>| c.into_iter().map(Option::unwrap_or_default).collect();
        let heads = heads.into_iter().map(|(n, c)| (n.to_string(), known(c)));
        self.heads = heads.collect();
    }

    fn check_properties(&mut self, rels: &Rels, rules: &[Rule]) -> Result<()> {
        for r in rules {
            let (h, name) = (&r.head, &r.head.name);
            let known = self.properties.contains(name);
            if known && !r.property {
                let m = format!(
                    "`{name}` is a property, so write this rule like that too: \
                     `X.{name} = V :- …`"
                );
                return Err(Error::at(h.pos, m));
            }
            if !known {
                continue;
            }
            if rels.contains_key(name) {
                let m = format!("`{name}` is a relation, so call the property something else");
                return Err(Error::at(h.pos, m));
            }
            let of = self.heads.get(name).and_then(|c| c.first());
            let of = of.cloned().unwrap_or_default();
            if of.is_empty() {
                let what = h.args.first().map_or(String::new(), |a| show(&a.term));
                let m = format!(
                    "what is `{what}`? Say it in each rule for this property, as in \
                     `{what}: emp`: the relation with these keys, the same in all"
                );
                return Err(Error::at(h.pos, m));
            }
            for rel in of.iter().filter_map(|k| rels.get(k)) {
                if rel.cols.iter().any(|c| c.name == *name) {
                    let m = format!(
                        "`{}` has a column `{name}` already: call the property something else",
                        rel.name
                    );
                    return Err(Error::at(h.pos, m));
                }
            }
        }
        Ok(())
    }

    /// The constraint for each property that its rules don't rule out to have two values.
    /// `rules` have no lookups any more.
    pub fn promises(&self, rels: &Rels, rules: &[Rule]) -> Vec<(Vec<Literal>, String)> {
        let open = |name: &&String| {
            let own: Vec<&Rule> = rules.iter().filter(|r| r.head.name == **name).collect();
            !matches!(own[..], [r] if self.determined(rels, r))
        };
        let open = self.properties.iter().filter(open);
        open.map(|name| self.promise(name, rules)).collect()
    }

    fn promise(&self, name: &str, rules: &[Rule]) -> (Vec<Literal>, String) {
        let head = rules.iter().find(|r| r.head.name == name).map(|r| &r.head);
        let (n, pos) = head.map_or((2, Pos::default()), |h| (h.args.len(), h.pos));
        let row = |value: &str| {
            let mut args: Vec<Arg> = (1..n)
                .map(|i| match i {
                    1 => arg(None, Term::Var("Of".into()), pos),
                    i => arg(None, Term::Var(format!("Key{}", i - 1)), pos),
                })
                .collect();
            args.push(arg(None, Term::Var(value.into()), pos));
            Literal::Is(atom(name, args, pos))
        };
        let [a, b] = ["Value", "Other"].map(|v| Term::Var(v.into()));
        let differ = Literal::Compare(Op::Ne, a, b, pos);
        let body = vec![row("Value"), row("Other"), differ];
        (body, one_value(name))
    }

    /// Whether the keys in the rules say that there is one value.
    fn determined(&self, rels: &Rels, r: &Rule) -> bool {
        let Some((value, of)) = r.head.args.split_last() else {
            return false;
        };
        if value.agg.is_some() {
            return true;
        }
        let mut known = Names::new();
        of.iter().for_each(|a| vars(&a.term, &mut known));
        let has = |t: &Term, known: &Names| {
            let mut all = Names::new();
            vars(t, &mut all);
            all.is_subset(known) && *t != Term::Any
        };
        let rows = |l: &Literal| match l {
            Literal::Top(t) => t.inside.clone(),
            l => vec![l.clone()],
        };
        let body: Vec<Literal> = r.body.iter().flat_map(rows).collect();
        loop {
            let n = known.len();
            for l in &body {
                match l {
                    Literal::Is(a) if a.path.is_none() => {
                        let (key, places): (Vec<usize>, _) = match rels.get(&a.name) {
                            Some(rel) if !rel.key.is_empty() => (rel.key.clone(), places(rel, a)),
                            None if self.properties.contains(&a.name) => {
                                let all = a.args.iter().enumerate().collect::<Vec<_>>();
                                ((0..a.args.len().saturating_sub(1)).collect(), all)
                            }
                            _ => continue,
                        };
                        let given = |k: &usize| {
                            let mut at = places.iter().filter(|p| p.0 == *k);
                            at.any(|p| has(&p.1.term, &known))
                        };
                        if key.iter().all(given) {
                            known.extend(names_in(a));
                        }
                    }
                    Literal::Group(n, g) => {
                        let mut from = g.shared.iter().chain(&g.per);
                        if from.all(|n| known.contains(n)) {
                            known.insert(n.clone());
                        }
                    }
                    Literal::Compare(Op::Eq, a, b, _) => {
                        for (a, b) in [(a, b), (b, a)] {
                            if let Term::Var(v) = a {
                                if has(b, &known) {
                                    known.insert(v.clone());
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            if known.len() == n {
                return has(&value.term, &known);
            }
        }
    }

    /// The constraints that each relation from rules relies on, if `own` are those of the rules
    /// themselves.
    pub fn learn_relies(&mut self, rules: &[Rule], own: Vec<Names>) {
        let mut all: BTreeMap<String, Names> = BTreeMap::new();
        for (r, own) in rules.iter().zip(own) {
            all.entry(r.head.name.clone()).or_default().extend(own);
        }
        loop {
            let mut more = false;
            for r in rules {
                let from = r.body.iter().flat_map(Literal::atoms);
                let from: Names = from
                    .filter_map(|a| all.get(&a.name))
                    .flatten()
                    .cloned()
                    .collect();
                if let Some(of) = all.get_mut(&r.head.name) {
                    let n = of.len();
                    of.extend(from);
                    more |= of.len() > n;
                }
            }
            if !more {
                break;
            }
        }
        all.retain(|_, r| !r.is_empty());
        self.relies = all;
    }

    /// With what the relations in there rely on.
    fn with_rules<T>(&self, mut p: Plain<T>, body: impl Fn(&T) -> &[Literal]) -> Plain<T> {
        let read = body(&p.it).iter().flat_map(Literal::atoms);
        let more: Names = read
            .filter_map(|a| self.relies.get(&a.name))
            .flatten()
            .cloned()
            .collect();
        p.relies.extend(more);
        p
    }

    pub fn rule(&self, rels: &Rels, r: &Rule) -> Result<Plain<Rule>> {
        let mut out = r.clone();
        let new = r.body.iter().any(in_literal) || in_atom(&r.head);
        if !new {
            return Ok(Plain::same(out));
        }
        let (lower, body) = self.lowered(rels, &per(&r.body)?, None, &mut out.head.args)?;
        out.body = body;
        Ok(lower.done(out))
    }

    /// The conditions of a constraint.
    pub fn conditions(&self, rels: &Rels, body: &[Literal]) -> Result<Plain<Vec<Literal>>> {
        if !body.iter().any(in_literal) {
            return Ok(Plain::same(body.to_vec()));
        }
        let (lower, out) = self.lowered(rels, body, None, &mut [])?;
        Ok(lower.done(out))
    }

    /// Those of a question, and what it shows in the end.
    pub fn question(
        &self,
        rels: &Rels,
        body: &[Literal],
    ) -> Result<Plain<(Vec<Literal>, Option<Shown>)>> {
        let mut body = body.to_vec();
        let mut shown = None;
        if let Some(Literal::There(t, pos)) = body.last().cloned() {
            body.pop();
            shown = self.shown(rels, &mut body, &t, pos)?;
        }
        let p = self.conditions(rels, &per(&body)?)?;
        let p = Plain {
            it: (p.it, shown),
            relies: p.relies,
            notes: p.notes,
        };
        Ok(self.with_rules(p, |(body, _)| body))
    }

    /// Put the value of `t` into columns of the answer. No program can write their names.
    fn shown(
        &self,
        rels: &Rels,
        body: &mut Vec<Literal>,
        t: &Term,
        pos: Pos,
    ) -> Result<Option<Shown>> {
        let look = Look {
            things: self,
            rels,
            heads: None,
        };
        let mut env = Env::new();
        look.learn(body, &mut env);
        let equal = |c: &str, t: Term| Literal::Compare(Op::Eq, Term::Var(c.into()), t, pos);
        if let Term::At(a) = t {
            let rel = look.relation(a)?;
            if rel.key.len() > 1 {
                body.push(Literal::There(t.clone(), pos));
                let (_, keys) = look.key(a)?;
                let name = |c: usize| format!("{}.{}", rel.name, rel.cols[c].name);
                for (c, term) in keys {
                    body.push(equal(&name(c), term));
                }
                return Ok(Some(Shown {
                    rel: rel.name.clone(),
                    keys: rel.key.iter().map(|c| name(*c)).collect(),
                }));
            }
        }
        let kinds = look.kinds(t, &env).unwrap_or_default();
        // `emp[email: M].id` asks for the id, and not for the row again.
        let own = match t {
            Term::Dot(of, what) => match look.column(of, what, &env)? {
                Column::Of(rel, i) => rel.key == [i],
                Column::Rule => false,
            },
            _ => false,
        };
        let shows_row = if own { 0 } else { kinds.len() };
        match (t, shows_row) {
            (Term::Dot(_, what), 0) => {
                body.push(equal(&what.name, t.clone()));
                Ok(None)
            }
            (_, 0) => {
                let m = format!(
                    "what is `{0}`? Say it with a condition such as `{0}: emp`, to show its row",
                    show(t)
                );
                Err(Error::at(pos, m))
            }
            // The first is as good as the others: `Kinds` has the relation itself, and what its
            // key refers to.
            _ => {
                let own = match t {
                    Term::At(a) => Some(a.name.clone()),
                    _ => body.iter().find_map(|l| match l {
                        Literal::Kind(x, of, _) if x == t && rels.contains_key(of) => {
                            Some(of.clone())
                        }
                        _ => None,
                    }),
                };
                let rel = own.or_else(|| kinds.first().cloned()).unwrap_or_default();
                let key = rels.get(&rel).map(|r| r.cols[r.key[0]].name.clone());
                let name = format!("{rel}.{}", key.unwrap_or_default());
                body.push(equal(&name, t.clone()));
                Ok(Some(Shown {
                    rel,
                    keys: vec![name],
                }))
            }
        }
    }

    /// `-friend(E.boss, F) :- …`
    fn gone_rows(
        &self,
        rels: &Rels,
        row: &Atom,
        body: &[Literal],
    ) -> Result<Plain<(Atom, Vec<Literal>)>> {
        let mut row = row.clone();
        let p = if body.iter().any(in_literal) || in_atom(&row) {
            let (lower, body) = self.lowered(rels, body, Some(&row.clone()), &mut row.args)?;
            lower.done((row, body))
        } else {
            Plain::same((row, body.to_vec()))
        };
        Ok(self.with_rules(p, |(_, body)| body))
    }

    /// `E.pay := E.pay + 5 :- E: emp.` changes a row for each match. What is looked up for it
    /// becomes a condition, and those that don't hold leave a match out. So we ask first whether
    /// that happens to any.
    pub fn set(&self, rels: &Rels, all: &[Assign], body: &[Literal]) -> Result<Plain<Written>> {
        let look = self.look(rels);
        let mut env = Env::new();
        look.learn(body, &mut env);
        let mut row: Option<(Atom, Vec<Arg>)> = None;
        for a in all {
            let Term::Dot(of, what) = &a.place else {
                return Err(Error::at(
                    a.pos,
                    "`:=` changes a column, as in `E.pay := 80`",
                ));
            };
            let name = &what.name;
            let Column::Of(rel, i) = look.column(of, what, &env)? else {
                let m = format!("`{name}` comes from rules: change the facts they read");
                return Err(Error::at(what.pos, m));
            };
            if rel.key.contains(&i) {
                let m = format!(
                    "`{name}` is the key of `{0}`, which says what row it is: add another row, \
                     and remove this one with `-{0}[…]`",
                    rel.name
                );
                return Err(Error::at(what.pos, m));
            }
            let this = match &**of {
                Term::At(at) if at.name == rel.name => (**at).clone(),
                of => atom(&rel.name, vec![arg(None, of.clone(), what.pos)], what.pos),
            };
            let new = arg(Some(name), a.to.clone(), a.pos);
            let Some((first, new_ones)) = &mut row else {
                row = Some((this, vec![new]));
                continue;
            };
            if *first != this {
                let [a, b] = [&*first, &this].map(|r| show(&Term::At(Box::new(r.clone()))));
                let m = format!(
                    "this changes `{a}` and `{b}` at once: write a statement for each, where the \
                     second one sees what the first one did. Or let a name stand for both, as in \
                     `E.pay := V :- (E = …, V = … or E = …, V = …)`, with each side in brackets"
                );
                return Err(Error::at(what.pos, m));
            }
            if new_ones.iter().any(|n| n.column.as_ref() == Some(name)) {
                return Err(Error::at(what.pos, format!("`{name}` is given twice")));
            }
            new_ones.push(new);
        }
        let Some((at, new)) = row else {
            return Err(Error::at(Pos::default(), "nothing to change"));
        };
        let (own, keys) = self.own_key(&look, &at)?;
        let mut checks = Vec::new();
        // Without conditions, the change itself notices.
        let plain = |a: &Arg| matches!(a.term, Term::Const(_) | Term::Param(_));
        let alone = body.is_empty() && own && keys.iter().chain(&new).all(plain);
        let there = Term::At(Box::new(at.clone()));
        if !alone && !proven(rels, body, &at) {
            let m = format!("there is no `{}`", show(&there));
            checks.push((vec![Literal::There(there, at.pos)], m));
        }
        let row = atom(&at.name, keys.into_iter().chain(new).collect(), at.pos);
        self.written(rels, row, body, Some(checks))
    }

    /// `emp[9] := (name: kim, …)`. The `row` has a value for each column.
    pub fn put(
        &self,
        rels: &Rels,
        at: &Atom,
        values: &[Arg],
        body: &[Literal],
    ) -> Result<Plain<Written>> {
        let look = self.look(rels);
        let rel = look.relation(at)?;
        let (own, keys) = self.own_key(&look, at)?;
        if !own {
            let m = format!(
                "this may add a row, so give its key: `{}[{}] := (…)`",
                at.name,
                names_at(rel, &rel.key)
            );
            return Err(Error::at(at.pos, m));
        }
        let mut given = BTreeSet::new();
        for v in values {
            let name = v.column.as_deref().unwrap_or_default();
            let Some(i) = rel.cols.iter().position(|c| c.name == name) else {
                let m = format!("`{}` has no column `{name}`", rel.name);
                return Err(Error::at(v.pos, m));
            };
            if rel.key.contains(&i) {
                let m = format!("`{name}` is in the `[…]` already");
                return Err(Error::at(v.pos, m));
            }
            if !given.insert(i) {
                return Err(Error::at(v.pos, format!("`{name}` is given twice")));
            }
        }
        let rest = (0..rel.cols.len()).filter(|i| !given.contains(i) && !rel.key.contains(i));
        let rest: Vec<usize> = rest.collect();
        if !rest.is_empty() {
            let m = format!(
                "this is about all of the row, so give `{}`, too, or `null` for no value. To change \
                 some of it, write `{}.… := …`",
                names_at(rel, &rest),
                show(&Term::At(Box::new(at.clone())))
            );
            return Err(Error::at(at.pos, m));
        }
        let all = keys.into_iter().chain(values.iter().cloned());
        self.written(
            rels,
            atom(&at.name, all.collect(), at.pos),
            body,
            Some(Vec::new()),
        )
    }

    /// `-emp[9]`, or `-E :- E: emp, …`
    pub fn gone(
        &self,
        rels: &Rels,
        gone: &Gone,
        body: &[Literal],
        pos: Pos,
    ) -> Result<Plain<(Atom, Vec<Literal>)>> {
        let thing = match gone {
            Gone::Rows(a) => return self.gone_rows(rels, a, body),
            Gone::Thing(t) => t,
        };
        let look = self.look(rels);
        let at = match thing {
            Term::At(at) => (**at).clone(),
            t => {
                let mut env = Env::new();
                look.learn(body, &mut env);
                let kinds = look.kinds(t, &env).unwrap_or_default();
                let t = show(t);
                let mut kinds = kinds.iter();
                let (Some(of), None) = (kinds.next(), kinds.next()) else {
                    let m = format!("say which row to remove, as in `-emp[{t}]`");
                    return Err(Error::at(pos, m));
                };
                atom(of, vec![arg(None, thing.clone(), pos)], pos)
            }
        };
        let (_, keys) = self.own_key(&look, &at)?;
        let row = atom(&at.name, keys, at.pos);
        let w = self.written(rels, row, body, None)?;
        Ok(Plain {
            it: (w.it.row, w.it.body),
            relies: w.relies,
            notes: w.notes,
        })
    }

    /// The key of `emp[…]` as columns, and whether it was given itself.
    fn own_key(&self, look: &Look, at: &Atom) -> Result<(bool, Vec<Arg>)> {
        let rel = look.relation(at)?;
        let (own, given) = look.key(at)?;
        let name = |i: usize| Some(rel.cols[i].name.as_str());
        let keys = match own {
            true => given
                .into_iter()
                .map(|(i, t)| arg(name(i), t, at.pos))
                .collect(),
            false => {
                let column = |i: &usize| {
                    let what = atom(&rel.cols[*i].name, Vec::new(), at.pos);
                    let of = Term::At(Box::new(at.clone()));
                    arg(name(*i), Term::Dot(of.into(), what.into()), at.pos)
                };
                rel.key.iter().map(column).collect()
            }
        };
        if rel.key.is_empty() {
            let m = format!(
                "`{0}` has no key to say which row to change: remove it with `-{0}(…)`, and add \
                 another",
                rel.name
            );
            return Err(Error::at(at.pos, m));
        }
        Ok((own, keys))
    }

    /// `row` with everything looked up, and the checks that nothing was missing for it. There are
    /// none for a removal, where that means that there is nothing to remove.
    fn written(
        &self,
        rels: &Rels,
        mut row: Atom,
        body: &[Literal],
        checks: Option<Vec<Check>>,
    ) -> Result<Plain<Written>> {
        let known = gives(body, &Names::new());
        let mut all_names = Names::new();
        for a in &row.args {
            let mut names = Names::new();
            vars(&a.term, &mut names);
            all_names.extend(names.iter().cloned());
            if let Some(n) = names.iter().find(|n| !known.contains(*n)) {
                let m = format!(
                    "`{n}` has no value here: say where it comes from, as in `… :- {n}: emp.`"
                );
                return Err(Error::at(a.pos, m));
            }
        }
        let shown = values_in(body);
        let key = |a: &Arg| {
            let col = |i: &usize| a.column.as_ref() == Some(&rels[&row.name].cols[*i].name);
            rels[&row.name].key.iter().any(col)
        };
        let all_there = checks.is_none();
        let mut checks = checks.unwrap_or_default();
        for a in &row.args {
            if all_there || sure(rels, body, &shown, &a.term) {
                continue;
            }
            let value = Term::Var("_value#0".into());
            let has = Literal::Compare(Op::Eq, value, a.term.clone(), a.pos);
            let or = match key(a) {
                true => "",
                false => ", or write `null` if there is to be none",
            };
            let m = format!(
                "`{}` has no value. Leave that out with a condition{or}",
                show(&a.term)
            );
            checks.push((vec![has], m));
        }
        let mut plain = Vec::new();
        for (has, m) in checks {
            let mut all = body.to_vec();
            all.push(Literal::Without(has, row.pos));
            let p = self.question(rels, &all)?;
            plain.push((p.it.0, m));
        }
        let (lower, mut body) = self.lowered(rels, body, None, &mut row.args)?;
        // Only a name, a value or a parameter says what row it is.
        let keys: Vec<bool> = row.args.iter().map(key).collect();
        for (i, a) in row.args.iter_mut().enumerate().filter(|(i, _)| keys[*i]) {
            if let Term::Calc(..) | Term::Call(..) = a.term {
                let name = Term::Var(format!("_key#{i}"));
                let calc = std::mem::replace(&mut a.term, name.clone());
                body.push(Literal::Compare(Op::Eq, name, calc, a.pos));
            }
        }
        let done = lower.done(Written {
            row,
            body,
            checks: plain,
            names: all_names,
        });
        Ok(self.with_rules(done, |w| &w.body))
    }

    fn look<'a>(&'a self, rels: &'a Rels) -> Look<'a> {
        Look {
            things: self,
            rels,
            heads: None,
        }
    }

    /// `body` without lookups, and `head` as well, where `row` has values for names, too.
    fn lowered<'a>(
        &'a self,
        rels: &'a Rels,
        body: &[Literal],
        row: Option<&Atom>,
        head: &mut [Arg],
    ) -> Result<(Lower<'a>, Vec<Literal>)> {
        let mut body = body.to_vec();
        let mut around = outside(&body);
        head.iter().for_each(|a| vars(&a.term, &mut around));
        around.extend(row.map(names_in).unwrap_or_default());
        let mut made = 0;
        let mut own = |g: &mut Group| own_names(g, &around, &mut made);
        each_count(&mut body, &mut own);
        head.iter_mut()
            .for_each(|a| count_in(&mut a.term, &mut own));
        let mut lower = self.lower(rels, &body);
        let done = lower.list(&body, row, head);
        let body = done.map_err(|e| Error {
            message: readable(&e.message),
            ..e
        })?;
        Ok((lower, body))
    }

    fn lower<'a>(&'a self, rels: &'a Rels, all: &[Literal]) -> Lower<'a> {
        let mut asked = Vec::new();
        asked_null(all, &mut asked);
        Lower {
            look: Look {
                things: self,
                rels,
                heads: None,
            },
            levels: Vec::new(),
            made: 0,
            asked,
            relies: Names::new(),
            notes: Vec::new(),
        }
    }

    /// `s` without lookups, and what there is to say about them. It has been accepted before.
    pub fn plain(&self, rels: &Rels, s: &Statement) -> (Statement, Vec<(Pos, String)>) {
        let out = match s {
            Statement::Rule(r) => self.rule(rels, r).map(|p| (Statement::Rule(p.it), p.notes)),
            Statement::Deny(body, pos) => self
                .conditions(rels, body)
                .map(|p| (Statement::Deny(p.it, *pos), p.notes)),
            Statement::Query(body, ask, pos) => self
                .question(rels, body)
                .map(|p| (Statement::Query(p.it.0, ask.clone(), *pos), p.notes)),
            Statement::Set(all, body, _) => self
                .set(rels, all, body)
                .map(|p| (Statement::Update(p.it.row, p.it.body), p.notes)),
            Statement::Put(at, values, body) => self
                .put(rels, at, values, body)
                .map(|p| (Statement::Update(p.it.row, p.it.body), p.notes)),
            Statement::Remove(gone, body, pos) => self
                .gone(rels, gone, body, *pos)
                .map(|p| (Statement::Delete(p.it.0, p.it.1), p.notes)),
            _ => return (s.clone(), Vec::new()),
        };
        out.unwrap_or_else(|_| (s.clone(), Vec::new()))
    }
}

impl<T> Plain<T> {
    fn same(it: T) -> Plain<T> {
        Plain {
            it,
            relies: Names::new(),
            notes: Vec::new(),
        }
    }
}

/// `atom` with `_` for what is to change.
pub(crate) fn key_only(rels: &Rels, atom: &Atom) -> Atom {
    let mut out = atom.clone();
    let Some(rel) = rels.get(&atom.name) else {
        return out;
    };
    for (i, a) in out.args.iter_mut().enumerate() {
        let col = match &a.column {
            Some(c) => rel.cols.iter().position(|x| x.name == *c),
            None => Some(i),
        };
        if !col.is_some_and(|c| rel.key.contains(&c)) {
            a.term = Term::Any;
        }
    }
    out
}

/// Whether the conditions say that this row is there.
fn proven(rels: &Rels, body: &[Literal], at: &Atom) -> bool {
    let [key] = &at.args[..] else { return false };
    let (Some(rel), None) = (rels.get(&at.name), &key.column) else {
        return false;
    };
    body.iter().any(|l| match l {
        Literal::Kind(t, of, _) => *t == key.term && *of == at.name,
        Literal::Is(a) if a.name == at.name && a.path.is_none() => {
            let places = places(rel, a);
            let mut places = places.iter();
            rel.key.len() == 1 && places.any(|p| p.0 == rel.key[0] && p.1.term == key.term)
        }
        _ => false,
    })
}

/// What the conditions look up, and so must have a value.
fn values_in(body: &[Literal]) -> BTreeSet<String> {
    fn of(t: &Term, out: &mut BTreeSet<String>) {
        match t {
            Term::At(a) | Term::Dot(_, a) => {
                out.insert(show(t));
                a.args.iter().for_each(|a| of(&a.term, out));
                if let Term::Dot(t, _) = t {
                    of(t, out);
                }
            }
            Term::Calc(_, a, b) => {
                of(a, out);
                of(b, out);
            }
            Term::Call(_, args) => args.iter().for_each(|t| of(t, out)),
            // What is looked up in there is only about what it counts.
            Term::Of(_) => {}
            Term::Var(_) | Term::Any | Term::Const(_) | Term::Param(_) => {}
        }
    }
    let mut out = BTreeSet::new();
    for l in body {
        match l {
            Literal::Is(a) => a.args.iter().for_each(|a| of(&a.term, &mut out)),
            Literal::Kind(t, ..) => of(t, &mut out),
            Literal::Compare(_, a, b, _) if !is_null(b) => {
                of(a, &mut out);
                of(b, &mut out);
            }
            _ => {}
        }
    }
    out
}

/// Whether `t` has a value in each match of `body`. If in doubt, no.
fn sure(rels: &Rels, body: &[Literal], shown: &BTreeSet<String>, t: &Term) -> bool {
    match t {
        Term::Var(_) | Term::Any | Term::Const(_) | Term::Param(_) => true,
        // These have a zero.
        Term::Of(g) => matches!(g.agg, Agg::Count | Agg::Sum),
        Term::Calc(Arith::Div, ..) | Term::Call(..) => false,
        Term::Calc(_, a, b) => sure(rels, body, shown, a) && sure(rels, body, shown, b),
        t if shown.contains(&show(t)) => true,
        Term::At(_) => false,
        Term::Dot(of, what) => {
            // Only for a row that is there, and only for what every row has.
            let has = |l: &Literal| match l {
                Literal::Kind(t, rel, _) => {
                    let cols = rels.get(rel).map(|r| &r.cols);
                    let mut cols = cols.into_iter().flatten();
                    *t == **of && cols.any(|c| c.name == what.name && !c.nullable)
                }
                _ => false,
            };
            body.iter().any(has)
        }
    }
}

/// Which column of `rel` each argument is for.
fn places<'a>(rel: &Rel, a: &'a Atom) -> Vec<(usize, &'a Arg)> {
    let place = |(i, arg): (usize, &'a Arg)| {
        let i = match &arg.column {
            Some(c) => rel.cols.iter().position(|x| x.name == *c)?,
            None => i,
        };
        (i < rel.cols.len()).then_some((i, arg))
    };
    a.args.iter().enumerate().filter_map(place).collect()
}

fn names_at(rel: &Rel, cols: &[usize]) -> String {
    let names: Vec<&str> = cols.iter().map(|c| rel.cols[*c].name.as_str()).collect();
    names.join(", ")
}

struct Look<'a> {
    things: &'a Things,
    rels: &'a Rels,
    /// While these are still being worked out: `None` stands for "anything".
    heads: Option<&'a BTreeMap<&'a str, Vec<Option<Kinds>>>>,
}

/// Where `E.pay` comes from.
enum Column<'a> {
    Of(&'a Rel, usize),
    /// A property from rules.
    Rule,
}

impl<'a> Look<'a> {
    /// A row of `rel` is one of `rel`, and of what its key refers to.
    fn closure(&self, rel: &str) -> Kinds {
        let mut out = Kinds::new();
        let mut next = Some(rel.to_string());
        while let Some(n) = next.take() {
            let Some(rel) = self.rels.get(&n) else { break };
            if let [k] = rel.key[..] {
                if out.insert(n) {
                    next = rel.cols[k].ty.of.clone();
                }
            }
        }
        out
    }

    fn of_column(&self, rel: &Rel, i: usize) -> Kinds {
        let own = rel.key == [i];
        let of = rel.cols[i].ty.of.as_deref();
        match of.filter(|_| !own) {
            Some(of) => self.closure(of),
            None if own => self.closure(&rel.name),
            None => Kinds::new(),
        }
    }

    fn of_head(&self, name: &str, i: usize) -> Option<Kinds> {
        if let Some(h) = self.heads {
            if let Some(cols) = h.get(name) {
                return cols.get(i).cloned().unwrap_or_else(|| Some(Kinds::new()));
            }
        }
        let cols = self.things.heads.get(name);
        Some(cols.and_then(|c| c.get(i)).cloned().unwrap_or_default())
    }

    /// What a term is the key of, or `None` if we can't say yet.
    fn kinds(&self, t: &Term, env: &Env) -> Option<Kinds> {
        match t {
            Term::Var(v) => env.get(v).cloned().or(match self.heads {
                // It may still come from a rule that we don't know enough about.
                Some(_) => None,
                None => Some(Kinds::new()),
            }),
            Term::At(a) => Some(self.closure(&a.name)),
            Term::Dot(of, what) => match self.column(of, what, env) {
                Ok(Column::Of(rel, i)) => Some(self.of_column(rel, i)),
                Ok(Column::Rule) => self.of_head(&what.name, what.args.len() + 1),
                Err(_) => match self.heads {
                    Some(_) => None,
                    None => Some(Kinds::new()),
                },
            },
            _ => Some(Kinds::new()),
        }
    }

    /// What the conditions say about names. In brackets, only what all sides of an `or` say.
    fn learn(&self, all: &[Literal], env: &mut Env) {
        loop {
            let before = env.clone();
            for l in all {
                match l {
                    Literal::Is(a) => {
                        for (i, arg) in a.args.iter().enumerate() {
                            let Term::Var(v) = &arg.term else { continue };
                            let kinds = match self.rels.get(&a.name) {
                                Some(rel) => {
                                    let at = places(rel, a).into_iter();
                                    let at = at.filter(|p| std::ptr::eq(p.1, arg)).map(|p| p.0);
                                    at.map(|i| self.of_column(rel, i)).next()
                                }
                                None => self.of_head(&a.name, i),
                            };
                            if let Some(kinds) = kinds {
                                env.entry(v.clone()).or_default().extend(kinds);
                            }
                        }
                    }
                    Literal::Kind(Term::Var(v), of, _) => {
                        let kinds = match self.rels.get(of) {
                            Some(rel) if rel.key.len() == 1 => Some(self.closure(of)),
                            Some(rel) if rel.cols.len() == 1 => Some(self.of_column(rel, 0)),
                            Some(_) => None,
                            None => self.of_head(of, 0),
                        };
                        if let Some(kinds) = kinds {
                            env.entry(v.clone()).or_default().extend(kinds);
                        }
                    }
                    Literal::Compare(Op::Eq, a, b, _) => {
                        for (a, b) in [(a, b), (b, a)] {
                            if let (Term::Var(v), Some(kinds)) = (a, self.kinds(b, env)) {
                                env.entry(v.clone()).or_default().extend(kinds);
                            }
                        }
                    }
                    // The names are the same ones in there.
                    Literal::Top(t) => self.learn(&t.inside, env),
                    Literal::Group(_, g) if !g.per.is_empty() => {
                        let mut own = Env::new();
                        self.learn(&g.inside, &mut own);
                        for (v, kinds) in own.into_iter().filter(|(v, _)| g.per.contains(v)) {
                            env.entry(v).or_default().extend(kinds);
                        }
                    }
                    Literal::Or(sides, _) => {
                        let mut each = sides.iter().map(|s| {
                            let mut env = env.clone();
                            self.learn(s, &mut env);
                            env
                        });
                        let Some(first) = each.next() else { continue };
                        let all = each.fold(first, |mut a, b| {
                            a.retain(|v, _| b.contains_key(v));
                            for (v, kinds) in &mut a {
                                kinds.retain(|k| b[v].contains(k));
                            }
                            a
                        });
                        for (v, kinds) in all {
                            env.entry(v).or_default().extend(kinds);
                        }
                    }
                    _ => {}
                }
            }
            if *env == before {
                return;
            }
        }
    }

    fn relation(&self, a: &Atom) -> Result<&'a Rel> {
        let name = &a.name;
        match self.rels.get(name) {
            Some(rel) if !rel.key.is_empty() || self.things.uniques.contains_key(name) => Ok(rel),
            _ if self.things.heads.contains_key(name) => {
                let m = format!(
                    "`{name}` comes from rules, so it has no key to look a row up by: write \
                     `{name}(…)`"
                );
                Err(Error::at(a.pos, m))
            }
            _ => Err(Error::at(a.pos, format!("unknown relation `{name}`"))),
        }
    }

    /// Which columns `emp[…]` gives, and whether they are the key.
    fn key(&self, a: &Atom) -> Result<(bool, Vec<(usize, Term)>)> {
        let rel = self.relation(a)?;
        let names = |cols: &[usize]| names_at(rel, cols);
        if a.args.iter().all(|a| a.column.is_none()) {
            if rel.key.is_empty() {
                let m = format!(
                    "`{0}` has no key: name the columns of a `unique`, as in `{0}[email: E]`",
                    a.name
                );
                return Err(Error::at(a.pos, m));
            }
            if rel.key.len() != a.args.len() {
                let m = format!("the key of `{}` is `{}`", a.name, names(&rel.key));
                return Err(Error::at(a.pos, m));
            }
            let terms = a.args.iter().map(|a| a.term.clone());
            return Ok((true, rel.key.iter().copied().zip(terms).collect()));
        }
        let mut out = Vec::new();
        for arg in &a.args {
            let col = arg.column.as_deref().unwrap_or_default();
            let Some(i) = rel.cols.iter().position(|c| c.name == col) else {
                let m = format!("`{}` has no column `{col}`", a.name);
                return Err(Error::at(arg.pos, m));
            };
            if out.iter().any(|o: &(usize, Term)| o.0 == i) {
                return Err(Error::at(arg.pos, format!("`{col}` is given twice")));
            }
            out.push((i, arg.term.clone()));
        }
        let given: BTreeSet<usize> = out.iter().map(|o| o.0).collect();
        if rel.key.len() == out.len() && rel.key.iter().all(|k| given.contains(k)) {
            return Ok((true, out));
        }
        let same = |u: &&Vec<String>| {
            let all = u
                .iter()
                .filter_map(|c| rel.cols.iter().position(|x| x.name == *c));
            all.collect::<BTreeSet<_>>() == given
        };
        let uniques = self.things.uniques.get(&a.name);
        if uniques.into_iter().flatten().any(|u| same(&u)) {
            return Ok((false, out));
        }
        let cols: Vec<usize> = given.into_iter().collect();
        let m = format!(
            "several rows of `{0}` may have the same `{1}`: use all columns of its key or of a \
             `unique`, or write `{0}(…)` for all that match",
            a.name,
            names(&cols)
        );
        Err(Error::at(a.pos, m))
    }

    fn column(&self, of: &Term, what: &Atom, env: &Env) -> Result<Column<'a>> {
        let name = &what.name;
        let find = |rel: &'a Rel| {
            let at = rel.cols.iter().position(|c| c.name == *name);
            at.map(|i| (rel, i))
        };
        let kinds = match of {
            Term::At(a) => {
                let rel = self.relation(a)?;
                if let Some((rel, i)) = find(rel) {
                    return self.no_keys(what).map(|()| Column::Of(rel, i));
                }
                self.closure(&a.name)
            }
            // Not known yet is as good as not known here.
            of => self.kinds(of, env).unwrap_or_default(),
        };
        let mut found: Vec<(&Rel, usize)> = Vec::new();
        found.extend(kinds.iter().filter_map(|k| find(self.rels.get(k)?)));
        match found.as_slice() {
            [(rel, i)] => {
                self.no_keys(what)?;
                Ok(Column::Of(rel, *i))
            }
            [(a, _), (b, _), ..] => {
                let of = show(of);
                let m = format!(
                    "`{of}` is one of `{0}` and of `{1}`, and both have a column `{name}`: write \
                     `{0}[{of}].{name}` or `{1}[{of}].{name}`",
                    a.name, b.name
                );
                Err(Error::at(what.pos, m))
            }
            [] if self.things.properties.contains(name) => Ok(Column::Rule),
            [] => {
                let of = show(of);
                let m = match kinds.first() {
                    Some(k) => {
                        format!("`{k}` has no column `{name}`, and there is no such property")
                    }
                    None => format!(
                        "what is `{of}`? To look up `{of}.{name}`, say it with a condition such \
                         as `{of}: emp`"
                    ),
                };
                Err(Error::at(what.pos, m))
            }
        }
    }

    fn no_keys(&self, what: &Atom) -> Result<()> {
        match what.args.is_empty() {
            true => Ok(()),
            false => {
                let m = format!("`{}` is a column: write it without `[…]`", what.name);
                Err(Error::at(what.pos, m))
            }
        }
    }
}

/// What is looked up in a list of conditions already.
struct Row {
    rel: String,
    key: Vec<(usize, Term)>,
    /// Its condition.
    at: usize,
}

#[derive(Default)]
struct Level {
    env: Env,
    /// The names that have a value here without lookups giving them one.
    known: Names,
    rows: Vec<Row>,
    /// With empty places for what isn't done yet.
    out: Vec<Vec<Literal>>,
}

struct Lower<'a> {
    look: Look<'a>,
    /// The innermost one last.
    levels: Vec<Level>,
    made: usize,
    /// The columns whose `is null` the statement asks for somewhere.
    asked: Vec<String>,
    relies: Names,
    notes: Vec<(Pos, String)>,
}

impl Lower<'_> {
    fn done<T>(self, it: T) -> Plain<T> {
        let mut notes = self.notes;
        notes.dedup();
        Plain {
            it,
            relies: self.relies,
            notes,
        }
    }

    fn top(&mut self) -> &mut Level {
        if self.levels.is_empty() {
            self.levels.push(Level::default());
        }
        let last = self.levels.len() - 1;
        &mut self.levels[last]
    }

    fn put(&mut self, l: Literal) -> usize {
        let top = self.top();
        top.out.push(vec![l]);
        top.out.len() - 1
    }

    fn fresh(&mut self, name: &str) -> Term {
        self.made += 1;
        let plain = |c: char| if "#`\"".contains(c) { '?' } else { c };
        let name: String = name.chars().map(plain).collect();
        Term::Var(format!("_{name}#{}", self.made))
    }

    /// The conditions of one list, and the terms that a head takes from it.
    fn list(
        &mut self,
        all: &[Literal],
        row: Option<&Atom>,
        head: &mut [Arg],
    ) -> Result<Vec<Literal>> {
        let mut whole: Vec<Literal> = row.map(|a| Literal::Is(a.clone())).into_iter().collect();
        whole.extend(all.iter().cloned());
        let mut level = Level::default();
        if let Some(up) = self.levels.last() {
            level.env = up.env.clone();
            level.known = up.known.clone();
        }
        self.look.learn(&whole, &mut level.env);
        level.known = gives(&whole, &level.known);
        self.levels.push(level);

        let bracket = |l: &Literal| match l {
            Literal::Without(..) | Literal::Or(..) => true,
            // Its lookups belong under the `not`.
            Literal::Not(a) => in_atom(a),
            _ => false,
        };
        // First what gives rows that others can use.
        let simple = |l: &Literal| match l {
            Literal::Is(a) => !in_atom(a),
            Literal::Kind(t, ..) => !in_term(t),
            _ => false,
        };
        // Each keeps its place, for the errors to be about the first mistake, and for the plan.
        let first = self.top().out.len();
        self.top().out.extend(all.iter().map(|_| Vec::new()));
        for turn in 0..3 {
            for (i, l) in all.iter().enumerate() {
                let when = match l {
                    l if simple(l) => 0,
                    l if bracket(l) => 2,
                    _ => 1,
                };
                if when != turn {
                    continue;
                }
                let n = self.top().out.len();
                self.literal(l, first + i)?;
                debug_assert!(turn > 0 || self.top().out.len() == n);
            }
            if turn == 1 {
                for a in head.iter_mut() {
                    a.term = self.term(&a.term)?;
                }
            }
        }
        let level = self.levels.pop().unwrap_or_default();
        // What was looked up comes last, and finds the value it needs before it.
        Ok(level.out.into_iter().flatten().collect())
    }

    /// Remember that the condition at `at` has the row with this key.
    fn note_row(&mut self, a: &Atom, at: usize) {
        let Some(rel) = self.look.rels.get(&a.name) else {
            return;
        };
        if a.path.is_some() || rel.key.is_empty() {
            return;
        }
        let places = places(rel, a);
        let mut key = Vec::new();
        for k in &rel.key {
            match places.iter().find(|p| p.0 == *k).map(|p| &p.1.term) {
                Some(t @ (Term::Var(_) | Term::Const(_) | Term::Param(_))) => {
                    key.push((*k, t.clone()));
                }
                _ => return,
            }
        }
        let rel = a.name.clone();
        self.top().rows.push(Row { rel, key, at });
    }

    /// `l`, without lookups, goes to its place `at`.
    fn literal(&mut self, l: &Literal, at: usize) -> Result<()> {
        let new = match l {
            Literal::Is(a) => {
                let a = self.atom(a)?;
                self.note_row(&a, at);
                Literal::Is(a)
            }
            Literal::Kind(t, of, pos) => {
                if !matches!(
                    t,
                    Term::Var(_) | Term::Param(_) | Term::At(_) | Term::Dot(..)
                ) {
                    let m = format!("write a name before `: {of}`, or ask for `{of}[…]`");
                    return Err(Error::at(*pos, m));
                }
                let t = self.term(t)?;
                let a = self.kind(t, of, *pos)?;
                self.note_row(&a, at);
                Literal::Is(a)
            }
            Literal::Not(a) if in_atom(a) => {
                // As for any other, though the lookups make a bracket of it.
                let known = &self.top().known;
                let own = a.args.iter().find(|a| match &a.term {
                    Term::Var(v) => !known.contains(v),
                    _ => false,
                });
                if let Some(own) = own {
                    let m = format!(
                        "`{}` appears only under `not`: use `_` for \"any value\", or bind it in \
                         another condition",
                        show(&own.term)
                    );
                    return Err(Error::at(own.pos, m));
                }
                let inside = vec![Literal::Is(a.clone())];
                Literal::Without(self.list(&inside, None, &mut [])?, a.pos)
            }
            Literal::Not(_) => l.clone(),
            Literal::Compare(Op::Eq, t @ Term::Dot(..), null, pos) if is_null(null) => {
                self.null(t, *pos)?
            }
            Literal::Compare(op, a, b, pos) => {
                let a = self.term(a)?;
                Literal::Compare(*op, a, self.term(b)?, *pos)
            }
            Literal::There(Term::At(a), pos) => {
                // Always a condition of its own, so that a list never ends up empty.
                let (_, keys) = self.look.key(a)?;
                let rel = a.name.clone();
                let keys = self.keys(a, keys)?;
                let a = self.row(&rel, &keys, *pos);
                Literal::Is(a)
            }
            Literal::There(t, pos) => {
                let m = match t {
                    Term::Dot(..) => format!(
                        "`{0}` alone says nothing: compare it, or write `not ({0} is null)` if it \
                         is enough that there is one",
                        show(t)
                    ),
                    _ => format!("`{}` alone says nothing: compare it", show(t)),
                };
                return Err(Error::at(*pos, m));
            }
            Literal::Without(inside, pos) => {
                self.maybe_empty(inside, *pos);
                Literal::Without(self.list(inside, None, &mut [])?, *pos)
            }
            Literal::Or(sides, pos) => {
                let mut out = Vec::new();
                for s in sides {
                    out.push(self.list(s, None, &mut [])?);
                }
                Literal::Or(out, *pos)
            }
            // Nothing stands around these.
            Literal::Group(n, g) => {
                if let Some(n) = g.shared.iter().find(|n| !g.per.contains(*n)) {
                    let m = format!(
                        "`{n}` may have several values for each `{0}`: only that and the result \
                         are there after `per {0}`",
                        g.per.join(", ")
                    );
                    return Err(Error::at(g.pos, m));
                }
                let up = std::mem::take(&mut self.levels);
                let g = self.group(g)?;
                self.levels = up;
                Literal::Group(n.clone(), Box::new(g))
            }
            Literal::Top(t) => {
                let up = std::mem::take(&mut self.levels);
                let mut by = [arg(None, t.by.clone(), t.pos)];
                let inside = self.list(&t.inside, None, &mut by)?;
                self.levels = up;
                let [by] = by;
                Literal::Top(Box::new(Top {
                    inside,
                    by: by.term,
                    ..(**t).clone()
                }))
            }
        };
        self.top().out[at].push(new);
        Ok(())
    }

    /// `not (50 <= E.pay <= 100)` holds for those without a pay. That may be meant or not.
    fn maybe_empty(&mut self, inside: &[Literal], pos: Pos) {
        let mut env = self.top().env.clone();
        self.look.learn(inside, &mut env);
        for l in inside {
            let Literal::Compare(_, a, b, _) = l else {
                continue;
            };
            for t in [a, b] {
                let Term::Dot(of, what) = t else { continue };
                let col = self.look.column(of, what, &env);
                let empty = matches!(col, Ok(Column::Of(rel, i)) if rel.cols[i].nullable);
                let t = show(t);
                // If `of` has no value outside, this is about rows of the inside.
                let mut names = Names::new();
                vars(of, &mut names);
                let outside = names.is_subset(&self.top().known);
                if empty && outside && !self.asked.contains(&t) && !self.has_value(&t) {
                    let m = format!(
                        "this holds if `{t}` is empty, too. If that is meant, add it: \
                         `({t} is null or not (…))`. If not, write `not ({t} is null)` beside it"
                    );
                    self.notes.push((pos, m));
                }
            }
        }
    }

    /// Whether some condition around here wants this column to have a value.
    fn has_value(&self, t: &str) -> bool {
        let has = |l: &Literal| {
            let names = names_of(l);
            let mut names = names.iter();
            names.any(|n| written(n) == Some(t))
        };
        self.levels.iter().any(|l| l.out.iter().flatten().any(has))
    }

    fn atom(&mut self, a: &Atom) -> Result<Atom> {
        let mut out = a.clone();
        for a in &mut out.args {
            a.term = self.term(&a.term)?;
        }
        Ok(out)
    }

    /// `E: emp`
    fn kind(&mut self, t: Term, of: &str, pos: Pos) -> Result<Atom> {
        let err = |m: String| Err(Error::at(pos, m));
        let Some(rel) = self.look.rels.get(of) else {
            return match self.look.things.heads.get(of).map(Vec::len) {
                Some(1) => Ok(atom(of, vec![arg(None, t, pos)], pos)),
                Some(n) => err(format!(
                    "`{of}` has {n} columns, so write `{of}(…)`: only one that lists things can \
                     stand after `:`"
                )),
                None => err(format!("unknown relation `{of}`")),
            };
        };
        let col = match (&rel.key[..], rel.cols.len()) {
            ([k], _) => *k,
            ([], 1) => 0,
            ([], _) => {
                return err(format!("`{of}` has no key, so write `{of}(…)`"));
            }
            (_, _) => {
                return err(format!(
                    "the key of `{of}` has several columns, so one name can't stand for its \
                     rows: write `{of}(…)`"
                ));
            }
        };
        let col = Some(rel.cols[col].name.as_str());
        Ok(atom(of, vec![arg(col, t, pos)], pos))
    }

    /// `E.pay is null`: there is a row, and it has no value.
    fn null(&mut self, t: &Term, pos: Pos) -> Result<Literal> {
        let Term::Dot(of, what) = t else {
            return Err(Error::at(pos, "only a column can be null"));
        };
        let env = self.top().env.clone();
        match self.look.column(of, what, &env)? {
            Column::Of(rel, i) => {
                let c = &rel.cols[i];
                if !c.nullable {
                    let m = format!(
                        "`{0}.{1}` always has a value: only a column with a `?` after its type \
                         can be null",
                        rel.name, c.name
                    );
                    return Err(Error::at(pos, m));
                }
                let name = rel.name.clone();
                let keys = self.base(&name, of, what.pos)?;
                let mut a = self.row(&name, &keys, pos);
                a.args
                    .push(arg(Some(&c.name), Term::Const(Value::Null), pos));
                Ok(Literal::Is(a))
            }
            Column::Rule => {
                let mut args = self.property_args(of, what)?;
                args.push(arg(None, Term::Any, pos));
                Ok(Literal::Not(atom(&what.name, args, pos)))
            }
        }
    }

    /// `t` without lookups, which are conditions beside it now.
    fn term(&mut self, t: &Term) -> Result<Term> {
        Ok(match t {
            t if !in_term(t) => t.clone(),
            Term::Calc(op, a, b) => {
                let a = self.term(a)?;
                Term::Calc(*op, a.into(), self.term(b)?.into())
            }
            Term::Call(f, args) => {
                let args: Result<_> = args.iter().map(|t| self.term(t)).collect();
                Term::Call(*f, args?)
            }
            Term::At(a) => self.thing(a)?,
            Term::Of(g) if !g.per.is_empty() => {
                let m = "`per` stands beside the conditions of a question or a rule, as in \
                         `N = count(P) per V`";
                return Err(Error::at(g.pos, m));
            }
            Term::Of(g) => {
                let known = &self.top().known;
                if let Some(n) = g.shared.iter().find(|n| !known.contains(*n)) {
                    let m = format!(
                        "`{n}` has no value outside of this `{}(… | …)`: say there what it is, as \
                         in `{n}: emp`, or give it another name in here",
                        g.agg.name()
                    );
                    return Err(Error::at(g.pos, m));
                }
                let name = show(t);
                let g = self.group(g)?;
                let v = self.fresh(&name);
                if let Term::Var(v) = &v {
                    self.put(Literal::Group(v.clone(), Box::new(g)));
                }
                v
            }
            Term::Dot(of, what) => {
                let env = self.top().env.clone();
                match self.look.column(of, what, &env)? {
                    Column::Of(rel, i) => {
                        let (name, name_of) = (rel.name.clone(), show(t));
                        let keys = self.base(&name, of, what.pos)?;
                        self.value(&name, &keys, i, &name_of, what.pos)
                    }
                    Column::Rule => self.property(of, what, &show(t))?,
                }
            }
            t => t.clone(),
        })
    }

    fn group(&mut self, g: &Group) -> Result<Group> {
        let mut what: Vec<Arg> = Vec::new();
        what.extend(g.what.iter().map(|t| arg(None, t.clone(), g.pos)));
        let inside = self.list(&g.inside, None, &mut what)?;
        Ok(Group {
            what: what.into_iter().map(|a| a.term).collect(),
            inside,
            ..g.clone()
        })
    }

    /// The key of `emp[…]`, which has to be there.
    fn thing(&mut self, a: &Atom) -> Result<Term> {
        let rel = self.look.relation(a)?;
        let [k] = rel.key[..] else {
            let m = format!(
                "a row of `{0}` can't be a value, since its key isn't one column: use one of its \
                 columns, as in `{1}.{2}`",
                a.name,
                show(&Term::At(Box::new(a.clone()))),
                rel.cols.last().map_or("", |c| &c.name)
            );
            return Err(Error::at(a.pos, m));
        };
        let (own, keys) = self.look.key(a)?;
        let keys = self.keys(a, keys)?;
        if !own {
            let name = show(&Term::At(Box::new(a.clone())));
            return Ok(self.value(&a.name, &keys, k, &name, a.pos));
        }
        if self.find(&a.name, &keys).is_none() {
            let row = self.row(&a.name, &keys, a.pos);
            let at = self.put(Literal::Is(row.clone()));
            self.note_row(&row, at);
        }
        Ok(keys[0].1.clone())
    }

    /// The columns that say which row of `rel` is meant by `of`.
    fn base(&mut self, rel: &str, of: &Term, pos: Pos) -> Result<Vec<(usize, Term)>> {
        if let Term::At(a) = of {
            if a.name == rel {
                let (_, keys) = self.look.key(a)?;
                return self.keys(a, keys);
            }
        }
        let t = self.term(of)?;
        self.needs_value(of, pos)?;
        let key = self.look.rels.get(rel).map_or(0, |r| r.key[0]);
        Ok(vec![(key, t)])
    }

    /// What stands in `emp[…]`, and what we rely on if that isn't the key.
    fn keys(&mut self, a: &Atom, keys: Vec<(usize, Term)>) -> Result<Vec<(usize, Term)>> {
        let rel = self.look.relation(a)?;
        let given: BTreeSet<usize> = keys.iter().map(|k| k.0).collect();
        if given != rel.key.iter().copied().collect() {
            let all = self.look.things.uniques.get(&a.name);
            let same = |u: &&Vec<String>| {
                u.len() == given.len() && given.iter().all(|g| u.contains(&rel.cols[*g].name))
            };
            if let Some(u) = all.into_iter().flatten().find(same) {
                self.relies.insert(unique_text(&a.name, u));
            }
        }
        let mut out = Vec::new();
        for (i, t) in keys {
            self.needs_value(&t, a.pos)?;
            let new = self.simple(&t, a.pos)?;
            out.push((i, new));
        }
        Ok(out)
    }

    /// `t` as something that can stand in a relation.
    fn simple(&mut self, t: &Term, pos: Pos) -> Result<Term> {
        let new = self.term(t)?;
        if !matches!(new, Term::Calc(..) | Term::Call(..)) {
            return Ok(new);
        }
        let v = self.fresh(&show(t));
        self.put(Literal::Compare(Op::Eq, v.clone(), new, pos));
        Ok(v)
    }

    /// Without this check, `emp[X].pay > 5` would go through all of `emp` for X.
    fn needs_value(&mut self, t: &Term, pos: Pos) -> Result<()> {
        let mut names = Names::new();
        vars(t, &mut names);
        let known = &self.top().known;
        match names.iter().find(|n| !known.contains(*n)) {
            None => Ok(()),
            Some(n) => {
                let m = format!(
                    "`{n}` has no value here, and a lookup needs one: to go through all rows, add \
                     a condition such as `{n}: emp`"
                );
                Err(Error::at(pos, m))
            }
        }
    }

    fn row(&self, rel: &str, keys: &[(usize, Term)], pos: Pos) -> Atom {
        let cols = self.look.rels.get(rel).map(|r| &r.cols);
        let name = |i: usize| cols.and_then(|c| c.get(i)).map(|c| c.name.as_str());
        let args = keys.iter().map(|(i, t)| arg(name(*i), t.clone(), pos));
        atom(rel, args.collect(), pos)
    }

    /// The nearest condition that has this row, with its level.
    fn find(&self, rel: &str, keys: &[(usize, Term)]) -> Option<(usize, usize)> {
        let levels = self.levels.iter().enumerate().rev();
        levels.into_iter().find_map(|(n, level)| {
            let same = |r: &&Row| {
                r.rel == rel && r.key.len() == keys.len() && keys.iter().all(|k| r.key.contains(k))
            };
            level.rows.iter().find(same).map(|r| (n, r.at))
        })
    }

    /// What that row has in column `i`. Without a value, the list it stands in has no match.
    fn value(&mut self, rel: &str, keys: &[(usize, Term)], i: usize, name: &str, pos: Pos) -> Term {
        if let Some((_, t)) = keys.iter().find(|k| k.0 == i) {
            // The row still has to be there.
            let t = t.clone();
            if self.find(rel, keys).is_none() {
                self.add_row(rel, keys, pos);
            }
            return t;
        }
        let of = self.look.rels.get(rel);
        let nullable = of.is_some_and(|r| r.cols[i].nullable);
        for n in (0..self.levels.len()).rev() {
            let rows = self.levels[n].rows.iter().filter(|r| {
                r.rel == rel && r.key.len() == keys.len() && keys.iter().all(|k| r.key.contains(k))
            });
            let places_of: Vec<usize> = rows.map(|r| r.at).collect();
            for at in places_of {
                let Some(Literal::Is(a)) = self.levels[n].out[at].first() else {
                    continue;
                };
                let has = of.and_then(|r| {
                    let p = places(r, a);
                    p.iter().find(|p| p.0 == i).map(|p| p.1.term.clone())
                });
                match has {
                    Some(t @ (Term::Var(_) | Term::Param(_))) => return t,
                    Some(Term::Const(c)) if c != Value::Null => return Term::Const(c),
                    Some(Term::Any) | None if n + 1 == self.levels.len() || !nullable => {
                        let v = self.fresh(name);
                        self.widen(n, at, rel, i, v.clone(), pos);
                        return v;
                    }
                    _ => {}
                }
            }
        }
        let v = self.fresh(name);
        let at = self.add_row(rel, keys, pos);
        let n = self.levels.len() - 1;
        self.widen(n, at, rel, i, v.clone(), pos);
        v
    }

    fn add_row(&mut self, rel: &str, keys: &[(usize, Term)], pos: Pos) -> usize {
        let row = self.row(rel, keys, pos);
        let at = self.put(Literal::Is(row));
        let (rel, key) = (rel.to_string(), keys.to_vec());
        self.top().rows.push(Row { rel, key, at });
        at
    }

    /// Give the condition at `at` a value for column `i`.
    fn widen(&mut self, level: usize, at: usize, rel: &str, i: usize, v: Term, pos: Pos) {
        let Some(rel) = self.look.rels.get(rel) else {
            return;
        };
        let Some(Literal::Is(a)) = self.levels[level].out[at].first_mut() else {
            return;
        };
        // With names, so that there can be more. A `_` by its place would say more then.
        if a.args.iter().any(|a| a.column.is_none()) {
            for (i, arg) in a.args.iter_mut().enumerate() {
                arg.column = rel.cols.get(i).map(|c| c.name.clone());
            }
            a.args.retain(|a| a.term != Term::Any);
        }
        let name = &rel.cols[i].name;
        match a.args.iter_mut().find(|a| a.column.as_ref() == Some(name)) {
            Some(a) => a.term = v,
            None => a.args.push(arg(Some(name), v, pos)),
        }
    }

    fn property_args(&mut self, of: &Term, what: &Atom) -> Result<Vec<Arg>> {
        self.needs_value(of, what.pos)?;
        let t = self.simple(of, what.pos)?;
        let mut args = vec![arg(None, t, what.pos)];
        for a in &what.args {
            if let Some(c) = &a.column {
                let m = format!(
                    "`{}` is a property, and its keys have no names: leave out `{c}:`",
                    what.name
                );
                return Err(Error::at(a.pos, m));
            }
            self.needs_value(&a.term, a.pos)?;
            let t = self.simple(&a.term, a.pos)?;
            args.push(arg(None, t, a.pos));
        }
        let want = self.look.things.heads.get(&what.name).map_or(2, Vec::len);
        if args.len() + 1 != want {
            let m = match want {
                2 => format!("`{0}` has no key of its own: write `.{0}`", what.name),
                n => format!("`{0}` needs {1} values in `[…]`", what.name, n - 2),
            };
            return Err(Error::at(what.pos, m));
        }
        Ok(args)
    }

    fn property(&mut self, of: &Term, what: &Atom, name: &str) -> Result<Term> {
        let mut args = self.property_args(of, what)?;
        self.relies.insert(one_value(&what.name));
        let key: Vec<(usize, Term)> = args.iter().map(|a| a.term.clone()).enumerate().collect();
        // It may give none, so only what stands beside it is sure to be there.
        for n in (0..self.levels.len()).rev() {
            let same = |r: &&Row| r.rel == what.name && r.key == key;
            let Some(at) = self.levels[n].rows.iter().find(same).map(|r| r.at) else {
                continue;
            };
            if let Some(Literal::Is(a)) = self.levels[n].out[at].first() {
                if let Some(a) = a.args.last() {
                    return Ok(a.term.clone());
                }
            }
        }
        let v = self.fresh(name);
        args.push(arg(None, v.clone(), what.pos));
        let at = self.put(Literal::Is(atom(&what.name, args, what.pos)));
        let rel = what.name.clone();
        self.top().rows.push(Row { rel, key, at });
        Ok(v)
    }
}
