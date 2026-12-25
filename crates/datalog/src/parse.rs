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

use crate::ast::{
    Agg, Arg, Arith, Ask, Atom, Column, Func, Item, Literal, Merge, Op, Path, Pattern, Relation,
    Rule, Shape, Sort, Statement, Term, Value,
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

const SYMBOLS: [&str; 20] = [
    ":-", "?-", "!=", "<=", ">=", "(", ")", ",", ":", ".", "?", "=", "<", ">", "[", "]", "+", "-",
    "*", "/",
];

/// Symbols that belong to other dialects or to later versions.
fn hint(rest: &str) -> String {
    for (s, h) in [
        ("\\+", "write `not` instead of `\\+`"),
        ("\\=", "write `!=` instead of `\\=`"),
        ("=<", "write `<=` instead of `=<`"),
        (";", "for \"or\", write two rules with the same head"),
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
    )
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
        } else if rest.starts_with(":-")
            && digit(2)
            && matches!(out.last(), Some(l) if matches!(l.tok, Tok::Word(_)))
        {
            // `level:-5`, a column and its value. A rule has a `)` before `:-`.
            i += 1;
            Tok::Sym(":")
        } else if let Some(s) = SYMBOLS
            .iter()
            .find(|s| rest.starts_with(**s) && !rest.starts_with("=<"))
        {
            i += s.len();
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
}

/// Parse a program into its statements and the source text of each.
pub fn parse(src: &str) -> Result<Vec<(Statement, String)>> {
    let mut p = Parser {
        src,
        toks: lex(src)?,
        at: 0,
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

/// Levels of a pattern or a calculation. Each adds one to our own calls. Turso doesn't take
/// calculations with more than 100 either.
pub(crate) const DEEP: usize = 100;
pub(crate) const TOO_DEEP: &str = "this calculation is too long: split it over several rules";

pub(crate) fn parse_pattern(src: &str) -> Result<Pattern> {
    let mut p = Parser {
        src,
        toks: lex(src)?,
        at: 0,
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
        // `delete` begins a statement here, and isn't a relation.
        let delete = matches!(self.peek(), Tok::Word(w) if w == "delete")
            && matches!(self.peek2(), Tok::Sym(":-"));
        self.at += usize::from(delete);
        if self.eat(":-") {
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
            return Ok(match delete {
                true => Statement::Allow(body, pos),
                false => Statement::Deny(body, pos),
            });
        }
        if self.eat("?-") {
            let body = self.literals()?;
            let ask = self.ask()?;
            return Ok(Statement::Query(body, ask, pos));
        }
        if let (Tok::Word(w), Tok::Word(_)) = (self.peek(), self.peek2()) {
            let delete = w == "delete";
            if delete || w == "update" {
                self.at += 1;
                let head = self.atom()?;
                let body = if self.eat(":-") {
                    self.body()?
                } else {
                    self.end()?;
                    Vec::new()
                };
                return Ok(if delete {
                    plain(&head)?;
                    Statement::Delete(head, body)
                } else {
                    Statement::Update(head, body)
                });
            }
        }
        let head = self.atom()?;
        if self.eat(":-") {
            let body = self.body()?;
            return Ok(Statement::Rule(Rule { head, body }));
        }
        plain(&head)?;
        if !self.eat(".") {
            return self.unexpected("`.` to end the fact, or `:-` to start a rule");
        }
        Ok(Statement::Fact(head))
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
        // Declarations have no closing `.`, so a word starts the next
        // statement unless it is an option, and `key(…)` is an atom.
        while let Tok::Word(w) = self.peek() {
            let change = ["delete", "update"].contains(&w.as_str());
            if change || matches!(self.peek2(), Tok::Sym("(")) {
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
                        "`key`, `merge`, `table`, `search`, `no history`, `frozen`, or the next statement",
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
            pos,
        })
    }

    fn body(&mut self) -> Result<Vec<Literal>> {
        let out = self.literals()?;
        self.end()?;
        Ok(out)
    }

    fn literals(&mut self) -> Result<Vec<Literal>> {
        let mut out = vec![self.literal()?];
        while self.eat(",") {
            out.push(self.literal()?);
        }
        Ok(out)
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

    fn literal(&mut self) -> Result<Literal> {
        let pos = self.pos();
        if let Tok::Word(w) = self.peek() {
            if w == "not" {
                self.at += 1;
                if self.calls() {
                    let pos = self.pos();
                    let test = self.term()?;
                    return self.holds(test, false, pos);
                }
                return self.body_atom().map(Literal::Not);
            }
            if !self.calls() && matches!(self.peek2(), Tok::Sym("(")) || self.path().is_some() {
                return self.body_atom().map(Literal::Is);
            }
        }
        if let (Tok::Var(v), Tok::Sym("(")) = (self.peek(), self.peek2()) {
            let m = format!("a relation's name starts with a lower-case letter, unlike `{v}`");
            return Err(Error::at(pos, m));
        }
        let a = self.expr()?;
        if matches!(a, Term::Call(..)) && matches!(self.peek(), Tok::Sym("," | ".")) {
            return self.holds(a, true, pos);
        }
        let ends = |w: &str| ["as", "order", "limit", "offset"].contains(&w);
        if matches!((&a, self.peek()), (Term::Call(..), Tok::Word(w)) if ends(w)) {
            return self.holds(a, true, pos);
        }
        let op = match self.peek() {
            Tok::Sym("=") => Op::Eq,
            Tok::Sym("!=") => Op::Ne,
            Tok::Sym("<") => Op::Lt,
            Tok::Sym("<=") => Op::Le,
            Tok::Sym(">") => Op::Gt,
            Tok::Sym(">=") => Op::Ge,
            _ => return self.unexpected("a comparison, such as `=` or `<`"),
        };
        self.at += 1;
        let b = self.expr()?;
        Ok(Literal::Compare(op, a, b, pos))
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
        let agg = match (self.peek(), self.peek2()) {
            (Tok::Word(w), Tok::Sym("(")) => match w.as_str() {
                "sum" => Some(Agg::Sum),
                "avg" => Some(Agg::Avg),
                "count" => Some(Agg::Distinct),
                "min" => Some(Agg::Min),
                "max" => Some(Agg::Max),
                _ => None,
            },
            _ => None,
        };
        let Some(mut agg) = agg else {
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

    fn term(&mut self) -> Result<Term> {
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
