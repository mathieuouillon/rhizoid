# How rhizoid is written

The rules every change follows, whoever writes it, a person or an agent.
When two rules disagree, the earlier one wins.

## The goals, in order

1. **It never crashes.** Not on a damaged file, a hostile file, a full
   disk, a dropped connection or a wrong call.
2. **It does nothing out of sight.** What the library does, the caller
   asked for, and can see in the code they wrote. Rust's ownership and
   borrow checker enforce the order things happen in; no cleanup work
   happens behind the caller's back. This is the opposite of ROOT, where
   objects register themselves, directories own what was read, and files
   are written when something goes out of scope.
3. **Every error says what went wrong, where, and what to do.**
4. **There is one way to do each thing.**
5. **It reads and writes files, nothing more.** No histogramming, no
   analysis engine. Other tools do those things; rhizoid converts data for
   them (Arrow, Polars, CSV, RNTuple).

## 1. Never crash

- `#![forbid(unsafe_code)]` in every crate. A bug gives a wrong answer
  or an error, never memory corruption.
- No `unwrap`, `expect`, `panic!`, `todo!` or `unimplemented!` in library
  code. Clippy denies most of them. Tests may use `unwrap`.
- No indexing that can go out of bounds: use `get` and return an error.
- No arithmetic on numbers read from a file without a check (`checked_*`,
  `try_from`). Casts that can truncate, wrap or lose a sign are denied.
- Every count a file gives is compared with what could be there (the bytes
  left, divided by the smallest element) before anything is allocated.
- Every recursion has a bound, and every loop over file data ends. The
  limits are in `website/docs/internals/safety.md`. Reaching one is a
  `LimitExceeded` error, not a crash.
- Deep structures must not overflow the stack: `Drop` of a deep value is
  iterative, and deep decoding stops with an error past a fixed part of the
  caller's stack, or moves onto a larger thread when the caller asks
  (`deep_threads`).
- An input that broke something becomes a test. A fuzz crash goes to
  `tests/data/fuzz/` and is replayed on every CI run.
- A flaky test is a bug, even in CI only: find why, do not just re-run it.

## 2. Nothing out of sight

- **Work that can fail is a method that returns `Result`, never a `Drop`.**
  Writing, flushing, finishing a tree, closing a file and committing or
  undoing an update are explicit calls (`finish`, `abort`). They take
  `self`, so the borrow checker refuses any use afterwards.
- **`Drop` only releases what the value holds**: memory, a lock, a
  connection. It does no I/O on the user's data and never silently
  discards or completes work. A value that must be finished is
  `#[must_use]`. If it is dropped unfinished, the next call that depends
  on it is an error that names it (for example: "the writer of `events`
  was dropped before `finish`").
- **Borrows express ownership.** A writer borrows the file it writes to,
  so the file cannot be closed while the writer exists. There is no global
  registry, current directory, or object that owns another without the
  types saying so.
- **No global state.** No statics that change behavior, no thread-locals,
  no environment variables read by the library (the test suite may read
  `RHIZOID_*`), except by a call named for it that the caller makes
  (`XrootdOptions::from_env`). Settings are in the call:
  `ReadLimits`, `Decoders`, options structs.
- **No silent fallback.** What is not read is reported, not skipped: an
  opaque value with its bytes, a diagnostic, or an error. A lossy
  conversion is a separate, named call, never a default.
- **No hidden cost.** A call that reads the network, spawns a thread or
  holds a large buffer says so in its documentation.

## 3. Clear errors

- Every error has an `ErrorKind` that a program can match: `Malformed`,
  `LimitExceeded`, `NotFound`, `TypeMismatch`, `Unsupported`,
  `InvalidInput`, and so on. `Other` is a last resort.
- The message names **what** (the key, branch, field, class, entry),
  **where** (the file, the byte offset), **why** (what was expected and
  what was found) and, when there is one, **what to do**. Example:
  "the file was not closed, or is damaged, and is not written from:
  `File::open` recovers…"
- Context is added as the error goes up (innermost first), never replaced.
  An error is never swallowed, and never turned into a default value.
- Errors are plain sentences, lower case, without a final period, in the
  user's words: the branch name, not an internal index.
- A test checks the message of each new error, not only its kind.

## 4. One way to do each thing

- One public function per task. No aliases, no `foo` next to `foo_with`
  doing the same thing, no convenience wrapper that duplicates a call. The
  one exception is the short form of the next rule.
- Options are a struct with `new()` and a method for each setting, not a
  family of functions. How they are given depends on the call:
  - **A call that opens or makes a ROOT file takes none.**
    `File::open(path)` uses the default ones. When something is set, the
    options make the call, as `std::fs::File` and `OpenOptions` do:
    `ReadOptions::new().limits(l).open(path)`. The first is the second with
    `new()`, in one line, and nothing else. `update_xrootd` still takes
    its `XrootdOptions`, which say how to reach the server, not how to
    update the file.
  - **Every other call takes them as its last argument**, set or not: what
    is made in an open file (`tree`, `put_rntuple`), and the parts of `io`
    a caller puts together (`XrootdSource::new`).
- The docs start from the options only when they set something:
  `ReadOptions::new().open(path)` is written nowhere.
- When a better API replaces an old one, the old one is removed in the
  same change, not deprecated. There are no users yet, so breaking the API
  is fine and needs no migration guide.
- The docs, the examples and the README show the same way. If two pages
  disagree, one of them is a bug.

## 5. Rust

- **Rust names, not ROOT's.** `Axis`, `Hist1<f64>`, `START_BIG_FILE`;
  never ROOT's `T`, `f` or `k` prefixes. ROOT's names appear only as the
  data they are: class and member names in strings (`"TH1D"`, `"fNbins"`).
- `cargo fmt` (edition 2024 style) and
  `cargo clippy --workspace --all-targets --all-features -- -D warnings`,
  with the workspace lints of `Cargo.toml` (`clippy::pedantic` included).
- Every public item is documented (`missing_docs`), and implements `Debug`.
  Nothing is `pub` that need not be (`unreachable_pub`).
- Types make invalid states impossible where they can: a closed file has
  no write methods, a finished writer no longer exists.
- Comments say **why**, in full sentences; the code says what.
- Plain code over clever code. Generics and macros only where they remove
  real duplication.

## 6. Tests

- A change comes with a test that fails without it.
- rhizoid is right when ROOT and uproot agree with it: what it reads is
  checked against them, and what it writes is read back by them.
- Every night, every key, branch and field of the test corpus is read. A
  file that is not read entirely is in `tools/measure-allow.tsv`, with why;
  anything else not read fails the run.
- Fuzzing, mutation testing and a coverage floor run in CI. A surviving
  mutant needs a test, or an entry in `.cargo/mutants.toml` saying why.

## 7. Writing (docs, commits, changelog)

- Short sentences in plain words. Say what it does, not how good it is:
  no "blazingly", no "seamless", no claims without a number. A number
  says what it was measured on and when.
- Examples in the docs and the README compile: they are doctests.
- `CHANGELOG.md` records each user-visible change under the next version.
- Commit titles say what now works, in the present tense: "Read branches
  whose baskets are in another file".

## 8. How changes are made

- One branch and one pull request per change, from `main`. Nothing is
  force-pushed.
- After each significant change, three independent read-only reviews
  (correctness, API and docs, tests); their findings are fixed before the
  pull request.
- A pull request is merged only when every check has passed, at the commit
  the checks ran on.
- Commits written by Claude end with
  `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`, and its pull
  requests with `🤖 Generated with [Claude Code](https://claude.com/claude-code)`.
- **Memory:** a 24 GB machine. One heavy job (build, test, clippy) at a
  time, at most two cargo jobs (`-j 2`), with a memory cap. Remove
  worktrees and their build directories when they are merged.
- Nothing is changed in a checkout someone is working in; new work goes in
  its own worktree.
