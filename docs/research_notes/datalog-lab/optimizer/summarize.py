"""Print the two D1.3 tables from one delegated.py report."""
import json
from pathlib import Path
from statistics import median
import sys


def combine(runs):
    """Reject plan or work drift. Keep per-process medians and omit individual samples."""
    first = runs[0]
    for run in runs[1:]:
        for key in first.keys() - {"cases"}:
            if run[key] != first[key]:
                raise ValueError(f"different {key}")
    for cases in zip(*(run["cases"] for run in runs), strict=True):
        for key in cases[0].keys() - {"before", "after", "analyze_with_ipc_ns"}:
            if any(c[key] != cases[0][key] for c in cases):
                raise ValueError(f"different {key}")
        cases[0]["analyze_with_ipc_ns"] = [c["analyze_with_ipc_ns"] for c in cases]
        for phase in ("before", "after"):
            stages = [case[phase] for case in cases]
            base = stages[0]
            for key in ("greedy", "memo", "counts", "memo_score", "memo_states"):
                if any(s[key] != base[key] for s in stages):
                    raise ValueError(f"different {key}")
            for key in ("exact_with_counts_and_ipc_ns", "greedy_ns"):
                base[key] = [s[key] for s in stages]
            for name, arm in base["arms"].items():
                trials = [s["arms"][name] for s in stages]
                for key in ("plan", "counters", "order", "forced_honored", "logical_prefix_rows"):
                    if any(t[key] != arm[key] for t in trials):
                        raise ValueError(f"different {key} for {name}")
                del arm["samples_ns"]
                for metric in ("median_prepare_us", "median_execute_us", "median_total_us"):
                    values = [t[metric] for t in trials]
                    arm["runs_" + metric] = values
                    arm[metric] = median(values)
    first["campaigns"] = len(runs)
    return first


def show(report):
    print("Median prepare + execute (microseconds). S = seed, R = road, T = tag.")
    print("engine  stats   skew     hot   case  order   native  greedy    memo   prefix   steps")
    for case in report["cases"]:
        for phase in ("before", "after"):
            stage = case[phase]
            arms = stage["arms"]
            native = arms["native"]
            order = "".join("SRT"[i] for i in native["order"]) if native["order"] else "?"
            label = "matched" if case["matched"] else "unequal"
            mode = "miss" if case["miss"] else "hit"
            times = [arms[k]["median_total_us"] for k in ("native", stage["greedy"], stage["memo"])]
            prefix = native["logical_prefix_rows"]
            print(f"{case['backend']:7} {phase:7} {label:8} {case['hot']:5} {mode:5} {order:5}"
                  + "".join(f"{v:8.1f}" for v in times)
                  + f"{str(prefix):>9} {native['counters']['vm_steps']:7}")
    print("\nDelegated plan changes")
    for case in report["cases"]:
        before, after = (case[p]["arms"]["native"]["plan"] for p in ("before", "after"))
        print(case["backend"], case["hot"], "miss" if case["miss"] else "hit",
              case["stat1"], before, "→", after if before != after else "same")


if __name__ == "__main__":
    reports = [json.loads(Path(p).read_text()) for p in sys.argv[1:]]
    if len(reports) > 1:
        print(json.dumps(combine(reports), indent=2))
    else:
        show(reports[0])
