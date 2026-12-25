"""Replay a symbolic_alloy.py run offline and compare incremental Rust with full scans."""
import argparse
import json
from pathlib import Path
import random
import subprocess
import sys

sys.dont_write_bytecode = True
import symbolic_alloy as alloy
from symbolic import evaluate


def require(ok, detail):
    if not ok:
        raise ValueError(detail)


def check_proof(events, target, threshold, roots, proof):
    """Replay each edge using source facts and only the already justified prefix."""
    group = list(range(len(roots)))

    def source(i, tag):
        require(0 <= i < len(events) and tag in events[i], (i, tag))
        return events[i][tag]

    for a, b, reason in proof:
        (kind, ids), = reason.items()
        require(0 <= a < len(group) and 0 <= b < len(group) and group[a] != group[b], (a, b))
        if kind == "Input":
            require(source(ids, "Link") == [a, b], reason)
        elif kind == "Congruence":
            i, j = ids
            f, xs, x = source(i, "App")
            g, ys, y = source(j, "App")
            require((x, y, f) == (a, b, g) and
                    [group[t] for t in xs] == [group[t] for t in ys], reason)
        elif kind == "Join":
            i, j = ids
            if 0 <= i < len(events) and "Min" in events[i]:
                p, v = source(i, "Min")
                require(threshold is not None and v <= threshold, reason)
            else:
                p = source(i, "P")
            require(a == p and b == target and group[p] == group[source(j, "Q")], reason)
        else:
            raise ValueError(reason)
        group = [group[a] if x == group[b] else x for x in group]
    require(all(0 <= r < len(group) and group[x] == group[r] and roots[r] == r
                for x, r in enumerate(roots)) and len(set(group)) == len(set(roots)), proof)


def pairs(names, roots):
    return {(x, y) for x, a in zip(names, roots, strict=True)
            for y, b in zip(names, roots, strict=True) if a == b}


def reference(sorts, events, target, threshold):
    def facts(key):
        return [e[key] for e in events if key in e]

    scores = facts("Min")
    p = set(facts("P"))
    if threshold is not None:
        # Existential over raw observations, independent of the cached class minimum.
        p.update(x for x, v in scores if v <= threshold)
    state = evaluate(dict(enumerate(sorts)), facts("Link"),
                     [(f, tuple(args), y) for f, args, y in facts("App")],
                     p=p, q=facts("Q"), target=target).result
    minima = [None] * len(sorts)
    for group in state.classes:
        value = min((v for x, v in scores if x in group), default=None)
        for x in group:
            minima[x] = value
    return state.pairs(), sorted(state.hits), minima


class Lab:
    def __init__(self, process):
        self.proc = process
        self.checked = 0

    def send(self, data):
        print(json.dumps(data), file=self.proc.stdin, flush=True)
        answer = json.loads(self.proc.stdout.readline())
        require("stop" not in answer, (data, answer))
        return answer

    def run(self, sorts, batches, target=None, threshold=None, first=False):
        request = dict(sorts=sorts, batches=batches, target=target, threshold=threshold, first=first)
        out = self.send({"Run": request})
        events = []
        for batch, state in zip(batches, out["snapshots"], strict=True):
            events.extend(batch)
            roots = state["roots"]
            check_proof(events, target, threshold, roots, state["proof"])
            actual = pairs(range(len(sorts)), roots), state["hits"], state["minima"]
            expected = reference(sorts, events, target, threshold)
            require(actual == expected, (request, len(events), actual, expected))
            self.checked += 1
        return out


def observe(lab, name, case):
    def rows(field):
        return sorted(alloy.tuples(case, field))

    def one(field):
        return alloy.one(case, field)

    def atoms(sig):
        return sorted(alloy.atoms(case, sig))

    if name == "intervals":
        out = lab.send({"Interval": [int(one(x)) for x in ("lo", "hi", "lo2", "hi2")]})
        return {"domainOut": {(str(x),) for x in out["domain"]},
                "guardOut": {("1",)} if out["guard"] else set()}
    if name == "extraction":
        names = atoms("Class")
        costs = lab.send({"Costs": dict(n=len(names), leaves=[names.index(x) for x, in rows("leaf")],
                                       nodes=[[names.index(x) for x in t] for t in rows("nodes")])})
        return {"costOut": {(x, str(v)) for x, v in zip(names, costs, strict=True) if v is not None}}

    if name == "terms":
        sorts = {x: s for s in ("Expr", "Person") for x in atoms(s)}
    elif name == "history":
        sorts = {x: "Id" for x, _ in rows("f")}
        sorts.update(dict.fromkeys(atoms("Image"), "Image"))
    else:
        sig = {"saturation": "T", "congruence": "Term"}.get(name, "Item")
        sorts = dict.fromkeys(atoms(sig), sig)
    names = sorted(sorts)
    ids = {x: i for i, x in enumerate(names)}
    types = [sorts[x] for x in names]
    facts = []
    target = None
    links = rows("links")

    def edges(edges):
        return [{"Link": [ids[x], ids[y]]} for x, y in edges]

    if name in ("matching", "saturation"):
        facts.extend({k.upper(): ids[x]} for k in ("p", "q") for x, in rows(k))
    if name == "saturation":
        target = ids[one("k")]
    if name in ("congruence", "history", "saturation"):
        for op in ("fg" if name == "congruence" else "f"):
            facts.extend({"App": [op, [ids[x]], ids[y]]} for x, y in rows(op))
    if name == "terms":
        left, right = dict(rows("first")), dict(rows("second"))
        facts.extend({"App": ["App", [ids[left[x]], ids[right[x]]], ids[x]]} for x in atoms("App"))
    if name == "history":
        def cut(old, x):
            return [t for t in old if set(t) != {x, "C$0"}]
        first = cut(links, "B$0")
        second = cut(first, "D$0")
        out = {}
        for i, snapshot in enumerate((links, first, second, first)):
            state, = lab.run(types, [facts + edges(snapshot)])["snapshots"]
            out[f"snapshot{i}"] = {(x, y) for x, y in pairs(names, state["roots"])
                                   if sorts[x] == "Image"}
        return out
    batches = [facts + edges(links)]
    if name in ("forest", "matching"):
        batches.append(edges([(one("a"), one("b"))]))
    out = lab.run(types, batches, target, first=name == "terms")
    if name == "terms":
        return {"firstRound": pairs(names, out["first"])}
    if name == "matching":
        return {key: {(names[x],) for x in state["hits"]}
                for key, state in zip(("priorHits", "finalHits"), out["snapshots"], strict=True)}
    return {"partitionOut": pairs(names, out["snapshots"][-1]["roots"])}


def replay(lab, work):
    report = json.loads((work / "summary.json").read_text())
    for key, path in [("runner", Path(alloy.__file__)), ("evaluator", Path(__file__).with_name("symbolic.py"))]:
        require(report[key] == alloy.digest(path), f"stale {key}")

    def compare(name, label, case):
        alloy.compare(name, label, case)
        actual = observe(lab, name, alloy.inputs(name, case))
        expected = {field: alloy.tuples(case, field) for field in alloy.OUTPUTS[name]}
        require(actual == expected, (name, label, actual, expected))

    total = 0
    for name in alloy.OUTPUTS:
        path = work / f"{name}.als"
        model = report["models"][name]
        require(path.read_text() == alloy.instrument(name) and alloy.digest(path) == model["sha256"], name)
        cases = alloy.evidence(work / name)
        require(cases and sorted(cases) == model["compared"], name)
        for label, case in cases.items():
            compare(name, label, case)
        total += len(cases)
    path = work / "two.als"
    require(path.read_text() == alloy.instrument("saturation") + alloy.SMALL
            and alloy.digest(path) == report["two_terms_sha256"], "stale two-term model")
    missing = alloy.small_keys()
    count = len(missing)
    for xml in sorted((work / "small").glob("Small-solution-*.xml")):
        case = alloy.read_case(xml)
        missing.remove(alloy.small_key(case))
        compare("saturation", xml.name, case)
    require(not missing, missing)
    print(f"Alloy {report['alloy']} matched {total} selected and {count} exhaustive inputs")


def histories(lab):
    rng = random.Random(20261225)
    sorts = ["T"] * 8

    def term():
        return rng.randrange(len(sorts))

    for _ in range(100):
        events = [{"App": [op, [term() for _ in op], term()]} for op in ("f", "f", "gg", "gg")]
        events += [{"Link": [term(), term()]} for _ in range(3)]
        events += [{"P": term()}, {"Q": term()}, {"Q": term()}]
        events += [{"Min": [term(), v]} for v in (9, 3, 1)]
        rng.shuffle(events)
        target = term()
        # Every prefix has the same input in each run, but different scheduling.
        lab.run(sorts, [[e] for e in events], target, 4)
        for end in range(1, len(events) + 1):
            reverse = [{"Link": e["Link"][::-1]} if "Link" in e else e
                       for e in reversed(events[:end])]
            lab.run(sorts, [reverse], target, 4)
    print("100 histories matched in both orders at all 13 prefixes")


def controls(lab):
    events = [{"App": ["f", [0], 2]}, {"App": ["f", [1], 3]}, {"Link": [0, 1]}]
    state, = lab.run(["T"] * 4, [events])["snapshots"]
    for proof in (state["proof"][::-1], [[0, 1, {"Input": 0}], *state["proof"][1:]],
                  state["proof"][:-1]):
        try:
            check_proof(events, None, None, state["roots"], proof)
        except ValueError:
            continue
        raise ValueError("accepted premature, fabricated or incomplete proof")
    # Equality alone enables a join, whose head enables congruence.
    facts = [{"P": 0}, {"Q": 1}, {"App": ["f", [0], 3]}, {"App": ["f", [2], 4]}]
    before, after = lab.run(["T"] * 5, [facts, [{"Link": [0, 1]}]], 2)["snapshots"]
    require(not before["hits"] and after["hits"] == [0, 1, 2]
            and after["roots"][3] == after["roots"][4], after)
    print("3 invalid proofs rejected and equality-only cascade matched")


def full_rebuild(n, apps):
    """Hash every application at the start of each round after linking 0 and 1."""
    roots = list(range(n))
    roots[1] = 0
    visits = 0
    while True:
        table = {}
        pending = []
        for op, args, out in apps:
            visits += 1
            key = op, tuple(roots[x] for x in args)
            other = table.setdefault(key, out)
            if roots[out] != roots[other]:
                pending.append((out, other))
        if not pending:
            return roots, visits
        for x, y in pending:
            roots = [roots[x] if r == roots[y] else r for r in roots]


def visits(lab):
    # Two parallel chains. A single new link collapses one pair per round.
    for depth, unrelated in ((2, 0), (2, 100), (8, 256)):
        offset = 2 * (depth + 1)
        sorts = ["T"] * (offset + unrelated)
        apps = [("f", (x,), x + 2) for x in range(2 * depth)]
        apps += [("g", (x,), x) for x in range(offset, len(sorts))]
        facts = [{"App": [op, list(args), out]} for op, args, out in apps]
        before, after = lab.run(sorts, [facts, [{"Link": [0, 1]}]])["snapshots"]
        # Count one visit per application for a full hash-table rebuild on
        # each synchronous pass, including the final stability check.
        roots, full = full_rebuild(len(sorts), apps)
        names = range(len(sorts))
        require(pairs(names, roots) == pairs(names, after["roots"]), roots)
        dirty = after["counts"]["revisited"]
        require(before["counts"]["indexed"] == len(apps) and before["counts"]["revisited"] == 0
                and dirty == depth and full == len(apps) * (depth + 1), (before, after))
        print(f"depth {depth}, unrelated {unrelated}, indexed {len(apps)}, "
              f"revisited {dirty}, full-pass baseline {full}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("work", type=Path)
    args = parser.parse_args()
    crate = Path(__file__).with_name("symbolic-rs")
    target = alloy.ROOT / "target/symbolic-rs"
    subprocess.run(["cargo", "build", "--locked", "-j2", "--manifest-path", crate / "Cargo.toml",
                    "--target-dir", target], check=True)
    with subprocess.Popen([target / "debug/symbolic-lab"], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, text=True) as proc:
        lab = Lab(proc)
        replay(lab, args.work)
        histories(lab)
        controls(lab)
        visits(lab)
        proc.stdin.close()
        require(proc.wait(timeout=10) == 0, "Rust runner failed")
        print(lab.checked, "fixed points and proof logs checked")


if __name__ == "__main__":
    main()
