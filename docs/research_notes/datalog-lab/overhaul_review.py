"""Focused regression probes. Run after building the dl and smt examples."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[3]
BIN = ROOT / "target/debug/examples"
Z3 = os.environ.get("Z3") or shutil.which("z3")
UNIQUE = """
.rel t(id: int, id_2: int, email: text, pay: int) key id, id_2 unique email
t(1,10,a,5). t(2,20,a,7).
t[email: a].pay := 9.
?- t(X,Y,Z,W).
"""
CHECKED = """
.rel person(id: int) key id
.rel dist(a: person, n: int) key a merge min(n) checked
.rel raw(x: int)
raw(99).
dist(X, 1) :- raw(X).
?- dist(P,N).
"""
TOP = """
.rel score(p: text, n: int)
score(a,10). score(a,9). score(b,8).
"""
MERGE = """
.rel src(x: int, n: int)
.rel best(x: int, n: int) key x merge min(n)
best(X,N) :- src(X,N).
witness(X) :- src(X,10), src(X,5), not best(X,10).
src(1,10). src(1,5).
?- witness(X).
"""


def run(path, text, solver=None):
    path.write_text(text)
    cmd = [BIN / "dl", ":memory:", path] if solver is None else [BIN / "smt", path]
    env = dict(os.environ, Z3=str(solver))
    env.pop("SCRIPTS", None)
    return subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=30)


def main():
    if not Z3:
        raise SystemExit("Set Z3 to the solver executable to run all probes")
    failures = []
    with tempfile.TemporaryDirectory(dir=ROOT / "target") as tmp:
        path = Path(tmp) / "probe.dl"

        def check(label, result, ok):
            print("PASS" if ok else "FAIL", label)
            if not ok:
                print(result.stdout.strip(), result.stderr.strip())
                failures.append(label)

        for label, text in [("composite unique", UNIQUE),
                            ("renamed control", UNIQUE.replace("id_2", "other")),
                            ("explicit checked", CHECKED),
                            ("manual denial", CHECKED.replace(" checked", " unchecked") + ":- dist(P,_), not person(P).")]:
            r = run(path, text)
            violation = "constraint violated" in r.stderr
            unsupported = text == CHECKED and "checked" in r.stderr and "merge" in r.stderr
            check(label, r, r.returncode != 0 and (violation or unsupported))

        for label, text in [
            ("hidden score", "?- score(P,_N) top 2 by _N."),
            ("stored ranking", "best(P) :- score(P,_N) top 2 by _N. .store best ?- best(P)."),
            ("explicit peak", "peak(P,max(N)) :- score(P,N). ?- peak(P,_N) top 2 by _N."),
        ]:
            r = run(path, TOP + text)
            rows = {line for line in r.stdout.splitlines() if line.startswith("P = ")}
            check(label, r, r.returncode == 0 and rows == {"P = a", "P = b"})

        r = run(path, MERGE)
        check("concrete witness", r, r.returncode == 0 and "X = 1" in r.stdout)
        r = run(path, MERGE, Z3)
        check("SMT agrees", r, r.returncode == 0 and "rule 1 of witness" not in r.stdout)
        stub = Path(tmp) / "silent"
        stub.write_text("#!/bin/sh\ncat >/dev/null\n")
        stub.chmod(0o700)
        r = run(path, ".rel p(x: int)\npossible(X) :- p(X).", stub)
        check("missing solver answers", r, r.returncode != 0 and "can never" not in r.stdout)
    if failures:
        raise SystemExit(f"{len(failures)} failed probes")


if __name__ == "__main__":
    main()
