"""Compare materialized closure, rebuilds and bound queries with Alloy."""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from itertools import product
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time

sys.dont_write_bytecode = True
from transactions import (HERE, ROOT, batch, build, digest, inputs, limited, save,
                          verify, xml_rows)

MODEL = HERE / "recursion.als"
SCENARIOS = ("Bridge", "Diamond", "LoseSupport", "Join", "Repeat", "CloseCycle",
             "OpenCycle", "LocalSupport", "DeltaOnly")
STORAGE = ("stored", "wrapper", "fresh")
RULES = ("linear", "nonlinear")


def small_domain():
    pairs = list(product(range(2), repeat=2))
    keys = set()
    for mask in range(16):
        old = tuple(p for i, p in enumerate(pairs) if mask >> i & 1)
        for pair in pairs:
            keys.add((old, pair, "add"))
            if pair in old:
                keys.add((old, pair, "delete"))
    return keys


def witness(path, nodes, name):
    field = xml_rows(path, nodes)
    [[a]], [[b]] = field("src", 1), field("dst", 1)
    old, new = field("oldEdge"), field("edge")
    op = "delete" if field("remove", 1) else "add"
    expected = old.copy()
    if op == "delete":
        expected.remove([a, b])
    elif [a, b] not in old:
        expected.append([a, b])
    if sorted(expected) != new:
        raise ValueError(f"wrong edit in {path}")
    return dict(scenario=name, nodes=nodes, pair=[a, b], op=op, old=old, edge=new,
                initial=field("oldPath"), path=field("path"), witness=path.name)


def generate(work):
    model = work / MODEL.name
    model.write_bytes(MODEL.read_bytes())
    checks = work / "checks"
    verify(model, checks)
    out = work / "models"
    subprocess.run(["alloy", "exec", "-q", "-c", "Small", "-r", "0", "-s", "sat4j",
                    "-t", "xml", "-o", out, model], check=True, timeout=120)
    missing = small_domain()
    cases = []
    for path in out.glob("Small-solution-*.xml"):
        c = witness(path, 2, "Small")
        key = (tuple(map(tuple, c["old"])), tuple(c["pair"]), c["op"])
        missing.remove(key)
        cases.append(c)
    if missing:
        raise ValueError(f"{len(missing)} missing labelled edits")
    cases.sort(key=lambda c: (c["old"], c["pair"], c["op"]))
    for name in SCENARIOS:
        cases.append(witness(checks / f"{name}-solution-0.xml", 4, name))
    return cases


def request(i, c):
    args = [c["rule"], c["mode"], c["op"], c["nodes"], *c["pair"]]
    args.extend(n for pair in c["old"] for n in pair)
    return f"recursion\t{i}\t" + " ".join(map(str, args))


def expected(c):
    # Project Alloy's closure for every named value. Keep empty projections.
    rows = [c["edge"], c["path"]]
    for n in range(c["nodes"]):
        rows.append([[b] for a, b in c["path"] if a == n])
        rows.append([[a] for a, b in c["path"] if b == n])
    return rows


def strategy(c):
    if c["mode"] == "fresh" or c["old"] == c["edge"]:
        return [0, 0]
    return [1, 0] if c["mode"] == "stored" else [0, 1]


def compare(c, result):
    if result["initial"] != ([] if c["mode"] == "fresh" else c["initial"]):
        return "initial"
    want = expected(c)
    for mode in ("on", "off"):
        if result[mode] != want:
            return f"rows/{mode}"
    if result["counts"] != strategy(c):
        return "maintenance"
    return None


def run(work, binary, cases):
    if not cases:
        raise ValueError("empty replay")
    lines = [request(i, c) for i, c in enumerate(cases)]
    (work / "requests.tsv").write_text("\n".join(lines) + "\n")
    with ThreadPoolExecutor(max_workers=2) as pool:
        parts = list(pool.map(lambda i: list(batch(binary, lines[i::2])), range(min(2, len(lines)))))
    answers = [parts[i % 2][i // 2] for i in range(len(lines))]
    (work / "answers.jsonl").write_text("".join(json.dumps(r) + "\n" for r in answers))
    failures, counts, plans = [], Counter(), Counter()
    for c, row in zip(cases, answers, strict=True):
        reason = compare(c, row)
        if reason:
            failures.append(dict(case=c, reason=reason, observed=row))
        op = "repeat" if c["old"] == c["edge"] else c["op"]
        counts[f'{c["rule"]}/{c["mode"]}/{op} {row["counts"]}'] += 1
        if c["mode"] == "fresh":
            for side, changed in zip(("source", "destination"), row["plans"], strict=True):
                plans[f'{c["rule"]}/{side}'] += int(changed)
    if failures:
        save(work / "failures.json", failures)
        save(work / "failure.json", min(failures, key=lambda f: len(f["case"]["old"])))
    return dict(requests=len(lines), failures=len(failures), maintenance=counts, changed_plans=plans)


def omit_rederivation(src):
    follow = src / "follow.rs"
    text = follow.read_text()
    target = "let back = if lost > 0 { &go.back[..] } else { &[] };"
    if text.count(target) != 1:
        raise ValueError("expected one rederivation step")
    follow.write_text(text.replace(target, "let back = &go.back[..0];"))


def control(work, cases):
    from transaction_mutant import compile_mutant

    # A -> B -> D and A -> C -> D. Deleting B -> D should preserve A -> D.
    selected = [c for c in cases if c["scenario"] == "Diamond" and c["mode"] == "stored"]
    if {c["rule"] for c in selected} != set(RULES):
        raise ValueError("missing diamond control")
    with tempfile.TemporaryDirectory(dir=work) as tmp:
        binary = compile_mutant(Path(tmp), omit_rederivation)
        failures = []
        lines = [request(i, c) for i, c in enumerate(selected)]
        for c, row in zip(selected, batch(binary, lines), strict=True):
            reason = compare(c, row)
            if (reason != "rows/on" or row["counts"] != [1, 0] or [0, 3] not in c["path"]
                    or any(row[m][0] != c["edge"] or [0, 3] in row[m][1] for m in ("on", "off"))):
                raise ValueError(f"expected loss of A -> D during incremental repair: {row}")
            failures.append(dict(case=c, reason=reason, observed=row))
    save(work / "mutant.json", failures[0])
    save(work / "mutant-failures.json", failures)
    return len(failures)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    suite = parser.add_mutually_exclusive_group()
    suite.add_argument("--replay", type=Path, help="replay one saved failure.json")
    suite.add_argument("--mutant", action="store_true", help="check an isolated omission of rederivation")
    args = parser.parse_args()
    limited()
    start = time.monotonic()
    target = ROOT / "target/datalog-alloy"
    target.mkdir(parents=True, exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix="recursion-", dir=target))
    print("Artifacts:", work.relative_to(ROOT), flush=True)
    binary = build()
    if str(ROOT / "crates/datalog/examples/alloy_replay/recursion.rs") not in binary.with_suffix(".d").read_text():
        raise RuntimeError("stale recursion adapter")

    def fingerprint():
        return dict(files=inputs(binary), model=digest(MODEL), runner=digest(Path(__file__)),
                    binary=digest(binary))
    original = fingerprint()
    save(work / "inputs.json", dict(**original, command=sys.argv, solver="sat4j",
        revision=subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()))
    if args.replay:
        cases = [json.loads(args.replay.read_text())["case"]]
    else:
        cases = [dict(c, rule=rule, mode=mode)
                 for c in generate(work) for rule, mode in product(RULES, STORAGE)]
    save(work / "cases.json", cases)
    summary = run(work, binary, cases)
    if args.mutant and not summary["failures"]:
        summary["mutant_failures"] = control(work, cases)
    if original != fingerprint():
        raise RuntimeError("inputs changed during replay")
    summary["seconds"] = round(time.monotonic() - start, 2)
    summary["missing_plans"] = [] if args.replay else [
        f"{rule}/{side}" for rule in RULES for side in ("source", "destination")
        if not summary["changed_plans"][f"{rule}/{side}"]]
    save(work / "summary.json", summary)
    print(summary)
    if summary["failures"]:
        raise SystemExit("see failure.json")
    if summary["missing_plans"]:
        raise SystemExit("no evidence of distinct bound query plans")


if __name__ == "__main__":
    main()
