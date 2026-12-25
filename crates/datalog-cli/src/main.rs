// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! `dl`: runs Datalog programs from files, or opens a terminal interface.

mod batch;
mod conn;
mod session;
mod text;
mod tui;

use std::io::{self, BufWriter, IsTerminal, Read, Write};
use std::process::ExitCode;

use batch::Failed;
use session::{Session, COMMANDS};

const USAGE: &str = "\
Datalog on a Turso database file.

    dl DB             open the terminal interface
    dl DB FILE...     run the files, one after the other, and print the answers
    dl DB < FILE      run what comes in

DB is a file, made if it isn't there, or `:memory:`.

    -h, --help        show this
    -V, --version     show the version

A file is one program: all of it is kept, or nothing if there is an error. A line that
starts with `:` is a command and splits it in two, so what comes before one is kept. With
several files, those before the one with the error are kept too. The exit code is 1 for an
error in a program, and 2 for one in how `dl` was called.

Commands:
";

fn say(text: &str) {
    // If that fails, there is nobody left to tell.
    let _ = writeln!(io::stderr(), "dl: {text}");
}

fn main() -> ExitCode {
    match start(std::env::args().skip(1).collect()) {
        Ok(code) => code,
        Err(e) => {
            say(&e);
            ExitCode::from(2)
        }
    }
}

fn start(args: Vec<String>) -> Result<ExitCode, String> {
    let has = |short: &str, long: &str| args.iter().any(|a| a == short || a == long);
    let mut out = BufWriter::new(io::stdout().lock());
    if has("-h", "--help") || has("-V", "--version") {
        let mut text = format!("dl {}\n", env!("CARGO_PKG_VERSION"));
        if has("-h", "--help") {
            text = USAGE.to_string();
            for (name, what) in COMMANDS {
                text += &format!("    {name:<16}  {what}\n");
            }
        }
        return Ok(printed(out.write_all(text.as_bytes()).and(out.flush())));
    }
    if let Some(a) = args.iter().find(|a| a.starts_with('-')) {
        return Err(format!("there is no option `{a}`, see `dl --help`"));
    }
    let [path, names @ ..] = args.as_slice() else {
        return Err("which database? See `dl --help`".into());
    };
    if path.ends_with(".dl") {
        return Err(format!(
            "`{path}` looks like a program, but the database comes first: `dl DB {path}`"
        ));
    }
    let terminal = io::stdin().is_terminal() && io::stdout().is_terminal();
    if names.is_empty() && terminal {
        drop(out);
        return Ok(match tui::run(path) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                say(&e);
                ExitCode::FAILURE
            }
        });
    }
    // All before the first one runs, so that a wrong name doesn't leave half of them done.
    let mut files = Vec::new();
    for name in names {
        let text = std::fs::read_to_string(name).map_err(|e| format!("{name}: {e}"))?;
        files.push((name.clone(), text));
    }
    if names.is_empty() {
        let mut text = String::new();
        let read = io::stdin().read_to_string(&mut text);
        read.map_err(|e| format!("reading the program: {e}"))?;
        files.push(("stdin".into(), text));
    }
    let done = match Session::open(path) {
        Ok(mut s) => batch::run(&mut s, &files, &mut out),
        Err(e) => Err(Failed::Program(format!("{path}: {e}"))),
    };
    Ok(match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failed::Print(e)) => printed(Err(e)),
        Err(Failed::Program(e)) => {
            let _ = out.flush();
            // Starts with the place, for editors.
            let _ = writeln!(io::stderr(), "{e}");
            ExitCode::FAILURE
        }
    })
}

/// If the reader has gone, as `head` does, the rest wasn't run: end like a program that the
/// system stops for that, without a message.
fn printed(done: io::Result<()>) -> ExitCode {
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => ExitCode::from(128 + 13),
        Err(e) => {
            say(&e.to_string());
            ExitCode::FAILURE
        }
    }
}
