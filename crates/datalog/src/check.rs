// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Names, types and safety. Turns syntax into the resolved rules that
//! `compile` reads: every atom has one slot per column, `X = …` is
//! substituted away, and every remaining variable is bound by a positive atom.
//! Relations that depend on each other form a group, which must have a unique
//! answer: no `not` inside it, and no use of a `min` before it is final.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use sql_traits::conn::SqlValue;

use crate::ast::{
    Agg, Arg, Arith, Ask, Atom, Func, Literal, Merge, Op, Relation, Rule, Term, Value,
};
use crate::compile::quote;
use crate::demand::one_step;
use crate::error::{Error, Pos, Result};
use crate::nest::{self, Around};
use crate::parse::{DEEP, TOO_DEEP};
use crate::past::Then;
use crate::search::{self, Search};
use crate::things::readable;
use crate::types::{self, Form};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Base {
    Int,
    Real,
    Text,
    Bool,
    Date,
    Time,
    Uuid,
    Bytes,
}

impl Base {
    pub fn name(self) -> &'static str {
        match self {
            Base::Int => "int",
            Base::Real => "real",
            Base::Text => "text",
            Base::Bool => "bool",
            Base::Date => "date",
            Base::Time => "time",
            Base::Uuid => "uuid",
            Base::Bytes => "bytes",
        }
    }

    pub fn sql(self) -> &'static str {
        match self {
            Base::Int | Base::Bool | Base::Date | Base::Time => "INTEGER",
            Base::Uuid | Base::Bytes => "BLOB",
            Base::Real => "REAL",
            Base::Text => "TEXT",
        }
    }

    pub fn of(v: &Value) -> Option<Base> {
        Some(match v {
            Value::Null => return None,
            Value::Int(_) => Base::Int,
            Value::Real(_) => Base::Real,
            Value::Text(_) => Base::Text,
            Value::Bool(_) => Base::Bool,
            Value::Date(_) => Base::Date,
            Value::Time(_) => Base::Time,
            Value::Uuid(_) => Base::Uuid,
            Value::Bytes(_) => Base::Bytes,
        })
    }

    /// Whether calculations on ints give it, so that they can go too far.
    pub fn counts(self) -> bool {
        matches!(self, Base::Int | Base::Date | Base::Time)
    }

    fn numeric(self) -> bool {
        matches!(self, Base::Int | Base::Real)
    }

    /// Whether `<` compares it.
    pub fn has_order(self) -> bool {
        self != Base::Bool
    }

    /// `v` as this type: an int is accepted where a real is wanted, and a date,
    /// time or UUID may be written as a text.
    pub fn coerce(self, v: Value) -> Option<Value> {
        match (self, v) {
            (Base::Date | Base::Time | Base::Uuid, Value::Text(s)) => types::parse(self, &s),
            (Base::Date | Base::Time, Value::Date(n) | Value::Time(n))
                if types::range(self).is_some_and(|(a, b)| n < a || n > b) =>
            {
                None
            }
            (Base::Real, Value::Int(i)) => Some(Value::Real(i as f64)),
            (b, v) if Base::of(&v) == Some(b) => Some(v),
            _ => None,
        }
    }
}

/// A storage type, and the relation whose key the value identifies. Two ids
/// from different relations don't join, even though both are ints.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Type {
    pub base: Base,
    pub of: Option<String>,
}

impl Type {
    fn plain(base: Base) -> Type {
        Type { base, of: None }
    }

    pub fn show(&self) -> String {
        match &self.of {
            Some(r) => format!("an id of {r} ({})", self.base.name()),
            None => self.base.name().to_string(),
        }
    }

    pub fn meet(&self, other: &Type) -> Option<Type> {
        if self.base != other.base {
            return None;
        }
        match (&self.of, &other.of) {
            (Some(a), Some(b)) if a != b => None,
            (a, b) => Some(Type {
                base: self.base,
                of: a.clone().or_else(|| b.clone()),
            }),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Col {
    pub name: String,
    /// Its name in the table.
    pub sql: String,
    pub ty: Type,
    pub nullable: bool,
    /// The key of the relation that is its type, if one is.
    pub target: Option<String>,
    /// An existing table may call different texts here equal, such as `a` and
    /// `A` with `COLLATE NOCASE`.
    pub loose: bool,
    /// The table turns texts in this column into numbers if they look like one.
    pub numeric: bool,
    /// How the table keeps the values.
    pub form: Form,
}

/// Whether a column for numbers would turn this text into one.
fn looks_like_number(s: &str) -> bool {
    // Rust also takes `inf` and `nan`.
    s.contains(|c: char| c.is_ascii_digit()) && s.trim().parse::<f64>().is_ok()
}

impl Col {
    /// `v` to put in this column, or nothing if it would come out as another value.
    pub fn store(&self, v: &Value) -> Option<SqlValue> {
        match self.form.store(v)? {
            SqlValue::Text(s) if self.numeric && looks_like_number(&s) => None,
            v => Some(v),
        }
    }

    /// As `read`, for a condition or a result, where only equal texts are equal.
    pub fn exact(&self, of: &str) -> String {
        let end = if self.loose { " COLLATE BINARY" } else { "" };
        format!("{}{end}", self.read(of))
    }

    /// Its value, the way our own tables keep it. `of`: nothing, or an alias of the
    /// table and a dot.
    pub fn read(&self, of: &str) -> String {
        self.form.read(&format!("{of}{}", quote(&self.sql)))
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Rel {
    pub name: String,
    pub cols: Vec<Col>,
    /// Empty: the relation is a plain set of rows.
    pub key: Vec<usize>,
    /// Set when rules compute this relation: then there is no stored table.
    pub merge: Option<(usize, Merge)>,
    pub table: String,
    /// The table was there before, and others may write to it.
    pub adopted: bool,
    pub history: bool,
    pub frozen: bool,
    /// The columns that `match` can look into.
    pub search: Vec<usize>,
    /// Whether an index keeps the rows, or their keys, apart. False only for
    /// an adopted table without a key.
    pub unique: bool,
    /// The columns of each index: the unique one first, then those on
    /// references. An adopted table's own are added later.
    pub indexes: Vec<Vec<usize>>,
    /// Set if only the rows of an earlier state count.
    pub then: Option<Then>,
    /// Set if the rows are in a temporary table of the same name.
    pub copied: bool,
}

impl Rel {
    /// The table to read, for SQL.
    pub(crate) fn from(&self) -> String {
        let temp = if self.copied { "temp." } else { "" };
        format!("{temp}{}", quote(&self.table))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum T {
    Var(String),
    /// `Value::Null` only in atoms, where it tests a nullable column.
    Const(Value),
    Param(String),
    /// Never in a positive atom that `check` returns.
    Calc(Arith, Box<T>, Box<T>),
    /// Never in a positive atom, either.
    Call(Func, Vec<T>),
    /// A calculation on ints that stands for a value of this type.
    As(Base, Box<T>),
    /// A calculation of an int, a date or a time, to refuse if it goes too far.
    /// SQL would go on with a real, which is rounded and so may equal another
    /// number. For an int it is left out where the result is looked at anyway:
    /// in the head of a query and of a rule that has a table with typed columns.
    Fits(Base, Box<T>),
    /// Comparisons with `or` or `not` around them. Only as a condition of its own, which says
    /// that it's true.
    Test(Box<Test>),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Test {
    All(Vec<Test>),
    Any(Vec<Test>),
    Not(Box<Test>),
    /// Not true if one side has no value because it divides by zero, and never null.
    Cmp(Op, T, T, Pos),
}

impl Test {
    pub fn each<'a>(&'a self, f: &mut dyn FnMut(&'a T)) {
        match self {
            Test::All(of) | Test::Any(of) => of.iter().for_each(|t| t.each(f)),
            Test::Not(t) => t.each(f),
            Test::Cmp(_, a, b, _) => [a, b].into_iter().for_each(f),
        }
    }

    fn each_mut(&mut self, f: &mut dyn FnMut(&mut T)) {
        match self {
            Test::All(of) | Test::Any(of) => of.iter_mut().for_each(|t| t.each_mut(f)),
            Test::Not(t) => t.each_mut(f),
            Test::Cmp(_, a, b, _) => [a, b].into_iter().for_each(f),
        }
    }

    /// Each comparison. Stops at the first error.
    fn each_cmp(&mut self, f: &mut dyn FnMut(Op, &mut T, &mut T, Pos) -> Result<()>) -> Result<()> {
        match self {
            Test::All(of) | Test::Any(of) => of.iter_mut().try_for_each(|t| t.each_cmp(f)),
            Test::Not(t) => t.each_cmp(f),
            Test::Cmp(op, a, b, pos) => f(*op, a, b, *pos),
        }
    }
}

/// Values and variables in a calculation, after others are put in place of its variables.
const MOST_PARTS: usize = 5_000;

impl T {
    fn fits(&mut self, base: Option<Base>) {
        if let (T::Calc(..) | T::As(..), Some(base)) = (&*self, base) {
            if base.counts() {
                *self = T::Fits(base, Box::new(self.take()));
            }
        }
    }

    fn take(&mut self) -> T {
        std::mem::replace(self, T::Const(Value::Null))
    }

    pub fn each_var<'a>(&'a self, f: &mut dyn FnMut(&'a str)) {
        match self {
            T::Var(v) => f(v),
            T::Calc(_, a, b) => {
                a.each_var(f);
                b.each_var(f);
            }
            T::Call(_, args) => args.iter().for_each(|t| t.each_var(f)),
            T::As(_, t) | T::Fits(_, t) => t.each_var(f),
            T::Test(t) => t.each(&mut |t| t.each_var(f)),
            T::Const(_) | T::Param(_) => {}
        }
    }

    pub fn has(&self, var: &str) -> bool {
        let mut found = false;
        self.each_var(&mut |v| found |= v == var);
        found
    }

    /// Every divisor in it, except for those that matter to one comparison of several.
    pub fn divisors(&self, out: &mut Vec<T>) {
        match self {
            T::Calc(op, a, b) => {
                a.divisors(out);
                b.divisors(out);
                if *op == Arith::Div {
                    out.push((**b).clone());
                }
            }
            T::Call(_, args) => args.iter().for_each(|t| t.divisors(out)),
            T::As(_, t) | T::Fits(_, t) => t.divisors(out),
            T::Var(_) | T::Const(_) | T::Param(_) | T::Test(_) => {}
        }
    }

    /// How many levels and parts it has.
    fn size(&self) -> (usize, usize) {
        let all = |parts: &mut dyn Iterator<Item = &T>| {
            parts
                .map(T::size)
                .fold((1, 1), |(levels, n), (l, m)| (levels.max(l + 1), n + m))
        };
        match self {
            T::Calc(_, a, b) => all(&mut [&**a, &**b].into_iter()),
            T::Call(_, args) => all(&mut args.iter()),
            T::As(_, t) | T::Fits(_, t) => t.size(),
            T::Test(t) => {
                let mut parts = Vec::new();
                t.each(&mut |t| parts.push(t));
                all(&mut parts.into_iter())
            }
            T::Var(_) | T::Const(_) | T::Param(_) => (0, 1),
        }
    }

    /// A constant or a parameter.
    pub fn fixed(&self) -> bool {
        matches!(self, T::Const(_) | T::Param(_))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct IrAtom {
    pub rel: String,
    /// One per column; `None` is `_`.
    pub args: Vec<Option<T>>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum L {
    Is(IrAtom),
    Not(IrAtom),
    Cmp(Op, T, T),
}

#[derive(Clone, Debug)]
pub(crate) struct IrRule {
    pub head: Vec<T>,
    pub body: Vec<L>,
    /// How to combine each head column, or empty.
    pub aggs: Vec<Option<Agg>>,
}

pub(crate) fn subst(t: &mut T, var: &str, to: &T) {
    match t {
        T::Var(v) if v == var => *t = to.clone(),
        T::Calc(_, a, b) => {
            subst(a, var, to);
            subst(b, var, to);
        }
        T::Call(_, args) => args.iter_mut().for_each(|t| subst(t, var, to)),
        T::As(_, t) | T::Fits(_, t) => subst(t, var, to),
        T::Test(t) => t.each_mut(&mut |t| subst(t, var, to)),
        _ => {}
    }
}

pub(crate) fn subst_body(body: &mut [L], var: &str, to: &T) {
    for l in body {
        match l {
            L::Is(a) | L::Not(a) => a.args.iter_mut().flatten().for_each(|t| subst(t, var, to)),
            L::Cmp(_, a, b) => {
                subst(a, var, to);
                subst(b, var, to);
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Schema {
    pub rels: BTreeMap<String, Rel>,
    pub rules: BTreeMap<String, Vec<IrRule>>,
    /// Column types of the derived relations.
    pub derived: BTreeMap<String, Vec<Type>>,
    /// Relations with facts that rules add to. What reads one reads another
    /// relation instead, which has all rows and is called `all_name`.
    pub both: BTreeSet<String>,
    /// For each recursive relation, all that depend on each other with it.
    pub groups: BTreeMap<String, Vec<String>>,
    /// The parameters of a question in the relations that `nest` made for it.
    params: BTreeMap<String, BTreeMap<String, Base>>,
}

/// Rows to remove or to change.
pub(crate) struct Change {
    pub rel: Rel,
    pub pos: Pos,
    /// It has no conditions of its own.
    pub alone: bool,
    /// Its first atom is the row to change.
    pub rule: IrRule,
    /// The columns to change; none for a removal.
    pub cols: Vec<usize>,
    /// Those of `params` that may be null.
    pub empty: BTreeSet<String>,
    pub params: BTreeMap<String, Base>,
}

#[derive(Clone)]
pub(crate) struct Query {
    pub rule: IrRule,
    pub columns: Vec<String>,
    pub types: Vec<Base>,
    /// The columns to sort by, and whether the largest comes first.
    pub order: Vec<(usize, bool)>,
    /// An int, or a parameter.
    pub limit: Option<T>,
    /// The same, and only with an order.
    pub offset: Option<T>,
    pub params: BTreeMap<String, Base>,
}

/// For `limit` and `offset`.
pub(crate) fn no_number(word: &str) -> Error {
    let m = format!("`{word}` needs a number that isn't negative, or a `$parameter`");
    Error::new(m)
}

/// Not for relations.
pub(crate) const RESERVED: [&str; 20] = [
    "date",
    "time",
    "uuid",
    "bytes",
    "year",
    "month",
    "day",
    "micros",
    "int",
    "real",
    "text",
    "bool",
    "not",
    "delete",
    "update",
    "starts_with",
    "ends_with",
    "contains",
    "distance",
    "match",
];

/// Names of ours, and names SQLite refuses.
fn check_name(name: &str, pos: Pos) -> Result<()> {
    if name.starts_with("sqlite_") {
        return Err(Error::at(pos, "names can't start with `sqlite_`"));
    }
    if RESERVED.contains(&name) {
        return Err(Error::at(pos, format!("`{name}` is a reserved word")));
    }
    Ok(())
}

/// Resolve all declarations together, since they may refer to each other.
pub(crate) fn relations(decls: &[Relation]) -> Result<BTreeMap<String, Rel>> {
    let mut by_name: BTreeMap<&str, &Relation> = BTreeMap::new();
    let mut folded: HashMap<String, &str> = HashMap::new();
    for d in decls {
        check_name(&d.name, d.pos)?;
        if by_name.insert(&d.name, d).is_some() {
            let m = format!(
                "`{0}` is declared twice, differently; to change it, write `.change {0}(…)`",
                d.name
            );
            return Err(Error::at(d.pos, m));
        }
        // SQL table names ignore case.
        if let Some(other) = folded.insert(d.name.to_ascii_lowercase(), &d.name) {
            let m = format!("`{}` and `{other}` differ only in case", d.name);
            return Err(Error::at(d.pos, m));
        }
    }
    let mut out = BTreeMap::new();
    for d in decls {
        let mut seen = BTreeSet::new();
        let mut cols = Vec::new();
        for c in &d.columns {
            if !seen.insert(c.name.to_ascii_lowercase()) {
                let m = format!("column `{}` appears twice", c.name);
                return Err(Error::at(c.pos, m));
            }
            let (ty, own) = column_type(&by_name, &c.ty, c.pos, 0)?;
            let form = match &c.form {
                _ if d.table.is_none() => Form::Own,
                None if own == Form::Own && ty.base == Base::Date => Form::Date,
                None if own == Form::Own && ty.base == Base::Time => {
                    let m = format!(
                        "say how the table writes `{}`, such as `time as unix`; `propose` finds out",
                        c.name
                    );
                    return Err(Error::at(c.pos, m));
                }
                None => own,
                Some(f) => Form::named(ty.base, f).ok_or_else(|| {
                    let all: Vec<String> = Form::all(ty.base).iter().map(|f| f.name()).collect();
                    let m = match all.is_empty() {
                        true => format!("`{}` is {}, so it needs no `as`", c.name, ty.base.name()),
                        false => format!(
                            "unknown form `{f}` of {}: use {}",
                            ty.base.name(),
                            all.join(", ")
                        ),
                    };
                    Error::at(c.pos, m)
                })?,
            };
            cols.push(Col {
                name: c.name.clone(),
                sql: c.sql.clone().unwrap_or_else(|| c.name.clone()),
                ty,
                loose: false,
                numeric: false,
                form,
                nullable: c.nullable,
                target: by_name
                    .get(c.ty.as_str())
                    .and_then(|d| d.key.first().cloned()),
            });
        }
        let mut key = Vec::new();
        for k in &d.key {
            let i = cols.iter().position(|c| c.name == *k).ok_or_else(|| {
                Error::at(d.pos, format!("key `{k}` is not a column of `{}`", d.name))
            })?;
            if key.contains(&i) {
                return Err(Error::at(d.pos, format!("key `{k}` is given twice")));
            }
            if cols[i].nullable {
                return Err(Error::at(d.pos, format!("key column `{k}` can't be `?`")));
            }
            key.push(i);
        }
        let merge = match &d.merge {
            None => None,
            Some((how, c)) => {
                let i = cols.iter().position(|x| x.name == *c);
                let i = i.filter(|i| key.len() + 1 == cols.len() && !key.contains(i));
                let i = i.ok_or_else(|| {
                    let m = format!(
                        "`merge {0}({c})` needs every column except `{c}` in the key",
                        how.name()
                    );
                    Error::at(d.pos, m)
                })?;
                if cols[i].nullable || cols[i].ty.base == Base::Bool {
                    let m = format!("`{c}` can't be merged: it is a bool, or may be null");
                    return Err(Error::at(d.pos, m));
                }
                Some((i, *how))
            }
        };
        if let ([k], None) = (key.as_slice(), &merge) {
            if cols[*k].ty.of.is_none() {
                cols[*k].ty.of = Some(d.name.clone());
            }
        }
        if let Some(c) = d
            .columns
            .iter()
            .find(|c| c.nullable && key.is_empty() && d.table.is_none())
        {
            return Err(Error::at(
                c.pos,
                format!(
                    "`{}` can't be `?` because `{}` has no key: add `key …`, or put \
                     the optional column in a relation of its own",
                    c.name, d.name
                ),
            ));
        }
        if let Some(c) = d
            .columns
            .iter()
            .find(|c| (c.sql.is_some() || c.form.is_some()) && d.table.is_none())
        {
            let m = "a second name or an `as` is only for a column of an existing table: add \
                     `table \"…\"`";
            return Err(Error::at(c.pos, m));
        }
        if merge.is_some() && (d.table.is_some() || !d.history || d.frozen) {
            let m = format!(
                "rules compute `{}`, so it can't have a table, a history or be frozen",
                d.name
            );
            return Err(Error::at(d.pos, m));
        }
        let mut search = Vec::new();
        for c in &d.search {
            let i = cols.iter().position(|x| x.name == *c).ok_or_else(|| {
                let m = format!("`search {c}`: `{}` has no such column", d.name);
                Error::at(d.pos, m)
            })?;
            if cols[i].ty.base != Base::Text || search.contains(&i) {
                let m = format!("`search {c}`: name text columns, each of them once");
                return Err(Error::at(d.pos, m));
            }
            search.push(i);
        }
        if !search.is_empty() && merge.is_some() {
            let m = format!("rules compute `{}`, so it can't have `search`", d.name);
            return Err(Error::at(d.pos, m));
        }
        if !search.is_empty() && d.table.is_some() && !d.frozen {
            let m = format!(
                "`{}` uses an existing table, so `search` needs `frozen` here too",
                d.name
            );
            return Err(Error::at(d.pos, m));
        }
        let unique = d.table.is_none() || !key.is_empty();
        let mut indexes: Vec<Vec<usize>> = Vec::new();
        if d.table.is_none() {
            indexes.push(match key.is_empty() {
                true => (0..cols.len()).collect(),
                false => key.clone(),
            });
            for (i, c) in cols.iter().enumerate() {
                if c.target.is_some() && indexes[0][0] != i {
                    indexes.push(vec![i]);
                }
            }
        }
        for u in &d.unique {
            let cols = unique_columns(d, &cols, &key, u)?;
            if d.table.is_none() && !indexes.contains(&cols) {
                indexes.push(cols);
            }
        }
        let rel = Rel {
            name: d.name.clone(),
            cols,
            key,
            merge,
            table: d.table.clone().unwrap_or_else(|| d.name.clone()),
            adopted: d.table.is_some(),
            frozen: d.frozen,
            history: d.history && d.table.is_none() && d.merge.is_none(),
            unique,
            search,
            indexes,
            then: None,
            copied: false,
        };
        out.insert(d.name.clone(), rel);
    }
    Ok(out)
}

/// The columns after `unique`, if that says something.
fn unique_columns(d: &Relation, cols: &[Col], key: &[usize], u: &[String]) -> Result<Vec<usize>> {
    let mut out = Vec::new();
    let err = |m: String| Err(Error::at(d.pos, m));
    for c in u {
        match cols.iter().position(|x| x.name == *c) {
            None => return err(format!("`unique {c}`: `{}` has no such column", d.name)),
            Some(i) if out.contains(&i) => return err(format!("`unique` names `{c}` twice")),
            Some(i) => out.push(i),
        }
    }
    let whole: Vec<usize> = match key.is_empty() {
        true => (0..cols.len()).collect(),
        false => key.to_vec(),
    };
    if whole.iter().all(|k| out.contains(k)) {
        let what = if key.is_empty() {
            "it has no row twice"
        } else {
            "its key says so"
        };
        let m = format!(
            "`unique {}` is always true for `{}`: {what}",
            u.join(", "),
            d.name
        );
        return err(m);
    }
    Ok(out)
}

fn column_type(
    decls: &BTreeMap<&str, &Relation>,
    ty: &str,
    pos: Pos,
    depth: usize,
) -> Result<(Type, Form)> {
    let base = match ty {
        "date" => Base::Date,
        "time" => Base::Time,
        "uuid" => Base::Uuid,
        "bytes" => Base::Bytes,
        "int" => Base::Int,
        "real" => Base::Real,
        "text" => Base::Text,
        "bool" => Base::Bool,
        _ => {
            let Some(d) = decls.get(ty) else {
                let m =
                    format!("unknown type `{ty}`: use int, real, text, bool, date, time, uuid, bytes or a relation's name");
                return Err(Error::at(pos, m));
            };
            if d.merge.is_some() {
                let m = format!("can't refer to `{ty}`: rules compute it, so its rows have no id");
                return Err(Error::at(pos, m));
            }
            let [k] = d.key.as_slice() else {
                let m = format!("can't refer to `{ty}`: it needs a key of one column");
                return Err(Error::at(pos, m));
            };
            if depth > decls.len() {
                let m = format!("the key of `{ty}` refers back to itself");
                return Err(Error::at(pos, m));
            }
            let Some(c) = d.columns.iter().find(|c| c.name == *k) else {
                let m = format!("key `{k}` is not a column of `{ty}`");
                return Err(Error::at(d.pos, m));
            };
            // A key that is itself a reference names the other relation's rows.
            let (mut t, mut form) = column_type(decls, &c.ty, c.pos, depth + 1)?;
            t.of.get_or_insert_with(|| ty.to_string());
            // Tables that belong together mostly write their values alike.
            if let Some(f) = &c.form {
                form = Form::named(t.base, f).unwrap_or(form);
            }
            return Ok((t, form));
        }
    };
    Ok((Type::plain(base), Form::Own))
}

/// What one rule or query body has told us so far.
#[derive(Default)]
struct Env {
    vars: HashMap<String, Type>,
    params: BTreeMap<String, Base>,
}

impl Env {
    /// Use `t` where a value of type `want` is needed.
    fn place(
        &mut self,
        t: &mut T,
        want: &Type,
        pos: Pos,
        place: &dyn Fn() -> String,
    ) -> Result<()> {
        match t {
            T::Var(v) => {
                let new = match self.vars.get(v) {
                    None => want.clone(),
                    Some(have) => have.meet(want).ok_or_else(|| {
                        let m = format!(
                            "`{v}` is {} elsewhere, but {} is {}",
                            have.show(),
                            place(),
                            want.show()
                        );
                        Error::at(pos, m)
                    })?,
                };
                self.vars.insert(v.clone(), new);
            }
            T::Param(p) => match self.params.get(p) {
                Some(b) if *b != want.base => {
                    let m = format!("`${p}` is used as {} and as {}", b.name(), want.base.name());
                    return Err(Error::at(pos, m));
                }
                _ => {
                    self.params.insert(p.clone(), want.base);
                }
            },
            T::Const(v) => {
                let Some(ok) = want.base.coerce(v.clone()) else {
                    let mut m = format!("`{v}` doesn't fit {}, which is {}", place(), want.show());
                    if let (Value::Text(_), Some(r)) = (&*v, &want.of) {
                        m += &format!(". To pick one by its text, add {r}(…) as a condition");
                    } else {
                        m += types::hint(want.base);
                    }
                    return Err(Error::at(pos, m));
                };
                *v = ok;
            }
            T::Calc(..) | T::Call(..) | T::As(..) | T::Fits(..) | T::Test(_) => {
                let have = self.settle(t, pos)?;
                if have != want.base && (have, want.base) != (Base::Int, Base::Real) {
                    let m = format!(
                        "this gives {}, but {} is {}",
                        have.name(),
                        place(),
                        want.show()
                    );
                    return Err(Error::at(pos, m));
                }
            }
        }
        Ok(())
    }

    /// The type of a calculation, or of a term in one.
    fn settle(&mut self, t: &T, pos: Pos) -> Result<Base> {
        let base = match t {
            T::Calc(op, a, b) => {
                for (t, other, right) in [(a, b, false), (b, a, true)] {
                    let (T::Param(p), Some(base)) = (&**t, self.base(other)) else {
                        continue;
                    };
                    if self.params.contains_key(p) {
                        continue;
                    }
                    let moment = matches!(base, Base::Date | Base::Time);
                    if moment && right && *op == Arith::Sub {
                        let m = format!(
                            "`${p}` may be a {0} or a number here: use it in another condition \
                             before this one, or write `+ ${p}` with a negative number",
                            base.name()
                        );
                        return Err(Error::at(pos, m));
                    }
                    let base = match moment && *op == Arith::Add {
                        true => Base::Int,
                        false => base,
                    };
                    self.params.insert(p.clone(), base);
                }
                let (x, y) = (self.settle(a, pos)?, self.settle(b, pos)?);
                calculated(*op, x, y).ok_or_else(|| {
                    let find = |f: fn(&Base) -> bool| [x, y].into_iter().find(f);
                    let moment = find(|b| matches!(b, Base::Date | Base::Time));
                    let bad = find(|b| !b.numeric());
                    let m = match (moment, bad) {
                        (Some(m), _) => format!(
                            "`{}` doesn't work on {} and {}: a {} can take a whole number of \
                             {}, or another {}",
                            op.sql(),
                            x.name(),
                            y.name(),
                            m.name(),
                            if m == Base::Date { "days" } else { "seconds" },
                            m.name()
                        ),
                        (_, bad) => format!(
                            "`{}` needs numbers, not {}",
                            op.sql(),
                            bad.unwrap_or(x).name()
                        ),
                    };
                    Error::at(pos, m)
                })?
            }
            T::Call(f, args) => {
                let takes: &[Base] = match f {
                    Func::Date | Func::Micros => &[Base::Time],
                    Func::Year | Func::Month | Func::Day => &[Base::Date, Base::Time],
                    _ => &[Base::Text],
                };
                for t in args {
                    if let (T::Param(p), [base]) = (t, takes) {
                        self.params.entry(p.clone()).or_insert(*base);
                    }
                    let have = self.settle(t, pos)?;
                    if !takes.contains(&have) {
                        let takes: Vec<&str> = takes.iter().map(|b| b.name()).collect();
                        let m = format!(
                            "`{}` needs {}, not {}",
                            f.name(),
                            takes.join(" or "),
                            have.name()
                        );
                        return Err(Error::at(pos, m));
                    }
                }
                result(*f)
            }
            t => self
                .base(t)
                .ok_or_else(|| Error::at(pos, "can't tell the type of this calculation"))?,
        };
        Ok(base)
    }

    /// Write calculations so that SQL does what their types mean.
    fn by_type(&self, t: &mut T) {
        let base = self.base(t);
        match t {
            T::Calc(op, a, b) => {
                let (x, y) = (self.base(a), self.base(b));
                self.by_type(a);
                self.by_type(b);
                let by = |t: &mut T, op: Arith, n: Value| {
                    *t = T::Calc(op, Box::new(t.take()), Box::new(T::Const(n)));
                };
                let second = Value::Int(1_000_000);
                match (base, x, y) {
                    // A `real` column may hold whole numbers as ints.
                    (Some(Base::Real), ..) if *op == Arith::Div => {
                        by(a, Arith::Mul, Value::Real(1.0));
                    }
                    (Some(Base::Time), Some(Base::Time), _) => by(b, Arith::Mul, second),
                    (Some(Base::Time), ..) => by(a, Arith::Mul, second),
                    (_, Some(Base::Time), _) => by(t, Arith::Div, second),
                    _ => {}
                }
                let moment = |b: &Option<Base>| matches!(b, Some(Base::Date | Base::Time));
                if let (true, Some(base)) = ([base, x, y].iter().any(moment), base) {
                    *t = T::As(base, Box::new(t.take()));
                }
            }
            T::Call(f, args) => {
                for t in args {
                    let base = self.base(t);
                    self.by_type(t);
                    t.fits(base);
                    let part = matches!(f, Func::Year | Func::Month | Func::Day);
                    if part && base == Some(Base::Time) {
                        *t = T::Call(Func::Date, vec![t.take()]);
                    }
                }
            }
            _ => {}
        }
    }

    fn base(&self, t: &T) -> Option<Base> {
        match t {
            T::Calc(op, a, b) => match (self.base(a), self.base(b)) {
                (Some(x), Some(y)) => calculated(*op, x, y),
                (x, y) => x.or(y),
            },
            T::Var(v) => self.vars.get(v).map(|t| t.base),
            T::Call(f, ..) => Some(result(*f)),
            T::As(b, _) | T::Fits(b, _) => Some(*b),
            T::Const(v) => Base::of(v),
            T::Param(p) => self.params.get(p).copied(),
            T::Test(_) => Some(Base::Bool),
        }
    }

    /// Check that `a` and `b` can be compared, once all variables have a type.
    fn compare(&mut self, op: Op, a: &mut T, b: &mut T, pos: Pos) -> Result<()> {
        for t in [&*a, &*b] {
            if matches!(t, T::Calc(..) | T::Call(..)) {
                self.settle(t, pos)?;
            }
        }
        // A parameter takes the type of the other side.
        for (t, other) in [(&*a, self.base(b)), (&*b, self.base(a))] {
            if let (T::Param(p), Some(base)) = (t, other) {
                self.params.entry(p.clone()).or_insert(base);
            }
        }
        // A date may be written as a text.
        let (x, y) = (self.base(a), self.base(b));
        for (t, other) in [(&mut *a, y), (&mut *b, x)] {
            let (T::Const(v @ Value::Text(_)), Some(base)) = (t, other) else {
                continue;
            };
            if matches!(base, Base::Date | Base::Time | Base::Uuid) {
                *v = base.coerce(v.clone()).ok_or_else(|| {
                    let m = format!("`{v}` isn't {}", base.name());
                    Error::at(pos, m + types::hint(base))
                })?;
            }
        }
        if let (Some(x), Some(y)) = (self.base(a), self.base(b)) {
            if x != y && !(x.numeric() && y.numeric()) {
                let m = format!("can't compare {} with {}", x.name(), y.name());
                return Err(Error::at(pos, m));
            }
            if !x.has_order() && !matches!(op, Op::Eq | Op::Ne) {
                return Err(Error::at(pos, "bool values have no order"));
            }
        }
        Ok(())
    }

    /// The comparisons of a `Test`, with what the rest of a rule gets in several steps.
    fn compare_all(&mut self, t: &mut Test) -> Result<()> {
        t.each_cmp(&mut |op, a, b, pos| {
            self.compare(op, a, b, pos)?;
            for t in [a, b] {
                self.by_type(t);
                t.fits(self.base(t));
            }
            Ok(())
        })
    }
}

pub(crate) fn zero(t: &T) -> bool {
    *t == T::Const(Value::Int(0)) || *t == T::Const(Value::Real(0.0))
}

/// What a calculation gives, if it is one: with days for a date, and seconds for a
/// time.
fn calculated(op: Arith, x: Base, y: Base) -> Option<Base> {
    use Base::{Date, Int, Real, Time};
    match (op, x, y) {
        (_, Int, Int) => Some(Int),
        (_, Int | Real, Int | Real) => Some(Real),
        (Arith::Add | Arith::Sub, Date | Time, Int) => Some(x),
        (Arith::Add, Int, Date | Time) => Some(y),
        (Arith::Sub, Date, Date) | (Arith::Sub, Time, Time) => Some(Int),
        _ => None,
    }
}

/// What a function gives.
fn result(f: Func) -> Base {
    match f {
        Func::StartsWith | Func::EndsWith | Func::Contains => Base::Bool,
        Func::Date => Base::Date,
        Func::Distance | Func::Year | Func::Month | Func::Day | Func::Micros => Base::Int,
    }
}

/// The end of a name that no program can write.
const ALL: &str = " all";

pub(crate) fn all_name(rel: &str) -> String {
    format!("{rel}{ALL}")
}

/// Call the relations in an error what the program does.
fn plain_names(e: Error) -> Error {
    Error {
        message: readable(&nest::plain(&e.message.replace(&format!("{ALL}`"), "`"))),
        ..e
    }
}

/// Read all rows of relations that have facts and rules.
fn read_all(both: &BTreeSet<String>, body: &mut [Literal]) {
    for l in body {
        if let Literal::Is(a) | Literal::Not(a) = l {
            if both.contains(&a.name) {
                a.name = all_name(&a.name);
            }
        }
    }
}

/// The rule that gives the facts of `rel`.
fn facts_of(rel: &Rel, pos: Pos) -> Rule {
    let arg = |i| Arg {
        column: None,
        agg: None,
        term: Term::Var(format!("C{i}")),
        pos,
    };
    let atom = |name| Atom {
        name,
        path: None,
        args: (0..rel.cols.len()).map(arg).collect(),
        pos,
    };
    Rule {
        head: atom(all_name(&rel.name)),
        body: vec![Literal::Is(atom(rel.name.clone()))],
        property: false,
    }
}

/// Rules can add rows to `rel`, if nothing that is said about it could be wrong
/// then.
fn can_add(rel: &Rel, pos: Pos) -> Result<()> {
    let why = if !rel.key.is_empty() {
        "has a key, and a rule could give it two rows with the same one".to_string()
    } else if let Some(c) = rel.cols.iter().find(|c| c.nullable) {
        format!(
            "has a column that can be null, `{}`, and a rule's row can't",
            c.name
        )
    } else {
        return Ok(());
    };
    let m = format!(
        "rules can't add to `{0}`: it {why}. Give the rules, and one that reads `{0}`, \
                     another name",
        rel.name
    );
    Err(Error::at(pos, m))
}

impl Schema {
    /// Check `rules` against the declared relations and add them. `paths` are
    /// those that `expand` made for a query.
    pub fn new(
        rels: BTreeMap<String, Rel>,
        rules: &[Rule],
        paths: BTreeMap<String, Vec<Rule>>,
    ) -> Result<Schema> {
        Schema::from_rules(rels, rules, paths).map_err(plain_names)
    }

    fn from_rules(
        rels: BTreeMap<String, Rel>,
        rules: &[Rule],
        mut paths: BTreeMap<String, Vec<Rule>>,
    ) -> Result<Schema> {
        let mut rules = rules.to_vec();
        let uses = Uses::new(&rules);
        for r in &mut rules {
            let mut needed = BTreeSet::new();
            for a in &r.head.args {
                nest::vars(&a.term, &mut needed);
            }
            let around = Around {
                needed,
                later: uses.later(r),
                sums: r.head.args.iter().any(|a| a.agg.is_some()),
                row: None,
            };
            // Without a bracket, `rule` finds it.
            let nested = r.body.iter().filter(|l| nest::is_bracket(l));
            if let Some(p) = nested.into_iter().find_map(nest::param) {
                return Err(no_param(p, r.head.pos));
            }
            nest::ready(&rels, &mut r.body, &around, &mut paths)?;
        }
        rules.extend(paths.into_values().flatten());
        let (mut both, mut more) = (BTreeSet::new(), Vec::new());
        for r in &rules {
            let h = &r.head;
            check_name(&h.name, h.pos)?;
            if let Some(rel) = rels.get(&h.name).filter(|r| r.merge.is_none()) {
                can_add(rel, h.pos)?;
                if both.insert(h.name.clone()) {
                    more.push(facts_of(rel, h.pos));
                }
            }
        }
        for r in &mut rules {
            read_all(&both, &mut r.body);
            if both.contains(&r.head.name) {
                r.head.name = all_name(&r.head.name);
            }
        }
        // First, so that errors are about the others.
        more.append(&mut rules);
        let mut by_head: BTreeMap<&str, Vec<&Rule>> = BTreeMap::new();
        for r in &more {
            let h = &r.head;
            let declared = rels.get(h.name.strip_suffix(ALL).unwrap_or(&h.name));
            let group = by_head.entry(&h.name).or_default();
            let width = match (declared, group.first()) {
                (Some(r), _) => r.cols.len(),
                (_, Some(g)) => g.head.args.len(),
                _ => h.args.len(),
            };
            if h.args.len() != width {
                let m = match declared {
                    Some(_) => format!("`{}` has {width} columns", h.name),
                    None => format!("rules for `{}` have different numbers of columns", h.name),
                };
                return Err(Error::at(h.pos, m));
            }
            group.push(r);
        }
        let mut s = Schema {
            rels,
            both,
            ..Schema::default()
        };
        for (name, rules) in &by_head {
            let summed = |r: &&&Rule| r.head.args.iter().any(|a| a.agg.is_some());
            let Some(r) = rules.iter().find(summed) else {
                continue;
            };
            if s.rels.contains_key(*name) || rules.len() > 1 {
                let m = format!(
                    "a sum or count covers one rule's matches, so `{name}` must be a relation of \
                     its own with a single rule: put the parts in another relation first"
                );
                return Err(Error::at(r.head.pos, m));
            }
        }
        let uses = reach(&by_head);
        let mut todo: Vec<&str> = by_head.keys().copied().collect();
        while !todo.is_empty() {
            // A group whose other dependencies are done. There always is one.
            let ready = |name: &&str| {
                uses[*name]
                    .iter()
                    .all(|d| !todo.contains(d) || uses[*d].contains(*name))
            };
            let Some(name) = todo.iter().copied().find(ready) else {
                break;
            };
            let recursive = uses[name].contains(name);
            let group: Vec<&str> = if recursive {
                let same = |d: &&str| uses[*d].contains(name);
                uses[name].iter().copied().filter(same).collect()
            } else {
                vec![name]
            };
            if recursive {
                s.check_group(&group, &by_head)?;
                for g in &group {
                    let all = group.iter().map(|g| g.to_string()).collect();
                    s.groups.insert(g.to_string(), all);
                }
            }
            s.derive(&group, &by_head)?;
            if !recursive && s.merge(name).is_none() {
                s.heads_fit(name);
            }
            todo.retain(|n| !group.contains(n));
        }
        Ok(s)
    }

    /// Nothing else looks at what the rules for `name` calculate.
    fn heads_fit(&mut self, name: &str) {
        let Some(types) = self.derived.get(name) else {
            return;
        };
        let aggs = |r: &IrRule, i: usize| r.aggs.get(i).copied().flatten();
        for r in self.rules.get_mut(name).into_iter().flatten() {
            for i in 0..r.head.len() {
                // `rule` knows the type of what this counts.
                if types[i].base == Base::Int && aggs(r, i) != Some(Agg::Distinct) {
                    r.head[i].fits(Some(Base::Int));
                }
            }
        }
    }

    /// What a program declared under this name, also for the one with all rows.
    fn declared(&self, name: &str) -> Option<&Rel> {
        self.rels.get(name.strip_suffix(ALL).unwrap_or(name))
    }

    /// The table for `name`'s facts, unless rules compute it.
    pub fn stored(&self, name: &str) -> Option<&Rel> {
        self.rels.get(name).filter(|r| r.merge.is_none())
    }

    pub fn merge(&self, name: &str) -> Option<(usize, Merge)> {
        self.rels.get(name)?.merge
    }

    /// The positions in `rule`'s body that read `head`'s own group.
    pub fn recursive_atoms(&self, head: &str, rule: &IrRule) -> Vec<usize> {
        let Some(group) = self.groups.get(head) else {
            return Vec::new();
        };
        let own = |l: &L| matches!(l, L::Is(a) if group.contains(&a.rel));
        (0..rule.body.len())
            .filter(|i| own(&rule.body[*i]))
            .collect()
    }

    /// What makes a recursive group meaningful, types aside.
    fn check_group(&self, group: &[&str], by_head: &BTreeMap<&str, Vec<&Rule>>) -> Result<()> {
        let merged = |n: &str| self.merge(n).is_some();
        let rules = || group.iter().flat_map(|n| &by_head[n]);
        // An error is about a rule of the program, if there is one.
        let ours = |r: &&&Rule| nest::is_ours(&r.head.name);
        let theirs = rules().filter(|r| !ours(r));
        for r in theirs.chain(rules().filter(ours)) {
            let name = &r.head.name;
            if let Some(a) = r.head.args.iter().find(|a| a.agg.is_some()) {
                let m = format!(
                    "`{name}` depends on itself, so its rows aren't all known when this is \
                     worked out; for a smallest or largest value, declare it with `merge`"
                );
                return Err(Error::at(a.pos, m));
            }
            for l in &r.body {
                let (Literal::Is(a) | Literal::Not(a)) = l else {
                    continue;
                };
                if !group.contains(&a.name.as_str()) {
                    continue;
                }
                let ours = nest::is_ours(&a.name) || nest::is_ours(name);
                if matches!(l, Literal::Not(_)) {
                    let not = if nest::is_ours(&a.name) { "" } else { "not " };
                    let m = format!(
                        "`{name}` depends on `{not}{}`, which depends on `{name}`: neither \
                         could be worked out first",
                        a.name
                    );
                    return Err(Error::at(a.pos, m));
                }
                if ours && merged(name) != merged(&a.name) {
                    let merges = if merged(name) { name } else { &a.name };
                    let m = format!(
                        "`{merges}` has a `merge` and is still being worked out here, so it \
                         can't be read inside of an `or`: write a rule for each side"
                    );
                    return Err(Error::at(a.pos, m));
                }
                if merged(name) != merged(&a.name) {
                    let (with, without) = if merged(name) {
                        (name, &a.name)
                    } else {
                        (&a.name, name)
                    };
                    let m = format!(
                        "`{with}` and `{without}` depend on each other, and `{with}` has a \
                         `merge`, so `{without}` needs one too: it would keep rows made from \
                         values that are replaced later"
                    );
                    return Err(Error::at(a.pos, m));
                }
            }
        }
        // Relations that can have a row at all.
        let mut started: BTreeSet<&str> = BTreeSet::new();
        loop {
            let waits = |l: &Literal| {
                matches!(l, Literal::Is(a)
                    if group.contains(&a.name.as_str()) && !started.contains(a.name.as_str()))
            };
            let new = rules()
                .find(|r| !started.contains(r.head.name.as_str()) && !r.body.iter().any(waits));
            match new {
                Some(r) => started.insert(&r.head.name),
                None => break,
            };
        }
        let empty = group.iter().filter(|n| !started.contains(*n));
        // Better one that the program names.
        match empty.min_by_key(|n| nest::is_ours(n)) {
            None => Ok(()),
            Some(n) => {
                let m = format!(
                    "every rule for `{n}` needs `{n}` to have rows already, so it is always \
                     empty: add a rule that starts it"
                );
                Err(Error::at(by_head[*n][0].head.pos, m))
            }
        }
    }

    /// Check the rules of one group, after those it reads. Column types come
    /// from the rules that start the recursion, then widen until they are
    /// stable: rules may disagree on which relation's ids a column holds.
    fn derive(&mut self, group: &[&str], by_head: &BTreeMap<&str, Vec<&Rule>>) -> Result<()> {
        let mut out: Vec<Vec<IrRule>> = Vec::new();
        loop {
            let mut changed = false;
            let mut failed = None;
            out.clear();
            for name in group {
                let mut rules = Vec::new();
                for r in &by_head[name] {
                    let waits = |l: &Literal| {
                        matches!(l, Literal::Is(a) if group.contains(&a.name.as_str())
                            && !self.rels.contains_key(&a.name)
                            && !self.derived.contains_key(&a.name))
                    };
                    if r.body.iter().any(waits) {
                        continue;
                    }
                    let mut done = self.rule(r);
                    if let (Ok((_, new, _)), Some(old)) = (&done, self.derived.get(*name)) {
                        let both = new.iter().zip(old).enumerate();
                        let real: Vec<usize> = both
                            .filter(|(_, (n, o))| n.base == Base::Int && o.base == Base::Real)
                            .map(|(i, _)| i)
                            .collect();
                        if !real.is_empty() {
                            done = nest::real_zero(r, &real).map_or(done, |r| self.rule(&r));
                        }
                    }
                    match done {
                        Ok((rule, types, params)) => {
                            rules.push(rule);
                            if !params.is_empty() {
                                let all = self.params.entry(name.to_string()).or_default();
                                add_params(all, params)?;
                            }
                            if self.merge(name).is_none() {
                                changed |= self.widen(types, &r.head)?;
                            }
                        }
                        Err(e) => {
                            failed.get_or_insert(e);
                        }
                    }
                }
                out.push(rules);
            }
            if !changed {
                match failed {
                    Some(e) => return Err(e),
                    None => break,
                }
            }
        }
        for (name, rules) in group.iter().zip(out) {
            for (rule, r) in rules.iter().zip(&by_head[name]) {
                self.check_merge(name, rule, r.head.pos)?;
            }
            self.rules.insert(name.to_string(), rules);
        }
        if let ([name], true) = (group, self.groups.contains_key(group[0])) {
            let merge = self.merge(name).map(|m| m.0);
            let merge = merge.map(|m| (m, self.rels[*name].cols[m].ty.base));
            if let Some(rules) = one_step(&self.rules[*name], name, merge) {
                self.rules.insert(name.to_string(), rules);
            }
        }
        Ok(())
    }

    /// Fit a rule's column types into its relation's. Returns whether those
    /// changed.
    fn widen(&mut self, types: Vec<Type>, head: &Atom) -> Result<bool> {
        let name = head.name.as_str();
        let Some(old) = self.derived.get_mut(name) else {
            self.derived.insert(name.to_string(), types);
            return Ok(true);
        };
        let mut changed = false;
        for (i, (a, b)) in old.iter_mut().zip(types).enumerate() {
            if a.base != b.base {
                let (a, b) = (a.show(), b.show());
                let m = match &head.args[i].term {
                    Term::Var(v) if nest::is_ours(name) => {
                        format!("`{v}` is {b} on one side of `{name}`, but {a} on another")
                    }
                    _ => {
                        let i = i + 1;
                        format!("column {i} of `{name}` is {b} here, but {a} in another rule")
                    }
                };
                return Err(Error::at(head.pos, m));
            }
            if a.of.is_some() && a.of != b.of {
                a.of = None;
                changed = true;
            }
        }
        Ok(changed)
    }

    /// Inside its own recursion, a `min` is read before it is final. That is
    /// safe only where a smaller value can't undo what a larger one allowed:
    /// passed on to another `min`, or tested with `<`.
    fn check_merge(&self, head: &str, rule: &IrRule, pos: Pos) -> Result<()> {
        for i in self.recursive_atoms(head, rule) {
            let L::Is(a) = &rule.body[i] else { continue };
            let (Some((col, how)), Some((out, out_how))) = (self.merge(&a.rel), self.merge(head))
            else {
                continue;
            };
            let Some(t) = &a.args[col] else { continue };
            let (below, above) = match how {
                Merge::Min => ([Op::Lt, Op::Le], [Op::Gt, Op::Ge]),
                Merge::Max => ([Op::Gt, Op::Ge], [Op::Lt, Op::Le]),
            };
            let ok = match t {
                T::Var(v) => {
                    let mut seen = 0;
                    for l in &rule.body {
                        if let L::Is(a) | L::Not(a) = l {
                            seen += a.args.iter().flatten().filter(|t| t.has(v)).count();
                        }
                    }
                    let tests = rule.body.iter().all(|l| match l {
                        L::Cmp(op, a, b) => match (a.has(v), b.has(v)) {
                            (false, false) => true,
                            (true, false) => rises(a, v) && below.contains(op),
                            (false, true) => rises(b, v) && above.contains(op),
                            (true, true) => false,
                        },
                        _ => true,
                    });
                    let head = rule
                        .head
                        .iter()
                        .enumerate()
                        .all(|(i, t)| !t.has(v) || (i == out && how == out_how && rises(t, v)));
                    seen == 1 && tests && head
                }
                _ => false,
            };
            if !ok {
                let name = match t {
                    T::Var(v) => format!("`{v}`"),
                    _ => "this value".to_string(),
                };
                let m = format!(
                    "`{}` is still being worked out here, and {name} may change to a {} one. \
                     So it can only be passed on to `{head}`'s {} column, with something added \
                     or subtracted, or multiplied by a positive number, or be tested with `{}` or `{}`",
                    a.rel,
                    if how == Merge::Min {
                        "smaller"
                    } else {
                        "larger"
                    },
                    how.name(),
                    below[0].sql(),
                    below[1].sql()
                );
                return Err(Error::at(pos, m));
            }
        }
        Ok(())
    }

    fn rule(&self, r: &Rule) -> Result<(IrRule, Vec<Type>, BTreeMap<String, Base>)> {
        let mut head = Vec::new();
        for a in &r.head.args {
            if a.column.is_some() {
                return Err(Error::at(
                    a.pos,
                    "a rule's head takes its columns by position",
                ));
            }
            head.push(match &a.term {
                Term::Any if a.agg == Some(Agg::Count) => T::Const(Value::Int(1)),
                Term::Any => return Err(Error::at(a.pos, "`_` can't be used in a rule's head")),
                Term::Const(Value::Null) => {
                    return Err(Error::at(a.pos, "a rule can't produce null"))
                }
                t => term(t),
            });
        }
        let (mut rule, mut env) = self.body(head, &r.body)?;
        let declared = self.declared(&r.head.name);
        if let Some(rel) = declared {
            for ((t, c), a) in rule.head.iter_mut().zip(&rel.cols).zip(&r.head.args) {
                env.place(t, &c.ty, a.pos, &|| format!("{}.{}", rel.name, c.name))?;
            }
        }
        let ours = nest::is_ours(&r.head.name);
        if let Some(p) = env.params.keys().next().filter(|_| !ours) {
            return Err(no_param(p, r.head.pos));
        }
        if r.head.args.iter().any(|a| a.agg.is_some()) {
            rule.aggs = r.head.args.iter().map(|a| a.agg).collect();
        }
        let mut types = Vec::new();
        for (t, a) in rule.head.iter().zip(&r.head.args) {
            let ty = match t {
                T::Var(v) => env.vars.get(v).cloned().ok_or_else(|| unbound(v, a.pos))?,
                T::Const(v) => Type::plain(Base::of(v).unwrap_or(Base::Int)),
                T::Param(p) if ours => match env.params.get(p) {
                    Some(base) => Type::plain(*base),
                    None => {
                        let m = format!("can't tell the type of `${p}` here");
                        return Err(Error::at(a.pos, m));
                    }
                },
                T::Param(p) => {
                    let m = format!("`${p}`: a stored rule can't use a parameter");
                    return Err(Error::at(a.pos, m));
                }
                T::Calc(..) | T::Call(..) | T::As(..) | T::Fits(..) | T::Test(_) => {
                    Type::plain(env.settle(t, a.pos)?)
                }
            };
            types.push(match a.agg {
                None | Some(Agg::Min | Agg::Max | Agg::Nth(_)) => ty,
                Some(Agg::Count | Agg::Distinct) => Type::plain(Base::Int),
                Some(Agg::Sum) if ty.base.numeric() => Type::plain(ty.base),
                Some(Agg::Avg) if ty.base.numeric() => Type::plain(Base::Real),
                Some(agg @ (Agg::Sum | Agg::Avg)) => {
                    let word = if agg == Agg::Sum { "sum" } else { "avg" };
                    let m = format!("`{word}` needs numbers, not {}", ty.base.name());
                    return Err(Error::at(a.pos, m));
                }
            });
        }
        for (t, a) in rule.head.iter_mut().zip(&r.head.args) {
            // The type of the column is that of the count or average.
            if matches!(a.agg, Some(Agg::Distinct | Agg::Avg)) {
                t.fits(env.base(t));
            }
        }
        if let Some(rel) = declared {
            types = rel.cols.iter().map(|c| c.ty.clone()).collect();
        }
        Ok((rule, types, env.params))
    }

    /// Add the parameters in the brackets of `rule`, which are relations by now.
    fn bracket_params(&self, rule: &IrRule, env: &mut Env) -> Result<()> {
        let mut open = vec![rule];
        let mut seen = BTreeSet::new();
        while let Some(r) = open.pop() {
            for l in &r.body {
                let (L::Is(a) | L::Not(a)) = l else { continue };
                if nest::is_ours(&a.rel) && seen.insert(&a.rel) {
                    if let Some(params) = self.params.get(&a.rel) {
                        add_params(&mut env.params, params.clone())?;
                    }
                    open.extend(self.rules.get(&a.rel).into_iter().flatten());
                }
            }
        }
        Ok(())
    }

    /// The answer has a column for each named variable, in the order written.
    pub fn query(&self, body: &[Literal], ask: &Ask) -> Result<Query> {
        self.query_for(body, ask, &|v| !v.starts_with('_'))
    }

    /// With a column for each variable that `show` accepts.
    pub fn query_for(
        &self,
        body: &[Literal],
        ask: &Ask,
        show: &dyn Fn(&str) -> bool,
    ) -> Result<Query> {
        let mut body = body.to_vec();
        read_all(&self.both, &mut body);
        self.query_all(&body, ask, show).map_err(plain_names)
    }

    /// A constraint's body, with a column for each variable, also for those with a `_`.
    pub fn denial(&self, body: &[Literal]) -> Result<Query> {
        let mut body = body.to_vec();
        read_all(&self.both, &mut body);
        let all = self.query_all(&body, &Ask::default(), &|_| true);
        all.map_err(plain_names)
    }

    fn query_all(&self, body: &[Literal], ask: &Ask, show: &dyn Fn(&str) -> bool) -> Result<Query> {
        let mut columns: Vec<String> = Vec::new();
        for l in body {
            let terms: Vec<&Term> = match l {
                Literal::Is(a) => a.args.iter().map(|a| &a.term).collect(),
                Literal::Compare(Op::Eq, a, b, _) => vec![a, b],
                _ => continue,
            };
            for t in terms {
                if let Term::Var(v) = t {
                    if show(v) && !columns.contains(v) {
                        columns.push(v.clone());
                    }
                }
            }
        }
        let head = columns.iter().cloned().map(T::Var).collect();
        let mut order: Vec<(usize, bool)> = Vec::new();
        for s in &ask.order {
            let at = columns.iter().position(|c| *c == s.column);
            let at = at.ok_or_else(|| {
                let m = format!("`{}` isn't a column of the answer", s.column);
                Error::at(s.pos, m)
            })?;
            if order.iter().any(|o| o.0 == at) {
                let m = format!("`{}` is there twice", s.column);
                return Err(Error::at(s.pos, m));
            }
            order.push((at, s.down));
        }
        let (rule, mut env) = self.body(head, body)?;
        self.bracket_params(&rule, &mut env)?;
        if ask.offset.is_some() && !columns.is_empty() && order.is_empty() {
            return Err(Error::new(
                "`offset` needs `order by`: without an order, it could leave out other rows \
                 each time",
            ));
        }
        let mut number = |word: &str, t: &Option<Term>| match t {
            None => Ok(None),
            Some(_) if columns.is_empty() => Err(Error::new(
                "without a named variable the answer is yes or no, so there is nothing to limit",
            )),
            Some(Term::Const(Value::Int(n))) if *n >= 0 => Ok(Some(T::Const(Value::Int(*n)))),
            Some(Term::Param(p)) => {
                let base = env.params.entry(p.clone()).or_insert(Base::Int);
                if *base != Base::Int {
                    let m = format!(
                        "`${p}` is {} elsewhere, but `{word}` needs an int",
                        base.name()
                    );
                    return Err(Error::new(m));
                }
                Ok(Some(T::Param(p.clone())))
            }
            Some(_) => Err(no_number(word)),
        };
        let limit = number("limit", &ask.limit)?;
        let offset = number("offset", &ask.offset)?;
        let types = rule
            .head
            .iter()
            .zip(&columns)
            .map(|(t, c)| {
                env.base(t).ok_or_else(|| {
                    Error::new(format!("can't tell the type of `{c}` in this query"))
                })
            })
            .collect::<Result<_>>()?;
        Ok(Query {
            rule,
            columns,
            types,
            order,
            limit,
            offset,
            params: env.params,
        })
    }

    fn body(&self, mut head: Vec<T>, body: &[Literal]) -> Result<(IrRule, Env)> {
        let mut lits: Vec<(L, Pos)> = Vec::new();
        for l in body {
            lits.push(match l {
                Literal::Is(a) if a.name == MATCH => (L::Is(matching(a)?), a.pos),
                Literal::Not(a) if a.name == MATCH => (L::Not(matching(a)?), a.pos),
                Literal::Is(a) => (L::Is(self.atom(a)?), a.pos),
                Literal::Not(a) => (L::Not(self.atom(a)?), a.pos),
                Literal::Compare(op, a, b, pos) => {
                    let (a, b) = compared(a, b, *pos)?;
                    (L::Cmp(*op, a, b), *pos)
                }
                // `flatten` left only comparisons in there.
                Literal::Kind(_, _, pos) | Literal::There(_, pos) => return Err(lost(*pos)),
                Literal::Group(_, g) => return Err(lost(g.pos)),
                Literal::Top(t) => return Err(lost(t.pos)),
                Literal::Without(_, pos) | Literal::Or(_, pos) => {
                    let yes = T::Const(Value::Bool(true));
                    let test = T::Test(Box::new(test(l)?));
                    (L::Cmp(Op::Eq, test, yes), *pos)
                }
            });
        }

        // For errors about what is no longer a condition of its own.
        let start = lits.first().map_or(Pos::default(), |l| l.1);
        // Only a zero that is written there. One that a variable or parameter stands for is
        // like one from a row: then the calculation has no value.
        no_zero(&head, start)?;
        for (l, pos) in &lits {
            match l {
                L::Is(a) | L::Not(a) => no_zero(a.args.iter().flatten(), *pos)?,
                L::Cmp(_, a, b) => no_zero([a, b], *pos)?,
            }
        }
        let width = head.len();
        let mut selves: Vec<Pos> = Vec::new();
        // `X = Y` names one value twice, so keep only `Y`.
        let both = |l: &L| matches!(l, L::Cmp(Op::Eq, T::Var(_), T::Var(_)));
        while let Some(i) = lits.iter().position(|(l, _)| both(l)) {
            let (L::Cmp(_, T::Var(x), y), pos) = lits.remove(i) else {
                continue;
            };
            // It still needs a value: checked with the head, once it is known which
            // variables have one.
            head.push(y.clone());
            selves.push(pos);
            if y != T::Var(x.clone()) {
                replace(&mut head, &mut lits, &x, &y);
            }
        }

        let mut env = Env::default();
        for (l, pos) in &mut lits {
            if let L::Is(a) = l {
                self.place_atom(a, &mut env, *pos)?;
            }
        }

        // `X = 2` puts the value in X's place, once X's columns have given it
        // a type: on a `real` column it becomes 2.0 everywhere.
        let one = |l: &L| matches!(l, L::Cmp(Op::Eq, T::Var(_), t) | L::Cmp(Op::Eq, t, T::Var(_)) if t.fixed());
        while let Some(i) = lits.iter().position(|(l, _)| one(l)) {
            let (L::Cmp(_, T::Var(x), mut to) | L::Cmp(_, mut to, T::Var(x)), pos) = lits.remove(i)
            else {
                continue;
            };
            if let Some(ty) = env.vars.remove(&x) {
                env.place(&mut to, &ty, pos, &|| format!("`{x}`"))?;
            }
            replace(&mut head, &mut lits, &x, &to);
        }

        // `X = Y + 1` likewise, unless a column already gives X its value:
        // then it is a condition.
        let sum = |l: &L| match l {
            L::Cmp(Op::Eq, T::Var(x), t @ (T::Calc(..) | T::Call(..)))
            | L::Cmp(Op::Eq, t @ (T::Calc(..) | T::Call(..)), T::Var(x))
                if !env.vars.contains_key(x) && !t.has(x) =>
            {
                Some((x.clone(), t.clone()))
            }
            _ => None,
        };
        while let Some((i, (x, to))) = lits
            .iter()
            .enumerate()
            .find_map(|(i, (l, _))| Some((i, sum(l)?)))
        {
            let (_, pos) = lits.remove(i);
            replace(&mut head, &mut lits, &x, &to);
            // `Y = X + X, Z = Y + Y` and so on would soon fill the memory.
            let long = |t: &T| {
                let (levels, parts) = t.size();
                levels > DEEP || parts > MOST_PARTS
            };
            let any = |l: &L| match l {
                L::Is(a) | L::Not(a) => a.args.iter().flatten().any(long),
                L::Cmp(_, a, b) => long(a) || long(b),
            };
            if head.iter().any(long) || lits.iter().any(|(l, _)| any(l)) {
                return Err(Error::at(pos, TOO_DEEP));
            }
            // X may not be used, but it still needs a value, and so do those it is made from.
            head.push(to.clone());
            selves.push(pos);
            let mut divisors = Vec::new();
            to.divisors(&mut divisors);
            for d in divisors {
                lits.push((L::Cmp(Op::Ne, d, T::Const(Value::Int(0))), pos));
            }
        }

        self.find_searches(&mut lits, &mut env)?;

        let missing = |t: &T, env: &Env| {
            let mut out = None;
            t.each_var(&mut |v| {
                if !env.vars.contains_key(v) {
                    out.get_or_insert(v.to_string());
                }
            });
            out
        };
        for (l, pos) in &mut lits {
            match l {
                L::Is(_) => {}
                L::Not(a) => {
                    for t in a.args.iter().flatten() {
                        if let Some(v) = missing(t, &env) {
                            let m = format!(
                                "`{v}` appears only under `not`: use `_` for \"any value\", \
                                 or bind it in another condition"
                            );
                            return Err(Error::at(*pos, m));
                        }
                    }
                    self.place_atom(a, &mut env, *pos)?;
                }
                L::Cmp(op, a, b) => {
                    for t in [&*a, &*b] {
                        if let Some(v) = missing(t, &env) {
                            return Err(unbound(&v, *pos));
                        }
                    }
                    match (&mut *a, &*b) {
                        (T::Test(t), T::Const(Value::Bool(true))) => env.compare_all(t)?,
                        _ => env.compare(*op, a, b, *pos)?,
                    }
                }
            }
        }
        for (i, t) in head.iter().enumerate() {
            let own = i.checked_sub(width).map(|i| selves[i]);
            let pos = own.unwrap_or_else(|| lits.first().map_or(start, |l| l.1));
            if let Some(v) = missing(t, &env) {
                return Err(unbound(&v, pos));
            }
            if matches!(t, T::Calc(..) | T::Call(..)) {
                env.settle(t, pos)?;
            }
        }
        head.truncate(width);
        // A division by zero has no value, so nothing matches there. Tested
        // for the whole rule, because under `not` it would otherwise match.
        let mut divisors = Vec::new();
        let mut terms: Vec<&mut T> = head.iter_mut().collect();
        for (l, _) in &mut lits {
            match l {
                L::Is(a) | L::Not(a) => terms.extend(a.args.iter_mut().flatten()),
                L::Cmp(_, a, b) => terms.extend([a, b]),
            }
        }
        for t in terms {
            // In this order: a divisor may hold a division too.
            env.by_type(t);
            t.divisors(&mut divisors);
        }
        // An int is looked at when it comes out, but a date would pass for one.
        for t in &mut head {
            let base = env.base(t);
            if base != Some(Base::Int) {
                t.fits(base);
            }
        }
        for d in divisors {
            // A known zero gets a test too, which never holds.
            let fine = matches!(d, T::Const(_)) && !zero(&d);
            let test = L::Cmp(Op::Ne, d, T::Const(Value::Int(0)));
            if !fine && !lits.iter().any(|(l, _)| *l == test) {
                lits.push((test, Pos::default()));
            }
        }
        for (l, _) in &mut lits {
            let terms: Vec<&mut T> = match l {
                L::Is(a) | L::Not(a) => a.args.iter_mut().flatten().collect(),
                L::Cmp(_, a, b) => vec![a, b],
            };
            for t in terms {
                t.fits(env.base(t));
            }
        }
        let body = lits.into_iter().map(|(l, _)| l).collect();
        let aggs = Vec::new();
        Ok((IrRule { head, body, aggs }, env))
    }

    /// Turn each `match` into an atom that gives the rowid and the score of the
    /// texts it finds, and join that to the atom that has the text.
    fn find_searches(&self, lits: &mut [(L, Pos)], env: &mut Env) -> Result<()> {
        for n in 0..lits.len() {
            let pos = lits[n].1;
            let (L::Is(a) | L::Not(a)) = &lits[n].0 else {
                continue;
            };
            if a.rel != MATCH {
                continue;
            }
            let (text, words, score) = (a.args[0].clone(), a.args[1].clone(), a.args[2].clone());
            let words = match words {
                Some(t @ (T::Const(Value::Text(_)) | T::Param(_))) => t,
                Some(T::Const(_)) => {
                    return Err(Error::at(
                        pos,
                        "`match` needs the words to look for as text",
                    ))
                }
                _ => {
                    let m = "`match` needs to know the words before it starts: give a text, or \
                             a parameter such as `$words`";
                    return Err(Error::at(pos, m));
                }
            };
            if let T::Const(Value::Text(s)) = &words {
                search::check(s).map_err(|e| Error::at(pos, e.message))?;
            }
            env.place(&mut words.clone(), &Type::plain(Base::Text), pos, &|| {
                "what `match` looks for".into()
            })?;
            let mut other = None;
            let mut found = None;
            for (i, (l, _)) in lits.iter().enumerate() {
                let L::Is(a) = l else { continue };
                let Some(rel) = self.stored(&a.rel) else {
                    continue;
                };
                for (c, col) in rel.cols.iter().enumerate() {
                    if a.args[c] != text {
                        continue;
                    }
                    if rel.search.contains(&c) {
                        found.get_or_insert((i, rel, col));
                    } else {
                        other.get_or_insert((rel, col));
                    }
                }
            }
            let Some((at, rel, col)) = found else {
                let m = match other {
                    Some((r, c)) => format!(
                        "`match` can't look into {0}.{1}: add `search {1}` to the declaration \
                         of `{0}`",
                        r.name, c.name
                    ),
                    None => "`match` needs a text that comes straight from a relation, in the \
                             same rule or query, from a column declared with `search`"
                        .to_string(),
                };
                return Err(Error::at(pos, m));
            };
            let atom = Search {
                rel: rel.name.clone(),
                col: col.name.clone(),
                words,
            };
            let width = rel.cols.len();
            let row = T::Var(format!("#row{at}"));
            env.place(&mut row.clone(), &Type::plain(Base::Int), pos, &String::new)?;
            if let L::Is(a) = &mut lits[at].0 {
                a.args.truncate(width);
                a.args.push(Some(row.clone()));
            }
            if let L::Is(a) | L::Not(a) = &mut lits[n].0 {
                a.rel = atom.atom();
                a.args = vec![Some(row), score];
            }
        }
        Ok(())
    }

    /// The rows to change: those of the first atom, for each match. For an
    /// `update`, `a` has a name or a value for each column of the key, and one
    /// for each column to change.
    pub fn change(&self, a: &Atom, body: &[Literal], update: bool) -> Result<Change> {
        let mut body = body.to_vec();
        read_all(&self.both, &mut body);
        self.change_facts(a, &body, update).map_err(plain_names)
    }

    /// Only facts can change, but `body` reads all rows.
    fn change_facts(&self, a: &Atom, body: &[Literal], update: bool) -> Result<Change> {
        let Some(rel) = self.stored(&a.name) else {
            let m = if self.rels.contains_key(&a.name) || self.rules.contains_key(&a.name) {
                format!("`{}` comes from rules: change the facts they read", a.name)
            } else {
                format!("unknown relation `{}`", a.name)
            };
            return Err(Error::at(a.pos, m));
        };
        if let Some(a) = a.args.iter().find(|a| a.agg.is_some()) {
            return Err(Error::at(a.pos, "sums and counts go in a rule's head"));
        }
        let all = self.atom(a)?;
        let mut target = a.clone();
        let (mut cols, mut head) = (Vec::new(), Vec::new());
        if update {
            for (i, t) in all.args.iter().enumerate() {
                if let (Some(t), false) = (t, rel.key.contains(&i)) {
                    cols.push(i);
                    head.push(t.clone());
                }
            }
            let named = a.args.iter().any(|a| a.column.is_some());
            let mut i = 0;
            target.args.retain_mut(|arg| {
                let col = match &arg.column {
                    Some(c) => rel.cols.iter().position(|x| x.name == *c),
                    None => Some(i),
                };
                i += 1;
                let key = col.is_some_and(|c| rel.key.contains(&c));
                if !key {
                    arg.term = Term::Any;
                }
                key || !named
            });
        }
        let mut lits = vec![Literal::Is(target)];
        lits.extend(body.iter().cloned());
        let (mut rule, mut env) = self.body(head, &lits)?;
        self.bracket_params(&rule, &mut env)?;
        for (t, i) in rule.head.iter_mut().zip(&cols) {
            let c = &rel.cols[*i];
            if *t != T::Const(Value::Null) {
                env.place(t, &c.ty, a.pos, &|| format!("{}.{}", rel.name, c.name))?;
            } else if !c.nullable {
                return Err(Error::at(
                    a.pos,
                    format!("{}.{} needs a value", rel.name, c.name),
                ));
            }
        }
        // Those that only say what is new in a column that may be empty.
        let new = |a: &&Arg| matches!(a.term, Term::Param(_));
        let mut fixed = Vec::new();
        body.iter().for_each(|l| nest::params(l, &mut fixed));
        a.args
            .iter()
            .filter(|a| !new(a))
            .for_each(|a| nest::params_of(&a.term, &mut fixed));
        for l in &rule.body {
            let (L::Is(a) | L::Not(a)) = l else { continue };
            fixed.extend(self.params.get(&a.rel).into_iter().flat_map(|p| p.keys()));
        }
        let mut empty = BTreeSet::new();
        for (n, arg) in a.args.iter().enumerate().filter(|(_, a)| new(a)) {
            let Term::Param(p) = &arg.term else { continue };
            let i = match &arg.column {
                Some(c) => rel.cols.iter().position(|x| x.name == *c),
                None => Some(n),
            };
            match i.is_some_and(|i| rel.cols[i].nullable && !rel.key.contains(&i)) {
                true => drop(empty.insert(p.clone())),
                false => fixed.push(p),
            }
        }
        empty.retain(|p| update && !fixed.contains(&p));
        Ok(Change {
            empty,
            rel: rel.clone(),
            pos: a.pos,
            alone: body.is_empty(),
            rule,
            cols,
            params: env.params,
        })
    }

    /// The stored relations a rule reads, directly or through others.
    pub fn sources(&self, rule: &IrRule) -> BTreeSet<&str> {
        let mut out = BTreeSet::new();
        let mut open: Vec<&IrRule> = vec![rule];
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        while let Some(r) = open.pop() {
            for l in &r.body {
                let (L::Is(a) | L::Not(a)) = l else { continue };
                if let Some(rel) = self.stored(&a.rel) {
                    out.insert(rel.name.as_str());
                } else if let Some((name, rules)) = self.rules.get_key_value(&a.rel) {
                    if seen.insert(name) {
                        open.extend(rules);
                    }
                }
            }
        }
        out
    }

    /// Give every column of the atom's relation a slot.
    fn atom(&self, a: &Atom) -> Result<IrAtom> {
        let rel = self.declared(&a.name);
        let width = match (rel, self.derived.get(&a.name)) {
            (Some(r), _) => r.cols.len(),
            (_, Some(d)) => d.len(),
            _ => {
                let m = format!(
                    "unknown relation `{}`: declare it with `.rel`, or define it with a rule",
                    a.name
                );
                return Err(Error::at(a.pos, m));
            }
        };
        let mut args: Vec<Option<T>> = vec![None; width];
        let mut given = BTreeSet::new();
        let named = a.args.iter().any(|a| a.column.is_some());
        if !named && a.args.len() != width {
            let m = format!(
                "`{}` has {width} columns, but {} are given{}",
                a.name,
                a.args.len(),
                if rel.is_some() {
                    "; name the columns to use only some of them"
                } else {
                    ""
                }
            );
            return Err(Error::at(a.pos, m));
        }
        for (i, arg) in a.args.iter().enumerate() {
            let i = match (&arg.column, rel) {
                (None, _) => i,
                (Some(c), Some(r)) => {
                    r.cols.iter().position(|x| x.name == *c).ok_or_else(|| {
                        let names: Vec<&str> = r.cols.iter().map(|c| c.name.as_str()).collect();
                        let m = format!(
                            "`{}` has no column `{c}`; it has {}",
                            a.name,
                            names.join(", ")
                        );
                        Error::at(arg.pos, m)
                    })?
                }
                (Some(_), None) => {
                    let m = format!(
                        "`{}` comes from rules; give its columns by position",
                        a.name
                    );
                    return Err(Error::at(arg.pos, m));
                }
            };
            if !given.insert(i) {
                return Err(Error::at(arg.pos, "this column is given twice"));
            }
            args[i] = match &arg.term {
                Term::Any => None,
                Term::Const(Value::Null) if !rel.is_some_and(|r| r.cols[i].nullable) => {
                    return Err(Error::at(arg.pos, "this column is never null"));
                }
                t => Some(term(t)),
            };
        }
        Ok(IrAtom {
            rel: a.name.clone(),
            args,
        })
    }

    fn place_atom(&self, a: &mut IrAtom, env: &mut Env, pos: Pos) -> Result<()> {
        let name = a.rel.clone();
        if name == MATCH || Search::of(&name).is_some() {
            // The score. The rest has its types already, or gets them later.
            if let Some(Some(t)) = a.args.last_mut() {
                let ty = Type::plain(Base::Real);
                env.place(t, &ty, pos, &|| "the score of a `match`".into())?;
            }
            return Ok(());
        }
        let rel = self.declared(&name);
        for (i, slot) in a.args.iter_mut().enumerate() {
            let Some(t) = slot else { continue };
            if *t == T::Const(Value::Null) {
                continue;
            }
            let ty = match rel {
                Some(r) => &r.cols[i].ty,
                None => &self.derived[&name][i],
            };
            let place = || match rel {
                Some(r) => format!("{}.{}", r.name, r.cols[i].name),
                None => format!("column {} of {name}", i + 1),
            };
            env.place(t, ty, pos, &place)?;
        }
        Ok(())
    }
}

/// How a program writes a search: `match(Text, Words)`, or with a score.
pub(crate) const MATCH: &str = "match";

/// The text, the words, and the score or nothing.
fn matching(a: &Atom) -> Result<IrAtom> {
    if a.args.iter().any(|a| a.column.is_some()) || !(2..=3).contains(&a.args.len()) {
        let m = "write `match(Text, \"some words\")`, or `match(Text, \"some words\", Score)`";
        return Err(Error::at(a.pos, m));
    }
    let mut args = Vec::new();
    for arg in &a.args {
        args.push(match &arg.term {
            Term::Const(Value::Null) => {
                return Err(Error::at(arg.pos, "this is never null"));
            }
            Term::Any if args.len() < 2 => {
                return Err(Error::at(arg.pos, "`match` needs a value here, not `_`"));
            }
            Term::Any => None,
            t => Some(term(t)),
        });
    }
    args.resize(3, None);
    Ok(IrAtom {
        rel: MATCH.to_string(),
        args,
    })
}

/// Whether `t` grows with `var`: `V + W`, `V - W` and `V * 2` do, `W - V`
/// doesn't, and `V * W` might not.
fn rises(t: &T, var: &str) -> bool {
    match t {
        T::Var(v) => v == var,
        T::Calc(Arith::Add, a, b) => {
            let part = |t: &T| !t.has(var) || rises(t, var);
            t.has(var) && part(a) && part(b)
        }
        T::Calc(Arith::Sub, a, b) => rises(a, var) && !b.has(var),
        T::Calc(Arith::Mul, a, b) => {
            (rises(a, var) && positive(b)) || (positive(a) && rises(b, var))
        }
        T::Calc(Arith::Div, a, b) => rises(a, var) && positive(b),
        T::As(_, t) | T::Fits(_, t) => rises(t, var),
        _ => false,
    }
}

fn positive(t: &T) -> bool {
    match t {
        T::Const(Value::Int(i)) => *i > 0,
        T::Const(Value::Real(r)) => *r > 0.0,
        _ => false,
    }
}

fn no_param(p: &str, pos: Pos) -> Error {
    let m = format!("`${p}`: a stored rule can't use a parameter; pass it in the query");
    Error::at(pos, m)
}

fn add_params(all: &mut BTreeMap<String, Base>, more: BTreeMap<String, Base>) -> Result<()> {
    for (p, base) in more {
        let old = *all.entry(p.clone()).or_insert(base);
        if old != base {
            let m = format!("`${p}` is used as {} and as {}", old.name(), base.name());
            return Err(Error::new(m));
        }
    }
    Ok(())
}

/// Which relations the rules read, if some have brackets.
struct Uses(BTreeMap<String, BTreeSet<String>>);

impl Uses {
    fn new(rules: &[Rule]) -> Uses {
        let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        if rules.iter().any(|r| r.body.iter().any(nest::is_bracket)) {
            for r in rules {
                let reads = r.body.iter().flat_map(Literal::atoms);
                let reads = reads.map(|a| a.name.clone());
                out.entry(r.head.name.clone()).or_default().extend(reads);
            }
        }
        Uses(out)
    }

    /// Those that read what `r` gives, directly or through others.
    fn later(&self, r: &Rule) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        if !r.body.iter().any(nest::is_bracket) {
            return out;
        }
        out.insert(r.head.name.clone());
        loop {
            let before = out.len();
            for (name, reads) in &self.0 {
                if !out.contains(name) && !reads.is_disjoint(&out) {
                    out.insert(name.clone());
                }
            }
            if out.len() == before {
                return out;
            }
        }
    }
}

/// Every derived relation that each one reads, directly or through others.
fn reach<'a>(by_head: &BTreeMap<&'a str, Vec<&'a Rule>>) -> BTreeMap<&'a str, BTreeSet<&'a str>> {
    let mut out = BTreeMap::new();
    for name in by_head.keys() {
        let mut seen = BTreeSet::new();
        let mut open = vec![*name];
        while let Some(n) = open.pop() {
            for l in by_head[n].iter().flat_map(|r| &r.body) {
                if let Literal::Is(a) | Literal::Not(a) = l {
                    if by_head.contains_key(a.name.as_str()) && seen.insert(a.name.as_str()) {
                        open.push(&a.name);
                    }
                }
            }
        }
        out.insert(*name, seen);
    }
    out
}

fn replace(head: &mut [T], body: &mut [(L, Pos)], var: &str, to: &T) {
    head.iter_mut().for_each(|t| subst(t, var, to));
    for (l, _) in body {
        subst_body(std::slice::from_mut(l), var, to);
    }
}

fn unbound(var: &str, pos: Pos) -> Error {
    let m = format!("`{var}` has no value: use it in a condition that isn't under `not`");
    Error::at(pos, m)
}

/// The two sides of a comparison.
fn compared(a: &Term, b: &Term, pos: Pos) -> Result<(T, T)> {
    for t in [a, b] {
        match t {
            Term::Any => return Err(Error::at(pos, "`_` can't be compared")),
            Term::Const(Value::Null) => {
                return Err(Error::at(
                    pos,
                    "`null` can't be compared; write it as a column's value, as in rel(col: null)",
                ))
            }
            _ => {}
        }
    }
    Ok((term(a), term(b)))
}

/// An error for `1 / 0`, written like that.
fn no_zero<'a>(terms: impl IntoIterator<Item = &'a T>, pos: Pos) -> Result<()> {
    let mut divisors = Vec::new();
    terms.into_iter().for_each(|t| t.divisors(&mut divisors));
    match divisors.iter().any(zero) {
        true => Err(Error::at(pos, "this divides by zero")),
        false => Ok(()),
    }
}

fn test(l: &Literal) -> Result<Test> {
    let all = |of: &[Literal]| of.iter().map(test).collect::<Result<Vec<Test>>>();
    Ok(match l {
        Literal::Compare(op, a, b, pos) => {
            let (a, b) = compared(a, b, *pos)?;
            no_zero([&a, &b], *pos)?;
            Test::Cmp(*op, a, b, *pos)
        }
        Literal::Without(inside, _) => Test::Not(Box::new(Test::All(all(inside)?))),
        Literal::Or(sides, _) => {
            let sides = sides.iter().map(|s| Ok(Test::All(all(s)?)));
            Test::Any(sides.collect::<Result<_>>()?)
        }
        Literal::Kind(_, _, pos) | Literal::There(_, pos) => return Err(lost(*pos)),
        Literal::Group(_, g) => return Err(lost(g.pos)),
        Literal::Top(t) => return Err(lost(t.pos)),
        Literal::Is(a) | Literal::Not(a) => {
            // A mistake of ours: this would be left out.
            let m = format!("`{}` got lost in a bracket", a.name);
            return Err(Error::at(a.pos, m));
        }
    })
}

/// `things.rs` should have replaced it.
fn lost(pos: Pos) -> Error {
    Error::at(pos, "a lookup or a count can't stand here")
}

/// Not for `_`, which callers handle first.
fn term(t: &Term) -> T {
    match t {
        Term::Var(v) => T::Var(v.clone()),
        Term::Any => T::Const(Value::Null),
        Term::Const(v) => T::Const(v.clone()),
        Term::Param(p) => T::Param(p.clone()),
        Term::Calc(op, a, b) => T::Calc(*op, Box::new(term(a)), Box::new(term(b))),
        Term::Call(f, args) => T::Call(*f, args.iter().map(term).collect()),
        // `things.rs` looks at all of a program. This would be a mistake of ours, and nothing
        // has this name.
        Term::At(_) | Term::Dot(..) | Term::Of(_) => T::Var("a lookup".into()),
    }
}
