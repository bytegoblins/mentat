# Time Travel

mentat keeps every assertion and retraction. Nothing is overwritten in place:
retracting a fact records the retraction as a new event rather than deleting
the original assertion. That history lets you query the database as it was
at any past transaction.

## Concepts

### Transaction ids

Every transaction gets an increasing integer id (`tx`), in the transaction
partition (the first user transaction of a new store is 268435457). A
transaction id is both:

- the transaction's identity, an entity you can attach attributes to
  (`:db/txInstant` is set on every one), and
- a logical timestamp: a total order of all changes.

### Datoms

A datom `[e a v tx added]` has five parts. `added` is `true` when the fact
was asserted at `tx` and `false` when it was retracted at `tx`. Changing a
cardinality-one attribute retracts the old value and asserts the new one in
the same transaction.

The examples below follow one store: transaction 268435458 asserted Alice
(entid 65539) with `:person/age 30`, and 268435459 changed her age to 31.

## As-of

`{"asOf": T}` queries the database as it was right after transaction `T`:
datoms asserted at or before `T`, minus those retracted at or before `T`.

```
.q [:find ?age . :where [?e :person/name "Alice"] [?e :person/age ?age]] {"asOf": 268435458}
```

gives 30, where the current database gives 31.

Uses: auditing ("what did we know when we made that decision?"), debugging
("when did this change?"), and re-running an analysis against the same
snapshot.

## Since

`{"since": T}` queries the current datoms asserted after `T` (Datomic's
`since`). A value asserted after `T` and since retracted or replaced does not
show.

```
.q [:find ?e ?age :where [?e :person/age ?age]] {"since": 268435458}
```

```
| ?e     | ?age  |
| 65539  | 31    |
```

Every pattern is filtered, so `[?e :person/name "Alice"] [?e :person/age ?age]`
under the same `since` finds nothing: Alice's name was asserted at
268435458, not after it.

`asOf` and `since` together give the assertions with `since < tx <= asOf`
that were not retracted by `asOf` (Datomic's `(since (as-of db T) S)`).

Uses: change detection ("what changed since my last sync?") and incremental
processing.

## History

A pattern with five places, `[?e ?a ?v ?tx ?added]`, reads the transaction
log instead of the current datoms: every assertion and every retraction.

```
.q [:find ?age ?tx ?added :where [?e :person/name "Alice"] [?e :person/age ?age ?tx ?added]]
```

```
| ?age  | ?tx        | ?added  |
| 30    | 268435459  | false   |
| 30    | 268435458  | true    |
| 31    | 268435459  | true    |
```

With `since`, a history pattern sees every datom after `T`, retractions too.

## The log in queries

Two functions read the log by transaction:

- `[(tx-ids $ START END) [?tx ...]]` binds the transaction ids with
  `START <= tx < END`.
- `[(tx-data $ TX) [[?e ?a ?v ?tx ?added]]]` binds every datom of
  transaction `TX`, including its `:db/txInstant`.

```
.q [:find ?e ?a ?v ?added :where [(tx-data $ 268435459) [[?e ?a ?v _ ?added]]]]
```

```
| ?e         | ?a     | ?v                              | ?added  |
| 268435459  | 3      | 2026-12-12 07:08:00.113155 UTC  | true    |
| 65539      | 65537  | 31                              | true    |
| 65539      | 65537  | 30                              | false   |
```

## Pull

A `(pull ?e ...)` in the find spec reads the query's basis:

```
.q [:find (pull ?e [:person/age]) . :where [?e :person/name "Alice"]] {"asOf": 268435458}
```

gives `{:person/age 30}`.

## From Rust

`Store::q_once_as_of(query, inputs, tx)` and `Store::q_once_since(query,
inputs, tx)` are the Rust forms of `asOf` and `since`. The SQLite
extension's `edn_q` and the browser build's `query` take the same options
object as the CLI.

## How it works

Current datoms live in `datoms`; the log lives in `transactions`. A query
with no options and no history pattern reads `datoms`. With `asOf`, each
pattern reads `transactions` instead, keeps assertions with `tx <= T`, and
drops an assertion when the log has a retraction of the same entity,
attribute and value with a later `tx <= T`. That hides a value retracted at
or before `T`, whether or not a new value replaced it. `since` adds
`tx > S` and the same retraction rule with no upper bound. A history pattern
gets only the tx bounds, and sees retractions.

## Excision

Not implemented. The bootstrap schema reserves `:db/excise` and a
per-partition `allow_excision` flag, but the transactor does not act on
them, so history is never removed.
