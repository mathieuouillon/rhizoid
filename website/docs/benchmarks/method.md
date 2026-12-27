---
sidebar_position: 3
---

# Method

Benchmarks of I/O libraries are easy to get wrong in one's own favour. This is how the
numbers here are made, and the rules that keep them right.

## What is measured

The files hold a million events with an `int`, a `float`, and a jagged `float` array of 0
to 8 values, written by rhizoid as a tree with zlib, the same tree with LZ4, and an
RNTuple.

The wide files hold 16,000 events of 169 branches, in clusters of 4,000: once with LZMA
at level 9, as CMS writes its NanoAOD, and once with Zstandard at level 5, as ATLAS does.

| Benchmark | Operation |
|---|---|
| `open/*` | open the file and count its keys |
| `read/f32/*`, `read/i32/*` | read one branch of a million numbers into a `Vec` |
| `read/jagged_f32/*` | read one branch of a million variable arrays (4 million values) |
| `read/value_f32/*`, `read/value_jagged_f32/*` | the same two branches of the LZ4 tree, read one entry at a time as `Value`s, as objects are read |
| `read/wide/lzma`, `read/wide/zstd` | read every branch of a wide file, a cluster at a time |
| `write/tree/*`, `write/rntuple/*` | write 100,000 events to a new file |

Each reads into memory in the form its library gives users: a `Vec`, a NumPy or awkward
array, a `std::vector` filled entry by entry. For the wide files, ROOT calls
`TBranch::GetEntry` on every branch of every entry, into buffers that the next entry
overwrites, and rhizoid drops each batch once read; uproot keeps the arrays of all the
entries. Files are in the page cache, so this measures decompression and decoding, not the
disk.

In every run that reads, uproot and ROOT open the file first. So does rhizoid for `open/*`
and `read/wide/*`; for the other `read/*` it opens the file and its tree or RNTuple once,
before the timing, which favours it slightly.

### How the wide files are made

Their values are random, from a fixed seed, but follow a simulated NanoAODv9 file of CMS:
about 7 jets, 1.2 electrons and 0.9 muons an event, whose arrays share a counter each;
two arrays of weights with a counter of their own; momenta ever rarer as they grow;
floats that keep 4 to 22 bits of mantissa; trigger flags that are mostly false. Beside
the first 15,964 events (whole baskets) of the `Muon_*`, `Electron_*`, `Jet_*` and
`MET_*` branches of that file, measured with uproot on 25 December 2026:

| | CMS's file | `wide_lzma` | `wide_zstd` |
|---|---:|---:|---:|
| branches | 171 | 169 | 169 |
| uncompressed | 37.2 MB | 36.1 MB | 36.1 MB |
| compressed | 9.3 MB | 8.6 MB | 12.8 MB |
| ratio | 4.0 | 4.2 | 2.8 |
| of the jets' floats | 3.2 | 3.5 | 2.5 |
| of the jets' `int`s | 15.1 | 14.7 | 8.0 |
| of the muons' `bool`s | 7.0 | 7.9 | 3.4 |
| baskets | 1,110 | 676 | 676 |
| basket, uncompressed, on average | 33 kB | 53 kB | 53 kB |

CMS's file has more baskets because the first of its clusters are short, and because some
branches have two baskets a cluster.

## How

- rhizoid's times are Criterion's mean estimates; uproot's and ROOT's are the best of five
  runs, which favours them slightly.
- Only ratios on one machine mean anything. Absolute numbers are there for scale.
- uproot is timed through its public API and compiled kernels. Python's overhead is in the
  small cases (opening) and not in the large ones.
- ROOT reads entry by entry, because that is its API for a tree. `RDataFrame`, its bulk
  API and implicit multithreading would be faster than what is shown, on several cores.
- rhizoid is measured on **one thread**. With `par_batches` it scales with clusters.

## Rules

**Each version builds in its own directory.** In one target directory, Cargo finds the
packages of the second checkout unchanged (the same names, older file dates) and runs the
same program twice, which always shows no regression. `tools/bench-compare.sh` gives each
version its own directory, and stops if the two programs are identical.

**Both versions run on one machine, alternately.** Shared runners are not one machine: in 13
runs of the nightly from 15 to 26 December 2026, the slowest time of the same v2.0.0 was 1.7
to 3.4 times its fastest, by the benchmark (2.9 times for opening a file). A comparison with
numbers of another night mostly measures which machine it was given. The nightly builds the
last tag and the new commit and runs them in turn, each first in every other round.

**The processor is named.** Even in turn on one machine, the change can depend on its model:
on 1 December 2026, one commit wrote an RNTuple 17 % slower on an EPYC 9V45, and less than
1 % faster on two EPYC 9V74. `tools/bench-compare.sh` prints the model with its table.

**The allocator's thresholds are fixed.** glibc serves a large buffer either from its heap
or from a fresh `mmap`, whose pages must be zeroed, and it chooses by what was freed
before: an unrelated change can move a benchmark by 20 %. While benchmarking, environment
variables (`MALLOC_MMAP_THRESHOLD_`, `MALLOC_TRIM_THRESHOLD_`) fix the thresholds.

**A cost is placed by measuring it.** Page faults seen in a profile can come from growing
the output array rather than from reading the file; an explanation is checked before it is
written down.

**One run proves nothing.** A difference of 10 to 15 % can be noise; it counts only if it
survives alternating runs.

**A failed build stops the comparison.** A program left from before would otherwise be
timed as the new one, and report no change. The script builds into a new directory and
stops on any error.

**Other operations are timed too.** The benchmarks above read whole columns of data that
compresses well; they do not show batches that end inside pages, or a `put` that looks at
every key. Changes are also timed on the operations they touch.

**A faster answer is first compared with the slower one.** Tests of files written here do
not cover ROOT's files, whose equal pages are stored once: a change can pass every test
and give wrong values there. Each version's results, on ROOT's files, are compared.

A measurement counts when the two programs are known to differ, they ran alternately on
one machine, and the difference is larger than what separates runs of the same program.
