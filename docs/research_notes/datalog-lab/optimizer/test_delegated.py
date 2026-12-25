"""Protocol checks, plus small end-to-end runs when the release runner is built."""
from collections import Counter
import unittest

from delegated import BINARY, ORDERS, RULE, benchmark, matched_skew, order_of, queries, schedule


class Baseline(unittest.TestCase):
    def test_matching_distributions(self):
        for n in (8, 9):
            for hot in ("road", "tag"):
                for miss in (True, False):
                    facts = matched_skew(hot, n, miss)
                    def histogram(table):
                        return sorted(Counter(k for k, _ in facts[table]).values())
                    self.assertEqual(histogram("road"), histogram("tag"))
                    self.assertEqual(len(RULE.evaluate(facts)), 0 if miss else n // 2)

    def test_plan_details(self):
        self.assertEqual(order_of(["SCAN a0", "SEARCH a2 USING COVERING INDEX x (c0=?)",
                                   "SCAN a1", "USE TEMP B-TREE FOR DISTINCT"]), (0, 2, 1))
        plan = ["SCAN road AS a1", "SEARCH a0 USING INTEGER PRIMARY KEY (rowid=?)",
                "SEARCH a2 USING COVERING INDEX y (c0=?)"]
        self.assertEqual(order_of(plan), (1, 0, 2))
        for bad in (plan[1:], plan + ["SCAN a1"], plan + ["HASH JOIN"], ["SCAN seed"]):
            self.assertIsNone(order_of(bad))

    def test_equivalent_controls(self):
        sql = queries()
        self.assertNotIn("CROSS JOIN", sql["native"])
        self.assertEqual(sql["native"], sql["roads"].replace(" CROSS JOIN ", ", "))
        self.assertTrue(all(sql[k].count("CROSS JOIN") == 2 for k in ORDERS))
        for column in zip(*schedule(3)):
            self.assertCountEqual(column, sql)

    @unittest.skipUnless(BINARY.exists(), "build sql-runner for end-to-end replay")
    def test_both_engines(self):
        for backend in ("sqlite", "turso"):
            for hot in ("road", "tag"):
                for miss in (True, False):
                    with self.subTest(backend=backend, hot=hot, miss=miss):
                        case = benchmark(backend, hot, 20, miss, 3)
                        for stage in ("before", "after"):
                            result = case[stage]
                            self.assertEqual(result["greedy"], "roads")
                            self.assertEqual(result["memo"], "tags" if hot == "road" else "roads")
                            self.assertEqual(result["memo_score"], 0 if miss else 21)
                            for name in ORDERS:
                                self.assertTrue(result["arms"][name]["forced_honored"])


if __name__ == "__main__":
    unittest.main()
