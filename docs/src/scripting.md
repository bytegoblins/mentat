# Scripting: mino

Mentat embeds [mino](https://codeberg.org/gregburd/mentat) (`crates/mino`), a
pure-Rust Clojure-dialect interpreter, and exposes a `mentat.store/*` primitive
surface for scripting transactions and queries in a single evaluated program.
Upstream mino is archived; this project maintains the interpreter from here on.

It is available three ways:

- **Rust**: `mentat::ScriptInterpreter`, behind the `mentat` crate's `mino`
  feature, runs scripts against `Store`s.
- **CLI**: `.eval SCRIPT`, in a CLI built with `--features mino`;
  `(mentat.store/open)` opens the CLI's current store.
- **SQL**: the SQLite extension's `edn_eval(db_path, script)`, on by default;
  `(mentat.store/open)` opens the store at `db_path`.

The Turso store and the browser build have no scripting yet.

## The Datomic-style model

A script talks to the store through a small set of primitives that follow
Datomic's split between a mutable connection and immutable database values:

- **conn handle** — an opaque integer from `mentat.store/open`. Mutating and
  lifecycle operations (`transact`, `close`) take a conn.
- **db value** — an immutable snapshot, represented as a mino map tagged
  `:mentat.store/db` carrying its basis tx and any `as-of`/`since` bounds.
  `mentat.store/db` turns a conn into a db value at the current basis;
  `as-of`/`since`/`with` return *new* db values. Reads take a db value (a bare
  conn integer is accepted and treated as the current db). Entity ids may be
  integers, ident keywords, or `[:attr val]` lookup refs.

### Primitives

| Primitive | Kind | Purpose |
|---|---|---|
| `mentat.store/open` | conn | open/get a connection handle |
| `mentat.store/close` | conn | close a connection (embedded) |
| `mentat.store/db` | read | db value at the current basis |
| `mentat.store/as-of` | read | db value fixed at a past tx |
| `mentat.store/since` | read | db value floored at a tx |
| `mentat.store/transact` | write | commit EDN tx data, returns the tx report: `{:mentat.store/tx-id T :mentat.store/tempids {...} :mentat.store/datoms-asserted N :mentat.store/datoms-retracted M :mentat.store/db-after db}` (the counts leave out `:db/txInstant`; both 0 means nothing changed; nil means the store didn't count) |
| `mentat.store/with` | write | speculative tx (savepoint, rolled back) |
| `mentat.store/q` | read | run a Datalog query against a db value |
| `mentat.store/pull` | read | pull a pattern for entity ids |
| `mentat.store/entity` | read | attribute map for an entity |
| `mentat.store/read` | read | read one attribute value |
| `mentat.store/datoms` | read | raw datoms for a db value |
| `mentat.store/entities` | read | entities matching a pattern |

`mentat.store/q-once` is an alias of `q`.

### Example

```clojure
(let [conn (mentat.store/open)]
  (mentat.store/transact conn
    [{:db/ident       :person/name
      :db/valueType   :db.type/string
      :db/cardinality :db.cardinality/one}])
  (mentat.store/transact conn [{:person/name "Bob"}])
  (mentat.store/q (mentat.store/db conn)
                  '[:find ?name :where [?e :person/name ?name]]))
```

From SQL:

```sql
SELECT edn_eval('/tmp/people.mentat', '
  (let [conn (mentat.store/open)]
    (mentat.store/transact conn [{:person/name "Bob"}])
    (mentat.store/q (mentat.store/db conn)
                    (quote [:find ?name :where [?e :person/name ?name]])))');
```

(`(quote ...)` rather than `'...`, which would end the SQL string.)
`edn_eval` returns the result as EDN text (`pr-str`). A mino exception
becomes a SQLite error carrying the mino message.

### Temporal reads

`q`, `pull`, `entity`, `read`, `entities` and `datoms` honor `as-of` and
`since` db values. `pull` on an as-of T db returns the values as of T,
including inside nested map specs and in a find-pull
(`[:find (pull ?e [...]) ...]`).

## Transaction functions

With the `mino` feature, an entity can carry a `:db/fn` attribute: mino source
for a transaction function. Invoking it in tx-data (`[:my/fn arg ...]`)
replaces the call with the tx-data the function returns. Calls may nest up to
`MENTAT_TXFN_MAX_DEPTH` deep (default 16). A transaction function cannot
transact on its own; it returns tx-data, which joins the invoking transaction.

## Security: `edn_eval`

The SQLite extension runs scripts it receives as SQL, so the interpreter is
built to hold against a hostile script:

- **Sandboxed: no host access.** The interpreter is built with
  `mino_rs::Interpreter::sandboxed()`: the language, regex, bignum, atoms,
  and the `mentat.store/*` surface are present, but every host-filesystem
  primitive (`slurp`, `spit`, `rm-rf`, `mkdir-p`, `file-exists?`) is absent:
  unbound, not merely refused. A script can read and write mentat stores, and
  nothing else on disk.
- **Resource-limited.** Fixed limits of 10,000,000 steps, 64 MiB heap and a
  depth of 1,000. They guard against a runaway loop (`(loop [] (recur))`), a
  single step that allocates without bound (`(range 1e11)`), and deep non-tail
  recursion that would overflow the stack. Exceeding one throws an
  `:eval/limit` error.

The functions are registered `SQLITE_DIRECTONLY`, so a database schema you
don't control cannot call them from a view or trigger.

The embedded `ScriptInterpreter` uses the same sandboxed interpreter, with
step/heap/depth limits set by the host.
