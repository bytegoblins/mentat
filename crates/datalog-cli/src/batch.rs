// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Runs files and prints what they give.

use std::io::{self, Write};

use mentat_datalog::{Answer, Error};

use crate::session::{Out, Session};

pub enum Failed {
    /// In the program, with the place.
    Program(String),
    /// Writing the answers. A pipe closes early under `head`.
    Print(io::Error),
}

enum Either {
    Program(Error),
    Print(io::Error),
}

impl From<Error> for Either {
    fn from(e: Error) -> Either {
        Either::Program(e)
    }
}

impl From<io::Error> for Either {
    fn from(e: io::Error) -> Either {
        Either::Print(e)
    }
}

/// `name:line:column: message`, which editors understand.
pub fn located(name: &str, e: &Error) -> String {
    match e.pos {
        Some(p) => format!("{name}:{}:{}: {}", p.line, p.col, e.message),
        None => format!("{name}: {}", e.message),
    }
}

/// Run `(name, text)` one after the other, and stop at the first error.
pub fn run(
    session: &mut Session,
    files: &[(String, String)],
    out: &mut dyn Write,
) -> Result<(), Failed> {
    for (name, src) in files {
        let done = session.file(src, |all| {
            for o in &all {
                print(o, out)?;
            }
            // So that answers are there while the next part still runs.
            out.flush().map_err(Either::Print)
        });
        done.map_err(|e| match e {
            Either::Program(e) => Failed::Program(located(name, &e)),
            Either::Print(e) => Failed::Print(e),
        })?;
    }
    Ok(())
}

fn print(o: &Out, out: &mut dyn Write) -> io::Result<()> {
    match o {
        Out::Rows(a) => rows(a, out),
        Out::Text(t) => writeln!(out, "{t}"),
        Out::Note(t) => writeln!(out, "({t})"),
    }
}

fn rows(a: &Answer, out: &mut dyn Write) -> io::Result<()> {
    if a.columns.is_empty() {
        return writeln!(out, "{}", if a.rows.is_empty() { "no" } else { "yes" });
    }
    for row in &a.rows {
        for (i, (c, v)) in a.columns.iter().zip(row).enumerate() {
            write!(out, "{}{c} = {v}", if i == 0 { "" } else { ", " })?;
        }
        writeln!(out)?;
    }
    writeln!(out, "({} found)", a.rows.len())
}
