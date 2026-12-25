// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! What a test case is: facts, rules and steps over a fixed schema, which cases
//! make sense, and how each is written as a program.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::fmt;

use crate::reference::columns;
use mentat_datalog::Value;

/// A value with an order, so that rows can be kept in sets.
#[derive(Clone, Debug)]
pub enum V {
    Null,
    Bool(bool),
    Int(i64),
    /// What doesn't fit an `Int`. No relation can hold it.
    Wide(i128),
    /// Never NaN or -0.0.
    Real(f64),
    Text(String),
    /// Days, and microseconds, since 1970.
    Date(i64),
    Time(i64),
    Uuid(u8),
    Bytes(Vec<u8>),
}

pub const DAY: i64 = 86_400_000_000;

/// The year, month and day, by counting from 1970.
pub fn day_of(mut n: i64) -> (i64, i64, i64) {
    let mut y = 1970;
    let leap = |y: i64| y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    while n < 0 {
        y -= 1;
        n += 365 + i64::from(leap(y));
    }
    while n >= 365 + i64::from(leap(y)) {
        n -= 365 + i64::from(leap(y));
        y += 1;
    }
    let mut m = 0;
    let feb = 28 + i64::from(leap(y));
    for days in [31, feb, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31] {
        m += 1;
        if n < days {
            break;
        }
        n -= days;
    }
    (y, m, n + 1)
}

pub fn date_text(n: i64) -> String {
    let (y, m, d) = day_of(n);
    format!("{y}-{m:02}-{d:02}")
}

/// With `decimals` for the fraction of a second.
pub fn time_text(n: i64, sep: char, decimals: usize) -> String {
    let (day, rest) = (n.div_euclid(DAY), n.rem_euclid(DAY));
    let (s, part) = (rest / 1_000_000, rest % 1_000_000);
    let part = &format!(".{part:06}")[..if decimals == 0 { 0 } else { decimals + 1 }];
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    format!("{}{sep}{h:02}:{m:02}:{s:02}{part}", date_text(day))
}

pub fn uuid_text(n: u8) -> String {
    let two = format!("{n:02x}");
    [4, 2, 2, 2, 6].map(|k| two.repeat(k)).join("-")
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

impl V {
    pub fn real(r: f64) -> V {
        V::Real(r + 0.0)
    }

    pub fn int(i: i128) -> V {
        i64::try_from(i).map_or(V::Wide(i), V::Int)
    }

    /// An int of either size.
    pub fn whole(&self) -> Option<i128> {
        match self {
            V::Int(i) => Some(i128::from(*i)),
            V::Wide(i) => Some(*i),
            _ => None,
        }
    }

    pub fn ty(&self) -> Option<Ty> {
        Some(match self {
            V::Null => return None,
            V::Bool(_) => Ty::Bool,
            V::Int(_) | V::Wide(_) => Ty::Int,
            V::Real(_) => Ty::Real,
            V::Text(_) => Ty::Text,
            V::Date(_) => Ty::Date,
            V::Time(_) => Ty::Time,
            V::Uuid(_) => Ty::Uuid,
            V::Bytes(_) => Ty::Bytes,
        })
    }

    pub fn from(v: &Value) -> V {
        match v {
            Value::Null => V::Null,
            Value::Int(i) => V::Int(*i),
            Value::Real(r) => V::real(*r),
            Value::Text(s) => V::Text(s.clone()),
            Value::Bool(b) => V::Bool(*b),
            Value::Date(n) => V::Date(*n),
            Value::Time(n) => V::Time(*n),
            Value::Uuid(b) => {
                assert!(b.iter().all(|x| *x == b[0]), "{v} isn't one of ours");
                V::Uuid(b[0])
            }
            Value::Bytes(b) => V::Bytes(b.clone()),
        }
    }

    pub fn value(&self) -> Value {
        match self {
            V::Null => Value::Null,
            V::Int(i) => Value::Int(*i),
            V::Wide(i) => unreachable!("{i} in a program"),
            V::Real(r) => Value::Real(*r),
            V::Text(s) => Value::Text(s.clone()),
            V::Bool(b) => Value::Bool(*b),
            V::Date(n) => Value::Date(*n),
            V::Time(n) => Value::Time(*n),
            V::Uuid(n) => Value::Uuid([*n; 16]),
            V::Bytes(b) => Value::Bytes(b.clone()),
        }
    }

    fn rank(&self) -> u8 {
        match self {
            V::Null => 0,
            V::Bool(_) => 1,
            V::Int(_) | V::Wide(_) => 2,
            V::Real(_) => 3,
            V::Text(_) => 4,
            V::Date(_) => 5,
            V::Time(_) => 6,
            V::Uuid(_) => 7,
            V::Bytes(_) => 8,
        }
    }
}

impl Ord for V {
    fn cmp(&self, o: &V) -> Ordering {
        if let (Some(a), Some(b)) = (self.whole(), o.whole()) {
            return a.cmp(&b);
        }
        match (self, o) {
            (V::Bool(a), V::Bool(b)) => a.cmp(b),
            (V::Real(a), V::Real(b)) => a.total_cmp(b),
            (V::Text(a), V::Text(b)) => a.cmp(b),
            (V::Date(a), V::Date(b)) | (V::Time(a), V::Time(b)) => a.cmp(b),
            (V::Uuid(a), V::Uuid(b)) => a.cmp(b),
            (V::Bytes(a), V::Bytes(b)) => a.cmp(b),
            _ => self.rank().cmp(&o.rank()),
        }
    }
}

impl PartialOrd for V {
    fn partial_cmp(&self, o: &V) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl PartialEq for V {
    fn eq(&self, o: &V) -> bool {
        self.cmp(o) == Ordering::Equal
    }
}

impl Eq for V {}

pub type Row = Vec<V>;
pub type Rows = BTreeSet<Row>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Ty {
    Int,
    Text,
    Real,
    Bool,
    Date,
    Time,
    Uuid,
    Bytes,
}

pub struct BaseRel {
    pub name: &'static str,
    /// Name, type, and whether it may be null.
    pub cols: &'static [(&'static str, Ty, bool)],
    /// How many of the first columns are the key; 0 for a plain set.
    pub key: usize,
    decl: &'static str,
    pub history: bool,
}

/// One relation of each kind: a key of one int that others refer to, sets of
/// pairs of ints and of texts, a wide one, a key of two columns, and dates and such.
pub const BASE: [BaseRel; 6] = [
    BaseRel {
        name: "node",
        cols: &[
            ("id", Ty::Int, false),
            ("tag", Ty::Text, true),
            ("w", Ty::Real, false),
        ],
        key: 1,
        decl: ".rel node(id: int, tag: text?, w: real) key id",
        history: true,
    },
    BaseRel {
        name: "e",
        cols: &[("a", Ty::Int, false), ("b", Ty::Int, false)],
        key: 0,
        decl: ".rel e(a: node, b: node) unchecked",
        history: true,
    },
    BaseRel {
        name: "s",
        cols: &[("a", Ty::Text, false), ("b", Ty::Text, false)],
        key: 0,
        decl: ".rel s(a: text, b: text)",
        history: true,
    },
    BaseRel {
        name: "g",
        cols: &[
            ("k", Ty::Text, false),
            ("a", Ty::Int, false),
            ("b", Ty::Int, false),
            ("w", Ty::Int, false),
        ],
        key: 0,
        decl: ".rel g(k: text, a: int, b: int, w: int)",
        history: true,
    },
    BaseRel {
        name: "p",
        cols: &[
            ("k", Ty::Text, false),
            ("on", Ty::Bool, false),
            ("n", Ty::Int, true),
            ("r", Ty::Real, false),
        ],
        key: 2,
        decl: ".rel p(k: text, on: bool, n: int?, r: real) key k, on no history",
        history: false,
    },
    BaseRel {
        name: "ev",
        cols: &[
            ("id", Ty::Uuid, false),
            ("on", Ty::Date, false),
            ("at", Ty::Time, true),
            ("data", Ty::Bytes, true),
        ],
        key: 1,
        decl: ".rel ev(id: uuid, on: date, at: time?, data: bytes?) key id",
        history: true,
    },
];

/// Tables that others could have made: the statement, and the declaration. A column named
/// `rowid` hides the database's own.
pub const OLD: [&[(&str, &str)]; BASE.len()] = [
    &[
        (
            "CREATE TABLE \"Node Table\" (\"Id\" INTEGER PRIMARY KEY, \"Tag\" TEXT, \"W\" REAL NOT NULL, \"More\" TEXT DEFAULT 'x')",
            ".rel node(id \"Id\": int, tag \"Tag\": text?, w \"W\": real) key id table \"Node Table\"",
        ),
        (
            "CREATE TABLE nodes (w NUMERIC, tag VARCHAR(20) COLLATE NOCASE, id INT NOT NULL UNIQUE, rowid INT DEFAULT 1)",
            ".rel node(id: int, tag: text?, w: real) key id table \"NODES\"",
        ),
    ],
    &[
        (
            "CREATE TABLE edges (b INTEGER, a INTEGER)",
            ".rel e(a: node, b: node) table \"edges\"",
        ),
        (
            "CREATE TABLE edges (x INT, rowid INT, PRIMARY KEY (x, rowid))",
            ".rel e(a \"x\": node, b \"rowid\": node) table \"edges\"",
        ),
    ],
    &[
        (
            "CREATE TABLE \"S's\" (a TEXT COLLATE NOCASE, b TEXT)",
            ".rel s(a: text, b: text) table \"S's\"",
        ),
        (
            "CREATE TABLE \"S's\" (\"group\", \"order\")",
            ".rel s(a \"group\": text, b \"order\": text) table \"S's\"",
        ),
    ],
    &[(
        "CREATE TABLE wide (w, b BIGINT, a INTEGER, k CHAR)",
        ".rel g(k: text, a: int, b: int, w: int) table \"wide\"",
    )],
    &[(
        "CREATE TABLE pp (r DOUBLE, n INT, \"on\" BOOLEAN, k TEXT, PRIMARY KEY (k, \"on\"))",
        ".rel p(k: text, on: bool, n: int?, r: real) key k, on table \"pp\"",
    )],
    &[
        (
            "CREATE TABLE evs (id UUID PRIMARY KEY, \"on\" DATE, at DATETIME, data)",
            ".rel ev(id: uuid as text, on: date, at: time? as unix_ms, data: bytes?) key id table \"evs\"",
        ),
        (
            "CREATE TABLE evs (data BLOB, at TEXT, \"on\" TEXT NOT NULL, id BLOB UNIQUE NOT NULL)",
            ".rel ev(id: uuid, on: date as \"YYYY-MM-DD\", at: time? as \"YYYY-MM-DDTHH:MM:SS.SSSZ\", data: bytes?) key id table \"evs\"",
        ),
    ],
];

pub const EDGE: usize = 1;
pub const WIDE: usize = 3;

/// The first variable of each type, in the order of `Ty`.
pub const FIRST: [usize; 8] = [0, 6, 10, 14, 16, 20, 24, 26];

/// The variables that hold the values being merged, and nothing else.
pub fn merged_vars(ty: Ty) -> [usize; 2] {
    match ty {
        Ty::Int => [4, 5],
        Ty::Real => [12, 13],
        // The others can't be added, so there is never a second one.
        Ty::Date => [19, 19],
        Ty::Time => [23, 23],
        _ => [9, 9],
    }
}

pub const VARS: [(&str, Ty); 28] = [
    ("I", Ty::Int),
    ("J", Ty::Int),
    ("K", Ty::Int),
    ("L", Ty::Int),
    ("M", Ty::Int),
    ("N", Ty::Int),
    ("S", Ty::Text),
    ("T", Ty::Text),
    ("U", Ty::Text),
    ("V", Ty::Text),
    ("Q", Ty::Real),
    ("R", Ty::Real),
    ("O", Ty::Real),
    ("P", Ty::Real),
    ("B", Ty::Bool),
    ("C", Ty::Bool),
    ("D", Ty::Date),
    ("E", Ty::Date),
    ("F", Ty::Date),
    ("G", Ty::Date),
    ("At", Ty::Time),
    ("Bt", Ty::Time),
    ("Ct", Ty::Time),
    ("Dt", Ty::Time),
    ("Id", Ty::Uuid),
    ("Jd", Ty::Uuid),
    ("X", Ty::Bytes),
    ("Y", Ty::Bytes),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rel {
    Base(usize),
    Def(usize),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Term {
    Any,
    Null,
    Var(usize),
    Const(V),
    /// A `$name`, with its value.
    Param(V),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Steps {
    Plus,
    Star,
}

impl Steps {
    pub fn sign(self) -> &'static str {
        match self {
            Steps::Plus => "+",
            Steps::Star => "*",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Atom {
    pub rel: Rel,
    /// Follow the relation, from its first column to its second or back.
    pub path: Option<(Steps, bool)>,
    pub args: Vec<Term>,
    /// Write the columns by name, without those that are `_`.
    pub named: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arith {
    Add,
    Sub,
    Mul,
    Div,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Var(usize),
    Const(V),
    /// Only on its own in a comparison.
    Param(V),
    Calc(Arith, Box<Expr>, Box<Expr>),
    /// Of two texts, none of them calculated.
    Call(Func, Box<Expr>, Box<Expr>),
    /// Of a date or a time.
    Part(Part, Box<Expr>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Date,
    Year,
    Month,
    Day,
    Micros,
}

impl Part {
    pub const ALL: [Part; 5] = [Part::Date, Part::Year, Part::Month, Part::Day, Part::Micros];

    pub fn name(self) -> &'static str {
        match self {
            Part::Date => "date",
            Part::Year => "year",
            Part::Month => "month",
            Part::Day => "day",
            Part::Micros => "micros",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Func {
    StartsWith,
    EndsWith,
    Contains,
    Distance,
}

impl Func {
    pub fn name(self) -> &'static str {
        match self {
            Func::StartsWith => "starts_with",
            Func::EndsWith => "ends_with",
            Func::Contains => "contains",
            Func::Distance => "distance",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Lit {
    Is(Atom),
    Not(Atom),
    Cmp(Op, Expr, Expr),
    /// `X = …`, which gives X its value if no atom does.
    Let(usize, Expr),
    /// `X = Y + by`, with a limit on X so that recursion ends.
    Bump {
        to: usize,
        from: usize,
        by: i64,
        limit: i64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Agg {
    Sum,
    Avg,
    Count,
    Distinct,
    Min,
    Max,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    pub head: Vec<Expr>,
    pub body: Vec<Lit>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Plain,
    /// The last column is summed up. One rule, not recursive.
    Agg(Agg),
    /// Each key keeps the row with the smallest or largest last column.
    Min,
    Max,
}

impl Kind {
    pub fn merges(self) -> bool {
        matches!(self, Kind::Min | Kind::Max)
    }
}

/// A relation that rules compute. It may read those of earlier groups, and its
/// own group's under these conditions: not under `not`, and not in its first
/// rule.
#[derive(Clone, Debug, PartialEq)]
pub struct Def {
    pub cols: Vec<Ty>,
    pub kind: Kind,
    pub group: usize,
    pub rules: Vec<Rule>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Decl {
    Frozen(usize, bool),
    Store(Rel, Option<Steps>),
    /// Another rule, which reads earlier groups only.
    Rule(usize, Rule),
    /// Give a relation's first rules again.
    Again(usize),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Fact(usize, Row),
    Delete(Atom, Vec<Lit>),
    /// `Any` for the columns to leave alone.
    Update(usize, Vec<Term>, Vec<Lit>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AsOf {
    Tx(i64),
    /// A time, made from that of a transaction.
    Time(usize, When),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum When {
    Exactly,
    /// Without the milliseconds.
    Second,
    /// With a `T` before the hours.
    T,
    LongAgo,
    Later,
    Never,
}

impl AsOf {
    /// As written in a program. `times` are those of the transactions so far.
    pub fn text(self, times: &[String]) -> String {
        let (n, when) = match self {
            AsOf::Tx(n) => return n.to_string(),
            AsOf::Time(n, when) => (n, when),
        };
        let at = times.get(n.min(times.len().max(1) - 1));
        let at = at.map_or("2001-02-03 04:05:06.789", |s| s);
        let s = match when {
            When::Exactly => at.to_string(),
            When::Second => at[..19.min(at.len())].to_string(),
            When::T => at.replace(' ', "T"),
            When::LongAgo => "1999-12-31".to_string(),
            When::Later => "2999-01-01 10:30".to_string(),
            When::Never => "soon".to_string(),
        };
        format!("\"{s}\"")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Query {
    pub body: Vec<Lit>,
    pub as_of: Option<AsOf>,
    /// Variables, and whether the largest comes first.
    pub order: Vec<(usize, bool)>,
    pub limit: Option<usize>,
    /// Only with an order.
    pub offset: Option<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Run {
        decl: Option<Decl>,
        changes: Vec<Change>,
        queries: Vec<Query>,
        /// End with a query that can't work.
        fail: bool,
    },
    /// `Db::insert`
    Insert(usize, Vec<Row>),
    /// `Db::drop_rules`
    Drop(usize),
    Reopen,
    Analyze,
    /// Steps in one transaction, or a part of one.
    Tx(Vec<Step>, End),
}

/// How a transaction ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Commit,
    Rollback,
    /// Without saying so.
    Dropped,
    /// `what_if`, the only one that fits inside another.
    WhatIf,
}

impl Step {
    /// It, and the steps in it.
    pub fn all(&self) -> Vec<&Step> {
        let mut out = vec![self];
        if let Step::Tx(steps, _) = self {
            out.extend(steps.iter().flat_map(Step::all));
        }
        out
    }

    pub fn all_mut(&mut self, f: &mut dyn FnMut(&mut Step)) {
        f(self);
        if let Step::Tx(steps, _) = self {
            steps.iter_mut().for_each(|s| s.all_mut(f));
        }
    }
}

#[derive(Clone, PartialEq)]
pub struct Case {
    /// Which relations use a table that was there before: 0 for none, or one
    /// of `OLD`, from 1.
    pub old: [usize; BASE.len()],
    /// Has ints near the largest and the smallest.
    pub big: bool,
    /// Someone watches all relations.
    pub watch: bool,
    /// Programs without declarations are prepared the first time, and kept.
    pub prepared: bool,
    pub facts: Vec<(usize, Row)>,
    pub defs: Vec<Def>,
    pub steps: Vec<Step>,
}

impl Case {
    pub fn cols(&self, r: Rel) -> Vec<(Ty, bool)> {
        match r {
            Rel::Base(i) => BASE[i].cols.iter().map(|c| (c.1, c.2)).collect(),
            Rel::Def(i) => self.defs[i].cols.iter().map(|t| (*t, false)).collect(),
        }
    }

    /// The columns that a path along `r` goes between.
    pub fn ends(&self, r: Rel) -> Option<(usize, usize)> {
        match r {
            Rel::Base(EDGE | 2) => Some((0, 1)),
            Rel::Base(WIDE) => Some((1, 2)),
            Rel::Base(_) => None,
            Rel::Def(i) => {
                let d = &self.defs[i];
                (!d.kind.merges() && matches!(d.cols[..], [a, b] if a == b)).then_some((0, 1))
            }
        }
    }

    pub fn history(&self, base: usize) -> bool {
        BASE[base].history && self.old[base] == 0
    }

    pub fn group(&self, r: Rel) -> Option<usize> {
        match r {
            Rel::Base(_) => None,
            Rel::Def(i) => Some(self.defs[i].group),
        }
    }
}

// ------------------------------------------------------------ what makes sense

pub fn each_var(e: &Expr, f: &mut dyn FnMut(usize)) {
    match e {
        Expr::Var(v) => f(*v),
        Expr::Calc(_, a, b) | Expr::Call(_, a, b) => {
            each_var(a, f);
            each_var(b, f);
        }
        Expr::Part(_, a) => each_var(a, f),
        Expr::Const(_) | Expr::Param(_) => {}
    }
}

fn each_calc(e: &Expr, f: &mut dyn FnMut(&Expr, &Expr)) {
    if let Expr::Calc(_, a, b) = e {
        f(a, b);
        each_calc(a, f);
        each_calc(b, f);
    }
}

/// Whether the caller gives a part of it.
fn asks(e: &Expr) -> bool {
    match e {
        Expr::Param(_) => true,
        Expr::Calc(_, a, b) | Expr::Call(_, a, b) => asks(a) || asks(b),
        Expr::Part(_, a) => asks(a),
        Expr::Var(_) | Expr::Const(_) => false,
    }
}

/// The type of a calculation, or nothing if it isn't allowed. The numbers have
/// to stay small and exact, so that neither overflow nor the order of a sum
/// matters: ints are multiplied by a constant only, and reals are halved.
pub fn expr_ty(e: &Expr) -> Option<Ty> {
    let zero = |e: &Expr| matches!(e, Expr::Const(V::Int(0))) || *e == Expr::Const(V::Real(0.0));
    match e {
        Expr::Var(v) => Some(VARS[*v].1),
        Expr::Const(v) | Expr::Param(v) => v.ty(),
        Expr::Call(f, a, b) => {
            let text = |e: &Expr| {
                !matches!(e, Expr::Calc(..) | Expr::Call(..)) && expr_ty(e) == Some(Ty::Text)
            };
            let ty = match f {
                Func::Distance => Ty::Int,
                _ => Ty::Bool,
            };
            (text(a) && text(b)).then_some(ty)
        }
        Expr::Part(p, a) => {
            let fits = match (p, expr_ty(a)?) {
                (Part::Date | Part::Micros, t) => t == Ty::Time,
                (_, t) => matches!(t, Ty::Date | Ty::Time),
            };
            let ty = match p {
                Part::Date => Ty::Date,
                _ => Ty::Int,
            };
            let simple = matches!(**a, Expr::Var(_) | Expr::Const(_));
            (fits && simple).then_some(ty)
        }
        Expr::Calc(op, a, b) => {
            if matches!((&**a, &**b), (Expr::Param(_), _) | (_, Expr::Param(_))) {
                return None;
            }
            let (x, y) = (expr_ty(a)?, expr_ty(b)?);
            let number = |t| matches!(t, Ty::Int | Ty::Real);
            match (op, x, y) {
                (Arith::Add | Arith::Sub, Ty::Date | Ty::Time, Ty::Int) => return Some(x),
                (Arith::Add, Ty::Int, Ty::Date | Ty::Time) => return Some(y),
                (Arith::Sub, Ty::Date, Ty::Date) | (Arith::Sub, Ty::Time, Ty::Time) => {
                    return Some(Ty::Int);
                }
                _ => {}
            }
            if !number(x) || !number(y) {
                return None;
            }
            let ok = match op {
                Arith::Add | Arith::Sub => true,
                Arith::Mul => matches!(**b, Expr::Const(_)),
                Arith::Div if x == Ty::Real || y == Ty::Real => **b == Expr::Const(V::Real(2.0)),
                Arith::Div => !zero(b) && matches!(**b, Expr::Const(_) | Expr::Var(_)),
            };
            let real = x == Ty::Real || y == Ty::Real;
            ok.then_some(if real { Ty::Real } else { Ty::Int })
        }
    }
}

fn divides(e: &Expr) -> bool {
    match e {
        Expr::Calc(op, a, b) => {
            (*op == Arith::Div && matches!(**b, Expr::Var(_))) || divides(a) || divides(b)
        }
        _ => false,
    }
}

/// Where a body stands, and so what it may do.
#[derive(Clone, Copy)]
struct Place {
    /// It may read groups before this one, and this one if `own`.
    group: usize,
    own: bool,
    params: bool,
}

impl Case {
    fn atom_ok(&self, a: &Atom, at: Place, positive: bool) -> bool {
        if let Rel::Def(i) = a.rel {
            let Some(d) = self.defs.get(i) else {
                return false;
            };
            let own = d.group == at.group && at.own && positive && a.path.is_none();
            if d.group >= at.group && !own {
                return false;
            }
        }
        let base = matches!(a.rel, Rel::Base(_));
        if a.named && !base {
            return false;
        }
        let mut cols = self.cols(a.rel);
        if let Some((_, back)) = a.path {
            let Some((x, y)) = self.ends(a.rel) else {
                return false;
            };
            let named = back || cols.len() > 2;
            if named != a.named && (named || !base) {
                return false;
            }
            cols = vec![cols[x], cols[y]];
        }
        a.args.len() == cols.len()
            && a.args.iter().zip(&cols).all(|(t, (ty, null))| match t {
                Term::Any => true,
                Term::Null => *null && a.path.is_none(),
                Term::Var(v) => VARS[*v].1 == *ty,
                Term::Const(v) => v.ty() == Some(*ty),
                Term::Param(v) => at.params && v.ty() == Some(*ty),
            })
    }

    /// Whether the body makes sense, and the variables it gives a value.
    /// `bound` holds those that have one already.
    fn body_ok(&self, body: &[Lit], bound: &BTreeSet<usize>, at: Place) -> Option<BTreeSet<usize>> {
        let mut vars = bound.clone();
        let mut recursive = false;
        for l in body {
            if let Lit::Is(a) = l {
                if !self.atom_ok(a, at, true) {
                    return None;
                }
                recursive |= self.group(a.rel) == Some(at.group);
                vars.extend(a.args.iter().filter_map(|t| match t {
                    Term::Var(v) => Some(*v),
                    _ => None,
                }));
            }
        }
        let atoms = vars.clone();
        let known = |e: &Expr, vars: &BTreeSet<usize>| {
            let mut ok = true;
            each_var(e, &mut |v| ok &= vars.contains(&v));
            ok
        };
        // Those that give a value, in any order.
        let mut waiting: Vec<(usize, Expr)> = Vec::new();
        for l in body {
            match l {
                Lit::Let(v, e) => {
                    let plain = !matches!(e, Expr::Calc(..));
                    if expr_ty(e) != Some(VARS[*v].1)
                        || matches!(e, Expr::Param(_))
                        || (asks(e) && !at.params)
                        || (recursive && !plain)
                    {
                        return None;
                    }
                    waiting.push((*v, e.clone()));
                }
                Lit::Bump {
                    to,
                    from,
                    by,
                    limit,
                } => {
                    let int = |v: &usize| VARS[*v].1 == Ty::Int;
                    if !int(to) || !int(from) || !(-3..=3).contains(by) || limit.abs() > 6 {
                        return None;
                    }
                    if *by == 0 {
                        return None;
                    }
                    waiting.push((*to, Expr::Var(*from)));
                }
                _ => {}
            }
        }
        loop {
            let n = waiting.len();
            waiting.retain(|(v, e)| {
                let ready = known(e, &vars);
                if ready {
                    vars.insert(*v);
                }
                !ready
            });
            if waiting.is_empty() {
                break;
            }
            if waiting.len() == n {
                return None;
            }
        }
        for l in body {
            let ok = match l {
                Lit::Not(a) => {
                    let known = |t: &Term| !matches!(t, Term::Var(v) if !vars.contains(v));
                    self.atom_ok(a, at, false) && a.args.iter().all(known)
                }
                Lit::Cmp(op, a, b) => {
                    let (x, y) = (expr_ty(a)?, expr_ty(b)?);
                    // A parameter gets its type from a column.
                    let param = match (a, b) {
                        (Expr::Param(_), _) => return None,
                        (Expr::Var(v), Expr::Param(_)) => at.params && atoms.contains(v),
                        (Expr::Call(..), Expr::Param(_)) => at.params,
                        (_, Expr::Param(_)) => return None,
                        _ => at.params || !(asks(a) || asks(b)),
                    };
                    let var = |e: &Expr| matches!(e, Expr::Var(_));
                    let same = x == y;
                    let mixed = matches!((x, y), (Ty::Int, Ty::Real) | (Ty::Real, Ty::Int))
                        // `I = 1.5` would give a variable a value of the other type.
                        && (*op != Op::Eq || !(var(a) || var(b)));
                    let ordered = x != Ty::Bool || matches!(op, Op::Eq | Op::Ne);
                    param && ordered && (same || mixed) && known(a, &vars) && known(b, &vars)
                }
                _ => true,
            };
            if !ok {
                return None;
            }
        }
        // A divisor known to be zero is an error, found by following `X = 0`.
        let zero = |e: &Expr| matches!(e, Expr::Const(V::Int(0)));
        let mut zeros = false;
        let mut division = false;
        for l in body {
            match l {
                Lit::Let(_, e) => {
                    zeros |= zero(e);
                    division |= divides(e);
                }
                Lit::Cmp(op, a, b) => {
                    zeros |= *op == Op::Eq && (zero(a) || zero(b));
                    division |= divides(a) || divides(b);
                }
                _ => {}
            }
        }
        if zeros && division {
            return None;
        }
        Some(vars)
    }

    fn rule_ok(&self, def: usize, r: &Rule, own: bool) -> bool {
        let d = &self.defs[def];
        let at = Place {
            group: d.group,
            own,
            params: false,
        };
        let Some(vars) = self.body_ok(&r.body, &BTreeSet::new(), at) else {
            return false;
        };
        if r.body.is_empty() || r.head.len() != d.cols.len() {
            return false;
        }
        let recursive = r.body.iter().any(|l| self.own(l, d.group));
        let zeros = r.body.iter().any(|l| {
            let zero = |e: &Expr| *e == Expr::Const(V::Int(0));
            matches!(l, Lit::Let(_, e) if zero(e))
                || matches!(l, Lit::Cmp(Op::Eq, a, b) if zero(a) || zero(b))
        });
        let last = d.cols.len() - 1;
        for (i, (e, ty)) in r.head.iter().zip(&d.cols).enumerate() {
            let mut known = true;
            each_var(e, &mut |v| known &= vars.contains(&v));
            let calc = matches!(e, Expr::Calc(..));
            let merged = d.kind.merges() && i == last;
            let ty_ok = match d.kind {
                Kind::Agg(Agg::Count) if i == last => *e == Expr::Const(V::Int(1)),
                Kind::Agg(Agg::Distinct) if i == last => true,
                Kind::Agg(Agg::Avg) if i == last => {
                    matches!(expr_ty(e), Some(Ty::Int | Ty::Real))
                }
                _ => expr_ty(e) == Some(*ty),
            };
            if !known
                || !ty_ok
                || expr_ty(e).is_none()
                || asks(e)
                || (calc && recursive && !merged)
                || (zeros && divides(e))
            {
                return false;
            }
        }
        match d.kind {
            Kind::Agg(a) => {
                let number = matches!(d.cols[last], Ty::Int | Ty::Real);
                !recursive
                    && match a {
                        Agg::Count | Agg::Distinct => d.cols[last] == Ty::Int,
                        Agg::Sum => number,
                        Agg::Avg => d.cols[last] == Ty::Real,
                        Agg::Min | Agg::Max => d.cols[last] != Ty::Bool,
                    }
            }
            Kind::Plain => true,
            Kind::Min | Kind::Max => d.cols[last] != Ty::Bool && self.merge_ok(d, r),
        }
    }

    pub fn own(&self, l: &Lit, group: usize) -> bool {
        matches!(l, Lit::Is(a) if self.group(a.rel) == Some(group))
    }

    /// Going round a cycle must never improve a value, or it would go on for
    /// ever: `min` only adds what isn't negative, and `max` only takes away.
    fn merge_ok(&self, d: &Def, r: &Rule) -> bool {
        let Some((value, keys)) = r.head.split_last() else {
            return false;
        };
        let ty = *d.cols.last().unwrap();
        // Constants, and the column `g.w`, which is never negative.
        let wide = |v: usize| {
            r.body.iter().any(|l| {
                matches!(l, Lit::Is(a) if a.rel == Rel::Base(WIDE) && a.path.is_none()
                    && a.args[3] == Term::Var(v))
            })
        };
        let small = |e: &Expr| match e {
            Expr::Const(V::Int(i)) => *i >= 0,
            Expr::Const(V::Real(r)) => *r >= 0.0,
            Expr::Var(v) => wide(*v),
            _ => false,
        };
        let (mut merged, mut others) = (Vec::new(), Vec::new());
        for l in &r.body {
            match l {
                Lit::Is(a) if self.own(l, d.group) => {
                    let (last, keys) = a.args.split_last().unwrap();
                    let Term::Var(v) = last else { return false };
                    merged.push(*v);
                    others.extend(keys.iter().filter_map(var_of));
                }
                Lit::Is(a) | Lit::Not(a) => others.extend(a.args.iter().filter_map(var_of)),
                Lit::Let(v, e) => {
                    others.push(*v);
                    each_var(e, &mut |v| others.push(v));
                }
                Lit::Bump { to, from, .. } => others.extend([*to, *from]),
                Lit::Cmp(..) => {}
            }
        }
        if merged.is_empty() {
            return match value {
                // `L + 0.5`, for a real from an int.
                Expr::Calc(Arith::Add, a, b) => ty == Ty::Real && small(a) && small(b),
                Expr::Calc(..) => false,
                e => !matches!(ty, Ty::Int | Ty::Real) || small(e),
            };
        }
        keys.iter()
            .for_each(|e| each_var(e, &mut |v| others.push(v)));
        for l in &r.body {
            let Lit::Cmp(op, a, b) = l else { continue };
            let mut touches = false;
            each_var(a, &mut |v| touches |= merged.contains(&v));
            each_var(b, &mut |v| touches |= merged.contains(&v));
            let towards = match d.kind {
                Kind::Min => matches!(op, Op::Lt | Op::Le),
                _ => matches!(op, Op::Gt | Op::Ge),
            };
            let simple = matches!((a, b), (Expr::Var(_), Expr::Const(_)));
            if touches && !(towards && simple) {
                return false;
            }
        }
        let value_ok = match (&merged[..], value) {
            ([c], Expr::Var(v)) => c == v,
            ([c], Expr::Calc(op, a, b)) => {
                let right = if d.kind == Kind::Min {
                    Arith::Add
                } else {
                    Arith::Sub
                };
                *op == right && **a == Expr::Var(*c) && small(b)
            }
            ([c, d2], Expr::Calc(Arith::Add, a, b)) => {
                d.kind == Kind::Min && c != d2 && **a == Expr::Var(*c) && **b == Expr::Var(*d2)
            }
            _ => false,
        };
        value_ok && !merged.iter().any(|v| others.contains(v))
    }

    /// Kinds of a group must match, and a group is one definition or two.
    fn defs_ok(&self) -> bool {
        self.defs.iter().enumerate().all(|(i, d)| {
            let mates: Vec<&Def> = self.defs.iter().filter(|o| o.group == d.group).collect();
            let sorted = i == 0 || self.defs[i - 1].group <= d.group;
            sorted
                && mates.len() <= 2
                && (mates.len() == 1
                    || (!matches!(d.kind, Kind::Agg(_)) && mates.iter().all(|m| m.kind == d.kind)))
                && !d.cols.is_empty()
                && (!d.kind.merges() || d.cols.len() > 1)
                && !d.rules.is_empty()
                && (!matches!(d.kind, Kind::Agg(_)) || d.rules.len() == 1)
                && d.rules
                    .iter()
                    .enumerate()
                    .all(|(n, r)| self.rule_ok(i, r, n > 0))
        })
    }

    pub fn query_ok(&self, q: &Query) -> bool {
        let at = Place {
            group: usize::MAX,
            own: false,
            params: true,
        };
        !q.body.is_empty()
            && self.body_ok(&q.body, &BTreeSet::new(), at).is_some()
            && (q.limit.is_none() || !columns(&q.body).is_empty())
            && (q.offset.is_none() || !q.order.is_empty())
            && q.order.iter().enumerate().all(|(i, o)| {
                columns(&q.body).contains(&o.0) && q.order[..i].iter().all(|p| p.0 != o.0)
            })
            && q.as_of
                .is_none_or(|n| !matches!(n, AsOf::Tx(n) if !(0..=20).contains(&n)))
    }

    fn change_ok(&self, c: &Change) -> bool {
        let at = Place {
            group: usize::MAX,
            own: false,
            params: true,
        };
        match c {
            Change::Fact(r, row) => row_ok(*r, row),
            Change::Delete(a, body) => {
                let vars = a.args.iter().filter_map(var_of).collect();
                matches!(a.rel, Rel::Base(_))
                    && a.path.is_none()
                    && self.atom_ok(a, at, true)
                    && self.body_ok(body, &vars, at).is_some()
            }
            Change::Update(r, terms, body) => {
                let b = &BASE[*r];
                if b.key == 0 || terms.len() != b.cols.len() {
                    return false;
                }
                let (key, set) = terms.split_at(b.key);
                let vars: BTreeSet<usize> = key.iter().filter_map(var_of).collect();
                let Some(vars) = self.body_ok(body, &vars, at) else {
                    return false;
                };
                let all = Atom {
                    rel: Rel::Base(*r),
                    path: None,
                    args: terms.clone(),
                    named: true,
                };
                let known = |t: &Term| var_of(t).is_none_or(|v| vars.contains(&v));
                self.atom_ok(&all, at, true)
                    && !key.contains(&Term::Any)
                    && set.iter().any(|t| *t != Term::Any)
                    && set.iter().all(known)
            }
        }
    }

    fn step_ok(&self, s: &Step) -> bool {
        match s {
            Step::Run {
                decl,
                changes,
                queries,
                ..
            } => {
                let decl_ok = match decl {
                    None => true,
                    Some(Decl::Frozen(r, _)) => *r < BASE.len(),
                    Some(Decl::Store(r, path)) => match (r, path) {
                        (Rel::Def(i), _) if *i >= self.defs.len() => false,
                        (Rel::Base(_), None) => false,
                        (_, None) => true,
                        (r, Some(_)) => self.ends(*r) == Some((0, 1)),
                    },
                    Some(Decl::Rule(d, r)) => {
                        *d < self.defs.len()
                            && !matches!(self.defs[*d].kind, Kind::Agg(_))
                            && self.rule_ok(*d, r, false)
                    }
                    Some(Decl::Again(d)) => *d < self.defs.len(),
                };
                decl_ok
                    && changes.iter().all(|c| self.change_ok(c))
                    && queries.iter().all(|q| self.query_ok(q))
            }
            Step::Insert(r, rows) => rows.iter().all(|row| row_ok(*r, row)),
            Step::Drop(d) => *d < self.defs.len(),
            Step::Reopen | Step::Analyze => true,
            Step::Tx(steps, end) => steps.iter().all(|s| {
                let fits = match s {
                    Step::Tx(_, inner) => *end != End::WhatIf && *inner == End::WhatIf,
                    s => *s != Step::Reopen,
                };
                fits && self.step_ok(s)
            }),
        }
    }

    fn bodies(&self) -> Vec<&[Lit]> {
        let rules = self.defs.iter().flat_map(|d| &d.rules);
        let mut out: Vec<&[Lit]> = rules.map(|r| &r.body[..]).collect();
        for s in self.steps.iter().flat_map(Step::all) {
            let Step::Run {
                decl,
                changes,
                queries,
                ..
            } = s
            else {
                continue;
            };
            if let Some(Decl::Rule(_, r)) = decl {
                out.push(&r.body);
            }
            out.extend(queries.iter().map(|q| &q.body[..]));
            out.extend(changes.iter().filter_map(|c| match c {
                Change::Fact(..) => None,
                Change::Delete(_, b) | Change::Update(_, _, b) => Some(&b[..]),
            }));
        }
        out
    }

    /// Whether a condition may overflow for a row that another one leaves out.
    /// The database picks the order, so it may refuse then.
    pub fn may_overflow_early(&self) -> bool {
        let calc = |e: &Expr| matches!(e, Expr::Calc(..));
        let one = |l: &Lit| match l {
            Lit::Let(_, e) => calc(e),
            Lit::Cmp(_, a, b) => calc(a) || calc(b),
            _ => false,
        };
        // The micros of any time are large: as many seconds are too long ago for a time.
        let large = || self.big || format!("{:?}{:?}", self.defs, self.steps).contains("Micros");
        self.bodies().iter().any(|b| b.iter().any(one)) && large()
    }

    /// Whether anything combines an int with a real, which is not exact for
    /// large ones, or counts up to a limit, which takes too long from there.
    fn mixes(&self) -> bool {
        let one = |e: &Expr| {
            let mut found = false;
            each_calc(e, &mut |a, b| found |= expr_ty(a) != expr_ty(b));
            found
        };
        let lits = |b: &[Lit]| {
            b.iter().any(|l| match l {
                Lit::Bump { .. } => true,
                Lit::Let(_, e) => one(e),
                Lit::Cmp(_, a, b) => one(a) || one(b) || expr_ty(a) != expr_ty(b),
                _ => false,
            })
        };
        let rule = |r: &Rule| r.head.iter().any(one) || lits(&r.body);
        let step = |s: &Step| match s {
            Step::Run {
                decl,
                changes,
                queries,
                ..
            } => {
                matches!(decl, Some(Decl::Rule(_, r)) if rule(r))
                    || queries.iter().any(|q| lits(&q.body))
                    || changes.iter().any(|c| match c {
                        Change::Fact(..) => false,
                        Change::Delete(_, b) | Change::Update(_, _, b) => lits(b),
                    })
            }
            _ => false,
        };
        self.defs.iter().flat_map(|d| &d.rules).any(rule)
            || self.steps.iter().flat_map(Step::all).any(step)
    }

    /// Whether anything adds up averages. Our other reals are halves, which have the same
    /// sum in any order, but a third is rounded.
    fn adds_rough(&self) -> bool {
        let steps = self.steps.iter().flat_map(Step::all);
        let more = steps.filter_map(|s| match s {
            Step::Run {
                decl: Some(Decl::Rule(d, r)),
                ..
            } => Some((*d, r)),
            _ => None,
        });
        let own = self.defs.iter().enumerate();
        let rules: Vec<(usize, &Rule)> = own
            .flat_map(|(i, d)| d.rules.iter().map(move |r| (i, r)))
            .chain(more)
            .collect();
        let mut rough: BTreeSet<usize> = BTreeSet::new();
        let reads = |r: &Rule, rough: &BTreeSet<usize>| {
            let one = |l: &Lit| matches!(l, Lit::Is(a) if matches!(a.rel, Rel::Def(d) if rough.contains(&d)));
            r.body.iter().any(one)
        };
        let real = |d: usize| self.defs[d].cols.contains(&Ty::Real);
        loop {
            let before = rough.len();
            for (d, r) in rules.iter().filter(|(d, _)| *d < self.defs.len()) {
                if real(*d) && (self.defs[*d].kind == Kind::Agg(Agg::Avg) || reads(r, &rough)) {
                    rough.insert(*d);
                }
            }
            if rough.len() == before {
                break;
            }
        }
        rules.iter().any(|(d, r)| {
            let adds = self.defs.get(*d).is_some_and(|d| {
                matches!(d.kind, Kind::Agg(Agg::Sum | Agg::Avg)) || d.kind.merges()
            });
            adds && real(*d) && reads(r, &rough)
        })
    }

    /// Whether the engine should accept every part of this, except where the
    /// reference says that it won't.
    pub fn valid(&self) -> bool {
        self.old.iter().zip(&OLD).all(|(n, o)| *n <= o.len())
            && !(self.big && self.mixes())
            && !self.adds_rough()
            && self.defs_ok()
            && self.facts.iter().all(|(r, row)| row_ok(*r, row))
            && self.steps.iter().all(|s| self.step_ok(s))
    }
}

pub fn var_of(t: &Term) -> Option<usize> {
    match t {
        Term::Var(v) => Some(*v),
        _ => None,
    }
}

fn row_ok(r: usize, row: &[V]) -> bool {
    let cols = BASE[r].cols;
    row.len() == cols.len()
        && row.iter().zip(cols).all(|(v, c)| match v.ty() {
            None => c.2,
            Some(t) => t == c.1,
        })
        // `merge_ok` relies on this.
        && (r != WIDE || row[3] >= V::Int(0))
}

// -------------------------------------------------------------------- as text

/// A program being written, with the values of its parameters.
#[derive(Default)]
pub struct Text {
    pub src: String,
    pub params: Vec<(String, Value)>,
    pub times: Vec<String>,
}

/// Where a column says which type it is.
pub fn plain_text(v: &V) -> String {
    match v {
        V::Date(n) => format!("\"{}\"", date_text(*n)),
        V::Time(n) => format!("\"{}\"", time_text(*n, ' ', 3)),
        V::Uuid(n) => format!("\"{}\"", uuid_text(*n)),
        v => const_text(v),
    }
}

pub fn const_text(v: &V) -> String {
    match v {
        V::Date(n) => format!("date(\"{}\")", date_text(*n)),
        V::Time(n) => format!("time(\"{}Z\")", time_text(*n, 'T', 6)),
        V::Uuid(n) => format!("uuid(\"{}\")", uuid_text(*n)),
        V::Bytes(b) => format!("bytes(\"{}\")", hex(b)),
        V::Null => "null".into(),
        V::Bool(b) => b.to_string(),
        V::Int(i) => i.to_string(),
        V::Wide(i) => unreachable!("{i} in a program"),
        V::Real(r) => format!("{r:?}"),
        V::Text(s) => {
            let word = s.starts_with(|c: char| c.is_ascii_lowercase())
                && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !["not", "null", "true", "false"].contains(&&**s);
            if word {
                return s.clone();
            }
            let mut out = String::from("\"");
            for c in s.chars() {
                match c {
                    '"' | '\\' => out.extend(['\\', c]),
                    '\n' => out += "\\n",
                    c => out.push(c),
                }
            }
            out + "\""
        }
    }
}

impl Case {
    pub fn name(&self, r: Rel) -> String {
        match r {
            Rel::Base(i) => BASE[i].name.to_string(),
            Rel::Def(i) => format!("d{i}"),
        }
    }

    pub fn decl(&self, base: usize, frozen: bool) -> String {
        let decl = match self.old[base] {
            0 => BASE[base].decl,
            n => OLD[base][n - 1].1,
        };
        format!("{decl}{}", if frozen { " frozen" } else { "" })
    }

    /// The declarations of all relations that need one.
    pub fn declarations(&self) -> String {
        let mut out: Vec<String> = (0..BASE.len()).map(|i| self.decl(i, false)).collect();
        for (i, d) in self.defs.iter().enumerate() {
            let how = match d.kind {
                Kind::Min => "min",
                Kind::Max => "max",
                _ => continue,
            };
            let name = |t: &Ty| match t {
                Ty::Int => "int",
                Ty::Text => "text",
                Ty::Real => "real",
                Ty::Bool => "bool",
                Ty::Date => "date",
                Ty::Time => "time",
                Ty::Uuid => "uuid",
                Ty::Bytes => "bytes",
            };
            let cols: Vec<String> = d
                .cols
                .iter()
                .enumerate()
                .map(|(n, t)| format!("c{n}: {}", name(t)))
                .collect();
            let last = d.cols.len() - 1;
            let key: Vec<String> = (0..last).map(|n| format!("c{n}")).collect();
            out.push(format!(
                ".rel d{i}({}) key {} merge {how}(c{last})",
                cols.join(", "),
                key.join(", ")
            ));
        }
        out.join("\n") + "\n"
    }
}

impl Text {
    pub fn push(&mut self, s: &str) {
        self.src += s;
    }

    fn param(&mut self, v: &V) -> String {
        let name = format!("p{}", self.params.len());
        self.params.push((name.clone(), v.value()));
        format!("${name}")
    }

    fn term(&mut self, t: &Term) -> String {
        match t {
            Term::Any => "_".into(),
            Term::Null => "null".into(),
            Term::Var(v) => VARS[*v].0.into(),
            Term::Const(v) => plain_text(v),
            Term::Param(v) => self.param(v),
        }
    }

    fn expr(&mut self, e: &Expr) -> String {
        match e {
            Expr::Var(v) => VARS[*v].0.into(),
            Expr::Const(v) => const_text(v),
            Expr::Param(v) => self.param(v),
            Expr::Call(f, a, b) => {
                let (a, b) = (self.expr(a), self.expr(b));
                format!("{}({a}, {b})", f.name())
            }
            Expr::Part(p, a) => format!("{}({})", p.name(), self.expr(a)),
            Expr::Calc(op, a, b) => {
                let mut part = |e: &Expr| match e {
                    Expr::Calc(..) => format!("({})", self.expr(e)),
                    e => self.expr(e),
                };
                let (a, b) = (part(a), part(b));
                let op = match op {
                    Arith::Add => "+",
                    Arith::Sub => "-",
                    Arith::Mul => "*",
                    Arith::Div => "/",
                };
                format!("{a} {op} {b}")
            }
        }
    }

    pub fn atom(&mut self, c: &Case, a: &Atom) -> String {
        let mut cols: Vec<&str> = match a.rel {
            Rel::Base(i) => BASE[i].cols.iter().map(|c| c.0).collect(),
            Rel::Def(_) => Vec::new(),
        };
        if let (Some((_, back)), Some((x, y)), true) = (a.path, c.ends(a.rel), a.named) {
            cols = if back {
                vec![cols[y], cols[x]]
            } else {
                vec![cols[x], cols[y]]
            };
        }
        let keep = a.args.iter().any(|t| *t != Term::Any) && a.path.is_none();
        let mut args = Vec::new();
        for (i, t) in a.args.iter().enumerate() {
            match (a.named, t) {
                (false, t) => args.push(self.term(t)),
                (true, Term::Any) if keep => {}
                (true, t) => args.push(format!("{}: {}", cols[i], self.term(t))),
            }
        }
        let sign = a.path.map_or("", |p| p.0.sign());
        format!("{}{sign}({})", c.name(a.rel), args.join(", "))
    }

    pub fn body(&mut self, c: &Case, body: &[Lit]) -> String {
        let out: Vec<String> = body
            .iter()
            .map(|l| match l {
                Lit::Is(a) => self.atom(c, a),
                Lit::Not(a) => format!("not {}", self.atom(c, a)),
                Lit::Cmp(Op::Eq, a @ Expr::Call(..), Expr::Const(V::Bool(yes))) => {
                    format!("{}{}", if *yes { "" } else { "not " }, self.expr(a))
                }
                Lit::Cmp(op, a, b) => {
                    let op = match op {
                        Op::Eq => "=",
                        Op::Ne => "!=",
                        Op::Lt => "<",
                        Op::Le => "<=",
                        Op::Gt => ">",
                        Op::Ge => ">=",
                    };
                    format!("{} {op} {}", self.expr(a), self.expr(b))
                }
                Lit::Let(v, e) => format!("{} = {}", VARS[*v].0, self.expr(e)),
                Lit::Bump {
                    to,
                    from,
                    by,
                    limit,
                } => {
                    let (to, from) = (VARS[*to].0, VARS[*from].0);
                    let op = if *by > 0 { "<" } else { ">" };
                    let sign = if *by > 0 { "+" } else { "-" };
                    format!("{to} = {from} {sign} {}, {to} {op} {limit}", by.abs())
                }
            })
            .collect();
        out.join(", ")
    }

    pub fn rule(&mut self, c: &Case, def: usize, r: &Rule) {
        let last = r.head.len() - 1;
        let mut head = Vec::new();
        for (i, e) in r.head.iter().enumerate() {
            let e = self.expr(e);
            head.push(match c.defs[def].kind {
                Kind::Agg(a) if i == last => match a {
                    Agg::Sum => format!("sum({e})"),
                    Agg::Avg => format!("avg({e})"),
                    Agg::Count => "count()".into(),
                    Agg::Distinct => format!("count({e})"),
                    Agg::Min => format!("min({e})"),
                    Agg::Max => format!("max({e})"),
                },
                _ => e,
            });
        }
        let body = self.body(c, &r.body);
        self.src += &format!("d{def}({}) :- {body}.\n", head.join(", "));
    }

    fn change(&mut self, c: &Case, ch: &Change) {
        let (head, body) = match ch {
            Change::Fact(r, row) => {
                let row: Vec<String> = row.iter().map(plain_text).collect();
                self.src += &format!("{}({}).\n", BASE[*r].name, row.join(", "));
                return;
            }
            Change::Delete(a, body) => (format!("-{}", self.atom(c, a)), self.body(c, body)),
            Change::Update(r, terms, body) => {
                let (key, new) = terms.split_at(BASE[*r].key);
                let row_is = |l: &Lit| match l {
                    Lit::Is(a) => {
                        a.rel == Rel::Base(*r) && a.path.is_none() && a.args[..key.len()] == *key
                    }
                    _ => false,
                };
                // `:=` minds if there is no such row, and ours is only to do so if it is about a
                // single one. So the others have it as a condition.
                let sure = match body.is_empty() {
                    true => key.iter().all(|t| !matches!(t, Term::Var(_))),
                    false => body.iter().any(row_is) && self.src.len().is_multiple_of(2),
                };
                let there = Atom {
                    rel: Rel::Base(*r),
                    path: None,
                    args: (key.iter().cloned())
                        .chain(new.iter().map(|_| Term::Any))
                        .collect(),
                    named: true,
                };
                let mut all = Vec::new();
                if !sure {
                    all.push(self.atom(c, &there));
                }
                if !body.is_empty() {
                    all.push(self.body(c, body));
                }
                let key: Vec<String> = key.iter().map(|t| self.term(t)).collect();
                let row = format!("{}[{}]", BASE[*r].name, key.join(", "));
                let cols = BASE[*r].cols[key.len()..].iter().zip(new);
                let cols = cols.filter(|(_, t)| **t != Term::Any);
                let cols = cols.map(|(c, t)| format!("{row}.{} := {}", c.0, self.term(t)));
                let cols: Vec<String> = cols.collect();
                (cols.join(", "), all.join(", "))
            }
        };
        self.src += &head;
        if !body.is_empty() {
            self.src += &format!(" :- {body}");
        }
        self.src += ".\n";
    }

    pub fn query(&mut self, c: &Case, q: &Query) {
        let body = self.body(c, &q.body);
        self.src += &format!("?- {body}");
        let limit = |t: &mut Self| {
            for (word, n) in [("limit", q.limit), ("offset", q.offset)] {
                let Some(n) = n else { continue };
                let n = match n % 2 {
                    0 => n.to_string(),
                    _ => t.param(&V::int(n as i128)),
                };
                t.src += &format!(" {word} {n}");
            }
        };
        // They may come in any order.
        if q.order.len() == 1 {
            limit(self);
        }
        if !q.order.is_empty() {
            let one = |(v, down): &(usize, bool)| {
                format!("{}{}", VARS[*v].0, if *down { " desc" } else { "" })
            };
            let all: Vec<String> = q.order.iter().map(one).collect();
            self.src += &format!(" order by {}", all.join(", "));
        }
        if q.order.len() != 1 {
            limit(self);
        }
        if let Some(n) = q.as_of {
            self.src += &format!(" as of {}", n.text(&self.times));
        }
        self.src += ".\n";
    }

    pub fn run(
        &mut self,
        c: &Case,
        decl: Option<&Decl>,
        changes: &[Change],
        queries: &[Query],
        fail: bool,
    ) {
        match decl {
            None => {}
            Some(Decl::Frozen(r, on)) => self.src += &(c.decl(*r, *on) + "\n"),
            Some(Decl::Store(r, path)) => {
                let sign = path.map_or("", Steps::sign);
                self.src += &format!(".store {}{sign}\n", c.name(*r));
            }
            Some(Decl::Rule(d, r)) => self.rule(c, *d, r),
            Some(Decl::Again(d)) => {
                for r in &c.defs[*d].rules {
                    self.rule(c, *d, r);
                }
            }
        }
        changes.iter().for_each(|ch| self.change(c, ch));
        queries.iter().for_each(|q| self.query(c, q));
        if fail {
            self.src += "?- nosuch(X).\n";
        }
    }
}

impl Text {
    fn step(&mut self, c: &Case, s: &Step) {
        match s {
            Step::Run {
                decl,
                changes,
                queries,
                fail,
            } => {
                self.src += "% run\n";
                self.run(c, decl.as_ref(), changes, queries, *fail);
            }
            Step::Insert(r, rows) => {
                self.src += &format!("% insert into {}: {rows:?}\n", BASE[*r].name);
            }
            Step::Drop(d) => self.src += &format!("% drop the rules of d{d}\n"),
            Step::Reopen => self.src += "% open it again\n",
            Step::Analyze => self.src += "% analyze\n",
            Step::Tx(steps, end) => {
                self.src += "% begin\n";
                steps.iter().for_each(|s| self.step(c, s));
                self.src += &format!("% end: {end:?}\n");
            }
        }
    }
}

/// As a script, for reading.
impl fmt::Debug for Case {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let mut t = Text {
            times: (0..20)
                .map(|n| format!("<{}: time of transaction>", n + 1))
                .collect(),
            ..Text::default()
        };
        for (r, row) in &self.facts {
            t.change(self, &Change::Fact(*r, row.clone()));
        }
        for (i, d) in self.defs.iter().enumerate() {
            d.rules.iter().for_each(|r| t.rule(self, i, r));
        }
        for (n, s) in self.steps.iter().enumerate() {
            t.src += &format!("% step {n}\n");
            t.step(self, s);
        }
        writeln!(f)?;
        if self.big {
            writeln!(f, "% with large ints")?;
        }
        if self.watch {
            writeln!(f, "% watched")?;
        }
        if self.prepared {
            writeln!(f, "% prepared")?;
        }
        for (r, n) in self.old.iter().enumerate().filter(|o| *o.1 > 0) {
            writeln!(f, "% there before: {}", OLD[r][n - 1].0)?;
        }
        write!(f, "{}{}", self.declarations(), t.src)?;
        if !t.params.is_empty() {
            write!(f, "% parameters: {:?}", t.params)?;
        }
        Ok(())
    }
}
