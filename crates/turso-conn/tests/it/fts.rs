// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Turso's built-in FTS index under the query shapes mentat will generate.
//! `cargo test -p mentat_turso_conn --features fts --test it fts:: -- --nocapture`

#![cfg(feature = "fts")]
// The report is the point of these tests.
#![allow(clippy::print_stderr)]

use mentat_turso_conn::{TursoConn, TursoOptions};
use sql_traits::conn::{SqlConn, SqlValue};

fn rows(c: &TursoConn, sql: &str) -> Result<Vec<Vec<SqlValue>>, String> {
    let mut out = vec![];
    c.query(sql, &[], &mut |r| {
        out.push(
            (0..r.column_count())
                .map(|i| r.get_value(i))
                .collect::<Result<Vec<_>, _>>()?,
        );
        Ok(())
    })
    .map_err(|e| e.to_string())?;
    Ok(out)
}

#[test]
fn fts_in_mentat_shapes() {
    let c = TursoConn::open_with(
        "",
        TursoOptions {
            index_methods: true,
            ..Default::default()
        },
    )
    .unwrap();
    // The proposed Turso schema: text in a plain table, never deleted; the
    // datom's v is the rowid (tag 10, index_fulltext = 1), as today.
    c.execute_batch(
        "CREATE TABLE datoms (e INTEGER NOT NULL, a SMALLINT NOT NULL, v BLOB NOT NULL, tx INTEGER NOT NULL, value_type_tag SMALLINT NOT NULL, index_fulltext TINYINT NOT NULL DEFAULT 0);
         CREATE TABLE fulltext_values (rowid INTEGER PRIMARY KEY, text TEXT NOT NULL UNIQUE, searchid INT);
         CREATE INDEX fulltext_idx ON fulltext_values USING fts (text);
         INSERT INTO fulltext_values (rowid, text) VALUES (1, 'a long walk to the sea'), (2, 'every harbour keeps a ledger of ships'), (3, 'the last ferry crosses the sea at night');
         INSERT INTO datoms VALUES (100, 43, 1, 7, 10, 1), (101, 43, 2, 7, 10, 1), (102, 43, 3, 7, 10, 1), (100, 38, 'Salt Road', 7, 10, 0), (102, 38, 'Night Ferry', 7, 10, 0);",
    )
    .unwrap();

    let probes = [
        ("standalone match", "SELECT rowid, text FROM fulltext_values WHERE fts_match(text, 'sea')"),
        ("standalone score+order", "SELECT rowid, fts_score(text, 'sea') AS score FROM fulltext_values WHERE fts_match(text, 'sea') ORDER BY score DESC"),
        ("join: fts table first", "SELECT d.e, f.text FROM fulltext_values AS f, datoms AS d WHERE fts_match(f.text, 'sea') AND d.a = 43 AND d.v = f.rowid"),
        ("join: datoms first (mentat order)", "SELECT `d0`.e, `f0`.text FROM `datoms` AS `d0`, `fulltext_values` AS `f0` WHERE `d0`.a = 43 AND `d0`.v = `f0`.rowid AND fts_match(`f0`.text, 'sea')"),
        ("join + title + score", "SELECT `d1`.v, `f0`.text, fts_score(`f0`.text, 'sea') AS s FROM `fulltext_values` AS `f0`, `datoms` AS `d0`, `datoms` AS `d1` WHERE fts_match(`f0`.text, 'sea') AND `d0`.a = 43 AND `d0`.v = `f0`.rowid AND `d1`.a = 38 AND `d1`.e = `d0`.e"),
        ("bound parameter query", "SELECT rowid FROM fulltext_values WHERE fts_match(text, ?)"),
        ("phrase", "SELECT rowid FROM fulltext_values WHERE fts_match(text, '\"the sea\"')"),
        ("prefix", "SELECT rowid FROM fulltext_values WHERE fts_match(text, 'harb*')"),
        ("boolean", "SELECT rowid FROM fulltext_values WHERE fts_match(text, 'sea AND NOT night')"),
        ("fuzzy", "SELECT rowid FROM fulltext_values WHERE fts_match(text, 'harbor~1')"),
        ("malformed query", "SELECT rowid FROM fulltext_values WHERE fts_match(text, 'sea AND (')"),
        ("highlight", "SELECT fts_highlight(text, '[', ']', 'sea') FROM fulltext_values WHERE fts_match(text, 'sea')"),
        ("score via subquery joined to datoms", "SELECT `d1`.v, h.text, h.s FROM (SELECT rowid AS r, text, fts_score(text, 'sea') AS s FROM fulltext_values WHERE fts_match(text, 'sea')) AS h, `datoms` AS `d0`, `datoms` AS `d1` WHERE `d0`.a = 43 AND `d0`.v = h.r AND `d1`.a = 38 AND `d1`.e = `d0`.e ORDER BY h.s DESC"),
        ("top-k subquery joined", "SELECT `d0`.e, h.s FROM (SELECT rowid AS r, fts_score(text, 'sea') AS s FROM fulltext_values WHERE fts_match(text, 'sea') ORDER BY s DESC LIMIT 1) AS h, `datoms` AS `d0` WHERE `d0`.a = 43 AND `d0`.v = h.r"),
        ("tantivy minus", "SELECT rowid FROM fulltext_values WHERE fts_match(text, 'sea -night')"),
        ("tantivy +/-", "SELECT rowid FROM fulltext_values WHERE fts_match(text, '+sea -night')"),
        ("NOT without AND", "SELECT rowid FROM fulltext_values WHERE fts_match(text, 'sea NOT night')"),
        ("OR", "SELECT rowid FROM fulltext_values WHERE fts_match(text, 'ledger OR night')"),
        ("phrase prefix", "SELECT rowid FROM fulltext_values WHERE fts_match(text, '\"every harb\"*')"),
        ("regex", "SELECT rowid FROM fulltext_values WHERE fts_match(text, 'text:/harb.*/')"),
        ("match under OR (not a pattern)", "SELECT rowid FROM fulltext_values WHERE fts_match(text, 'sea') OR rowid = 2"),
    ];
    for (label, sql) in probes {
        let r = if sql.contains('?') {
            let mut out = vec![];
            c.query(sql, &[SqlValue::Text("ledger".into())], &mut |r| {
                out.push(r.get_value(0)?);
                Ok(())
            })
            .map(|_| vec![out])
            .map_err(|e| e.to_string())
        } else {
            rows(&c, sql)
        };
        match r {
            Ok(v) => eprintln!("OK    {label}: {v:?}"),
            Err(e) => eprintln!("FAIL  {label}: {e}"),
        }
        if let Ok(plan) = rows(
            &c,
            &format!("EXPLAIN QUERY PLAN {}", sql.replace('?', "'x'")),
        ) {
            let steps: Vec<String> = plan
                .into_iter()
                .filter_map(|r| match r.get(3) {
                    Some(SqlValue::Text(t)) => Some(t.clone()),
                    _ => None,
                })
                .collect();
            eprintln!("      plan: {steps:?}");
        }
    }

    // Transactional: rollback removes an indexed row, commit keeps it.
    c.execute_batch(
        "BEGIN; INSERT INTO fulltext_values (rowid, text) VALUES (4, 'storm at sea'); ROLLBACK;",
    )
    .unwrap();
    eprintln!(
        "after rollback: {:?}",
        rows(
            &c,
            "SELECT rowid FROM fulltext_values WHERE fts_match(text, 'storm')"
        )
    );
    c.execute_batch(
        "BEGIN; INSERT INTO fulltext_values (rowid, text) VALUES (5, 'storm at sea'); COMMIT;",
    )
    .unwrap();
    eprintln!(
        "after commit:   {:?}",
        rows(
            &c,
            "SELECT rowid FROM fulltext_values WHERE fts_match(text, 'storm')"
        )
    );
}
