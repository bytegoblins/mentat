"""D2. Integer set relations, inner equijoins, one pinned input, projection last."""
from dataclasses import dataclass
from functools import cache
from itertools import product
import re


@dataclass(frozen=True)
class Atom:
    table: str
    variables: tuple[str, ...]
    key: tuple[int, ...] = ()

    def __post_init__(self):
        if not re.fullmatch("[a-z][a-z_0-9]*", self.table) or not self.variables:
            raise ValueError(self)
        if any(not 0 <= k < len(self.variables) for k in self.key):
            raise ValueError(self.key)


@dataclass(frozen=True)
class Rule:
    # Occurrence zero is pinned. Two occurrences may refer to the same table.
    body: tuple[Atom, ...]
    head: tuple[str, ...]

    def __post_init__(self):
        if not self.body or not self.head or not set(self.head).issubset(self.variables(range(len(self.body)))):
            raise ValueError("missing frontier or unbound output")
        schemas = {}
        for atom in self.body:
            schema = len(atom.variables), atom.key
            if schemas.setdefault(atom.table, schema) != schema:
                raise ValueError("inconsistent schema")

    def variables(self, order):
        return {v for i in order for v in self.body[i].variables}

    def sql(self, order, *, count=False):
        if (not order or order[0] != 0 or len(set(order)) != len(order)
                or not set(order) <= set(range(len(self.body)))
                or (not count and len(order) != len(self.body))):
            raise ValueError("expected distinct occurrences starting at the frontier")
        tables, tests, columns = [], [], {}
        for i in order:
            atom = self.body[i]
            tables.append(f'"{atom.table}" AS a{i}')
            for j, var in enumerate(atom.variables):
                col = f"a{i}.c{j}"
                prior = columns.setdefault(var, col)
                if prior != col:
                    tests.append(f"{col} = {prior}")
        select = "count(*)" if count else "DISTINCT " + ", ".join(columns[x] for x in self.head)
        where = " WHERE " + " AND ".join(tests) if tests else ""
        return "SELECT " + select + " FROM " + " CROSS JOIN ".join(tables) + where

    def greedy(self):
        """compile.rs join_order restricted to keyed atoms with only variables."""
        order = [0]
        while len(order) < len(self.body):
            bound = self.variables(order)

            def score(i):
                atom = self.body[i]
                known = {j for j, v in enumerate(atom.variables) if v in bound}
                one = bool(atom.key) and set(atom.key) <= known
                return one, bool(known), len(known), -i

            order.append(max((i for i in range(len(self.body)) if i not in order), key=score))
        return tuple(order)

    def evaluate(self, facts):
        """Independent tiny-instance oracle by exhaustive row assignments."""
        result = set()
        for rows in product(*(facts[a.table] for a in self.body)):
            env = {}
            pairs = [(v, value) for atom, row in zip(self.body, rows, strict=True)
                     for v, value in zip(atom.variables, row, strict=True)]
            if all(env.setdefault(v, value) == value for v, value in pairs):
                result.add(tuple(env[x] for x in self.head))
        return result


def memo(rule, size, *, limit=256):
    """Minimize the sum of prefix cardinalities after the fixed first scan.

    size receives a set of occurrence IDs. Its estimates must be order independent.
    Return the greedy plan without calling size if the state budget is insufficient.
    """
    if 1 << (len(rule.body) - 1) > limit:
        return None, rule.greedy(), 0

    @cache
    def best(group):
        if len(group) == 1:
            return 0, (0,)
        cost = size(group)
        choices = []
        for last in group - {0}:
            prev, order = best(group - {last})
            choices.append((prev + cost, order + (last,)))
        return min(choices)

    score, order = best(frozenset(range(len(rule.body))))
    return score, order, best.cache_info().currsize


def exact(rule, db):
    """Diagnostic oracle. Executing COUNT on every subset can dominate the query."""
    def size(group):
        return db.execute(rule.sql(sorted(group), count=True)).fetchone()[0]
    return size


def load(db, rule, facts):
    """Create private SQLite fixtures with set keys and non-null integers."""
    made = set()
    for atom in rule.body:
        if atom.table in made:
            continue
        made.add(atom.table)
        width = len(atom.variables)
        cols = ", ".join(f"c{i} INTEGER NOT NULL" for i in range(width))
        key = ", ".join(f"c{i}" for i in (atom.key or range(width)))
        db.execute(f'CREATE TABLE "{atom.table}" ({cols}, PRIMARY KEY ({key}))')
        rows = facts[atom.table]
        if any(len(row) != width or any(type(x) is not int for x in row) for row in rows):
            raise ValueError("only integer facts")
        db.executemany(f'INSERT INTO "{atom.table}" VALUES ({",".join("?" * width)})', rows)

