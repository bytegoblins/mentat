"""Enumerate all schedules in histories.als and compare Rust lists before deduplication."""

from itertools import product
import json
from pathlib import Path
import subprocess
import tempfile
import xml.etree.ElementTree as ET

from check import limit

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
IDS = {"A": 0, "B": 1, "At2": 2, "At3": 3, "Survives": 4}
PARENTS = (0, 1, 0)


def fixture(path):
    instance = ET.parse(path).find("instance")

    def pairs(name):
        field = instance.find(f"field[@label='{name}']")
        if field is None:
            raise ValueError(f"{path}: missing {name}")
        for row in field.findall("tuple"):
            a, b = (atom.get("label").split("$")[0] for atom in row)
            yield a, IDS[b]

    owners, ends = dict(pairs("owner")), dict(pairs("ends"))
    case = tuple((owners[p], ends[p]) for p in "XYZ")
    expected = []
    for at in (1, 2, 3):
        rows = sorted(owner for _, owner in pairs(f"t{at}"))
        # Audit the spec and label conversion using a direct lifetime calculation.
        if rows != sorted({owner for owner, end in case if at < end}):
            raise ValueError(f"{path}: unexpected projection at T{at}")
        expected.append(rows)
        expected.extend([p] if p in rows else [] for p in PARENTS)
    return case, expected


def main():
    target = ROOT / "target"
    target.mkdir(exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix="histories-", dir=target))
    print("Artifacts:", work.relative_to(ROOT), flush=True)
    models = work / "models"
    subprocess.run(["alloy", "exec", "-q", "-c", "Cases", "-r", "0", "-t", "xml",
                    "-s", "sat4j", "-o", models, HERE / "histories.als"],
                   check=True, timeout=120)
    cases = {}
    for path in models.glob("Cases-solution-*.xml"):
        case, expected = fixture(path)
        if case in cases:
            raise ValueError(f"duplicate input: {case}")
        cases[case] = expected
    universe = {case for case in product(product((0, 1), (2, 3, 4)), repeat=3)
                if {2, 3} <= {end for _, end in case}}
    if cases.keys() != universe:
        raise ValueError(f"missing or extra histories: {universe ^ cases.keys()}")
    requests = ["snapshots " + " ".join(str(n) for pair in case for n in pair)
                for case in sorted(cases)]
    data = "".join(line + "\n" for line in requests)
    (work / "requests.txt").write_text(data)
    with (work / "answers.jsonl").open("w") as answers:
        subprocess.run(["cargo", "run", "--locked", "-q", "-p", "mentat_datalog",
                        "--example", "alloy_replay"], cwd=ROOT, input=data, text=True,
                       stdout=answers, check=True, timeout=300)
    lines = (work / "answers.jsonl").read_text().splitlines()
    failures = []
    for case, request, line in zip(sorted(cases), requests, lines, strict=True):
        actual = json.loads(line)
        if actual != cases[case]:
            failures.append(dict(request=request, expected=cases[case], actual=actual))
    (work / "failures.json").write_text(json.dumps(failures, indent=2) + "\n")
    print(f"{len(cases)} histories, {3 * len(cases)} snapshots, {len(failures)} failing histories")
    if failures:
        raise SystemExit(f"First mismatch: {failures[0]}")


if __name__ == "__main__":
    limit()
    main()
