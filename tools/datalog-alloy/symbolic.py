"""Finite ground reference evaluator. No solver, SQL, fresh terms or persistent state.

Symbols are strings. An application is (operator, ordered arguments, result).
The optional rule is X ≡ K :- p(X), q(X). All matching is modulo equality.
"""
from dataclasses import dataclass
from itertools import combinations, product


@dataclass(frozen=True)
class State:
    classes: tuple
    hits: frozenset
    reasons: tuple

    def pairs(self):
        return {(a, b) for group in self.classes for a, b in product(group, repeat=2)}


@dataclass(frozen=True)
class Evaluation:
    status: str
    trace: tuple

    @property
    def result(self):
        if self.status != "complete":
            raise RuntimeError(f"cannot read final result after {self.status}")
        return self.trace[-1]


@dataclass(frozen=True)
class Arithmetic:
    """Existing constants and terms proven defined and nonzero in this scope."""
    zero: str
    one: str
    nonzero: frozenset

    def rewrites(self, apps, group):
        zero, one = group[self.zero], group[self.one]
        if zero == one or zero & self.nonzero:
            raise ValueError("contradictory arithmetic evidence")
        for op, args, out in apps:
            if op not in ("Add", "Mul", "Div"):
                continue
            x, y = args
            if op == "Add" and y in zero:
                yield out, x, "add zero"
            if op == "Mul" and y in one:
                yield out, x, "multiply by one"
            if op == "Div" and y in group[x] and group[x] & (self.nonzero | one):
                yield out, self.one, "defined nonzero self-division"


def evaluate(sorts, links=(), apps=(), *, p=(), q=(), target=None,
             arithmetic=None, max_rounds=None, cancelled=lambda: False):
    """Full scans over an explicit partition. One round applies all pending equations.

    max_rounds counts changing rounds after the supplied equalities. A final
    read-only scan is allowed. Incomplete snapshots are diagnostic only.
    """
    if max_rounds is not None and max_rounds < 0:
        raise ValueError("negative round bound")
    links = sorted(links)
    apps = sorted(apps)
    p, q = set(p), set(q)
    referenced = p | q | {x for edge in links for x in edge}
    if target is not None:
        referenced.add(target)
    if arithmetic:
        referenced.update({arithmetic.zero, arithmetic.one} | arithmetic.nonzero)
    for _, args, out in apps:
        referenced.update(args)
        referenced.add(out)
    if referenced - sorts.keys():
        raise ValueError("unknown term")
    if len({sorts[x] for x in p | q | ({target} if target is not None else set())}) > 1:
        raise ValueError("rule sort mismatch")
    signatures = {}
    for op, args, out in apps:
        signature = tuple(sorts[x] for x in args), sorts[out]
        if signatures.setdefault(op, signature) != signature:
            raise ValueError("inconsistent constructor signature")
    if arithmetic:
        expr = sorts[arithmetic.zero]
        if any(sorts[x] != expr for x in arithmetic.nonzero | {arithmetic.one}):
            raise ValueError("arithmetic sort mismatch")
        for op in ("Add", "Mul", "Div"):
            if op in signatures and signatures[op] != ((expr, expr), expr):
                raise ValueError("expected binary arithmetic on expressions")

    # Multiple keys can point to one immutable set. No representative IDs.
    group = {x: frozenset([x]) for x in sorts}

    def combine(equations):
        reasons = []
        for a, b, reason in equations:
            if sorts[a] != sorts[b]:
                raise ValueError("cross-sort equality")
            if group[a] == group[b]:
                continue
            merged = group[a] | group[b]
            for x in merged:
                group[x] = merged
            reasons.append((a, b, reason))
        return tuple(reasons)

    reasons = combine((a, b, "input") for a, b in links)
    trace = []
    while True:
        if cancelled():
            return Evaluation("cancelled", tuple(trace))
        classes = tuple(sorted(set(group.values()), key=min))
        hits = frozenset(x for c in classes if c & p and c & q for x in c)
        trace.append(State(classes, hits, reasons))
        pending = []
        for (f, left, a), (g, right, b) in combinations(apps, 2):
            if f == g and group[a] != group[b] and all(
                group[x] == group[y] for x, y in zip(left, right, strict=True)
            ):
                pending.append((a, b, (f, left, right)))
        if target is not None:
            for x in sorted(hits - group[target]):
                pending.append((x, target, "p and q"))
        if arithmetic:
            for a, b, reason in arithmetic.rewrites(apps, group):
                if group[a] != group[b]:
                    pending.append((a, b, reason))
        if not pending:
            return Evaluation("complete", tuple(trace))
        if max_rounds is not None and len(trace) > max_rounds:
            return Evaluation("exhausted", tuple(trace))
        reasons = combine(pending)


@dataclass(frozen=True)
class Tree:
    root: str
    children: tuple = ()

    @property
    def cost(self):
        return 1 + sum(t.cost for t in self.children)


def extract(classes, leaves, nodes):
    """Cheapest finite binary trees by relaxation. Break ties by child IDs.

    Unproductive cycles are absent. Child references share trees in memory,
    but each occurrence contributes to the cost.
    """
    classes = set(classes)
    nodes = sorted(nodes)
    leaves = set(leaves)
    if not leaves <= classes or any(not set(node) <= classes for node in nodes):
        raise ValueError("unknown class")
    best = {x: (1, ()) for x in leaves}
    while True:
        changed = False
        for x, left, right in nodes:
            if left in best and right in best:
                choice = (1 + best[left][0] + best[right][0], (left, right))
                if x not in best or choice < best[x]:
                    best[x] = choice
                    changed = True
        if not changed:
            break
    trees = {}
    for x in sorted(best, key=best.get):
        trees[x] = Tree(x, tuple(trees[y] for y in best[x][1]))
    return trees


def guarded_example(lo, hi):
    """The design note's Add(Div(x,x),0) on a supplied finite integer domain."""
    if lo > hi:
        raise ValueError("contradictory evidence")
    sorts = dict.fromkeys(("x", "zero", "one", "div", "sum"), "Expr")
    facts = frozenset({"x"}) if hi < 0 or lo > 0 else frozenset()
    apps = [("Div", ("x", "x"), "div"), ("Add", ("div", "zero"), "sum")]
    state = evaluate(sorts, apps=apps, arithmetic=Arithmetic("zero", "one", facts)).result
    # Use the leaf as the display name where possible.
    leaves = {"x", "zero", "one"}
    ids = {x: min(c & leaves or c) for c in state.classes for x in c}
    nodes = [(ids[out], ids[a], ids[b]) for _, (a, b), out in apps]
    return extract(ids.values(), leaves, nodes)[ids["sum"]]
