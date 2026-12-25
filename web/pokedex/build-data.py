#!/usr/bin/env python3
"""Write web/pokedex/data/pokedex.dl from Pokédex SQLite databases, for the page and for `dl`.

    web/pokedex/build-data.py [path/to/pokemon.db [path/to/pokedex.sqlite]]

All but who learns which move comes from the first one, which doesn't have that. The databases
aren't in the repository, and neither is what this writes. Left out are the effort values and the
numbers of the evolution chains, and in which game, how and when a Pokémon learns a move.
"""

import pathlib
import re
import sqlite3
import sys

HERE = pathlib.Path(__file__).resolve().parent
SOURCES = [
    HERE.parents[1] / "examples/sqlite_examples" / name for name in ("pokemon.db", "pokedex.sqlite")
]

DECLARATIONS = """\
.rel generation(id: int, name: text) key id
.rel type(id: text, name: text, generation: generation) key id
.rel pokemon(id: text, name: text, number: int, generation: generation, evolves_from: pokemon?,
    height: real, weight: real, capture_rate: int, happiness: int?, experience: int?,
    baby: bool, legendary: bool, mythical: bool,
    hp: int, attack: int, defense: int, sp_attack: int, sp_defense: int, speed: int) key id
  unique number
  { height >= 0, weight >= 0 }
.rel has_type(pokemon: pokemon, slot: int, type: type) key pokemon, slot
  unique pokemon, type
  { 1 <= slot <= 2 }
.rel effect(attack: type, defense: type, factor: real) key attack, defense
.rel ability(id: text, name: text, generation: generation) key id
.rel has_ability(pokemon: pokemon, slot: int, ability: ability, hidden: bool) key pokemon, slot
.rel move(id: text, name: text, generation: generation, type: type, class: text?,
    power: int?, pp: int?, accuracy: int?, priority: int) key id search name
.rel learns(pokemon: pokemon, move: move)
"""

STATS = ["hp", "attack", "defense", "special-attack", "special-defense", "speed"]

# Each relation, the query for its rows, and which columns are bools.
QUERIES = {
    "generation": ("SELECT id, name FROM generations ORDER BY id", ()),
    "type": ("SELECT identifier, name, generation_id FROM types ORDER BY id", ()),
    "pokemon": (
        "SELECT p.identifier, p.name, p.id, p.generation_id, q.identifier, p.height_m,"
        " p.weight_kg, p.capture_rate, p.base_happiness, p.base_experience, p.is_baby,"
        " p.is_legendary, p.is_mythical, "
        + ", ".join(
            "(SELECT base_value FROM pokemon_stats AS v JOIN stats AS s ON s.id = v.stat_id"
            f" WHERE v.pokemon_id = p.id AND s.identifier = '{s}')"
            for s in STATS
        )
        + " FROM pokemon AS p LEFT JOIN pokemon AS q ON q.id = p.evolves_from_id ORDER BY p.id",
        (10, 11, 12),
    ),
    "has_type": (
        "SELECT p.identifier, h.slot, t.identifier FROM pokemon_types AS h"
        " JOIN pokemon AS p ON p.id = h.pokemon_id JOIN types AS t ON t.id = h.type_id"
        " ORDER BY h.pokemon_id, h.slot",
        (),
    ),
    "effect": (
        "SELECT a.identifier, d.identifier, e.multiplier FROM type_effectiveness AS e"
        " JOIN types AS a ON a.id = e.attack_type_id JOIN types AS d ON d.id = e.defense_type_id"
        " ORDER BY a.id, d.id",
        (),
    ),
    "ability": ("SELECT identifier, name, generation_id FROM abilities ORDER BY id", ()),
    "has_ability": (
        "SELECT p.identifier, h.slot, a.identifier, h.is_hidden FROM pokemon_abilities AS h"
        " JOIN pokemon AS p ON p.id = h.pokemon_id JOIN abilities AS a ON a.id = h.ability_id"
        " ORDER BY h.pokemon_id, h.slot",
        (3,),
    ),
    "move": (
        "SELECT m.identifier, m.name, m.generation_id, t.identifier, c.identifier, m.power,"
        " m.pp, m.accuracy, m.priority FROM moves AS m JOIN types AS t ON t.id = m.type_id"
        " LEFT JOIN damage_classes AS c ON c.id = m.damage_class_id ORDER BY m.id",
        (),
    ),
    # Other forms of a Pokémon have ids that the first database doesn't have.
    "learns": (
        "SELECT DISTINCT p.identifier, m.identifier FROM learnsets.pokemon_moves AS l"
        " JOIN pokemon AS p ON p.id = l.pokemon_id JOIN moves AS m ON m.id = l.move_id"
        " ORDER BY l.pokemon_id, l.move_id",
        (),
    ),
}


def value(v):
    if v is None:
        return "null"
    if isinstance(v, bool):
        return str(v).lower()
    if isinstance(v, str):
        # Words such as `not` have a meaning, so quote all texts.
        if re.search(r'[\\"\x00-\x1f]', v):
            raise SystemExit(f"can't write this text: {v!r}")
        return f'"{v}"'
    return repr(v)


def main():
    given = [pathlib.Path(p) for p in sys.argv[1:]]
    first, second = (p.resolve().as_uri() + "?mode=ro" for p in given + SOURCES[len(given) :])
    db = sqlite3.connect(first, uri=True)
    db.execute("ATTACH ? AS learnsets", (second,))
    out = [DECLARATIONS]
    count = 0
    for name, (query, bools) in QUERIES.items():
        for row in db.execute(query):
            row = [bool(v) if i in bools else v for i, v in enumerate(row)]
            out.append(f"{name}({', '.join(map(value, row))}).")
            count += 1
    to = HERE / "data/pokedex.dl"
    to.parent.mkdir(exist_ok=True)
    to.write_text("\n".join(out) + "\n", encoding="utf-8")
    print(f"{to}: {count} rows, {to.stat().st_size / 1e6:.1f} MB")


main()
