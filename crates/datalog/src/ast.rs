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

use crate::error::Pos;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
    Bool(bool),
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Value::Null => f.write_str("null"),
            Value::Int(i) => write!(f, "{i}"),
            Value::Real(r) => write!(f, "{r:?}"),
            Value::Text(s) => f.write_str(s),
            Value::Bool(b) => write!(f, "{b}"),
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
    Call(Func, Box<Term>, Box<Term>),
}

/// A function of two texts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Func {
    StartsWith,
    EndsWith,
    Contains,
    /// The number of characters to change to get from one to the other.
    Distance,
}

impl Func {
    pub(crate) const ALL: [Func; 4] = [
        Func::StartsWith,
        Func::EndsWith,
        Func::Contains,
        Func::Distance,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Func::StartsWith => "starts_with",
            Func::EndsWith => "ends_with",
            Func::Contains => "contains",
            Func::Distance => "distance",
        }
    }

    pub(crate) fn named(name: &str) -> Option<Func> {
        Func::ALL.into_iter().find(|f| f.name() == name)
    }

    /// `LIKE` would ignore case, and give `%` and `_` a meaning.
    pub(crate) fn sql(self, a: &str, b: &str) -> String {
        match self {
            Func::StartsWith => format!("(substr({a}, 1, length({b})) = {b})"),
            Func::EndsWith => {
                format!("(substr({a}, length({a}) - length({b}) + 1) = {b})")
            }
            Func::Contains => format!("(instr({a}, {b}) > 0)"),
            Func::Distance => format!("edit_distance({a}, {b})"),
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
    /// `int`, `real`, `text`, `bool`, or a relation whose key this refers to.
    pub ty: String,
    pub nullable: bool,
    pub pos: Pos,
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

#[derive(Clone, Debug, PartialEq)]
pub enum Statement {
    Relation(Relation),
    Fact(Atom),
    Rule(Rule),
    /// `.store name`, `.store name+`: keep the rows that its rules give.
    Store(String, Option<Path>, Pos),
    /// With the transaction or time to look at, if not now.
    Query(Vec<Literal>, Option<Term>, Pos),
    /// Remove the rows that match the atom, where the body holds.
    Delete(Atom, Vec<Literal>),
    /// For the rows with the atom's key, set its other columns.
    Update(Atom, Vec<Literal>),
}
