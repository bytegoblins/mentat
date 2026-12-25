// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! A trial: rules and constraints as SMT-LIB text, for a solver such as Z3 to say which can never
//! have a match. Nothing here runs a solver, and nothing in the engine asks one. See
//! `docs/research_notes/smt-trial.md`.
//!
//! Only "unsat" means something: there is no such match. So wherever a script can't say what the
//! engine does, it has to allow more. It leaves the condition out, or takes any value:
//!
//! - Each atom is a row with a value for each column. Two rows with the same key are the same.
//! - A constraint is tried on the rows that are there, and so is what `not` forbids. That there
//!   has to be some other row is left out.
//! - Texts, UUIDs and bytes are places on a line, which keeps their order.
//! - Calculations with reals, and functions, give any value, but the same one each time.

use std::collections::BTreeMap;

use sql_traits::conn::SqlConn;

use crate::ast::{Agg, Arith, Func, Literal, Op, Statement, Value};
use crate::check::{Base, IrAtom, IrRule, Schema, Test, L, T};
use crate::db::Db;
use crate::error::{Error, Result};
use crate::follow::unfold;
use crate::nest::ready_query;
use crate::parse::parse;

/// Ways to put the rows of a script into a constraint.
const MOST_WAYS: usize = 2_000;

/// What to ask the solver.
pub struct Question {
    /// The rule, constraint or relation that it is about.
    pub about: String,
    pub what: What,
    /// It says "sat" or "unsat" for each way to match it. If all are "unsat", there is none.
    pub script: String,
    pub ways: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    /// A match, whatever the rows are.
    Match,
    /// A match that no other constraint forbids.
    New,
    /// A row that no constraint forbids.
    Row,
}

/// A value in the script, and whether it's an int there. Others are reals.
type Term = (String, bool);

struct Cell {
    value: Term,
    /// The name of what says that it's null.
    null: Option<String>,
}

struct Script<'a> {
    schema: &'a Schema,
    params: &'a BTreeMap<String, Base>,
    out: String,
    names: usize,
    /// What is on the line, with its place.
    line: BTreeMap<Vec<u8>, String>,
    /// Values we know nothing about.
    any: BTreeMap<String, String>,
    rows: Vec<(String, Vec<Cell>)>,
}

type Env = BTreeMap<String, Term>;

impl Script<'_> {
    fn say(&mut self, what: &str) {
        self.out += what;
        self.out.push('\n');
    }

    fn new_name(&mut self, sort: &str) -> String {
        self.names += 1;
        let name = format!("x{}", self.names);
        self.say(&format!("(declare-const {name} {sort})"));
        name
    }

    fn value(&mut self, base: Base) -> Term {
        let int = is_int(base);
        let name = self.new_name(if int { "Int" } else { "Real" });
        let range = match base {
            Base::Bool => format!("(<= 0 {name} 1)"),
            _ if int => format!("(<= {} {name} {})", number(i64::MIN), i64::MAX),
            _ => return (name, int),
        };
        self.say(&format!("(assert {range})"));
        (name, int)
    }

    fn constant(&mut self, v: &Value) -> Option<Term> {
        let mut place = |bytes: &[u8]| {
            if let Some(name) = self.line.get(bytes) {
                return name.clone();
            }
            let name = self.new_name("Real");
            let before = self.line.range(..bytes.to_vec()).next_back();
            let after = self.line.range(bytes.to_vec()..).next();
            let mut order = Vec::new();
            order.extend(before.map(|b| format!("(assert (< {} {name}))", b.1)));
            order.extend(after.map(|a| format!("(assert (< {name} {}))", a.1)));
            self.line.insert(bytes.to_vec(), name.clone());
            order.iter().for_each(|o| self.say(o));
            name
        };
        Some(match v {
            Value::Null => return None,
            Value::Int(i) | Value::Date(i) | Value::Time(i) => (number(*i), true),
            Value::Bool(b) => (u8::from(*b).to_string(), true),
            // Never compared with each other, so they may share the line.
            Value::Text(t) => (place(t.as_bytes()), false),
            Value::Uuid(u) => (place(u), false),
            Value::Bytes(b) => (place(b), false),
            Value::Real(r) => (exact(*r)?, false),
        })
    }

    fn anything(&mut self, what: String, base: Base) -> Term {
        if let Some(name) = self.any.get(&what) {
            return (name.clone(), is_int(base));
        }
        let new = self.value(base);
        self.any.insert(what, new.0.clone());
        new
    }

    /// Its value, and what must not be zero for it to have one.
    fn term(&mut self, t: &T, env: &Env, divisors: &mut Vec<String>) -> Option<Term> {
        Some(match t {
            T::Var(v) => env.get(v)?.clone(),
            T::Const(v) => self.constant(v)?,
            T::Param(p) => {
                let base = *self.params.get(p)?;
                self.anything(format!("${p}"), base)
            }
            T::As(_, t) | T::Fits(_, t) => self.term(t, env, divisors)?,
            T::Calc(op, a, b) => {
                let (a, b) = (self.term(a, env, divisors)?, self.term(b, env, divisors)?);
                if *op == Arith::Div {
                    let zero = if b.1 { "0" } else { "0.0" };
                    divisors.push(format!("(not (= {} {zero}))", b.0));
                }
                if !a.1 || !b.1 {
                    return Some(self.anything(format!("{op:?} {} {}", a.0, b.0), Base::Real));
                }
                let (a, b) = (a.0, b.0);
                let whole = match op {
                    Arith::Add => format!("(+ {a} {b})"),
                    Arith::Sub => format!("(- {a} {b})"),
                    Arith::Mul => format!("(* {a} {b})"),
                    // Towards zero, as SQL does.
                    Arith::Div => format!("(ite (>= {a} 0) (div {a} {b}) (- (div (- {a}) {b})))"),
                };
                (whole, true)
            }
            T::Call(f, args) => {
                let mut what = format!("{f:?}");
                for t in args {
                    what += " ";
                    what += &self.term(t, env, divisors)?.0;
                }
                let base = match f {
                    Func::StartsWith | Func::EndsWith | Func::Contains => Base::Bool,
                    _ => Base::Int,
                };
                self.anything(what, base)
            }
            T::Test(t) => (format!("(ite {} 1 0)", self.test(t, env)?), true),
        })
    }

    fn test(&mut self, t: &Test, env: &Env) -> Option<String> {
        let mut all = |of: &[Test], word: &str| {
            let of: Option<Vec<String>> = of.iter().map(|t| self.test(t, env)).collect();
            Some(format!("({word} {})", of?.join(" ")))
        };
        match t {
            Test::All(of) => all(of, "and true"),
            Test::Any(of) => all(of, "or false"),
            Test::Not(t) => Some(format!("(not {})", self.test(t, env)?)),
            Test::Cmp(op, a, b, _) => self.compare(*op, a, b, env),
        }
    }

    fn compare(&mut self, op: Op, a: &T, b: &T, env: &Env) -> Option<String> {
        let mut all = Vec::new();
        let (a, b) = (self.term(a, env, &mut all)?, self.term(b, env, &mut all)?);
        let word = match op {
            Op::Eq | Op::Ne => "=",
            Op::Lt => "<",
            Op::Le => "<=",
            Op::Gt => ">",
            Op::Ge => ">=",
        };
        let is = equal(word, &a, &b);
        all.push(match op {
            Op::Ne => format!("(not {is})"),
            _ => is,
        });
        Some(format!("(and {})", all.join(" ")))
    }

    fn bases(&self, rel: &str) -> Vec<Base> {
        match self.schema.stored(rel) {
            Some(r) => r.cols.iter().map(|c| c.ty.base).collect(),
            None => (self.schema.derived.get(rel).into_iter().flatten())
                .map(|t| t.base)
                .collect(),
        }
    }

    /// A row of `rel`.
    fn row(&mut self, rel: &str) -> usize {
        let mut cells = Vec::new();
        for (i, base) in self.bases(rel).into_iter().enumerate() {
            let stored = self.schema.stored(rel);
            let may = stored.is_some_and(|r| r.cols[i].nullable || r.adopted);
            let value = self.value(base);
            let null = may.then(|| self.new_name("Bool"));
            cells.push(Cell { value, null });
        }
        if let Some((key, counts)) = self.key(rel) {
            for c in counts {
                let at_least = format!("(assert (<= 1 {}))", cells[c].value.0);
                self.say(&at_least);
            }
            for (_, other) in self.rows.iter().filter(|r| r.0 == rel) {
                let same = |i: usize| same(&cells[i], &other[i]);
                let keys: Vec<String> = key.iter().map(|i| same(*i)).collect();
                let all: Vec<String> = (0..cells.len()).map(same).collect();
                self.out += &format!(
                    "(assert (=> (and true {}) (and true {})))\n",
                    keys.join(" "),
                    all.join(" ")
                );
            }
        }
        // To find it again in a model.
        let mut about = format!("; row {rel}");
        for c in &cells {
            about += &format!(" {} {}", c.value.0, c.null.as_deref().unwrap_or("-"));
        }
        self.say(&about);
        self.rows.push((rel.to_string(), cells));
        self.rows.len() - 1
    }

    /// The columns that all others depend on, and those that count something.
    fn key(&self, rel: &str) -> Option<(Vec<usize>, Vec<usize>)> {
        if let Some(r) = self.schema.stored(rel) {
            // Others may write to an adopted table.
            let sure = !r.key.is_empty() && !r.adopted;
            return sure.then(|| (r.key.clone(), Vec::new()));
        }
        let width = self.schema.derived.get(rel)?.len();
        if let Some((m, _)) = self.schema.merge(rel) {
            return Some(((0..width).filter(|i| *i != m).collect(), Vec::new()));
        }
        let [rule] = self.schema.rules.get(rel)?.as_slice() else {
            return None;
        };
        if rule.aggs.is_empty() {
            return None;
        }
        let of = |f: &dyn Fn(Option<Agg>) -> bool| {
            let all = rule.aggs.iter().enumerate();
            all.filter(|(_, a)| f(**a)).map(|(i, _)| i).collect()
        };
        let counts = |a: Option<Agg>| matches!(a, Some(Agg::Count | Agg::Distinct));
        Some((of(&|a| a.is_none()), of(&counts)))
    }

    /// What has to hold for the row to fit the atom. Names without a value get one from it.
    /// `None` if that can't be said.
    fn fits(&mut self, a: &IrAtom, row: usize, env: &mut Env) -> Option<Vec<String>> {
        let mut out = Vec::new();
        for (i, t) in a.args.iter().enumerate() {
            let Some(t) = t else { continue };
            let cell = self.rows[row].1.get(i)?;
            let (value, null) = (cell.value.clone(), cell.null.clone());
            if *t == T::Const(Value::Null) {
                out.push(null.unwrap_or_else(|| "false".into()));
                continue;
            }
            out.extend(null.map(|n| format!("(not {n})")));
            if let T::Var(v) = t {
                if !env.contains_key(v) {
                    env.insert(v.clone(), value);
                    continue;
                }
            }
            let mut divisors = Vec::new();
            let t = self.term(t, env, &mut divisors)?;
            out.append(&mut divisors);
            out.push(equal("=", &t, &value));
        }
        Some(out)
    }

    /// Say that there is a match of `rule`.
    fn matches(&mut self, rule: &IrRule) {
        let (mut env, mut left) = (Env::new(), Vec::new());
        for l in &rule.body {
            let L::Is(a) = l else {
                left.push(l);
                continue;
            };
            let row = self.row(&a.rel);
            // One condition after the other, to leave out only what can't be said.
            for i in 0..a.args.len() {
                let mut one = a.clone();
                let others = one.args.iter_mut().enumerate().filter(|(j, _)| *j != i);
                others.for_each(|(_, t)| *t = None);
                for is in self.fits(&one, row, &mut env).into_iter().flatten() {
                    self.say(&format!("(assert {is})"));
                }
            }
        }
        self.define(&mut left, &mut env);
        for l in left {
            match l {
                L::Cmp(op, a, b) => {
                    if let Some(is) = self.compare(*op, a, b, &env) {
                        self.say(&format!("(assert {is})"));
                    }
                }
                L::Not(a) => {
                    for row in 0..self.rows.len() {
                        if self.rows[row].0 != a.rel {
                            continue;
                        }
                        let known = |t: &T| {
                            let mut all = true;
                            t.each_var(&mut |v| all &= env.contains_key(v));
                            all
                        };
                        if a.args.iter().flatten().all(known) {
                            let is = self.fits(a, row, &mut env.clone());
                            self.never(is);
                        }
                    }
                    // What a rule would give, too. With a `merge`, another value may win.
                    if self.schema.merge(&a.rel).is_some() {
                        continue;
                    }
                    let rules = self.schema.rules.get(&a.rel).cloned().unwrap_or_default();
                    for r in rules {
                        if r.aggs.is_empty() && !self.schema.groups.contains_key(&a.rel) {
                            for r in unfold(self.schema, &a.rel, &r).unwrap_or_default() {
                                self.forbid(&r, Some((&a.args, &env)));
                            }
                        }
                    }
                }
                L::Is(_) => {}
            }
        }
    }

    /// Names that only stand for a calculation.
    fn define(&mut self, left: &mut Vec<&L>, env: &mut Env) {
        loop {
            let before = left.len();
            left.retain(|l| {
                let L::Cmp(Op::Eq, a, b) = l else { return true };
                for (x, t) in [(a, b), (b, a)] {
                    let T::Var(x) = x else { continue };
                    if env.contains_key(x) {
                        continue;
                    }
                    let mut divisors = Vec::new();
                    let t = self.term(t, env, &mut divisors);
                    // One that may have no value isn't worth the trouble.
                    if let (Some(t), true) = (t, divisors.is_empty()) {
                        env.insert(x.clone(), t);
                        return false;
                    }
                }
                true
            });
            if left.len() == before {
                return;
            }
        }
    }

    fn never(&mut self, is: Option<Vec<String>>) {
        if let Some(is) = is {
            self.say(&format!("(assert (not (and true {})))", is.join(" ")));
        }
    }

    /// Say that `rule` has no match among the rows. With a head, only that it doesn't give that.
    fn forbid(&mut self, rule: &IrRule, head: Option<(&[Option<T>], &Env)>) {
        // It may be another row that isn't there.
        if rule.body.iter().any(|l| matches!(l, L::Not(_))) {
            return;
        }
        let mut ways: Vec<(Env, Vec<String>)> = vec![(Env::new(), Vec::new())];
        for l in &rule.body {
            let L::Is(a) = l else { continue };
            let mut next = Vec::new();
            for (env, is) in &ways {
                for row in 0..self.rows.len() {
                    if self.rows[row].0 != a.rel {
                        continue;
                    }
                    let mut env = env.clone();
                    if let Some(more) = self.fits(a, row, &mut env) {
                        next.push((env, is.iter().cloned().chain(more).collect()));
                    }
                }
                if next.len() > MOST_WAYS {
                    return;
                }
            }
            ways = next;
        }
        for (mut env, mut is) in ways {
            let mut left: Vec<&L> = rule
                .body
                .iter()
                .filter(|l| !matches!(l, L::Is(_)))
                .collect();
            self.define(&mut left, &mut env);
            let mut sure = true;
            for l in left {
                if let L::Cmp(op, a, b) = l {
                    let one = self.compare(*op, a, b, &env);
                    sure &= one.is_some();
                    is.extend(one);
                }
            }
            if let Some((args, outside)) = head {
                for (h, t) in rule.head.iter().zip(args) {
                    let Some(t) = t else { continue };
                    let mut all = Vec::new();
                    let (h, t) = (
                        self.term(h, &env, &mut all),
                        self.term(t, outside, &mut all),
                    );
                    match (h, t) {
                        (Some(h), Some(t)) => all.push(equal("=", &h, &t)),
                        _ => sure = false,
                    }
                    is.append(&mut all);
                }
            }
            self.never(sure.then_some(is));
        }
    }
}

fn is_int(base: Base) -> bool {
    !matches!(base, Base::Real | Base::Text | Base::Uuid | Base::Bytes)
}

fn equal(op: &str, a: &Term, b: &Term) -> String {
    let real = |t: &Term, o: &Term| match t.1 && !o.1 {
        true => format!("(to_real {})", t.0),
        false => t.0.clone(),
    };
    format!("({op} {} {})", real(a, b), real(b, a))
}

fn same(a: &Cell, b: &Cell) -> String {
    let is = equal("=", &a.value, &b.value);
    match (&a.null, &b.null) {
        (Some(m), Some(n)) => format!("(and (= {m} {n}) (or {m} {is}))"),
        _ => is,
    }
}

fn number(i: i64) -> String {
    match i < 0 {
        true => format!("(- {})", i.unsigned_abs()),
        false => i.to_string(),
    }
}

/// A real is a whole number times a power of two.
fn exact(r: f64) -> Option<String> {
    if !r.is_finite() {
        return None;
    }
    let bits = r.to_bits();
    let (exponent, part) = ((bits >> 52 & 0x7ff) as i32, bits & ((1 << 52) - 1));
    let (whole, power) = match exponent {
        0 => (part, -1074),
        e => (part | 1 << 52, e - 1075),
    };
    // Enough for all that people write. For others, any value will do.
    if whole != 0 && !(-300..=300).contains(&power) {
        return None;
    }
    let two = |n: i32| {
        let mut all = String::from("1.0");
        (0..n).for_each(|_| all = format!("(* 2.0 {all})"));
        all
    };
    let size = match power {
        _ if whole == 0 => "0.0".to_string(),
        p if p < 0 => {
            // Shorter, for 0.5 and the like.
            let less = (whole.trailing_zeros() as i32).min(-p);
            format!("(/ {}.0 {})", whole >> less, two(-p - less))
        }
        p => format!("(* {whole}.0 {})", two(p)),
    };
    Some(match r < 0.0 {
        true => format!("(- {size})"),
        false => size,
    })
}

/// One script for all of `ways`, each on its own.
fn script(
    schema: &Schema,
    params: &BTreeMap<String, Base>,
    ways: &[IrRule],
    never: &[&IrRule],
) -> String {
    let mut out = String::new();
    for way in ways {
        let mut s = Script {
            schema,
            params,
            out: String::from("(push)\n"),
            names: 0,
            line: BTreeMap::new(),
            any: BTreeMap::new(),
            rows: Vec::new(),
        };
        s.matches(way);
        never.iter().for_each(|r| s.forbid(r, None));
        s.say("(check-sat)\n(pop)");
        out += &s.out;
    }
    out
}

impl<C: SqlConn> Db<C> {
    /// What to ask about the rules and constraints.
    #[doc(hidden)]
    pub fn smt(&self) -> Vec<Question> {
        let schema = &self.state.schema;
        let none = BTreeMap::new();
        let mut out = Vec::new();
        let mut ask = |about: String, what, ways: &[IrRule], never: &[&IrRule]| {
            out.push(Question {
                about,
                what,
                script: script(schema, &none, ways, never),
                ways: ways.len(),
            });
        };
        let of = |rule: &IrRule| unfold(schema, "", rule).unwrap_or_default();
        let texts = self.state.constraints().map(|c| c.1.clone());
        let rules = self.state.guards.queries().map(|q| of(&q.rule));
        let all: Vec<(String, Vec<IrRule>)> = texts.zip(rules).collect();
        for (i, (text, ways)) in all.iter().enumerate() {
            if ways.is_empty() {
                continue;
            }
            let others = all.iter().enumerate().filter(|(j, _)| *j != i);
            let others: Vec<&IrRule> = others.flat_map(|(_, o)| &o.1).collect();
            ask(text.clone(), What::Match, ways, &[]);
            ask(text.clone(), What::New, ways, &others);
        }
        let never: Vec<&IrRule> = all.iter().flat_map(|a| &a.1).collect();
        for (name, rules) in &schema.rules {
            // Those that `nest` made, and copies.
            if name.contains(['#', '+', '*', ' ']) {
                continue;
            }
            for (i, r) in rules.iter().enumerate() {
                let (ways, about) = (of(r), format!("rule {} of {name}", i + 1));
                if !ways.is_empty() {
                    ask(about.clone(), What::Match, &ways, &[]);
                    ask(about, What::New, &ways, &never);
                }
            }
        }
        for rel in schema.rels.values().filter(|r| r.merge.is_none()) {
            let any = IrAtom {
                rel: rel.name.clone(),
                args: vec![None; rel.cols.len()],
            };
            let any = IrRule {
                head: Vec::new(),
                body: vec![L::Is(any)],
                aggs: Vec::new(),
            };
            ask(rel.name.clone(), What::Row, &[any], &never);
        }
        out
    }

    /// The same for a question.
    #[doc(hidden)]
    pub fn smt_question(&self, src: &str) -> Result<Question> {
        let program = parse(src)?;
        let [(Statement::Query(body, ask, _), _)] = program.as_slice() else {
            return Err(Error::new("give it one question"));
        };
        let p = (self.state.things).question(&self.state.schema.rels, body)?;
        let ((mut body, _), mut paths): ((Vec<Literal>, _), _) = (p.it, BTreeMap::new());
        ready_query(&self.state.schema.rels, &mut body, &mut paths)?;
        let schema = self.state.with_paths(paths)?;
        let q = schema.query(&body, ask)?;
        let ways = unfold(&schema, "", &q.rule).unwrap_or_default();
        Ok(Question {
            about: src.to_string(),
            what: What::Match,
            script: script(&schema, &q.params, &ways, &[]),
            ways: ways.len(),
        })
    }
}
