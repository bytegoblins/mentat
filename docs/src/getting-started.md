# Getting Started

## Build

You need a Rust toolchain; the repository pins its version in
`rust-toolchain.toml`. Nothing else is required: the library bundles SQLite.

```sh
git clone https://codeberg.org/gregburd/mentat
cd mentat
cargo build
cargo test
```

With [Nix](https://nixos.org/), `nix develop` opens a shell with the pinned
toolchain, and `nix build .#mentat-cli` builds the CLI.

## A first session in the CLI

```sh
cargo run -p mentat_cli -- -d people.db
```

The commands below are typed at the CLI prompt. Each one can also be passed
with `-e '...'` to run without a prompt.

### 1. Define schema

Every attribute needs an ident (a namespaced keyword), a value type and a
cardinality. A `:db/unique` attribute also needs `:db/index true`.

```
.t [{:db/ident :person/name :db/valueType :db.type/string
     :db/cardinality :db.cardinality/one
     :db/unique :db.unique/identity :db/index true}
    {:db/ident :person/age :db/valueType :db.type/long
     :db/cardinality :db.cardinality/one}
    {:db/ident :person/friend :db/valueType :db.type/ref
     :db/cardinality :db.cardinality/many}]
```

### 2. Transact data

String `:db/id`s are tempids. They name new entities, and references between
entities in the same transaction resolve to them.

```
.t [{:db/id "a" :person/name "Alice" :person/age 30}
    {:db/id "b" :person/name "Bob" :person/age 25 :person/friend "a"}]
```

The report lists the transaction id and the entid each tempid got:

```
TxReport { tx_id: 268435458, ..., tempids: {"a": 65539, "b": 65540}, ... }
```

### 3. Query

```
.q [:find ?name ?age :where [?e :person/name ?name] [?e :person/age ?age]]
```

```
| ?name    | ?age  |
| "Alice"  | 30    |
| "Bob"    | 25    |
```

Inputs bind the query's `:in` forms, in order, from a JSON object:

```
.q [:find ?fname . :in ?n :where [?e :person/name ?n] [?e :person/friend ?f] [?f :person/name ?fname]] {"inputs": ["Bob"]}
```

### 4. Pull

```
.q [:find (pull ?e [:person/name {:person/friend [:person/name]}]) . :where [?e :person/name "Bob"]]
```

```
{:person/name "Bob" :person/friend [{:db/id 65539 :person/name "Alice"}]}
```

`.pull PATTERN ENTID` pulls one entity by its entid or ident.

### 5. Time travel

Change Alice's age. `:person/name` is a unique identity, so this updates the
existing entity rather than making a new one:

```
.t [{:person/name "Alice" :person/age 31}]
```

The current value is 31, but the database as of the earlier transaction still
says 30:

```
.q [:find ?age . :where [?e :person/name "Alice"] [?e :person/age ?age]]
.q [:find ?age . :where [?e :person/name "Alice"] [?e :person/age ?age]] {"asOf": 268435458}
```

A pattern with five places reads the history: every assertion and retraction.

```
.q [:find ?age ?tx ?added :where [?e :person/name "Alice"] [?e :person/age ?age ?tx ?added]]
```

```
| ?age  | ?tx        | ?added  |
| 30    | 268435459  | false   |
| 30    | 268435458  | true    |
| 31    | 268435459  | true    |
```

`.help` lists the other commands. See `crates/sqlite/cli/README.md` for
batch mode.

## From Rust

```toml
[dependencies]
mentatdb = "1.22"   # the package is mentatdb; the crate is mentat
```

```rust
use mentat::{QueryResults, Queryable, Store};

fn main() -> mentat::Result<()> {
    // A file path, or "" for an in-memory store.
    let mut store = Store::open("people.db")?;
    store.transact(r#"[{:db/ident :person/name
                        :db/valueType :db.type/string
                        :db/cardinality :db.cardinality/one}]"#)?;
    store.transact(r#"[{:person/name "Alice"}]"#)?;

    let results = store
        .q_once(r#"[:find ?name :where [?e :person/name ?name]]"#, None)?
        .into();
    if let QueryResults::Rel(rows) = results {
        for row in rows.into_iter() {
            println!("{:?}", row);
        }
    }
    Ok(())
}
```

The [embedded tutorial](embedded/tutorial.md) covers the Rust API in depth.

## From SQL (the SQLite extension)

```sh
cargo build --release -p mentat_sqlite_ext   # target/release/libmentat_sqlite.so
```

```sql
.load ./target/release/libmentat_sqlite
SELECT edn_t('/tmp/people.mentat', '[{:db/ident :person/name :db/valueType :db.type/string :db/cardinality :db.cardinality/one}]');
SELECT edn_t('/tmp/people.mentat', '[{:person/name "Alice"} {:person/name "Bob"}]');
SELECT edn_q('/tmp/people.mentat', '[:find ?name :where [_ :person/name ?name]]', '{}');
```

The first argument is the path of mentat's own store file, which must not be
the host's database. `crates/sqlite/ext/README.md` documents the functions
and their JSON.

## In the browser

`crates/wasm` compiles the Turso store to WebAssembly. Build the playground
and serve it (browsers will not load wasm from `file://`):

```sh
scripts/build-wasm.sh
python3 -m http.server -d web 8000   # open http://localhost:8000
```

From JavaScript:

```js
import init, { Mentat } from "./pkg/mentat_wasm.js";

await init();
const db = new Mentat();   // an in-memory store
db.transact('[{:db/ident :person/name :db/valueType :db.type/string :db/cardinality :db.cardinality/one}]');
db.transact('[{:person/name "Alice"}]');
JSON.parse(db.query('[:find ?name :where [_ :person/name ?name]]'));
```

`transact` and `query` return JSON text; `query` takes the same options
object as the CLI (`{"inputs": [...], "asOf": tx, "since": tx}`).

## Next steps

- [Architecture](architecture.md): how the front end compiles Datalog and
  where storage plugs in.
- [Datalog Query Language](datalog.md): the full query syntax.
- [Schema Reference](schema.md): attributes and value types.
