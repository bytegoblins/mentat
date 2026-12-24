# TODO

Direction (2026-12-11): build a **Turso** backend
([tursodatabase/turso](https://github.com/tursodatabase/turso), the Rust
rewrite of SQLite), then **remove the SQLite (rusqlite) backend** once it is
stable. Prioritise work in the shared front end (`edn`, `core`, algebrizer,
projector) and the Turso backend. Skip fixes that only matter to rusqlite.

**Hard requirements for the Turso backend** (user, 2026-12-11):
- **Full fulltext search (FTS)** support, at least matching today's
  `(fulltext …)` semantics (see 3.6), and better where Turso allows (real
  scores, highlighting).
- **Incremental queries through Turso's materialized views** (DBSP-based
  IVM), as the way to make mentat an incremental database (see 3.8).

Background and evidence for the review items: the deep-dive write-up
(artifact "Mentat engine deep dive", findings H1–H2, M1–M4, L1–L7).

---

## 0. New engine: `crates/datalog` (started 2026-12-22)

A minimal Datalog on Turso with declared, typed relations in place of the
`datoms` schema. It is a separate crate, and the `datoms` code below keeps
working. Language: `crates/datalog/src/lib.rs`. Design, decisions and
measurements: `docs/research_notes/minimal-datalog-on-turso.md`. Property tests:
`crates/datalog-ephyra/README.md`.

Features, in the suggested order:
- [ ] `match` in scripts without spaces, such as Japanese: a whole phrase is
      one word now.
- [ ] **Import a database with its history**, from a `datoms` store.
- [ ] **Richer paths**: alternatives (`a|b`) and inverses inside a path.
- [ ] Temporary ids for new rows that refer to each other, only if missed.
- [ ] Later: notice when SQL changed a relation with history, and refuse `as of` for the
      time before. Now it's only documented as unsupported.
- [ ] A variable without a value while making SQL becomes `NULL` (`compile.rs`). It should
      be an internal error.

Constraints (`:- body.`). Design: `docs/reviews/datalog-constraints.md`:
- [ ] Later: notice when SQL from outside may have broken one, and when somebody dropped an
      index that we made.

Speed:
- [ ] Fold relations that don't use themselves into the others of a recursive group: 1.5
      to 1.8 times as fast for one program (`docs/research_notes/snaql.md`).
- [ ] A stored sum over everything is made again if it is of reals, counts different
      values, or if several atoms of its rule read what changed.
- [ ] Taking a text out of the index for `match` rewrites a block for each of its
      words: 0.2 ms for each of 20,000 deleted texts of 20 words.
- [ ] Making the index for `match` checks its memory limit (32 MB) only after every 8,192
      texts, and doesn't count the list of words, so long texts can take more.
- [ ] A `match` with very many results takes 0.2 µs for each if the query reads only
      that relation, and 0.9 µs otherwise, most of it to put them in a temporary table.
- [ ] `as of` copies a relation that has changed since if a `match` reads it, a sum
      or count of all groups, or a rule with more than three of them: 130 ms for
      200,000 rows. Without a copy, all rows of a relation take 1.5 times as long as
      with one, and all groups 2 to 3 times. `UNION ALL` in place of `UNION` could make
      up for that, but only for a relation that was never changed: `.change` can make a
      row of today and earlier ones equal, or two earlier ones.
- [ ] A rule that others use several times in one query is worked out each time. Layers
      that each use the one below twice take twice as long with each layer: 1.2 s with 12
      of them and two rows (without optimization).
- [ ] The number of rows is guessed from the largest `rowid` when choosing or dropping an
      index, which is far off for negative or very large keys. And `sqlite_stat1` has a
      line for each index, of which a partial one counts fewer rows: take the largest.
- [ ] Limits for memory: `spread.rs` may hold 50 million links (about 1 GB) and reads on
      after giving up, and a deletion holds the numbers of all its rows.

Turso:
- [ ] **Report a wrong result** (0.9.0-pre.9). In `n CROSS JOIN t WHERE t.rowid =
      n.id`, where `ANALYZE` counted one row in `t`, it makes a temporary index of
      another column of `t` and looks for the rowid in that. `BY_ROWID` in
      `compile.rs` avoids it. To repeat it:
      `CREATE TABLE t (id INTEGER PRIMARY KEY, tag INTEGER); INSERT INTO t VALUES
      (1, 3); ANALYZE; INSERT INTO t VALUES (3, 1); CREATE TEMP TABLE n (id
      INTEGER PRIMARY KEY); INSERT INTO n VALUES (3); SELECT t.tag FROM temp.n AS n
      CROSS JOIN t WHERE t.rowid = n.id;` gives 3 instead of 1.

Paused: the bytecode planner (§3.8a), until this engine is fleshed out.

---

## 1. Fix now (shared engine; the Turso backend inherits these)

- [ ] **H1: temporal queries on fulltext attributes.** As-of, since and
      history patterns go to `transactions` (`query-algebrizer/src/clauses/pattern.rs:727`,
      `apply_history_pattern`), which never joins `fulltext_values`.
      Results: `BadSQLValuePair(Integer(n), 10)` errors, and as-of lookup by
      string value silently returns `[]`. Add regression tests for:
      as-of / since / history on a fulltext attribute, and as-of by value.
      (On Turso, design the fulltext storage so this can't happen; see 3.5.)
- [ ] **M1: `get-else` on a ref attribute** fails with
      `ProjectorError(UnboundVariable("?m"))` (`where_fn_desugar.rs:103`).
      Coerce the default to a ref, or return a clear type error.
- [ ] **M3: rules** (`query-algebrizer/src/clauses/rules.rs`).
  - [ ] Performance: the whole closure is computed on every call, and
        bindings (`:in ?root`, joins) filter it afterwards. Push bound
        arguments into the base arm (magic sets), at least for the common
        "first argument bound" case.
  - [ ] Constant arguments to rules (`(anc :alice ?d)`) and `_`.
  - [ ] Accept `:in $ %`. Make the gensym counter per-query (non-recursive
        rule expansion still uses a global one, so their SQL text varies
        between runs).
- [ ] **Bulk-load profile after the fixes** (2026-12-19, frame pointers,
      P-cores): a 387k-datom one-transaction load takes 11.6 s and is
      write-bound: index inserts + btree balancing ~40%, statement
      translation ~14% (L1/§3.2), staging searches ~21%, resolve_avs 6%.
- [ ] **Query: `get-else` builds a temporary index per run on Turso.**
      Pokédex "Big Electric moves" takes 25.6 ms (other presets 0.4-6 ms);
      43% of it is `op_idx_insert` in a read-only query. Cause: get-else
      desugars to an `or-join` (#335, 2026-10), compiled to an uncorrelated
      `UNION` over every entity with the attribute, de-duplicated in a temp
      b-tree. `UNION ALL` isn't safe in general (arm 2 copies a sibling
      pattern, which may be cardinality-many). Fix: compile get-else to a
      per-row `LEFT JOIN datoms ON e = ?e AND a = <attr>` + `COALESCE`.
- [ ] **Join SQL can't seek `v` (column affinity).** Root cause of "Turso
      doesn't seek a partial index from a join" (found 2026-12-19): `datoms.v`
      is declared `BLOB` and `e` `INTEGER`, so `X.e = Y.v` applies numeric
      affinity and, by SQLite's rules (Turso follows them), no index on `v`
      (VAET, AVET, `idx_auto_avet_<a>`) can serve it. `Y.v = +X.e` strips the
      affinity and the seek works on both engines (SQLite 3.51 and Turso
      checked). Pikachu's learnset rows: 665,811 rows read / 80 ms ->
      1,190 / 0.3 ms with `Y.v = +X.e AND Y.index_vaet IS NOT 0`. Keep the
      original term too (`keep+fix`): it serves the other direction (seek
      `X` by `e`), and the conjunction is exact. **Never emit it without the
      join order below**: on its own it changed Turso's join orders for the
      worse (Q1a 0.84 -> 18.8 s; the same regression as a preset going
      2.2k -> 587k rows read when join-bound VAET terms were tried earlier).
- [ ] **Mentat-chosen join order on the Turso SQL path.** Turso has no
      per-attribute row counts (every pattern is a self-join of `datoms`)
      and starts from the wrong pattern. Hand-ordered `CROSS JOIN` + the
      affinity fix + VAET terms, existing indexes only, on the 4.14M-datom
      Pokédex store (`.explain_analyze`, release, P-cores), identical
      sorted result sets:
      Q1a Flamethrower by egg group 831 ms -> 19 ms (2.16M -> 15.5k rows
      read); Q1b Flamethrower pairs sharing an egg group 85.1 s -> 5.2 s
      (983M -> 4.8M); Q1c Flamethrower in SV 417 -> 47 ms; Q2 weak to
      Poison + Brine + Ice Beam 99.2 s -> 2.0 s (1.12B -> 2.5M); Pikachu's
      SV learnset 1,178 -> 7.8 ms (1.68M -> 7.2k). Plan:
  - [ ] Per-attribute statistics kept by mentat: datoms and distinct `v`
        per attribute, in a small table maintained by the transactor
        (`docs/datalog-planner.md` §6.3). A constant's estimated rows are
        count / distinct; the seed must use this, not the attribute size
        (Q1a: `level-up` has 13 datoms but ~60k rows per value; the right
        seed is `flamethrower`, ~800 per value).
  - [ ] Greedy order in the translator (`docs/datalog-planner.md` §6.2):
        seed on the fewest estimated rows, then add the cheapest pattern
        that can seek given what is bound; also inside `not`/`not-join`
        subqueries. Emit `CROSS JOIN`, Turso only (`Dialect`); SQLite's SQL
        unchanged. The bytecode planner (§3.8a) reuses the same order.
  - [ ] With the order fixed, the join-bound affinity fix and
        `index_vaet` / `index_avet` + tag terms.
  - [ ] Tests: the rule reproduces the hand orders above; result equality
        against the current SQL; the 20 web presets and the 7 benchmark
        queries re-measured; full suite.
  - [ ] Remaining cost in Q1b/Q2 is duplicate rows: SQL keeps bags, so a
        Pokémon that learns Brine in 10 version groups has its learnset
        checked 10 times. De-duplicate intermediate bindings (DISTINCT
        subquery / semi-join for patterns whose other columns aren't
        projected).
  - [ ] Check the benchmark queries into `benchmarks/` (they live in a
        scratch file today) with a script that loads `pokedex-lite.sqlite`
        through `scripts/sqlite2mentat.py` and runs `.explain_analyze`.
- [ ] **ANALYZE on Turso is misleading for `datoms`.** `sqlite_stat1` keeps
      averages over all attributes (AEVT: 40,614 rows per attribute; real
      sizes 9 to 665,810). Mentat's own per-attribute statistics replace it;
      don't run ANALYZE on stores until the order above exists.
- [ ] **Report to Turso** (0.9.0-pre.9): joining a `VALUES` list to `datoms`
      doesn't pick the partial `idx_datoms_avet`, though the same predicate
      without the join does (worked around with `INDEXED BY`); and with
      `sqlite_stat1` present a one-row lookup becomes a full table scan.
- [ ] **Store size: history is 27% of the file.** The Pokédex store
      (4.14M datoms, assertions only) is 562 MB: `datoms` 117 MB, AEVT
      93, EAVT 90, VAET 57, AVET 16, unique_value 13,
      `timelined_transactions` 109 and its `timeline` index 41. The index
      is on a column that is 0 for every row of the main timeline; drop it
      or make it partial (`WHERE timeline IS NOT 0`). Look at what the log
      needs to hold for assertion-only data.
- [ ] **Query: a type-mismatched constant gives a misleading error.**
      `[?p :pokemon/is-legendary true]` against a `long` attribute fails
      with "unbound variable ?order in order clause" instead of returning
      no rows.
- [ ] **L1: statement reuse.** Use `prepare_cached` and bind numeric
      constants as parameters, so equal query shapes share a plan.
- [ ] **L2: `ConjoiningClauses: PartialEq`** should compare `temporal` and
      `value_filtered_attributes`.
- [ ] **L3: unbound-input panic.** Replace the `assert!` in
      `run_algebrized_query` with the error that `run_algebrized_query_on`
      already returns.
- [ ] **Projector: `count-distinct`** keeps both an inner DISTINCT and
      `count(DISTINCT …)`. Drop the inner one.

## 2. Hygiene (do alongside, cheap)

- [ ] Promote the `unwrap_used` / `expect_used` / `panic` lints to `deny`:
  - [ ] Clear the crate-level `#![allow]`s (counts of non-test sites):
        script 143, db 44, query-algebrizer 36, query-projector 34,
        edn 14.
  - [ ] Opt the remaining library crates into `[lints] workspace = true`:
        mentat, public-traits, query-sql, sql, sql-traits, transaction
        (also cli and mino).

## 3. Turso backend

Model it on `crates/duckdb/store` (removed 2026-12-12; read it at
fdf22983), which plugged a non-rusqlite engine
into the shared engine through two seams:

- `mentat_sql::SqlConn` for queries (`crates/sqlite/sql-traits/conn.rs`), with
  a `Dialect` switch;
- `mentat_db::MentatStoring` for writes (`crates/sqlite/db/src/db.rs`, ~10
  methods: `resolve_avs`, `begin_tx_application`, `insert_non_fts_searches`,
  `insert_fts_searches`, `materialize_mentat_transaction`,
  `commit_mentat_transaction`, `resolved_metadata_assertions`,
  `write_partition_map`, `committed_metadata_assertions`, `update_metadata`).

### 3.0 Left over from the spike (`docs/turso-backend.md`)

- [ ] `cfg_block` 0.1.1 (turso dep) is Apache-2.0 via `license-file`, not an
      SPDX `license` field. If `cargo deny` can't detect it, add a
      `[[licenses.clarify]]` entry for it in `deny.toml`.
- [ ] Non-blocking design: see `docs/turso-backend.md` §3 (blocking
      transactor on a writer actor; non-blocking query cursors and
      subscriptions; an `IoReactor` thread for `UringIO`; no tokio).

### 3.1 Crate skeleton

- [ ] Add `crates/turso` and `crates/wasm` to the workspace default members
      (today a plain `cargo test` skips them; CI runs them with `-p`).
- [ ] `Dialect::Turso` in `sql-traits`. Start identical to `Sqlite`; diverge
      where Turso lacks or adds features.

### 3.2 `SqlConn` over `turso_core::Connection` (`crates/turso/src/conn.rs`)

- [ ] Blocking step loop; handle `Busy` with a timeout and `Interrupt`.
- [ ] Prepared-statement cache (`query_cached` / `execute_cached`).
- [ ] Map errors to `SqlError` with SQLite-compatible codes (the transactor
      checks for constraint violations).

### 3.3 Schema (port V1–V3 from `db/src/db.rs`)

Supported as-is: `datoms`, the EAVT / AEVT indexes, partial indexes,
`timelined_transactions` and the `transactions` view, `idents`, `schema`,
`known_parts`, `mentat_managed_indexes`, `PRAGMA user_version`.

Needs changing:

- [ ] **No FTS4**: there is no `CREATE VIRTUAL TABLE … USING FTS4`. Use a
      plain `fulltext_values (rowid INTEGER PRIMARY KEY, text TEXT NOT NULL
      UNIQUE, searchid INT)` plus `CREATE INDEX … USING fts (text)`
      (tantivy; needs the `fts` feature and `experimental_index_method`).
- [ ] **No `INSTEAD OF` triggers on views**: drop `fulltext_values_view` and
      its two triggers. Upsert with `INSERT … ON CONFLICT(text) DO UPDATE`.
- [ ] **`parts` view**: write partition names as single-quoted literals,
      not `"…"`, which only works through SQLite's double-quoted-string
      fallback.
- [ ] Unsupported PRAGMAs to remove from the Turso path: `data_version`,
      `analysis_limit`, `mmap_size`. Check `sqlite_stat4` handling in
      `create_value_index`.

### 3.4 `MentatStoring` for Turso

- [ ] Run `crates/sqlite/db` transactor unit tests against it.

### 3.5 Store and Conn

- [ ] `TursoStore` still lacks, against `mentat::Store`: `pull` entry points,
      the attribute cache, tx observers, transaction functions, and fulltext
      (refused with an error). Don't port the `idx_auto_avet_*` indexes:
      Turso then walks a whole index inside every loop (0.8 s -> over 150 s).
- [ ] **Cache invalidation without `PRAGMA data_version`**: use a
      `generation` row bumped in every commit, or Turso's `ConnectionHooks`,
      or CDC.
- [ ] Fulltext design that fixes H1 at the root: keep the text resolvable
      from the log, e.g. a `fulltext_values` row that is never deleted and is
      joined on every temporal path, or store the text in `v` and index it
      with an FTS index method.

### 3.6 Fulltext on Turso (required: full support)

**Decision (2026-12-11):** Turso is the only storage engine, so fulltext uses
**Turso's built-in tantivy index** (`CREATE INDEX … USING fts`). No
standalone tantivy index and no mentat-owned index method: no second store
to operate, no index code to maintain. Mentat compiles `(fulltext …)` to
**tantivy query syntax**; `fts_match` / `fts_score` are only the SQL
plumbing. Probe: `crates/turso/tests/it/fts.rs` (`--features fts`).

What the probe established:
- Index is transactional (rollback removes, commit keeps); planner uses it
  (`QUERY INDEX METHOD fts`), with bound-parameter query strings too.
- **Compile shape:** a hits subquery joined to `datoms`:
  `(SELECT rowid AS r, text, fts_score(text, $q) AS s FROM fulltext_values
  WHERE fts_match(text, $q) [ORDER BY s DESC LIMIT n]) AS h` … `d.v = h.r`.
  The planner materializes the hits once and probes them by rowid, so the
  search runs once per query (fixes review M4 by construction). `fts_score`
  directly in a multi-table query is rejected ("requires columns and query
  from the selected FTS index"); `fts_match` under `OR` is rejected.
- Query language is tantivy's, not FTS4's: `sea -night`, `sea NOT night`,
  `+a -b`, `OR`, phrases and phrase-prefix (`"every harb"*`) work;
  `harb*` (bare prefix) and `harbor~1` (fuzzy) return nothing; regex is
  refused; `sea AND NOT night` returns nothing. Malformed queries return an
  `FTS parse error`, not silent results.
- BM25 scores are real (0.499 / 0.444 in the probe); `fts_highlight` works
  as a plain function.

Tasks:
- [ ] Schema: `fulltext_values (rowid INTEGER PRIMARY KEY, text TEXT NOT NULL
      UNIQUE, searchid INT)` + `CREATE INDEX fulltext_idx ON fulltext_values
      USING fts (text)`; upsert by text with `ON CONFLICT`; never delete rows.
      Store opens with `TursoOptions { index_methods: true }`; build with the
      `fts` feature (tantivy; not on wasm).
- [ ] Algebrizer: `(fulltext $ :a q)` → the hits subquery above, joined on
      `datoms.v = h.r AND datoms.a = :a`; bind `?score` to `h.s`.
- [ ] Query language: decide between passing tantivy syntax through as-is
      (documented change from FTS4) and a mentat query form (EDN, e.g.
      `[:and "sea" [:not "night"]]`) rendered to escaped tantivy syntax.
      Map bare `prefix*` to phrase-prefix; document no fuzzy/regex.
- [ ] `(fulltext …)` with `:limit` / ranked results: push `ORDER BY s DESC
      LIMIT n` into the subquery (top-k in tantivy).
- [ ] Expose `fts_highlight` (snippets) through a new where-function binding.
- [ ] Fulltext under as-of / since / history: join `fulltext_values` by rowid
      on the temporal path (no H1 equivalent).
- [ ] Tokenizer per attribute (`default`, `ngram`, `raw`, …) via schema
      attributes, e.g. `:db.fulltext/tokenizer` → one FTS index (or table)
      per tokenizer.
- [ ] Upstream asks for Turso (optional): `fts_score` usable in joins;
      fuzzy/prefix options on the index.

### 3.7 Test parity

- [ ] A harness that runs the embedded integration suites
      (`crates/sqlite/mentat/tests/*.rs`) against the Turso store, as
      `crates/duckdb/store/tests-harness` did for DuckDB (removed; see
      fdf22983).
- [ ] Check that `turso_core` builds on our MSRV (1.90).
- [ ] Scale suite (`benchmarks/scale`) with a Turso target; compare against
      rusqlite.

### 3.8 Extensions only possible because Turso is Rust

Each needs its own design note before code.

- [ ] **Custom index method for datoms** (`core/index_method`): a
      type-tag-aware AVET/VAET index, replacing the flag columns and the
      partial-index workaround.
- [ ] **Incremental queries (required)** through Turso's DBSP-based
      incremental view maintenance (`CREATE MATERIALIZED VIEW`, experimental,
      `DatabaseOpts::enable_views`). The view is maintained in the same
      transaction as its source tables.
  - [ ] API: `store.materialize(name, query)` compiles a Datalog query to SQL
        and creates the view; `q_view(name)` reads it; drop / list.
  - [ ] Check the compiler's output shapes (DISTINCT, correlated
        `NOT EXISTS`, `UNION`, `VALUES`, aggregates with the outer
        `IS NOT NULL` wrapper) against `IVM_COMPAT.md`. Add a compiler mode
        that emits IVM-friendly SQL where they differ.
  - [ ] Temporal queries stay non-incremental (they read the log).
  - [ ] Change notifications: subscribe to a view's deltas (CDC or the IVM
        delta stream) to replace `TxObserver` polling.
  - [ ] Persisted views break when Turso's IVM storage version changes:
        recreate them on open, from their recorded Datalog source.
- [ ] **CDC** as the source of transaction reports and `TxObserver`
      notifications, instead of re-reading `timelined_transactions`.
- [ ] **`BEGIN CONCURRENT` (MVCC)** for concurrent transactors. The upsert
      resolver must then handle write conflicts.
- [ ] **Native Rust functions** registered in the engine, e.g. value-tag
      comparison, or mino-script predicates usable in SQL.
- [ ] **Vector search in the Datalog dialect** (user aside, 2026-12-11).
      Turso has vector value types (`vector32`, `vector64`, sparse
      `vector32_sparse`, quantized `vector8`, binary `vector1bit`), SIMD
      distance functions (`vector_distance_cos`, L2, …) and an experimental
      sparse IVF index method (`toy_vector_sparse_ivf`); a dense ANN index
      is on Turso's roadmap, not shipped (checked at 6f2c88f).
  - [ ] Schema: `:db.type/vector` (+ element type / dimension attributes);
        store the Turso vector blob in `datoms.v` under a new value tag.
  - [ ] Query: a where-fn such as
        `[(nearest $ :doc/embedding ?q 10) [[?e ?dist]]]` compiled to a
        top-k subquery (`ORDER BY vector_distance_cos(v, ?q) LIMIT k`),
        joined to `datoms` like the FTS hits subquery; plus a
        `[(vector-distance ?a ?b) ?d]` function.
  - [ ] Index: exact scan first; adopt Turso's ANN index method when it
        ships (index-method pattern, like FTS). Measure exact-scan cost on
        the scale suite.
  - [ ] Hybrid retrieval: combine `fulltext` BM25 and vector distance in one
        Datalog query (both are subqueries joined on entity).

### 3.8a Compile target: own planner + VDBE bytecode, alongside SQL (decided 2026-12-11)

**Paused (user, 2026-12-22)** until the new engine is fleshed out (§0).

**Decision (user, 2026-12-11):** build mentat's own planner that emits
Turso VDBE bytecode directly. Keep the Datalog→SQL path alongside it, per
query, until the planner is good enough; then retire SQL for reads. The
Turso version stays pinned (`=0.9.0-pre.9`), so opcode churn is an upgrade
cost paid deliberately on each bump, not breakage.

Why own planning pays off for Datalog over EAV (see the planning
discussion): per-attribute statistics mentat already knows (every clause
is a self-join of `datoms`, which a generic cost model sees as one table,
defaulting to 1M rows), clause counts past Turso's 12-table DP limit,
semi-naive evaluation for recursive rules (M3), and later worst-case
optimal joins over the sorted EAVT/AEVT/AVET indexes.

API reachability (checked against the pinned 0.9.0-pre.9 source, not
`main`):
- `ProgramBuilder`, `Insn`, `Program`, `Statement::new(program, conn,
  pager, mode, 0)`, `Connection::get_pager`, `Connection::with_schema`,
  `CmpInsFlags`, `CollationSeq`, `TransactionMode`, `BranchOffset` are
  exported.
- `ProgramBuilderOpts` (needed by `ProgramBuilder::new`), `NullMatchingMask`
  and the rest of `vdbe::*` are only public with turso_core's `bench` (or
  `fuzz`) feature, which does nothing but widen visibility. Use
  `features = ["fs", "bench"]`. Fallback if more is needed:
  `[patch.crates-io]` to ~/Code/playground/turso at tag `v0.9.0-pre.9` with
  a few `pub` accessors.
- The pinned API differs from `main` (e.g. `ProgramBuilder::new` has no
  `IdentRules` argument at pre.9). Always read the pinned source:
  `~/.cargo/registry/src/*/turso_core-0.9.0-pre.9`, or the clone checked out
  at `v0.9.0-pre.9`.

What the bytecode path must do itself (SQL got these free):
- Emit `Init`/`Transaction` with the current schema cookie. When it is
  stale, Turso re-prepares from the program's SQL text, so every program
  carries the compiler's equivalent SQL (correct fallback, tested in
  `crates/turso/tests/it/vdbe.rs`). Programs with no SQL equivalent (e.g.
  semi-naive recursion) must check `schema_version` themselves. Cache
  programs keyed by (query, schema generation) and recompile on a change to
  stay on bytecode.
- Resolve root pages and index column layouts from `with_schema`.
- Fall back to SQL per query for anything it does not support yet. FTS and
  vector index methods are reachable only through Turso's planner shapes,
  so fulltext/vector clauses stay on SQL (or become an SQL-planned subquery
  feeding the bytecode plan) until Turso exposes index-method cursors.
- Writes (transactor) stay on SQL.

Guarding against silent behaviour changes on a pin bump (e.g. the `Insert`
flag inversion below): a differential harness running every query through
both paths, asserting equal results, plus diffing our emitted programs
against Turso's own `EXPLAIN` output for the same SQL.

Background findings (Turso `main` at 6f2c88f, before the decision):
- **Possible:** `turso_core` exports `ProgramBuilder`, `Insn`, `Program`
  and `Statement::new(program, conn, pager, …)`.
- **What bytecode would bypass:** the optimizer (DP join order, hash joins,
  subquery unnesting, partial-index and index-method selection: **FTS and
  vector index methods are reachable only through planner patterns**),
  transaction/schema-cookie emission, automatic re-prepare on schema change,
  `EXPLAIN QUERY PLAN`, and materialized views (defined by SQL).
- **Instability:** `core/vdbe/insn.rs` changed in 130 commits in the last 6
  months: 202 → 229 opcodes (32 added, 5 removed: `ArraySlice`, `CollSeq`,
  `HashResetMatched`, `MakeArrayDynamic`, `RegCopyOffset`), and 51 existing
  opcodes had their fields changed (e.g. `Eq`..`Ge` collation became
  mandatory; `Next`/`Prev` gained `fullscan`/`is_index`; `SeekGE`/`SeekLE`
  gained `null_matching_mask`; `AggStep`/`SorterOpen` boxed). Behaviour also
  changes under unchanged fields: `Insert`'s `SKIP_LAST_ROWID` flag was
  inverted to `SET_LAST_ROWID` (af8fd3fb50), so an old hand-built `Insert`
  still compiles but stops setting `last_insert_rowid()`; `Compare` now
  applies a type's ordering to two integers, which it used to skip
  (2155118f59). There is no
  opcode ABI; `execute.rs` had 552 non-merge commits in the period. The AST
  (`ast/lib.rs`) changed in 27 commits, almost all additive.
- **Turso's own precedent:** the PostgreSQL frontend compiles queries to
  `turso_ast` and calls `Connection::prepare_translated_cmd`; it emits raw
  `Insn`s only for internal catalog-table writes.
- **Payoff is small:** a 4-way mentat join on 20k entities (release build):
  prepare (parse + plan + emit) 89 µs vs prepare + run 1.58 ms. Skipping
  parse alone saves a fraction of the 89 µs; a statement cache removes all
  of it for repeated queries.

Tasks, in order:
- [ ] Planner: full plan in `docs/datalog-planner.md` (lowers
      straight from the algebrizer's `AlgebraicQuery`, sharing the
      projector's column layout and the SQL text; lives in `crates/turso`,
      no separate crate; milestones M0–M7).
      Next: M0 (`SelectRunner` hook, path switch, harness, parameter
      tests), then M1 conjunctive queries.
- [ ] Differential harness: extend the 23-query end-to-end test to run
      every query through both paths, and diff our opcodes against Turso's
      `EXPLAIN`. The spike (`crates/turso/src/vdbe.rs`) skips the `Affinity`
      Turso emits before an inner seek; its keys are integers.
- [ ] Program cache keyed by schema generation; recompile on cookie change
      (correctness is already covered by the SQL fallback above; this
      keeps the query on bytecode). Store `Arc<PreparedProgram>` and rebuild
      with `Program::from_prepared`; test reuse across writes and a
      `PrepareContext` generation change. Note: under MVCC a checkpoint can
      move btree roots without bumping the schema version, so a cookie-keyed
      cache would read stale roots (MVCC is already excluded by
      materialized views).
- [ ] Joins on a value (ref) column, constant values (avet partial index),
      type-tag checks, predicates, `not`/`or`, then aggregates; mirror
      Turso's `EXPLAIN` for each and add it to the differential test.
- [ ] Correctness parity first. Then planner wins: per-attribute
      statistics, join order beyond 12 clauses, semi-naive recursion,
      later worst-case optimal joins.
- [ ] Statement cache in `TursoConn` for the SQL path.
- [ ] Investigate the 1.58 ms run time of the point-lookup join (expected
      ~10–100 µs) with `EXPLAIN QUERY PLAN FORMAT=JSON` and `ANALYZE`;
      it is the baseline the bytecode planner has to beat.

### 3.10 Browser build (pure wasm) — started 2026-12-11

`wasm32-unknown-unknown`, no C: the engine crates build without rusqlite
(default-on `sqlite` feature in db, db-traits, sql, query-sql,
query-projector(-traits), query-pull(-traits), transaction, public-traits;
`default-features = false` plus forwarding between them), and the store is
`TursoStore`. `crates/wasm` exposes `Mentat { transact(edn), query(edn,
options) }` returning JSON; `web/` is the playground; `scripts/build-wasm.sh`
builds it; `ci.yml` `wasm` runs the Node tests and checks the browser tree has no
`-sys` crate.

- [ ] **Upstream:** at 0.9.0-pre.9 `Connection::create_temp_database`
      opens the temp database on a hard-coded `MemoryIO::new()`, so any
      `temp.` table panics in the browser. The store stages writes in
      ordinary tables there (`storing.rs`, `TEMP_TABLES`). Report it / pass
      the connection's IO through; then drop the switch.
- [ ] Persistence, real form: replay grows with history and localStorage
      caps at ~5 MB. OPFS-backed IO (Turso's own browser package has one)
      to keep the database file itself.
- [ ] Size: 11.2 MB raw, 3.6 MB `gzip -9` (`wasm-release`, opt-level s,
      function names stripped by the build script; 13.0 MB / 4.1 MB with
      names). Code is 9.1 MB, three quarters of it turso_core and the std
      generics it instantiates; mentat is ~0.45 MB. Try `wasm-opt -Oz` (the build script
      runs it when installed) and dropping unused turso_core features.
- [ ] Run in a Web Worker so a long query doesn't freeze the page.
- [ ] Fulltext in the browser: Turso's `fts` feature needs tantivy, which is
      not built for wasm here.

### 3.9 Retire the rusqlite backend (only after 3.7 is green)

- [ ] Criteria: every embedded integration suite passes on Turso; scale
      benchmarks within an agreed margin of rusqlite; at least one release
      with Turso as the default.
- [ ] Remove the rusqlite paths. Turn `crates/sqlite/*`
      into an engine-neutral `crates/engine/*` (algebrizer, projector,
      query-sql, transactor) with Turso as its only storage.
- [ ] Once Turso is the only storage, update the README, mdBook,
      `deny.toml`, the CI and release workflows and the Nix flake.
- [ ] CLI features missing on Turso (each fails with a clear error):
  - [ ] `.query_prepared`, `.cache`, `.tune`: §3.5 (prepared queries,
        attribute cache, schema-driven and adaptive indexes).
  - [ ] Fulltext: §3.6. `tests/batch.rs::test_seattle_script_fixture` is
        `#[ignore]`d until then (`cities.schema` uses `:db/fulltext`).
  - [ ] `.eval` and transaction functions (`:db/fn`): mino runs on the
        rusqlite `Store` only; needs a script backend on `TursoStore`.
  - [ ] `.open_encrypted`: SQLCipher is gone; Turso has its own encryption.
- [ ] Nix flake: run `nix flake update rust-overlay`, set Rust to 1.100.1,
      and check `nix build .#mentat-cli` (not run since OpenSSL, zlib and
      pkg-config were taken out). Needs a machine with Nix.
