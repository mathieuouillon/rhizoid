---
sidebar_position: 1
---

# Testing: overview

The question a file library has to answer is not "does it agree with itself?" but
"does it agree with everyone else?". The tests are organised around that.

```mermaid
flowchart TB
    subgraph alone [rhizoid alone]
        direction LR
        U[unit tests] --- P[property tests] --- I[integration tests] --- D[examples]
    end
    subgraph others [against other programs]
        direction LR
        R[ROOT 6.26 to 6.42] --- UP[uproot] --- C[real files]
    end
    subgraph hostile [against hostility]
        direction LR
        F[fuzzing] --- CR[crash harness] --- X[faulty servers]
    end
    subgraph meta [of the tests themselves]
        direction LR
        M[mutation testing] --- COV[coverage]
    end
    alone --> others --> hostile --> meta
```

| Layer | What it checks | How many | Runs |
|---|---|---|---|
| [Unit tests](unit.md) | one module at a time | about 580 | every push, 3 systems |
| [Property tests](unit.md#property-tests) | laws, on random input | 11 groups | every push |
| [Integration tests](integration.md) | the public API, end to end | about 660, in 66 files (64 of `rhizoid-io`) | every push |
| Documentation examples | each Rust example of this site, the READMEs and the API docs | about 190 | every push |
| Compile-fail tests | mistakes the compiler must refuse | 18 | every push |
| [Data-driven cases](integration.md#cases) | a table of files and answers, through every source | 9 tables | every push |
| [Cross-checks with ROOT](cross-checks.md) | both directions, every value | 6 ROOT versions | every push (6.42), every night (all six) |
| [Cross-checks with uproot](cross-checks.md) | both directions | | every push |
| [Corpus](cross-checks.md#the-corpus) | thousands of branches of real files | 58 files | every push; every file of scikit-hep-testdata every night |
| [Fuzzing](fuzzing.md) | no input breaks a decoder | 21 targets | every night, every push (findings) |
| [Crash harness](crash.md) | every crash of an update | every subset of writes | every push |
| [Mutation testing](mutation-and-coverage.md) | that a test notices a change | the lines changed on `main` since the last nightly run that finished, and weekly since the last release | every night and week |
| [Coverage](mutation-and-coverage.md#coverage) | that lines run | floor of 94 % | every push |
| WASM | the same values as native, its depth limit, and writing | 7 tests, under Node | every push |
| [Real servers](continuous-integration.md#every-week) | dCache's dcap, GSI dcap and xrootd doors; XRootD's GSI | 2 jobs | every week |
| [Benchmarks](../benchmarks/results.mdx) | nothing got slower | 19 operations | every night |

"Every push" is each push to a pull request, and `main` after merges: of several in a row,
[only the last may have a run](continuous-integration.md#on-every-pull-request-and-on-main).

## Principles

**A change is done when ROOT and uproot agree with it.** A round trip through one's own
code cannot show a misunderstanding: the same one writes and reads.

**A bug becomes a file.** Every input that ever broke something is kept and replayed.

**Fixtures come from ROOT.** The files in `tests/data` were written by ROOT (or uproot)
from macros kept next to them, with the values printed by ROOT itself. No fixture was
written by rhizoid.

**Tests fail for one reason.** Expected values are written in the test or come from
another program, never from a previous run of the same code. The exception is the WASM
digests, which compare two builds of one code on purpose.

**What is skipped says so.** Tests that need ROOT, uproot or the corpus return early
without them, and the full check prints what it skipped. With `RHIZOID_CORPUS_REQUIRED`,
as CI sets it where it fetched the corpus, the corpus tests fail instead (see
[Running](running.md)).
