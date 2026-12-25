// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Resolved rules to SQL.
//!
//! Most queries are one statement. Each derived relation becomes a
//! `MATERIALIZED` CTE without duplicates, so repeats never multiply through
//! later joins. Before that, what the caller knows is pushed into it: constant
//! arguments, comparisons with a constant, and base atoms that hold a constant.
//! In
//!
//! ```prolog
//! can(P, M) :- learns(pokemon: P, move: M).
//! ?- can(P, M), move(id: M, name: flamethrower).
//! ```
//!
//! `can` is computed with `move(id: M, name: flamethrower)` in its own body.
//! The caller keeps its copy, so pushing never changes an answer, under `not`
//! included. Calls that push the same things share one CTE.
//!
//! Recursive relations, and those with a `merge`, are temporary tables filled
//! before the query. The rules that don't read the relation's own group run
//! once. Then every round runs the others on the rows the last round added
//! ("semi-naive" evaluation), with one statement for each recursive atom, and
//! the loop ends when a round adds nothing:
//!
//! ```sql
//! INSERT INTO path SELECT p.c0, e.y FROM path AS p CROSS JOIN edge AS e
//! WHERE p.rowid > $lo AND p.rowid <= $hi AND e.x = p.c1 ON CONFLICT DO NOTHING
//! ```
//!
//! A `merge` updates rows in place, so there the new rows are found by the
//! round that wrote them (`r`) instead of by rowid.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use crate::ast::{Agg, Merge, Op, Value};
use crate::check::{subst, subst_body, zero, Col, IrAtom, IrRule, Rel, Schema, Test, L, T};
use crate::demand::{demand, ours, Instead};
use crate::follow::inline;
use crate::guard;
use crate::probe::{outer, Goal, Probe, Rows};
use crate::search::Search;
use crate::spread::{spread, Spread};
use crate::types;

/// Turso (0.9.0-pre.9) runs a CTE once, but plans it again wherever it is read, with all that
/// it reads itself. So if each of some rules reads the one before twice, planning takes twice
/// as long with each rule, about 0.1 ms for each CTE. One that takes more than this many gets
/// a temporary table instead.
const MOST_PLANNED: usize = 64;

#[derive(Clone, Default)]
pub(crate) struct Sql {
    pub text: String,
    /// Constants from the program, by parameter name.
    pub consts: Vec<(String, Value)>,
    /// The caller's parameters that the statement uses, without `$p_`.
    pub params: Vec<String>,
    /// The loop's own parameters that it uses.
    pub marks: Vec<String>,
    /// A variable that should have had a value. Then this must not run: with a `NULL` in its
    /// place, it would give a wrong answer.
    pub unbound: Option<String>,
}

impl Sql {
    /// Stop after `n` rows. A `LIMIT` in the query itself makes Turso (0.9.0-pre.9) expect
    /// that it soon has them. If there are none, reading all of a CTE for each row takes
    /// very long.
    pub fn limit(self, n: &str) -> Sql {
        let text = format!("SELECT * FROM ({}) LIMIT {n}", self.text);
        Sql { text, ..self }
    }
}

pub(crate) struct Loop {
    /// Table and relation name of each member of the group.
    pub tables: Vec<(String, String)>,
    pub merge: bool,
    /// Its rules calculate, so they could make new values for ever.
    pub grows: bool,
    /// Statements for one round, each with the table whose new rows it reads.
    pub each: Vec<(usize, Sql)>,
    /// To do the rest at once when there are many rows.
    pub spread: Option<Spread>,
}

pub(crate) enum Step {
    Fill(Sql),
    Loop(Loop),
    /// If `starts` has more than half of the values in a column, take the
    /// plan's `other` instead.
    Count {
        starts: String,
        /// The column, and the table it is in.
        of: (String, String),
    },
    /// Put the rowids of texts with some words in `table`, and their scores.
    Search {
        what: Search,
        table: String,
        /// A temporary table stands in front of the relation.
        temp: bool,
    },
}

/// Atoms that the database joins in the order it likes.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Join {
    pub starts: Vec<Start>,
}

/// One of them, if it comes first.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Start {
    pub rel: String,
    /// Columns that have a value from the start.
    pub fixed: Vec<usize>,
    /// They are its key.
    pub one: bool,
    /// Relations and columns that lead from there to the other atoms, and that
    /// no declared index has.
    pub needs: Vec<(String, Vec<usize>)>,
}

/// Relations and their columns.
pub(crate) type Uses = BTreeSet<(String, usize)>;

pub(crate) struct Plan {
    /// Columns of stored relations that need an index.
    pub needs: BTreeSet<(String, Vec<usize>)>,
    /// For those that would only help.
    pub joins: Vec<Join>,
    /// Columns that rows are looked up by, so that an index could be of use.
    pub uses: Uses,
    /// Creates the temporary tables.
    pub setup: Vec<String>,
    pub steps: Vec<Step>,
    pub query: Sql,
    /// Whether the database may keep the statements.
    pub keep: bool,
    /// The temporary tables, to drop at the end.
    pub tables: Vec<String>,
    /// Computes recursive relations as a whole, for when that takes less time
    /// than to start from each of the caller's values.
    pub other: Option<Box<Plan>>,
    /// For when a `match` finds a large part of all texts.
    pub broad: Option<Broad>,
    pub schema: Arc<Schema>,
    /// Relations with a temporary table in front of them.
    pub shadows: Vec<String>,
    pub nots: Vec<Way>,
}

/// How to work things out. Answers are the same.
#[derive(Clone, Default)]
pub(crate) struct Ways {
    /// Push callers' constants into rules.
    pub push: bool,
    /// Look into a `not` over rules row by row, where that is good.
    pub probe: Probing,
    pub rows: Arc<Rows>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum Probing {
    #[default]
    Never,
    Quick,
    /// Also where it isn't quick. For tests.
    Always,
}

/// A `not` over rules: the relation, and why its rows are all worked out first. Nothing if they
/// aren't.
pub(crate) type Way = (String, Option<&'static str>);

impl Plan {
    /// Change this one and the `other`.
    pub fn each(&mut self, f: &dyn Fn(&mut Plan)) {
        f(self);
        if let Some(p) = &mut self.other {
            f(p);
        }
    }
}

/// A rule read from one recursive atom's new rows.
struct Delta<'a> {
    /// The table of each relation in the group.
    tables: &'a BTreeMap<String, String>,
    /// The body's recursive atoms, and which of them reads new rows only.
    atoms: &'a [usize],
    at: usize,
    merge: bool,
}

struct Compiler {
    /// A relation that a stored result's table has, and that table.
    stored: Option<(String, String)>,
    /// Our own copy, because `demand` adds relations to it.
    schema: Arc<Schema>,
    /// What `demand` made of each call, if anything.
    demands: HashMap<String, Option<Instead>>,
    ways: Ways,
    nots: Vec<Way>,
    /// What stands before the names of tables in the body that is written now, and how many
    /// bodies had one. Each has its own: Turso mixes up equal ones.
    scope: String,
    scopes: usize,
    /// The columns for a goal's parameters.
    outer: HashMap<String, String>,
    /// Start recursion from the caller's values.
    start: bool,
    /// What all this is for.
    query: Option<IrRule>,
    setup: Vec<String>,
    needs: BTreeSet<(String, Vec<usize>)>,
    joins: Vec<Join>,
    uses: Uses,
    indexes: BTreeSet<(String, Vec<usize>)>,
    steps: Vec<Step>,
    tables: Vec<String>,
    /// What each temporary table holds, to share it.
    known_tables: HashMap<String, String>,
    // The statement being written:
    ctes: Vec<String>,
    /// The CTE for each call, and how many the database plans for it.
    known: HashMap<String, (String, usize)>,
    /// The same for all that is written so far.
    planned: usize,
    sql: Sql,
}

/// `row`: also give the rowid of the first atom's row, before the head.
pub(crate) fn compile(schema: &Arc<Schema>, query: &IrRule, ways: &Ways, row: bool) -> Plan {
    let mut plan = plan(schema, query, ways, row, true);
    if plan.steps.iter().any(|s| matches!(s, Step::Count { .. })) {
        plan.other = Some(Box::new(self::plan(schema, query, ways, row, false)));
    }
    plan
}

fn plan(schema: &Arc<Schema>, query: &IrRule, ways: &Ways, row: bool, start: bool) -> Plan {
    let mut c = Compiler::new(schema, Some(query), ways, start);
    let query_limit = query.head.is_empty() && !row;
    let query = c.statement(|c| {
        let mut text = match c.whole(query).filter(|_| !row) {
            Some(rules) => c.union(&rules),
            None => c.select(query, row),
        };
        text.insert_str(0, &c.with());
        text
    });
    let query = match query_limit {
        true => query.limit("1"),
        false => query,
    };
    for (table, cols) in &c.indexes {
        let name = temp_index(table, cols);
        let cols: Vec<String> = cols.iter().map(|i| format!("c{i}")).collect();
        c.setup.push(format!(
            "CREATE INDEX temp.{name} ON {} ({})",
            quote(table),
            cols.join(", ")
        ));
    }
    Plan {
        needs: c.needs,
        joins: c.joins,
        uses: c.uses,
        setup: c.setup,
        steps: c.steps,
        query,
        keep: true,
        tables: c.tables,
        other: None,
        broad: None,
        schema: Arc::clone(schema),
        shadows: Vec::new(),
        nots: c.nots,
    }
}

/// A query that reads all of a relation instead of joining what a `match` found.
pub(crate) struct Broad {
    /// Gives the rowid, and then the head.
    pub query: Sql,
    /// Which columns of the head are scores.
    pub scores: Vec<bool>,
}

/// If `rule` only looks into the texts of one relation, how to do it by reading all
/// of its rows. The caller adds the scores and leaves out rows without one.
pub(crate) fn broad(schema: &Arc<Schema>, rule: &IrRule) -> Option<Broad> {
    if !rule.aggs.is_empty() || rule.head.is_empty() || !once(schema, rule, true) {
        return None;
    }
    let searches = |l: &L| matches!(l, L::Is(a) if Search::of(&a.rel).is_some());
    let (found, body): (Vec<L>, Vec<L>) = rule.body.iter().cloned().partition(searches);
    let [L::Is(found)] = &found[..] else {
        return None;
    };
    let atoms = |l: &&L| matches!(l, L::Is(_));
    let (Some(Some(T::Var(row))), 1) = (found.args.first(), body.iter().filter(atoms).count())
    else {
        return None;
    };
    let score = match found.args.get(1) {
        Some(Some(T::Var(v))) => Some(v.as_str()),
        Some(Some(_)) => return None,
        _ => None,
    };
    let is_score = |t: &T| matches!((t, score), (T::Var(v), Some(s)) if v == s);
    let calculates = |t: &T| !is_score(t) && score.is_some_and(|s| t.has(s));
    let reads = |l: &L| match l {
        L::Is(a) | L::Not(a) => a
            .args
            .iter()
            .flatten()
            .any(|t| is_score(t) || calculates(t)),
        L::Cmp(_, a, b) => [a, b].into_iter().any(|t| is_score(t) || calculates(t)),
    };
    if rule.head.iter().any(calculates) || body.iter().any(reads) {
        return None;
    }
    let scores: Vec<bool> = rule.head.iter().map(is_score).collect();
    let head = rule.head.iter().map(|t| match is_score(t) {
        true => T::Const(Value::Real(0.0)),
        false => t.clone(),
    });
    let all = IrRule {
        head: [T::Var(row.clone())].into_iter().chain(head).collect(),
        body,
        aggs: Vec::new(),
    };
    let plan = plan(schema, &all, &Ways::default(), false, true);
    let simple = plan.steps.is_empty() && plan.setup.is_empty() && plan.needs.is_empty();
    simple.then_some(Broad {
        query: plan.query,
        scores,
    })
}

/// Whether no row can come twice, because the values in the head lead to a
/// single row of each atom. If in doubt, no. `sure`: also not in an existing table where two
/// values read as the same.
pub(crate) fn once(schema: &Schema, rule: &IrRule, sure: bool) -> bool {
    if !rule.aggs.is_empty() {
        // One for each group.
        return true;
    }
    let vars = |t: &T| match t {
        T::Var(v) => Some(v.clone()),
        _ => None,
    };
    let mut known: BTreeSet<String> = rule.head.iter().filter_map(vars).collect();
    let atoms = rule.body.iter().filter_map(|l| match l {
        L::Is(a) => Some(a),
        _ => None,
    });
    let mut open: Vec<&IrAtom> = atoms.collect();
    loop {
        let before = open.len();
        open.retain(|a| {
            let fixed = |i: usize| match a.args.get(i) {
                Some(Some(T::Var(v))) => known.contains(v),
                Some(Some(T::Const(_) | T::Param(_))) => true,
                _ => false,
            };
            let single = if Search::of(&a.rel).is_some() {
                fixed(0)
            } else {
                schema.stored(&a.rel).is_some_and(|r| {
                    // Of rows that went, there may be several with a key.
                    let ours = [r.name.clone(), crate::store::table(&r.name)];
                    let ours = (!sure || !r.adopted) && r.unique && ours.contains(&r.table);
                    let key = match r.key.is_empty() {
                        true if r.cols.iter().any(|c| c.nullable) => false,
                        true => (0..r.cols.len()).all(fixed),
                        false => r.key.iter().all(|i| fixed(*i)),
                    };
                    ours && (key || fixed(r.cols.len()))
                })
            };
            if single {
                known.extend(a.args.iter().flatten().filter_map(vars));
            }
            !single
        });
        if open.is_empty() {
            return true;
        }
        if open.len() == before {
            return false;
        }
    }
}

/// Statements that go on with a stored result.
pub(crate) struct GoOn {
    pub uses: Uses,
    pub needs: BTreeSet<(String, Vec<usize>)>,
    pub steps: Vec<Step>,
}

/// Add rows to `table`, which has all those of `rel` so far: first what `back`
/// and `once` give, then what `again` gives from new rows until there are none.
///
/// `back`: for rows that were taken out, which the first atom has, and which may
/// still follow in another way.
pub(crate) fn go_on(
    schema: &Arc<Schema>,
    rel: &str,
    table: &str,
    back: &[IrRule],
    once: &[IrRule],
    again: &[IrRule],
) -> GoOn {
    let mut c = Compiler::new(schema, None, &Ways::default(), false);
    c.stored = Some((rel.to_string(), table.to_string()));
    for r in back {
        let sql = c.put_back(rel, table, r);
        c.steps.push(Step::Fill(sql));
    }
    for r in once {
        let sql = c.insert(rel, table, r, None);
        c.steps.push(Step::Fill(sql));
    }
    let tables = BTreeMap::from([(rel.to_string(), table.to_string())]);
    let (mut each, mut grows) = (Vec::new(), false);
    for r in again {
        c.repeat(rel, table, r, &tables, &mut each);
        grows |= calculates(r);
    }
    if !each.is_empty() {
        c.steps.push(Step::Loop(Loop {
            tables: vec![(table.to_string(), rel.to_string())],
            merge: schema.merge(rel).is_some(),
            grows,
            each,
            spread: None,
        }));
    }
    GoOn {
        uses: c.uses,
        needs: c.needs,
        steps: c.steps,
    }
}

fn calculates(rule: &IrRule) -> bool {
    let calc = |t: &T| matches!(t, T::Calc(..) | T::As(..) | T::Fits(..));
    rule.head.iter().any(calc)
}

/// The full name of a table that a recursion fills.
pub(crate) fn place(table: &str) -> String {
    let temp = !table.starts_with(STORE);
    format!("{}{}", if temp { "temp." } else { "" }, quote(table))
}

/// To put after each table that is looked up by rowid. For one that seems to
/// have a row or two, Turso (0.9.0-pre.9) may otherwise make an index of another
/// column and look for the rowid in that, which gives wrong rows.
pub(crate) const BY_ROWID: &str = "NOT INDEXED";

/// How the tables of stored results begin.
pub(crate) const STORE: &str = "_dl_store_";

pub(crate) fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The index on these columns of a stored relation.
pub(crate) fn index_name(rel: &str, cols: &[&str]) -> String {
    quote(&format!("_dl_{rel}.{}", cols.join(".")))
}

fn temp_index(table: &str, cols: &[usize]) -> String {
    let cols: Vec<String> = cols.iter().map(|i| format!("c{i}")).collect();
    quote(&format!("{table}.{}", cols.join(".")))
}

/// The positive atoms in the order to join them, starting from the new rows of
/// atom `at`, if any, and then always taking the one with the most known columns. Also
/// the atoms that need an index, `not` included, and on which columns.
pub(crate) fn join_order(
    schema: &Schema,
    rule: &IrRule,
    at: Option<usize>,
) -> (Vec<usize>, Vec<(usize, Vec<usize>)>) {
    let mut bound: BTreeSet<&str> = BTreeSet::new();
    let (mut order, mut indexes) = (Vec::new(), Vec::new());
    let mut left: Vec<usize> = (0..rule.body.len())
        .filter(|i| matches!(rule.body[*i], L::Is(_)))
        .collect();
    // Columns with a value: first those joined to an earlier atom, then those
    // that a constant fixes.
    let known = |a: &IrAtom, bound: &BTreeSet<&str>| -> (Vec<usize>, Vec<usize>) {
        let (mut joined, mut fixed) = (Vec::new(), Vec::new());
        for (i, t) in a.args.iter().enumerate() {
            let Some(t) = t else { continue };
            let mut all = true;
            t.each_var(&mut |v| all &= bound.contains(v));
            if t.fixed() && *t != T::Const(Value::Null) {
                fixed.push(i);
            } else if all && !t.fixed() {
                joined.push(i);
            }
        }
        (joined, fixed)
    };
    // The columns to index, unless an index already leads to the rows. One
    // that finds them by a constant alone doesn't: in `edge(road, X, Y)` that
    // is every road. Nor is another index enough then, because the database
    // often prefers the one that starts with the constant.
    let index = |a: &IrAtom, (joined, fixed): (Vec<usize>, Vec<usize>)| {
        let width = a.args.len();
        if by_row(schema, a, &joined) {
            return None;
        }
        let have: Vec<Vec<usize>> = match (schema.stored(&a.rel), schema.merge(&a.rel)) {
            (Some(r), _) => r.indexes.clone(),
            (_, Some((m, _))) => vec![(0..width).filter(|i| *i != m).collect()],
            _ => vec![(0..width).collect()],
        };
        let wanted = if joined.is_empty() { &fixed } else { &joined };
        let prefix = |ix: &Vec<usize>| -> Vec<usize> {
            let known = |i: &&usize| joined.contains(i) || fixed.contains(i);
            ix.iter().take_while(known).copied().collect()
        };
        let prefixes: Vec<Vec<usize>> = have.iter().map(prefix).collect();
        let good = |p: &Vec<usize>| p.iter().any(|i| wanted.contains(i));
        let lures = prefixes.iter().any(|p| !p.is_empty() && !good(p));
        if wanted.is_empty() || (prefixes.iter().any(good) && !lures) {
            return None;
        }
        Some([joined, fixed].concat())
    };
    let best = |left: &[usize], bound: &BTreeSet<&str>| {
        let score = |i: &usize| {
            let (L::Is(a) | L::Not(a)) = &rule.body[*i] else {
                return Default::default();
            };
            let (joined, fixed) = known(a, bound);
            let key = schema.rels.get(&a.rel).map_or(&[][..], |r| &r.key);
            let one = by_row(schema, a, &joined)
                || !key.is_empty() && key.iter().all(|k| joined.contains(k) || fixed.contains(k));
            (one, !joined.is_empty(), joined.len() + fixed.len())
        };
        // `max_by_key` takes the last of equals; the first is the author's order.
        left.iter().rev().copied().max_by_key(score)
    };
    let mut next = at.or_else(|| best(&left, &bound));
    while let Some(i) = next {
        left.retain(|l| *l != i);
        if let L::Is(a) = &rule.body[i] {
            if Some(i) != at {
                indexes.extend(index(a, known(a, &bound)).map(|c| (i, c)));
            }
            for t in a.args.iter().flatten() {
                if let T::Var(v) = t {
                    bound.insert(v);
                }
            }
        }
        order.push(i);
        next = best(&left, &bound);
    }
    for (i, l) in rule.body.iter().enumerate() {
        if let L::Not(a) = l {
            indexes.extend(index(a, known(a, &bound)).map(|c| (i, c)));
        }
    }
    (order, indexes)
}

/// Each `not` that Turso (0.9.0-pre.9) may answer with a hash join, though it then loses rows:
/// that gives its rows at the end, and with a second `not` and an earlier table, only the first
/// of them comes out. A hash join needs a table, so these read a subquery, which gets an index
/// of its own. Where an index leads to the rows, Turso takes that. An `EXISTS` counts like a
/// `not` there, but we write one only in `put_back`, with the rule's `not`s inside of it.
fn hidden(schema: &Schema, rule: &IrRule) -> Vec<usize> {
    let count = |f: fn(&L) -> bool| rule.body.iter().filter(|l| f(l)).count();
    if count(|l| matches!(l, L::Is(_))) < 2 || count(|l| matches!(l, L::Not(_))) < 2 {
        return Vec::new();
    }
    let first = rule.body.iter().position(|l| matches!(l, L::Is(_)));
    let wanted = join_order(schema, rule, first).1;
    let joined = |i: &usize| match &rule.body[*i] {
        L::Not(a) => a.args.iter().flatten().any(|t| !t.fixed()),
        _ => false,
    };
    wanted.into_iter().map(|(i, _)| i).filter(joined).collect()
}

/// The columns that are compared with something.
fn uses(rule: &IrRule) -> Uses {
    let mut times: HashMap<&str, usize> = HashMap::new();
    for l in &rule.body {
        let args: Vec<&T> = match l {
            L::Is(a) | L::Not(a) => a.args.iter().flatten().collect(),
            L::Cmp(_, a, b) => vec![a, b],
        };
        for t in args {
            t.each_var(&mut |v| *times.entry(v).or_default() += 1);
        }
    }
    let mut out = Uses::new();
    for l in &rule.body {
        let (L::Is(a) | L::Not(a)) = l else { continue };
        for (i, t) in a.args.iter().enumerate() {
            let used = match t {
                Some(T::Var(v)) => times[v.as_str()] > 1,
                t => t.is_some(),
            };
            if used {
                out.insert((a.rel.clone(), i));
            }
        }
    }
    out
}

/// Where the database could start, and what it would need from there.
fn joins(schema: &Schema, rule: &IrRule) -> Option<Join> {
    let mut starts = Vec::new();
    for (at, l) in rule.body.iter().enumerate() {
        let L::Is(a) = l else { continue };
        let fixed = |t: &Option<T>| t.as_ref().is_some_and(T::fixed);
        let one = |r: &Rel| !r.key.is_empty() && r.key.iter().all(|k| fixed(&a.args[*k]));
        let mut needs = Vec::new();
        for (i, mut cols) in join_order(schema, rule, Some(at)).1 {
            let (L::Is(b) | L::Not(b)) = &rule.body[i] else {
                continue;
            };
            cols.retain(|c| !fixed(&b.args[*c]));
            if !cols.is_empty() && schema.stored(&b.rel).is_some() {
                needs.push((b.rel.clone(), cols));
            }
        }
        starts.push(Start {
            rel: a.rel.clone(),
            fixed: (0..a.args.len()).filter(|i| fixed(&a.args[*i])).collect(),
            one: schema.stored(&a.rel).is_some_and(one),
            needs,
        });
    }
    let any = starts.iter().any(|s| !s.needs.is_empty());
    any.then_some(Join { starts })
}

/// Whether a `match` has found the rowid. It comes after the columns.
fn by_row(schema: &Schema, a: &IrAtom, joined: &[usize]) -> bool {
    let width = schema.stored(&a.rel).map(|r| r.cols.len());
    width.is_some_and(|w| joined.contains(&w))
}

struct Parts {
    /// The name of the body's first atom.
    first: String,
    head: Vec<String>,
    from: Vec<String>,
    cond: Vec<String>,
    /// Only where the head has sums or counts.
    group: Vec<String>,
    /// The order of `from` matters.
    ordered: bool,
}

impl Parts {
    /// Always with a `WHERE`, which `ON CONFLICT` needs before it.
    fn rest(&self) -> String {
        let join = if self.ordered { " CROSS JOIN " } else { ", " };
        let mut s = String::new();
        if !self.from.is_empty() {
            s += &format!(" FROM {}", self.from.join(join));
        }
        let cond = self.cond.join(" AND ");
        s = s + " WHERE " + if cond.is_empty() { "1" } else { &cond };
        if !self.group.is_empty() {
            s += &format!(" GROUP BY {}", self.group.join(", "));
        }
        s
    }
}

impl Compiler {
    fn new(schema: &Arc<Schema>, query: Option<&IrRule>, ways: &Ways, start: bool) -> Compiler {
        Compiler {
            stored: None,
            schema: Arc::clone(schema),
            demands: HashMap::new(),
            ways: ways.clone(),
            nots: Vec::new(),
            scope: String::new(),
            scopes: 0,
            outer: HashMap::new(),
            start,
            query: query.cloned(),
            setup: Vec::new(),
            needs: BTreeSet::new(),
            joins: Vec::new(),
            uses: Uses::new(),
            indexes: BTreeSet::new(),
            steps: Vec::new(),
            tables: Vec::new(),
            known_tables: HashMap::new(),
            ctes: Vec::new(),
            known: HashMap::new(),
            planned: 0,
            sql: Sql::default(),
        }
    }

    /// Write one statement. Others may have to be written on the way.
    fn statement(&mut self, f: impl FnOnce(&mut Self) -> String) -> Sql {
        let ctes = std::mem::take(&mut self.ctes);
        let known = std::mem::take(&mut self.known);
        let sql = std::mem::take(&mut self.sql);
        let planned = std::mem::take(&mut self.planned);
        let text = f(self);
        self.planned = planned;
        self.ctes = ctes;
        self.known = known;
        let done = std::mem::replace(&mut self.sql, sql);
        Sql { text, ..done }
    }

    fn with(&self) -> String {
        if self.ctes.is_empty() {
            String::new()
        } else {
            format!("WITH {}\n", self.ctes.join(",\n"))
        }
    }

    fn mark(&mut self, name: String) -> String {
        if !self.sql.marks.contains(&name) {
            self.sql.marks.push(name.clone());
        }
        name
    }

    fn value(&mut self, t: &T, vars: &HashMap<String, String>) -> String {
        match t {
            T::Var(v) => vars.get(v).cloned().unwrap_or_else(|| {
                // `check` leaves none, so we made a mistake on the way.
                self.sql.unbound.get_or_insert_with(|| v.clone());
                "NULL".into()
            }),
            T::Const(v) => {
                let name = format!("$k{}", self.sql.consts.len());
                self.sql.consts.push((name.clone(), v.clone()));
                name
            }
            T::Param(p) if self.outer.contains_key(p) => self.outer[p].clone(),
            T::Param(p) => {
                if !self.sql.params.contains(p) {
                    self.sql.params.push(p.clone());
                }
                format!("$p_{p}")
            }
            T::Calc(op, a, b) => {
                let (a, b) = (self.value(a, vars), self.value(b, vars));
                format!("({a} {} {b})", op.sql())
            }
            T::Call(f, args) => {
                let args: Vec<String> = args.iter().map(|t| self.value(t, vars)).collect();
                f.sql(&args)
            }
            T::As(_, t) => self.value(t, vars),
            T::Test(t) => self.test(t, vars),
            T::Fits(base, t) => {
                // `abs` of the smallest int is an error. It depends on the
                // value, or the database would compute it ahead of time.
                let v = self.value(t, vars);
                let mut far = format!("typeof({v}) = 'real'");
                if let Some((from, to)) = types::range(*base) {
                    far += &format!(" OR {v} NOT BETWEEN {from} AND {to}");
                }
                format!(
                    "CASE WHEN {far} \
                     THEN abs(({v} IS NULL) - 9223372036854775807 - 1) ELSE {v} END"
                )
            }
        }
    }

    fn test(&mut self, t: &Test, vars: &HashMap<String, String>) -> String {
        let mut join = |of: &[Test], with: &str| {
            let of: Vec<String> = of.iter().map(|t| self.test(t, vars)).collect();
            format!("({})", of.join(with))
        };
        match t {
            Test::All(of) => join(of, " AND "),
            Test::Any(of) => join(of, " OR "),
            Test::Not(t) => format!("NOT {}", self.test(t, vars)),
            Test::Cmp(op, a, b, _) => {
                // Divided by zero, it is null, and `NOT` of that isn't true either.
                let mut divisors = Vec::new();
                a.divisors(&mut divisors);
                b.divisors(&mut divisors);
                // A caller's 0 may have come in the place of a variable.
                divisors.retain(|d| zero(d) || !matches!(d, T::Const(_)));
                let mut all: Vec<String> = Vec::new();
                for d in &divisors {
                    let test = format!("{} <> 0", self.value(d, vars));
                    all.push(test);
                }
                let (a, b) = (self.value(a, vars), self.value(b, vars));
                all.push(format!("{a} {} {b}", op.sql()));
                format!("({})", all.join(" AND "))
            }
        }
    }

    /// `of`: the alias of the atom's table.
    fn column(&self, a: &IrAtom, i: usize, of: &str) -> String {
        let of = format!("{of}.");
        match self.schema.stored(&a.rel).map(|r| r.cols.get(i)) {
            Some(Some(c)) => c.exact(&of),
            Some(None) => of + "_rowid_",
            None => format!("{of}c{i}"),
        }
    }

    /// Which rows of an atom's table count, if not all.
    fn then(&mut self, a: &IrAtom, of: &str) -> Option<String> {
        let then = self.schema.stored(&a.rel)?.then?;
        let at = self.value(&T::Const(Value::Int(then.at)), &HashMap::new());
        Some(then.sql(of, &at))
    }

    fn source(&mut self, a: &IrAtom, rule: &IrRule, delta: Option<&Delta>) -> String {
        if let Some(what) = Search::of(&a.rel) {
            return format!("temp.{}", quote(&self.matches(&a.rel, what)));
        }
        if let Some(r) = self.schema.stored(&a.rel) {
            let counted = |a: &Option<Agg>| matches!(a, Some(Agg::Sum | Agg::Avg | Agg::Count));
            if r.unique || !rule.aggs.iter().any(counted) {
                return r.from();
            }
            // Repeated rows are one fact.
            // Whoever reads this converts them.
            let raw = |c: &Col| match c.loose {
                true => c.exact(""),
                false => quote(&c.sql),
            };
            let cols: Vec<String> = r
                .cols
                .iter()
                .map(|c| format!("{} AS {}", raw(c), quote(&c.sql)))
                .collect();
            let (cols, table) = (cols.join(", "), r.from());
            if a.args.len() > r.cols.len() {
                // They have the same texts, so one of them will do.
                let same: Vec<String> = r.cols.iter().map(|c| c.exact("")).collect();
                return format!(
                    "(SELECT min(_rowid_) AS _rowid_, {cols} FROM {table} GROUP BY {})",
                    same.join(", ")
                );
            }
            return format!("(SELECT DISTINCT {cols} FROM {table})");
        }
        if let Some((_, t)) = self.stored.as_ref().filter(|s| s.0 == a.rel) {
            return quote(t);
        }
        if let Some(t) = delta.and_then(|d| d.tables.get(&a.rel)) {
            return format!("temp.{}", quote(t));
        }
        if let Some(Instead { rel, .. }) = self.demand(a, rule) {
            let args = a.args.clone();
            return self.source(&IrAtom { rel, args }, rule, delta);
        }
        // A CTE inside a loop would be computed again every round.
        let table = delta.is_some()
            || self.schema.groups.contains_key(&a.rel)
            || self.schema.merge(&a.rel).is_some();
        if table {
            format!("temp.{}", quote(&self.table(a, rule)))
        } else {
            self.cte(a, rule)
        }
    }

    /// The temporary table for what a `match` finds.
    fn matches(&mut self, atom: &str, what: Search) -> String {
        if let Some(name) = self.known_tables.get(atom) {
            return name.clone();
        }
        let name = format!("_dl_t{}_match", self.tables.len());
        self.setup.push(format!(
            "CREATE TEMP TABLE {} (c0 INTEGER PRIMARY KEY, c1 REAL NOT NULL)",
            quote(&name)
        ));
        self.tables.push(name.clone());
        self.known_tables.insert(atom.to_string(), name.clone());
        self.steps.push(Step::Search {
            what,
            table: name.clone(),
            temp: false,
        });
        name
    }

    fn parts(&mut self, rule: &IrRule, delta: Option<&Delta>) -> Parts {
        self.parts_of(rule, delta, None)
    }

    /// `goal`: the rule is a body in a `not`.
    fn parts_of(&mut self, rule: &IrRule, delta: Option<&Delta>, goal: Option<&Goal>) -> Parts {
        self.uses.extend(uses(rule));
        // Start from new rows, or from the values that `demand` found. The
        // database knows nothing about those, and finds good orders without
        // them.
        let search = |l: &L| matches!(l, L::Is(a) if Search::of(&a.rel).is_some());
        let search = rule.body.iter().position(search);
        // Otherwise `source` may give a subquery, which has no index.
        let tables = rule.body.iter().all(|l| match l {
            L::Is(a) | L::Not(a) => {
                Search::of(&a.rel).is_none() && self.schema.stored(&a.rel).is_some_and(|r| r.unique)
            }
            L::Cmp(..) => true,
        });
        let first = match (delta, rule.body.first()) {
            (Some(d), _) => Some(d.at),
            // Or from the texts with the right words. The database would look at
            // every text there is.
            (None, _) if search.is_some() => search,
            (None, Some(L::Is(a))) if ours(&a.rel) && (rule.aggs.is_empty() || tables) => Some(0),
            _ => None,
        };
        let (order, mut indexes) = match first {
            // `Probe` made sure that it needs no more indexes, except in tests.
            None if goal.is_some() => join_order(&self.schema, rule, None),
            None => {
                let join = joins(&self.schema, rule);
                self.joins.extend(join.filter(|j| !self.joins.contains(j)));
                ((0..rule.body.len()).collect(), Vec::new())
            }
            Some(at) => join_order(&self.schema, rule, Some(at)),
        };
        if delta.is_none() && !rule.aggs.is_empty() && !tables {
            indexes.clear();
        }
        let mut vars: HashMap<String, String> = HashMap::new();
        let (mut from, mut cond) = (Vec::new(), Vec::new());
        let mut start = String::new();
        // Conditions wait until every variable has a column.
        let mut wait: Vec<(String, &T)> = Vec::new();
        for l in order {
            let L::Is(a) = &rule.body[l] else { continue };
            let alias = format!("{}t{}", self.scope, from.len());
            if l == 0 {
                start = alias.clone();
            }
            let source = self.source(a, rule, delta);
            let mut index = self.indexed(a, l, &source, &indexes);
            let width = self.schema.stored(&a.rel).map(|r| r.cols.len());
            let window = delta.is_some_and(|d| d.atoms.contains(&l) && !d.merge);
            // In a subquery, `rowid` is a column.
            let known = |t: &Option<T>| match t {
                Some(T::Var(v)) => vars.contains_key(v),
                t => t.is_some(),
            };
            let by_rowid = window || width.and_then(|w| a.args.get(w)).is_some_and(known);
            if window && l != delta.map_or(l, |d| d.at) && a.args.first().is_some_and(known) {
                // Every other atom of a recursion has a window too, but is
                // better looked up by its key, which starts with this column.
                if index.is_empty() {
                    let table = source.trim_start_matches("temp.").trim_matches('"');
                    index = format!(
                        " INDEXED BY {}",
                        quote(&format!("sqlite_autoindex_{table}_1"))
                    );
                }
            } else if by_rowid && index.is_empty() && !source.starts_with('(') {
                index = format!(" {BY_ROWID}");
            }
            from.push(format!("{source} AS {alias}{index}"));
            if let Some(d) = delta.filter(|d| d.atoms.contains(&l)) {
                cond.extend(self.window(d, l, &a.rel, &alias));
            }
            cond.extend(self.then(a, &alias));
            for (i, t) in a.args.iter().enumerate() {
                let Some(t) = t else { continue };
                let col = self.column(a, i, &alias);
                match t {
                    T::Const(Value::Null) => cond.push(format!("{col} IS NULL")),
                    T::Var(v) if !vars.contains_key(v) => {
                        let rel = self.schema.rels.get(&a.rel);
                        if rel.is_some_and(|r| r.cols.get(i).is_some_and(|c| c.nullable)) {
                            cond.push(format!("{col} IS NOT NULL"));
                        }
                        vars.insert(v.clone(), col);
                    }
                    t => wait.push((col, t)),
                }
            }
        }
        for (col, t) in wait {
            cond.push(format!("{col} = {}", self.value(t, &vars)));
        }
        let hidden = hidden(&self.schema, rule);
        for (n, l) in rule.body.iter().enumerate() {
            match l {
                L::Is(_) => {}
                L::Cmp(_, T::Test(t), _) => cond.push(self.test(t, &vars)),
                L::Cmp(op, a, b) => {
                    let (a, b) = (self.value(a, &vars), self.value(b, &vars));
                    cond.push(format!("{a} {} {b}", op.sql()));
                }
                L::Not(a) => {
                    let goals = match goal {
                        Some(g) => g.nots.get(&n).cloned(),
                        None => self.goals(rule, a, delta),
                    };
                    if let Some(goals) = goals {
                        for g in goals {
                            cond.push(self.none(&g, &vars));
                        }
                        continue;
                    }
                    let mut source = self.source(a, rule, delta);
                    let index = self.indexed(a, n, &source, &indexes);
                    let table = source.starts_with("temp.")
                        || self.schema.stored(&a.rel).is_some() && !source.starts_with('(')
                        || self.stored.as_ref().is_some_and(|s| s.0 == a.rel);
                    if index.is_empty() && table && hidden.contains(&n) {
                        source = format!("(SELECT * FROM {source})");
                    }
                    // By one name, Turso takes the index of one for that of another.
                    let alias = format!("{}n{n}", self.scope);
                    let mut inner: Vec<String> = self.then(a, &alias).into_iter().collect();
                    for (i, t) in a.args.iter().enumerate() {
                        let Some(t) = t else { continue };
                        let col = self.column(a, i, &alias);
                        inner.push(if *t == T::Const(Value::Null) {
                            format!("{col} IS NULL")
                        } else {
                            format!("{col} = {}", self.value(t, &vars))
                        });
                    }
                    let mut s = format!("NOT EXISTS (SELECT 1 FROM {source} AS {alias}{index}");
                    if !inner.is_empty() {
                        s += &format!(" WHERE {}", inner.join(" AND "));
                    }
                    cond.push(s + ")");
                }
            }
        }
        let mut head: Vec<String> = Vec::new();
        for (i, t) in rule.head.iter().enumerate() {
            let count = matches!(rule.aggs.get(i), Some(Some(Agg::Count)));
            head.push(if count {
                String::new()
            } else {
                self.value(t, &vars)
            });
        }
        let mut group = Vec::new();
        for (h, agg) in head.iter_mut().zip(&rule.aggs) {
            *h = match agg {
                None => {
                    group.push(h.clone());
                    continue;
                }
                Some(Agg::Sum) => format!("sum({h})"),
                Some(Agg::Avg) => format!("avg({h})"),
                Some(Agg::Count) => "count(*)".into(),
                Some(Agg::Distinct) => format!("count(DISTINCT {h})"),
                Some(Agg::Min) => format!("min({h})"),
                Some(Agg::Max) => format!("max({h})"),
                Some(Agg::Nth(_)) => format!("min({h})"),
            };
        }
        if let Some(Agg::Nth(n)) = rule.aggs.last().copied().flatten() {
            // The smallest of the first few in each group.
            let last = rule
                .head
                .last()
                .map_or(String::new(), |t| self.value(t, &vars));
            let mut cols: Vec<String> = group
                .iter()
                .enumerate()
                .map(|(i, g)| format!("{g} AS g{i}"))
                .collect();
            cols.push(format!("{last} AS v"));
            let within = match group.is_empty() {
                true => String::new(),
                false => format!("PARTITION BY {} ", group.join(", ")),
            };
            let join = if first.is_some() || goal.is_some() {
                " CROSS JOIN "
            } else {
                ", "
            };
            let cond = if cond.is_empty() {
                "1".to_string()
            } else {
                cond.join(" AND ")
            };
            let rows = format!(
                "(SELECT {}, row_number() OVER ({within}ORDER BY {last} DESC) AS n FROM {} WHERE \
                 {cond}) AS _dl_top",
                cols.join(", "),
                from.join(join),
            );
            group = (0..group.len()).map(|i| format!("_dl_top.g{i}")).collect();
            head = group
                .iter()
                .cloned()
                .chain(["min(_dl_top.v)".into()])
                .collect();
            if group.is_empty() {
                group.push("1 = 1".into());
            }
            return Parts {
                first: start,
                head,
                from: vec![rows],
                cond: vec![format!("_dl_top.n <= {n}")],
                group,
                ordered: false,
            };
        }
        if group.is_empty() && !rule.aggs.is_empty() {
            // Without a GROUP BY, no matches would still give a row.
            group.push("1 = 1".into());
        }
        Parts {
            first: start,
            head,
            from,
            cond,
            group,
            ordered: first.is_some() || goal.is_some(),
        }
    }

    /// The bodies to look into for `a`, a `not` in `rule`. Nothing if a table has its rows, or if
    /// it's better to find them all first.
    fn goals(&mut self, rule: &IrRule, a: &IrAtom, delta: Option<&Delta>) -> Option<Vec<Goal>> {
        if self.schema.stored(&a.rel).is_some() {
            return None;
        }
        let probe = Probe {
            schema: &self.schema,
            rows: &self.ways.rows,
            always: self.ways.probe == Probing::Always,
        };
        let found = match () {
            _ if self.ways.probe == Probing::Never => Err("that is switched off"),
            _ if self.stored.is_some() || delta.is_some() => Err("it is read in a recursion"),
            _ => probe.goals(rule, a),
        };
        let way = (a.rel.clone(), found.as_ref().err().copied());
        if !self.nots.contains(&way) {
            self.nots.push(way);
        }
        found.ok()
    }

    /// That a body finds nothing. `vars`: the columns of the rule around it.
    fn none(&mut self, goal: &Goal, vars: &HashMap<String, String>) -> String {
        for (v, col) in vars {
            self.outer.insert(outer(goal.depth, v), col.clone());
        }
        self.scopes += 1;
        let before = std::mem::replace(&mut self.scope, format!("x{}_", self.scopes));
        let p = self.parts_of(&goal.rule, None, Some(goal));
        self.scope = before;
        format!("NOT EXISTS (SELECT 1{})", p.rest())
    }

    /// Names the index made for this lookup. Left to itself, the database often
    /// prefers one that starts with a constant.
    fn indexed(
        &mut self,
        a: &IrAtom,
        l: usize,
        source: &str,
        of: &[(usize, Vec<usize>)],
    ) -> String {
        let Some((_, cols)) = of.iter().find(|i| i.0 == l) else {
            return String::new();
        };
        let name = match self.schema.stored(&a.rel) {
            Some(r) => {
                self.needs.insert((a.rel.clone(), cols.clone()));
                let cols: Vec<&str> = cols.iter().map(|i| r.cols[*i].name.as_str()).collect();
                index_name(&r.name, &cols)
            }
            None if self.stored.as_ref().is_some_and(|s| s.0 == a.rel) => {
                self.needs.insert((a.rel.clone(), cols.clone()));
                let cols: Vec<String> = cols.iter().map(|i| format!("c{i}")).collect();
                let cols: Vec<&str> = cols.iter().map(String::as_str).collect();
                index_name(&a.rel, &cols)
            }
            None => {
                // Only a table can have an index.
                let Some(table) = source.strip_prefix("temp.") else {
                    return String::new();
                };
                let table = table.trim_matches('"');
                self.indexes.insert((table.to_string(), cols.clone()));
                temp_index(table, cols)
            }
        };
        format!(" INDEXED BY {name}")
    }

    /// Which rows a recursive atom reads: new ones for the atom at `d.at`. Two
    /// atoms both reading new rows would find each pair twice, so atoms before
    /// it read only older rows, and atoms after it all rows up to this round.
    fn window(&mut self, d: &Delta, l: usize, rel: &str, alias: &str) -> Vec<String> {
        if d.merge {
            if l != d.at {
                return Vec::new();
            }
            return vec![format!("{alias}.r = {}", self.mark("$round".into()))];
        }
        let n = d.tables.keys().position(|r| r == rel).unwrap_or(0);
        let mut out = Vec::new();
        if l == d.at {
            out.push(format!(
                "{alias}._rowid_ > {}",
                self.mark(format!("$lo{n}"))
            ));
        }
        let top = if l < d.at { "$lo" } else { "$hi" };
        out.push(format!(
            "{alias}._rowid_ <= {}",
            self.mark(format!("{top}{n}"))
        ));
        out
    }

    /// The rules of a relation, if `query` asks for all of it. That saves sorting
    /// out equal rows a second time.
    fn whole(&self, query: &IrRule) -> Option<Vec<IrRule>> {
        let [L::Is(a)] = &query.body[..] else {
            return None;
        };
        let vars = |t: &T| matches!(t, T::Var(_));
        let same = query.head.len() == a.args.len()
            && query
                .head
                .iter()
                .zip(&a.args)
                .all(|(h, t)| Some(h) == t.as_ref() && vars(h));
        let twice = |(i, h): (usize, &T)| query.head[..i].contains(h);
        if query.head.is_empty()
            || !same
            || query.head.iter().enumerate().any(twice)
            || self.schema.rels.contains_key(&a.rel)
            || self.schema.groups.contains_key(&a.rel)
        {
            return None;
        }
        self.schema.rules.get(&a.rel).cloned()
    }

    /// All that these rules find.
    fn union(&mut self, rules: &[IrRule]) -> String {
        let all = rules.iter().map(|r| self.select(r, false));
        all.collect::<Vec<_>>().join(" UNION ")
    }

    fn select(&mut self, rule: &IrRule, row: bool) -> String {
        let mut p = self.parts(rule, None);
        if row {
            p.head.insert(0, format!("{}._rowid_", p.first));
        }
        let head: Vec<String> = p
            .head
            .iter()
            .enumerate()
            .map(|(i, h)| format!("{h} AS c{i}"))
            .collect();
        let head = if head.is_empty() {
            "1".to_string()
        } else if once(&self.schema, rule, true) {
            head.join(", ")
        } else {
            format!("DISTINCT {}", head.join(", "))
        };
        format!("SELECT {head}{}", p.rest())
    }

    /// Add what a rule for `rel` finds to `table`.
    fn insert(&mut self, rel: &str, table: &str, rule: &IrRule, delta: Option<&Delta>) -> Sql {
        let merge = self.schema.merge(rel);
        self.statement(|c| {
            let p = c.parts(rule, delta);
            let mut cols: Vec<String> = (0..p.head.len()).map(|i| format!("c{i}")).collect();
            let rest = p.rest();
            let mut head = p.head;
            let (into, table) = (place(table), quote(table));
            let Some((m, how)) = merge else {
                let cols = cols.join(", ");
                return format!(
                    "INSERT INTO {into} ({cols})\n{}SELECT {}{rest} \
                     ON CONFLICT ({cols}) DO NOTHING",
                    c.with(),
                    head.join(", ")
                );
            };
            let others = |list: &[String], none: &str| {
                let mut l = list.to_vec();
                l.remove(m);
                if l.is_empty() {
                    none.to_string()
                } else {
                    l.join(", ")
                }
            };
            let (group, key) = (others(&head, "1 = 1"), others(&cols, "one"));
            let better = match how {
                Merge::Min => "<",
                Merge::Max => ">",
            };
            head[m] = format!("{}({})", how.name(), head[m]);
            head.push(match delta {
                None if c.stored.is_none() => "0".into(),
                _ => c.mark("$next".into()),
            });
            cols.push("r".into());
            format!(
                "INSERT INTO {into} ({})\n{}SELECT {}{rest} GROUP BY {group} \
                 ON CONFLICT ({key}) DO UPDATE SET c{m} = excluded.c{m}, r = excluded.r \
                 WHERE excluded.c{m} {better} {table}.c{m}",
                cols.join(", "),
                c.with(),
                head.join(", "),
            )
        })
    }

    /// As `insert`, for a rule that starts from the rows wanted. One way to get
    /// each is enough, so the search ends there.
    fn put_back(&mut self, rel: &str, table: &str, rule: &IrRule) -> Sql {
        if self.schema.merge(rel).is_some() {
            return self.insert(rel, table, rule, None);
        }
        self.statement(|c| {
            // The first atom has the whole head.
            let width = rule.head.len();
            let head = Vec::new();
            let mut p = c.parts(
                &IrRule {
                    head,
                    ..rule.clone()
                },
                None,
            );
            let cols: Vec<String> = (0..width).map(|i| format!("c{i}")).collect();
            let head: Vec<String> = cols.iter().map(|c| format!("{}.{c}", p.first)).collect();
            let start = p.from.remove(0);
            let cols = cols.join(", ");
            format!(
                "INSERT INTO {} ({cols})\nSELECT {} FROM {start} \
                 WHERE EXISTS (SELECT 1{}) ON CONFLICT ({cols}) DO NOTHING",
                place(table),
                head.join(", "),
                p.rest()
            )
        })
    }

    /// The columns of `rel` whose value the caller may fix before `rel` is
    /// computed. Not the merged one: the smallest value above 5 isn't the
    /// smallest value, when that is above 5. In a recursive relation, only
    /// those that every recursive call passes on unchanged.
    fn open(&self, rel: &str, width: usize) -> Vec<bool> {
        if !self.ways.push {
            return vec![false; width];
        }
        let mut open = vec![true; width];
        if let Some((m, _)) = self.schema.merge(rel) {
            open[m] = false;
        }
        for r in self.schema.rules.get(rel).into_iter().flatten() {
            for (open, agg) in open.iter_mut().zip(&r.aggs) {
                *open &= agg.is_none();
            }
        }
        match self.schema.groups.get(rel) {
            None => {}
            Some(group) if group.len() > 1 => open.fill(false),
            Some(_) => {
                for r in &self.schema.rules[rel] {
                    for l in self.schema.recursive_atoms(rel, r) {
                        let L::Is(a) = &r.body[l] else { continue };
                        for (i, open) in open.iter_mut().enumerate() {
                            *open &= a.args[i].as_ref() == Some(&r.head[i]);
                        }
                    }
                }
            }
        }
        open
    }

    /// What `caller` knows about the rows it wants from `call`.
    fn wants(&self, call: &IrAtom, caller: &IrRule) -> (Vec<Option<T>>, Vec<L>) {
        let open = self.open(&call.rel, call.args.len());
        let given = call
            .args
            .iter()
            .zip(&open)
            .map(|(t, open)| t.clone().filter(|t| *open && t.fixed()))
            .collect();
        (given, self.guards(call, caller, &open))
    }

    /// The relation to read instead of a recursive one, if what `caller` knows
    /// can start the recursion.
    fn demand(&mut self, call: &IrAtom, caller: &IrRule) -> Option<Instead> {
        if !self.ways.push
            || !self.start
            || ours(&call.rel)
            || !self.schema.groups.contains_key(&call.rel)
        {
            return None;
        }
        let merge = self.schema.merge(&call.rel).map(|m| m.0);
        let any: Vec<bool> = (0..call.args.len()).map(|i| Some(i) != merge).collect();
        let fixed = |(t, any): (&Option<T>, &bool)| t.clone().filter(|t| *any && t.fixed());
        let given: Vec<Option<T>> = call.args.iter().zip(&any).map(fixed).collect();
        let guards = self.guards(call, caller, &any);
        let id = format!("{} {given:?} {guards:?}", call.rel);
        if let Some(done) = self.demands.get(&id) {
            return done.clone();
        }
        let open = self.open(&call.rel, call.args.len());
        let schema = Arc::make_mut(&mut self.schema);
        let out = demand(schema, &call.rel, &given, &guards, &open, &slot);
        self.demands.insert(id, out.clone());
        out
    }

    /// A rule with the caller's knowledge added, or nothing if it can't match.
    fn adapt(rule: &IrRule, given: &[Option<T>], guards: &[L]) -> Option<IrRule> {
        let mut r = rule.clone();
        for (i, g) in given.iter().enumerate() {
            let Some(g) = g else { continue };
            match r.head[i].clone() {
                T::Var(v) => {
                    subst_body(&mut r.body, &v, g);
                    r.head.iter_mut().for_each(|t| subst(t, &v, g));
                }
                h if h == *g => {}
                T::Const(_) if matches!(g, T::Const(_)) => return None,
                h => r.body.push(L::Cmp(Op::Eq, h, g.clone())),
            }
        }
        // Rules of ours have variables called like slots, so first give the
        // slots other names. One by one, a slot could be replaced twice.
        let mut extra = guards.to_vec();
        let other = |i: usize| format!("#slot{i}");
        for i in 0..r.head.len() {
            subst_body(&mut extra, &slot(i), &T::Var(other(i)));
        }
        for (i, h) in r.head.iter().enumerate() {
            subst_body(&mut extra, &other(i), h);
        }
        // Changed rows come first, since there are few of them.
        let (first, rest): (Vec<L>, Vec<L>) =
            (extra.into_iter()).partition(|l| matches!(l, L::Is(a) if guard::starts(&a.rel)));
        r.body.splice(0..0, first);
        r.body.extend(rest);
        Some(r)
    }

    /// The CTE for a call to a derived relation from `caller`, or a temporary table.
    fn cte(&mut self, call: &IrAtom, caller: &IrRule) -> String {
        let (given, guards) = self.wants(call, caller);
        let id = format!("{} {given:?} {guards:?}", call.rel);
        if let Some((name, own)) = self.known.get(&id) {
            self.planned += own;
            return name.clone();
        }
        if let Some(name) = self.known_tables.get(&id) {
            return format!("temp.{}", quote(name));
        }
        let (planned, sql) = (std::mem::take(&mut self.planned), self.sql.clone());
        let (ctes, known) = (self.ctes.len(), self.known.clone());
        let schema = Arc::clone(&self.schema);
        let rules = schema.rules[&call.rel].iter();
        let rules: Vec<IrRule> = rules
            .filter_map(|r| Self::adapt(r, &given, &guards))
            .collect();
        let width = call.args.len();
        let text = match rules.is_empty() {
            true => format!("SELECT {} WHERE 0", vec!["NULL"; width].join(", ")),
            false => self.union(&rules),
        };
        let own = 1 + std::mem::replace(&mut self.planned, planned);
        if own > MOST_PLANNED {
            // Forget what this has written.
            self.ctes.truncate(ctes);
            (self.known, self.sql) = (known, sql);
            return format!("temp.{}", quote(&self.table(call, caller)));
        }
        self.planned += own;
        let name = quote(&format!("_dl_{}_{}", call.rel, self.ctes.len()));
        let cols: Vec<String> = (0..width).map(|i| format!("c{i}")).collect();
        self.ctes.push(format!(
            "{name}({}) AS MATERIALIZED ({text})",
            cols.join(", ")
        ));
        self.known.insert(id, (name.clone(), own));
        name
    }

    /// The temporary table for a call from `caller`, with the steps that fill
    /// it and the rest of its recursive group.
    fn table(&mut self, call: &IrAtom, caller: &IrRule) -> String {
        let (given, guards) = self.wants(call, caller);
        let id = |rel: &str| format!("{rel} {given:?} {guards:?}");
        if let Some(name) = self.known_tables.get(&id(&call.rel)) {
            return name.clone();
        }
        let schema = Arc::clone(&self.schema);
        let group = match schema.groups.get(&call.rel) {
            Some(g) => g.clone(),
            None => vec![call.rel.clone()],
        };
        let (group, folded) = self.fold(&call.rel, group);
        let mut tables = BTreeMap::new();
        for rel in &group {
            let name = format!("_dl_t{}_{rel}", self.tables.len());
            self.tables.push(name.clone());
            // A larger group shares nothing with its callers, but its members
            // differ in width, so each has its own list of nothings.
            let width = self.width(rel);
            let id = if *rel == call.rel {
                id(rel)
            } else {
                format!("{rel} {:?} []", vec![None::<T>; width])
            };
            self.known_tables.insert(id, name.clone());
            let ddl = self.create(rel, &name);
            self.setup.push(ddl);
            tables.insert(rel.clone(), name);
        }

        let (mut fill, mut each, mut grows) = (Vec::new(), Vec::new(), false);
        for (rel, table) in &tables {
            let own = folded.get(rel).or_else(|| schema.rules.get(rel));
            for r in own.into_iter().flatten() {
                let atoms = schema.recursive_atoms(rel, r);
                if atoms.is_empty() {
                    if let Some(r) = Self::adapt(r, &given, &guards) {
                        fill.push(Step::Fill(self.insert(rel, table, &r, None)));
                    }
                    continue;
                }
                grows |= calculates(r);
                self.repeat(rel, table, r, &tables, &mut each);
            }
        }
        self.steps.extend(fill);
        let starts = self.demands.values().flatten();
        let starts = starts.filter_map(|d| d.starts.as_ref());
        for (from, (rel, col)) in starts {
            if let (Some(t), Some(r)) = (tables.get(from), schema.stored(rel)) {
                self.steps.push(Step::Count {
                    starts: t.clone(),
                    of: (r.cols[*col].exact(""), r.from()),
                });
            }
        }
        let name = tables[&call.rel].clone();
        if !each.is_empty() {
            let spread = self.spread(&call.rel, &name);
            self.steps.push(Step::Loop(Loop {
                tables: tables.into_iter().map(|(rel, t)| (t, rel)).collect(),
                merge: schema.merge(&call.rel).is_some(),
                grows,
                each,
                spread,
            }));
        }
        name
    }

    /// A smaller group for `call`, and the rules of those left in it. A relation that doesn't
    /// use itself can go into the rules that read it. That is one table less to fill, and
    /// often fewer rounds. Only if there are three or more, if nobody else reads it, and if
    /// no rule gets more recursive atoms. Circles of 3 to 6 relations took 1.4 to 2.3 times
    /// less, and a program with such rules 1.4 times as long.
    fn fold(
        &self,
        call: &str,
        mut group: Vec<String>,
    ) -> (Vec<String>, BTreeMap<String, Vec<IrRule>>) {
        let schema = &self.schema;
        let mut rules = BTreeMap::new();
        if group.len() < 3
            || self.query.is_none()
            || group.iter().any(|r| schema.merge(r).is_some())
        {
            return (group, rules);
        }
        for rel in &group {
            rules.insert(rel.clone(), schema.rules[rel].clone());
        }
        let reads = |r: &IrRule, rel: &str| {
            let own = |l: &&L| matches!(l, L::Is(a) | L::Not(a) if a.rel == rel);
            r.body.iter().filter(own).count()
        };
        let outside: Vec<&IrRule> = (schema.rules.iter())
            .filter(|(rel, _)| !group.contains(rel))
            .flat_map(|(_, of)| of)
            .chain(&self.query)
            .collect();
        // Their size says how to go on.
        let starts = self
            .demands
            .values()
            .flatten()
            .filter_map(|d| d.starts.as_ref());
        let starts: Vec<&String> = starts.map(|(from, _)| from).collect();
        // For new names, which must not come twice.
        let mut n = 0;
        while group.len() > 2 {
            let next = group.iter().find_map(|rel| {
                let own = &rules[rel];
                let times: usize = rules.values().flatten().map(|r| reads(r, rel)).sum();
                if rel == call
                    || starts.contains(&rel)
                    || own.iter().any(|r| reads(r, rel) > 0)
                    || own.iter().any(|r| schema.recursive_atoms(rel, r).len() > 1)
                    // Its table notices a number that is too large.
                    || own.iter().any(guard::calculates)
                    || (own.len() > 1 && times > 1)
                    || outside.iter().any(|r| reads(r, rel) > 0)
                {
                    return None;
                }
                let mut new = rules.clone();
                new.remove(rel);
                for of in new.values_mut() {
                    let mut open = std::mem::take(of);
                    while let Some(r) = open.pop() {
                        let here = |l: &L| matches!(l, L::Is(a) if a.rel == *rel);
                        let Some(at) = r.body.iter().position(here) else {
                            of.push(r);
                            continue;
                        };
                        for other in own {
                            n += 1;
                            open.push(inline(&r, at, other, n));
                        }
                    }
                }
                Some((rel.clone(), new))
            });
            let Some((rel, new)) = next else { break };
            group.retain(|r| *r != rel);
            rules = new;
        }
        (group, rules)
    }

    /// Another way to finish the loop for `rel`, if all of its rules allow that.
    fn spread(&mut self, rel: &str, table: &str) -> Option<Spread> {
        let schema = Arc::clone(&self.schema);
        spread(&schema, rel, table, &mut |r| {
            self.statement(|c| {
                let p = c.parts(r, None);
                format!("{}SELECT {}{}", c.with(), p.head.join(", "), p.rest())
            })
        })
    }

    /// The statements for a recursive rule, one for each recursive atom.
    fn repeat(
        &mut self,
        rel: &str,
        table: &str,
        rule: &IrRule,
        tables: &BTreeMap<String, String>,
        each: &mut Vec<(usize, Sql)>,
    ) {
        let own = |l: &L| matches!(l, L::Is(a) if tables.contains_key(&a.rel));
        let atoms: Vec<usize> = (0..rule.body.len())
            .filter(|i| own(&rule.body[*i]))
            .collect();
        for at in &atoms {
            let L::Is(a) = &rule.body[*at] else { continue };
            let from = tables.keys().position(|t| *t == a.rel).unwrap_or(0);
            let delta = Delta {
                tables,
                atoms: &atoms,
                at: *at,
                merge: self.schema.merge(rel).is_some(),
            };
            each.push((from, self.insert(rel, table, rule, Some(&delta))));
        }
    }

    fn width(&self, rel: &str) -> usize {
        match self.schema.rels.get(rel) {
            Some(r) => r.cols.len(),
            None => self.schema.derived[rel].len(),
        }
    }

    /// STRICT, so that an int too large to store is an error, not a real.
    fn create(&self, rel: &str, table: &str) -> String {
        let types: Vec<&str> = match self.schema.rels.get(rel) {
            Some(r) => r.cols.iter().map(|c| c.ty.base.sql()).collect(),
            None => self.schema.derived[rel]
                .iter()
                .map(|t| t.base.sql())
                .collect(),
        };
        let mut cols: Vec<String> = types
            .iter()
            .enumerate()
            .map(|(i, t)| format!("c{i} {t} NOT NULL"))
            .collect();
        let merge = self.schema.merge(rel);
        let mut key: Vec<String> = (0..types.len())
            .filter(|i| merge.is_none_or(|m| m.0 != *i))
            .map(|i| format!("c{i}"))
            .collect();
        if merge.is_some() {
            cols.push("r INTEGER NOT NULL".into());
        }
        if key.is_empty() {
            cols.push("one INTEGER NOT NULL DEFAULT 1".into());
            key.push("one".into());
        }
        let name = quote(table);
        let mut s = format!(
            "CREATE TEMP TABLE {name} ({}, UNIQUE ({})) STRICT",
            cols.join(", "),
            key.join(", ")
        );
        if merge.is_some() && self.schema.groups.contains_key(rel) {
            let index = quote(&format!("{table}.r"));
            s += &format!(";\nCREATE INDEX temp.{index} ON {name} (r)");
        }
        s
    }

    /// The caller's conditions that also limit the callee's rows, written over
    /// its columns (`slot`). A variable the callee doesn't see becomes "any
    /// value", which is weaker, so the result still follows from the caller.
    ///
    /// Under a sum or count, an extra atom would count each match once for every
    /// row it finds, so there it must find at most one: its key is known.
    fn guards(&self, call: &IrAtom, caller: &IrRule, open: &[bool]) -> Vec<L> {
        if guard::starts(&call.rel) {
            // Few rows, and the same table for all callers.
            return Vec::new();
        }
        let formal = |t: &T| {
            call.args
                .iter()
                .zip(open)
                .position(|(a, open)| *open && matches!(t, T::Var(_)) && a.as_ref() == Some(t))
                .map(|i| T::Var(slot(i)))
        };
        let mut rules = self.schema.rules.get(&call.rel).into_iter().flatten();
        let summed = rules.any(|r| !r.aggs.is_empty());
        let mut out: Vec<L> = Vec::new();
        for l in &caller.body {
            let g = match l {
                L::Is(a) if self.schema.stored(&a.rel).is_some() || guard::starts(&a.rel) => {
                    if !a.args.iter().flatten().any(T::fixed) && !guard::starts(&a.rel) {
                        continue;
                    }
                    let mut linked = false;
                    let args = a
                        .args
                        .iter()
                        .map(|t| match t.as_ref()? {
                            t if t.fixed() => Some(t.clone()),
                            t => formal(t).inspect(|_| linked = true),
                        })
                        .collect();
                    let args: Vec<Option<T>> = args;
                    let one = self.schema.stored(&a.rel).is_some_and(|r| {
                        !r.key.is_empty() && r.key.iter().all(|k| args[*k].is_some())
                    });
                    if !linked || (summed && !one) {
                        continue;
                    }
                    L::Is(IrAtom {
                        rel: a.rel.clone(),
                        args,
                    })
                }
                L::Cmp(op, a, b) => match (formal(a), formal(b), a, b) {
                    (Some(x), Some(y), ..) => L::Cmp(*op, x, y),
                    (Some(x), None, _, T::Const(_) | T::Param(_)) => L::Cmp(*op, x, b.clone()),
                    (None, Some(y), T::Const(_) | T::Param(_), _) => L::Cmp(*op, a.clone(), y),
                    _ => continue,
                },
                _ => continue,
            };
            if !out.contains(&g) {
                out.push(g);
            }
        }
        out
    }
}

/// Stands for the callee's column `i`. `#` can't appear in a variable's name.
fn slot(i: usize) -> String {
    format!("#{i}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `check` refuses such a rule, so it can only come from a mistake of ours.
    #[test]
    fn a_variable_without_a_value_is_noticed() {
        let schema = Arc::new(Schema::default());
        let rule = |b: T| IrRule {
            head: vec![T::Const(Value::Int(1))],
            body: vec![L::Cmp(Op::Eq, T::Const(Value::Int(1)), b)],
            aggs: Vec::new(),
        };
        let ways = Ways {
            push: true,
            ..Ways::default()
        };
        let plan = compile(&schema, &rule(T::Var("X".into())), &ways, false);
        assert_eq!(plan.query.limit("1").unbound.as_deref(), Some("X"));
        let plan = compile(&schema, &rule(T::Const(Value::Int(1))), &ways, false);
        assert_eq!(plan.query.unbound, None);
    }
}
