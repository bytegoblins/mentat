//! A mentat store's tables on Turso: the SQLite store's version-3 schema
//! (`mentat_db::db`, `V1_STATEMENTS` and later), minus what Turso lacks.
//!
//! - No FTS4 virtual table and no `INSTEAD OF` triggers: `fulltext_values` is
//!   a plain table so the engine's fulltext views still compile. Fulltext
//!   attributes are refused when transacted (`storing.rs`) until Turso's own
//!   `USING fts` index is wired in (TODO.md §3.6).
//! - No `parts` view (only the SQLite store's upgrade path reads it).
//! - No `mentat_managed_indexes` (the adaptive index advisor is SQLite-only).

/// Statements that create an empty store, in order.
pub const CREATE: &[&str] = &[
    "CREATE TABLE datoms (e INTEGER NOT NULL, a SMALLINT NOT NULL, v BLOB NOT NULL, tx INTEGER NOT NULL,
        value_type_tag SMALLINT NOT NULL,
        index_avet TINYINT NOT NULL DEFAULT 0, index_vaet TINYINT NOT NULL DEFAULT 0,
        index_fulltext TINYINT NOT NULL DEFAULT 0, unique_value TINYINT NOT NULL DEFAULT 0)",
    "CREATE UNIQUE INDEX idx_datoms_eavt ON datoms (e, a, value_type_tag, v)",
    "CREATE UNIQUE INDEX idx_datoms_aevt ON datoms (a, e, value_type_tag, v)",
    "CREATE UNIQUE INDEX idx_datoms_avet ON datoms (a, value_type_tag, v, e) WHERE index_avet IS NOT 0",
    "CREATE UNIQUE INDEX idx_datoms_vaet ON datoms (v, a, e) WHERE index_vaet IS NOT 0",
    "CREATE INDEX idx_datoms_fulltext ON datoms (value_type_tag, v, a, e) WHERE index_fulltext IS NOT 0",
    "CREATE UNIQUE INDEX idx_datoms_unique_value ON datoms (a, value_type_tag, v) WHERE unique_value IS NOT 0",
    "CREATE TABLE timelined_transactions (e INTEGER NOT NULL, a SMALLINT NOT NULL, v BLOB NOT NULL,
        tx INTEGER NOT NULL, added TINYINT NOT NULL DEFAULT 1, value_type_tag SMALLINT NOT NULL,
        timeline TINYINT NOT NULL DEFAULT 0)",
    "CREATE INDEX idx_timelined_transactions_timeline ON timelined_transactions (timeline)",
    "CREATE VIEW transactions AS SELECT e, a, v, value_type_tag, tx, added FROM timelined_transactions WHERE timeline IS 0",
    "CREATE TABLE fulltext_values (rowid INTEGER PRIMARY KEY, text TEXT NOT NULL UNIQUE, searchid INT)",
    "CREATE VIEW fulltext_datoms AS
        SELECT e, a, fulltext_values.text AS v, tx, value_type_tag, index_avet, index_vaet, index_fulltext, unique_value
        FROM datoms, fulltext_values
        WHERE datoms.index_fulltext IS NOT 0 AND datoms.v = fulltext_values.rowid",
    "CREATE VIEW all_datoms AS
        SELECT e, a, v, tx, value_type_tag, index_avet, index_vaet, index_fulltext, unique_value
        FROM datoms WHERE index_fulltext IS 0
        UNION ALL
        SELECT e, a, v, tx, value_type_tag, index_avet, index_vaet, index_fulltext, unique_value
        FROM fulltext_datoms",
    "CREATE TABLE idents (e INTEGER NOT NULL, a SMALLINT NOT NULL, v BLOB NOT NULL, value_type_tag SMALLINT NOT NULL)",
    "CREATE INDEX idx_idents_unique ON idents (e, a, v, value_type_tag)",
    "CREATE TABLE schema (e INTEGER NOT NULL, a SMALLINT NOT NULL, v BLOB NOT NULL, value_type_tag SMALLINT NOT NULL)",
    "CREATE INDEX idx_schema_unique ON schema (e, a, v, value_type_tag)",
    "CREATE TABLE known_parts (part TEXT NOT NULL PRIMARY KEY, start INTEGER NOT NULL, end INTEGER NOT NULL,
        allow_excision SMALLINT NOT NULL, idx INTEGER NOT NULL)",
];

/// The per-transaction scratch tables, recreated by every transaction (the
/// SQLite store's `begin_tx_application`). `flags0` packs
/// `AttributeBitFlags`; the unique indexes catch a transactor bug that would
/// stage one datom twice.
pub const BEGIN_TX: &[&str] = &[
    "DROP TABLE IF EXISTS temp.exact_searches",
    "CREATE TABLE temp.exact_searches (e0 INTEGER NOT NULL, a0 SMALLINT NOT NULL, v0 BLOB NOT NULL,
        value_type_tag0 SMALLINT NOT NULL, added0 TINYINT NOT NULL, flags0 TINYINT NOT NULL)",
    "DROP TABLE IF EXISTS temp.inexact_searches",
    "CREATE TABLE temp.inexact_searches (e0 INTEGER NOT NULL, a0 SMALLINT NOT NULL, v0 BLOB NOT NULL,
        value_type_tag0 SMALLINT NOT NULL, added0 TINYINT NOT NULL, flags0 TINYINT NOT NULL)",
    "CREATE UNIQUE INDEX IF NOT EXISTS temp.inexact_searches_unique ON inexact_searches (e0, a0) WHERE added0 = 1",
    "DROP TABLE IF EXISTS temp.search_results",
    "CREATE TABLE temp.search_results (e0 INTEGER NOT NULL, a0 SMALLINT NOT NULL, v0 BLOB NOT NULL,
        value_type_tag0 SMALLINT NOT NULL, added0 TINYINT NOT NULL, flags0 TINYINT NOT NULL,
        search_type TEXT NOT NULL, rid INTEGER, v BLOB)",
    "CREATE UNIQUE INDEX IF NOT EXISTS temp.search_results_unique ON search_results (e0, a0, v0, value_type_tag0)",
];
