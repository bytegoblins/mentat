// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Drawing cases, and making them smaller.

use std::collections::BTreeSet;
use std::ops::ControlFlow;

use ephyra::Source;

use crate::model::{
    each_var, expr_ty, merged_vars, var_of, Agg, Arith, AsOf, Atom, Case, Change, Decl, Def, End,
    Expr, Func, Kind, Lit, Op, Part, Query, Rel, Row, Rule, Step, Steps, Term, Ty, When, BASE, DAY,
    EDGE, FIRST, OLD, V, VARS, WIDE,
};
use crate::reference::columns;

const TEXTS: [&str; 15] = [
    "a",
    "b",
    // Some tables call it equal to `b`.
    "B",
    "c",
    "",
    "null",
    "1",
    "it's",
    "say \"x\"",
    "é|",
    "x\ny",
    "not",
    "ab",
    "ba",
    "abc",
];

/// Large ones, some a step apart, which a real can't tell from each other.
const LARGE: [i64; 10] = [
    i64::MAX,
    i64::MAX - 1,
    i64::MIN,
    i64::MIN + 1,
    1 << 62,
    -(1 << 62),
    (1 << 62) + 1,
    (1 << 53) + 1,
    1 << 32,
    -(1 << 32),
];

fn value(g: &mut Source, big: bool, ty: Ty) -> V {
    match ty {
        Ty::Int if big && g.bool_with(0.25) => V::Int(*g.pick(&LARGE)),
        // Few values, so that joins find something.
        Ty::Int => V::Int(if g.bool_with(0.05) {
            g.int(-3i64..=9)
        } else {
            g.int(0i64..=4)
        }),
        Ty::Real => V::Real(f64::from(g.int(0i32..=6)) / 2.0),
        Ty::Bool => V::Bool(g.bool()),
        Ty::Text => {
            let n = if g.bool_with(0.7) { 3 } else { TEXTS.len() };
            V::Text(TEXTS[g.index(n)].into())
        }
        // Around the end of a year and of a February, and before 1970.
        Ty::Date => {
            let near = [20_818, 20_818, 11_015, -1];
            V::Date(near[g.index(near.len())] + g.int(0i64..=1))
        }
        Ty::Time => {
            let V::Date(day) = value(g, big, Ty::Date) else {
                unreachable!()
            };
            // With half a second, too.
            let halves = [0, 0, 1, 2 * 3600 * 18, 2 * 86_400 - 1];
            V::Time(day * DAY + g.pick(&halves) * 500_000)
        }
        Ty::Uuid => V::Uuid(g.pick(&[0, 0, 1, 1, 0x3a, 0xff]).to_owned()),
        Ty::Bytes => {
            let all: [&[u8]; 5] = [&[], &[0], &[0, 0xff], &[0x61], b"b"];
            V::Bytes(all[g.index(all.len())].to_vec())
        }
    }
}

fn row(g: &mut Source, big: bool, r: usize) -> Row {
    let one = |(i, c): (usize, &(&str, Ty, bool))| {
        if c.2 && g.bool_with(0.25) {
            return V::Null;
        }
        if (r, i) == (WIDE, 3) {
            // Never negative.
            return match value(g, big, Ty::Int) {
                V::Int(i) if i >= 0 => V::Int(i),
                _ => V::Int(g.int(0i64..=4)),
            };
        }
        value(g, big, c.1)
    };
    BASE[r].cols.iter().enumerate().map(one).collect()
}

/// Facts are mostly edges.
fn fact(g: &mut Source, big: bool) -> (usize, Row) {
    let r = [0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 3, 4, 5, 5][g.index(14)];
    (r, row(g, big, r))
}

fn var(g: &mut Source, ty: Ty) -> usize {
    let all: Vec<usize> = (0..VARS.len()).filter(|v| VARS[*v].1 == ty).collect();
    // The first ones more often, to have them meet.
    let n = if g.bool_with(0.8) { 3 } else { all.len() };
    all[g.index(n.min(all.len()))]
}

/// One of `vars` with this type.
fn bound(g: &mut Source, vars: &BTreeSet<usize>, ty: Ty) -> Option<usize> {
    let all: Vec<usize> = vars.iter().copied().filter(|v| VARS[*v].1 == ty).collect();
    (!all.is_empty()).then(|| all[g.index(all.len())])
}

fn vars_of(body: &[Lit]) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    for l in body {
        match l {
            Lit::Is(a) => out.extend(a.args.iter().filter_map(var_of)),
            Lit::Let(v, _) | Lit::Bump { to: v, .. } => {
                out.insert(*v);
            }
            _ => {}
        }
    }
    out
}

/// A relation to read, and maybe a path along it.
fn readable(g: &mut Source, c: &Case, group: usize) -> (Rel, Option<(Steps, bool)>) {
    let defs: Vec<usize> = (0..c.defs.len())
        .filter(|i| c.defs[*i].group < group)
        .collect();
    let rel = if !defs.is_empty() && g.bool_with(0.6) {
        Rel::Def(defs[g.index(defs.len())])
    } else {
        Rel::Base([0, 1, 1, 1, 2, 3, 3, 4, 5, 5][g.index(10)])
    };
    let base = matches!(rel, Rel::Base(_));
    let path = (c.ends(rel).is_some() && g.bool_with(0.25)).then(|| {
        let steps = *g.pick(&[Steps::Plus, Steps::Star]);
        (steps, base && g.bool_with(0.3))
    });
    (rel, path)
}

fn atom(
    g: &mut Source,
    c: &Case,
    (rel, path): (Rel, Option<(Steps, bool)>),
    params: bool,
    known: Option<&BTreeSet<usize>>,
) -> Atom {
    let mut cols = c.cols(rel);
    let base = matches!(rel, Rel::Base(_));
    let mut named = base && g.bool_with(0.3);
    if let Some((_, back)) = path {
        let (x, y) = c.ends(rel).unwrap();
        named = back || cols.len() > 2;
        cols = vec![(cols[x].0, false), (cols[y].0, false)];
    }
    let mut args: Vec<Term> = Vec::new();
    for (ty, null) in cols {
        args.push(match g.index(24) {
            0 | 1 => Term::Any,
            2 => Term::Const(value(g, c.big, ty)),
            3 | 4 if params => Term::Param(value(g, c.big, ty)),
            5..=8 if null => Term::Null,
            _ => match known {
                None => {
                    // One value twice in a row is rare.
                    let mut v = Term::Var(var(g, ty));
                    for _ in 0..4 {
                        if args.contains(&v) && g.bool_with(0.9) {
                            v = Term::Var(var(g, ty));
                        }
                    }
                    v
                }
                Some(k) => bound(g, k, ty).map_or(Term::Any, Term::Var),
            },
        });
    }
    Atom {
        rel,
        path,
        args,
        named,
    }
}

fn call(g: &mut Source, vars: &BTreeSet<usize>, ty: Ty, params: bool) -> Expr {
    let f = match ty {
        Ty::Int => Func::Distance,
        _ => *g.pick(&[Func::StartsWith, Func::EndsWith, Func::Contains]),
    };
    let mut arg = |known: f64| match bound(g, vars, Ty::Text) {
        Some(v) if g.bool_with(known) => Expr::Var(v),
        _ if params && g.bool_with(0.3) => Expr::Param(value(g, false, Ty::Text)),
        _ => Expr::Const(value(g, false, Ty::Text)),
    };
    let (a, b) = (arg(0.9), arg(0.4));
    Expr::Call(f, Box::new(a), Box::new(b))
}

fn expr(g: &mut Source, big: bool, vars: &BTreeSet<usize>, ty: Ty, depth: usize) -> Expr {
    let leaf = |g: &mut Source, ty| match bound(g, vars, ty) {
        Some(v) if g.bool_with(0.8) => Expr::Var(v),
        _ => Expr::Const(value(g, big, ty)),
    };
    let often = match ty {
        Ty::Bool => 0.4,
        Ty::Int => 0.08,
        _ => 0.0,
    };
    let moment = [Ty::Date, Ty::Time].map(|t| bound(g, vars, t));
    if depth > 0 && matches!(ty, Ty::Int | Ty::Date) {
        // The parts of one, and the time between two.
        if let Some(v) = moment[g.index(2)].filter(|_| g.bool_with(0.4)) {
            let own = VARS[v].1;
            let part = *g.pick(&Part::ALL);
            let a = Box::new(Expr::Var(v));
            let e = match ty {
                Ty::Int if g.bool() => Expr::Calc(Arith::Sub, a, Box::new(leaf(g, own))),
                _ => Expr::Part(part, a),
            };
            if expr_ty(&e) == Some(ty) {
                return e;
            }
        }
    }
    if depth > 0 && matches!(ty, Ty::Date | Ty::Time) && !big && g.bool() {
        let (a, n) = (Box::new(leaf(g, ty)), Box::new(leaf(g, Ty::Int)));
        return match g.index(3) {
            0 => Expr::Calc(Arith::Add, n, a),
            1 => Expr::Calc(Arith::Sub, a, n),
            _ => Expr::Calc(Arith::Add, a, n),
        };
    }
    if depth > 0 && often > 0.0 && g.bool_with(often) {
        return call(g, vars, ty, false);
    }
    if depth == 0 || !matches!(ty, Ty::Int | Ty::Real) || g.bool_with(0.3) {
        return leaf(g, ty);
    }
    let a = expr(g, big, vars, ty, depth - 1);
    let (op, b) = match (g.index(6), ty) {
        (0, Ty::Int) => (Arith::Div, leaf(g, ty)),
        (0, _) => (Arith::Div, Expr::Const(V::Real(2.0))),
        (1, _) if !big || ty == Ty::Int => (Arith::Mul, Expr::Const(V::Int(g.int(-1i64..=3)))),
        // A real and an int.
        (2, _) if !big => (Arith::Add, leaf(g, Ty::Int)),
        (2, Ty::Int) => (Arith::Mul, leaf(g, ty)),
        (3, _) => (Arith::Sub, leaf(g, ty)),
        _ => (Arith::Add, leaf(g, ty)),
    };
    Expr::Calc(op, Box::new(a), Box::new(b))
}

fn op(g: &mut Source, ty: Ty) -> Op {
    let all = [Op::Eq, Op::Ne, Op::Lt, Op::Le, Op::Gt, Op::Ge];
    all[g.index(if ty == Ty::Bool { 2 } else { 6 })]
}

fn any_ty(g: &mut Source) -> Ty {
    let all = [
        Ty::Int,
        Ty::Int,
        Ty::Int,
        Ty::Int,
        Ty::Text,
        Ty::Real,
        Ty::Bool,
        Ty::Date,
        Ty::Time,
        Ty::Uuid,
        Ty::Bytes,
    ];
    *g.pick(&all)
}

/// Conditions to go with a body's atoms.
fn conditions(g: &mut Source, c: &Case, body: &mut Vec<Lit>, group: usize, params: bool) {
    if g.bool_with(0.25) {
        let ty = any_ty(g);
        let vars = vars_of(body);
        body.push(Lit::Let(var(g, ty), expr(g, c.big, &vars, ty, 1)));
    }
    let vars = vars_of(body);
    if g.bool_with(0.3) {
        let from = readable(g, c, group);
        let a = atom(g, c, from, params, Some(&vars));
        body.push(Lit::Not(a));
    }
    let texts = vars.iter().any(|v| VARS[*v].1 == Ty::Text);
    if g.bool_with(if texts { 0.3 } else { 0.03 }) {
        body.push(if g.bool_with(0.6) {
            let yes = V::Bool(g.bool_with(0.7));
            Lit::Cmp(Op::Eq, call(g, &vars, Ty::Bool, params), Expr::Const(yes))
        } else {
            let most = V::Int(g.int(0i64..=3));
            let most = match params && g.bool_with(0.3) {
                true => Expr::Param(most),
                false => Expr::Const(most),
            };
            Lit::Cmp(op(g, Ty::Int), call(g, &vars, Ty::Int, params), most)
        });
    }
    if g.bool_with(0.35) && !vars.is_empty() {
        let ty = VARS[*vars.iter().nth(g.index(vars.len())).unwrap()].1;
        let left = if g.bool_with(0.7) {
            Expr::Var(bound(g, &vars, ty).unwrap())
        } else {
            expr(g, c.big, &vars, ty, 1)
        };
        let mixed = !c.big && ty == Ty::Int && g.bool_with(0.1);
        let right = match g.index(5) {
            0 if params => Expr::Param(value(g, c.big, ty)),
            _ => expr(g, c.big, &vars, if mixed { Ty::Real } else { ty }, 1),
        };
        body.push(Lit::Cmp(op(g, ty), left, right));
    }
}

fn body(g: &mut Source, c: &Case, group: usize, params: bool) -> Vec<Lit> {
    let mut out = Vec::new();
    for _ in 0..[1, 1, 2, 2, 3][g.index(5)] {
        let from = readable(g, c, group);
        out.push(Lit::Is(atom(g, c, from, params, None)));
    }
    conditions(g, c, &mut out, group, params);
    // The order written must not matter.
    let k = g.index(out.len());
    out.rotate_left(k);
    out
}

/// One step more: `p(A, C) :- p(A, B), e(B, C).`, also with the two turned
/// round, or with `p` twice. The engine rewrites these the most.
fn chain(g: &mut Source, c: &Case, d: usize) -> Option<Rule> {
    let def = &c.defs[d];
    let merges = def.kind.merges();
    let ty = def.cols[0];
    if def.cols.len() != 2 + usize::from(merges)
        || def.cols[1] != ty
        || !matches!(ty, Ty::Int | Ty::Text)
    {
        return None;
    }
    let first = FIRST[ty as usize];
    let kept = *def.cols.last()?;
    let [one, two] = merged_vars(kept);
    let var = |i: usize| Term::Var(first + i);
    let own = |a, b, v| Atom {
        rel: Rel::Def(d),
        path: None,
        args: [a, b]
            .into_iter()
            .chain(merges.then_some(Term::Var(v)))
            .collect(),
        named: false,
    };
    let adds = matches!(kept, Ty::Int | Ty::Real);
    let twice = def.kind != Kind::Max && (!merges || adds) && g.bool();
    let left = twice || g.bool();
    let calc = |op, b| Expr::Calc(op, Box::new(Expr::Var(one)), Box::new(b));
    let (mut body, value) = if twice {
        let body = vec![own(var(0), var(1), one), own(var(1), var(2), two)];
        (body, calc(Arith::Add, Expr::Var(two)))
    } else {
        let (x, y) = if left { (1, 2) } else { (0, 1) };
        let rel = if ty == Ty::Text {
            Rel::Base(2)
        } else {
            *g.pick(&[Rel::Base(EDGE), Rel::Base(WIDE)])
        };
        let mut args = vec![var(x), var(y)];
        let mut by = Expr::Const(match kept {
            Ty::Real => V::Real(f64::from(g.int(0i32..=3)) / 2.0),
            _ => V::Int(g.int(0i64..=2)),
        });
        if rel == Rel::Base(WIDE) {
            args.insert(0, Term::Any);
            args.push(Term::Var(3));
            if kept == Ty::Int || !c.big {
                by = Expr::Var(3);
            }
        }
        let step = Atom {
            rel,
            path: None,
            args,
            named: false,
        };
        let call = if left {
            own(var(0), var(1), one)
        } else {
            own(var(1), var(2), one)
        };
        let op = if def.kind == Kind::Min {
            Arith::Add
        } else {
            Arith::Sub
        };
        let value = if adds { calc(op, by) } else { Expr::Var(one) };
        (vec![call, step], value)
    };
    if g.bool() {
        body.reverse();
    }
    let ends = if g.bool_with(0.15) { [2, 0] } else { [0, 2] };
    let mut head: Vec<Expr> = ends.iter().map(|i| Expr::Var(first + i)).collect();
    head.extend(merges.then_some(value));
    Some(Rule {
        head,
        body: body.into_iter().map(Lit::Is).collect(),
    })
}

/// A rule for `d`, which is the last of `c`'s or an earlier one. With `own`,
/// it reads its own group.
fn rule(g: &mut Source, c: &Case, d: usize, own: bool) -> Rule {
    if own && g.bool_with(0.5) {
        if let Some(r) = chain(g, c, d) {
            return r;
        }
    }
    let def = &c.defs[d];
    let last = def.cols.len() - 1;
    let mates: Vec<usize> = (0..c.defs.len())
        .filter(|i| c.defs[*i].group == def.group)
        .collect();
    let mut b = Vec::new();
    let (mut merged, mut extra) = (Vec::new(), None);
    let kept = def.cols[last];
    let adds = matches!(kept, Ty::Int | Ty::Real);
    let first = merged_vars(kept);
    let spare = [3, first[0], first[1]];
    if own {
        let twice = def.kind != Kind::Max && (!def.kind.merges() || adds) && g.bool_with(0.3);
        for v in 0..1 + usize::from(twice) {
            let rel = Rel::Def(mates[g.index(mates.len())]);
            let mut a = atom(g, c, (rel, None), false, None);
            if def.kind.merges() {
                *a.args.last_mut().unwrap() = Term::Var(first[v]);
                merged.push(first[v]);
            }
            b.push(Lit::Is(a));
        }
    }
    if !own || g.bool_with(0.85) {
        for _ in 0..1 + g.index(2) {
            let from = readable(g, c, def.group);
            b.push(Lit::Is(atom(g, c, from, false, None)));
        }
    }
    if def.kind.merges() {
        // L for what gets added.
        let w = atom(g, c, (Rel::Base(WIDE), None), false, None);
        if g.bool_with(0.6) {
            let mut args = w.args;
            args[3] = Term::Var(3);
            extra = Some(3);
            b.push(Lit::Is(Atom { args, ..w }));
        }
        for (i, l) in b.iter_mut().enumerate() {
            let Lit::Is(a) = l else { continue };
            let keep = a.args.len() - 1;
            for (n, t) in a.args.iter_mut().enumerate() {
                let ours = n == keep
                    && (i < merged.len() || (extra.is_some() && a.rel == Rel::Base(WIDE)));
                let Some(v) = var_of(t).filter(|v| spare.contains(v) && !ours) else {
                    continue;
                };
                // Another of its type.
                let from = FIRST[VARS[v].1 as usize];
                let end = (from..).find(|v| spare.contains(v)).unwrap();
                *t = Term::Var(from + g.index(end - from));
            }
        }
        if let ([v], true) = (&merged[..], g.bool_with(0.3)) {
            let op = if def.kind == Kind::Min {
                Op::Le
            } else {
                Op::Ge
            };
            b.push(Lit::Cmp(
                op,
                Expr::Var(*v),
                Expr::Const(value(g, c.big, kept)),
            ));
        }
    } else if own {
        if let (Some(from), true) = (bound(g, &vars_of(&b), Ty::Int), g.bool_with(0.35)) {
            let up = g.bool();
            b.push(Lit::Bump {
                to: 5,
                from,
                by: if up { 1 } else { -1 },
                limit: if up { 5 } else { -1 },
            });
        }
        if g.bool_with(0.2) {
            let vars = vars_of(&b);
            let from = readable(g, c, def.group);
            let a = atom(g, c, from, false, Some(&vars));
            b.push(Lit::Not(a));
        }
    } else {
        conditions(g, c, &mut b, def.group, false);
    }
    let vars: BTreeSet<usize> = vars_of(&b)
        .into_iter()
        .filter(|v| !def.kind.merges() || !spare.contains(v))
        .collect();
    let mut head = Vec::new();
    for (i, ty) in def.cols.iter().enumerate() {
        head.push(if i < last || !def.kind.merges() {
            let calc = !own && g.bool_with(0.2);
            match def.kind {
                Kind::Agg(Agg::Count) if i == last => Expr::Const(V::Int(1)),
                Kind::Agg(Agg::Distinct) if i == last => {
                    let ty = any_ty(g);
                    expr(g, c.big, &vars, ty, 0)
                }
                Kind::Agg(Agg::Avg) if i == last => {
                    let ty = *g.pick(&[Ty::Int, Ty::Int, Ty::Real]);
                    expr(g, c.big, &vars, ty, usize::from(calc))
                }
                _ => expr(g, c.big, &vars, *ty, usize::from(calc)),
            }
        } else {
            let half = |g: &mut Source| Expr::Const(V::Real(f64::from(g.int(0i32..=6)) / 2.0));
            let small = match (extra, kept) {
                (Some(v), Ty::Int) if g.bool_with(0.8) => Expr::Var(v),
                (_, Ty::Int) => Expr::Const(V::Int(g.int(0i64..=3))),
                // `L + 0.5` makes a real, and so does adding L to one.
                (Some(v), Ty::Real) if !c.big && g.bool_with(0.6) => match merged[..] {
                    [] => Expr::Calc(Arith::Add, Box::new(Expr::Var(v)), Box::new(half(g))),
                    _ => Expr::Var(v),
                },
                (_, Ty::Real) => half(g),
                _ => expr(g, c.big, &vars, kept, 0),
            };
            let up = if def.kind == Kind::Min {
                Arith::Add
            } else {
                Arith::Sub
            };
            let calc = |op, b| Expr::Calc(op, Box::new(Expr::Var(merged[0])), Box::new(b));
            match merged[..] {
                [] => small,
                [v] if !adds || g.bool_with(0.2) => Expr::Var(v),
                [_] => calc(up, small),
                _ => calc(Arith::Add, Expr::Var(merged[1])),
            }
        });
    }
    let k = g.index(b.len());
    b.rotate_left(k);
    Rule { head, body: b }
}

/// Try until the result makes sense, which it nearly always does.
fn sensible<T>(
    g: &mut Source,
    c: &mut Case,
    make: impl Fn(&mut Source, &Case) -> T,
    put: impl Fn(&mut Case, T),
) {
    for _ in 0..40 {
        let t = make(g, c);
        let mut with = c.clone();
        put(&mut with, t);
        if with.valid() {
            *c = with;
            return;
        }
    }
    // Leave it out.
}

fn defs(g: &mut Source, c: &mut Case, n: usize) {
    let mut group = 0;
    for _ in 0..n {
        let kind = match g.index(10) {
            0 | 1 => Kind::Min,
            2 => Kind::Max,
            3 | 4 => {
                let all = [
                    Agg::Sum,
                    Agg::Sum,
                    Agg::Avg,
                    Agg::Count,
                    Agg::Distinct,
                    Agg::Min,
                    Agg::Max,
                ];
                Kind::Agg(all[g.index(all.len())])
            }
            _ => Kind::Plain,
        };
        let pair = !matches!(kind, Kind::Agg(_)) && g.bool_with(0.25);
        let first = c.defs.len();
        let mut with = c.clone();
        for _ in 0..1 + usize::from(pair) {
            // Pairs of ints most of the time, which can be followed.
            let mut cols: Vec<Ty> = match g.index(8) {
                0 => vec![any_ty(g)],
                1 => vec![Ty::Text, Ty::Text],
                2 => vec![any_ty(g), any_ty(g)],
                3 => vec![Ty::Int, Ty::Int, any_ty(g)],
                _ => vec![Ty::Int, Ty::Int],
            };
            match kind {
                Kind::Min | Kind::Max => {
                    cols.push(*g.pick(&[
                        Ty::Int,
                        Ty::Int,
                        Ty::Int,
                        Ty::Real,
                        Ty::Text,
                        Ty::Date,
                        Ty::Time,
                    ]));
                }
                Kind::Agg(a) => {
                    let ty = match a {
                        Agg::Count | Agg::Distinct => Ty::Int,
                        Agg::Sum => *g.pick(&[Ty::Int, Ty::Real]),
                        Agg::Avg => Ty::Real,
                        _ => *g.pick(&[Ty::Int, Ty::Real, Ty::Text, Ty::Date, Ty::Time, Ty::Bytes]),
                    };
                    if g.bool_with(0.5) {
                        // Of everything.
                        cols.truncate(1);
                    }
                    *cols.last_mut().unwrap() = ty;
                }
                Kind::Plain => {}
            }
            with.defs.push(Def {
                cols,
                kind,
                group,
                rules: Vec::new(),
            });
        }
        // Whether the rules make sense shows only when each has one.
        let ends = with.defs.len();
        let mut ok = false;
        for _ in 0..40 {
            let mut try_ = with.clone();
            for d in first..ends {
                let r = rule(g, &try_, d, false);
                try_.defs[d].rules.push(r);
            }
            if try_.valid() {
                with = try_;
                ok = true;
                break;
            }
        }
        if !ok {
            continue;
        }
        *c = with;
        group += 1;
        for d in first..ends {
            if matches!(kind, Kind::Agg(_)) {
                continue;
            }
            for _ in 0..[0, 1, 1, 2][g.index(4)] {
                let own = g.bool_with(0.8);
                sensible(
                    g,
                    c,
                    |g, c| rule(g, c, d, own),
                    |c, r| c.defs[d].rules.push(r),
                );
            }
        }
    }
}

fn query(g: &mut Source, c: &Case, past: bool) -> Query {
    let as_of = (past && g.bool_with(0.3)).then(|| {
        if g.bool() {
            return AsOf::Tx(g.int(0i64..=8));
        }
        let when = [
            When::Exactly,
            When::Exactly,
            When::Exactly,
            When::Second,
            When::T,
            When::LongAgo,
            When::Later,
            When::Never,
        ];
        AsOf::Time(g.index(8), *g.pick(&when))
    });
    // Often one relation with something fixed, as a caller would.
    let body = if g.bool_with(0.5) {
        let from = readable(g, c, usize::MAX);
        let mut a = atom(g, c, from, true, None);
        for (t, (ty, _)) in a.args.iter_mut().zip(ends(c, from)) {
            if g.bool_with(0.25) {
                *t = Term::Const(value(g, c.big, ty));
            }
        }
        vec![Lit::Is(a)]
    } else {
        body(g, c, usize::MAX, true)
    };
    let (mut order, mut limit, mut offset) = (Vec::new(), None, None);
    let mut left = columns(&body);
    if !left.is_empty() && g.bool_with(0.25) {
        for _ in 0..g.index(left.len().min(2) + 1) {
            order.push((left.remove(g.index(left.len())), g.bool()));
        }
        limit = g.bool_with(0.7).then(|| g.int(0usize..=5));
        offset = (!order.is_empty() && g.bool_with(0.5)).then(|| g.int(0usize..=4));
    }
    Query {
        body,
        as_of,
        order,
        limit,
        offset,
    }
}

fn ends(c: &Case, (rel, path): (Rel, Option<(Steps, bool)>)) -> Vec<(Ty, bool)> {
    let cols = c.cols(rel);
    match (path, c.ends(rel)) {
        (Some(_), Some((x, y))) => vec![cols[x], cols[y]],
        _ => cols,
    }
}

fn change(g: &mut Source, c: &Case) -> Change {
    let short = |g: &mut Source| {
        if g.bool_with(0.5) {
            let mut b = body(g, c, usize::MAX, true);
            b.truncate(2);
            b
        } else {
            Vec::new()
        }
    };
    match g.index(10) {
        0..=3 => {
            let (r, row) = fact(g, c.big);
            Change::Fact(r, row)
        }
        4..=6 => {
            let r = Rel::Base(g.index(BASE.len()));
            let a = atom(g, c, (r, None), true, None);
            Change::Delete(a, short(g))
        }
        _ => {
            let r = *g.pick(&[0, 0, 4]);
            let b = short(g);
            let mut terms = Vec::new();
            for (i, (_, ty, null)) in BASE[r].cols.iter().enumerate() {
                let key = i < BASE[r].key;
                let mut vars = vars_of(&b);
                vars.extend(terms.iter().filter_map(var_of));
                // What the body finds, if there is one: several values for one
                // row, sometimes.
                let found = bound(g, &vars, *ty).filter(|_| !b.is_empty() && g.bool_with(0.5));
                if let Some(v) = found {
                    terms.push(Term::Var(v));
                    continue;
                }
                terms.push(match g.index(10) {
                    0..=2 if key => Term::Var(var(g, *ty)),
                    0..=3 if !key => Term::Any,
                    4 if *null => Term::Null,
                    5 => Term::Param(value(g, c.big, *ty)),
                    6 | 7 => Term::Const(value(g, c.big, *ty)),
                    _ => match bound(g, &vars, *ty) {
                        Some(v) => Term::Var(v),
                        None => Term::Const(value(g, c.big, *ty)),
                    },
                });
            }
            Change::Update(r, terms, b)
        }
    }
}

/// Of a relation from rules, or of a path.
fn store(g: &mut Source, c: &Case) -> Decl {
    let (rel, path) = readable(g, c, usize::MAX);
    let steps = path.map(|p| p.0);
    match rel {
        Rel::Base(_) => Decl::Store(rel, steps.or(Some(Steps::Plus))),
        Rel::Def(_) => Decl::Store(rel, steps),
    }
}

fn decl(g: &mut Source, c: &Case) -> Decl {
    let d = g.index(c.defs.len().max(1));
    match g.index(12) {
        0 | 1 => Decl::Frozen(g.index(BASE.len()), g.bool_with(0.6)),
        2..=5 => store(g, c),
        6 => Decl::Again(d),
        7..=9 if !c.defs.is_empty() => Decl::Rule(d, rule(g, c, d, false)),
        _ => Decl::Frozen(*g.pick(&[EDGE, EDGE, WIDE]), g.bool()),
    }
}

fn step(g: &mut Source, c: &Case) -> Step {
    if !g.bool_with(0.25) {
        return plain_step(g, c);
    }
    let end = *g.pick(&[
        End::Commit,
        End::Commit,
        End::Commit,
        End::Rollback,
        End::Dropped,
        End::WhatIf,
    ]);
    let mut steps = Vec::new();
    for _ in 0..g.int(1usize..=4) {
        let s = if end != End::WhatIf && g.bool_with(0.15) {
            let inner = (0..g.int(1usize..=2)).map(|_| plain_step(g, c));
            Step::Tx(inner.filter(|s| *s != Step::Reopen).collect(), End::WhatIf)
        } else {
            plain_step(g, c)
        };
        if s != Step::Reopen {
            steps.push(s);
        }
    }
    Step::Tx(steps, end)
}

fn plain_step(g: &mut Source, c: &Case) -> Step {
    match g.index(20) {
        0 => Step::Reopen,
        1 => Step::Analyze,
        2 if !c.defs.is_empty() => Step::Drop(g.index(c.defs.len())),
        3 => {
            let (r, first) = fact(g, c.big);
            let mut rows = vec![first];
            rows.extend((0..g.index(4)).map(|_| row(g, c.big, r)));
            Step::Insert(r, rows)
        }
        n => Step::Run {
            decl: (n < 9).then(|| decl(g, c)),
            changes: (0..[0, 1, 1, 2, 3][g.index(5)])
                .map(|_| change(g, c))
                .collect(),
            queries: (0..g.index(3)).map(|_| query(g, c, true)).collect(),
            fail: g.bool_with(0.08),
        },
    }
}

fn start(g: &mut Source, n: usize) -> Case {
    let mut old = [0; BASE.len()];
    if g.bool_with(0.3) {
        for (n, all) in old.iter_mut().zip(&OLD) {
            *n = if g.bool_with(0.6) {
                1 + g.index(all.len())
            } else {
                0
            };
        }
    }
    let mut c = Case {
        old,
        big: g.bool_with(0.15),
        watch: g.bool_with(0.6),
        prepared: g.bool(),
        facts: Vec::new(),
        defs: Vec::new(),
        steps: Vec::new(),
    };
    for _ in 0..n {
        let (r, row) = fact(g, c.big);
        // Two rows with one key come later, as a step.
        let key = BASE[r].key;
        if key == 0 || !c.facts.iter().any(|f| f.0 == r && f.1[..key] == row[..key]) {
            c.facts.push((r, row));
        }
    }
    c
}

/// Many rules over fixed facts, and questions about them.
pub fn program(g: &mut Source) -> Case {
    let n = g.int(6usize..=30);
    let mut c = start(g, n);
    let n = g.int(1usize..=5);
    defs(g, &mut c, n);
    let run = Step::Run {
        decl: None,
        changes: Vec::new(),
        queries: Vec::new(),
        fail: false,
    };
    c.steps.push(run);
    for _ in 0..g.int(2usize..=8) {
        sensible(
            g,
            &mut c,
            |g, c| query(g, c, false),
            |c, q| {
                if let Some(Step::Run { queries, .. }) = c.steps.last_mut() {
                    queries.push(q);
                }
            },
        );
    }
    c
}

/// Few rules, and many steps that change things.
pub fn trace(g: &mut Source) -> Case {
    let n = g.int(0usize..=16);
    let mut c = start(g, n);
    let n = g.int(0usize..=3);
    defs(g, &mut c, n);
    if g.bool_with(0.4) {
        for r in 0..BASE.len() {
            if g.bool_with(0.1) {
                c.steps.push(Step::Run {
                    decl: Some(Decl::Frozen(r, true)),
                    changes: Vec::new(),
                    queries: Vec::new(),
                    fail: false,
                });
            }
        }
        for _ in 0..g.int(1usize..=3) {
            let store = |g: &mut Source, c: &Case| Step::Run {
                decl: Some(store(g, c)),
                changes: Vec::new(),
                queries: (0..g.index(3)).map(|_| query(g, c, true)).collect(),
                fail: false,
            };
            sensible(g, &mut c, store, |c, s| c.steps.push(s));
        }
    }
    for _ in 0..g.int(1usize..=10) {
        if !c.defs.is_empty() && g.bool_with(0.1) {
            // Another rule after one that was undone.
            let d = g.index(c.defs.len());
            let one = |g: &mut Source, c: &Case| Step::Run {
                decl: Some(Decl::Rule(d, rule(g, c, d, false))),
                changes: Vec::new(),
                queries: Vec::new(),
                fail: false,
            };
            let undone = |g: &mut Source, c: &Case| Step::Tx(vec![one(g, c)], End::Rollback);
            sensible(g, &mut c, undone, |c, s| c.steps.push(s));
            sensible(g, &mut c, one, |c, s| c.steps.push(s));
        }
        sensible(g, &mut c, step, |c, s| c.steps.push(s));
    }
    c
}

/// A change to a row that was there at some time, so it often still is.
fn change_known(g: &mut Source, c: &Case) -> Change {
    let mut known: Vec<&(usize, Row)> = c.facts.iter().collect();
    let later: Vec<(usize, Row)> = c
        .steps
        .iter()
        .flat_map(Step::all)
        .flat_map(|s| match s {
            Step::Run { changes, .. } => &changes[..],
            _ => &[],
        })
        .filter_map(|c| match c {
            Change::Fact(r, row) => Some((*r, row.clone())),
            _ => None,
        })
        .collect();
    known.extend(&later);
    if known.is_empty() {
        return change(g, c);
    }
    let (r, row) = known[g.index(known.len())];
    let term = |v: &V| match v {
        V::Null => Term::Null,
        v => Term::Const(v.clone()),
    };
    if BASE[*r].key == 0 || g.bool_with(0.4) {
        let args = row.iter().map(|v| match g.bool_with(0.2) {
            true => Term::Any,
            false => term(v),
        });
        let atom = Atom {
            rel: Rel::Base(*r),
            path: None,
            args: args.collect(),
            named: false,
        };
        return Change::Delete(atom, Vec::new());
    }
    let new = self::row(g, c.big, *r);
    let set = row.iter().zip(&new).enumerate();
    let set = set.map(|(i, (old, new))| match i < BASE[*r].key {
        true => term(old),
        false if g.bool_with(0.2) => Term::Any,
        false => term(new),
    });
    Change::Update(*r, set.collect(), Vec::new())
}

/// A few new facts and other changes, sometimes in a transaction that is undone.
fn changes(g: &mut Source, c: &Case) -> Step {
    let some = |g: &mut Source| {
        let one = |g: &mut Source| {
            match g.index(10) {
                0..=3 => return change_known(g, c),
                4 => return change(g, c),
                _ => {}
            }
            let (r, row) = fact(g, c.big);
            Change::Fact(r, row)
        };
        Step::Run {
            decl: None,
            changes: (0..g.int(1usize..=3)).map(|_| one(g)).collect(),
            queries: (0..g.index(2)).map(|_| query(g, c, true)).collect(),
            fail: g.bool_with(0.1),
        }
    };
    if g.bool_with(0.7) {
        return some(g);
    }
    let end = *g.pick(&[End::Commit, End::Commit, End::Rollback, End::WhatIf]);
    Step::Tx((0..g.int(1usize..=3)).map(|_| some(g)).collect(), end)
}

/// Stored results, and mostly changes to the facts after that.
pub fn stored(g: &mut Source) -> Case {
    let n = g.int(4usize..=20);
    let mut c = start(g, n);
    let n = g.int(1usize..=4);
    defs(g, &mut c, n);
    let store = |d: Decl| Step::Run {
        decl: Some(d),
        changes: Vec::new(),
        queries: Vec::new(),
        fail: false,
    };
    for d in 0..c.defs.len() {
        if g.bool_with(0.7) {
            let one = |_: &mut Source, _: &Case| store(Decl::Store(Rel::Def(d), None));
            sensible(g, &mut c, one, |c, s| c.steps.push(s));
        }
    }
    for _ in 0..g.index(3) {
        let one = |g: &mut Source, c: &Case| store(self::store(g, c));
        sensible(g, &mut c, one, |c, s| c.steps.push(s));
    }
    for _ in 0..g.int(1usize..=8) {
        let one = if g.bool_with(0.8) { changes } else { step };
        sensible(g, &mut c, one, |c, s| c.steps.push(s));
    }
    c
}

// --------------------------------------------------------------- smaller cases

fn expr_size(e: &Expr) -> u64 {
    match e {
        Expr::Const(v) => 1 + value_size(v),
        Expr::Var(v) => 3 + *v as u64,
        Expr::Param(v) => 20 + value_size(v),
        Expr::Calc(_, a, b) | Expr::Call(_, a, b) => 20 + expr_size(a) + expr_size(b),
        Expr::Part(_, a) => 15 + expr_size(a),
    }
}

fn value_size(v: &V) -> u64 {
    match v {
        V::Null => 0,
        V::Bool(b) => u64::from(*b),
        V::Int(i) if i.unsigned_abs() > 1000 => {
            2000 + 8 * u64::from(64 - i.leading_zeros().min((!i).leading_zeros()))
        }
        V::Int(i) => i.unsigned_abs() * 2 + u64::from(*i < 0),
        V::Wide(_) => unreachable!(),
        V::Real(r) => (r.abs() * 4.0) as u64,
        V::Text(s) => match s.as_str() {
            "a" => 0,
            "b" => 1,
            s => 5 + s.len() as u64,
        },
        V::Date(n) => n.unsigned_abs().min(9),
        V::Time(n) => (n / 500_000).unsigned_abs().min(9),
        V::Uuid(n) => u64::from(*n),
        V::Bytes(b) => b.iter().map(|b| 1 + u64::from(*b)).sum(),
    }
}

fn term_size(t: &Term) -> u64 {
    match t {
        Term::Any => 0,
        Term::Null => 1,
        Term::Const(v) => 2 + value_size(v),
        Term::Var(v) => 13 + *v as u64,
        Term::Param(v) => 40 + value_size(v),
    }
}

fn lits_size(b: &[Lit]) -> u64 {
    let atom = |a: &Atom| {
        let extra = u64::from(a.named) + a.path.map_or(0, |p| 5 + u64::from(p.1));
        30 + extra + a.args.iter().map(term_size).sum::<u64>()
    };
    let one = |l: &Lit| match l {
        Lit::Is(a) => atom(a),
        Lit::Not(a) => 1 + atom(a),
        Lit::Cmp(_, a, b) => 30 + expr_size(a) + expr_size(b),
        Lit::Let(_, e) => 30 + expr_size(e),
        Lit::Bump { .. } => 40,
    };
    b.iter().map(one).sum()
}

fn rule_size(r: &Rule) -> u64 {
    20 + r.head.iter().map(expr_size).sum::<u64>() + lits_size(&r.body)
}

fn row_size(r: &Row) -> u64 {
    40 + r.iter().map(value_size).sum::<u64>()
}

fn as_of_size(a: AsOf) -> u64 {
    match a {
        AsOf::Tx(n) => 10 + n as u64,
        AsOf::Time(n, w) => 40 + n as u64 + 10 * u64::from(w != When::Exactly),
    }
}

pub fn size(c: &Case) -> u64 {
    let change = |c: &Change| match c {
        Change::Fact(_, r) => row_size(r),
        Change::Delete(a, b) => 30 + lits_size(&[Lit::Is(a.clone())]) + lits_size(b),
        Change::Update(_, t, b) => 60 + t.iter().map(term_size).sum::<u64>() + lits_size(b),
    };
    let query = |q: &Query| {
        20 + lits_size(&q.body)
            + q.as_of.map_or(0, as_of_size)
            + 5 * q.order.len() as u64
            + u64::from(q.limit.is_some())
            + u64::from(q.offset.is_some())
    };
    let step = |s: &Step| match s {
        Step::Tx(_, end) => 40 + 10 * u64::from(*end != End::Commit),
        Step::Run {
            decl,
            changes,
            queries,
            fail,
        } => {
            let decl = match decl {
                None => 0,
                Some(Decl::Rule(_, r)) => 50 + rule_size(r),
                Some(_) => 40,
            };
            30 + decl
                + u64::from(*fail) * 30
                + changes.iter().map(change).sum::<u64>()
                + queries.iter().map(query).sum::<u64>()
        }
        Step::Insert(_, rows) => 50 + rows.iter().map(row_size).sum::<u64>(),
        Step::Drop(_) | Step::Reopen | Step::Analyze => 30,
    };
    let def = |d: &Def| 50 + 10 * d.cols.len() as u64 + d.rules.iter().map(rule_size).sum::<u64>();
    let old = c.old.iter().map(|n| 20 * *n as u64).sum::<u64>();
    old + u64::from(c.big)
        + u64::from(c.watch)
        + u64::from(c.prepared)
        + c.facts.iter().map(|f| row_size(&f.1)).sum::<u64>()
        + c.defs.iter().map(def).sum::<u64>()
        + c.steps.iter().flat_map(Step::all).map(step).sum::<u64>()
}

/// Each way of leaving out a part of a list: halves first, then single items.
fn without<T: Clone>(v: &[T]) -> Vec<Vec<T>> {
    let mut out = Vec::new();
    if v.len() > 3 {
        let (a, b) = v.split_at(v.len() / 2);
        out.extend([a.to_vec(), b.to_vec()]);
    }
    for i in 0..v.len() {
        let mut w = v.to_vec();
        w.remove(i);
        out.push(w);
    }
    out
}

/// Each way of changing one item.
fn within<T: Clone>(v: &[T], f: impl Fn(&T) -> Vec<T>) -> Vec<Vec<T>> {
    let mut out = Vec::new();
    for i in 0..v.len() {
        for new in f(&v[i]) {
            let mut w = v.to_vec();
            w[i] = new;
            out.push(w);
        }
    }
    out
}

fn less_value(v: &V) -> Vec<V> {
    match v {
        V::Int(i) if *i != 0 => vec![V::Int(0), V::Int(i / 2), V::Int(i - i.signum())],
        V::Real(r) if *r != 0.0 => vec![V::Real(0.0), V::Real(1.0)],
        V::Text(s) if s != "a" => vec![V::Text("a".into()), V::Text("b".into())],
        V::Bool(true) => vec![V::Bool(false)],
        V::Date(n) if *n != 0 => vec![V::Date(0)],
        V::Time(n) if *n != 0 => vec![V::Time(0)],
        V::Uuid(n) if *n != 0 => vec![V::Uuid(0)],
        V::Bytes(b) if !b.is_empty() => vec![V::Bytes(vec![])],
        _ => vec![],
    }
}

fn less_row(r: &Row) -> Vec<Row> {
    within(r, |v| {
        let mut out = less_value(v);
        out.push(V::Null);
        out
    })
}

fn less_expr(e: &Expr) -> Vec<Expr> {
    match e {
        Expr::Const(v) => less_value(v).into_iter().map(Expr::Const).collect(),
        Expr::Param(v) => vec![Expr::Const(v.clone())],
        Expr::Var(v) => {
            let zero = match VARS[*v].1 {
                Ty::Int => V::Int(0),
                Ty::Real => V::Real(0.0),
                Ty::Text => V::Text("a".into()),
                Ty::Bool => V::Bool(false),
                Ty::Date => V::Date(0),
                Ty::Time => V::Time(0),
                Ty::Uuid => V::Uuid(0),
                Ty::Bytes => V::Bytes(vec![]),
            };
            vec![Expr::Const(zero)]
        }
        Expr::Call(f, a, b) => {
            let call =
                |a: &Expr, b: &Expr| Expr::Call(*f, Box::new(a.clone()), Box::new(b.clone()));
            let mut out = vec![Expr::Const(match f {
                Func::Distance => V::Int(0),
                _ => V::Bool(false),
            })];
            out.extend(less_expr(a).iter().map(|a| call(a, b)));
            out.extend(less_expr(b).iter().map(|b| call(a, b)));
            out
        }
        Expr::Part(p, a) => {
            let mut out = vec![Expr::Const(match p {
                Part::Date => V::Date(0),
                _ => V::Int(0),
            })];
            out.extend(
                less_expr(a)
                    .into_iter()
                    .map(|a| Expr::Part(*p, Box::new(a))),
            );
            out
        }
        Expr::Calc(op, a, b) => {
            let calc =
                |a: &Expr, b: &Expr| Expr::Calc(*op, Box::new(a.clone()), Box::new(b.clone()));
            let mut out = vec![(**a).clone(), (**b).clone()];
            out.extend(less_expr(a).iter().map(|a| calc(a, b)));
            out.extend(less_expr(b).iter().map(|b| calc(a, b)));
            out
        }
    }
}

fn less_term(t: &Term) -> Vec<Term> {
    let mut out = vec![Term::Any];
    if let Term::Param(v) = t {
        out.push(Term::Const(v.clone()));
    }
    if let Term::Const(v) = t {
        out.extend(less_value(v).into_iter().map(Term::Const));
    }
    out
}

fn less_atom(a: &Atom) -> Vec<Atom> {
    let mut out = Vec::new();
    let with = |f: &dyn Fn(&mut Atom)| {
        let mut b = a.clone();
        f(&mut b);
        b
    };
    if a.path.is_some() {
        out.push(with(&|b| {
            b.path = None;
            b.named = false;
        }));
        out.push(with(&|b| {
            b.path = b.path.map(|p| (p.0, false));
            b.named = false;
        }));
    }
    if a.named {
        out.push(with(&|b| b.named = false));
    }
    for args in within(&a.args, less_term) {
        out.push(Atom { args, ..a.clone() });
    }
    out
}

fn less_lits(b: &[Lit]) -> Vec<Vec<Lit>> {
    let mut out = without(b);
    out.extend(within(b, |l| match l {
        Lit::Is(a) => less_atom(a).into_iter().map(Lit::Is).collect(),
        Lit::Not(a) => less_atom(a).into_iter().map(Lit::Not).collect(),
        Lit::Cmp(op, a, b) => {
            let left = less_expr(a)
                .into_iter()
                .map(|a| Lit::Cmp(*op, a, b.clone()));
            let right = less_expr(b)
                .into_iter()
                .map(|b| Lit::Cmp(*op, a.clone(), b));
            left.chain(right).collect()
        }
        Lit::Let(v, e) => less_expr(e).into_iter().map(|e| Lit::Let(*v, e)).collect(),
        Lit::Bump { .. } => vec![],
    }));
    out
}

fn less_rule(r: &Rule) -> Vec<Rule> {
    let mut out: Vec<Rule> = less_lits(&r.body)
        .into_iter()
        .map(|body| Rule {
            body,
            head: r.head.clone(),
        })
        .collect();
    out.extend(within(&r.head, less_expr).into_iter().map(|head| Rule {
        head,
        body: r.body.clone(),
    }));
    out
}

fn less_query(q: &Query) -> Vec<Query> {
    let mut out = Vec::new();
    if let Some(n) = q.as_of {
        let less = match n {
            AsOf::Tx(n) => vec![AsOf::Tx(n / 2), AsOf::Tx((n - 1).max(0))],
            // These don't depend on the transaction.
            AsOf::Time(n, When::LongAgo | When::Later | When::Never) => {
                vec![AsOf::Tx(n as i64), AsOf::Time(n, When::Exactly)]
            }
            AsOf::Time(n, w) => vec![
                AsOf::Tx(n as i64),
                AsOf::Time(n, When::Exactly),
                AsOf::Time(n / 2, w),
                AsOf::Time(n.max(1) - 1, w),
            ],
        };
        for as_of in [None].into_iter().chain(less.into_iter().map(Some)) {
            out.push(Query { as_of, ..q.clone() });
        }
    }
    if q.limit.is_some() {
        out.push(Query {
            limit: None,
            ..q.clone()
        });
    }
    if q.offset.is_some() {
        out.push(Query {
            offset: None,
            ..q.clone()
        });
    }
    for order in without(&q.order) {
        out.push(Query {
            offset: q.offset.filter(|_| !order.is_empty()),
            order,
            ..q.clone()
        });
    }
    let with = |body| Query { body, ..q.clone() };
    out.extend(less_lits(&q.body).into_iter().map(with));
    out
}

fn less_change(c: &Change) -> Vec<Change> {
    match c {
        Change::Fact(r, row) => less_row(row)
            .into_iter()
            .map(|w| Change::Fact(*r, w))
            .collect(),
        Change::Delete(a, b) => {
            let atoms = less_atom(a)
                .into_iter()
                .map(|a| Change::Delete(a, b.clone()));
            let bodies = less_lits(b)
                .into_iter()
                .map(|b| Change::Delete(a.clone(), b));
            atoms.chain(bodies).collect()
        }
        Change::Update(r, t, b) => {
            let terms = within(t, less_term)
                .into_iter()
                .map(|t| Change::Update(*r, t, b.clone()));
            let bodies = less_lits(b)
                .into_iter()
                .map(|b| Change::Update(*r, t.clone(), b));
            terms.chain(bodies).collect()
        }
    }
}

fn less_step(s: &Step) -> Vec<Step> {
    let Step::Run {
        decl,
        changes,
        queries,
        fail,
    } = s
    else {
        return match s {
            Step::Insert(r, rows) => without(rows)
                .into_iter()
                .chain(within(rows, less_row))
                .map(|rows| Step::Insert(*r, rows))
                .collect(),
            Step::Tx(steps, end) => without(steps)
                .into_iter()
                .chain(within(steps, less_step))
                .map(|steps| Step::Tx(steps, *end))
                .chain((*end != End::Commit).then(|| Step::Tx(steps.clone(), End::Commit)))
                .collect(),
            _ => vec![],
        };
    };
    let mut out = Vec::new();
    let mut add = |f: &dyn Fn(&mut Option<Decl>, &mut Vec<Change>, &mut Vec<Query>, &mut bool)| {
        let mut new = (decl.clone(), changes.clone(), queries.clone(), *fail);
        f(&mut new.0, &mut new.1, &mut new.2, &mut new.3);
        out.push(Step::Run {
            decl: new.0,
            changes: new.1,
            queries: new.2,
            fail: new.3,
        });
    };
    add(&|d, _, _, _| *d = None);
    add(&|_, _, _, f| *f = false);
    if let Some(Decl::Rule(at, r)) = decl {
        for r in less_rule(r) {
            add(&|d, _, _, _| *d = Some(Decl::Rule(*at, r.clone())));
        }
    }
    let lists = without(changes)
        .into_iter()
        .chain(within(changes, less_change));
    for new in lists {
        add(&|_, c, _, _| c.clone_from(&new));
    }
    for new in without(queries)
        .into_iter()
        .chain(within(queries, less_query))
    {
        add(&|_, _, q, _| q.clone_from(&new));
    }
    out
}

/// Without definition `at`, if nothing reads it.
fn drop_def(c: &Case, at: usize) -> Option<Case> {
    let mut c = c.clone();
    let mut used = false;
    let mut lits = |b: &mut Vec<Lit>| {
        for l in b {
            if let Lit::Is(a) | Lit::Not(a) = l {
                move_rel(&mut a.rel, at, &mut used);
            }
        }
    };
    c.defs.remove(at);
    for r in c.defs.iter_mut().flat_map(|d| &mut d.rules) {
        lits(&mut r.body);
    }
    for s in &mut c.steps {
        s.all_mut(&mut |s| {
            if let Step::Run {
                decl,
                changes,
                queries,
                ..
            } = s
            {
                for ch in changes {
                    if let Change::Delete(_, b) | Change::Update(_, _, b) = ch {
                        lits(b);
                    }
                }
                queries.iter_mut().for_each(|q| lits(&mut q.body));
                if let Some(Decl::Rule(_, r)) = decl {
                    lits(&mut r.body);
                }
            }
        });
    }
    for s in &mut c.steps {
        s.all_mut(&mut |s| {
            let mut index = |d: &mut usize| {
                let mut r = Rel::Def(*d);
                move_rel(&mut r, at, &mut used);
                if let Rel::Def(i) = r {
                    *d = i;
                }
            };
            match s {
                Step::Drop(d) => index(d),
                Step::Run { decl: Some(d), .. } => match d {
                    Decl::Rule(d, _) | Decl::Again(d) => index(d),
                    Decl::Store(Rel::Def(d), _) => index(d),
                    _ => {}
                },
                _ => {}
            }
        });
    }
    (!used).then_some(c)
}

fn move_rel(r: &mut Rel, gone: usize, used: &mut bool) {
    if let Rel::Def(i) = r {
        *used |= *i == gone;
        *i -= usize::from(*i > gone);
    }
}

/// Every case that is a little smaller and still makes sense.
pub fn shrink(c: &Case, visit: &mut dyn FnMut(Case) -> ControlFlow<()>) -> ControlFlow<()> {
    let now = size(c);
    let mut offer = |d: Case| {
        if size(&d) < now && d.valid() {
            visit(d)?;
        }
        ControlFlow::Continue(())
    };
    let mut plain = vec![Case {
        big: false,
        ..c.clone()
    }];
    plain.push(Case {
        watch: false,
        ..c.clone()
    });
    plain.push(Case {
        prepared: false,
        ..c.clone()
    });
    for (i, n) in c.old.iter().enumerate() {
        for less in 0..*n {
            let mut d = c.clone();
            d.old[i] = less;
            plain.push(d);
        }
    }
    for d in plain {
        offer(d)?;
    }
    for steps in without(&c.steps) {
        offer(Case { steps, ..c.clone() })?;
    }
    for (i, s) in c.steps.iter().enumerate() {
        // The same steps, each on its own.
        if let Step::Tx(inner, _) = s {
            let mut steps = c.steps.clone();
            steps.splice(i..=i, inner.iter().cloned());
            offer(Case { steps, ..c.clone() })?;
        }
    }
    for d in (0..c.defs.len()).rev() {
        if let Some(d) = drop_def(c, d) {
            offer(d)?;
        }
    }
    for facts in without(&c.facts) {
        offer(Case { facts, ..c.clone() })?;
    }
    let less = |d: &Def| {
        let with = |rules| Def { rules, ..d.clone() };
        let mut out: Vec<Def> = without(&d.rules).into_iter().map(with).collect();
        out.extend(within(&d.rules, less_rule).into_iter().map(with));
        out
    };
    for defs in within(&c.defs, less) {
        offer(Case { defs, ..c.clone() })?;
    }
    for steps in within(&c.steps, less_step) {
        offer(Case { steps, ..c.clone() })?;
    }
    let less = |(r, row): &(usize, Row)| less_row(row).into_iter().map(|w| (*r, w)).collect();
    for facts in within(&c.facts, less) {
        offer(Case { facts, ..c.clone() })?;
    }
    ControlFlow::Continue(())
}

/// Whether a rule or a query divides or calculates, for the labels.
pub fn calculates(b: &[Lit]) -> bool {
    b.iter().any(|l| match l {
        Lit::Bump { .. } => true,
        Lit::Let(_, e) | Lit::Cmp(_, e, _) => {
            let mut n = 0;
            each_var(e, &mut |_| n += 1);
            matches!(e, Expr::Calc(..)) && n > 0 && expr_ty(e).is_some()
        }
        _ => false,
    })
}

/// Whether it uses a function of texts, for the labels.
pub fn calls(b: &[Lit]) -> bool {
    let call = |e: &Expr| matches!(e, Expr::Call(..));
    b.iter().any(|l| match l {
        Lit::Let(_, e) => call(e),
        Lit::Cmp(_, a, b) => call(a) || call(b),
        _ => false,
    })
}

/// Whether it calculates with dates or times, for the labels.
pub fn moments(b: &[Lit]) -> bool {
    let one = |e: &Expr| {
        let mut found = matches!(e, Expr::Part(..));
        if matches!(e, Expr::Calc(..)) {
            each_var(e, &mut |v| {
                found |= matches!(VARS[v].1, Ty::Date | Ty::Time);
            });
        }
        found
    };
    b.iter().any(|l| match l {
        Lit::Let(_, e) => one(e),
        Lit::Cmp(_, a, b) => one(a) || one(b),
        _ => false,
    })
}
