"""Translate the small Datalog fragment in the trusted contact_book.sql fixture to Alloy."""

from collections import defaultdict
import re
import sqlite3

KINDS = {"alias": "Alias", "group": "Group", "address": "Address"}
VAR = r"[A-Z][a-zA-Z0-9_]*"
ATOM = r'([a-z]\w*)\(([^()]*)\)'
LITERAL = re.compile(rf'(?:(not\s+)?{ATOM}|({VAR})\s*!=\s*({VAR}))\s*(?:,\s*|$)')


def formula(body, head, arities):
    """A positive join, negated existence test, or inequality. Project local variables."""
    terms, bound, used = [], set(), set(head)
    while body:
        match = LITERAL.match(body)
        if not match:
            raise ValueError(f"unsupported literal: {body}")
        body = body[match.end():]
        neg, rel, args, left, right = match.groups()
        if left:
            used.update((left, right))
            terms.append(f"{left} != {right}")
            continue
        cols = [s.strip() for s in args.split(",")]
        if rel == "target" and len(cols) == 2 and cols[1] in {f'"{k}"' for k in KINDS}:
            table = KINDS[cols.pop()[1:-1]]
        elif arities.get(rel) == len(cols):
            table = "r" if rel == "link" else f"dl_{rel}[r]"
        else:
            raise ValueError(f"unknown relation, type or arity: {match[0]}")
        variables = set(cols) - {"_"}
        if any(not re.fullmatch(VAR, v) for v in variables):
            raise ValueError(f"unsupported term: {match[0]}")
        used.update(variables)
        if not neg:
            bound.update(variables)
        pattern = " -> ".join("Target" if v == "_" else v for v in cols)
        terms.append(f"{'no' if neg else 'some'} (({pattern}) & {table})")
    if not terms or used - bound:
        raise ValueError(f"empty or unsafe body: {terms}")
    local = sorted(used - set(head))
    prefix = f"some {', '.join(local)}: Target | " if local else ""
    return prefix + " and ".join(terms)


def definitions(sources):
    rules, denials = defaultdict(list), []
    arities = {"link": 2}
    relations = {name: text for kind, name, text in sources if kind == "rel"}
    if relations.keys() != {"target", "link"} or not (
        re.fullmatch(r"\.rel target\(id: text, kind: text\) key id frozen", relations["target"])
        and re.fullmatch(r"\.rel link\(\w+: target, \w+: target\)", relations["link"])
    ):
        raise ValueError("expected a frozen target catalog and binary link relation")
    for kind, name, text in sources:
        if kind == "rel" and name in ("link", "target"):
            continue
        head, sep, body = text.removesuffix(".").partition(":-")
        if not sep or not text.endswith(".") or body.strip().endswith(","):
            raise ValueError(f"unsupported declaration: {text}")
        if kind == "deny" and not head.strip():
            denials.append(body.strip())
            continue
        atom = re.fullmatch(ATOM, head.strip())
        if kind != "rule" or not atom or atom[1] != name or name in ("link", "target"):
            raise ValueError(f"unsupported declaration: {text}")
        cols = tuple(v.strip() for v in atom[2].split(","))
        if (len(set(cols)) != len(cols) or any(not re.fullmatch(VAR, v) for v in cols)
                or arities.setdefault(name, len(cols)) != len(cols)):
            raise ValueError(f"unsupported head: {head}")
        rules[name].append((cols, body.strip()))

    for name, clauses in rules.items():
        for cols, body in clauses:
            yield f"// {name}({', '.join(cols)}) :- {body}."
        # Alloy has no general least fixed point. Recognize only the two rules
        # for strict transitive closure, failing closed for other recursion.
        if name == "reach":
            if sorted((cols, re.sub(r"\s+", "", body)) for cols, body in clauses) != [
                (("N", "T"), "link(N,T)"), (("N", "T"), "reach(N,M),link(M,T)")
            ]:
                raise ValueError("expected the two strict reachability rules")
            yield "fun dl_reach[r: Target -> Target]: Target -> Target { ^r }"
            continue
        result = " -> ".join(["Target"] * arities[name])
        sets = [f"{{ {', '.join(cols)}: Target | {formula(body, cols, arities)} }}"
                for cols, body in clauses]
        yield f"fun dl_{name}[r: Target -> Target]: {result} {{\n  " + " +\n  ".join(sets) + "\n}"
    if not denials:
        raise ValueError("the contact catalog has no denials")
    yield "abstract sig Denial {}"
    yield "one sig " + ", ".join(f"D{i}" for i in range(len(denials))) + " extends Denial {}"
    for i, body in enumerate(denials):
        yield f"// D{i} :- {body}."
    tests = [f"(d = D{i} and ({formula(body, (), arities)}))" for i, body in enumerate(denials)]
    yield "fun broken[r: Target -> Target]: set Denial {\n  { d: Denial |\n    " + " or\n    ".join(tests) + " }\n}"


def generate(sql, template, output):
    db = sqlite3.connect(":memory:")
    try:
        db.executescript(sql.read_text())
        targets = db.execute("SELECT id, kind FROM target ORDER BY id").fetchall()
        sources = db.execute("SELECT kind, name, source FROM _dl_source ORDER BY id").fetchall()
    finally:
        db.close()
    # The replay protocol numbers aliases, groups and addresses in this order.
    catalog = [(key, kind) for kind in KINDS for key, k in targets if k == kind]
    if len(catalog) != len(targets):
        raise ValueError("unknown target kind")
    atoms = [f"one sig T{i} extends {KINDS[kind]} {{}} // {key!r}" for i, (key, kind) in enumerate(catalog)]
    body = "\n".join([*atoms, *definitions(sources)])
    contract = template.read_text()
    if contract.count("// GENERATED CATALOG") != 1:
        raise ValueError("expected one catalog insertion point")
    output.write_text(contract.replace("// GENERATED CATALOG", body))
    return catalog
