"""Bounded Alloy transaction conformance for mentat_datalog. See docs/plans."""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
from itertools import permutations, product
import json
import os
import re
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import xml.etree.ElementTree as ET

sys.dont_write_bytecode = True
from check import HERE, ROOT, verify


def limited():
    """Run the entire campaign under one CPU and memory budget, including children."""
    if not os.environ.get("MENTAT_ALLOY_SCOPE"):
        os.environ["MENTAT_ALLOY_SCOPE"] = "1"
        args = ["systemd-run", "--user", "--scope", "--slice=mentat-alloy.slice",
                "-p", "CPUQuota=200%", "-p", "MemoryMax=4G", "-p", "MemorySwapMax=0",
                "nice", "-n", "10", sys.executable, *sys.argv]
        os.execvp(args[0], args)
    path = Path("/proc/self/cgroup").read_text().strip().split("::")[-1]
    group = Path("/sys/fs/cgroup") / path.lstrip("/")
    quota, period = (group / "cpu.max").read_text().split()
    if (group.parent.name != "mentat-alloy.slice" or int(quota) > 2 * int(period)
            or int((group / "memory.max").read_text()) > 4 * 1024**3
            or int((group / "memory.swap.max").read_text()) != 0):
        raise RuntimeError("missing Alloy resource limits")
    os.environ["JAVA_TOOL_OPTIONS"] = "-XX:ActiveProcessorCount=2 -Xmx2g"
    os.environ["CARGO_BUILD_JOBS"] = "2"


def xml_rows(path, nodes):
    instance = ET.parse(path).find("instance")
    atoms = {f"{chr(65+i)}$0": i for i in range(nodes)}

    def field(name, width=2):
        col = instance.find(f"field[@label='{name}']")
        if col is None:
            raise ValueError(f"missing {name} in {path}")
        rows = []
        for row in col.findall("tuple"):
            owner, *values = [a.attrib["label"] for a in row]
            if owner != "Case$0" or len(values) != width:
                raise ValueError(f"bad {name} tuple in {path}")
            rows.append([atoms[v] for v in values])
        return sorted(rows)
    return field


def universe(n):
    # All subsets of forward edges in all topological orders, independently of Alloy.
    graphs = set()
    for order in permutations(range(n)):
        pairs = [(a, b) for i, a in enumerate(order) for b in order[i+1:]]
        for mask in range(1 << len(pairs)):
            graphs.add(tuple(sorted(p for i, p in enumerate(pairs) if mask >> i & 1)))
    return set(product(graphs, range(n), range(n)))


def facts(rel, rows):
    return " ".join(f"{rel}({','.join(map(str, row))})." for row in rows)


def cycles(work, n):
    model = work / "transactions.als"
    source = (HERE / model.name).read_text()
    if n == 2:
        source = source.replace("A, B, C", "A, B").replace("for 3", "for 2")
        source = re.sub(r"(?m)^(run LongReturn .* expect )1$", r"\g<1>0", source)
    model.write_text(source)
    verify(model, work / "checks")
    out = work / "models"
    subprocess.run(["alloy", "exec", "-q", "-c", "Cases", "-r", "0", "-s", "sat4j",
                    "-t", "xml", "-o", out, model], check=True, timeout=120)
    missing = universe(n)
    counts = Counter()
    cases = []
    for path in out.glob("Cases-solution-*.xml"):
        field = xml_rows(path, n)
        old = field("beforeEdges")
        [[a]], [[b]] = field("src", 1), field("dst", 1)
        key = (tuple(map(tuple, old)), a, b)
        missing.remove(key)  # also rejects duplicates and unknown input keys
        delete = [a, b] in old
        accepted = bool(field("accepted", 1))
        counts["delete" if delete else "insert" if accepted else "reject"] += 1
        if delete and not accepted:
            raise ValueError("refused a DAG deletion")
        for name, rule in (("builtin", ""), ("linear", "edge"), ("nonlinear", "path")):
            rel = "path" if rule else "edge+"
            program = ".rel edge(a: int,b: int) "
            if rule:
                program += f"path(X,Y) :- edge(X,Y). path(X,Z) :- path(X,Y), {rule}(Y,Z). "
            program += f":- {rel}(X,X)."
            case = dict(name=name, program=program, seed=facts("edge", old),
                        edit=("delete " if delete else "") + facts("edge", [[a, b]]),
                        queries=f"?- edge(X,Y). ?- {rel}(X,Y).",
                        accepted=accepted, candidate=[field("candidate"), field("candidatePath")],
                        visible=[field("visible"), field("visiblePath")],
                        fresh=facts("edge", field("visible")), witness=str(path.relative_to(work)))
            if old == [[0, 1], [1, 2]] and (a, b) == (2, 0):
                case.update(probe="delete edge(1,2).", follow=[[[0, 1]], [[0, 1]]])
            cases.append(case)
    expected = {2: (2, 2, 8), 3: (48, 48, 129)}[n]
    if missing or tuple(counts[k] for k in ("insert", "delete", "reject")) != expected:
        raise ValueError(f"coverage failure: {len(missing)} missing, {counts}")
    print(f"{n} nodes: {counts}, {len(cases)} program/input combinations", flush=True)
    return sorted(cases, key=lambda c: (c["name"], c["seed"], c["edit"]))


def request(i, mode, c):
    seed = c["fresh"] if mode == "fresh" else c["seed"]
    fields = ["transaction", str(i), mode, c["program"], seed,
              "" if mode == "fresh" else c["edit"], c["queries"], c.get("probe", "")]
    if mode != "fresh" and "limit" in c:
        fields.append(str(c["limit"]))
    return "\t".join(fields)


MODES = ("normal", "diagnostic", "fresh")


def compare(c, mode, result):
    want = {"visible": c["visible"]}
    if mode != "fresh":
        before, after = result["before"], result["after"]
        want.update(accepted=c["accepted"], prefix=True)
        if result["accepted"] != c["accepted"]:
            return "accepted"
        if len(after) != len(before) + int(c["accepted"]) or after != sorted(set(after)):
            return "log"
        if "follow" in c:
            want["follow"] = c["follow"]
    if mode == "normal" and "expected_checks" in c:
        want["checks"] = c["expected_checks"]
    if mode == "diagnostic":
        want.update(candidate=c["candidate"], broken=not c["accepted"])
    for key, rows in want.items():
        # Compare sorted lists directly. A duplicate is a failure.
        if result[key] != rows:
            return key
    return None


def batch(binary, lines):
    proc = subprocess.run([binary], input="\n".join(lines) + "\n", text=True,
                          capture_output=True, timeout=600)
    replies = proc.stdout.splitlines()
    if proc.returncode or len(replies) != len(lines):
        raise RuntimeError(f"after {len(replies)} of {len(lines)} requests: {proc.stderr}")
    for line, reply in zip(lines, replies, strict=True):
        row = json.loads(reply)
        if row["id"] != int(line.split("\t")[1]):
            raise ValueError("wrong replay id")
        yield row


def digest(path):
    return sha256(path.read_bytes()).hexdigest()


def inputs(binary):
    crate = ROOT / "crates/datalog"
    deps = binary.with_suffix(".d").read_text().split()
    paths = [ROOT / "Cargo.lock", ROOT / "Cargo.toml", crate / "Cargo.toml",
             *(Path(d) for d in deps if d.endswith(".rs") and d.startswith(str(ROOT / "crates") + "/")),
             HERE / "programs.py", HERE / "programs.als.in",
             HERE / "transaction_mutant.py", HERE / "check.py", HERE / "transactions.py",
             HERE / "transactions.als"]
    return {str(p.relative_to(ROOT)): digest(p) for p in paths}


def build():
    target = ROOT / "target"
    subprocess.run(["cargo", "build", "--locked", "-q", "-p", "mentat_datalog",
                    "--example", "alloy_replay", "--target-dir", target], cwd=ROOT, check=True)
    binary = target / "debug/examples/alloy_replay"
    deps = binary.with_suffix(".d").read_text()
    for name in ("src/guard.rs", "examples/alloy_replay.rs", "examples/alloy_replay/transactions.rs"):
        if str(ROOT / "crates/datalog" / name) not in deps:
            raise RuntimeError(f"wrong checkout or stale Cargo dependencies: {name}")
    return binary


def save(path, obj):
    path.write_text(json.dumps(obj, indent=2) + "\n")


def minimize(failures):
    """Smallest reproducer in the verified corpus for the first symptom and check path."""
    def signature(f):
        c = f["case"]
        family = c["name"].split("/")[0] if "/" in c["name"] else "cycle"
        return family, f["mode"], f["reason"], c["accepted"], f["observed"].get("checks")

    def size(f):
        c = f["case"]
        return (c["edit"].count("."), c["seed"].count("."), len(c["program"]),
                len(c["seed"] + c["edit"]))

    first = signature(failures[0])
    return min((f for f in failures if signature(f) == first), key=size)


def run(work, cases, binary):
    if not cases:
        raise ValueError("no cases")

    lines = [request(i, MODES[i % 3], cases[i // 3]) for i in range(len(cases)*3)]
    (work / "requests.tsv").write_text("\n".join(lines) + "\n")
    with ThreadPoolExecutor(max_workers=2) as pool:
        parts = list(pool.map(lambda i: list(batch(binary, lines[i::2])), range(2)))
    answers = [parts[i % 2][i // 2] for i in range(len(lines))]
    (work / "answers.jsonl").write_text("".join(json.dumps(r) + "\n" for r in answers))
    counts = Counter()
    failures = []
    for i, row in enumerate(answers):
        case, mode = cases[i // 3], MODES[i % 3]
        if mode == "normal":
            counts[case["name"], tuple(row["checks"])] += 1
        reason = compare(case, mode, row)
        if reason:
            failures.append(dict(case=case, mode=mode, reason=reason, observed=row))
    if len(cases) > 1 and any(c["name"] == "builtin" for c in cases):
        if not counts["builtin", (0, 1, 0)] or not counts["builtin", (1, 0, 0)]:
            raise ValueError("builtin path did not exercise both short and skipped checks")
    summary = dict(cases=len(cases), requests=len(lines), mismatches=len(failures),
                   check_paths={f"{k} {v}": n for (k, v), n in counts.items()})
    if failures:
        save(work / "failure.json", minimize(failures))
        save(work / "failures.json", failures)
        raise ValueError(f"{len(failures)} mismatches, see {work}/failure.json")
    # An engine and a fresh database could both lose a row. Prove that
    # the independent comparison notices this using a real nonempty reply.
    for c, row in zip(cases, answers[2::3], strict=True):
        if any(row["visible"]):
            corrupted = [r.copy() for r in row["visible"]]
            next(r for r in corrupted if r).pop()
            if compare(c, "fresh", dict(visible=corrupted)) != "visible":
                raise ValueError("missing row went undetected")
            save(work / "missing-row.json", dict(case=c, observed=corrupted))
            summary["missing_tuple_detected"] = True
            break
    return summary


def main():
    p = argparse.ArgumentParser(description=__doc__)
    suite = p.add_mutually_exclusive_group()
    suite.add_argument("--nodes", type=int, choices=(2, 3), default=3)
    suite.add_argument("--replay", type=Path, help="replay a trusted local failure report")
    suite.add_argument("--programs", action="store_true", help="generate M2 program variants")
    p.add_argument("--mutant", action="store_true", help="also compile an isolated cycle or full-check fault")
    args = p.parse_args()
    if args.mutant and args.replay:
        p.error("--mutant requires a complete suite")
    limited()
    start = time.monotonic()
    target = ROOT / "target/datalog-alloy"
    target.mkdir(exist_ok=True, parents=True)
    work = Path(tempfile.mkdtemp(dir=target))
    print("Artifacts:", work.relative_to(ROOT), flush=True)
    binary = build()
    original = inputs(binary)
    identity = digest(binary)
    save(work / "inputs.json", dict(files=original, binary=identity, command=sys.argv,
          revision=subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip(),
          python=sys.version, solver="sat4j", rustc=subprocess.check_output(["rustc", "-V"], text=True).strip(),
          atoms=dict(enumerate("ABCD" if args.programs or args.replay else "ABC"[:args.nodes]))))
    if args.replay:
        cases = [json.loads(args.replay.read_text())["case"]]
    elif args.programs:
        from programs import witnesses
        cases = witnesses(work, xml_rows, facts)
    else:
        cases = cycles(work, args.nodes)
    save(work / "cases.json", cases)
    try:
        summary = run(work, cases, binary)
        if args.mutant:
            from transaction_mutant import control
            summary["mutant_mismatches"] = control(work, cases, binary, fallback=args.programs)
    except Exception as error:
        save(work / "summary.json", {"status": "failed", "error": str(error),
                                     "cases": len(cases), "replay": f"python3 tools/datalog-alloy/transactions.py --replay {work.relative_to(ROOT)}/failure.json"})
        raise
    if original != inputs(binary) or identity != digest(binary):
        raise RuntimeError("inputs changed during replay")
    summary["seconds"] = round(time.monotonic() - start, 2)
    save(work / "summary.json", summary)
    print({k: v for k, v in summary.items() if k != "check_paths"})


if __name__ == "__main__":
    main()
