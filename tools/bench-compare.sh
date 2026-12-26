#!/usr/bin/env bash
# Benchmarks a base and this checkout on this machine, alternately, and
# fails on what got slower (crates/rhizoid-io/benches/regressions.py):
#   bench-compare.sh [BASE]
# BASE is a commit or tag; the last tag before HEAD if not given. ROUNDS
# runs of each (3); extra criterion arguments in BENCH_ARGS (a filter).
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
base=${1:-$(git describe --tags --abbrev=0 --match 'v*' HEAD^)}
rounds=${ROUNDS:-3}
out=$(mktemp -d)
trap 'git worktree remove --force "$out/src" 2>/dev/null || true; rm -rf "$out"' EXIT
git worktree add --quiet --detach "$out/src" "$base"
# glibc serves each large buffer from the heap or from a fresh mmap (page
# faults included) by its heap's history, which any build change can tip:
# pinned, this measures the code rather than the heap.
export MALLOC_MMAP_THRESHOLD_=268435456 MALLOC_TRIM_THRESHOLD_=1073741824

# The benchmark program of a checkout.
build() { # name directory
    (
        cd "$2"
        cargo bench --quiet -p rhizoid-io --bench io --no-run --message-format=json \
            | python3 -c '
import json, sys
made = [json.loads(line) for line in sys.stdin if line.startswith("{")]
print([m["executable"] for m in made if m.get("executable")][-1])'
    ) >"$out/$1.path"
    cp "$(cat "$out/$1.path")" "$out/$1"
}
# A target directory each: in one, cargo would take the second checkout, the
# same packages with older files, as built.
CARGO_TARGET_DIR="$out/target-base" build base "$out/src"
CARGO_TARGET_DIR="$out/target-head" build head .
if cmp -s "$out/base" "$out/head"; then
    echo "the two programs are the same: nothing to compare"
    exit 0
fi

run() { # name round
    # Each version reads the files it writes.
    # shellcheck disable=SC2086
    CRITERION_HOME="$out/results/$1-$2" RHIZOID_BENCH_DATA="$out/data-$1" \
        "$out/$1" --bench --noplot --warm-up-time 1 --measurement-time 3 ${BENCH_ARGS:-} \
        >"$out/$1-$2.log" 2>&1 || { tail -20 "$out/$1-$2.log"; exit 1; }
}
for round in $(seq "$rounds"); do
    # In turn first, so that neither always follows the other.
    if [ $((round % 2)) = 1 ]; then order="base head"; else order="head base"; fi
    for name in $order; do run "$name" "$round"; done
done
# The model too: one can show a slowdown that another does not.
cpu=$(LC_ALL=C lscpu | sed -n 's/^Model name: *//p' | paste -sd, -) || cpu=
echo "$base against $(git describe --tags --always --dirty), $rounds runs of each on $(nproc) processors (${cpu:-model unknown}):"
echo
python3 crates/rhizoid-io/benches/regressions.py "$out/results"
