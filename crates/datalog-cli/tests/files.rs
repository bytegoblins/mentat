// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Runs the program itself on files.
#![allow(clippy::unwrap_used)]

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

struct Ran {
    out: String,
    err: String,
    code: Option<i32>,
}

fn dl(dir: &Path, args: &[&str], stdin: &str) -> Ran {
    let mut child = Command::new(env!("CARGO_BIN_EXE_dl"))
        .current_dir(dir)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // It may not read this at all.
    let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
    let Output {
        status,
        stdout,
        stderr,
    } = child.wait_with_output().unwrap();
    Ran {
        out: String::from_utf8(stdout).unwrap(),
        err: String::from_utf8(stderr).unwrap(),
        code: status.code(),
    }
}

fn dir(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, text) in files {
        std::fs::write(dir.path().join(name), text).unwrap();
    }
    dir
}

#[test]
fn runs_files_in_order() {
    let d = dir(&[
        (
            "a.dl",
            "% first\n.rel p(id: int, name: text) key id\np(1, ann). p(2, \"b, c\").\n",
        ),
        (
            "b.dl",
            "?- p(I, N) order by I.\n?- p(3, _).\n?- p(1, _).\n:log\n",
        ),
    ]);
    let r = dl(d.path(), &["x.db", "a.dl", "b.dl"], "");
    assert_eq!((r.err.as_str(), r.code), ("", Some(0)));
    let lines: Vec<&str> = r.out.lines().collect();
    assert_eq!(
        lines[..6],
        [
            "(2 changed)",
            "I = 1, N = ann",
            "I = 2, N = b, c",
            "(2 found)",
            "no",
            "yes"
        ]
    );
    // A first load is where history starts.
    let r = dl(d.path(), &["x.db"], "?- p(I, _), I > 1.");
    assert_eq!((r.out.as_str(), r.code), ("I = 2\n(1 found)\n", Some(0)));
}

#[test]
fn an_error_says_where_and_undoes_its_program() {
    let d = dir(&[
        (
            "a.dl",
            ".rel p(a: int)\np(1).\n:time\n:time\np(2).\n\n  p(ann).\n",
        ),
        ("b.dl", "p(3)."),
        ("c.dl", "p(4)\n?- p(X)."),
        ("d.dl", "\n:explain ?- q(X).\n"),
        ("e.dl", ":- p(9).\n:- p(8).\np(8)."),
    ]);
    let r = dl(d.path(), &["x.db", "a.dl", "b.dl"], "");
    assert_eq!((r.out.as_str(), r.code), ("(1 changed)\n", Some(1)));
    assert!(r.err.starts_with("a.dl:7:3: "), "{}", r.err);
    // Before the command it is kept. After it, and in the next file, nothing.
    assert_eq!(
        dl(d.path(), &["x.db"], "?- p(X).").out,
        "X = 1\n(1 found)\n"
    );

    let r = dl(d.path(), &["x.db", "c.dl"], "");
    assert!(r.err.starts_with("c.dl:2:1: "), "{}", r.err);
    let r = dl(d.path(), &["x.db", "d.dl"], "");
    assert!(r.err.starts_with("d.dl:2:13: "), "{}", r.err);
    let r = dl(d.path(), &["x.db", "e.dl"], "");
    assert!(
        r.err.starts_with("e.dl: constraint violated: :- p(8)."),
        "{}",
        r.err
    );
    let r = dl(d.path(), &["x.db"], "p(5).\n:nothing");
    assert!(
        r.err.starts_with("stdin: there is no command `:nothing`"),
        "{}",
        r.err
    );
    assert_eq!(r.out, "(1 changed)\n");
}

#[test]
fn mistakes_in_the_call_change_nothing() {
    let d = dir(&[("a.dl", ".rel p(a: int) p(1).")]);
    for (args, says) in [
        (&["a.dl"][..], "the database comes first"),
        (&["x.db", "a.dl", "typo.dl"], "typo.dl: "),
        (&["x.db", "--jsn"], "no option `--jsn`"),
        (&[], "which database?"),
    ] {
        let r = dl(d.path(), args, "");
        assert_eq!(r.code, Some(2), "{args:?}");
        assert!(r.err.contains(says), "{args:?} {}", r.err);
        assert!(!d.path().join("x.db").exists(), "{args:?}");
    }
    let r = dl(d.path(), &["--help"], "");
    assert!(r.out.contains(":explain") && r.code == Some(0));
    let r = dl(d.path(), &["no/such/x.db", "a.dl"], "");
    assert!(
        r.err.starts_with("no/such/x.db: ") && r.code == Some(1),
        "{}",
        r.err
    );
}

/// `dl … | head -1`
#[test]
fn a_reader_may_leave_early() {
    let d = dir(&[]);
    let mut src = String::from(".rel p(a: int)\n");
    for i in 0..20_000 {
        src += &format!("p({i}).\n");
    }
    src += "?- p(X).\n:log\n:nothing\n";
    std::fs::write(d.path().join("a.dl"), src).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_dl"))
        .current_dir(d.path())
        .args([":memory:", "a.dl"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let done = child.wait_with_output().unwrap();
    assert_eq!(done.status.code(), Some(141));
    assert_eq!(done.stderr, b"");
}

#[test]
fn a_warning_is_no_error() {
    let text = ".rel emp(id: int, pay: int?) key id\nemp(1, 5).\n:rels\n\n?- emp(id: I, pay: _).\n\
                :- emp(pay: P), P < 1, P > 9.\n";
    let d = dir(&[("a.dl", text), ("b.dl", ":review\n")]);
    let r = dl(d.path(), &["x.db", "a.dl"], "");
    assert_eq!(r.code, Some(0));
    let lines: Vec<&str> = r.err.lines().collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].starts_with("a.dl:5:15: warning: `pay: _` is also true"));
    assert!(lines[1].starts_with("a.dl:6:24: warning: no value of `P` fits"));
    // The answers are as they would be without.
    assert!(r.out.contains("I = 1\n(1 found)\n") && !r.out.contains("warning"));

    // What the database holds is only gone through if asked for.
    let r = dl(d.path(), &["x.db"], "?- emp(id: I).");
    assert_eq!((r.err.as_str(), r.code), ("", Some(0)));
    let r = dl(d.path(), &["x.db", "b.dl"], "");
    assert!(r.err.starts_with("b.dl: warning: no value of `P` fits") && r.err.lines().count() == 1);
}
