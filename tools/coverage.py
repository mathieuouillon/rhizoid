"""Line coverage per crate, from `cargo llvm-cov report --json --summary-only`:
a Markdown table on the standard output, and the badge the README shows
(https://shields.io/badges/endpoint-badge).

    python tools/coverage.py coverage.json --badge badge.json
"""

import argparse
import json
import re

# The least percentage for each color.
COLORS = [(90, "brightgreen"), (80, "green"), (70, "yellowgreen"), (60, "yellow"), (0, "red")]


def main():
    p = argparse.ArgumentParser()
    p.add_argument("report")
    p.add_argument("--badge")
    a = p.parse_args()
    with open(a.report, encoding="utf-8") as f:
        data = json.load(f)["data"][0]
    crates = {}
    for file in data["files"]:
        m = re.search(r"crates[/\\]([^/\\]+)[/\\]", file["filename"])
        lines = file["summary"]["lines"]
        total = crates.setdefault(m.group(1) if m else "other", [0, 0])
        total[0] += lines["covered"]
        total[1] += lines["count"]
    lines = data["totals"]["lines"]
    percent = 100 * lines["covered"] / lines["count"]
    print("### Line coverage\n\n| Crate | Lines | Covered |\n|---|---:|---:|")
    for name, (covered, count) in sorted(crates.items()):
        print(f"| `{name}` | {count} | {100 * covered / max(count, 1):.1f} % |")
    print(f"| **All** | **{lines['count']}** | **{percent:.1f} %** |")
    if a.badge:
        badge = {
            "schemaVersion": 1,
            "label": "coverage",
            "message": f"{percent:.1f}%",
            "color": next(color for least, color in COLORS if percent >= least),
        }
        with open(a.badge, "w", encoding="utf-8") as f:
            json.dump(badge, f)


if __name__ == "__main__":
    main()
