#!/usr/bin/env bash
# ROOT opens every fixture of crates/rhizoid-io/tests/data with
# tools/root_smoke.C, four at a time: all but those tools/root-skip.txt lists
# for this ROOT version, and the RNTuples only from ROOT 6.34. Prints each
# failure whole, and fails if any does. Run from the repository's root, with
# `root` and `root-config` on the PATH.
#
#   tools/root-smoke.sh
set -euo pipefail

# 6.42.00, or 6.26/14 before 6.32: as a number, 642 or 626.
version=$(root-config --version)
major=${version%%.*}
rest=${version#*.}
minor=${rest%%[./]*}
here=$((10#$major * 100 + 10#$minor))

# The names to skip: lines without a bound, and those whose `before X.Y` is
# newer than this ROOT.
skip=$(awk -v here="$here" '
  /^[[:space:]]*(#|$)/ { next }
  $2 == "before" { split($3, v, "."); if (here >= v[1] * 100 + v[2]) next }
  { print $1 }
' tools/root-skip.txt)

files=()
# By absolute paths: ROOT takes the name of a file a tree keeps baskets in
# from the tree's directory only then (from the current one else).
for f in "$PWD"/crates/rhizoid-io/tests/data/*.root \
  "$PWD"/crates/rhizoid-io/tests/data/paths/trees/root_paths.root; do
  name=${f##*/}
  if grep -qxF "$name" <<<"$skip"; then continue; fi
  case "$name" in *ntuple*) ((here >= 634)) || continue ;; esac
  files+=("$f")
done
echo "ROOT $version opens ${#files[@]} fixtures ($(wc -w <<<"$skip") skipped by tools/root-skip.txt)"

smoke() {
  if out=$(root -b -q -l "tools/root_smoke.C(\"$1\")" 2>&1); then
    echo "ok: $1"
  else
    printf 'FAILED: %s\n%s\n' "$1" "$out"
    return 1
  fi
}
export -f smoke
printf '%s\0' "${files[@]}" | xargs -0 -n 1 -P 4 bash -c 'smoke "$0"'
