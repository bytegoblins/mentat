#!/usr/bin/env python3
"""Write a.sql, a_hand.sql, b.sql, c.sql: the same queries for three schemas.

  A  mentat's `datoms` (needs a.db to resolve attribute ids)
  B  one typed table per attribute, "table.column"(e, v)
  C  typed n-ary relations

Usage: gen_queries.py A_DB OUT_DIR

Triple patterns are in the hand-chosen join order; `a.sql` and `b.sql` list
the tables with commas, so the engine picks the order. `a_hand.sql` uses
CROSS JOIN, strips the affinity that stops `v` seeks, and states the
partial-index terms (TODO.md section 1).
"""
import sqlite3
import sys

adb, out = sys.argv[1:]
con = sqlite3.connect(f"file:{adb}?mode=ro", uri=True)
ids = dict(con.execute(
    "select v, e from idents where a = (select e from idents where v = ':db/ident')"))
REFS = {"pokemon_moves.pokemon_id", "pokemon_moves.move_id", "pokemon_moves.version_group_id",
        "pokemon_moves.pokemon_move_method_id", "pokemon.species_id", "pokemon_types.pokemon_id",
        "pokemon_types.type_id", "type_efficacy.damage_type_id", "type_efficacy.target_type_id",
        "pokemon_egg_groups.species_id", "pokemon_egg_groups.egg_group_id"}


def aid(attr):
    t, c = attr.split(".")
    if attr in REFS:
        c = c[:-3]
    return ids[f":{t}/{c}".replace("_", "-")]


def lit(x):
    return f"'{x}'" if isinstance(x, str) else str(x)


# name, find, distinct patterns, extra predicate (over variables)
F = "flamethrower"
def learns(x, p, m):
    return [(x, "pokemon_moves.move_id", m), (x, "pokemon_moves.pokemon_id", p)]
Q = [
    ("Q1a flamethrower by egg group", ["?gn", "?pn"],
     [("?m", "moves.identifier", F)] + learns("?x", "?p", "?m") +
     [("?x", "pokemon_moves.pokemon_move_method_id", "?mm"),
      ("?mm", "pokemon_move_methods.identifier", "level-up"),
      ("?p", "pokemon.identifier", "?pn"), ("?p", "pokemon.species_id", "?s"),
      ("?eg", "pokemon_egg_groups.species_id", "?s"), ("?eg", "pokemon_egg_groups.egg_group_id", "?g"),
      ("?g", "egg_groups.identifier", "?gn")], None),
    ("Q1b flamethrower egg-group pairs", ["?an", "?bn"],
     [("?m", "moves.identifier", F)] + learns("?x", "?a", "?m") +
     [("?a", "pokemon.identifier", "?an"), ("?a", "pokemon.species_id", "?s"),
      ("?eg", "pokemon_egg_groups.species_id", "?s"), ("?eg", "pokemon_egg_groups.egg_group_id", "?g"),
      ("?eh", "pokemon_egg_groups.egg_group_id", "?g"), ("?eh", "pokemon_egg_groups.species_id", "?t"),
      ("?b", "pokemon.species_id", "?t"), ("?b", "pokemon.identifier", "?bn"),
      ("?y", "pokemon_moves.pokemon_id", "?b"), ("?y", "pokemon_moves.move_id", "?m")], ("?an", "<", "?bn")),
    ("Q1c flamethrower in SV", ["?pn"],
     [("?m", "moves.identifier", F)] + learns("?x", "?p", "?m") +
     [("?x", "pokemon_moves.version_group_id", "?v"), ("?v", "version_groups.identifier", "scarlet-violet"),
      ("?p", "pokemon.identifier", "?pn")], None),
    ("Q2 weak to poison+brine+ice-beam", ["?pn"],
     [("?po", "types.identifier", "poison"), ("?ef", "type_efficacy.damage_type_id", "?po"),
      ("?ef", "type_efficacy.damage_factor", 200), ("?ef", "type_efficacy.target_type_id", "?t"),
      ("?pt", "pokemon_types.type_id", "?t"), ("?pt", "pokemon_types.pokemon_id", "?p"),
      ("?p", "pokemon.identifier", "?pn"),
      ("?br", "moves.identifier", "brine"), ("?x", "pokemon_moves.pokemon_id", "?p"),
      ("?x", "pokemon_moves.move_id", "?br"), ("?ib", "moves.identifier", "ice-beam"),
      ("?y", "pokemon_moves.pokemon_id", "?p"), ("?y", "pokemon_moves.move_id", "?ib")], None),
    ("Q3 pikachu SV learnset", ["?mn", "?l"],
     [("?p", "pokemon.identifier", "pikachu"), ("?x", "pokemon_moves.pokemon_id", "?p"),
      ("?x", "pokemon_moves.version_group_id", "?v"), ("?v", "version_groups.identifier", "scarlet-violet"),
      ("?x", "pokemon_moves.level", "?l"), ("?x", "pokemon_moves.move_id", "?m"),
      ("?m", "moves.identifier", "?mn")], None),
]


def compile(find, pats, pred, schema):
    hand = schema == "a_hand"
    seen, where, frm = {}, [], []
    for i, (e, a, v) in enumerate(pats):
        al = f"d{i}"
        if schema == "b":
            frm.append(f'"{a}" AS {al}')
        else:
            frm.append(f"datoms AS {al}")
            where.append(f"{al}.a = {aid(a)}")
            if hand and a in REFS and v in seen:
                where.append(f"{al}.index_vaet IS NOT 0")
        for col, term in (("e", e), ("v", v)):
            me = f"{al}.{col}"
            if not (isinstance(term, str) and term.startswith("?")):
                where.append(f"{me} = {lit(term)}")
            elif term in seen:
                other = seen[term]
                if hand and col == "v":
                    where.append(f"{me} = +{other}")
                where.append(f"{me} = {other}")
            else:
                seen[term] = me
    if pred:
        where.append(f"{seen[pred[0]]} {pred[1]} {seen[pred[2]]}")
    sep = " CROSS JOIN " if hand else ", "
    return (f"SELECT DISTINCT {', '.join(seen[f] for f in find)}\nFROM {sep.join(frm)}\n"
            f"WHERE {' AND '.join(where)}")


C = {
    "Q1a": """SELECT DISTINCT g.identifier, p.identifier FROM moves m, pokemon_moves x, pokemon_move_methods mm,
pokemon p, pokemon_egg_groups eg, egg_groups g WHERE m.identifier = 'flamethrower' AND x.move_id = m.id
AND x.pokemon_move_method_id = mm.id AND mm.identifier = 'level-up' AND p.id = x.pokemon_id
AND eg.species_id = p.species_id AND g.id = eg.egg_group_id""",
    "Q1b": """SELECT DISTINCT a.identifier, b.identifier FROM moves m, pokemon_moves x, pokemon a,
pokemon_egg_groups eg, pokemon_egg_groups eh, pokemon b, pokemon_moves y WHERE m.identifier = 'flamethrower'
AND x.move_id = m.id AND a.id = x.pokemon_id AND eg.species_id = a.species_id AND eh.egg_group_id = eg.egg_group_id
AND b.species_id = eh.species_id AND y.pokemon_id = b.id AND y.move_id = m.id AND a.identifier < b.identifier""",
    "Q1c": """SELECT DISTINCT p.identifier FROM moves m, pokemon_moves x, version_groups v, pokemon p
WHERE m.identifier = 'flamethrower' AND x.move_id = m.id AND x.version_group_id = v.id
AND v.identifier = 'scarlet-violet' AND p.id = x.pokemon_id""",
    "Q2": """SELECT DISTINCT p.identifier FROM types po, type_efficacy ef, pokemon_types pt, pokemon p,
moves br, pokemon_moves x, moves ib, pokemon_moves y WHERE po.identifier = 'poison' AND ef.damage_type_id = po.id
AND ef.damage_factor = 200 AND pt.type_id = ef.target_type_id AND p.id = pt.pokemon_id AND br.identifier = 'brine'
AND x.pokemon_id = p.id AND x.move_id = br.id AND ib.identifier = 'ice-beam' AND y.pokemon_id = p.id AND y.move_id = ib.id""",
    "Q3": """SELECT DISTINCT m.identifier, x.level FROM pokemon p, pokemon_moves x, version_groups v, moves m
WHERE p.identifier = 'pikachu' AND x.pokemon_id = p.id AND x.version_group_id = v.id
AND v.identifier = 'scarlet-violet' AND m.id = x.move_id""",
}
for schema in ("a", "a_hand", "b", "c"):
    with open(f"{out}/{schema}.sql", "w") as f:
        for name, find, pats, pred in Q:
            sql = C[name.split()[0]] if schema == "c" else compile(find, pats, pred, schema)
            f.write(f"--@ query {name}\n{sql};\n")
