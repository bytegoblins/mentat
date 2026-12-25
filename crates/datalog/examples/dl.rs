// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Runs Datalog programs against a Turso file (or `:memory:`).
//!
//!     dl DB FILE...    run each file and print its answers
//!     dl DB            read from the terminal: a statement ends with `.`
//!
//! In both, a line may be a command: `:analyze`, `:time` (switch timing on or
//! off), `:check` (list the constraints and what breaks them), `:propose` (print declarations for existing tables), `:log` (list the
//! transactions), `:push` (switch off, or on again, pushing constants into rules), or
//! `:explain ?- …`.

use std::error::Error;
use std::io::{BufRead, IsTerminal, Write};
use std::time::Instant;

use mentat_datalog::{parse, Answer, Db};
use mentat_turso_conn::TursoConn;

type Out<'a> = &'a mut dyn Write;

fn print(a: &Answer, out: Out) -> std::io::Result<()> {
    if a.columns.is_empty() {
        return writeln!(out, "{}", if a.rows.is_empty() { "no" } else { "yes" });
    }
    let rows: Vec<String> = a
        .rows
        .iter()
        .map(|r| {
            let cells: Vec<String> = a
                .columns
                .iter()
                .zip(r)
                .map(|(c, v)| format!("{c} = {v}"))
                .collect();
            cells.join(", ")
        })
        .collect();
    for r in &rows {
        writeln!(out, "{r}")?;
    }
    writeln!(out, "({} found)", rows.len())
}

struct Session {
    db: Db<TursoConn>,
    text: String,
    time: bool,
    push: bool,
}

// A denial starts with `:-` and belongs to the current Datalog program.
fn command(line: &str) -> bool {
    line.starts_with(':') && !line.starts_with(":-")
}

impl Session {
    fn line(&mut self, line: &str, out: Out) -> Result<(), Box<dyn Error>> {
        if self.text.trim().is_empty() && command(line) {
            match line.trim().split_once(' ') {
                Some((":explain", q)) => writeln!(out, "{}", self.db.explain(q)?)?,
                None if line.trim() == ":analyze" => self.db.analyze()?,
                None if line.trim() == ":check" => {
                    for c in self.db.violations(20)? {
                        writeln!(out, "{c}")?;
                    }
                }
                None if line.trim() == ":time" => self.time = !self.time,
                None if line.trim() == ":propose" => write!(out, "{}", self.db.propose()?)?,
                None if line.trim() == ":log" => {
                    for (id, at) in self.db.log()? {
                        writeln!(out, "{id}  {at}")?;
                    }
                }
                None if line.trim() == ":push" => {
                    self.push = !self.push;
                    self.db.set_pushdown(self.push);
                }
                _ => return Err(format!("unknown command {line}").into()),
            }
            return Ok(());
        }
        self.text.push_str(line);
        self.text.push('\n');
        Ok(())
    }

    /// Run what has been read so far.
    fn run(&mut self, out: Out) -> Result<(), Box<dyn Error>> {
        let text = std::mem::take(&mut self.text);
        if text.trim().is_empty() {
            return Ok(());
        }
        let t = Instant::now();
        let answers = self.db.run(&text)?;
        let took = t.elapsed();
        for a in &answers {
            print(a, out)?;
        }
        if self.db.changed() > 0 {
            writeln!(out, "({} changed)", self.db.changed())?;
        }
        if self.time {
            writeln!(out, "{:.2} ms", took.as_secs_f64() * 1e3)?;
        }
        Ok(())
    }
}

/// Whether to run what has been typed. A declaration has no `.` at its end.
fn complete(text: &str) -> bool {
    let last = text.lines().last().unwrap_or("");
    let code = last.split('%').next().unwrap_or("").trim_end();
    code.ends_with('.') || parse(text).is_ok_and(|p| !p.is_empty())
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [path, files @ ..] = args.as_slice() else {
        return Err("usage: dl DB [FILE...]".into());
    };
    let mut s = Session {
        db: Db::open(TursoConn::open(path)?)?,
        text: String::new(),
        time: false,
        push: true,
    };
    let mut out = std::io::stdout().lock();
    for f in files {
        let text = std::fs::read_to_string(f)?;
        for line in text.lines() {
            if command(line) {
                s.run(&mut out)?;
            }
            s.line(line, &mut out)?;
        }
        s.run(&mut out)?;
    }
    if !files.is_empty() {
        return Ok(());
    }
    let prompt = std::io::stdin().is_terminal();
    let mut lines = std::io::stdin().lock().lines();
    loop {
        if prompt {
            write!(out, "{}", if s.text.is_empty() { "> " } else { "  " })?;
            out.flush()?;
        }
        let Some(line) = lines.next() else {
            return s.run(&mut out);
        };
        // A mistake shouldn't end the session.
        let done = s.line(&line?, &mut out).and_then(|()| {
            if complete(&s.text) {
                s.run(&mut out)
            } else {
                Ok(())
            }
        });
        if let Err(e) = done {
            writeln!(out, "error: {e}")?;
        }
    }
}

#[test]
fn denial_is_part_of_the_program() {
    assert!(!command(":- edge+(N,N)."));
    assert!(command(":log"));
}
