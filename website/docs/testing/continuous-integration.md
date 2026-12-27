---
sidebar_position: 9
---

# Continuous integration

## On every pull request, and on `main`

A new push to a pull request replaces its run. On `main`, one run of `ci.yml` goes at a
time, and only the newest commit waits for it. When several pull requests are merged within
minutes, the commits in the middle have no run of their own, and GitHub shows theirs as
cancelled: each was checked in its pull request, and the last run holds all the changes. If
that run fails, finding which commit did it takes running the failed check on each.

| Job | What |
|---|---|
| `check` (Linux, macOS, Windows) | format, clippy with warnings as errors (and, on Linux, for each store of `rhizoid-object-store` alone, and the documentation examples); then the XRootD and dcap tests with fewer features (without TLS, without GSI, without `dcap`), each refusal naming the feature to turn on |
| `test` (macOS, Windows) | all tests, with uproot and the compile-fail tests, under `cargo nextest`, the longest first (`.config/nextest.toml`), and the documentation examples (on Linux, `coverage` and `check` run them) |
| `coverage`, `coverage-badge` | all tests on Linux but the documentation examples (which `check` runs), with uproot and the compile-fail tests, under `cargo llvm-cov`: line coverage and its floor, and in the run's summary the changed library lines that no test ran |
| `fuzz-regressions` | past findings of every target, replayed as the fuzzer ran them; the targets compile |
| `corpus` | about 72 MB of real files against uproot, over HTTP too, and the classes of hand-written streamers and the geometries (`custom_streamers`, `geometry`), and the class checksums against those ROOT stored (`checksum`); a test that cannot read the corpus fails instead of passing with nothing compared (`RHIZOID_CORPUS_REQUIRED=1`) |
| `root` | ROOT 6.42, both directions, the tests four at a time, the longest first (`cargo nextest`); ROOT opens every fixture (`tools/root-smoke.sh`), but those it cannot read without their dictionaries (`tools/root-skip.txt`) |
| `msrv` | Rust 1.92 compiles it, and the unit tests pass |
| `wasm` | clippy, build and tests under Node, with and without features, a fixture read over HTTP through `fetch` included (`tools/range-server.mjs`) |
| `other-architectures` | clippy of every remote feature on riscv64, armv7 and i686, where graviola is not built: TLS is refused there, and `http://` is read by a client without TLS |
| `supply-chain` | licences and advisories of every dependency (`cargo-deny`); no C cryptography in any crate with every feature: the job fails if aws-lc-sys, aws-lc-fips-sys, ring or openssl-sys is a dependency, or if rustls-graviola or rsa is not (the check would then look among the wrong crates) |
| `semver` | what breaks in the API since the last tag, listed without failing until the crates are published (`cargo-semver-checks`) |
| `package` | every crate packages, and builds as it would be published |
| `build` (workflow `docs.yml`) | this site builds, with broken links as errors, the API documentation with warnings as errors, the example programs run, and the site is published from `main` |
| `mutants` (workflow `mutants.yml`) | on pull requests that change library code: every exclusion of `.cargo/mutants.toml` names a mutant, and the number of mutants of the lines they change, which are tested the night after the merge |

The longest jobs are `test` on Windows and `root`, five to seven minutes each. Medians of 8
runs on 27 December 2026, for `test`:

| | build | tests | whole job |
|---|---:|---:|---:|
| Windows | 140 s | 101 s | 334 s |
| macOS | 113 s | 94 s | 271 s |

On Windows the build took 227 s and the tests 119 s the day before (10 runs), without three
settings: files and line numbers as the only debug information, `rust-lld` for the linker
(both in `ci.yml`), and the Zstandard codecs optimised in test builds (`Cargo.toml`). The
machines differ, so one run says little: compare medians of 8 runs or more. The times are in
the log of each job, after `Finished` and `Summary`:

```bash
gh run view --log --job JOB | grep -E 'Finished|Summary'
```

## Every night

| Job | What |
|---|---|
| `ROOT 6.26.14`, `6.30.06`, `6.34.10`, `6.36.14`, `6.38.06` | cross-checks: 6.26 and 6.30 in ROOT's own Docker images, the others from root.cern's builds of their latest patch (Docker Hub has only their `.00`) |
| `ROOT 6.42 (latest), coverage and cases` | coverage against ROOT, and the data-driven cases over the corpus |
| `fuzz …` (20 jobs) | five minutes each for every target, from the corpus the nights on `main` grew, kept as an artifact for 90 days |
| `differential` | ROOT and uproot read what the fuzzer made rhizoid write tonight |
| `benchmarks` | the last tag and this commit, alternately, on one machine |
| `crash` | the crash harness in release mode; an update whose copy a signal interrupts (`strace`) |
| `newest-rust` | format, clippy and the compile-fail tests with the newest stable Rust, as the checks of pull requests name their version: a failure says to move it |
| `timings` | compile times, for information |
| `survey 1/10` … `10/10` | every branch of real open-data files, over XRootD, a share of `tools/real-files.txt` each, balanced by the seconds the list gives each file (a long file in parts, its branches split by a hash of their names; `tests/support/shares.rs`): no more refused or undecoded than the list allows; `survey-build` builds the programs once for them and `survey-uproot` |
| `survey-uproot 1/16` … `16/16` | the same files' values, the same as uproot reads them; uproot's answers are kept in the Actions cache, keyed by `tests/cross/requirements*.txt` and its scripts, and only files without one are read by uproot (`refresh-uproot`, when run by hand, asks again for all) |
| `surveys` | the shares' reports in one summary; on `main`, uproot's new answers saved in the cache |
| `measure` | every key, branch and RNTuple field of every scikit-hep-testdata file, and the references of the first 100 entries of each tree with a table of references, each file in a process of its own (`examples/measure.rs`): nothing refused or undecoded beyond what `tools/measure-allow.tsv` lists, no panic, no crash |
| `report` | a failed or timed-out night opens an issue "nightly failed", or comments on the open one, naming the jobs; a night that passes closes it |
| `mutants` (workflow `mutants.yml`) | the lines changed on `main` since the last nightly run of it that finished, passed or failed (without one, since a day ago), mutated, in parts of about 80 mutants (4 to 20 parts); its own issue "mutants failed (nightly)" (and "(weekly)" for the weekly run) |

## Every week

| Job | What |
|---|---|
| `mutants` (workflow `mutants.yml`) | on Saturdays, the lines changed since the last release, mutated, in parts sized as at night; also by hand, on a branch before its merge too, since a commit or tag given (`origin/main`) |
| `dcap` (workflow `dcache.yml`) | dCache 12.1.1 in its official image, with PostgreSQL and a test PKI made in the job: the test files put in through WebDAV and read back over `dcap://`, `gsidcap://` and `root://` logging in by GSI over TLS, refused logins (an untrusted authority, an unmapped user) checked (`tests/dcache/`). Also by hand, and on pull requests that change the dcap or XRootD clients or this setup |
| `gsi` (workflow `xrootd-gsi.yml`) | Homebrew's newest XRootD on macOS, taking only GSI: `tests/data/gsi/xrootd-6.2.1/signed.sh` logs in at each `sec.level` with a delegated proxy, then with a certificate and key, reads every fixture and writes a file; fails if the test did not run, or a server did not require its signing level, refused a signature or holds no delegated proxy, and prints the servers' logs. Also by hand, and on pull requests that change the XRootD, GSI or TLS client or this setup |

## Shared lists

- `tools/root-skip.txt`: the fixtures ROOT cannot read without their classes' dictionaries,
  for every version or before one. `tools/root-smoke.sh` (the `root` jobs) does not open
  them, and `tests/coverage.rs` does not compare with ROOT's reading of them.
- `tests/cross/requirements.txt`: uproot and its packages, and scikit-hep-testdata, at the
  versions every job installs; the corpus caches are keyed by it.
  `tests/cross/requirements-survey.txt` adds what the survey's uproot needs.
- `.github/actions/install-root`: ROOT's Ubuntu 24.04 build of a version, on the `PATH`.

## Supply chain

Third-party actions are pinned to a commit, with its version in a comment;
`dtolnay/rust-toolchain`, pinned to a commit of its master branch, is moved by hand.
Rust is moved by hand too: the workflows but the nightly, which follows the newest, name
its version (`toolchain: "1.101"`), as each release may change its formatting, lints and messages, which failed every pull request.
Each month Dependabot proposes updates of the lock files (without major versions), of
the actions and of the Python pins (scikit-hep-testdata is moved by hand, with
`tools/measure-allow.tsv`). `cargo-deny` fails on advisories, on licences outside an
allow list and on unknown sources. The cargo tools CI installs are pinned too.
Workflows have read-only permissions, except the jobs that publish the coverage badge
and this site, those that open the failure issues, and `release-plz.yml`, run by hand,
which opens the release pull request and tags it.

Only runs on `main` save Rust caches: pull requests restore `main`'s, and the
repository's 10 GB of caches is not filled by branches. The nightly fuzz jobs save none:
their compiler changes almost every day, so the next night would not find it. Every job has
a time limit.
