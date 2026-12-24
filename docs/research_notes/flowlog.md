# FlowLog: what it is, and what we can borrow

2026-12-23. Desk research: the paper, the source and the authors' result files were
read; nothing was built or run. Repository links are pinned to commit `7357375`
(2026-12-21).

Labels: **[paper]** is a claim by the authors, **[source]** is something read in code,
docs or result files, **[inference]** is ours.

## Summary

- FlowLog compiles Datalog to Differential Dataflow. That part of its reputation is true;
  "successor to DDlog" is true of the niche only, not of the code or the authors.
- **The paper's engine and today's engine are different programs.** Today's generates
  Rust, orders joins more simply, and dropped the paper's semijoin pre-filtering.
- With 64 threads it is fastest on 36 of 41 workloads, with 4 on 21. With one thread, as we
  run, it was slower than DuckDB and Umbra on most of the few workloads measured.
- Its best idea for us is newer than the paper: inputs are declared `static`, `append` or
  `mutable`, and the compiler works out what each result needs.
- Borrow that for `.store` first; four smaller ideas are in section 6.
- Embedding it is a bad idea: rules are fixed at build time, and all state is in memory.

## 1. What it is

| | |
|---|---|
| Authors [paper] | Hangdong Zhao (Microsoft Gray Systems Lab); Zhenghong Yu, Srinag Rao, Simon Frisk, Paraschos Koutris (UW-Madison); Zhiwei Fan (Meta) |
| Paper | [arXiv 2511.00865](https://arxiv.org/abs/2511.00865), v4, November 2025; PVLDB 19(3), VLDB 2026 |
| Licence | MIT or Apache-2.0 ([README][readme]) |
| Activity | Created August 2025; about 580 commits, 100 of them since 2026-11-16; 88 stars. Two people wrote most of it |
| Releases | `flowlog-compiler` 0.9.1 and `flowlog-runtime` 0.7.1, 2026-11-23. Many are marked breaking |
| Status, in its own words | "under active development; interfaces may change" |
| Open bugs | Include wrong answers: [#761](https://github.com/flowlog-rs/flowlog/issues/761) drops a join condition |
| Testing | About 140 fixture programs, and real benchmarks compared with Soufflé's output ([tests/README.md][tests]) |

**Terms.** *Timely Dataflow* runs a graph of operators on many threads.
*Differential Dataflow* (DD) adds operators that take changes as input and give changes
as output. Every row travels as `(data, time, diff)`, where `diff` says how many copies
were added or removed. An *arrangement* is DD's in-memory index, which operators can share.

**Relation to DDlog.** Both turn Datalog into DD programs.
[DDlog](https://github.com/vmware-archive/differential-datalog) was VMware's and is
archived. The paper calls it a baseline that "directly code-generates Datalog into
lower-level DD without a distinct optimization phase", and names memory as its main
problem. FlowLog's own roots are in RecStep, an earlier engine that ran Datalog as SQL:
Fan and Koutris worked on both. DDlog's authors, Ryzhyk and Budiu, are on the
[DBSP](https://arxiv.org/abs/2203.16684) paper, which Feldera is built on, so by people
Feldera is the closer heir. **[inference]**

**Two engines, one name.** Take care which one a claim is about:

| | Paper ([archived repo](https://github.com/flowlog-rs/vldb26-artifact)) | Today ([flowlog](https://github.com/flowlog-rs/flowlog)) |
|---|---|---|
| Runs by | interpreting a plan | generating Rust and calling `cargo build` |
| Join order | searches rooted join trees by cost | follows a join tree, or the written order |
| Semijoin pre-filtering | optional | removed ([#365](https://github.com/flowlog-rs/flowlog/pull/365)) |
| Batch or incremental | chosen when building the engine | declared per input |

The paper counts per-program compilation against DDlog ("often >100s"). FlowLog now has
that step too. We found no current figure for it.

## 2. The language

The syntax is Soufflé's, and the grammar is one file: [grammar.pest][grammar]. **[source]**

```prolog
.decl Edge(a: int32, b: int32, w: int32) append
.input Edge(IO="file", filename="Edge.csv", delimiter=",")
.decl Dist(n: int32, d: min<int32>)
Dist(1, 0).
Dist(y, d + w) :- Dist(x, d), Edge(x, y, w).
.output Dist
```

| Feature | FlowLog |
|---|---|
| Types | 8 to 64-bit ints, signed and unsigned; `f32`, `f64`; `string`; `bool`; tuples, subtypes, unions, algebraic data types |
| Negation | `!Atom(..)`. Through recursion it only warns ([stratifier/core.rs][strat]); Soufflé refuses it |
| Aggregates | `count`, `sum`, `min`, `max`, `mean` in a rule's body, not in recursion |
| Recursive min and max | A column type, `min<int32>` or `max<..>`; one per relation ([lattice.md][lattice]) |
| One row per key | Soufflé's `choice-domain` |
| Arithmetic | The usual operators, `%`, `^`, bit operations |
| Own functions | `.extern fn`, written in Rust |
| Components, `.include`, `.plan` | Yes |
| Input and output | CSV, the host program, SQLite files ([sqlite.md][sqlite]) |

**Missing, compared with Soufflé:** general subsumption, `eqrel` (union-find relations),
magic sets, inline relations and storage hints are not in the grammar. Proof trees
(provenance) aren't mentioned in anything we read.
**Compared with DDlog:** no vectors, sets or maps as column types, and no functions
written in the language itself.

**Demand.** Asking `Tc(1, y)` computes the whole closure. Pushing constants down was
proposed and closed without merging ([#512](https://github.com/flowlog-rs/flowlog/pull/512));
magic sets are an open request ([#513](https://github.com/flowlog-rs/flowlog/issues/513)).
Our `demand.rs` is ahead here.

## 3. From program text to dataflow

All **[source]**, in today's repository:

| Step | Where | What happens |
|---|---|---|
| Parse | [flowlog-parser/src][parser] | Includes, components, type checks, constant folding, pruning |
| Stratify | [stratifier/core.rs][strat] | Groups mutually recursive rules, orders the groups, works out mutability |
| Plan one rule | [rule_planner.rs][ruleplan] | Local filters and semijoins, joins, filter push-down, fusing maps |
| Choose the next join | [join_order.rs][joinorder] | Section 4.2 |
| Share work | [stratum_planner/dedup.rs][dedup] | Section 4.4 |
| Choose column orders | [physical_layout][layout] | A search for layouts that need less sorting; its score "knows no row counts" |
| Generate Rust | [stratum/recursive.rs][recursive] | One DD scope per recursive group |
| Build | [flowlog-compiler/src/build.rs][build], or `build.rs` through [flowlog-build][fbuild] | `cargo build --release` |
| Run | [flowlog-runtime/src/operators][ops] | Joins, dedup, lattices, on DD 0.26 and Timely 0.32 |

A recursive group becomes a loop in six steps: outside collections enter, a feedback
variable is declared for each relation, the rule bodies run, each relation's results are
merged, the merged rows are fed back, and the result leaves.

## 4. The key ideas

The examples share one graph, where `reach` is "reached from 1":

```text
edge: 1→2  2→3  3→4  1→3
reach(1).
reach(Y) :- reach(X), edge(X, Y).
```

### 4.1 Recursion kept apart from the rule's plan

Each rule becomes an ordinary relational plan (joins, maps, filters). Whether it runs
once or in a loop is decided around it. For the rule above the plan is "join `reach` and
`edge` on X, keep Y". The loop only says that `reach` is fed back. So every optimisation
of a plan works in and out of recursion.

We already have this split: `parts` in `compile.rs` writes the join, and `Delta` and
`Loop` say which rows it reads.

### 4.2 Join order without statistics

Inside a loop the sizes of relations are unknown and keep changing, so the paper ranks
plans by shape. A step costs the number of variables it handles, and a plan costs its
most expensive step. Take nodes that reach a target in two hops:

```text
r(X) :- edge(X, Y), edge(Y, Z), t(Z).
edge ⋈ edge first:  X, Y, Z  → cost 3
t ⋈ edge first:     Z, Y     → cost 2, and Z can be dropped at once
```

The second never lists all two-hop paths. The search tries each atom as the root of a
join tree (a tree whose edges link atoms with the most shared variables).
[The archived optimizer](https://github.com/flowlog-rs/vldb26-artifact/blob/HEAD/src/optimizing/src/optimizer.rs)
does what the paper says.

**Today it is simpler.** If the body has a join tree, only neighbours in it are joined
([acyclic.rs][acyclic]). If not, the written order is kept, skipping cross products
([cyclic.rs][cyclic]). A `.plan` fixes the order. Worst-case optimal joins are marked as
work in progress.

### 4.3 Sideways information passing

*Sideways information passing* (SIP) means using one atom to shrink another before the
real join. A *semijoin* does that: keep the rows of A that have a match in B. With
`t = {4}`:

```text
edge2(Y, Z) :- edge(Y, Z), t(Z).          % only 3→4 is left
edge1(X, Y) :- edge(X, Y), edge2(Y, _).   % 2→3 and 1→3
r(X)        :- edge1(X, Y), edge2(Y, _).
```

The paper does this in two passes over a rule, in both directions. In its Table 2, one order
of a DOOP rule takes 346.5 s with nothing, 343.6 s with planning only and 20.5 s with SIP
only. The runs there that ended out of memory are the other way round: planning saves them,
and SIP alone doesn't.

**It was removed** in #365, which states no reason. The next change,
[#368](https://github.com/flowlog-rs/flowlog/pull/368), says of ordinary semijoins that each
one keeps an index in memory and maintains it, which can cost more than the rows it saves.
That probably holds for SIP too. **[inference]** Now each filter is applied to one atom, and
copied elsewhere only where it shrinks a join that nothing else would
([pushdown.rs][pushdown]). On DOOP that saved about 10% of the arrangements.

### 4.4 Sharing work between rules

Each intermediate result gets a *canonical form*: which relations it reads, which columns
are equal, which filters apply, with variable names removed. Equal forms are computed
once. In `r` above, both uses of `edge` need it by some column:

```text
edge(X, Y) by its 2nd column, edge(Y, Z) by its 2nd column  → one index, used twice
```

The current version goes further than the paper: a result can also be served from
another with the same rows but other columns. [canonical-form.md][canonical] argues why
equal forms always mean equal rows.

### 4.5 Batch and incremental: what `diff` has to hold

Node 3 is reached twice, over 1→3 and over 2→3.

- **Counting:** `reach(3)` has diff 2. Delete `1→3` and it is 1, so 3 is still reached.
  This handles deletions, and costs a number for every row. On a cycle a plain count isn't
  enough: with 2→3 and 3→2, the two keep each other alive after the edge leading to them is
  gone. DD gets it right because it keeps the changes of each round apart.
- **Presence:** the diff holds nothing at all, only "it is there". Less memory, but a row
  can't be taken back.

The paper picks one for the whole program: presence for batch, counts for incremental.
**Today each input says how it may change**, and results follow
([mutability.md][mutability]):

| Input | Allows | Weight |
|---|---|---|
| `static` | one load | presence |
| `append` | insertions | presence |
| `mutable` | insertions and deletions | a signed count |

| A rule uses | Its result is |
|---|---|
| joins, unions, filters | the most changeable of its inputs |
| `not F` | as without it if `F` is static, else `mutable` |
| an aggregate, or a `min<..>`/`max<..>` column | `static` if everything it reads is, else `mutable` |

Why `not` matters: with `safe(X) :- reach(X), not blocked(X)`, *adding* `blocked(3)`
*removes* `safe(3)`. So an insert-only input still causes deletions further on. In the
authors' transitive closure test, ten rounds of appends took 3.65 s and 354 MB as
`append`, against 12.15 s and 1,042 MB as `mutable`. **[source]**

### 4.6 Min and max inside recursion

Put the value in the `diff` and let "adding" two diffs mean taking the smaller one. With
weights 1→3 = 5, 1→2 = 1, 2→3 = 1:

```text
round 1: dist(3) = 5
round 2: dist(3) = min(5, 2) = 2     % only this improvement goes to the next round
```

The trap is a rule that copies the value elsewhere. `seen(X, D) :- dist(X, D)` in the same
loop would keep `seen(3, 5)` for ever. FlowLog gave such wrong answers
([#600](https://github.com/flowlog-rs/flowlog/issues/600)). It now refuses the copy, but
says that whether arithmetic keeps the order "is not checked".

We refuse both already: `check_merge` in `check.rs` requires an expression that rises with
the value, and a relation without `merge` can't share a recursion with one that has it.

### 4.7 Newer work, not merged

- **Delta joins** ([#532](https://github.com/flowlog-rs/flowlog/pull/532)): for each changed
  atom, look the others up in indexes and store nothing in between. Triangles took 50% less
  time and 77% less memory, while some other rules got slower. Our loop statements, one per
  recursive atom with index lookups, already have this shape. **[inference]**
- **A "lite" engine** without Timely or DD
  ([#743](https://github.com/flowlog-rs/flowlog/pull/743)): on a policy program run once per
  request, the median went from 29.2 ms to 1.09 ms. Starting a dataflow is expensive for
  small jobs.

## 5. The evaluation

**Set-up [paper].** 41 program and data pairs: graph queries (reachability, shortest paths,
components, closure), program analysis (Andersen, CSPA, DOOP, DDISASM, Polonius), Galen and
CRDT. Against compiled Soufflé, RecStep, DDlog, DuckDB and Umbra. Two 32-core AMD EPYC 7543,
256 GB, 4 and 64 threads, 900 s limit.

| | 4 threads | 64 threads |
|---|---|---|
| FlowLog is fastest [paper; our count from Table 1 agrees] | 21 of 41 | 36 of 41 |
| Soufflé's time / FlowLog's | 2.8 | 5.0 |
| DDlog's | 5.0 | 11.7 |
| RecStep's | 3.9 | 6.4 |
| DuckDB's | 1.4 | 3.7 |
| Umbra's | 1.2 | 2.6 |

The ratios are **our** geometric means over pairs that both engines finished. That leaves
out timeouts, and DuckDB and Umbra ran only about half the pairs.

**Memory [paper].** On four workloads, 3.5 times less than DDlog on average, but 2 to 3 times
more than Soufflé. The current README says 3.87 times faster than Soufflé on DOOP with 16
threads, while Soufflé needs 0.61 times the memory.

**Where it loses.** Few, heavy rounds: Reach on Twitter takes 94.8 s against DuckDB's 62.9
with 64 threads. With 4 threads, Soufflé wins all three CSPA inputs, and Umbra wins CRDT and
Polonius by 3 to 4 times.

**With one thread [source].** From the authors' own
[scalability.txt](https://github.com/flowlog-rs/vldb26-result-reproduction/blob/HEAD/table/scalability.txt),
execution without loading, in seconds:

| | FlowLog | DuckDB | Umbra |
|---|---|---|---|
| Closure, G10K | 395 | 89 | 86 |
| Components, Orkut | 312 | 120 | 112 |
| Bipartite, Netflix | 120 | 18 | 18 |
| CSDA, PostgreSQL (720 rounds) | 43 | 105 | 350 |

So the speed comes from many cores, except with very many small rounds.

**How fair is it?** Broad, with published scripts. But:

- **Optimisations.** The paper says Table 1 used all of them. The published
  [benchmark.sh](https://github.com/flowlog-rs/vldb26-result-reproduction/blob/HEAD/tool/experiment/benchmark.sh)
  passes no `-O` flag, without which the archived engine uses only hints in the program,
  and the 23 programs we checked have none. We can't tell what the authors ran.
- **They don't always help.** In Table 2, DOOP's rule in its original order takes 14.6 s with
  both optimisations and 11.7 s with neither. In another order, planning alone takes
  343.7 s against 16.7 s with neither. Their value is avoiding disasters: of 91 orders,
  25 failed without them and none with them.
- **Soufflé.** The published script times it with its profiler on (`-p`) and shows no use of its
  auto-scheduler. The paper says it uses "only hard-coded listing orders", but
  [Soufflé documents](https://souffle-lang.github.io/autotuning) an auto-scheduler that works
  from a profile. Reporting the median over reordered rules also penalises engines that keep
  the written order.
- **Components and shortest paths** exclude Soufflé for lack of recursive aggregates, though
  its subsumption can express them, as FlowLog's own [lattice.md][lattice] notes.
- **Integers only.** Texts were hashed before the runs.
- **Incremental runs** aren't in the evaluation, though the title is about incrementality.

## 6. What to borrow

What doesn't carry over is most of the engine: bushy plans, diff types and
multi-threading depend on operators that keep state in memory and run side by side. We send
one SQL statement at a time to a nested-loop engine. The ideas about *what to compute* do
carry over.

**Done on 2026-12-23: 1, 2 and 3.** What we measured:
- 1: with a stored closure of 60,000 edges in trees, one new edge takes 0.4 ms, 1,000 take
  80 ms and 10,000 take 0.76 s. Computing it again takes 3.3 s. Deletes and
  updates follow too, by taking out what may be lost and deriving it again (see
  `follow.rs`): 1 to 4 ms for most edges of a tree or of many small cycles, against 1.3 to
  4 s. In a graph where every node leads to every other we give up, which takes up to a
  quarter longer than computing again at once.
- 2: starting from each value is faster up to about half of all values, for chains, trees,
  layers and random graphs. Beyond that we compute everything. `right` also had a slow last
  join, which grew with the square of the starts: from all 500 nodes of a chain, 5.5 s before
  and 0.66 s now.
- 3: Turso orders these joins well by itself. Of all orders of one rule over relations of
  1,500 rows, the slowest took 173 s before and 8.9 ms now. The fastest was 8.4 ms before.

### 1. Let `.store` follow insertions

- **Idea:** the table in 4.5. For each stored relation, work out whether an insertion into a
  changing input can only add rows. If yes, continue the loop from the new rows. Otherwise
  recompute as now: after a delete or an update, and where the relation reads something that
  changes through `not` or any aggregate in a head (`sum`, `count`, `min`, `max`).
- **`merge` needs care.** `dist` itself can continue from new edges. A relation that reads its
  value can't: with `far(X) :- dist(X, D), D > 5`, a new edge can *remove* `far(X)`.
- **Files:** `store.rs` (drop the `frozen` requirement), `compile.rs` (a statement for each
  changed *base* atom: `Delta` covers only recursive ones), `watch.rs` and `db.rs` (hand over
  the new rows, as is done for watchers).
- **Benefit:** the first open item in TODO §0. One hand-written step added 1,000 facts to a
  499,500-row closure in 33 ms; filling it takes about 5 s.
- **Cost:** the largest of the five. Four traps:
  - New base rows can't be found by rowid where the table has an `INTEGER PRIMARY KEY`. Use
    `_dl_tx` or a temporary table.
  - A stored `merge` table has no round column.
  - The hash checked on opening has to stay right. `rows_hash` is a plain sum over rows, so
    it can be kept up to date by adding the new rows' hashes. That still leaves the full
    check on opening.
  - `as of` must not read the stored table once its inputs can change.
- **Cheap test:** first by hand, in SQL, for `left` in `datalog-lab/graph.dl`: append 1, 100
  and 10,000 edges, and compare with refilling. Then let `histories_match_the_reference` use
  `.store` over changing relations. FlowLog tests the same way: every step against a full
  recompute ([#653](https://github.com/flowlog-rs/flowlog/pull/653), open).

### 2. Count the starts before recursing from them

- **Idea:** FlowLog hesitates over magic sets because the set of wanted values can outgrow
  the relation it limits. In [#513](https://github.com/flowlog-rs/flowlog/issues/513), Polonius
  reached 8.2 million wanted rows for just ten loans; on the full input it didn't finish in
  300 s, against 46.5 s without magic sets. We can decide at run time, which a compiled program can't easily do.
- **Files:** `demand.rs` (keep both plans), `db.rs` (`run_plan`: count, then choose).
- **Benefit:** with 900 of 999 starts, 3.6 s instead of 5.0. It also limits the worst case.
- **Cost:** small to medium. Count only up to a limit, so that one start stays fast. The
  number of starts doesn't show how far each one leads.
- **Cheap test:** `right(X, Y), tag(X, big)` with 1, 10, 100, 500 and 900 starts, both ways.
  The crossing point gives the limit.

### 3. Don't join a recursion's first rows in written order

- **Idea:** avoid cross products by looking only at shared variables, as in 4.2.
- **What we do now:** for a recursion's new rows, `join_order` in `compile.rs` takes the atom
  with the most known columns next, which is close to FlowLog's rule. But the rules that
  start a recursion are joined with `CROSS JOIN` in the order written, unless they start from
  a caller's value or a `match` (`fill` in `parts`). So `p(X, Z) :- a(X), b(Z), e(X, Z)`
  pairs every `a` with every `b`.
- **Files:** `compile.rs` only.
- **Benefit:** none for well-ordered rules, very large for badly ordered ones.
- **Cost:** small. Keep the author's order unless it has a cross product that another order
  avoids. `join_order` also asks for indexes on stored tables, so decide if a statement that
  runs once deserves one.
- **Cheap test:** the paper's own method. Run each lab query with its atoms in every order
  (or 30 random ones), and compare the slowest with the fastest. That also shows how well
  Turso orders ordinary queries after `ANALYZE`.

### 4. Split wide rules where a variable can be dropped

- **Idea:** 4.2 again: join a few atoms, drop the variables nobody needs later, remove
  duplicates, go on.
- **Files:** `compile.rs`: before `select`, move such a group of atoms to its own
  `MATERIALIZED` CTE.
- **Benefit:** the lab already has both forms of Q1b: 88 ms the obvious way, 16 ms split by hand.
- **Cost:** medium. A CTE has no index of ours and hides its size from the planner, so a bad
  split is slower. Only split where duplicates are likely: a variable is dropped and no key
  makes the rows unique. Never under `sum` or `count()`, which count every match.
- **Cheap test:** split Q1a, Q1c, Q2 and Q3 by hand first. If any gets slower, the condition
  above isn't strict enough.

### 5. Choose indexes from all rules together

- **Idea:** 4.4: collect the columns each rule looks a relation up by, then share. FlowLog
  shares equal needs; [Soufflé](https://souffle-lang.github.io/relations) also covers several
  with one index, since an index on (a, b) serves lookups by a. Take Soufflé's method.
- **Files:** `compile.rs` (`needs` outside recursion), `db.rs` (`add_indexes`).
- **Benefit:** TODO already lists it. Fewer, better indexes than one for each need.
- **Cost:** medium. Each index slows every write and takes space, and Turso may pick a worse
  one.
- **Cheap test:** print the needs of the Pokédex and graph programs, work out the smallest set
  by hand, and compare it with the lab's hand-picked indexes in time and file size.

**Order.** 1 is worth the most. 3 is the cheapest, and its test is useful whatever it shows.

### Not worth borrowing

- **The SIP rewriting.** Its authors removed it, and we already copy the caller's filters into
  a rule (`guards`) and start recursion from known values.
- **Counts on every row**, which TODO §0 names as an option for deletes. In recursion they are
  wrong on cycles unless kept per round (4.5). Recompute until that proves too slow.
- **Its components program.** It passes labels around as ours does. FlowLog has no
  union-find, so it doesn't help with that TODO item.

### Embedding FlowLog itself: a bad idea

- **Rules are fixed at build time.** A program becomes Rust source and needs `cargo build`. Our
  rules arrive while the program runs and are kept in the database. This alone rules it out.
- **Memory:** inputs, indexes and results all live in memory: 2 to 3 times what Soufflé
  needs in the paper, about 1.6 times on DOOP in the current README.
- **Persistence:** none. It can write a history of changes to SQLite, but "the process is not
  resumable from an existing history", and commits use `synchronous = OFF` ([sqlite.md][sqlite]).
- **Start-up:** see the 29 ms in 4.7. One of our lookups takes 54 µs.
- **Dependencies:** Timely, DD, rayon and others, and a second bundled SQLite with its `sqlite`
  feature.
- **wasm:** Timely and DD
  [can run there](https://github.com/TimelyDataflow/timely-dataflow/issues/402), say their
  maintainers. We found nothing about FlowLog's own runtime, so that is unverified.

It could be a good **reference to test against**: a fast second opinion on large recursive
programs, outside our build. Soufflé does that job too and is more mature.

## Not verified

- We didn't run FlowLog or repeat any measurement. Figures from pull requests are their
  authors'.
- The published PVLDB version may differ from arXiv v4, which we read.
- Compile time of current FlowLog programs.
- Whether Table 1 was run with the optimisations on, and whether its Soufflé times include
  the profiler. We read the published scripts, not the authors' logs of those runs.
- "No shared code with DDlog" rests on the authors, dependencies and file layout, not on a
  comparison of the code.

[readme]: https://github.com/flowlog-rs/flowlog/blob/73573753122f868a3e176e1d45ec2f87a92b8a68/README.md
[tests]: https://github.com/flowlog-rs/flowlog/blob/73573753122f868a3e176e1d45ec2f87a92b8a68/tests/README.md
[grammar]: https://github.com/flowlog-rs/flowlog/blob/73573753122f868a3e176e1d45ec2f87a92b8a68/flowlog-parser/src/grammar.pest
[parser]: https://github.com/flowlog-rs/flowlog/tree/73573753122f868a3e176e1d45ec2f87a92b8a68/flowlog-parser/src
[strat]: https://github.com/flowlog-rs/flowlog/blob/73573753122f868a3e176e1d45ec2f87a92b8a68/flowlog-planner/src/stratifier/core.rs
[ruleplan]: https://github.com/flowlog-rs/flowlog/blob/73573753122f868a3e176e1d45ec2f87a92b8a68/flowlog-planner/src/planner/rule_planner.rs
[pushdown]: https://github.com/flowlog-rs/flowlog/blob/73573753122f868a3e176e1d45ec2f87a92b8a68/flowlog-planner/src/planner/rule_planner/pushdown.rs
[joinorder]: https://github.com/flowlog-rs/flowlog/blob/73573753122f868a3e176e1d45ec2f87a92b8a68/flowlog-planner/src/optimizer/join_order.rs
[acyclic]: https://github.com/flowlog-rs/flowlog/blob/73573753122f868a3e176e1d45ec2f87a92b8a68/flowlog-planner/src/optimizer/join_order/acyclic.rs
[cyclic]: https://github.com/flowlog-rs/flowlog/blob/73573753122f868a3e176e1d45ec2f87a92b8a68/flowlog-planner/src/optimizer/join_order/cyclic.rs
[dedup]: https://github.com/flowlog-rs/flowlog/blob/73573753122f868a3e176e1d45ec2f87a92b8a68/flowlog-planner/src/planner/stratum_planner/dedup.rs
[layout]: https://github.com/flowlog-rs/flowlog/blob/73573753122f868a3e176e1d45ec2f87a92b8a68/flowlog-planner/src/planner/program_planner.rs
[recursive]: https://github.com/flowlog-rs/flowlog/blob/73573753122f868a3e176e1d45ec2f87a92b8a68/flowlog-codegen/src/stratum/recursive.rs
[build]: https://github.com/flowlog-rs/flowlog/blob/73573753122f868a3e176e1d45ec2f87a92b8a68/flowlog-compiler/src/build.rs
[fbuild]: https://github.com/flowlog-rs/flowlog/blob/73573753122f868a3e176e1d45ec2f87a92b8a68/flowlog-build/README.md
[ops]: https://github.com/flowlog-rs/flowlog/tree/73573753122f868a3e176e1d45ec2f87a92b8a68/flowlog-runtime/src/operators
[lattice]: https://github.com/flowlog-rs/flowlog/blob/73573753122f868a3e176e1d45ec2f87a92b8a68/docs/design/aggregation/lattice.md
[canonical]: https://github.com/flowlog-rs/flowlog/blob/73573753122f868a3e176e1d45ec2f87a92b8a68/docs/design/canonical-form.md
[mutability]: https://github.com/flowlog-rs/flowlog/blob/73573753122f868a3e176e1d45ec2f87a92b8a68/docs/design/mutability.md
[sqlite]: https://github.com/flowlog-rs/flowlog/blob/73573753122f868a3e176e1d45ec2f87a92b8a68/docs/sqlite.md
