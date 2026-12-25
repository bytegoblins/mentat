"""D1. Measure both source orders in a snapshot of the existing dl example."""
import argparse
from contextlib import closing
from hashlib import sha256
import json
from pathlib import Path
import re
import shutil
import sqlite3
import statistics
import subprocess
import tempfile
from time import perf_counter_ns

from joins import Atom, Rule, exact, load, memo

ROOT = Path(__file__).resolve().parents[4]
RULE = Rule((Atom("seed", ("X",), (0,)), Atom("road", ("X", "Y"), (0, 1)),
             Atom("tag", ("X", "Z"), (0, 1))), ("Y", "Z"))
ORDERS = {"roads": (0, 1, 2), "tags": (0, 2, 1)}


def fixture(hot, n, miss=False):
    facts = {"seed": [(1,)]}
    for name in ("road", "tag"):
        facts[name] = [(1 if name == hot else i + int(miss), i) for i in range(1, n + 1)]
    return facts


def program(facts, repeats):
    lines = [".rel seed(x: int) key x", ".rel road(x: int, y: int) key x,y",
             ".rel tag(x: int, z: int) key x,z"]
    for name, rows in facts.items():
        lines.extend(f"{name}{row}." if len(row) == 2 else f"{name}({row[0]})." for row in rows)
    for name, order in ORDERS.items():
        atoms = {1: "road(X,Y)", 2: "tag(X,Z)"}
        # One productive delta round, then one empty round. K prevents further expansion.
        lines += [f"{name}(X,X,0) :- seed(X).",
                  f"{name}(Y,Z,1) :- {name}(X,_,0), {atoms[order[1]]}, {atoms[order[2]]}."]
    lines.extend(f":explain ?- {name}(Y,Z,K)." for name in ORDERS)
    schedule = []
    for i in range(repeats + 1):
        for name in (reversed(ORDERS) if i % 2 else ORDERS):
            lines.extend([":time", f"?- {name}(Y,Z,K).", ":time"])
            schedule.append(name)
    return "\n".join(lines) + "\n", schedule


def observe(binary, directory, facts, expected, repeats):
    src, schedule = program(facts, repeats)
    path = directory / "case.dl"
    path.write_text(src)
    raw = subprocess.run([binary, ":memory:", path], capture_output=True, text=True, timeout=120,
                         check=True).stdout
    plans = [s for s in raw.splitlines() if " CROSS JOIN " in s]
    timings = {name: [] for name in ORDERS}
    for (name, order), sql in zip(ORDERS.items(), plans, strict=True):
        found = re.findall(r'CROSS JOIN "([^"]+)"', sql)
        if (found != [RULE.body[i].table for i in order[1:]] or f"_{name}\"" not in sql
                or "_rowid_" not in sql):
            raise ValueError(f"unexpected recursive SQL {sql}")
    rows, count, at = [], None, 0
    for line in raw.splitlines():
        if match := re.fullmatch(r"Y = (\d+), Z = (\d+), K = (\d+)", line):
            rows.append(tuple(map(int, match.groups())))
        elif match := re.fullmatch(r"\((\d+) found\)", line):
            count = int(match[1])
        elif match := re.fullmatch(r"([\d.]+) ms", line):
            if count != len(rows) or len(rows) != len(expected) or set(rows) != expected:
                raise ValueError(f"wrong result on iteration {at}")
            timings[schedule[at]].append(float(match[1]))
            rows, count = [], None
            at += 1
    if at != len(schedule) or rows or count is not None:
        raise ValueError("missing or extra query")
    return {name: {"sql": sql, "warmup_ms": timings[name][0], "samples_ms": timings[name][1:],
                   "median_ms": statistics.median(timings[name][1:])}
            for name, sql in zip(ORDERS, plans, strict=True)}


def measure(binary, directory, hot, n, repeats, miss):
    facts = fixture(hot, n, miss)
    expected = set() if miss else {(i, 1) if hot == "road" else (1, i) for i in range(1, n + 1)}
    with closing(sqlite3.connect(":memory:")) as db:
        load(db, RULE, facts)
        for order in ORDERS.values():
            if set(db.execute(RULE.sql(order))) != expected:
                raise ValueError("SQLite mismatch")
        size = exact(RULE, db)
        prefixes = {k: size(order[:2]) for k, order in ORDERS.items()}
        start = perf_counter_ns()
        score, chosen, states = memo(RULE, size)
        elapsed = perf_counter_ns() - start
        if score != (0 if miss else n + 1) or chosen[-1] != (1 if hot == "road" else 2):
            raise ValueError("wrong exact plan")
    out = observe(binary, directory, facts, {(1, 1, 0)} | {(y, z, 1) for y, z in expected}, repeats)
    return dict(hot=hot, input_rows_each=n, output_rows=len(expected), intermediate=prefixes, greedy=RULE.greedy(),
                exact_order=chosen, score=score, states=states, exact_planning_ns=elapsed, turso=out)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dl", type=Path, default=ROOT / "target/debug/examples/dl")
    parser.add_argument("--rows", type=int, default=3000)
    parser.add_argument("--repeats", type=int, default=10)
    args = parser.parse_args()
    if not 2 <= args.rows <= 20000 or not 2 <= args.repeats <= 50:
        parser.error("use 2–20000 rows and 2–50 repeats")
    # A concurrent engine build may replace dl. Use the same executable throughout.
    with tempfile.TemporaryDirectory(dir=ROOT / "target") as scratch:
        directory = Path(scratch)
        binary = Path(shutil.copy(args.dl, directory / "dl"))
        digest = sha256(binary.read_bytes()).hexdigest()
        cases = [measure(binary, directory, hot, args.rows, args.repeats, miss)
                 for miss in (False, True) for hot in ("road", "tag")]
        print(json.dumps(dict(dl_sha256=digest, sqlite=sqlite3.sqlite_version, cases=cases), indent=2))


if __name__ == "__main__":
    main()
