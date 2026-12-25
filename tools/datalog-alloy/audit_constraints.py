"""Research probes for constraint_record.als. See docs/reviews/datalog-alloy-model-audit.md.

Expected counterexamples describe the current abstraction. Revisit them when
the model changes. This is a separate experiment, outside the regression gate.
"""
import re
import sys
import tempfile
from pathlib import Path

sys.dont_write_bytecode = True
from transactions import HERE, ROOT, limited, verify

PROBES = """
run CleanAgain {
  no Config.faults
  eventually (some Outside and eventually no Outside)
} for 3 but 9 steps expect 0

run DirtyCommit {
  no Config.faults
  eventually (ActiveInFile in on and no Outside and
    (outside ; begin ; add ; (some now & Bad and commit)))
} for 3 but 9 steps expect 1

run RepairInput {
  no Config.faults
  eventually (ActiveInFile in on and no Outside and
    (begin ; add ; remove ; (some noted & Bad and no now & Bad)))
} for 3 but 9 steps expect 1

run RepairCommit {
  no Config.faults
  eventually (ActiveInFile in on and no Outside and
    (begin ; add ; remove ; (some noted & Bad and no now & Bad and commit)))
} for 3 but 9 steps expect 1

assert ExactShortDecision {
  no Config.faults implies always
    ((Open in on and Active in on and no Outside and no Point and
      Came in on and Many not in on and All not in on)
      implies (broken iff some now & Bad))
}
check ExactShortDecision for 3 but 9 steps expect 0
"""

INDUCTION = """
pred safe { (ActiveInFile in on and no Outside) implies no file & Bad }

pred covered[flags: set Flag, rows: set Row] {
  (Active in flags and All not in flags and some (rows & Bad)) implies
    (Came in flags and (Many in flags or (rows & Bad) in noted))
}
pred inv {
  safe
  no Outside implies {
    covered[on, now]
    Open not in on implies {
      now = file
      (Active in on iff ActiveInFile in on)
      no Point
    }
    some Point implies {
      Open in onBefore
      (ActiveInFile in onBefore iff ActiveInFile in on)
      covered[onBefore + (on & (Came + Many)), nowBefore]
    }
  }
}
assert WeakStep { (no Config.faults and safe and step) implies after safe }
check WeakStep for 3 but 2 steps expect 1
assert Base { (no Config.faults and init) implies inv }
check Base for 6 but 1 steps expect 0
assert Preserve { (no Config.faults and inv and step) implies after inv }
check Preserve for 6 but 2 steps expect 0
run Nonempty { no Config.faults and inv and some Point and undo and some nowBefore & Bad } for 6 but 2 steps expect 1
assert Decision {
  (no Config.faults and inv and no Outside and Open in on and Active in on)
    implies (broken iff some now & Bad)
}
check Decision for 6 but 1 steps expect 0
"""


def inductive_model(source):
    # Reuse the actual initial conditions and action disjunction. Leaving
    # Traces as a fact would restrict the induction hypothesis to initial states.
    declarations, boundary, rest = source.partition("fact Traces {")
    init, always, rest = rest.partition("  always (")
    actions, end, _ = rest.partition(")\n}")
    if not (boundary and always and end) or re.search(r"(?m)^fact\b", declarations):
        raise ValueError("review the trace assumptions before rerunning induction")
    return declarations + "pred init {" + init + "}\npred step { " + actions + " }\n" + INDUCTION


def overreject(source):
    if source.count("pred broken {") != 1:
        raise ValueError("expected one decision predicate")
    return source.replace("pred broken {", """pred broken { reported or some noted & Bad }
pred reported {""")


def flip(source, *commands):
    for name in commands:
        pattern = rf"(?ms)^((?:run|check) {name}\b.*? expect )([01])$"
        source, count = re.subn(pattern, lambda m: m[1] + str(1 - int(m[2])), source)
        if count != 1:
            raise ValueError(f"expected a single command named {name}")
    return source


def main():
    limited()
    target = ROOT / "target"
    target.mkdir(exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix="constraint-audit-", dir=target))
    print("Artifacts:", work.relative_to(ROOT), flush=True)
    source = (HERE / "constraint_record.als").read_text()
    traces = source + PROBES
    induction = inductive_model(source)
    for name, body in [
        ("original", traces),
        ("overreject", flip(overreject(traces), "RepairCommit", "ExactShortDecision")),
        ("induction", induction),
        ("overreject_induction", flip(overreject(induction), "Decision")),
    ]:
        model = work / f"{name}.als"
        model.write_text(body)
        verify(model, work / name)


if __name__ == "__main__":
    main()
