---
sidebar_position: 9
---

# Continuous integration

## On every push

About twelve minutes, the Windows `check` job being the longest (runs on `main`,
9 December 2026, with their caches).

| Job | What |
|---|---|
| `check` (Linux, macOS, Windows) | format, clippy with warnings as errors (and for each store of `rhizoid-object-store` alone), all tests with uproot, compile-fail tests, API docs; then the XRootD and dcap tests with fewer features (without TLS, without GSI, without `dcap`), each refusal naming the feature to turn on |
| `coverage`, `coverage-badge` | line coverage and its floor |
| `fuzz-regressions` | past findings of every target, replayed as the fuzzer ran them; the targets compile |
| `corpus` | about 72 MB of real files against uproot, over HTTP too, and the classes of hand-written streamers and the geometries (`custom_streamers`, `geometry`) |
| `root` | ROOT 6.42, both directions; ROOT opens every fixture (`tools/root_smoke.C`), but those it cannot read without their dictionaries |
| `msrv` | Rust 1.92 compiles it |
| `wasm` | clippy, build and tests under Node |
| `other-architectures` | clippy of every remote feature on riscv64, armv7 and i686, where graviola is not built: TLS is refused there, and `http://` is read by a client without TLS |
| `supply-chain` | licences and advisories of every dependency (`cargo-deny`); no C cryptography in any crate with every feature: the job fails if aws-lc-sys, aws-lc-fips-sys, ring or openssl-sys is a dependency, or if rustls-graviola or rsa is not (the check would then look among the wrong crates) |
| `semver` | what breaks in the API since the last tag, listed without failing until the crates are published (`cargo-semver-checks`) |
| `package` | every crate packages, and builds as it would be published |
| `docs` (its own workflow) | this site builds, with broken links as errors, and is published from `main` |

## Every night

| Job | What |
|---|---|
| `ROOT 6.26`, `6.30`, `6.34` | cross-checks in ROOT's own Docker images |
| `ROOT 6.42 (latest)` | coverage against ROOT, and the data-driven cases over the corpus |
| `fuzz …` (18 jobs) | five minutes each, corpus kept; every target but `gsi_answer` |
| `differential` | ROOT and uproot read what the fuzzer made rhizoid write |
| `benchmarks` | the last tag and this commit, alternately, on one machine |
| `crash` | the crash harness in release mode |
| `mutants` | the lines changed since the last release, mutated |
| `timings` | compile times, for information |
| `survey` | every branch of real open-data files, over XRootD: no more refused or undecoded than `tools/real-files.txt` allows, and the same values as uproot |
| `measure` | every key, branch and RNTuple field of every scikit-hep-testdata file, and the references of the first 100 entries of each tree with a table of references, each file in a process of its own (`examples/measure.rs`): nothing refused or undecoded beyond what `tools/measure-allow.tsv` lists, no panic, no crash |

## Every week

| Job | What |
|---|---|
| `dcap` (workflow `dcache.yml`) | dCache 12.1.1 in its official image, with PostgreSQL and a test PKI made in the job: the test files put in through WebDAV and read back over `dcap://`, `gsidcap://` and `root://` logging in by GSI over TLS, refused logins (an untrusted authority, an unmapped user) checked (`tests/dcache/`). Also by hand, and on pull requests that change the dcap or XRootD clients or this setup |
| `gsi` (workflow `xrootd-gsi.yml`) | Homebrew's newest XRootD on macOS, taking only GSI: `tests/data/gsi/xrootd-6.2.1/signed.sh` logs in at each `sec.level` with a delegated proxy, then with a certificate and key, reads every fixture and writes a file; fails if the test did not run, or a server did not require its signing level, refused a signature or holds no delegated proxy, and prints the servers' logs. Also by hand, and on pull requests that change the XRootD, GSI or TLS client or this setup |

## Supply chain

Dependabot proposes updates of the lock file and the actions, without major versions.
`cargo-deny` fails on advisories, on licences outside an allow list and on unknown sources.
Workflows have read-only permissions, except the jobs that publish the coverage badge and
this site.
