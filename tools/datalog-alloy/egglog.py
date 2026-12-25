"""Run the bounded egglog experiments sequentially under the conformance suite's limits."""
import argparse
import hashlib
import json
from pathlib import Path
import platform
import re
import subprocess
import sys
import tempfile
import time
import xml.etree.ElementTree as ET

sys.dont_write_bytecode = True
from transactions import HERE, ROOT, limited, verify

MODELS = HERE / "egglog"


def relative(path):
    return str(path.relative_to(ROOT))


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def evidence(directory):
    """Keep explicit tuples, including owner and empty fields, in portable witnesses."""
    cases = {}
    for path in sorted(directory.glob("*-solution-0.xml")):
        root = ET.parse(path)
        instance = root.find("instance")
        if instance is None or len(root.findall("instance")) != 1:
            raise ValueError(f"expected one static instance in {path}")
        fields = {}
        for field in instance.findall("field"):
            name = field.attrib["label"]
            if name in fields:
                raise ValueError(f"ambiguous field {name}")
            fields[name] = sorted([[a.attrib["label"] for a in t.findall("atom")]
                                   for t in field.findall("tuple")])
        cases[path.name.removesuffix("-solution-0.xml")] = {
            "fields": fields,
            "atoms": {s.attrib["label"]: sorted(a.attrib["label"] for a in s.findall("atom"))
                      for s in instance.findall("sig") if s.get("builtin") != "yes"},
        }
    return cases


def main():
    limited()
    paths = {p.stem: p for p in sorted(MODELS.glob("*.als"))}
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("models", nargs="*", help="optional model stems")
    args = parser.parse_args()
    names = args.models or list(paths)
    if not names or len(set(names)) != len(names) or set(names) - paths.keys():
        parser.error(f"choose distinct models from {list(paths)}")
    target = ROOT / "target"
    target.mkdir(exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix="egglog-alloy-", dir=target))
    print(relative(work), flush=True)
    results = {"solver": "sat4j", "alloy": subprocess.check_output(
        ["alloy", "version"], text=True, timeout=15).strip(),
        "revision": subprocess.check_output(
        ["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip(),
        "python": platform.python_version(), "sources": {
            relative(p): digest(p) for p in [Path(__file__).resolve(), HERE / "check.py",
                                             HERE / "transactions.py"]}, "models": {}}
    for name in names:
        path = paths[name]
        source = path.read_text()
        commands = re.findall(r"^(?:run|check) .*? expect [01]$", source, re.M | re.S)
        start = time.monotonic()
        verify(path, work / name)
        witnesses = evidence(work / name)
        if digest(path) != hashlib.sha256(source.encode()).hexdigest():
            raise RuntimeError(f"{name} changed while solving")
        results["models"][name] = {
            "sha256": digest(path), "elapsed_seconds": round(time.monotonic() - start, 3),
            "commands": [{"command": c, "status": "SAT" if c.split()[1] in witnesses else "UNSAT"}
                         for c in commands], "witnesses": witnesses,
        }
    (work / "results.json").write_text(json.dumps(results, indent=2) + "\n")
    print(f"verified {len(names)} models in {relative(work)}")


if __name__ == "__main__":
    main()
