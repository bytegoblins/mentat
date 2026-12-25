"""Regression and exhaustive small-domain checks. No Alloy process required."""
from itertools import combinations, product
import unittest

from symbolic import Arithmetic, Tree, evaluate, extract, guarded_example
from symbolic_alloy import compare, small_keys


def subsets(xs):
    for i in range(len(xs) + 1):
        yield from combinations(xs, i)


class SaturationTests(unittest.TestCase):
    def test_nested_congruence_and_budget(self):
        sorts = dict.fromkeys("abxypq", "T")
        apps = [("f", ("a",), "x"), ("f", ("b",), "y"),
                ("g", ("x",), "p"), ("g", ("y",), "q")]
        partial = evaluate(sorts, [("a", "b")], apps, max_rounds=1)
        self.assertEqual(partial.status, "exhausted")
        with self.assertRaises(RuntimeError):
            _ = partial.result
        self.assertNotIn(("p", "q"), partial.trace[-1].pairs())
        full = evaluate(sorts, [("a", "b")], reversed(apps), max_rounds=2)
        self.assertEqual(full.trace[:2], partial.trace)
        self.assertEqual(full.result.classes, (set("ab"), set("pq"), set("xy")))
        self.assertEqual(full.result.reasons[0][2][0], "g")
        self.assertEqual(evaluate(sorts, [], apps).result.pairs(), {(x, x) for x in sorts})

    def test_interrupt_at_round_boundary(self):
        stop = iter([False, True])
        result = evaluate({"a": "T", "b": "T"}, p="a", q="a", target="b",
                          cancelled=lambda: next(stop))
        self.assertEqual(result.status, "cancelled")
        with self.assertRaises(RuntimeError):
            _ = result.result

    def test_class_members_enable_join_then_new_collision(self):
        sorts = dict.fromkeys("abcdef", "T")
        apps = [("f", ("a",), "c"), ("f", ("b",), "d"), ("f", ("e",), "f")]
        result = evaluate(sorts, [("a", "b")], apps, p="c", q="d", target="e")
        self.assertFalse(result.trace[0].hits)
        self.assertEqual(result.trace[1].hits, set("cd"))
        self.assertEqual(result.result.hits, set("cde"))
        self.assertNotIn("f", result.result.hits)
        # Reverse the dependency. An equality rule triggers congruence.
        other = evaluate(sorts, apps=apps, p="a", q="a", target="e")
        self.assertIn(("c", "f"), other.result.pairs())

    def test_sort_and_signature_checks(self):
        sorts = {"a": "A", "b": "B"}
        with self.assertRaisesRegex(ValueError, "cross-sort"):
            evaluate(sorts, [("a", "b")])
        with self.assertRaisesRegex(ValueError, "unknown"):
            evaluate(sorts, q=["missing"])
        with self.assertRaisesRegex(ValueError, "signature"):
            evaluate(sorts, apps=[("f", ("a",), "b"), ("f", ("b",), "b")])

    def test_ordered_children_and_no_injectivity(self):
        sorts = dict.fromkeys("abxyz", "E")
        apps = [("f", ("a", "b"), "x"), ("f", ("b", "a"), "y"), ("f", ("a", "a"), "z")]
        self.assertEqual(len(evaluate(sorts, apps=apps).result.classes), 5)
        result = evaluate(sorts, [("x", "y")], apps).result
        self.assertNotIn(("a", "b"), result.pairs())
        self.assertNotIn(("x", "z"), result.pairs())

    def test_guarded_rewrites(self):
        for lo, hi in product(range(-2, 3), repeat=2):
            if lo > hi:
                with self.assertRaises(ValueError):
                    guarded_example(lo, hi)
            else:
                expected = Tree("div", (Tree("x"), Tree("x"))) if lo <= 0 <= hi else Tree("one")
                self.assertEqual(guarded_example(lo, hi), expected)
        sorts = dict.fromkeys("01xyzw", "E")
        apps = [("Mul", ("x", "1"), "y"), ("Div", ("x", "y"), "z"),
                ("Add", ("z", "0"), "w")]
        guarded = Arithmetic("0", "1", frozenset("x"))
        result = evaluate(sorts, apps=apps, arithmetic=guarded)
        self.assertEqual(result.result.classes, (set("0"), set("1zw"), set("xy")))
        self.assertNotIn(("z", "1"), result.trace[1].pairs())
        with self.assertRaisesRegex(ValueError, "contradictory"):
            evaluate(sorts, [("x", "0")], arithmetic=guarded)


class ExtractionTests(unittest.TestCase):
    def test_depth_and_tie_break(self):
        nodes = [("x", "b", "a"), ("x", "a", "b"), ("y", "x", "x"), ("x", "x", "x")]
        a = extract("abxy", "ab", nodes)
        self.assertEqual(a, extract("abxy", "ba", reversed(nodes)))
        self.assertEqual(a["x"].children, (Tree("a"), Tree("b")))
        self.assertEqual(a["y"].cost, 7)

    def test_every_two_class_graph(self):
        # A cheapest positive-cost finite tree cannot repeat a class on a path.
        def trees(root, seen):
            if root in seen:
                return
            if root in leaves:
                yield Tree(root)
            for x, a, b in nodes:
                if x == root:
                    for l in trees(a, seen | {x}):
                        for r in trees(b, seen | {x}):
                            yield Tree(x, (l, r))

        for nodes in subsets(list(product("ab", repeat=3))):
            for leaves in subsets("ab"):
                results = extract("ab", leaves, nodes)
                for root in "ab":
                    candidates = list(trees(root, set()))
                    if candidates:
                        self.assertIn(results[root], candidates)
                        self.assertEqual(results[root].cost, min(t.cost for t in candidates))
                    else:
                        self.assertNotIn(root, results)


class HarnessTests(unittest.TestCase):
    def test_domain_size(self):
        self.assertEqual(len(small_keys()), 576)

    def test_wrong_answer_detected(self):
        case = {"atoms": {"this/Item": ["a", "b"]},
                "fields": {"links": [], "a": [["Case", "a"]], "b": [["Case", "b"]],
                           "p": [["Case", "a"]], "q": [["Case", "b"]],
                           "priorHits": [], "finalHits": [["Obs", "a"], ["Obs", "b"]]}}
        compare("matching", "bridge", case)
        case["fields"]["finalHits"].clear()
        with self.assertRaisesRegex(ValueError, "finalHits"):
            compare("matching", "bridge", case)


if __name__ == "__main__":
    unittest.main()
