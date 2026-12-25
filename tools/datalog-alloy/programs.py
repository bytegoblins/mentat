"""Generate small, stratified Datalog programs and targeted Alloy witnesses."""
from dataclasses import dataclass
from itertools import permutations
import re

from check import HERE, verify

BASE = {"edge": 2, "on": 1, "job": 1, "done": 1}
CONSTANTS = dict(zip("0123", "ABCD"))
NAMES = {"edge": "e", "edge+": "^e", "on": "o", "job": "j", "done": "d"}
SCHEMA = " ".join(f".rel {name}({'x: int, y: int' if arity == 2 else 'x: int'})"
                  for name, arity in BASE.items())
QUERIES = " ".join(f"?- {name}({'X,Y' if arity == 2 else 'X'})." for name, arity in BASE.items())


@dataclass(frozen=True)
class Atom:
    rel: str
    args: tuple[str, ...] = ("X",)
    neg: bool = False

    def render(self):
        return ("not " if self.neg else "") + f"{self.rel}({','.join(self.args)})"


@dataclass(frozen=True)
class Rule:
    head: str  # unary, projected on X
    body: tuple[Atom, ...]

    def render(self):
        return f"{self.head}(X) :- " + ", ".join(a.render() for a in self.body) + "."

    def translate(self, tables):
        bound, used, terms = set(), {"X"}, []
        for a in self.body:
            arity = BASE.get(a.rel.removesuffix("+"), 1)
            if a.rel not in tables or len(a.args) != arity:
                raise ValueError(f"unknown relation or wrong arity: {a}")
            variables = set(a.args) - {"_"} - CONSTANTS.keys()
            if not variables <= {"X", "Y", "Z"}:
                raise ValueError(f"unsupported terms: {a}")
            used |= variables
            if not a.neg:
                bound |= variables
            pattern = " -> ".join("Node" if v == "_" else CONSTANTS.get(v, v) for v in a.args)
            terms.append(f"{'no' if a.neg else 'some'} (({pattern}) & ({tables[a.rel]}))")
        if used - bound:
            raise ValueError(f"unsafe rule: {self}")
        local = sorted(used - {"X"})
        prefix = f"some {', '.join(local)}: Node | " if local else ""
        return "{ X: Node | " + prefix + " and ".join(terms) + " }"


def definitions(rules, label):
    tables = NAMES.copy()
    functions = []
    # Each stratum reads only previously defined relations. Alternatives are unioned.
    for name in dict.fromkeys(r.head for r in rules):
        if name in tables:
            raise ValueError("cannot redefine a base predicate")
        parts = [r.translate(tables) for r in rules if r.head == name]
        fn = f"{label}_{name}"
        functions.append(f"fun {fn}[e: Node -> Node, o, j, d: set Node]: set Node {{ "
                         + " + ".join(parts) + " }")
        tables[name] = f"{fn}[e,o,j,d]"
    return functions, tables["bad"]


ON, JOB, DONE = Atom("on"), Atom("job"), Atom("done")
PATH = Atom("edge+", ("X", "Y"))
# An independent relational expression, a stratified program, and a faulty
# expression. Require a witness where the latter changes the commit decision.
FAMILIES = {
    "join": ("o & (^e).j", (Rule("bad", (ON, PATH, Atom("job", ("Y",)))),),
             "o & e.j"),
    "negative": ("j - d", (Rule("bad", (JOB, Atom("done", neg=True))),),
                 "j - Case.oldDone"),
    "lost": ("o - (^e).d", (Rule("lookup", (PATH, Atom("done", ("Y",)))),
                           Rule("bad", (ON, Atom("lookup", neg=True)))),
             "o - (^(Case.oldEdge)).d"),
    "nested": ("o - (j - d)", (Rule("busy", (JOB, Atom("done", neg=True))),
                               Rule("bad", (ON, Atom("busy", neg=True)))),
               "o - (j - Case.oldDone)"),
    "pair": ("o & (e & ~e).Node", (Rule("bad", (ON, Atom("edge", ("X", "Y")),
                                                Atom("edge", ("Y", "X")))),),
             "o & ((e - Case.oldEdge) & ~e).Node"),
    "alone": ("o - e.Node", (Rule("bad", (ON, Atom("edge", ("X", "_"), True))),),
              "o - Case.oldEdge.Node"),
    "union": ("o - (j + d)", (Rule("support", (JOB,)), Rule("support", (DONE,)),
                              Rule("bad", (ON, Atom("support", neg=True)))),
              "o - j"),
}


def variants(rules):
    # Permute positive joins. Keep negated atoms behind their binders.
    yield "base", rules
    for i, rule in enumerate(rules):
        positive = tuple(a for a in rule.body if not a.neg)
        negative = tuple(a for a in rule.body if a.neg)
        for n, order in enumerate(permutations(positive)):
            if order != positive:
                yield f"order{i}_{n}", rules[:i] + (Rule(rule.head, order + negative),) + rules[i+1:]
    if any("_" in atom.args for rule in rules for atom in rule.body):
        # Exhaust the fixed four-value domain in place of the negated wildcard.
        yield "constants", (Rule("bad", (ON, *(Atom("edge", ("X", v), True) for v in CONSTANTS))),)
    yield "helper", rules[:-1] + (Rule("helper", rules[-1].body), Rule("bad", (Atom("helper"),)))


def render(rules):
    return " ".join(r.render() for r in rules) + " :- bad(X)."


def scenarios(family):
    # Only the small graph skeletons needed for each interaction. Use a tuple
    # (edge, on, job, done) for each side. Alloy chooses unspecified endpoints.
    empty = "none -> none"
    chain = "A->B + B->C + C->D"
    if family == "join":
        new = (chain, "A", "D", "none")
        for name, lost in (("First", "A->B"), ("Middle", "B->C"), ("Last", "C->D"),
                           ("Together", "A->B + C->D")):
            yield name, (f"({chain}) - ({lost})", *new[1:]), new, False
        yield "Unrelated", (empty, *new[1:]), ("A->B", *new[1:]), True
        yield "Disconnected", (empty, *new[1:]), ("A->B + C->D", *new[1:]), True
    elif family == "negative":
        old = (empty, "none", "A", "A")
        yield "Remove", old, (*old[:3], "none"), False
        yield "Unrelated", old, (empty, "B", "A", "A"), True
        yield "Repair", old, old, True
    elif family == "lost":
        tail = ("A", "none", "D")
        yield "Bridge", (chain, *tail), ("A->B + C->D", *tail), False
        yield "Alternate", ("A->D + A->B + B->D", *tail), ("A->B + B->D", *tail), True
        yield "Terminal", (chain, *tail), (chain, "A", "none", "none"), False
        yield "CutTwo", (chain, *tail), ("B->C", *tail), False
        yield "KeepRoute", (f"{chain} + A->D", *tail), ("B->C + A->D", *tail), True
    elif family == "nested":
        old = (empty, "A", "A", "none")
        yield "RemoveBusy", old, (*old[:3], "A"), False
        yield "KeepBusy", old, (*old[:3], "B"), True
    elif family == "pair":
        tail = ("A", "none", "none")
        for name, old in (("First", "B->A"), ("Second", "A->B"), ("Both", empty)):
            yield name, (old, *tail), ("A->B + B->A", *tail), False
        yield "Single", (empty, *tail), ("A->B", *tail), True
    elif family == "alone":
        tail = ("A", "none", "none")
        yield "Last", ("A->B", *tail), (empty, *tail), False
        yield "Other", ("A->B + A->C", *tail), ("A->C", *tail), True
    elif family == "union":
        old = (empty, "A", "A", "A")
        yield "Keep", old, (empty, "A", "none", "A"), True
        yield "Lose", old, (empty, "A", "none", "none"), False


def pin(old, new):
    return " and ".join(f"Case.{prefix + (name.title() if prefix else name)} = ({value})"
                        for prefix, state in (("old", old), ("", new))
                        for name, value in zip(BASE, state, strict=True))


def model(family, programs):
    contract, _, fault = FAMILIES[family]
    source = (HERE / "programs.als.in").read_text()
    functions, equations = [], []
    for label, rules in programs:
        defs, result = definitions(rules, label)
        functions.extend(defs)
        equations.append(f"({result} = contract[e,o,j,d])")
    commands = []
    for name, old, new, legal in scenarios(family):
        condition = "no" if legal else "some"
        commands.append(f"run {name} {{ transition and {pin(old, new)} and {condition} Case.bad }} for 4 expect 1")
    # Let Alloy choose the endpoints of a single edit that exposes the fault.
    # Bound the input structurally (a 4-bit cardinality could overflow on 16 edges).
    changed = {"negative": "done", "nested": "done", "union": "job"}.get(family, "edge")
    focus = ["Case.oldOn in Case.oldJob"] if family == "union" else []
    for name in BASE:
        old, new = f"Case.old{name.title()}", f"Case.{name}"
        if name == changed:
            focus.append(f"one (({new} - {old}) + ({old} - {new}))")
        else:
            focus.append(f"{new} = {old}")
        if name == "edge":
            if family in ("join", "lost", "pair", "alone"):
                focus.append("lone Case.oldEdge")
            else:
                focus.append("no Case.oldEdge")
        else:
            used = any(a.rel == name for rule in programs[0][1] for a in rule.body)
            focus.append(f"lone {old}" if used else f"no {old}")
            focus.append(f"lone {new}" if used else f"no {new}")
    commands.append("run Distinguish { transition and " + " and ".join(focus) + " and "
                    "(let e = Case.edge, o = Case.on, j = Case.job, d = Case.done | "
                    f"not ((some Case.bad) iff (some ({fault})))) }} for 4 expect 1")
    return (source.replace("@contract@", contract).replace("@definitions@", "\n".join(functions))
            .replace("@equivalence@", " and\n    ".join(equations))
            .replace("@commands@", "\n".join(commands)))


# Alternative Rust renderings of the same Alloy properties. The filtered
# recursive relation contains exactly paths ending in a job. The aggregate
# has no group for an empty source, so negating has_edge covers zero edges.
FULL_PROGRAMS = {
    "join": ("filtered", "to_job(X,Y) :- edge(X,Y), job(Y). "
             "to_job(X,Z) :- edge(X,Y), to_job(Y,Z). "
             "bad(X) :- on(X), to_job(X,_). :- bad(X)."),
    "alone": ("count", "degree(X,count(Y)) :- edge(X,Y). "
              "has_edge(X) :- degree(X,N), N > 0. "
              "bad(X) :- on(X), not has_edge(X). :- bad(X)."),
}
BOUNDARY = {"join": {"Together", "Disconnected"}, "lost": {"CutTwo", "KeepRoute"}}


def fallback_cases(family, case):
    if family in FULL_PROGRAMS:
        label, program = FULL_PROGRAMS[family]
        yield dict(case, name=f"{family}/{label}", program=SCHEMA + " " + program,
                   expected_checks=[0, 0, 1])
    if case["scenario"] in BOUNDARY.get(family, ()):
        # The guard retains up to and including the limit for each relation.
        for limit, checks in ((2, [0, 1, 0]), (1, [0, 0, 1])):
            yield dict(case, name=f"{family}/limit{limit}", limit=limit, expected_checks=checks)


def witnesses(work, xml_rows, facts):
    cases = []
    for family, (_, rules, _) in FAMILIES.items():
        variants_for_family = list(variants(rules))
        if family in ("join", "lost"):
            variants_for_family.append(("reverse", rules))
        source = work / f"{family}.als"
        source.write_text(model(family, variants_for_family))
        out = work / family
        verify(source, out)
        expected = {name for name, *_ in scenarios(family)} | {"Distinguish"}
        paths = sorted(out.glob("*-solution-0.xml"))
        if {path.name.split("-")[0] for path in paths} != expected:
            raise ValueError(f"incomplete witness set for {family}")
        for path in paths:
            field = xml_rows(path, 4)
            old = [field("old" + k.title(), v) for k, v in BASE.items()]
            new = [field(k, v) for k, v in BASE.items()]
            bad = field("bad", 1)
            scenario = path.name.split("-")[0]
            edits = []
            for name, before, after in zip(BASE, old, new, strict=True):
                edits += ["delete " + facts(name, [r]) for r in before if r not in after]
                edits += [facts(name, [r]) for r in after if r not in before]
            if scenario == "Repair":
                edits = ["delete done(0).", "done(0)."]
            if not edits:
                raise ValueError(f"no changes: {path}")
            def seed(state):
                return " ".join(facts(k, rows) for k, rows in zip(BASE, state, strict=True)).strip()
            for label, variant in variants_for_family:
                program = render(variant)
                if label == "reverse":
                    program = ("reach(X,Y) :- edge(X,Y). reach(X,Y) :- edge(X,Z), reach(Z,Y). "
                               + program.replace("edge+", "reach"))
                if label == "helper":
                    program = re.sub(r"\bX\b", "Person", program)
                case = dict(name=f"{family}/{label}", scenario=scenario,
                            program=SCHEMA + " " + program, seed=seed(old),
                            edit=" ".join(edits), queries=QUERIES + " ?- bad(X).",
                            accepted=not bad, candidate=new + [bad],
                            visible=(old if bad else new) + [[]],
                            fresh=seed(old if bad else new), witness=str(path.relative_to(work)))
                cases.append(case)
                if label == "base":
                    cases.extend(fallback_cases(family, case))
    required = {"join/filtered", "alone/count", "join/limit1", "join/limit2",
                "lost/limit1", "lost/limit2"}
    for name in required:
        outcomes = {c["accepted"] for c in cases if c["name"] == name and "expected_checks" in c}
        if outcomes != {True, False}:
            raise ValueError(f"missing legal or illegal check-path witness for {name}")
    return cases
