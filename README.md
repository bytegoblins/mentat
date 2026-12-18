# Mentat

Mentat is a Datomic-like database: an entity-attribute-value store with an
immutable transaction log, a Datalog query language, and a declarative pull
API, all expressed in [EDN](https://github.com/edn-format/edn). It is an
embedded database: a Rust library you link into your program, like SQLite,
with no server to run.

It ships as:

- **The `mentat` library** (package `mentatdb`): a store on SQLite, through
  rusqlite. A C ABI (`crates/sqlite/ffi`) and a REPL/batch CLI
  (`crates/sqlite/cli`) are built on it.
- **A SQLite loadable extension** (`mentat_sqlite_ext`), so any SQLite host
  can call mentat from SQL through `edn_t`, `edn_q`, `edn_pull` and
  `edn_eval`.
- **A Turso store** (`crates/turso`) on
  [Turso](https://github.com/tursodatabase/turso), the Rust rewrite of SQLite.
  It is meant to become the only storage engine (see [`TODO.md`](TODO.md));
  it does not yet cover everything the SQLite store does.
- **A browser build** (`crates/wasm`): the Turso store compiled to
  `wasm32-unknown-unknown`, with a playground page in [`web/`](web/).

Every one of these parses queries, transactions and schema with the same
`edn`, `core-traits` and `core` crates and compiles Datalog with the same
algebrizer, so a query means the same thing everywhere. Mentat descends from
Mozilla's [Project Mentat](https://github.com/mozilla/mentat).

Datomic is a trademark of its owner; this project is an independent
reimplementation of the model, not affiliated with or endorsed by Datomic.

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
- [Scripting](docs/src/scripting.md): the mino `mentat.store/*` surface and
  `edn_eval`, with the security model.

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
# mentat = { package = "mentatdb", git = "https://codeberg.org/gregburd/mentat" }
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

The embedded side also ships a C ABI (`crates/sqlite/ffi`) for non-Rust hosts
and a CLI (`crates/sqlite/cli`).

---

## SQLite loadable extension (`mentat_sqlite_ext`)

`crates/sqlite/ext` builds `libmentat_sqlite.so`, a SQLite loadable extension
with four SQL functions. Any SQLite host can load it: the `sqlite3` CLI,
Python's `sqlite3`, or an application that calls `sqlite3_load_extension`. It
embeds its own copy of the mentat engine (with its own SQLite) and reaches the
host only through the host's API table, so it never shares a file handle with
the host. For that reason `db_path` must not be the host's own database file.

```bash
cargo build --release -p mentat_sqlite_ext   # -> target/release/libmentat_sqlite.so
```

```sql
-- sqlite3
.load ./target/release/libmentat_sqlite
SELECT edn_t('/tmp/demo.mentat', '[{:db/ident :person/name :db/valueType :db.type/string :db/cardinality :db.cardinality/one}]');
SELECT edn_t('/tmp/demo.mentat', '[{:person/name "Alice"} {:person/name "Bob"}]');

-- edn_q returns JSON, so json_each() turns it into rows you can join.
SELECT json_extract(r.value, '$[1]') AS name
FROM json_each(edn_q('/tmp/demo.mentat',
       '[:find ?e ?name :where [?e :person/name ?name]]', '{}'), '$.results') AS r;
```

The functions are registered `SQLITE_DIRECTONLY`, so they can't be called from
views or triggers in a database schema you don't control. Host SQLite 3.30 or
newer is required. It is a workspace member but not a default member. See [`crates/sqlite/ext/README.md`](crates/sqlite/ext/README.md).

---

## Browser build and Turso store

`crates/turso` stores mentat's tables in Turso; `crates/wasm` compiles that
store to WebAssembly and exposes a `Mentat` class (`transact`, `query`,
`replay`) to JavaScript. The playground in `web/` runs it in the page and
keeps its transactions in `localStorage`.

```bash
cargo test -p mentat_turso                                  # the Turso store
cargo test -p mentat_wasm --target wasm32-unknown-unknown   # in Node
scripts/build-wasm.sh                                       # web/pkg/ for the playground
python3 -m http.server -d web 8000                          # then open http://localhost:8000
```

The page needs a web server: browsers will not load ES modules or wasm from
`file://`. The browser build has no C code.

---

## Benchmarks

`benchmarks/scale/` is a scale and load suite (bulk load, point lookup, ref
traversal, aggregates, pull, as-of/since, `:in` bindings, concurrency) for the
embedded store and the SQLite extension; see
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
  `MENTAT_AUTO_INDEX=adaptive`, or `.tune adaptive` in the CLI.
- See what it would do: `Store::tune_indexes(true)`, or `.tune`.
- Apply now: `Store::tune_indexes(false)`, or `.tune!`.

Tuning also runs on its own after a number of queries.

---

## Scripting: mino

Mentat embeds [mino](docs/src/scripting.md), a Clojure-dialect interpreter
(`crates/mino`), which exposes a `mentat.store/*` surface for scripting
transactions and queries. Use it from Rust (the `mino` feature of `mentat`),
from the CLI (`.eval`, built with `--features mino`), or from SQL through the
SQLite extension's `edn_eval(db_path, script)`, where `(mentat.store/open)`
with no argument opens the store at `db_path`:

```sql
SELECT edn_eval('/tmp/demo.mentat', '
  (let [conn (mentat.store/open)]
    (mentat.store/transact conn [{:person/name "Bob"}])
    (mentat.store/q (mentat.store/db conn)
                    (quote [:find ?name :where [?e :person/name ?name]])))');
```

### Security: `edn_eval`

The extension builds the interpreter **sandboxed** and **resource-limited**:

- **Sandboxed.** It is built with `mino_rs::Interpreter::sandboxed()`: the
  language, regex, bignum, atoms, and the `mentat.store/*` surface are present,
  but every host-filesystem primitive (`slurp`, `spit`, `rm-rf`, `mkdir-p`,
  `file-exists?`) is absent (unbound). A script can read and write mentat
  stores, and nothing else on disk.
- **Resource-limited.** Fixed limits of 10M steps, 64 MiB heap and depth 1000.
  Exceeding one throws an `:eval/limit` error instead of hanging, exhausting
  memory, or overflowing the stack.

The extension runs inside your own process, so the sandbox mainly stops a
script from reaching the host filesystem.

---

## License

Apache-2.0 for the workspace; the `crates/mino` interpreter keeps its MIT
license. See [`LICENSE`](LICENSE).
