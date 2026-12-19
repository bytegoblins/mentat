# mentat_cli

A REPL and batch runner for an embedded mentat store on
[Turso](https://github.com/tursodatabase/turso) (`mentat_turso`). It has no
rusqlite or system SQLite dependency.

```sh
cargo run -p mentat_cli -- -d my.db    # interactive
```

The Turso store doesn't yet cover everything the SQLite store did (`TODO.md`
§3.5, §3.6):

- No fulltext: a schema with `:db/fulltext true` is refused.
- No transaction functions (`:db/fn`) and no `.eval`: both need mino, which
  runs on the rusqlite store only.
- No encrypted stores (`.open_encrypted`).
- `.tune`, `.cache` and `.query_prepared` print an error.
- Store files written by the SQLite backend (`mentatdb`) can't be opened:
  Turso can't load their FTS4 table.

## Commands

| command | what it does |
|---|---|
| `.open PATH` / `.close` | open a store file / go back to an in-memory one |
| `.transact EDN` (`.t`) | transact, print the tx report |
| `.import FILE` (`.i`) | transact a file's contents |
| `.query EDN [OPTIONS]` (`.q`) | run a query; OPTIONS as for SQL `edn_q`, below |
| `.pull PATTERN ENTITY` | pull `[*]`, `[:a/b {:c/d [*]}]`, ... for an entid or `:an/ident` |
| `.explain_query EDN [OPTIONS]` (`.eq`) | the SQL a query compiles to, its arguments, and Turso's `EXPLAIN QUERY PLAN` as a tree |
| `.explain_analyze EDN [OPTIONS]` (`.ea`) | `.eq`, then one run of the SQL: rows, time, and Turso's counters (`rows_read`, `btree_seek`, `fullscan_step`, `sort`, ...) |
| `.schema`, `.timer on\|off`, `.help`, `.exit` | |
| `.eval`, `.tune`, `.cache`, `.query_prepared`, `.open_encrypted` | not available on the Turso store yet (see above) |

Query options are the JSON object the SQLite extension's `edn_q` takes, parsed
by the same `mentat_transaction::options::options_from_json`:

```
.q [:find ?age . :in ?name :where [?e :person/name ?name] [?e :person/age ?age]] {"inputs": ["Alice"]}
.q [:find ?e :in [?name ...] :where [?e :person/name ?name]] {"inputs": [["Alice", "Bob"]]}
.q [:find ?age . :where [?e :person/name "Alice"] [?e :person/age ?age]] {"asOf": 268435460}
.q [:find ?e :where [?e :person/age _]] {"since": 268435460}
```

`.explain_analyze` is the nearest thing to Postgres's `EXPLAIN ANALYZE`
that SQLite and Turso allow: neither times individual plan steps, so it
reports the whole statement's time (the SQL only, without turning rows into
Mentat values) and the engine's counters for that one run. The counters
don't vary between runs, so compare them, not times, when checking a plan:

```
.ea [:find ?n . :in ?id :where [?p :pokemon/identifier ?id] [?p :pokemon/name ?n]] {"inputs": ["pikachu"]}
SQL: SELECT `datoms01`.v AS `?n` FROM ... AND `datoms00`.index_avet IS NOT 0 LIMIT 1
  $v0 = Text("pikachu")
Plan:
  SEARCH datoms00 USING COVERING INDEX idx_datoms_avet (a=? AND value_type_tag=? AND v=?)
  SEARCH datoms01 USING COVERING INDEX idx_datoms_aevt (a=? AND e=?)
Run: 1 rows in … ms (SQL only, no projection)
  vm_step=22 rows_read=0 fullscan_step=0 index_step=0 btree_seek=2 ...
```

`inputs` has one element per `:in` binding form: a value for `?x`, an array for
`[?x ...]` or `[?a ?b]`, an array of arrays for `[[?a ?b]]`. An integer bound to
an entity position is a ref, `":kw"` a keyword. Queries and transactions
may span lines; the REPL keeps reading until the form closes.

## Datasets

- [`examples/mystery`](../../../examples/mystery/README.md): a detective case
  to solve with queries. It walks through patterns, refs, predicates, history
  and `asOf`, recursive rules and transaction metadata.
- `scripts/sqlite2mentat.py DB OUT_DIR` turns any SQLite database into a
  schema and transactions (tables become namespaces, foreign keys refs), with
  a `load.script` to run from `OUT_DIR`: `mentat_cli -d my.db -f
  load.script`. Tested on the Chinook sample database.
- `crates/sqlite/fixtures`: the Seattle communities data. Its schema marks two
  attributes `:db/fulltext`, which the Turso store refuses; drop those lines
  from `cities.schema` to load it here.

## Batch mode

`-e COMMAND` (repeatable), `--file FILE` (`-` for stdin), or a piped stdin run
REPL commands with no prompts and exit 1 if any command failed:

```sh
mentat_cli -d my.db \
  -e '.t [{:db/ident :person/name :db/valueType :db.type/string :db/cardinality :db.cardinality/one}]' \
  -e '.t [{:person/name "Alice"}]' \
  -e '.q [:find ?e :in ?n :where [?e :person/name ?n]] {"inputs": ["Alice"]}'
printf '.q [:find ?n\n :where [_ :person/name ?n]]\n' | mentat_cli -d my.db
```

`-t`, `-i` and `-q` still run a transact / import / query at startup before
the REPL (or batch input).
