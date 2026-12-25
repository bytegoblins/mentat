# Datalogs compared: features, syntax and ideas

2026-12-25. A reference for decisions about `crates/datalog`. Longer notes:
[the first proposal](minimal-datalog-on-turso.md), [FlowLog](flowlog.md), [SNaQL](snaql.md),
[planning and speed](../reports/Datalog%20state%20of%20the%20art.md).

From official documentation and papers, listed at the end. **`?`** means that we found
nothing about it on the pages we read. It may be missing, but we didn't make sure. None of the other systems was run. Our own
examples were.

## The systems

| | What it is | Where the data is | Can facts change? |
|---|---|---|---|
| **Ours** | Embedded library, compiles to SQL | Turso or SQLite file, a typed table per relation | yes, with history |
| **CozoDB** | Embedded or server database | memory, SQLite, RocksDB, Sled, TiKV | yes |
| **Datomic** | Database of facts `[entity attribute value tx]` | its own indexes on other stores | yes, nothing is overwritten |
| **LogiQL** (LogicBlox) | Commercial database with application logic inside | its own, immutable structures | yes |
| **DDlog** | Compiles rules to a program that takes changes and gives changes. Archived in July 2026 | memory | yes, that is its purpose |
| **Bloom / Bud** | Ruby language for distributed programs | memory, per node | yes, in time steps |
| **Soufflé** | Compiler for program analysis | memory, files in and out | ? |
| **FlowLog** | Soufflé's syntax on Differential Dataflow | memory, CSV, SQLite in and out | yes, incrementally |
| **Logica** | Compiles to SQL | BigQuery, DuckDB, SQLite, PostgreSQL | no statements for it found |
| **SNaQL** | Paper: a program as one recursive SQL query | the SQL database | ? |
| **egglog** | Datalog plus "these two terms are equal" | memory | facts are added, merged, made equal |
| **Mangle** | Datalog library, started at Google | ? | ? |

## Features

| | Ours | CozoDB | Datomic | LogiQL | Soufflé | DDlog |
|---|---|---|---|---|---|---|
| Typed columns | yes | yes, also coerced | per attribute | yes | yes, also records and unions | yes, also structs, `Vec`, `Map` |
| `not` | yes | yes | yes | yes | yes | yes |
| "Or" | two rules | `or`, two rules | `or`, two rules | ? | `;`, two rules | two rules |
| Recursion through several relations | yes | yes | rules can call rules | yes | yes | yes |
| Sums | `sum count min max avg` | many, also `mean`, `variance` | many, also `avg`, `median` | yes | `sum count min max mean` | `group_by` |
| Smallest value inside a recursion | `merge min/max` | `min`, `max`, `shortest` and others | ? | ? | subsumption: a better row removes a worse one | ? |
| Paths without rules | `road+`, `road*` | ready-made algorithms | ? | ? | ? | ? |
| Order, limit, offset | yes, offset needs an order | yes | ? | ? | ? | ? |
| Constraints | any condition that must not hold | `:assert`, `:ensure` | attribute and entity predicates | **any implication** `F -> G` | ? | primary keys |
| Earlier states | per relation | per relation (`Validity` in the key) | **everything** | branches | ? | ? |
| All changes of a fact | not yet | ? | `history` | ? | ? | ? |
| Results that follow changes | `.store` | triggers | ? | **all views** | ? | **all outputs** |
| Hearing of changes | `watch` | ? | transaction reports | reactive rules | ? | output changes |
| Try and undo | `what_if` | ? | `with` | branches | ? | `rollback` |
| Text search | phrases, prefixes, typos, BM25 | words, near, prefixes, TF-IDF | Lucene, not in Cloud | ? | patterns only | ? |
| Vector search | no | yes (HNSW) | ? | ? | ? | ? |
| Nested results | `pull` | ? | `pull` | ? | records | nested types |

## Syntax

### A relation, a fact, a recursive rule

```prolog
% Ours
.rel edge(a: text, b: text)
edge(x, y).
reach(A, B) :- edge(A, B).
reach(A, C) :- reach(A, B), edge(B, C).
?- reach(x, C).
```
```
# CozoDB
:create edge {a: String, b: String}
?[a, b] <- [['x', 'y']] :put edge {a, b}
reach[a, b] := *edge[a, b]
reach[a, c] := reach[a, b], *edge[b, c]
?[c] := reach['x', c]
```
```prolog
// Soufflé, FlowLog
.decl edge(a: symbol, b: symbol)        // FlowLog: string
edge("x", "y").
reach(a, b) :- edge(a, b).
reach(a, c) :- reach(a, b), edge(b, c).
.output reach
```
```
// DDlog
input relation Edge(a: string, b: string)
output relation Reach(a: string, b: string)
Reach(a, b) :- Edge(a, b).
Reach(a, c) :- Reach(a, b), Edge(b, c).
```
```clojure
;; Datomic: an attribute instead of a relation
{:db/ident :person/name  :db/valueType :db.type/string  :db/cardinality :db.cardinality/one}
[:db/add 42 :person/name "Ann"]

;; egglog
(relation edge (i64 i64))
(rule ((path a b) (edge b c)) ((path a c)))
```

### Not, sums, shortest path

| | `not` | Sum per group | Shortest path |
|---|---|---|---|
| Ours | `not edge(X, _)`, `not (edge(X, Y), Y > 5)` | `total(A, sum(K)) :- edge(A, _, K).` or `K = sum(N, B \| edge(A, B, N))` | `.rel far(a: text, b: text, km: int) key a, b merge min(km)` and two rules |
| CozoDB | `not *edge[x, y]` | `?[a, sum(k)] := *edge[a, b, k]` | `min(k)` in the head, or `ShortestPathDijkstra(…)` |
| Soufflé | `!edge(x, y)` | `n = sum k : edge(a, _, k)` | `worse <= better :- condition.` |
| FlowLog | `!edge(x, y)` | in the body | column type `min<int32>` |
| DDlog | `not Edge(x, y)` | `var s = k.group_by(a).sum()` | ? |
| LogiQL | `!edge(x, y)` | `total[a] += edge[a, b].` | ? |
| Logica | `~Edge(x, y)` | `Total(a) += k :- Edge(a, b, k);` | ? |
| egglog | ? | ? | `(function path (i64 i64) i64 :merge (min old new))` |
| Bloom | `a.notin(b, …)` | `a.group([:x], sum(:k))` | lattice types |

### Changing facts

| | Insert, refuses another row with the same key | Insert or replace | Change some columns | Delete |
|---|---|---|---|---|
| **Ours** | `p(1, new).` | `p[1] := (name: new).` | `p[1].name := new.` | `-p[1].` |
| CozoDB | `:insert p {id => name}` | `:put p {id => name}` | `:update` (the row must exist) | `:rm` (missing is fine), `:delete` (missing is an error) |
| DDlog (command line) | `insert P(1, "new");` | `insert_or_update P(1, "new");` | `modify P 1 <- P{.name = "new"};` | `delete_key P 1;` |
| Bloom | `<=` now, `<+` next step | `p <+- rows` | – | `p <- rows` |
| LogiQL | `+p[1] = "new".` | `^p[1] = "new".` | – | `-p[1] = "old".` |
| Datomic | `:db.unique/value` | `:db.unique/identity`: the entity with that value is found | the same: only the attributes given | `[:db/retract 42 :person/name "Ann"]` |

What "insert or replace" does to values that aren't given: CozoDB, DDlog and Bloom replace
the whole row. In CozoDB a column may then be left out only if it can be null or has a
default. Datomic keeps them, since each one is a fact of its own. With ours, leaving one
out is an error, so nobody loses a value by accident: `null` empties it.

### Constraints

```prolog
:- edge+(N, N).                                      % ours: what must not be
Product(p) -> Stock[p] >= minStock[p].               // LogiQL: what must follow
```

LogiQL's form is often easier to read. `F -> G` is the same as our `:- F, not G.`

### Earlier states

```
?- person(id: 1, name: N) as of 5.                   % ours: a transaction, or a time
?[name] := *person{id: 1, name @ '2026-12-01'}       # CozoDB
(d/as-of db #inst "2026-12-01")   (d/since db t)   (d/history db)     ; Datomic
price@start["Popsicle"]                              // LogiQL: before this transaction
```

## Alloy: not a Datalog, but close

Alloy looks for examples and counterexamples instead of storing data. It fits here because it
is also about relations and rules on them, and `tools/datalog-alloy` uses it to check our
engine. Run with Alloy 6.2.0 and our engine on 25 December 2026.

| | Ours | Alloy |
|---|---|---|
| Relation | `.rel boss(a: emp, b: emp)` | `sig Emp { boss: lone Emp }` |
| At most one value per key | `key a` | `lone`, exactly one: `one` |
| One or more steps | `boss+(X, Y)` | `X->Y in ^boss` |
| Any number of steps | `boss*(X, Y)`, only for those in some pair | `X->Y in *boss`, for everybody |
| Join | the same variable twice | `e.boss.boss` |
| Constraint | `:- boss+(N, N).` | `fact { no e: Emp \| e in e.^boss }` |
| Must it hold? | checked for the rows there are | `check`: for **all** cases up to a size |
| Recursion | rules | only `^` and `*`, or functions up to a fixed depth |
| Before and after | not in the language | `pay` and `pay'` |
| Add rows | `p(1, 5).` | `pay' = pay + e->n` |
| Remove rows | `-p[1].` | `pay' = pay - e->n` |
| Set a value for a key | `p[1].pay := 5.` | `pay' = pay ++ e->n` |
| A value that isn't there, in `<` | never matches | counts as **0** |

- **`++` ("override") is what `:=` does**: it replaces the pairs with the same
  key and keeps the others. Alloy found no case where it differs from taking the old pair out
  and putting the new one in (3 employees, 2 states).
- **`^` means something else in Alloy** (all steps along a relation) than in LogiQL (change a
  value). Whoever reads both our rules and our models would trip over `^p(…)`.
- **`pay'` makes rules about a change easy to write**:
  `always all e: Emp | e.pay' >= e.pay`. We have no way to say that yet.

## The main ideas

| Idea | From | With us |
|---|---|---|
| Each round joins only from the new rows | all engines | yes |
| Start from what the caller knows (magic sets) | Soufflé | yes, `demand.rs`; FlowLog doesn't |
| A key plus a way to combine two rows | egglog, FlowLog, CozoDB | `merge min/max` only. egglog takes **any** expression |
| A better row removes a worse one | Soufflé's subsumption | no; `merge` covers the common cases |
| Keep one of several, no matter which | Soufflé's `choice-domain`, CozoDB's `choice` | no |
| Work out only what changed | DDlog, FlowLog, LogiQL | `.store`, in SQL instead of in memory |
| Views, constraints and rules in one language | LogiQL | yes |
| The transaction is data that can be asked about | Datomic | number and time (`Db::log`), no notes |
| `history`: every value with the time it came and went | Datomic | kept in tables, but can't be asked for |
| Free copies of the whole database | LogiQL's branches | `what_if`, one at a time |
| Change data by a rule on "before" and "new" | LogiQL's `R@start`, `+R` | `update … :- …` sees only the state before |
| Which programs need no coordination between machines | Bloom (CALM) | not needed for one file |
| Two terms are equal from now on | egglog | no; `merge min` can number groups |
| Why is this row there? (proof trees) | Soufflé's `explain` | only for broken constraints |
| Records and lists as values | Soufflé, DDlog, Mangle | no, on purpose |

## What it suggests for us

1. **`put`**, as in CozoDB. Four of the systems have it as a statement of its own.
2. **Asking for history**, as in Datomic. The rows are already there.
3. **"Why?" for any row.** We already look up the rows behind a broken constraint
   (`violations.rs`), so this is a start.
4. **Notes on a transaction**, as in Datomic.
5. Later, if needed: `merge` with an expression, and a "keep one" merge.

These are suggestions, nothing here is decided.

## Not verified

- **LogiQL:** only the 2015 paper was read, since the documentation didn't load. The paper
  shows `+` and `^`, and describes `-R`; the `-p[1] = "old"` line is written after that.
- **Examples for the other systems** are put together from their documentation, with our
  names in them. DDlog's shortest path, aggregates and recursion come from a summary of its
  tutorial.
- **Datomic:** the pages we read showed no recursive rule, limit or offset. `with` and the
  transaction reports weren't looked up again.
- **Mangle** and **Logica:** only the front pages, so many `?`.
- Bloom's CALM theorem isn't on the pages we read.

## Sources

- CozoDB: [stored relations](https://docs.cozodb.org/en/dev/stored.html),
  [queries](https://docs.cozodb.org/en/dev/queries.html),
  [aggregations](https://docs.cozodb.org/en/dev/aggregations.html),
  [time travel](https://docs.cozodb.org/en/dev/timetravel.html),
  [search](https://docs.cozodb.org/en/dev/vector.html),
  [algorithms](https://docs.cozodb.org/en/dev/algorithms.html)
- Datomic: [schema](https://docs.datomic.com/schema/schema-reference.html),
  [transactions](https://docs.datomic.com/transactions/transaction-data-reference.html),
  [queries](https://docs.datomic.com/query/query-data-reference.html),
  [filters](https://docs.datomic.com/reference/filters.html),
  [identity](https://docs.datomic.com/schema/identity.html)
- LogicBlox: [SIGMOD 2015](https://www.cs.ox.ac.uk/dan.olteanu/papers/logicblox-sigmod15.pdf),
  section 2.2
- DDlog: [commands](https://github.com/vmware/differential-datalog/blob/master/doc/command_reference/command_reference.md),
  [language](https://github.com/vmware/differential-datalog/blob/master/doc/language_reference/language_reference.md)
- Bloom: [cheat sheet](https://github.com/bloom-lang/bud/blob/master/docs/cheat.md)
- Soufflé: [relations](https://souffle-lang.github.io/relations),
  [aggregates](https://souffle-lang.github.io/aggregates),
  [subsumption](https://souffle-lang.github.io/subsumption),
  [choice](https://souffle-lang.github.io/choice),
  [provenance](https://souffle-lang.github.io/provenance)
- egglog: [tutorial](https://egraphs-good.github.io/egglog-tutorial/02-datalog.html),
  [paper](https://arxiv.org/abs/2304.04332)
- Logica: [logica.dev](https://logica.dev/). Mangle: [README](https://github.com/google/mangle)
