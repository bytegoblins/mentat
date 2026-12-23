#!/usr/bin/env python3
"""Build the B (per-attribute) and C (n-ary) stores from pokedex-lite.sqlite.

Usage: make_stores.py SRC_SQLITE OUT_DIR   (writes OUT_DIR/b.db and c.db)

The source is opened read-only. Run ANALYZE on a copy to get the "analyzed"
variants. C's indexes were chosen by hand from the benchmark's search patterns.
"""
import sqlite3
import sys

src, out = sys.argv[1:]
TABLES = ("pokemon,pokemon_species,pokemon_moves,moves,types,pokemon_types,type_efficacy,egg_groups,"
          "pokemon_egg_groups,version_groups,pokemon_move_methods,abilities,pokemon_abilities,"
          "generations,evolution_chains").split(",")
C_INDEXES = """
create unique index learns_p on pokemon_moves(pokemon_id,move_id,version_group_id,pokemon_move_method_id,level,"order",enhancement_level);
create index learns_m on pokemon_moves(move_id,version_group_id,pokemon_move_method_id,pokemon_id);
create unique index eg_s on pokemon_egg_groups(species_id,egg_group_id);
create index eg_g on pokemon_egg_groups(egg_group_id,species_id);
create unique index pt_p on pokemon_types(pokemon_id,type_id,slot);
create index pt_t on pokemon_types(type_id,pokemon_id);
create unique index te_d on type_efficacy(damage_type_id,target_type_id);
create index p_s on pokemon(species_id);
create index ps_e on pokemon_species(evolves_from_species_id);
"""
for kind in "bc":
    d = sqlite3.connect(f"{out}/{kind}.db", uri=True)
    d.execute("attach ? as s", (f"file:{src}?mode=ro&immutable=1",))
    for t in TABLES:
        cols = [(r[1], r[2], r[5]) for r in d.execute(f"pragma s.table_info({t})")]
        refs = {r[3]: r[2] for r in d.execute(f"pragma s.foreign_key_list({t})")}
        if kind == "c":
            defs = ",".join(f'"{c}" {ty}' + (" primary key" if pk else "") for c, ty, pk in cols)
            d.execute(f"create table {t}({defs})")
            d.execute(f"insert into {t} select * from s.{t}")
            continue
        eid = next((c for c, _, pk in cols if pk), "rowid")
        for c, ty, pk in cols:
            if pk:
                continue
            d.execute(f'create table "{t}.{c}"(e integer primary key, v {ty} not null)')
            d.execute(f'insert into "{t}.{c}" select {eid}, "{c}" from s.{t} where "{c}" is not null order by 1')
            if refs.get(c) in TABLES:
                d.execute(f'create index "ix.{t}.{c}" on "{t}.{c}"(v)')
    d.commit()
    if kind == "c":
        d.executescript(C_INDEXES)
    d.execute("detach s")
    d.execute("vacuum")
    d.close()
