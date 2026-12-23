// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Doing the same to a real database, and comparing after every step.

use std::cell::Cell;

use ephyra::{assume, classify, signature, Report, TestResult};
use mentat_datalog::{Db, Error, Value};
use mentat_turso::TursoConn;
use sql_traits::conn::SqlConn;

use crate::gen::calculates;
use crate::model::{
    AsOf, Atom, Case, Change, Decl, Def, Lit, Query, Rel, Row, Rows, Rule, Step, Term, Text, Ty,
    When, BASE, FIRST, OLD, V,
};
use crate::reference::{too_large, No, TooMuch, World};

/// A new file for each case that opens its database again.
pub struct Files {
    dir: tempfile::TempDir,
    n: Cell<usize>,
}

impl Files {
    pub fn new() -> Files {
        Files {
            dir: tempfile::tempdir().unwrap(),
            n: Cell::new(0),
        }
    }

    fn next(&self) -> String {
        self.n.set(self.n.get() + 1);
        let path = self.dir.path().join(format!("{}.db", self.n.get()));
        path.to_str().unwrap().to_string()
    }
}

/// Print what was tried, then fail if something went wrong.
pub fn report(r: Report) {
    println!("{r}");
    r.assert_passed();
}

fn open(conn: TursoConn) -> Db<TursoConn> {
    let mut db = Db::open(conn).unwrap_or_else(|e| {
        signature("can't open it again");
        panic!("opening: {e}")
    });
    db.set_max_rounds(300);
    db
}

/// The rows as a set. None may come twice.
fn rows(found: &[Vec<Value>], what: &str) -> Rows {
    let all: Vec<Vec<V>> = found
        .iter()
        .map(|r| r.iter().map(V::from).collect())
        .collect();
    let set: Rows = all.iter().cloned().collect();
    if set.len() != all.len() {
        signature(format!("{what}: a row comes twice"));
        panic!("a row comes twice in {all:?}");
    }
    set
}

fn refused(what: &str, want: No, e: &Error, src: &str) {
    if !want.says().iter().any(|m| e.message.contains(m)) {
        signature(format!("{what}: wrong refusal, not {want:?}"));
        panic!("expected {want:?}, got: {e}\n{src}");
    }
}

/// A query for everything in each relation, in two parts where a column may be
/// null.
fn everything(c: &Case, w: &World) -> Vec<Query> {
    let mut rels: Vec<Rel> = (0..BASE.len()).map(Rel::Base).collect();
    let has = |i: &usize| !w.rules[*i].is_empty();
    rels.extend((0..c.defs.len()).filter(has).map(Rel::Def));
    let mut out = Vec::new();
    for rel in rels {
        let mut next = FIRST;
        let mut arg = |ty: Ty| {
            let slot = &mut next[ty as usize];
            *slot += 1;
            Term::Var(*slot - 1)
        };
        let cols = c.cols(rel);
        let args: Vec<Term> = cols.iter().map(|c| arg(c.0)).collect();
        let null = cols.iter().position(|c| c.1);
        for null in [None, null]
            .into_iter()
            .take(1 + usize::from(null.is_some()))
        {
            let mut args = args.clone();
            if let Some(i) = null {
                args[i] = Term::Null;
            }
            let a = Atom {
                rel,
                path: None,
                args,
                named: false,
            };
            out.push(Query {
                body: vec![Lit::Is(a)],
                as_of: None,
            });
        }
    }
    out
}

struct Run<'a> {
    case: &'a Case,
    db: Db<TursoConn>,
    world: World,
}

impl Run<'_> {
    /// Run the same program on both sides.
    fn both(
        &mut self,
        what: &str,
        decl: Option<&Decl>,
        changes: &[Change],
        queries: &[Query],
        fail: bool,
    ) -> Result<(), TooMuch> {
        let mut t = Text {
            times: self.world.times.clone(),
            ..Text::default()
        };
        t.run(self.case, decl, changes, queries, fail);
        if t.src.is_empty() {
            return Ok(());
        }
        let before = self.world.clone();
        let want = self.world.run(self.case, decl, changes, queries, fail)?;
        // Rows that no question needs may have overflowed here only, so then
        // it is allowed to refuse but doesn't have to. What it does answer
        // must still be right.
        let large = too_large();
        let params: Vec<(&str, Value)> = t.params.iter().map(|(n, v)| (&**n, v.clone())).collect();
        let got = self.db.run_with(&t.src, &params);
        let src = format!("{}{:?}", t.src, t.params);
        let says_large = |e: &Error| e.message.contains("too large for an int");
        match (want, got) {
            (_, Err(e)) if (large || self.case.may_overflow_early()) && says_large(&e) => {
                classify(large, "too large: refused");
                classify(!large, "too large: refused early");
                self.world = before;
            }
            (Ok(want), Ok(got)) => {
                classify(large, "too large: not needed");
                assert_eq!(want.answers.len(), got.len());
                for (i, (w, a)) in want.answers.iter().zip(&got).enumerate() {
                    if w.0 != a.columns {
                        signature(format!("{what}: other columns"));
                        panic!("query {i}: columns {:?}, not {:?}\n{src}", a.columns, w.0);
                    }
                    let found = rows(&a.rows, what);
                    if matches!(what, "step" | "not pushed") {
                        classify(!found.is_empty(), format!("{what}: finds rows"));
                        classify(found.is_empty(), format!("{what}: finds none"));
                    }
                    if w.1 != found {
                        signature(format!("{what}: wrong rows"));
                        let extra: Rows = found.difference(&w.1).cloned().collect();
                        let missing: Rows = w.1.difference(&found).cloned().collect();
                        panic!("query {i}: missing {missing:?}, extra {extra:?}\n{src}");
                    }
                }
                // It counts each row of a table that has some facts twice.
                let more = self.case.old.iter().any(|n| *n > 0);
                let got = self.db.changed();
                if got < want.changed || (got > want.changed && !more) {
                    signature(format!("{what}: other number of changes"));
                    panic!("{} changes, not {}\n{src}", got, want.changed);
                }
            }
            (Err(no), Err(e)) => {
                classify(true, format!("refused: {no:?}"));
                refused(what, no, &e, &src);
            }
            (Err(no), Ok(_)) => {
                signature(format!("{what}: not refused, {no:?}"));
                panic!("this should have been refused: {no:?}\n{src}");
            }
            (Ok(_), Err(e)) => {
                signature(format!("{what}: refused"));
                panic!("refused: {e}\n{src}");
            }
        }
        self.clock();
        Ok(())
    }

    /// Take over the times of the transactions, which only the engine knows.
    fn clock(&mut self) {
        let log = self.db.log().unwrap();
        let ids: Vec<i64> = log.iter().map(|l| l.0).collect();
        let want: Vec<i64> = (1..=self.world.past.len() as i64).collect();
        if ids != want {
            signature("other transactions");
            panic!("transactions {ids:?}, not {want:?}");
        }
        self.world.times = log.into_iter().map(|l| l.1).collect();
        let n = self.world.times.len();
        if n > 1 {
            let same = self.world.times[n - 1] == self.world.times[n - 2];
            classify(!same, "transactions at different times");
        }
    }

    /// Ask each on its own if one may be refused for its large numbers.
    fn all(&mut self, what: &str, ask: &[Query]) -> Result<(), TooMuch> {
        let n = if self.case.big { 1 } else { ask.len().max(1) };
        for q in ask.chunks(n) {
            self.both(what, None, &[], q, false)?;
        }
        Ok(())
    }

    fn step(&mut self, s: &Step, path: &str) -> Result<(), TooMuch> {
        match s {
            Step::Run {
                decl,
                changes,
                queries,
                fail,
            } => self.both("step", decl.as_ref(), changes, queries, *fail)?,
            Step::Insert(r, new) => {
                let rows: Vec<Vec<Value>> = new
                    .iter()
                    .map(|r| r.iter().map(V::value).collect())
                    .collect();
                let got = self.db.insert(BASE[*r].name, rows);
                match (self.world.insert_rows(self.case, *r, new), got) {
                    (Ok(a), Ok(b)) => assert_eq!(a, b, "new rows"),
                    (Err(no), Err(e)) => refused("insert", no, &e, ""),
                    (a, b) => panic!("insert: expected {a:?}, got {b:?}"),
                }
                self.clock();
            }
            Step::Drop(d) => {
                let got = self.db.drop_rules(&format!("d{d}"));
                match (self.world.drop_rules(self.case, *d), got) {
                    (Ok(a), Ok(b)) => assert_eq!(a, b, "rules dropped"),
                    (Err(no), Err(e)) => refused("drop", no, &e, ""),
                    (a, b) => panic!("drop: expected {a:?}, got {b:?}"),
                }
            }
            Step::Reopen => {
                // The file is locked until the first one is gone.
                self.db = Db::open(TursoConn::open(":memory:").unwrap()).unwrap();
                self.db = open(TursoConn::open(path).unwrap());
            }
            Step::Analyze => self.db.analyze().unwrap(),
        }
        Ok(())
    }

    /// Everything is as it should be, now and at each transaction.
    fn look_back(&mut self, past: bool) -> Result<(), TooMuch> {
        let ask = everything(self.case, &self.world);
        for push in [false, true] {
            self.db.set_pushdown(push);
            self.all("all, at the end", &ask)?;
        }
        if !past {
            return Ok(());
        }
        let last = self.world.past.len() as i64;
        for n in (0..=last + 1).rev() {
            // One at a time, since each may be refused.
            for q in &ask {
                let time = (1..=last).contains(&n);
                let times = time.then(|| AsOf::Time(n as usize - 1, When::Exactly));
                for as_of in [Some(AsOf::Tx(n)), times].into_iter().flatten() {
                    let q = Query {
                        as_of: Some(as_of),
                        ..q.clone()
                    };
                    self.both("as of", None, &[], &[q], false)?;
                }
                if n > last {
                    break;
                }
            }
        }
        // Looking back doesn't disturb the present.
        self.all("all, after looking back", &ask)
    }
}

/// `past`: also ask for every earlier state.
pub fn follow(c: &Case, files: &Files, past: bool) -> TestResult {
    labels(c);
    let done = try_follow(c, files, past);
    // Rarely, rules multiply too many rows for the plain evaluator.
    assume!(done.is_ok());
    TestResult::Pass
}

/// The statements that make the tables from before. Without a key, they have
/// some rows twice, which are one fact.
fn tables(c: &Case, w: &mut World) -> String {
    let mut out = String::new();
    for (r, n) in c.old.iter().enumerate().filter(|o| *o.1 > 0) {
        let (create, decl) = OLD[r][n - 1];
        out += &format!("{create};\n");
        let table = create.split('(').next().unwrap();
        let table = table.trim_start_matches("CREATE TABLE ").trim();
        // The names in the table, as the declaration gives them.
        let cols: Vec<&str> = decl[decl.find('(').unwrap() + 1..decl.find(')').unwrap()]
            .split(", ")
            .map(|c| {
                let name = c.split(':').next().unwrap();
                name.split(' ').next_back().unwrap()
            })
            .map(|c| c.trim_matches('"'))
            .collect();
        let cols = cols.join("\", \"");
        let rows: Vec<&Row> = c.facts.iter().filter(|f| f.0 == r).map(|f| &f.1).collect();
        for (i, row) in rows.iter().enumerate() {
            let new = w.base[r].insert((*row).clone());
            let twice = i % 2 == 0 && !create.contains("KEY") && !create.contains("UNIQUE");
            let values: Vec<String> = row.iter().map(sql).collect();
            let one = format!(
                "INSERT INTO {table} (\"{cols}\") VALUES ({});\n",
                values.join(", ")
            );
            let n = usize::from(new || !create.contains("KEY")) + usize::from(twice);
            out += &one.repeat(n);
        }
    }
    out
}

fn sql(v: &V) -> String {
    match v {
        V::Null => "NULL".into(),
        V::Bool(b) => i64::from(*b).to_string(),
        V::Int(i) => i.to_string(),
        V::Real(r) => format!("{r:?}"),
        V::Text(s) => format!("'{}'", s.replace('\'', "''")),
        V::Wide(_) => unreachable!(),
    }
}

/// What `propose` says about them is accepted, and leaves nothing out.
fn proposal(tables: &str) {
    let conn = TursoConn::open(":memory:").unwrap();
    conn.execute_batch(tables).unwrap();
    let mut db = Db::open(conn).unwrap();
    let text = db.propose().unwrap();
    if let Err(e) = db.run(&text) {
        signature("the proposal is refused");
        panic!("the proposal is refused: {e}\n{text}");
    }
    let rest = db.propose().unwrap();
    // Except empty columns without a type.
    assert!(
        rest.lines().all(|l| l.starts_with('%')),
        "{text}then {rest}"
    );
}

fn try_follow(c: &Case, files: &Files, past: bool) -> Result<(), TooMuch> {
    let path = match c.steps.contains(&Step::Reopen) {
        true => files.next(),
        false => ":memory:".to_string(),
    };
    let mut world = World::new(c);
    let conn = TursoConn::open(&path).unwrap();
    if c.old.iter().any(|n| *n > 0) {
        classify(true, "has tables from before");
        let tables = tables(c, &mut world);
        proposal(&tables);
        conn.execute_batch(&tables).unwrap();
    }
    classify(c.big, "has large ints");
    let mut r = Run {
        case: c,
        db: open(conn),
        world,
    };
    let mut t = Text::default();
    t.push(&c.declarations());
    for (i, d) in c.defs.iter().enumerate() {
        d.rules.iter().for_each(|x| t.rule(c, i, x));
    }
    if let Err(e) = r.db.run(&t.src) {
        signature("the rules are refused");
        panic!("the rules are refused: {e}\n{}", t.src);
    }
    let facts: Vec<Change> = c
        .facts
        .iter()
        .filter(|f| c.old[f.0] == 0)
        .map(|(r, row)| Change::Fact(*r, row.clone()))
        .collect();
    r.both("facts", None, &facts, &[], false)?;
    for s in &c.steps {
        classify(true, World::label(s));
        // The questions of a step without changes, first without starting from
        // what the caller knows, then with it.
        if let Step::Run {
            decl: None,
            changes,
            queries,
            fail: false,
        } = s
        {
            if changes.is_empty() {
                r.db.set_pushdown(false);
                r.both("not pushed", None, &[], queries, false)?;
                r.db.set_pushdown(true);
                for q in queries {
                    let mut t = Text {
                        times: r.world.times.clone(),
                        ..Text::default()
                    };
                    t.query(c, q);
                    // Refused if the rules it reads are gone, or for `as of`.
                    let plan = r.db.explain(&t.src).unwrap_or_default();
                    classify(plan.contains('#'), "starts from the caller's value");
                    classify(plan.contains("_dl_store_"), "reads stored results");
                }
            }
        }
        r.step(s, &path)?;
        let ask = everything(c, &r.world);
        r.all("all", &ask)?;
    }
    r.look_back(past)?;
    classify(!r.world.stores.is_empty(), "ends with stored results");
    drop(r);
    for end in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{path}{end}"));
    }
    Ok(())
}

fn labels(c: &Case) {
    let merges = |d: &&Def| d.kind.merges() && *d.cols.last().unwrap() != Ty::Int;
    let other = c.defs.iter().filter(merges).any(|d| {
        let own = |r: &Rule| r.body.iter().any(|l| c.own(l, d.group));
        d.rules.iter().any(own)
    });
    classify(other, "has a recursive merge of reals or texts");
    let rules = c
        .defs
        .iter()
        .flat_map(|d| d.rules.iter().map(move |r| (d, r)));
    let mut bodies: Vec<&[Lit]> = rules.clone().map(|r| &r.1.body[..]).collect();
    for s in &c.steps {
        if let Step::Run { queries, .. } = s {
            bodies.extend(queries.iter().map(|q| &q.body[..]));
        }
    }
    let atom = |f: &dyn Fn(&Atom) -> bool| {
        let one = |l: &Lit| matches!(l, Lit::Is(a) | Lit::Not(a) if f(a));
        bodies.iter().any(|b| b.iter().any(one))
    };
    classify(atom(&|a| a.path.is_some()), "has a path");
    classify(
        rules
            .clone()
            .any(|(d, r)| r.body.iter().any(|l| c.own(l, d.group))),
        "has recursion",
    );
    classify(
        rules
            .clone()
            .any(|(d, r)| d.kind.merges() && r.body.iter().any(|l| c.own(l, d.group))),
        "has a recursive merge",
    );
    classify(
        c.defs.windows(2).any(|d| d[0].group == d[1].group),
        "has a pair",
    );
    classify(bodies.iter().any(|b| calculates(b)), "calculates");
}
