//! The browser build, run in Node: `cargo test -p mentat_wasm --target wasm32-unknown-unknown`.
#![cfg(target_arch = "wasm32")]

use mentat_wasm::Mentat;
use serde_json::{json, Value as Json};
use wasm_bindgen_test::*;

const SCHEMA: &str = r#"[
  {:db/ident :p/name :db/valueType :db.type/string :db/cardinality :db.cardinality/one
   :db/unique :db.unique/identity :db/index true}
  {:db/ident :p/age :db/valueType :db.type/long :db/cardinality :db.cardinality/one}
  {:db/ident :p/likes :db/valueType :db.type/keyword :db/cardinality :db.cardinality/many}
  {:db/ident :p/friend :db/valueType :db.type/ref :db/cardinality :db.cardinality/many}]"#;

const DATA: &str = r#"[
  {:db/id "a" :p/name "Ada" :p/age 36 :p/likes [:math :chess]}
  {:db/id "b" :p/name "Bo" :p/age 22 :p/friend "a"}
  {:db/id "c" :p/name "Cy" :p/age 22 :p/friend "b"}]"#;

fn store() -> Mentat {
    let mut m = Mentat::new().unwrap();
    m.transact(SCHEMA).unwrap();
    m.transact(DATA).unwrap();
    m
}

fn q(m: &Mentat, query: &str, options: Option<&str>) -> Json {
    m.query_json(query, options)
        .unwrap_or_else(|_| panic!("query failed: {query}"))
}

#[wasm_bindgen_test]
fn transact_reports_ids_and_time() {
    let mut m = Mentat::new().unwrap();
    let r: Json = serde_json::from_str(&m.transact(SCHEMA).unwrap()).unwrap();
    assert!(r["tx_id"].as_i64().unwrap() > 0);
    // The JS clock: a real, current timestamp.
    assert!(r["tx_instant"].as_str().unwrap().starts_with("20"), "{r}");
    let r: Json = serde_json::from_str(&m.transact(DATA).unwrap()).unwrap();
    assert_eq!(r["tempids"].as_object().unwrap().len(), 3);
}

#[wasm_bindgen_test]
fn queries() {
    let m = store();
    assert_eq!(
        q(
            &m,
            "[:find ?n ?a :where [?e :p/name ?n] [?e :p/age ?a] :order ?n]",
            None
        ),
        json!([["Ada", 36], ["Bo", 22], ["Cy", 22]])
    );
    assert_eq!(
        q(
            &m,
            "[:find [?k ...] :where [?e :p/name \"Ada\"] [?e :p/likes ?k] :order ?k]",
            None
        ),
        json!([":chess", ":math"])
    );
    assert_eq!(
        q(&m, "[:find (count ?e) . :where [?e :p/name _]]", None),
        json!(3)
    );
    assert_eq!(
        q(
            &m,
            "[:find [?n ...] :in ?age :where [?e :p/age ?age] [?e :p/name ?n] :order ?n]",
            Some(r#"{"inputs": [22]}"#)
        ),
        json!(["Bo", "Cy"])
    );
}

#[wasm_bindgen_test]
fn rules_and_pull() {
    let m = store();
    let reach = "[:find [?fn ...]
                  :rules [[(knows ?a ?b) [?a :p/friend ?b]]
                          [(knows ?a ?b) [?a :p/friend ?x] (knows ?x ?b)]]
                  :where [?e :p/name \"Cy\"] (knows ?e ?f) [?f :p/name ?fn] :order ?fn]";
    assert_eq!(q(&m, reach, None), json!(["Ada", "Bo"]));
    let pull = q(
        &m,
        "[:find (pull ?e [:p/name {:p/friend [:p/name]}]) . :where [?e :p/name \"Bo\"]]",
        None,
    );
    assert_eq!(pull[":p/name"], json!("Bo"));
    assert_eq!(pull[":p/friend"][0][":p/name"], json!("Ada"));
}

#[wasm_bindgen_test]
fn as_of_and_errors() {
    let mut m = store();
    let r: Json =
        serde_json::from_str(&m.transact(r#"[{:p/name "Ada" :p/age 37}]"#).unwrap()).unwrap();
    let before = r["tx_id"].as_i64().unwrap() - 1;
    let age = "[:find ?a . :where [?e :p/name \"Ada\"] [?e :p/age ?a]]";
    assert_eq!(q(&m, age, None), json!(37));
    assert_eq!(
        q(&m, age, Some(&format!(r#"{{"asOf": {before}}}"#))),
        json!(36)
    );
    assert!(m.transact("[[:db/add \"x\" :no/such 1]]").is_err());
    assert!(m.query_json("[:find ?x :where", None).is_err());
}

#[wasm_bindgen_test]
fn replay_reproduces_ids_and_times() {
    let pinned = r#"[{:p/name "Di" :p/age 50}
 [:db/add "datomic.tx" :db/txInstant #inst "2001-02-03T04:05:06.789Z"]]"#;
    let txs = [SCHEMA, DATA, r#"[{:p/name "Ada" :p/age 37}]"#, pinned];
    let mut original = Mentat::new().unwrap();
    let reports: Vec<Json> = txs
        .iter()
        .map(|edn| serde_json::from_str(&original.transact(edn).unwrap()).unwrap())
        .collect();

    let mut copy = Mentat::new().unwrap();
    for (edn, r) in txs.iter().zip(&reports) {
        let micros = r["tx_instant_micros"].as_f64().unwrap();
        let again: Json = serde_json::from_str(&copy.replay(edn, micros).unwrap()).unwrap();
        assert_eq!(again["tx_id"], r["tx_id"]);
        assert_eq!(again["tx_instant"], r["tx_instant"]);
        assert_eq!(again["tempids"], r["tempids"]);
    }
    assert_eq!(
        reports[3]["tx_instant"],
        json!("2001-02-03T04:05:06.789+00:00")
    );
    // Everything matches but the bootstrap transaction's instant, which is
    // when each store was created.
    let everything = "[:find ?e ?a ?v ?tx :where [?e ?a ?v ?tx] :order ?e ?a ?tx]";
    let (a, b) = (q(&copy, everything, None), q(&original, everything, None));
    let boot = json!({":db/id": 268435456});
    let differ: Vec<_> = a
        .as_array()
        .unwrap()
        .iter()
        .zip(b.as_array().unwrap())
        .filter(|(x, y)| x != y)
        .collect();
    assert_eq!(a.as_array().unwrap().len(), b.as_array().unwrap().len());
    assert!(differ.len() <= 1, "{differ:?}");
    assert!(
        differ.iter().all(|(x, _)| x[0] == boot && x[3] == boot),
        "{differ:?}"
    );
}
