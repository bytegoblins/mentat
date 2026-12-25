// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! The old engine's compiler on Turso, against the same on rusqlite.
//! Run with `--nocapture` to see the report.

// The report is part of the point of these tests.
#![allow(clippy::print_stderr)]

use mentat_turso::TursoConn;
use sql_traits::conn::{SqlConn, SqlConnExt, SqlValue};

fn report(label: &str, r: Result<(), sql_traits::conn::SqlError>) {
    match r {
        Ok(()) => eprintln!("OK    {label}"),
        Err(e) => eprintln!("FAIL  {label}: {e}"),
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
