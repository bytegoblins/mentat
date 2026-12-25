// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! What the engine should do, written as plainly as possible: relations are
//! sets of rows in memory, rules run until nothing is new, and every
//! transaction leaves a copy behind.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};

use crate::model::{
    day_of, each_var, Agg, Arith, AsOf, Atom, Case, Change, Decl, End, Expr, Func, Kind, Lit, Op,
    Part, Query, Rel, Row, Rows, Rule, Step, Steps, Term, When, BASE, DAY, EDGE, NODE, V, VARS,
};

/// Why a program is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum No {
    Conflict,
    NoRow,
    TwoValues,
    Frozen,
    Unknown,
    NoPast,
    TooEarly,
    NotYet,
    NoTime,
}

impl No {
    /// Words from the message.
    pub fn says(self) -> &'static [&'static str] {
        match self {
            No::Conflict => &["already has a different row with key"],
            No::NoRow => &["has no row with this key to update"],
            No::TwoValues => &["two different values"],
            No::Frozen => &["is frozen, so its rows can't change"],
            No::Unknown => &["unknown relation", "there are no rules for"],
            No::NoPast => &["so there is no earlier state to look at"],
            No::TooEarly => &["so it can't go back this far"],
            No::NotYet => &["hasn't happened"],
            No::NoTime => &["isn't a time"],
        }
    }
}

type Env = [Option<V>; VARS.len()];

/// More work than a test should do.
pub struct TooMuch;

/// The stored rows, and what rules make of them.
pub struct View<'a> {
    case: &'a Case,
    base: &'a [Rows],
    defs: Vec<Rows>,
    paths: RefCell<BTreeMap<(Rel, Steps, bool), Rows>>,
    left: RefCell<usize>,
}

thread_local! {
    /// Whether an int got too large since this was last cleared, and whether
    /// it did even for us.
    static WIDE: Cell<(bool, bool)> = const { Cell::new((false, false)) };
}

/// Whether the engine may have refused, because a number got too large.
pub fn too_large() -> bool {
    WIDE.get().0
}

fn whole(i: Option<i128>) -> V {
    let v = V::int(i.unwrap_or(i128::MAX));
    let (wide, lost) = WIDE.get();
    WIDE.set((wide || matches!(v, V::Wide(_)), lost || i.is_none()));
    v
}

/// The same for a day or a time, outside the years 1 to 9999.
fn dated(v: V) -> V {
    let day = match &v {
        V::Date(n) => *n,
        V::Time(n) => n.div_euclid(DAY),
        _ => 0,
    };
    let (wide, lost) = WIDE.get();
    WIDE.set((wide || !(-719_162..=2_932_896).contains(&day), lost));
    v
}

/// The whole table, one cell for each two beginnings.
pub fn distance(a: &str, b: &str) -> i64 {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut t = vec![vec![0; b.len() + 1]; a.len() + 1];
    for i in 0..=a.len() {
        for j in 0..=b.len() {
            t[i][j] = if i == 0 || j == 0 {
                (i + j) as i64
            } else {
                let other = i64::from(a[i - 1] != b[j - 1]);
                let mut n = (t[i - 1][j] + 1).min(t[i][j - 1] + 1);
                n = n.min(t[i - 1][j - 1] + other);
                if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                    n = n.min(t[i - 2][j - 2] + 1);
                }
                n
            };
        }
    }
    t[a.len()][b.len()]
}

fn calc(e: &Expr, env: &Env) -> Option<V> {
    Some(match e {
        Expr::Var(v) => env[*v].clone()?,
        Expr::Const(v) | Expr::Param(v) => v.clone(),
        Expr::Call(f, a, b) => {
            let (V::Text(a), V::Text(b)) = (calc(a, env)?, calc(b, env)?) else {
                panic!("{f:?} of something that isn't text");
            };
            match f {
                Func::StartsWith => V::Bool(a.starts_with(&*b)),
                Func::EndsWith => V::Bool(a.ends_with(&*b)),
                Func::Contains => V::Bool(a.contains(&*b)),
                Func::Distance => V::Int(distance(&a, &b)),
            }
        }
        Expr::Part(p, a) => {
            let v = calc(a, env)?;
            let day = match &v {
                V::Date(n) => *n,
                V::Time(n) => n.div_euclid(DAY),
                v => panic!("{p:?} of {v:?}"),
            };
            match (p, v) {
                (Part::Date, _) => V::Date(day),
                (Part::Micros, V::Time(n)) => V::Int(n),
                (Part::Year, _) => V::Int(day_of(day).0),
                (Part::Month, _) => V::Int(day_of(day).1),
                (Part::Day, _) => V::Int(day_of(day).2),
                (p, v) => panic!("{p:?} of {v:?}"),
            }
        }
        Expr::Calc(op, a, b) => match (calc(a, env)?, calc(b, env)?) {
            (V::Date(d), V::Date(e)) => V::Int(d - e),
            // Whole seconds, without the fraction.
            (V::Time(d), V::Time(e)) => V::Int((d - e) / 1_000_000),
            (V::Date(d), V::Int(n)) if *op == Arith::Sub => dated(V::Date(d.saturating_sub(n))),
            (V::Date(d), V::Int(n)) | (V::Int(n), V::Date(d)) => {
                dated(V::Date(d.saturating_add(n)))
            }
            (V::Time(d), V::Int(n)) if *op == Arith::Sub => {
                dated(V::Time(d.saturating_sub(n.saturating_mul(1_000_000))))
            }
            (V::Time(d), V::Int(n)) | (V::Int(n), V::Time(d)) => {
                dated(V::Time(d.saturating_add(n.saturating_mul(1_000_000))))
            }
            (a, b) if a.whole().is_some() && b.whole().is_some() => {
                let (a, b) = (a.whole()?, b.whole()?);
                whole(match op {
                    Arith::Add => a.checked_add(b),
                    Arith::Sub => a.checked_sub(b),
                    Arith::Mul => a.checked_mul(b),
                    Arith::Div if b == 0 => return None,
                    Arith::Div => a.checked_div(b),
                })
            }
            (a, b) => {
                let real = |v| match v {
                    V::Int(i) => i as f64,
                    V::Real(r) => r,
                    v => panic!("{v:?} isn't a number"),
                };
                let (a, b) = (real(a), real(b));
                V::real(match op {
                    Arith::Add => a + b,
                    Arith::Sub => a - b,
                    Arith::Mul => a * b,
                    Arith::Div if b == 0.0 => return None,
                    Arith::Div => a / b,
                })
            }
        },
    })
}

fn compare(op: Op, a: &V, b: &V) -> bool {
    let o = match (a, b) {
        (V::Int(i), V::Real(r)) => (*i as f64).total_cmp(r),
        (V::Real(r), V::Int(i)) => r.total_cmp(&(*i as f64)),
        (a, b) => a.cmp(b),
    };
    match op {
        Op::Eq => o.is_eq(),
        Op::Ne => o.is_ne(),
        Op::Lt => o.is_lt(),
        Op::Le => o.is_le(),
        Op::Gt => o.is_gt(),
        Op::Ge => o.is_ge(),
    }
}

/// Match an atom's arguments with a row, giving values to new variables.
fn fits(args: &[Term], row: &[V], env: &mut Env) -> bool {
    args.iter().zip(row).all(|(t, v)| match t {
        Term::Any => true,
        Term::Null => *v == V::Null,
        Term::Const(c) | Term::Param(c) => c == v,
        Term::Var(x) => {
            *v != V::Null
                && match &env[*x] {
                    Some(have) => have == v,
                    None => {
                        env[*x] = Some(v.clone());
                        true
                    }
                }
        }
    })
}

impl<'a> View<'a> {
    /// Work out every relation. `rules` are those in force.
    pub fn new(case: &'a Case, base: &'a [Rows], rules: &[Vec<Rule>]) -> Result<View<'a>, TooMuch> {
        let mut v = View {
            case,
            base,
            defs: vec![Rows::new(); case.defs.len()],
            paths: RefCell::default(),
            left: RefCell::new(400_000),
        };
        let mut i = 0;
        while i < case.defs.len() {
            let group = case.defs[i].group;
            let end = (i..case.defs.len())
                .find(|j| case.defs[*j].group != group)
                .unwrap_or(case.defs.len());
            loop {
                let before = v.defs.clone();
                for d in i..end {
                    for r in &rules[d] {
                        let rows = v.rule(case.defs[d].kind, r)?;
                        v.defs[d].extend(rows);
                    }
                    let kind = case.defs[d].kind;
                    if kind.merges() {
                        v.defs[d] = best(&v.defs[d], kind);
                    }
                }
                if v.defs == before {
                    break;
                }
            }
            i = end;
        }
        Ok(v)
    }

    pub fn rows(&self, r: Rel) -> &Rows {
        match r {
            Rel::Base(i) => &self.base[i],
            Rel::Def(i) => &self.defs[i],
        }
    }

    fn rule(&self, kind: Kind, r: &Rule) -> Result<Rows, TooMuch> {
        let envs = self.solve(&r.body, blank())?;
        let heads = envs.iter().filter_map(|env| {
            let row: Option<Row> = r.head.iter().map(|e| calc(e, env)).collect();
            row
        });
        let Kind::Agg(agg) = kind else {
            return Ok(heads.collect());
        };
        let mut groups: BTreeMap<Row, Vec<V>> = BTreeMap::new();
        for mut row in heads {
            let v = row.pop().unwrap();
            groups.entry(row).or_default().push(v);
        }
        let total = |vs: &[V]| {
            vs.iter().skip(1).fold(vs[0].clone(), |a, b| match (a, b) {
                (V::Real(a), V::Real(b)) => V::real(a + b),
                (a, b) => whole(a.whole().unwrap().checked_add(b.whole().unwrap())),
            })
        };
        let one = |(mut row, vs): (Row, Vec<V>)| {
            row.push(match agg {
                Agg::Sum => total(&vs),
                Agg::Avg => {
                    let ints: Option<i128> = vs.iter().map(V::whole).sum();
                    let all = match (ints, total(&vs)) {
                        (Some(n), _) => n as f64,
                        (None, V::Real(r)) => r,
                        (None, v) => panic!("the average of {v:?}"),
                    };
                    V::real(all / vs.len() as f64)
                }
                Agg::Count => V::Int(vs.len() as i64),
                Agg::Distinct => V::Int(vs.iter().collect::<BTreeSet<_>>().len() as i64),
                Agg::Min => vs.into_iter().min().unwrap(),
                Agg::Max => vs.into_iter().max().unwrap(),
            });
            row
        };
        Ok(groups.into_iter().map(one).collect())
    }

    fn path(&self, r: Rel, steps: Steps, back: bool) -> Rows {
        if let Some(p) = self.paths.borrow().get(&(r, steps, back)) {
            return p.clone();
        }
        let (x, y) = self.case.ends(r).unwrap();
        let edges: Vec<(&V, &V)> = self.rows(r).iter().map(|row| (&row[x], &row[y])).collect();
        let mut out = Rows::new();
        for start in edges.iter().map(|e| e.0) {
            let mut open = vec![start];
            while let Some(v) = open.pop() {
                for (_, to) in edges.iter().filter(|e| e.0 == v) {
                    if out.insert(vec![start.clone(), (*to).clone()]) {
                        open.push(to);
                    }
                }
            }
        }
        if steps == Steps::Star {
            let mut points: BTreeSet<&V> = edges.iter().flat_map(|e| [e.0, e.1]).collect();
            // Both columns of `e` refer to `node`.
            if r == Rel::Base(EDGE) {
                points.extend(self.base[NODE].iter().map(|n| &n[0]));
            }
            out.extend(points.into_iter().map(|p| vec![p.clone(), p.clone()]));
        }
        if back {
            out = out
                .into_iter()
                .map(|r| r.into_iter().rev().collect())
                .collect();
        }
        self.paths
            .borrow_mut()
            .insert((r, steps, back), out.clone());
        out
    }

    fn matches(&self, a: &Atom, env: &Env, f: &mut dyn FnMut(Env)) -> Result<(), TooMuch> {
        let path;
        let rows = match a.path {
            Some((steps, back)) => {
                path = self.path(a.rel, steps, back);
                &path
            }
            None => self.rows(a.rel),
        };
        let mut left = self.left.borrow_mut();
        *left = left.checked_sub(rows.len()).ok_or(TooMuch)?;
        drop(left);
        for row in rows {
            let mut env = env.clone();
            if fits(&a.args, row, &mut env) {
                f(env);
            }
        }
        Ok(())
    }

    /// The variables' values each time the body holds: once for every choice of
    /// rows, so that sums count them all.
    pub fn solve(&self, body: &[Lit], start: Env) -> Result<Vec<Env>, TooMuch> {
        let mut envs = vec![start];
        for l in body {
            if let Lit::Is(a) = l {
                let mut next = Vec::new();
                for env in &envs {
                    self.matches(a, env, &mut |e| next.push(e))?;
                }
                envs = next;
            }
        }
        let mut out = Vec::new();
        'env: for mut env in envs {
            // `X = …` in any order: each as soon as its right side is known.
            let mut lets: Vec<&Lit> = body
                .iter()
                .filter(|l| matches!(l, Lit::Let(..) | Lit::Bump { .. }))
                .collect();
            while !lets.is_empty() {
                let known = |l: &&Lit| {
                    let mut ok = true;
                    match l {
                        Lit::Let(_, e) => each_var(e, &mut |v| ok &= env[v].is_some()),
                        Lit::Bump { from, .. } => ok = env[*from].is_some(),
                        _ => {}
                    }
                    ok
                };
                let i = lets.iter().position(known).unwrap();
                let (to, v) = match lets.remove(i) {
                    Lit::Let(to, e) => (*to, calc(e, &env)),
                    Lit::Bump {
                        to,
                        from,
                        by,
                        limit,
                    } => {
                        let Some(V::Int(n)) = env[*from] else {
                            unreachable!()
                        };
                        let n = n + by;
                        let ok = if *by > 0 { n < *limit } else { n > *limit };
                        (*to, ok.then_some(V::Int(n)))
                    }
                    _ => unreachable!(),
                };
                let Some(v) = v else { continue 'env };
                if env[to].get_or_insert_with(|| v.clone()) != &v {
                    continue 'env;
                }
            }
            for l in body {
                let ok = match l {
                    Lit::Not(a) => {
                        let mut found = false;
                        self.matches(a, &env, &mut |_| found = true)?;
                        !found
                    }
                    Lit::Cmp(op, a, b) => match (calc(a, &env), calc(b, &env)) {
                        (Some(a), Some(b)) => compare(*op, &a, &b),
                        _ => false,
                    },
                    _ => true,
                };
                if !ok {
                    continue 'env;
                }
            }
            out.push(env);
        }
        Ok(out)
    }

    /// The named variables in the order written, and the rows.
    pub fn query(&self, body: &[Lit]) -> Result<(Vec<String>, Rows), TooMuch> {
        let vars = columns(body);
        let rows = self
            .solve(body, blank())?
            .into_iter()
            .map(|env| vars.iter().map(|v| env[*v].clone().unwrap()).collect())
            .collect();
        Ok((vars.iter().map(|v| VARS[*v].0.to_string()).collect(), rows))
    }
}

fn blank() -> Env {
    std::array::from_fn(|_| None)
}

pub fn columns(body: &[Lit]) -> Vec<usize> {
    let mut vars: Vec<usize> = Vec::new();
    let mut add = |v: usize| {
        if !vars.contains(&v) {
            vars.push(v);
        }
    };
    for l in body {
        match l {
            Lit::Is(a) => a
                .args
                .iter()
                .filter_map(crate::model::var_of)
                .for_each(&mut add),
            Lit::Cmp(Op::Eq, a, b) => {
                for e in [a, b] {
                    if let Expr::Var(v) = e {
                        add(*v);
                    }
                }
            }
            Lit::Let(v, e) => {
                add(*v);
                if let Expr::Var(v) = e {
                    add(*v);
                }
            }
            Lit::Bump { to, .. } => add(*to),
            _ => {}
        }
    }
    vars
}

/// One row for each key: the one with the best last column.
fn best(rows: &Rows, kind: Kind) -> Rows {
    let mut out: BTreeMap<&[V], &V> = BTreeMap::new();
    for r in rows {
        let (v, key) = r.split_last().unwrap();
        let b = out.entry(key).or_insert(v);
        if (kind == Kind::Min) == (v < *b) {
            *b = v;
        }
    }
    let row = |(k, v): (&[V], &V)| k.iter().chain([v]).cloned().collect();
    out.into_iter().map(row).collect()
}

/// The database after each step.
#[derive(Clone)]
pub struct World {
    pub base: Vec<Rows>,
    pub frozen: [bool; BASE.len()],
    pub rules: Vec<Vec<Rule>>,
    pub stores: Vec<(Rel, Option<Steps>)>,
    /// The transaction of each relation's first load.
    start: [Option<i64>; BASE.len()],
    /// All rows after each transaction, the first at 0.
    pub past: Vec<Vec<Rows>>,
    /// When each happened, as the engine says.
    pub times: Vec<String>,
    /// How many transactions and parts of them are open.
    open: usize,
    /// Rows the open one has added, changed or removed.
    changed: [usize; BASE.len()],
    /// Whether a frozen relation had rows when it first tried to change it.
    had: [Option<bool>; BASE.len()],
}

pub struct Outcome {
    pub answers: Vec<(Vec<String>, Rows)>,
    /// Rows added, changed or removed.
    pub changed: usize,
}

pub type Done<T> = Result<Result<T, No>, TooMuch>;

macro_rules! ok {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(no) => return Ok(Err(no)),
        }
    };
}

impl World {
    pub fn new(case: &Case) -> World {
        let mut w = World {
            base: vec![Rows::new(); BASE.len()],
            frozen: [false; BASE.len()],
            rules: vec![Vec::new(); case.defs.len()],
            stores: Vec::new(),
            start: [None; BASE.len()],
            past: Vec::new(),
            times: Vec::new(),
            open: 0,
            changed: [0; BASE.len()],
            had: [None; BASE.len()],
        };
        // The same rule twice is one rule.
        for (i, d) in case.defs.iter().enumerate() {
            d.rules.iter().for_each(|r| w.add_rule(i, r));
        }
        w
    }

    pub fn view<'a>(&'a self, case: &'a Case) -> Result<View<'a>, TooMuch> {
        View::new(case, &self.base, &self.rules)
    }

    /// Whether rules for it are there, or a declaration that makes it empty.
    fn exists(&self, case: &Case, r: Rel) -> bool {
        match r {
            Rel::Base(_) => true,
            Rel::Def(i) => !self.rules[i].is_empty() || case.defs[i].kind.merges(),
        }
    }

    fn reads(body: &[Lit]) -> impl Iterator<Item = (Rel, bool)> + '_ {
        body.iter().filter_map(|l| match l {
            Lit::Is(a) | Lit::Not(a) => {
                let star = matches!(a.path, Some((Steps::Star, _)));
                Some((a.rel, star))
            }
            _ => None,
        })
    }

    fn known(&self, case: &Case, body: &[Lit]) -> bool {
        Self::reads(body).all(|(r, _)| self.exists(case, r))
    }

    /// The stored relations that `from` depends on.
    fn sources(&self, from: impl Iterator<Item = (Rel, bool)>) -> BTreeSet<usize> {
        let mut open: Vec<(Rel, bool)> = from.collect();
        let (mut out, mut seen) = (BTreeSet::new(), BTreeSet::new());
        while let Some((r, star)) = open.pop() {
            match r {
                Rel::Base(i) => {
                    out.insert(i);
                    if star && i == EDGE {
                        out.insert(NODE);
                    }
                }
                Rel::Def(i) if seen.insert(i) => {
                    open.extend(self.rules[i].iter().flat_map(|r| Self::reads(&r.body)));
                }
                Rel::Def(_) => {}
            }
        }
        out
    }

    /// Whether the rules and stores still make sense.
    fn check(&self, case: &Case) -> Result<(), No> {
        let rules = self.rules.iter().flatten();
        let has_rules = |s: &(Rel, Option<Steps>)| match s {
            (Rel::Def(i), None) => !self.rules[*i].is_empty(),
            (r, _) => self.exists(case, *r),
        };
        if !rules.clone().all(|r| self.known(case, &r.body)) || !self.stores.iter().all(has_rules) {
            return Err(No::Unknown);
        }
        Ok(())
    }

    fn declare(&mut self, case: &Case, d: &Decl) -> Result<(), No> {
        match d {
            Decl::Frozen(r, on) => {
                self.frozen[*r] = *on;
            }
            Decl::Store(r, path) => {
                if !self.stores.contains(&(*r, *path)) {
                    self.stores.push((*r, *path));
                }
            }
            Decl::Rule(d, r) => self.add_rule(*d, r),
            Decl::Again(d) => case.defs[*d]
                .rules
                .iter()
                .for_each(|r| self.add_rule(*d, r)),
        }
        self.check(case)
    }

    fn add_rule(&mut self, d: usize, r: &Rule) {
        if !self.rules[d].contains(r) {
            self.rules[d].push(r.clone());
        }
    }

    /// Whether `r` refuses changes. One transaction may load it in steps.
    fn stays(&mut self, r: usize) -> bool {
        let any = !self.base[r].is_empty();
        self.frozen[r] && *self.had[r].get_or_insert(any)
    }

    /// Rows for one relation.
    fn insert(&mut self, r: usize, rows: &[Row]) -> Result<usize, No> {
        let stays = self.stays(r);
        let key = BASE[r].key;
        let mut n = 0;
        let mut conflict = false;
        for row in rows {
            let same_key = |o: &&Row| key > 0 && o[..key] == row[..key];
            match self.base[r].iter().find(same_key) {
                Some(o) => conflict |= o != row,
                None => n += usize::from(self.base[r].insert(row.clone())),
            }
        }
        if n > 0 && stays {
            return Err(No::Frozen);
        }
        if conflict {
            return Err(No::Conflict);
        }
        Ok(n)
    }

    fn change(&mut self, case: &Case, c: &Change) -> Done<usize> {
        let (r, body) = match c {
            Change::Fact(..) => unreachable!(),
            Change::Delete(a, body) => match a.rel {
                Rel::Base(r) => (r, body),
                Rel::Def(_) => unreachable!(),
            },
            Change::Update(r, _, body) => (*r, body),
        };
        if !self.known(case, body) {
            return Ok(Err(No::Unknown));
        }
        let stays = self.stays(r);
        let view = self.view(case)?;
        let mut new = self.base[r].clone();
        let mut n = 0;
        let mut found = false;
        for row in &self.base[r] {
            let mut env = blank();
            match c {
                Change::Fact(..) => {}
                Change::Delete(a, _) => {
                    if fits(&a.args, row, &mut env) && !view.solve(body, env)?.is_empty() {
                        new.remove(row);
                        n += 1;
                    }
                }
                Change::Update(_, terms, _) => {
                    let key = BASE[r].key;
                    if !fits(&terms[..key], &row[..key], &mut env) {
                        continue;
                    }
                    let mut to = BTreeSet::new();
                    for env in view.solve(body, env)? {
                        let value = |(t, old): (&Term, &V)| match t {
                            Term::Any => old.clone(),
                            Term::Null => V::Null,
                            Term::Var(v) => env[*v].clone().unwrap(),
                            Term::Const(v) | Term::Param(v) => v.clone(),
                        };
                        to.insert(terms.iter().zip(row).map(value).collect::<Row>());
                    }
                    found |= !to.is_empty();
                    if to.len() > 1 {
                        return Ok(Err(No::TwoValues));
                    }
                    if let Some(to) = to.pop_first().filter(|to| to != row) {
                        new.remove(row);
                        new.insert(to);
                        n += 1;
                    }
                }
            }
        }
        if let Change::Update(_, terms, body) = c {
            let fixed = |t: &Term| matches!(t, Term::Const(_) | Term::Param(_));
            if !found && body.is_empty() && terms[..BASE[r].key].iter().all(fixed) {
                return Ok(Err(No::NoRow));
            }
        }
        if n > 0 && stays {
            return Ok(Err(No::Frozen));
        }
        self.base[r] = new;
        Ok(Ok(n))
    }

    fn ask(&self, case: &Case, q: &Query) -> Done<(Vec<String>, Rows)> {
        if !self.known(case, &q.body) {
            return Ok(Err(No::Unknown));
        }
        let Some(at) = q.as_of else {
            return Ok(Ok(self.view(case)?.query(&q.body)?));
        };
        let sources = self.sources(Self::reads(&q.body));
        if sources.iter().any(|r| !case.history(*r)) {
            return Ok(Err(No::NoPast));
        }
        let at = match at {
            AsOf::Tx(n) if n > self.past.len() as i64 => return Ok(Err(No::NotYet)),
            AsOf::Tx(n) => n,
            AsOf::Time(_, When::Never) => return Ok(Err(No::NoTime)),
            AsOf::Time(..) => {
                let mut t = at.text(&self.times).trim_matches('"').replace('T', " ");
                t += &" 00:00:00.000"[t.len().saturating_sub(10).min(13)..];
                self.times.iter().filter(|x| **x <= t).count() as i64
            }
        };
        let early = |r: &usize| match self.start[*r] {
            Some(s) => at < s,
            // Its first rows may have come just now.
            None => !self.base[*r].is_empty(),
        };
        if sources.iter().any(early) {
            return Ok(Err(No::TooEarly));
        }
        let empty = vec![Rows::new(); BASE.len()];
        let base = match at {
            0 => &empty,
            n => &self.past[n as usize - 1],
        };
        Ok(Ok(View::new(case, base, &self.rules)?.query(&q.body)?))
    }

    pub fn run(
        &mut self,
        case: &Case,
        decl: Option<&Decl>,
        changes: &[Change],
        queries: &[Query],
        fail: bool,
    ) -> Done<Outcome> {
        let saved = self.clone();
        WIDE.set((false, false));
        let out = self.try_run(case, decl, changes, queries, fail)?;
        if WIDE.get().1 {
            return Err(TooMuch);
        }
        if out.is_err() {
            *self = saved;
        }
        Ok(out)
    }

    fn try_run(
        &mut self,
        case: &Case,
        decl: Option<&Decl>,
        changes: &[Change],
        queries: &[Query],
        fail: bool,
    ) -> Done<Outcome> {
        if let Some(d) = decl {
            ok!(self.declare(case, d));
        }
        // Paths are looked up before anything runs.
        let all = changes.iter().flat_map(|c| match c {
            Change::Fact(..) => &[],
            Change::Delete(_, b) | Change::Update(_, _, b) => b.as_slice(),
        });
        for l in all.chain(queries.iter().flat_map(|q| &q.body)) {
            if let Lit::Is(a) | Lit::Not(a) = l {
                if a.path.is_some() && !self.exists(case, a.rel) {
                    return Ok(Err(No::Unknown));
                }
            }
        }
        let mut changed = [0; BASE.len()];
        let mut i = 0;
        while i < changes.len() {
            // Neighbouring facts go in together, one relation after another.
            let mut facts: Vec<(usize, Vec<Row>)> = Vec::new();
            while let Some(Change::Fact(r, row)) = changes.get(i) {
                match facts.iter_mut().find(|f| f.0 == *r) {
                    Some(f) => f.1.push(row.clone()),
                    None => facts.push((*r, vec![row.clone()])),
                }
                i += 1;
            }
            for (r, rows) in facts {
                changed[r] += ok!(self.insert(r, &rows));
            }
            if let Some(c) = changes.get(i) {
                let n = ok!(self.change(case, c)?);
                changed[match c {
                    Change::Delete(a, _) => match a.rel {
                        Rel::Base(r) => r,
                        Rel::Def(_) => unreachable!(),
                    },
                    Change::Update(r, ..) | Change::Fact(r, _) => *r,
                }] += n;
                i += 1;
            }
        }
        let mut answers = Vec::new();
        for q in queries {
            answers.push(ok!(self.ask(case, q)?));
        }
        if fail {
            return Ok(Err(No::Unknown));
        }
        self.done(case, &changed);
        Ok(Ok(Outcome {
            answers,
            changed: changed.iter().sum(),
        }))
    }

    /// Whether something in this program isn't there, so that it can't be
    /// prepared.
    pub fn lacks(&self, case: &Case, changes: &[Change], queries: &[Query], fail: bool) -> bool {
        let changes = changes.iter().filter_map(|c| match c {
            Change::Fact(..) => None,
            Change::Delete(_, b) | Change::Update(_, _, b) => Some(b),
        });
        let mut all = changes.chain(queries.iter().map(|q| &q.body));
        fail || all.any(|b| !self.known(case, b))
    }

    pub fn begin(&mut self) {
        self.open += 1;
    }

    /// Returns the transaction's number, if it has one.
    pub fn commit(&mut self, case: &Case) -> Option<i64> {
        self.open -= 1;
        let n = self.past.len();
        self.done(case, &[0; BASE.len()]);
        (self.past.len() > n).then_some(self.past.len() as i64)
    }

    /// The end of a call. Number the transaction, if it ends here and has
    /// changed a relation with history.
    fn done(&mut self, case: &Case, more: &[usize; BASE.len()]) {
        for (n, m) in self.changed.iter_mut().zip(more) {
            *n += m;
        }
        if self.open > 0 {
            return;
        }
        let changed = std::mem::take(&mut self.changed);
        self.had = [None; BASE.len()];
        let touched: Vec<usize> = (0..BASE.len())
            .filter(|r| case.history(*r) && changed[*r] > 0)
            .collect();
        if touched.is_empty() {
            return;
        }
        self.past.push(self.base.clone());
        for r in touched {
            self.start[r].get_or_insert(self.past.len() as i64);
        }
    }

    pub fn insert_rows(&mut self, case: &Case, r: usize, rows: &[Row]) -> Result<usize, No> {
        let saved = self.clone();
        let n = self.insert(r, rows).inspect_err(|_| *self = saved)?;
        let mut changed = [0; BASE.len()];
        changed[r] = n;
        self.done(case, &changed);
        Ok(n)
    }

    pub fn drop_rules(&mut self, case: &Case, d: usize) -> Result<usize, No> {
        let saved = self.clone();
        let n = self.rules[d].len();
        self.rules[d].clear();
        self.stores.retain(|s| s.0 != Rel::Def(d));
        self.check(case).map(|()| n).inspect_err(|_| *self = saved)
    }

    /// What to do for a step, as text for a message.
    pub fn label(s: &Step) -> &'static str {
        match s {
            Step::Run { fail: true, .. } => "step: fails at the end",
            Step::Run { decl, changes, .. } => match decl {
                Some(Decl::Frozen(_, true)) => "step: freeze",
                Some(Decl::Frozen(_, false)) => "step: thaw",
                Some(Decl::Store(..)) => "step: store",
                Some(Decl::Rule(..) | Decl::Again(_)) => "step: rule",
                None if changes.is_empty() => "step: ask",
                None => "step: change",
            },
            Step::Insert(..) => "step: insert",
            Step::Drop(_) => "step: drop rules",
            Step::Reopen => "step: reopen",
            Step::Analyze => "step: analyze",
            Step::Tx(_, End::Commit) => "transaction: commit",
            Step::Tx(_, End::Rollback) => "transaction: roll back",
            Step::Tx(_, End::Dropped) => "transaction: dropped",
            Step::Tx(_, End::WhatIf) => "transaction: what if",
        }
    }
}
