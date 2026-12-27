"""Line coverage per crate, from `cargo llvm-cov report --json --summary-only`:
a Markdown table on the standard output, and the badge the README shows
(https://shields.io/badges/endpoint-badge).

    python tools/coverage.py coverage.json --badge badge.json --changed lcov.info

With `--changed` and the report line by line (`cargo llvm-cov report --lcov`),
also the library lines changed since the first parent of `HEAD` that no test
ran: in a pull request's run, whose `HEAD` is its merge into main, all its
changes. The list is for the reviewer and fails nothing. What would make it
wrong (no parent in the checkout, a report of other files) is an error.
"""

import argparse
import json
import re
import subprocess
import sys

# The least percentage for each color.
COLORS = [(90, "brightgreen"), (80, "green"), (70, "yellowgreen"), (60, "yellow"), (0, "red")]

# The most lines listed: a summary past 1 MiB is not shown at all.
MOST = 300


def git(*args):
    """What a git command prints; its failure is ours."""
    done = subprocess.run(["git", *args], check=True, stdout=subprocess.PIPE)
    return done.stdout.decode("utf-8")


def runs_of_lines(lcov):
    """{file: {line: runs}} of an lcov report, the files as git names them."""
    out = {}
    with open(lcov, encoding="utf-8") as f:
        for record in f:
            if record.startswith("SF:"):
                path = record[3:].strip().replace("\\", "/")
                m = re.search(r".*/(crates/[^/]+/src/.*)", path)
                lines = out.setdefault(m.group(1) if m else path, {})
            elif record.startswith("DA:"):
                line, runs = record[3:].split(",")[:2]
                lines[int(line)] = int(runs)
    return out


def changed_lines():
    """{file: [line]} that `HEAD` adds or changes in the crates' sources."""
    out, lines = {}, []
    diff = git(
        "-c", "core.quotePath=false", "diff", "-U0", "--no-color", "--no-ext-diff",
        "--src-prefix=a/", "--dst-prefix=b/", "HEAD^1", "HEAD", "--", "crates/*/src/*.rs",
    )
    for line in diff.split("\n"):
        if line.startswith("+++ b/"):
            lines = out.setdefault(line[len("+++ b/") :], [])
        elif m := re.match(r"@@ -\S+ \+(\d+)(?:,(\d+))? @@", line):
            first, count = int(m.group(1)), int(m.group(2) or 1)
            lines.extend(range(first, first + count))
    return out


def test_modules(source):
    """The lines of the `#[cfg(test)]` modules of a file's lines. Such a module
    ends at the first `}` that starts a line, as rustfmt writes it."""
    out = set()
    test = module = False
    for number, line in enumerate(source, 1):
        if re.match(r"#\[cfg\((all\()?test\b", line):
            test = True
        elif test and not module and not line.startswith("#["):
            module = re.match(r"(pub(\(.*?\))? )?mod \w+ \{$", line) is not None
            test = module
        if module:
            out.add(number)
            if line == "}":
                test = module = False
    return out


def print_changed(lcov):
    """The changed library lines that no test ran, in Markdown."""
    runs = runs_of_lines(lcov)
    if runs.keys().isdisjoint(git("ls-files").split("\n")):
        sys.exit(f"{lcov} names no file of this checkout")
    count, missed, absent = 0, [], []
    for path, lines in changed_lines().items():
        if path not in runs:
            if lines:
                absent.append(path)
            continue
        source = git("show", f"HEAD:{path}").split("\n")
        tests = test_modules(source)
        for line in lines:
            if line in runs[path] and line not in tests:
                count += 1
                if runs[path][line] == 0:
                    missed.append((path, line, source[line - 1]))
    print("\n### Changed library lines that no test runs\n")
    parent = git("rev-parse", "--short", "HEAD^1").strip()
    print(f"{len(missed)} of the {count} lines of code changed since {parent}.")
    if missed:
        print("Lines that only the ROOT and corpus jobs run are listed too: they are not measured.")
        # Four: the code may hold three.
        print("\n````text")
        last = None
        for path, line, code in missed[:MOST]:
            if path != last:
                print(path)
                last = path
            print(f"{line:6}  {code}")
        print("````")
    if len(missed) > MOST:
        print(f"\nAnd {len(missed) - MOST} more: see `lcov.info` in the `coverage` artifact.")
    if absent:
        names = ", ".join(f"`{path}`" for path in absent)
        print(f"\nNot in the report (no code, or not built here): {names}.")


def main():
    p = argparse.ArgumentParser()
    p.add_argument("report")
    p.add_argument("--badge")
    p.add_argument("--changed", metavar="LCOV")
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
    if a.changed:
        print_changed(a.changed)


if __name__ == "__main__":
    main()
