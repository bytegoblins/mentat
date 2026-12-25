# Mentat query planner: Datalog → Turso VDBE bytecode

Status: plan, 2026-12-11. Implements TODO.md §3.8a (decision: mentat plans
its own queries and emits Turso bytecode; the SQL path stays alongside it,
chosen per query, until the planner is good enough). Spike results:
`crates/turso-conn/src/vdbe.rs`, `crates/turso-conn/tests/it/vdbe.rs`.

## 1. Goals and non-goals

Goals, in order:
1. **Correctness parity.** Any query the planner accepts returns exactly
   what the SQL path returns. Unsupported queries fall back to SQL, per
   query, with a recorded reason.
2. **Coverage.** The share of queries that run on bytecode grows milestone
   by milestone; each milestone is gated on a coverage number.
3. **Planning that knows Datalog over EAV.** Once parity holds, use what a
   generic SQL planner cannot know: per-attribute statistics, cardinality
   one/many, uniqueness, refs. Later: semi-naive recursion and worst-case
   optimal joins.

Non-goals (these stay on SQL; §9):
- Writes (the transactor).
- Fulltext and vector clauses: Turso's index methods are reachable only
  through its own planner's query shapes.
- Pull's follow-up queries: `query-pull` issues them through `SqlConn`.
- Other backends: the planner is Turso-only.

## 2. Where the planner sits

Decided 2026-12-11: the planner lowers **straight from the algebrizer's
output** (`AlgebraicQuery`, whose `cc: ConjoiningClauses` holds the
patterns), not from the projector's `SelectQuery`. The SQL path still runs
alongside it:

```
EDN ─► parse ─► algebrizer ─► AlgebraicQuery { cc, find_spec, order, limit, offset }
                                   │
           ┌───────────────────────┼──────────────────────────────┐
           ▼                       ▼                              ▼
  query_projection (shared)   plan: lower ─► LogicalPlan     query_to_select (unchanged)
  column layout + Projector        ─► PhysicalPlan                │
           │                  (Unsupported → SQL)                 ▼
           │                       │                    SelectQuery ─► SQL text + args
           │                       ▼                              │
           │                 emit ─► VDBE Program ◄── SQL text (re-prepare) and args
           │                       │                              │
           ▼                       ▼                              ▼
  rows (same columns) ◄──── bytecode rows        or        SQL rows (fallback)
```

What the planner gains by reading the CC:
- **The Datalog structure is still there.** Each pattern is a `SourceAlias`
  whose attribute is an `Equals(alias.a, Entid)` constraint; joins are
  variables bound to several columns (`column_bindings`); value types are
  known per variable (`known_types`, `extracted_types`). Nothing has to be
  recovered from SQL operator strings.
- **`or`, `not` and `:in` collections are typed nodes** (`ComputedTable::
  {Union, Subquery, NamedValues}`), not SQL subqueries.
- **Temporal queries still come for free.** The algebrizer already rewrites
  `as-of`/`since` into `transactions` patterns plus `NotExists` in the CC.

What stays shared, so the two paths only differ in how rows are produced:
- **The projector's column layout.** `query_projection(schema, &query)`
  (already a pure function of `&AlgebraicQuery`) gives the SQL projection
  (columns, `?x_value_type_tag` columns, the pre-aggregate split, group-by,
  DISTINCT) and the `Projector` that turns rows into Datalog results. The
  planner lowers those `ColumnOrExpression`s rather than re-deriving them, and
  the rows it produces go through the same `Projector`.
- **The SQL text and its arguments.** `query_to_select` still runs and the
  SQL is still rendered: it is the per-query fallback, and Turso re-prepares
  a stale program from it (§5.3). So planning happens before
  `query_to_select` consumes the query; emitting happens after the SQL is
  rendered.
- **SQLite (rusqlite)** keeps using the same code until it is retired.

Costs of this placement:
- **The planner re-implements what `translate.rs` decides** when it builds
  `SelectQuery`: the inner-DISTINCT / outer-aggregate nesting, the
  `IS NOT NULL` filter on nullable aggregates, union arms padded with type
  tag columns, `empty_because`. The differential harness (§7) checks the
  results against the SQL path, which keeps these honest. Optimizations that
  don't change results (`count(DISTINCT)`, skipping a provably redundant
  DISTINCT) the planner is free to make its own way.
- **The CC is mutable algebrizer state, not a designed interface.** Lowering
  matches every variant exhaustively (§5.1), so a new variant fails to
  compile in the planner instead of being silently mistranslated.
- **Rules are still inlined before the CC exists.** `expand_rules` runs
  before the CC is built and rejects recursive and multi-clause rules
  (`RecursiveRuleUnsupported`, `MultiClauseRuleUnsupported`). Reading the CC
  does not give the planner rule heads; recursion needs a hook before that
  expansion (§10, decision 4).

Once the other backends are gone, `query_to_select` can render SQL from the
logical plan instead of building `SelectQuery` itself. That is a refactor
for later, not a prerequisite.

## 3. Components and crates

Decided 2026-12-11: no separate crate. Turso is the backend we are moving
to, so the planner lives in `crates/turso` and may use `turso_core` types
directly.

| Component | Where |
|---|---|
| Hook `SelectRunner` | `crates/sqlite/transaction` (no Turso dependency; default = today's behaviour) |
| Logical IR, lowering from the CC, physical planning, cost model | `crates/turso/src/planner/` |
| Emitter (physical plan → `Program`) | `crates/turso-conn/src/vdbe/` (grows from the spike) |
| Runner, program cache, path switch, metrics | `crates/turso/src/` (`TursoConn` implements `SelectRunner`) |

`crates/turso` gains normal dependencies on `query-algebrizer`,
`query-projector`, `query-sql` and `core`. Lowering and join ordering keep
unit tests that build a CC with the algebrizer and need no database; only
emitter tests open one.

### 3.1 The hook

Planning needs the `AlgebraicQuery` before the projector consumes it, and
emitting needs the rendered SQL, so the hook has two steps:

```rust
// crates/sqlite/transaction
pub trait SelectRunner: SqlConn {
    /// Called with the algebrized query before `query_to_select` consumes it.
    /// The default plans nothing: every query runs as SQL.
    fn plan(&self, schema: &Schema, query: &AlgebraicQuery) -> Planned { Planned::Sql }

    /// Run one query, calling `f` on each row. `Planned::Sql` runs the SQL
    /// text exactly as `run_algebrized_query_on` does today.
    fn run_select(
        &self,
        planned: Planned,
        sql: &SQLQuery,                       // rendered text + named args
        f: &mut dyn FnMut(&dyn SqlRow) -> Result<(), SqlError>,
    ) -> Result<PathTaken, SqlError> { /* query_named(sql) */ }
}
pub enum Planned { Sql, Plan(Box<dyn std::any::Any>), Unsupported(String) }
pub enum PathTaken { Sql, Bytecode, Fallback(String) }
```

`run_algebrized_query_on` calls `plan`, then `query_to_select`, then
`run_select` instead of `query_named`. Other backends get the defaults and
change nothing. `q_explain` reports `PathTaken` and, for bytecode, the
physical plan and the program's `EXPLAIN`.

### 3.2 Path switch

`TursoOptions::query_path`:
- `Sql`: never use bytecode (the default until M5).
- `Auto`: use bytecode when lowering and planning succeed; otherwise fall
  back to SQL and record the reason.
- `BytecodeOnly`: return an error instead of falling back. Used by tests to
  measure coverage and to find gaps.

## 4. The logical IR

A tree of relational operators over typed columns. A sketch; it will be
refined in M1:

```rust
enum Rel {
    /// One CC `SourceAlias`: a datoms-family table or a computed table.
    Scan { alias: TableAlias, source: Source },
    /// Inner join of children under one conjunction of predicates
    /// (join graph, not a fixed order: the physical planner orders it).
    Join { inputs: Vec<Rel>, preds: Vec<Pred> },
    Filter { input: Box<Rel>, preds: Vec<Pred> },
    AntiJoin { input: Box<Rel>, not_exists: Box<Rel>, correlation: Vec<Pred> },  // NOT EXISTS
    Union { inputs: Vec<Rel> },               // `or`/`or-join` (UNION, i.e. distinct)
    Values { columns: Vec<Name>, rows: Vec<Vec<Scalar>> }, // collection/relation inputs
    Project { input: Box<Rel>, cols: Vec<(Expr, Name)>, distinct: bool },
    Aggregate { input: Box<Rel>, group_by: Vec<Expr>, aggs: Vec<(AggFn, Expr, Name)> },
    Sort { input: Box<Rel>, keys: Vec<(Expr, Direction)> },
    Limit { input: Box<Rel>, limit: Option<Scalar>, offset: Option<Scalar> },
}
enum Source { Datoms, AllDatoms, FulltextDatoms, Transactions, Computed(Box<Rel>) }
enum Scalar { Const(TypedValue), Param(Name) }        // Param = the SQL path's `$vN`
enum Expr  { Col(QualifiedAlias), ExistingCol(Name), Scalar(Scalar), TypeTagOf(..),
             TypeOf(..), TypedKey(..), StorageClassIs(Expr, Class) /* long/double split */, .. }
enum Pred  { Cmp(CmpOp, Expr, Expr), In(Expr, Vec<Expr>), IsNull(Expr), IsNotNull(Expr),
             TypeCheck(Expr, Affinity), StringMatch(StringMatchOp, Expr, Expr, bool), .. }
```

Annotations the planner attaches during lowering:
- Each `Scan` alias gets the attribute it is bound to, if a constant
  `a = <entid>` constrains it, and its required value-type tag.
- Each column gets the set of value types it can hold, so the emitter knows
  when the long/double split within tag 5 needs a storage-class check.

## 5. Lowering `AlgebraicQuery` → `Rel`

### 5.1 Rules

Lowering is **total or refuses**: an exhaustive `match` (no `_` arm) over
every variant of `DatomsTable`, `ColumnConstraint`, `ColumnConstraintOr
Alternation`, `QueryValue`, `ComputedTable`, and, for the projection, the
`ColumnOrExpression`, `Projection` and `GroupBy` values `query_projection`
returns. Any variant, or combination, not yet handled returns
`Unsupported(reason)`. A query is never partly translated.

| Input | IR | Milestone |
|---|---|---|
| `cc.empty_because` set | nothing to plan: the projector's constant path answers it | M1 |
| `cc.from`: `SourceAlias(Datoms, _)` | `Scan(Datoms)`, attribute from its `Equals(alias.a, Entid)` | M1 |
| `Equals(col, Entid / TypedValue / PrimitiveLong)` | `Pred::Cmp(=)` with a constant | M1 |
| `Equals(col, Column(other))` (variables bound to several columns) | join predicate | M1 |
| `Inequality` (`<`, `<=`, `>`, `>=`, `!=`, `differ`, unpermute…) | `Pred::Cmp` / the same function the SQL renders | M2 |
| `HasTypes` | `Pred::TypeCheck` (tag test, long/double storage class) | M2 |
| `StringMatch` (like, ilike, starts/ends-with, includes; keyword form) | `Pred::StringMatch` → Turso function opcodes | M2 |
| `ColumnConstraintOrAlternation::Alternation` | `Pred` disjunction | M2 |
| `NotExists(ComputedTable::Subquery(cc))` (`not`, `not-join`, `missing?`, as-of retractions) | `AntiJoin` over the lowered inner CC | M2 |
| `ComputedTable::Union` (`or`, `or-join`) | `Union` of lowered arms, padded with type-tag columns as `translate.rs` does | M2 |
| `ComputedTable::NamedValues` (`:in` collections and relations) | `Values` | M2 |
| `query_projection` columns (`Columns` / `One` / `Star`) | `Project` | M1 / M2 / M3 |
| `pre_aggregate_projection`, aggregates (`count`, `sum`, `avg`, `min`, `max`, `the`), `group_by_cols` | `Aggregate` over a DISTINCT `Project` (Datalog aggregates a set) | M3 |
| `TypeOf`, `TypedKey` | `Expr` with the same encoding as the SQL (`tag || ':' || quote(v)` for `TypedKey`) | M3 |
| `order`, `limit`, `offset` | `Sort`, `Limit` | M3 |
| `Transactions`, `AllDatoms` sources, attribute not constant (`[?e ?a ?v]`), temporal bounds | `Scan` of those sources; unbound-`a` access paths | M4 |
| `FulltextDatoms`, `FulltextValues`, `Matches` | **Unsupported → SQL** | never (§9) |
| `ComputedTable::{Recursive, RecursiveRef}` (recursive rules, `WITH RECURSIVE`) | **Unsupported → SQL** until the fixpoint node (§10, item 4) | M7 |

### 5.2 Output contract with the projector

The program's result row must equal the SQL projection **column for
column, in the same order, with the same storage class**. That includes:
- the `?x_value_type_tag` columns;
- `TypeOf` and `TypedKey` values encoded exactly as the SQL encodes them;
- the `IS NOT NULL` filter that `re_project` adds for nullable aggregates
  (an aggregate other than `count` over no rows is nil, not a row);
- a long stored in `v` staying an INTEGER, and a double staying a REAL.

### 5.3 Parameters

The rendered SQL passes strings, uuids, bytes and keywords as named
parameters `$v0…`, and inlines numbers, refs and instants. The renderer
dedupes them by value (`string_args`, `byte_args` in `crates/sqlite/sql`), so
each distinct value has exactly one `$vN`. The bytecode must use **the same
parameters at the same indices**:
- The plan holds constants as `TypedValue`s from the CC. At emit time, the
  SQL has been rendered, so the emitter finds each non-inlined constant's
  `$vN` in `SQLQuery::args` by value; a constant with no matching arg is
  `Unsupported`.
- It registers each `$vN` with `register_parameter` at the index Turso
  would give it when parsing the SQL text (order of first appearance, which
  is the order `SQLQuery::args` lists them) and loads it with
  `Insn::Variable`.
- The runner binds the program exactly as the SQL path binds the SQL.

Why this matters: a stale program is re-prepared from its SQL text, and
Turso carries the bound parameters across (`Statement::reprepare` moves
`state.parameters` to the new program, checked in the 0.9.0-pre.9
source). If the program inlined the constants instead, the re-prepared SQL
would see unbound parameters. Binding parameters also gives one cached
program per query text rather than per input value.

Tests (M0):
- A query with a string constant whose program goes stale (schema change
  before it runs) still returns the right rows.
- `parameter_index("$v0")` resolves on a raw program.

## 6. Physical planning

### 6.1 Access paths

For each `Scan` of `datoms`, the bound columns (from constants, parameters
or outer loops) select an index:

| Bound | Index | Usable only when |
|---|---|---|
| e (± a, tag, v) | `idx_datoms_eavt (e, a, value_type_tag, v)` | always |
| a (± e, tag, v) | `idx_datoms_aevt (a, e, value_type_tag, v)` | always |
| a, v (± tag) | `idx_datoms_avet (a, value_type_tag, v, e)` | the attribute has `:db/index` or `:db/unique` (every datom then has `index_avet = 1`) |
| a, v | `idx_auto_avet_{a} (a, v, e)` | this exact attribute (`WHERE a = {a}`); it exists only when mentat created it (schema index or adaptive advisor) |
| v (ref), a | `idx_datoms_vaet (v, a, e)` | the attribute is a ref with `index_vaet` set |
| a, tag, v unique | `idx_datoms_unique_value` | the attribute is `:db/unique` |
| none | full scan of `aevt`, or the table | fallback |

**Invariant check.** SQLite's planner proves a partial index usable from
the WHERE clause. Ours relies on mentat's schema guaranteeing the flag for
every datom of that attribute. The planner reads the flags from the mentat
`Schema`, not from Turso's. A harness case toggles `:db/index` on an
attribute (which rewrites the flags) and re-runs queries over it.

**Root pages and index layouts** come from `Connection::with_schema` at
compile time, as in the spike.

### 6.2 Join ordering

- **M1–M4: deterministic greedy.** Start from the most selective scan (a
  constant e, a unique a+v, then the smallest attribute), then repeatedly
  add the connected scan that is cheapest given the columns bound so far.
  Never produce a cross product while a connected scan remains.
- **M5: dynamic programming** over connected subgraphs (DPccp) up to about
  14 scans, greedy beyond.

### 6.3 Cost model

Statistics a SQL planner lacks, mostly free from the mentat schema:
- **Cardinality one:** an e → v lookup returns at most 1 row.
- **`:db/unique`:** an a + v → e lookup returns at most 1 row.
- **Ref attributes:** fan-out, and when a join on v is a foreign-key-style
  lookup.
- **Per-attribute counts:** rows, distinct e and distinct v per attribute.
  The transactor maintains them as part of its writes, or a Turso
  materialized view over `datoms GROUP BY a` does (grouped counts are
  supported; distinct counts may not be). They are refreshed with the
  schema generation, and before they exist the planner uses defaults.

The cost of a plan is the estimated number of B-tree probes plus rows
touched. M1 only needs the ordering to be reasonable; M5 tunes it against
benchmarks.

### 6.4 Operators → VDBE

| Physical operator | Opcodes (modelled on Turso's `EXPLAIN` for the same SQL) |
|---|---|
| Index seek / range loop | `OpenRead`, `SeekGE`/`SeekGT`/`SeekLE`, `IdxGT`/`IdxGE`/`IdxLT`, `Column`, `Next`/`Prev` |
| Full scan | `Rewind`, `Next` |
| Index nested-loop join | nested seek loops (the spike) |
| Hash join (M5, large unindexed joins) | Turso's `HashBuild`/`HashProbe` |
| Filter | `Eq`/`Ne`/`Lt`/… with `CmpInsFlags` and collation, `IsNull`/`NotNull`, `Function` for string matching |
| Long/double split | `TypeOf`-style check on `v` when the type set mixes tag 5 types |
| Anti-join | a correlated inner loop that jumps out on the first match |
| Union | coroutine (`InitCoroutine`/`Yield`) per branch into `HashDistinct`, or an ephemeral table |
| Values | constants in registers, a loop over them, or an ephemeral table if large |
| Distinct | `HashDistinct` (spike) |
| Aggregate | `AggStep`/`AggFinal`; grouping through a sorter or hash |
| Sort | `SorterOpen`/`SorterInsert`/`SorterSort`/`SorterData`/`SorterNext` |
| Limit/offset | counter registers with `DecrJumpZero`/`IfPos` |

**Affinity.** Mirror Turso's affinity application (the spike skipped the
`Affinity` before an inner seek because its keys were integers). Compare
`v` against constants of the attribute's type exactly as the SQL does.

### 6.5 Program cache

- **Key:** the rendered SQL text (it already identifies the query and its
  parameter layout) plus the Turso schema version.
- **Value:** `Arc<PreparedProgram>`, rebuilt into a `Program` with
  `Program::from_prepared` for each run.
- **Invalidation:** a schema-version change evicts the entry. Before
  eviction, a stale program still re-prepares itself from SQL (spike
  finding), so the cache only affects speed, never results.
- **MVCC caveat:** under MVCC a checkpoint can move B-tree roots without a
  version bump. Materialized views already rule out MVCC; if that changes,
  key the cache on the `PrepareContext` generation as well.

## 7. Testing

1. **Differential harness.** Turn the 23-query end-to-end test into a
   table of queries. Each runs through the SQL path and in `BytecodeOnly`
   mode; Unsupported is reported, not failed, and coverage is printed.
   Programs under test are built with unparseable SQL text (`NO_FALLBACK`,
   as in the spike), so a silent re-prepare cannot make a comparison pass.
2. **Row order.**
   - Queries with `:order` are compared in order.
   - Queries without `:order` are compared as multisets.
   - A `:limit` without `:order` is checked as a subset of the full result,
     with the right count.
3. **Coverage gates.** Each milestone names the queries that must be
   supported, and the harness asserts them.
4. **Opcode diff.** For every supported harness query, compare our program
   with Turso's `EXPLAIN` of the same SQL: the same opcode kinds for the
   access paths. This is informative, not a pass/fail check, since plans
   may legitimately differ.
5. **Random query generator (from M2).** Random conjunctive, `not` and `or`
   queries over the test schema, compared on both paths. This is the main
   safety net on a pin bump.
6. **Invariant cases.** Toggling `:db/index`; long and double values of the
   same number in one attribute; a missing type tag; empty attributes;
   cardinality-many attributes under DISTINCT and under `:with`.
7. **Pin-bump procedure.** Before moving the `turso_core` pin: run the
   harness, the random generator and the opcode diff, and read the
   `insn.rs`/`execute.rs` log between the two versions for changed
   semantics.

## 8. Milestones

Each one ends with the harness green and the stated coverage.

- **M0: plumbing, coverage 0.**
  - The `SelectRunner` hook, the path switch, `PathTaken` in `q_explain`.
  - The `crates/turso/src/planner/` module with lowering from the CC that
    returns Unsupported for everything.
  - The harness, and the parameter tests from §5.3.
  - Exit: every existing test still passes through the hook, so the hook
    changes no results.
- **M1: conjunctive queries.**
  - Patterns with constant attributes, joins on e and on v (refs),
    constant values (through the avet indexes, with the invariants), type
    tags, projection, DISTINCT, inlined rules.
  - Greedy ordering, using the schema facts.
  - Exit: harness queries 1–5 and the rules query on bytecode.
- **M2: predicates and composition.**
  - Comparisons, string matching, `not`/`not-join`/`missing?`,
    `or`/`or-join`, `get-else`, collection and relation inputs.
  - Start the random generator.
- **M3: projection features.**
  - Aggregates (the inner DISTINCT / outer aggregate split, nullable
    aggregates), `TypeOf`/`TypedKey`, order, limit, offset.
- **M4: the remaining sources.**
  - History patterns (`transactions`), `as-of`/`since`, `all_datoms`,
    variable attributes.
  - Exit: every harness query except fulltext runs on bytecode.
- **M5: performance.**
  - The program cache, per-attribute statistics, DP ordering, hash joins
    where they pay off.
  - A benchmark suite comparing the two paths: the 4-way 20k-entity join
    (1.58 ms on SQL), stars, chains, aggregates.
  - Switch the default to `Auto` once bytecode is never slower on the
    suite.
- **M6: retire SQL for reads**, except fulltext, vector and pull, once
  `Auto` has run in all tests for a while.
- **M7 (beyond parity):**
  - Semi-naive recursive rules: a fixpoint node built from the rule
    definitions before `expand_rules` (§10, item 4), with programs that
    loop over ephemeral delta tables. Programs with no SQL
    equivalent must check the schema version themselves.
  - Then worst-case optimal joins for cyclic patterns.
  - Then a hybrid where an FTS hits subquery planned by SQL feeds a
    bytecode plan.

## 9. Stays on SQL

- **Fulltext (`fulltext_datoms`, `MATCH`):** Turso's FTS index method only
  works through its planner's query shapes.
- **Vector search:** the same reason.
- **Pull's follow-up queries:** they go through `query-pull` and
  `SqlConn`.
- **Writes and schema changes.**
- **Any query lowering refuses.**

## 10. Decisions

Decided 2026-12-11:
1. **Lower straight from the algebrizer's output** (`AlgebraicQuery`), not
   from `SelectQuery` (§2). The projector's column layout and the SQL text
   are still produced and shared.
2. **No separate planner crate.** The planner is a module of `crates/turso`
   and may use `turso_core` directly (§3).
3. **Fix H2 (`:offset`) in the shared compiler first.** The harness compares
   against the SQL path, so a shared bug would stay invisible.

4. **Recursion: `WITH RECURSIVE` on the SQL path first** (decided
   2026-12-11, implemented the same day). Recursive rules compile to a
   recursive CTE in the shared compiler (`clauses/rules.rs`; multi-clause
   ones to `or-join`); the bytecode path refuses them and they fall back to
   SQL. The fixpoint node below is designed later.

   Background: **where recursion (M7) hooks in.** Rules are inlined by `expand_rules`
   before the CC exists, and recursive or multi-clause rules are rejected
   there. A recursive rule cannot be inlined into one CC, so it needs a
   fixpoint node built from the rule definitions, before that expansion:
   it runs a non-recursive body query per iteration (which this planner
   compiles), adding new facts until none appear. Rule rewriting (magic
   sets), semi-naive iteration and keeping recursive results up to date
   (recompute what changed vs keep state per iteration) belong to that
   node, in a separate design doc. TODO.md M3 plans `WITH RECURSIVE` on the
   SQL path first; the fixpoint node is the bytecode-native version.
   Turso's incremental views reject recursion, so the loop is mentat's own
   either way.

## 11. Risks

| Risk | Mitigation |
|---|---|
| Opcode semantics change on a pin bump without changing fields | The pin, the harness, the random generator, reading the changelog (§7.7) |
| Partial-index invariants assumed but not true | Flags read from the mentat schema; the toggle test |
| Affinity or storage-class differences (5 vs 5.0) | Mirror Turso's affinity; long/double cases in the harness |
| Parameter index mismatch after re-prepare | Parameters registered at the SQL's indices; the stale-program test with string constants |
| Bytecode slower than Turso's planner on some shapes | `Auto` only after the M5 benchmarks; per-query fallback stays available |
| `bench` feature visibility removed upstream | A `[patch.crates-io]` with `pub` accessors at the pinned tag |
