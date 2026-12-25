"""Emit SQL for schema_lab. See docs/reviews/datalog-conditions-and-planning.md."""

import argparse
import sqlite3
import subprocess
import tempfile
from itertools import product
from pathlib import Path


def fixture(n):
    people = ",".join(f"({i})" for i in range(1, n + 1))
    return f"""CREATE TABLE mon(id INT NOT NULL UNIQUE);
CREATE TABLE stat(id INT NOT NULL UNIQUE);
CREATE TABLE base(p INT NOT NULL, s INT NOT NULL, v INT, UNIQUE(p,s));
CREATE TABLE pair(p INT NOT NULL, q INT NOT NULL, UNIQUE(p,q));
INSERT INTO stat VALUES (1),(2),(3),(4),(5),(6);
INSERT INTO mon VALUES {people};
INSERT INTO base SELECT m.id, s.id, m.id FROM mon m, stat s;
INSERT INTO pair VALUES (1,2),(2,1);"""


# SQL shapes from the dominance example, with explicit membership guards.
BROAD = """WITH better(p,q,s) AS MATERIALIZED (
  SELECT a.p,b.p,a.s FROM base a, base b
  WHERE a.v IS NOT NULL AND b.v IS NOT NULL AND b.s=a.s AND a.v>b.v
), failed(p,q) AS MATERIALIZED (
  SELECT DISTINCT m.id,n.id FROM {domain}
  WHERE NOT EXISTS (SELECT 1 FROM better x WHERE x.p=m.id AND x.q=n.id AND x.s=s.id)
)
SELECT p,q FROM pair t WHERE NOT EXISTS (SELECT 1 FROM failed f WHERE f.p=t.p AND f.q=t.q)"""

RESTRICTED = """WITH better(p,q,s) AS MATERIALIZED (
  SELECT t.p,t.q,a.s FROM {sources}
  WHERE a.v IS NOT NULL AND b.v IS NOT NULL AND a.p=t.p AND b.p=t.q
    AND b.s=a.s AND a.v>b.v
), failed(p,q) AS MATERIALIZED (
  SELECT DISTINCT t.p,t.q FROM pair t, stat s
  WHERE t.p IN (SELECT id FROM mon) AND t.q IN (SELECT id FROM mon)
    AND NOT EXISTS (SELECT 1 FROM better x WHERE x.p=t.p AND x.q=t.q AND x.s=s.id)
)
SELECT p,q FROM pair t WHERE NOT EXISTS (SELECT 1 FROM failed f WHERE f.p=t.p AND f.q=t.q)"""

CORRELATED = """SELECT p,q FROM pair
WHERE NOT EXISTS (SELECT 1 FROM mon m, mon n, stat s
  WHERE m.id=pair.p AND n.id=pair.q AND NOT EXISTS (
    SELECT 1 FROM base a, base b
    WHERE a.p=m.id AND b.p=n.id AND a.s=s.id AND b.s=s.id AND a.v>b.v))"""


def dominance(n):
    ids = range(1, n + 1)
    plans = {
        "broad": BROAD.format(domain="mon m, mon n, stat s"),
        "stat_first": BROAD.format(domain="stat s CROSS JOIN mon m CROSS JOIN mon n"),
        "restricted": RESTRICTED.format(sources="pair t, base a, base b"),
        "pair_first": RESTRICTED.format(sources="pair t CROSS JOIN base a CROSS JOIN base b"),
        "correlated": CORRELATED,
    }
    yield "two", fixture(n), plans, [(2, 1)]
    yield "dense", """DELETE FROM pair;
INSERT INTO pair SELECT a.id,b.id FROM mon a, mon b;""", plans, [
        (p, q) for p, q in product(ids, repeat=2) if p > q
    ]
    # ID 99 is absent. The original failure helper ranges over existing IDs.
    yield "nullable", """DELETE FROM pair;
INSERT INTO pair VALUES (2,1),(1,99),(3,1);
UPDATE base SET v=NULL WHERE p=3 AND s=2;""", plans, [(1, 99), (2, 1)]
    yield "empty", "DELETE FROM stat;", plans, [(1, 99), (2, 1), (3, 1)]


def salary():
    # Test a commit decision only. Returning all witnesses is a different workload.
    plans = {
        "one_predicate": "SELECT EXISTS(SELECT 1 FROM emp WHERE pay<50 OR pay>1000)",
        "two_probes": """SELECT EXISTS(SELECT 1 FROM emp WHERE pay<50)
  OR EXISTS(SELECT 1 FROM emp WHERE pay>1000)""",
    }
    yield "unindexed", """CREATE TABLE emp(id INTEGER PRIMARY KEY, pay INT);
WITH RECURSIVE ids(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM ids WHERE i<10000)
INSERT INTO emp SELECT i, CASE WHEN i%10=0 THEN NULL ELSE 500 END FROM ids;""", plans, [(0,)]
    yield "indexed", "CREATE INDEX by_pay ON emp(pay);", plans, [(0,)]
    yield "outlier", "UPDATE emp SET pay=1001 WHERE id=9999;", plans, [(1,)]


def emit(cases):
    # Cross-check every answer in SQLite before emitting the Turso experiment.
    db = sqlite3.connect(":memory:")
    for name, setup, plans, expected in cases:
        db.executescript(setup)
        print("--@ exec", name)
        print(setup)
        for label, query in plans.items():
            if sorted(db.execute(query)) != expected:
                raise ValueError(f"unexpected SQLite result for {name}/{label}")
            for block in ("plan", "query"):
                print("--@", block, f"{name}_{label}")
                print(query + ";")
    db.close()


def check_denials(dl):
    """Compare existing Datalog forms. Any non-denial failure stops the probe."""
    forms = {
        "separate": ":- emp(pay: P), P < 50.\n:- emp(pay: P), P > 1000.",
        "combined": """bad(E,P) :- emp(id: E, pay: P), P < 50.
bad(E,P) :- emp(id: E, pay: P), P > 1000.
:- bad(E,P).""",
        "impossible": ":- emp(pay: P), P < 50, P > 1000.",
    }
    refused = dict.fromkeys(forms, 0)
    with tempfile.TemporaryDirectory() as folder:
        program = Path(folder) / "check.dl"
        for pair in product(["absent", "null", 49, 50, 1000, 1001], repeat=2):
            facts = "".join(
                f"emp({i},{v}).\n" for i, v in enumerate(pair, 1) if v != "absent"
            )
            for name, body in forms.items():
                program.write_text(f".rel emp(id: int, pay: int?) key id\n{body}\n{facts}")
                run = subprocess.run(
                    [dl, ":memory:", program], capture_output=True, text=True, timeout=10
                )
                if run.returncode and "violated: Some(Violations" not in run.stderr:
                    raise RuntimeError(run.stderr)
                expected = name != "impossible" and any(v in (49, 1001) for v in pair)
                if bool(run.returncode) != expected:
                    raise ValueError(f"{name} disagreed for {pair}: {run.stderr}")
                refused[name] += bool(run.returncode)
    print("Refusals out of 36:", refused)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("case", choices=("12", "48", "salary", "denials"))
    parser.add_argument("--dl", default="target/release/examples/dl")
    args = parser.parse_args()
    if args.case == "denials":
        check_denials(args.dl)
    else:
        emit(salary() if args.case == "salary" else dominance(int(args.case)))
