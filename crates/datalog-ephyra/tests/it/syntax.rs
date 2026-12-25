// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! The text of a program: what is written is what gets parsed, and no text at
//! all makes the engine panic or pass on an error of the database.

use std::ops::ControlFlow;

use ephyra::{classify, signature, Source, TestResult};
use mentat_datalog::ast::{
    Agg, Arg, Arith, Ask, Assign, Atom, Column, Func, Gone, Group, Literal, Merge, Op, Path,
    Relation, RowCheck, Rule, Shape, Sort, Statement, Term, Top,
};
use mentat_datalog::{parse, Db, Pos, Value};
use mentat_turso_conn::TursoConn;

/// Statements as tokens, and what stands between them. The spaces are used in
/// turn, and only where the tokens would otherwise run together must there be
/// any.
#[derive(Clone, Debug)]
pub struct Written {
    pub statements: Vec<(Statement, Vec<String>)>,
    pub gaps: Vec<&'static str>,
}

const GAPS: [&str; 7] = ["", " ", "\n", "\t", " % a (comment, \"so\n", "\r\n", "  "];

impl Written {
    pub fn text(&self) -> String {
        let mut out = String::new();
        let mut gaps = self.gaps.iter().cycle();
        for t in self.statements.iter().flat_map(|s| &s.1) {
            let gap = gaps.next().unwrap_or(&" ");
            // `E.pay` has no space before its dot.
            if t.len() > 1 && t.starts_with('.') {
                out += t;
                continue;
            }
            if gap.is_empty() && !out.is_empty() && joins(&out, t) {
                out.push(' ');
            }
            out += gap;
            out += t;
        }
        out
    }
}

/// Whether `t` right after `s` would read as something else.
fn joins(s: &str, t: &str) -> bool {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let (a, b) = (s.chars().last().unwrap(), t.chars().next().unwrap());
    let pair: String = [a, b].iter().collect();
    // `:-5` is allowed inside an atom.
    let number = t.len() > 1 && b == '-';
    // `… X.` and `next(…)`.
    let looks = s.strip_suffix('.').and_then(|s| s.chars().last());
    let looks = looks.is_some_and(|c| word(c) || c == ']') && b.is_ascii_lowercase();
    looks || (word(a) && word(b)) || (["?-", "<=", ">=", "!=", "=<"].contains(&&*pair) && !number)
}

fn word(g: &mut Source) -> String {
    // Also words that mean something elsewhere.
    let all = [
        "a", "b", "edge", "x1", "is_a", "of", "key", "min", "rel", "store", "frozen", "table",
        "history", "sum", "avg", "count", "no", "offset", "or",
    ];
    all[g.index(all.len())].into()
}

fn text(g: &mut Source) -> String {
    let all = [
        "", "a", "it's", "\"", "\\", "\n\t", "% no", "é", "日本", "Ab", "null", "a b", ". ?- x",
    ];
    all[g.index(all.len())].into()
}

fn quoted(g: &mut Source, s: &str) -> String {
    let q = if g.bool() { '"' } else { '\'' };
    let mut out = String::from(q);
    for c in s.chars() {
        match c {
            '\n' if g.bool() => out += "\\n",
            '\t' if g.bool() => out += "\\t",
            '\\' => out += "\\\\",
            c if c == q => out.extend(['\\', c]),
            c => out.push(c),
        }
    }
    out.push(q);
    out
}

fn constant(g: &mut Source) -> (Value, String) {
    match g.index(11) {
        9 => {
            let v = g
                .pick(&[Value::Date(-1), Value::Date(20_818), Value::Date(11_016)])
                .clone();
            let s = format!("date(\"{v}\")");
            (v, s)
        }
        10 => match g.index(3) {
            0 => {
                let v = Value::Time(*g.pick(&[-1, 0, 1_798_048_800_125_000]));
                let s = format!("time(\"{v}\")");
                (v, s)
            }
            1 => {
                let v = Value::Uuid([g.int(0u8..=255); 16]);
                let s = format!("uuid(\"{v}\")");
                (v, s)
            }
            _ => {
                let v = Value::Bytes(vec![0xab; g.index(3)]);
                let s = format!("bytes(\"{v}\")");
                (v, s)
            }
        },
        0 => (Value::Null, "null".into()),
        1 => {
            let b = g.bool();
            (Value::Bool(b), b.to_string())
        }
        2 => {
            let i = *g.pick(&[i64::MAX, i64::MIN, i64::MIN + 1, 1 << 53]);
            (Value::Int(i), i.to_string())
        }
        3 | 4 => {
            let i = g.int(-9i64..=99);
            (Value::Int(i), i.to_string())
        }
        5 => {
            let r = *g.pick(&[0.5, -2.0, 1e300, -1e-7, 0.1, f64::MAX, f64::MIN_POSITIVE]);
            (Value::Real(r), format!("{r:?}"))
        }
        6 => {
            let w = word(g);
            (Value::Text(w.clone()), w)
        }
        _ => {
            let s = text(g);
            let q = quoted(g, &s);
            (Value::Text(s), q)
        }
    }
}

fn plain(g: &mut Source, t: &mut Vec<String>) -> Term {
    let (term, text) = match g.index(8) {
        0 => (Term::Any, "_".to_string()),
        1..=3 => {
            let v = *g.pick(&["X", "Y", "Xs", "_a", "_1", "A_b"]);
            // A name that starts with `_` is a variable too.
            (Term::Var(v.into()), v.to_string())
        }
        4 => (Term::Param("p".into()), "$p".to_string()),
        _ => {
            let (v, s) = constant(g);
            (Term::Const(v), s)
        }
    };
    t.push(text);
    term
}

const FUNCS: [(Func, &str); 9] = [
    (Func::StartsWith, "starts_with"),
    (Func::EndsWith, "ends_with"),
    (Func::Contains, "contains"),
    (Func::Distance, "distance"),
    (Func::Date, "date"),
    (Func::Year, "year"),
    (Func::Month, "month"),
    (Func::Day, "day"),
    (Func::Micros, "micros"),
];

fn call(g: &mut Source, t: &mut Vec<String>, all: &[(Func, &str)]) -> Term {
    let (f, name) = *g.pick(all);
    t.extend([name.into(), "(".into()]);
    let mut arg = |end: &str| {
        let start = t.len();
        let mut term = plain(g, t);
        // `date("…")` is a constant.
        if matches!(term, Term::Any | Term::Const(Value::Null))
            || (f == Func::Date && matches!(term, Term::Const(_)))
        {
            t.truncate(start);
            t.push("X".into());
            term = Term::Var("X".into());
        }
        t.push(end.into());
        term
    };
    let args = match FUNCS[..4].iter().any(|x| x.0 == f) {
        true => vec![arg(","), arg(")")],
        false => vec![arg(")")],
    };
    Term::Call(f, args)
}

/// `[7, X]`, or `[a: 7, b: X]`
fn places(g: &mut Source, t: &mut Vec<String>, names: bool) -> Vec<Arg> {
    t.push("[".into());
    let named = names && g.bool_with(0.3);
    let mut args = Vec::new();
    for i in 0..g.int(1usize..=2) {
        if i > 0 {
            t.push(",".into());
        }
        let column = named.then(|| word(g));
        if let Some(c) = &column {
            t.extend([c.clone(), ":".into()]);
        }
        let start = t.len();
        let mut term = expr(g, t, 1, 0);
        if term == Term::Const(Value::Null) {
            t.truncate(start);
            t.push("X".into());
            term = Term::Var("X".into());
        }
        args.push(Arg {
            column,
            agg: None,
            term,
            pos: Pos::default(),
        });
    }
    t.push("]".into());
    args
}

/// `.pay` or `.base[2]`
fn column(g: &mut Source, t: &mut Vec<String>) -> Atom {
    let name = word(g);
    t.push(format!(".{name}"));
    let args = match g.bool_with(0.2) {
        true => places(g, t, true),
        false => Vec::new(),
    };
    Atom {
        name,
        path: None,
        args,
        pos: Pos::default(),
    }
}

/// `X.pay`, `emp[7]` or `emp[7].boss.pay`
fn lookup(g: &mut Source, t: &mut Vec<String>) -> Term {
    let row = g.bool_with(0.4);
    let mut out = match row {
        true => {
            let name = word(g);
            t.push(name.clone());
            Term::At(Box::new(Atom {
                name,
                path: None,
                args: places(g, t, true),
                pos: Pos::default(),
            }))
        }
        false => {
            t.push("X".into());
            Term::Var("X".into())
        }
    };
    for _ in 0..g.int(usize::from(!row)..=2) {
        out = Term::Dot(Box::new(out), Box::new(column(g, t)));
    }
    out
}

const AGGS: [(Agg, &str); 5] = [
    (Agg::Count, "count"),
    (Agg::Sum, "sum"),
    (Agg::Avg, "avg"),
    (Agg::Min, "min"),
    (Agg::Max, "max"),
];

/// `X, Y`
fn some_names(g: &mut Source, t: &mut Vec<String>) -> Vec<String> {
    let all = ["X", "Y", "_a"].map(String::from);
    let n = g.int(1usize..=3);
    for (i, v) in all[..n].iter().enumerate() {
        t.extend((i > 0).then(|| ",".to_string()));
        t.push(v.clone());
    }
    all[..n].to_vec()
}

/// `count(X, Y | a(X, Y))`, or `count(X, Y) per V`
fn group(g: &mut Source, t: &mut Vec<String>, per: bool) -> Term {
    let (agg, name) = *g.pick(&AGGS);
    t.extend([name.into(), "(".into()]);
    let mut what = Vec::new();
    for i in 0..2 {
        t.extend((i > 0).then(|| ",".to_string()));
        what.push(not_null(g, t, 1));
        if !matches!(agg, Agg::Sum | Agg::Avg) && g.bool() {
            break;
        }
    }
    let mut out = Group {
        agg,
        what,
        inside: Vec::new(),
        per: Vec::new(),
        shared: Default::default(),
        pos: Pos::default(),
    };
    match per {
        true => {
            t.extend([")".into(), "per".into()]);
            out.per = some_names(g, t);
        }
        false => {
            t.push("|".into());
            out.inside = literals(g, t, 0);
            t.push(")".into());
        }
    }
    Term::Of(Box::new(out))
}

/// `level` is that of what stands around it: a sum in a product needs brackets.
fn expr(g: &mut Source, t: &mut Vec<String>, depth: usize, level: usize) -> Term {
    if depth == 2 && g.bool_with(0.1) {
        return group(g, t, false);
    }
    if g.bool_with(0.1) {
        return call(g, t, &FUNCS);
    }
    if g.bool_with(0.08) {
        return lookup(g, t);
    }
    if depth == 0 || g.bool_with(0.4) {
        let start = t.len();
        let term = plain(g, t);
        if matches!(term, Term::Any | Term::Const(Value::Text(_))) {
            // `a*(…` starts a path, and neither `a -1` nor `_ -1` is a sum.
            t.truncate(start);
            t.push("7".into());
            return Term::Const(Value::Int(7));
        }
        return term;
    }
    let (op, sign, own) = *g.pick(&[
        (Arith::Add, "+", 1),
        (Arith::Sub, "-", 1),
        (Arith::Mul, "*", 2),
        (Arith::Div, "/", 2),
    ]);
    let brackets = own < level || g.bool_with(0.1);
    if brackets {
        t.push("(".into());
    }
    let a = expr(g, t, depth - 1, own);
    t.push(sign.into());
    // They group to the left.
    let b = expr(g, t, depth - 1, own + 1);
    if brackets {
        t.push(")".into());
    }
    Term::Calc(op, Box::new(a), Box::new(b))
}

fn atom(g: &mut Source, t: &mut Vec<String>, path: bool, head: bool) -> Atom {
    let name = word(g);
    // Not in facts.
    let path_allowed = path;
    let path = path
        .then(|| *g.pick(&[None, None, Some(Path::Plus), Some(Path::Star)]))
        .flatten();
    let mut s = name.clone();
    s += match path {
        None => "",
        Some(Path::Plus) => "+",
        Some(Path::Star) => "*",
    };
    t.extend([s, "(".into()]);
    let named = g.bool_with(0.4);
    let mut args = Vec::new();
    for i in 0..g.int(1usize..=3) {
        if i > 0 {
            t.push(",".into());
        }
        let column = named.then(|| word(g));
        if let Some(c) = &column {
            t.extend([c.clone(), ":".into()]);
        }
        let agg = if head && g.bool_with(0.2) {
            let (agg, name) = *g.pick(&[
                (Agg::Sum, "sum"),
                (Agg::Avg, "avg"),
                (Agg::Count, "count"),
                (Agg::Distinct, "count"),
                (Agg::Min, "min"),
                (Agg::Max, "max"),
            ]);
            t.extend([name.into(), "(".into()]);
            Some(agg)
        } else {
            None
        };
        let term = match agg {
            Some(Agg::Count) => Term::Any,
            Some(_) => expr(g, t, 1, 0),
            None if head => expr(g, t, 2, 0),
            None if path_allowed && g.bool_with(0.1) => lookup(g, t),
            None => plain(g, t),
        };
        if agg.is_some() {
            t.push(")".into());
        }
        args.push(Arg {
            column,
            agg,
            term,
            pos: Pos::default(),
        });
    }
    t.push(")".into());
    Atom {
        name,
        path,
        args,
        pos: Pos::default(),
    }
}

/// Conditions with commas between them, and with brackets up to so many levels deep.
fn literals(g: &mut Source, t: &mut Vec<String>, deep: usize) -> Vec<Literal> {
    let mut out = Vec::new();
    for i in 0..g.int(1usize..=3) {
        if i > 0 {
            t.push(",".into());
        }
        out.append(&mut condition(g, t, deep));
    }
    out
}

/// Several, if it's a chain or if the brackets around them say nothing.
fn condition(g: &mut Source, t: &mut Vec<String>, deep: usize) -> Vec<Literal> {
    if deep > 0 && g.bool_with(0.3) {
        let not = g.bool();
        if not {
            t.push("not".into());
        }
        t.push("(".into());
        let inside = match g.bool() {
            true => vec![Literal::Or(sides(g, t, deep - 1), Pos::default())],
            false => literals(g, t, deep - 1),
        };
        t.push(")".into());
        return match not {
            true => vec![Literal::Without(inside, Pos::default())],
            false => inside,
        };
    }
    let pos = Pos::default();
    // Not in brackets.
    vec![match g.index(if deep == 2 { 9 } else { 8 }) {
        8 => {
            t.extend(["N".into(), "=".into()]);
            let n = Term::Var("N".into());
            Literal::Compare(Op::Eq, n, group(g, t, true), pos)
        }
        6 => {
            let not = g.bool_with(0.3);
            if not {
                t.push("not".into());
            }
            let l = match g.bool() {
                true => {
                    let of = lookup(g, t);
                    let name = word(g);
                    t.extend([":".into(), name.clone()]);
                    Literal::Kind(of, name, pos)
                }
                false => Literal::There(lookup(g, t), pos),
            };
            match not {
                true => Literal::Without(vec![l], pos),
                false => l,
            }
        }
        7 => {
            let of = Term::Var("Y".into());
            t.push("Y".into());
            let of = Term::Dot(Box::new(of), Box::new(column(g, t)));
            t.extend(["is".into(), "null".into()]);
            Literal::Compare(Op::Eq, of, Term::Const(Value::Null), pos)
        }
        5 => return chain(g, t),
        4 => {
            let yes = g.bool();
            if !yes {
                t.push("not".into());
            }
            let test = call(g, t, &FUNCS[..3]);
            let yes = Term::Const(Value::Bool(yes));
            Literal::Compare(Op::Eq, test, yes, Pos::default())
        }
        0 => {
            t.push("not".into());
            Literal::Not(atom(g, t, true, false))
        }
        1 => {
            let (op, sign) = *g.pick(&[
                (Op::Eq, "="),
                (Op::Ne, "!="),
                (Op::Lt, "<"),
                (Op::Le, "<="),
                (Op::Gt, ">"),
                (Op::Ge, ">="),
            ]);
            let a = not_null(g, t, 2);
            t.push(sign.into());
            Literal::Compare(op, a, not_null(g, t, 2), Pos::default())
        }
        _ => Literal::Is(atom(g, t, true, false)),
    }]
}

/// `top 3 by X.pay per Y`, or nothing.
fn top(g: &mut Source, t: &mut Vec<String>, inside: Vec<Literal>) -> Vec<Literal> {
    if g.bool_with(0.8) {
        return inside;
    }
    let n = g.int(1u32..=3);
    t.extend(["top".into(), n.to_string(), "by".into()]);
    let by = not_null(g, t, 2);
    let per = match g.bool() {
        true => {
            t.push("per".into());
            some_names(g, t)
        }
        false => Vec::new(),
    };
    vec![Literal::Top(Box::new(Top {
        inside,
        n,
        by,
        per,
        pos: Pos::default(),
    }))]
}

/// The sides of an `or`. One that is itself an `or` counts as more sides.
fn sides(g: &mut Source, t: &mut Vec<String>, deep: usize) -> Vec<Vec<Literal>> {
    let mut out = Vec::new();
    for i in 0..g.int(2usize..=3) {
        if i > 0 {
            t.push("or".into());
        }
        // A comma next to an `or` needs brackets.
        let mut side = match g.bool_with(0.3) {
            true => {
                t.push("(".into());
                let side = literals(g, t, deep);
                t.push(")".into());
                side
            }
            false => condition(g, t, deep),
        };
        match side.as_mut_slice() {
            [Literal::Or(more, _)] => out.append(more),
            _ => out.push(side),
        }
    }
    out
}

/// `X.pay = null` is refused at once.
fn not_null(g: &mut Source, t: &mut Vec<String>, depth: usize) -> Term {
    let start = t.len();
    let term = expr(g, t, depth, 0);
    if term != Term::Const(Value::Null) {
        return term;
    }
    t.truncate(start);
    t.push("7".into());
    Term::Const(Value::Int(7))
}

/// `1 <= X < 5` is two comparisons.
fn chain(g: &mut Source, t: &mut Vec<String>) -> Vec<Literal> {
    let ways = match g.bool() {
        true => [(Op::Lt, "<"), (Op::Le, "<=")],
        false => [(Op::Gt, ">"), (Op::Ge, ">=")],
    };
    let mut out = Vec::new();
    let mut a = not_null(g, t, 1);
    for _ in 0..g.int(2usize..=3) {
        let (op, sign) = *g.pick(&ways);
        t.push(sign.into());
        let b = not_null(g, t, 1);
        out.push(Literal::Compare(op, a, b.clone(), Pos::default()));
        a = b;
    }
    out
}

/// With a shape, it is a `.change`.
fn relation(g: &mut Source, t: &mut Vec<String>, mut shape: Option<&mut Shape>) -> Relation {
    let name = word(g);
    let what = if shape.is_some() { "change" } else { "rel" };
    t.extend([".".into(), what.into(), name.clone(), "(".into()]);
    let mut r = Relation {
        name,
        columns: Vec::new(),
        key: Vec::new(),
        merge: None,
        table: None,
        search: Vec::new(),
        history: true,
        frozen: false,
        unique: Vec::new(),
        checks: Vec::new(),
        checked: None,
        pos: Pos::default(),
    };
    for i in 0..g.int(1usize..=3) {
        if i > 0 {
            t.push(",".into());
        }
        let name = word(g);
        t.push(name.clone());
        if let (Some(s), true) = (&mut shape, g.bool_with(0.3)) {
            let old = word(g);
            t.extend(["was".into(), old.clone()]);
            s.was.push((name.clone(), old));
        }
        let sql = g.bool_with(0.2).then(|| text(g));
        if let Some(s) = &sql {
            let s = quoted(g, s);
            t.push(s);
        }
        let ty = g
            .pick(&[
                "int", "real", "text", "bool", "edge", "date", "time", "uuid", "bytes",
            ])
            .to_string();
        let nullable = g.bool_with(0.2);
        t.extend([":".into(), ty.clone()]);
        if nullable {
            t.push("?".into());
        }
        let form = g.bool_with(0.2).then(|| {
            t.push("as".into());
            if g.bool() {
                t.push("unix".into());
                return "unix".to_string();
            }
            let s = text(g);
            let q = quoted(g, &s);
            t.push(q);
            s
        });
        if let (Some(s), true) = (&mut shape, g.bool_with(0.3)) {
            let (v, text) = constant(g);
            if v != Value::Null {
                t.extend(["=".into(), text]);
                s.fill.push((name.clone(), v));
            }
        }
        r.columns.push(Column {
            name,
            sql,
            ty,
            nullable,
            form,
            pos: Pos::default(),
        });
    }
    t.push(")".into());
    // The options, in any order.
    let mut options = vec![0, 1, 2, 3, 4, 5, 7, 8, 9];
    options.extend(shape.is_some().then_some(6));
    let mut checked = None;
    while !options.is_empty() && g.bool_with(0.6) {
        match options.remove(g.index(options.len())) {
            6 => {
                let c = word(g);
                t.extend(["drop".into(), c.clone()]);
                if let Some(s) = &mut shape {
                    s.drop.push(c);
                }
            }
            7 => {
                for _ in 0..g.int(1usize..=2) {
                    let (a, b) = (word(g), word(g));
                    t.extend(["unique".into(), a.clone(), ",".into(), b.clone()]);
                    r.unique.push(vec![a, b]);
                }
            }
            8 => {
                let on = g.bool();
                t.push(if on { "checked" } else { "unchecked" }.into());
                checked = Some(on);
            }
            9 => {
                t.push("{".into());
                let all = row_check(g, t, &r.columns, 2);
                t.push("}".into());
                r.checks.push(RowCheck {
                    all,
                    text: String::new(),
                    pos: Pos::default(),
                });
            }
            0 => {
                t.push("key".into());
                for i in 0..g.int(1usize..=2) {
                    if i > 0 {
                        t.push(",".into());
                    }
                    let k = word(g);
                    t.push(k.clone());
                    r.key.push(k);
                }
            }
            1 => {
                let (how, name) = *g.pick(&[(Merge::Min, "min"), (Merge::Max, "max")]);
                let c = word(g);
                t.extend(["merge", name, "(", &*c, ")"].map(String::from));
                r.merge = Some((how, c));
            }
            2 => {
                let s = text(g);
                t.push("table".into());
                let q = quoted(g, &s);
                t.push(q);
                r.table = Some(s);
            }
            3 => {
                for i in 0..g.int(1usize..=2) {
                    t.push(if i == 0 { "search" } else { "," }.into());
                    let c = word(g);
                    t.push(c.clone());
                    r.search.push(c);
                }
            }
            4 => {
                t.extend(["no".into(), "history".into()]);
                r.history = false;
            }
            _ => {
                t.push("frozen".into());
                r.frozen = true;
            }
        }
    }
    r.checked = checked;
    r
}

/// Conditions between braces, where a column stands by its name.
fn row_check(g: &mut Source, t: &mut Vec<String>, cols: &[Column], depth: usize) -> Vec<Literal> {
    let column = |g: &mut Source, t: &mut Vec<String>| {
        let c = cols[g.index(cols.len())].name.clone();
        t.push(c.clone());
        Term::Var(c)
    };
    let mut out = Vec::new();
    for i in 0..g.int(1usize..=2) {
        if i > 0 {
            t.push(",".into());
        }
        match g.index(if depth == 0 { 2 } else { 4 }) {
            0 => {
                let c = column(g, t);
                t.extend(["is".into(), "null".into()]);
                let null = Term::Const(Value::Null);
                out.push(Literal::Compare(Op::Eq, c, null, Pos::default()));
            }
            1 => {
                let a = column(g, t);
                t.push("<=".into());
                let b = match g.bool() {
                    true => column(g, t),
                    // A word that isn't a column, or a text in quotes.
                    false => {
                        let word = *g.pick(&["ann", "\"a\"", "\"edge\""]);
                        t.push(word.into());
                        Term::Const(Value::Text(word.trim_matches('"').into()))
                    }
                };
                out.push(Literal::Compare(Op::Le, a, b, Pos::default()));
            }
            2 => {
                t.extend(["not".into(), "(".into()]);
                let inside = row_check(g, t, cols, depth - 1);
                t.push(")".into());
                out.push(Literal::Without(inside, Pos::default()));
            }
            _ => {
                t.push("(".into());
                let mut sides = Vec::new();
                for i in 0..2 {
                    if i > 0 {
                        t.push("or".into());
                    }
                    t.push("(".into());
                    let side = row_check(g, t, cols, depth - 1);
                    t.push(")".into());
                    match side.as_slice() {
                        [Literal::Or(more, _)] => sides.extend(more.clone()),
                        _ => sides.push(side),
                    }
                }
                t.push(")".into());
                out.push(Literal::Or(sides, Pos::default()));
            }
        }
    }
    out
}

fn statement(g: &mut Source) -> (Statement, Vec<String>) {
    let mut t = Vec::new();
    let s = match g.index(10) {
        0 => Statement::Relation(relation(g, &mut t, None)),
        1 => {
            let mut shape = Shape::default();
            let mut r = relation(g, &mut t, Some(&mut shape));
            if r.table.is_none() {
                // Then `as` is about the old values.
                for c in &mut r.columns {
                    shape
                        .forms
                        .extend(c.form.take().map(|f| (c.name.clone(), f)));
                }
            }
            Statement::Reshape(r, shape)
        }
        2 => Statement::Fact(atom(g, &mut t, false, false)),
        3 if g.bool_with(0.3) => {
            let arg = |term, agg| Arg {
                column: None,
                agg,
                term,
                pos: Pos::default(),
            };
            t.push("Xs".into());
            let mut args = vec![arg(Term::Var("Xs".into()), None)];
            let name = word(g);
            t.push(format!(".{name}"));
            if g.bool_with(0.3) {
                args.extend(places(g, &mut t, false));
            }
            t.push("=".into());
            args.push(match g.bool_with(0.3) {
                true => {
                    t.extend(["sum".into(), "(".into()]);
                    let term = expr(g, &mut t, 1, 0);
                    t.push(")".into());
                    arg(term, Some(Agg::Sum))
                }
                false => arg(expr(g, &mut t, 1, 0), None),
            });
            t.push(":-".into());
            let head = Atom {
                name,
                path: None,
                args,
                pos: Pos::default(),
            };
            Statement::Rule(Rule {
                head,
                body: literals(g, &mut t, 2),
                property: true,
            })
        }
        3 => {
            let head = atom(g, &mut t, false, true);
            t.push(":-".into());
            let body = literals(g, &mut t, 2);
            let body = top(g, &mut t, body);
            Statement::Rule(Rule {
                head,
                body,
                property: false,
            })
        }
        4 => {
            let name = word(g);
            t.extend([".".into(), "store".into(), name.clone()]);
            let path = *g.pick(&[None, Some(Path::Plus), Some(Path::Star)]);
            t.extend(path.map(|p| if p == Path::Plus { "+" } else { "*" }.into()));
            return (Statement::Store(name, path, Pos::default()), t);
        }
        7 | 8 => {
            let s = written(g, &mut t);
            t.push(".".into());
            return (s, t);
        }
        n @ (5 | 6) => {
            t.extend((n == 6).then(|| "-".into()));
            t.push(":-".into());
            // It is kept, so it can't use parameters.
            let (body, tokens) = loop {
                let mut tokens = Vec::new();
                let body = literals(g, &mut tokens, 2);
                if !tokens.iter().any(|t| t.starts_with('$')) {
                    break (body, tokens);
                }
            };
            t.extend(tokens);
            match n {
                5 => Statement::Deny(body, Pos::default()),
                _ => Statement::Allow(body, Pos::default()),
            }
        }
        _ => {
            t.push("?-".into());
            let body = literals(g, &mut t, 2);
            let body = top(g, &mut t, body);
            let mut ask = Ask::default();
            // `limit` and `offset` don't go with `top`.
            let mut parts = match body[..] {
                [Literal::Top(_)] => vec![0, 3],
                _ => vec![0, 1, 2, 3],
            };
            while !parts.is_empty() {
                let part = parts.remove(g.index(parts.len()));
                if g.bool_with(0.7) {
                    continue;
                }
                match part {
                    0 => {
                        t.extend(["as".into(), "of".into()]);
                        ask.at = Some(plain(g, &mut t));
                    }
                    1 => {
                        t.push("limit".into());
                        ask.limit = Some(plain(g, &mut t));
                    }
                    2 => {
                        t.push("offset".into());
                        ask.offset = Some(plain(g, &mut t));
                    }
                    _ => {
                        t.extend(["order".into(), "by".into()]);
                        for i in 0..g.int(1usize..=3) {
                            if i > 0 {
                                t.push(",".into());
                            }
                            let column = g.pick(&["X", "Y", "Order"]).to_string();
                            t.push(column.clone());
                            let down = g.bool();
                            if down || g.bool_with(0.3) {
                                t.push(if down { "desc" } else { "asc" }.into());
                            }
                            let pos = Pos::default();
                            ask.order.push(Sort { column, down, pos });
                        }
                    }
                }
            }
            Statement::Query(body, ask, Pos::default())
        }
    };
    if !matches!(s, Statement::Relation(_) | Statement::Reshape(..)) {
        t.push(".".into());
    }
    (s, t)
}

/// `X.a := …`, `emp[7] := (…)`, `-emp[7]` or `-emp(…)`
fn written(g: &mut Source, t: &mut Vec<String>) -> Statement {
    let what = g.int(0..4);
    let pos = Pos::default();
    let body = |g: &mut Source, t: &mut Vec<String>| match g.bool() {
        true => {
            t.push(":-".into());
            literals(g, t, 2)
        }
        false => Vec::new(),
    };
    let row = |g: &mut Source, t: &mut Vec<String>| {
        let name = word(g);
        t.push(name.clone());
        Atom {
            name,
            path: None,
            args: places(g, t, true),
            pos,
        }
    };
    let new = |g: &mut Source, t: &mut Vec<String>| match g.int(0..4) {
        0 => {
            t.push("null".into());
            Term::Const(Value::Null)
        }
        1 => lookup(g, t),
        _ => loop {
            let mut tokens = Vec::new();
            let v = plain(g, &mut tokens);
            // That is no value.
            if v != Term::Any {
                t.extend(tokens);
                break v;
            }
        },
    };
    match what {
        0 => {
            let mut all = Vec::new();
            for i in 0..g.int(1..=2) {
                if i > 0 {
                    t.push(",".into());
                }
                let place = loop {
                    let mut tokens = Vec::new();
                    let place = lookup(g, &mut tokens);
                    if let Term::Dot(..) = place {
                        t.extend(tokens);
                        break place;
                    }
                };
                t.push(":=".into());
                let to = new(g, t);
                all.push(Assign { place, to, pos });
            }
            Statement::Set(all, body(g, t), pos)
        }
        1 => {
            let at = row(g, t);
            t.extend([":=".into(), "(".into()]);
            let mut values = Vec::new();
            for i in 0..g.int(1..=3) {
                if i > 0 {
                    t.push(",".into());
                }
                let name = word(g);
                t.extend([name.clone(), ":".into()]);
                values.push(Arg {
                    column: Some(name),
                    agg: None,
                    term: new(g, t),
                    pos,
                });
            }
            t.push(")".into());
            Statement::Put(at, values, body(g, t))
        }
        2 => {
            t.push("-".into());
            let of = match g.bool() {
                true => Term::At(Box::new(row(g, t))),
                false => {
                    t.push("X".into());
                    Term::Var("X".into())
                }
            };
            Statement::Remove(Gone::Thing(of), body(g, t), pos)
        }
        _ => {
            t.push("-".into());
            let a = atom(g, t, false, false);
            Statement::Remove(Gone::Rows(a), body(g, t), pos)
        }
    }
}

pub fn source(g: &mut Source) -> Written {
    let statements = (0..g.int(1usize..=4)).map(|_| statement(g)).collect();
    let gaps = (0..g.int(1usize..=9)).map(|_| *g.pick(&GAPS)).collect();
    Written { statements, gaps }
}

/// Fewer statements, and plainer spaces. The statements stay whole.
pub fn less_source(
    s: &Written,
    visit: &mut dyn FnMut(Written) -> ControlFlow<()>,
) -> ControlFlow<()> {
    if s.statements.len() > 1 {
        for i in 0..s.statements.len() {
            let mut t = s.clone();
            t.statements.remove(i);
            visit(t)?;
        }
    }
    for i in 0..s.gaps.len() {
        if s.gaps.len() > 1 {
            let mut t = s.clone();
            t.gaps.remove(i);
            visit(t)?;
        }
        if s.gaps[i] != " " {
            let mut t = s.clone();
            t.gaps[i] = " ";
            visit(t)?;
        }
    }
    ControlFlow::Continue(())
}

pub fn parses_back(s: Written) {
    let text = s.text();
    let got = parse(&text).unwrap_or_else(|e| {
        signature("refused");
        panic!("{e}\n{text}")
    });
    let want: Vec<&Statement> = s.statements.iter().map(|s| &s.0).collect();
    let found: Vec<&Statement> = got.iter().map(|s| &s.0).collect();
    assert_eq!(want, found, "{text}");
    // The catalog keeps this text, and reads it when the file is opened.
    for (s, src) in &got {
        let again = parse(src).unwrap();
        assert_eq!(again.len(), 1, "{src}");
        assert_eq!(again[0].0, *s, "{src}");
    }
}

const PIECES: [&str; 147] = [
    "e",
    "k",
    "to",
    "m",
    "f",
    "X",
    "Y",
    "Z",
    "_",
    "_a",
    "$p",
    "1",
    "0",
    "-1",
    "2.5",
    "a",
    "\"b\"",
    "''",
    "null",
    "true",
    "(",
    ")",
    "(",
    ")",
    ",",
    ",",
    ":",
    ".",
    ".",
    "?",
    ":-",
    "?-",
    "=",
    "!=",
    "<",
    ">=",
    "+",
    "-",
    "*",
    "/",
    "not",
    ".rel",
    "int",
    "text?",
    "key",
    "merge",
    "min(",
    "max(",
    "sum(",
    "avg(",
    "count()",
    "table",
    "\"t\"",
    "no history",
    "frozen",
    ".store",
    "delete",
    "update",
    "as of",
    "order by X",
    "order by Y desc, X",
    "limit 1",
    "limit $p",
    "offset 1",
    "offset $p",
    "e(X, Y)",
    "e(1, X)",
    "k(id: X, x: Y)",
    "k(id: 1, x: 2)",
    "to(X, Y)",
    "m(X, Y)",
    "e+(X, Y)",
    "to*(X, Z)",
    "f(X)",
    "X = Y + 1",
    "contains(X, a)",
    "not ends_with(X, Y)",
    "distance(X, a) < 2",
    "match(X, \"a b*\")",
    "match(X, $p, Y)",
    "n(X, Y)",
    "search b",
    "X = distance(Y, a)",
    "Y = X * 0.5",
    "\"",
    "\\",
    "[",
    "é",
    "9223372036854775807",
    ";",
    "date(",
    "year(",
    "micros(",
    "\"2026-12-31\"",
    "\"2026-02-30\"",
    "date(\"2026-12-31\")",
    "time(\"2026-12-31 18:00\")",
    "bytes(\"00\")",
    "on",
    "at",
    ": date",
    "as unix",
    ".change",
    ".change e(a: int, b: int)",
    "was a",
    "= 1",
    "drop b",
    ".change k(id: int, y was x: text) key id",
    "or",
    "not (",
    "((",
    "))",
    "(e(X, Y) or f(X))",
    "not (e(X, Y), Y > 1)",
    "(X = 1 or not (to(X, Z)))",
    "1 <= X <= 5",
    "X: k",
    "X.x",
    "X.x = Y",
    "k[1]",
    "k[X].x > 0",
    "k[id: Y]",
    "X.x is null",
    "not k[1]",
    "X.up.x",
    ".x",
    "X.dbl = Y :- X: k, Y = X.x * 2",
    ":=",
    "k[1].x := 2",
    "X.x := X.x + 1 :- X: k",
    "k[X] := (x: Y) :- to(X, Y)",
    "-k[1]",
    "-e(X, Y) :- f(X)",
    "-X :- X: k, X.x > 1",
    "k[1].x := null",
    "|",
    "| e(X, Y))",
    "count(X |",
    "sum(Y, X |",
    "max(X |",
    "= count(X) per Y",
    "N = sum(X, Y) per",
    "per X",
    "per X, Y",
    "top 2 by X",
    "top 1 by count(X | e(X, Y))",
    "top",
];

/// Pieces of programs, sometimes in an order that means something.
pub fn wild(g: &mut Source) -> Vec<&'static str> {
    let mut out = Vec::new();
    for _ in 0..g.int(1usize..=4) {
        match g.index(5) {
            0 => out.push("?-"),
            1 => out.extend([*g.pick(&["f(X)", "to(X, Y)", "m(X, Y)", "h(X, X)"]), ":-"]),
            2 => out.push(*g.pick(&["delete e(X, Y)", "update k(id: X, x: Y)", ".rel n("])),
            _ => {}
        }
        for i in 0..g.int(1usize..=4) {
            if i > 0 && g.bool_with(0.8) {
                out.push(",");
            }
            // Whole conditions, or anything.
            out.push(
                PIECES[if g.bool_with(0.7) {
                    g.int(58usize..=68)
                } else {
                    g.index(PIECES.len())
                }],
            );
        }
        out.push(".");
    }
    out
}

pub fn less_wild(
    // As the generator makes them.
    #[allow(clippy::ptr_arg)] v: &Vec<&'static str>,
    visit: &mut dyn FnMut(Vec<&'static str>) -> ControlFlow<()>,
) -> ControlFlow<()> {
    for i in 0..v.len() {
        let mut w = v.clone();
        w.remove(i);
        visit(w)?;
    }
    ControlFlow::Continue(())
}

pub fn never_breaks(v: Vec<&'static str>) -> TestResult {
    let text = v.join(" ");
    let mut db = Db::open(TursoConn::open(":memory:").unwrap()).unwrap();
    db.set_max_rounds(20);
    db.run(
        ".rel e(a: int, b: int) .rel k(id: int, x: int?) key id
         .rel m(a: int, d: int) key a merge min(d)
         .rel n(a: int, b: text) search b
         n(1, a). n(2, ab).
         e(1, 2). e(2, 3). e(3, 1). k(1, 2). k(2, null).
         to(A, B) :- e(A, B). to(A, C) :- to(A, B), e(B, C).
         m(A, 0) :- e(A, _). m(B, D) :- m(A, C), e(A, B), D = C + 1.",
    )
    .unwrap();
    let got = db.run_with(&text, &[("p", Value::Int(1))]);
    classify(got.is_ok(), "runs");
    if let Err(e) = got {
        let m = e.to_string();
        if m.contains("database error") {
            signature("database error");
            return TestResult::fail(format!("{m}\n{text}"));
        }
        if let Some(p) = e.pos {
            let line = text.lines().nth(p.line.wrapping_sub(1) as usize);
            let ok = p.line >= 1
                && p.col >= 1
                && p.col as usize <= line.unwrap_or("").chars().count() + 1;
            if !ok {
                signature("a place outside of the text");
                return TestResult::fail(format!("{m}\n{text}"));
            }
        }
        // Nothing is left over.
        let q = db.run("?- to(1, X). ?- e(X, Y). ?- m(1, X). ?- k(id: X).");
        let n: Vec<usize> = q.unwrap().iter().map(|a| a.rows.len()).collect();
        assert_eq!(n, [3, 3, 1, 2], "{text}");
    }
    TestResult::Pass
}
