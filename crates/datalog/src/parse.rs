// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Text to syntax tree. Each statement comes back with its source text, which
//! is what the catalog stores.

use std::collections::BTreeSet;

use crate::ast::{
    Agg, Arg, Arith, Ask, Assign, Atom, Column, Func, Gone, Group, Item, Literal, Merge, Op, Path,
    Pattern, Relation, RowCheck, Rule, Shape, Sort, Statement, Term, Top, Value,
};
use crate::check::Base;
use crate::error::{Error, Pos, Result};
use crate::types;

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Word(String),
    Var(String),
    Any,
    Param(String),
    Const(Value),
    Sym(&'static str),
    /// The one in `E.pay`, which goes on with a name at once.
    Dot,
    End,
}

impl Tok {
    fn show(&self) -> String {
        match self {
            Tok::Word(s) | Tok::Var(s) => format!("`{s}`"),
            Tok::Any => "`_`".into(),
            Tok::Param(s) => format!("`${s}`"),
            Tok::Const(v) => format!("`{v}`"),
            Tok::Sym(s) => format!("`{s}`"),
            Tok::Dot => "`.`".into(),
            Tok::End => "the end of the text".into(),
        }
    }
}

struct Lexed {
    tok: Tok,
    pos: Pos,
    start: usize,
    end: usize,
}

const SYMBOLS: [&str; 24] = [
    ":-", ":=", "?-", "!=", "<=", ">=", "(", ")", ",", ":", ".", "?", "=", "<", ">", "[", "]", "+",
    "-", "*", "/", "{", "}", "|",
];

/// Symbols that belong to other dialects or to later versions.
fn hint(rest: &str) -> String {
    for (s, h) in [
        ("\\+", "write `not` instead of `\\+`"),
        ("\\=", "write `!=` instead of `\\=`"),
        ("=<", "write `<=` instead of `=<`"),
        (";", "write `or`, as in `(X < 1 or X > 5)`"),
        ("!", "there is no cut; write `not` for negation"),
    ] {
        if rest.starts_with(s) {
            return h.to_string();
        }
    }
    let c: String = rest.chars().take(1).collect();
    format!("unexpected character `{c}`")
}

/// Whether a `-` here subtracts, as in `N -1`, rather than starting a number.
fn after_operand(toks: &[Lexed]) -> bool {
    matches!(
        toks.last().map(|t| &t.tok),
        Some(Tok::Var(_) | Tok::Const(_) | Tok::Param(_) | Tok::Sym(")"))
    ) || after_thing(toks)
}

/// Whether what came last can have a column: `E`, `emp[7]`, `E.boss`.
fn after_thing(toks: &[Lexed]) -> bool {
    match toks {
        [.., a, b] if matches!((&a.tok, &b.tok), (Tok::Dot, Tok::Word(_))) => true,
        [.., t] => matches!(t.tok, Tok::Var(_) | Tok::Sym("]")),
        [] => false,
    }
}

fn lex(src: &str) -> Result<Vec<Lexed>> {
    let mut out = Vec::new();
    let (mut i, mut line, mut line_start) = (0, 1, 0);
    // Up to where the characters of this line are counted. A program may be one long line.
    let (mut counted, mut col) = (0, 0);
    let mut col_at = |line_start: usize, i: usize| {
        if counted < line_start {
            (counted, col) = (line_start, 0);
        }
        col += src[counted..i].chars().count() as u32;
        counted = i;
        col + 1
    };
    let mut inside = 0;
    while let Some(c) = src[i..].chars().next() {
        if c == '\n' {
            i += 1;
            line += 1;
            line_start = i;
            continue;
        }
        if c.is_whitespace() {
            i += c.len_utf8();
            continue;
        }
        if c == '%' {
            i += src[i..].find('\n').unwrap_or(src.len() - i);
            continue;
        }
        let pos = Pos {
            line,
            col: col_at(line_start, i),
        };
        let start = i;
        let rest = &src[i..];
        let word = |s: &str| {
            s.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(s.len())
        };
        let digit = |k: usize| rest[k..].starts_with(|c: char| c.is_ascii_digit());
        let tok = if c.is_ascii_alphabetic() || c == '_' {
            let w = &rest[..word(rest)];
            i += w.len();
            match w {
                "_" => Tok::Any,
                "true" => Tok::Const(Value::Bool(true)),
                "false" => Tok::Const(Value::Bool(false)),
                "null" => Tok::Const(Value::Null),
                w if c.is_ascii_lowercase() => Tok::Word(w.into()),
                w => Tok::Var(w.into()),
            }
        } else if c == '$' {
            let w = &rest[1..][..word(&rest[1..])];
            if w.is_empty() {
                return Err(Error::at(pos, "expected a name after `$`"));
            }
            i += 1 + w.len();
            Tok::Param(w.into())
        } else if digit(0) || (c == '-' && digit(1) && !after_operand(&out)) {
            let (tok, len) = number(rest, pos)?;
            i += len;
            tok
        } else if c == '"' || c == '\'' {
            let (s, len) = string(rest, c, pos)?;
            i += len;
            // A string may span lines.
            for (k, _) in rest[..len].match_indices('\n') {
                line += 1;
                line_start = start + k + 1;
            }
            Tok::Const(Value::Text(s))
        } else if rest.starts_with(":-") && digit(2) && inside > 0 {
            // `(level:-5)`, a column and its value. A rule starts outside of all brackets.
            i += 1;
            Tok::Sym(":")
        } else if c == '.'
            && rest[1..].starts_with(|c: char| c.is_ascii_lowercase())
            && out.last().is_some_and(|l| l.end == i)
            && after_thing(&out)
        {
            i += 1;
            Tok::Dot
        } else if let Some(s) = SYMBOLS
            .iter()
            .find(|s| rest.starts_with(**s) && !rest.starts_with("=<"))
        {
            i += s.len();
            match *s {
                "(" | "[" => inside += 1,
                ")" | "]" => inside -= 1,
                _ => {}
            }
            Tok::Sym(s)
        } else {
            return Err(Error::at(pos, hint(rest)));
        };
        out.push(Lexed {
            tok,
            pos,
            start,
            end: i,
        });
    }
    out.push(Lexed {
        tok: Tok::End,
        pos: Pos {
            line,
            col: col_at(line_start, src.len()),
        },
        start: src.len(),
        end: src.len(),
    });
    Ok(out)
}

/// `12`, `-3`, `1.5`, `2e10`. A `.` not followed by a digit ends a statement.
fn number(s: &str, pos: Pos) -> Result<(Tok, usize)> {
    let b = s.as_bytes();
    let digits = |mut k: usize| {
        while b.get(k).is_some_and(u8::is_ascii_digit) {
            k += 1;
        }
        k
    };
    let mut end = digits(1);
    let mut real = false;
    if b.get(end) == Some(&b'.') && b.get(end + 1).is_some_and(u8::is_ascii_digit) {
        real = true;
        end = digits(end + 1);
    }
    if matches!(b.get(end), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(b.get(end + 1), Some(b'-' | b'+')));
        if b.get(end + 1 + sign).is_some_and(u8::is_ascii_digit) {
            real = true;
            end = digits(end + 1 + sign);
        }
    }
    if b.get(end)
        .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
    {
        return Err(Error::at(pos, "a name can't start with a digit"));
    }
    let text = &s[..end];
    let value = if real {
        text.parse()
            .ok()
            .filter(|r: &f64| r.is_finite())
            .map(Value::Real)
    } else {
        text.parse().ok().map(Value::Int)
    };
    match value {
        Some(v) => Ok((Tok::Const(v), end)),
        None => Err(Error::at(pos, format!("`{text}` is out of range"))),
    }
}

fn string(s: &str, quote: char, pos: Pos) -> Result<(String, usize)> {
    let mut out = String::new();
    let mut chars = s.char_indices().skip(1);
    while let Some((i, c)) = chars.next() {
        match c {
            c if c == quote => return Ok((out, i + 1)),
            '\\' => match chars.next() {
                Some((_, 'n')) => out.push('\n'),
                Some((_, 't')) => out.push('\t'),
                Some((_, c @ ('\\' | '"' | '\''))) => out.push(c),
                _ => return Err(Error::at(pos, "unknown escape in this string")),
            },
            // SQLite's text functions and some of its comparisons stop at NUL.
            '\0' => return Err(Error::at(pos, "a string can't contain a NUL character")),
            c => out.push(c),
        }
    }
    Err(Error::at(pos, "this string is never closed"))
}

struct Parser<'a> {
    src: &'a str,
    toks: Vec<Lexed>,
    at: usize,
    /// The columns, inside of the `{ … }` of a declaration.
    row: Option<Vec<String>>,
    /// In a question.
    asks: bool,
    /// So many `[` are open.
    lookups: usize,
    /// And of `count(… | …)`.
    groups: usize,
    /// In the value of a `top`, whose `per` comes next.
    top: bool,
}

/// Parse a program into its statements and the source text of each.
pub fn parse(src: &str) -> Result<Vec<(Statement, String)>> {
    let mut p = Parser {
        src,
        toks: lex(src)?,
        at: 0,
        row: None,
        asks: false,
        lookups: 0,
        groups: 0,
        top: false,
    };
    let mut out = Vec::new();
    while *p.peek() != Tok::End {
        let start = p.toks[p.at].start;
        let s = p.statement()?;
        let end = p.toks[p.at - 1].end;
        out.push((s, p.src[start..end].to_string()));
    }
    Ok(out)
}

/// `src` with another relation for each `name*`, if `new` gives one for it and for the two columns
/// that it names. That one has two columns, which don't need names.
pub(crate) fn without_stars(
    src: &str,
    new: &mut dyn FnMut(&str, [Option<&str>; 2]) -> Option<String>,
) -> Result<String> {
    let toks = lex(src)?;
    let tok = |i: usize| toks.get(i).map(|t| &t.tok);
    let is = |i: usize, of: &[&str]| matches!(tok(i), Some(Tok::Sym(s)) if of.contains(s));
    // From where to where, and what comes there.
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    for i in 0..toks.len() {
        let Some(Tok::Word(name)) = tok(i).filter(|_| is(i + 1, &["*"])) else {
            continue;
        };
        let called = is(i + 2, &["("]);
        let after_store = i > 0 && matches!(tok(i - 1), Some(Tok::Word(w)) if w == "store");
        if !called && !after_store {
            continue;
        }
        let mut names: Vec<(usize, &str)> = Vec::new();
        let (mut depth, mut at) = (0, i + 2);
        while called && at < toks.len() {
            depth += i32::from(is(at, &["(", "[", "{"]));
            depth -= i32::from(is(at, &[")", "]", "}"]));
            if depth == 0 {
                break;
            }
            if depth == 1 && is(at, &["(", ","]) && is(at + 2, &[":"]) {
                if let Some(Tok::Word(w)) = tok(at + 1) {
                    names.push((at + 1, w));
                }
            }
            at += 1;
        }
        let ends = [0, 1].map(|n| names.get(n).map(|n| n.1));
        if let Some(new) = new(name, ends) {
            edits.push((toks[i].start, toks[i + 1].end, new));
            for (n, _) in names {
                edits.push((toks[n].start, toks[n + 2].start, String::new()));
            }
        }
    }
    edits.sort();
    let mut out = src.to_string();
    for (from, to, new) in edits.iter().rev() {
        out.replace_range(*from..*to, new);
    }
    Ok(out)
}

/// Levels of a pattern or a calculation. Each adds one to our own calls. Turso doesn't take
/// calculations with more than 100 either.
pub(crate) const DEEP: usize = 100;
/// Brackets inside each other. Each may become a rule that reads the next one, and working those
/// out takes much more of the stack than reading them does.
const BRACKETS: usize = 20;
/// Lookups inside each other or in a row, for the same reason.
const LOOKUPS: usize = 20;

const GROUPS: usize = 5;

/// The words that end the conditions of a statement, or a side of an `or`.
const ENDS: [&str; 6] = ["as", "order", "limit", "offset", "or", "top"];
pub(crate) const TOO_DEEP: &str = "this calculation is too long: split it over several rules";

pub(crate) fn parse_pattern(src: &str) -> Result<Pattern> {
    let mut p = Parser {
        src,
        toks: lex(src)?,
        at: 0,
        row: None,
        asks: false,
        lookups: 0,
        groups: 0,
        top: false,
    };
    let pos = p.pos();
    let rel = p.word("a relation name")?;
    let items = p.pattern(0)?;
    let mut at = None;
    if matches!(p.peek(), Tok::Word(w) if w == "as") {
        p.at += 1;
        if !matches!(p.peek(), Tok::Word(w) if w == "of") {
            return p.unexpected("`as of`");
        }
        p.at += 1;
        let pos = p.pos();
        let then = p.term()?;
        if !matches!(then, Term::Const(_)) {
            return Err(Error::at(pos, "`as of` needs a number or a time in quotes"));
        }
        at = Some(then);
    }
    if *p.peek() != Tok::End {
        return p.unexpected("the end");
    }
    Ok(Pattern {
        rel,
        items,
        at,
        pos,
    })
}

impl Parser<'_> {
    fn pattern(&mut self, depth: usize) -> Result<Vec<Item>> {
        if depth == DEEP {
            return Err(Error::at(self.pos(), "this pattern is too deep"));
        }
        self.need("(")?;
        let mut out = Vec::new();
        loop {
            let pos = self.pos();
            if self.eat("*") {
                out.push(Item::All);
            } else {
                let name = self.word("a column or `*`")?;
                let col = match self.eat(".") {
                    true => Some(self.word("a column that refers here")?),
                    false => None,
                };
                let far = self.eat("+");
                let list = far || col.is_some() || matches!(self.peek(), Tok::Sym("("));
                let items = match list {
                    true => Some(self.pattern(depth + 1)?),
                    false => None,
                };
                let item = match col {
                    Some(col) => Item::Back(name, col, items.unwrap_or_default(), pos),
                    None => Item::Column(name, items, pos),
                };
                out.push(if far { Item::Far(Box::new(item)) } else { item });
            }
            if !self.eat(",") {
                self.need(")")?;
                return Ok(out);
            }
        }
    }

    fn peek(&self) -> &Tok {
        &self.toks[self.at].tok
    }

    fn peek2(&self) -> &Tok {
        &self.toks[(self.at + 1).min(self.toks.len() - 1)].tok
    }

    fn pos(&self) -> Pos {
        self.toks[self.at].pos
    }

    fn eat(&mut self, s: &str) -> bool {
        let yes = matches!(self.peek(), Tok::Sym(t) if *t == s);
        if yes {
            self.at += 1;
        }
        yes
    }

    fn unexpected<T>(&self, wanted: &str) -> Result<T> {
        let found = self.peek().show();
        Err(Error::at(
            self.pos(),
            format!("expected {wanted}, found {found}"),
        ))
    }

    fn need(&mut self, s: &str) -> Result<()> {
        if self.eat(s) {
            Ok(())
        } else {
            self.unexpected(&format!("`{s}`"))
        }
    }

    fn word(&mut self, what: &str) -> Result<String> {
        match self.peek() {
            Tok::Word(w) => {
                let w = w.clone();
                self.at += 1;
                Ok(w)
            }
            Tok::Var(v) => Err(Error::at(
                self.pos(),
                format!("expected {what}, which starts with a lower-case letter, found `{v}`"),
            )),
            _ => self.unexpected(what),
        }
    }

    fn statement(&mut self) -> Result<Statement> {
        let pos = self.pos();
        if self.eat(".") {
            let w = self.word("`rel`, `change` or `store`")?;
            if w == "store" {
                let pos = self.pos();
                let name = self.word("a relation name")?;
                let path = if self.eat("+") {
                    Some(Path::Plus)
                } else if self.eat("*") {
                    Some(Path::Star)
                } else {
                    None
                };
                return Ok(Statement::Store(name, path, pos));
            }
            if w == "change" {
                let mut shape = Shape::default();
                let mut r = self.relation(Some(&mut shape))?;
                if r.table.is_none() {
                    for c in &mut r.columns {
                        shape
                            .forms
                            .extend(c.form.take().map(|f| (c.name.clone(), f)));
                    }
                }
                return Ok(Statement::Reshape(r, shape));
            }
            if w != "rel" {
                return Err(Error::at(pos, format!("unknown directive `.{w}`")));
            }
            return self.relation(None).map(Statement::Relation);
        }
        if let Some(e) = self.old_word(pos) {
            return Err(e);
        }
        if self.eat(":-") {
            return Ok(Statement::Deny(self.never()?, pos));
        }
        if self.eat("?-") {
            self.asks = true;
            let body = self.literals();
            self.asks = false;
            let (body, ask) = (body?, self.ask()?);
            if let ([Literal::Top(t)], true) =
                (&body[..], ask.limit.is_some() || ask.offset.is_some())
            {
                let m = "either `top`, which shows all ties, or `limit`";
                return Err(Error::at(t.pos, m));
            }
            return Ok(Statement::Query(body, ask, pos));
        }
        if self.eat("-") {
            return self.remove(pos);
        }
        let lookup = matches!(
            (self.peek(), self.peek2()),
            (Tok::Var(_), Tok::Dot | Tok::Sym(":=")) | (Tok::Word(_), Tok::Sym("["))
        );
        if lookup {
            let place = self.term()?;
            return match self.peek() {
                Tok::Sym(":=") => self.assign(place, pos),
                _ => self.property(place, pos).map(Statement::Rule),
            };
        }
        let head = self.atom()?;
        if self.eat(":-") {
            let body = self.body()?;
            return Ok(Statement::Rule(Rule {
                head,
                body,
                property: false,
            }));
        }
        plain(&head)?;
        if !self.eat(".") {
            return self.unexpected("`.` to end the fact, or `:-` to start a rule");
        }
        Ok(Statement::Fact(head))
    }

    /// The rest of `E.pay := 80, E.raise := 5 :- …` or of `emp[9] := (name: kim) :- …`.
    fn assign(&mut self, first: Term, pos: Pos) -> Result<Statement> {
        let mut place = first;
        let mut out: Vec<Assign> = Vec::new();
        loop {
            let at = self.pos();
            self.need(":=")?;
            match place {
                Term::Dot(..) => {
                    let to = self.new_value()?;
                    out.push(Assign { place, to, pos: at });
                }
                Term::At(row) if out.is_empty() => {
                    let values = self.columns()?;
                    if matches!(self.peek(), Tok::Sym(",")) {
                        let m = "a statement adds or replaces one row: write another one after it";
                        return Err(Error::at(self.pos(), m));
                    }
                    return Ok(Statement::Put(*row, values, self.rest()?));
                }
                _ => {
                    let m = "`:=` changes a column, as in `E.pay := 80`, or all of a row, as in \
                             `emp[7] := (…)`";
                    return Err(Error::at(pos, m));
                }
            }
            if !self.eat(",") {
                return Ok(Statement::Set(out, self.rest()?, pos));
            }
            place = self.term()?;
        }
    }

    /// The conditions, if there are any, and the end.
    fn rest(&mut self) -> Result<Vec<Literal>> {
        if self.eat(":-") {
            return no_top(self.body()?);
        }
        self.end()?;
        Ok(Vec::new())
    }

    fn new_value(&mut self) -> Result<Term> {
        let pos = self.pos();

        match self.expr()? {
            Term::Any => Err(Error::at(pos, "`_` isn't a value: write `null` for none")),
            t => Ok(t),
        }
    }

    /// `(name: kim, pay: 50)`
    fn columns(&mut self) -> Result<Vec<Arg>> {
        self.need("(")?;
        let mut out = Vec::new();
        loop {
            let pos = self.pos();
            let column = Some(self.word("a column name")?);
            self.need(":")?;
            let term = self.new_value()?;
            out.push(Arg {
                column,
                agg: None,
                term,
                pos,
            });
            if !self.eat(",") {
                self.need(")")?;
                return Ok(out);
            }
        }
    }

    /// The conditions of a constraint, after its `:-`.
    fn never(&mut self) -> Result<Vec<Literal>> {
        let start = self.at;
        let body = self.body()?;
        for token in &self.toks[start..self.at] {
            if let Tok::Param(p) = &token.tok {
                return Err(Error::at(
                    token.pos,
                    format!("a saved constraint can't use parameter `${p}`"),
                ));
            }
        }
        no_top(body)
    }

    /// `delete` and `update` were words of the language once, and SQL has them. No relation can
    /// have such a name.
    fn old_word(&mut self, pos: Pos) -> Option<Error> {
        let Tok::Word(w) = self.peek() else {
            return None;
        };
        let delete = w == "delete";
        if !delete && w != "update" {
            return None;
        }
        self.at += 1;
        let never = matches!(self.peek(), Tok::Sym(":-"));
        let row = self.atom().ok();
        let name = row.as_ref().map_or("emp", |a| &a.name);
        let last = |a: &Atom| a.args.iter().rev().find_map(|a| a.column.clone());
        let column = row.as_ref().and_then(last);
        let m = match (delete, never) {
            (true, true) => "to remove a constraint, write `- :- …`".to_string(),
            (true, false) => format!("to remove rows, write `-{name}(…)`"),
            _ => format!(
                "to change a row, write `{name}[…].{} := …`",
                column.as_deref().unwrap_or("…")
            ),
        };
        Some(Error::at(pos, m))
    }

    /// What comes after the `-`.
    fn remove(&mut self, pos: Pos) -> Result<Statement> {
        if self.eat(":-") {
            return Ok(Statement::Allow(self.never()?, pos));
        }
        let rows = matches!((self.peek(), self.peek2()), (Tok::Word(_), Tok::Sym("(")));
        let gone = match rows {
            true => {
                let a = self.atom()?;
                plain(&a)?;
                Gone::Rows(a)
            }
            false => Gone::Thing(self.term()?),
        };
        match gone {
            Gone::Thing(Term::Dot(..)) => {
                let m = "`-` removes whole rows: to empty a column, write `… := null`";
                Err(Error::at(pos, m))
            }
            Gone::Thing(
                Term::Any | Term::Const(_) | Term::Param(_) | Term::Calc(..) | Term::Call(..),
            ) => {
                let m = "`-` removes rows: `-friend(ann, X)`, `-emp[7]`, or `-E :- E: emp, …`";
                Err(Error::at(pos, m))
            }
            gone => Ok(Statement::Remove(gone, self.rest()?, pos)),
        }
    }

    /// `P.base[S] = V :- …`, the rule `base(P, S, V) :- …` with a promise.
    fn property(&mut self, place: Term, pos: Pos) -> Result<Rule> {
        let (of, name) = match place {
            Term::Dot(of, name) if matches!(*of, Term::Var(_)) => (*of, *name),
            Term::At(_) if !matches!(self.peek(), Tok::Sym("=")) => {
                let m = "a statement can't be just a row: `emp[7] := (…)` adds or replaces it, \
                         `-emp[7]` removes it, and `?- emp[7].` asks for it";
                return Err(Error::at(pos, m));
            }
            _ => {
                let m = "to change a value, write `:=`. A property is for all things of a kind: \
                         `P.speed = V :- …`";
                return Err(Error::at(pos, m));
            }
        };
        if !self.eat("=") {
            return self.unexpected("`=` and the value, as in `P.speed = V :- …`");
        }
        let value = self.arg()?;
        if !self.eat(":-") {
            let m = "a property comes from a rule, `P.speed = V :- …`. To keep a value in the \
                     database, make it a column";
            return Err(Error::at(self.pos(), m));
        }
        let first = Arg {
            column: None,
            agg: None,
            term: of,
            pos,
        };
        let mut args = vec![first];
        args.extend(name.args);
        args.push(value);
        if let Some(a) = args.iter().find(|a| a.column.is_some()) {
            return Err(Error::at(a.pos, "a property has no names for its columns"));
        }
        let head = Atom {
            name: name.name,
            path: None,
            args,
            pos,
        };
        let body = self.body()?;
        Ok(Rule {
            head,
            body,
            property: true,
        })
    }

    /// `order by S desc, X limit 10 offset 20 as of 3.`, in any order.
    fn ask(&mut self) -> Result<Ask> {
        let mut out = Ask::default();
        while let Tok::Word(w) = self.peek() {
            let (w, pos) = (w.clone(), self.pos());
            let (again, next) = match w.as_str() {
                "as" => (out.at.is_some(), Some("of")),
                "order" => (!out.order.is_empty(), Some("by")),
                "limit" => (out.limit.is_some(), None),
                "offset" => (out.offset.is_some(), None),
                _ => break,
            };
            if again {
                return Err(Error::at(pos, format!("`{w}` is given twice")));
            }
            self.at += 1;
            if let Some(next) = next {
                if !matches!(self.peek(), Tok::Word(n) if n == next) {
                    return self.unexpected(&format!("`{w} {next}`"));
                }
                self.at += 1;
            }
            match w.as_str() {
                "as" => out.at = Some(self.term()?),
                "limit" => out.limit = Some(self.term()?),
                "offset" => out.offset = Some(self.term()?),
                _ => loop {
                    out.order.push(self.sort()?);
                    if !self.eat(",") {
                        break;
                    }
                },
            }
        }
        if !self.eat(".") {
            return self.unexpected("`,`, `order by`, `limit`, `offset`, `as of` or `.`");
        }
        Ok(out)
    }

    fn sort(&mut self) -> Result<Sort> {
        let pos = self.pos();
        let Tok::Var(column) = self.peek() else {
            return self.unexpected("a variable to order by");
        };
        let column = column.clone();
        self.at += 1;
        let down = matches!(self.peek(), Tok::Word(w) if w == "desc");
        if down || matches!(self.peek(), Tok::Word(w) if w == "asc") {
            self.at += 1;
        }
        Ok(Sort { column, down, pos })
    }

    /// `name(col: type, …) key a, b`, after `.rel`. After `.change`, columns may also
    /// say where their values come from, which goes to `shape`.
    fn relation(&mut self, mut shape: Option<&mut Shape>) -> Result<Relation> {
        let pos = self.pos();
        let name = self.word("a relation name")?;
        self.need("(")?;
        let mut columns = Vec::new();
        loop {
            let pos = self.pos();
            let name = self.word("a column name")?;
            if let (Some(s), Tok::Word(w)) = (&mut shape, self.peek()) {
                if w == "was" {
                    self.at += 1;
                    s.was.push((name.clone(), self.word("the old name")?));
                }
            }
            let sql = self.string();
            self.need(":")?;
            let ty = self.word("a type")?;
            let nullable = self.eat("?");
            let form = if matches!(self.peek(), Tok::Word(w) if w == "as") {
                self.at += 1;
                Some(match self.string() {
                    Some(s) => s,
                    None => self.word("how the table writes it")?,
                })
            } else {
                None
            };
            if let (Some(s), true) = (&mut shape, matches!(self.peek(), Tok::Sym("="))) {
                self.at += 1;
                let pos = self.pos();
                match self.term()? {
                    Term::Const(v) if v != Value::Null => s.fill.push((name.clone(), v)),
                    _ => return Err(Error::at(pos, "expected a value, such as `= 0`")),
                }
            }
            columns.push(Column {
                name,
                sql,
                ty,
                nullable,
                form,
                pos,
            });
            if !self.eat(",") {
                break;
            }
        }
        self.need(")")?;
        let mut key = Vec::new();
        let mut search = Vec::new();
        let (mut merge, mut table, mut history, mut frozen) = (None, None, true, false);
        let (mut unique, mut checks, mut checked) = (Vec::new(), Vec::new(), None);
        // Declarations have no closing `.`, so a word starts the next
        // statement unless it is an option, and `key(…)` and `key[…]` are something else.
        loop {
            if matches!(self.peek(), Tok::Sym("{")) {
                checks.push(self.row_check(&columns)?);
                continue;
            }
            let Tok::Word(w) = self.peek() else { break };
            let change = ["delete", "update"].contains(&w.as_str());
            if change || matches!(self.peek2(), Tok::Sym("(" | "[")) {
                break;
            }
            match w.as_str() {
                "key" if key.is_empty() => {
                    self.at += 1;
                    key.push(self.word("a column name")?);
                    while self.eat(",") {
                        key.push(self.word("a column name")?);
                    }
                }
                "search" if search.is_empty() => {
                    self.at += 1;
                    search.push(self.word("a column name")?);
                    while self.eat(",") {
                        search.push(self.word("a column name")?);
                    }
                }
                "unique" => {
                    self.at += 1;
                    let mut cols = vec![self.word("a column name")?];
                    while self.eat(",") {
                        cols.push(self.word("a column name")?);
                    }
                    unique.push(cols);
                }
                "checked" | "unchecked" if checked.is_none() => {
                    checked = Some(w == "checked");
                    self.at += 1;
                }
                "drop" if shape.as_ref().is_some_and(|s| s.drop.is_empty()) => {
                    self.at += 1;
                    let mut drop = vec![self.word("a column name")?];
                    while self.eat(",") {
                        drop.push(self.word("a column name")?);
                    }
                    if let Some(s) = &mut shape {
                        s.drop = drop;
                    }
                }
                "merge" if merge.is_none() => {
                    self.at += 1;
                    let how = match self.peek() {
                        Tok::Word(w) if w == "min" => Merge::Min,
                        Tok::Word(w) if w == "max" => Merge::Max,
                        _ => return self.unexpected("`min(…)` or `max(…)`"),
                    };
                    self.at += 1;
                    self.need("(")?;
                    merge = Some((how, self.word("a column name")?));
                    self.need(")")?;
                }
                "table" if table.is_none() => {
                    self.at += 1;
                    table = self.string();
                    if table.is_none() {
                        return self.unexpected("the table's name in quotes");
                    }
                }
                "frozen" if !frozen => {
                    self.at += 1;
                    frozen = true;
                }
                "no" if history => {
                    self.at += 1;
                    if self.word("`history`")? != "history" {
                        return Err(Error::at(pos, "expected `no history`"));
                    }
                    history = false;
                }
                "history" => {
                    let m = "history is kept unless you write `no history`";
                    return Err(Error::at(self.pos(), m));
                }
                _ => {
                    return self.unexpected(
                        "`key`, `unique`, `{ … }`, `merge`, `table`, `search`, `no history`, `frozen`, \
                         `checked`, `unchecked`, or the next statement",
                    )
                }
            }
        }
        Ok(Relation {
            name,
            columns,
            key,
            merge,
            table,
            search,
            history,
            frozen,
            unique,
            checks,
            checked,
            pos,
        })
    }

    /// `{ pay > 0, … }`: what holds for each row, with its columns by name.
    fn row_check(&mut self, columns: &[Column]) -> Result<RowCheck> {
        let (pos, start) = (self.pos(), self.toks[self.at].start);
        self.row = Some(columns.iter().map(|c| c.name.clone()).collect());
        let all = self.bracket(0, ["{", "}"]);
        self.row = None;
        let text = self.src[start..self.toks[self.at - 1].end].to_string();
        Ok(RowCheck {
            all: all?,
            text,
            pos,
        })
    }

    fn body(&mut self) -> Result<Vec<Literal>> {
        let out = self.literals()?;
        self.end()?;
        Ok(out)
    }

    /// All conditions of a statement.
    fn literals(&mut self) -> Result<Vec<Literal>> {
        let out = self.list(0)?;
        if self.is_or() {
            let m = "put brackets around what `or` joins, as in `(X < 1 or X > 5)`";
            return Err(Error::at(self.pos(), m));
        }
        match (self.peek(), self.peek2()) {
            (Tok::Word(w), Tok::Const(Value::Int(n))) if w == "top" => {
                let n = *n;
                self.top(out, n)
            }
            _ => Ok(out),
        }
    }

    /// `top 3 by P.speed per T`, after `inside`.
    fn top(&mut self, inside: Vec<Literal>, n: i64) -> Result<Vec<Literal>> {
        let pos = self.pos();
        self.at += 1;
        let Some(n) = u32::try_from(n).ok().filter(|n| *n > 0) else {
            return Err(Error::at(self.pos(), "`top` needs a number from 1 on"));
        };
        self.at += 1;
        if !matches!(self.peek(), Tok::Word(w) if w == "by") {
            return self.unexpected("`by` and a value, as in `top 3 by E.pay`");
        }
        self.at += 1;
        self.top = true;
        let by = self.expr()?;
        self.top = false;
        let per = match self.is_per() {
            true => self.per(true)?,
            false => Vec::new(),
        };
        Ok(vec![Literal::Top(Box::new(Top {
            inside,
            n,
            by,
            per,
            pos,
        }))])
    }

    fn is_per(&self) -> bool {
        matches!((self.peek(), self.peek2()), (Tok::Word(w), Tok::Var(_)) if w == "per")
    }

    /// `per V, W`. Another condition may come after that, but not at the `end`.
    fn per(&mut self, end: bool) -> Result<Vec<String>> {
        self.at += 1;
        let mut out: Vec<String> = Vec::new();
        loop {
            let pos = self.pos();
            let Tok::Var(v) = self.peek() else {
                return self.unexpected("a name");
            };
            if out.contains(v) {
                return Err(Error::at(pos, format!("`{v}` is there twice")));
            }
            out.push(v.clone());
            self.at += 1;
            if matches!(self.peek(), Tok::Dot) {
                let m = "write a name after `per`, and say before what it is, as in `V = P.speed`";
                return Err(Error::at(self.pos(), m));
            }
            let name = matches!(self.peek2(), Tok::Var(_));
            let after = self.toks.get(self.at + 2).map(|t| &t.tok);
            let ends = match after {
                Some(Tok::Sym(s)) => [",", ".", ")"].contains(s),
                Some(Tok::Word(w)) => ENDS.contains(&w.as_str()),
                _ => false,
            };
            if !(matches!(self.peek(), Tok::Sym(",")) && name && (end || ends)) {
                return Ok(out);
            }
            self.at += 1;
        }
    }

    /// Conditions with commas between them, in so many brackets.
    fn list(&mut self, depth: usize) -> Result<Vec<Literal>> {
        let mut out = Vec::new();
        loop {
            self.condition(&mut out, depth)?;
            if !self.eat(",") {
                return Ok(out);
            }
        }
    }

    fn is_or(&self) -> bool {
        matches!(self.peek(), Tok::Word(w) if w == "or")
    }

    fn condition(&mut self, out: &mut Vec<Literal>, depth: usize) -> Result<()> {
        let pos = self.pos();
        let not = matches!(self.peek(), Tok::Word(w) if w == "not");
        if not && matches!(self.peek2(), Tok::Sym("(")) {
            self.at += 1;
            let inside = self.bracket(depth, ["(", ")"])?;
            out.push(Literal::Without(inside, pos));
        } else if self.brackets() {
            out.append(&mut self.bracket(depth, ["(", ")"])?);
        } else {
            self.literal(out)?;
        }
        Ok(())
    }

    /// Whether the `(` here is around conditions, and not around a calculation. Then nothing
    /// that goes on with one comes after its `)`.
    fn brackets(&self) -> bool {
        if !matches!(self.peek(), Tok::Sym("(")) {
            return false;
        }
        let mut open = 0;
        let mut rest = self.toks[self.at..].iter();
        for t in rest.by_ref() {
            match t.tok {
                Tok::Sym("(") => open += 1,
                Tok::Sym(")") => open -= 1,
                _ => {}
            }
            if open == 0 {
                break;
            }
        }
        let next = rest.next().map(|t| &t.tok);
        !matches!(
            next,
            Some(Tok::Sym(
                "+" | "-" | "*" | "/" | "=" | "!=" | "<" | "<=" | ">" | ">="
            ))
        )
    }

    /// `(A, B)` is just these, and `(A or B)` one condition.
    fn bracket(&mut self, depth: usize, [open, close]: [&str; 2]) -> Result<Vec<Literal>> {
        let pos = self.pos();
        if depth == BRACKETS {
            let m = "too many brackets inside each other: give some conditions a rule of their own";
            return Err(Error::at(pos, m));
        }
        self.need(open)?;
        let mut sides: Vec<Vec<Literal>> = Vec::new();
        let mut comma = None;
        loop {
            let from = self.at;
            let mut side = self.list(depth + 1)?;
            comma = comma.or(self.comma(from));
            match side.as_mut_slice() {
                [Literal::Or(more, _)] => sides.append(more),
                _ => sides.push(side),
            }
            if !self.is_or() {
                break;
            }
            self.at += 1;
        }
        if !self.eat(close) {
            return self.unexpected(&format!("`,`, `or` or `{close}`"));
        }
        if sides.len() == 1 {
            return Ok(sides.remove(0));
        }
        if let Some(pos) = comma {
            let m = "a comma and an `or` side by side: put brackets around what belongs \
                     together, as in `((A, B) or C)` or `(A, (B or C))`";
            return Err(Error::at(pos, m));
        }
        Ok(vec![Literal::Or(sides, pos)])
    }

    /// The first comma since `from` that no bracket is around.
    fn comma(&self, from: usize) -> Option<Pos> {
        let mut open = 0;
        self.toks[from..self.at].iter().find_map(|t| {
            match t.tok {
                Tok::Sym("(" | "[") => open += 1,
                Tok::Sym(")" | "]") => open -= 1,
                Tok::Sym(",") if open == 0 => return Some(t.pos),
                _ => {}
            }
            None
        })
    }

    fn end(&mut self) -> Result<()> {
        if self.eat(".") {
            Ok(())
        } else {
            self.unexpected("`,` or `.`")
        }
    }

    /// A quoted string, if there is one here.
    fn string(&mut self) -> Option<String> {
        let Tok::Const(Value::Text(s)) = self.peek() else {
            return None;
        };
        let s = s.clone();
        self.at += 1;
        Some(s)
    }

    fn literal(&mut self, out: &mut Vec<Literal>) -> Result<()> {
        let pos = self.pos();
        if let Tok::Word(w) = self.peek() {
            let start = self.at + usize::from(w == "not");
            let next = [start, start + 1].map(|i| self.toks.get(i).map(|t| &t.tok));
            let calls = match next {
                [Some(Tok::Word(w)), Some(Tok::Sym("("))] => Func::named(w).is_none(),
                _ => false,
            };
            if self.row.is_some() && calls && self.typed().is_none() {
                let m = "`{ … }` is about one row by itself: for what other rows have to do with \
                         it, write a constraint that starts with `:-`";
                return Err(Error::at(self.toks[start].pos, m));
            }
            let about_it = |p: &Parser| match (p.peek(), p.peek2()) {
                (Tok::Var(_), t) => *t != Tok::Sym("("),
                (Tok::Word(_), t) => *t == Tok::Sym("["),
                _ => false,
            };
            if w == "not" {
                self.at += 1;
                if about_it(self) {
                    let mut inside = Vec::new();
                    self.literal(&mut inside)?;
                    if !matches!(inside[..], [Literal::Kind(..) | Literal::There(..)]) {
                        let m = "put brackets around what `not` is about, as in `not (X > 3)`";
                        return Err(Error::at(pos, m));
                    }
                    out.push(Literal::Without(inside, pos));
                    return Ok(());
                }
                if self.calls() {
                    let pos = self.pos();
                    let test = self.term()?;
                    out.push(self.holds(test, false, pos)?);
                    return Ok(());
                }
                out.push(Literal::Not(self.body_atom()?));
                return Ok(());
            }
            let atom = !self.calls() && !self.counts() && matches!(self.peek2(), Tok::Sym("("));
            if atom || self.path().is_some() {
                out.push(Literal::Is(self.body_atom()?));
                return Ok(());
            }
        }
        if let (Tok::Var(v), Tok::Sym("(")) = (self.peek(), self.peek2()) {
            let m = format!("a relation's name starts with a lower-case letter, unlike `{v}`");
            return Err(Error::at(pos, m));
        }
        let mut a = self.expr()?;
        let done = match self.peek() {
            Tok::Sym(s) => [",", ".", ")", "}"].contains(s),
            Tok::End => true,
            Tok::Word(w) => ENDS.contains(&w.as_str()),
            _ => false,
        };
        if done && matches!(a, Term::Call(..)) {
            out.push(self.holds(a, true, pos)?);
            return Ok(());
        }
        if self.eat(":") {
            let of = self.word("a relation name")?;
            out.push(Literal::Kind(a, of, pos));
            return Ok(());
        }
        let shown = self.asks && !matches!(self.peek(), Tok::Sym("," | ")"));
        let thing = match a {
            Term::At(_) | Term::Dot(..) => true,
            Term::Var(_) => shown,
            _ => false,
        };
        if done && thing {
            out.push(Literal::There(a, pos));
            return Ok(());
        }
        if matches!(self.peek(), Tok::Word(w) if w == "is") {
            out.push(self.is_null(a, pos)?);
            return Ok(());
        }
        let Some(mut op) = self.op() else {
            return self.unexpected("a comparison, such as `=` or `<`");
        };
        // The first one is at its start, and what a chain goes on with at its own end.
        let mut place = Some(pos);
        loop {
            self.at += 1;
            let end = self.pos();
            let pos = place.take().unwrap_or(end);
            let b = self.expr()?;
            let null = [&a, &b].contains(&&Term::Const(Value::Null));
            if null && [&a, &b].iter().any(|t| matches!(t, Term::Dot(..))) {
                let m = "a comparison with null is never true: write `is null`, as in \
                         `E.pay is null`";
                return Err(Error::at(end, m));
            }
            let Some(next) = self.op() else {
                out.push(Literal::Compare(op, a, b, pos));
                return Ok(());
            };
            let up = |op| matches!(op, Op::Lt | Op::Le);
            let down = |op| matches!(op, Op::Gt | Op::Ge);
            if !(up(op) && up(next) || down(op) && down(next)) {
                let m = "a chain goes one way, as in `1 <= X <= 5`: write two conditions with \
                         a comma between them";
                return Err(Error::at(self.pos(), m));
            }
            out.push(Literal::Compare(op, a, b.clone(), pos));
            (a, op) = (b, next);
        }
    }

    /// `pay is null`, after `pay`.
    fn is_null(&mut self, of: Term, pos: Pos) -> Result<Literal> {
        if self.row.is_none() && !matches!(of, Term::Dot(..)) {
            let m = "`is null` is about a column, as in `E.pay is null`: a name always has a \
                     value. In a relation, write `null` in the column's place";
            return Err(Error::at(self.pos(), m));
        }
        self.at += 1;
        let null = Term::Const(Value::Null);
        if !matches!(self.peek(), Tok::Const(Value::Null)) {
            let m = "expected `is null`; for the opposite, write `not (pay is null)`";
            return Err(Error::at(self.pos(), m));
        }
        self.at += 1;
        match of {
            Term::Var(_) | Term::Dot(..) => Ok(Literal::Compare(Op::Eq, of, null, pos)),
            _ => Err(Error::at(pos, "only a column can be null")),
        }
    }

    /// The comparison that stands here.
    fn op(&self) -> Option<Op> {
        Some(match self.peek() {
            Tok::Sym("=") => Op::Eq,
            Tok::Sym("!=") => Op::Ne,
            Tok::Sym("<") => Op::Lt,
            Tok::Sym("<=") => Op::Le,
            Tok::Sym(">") => Op::Gt,
            Tok::Sym(">=") => Op::Ge,
            _ => return None,
        })
    }

    /// A function that gives yes or no, as a condition of its own.
    fn holds(&self, test: Term, yes: bool, pos: Pos) -> Result<Literal> {
        if let Term::Call(Func::Distance, ..) = test {
            let m = "`distance` is a number: compare it, as in `distance(A, B) <= 2`";
            return Err(Error::at(pos, m));
        }
        if let Term::Call(f, _) = &test {
            if f.takes() == 1 {
                let m = format!("`{0}` is a value: compare it, as in `X = {0}(T)`", f.name());
                return Err(Error::at(pos, m));
            }
        }
        let yes = Term::Const(Value::Bool(yes));
        Ok(Literal::Compare(Op::Eq, test, yes, pos))
    }

    /// The function that is called here, if one is.
    fn func(&self) -> Option<Func> {
        match (self.peek(), self.peek2()) {
            (Tok::Word(w), Tok::Sym("(")) => Func::named(w),
            _ => None,
        }
    }

    /// Whether a function, or a value such as `uuid("…")`, stands here.
    fn calls(&self) -> bool {
        self.func().is_some() || self.typed().is_some()
    }

    /// The type of the value that is written here, as in `date("2026-12-31")`.
    fn typed(&self) -> Option<Base> {
        match (self.peek(), self.peek2()) {
            (Tok::Word(w), Tok::Sym("(")) => match w.as_str() {
                "date" => {
                    let arg = self.toks.get(self.at + 2).map(|t| &t.tok);
                    matches!(arg, Some(Tok::Const(Value::Text(_)))).then_some(Base::Date)
                }
                "time" => Some(Base::Time),
                "uuid" => Some(Base::Uuid),
                "bytes" => Some(Base::Bytes),
                _ => None,
            },
            _ => None,
        }
    }

    fn body_atom(&mut self) -> Result<Atom> {
        let path = self.path();
        if path.is_some() {
            // The name comes back to stand right before the bracket.
            self.toks.swap(self.at, self.at + 1);
            self.at += 1;
        }
        let mut a = self.atom()?;
        a.path = path;
        plain(&a)?;
        Ok(a)
    }

    /// Whether the next tokens are `name+(` or `name*(`.
    fn path(&self) -> Option<Path> {
        let toks = [self.at, self.at + 1, self.at + 2].map(|i| self.toks.get(i).map(|t| &t.tok));
        match toks {
            [Some(Tok::Word(_)), Some(Tok::Sym("+")), Some(Tok::Sym("("))] => Some(Path::Plus),
            [Some(Tok::Word(_)), Some(Tok::Sym("*")), Some(Tok::Sym("("))] => Some(Path::Star),
            _ => None,
        }
    }

    fn atom(&mut self) -> Result<Atom> {
        let pos = self.pos();
        if self.path().is_some() {
            let m = "a path, such as `parent+(A, B)`, can only be a condition";
            return Err(Error::at(pos, m));
        }
        let name = self.word("a relation name")?;
        if name == "not" {
            return Err(Error::at(pos, "`not` can't be used here"));
        }
        self.need("(")?;
        if self.eat(")") {
            return Err(Error::at(pos, format!("`{name}` needs a column")));
        }
        let mut args: Vec<Arg> = Vec::new();
        loop {
            let arg = self.arg()?;
            if args
                .first()
                .is_some_and(|a| a.column.is_some() != arg.column.is_some())
            {
                return Err(Error::at(
                    arg.pos,
                    "give every column by name, or every column by position",
                ));
            }
            args.push(arg);
            if !self.eat(",") {
                break;
            }
        }
        if !self.eat(")") {
            return self.unexpected("`,` or `)`");
        }
        Ok(Atom {
            name,
            path: None,
            args,
            pos,
        })
    }

    fn arg(&mut self) -> Result<Arg> {
        let pos = self.pos();
        let column = match (self.peek(), self.peek2()) {
            (Tok::Word(w), Tok::Sym(":")) => {
                let w = w.clone();
                self.at += 2;
                Some(w)
            }
            _ => None,
        };
        let Some(mut agg) = self.agg().filter(|_| !self.counts()) else {
            let term = self.expr()?;
            return Ok(Arg {
                column,
                agg: None,
                term,
                pos,
            });
        };
        self.at += 2;
        let term = if agg == Agg::Distinct && self.eat(")") {
            agg = Agg::Count;
            Term::Any
        } else {
            let t = self.expr()?;
            self.need(")")?;
            if t == Term::Any {
                let m = "give the value to use, or write `count()` for the number of matches";
                return Err(Error::at(pos, m));
            }
            t
        };
        Ok(Arg {
            column,
            agg: Some(agg),
            term,
            pos,
        })
    }

    /// The word for a sum or count that stands here.
    fn agg(&self) -> Option<Agg> {
        match (self.peek(), self.peek2()) {
            (Tok::Word(w), Tok::Sym("(")) => match w.as_str() {
                "sum" => Some(Agg::Sum),
                "avg" => Some(Agg::Avg),
                "count" => Some(Agg::Distinct),
                "min" => Some(Agg::Min),
                "max" => Some(Agg::Max),
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether `count(… | …)` or `count(…) per` stands here, and not a relation or the older
    /// `count(X)` of a rule's head.
    fn counts(&self) -> bool {
        if self.agg().is_none() {
            return false;
        }
        let mut open = 0;
        let mut rest = self.toks[self.at + 1..].iter();
        for t in rest.by_ref() {
            match t.tok {
                Tok::Sym("(" | "[") => open += 1,
                Tok::Sym(")" | "]") => open -= 1,
                Tok::Sym("|") if open == 1 => return true,
                _ => {}
            }
            if open == 0 {
                break;
            }
        }
        matches!(rest.next(), Some(t) if t.tok == Tok::Word("per".into()))
    }

    /// `count(Q | dominates(P, Q))`
    fn group(&mut self, agg: Agg) -> Result<Term> {
        let pos = self.pos();
        let agg = if agg == Agg::Distinct {
            Agg::Count
        } else {
            agg
        };
        let name = agg.name();
        if self.row.is_some() {
            let m = "`{ … }` is about one row by itself: to count others, write a constraint that \
                     starts with `:-`";
            return Err(Error::at(pos, m));
        }
        self.at += 2;
        self.groups += 1;
        if self.groups > GROUPS {
            return Err(Error::at(pos, "too many counts inside each other"));
        }
        if matches!(self.peek(), Tok::Sym("|" | ")")) {
            let m = format!("say what to use, as in `{name}(E | E: emp)`");
            return Err(Error::at(self.pos(), m));
        }
        let mut what = Vec::new();
        loop {
            let pos = self.pos();
            let t = self.expr()?;
            if matches!(t, Term::Any | Term::Const(Value::Null)) {
                return Err(Error::at(pos, "give a value to use here"));
            }
            what.push(t);
            if !self.eat(",") {
                break;
            }
        }
        if what.len() == 1 && matches!(agg, Agg::Sum | Agg::Avg) {
            let m = format!(
                "this would take equal values only once: say what each is for, as in \
                 `{name}(V, E | E: emp, V = E.pay)`"
            );
            return Err(Error::at(pos, m));
        }
        let mut inside = Vec::new();
        if self.eat("|") {
            // `E` alone means nothing in there.
            let asks = std::mem::take(&mut self.asks);
            inside = self.list(0)?;
            self.asks = asks;
            if self.is_or() {
                let m = "put brackets around what `or` joins, as in `(X < 1 or X > 5)`";
                return Err(Error::at(self.pos(), m));
            }
        }
        if !self.eat(")") {
            return self.unexpected("`,` or `)`");
        }
        self.groups -= 1;
        let mut per = Vec::new();
        if self.is_per() && !(self.top && !inside.is_empty()) {
            if !inside.is_empty() {
                let m = "either `|` with conditions, or `per` for those beside it";
                return Err(Error::at(self.pos(), m));
            }
            per = self.per(false)?;
        } else if inside.is_empty() {
            return self.unexpected("a name after `per`");
        }
        Ok(Term::Of(Box::new(Group {
            agg,
            what,
            inside,
            per,
            shared: BTreeSet::new(),
            pos,
        })))
    }

    fn expr(&mut self) -> Result<Term> {
        self.sum(0).map(|t| t.0)
    }

    /// A calculation in so many parentheses. Returns how many levels it has, too: each `+` in
    /// a row adds one.
    fn sum(&mut self, depth: usize) -> Result<(Term, usize)> {
        let mut t = self.product(depth)?;
        loop {
            let op = if self.eat("+") {
                Arith::Add
            } else if self.eat("-") {
                Arith::Sub
            } else {
                return Ok(t);
            };
            let pos = self.pos();
            t = calc(op, t, self.product(depth)?, pos)?;
        }
    }

    fn product(&mut self, depth: usize) -> Result<(Term, usize)> {
        let mut t = self.factor(depth)?;
        loop {
            let op = if self.eat("*") {
                Arith::Mul
            } else if self.eat("/") {
                Arith::Div
            } else {
                return Ok(t);
            };
            let pos = self.pos();
            t = calc(op, t, self.factor(depth)?, pos)?;
        }
    }

    /// What a function takes.
    fn text(&mut self) -> Result<Term> {
        let pos = self.pos();
        // `date("2026-12-31")` is a value. A function isn't read any further: that would be
        // one more of our own calls for each.
        let t = match (self.typed(), self.func()) {
            (None, Some(_)) => Term::Any,
            _ => self.term()?,
        };
        match t {
            Term::Any | Term::Const(Value::Null) => {
                Err(Error::at(pos, "a function takes values and variables"))
            }
            t => Ok(t),
        }
    }

    fn factor(&mut self, depth: usize) -> Result<(Term, usize)> {
        let pos = self.pos();
        if !self.eat("(") {
            return Ok((self.term()?, 0));
        }
        if depth == DEEP {
            return Err(Error::at(pos, TOO_DEEP));
        }
        let t = self.sum(depth + 1)?;
        self.need(")")?;
        Ok(t)
    }

    /// `emp[7]`, `E.boss.pay`, or anything without a lookup.
    fn term(&mut self) -> Result<Term> {
        let pos = self.pos();
        let lookup = matches!((self.peek(), self.peek2()), (Tok::Word(_), Tok::Sym("[")));
        if lookup && self.row.is_some() {
            let m = "`{ … }` is about one row by itself: for what other rows have to do with it, \
                     write a constraint that starts with `:-`";
            return Err(Error::at(pos, m));
        }
        let mut t = match lookup {
            true => {
                let name = self.word("a relation name")?;
                Term::At(Box::new(self.place(name, pos)?))
            }
            false => self.one()?,
        };
        let mut n = 0;
        while *self.peek() == Tok::Dot {
            self.at += 1;
            n += 1;
            let pos = self.pos();
            if n > LOOKUPS {
                return Err(Error::at(pos, "too many lookups in a row: give one a name"));
            }
            let name = self.word("a column name")?;
            if matches!(self.peek(), Tok::Sym("(")) {
                let m = format!(
                    "`.{name}` looks up a column here: to end a statement, put a space after \
                     its dot"
                );
                return Err(Error::at(pos, m));
            }
            let what = match self.peek() {
                Tok::Sym("[") => self.place(name, pos)?,
                _ => Atom {
                    name,
                    path: None,
                    args: Vec::new(),
                    pos,
                },
            };
            t = Term::Dot(Box::new(t), Box::new(what));
        }
        Ok(t)
    }

    /// `[7, X]` after a name.
    fn place(&mut self, name: String, pos: Pos) -> Result<Atom> {
        self.need("[")?;
        self.lookups += 1;
        if self.lookups > LOOKUPS {
            return Err(Error::at(pos, "too many lookups inside each other"));
        }
        let mut args: Vec<Arg> = Vec::new();
        loop {
            let pos = self.pos();
            let mut column = None;
            if let (Tok::Word(w), Tok::Sym(":")) = (self.peek(), self.peek2()) {
                column = Some(w.clone());
                self.at += 2;
            }
            let term = self.expr()?;
            if matches!(term, Term::Any | Term::Const(Value::Null)) {
                let m = "a lookup needs a value here: to go through all rows, write `E: emp`";
                return Err(Error::at(pos, m));
            }
            if args
                .first()
                .is_some_and(|a| a.column.is_some() != column.is_some())
            {
                let m = "give every column by name, or every column by position";
                return Err(Error::at(pos, m));
            }
            args.push(Arg {
                column,
                agg: None,
                term,
                pos,
            });
            if !self.eat(",") {
                break;
            }
        }
        if !self.eat("]") {
            return self.unexpected("`,` or `]`");
        }
        self.lookups -= 1;
        Ok(Atom {
            name,
            path: None,
            args,
            pos,
        })
    }

    fn one(&mut self) -> Result<Term> {
        if let Some(base) = self.typed() {
            self.at += 2;
            let pos = self.pos();
            let Some(text) = self.string() else {
                return self.unexpected("a text in quotes");
            };
            self.need(")")?;
            let v = types::read(base, &text).map_err(|e| Error::at(pos, e.message))?;
            return Ok(Term::Const(v));
        }
        if let Some(agg) = self.agg() {
            if self.counts() {
                return self.group(agg);
            }
            let name = agg.name();
            let m = format!(
                "say where that comes from: `{name}(… | …)`, as in `N = count(E | E: emp)`, or \
                 `{name}(…) per V` for the conditions beside it"
            );
            return Err(Error::at(self.pos(), m));
        }
        if let Some(f) = self.func() {
            self.at += 2;
            let mut args = vec![self.text()?];
            while args.len() < f.takes() {
                self.need(",")?;
                args.push(self.text()?);
            }
            self.need(")")?;
            return Ok(Term::Call(f, args));
        }
        if let Some(row) = &self.row {
            let m = match self.peek() {
                Tok::Word(w) if row.contains(w) => {
                    let of = Term::Var(w.clone());
                    self.at += 1;
                    return Ok(of);
                }
                Tok::Var(_) => "in `{ … }`, a column stands there by its name, as in `pay > 0`",
                Tok::Param(_) => "a declaration can't use a parameter",
                Tok::Any => "`_` has no meaning in `{ … }`",
                Tok::Const(Value::Null) => {
                    "a comparison with null is never true: write `pay is null`"
                }
                _ => "",
            };
            if !m.is_empty() {
                return Err(Error::at(self.pos(), m));
            }
        }
        let t = match self.peek() {
            Tok::Word(w) if w != "not" => Term::Const(Value::Text(w.clone())),
            Tok::Var(v) => Term::Var(v.clone()),
            Tok::Any => Term::Any,
            Tok::Param(p) => Term::Param(p.clone()),
            Tok::Const(v) => Term::Const(v.clone()),
            _ => return self.unexpected("a value or a variable"),
        };
        self.at += 1;
        if matches!(
            (&t, self.peek()),
            (Term::Const(Value::Text(_)), Tok::Sym("("))
        ) {
            return Err(Error::at(
                self.pos(),
                "nested terms aren't supported: a column holds one plain value",
            ));
        }
        Ok(t)
    }
}

/// Only questions and rules have a `top`.
fn no_top(body: Vec<Literal>) -> Result<Vec<Literal>> {
    if let [Literal::Top(t)] = &body[..] {
        let m = "`top` goes in a question or a rule: give it a rule, and read that here";
        return Err(Error::at(t.pos, m));
    }
    Ok(body)
}

fn calc(op: Arith, a: (Term, usize), b: (Term, usize), pos: Pos) -> Result<(Term, usize)> {
    let levels = a.1.max(b.1) + 1;
    if levels > DEEP {
        return Err(Error::at(pos, TOO_DEEP));
    }
    Ok((Term::Calc(op, Box::new(a.0), Box::new(b.0)), levels))
}

/// Calculations belong in a condition, or in a rule's head.
fn plain(a: &Atom) -> Result<()> {
    if let Some(a) = a.args.iter().find(|a| a.agg.is_some()) {
        let m = "sums and counts go in a rule's head, as in `total(S, sum(N)) :- …`";
        return Err(Error::at(a.pos, m));
    }
    for a in &a.args {
        let m = match a.term {
            Term::Calc(..) => {
                "do arithmetic in a condition of its own, such as `X = Y + 1`, and use `X` here"
            }
            Term::Of(..) => {
                "count in a condition of its own, such as `N = count(E | E: emp)`, and use `N` here"
            }
            Term::Call(..) => {
                "a relation can't hold this: write it as a condition of its own, such as \
                 `D = distance(A, B)`"
            }
            _ => continue,
        };
        return Err(Error::at(a.pos, m));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One with a mistake is of little use: nothing after it is tried.
    #[test]
    fn the_seeds_for_fuzzing_are_right() {
        for line in include_str!("../fuzz/seeds/parse.txt").lines() {
            let one = match line.starts_with(|c: char| c.is_ascii_lowercase()) {
                // `person(name)` is a pattern, and `person(ann).` a fact.
                true if !line.ends_with('.') => parse_pattern(line).map(|_| 1),
                _ => parse(line).map(|s| s.len()),
            };
            assert_eq!(one.unwrap_or_else(|e| panic!("{line}: {e}")), 1, "{line}");
        }
    }
}
