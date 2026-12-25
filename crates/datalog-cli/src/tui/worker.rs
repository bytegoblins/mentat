// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! The engine, on a thread of its own, so that a long query doesn't hold up the screen.

use std::collections::BTreeMap;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread::JoinHandle;

use mentat_datalog::ast::{Relation, Statement, Term};
use mentat_datalog::{parse, Answer, Error};

use super::block::Block;
use crate::batch::located;
use crate::session::{Out, Session};
use mentat_datalog::Stopper;

#[derive(Debug, PartialEq)]
pub enum Task {
    Run(String),
    Command(String),
    File(String),
}

/// A relation, for the list on the left.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rel {
    pub name: String,
    /// With their types. Rules have none.
    pub columns: Vec<(String, String)>,
    /// Rules give its rows.
    pub derived: bool,
}

#[derive(Default)]
pub struct Reply {
    pub blocks: Vec<Block>,
    pub failed: bool,
    /// Where in the program that was run, line and column from 0.
    pub at: Option<(usize, usize)>,
    /// None if they couldn't be read.
    pub rels: Option<Vec<Rel>>,
    /// Declarations to edit and run.
    pub proposed: Option<String>,
}

pub struct Worker {
    tasks: Sender<Task>,
    pub replies: Receiver<Reply>,
    pub stopper: Stopper,
    thread: JoinHandle<()>,
}

impl Worker {
    /// Open the database. The first reply says what is in it.
    pub fn start(path: &str) -> Result<Worker, String> {
        let (tasks, todo) = channel::<Task>();
        let (done, replies) = channel();
        let (opened, opening) = channel();
        let path = path.to_string();
        let thread = std::thread::spawn(move || {
            let mut session = match Session::open(&path) {
                Ok(s) => s,
                Err(e) => {
                    let _ = opened.send(Err(format!("{path}: {e}")));
                    return;
                }
            };
            let _ = opened.send(Ok(session.stopper()));
            if done.send(first(&mut session)).is_err() {
                return;
            }
            for task in todo {
                if done.send(reply(&mut session, task)).is_err() {
                    return;
                }
            }
        });
        let stopper = opening
            .recv()
            .map_err(|_| "the engine stopped while opening the database".to_string())??;
        Ok(Worker {
            tasks,
            replies,
            stopper,
            thread,
        })
    }

    /// Returns false if the thread has ended.
    pub fn send(&self, task: Task) -> bool {
        self.stopper.reset();
        self.tasks.send(task).is_ok()
    }

    /// Close the database.
    pub fn finish(self) {
        drop(self.tasks);
        let _ = self.thread.join();
    }
}

fn first(session: &mut Session) -> Reply {
    let mut r = Reply {
        rels: rels(session),
        ..Reply::default()
    };
    let none = r.rels.as_ref().is_some_and(Vec::is_empty);
    if none && session.db.propose().is_ok_and(|p| !p.trim().is_empty()) {
        r.blocks.push(Block::note(
            "The tables in this database have no declarations yet: `:propose` writes some.",
        ));
    }
    let all = session.db.warnings();
    add(&mut r, all.into_iter().map(Out::Warning).collect());
    r
}

fn reply(session: &mut Session, task: Task) -> Reply {
    let mut r = Reply::default();
    let proposing = matches!(&task, Task::Command(c) if c.trim() == ":propose");
    let mut name = None;
    let done: Result<(), Error> = match &task {
        Task::Run(src) => session.run(src).map(|o| add(&mut r, o)),
        Task::Command(line) => session.command(line).map(|o| add(&mut r, o)),
        Task::File(path) => {
            name = Some(path.as_str());
            match std::fs::read_to_string(path) {
                Ok(src) => session.file(&src, |o| {
                    add(&mut r, o);
                    Ok(())
                }),
                Err(e) => Err(Error {
                    message: e.to_string(),
                    pos: None,
                    violated: None,
                    stopped: false,
                }),
            }
        }
    };
    if let Err(e) = done {
        r.failed = true;
        let text = match name {
            _ if session.stopper().asked() => match name {
                Some(n) => {
                    format!("stopped: what ran is undone, earlier programs in `{n}` are kept")
                }
                None => "stopped, nothing of it is kept".into(),
            },
            Some(n) => located(n, &e),
            None => {
                let at = |p: mentat_datalog::Pos| {
                    let from_0 = |n: u32| n.saturating_sub(1) as usize;
                    (from_0(p.line), from_0(p.col))
                };
                r.at = e.pos.map(at);
                e.to_string()
            }
        };
        r.blocks.push(Block::error(&text));
    }
    // Also after it was told to stop.
    session.stopper().reset();
    r.rels = rels(session);
    if proposing && !r.failed {
        r.proposed = match r.blocks.pop() {
            Some(Block::Text { text, .. }) => Some(text),
            _ => {
                r.blocks.push(Block::note("Every table has a declaration."));
                None
            }
        };
    }
    r
}

fn add(r: &mut Reply, all: Vec<Out>) {
    for o in all {
        r.blocks.push(match o {
            Out::Rows(a) => table(a),
            Out::Text(t) => Block::text(&t),
            Out::Note(t) => Block::note(&format!("({t})")),
            Out::Warning(w) => Block::warning(&format!("warning: {w}")),
        });
    }
}

fn table(a: Answer) -> Block {
    if a.columns.is_empty() {
        return Block::text(if a.rows.is_empty() { "no" } else { "yes" });
    }
    let rows = a.rows.into_iter();
    let rows = rows.map(|r| r.iter().map(|v| v.to_string()).collect());
    Block::table(a.columns, rows)
}

/// Relations with a declaration, then those that only have rules.
fn rels(session: &Session) -> Option<Vec<Rel>> {
    let (mut declared, mut derived) = (BTreeMap::new(), BTreeMap::new());
    for src in session.db.source().ok()? {
        for (s, _) in parse(&src).ok()? {
            match s {
                Statement::Relation(r) | Statement::Reshape(r, _) => {
                    declared.insert(r.name.clone(), rel(&r));
                }
                Statement::Rule(r) => {
                    let columns = r.head.args.iter().enumerate();
                    let columns = columns.map(|(i, a)| {
                        let name = match (&a.column, &a.term) {
                            (Some(n), _) => n.clone(),
                            (None, Term::Var(v)) => v.clone(),
                            _ => format!("X{}", i + 1),
                        };
                        (name, String::new())
                    });
                    derived.entry(r.head.name.clone()).or_insert(Rel {
                        name: r.head.name,
                        columns: columns.collect(),
                        derived: true,
                    });
                }
                _ => {}
            }
        }
    }
    derived.retain(|name, _| !declared.contains_key(name));
    Some(
        declared
            .into_values()
            .chain(derived.into_values())
            .collect(),
    )
}

fn rel(r: &Relation) -> Rel {
    let columns = r.columns.iter().map(|c| {
        let null = if c.nullable { "?" } else { "" };
        (c.name.clone(), format!("{}{null}", c.ty))
    });
    Rel {
        name: r.name.clone(),
        columns: columns.collect(),
        derived: r.merge.is_some(),
    }
}
