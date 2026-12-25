# Turso backend: design notes

Status: spike (`crates/turso`, `mentat_turso`; the connection is in `crates/turso-conn`). Task list: `TODO.md` §3.
Turso studied at `tursodatabase/turso@6f2c88f` (2026-12-10); crates pinned at
`turso_core = "=0.9.0-pre.9"`, `turso_sqlite = "=0.9.0-pre.9"`.

## 1. What the spike established

`crates/turso-conn/tests/it/spike.rs` and `crates/turso/tests/it/compiler.rs` (run with `--nocapture` for the report):

| Question | Answer |
|---|---|
| `SqlConn` over `turso_core` | Works: positional and `$name` parameters, all five value classes, `typeof` keeps 2.0 as `real` (mentat's long/double split needs this). |
| mentat V1–V3 schema | Everything but three statements runs as-is, including every partial index, the `transactions` view and the double-quoted `parts` view. |
| Fails | `CREATE VIRTUAL TABLE … USING FTS4` ("no such module"), `PRAGMA data_version`, `INSTEAD OF` triggers ("not supported yet"). |
| Temp tables (transactor staging) | `temp.x`, `CREATE TEMP TABLE`, temp unique indexes and `DROP` all work. |
| **Real compiler, end to end** | `compiler_end_to_end_matches_rusqlite`: rows written by the rusqlite transactor copied into Turso; 23 queries through `q_once_on` (joins, not/not-join, or/or-join, get-else, missing?, rules, aggregates incl. `(the ?x)` and `:with`, history, as-of, `VALUES` inputs, pull) give exactly the rusqlite engine's results. |
| Planner | Uses mentat's EAVT/AEVT indexes and the partial `idx_auto_avet_{a}` (`WHERE a = <const>`), including as the seed of joins and `NOT EXISTS` probes. |
| Hand-written SQL samples | All run with correct results: backtick identifiers, self-joins, correlated `NOT EXISTS`, `UNION` subqueries, `VALUES` inputs, nested aggregates with the `IS NOT NULL` wrapper, `count(DISTINCT(x))`, bare column with `max` (`(the ?x)`), `substr` string match, `LIMIT -1 OFFSET`, `WITH RECURSIVE`. |
| Materialized views | Join, `NOT EXISTS`, scalar aggregate and grouped `count(DISTINCT)` views over `datoms` are created and stay correct after insert + delete. |
| Opening an existing rusqlite store | **Fails**: the FTS4 virtual table in its schema cannot be loaded. Not needed: existing stores are not carried over (§7). |

## 2. Turso's execution and IO model (what is really non-blocking)

- **The VM never parks waiting for IO.** (With `UnixIO` the syscall itself still runs inside `step()`; see below.) `Statement::step()` returns `Row`, `Done`,
  `IO`, `Yield`, `Sleep { duration }`, `Busy` or `Interrupt`. On `IO` the
  program counter and every B-tree/pager state machine are saved; stepping
  again resumes. Storage code returns `IOResult::{Done, IO(completions)}`
  throughout, so this holds below the VM too.
- **`IO::step()` is the pump, and it blocks.** It waits for and processes
  completions. With `UringIO` the leader thread sits in
  `io_uring_submit_and_wait`; others return at once and wait on their
  completion's waker.
- **Not every backend is asynchronous.** `UnixIO` (the default
  `PlatformIO`) does `pread`/`pwrite` synchronously and completes the
  `Completion` at submission, so the thread still blocks inside the syscall.
  `MemoryIO` completes immediately. Genuine overlap needs `UringIO` (Linux,
  feature `io_uring`), `WindowsIOCP` (experimental) or OPFS in the browser.
- **Wakers.** `Statement::step_with_waker(&Waker)` registers the waker on
  the pending completions, so a future can return `Pending` and be woken
  when the IO lands. The official async binding (`turso` crate) does
  exactly that, but its `poll` also calls `io.step()` itself, so on io_uring
  the polling thread can end up blocked as the leader.
- **Busy is non-blocking too.** A busy handler produces
  `StepResult::Sleep { duration }` instead of sleeping in the engine.
- **Opening can be resumable:** `Database::open_async`, `connect_async`.
- **Concurrency unit = connection.** One transaction per connection;
  `Database` and `Connection` are `Send + Sync`. Concurrent writers need
  MVCC (`BEGIN CONCURRENT`, `DatabaseOpts::with_mvcc`), which today
  **excludes materialized views**.

## 3. What mentat makes blocking vs non-blocking

Principle: keep the existing synchronous API as a thin loop over a
resumable core, and add non-blocking entry points where a caller can do
something useful while IO is pending. Do not make the transactor
asynchronous internally.

| Operation | Mode | Why |
|---|---|---|
| `Store::open`, bootstrap, schema/partition load | Blocking (async later via `open_async`) | One-time, small. |
| `transact` (expand → resolve lookup refs → upsert generations → stage in temp tables → write → metadata) | **Blocking inside, on one writer.** Expose `transact_async` as a request to a dedicated writer thread (an actor that owns the write connection) and await its reply. | The transactor interleaves Rust logic with many statements and needs each result before the next. Making it a state machine is a large rewrite for little gain: without MVCC there is a single writer anyway. |
| `q_once`, `q_once_as_of/since`, `pull` (sync API) | Blocking | Embedded callers expect it; it is the current API. |
| **Query cursors** (`q_stream`), long scans, export | **Non-blocking**: a cursor whose `poll_next(cx)` steps with the waker and returns `Pending` on IO; rows stream instead of being collected. | Many concurrent reads on a few threads; cancel by dropping (`Statement::interrupt`). |
| Fulltext search (`fts_match` / `fts_score`) | Non-blocking cursor, like queries | Tantivy segments load through the same resumable cursor. |
| Materialized-view reads (`q_view`) | Non-blocking cursor | Same as queries. |
| Subscriptions (view deltas / CDC) | **Non-blocking by design**: a `Stream` woken after a commit that touches the view's sources. | Push-based; must never park a thread per subscriber. |
| Algebrize / project / pull assembly | CPU, synchronous | No IO. |

### Driver layering

```
            ┌─────────────────────────┐
            │ resumable core          │  poll_stmt(&mut Statement, Option<&Waker>)
            │ (one function)          │    -> Row | Done | Pending(IO) | Err
            └──────────┬──────────────┘
          ┌────────────┴─────────────┐
   blocking driver               async driver
   loop { Pending => io.step() } Future/Stream: Pending => return Pending,
   (today: TursoConn::drive)      woken by the completion; IO is pumped by
                                  an IoReactor thread per Database, so no
                                  task ever blocks as the io_uring leader.
```

- **No runtime dependency.** Expose `std::future::Future` / a `poll_next`
  stream; no tokio in the library (we just removed it from
  `public-traits`).
- **`IoReactor`.** One thread per `Database` that runs `io.step()` while
  completions are outstanding and parks otherwise. Only worth starting with
  `UringIO`. With `UnixIO` the async API still interleaves statements but
  each syscall blocks its caller, so document that and default to the
  blocking driver there.
- **Statement cache.** `turso_core` has no `prepare_cached`; keep our own
  per-connection LRU keyed by SQL (`reset()` + rebind), which also gives the
  plan reuse the rusqlite path never had (review L1).
- **Busy.** Honour `Sleep { duration }`: the blocking driver sleeps; the
  async driver arms a timer (runtime-agnostic: a waker parked on the reactor).

## 3a. Query compile target: own planner emitting VDBE bytecode

Decided 2026-12-11 (TODO.md §3.8a). Reads get a second compiler path:

```
ConjoiningClauses ──► planner IR ──┬──► SQL text ──► Turso parser/optimizer ──► Program
                                   └──► mentat planner ──► ProgramBuilder/Insn ──► Program
                                                    (per-query fallback to SQL)
```

- The SQL path stays until the bytecode planner covers a query shape with
  equal results; a capability check picks the path per query.
- Fulltext and vector clauses stay on SQL: Turso's index methods are only
  reachable through its planner's query shapes.
- Writes stay on SQL.
- Each program carries the SQL the Datalog compiler emits for the same
  query as its SQL text. Raw programs embed the schema cookie; when it is
  stale, Turso re-prepares the statement by parsing that SQL, so the query
  still returns correct rows from the SQL path (tested in
  `crates/turso-conn/tests/it/vdbe.rs`). Mentat caches programs by schema
  generation and recompiles on a change only to stay on bytecode.
- Building programs needs turso_core's `bench` feature (it only makes
  `vdbe::*`, including `ProgramBuilderOpts` and `NullMatchingMask`, public).
- Turso is pinned exactly. Each bump must pass the differential harness
  (every query through both paths) before landing, because opcode semantics
  can change without any change to the opcode's fields.

## 4. Schema changes for Turso

1. **Fulltext** (decided: Turso's built-in index only; see `TODO.md` §3.6
   and `crates/turso-conn/tests/it/fts.rs`). Replace FTS4 + view + `INSTEAD OF` triggers with a plain
   `fulltext_values (rowid INTEGER PRIMARY KEY, text TEXT NOT NULL UNIQUE,
   searchid INT)`, upserted with `INSERT … ON CONFLICT(text) DO UPDATE`, and
   `CREATE INDEX fulltext_idx ON fulltext_values USING fts (text)`
   (needs the `fts` cargo feature and `DatabaseOpts::with_index_method`).
   Rows are never deleted, so every temporal path can join them (fixes
   review H1 by construction). Search compiles to a hits subquery
   (`SELECT rowid, fts_score(text, $q) … WHERE fts_match(text, $q)`) joined
   to `datoms` on `v = rowid`: Turso materializes the hits once, and
   `fts_score` is only allowed in that single-table shape. The query string
   is tantivy syntax (no bare `prefix*`, no fuzzy, no regex).
2. **Cache invalidation.** No `PRAGMA data_version`: keep a
   `mentat_meta(generation)` row bumped in every commit and compare it before
   each query, or use `ConnectionHooks` for in-process connections.
3. **`parts` view.** Write single-quoted literals (works either way on Turso
   today; single quotes are correct SQL).

## 5. Incremental queries (materialized views)

Turso compiles a view's plan into a DBSP operator DAG (`Scan`, `Filter`,
`Project`, `Join`, `Aggregate`, `SetOp`) and maintains it in the same
transaction as its sources. Constraints that shape mentat's design
(`IVM_COMPAT.md`):

- **No bound parameters** in a view: add a compiler mode that inlines
  values as escaped literals (strings are `$v` parameters today).
- **No `VALUES`, `LIMIT`/`OFFSET`, `ORDER BY`** in the definition: collection
  inputs become `IN (…)` lists; limit/order apply when reading the view.
- **No bare columns outside `GROUP BY`**: `(the ?x)` cannot be materialized.
- **Correlated `NOT EXISTS`, `UNION`, self-joins, `DISTINCT`, grouped
  aggregates are supported** (and pass the spike).
- **Not with MVCC**: choose per store between concurrent writers and
  incremental views until Turso lifts this.
- **Hidden storage is versioned**: record each view's Datalog source so
  mentat can recreate it when Turso changes the format.
- Temporal (as-of/since) queries stay non-incremental.

## 6. Workspace and CI impact

- `crates/turso` is a workspace member but not a default member, so
  `cargo build`/`cargo test` at the root don't build it. `cargo test
  --workspace` and CI's `cargo clippy --workspace --exclude …` now compile
  `turso_core` (exclude `mentat_turso_conn` and `mentat_turso` there, or accept the build time).
- 76 new packages in `Cargo.lock`. All carry licences on `deny.toml`'s allow
  list except `cfg_block 0.1.1`, which is Apache-2.0 but declares it through
  `license-file` only; `cargo deny check` (not run: not installed) may need a
  `[[licenses.clarify]]` entry for it.

## 7. Migration

Turso cannot open existing mentat stores (FTS4). None is planned (decided
2026-12-19): existing rusqlite stores are not carried over to Turso, so there
is no exporter or importer. If one is ever wanted, the removed DuckDB store's
importer (`crates/duckdb/store/src/import.rs`, in git at fdf22983) replayed
`timelined_transactions` in tx order and is a template.
