"""Compare packed Rust merges with Alloy, normalized Datalog and Python sets."""
import argparse
from collections import defaultdict
from contextlib import closing
from itertools import groupby
from pathlib import Path
import re
import sqlite3
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True
from egglog import ROOT, evidence
from lattice_alloy import instrument
from symbolic_alloy import atoms, tuples
from symbolic_rust import Lab, require

DL = ROOT / "target/debug/examples/dl"
DATA = ROOT / "examples/sqlite_examples/pokedex-lite.sqlite"
TABLES = ROOT / "docs/research_notes/datalog-lab/pokedex_tables.dl"
RIGHTS = ("Read$0", "Write$0", "Execute$0")


def query(directory, db, program, columns):
    source = directory / "case.dl"
    source.write_text(program)
    pattern = re.compile(", ".join(c + r" = (\d+)" for c in columns))
    with tempfile.TemporaryFile(mode="w+") as output:
        subprocess.run([DL, db, source], stdout=output, check=True, timeout=120)
        output.seek(0)
        count = 0
        found = None
        for line in output:
            row = pattern.fullmatch(line.strip())
            if row:
                yield tuple(map(int, row.groups()))
                count += 1
            elif match := re.fullmatch(r"\((\d+) found\)", line.strip()):
                require(found is None, "unexpected query")
                found = int(match[1])
            else:
                require(re.fullmatch(r"\(\d+ changed\)", line.strip()), line)
        require(found == count, (found, count))


def normalized(directory, grants, edges):
    program = """.rel grant(u: int, r: int)
.rel inherits(u: int, v: int)
right(U, R) :- grant(U, R).
right(U, R) :- inherits(U, V), right(V, R).
"""
    program += "".join(f"grant({u},{r}).\n" for u, r in sorted(grants))
    program += "".join(f"inherits({u},{v}).\n" for u, v in sorted(set(edges)))
    program += "?- right(U, R).\n"
    return set(query(directory, ":memory:", program, "UR"))


def permissions(lab, directory, label, n, grants, edges, oracle=None):
    # Full set scans on normalized source facts. No numeric operations in recursion.
    direct = {(u, r) for u, mask in grants for r in range(3) if mask & (1 << r)}
    known = direct.copy()
    while True:
        next_set = known | {(u, r) for u, v in edges for x, r in known if x == v}
        if next_set == known:
            break
        known = next_set
    if oracle is not None:
        require(oracle == known, (label, oracle, known))
    require(normalized(directory, direct, edges) == known, label)
    for trial, (seeds, graph) in enumerate([(grants, edges), (grants[::-1] * 2, edges[::-1] * 2)]):
        answer = lab.send({"Rights": dict(n=n, grants=seeds, edges=graph)})
        decoded = {(int(u), r) for u, mask in answer["rights"].items()
                   for r in range(3) if mask & (1 << r)}
        require(decoded == known and all(1 <= x <= 7 for x in answer["rights"].values()),
                (label, answer, known))
        stats = answer["stats"]
        changes = sum(map(len, stats["changes"]))
        require(changes <= 3*n, stats)
        if trial == 0:
            print(label, "facts", len(known), "rounds", len(stats["changes"]),
                  "candidates", stats["candidates"], "updates", changes, "unchanged", stats["unchanged"])


def routes(lab, rows, natural):
    result = lab.send({"Routes": dict(rows=rows, natural=natural)})
    out = {}
    for key, (bits, minimum) in result:
        methods = {i+1 for i in range(bits.bit_length()) if bits & (1 << i)}
        require(tuple(key) not in out and methods, key)
        out[tuple(key)] = (methods, minimum)
    return out


def replay(lab, directory, work):
    require((work / "complete").exists(), "incomplete Alloy run")
    for name, labels in [
        ("permissions", "TwoGrants Cycle Diamond NoInheritance MaxMeansUnion"),
        ("pokedex", "TwoRoutes DifferentVersions Bridge MixLevels ForgetVersion GroupIdentity NaturalZero"),
    ]:
        require((work / f"{name}.als").read_text() == instrument(name), "stale model")
        cases = evidence(work / name)
        require(set(cases) == set(labels.split()), (name, cases.keys()))
        for label, case in cases.items():
            if name == "permissions":
                users = atoms(case, "User")
                direct = [(users.index(u), 1 << RIGHTS.index(r)) for u, r in tuples(case, "grants")]
                edges = [(users.index(u), users.index(v)) for u, v in tuples(case, "inherits")]
                oracle = {(users.index(u), RIGHTS.index(r)) for u, r in tuples(case, "rightsOut")}
                permissions(lab, directory, label, len(users), direct, edges, oracle)
                if label in ("TwoGrants", "MaxMeansUnion"):
                    masks = [sum(1 << RIGHTS.index(r) for r, in tuples(case, field))
                             for field in ("a", "b")]
                    require(max(masks) != masks[0] | masks[1], masks)
                    permissions(lab, directory, label + "-merge", 1, [(0, x) for x in masks], [])
            else:
                versions, moves = atoms(case, "Version"), atoms(case, "Move")

                def key(v, m):
                    return (0, moves.index(m), versions.index(v))

                rows = [(*key(v, m), 1, int(l)) for v, m, l in tuples(case, "levels")]
                rows += [(*key(v, m), 4, 0) for v, m in tuples(case, "teaches")]
                actual = routes(lab, rows, 1)
                expected = defaultdict(set)
                for v, m, h in tuples(case, "routesOut"):
                    expected[key(v, m)].add({"Natural$0":1, "Machine$0":4}[h])
                require({k: x[0] for k, x in actual.items()} == expected, label)
        print(name, len(cases), "Alloy projections matched")


def fixtures(lab, directory):
    direct = [(0, 1),(1, 2),(3, 4)]
    diamond = [(0, 1),(0, 2),(1, 3),(2, 3)]
    cycle = diamond + [(3, 0)]
    for label, n, seeds, edges in [
        ("empty", 0, [], []),
        ("same-key", 2, [(0, 1),(0, 2),(0, 1)], []),
        ("diamond+isolated", 5, direct, diamond),
        ("cycle", 4, direct, cycle),
        ("remove execute", 4, direct[:-1], cycle),
        ("remove all", 4, [], cycle),
        ("shallow", 128, [(0, 7)], [(i, 0) for i in range(1, 128)]),
        ("deep cycle", 128, [(0, 7)], [(i,(i+1)%128) for i in range(128)]),
    ]:
        permissions(lab, directory, label, n, seeds, edges)


def pokedex(lab, directory):
    db = directory / "dex.db"
    with closing(sqlite3.connect(DATA.as_uri() + "?mode=ro", uri=True)) as source, \
            closing(sqlite3.connect(db)) as dest:
        source.backup(dest)
    declarations = [s for s in TABLES.read_text().splitlines() if s.startswith(".rel ")]
    program = "\n".join(declarations) + "\n?- learns(P, M, V, H, L).\n"
    # Store the Datalog projection on disk so input order and dataset size are immaterial.
    with closing(sqlite3.connect(db)) as conn:
        conn.execute("create temp table answers(p, m, v, h, l)")
        conn.executemany("insert into answers values(?,?,?,?,?)", query(directory, db, program, "PMVHL"))
        methods = dict(conn.execute("select identifier, id from pokemon_move_methods"))
        natural, machine = methods["level-up"], methods["machine"]
        direct = conn.execute("""select pokemon_id, move_id, version_group_id, pokemon_move_method_id, level
            from pokemon_moves order by pokemon_id""")
        projected = conn.execute("select p, m, v, h, l from answers order by p")
        versions, observed = set(), set()
        total = keys = both = zero = leak = 0
        # Keep every version and move for a Pokémon together. Include multiple Pokémon
        # per request to make omission of the Pokémon ID observable too.
        def block(row):
            return row[0] // 64

        for (i, raw), (j, facts) in zip(groupby(direct, block), groupby(projected, block), strict=True):
            require(i == j, (i, j))
            raw = list(raw)
            total += len(raw)
            packed = routes(lab, raw, natural)
            expected = {}
            ever_machine = set()
            for p, m, v, h, l in facts:
                versions.add(v)
                observed.add(h)
                if h == machine:
                    ever_machine.add((p, m))
                hs, old = expected.setdefault((p, m, v), (set(), None))
                hs.add(h)
                if h == natural and (old is None or l < old):
                    expected[p, m, v] = hs, l
            require(packed.keys() == expected.keys(), ("wrong keys", i))
            for k, (hs, level) in expected.items():
                require(packed[k] == (hs, level), (k, packed[k], hs, level))
                keys += 1
                both += natural in hs and machine in hs
                zero += level == 0
                leak += natural in hs and machine not in hs and k[:2] in ever_machine
            if (25, 85, 25) in packed:
                print("Pikachu Thunderbolt version 25", packed[25, 85, 25])
        require(both and zero and leak, "missing zero, dual method or version leakage counterexample")
        print("Pokédex rows", total, "keys", keys, "versions", len(versions), "methods", len(observed),
              "both", both, "level-up minimum zero", zero, "false positives without version", leak)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("work", type=Path)
    args = parser.parse_args()
    target = ROOT / "target/symbolic-rs"
    subprocess.run(["cargo", "build", "--locked", "-j2", "--manifest-path",
                    Path(__file__).with_name("symbolic-rs") / "Cargo.toml", "--target-dir", target], check=True)
    with tempfile.TemporaryDirectory(dir=ROOT / "target") as scratch, \
            subprocess.Popen([target / "debug/symbolic-lab"], stdin=-1, stdout=-1, text=True) as proc:
        lab = Lab(proc)
        directory = Path(scratch)
        replay(lab, directory, args.work)
        fixtures(lab, directory)
        pokedex(lab, directory)
        proc.stdin.close()
        require(proc.wait(timeout=10) == 0, "Rust runner failed")


if __name__ == "__main__":
    main()
