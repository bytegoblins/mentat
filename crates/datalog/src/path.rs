// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! `parent+(A, B)`: one or more steps of `parent`. `parent*` also takes none.
//!
//! Each becomes a relation of its own, with these rules, and nothing after
//! this knows about paths:
//!
//! ```prolog
//! parent+(A, B) :- parent(A, B).
//! parent+(A, C) :- parent+(A, B), parent(B, C).
//! ```

use std::collections::BTreeMap;

use crate::ast::{Arg, Atom, Literal, Path, Rule, Term};
use crate::check::Rel;
use crate::error::{Error, Pos, Result};

/// Replace the paths in a body, and add the rules they need to `rules`.
pub(crate) fn expand(
    rels: &BTreeMap<String, Rel>,
    body: &mut [Literal],
    rules: &mut BTreeMap<String, Vec<Rule>>,
) -> Result<()> {
    for l in body {
        let (Literal::Is(a) | Literal::Not(a)) = l else {
            continue;
        };
        if let Some(path) = a.path.take() {
            follow(rels, a, path, rules)?;
        }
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
    let mut nodes = None;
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
        if x.ty.of == y.ty.of {
            nodes = x.ty.of.as_ref().and_then(|r| rels.get(r));
        }
    }

    let rule = |head: Atom, body: Vec<Atom>| Rule {
        head,
        body: body.into_iter().map(Literal::Is).collect(),
    };
    let mut out = Vec::new();
    match path {
        Path::Plus => out.push(rule(own("A", "B"), vec![step("A", "B")])),
        Path::Star => {
            out.push(rule(own("A", "A"), vec![step("A", "_")]));
            out.push(rule(own("A", "A"), vec![step("_", "A")]));
            // Also the rows that no step leads to or from.
            if let Some((r, [k])) = nodes.map(|r| (r, r.key.as_slice())) {
                let mut a = atom(&r.name, [(&None, "A"), (&None, "A")], pos);
                a.args.truncate(1);
                a.args[0].column = Some(r.cols[*k].name.clone());
                out.push(rule(own("A", "A"), vec![a]));
            }
        }
    }
    out.push(rule(own("A", "C"), vec![own("A", "B"), step("B", "C")]));
    rules.insert(key.clone(), out);

    a.name = key;
    a.args.iter_mut().for_each(|a| a.column = None);
    Ok(())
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
