// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! `SYNTAX.md` says what each of its examples gives. The tests of `mentat_wasm` use this, too.

use mentat_datalog::Db;
use mentat_turso_conn::{TursoConn, TursoOptions};

/// The lines in the examples, where an indented one belongs to the one before.
fn examples(page: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut inside = false;
    for line in page.lines() {
        if line.starts_with("```") {
            inside = line.len() > 3;
        } else if inside && line.starts_with(' ') {
            let last = out.last_mut().unwrap();
            *last += "\n";
            *last += line;
        } else if inside && !line.is_empty() {
            out.push(line.to_string());
        }
    }
    out
}

#[test]
fn the_page_says_what_happens() {
    says_what_happens(|| TursoConn::open(":memory:").unwrap());
}

/// As in the browser, where Turso can't make its own database for temporary tables.
#[test]
fn it_does_with_other_temporary_tables() {
    let scratch = TursoOptions {
        scratch: true,
        ..TursoOptions::default()
    };
    for db in says_what_happens(|| TursoConn::open_with(":memory:", scratch).unwrap()) {
        assert!(!db.conn().core().has_temp_database());
    }
}

/// Once more with copies of the past, which it otherwise makes for some questions only.
pub fn says_what_happens(open: impl Fn() -> TursoConn) -> [Db<TursoConn>; 2] {
    [false, true].map(|copies| check(open(), copies))
}

fn check(conn: TursoConn, copies: bool) -> Db<TursoConn> {
    let mut db = Db::open(conn).unwrap();
    db.set_copies(copies);
    let (mut answers, mut errors) = (0, 0);
    for example in examples(include_str!("../../SYNTAX.md")) {
        let done = db.run(&example);
        if let Some((_, want)) = example.split_once("% ✗ ") {
            let Err(e) = done else {
                panic!("{example}: no error");
            };
            let e = e.message;
            assert!(e.contains(want), "{example}: {e}");
            errors += 1;
            continue;
        }
        let done = done.unwrap_or_else(|e| panic!("{example}: {e}"));
        let warned = db.warnings();
        assert!(warned.is_empty(), "{example}: {warned:?}");
        let want = example.split_once("% → ").map(|(_, want)| want);
        assert_eq!(want.is_some(), example.starts_with("?-"), "{example}");
        if let Some(want) = want {
            let mut rows = done[0].rows.iter().map(|r| {
                let cells: Vec<String> = r.iter().map(ToString::to_string).collect();
                cells.join("|")
            });
            let mut found: Vec<String> = rows.by_ref().collect();
            if !example.contains("order by") {
                found.sort();
            }
            assert_eq!(found.join(", "), want, "{example}");
            answers += 1;
        }
    }
    assert!(answers > 20 && errors > 4, "{answers} {errors}");
    db
}
