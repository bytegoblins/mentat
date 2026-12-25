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
use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ephyra::{assume, classify, signature, Report, TestResult};
use mentat_datalog::{Answer, Changes, Db, Error, Prepared, Row as Pulled, Transaction, Value};
use mentat_turso_conn::{TursoConn, TursoOptions};
use sql_traits::conn::SqlConn;

use crate::gen::{calculates, calls};
use crate::model::{
    date_text, hex, time_text, uuid_text, AsOf, Atom, Case, Change, Decl, Def, End, Kind, Lit,
    Query, Rel, Row, Rows, Rule, Step, Term, Text, Ty, When, BASE, FIRST, OLD, V,
};
use crate::reference::{columns, too_large, No, TooMuch, World};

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

    pub fn next(&self) -> String {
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

fn open(conn: TursoConn, c: &Case) -> Db<TursoConn> {
    let mut db = Db::open(conn).unwrap_or_else(|e| {
        signature("can't open it again");
        panic!("opening: {e}")
    });
    db.set_max_rounds(300);
    // Half of the time, two starts can be too many for a recursion.
    if c.facts.len().is_multiple_of(2) {
        db.set_few_starts(1);
    }
    // And few rows many enough to finish a loop in memory.
    if !c.facts.len().is_multiple_of(4) {
        db.set_spread_from(1);
    }
    // And these small tables are worth counting, and joins an index.
    if !c.facts.len().is_multiple_of(3) {
        db.set_count_from(0);
    }
    // Whatever a `match` finds is much.
    if !c.facts.len().is_multiple_of(3) {
        db.set_broad_from(0);
    }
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

/// The first rows, in the order that `q` wants, of those that there are.
fn in_order(q: &Query, all: &Rows, found: &[Vec<Value>], src: &str) {
    let found: Vec<Vec<V>> = found
        .iter()
        .map(|r| r.iter().map(V::from).collect())
        .collect();
    let limit = q.limit.unwrap_or(usize::MAX);
    let skip = q.offset.unwrap_or(0);
    classify(limit < all.len(), "leaves rows out");
    classify(skip > 0 && skip < all.len(), "leaves the first rows out");
    let mut want: Vec<Vec<V>> = all.iter().cloned().collect();
    let same = if q.order.is_empty() {
        found.len() == limit.min(want.len()) && found.iter().all(|r| all.contains(r))
    } else {
        classify(all.len() > 1, "orders rows");
        let columns = columns(&q.body);
        let at = |v: usize| columns.iter().position(|c| *c == v).unwrap();
        let by: Vec<(usize, bool)> = q.order.iter().map(|o| (at(o.0), o.1)).collect();
        // They are in the order of all columns already.
        want.sort_by(|a, b| {
            let one = |(i, down): &(usize, bool)| match down {
                false => a[*i].cmp(&b[*i]),
                true => b[*i].cmp(&a[*i]),
            };
            by.iter().map(one).fold(Ordering::Equal, Ordering::then)
        });
        want.drain(..skip.min(want.len()));
        want.truncate(limit);
        found == want
    };
    if !same {
        signature("other order, or other first rows");
        panic!("found {found:?}, not {want:?}\n{src}");
    }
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
                order: Vec::new(),
                limit: None,
                offset: None,
            });
        }
    }
    out
}

/// A database, or a transaction in it.
trait Side {
    fn run_with(&mut self, src: &str, params: &[(&str, Value)]) -> Result<Vec<Answer>, Error>;
    fn run_prepared(
        &mut self,
        p: &mut Prepared,
        params: &[(&str, Value)],
    ) -> Result<Vec<Answer>, Error>;
    fn insert(&mut self, relation: &str, rows: Vec<Vec<Value>>) -> Result<usize, Error>;
    fn drop_rules(&mut self, name: &str) -> Result<usize, Error>;
    fn what_if(&mut self, f: &mut dyn FnMut(&mut dyn Side));
    fn prepare(&mut self, src: &str) -> Result<Prepared, Error>;
    /// For what changes nothing.
    fn db(&self) -> &Db<TursoConn>;
}

macro_rules! side {
    ($t:ty) => {
        impl Side for $t {
            fn run_with(&mut self, src: &str, p: &[(&str, Value)]) -> Result<Vec<Answer>, Error> {
                self.run_with(src, p)
            }

            fn run_prepared(
                &mut self,
                p: &mut Prepared,
                params: &[(&str, Value)],
            ) -> Result<Vec<Answer>, Error> {
                self.run_prepared(p, params)
            }

            fn prepare(&mut self, src: &str) -> Result<Prepared, Error> {
                self.prepare(src)
            }

            fn insert(&mut self, relation: &str, rows: Vec<Vec<Value>>) -> Result<usize, Error> {
                self.insert(relation, rows)
            }

            fn drop_rules(&mut self, name: &str) -> Result<usize, Error> {
                self.drop_rules(name)
            }

            fn what_if(&mut self, f: &mut dyn FnMut(&mut dyn Side)) {
                self.what_if(|tx| {
                    f(tx);
                    Ok(())
                })
                .unwrap();
            }

            fn db(&self) -> &Db<TursoConn> {
                self
            }
        }
    };
}

side!(Db<TursoConn>);
side!(Transaction<'_, TursoConn>);

struct Run<'a> {
    case: &'a Case,
    world: World,
    /// Programs from earlier, whatever happened to the rules since.
    prepared: HashMap<String, Prepared>,
    /// What the watcher was told.
    told: Arc<Mutex<Vec<Changes>>>,
}

/// Tell `told` about every relation.
fn watch(db: &mut Db<TursoConn>, told: &Arc<Mutex<Vec<Changes>>>) {
    let told = Arc::clone(told);
    let names: Vec<&str> = BASE.iter().map(|b| b.name).collect();
    db.watch(&names, move |c| told.lock().unwrap().push(c.clone()))
        .unwrap();
}

impl Run<'_> {
    /// Run the same program on both sides.
    fn both(
        &mut self,
        db: &mut dyn Side,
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
        let mut want = self.world.run(self.case, decl, changes, queries, fail)?;
        // Rows that no question needs may have overflowed here only, so then
        // it is allowed to refuse but doesn't have to. What it does answer
        // must still be right.
        let large = too_large();
        let params: Vec<(&str, Value)> = t.params.iter().map(|(n, v)| (&**n, v.clone())).collect();
        let got = if self.case.prepared && decl.is_none() {
            // All of it is checked before any of it runs.
            if before.lacks(self.case, changes, queries, fail) {
                self.world = before.clone();
                want = Err(No::Unknown);
            }
            let old = self.prepared.contains_key(&t.src);
            classify(old, "runs a program prepared earlier");
            if !old {
                if let Ok(p) = db.prepare(&t.src) {
                    self.prepared.insert(t.src.clone(), p);
                }
            }
            match self.prepared.get_mut(&t.src) {
                Some(p) => db.run_prepared(p, &params),
                None => Err(db.prepare(&t.src).err().unwrap()),
            }
        } else {
            db.run_with(&t.src, &params)
        };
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
                    let q = &queries[i];
                    if !q.order.is_empty() || q.limit.is_some() {
                        in_order(q, &w.1, &a.rows, &src);
                        continue;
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
                let got = db.db().changed();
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
        self.clock(db);
        Ok(())
    }

    /// Take over the times of the transactions, which only the engine knows.
    fn clock(&mut self, db: &dyn Side) {
        let log = db.db().log().unwrap();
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
    fn all(&mut self, db: &mut dyn Side, what: &str, ask: &[Query]) -> Result<(), TooMuch> {
        let n = if self.case.big { 1 } else { ask.len().max(1) };
        for q in ask.chunks(n) {
            self.both(db, what, None, &[], q, false)?;
        }
        Ok(())
    }

    fn step(&mut self, db: &mut dyn Side, s: &Step) -> Result<(), TooMuch> {
        match s {
            Step::Run {
                decl,
                changes,
                queries,
                fail,
            } => self.both(db, "step", decl.as_ref(), changes, queries, *fail)?,
            Step::Insert(r, new) => {
                let rows: Vec<Vec<Value>> = new
                    .iter()
                    .map(|r| r.iter().map(V::value).collect())
                    .collect();
                let got = db.insert(BASE[*r].name, rows);
                match (self.world.insert_rows(self.case, *r, new), got) {
                    (Ok(a), Ok(b)) => assert_eq!(a, b, "new rows"),
                    (Err(no), Err(e)) => refused("insert", no, &e, ""),
                    (a, b) => panic!("insert: expected {a:?}, got {b:?}"),
                }
                self.clock(db);
            }
            Step::Drop(d) => {
                let got = db.drop_rules(&format!("d{d}"));
                match (self.world.drop_rules(self.case, *d), got) {
                    (Ok(a), Ok(b)) => assert_eq!(a, b, "rules dropped"),
                    (Err(no), Err(e)) => refused("drop", no, &e, ""),
                    (a, b) => panic!("drop: expected {a:?}, got {b:?}"),
                }
            }
            Step::Analyze => db.db().analyze().unwrap(),
            Step::Tx(steps, End::WhatIf) => {
                let saved = self.world.clone();
                self.world.begin();
                let mut done = Ok(());
                db.what_if(&mut |tx| done = self.steps(tx, steps));
                done?;
                self.world = saved;
            }
            Step::Reopen | Step::Tx(..) => unreachable!("only with the database itself"),
        }
        Ok(())
    }

    /// The steps of a transaction, each with a look at everything.
    fn steps(&mut self, tx: &mut dyn Side, steps: &[Step]) -> Result<(), TooMuch> {
        for s in steps {
            classify(true, format!("inside, {}", World::label(s)));
            self.step(tx, s)?;
            let ask = everything(self.case, &self.world);
            self.all(tx, "all, inside", &ask)?;
        }
        Ok(())
    }

    fn outer_step(&mut self, db: &mut Db<TursoConn>, s: &Step, path: &str) -> Result<(), TooMuch> {
        match s {
            Step::Reopen => {
                // The file is locked until the first one is gone.
                *db = Db::open(TursoConn::open(":memory:").unwrap()).unwrap();
                *db = open(TursoConn::open(path).unwrap(), self.case);
                if self.case.watch {
                    watch(db, &self.told);
                }
            }
            Step::Tx(steps, end) if *end != End::WhatIf => {
                let saved = self.world.clone();
                self.world.begin();
                let mut tx = db.begin().unwrap();
                self.steps(&mut tx, steps)?;
                assert!(self.told.lock().unwrap().is_empty(), "told too early");
                match end {
                    End::Commit => {
                        let id = tx.commit().unwrap();
                        assert_eq!(id, self.world.commit(self.case), "its number");
                    }
                    End::Rollback => tx.rollback(),
                    _ => drop(tx),
                }
                if *end != End::Commit {
                    self.world = saved;
                }
                self.clock(db);
            }
            s => self.step(db, s)?,
        }
        Ok(())
    }

    /// The watcher was told how the rows differ from `before`, once.
    fn news(&mut self, before: &World, what: &str) {
        let told = std::mem::take(&mut *self.told.lock().unwrap());
        if !self.case.watch {
            return;
        }
        let mut want = Vec::new();
        for (r, b) in BASE.iter().enumerate() {
            let (old, new) = (&before.base[r], &self.world.base[r]);
            let added: Rows = new.difference(old).cloned().collect();
            let removed: Rows = old.difference(new).cloned().collect();
            if !(added.is_empty() && removed.is_empty()) {
                want.push((b.name.to_string(), added, removed));
            }
        }
        want.sort_by(|a, b| a.0.cmp(&b.0));
        classify(!want.is_empty(), "watcher: told");
        if want.is_empty() {
            if !told.is_empty() {
                signature(format!("{what}: told of nothing"));
                panic!("nothing changed, but: {told:?}");
            }
            return;
        }
        let n = self.world.past.len();
        let tx = (n > before.past.len()).then_some(n as i64);
        let got: Vec<_> = told
            .iter()
            .map(|c| {
                let one = |r: &mentat_datalog::RelationChanges| {
                    let (a, b) = (rows(&r.added, "added"), rows(&r.removed, "removed"));
                    (r.relation.clone(), a, b)
                };
                (c.tx, c.relations.iter().map(one).collect::<Vec<_>>())
            })
            .collect();
        if got != [(tx, want.clone())] {
            signature(format!("{what}: told wrong"));
            panic!("told {got:?}, not {:?}", (tx, want));
        }
    }

    /// Everything is as it should be, now and at each transaction.
    /// Rows by their keys, with what they refer to and what refers to them.
    /// `then`: with the state that they are of.
    fn pull(&self, db: &mut Db<TursoConn>, then: Option<i64>) {
        let ids = [3, 0, 9, 1, 3, 2, 4];
        let keys = ids.map(Value::Int);
        let pattern = "node(*, e.a(b(tag, e.b(a)), a), e.b(*))".to_string();
        let (pattern, base) = match then {
            None => (pattern, &self.world.base),
            Some(n) => (
                format!("{pattern} as of {n}"),
                &self.world.past[n as usize - 1],
            ),
        };
        let found = match db.pull(&pattern, &keys) {
            Ok(found) => found,
            // As for queries, which look at the reasons.
            Err(e) if then.is_some() && e.message.contains("history") => {
                let same = db.run(&format!("?- node(id: _), e(a: _) as of {}.", then.unwrap()));
                assert!(same.is_err(), "pull: {e}");
                return;
            }
            Err(e) if then.is_some() && e.message.contains("earlier state") => return,
            Err(e) => panic!("pull: {e}"),
        };
        classify(then.is_some(), "pulls an earlier state");
        let (nodes, edges) = (&base[0], &base[1]);
        let node = |id: &V| nodes.iter().find(|n| n[0] == *id);
        let value = |r: &Pulled, name: &str| V::from(r.value(name).expect("a value"));
        for (id, found) in ids.iter().zip(found) {
            let id = V::Int(*id);
            let Some(want) = node(&id) else {
                assert!(found.is_none(), "pull: {id:?} isn't there: {found:?}");
                continue;
            };
            let found = found.unwrap_or_else(|| panic!("pull: {id:?} is missing"));
            let own: Row = ["id", "tag", "w"].map(|c| value(&found, c)).to_vec();
            assert_eq!(own, *want, "pull: {id:?}");
            let to: Vec<&Row> = edges.iter().filter(|e| e[0] == id).collect();
            let rows = found.rows("e.a");
            assert_eq!(rows.len(), to.len(), "pull: e.a of {id:?}: {rows:?}");
            for e in to {
                let same = |r: &&Pulled| match (r.row("b"), node(&e[1])) {
                    (None, None) => value(r, "b") == e[1],
                    (Some(b), Some(n)) => {
                        let back: Rows =
                            b.rows("e.b").iter().map(|r| vec![value(r, "a")]).collect();
                        let of = edges.iter().filter(|o| o[1] == e[1]);
                        value(b, "tag") == n[1] && back == of.map(|o| vec![o[0].clone()]).collect()
                    }
                    _ => false,
                };
                assert!(rows.iter().any(|r| same(&r)), "pull: {e:?} not in {rows:?}");
            }
            let from: Rows = edges.iter().filter(|e| e[1] == id).cloned().collect();
            let rows = found.rows("e.b").iter();
            let rows: Vec<Row> = rows.map(|r| vec![value(r, "a"), value(r, "b")]).collect();
            assert_eq!(
                rows,
                from.into_iter().collect::<Vec<_>>(),
                "pull: e.b of {id:?}"
            );
        }
    }

    fn look_back(&mut self, db: &mut Db<TursoConn>, past: bool) -> Result<(), TooMuch> {
        self.pull(db, None);
        let ask = everything(self.case, &self.world);
        for push in [false, true] {
            db.set_pushdown(push);
            for (on, always) in [(false, false), (true, true), (true, false)] {
                db.set_probes(on, always);
                self.all(db, "all, at the end", &ask)?;
            }
        }
        // Mostly by asking for both the rows of then and those of now.
        db.set_copies(self.case.facts.len().is_multiple_of(5));
        if !past {
            return Ok(());
        }
        let last = self.world.past.len() as i64;
        for n in (0..=last + 1).rev() {
            if (1..=last).contains(&n) {
                self.pull(db, Some(n));
            }
            // One at a time, since each may be refused.
            for q in &ask {
                let time = (1..=last).contains(&n);
                let times = time.then(|| AsOf::Time(n as usize - 1, When::Exactly));
                for as_of in [Some(AsOf::Tx(n)), times].into_iter().flatten() {
                    let q = Query {
                        as_of: Some(as_of),
                        order: Vec::new(),
                        limit: None,
                        offset: None,
                        ..q.clone()
                    };
                    self.both(db, "as of", None, &[], &[q], false)?;
                }
                if n > last {
                    break;
                }
            }
        }
        // Looking back doesn't disturb the present.
        self.all(db, "all, after looking back", &ask)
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
        let how: Vec<&str> = decl[decl.find('(').unwrap() + 1..decl.find(')').unwrap()]
            .split(", ")
            .collect();
        let rows: Vec<&Row> = c.facts.iter().filter(|f| f.0 == r).map(|f| &f.1).collect();
        for (i, row) in rows.iter().enumerate() {
            let new = w.base[r].insert((*row).clone());
            let twice = i % 2 == 0 && !create.contains("KEY") && !create.contains("UNIQUE");
            let values: Vec<String> = row.iter().zip(&how).map(|(v, c)| sql(v, c)).collect();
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

/// `v` in the column that `decl` declares.
fn sql(v: &V, decl: &str) -> String {
    match v {
        V::Null => "NULL".into(),
        V::Bool(b) => i64::from(*b).to_string(),
        V::Int(i) => i.to_string(),
        V::Real(r) => format!("{r:?}"),
        V::Text(s) => format!("'{}'", s.replace('\'', "''")),
        V::Date(n) => format!("'{}'", date_text(*n)),
        V::Time(n) if decl.contains("unix_ms") => (n / 1000).to_string(),
        V::Time(n) => format!("'{}Z'", time_text(*n, 'T', 3)),
        V::Uuid(n) if decl.contains("as text") => format!("'{}'", uuid_text(*n)),
        V::Uuid(n) => format!("x'{}'", hex(&[*n; 16])),
        V::Bytes(b) => format!("x'{}'", hex(b)),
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
    // As in the browser, for half of those in memory.
    let scratch = TursoOptions {
        scratch: path == ":memory:" && !c.facts.len().is_multiple_of(2),
        ..TursoOptions::default()
    };
    classify(scratch.scratch, "has its temporary tables elsewhere");
    let conn = TursoConn::open_with(&path, scratch).unwrap();
    if c.old.iter().any(|n| *n > 0) {
        classify(true, "has tables from before");
        let tables = tables(c, &mut world);
        proposal(&tables);
        conn.execute_batch(&tables).unwrap();
    }
    classify(c.big, "has large ints");
    let mut db = open(conn, c);
    let mut r = Run {
        case: c,
        world,
        prepared: HashMap::new(),
        told: Arc::default(),
    };
    classify(c.prepared, "prepared");
    let mut t = Text::default();
    t.push(&c.declarations());
    for (i, d) in c.defs.iter().enumerate() {
        d.rules.iter().for_each(|x| t.rule(c, i, x));
    }
    if let Err(e) = db.run(&t.src) {
        signature("the rules are refused");
        panic!("the rules are refused: {e}\n{}", t.src);
    }
    if c.watch {
        watch(&mut db, &r.told);
    }
    let facts: Vec<Change> = c
        .facts
        .iter()
        .filter(|f| c.old[f.0] == 0)
        .map(|(r, row)| Change::Fact(*r, row.clone()))
        .collect();
    let before = r.world.clone();
    r.both(&mut db, "facts", None, &facts, &[], false)?;
    r.news(&before, "facts");
    // Another connection takes turns with this one. Watchers only hear of changes
    // through their own.
    let two = !c.watch && c.facts.len() % 7 < 3;
    let second = |db: &Db<TursoConn>| open(db.conn().reconnect().unwrap(), c);
    let mut other = two.then(|| second(&db));
    classify(two, "two connections");
    for s in &c.steps {
        classify(true, World::label(s));
        if let Some(o) = &mut other {
            std::mem::swap(&mut db, o);
        }
        if *s == Step::Reopen {
            other = None;
        }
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
                db.set_pushdown(false);
                db.set_probes(false, false);
                r.both(&mut db, "not pushed", None, &[], queries, false)?;
                db.set_pushdown(true);
                db.set_probes(true, c.facts.len().is_multiple_of(2));
                for q in queries {
                    let mut t = Text {
                        times: r.world.times.clone(),
                        ..Text::default()
                    };
                    t.query(c, q);
                    // Refused if the rules it reads are gone, or for `as of`.
                    let plan = db.explain(&t.src).unwrap_or_default();
                    classify(plan.contains('#'), "starts from the caller's value");
                    classify(plan.contains("_dl_store_"), "reads stored results");
                }
            }
        }
        let before = r.world.clone();
        let (followed, made) = db.store_counts();
        r.outer_step(&mut db, s, &path)?;
        if two && other.is_none() {
            other = Some(second(&db));
        }
        let after = db.store_counts();
        let total = |s: &(Rel, _)| matches!(s.0, Rel::Def(d) if matches!(c.defs[d].kind, Kind::Agg(_)) && c.defs[d].cols.len() == 1);
        let all_totals = !before.stores.is_empty() && before.stores.iter().all(total);
        classify(after.0 > followed && all_totals, "stored totals follow");
        classify(after.0 > followed, "stored results follow");
        let sum =
            |s: &(Rel, _)| matches!(s.0, Rel::Def(d) if matches!(c.defs[d].kind, Kind::Agg(_)));
        let only_sums = !before.stores.is_empty() && before.stores.iter().all(sum);
        classify(after.0 > followed && only_sums, "stored sums follow");
        let mut bases = before.base.iter().zip(&r.world.base);
        let fewer = bases.any(|(old, new)| !old.is_subset(new));
        classify(
            after.0 > followed && fewer,
            "stored results lose what they read",
        );
        r.news(&before, World::label(s));
        let ask = everything(c, &r.world);
        r.all(&mut db, "all", &ask)?;
        classify(
            db.store_counts().1 > made && made > 0,
            "makes stored results again",
        );
    }
    if let Some(o) = &mut other {
        std::mem::swap(&mut db, o);
    }
    r.look_back(&mut db, past)?;
    drop(other);
    classify(!r.world.stores.is_empty(), "ends with stored results");
    drop(db);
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
    classify(bodies.iter().any(|b| calls(b)), "looks into texts");
    let timed = |b: &&[Lit]| crate::gen::moments(b);
    classify(bodies.iter().any(timed), "calculates with dates or times");
}
