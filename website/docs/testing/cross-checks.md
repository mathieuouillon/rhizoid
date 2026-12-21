---
sidebar_position: 5
---

# Cross-checks with ROOT and uproot

## They read what rhizoid writes

| Written by rhizoid | Read by |
|---|---|
| objects, trees, user classes, updated files | ROOT 6.26, 6.30, 6.34, 6.36, 6.38, 6.42; uproot (not user classes unsplit) |
| `TH1L`, `TH2L`, `TH3L` | ROOT from 6.32, the first with them |
| RNTuples | ROOT from 6.34; uproot |
| `TF1`s built from a formula or from sampled points | ROOT 6.42: `Eval`, parameters and names as built |
| Formulas rhizoid refuses (brackets that do not match, operators without values, a power beside a comma) | ROOT, each in a process of its own (stopped after a minute, though none was seen to loop): it crashes on them or does not compile them either; written as the error says, it builds them to rhizoid's formula |
| `RNTuple` attribute sets, written new and merged | ROOT 6.42, which marks them experimental |

Reading means: every value, compared with what rhizoid meant to write or with what ROOT
reads from its own file of the same content. And **no warning**: any line with `Warning
in <` or `Error in <` fails the test, which is how a wrong checksum, a wrong byte count or
a missing description shows. One exception: ROOT 6.30's Docker image is built without
FFTW, so it cannot evaluate a convolution (`CONV`); there the two convolutions of
`root_function_kinds.root` are left out, the test says so, and ROOT's two complaints
about them (no `TVirtualFFT` handler, a fall back to a numerical convolution) are
allowed for that file only.

Trees go further. The tree object rhizoid writes is compared **member by member** with
the one ROOT writes for the same rows, so that flags and sizes that no reader complains
about are still right.

## rhizoid reads what they write

Two kinds of test: from fixtures (always), and live (when ROOT is installed), where the
test has *this* ROOT write a file and reads it. The live ones are what makes six versions
of ROOT meaningful: each night, ROOT 6.26 and 6.30 in their own Docker images, 6.34, 6.36
and 6.38 at their latest patch, and 6.42, write histograms, profiles, graphs, functions, trees, split trees of user classes,
and RNTuples (from 6.34), which must read as written.

A test that compiles a macro (ACLiC) builds it in a folder of its own, removed when the
test ends, so that two runs at once, from two checkouts, do not break each other's
builds.

Objects are compared with what ROOT prints of them (`root_dump.C`), every number exactly
(printed to 17 digits), with one exception: the edges of uniform bins, which ROOT computes
as `xmin + i·width`. A ROOT built to fuse that into one rounding (arm64 builds do) gives
edges that differ in the last bits from those of one that rounds twice (x86-64 builds
without FMA, and rhizoid's `Axis::edges`): 2.2e-16 where the other gives 0. So edges
computed by the ROOT at hand agree within 4 ε of the axis's largest edge. What the axis
stores (number of bins, limits, variable edges) is compared exactly.

## The corpus {#the-corpus}

Fixtures are what we thought of. The corpus is what we did not: files from real
experiments and real bug reports, from [scikit-hep-testdata](https://github.com/scikit-hep/scikit-hep-testdata),
written by ROOT 5.23 to 6.38: the 58 files `fetch_corpus.py corpus` fetches.

| Judge | Compared | Result |
|---|---|---|
| ROOT 6.42 | every branch of numbers ROOT reads, in 58 files | **2130 of 2130 match** |
| uproot | every branch | **4178 match, 0 differ** |
| uproot | every RNTuple field, in 30 RNTuples | **1938 match, 0 differ** |

Reports are in the repository:
[against ROOT](https://github.com/mathieuouillon/rhizoid/blob/main/tests/cross/coverage-report.md),
[against uproot](https://github.com/mathieuouillon/rhizoid/blob/main/tests/cross/corpus-report.md),
[RNTuples](https://github.com/mathieuouillon/rhizoid/blob/main/tests/cross/rntuple-report.md).

### How branches are compared with ROOT

`root_sums.C` makes ROOT read each branch in two ways, entry by entry through leaves and
through `TTree::Draw`, and print the number of values and their sum. A match with either
counts. Both are needed because each has blind spots: `Draw` misreads baskets without
entry offsets and takes `char` arrays for strings, and leaves misread STL members of
classes without a dictionary. Every branch lands in a category: match, differ, unsupported,
or not checked because ROOT itself cannot read it. *Differ* fails the test.

### Against uproot

Values are compared in full: shapes, then numbers, with floats by their bits.

## Differential fuzzing

Each night the rows that the [`write_rows`](fuzzing.md) fuzzer found interesting are
written to files, up to 500 of them, and ROOT and uproot must read exactly what rhizoid
wrote. The fuzzer looks for new paths in the writer; the judges say whether the result
means what it should.

## What this found

Some of the bugs the cross-checks caught, none of which a round trip could:

- RNTuple cardinality fields had a wrong first value in every cluster after the first.
- zlib at level 1 left far more data uncompressed than ROOT's own.
- `fEntryOffsetLen` of zero, which made ROOT read no offsets.
- Map objects that hid the classes first written inside them.
