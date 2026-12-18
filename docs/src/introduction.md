# Introduction

**mentat** is a Datomic-like database you embed in your program. It stores
facts as entity-attribute-value datoms with an immutable transaction log, and
answers questions in Datalog. Queries, transactions and schema are written in
[EDN](https://github.com/edn-format/edn).

## What mentat provides

- **Datomic-style schema**: attributes with value types, cardinalities,
  uniqueness constraints and component semantics.
- **Datalog queries**: `:find`, `:where`, `:in`, `:with`, rules, `or`/`not`,
  predicates and aggregates, compiled to SQL.
- **Pull API**: declarative entity retrieval with nested navigation,
  recursion and cycle detection.
- **Time travel**: query the database as of a past transaction, since one, or
  over its full history.
- **Immutable history**: every fact ever asserted or retracted is kept.
- **Scripting**: an embedded Clojure-dialect interpreter (mino) with a
  `mentat.store/*` surface.

## Where it runs

| Build | Crate | Storage |
|---|---|---|
| Rust library | `mentat` (package `mentatdb`) | SQLite, through rusqlite |
| REPL and batch CLI | `mentat_cli` | the library |
| C ABI | `mentat_ffi` | the library |
| SQLite loadable extension | `mentat_sqlite_ext` | its own store file, beside the host's database |
| Turso store | `mentat_turso` | [Turso](https://github.com/tursodatabase/turso), the Rust rewrite of SQLite |
| Browser | `mentat_wasm` | the Turso store, compiled to WebAssembly |

Turso is planned to become the only storage engine. The Turso store does not
yet cover everything the SQLite store does; `TODO.md` in the repository
tracks the gaps.

## A first look

```sh
cargo run -p mentat_cli -- -d people.db
```

```
.t [{:db/ident :person/name :db/valueType :db.type/string :db/cardinality :db.cardinality/one}]
.t [{:person/name "Alice"} {:person/name "Bob"}]
.q [:find ?name :where [?e :person/name ?name]]
```

[Getting Started](getting-started.md) walks through the same steps from Rust,
SQL and the browser.

## Lineage

mentat descends from Mozilla's
[Project Mentat](https://github.com/mozilla/mentat) (see
[About Project Mentat](embedded/about.md)). Datomic is a trademark of its
owner; this project is an independent reimplementation of the model, not
affiliated with or endorsed by Datomic.
