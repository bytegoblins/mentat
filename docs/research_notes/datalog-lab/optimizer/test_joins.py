"""Run with python3 -B test_joins.py. No engine build or database file needed."""
from contextlib import closing
from itertools import permutations, product
import sqlite3
import unittest

from baseline import RULE, fixture, program
from joins import Atom, Rule, exact, load, memo
from saturate import search


def subsets(rows):
    return [[r for i, r in enumerate(rows) if mask & (1 << i)] for mask in range(1 << len(rows))]


class Joins(unittest.TestCase):
    def check_orders(self, rule, facts):
        expected = rule.evaluate(facts)
        with closing(sqlite3.connect(":memory:")) as db:
            load(db, rule, facts)
            size = exact(rule, db)
            exhaustive = []
            for rest in permutations(range(1, len(rule.body))):
                order = (0,) + rest
                rows = db.execute(rule.sql(order)).fetchall()
                self.assertCountEqual(rows, expected)
                cost = sum(size(order[:n]) for n in range(2, len(order) + 1))
                exhaustive.append((cost, order))
            cost, chosen, states = memo(rule, size)
            self.assertEqual((cost, chosen), min(exhaustive))
            self.assertEqual(states, 2 ** (len(rule.body) - 1))
            result = search(rule, size)
            self.assertEqual(result.status, "complete")
            self.assertEqual((result.score, result.order), min(exhaustive))

    def test_binary_domain(self):
        seeds = subsets([(0,), (1,)])
        edges = subsets(list(product(range(2), repeat=2)))
        for seed, road, tag in product(seeds, edges, edges):
            self.check_orders(RULE, dict(seed=seed, road=road, tag=tag))

    def test_repeated_occurrences_and_projection(self):
        # Different aliases, repeated variables within a row, and two paths to 3.
        rule = Rule((RULE.body[0], Atom("e", ("X", "Y")), Atom("e", ("Y", "Z")),
                     Atom("e", ("Z", "Z")), Atom("e", ("Z", "W"))), ("X", "W"))
        facts = dict(seed=[(0,)], e=[(0, 1), (0, 2), (1, 3), (2, 3), (3, 3), (3, 4)])
        self.assertEqual(rule.evaluate(facts), {(0, 3), (0, 4)})
        self.check_orders(rule, facts)
        self.assertNotEqual(rule.evaluate(facts), Rule(rule.body[:-1], ("X", "Z")).evaluate(facts))

    def test_budget_never_calls_oracle(self):
        self.assertEqual(memo(RULE, lambda _: self.fail(), limit=3), (None, (0, 1, 2), 0))
        for bounds in [dict(rounds=1), dict(limit=5), dict(limit=2)]:
            result = search(RULE, lambda _: self.fail(), **bounds)
            self.assertEqual((result.status, result.order, result.score), ("exhausted", RULE.greedy(), None))

    def test_missing_rewrites_miss_cheaper_plan(self):
        with closing(sqlite3.connect(":memory:")) as db:
            load(db, RULE, fixture("road", 10))
            size = exact(RULE, db)
            self.assertEqual(search(RULE, size).score, 11)
            for fault in [dict(commute=False), dict(associate=False)]:
                self.assertEqual(search(RULE, size, **fault).score, 20)

    def test_fully_bound_key_wins(self):
        rule = Rule(RULE.body + (Atom("person", ("X", "Name"), (0,)),), ("X",))
        self.assertEqual(rule.greedy(), (0, 3, 1, 2))

    def test_invalid_inputs(self):
        for order in [(0, 2, 2), (0, 1), (1, 0, 2), (0, 1, 5)]:
            with self.assertRaises(ValueError):
                RULE.sql(order)
        with self.assertRaises(ValueError):
            Rule(RULE.body, ("unbound",))
        with closing(sqlite3.connect(":memory:")) as db, self.assertRaises(ValueError):
            load(db, RULE, dict(seed=[(None,)], road=[], tag=[]))

    def test_paired_schedule(self):
        _, schedule = program(fixture("road", 10), 2)
        self.assertEqual(schedule, ["roads", "tags", "tags", "roads", "roads", "tags"])


if __name__ == "__main__":
    unittest.main()
