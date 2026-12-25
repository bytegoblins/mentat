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

use std::fmt;

use sql_traits::conn::SqlValue;

use crate::error::Pos;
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
    Compare(Op, Term, Term, Pos),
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
    pub pos: Pos,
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
    /// `delete :- body.`: remove the constraint with that body.
    Allow(Vec<Literal>, Pos),
    /// Remove the rows that match the atom, where the body holds.
    Delete(Atom, Vec<Literal>),
    /// For the rows with the atom's key, set its other columns.
    Update(Atom, Vec<Literal>),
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
