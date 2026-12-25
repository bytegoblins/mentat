"""Tiny left-deep join memo. Exact counts are a teaching oracle, not a cost estimator.

Only positive natural joins, unique non-null facts, no early projection. Every
order begins at the current frontier. SQL counts describe logical prefixes,
independent of the physical join order the local SQLite library chooses.
"""

from functools import cache
from itertools import permutations
import sqlite3


def run(db, hot, n):
    db.executescript("""
        DROP TABLE IF EXISTS frontier;
        DROP TABLE IF EXISTS road;
        DROP TABLE IF EXISTS tag;
        CREATE TABLE frontier(x INTEGER PRIMARY KEY);
        CREATE TABLE road(x INTEGER NOT NULL, y INTEGER NOT NULL, PRIMARY KEY(x,y));
        CREATE TABLE tag(x INTEGER NOT NULL, z INTEGER NOT NULL, PRIMARY KEY(x,z));
        INSERT INTO frontier VALUES (1);
    """)
    for name in ("road", "tag"):
        rows = [(1 if name == hot else i, i) for i in range(1, n + 1)]
        db.executemany(f"INSERT INTO {name} VALUES (?,?)", rows)

    def query(cols, order):
        # All identifiers are constants in this file.
        return db.execute(f"SELECT {cols} FROM " + " NATURAL JOIN ".join(order))

    @cache
    def size(group):
        return query("count(*)", sorted(group)).fetchone()[0]

    @cache
    def best(group):
        if not group:
            return 0, ("frontier",)
        # Each alternative appends one occurrence to a smaller group.
        candidates = []
        for last in sorted(group):
            cost, prefix = best(group - {last})
            candidates.append((cost + size(group | {"frontier"}), prefix + (last,)))
        return min(candidates)

    alternatives = ("road", "tag")
    costs = {}
    for rest in permutations(alternatives):
        order = ("frontier",) + rest
        rows = sorted(query("x,y,z", order))
        expected = [(1, i, 1) if hot == "road" else (1, 1, i) for i in range(1, n + 1)]
        assert rows == expected
        middle = size(frozenset(order[:2]))
        costs[order] = middle + len(rows)
        print(f"{hot=} {order} intermediate={middle} output={len(rows)}")

    score, order = best(frozenset(alternatives))
    assert (score, order) == min((v, k) for k, v in costs.items())
    assert score == n + 1 and order[-1] == hot
    print(f"chosen={order} score={score}\n")


if __name__ == "__main__":
    connection = sqlite3.connect(":memory:")
    try:
        for skew in ("road", "tag"):
            run(connection, skew, 1000)
    finally:
        connection.close()
