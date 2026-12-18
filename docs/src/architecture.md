# Architecture

Mentat is one Datalog/EDN front end over SQL storage. This chapter covers how
a query or transaction flows through the crates, how storage plugs in, and
what each build supports.

## The front end

A query, transaction, or schema definition is EDN text. Every build parses it
with the same three crates:

- **`edn`**: the EDN reader and the Datalog grammar. It produces a
  `ParsedQuery` (find spec, where clauses, `:in` bindings, `:with`, rules) and
  parsed transaction entities. It caps nesting depth before parsing, so deeply
  nested input is rejected with an error rather than overflowing the stack.
- **`core-traits`**: the value model: `ValueType`, `TypedValue`,
  `ValueTypeSet`, and the type/value mappings.
- **`core`** (`mentat_core`): conversions between EDN and the value model,
  keyword constants, schema traits, and shared utilities.

Below the parsed form, a query goes through:

1. **`query-algebrizer`**: resolves attributes against the schema, infers
   the types each variable can take, and turns the where clauses into an
   algebraic query: table aliases over `datoms`, column bindings and
   constraints. Rules become recursive common table expressions.
2. **`query-sql`**: renders the algebraic query as SQLite SQL, with
   parameters bound by name.
3. **`query-projector`**: runs the SQL and shapes the rows into the find
   spec's result (relation, collection, tuple or scalar), including
   aggregates and `(pull ...)` columns, which **`query-pull`** fills in.

A transaction goes through the transactor in **`db`**: it resolves tempids
and lookup refs, checks the schema (types, cardinality, uniqueness), runs
`:db.fn/cas` and `:db/retractEntity`, and writes the new datoms and the log
in one SQL transaction. **`transaction`** wraps that in the in-progress
transaction and query API the `Store` exposes.

## Storage

The front end reaches the database through one trait, `SqlConn`
(`crates/sqlite/sql-traits/conn.rs`): run a batch, run a statement, run a
query with positional or named parameters. Two implementations exist:

- `SqliteConn` over a rusqlite connection, used by the `mentat` library, the
  CLI, the C ABI and the SQLite extension.
- `TursoConn` over a `turso_core` connection (`crates/turso`), used by the
  Turso store and the browser build.

Both lay out the store the same way (schema version 3 of
`crates/sqlite/db/src/db.rs`):

| Table | Holds |
|---|---|
| `datoms` | the current facts: `e`, `a`, `v`, `tx`, `value_type_tag`, plus flags for which indexes the row belongs in |
| `timelined_transactions` (view `transactions`) | the log: every assertion and retraction, with `added` |
| `fulltext_values` | the text of `:db/fulltext` values (an FTS4 table on SQLite; `datoms.v` holds its rowid) |
| `idents`, `schema` | materialized views of the idents and attribute definitions |
| `known_parts` | entid partitions |
| `mentat_managed_indexes` | the value indexes mentat created itself (automatic indexing) |

`datoms` has EAVT and AEVT indexes, and partial AVET and VAET indexes that
cover only rows whose attribute is indexed or a ref. `v` is stored by type:
an integer for longs, refs, booleans and instants, a real for doubles, text
for strings and keywords, a blob for uuids and bytes; `value_type_tag` keeps
apart values of different types that SQLite would store the same way.

As-of, since and history queries read `transactions` instead of `datoms`.

## Crate map

```
crates/
├── edn/                 EDN reader + Datalog grammar
├── core-traits/         ValueType, TypedValue, ValueTypeSet
├── core/                mentat_core: EDN↔value conversions, schema traits
├── mino/                the mino interpreter (Clojure dialect)
├── script/              mentat.store/* for mino
├── sqlite/
│   ├── mentat/          the `mentat` crate: Store, Conn, InProgress, scripting glue
│   ├── db/ db-traits/   bootstrap, transactor, attribute cache
│   ├── transaction/     in-progress transactions, query entry points
│   ├── sql/ sql-traits/ SqlConn, SqliteConn, the SQL builder
│   ├── query-algebrizer{,-traits}/   parsed query → algebraic query
│   ├── query-sql/       algebraic query → SQL
│   ├── query-projector{,-traits}/    rows → results
│   ├── query-pull{,-traits}/         pull
│   ├── ffi/             C ABI (mentat_ffi)
│   ├── cli/             REPL and batch CLI (mentat_cli)
│   └── ext/             SQLite loadable extension (mentat_sqlite_ext)
├── turso/               the store on Turso (mentat_turso)
└── wasm/                the Turso store for the browser (mentat_wasm)
```

The `crates/sqlite` crates other than `db`, `sql` and the binaries are not
SQLite-specific; `TODO.md` plans to move them to an engine-neutral
`crates/engine` once Turso is the only storage.

## What each build supports

| Feature | `mentat` library, CLI, C ABI | SQLite extension | Turso store | Browser |
|---|---|---|---|---|
| Datalog queries, rules, aggregates | yes | yes | yes | yes |
| `(pull ...)` in `:find` | yes | yes | yes | yes |
| Pull API for one entity | yes | `edn_pull` | no | no |
| Transact, `:db.fn/cas`, `:db/retractEntity` | yes | yes | yes | yes |
| As-of, since, history patterns | yes | yes | yes | yes |
| `:in` scalar, collection, tuple, relation | yes | yes | yes | yes |
| Fulltext (`:db/fulltext`, `(fulltext ...)`) | yes | yes | no (refused) | no |
| mino scripting | `mino` feature, CLI `.eval` | `edn_eval` | no | no |
| Automatic value indexes | yes | yes | no | no |
| Transaction observers (`Store::register_observer`, `store_register_observer` in C) | yes | no | no | no |
| Persistence | file | file | file | `localStorage` (replayed log) |

Not supported anywhere: query subscriptions (an observer is told which
transactions touched the attributes it watches, not query results), excision,
multiple named stores in one database, and joins of Datalog results against arbitrary SQL
tables (the SQLite extension's JSON output can be joined with `json_each`).
These existed only in the PostgreSQL backend, removed in December 2026.

The options object is the same in every build: `{"inputs": [...]}` binds the
`:in` forms in order, `{"asOf": tx}` and `{"since": tx}` pick a basis, and
`{}` means none. On the Rust API, historical queries are
`Store::q_once_as_of` and `q_once_since`, and mixed `:in` inputs are built
with `QueryInputs::merge`.
