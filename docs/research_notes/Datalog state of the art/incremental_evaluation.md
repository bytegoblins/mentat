# Incremental, Differential and Streaming Datalog Evaluation (IVM for recursive queries)

Scope: algorithms and systems that keep Datalog or recursive query results current as base facts change, weighted toward low-latency, small-footprint and embedded use, and toward what a Rust EAV Datalog on Turso (DBSP-style IVM) could do about recursive rules. Research date: 2026-12-11. The Turso evidence comes from a local checkout at commit `6f2c88fde6` (2026-12-10), under `~/Code/playground/turso`.

## Classic materialisation-maintenance algorithms: Counting, DRed, B/F / FBF, and their costs under deletion

### Takeaway
No single algorithm is best. In Motik et al.'s large empirical study, FBF (DRed plus backward chaining) was best on small updates, which are the common case. Counting had the largest break-even point against full rematerialisation, but it costs memory proportional to the rule instances fired, and it was the weakest on small updates. DRed needs no extra memory, but it overdeletes along long inference chains and is the worst on average.

### Cited Findings
- Survey framing:
  - Counting-style algorithms keep, per fact, a counter of its derivations and delete the fact when the counter reaches zero. "All such approaches apart from one are applicable only to nonrecursive rules." They "require additional memory to store the counters."
  - DRed "first eagerly overdelete[s] all facts that depend (possibly indirectly) on a deleted fact, and then ... rederive[s] all facts that still hold". It does "not require any additional memory and can handle recursive rules". However, overdeletion and rederivation "can be very inefficient, particularly when facts participate in long inference chains."
  - Source: Motik, Nenov, Piro, Horrocks, "Maintenance of Datalog Materialisations Revisited", preprint submitted to Elsevier, Oct 2019 — [PDF](https://www.cs.ox.ac.uk/boris.motik/pubs/mnph19maintenance-revisited.pdf)
- Gupta, Mumick and Subrahmanian's 1993 counting and DRed are the reference algorithms. The 2019 paper presents the first counting algorithm that correctly handles recursive Datalog with stratified negation. It is based on seminaïve evaluation and stores a "trace": the multiset of facts derived in each seminaïve iteration of each stratum. Updating means updating every per-iteration multiset — [Motik et al. 2019](https://www.cs.ox.ac.uk/boris.motik/pubs/mnph19maintenance-revisited.pdf)
- Counting's memory drawback: "facts are associated with counters whose count is, in the worst case, determined by the total number of rule instances fired by the seminaïve algorithm" — [Motik et al. 2019](https://www.cs.ox.ac.uk/boris.motik/pubs/mnph19maintenance-revisited.pdf)
- Classic DRed formulations repeat inferences: "if k atoms matching a rule are deleted, the same rule instance will fire k times". Some variants also copy the old materialisation instead of updating in place, which is "very inefficient, particularly on small updates". The paper gives an optimised DRed that never repeats derivations and works in situ, and uses stratification to limit overdeletion — [Motik et al. 2019](https://www.cs.ox.ac.uk/boris.motik/pubs/mnph19maintenance-revisited.pdf)
- The Backward/Forward (B/F) algorithm (AAAI 2015, implemented in RDFox) combines backward and forward chaining. It checks immediately whether a fact being deleted has an alternative derivation, rather than overdeleting first — [AAAI 2015, Motik, Nenov, Piro, Horrocks](https://ojs.aaai.org/index.php/AAAI/article/view/9409). FBF, from the 2019 paper, generalises this. It combines backward chaining with overdeletion "and uses a strategy to determine the balance between the two" — [Motik et al. 2019](https://www.cs.ox.ac.uk/boris.motik/pubs/mnph19maintenance-revisited.pdf)
- Hybrids: Hu, Motik and Horrocks propose DRed^c and B/F^c, which combine DRed or B/F with counting. One variant tracks recursive and nonrecursive derivations separately, to eliminate most backward rule evaluation. Both handle recursion — [Optimised Maintenance of Datalog Materialisations (arXiv 1711.03987, AAAI 2018)](https://arxiv.org/pdf/1711.03987); [PDF](https://www.cs.ox.ac.uk/isg/people/boris.motik/pubs/hmh18optimised-maintenance.pdf)
- Empirical results of the 2019 paper:
  - Robustness tests deleted 1,000 facts from datasets of tens to hundreds of millions of facts, with n=30 samples. Counting performs the fewest derivations, then FBF, then DRed. "The number of derivations does not directly determine the performance." On small updates counting "generally exhibited the worst performance", because it must reconstruct the old and new materialisations, a cost that depends on the materialisation size rather than the update size.
  - Large-update (scalability) tests: counting achieved the largest break-even points (how much can be deleted before maintenance costs more than recomputation) and "is the best on average, followed by FBF and then DRed".
  - Conclusion: "FBF seems to offer the best performance on small updates, which are very common in practice."
  - Source: [Motik et al. 2019](https://www.cs.ox.ac.uk/boris.motik/pubs/mnph19maintenance-revisited.pdf)
- Pathological case: on ClarosLE, a symmetric and transitive relation forming cliques, DRed and FBF were not robust. Their running times varied by orders of magnitude depending on which facts were deleted, because "both materialising and maintaining a symmetric and transitive relation require cubic time". The authors suggest specialised modules, such as BFS-based clique detection — [Motik et al. 2019](https://www.cs.ox.ac.uk/boris.motik/pubs/mnph19maintenance-revisited.pdf)
- The authors prove that no algorithm is optimal on all inputs. An optimal algorithm might require "explicitly storing and indexing all derivation trees, but it is unclear whether such a solution would be practical due to excessive memory use" — [Motik et al. 2019](https://www.cs.ox.ac.uk/boris.motik/pubs/mnph19maintenance-revisited.pdf)
- Rete networks, from production-rule systems, solve the same "continuous view maintenance" problem. However, "the number of partial rule instantiations ... can be exponential in the size of the rules", so their memory needs can be very high — [Motik et al. 2019, related work](https://www.cs.ox.ac.uk/boris.motik/pubs/mnph19maintenance-revisited.pdf)

### Inferences
- Interactive, small-transaction workloads like mentat's favour DRed-family algorithms with an eager alternative-derivation check (B/F or FBF style). Plain counting helps only when updates are large or memory is plentiful.
- Counting maps naturally onto Z-set weights (see DBSP below). With recursion, though, naive derivation counts can be infinite or unstable on cyclic graphs. The 2019 recursive-counting algorithm avoids this only by keeping per-iteration multisets, which is the same "per-iteration state" cost DBSP pays.
- Transitive closures over cyclic or symmetric attributes (e.g. `:sameAs`-like or bidirectional refs in EAV) are the known worst case for every general algorithm. These may merit special-case operators.

### Gaps
- The original Gupta-Mumick-Subrahmanian 1993 SIGMOD paper was not fetched. Its description here comes from the Motik et al. survey.
- I could not confirm which maintenance algorithm current RDFox releases ship by default.
- Absolute wall-clock numbers from the 2019 tables were not extracted, only the qualitative rankings.

## Differential dataflow / timely dataflow, DDlog, Materialize, and newer DD-based Datalog engines

### Takeaway
Differential dataflow (DD) maintains iterative and recursive computations incrementally using partially ordered (outer time × iteration) timestamps and indexed "arrangements". Materialize exposes this as `WITH MUTUALLY RECURSIVE`, production-ready since 2023. DDlog, VMware's Datalog-to-DD compiler, has been archived (GitHub repo archived 2026-07-13). The main practical criticism of DD-based Datalog is memory: DDlog used about 5× the memory of newer engines.

### Cited Findings
- DD collections carry a multiplicity coordinate alongside each datum. DD extends Timely with incremental `map`, `filter`, `reduce` and `join` — [declarative-dataflow README](https://docs.rs/crate/declarative-dataflow/latest/source/README.md)
- Shared Arrangements (McSherry, Lattuada, Schwarzkopf, Roscoe, PVLDB 13(10), 2020, pp. 1793-1806) introduces "indexed views of maintained state that allow concurrent queries to reuse the same in-memory state". The abstract-level claim is "orders of magnitude improvements in query installation latency" plus improved update latency and memory, gained by eliminating per-query indexes. It names Datalog-based program analysis as a workload where DD outperforms other systems — [arXiv 1812.02639](https://arxiv.org/pdf/1812.02639); [VLDB listing](https://mail.vldb.org/pvldb/volumes/13/paper/Shared%20Arrangements%3A%20practical%20inter-query%20sharing%20for%20streaming%20dataflows)
- DDlog compiles Datalog to Differential Dataflow and is MIT-licensed — [VMware Research](https://research.vmware.com/publications/differential-datalog); [Ryzhyk & Budiu paper](https://mihaibudiu.github.io/work/ddlog.pdf)
- DDlog status: the GitHub page shows "This repository was archived by the owner on Jul 13, 2026. It is now read-only," under the `vmware-archive` organisation. The README does not name a successor — [GitHub vmware-archive/differential-datalog](https://github.com/vmware-archive/differential-datalog). DDlog's authors Budiu and Ryzhyk co-wrote DBSP and went on to Feldera (per the DBSP paper's author list) — [DBSP arXiv](https://arxiv.org/pdf/2203.16684)
- FlowLog (Zhao, Yu, Rao, Frisk, Koutris, Fan; arXiv 2511.00865, v3 Nov 2025) is a Datalog engine on DD with a per-rule IR:
  - It uses integer diffs for incremental workloads and Boolean diffs for batch workloads, to save memory.
  - On DOOP it uses about 4 GB versus about 20 GB for DDlog, roughly 3.5× less on average, but still 2-3× more than Soufflé.
  - The paper notes that prior studies found DDlog memory "can be orders of magnitude higher than alternatives", and that DDlog's Rust compilation often takes more than 100 s.
  - Loading the 1.2 GB Andersen input takes 4.6 s in FlowLog, 54 s in Soufflé and 66.7 s in DDlog.
  - The visible text reports no incremental update-latency numbers, only batch results.
  - Source: [FlowLog arXiv HTML](https://arxiv.org/html/2511.00865v3)
- Materialize: `WITH MUTUALLY RECURSIVE` accepts any `SELECT` as a recursive definition, without SQL'99's syntactic restrictions. "Differential Dataflow has always been capable of efficient incremental maintenance of iterative dataflows." The post (Alexander Alexandrov, 2023-07-12) gives no performance or memory numbers — [Materialize blog](https://materialize.com/blog/recursive-ctes-in-materialize/)
- Materialize recursion details:
  - Recursive CTEs support an optional `RECURSION LIMIT` with `RETURN AT` or `ERROR AT` behaviour — [Materialize docs](https://materialize.com/docs/sql/recursive-ctes/)
  - The extended clause was announced in the changelog on 2024-12-23 — [changelog](https://materialize.com/changelog/2024-12-23-recursive-ctes/)
  - Earlier history: [McSherry, "Recursion in Materialize"](https://materialize.com/blog/recursion-in-materialize/)
- Materialize has an engineering post on DD memory management — [Managing memory with differential dataflow](https://materialize.com/blog/managing-memory-with-differential-dataflow/) (not read in detail)

### Inferences
- DD and DDlog prove that recursive IVM with arbitrary deletions is practical. The cost is resident indexed state per operator and per iteration, which is the opposite of "small footprint". DDlog's archival plus FlowLog's memory measurements suggest DD-style Datalog is not a natural fit for an embedded store without heavy state engineering.
- Sharing arrangements across queries (one index per attribute, reused by every live query) matters most for a database with many concurrent live queries, such as an EAV store backing a reactive UI. Turso already gets this partly "for free", because base tables are their own integrals (see below).

### Gaps
- I did not retrieve quantitative numbers from the original Naiad/DD CIDR 2013 paper (McSherry, Murray, Isaacs, Isard).
- No Materialize latency or memory figures for recursive views were found.
- No incremental-update latency numbers for FlowLog or DDlog were found in the fetched text.

## DBSP, Feldera, and what Turso's DBSP-style IVM supports

### Takeaway
DBSP handles recursion with nested streams: an outer time for input changes and an inner time for fixpoint iterations. This lets it incrementalise any stratified Datalog program, but space is proportional to the number of fixpoint iterations. Feldera ships this as mutually recursive views (least-fixpoint semantics, auto-`DISTINCT`, no window functions). Turso's IVM explicitly rejects recursive CTEs, is still experimental, and does not run in MVCC mode. Turso's regular engine, by contrast, has supported `WITH RECURSIVE` in beta since late 2026.

### Cited Findings
- DBSP (Budiu, McSherry, Ryzhyk, Tannen; PVLDB 16, VLDB 2023) — [VLDB PDF](https://www.vldb.org/pvldb/vol16/p1601-budiu.pdf); [arXiv 2203.16684](https://arxiv.org/pdf/2203.16684)
  - Core model:
    - Streams of Z-sets, built from lifting and the delay operator z⁻¹.
    - Linear operators are incrementalised for free.
    - Bilinear joins do work proportional to the size of the changes, but must store integrated state.
    - Incremental `distinct` runs in O(|change|) time.
  - Recursion: two operators are added, δ0 (builds a nested stream) and ∫ (collapses it). The resulting fixpoint circuit "effectively implements the semi-naïve evaluation algorithm", and stratified Datalog with negation is supported (§5.1).
  - Incremental recursion (§6): "The circuit receives a stream of updates to input relations, and for every update recomputes the fixed point. To do this incrementally, it preserves the stream of changes to recursive relations produced by the iterative fixed point computation, and adjusts this stream to account for the modified inputs."
  - Time complexity: "The incrementalized circuit performs the same number of iterations as the non-incremental circuit in the worst case."
  - Space complexity: integration and differentiation of a nested stream use memory proportional to Σ_{t2} ‖Σ_{t1} s[t1][t2]‖. "Effectively we cache results of fixed point iterations from earlier timestamps ... Notice that space is proportional to the number of iterations of the inner while loop."
- Fixpoint detection in DBSP:
  - Yang, Chajed and Reps (arXiv 2610.00530, 2026-09-30) show that the commonly suggested "FirstZero" strategy, which stops when an iteration produces a zero delta, "is unsound, even in naturally arising cases". Exact fixpoint detection is impossible for arbitrary DBSP circuits.
  - They define "internal convergence" (state-stability) with a sound and complete detector. It is complete for Datalog, nested while-queries and their incremental versions, and is verified in Lean.
  - Source: [arXiv 2610.00530](https://arxiv.org/abs/2610.00530)
- The `dbsp` Rust crate exposes `recursive` on child circuits to build a nested circuit computing mutually recursive Z-set streams — [docs.rs dbsp recursive.rs](https://docs.rs/crate/dbsp/latest/source/src/operator/recursive.rs)
- Feldera recursive views — [Feldera docs: Mutually-Recursive Queries](https://docs.feldera.com/sql/recursion/); [Feldera blog](https://feldera.com/blog/recursive-sql-queries-in-feldera)
  - Syntax: `DECLARE RECURSIVE VIEW` forward declarations.
  - Semantics: "Mutually recursive views start out empty and are computed iteratively until they reach a stable state" (least fixpoint, not SQL's standard semantics). "All mutually recursive views are automatically treated as DISTINCT."
  - Supported operators: joins of all kinds, aggregation, `GROUP BY`/`HAVING`, `EXCEPT`, `INTERSECT`, and others. Window functions are not supported.
  - Non-terminating recursive queries can be written.
  - Recursion runs inside one circuit step, so no intermediate output is visible.
  - Known limitation: "Recursive queries mixed with streaming annotations currently can not leverage garbage collection."
  - The blog says the implementation is incremental, but defers the explanation to a future post and gives no benchmarks.
- A third-party gap analysis (pg_trickle, 2026-02-28) describes Feldera's recursion as truly incremental fixpoint, in contrast with its own "recomputation-diff" approach for recursive views. This is not a benchmark — [pg_trickle gap analysis](https://pgxn.org/dist/pg_trickle/0.9.0/plans/ecosystem/GAP_ANALYSIS_FELDERA.html)
- Turso IVM status, from the local checkout at commit 6f2c88fde6 (2026-12-10):
  - `IVM_COMPAT.md`: materialized views are "an experimental Turso extension" and "Must be enabled with the experimental views option". Persistent format stability is experimental. "Experimental MVCC mode | ❌ No". "Recursive CTEs | ❌ No | Turso's regular engine does not currently support these either." That last row is stale: the file was last changed 2026-10-21 — [IVM_COMPAT.md](https://github.com/tursodatabase/turso/blob/main/IVM_COMPAT.md)
  - Turso's regular engine does have recursive CTEs:
    - `core/translate/recursive_cte.rs` was added 2026-07-29.
    - Commit 2924858edb (2026-11-30) changed the SQL reference to "Recursive CTEs (`WITH RECURSIVE`) are in beta."
    - Source: [docs/sql-reference/statements/select.mdx](https://github.com/tursodatabase/turso/blob/main/docs/sql-reference/statements/select.mdx)
  - The IVM planner rejects recursion: `core/incremental/vdbe_maintenance/plan.rs:215` has `Plan::RecursiveCte(_) => return unsupported("recursive CTEs")`, and `:299-300` rejects `Table::RecursiveCteInput` ("recursive CTE inputs"). It also rejects `ORDER BY`, `LIMIT`, window functions, uncorrelated subqueries, `WITHOUT ROWID` base tables, non-deterministic expressions, and custom collations on grouping keys — [plan.rs](https://github.com/tursodatabase/turso/blob/main/core/incremental/vdbe_maintenance/plan.rs)
  - Architecture, from `docs/ivm-vdbe-rewrite-writeup.md` — [writeup](https://github.com/tursodatabase/turso/blob/main/docs/ivm-vdbe-rewrite-writeup.md)
    - The old interpreted IVM engine was deleted. Maintenance is now an operator DAG (`Scan`, `Alias`, `Filter`, `Project`, `Pad`, `Join`, `Aggregate`, `SetOp`) compiled into an ordinary VDBE subprogram. Storage format is `DBSP_CIRCUIT_VERSION = 2`.
    - Join and state handling:
      - Joins read post-statement state: `dA ⋈ B_new + A_new ⋈ dB − dA ⋈ dB`.
      - "Base tables are their own integrals", so no copy is kept.
      - Outer joins are composed from join plus anti-join plus pad.
      - Semi and anti joins keep per-row multiplicity and match counts.
    - Deltas and change capture:
      - Deltas are consolidated before every stateful merge.
      - One DBSP step is one SQL statement.
      - Change capture uses a connection-local, transaction-wide log, separate from CDC.
    - Composition:
      - Materialized views can depend on other materialized views, with maintenance in dependency order, including read-your-own-writes.
      - Multiple references to a non-recursive CTE "may currently duplicate its subgraph".

### Inferences
- Turso today gives mentat incremental maintenance only for non-recursive strata: joins, semi and anti joins (negation), aggregates and set operations, stacked through views-on-views. Recursive rules need a different mechanism. Realistic options, in order of effort:
  1. Maintain non-recursive rule bodies as Turso materialized views. Recompute each recursive stratum with a `WITH RECURSIVE` query (now beta in Turso) or mentat's own seminaïve loop, when a base relation it depends on has a non-empty delta. Then diff the result against the stored extent so downstream views see a Z-set delta. This is the "recomputation-diff" approach pg_trickle uses.
  2. Run mentat's own DRed or B/F maintenance for recursive strata. Insertions use seminaïve evaluation seeded with the delta, which is cheap and monotone. Deletions overdelete, then check for alternative derivations by backward chaining. Persist only the materialised extent; no per-iteration state is needed.
  3. Implement DBSP nested-stream recursion inside Turso's operator DAG. This is the most general option, but storage cost scales with the number of iterations (graph diameter for transitive closure). It also needs a sound convergence test; the "FirstZero" pitfall is documented in arXiv 2610.00530.
- For mentat's footprint goals, options (1) or (2) match the Motik et al. evidence (FBF/B/F best for small updates, no extra memory) better than (3). Option (3) mainly pays off for deep recursion with frequent, large updates.
- Because Turso joins read the post-statement base table rather than a copy, a mentat-side DRed implementation could likewise read new state from the EAV indexes directly. It would only need the deleted-fact delta, which Turso's change log already captures per statement.

### Gaps
- No Feldera benchmark for incremental recursive queries (latency or memory) was found. The promised Feldera blog post on incremental recursion was not located.
- I did not verify whether Turso has an issue or roadmap item for recursive IVM.
- I did not measure Turso IVM per-statement maintenance latency.

## Incremental Datalog for program analysis and IDEs: IncA / Laddder, Soufflé incremental, CodeQL, Glean, Salsa

### Takeaway
IDE-oriented incremental Datalog has reached about 10 ms update latency for whole-program, lattice-based analyses (Laddder, PLDI 2021). Soufflé's line of work found that pure incrementality loses to recomputation on large changes, which motivated "elastic" switching. Glean takes a coarser approach: stacked databases with ownership-tracked derived facts.

### Cited Findings
- IncA (OOPSLA 2018, lattice-based analyses): "incremental analysis updates within milliseconds" after an initial analysis of "a few tens of seconds", for intra-procedural analyses (abstract-level claim) — [IncA OOPSLA 2018 PDF](https://voelter.de/data/pub/inca-oopsla2018.pdf). Related: [Incrementalizing inter-procedural program analyses](https://szabta89.github.io/publications/inca-ic-2019.pdf); [IncA recursive aggregation](https://www.pl.informatik.uni-mainz.de/files/2020/08/inca-recursive-aggregation.pdf)
- Laddder (Szabó, Erdweg, Bergmann, "Incremental Whole-Program Analysis in Datalog with Lattices", PLDI 2021):
  - The previous Datalog solver needed tens of seconds to update analysis results.
  - "Laddder responds to virtually all code changes within 10 ms."
  - It was motivated by the observation that small changes regularly caused update times comparable to full reanalysis.
  - This is an abstract-level claim — [PDF](https://www.pl.informatik.uni-mainz.de/files/2021/04/inca-whole-program.pdf); related thesis [Mainz](https://openscience.ub.uni-mainz.de/handle/20.500.12030/5617)
- Soufflé incremental:
  - Zhao, Subotić and Scholz prototyped incremental Datalog in Soufflé (SAPLING 2019) — [abstract](https://comp.anu.edu.au/sapling/2019/abstracts/zhao-abstract.pdf); [slides](https://comp.anu.edu.au/sapling/2019/slides/zhao-slides.pdf)
  - The motivating slides note security analyses taking "up to 2 weeks for OpenJDK" — [slides](https://comp.anu.edu.au/sapling/2019/slides/zhao-slides.pdf)
  - Their PPDP 2021 paper (Zhao, Raghothaman, Subotić, Scholz) proposes "elastic" Bootstrap-Update evaluation. It switches between full recomputation and incremental updating because recomputation wins for large input changes — [PPDP 2021 PDF](https://davidwzhao.github.io/pdf/PPDP2021.pdf)
  - Companion work does incremental debugging and rollback using provenance, evaluated with Doop on DaCapo — [Cambridge core reader](https://www.cambridge.org/core/product/B95F33BD5A3D55E58F8B4A68F4437595/core-reader)
- Glean (Meta):
  - Incremental indexing stacks a new DB on an old one and hides changed units (`glean create --repo <new> --incremental <old> --exclude A,B,C`).
  - Derived facts carry ownership sets, so they are visible only when their sources are.
  - Computing ownership cost 2-3% at indexing time for Python, and was within noise for Hack (snippet-level).
  - Sources: [Glean blog](https://deploy-preview-389--fb-oss-glean.netlify.app/blog); [Glean/Query/Incremental.hs](https://hackage-content-origin.haskell.org/package/glean-0.1.0.0/candidate/src/glean/db/Glean/Query/Incremental.hs)
- LogicBlox work on incremental maintenance for Leapfrog Triejoin, the worst-case-optimal join used in LogicBlox Datalog, is relevant to indexed, trie-ordered EAV storage — [arXiv 1303.5313](https://ar5iv.labs.arxiv.org/html/1303.5313) (not read in depth)
- Theory lead: "Fixing Incremental Computation: Derivatives of Fixpoints, and the Recursive Semantics of Datalog" (Alvarez-Picallo et al., ESOP 2019) — [arXiv 1811.06069](https://arxiv.org/pdf/1811.06069)

### Inferences
- The IDE result (10 ms whole-program updates) shows that interactive latencies are achievable for recursive Datalog with lattices. However, it relies on specialised, in-memory, DRed-like support for monotone aggregation, not a general SQL IVM engine.
- The "elastic" lesson applies directly to mentat. Any recursive-stratum maintenance should fall back to recomputing when the delta is large relative to the extent. Motik et al.'s break-even analysis quantifies the same idea.
- Glean's ownership sets are a coarse provenance scheme. They are cheaper than per-fact derivation counts and fit batch or "layered" updates better than fine-grained live updates.

### Gaps
- No primary source was found for CodeQL's current incremental evaluation in the CLI or for diff-informed analysis. A search snippet mentioned a Semmle paper on incremental QL Datalog evaluation tested on more than 800 queries, but I could not identify or verify the source.
- Salsa / rust-analyzer red-green demand-driven incrementality (https://github.com/salsa-rs/salsa) was not researched in this pass. It is memoised function-level invalidation, not Datalog IVM.
- No latency numbers for elastic Soufflé were extracted. I did not verify whether elastic incremental evaluation shipped in a Soufflé release.

## Reactive / live queries in the Datomic family and local-first apps

### Takeaway
The Datomic and Datascript family mostly does not maintain Datalog results incrementally. Instead it re-runs queries on transaction notifications: tx listeners, posh's pattern-based filtering, or Datomic's tx-report-queue. True differential Datalog over Datascript-style data was attempted in 3DF / declarative-dataflow on DD. Newer local-first stacks (TanStack DB) embed a TypeScript differential-dataflow implementation.

### Cited Findings
- Datascript provides tx listeners that fire on every transaction (2019 community discussion). 3DF was seen as "very promising" and DD as "probably the right solution", but 3DF is in Rust, so arbitrary Clojure functions cannot run in reactive queries — [Clojurians log 2019-05-13](https://clojurians-log.clojureverse.org/datascript/2019-05-13)
- 3DF / declarative-dataflow is "a reactive query engine built on Differential Dataflow" with a Datalog frontend that scales across workers — [declarative-dataflow README](https://docs.rs/crate/declarative-dataflow/latest/source/README.md)
- Electric Clojure describes itself as a "full-stack differential dataflow framework" for interactive web products, with client/server code split by the compiler — [Electric docs](https://docsearch.algolia.com/mcp/docs/repo/hyperfiddle/electric). The "differential" here refers to reactive UI/network propagation, not Datalog IVM.
- TanStack DB is built on a TypeScript implementation of differential dataflow — [GitHub TanStack/db](https://github.com/TanStack/db)
- Relic is an in-memory Clojure database with incrementally maintained materialized views — [wotbrew/relic](https://www.github.com/wotbrew/relic)

### Inferences
- For mentat's reactive use, a common pragmatic design is:
  1. Use Turso IVM for non-recursive live queries.
  2. For recursive or unsupported queries, use attribute-level change filtering (posh-style): re-run only queries whose attribute set intersects the transaction's datoms.
  3. Add true recursive IVM later.
- Datalog-native IVM has seen little production adoption in this ecosystem. Systems consistently fall back to re-query on notification.

### Gaps
- I did not fetch primary sources for posh's implementation, Datomic's `tx-report-queue` semantics, or Electric's current (2026) status.
- I found no published latency or memory numbers for Datascript or posh reactive queries.

## Practical costs: memory of arrangements and indexes, update latency numbers

### Takeaway
The dominant cost of incremental recursion is state.
- DBSP and DD keep indexed integrals per stateful operator and, for recursion, per iteration.
- Counting keeps derivation counts proportional to rule instances fired.
- DRed and B/F keep nothing beyond the materialisation, but pay in CPU on deletions.

Published latency numbers for interactive cases are 10 ms-class (Laddder), and "milliseconds" for IncA intra-procedural analyses.

### Cited Findings
- DBSP: the I (integration) operator uses O(|R[t]|) memory, the size of the accumulated collection. Joins require stored integrated state. Recursive incremental circuits use space "proportional to the number of iterations of the inner while loop" — [DBSP arXiv](https://arxiv.org/pdf/2203.16684)
- Turso avoids one copy by using base B-trees as integrals, and avoids keeping an "old" copy of inputs by computing join deltas against new state. Stateful nodes still own state: aggregate accumulators and value multisets, per-branch set-op membership counts, anti-join match counts, and output arrangements for join-probed nodes — [Turso IVM writeup](https://github.com/tursodatabase/turso/blob/main/docs/ivm-vdbe-rewrite-writeup.md)
- DD-based Datalog memory:
  - DDlog used more than 20 GB versus FlowLog's 4 GB on DOOP. FlowLog was still 2-3× above Soufflé.
  - Prior studies found DDlog "orders of magnitude" higher.
  - Source: [FlowLog](https://arxiv.org/html/2511.00865v3)
- Shared arrangements reduce memory and installation latency by sharing indexes across queries (abstract-level claim) — [arXiv 1812.02639](https://arxiv.org/pdf/1812.02639)
- Counting memory is worst-case proportional to the total rule instances fired. Optimal maintenance might require storing all derivation trees, which is likely impractical — [Motik et al. 2019](https://www.cs.ox.ac.uk/boris.motik/pubs/mnph19maintenance-revisited.pdf)
- Glean ownership tracking costs 2-3% at index time for Python (snippet-level) — [Glean blog](https://deploy-preview-389--fb-oss-glean.netlify.app/blog)
- Laddder handles virtually all code changes within 10 ms; the previous solver took tens of seconds — [Laddder PDF](https://www.pl.informatik.uni-mainz.de/files/2021/04/inca-whole-program.pdf)

### Inferences
- For an embedded EAV store, per-iteration recursive state (DBSP option) for a transitive closure of diameter d costs up to d copies of the changed portions of the closure. DRed or B/F costs zero extra storage but more work per deletion. The latter better fits a "small footprint" goal.

### Gaps
- No apples-to-apples latency or memory benchmark comparing DBSP/Feldera, DD/Materialize and DRed/RDFox on the same recursive workload was found.
- No Turso IVM benchmark numbers were found.

## Provenance, semirings, and Z-set formulations for weighted deltas

### Takeaway
Z-sets (integer-weighted multisets) are the shared algebra of DD and DBSP. Turso's IVM is built on them, and they generalise counting-based maintenance. For recursion, raw counts are not well-behaved, so systems either apply `distinct` per iteration (DBSP, Feldera auto-DISTINCT) or track per-iteration multisets (recursive counting). Richer provenance (derivation trees, ownership sets) is the costly end of the spectrum.

### Cited Findings
- DBSP models data as Z-sets. Set semantics needs `distinct` and relies on inputs being sets ("𝑎 ∪ 𝑏 = distinct(𝑎 + 𝑏)"). Incremental distinct is O(|change|) — [DBSP arXiv](https://arxiv.org/pdf/2203.16684)
- Feldera makes all recursive views `DISTINCT` "to prevent unbounded growth from duplicate rows" — [Feldera docs](https://docs.feldera.com/sql/recursion/)
- Turso: "every edge carries a z-set delta ... persistent state is the integral of a delta". Deltas are consolidated by summing weights of equal rows and dropping rows that cancel. Any retraction of a row the operator does not hold is treated as corrupt state — [Turso IVM writeup](https://github.com/tursodatabase/turso/blob/main/docs/ivm-vdbe-rewrite-writeup.md)
- FlowLog switches the diff type: integer diffs for incremental work, Boolean for batch, to save memory. This is a semiring choice exposed as an engineering knob — [FlowLog](https://arxiv.org/html/2511.00865v3)
- The recursive counting algorithm keeps multiset traces per seminaïve iteration. Derivations "is often orders of magnitude larger than the number of derived facts" (justification counts, in the TMS discussion) — [Motik et al. 2019](https://www.cs.ox.ac.uk/boris.motik/pubs/mnph19maintenance-revisited.pdf)
- Derivatives of fixpoints and the semantics of incremental recursive Datalog are formalised in [arXiv 1811.06069](https://arxiv.org/pdf/1811.06069). This is a lead only; not read in depth.

### Inferences
- mentat can use Turso Z-set weights as derivation counts for non-recursive rules, which is exactly GMS93 counting. For recursive strata, it should store sets, not counts, and use DRed or B/F for deletions. Alternatively, it could adopt DBSP's per-iteration state if it builds nested circuits.

### Gaps
- I did not research provenance-semiring IVM work (Green, Karvounarakis, Tannen 2007 and successors) or 2023-2026 papers on semiring-based incremental Datalog.
- I found no source quantifying the overhead of provenance polynomials versus Z-sets in an IVM engine.
