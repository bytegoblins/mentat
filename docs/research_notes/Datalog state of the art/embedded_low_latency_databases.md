# Embedded, Low-Latency, Interactive Datalog Databases (Datomic family and peers)

Research date: 2026-12-11. Claims carry the date of their source where known. Sources marked "project claim" are self-published benchmarks with no independent reproduction that I found.

## 1. Storage layout and indexes: how Datomic-style EAV stores are laid out, and what that costs/buys

### Takeaway
The Datomic family keeps several covering sort orders over 5-tuples (E, A, V, Tx, op), with the selective/expensive orders made partial (AVET only for indexed/unique attributes, VAET only for refs). Mozilla Mentat applied exactly this layout to SQLite as one `datoms` table with four covering indexes, three of them partial. Its design is the closest prior art for mentat-on-Turso. Footprint is controlled by term encoding (dictionary/hashing, inline small values), prefix compression and succinct structures. TerminusDB reports about 13.6 bytes per triple; Datalevin claims about 30% savings from nested-triple storage plus prefix compression.

### Cited Findings
- **Datomic index model:** There are four indexes, each a sorted set of datoms. EAVT gives row-like access, AEVT column-like access, and AVET lookup by value. In Pro, AVET covers only `:db/unique` or `:db/index` attributes because it costs more to maintain; in Cloud and Local it covers all datoms. VAET covers only `:db.type/ref` attributes and serves as the reverse index. — [Datomic index model](https://docs.datomic.com/indexes/index-model.html)
- **Datomic storage:** Each index is a shallow, wide tree of immutable segments, each typically holding thousands of datoms. A cache miss needs at most 1–2 storage reads. The docs cite about 1 ms from memcached and 1–10+ ms from other storage per miss. — [Datomic index model](https://docs.datomic.com/indexes/index-model.html)
- **Datomic live index and indexing jobs:** Recent novelty sits in an in-memory "live index" that is merged at read time with cached segments. Background indexing jobs rebuild the trees periodically, not per transaction, and scale sublinearly with database size. Log writes cost O(1) storage writes per transaction. — [Datomic index model](https://docs.datomic.com/indexes/index-model.html)
- **Mozilla Mentat on SQLite** (source `db/src/db.rs`, repo archived 2018-09-12):
  - Table: `CREATE TABLE datoms (e INTEGER NOT NULL, a SMALLINT NOT NULL, v BLOB NOT NULL, tx INTEGER NOT NULL, ...)` with `value_type_tag` and per-row flag columns.
  - `idx_datoms_eavt ON datoms (e, a, value_type_tag, v)` (unique)
  - `idx_datoms_aevt ON datoms (a, e, value_type_tag, v)` (unique)
  - `idx_datoms_avet ON datoms (a, value_type_tag, v, e) WHERE index_avet IS NOT 0` (partial)
  - `idx_datoms_vaet ON datoms (v, a, e) WHERE index_vaet IS NOT 0` (partial)
  - `idx_datoms_fulltext ... WHERE index_fulltext IS NOT 0` (partial)
  - `idx_datoms_unique_value ON datoms (a, value_type_tag, v) WHERE unique_value IS NOT 0` (partial)
  - A separate `timelined_transactions` log table, plus `idents`, `schema` and `known_parts` (partitions) tables.
  - PRAGMAs: `journal_mode=wal`, `wal_autocheckpoint=32`, `temp_store=2`, `page_size=32768` (with SQLCipher).
  — [mozilla/mentat db.rs](https://raw.githubusercontent.com/mozilla/mentat/master/db/src/db.rs)
- **Mentat README:** Mentat uses SQLite partial indices and FTS4. Queries go through a pipeline: algebrizer (Datalog to an `AlgebraicQuery`, i.e. table joins and constraints), then projector, then translator, then `mentat_sql`, which renders SQL text that rusqlite executes. Planning was left to SQLite's planner. — [mozilla/mentat README](https://github.com/mozilla/mentat)
- **Datalevin storage:** LMDB-backed. Its doc says nested triple storage saves about 20% space and KV-layer prefix compression about 10% more. The planner reads exact counts from counted B+tree metadata, giving O(log n) range counts. — [Datalevin query.md](https://github.com/juji-io/datalevin/blob/master/doc/query.md) (repo now also at github.com/datalevin/datalevin)
- **Datalevin JOB load footprint** (Datalevin 1.2.12): the IMDb load produced 277,878,411 datoms in a 17 GB database. Loading CSVs and building indexes took 501 s, ANALYZE 11.4 s. That is about 61 bytes per datom including all indexes (my arithmetic). — [Datalevin JOB-bench README](https://github.com/juji-io/datalevin/blob/master/benchmarks/JOB-bench/README.md)
- **Oxigraph (Rust SPARQL on RocksDB):**
  - 11 KV tables: `id2str`, 3 default-graph orders (spo, pos, osp), 6 named-graph orders (spog, posg, ospg, gspo, gpos, gosp), and a graph list.
  - Terms are a type byte plus at most 32 bytes. IRIs are stored as a 128-bit hash. Strings under 16 bytes are inlined; longer ones are SipHash-2-4 hashed, with the full text in `id2str`.
  - Big-endian encoding makes range scans work. The docs flag two's-complement negative numbers as a sorting pitfall.
  — [Oxigraph Architecture wiki](https://github.com/oxigraph/oxigraph/wiki/Architecture)
- **TerminusDB:** Rust `terminus-store` with succinct data structures (`tdb-succinct` crate) and front-coded dictionaries. The project reports about 13.57 bytes per triple on a 17-billion-triple ingest, against 85–168 bytes per triple for Jena and RDF-3X (different dataset, so indicative only). Ingest needed about 10x the final index's memory, so the input was chunked. Project claim. — [DZone / TerminusDB](https://dzone.com/articles/smaller-is-better-ultra-compact-graph-representati); [TerminusDB Internals 1](https://terminusdb.com/?p=6369); [tdb-succinct](https://docs.rs/crate/tdb-succinct/latest)
- **DataScript:** an "immutable in-memory database and Datalog query engine" in Clojure/ClojureScript. It is designed to be created on page load and discarded, and keeps EAVT, AEVT and AVET (no VAET listed). It has no history by default, no partitions, no full-text search and no `:db/ident`. — [tonsky/datascript README](https://github.com/tonsky/datascript)
- **XTDB v2:** moved to bespoke Apache Arrow columnar files with "sparse" and "wide" tables, added SQL:2011 as first-class, and replaced EDN Datalog with XTQL. Beta was September 2024, GA June 2025, 2.1.0 December 2025. — [XTDB launching v2](https://xtdb.com/blog/launching-xtdb-v2); [XTDB v2 hub](https://www.xtdb.com/v2); [2.1.0 mirror](https://sourceforge.net/projects/xtdb.mirror/files/v2.1.0/)

### Inferences
- Mentat's original schema already matches Datomic's partial-index economics: AVET and VAET pay only for opted-in attributes. Turso's support for partial indexes and their use by its planner is therefore a prerequisite if mentat keeps this layout. If a custom planner emits VDBE directly, the planner, not SQLite's, must know when a partial index is usable (the flag columns must be implied by the attribute).
- Mentat's `v BLOB` plus `value_type_tag` loses native integer ordering and inline compactness for numeric values compared with typed columns. Oxigraph's fixed-width, big-endian, inline-small-value encoding and Datalevin's prefix compression are the footprint levers.
- At about 61 bytes per datom with all indexes, Datalevin is far above TerminusDB's about 14 bytes per triple. B-tree covering-index stores trade footprint for O(log n) updates and range scans, whereas succinct stores are effectively immutable layers.

### Gaps
- I did not verify Datomic segment sizes or fanout numerically; the docs say only "thousands of datoms".
- I did not research Asami's storage (Durable Asami's block files) or TypeDB's storage (RocksDB) in this pass.
- I did not research Datahike's persistent-sorted-set and hitchhiker-tree on-disk sizes.

## 2. Query planning: who reorders clauses, with what cost model and statistics

### Takeaway
Datomic, DataScript and original Mentat do essentially no cost-based clause reordering: Datomic runs clauses in written order, and Mentat delegated to SQLite's planner. From about 2019 to 2026 the trend has been toward cost-based planners specialised for triple stores:
- XTDB v1: best-first search over a variable order, using per-attribute HyperLogLog statistics.
- Datalevin: a Selinger-style DP planner using exact B+tree counts plus budgeted join sampling (rewritten around 2024–2026).
- Datahike: a cost-based planner with fused scan-and-merge plans, opt-in in April 2026 and default in June 2026.
- Oxigraph: greedy selectivity reordering.

The shared insight is that cheap exact counts on triple indexes fix cardinality estimation, the weak point of relational optimizers.

### Cited Findings
- **Datomic** executes `:where` clauses in written order, apart from "safe" reorderings such as predicate pushdown. Clause order is the user's responsibility. — [Datomic query-stats](https://docs.datomic.com/pro/api/query-stats.html)
- **Datomic diagnostics:**
  - `:query-stats` (alpha, adds overhead) reports clause order, rows into and out of each clause, and the variables bound at each step.
  - `:io-context` / io-stats reports the index reads behind each API call by sort order.
  — [Datomic query-stats](https://docs.datomic.com/pro/api/query-stats.html); [Datomic io-stats](https://docs.datomic.com/pro/api/io-stats.html)
- **Datomic practice:** Nubank's guidance uses query-stats to order clauses from most to least selective. — [Nubank: Optimizing Datomic queries](https://building.nubank.com/optimizing-datomic-queries/)
- **Datomic community advice:** a 2026 Clojurians post says to place range predicates immediately after the AVET-indexed clause so they get pushed into the index scan. — [clojurians-log datomic 2026-04-20](https://clojurians-log.clojureverse.org/datomic/2026-04-20)
- **Datomic forum:** "most selective first" is not always right. — [ask.datomic.com #447](https://ask.datomic.com/index.php/447/query-explain-for-datalog)
- **DataScript and Datomic** have no cost-based optimizer, according to Datalevin's README (a competitor's claim). Community advice for DataScript is "most restrictive clause first". — [Datalevin cljdoc 0.9.18](https://cljdoc.org/d/datalevin/datalevin/0.9.18/doc/readme); [clojurians-log datascript 2023-07-16](https://clojurians-log.clojureverse.org/datascript/2023-07-16)
- **XTDB v1** (`core/src/xtdb/query.clj`, 1.x branch), verified in source:
  - Statistics: per-attribute stats hold counts plus two HyperLogLog sketches, one for distinct entity ids and one for distinct values (`kv/index_store.clj`).
  - Search: `triple-join-order` runs a best-first search (a PriorityQueue keyed on score) over **variable** orders, not relation orders, matching the leapfrog-triejoin model of binding one variable at a time.
  - Score: "an approximation of the amount of triple lookups the query will do". Each step adds cumulative cardinality times the new variable's cardinality.
  - Variable cardinality: literal = 1, a collection = its count. A variable bound second gets `eid-card / value-card`, i.e. fanout.
  - Predicates: each available predicate shrinks the estimate by an exponent heuristic.
  - Range clauses carry a TODO to use their stats.
  — [xtdb 1.x query.clj](https://raw.githubusercontent.com/xtdb/xtdb/1.x/core/src/xtdb/query.clj); [xtdb 1.x index_store.clj](https://raw.githubusercontent.com/xtdb/xtdb/1.x/core/src/xtdb/kv/index_store.clj)
- **XTDB v1 in practice:** a maintainer debugged a slow 1.23.0 query (January 2025) whose profile was dominated by RocksDB seeks, implying "a poor join order". They pointed the user to `:vars-in-join-order` and `xtdb.query/query-plan-for`. — [clojurians-log xtdb 2025-01-31](https://clojurians-log.clojureverse.org/xtdb/2025-01-31)
- **WCOJ sensitivity:** for worst-case optimal joins, the gap between the best and worst attribute (variable) order can exceed 16x, which motivates ADOPT's adaptive runtime ordering. — [ADOPT, arXiv 2307.16540](https://arxiv.org/pdf/2307.16540); leapfrog triejoin background: [Veldhuizen, arXiv 1210.0481](https://arxiv.org/abs/1210.0481)
- **Datalevin's current optimizer** ([query.md](https://github.com/juji-io/datalevin/blob/master/doc/query.md)):
  - **Search:** Selinger-style DP over connected components of a simplified query graph, producing left-deep plans. Components are planned separately and joined by estimated size. Search is pruned per layer, keeping only the cheapest orders per joined set once sizes grow.
  - **Statistics:** no separate statistics subsystem. Exact counts come from counted B+tree metadata (O(log n) range counts, exact per-key posting counts).
  - **Fanout estimation:** sampling of the same scans and links under consideration, with a Wilson upper bound for rare matches. The sampling budget is capped so it never costs more than it could save, and fanout is priced separately in each direction.
  - **Rewrites:** scalar predicates become AVE range bounds and some `or` predicates become multiple ranges. Constant unique anchors are pre-materialised. Equality disjunctions are distributed into per-value lookups. Simple `not-join`s become anti-joins inside the plan.
  - **Runtime choices:** some plan choices are made at runtime from actual input sizes.
  - **Operators:** forward and reverse reference joins, value-equality joins, hash joins, indexed semi-joins. A "pivot"-style EAV merge scan fetches several attributes of many entities in one pass, with each extra attribute costing about 15% of the first. Long scans run in parallel chunks. Ordered `limit` uses bounded batches over AVE.
  - **Stated thesis:** counting and sampling in already-unpacked triple indexes is cheap, unlike in row storage, so cardinality estimation (relational optimizers' weak spot) becomes tractable.
  - **Influences** (from its reference list): Leis et al. "How good are query optimizers" (VLDB 2015) and index-based join sampling (CIDR 2017); Neumann and Moerkotte characteristic sets (ICDE 2011); Gubichev and Neumann (EDBT 2014); Moerkotte and Neumann DP (SIGMOD 2008); Selinger (1979).
- **Datahike:**
  - 0.8.1664 (around April 2026) added an opt-in cost-based planner that compiles Datalog into "fused B-tree scan+merge plans", falls back to the legacy engine for unsupported shapes, and adds `d/explain`. Enabled via an environment variable.
  - 0.8.1705 (around June 28, 2026) turned it on by default. It can be disabled with `*disable-planner*` or `DATAHIKE_QUERY_PLANNER=false`.
  - Around June 30, 2026 a fix added cardinality and cost estimation for function calls.
  - The docs list fused scan execution, ORDER BY, query result caching and `d/explain` (beta).
  - Source is Clojurians chat logs, not formal release notes; I could not fetch the April log directly (HTTP 429).
  — [clojurians-log datahike 2026-06-28](https://clojurians-log.clojureverse.org/datahike/2026-06-28); [2026-06-30](https://clojurians-log.clojureverse.org/datahike/2026-06-30); [2026-04-06](https://clojurians-log.clojureverse.org/datahike/2026-04-06); [Datahike docs](https://docsearch.algolia.com/mcp/docs/repo/replikativ/datahike)
- **Oxigraph:** Volcano iterators, single-threaded. The optimizer picks between for-loop and hash joins, greedily reorders joins by triple-pattern selectivity, and pushes filters down. More is listed as future work. — [Oxigraph Architecture wiki](https://github.com/oxigraph/oxigraph/wiki/Architecture)

### Inferences
- For mentat-on-Turso, the Datalevin approach maps naturally onto a B-tree engine:
  - Exact counts: `COUNT` over an index prefix, ideally an O(log n) counted B-tree, or cached per-attribute counts.
  - Sampling: a bounded number of index seeks.
  - Stats storage: per-attribute distinct-E and distinct-V counts (HLL as in XTDB v1, or exact counts maintained on transact), kept in a small side table and loaded into the planner.
- SQLite's planner does not exploit triple-store structure. Original Mentat's reliance on it inherited SQLite's weak multi-join estimation: no column stats beyond `sqlite_stat1/4`, and one `datoms` table self-joined N times looks identical to the planner. That is a plausible reason a custom VDBE-emitting planner is worthwhile, though no source states this was a Mentat problem.
- Variable-at-a-time (WCOJ / XTDB v1) and left-deep relation-at-a-time (Datalevin) plans both work. Left-deep index nested-loop plans map most directly onto VDBE's nested `SeekGE`/`IdxGT`/`Next` loops.

### Gaps
- I found no published XTDB v1 benchmark latencies or documentation of its exact WCOJ implementation beyond the source above.
- I did not find Datahike planner benchmark numbers.
- I did not verify whether DataScript does any internal reordering; the README is silent.
- I did not cover the TypeDB and CozoDB planners in depth. CozoDB is documented as compiling to relational algebra with semi-naive evaluation, but I did not verify its join ordering in this pass.

## 3. Measured latencies, footprints and benchmark results

### Takeaway
Hard numbers are scarce and mostly self-published. The strongest dataset is Datalevin's Join Order Benchmark port: Datalevin 1.2.12 finished all 113 queries in 13.26 s total against 135.17 s for PostgreSQL 18.6. SQLite finished 104 of 113 queries in 281.8 s and timed out on 9 (60 s limit). Earlier Datalevin docs claimed only about 1.3x and then "2x and more" over PostgreSQL, so the claim has grown across versions. CozoDB reports more than 100K QPS point reads and 2-hop graph queries in milliseconds; its SQLite backend writes more than 1000x slower than RocksDB.

### Cited Findings
- **Datalevin vs PostgreSQL vs SQLite on JOB** (113 queries, IMDb dataset):
  - Setup: Datalevin 1.2.12, PostgreSQL 18.6, SQLite via sqlite-jdbc. MacBook Pro M3 Pro, 36 GB RAM. One warm-up pass then one measured pass; times include planning.
  - Completion and totals: Datalevin 113/113 in 13.26 s; PostgreSQL 113/113 in 135.17 s; SQLite 104/113 in 281.8 s, with timeouts on 8c, 8d, 10c, 15c, 15d, 23a, 23b, 23c and 28c.
  - Per query (medians and means computed from the per-query table): Datalevin median 49.5 ms, mean about 117 ms; PostgreSQL median 229 ms, mean about 1,196 ms.
  - The run date is not stated.
  — [Datalevin JOB-bench README](https://github.com/juji-io/datalevin/blob/master/benchmarks/JOB-bench/README.md)
- **Conflicting earlier Datalevin claims:**
  - An older doc said about 1.3x faster than PostgreSQL on average on JOB. — [Datalevin search snippet / cljdoc query-engine 0.9.x](https://cljdoc.org/d/datalevin/datalevin/0.9.20/doc/query-engine)
  - The current query.md says "2X and more" faster on average, with more consistent times than PostgreSQL and SQLite. — [query.md](https://github.com/juji-io/datalevin/blob/master/doc/query.md)
  - The JOB-bench README implies about 10x on totals. Treat these as version-dependent project claims.
- **Other Datalevin claims:**
  - LDBC SNB: orders of magnitude faster than Neo4j on Short Interactive queries, often faster on Complex Interactive with some exceptions.
  - Math Genealogy rules: much faster than DataScript and Datomic, and "several orders of magnitude" on recursive rules.
  - Its own DataScript benchmark (100K random datoms) is "too easy" because it involves only one relation and does not exercise the planner.
  — [query.md](https://github.com/juji-io/datalevin/blob/master/doc/query.md)
- **Datalevin vs DataScript, early history:** Datalevin's early speedup over DataScript (0.3.x) was attributed to "more aggressive caching". Before caching was added, Datalevin was faster only on single-clause queries. — [Datalevin cljdoc 0.3.8](https://cljdoc.org/d/datalevin/datalevin/0.3.8)
- **Datomic latency:** a peer cache miss costs about 1 ms from memcached and 1–10+ ms from other storage; small databases can fit entirely in the peer cache. — [Datomic index model](https://docs.datomic.com/indexes/index-model.html)
- **CozoDB v0.3 benchmarks** (Pokec graph subsets; Mac Mini M1 16 GB and a 2017 dual Xeon; no test date on the page):
  - **Point reads:** about 100K QPS or more on all setups.
  - **Point writes:** RocksDB above 100K QPS; SQLite under 100 QPS on the server (more than 1000x slower).
  - **Updates:** RocksDB above 50K QPS.
  - **Batch import, Small dataset (1.77M edges) on M1:** mem 5.4 s, RocksDB 11.8 s, SQLite 146.8 s.
  - **Graph queries:** 2-hop queries are very fast, with RocksDB sometimes beating mem. 3-hop queries take about 20x the 2-hop time. PageRank on the Medium dataset (30.6M edges) takes about 30 s.
  - **Memory:** RocksDB under 500 MB for point writes on Medium; 3-hop queries under 1 GB with 24 threads.
  — [CozoDB v0.3 release notes](https://docs.cozodb.org/en/latest/releases/v0.3.html)
- **TerminusDB footprint:** about 13.57 bytes per triple (project claim). — [DZone](https://dzone.com/articles/smaller-is-better-ultra-compact-graph-representati)

### Inferences
- The JOB result suggests a triple-index store with a good planner can beat a mature row-store optimizer on many-join queries, even on the same B-tree-style substrate (LMDB is a B+tree). This is encouraging for mentat on Turso.
- SQLite's 9 JOB timeouts show the risk of relying on the stock SQLite planner for many-join queries, which is a further argument for a custom planner.
- CozoDB's SQLite-backend write throughput (under 100 QPS on a slow-SSD server) probably reflects per-write fsync/transaction overhead rather than an inherent limit. Batching transactions and WAL settings matter; Mentat used WAL with `wal_autocheckpoint=32`.

### Gaps
- I found no independent (third-party) reproduction of the Datalevin JOB numbers.
- I found no published Datomic query latency benchmarks with absolute numbers from Cognitect or Nubank.
- I found no DataScript absolute latency numbers in sources fetched this pass.
- I found no Mozilla Mentat performance benchmarks.
- The Datahike planner speedup numbers are not found.

## 4. Embedded / edge / WASM / local-first deployment, and lessons for an EAV store on a B-tree SQL engine

### Takeaway
The embeddable options:
- **DataScript:** the canonical browser-resident Datalog store. Ephemeral and in memory.
- **Datomic Local** (August 2023): an embeddable, redistributable, Apache-2.0 binary since Datomic became free.
- **Mozilla Mentat:** the SQLite-based, Rust, cross-platform attempt. It was paused in September 2018 for business and scheduling reasons, not stated technical ones; Firefox's mobile sync went to plain SQLite in Rust instead.
- **XTDB:** left the embedded Datalog niche for SQL plus Arrow in v2.

The lessons converge on a few points: covering plus partial indexes; per-attribute cardinality statistics, which are cheap to keep exact in a triple store; a planner that knows triple-store structure; immutable or cached plans; and a typed, compact value encoding.

### Cited Findings
- **Datomic licensing:**
  - Datomic became free of licensing fees, with binaries under Apache 2.0, in April 2023, though it is "not open source". — [Datomic is free (2023-04)](https://blog.datomic.com/2023/04/datomic-is-free.html)
  - Cloud followed in June 2023. — [Datomic Cloud is free](https://blog.datomic.com/2023/06/datomic-cloud-is-free.html)
  - Datomic Local (2023-08-16) is an embeddable, redistributable local-storage build supporting the Client API. It replaces dev-local, and Datomic Free users are directed to Pro. — [Datomic Local is released](https://blog.datomic.com/2023/08/datomic-local-is-released.html)
  - Pro releases continue into 2026. — [Datomic Pro releases](https://docs.datomic.com/releases-pro.html)
- **Mentat's pause** (firefox-dev, September 2018): Mentat could not reach a meaningful market quickly enough, and its trajectory could not be adjusted to ship with new mobile products. Application Services built Firefox Sync for mobile directly on SQLite in Rust, with Kotlin, Swift and Java bindings, because of tight deadlines. No performance reason was given. — [Pausing work on Mentat](https://groups.google.com/g/firefox-dev/c/1mAQw1aWPTw); [mozilla/mentat README](https://github.com/mozilla/mentat)
- **DataScript** runs in the browser and on the JVM, is created on page load, and is cheap to create. Durable storage implementations for SQL databases exist as related projects. — [DataScript README](https://github.com/tonsky/datascript)
- **CozoDB backends:** embeddable with mem, SQLite and RocksDB backends, with the performance profile in section 3. — [CozoDB v0.3](https://docs.cozodb.org/en/latest/releases/v0.3.html)
- **XTDB v2:** the team still likes Datalog, but SQL ecosystem tooling and knowledge were "hard to ignore". v2's tables forced a redesign, leading to XTQL. — [XTDB launching v2](https://xtdb.com/blog/launching-xtdb-v2); [discuss.xtdb.com beta1](https://discuss.xtdb.com/t/ann-xtdb-2-0-0-beta1/476)
- **Datalevin's thesis:** triple stores are more granular and redundant. That raises storage-access cost but makes counts and sampling cheap, which is the main optimization opportunity. — [query.md](https://github.com/juji-io/datalevin/blob/master/doc/query.md)
- **Oxigraph pitfalls:** big-endian key encoding enables range scans, but negative numbers in two's complement break naive ordering. — [Oxigraph Architecture](https://github.com/oxigraph/oxigraph/wiki/Architecture)

### Inferences (lessons for mentat on Turso with a VDBE-emitting planner)
1. **Index set.** Keep Mentat's pattern: full EAVT and AEVT covering indexes, and partial AVET and VAET gated by per-attribute flags, as in Datomic Pro. Consider AVET-for-all, as Datomic Cloud and Local do, only if write amplification is acceptable. Because the planner emits bytecode directly, it can pick a partial index whenever the attribute's schema guarantees the flag, without relying on SQLite-style implication proofs.
2. **Statistics.** Maintain per-attribute datom counts and distinct-E and distinct-V counts on transact (XTDB v1 used HLL sketches; exact counts are feasible at mentat scale). Use direct index-prefix counts or bounded sampling at plan time (Datalevin) for bound constants. Fanout is `count/distinct`, priced per direction.
3. **Planner.** Use left-deep DP (Datalevin) or best-first search over variable order (XTDB v1), with predicate pushdown into AVET range bounds and anti-joins for `not`. Datomic's "user orders clauses" is the low-effort baseline. Every newer system (Datalevin, Datahike 2026, XTDB v1) moved away from it, and Datomic needed alpha query-stats tooling to compensate.
4. **Explain and stats tooling.** Ship an explain and per-clause row-count facility from day one. Datomic `:query-stats`, Datahike `d/explain` and XTDB `query-plan-for` all exist because ordering problems are otherwise opaque.
5. **Multi-attribute fetch.** A single EAVT range scan per entity that pulls several attributes (Datalevin's "pivot" scan, about +15% per extra attribute) avoids N self-joins of `datoms`. This is a big win over the naive SQL translation that Mentat's algebrizer produced.
6. **Plan caching.** Immutability makes cached segments safe (Datomic). Similarly, compiled VDBE programs can be cached per (query shape, schema version), with stats-sensitive plans re-planned when counts drift. Datahike also ships query-result caching. This is inferred; no source benchmarks plan caching for these systems.
7. **Write path.** Batch transactions; CozoDB's SQLite-backend numbers show per-transaction durability cost dominates small writes.
8. **Value encoding.** Prefer typed, order-preserving encodings over Mentat's `v BLOB` plus tag, with inline small values and hashed or interned large strings (Oxigraph). Prefix compression is worth about 10% (Datalevin).

### Gaps
- I did not research a CozoDB WASM build, DataScript bundle size or memory per datom, or Asami's browser deployment in this pass.
- I did not research TypeDB.
- I found no source on Turso's own partial-index or `ANALYZE` support; check the local turso checkout.
