//! `MentatStoring` on Turso: the SQLite store's transaction-application SQL
//! (`mentat_db::db`, `impl MentatStoring for rusqlite::Connection`), run
//! through `SqlConn` instead of rusqlite. Differences from the SQLite store:
//!
//! - Fulltext attributes are refused (no FTS4 on Turso yet; `schema.rs`).
//! - `DELETE ... WHERE rowid IN (SELECT ...)` instead of a CTE named in `IN`.
//! - In the browser the staging tables are ordinary tables (see
//!   [`TEMP_TABLES`]).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use core_traits::{attribute, AttributeBitFlags, Entid, TypedValue};
use db_traits::errors::{DbErrorKind, Result};
use mentat_core::Schema;
use mentat_db::db::TypedSQLValue;
use mentat_db::entids;
use mentat_db::types::{AVMap, AVPair};
use mentat_db::{
    AttributeAlteration, MentatStoring, MetadataReport, PartitionMap, ReducedEntity,
    SchemaBuilding, SearchType,
};
use sql_traits::conn::{SqlConn, SqlConnExt, SqlError, SqlRow, SqlValue};

use super::schema;

/// Whether the per-transaction staging tables are `temp.` tables. Not in the
/// browser: at 0.9.0-pre.9 Turso opens the temp database on its own
/// `MemoryIO`, whose std clock panics on wasm32-unknown-unknown. There the
/// store is in memory anyway, so ordinary tables cost nothing more.
pub const TEMP_TABLES: bool = !cfg!(all(target_arch = "wasm32", target_os = "unknown"));

/// The store's tables on one Turso connection.
pub struct TursoStoring<'c> {
    pub conn: &'c dyn SqlConn,
    /// The partition map as read when the transaction began: only the
    /// partitions that moved are written back.
    pub read: Option<PartitionMap>,
}

/// `sql` with its staging tables where [`TEMP_TABLES`] puts them.
fn staging(sql: &str) -> Cow<'_, str> {
    if TEMP_TABLES {
        Cow::Borrowed(sql)
    } else {
        Cow::Owned(sql.replace("temp.", ""))
    }
}

/// Rows that change the store, as the SQLite store selects them from
/// `search_results`.
const ASSERTED: &str = "added0 IS 1 AND ((rid IS NULL) OR (v0 IS NOT v))";
const RETRACTED: &str = "rid IS NOT NULL AND ((added0 IS 0) OR \
     (added0 IS 1 AND search_type IS ':db.cardinality/one' AND v0 IS NOT v))";

fn values(per: usize, count: usize) -> String {
    let tuple = format!("({})", vec!["?"; per].join(", "));
    vec![tuple; count].join(", ")
}

fn decode(v: SqlValue, tag: i64) -> std::result::Result<TypedValue, SqlError> {
    TypedValue::from_sql(v, tag as i32).map_err(|e| SqlError::new(e.to_string()))
}

fn quad(row: &dyn SqlRow) -> std::result::Result<(Entid, Entid, TypedValue, bool), SqlError> {
    let v = decode(row.get_value(2)?, row.get_i64(3)?)?;
    Ok((row.get_i64(0)?, row.get_i64(1)?, v, row.get_i64(4)? != 0))
}

impl TursoStoring<'_> {
    /// Run a statement; a failure reports `kind` with Turso's message.
    fn exec(&self, sql: &str, params: &[SqlValue], kind: DbErrorKind) -> Result<()> {
        self.conn.execute(&staging(sql), params).map_err(|e| {
            db_traits::errors::DbError::from(DbErrorKind::RusqliteError(format!("{kind}: {e}")))
        })?;
        Ok(())
    }

    fn insert_searches(&self, entities: &[ReducedEntity], search_type: SearchType) -> Result<()> {
        let per = 6;
        let table = if search_type == SearchType::Exact {
            "temp.exact_searches"
        } else {
            "temp.inexact_searches"
        };
        for chunk in entities.chunks((self.conn.max_variables() / per).max(1)) {
            let mut params = Vec::with_capacity(chunk.len() * per);
            for &(e, a, attribute, ref typed_value, added) in chunk {
                let (v, tag) = typed_value.to_sql();
                params.extend([
                    SqlValue::Integer(e),
                    SqlValue::Integer(a),
                    v,
                    SqlValue::Integer(tag.into()),
                    SqlValue::Integer(added.into()),
                    SqlValue::Integer(attribute.flags().into()),
                ]);
            }
            let sql = format!(
                "INSERT INTO {table} (e0, a0, v0, value_type_tag0, added0, flags0) VALUES {}",
                values(per, chunk.len())
            );
            self.exec(
                &sql,
                &params,
                DbErrorKind::NonFtsInsertionIntoTempSearchTableFailed,
            )?;
        }
        Ok(())
    }

    /// Pair each search with the matching datom(s): by exact [e a v] for
    /// cardinality many, by [e a] for cardinality one.
    fn search(&self) -> Result<()> {
        let s = "
          INSERT INTO temp.search_results
          SELECT t.e0, t.a0, t.v0, t.value_type_tag0, t.added0, t.flags0, ':db.cardinality/many', d.rowid, d.v
          FROM temp.exact_searches AS t
          LEFT JOIN datoms AS d
          ON t.e0 = d.e AND t.a0 = d.a AND t.value_type_tag0 = d.value_type_tag AND t.v0 = d.v

          UNION ALL

          SELECT t.e0, t.a0, t.v0, t.value_type_tag0, t.added0, t.flags0, ':db.cardinality/one', d.rowid, d.v
          FROM temp.inexact_searches AS t
          LEFT JOIN datoms AS d
          ON t.e0 = d.e AND t.a0 = d.a";
        self.exec(s, &[], DbErrorKind::CouldNotSearch)
    }

    /// Write the transaction to the log.
    fn insert_transaction(&self, tx: Entid) -> Result<()> {
        let s = format!(
            "INSERT INTO timelined_transactions (e, a, v, tx, added, value_type_tag)
             SELECT e0, a0, v0, ?, 1, value_type_tag0 FROM temp.search_results WHERE {ASSERTED}"
        );
        self.exec(
            &s,
            &[SqlValue::Integer(tx)],
            DbErrorKind::TxInsertFailedToAddMissingDatoms,
        )?;
        let s = format!(
            "INSERT INTO timelined_transactions (e, a, v, tx, added, value_type_tag)
             SELECT DISTINCT e0, a0, v, ?, 0, value_type_tag0 FROM temp.search_results WHERE {RETRACTED}"
        );
        self.exec(
            &s,
            &[SqlValue::Integer(tx)],
            DbErrorKind::TxInsertFailedToRetractDatoms,
        )
    }

    /// Apply the transaction to `datoms`.
    fn update_datoms(&self, tx: Entid) -> Result<()> {
        let s = format!(
            "DELETE FROM datoms WHERE rowid IN (SELECT rid FROM temp.search_results WHERE {RETRACTED})"
        );
        self.exec(&s, &[], DbErrorKind::DatomsUpdateFailedToRetract)?;
        let s = format!(
            "INSERT INTO datoms (e, a, v, tx, value_type_tag, index_avet, index_vaet, index_fulltext, unique_value)
             SELECT e0, a0, v0, ?, value_type_tag0,
                    flags0 & {} IS NOT 0, flags0 & {} IS NOT 0, flags0 & {} IS NOT 0, flags0 & {} IS NOT 0
             FROM temp.search_results WHERE {ASSERTED}",
            AttributeBitFlags::IndexAVET as u8,
            AttributeBitFlags::IndexVAET as u8,
            AttributeBitFlags::IndexFulltext as u8,
            AttributeBitFlags::UniqueValue as u8,
        );
        self.exec(
            &s,
            &[SqlValue::Integer(tx)],
            DbErrorKind::DatomsUpdateFailedToAdd,
        )
    }
}

impl MentatStoring for TursoStoring<'_> {
    fn resolve_avs<'a>(&self, avs: &'a [&'a AVPair]) -> Result<AVMap<'a>> {
        let per = 4;
        let initial_search_id = 2000i64;
        // Resolve each distinct (a, v) once; AVMap keys compare by value.
        let mut seen: HashSet<&AVPair> = HashSet::with_capacity(avs.len());
        let avs: Vec<&'a AVPair> = avs.iter().copied().filter(|av| seen.insert(av)).collect();
        let mut m: AVMap<'a> = HashMap::new();
        let chunk_len = (self.conn.max_variables() / per).max(1);
        for (chunk_no, chunk) in avs.chunks(chunk_len).enumerate() {
            let mut params = Vec::with_capacity(chunk.len() * per);
            for (i, &&(a, ref v)) in chunk.iter().enumerate() {
                let (value, tag) = v.to_sql();
                params.extend([
                    SqlValue::Integer(initial_search_id + (chunk_no * chunk_len + i) as i64),
                    SqlValue::Integer(a),
                    value,
                    SqlValue::Integer(tag.into()),
                ]);
            }
            // No fulltext arm: fulltext attributes are refused on Turso.
            // INDEXED BY: joined to a VALUES list, Turso's planner (0.9.0-pre.9)
            // passes over the partial AVET index and seeks AEVT on `a` alone,
            // walking every datom of the attribute per search. That made bulk
            // loads with lookup refs quadratic (93% of a 28 s load).
            let sql = format!(
                "WITH t(search_id, a, v, value_type_tag) AS (VALUES {}) \
                 SELECT t.search_id, d.e FROM t CROSS JOIN datoms AS d INDEXED BY idx_datoms_avet \
                 WHERE d.index_avet IS NOT 0 AND d.index_fulltext IS 0 \
                   AND d.a = t.a AND d.value_type_tag = t.value_type_tag AND d.v = t.v",
                values(per, chunk.len())
            );
            let rows = self
                .conn
                .query_rows(&sql, &params, |r| Ok((r.get_i64(0)?, r.get_i64(1)?)))?;
            for (search_id, e) in rows {
                m.insert(avs[(search_id - initial_search_id) as usize], e);
            }
        }
        Ok(m)
    }

    fn begin_tx_application(&self) -> Result<()> {
        for s in schema::BEGIN_TX {
            self.exec(s, &[], DbErrorKind::FailedToCreateTempTables)?;
        }
        Ok(())
    }

    fn insert_non_fts_searches(
        &self,
        entities: &[ReducedEntity],
        search_type: SearchType,
    ) -> Result<()> {
        self.insert_searches(entities, search_type)
    }

    fn insert_fts_searches(
        &self,
        entities: &[ReducedEntity],
        _search_type: SearchType,
    ) -> Result<()> {
        if entities.is_empty() {
            return Ok(());
        }
        Err(DbErrorKind::NotYetImplemented(
            "fulltext attributes are not supported on Turso yet".into(),
        )
        .into())
    }

    fn materialize_mentat_transaction(&self, tx_id: Entid) -> Result<()> {
        self.search()?;
        self.update_datoms(tx_id)
    }

    fn commit_mentat_transaction(&self, tx_id: Entid) -> Result<()> {
        self.insert_transaction(tx_id)
    }

    fn resolved_metadata_assertions(&self) -> Result<Vec<(Entid, Entid, TypedValue, bool)>> {
        let list = entids::METADATA_SQL_LIST.as_str();
        let s = format!(
            "SELECT e, a, v, value_type_tag, added FROM (
                SELECT e0 AS e, a0 AS a, v0 AS v, value_type_tag0 AS value_type_tag, 1 AS added
                FROM temp.search_results WHERE a0 IN {list} AND {ASSERTED}
              UNION
                SELECT e0 AS e, a0 AS a, v, value_type_tag0 AS value_type_tag, 0 AS added
                FROM temp.search_results WHERE a0 IN {list} AND {RETRACTED}
             ) ORDER BY e, a, value_type_tag, added"
        );
        Ok(self.conn.query_rows(&staging(&s), &[], quad)?)
    }

    fn write_partition_map(&self, partition_map: &PartitionMap) -> Result<()> {
        for (part, partition) in partition_map.iter() {
            let before = self.read.as_ref().and_then(|m| m.get(part));
            if before.is_some_and(|p| p.next_entid() == partition.next_entid()) {
                continue;
            }
            self.conn.execute(
                "UPDATE known_parts SET idx = ? WHERE part = ?",
                &[
                    SqlValue::Integer(partition.next_entid()),
                    SqlValue::Text(part.clone()),
                ],
            )?;
        }
        Ok(())
    }

    fn committed_metadata_assertions(
        &self,
        tx_id: Entid,
    ) -> Result<Vec<(Entid, Entid, TypedValue, bool)>> {
        let s = format!(
            "SELECT e, a, v, value_type_tag, added FROM transactions \
             WHERE tx = ? AND a IN {} ORDER BY e, a, value_type_tag, added",
            entids::METADATA_SQL_LIST.as_str()
        );
        Ok(self
            .conn
            .query_rows(&s, &[SqlValue::Integer(tx_id)], quad)?)
    }

    fn update_metadata(
        &self,
        _old_schema: &Schema,
        new_schema: &Schema,
        report: &MetadataReport,
    ) -> Result<()> {
        if !report.idents_altered.is_empty() {
            self.conn.execute("DELETE FROM idents", &[])?;
            self.conn.execute(
                &format!(
                    "INSERT INTO idents SELECT e, a, v, value_type_tag FROM datoms WHERE a IN {}",
                    entids::IDENTS_SQL_LIST.as_str()
                ),
                &[],
            )?;
        }
        if !report.attributes_installed.is_empty()
            || !report.attributes_altered.is_empty()
            || !report.idents_altered.is_empty()
        {
            self.conn.execute("DELETE FROM schema", &[])?;
            self.conn.execute(
                &format!(
                    "INSERT INTO schema SELECT d.e, d.a, d.v, d.value_type_tag FROM datoms AS d \
                     WHERE d.a IN {} AND d.e IN (SELECT e FROM datoms WHERE a = {})",
                    entids::SCHEMA_SQL_LIST.as_str(),
                    entids::DB_VALUE_TYPE,
                ),
                &[],
            )?;
        }
        for (&entid, alterations) in &report.attributes_altered {
            let attribute = new_schema.require_attribute_for_entid(entid)?;
            for alteration in alterations {
                match alteration {
                    AttributeAlteration::Index => {
                        self.conn.execute(
                            "UPDATE datoms SET index_avet = ? WHERE a = ?",
                            &[
                                SqlValue::Integer(attribute.index.into()),
                                SqlValue::Integer(entid),
                            ],
                        )?;
                    }
                    AttributeAlteration::Unique => {
                        // Checked first for a clear error; the partial unique
                        // index would also refuse the UPDATE.
                        if attribute.unique.is_some() {
                            let dup: Option<i64> = self.conn.query_opt(
                                "SELECT 1 FROM datoms WHERE a = ? GROUP BY value_type_tag, v HAVING count(*) > 1 LIMIT 1",
                                &[SqlValue::Integer(entid)],
                                |r| r.get_i64(0),
                            )?;
                            if dup.is_some() {
                                let what = match attribute.unique {
                                    Some(attribute::Unique::Value) => ":db.unique/value",
                                    _ => ":db.unique/identity",
                                };
                                return Err(DbErrorKind::SchemaAlterationFailed(format!(
                                    "Cannot alter schema attribute {entid} to be {what}"
                                ))
                                .into());
                            }
                        }
                        self.conn.execute(
                            "UPDATE datoms SET unique_value = ? WHERE a = ?",
                            &[
                                SqlValue::Integer(attribute.unique.is_some().into()),
                                SqlValue::Integer(entid),
                            ],
                        )?;
                    }
                    AttributeAlteration::Cardinality => {
                        if !attribute.multival {
                            let conflict: Option<i64> = self.conn.query_opt(
                                "SELECT 1 FROM datoms AS l, datoms AS r \
                                 WHERE l.a = ? AND l.a = r.a AND l.e = r.e AND l.v <> r.v LIMIT 1",
                                &[SqlValue::Integer(entid)],
                                |r| r.get_i64(0),
                            )?;
                            if conflict.is_some() {
                                return Err(DbErrorKind::SchemaAlterationFailed(format!(
                                    "Cannot alter schema attribute {entid} to be :db.cardinality/one"
                                ))
                                .into());
                            }
                        }
                    }
                    AttributeAlteration::NoHistory | AttributeAlteration::IsComponent => {}
                }
            }
        }
        Ok(())
    }

    fn current_values(&self, e: Entid, a: Entid) -> Result<Vec<TypedValue>> {
        Ok(self.conn.query_rows(
            "SELECT v, value_type_tag FROM datoms WHERE e = ? AND a = ?",
            &[SqlValue::Integer(e), SqlValue::Integer(a)],
            |r| decode(r.get_value(0)?, r.get_i64(1)?),
        )?)
    }

    fn entity_datoms(&self, e: Entid) -> Result<Vec<(Entid, TypedValue)>> {
        Ok(self.conn.query_rows(
            "SELECT a, v, value_type_tag FROM datoms WHERE e = ?",
            &[SqlValue::Integer(e)],
            |r| Ok((r.get_i64(0)?, decode(r.get_value(1)?, r.get_i64(2)?)?)),
        )?)
    }

    fn referrers(&self, e: Entid) -> Result<Vec<(Entid, Entid)>> {
        Ok(self.conn.query_rows(
            "SELECT e, a FROM datoms WHERE value_type_tag = 0 AND v = ?",
            &[SqlValue::Integer(e)],
            |r| Ok((r.get_i64(0)?, r.get_i64(1)?)),
        )?)
    }

    fn transaction_datom_counts(&self, _tx_id: Entid) -> Result<Option<(usize, usize)>> {
        // The conditions `insert_transaction` writes the log with.
        let s = format!(
            "SELECT
              (SELECT count(*) FROM temp.search_results WHERE a0 <> {tx_instant} AND {ASSERTED}),
              (SELECT count(*) FROM (SELECT DISTINCT e0, a0, v FROM temp.search_results
                                     WHERE a0 <> {tx_instant} AND {RETRACTED}))",
            tx_instant = entids::DB_TX_INSTANT
        );
        let rows = self
            .conn
            .query_rows(&staging(&s), &[], |r| Ok((r.get_i64(0)?, r.get_i64(1)?)))?;
        let (a, r) = rows.first().copied().unwrap_or((0, 0));
        Ok(Some((a as usize, r as usize)))
    }

    fn unmatched_retractions(&self) -> Result<Vec<(Entid, Entid, TypedValue)>> {
        Ok(self.conn.query_rows(
            &staging(
                "SELECT e0, a0, v0, value_type_tag0 FROM temp.search_results \
                 WHERE added0 IS 0 AND rid IS NULL",
            ),
            &[],
            |r| {
                Ok((
                    r.get_i64(0)?,
                    r.get_i64(1)?,
                    decode(r.get_value(2)?, r.get_i64(3)?)?,
                ))
            },
        )?)
    }
}
