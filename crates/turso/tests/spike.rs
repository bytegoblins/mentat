// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Spike: what of mentat's SQLite storage and query SQL runs on Turso as-is.
//! Run with `--nocapture` to see the compatibility report.

// The report is the point of these tests.
#![allow(clippy::print_stderr)]

use mentat_turso::{TursoConn, TursoOptions};
use sql_traits::conn::{SqlConn, SqlConnExt, SqlValue};

fn report(label: &str, r: Result<(), sql_traits::conn::SqlError>) -> bool {
    match &r {
        Ok(()) => eprintln!("OK    {label}"),
        Err(e) => eprintln!("FAIL  {label}: {e}"),
    }
    r.is_ok()
}

#[test]
fn seam_round_trip() {
    let c = TursoConn::open("").unwrap();
    c.execute_batch("CREATE TABLE t (a INTEGER, b BLOB, c TEXT, d REAL)")
        .unwrap();
    let n = c
        .execute(
            "INSERT INTO t VALUES (?, ?, ?, ?), (?, ?, ?, ?)",
            &[
                SqlValue::Integer(1),
                SqlValue::Blob(vec![0, 1, 2]),
                SqlValue::Text("x".into()),
                SqlValue::Real(1.5),
                SqlValue::Integer(2),
                SqlValue::Null,
                SqlValue::Text("y".into()),
                SqlValue::Real(2.0),
            ],
        )
        .unwrap();
    assert_eq!(n, 2);
    let rows = c
        .query_rows("SELECT a, b, c, d, typeof(d) FROM t ORDER BY a", &[], |r| {
            (0..5)
                .map(|i| r.get_value(i))
                .collect::<Result<Vec<_>, _>>()
        })
        .unwrap();
    assert_eq!(
        rows[0],
        vec![
            SqlValue::Integer(1),
            SqlValue::Blob(vec![0, 1, 2]),
            SqlValue::Text("x".into()),
            SqlValue::Real(1.5),
            SqlValue::Text("real".into())
        ]
    );
    // 2.0 stays REAL: mentat tells long from double by typeof(v).
    assert_eq!(rows[1][4], SqlValue::Text("real".into()));

    // Named parameters as the query builder writes them.
    let mut got = vec![];
    c.query_named(
        "SELECT a FROM t WHERE c = $v0 OR c = $v1 ORDER BY a",
        &[("$v0", "x".into()), ("$v1", "y".into())],
        &mut |r| {
            got.push(r.get_i64(0)?);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(got, vec![1, 2]);
    assert_eq!(c.column_count("SELECT a, c FROM t").unwrap(), 2);
}

/// The V1–V3 schema statements from `crates/sqlite/db/src/db.rs`, one by one.
#[test]
fn mentat_schema_compatibility() {
    let c = TursoConn::open("").unwrap();
    let statements = [
        (
            "datoms",
            r#"CREATE TABLE datoms (e INTEGER NOT NULL, a SMALLINT NOT NULL, v BLOB NOT NULL, tx INTEGER NOT NULL, value_type_tag SMALLINT NOT NULL, index_avet TINYINT NOT NULL DEFAULT 0, index_vaet TINYINT NOT NULL DEFAULT 0, index_fulltext TINYINT NOT NULL DEFAULT 0, unique_value TINYINT NOT NULL DEFAULT 0)"#,
        ),
        (
            "idx eavt",
            r#"CREATE UNIQUE INDEX idx_datoms_eavt ON datoms (e, a, value_type_tag, v)"#,
        ),
        (
            "idx aevt",
            r#"CREATE UNIQUE INDEX idx_datoms_aevt ON datoms (a, e, value_type_tag, v)"#,
        ),
        (
            "partial idx avet",
            r#"CREATE UNIQUE INDEX idx_datoms_avet ON datoms (a, value_type_tag, v, e) WHERE index_avet IS NOT 0"#,
        ),
        (
            "partial idx vaet",
            r#"CREATE UNIQUE INDEX idx_datoms_vaet ON datoms (v, a, e) WHERE index_vaet IS NOT 0"#,
        ),
        (
            "partial idx fulltext",
            r#"CREATE INDEX idx_datoms_fulltext ON datoms (value_type_tag, v, a, e) WHERE index_fulltext IS NOT 0"#,
        ),
        (
            "partial idx unique_value",
            r#"CREATE UNIQUE INDEX idx_datoms_unique_value ON datoms (a, value_type_tag, v) WHERE unique_value IS NOT 0"#,
        ),
        (
            "timelined_transactions",
            r#"CREATE TABLE timelined_transactions (e INTEGER NOT NULL, a SMALLINT NOT NULL, v BLOB NOT NULL, tx INTEGER NOT NULL, added TINYINT NOT NULL DEFAULT 1, value_type_tag SMALLINT NOT NULL, timeline TINYINT NOT NULL DEFAULT 0)"#,
        ),
        (
            "idx timeline",
            r#"CREATE INDEX idx_timelined_transactions_timeline ON timelined_transactions (timeline)"#,
        ),
        (
            "view transactions",
            r#"CREATE VIEW transactions AS SELECT e, a, v, value_type_tag, tx, added FROM timelined_transactions WHERE timeline IS 0"#,
        ),
        (
            "FTS4 virtual table",
            r#"CREATE VIRTUAL TABLE fulltext_values USING FTS4 (text NOT NULL, searchid INT, tokenize=unicode61 "remove_diacritics=0")"#,
        ),
        (
            "idents",
            r#"CREATE TABLE idents (e INTEGER NOT NULL, a SMALLINT NOT NULL, v BLOB NOT NULL, value_type_tag SMALLINT NOT NULL)"#,
        ),
        (
            "schema",
            r#"CREATE TABLE schema (e INTEGER NOT NULL, a SMALLINT NOT NULL, v BLOB NOT NULL, value_type_tag SMALLINT NOT NULL)"#,
        ),
        (
            "known_parts",
            r#"CREATE TABLE known_parts (part TEXT NOT NULL PRIMARY KEY, start INTEGER NOT NULL, end INTEGER NOT NULL, allow_excision SMALLINT NOT NULL)"#,
        ),
        (
            "v2 idx transactions_aevt",
            r#"CREATE INDEX idx_transactions_aevt ON timelined_transactions (a, e, value_type_tag, v, added, tx, timeline) WHERE timeline IS 0"#,
        ),
        (
            "v2 alter known_parts",
            r#"ALTER TABLE known_parts ADD COLUMN idx INTEGER"#,
        ),
        (
            "v3 managed indexes",
            r#"CREATE TABLE mentat_managed_indexes (name TEXT PRIMARY KEY, a INTEGER NOT NULL, created INTEGER NOT NULL, last_used INTEGER NOT NULL, kind TEXT NOT NULL DEFAULT 'adaptive')"#,
        ),
        (
            "auto avet index",
            r#"CREATE INDEX IF NOT EXISTS idx_auto_avet_65536 ON datoms (a, v, e) WHERE a = 65536"#,
        ),
        ("user_version", r#"PRAGMA user_version = 3"#),
        (
            "parts view (DQS literals)",
            r#"CREATE VIEW parts AS SELECT CASE WHEN e <= 65535 THEN ":db.part/db" WHEN e <= 268435455 THEN ":db.part/user" END AS part, min(e) AS start, max(e) + 1 AS idx FROM timelined_transactions WHERE timeline = 0 GROUP BY part"#,
        ),
        (
            "parts view (quoted literals)",
            r#"CREATE VIEW parts2 AS SELECT CASE WHEN e <= 65535 THEN ':db.part/db' WHEN e <= 268435455 THEN ':db.part/user' END AS part, min(e) AS start, max(e) + 1 AS idx FROM timelined_transactions WHERE timeline = 0 GROUP BY part"#,
        ),
        (
            "PRAGMA data_version",
            r#"SELECT * FROM pragma_data_version"#,
        ),
        (
            "plain fulltext_values",
            r#"CREATE TABLE fulltext_values_plain (rowid INTEGER PRIMARY KEY, text TEXT NOT NULL UNIQUE, searchid INT)"#,
        ),
        (
            "upsert by text",
            r#"INSERT INTO fulltext_values_plain (text, searchid) VALUES ('a', 1) ON CONFLICT(text) DO UPDATE SET searchid = excluded.searchid"#,
        ),
        (
            "view for INSTEAD OF",
            r#"CREATE VIEW fulltext_values_view AS SELECT * FROM fulltext_values_plain"#,
        ),
        (
            "INSTEAD OF trigger",
            r#"CREATE TRIGGER t1 INSTEAD OF INSERT ON fulltext_values_view BEGIN INSERT INTO fulltext_values_plain (text, searchid) VALUES (new.text, new.searchid); END"#,
        ),
    ];
    let mut failed = vec![];
    for (label, sql) in statements {
        if !report(label, c.execute_batch(sql)) {
            failed.push(label);
        }
    }
    eprintln!("schema statements that fail on Turso: {failed:?}");
}

/// The transactor stages writes in `temp.*` tables.
#[test]
fn temp_tables() {
    let c = TursoConn::open("").unwrap();
    report(
        "CREATE TABLE temp.x",
        c.execute_batch("CREATE TABLE temp.exact_searches (e0 INTEGER, a0 SMALLINT)"),
    );
    report(
        "INSERT INTO temp.x",
        c.execute(
            "INSERT INTO temp.exact_searches VALUES (?, ?)",
            &[1.into(), 2.into()],
        )
        .map(|_| ()),
    );
    report(
        "SELECT FROM temp.x",
        c.query("SELECT e0 FROM temp.exact_searches", &[], &mut |_| Ok(())),
    );
    report(
        "CREATE TEMP TABLE y",
        c.execute_batch("CREATE TEMP TABLE y (a INTEGER)"),
    );
    report(
        "CREATE UNIQUE INDEX temp.i ON y",
        c.execute_batch("CREATE UNIQUE INDEX IF NOT EXISTS temp.y_unique ON y (a)"),
    );
    report("DROP TABLE temp.y", c.execute_batch("DROP TABLE temp.y"));
}

/// Language features the compiler emits or will need.
#[test]
fn sql_features() {
    let c = TursoConn::open("").unwrap();
    c.execute_batch(
        "CREATE TABLE datoms (e INTEGER NOT NULL, a SMALLINT NOT NULL, v BLOB NOT NULL, tx INTEGER NOT NULL, value_type_tag SMALLINT NOT NULL);
         INSERT INTO datoms VALUES (1, 10, 'a', 100, 10), (2, 10, 'b', 100, 10), (1, 11, 5, 100, 5), (2, 11, 7.5, 100, 5), (3, 12, 1, 100, 0), (1, 12, 2, 100, 0);",
    )
    .unwrap();
    let probes = [
        ("backtick identifiers + self join", "SELECT DISTINCT `d0`.v AS `?n` FROM `datoms` AS `d0`, `datoms` AS `d1` WHERE `d0`.a = 10 AND `d1`.a = 11 AND `d0`.e = `d1`.e"),
        ("correlated NOT EXISTS", "SELECT `d0`.e FROM `datoms` AS `d0` WHERE `d0`.a = 10 AND NOT EXISTS (SELECT 1 FROM `datoms` AS `d1` WHERE `d1`.a = 12 AND `d1`.e = `d0`.e)"),
        ("UNION subquery join", "SELECT `d0`.v FROM `datoms` AS `d0`, (SELECT `d1`.e AS `?p` FROM `datoms` AS `d1` WHERE `d1`.a = 11 UNION SELECT `d2`.v AS `?p` FROM `datoms` AS `d2` WHERE `d2`.a = 12) AS `c00` WHERE `d0`.a = 10 AND `d0`.e = `c00`.`?p`"),
        ("VALUES input table", "SELECT `d0`.e FROM (SELECT 0 AS `?y` WHERE 0 UNION ALL VALUES (5), (6)) AS `c00`, `datoms` AS `d0` WHERE `d0`.a = 11 AND `c00`.`?y` = `d0`.v"),
        ("typeof / tag projection", "SELECT `d0`.v, `d0`.value_type_tag, typeof(`d0`.v) FROM `datoms` AS `d0` WHERE `d0`.a = 11"),
        ("nested aggregate + IS NOT NULL", "SELECT * FROM (SELECT sum(`?b`) AS `(sum ?b)` FROM (SELECT DISTINCT `d0`.v AS `?b` FROM `datoms` AS `d0` WHERE `d0`.a = 11)) WHERE `(sum ?b)` IS NOT NULL"),
        ("count(DISTINCT(x))", "SELECT count(DISTINCT(`?f`)) FROM (SELECT `d0`.e AS `?f` FROM `datoms` AS `d0` WHERE `d0`.a = 10)"),
        ("bare column with max (the ?x)", "SELECT * FROM (SELECT max(`?r`) AS `(max ?r)`, `?t` AS `?t` FROM (SELECT DISTINCT `d0`.v AS `?r`, `d0`.e AS `?t` FROM `datoms` AS `d0` WHERE `d0`.a = 11)) WHERE `(max ?r)` IS NOT NULL"),
        ("substr string match", "SELECT `d0`.v FROM `datoms` AS `d0` WHERE `d0`.a = 10 AND (substr(`d0`.v, 1, length('a')) = 'a')"),
        ("LIMIT -1 OFFSET", "SELECT e FROM datoms ORDER BY e LIMIT -1 OFFSET 2"),
        ("WITH RECURSIVE", "WITH RECURSIVE up(x, y) AS (SELECT e, v FROM datoms WHERE a = 12 UNION SELECT up.x, d.v FROM up, datoms AS d WHERE d.a = 12 AND d.e = up.y) SELECT * FROM up"),
        ("EXPLAIN QUERY PLAN", "EXPLAIN QUERY PLAN SELECT e FROM datoms WHERE a = 10"),
    ];
    for (label, sql) in probes {
        let mut rows = vec![];
        let r = c.query(sql, &[], &mut |row| {
            rows.push(
                (0..row.column_count())
                    .map(|i| row.get_value(i))
                    .collect::<Result<Vec<_>, _>>()?,
            );
            Ok(())
        });
        match r {
            Ok(()) => eprintln!("OK    {label}: {rows:?}"),
            Err(e) => eprintln!("FAIL  {label}: {e}"),
        }
    }
}

/// Turso promises to read SQLite files. A mentat store written by the
/// rusqlite engine has an FTS4 virtual table in its schema.
#[test]
fn open_rusqlite_store_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.db");
    let path = path.to_str().unwrap();
    {
        let mut store = mentat::Store::open(path).unwrap();
        store
            .transact(
                r#"[{:db/ident :p/name :db/valueType :db.type/string :db/cardinality :db.cardinality/one}
                    {:db/ident :p/age :db/valueType :db.type/long :db/cardinality :db.cardinality/one}]"#,
            )
            .unwrap();
        store
            .transact(r#"[{:p/name "Ada" :p/age 40} {:p/name "Ben" :p/age 30}]"#)
            .unwrap();
    }
    let opened = TursoConn::open(path);
    report(
        "open rusqlite-written store",
        opened.as_ref().map(|_| ()).map_err(|e| e.clone()),
    );
    let Ok(c) = opened else { return };

    let rows = c.query_rows("SELECT count(*) FROM datoms", &[], |r| r.get_i64(0));
    report(
        "read datoms",
        rows.as_ref().map(|_| ()).map_err(|e| e.clone()),
    );

    // Run the real compiler's SQL through the seam, with the schema the
    // rusqlite store holds.
    let store = mentat::Store::open(path).unwrap();
    let schema = store.current_schema().unwrap();
    let known = mentat_query_algebrizer::Known::for_schema(&schema);
    for q in [
        "[:find ?n ?a :where [?e :p/name ?n] [?e :p/age ?a] [(> ?a 35)]]",
        "[:find (sum ?a) . :where [_ :p/age ?a]]",
        "[:find ?n :where [?e :p/name ?n] (not [?e :p/age 30])]",
    ] {
        let out = mentat_transaction::query::q_once_on(&c, known, q, None, None);
        match out {
            Ok(o) => eprintln!("OK    q_once_on {q} => {:?}", o.results),
            Err(e) => eprintln!("FAIL  q_once_on {q}: {e:?}"),
        }
    }
}

/// Incremental view maintenance on the compiler's SQL shapes.
#[test]
fn materialized_views() {
    let c = TursoConn::open_with(
        "",
        TursoOptions {
            materialized_views: true,
            ..Default::default()
        },
    )
    .unwrap();
    c.execute_batch(
        "CREATE TABLE datoms (e INTEGER NOT NULL, a SMALLINT NOT NULL, v BLOB NOT NULL, tx INTEGER NOT NULL, value_type_tag SMALLINT NOT NULL);
         INSERT INTO datoms VALUES (1, 10, 'a', 100, 10), (1, 11, 5, 100, 5), (2, 10, 'b', 100, 10), (2, 11, 7, 100, 5);",
    )
    .unwrap();
    let views = [
        ("join", "CREATE MATERIALIZED VIEW v_join AS SELECT DISTINCT `d0`.v AS `?n`, `d1`.v AS `?a` FROM `datoms` AS `d0`, `datoms` AS `d1` WHERE `d0`.a = 10 AND `d1`.a = 11 AND `d0`.e = `d1`.e"),
        ("not exists", "CREATE MATERIALIZED VIEW v_not AS SELECT DISTINCT `d0`.v AS `?n` FROM `datoms` AS `d0` WHERE `d0`.a = 10 AND NOT EXISTS (SELECT 1 FROM `datoms` AS `d1` WHERE `d1`.a = 11 AND `d1`.v = 5 AND `d1`.e = `d0`.e)"),
        ("aggregate", "CREATE MATERIALIZED VIEW v_sum AS SELECT * FROM (SELECT sum(`?b`) AS `s` FROM (SELECT `d0`.v AS `?b`, `d0`.e AS `?e` FROM `datoms` AS `d0` WHERE `d0`.a = 11)) WHERE `s` IS NOT NULL"),
        ("grouped count", "CREATE MATERIALIZED VIEW v_cnt AS SELECT `d0`.a AS a, count(DISTINCT `d0`.e) AS n FROM `datoms` AS `d0` GROUP BY `d0`.a"),
    ];
    for (label, sql) in views {
        report(&format!("create view {label}"), c.execute_batch(sql));
    }
    c.execute_batch("INSERT INTO datoms VALUES (3, 10, 'c', 101, 10), (3, 11, 9, 101, 5); DELETE FROM datoms WHERE e = 1 AND a = 11;")
        .unwrap();
    for v in ["v_join", "v_not", "v_sum", "v_cnt"] {
        let mut rows = vec![];
        let r = c.query(&format!("SELECT * FROM {v} ORDER BY 1"), &[], &mut |row| {
            rows.push(
                (0..row.column_count())
                    .map(|i| row.get_value(i))
                    .collect::<Result<Vec<_>, _>>()?,
            );
            Ok(())
        });
        match r {
            Ok(()) => eprintln!("OK    after insert+delete {v}: {rows:?}"),
            Err(e) => eprintln!("FAIL  read {v}: {e}"),
        }
    }
}

/// Does the planner use mentat's per-attribute value index and the EAV
/// indexes, and how does it plan a correlated `NOT EXISTS`?
#[test]
fn planner_uses_mentat_indexes() {
    let c = TursoConn::open("").unwrap();
    c.execute_batch(
        "CREATE TABLE datoms (e INTEGER NOT NULL, a SMALLINT NOT NULL, v BLOB NOT NULL, tx INTEGER NOT NULL, value_type_tag SMALLINT NOT NULL);
         CREATE UNIQUE INDEX idx_datoms_eavt ON datoms (e, a, value_type_tag, v);
         CREATE UNIQUE INDEX idx_datoms_aevt ON datoms (a, e, value_type_tag, v);
         CREATE INDEX idx_auto_avet_10 ON datoms (a, v, e) WHERE a = 10;",
    )
    .unwrap();
    for q in [
        "SELECT `d0`.e FROM `datoms` AS `d0` WHERE `d0`.a = 10 AND `d0`.v = 'x'",
        "SELECT `d0`.v FROM `datoms` AS `d0` WHERE `d0`.e = 5 AND `d0`.a = 11",
        "SELECT DISTINCT `d0`.v FROM `datoms` AS `d0`, `datoms` AS `d1` WHERE `d0`.a = 10 AND `d1`.a = 11 AND `d0`.e = `d1`.e",
        "SELECT `d0`.e FROM `datoms` AS `d0` WHERE `d0`.a = 10 AND NOT EXISTS (SELECT 1 FROM `datoms` AS `d1` WHERE `d1`.a = 12 AND `d1`.e = `d0`.e)",
    ] {
        let mut plan = vec![];
        c.query(&format!("EXPLAIN QUERY PLAN {q}"), &[], &mut |r| {
            plan.push(r.get_text(3)?);
            Ok(())
        })
        .unwrap();
        eprintln!("PLAN  {q}\n      {plan:?}");
    }
}

/// End to end: the real compiler (algebrizer → projector → query-sql) runs on
/// Turso through `q_once_on`, over data written by the rusqlite transactor,
/// and agrees with the rusqlite engine on every query.
#[test]
fn compiler_end_to_end_matches_rusqlite() {
    use mentat::{Queryable, TemporalBound};

    // 1. A store written by the existing engine (no fulltext attributes).
    let mut store = mentat::Store::open("").unwrap();
    store
        .transact(
            r#"[{:db/ident :person/name :db/valueType :db.type/string :db/cardinality :db.cardinality/one :db/unique :db.unique/identity :db/index true}
                {:db/ident :person/born :db/valueType :db.type/long :db/cardinality :db.cardinality/one}
                {:db/ident :person/mentor :db/valueType :db.type/ref :db/cardinality :db.cardinality/one}
                {:db/ident :film/title :db/valueType :db.type/string :db/cardinality :db.cardinality/one}
                {:db/ident :film/year :db/valueType :db.type/long :db/cardinality :db.cardinality/one}
                {:db/ident :film/rating :db/valueType :db.type/double :db/cardinality :db.cardinality/one}
                {:db/ident :film/director :db/valueType :db.type/ref :db/cardinality :db.cardinality/one}
                {:db/ident :film/cast :db/valueType :db.type/ref :db/cardinality :db.cardinality/many}]"#,
        )
        .unwrap();
    let r = store
        .transact(
            r#"[{:db/id "ada" :person/name "Ada Okafor" :person/born 1961}
                {:db/id "ben" :person/name "Ben Lindqvist" :person/born 1975 :person/mentor "ada"}
                {:db/id "cy" :person/name "Cy Moreau" :person/born 1988 :person/mentor "ben"}
                {:db/id "dee" :person/name "Dee Park" :person/born 1992}
                {:db/id "f1" :film/title "Salt Road" :film/year 1994 :film/rating 7.5 :film/director "ada" :film/cast ["ben" "dee"]}
                {:db/id "f2" :film/title "Glass Harbour" :film/year 2003 :film/rating 8.1 :film/director "ada" :film/cast ["cy"]}
                {:db/id "f3" :film/title "Night Ferry" :film/year 2011 :film/rating 7.5 :film/director "ben" :film/cast ["cy" "dee"]}]"#,
        )
        .unwrap();
    let (t1, f1, dee) = (r.tx_id, r.tempids["f1"], r.tempids["dee"]);
    store
        .transact(&format!(
            "[[:db/add {f1} :film/year 1995] [:db/retract {f1} :film/cast {dee}]]"
        ))
        .unwrap();

    // 2. The same schema on Turso, minus FTS4 and its INSTEAD OF triggers;
    //    fulltext_values is a plain table so the fulltext views still compile.
    let turso = TursoConn::open("").unwrap();
    turso
        .execute_batch(
            r#"CREATE TABLE datoms (e INTEGER NOT NULL, a SMALLINT NOT NULL, v BLOB NOT NULL, tx INTEGER NOT NULL, value_type_tag SMALLINT NOT NULL, index_avet TINYINT NOT NULL DEFAULT 0, index_vaet TINYINT NOT NULL DEFAULT 0, index_fulltext TINYINT NOT NULL DEFAULT 0, unique_value TINYINT NOT NULL DEFAULT 0);
               CREATE UNIQUE INDEX idx_datoms_eavt ON datoms (e, a, value_type_tag, v);
               CREATE UNIQUE INDEX idx_datoms_aevt ON datoms (a, e, value_type_tag, v);
               CREATE TABLE timelined_transactions (e INTEGER NOT NULL, a SMALLINT NOT NULL, v BLOB NOT NULL, tx INTEGER NOT NULL, added TINYINT NOT NULL DEFAULT 1, value_type_tag SMALLINT NOT NULL, timeline TINYINT NOT NULL DEFAULT 0);
               CREATE INDEX idx_transactions_aevt ON timelined_transactions (a, e, value_type_tag, v, added, tx, timeline) WHERE timeline IS 0;
               CREATE VIEW transactions AS SELECT e, a, v, value_type_tag, tx, added FROM timelined_transactions WHERE timeline IS 0;
               CREATE TABLE fulltext_values (rowid INTEGER PRIMARY KEY, text TEXT NOT NULL UNIQUE, searchid INT);
               CREATE VIEW fulltext_datoms AS SELECT e, a, fulltext_values.text AS v, tx, value_type_tag, index_avet, index_vaet, index_fulltext, unique_value FROM datoms, fulltext_values WHERE datoms.index_fulltext IS NOT 0 AND datoms.v = fulltext_values.rowid;
               CREATE VIEW all_datoms AS SELECT e, a, v, tx, value_type_tag, index_avet, index_vaet, index_fulltext, unique_value FROM datoms WHERE index_fulltext IS 0 UNION ALL SELECT e, a, v, tx, value_type_tag, index_avet, index_vaet, index_fulltext, unique_value FROM fulltext_datoms;"#,
        )
        .unwrap();

    // 3. Copy the rows across.
    let src = store.sqlite_ref();
    for (table, cols) in [
        (
            "datoms",
            "e, a, v, tx, value_type_tag, index_avet, index_vaet, index_fulltext, unique_value",
        ),
        (
            "timelined_transactions",
            "e, a, v, tx, added, value_type_tag, timeline",
        ),
    ] {
        let n = cols.split(',').count();
        let mut stmt = src.prepare(&format!("SELECT {cols} FROM {table}")).unwrap();
        let insert = format!(
            "INSERT INTO {table} ({cols}) VALUES ({})",
            vec!["?"; n].join(", ")
        );
        let mut rows = stmt.query([]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            let vals: Vec<SqlValue> = (0..n)
                .map(|i| match row.get::<_, rusqlite::types::Value>(i).unwrap() {
                    rusqlite::types::Value::Null => SqlValue::Null,
                    rusqlite::types::Value::Integer(i) => SqlValue::Integer(i),
                    rusqlite::types::Value::Real(r) => SqlValue::Real(r),
                    rusqlite::types::Value::Text(s) => SqlValue::Text(s),
                    rusqlite::types::Value::Blob(b) => SqlValue::Blob(b),
                })
                .collect();
            turso.execute(&insert, &vals).unwrap();
        }
    }

    // 4. Every query: the same results from Turso as from rusqlite.
    let schema = store.current_schema().unwrap();
    let known = mentat_query_algebrizer::Known::for_schema(&schema);
    let queries = [
        "[:find ?n :where [_ :person/name ?n] :order ?n]",
        r#"[:find ?t :where [?d :person/name "Ada Okafor"] [?f :film/director ?d] [?f :film/title ?t] :order ?t]"#,
        "[:find ?t ?y :where [?f :film/title ?t] [?f :film/year ?y] [(> ?y 2000)] :order ?y]",
        "[:find [?t ...] :where [_ :film/title ?t] :order ?t]",
        r#"[:find ?y . :where [?f :film/title "Night Ferry"] [?f :film/year ?y]]"#,
        "[:find ?n :where [?p :person/name ?n] (not [_ :film/director ?p]) :order ?n]",
        "[:find ?n :where [?p :person/name ?n] (not-join [?p] [?f :film/cast ?p] [?f :film/year ?y] [(< ?y 2000)]) :order ?n]",
        "[:find ?t :where [?f :film/title ?t] (or [?f :film/year 2003] [?f :film/year 2011]) :order ?t]",
        "[:find ?n :where [?p :person/name ?n] (or-join [?p] [_ :film/director ?p] (and [?p :person/born ?b] [(> ?b 1990)])) :order ?n]",
        "[:find ?n :where [?p :person/name ?n] [(missing? $ ?p :person/mentor)] :order ?n]",
        "[:find ?n ?b :where [?p :person/name ?n] [(get-else $ ?p :person/born 0) ?b] :order ?n]",
        "[:find ?dn (count ?f) :where [?f :film/director ?d] [?d :person/name ?dn] :order ?dn]",
        "[:find (sum ?r) . :where [_ :film/rating ?r]]",
        "[:find (sum ?r) . :with ?f :where [?f :film/rating ?r]]",
        "[:find (max ?r) (the ?t) :where [?f :film/rating ?r] [?f :film/title ?t]]",
        "[:find (avg ?b) . :where [_ :person/born ?b]]",
        "[:find ?an ?gn :rules [[(grand ?x ?z) [?x :person/mentor ?y] [?y :person/mentor ?z]]] :where (grand ?a ?g) [?a :person/name ?an] [?g :person/name ?gn]]",
        // Recursive rule (WITH RECURSIVE) and a multi-clause one (or-join).
        "[:find ?an ?mn :rules [[(lineage ?a ?m) [?a :person/mentor ?m]] [(lineage ?a ?m) [?a :person/mentor ?x] (lineage ?x ?m)]] :where (lineage ?a ?m) [?a :person/name ?an] [?m :person/name ?mn] :order ?an ?mn]",
        "[:find ?n :rules [[(credited ?p) [_ :film/director ?p]] [(credited ?p) [_ :film/cast ?p]]] :where [?p :person/name ?n] (credited ?p) :order ?n]",
        // A NOT EXISTS in the recursive arm, correlated with the recursive table.
        "[:find ?an ?mn :rules [[(lineage ?a ?m) [?a :person/mentor ?m]] [(lineage ?a ?m) [?a :person/mentor ?x] (lineage ?x ?m) (not [?m :person/born 1961])]] :where (lineage ?a ?m) [?a :person/name ?an] [?m :person/name ?mn] :order ?an ?mn]",
        r#"[:find ?t :where [_ :film/title ?t] [(starts-with? ?t "Glass")]]"#,
        &format!("[:find ?v ?tx ?added :where [{f1} :film/year ?v ?tx ?added] :order ?tx ?added]"),
        "[:find ?e ?a :where [?e ?a 2003]]",
        r#"[:find (pull ?f [:film/title :film/year {:film/director [:person/name]}]) . :where [?f :film/title "Salt Road"]]"#,
    ];
    let mut checked = 0;
    for q in queries {
        let want = store.q_once(q, None).map(|o| o.results);
        let got =
            mentat_transaction::query::q_once_on(&turso, known, q, None, None).map(|o| o.results);
        match (&want, &got) {
            (Ok(w), Ok(g)) => {
                assert_eq!(w, g, "results differ for {q}");
                if q.contains(":rules") {
                    assert!(!w.is_empty(), "no rows to compare for {q}");
                }
            }
            _ => panic!("{q}\n  rusqlite: {want:?}\n  turso:    {got:?}"),
        }
        checked += 1;
    }

    // Collection input (VALUES) and the temporal (as-of) path.
    let coll = "[:find ?t :in $ [?y ...] :where [?f :film/year ?y] [?f :film/title ?t] :order ?t]";
    let inputs = || {
        mentat::QueryInputs::with_collection(
            mentat::Variable::from_valid_name("?y"),
            vec![
                mentat::TypedValue::Long(2003),
                mentat::TypedValue::Long(2011),
            ],
        )
    };
    assert_eq!(
        store.q_once(coll, inputs()).unwrap().results,
        mentat_transaction::query::q_once_on(&turso, known, coll, inputs(), None)
            .unwrap()
            .results
    );
    let asof = "[:find ?n :where [?f :film/title \"Salt Road\"] [?f :film/cast ?p] [?p :person/name ?n] :order ?n]";
    assert_eq!(
        store.q_once_as_of(asof, None, t1).unwrap().results,
        mentat_transaction::query::q_once_on(
            &turso,
            known,
            asof,
            None,
            Some(TemporalBound::AsOf(t1))
        )
        .unwrap()
        .results
    );
    eprintln!(
        "compiler end to end: {} queries agree between rusqlite and Turso",
        checked + 2
    );
}
