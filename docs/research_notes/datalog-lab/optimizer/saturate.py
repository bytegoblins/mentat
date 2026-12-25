"""D3 pilot. Specialized e-graph for associative, commutative inner joins.

Each class is identified by its set of atom occurrences. A leaf is a singleton.
A join node is a pair of child classes. No other equality is admitted.
"""
from collections import defaultdict
from dataclasses import dataclass
from functools import cache


@dataclass(frozen=True)
class Result:
    status: str
    order: tuple[int, ...]
    score: int | None
    classes: int
    nodes: int
    rounds: int


def search(rule, size, *, limit=2048, rounds=16, commute=True, associate=True):
    graph = defaultdict(set)
    count = 0
    passes = 0

    def stop():
        # Never extract an incomplete rewrite or spend time costing a fallback.
        return Result("exhausted", rule.greedy(), None, len(graph), count, passes)

    def add(left, right):
        nonlocal count
        if left & right:
            raise ValueError("a join duplicated an occurrence")
        group = left | right
        if (left, right) in graph.get(group, ()):
            return True
        if count >= limit:
            return False
        graph[group].add((left, right))
        count += 1
        return True

    if len(rule.body) > limit:
        return stop()
    for i in range(len(rule.body)):
        graph[frozenset([i])] = set()
        count += 1
    root = frozenset([0])
    for i in range(1, len(rule.body)):
        if not add(root, frozenset([i])):
            return stop()
        root = root | {i}

    for passes in range(1, rounds + 1):
        before = count
        snapshot = {k: tuple(v) for k, v in graph.items()}
        for nodes in snapshot.values():
            for left, right in nodes:
                if commute and not add(right, left):
                    return stop()
                if associate:
                    # (A B) C -> A (B C). Commutativity supplies the other direction.
                    for a, b in snapshot[left]:
                        if not add(b, right) or not add(a, b | right):
                            return stop()
        if count == before:
            break
    else:
        return stop()

    @cache
    def extract(group):
        if group == {0}:
            return 0, (0,)
        # The execution contract only permits a pinned, left-deep plan.
        cost = size(group)
        choices = []
        for left, right in graph[group]:
            if 0 in left and len(right) == 1:
                prefix = extract(left)
                if prefix is not None:
                    choices.append((prefix[0] + cost, prefix[1] + tuple(right)))
        return min(choices, default=None)

    score, order = extract(root)
    return Result("complete", order, score, len(graph), count, passes)

