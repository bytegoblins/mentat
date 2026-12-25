// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Constraints, against conditions written in Rust over plain sets. A commit succeeds
//! if none of them has a match, and changes nothing otherwise.
//!
//! The engine's own questions can't be the reference, since a check runs like one.
//! They may also make the indexes that a check should make itself, so most cases don't ask
//! any before the last step. The others do, because a question in the middle of a
//! transaction makes stored results follow.
//!
//! What the engine remembers about a transaction has to survive much else: parts of it that
//! are undone or fail, SQL of the caller, triggers, two relations with one table, and rules
//! that come and go. `tools/datalog-alloy/constraint_record.als` has the design.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;

use ephyra::{classify, signature, Source, TestResult};
use mentat_datalog::{Constraint, ConstraintState, Db, Match, Value};
use mentat_turso_conn::TursoConn;
use sql_traits::conn::SqlConn;

type Pairs = BTreeSet<(i64, i64)>;

#[derive(Clone, Debug, Default, PartialEq)]
struct Facts {
    e: Pairs,
    w: BTreeMap<i64, (i64, i64, i64)>,
    on: BTreeSet<i64>,
    /// An existing table that two relations use. A trigger may keep `u` up to date.
    t: Pairs,
    u: BTreeSet<i64>,
    fires: bool,
    /// Has facts, and sometimes a rule.
    tag: BTreeSet<i64>,
    ruled: bool,
    n: BTreeSet<i64>,
    ln: Pairs,
    /// Each with where it leads, if anywhere.
    bo: BTreeMap<i64, Option<i64>>,
}

const TABLES: &str = "CREATE TABLE t (p INTEGER NOT NULL, q INTEGER NOT NULL);
    CREATE TABLE u (x INTEGER NOT NULL)";

const TRIGGERS: &str = "CREATE TRIGGER t_came AFTER INSERT ON t BEGIN
        INSERT INTO u SELECT NEW.q WHERE NOT EXISTS (SELECT 1 FROM u WHERE x = NEW.q);
    END;
    CREATE TRIGGER t_went AFTER DELETE ON t BEGIN DELETE FROM u WHERE x = OLD.p; END";

const TAG: &str = "tag(X) :- e(X, 5).";

const RULES: &str = ".rel e(a: int, b: int)
    .rel t1(p: int, q: int) table \"t\"
    .rel t2(p: int, q: int) table \"t\"
    .rel u(x: int) table \"u\"
    .rel tag(x: int)
    .rel n(id: int) key id
    .rel ln(a: n, b: n) unchecked
    .rel bo(id: int, to: bo?) key id unchecked
    sym(X, Y) :- e(X, Y).     sym(X, Y) :- e(Y, X).
    .rel w(k: int, a: int, b: int, n: int) key k
    .rel on(x: int)
    back(X, Y) :- e(X, Y).    back(X, Z) :- e(X, Y), back(Y, Z).
    two(X, Y) :- e(X, Y).     two(X, Z) :- two(X, Y), two(Y, Z).
    up(X, Y) :- w(_, X, Y, _). up(X, Z) :- up(X, Y), w(_, Y, Z, _).
    odd(X, Y) :- e(X, Y).     odd(X, Z) :- even(X, Y), e(Y, Z).
    even(X, Z) :- odd(X, Y), e(Y, Z).
    deg(X, count(Y)) :- e(X, Y).
    tot(A, sum(N)) :- w(_, A, _, N).
    finds(X, Y) :- back(X, Y), on(Y).
    finds(X, X) :- u(X), w(_, X, _, _).
    calm(X) :- tag(X), not finds(X, _).
    calm(X) :- n(X), not e(X, _).
    next(Y) :- on(X), Y = X + 1.
    hop(X, Z) :- e(X, Y), w(_, Y, Z, _).
    loose(X, Y) :- e(X, Y), not ln(X, Y).
    skip(X, Y) :- loose(X, Y).   skip(X, Z) :- skip(X, Y), loose(Y, Z).
    same(X, X) :- u(X).
    some(X) :- e(X, 5).          some(X) :- ln(X, Y), e(Y, _).
    any(X) :- ln(X, _).          any(X) :- u(X), ln(_, _).\n";

/// Each with whether it has a match.
const DENIALS: [(&str, fn(&Facts) -> bool); 60] = [
    ("e(X, X)", |f| f.e.iter().any(|(a, b)| a == b)),
    ("e+(X, X)", |f| paths(&f.e).iter().any(|(a, b)| a == b)),
    ("back(X, X)", |f| paths(&f.e).iter().any(|(a, b)| a == b)),
    ("two(X, X)", |f| paths(&f.e).iter().any(|(a, b)| a == b)),
    ("e+(1, 3)", |f| paths(&f.e).contains(&(1, 3))),
    ("back(X, 3), X > 3", |f| {
        paths(&f.e).iter().any(|(a, b)| *a > 3 && *b == 3)
    }),
    ("back(2, X), on(X)", |f| {
        paths(&f.e).iter().any(|(a, b)| *a == 2 && f.on.contains(b))
    }),
    ("up(X, X)", |f| paths(&f.ab()).iter().any(|(a, b)| a == b)),
    ("up(X, Y), e(Y, X)", |f| {
        paths(&f.ab()).iter().any(|(a, b)| f.e.contains(&(*b, *a)))
    }),
    ("even(X, X)", |f| {
        // An even number of steps is one or more double steps.
        let double = f.e.iter().flat_map(|(a, b)| {
            let next = f.e.iter().filter(move |n| n.0 == *b);
            next.map(move |n| (*a, n.1))
        });
        paths(&double.collect()).iter().any(|(a, b)| a == b)
    }),
    ("deg(X, N), N > 2", |f| {
        f.on_all(|x| f.e.iter().filter(|e| e.0 == x).count() > 2)
    }),
    ("tot(A, N), N > 11", |f| {
        f.on_all(|x| {
            let of = f.w.values().filter(|w| w.0 == x);
            of.map(|w| w.2).sum::<i64>() > 11
        })
    }),
    ("on(X), not e(X, _)", |f| {
        f.on.iter().any(|x| !f.e.iter().any(|e| e.0 == *x))
    }),
    ("on(X), not back(X, 4)", |f| {
        f.on.iter().any(|x| !paths(&f.e).contains(&(*x, 4)))
    }),
    ("w(_, A, B, N), w(_, B, A, M), N > M", |f| {
        let turned = |v: &(i64, i64, i64)| {
            let mut others = f.w.values();
            others.any(|o| (o.0, o.1) == (v.1, v.0) && v.2 > o.2)
        };
        f.w.values().any(turned)
    }),
    ("w(_, _, X, _), e(_, X), not on(X)", |f| {
        f.w.values()
            .any(|w| f.e.iter().any(|e| e.1 == w.1) && !f.on.contains(&w.1))
    }),
    ("on(1), on(2)", |f| f.on.contains(&1) && f.on.contains(&2)),
    ("w(_, _, _, N), Z = N * 1500000000000000000, Z > 9", |f| {
        // 7 times that is too large, which refuses the write too.
        f.w.values().any(|w| w.2 > 0)
    }),
    ("t1(X, X)", |f| f.t.iter().any(|(a, b)| a == b)),
    ("t1+(X, X)", |f| paths(&f.t).iter().any(|(a, b)| a == b)),
    ("on(X), not t1(X, _)", |f| {
        f.on.iter().any(|x| !f.t.iter().any(|t| t.0 == *x))
    }),
    ("u(X), X > 4", |f| f.u.iter().any(|x| *x > 4)),
    ("on(X), not u(X)", |f| f.on.iter().any(|x| !f.u.contains(x))),
    ("tag(X), on(X)", |f| {
        f.tags().iter().any(|x| f.on.contains(x))
    }),
    ("w(K, _, _, _), not tag(K)", |f| {
        f.w.keys().any(|k| !f.tags().contains(k))
    }),
    ("e*(2, 5)", |f| star(&f.e).contains(&(2, 5))),
    ("e*(X, Y), on(X), w(Y, _, _, _)", |f| {
        let mut all = star(&f.e).into_iter();
        all.any(|(a, b)| f.on.contains(&a) && f.w.contains_key(&b))
    }),
    ("on(X), e+(X, Y), on(Y), X < Y", |f| {
        let mut all = paths(&f.e).into_iter();
        all.any(|(a, b)| a < b && f.on.contains(&a) && f.on.contains(&b))
    }),
    ("e+(X, _), tag(X)", |f| {
        f.e.iter().any(|e| f.tags().contains(&e.0))
    }),
    ("e+(_, X), u(X)", |f| f.e.iter().any(|e| f.u.contains(&e.1))),
    ("e+(X, X), on(X)", |f| {
        let mut all = paths(&f.e).into_iter();
        all.any(|(a, b)| a == b && f.on.contains(&a))
    }),
    ("w+(a: X, b: X)", |f| {
        paths(&f.ab()).iter().any(|(a, b)| a == b)
    }),
    ("sym+(1, 4)", |f| {
        let back = f.e.iter().map(|(a, b)| (*b, *a));
        paths(&f.e.iter().copied().chain(back).collect()).contains(&(1, 4))
    }),
    ("ln*(X, X), X > 4", |f| {
        f.ln.iter().any(|(a, b)| *a > 4 || *b > 4)
    }),
    ("on(X), not ln*(X, X)", |f| {
        let all = star(&f.ln);
        f.on.iter().any(|x| !all.contains(&(*x, *x)))
    }),
    // Those that lead nowhere are in no pair, unless something leads to them.
    ("bo*(X, X), X > 3", |f| {
        star(&f.bo()).iter().any(|e| e.0 > 3)
    }),
    ("bo*(2, X), on(X)", |f| {
        let mut all = star(&f.bo()).into_iter();
        all.any(|(a, b)| a == 2 && f.on.contains(&b))
    }),
    ("on(X), not bo*(X, X)", |f| {
        let all = star(&f.bo());
        f.on.iter().any(|x| !all.contains(&(*x, *x)))
    }),
    ("bo(X, _), not bo*(X, 1)", |f| {
        let all = star(&f.bo());
        f.bo.keys().any(|x| !all.contains(&(*x, 1)))
    }),
    ("bo+(X, X)", |f| paths(&f.bo()).iter().any(|(a, b)| a == b)),
    ("ln*(X, Y), X > Y, not ln(X, Y)", |f| {
        let mut all = paths(&f.ln).into_iter();
        all.any(|(a, b)| a > b && !f.ln.contains(&(a, b)))
    }),
    // A row that goes makes these true.
    ("deg(X, N), N = 1, on(X)", |f| {
        let steps = |x: i64| f.e.iter().filter(|e| e.0 == x).count();
        f.on.iter().any(|x| steps(*x) == 1)
    }),
    ("tot(A, N), N < 5, on(A)", |f| {
        f.on.iter().any(|x| {
            let of: Vec<i64> = f.w.values().filter(|w| w.0 == *x).map(|w| w.2).collect();
            !of.is_empty() && of.iter().sum::<i64>() < 5
        })
    }),
    ("on(X), not sym(X, 2)", |f| {
        f.on.iter()
            .any(|x| !f.e.contains(&(*x, 2)) && !f.e.contains(&(2, *x)))
    }),
    ("on(X), not e+(X, X), tag(X)", |f| {
        let (all, tags) = (paths(&f.e), f.tags());
        f.on.iter()
            .any(|x| !all.contains(&(*x, *x)) && tags.contains(x))
    }),
    // Rules under `not`.
    ("on(X), not finds(X, _)", |f| {
        f.on.iter().any(|x| !f.finds(*x))
    }),
    ("e(X, _), not finds(X, _)", |f| {
        f.e.iter().any(|e| !f.finds(e.0))
    }),
    ("on(X), not calm(X)", |f| f.on.iter().any(|x| !f.calm(*x))),
    ("u(X), not next(X)", |f| {
        f.u.iter().any(|x| !f.on.contains(&(x - 1)))
    }),
    ("on(X), tag(Y), not e*(X, Y)", |f| {
        let (all, tags) = (star(&f.e), f.tags());
        let to = |x: i64| {
            tags.iter()
                .any(|y| !all.contains(&(x, *y)) && !(x == *y && f.at(x)))
        };
        f.on.iter().any(|x| to(*x))
    }),
    // Neither a cycle, nor is it said twice where the path starts.
    ("e+(X, Y), on(Y)", |f| {
        paths(&f.e).iter().any(|(_, y)| f.on.contains(y))
    }),
    ("on(X), not e*(X, X)", |f| f.on.iter().any(|x| !f.at(*x))),
    ("on(X), not hop(X, _)", |f| {
        let hop = |x: i64| {
            let mut steps = f.e.iter().filter(|e| e.0 == x);
            steps.any(|e| f.w.values().any(|w| w.0 == e.1))
        };
        f.on.iter().any(|x| !hop(*x))
    }),
    ("on(Y), not hop(_, Y)", |f| {
        let hop = |y: i64| {
            let mut last = f.w.values().filter(|w| w.1 == y);
            last.any(|w| f.e.iter().any(|e| e.1 == w.0))
        };
        f.on.iter().any(|y| !hop(*y))
    }),
    ("on(X), not skip(X, 4)", |f| {
        let all = paths(&f.e.difference(&f.ln).copied().collect());
        f.on.iter().any(|x| !all.contains(&(*x, 4)))
    }),
    ("on(X), not skip(_, X)", |f| {
        let all: Pairs = f.e.difference(&f.ln).copied().collect();
        f.on.iter().any(|x| !all.iter().any(|e| e.1 == *x))
    }),
    ("e(X, Y), not same(X, Y)", |f| {
        f.e.iter().any(|(a, b)| a != b || !f.u.contains(a))
    }),
    ("on(X), e+(X, Y), not finds(Y, _)", |f| {
        let mut all = paths(&f.e).into_iter();
        all.any(|(a, b)| f.on.contains(&a) && !f.finds(b))
    }),
    // Two rules that read the same table in different ways.
    ("on(X), not some(X)", |f| {
        let some = |x: i64| {
            let mut to = f.ln.iter().filter(|l| l.0 == x);
            f.e.contains(&(x, 5)) || to.any(|l| f.e.iter().any(|e| e.0 == l.1))
        };
        f.on.iter().any(|x| !some(*x))
    }),
    ("on(X), not any(X)", |f| {
        let any = |x: i64| f.ln.iter().any(|l| l.0 == x || f.u.contains(&x));
        f.on.iter().any(|x| !any(*x))
    }),
];

impl Facts {
    fn ab(&self) -> Pairs {
        self.w.values().map(|w| (w.0, w.1)).collect()
    }

    fn tags(&self) -> BTreeSet<i64> {
        let more = self.e.iter().filter(|e| self.ruled && e.1 == 5);
        self.tag.iter().copied().chain(more.map(|e| e.0)).collect()
    }

    fn finds(&self, x: i64) -> bool {
        paths(&self.e)
            .iter()
            .any(|(a, b)| *a == x && self.on.contains(b))
            || self.u.contains(&x) && self.w.values().any(|w| w.0 == x)
    }

    fn calm(&self, x: i64) -> bool {
        self.tags().contains(&x) && !self.finds(x)
            || self.n.contains(&x) && !self.e.iter().any(|e| e.0 == x)
    }

    fn bo(&self) -> Pairs {
        let to = |(a, b): (&i64, &Option<i64>)| b.map(|b| (*a, b));
        self.bo.iter().filter_map(to).collect()
    }

    /// Whether some edge starts or ends there, so that there is a path of no steps.
    fn at(&self, x: i64) -> bool {
        self.e.iter().any(|e| e.0 == x || e.1 == x)
    }

    fn add_t(&mut self, a: i64, b: i64) {
        if self.t.insert((a, b)) && self.fires {
            self.u.insert(b);
        }
    }

    fn remove_t(&mut self, a: i64) {
        let n = self.t.len();
        self.t.retain(|t| t.0 != a);
        if self.t.len() < n && self.fires {
            self.u.remove(&a);
        }
    }

    fn on_all(&self, f: impl Fn(i64) -> bool) -> bool {
        (0..MANY).any(f)
    }

    fn change(&mut self, [what, a, b, n]: [i64; 4]) -> String {
        match what {
            0..=3 => {
                self.e.insert((a, b));
                format!("e({a}, {b}).")
            }
            4 => {
                self.e.retain(|e| e.0 != a);
                match b % 2 {
                    0 => format!("-e({a}, _)."),
                    _ => format!("-e({a}, _)."),
                }
            }
            5 | 6 => {
                self.w.insert(n, (a, b, a + b));
                let c = a + b;
                match b % 2 {
                    0 => format!("-w({n}, _, _, _). w({n}, {a}, {b}, {c})."),
                    _ => format!("w[{n}] := (n: {c}, a: {a}, b: {b})."),
                }
            }
            7 => {
                if let Some(w) = self.w.get_mut(&n) {
                    w.1 = b;
                }
                match b % 2 {
                    0 => format!("w[K].b := {b} :- w(k: K), K = {n}."),
                    _ => format!("K.b := {b} :- K: w, K = {n}."),
                }
            }
            8 => {
                self.w.remove(&n);
                match b % 2 {
                    0 => format!("-w({n}, _, _, _)."),
                    _ => format!("-w[{n}]."),
                }
            }
            9 => {
                self.on.insert(a);
                format!("on({a}).")
            }
            10 => {
                self.on.remove(&a);
                format!("-on({a}).")
            }
            12 => {
                self.add_t(a, b);
                format!("t1({a}, {b}).")
            }
            13 => {
                self.add_t(a, b);
                format!("t2({a}, {b}).")
            }
            14 => {
                self.remove_t(a);
                format!("-t2({a}, _).")
            }
            15 => {
                self.tag.insert(a);
                format!("tag({a}).")
            }
            16 => {
                self.tag.remove(&a);
                format!("-tag({a}).")
            }
            17 => {
                self.n.insert(a);
                format!("n({a}).")
            }
            18 => {
                self.n.remove(&a);
                format!("-n({a}).")
            }
            19 => {
                self.ln.insert((a, b));
                format!("ln({a}, {b}).")
            }
            20 => {
                self.u.insert(a);
                format!("u({a}).")
            }
            21 => {
                self.e.remove(&(a, b));
                format!("-e({a}, {b}).")
            }
            23 => {
                self.ln.remove(&(a, b));
                format!("-ln({a}, {b}).")
            }
            24 => {
                self.ln.retain(|l| l.0 != a);
                format!("-ln({a}, _).")
            }
            25 => {
                self.u.remove(&a);
                format!("-u({a}).")
            }
            26 | 27 => {
                self.bo.insert(a, Some(b));
                format!("bo[{a}] := (to: {b}).")
            }
            28 => {
                self.bo.insert(a, None);
                format!("bo[{a}] := (to: null).")
            }
            29 => {
                self.bo.remove(&a);
                format!("-bo[{a}].")
            }
            // What goes depends on what the rules give.
            _ => {
                let all = paths(&self.e);
                self.e.retain(|(x, y)| !(all.contains(&(*y, *x)) && *x > a));
                format!("-e(X, Y) :- e(X, Y), back(Y, X), X > {a}.")
            }
        }
    }
}

/// Values go up to here.
const MANY: i64 = 6;

fn star(of: &Pairs) -> Pairs {
    let ends = of.iter().flat_map(|(a, b)| [(*a, *a), (*b, *b)]);
    paths(of).into_iter().chain(ends).collect()
}

fn paths(of: &Pairs) -> Pairs {
    let mut all = of.clone();
    loop {
        let more = all.iter().flat_map(|(a, b)| {
            let next = of.iter().filter(move |n| n.0 == *b);
            next.map(move |n| (*a, n.1))
        });
        let more: Pairs = more.collect();
        let n = all.len();
        all.extend(more);
        if all.len() == n {
            return all;
        }
    }
}

/// The kinds of `Facts::change`.
const KINDS: i64 = 30;

/// Part of a transaction.
#[derive(Clone, Debug)]
enum Act {
    Do([i64; 4]),
    /// Undo it, and nothing before it.
    Undone([i64; 4]),
    /// With something after it that fails.
    Fails([i64; 4]),
    /// Makes stored results follow.
    Ask,
    /// SQL of the caller: add to `t`, or delete from it.
    Sql(bool, i64, i64),
    /// Whether `tag` has its rule.
    Rule(bool),
    /// Ask what is violated so far.
    Look,
}

#[derive(Clone, Debug)]
enum Step {
    /// One transaction: its parts, in how many calls, and whether it's undone in the end.
    Write(Vec<Act>, bool, bool),
    Deny(usize),
    /// In a program, or with a call.
    Drop(usize, bool),
    Reopen,
}

#[derive(Clone, Debug)]
pub struct Case {
    /// Facts from before the constraints.
    start: Vec<Act>,
    denials: Vec<usize>,
    stored: bool,
    /// Drop unused indexes at once, and count rows after each change.
    direct: bool,
    pushdown: bool,
    probes: (bool, bool),
    two: bool,
    fires: bool,
    /// Compare each short check with a full one, which makes indexes that hide a missing one.
    twice: bool,
    /// After how many changed rows to check in full.
    most: usize,
    /// Ask for paths after each step, which also makes stored results follow.
    asks: bool,
    /// How many values a recursion may start from.
    few: i64,
    steps: Vec<Step>,
}

/// The kinds of `Facts::change` that can matter to a constraint.
fn about(denial: &str) -> Vec<i64> {
    let words: Vec<&str> = denial
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let any = |of: &[&str]| words.iter().any(|w| of.contains(w));
    let mut out = Vec::new();
    if any(&[
        "e", "back", "two", "odd", "even", "deg", "sym", "finds", "calm", "hop", "skip", "some",
    ]) {
        out.extend([0, 1, 2, 4, 11, 21, 21]);
    }
    if any(&["w", "up", "tot", "hop"]) {
        out.extend([5, 6, 7, 7, 8]);
    }
    if any(&["on", "finds", "next"]) {
        out.extend([9, 9, 10]);
    }
    if any(&["t1"]) {
        out.extend([12, 13, 14]);
    }
    if any(&["u", "next", "same", "any"]) {
        out.extend([13, 14, 20, 20, 25]);
    }
    if any(&["tag", "calm"]) {
        out.extend([0, 0, 15, 16]);
    }
    if any(&["ln", "skip", "calm", "some", "any"]) {
        out.extend([17, 18, 19, 19, 23, 24]);
    }
    if any(&["bo"]) {
        out.extend([26, 27, 28, 28, 29]);
    }
    out
}

/// One constraint, and then many small writes to what it reads. Each of them needs a short
/// check, if any, and one that is refused changes nothing, so the constraint goes on.
pub fn long(g: &mut Source) -> Case {
    let one = g.index(DENIALS.len());
    let kinds = about(DENIALS[one].0);
    let first = if g.bool_with(0.5) { 1 } else { 3 };
    let write = |g: &mut Source| {
        let n = if g.bool_with(0.6) { 1 } else { 2 };
        let act = |g: &mut Source| {
            let mut value = || first + g.int(0..3);
            let (a, b, n) = (value(), value(), value());
            Act::Do([kinds[g.index(kinds.len())], a, b, n])
        };
        Step::Write((0..n).map(|_| act(g)).collect(), false, false)
    };
    let n = g.int(20usize..=60);
    Case {
        start: vec![],
        denials: vec![one],
        steps: (0..n).map(|_| write(g)).collect(),
        stored: g.bool_with(0.2),
        direct: g.bool_with(0.2),
        pushdown: g.bool_with(0.8),
        probes: (g.bool_with(0.8), g.bool_with(0.6)),
        two: false,
        fires: false,
        // A wrong answer shows by itself, and this one takes longer.
        twice: g.bool_with(0.3),
        most: 1000,
        few: 0,
        asks: false,
    }
}

pub fn case(g: &mut Source) -> Case {
    let n = g.int(0..=3);
    let mut denials: Vec<usize> = (0..n).map(|_| g.index(DENIALS.len())).collect();
    // Few kinds and few values in one case, and mostly those that matter to its constraints.
    // Otherwise what is changed seldom has to do with what is forbidden.
    let some = |g: &mut Source, all: i64, most: i64| -> Vec<i64> {
        let n = g.int(1..=most);
        (0..n).map(|_| g.int(0..all)).collect()
    };
    let mut kinds = match g.bool_with(0.5) {
        true => some(g, KINDS, 6),
        false => (0..KINDS).collect(),
    };
    // Those that a step may add too.
    let mut may: Vec<usize> = (0..DENIALS.len()).collect();
    if g.bool_with(0.8) {
        may = (0..g.int(1..=2)).map(|_| g.index(DENIALS.len())).collect();
        denials.retain(|_| g.bool_with(0.3));
        denials.extend(may.iter().filter(|_| g.bool_with(0.5)));
        kinds = may.iter().flat_map(|d| about(DENIALS[*d].0)).collect();
    }
    let wild = match g.bool_with(0.6) {
        true => some(g, 8, 3),
        false => vec![],
    };
    let values = if g.bool_with(0.5) { 3 } else { MANY };
    // The lowest or the highest.
    let shift = if g.bool_with(0.5) { MANY - values } else { 0 };
    // Without the kinds that take something away.
    let adds: Vec<i64> = (kinds.iter().copied())
        .filter(|k| ![4, 8, 10, 11, 14, 16, 18, 21, 22, 23, 24, 25, 29].contains(k))
        .collect();
    let n = if adds.is_empty() { 0 } else { g.int(0..=8) };
    let start = (0..n).map(|_| {
        let mut value = || shift + g.int(0..values);
        let (a, b, n) = (value(), value(), value());
        Act::Do([adds[g.index(adds.len())], a, b, n])
    });
    let mut start: Vec<Act> = start.collect();
    if wild.iter().any(|w| [5, 6].contains(w)) {
        start.push(Act::Rule(true));
    }
    let n = g.int(1usize..=12);
    let step = |g: &mut Source| match g.int(0..=11) {
        0 | 1 => Step::Deny(may[g.index(may.len())]),
        3 if g.bool_with(0.3) => Step::Drop(may[g.index(may.len())], g.bool_with(0.5)),
        2 => Step::Reopen,
        _ => {
            let n = if g.bool_with(0.6) {
                1
            } else {
                g.int(1usize..=5)
            };
            let mut one = || {
                let mut value = || shift + g.int(0..values);
                let (a, b, n) = (value(), value(), value());
                let x = [kinds[g.index(kinds.len())], a, b, n];
                if wild.is_empty() || g.bool_with(0.6) {
                    return Act::Do(x);
                }
                match wild[g.index(wild.len())] {
                    0 => Act::Undone(x),
                    1 => Act::Fails(x),
                    2 => Act::Ask,
                    3 | 4 => Act::Sql(g.bool_with(0.6), a, b),
                    7 => Act::Look,
                    _ => Act::Rule(g.bool_with(0.5)),
                }
            };
            let changes = (0..n).map(|_| one()).collect();
            Step::Write(changes, g.bool_with(0.5), g.bool_with(0.1))
        }
    };
    Case {
        start,
        denials,
        steps: (0..n).map(|_| step(g)).collect(),
        stored: g.bool_with(0.3),
        direct: g.bool_with(0.5),
        pushdown: g.bool_with(0.8),
        probes: (g.bool_with(0.8), g.bool_with(0.6)),
        two: g.bool_with(0.4),
        fires: g.bool_with(0.3),
        twice: g.bool_with(0.7),
        most: if g.bool_with(0.2) { 1 } else { 1000 },
        few: if g.bool_with(0.5) { 0 } else { 1000 },
        asks: g.bool_with(0.4),
    }
}

pub fn less(c: &Case, visit: &mut dyn FnMut(Case) -> ControlFlow<()>) -> ControlFlow<()> {
    for i in 0..c.steps.len() {
        let mut d = c.clone();
        d.steps.remove(i);
        visit(d)?;
    }
    for i in 0..c.denials.len() {
        let mut d = c.clone();
        d.denials.remove(i);
        visit(d)?;
    }
    for i in 0..c.start.len() {
        let mut d = c.clone();
        d.start.remove(i);
        visit(d)?;
    }
    for flag in 0..4 {
        let mut d = c.clone();
        let f = [&mut d.stored, &mut d.direct, &mut d.two, &mut d.fires];
        if std::mem::take(f.into_iter().nth(flag).unwrap()) {
            visit(d)?;
        }
    }
    for (i, s) in c.steps.iter().enumerate() {
        let Step::Write(changes, calls, undo) = s else {
            continue;
        };
        for j in 0..changes.len() {
            let (mut fewer, mut d) = (changes.clone(), c.clone());
            fewer.remove(j);
            d.steps[i] = Step::Write(fewer, *calls, *undo);
            visit(d)?;
            for k in 0..4 {
                let (mut smaller, mut d) = (changes.clone(), c.clone());
                let (Act::Do(x) | Act::Undone(x) | Act::Fails(x)) = &mut smaller[j] else {
                    continue;
                };
                if x[k] > 0 {
                    x[k] -= 1;
                    d.steps[i] = Step::Write(smaller, *calls, *undo);
                    visit(d)?;
                }
            }
        }
    }
    ControlFlow::Continue(())
}

fn set_up(c: &Case, mut db: Db<TursoConn>) -> Db<TursoConn> {
    if c.direct {
        db.set_count_from(1);
        db.set_spread_from(1);
    }
    db.set_pushdown(c.pushdown);
    db.set_probes(c.probes.0, c.probes.1);
    db.set_twice(c.twice);
    db.set_most_news(c.most);
    db.set_few_starts(c.few);
    db
}

/// The same constraint with other names for its variables, which are single letters.
fn renamed(denial: &str) -> String {
    let name = |c: char| match c.is_ascii_uppercase() {
        true => format!("R{c}"),
        false => c.to_string(),
    };
    denial.chars().map(name).collect()
}

/// Compare what is violated, and by which rows, with `now`.
fn look(
    all: Result<Vec<Constraint>, mentat_datalog::Error>,
    active: &BTreeSet<usize>,
    now: &Facts,
) -> Result<(), String> {
    let all = all.map_err(|e| format!("violations: {e}"))?;
    if all.len() != active.len() {
        return Err(format!("{active:?} are declared, but it lists {all:?}"));
    }
    for c in &all {
        let known = |d: &&usize| c.text == format!(":- {}.", DENIALS[**d].0);
        let d = active.iter().find(known);
        let broken = DENIALS[*d.ok_or(format!("{} isn't declared", c.text))?].1(now);
        let right = match &c.state {
            ConstraintState::Holds => !broken,
            ConstraintState::Violated(v) => {
                let mut all = v.found.iter().flat_map(|v| &v.matches);
                if let Some(m) = all.find(|m| !real(m, now)) {
                    return Err(format!("{c} has a wrong row in {m:?} for {now:?}"));
                }
                broken && !v.found.is_empty()
            }
            ConstraintState::Unknown(e) => broken && e.message.contains("too large"),
        };
        if !right {
            return Err(format!("{c}, but it is broken: {broken}, for {now:?}"));
        }
        classify(broken, "looks at violations before a commit");
    }
    Ok(())
}

/// Whether there are such rows, or none for a `not`.
fn real(m: &Match, now: &Facts) -> bool {
    let rows: Vec<Vec<i64>> = match m.relation.as_str() {
        "e" => now.e.iter().map(|e| vec![e.0, e.1]).collect(),
        "w" => {
            let row = |(k, w): (&i64, &(i64, i64, i64))| vec![*k, w.0, w.1, w.2];
            now.w.iter().map(row).collect()
        }
        "on" => now.on.iter().map(|x| vec![*x]).collect(),
        "u" => now.u.iter().map(|x| vec![*x]).collect(),
        "tag" => now.tags().iter().map(|x| vec![*x]).collect(),
        "t1" => now.t.iter().map(|t| vec![t.0, t.1]).collect(),
        "ln" => now.ln.iter().map(|l| vec![l.0, l.1]).collect(),
        "e+" => paths(&now.e).iter().map(|e| vec![e.0, e.1]).collect(),
        "e*" => star(&now.e).iter().map(|e| vec![e.0, e.1]).collect(),
        "bo+" => paths(&now.bo()).iter().map(|e| vec![e.0, e.1]).collect(),
        "bo*" => star(&now.bo()).iter().map(|e| vec![e.0, e.1]).collect(),
        "ln*" => star(&now.ln).iter().map(|e| vec![e.0, e.1]).collect(),
        _ => return !m.rows.is_empty(),
    };
    let fits = |shown: &Vec<Option<Value>>, row: &Vec<i64>| {
        let mut each = shown.iter().zip(row);
        shown.len() == row.len()
            && each.all(|(s, r)| s.as_ref().is_none_or(|s| *s == Value::Int(*r)))
    };
    // Only a row that we don't find in a table may have gaps.
    let whole = |shown: &Vec<Option<Value>>| {
        m.not || m.relation.ends_with(['+', '*']) || shown.iter().all(Option::is_some)
    };
    !m.rows.is_empty()
        && (m.rows.iter()).all(|s| whole(s) && rows.iter().any(|r| fits(s, r)) != m.not)
}

/// Do it, and say in `now` what the facts should be then.
fn write(
    db: &mut Db<TursoConn>,
    active: &BTreeSet<usize>,
    now: &mut Facts,
    acts: &[Act],
    calls: bool,
    undo: bool,
) -> Result<(), String> {
    let plain = acts.iter().all(|a| matches!(a, Act::Do(_)));
    if plain && !calls && !undo {
        let texts = acts.iter().map(|a| match a {
            Act::Do(x) => now.change(*x),
            _ => String::new(),
        });
        let text = texts.collect::<Vec<_>>().join(" ");
        return db.run(&text).map(|_| ()).map_err(|e| e.message);
    }
    let mut tx = db.begin().map_err(|e| e.message)?;
    let mine = |what: &str, e: &dyn std::fmt::Display| format!("{what} fails by itself: {e}");
    for a in acts {
        match a {
            Act::Do(x) => {
                let t = now.change(*x);
                tx.run(&t).map_err(|e| mine(&t, &e))?;
            }
            Act::Undone(x) => {
                let t = now.clone().change(*x);
                tx.what_if(|tx| tx.run(&t)).map_err(|e| mine(&t, &e))?;
            }
            Act::Fails(x) => {
                let t = now.clone().change(*x);
                // Not known before it runs: the key is there with another value.
                if tx
                    .run(&format!("{t} w(77, 1, 1, 1). w(77, 1, 1, 2)."))
                    .is_ok()
                {
                    return Err(mine(&t, &"no, it should have failed"));
                }
            }
            Act::Ask => {
                let asks = "?- back(1, X). ?- deg(X, N). ?- tot(X, N).";
                tx.run(asks).map_err(|e| mine(asks, &e))?;
            }
            Act::Look => look(tx.violations(2), active, now)?,
            Act::Sql(add, a, b) => {
                let sql = match add {
                    true if now.t.contains(&(*a, *b)) => continue,
                    true => format!("INSERT INTO t VALUES ({a}, {b})"),
                    false => format!("DELETE FROM t WHERE p = {a}"),
                };
                match add {
                    true => now.add_t(*a, *b),
                    false => now.remove_t(*a),
                }
                let done = tx.conn().execute_batch(&sql);
                done.map_err(|e| mine(&sql, &format!("{e:?}")))?;
            }
            Act::Rule(on) => {
                now.ruled = *on;
                match on {
                    true => tx.run(TAG).map(|_| ()),
                    false => tx.drop_rules("tag").map(|_| ()),
                }
                .map_err(|e| mine("a rule", &e))?;
            }
        }
    }
    if active.len() > 1 || undo {
        look(tx.violations(2), active, now)?;
    }
    if undo {
        tx.rollback();
        return Ok(());
    }
    tx.commit().map(|_| ()).map_err(|e| e.message)
}

/// What the file has, with what we know of the rest from `now`.
fn facts(db: &mut Db<TursoConn>, now: &Facts) -> Result<Facts, String> {
    let found = db
        .run(
            "?- e(A, B). ?- w(K, A, B, N). ?- on(X). ?- t1(A, B). ?- u(X). ?- tag(X). ?- n(X).
             ?- ln(A, B).",
        )
        .map_err(|e| format!("a question fails: {e}"))?;
    let ints = |i: usize| {
        found[i].rows.iter().map(|r: &Vec<Value>| {
            let int = |v: &Value| match v {
                Value::Int(n) => *n,
                v => panic!("{v:?}"),
            };
            r.iter().map(int).collect::<Vec<i64>>()
        })
    };
    Ok(Facts {
        e: ints(0).map(|r| (r[0], r[1])).collect(),
        w: ints(1).map(|r| (r[0], (r[1], r[2], r[3]))).collect(),
        on: ints(2).map(|r| r[0]).collect(),
        t: ints(3).map(|r| (r[0], r[1])).collect(),
        u: ints(4).map(|r| r[0]).collect(),
        // Also what the rule gives.
        tag: ints(5).map(|r| r[0]).collect(),
        n: ints(6).map(|r| r[0]).collect(),
        ln: ints(7).map(|r| (r[0], r[1])).collect(),
        bo: now.bo.clone(),
        fires: now.fires,
        ruled: now.ruled,
    })
}

fn follow(c: &Case) -> Result<(), String> {
    let open = |conn| set_up(c, Db::open(conn).unwrap());
    let mut db = open(TursoConn::open(":memory:").unwrap());
    let sql = |sql: &str| db.conn().execute_batch(sql).map_err(|e| format!("{e:?}"));
    sql(TABLES)?;
    if c.fires {
        sql(TRIGGERS)?;
    }
    db.run(RULES).map_err(|e| e.to_string())?;
    if c.stored {
        db.run(".store back .store deg .store tot .store bo* .store ln*")
            .unwrap();
    }
    let mut now = Facts {
        fires: c.fires,
        ..Facts::default()
    };
    let mut active: BTreeSet<usize> = BTreeSet::new();
    let (mut refused, mut accepted) = (0, 0);
    let mut steps = vec![Step::Write(c.start.clone(), true, false)];
    steps.extend(c.denials.iter().map(|d| Step::Deny(*d)));
    steps.extend(c.steps.iter().cloned());
    let mut checks = [0; 3];
    let mut other = c.two.then(|| open(db.conn().reconnect().unwrap()));
    for (turn, s) in steps.iter().enumerate() {
        if let Some(o) = &mut other {
            std::mem::swap(&mut db, o);
        }
        let (mut new, mut wanted, mut undone) = (now.clone(), active.clone(), false);
        let before = db.check_counts();
        let done = match s {
            Step::Reopen => {
                db = open(db.conn().reconnect().unwrap());
                continue;
            }
            Step::Drop(d, true) => {
                let text = format!("- :- {}.", renamed(DENIALS[*d].0));
                db.run(&text).map_err(|e| format!("{text}: {e}"))?;
                active.remove(d);
                continue;
            }
            Step::Drop(d, false) => {
                let text = format!(":- {}.", renamed(DENIALS[*d].0));
                let had = db.drop_constraint(&text).map_err(|e| e.to_string())?;
                if had != active.remove(d) {
                    return Err(format!("dropping {text} says {had}"));
                }
                continue;
            }
            Step::Deny(d) => {
                let text = match wanted.insert(*d) {
                    true => format!(":- {}.", DENIALS[*d].0),
                    // There already.
                    false => format!(":- {}.", renamed(DENIALS[*d].0)),
                };
                db.run(&text).map(|_| ()).map_err(|e| e.message)
            }
            Step::Write(changes, calls, undo) => {
                undone = *undo;
                write(&mut db, &active, &mut new, changes, *calls, *undo)
            }
        };
        for (i, n) in db.check_counts().iter().enumerate() {
            checks[i] += n - before[i];
        }
        if undone {
            done?;
            continue;
        }
        let broken: Vec<&str> = wanted
            .iter()
            .filter(|d| DENIALS[**d].1(&new))
            .map(|d| DENIALS[*d].0)
            .collect();
        match (done, broken.is_empty()) {
            (Ok(()), true) => {
                accepted += usize::from(!wanted.is_empty());
                (now, active) = (new, wanted);
            }
            (Err(e), false) => {
                refused += 1;
                // It names one of them.
                let named = broken.iter().any(|b| e.contains(&format!(":- {b}.")));
                let reason = e.contains("constraint violated") || e.contains("too large");
                if !named || !reason {
                    return Err(format!("{s:?} breaks {broken:?}, but the error is: {e}"));
                }
            }
            (done, _) => return Err(format!("{s:?} breaks {broken:?}, but gives {done:?}")),
        }
        if !c.asks {
            continue;
        }
        for (name, want) in [("bo", star(&now.bo())), ("ln", star(&now.ln))] {
            // From one value, from all, to one, and those with themselves, one after the other.
            let q = ["(1, X)", "(X, Y)", "(X, 2)", "(X, X)"][turn % 4];
            let mut want: BTreeSet<Vec<i64>> = match q {
                "(1, X)" => want
                    .iter()
                    .filter(|p| p.0 == 1)
                    .map(|p| vec![p.1])
                    .collect(),
                "(X, 2)" => want
                    .iter()
                    .filter(|p| p.1 == 2)
                    .map(|p| vec![p.0])
                    .collect(),
                "(X, X)" => want
                    .iter()
                    .filter(|p| p.0 == p.1)
                    .map(|p| vec![p.0])
                    .collect(),
                _ => want.iter().map(|p| vec![p.0, p.1]).collect(),
            };
            let q = format!("?- {name}*{q}.");
            for row in &db.run(&q).map_err(|e| e.to_string())?[0].rows {
                let row: Vec<i64> = row
                    .iter()
                    .map(|v| match v {
                        Value::Int(i) => *i,
                        v => panic!("{v:?}"),
                    })
                    .collect();
                if !want.remove(&row) {
                    return Err(format!("{q} gives {row:?} for {now:?}"));
                }
            }
            if !want.is_empty() {
                return Err(format!("{q} doesn't give {want:?} for {now:?}"));
            }
        }
    }
    classify(refused > 0, "refuses");
    classify(accepted > 0, "accepts");
    classify(refused > 0 && accepted > 0, "refuses and accepts");
    classify(checks[0] > 0, "no check needed");
    classify(checks[1] > 0, "short checks");
    classify(checks[2] > 0, "full checks");
    let mut last = vec![open(db.conn().reconnect().unwrap()), db];
    last.extend(other);
    now.tag = now.tags();
    for db in &mut last {
        let found = facts(db, &now)?;
        if found != now {
            return Err(format!("the facts are {found:?} instead of {now:?}"));
        }
        look(db.violations(2), &active, &now)?;
    }
    Ok(())
}

pub fn agrees(c: Case) -> TestResult {
    match follow(&c) {
        Ok(()) => TestResult::Pass,
        Err(m) => {
            signature("constraints");
            TestResult::fail(m)
        }
    }
}
