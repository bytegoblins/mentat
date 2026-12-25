"""Compare the finite evaluator with projections from the original Alloy models."""
import json
from itertools import product
from pathlib import Path
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET

sys.dont_write_bytecode = True
from egglog import MODELS, ROOT, digest, evidence, limited, relative, verify
from symbolic import evaluate, extract, guarded_example

# Additional fields expose the original functions in the XML. No constraint on inputs.
OUTPUTS = {
    "congruence": {"partitionOut": ("Term -> Term", "result")},
    "matching": {"priorHits": ("set Item", "hits[old]"),
                 "finalHits": ("set Item", "maintained")},
    "saturation": {"partitionOut": ("T -> T", "finish")},
    "forest": {"partitionOut": ("Item -> Item", "partition[updated]")},
    "terms": {"firstRound": ("Term -> Term", "rebuilt")},
    "extraction": {"costOut": ("Class -> Int", "costs")},
    "intervals": {"domainOut": ("set Int", "allowed"),
                  "guardOut": ("lone Int", "(certify => 1 else none)")},
    "history": {f"snapshot{i}": ("Image -> Image", f"images[{view}]")
                for i, view in enumerate(("base", "firstCut", "secondCut", "restored"))},
}

# Distinguished zero breaks the symmetry between two terms. Canonicalize
# initial equality to either no link or a single 0 -> 1 link.
SMALL = """
one sig LeftTerm, RightTerm extends T {}
run Small {
  Inp.links in LeftTerm -> RightTerm
  no Inp.alt
  no Work.state
  Work.x = LeftTerm
  Work.y = LeftTerm
} for exactly 2 T expect 1
"""


def instrument(name):
    source = (MODELS / f"{name}.als").read_text()
    fields = OUTPUTS[name]
    attrs = ", ".join(f"{k}: {t}" for k, (t, _) in fields.items())
    body = "\n".join(f"  Obs.{k} = {expr}" for k, (_, expr) in fields.items())
    return source + f"\none sig Obs {{ {attrs} }}\nfact Projection {{\n{body}\n}}\n"


def tuples(case, field):
    # App.first and App.second are the only non-singleton-owned input fields.
    rows = case["fields"][field]
    return {tuple(t if field in ("first", "second") else t[1:]) for t in rows}


def vals(case, field):
    return {x for x, in tuples(case, field)}


def one(case, field):
    value, = vals(case, field)
    return value


def atoms(case, sig):
    return case["atoms"]["this/" + sig]


def observe(name, case):
    """Use only source inputs. Return the same observable relations as Alloy."""
    def rows(field):
        return tuples(case, field)

    def unary(*functions):
        return [(op, (a,), b) for op in functions for a, b in rows(op)]

    if name == "extraction":
        trees = extract(atoms(case, "Class"), vals(case, "leaf"), rows("nodes"))
        return {"costOut": {(x, str(tree.cost)) for x, tree in trees.items()}}
    if name == "intervals":
        lo, hi, lo2, hi2 = (int(one(case, x)) for x in ("lo", "hi", "lo2", "hi2"))
        domain = set(range(lo, hi + 1)) & set(range(lo2, hi2 + 1))
        guard = bool(domain) and guarded_example(min(domain), max(domain)).root == "one"
        return {"domainOut": {(str(x),) for x in domain}, "guardOut": {("1",)} if guard else set()}
    links = rows("links")
    if name == "history":
        images = set(atoms(case, "Image"))
        sorts = dict.fromkeys(images, "Image")
        sorts.update({a: "Id" for a, _ in rows("f")})
        a, b, c = ("B$0", "C$0", "D$0")
        first = links - {(a, b), (b, a)}
        second = first - {(b, c), (c, b)}
        out = {}
        for i, snapshot in enumerate((links, first, second, first)):
            state = evaluate(sorts, snapshot, unary("f")).result
            out[f"snapshot{i}"] = {(x, y) for x, y in state.pairs() if x in images}
        return out
    if name == "terms":
        sorts = {x: s for s in ("Expr", "Person") for x in atoms(case, s)}
        left, right = dict(rows("first")), dict(rows("second"))
        apps = [("App", (left[x], right[x]), x) for x in atoms(case, "App")]
        # This Alloy file defines one synchronous pass only.
        trace = evaluate(sorts, links, apps).trace
        return {"firstRound": trace[min(1, len(trace) - 1)].pairs()}
    if name in ("matching", "forest"):
        sorts = dict.fromkeys(atoms(case, "Item"), "Item")
        updated = links | {(one(case, "a"), one(case, "b"))}
        if name == "matching":
            def hits(edges):
                state = evaluate(sorts, edges, p=vals(case, "p"), q=vals(case, "q")).result
                return {(x,) for x in state.hits}
            return {"priorHits": hits(links), "finalHits": hits(updated)}
        state = evaluate(sorts, updated).result
    elif name == "saturation":
        state = evaluate(dict.fromkeys(atoms(case, "T"), "T"), links, unary("f"),
                         p=vals(case, "p"), q=vals(case, "q"), target=one(case, "k")).result
    elif name == "congruence":
        state = evaluate(dict.fromkeys(atoms(case, "Term"), "Term"), links, unary("f", "g")).result
    else:
        raise ValueError(name)
    return {"partitionOut": state.pairs()}


def inputs(name, case):
    fields = {k: v for k, v in case["fields"].items() if k not in OUTPUTS[name]}
    return {"atoms": case["atoms"], "fields": fields}


def compare(name, label, case):
    observed = observe(name, inputs(name, case))
    if observed.keys() != OUTPUTS[name].keys():
        raise ValueError(f"{name} has missing outputs")
    for field, actual in observed.items():
        expected = tuples(case, field)
        if actual != expected:
            raise ValueError(f"{name}/{label}/{field} missing {expected-actual}, extra {actual-expected}")
    return {k: sorted(v) for k, v in observed.items()}


def controls(name, cases):
    """Require actual disagreements on named Alloy inputs with known faults."""
    detected = {}

    def reject(label, field, wrong):
        expected = tuples(cases[label], field)
        if expected == wrong:
            raise ValueError(f"surviving fault {name}/{label}")
        detected[label] = {"missing": sorted(expected - wrong), "extra": sorted(wrong - expected)}

    if name == "congruence":
        chain = cases["SixTerms"]
        apps = [(op, (x,), y) for op in ("f", "g") for x, y in tuples(chain, op)]
        run = evaluate(dict.fromkeys(atoms(chain, "Term"), "T"), tuples(chain, "links"), apps)
        reject("SixTerms", "partitionOut", run.trace[1].pairs())
        reject("Overmerge", "partitionOut", set(product(atoms(cases["Overmerge"], "Term"), repeat=2)))
    if name == "matching":
        # Never refresh the join after an equality-only change.
        reject("Bridge", "finalHits", tuples(cases["Bridge"], "priorHits"))
    if name == "extraction":
        # Limit extraction to leaves and one layer of binary operators.
        case = cases["StopEarly"]
        leaves = vals(case, "leaf")
        shallow = [row for row in tuples(case, "nodes") if set(row[1:]) <= leaves]
        trees = extract(atoms(case, "Class"), leaves, shallow)
        reject("StopEarly", "costOut", {(x, str(t.cost)) for x, t in trees.items()})
    if name == "history":
        reject("ImagesNeverSplit", "snapshot2", tuples(cases["ImagesNeverSplit"], "snapshot1"))
    return detected


def small_keys():
    return set(product((False, True), product((None, 0, 1), repeat=2),
                       range(4), range(4), range(2)))


def small_key(case):
    zero, other = atoms(case, "T")
    ids = {zero: 0, other: 1}
    f = dict(tuples(case, "f"))
    mapping = tuple(ids[f[x]] if x in f else None for x in ids)

    def bits(field):
        return sum(1 << ids[x] for x in vals(case, field))

    links = tuples(case, "links")
    if not links <= {(zero, other)}:
        raise ValueError(links)
    return bool(links), mapping, bits("p"), bits("q"), ids[one(case, "k")]


def read_case(xml):
    instance, = ET.parse(xml).findall("instance")
    return {
        "atoms": {"this/T": [instance.find(f"sig[@label='this/{sig}']/atom").attrib["label"]
                             for sig in ("LeftTerm", "RightTerm")]},
        "fields": {f.attrib["label"]: [[a.attrib["label"] for a in row] for row in f.findall("tuple")]
                   for f in instance.findall("field")},
    }


def exhaustive(work):
    path = work / "two.als"
    path.write_text(instrument("saturation") + SMALL)
    out = work / "small"
    subprocess.run(["alloy", "exec", "-q", "-c", "Small", "-r", "0", "-s", "sat4j",
                    "-t", "xml", "-o", out, path], check=True, timeout=120)
    missing = small_keys()
    total = len(missing)
    for xml in out.glob("Small-solution-*.xml"):
        case = read_case(xml)
        key = small_key(case)
        if key not in missing:
            raise ValueError(f"duplicate or unexpected input {key}")
        missing.remove(key)
        compare("saturation", xml.name, case)
    if missing:
        raise ValueError(f"missing {len(missing)} inputs, including {next(iter(missing))}")
    return total


def main():
    limited()
    (ROOT / "target").mkdir(exist_ok=True)
    work = Path(tempfile.mkdtemp(dir=ROOT / "target", prefix="symbolic-"))
    print(relative(work), flush=True)
    report = {
        "models": {},
        "alloy": subprocess.check_output(["alloy", "version"], text=True, timeout=15).strip(),
        "evaluator": digest(Path(__file__).with_name("symbolic.py")),
        "runner": digest(Path(__file__)),
    }
    for name in OUTPUTS:
        path = work / f"{name}.als"
        path.write_text(instrument(name))
        verify(path, work / name)
        cases = evidence(work / name)
        if not cases:
            raise ValueError(f"{name} did not produce a witness")
        answers = {label: compare(name, label, case) for label, case in cases.items()}
        (work / f"{name}.json").write_text(json.dumps(answers, indent=2) + "\n")
        report["models"][name] = {"compared": sorted(cases), "sha256": digest(path),
                                  "controls": controls(name, cases)}
        print(name, len(cases), "matched", flush=True)
    report["two_terms"] = exhaustive(work)
    report["two_terms_sha256"] = digest(work / "two.als")
    print(report["two_terms"], "labelled two-term saturation inputs matched")
    (work / "summary.json").write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    main()
