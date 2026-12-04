---
sidebar_position: 2
---

# Running the tests

```bash
cargo test --workspace --all-features
```

That runs everything that needs nothing else, in about a minute after compiling: unit,
property and integration tests, documentation examples, the crash harness in debug
mode, HTTP and XRootD against servers the tests start.

## Turning on the rest

| Variable | Value | Turns on |
|---|---|---|
| `RHIZOID_ORACLE_PYTHON` | a Python with `uproot numpy awkward lz4 zstandard xxhash` | uproot cross-checks |
| `RHIZOID_ROOT` | a `root` executable, 6.26 or later | ROOT cross-checks |
| `RHIZOID_CORPUS` | a directory of `.root` files | corpus tests |
| `RHIZOID_CORPUS_REQUIRED` | `1` | corpus tests that skip a missing file fail instead (`custom_streamers`, `geometry`) |
| `RHIZOID_CORPUS_LIST` | a list of remote files, as `tools/real-files.txt` | corpus tests on real files, where they are (features `http`, `xrootd`; uproot with `fsspec-xrootd xrootd`) |
| `RHIZOID_ORACLE_MEMORY_MB` | megabytes | the most memory uproot may take for a branch (with `psutil`); past it, the branch is one uproot cannot read |
| `RHIZOID_CORPUS_ENTRIES` | a number (200) | how many entries of each branch the corpus tests compare |
| `RHIZOID_UI` | `1` | compile-fail tests (stable toolchain) |
| `RHIZOID_XROOTD_NETWORK` | `1` | reading a CMS Open Data file from `eospublic.cern.ch` |
| `RHIZOID_XROOTD_SERVER` | a URL of a directory with the fixtures | a real XRootD server |
| `RHIZOID_CORPUS_REPORT`, `RHIZOID_RNTUPLE_REPORT`, `RHIZOID_COVERAGE_REPORT` | a path | where reports go |
| `RHIZOID_BLESS` | `1` | rewrites the WASM digests |
| `RHIZOID_BENCH_DATA` | a directory | where the benchmark's files go |

```bash
export RHIZOID_ORACLE_PYTHON="$(which python3)"
export RHIZOID_ROOT=root
python3 tests/cross/fetch_corpus.py corpus     # about 71 MB, 21 of geometries
export RHIZOID_CORPUS="$PWD/corpus"
cargo test --workspace --all-features
```

## Real files

The files of `tools/real-files.txt`, value by value against uproot, where
they are, over XRootD; uproot abandons a branch past 3 GB, as some LHCb
branches take it:

```bash
export RHIZOID_CORPUS_LIST="$PWD/tools/real-files.txt" RHIZOID_ORACLE_MEMORY_MB=3000
export RHIZOID_CORPUS_ENTRIES=20     # what uproot reads of every branch is held at once
cargo test --release -p rhizoid-io --features http,xrootd --test corpus
```

## One thing

```bash
cargo test -p rhizoid-io --test trees                   # one file
cargo test -p rhizoid-io --test trees batches           # tests with that in their name
cargo test -p rhizoid-io --lib tree::                   # a module's unit tests
cargo test -p rhizoid-io --all-features --doc           # documentation examples
```

## The full check

`tools/wsl-check.sh` is everything CI does, in one command on Linux (or WSL, where
`tools/wsl-setup.sh` installs ROOT and the tools): format, clippy on two targets, tests
with uproot and ROOT, the corpus, WASM under Node, the API documentation, the minimum
Rust version, and ROOT opening every fixture.

## WASM

```bash
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130 --locked
CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER=wasm-bindgen-test-runner \
  cargo test -p rhizoid-io --target wasm32-unknown-unknown --features async --test wasm
```
