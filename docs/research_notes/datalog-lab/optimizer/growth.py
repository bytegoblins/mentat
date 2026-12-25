"""Isolate search overhead with one synthetic size function for both algorithms."""
from itertools import permutations
from statistics import median
from time import perf_counter_ns

from joins import Atom, Rule, memo
from saturate import search


def size(group):
    # Synthetic probe of tie-breaking and extraction, independent of database access.
    return 1 + sum(i * i for i in group)


def timed(fn):
    samples = []
    for _ in range(7):
        start = perf_counter_ns()
        answer = fn()
        samples.append(perf_counter_ns() - start)
    return answer, round(median(samples) / 1000, 1)


def main():
    print("atoms states memo_us classes nodes passes graph_us status")
    for n in range(2, 10):
        rule = Rule(tuple(Atom(f"r{i}", ("X", f"Y{i}")) for i in range(n)), ("X",))
        (cost, order, states), memo_us = timed(lambda: memo(rule, size))
        result, graph_us = timed(lambda: search(rule, size))
        if n <= 7:
            expected = min((sum(size(p[:k]) for k in range(1, n)), (0,) + p)
                           for p in permutations(range(1, n)))
            if (cost, order) != expected:
                raise ValueError("memo missed optimum")
        if result.status == "complete":
            # Ordered disjoint nonempty pairs of subsets, plus n leaves.
            if result.nodes != 3**n - 2 * 2**n + 1 + n or result.classes != 2**n - 1:
                raise ValueError("incomplete AC closure")
            if (cost, order) != (result.score, result.order):
                raise ValueError("extraction mismatch")
        elif result.order != rule.greedy() or result.score is not None:
            raise ValueError("unsafe fallback")
        print(n, states, memo_us, result.classes, result.nodes, result.rounds, graph_us, result.status)


if __name__ == "__main__":
    main()
