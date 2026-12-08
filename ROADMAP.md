# Roadmap

What rhizoid does not do yet and should. Nothing here is started. Each
item follows [STYLE.md](STYLE.md): it must not crash, hide work, or add a
second way to do something. What rhizoid supports today is in
[the compatibility page](website/docs/reference/compatibility.md).

## Reading: what ROOT reads and rhizoid does not

1. **References through friend trees.** `Tree::references` follows the
   table of references of the tree itself. ROOT also searches the tables
   of its friend trees; rhizoid does not open friends.
2. **XRootD with Kerberos login.** A server that takes only `krb5` is
   refused (`Unsupported`, saying why). XRootD's `krb5` sends a raw
   Kerberos AP-REQ (`krb5_mk_req_extended`, not GSSAPI) made from the
   user's MIT credential cache, so the client needs a ccache reader, a KDC
   client for the service ticket and the AP-REQ encoding. No maintained
   pure-Rust crate does that (checked December 2026): `sspi` (Devolutions)
   makes GSSAPI/SPNEGO tokens and reads no ccache; `picky-krb` has the
   types and crypto only; `kerberos_asn1`, `kerberos_ccache` and
   `kerberos_crypto` have had no release in years; `krb5` 1.0 appeared in
   October 2026 with 21 releases in three days and nothing since; the rest
   bind MIT or Heimdal in C, which rhizoid does not do. When one of them is
   kept up, or `picky-krb` gains a ccache and a KDC client, this is the
   AP-REQ built with it (XRootD's `krb5` gives no key to sign requests
   with: they are signed as after `unix`, only when the server forces it).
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
   exchange recorded with XRootD 6.2.1, and by hand against an XRootD
   6.2.1 server (signed requests, delegation, a certificate and key:
   `tests/data/gsi/xrootd-6.2.1/signed.sh`). A CI job with a real
   `xrootd` and a test authority would keep that last check running.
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
