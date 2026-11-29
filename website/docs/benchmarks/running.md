---
sidebar_position: 2
---

# Running the benchmarks

## rhizoid alone

```bash
cargo bench -p rhizoid-io --bench io
cargo bench -p rhizoid-io --bench io -- read/jagged      # some of them
```

[Criterion](https://docs.rs/criterion) prints means with confidence intervals and
compares with the previous run. The files read are generated once, into
`RHIZOID_BENCH_DATA` (by default a directory of the system's temporary directory).

## Against uproot and ROOT

After the command above:

```bash
python3 crates/rhizoid-io/benches/compare.py --root root
```

It times uproot and ROOT on **the same files** and prints a Markdown table. It needs
`uproot`, `awkward` and, for ROOT's column, a `root` executable. ROOT runs a compiled
macro, `compare_root.C`.

## Against an older version

```bash
tools/bench-compare.sh                # the last tag against the working tree
tools/bench-compare.sh v1.2.0         # another base
ROUNDS=5 BENCH_ARGS='read/' tools/bench-compare.sh
```

It builds both versions, each in its own target directory, runs them alternately
(`ROUNDS` times each, 3 by default) and prints both medians. It fails if a benchmark is
more than 15 % slower **and** the fastest run of the new version is slower than the
slowest of the old.

The nightly runs it. If it fails for a change that is worth its price, the next tag
becomes the new base.
