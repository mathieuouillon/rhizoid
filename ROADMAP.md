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
3. **dcap with Kerberos** (`krbdcap://`). `dcap://` and `gsidcap://`
   work today; `krbdcap://` is refused, naming what to use instead: it
   needs a GSSAPI client that reads the user's Kerberos credentials
   cache, and there is no maintained one in pure Rust (sspi-rs reads no
   ccache; krb5-rs is not released). `ssldcap://` and `telnetdcap://`
   (passwords) are refused too and not planned: dCache has no door for
   the first, and libdcap's sends a password without checking the
   server. `gsidcap://` delegates no proxy, which a door that needs one
   to reach other storage would want.

## Reading: what is tested only against stand-ins

4. **dcap against a real dCache.** It is tested, `gsidcap://` too,
   against a mock door and pool written from libdcap's and dCache's
   sources, not against dCache:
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

14. **XRootD over TLS without C.** `xrootd-tls` uses rustls with
    aws-lc-rs, which is C and assembly; so the command line is built
    without `xrootd-tls` and `xrootd-gsi`, and cannot read `roots://` or
    log in by GSI. A pure-Rust crypto provider for rustls would let it.

## Not planned

- ROOT 3 and 4 split `TClonesArray`s (`TBranchClones`).
- RNTuples of ROOT's experimental releases (format 0.x).
- Evaluating tree aliases' formulas, adding histograms when merging, or
  any other analysis: rhizoid reads and writes files only.
