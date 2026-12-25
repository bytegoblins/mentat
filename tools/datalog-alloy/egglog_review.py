"""Replay the negative controls in Python and write a standalone HTML evidence file."""
import argparse
from collections import Counter
from hashlib import sha256
from html import escape
from itertools import product
import json
import re
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]


def require(ok, message):
    if not ok:
        raise ValueError(message)


def connected(edges):
    """Return pairs in the same component, including each supplied endpoint."""
    groups = {}
    for a, b in edges:
        group = groups.get(a, {a}) | groups.get(b, {b})
        for node in group:
            groups[node] = group
    return {(x, y) for x in groups for y in groups[x]}


def replay(model, name, witness):
    raw = witness["fields"]
    # Only App's child slots are owned by a non-singleton signature.
    def rows(field):
        return {tuple(t if field in ("first", "second") else t[1:]) for t in raw[field]}

    def values(field):
        return {v for v, in rows(field)}

    def single(field):
        value, = values(field)
        return value

    def equal(edges):
        atoms = {a for entries in witness["atoms"].values() for a in entries}
        return connected(edges | {(a, a) for a in atoms})

    def hit(eq, restrict=None):
        def expand(s):
            return {y for x, y in eq if x in s and (restrict is None or x in restrict)}
        return expand(values("p")) & expand(values("q"))

    def check(test, description):
        require(test, f"{model}/{name} did not reproduce")
        return description

    if model in ("congruence", "saturation"):
        def congruence(r):
            extra = set()
            for op in ("f", "g") if "g" in raw else ("f",):
                f = dict(rows(op))
                extra |= {(f[a], f[b]) for a, b in r if a in f and b in f}
            return equal(r | extra)

        r = equal(rows("links"))
        if name == "Overmerge":
            atoms = witness["atoms"]["this/Term"]
            alt = rows("alternative")
            full = set(product(atoms, repeat=2))
            return check(alt < full and congruence(alt | r) & full == alt,
                         "A closed partition excludes a pair that the universal partition includes.")
        first = congruence(r)
        if name == "MissParent":
            return check(congruence(first) - first, "A second pass discovers a missing parent pair.")
        def fire(eq):
            return {(x, single("k")) for x in hit(eq)}
        if name == "RebuildIsEnough":
            return check(not fire(r) - r and first == congruence(first) and fire(first) - first,
                         "A stable function index still enables a new rule consequence.")
        if name == "BudgetImpliesDone":
            after = equal(first | fire(r))
            return check((congruence(after) | fire(after)) - after, "Work remains after one round.")
    if model == "forest" and name == "WrongAttachment":
        parent = dict(rows("parent"))
        a, b = single("a"), single("b")
        parent[a] = b
        return check(equal(set(parent.items())) != equal(rows("links") | {(a, b)}),
                     "Reparenting the endpoint breaks previous connectivity.")
    if model == "permissions":
        if name == "MaxMeansUnion":
            bits = {"Read$0": 1, "Write$0": 2, "Execute$0": 4}
            a, b = (sum(bits[v] for v in values(k)) for k in ("a", "b"))
            return check(max(a, b) != (a | b), f"max({a}, {b}) = {max(a,b)} but bitwise union = {a|b}.")
        if name == "NoInheritance":
            grants = rows("grants")
            inherited = {(u, r) for u, v in rows("inherits") for w, r in grants if v == w}
            return check(inherited - grants, "A direct grant must also reach an inheriting user.")
    if model == "intervals":
        a, b, c, d = (int(single(k)) for k in ("lo", "hi", "lo2", "hi2"))
        s = set(range(a, b + 1)) & set(range(c, d + 1))
        if name == "EndpointsSuffice":
            return check(0 in s and min(s) < 0 < max(s), f"Both endpoints are nonzero in {sorted(s)}.")
        if name == "SkipEmptyTest":
            return check(not s and a <= b and c <= d and (max(a,c) > 0 or min(b,d) < 0),
                         "Two individually valid intervals have no common value.")
        if name == "UnguardedRewrite":
            return check(0 in s, "At zero, x/x has no value while 1 is defined.")
    if model == "matching":
        endpoints = {single("a"), single("b")}
        old = equal(rows("links"))
        new = equal(old | set(product(endpoints, repeat=2)))
        if name == "EndpointsOnly":
            return check(hit(new) - (hit(old) | hit(new, endpoints)),
                         "Rechecking only linked IDs misses an alias of an endpoint.")
        if name == "TupleOnly":
            return check(hit(new) - hit(old), "A new join result appears without inserting tuples.")
        if name == "PrematureDone":
            return check(not hit(old) and hit(new), "An empty old join becomes nonempty.")
    if model == "terms":
        l, r = dict(rows("first")), dict(rows("second"))
        start = equal(rows("links"))
        pairs = set(product(l, repeat=2))
        after = equal(start | {(a,b) for a,b in pairs if (l[a],l[b]) in start and (r[a],r[b]) in start})
        if name == "FirstOnly":
            return check(any((l[a],l[b]) in start for a,b in pairs - after),
                         "The first child agrees but the parents are distinct.")
        if name == "Backwards":
            return check(any((l[a],l[b]) not in start for a,b in pairs & start),
                         "Equal parents need not have equal children.")
        if name == "NoClassCycles":
            return check(after & (rows("first") | rows("second")),
                         "A parent shares a class with its own child.")
    if model == "extraction":
        root = single("root")
        leaves = values("leaf")
        nodes = rows("nodes")
        if name == "PreferSelf":
            l, r = dict(rows("l"))[root], dict(rows("r"))[root]
            return check(root in leaves and (root,l,r) in nodes and root in (l,r),
                         "A finite leaf is available but the chosen child is the root.")
        def costs(x, depth):
            out = {1} if x in leaves else set()
            if depth:
                for p, a, b in nodes:
                    if p == x:
                        out.update(1+i+j for i in costs(a,depth-1) for j in costs(b,depth-1))
            return out
        score = int(dict(rows("score"))[root])
        all_costs = costs(root, 2)
        if name == "StopEarly":
            return check(score in all_costs and not costs(root, 1), "One expansion misses a finite tree.")
        if name == "AnyWitnessOptimal":
            return check(score in all_costs and min(all_costs) < score,
                         f"A witness costs {score}. A cheaper tree costs {min(all_costs)}.")
    if model == "history":
        b,c,d = "B$0","C$0","D$0"
        before = rows("links")
        one = before - {(b,c),(c,b)}
        two = one - {(d,c),(c,d)}
        if name == "ImagesNeverSplit":
            f = dict(rows("f"))
            return check(any(f[x] != f[y] for x,y in equal(one) - equal(two)),
                         "The second cut separates function results as well as source IDs.")
        if name == "UndoBoth":
            return check(equal(one) != equal(before), "Undoing one cut does not restore both links.")
    if model == "retraction":
        a,b,c,d = (single(k) for k in "abcd")
        links = rows("original")
        removed = {(a,b),(b,a)}
        old, new = equal(links), equal(links - removed)
        if name == "DropPairOnly":
            return check(old - removed != new, "Editing just one pair leaves the wrong partition.")
        if name == "KeepOld":
            return check(old != new, "A deletion separates previously connected identities.")
        if name in ("IgnoreIdentity","LeakOnRefusal"):
            trial = equal(links | {(c,d)})
            return check(not old & rows("edge") and trial & rows("edge") and trial != old,
                         "A union makes an unchanged friendship a forbidden self-loop.")
    if model == "scopes":
        before = equal(rows("ref"))
        after = equal(before | {(single("a"),single("b"))})
        if name == "SharedNullIdentity":
            absent = values("rows") - set(dict(rows("ref")))
            return check(set(product(absent,repeat=2)) - before, "Two absent targets cannot identify their owners.")
        if name == "RefuseAll":
            return check(single("action") == "Commit$0" and not rows("friend") & after and after != before,
                         "The caller requests a valid, observable change.")
        if name == "LeakAfterAbort":
            return check(single("action") == "Abort$0" and after != before,
                         "The tentative partition differs from the pre-abort snapshot.")
    if model == "pokedex":
        if name == "GroupIdentity":
            groups = rows("groups")
            share = {(a,b) for a,g in groups for b,h in groups if g == h}
            return check(any((a,c) not in share for a,b in share for x,c in share if x == b),
                         "Two shared groups can form a chain without connecting the endpoints directly.")
        version = single("version")
        natural = {m for v,m,l in rows("levels") if v == version and int(l) > 0}
        machine = {m for v,m in rows("teaches") if v == version}
        if name == "MixLevels":
            return check(natural & machine, "Including a machine marker lowers the minimum to zero.")
        if name == "ForgetVersion":
            return check((natural - machine) & {m for _,m in rows("teaches")},
                         "The machine is available in a different version.")
    raise ValueError(f"unreviewed control {model}/{name}")



TOPICS = {
    "congruence": "Do we infer exactly the justified equalities?",
    "forest": "Does a forest preserve the same partition?",
    "matching": "Can a union enable a join without new rows?",
    "saturation": "When is it safe to stop applying rules?",
    "terms": "What can be shared or cyclic?",
    "extraction": "Which finite tree has minimum cost?",
    "permissions": "Does a lawful merge retain all rights?",
    "intervals": "When is x/x equal to one?",
    "retraction": "Which links survive a deletion?",
    "history": "What does undo restore after two cuts?",
    "scopes": "Can an equality turn a friendship into a self-loop?",
    "pokedex": "Which Pokémon queries can combine evidence?",
}


def panel(model, result, totals):
    path = HERE / "egglog" / f"{model}.als"
    src = path.read_text()
    require(sha256(path.read_bytes()).hexdigest() == result["sha256"], f"stale source {path}")
    commands = re.findall(r"^(?:run|check) .*? expect [01]$", src, re.M | re.S)
    require(commands == [r["command"] for r in result["commands"]], f"command drift in {model}")
    items = []
    seen = set()
    for row in result["commands"]:
        cmd, status = row["command"], row["status"]
        kind, name = cmd.split()[:2]
        require(status == ("SAT" if cmd.endswith(" expect 1") else "UNSAT"), cmd)
        key = "example" if kind == "run" else "control" if status == "SAT" else "bounded"
        totals[key] += 1
        message = ""
        detail = ""
        if status == "SAT":
            seen.add(name)
            witness = result["witnesses"][name]
            if kind == "check":
                message = "<p>Replayed in Python · " + escape(replay(model, name, witness)) + "</p>"
            tuples = []
            for field, entries in witness["fields"].items():
                data = ", ".join(" → ".join(t) for t in entries) or "∅"
                tuples.append(f"{field:12} {data}")
            detail = "<pre>" + escape("\n".join(tuples)) + "</pre>"
        else:
            detail = "<p>No counterexample in this scope. Inspect the assumptions in the source.</p>"
        items.append(f'<details id="{model}-{name}"><summary><b class="{key}">{status} · {key}</b>'
                     f'{escape(cmd)}</summary>{message}{detail}</details>')
    require(seen == set(result["witnesses"]), f"unexpected witness in {model}")
    return f"""<section id="{model}"><a href="#index">↑ Index</a>
    <small>{model}.als · {result['elapsed_seconds']} s</small><h2>{TOPICS[model]}</h2>
    <details><summary>Read the Alloy model</summary><pre>{escape(src)}</pre>
    <small>SHA-256 {result["sha256"]}</small></details>{''.join(items)}</section>"""


PAGE = """<!doctype html><html lang="en"><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Egglog semantics · Alloy review</title>
<style>
*{box-sizing:border-box}body{margin:auto;max-width:1020px;padding:4vw;background:#f6f5ef;color:#152d32;
font:17px/1.52 system-ui,sans-serif}h1,h2{font-family:Georgia,serif;line-height:1.15}
h1{font-size:clamp(2.5rem,6vw,4.2rem);margin:.25em 0}h2{font-size:1.7rem}
p{max-width:76ch}small{font:14px monospace;overflow-wrap:anywhere}
section,article{background:white;border:1px solid #d2deda;border-radius:12px;margin:24px 0;padding:clamp(14px,3vw,32px)}
a{color:#00635f}section>a{float:right}nav{display:flex;flex-wrap:wrap;gap:10px}
nav a{padding:4px 10px;background:#e1ede7;border-radius:5px;text-decoration:none}
details{border-top:1px solid #d2deda;padding:.7em 0;overflow-wrap:anywhere}
summary{cursor:pointer;font:15px/1.6 monospace}summary:hover{background:#f4f6f5}
summary b{display:inline-block;min-width:170px}.example{color:#235581}.bounded{color:#006151}.control{color:#984413}
pre{overflow:auto;background:#122e33;color:#def3eb;border-radius:8px;font:14px/1.6 monospace;padding:16px}
.grid{display:grid;gap:12px;grid-template-columns:repeat(auto-fit,minmax(180px,1fr))}
.grid div{border-left:3px solid currentColor;padding-left:14px}.grid strong{display:block;font-size:2rem}
</style><body>"""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("results", type=Path, help="results.json or previous standalone HTML")
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    source = args.results.read_text()
    marker = '<script type="application/json" id="evidence">'
    if source.startswith("<!doctype html>"):
        source = source.split(marker, 1)[1].split("</script>", 1)[0]
    run = json.loads(source)
    require(set(run["models"]) == set(TOPICS), "need a complete run")
    for p, digest in run["sources"].items():
        require(sha256((ROOT / p).read_bytes()).hexdigest() == digest, f"stale runner {p}")
    totals = Counter()
    panels = "".join(panel(n, run["models"][n], totals) for n in TOPICS)
    nav = "".join(f'<a href="#{n}">{n}</a>' for n in TOPICS)
    payload = json.dumps(run, ensure_ascii=True).replace("<", "\\u003c")
    html = PAGE + f"""
    <small>MENTAT / RESEARCH &nbsp; · &nbsp; ALLOY {escape(run['alloy'])} / {escape(run['solver'])}</small>
    <h1>When should two terms<br>be equal?</h1>
    <p>Inspect the assumptions behind {sum(totals.values())} bounded commands. The checks concern
    proposed semantics. They make no claim about a production Rust implementation.</p>
    <div class="grid">
    <div class="example"><strong>{totals['example']}</strong>Reachable examples</div>
    <div class="bounded"><strong>{totals['bounded']}</strong>No counterexample in scope</div>
    <div class="control"><strong>{totals['control']}</strong>Faulty claims refuted and replayed</div></div>
    <article><h2>Start with one missed merge</h2>
    <pre> a ──f──▶ x ──g──▶ p     Input      {{a,b}}  {{x}} {{y}}  {{p}} {{q}}
 ≡                       Pass 1     {{a,b}}  {{x,y}}    {{p}} {{q}}
 b ──f──▶ y ──g──▶ q     Pass 2     {{a,b}}  {{x,y}}    {{p,q}}</pre>
    <p>A first pass learns x ≡ y. Only the next synchronous pass sees that g must also
    return equivalent results. In <a href="#congruence-MissParent">MissParent</a>,
    expand the witness and follow the two f edges, then the two g edges. Compare
    <a href="#congruence-Overmerge">Overmerge</a>. Joining every class satisfies closure,
    but introduces unsupported equalities.</p>
    <h2>Try it on the Pokédex</h2>
    <pre>Eevee ── ground ── Pikachu ── fairy ── Clefairy
  └────────────── no direct shared group ─────────┘</pre>
    <p>Sharing a group is not transitive. Read <a href="#pokedex-GroupIdentity">GroupIdentity</a>
    and <a href="#pokedex-MixLevels">MixLevels</a> before choosing what to merge.
    Open the case study below for an example on the repository dataset.</p>
    <details><summary>Pikachu in Scarlet/Violet · current Datalog and proposed syntax</summary>
    <p>Observed on the lite Pokédex snapshot. Thunderbolt has a level-up row at 36 and
    a machine row at 0. Keep the method until after filtering. The existing minimum
    merge gives 36. A minimum across both methods would give 0.</p>
    <pre>% Current Datalog over the pikachu_move helper
.rel earliest(n: text, level: int) key n merge min(level)
earliest(N,L) :- pikachu_move(N, "level-up", L).
both(N) :- pikachu_move(N,"level-up",_), pikachu_move(N,machine,_).</pre>
    <p>The conjunction returned eight moves. If many queries need different
    combinations, collect methods once per key. This sketch assumes a completed
    set and proposed set operations, unavailable in the current parser.</p>
    <pre>% Proposal only
.rel routes(n: text, how: set&lt;text&gt;) key n merge union(how)
routes(N, {{H}}) :- pikachu_move(N,H,_).
both(N) :- routes(N,S), contains_all(S, {{"level-up","machine"}}).</pre>
    <p>This helper fixes Pokémon and version. In a general rule include both in
    the key. A method set loses levels. Keep the original facts for questions
    involving levels or individual records.</p></details></article>
    <h2 id="index">Review by model</h2><nav>{nav}</nav>
    <p>Open a command for its result. SAT for a run means an example exists. SAT for a check
    here means a deliberately false assertion has a counterexample. Witness rows name the
    owning atom first. Empty fields are shown as ∅. Labels are local to one instance.
    UNSAT excludes a counterexample only within the stated bounds. Python replay checks the
    failure symptom on each SAT check. It cannot independently confirm UNSAT.</p>
    {panels}
    <small>Working tree on {escape(run['revision'])}. Exact model hashes are under each source.
    Machine-readable inputs, atoms and results are embedded in this page.</small>
    {marker}{payload}</script></body></html>"""
    args.output.write_text(html)
    print(dict(totals), args.output)


if __name__ == "__main__":
    main()
