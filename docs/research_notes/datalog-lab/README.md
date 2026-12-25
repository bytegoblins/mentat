# Datalog lab

Scripts behind [../minimal-datalog-on-turso.md](../minimal-datalog-on-turso.md).
They run on the pinned `turso_core` through `crates/turso-conn/examples/schema_lab.rs`.

```sh
W=<work dir>; SRC=examples/sqlite_examples/pokedex-lite.sqlite
T=pokemon,pokemon_species,pokemon_moves,moves,types,pokemon_types,type_efficacy,egg_groups,pokemon_egg_groups,version_groups,pokemon_move_methods,abilities,pokemon_abilities,generations,evolution_chains
cargo build --release -p mentat_turso_conn --features fts --example schema_lab

# A: the current schema (about 2 min, 3.2 GB peak RSS)
python3 scripts/sqlite2mentat.py $SRC $W/eav --one-tx --tables $T
(cd $W/eav && mentat_cli -d ../a.db -f load.script)
# B, C and the graphs
python3 docs/research_notes/datalog-lab/make_stores.py $SRC $W
python3 docs/research_notes/datalog-lab/gen_graph.py $W/g.db
python3 docs/research_notes/datalog-lab/gen_queries.py $W/a.db $W

taskset -c 0 target/release/examples/schema_lab $W/c.db $W/c.sql 20
```

- Run write scripts on copies of the stores.
- `b.sql` / `c.sql` were run before and after `ANALYZE`.
- `graph.sql` and `paths.sql` use separate copies of `g.db`; `or_delta.sql` too.
- `views.sql`, `view_cost.sql`, `fts.sql`, `evo.sql`, `dedup_c.sql`, `pushdown.sql`: `c.db` (the last two after `ANALYZE`).
  `dedup_b.sql`: `b.db` after `ANALYZE`. `dedup_a.sql`: `a.db`; its attribute ids are those of
  the load above.
- The timeout is per statement and Turso does not apply it while populating a
  view: `views.sql` takes about 5 minutes.

The same queries through `crates/datalog` (about 3 s once built):

```sh
cargo build --release -p mentat_datalog --example dl
docs/research_notes/datalog-lab/pokedex.sh target/release/examples/dl $PWD/$SRC $W/p.db
docs/research_notes/datalog-lab/graph.sh target/release/examples/dl $W/g2.db   # about 30 s
```

On the Pokédex's own tables, used in place (work on a copy, since a catalog is added):

```sh
cp $SRC $W/own.db
target/release/examples/dl $W/own.db docs/research_notes/datalog-lab/pokedex_tables.dl
printf ':time\n?- q1a(G, P).\n' | target/release/examples/dl $W/own.db
```
