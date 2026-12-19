//! Mentat in the browser: a [`TursoStore`] in memory, with EDN in and JSON
//! out. Build with `scripts/build-wasm.sh`; the demo page is in `web/`.
//!
//! JSON shapes:
//! - transact: `{"tx_id", "tx_instant", "tempids": {name: id}, "datoms_asserted", "datoms_retracted"}`.
//! - query: `null` or a value for `[:find ?x .]`; an array for `[:find [?x ...]]`
//!   and `[:find [?x ?y]]`; an array of arrays for relations.
//! - values: refs `{":db/id": n}`, keywords `":ns/name"`, instants RFC 3339,
//!   uuids as strings, bytes as hex; pulled entities are objects.

use core_traits::{Binding, StructuredMap, TypedValue};
use mentat_core::TxReport;
use mentat_query_projector::QueryResults;
use mentat_turso::TursoStore;
use serde_json::{json, Value as Json};
use wasm_bindgen::prelude::*;

/// An in-memory mentat store. Its data lives until the page is closed.
#[wasm_bindgen]
pub struct Mentat {
    store: TursoStore,
}

#[wasm_bindgen]
impl Mentat {
    #[wasm_bindgen(constructor)]
    pub fn new() -> Result<Mentat, JsError> {
        Ok(Mentat {
            store: TursoStore::open_in_memory().map_err(err)?,
        })
    }

    /// Transact `edn` (a vector of tx data). Returns the report as JSON.
    pub fn transact(&mut self, edn: &str) -> Result<String, JsError> {
        let report = self.store.transact(edn).map_err(err)?;
        Ok(report_json(&report).to_string())
    }

    /// Transact `edn` with its `:db/txInstant` pinned to `tx_instant_micros`
    /// (microseconds since the epoch), to replay a saved transaction exactly.
    pub fn replay(&mut self, edn: &str, tx_instant_micros: f64) -> Result<String, JsError> {
        let mut entities = edn::parse::entities(edn).map_err(err)?;
        let pin = format!(
            "[[:db/add (transaction-tx) :db/txInstant #instmicros {}]]",
            tx_instant_micros as i64
        );
        entities.extend(edn::parse::entities(&pin).map_err(err)?);
        let report = self.store.transact_entities(entities).map_err(err)?;
        Ok(report_json(&report).to_string())
    }

    /// Run a Datalog query. `options` is JSON or empty:
    /// `{"inputs": [...], "asOf": tx, "since": tx}`, inputs in `:in` order.
    pub fn query(&self, query: &str, options: Option<String>) -> Result<String, JsError> {
        Ok(self.query_json(query, options.as_deref())?.to_string())
    }
}

impl Mentat {
    pub fn query_json(&self, query: &str, options: Option<&str>) -> Result<Json, JsError> {
        let options: Json = match options.map(str::trim) {
            None | Some("") => Json::Null,
            Some(s) => {
                serde_json::from_str(s).map_err(|e| JsError::new(&format!("options: {e}")))?
            }
        };
        let (inputs, temporal) =
            mentat_transaction::options::options_from_json(self.store.schema(), query, &options)
                .map_err(err)?;
        let output = self
            .store
            .q_temporal(query, Some(inputs), temporal)
            .map_err(err)?;
        Ok(results_json(&output.results))
    }
}

fn err(e: impl std::fmt::Display) -> JsError {
    JsError::new(&e.to_string())
}

pub fn report_json(report: &TxReport) -> Json {
    let tempids: serde_json::Map<String, Json> = report
        .tempids
        .iter()
        .map(|(k, v)| (k.clone(), Json::from(*v)))
        .collect();
    json!({
        "tx_id": report.tx_id,
        "tx_instant": edn::format_instant(report.tx_instant),
        "tx_instant_micros": edn::instant_micros(report.tx_instant),
        "tempids": tempids,
        "datoms_asserted": report.datoms_asserted,
        "datoms_retracted": report.datoms_retracted,
    })
}

pub fn results_json(results: &QueryResults) -> Json {
    match results {
        QueryResults::Scalar(b) => b.as_ref().map_or(Json::Null, binding_json),
        QueryResults::Tuple(t) => t
            .as_ref()
            .map_or(Json::Null, |t| t.iter().map(binding_json).collect()),
        QueryResults::Coll(c) => c.iter().map(binding_json).collect(),
        QueryResults::Rel(r) => r
            .values
            .chunks(r.width.max(1))
            .map(|row| row.iter().map(binding_json).collect::<Json>())
            .collect(),
    }
}

fn typed_json(tv: &TypedValue) -> Json {
    use TypedValue::*;
    match tv {
        Ref(r) => json!({ ":db/id": r }),
        Boolean(b) => json!(b),
        Long(l) => json!(l),
        Double(d) => json!(d.into_inner()),
        String(s) => json!(s.as_str()),
        Keyword(k) => json!(k.to_string()),
        Instant(t) => json!(edn::format_instant(*t)),
        Uuid(u) => json!(u.to_string()),
        Bytes(b) => json!(b
            .iter()
            .map(|x| format!("{x:02x}"))
            .collect::<std::string::String>()),
    }
}

fn binding_json(b: &Binding) -> Json {
    match b {
        Binding::Scalar(tv) => typed_json(tv),
        Binding::Vec(vs) => vs.iter().map(binding_json).collect(),
        Binding::Map(m) => Json::Object(map_json(m)),
    }
}

fn map_json(m: &StructuredMap) -> serde_json::Map<String, Json> {
    m.0.iter()
        .map(|(k, v)| {
            // A pulled entity's own `:db/id` is the plain id.
            let v = match v {
                Binding::Scalar(TypedValue::Ref(e)) if k.to_string() == ":db/id" => json!(e),
                _ => binding_json(v),
            };
            (k.to_string(), v)
        })
        .collect()
}
