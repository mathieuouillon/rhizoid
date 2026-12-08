# Roadmap

What rhizoid does not do yet and should. Nothing here is started. Each
item follows [STYLE.md](STYLE.md): it must not crash, hide work, or add a
second way to do something. What rhizoid supports today is in
[the compatibility page](website/docs/reference/compatibility.md).

## Reading: what ROOT reads and rhizoid does not

1. **References through friend trees.** `Tree::references` follows the
   table of references of the tree itself. ROOT also searches the tables
   of its friend trees; rhizoid does not open friends.
2. **XRootD with Kerberos login, GSI delegation and signed requests.**
   Anonymous, `unix`, TLS, bearer tokens and GSI proxies work today. A
   server that asks for a delegated proxy (`kXGS_pxyreq`) or for signed
   requests (`kXR_sigver`) is refused, and so are user certificates that
   are not proxies and keys other than RSA.
3. **dcap with authentication** (`gsidcap://`, `ssldcap://`,
   `krbdcap://`). Plain `dcap://` works today; these are refused, naming
   what to use instead. The client sends no uid or gid either, so a door
   that maps users by them sees nobody.

## Reading: what is tested only against stand-ins

4. **dcap against a real dCache.** It is tested against a mock door and
   pool written from libdcap's and dCache's sources, not against dCache:
   the local ROOT has no dCache support to compare with. A vector read
   that comes back short ends in a timeout, where a real door may say
   more. There is no async source and no fuzz target for it yet.
5. **GSI against EOS and dCache.** It is tested against a mock server, an
   exchange recorded with XRootD 6.2.1, and once by hand against an
   XRootD 6.2.1 server. A CI job with a real `xrootd` and a test
   authority would keep that last check running.
6. **The nightly corpus run does not call `Tree::references`.** A damaged
   table of references in a corpus file would go unnoticed; the
   measuring tool should follow the references of trees that have one.

## Reading: classes the file does not describe

7. **Decoders for the classes of the test corpus that do not read:**
   STAR's `StIOEvent` and `CalibrationCoefficient`, MGDO's `MGTRun` and
   `MGTEvent`, nEXO's `SmartRef`. Each needs the experiment's `Streamer`
   source; ROOT cannot read them without the experiment's library either.
   Until then they are kept as their bytes, with a diagnostic.

## Writing: what ROOT writes and rhizoid does not

8. **RNTuples: `std::atomic`, `std::bitset`, `std::unique_ptr`.**
9. **RNTuples: attribute sets** (experimental in ROOT 6.42). Today an
   update keeps them; `merge` and `compact` refuse them.
10. **`TF1` built from scratch.** Only a `TF1` that was read can be
    written back.
11. **Updating a remote file in place** (XRootD, HTTP). Remote files can
    only be written new today.
12. **`merge` and `compact` of what they refuse today:** RNTuples with
    blobs in several keys, trees with baskets in another file or still in
    memory (`AutoSave`), trees of g4tools files.
13. **Objects of a tree branch whose class the file describes once.**
    They read, but cannot be written back ("no description is known");
    objects of a class with two layouts can.

## Writing: safety

14. **Refuse writing a ROOT class in another layout.** A struct deriving
    `Root` with a flat field writes that field as its own member, where
    ROOT's class has it in a base. ROOT then reads the file with the
    wrong layout. Writing such a struct should be an error that says to
    model the base with `#[root(base)]`, when the file, or rhizoid,
    already describes the class with another checksum. Two structs whose
    members differ only by name are one layout, as when reading: they
    are written side by side and read back with the first.

## Dependencies

15. **Zstandard in pure Rust at ROOT's levels, then no `zstd-c`.** Reading
    is pure Rust (`ruzstd`). Writing is too by default, with `ruzstd` and
    rhizoid's own match finder (`compress/matcher.rs`), but files are 10 to
    25 % larger than ROOT's; the `zstd-c` feature uses the C library to
    match them. [`structured-zstd`](https://crates.io/crates/structured-zstd),
    a fork of `ruzstd`, has every standard level, numbered as the C
    library's. Benchmark it against `zstd-c` on rhizoid's baskets and
    pages: size, write speed, and that ROOT and uproot read what it writes.
    If it comes within a few percent, write with it, and remove `zstd-c`
    and the match finder: one way to write Zstandard, and no C dependency.
    If not, keep the gap documented.
16. **XRootD over TLS without C.** `xrootd-tls` uses rustls with
    aws-lc-rs, which is C and assembly; so the command line is built
    without `xrootd-tls` and `xrootd-gsi`, and cannot read `roots://` or
    log in by GSI. A pure-Rust crypto provider for rustls would let it.

## Not planned

- ROOT 3 and 4 split `TClonesArray`s (`TBranchClones`).
- RNTuples of ROOT's experimental releases (format 0.x).
- Evaluating tree aliases' formulas, adding histograms when merging, or
  any other analysis: rhizoid reads and writes files only.
