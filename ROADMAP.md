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

8. **`TF1`s that a formula alone does not make.** `Function1::new`
   writes a function from a formula of x and named or numbered
   parameters. Refused today, saying what to write instead: ROOT's
   shortcuts that add parameters (`gaus`, `expo`, `polN`, …), `NSUM` and
   `CONV`, ranges of parameters, linear parts and lambdas. Functions
   defined in C++ code are only written back, never built; nor is a
   function of sampled points only, which ROOT would draw and evaluate
   from its saved values.
9. **RNTuple attribute sets from scratch.** `merge`, `compact` and
   `copy_from` carry them, but none can be written new: ROOT 6.42 marks
   its API for them a prototype. `merge` also refuses sets of one name
   with other fields, which `hadd` merges into one set of all their
   fields; that needs every column of the set written again.
10. **`merge` and `compact` of what they still refuse:** a tree with a
    branch of references (`fBranchRef`), a branch with fewer entries than
    its tree, and an RNTuple with an extended schema. The command line
    cannot set `ReadOptions::basket_files` either, so from a shell only
    basket files next to the tree's file are read.
11. **Objects of a tree branch whose class the file describes once.**
    They read, but cannot be written back ("no description is known");
    objects of a class with two layouts can.
12. **Class versions for records with `std::optional`, `std::atomic`,
    `std::bitset` or `std::unique_ptr` members.** They are written in
    RNTuples with no class version or checksum.

## Writing: safety

13. **Refuse a class whose base the file has as members.** Writing a
    struct with a base's members as its own fields is refused when the
    file, or rhizoid, has them in that base. The reverse is not: when the
    file already has the members flattened, a struct that models the
    base is written, and ROOT reads one of the two layouts empty. The
    error needs its own advice there.

## Dependencies

14. **Zstandard in pure Rust at ROOT's levels, then no `zstd-c`.** Reading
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
15. **XRootD over TLS without C.** `xrootd-tls` uses rustls with
    aws-lc-rs, which is C and assembly; so the command line is built
    without `xrootd-tls` and `xrootd-gsi`, and cannot read `roots://` or
    log in by GSI. A pure-Rust crypto provider for rustls would let it.

## Not planned

- ROOT 3 and 4 split `TClonesArray`s (`TBranchClones`).
- RNTuples of ROOT's experimental releases (format 0.x).
- Evaluating tree aliases' formulas, adding histograms when merging, or
  any other analysis: rhizoid reads and writes files only.
