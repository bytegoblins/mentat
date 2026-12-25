"""Export the two finite merge oracles in a verified systemd scope."""
import tempfile

from egglog import MODELS, ROOT, limited, relative, verify

PROJECTIONS = {
    "permissions": """
one sig Obs { rightsOut: User -> Right }
fact Projection { Obs.rightsOut = effective }
""",
    "pokedex": """
one sig Obs { routesOut: Version -> Move -> Method }
fact Projection {
  all v: Version, m: Move | Obs.routesOut[v][m] = methods[v,m]
}
run NaturalZero { some v: Version, m: Move | 0 in Dex.levels[v][m] and v->m not in Dex.teaches }
  for 3 but 2 Move, 2 Version, 2 Group, 4 Int expect 1
""",
}


def instrument(name):
    source = (MODELS / f"{name}.als").read_text()
    if name == "pokedex":
        # The SQLite snapshot contains real level-up rows with level zero.
        if source.count(" | l > 0") != 1:
            raise ValueError("Pokédex fixture changed")
        source = source.replace(" | l > 0", " | l >= 0").replace("PositiveFixture", "NonnegativeFixture")
    return source + PROJECTIONS[name]


if __name__ == "__main__":
    limited()
    (ROOT / "target").mkdir(exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix="lattice-", dir=ROOT / "target"))
    print(relative(work), flush=True)
    for name in PROJECTIONS:
        path = work / f"{name}.als"
        path.write_text(instrument(name))
        verify(path, work / name)
    (work / "complete").touch()

