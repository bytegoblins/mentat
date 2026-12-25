// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Bytecode spike (TODO.md §3.8a): programs built by `mentat_turso_conn::vdbe`
//! return the same rows as the SQL the Datalog compiler would emit.

use mentat_turso_conn::vdbe::{ChainPlan, DatomCol, Lookup};
use mentat_turso_conn::TursoConn;
use sql_traits::conn::{SqlConn, SqlRow, SqlValue};

const SCHEMA: &str = r#"
CREATE TABLE datoms (e INTEGER NOT NULL, a SMALLINT NOT NULL, v BLOB NOT NULL, tx INTEGER NOT NULL, value_type_tag SMALLINT NOT NULL, index_avet TINYINT NOT NULL DEFAULT 0, index_vaet TINYINT NOT NULL DEFAULT 0, index_fulltext TINYINT NOT NULL DEFAULT 0, unique_value TINYINT NOT NULL DEFAULT 0);
CREATE UNIQUE INDEX idx_datoms_eavt ON datoms (e, a, value_type_tag, v);
CREATE UNIQUE INDEX idx_datoms_aevt ON datoms (a, e, value_type_tag, v);"#;

// Attributes: 65 name (string), 66 born (long), 67 tags (string, many),
// 68 score (double), 69 never used.
fn store() -> TursoConn {
    let t = TursoConn::open("").unwrap();
    t.execute_batch(SCHEMA).unwrap();
    t.execute_batch("BEGIN").unwrap();
    let ins = "INSERT INTO datoms (e, a, v, tx, value_type_tag) VALUES (?, ?, ?, 1000, ?)";
    for e in 1..=500_i64 {
        let s = SqlValue::Text;
        t.execute(ins, &[e.into(), 65.into(), s(format!("p{e}")), 10.into()])
            .unwrap();
        if e % 3 != 0 {
            t.execute(
                ins,
                &[e.into(), 66.into(), (1900 + e % 100).into(), 5.into()],
            )
            .unwrap();
        }
        for k in 0..(e % 4) {
            t.execute(ins, &[e.into(), 67.into(), s(format!("t{k}")), 10.into()])
                .unwrap();
        }
        if e % 5 == 0 {
            t.execute(
                ins,
                &[
                    e.into(),
                    68.into(),
                    SqlValue::Real(e as f64 / 7.0),
                    5.into(),
                ],
            )
            .unwrap();
        }
    }
    t.execute_batch("COMMIT").unwrap();
    t
}

fn rows(
    collect: impl FnOnce(&mut dyn FnMut(&dyn SqlRow) -> Result<(), sql_traits::conn::SqlError>),
) -> Vec<Vec<SqlValue>> {
    let mut out = Vec::new();
    collect(&mut |r| {
        out.push(
            (0..r.column_count())
                .map(|i| r.get_value(i).unwrap())
                .collect(),
        );
        Ok(())
    });
    // Neither path promises an order; compare as multisets.
    out.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
    out
}

/// SQL text for programs under test. If Turso ever re-prepares one (stale
/// cookie), parsing this fails, so a passing comparison proves the bytecode
/// ran rather than a silent fallback to SQL.
const NO_FALLBACK: &str = "<bytecode under test: no SQL fallback>";

fn check(t: &TursoConn, name: &str, plan: ChainPlan, sql: &str) -> usize {
    let program = plan.compile(t.core(), NO_FALLBACK).unwrap();
    let got = rows(|f| t.query_program(program, f).unwrap());
    let want = rows(|f| t.query(sql, &[], f).unwrap());
    assert_eq!(got, want, "{name}: bytecode and SQL differ\n  sql: {sql}");
    got.len()
}

fn one(attr: i64) -> Lookup {
    Lookup {
        attr,
        same_entity_as: None,
    }
}
fn join(attr: i64, step: usize) -> Lookup {
    Lookup {
        attr,
        same_entity_as: Some(step),
    }
}

#[test]
fn bytecode_matches_sql() {
    let t = store();
    let cases = [
        (
            "[?e :name ?v]",
            ChainPlan { steps: vec![one(65)], output: vec![(0, DatomCol::E), (0, DatomCol::V)], distinct: true },
            "SELECT DISTINCT d0.e, d0.v FROM datoms d0 WHERE d0.a = 65",
        ),
        (
            "[?e :name ?n] [?e :born ?b]",
            ChainPlan { steps: vec![one(65), join(66, 0)], output: vec![(0, DatomCol::V), (1, DatomCol::V)], distinct: true },
            "SELECT DISTINCT d0.v, d1.v FROM datoms d0, datoms d1 WHERE d0.a = 65 AND d1.e = d0.e AND d1.a = 66",
        ),
        (
            "star: name, born, tags, score",
            ChainPlan {
                steps: vec![one(65), join(66, 0), join(67, 0), join(68, 1)],
                output: vec![(0, DatomCol::E), (1, DatomCol::V), (2, DatomCol::V), (3, DatomCol::V), (3, DatomCol::Tag)],
                distinct: true,
            },
            "SELECT DISTINCT d0.e, d1.v, d2.v, d3.v, d3.value_type_tag FROM datoms d0, datoms d1, datoms d2, datoms d3 \
             WHERE d0.a = 65 AND d1.e = d0.e AND d1.a = 66 AND d2.e = d0.e AND d2.a = 67 AND d3.e = d1.e AND d3.a = 68",
        ),
        (
            "cardinality many, no DISTINCT (as with :with)",
            ChainPlan { steps: vec![one(66), join(67, 0)], output: vec![(0, DatomCol::V)], distinct: false },
            "SELECT d0.v FROM datoms d0, datoms d1 WHERE d0.a = 66 AND d1.e = d0.e AND d1.a = 67",
        ),
        (
            "unused attribute",
            ChainPlan { steps: vec![one(69)], output: vec![(0, DatomCol::E)], distinct: true },
            "SELECT DISTINCT d0.e FROM datoms d0 WHERE d0.a = 69",
        ),
        (
            "empty inner loop",
            ChainPlan { steps: vec![one(65), join(69, 0)], output: vec![(0, DatomCol::E)], distinct: true },
            "SELECT DISTINCT d0.e FROM datoms d0, datoms d1 WHERE d0.a = 65 AND d1.e = d0.e AND d1.a = 69",
        ),
    ];
    let mut total = 0;
    for (name, plan, sql) in cases {
        let n = check(&t, name, plan, sql);
        assert!(
            n > 0 || name.contains("unused") || name.contains("empty"),
            "{name}: no rows"
        );
        total += n;
    }
    assert!(total > 1000);
}

#[test]
fn sees_new_writes_and_rejects_bad_plans() {
    let t = store();
    let plan = ChainPlan {
        steps: vec![one(68)],
        output: vec![(0, DatomCol::E)],
        distinct: true,
    };
    let count = |t: &TursoConn| {
        rows(|f| {
            t.query_program(plan.compile(t.core(), NO_FALLBACK).unwrap(), f)
                .unwrap()
        })
        .len()
    };
    assert_eq!(count(&t), 100);
    t.execute(
        "INSERT INTO datoms (e, a, v, tx, value_type_tag) VALUES (9999, 68, 1.5, 1001, 5)",
        &[],
    )
    .unwrap();
    assert_eq!(count(&t), 101);

    let bad = ChainPlan {
        steps: vec![join(65, 0)],
        output: vec![(0, DatomCol::E)],
        distinct: true,
    };
    assert!(bad.compile(t.core(), NO_FALLBACK).is_err());
}

const SCORED: &str = "SELECT DISTINCT d0.e FROM datoms d0 WHERE d0.a = 68";

/// A program compiled before a schema change carries the old cookie. Turso
/// notices, re-prepares from the program's SQL text and returns the right
/// rows from the SQL path.
#[test]
fn stale_program_falls_back_to_its_sql() {
    let t = store();
    let plan = ChainPlan {
        steps: vec![one(68)],
        output: vec![(0, DatomCol::E)],
        distinct: true,
    };
    let stale = plan.compile(t.core(), SCORED).unwrap();
    t.execute_batch("CREATE TABLE unrelated (x INTEGER)")
        .unwrap();
    let got = rows(|f| t.query_program(stale, f).unwrap());
    let want = rows(|f| t.query(SCORED, &[], f).unwrap());
    assert_eq!(got.len(), 100);
    assert_eq!(got, want);

    // The same with no usable SQL: the stale program fails instead.
    let stale = plan.compile(t.core(), NO_FALLBACK).unwrap();
    t.execute_batch("CREATE TABLE unrelated2 (x INTEGER)")
        .unwrap();
    assert!(t.query_program(stale, &mut |_| Ok(())).is_err());
}
