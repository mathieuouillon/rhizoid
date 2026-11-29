"""Fails when a benchmark got slower, from several runs of a base and of a head
on one machine, alternating (`tools/bench-compare.sh`):

    python crates/rhizoid-io/benches/regressions.py RESULTS [--threshold 0.15]

RESULTS holds criterion's directories `base-1`, `head-1`, `base-2`, … A
benchmark is slower when the median of its means is, by more than the
threshold, and its fastest head run is slower than its slowest base run: a
busy moment of the machine makes one run slow, not all of them.
"""

import argparse
import json
import os
import statistics
import sys


def means(results):
    """{benchmark: {"base": [nanoseconds, …], "head": […]}}"""
    out = {}
    for run in sorted(os.listdir(results)):
        name = run.rpartition("-")[0]
        top = os.path.join(results, run)
        for root, _, files in os.walk(top):
            if os.path.basename(root) == "new" and "estimates.json" in files:
                bench = os.path.relpath(os.path.dirname(root), top).replace(os.sep, "/")
                with open(os.path.join(root, "estimates.json"), encoding="utf-8") as f:
                    mean = json.load(f)["mean"]["point_estimate"]
                out.setdefault(bench, {}).setdefault(name, []).append(mean)
    return out


def main():
    p = argparse.ArgumentParser()
    p.add_argument("results")
    p.add_argument("--threshold", type=float, default=0.15)
    a = p.parse_args()
    slower = []
    print("| benchmark | base (ms) | head (ms) | change |\n|---|---:|---:|---:|")
    compared = 0
    for bench, runs in sorted(means(a.results).items()):
        base, head = runs.get("base"), runs.get("head")
        if not base or not head:
            print(f"| {bench} | | | only one has it |")
            continue
        compared += 1
        b, h = statistics.median(base), statistics.median(head)
        change = h / b - 1
        flag = ""
        if change > a.threshold and min(head) > max(base):
            slower.append(bench)
            flag = " ⚠"
        print(f"| {bench} | {b / 1e6:.4f} | {h / 1e6:.4f} | {change:+.1%}{flag} |")
    if not compared:
        sys.exit("nothing to compare")
    if slower:
        print(f"\n{len(slower)} benchmark(s) slower by more than {a.threshold:.0%}: {', '.join(slower)}")
        sys.exit(1)


if __name__ == "__main__":
    main()
