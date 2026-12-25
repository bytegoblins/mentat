# Mentat

Mentat is a Datomic-like database: an entity-attribute-value store with an
immutable transaction log, a Datalog query language, and a declarative pull
API, all expressed in [EDN](https://github.com/edn-format/edn). It is an
embedded database: a Rust library you link into your program, like SQLite,
with no server to run.

It ships as:

- **The `mentat` library** (package `mentatdb`): a store on SQLite, through
  rusqlite. A REPL/batch CLI (`crates/sqlite/cli`) is built on it.
- **A Turso store** (`crates/turso`) on
  [Turso](https://github.com/tursodatabase/turso), the Rust rewrite of SQLite.
  It is meant to become the only storage engine (see [`TODO.md`](TODO.md));
  it does not yet cover everything the SQLite store does.
- **A browser build** (`crates/wasm`): that new engine compiled to
  `wasm32-unknown-unknown`, with a playground and a Pokédex in [`web/`](web/).
- **`dl`** (`crates/datalog-cli`): the command line and terminal interface of
  the new typed Datalog engine in `crates/datalog`. `dl DB` opens the
  interface, `dl DB FILE...` runs files. See
  `cargo run -p mentat_datalog_cli -- --help`.

The first three parse queries, transactions and schema with the same `edn`,
`core-traits` and `core` crates and compile Datalog with the same algebrizer,
so a query means the same thing in each. `dl` has a language of its own.

Datomic is a trademark of its owner; this project is an independent
reimplementation of the model, not affiliated with or endorsed by Datomic.

## Origins

This repository is a fork of a fork:

1. [mozilla/mentat](https://github.com/mozilla/mentat): the original Project
   Mentat, started at Mozilla in 2016 and no longer developed there.
2. [gregburd/mentat](https://codeberg.org/gregburd/mentat) on Codeberg: Greg
   Burd's fork, which carried it on from 2020.
3. This repository, forked from the Codeberg one in December 2026. Its focus is
   Turso as the only storage engine, and a new typed Datalog engine in
   [`crates/datalog`](crates/datalog) (experimental). The PostgreSQL and DuckDB
   backends were removed here; the Codeberg repository has them.

The full history of all three is kept, along with their copyright notices. This
fork is not affiliated with or endorsed by Mozilla.

## New to EDN or Datalog?

Mentat speaks EDN (Clojure's data notation) and answers questions in Datalog,
the query language Datomic made popular. If you know nothing about EDN or
Datalog, these are good starting points:

- [Learn Datalog Today](https://github.com/jonase/learndatalogtoday) — an
  interactive, exercise-driven Datalog tutorial.
- [An introduction to Datalog](https://blogit.michelin.io/an-introduction-to-datalog/)
  — a short, readable overview from Michelin's engineering blog.
- [Datalog: Biting the Silver Bullet](https://www.youtube.com/watch?v=dQWcD2_FzAU)
  — Norbert Wójtowicz at GeeCON 2018.

## Documentation

The manual (getting started, architecture, Datalog reference, pull API, time
travel, schema and scripting) is an mdBook under [`docs/`](docs/). Build it
with `mdbook build docs` and open `docs/book/index.html`, or read the sources
in [`docs/src/`](docs/src/).

- [Architecture](docs/src/architecture.md): the front end, the storage
  seam, and the crate map.
- [Scripting](docs/src/scripting.md): the mino `mentat.store/*` surface,
  with the security model.

---

## Embedded store (`mentat`, on SQLite)

Build and test it. Nothing outside Cargo is needed:

```bash
cargo build   # the workspace default members
cargo test
```

Add it to a Rust project:

```toml
[dependencies]
# From crates.io (the package is `mentatdb`; the crate is still `mentat`):
mentatdb = "1.12"
# or track the repo:
# mentat = { package = "mentatdb", git = "https://github.com/bytegoblins/mentat" }
```

If several threads read the store at once, also add this to your project's
`.cargo/config.toml`:

```toml
[env]
LIBSQLITE3_FLAGS = "-USQLITE_ENABLE_MEMORY_MANAGEMENT -DSQLITE_DEFAULT_MEMSTATUS=0"
```

rusqlite compiles its bundled SQLite with `SQLITE_ENABLE_MEMORY_MANAGEMENT`,
which puts every connection in the process behind one page-cache lock, so
concurrent readers run one at a time (8 readers on a 1M-datom store: 20 ops/s
with it, 542 without). This repo sets the flags in its own
`.cargo/config.toml`, but Cargo reads that file only from the project being
built, so it doesn't reach yours. Without the flags, each connection's
memory-mapped reads (`MENTAT_MMAP_SIZE`, default 1 GiB) avoid most of the
contention.

Open a store, define an attribute, transact a fact, and query it:

```rust
use mentat::{Store, QueryResults, Queryable};

fn main() -> mentat::Result<()> {
    // A file path, or "" for an in-memory store.
    let mut store = Store::open("example.db")?;

    // Define schema, then assert a fact. `transact` takes EDN text.
    store.transact(r#"[
        {:db/ident       :person/name
         :db/valueType   :db.type/string
         :db/cardinality :db.cardinality/one}
    ]"#)?;
    store.transact(r#"[{:person/name "Alice"}]"#)?;

    // Query. `q_once` runs a query with optional inputs and returns a QueryOutput.
    let results = store
        .q_once(r#"[:find ?name :where [?e :person/name ?name]]"#, None)?
        .into();
    if let QueryResults::Rel(rows) = results {
        for row in rows.into_iter() {
            println!("{:?}", row); // [Alice]
        }
    }
    Ok(())
}
```

The embedded side also ships a CLI (`crates/sqlite/cli`).

---

## Browser build and Turso store

`crates/turso-conn` is the connection to Turso, which both engines use.
`crates/turso` stores the old engine's tables in it. `crates/wasm` compiles
`crates/datalog`, the new engine, to WebAssembly and exposes a `Datalog` class
(`run`, `source`) to JavaScript. The two pages in `web/` run it in a Web Worker.
They keep the programs that changed something in `localStorage`, and run them
again, with the times they had, when you come back.

```bash
cargo test -p mentat_turso_conn -p mentat_turso             # the connection, and the old store on it
cargo test -p mentat_wasm --target wasm32-unknown-unknown   # in Node
scripts/build-wasm.sh                                       # web/pkg/ for both pages
web/pokedex/build-data.py                                   # the Pokédex, from two databases that are not in the repository
python3 -m http.server -d web 8000                          # then open http://localhost:8000
```

The pages need a web server: browsers will not load ES modules or wasm from
`file://`. The browser build has no C code.

---

## Benchmarks

`benchmarks/scale/` is a scale and load suite (bulk load, point lookup, ref
traversal, aggregates, pull, as-of/since, `:in` bindings, concurrency) for the
embedded store; see
[`benchmarks/scale/README.md`](benchmarks/scale/README.md). Past results,
including runs of the removed PostgreSQL and DuckDB backends, are in
[`benchmarks/results/`](benchmarks/results/).

---

## Indexes: automatic

The embedded store manages value indexes itself. Out of the box (mode
`schema`), every `:db/unique` attribute and `:db/index` ref gets a value index,
created when you declare the attribute and dropped when you remove the flag.
In `adaptive` mode mentat also watches the queries you run: an attribute that
is repeatedly filtered by value gets its own partial index, and an index mentat
created that goes unused for a while is dropped again. Mentat only drops
indexes it created and recorded in its registry (`mentat_managed_indexes`),
never ones you made.

- Choose the mode: `Store::set_auto_index(AutoIndex::Adaptive)`,
  or `MENTAT_AUTO_INDEX=adaptive`.
- See what it would do: `Store::tune_indexes(true)`.
- Apply now: `Store::tune_indexes(false)`.

Tuning also runs on its own after a number of queries.

---

## Scripting: mino

Mentat embeds [mino](docs/src/scripting.md), a Clojure-dialect interpreter
(`crates/mino`), which exposes a `mentat.store/*` surface for scripting
transactions and queries from Rust (the `mino` feature of `mentat`).

The interpreter is **sandboxed** and **resource-limited**:

- **Sandboxed.** It is built with `mino_rs::Interpreter::sandboxed()`: the
  language, regex, bignum, atoms, and the `mentat.store/*` surface are present,
  but every host-filesystem primitive (`slurp`, `spit`, `rm-rf`, `mkdir-p`,
  `file-exists?`) is absent (unbound). A script can read and write mentat
  stores, and nothing else on disk.
- **Resource-limited.** Fixed limits of 10M steps, 64 MiB heap and depth 1000.
  Exceeding one throws an `:eval/limit` error instead of hanging, exhausting
  memory, or overflowing the stack.

The interpreter runs inside your own process, so the sandbox mainly stops a
script from reaching the host filesystem.

---

## License

Apache-2.0 for the workspace; the `crates/mino` interpreter keeps its MIT
license. See [`LICENSE`](LICENSE).
