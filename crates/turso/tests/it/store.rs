//! The Turso store against the rusqlite store: the same transactions must
//! leave the same datoms and log, assign the same ids, and answer queries the
//! same way. Only `:db/txInstant` values differ (wall clock).

use mentat::{Queryable, Store};
use mentat_turso::TursoStore;

/// Transactions exercising the transactor: schema, upserts, cardinality
/// one/many, retraction, lookup refs, CAS, retractEntity, schema alteration.
const TXS: &[&str] = &[
    r#"[{:db/ident :p/name :db/valueType :db.type/string :db/cardinality :db.cardinality/one
         :db/unique :db.unique/identity :db/index true}
        {:db/ident :p/age :db/valueType :db.type/long :db/cardinality :db.cardinality/one}
        {:db/ident :p/score :db/valueType :db.type/double :db/cardinality :db.cardinality/one}
        {:db/ident :p/likes :db/valueType :db.type/keyword :db/cardinality :db.cardinality/many}
        {:db/ident :p/friend :db/valueType :db.type/ref :db/cardinality :db.cardinality/many}
        {:db/ident :p/active :db/valueType :db.type/boolean :db/cardinality :db.cardinality/one}
        {:db/ident :p/id :db/valueType :db.type/uuid :db/cardinality :db.cardinality/one}
        {:db/ident :p/born :db/valueType :db.type/instant :db/cardinality :db.cardinality/one}]"#,
    r#"[{:db/id "a" :p/name "Ada" :p/age 36 :p/score 9.5 :p/likes [:math :poetry] :p/active true
         :p/id #uuid "550e8400-e29b-41d4-a716-446655440000" :p/born #inst "1815-12-10T00:00:00Z"}
        {:db/id "b" :p/name "Bo" :p/age 22 :p/likes :chess :p/friend "a"}
        {:db/id "c" :p/name "Cy" :p/age 22 :p/friend ["a" "b"]}]"#,
    // Upsert by identity, change a cardinality-one value, add to a many.
    r#"[{:p/name "Ada" :p/age 37 :p/likes :chess}]"#,
    r#"[[:db/retract [:p/name "Bo"] :p/likes :chess] [:db/add [:p/name "Bo"] :p/score 7.0]]"#,
    r#"[[:db.fn/cas [:p/name "Cy"] :p/age 22 23]]"#,
    r#"[[:db/retractEntity [:p/name "Bo"]]]"#,
    // Schema alteration: make :p/age indexed.
    r#"[{:db/id :p/age :db/index true}]"#,
    r#"[{:p/name "Di" :p/age 23 :p/friend [:p/name "Ada"]}]"#,
];

const QUERIES: &[&str] = &[
    "[:find ?n ?a :where [?e :p/name ?n] [?e :p/age ?a] :order ?n]",
    "[:find ?n :where [?e :p/name ?n] [?e :p/friend ?f] [?f :p/name \"Ada\"] :order ?n]",
    "[:find ?k :where [?e :p/name \"Ada\"] [?e :p/likes ?k] :order ?k]",
    "[:find (count ?e) . :where [?e :p/name _]]",
    "[:find ?a (count ?e) :where [?e :p/age ?a] :order ?a]",
    "[:find ?n :where [?e :p/name ?n] (not [?e :p/friend _]) :order ?n]",
    "[:find ?s . :where [?e :p/name \"Ada\"] [?e :p/score ?s]]",
    "[:find ?b ?u ?t :where [?e :p/name \"Ada\"] [?e :p/active ?b] [?e :p/id ?u] [?e :p/born ?t]]",
    "[:find (pull ?e [:p/name :p/age {:p/friend [:p/name]}]) . :where [?e :p/name \"Cy\"]]",
    "[:find ?fn :rules [[(knows ?a ?b) [?a :p/friend ?b]] [(knows ?a ?b) [?a :p/friend ?x] (knows ?x ?b)]]
      :where [?e :p/name \"Di\"] (knows ?e ?f) [?f :p/name ?fn] :order ?fn]",
    "[:find ?e ?a ?v ?added :where [?e ?a ?v ?tx ?added] [?e :p/name \"Cy\"] :order ?a ?v ?added]",
];

/// Every datom and log row, minus `:db/txInstant` values, as text.
const DATOMS: &str =
    "SELECT e, a, quote(v), tx, value_type_tag, index_avet, index_vaet, unique_value \
     FROM datoms WHERE a <> 3 ORDER BY e, a, value_type_tag, v";
const LOG: &str = "SELECT e, a, quote(v), tx, added, value_type_tag FROM timelined_transactions \
     WHERE a <> 3 ORDER BY tx, e, a, value_type_tag, v, added";

fn rusqlite_rows(store: &Store, sql: &str) -> Vec<String> {
    let mut stmt = store.sqlite_ref().prepare(sql).unwrap();
    let n = stmt.column_count();
    stmt.query_map([], |r| {
        Ok((0..n)
            .map(|i| format!("{:?}", r.get::<_, rusqlite::types::Value>(i).unwrap()))
            .collect::<Vec<_>>()
            .join(" "))
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

fn turso_rows(store: &TursoStore, sql: &str) -> Vec<String> {
    use sql_traits::conn::{SqlConn, SqlValue};
    let mut out = vec![];
    store
        .conn()
        .query(sql, &[], &mut |row| {
            let vals: Vec<String> = (0..row.column_count())
                .map(|i| {
                    row.get_value(i).map(|v| match v {
                        SqlValue::Null => "Null".to_string(),
                        SqlValue::Integer(i) => format!("Integer({i})"),
                        SqlValue::Real(r) => format!("Real({r:?})"),
                        SqlValue::Text(s) => format!("Text({s:?})"),
                        SqlValue::Blob(b) => format!("Blob({b:?})"),
                    })
                })
                .collect::<Result<_, _>>()?;
            out.push(vals.join(" "));
            Ok(())
        })
        .unwrap();
    out
}

#[test]
fn same_transactions_same_store() {
    let mut want = Store::open("").unwrap();
    let mut got = TursoStore::open_in_memory().unwrap();

    // The bootstrap transaction alone already agrees.
    assert_eq!(rusqlite_rows(&want, DATOMS), turso_rows(&got, DATOMS));

    for tx in TXS {
        let w = want.transact(tx).unwrap();
        let g = got.transact(tx).unwrap();
        assert_eq!(w.tx_id, g.tx_id, "tx id for {tx}");
        assert_eq!(w.tempids, g.tempids, "tempids for {tx}");
        assert_eq!(
            rusqlite_rows(&want, DATOMS),
            turso_rows(&got, DATOMS),
            "datoms after {tx}"
        );
    }
    assert_eq!(rusqlite_rows(&want, LOG), turso_rows(&got, LOG));
    assert_eq!(&want.conn().current_schema().as_ref().clone(), got.schema());

    for q in QUERIES {
        let w = want.q_once(q, None).map(|o| o.results);
        let g = got.q_once(q, None).map(|o| o.results);
        match (&w, &g) {
            (Ok(w), Ok(g)) => {
                assert!(!w.is_empty(), "no rows to compare for {q}");
                assert_eq!(w, g, "results differ for {q}");
            }
            _ => panic!("{q}\n  rusqlite: {w:?}\n  turso:    {g:?}"),
        }
    }
}

#[test]
fn errors_roll_back() {
    let mut store = TursoStore::open_in_memory().unwrap();
    store.transact(TXS[0]).unwrap();
    let before = turso_rows(&store, DATOMS);
    // Two values for a cardinality-one attribute in one transaction.
    let err = store
        .transact(r#"[[:db/add "x" :p/age 1] [:db/add "x" :p/age 2]]"#)
        .unwrap_err();
    assert!(!err.to_string().is_empty());
    assert_eq!(before, turso_rows(&store, DATOMS));
    // Still writable.
    store.transact(r#"[{:p/name "Ev"}]"#).unwrap();
}

#[test]
fn fulltext_is_refused() {
    let mut store = TursoStore::open_in_memory().unwrap();
    store
        .transact(
            r#"[{:db/ident :doc/text :db/valueType :db.type/string
                 :db/cardinality :db.cardinality/one :db/fulltext true :db/index true}]"#,
        )
        .unwrap();
    let err = store.transact(r#"[{:doc/text "hello"}]"#).unwrap_err();
    assert!(err.to_string().contains("fulltext"), "{err}");
}

#[test]
fn as_of() {
    let mut store = TursoStore::open_in_memory().unwrap();
    store.transact(TXS[0]).unwrap();
    let t = store
        .transact(r#"[{:p/name "Ada" :p/age 36}]"#)
        .unwrap()
        .tx_id;
    store.transact(r#"[{:p/name "Ada" :p/age 37}]"#).unwrap();
    let q = "[:find ?a . :where [?e :p/name \"Ada\"] [?e :p/age ?a]]";
    let now = store.q_once(q, None).unwrap().results;
    let then = store.q_once_as_of(q, None, t).unwrap().results;
    assert_ne!(now, then);
    assert_eq!(format!("{then:?}"), "Scalar(Some(Scalar(Long(36))))");
}

/// Explain mode, and the partial-index terms on Turso: a constant on an
/// indexed attribute seeks `idx_datoms_avet`, a constant ref `idx_datoms_vaet`,
/// and the terms drop no rows, including for `:p/age`, indexed by schema
/// alteration after its datoms were written.
#[test]
fn explain_and_partial_index_terms() {
    use mentat_transaction::query::QueryExplanation;

    let mut store = TursoStore::open_in_memory().unwrap();
    for tx in TXS {
        store.transact(tx).unwrap();
    }
    let plan = |q: &str| match store.q_explain(q, None, None, true).unwrap() {
        QueryExplanation::ExecutionPlan {
            query,
            steps,
            analysis,
        } => {
            let a = analysis.expect("analyze was asked for");
            assert!(a.stats.counters.iter().any(|(k, _)| *k == "rows_read"));
            let plan: Vec<String> = steps.into_iter().map(|s| s.detail).collect();
            (query.sql, plan.join("; "), a.stats.rows)
        }
        _ => panic!("expected SQL for {q}"),
    };

    let (sql, p, rows) = plan(r#"[:find ?e :where [?e :p/name "Ada"]]"#);
    assert!(sql.contains("index_avet IS NOT 0"), "{sql}");
    assert!(p.contains("idx_datoms_avet"), "{p}");
    assert_eq!(rows, 1);

    let (sql, p, rows) = plan("[:find ?n :where [?e :p/age 37] [?e :p/name ?n]]");
    assert!(sql.contains("index_avet IS NOT 0"), "{sql}");
    assert!(p.contains("idx_datoms_avet"), "{p}");
    assert_eq!(rows, 1, "altered to indexed after its datoms were written");
    assert_eq!(
        format!(
            "{:?}",
            store
                .q_once("[:find ?n . :where [?e :p/age 37] [?e :p/name ?n]]", None)
                .unwrap()
                .results
        ),
        r#"Scalar(Some(Scalar(String("Ada"))))"#
    );

    let ada = match store
        .q_once(r#"[:find ?e . :where [?e :p/name "Ada"]]"#, None)
        .unwrap()
        .results
    {
        mentat_query_projector::QueryResults::Scalar(Some(b)) => b.into_entid().unwrap(),
        r => panic!("{r:?}"),
    };
    let q = format!("[:find ?n :where [?x :p/friend {ada}] [?x :p/name ?n]]");
    let (sql, p, rows) = plan(&q);
    assert!(sql.contains("index_vaet IS NOT 0"), "{sql}");
    assert!(p.contains("idx_datoms_vaet"), "{p}");
    assert_eq!(rows, 2, "Cy and Di (Bo was retracted)");
    // The same question as a join, which gets no term, has the same answer.
    let joined = r#"[:find ?n :where [?a :p/name "Ada"] [?x :p/friend ?a] [?x :p/name ?n]]"#;
    let (sql, _, _) = plan(joined);
    assert!(!sql.contains("index_vaet"), "{sql}");
    assert_eq!(
        store.q_once(&q, None).unwrap().results,
        store.q_once(joined, None).unwrap().results
    );
}
