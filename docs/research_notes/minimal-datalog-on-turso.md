# A minimal Datalog on Turso

2026-12-22. Proposal plus measurements, all on the pinned `turso_core`
0.9.0-pre.9. Scripts: [datalog-lab/](datalog-lab/README.md). The wider field is
covered in [the state-of-the-art report](../reports/Datalog%20state%20of%20the%20art.md);
this note only adds what bears on the redesign.

## Recommendation

1. **Replace `datoms` with typed n-ary relations**, one table per relation, as
   in Soufflé and Cozo. An attribute is just a relation with two columns, and
   so is a graph edge.
2. **Make rules the unit of evaluation.** Each rule's result is a set, so
   duplicates are removed between rules, not only at the end.
3. **Own the fixpoint loop** in Rust, one SQL statement per rule and delta.
   Use `WITH RECURSIVE` only as a shortcut for simple linear rules.
4. **One mechanism for keys, upserts, lattices and choice:** a relation may
   declare a key and a merge (`replace`, `first`, `min`, `max`).
5. **Graph queries are path expressions that desugar to rules.** No separate
   graph store.
6. **Don't rely on Turso's materialized views for joins yet.** Their
   maintenance scans the other join input for every changed row.

## What to take from each project

| Project | Take | Leave |
|---|---|---|
| [tiny-sqlite-datalog](https://www.philipzucker.com/tiny-sqlite-datalog/) | A relation is a table with a unique key over all columns; `INSERT OR IGNORE` gives set semantics; rowids act as timestamps, so an insert-only table is its own delta | Its single statement with `rowid > ? OR rowid > ?`: up to 40x slower here than one statement per delta |
| [Datalite](https://www.philipzucker.com/datalite/) | One statement per body atom, strata from the rule graph, negation as `NOT EXISTS` | new/delta table copies where rowids are enough (2x slower here) |
| [Zucker's notes](https://www.philipzucker.com/notes/Languages/datalog/) | Subsumption as the "master feature" (shortest path, lattices, provenance); need-sets as hand-written magic sets | |
| [Soufflé](https://souffle-lang.github.io/relations) | Typed relations; indexes derived from the rules' search patterns; [choice-domain](https://souffle-lang.github.io/choice) (a functional dependency, first tuple wins); proof trees built only on request | C++ code generation; components |
| [Cozo](https://docs.cozodb.org/en/latest/stored.html) | Key/value column split; [history per relation](https://docs.cozodb.org/en/latest/timetravel.html), not global; min-like aggregates [allowed in recursion](https://docs.cozodb.org/en/latest/queries.html) | |
| [DDlog](https://github.com/vmware-archive/differential-datalog) | Input and output as changes to relations | The engine: everything in memory, schema changes need a recompile, archived 2026-07-13 |
| [DBSP](https://arxiv.org/abs/2203.16684) | The rule for join deltas, `ΔA⋈B + A⋈ΔB + ΔA⋈ΔB`, which semi-naive also uses | Nested streams for recursion: state grows with the number of iterations |
| [Logica](https://github.com/evgskv/logica) | Precedent for the split: plain SQL for shallow recursion, a driver loop for deep | |

## Measurements

### Schemas

Same source rows (15 Pokédex tables, 665,810 learnset rows), three layouts:

- **A**: today's `datoms`, 4,117,269 datoms.
- **B**: one typed table per attribute, `(e INTEGER PRIMARY KEY, v <type>)`,
  refs indexed on `v`.
- **C**: typed n-ary relations, indexes picked by hand for these queries.

Time in ms. Result hashes agree wherever a query finished. The queries are
reconstructions of the TODO's Q1a-Q2, whose originals are gone, so compare
within this table only.

| | A, engine's order | A, hand order + hints | B | B + ANALYZE | C | C + ANALYZE |
|---|---|---|---|---|---|---|
| Q1a Flamethrower by egg group | 149 | 19.9 | 145 | 7.9 | 120 | **1.3** |
| Q1b pairs sharing an egg group | >20,000 | >20,000 | >20,000 | >20,000 | 9,595 | **1,326** |
| Q1c Flamethrower in SV | 79 | 17.4 | 101 | 2.7 | 76 | **0.8** |
| Q2 weak to Poison, Brine, Ice Beam | 15,614 | 139 | 47 | 47 | 21 | **20** |
| Q3 Pikachu's SV learnset | 60 | 3.1 | 96 | 0.7 | 70 | **0.45** |
| Q1b written as rules | 117 | 25 | - | 10.8 | - | **10.7** |
| File size | 561 MB | | 63 MB | | 39 MB | |

What this shows:

- **Typed tables plus `ANALYZE` beat hand-ordered EAV** with no join ordering,
  affinity fix or index hints of our own. On `datoms`, `ANALYZE` misleads the
  planner (TODO §1) because one table holds every attribute.
- **Typed tables without `ANALYZE` mostly do not help.** Turso starts from the
  665,810-row table. Statistics are part of the design. Turso's own `ANALYZE`
  took 0.39 s on C, and the queries then read the same number of rows as after
  SQLite's `ANALYZE`.
- **De-duplicating between rules is a separate win, and works on any schema.**
  Q1b's cost is duplicate rows, and splitting it into rules fixes it even on
  today's `datoms` (>20 s to 117 ms).
- **How the rules are split matters.** On C + `ANALYZE`, a general
  `can(P, M)` computed in full and filtered afterwards takes 767 ms; with
  `flamethrower` pushed into it, 390 ms; with learners and their egg groups
  also reduced to a rule of their own before the self-join, 10.7 ms.
- **Size:** 155 MB of A is the transaction log and its index, which B and C
  don't have. Without them A is about 406 MB.

Loading A took 127 s through the transactor (EDN parsing, id resolution, log).
Copying the learnset into a fresh two-index relation inside Turso took 4.3 s.
Those are different jobs; the second is only a floor.

The price of leaving EAV is a variable attribute, `[?e ?a ?v]`: it becomes a
`UNION ALL` over the catalog. For one entity that took 1.0 ms over B's 73
tables, against 0.03 ms on `datoms`.

### Recursion and graphs

| Task | Method | Time |
|---|---|---|
| Full closure of a 1000-node line (499,500 rows) | `WITH RECURSIVE` | 1.85 s |
| | loop, rowid delta | 2.29 s |
| | loop, delta tables | 4.97 s |
| Closure of a 600-node line | one statement per delta | 0.95 s |
| | one statement, `OR` of deltas | 38.4 s |
| Same closure rule written non-linearly, 120 nodes, 8 rounds | one statement per delta | 0.47 s |
| | one statement, `OR` of deltas | 0.49 s |
| Reachability from one node, 100k nodes / 300k edges, cyclic | `WITH RECURSIVE` | 0.53 s |
| | loop, keeps the round | 0.71 s |
| Shortest paths from one node, same graph | loop, min-merge | 1.82 s |
| | `WITH RECURSIVE` | did not finish in 15 s |
| Connected components, same graph | loop, min-merge | 7.1 s |

- Shortest-path and component results match an independent Python reference.
- The CTE has no way to replace a worse distance, so on a cyclic graph it keeps
  producing longer ones for ever. This is the concrete reason to own the loop.
- Keeping the round costs little and gives provenance: one path to a node was
  read back in 18 ms by stepping down through the rounds.
- Components and shortest paths leave the loop after 5,000 rows: `spread.rs` settles
  the smallest value first, in memory (Dijkstra). Distances from one node take 0.57 s
  instead of 2.59, and between two nodes 1.30 instead of 5.39.
- For components that is quicker still: `spread.rs` only passes the smallest value on, in
  memory. All 100k nodes take 1.7 s instead of 10.0, and a chain of 2,000 nodes 24 ms
  instead of 12.2 s, since the loop needs a round for each step.
- The `OR` form is slow when there are many rounds, because each one rescans the
  whole relation. With few rounds the two forms tie.
- Rowid deltas are valid only inside one fixpoint run, on an insert-only
  relation without an integer key. With `INTEGER PRIMARY KEY` the rowid is the
  entity id; a merge updates in place and keeps the rowid; deletes can free
  rowids for reuse. Keyed and merged relations, and any mark kept across
  transactions, need a round or tx column.

### Incremental views and fulltext

- Views over typed relations work and stayed correct after inserts.
- **View joins never seek.** Populating a view over 20,000 rows took 0.23 s
  joined to 100 rows, 3.6 s to 1,351 and 10.1 s to 5,400. Indexes barely help.
  `emit_join_phase` in Turso's `incremental/vdbe_maintenance/join.rs` rewinds
  the inner table for each changed row.
- A three-way join view over the learnset took **279 s** to create. After that,
  1,000 inserts took 533 ms, against 56 ms for 4,000 inserts with no view.
- Views over recursive CTEs are refused.
- `CREATE INDEX … USING fts` works directly on a relation's text column, and
  its matches join to other relations like any subquery. `fulltext_values` is then not
  needed. Tested with three inserted rows only: no updates, deletes or rollback.

## The design

### Relations

```prolog
.rel species(id: int, name: text, from: species?)  key id
.rel pokemon(id: int, name: text, species: species) key id
.rel learns(pokemon: pokemon, move: move, vg: version, method: method, level: int)
.rel follows(a: person, b: person)                  history
.rel dist(node: int, d: int)                        key node merge min(d)
```

| Declaration | Table | Means |
|---|---|---|
| no key | `UNIQUE` over all columns, `INSERT OR IGNORE` | a set |
| `key k` | `INTEGER PRIMARY KEY` or `UNIQUE(k)`, conflict is an error | an entity |
| `merge replace` | `ON CONFLICT DO UPDATE` | cardinality-one attribute |
| `merge first` | `ON CONFLICT DO NOTHING` | Soufflé's choice-domain |
| `merge min(d)` | `DO UPDATE … WHERE excluded.d < d` | lattice, shortest path |
| `history` (built as the default; see step 3) | the relation plus its changed and deleted rows | as-of for this relation only |

- Columns have real types, so joins seek without the affinity workaround.
- Indexes come from the rules: collect each atom's bound columns, then cover
  them with the fewest index orders, as Soufflé does.
- Rules and relation declarations live in two catalog tables.
- `ANALYZE` runs after bulk loads and when row counts drift.
- Avoid `WITHOUT ROWID`: in Turso it is close to insert-only, and the rowid
  deltas below need rowids.

### Rules

```prolog
can(P)      :- learns(P, flamethrower, _, _, _).
fire(N, G)  :- can(P), pokemon(P, N, S), egg(S, G).
pair(A, B)  :- fire(A, G), fire(B, G), A < B.        % the 10.7 ms version
```

1. Sort relations into strata by dependency; reject negation or non-merge
   aggregates inside a cycle.
2. A non-recursive rule used once becomes a subquery; one used more often, or
   one that drops columns, becomes a de-duplicated `MATERIALIZED` CTE.
   Constants and bound arguments are pushed into it first.
3. A recursive stratum becomes a loop. Each rule gives one statement per
   recursive atom, with that atom first and `CROSS JOIN` after it:

```sql
INSERT OR IGNORE INTO path
SELECT p.x, e.y FROM path p CROSS JOIN edge e
WHERE p.rowid > :lo AND p.rowid <= :hi AND e.x = p.y;
```

4. The same applies to recursion: if a query binds an argument, start from it
   (magic sets). On
   the evolution tree this cut rows read from 1,630 to 4. Keep it to the linear
   case at first.

### Graph queries

Any two columns of a relation are an edge, so `learns` is already a graph from
Pokémon to moves with version and level as edge properties.

```prolog
?- (X) -[follows+]-> (alice).                      % closure
?- (raichu) -[from* / ^species / learns.move]-> M. % sequence, inverse
?- (A) -[(road|rail)+ min cost]-> (B, C).          % shortest path
```

| Path form | Becomes |
|---|---|
| `a / b` | a join |
| `a \| b` | two rules |
| `^a` | the same table, columns swapped, using the reverse index |
| `a+`, `a*` | a linear recursive rule, started from whichever end is bound |
| `min cost` | the same rule into a relation with `merge min` |

The second form, a species' ancestors and then every move they learn, ran in
1.6 ms as SQL. Pattern matching with several edges is an ordinary rule body.

### Incremental results

Incremental queries through Turso's views were a hard requirement. For joins and
recursion the views fall short today, so the proposed replacement, not built, is:

- **Inserts:** continue the same loop with the new rows as the delta. This needs
  one statement per *changed* body atom, base relations included, and an index
  for each direction. One hand-written step, an edge added to the end of the
  499,500-row closure, produced its 1,000 new facts in 33 ms.
- **Deletes, and upserts on `merge replace`** (a delete plus an insert):
  recompute the affected strata first; add delete-and-rederive only if that is
  too slow.
- **Turso views:** use them for single-relation filters and counts. Revisit
  joins when upstream maintenance can seek.

## What this costs

- **As-of everywhere.** History is kept per relation (built as on by default), and queries that cross relations
  need every relation involved to keep it.
- **Open schemas.** A new attribute is a new relation or `ALTER TABLE`, not a
  new row. Sparse attributes can stay as two-column relations.
- **Datomic compatibility:** pull, lookup refs, tempids and `[?e ?a ?v]`.
- **Existing code.** The transactor, algebrizer and projector are built around
  `datoms`. This would be a new small crate, not a refactor.

## Earlier decisions this reopens

- **The bytecode planner (TODO §3.8a) and the join-order and statistics work
  (TODO §1).** On typed tables with `ANALYZE`, Turso's stock planner beat
  hand-ordered EAV on every query, so the case for both is weaker. It is not
  gone: see the recursion caveat below.
- **Incremental queries through Turso's views**, as above.

## Limits of these measurements

- One dataset, five queries, one connection, files on tmpfs.
- Independent runs shared the machine, pinned to separate cores. C's Q1b varied
  between 1.3 and 1.9 s.
- C's indexes were chosen knowing the queries. Automatic selection is untested.
- `CROSS JOIN` fixes the order of a whole recursive rule, and only two-atom
  bodies were tested. Longer ones need our own ordering, or a test of the stock
  planner, which has no statistics for derived relations.
- `history`, `merge first`, the syntax and automatic magic sets are proposals;
  nothing here implements them.

## Decisions (2026-12-23)

- A new crate, `crates/datalog`; the `datoms` code stays as it is.
- Prolog-style syntax, with columns by name or by position.
- Declared schemas. For an existing SQLite file, propose one from its tables.
- History on by default, off per relation; a first load writes no history rows.
- Lookup by key first, pull later, tempids only if missed.
- The bytecode planner waits until this engine is fleshed out.

## Status

Step 1 is built (`crates/datalog`): declarations, facts, keys,
rules, `not`, comparisons, parameters, a stored catalog. Its answers
match an exhaustive in-memory evaluator on random programs, and SQLite's on the
queries below.

Pokédex through the crate (`datalog-lab/pokedex.sh`, after `ANALYZE`, best of 3,
parsing and checking included), in ms. The lab column is C + `ANALYZE`, hand-written
SQL with hand-picked indexes, from another run.

| | Crate | Lab |
|---|---|---|
| Q1a | 2.4 | 1.3 |
| Q1b, split into rules | 16.4 | 10.7 |
| Q1b, written the obvious way | 88.3 | 390 (767 with nothing pushed) |
| Q1c | 1.9 | 0.8 |
| Q2 | 7.2 | 20 |
| Q3 | 0.56 | 0.45 |

Copying `move(id: M, name: flamethrower)` into `can(I, M)` is what helps the
obvious Q1b: with that switched off it takes 617 ms. The others don't change. The crate indexes only keys, whole rows and references; choosing
indexes from the rules is still to do.

### Recursion (step 2)

Built the same day: self, mutual and nonlinear recursion, `merge min` / `max`, and
`+` / `-`. A recursive relation is a STRICT temp table that a loop fills, each
round reading only the rows the last one added. It is dropped after the query.

The lab's graphs through the crate (`datalog-lab/graph.sh`, one run, returning all
rows), in seconds. All match the Python reference where there is one. The lab's
figures are hand-written statements from another run.

| | Crate | Lab |
|---|---|---|
| Closure of a 1000-node line, 499,500 rows | 3.0 | 2.29 |
| The same from one node, `left(1, Y)`, 999 rows | 0.11 | |
| The same from one node, `right(1, Y)` | 3.1 | |
| Reached from node 1, 100k nodes and 300k edges | 0.87 | |
| Distances from node 1, same graph | 2.8 | 1.82 |
| Connected components, same graph | 9.6 | 7.1 |

- **Starting point.** A constant is pushed into a recursive relation only on a
  column that every recursive call passes on unchanged. So `left(A, C) :- left(A,
  B), chain(B, C)` starts from node 1, and `right(A, C) :- chain(A, B), right(B, C)`
  computes everything first. Fixing the second is the next step.
- **Merge and order.** Inside its own recursion a `min` isn't final yet, so it may
  only feed another `min` (`D + W`, `D - W`) or be tested with `<` or `<=`. Anything
  else would depend on evaluation order and is refused.
- **Indexes.** A recursive rule adds the index it needs to the stored table, joined
  columns first. They stay when the rule is dropped.
- **Endless rules.** Only a rule that calculates can run for ever. It stops with an
  error after 10,000 rounds, which can be changed.

### Changes, history, sums and existing tables (step 3)

Also 2026-12-23. The crate docs (`crates/datalog/src/lib.rs`) describe the
language; the choices behind it:

- **History** follows the measured design: a row keeps the transaction that added
  it (null for the first load), and a table per relation keeps only rows later
  changed or deleted. `as of` puts temporary copies in front of the relations that
  changed since, so rules and recursion run unchanged. The copy is proportional to
  the relation, not to the change.
- **Sums** take every combination of matching rows, as in Soufflé. So a caller's
  condition may be pushed into a sum only if it can match at most one row (its key
  is known). `count(X)` counts different values.
- **Division by zero** has no value, so the match is dropped, `not` included.
- **Existing tables** are used in place, without history. Values are checked when
  the relation is declared. A table without a unique key is read as a set.

Cost of history, 100,000 rows of (int, int, text), one run, in ms:

| | With history | `no history` |
|---|---|---|
| First load, as facts in a program | 430 | 405 |
| Second load of the same size | 447 | 394 |
| `update` 50,000 rows (of 200,000), since batched | 230 | 179 |
| `delete` 50,000 rows | 209 | 91 |
| Count all rows as of an earlier transaction | 31 to 171 | |

`update` was 3,600 and 1,020 ms when it went row by row. It now fills a temporary
table and runs one `UPDATE … FROM`. Turso scans the whole table for that unless the
statement also says `rowid IN (SELECT …)`: 55 ms instead of 0.2 for one row. An
update whose key is fixed skips the temporary table (0.4 ms).

The Pokédex queries on its own 187-table file, used in place
(`datalog-lab/pokedex_tables.dl`): Q1a 4.8, Q1b 15.8, obvious Q1b 91.8, Q1c 0.6, Q2 8.3,
Q3 0.8 ms. `:propose` takes 1.0 s there, and declaring all 187 relations 0.5 s.

### Recursion from any side, paths, stored results (step 4)

2026-12-23. `demand.rs`, `path.rs` and `store.rs` explain themselves; in short:

- **Linear rules** carry the caller's value along ("go" tables), so one start costs
  what it reaches. Textbook magic sets would still build every pair on a chain.
  Distances add up along the way, for ints only, since reals would round differently.
- **Other shapes** (mutual recursion, same generation) get magic sets, with demand
  worked out from the atoms outside the recursion.
- **`p(X, Y), p(Y, Z)`** is rewritten to one step at a time, for every query.
- **`parent+` and `parent*`** become hidden relations with left-recursive rules.
- **`.store`** needs `frozen` facts. It keeps a hash of the rules and of the rows
  read, checked once per opening. Turso locks the file, so nobody else writes
  meanwhile (tested with `sqlite3`).

| Lab graph, ms | Before | Now |
|---|---|---|
| `right(1, Y)` | 3,207 | 109 |
| `left(X, 1000)` | not measured | 113 |
| closure of 120, `both` | 504 | 46 |
| `reach_r(1, X)`, call last | not measured | 1,109 |
| `dist_r(1, X, D)`, call last | not measured | 4,352 |
| label of one node | 10,055 (all of them) | 2,300 |

Where it costs more: with 900 of 999 starts wanted, `right(X, Y), tag(X, big)` takes
5.0 s, against 3.6 s for the whole closure. With one start it is 8 ms against 3.0 s.
We don't count the starts first.

Stored: looking up `left` or `comp` takes 0.2 to 3 ms; filling them takes 5 and 10 s
once, and took the file from 11 to 39 MB. On the Pokédex the obvious Q1b takes 1.4 ms
instead of 89, but the first query after opening takes 134 ms, to check 624,000 rows.

### Less waiting (2026-12-24)

| | Before | Now |
|---|---|---|
| Shortest paths from one node to all, 100,000 nodes and 300,000 edges | 2.6 s | 0.6 s |
| Connected components, same size | 10.0 s | 1.7 s |
| `as of` for the sum of one group, 200,000 rows | 128 ms | 14 ms |
| First query after opening, 624,000 rows | 102 to 128 ms | 10 to 15 ms, up to 40 after many small writes |
| `match` that finds 71,000 of 100,000 texts | 90 ms | 19 ms |
| Making the index for `match`, 100,000 texts | 0.79 s | 0.55 s |
| Its size | 11.9 MB | 9.3 MB |

- **Nothing in the file tells that another program wrote to it.** Turso doesn't keep
  SQLite's change counter, and SQLite doesn't raise it in WAL mode. A checksum doesn't
  help, since reading the rows is most of the time: hashing takes about a third.
- **So triggers write it down** (`seal.rs`), for each table that a stored result or an
  index for `match` reads. Left to do their work they cost 1.8 µs a row, so our own
  transactions switch them off with a flag, and take them away after 1,000 rows. One
  row then takes 0.28 ms instead of 0.24, 900 rows 5.0 instead of 3.1, and 5,000 rows
  19.6 instead of 15.3. Small tables have them too: without them, SQL
  from another connection went unnoticed.
- **Turso's `INSERT` takes some 440 ns a row**, also from another table. So a `match`
  that finds much reads the relation and adds the scores in Rust.
- **`SELECT DISTINCT` goes away** where the answer has a key of every atom.
- **A write can set off more than itself**: triggers of others, `ON DELETE CASCADE`,
  `ON CONFLICT REPLACE`, or a second relation for the same table. Then nothing that is
  stored is taken for right without looking (`side_effects` in `seal.rs`).
- **Rows are found by `_rowid_`**, not `rowid`, which can be the name of a column.
- **The numbers of texts** are kept as runs. After a first load that is one row.

## Next steps

See `TODO.md`. Any time: importing a database with history, counting the starts before recursing from them,
   paths with alternatives and inverses.
