# Datalog Evaluation and Query Optimization: State of the Art (classic to 2026)

Scope: algorithms for evaluating and optimizing Datalog, read with one target in mind: a small embedded engine (a Datomic-like EAV store over a SQLite-style B-tree engine, with its own planner that emits bytecode) serving low-latency interactive queries.

All DOIs cited below were checked against Crossref, and the arXiv IDs 2202.10390, 2203.16684, 1310.3314, 1203.1952, 1803.09930 and 2112.01132 against the arXiv API, in this session. How to read these notes: claims marked "verified" were checked against primary sources fetched or searched in this session (December 2026). Claims about classic papers (1986–2016) rest on well-known bibliographic facts, cited by DOI or arXiv link, and were not re-fetched; they say so where it matters. Surveys to start from are Green, Huang, Loo & Zhou, "Datalog and Recursive Query Processing", FnTDB 5(2), 2013 ([DOI](https://doi.org/10.1561/1900000017)), and Ketsman & Koutris, "Modern Datalog Engines", FnTDB 12(1), 2022 ([DOI](https://doi.org/10.1561/1900000073)). Neither survey was re-fetched.

---

## 1. Bottom-up evaluation: naive vs semi-naive, negation, and aggregation in recursion

### Takeaway
Semi-naive evaluation (SNE) with stratified negation is still the default in every production engine: Soufflé, RecStep, FlowLog, egglog, and the GPU engines. Two lines of work changed the picture after 2015. The first is recursion through aggregates: monotonic aggregates and BigDatalog, then a semiring/POPS theory (Datalog°) that says when such programs converge. The second is evidence that SNE's breadth-first order is not always best, for example Formulog's "eager" depth-first evaluation (OOPSLA 2024). For an embedded EAV engine: build SNE over delta relations plus stratified negation first. Add lattice/min/max aggregates in recursion only for monotone cases.

### Cited Findings
- **Classic SNE and stratification.** Naive evaluation re-fires every rule on the full relations each round. SNE rewrites each recursive rule into k variants, one per recursive body atom, with that atom restricted to the previous round's delta Δ. Stratified negation evaluates strata in topological order of the predicate dependency graph. Both are textbook material, surveyed in [Green et al. 2013](https://doi.org/10.1561/1900000017) and [Ketsman & Koutris 2022](https://doi.org/10.1561/1900000073) (not re-fetched).
- **Soufflé as a staged SNE compiler.** The Soufflé CAV 2016 paper treats semi-naive evaluation as an "interpreter" and specializes it with Futamura projections: P_RAM = Mix(Int_dl, IDB). This produces a relational-algebra-machine (RAM) program, which a second projection turns into C++ — [Soufflé: On Synthesis of Program Analyzers, CAV 2016](https://souffle-lang.github.io/pdf/cav16.pdf) (verified via search snippet).
- **Alternatives to SNE order.** Bembenek, Greenberg & Chong, "Making Formulog Fast: An Argument for Unconventional Datalog Evaluation", OOPSLA 2024 (Distinguished Artifact Award), drop SNE's breadth-first rounds for **eager evaluation**, a concurrent depth-first traversal of the inference space. Reported results on SMT-heavy Formulog benchmarks: mean **5.2×** (Formulog interpreter, eager mode) and **7.6×** (eager evaluation added to compiled Soufflé) over off-the-shelf compiled Soufflé. Conventional optimizations alone gave 2.2×. The interpreter change was a short method that puts δ-predicates first, plus about 200 lines of Java. The paper "adds nuance to the conventional wisdom that semi-naive evaluation is the one-size-fits-all best Datalog evaluation algorithm" — [arXiv 2408.14017](https://arxiv.org/abs/2408.14017v1), [OOPSLA'24 page](https://2024.splashcon.org/details/splash-2024-oopsla/97/Making-Formulog-Fast-An-Argument-for-Unconventional-Datalog-Evaluation) (verified via search summary).
- **Semiring / POPS Datalog (Datalog°).** Abo Khamis, Ngo, Pichler, Suciu & Wang, "Convergence of Datalog over (Pre-) Semirings", PODS 2022, pp. 105–117, [DOI 10.1145/3517804.3524140](https://doi.org/10.1145/3517804.3524140), [arXiv 2105.14435](https://arxiv.org/abs/2105.14435). The paper defines least-fixpoint semantics for Datalog over arbitrary (pre-)semirings and characterises when naive and semi-naive iteration converge. The journal version is J. ACM 71(2), Article 8, April 2024 (verified via search). **Best-paper status:** the NSF copy puts the paper in a "Session 3: PODS Awards" header. This session found no source that says "best paper" outright, so treat the award claim as unverified — [NSF PAR](https://par.nsf.gov/servlets/purl/10340950).
- **Program-synthesis optimization of recursive (semiring) queries.** Wang, Abo Khamis, Ngo, Pichler & Suciu, "Optimizing Recursive Queries with Program Synthesis", SIGMOD 2022 ([arXiv 2202.10390](https://arxiv.org/abs/2202.10390)), rewrites queries that aggregate over recursion (e.g., push a min or a filter through the fixpoint) using the FGH-rule. Not re-fetched.
- **Monotonic aggregates and BigDatalog.** Shkapsky et al., "Big Data Analytics with Datalog Queries on Spark", SIGMOD 2016 ([DOI 10.1145/2882903.2915229](https://doi.org/10.1145/2882903.2915229)), allow min/max/count/sum inside recursion when the aggregate is monotone. This gives efficient SSSP, connected components, and similar graph queries. Not re-fetched.
- **Well-founded semantics.** Van Gelder, Ross & Schlipf, J. ACM 1991 ([DOI 10.1145/116825.116838](https://doi.org/10.1145/116825.116838)), handles non-stratified negation with a 3-valued model. In practice it is available through tabling (XSB) rather than bottom-up engines. Not re-fetched.
- **Lattice-based Datalog.** Flix (Madsen, Yee & Lhoták, PLDI 2016, [DOI 10.1145/2908080.2908096](https://doi.org/10.1145/2908080.2908096)) and egglog support lattice-valued relations with semi-naive evaluation. egglog "supports efficient incremental execution, cooperating analyses, and lattice-based reasoning" — [egglog, PLDI 2023, arXiv 2304.04332](https://arxiv.org/abs/2304.04332) (verified).

### Inferences
- Datomic-style queries are mostly non-recursive conjunctive queries plus occasional recursive rules (e.g., ancestor or graph reachability). In that setting SNE's per-iteration overhead hardly matters. What matters most is getting the delta-rule join order right, since Δ is small and the full relations are large.
- An embedded engine should support the "aggregation over recursion" pattern (shortest path, min-label propagation) through monotone min/max aggregates. A full semiring framework can wait. Datalog° is the theory that justifies doing this safely.

### Gaps
- No public numeric comparison was found of naive vs semi-naive vs eager evaluation on point (single-answer, low-latency) queries. Formulog's results come from SMT-heavy batch workloads.
- The PODS 2022 Best Paper status of the Datalog° paper was not confirmed by a primary source.

---

## 2. Top-down and goal-directed evaluation: magic sets, demand transformation, SLG/tabling, QSQ

### Takeaway
For point queries with bound arguments (e.g., `[?e :parent "X"]` followed by an ancestor rule), goal-directed evaluation is essential: it avoids computing the whole transitive closure. There are two approaches. Magic sets / demand transformation rewrites the query so a bottom-up SNE engine can run it. Tabled top-down evaluation (SLG, XSB) runs it directly. Tekle & Liu (SIGMOD 2011) showed subsumptive tabling can beat magic sets. For an engine that already does bottom-up SNE with a bytecode planner, the most practical route is magic sets / demand transformation driven by binding patterns ("adornments"). It reuses all the bottom-up machinery.

### Cited Findings
- Magic sets: Bancilhon, Maier, Sagiv & Ullman, PODS 1986; generalized by Beeri & Ramakrishnan, JLP 1991. These are classic results, surveyed in [Green et al. 2013](https://doi.org/10.1561/1900000017) (not re-fetched).
- **Tekle & Liu, "More Efficient Datalog Queries: Subsumptive Tabling Beats Magic Sets", SIGMOD 2011, pp. 661–672**, [DOI 10.1145/1989323.1989393](https://doi.org/10.1145/1989323.1989393). It shows that subsumptive tabling reuses answers heavily and beats magic-set bottom-up evaluation. — [bibtex](https://bibtex.github.io/SIGMOD-2011-TekleL.html); DOI title confirmed via Crossref. Venue and pages verified; the benchmarks were not read.
- Subsumption-based tabling allows more answer reuse and better space usage, because answer sets for subsumed subgoals need not be stored — [XSB manual](https://xsb.sourceforge.net/shadow_site/manual1/node51.html) (verified via search snippet).
- A 2011 Utah study reports that the fastest tabling systems show about an order-of-magnitude speedup over magic-style systems for in-memory Datalog queries — [Utah collection PDF](https://collections.lib.utah.edu/dl_files/15/33/1533debe6b03dce0c65c2691f7d493200b91698e.pdf). This is a separate study and was not checked in detail.
- QSQ / QSQR (Vieille 1986) is the top-down counterpart of magic sets. Magic sets plus SNE is known to perform the same set of inferences as QSQ, up to constant factors. Classic result, not re-fetched; see [Ketsman & Koutris 2022](https://doi.org/10.1561/1900000073).

### Inferences
- **Recommendation for the target engine:** run an adornment/binding-pattern analysis on rules and apply magic sets or demand transformation only to recursive rules reached from a query with bound arguments. Non-recursive rules can simply be inlined or unfolded into the conjunctive query. That is what Datomic/Datascript-style engines effectively do with non-recursive rules.
- Tabling is attractive for very low latency on deep recursive point lookups, because it can stop early and needs no full fixpoint. However, it means a separate top-down runtime, which is a poor fit for a bytecode engine designed around B-tree cursors. Magic sets keeps one execution model.
- Magic sets can hurt when bindings are not selective. Planners usually apply it only when an argument is bound to a constant or a small set.

### Gaps
- No 2020–2026 head-to-head benchmark of magic sets vs tabling on modern engines was found.
- How magic sets interacts with WCOJ variable ordering is not covered in the sources fetched.

---

## 3. Join algorithms: WCOJ (NPRR, LFTJ, Generic Join, Free Join), factorization, and B-tree indexes

### Takeaway
Worst-case optimal joins (WCOJ) are asymptotically better on cyclic patterns such as triangles and cliques. On the acyclic, selective patterns that dominate real queries, they historically lost to binary hash joins. Free Join (SIGMOD 2023) and hybrid optimizers (Umbra, VLDB 2020) close that gap. **Leapfrog Triejoin (LFTJ) runs directly on sorted B-tree indexes.** An EAV store with EAVT/AEVT/AVET(/VAET) covering indexes already has most of the trie permutations LFTJ needs. That makes "index nested-loop joins plus a variable-at-a-time LFTJ on B-tree cursors" a natural, low-memory design for an embedded engine.

### Cited Findings
- **NPRR**: Ngo, Porat, Ré & Rudra, "Worst-case Optimal Join Algorithms", PODS 2012, [arXiv 1203.1952](https://arxiv.org/abs/1203.1952). It matches the AGM bound (Atserias, Grohe & Marx, FOCS 2008). Not re-fetched.
- **Leapfrog Triejoin**: Veldhuizen, ICDT 2014, [arXiv 1210.0481](https://arxiv.org/abs/1210.0481). It was developed at LogicBlox and is worst-case optimal up to a log factor. It "joins all input relations simultaneously without producing any intermediate results" and "can be implemented using conventional data structures such as B-trees" (verified via search snippet).
- **Generic Join**: Ngo, Ré & Rudra, "Skew Strikes Back", SIGMOD Record 2013 ([arXiv 1310.3314](https://arxiv.org/abs/1310.3314)), a simple variable-at-a-time WCOJ. Survey: [arXiv 1803.09930](https://arxiv.org/abs/1803.09930). Not re-fetched.
- **Free Join** (Wang, Willsey & Suciu, SIGMOD 2023 / PACMMOD 1(2), [arXiv 2301.10841](https://arxiv.org/abs/2301.10841), verified from the full text):
  - It unifies binary join and WCOJ in one plan type and uses a new data structure, **COLT** (Column-Oriented Lazy Trie), which unifies hash tables and tries. It can convert any binary plan into a Free Join plan that "runs as fast or faster".
  - On acyclic queries it is up to **19.36×** faster than binary join and **31.6×** faster than Generic Join. On cyclic queries it is up to **15.45×** faster than binary join and **4.08×** faster than Generic Join.
  - On the Join Order Benchmark (JOB) the geometric mean is **2.94×** faster than binary join and **9.61×** faster than Generic Join. The minimum speedup is 0.85×, i.e. some queries ran up to about 17% slower.
  - COLT averages **1.91×** over a simple lazy trie and **8.47×** over a simple trie. Vectorization adds 2.12× on average (max 5.33×).
  - The authors note that Free Join is more robust to bad plans and leave open the question of when WCOJ wins on acyclic queries.
- **Follow-up**: Kaboli, Mascolo & Shaikhha, "A Unified Architecture for Efficient Binary and Worst-Case Optimal Join Processing" (arXiv 2505.19918, May 2025, no venue listed). It supports both hash- and sort-based binary joins plus WCOJ, and reports up to **3.1× (avg 1.5×)** over a state-of-the-art Generic Join and up to **4.8× (avg 1.4×)** over Free Join — [arXiv](https://arxiv.org/abs/2505.19918) (verified).
- **Umbra hybrid** (Freitag, Bandle, Schmidt, Kemper & Neumann, "Adopting Worst-Case Optimal Joins in Relational Database Systems", PVLDB 13(11), 2020): a hash-trie WCOJ built at query time, with no precomputed sorted indexes, plus an optimizer that mixes binary and multiway joins. It reports gains of up to **two orders of magnitude** on complex analytical and graph-pattern workloads "without sacrificing any performance" on TPC-H and JOB. It also points out that EmptyHeaded/LevelHeaded depend on read-only indexes, which a general RDBMS that takes updates cannot use — [PDF](https://www.vldb.org/pvldb/vol13/p1891-freitag.pdf) (verified).
- **WCOJ for RDF and triple stores:**
  - Aberger et al., "Old Techniques for New Join Algorithms: A Case Study in RDF Processing" (2016) report that WCOJ gives up to a **6×** advantage on cyclic RDF queries, but only together with classical optimizations. Optimized index layouts alone gave up to **8×** on selective simple patterns — [arXiv 1602.03557](https://arxiv.org/abs/1602.03557) (verified via search snippet).
  - **The Ring** (Arroyuelo, Gómez-Brandón, Hogan, Navarro et al.; TODS 2024) notes that B-tree-style approaches need **six index orders** for all possible WCOJ over triples. The Ring simulates all six permutations by storing only one, in compact succinct space. Jena-LTJ keeps all six permutations, and MillenniumDB and EmptyHeaded "use many times the space required to store the graph" — [TODS'24](https://users.dcc.uchile.cl/~gnavarro/abstracts/tods24.html) (verified via snippets).
  - Gómez-Brandón, Hogan & Navarro, "Uplifting the Superpowers of Worst-Case-Optimal Join Algorithms", ISWC 2026 (to appear), evaluate non-equality filters inside the WCOJ rather than before or after it — [arXiv 2608.03840](https://arxiv.org/abs/2608.03840) (abstract only).

### Inferences
- **What EAVT/AEVT/AVET give you, qualified by mentat's actual schema.** LFTJ on an attribute-bound pattern `[?e :a ?v]` needs a trie ordered consistently with the global variable order.
  - If the order is ?e before ?v, use AEVT with prefix [a]. Mentat has this index for **every** attribute: `idx_datoms_aevt ON datoms (a, e, value_type_tag, v)`.
  - If the order is ?v before ?e, you need AVET or VAET. In mentat both are **partial indexes**:
    - `idx_datoms_avet ON datoms (a, value_type_tag, v, e) WHERE index_avet IS NOT 0`
    - `idx_datoms_vaet ON datoms (v, a, e) WHERE index_vaet IS NOT 0`

    Both appear in `crates/sqlite/db/src/db.rs:257,261` and the same DDL is in the Turso spike at `crates/turso/tests/spike.rs:103,107`. The SQLite backend also creates per-attribute "adaptive" value indexes `(a, v, e) WHERE a = X`, and a comment notes that the partial AVET index "never matches mentat's SQL" (`db.rs:567–578`).
  - Consequences:
    - For attributes with `:db/index` or uniqueness, and for refs (VAET), both variable orders are available, so LFTJ is free of variable-order constraints.
    - For other attributes, only ?e-first order is available. The WCOJ variable order is then forced, or you fall back to index nested-loop joins.
    - Indexing AVET for all attributes would remove the constraint at a storage and write-amplification cost. This is a footprint tradeoff, not a free win.
  - AVET is keyed (a, value_type_tag, v). A leapfrog intersection on ?v across two AVET cursors must therefore seek on the (tag, v) pair. Mixed-type values for one variable need care: compare tag first, which is consistent only if the tag→type mapping is total and ordered.
  - Either way you do not need all six permutations, unlike RDF stores that treat the predicate as a variable. `seek` maps directly to B-tree cursor seek-ge, so a SQLite/Turso-style B-tree can run LFTJ with no new data structures.
- **What to adopt.** Use index nested-loop / B-tree lookups as the default for selective acyclic queries, the dominant Datomic query shape. Switch to LFTJ / Generic Join over B-tree cursors for cyclic sub-patterns, or when several patterns share a variable with no selective bound. That follows the Umbra hybrid lesson.
- **Avoid building hash tables per query** (Free Join's COLT, Umbra's hash tries) in a low-footprint engine, except for large intermediate relations. Sorted B-tree indexes already provide the trie interface.

### Gaps
- No source was found on WCOJ specifically over a SQLite-style B-tree, i.e. measured cursor-seek costs.
- Whether XTDB, Datascript, or Datomic use WCOJ was **not confirmed**: the search returned nothing about those engines' internals.

---

## 4. Join ordering and cardinality estimation for recursive and triple-store queries

### Takeaway
Static cardinality estimates break down in recursion: Δ relations change by orders of magnitude between iterations. The 2023–2026 answer is **adaptive, runtime re-optimization**: Carac/ICDE 2024, plus profile-guided ordering in Soufflé. FlowLog (VLDB 2026) instead prefers robust, worst-case-safe plans. For triple stores, the classic tools are characteristic sets (Neumann & Moerkotte, ICDE 2011) and the RDF-3X exhaustive DP planner. For a small engine: cheap per-attribute statistics (counts and distinct counts from AEVT/AVET), always putting the delta first in semi-naive variants, and re-planning between iterations when |Δ| shifts a lot.

### Cited Findings
- **Carac / "Adaptive Recursive Query Optimization"** (Herlihy, Martres, Ailamaki & Odersky, EPFL; ICDE 2024, [DOI 10.1109/ICDE60146.2024.00035](https://doi.org/10.1109/ICDE60146.2024.00035), [arXiv 2312.04282](https://arxiv.org/abs/2312.04282)), verified:
  - Relation cardinalities can change unpredictably during a single recursive query, so static estimates are unreliable.
  - Atom order within a rule does not change semantics but does change performance.
  - Its "Adaptive Metaprogramming" moves join-order optimization and code generation to runtime. It uses Scala 3 multi-stage programming and a Futamura projection, and can either interpret the plan or compile it.
  - Reported speedups: up to **2400×** over unoptimized queries and **4×** over hand-optimized queries (v1). The v2 revision and posters say up to **5000×** and **6×** — [EPFL poster](https://ic-services.epfl.ch/posters/appdemosposters_get/%7Bf8cd3903-48dd-4c0b-8ab1-fcccfe1c1391%7D/Carac-Poster-v2.pdf).
- **Cardinality bounds for recursive relations.** Fattebert et al., "Cardinality Estimates for Recursively Defined Relations in Datalog", is described as an extended abstract of a PODS 2026 paper. It adorns rules so that asymptotic bounds on recursive result sizes can be computed — [CEUR Vol-4302](https://ceur-ws.org/Vol-4302/paper4.pdf) (verified via snippet only).
- **FlowLog** (Zhao, Yu, Rao, Frisk, Fan & Koutris; VLDB 2026 / PVLDB vol 19; [arXiv 2511.00865](https://arxiv.org/abs/2511.00865)) builds an explicit relational IR per rule, separate from recursive control. It analyzes each rule's join graph to avoid pathological join orders, aiming for robustness over finding a single optimal plan, and adds recursion-aware "Boolean/algebraic specialization". It runs on Differential Dataflow and supports both batch and incremental Datalog. The project wiki reports DOOP points-to analysis results vs Soufflé: faster on **20/20**, geomean **3.68×** (1.45–5.50×), but higher peak memory (Soufflé/FlowLog memory geomean **0.45×**). A release build takes about 16 minutes — [GitHub wiki](https://github.com/flowlog-rs/flowlog/wiki) (verified via search).
- **Soufflé index selection.** Subotić, Jordan, Chang, Fekete & Scholz, "Automatic Index Selection for Large-Scale Datalog Computation", PVLDB 12 (VLDB'19), compute the **minimum number of indexes** covering all search patterns. They frame it as a minimum chain cover on a partial order of search signatures, solved by bipartite matching (Dilworth's theorem) — [project page](https://souffle-lang.github.io/vldb19.html), [companion arXiv 1709.03685](https://arxiv.org/abs/1709.03685) (verified).
- **Characteristic sets** (Neumann & Moerkotte, "Characteristic Sets: Accurate Cardinality Estimation for RDF Queries with Multiple Joins", ICDE 2011, [DOI 10.1109/ICDE.2011.5767868](https://doi.org/10.1109/ICDE.2011.5767868)) summarize, for each set of predicates that co-occur on a subject, the count of such subjects and the per-predicate multiplicities. This gives accurate estimates for star-shaped joins, the dominant EAV query shape. Not re-fetched.
- Recent related work: "One Join Order Does Not Fit All: Reducing Intermediate Results with Per-Split Query Plans" (arXiv 2510.25684, 2025) — [arXiv](https://arxiv.org/html/2510.25684v1) (title only).

### Inferences
- **Characteristic sets fit EAV entities well.** A characteristic set is exactly "which attributes an entity has", and it can be maintained incrementally on transact. It gives star-join estimates, e.g. for `[?e :person/name ?n] [?e :person/age ?a]`, that per-attribute independence assumptions get badly wrong.
- **Adaptive reordering is cheap for bytecode engines.** In SNE, re-plan each delta variant at the start of each iteration using the actual |Δ| and current relation sizes. Carac shows this matters most for unoptimized or user-written atom orders. An adaptive planner removes the burden of hand-ordering clauses.

### Gaps
- No source was found for "Adaptive Datalog" work beyond Carac.
- Soufflé's join-order tooling could not be verified: the user-supplied `.plan` directives, the profiler, and any profile-guided auto-scheduler. It is believed to exist but is unconfirmed.
- Whether Datomic's own query engine reorders clauses, or relies on users to order them by selectivity, was not verified.

---

## 5. Compilation strategies: interpretation vs compilation to C++, LLVM, or bytecode

### Takeaway
Soufflé's evidence is the most concrete. A well-engineered interpreter with specialized-but-"de-specialized" data structures is only **1.3–5.7× slower** than synthesized C++. Counting C++ compile time, it is **6.46× faster on the first run**. Staged / Futamura-projection approaches (Carac, Flan) let one codebase both interpret and compile. For a low-latency embedded engine whose queries are ad hoc and short, **a tight bytecode interpreter with super-instructions wins**. JIT compilation pays off only for long recursive fixpoints.

### Cited Findings
- **Soufflé Tree Interpreter (STI).** Hu, Zhao, Jordan & Scholz, "An Efficient Interpreter for Datalog by De-specializing Relations", PLDI 2021, [DOI 10.1145/3453483.3454070](https://doi.org/10.1145/3453483.3454070), verified from the full text:
  - STI is **1.32–5.67×** slower than synthesized C++ on DDisasm benchmarks, with one outlier, specrand, at up to **23×**. It is **1.41–2.2×** slower on VPC and other benchmarks.
  - Counting compilation time, it is **6.46× faster on average for the first run**.
  - The legacy Soufflé interpreter was up to **12×** slower, and **43×** slower on DDisasm.
  - **Super-instructions**, which fuse common operations to cut dispatch, give an average **13.75%** speedup.
  - Static dispatch over specialized index types (no dynamic adapter) gives **24.4%** on average and up to **55%**.
  - Naive interpreters for imperative languages "may run hundreds or thousands of times slower".
  - Correction: a secondary source claimed the interpreter is "about two orders of magnitude slower". The primary paper contradicts this.
- **Soufflé synthesis.** Staged Futamura specialization: Datalog → RAM → C++ — [CAV 2016](https://souffle-lang.github.io/pdf/cav16.pdf). Its relation data structures are a specialized concurrent B-tree (Jordan et al., PPoPP 2019, [DOI 10.1145/3293883.3295719](https://doi.org/10.1145/3293883.3295719)) and the "Brie" trie (not re-fetched).
- **Carac** (ICDE 2024) can interpret or compile the plan at runtime using Scala 3 multi-stage programming, with Futamura-style specialization — [arXiv 2312.04282](https://arxiv.org/abs/2312.04282) (verified).
- **Flan** (Abeysinghe, Xhebraj & Rompf, POPL 2024) uses a metaprogramming framework to specialize both a semi-naive Datalog interpreter and its data structures to the input program — [PDF](https://www.cs.purdue.edu/homes/rompf/papers/abeysinghe-popl24.pdf) (verified via search summary; numbers not extracted).
- **Flix** (PLDI 2016) uses lattice-based fixpoints with semi-naive evaluation — [DOI](https://doi.org/10.1145/2908080.2908096) (not re-fetched).

### Inferences
- **Interpret, don't compile, for interactive queries.** A Datomic-like query is usually a one-shot conjunctive query that runs for milliseconds, so C++/LLVM compile latency (seconds) is never worth it. STI's 1.3–5.7× gap is the ceiling on what native compilation could buy. Super-instructions such as "seek-ge + compare-prefix + emit" and static dispatch on index type give meaningful single-digit-to-tens-of-percent gains.
- **Prefer Carac-style adaptivity to Soufflé-style ahead-of-time compilation.** Planning at runtime with real cardinalities matters more than code quality, because join order dominates with 1000×-scale swings versus a few × for compiled code.

### Gaps
- No published Datalog engine was found that emits SQLite/VDBE-style register bytecode specifically.
- Flan's and Ascent's performance numbers were not extracted.

---

## 6. Recent research directions (2022–2026)

### Takeaway
Active frontiers:
- GPU Datalog: GDlog, then column-oriented FVLog at AAAI 2025.
- Distributed WCOJ Datalog (2026).
- Datalog and equality saturation (egglog, PLDI 2023).
- Incremental and dataflow Datalog (FlowLog; DBSP, VLDB 2023).
- Semiring / provenance theory (Datalog°).
- Recursive cardinality bounds (PODS 2026).

Most target batch analytics or program analysis. The most transferable ideas for a small interactive engine are runtime re-optimization, WCOJ on sorted indexes, monotone aggregates, and incrementality.

### Cited Findings
- **GPU Datalog:**
  - **GDlog** ("Modern Datalog on the GPU", Sun, Gilray, Kumar & Micinski, [arXiv 2311.02206](https://arxiv.org/abs/2311.02206)) introduces a hash-indexed sorted array (HISA) and reports an order-of-magnitude improvement over prior work.
  - **FVLog** ("Column-Oriented Datalog on the GPU", Sun, Kumar, Gilray & Micinski, AAAI 2025, [arXiv 2501.13051](https://arxiv.org/abs/2501.13051)) reports **>200×** over CPU column-oriented systems, **2.5×** over GDlog, and **5.7×** over GPUJoin. It uses per-column radix sort. The comparisons use H100 GPUs vs an AMD EPYC CPU, so the hardware differs between engines (verified via search).
- **Distributed WCOJ Datalog.** Qi, Sun, Micinski, Gilray & Kumar, "Distributed Datalog at Scale with Worst-Case Optimal Joins" (arXiv 2610.12692, Oct 2026), describe what they believe is the first distributed-memory Datalog engine using WCOJ. It uses iterative HyperCube partitioning and reshuffles only new Δ tuples each semi-naive iteration via MPI. It was evaluated on Aurora and Polaris (Argonne). No numbers appear in the abstract — [arXiv](https://arxiv.org/abs/2610.12692) (verified).
- **egglog** (Zhang, Wang, Flatt, Cao, Zucker, Rosenthal, Tatlock & Willsey, PLDI 2023, [DOI 10.1145/3591239](https://doi.org/10.1145/3591239)) unifies Datalog and equality saturation. Semi-naive evaluation gives it incremental e-matching "for free". On a Steensgaard points-to analysis it is **4.67×** (v1) / **4.96×** (later versions) faster than Soufflé (verified).
- **Incremental Datalog:**
  - FlowLog runs on Differential Dataflow (see §4).
  - DBSP (Budiu, McSherry, Ryzhyk & Tannen, VLDB 2023), "DBSP: Automatic Incremental View Maintenance for Rich Query Languages", gives a general IVM algebra that covers recursive queries — [arXiv 2203.16684](https://arxiv.org/abs/2203.16684). The title was confirmed via the arXiv API; the content was not re-read.
- **Provenance:** "A Practical Dynamic Programming Approach to Datalog Provenance Computation" — [arXiv 2112.01132](https://arxiv.org/abs/2112.01132). The title was confirmed via the arXiv API; the content was not read.

### Inferences
- GPU and distributed work is irrelevant to a low-footprint embedded engine, except for one idea: column- or sort-based Δ handling makes deduplication and set difference cheap.
- **Incrementality is the most interesting 2023–2026 direction for a Datomic-like store.** The transaction log is a natural Δ stream. Differential-style or DBSP-style maintenance of recursive rules (materialized views) could serve repeated interactive queries in microseconds. FlowLog's numbers show the cost is higher memory, about 2.2× vs Soufflé.

### Gaps
- No recent paper was found that targets *embedded, low-latency* Datalog specifically. The literature is dominated by batch program analysis and graph analytics.
- Benchmarks of Datomic, Datascript, XTDB, or CozoDB query engines against academic engines were not found in this session.
- Classic or adjacent works not linked or verified in this session. They are worth citing but need a URL before use:
  - Mazuran, Serra & Zaniolo, monotonic aggregates, VLDBJ 2013
  - Olteanu & Schleich, factorized databases, SIGMOD Record 2016
  - Ascent (Sahebolamri, Gilray & Micinski, CC 2022) and Byods (OOPSLA 2023)
  - Differential Dataflow (McSherry et al., CIDR 2013)
  - Provenance semirings (Green, Karvounarakis & Tannen, PODS 2007)
  - RecStep (Fan, Zhu, Zeng & Koutris, PVLDB 12, 2019)
  - Vieille's QSQ (1986)
  - Magic sets (Bancilhon et al., PODS 1986; Beeri & Ramakrishnan, JLP 1991)
  - The AGM bound (Atserias, Grohe & Marx, FOCS 2008)
