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

CI also runs, on every pull request:

- the tests on Linux, macOS and Windows, and the uproot and ROOT
  cross-checks;
- WASM, and the remote features on architectures graviola does not build
  for;
- the minimum Rust version (1.92);
- licences and advisories (`cargo-deny`), and a check that no crate
  depends on C cryptography (aws-lc-rs, ring, OpenSSL);
- the public API against the latest release (`cargo-semver-checks`);
- the fuzz findings;
- a line coverage floor of 94 % (`cargo llvm-cov`; the run's summary has the
  coverage of each crate, its `coverage` artifact the report line by
  line), and in that summary the changed library lines that no test ran,
  for the review: they fail nothing;
- that each exclusion of `.cargo/mutants.toml` still names a mutant (the
  mutants themselves are tested at night).

Nightly, it adds ROOT 6.26 to 6.38, the coverage against ROOT 6.42, the
crash harness, fuzzing, the mutants of the lines changed since the last
nightly run of it that finished (without one, since a day ago),
benchmarks, every key, branch and field of every scikit-hep-testdata
file, and every branch of the files of `tools/real-files.txt`; a failed
night opens an issue (`website/docs/testing/continuous-integration.md`).

### The cross-checks

- **uproot:** set `RHIZOID_ORACLE_PYTHON` to a Python with the packages of
  `tests/cross/requirements.txt`.
- **ROOT:** set `RHIZOID_ROOT=root` with ROOT 6.26 or later on the `PATH`.
- **The corpus:** `python tests/cross/fetch_corpus.py corpus` (about 72 MB), then
  `RHIZOID_CORPUS=corpus`.
  With `--all`, every scikit-hep-testdata file (~330 MB), for
  `examples/measure.rs` (see `website/docs/testing/running.md`).

On Windows, `tools/wsl-setup.sh` installs everything (ROOT included) in
WSL, and `tools/wsl-check.sh` runs every check there, the corpus tests
included when the corpus is in `./corpus` (or `RHIZOID_CORPUS`); without
it, the check says what it skipped. Run them before changing a reader: the
corpus holds encodings the fixtures do not.

The corpus is `scikit-hep-testdata`'s, and uproot the oracle, at the
versions `tests/cross/requirements.txt` pins
(`pip install -r tests/cross/requirements.txt`).
`tools/wsl-test-root.sh` runs the ROOT cross-check alone
(`crates/rhizoid-io/tests/root.rs`); `tools/root-fixture.sh` regenerates
the ROOT-written fixtures.

### WASM

Under Node, with the `wasm-bindgen-cli` of the version in `Cargo.lock`:

```text
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130 --locked
CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER=wasm-bindgen-test-runner \
  cargo test -p rhizoid-io --target wasm32-unknown-unknown --features async,http --test wasm
CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER=wasm-bindgen-test-runner \
  cargo test -p rhizoid-io --target wasm32-unknown-unknown --test wasm
```

### Fuzzing

With a nightly toolchain and `cargo install cargo-fuzz`:

```text
cargo +nightly fuzz run open_file -- -max_total_time=300
```

On Linux, set `ASAN_OPTIONS=detect_stack_use_after_return=0`, as the nightly
does: with that check, rhizoid cannot measure how much of the stack it has
taken.

`fuzz/` has a target per decoder of untrusted bytes and for the writing
API (rows and histograms written, then read back exactly).

An input that crashes a target goes to `crates/rhizoid-io/tests/data/fuzz/`,
named after what it hit, with the fix; it is then replayed on every CI run.
An input of a target that decodes something other than a whole file is
named `<target>-<what it hit>.bin`; with `_fuzz`, it is also given to that
target (a line in `replay_target` for each target). The inputs of
`update_ops` are structured, not bytes: only the nightly runs them.

### Mutation testing

`cargo install cargo-mutants`. CI (`.github/workflows/mutants.yml`) mutates,
every night, the lines changed on `main` since the last nightly run of it
that finished (without one, since a day ago); every week, those changed
since the last release. Each run splits its mutants into parts of about 80,
run as 4 to 20 parallel jobs. It fails on a mutant no test catches, and
opens an issue. `.cargo/mutants.toml` builds them with every feature. Not on
pull requests, where they took half an hour or more: before merging a change
whose tests you doubt, run it by hand on the branch:

```text
gh workflow run mutants.yml --ref my-branch -f since=origin/main
```

Locally, for one file:

```text
cargo mutants -p rhizoid-io -f crates/rhizoid-io/src/tree/write.rs
```

A surviving mutant needs a test that catches it, unless no test can:

- it cannot change what the library does: a `Debug` impl, a fast path
  writing the same bytes as the general one, a guard on a case that cannot
  arise, a parallel window's size, a default equal to the value it
  replaces;
- it loops for ever, so the run times out where a test would catch a wrong
  result;
- it is in code built only for other systems (off Unix, wasm32) or other
  features, which the mutants' build does not compile;
- it is in a test helper, which cargo-mutants mutates too.

Those are excluded in `.cargo/mutants.toml`, each with why. A mutant that
only changes an error's wording or offset is not one of them: a test checks
the error. An exclusion names the mutant by its column, not its line, which
changes with every edit above it:

```text
"tree/mod\\.rs:\\d+:70: replace < with <= in ...",
```

A line is named only where two mutants of one function share their text
and column (two `cfg` variants of a function, or two steps of one scan
written alike), and the comment above it says so. The workflow's first
job fails on an exclusion that names no mutant, as one does once its code
moves or changes.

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

[STYLE.md](STYLE.md) has the rules every change follows: never crash,
nothing out of sight, clear errors, one way to do each thing.

## Compatibility

Nothing is on crates.io yet, so there are no users and the API may change
in any release: a better API replaces the old one in the same change, with
no deprecation (see [STYLE.md](STYLE.md)). The `semver` check lists what
breaks since the last tag without failing on it. Once the crates are
published, the 1.x crates follow semver. `rhizoid-object-store`
follows its dependency's majors. Note user-visible changes in `CHANGELOG.md` under the next version.

## Releases

Releases are prepared by release-plz (`.github/workflows/release-plz.yml`):
it opens a pull request that bumps versions from the changes since the last
tag; merging it tags the release, and publishes to crates.io once the
repository has a `CARGO_REGISTRY_TOKEN` secret.

Nothing is on crates.io yet, and release-plz needs a published version to
compare with, so for now it runs only by hand and releases are tagged by
hand: date the `CHANGELOG.md` section, set the version in `Cargo.toml`,
`CITATION.cff`, `SECURITY.md` and the READMEs, and the tag in the `git`
install lines of `README.md`, of the website (`installation.md`, `wasm.md`,
`command-line.md`) and of the crates (`README.md` of `rhizoid-io` and
`rhizoid-cli`, `src/lib.rs` of `rhizoid-io` and `rhizoid-source`), commit,
wait for a nightly that passes on that commit (below), then an annotated
`git tag -a vX.Y.Z`. This lists the install lines:

```text
git grep -nE 'tag = "v|--tag v' -- '*.md' '*.rs'
```

**A release waits for a nightly that passed on its commit.** The nightly
compares the benchmarks with the last tag, so once a slower version is
tagged, it is the reference, and no later night reports it. With the commit
at the head of `main`, run it by hand (about 35 minutes), then find its run
by the commit:

```text
gh workflow run nightly.yml --ref main
gh run list --workflow nightly.yml --commit "$(git rev-parse HEAD)"
```

A run by hand opens no issue when it fails: look at its result. If only
`benchmarks` fails, for a slowdown accepted on purpose, write it in
`CHANGELOG.md` with its number (the benchmark, and by how many percent);
that change alone needs no other nightly.

The first publication, which cannot be taken back (a version of a crate can be
yanked, not replaced):

1. Release as above, from a clean checkout of the tag. In its commit, the
   install lines of the crates' own pages (the four files above) already say
   `rhizoid-io = "X.Y"`, `rhizoid-source = "X.Y"` and
   `cargo install rhizoid-cli`, without "not on crates.io yet": they are
   published with the crates.
2. `cargo publish --workspace --dry-run` packages and builds every crate as it
   will be published. CI runs the same.
3. `cargo login`, then `cargo publish --workspace`: cargo publishes the crates
   in the order they need each other.
4. Add the `CARGO_REGISTRY_TOKEN` secret, put `push: branches: [main]` back in
   `release-plz.yml`, and replace the `git` dependencies and the
   `cargo install --git` lines of `README.md` and of the website
   (`installation.md`, `wasm.md`, `command-line.md`) by `rhizoid-io = "X.Y"`
   and `cargo install rhizoid-cli`.

By contributing you agree that your contribution is licensed under the
project's MIT license. The [code of conduct](CODE_OF_CONDUCT.md) applies to
everyone.
