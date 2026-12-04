# Contributing

Thank you for helping. rhizoid reads files other programs wrote and writes
files other programs read, so a change is done when ROOT and uproot agree
with it, not only when it compiles.

## Before a pull request

```text
cargo fmt --all
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
```

CI also runs, on every pull request: the tests on Linux, macOS and
Windows, the uproot and ROOT cross-checks, WASM, the minimum Rust version
(1.89), licences and advisories (`cargo-deny`), the public API against the
latest release (`cargo-semver-checks`), the fuzz findings, and a line
coverage floor (`cargo llvm-cov`; the run's summary has the coverage of
each crate, its `coverage` artifact the report line by line). Nightly, it adds the ROOT 6.26 to
latest matrix, the coverage against ROOT, the crash harness, fuzzing and
benchmarks.

### The cross-checks

- **uproot:** set `RHIZOID_ORACLE_PYTHON` to a Python with
  `uproot numpy awkward lz4 zstandard xxhash`.
- **ROOT:** set `RHIZOID_ROOT=root` with ROOT 6.26 or later on the `PATH`.
- **The corpus:** `python tests/cross/fetch_corpus.py corpus` (~44 MB), then
  `RHIZOID_CORPUS=corpus`.
  With `--all`, every scikit-hep-testdata file (~330 MB), for
  `examples/measure.rs` (see `website/docs/testing/running.md`).

On Windows, `tools/wsl-setup.sh` installs everything (ROOT included) in
WSL, and `tools/wsl-check.sh` runs every check there, the corpus tests
included when the corpus is in `./corpus` (or `RHIZOID_CORPUS`); without
it, the check says what it skipped. Run them before changing a reader: the
corpus holds encodings the fixtures do not.

The corpus is `scikit-hep-testdata`'s (`pip install scikit-hep-testdata`).
`tools/wsl-test-root.sh` runs the ROOT cross-check alone
(`crates/rhizoid-io/tests/root.rs`); `tools/root-fixture.sh` regenerates
the ROOT-written fixture.

### WASM

Under Node, with the `wasm-bindgen-cli` of the version in `Cargo.lock`:

```text
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130 --locked
CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER=wasm-bindgen-test-runner \
  cargo test -p rhizoid-io --target wasm32-unknown-unknown --features async --test wasm
```

### Fuzzing

With a nightly toolchain and `cargo install cargo-fuzz`:

```text
cargo +nightly fuzz run open_file -- -max_total_time=300
```

`fuzz/` has a target per decoder of untrusted bytes and for the writing
API (rows and histograms written, then read back exactly).

An input that crashes a target goes to `crates/rhizoid-io/tests/data/fuzz/`,
named after what it hit, with the fix; it is then replayed on every CI run.

### Mutation testing

`cargo install cargo-mutants`. Every night, CI mutates the lines changed
since the last release, in eight parallel jobs, and fails on a mutant no
test catches (it takes
too long for a pull request; the nightly workflow can be run by hand on a
branch). Locally, for one file:

```text
cargo mutants -p rhizoid-io -f crates/rhizoid-io/src/tree/write.rs
```

A surviving mutant needs a test that catches it, unless it cannot change
what the library does (a `Debug` impl, a fast path writing the same bytes
as the general one): those are excluded in `.cargo/mutants.toml`, each
with why.

### Benchmarks

`tools/bench-compare.sh [BASE]` benchmarks a commit (the last tag, if none)
and the working tree alternately, and fails on what got more than 15 %
slower in every run: the nightly runs it. Numbers from different machines,
or from runs far apart, cannot be compared.

### Documentation

The site is in `website/` (Docusaurus). Its Rust examples are doctests of the
crates (`#[cfg(doctest)]` in `crates/*/src/lib.rs`): hidden `# ` lines work as
in rustdoc, and a new page with examples is added there. To see it:

```text
cd website && npm ci --ignore-scripts && npm start
```

## Style

- **Rust names, not ROOT's.** Types, fields and constants follow the
  standard library's conventions: `Axis`, `Hist1<f64>`, `START_BIG_FILE`;
  never ROOT's `T`, `f` or `k` prefixes. ROOT's names appear only as the
  file-format data they are: class names and member names in strings
  (`"TH1D"`, `"fNbins"`). Docs may say which ROOT class a type models.
- **No panics on input.** No `unwrap`, no indexing that can go out of
  bounds, no unchecked arithmetic on lengths from a file: return an
  `Error` with the right `ErrorKind`. Clippy enforces most of it.
- **Tests with the change:** a test that fails without it. A bug found on
  some input gets that input as a test.
- **Comments say why**, in full sentences; the code says what.

## Compatibility

The 1.x crates follow semver: no breaking change in a minor release
(`cargo-semver-checks` guards it). Add, deprecate, then remove at the next
major. Exceptions were made on purpose, before anything was on crates.io: the API
was revised after 1.2.3 and after 1.4.1, and the check treats changes since
that last tag as a major release until the next one is tagged. `rhizoid-object-store`
follows its dependency's majors. Note user-visible changes in `CHANGELOG.md` under the next version.

## Releases

Releases are prepared by release-plz (`.github/workflows/release-plz.yml`):
it opens a pull request that bumps versions from the changes since the last
tag; merging it tags the release, and publishes to crates.io once the
repository has a `CARGO_REGISTRY_TOKEN` secret.

Nothing is on crates.io yet, and release-plz needs a published version to
compare with, so for now it runs only by hand and releases are tagged by
hand: date the `CHANGELOG.md` section, set the version in `Cargo.toml`,
`CITATION.cff` and the READMEs, commit, then an annotated
`git tag -a vX.Y.Z`.

The first publication, which cannot be taken back (a version of a crate can be
yanked, not replaced):

1. Release as above, from a clean checkout of the tag.
2. `cargo publish --workspace --dry-run` packages and builds every crate as it
   will be published. CI runs the same.
3. `cargo login`, then `cargo publish --workspace`: cargo publishes the crates
   in the order they need each other.
4. Add the `CARGO_REGISTRY_TOKEN` secret, put `push: branches: [main]` back in
   `release-plz.yml`, and replace the `git` dependencies of the READMEs and of
   `installation.md` by `rhizoid-io = "X.Y"`.

By contributing you agree that your contribution is licensed under the
project's MIT license. The [code of conduct](CODE_OF_CONDUCT.md) applies to
everyone.
