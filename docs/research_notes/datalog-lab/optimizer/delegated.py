"""D1.3. Compare delegated and fixed-order joins on SQLite and Turso."""
import argparse
from collections import Counter
from hashlib import sha256
import json
from math import prod
from pathlib import Path
import platform
import re
from statistics import median
import subprocess
from time import perf_counter_ns

from baseline import ROOT, RULE, ORDERS, fixture
from joins import memo

HERE = Path(__file__).resolve().parent
BINARY = ROOT / "target/optimizer-lab/release/optimizer-sql"
NAMES = tuple(a.table for a in RULE.body)
STATS = "SELECT tbl || ':' || coalesce(idx,'-') || ':' || stat FROM sqlite_stat1 ORDER BY tbl,idx"


def require(condition, detail):
    if not condition:
        raise ValueError(detail)


class Runner:
    def __init__(self, process):
        self.process = process

    def ask(self, action, sql="", **args):
        print(json.dumps(dict(action=action, sql=sql, **args)), file=self.process.stdin, flush=True)
        line = self.process.stdout.readline()
        require(line, f"runner exited in {action}: {sql[:160]}")
        return json.loads(line)

    def load(self, facts):
        self.ask("execute", """
            CREATE TABLE seed(c0 INTEGER PRIMARY KEY);
            CREATE TABLE road(c0 INTEGER NOT NULL, c1 INTEGER NOT NULL, PRIMARY KEY(c0,c1));
            CREATE TABLE tag(c0 INTEGER NOT NULL, c1 INTEGER NOT NULL, PRIMARY KEY(c0,c1));
            BEGIN;
        """)
        for name in NAMES:
            rows = facts[name]
            for i in range(0, len(rows), 250):
                batch = ",".join("(" + ",".join(map(str, row)) + ")" for row in rows[i:i+250])
                self.ask("execute", f"INSERT INTO {name} VALUES {batch}")
        self.ask("execute", "COMMIT")

    def count(self, order):
        tables = " CROSS JOIN ".join(f"{NAMES[i]} AS a{i}" for i in order)
        tests = [f"a{i}.c0 = a{order[0]}.c0" for i in order[1:]]
        where = " WHERE " + " AND ".join(tests) if tests else ""
        value, = self.ask("strings", f"SELECT CAST(count(*) AS TEXT) FROM {tables}{where}")
        return int(value)


def queries():
    # Same predicates, aliases and projection. Only join order and freedom vary.
    forced = {name: RULE.sql(order) for name, order in ORDERS.items()}
    return {"native": forced["roads"].replace(" CROSS JOIN ", ", "), **forced}


def order_of(plan):
    # Only interpret a simple sequence of three nested scans/lookups. Preserve
    # the raw details for other plans, including hash joins and materializations.
    aliases = []
    for detail in plan:
        if re.search(r"HASH JOIN|MATERIALIZE|SUBQUERY|CO-ROUTINE|MULTI-INDEX", detail, re.I):
            return None
        if re.match(r"^(SCAN|SEARCH) ", detail):
            alias = re.search(r"\ba([012])\b", detail)
            if not alias:
                return None
            aliases.append(int(alias[1]))
    return tuple(aliases) if sorted(aliases) == [0, 1, 2] else None


def schedule(repeats):
    names = list(queries())
    for i in range(repeats):
        shift = i % len(names)
        yield names[shift:] + names[:shift]


def campaign(db, facts, repeats):
    # Compare the memo with greedy on the same pinned frontier. The backend
    # alone may choose a different first table in the native arm.
    start = perf_counter_ns()
    greedy = RULE.greedy()
    greedy_ns = perf_counter_ns() - start
    counts = {}

    def size(group):
        order = sorted(group)
        counts[tuple(order)] = db.count(order)
        return counts[tuple(order)]

    start = perf_counter_ns()
    score, exact, states = memo(RULE, size)
    oracle_ns = perf_counter_ns() - start
    counts[1, 2] = db.count((1, 2))
    for i in range(3):
        counts[i,] = db.count((i,))
    # Independent cardinality check for each subset using per-key multiplicities.
    freq = [Counter(row[0] for row in facts[t]) for t in NAMES]
    for group, count in counts.items():
        keys = set.intersection(*(set(freq[i]) for i in group))
        require(count == sum(prod(freq[i][k] for i in group) for k in keys), (group, count))
    require(score == min(counts[0, 1], counts[0, 2]) + counts[0, 1, 2], "bad memo score")

    arms = {}
    sqls = queries()
    for name, sql in sqls.items():
        plan = db.ask("plan", sql)
        order = order_of(plan)
        honored = None if name == "native" else order == ORDERS[name]
        prefix = counts[tuple(sorted(order[:2]))] if order else None
        arms[name] = dict(plan=plan, order=order, forced_honored=honored,
                          logical_prefix_rows=prefix, samples_ns=[])
        db.ask("run", sql)  # Warm-up on each arm, also checked.
    for iteration in schedule(repeats):
        for name in iteration:
            run = db.ask("run", sqls[name])
            arm = arms[name]
            arm["samples_ns"].append([run["prepare_ns"], run["execute_ns"]])
            require(arm.setdefault("counters", run["counters"]) == run["counters"],
                    ("unstable work counters", name, run))
    for name, arm in arms.items():
        require(db.ask("plan", sqls[name]) == arm["plan"], ("plan changed", name))
        times = arm["samples_ns"]
        arm["median_prepare_us"] = median(t[0] for t in times) / 1000
        arm["median_execute_us"] = median(t[1] for t in times) / 1000
        arm["median_total_us"] = median(sum(t) for t in times) / 1000

    def arm_for(order):
        name = next(k for k, v in ORDERS.items() if v == order)
        require(arms[name]["forced_honored"], ("unverified forced order", name, arms[name]["plan"]))
        return name

    return dict(arms=arms, greedy=arm_for(greedy), memo=arm_for(exact),
                memo_score=score, memo_states=states, greedy_ns=greedy_ns,
                exact_with_counts_and_ipc_ns=oracle_ns,
                counts={"+".join(NAMES[i] for i in group): n for group, n in counts.items()})


def matched_skew(hot, n, miss):
    """Equal frequency distributions, different frequent keys. Seed is always 1."""
    facts = {"seed": [(1,)]}
    for table in ("road", "tag"):
        frequent = 1 if table == hot else 2
        rows = [(frequent, i) for i in range(1, n // 2 + 1)]
        singles = [(i + 2, i) for i in range(1, n - len(rows) + 1)]
        if table != hot and not miss:
            singles[0] = (1, 1)
        facts[table] = rows + singles
    return facts


def benchmark(backend, hot, n, miss, repeats, matched=False):
    facts = (matched_skew if matched else fixture)(hot, n, miss)
    fanout = n // 2 if matched else n
    expected = [] if miss else [(i, 1) if hot == "road" else (1, i) for i in range(1, fanout + 1)]
    with subprocess.Popen([BINARY, backend], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          text=True) as process:
        db = Runner(process)
        db.load(facts)
        db.ask("expect", rows=expected)
        require(db.ask("strings", "SELECT name FROM sqlite_schema WHERE name='sqlite_stat1'") == [],
                "unexpected initial statistics")
        before = campaign(db, facts, repeats)
        start = perf_counter_ns()
        db.ask("execute", "ANALYZE")
        analyze_ns = perf_counter_ns() - start
        stats = db.ask("strings", STATS)
        require({s.split(':')[0] for s in stats} >= {"tag", "road"}, stats)
        after = campaign(db, facts, repeats)
        require(before["counts"] == after["counts"], "logical counts changed")
        process.stdin.close()
        require(process.wait(timeout=10) == 0, backend)
    return dict(backend=backend, matched=matched, hot=hot, miss=miss, output=len(expected), before=before,
                analyze_with_ipc_ns=analyze_ns, stat1=stats, after=after)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rows", type=int, default=3000)
    parser.add_argument("--repeats", type=int, default=12)
    parser.add_argument("--backend", choices=("sqlite", "turso", "both"), default="both")
    args = parser.parse_args()
    if not 4 <= args.rows <= 20000 or not 3 <= args.repeats <= 60 or args.repeats % 3:
        parser.error("use 4–20000 rows and a multiple of three repeats between 3 and 60")
    engines = ("sqlite", "turso") if args.backend == "both" else (args.backend,)
    cases = [benchmark(engine, hot, args.rows, miss, args.repeats, matched)
             for engine in engines for matched in (False, True)
             for miss in (False, True) for hot in ("road", "tag")]
    if len(engines) == 2:
        for a, b in zip(cases[:8], cases[8:], strict=True):
            require(a["before"]["counts"] == b["before"]["counts"], "backend counts differ")
    print(json.dumps(dict(sql=queries(), rows=args.rows, repeats=args.repeats, cases=cases,
                          runner_sha256=sha256(BINARY.read_bytes()).hexdigest(),
                          lock_sha256=sha256((HERE / "sql-runner/Cargo.lock").read_bytes()).hexdigest(),
                          platform=platform.platform()), indent=2))


if __name__ == "__main__":
    main()
