# SNaQL: what we can use from it

2026-12-24. Paper: Amir Shaikhha, Anna Herlihy, Hung Ngo, "Efficient Datalog Processing in
Recursive SQL", [arXiv 2612.37274](https://arxiv.org/abs/2612.37274), v1, 22 December
2026. Read: the paper. Its programs weren't run, and we saw no link to code.

Labels: **[paper]** is a claim by the authors, **[ours]** is something we measured or
read in our code, **[inference]** is a conclusion of ours.

## Summary

- **It solves another problem than ours.** SNaQL puts a whole recursive Datalog program
  into *one* SQL query. We run a loop of small statements over indexed temporary tables.
- **Its SQL doesn't run on SQLite**: 3.45 refuses it (section 5.4) **[paper]**. We didn't
  try Turso.
- **It says nothing about constraints**, changes to facts or stored results.
- We already do its most important step: each round joins from the new rows.
- One idea is worth testing: **make a recursive group smaller before running it.**

## What it does

SQL's `WITH RECURSIVE` shows a rule only the rows of the last round. A rule such as
`path(X, Z) :- path(X, Y), path(Y, Z)` also needs all earlier ones. SNaQL has three ways
to provide them **[paper]**:

| | How | Runs on |
|---|---|---|
| TSN | Copies all rows into each round, with a round number | DuckDB, Umbra, Hyper, PostgreSQL after a rewrite |
| ISN | The same without the number | the same |
| RSN | Reads all rows through an extension, `RECURRING` | DuckDB, Umbra |

Relations that need each other become one relation with a tag column. The language has
`not` and comparisons, but no sums, functions or `min`/`max` (section 2.1).

With RSN on Umbra, it is 3.83 times as fast as Soufflé by default on eight workloads
(geometric mean), and 2.01 times as fast as Soufflé's best join order. On DuckDB, that is 1.74
and 0.91 times. With larger groups or many rounds it can lose badly: 576 s against 40 s
on `ddisasm-z3` (table 3).

## Should we switch to one query?

**No. [inference]**

- We have no way to read all earlier rows without copying them. The paper's versions that
  copy take 1.6 to 3.6 times as long as RSN and return 12 to 28 times as many rows
  (section 7.3).
- Its slow cases come from reading everything again in each round. The authors say that
  indexes can avoid that, and that loops from outside could use them (sections 5.5, 7.1).
  That is what we do.
- They didn't compare with such loops, and quote earlier results in both directions. So
  the paper shows neither that our way is better nor that it's worse.
- Our loop also does what one query can't: stop endless rules with a clear error, start
  from known values and switch if there are too many, and settle `min` and `max` in memory.

## What we could use

### 1. Smaller recursive groups (worth testing)

If a relation in a group doesn't use itself, its rules can go straight into the rules that
read it. Then there is one table less to fill, and often fewer rounds. In the paper this
made `cspa`, a points-to analysis, 1.2 to 5.6 times as fast (section 7.3).

It can also hurt. The paper does it only for groups of three or more, and only if no rule
gets more recursive atoms (section 6.3). It keeps relations that are read elsewhere, and
those with several rules that are also read several times (section 6.1).

We don't do this **[ours]**: `follow.rs` has an `inline` for stored results, but
`compile.rs` keeps every relation of a group.

We wrote `cspa` by hand with `ValueAlias` folded into `MemoryAlias`, and ran both on random
facts (optimized build, Turso in memory, same rows found) **[ours]**:

| Values | Rows | Three relations | Two relations | |
|---|---|---|---|---|
| 60 | 109 | 16–21 ms | 10–11 ms | 1.6–1.8 times as fast |
| 120 | 802 | 400 ms | 226 ms | 1.8 |
| 200 | 2,083 | 1.3 s | 0.86 s | 1.5 |

**Built on 24 December 2026**, but not for `cspa`. With its rules as they are, folding made it
1.4 times as slow: `ValueAlias` has rules with two and three recursive atoms, and they end up
in another rule. So we fold a relation only if its rules have one recursive atom at most
(`fold` in `compile.rs`). Circles of 3 to 6 relations that each pass the one before on took
1.4 to 2.3 times less, `dyck` the same as before, and nothing we tried got slower.

What we measured first: one program on small random facts, two runs each. That's enough to try it, not to turn it
on everywhere. Paths and other relations that only need themselves gain nothing.

### 2. Skip `DISTINCT` where rows can't repeat (small)

SNaQL leaves out the removal of duplicates where it can prove that there are none
(section 5.4). We should first measure how much time ours takes.

### 3. Its workloads as benchmarks

`dyck`, `cspa`, `galen` and `andersen` have rules with two or three recursive atoms, and
groups of relations that need each other. Our measurements so far are mostly paths. They come
from the FlowLog suite, so results can be compared with both papers. The data has to be
downloaded.

### 4. Ways to run that must agree

SNaQL tests its translations against each other and against a plain evaluator. We do that
already (`set_pushdown`, `set_spread_from`, `crates/datalog-ephyra`), so there is nothing to
add. It also found wrong results and crashes in the databases themselves, as we did in Turso.

## For constraints

Nothing directly. Smaller groups would make checks of a whole graph faster only if several
relations need each other. `:- edge+(N, N)` has one, so it wouldn't change. For that,
starting from the new edges is the way (issue 5, step 3, in `docs/reviews/datalog-constraints.md`).
