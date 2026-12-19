//! A mentat store on Turso: create/open, transact, query. Everything goes
//! through `SqlConn`, so it builds without rusqlite, including for the
//! browser (`wasm32-unknown-unknown`).
//!
//! Single connection, single writer. Fulltext attributes are refused for now.

mod schema;
mod storing;

use core_traits::{Entid, TypedValue};
use mentat_core::{IdentMap, Schema, TxReport};
use mentat_db::db::TypedSQLValue;
use mentat_db::{entids, NullWatcher, Partition, PartitionMap, SchemaBuilding};
use mentat_query_algebrizer::{Known, QueryInputs, TemporalBound};
use mentat_query_projector::QueryOutput;
use mentat_transaction::query::QueryExplanation;
use public_traits::errors::{MentatError, Result};
use sql_traits::conn::{SqlConn, SqlConnExt, SqlError, SqlValue};

pub use storing::TursoStoring;

use crate::TursoConn;

pub struct TursoStore {
    conn: TursoConn,
    schema: Schema,
}

fn decode(v: SqlValue, tag: i64) -> std::result::Result<TypedValue, SqlError> {
    TypedValue::from_sql(v, tag as i32).map_err(|e| SqlError::new(e.to_string()))
}

impl TursoStore {
    /// Open the store on `conn`, creating it if the database is empty.
    pub fn open(conn: TursoConn) -> Result<TursoStore> {
        let exists = conn
            .query_opt(
                "SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'known_parts'",
                &[],
                |r| r.get_i64(0),
            )?
            .is_some();
        if !exists {
            in_tx(&conn, create)?;
        }
        let schema = read_schema(&conn)?;
        Ok(TursoStore { conn, schema })
    }

    /// A new in-memory store.
    pub fn open_in_memory() -> Result<TursoStore> {
        Self::open(TursoConn::open("")?)
    }

    pub fn conn(&self) -> &TursoConn {
        &self.conn
    }

    pub fn schema(&self) -> &Schema {
        &self.schema
    }

    /// Transact `edn` (a vector of tx data), atomically.
    pub fn transact(&mut self, edn: &str) -> Result<TxReport> {
        self.transact_entities(edn::parse::entities(edn)?)
    }

    /// Transact parsed tx data, atomically.
    pub fn transact_entities(
        &mut self,
        entities: Vec<edn::entities::Entity<edn::ValueAndSpan>>,
    ) -> Result<TxReport> {
        let schema = &self.schema;
        let (report, next_schema) = in_tx(&self.conn, |conn| {
            let partition_map = read_partition_map(conn)?;
            let storing = TursoStoring {
                conn,
                read: Some(partition_map.clone()),
            };
            let (report, _parts, next_schema, _w) = mentat_db::transact(
                &storing,
                partition_map,
                schema,
                schema,
                NullWatcher(),
                entities,
            )?;
            Ok((report, next_schema))
        })?;
        if let Some(schema) = next_schema {
            self.schema = schema;
        }
        Ok(report)
    }

    /// Run a Datalog query.
    pub fn q_once<T>(&self, query: &str, inputs: T) -> Result<QueryOutput>
    where
        T: Into<Option<QueryInputs>>,
    {
        self.q_temporal(query, inputs, None)
    }

    /// Run a Datalog query against the store as of transaction `tx`.
    pub fn q_once_as_of<T>(&self, query: &str, inputs: T, tx: Entid) -> Result<QueryOutput>
    where
        T: Into<Option<QueryInputs>>,
    {
        self.q_temporal(query, inputs, Some(TemporalBound::AsOf(tx)))
    }

    pub fn q_temporal<T>(
        &self,
        query: &str,
        inputs: T,
        temporal: Option<TemporalBound>,
    ) -> Result<QueryOutput>
    where
        T: Into<Option<QueryInputs>>,
    {
        mentat_transaction::query::q_once_on(
            &self.conn,
            Known::for_schema(&self.schema),
            query,
            inputs,
            temporal,
        )
    }

    /// The SQL a Datalog query compiles to and Turso's plan for it; with
    /// `analyze`, also one timed run with Turso's counters.
    pub fn q_explain<T>(
        &self,
        query: &str,
        inputs: T,
        temporal: Option<TemporalBound>,
        analyze: bool,
    ) -> Result<QueryExplanation>
    where
        T: Into<Option<QueryInputs>>,
    {
        mentat_transaction::query::q_explain_on(
            &self.conn,
            Known::for_schema(&self.schema),
            query,
            inputs,
            temporal,
            analyze,
        )
    }
}

/// Run `f` in one transaction: committed if it returns Ok, rolled back otherwise.
fn in_tx<T>(conn: &TursoConn, f: impl FnOnce(&TursoConn) -> Result<T>) -> Result<T> {
    conn.execute_batch("BEGIN")?;
    match f(conn) {
        Ok(v) => {
            conn.execute_batch("COMMIT")?;
            Ok(v)
        }
        Err(e) => {
            // The original error matters more than a failed rollback.
            let _ = conn.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

/// Create the tables and run the bootstrap transaction.
fn create(conn: &TursoConn) -> Result<()> {
    for s in schema::CREATE {
        conn.execute_batch(s)?;
    }
    let partition_map = mentat_db::bootstrap_partition_map();
    for (part, p) in partition_map.iter() {
        conn.execute(
            "INSERT INTO known_parts (part, start, end, idx, allow_excision) VALUES (?, ?, ?, ?, ?)",
            &[
                SqlValue::Text(part.clone()),
                SqlValue::Integer(p.start),
                SqlValue::Integer(p.end),
                SqlValue::Integer(p.next_entid()),
                SqlValue::Integer(p.allow_excision.into()),
            ],
        )?;
    }
    let bootstrap_schema = mentat_db::bootstrap_schema();
    let storing = TursoStoring { conn, read: None };
    let (_report, _parts, next_schema, _w) = mentat_db::transact(
        &storing,
        partition_map,
        &Schema::default(),
        &bootstrap_schema,
        NullWatcher(),
        mentat_db::bootstrap_entities(),
    )?;
    if next_schema.is_some_and(|s| s != bootstrap_schema) {
        return Err(MentatError::NotYetImplemented(
            "the bootstrap transaction did not produce the bootstrap schema".into(),
        ));
    }
    Ok(())
}

fn read_partition_map(conn: &dyn SqlConn) -> Result<PartitionMap> {
    let rows = conn.query_rows(
        "SELECT part, start, end, idx, allow_excision FROM known_parts",
        &[],
        |r| {
            Ok((
                r.get_text(0)?,
                r.get_i64(1)?,
                r.get_i64(2)?,
                r.get_i64(3)?,
                r.get_i64(4)? != 0,
            ))
        },
    )?;
    let mut parts = PartitionMap::default();
    for (part, start, end, idx, excision) in rows {
        if !(start <= idx && idx <= end) {
            return Err(MentatError::NotYetImplemented(format!(
                "bad known_parts row for {part}: start {start}, end {end}, next entid {idx}"
            )));
        }
        parts.insert(part, Partition::new(start, end, idx, excision));
    }
    Ok(parts)
}

/// The schema, from the `idents` and `schema` tables.
fn read_schema(conn: &dyn SqlConn) -> Result<Schema> {
    let triples = |table: &str| {
        conn.query_rows(
            &format!("SELECT e, a, v, value_type_tag FROM {table}"),
            &[],
            |r| {
                Ok((
                    r.get_i64(0)?,
                    r.get_i64(1)?,
                    decode(r.get_value(2)?, r.get_i64(3)?)?,
                ))
            },
        )
    };
    let mut ident_map = IdentMap::default();
    for (e, a, v) in triples("idents")? {
        match (a, v) {
            (entids::DB_IDENT, TypedValue::Keyword(k)) => {
                ident_map.insert(k.as_ref().clone(), e);
            }
            (a, v) => {
                return Err(MentatError::NotYetImplemented(format!(
                    "bad idents row: [{e} {a} {v:?}]"
                )))
            }
        }
    }
    let attribute_map = mentat_db::db::read_attribute_map_from(triples("schema")?)?;
    Ok(Schema::from_ident_map_and_attribute_map(
        ident_map,
        attribute_map,
    )?)
}
