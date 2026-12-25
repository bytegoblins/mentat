"""Run Alloy 6.2 checks and round-trip selected witnesses through mentat_datalog."""

import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]


def limit():
    """Go on in tools/limit.sh, or Alloy takes every CPU."""
    if "LIMITED" not in os.environ and "CI" not in os.environ:
        script = ROOT / "tools" / "limit.sh"
        os.execv(script, [script, sys.executable, *sys.argv])


def verify(model, out):
    # Check actual solver statuses. An empty directory or an omitted command
    # must never count as a successful UNSAT check.
    expected = {}
    for line in model.read_text().splitlines():
        if line.startswith(("check ", "run ")):
            name = line.split()[1]
            if name in expected:
                raise ValueError(f"duplicate command {name}")
            expected[name] = None
        if match := re.search(r" expect ([01])$", line):
            expected[name] = "SAT" if match[1] == "1" else "UNSAT"
    if not expected or None in expected.values():
        raise ValueError(f"missing expectations in {model}")
    proc = subprocess.run(
        ["alloy", "exec", "-c", "*", "-t", "xml", "-s", "sat4j", "-o", out, model],
        capture_output=True, text=True, timeout=120,
    )
    log = proc.stdout + proc.stderr
    actual = dict(re.findall(r"\b(?:run|check)\s+(\w+)[^\n]*?\b(UNSAT|SAT)\b", log))
    if proc.returncode or actual != expected:
        raise RuntimeError(f"{model}: expected {expected}, got {actual}\n{log}")
    for name, status in actual.items():
        if (out / f"{name}-solution-0.xml").exists() != (status == "SAT"):
            raise RuntimeError(f"missing or unexpected witness for {name}")
    print(model.name, " ".join(f"{k}={v}" for k, v in actual.items()), flush=True)


def field(path, name):
    instance = ET.parse(path).find("instance")
    column = instance.find(f"field[@label='{name}']")
    if column is None:
        raise ValueError(f"missing field {name} in {path}")
    return [tuple(int(a.get("label").split("$")[1]) for a in row) for row in column.findall("tuple")]


def relation(rows, width):
    if len(rows) != len(set(map(tuple, rows))):
        raise ValueError(f"duplicate results: {rows}")
    terms = []
    for row in rows:
        if len(row) != width or any(type(n) is not int or not 0 <= n < 4 for n in row):
            raise ValueError(f"unexpected answer: {row}")
        terms.append("(" + " -> ".join(f"N{n}" for n in row) + ")")
    return "(" + " + ".join(terms or [" -> ".join(["none"] * width)]) + ")"


def graph_case(name, op, src, dst, edges):
    if src not in range(4) or dst not in range(4):
        raise ValueError("expected endpoints in 0..3")
    args = [src, dst, *(n for edge in edges for n in edge)]
    e = relation(edges, 2)
    if op == "bound":
        return name, op, args, f"(^{e}).N{dst}", 1
    if op == "nonlinear":
        return name, op, args, f"^{e}", 2
    sign = {"insert": "+", "delete": "-"}[op]
    if ((src, dst) in edges) != (op == "delete"):
        raise ValueError("expected a graph-changing edit")
    return name, op, args, f"^({e} {sign} (N{src} -> N{dst}))", 2


def extra_graphs(path):
    for i, line in enumerate(path.read_text().splitlines(), 1):
        if line.strip() and not line.startswith("#"):
            op, a, b, *rest = line.split()
            values = list(map(int, rest))
            edges = list(zip(values[::2], values[1::2], strict=True))
            yield graph_case(f"Case{i}", op, int(a), int(b), edges)


def fixtures(work):
    # Each fixture pairs a concrete request with an independent Alloy expression.
    for name, op in [("InsertOnly", "insert"), ("KeepOnly", "delete"),
                     ("LocalSupport", "delete"), ("SkipZero", "bound"),
                     ("DeltaOnly", "nonlinear")]:
        path = work / "graph" / f"{name}-solution-0.xml"
        (_, src), = field(path, "src")
        (_, dst), = field(path, "dst")
        edges = field(path, "edge")
        yield graph_case(name, op, src, dst, edges)

    path = work / "history" / "Disjoint-solution-0.xml"
    gone = {pet for _, pet in field(path, "gone")}
    pets = field(path, "owner")
    args = [n for pet, owner in pets for n in (pet, owner, int(pet in gone))]
    # Pet and person ids are separate domains in Rust. Only project column 2 here.
    yield "Disjoint", "history", args, f"Node.{relation(pets, 2)}", 1


def replay(work, graphs):
    cases = list(fixtures(work))
    if graphs:
        cases.extend(extra_graphs(graphs))
    requests = "".join(f"{op} {' '.join(map(str, args))}\n" for _, op, args, _, _ in cases)
    (work / "requests.txt").write_text(requests)
    print(requests, end="", flush=True)
    proc = subprocess.run(
        ["cargo", "run", "--locked", "-q", "-p", "mentat_datalog", "--example", "alloy_replay"],
        cwd=ROOT, input=requests, text=True, stdout=subprocess.PIPE, check=True,
    )
    (work / "answers.jsonl").write_text(proc.stdout)
    # Singleton atoms pin both the concrete input and observed output. There
    # are no assumptions on a free graph that could make an implication vacuous.
    lines = ["abstract sig Node {}", "one sig N0, N1, N2, N3 extends Node {}",
             "run Domain { some Node } for 4 expect 1"]
    for (name, _, _, expr, width), line in zip(cases, proc.stdout.splitlines(), strict=True):
        rows = json.loads(line)
        observed = relation(rows, width)
        lines += [f"assert Replay{name} {{ {observed} = {expr} }}",
                  f"check Replay{name} for 4 expect 0"]
        if name == "InsertOnly":
            # Removing an observed tuple must fail even if both Rust modes agree.
            lines += [f"assert MissingTuple {{ {relation(rows[1:], width)} = {expr} }}",
                      "check MissingTuple for 4 expect 1"]
    model = work / "answers.als"
    model.write_text("\n".join(lines) + "\n")
    verify(model, work / "answers")


if __name__ == "__main__":
    limit()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--graphs", type=Path, help="extra concrete graph cases, one per line")
    args = parser.parse_args()
    target = ROOT / "target"
    target.mkdir(exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix="alloy-", dir=target))
    print("Artifacts:", work.relative_to(ROOT), flush=True)
    for model in ("graph", "history", "catalog", "windows", "trust", "constraints",
                  "constraint_record"):
        verify(HERE / f"{model}.als", work / model)
    replay(work, args.graphs)
