# Datalog Engine Implementations: How Modern Engines Are Built (2018-2026)

Scope: comparative survey of how major Datalog engines are built (storage/indexes, join execution, compilation, parallelism, memory footprint, reported performance), written for someone building a small Rust EAV Datalog database on a SQLite-like B-tree engine (Turso). Research date: 2026-12-11.

Source-quality legend: items marked **[verified]** were read in this session from the cited page/paper. Items marked **[background]** are from well-known primary publications and project pages but were not re-fetched in this session; the URL is the canonical primary source and the report writer should treat exact numbers in those items as needing a spot-check.

---

## Q1. Per-engine architecture: storage/indexes, evaluation, compilation, runtime, footprint, benchmarks

### Takeaway
The field has split into: (a) specialized in-memory engines with custom concurrent indexes and ahead-of-time compilation (Soufflé, Ascent, Crepe); (b) dataflow/incremental engines built on Differential Dataflow (DDlog, FlowLog); (c) worst-case-optimal-join (WCOJ / leapfrog triejoin) engines over sorted tries or columns (LogicBlox/RelationalAI, Nemo, Datafrog's leapjoin, SRDatalog on GPU); (d) "compile to SQL" approaches (Logica, RecStep, DLSQL-style recursive SQL on DuckDB/Umbra); and (e) GPU engines (GPUlog/GDlog, VFLog/FVLog, SRDatalog). In 2025-2026 the performance frontier moved to FlowLog (CPU, interpreted, Rust/DD) and GPU engines; Soufflé remains the reference baseline and stays the most memory-lean of the fast CPU engines.

### Cited Findings

#### Soufflé (C++, Monash/Oracle Labs lineage; maintained)
- Soufflé compiles Datalog via a relational-algebra-machine IR to C++ ("synthesis of program analyzers", CAV 2016); it also has an interpreter mode. **[background]** — [Soufflé: On Synthesis of Program Analyzers (CAV 2016)](https://souffle-lang.github.io/pdf/cav16.pdf); [Soufflé site](https://souffle-lang.github.io/)
- FlowLog's evaluation excludes Soufflé's interpreter because it is about 1.5x slower than compiled mode. **[verified]** — [FlowLog arXiv 2511.00865v3](https://arxiv.org/html/2511.00865v3)
- Index structure 1: a specialized concurrent in-memory B-tree for shared-memory multicore Datalog (Jordan, Subotić, Zhao, Scholz, PPoPP 2019); later work notes it uses an optimistic read/write lock per node. **[verified]** — [PPoPP 2019 PDF](https://davidwzhao.github.io/pdf/PPOPP2019.pdf)
- Index structure 2: Brie, a trie/B-tree hybrid for dense relations (PMAM 2019). In Soufflé on a points-to analysis it was 4x faster than B-trees, but the authors caution it only performs well for high-density relations. **[verified]** — [Brie, PMAM 2019 PDF](https://davidwzhao.github.io/pdf/PMAM2019.pdf)
- Users choose per relation among concurrent BTree, Brie, or EqRel (a specialized equivalence-relation structure). **[verified, via a 2024 paper citing it]** — [arXiv 2409.19211](https://arxiv.org/pdf/2409.19211)
- Index selection: Soufflé computes index orderings automatically; the minimal set of lexicographic orders covering all "primitive searches" is found as a minimum chain cover (polynomial time via bipartite matching). **[background]** — [Subotić et al., "Automatic Index Selection for Large-Scale Datalog Computation", PVLDB 12(2) 2018](http://www.vldb.org/pvldb/vol12/p141-subotic.pdf); [arXiv 1709.03685](https://arxiv.org/abs/1709.03685)
- FlowLog's characterization of Soufflé's execution: builds B-tree indexes for every body atom except the first (nested-loop index joins), parallelizes only the outermost loop, and loads input by inserting tuples one at a time into single-threaded B-trees (Andersen 1.2 GB input: Soufflé 54.0 s load vs FlowLog 4.6 s). **[verified]** — [FlowLog arXiv 2511.00865v3](https://arxiv.org/html/2511.00865v3)
- Footprint: FlowLog reports it uses 2-3x more memory than Soufflé; FlowLog's wiki reports Soufflé/FlowLog memory geomean 0.45x on DOOP. Soufflé is the leanest fast CPU engine in these comparisons. **[verified]** — [FlowLog paper](https://arxiv.org/html/2511.00865v3); [FlowLog wiki](https://github.com/flowlog-rs/flowlog/wiki)

#### LogicBlox -> RelationalAI (commercial; LogicBlox discontinued, RelationalAI active)
- LogicBlox introduced Leapfrog Triejoin (LFTJ), a worst-case-optimal multiway join over relations stored as sorted tries; each variable is bound in turn by "leapfrogging" seek() over sorted iterators. **[background]** — [Veldhuizen, Leapfrog Triejoin (ICDT 2014), arXiv 1210.0481](https://arxiv.org/abs/1210.0481); [Aref et al., Design and Implementation of the LogicBlox System (SIGMOD 2015)](https://dl.acm.org/doi/10.1145/2723372.2742796)
- RelationalAI's language is Rel and the product is delivered inside Snowflake; I did not retrieve a current primary source on its internals in this session. **[gap, see below]**

#### Differential Datalog (DDlog) and Differential Dataflow
- DDlog is a Datalog dialect that automates incremental computation, compiled to Rust on top of Differential Dataflow. **[verified]** — [VMware Research: Differential Datalog](https://research.vmware.com/publications/differential-datalog); [DDlog paper PDF](https://mihaibudiu.github.io/work/ddlog.pdf)
- The repository now lives under the `vmware-archive` GitHub org, i.e. archived/unmaintained. **[verified listing; archive status inferred from org]** — [ecosyste.ms listing](https://awesome.ecosyste.ms/projects/github.com%2Fvmware-archive%2Fdifferential-datalog)
- FlowLog: DDlog is a direct translation to DD with high memory use and no dedicated parallelism support; DDlog exceeds 20 GB on DOOP vs ~4 GB for FlowLog; DDlog's generated Rust often takes >100 s to compile. **[verified]** — [FlowLog arXiv 2511.00865v3](https://arxiv.org/html/2511.00865v3)
- Differential dataflow indexes data as "arrangements" (shared, sorted, LSM-like batches of (key, val, time, diff)). **[background]** — [McSherry et al., Shared Arrangements, PVLDB 13(10) 2020](https://www.vldb.org/pvldb/vol13/p1793-mcsherry.pdf)

#### FlowLog (Rust, UW-Madison + Microsoft GSL; active, VLDB 2026)
- Built in Rust on Differential Dataflow + Timely Dataflow; supports batch and incremental evaluation; accepted to VLDB 2026. **[verified]** — [arXiv 2511.00865](https://arxiv.org/html/2511.00865v3); [project page](https://pages.cs.wisc.edu/~hangdong/flowlog.html)
- Techniques: per-rule relational IR separating logical and physical plans; logic fusion (Map/Filter -> FlatMap, Join -> Join-FlatMap, unions -> ConcatAll); structural cost model choosing join-spanning-tree plans without runtime stats; semijoin-based sideways information passing extending Yannakakis to cyclic joins; subplan sharing (hashing subtrees, generalizing shared arrangements); "Boolean specialization" (diffs stored as presence bits); monoid-based recursive MIN for CC/SSSP. Execution is interpreted (no per-program compile). **[verified]** — [FlowLog paper](https://arxiv.org/html/2511.00865v3)
- Results: 41 program-dataset pairs; FlowLog fastest on 21 at 4 threads and 36 at 64 threads. Andersen (large, 4 threads): 11.7x faster than Soufflé, 4.0x than RecStep, 6.7x than DDlog. CSPA httpd at 4 threads: Soufflé ~1.6x faster (67.8 s vs 112 s), but FlowLog scales 7.8x to 64 threads vs Soufflé 1.3x. Polonius: 215 s -> 41.4 s from 4 to 64 threads. **[verified]** — [FlowLog paper](https://arxiv.org/html/2511.00865v3)
- DOOP on 20 DaCapo programs, 32 threads: FlowLog faster on all 20, geomean 3.68x (1.45-5.50x) over Soufflé. **[verified, project's own wiki]** — [FlowLog wiki](https://github.com/flowlog-rs/flowlog/wiki)
- A later FlowLog paper, "Re-thinking Datalog for Fast and Extensible Static Analysis" (arXiv 2607.23971), exists; not read. — [arXiv 2607.23971](https://arxiv.org/pdf/2607.23971)

#### Rust embedded engines: Datafrog, Crepe, Ascent
- Datafrog: a minimal Rust library by Frank McSherry; relations are sorted, deduplicated `Vec`s; `Variable`s hold stable/recent/to_add batches for semi-naive evaluation; joins are sorted merge joins plus "leapjoin" (a WCOJ-style multiway extension using `Leaper`s). The user writes the fixpoint loop by hand (no front-end language). **[background]** — [rust-lang/datafrog](https://github.com/rust-lang/datafrog); [McSherry blog, "Datalog in Rust"](https://github.com/frankmcsherry/blog/blob/master/posts/2018-05-19.md)
- Polonius (Rust borrow checker) used Datafrog. Rust's 2025 project goal is a native rustc implementation of Polonius "that would scale better than the previous datalog implementation"; the 2026 "Polonius alpha" is a location-sensitive analysis using reachability over a combined subset+CFG graph and was enabled on nightly in Aug 2026. A secondary blog claims datafrog-Polonius was abandoned because it didn't scale beyond toy crates (treat cautiously). **[verified]** — [Rust project goal 2025h1](https://rust-lang.github.io/rust-project-goals/2025h1/Polonius.html); [Rust goals 2026](https://rust-lang.github.io/rust-project-goals/2026/polonius.html); [Rust blog, 2026-08-04](https://blog.rust-lang.org/2026/08/04/enabling-polonius-alpha-on-nightly); [secondary blog](https://tamnd.github.io/brain/research/memory-management/ownership/01_rust_polonius_2026/)
- Crepe: proc-macro Datalog compiled into Rust at build time; semi-naive evaluation with hash-based indexes generated per join; single-threaded. **[background]** — [ekzhang/crepe](https://github.com/ekzhang/crepe)
- Ascent (CC 2022): Datalog embedded via Rust macros (compiled at build time), user-defined lattices via traits; performance comparable to Datafrog and Soufflé on borrow-checker and other benchmarks, ~2 orders of magnitude faster than Flix on lattice computations. **[verified]** — [Ascent CC 2022 paper](https://s-arash.github.io/ascent/cc22main-p95-seamless-deductive-inference-via-macros.pdf); [ascent docs.rs (0.8.0)](https://docs.rs/crate/ascent/latest)
- Ascent BYODS ("Bring Your Own Data Structures to Datalog", OOPSLA 2023): relations can be backed by custom data structures (e.g. a union-find `trrel_uf` for transitive/equivalence relations), giving reduced time/space complexity and runtimes competitive with parallel Datalog solvers. Ascent also has a parallel (rayon-based) mode. **[verified for BYODS claims; parallel mode is background]** — [docs search summary](https://docsearch.algolia.com/mcp/docs/repo/s-arash/ascent); [Ascent CC22](https://s-arash.github.io/ascent/cc22main-p95-seamless-deductive-inference-via-macros.pdf)

#### Flix (JVM; maintained)
- Functional language with first-class Datalog constraints and lattice semantics (Madsen, Yee, Lhoták, PLDI 2016); its Datalog solver is an interpreter on the JVM and is the slow baseline in Ascent's comparison (~100x). **[background + verified comparison]** — [Flix](https://flix.dev/); [Ascent CC22](https://s-arash.github.io/ascent/cc22main-p95-seamless-deductive-inference-via-macros.pdf)

#### egglog (Rust; maintained, UW PLSE / egraphs-good)
- "Better Together: Unifying Datalog and Equality Saturation" (PLDI 2023): unifies Datalog with e-graphs (union-find over terms, rebuilding/canonicalization as part of the fixpoint); a points-to analysis in egglog ran 4.96x faster than the same analysis in Soufflé (because union-find collapses equivalent cells). **[verified]** — [arXiv 2304.04332](https://ar5iv.labs.arxiv.org/html/2304.04332)
- egglog evaluates rules with a relational e-matching / generic-join backend (relational e-matching, Zhang et al. POPL 2022). **[background]** — [egglog repo](https://github.com/egraphs-good/egglog)

#### Nemo (Rust, TU Dresden Knowledge-Based Systems; maintained)
- Successor of VLog with a completely new architecture: columnar data structures, a multiway join based on leapfrog triejoin, new optimizations; matched or beat VLog in all ICLP 2023 experiments, notably on SNOMED. Mostly Rust. Fuller paper "Nemo: A Scalable and Versatile Datalog Engine" (KR 2024 / Datalog 2.0 2024). **[verified]** — [Nemo: First Glimpse (ICLP 2023), arXiv 2308.15897](https://arxiv.org/pdf/2308.15897); [Nemo site](https://iccl.inf.tu-dresden.de/web/Nemo/en); [knowsys/nemo](https://github.com/knowsys/nemo); [CEUR extended abstract](https://ceur-ws.org/Vol-3801/short3.pdf)
- Nemo stores relations as sorted column tries ("trie of columns", each level a column with interval/run-length compressed columns) and supports existential rules (chase). **[background]** — [ICLP 2023 slides](https://iccl.inf.tu-dresden.de/w/images/b/b2/Slides-nemo-iclp2023.pdf)

#### VLog (C++, TU Dresden/VU Amsterdam; superseded by Nemo)
- Column-oriented Datalog materialization: relations stored column-wise with compression (run-length/sorted columns), allowing large KGs on limited RAM; supports existential rules. **[background]** — [Urbani, Jacobs, Krötzsch, "Column-Oriented Datalog Materialization for Large Knowledge Graphs" AAAI 2016](https://ojs.aaai.org/index.php/AAAI/article/view/9993); [karmaresearch/vlog](https://github.com/karmaresearch/vlog)
- VFLog authors restate: CPU columnar engines (VLog, Nemo) use column storage to run with limited RAM, whereas row-oriented engines like Soufflé rely on locking structures suited to multicore CPUs. **[verified]** — [Column-Oriented Datalog on the GPU, arXiv 2501.13051](https://arxiv.org/abs/2501.13051v1)

#### RDFox (C++, Oxford Semantic Technologies; commercial, maintained)
- In-memory RDF triple store + Datalog reasoner; parallel materialization with lock-free/mostly lock-free indexes over triples, and incremental maintenance (DRed / Forward-Backward-Forward). Oxford Semantic was acquired by Samsung (2024). **[background]** — [Motik et al., "Parallel Materialisation of Datalog Programs in Centralised, Main-Memory RDF Systems" AAAI 2014](https://ojs.aaai.org/index.php/AAAI/article/view/8730); [RDFox docs](https://docs.oxfordsemantic.tech/)

#### Formulog (Datalog + SMT; maintained research)
- Formulog (OOPSLA 2020) adds ML-style functions and SMT terms to Datalog. "Making Formulog Fast: An Argument for Unconventional Datalog Evaluation" (OOPSLA 2024, arXiv 2408.14017) compiles Formulog to Soufflé-based code and argues for "eager evaluation" (a work-list/asynchronous alternative to semi-naive) for SMT-heavy workloads. **[verified existence/title; details background]** — [arXiv 2408.14017](https://arxiv.org/html/2408.14017v3)

#### Scallop (Rust; research, UPenn)
- Neurosymbolic Datalog with provenance semirings (top-k proofs, differentiable reasoning) for integration with PyTorch (PLDI 2023). **[background]** — [scallop-lang.org](https://www.scallop-lang.org/); [Li, Huang, Naik, PLDI 2023](https://dl.acm.org/doi/10.1145/3591280)

#### CozoDB (Rust; embeddable; upstream low activity)
- Transactional relational-graph-vector DB queried with a Datalog dialect (CozoScript); pluggable storage: in-memory, SQLite, RocksDB, Sled, TiKV. **[verified]** — [cozo README](https://raw.githubusercontent.com/cozodb/cozo/main/README.md); [dbdb.io](https://dbdb.io/db/cozodb)
- Maintenance: upstream had small team (~5 committers, ~1,521 commits) and a third-party mirror shows last update ~2025-10-09; active development appears to have moved to forks (mnestic, KyzoDB v0.8.1). No explicit abandonment announcement found. **[verified, indirect signals]** — [Gitee mirror](https://gitee.com/cozodb/cozo); [golang proxy listing](https://packages.ecosyste.ms/registries/proxy.golang.org/packages/github.com%2Fcozodb%2Fcozo); [KyzoDB](https://github.com/kyzobuild/kyzo); [HN: mnestic fork](https://hn.svelte.dev/item/48605896)
- Implementation (most directly relevant to a Rust-on-B-tree EAV design): relations are stored as sorted key-value rows in the KV store using a memcomparable tuple encoding (keys = leading columns), so a stored relation is effectively a clustered B-tree/LSM index; rules are evaluated semi-naively with magic-set rewriting, with temporary in-memory relations for intermediate results. **[background]** — [Cozo docs](https://docs.cozodb.org/)

#### Logica (Python compiler to SQL; maintained, Google-originated)
- Compiles logic rules to DuckDB, SQLite, PostgreSQL, BigQuery; outputs self-contained SQL for non-recursive/shallow recursion, or Python-driven iterations of SQL queries for deep recursion. ~2.2k GitHub stars. **[verified]** — [EvgSkv/logica](https://github.com/EvgSkv/logica); [CEUR Vol-3801 short5](https://ceur-ws.org/Vol-3801/short5.pdf)
- A DuckDB-backed comparison found Logica trails a recursive-SQL compiler (DLSQL) by 17.4x (escape) and 20.5x (cgcha) at 8 threads, attributed to its compilation design (iterate-from-Python). **[verified, via search summary of ASPOCP 2026 paper; not read in full]** — [ASPOCP regular 10](https://ceur-ws.org/Vol-4311/ASPOCP_regular_10.pdf)

#### RecStep (VLDB 2019; research, dormant)
- Datalog compiled to SQL and executed on Quickstep (single-node in-memory parallel RDBMS), with stratified negation/aggregation; beats contemporary parallel Datalog engines by 4-6x on large complex programs. FlowLog says one-SQL-per-iteration incurs cross-iteration synchronization overhead and limits Datalog-specific optimizations. **[verified]** — [Fan et al., arXiv 1812.03975](https://arxiv.org/pdf/1812.03975); [Hacker0912/RecStep](https://github.com/Hacker0912/RecStep); [FlowLog](https://arxiv.org/html/2511.00865v3)

#### GPU Datalog: GPUlog/GDlog, VFLog/FVLog, SRDatalog (Micinski/Gilray/Kumar groups; active)
- GPUlog (formerly GDlog; ASPLOS'25, arXiv 2311.02206): Hash-Indexed Sorted Array (HISA) = data array + sorted index array of tuple pointers + open-addressed hash from join-key hash to the first matching position; supports range queries, lock-free dedup, parallel iteration; "temporarily-materialized joins" trade space for time. Up to 45x faster than Soufflé (H100 vs EPYC 7543P). **[verified]** — [arXiv 2311.02206](https://arxiv.org/html/2311.02206v5); [review](https://dev.to/dangling_pointers_0bfce7ce6993/optimizing-datalog-for-the-gpu-15p1)
- VFLog (named FVLOG in the paper body; AAAI-25, arXiv 2501.13051, Jan 2025): column-oriented CUDA Datalog; >200x over CPU columnar engines, 2.5x over other GPU prototypes. **[verified]** — [arXiv 2501.13051](https://arxiv.org/abs/2501.13051v1); [AAAI page](https://ojs.aaai.org/index.php/AAAI/article/view/33665)
- SRDatalog (arXiv 2604.20073, Apr 2026, preprint): first GPU Datalog with WCOJ; flat columnar storage, two-phase deterministic memory allocation (avoid OOM and index rebuilds), histogram-guided load balancing, helper-relation splitting, stream-aligned rule multiplexing; geomean 21x-47x speedups on program analysis (DOOP, ddisasm-like). A search summary reports 21x over Ascent, 14x over FlowLog, 26x over Soufflé (32-core CPU baselines) — not confirmed from the full text. **[abstract verified; per-engine numbers unconfirmed]** — [arXiv 2604.20073](https://arxiv.org/abs/2604.20073)

### Inferences
- For a small embedded engine, the "fastest" engines (GPU, FlowLog at 64 threads) are not the right model; the relevant references are Soufflé (index selection, specialized indexes, memory-lean), Datafrog/Nemo (sorted relations + leapjoin/LFTJ — maps directly onto B-tree range seeks), CozoDB (Datalog over a sorted KV store), and DuckDB's USING KEY (keyed recursive state).
- LFTJ is a natural fit for a B-tree engine: an EAV store with EAV/AEV/AVE/VAE covering indexes already provides sorted tries over (e,a,v) permutations, and B-tree `seek(>= key)` is exactly the leapfrog primitive.
- Engines that compile per-program (Soufflé compiled, DDlog, Crepe, Ascent) pay build-time cost; interpreted engines with good planning (FlowLog, Nemo) now match or beat them, which supports an interpreted design for a database.

### Gaps
- RelationalAI current internals (Rel, Snowflake native app, WCOJ/semantic optimizer) — no primary source retrieved this session.
- Exact KR 2024 Nemo benchmark numbers; CozoDB official maintenance status (no announcement found); Crepe/Datafrog maintenance status in 2026 (not checked; Datafrog is in rust-lang org but its main consumer moved off it).
- Soufflé's 2024-2026 development activity and release cadence not checked.
- Flix and Scallop performance figures not retrieved.

---

## Q2. Datalog-to-SQL compilation vs native engines

### Takeaway
Compile-to-SQL is competitive only when the SQL engine has (1) a strong vectorized/parallel join engine and (2) recursion support that avoids recomputation — recent evidence shows Umbra can beat Soufflé by up to ~10x on linear Datalog, while DuckDB is roughly at parity single-threaded but slower parallel. Pure "Python loop over SQL statements" designs (Logica, RecStep-style) pay per-iteration overhead, and SQL's linear-recursion restriction makes nearly half of benchmark programs inexpressible.

### Cited Findings
- FlowLog: nearly half of its benchmarks cannot run on DuckDB or Umbra because SQL recursive CTEs disallow mutual or non-linear recursion. **[verified]** — [FlowLog arXiv 2511.00865v3](https://arxiv.org/html/2511.00865v3)
- FlowLog: DuckDB/Umbra lack continuously maintained views and recompute per iteration, hurting long-tail workloads; but their vectorized hash joins beat FlowLog on single-join workloads (TC at 64 threads: Umbra 6.1 s vs FlowLog 8.5 s; Reach/twitter: DuckDB wins end-to-end though FlowLog's core execution is 2.6x faster, 17.5 s vs 44.8 s). Umbra's memory blows up on long-tail analyses, attributed to lacking DuckDB's in-place USING KEY. **[verified]** — [FlowLog](https://arxiv.org/html/2511.00865v3)
- "Compiling Linear Datalog to SQL for Program Analysis" (Shaikhha, Herlihy, Ngo; arXiv 2609.06301, Sept 2026): routes programs through an IR (Midlog), recovers functional dependencies and exposes them as schema keys so standard optimizers can exploit them, runs unmodified on seven DBMSs. On Umbra it beats Soufflé by up to an order of magnitude (geomean 5.46x at 8 threads); on DuckDB it is competitive single-threaded but slower at 8 threads (geomean 0.68x). **[verified abstract]** — [arXiv 2609.06301](https://arxiv.org/abs/2609.06301)
- DuckDB USING KEY (Bamberg, Hirn, Grust; SIGMOD 2025 demo; shipped in DuckDB v1.3.0, blog 2025-05-23): treats the recursive working/union table as a keyed dictionary so entries are overwritten instead of accumulating; `recurring.T` lets the recursive term read the union table built so far. Origins in CIDR 2023. **[verified]** — [DuckDB blog, USING KEY](https://duckdb.org/2025/05/23/using-key.html); [SIGMOD 2025 paper page](https://duckdb.org/library/bamberg-using-key-sigmod/); [Tübingen DB group](https://db.cs.uni-tuebingen.de/publications/2025/using-key/)
- DuckDB 2.0 preview recursive CTE redesign (Denis Hirn, blog 2026-08-25): recursion as one long-lived computation; hash builds over recursion-invariant inputs (e.g. `edges`) are retained across epochs (planner reverses join sides; repeatability check); semi-naive frontier-only reads (already since the 2020 operator); UNION dedup via hash state with streamed union table; adaptive single-thread vs scheduled execution per epoch; USING KEY state in an aggregate hash table with snapshot-per-epoch and commit at boundary, `RECURSIVE_KEY_JOIN`/`RECURSIVE_PARTIAL_KEY_JOIN` direct probes; `USING KEY ... UNION` now only forwards new keys or changed payloads (so recursion converges). Results: reachability 4.051 s -> 0.095 s (42.6x; edges rows scanned 19.7B -> 1M); LDBC SF100 pathfinding 19.3 s -> 2.95 s and peak memory 3.92 -> 2.66 GB; 63-benchmark geomean +5.5%. Plain UNION deprecated in favour of USING KEY in 1.5 (per post). **[verified]** — [How DuckDB Runs Recursive CTEs Faster](https://duckdb.org/2026/08/25/how-duckdb-runs-recursive-ctes-faster)
- RecStep (VLDB 2019): Datalog->SQL on Quickstep with Datalog-aware tweaks, 4-6x faster than contemporary parallel Datalog engines on large programs. **[verified]** — [arXiv 1812.03975](https://arxiv.org/pdf/1812.03975)
- Logica trails a recursive-SQL compiler by ~17-20x on DuckDB at 8 threads on program-analysis benchmarks. **[verified via summary]** — [ASPOCP 2026 paper](https://ceur-ws.org/Vol-4311/ASPOCP_regular_10.pdf)

### Inferences
- The decisive engine features are: retaining invariant join indexes across iterations, delta-only (semi-naive) evaluation, and keyed/in-place recursive state. A B-tree engine like Turso/SQLite already has persistent indexes, so "retain the build side" is free if base EDB relations have covering indexes; the main risk is per-iteration statement overhead and SQLite's lack of parallel/vectorized joins.
- SQLite-style `WITH RECURSIVE` supports only linear recursion with a single recursive reference and (in SQLite) uses a queue, not semi-naive delta-joins across multiple IDB relations; mutual/non-linear recursion needs an external fixpoint driver (as Logica/RecStep/CozoDB do). This is a direct design constraint for mentat on Turso.

### Gaps
- No independent head-to-head of SQLite `WITH RECURSIVE` vs native Datalog engines found.
- Did not read the CIDR 2023 origin paper or the full DLSQL/ASPOCP texts.

---

## Q3. Memory/footprint techniques

### Takeaway
Memory-lean engines use (1) symbol interning to fixed-width integers, (2) sorted, deduplicated tuple storage with as few index orders as possible (Soufflé's minimum chain cover), (3) tries/columnar layouts that share prefixes and compress runs (Brie, VLog/Nemo column tries), and (4) specialized representations for special relations (EqRel/union-find, lattices). Dataflow engines (DDlog/FlowLog) trade memory for speed/incrementality.

### Cited Findings
- Soufflé interns all symbols into a symbol table and stores tuples as fixed-width integer arrays; relations are kept in as few B-tree orders as the chain-cover index selection permits. **[background]** — [Subotić et al. PVLDB 2018](http://www.vldb.org/pvldb/vol12/p141-subotic.pdf); [Soufflé docs](https://souffle-lang.github.io/)
- Brie (trie) helps dense relations, 4x faster than B-tree for points-to, but only for high-density data. **[verified]** — [PMAM 2019](https://davidwzhao.github.io/pdf/PMAM2019.pdf)
- Equivalence relations: Soufflé's EqRel and Ascent's union-find BYODS reduce O(n^2) materialized pairs to near-linear union-find storage; egglog's union-find is why it beat Soufflé 4.96x on points-to. **[verified]** — [arXiv 2409.19211](https://arxiv.org/pdf/2409.19211); [Ascent docs](https://docsearch.algolia.com/mcp/docs/repo/s-arash/ascent); [egglog](https://ar5iv.labs.arxiv.org/html/2304.04332)
- Columnar storage (VLog, Nemo) lets engines run with limited RAM; GPU work (VFLog, SRDatalog) adopts flat columnar storage for smaller tuples and deterministic allocation. **[verified]** — [arXiv 2501.13051](https://arxiv.org/abs/2501.13051v1); [arXiv 2604.20073](https://arxiv.org/abs/2604.20073)
- Dataflow engines' memory: DDlog >20 GB on DOOP vs FlowLog ~4 GB (3.5x less on average) but FlowLog still 2-3x Soufflé; FlowLog's Boolean specialization (presence bits instead of integer diffs) is one memory/speed optimization. **[verified]** — [FlowLog](https://arxiv.org/html/2511.00865v3)
- DuckDB USING KEY reduces union-table size and peak memory (LDBC SF100: 3.92 -> 2.66 GB). **[verified]** — [DuckDB 2026 blog](https://duckdb.org/2026/08/25/how-duckdb-runs-recursive-ctes-faster)
- GPUlog "temporarily-materialized joins" explicitly trade space for time. **[verified]** — [arXiv 2311.02206](https://arxiv.org/html/2311.02206v5)

### Inferences
- For an EAV store on B-trees: intern entities/attributes/values to integer ids (Datomic/Mentat already do for entids/attrs), use prefix-compressed or integer-keyed B-tree keys, and keep intermediate IDB relations in sorted in-memory vectors (Datafrog-style) rather than temp SQL tables when they are small. Avoid materializing all four EAV permutations for derived relations — pick index orders per rule access pattern (chain cover).

### Gaps
- No quantitative cross-engine memory table (bytes/tuple) found; no source on succinct (rank/select) structures being used in production Datalog engines.

---

## Q4. Benchmarks used in the field and headline comparative numbers

### Takeaway
Standard suites are graph queries (TC, Reach, SG, CC, SSSP, Bipartite), program analyses (Andersen points-to, CSPA/CSDA from Graspan, Dyck, DOOP on DaCapo, ddisasm, Polonius borrow facts, CRDT), and ontology/KG reasoning (Galen, SNOMED, LUBM). Headline 2025-2026 numbers: FlowLog 3.7x geomean over Soufflé on DOOP (32 threads); GPUlog up to 45x over Soufflé; SRDatalog 21-47x geomean; DuckDB 2.0 preview 42.6x on a reachability CTE vs DuckDB 1.5.5.

### Cited Findings
- FlowLog suite: Reach, SSSP, CC, SG, TC, Bipartite; Andersen, CSPA, CSDA, Dyck, Galen, CRDT, Polonius, DDISASM, DOOP (136 rules); 41 program-dataset pairs. **[verified]** — [FlowLog](https://arxiv.org/html/2511.00865v3)
- RecStep: transitive closure, reachability, program analysis on multicore. **[verified]** — [arXiv 1812.03975](https://arxiv.org/pdf/1812.03975)
- Nemo vs VLog including SNOMED ontology. **[verified]** — [arXiv 2308.15897](https://arxiv.org/pdf/2308.15897)
- VFLog: standard Datalog + knowledge-graph reasoning workloads. **[verified]** — [arXiv 2501.13051](https://arxiv.org/abs/2501.13051v1)
- DuckDB: LDBC graphs (SNB) for USING KEY and pathfinding. **[verified]** — [DuckDB blog](https://duckdb.org/2026/08/25/how-duckdb-runs-recursive-ctes-faster)
- Headline numbers (all author-reported): FlowLog vs Soufflé DOOP geomean 3.68x at 32 threads; Andersen 11.7x vs Soufflé at 4 threads; Soufflé 1.6x faster on CSPA httpd at 4 threads. GPUlog up to 45x vs Soufflé. VFLog >200x vs CPU columnar engines. SRDatalog 21-47x geomean. egglog 4.96x vs Soufflé on points-to. Brie 4x vs B-tree on points-to. Ascent ~Soufflé/Datafrog, ~100x vs Flix. DLSQL-on-Umbra 5.46x geomean vs Soufflé at 8 threads; on DuckDB 0.68x. — sources as cited in Q1/Q2 above.

### Inferences
- Nearly all headline numbers are self-reported by system authors and use different thread counts/hardware; Soufflé is the common denominator baseline. For mentat, the transferable micro-benchmarks are TC/Reach/SG on a graph stored as EAV ref datoms, and a small Andersen/CSPA instance.

### Gaps
- No neutral third-party "empirical evaluation of Datalog engines" study from 2020-2026 was retrieved in this session (searches returned author papers only).
- LUBM results for RDFox/Nemo not retrieved.
