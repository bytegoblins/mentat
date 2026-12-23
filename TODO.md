# TODO

Direction (2026-12-11): build a **Turso** backend
([tursodatabase/turso](https://github.com/tursodatabase/turso), the Rust
rewrite of SQLite), then **remove the PostgreSQL, DuckDB and SQLite
(rusqlite) backends** once it is stable. Prioritise work in the shared front
end (`edn`, `core`, algebrizer, projector) and the Turso backend. Skip fixes
that only matter to backends being removed.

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
measurements: `research_notes/minimal-datalog-on-turso.md`. Property tests:
`crates/datalog-ephyra/README.md`.

Built: facts, keys, rules, `not`, sums and counts, recursion with
`merge min/max`, paths (`parent+`, `parent*`), history with `as of`,
updates and deletes, existing SQLite tables, `frozen` and `.store`.

Housekeeping:
- [ ] Commit it: the crate, `crates/datalog-ephyra`, the research notes and
      `crates/turso/examples` are all untracked so far.
- [ ] CI: a job for `cargo test -p mentat_datalog` and `make test-ephyra`.
      Neither runs today, and a plain `cargo test` skips both.
- [ ] Trim `target/` (8.6 GB on 2026-12-23, of which `target/ephyra` 0.9).

Features, in the suggested order:
- [ ] **Stored results that follow changes.** `.store` needs `frozen` facts
      today. Start with insertions; deletes need counts or a recompute.
- [ ] **Fulltext columns** (a hard requirement above).
- [ ] **Import a database with its history**, from a `datoms` store.
- [ ] **Richer paths**: alternatives (`a|b`) and inverses inside a path.
- [ ] **Rules that add to a stored relation**, next to its facts.
- [ ] **Lookup by several keys, then pull.** Temporary ids only if missed.

Speed:
- [ ] Connected components with union-find: 9.6 s through `merge min` on
      100k nodes and 300k edges.
- [ ] Count the starts before recursing from them: with 900 of 999 starts
      wanted, going from each takes 5.0 s against 3.6 s for everything.
- [ ] Choose indexes from the rules for joins outside recursion. Only keys,
      whole rows, references and recursive joins get one now.
- [ ] Store check on opening: 134 ms to hash the Pokédex's 624,000 rows.
- [ ] `as of` copies each relation changed since. The cost grows with the
      relation, not with the change.

Testing gaps:
- [ ] Not covered by the property tests: large ints together with reals,
      reals that need rounding, others altering a table while it is open,
      endless rules, and large data.

Paused: the bytecode planner (§3.8a), until this engine is fleshed out.

---

## 1. Fix now (shared engine; the Turso backend inherits these)

- [x] **Drop unused deps from `mentat_public_traits`.** `tokio` (features
      `full`), `http` and the optional `hyper` are never used
      (`crates/sqlite/public-traits/Cargo.toml`). It is the only path by which
      tokio reaches `mentatdb`. Done 2026-12-11.
- [ ] **H1: temporal queries on fulltext attributes.** As-of, since and
      history patterns go to `transactions` (`query-algebrizer/src/clauses/pattern.rs:727`,
      `apply_history_pattern`), which never joins `fulltext_values`.
      Results: `BadSQLValuePair(Integer(n), 10)` errors, and as-of lookup by
      string value silently returns `[]`. Add regression tests for:
      as-of / since / history on a fulltext attribute, and as-of by value.
      (On Turso, design the fulltext storage so this can't happen; see 3.5.)
- [x] **H2: `:offset` is parsed and ignored.** Fixed 2026-12-11 in the
      shared compiler: `AlgebraicQuery.offset` (an `:in` variable is checked
      and substituted; negative is an error), `SelectQuery.offset` rendered as
      `LIMIT -1 OFFSET n`. With an
      offset the query keeps DISTINCT, including scalar/tuple finds and
      `:limit 1`, so skipped rows are distinct results. A fully bound query
      with an offset returns nothing. Tests: `query-projector/tests/
      translate.rs` (`test_offset*`), `mentat/tests/it/offset.rs`. The PG
      extension has its own compiler and pagination and is untouched.
- [ ] **M1: `get-else` on a ref attribute** fails with
      `ProjectorError(UnboundVariable("?m"))` (`where_fn_desugar.rs:103`).
      Coerce the default to a ref, or return a clear type error.
- [ ] **M3: rules.**
  - [x] Multi-clause rules expand to `or-join` on the invocation's
        arguments (2026-12-11).
  - [x] Recursive rules compile to `WITH RECURSIVE` (2026-12-11,
        `query-algebrizer/src/clauses/rules.rs`): a computed table whose
        arms are closed CCs, with type tag columns when a column's type
        isn't fixed. Tested on SQLite (`mentat/tests/it/recursive_rules.rs`) and
        Turso (`compiler_end_to_end_matches_rusqlite`). Clear errors for
        mutual recursion, two self-calls in a clause, a self-call inside
        `or`/`not`, constant arguments, and a column holding both longs and
        doubles (so a rule over `[?e ?a ?v]` with an unknown attribute is
        refused).
  - [ ] Performance: the whole closure is computed on every call, and
        bindings (`:in ?root`, joins) filter it afterwards. Push bound
        arguments into the base arm (magic sets), at least for the common
        "first argument bound" case.
  - [ ] Constant arguments to rules (`(anc :alice ?d)`) and `_`.
  - [ ] Accept `:in $ %`. Make the gensym counter per-query (non-recursive
        rule expansion still uses a global one, so their SQL text varies
        between runs).
- [x] **Transactor: large transactions were quadratic.** `Tx::check_unique_values`
      scanned every entity of a unique attribute for each value it checked
      (`crates/sqlite/db/src/tx.rs`). Now one index per attribute; same
      conflict and error message (asserted in `mentat/tests/it/unique_move.rs`).
      Fixed 2026-12-19. A 387k-datom transaction (a PokeAPI learnset
      subset): 183 s -> 13.5 s; the Pokédex page's load in wasm 4.6 -> 3.3 s.
      The profile is now flat and mostly Turso executing the transactor's
      SQL (btree seeks, record building, statement preparation), so L1 and
      §3.2's statement cache are the next lever. std `BTreeMap` no longer
      shows in it (relevant to swapping in `bbtree`: not worth it yet).
- [x] **Turso: lookup-ref resolution scanned whole attributes.**
      `TursoStoring::resolve_avs` joins a `VALUES` list to `datoms`; Turso's
      planner (0.9.0-pre.9) skipped the partial `idx_datoms_avet` and sought
      `idx_datoms_aevt` on `a` alone, so each lookup walked every datom of
      the attribute. Now `INDEXED BY idx_datoms_avet`. Fixed 2026-12-19:
      the Pokédex load in 33 lookup-ref transactions 28.1 s -> 1.98 s (it was
      93% of the profile); query results unchanged. Worth an upstream
      report: the same predicate without the join does pick AVET.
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
- [x] **Query SQL states the partial-index terms on Turso.** The schema's
      `idx_datoms_avet` / `idx_datoms_vaet` are partial (`WHERE index_avet
      IS NOT 0` / `index_vaet`) and no query SQL ever stated those terms
      (Mozilla's too), so no query could use them. Now, for `Dialect::Turso`
      only, a pattern on an indexed (AVET, plus its `value_type_tag`) or ref
      (VAET) attribute whose value is a constant or input states them
      (`translate::index_hint_constraints`, `Constraint::IndexHint`). Safe:
      each datom's flags follow its attribute (checked on the Pokédex, SV
      and 2018 fixture stores). 2026-12-19, measured with `.explain_analyze`
      on the 20 Pokédex presets: same rows; `[?p :pokemon/identifier
      "pikachu"]` 193 rows read -> 0; no preset reads more. Not for SQLite:
      its covering `idx_auto_avet_<a>` already serves these, and the terms
      made it pick the non-covering partial index (more VM steps).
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
- [x] **Don't port `idx_auto_avet_<a>` to Turso** (measured 2026-12-19,
      22 indexes on the attributes the benchmark queries use, +54 MB on a
      562 MB store). Without ANALYZE, Turso walked a whole per-attribute
      index inside every loop instead of seeking AEVT by entity: Q1a, Q1b,
      Q1c over 150 s (from 0.8 s, 85 s, 0.4 s); C1 read 872 rows instead
      of 0. With ANALYZE (Turso 0.9.0-pre.9 reads `sqlite_stat1`): Q3
      0.17 s -> over 150 s, C2 1.18 -> 1.40 s, Q2 74 s, and a one-row
      `[?p :pokemon/id 25] [?pm :pokemon-moves/pokemon ?p]` became a full
      table scan. On SQLite the index exists mostly to work around the two
      items above. `[?p :pokemon/name "Charizard"]` (not `:db/index`) still
      reads all 1,025 names; the statistics above let the order put it
      last instead.
- [ ] **ANALYZE on Turso is misleading for `datoms`.** `sqlite_stat1` keeps
      averages over all attributes (AEVT: 40,614 rows per attribute; real
      sizes 9 to 665,810). Mentat's own per-attribute statistics replace it;
      don't run ANALYZE on stores until the order above exists, and maybe
      report the full-scan choice upstream.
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

- [x] Move shared deps to `[workspace.dependencies]` inheritance. Done
      2026-12-19 for third-party deps used by two or more crates (17
      crates); Cargo.lock and the resolved features were unchanged.
      Internal path deps still repeat `path` + `version = "=1.22.0"`.
- [x] `deny.toml`: `multiple-versions = "warn"` with a skip list
      (skip-trees for `linefeed` and `turso_core`, plus the Windows,
      hashbrown/foldhash and syn 2 duplicates); `unknown-git = "deny"`.
      Done 2026-12-19. Not yet run through cargo-deny locally.
- [x] Replace `lazy_static` with `std::sync::LazyLock`. Done 2026-12-19;
      lazy_static is left only as a transitive dependency of turso_core.
- [~] Promote `unwrap_used` / `expect_used` / `panic` lints to `warn`.
      Done 2026-12-19 at workspace level, with test code exempted
      (`clippy.toml`). Fixed the few sites in core-traits,
      query-projector-traits, query-pull and turso. Still open:
  - [ ] Clear the crate-level `#![allow]`s (counts of non-test sites):
        script 143, db 44, query-algebrizer 36, query-projector 34,
        edn 14. Then promote the lints to `deny`.
  - [ ] Opt the remaining library crates into `[lints] workspace = true`:
        mentat, public-traits, query-sql, sql, sql-traits, transaction
        (also cli and mino).
  - [x] Removed `#![allow(dead_code)]` from `db/src/tx.rs` and the one
        dead method it hid (`Tx::transact_simple_terms`).
- [x] Unused dependencies. `cargo machete` is not installed, so this used
      rustc's `unused_crate_dependencies` lint (default features, plus
      `mino`), 2026-12-19. Removed: cli `bytes`, `hex`; mentat
      `mentat_query_sql`, `time`; transaction `mentat_query_sql`; script
      `core_traits`. Moved to dev-dependencies: mentat `chrono` (since
      replaced by `jiff`), `uuid`,
      `db_traits`; cli `tempfile`. mentat's `serde_json` is now optional,
      enabled by `mino`. query-pull's `rusqlite` is used.
- [x] CLI: replaced `linefeed` with `rustyline` 15 (the editor Turso's
      own shell uses) and `termion` with `nu-ansi-term` (already in the
      tree) and `std::io::IsTerminal`, 2026-12-19. Removed from the lock:
      linefeed, mortal, smallstr, terminfo, termion. Dropped the
      RUSTSEC-2026-0215 ignore, the `linefeed` skip-tree and the WTFPL
      licence (terminfo only) from `deny.toml`.
- [x] chrono → `jiff` migration (#433), 2026-12-19. `jiff` 1.x rather than
      `time`: semver-stable, proper time zone support for later query
      functions. Breaking: `TypedValue::Instant`, `TxReport.tx_instant` and
      `Binding::into_instant` now carry `jiff::Timestamp` (re-exported as
      `mentat::Timestamp`); `DateTime`/`Utc` and the `FromMicros`/`ToMicros`/
      `FromMillis`/`ToMillis` traits are gone; `TypedValue::instant(micros)`
      returns `Option`; `QueryBuilder::bind_instant` takes a `Timestamp`
      (`bind_date_time` removed). `edn::format_instant` prints instants as
      `#inst` does, so JSON output (ext, wasm) and mino instants now end in
      `Z` instead of `+00:00`. Default features off, so no time zone
      database is bundled; `mentat_wasm` turns on `js` for the browser
      clock (+167 KB release wasm, +44 KB gzipped). The rusqlite build no
      longer has chrono at all. Turso still requires chrono, so the
      RUSTSEC-2026-0543 ignore stays until Turso drops it. Kept from chrono:
      instants round down to microseconds (`edn::instant_micros`; Jiff's
      own `as_microsecond` rounds toward zero, which differs before 1970),
      and `#inst` keeps the first nine fractional digits of a longer
      fraction. Changed: Jiff covers years -9999..=9999 only, so a stored
      instant outside that range now fails to load (`BadSQLValuePair`).
- [x] FFI string arguments: moot, the C FFI was removed (see §3.9).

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

### 3.0 Spike (done 2026-12-11; results in `docs/turso-backend.md` §1)

- [x] **Which API:** `turso_core` (synchronous `Statement::step()` returning
      `Row / IO / Done / Busy`; drive `io.step()` on `IO`) or the `turso`
      binding (async, tokio). Recommendation: `turso_core`, because mentat's
      API is synchronous and this avoids pulling tokio back in.
- [x] **Version pinning:** only pre-releases are published
      (`turso_core = "0.9.0-pre.9"`, 2026-12). Pin `=` exactly. Wrap every
      call in one module so API churn stays local.
- [x] **Temp tables:** the transactor stages writes in
      `temp.exact_searches`, `temp.inexact_searches` and `temp.search_results`.
      Turso's COMPAT says schema-qualified names (`schema.table`) are
      partial. Test whether `CREATE TEMP TABLE` and `temp.x` work. If not,
      use ordinary per-connection scratch tables (as the DuckDB store did) and clear
      them at tx start.
- [x] **Run the probe queries** from the review (joins, `not`, `or-join`,
      aggregates, `VALUES` inputs, `typeof`, correlated `NOT EXISTS`, bare
      column with `max()` for `(the ?x)`) directly on Turso. Compare plans
      with `EXPLAIN QUERY PLAN`.
- [x] Confirm that partial indexes with `WHERE a = <const>` are chosen by
      Turso's planner (`idx_auto_avet_{a}`).
- [x] Real compiler end to end on Turso: 23 queries agree with rusqlite
      (`crates/turso/tests/it/spike.rs::compiler_end_to_end_matches_rusqlite`).
- [ ] `cfg_block` 0.1.1 (turso dep) is Apache-2.0 via `license-file`, not an
      SPDX `license` field. If `cargo deny` can't detect it, add a
      `[[licenses.clarify]]` entry for it in `deny.toml`.
- [x] **Finding: Turso cannot open existing rusqlite stores** (FTS4 vtable in
      the schema). No export/import needed (user, 2026-12-19): existing
      stores are not carried over.
- [ ] Non-blocking design: see `docs/turso-backend.md` §3 (blocking
      transactor on a writer actor; non-blocking query cursors and
      subscriptions; an `IoReactor` thread for `UringIO`; no tokio).

### 3.1 Crate skeleton

- [x] `crates/turso/store` (`mentat_turso_store`), depending on `edn`,
      `core`, `core-traits`, `mentat_db`, algebrizer, projector, pull, `sql`,
      `transaction`. Done as `crates/turso` (`mentat_turso`, store in
      `src/store/`), a workspace member.
- [ ] Add `crates/turso` and `crates/wasm` to the workspace default members
      (today a plain `cargo test` skips them; CI runs them with `-p`).
- [ ] `Dialect::Turso` in `sql-traits`. Start identical to `Sqlite`; diverge
      where Turso lacks or adds features.

### 3.2 `SqlConn` over `turso_core::Connection` (blocking driver done: `crates/turso/src/conn.rs`)

- [x] Map `SqlValue` ↔ `turso_core::Value` (Null, Integer, Real, Text, Blob):
      `crates/turso/src/conn.rs`.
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

- [x] Port `crates/duckdb/store/src/storing.rs` (458 lines), with SQLite
      syntax instead of DuckDB's (2026-12-11: `crates/turso/src/store/`,
      over `SqlConn`, no rusqlite). Gate: `crates/turso/tests/it/store.rs`
      transacts the same data into rusqlite and Turso and compares datoms,
      log, ids, tempids, schema and 11 queries.
- [x] Respect `max_variables()` when chunking `VALUES` lists.
- [ ] Run `crates/sqlite/db` transactor unit tests against it.

### 3.5 Store and Conn

- [ ] `TursoStore` with `open(path)`, `transact`, `q_once`, `q_once_as_of`,
      `q_once_since`, `pull`, `pull_as_of`, `q_explain`, mirroring
      `mentat::Store`. Started 2026-12-11: `open`, `open_in_memory`,
      `transact`, `q_once`, `q_once_as_of`, `q_temporal` (pull works inside
      queries), `q_explain` (2026-12-19). Missing: `pull` entry points, the attribute
      cache, tx observers, transaction functions, fulltext (refused with an
      error). Not schema-driven `idx_auto_avet_*`: measured worse on Turso
      (§1).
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
- [ ] CI job for the Turso backend. Turso's toolchain is 1.88, ours is
      1.90+, so check that `turso_core` builds on our MSRV.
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
  carries the compiler's equivalent SQL (correct fallback, see the spike
  finding below). Cache programs keyed by (query, schema generation) and
  recompile on a change to stay on bytecode.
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
- [x] Spike (a) and (b), done 2026-12-11: `crates/turso/src/vdbe.rs`
      (`ChainPlan`: nested-loop chain of aevt lookups joined on entity,
      optional `HashDistinct`) and `tests/it/vdbe.rs`. Six shapes (single
      pattern, 2-way join, 4-way star, no-DISTINCT, empty, empty inner loop)
      return the same rows as the equivalent SQL. Programs are modelled
      on Turso's `EXPLAIN` of that SQL (`prologue`/`begin_read_operation`/
      `epilogue` emit `Init`, `Transaction` with the cookie, `Halt`), not
      yet diffed against it; Turso also emits `Affinity` before an inner
      seek, which the spike skips (keys are integers). Add an automatic
      opcode diff to the harness. Tests compile programs with an
      unparseable SQL text (`NO_FALLBACK`), so a silent re-prepare to SQL
      cannot make a comparison pass.
      Finding: a program whose schema cookie is stale makes Turso
      re-prepare from the program's SQL text (`build(conn, _, sql)`), so
      each program carries the SQL the Datalog compiler emits for the same
      query, and a stale program falls back to the SQL path with correct
      rows (tested). Programs without an SQL equivalent (e.g. semi-naive
      recursion) must check `schema_version` themselves before running.
- [ ] Planner: full plan in `docs/datalog-planner.md` (lowers
      straight from the algebrizer's `AlgebraicQuery`, sharing the
      projector's column layout and the SQL text; lives in `crates/turso`,
      no separate crate; milestones M0–M7).
      Next: M0 (`SelectRunner` hook, path switch, harness, parameter
      tests), then M1 conjunctive queries.
- [ ] Differential harness: extend the 23-query end-to-end test to run
      every query through both paths.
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

### 3.10 Browser build (pure wasm, GitHub Pages) — started 2026-12-11

`wasm32-unknown-unknown`, no C: the engine crates build without rusqlite
(default-on `sqlite` feature in db, db-traits, sql, query-sql,
query-projector(-traits), query-pull(-traits), transaction, public-traits;
`default-features = false` plus forwarding between them), and the store is
`TursoStore`. `crates/wasm` exposes `Mentat { transact(edn), query(edn,
options) }` returning JSON; `web/` is the playground; `scripts/build-wasm.sh`
builds it; `docs.yml` deploys it at `/playground/` beside the book;
`ci.yml` `test-wasm` runs the Node tests and checks the browser tree has no
`-sys` crate.

- [x] Runtime spike in Node: SQL, `WITH RECURSIVE`, a raw VDBE program.
- [x] Turso's `MemoryIO` reads `std::time` (panics on this target): in-memory
      databases there use `JsClockMemoryIO` (`crates/turso/src/wasm_io.rs`).
- [ ] **Upstream:** at 0.9.0-pre.9 `Connection::create_temp_database`
      opens the temp database on a hard-coded `MemoryIO::new()`, so any
      `temp.` table panics in the browser. The store stages writes in
      ordinary tables there (`storing.rs`, `TEMP_TABLES`). Report it / pass
      the connection's IO through; then drop the switch.
- [x] Persistence, simple form: the playground keeps its transactions (EDN,
      label, instant) in localStorage and replays them on load with
      `Mentat::replay`, which pins `:db/txInstant`. Tx ids, entids and as-of
      come back the same; only the bootstrap tx's instant differs. Reset
      button; a log that fails to replay falls back to the samples.
- [ ] Persistence, real form: replay grows with history and localStorage
      caps at ~5 MB. OPFS-backed IO (Turso's own browser package has one)
      to keep the database file itself.
- [x] No C in the browser build: Turso's `aegis` links a prebuilt C
      `libaegis.a` on wasm32 unless `pure-rust-crypto` is on; it is, for the
      browser target only (`crates/turso/Cargo.toml`). The CI check only looks
      for `-sys` crates, so it would not have caught this.
- [ ] Size: 11.2 MB raw, 3.6 MB `gzip -9` (`wasm-release`, opt-level s,
      function names stripped by the build script; 13.0 MB / 4.1 MB with
      names). Code is 9.1 MB, three quarters of it turso_core and the std
      generics it instantiates; mentat is ~0.45 MB. Try `wasm-opt -Oz` (the build script
      runs it when installed) and dropping unused turso_core features.
- [ ] Run in a Web Worker so a long query doesn't freeze the page.
- [ ] Fulltext in the browser: Turso's `fts` feature needs tantivy, which is
      not built for wasm here.
- [ ] Enable Pages on the GitHub mirror (Settings → Pages → Source: GitHub
      Actions) and set the repo variable `PAGES_ENABLED=true`.

### 3.9 Retire the other backends (only after 3.7 is green)

- [ ] Criteria: every embedded integration suite passes on Turso; scale
      benchmarks within an agreed margin of rusqlite; at least one release
      with Turso as the default.
- [x] **Postgres removed 2026-12-12** (the user waived the "after 3.7" gate
      for it): `crates/pg/*` (pg_mentat, and mentatd, the Datomic HTTP server,
      which was Postgres-backed), `scripts/pg`, `benchmarks/scale/pgbench`,
      `docker/`, the root `Dockerfile`, `demo.sql`, `META.json` (PGXN),
      `Trunk.toml`, `ci/announce.sh`; the pg CI jobs and workflows
      (installcheck, docker-test, nix-test), the PGXN/announce release jobs,
      the flake's pg outputs, the Makefile's pg targets, the pgrx advisory
      ignore. All recoverable from git (last commit with them: fdf22983).
      Leftovers done 2026-12-19: the scale suite's pg target (`run.sh`,
      `bench.py`, `gen.py`, `ec2/`, README) and the pg-only
      `benchmarks/phase2` harness (its schema and generator constants moved
      into `benchmarks/scale`; xs run passes, dataset byte-identical).
      Comments that spoke of pg_mentat as a live backend or pointed at its
      files were rewritten; past-tense notes ("ported from pg_mentat",
      "before 1.18.0 pg …") stay as history, as do design docs, CHANGELOG,
      `benchmarks/results/` and `docs/benchmarks/phase2.md`. Still open: the
      `:db.error/txfn-depth` message (`crates/script/src/txfn.rs`) still
      names `mentat.txfn_max_depth on PostgreSQL` (a runtime string, not a
      comment).
- [x] **DuckDB removed 2026-12-12** (gate waived, as for Postgres):
      `crates/duckdb` (the extension, `mentat_duckdb_store` and its test
      harness, the extension-ci-tools submodule, the community-extensions
      descriptor), `scripts/duckdb-clis.sh`, the test-duckdb CI jobs, the
      DuckDB release and registry-PR jobs, the Makefile's registry targets;
      in the shared compiler, `Dialect::DuckDb` and every DuckDB branch
      (`query-sql`, `sql`, `query-pull`), `query-sql/src/fts.rs` and
      `fts_unicode61.rs` (the DuckDB FTS4 emulation), and the DuckDB-only
      `SqlConn::use_schema` / `home_catalog`. Cargo.lock: 505 → 436 packages.
      Recoverable from git at fdf22983. The scale suite's duckdb and
      duckdb-quack targets were removed 2026-12-19.
- [x] **Docs rewritten 2026-12-12** for the embedded store: README,
      `docs/README.md`, the mdBook (Postgres-only pages, the cookbook, SQL
      function / GUC / multi-tenancy / operations / mentatd references
      removed; introduction, getting started, architecture, contributing,
      pull, time travel, schema, scripting and Datomic compatibility
      rewritten and checked against the CLI), `docs/INTEGRATIONS.md` and
      `docs/registry-publishing.md` removed.
- [ ] Remove `crates/sqlite/ext` and the rusqlite paths. Turn `crates/sqlite/*`
      into an engine-neutral `crates/engine/*` (algebrizer, projector,
      query-sql, transactor) with Turso as its only storage.
- [ ] Once Turso is the only storage, update the README, mdBook,
      `deny.toml`, CI workflows, the Nix flake and the release workflow
      again. (Checked 2026-12-19 against today's tree: no pg/duckdb jobs or
      outputs left; the Forgejo gate gained `test-turso`, since
      `mentat_turso` is not a default member; the Makefile's maintenance
      globs now reach `crates/sqlite/*`.)
- [x] **C FFI removed 2026-12-19** (user: not needed for now):
      `crates/sqlite/ffi`, the test-ffi CI jobs (GitHub and Forgejo),
      `scripts/{android_build,ios_build,test-ios}.sh`, and its mentions in
      the README and the mdBook. Recoverable from git (last commit with it:
      fdf22983). `TypedValue`/`Binding::into_*_c_string` in core-traits
      served only the FFI; they stay for now because they are public API.
- [~] **CLI ported to Turso 2026-12-19** (kept): `mentat_cli` runs on
      `TursoStore`, with no rusqlite (`cargo tree -p mentat_cli -i rusqlite`
      finds nothing); the `bundled_sqlite3`, `sqlcipher` and `mino`
      features and the `-k` flag are gone; `publish = false` (it ships as a
      release binary; `mentat_turso` is unpublished). The release job no
      longer installs libsqlite3-dev / libssl-dev. Missing on Turso, each a
      clear error that fails batch mode, waiting on:
  - [x] `.explain_query` (`.eq`) and new `.explain_analyze` (`.ea`):
        `mentat_transaction::query::q_explain_on` over `&dyn SqlConn`
        (SQL, args, `EXPLAIN QUERY PLAN`; with analyze one run's time and
        the engine's counters via `SqlConn::query_named_stats`), 2026-12-19.
  - [ ] `.query_prepared`, `.cache`, `.tune`: §3.5 (prepared queries,
        attribute cache, schema-driven and adaptive indexes).
  - [ ] Fulltext: §3.6. `tests/batch.rs::test_seattle_script_fixture` is
        `#[ignore]`d until then (`cities.schema` uses `:db/fulltext`).
  - [ ] `.eval` and transaction functions (`:db/fn`): mino runs on the
        rusqlite `Store` only; needs a script backend on `TursoStore`.
  - [ ] `.open_encrypted`: SQLCipher is gone; Turso has its own encryption.
  - [ ] Store files written by the SQLite backend don't open (FTS4), as
        noted in §3.0; the CLI says so.
  - [ ] `nix build .#mentat-cli` not run (no nix locally); the flake's
        `openssl`/`zlib` build inputs are probably no longer needed by it.
