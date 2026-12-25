//! Finite insert-only experiment. IDs in proofs refer to immutable source events.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, VecDeque};

type Id = usize;

#[derive(Clone, Deserialize, Debug)]
pub enum Event {
    Link(Id, Id),
    App(String, Vec<Id>, Id),
    P(Id),
    Q(Id),
    Min(Id, i64),
    Strict(Id, i64),
}

#[derive(Clone, Serialize, Debug)]
enum Reason {
    Input(Id),
    Congruence(Id, Id),
    Join(Id, Id),
}

#[derive(Debug)]
enum Task {
    Visit(Id),
    Match(Id),
    Merge(Id, Id, Reason),
}

#[derive(Debug, PartialEq, Serialize)]
pub enum Stop {
    Conflict(Id, Id),
    Invalid,
    Exhausted,
    Cancelled,
}

#[derive(Default)]
struct Data {
    parents: BTreeSet<Id>,
    p: Option<Id>,
    q: Option<Id>,
    min: Option<(i64, Id)>,
    strict: Option<(i64, Id)>,
    hit: bool,
}

#[derive(Default, Serialize, Clone)]
pub struct Counts {
    pub indexed: usize,
    pub revisited: usize,
    pub matches: usize,
    pub improvements: usize,
}

#[derive(Serialize)]
pub struct Snapshot {
    pub roots: Vec<Id>,
    pub hits: Vec<Id>,
    pub minima: Vec<Option<i64>>,
    proof: Vec<(Id, Id, Reason)>,
    pub counts: Counts,
}

type Key = (String, Vec<Id>);

pub struct Engine {
    sorts: Vec<String>,
    signatures: HashMap<String, (Vec<String>, String)>,
    rule_sort: Option<String>,
    target: Option<Id>,
    threshold: Option<i64>,
    parent: Vec<Id>,
    size: Vec<usize>,
    data: Vec<Data>,
    events: Vec<Event>,
    table: HashMap<Key, Id>,
    keys: HashMap<Id, Key>,
    queue: VecDeque<Task>,
    dirty: BTreeSet<Id>,
    pending: BTreeSet<Id>,
    proof: Vec<(Id, Id, Reason)>,
    counts: Counts,
}

impl Engine {
    pub fn new(
        sorts: Vec<String>,
        target: Option<Id>,
        threshold: Option<i64>,
    ) -> Result<Self, Stop> {
        let n = sorts.len();
        if target.is_some_and(|x| x >= n) {
            return Err(Stop::Invalid);
        }
        Ok(Self {
            rule_sort: target.map(|x| sorts[x].clone()),
            sorts,
            target,
            threshold,
            parent: (0..n).collect(),
            size: vec![1; n],
            data: (0..n).map(|_| Data::default()).collect(),
            signatures: HashMap::new(),
            events: vec![],
            table: HashMap::new(),
            keys: HashMap::new(),
            queue: VecDeque::new(),
            dirty: BTreeSet::new(),
            pending: BTreeSet::new(),
            proof: vec![],
            counts: Counts::default(),
        })
    }

    fn root(&mut self, mut x: Id) -> Id {
        let mut r = x;
        while r != self.parent[r] {
            r = self.parent[r];
        }
        while x != r {
            x = std::mem::replace(&mut self.parent[x], r);
        }
        r
    }

    fn schedule(&mut self, r: Id) {
        if self.data[r].p.is_some()
            && self.data[r].q.is_some()
            && !self.data[r].hit
            && self.pending.insert(r)
        {
            self.queue.push_back(Task::Match(r));
        }
    }

    fn merge(&mut self, x: Id, y: Id, reason: Reason) -> Result<(), Stop> {
        if self.sorts[x] != self.sorts[y] {
            return Err(Stop::Invalid);
        }
        let (mut a, mut b) = (self.root(x), self.root(y));
        if a == b {
            return Ok(());
        }
        if self.size[a] < self.size[b] {
            std::mem::swap(&mut a, &mut b);
        }
        if let (Some((v, i)), Some((w, j))) = (self.data[a].strict, self.data[b].strict) {
            if v != w {
                return Err(Stop::Conflict(i, j));
            }
        }
        self.parent[b] = a;
        self.size[a] += self.size[b];
        self.proof.push((x, y, reason));
        let lost = std::mem::take(&mut self.data[b]);
        let keep = &mut self.data[a];
        for id in lost.parents {
            keep.parents.insert(id);
            if self.dirty.insert(id) {
                self.queue.push_back(Task::Visit(id));
            }
        }
        keep.p = keep.p.or(lost.p);
        keep.q = keep.q.or(lost.q);
        keep.hit |= lost.hit;
        keep.strict = keep.strict.or(lost.strict);
        keep.min = keep.min.into_iter().chain(lost.min).min();
        self.schedule(a);
        Ok(())
    }

    fn index(&mut self, id: Id) {
        let Event::App(op, args, out) = self.events[id].clone() else {
            unreachable!()
        };
        let key = (
            op,
            args.into_iter().map(|x| self.root(x)).collect::<Vec<_>>(),
        );
        if let Some(old) = self.keys.insert(id, key.clone()) {
            // A stale key contains a retired root. Never erase another row's entry.
            if self.table.get(&old) == Some(&id) {
                self.table.remove(&old);
            }
            self.counts.revisited += 1;
        } else {
            for &r in &key.1 {
                self.data[r].parents.insert(id);
            }
            self.counts.indexed += 1;
        }
        let other = *self.table.entry(key).or_insert(id);
        if other != id {
            let Event::App(_, _, y) = self.events[other] else {
                unreachable!()
            };
            self.queue
                .push_back(Task::Merge(out, y, Reason::Congruence(id, other)));
        }
    }

    fn insert(&mut self, event: Event) -> Result<(), Stop> {
        use Event::*;
        let id = self.events.len();
        self.events.push(event.clone());
        let sort = |x: Id| self.sorts.get(x).cloned().ok_or(Stop::Invalid);
        match event {
            Link(a, b) => {
                sort(a)?;
                sort(b)?;
                self.merge(a, b, Reason::Input(id))?;
            }
            App(op, args, out) => {
                let sig = (
                    args.into_iter().map(sort).collect::<Result<Vec<_>, _>>()?,
                    sort(out)?,
                );
                if self.signatures.entry(op).or_insert_with(|| sig.clone()) != &sig {
                    return Err(Stop::Invalid);
                }
                self.index(id);
            }
            Strict(x, v) => {
                sort(x)?;
                let r = self.root(x);
                let (w, j) = *self.data[r].strict.get_or_insert((v, id));
                if v != w {
                    return Err(Stop::Conflict(j, id));
                }
            }
            P(x) | Q(x) | Min(x, _) => {
                let s = sort(x)?;
                if self.rule_sort.get_or_insert_with(|| s.clone()) != &s {
                    return Err(Stop::Invalid);
                }
                let r = self.root(x);
                let d = &mut self.data[r];
                match event {
                    P(_) => {
                        d.p.get_or_insert(id);
                    }
                    Q(_) => {
                        d.q.get_or_insert(id);
                    }
                    Min(_, v) => {
                        if d.min.is_some_and(|(old, _)| old <= v) {
                            return Ok(());
                        }
                        d.min = Some((v, id));
                        self.counts.improvements += 1;
                        if self.threshold.is_some_and(|limit| v <= limit) {
                            d.p.get_or_insert(id);
                        }
                    }
                    _ => unreachable!(),
                }
                self.schedule(r);
            }
        }
        Ok(())
    }

    fn step(&mut self, task: Task) -> Result<(), Stop> {
        match task {
            Task::Visit(id) => {
                self.dirty.remove(&id);
                self.index(id);
            }
            Task::Merge(a, b, reason) => self.merge(a, b, reason)?,
            Task::Match(id) => {
                self.pending.remove(&id);
                let r = self.root(id);
                let d = &mut self.data[r];
                if d.hit {
                    return Ok(());
                }
                d.hit = true;
                self.counts.matches += 1;
                if let Some(k) = self.target {
                    let (p, q) = (d.p.unwrap(), d.q.unwrap());
                    let x = match self.events[p] {
                        Event::P(x) | Event::Min(x, _) => x,
                        _ => unreachable!(),
                    };
                    self.merge(x, k, Reason::Join(p, q))?;
                }
            }
        }
        Ok(())
    }

    // The caller discards the whole experiment on any error. Only quiescent
    // states can produce snapshots. Budget is per batch, including ingestion.
    pub fn batch(
        &mut self,
        events: Vec<Event>,
        mut budget: usize,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<Snapshot, Stop> {
        let mut tick = || {
            if cancelled() {
                return Err(Stop::Cancelled);
            }
            budget = budget.checked_sub(1).ok_or(Stop::Exhausted)?;
            Ok(())
        };
        for event in events {
            tick()?;
            self.insert(event)?;
        }
        while !self.queue.is_empty() {
            tick()?;
            let task = self.queue.pop_front().unwrap();
            self.step(task)?;
        }
        let roots: Vec<_> = (0..self.parent.len()).map(|x| self.root(x)).collect();
        Ok(Snapshot {
            hits: (0..roots.len())
                .filter(|&x| self.data[roots[x]].hit)
                .collect(),
            minima: roots
                .iter()
                .map(|&r| self.data[r].min.map(|m| m.0))
                .collect(),
            roots,
            proof: self.proof.clone(),
            counts: self.counts.clone(),
        })
    }

    // terms.als takes one synchronous step. Load links first, then applications.
    // Freeze the collision set before merging. Discard this scratch engine.
    pub fn first_round(mut self, events: &[Event]) -> Result<Vec<Id>, Stop> {
        for e in events
            .iter()
            .filter(|e| matches!(e, Event::Link(..)))
            .chain(events.iter().filter(|e| matches!(e, Event::App(..))))
        {
            self.insert(e.clone())?;
        }
        for t in std::mem::take(&mut self.queue) {
            self.step(t)?;
        }
        Ok((0..self.parent.len()).map(|x| self.root(x)).collect())
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
