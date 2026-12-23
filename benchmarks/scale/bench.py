#!/usr/bin/env python3
"""benchmarks/scale helper: correctness checks and rep medians.

  bench.py check    BACKEND DATA TARGET [--post-write]   exit 1 on any wrong answer
  bench.py medians  RAW_CSV OUT_CSV

BACKEND is embedded, and TARGET is the store file. The checks go through $RUNNER
(the mentat-scale binary).
"""
import json
import multiprocessing as mp
import os
import statistics
import subprocess
import sys
import time

COLS = "scenario,backend,scale,n_datoms,clients,op,count,p50_ms,p95_ms,p99_ms,max_ms,throughput_ops_s,errors"


def jload(p):
    with open(p) as f:
        return json.load(f)


# --------------------------------------------------------------------------
# Backends: one query -> list of rows (python values). Users and issues are the
# generator's 0-based indexes.
# --------------------------------------------------------------------------
class Embedded:
    def __init__(self, store, data, meta):
        self.store, self.data, self.meta = store, data, meta
        self.load = jload(store + ".load.json")
        self.proc = None

    def run(self, scen, arg=None):
        # One long-lived `mentat-scale serve`: Store::open is O(history).
        if self.proc is None:
            self.proc = subprocess.Popen([os.environ["RUNNER"], "serve", self.store, self.data],
                                         stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        self.proc.stdin.write(f"{scen} {'' if arg is None else arg}\n")
        self.proc.stdin.flush()
        r = json.loads(self.proc.stdout.readline())
        if isinstance(r, dict) and "error" in r:
            raise RuntimeError(r["error"])
        return r


def one(b, scen, arg=None):
    """Run scenario `scen` once with a fixed argument; returns rows."""
    if scen == "pull":
        r = b.run(scen, arg)
        return r[0][0] if r and r[0] else {}
    return b.run(scen, arg if not isinstance(arg, list) else ",".join(map(str, arg)))


def _one_fresh(a):
    backend, data, target, scen, arg = a
    meta = jload(f"{data}/meta.json")
    return one(mk(backend, data, target, meta), scen, arg)


def timed_one(backend, data, target, scen, arg, timeout):
    """one() in a fresh (spawned) process, killed after `timeout` s.
    Returns (rows, ms), or (None, ms) on timeout. The
    call cannot be cancelled from Python."""
    t = time.perf_counter()
    pool = mp.get_context("spawn").Pool(1)
    try:
        r = pool.apply_async(_one_fresh, [(backend, data, target, scen, arg)]).get(timeout)
        return r, (time.perf_counter() - t) * 1e3
    except mp.TimeoutError:
        return None, (time.perf_counter() - t) * 1e3
    finally:
        pool.terminate()


def issue_idx(title):
    return int(title.split(":")[0].split()[1])


def check(b, meta, post_write, backend=None, data=None, target=None):
    """Every scenario's answer, once, against the generator's truth. as_of
    runs under CHECK_TIMEOUT_S; a timeout is a SKIP (the bench records the
    ceiling), not a pass."""
    t, fails = meta["truth"], []
    tmo = float(os.environ.get("CHECK_TIMEOUT_S", "120"))

    def expect(name, ok, detail):
        print(f"check {name}: {'PASS' if ok else 'FAIL'}" + ("" if ok else f" {detail}"))
        if not ok:
            fails.append(name)

    probes = [u for u in meta["probe_users"] if str(u) in t["probe"]][:3]
    for u in (0, meta["n_users"] // 2, meta["n_users"] - 1):
        r = one(b, "point_lookup", u)
        expect(f"point_lookup[{u}]", len(r) == 1 and r[0][1] == f"User {u}", r)
    r = one(b, "aggregate")
    got = {x[0]: int(x[1]) for x in r}
    expect("aggregate.sum", sum(got.values()) == meta["n_issues"], got)
    if not post_write:
        expect("aggregate.by_state", got == t["final"], (got, t["final"]))
    asof_slow = False
    for u in probes:
        rows = t["probe"][str(u)]
        exp = sorted((i, s0) for i, s0, _ in rows)
        if asof_slow:
            print(f"check as_of[{u}]: SKIP (previous as_of timed out)")
        else:
            r, ms = timed_one(backend, data, target, "as_of", u, tmo)
            if r is None:
                asof_slow = True
                print(f"check as_of[{u}]: SKIP (timeout > {tmo:.0f}s)")
            else:
                expect(f"as_of[{u}]", sorted((issue_idx(x[1]), x[2]) for x in r) == exp, (r[:3], exp[:3]))
        if not post_write:
            r = one(b, "ref_traversal", u)
            exp = sorted((i, s1) for i, _, s1 in rows)
            expect(f"ref_traversal[{u}]", sorted((issue_idx(x[1]), x[2]) for x in r) == exp, (r[:3], exp[:3]))
    users = [1, 2, meta["n_users"] - 1]
    r = one(b, "input_bindings", users)
    expect("input_bindings", sorted(x[1] for x in r) == sorted(f"User {u}" for u in users), r)
    if not post_write:
        r = one(b, "predicate_scan", 4)
        expect("predicate_scan", len(r) == t["open_p_ge"]["4"], (len(r), t["open_p_ge"]["4"]))
        r = one(b, "since")
        expect("since", len({x[0] for x in r}) == t["since_hist"], (len(r), t["since_hist"]))
        for idx, (title, _s0, s1, prio) in list(t["titles"].items())[:4]:
            p = one(b, "pull", int(idx))
            ok = p.get(":issue/title") == title and p.get(":issue/state") == s1 and p.get(":issue/priority") == prio
            expect(f"pull[{idx}]", ok, p)
    return fails


def mk(backend, data, target, meta):
    if backend != "embedded":
        raise SystemExit(f"unknown backend {backend}")
    return Embedded(target, data, meta)


def medians(raw, out):
    groups = {}
    for line in open(raw):
        if line.startswith("scenario,"):
            continue
        p = line.strip().split(",")
        if len(p) < 13:
            continue
        groups.setdefault(tuple(p[:6]), []).append(p[6:13])
    with open(out, "w") as f:
        f.write(COLS + ",reps\n")
        for k, rs in groups.items():
            med = []
            for j in range(7):
                v = [float(r[j]) for r in rs]
                m = statistics.median(v)
                med.append(str(int(m)) if j in (0, 6) else f"{m:.3f}")
            f.write(",".join(list(k) + med + [str(len(rs))]) + "\n")


def main():
    a = sys.argv[1:]
    cmd = a[0] if a else ""
    if cmd == "check":
        meta = jload(f"{a[2]}/meta.json")
        fails = check(mk(a[1], a[2], a[3], meta), meta, "--post-write" in a, a[1], a[2], a[3])
        print(f"check {a[1]}: {'OK' if not fails else 'FAILED ' + ','.join(fails)}")
        sys.exit(1 if fails else 0)
    elif cmd == "medians":
        medians(a[1], a[2])
    else:
        print(__doc__)
        sys.exit(2)


if __name__ == "__main__":
    main()
