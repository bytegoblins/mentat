"""Comparator and scope regressions. No Cargo or Alloy required."""
import unittest
from collections import Counter
from copy import deepcopy

from recursion import compare, expected, request, small_domain, strategy


class Recursion(unittest.TestCase):
    def setUp(self):
        self.case = dict(rule="linear", mode="stored", nodes=2, pair=[1, 0], op="add",
                         old=[[0, 1]], initial=[[0, 1]], edge=[[0, 1], [1, 0]],
                         path=[[0, 0], [0, 1], [1, 0], [1, 1]])
        rows = expected(self.case)
        self.reply = dict(initial=[[0, 1]], on=rows, off=deepcopy(rows), counts=[1, 0])

    def test_input_coverage(self):
        keys = small_domain()
        counts = Counter("repeat" if pair in old and op == "add" else op
                         for old, pair, op in keys)
        self.assertEqual(counts, dict(add=32, delete=32, repeat=32))
        self.assertEqual(len({old for old, _, _ in keys}), 16)

    def test_only_input_crosses_wire(self):
        self.assertEqual(request(7, self.case), "recursion\t7\tlinear stored add 2 1 0 0 1")

    def test_projections_include_empty_answers(self):
        self.assertEqual(expected(dict(self.case, path=[[0, 1]]))[2:],
                         [[[1]], [], [], [[0]]])

    def test_cycle_and_duplicate(self):
        self.assertIsNone(compare(self.case, self.reply))
        self.reply["off"][1].pop()
        self.assertEqual(compare(self.case, self.reply), "rows/off")
        self.reply["on"][2].append([1])
        self.assertEqual(compare(self.case, self.reply), "rows/on")

    def test_rebuild_cannot_mask_missing_follow(self):
        self.reply["counts"] = [0, 1]
        self.assertEqual(compare(self.case, self.reply), "maintenance")
        self.assertIsNone(compare(dict(self.case, mode="wrapper"), self.reply))
        self.assertEqual(strategy(dict(self.case, old=self.case["edge"])), [0, 0])


if __name__ == "__main__":
    unittest.main()
