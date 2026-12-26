---
sidebar_position: 2
---

# Running the tests

```bash
cargo test --workspace --all-features
```

That runs everything that needs nothing else: unit,
property and integration tests, documentation examples, the crash harness in debug
mode, HTTP, XRootD (GSI included) and dcap against servers the tests start.

## Turning on the rest

| Variable | Value | Turns on |
|---|---|---|
| `RHIZOID_ORACLE_PYTHON` | a Python with `uproot numpy awkward lz4 zstandard xxhash` | uproot cross-checks |
| `RHIZOID_ROOT` | a `root` executable, 6.26 or later | ROOT cross-checks |
| `RHIZOID_CORPUS` | a directory of `.root` files | corpus tests |
| `RHIZOID_CORPUS_REQUIRED` | `1` | corpus tests fail instead of skipping: a corpus, an oracle or a file not there, no file compared though some hold what the test compares or the network failed for some, or the network failing for more than one file and a quarter of them (`tests/support/corpus.rs`) |
| `RHIZOID_CORPUS_LIST` | a list of remote files, as `tools/real-files.txt` | corpus tests on real files, where they are (features `http`, `xrootd`; uproot with `fsspec-xrootd xrootd`) |
| `RHIZOID_CORPUS_SHARD` | `I/N` | of that list, only the I-th of N shares, balanced by the seconds its `UPROOT` column gives each file, a long file in parts (`tests/support/shares.rs`; `examples/survey.rs --shard I/N` balances by its `SURVEY` column) |
| `RHIZOID_ORACLE_CACHE` | a directory | uproot's answers for remote files kept there and given again instead of running uproot, one file each, named by the script, its arguments and `RHIZOID_ORACLE_MEMORY_MB`. Nothing checks uproot's version: use one directory for each version of uproot. An answer that holds an error is not kept |
| `RHIZOID_ORACLE_MEMORY_MB` | megabytes | the most memory uproot may take for a branch (with `psutil`); past it, the branch is one uproot cannot read |
| `RHIZOID_CORPUS_ENTRIES` | a number (200) | how many entries of each branch the corpus tests compare |
| `RHIZOID_COVERAGE_ENTRIES` | a number | the comparison with ROOT (`coverage.rs`) on the first entries of each tree only |
| `RHIZOID_UI` | `1` | compile-fail tests (with the version of Rust `ci.yml` names) |
| `RHIZOID_XROOTD_NETWORK` | `1` | reading a CMS Open Data file from `eospublic.cern.ch` |
| `RHIZOID_XROOTD_SERVER` | a URL of a directory with the fixtures | a real XRootD server |
| `RHIZOID_XROOTD_WRITABLE` | a URL of a directory that can be written | updates in place on a real XRootD server |
| `RHIZOID_DCAP_URL`, `RHIZOID_DCAP_SHRINK` | a `dcap://` URL of a directory with the fixtures; a program that cuts a pool's copy short | a real dCache's anonymous dcap door (`tests/dcache/`) |
| `RHIZOID_GSIDCAP_URL`, `RHIZOID_DCACHE_XROOTD_URL`, `RHIZOID_DCACHE_PKI` | `gsidcap://` and `root://` URLs of that directory; the directory `tests/dcache/pki.sh` made | a real dCache's GSI dcap and xrootd doors |
| `RHIZOID_GSI_SERVER` | a URL of a directory with the fixtures | a real gsi-only XRootD server (`tests/data/gsi/xrootd-6.2.1/signed.sh` sets these four) |
| `RHIZOID_GSI_WRITABLE` | a URL of a directory that can be written | a file written there by GSI and read back |
| `RHIZOID_GSI_DELEGATE` | `1` | the proxy delegated to the server |
| `RHIZOID_GSI_CERT`, `RHIZOID_GSI_KEY` | a certificate and its key | the login by them instead of the proxy |
| `RHIZOID_CORPUS_REPORT`, `RHIZOID_RNTUPLE_REPORT`, `RHIZOID_COVERAGE_REPORT` | a path | where reports go |
| `RHIZOID_BLESS` | `1` | rewrites the WASM digests |
| `RHIZOID_BENCH_DATA` | a directory | where the benchmark's files go |

```bash
export RHIZOID_ORACLE_PYTHON="$(which python3)"
export RHIZOID_ROOT=root
python3 tests/cross/fetch_corpus.py corpus     # about 72 MB, 22 of geometries
export RHIZOID_CORPUS="$PWD/corpus"
cargo test --workspace --all-features
```

## Real files

The files of `tools/real-files.txt` are read where they are, over XRootD
and HTTPS. First the Python, with uproot's XRootD client, and what the
comparisons with uproot read:

```bash
pip install -r tests/cross/requirements-survey.txt
export RHIZOID_ORACLE_PYTHON="$(which python3)"
export RHIZOID_CORPUS_LIST="$PWD/tools/real-files.txt"
export RHIZOID_ORACLE_MEMORY_MB=3000    # uproot gives up a branch past 3 GB, as some LHCb branches take it
export RHIZOID_CORPUS_ENTRIES=20        # what uproot reads of every branch is held at once
export RHIZOID_ORACLE_CACHE="$HOME/.cache/rhizoid-uproot-5.7.8"   # uproot's answers, kept
```

The survey reads every branch and every field, and fails when a file
refuses more, or keeps more undecoded, than the list allows. The whole
list took about 12 minutes on a Mac; `--shard I/N` reads one of N shares,
as the nightly does:

```bash
cargo run --release -p rhizoid-io --features http,xrootd --example survey -- --list tools/real-files.txt
cargo run --release -p rhizoid-io --features http,xrootd --example survey -- --list tools/real-files.txt --shard 3/10
```

The comparison with uproot, value by value, of the whole list, or of one
of N shares (`RHIZOID_CORPUS_SHARD`; the nightly reads 16):

```bash
cargo test --release -p rhizoid-io --features http,xrootd --test corpus --test rntuple
RHIZOID_CORPUS_SHARD=3/16 cargo test --release -p rhizoid-io --features http,xrootd --test corpus --test rntuple
```

One file: the survey takes URLs instead of a list, and the comparison a
list of one line, copied from `tools/real-files.txt`:

```bash
cargo run --release -p rhizoid-io --features http,xrootd --example survey -- root://eospublic.cern.ch//eos/opendata/...
grep DAOD_HION14 tools/real-files.txt > one.txt
RHIZOID_CORPUS_LIST="$PWD/one.txt" cargo test --release -p rhizoid-io --features http,xrootd --test corpus --test rntuple
```

A file longer than a share's even part is read in parts, so changing the
number of shares, or a file's seconds in the list, splits long files
anew, and uproot is asked again for their parts. A file changed behind
the same URL keeps its old answers: empty `RHIZOID_ORACLE_CACHE`, or run
the nightly by hand with `refresh-uproot`.

## Everything in every test file

`examples/measure.rs` reads all there is in local files: every key, as a
`Value` where no typed reader applies, every branch of every tree and every
field of every RNTuple, in full, and the references of the first entries
of every tree with a table of references (`Tree::references`), each file in
a process of its own. It says, item by item, what is refused, kept
undecoded, skipped (switched off), or panicked, crashed, ran past its time
or its memory; a friend tree that could not be reached (often: its file
is not with the tree's) is noted, not a failure. With `--allow`, it
fails on an item not ok that the list does not name, and names the listed
ones now read. The nightly runs it over the whole scikit-hep-testdata
corpus against `tools/measure-allow.tsv`:

```bash
pip install -r tests/cross/requirements.txt       # scikit-hep-testdata of the list
python3 tests/cross/fetch_corpus.py everything --all   # every file, about 330 MB
cargo build --release -p rhizoid-io --example measure
target/release/examples/measure --out measure.tsv \
    --allow tools/measure-allow.tsv everything
```

`--write-allow FILE` writes the list of this run's items not ok. The
limits of each file's process:

| Variable | Default | What |
|---|---|---|
| `MEASURE_TIMEOUT` | `300` | seconds a file may take |
| `MEASURE_MEM_MB` | `3000` | MB of resident memory a file may use |
| `MEASURE_REF_ENTRIES` | `100` | entries of each tree whose references are followed |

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
  cargo test -p rhizoid-io --target wasm32-unknown-unknown --features async,http --test wasm
CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER=wasm-bindgen-test-runner \
  cargo test -p rhizoid-io --target wasm32-unknown-unknown --test wasm
```
