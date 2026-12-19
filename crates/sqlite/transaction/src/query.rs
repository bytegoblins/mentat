// Copyright 2016-2018 Mozilla
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

#[cfg(feature = "sqlite")]
use rusqlite;
#[cfg(feature = "sqlite")]
use rusqlite::params_from_iter;
#[cfg(feature = "sqlite")]
use rusqlite::types::ToSql;

use std::rc::Rc;

use core_traits::{Binding, Entid, KnownEntid, TypedValue};

use mentat_core::{HasSchema, Schema};

use mentat_query_algebrizer::{
    algebrize_with_inputs, algebrize_with_inputs_and_temporal, parse_find_string, AlgebraicQuery,
    EmptyBecause, FindQuery, TemporalBound,
};

pub use mentat_query_algebrizer::QueryInputs;

pub use edn::query::{Keyword, PlainSymbol, Variable};

use edn::query::{
    Element, FindSpec, Pattern, PatternNonValuePlace, PatternValuePlace, WhereClause,
};

use mentat_query_projector::{ConstantProjector, Projector};

use mentat_query_projector::translate::{query_to_select, ProjectedSelect};

use mentat_sql::{SQLQuery, SqlConn, SqlValue};

#[cfg(feature = "sqlite")]
use mentat_query_projector::RusqliteRows;
use mentat_query_projector::VecRows;

pub use mentat_query_algebrizer::Known;

pub use mentat_query_projector::{
    QueryOutput,  // Includes the columns/find spec.
    QueryResults, // The results themselves.
    RelResult,
};

use public_traits::errors::{MentatError, Result};

pub type QueryExecutionResult = Result<QueryOutput>;
#[cfg(feature = "sqlite")]
pub type PreparedResult<'sqlite> = Result<PreparedQuery<'sqlite>>;

#[cfg(feature = "sqlite")]
pub enum PreparedQuery<'sqlite> {
    Empty {
        find_spec: Rc<FindSpec>,
    },
    Constant {
        select: ConstantProjector,
    },
    Bound {
        statement: rusqlite::Statement<'sqlite>,
        schema: Schema,
        connection: &'sqlite rusqlite::Connection,
        args: Vec<(String, Rc<SqlValue>)>,
        projector: Box<dyn Projector>,
    },
}

#[cfg(feature = "sqlite")]
impl<'sqlite> PreparedQuery<'sqlite> {
    pub fn run<T>(&mut self, _inputs: T) -> QueryExecutionResult
    where
        T: Into<Option<QueryInputs>>,
    {
        match self {
            PreparedQuery::Empty { ref find_spec } => Ok(QueryOutput::empty(find_spec)),
            PreparedQuery::Constant { ref select } => {
                select.project_without_rows().map_err(|e| e.into())
            }
            PreparedQuery::Bound {
                ref mut statement,
                ref schema,
                connection,
                ref args,
                ref projector,
            } => {
                let mut rows = RusqliteRows::new(run_statement(statement, args)?);
                projector
                    .project(schema, &mentat_sql::sqlite(connection), &mut rows)
                    .map_err(|e| e.into())
            }
        }
    }
}

pub trait IntoResult {
    fn into_scalar_result(self) -> Result<Option<Binding>>;
    fn into_coll_result(self) -> Result<Vec<Binding>>;
    fn into_tuple_result(self) -> Result<Option<Vec<Binding>>>;
    fn into_rel_result(self) -> Result<RelResult<Binding>>;
}

impl IntoResult for QueryExecutionResult {
    fn into_scalar_result(self) -> Result<Option<Binding>> {
        self?.into_scalar().map_err(|e| e.into())
    }

    fn into_coll_result(self) -> Result<Vec<Binding>> {
        self?.into_coll().map_err(|e| e.into())
    }

    fn into_tuple_result(self) -> Result<Option<Vec<Binding>>> {
        self?.into_tuple().map_err(|e| e.into())
    }

    fn into_rel_result(self) -> Result<RelResult<Binding>> {
        self?.into_rel().map_err(|e| e.into())
    }
}

/// A struct describing information about how Mentat would execute a query.
pub enum QueryExplanation {
    /// A query known in advance to be empty, and why we believe that.
    KnownEmpty(EmptyBecause),

    /// A query known in advance to return a constant value.
    KnownConstant,

    /// A query that takes actual work to execute.
    ExecutionPlan {
        /// The translated query and any bindings.
        query: SQLQuery,
        /// The output of the engine's `EXPLAIN QUERY PLAN` (SQLite and Turso
        /// both give these four columns).
        steps: Vec<QueryPlanStep>,
        /// With `analyze`: one run of the SQL, timed and counted.
        analysis: Option<QueryAnalysis>,
    },
}

/// One run of a query's SQL, for `explain analyze`. Neither engine times plan
/// steps, so this is the whole statement's wall time (the SQL only: no
/// projection into Mentat values) and the engine's counters. Compare counters
/// such as `rows_read` / `fullscan_step` across plans: unlike time, they don't
/// vary between runs.
#[derive(Debug, Clone)]
pub struct QueryAnalysis {
    pub elapsed: std::time::Duration,
    /// Rows the SQL returned, and the engine's counters (empty if the engine
    /// has none).
    pub stats: mentat_sql::QueryRunStats,
}

/// A single row in the output of SQLite's `EXPLAIN QUERY PLAN`.
/// See https://www.sqlite.org/eqp.html for an explanation of each field.
pub struct QueryPlanStep {
    pub select_id: i32,
    pub order: i32,
    pub from: i32,
    pub detail: String,
}

fn algebrize_query<T>(known: Known, query: FindQuery, inputs: T) -> Result<AlgebraicQuery>
where
    T: Into<Option<QueryInputs>>,
{
    let algebrized = algebrize_with_inputs(known, query, 0, inputs.into().unwrap_or_default())?;
    let unbound = algebrized.unbound_variables();
    // Because we are running once, we can check that all of our `:in` variables are bound at this point.
    // If they aren't, the user has made an error -- perhaps writing the wrong variable in `:in`, or
    // not binding in the `QueryInput`.
    if !unbound.is_empty() {
        bail!(MentatError::UnboundVariables(
            unbound.into_iter().map(|v| v.to_string()).collect()
        ));
    }
    Ok(algebrized)
}

#[cfg(feature = "sqlite")]
fn fetch_values(
    sqlite: &rusqlite::Connection,
    known: Known,
    entity: Entid,
    attribute: Entid,
    only_one: bool,
) -> QueryExecutionResult {
    let v = Variable::from_valid_name("?v");

    // This should never fail.
    // TODO: it should be possible to algebrize with variable entity and attribute,
    // particularly with known type, allowing the use of prepared statements.
    let pattern = Pattern::simple(
        PatternNonValuePlace::Entid(entity),
        PatternNonValuePlace::Entid(attribute),
        PatternValuePlace::Variable(v.clone()),
    )
    .unwrap();

    let element = Element::Variable(v);
    let spec = if only_one {
        FindSpec::FindScalar(element)
    } else {
        FindSpec::FindColl(element)
    };
    let query = FindQuery::simple(spec, vec![WhereClause::Pattern(pattern)]);

    let algebrized = algebrize_query(known, query, None)?;

    run_algebrized_query(known, sqlite, algebrized)
}

fn lookup_attribute(schema: &Schema, attribute: &Keyword) -> Result<KnownEntid> {
    schema
        .get_entid(attribute)
        .ok_or_else(|| MentatError::UnknownAttribute(attribute.name().into()))
}

/// Return a single value for the provided entity and attribute.
/// If the attribute is multi-valued, an arbitrary value is returned.
/// If no value is present for that entity, `None` is returned.
/// If `attribute` isn't an attribute, `None` is returned.
#[allow(clippy::extra_unused_lifetimes)]
#[cfg(feature = "sqlite")]
pub fn lookup_value<'schema, 'cache, E, A>(
    sqlite: &rusqlite::Connection,
    known: Known,
    entity: E,
    attribute: A,
) -> Result<Option<TypedValue>>
where
    E: Into<Entid>,
    A: Into<Entid>,
{
    let entid = entity.into();
    let attrid = attribute.into();

    if known.is_attribute_cached_forward(attrid) {
        Ok(known
            .get_value_for_entid(known.schema, attrid, entid)
            .cloned())
    } else {
        fetch_values(sqlite, known, entid, attrid, true)
            .into_scalar_result()
            // Safe to unwrap: we never retrieve structure.
            .map(|r| r.map(|v| v.into_scalar().unwrap()))
    }
}

#[cfg(feature = "sqlite")]
pub fn lookup_values<E, A>(
    sqlite: &rusqlite::Connection,
    known: Known,
    entity: E,
    attribute: A,
) -> Result<Vec<TypedValue>>
where
    E: Into<Entid>,
    A: Into<Entid>,
{
    let entid = entity.into();
    let attrid = attribute.into();

    if known.is_attribute_cached_forward(attrid) {
        Ok(known
            .get_values_for_entid(known.schema, attrid, entid)
            .cloned()
            .unwrap_or_else(Vec::new))
    } else {
        fetch_values(sqlite, known, entid, attrid, false)
            .into_coll_result()
            // Safe to unwrap: we never retrieve structure.
            .map(|v| v.into_iter().map(|x| x.into_scalar().unwrap()).collect())
    }
}

/// Return a single value for the provided entity and attribute.
/// If the attribute is multi-valued, an arbitrary value is returned.
/// If no value is present for that entity, `None` is returned.
/// If `attribute` doesn't name an attribute, an error is returned.
#[cfg(feature = "sqlite")]
pub fn lookup_value_for_attribute<E>(
    sqlite: &rusqlite::Connection,
    known: Known,
    entity: E,
    attribute: &Keyword,
) -> Result<Option<TypedValue>>
where
    E: Into<Entid>,
{
    let attribute = lookup_attribute(known.schema, attribute)?;
    lookup_value(sqlite, known, entity.into(), attribute)
}

#[cfg(feature = "sqlite")]
pub fn lookup_values_for_attribute<E>(
    sqlite: &rusqlite::Connection,
    known: Known,
    entity: E,
    attribute: &Keyword,
) -> Result<Vec<TypedValue>>
where
    E: Into<Entid>,
{
    let attribute = lookup_attribute(known.schema, attribute)?;
    lookup_values(sqlite, known, entity.into(), attribute)
}

#[cfg(feature = "sqlite")]
fn run_statement<'sqlite, 'stmt, 'bound>(
    statement: &'stmt mut rusqlite::Statement<'sqlite>,
    bindings: &'bound [(String, Rc<SqlValue>)],
) -> Result<rusqlite::Rows<'stmt>> {
    let rows = if bindings.is_empty() {
        statement.query(rusqlite::params![])?
    } else {
        let params: Vec<mentat_sql::Param> = bindings
            .iter()
            .map(|(_, v)| mentat_sql::Param(v.as_ref()))
            .collect();
        statement.query(params_from_iter(params.iter().map(|p| p as &dyn ToSql)))?
    };
    Ok(rows)
}

fn algebrize_query_str<T>(known: Known, query: &str, inputs: T) -> Result<AlgebraicQuery>
where
    T: Into<Option<QueryInputs>>,
{
    let parsed = parse_find_string(query)?;
    algebrize_query(known, parsed, inputs)
}

#[cfg(feature = "sqlite")]
fn run_algebrized_query(
    known: Known,
    sqlite: &rusqlite::Connection,
    algebrized: AlgebraicQuery,
) -> QueryExecutionResult {
    assert!(
        algebrized.unbound_variables().is_empty(),
        "Unbound variables should be checked by now"
    );
    if algebrized.is_known_empty() {
        // We don't need to do any SQL work at all.
        return Ok(QueryOutput::empty(&algebrized.find_spec));
    }

    let select = query_to_select(known.schema, algebrized)?;
    match select {
        ProjectedSelect::Constant(constant) => {
            constant.project_without_rows().map_err(|e| e.into())
        }
        ProjectedSelect::Query { query, projector } => {
            let SQLQuery { sql, args } = query.to_sql_query()?;

            let mut statement = sqlite.prepare(sql.as_str())?;
            let mut rows = RusqliteRows::new(run_statement(&mut statement, &args)?);

            projector
                .project(known.schema, &mentat_sql::sqlite(sqlite), &mut rows)
                .map_err(|e| e.into())
        }
    }
}

/// `run_algebrized_query` for any engine behind the storage seam: the SQL is
/// built for `conn.dialect()`, run with named parameters, and the rows are
/// projected exactly as on SQLite.
pub fn run_algebrized_query_on(
    known: Known,
    conn: &dyn SqlConn,
    algebrized: AlgebraicQuery,
) -> QueryExecutionResult {
    if !algebrized.unbound_variables().is_empty() {
        bail!(MentatError::UnboundVariables(
            algebrized
                .unbound_variables()
                .into_iter()
                .map(|v| v.to_string())
                .collect()
        ));
    }
    if algebrized.is_known_empty() {
        return Ok(QueryOutput::empty(&algebrized.find_spec));
    }
    match query_to_select(known.schema, algebrized)? {
        ProjectedSelect::Constant(constant) => {
            constant.project_without_rows().map_err(|e| e.into())
        }
        ProjectedSelect::Query { query, projector } => {
            let SQLQuery { sql, args } = query.to_sql_query_for(conn.dialect())?;
            let params: Vec<(&str, SqlValue)> = args
                .iter()
                .map(|(name, v)| (name.as_str(), v.as_ref().clone()))
                .collect();
            let mut rows: Vec<Vec<SqlValue>> = Vec::new();
            conn.query_named(&sql, &params, &mut |row| {
                let n = row.column_count();
                let mut vals = Vec::with_capacity(n);
                for i in 0..n {
                    vals.push(row.get_value(i)?);
                }
                rows.push(vals);
                Ok(())
            })?;
            projector
                .project(known.schema, conn, &mut VecRows::new(rows))
                .map_err(|e| e.into())
        }
    }
}

/// `q_once` for any engine behind the storage seam, with an optional
/// historical basis (`as-of` / `since`).
pub fn q_once_on<T>(
    conn: &dyn SqlConn,
    known: Known,
    query: &str,
    inputs: T,
    temporal: Option<TemporalBound>,
) -> QueryExecutionResult
where
    T: Into<Option<QueryInputs>>,
{
    let parsed = parse_find_string(query)?;
    let algebrized = algebrize_with_inputs_and_temporal(
        known,
        parsed,
        0,
        inputs.into().unwrap_or_default(),
        temporal,
    )?;
    run_algebrized_query_on(known, conn, algebrized)
}

/// Take an EDN query string, a reference to an open SQLite connection, a Mentat schema, and an
/// optional collection of input bindings (which should be keyed by `"?varname"`), and execute the
/// query immediately, blocking the current thread.
/// Returns a structure that corresponds to the kind of input query, populated with `TypedValue`
/// instances.
/// The caller is responsible for ensuring that the SQLite connection has an open transaction if
/// isolation is required.
#[cfg(feature = "sqlite")]
pub fn q_once<T>(
    sqlite: &rusqlite::Connection,
    known: Known,
    query: &str,
    inputs: T,
) -> QueryExecutionResult
where
    T: Into<Option<QueryInputs>>,
{
    let algebrized = algebrize_query_str(known, query, inputs)?;
    run_algebrized_query(known, sqlite, algebrized)
}

/// `q_once`, also returning the attributes the query filtered by value
/// (`ConjoiningClauses::value_filtered_attributes`), for index advice.
#[cfg(feature = "sqlite")]
pub fn q_once_value_filtered<T>(
    sqlite: &rusqlite::Connection,
    known: Known,
    query: &str,
    inputs: T,
) -> Result<(QueryOutput, std::collections::BTreeSet<Entid>)>
where
    T: Into<Option<QueryInputs>>,
{
    let mut algebrized = algebrize_query_str(known, query, inputs)?;
    let attrs = std::mem::take(&mut algebrized.cc.value_filtered_attributes);
    Ok((run_algebrized_query(known, sqlite, algebrized)?, attrs))
}

/// Like `q_once`, but runs the query against a historical basis: `as-of T`
/// reconstructs the state at transaction `T`, `since T` sees the current
/// datoms transacted after `T`. This is the SQLite engine's historical-`q`
/// entry point.
#[cfg(feature = "sqlite")]
pub fn q_once_temporal<T>(
    sqlite: &rusqlite::Connection,
    known: Known,
    query: &str,
    inputs: T,
    temporal: TemporalBound,
) -> QueryExecutionResult
where
    T: Into<Option<QueryInputs>>,
{
    let parsed = parse_find_string(query)?;
    let algebrized = algebrize_with_inputs_and_temporal(
        known,
        parsed,
        0,
        inputs.into().unwrap_or_default(),
        Some(temporal),
    )?;
    let unbound = algebrized.unbound_variables();
    if !unbound.is_empty() {
        bail!(MentatError::UnboundVariables(
            unbound.into_iter().map(|v| v.to_string()).collect()
        ));
    }
    run_algebrized_query(known, sqlite, algebrized)
}

/// Just like `q_once`, but doesn't use any cached values.
#[cfg(feature = "sqlite")]
pub fn q_uncached<T>(
    sqlite: &rusqlite::Connection,
    schema: &Schema,
    query: &str,
    inputs: T,
) -> QueryExecutionResult
where
    T: Into<Option<QueryInputs>>,
{
    let known = Known::for_schema(schema);
    let algebrized = algebrize_query_str(known, query, inputs)?;

    run_algebrized_query(known, sqlite, algebrized)
}

#[cfg(feature = "sqlite")]
pub fn q_prepare<'sqlite, 'schema, 'cache, 'query, T>(
    sqlite: &'sqlite rusqlite::Connection,
    known: Known<'schema, 'cache>,
    query: &'query str,
    inputs: T,
) -> PreparedResult<'sqlite>
where
    T: Into<Option<QueryInputs>>,
{
    let algebrized = algebrize_query_str(known, query, inputs)?;

    let unbound = algebrized.unbound_variables();
    if !unbound.is_empty() {
        // TODO: Allow binding variables at execution time, not just
        // preparation time.
        bail!(MentatError::UnboundVariables(
            unbound.into_iter().map(|v| v.to_string()).collect()
        ));
    }

    if algebrized.is_known_empty() {
        // We don't need to do any SQL work at all.
        return Ok(PreparedQuery::Empty {
            find_spec: algebrized.find_spec,
        });
    }

    let select = query_to_select(known.schema, algebrized)?;
    match select {
        ProjectedSelect::Constant(constant) => Ok(PreparedQuery::Constant { select: constant }),
        ProjectedSelect::Query { query, projector } => {
            let SQLQuery { sql, args } = query.to_sql_query()?;
            let statement = sqlite.prepare(sql.as_str())?;

            Ok(PreparedQuery::Bound {
                statement,
                schema: known.schema.clone(),
                connection: sqlite,
                args,
                projector,
            })
        }
    }
}

#[cfg(feature = "sqlite")]
pub fn q_explain<T>(
    sqlite: &rusqlite::Connection,
    known: Known,
    query: &str,
    inputs: T,
) -> Result<QueryExplanation>
where
    T: Into<Option<QueryInputs>>,
{
    q_explain_temporal(sqlite, known, query, inputs, None)
}

/// `q_explain` for a query run against a historical basis (`as-of`/`since`).
#[cfg(feature = "sqlite")]
pub fn q_explain_temporal<T>(
    sqlite: &rusqlite::Connection,
    known: Known,
    query: &str,
    inputs: T,
    temporal: Option<TemporalBound>,
) -> Result<QueryExplanation>
where
    T: Into<Option<QueryInputs>>,
{
    q_explain_on(
        &mentat_sql::sqlite(sqlite),
        known,
        query,
        inputs,
        temporal,
        false,
    )
}

/// Explain a query on any engine behind the storage seam: the SQL Mentat
/// generates for it, with its arguments, and the engine's `EXPLAIN QUERY
/// PLAN`. With `analyze`, also run the SQL once and report its wall time and
/// the engine's counters ([`QueryAnalysis`]).
pub fn q_explain_on<T>(
    conn: &dyn SqlConn,
    known: Known,
    query: &str,
    inputs: T,
    temporal: Option<TemporalBound>,
    analyze: bool,
) -> Result<QueryExplanation>
where
    T: Into<Option<QueryInputs>>,
{
    let parsed = parse_find_string(query)?;
    let algebrized = algebrize_with_inputs_and_temporal(
        known,
        parsed,
        0,
        inputs.into().unwrap_or_default(),
        temporal,
    )?;
    if algebrized.is_known_empty() {
        return Ok(QueryExplanation::KnownEmpty(
            algebrized.cc.empty_because.unwrap(),
        ));
    }
    match query_to_select(known.schema, algebrized)? {
        ProjectedSelect::Constant(_constant) => Ok(QueryExplanation::KnownConstant),
        ProjectedSelect::Query {
            query,
            projector: _projector,
        } => {
            let query = query.to_sql_query_for(conn.dialect())?;
            let params: Vec<(&str, SqlValue)> = query
                .args
                .iter()
                .map(|(name, v)| (name.as_str(), v.as_ref().clone()))
                .collect();

            let mut steps = Vec::new();
            conn.query_named(
                &format!("EXPLAIN QUERY PLAN {}", query.sql),
                &params,
                &mut |row| {
                    steps.push(QueryPlanStep {
                        select_id: row.get_i64(0)? as i32,
                        order: row.get_i64(1)? as i32,
                        from: row.get_i64(2)? as i32,
                        detail: row.get_text(3)?,
                    });
                    Ok(())
                },
            )?;

            let analysis = if analyze {
                let start = std::time::Instant::now();
                let stats = match conn.query_named_stats(&query.sql, &params)? {
                    Some(stats) => stats,
                    None => {
                        let mut rows = 0u64;
                        conn.query_named(&query.sql, &params, &mut |_| {
                            rows += 1;
                            Ok(())
                        })?;
                        mentat_sql::QueryRunStats {
                            rows,
                            counters: vec![],
                        }
                    }
                };
                Some(QueryAnalysis {
                    elapsed: start.elapsed(),
                    stats,
                })
            } else {
                None
            };

            Ok(QueryExplanation::ExecutionPlan {
                query,
                steps,
                analysis,
            })
        }
    }
}
