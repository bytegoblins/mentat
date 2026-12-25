//! `.change`, against sets of rows that a few lines here convert.
//!
//! What is asked: today's rows, those of every earlier transaction, a stored result
//! and a relation that refers to the changed one, after changes that are kept, undone
//! or refused, also when the file is opened again.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;

use ephyra::{classify, signature, Source, TestResult};
use mentat_datalog::{Answer, Db, Result as Answered, Value};
use mentat_turso_conn::TursoConn;

use crate::model::{date_text, time_text, uuid_text};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Ty {
    Int,
    Text,
    Real,
    Date,
    Uuid,
    Time,
}

const TYPES: [(Ty, &str); 6] = [
    (Ty::Int, "int"),
    (Ty::Text, "text"),
    (Ty::Real, "real"),
    (Ty::Date, "date"),
    (Ty::Uuid, "uuid"),
    (Ty::Time, "time"),
];

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum V {
    Null,
    Int(i64),
    Text(String),
    /// Halves.
    Real(i64),
    Date(i64),
    Uuid(u8),
    /// Seconds.
    Time(i64),
}

type Row = Vec<V>;
type Set = BTreeSet<Row>;

#[derive(Clone, Debug, PartialEq)]
struct Col {
    name: String,
    ty: Ty,
    null: bool,
}

/// Numbers to make choices with once we know what is there. Zeros choose the
/// plainest.
type Dice = Vec<u8>;

#[derive(Clone, Debug)]
pub enum Step {
    Put(Dice),
    Delete(Dice),
    Change(Dice),
    /// In one transaction, which is kept or not.
    Together(Vec<Step>, bool),
    Reopen,
}

#[derive(Clone, Debug)]
pub struct Case {
    /// Whether another relation refers to it, by its key.
    refers: bool,
    keyed: bool,
    steps: Vec<Step>,
}

fn dice(g: &mut Source, n: usize) -> Dice {
    (0..n).map(|_| g.int(0u8..=59)).collect()
}

fn step(g: &mut Source, inside: bool) -> Step {
    match g.index(if inside { 7 } else { 10 }) {
        0..=2 => Step::Put(dice(g, 12)),
        3 => Step::Delete(dice(g, 1)),
        4..=6 => Step::Change(dice(g, 20)),
        7 | 8 => {
            let n = g.int(1usize..=3);
            Step::Together((0..n).map(|_| step(g, true)).collect(), g.bool())
        }
        _ => Step::Reopen,
    }
}

pub fn case(g: &mut Source) -> Case {
    let refers = g.bool_with(0.4);
    let n = g.int(2usize..=8);
    Case {
        refers,
        keyed: refers || g.bool(),
        steps: (0..n).map(|_| step(g, false)).collect(),
    }
}

pub fn less(c: &Case, f: &mut dyn FnMut(Case) -> ControlFlow<()>) -> ControlFlow<()> {
    if c.refers {
        f(Case {
            refers: false,
            ..c.clone()
        })?;
    }
    less_steps(&c.steps, &mut |steps| f(Case { steps, ..c.clone() }))
}

fn less_steps(s: &[Step], f: &mut dyn FnMut(Vec<Step>) -> ControlFlow<()>) -> ControlFlow<()> {
    for i in 0..s.len() {
        let mut t = s.to_vec();
        t.remove(i);
        f(t)?;
    }
    for i in 0..s.len() {
        let mut with = |new: Step| {
            let mut t = s.to_vec();
            t[i] = new;
            f(t)
        };
        let kind: fn(Dice) -> Step = match &s[i] {
            Step::Put(_) => Step::Put,
            Step::Delete(_) => Step::Delete,
            Step::Change(_) => Step::Change,
            Step::Together(inner, keep) => {
                less_steps(inner, &mut |t| with(Step::Together(t, *keep)))?;
                continue;
            }
            Step::Reopen => continue,
        };
        let (Step::Put(d) | Step::Delete(d) | Step::Change(d)) = &s[i] else {
            continue;
        };
        for at in (0..d.len()).filter(|at| d[*at] > 0) {
            for less in [0, d[at] / 2, d[at] - 1] {
                if less < d[at] {
                    let mut d = d.clone();
                    d[at] = less;
                    with(kind(d))?;
                }
            }
        }
    }
    ControlFlow::Continue(())
}

struct Roll<'a>(&'a [u8]);

impl Roll<'_> {
    fn of(&mut self, n: usize) -> usize {
        let (first, rest) = self.0.split_first().unwrap_or((&0, &[]));
        self.0 = rest;
        usize::from(*first) % n
    }
}

/// Many of the texts are something else, too.
fn any(r: &mut Roll, ty: Ty) -> V {
    let n = r.of(6);
    match ty {
        Ty::Int => V::Int([0, 1, 2, 3, 1, 2][n]),
        Ty::Text => V::Text(
            [
                "1",
                "2",
                "01",
                "2026-12-23",
                "x",
                "00000000-0000-0000-0000-000000000000",
            ][n]
                .into(),
        ),
        Ty::Real => V::Real([0, 2, 4, 1, 6, 2][n]),
        Ty::Date => V::Date([0, 20_810, 20_811, -1, 0, 20_810][n]),
        Ty::Uuid => V::Uuid([0, 1, 2, 0xaa, 0, 1][n]),
        Ty::Time => V::Time([0, 1, 60, 20_810 * 86_400, -86_400, 2][n]),
    }
}

fn text(v: &V) -> String {
    match v {
        V::Null => "null".into(),
        V::Int(n) => n.to_string(),
        V::Text(s) => s.clone(),
        V::Real(n) => format!("{:?}", *n as f64 / 2.0),
        V::Date(n) => date_text(*n),
        V::Uuid(n) => uuid_text(*n),
        V::Time(n) => time_text(n * 1_000_000, ' ', 0),
    }
}

fn written(v: &V) -> String {
    match v {
        V::Text(_) | V::Date(_) | V::Uuid(_) | V::Time(_) => format!("\"{}\"", text(v)),
        _ => text(v),
    }
}

fn found(v: &Value) -> V {
    match v {
        Value::Null => V::Null,
        Value::Int(n) => V::Int(*n),
        Value::Text(s) => V::Text(s.clone()),
        Value::Real(r) => V::Real((r * 2.0) as i64),
        Value::Date(n) => V::Date(*n),
        Value::Uuid(b) => V::Uuid(b[0]),
        Value::Time(n) => V::Time(n / 1_000_000),
        v => panic!("{v} has a type that we never use"),
    }
}

/// `v` as another type, if it can be.
fn convert(v: &V, ty: Ty) -> Option<V> {
    Some(match (v, ty) {
        (V::Null, _)
        | (V::Int(_), Ty::Int)
        | (V::Text(_), Ty::Text)
        | (V::Real(_), Ty::Real)
        | (V::Date(_), Ty::Date)
        | (V::Uuid(_), Ty::Uuid)
        | (V::Time(_), Ty::Time) => v.clone(),
        // Always `as unix`.
        (V::Int(n), Ty::Time) => V::Time(*n),
        (V::Date(n), Ty::Time) => V::Time(n * 86_400),
        (V::Time(n), Ty::Date) if n % 86_400 == 0 => V::Date(n / 86_400),
        (_, Ty::Text) => V::Text(text(v)),
        (V::Int(n), Ty::Real) => V::Real(n * 2),
        (V::Real(n), Ty::Int) if n % 2 == 0 => V::Int(n / 2),
        (V::Text(s), ty) => {
            // Those that we make: `any`, and the texts of the others.
            if let Ok(n) = s.parse::<f64>() {
                match ty {
                    Ty::Real => V::Real((n * 2.0) as i64),
                    Ty::Int if !s.contains('.') => V::Int(n as i64),
                    _ => return None,
                }
            } else {
                match ty {
                    // A date alone is its first moment.
                    Ty::Time => V::Time(
                        [0, 1, 2, 3, 60, -86_400, 20_810 * 86_400, 20_811 * 86_400]
                            .into_iter()
                            .find(|t| {
                                let all = text(&V::Time(*t));
                                all == *s || all.strip_suffix(" 00:00:00") == Some(s)
                            })?,
                    ),
                    Ty::Date => V::Date(
                        [-1, 0, 20_810, 20_811]
                            .into_iter()
                            .find(|d| date_text(*d) == *s)?,
                    ),
                    Ty::Uuid => V::Uuid([0, 1, 2, 0xaa].into_iter().find(|u| uuid_text(*u) == *s)?),
                    _ => return None,
                }
            }
        }
        _ => return None,
    })
}

#[derive(Clone, Debug)]
struct Model {
    cols: Vec<Col>,
    /// Places in `cols`.
    key: Vec<usize>,
    /// How many names were given.
    names: usize,
    now: Set,
    refers: Set,
    /// The rows of both after each transaction.
    past: BTreeMap<i64, (Set, Set)>,
}

struct Change {
    src: String,
    cols: Vec<Col>,
    key: Vec<usize>,
    /// The old place, and what to put where there is nothing.
    from: Vec<(Option<usize>, Option<V>)>,
}

impl Model {
    fn decl(&self) -> String {
        let cols: Vec<String> = self.cols.iter().map(shown).collect();
        format!("t({}){}", cols.join(", "), key_text(&self.cols, &self.key))
    }

    /// A stored result, by the name of a column.
    fn rule(cols: &[Col]) -> String {
        format!("has(X) :- t({}: X).", cols[0].name)
    }

    fn change(&mut self, r: &mut Roll, refers: bool) -> Change {
        let mut out: Vec<(Col, Option<usize>, Option<V>, bool)> = Vec::new();
        let mut drop = Vec::new();
        for (i, c) in self.cols.iter().enumerate() {
            let is_key = self.key.contains(&i);
            let mut c = c.clone();
            let mut fill = None;
            match r.of(12) {
                1 if self.cols.len() > 1 && !(refers && is_key) => {
                    drop.push(c.name);
                    continue;
                }
                2 | 3 => {
                    self.names += 1;
                    c.name = format!("c{}", self.names);
                }
                4..=6 => c.ty = TYPES[r.of(6)].0,
                7 => c.null = !c.null,
                8 => fill = Some(any(r, c.ty)),
                9 => {
                    c.ty = TYPES[r.of(6)].0;
                    c.null = false;
                    fill = Some(any(r, c.ty));
                }
                _ => {}
            }
            out.push((c, Some(i), fill, is_key));
        }
        if out.is_empty() || r.of(3) == 1 {
            self.names += 1;
            let ty = TYPES[r.of(6)].0;
            let c = Col {
                name: format!("c{}", self.names),
                ty,
                null: r.of(2) == 1,
            };
            let fill = (!c.null).then(|| any(r, ty));
            out.insert(r.of(out.len() + 1), (c, None, fill, false));
        }
        if r.of(5) == 1 {
            out.reverse();
        }
        if !refers {
            match r.of(6) {
                1 => out.iter_mut().for_each(|c| c.3 = false),
                2 => out.iter_mut().enumerate().for_each(|(i, c)| c.3 = i == 0),
                3 => out.iter_mut().for_each(|c| c.3 = true),
                _ => {}
            }
        }
        let key: Vec<usize> = (0..out.len()).filter(|i| out[*i].3).collect();
        for c in &mut out {
            c.0.null &= !key.is_empty() && !c.3;
            // A new column must have something, too.
            if c.1.is_none() && !c.0.null && c.2.is_none() {
                c.2 = Some(any(r, c.0.ty));
            }
        }
        let cols: Vec<String> = out
            .iter()
            .map(|(c, from, fill, _)| {
                let was = match from.map(|i| &self.cols[i].name) {
                    Some(old) if *old != c.name => format!(" was {old}"),
                    _ => String::new(),
                };
                let fill = fill.as_ref().map(|v| format!(" = {}", written(v)));
                let mut ty = shown(c)[c.name.len()..].to_string();
                if c.ty == Ty::Time && from.is_some_and(|i| self.cols[i].ty == Ty::Int) {
                    ty += " as unix";
                }
                format!("{}{was}{ty}{}", c.name, fill.unwrap_or_default())
            })
            .collect();
        let new: Vec<Col> = out.iter().map(|c| c.0.clone()).collect();
        let drop = match drop.is_empty() {
            true => String::new(),
            false => format!(" drop {}", drop.join(", ")),
        };
        let key_ = key_text(&new, &key);
        Change {
            // A rule that still fits can stay.
            src: match new[0].name == self.cols[0].name {
                true => format!(".change t({}){key_}{drop}", cols.join(", ")),
                false => {
                    let rule = Model::rule(&new);
                    format!(".change t({}){key_}{drop}\n{rule}", cols.join(", "))
                }
            },
            from: out.into_iter().map(|c| (c.1, c.2)).collect(),
            cols: new,
            key,
        }
    }

    /// What `c` makes of this, or nothing if it has to be refused.
    fn after(&self, c: &Change) -> Option<Model> {
        let moved = |rows: &Set| -> Option<Set> {
            let mut out = Set::new();
            for row in rows {
                let mut new = Vec::new();
                for ((from, fill), col) in c.from.iter().zip(&c.cols) {
                    let v = from.map_or(Some(V::Null), |i| convert(&row[i], col.ty))?;
                    // Only for what is new or stops being optional.
                    let settled = from.is_some_and(|i| col.null || !self.cols[i].null);
                    new.push(match (v, fill.as_ref().filter(|_| !settled)) {
                        (V::Null, Some(v)) => v.clone(),
                        (V::Null, None) if !col.null => return None,
                        (v, _) => v,
                    });
                }
                out.insert(new);
            }
            let key = |r: &Row| -> Row { c.key.iter().map(|k| r[*k].clone()).collect() };
            let keys: BTreeSet<Row> = out.iter().map(key).collect();
            (c.key.is_empty() || keys.len() == out.len()).then_some(out)
        };
        let ty = c.key.first().map(|k| c.cols[*k].ty);
        let refer = |rows: &Set| -> Option<Set> {
            let one = |r: &Row| convert(&r[0], ty.unwrap()).map(|v| vec![v]);
            rows.iter().map(one).collect()
        };
        let mut past = BTreeMap::new();
        for (tx, (rows, refers)) in &self.past {
            past.insert(*tx, (moved(rows)?, refer(refers)?));
        }
        Some(Model {
            cols: c.cols.clone(),
            key: c.key.clone(),
            names: self.names,
            now: moved(&self.now)?,
            refers: refer(&self.refers)?,
            past,
        })
    }
}

fn shown(c: &Col) -> String {
    let ty = TYPES.iter().find(|t| t.0 == c.ty).unwrap().1;
    format!("{}: {ty}{}", c.name, if c.null { "?" } else { "" })
}

fn key_text(cols: &[Col], key: &[usize]) -> String {
    let names: Vec<&str> = key.iter().map(|k| &*cols[*k].name).collect();
    match key.is_empty() {
        true => String::new(),
        false => format!(" key {}", names.join(", ")),
    }
}

/// Do a step, except those that only work outside of a transaction.
fn act(
    m: &mut Model,
    s: &Step,
    refers: bool,
    run: &mut dyn FnMut(&str) -> Answered<Vec<Answer>>,
) -> Result<(), String> {
    match s {
        Step::Put(d) => {
            let mut r = Roll(d);
            let mut src = String::new();
            for _ in 0..1 + r.of(3) {
                let row: Row = m
                    .cols
                    .iter()
                    .map(|c| match c.null && r.of(3) == 1 {
                        true => V::Null,
                        false => any(&mut r, c.ty),
                    })
                    .collect();
                let key = |o: &Row| m.key.iter().all(|k| o[*k] == row[*k]);
                if !m.key.is_empty() && m.now.iter().any(key) {
                    continue;
                }
                let cells: Vec<String> = row.iter().map(written).collect();
                src += &format!("t({}).\n", cells.join(", "));
                if refers {
                    let v = &row[m.key[0]];
                    src += &format!("u({}).\n", written(v));
                    m.refers.insert(vec![v.clone()]);
                }
                m.now.insert(row);
            }
            run(&src).map_err(|e| format!("{e}\n{src}"))?;
        }
        Step::Delete(d) => {
            let Some(row) = m.now.iter().nth(Roll(d).of(m.now.len().max(1))).cloned() else {
                return Ok(());
            };
            let cells: Vec<String> = row.iter().map(written).collect();
            let src = format!("-t({}).", cells.join(", "));
            m.now.remove(&row);
            run(&src).map_err(|e| format!("{e}\n{src}"))?;
        }
        Step::Change(d) => {
            let c = m.change(&mut Roll(d), refers);
            let after = m.after(&c);
            classify(after.is_none(), "refused");
            classify(!m.now.is_empty() && after.is_some(), "changes rows");
            classify(m.past.len() > 1 && after.is_some(), "changes the past");
            match (run(&c.src), after) {
                (Ok(_), Some(new)) => {
                    *m = new;
                    // Running it again does nothing.
                    run(&c.src).map_err(|e| format!("again: {e}\n{}", c.src))?;
                }
                (Err(e), None) => {
                    let why = ["can't become", "two rows with key", "is null in some rows"];
                    if !why.iter().any(|w| e.to_string().contains(w)) {
                        return Err(format!("refused for another reason: {e}\n{}", c.src));
                    }
                }
                (Ok(_), None) => return Err(format!("should be refused:\n{}", c.src)),
                (Err(e), Some(_)) => return Err(format!("{e}\n{}", c.src)),
            }
        }
        Step::Together(..) | Step::Reopen => {}
    }
    Ok(())
}

fn compare(
    m: &Model,
    refers: bool,
    run: &mut dyn FnMut(&str) -> Answered<Vec<Answer>>,
) -> Result<(), String> {
    let mut ask = |q: String, want: &Set| -> Result<(), String> {
        let rows = &run(&q).map_err(|e| format!("{e}\n{q}"))?[0].rows;
        let got: Vec<Row> = rows.iter().map(|r| r.iter().map(found).collect()).collect();
        let set: Set = got.iter().cloned().collect();
        match set == *want && got.len() == want.len() {
            true => Ok(()),
            false => Err(format!("{q}\n got {got:?}\nwant {want:?}\n{}", m.decl())),
        }
    };
    // A variable is never null, so ask once for each choice of the nulls.
    let optional: Vec<usize> = (0..m.cols.len()).filter(|i| m.cols[*i].null).collect();
    let mut all = |rows: &Set, at: &str| -> Result<(), String> {
        for nulls in 0..1usize << optional.len() {
            let is_null = |i: &usize| {
                let at = optional.iter().position(|o| o == i);
                at.is_some_and(|at| nulls >> at & 1 == 1)
            };
            let args: Vec<String> = (0..m.cols.len())
                .map(|i| match is_null(&i) {
                    true => "null".into(),
                    false => format!("X{i}"),
                })
                .collect();
            let fits = |r: &&Row| (0..r.len()).all(|i| is_null(&i) == (r[i] == V::Null));
            let values = |r: &Row| r.iter().filter(|v| **v != V::Null).cloned().collect();
            let want: Set = rows.iter().filter(fits).map(values).collect();
            ask(format!("?- t({}){at}.", args.join(", ")), &want)?;
        }
        Ok(())
    };
    all(&m.now, "")?;
    for (tx, (rows, _)) in &m.past {
        all(rows, &format!(" as of {tx}"))?;
    }
    let has = m.now.iter().map(|r| r[0].clone()).filter(|v| *v != V::Null);
    ask("?- has(X).".into(), &has.map(|v| vec![v]).collect())?;
    if refers {
        ask("?- u(X).".into(), &m.refers)?;
        for (tx, (_, rows)) in &m.past {
            ask(format!("?- u(X) as of {tx}."), rows)?;
        }
    }
    Ok(())
}

fn follow(c: &Case, path: &str) -> Result<(), String> {
    let open = || -> Result<Db<TursoConn>, String> {
        Db::open(TursoConn::open(path).unwrap()).map_err(|e| e.to_string())
    };
    let mut db = open()?;
    let col = |name: &str, ty| Col {
        name: name.into(),
        ty,
        null: false,
    };
    let mut m = Model {
        cols: vec![col("k", Ty::Int), col("v", Ty::Text)],
        key: if c.keyed { vec![0] } else { vec![] },
        names: 0,
        now: Set::new(),
        refers: Set::new(),
        past: BTreeMap::new(),
    };
    let more = if c.refers {
        ".rel u(r: t) unchecked\n"
    } else {
        ""
    };
    let src = format!(
        ".rel {}\n{more}{}\n.store has",
        m.decl(),
        Model::rule(&m.cols)
    );
    db.run(&src).map_err(|e| e.to_string())?;
    for s in &c.steps {
        match s {
            Step::Reopen => {
                drop(db);
                db = open()?;
            }
            Step::Together(steps, keep) => {
                let mut new = m.clone();
                let mut tx = db.begin().map_err(|e| e.to_string())?;
                for s in steps {
                    act(&mut new, s, c.refers, &mut |src| tx.run(src))?;
                }
                compare(&new, c.refers, &mut |q| tx.run(q))?;
                match keep {
                    true => {
                        tx.commit().map_err(|e| e.to_string())?;
                        m = new;
                    }
                    false => tx.rollback(),
                }
            }
            s => act(&mut m, s, c.refers, &mut |src| db.run(src))?,
        }
        let last = db.log().map_err(|e| e.to_string())?.last().map(|l| l.0);
        if let Some(tx) = last {
            // Without a new transaction, the rows are the same.
            m.past
                .entry(tx)
                .or_insert((m.now.clone(), m.refers.clone()));
        }
        compare(&m, c.refers, &mut |q| db.run(q))?;
    }
    Ok(())
}

pub fn agrees(case: Case, path: &str) -> TestResult {
    match follow(&case, path) {
        Ok(()) => TestResult::Pass,
        Err(m) => {
            signature("shapes");
            TestResult::fail(m)
        }
    }
}
