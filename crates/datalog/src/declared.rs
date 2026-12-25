// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! The constraints in a declaration: checked references, `unique` and `{ … }`.
//!
//! ```prolog
//! .rel emp(id: int, pay: int?, boss: emp?, email: text?) key id
//!      unique email { pay is null or 50 <= pay <= 100 }
//! ```
//!
//! Each becomes a constraint like those that a program writes itself, before anything looks at
//! it. So they are checked in the same places, only as far as needed, and at the end of the
//! transaction:
//!
//! ```prolog
//! :- emp(boss: B), not emp(id: B).
//! :- emp(email: E, id: I), emp(email: E, id: J), I < J.
//! :- emp(id: I, pay: P), not (50 <= P <= 100).
//! ```
//!
//! In `{ … }`, a comparison with a column that is empty isn't true. A name in a condition is never
//! null, so the last one is for the rows with a pay. Those without get one of their own, where
//! `pay is null` is true and the others are not. Here, nothing is left of it.

use crate::ast::{Arg, Atom, Literal, Op, Relation, RowCheck, Term, Value};
use crate::check::Rel;
use crate::error::{Error, Pos, Result};
use crate::nest::names_of;

/// So many columns of one condition may be empty. Each doubles the cases.
const MOST_EMPTY: usize = 6;

type Constraint = (Vec<Literal>, String);

fn atom(rel: &str, args: Vec<(&str, Term)>, pos: Pos) -> Atom {
    let arg = |(column, term): (&str, Term)| Arg {
        column: Some(column.to_string()),
        agg: None,
        term,
        pos,
    };
    Atom {
        name: rel.to_string(),
        path: None,
        args: args.into_iter().map(arg).collect(),
        pos,
    }
}

fn var(name: impl Into<String>) -> Term {
    Term::Var(name.into())
}

/// Those of `d`, which is `rel` now. Its columns are there.
pub(crate) fn constraints(d: &Relation, rel: &Rel) -> Result<Vec<Constraint>> {
    let mut out = Vec::new();
    if d.is_checked() {
        out.extend(references(d, rel));
    }
    for cols in &d.unique {
        out.push(unique(d, rel, cols));
    }
    for c in &d.checks {
        rows(d, rel, c, &mut out)?;
    }
    Ok(out)
}

fn references(d: &Relation, rel: &Rel) -> Vec<Constraint> {
    let one = |(decl, c): (&crate::ast::Column, &crate::check::Col)| {
        let (from, to, key) = (c.name.as_str(), decl.ty.as_str(), c.target.as_deref()?);
        let body = vec![
            Literal::Is(atom(&d.name, vec![(from, var(from))], decl.pos)),
            Literal::Not(atom(to, vec![(key, var(from))], decl.pos)),
        ];
        Some((body, format!("`{}.{from}` refers to `{to}`", d.name)))
    };
    d.columns.iter().zip(&rel.cols).filter_map(one).collect()
}

/// The name of that constraint.
pub(crate) fn unique_text(rel: &str, cols: &[String]) -> String {
    format!("`{rel}` has `unique {}`", cols.join(", "))
}

fn unique(d: &Relation, rel: &Rel, cols: &[String]) -> Constraint {
    // What tells two rows apart. It isn't shown apart from the rows.
    let own: Vec<&crate::check::Col> = match rel.key.is_empty() {
        true => rel
            .cols
            .iter()
            .filter(|c| !cols.contains(&c.name))
            .collect(),
        false => rel.key.iter().map(|k| &rel.cols[*k]).collect(),
    };
    // By its place, with a sign that no name has. Made of the columns' names, two of them could be
    // the same, or the same as one in `cols`.
    let name = |side: char, c: &crate::check::Col| var(format!("_#{side}{}", place(rel, &c.name)));
    let row = |side| {
        let same = cols.iter().map(|c| (c.as_str(), var(c.as_str())));
        let other = own.iter().filter(|c| !cols.contains(&c.name));
        let other = other.map(|c| (c.name.as_str(), name(side, c)));
        Literal::Is(atom(&d.name, same.chain(other).collect(), d.pos))
    };
    let differs =
        |op, c: &crate::check::Col| Literal::Compare(op, name('a', c), name('b', c), d.pos);
    let other: Vec<_> = own.iter().filter(|c| !cols.contains(&c.name)).collect();
    let differ = match other.as_slice() {
        // Each pair once.
        [c] if c.ty.base.has_order() => differs(Op::Lt, c),
        [c] => differs(Op::Ne, c),
        all => {
            let sides = all.iter().map(|c| vec![differs(Op::Ne, c)]);
            Literal::Or(sides.collect(), d.pos)
        }
    };
    let text = unique_text(&d.name, cols);
    (vec![row('a'), row('b'), differ], text)
}

/// Each condition in the braces on its own, for each choice of columns that are empty.
fn rows(d: &Relation, rel: &Rel, c: &RowCheck, out: &mut Vec<Constraint>) -> Result<()> {
    let text = format!("`{}` has `{}`", d.name, c.text);
    for l in &c.all {
        tests_null(rel, l)?;
        let used = names_of(l);
        let used: Vec<&crate::check::Col> =
            rel.cols.iter().filter(|c| used.contains(&c.name)).collect();
        let maybe: Vec<&str> = used
            .iter()
            .filter(|c| c.nullable)
            .map(|c| c.name.as_str())
            .collect();
        if maybe.len() > MOST_EMPTY {
            let m = format!(
                "more than {MOST_EMPTY} columns of one condition may be empty: split it, with a \
                 comma between the parts"
            );
            return Err(Error::at(c.pos, m));
        }
        for case in 0..1u32 << maybe.len() {
            let empty = |name: &str| {
                let i = maybe.iter().position(|m| *m == name);
                i.is_some_and(|i| case & (1 << i) != 0)
            };
            let not = match left(std::slice::from_ref(l), &empty) {
                // Always true for these.
                Some(l) if l.is_empty() => continue,
                Some(l) => Some(Literal::Without(l, c.pos)),
                None => None,
            };
            let keys = rel.key.iter().map(|k| &rel.cols[*k]);
            let others = used
                .iter()
                .copied()
                .filter(|c| !rel.key.contains(&place(rel, &c.name)));
            let args = keys.chain(others).map(|c| {
                let term = match empty(&c.name) {
                    true => Term::Const(Value::Null),
                    false => var(c.name.as_str()),
                };
                (c.name.as_str(), term)
            });
            let row = Literal::Is(atom(&d.name, args.collect(), c.pos));
            out.push((std::iter::once(row).chain(not).collect(), text.clone()));
        }
    }
    Ok(())
}

fn place(rel: &Rel, name: &str) -> usize {
    rel.cols
        .iter()
        .position(|c| c.name == name)
        .unwrap_or(usize::MAX)
}

/// `pay is null`, which the parser writes as a comparison with null.
fn is_null(l: &Literal) -> Option<&String> {
    match l {
        Literal::Compare(Op::Eq, Term::Var(c), Term::Const(Value::Null), _) => Some(c),
        _ => None,
    }
}

/// Only what may be null can be asked for that.
fn tests_null(rel: &Rel, l: &Literal) -> Result<()> {
    match l {
        Literal::Without(all, _) => all.iter().try_for_each(|l| tests_null(rel, l)),
        Literal::Or(sides, _) => sides.iter().flatten().try_for_each(|l| tests_null(rel, l)),
        Literal::Compare(.., pos) => {
            let c = is_null(l).and_then(|c| rel.cols.iter().find(|x| x.name == *c));
            match c.filter(|c| !c.nullable) {
                None => Ok(()),
                Some(c) => {
                    let m = format!(
                        "`{}` always has a value: only a column with a `?` after its type can be \
                         null",
                        c.name
                    );
                    Err(Error::at(*pos, m))
                }
            }
        }
        Literal::Is(_) | Literal::Not(_) | Literal::Kind(..) | Literal::There(..) => Ok(()),
        // The parser refuses these in `{ … }`.
        Literal::Group(..) | Literal::Top(_) => Ok(()),
    }
}

/// What is left of `all` if we know which columns are empty: nothing to check if it's always
/// true, and `None` if it never is.
fn left(all: &[Literal], empty: &dyn Fn(&str) -> bool) -> Option<Vec<Literal>> {
    let mut out = Vec::new();
    for l in all {
        match l {
            Literal::Compare(..) => match is_null(l) {
                Some(c) if empty(c) => {}
                Some(_) => return None,
                None if names_of(l).iter().any(|n| empty(n)) => return None,
                None => out.push(l.clone()),
            },
            Literal::Without(inside, pos) => match left(inside, empty) {
                None => {}
                Some(l) if l.is_empty() => return None,
                Some(l) => out.push(Literal::Without(l, *pos)),
            },
            Literal::Or(sides, pos) => {
                let mut sides: Vec<_> = sides.iter().filter_map(|s| left(s, empty)).collect();
                if sides.iter().any(Vec::is_empty) {
                    continue;
                }
                match sides.len() {
                    0 => return None,
                    1 => out.append(&mut sides.remove(0)),
                    _ => out.push(Literal::Or(sides, *pos)),
                }
            }
            Literal::Is(_)
            | Literal::Not(_)
            | Literal::Kind(..)
            | Literal::There(..)
            | Literal::Group(..)
            | Literal::Top(_) => {
                out.push(l.clone());
            }
        }
    }
    Some(out)
}
