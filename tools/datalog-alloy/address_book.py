"""Conformance of contact_book.sql to a bounded single-edit Alloy contract."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
from itertools import permutations, product
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET

sys.dont_write_bytecode = True
from check import HERE, ROOT, limit, verify
from contact_spec import generate

TEMPLATE = HERE / "address_book.als.in"
EXAMPLES = ROOT / "crates/datalog/examples"
PROGRAM = EXAMPLES / "contact_book.sql"
ATOMS = tuple(f"T{i}" for i in range(5))
ADDRESSES = (3, 4)
PERMS = [a + (2,) + b for a, b in product(permutations((0, 1)), permutations(ADDRESSES))]


def encode(a, b):
    return len(ATOMS) * a + b


def pair(n):
    return divmod(n, len(ATOMS))


def rename(n, perm):
    a, b = pair(n)
    return encode(perm[a], perm[b])


def relations(path):
    instance = ET.parse(path).find("instance")
    for field in ("link", "lookup", "additions", "removals", "onAdd", "onDelete"):
        tuples = instance.find(f"field[@label='{field}']")
        if tuples is None:
            raise ValueError(f"{path}: missing {field}")
        values = set()
        for row in tuples.findall("tuple"):
            book, a, b, *denial = (atom.get("label").split("$")[0] for atom in row)
            if book != "Book":
                raise ValueError(f"{path}: wrong book")
            code = encode(ATOMS.index(a), ATOMS.index(b))
            if field in ("onAdd", "onDelete"):
                label, = denial
                values.add((code, int(label.removeprefix("D"))))
            else:
                values.add(code)
        yield frozenset(values)


def audit(books):
    # Fixed scope regression count. Check closure and reachability via Alloy's edits.
    if len(books) != 207:
        raise ValueError(f"expected 207 labelled books, got {len(books)}")
    seen = {frozenset()}
    todo = list(seen)
    while todo:
        state = todo.pop()
        _, additions, removals, _, _ = books[state]
        for n in removals:
            if state - {n} not in books:
                raise ValueError(f"missing deletion result: {state}, {n}")
        for n in additions:
            after = state | {n}
            if after not in seen:
                seen.add(after)
                todo.append(after)
    if books.keys() != seen:
        raise ValueError(f"Alloy and reachable states differ: {books.keys() ^ seen}")
    for state, answers in books.items():
        for perm in PERMS:
            mapped = [frozenset(rename(n, perm) for n in r) for r in (state, *answers[:3])]
            mapped.extend(frozenset((rename(n, perm), d) for n, d in r) for r in answers[3:])
            if books[mapped[0]] != tuple(mapped[1:]):
                raise ValueError(f"renaming changes answers: {state}, {perm}")


def representatives(books):
    for state in sorted(books, key=lambda s: (len(s), sorted(s))):
        # Only rename an edit when the same permutation preserves the whole state.
        images = [(sorted(rename(n, p) for n in state), p) for p in PERMS]
        if sorted(state) != min(images)[0]:
            continue
        fixed = [p for image, p in images if image == sorted(state)]
        edits = []
        for n in range(25):  # also probe invalid address sources
            if n == min(rename(n, p) for p in fixed):
                edits.append(f"+{n}")
                if n in state:
                    edits.append(f"-{n}")
        yield state, edits


def replay(binary, lines):
    proc = subprocess.run([binary], input="\n".join(lines) + "\n", text=True,
                          stdout=subprocess.PIPE, check=True, timeout=300)
    return list(map(json.loads, proc.stdout.splitlines()))


def statement(ids, n, delete=False):
    a, b = pair(n)
    return ('delete ' if delete else '') + f'link({json.dumps(ids[a])}, {json.dumps(ids[b])}).'


def check_results(books, cases, answers, ids):
    failures = []
    counts = {"accepted": 0, "rejected": 0, "repeated": 0, "invalid_source": 0}
    for (state, edits), row in zip(cases, answers, strict=True):
        lookup, adds, removes, on_add, on_delete = books[state]
        if len(row) != 4 + 4 * len(edits):
            raise ValueError("incomplete Rust report")
        for name, expected, got in zip(("link", "lookup", "can_add", "can_delete"),
                                       (state, lookup, adds, removes), row[:4], strict=True):
            if sorted(expected) != got:
                failures.append(dict(state=sorted(state), check=name, want=sorted(expected), got=got))
        for i, edit in enumerate(edits, 1):
            n = int(edit[1:])
            add = edit.startswith("+")
            allowed = n in (adds if add else removes)
            candidate = state | {n} if add else state - {n}
            if allowed != (candidate in books):
                raise ValueError(f"unexpected Alloy transition: {state}, {edit}")
            counts["accepted" if allowed else "rejected"] += 1
            counts["repeated"] += add and n in state
            counts["invalid_source"] += n >= 15
            final = candidate if allowed else state
            broken = sorted(d for code, d in (on_add if add else on_delete) if code == n)
            want = [broken, [int(allowed)], sorted(final), sorted(books[final][0])]
            got = row[4*i:4*i+4]
            if want != got:
                failures.append(dict(state=sorted(state), edit=edit, want=want, got=got,
                                     seed=[statement(ids, n) for n in sorted(state)],
                                     change=statement(ids, n, not add)))
    return counts, failures


def fingerprint():
    inputs = [TEMPLATE, PROGRAM, HERE / "contact_spec.py", EXAMPLES / "contact_book/mod.rs",
              EXAMPLES / "address_book_replay.rs", Path(__file__),
              HERE / "check.py", ROOT / "Cargo.lock", *sorted((EXAMPLES.parent / "src").glob("*.rs"))]
    return {str(p.relative_to(ROOT)): sha256(p.read_bytes()).hexdigest() for p in inputs}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--generate-only", action="store_true", help="write the .als file without running Alloy or Rust")
    args = parser.parse_args()
    if not args.generate_only:
        limit()
    target = ROOT / "target"
    target.mkdir(exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix="address-book-", dir=target))
    print("Artifacts:", work.relative_to(ROOT), flush=True)
    inputs = fingerprint()
    (work / "inputs.json").write_text(json.dumps(inputs, indent=2))
    (work / PROGRAM.name).write_bytes(PROGRAM.read_bytes())
    model = work / "address_book.als"
    catalog = generate(work / PROGRAM.name, TEMPLATE, model)
    if [kind for _, kind in catalog] != ["alias", "alias", "group", "address", "address"]:
        raise ValueError("replay symmetry requires two aliases, one group and two addresses")
    if args.generate_only:
        print(model.relative_to(ROOT))
        return
    verify(model, work / "checks")
    models = work / "models"
    subprocess.run(["alloy", "exec", "-q", "-c", "Cases", "-r", "0", "-t", "xml",
                    "-s", "sat4j", "-o", models, model], check=True, timeout=120)
    books = {}
    for path in models.glob("Cases-solution-*.xml"):
        state, *answers = relations(path)
        if state in books:
            raise ValueError(f"duplicate book: {state}")
        books[state] = tuple(answers)
    audit(books)
    # Check the concrete names on every book. Reduce only the expensive commits.
    shapes = dict(representatives(books))
    cases = list(shapes.items()) + [(s, []) for s in sorted(books.keys() - shapes.keys(), key=sorted)]
    lines = [" ".join(map(str, sorted(s))) + " | " + " ".join(edits) for s, edits in cases]
    print(f"{len(books)} labelled books, {len(shapes)} shapes, "
          f"{sum(len(e) for _, e in cases)} edit representatives", flush=True)
    (work / "requests.txt").write_text("\n".join(lines) + "\n")
    subprocess.run(["cargo", "build", "--locked", "-q", "-p", "mentat_datalog",
                    "--example", "address_book_replay", "--target-dir", target], cwd=ROOT, check=True)
    binary = target / "debug/examples/address_book_replay"
    with ThreadPoolExecutor(max_workers=4) as pool:
        parts = list(pool.map(lambda i: replay(binary, lines[i::4]), range(4)))
    answers = [parts[i % 4][i // 4] for i in range(len(lines))]
    if sum(map(len, parts)) != len(lines) or inputs != fingerprint():
        raise ValueError("unexpected output count or inputs changed during replay")
    (work / "answers.jsonl").write_text("".join(json.dumps(row) + "\n" for row in answers))
    counts, failures = check_results(books, cases, answers, [key for key, _ in catalog])
    report = dict(labelled=len(books), shapes=len(shapes), edits=sum(len(e) for _, e in cases),
                  unrestricted_edits=sum(25 + len(book) for book in books),
                  mismatches=len(failures), **counts)
    (work / "summary.json").write_text(json.dumps(report, indent=2) + "\n")
    (work / "failures.json").write_text(json.dumps(failures, indent=2))
    print(counts, len(failures), "mismatches")
    if failures:
        raise SystemExit(f"First mismatch: {failures[0]}")


if __name__ == "__main__":
    main()
