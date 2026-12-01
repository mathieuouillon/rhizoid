---
sidebar_position: 3
---

# Method, and mistakes

Benchmarks of I/O libraries are easy to get wrong in one's own favour. This is how the
numbers here are made, and what went wrong on the way.

## What is measured

The files hold a million events with an `int`, a `float`, and a jagged `float` array of 0
to 8 values, written by rhizoid as a tree with zlib, the same tree with LZ4, and an
RNTuple.

| Benchmark | Operation |
|---|---|
| `open/*` | open the file and count its keys |
| `read/f32/*`, `read/i32/*` | read one branch of a million numbers into a `Vec` |
| `read/jagged_f32/*` | read one branch of a million variable arrays (4 million values) |
| `write/tree/*`, `write/rntuple/*` | write 100,000 events to a new file |

Each reads into memory in the form its library gives users: a `Vec`, a NumPy or awkward
array, a `std::vector` filled entry by entry. Files are in the page cache, so this measures
decompression and decoding, not the disk.

## How

- rhizoid's times are Criterion's mean estimates; uproot's and ROOT's are the best of five
  runs, which favours them slightly.
- Only ratios on one machine mean anything. Absolute numbers are there for scale.
- uproot is timed through its public API and compiled kernels. Python's overhead is in the
  small cases (opening) and not in the large ones.
- ROOT reads entry by entry, because that is its API for a tree. `RDataFrame`, its bulk
  API and implicit multithreading would be faster than what is shown, on several cores.
- rhizoid is measured on **one thread**. With `par_batches` it scales with clusters.

## Mistakes made here

**Two versions, one program.** The first regression gate built the old and the new version
in one target directory. Cargo found the packages unchanged (same names, older file dates)
and ran the same program twice: "no regression", always. It was found by adding a
millisecond of sleep to the new version and seeing nothing. Now each version has its own
directory, and the script stops if the programs are identical.

**Two machines.** Nightly runs on shared runners differ by 30 % between machines. A
comparison with last night's numbers mostly measured which machine it was given.

**The allocator's history.** glibc serves a large buffer either from its heap or from a
fresh `mmap`, whose pages must be zeroed, and it changes its mind depending on what was
freed before. An unrelated change could move a benchmark by 20 %. The thresholds are now
fixed by environment variables while benchmarking.

**The wrong cause.** Page faults seen in a profile were blamed on reading the file. They
came from growing the output array. The fix was to reserve it once, and the first
explanation was corrected in the history.

**One run.** A claim of "10 to 15 % faster" was noise that did not survive alternating
runs, and was withdrawn.

**A build that failed.** A script built the new version, then timed it. When the build
failed, it timed the old one left from before, and reported "no change". It now removes the
program before it builds.

**Our own benchmarks.** Fifteen operations, all of whole columns in data that compresses
well, showed nothing wrong with batches that end inside pages, which took eight times too
long, nor with a `put` that looked at every key. Both were found by timing seventy other
things.

**Fast and wrong.** The change that made those batches ten times faster passed every test,
and gave wrong values in files of ROOT, whose equal pages are stored once. The tests read
only files written here. An independent comparison of the two versions, on files of ROOT,
found it: a faster answer is first compared with the slower one.

The rule that came out of it: a measurement counts when the two programs are known to
differ, they ran alternately on one machine, and the difference is larger than what
separates runs of the same program.
