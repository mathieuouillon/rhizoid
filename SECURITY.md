# Security

rhizoid parses files that may come from anywhere: a file from the web, a
colleague or an experiment's storage must not be able to crash, hang or
exhaust the program reading it.

## What rhizoid promises

For any input bytes, reading with `rhizoid-io`:

- never panics and never aborts, with the two exceptions
  `website/docs/internals/safety.md` gives: a codec's panic in a program
  built with `panic = "abort"`, and, with `deep_threads` on, deep
  recursion when no thread can be started (with it off, the default,
  objects nested past 256 KiB of the caller's stack are a `LimitExceeded`
  error, on a thread of 512 KiB or more);
- uses no `unsafe` code of its own (`unsafe_code = "forbid"` in the
  workspace's lints, which every crate takes); a panic inside a codec,
  another crate's, is returned as an error. Two codecs, zlib-rs and
  structured-zstd, have `unsafe` code, which reads a file's bytes;
- checks every length and count read from a file against `ReadLimits`
  before allocating (`ReadLimits::untrusted()` for files you do not
  trust), and fails with `LimitExceeded` rather than allocating what the
  file claims;
- verifies the checksums ROOT stores (LZ4 blocks, `RNTuple` envelopes and
  pages).

The same holds for what a server sends (HTTP, XRootD, a GSI login, dcap):
it is checked and bounded as a file is.

These hold for every decoder, which are fuzzed (`fuzz/`, every target every
night); each input that ever broke one is replayed on every CI run
(`crates/rhizoid-io/tests/fuzz_regressions.rs`).

No crate builds C code, cryptography included: TLS is graviola's (Rust and
formally verified assembly), GSI and the object stores' signatures
RustCrypto's. graviola needs certain instructions of x86_64 and aarch64
processors; on others TLS is an `Unsupported` error, checked before
graviola is called.

A crash, hang, abort, unbounded allocation or out-of-bounds read on some
input is a security bug. So is a file written by rhizoid that another
reader (ROOT, uproot) misreads in a way an attacker could steer.

## Reporting a vulnerability

Report it privately through GitHub: **Security → Report a vulnerability**
on the repository (private vulnerability reporting). Please include the
input file, or the code that builds it, and the rhizoid version. Do not
open a public issue for it.

You will get an answer within a week. A fix is released as a patch
version of each supported release line, and listed in the
[changelog](CHANGELOG.md), which says what a crafted file could do.

## Supported versions

The latest minor release of each crate gets security fixes.

| Crate | Supported |
|---|---|
| `rhizoid-io`, `rhizoid-derive`, `rhizoid-source`, `rhizoid-cli` | 2.0.x |
| `rhizoid-object-store` | 0.2.x |
