// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Runs programs and commands, for files and for the terminal interface.

use std::time::Instant;

use mentat_datalog::{Answer, Db, Error, Result, Stopper, Warning};
use mentat_turso_conn::TursoConn;

use crate::text::{split, Part};

pub enum Out {
    Rows(Answer),
    Text(String),
    /// About the lines before, in parentheses.
    Note(String),
    /// A program that may not do what was meant, and where, from 1.
    Warning(Warning),
}

pub const COMMANDS: &[(&str, &str)] = &[
    (":rels", "the relations, rules and constraints"),
    (":check", "what breaks the constraints"),
    (":review", "what the rules may do that wasn't meant"),
    (":log", "the transactions, for `as of`"),
    (":explain ?- …", "the SQL for a query, and the plan"),
    (":propose", "declarations for tables without one"),
    (":analyze", "count all tables again, for faster joins"),
    (":time", "show how long things take, or stop that"),
];

pub struct Session {
    pub db: Db<TursoConn>,
    pub time: bool,
    push: bool,
    probe: bool,
}

fn error(message: String) -> Error {
    Error {
        message,
        pos: None,
        violated: None,
        stopped: false,
    }
}

impl Session {
    pub fn open(path: &str) -> Result<Session> {
        Ok(Session {
            db: Db::open(TursoConn::open(path)?)?,
            time: false,
            push: true,
            probe: true,
        })
    }

    pub fn stopper(&self) -> Stopper {
        self.db.stopper()
    }

    /// Run a program, all of it or nothing.
    pub fn run(&mut self, src: &str) -> Result<Vec<Out>> {
        let t = Instant::now();
        let answers = self.db.run(src)?;
        let took = t.elapsed();
        let mut out: Vec<Out> = self.db.warnings().into_iter().map(Out::Warning).collect();
        out.extend(answers.into_iter().map(Out::Rows));
        if self.db.changed() > 0 {
            out.push(Out::Note(format!("{} changed", self.db.changed())));
        }
        if self.time {
            out.push(Out::Note(format!("{:.2} ms", took.as_secs_f64() * 1e3)));
        }
        Ok(out)
    }

    pub fn command(&mut self, line: &str) -> Result<Vec<Out>> {
        let line = line.trim();
        let text = match line {
            ":rels" => self.db.source()?.join("\n"),
            ":log" => {
                let log = self.db.log()?;
                let lines: Vec<String> = log.iter().map(|(n, at)| format!("{n}  {at}")).collect();
                lines.join("\n")
            }
            ":check" => {
                let all = self.db.violations(20)?;
                let lines: Vec<String> = all.iter().map(|c| c.to_string()).collect();
                lines.join("\n")
            }
            ":review" => {
                let all = self.db.review()?;
                return Ok(all.into_iter().map(Out::Warning).collect());
            }
            ":propose" => self.db.propose()?.trim_end().to_string(),
            ":analyze" => {
                self.db.analyze()?;
                String::new()
            }
            ":time" => {
                self.time = !self.time;
                String::new()
            }
            // For tests: answers are the same without it.
            ":push" => {
                self.push = !self.push;
                self.db.set_pushdown(self.push);
                String::new()
            }
            ":probe" => {
                self.probe = !self.probe;
                self.db.set_probes(self.probe, false);
                String::new()
            }
            _ => match line.strip_prefix(":explain ") {
                Some(q) => self.db.explain(q).map_err(|mut e| {
                    if let Some(p) = e.pos.as_mut().filter(|p| p.line == 1) {
                        p.col += ":explain ".len() as u32;
                    }
                    e
                })?,
                None => {
                    let name = line.split(' ').next().unwrap_or(line);
                    let m = format!("there is no command `{name}` here, `dl --help` lists them");
                    return Err(error(m));
                }
            },
        };
        Ok(match text.is_empty() {
            true => Vec::new(),
            false => vec![Out::Text(text)],
        })
    }

    /// Run all of a file, up to the first error. `each` gets what a part of it gave, at once.
    /// The parts before an error stay.
    pub fn file<E: From<Error>>(
        &mut self,
        src: &str,
        mut each: impl FnMut(Vec<Out>) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        for (part, first, range) in split(src) {
            let done = match part {
                Part::Program => self.run(&src[range]),
                Part::Command => self.command(&src[range]),
            };
            let mut done = done.map_err(|mut e| {
                if let Some(p) = &mut e.pos {
                    p.line += first;
                }
                e
            })?;
            for o in &mut done {
                if let Out::Warning(Warning { pos: Some(p), .. }) = o {
                    p.line += first;
                }
            }
            each(done)?;
        }
        Ok(())
    }
}
