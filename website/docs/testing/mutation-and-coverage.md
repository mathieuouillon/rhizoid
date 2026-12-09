---
sidebar_position: 8
---

# Mutation testing and coverage

## Mutation testing

Coverage says a line ran. Mutation testing asks whether anything would notice if it were
wrong: [cargo-mutants](https://mutants.rs) changes the code (a `<` becomes `<=`, a function
returns a default, a match arm disappears), and some test must fail.

Every night, the lines of library code changed since the last release are mutated,
in eight jobs of some hours each (a pull request would wait too long). A surviving mutant
fails the job. The nightly workflow can be run by hand on a branch. Locally:

```bash
cargo install cargo-mutants
cargo mutants -p rhizoid-io -f crates/rhizoid-io/src/tree/write.rs
```

A mutant that cannot change what the library does is excluded in `.cargo/mutants.toml`,
**with the reason**. There are about eighty, mostly of these kinds:

- bit fields that share no bit, where `|` and `^` are the same operation;
- capacity hints, which change allocations and not results;
- guards that another check makes always true;
- class versions older than any existing file;
- limits at sizes no test can allocate.

### What it found

Running it over the decoders and the XRootD client left survivors that became tests, and
some that were bugs: code that no file in the tests reached, because ROOT had never been
asked to write that kind of member. `root_members.root` and `root_ntuple_packed.root` exist
for that reason.

The limits of 1.2.2 went through it afterwards: some fifty mutants of the code that counts
what a read decodes to survived, because the tests checked that *a* limit held and not how
much was counted. They now check it to the byte.

## Coverage {#coverage}

Line coverage of the whole suite, uproot included, is measured on every push with
`cargo llvm-cov`: **88.9 %** when the floor was set (27 November 2026, before 1.1.0), **92.8 %**
on `main` on 9 December 2026; the job fails under **88 %**. The
run's summary shows each crate, and an artifact has the report line by line.

The badge on the README is published by CI itself, to a branch that holds a single JSON
file. There is no third-party service.

ROOT cross-checks run in another job and are not counted, so the figure is lower than it would be with them:
lines that only ROOT's files reach count as missed.
