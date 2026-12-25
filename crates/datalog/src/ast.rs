// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! The syntax tree. The parser produces it, but nothing else depends on the
//! text: another front end can build these values directly.

use std::collections::BTreeSet;
use std::fmt;

use sql_traits::conn::SqlValue;

use crate::error::{Pos, Result};
use crate::types;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
    Bool(bool),
    /// Days since 1970-01-01, for the years 1 to 9999. See [`Value::date`].
    Date(i64),
    /// Microseconds since the start of 1970 in UTC, for the same years. See
    /// [`Value::time`].
    Time(i64),
    Uuid([u8; 16]),
    Bytes(Vec<u8>),
}

impl Value {
    pub(crate) fn to_sql(&self) -> SqlValue {
        match self {
            Value::Null => SqlValue::Null,
            Value::Int(i) | Value::Date(i) | Value::Time(i) => SqlValue::Integer(*i),
            Value::Real(r) => SqlValue::Real(*r),
            Value::Text(s) => SqlValue::Text(s.clone()),
            Value::Bool(b) => SqlValue::Integer(i64::from(*b)),
            Value::Uuid(b) => SqlValue::Blob(b.to_vec()),
            Value::Bytes(b) => SqlValue::Blob(b.clone()),
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Value::Null => f.write_str("null"),
            Value::Int(i) => write!(f, "{i}"),
            Value::Real(r) => write!(f, "{r:?}"),
            Value::Text(s) => f.write_str(s),
            Value::Bool(b) => write!(f, "{b}"),
            Value::Date(n) => f.write_str(&types::show_date(*n)),
            Value::Time(n) => f.write_str(&types::show_time(*n)),
            Value::Uuid(b) => f.write_str(&types::show_uuid(b)),
            Value::Bytes(b) => f.write_str(&types::show_hex(b)),
        }
    }
}

impl From<i64> for Value {
    fn from(v: i64) -> Value {
        Value::Int(v)
    }
}

impl From<f64> for Value {
    fn from(v: f64) -> Value {
        Value::Real(v)
    }
}

impl From<bool> for Value {
    fn from(v: bool) -> Value {
        Value::Bool(v)
    }
}

impl From<Vec<u8>> for Value {
    fn from(v: Vec<u8>) -> Value {
        Value::Bytes(v)
    }
}

impl From<&str> for Value {
    fn from(v: &str) -> Value {
        Value::Text(v.to_string())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Term {
    Var(String),
    /// `_`
    Any,
    Const(Value),
    /// `$name`
    Param(String),
    /// Only in comparisons and rule heads.
    Calc(Arith, Box<Term>, Box<Term>),
    /// `distance(A, B)` and the like. In the same places.
    Call(Func, Vec<Term>),
    /// `emp[7]`: the row of `emp` with that key, or with those values in the columns of a
    /// `unique`, if they are named. `things.rs` replaces this and the next one.
    At(Box<Atom>),
    /// `E.pay`, or `P.base[S]`: a column of a row, or a property that rules give.
    Dot(Box<Term>, Box<Atom>),
    /// `count(Q | …)`. In the same places as a calculation. `things.rs` replaces this, too.
    Of(Box<Group>),
}

/// `count(Q | dominates(P, Q))`, or `count(P) per V` for the conditions beside it.
#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub agg: Agg,
    /// All of these together say what counts once. The first is what `sum` and such take.
    pub what: Vec<Term>,
    pub inside: Vec<Literal>,
    pub per: Vec<String>,
    /// The names that the conditions around it have as well, once `things.rs` has been there.
    pub shared: BTreeSet<String>,
    pub pos: Pos,
}

/// `… top 3 by P.speed per T`: ties are all there.
#[derive(Clone, Debug, PartialEq)]
pub struct Top {
    pub inside: Vec<Literal>,
    pub n: u32,
    pub by: Term,
    pub per: Vec<String>,
    pub pos: Pos,
}

/// A function of two texts, or of a date or time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Func {
    StartsWith,
    EndsWith,
    Contains,
    /// The number of characters to change to get from one to the other.
    Distance,
    /// The day of a time.
    Date,
    /// Of a date or a time, like the next two.
    Year,
    Month,
    Day,
    /// Microseconds since the start of 1970.
    Micros,
}

impl Func {
    pub(crate) const ALL: [Func; 9] = [
        Func::StartsWith,
        Func::EndsWith,
        Func::Contains,
        Func::Distance,
        Func::Date,
        Func::Year,
        Func::Month,
        Func::Day,
        Func::Micros,
    ];

    /// How many values it takes.
    pub(crate) fn takes(self) -> usize {
        match self {
            Func::StartsWith | Func::EndsWith | Func::Contains | Func::Distance => 2,
            _ => 1,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Func::StartsWith => "starts_with",
            Func::EndsWith => "ends_with",
            Func::Contains => "contains",
            Func::Distance => "distance",
            Func::Date => "date",
            Func::Year => "year",
            Func::Month => "month",
            Func::Day => "day",
            Func::Micros => "micros",
        }
    }

    pub(crate) fn named(name: &str) -> Option<Func> {
        Func::ALL.into_iter().find(|f| f.name() == name)
    }

    /// `LIKE` would ignore case, and give `%` and `_` a meaning.
    /// `check` leaves only dates to the functions of either.
    pub(crate) fn sql(self, args: &[String]) -> String {
        let (Some(a), Some(b)) = (args.first(), args.last()) else {
            return "NULL".into();
        };
        let part = |p: &str| format!("CAST(strftime('%{p}', {a} * 86400, 'unixepoch') AS INTEGER)");
        match self {
            Func::StartsWith => format!("(substr({a}, 1, length({b})) = {b})"),
            Func::EndsWith => {
                format!("(substr({a}, length({a}) - length({b}) + 1) = {b})")
            }
            Func::Contains => format!("(instr({a}, {b}) > 0)"),
            Func::Distance => format!("edit_distance({a}, {b})"),
            Func::Date => {
                let day = types::DAY;
                format!("(({a} - ({a} % {day} + {day}) % {day}) / {day})")
            }
            Func::Year => part("Y"),
            Func::Month => part("m"),
            Func::Day => part("d"),
            Func::Micros => a.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arith {
    Add,
    Sub,
    Mul,
    /// Between two ints, the fraction is dropped.
    Div,
}

impl Arith {
    pub(crate) fn sql(self) -> &'static str {
        match self {
            Arith::Add => "+",
            Arith::Sub => "-",
            Arith::Mul => "*",
            Arith::Div => "/",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Arg {
    /// Set when columns are given by name. All of an atom's arguments are
    /// named, or none are.
    pub column: Option<String>,
    /// `sum(…)` and the like, only in a rule's head.
    pub agg: Option<Agg>,
    pub term: Term,
    pub pos: Pos,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Agg {
    Sum,
    /// Of every way the body matches, as for `sum`. Always a real.
    Avg,
    /// `count()`: the number of matches.
    Count,
    /// `count(X)`: the number of different values.
    Distinct,
    Min,
    Max,
    /// The third largest, counting equal ones: what a row needs to be in the `top 3`. Only we
    /// write this.
    Nth(u32),
}

impl Agg {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Agg::Sum => "sum",
            Agg::Avg => "avg",
            Agg::Count | Agg::Distinct => "count",
            Agg::Min => "min",
            Agg::Max => "max",
            Agg::Nth(_) => "top",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Atom {
    pub name: String,
    /// `name+(…)` or `name*(…)`, only in a body.
    pub path: Option<Path>,
    pub args: Vec<Arg>,
    pub pos: Pos,
}

/// How many steps to take along a relation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Path {
    /// One or more.
    Plus,
    /// Any number, or none.
    Star,
}

impl Path {
    pub(crate) fn sign(self) -> &'static str {
        match self {
            Path::Plus => "+",
            Path::Star => "*",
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

impl Op {
    pub(crate) fn sql(self) -> &'static str {
        match self {
            Op::Eq => "=",
            Op::Ne => "<>",
            Op::Lt => "<",
            Op::Le => "<=",
            Op::Gt => ">",
            Op::Ge => ">=",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Literal {
    Is(Atom),
    Not(Atom),
    /// `A <= B <= C` is two of these.
    Compare(Op, Term, Term, Pos),
    /// `not (…)`: these have no match together.
    Without(Vec<Literal>, Pos),
    /// `(… or …)`, with the conditions of each side.
    Or(Vec<Vec<Literal>>, Pos),
    /// `E: emp`. `things.rs` replaces this and the next one.
    Kind(Term, String, Pos),
    /// `emp[7]`: there is one. At the end of a question, also `E.pay` and `E`: show it.
    There(Term, Pos),
    /// The name has the value of `count(… | …)`. With `per`, these names get one here, too.
    Group(String, Box<Group>),
    /// All conditions of a list, which stop at the first few.
    Top(Box<Top>),
}

impl Term {
    /// Each name in it, also inside of counts.
    pub(crate) fn each_name(&mut self, f: &mut dyn FnMut(&mut String)) {
        match self {
            Term::Var(v) => f(v),
            Term::Calc(_, a, b) => {
                a.each_name(f);
                b.each_name(f);
            }
            Term::Call(_, args) => args.iter_mut().for_each(|t| t.each_name(f)),
            Term::At(of) => of.args.iter_mut().for_each(|a| a.term.each_name(f)),
            Term::Dot(of, what) => {
                of.each_name(f);
                what.args.iter_mut().for_each(|a| a.term.each_name(f));
            }
            Term::Of(g) => g.each_name(f),
            Term::Any | Term::Const(_) | Term::Param(_) => {}
        }
    }
}

impl Group {
    fn each_name(&mut self, f: &mut dyn FnMut(&mut String)) {
        self.inside.iter_mut().for_each(|l| l.each_name(f));
        self.what.iter_mut().for_each(|t| t.each_name(f));
        self.per.iter_mut().for_each(f);
    }
}

impl Literal {
    pub(crate) fn each_name(&mut self, f: &mut dyn FnMut(&mut String)) {
        match self {
            Literal::Is(a) | Literal::Not(a) => {
                a.args.iter_mut().for_each(|a| a.term.each_name(f));
            }
            Literal::Compare(_, a, b, _) => {
                a.each_name(f);
                b.each_name(f);
            }
            Literal::Kind(t, ..) | Literal::There(t, _) => t.each_name(f),
            Literal::Without(inside, _) => inside.iter_mut().for_each(|l| l.each_name(f)),
            Literal::Or(sides, _) => sides.iter_mut().flatten().for_each(|l| l.each_name(f)),
            Literal::Group(n, g) => {
                f(n);
                g.each_name(f);
            }
            Literal::Top(t) => {
                t.inside.iter_mut().for_each(|l| l.each_name(f));
                t.by.each_name(f);
                t.per.iter_mut().for_each(f);
            }
        }
    }

    /// Each relation in it, also inside of brackets.
    pub(crate) fn atoms(&self) -> Vec<&Atom> {
        match self {
            Literal::Is(a) | Literal::Not(a) => vec![a],
            Literal::Compare(..) | Literal::Kind(..) | Literal::There(..) => vec![],
            Literal::Without(inside, _) => inside.iter().flat_map(Literal::atoms).collect(),
            Literal::Or(sides, _) => sides.iter().flatten().flat_map(Literal::atoms).collect(),
            Literal::Group(_, g) => g.inside.iter().flat_map(Literal::atoms).collect(),
            Literal::Top(t) => t.inside.iter().flat_map(Literal::atoms).collect(),
        }
    }

    pub(crate) fn each_atom(&mut self, f: &mut dyn FnMut(&mut Atom) -> Result<()>) -> Result<()> {
        match self {
            Literal::Is(a) | Literal::Not(a) => f(a),
            Literal::Compare(..) | Literal::Kind(..) | Literal::There(..) => Ok(()),
            Literal::Without(inside, _) => inside.iter_mut().try_for_each(|l| l.each_atom(f)),
            Literal::Or(sides, _) => {
                let mut all = sides.iter_mut().flatten();
                all.try_for_each(|l| l.each_atom(f))
            }
            Literal::Group(_, g) => g.inside.iter_mut().try_for_each(|l| l.each_atom(f)),
            Literal::Top(t) => t.inside.iter_mut().try_for_each(|l| l.each_atom(f)),
        }
    }

    /// As if it stood nowhere.
    pub(crate) fn forget_places(&mut self) {
        match self {
            Literal::Is(a) | Literal::Not(a) => {
                a.pos = Pos::default();
                a.args.iter_mut().for_each(|a| a.pos = Pos::default());
            }
            Literal::Compare(.., pos) | Literal::Kind(.., pos) | Literal::There(_, pos) => {
                *pos = Pos::default();
            }
            Literal::Without(inside, pos) => {
                *pos = Pos::default();
                inside.iter_mut().for_each(Literal::forget_places);
            }
            Literal::Or(sides, pos) => {
                *pos = Pos::default();
                sides.iter_mut().flatten().for_each(Literal::forget_places);
            }
            Literal::Group(_, g) => {
                g.pos = Pos::default();
                g.inside.iter_mut().for_each(Literal::forget_places);
            }
            Literal::Top(t) => {
                t.pos = Pos::default();
                t.inside.iter_mut().for_each(Literal::forget_places);
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Column {
    pub name: String,
    /// The column's name in an existing table, where that differs.
    pub sql: Option<String>,
    /// `int`, `real`, `text`, `bool`, `date`, `time`, `uuid`, `bytes`, or a
    /// relation whose key this refers to.
    pub ty: String,
    pub nullable: bool,
    /// How an existing table writes the values, after `as`.
    pub form: Option<String>,
    pub pos: Pos,
}

/// How to get from a relation's old columns to its new ones.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shape {
    /// New names, each with the old one.
    pub was: Vec<(String, String)>,
    /// What to put where there is no value yet.
    pub fill: Vec<(String, Value)>,
    /// What the ints in a column meant that becomes a time, after `as`.
    pub forms: Vec<(String, String)>,
    /// Old columns to leave out, and `history` for the past.
    pub drop: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Relation {
    pub name: String,
    pub columns: Vec<Column>,
    pub key: Vec<String>,
    /// `merge min(col)`: rules compute this relation, and only the smallest
    /// (or largest) `col` for each key is kept.
    pub merge: Option<(Merge, String)>,
    /// The existing table to use.
    pub table: Option<String>,
    /// Columns that `match` can look into.
    pub search: Vec<String>,
    /// Whether earlier states can be queried.
    pub history: bool,
    /// Its rows can't change after the first load.
    pub frozen: bool,
    /// `unique a, b`: no two rows have the same values in all of these.
    pub unique: Vec<Vec<String>>,
    /// `{ … }`: what holds for each row.
    pub checks: Vec<RowCheck>,
    /// Whether what its columns refer to has to be there, if `checked` or `unchecked` says so.
    /// See [`Relation::is_checked`].
    pub checked: Option<bool>,
    pub pos: Pos,
}

impl Relation {
    /// Whether what its columns refer to has to be there. By itself, that is so unless it uses
    /// an existing table.
    pub fn is_checked(&self) -> bool {
        self.checked.unwrap_or(self.table.is_none())
    }
}

/// Conditions on the columns of one row, which stand there as [`Term::Var`]. `pay is null` is
/// a comparison with null.
#[derive(Clone, Debug)]
pub struct RowCheck {
    pub all: Vec<Literal>,
    /// As it was written, with the braces.
    pub text: String,
    pub pos: Pos,
}

impl PartialEq for RowCheck {
    fn eq(&self, other: &RowCheck) -> bool {
        self.all == other.all
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Merge {
    Min,
    Max,
}

impl Merge {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Merge::Min => "min",
            Merge::Max => "max",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    pub head: Atom,
    pub body: Vec<Literal>,
    /// `P.speed = V :- …`: the last column has one value for each choice of the others.
    pub property: bool,
}

/// What a query says after its conditions.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ask {
    /// `order by`: the columns to sort by, the first one first.
    pub order: Vec<Sort>,
    /// `limit`: how many rows to give.
    pub limit: Option<Term>,
    /// `offset`: how many of the first rows to leave out. Needs an order.
    pub offset: Option<Term>,
    /// `as of`: the transaction or time to look at, if not now.
    pub at: Option<Term>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Sort {
    pub column: String,
    /// The largest first.
    pub down: bool,
    pub pos: Pos,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Statement {
    Relation(Relation),
    /// `.change`: what a relation is to look like from now on.
    Reshape(Relation, Shape),
    Fact(Atom),
    Rule(Rule),
    /// `.store name`, `.store name+`: keep the rows that its rules give.
    Store(String, Option<Path>, Pos),
    Query(Vec<Literal>, Ask, Pos),
    /// A headless rule. Its body must have no solutions at commit.
    Deny(Vec<Literal>, Pos),
    /// `- :- body.`: remove the constraint with that body.
    Allow(Vec<Literal>, Pos),
    /// Remove the rows that match the atom, where the body holds. This is what a [`Self::Remove`]
    /// becomes, and is never written.
    Delete(Atom, Vec<Literal>),
    /// For the rows with the atom's key, set its other columns. A [`Self::Set`] or a [`Self::Put`]
    /// becomes this.
    Update(Atom, Vec<Literal>),
    /// `E.pay := E.pay + 5, E.raise := 5 :- …`: columns of one row for each match.
    Set(Vec<Assign>, Vec<Literal>, Pos),
    /// `emp[9] := (name: kim, …) :- …`: add this row, or put it in the place of the old one.
    Put(Atom, Vec<Arg>, Vec<Literal>),
    /// `-friend(X, Y) :- …`
    Remove(Gone, Vec<Literal>, Pos),
}

/// `E.pay := 80`
#[derive(Clone, Debug, PartialEq)]
pub struct Assign {
    /// Always a [`Term::Dot`].
    pub place: Term,
    pub to: Term,
    pub pos: Pos,
}

/// What a `-` is about.
#[derive(Clone, Debug, PartialEq)]
pub enum Gone {
    /// All rows that match.
    Rows(Atom),
    /// `emp[9]`, or `E`
    Thing(Term),
}

/// What `Db::pull` is to read: `person(name, boss(name), pet.owner(*))`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Pattern {
    pub rel: String,
    pub items: Vec<Item>,
    /// `as of`
    pub at: Option<Term>,
    pub pos: Pos,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Item {
    /// `*`
    All,
    /// A column, and what to read of the row it refers to.
    Column(String, Option<Vec<Item>>, Pos),
    /// Rows of another relation that refer to this one in a column.
    Back(String, String, Vec<Item>, Pos),
    /// `boss+(…)` or `person.boss+(…)`: the same again and again.
    Far(Box<Item>),
}
