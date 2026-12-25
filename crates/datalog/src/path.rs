// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! `parent+(A, B)`: one or more steps of `parent`. `parent*` also takes none, for every value that
//! is on one side of a step.
//!
//! Each becomes a relation of its own, with these rules, and nothing after
//! this knows about paths:
//!
//! ```prolog
//! parent+(A, B) :- parent(A, B).
//! parent+(A, C) :- parent+(A, B), parent(B, C).
//!
//! parent*(A, A) :- parent(A, B).
//! parent*(B, B) :- parent(A, B).
//! parent*(A, C) :- parent*(A, B), parent(B, C).
//! ```
//!
//! A row that leads nowhere, with a null, is no step. So whether something is in `parent*` only
//! depends on the pairs, and not on how they are declared.

use std::collections::BTreeMap;

use crate::ast::{Arg, Atom, Literal, Path, Rule, Term};
use crate::check::Rel;
use crate::error::{Error, Pos, Result};

type Rels = BTreeMap<String, Rel>;

/// Replace the paths in a body, and add the rules they need to `rules`.
pub(crate) fn expand(
    rels: &BTreeMap<String, Rel>,
    body: &mut [Literal],
    rules: &mut BTreeMap<String, Vec<Rule>>,
) -> Result<()> {
    for l in body {
        l.each_atom(&mut |a| match a.path.take() {
            Some(path) => follow(rels, a, path, rules),
            None => Ok(()),
        })?;
    }
    Ok(())
}

fn follow(
    rels: &BTreeMap<String, Rel>,
    a: &mut Atom,
    path: Path,
    rules: &mut BTreeMap<String, Vec<Rule>>,
) -> Result<()> {
    let (name, pos) = (a.name.clone(), a.pos);
    let shown = format!("{name}{}", path.sign());
    let rel = rels.get(&name);
    let [from, to] = a.args.as_slice() else {
        let m = format!("`{shown}` leads from one value to another, so give it two columns");
        return Err(Error::at(pos, m));
    };
    let ends = (from.column.clone(), to.column.clone());
    if let (Some(rel), None) = (rel, &ends.0) {
        if rel.cols.len() != 2 {
            let m = format!(
                "`{name}` has {} columns: name the two to follow, as in `{shown}({}: A, {}: B)`",
                rel.cols.len(),
                rel.cols[0].name,
                rel.cols.last().map_or("", |c| &c.name),
            );
            return Err(Error::at(pos, m));
        }
    }
    let mut key = shown.clone();
    if let (Some(x), Some(y)) = &ends {
        key += &format!("{x}.{y}");
    }
    let step = |x: &str, y: &str| atom(&name, [(&ends.0, x), (&ends.1, y)], pos);
    let own = |x: &str, y: &str| atom(&key, [(&None, x), (&None, y)], pos);

    // What the two columns hold, if the relation is declared.
    let col = |c: &Option<String>, i: usize| {
        let cols = &rel?.cols;
        match c {
            Some(c) => cols.iter().find(|x| x.name == *c),
            None => cols.get(i),
        }
    };

    if let (Some(x), Some(y)) = (col(&ends.0, 0), col(&ends.1, 1)) {
        if x.ty.meet(&y.ty).is_none() {
            let m = format!(
                "`{shown}` can't take a second step: `{}` is {}, but `{}` is {}",
                x.name,
                x.ty.show(),
                y.name,
                y.ty.show()
            );
            return Err(Error::at(pos, m));
        }
    }

    let rule = |head: Atom, body: Vec<Atom>| Rule {
        head,
        body: body.into_iter().map(Literal::Is).collect(),
        property: false,
    };
    let mut out = Vec::new();
    match path {
        Path::Plus => out.push(rule(own("A", "B"), vec![step("A", "B")])),
        Path::Star => {
            // Not `_`, which could be null.
            out.push(rule(own("A", "A"), vec![step("A", "B")]));
            out.push(rule(own("B", "B"), vec![step("A", "B")]));
        }
    }
    out.push(rule(own("A", "C"), vec![own("A", "B"), step("B", "C")]));
    rules.insert(key.clone(), out);

    a.name = key;
    a.args.iter_mut().for_each(|a| a.column = None);
    Ok(())
}

/// Until version 3 of the language, `name*` also had the rows that no step leads to or from, if
/// both columns refer to the same relation, and those with a null on the other side. These are
/// the rules for `new` that say so, or none if `name*` still means the same.
pub(crate) fn old_star(
    rel: &Rel,
    ends: [Option<&str>; 2],
    rels: &Rels,
    new: &str,
) -> Option<String> {
    let col = |c: Option<&str>, i: usize| match c {
        Some(c) => rel.cols.iter().find(|x| x.name == c),
        None => rel.cols.get(i),
    };
    let (from, to) = (col(ends[0], 0)?, col(ends[1], 1)?);
    let (name, x, y) = (&rel.name, &from.name, &to.name);
    let mut out = String::new();
    if from.nullable || to.nullable {
        out += &format!(" {new}(A, A) :- {name}({x}: A). {new}(A, A) :- {name}({y}: A).");
    }
    let of = from.ty.of.as_ref().filter(|_| from.ty.of == to.ty.of);
    if let Some((of, [k])) = of.and_then(|r| rels.get(r)).map(|r| (r, r.key.as_slice())) {
        out += &format!(" {new}(A, A) :- {}({}: A).", of.name, of.cols[*k].name);
    }
    (!out.is_empty()).then(|| format!("{new}(A, B) :- {name}*({x}: A, {y}: B).{out}"))
}

/// `name+(_, _)`, to have the rules made.
pub(crate) fn any_path(name: &str, path: Path, pos: Pos) -> Literal {
    let mut a = atom(name, [(&None, "_"), (&None, "_")], pos);
    a.path = Some(path);
    Literal::Is(a)
}

fn atom(name: &str, args: [(&Option<String>, &str); 2], pos: Pos) -> Atom {
    let arg = |(column, v): (&Option<String>, &str)| Arg {
        column: column.clone(),
        agg: None,
        term: match v {
            "_" => Term::Any,
            v => Term::Var(v.into()),
        },
        pos,
    };
    Atom {
        name: name.to_string(),
        path: None,
        args: args.into_iter().map(arg).collect(),
        pos,
    }
}
