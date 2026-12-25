// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Random programs, compared with an evaluator that tries every value and
//! repeats each group of rules until nothing changes.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use mentat_datalog::ast::{Agg, Arith, Atom, Literal, Merge, Op, Rule, Statement, Term};
use mentat_datalog::{parse, Value};

use crate::{db, show};

const COLUMNS: [(&str, &[&str]); 3] = [("e", &["a", "b"]), ("k", &["id", "x", "y"]), ("u", &["a"])];

/// Relations that depend on each other, in the order they can be computed.
/// `m`, `w` keep the smallest last column, and `x` the largest.
/// `s0` and `s1` sum or count, and values above 4 come only from them.
const GROUPS: [&[&str]; 9] = [
    &["d0"],
    &["d1", "d2"],
    &["m", "w"],
    &["d3"],
    &["x"],
    &["d4"],
    &["s0"],
    &["s1"],
    &["d5"],
];

/// What a rule body may read: name and number of columns.
type Rels = [(String, usize)];

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % n
    }
}

type Rows = BTreeSet<Vec<Option<i64>>>;

/// `e(a, b)` and `u(a)` are sets; `k(id, x?, y)` has a key and an optional
/// column.
fn program(r: &mut Rng) -> String {
    let mut s = ".rel e(a: int, b: int)\n.rel k(id: int, x: int?, y: int) key id\n\
                 .rel u(a: int)\n"
        .to_string();
    for _ in 0..4 + r.below(9) {
        writeln!(s, "e({}, {}).", r.below(5), r.below(5)).unwrap();
    }
    for id in 0..5 {
        let x = match r.below(6) {
            5 => "null".to_string(),
            n => n.to_string(),
        };
        if r.below(6) > 0 {
            writeln!(s, "k({id}, {x}, {}).", r.below(5)).unwrap();
        }
    }
    for _ in 0..1 + r.below(4) {
        writeln!(s, "u({}).", r.below(5)).unwrap();
    }
    s += ".rel m(a: int, v: int) key a merge min(v)\n\
          .rel w(a: int, b: int, v: int) key a, b merge min(v)\n\
          .rel x(a: int, v: int) key a merge max(v)\n";
    let mut done: Vec<(String, usize)> = Vec::new();
    for group in GROUPS {
        let members: Vec<(String, usize)> = group
            .iter()
            .map(|n| {
                let width = match *n {
                    "m" | "x" => 2,
                    "w" => 3,
                    _ => 1 + r.below(2),
                };
                (n.to_string(), width)
            })
            .collect();
        for (name, width) in &members {
            if name.starts_with('s') {
                s += &summed(r, name, *width, &done);
                continue;
            }
            // This one starts the recursion, if there is any.
            let (b, vars) = simple(r, &done);
            let head: Vec<String> = (0..*width).map(|_| term(r, &vars, 8)).collect();
            writeln!(s, "{name}({}) :- {b}.", head.join(", ")).unwrap();
            for _ in 0..r.below(3) {
                let rule = if name.starts_with('d') {
                    recursive(r, name, *width, &members, &done)
                } else {
                    recursive_merge(r, name, *width, &members, &done)
                };
                s += &rule;
            }
        }
        done.extend(members);
    }
    // All of each relation, and the part for one value, which can be pushed.
    for (name, width) in &done {
        let args = &["X", "Y", "Z"][..*width];
        writeln!(s, "?- {name}({}).", args.join(", ")).unwrap();
        let mut args = args.to_vec();
        args[r.below(*width)] = ["0", "1", "2", "3", "4"][r.below(5)];
        writeln!(s, "?- {name}({}).", args.join(", ")).unwrap();
    }
    for _ in 0..2 {
        writeln!(s, "?- {}.", body(r, &done, &done).0).unwrap();
    }
    // Conditions that would add to a sum if they were pushed into it.
    for (name, width) in done.iter().filter(|d| d.0.starts_with('s')) {
        let n = if *width == 2 { "X, N" } else { "X" };
        let v = r.below(5);
        writeln!(s, "?- {name}({n}), k(y: X, x: {v}).").unwrap();
        writeln!(s, "?- {name}({n}), k(id: X, y: {v}).").unwrap();
    }
    s
}

fn summed(r: &mut Rng, name: &str, width: usize, done: &Rels) -> String {
    let (b, vars) = if r.below(3) == 0 {
        body(r, done, done)
    } else {
        simple(r, done)
    };
    let v = term(r, &vars, 6);
    let agg = match r.below(7) {
        0 => "count()".to_string(),
        1 => format!("count({v})"),
        2 => format!("min({v})"),
        3 => format!("max({v})"),
        4 => format!("sum({v} * 2 + {})", term(r, &vars, 3)),
        _ => format!("sum({v})"),
    };
    if width == 1 {
        return format!("{name}({agg}) :- {b}.\n");
    }
    format!("{name}({}, {agg}) :- {b}.\n", term(r, &vars, 8))
}

fn recursive(r: &mut Rng, name: &str, width: usize, group: &Rels, done: &Rels) -> String {
    let mut all = done.to_vec();
    // Three times as likely as the others.
    for _ in 0..3 {
        all.extend(group.to_vec());
    }
    let (mut b, mut vars) = body(r, &all, done);
    if name != "d5" && !vars.is_empty() && r.below(3) == 0 {
        let v = term(r, &vars, 99);
        let (op, limit) = [("+ 1", "< 5"), ("- 1", ">= 0")][r.below(2)];
        b += &format!(", N = {v} {op}, N {limit}");
        vars.push("N".into());
    }
    let head: Vec<String> = (0..width).map(|_| term(r, &vars, 8)).collect();
    format!("{name}({}) :- {b}.\n", head.join(", "))
}

/// `C` is a value being minimized, and `D` the one made from it.
fn recursive_merge(r: &mut Rng, name: &str, width: usize, group: &Rels, done: &Rels) -> String {
    let (b, mut vars) = simple(r, done);
    let (from, w) = group[r.below(group.len())].clone();
    let mut args: Vec<String> = Vec::new();
    for _ in 1..w {
        let v = ["X", "Y", "Z", "W"][r.below(4)].to_string();
        if !vars.contains(&v) {
            vars.push(v.clone());
        }
        args.push(v);
    }
    let step = term(r, &vars, 3);
    let (d, test) = if name == "x" {
        (
            [format!("C - {step}"), "C".into()][r.below(2)].clone(),
            "C > 1",
        )
    } else {
        (
            [format!("C + {step}"), "C".into()][r.below(2)].clone(),
            "C <= 3",
        )
    };
    // Values stay in 0..5, where the evaluator looks.
    let limit = if name == "x" { ">= 0" } else { "< 5" };
    let test = if r.below(4) == 0 {
        format!(", {test}")
    } else {
        String::new()
    };
    let head: Vec<String> = (1..width)
        // Often the same column that was read, so that it can be pushed.
        .map(|i| match args.get(i) {
            Some(a) if r.below(2) == 0 => a.clone(),
            _ => term(r, &vars, 8),
        })
        .collect();
    format!(
        "{name}({}, D) :- {b}, {from}({}, C), D = {d}, D {limit}{test}.\n",
        head.join(", "),
        args.join(", ")
    )
}

/// A bound variable, or once in `n` a constant.
fn term(r: &mut Rng, vars: &[String], n: usize) -> String {
    if vars.is_empty() || r.below(n) == 0 {
        r.below(5).to_string()
    } else {
        vars[r.below(vars.len())].clone()
    }
}

fn atom(r: &mut Rng, rels: &Rels, arg: &mut dyn FnMut(&mut Rng) -> String) -> String {
    let i = r.below(3 + 2 * rels.len());
    if i < 3 {
        let (name, cols) = COLUMNS[i];
        let mut args = Vec::new();
        for c in cols {
            // Leave some columns out, but keep at least the first.
            if args.is_empty() || r.below(3) > 0 {
                let t = if *c == "x" && r.below(6) == 0 {
                    "null".to_string()
                } else {
                    arg(r)
                };
                args.push(format!("{c}: {t}"));
            }
        }
        return format!("{name}({})", args.join(", "));
    }
    let (name, width) = &rels[(i - 3) / 2];
    let args: Vec<String> = (0..*width).map(|_| arg(r)).collect();
    format!("{name}({})", args.join(", "))
}

/// One or two atoms without conditions, which usually hold for something.
fn simple(r: &mut Rng, rels: &Rels) -> (String, Vec<String>) {
    let mut vars = Vec::new();
    let mut parts = Vec::new();
    for v in [["X", "Y", "Z"], ["Z", "W", "X"]]
        .iter()
        .take(1 + r.below(2))
    {
        let mut left = v.iter();
        parts.push(atom(r, rels, &mut |_| {
            let v = left.next().unwrap().to_string();
            if !vars.contains(&v) {
                vars.push(v.clone());
            }
            v
        }));
    }
    (parts.join(", "), vars)
}

/// A body whose atoms read `rels`, or `low` under `not`, and its variables.
fn body(r: &mut Rng, rels: &Rels, low: &Rels) -> (String, Vec<String>) {
    let mut vars: Vec<String> = Vec::new();
    let mut parts = Vec::new();
    for _ in 0..1 + r.below(3) {
        parts.push(atom(r, rels, &mut |r| match r.below(8) {
            0 => "_".to_string(),
            1 if r.below(2) == 0 => r.below(5).to_string(),
            _ => {
                let v = ["X", "Y", "Z", "W"][r.below(4)].to_string();
                if !vars.contains(&v) {
                    vars.push(v.clone());
                }
                v
            }
        }));
    }
    if r.below(4) == 0 {
        let a = atom(r, low, &mut |r| match r.below(4) {
            0 => "_".to_string(),
            _ => term(r, &vars, 5),
        });
        parts.push(format!("not {a}"));
    }
    if r.below(4) == 0 {
        let op = ["=", "!=", "<", "<=", ">", ">="][r.below(6)];
        let calc = ["", "", " + 1", " - 1", " * 2", " / 2", " / Q", " * (Q + 1)"][r.below(8)];
        let calc = calc.replace('Q', &term(r, &vars, 99).replace('0', "1"));
        parts.push(format!(
            "{} {op} {}{calc}",
            term(r, &vars, 4),
            term(r, &vars, 2)
        ));
    }
    // Order must not matter.
    let k = r.below(parts.len());
    parts.rotate_left(k);
    (parts.join(", "), vars)
}

fn value(t: &Term, env: &BTreeMap<String, i64>) -> Option<i64> {
    match t {
        Term::Var(v) => env.get(v).copied(),
        Term::Const(Value::Int(i)) => Some(*i),
        Term::Calc(Arith::Add, a, b) => Some(value(a, env)? + value(b, env)?),
        Term::Calc(Arith::Sub, a, b) => Some(value(a, env)? - value(b, env)?),
        Term::Calc(Arith::Mul, a, b) => Some(value(a, env)? * value(b, env)?),
        Term::Calc(Arith::Div, a, b) => value(a, env)?.checked_div(value(b, env)?),
        _ => None,
    }
}

/// The column that an atom's argument `i` is for.
fn position(a: &Atom, i: usize) -> usize {
    match &a.args[i].column {
        None => i,
        Some(c) => {
            let cols = COLUMNS.iter().find(|x| x.0 == a.name).unwrap().1;
            cols.iter().position(|x| x == c).unwrap()
        }
    }
}

/// How many rows match.
fn matches(a: &Atom, rows: &BTreeMap<String, Rows>, env: &BTreeMap<String, i64>) -> usize {
    let empty = Rows::new();
    let found = rows.get(&a.name).unwrap_or(&empty).iter().filter(|row| {
        a.args.iter().enumerate().all(|(i, arg)| {
            let i = position(a, i);
            match &arg.term {
                Term::Any => true,
                Term::Const(Value::Null) => row[i].is_none(),
                t => row[i].is_some() && row[i] == value(t, env),
            }
        })
    });
    found.count()
}

fn each_var<'a>(t: &'a Term, f: &mut dyn FnMut(&'a String)) {
    match t {
        Term::Var(v) => f(v),
        Term::Calc(_, a, b) => {
            each_var(a, f);
            each_var(b, f);
        }
        _ => {}
    }
}

fn holds(l: &Literal, rows: &BTreeMap<String, Rows>, env: &BTreeMap<String, i64>) -> bool {
    match l {
        Literal::Is(a) => matches(a, rows, env) > 0,
        Literal::Not(a) => matches(a, rows, env) == 0,
        Literal::Compare(op, a, b, _) => {
            // Dividing by zero gives no value, so nothing holds.
            let (Some(a), Some(b)) = (value(a, env), value(b, env)) else {
                return false;
            };
            match op {
                Op::Eq => a == b,
                Op::Ne => a != b,
                Op::Lt => a < b,
                Op::Le => a <= b,
                Op::Gt => a > b,
                Op::Ge => a >= b,
            }
        }
        // `conditions.rs` has these.
        _ => unreachable!(),
    }
}

/// Values to try for a variable: those in a column where it stands, or 0..5 if
/// only a calculation gives it one.
fn candidates(var: &str, body: &[Literal], rows: &BTreeMap<String, Rows>) -> BTreeSet<i64> {
    for l in body {
        let Literal::Is(a) = l else { continue };
        for (i, arg) in a.args.iter().enumerate() {
            if arg.term == Term::Var(var.to_string()) {
                let i = position(a, i);
                let rows = rows.get(&a.name).into_iter().flatten();
                return rows.filter_map(|r| r[i]).collect();
            }
        }
    }
    (0..5).collect()
}

/// Every assignment to the body's variables under which it holds.
fn solve(body: &[Literal], rows: &BTreeMap<String, Rows>) -> Vec<BTreeMap<String, i64>> {
    let mut vars: Vec<&String> = Vec::new();
    // Each literal is tested as soon as its last variable has a value.
    let mut tests: Vec<(usize, &Literal)> = Vec::new();
    for l in body {
        let terms: Vec<&Term> = match l {
            Literal::Is(a) | Literal::Not(a) => a.args.iter().map(|a| &a.term).collect(),
            Literal::Compare(_, a, b, _) => vec![a, b],
            _ => unreachable!(),
        };
        let mut last = 0;
        for t in terms {
            each_var(t, &mut |v| {
                let i = vars.iter().position(|x| *x == v).unwrap_or_else(|| {
                    vars.push(v);
                    vars.len() - 1
                });
                last = last.max(i + 1);
            });
        }
        tests.push((last, l));
    }
    let mut envs = vec![BTreeMap::new()];
    for n in 0..=vars.len() {
        if n > 0 {
            let var = vars[n - 1];
            let values = &candidates(var, body, rows);
            envs = envs
                .into_iter()
                .flat_map(|env| {
                    values.iter().map(move |i| {
                        let mut env = env.clone();
                        env.insert(var.clone(), *i);
                        env
                    })
                })
                .collect();
        }
        envs.retain(|env| tests.iter().all(|(k, l)| *k != n || holds(l, rows, env)));
    }
    envs
}

/// The last head column, over every combination of matching rows.
fn aggregate(r: &Rule, rows: &BTreeMap<String, Rows>) -> Rows {
    let (last, group) = r.head.args.split_last().unwrap();
    let mut groups: BTreeMap<Vec<Option<i64>>, Vec<i64>> = BTreeMap::new();
    for env in solve(&r.body, rows) {
        let mut times = 1;
        for l in &r.body {
            if let Literal::Is(a) = l {
                times *= matches(a, rows, &env);
            }
        }
        let key = group.iter().map(|a| value(&a.term, &env)).collect();
        let v = value(&last.term, &env).unwrap_or(0);
        let all = groups.entry(key).or_default();
        all.extend(std::iter::repeat_n(v, times));
    }
    groups
        .into_iter()
        .map(|(mut key, v)| {
            key.push(Some(match last.agg.unwrap() {
                Agg::Sum => v.iter().sum(),
                Agg::Avg => unreachable!("`agg` makes only ints"),
                Agg::Count => v.len() as i64,
                Agg::Distinct => v.iter().collect::<BTreeSet<_>>().len() as i64,
                Agg::Min => *v.iter().min().unwrap(),
                Agg::Max => *v.iter().max().unwrap(),
                Agg::Nth(_) => unreachable!("not written in a head"),
            }));
            key
        })
        .collect()
}

/// Keep the smallest or largest last column for each value of the others.
fn merge(rows: &Rows, how: Merge) -> Rows {
    let mut best: BTreeMap<Vec<Option<i64>>, i64> = BTreeMap::new();
    for r in rows {
        let (v, key) = r.split_last().unwrap();
        let v = v.unwrap();
        let b = best.entry(key.to_vec()).or_insert(v);
        *b = match how {
            Merge::Min => v.min(*b),
            Merge::Max => v.max(*b),
        };
    }
    best.into_iter()
        .map(|(mut key, v)| {
            key.push(Some(v));
            key
        })
        .collect()
}

/// The answers to the program's queries, given their column names.
fn reference(src: &str, columns: &[Vec<String>]) -> Vec<Vec<String>> {
    let mut rows: BTreeMap<String, Rows> = BTreeMap::new();
    let (mut rules, mut queries): (Vec<Rule>, _) = (Vec::new(), Vec::new());
    let mut merges: BTreeMap<String, Merge> = BTreeMap::new();
    for (s, _) in parse(src).unwrap() {
        match s {
            Statement::Relation(d) => {
                merges.extend(d.merge.map(|m| (d.name, m.0)));
            }
            Statement::Fact(a) => {
                let row = a.args.iter().map(|a| value(&a.term, &BTreeMap::new()));
                rows.entry(a.name.clone())
                    .or_default()
                    .insert(row.collect());
            }
            Statement::Rule(r) => rules.push(r),
            Statement::Query(b, ..) => queries.push(b),
            _ => unreachable!(),
        }
    }
    for group in GROUPS {
        loop {
            let before = rows.clone();
            for r in rules.iter().filter(|r| group.contains(&&*r.head.name)) {
                let name = &r.head.name;
                if r.head.args.iter().any(|a| a.agg.is_some()) {
                    rows.insert(name.clone(), aggregate(r, &rows));
                    continue;
                }
                let new: Rows = solve(&r.body, &rows)
                    .iter()
                    .map(|env| r.head.args.iter().map(|a| value(&a.term, env)).collect())
                    .collect();
                let all = rows.entry(name.clone()).or_default();
                all.extend(new);
                if let Some(how) = merges.get(name) {
                    *all = merge(all, *how);
                }
            }
            if rows == before {
                break;
            }
        }
    }
    queries
        .iter()
        .zip(columns)
        .map(|(b, columns)| {
            let found: BTreeSet<Vec<i64>> = solve(b, &rows)
                .into_iter()
                .map(|env| columns.iter().map(|c| env[c]).collect())
                .collect();
            let found: Vec<Vec<Value>> = found
                .into_iter()
                .map(|r| r.into_iter().map(Value::Int).collect())
                .collect();
            show(&found)
        })
        .collect()
}

/// Check one program both ways; returns how many answers had rows.
fn check(seed: u64) -> usize {
    let src = program(&mut Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15)));
    let mut db = db();
    let mut found = 0;
    let mut want = Vec::new();
    // The second run repeats the declarations, facts and rules, which must
    // change nothing.
    for (push, probe) in [(true, true), (false, false), (false, true), (true, false)] {
        db.set_pushdown(push);
        db.set_probes(probe, true);
        let answers = db
            .run(&src)
            .unwrap_or_else(|e| panic!("seed {seed}: {e}\n{src}"));
        if want.is_empty() {
            let columns: Vec<Vec<String>> = answers.iter().map(|a| a.columns.clone()).collect();
            want = reference(&src, &columns);
        }
        assert_eq!(answers.len(), want.len());
        for (i, (a, w)) in answers.iter().zip(&want).enumerate() {
            assert_eq!(
                &show(&a.rows),
                w,
                "seed {seed}, query {i}, pushed {push}, probed {probe}\n{src}"
            );
            found += usize::from(push && !w.is_empty());
        }
    }
    found
}

#[test]
fn random_programs_match_the_reference() {
    // Raise for a longer run: DATALOG_SEEDS=5000.
    let seeds: u64 = std::env::var("DATALOG_SEEDS").map_or(12, |s| s.parse().unwrap());
    const THREADS: u64 = 4;
    let found: usize = std::thread::scope(|s| {
        let runs: Vec<_> = (0..THREADS)
            .map(|t| {
                s.spawn(move || {
                    (1..=seeds)
                        .filter(|n| n % THREADS == t)
                        .map(check)
                        .sum::<usize>()
                })
            })
            .collect();
        runs.into_iter().map(|r| r.join().unwrap()).sum()
    });
    // Thirty queries each. The programs must not be trivial.
    assert!(
        found as u64 > 12 * seeds,
        "{found} of {} answers have rows",
        30 * seeds
    );
}

/// Shortest paths three ways: one road at a time, by joining two known paths,
/// and with Floyd and Warshall's algorithm.
#[test]
fn random_graphs_have_the_right_distances() {
    const N: usize = 9;
    let mut far = 0;
    for seed in 1..=20u64 {
        let r = &mut Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut src = "
            .rel edge(x: int, y: int, w: int)
            .rel one(x: int, y: int, d: int) key x, y merge min(d)
            .rel two(x: int, y: int, d: int) key x, y merge min(d)
            one(A, B, D) :- edge(A, B, D).
            one(A, C, D) :- one(A, B, E), edge(B, C, W), D = E + W.
            two(A, B, D) :- edge(A, B, D).
            two(A, C, D) :- two(A, B, E), two(B, C, F), D = E + F.\n"
            .to_string();
        let mut best = [[None::<i64>; N]; N];
        for _ in 0..14 {
            let (x, y, w) = (r.below(N), r.below(N), 1 + r.below(20) as i64);
            writeln!(src, "edge({x}, {y}, {w}).").unwrap();
            best[x][y] = Some(best[x][y].map_or(w, |b| b.min(w)));
        }
        for k in 0..N {
            for x in 0..N {
                for y in 0..N {
                    if let (Some(a), Some(b)) = (best[x][k], best[k][y]) {
                        best[x][y] = Some(best[x][y].map_or(a + b, |c| c.min(a + b)));
                    }
                }
            }
        }
        let want = |from: std::ops::Range<usize>| {
            let mut out: Vec<String> = from
                .flat_map(|x| (0..N).map(move |y| (x, y)))
                .filter_map(|(x, y)| Some(format!("{x}|{y}|{}", best[x][y]?)))
                .collect();
            out.sort();
            out
        };
        far += want(0..N).len();
        let mut db = db();
        db.run(&src).unwrap();
        for push in [true, false] {
            db.set_pushdown(push);
            for rel in ["one", "two"] {
                let mut ask = |q: String| show(&db.run(&q).unwrap()[0].rows);
                assert_eq!(
                    ask(format!("?- {rel}(X, Y, D).")),
                    want(0..N),
                    "{seed} {rel}"
                );
                let from_2 = ask(format!("?- {rel}(X, Y, D), X = 2."));
                assert_eq!(from_2, want(2..3), "{seed} {rel}");
            }
        }
    }
    assert!(far > 400, "{far} pairs are connected");
}

/// Random changes over many transactions, against a copy kept after each one.
#[test]
fn random_changes_can_be_looked_back_at() {
    let mut looked = 0;
    // Raise for a longer run: DATALOG_SEEDS=100.
    let seeds: u64 = std::env::var("DATALOG_SEEDS").map_or(4, |s| s.parse().unwrap());
    for seed in 1..=seeds {
        let r = &mut Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut db = db();
        db.run(
            ".rel e(a: int, b: int) .rel k(id: int, x: int?, y: int) key id
             to(A, B) :- e(A, B). to(A, C) :- to(A, B), e(B, C).",
        )
        .unwrap();
        let mut e: BTreeSet<(i64, i64)> = BTreeSet::new();
        let mut k: BTreeMap<i64, (Option<i64>, i64)> = BTreeMap::new();
        let mut past: Vec<(i64, Vec<Vec<String>>)> = Vec::new();
        for _ in 0..14 {
            let mut src = String::new();
            for _ in 0..1 + r.below(4) {
                let (a, b) = (r.below(5) as i64, r.below(5) as i64);
                src += &match r.below(9) {
                    8 => {
                        k.values_mut().for_each(|v| v.1 = b);
                        format!("k[I].y := {b} :- k(id: I).\n")
                    }
                    0..=2 => {
                        e.insert((a, b));
                        format!("e({a}, {b}).\n")
                    }
                    3 if k.contains_key(&a) => {
                        k.insert(a, (None, b));
                        format!("k[{a}].x := null, k[{a}].y := {b}.\n")
                    }
                    3 | 4 if !k.contains_key(&a) => {
                        k.insert(a, (Some(b), b));
                        format!("k({a}, {b}, {b}).\n")
                    }
                    3 | 4 => {
                        for (_, y) in k.values_mut().filter(|v| v.1 > b) {
                            *y -= 1;
                        }
                        format!("k[I].y := Z :- k(id: I, y: Y), Y > {b}, Z = Y - 1.\n")
                    }
                    5 => {
                        e.retain(|p| *p != (a, b));
                        format!("-e({a}, {b}).\n")
                    }
                    6 => {
                        // Every row whose end has a `k` with this `y`.
                        e.retain(|p| k.get(&p.1).is_none_or(|v| v.1 != b));
                        format!("-e(b: B) :- k(id: B, y: {b}).\n")
                    }
                    _ => {
                        k.remove(&a);
                        format!("-k(id: {a}).\n")
                    }
                };
            }
            db.run(&src)
                .unwrap_or_else(|e| panic!("{seed}: {e}\n{src}"));
            let ask = "?- e(A, B). ?- k(id: I, y: Y). ?- k(id: I, x: X). ?- to(1, X). ?- to(X, Y).";
            let now: Vec<Vec<String>> =
                db.run(ask).unwrap().iter().map(|a| show(&a.rows)).collect();
            let mut want: Vec<String> = e.iter().map(|(a, b)| format!("{a}|{b}")).collect();
            want.sort();
            assert_eq!(now[0], want, "{seed}\n{src}");
            let want: Vec<String> = k.iter().map(|(i, v)| format!("{i}|{}", v.1)).collect();
            assert_eq!(now[1], want, "{seed}\n{src}");
            let x = |(i, v): (&i64, &(Option<i64>, i64))| Some(format!("{i}|{}", v.0?));
            assert_eq!(
                now[2],
                k.iter().filter_map(x).collect::<Vec<_>>(),
                "{seed}\n{src}"
            );
            if let Some((tx, _)) = db.log().unwrap().last() {
                past.retain(|p| p.0 != *tx);
                past.push((*tx, now));
            }
            // Going back must not disturb the present, nor depend on when it is
            // done.
            for (tx, then) in &past {
                for (i, q) in ask.split_inclusive('.').enumerate() {
                    let q = q.replace('.', &format!(" as of {tx}."));
                    match db.run(&q) {
                        Ok(a) => assert_eq!(show(&a[0].rows), then[i], "{seed}: {q}"),
                        // One relation may have been empty for longer.
                        Err(e) => assert!(e.to_string().contains("can't go back this far"), "{e}"),
                    }
                    looked += 1;
                }
            }
        }
    }
    assert!(looked > 200 * seeds, "{looked}");
}

/// The same relations, each written several ways.
const SHAPES: &str = "
    right(A, B) :- e(A, B).
    right(A, C) :- e(A, B), right(B, C).
    left(A, B) :- e(A, B).
    left(A, C) :- left(A, B), e(B, C).
    ends(A, B) :- e(A, B), A != B.
    ends(A, C) :- e(A, B), ends(B, C).
    ends(A, C) :- ends(A, B), f(B, C).
    both(A, B) :- e(A, B).
    both(A, C) :- both(B, C), both(A, B).
    same(A, A) :- f(A, _).
    same(A, B) :- e(P, A), same(P, Q), e(Q, B).
    even(A, B) :- e(A, C), odd(C, B).
    odd(A, B) :- f(A, B).
    odd(A, B) :- e(A, C), even(C, B).
    skip(A, B) :- e(A, B).
    skip(A, C) :- e(A, B), skip(B, C), not f(A, C).
    turn(A, B) :- f(A, B).
    turn(A, C) :- e(A, B), turn(C, B).
    kind(T, A, B) :- g(T, A, B, _).
    kind(T, A, C) :- g(T, A, B, _), kind(T, B, C).
    kind2(A, B) :- g(_, A, B, _).
    kind2(A, C) :- kind2(A, B), kind2(B, C).
    .rel dr(a: int, b: int, d: int) key a, b merge min(d)
    dr(A, B, D) :- g(_, A, B, D).
    dr(A, C, D) :- g(_, A, B, W), dr(B, C, E), D = W + E.
    .rel dl(a: int, b: int, d: int) key a, b merge min(d)
    dl(A, A, 0) :- e(A, _).
    dl(A, C, D) :- dl(A, B, E), g(_, B, C, W), D = E + W.
    .rel de(a: int, b: int, d: int) key a, b merge min(d)
    de(A, B, D) :- g(_, A, B, D).
    de(A, C, D) :- g(_, A, B, W), de(B, C, E), D = W + E.
    de(A, C, D) :- de(A, B, E), e(B, C), D = E + 1.
    .rel db(a: int, b: int, d: int) key a, b merge min(d)
    db(A, B, D) :- g(_, A, B, D).
    db(A, C, D) :- db(A, B, E), db(B, C, F), D = E + F.
    .rel far(a: int, b: int, d: int) key a, b merge max(d)
    far(A, B, 1) :- e(A, B), A < B.
    far(A, C, D) :- e(A, B), A < B, far(B, C, E), D = E + 1.
    .rel low(a: int, l: int) key a merge min(l)
    low(A, A) :- e(A, _).
    low(A, L) :- low(B, L), e(B, A).
    low(A, L) :- low(B, L), e(A, B).
";

/// What a caller knows can start any recursion, and mustn't change an answer.
#[test]
fn recursion_can_start_from_any_side() {
    let calls = [
        "right(X, Y)",
        "left(X, Y)",
        "ends(X, Y)",
        "both(X, Y)",
        "same(X, Y)",
        "even(X, Y)",
        "odd(X, Y)",
        "skip(X, Y)",
        "turn(X, Y)",
        "kind(T, X, Y)",
        "dr(X, Y, D)",
        "dl(X, Y, D)",
        "de(X, Y, D)",
        "db(X, Y, D)",
        "far(X, Y, D)",
        "low(X, Y)",
        "e+(X, Y)",
        "g*(b: X, a: Y)",
    ];
    let seeds: u64 = std::env::var("DATALOG_SEEDS").map_or(3, |s| s.parse().unwrap());
    let run = |seed: u64| {
        let r = &mut Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut db = db();
        let mut src = ".rel e(a: int, b: int) .rel f(a: int, b: int)
             .rel g(t: int, a: int, b: int, w: int) .rel k(id: int, y: int) key id"
            .to_string()
            + SHAPES;
        for _ in 0..7 {
            writeln!(src, "e({}, {}).", r.below(6), r.below(6)).unwrap();
            writeln!(src, "f({}, {}).", r.below(6), r.below(6)).unwrap();
            let (t, w) = (r.below(2), r.below(5));
            writeln!(src, "g({t}, {}, {}, {w}).", r.below(6), r.below(6)).unwrap();
        }
        for id in 0..6 {
            writeln!(src, "k({id}, {}).", r.below(3)).unwrap();
        }
        db.run(&src).unwrap();
        // The same with the results kept, some of them while others that they
        // read aren't.
        let mut kept = self::db();
        kept.run(&src).unwrap();
        kept.run(
            ".rel e(a: int, b: int) frozen .rel f(a: int, b: int) frozen
             .rel g(t: int, a: int, b: int, w: int) frozen",
        )
        .unwrap();
        for call in calls {
            let name = call.split('(').next().unwrap();
            // `.store` has no way to name columns.
            if name != "g*" && r.below(4) > 0 {
                kept.run(&format!(".store {name}")).unwrap();
            }
        }
        let (mut fired, mut found) = (0, 0);
        let mut all = |q: &str| show(&db.run(q).unwrap().remove(0).rows);
        assert_eq!(all("?- e+(X, Y)."), all("?- right(X, Y)."), "{src}");
        assert_eq!(all("?- g+(a: X, b: Y)."), all("?- kind2(X, Y)."), "{src}");
        let mut star: BTreeSet<String> = all("?- e+(X, Y).").into_iter().collect();
        for x in all("?- e(X, _).").iter().chain(&all("?- e(_, X).")) {
            star.insert(format!("{x}|{x}"));
        }
        assert_eq!(all("?- e*(X, Y)."), Vec::from_iter(star), "{src}");
        for call in calls {
            for how in 1..16 {
                let (mut q, mut more) = (call.to_string(), String::new());
                let mut param = None;
                for (var, how) in [("X", how % 4), ("Y", how / 4)] {
                    let n = r.below(6);
                    match how {
                        0 => {}
                        1 => q = q.replace(var, &n.to_string()),
                        2 if param.is_none() => {
                            param = Some(n as i64);
                            q = q.replace(var, "$p");
                        }
                        // Several rows may match, or none.
                        _ => more += &format!(", k({var}, {})", r.below(3)),
                    }
                }
                if r.below(4) == 0 {
                    q = q.replace('T', "1");
                }
                let q = match r.below(4) {
                    0 if !more.is_empty() => {
                        format!("?- k(X, _), k(Y, _), k(D, _), k(T, _), not {q}{more}.")
                    }
                    _ => format!("?- {q}{more}."),
                };
                let params: Vec<(&str, Value)> =
                    param.iter().map(|p| ("p", Value::Int(*p))).collect();
                let mut ask = |push: bool| {
                    db.set_pushdown(push);
                    let a = db.run_with(&q, &params);
                    show(
                        &a.unwrap_or_else(|e| panic!("{seed}: {q} {e}"))
                            .remove(0)
                            .rows,
                    )
                };
                let (with, without) = (ask(true), ask(false));
                assert_eq!(with, without, "seed {seed}: {q} {param:?}\n{src}");
                let a = kept.run_with(&q, &params);
                let a = show(
                    &a.unwrap_or_else(|e| panic!("{seed}: {q} {e}"))
                        .remove(0)
                        .rows,
                );
                assert_eq!(a, without, "kept, seed {seed}: {q} {param:?}\n{src}");
                db.set_pushdown(true);
                fired += usize::from(db.explain(&q).unwrap().contains('#'));
                found += usize::from(!with.is_empty());
            }
        }
        (fired, found)
    };
    let done: Vec<(usize, usize)> = std::thread::scope(|s| {
        let run = &run;
        let of = |t| {
            move || {
                (1..=seeds)
                    .filter(|n| n % 4 == t)
                    .map(run)
                    .collect::<Vec<_>>()
            }
        };
        let runs: Vec<_> = (0..4).map(|t| s.spawn(of(t))).collect();
        runs.into_iter().flat_map(|r| r.join().unwrap()).collect()
    });
    // Of 270 queries for each seed.
    for (fired, found) in done {
        assert!(fired > 120 && found > 60, "{fired} started, {found} found");
    }
}
