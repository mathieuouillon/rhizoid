---
sidebar_position: 8
---

# Mutation testing and coverage

## Mutation testing

Coverage says a line ran. Mutation testing asks whether anything would notice if it were
wrong: [cargo-mutants](https://mutants.rs) changes the code (a `<` becomes `<=`, a function
returns a default, a match arm disappears), and some test must fail.

Every night, the lines changed on `main` since the last nightly run of it that finished
(passed or failed: a failure is already in an issue; without one, since a day ago) are
mutated, and every week those changed since the last release
(`.github/workflows/mutants.yml`). A surviving mutant fails the run, which opens an issue.
On a pull request the mutants, half an hour or more, are not run, only counted; run the
workflow by hand on the branch, with `origin/main` as `since`, to test them before the
merge. They are built with every feature, as `.cargo/mutants.toml` says. Locally:

```bash
cargo install cargo-mutants
cargo mutants -p rhizoid-io -f crates/rhizoid-io/src/tree/write.rs
```

A mutant no test can catch is excluded in `.cargo/mutants.toml`, **with the reason**. There
are about two hundred, mostly of these kinds:

- bit fields that share no bit, where `|` and `^` are the same operation;
- capacity hints, which change allocations and not results;
- guards that another check makes always true;
- defaults equal to the value they replace;
- class versions older than any existing file;
- limits at sizes no test can allocate;
- loops that never end, where the run times out instead of a test failing;
- code built only for other systems (off Unix, wasm32) or features the mutants' build leaves out;
- test helpers, which cargo-mutants mutates too.

A mutant that changes only an error's wording or the offset it reports is not excluded: a
test checks the error. Each exclusion names its mutant by column and function, not by line,
since lines move with every edit; a line is named only where two mutants of one function share
their text and column, and the comment says so.

### What it found

Running it over the decoders and the XRootD client left survivors that became tests, and
some that were bugs: code that no file in the tests reached, because ROOT had never been
asked to write that kind of member. `root_members.root` and `root_ntuple_packed.root` exist
for that reason.

The tests of the limits check what a read decodes to, counted to the byte, not only that
*a* limit held: a test that checks only that lets mutants of the code that counts survive.

## Coverage {#coverage}

Line coverage of the whole suite, uproot included, is measured on every pull request with
`cargo llvm-cov`: **88.9 %** on 27 November 2026, before 1.1.0, **92.8 %** on 9 December and
**94.7 %** on 26 December. The job fails under **94 %**, a floor raised by hand when the
figure has stayed a point above it for some weeks. The
run's summary shows each crate, and an artifact has the report line by line.

The badge on the README is published by CI itself, to a branch that holds a single JSON
file. There is no third-party service.

ROOT cross-checks run in another job and are not counted, so the figure is lower than it would be with them:
lines that only ROOT's files reach count as missed.

The run's summary also lists the library lines that a pull request changes (on `main`, the last
merge) and that no test ran, without those of the test modules. The list fails nothing, since
some are checks that cannot fail: the reviewer decides which need a test. Lines that only the
ROOT and corpus jobs run are in it, as neither job is measured. On a checkout of a merge, with
the reports of `cargo llvm-cov` for it:

```bash
python tools/coverage.py coverage.json --changed lcov.info
```
