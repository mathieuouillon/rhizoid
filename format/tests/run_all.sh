#!/usr/bin/env bash
# Run every ROOT format verification test, one at a time (they are small, but ACLiC and PyROOT each start a
# full interpreter). Requires `root` and a PyROOT-enabled `python3` on PATH.
#   format/tests/run_all.sh [N_EVENTS_FOR_BENCHMARK]
set -u
cd "$(dirname "$0")"
mkdir -p build
total=0
run() {
  echo "================================================================ $*"
  "$@"
  local rc=$?
  echo "---------------------------------------------------------------- exit status $rc"
  total=$((total + rc))
}
run python3 -u verify_binary_layout.py
run root -l -b -q 'verify_types_roundtrip.C+'
run root -l -b -q verify_schema_evolution.C
run python3 -u verify_ntuple_and_versions.py "${1:-200000}"
run python3 -u verify_merge_and_recovery.py
run python3 -u verify_spec_conformance.py
run python3 -u gen_object_catalog.py
run python3 -u verify_generic_codec.py
run python3 -u verify_memberwise.py
run python3 -u verify_collections.py
run python3 -u verify_codecs.py
run python3 -u verify_ttree.py
run python3 -u verify_custom_streamers.py
run python3 -u verify_evolution.py
run python3 -u verify_tree_corners.py
run python3 -u verify_tree_extras.py
run python3 -u verify_rntuple.py ${CORPUS:-}
# Opt-in (2.2 GB on disk, deleted afterwards): LARGE=1 format/tests/run_all.sh
if [ "${LARGE:-0}" = 1 ]; then run python3 -u verify_large_file.py; fi
# Opt-in corpus run: CORPUS=/path/to/scikit-hep-testdata/data format/tests/run_all.sh
if [ -n "${CORPUS:-}" ]; then run python3 -u verify_corpus.py "$CORPUS" -j 2; fi
echo "================================================================ total failed checks: $total"
exit $((total > 255 ? 255 : total))
