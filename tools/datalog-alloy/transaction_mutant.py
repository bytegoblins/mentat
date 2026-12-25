"""Exercise an isolated change to guard.rs without modifying the checkout."""
import json
from pathlib import Path
import shutil
import subprocess
import tempfile

from check import ROOT


def compile_mutant(work, mutate):
    # Reuse exactly Cargo's dependency artifacts. Only rebuild the changed
    # library and example, in a temporary directory outside the Cargo cache.
    data = subprocess.check_output(["cargo", "build", "--locked", "--message-format=json",
                                    "-p", "mentat_datalog", "--example", "alloy_replay",
                                    "--target-dir", ROOT / "target"], cwd=ROOT, text=True)
    libs = {}
    search = set()
    for entry in map(json.loads, data.splitlines()):
        for file in entry.get("filenames", []):
            if file.endswith((".rlib", ".so")):
                libs[entry["target"]["name"]] = file
                search.add("dependency=" + str(Path(file).parent))
        for path in entry.get("linked_paths", []):
            search.add(path)
    rustc = ["rustc", "--edition=2021", *("-L" + d for d in sorted(search))]
    crate = ROOT / "crates/datalog"
    src = Path(shutil.copytree(crate / "src", work / "src"))
    mutate(src)
    lib = work / "libmentat_datalog.rlib"
    subprocess.run([*rustc, "--crate-name=mentat_datalog", "--crate-type=rlib", src / "lib.rs",
                    "--extern", "sql_traits=" + libs["sql_traits"], "-o", lib], check=True)
    binary = work / "mutant"
    subprocess.run([*rustc, crate / "examples/alloy_replay.rs", "--extern", f"mentat_datalog={lib}",
                    "--extern", "mentat_turso_conn=" + libs["mentat_turso_conn"], "-o", binary], check=True)
    return binary


def mutate_guard(src, fallback):
    guard = src / "guard.rs"
    original = guard.read_text()
    if fallback:
        target = "_ => return Way::Full,"
        if original.count(target) != 1:
            raise ValueError("expected one guard fallback")
        guard.write_text(original.replace(target, "_ => return Way::Skip,"))
    else:
        start = original.index("let same = L::Cmp(Op::Eq, from.clone(), to.clone());")
        end = original.index("continue;", start)
        guard.write_text(original[:start] + """let distinct = L::Cmp(Op::Ne, from.clone(), to.clone());
                        let back = path(&walk, to, from);
                        add([from.clone(), from.clone()], vec![distinct, back]);
                        """ + original[end:])


def control(work, cases, normal, fallback=False):
    from transactions import batch, request, compare, save, minimize
    with tempfile.TemporaryDirectory(dir=work) as tmp:
        binary = compile_mutant(Path(tmp), lambda src: mutate_guard(src, fallback))
        # Test the normal path only. set_twice would detect the defect internally.
        if fallback:
            selected = [c for c in cases if c.get("expected_checks") == [0, 0, 1]]
            if {c["accepted"] for c in selected} != {True, False}:
                raise ValueError("need both accepted and rejected full checks")
        else:
            selected = [c for c in cases if c["name"] == "builtin"]
        lines = [request(i, "normal", c) for i, c in enumerate(selected)]
        failures = []
        for c, row in zip(selected, batch(binary, lines), strict=True):
            reason = compare(c, "normal", row)
            if fallback:
                expected = "checks" if c["accepted"] else "accepted"
                if reason != expected or row["checks"] != [1, 0, 0]:
                    raise ValueError(f"unexpected fallback mutant behavior: {row}")
            elif reason and (c["accepted"] or not row["accepted"]):
                raise ValueError(f"unexpected mutant behavior: {row}")
            if reason:
                failures.append(dict(case=c, mode="normal", observed=row, reason=reason))
        if not failures:
            raise ValueError("self-loop mutant survived")
        # Keep a semantic failure as the replay even if a missing check
        # on a valid edit happened to appear first.
        smallest = minimize([f for f in failures if f["reason"] == "accepted"])
        case = smallest["case"]
        actual, = batch(normal, [request(0, "normal", case)])
        if compare(case, "normal", actual) or (not fallback and case["seed"]):
            raise ValueError("unmodified Rust did not reproduce the expected refusal")
        save(work / "mutant.json", smallest)
        save(work / "mutant-failures.json", failures)
        return len(failures)
