# Roadmap

What rhizoid does not do yet and should. Nothing here is started. Each
item follows [STYLE.md](STYLE.md): it must not crash, hide work, or add a
second way to do something. What rhizoid supports today is in
[the compatibility page](website/docs/reference/compatibility.md).

## Reading: what ROOT reads and rhizoid does not

1. **XRootD with Kerberos login.** A server that takes only `krb5` is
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
2. **dcap with Kerberos** (`krbdcap://`). `dcap://` and `gsidcap://`
   work today; `krbdcap://` is refused, naming what to use instead: it
   needs a GSSAPI client that reads the user's Kerberos credentials
   cache, and there is no maintained one in pure Rust (sspi-rs reads no
   ccache; krb5-rs is not released). `ssldcap://` and `telnetdcap://`
   (passwords) are refused too and not planned: dCache has no door for
   the first, and libdcap's sends a password without checking the
   server. `gsidcap://` delegates no proxy, which a door that needs one
   to reach other storage would want.

## Reading: what is tested only against stand-ins

3. **dcap against a real dCache.** It is tested, `gsidcap://` too,
   against a mock door and pool written from libdcap's and dCache's
   sources, not against dCache:
   the local ROOT has no dCache support to compare with. A vector read
   that comes back short ends in a timeout, where a real door may say
   more. There is no async source and no fuzz target for it yet.
4. **GSI against EOS and dCache.** It is tested against a mock server, an
   exchange recorded with XRootD 6.2.1, and by hand against an XRootD
   6.2.1 server (signed requests, delegation, a certificate and key:
   `tests/data/gsi/xrootd-6.2.1/signed.sh`). A CI job with a real
   `xrootd` and a test authority would keep that last check running.

## Reading: classes the file does not describe

5. **Decoders for the classes of the test corpus that do not read:**
   STAR's `StIOEvent` and `CalibrationCoefficient`, MGDO's `MGTRun` and
   `MGTEvent`, nEXO's `SmartRef`. Each needs the experiment's `Streamer`
   source; ROOT cannot read them without the experiment's library either.
   Until then they are kept as their bytes, with a diagnostic.

## Writing: what ROOT writes and rhizoid does not

6. **`TF1`s that a formula alone does not make.** `Function1::new`
   writes a function from a formula of x and named or numbered
   parameters. Refused today, saying what to write instead: ROOT's
   shortcuts that add parameters (`gaus`, `expo`, `polN`, …), `NSUM` and
   `CONV`, ranges of parameters, linear parts and lambdas. Functions
   defined in C++ code are only written back, never built; nor is a
   function of sampled points only, which ROOT would draw and evaluate
   from its saved values.
7. **RNTuple attribute sets from scratch.** `merge`, `compact` and
   `copy_from` carry them, but none can be written new: ROOT 6.42 marks
   its API for them a prototype. `merge` also refuses sets of one name
   with other fields, which `hadd` merges into one set of all their
   fields; that needs every column of the set written again.
8. **`merge` and `compact` of what they still refuse:** a tree with a
   branch of references (`fBranchRef`), a branch with fewer entries than
   its tree, and an RNTuple with an extended schema. The command line
   cannot set `ReadOptions::other_files` either, so from a shell only
   the files a tree names next to its own are read (of baskets and of
   friends).
9. **Objects of a tree branch whose class the file describes once.**
   They read, but cannot be written back ("no description is known");
   objects of a class with two layouts can.
10. **Class versions for records with collections of `std::atomic`,
    `std::bitset`, `std::optional` or `std::unique_ptr`.** A record with
    a member that is an array, vector, set, map, pair or tuple of these,
    or an optional value or pointer of one of them or of an enum
    (`Vec<Owned<T>>`, `[AtomicI32; 3]`, `Option<Owned<T>>`, `Owned<E>`),
    is written in RNTuples with no class version or checksum: rhizoid has
    no ROOT name for these types yet.

## Writing: safety

11. **Refuse a base added or removed between class versions.** ROOT
    6.42, without the class's dictionary, reads one of two versions
    empty or wrong when one derives from a base and the other does not,
    even when no member clashes (`Hit` v1 `{fId, fE}` beside v2 deriving
    from `TObject` reads v1 as `0 0`). rhizoid refuses only the layouts
    where a base's members clash with the class's own.

## Dependencies

12. **XRootD over TLS without C.** `xrootd-tls` uses rustls with
    aws-lc-rs, which is C and assembly; so the command line is built
    without `xrootd-tls` and `xrootd-gsi`, and cannot read `roots://` or
    log in by GSI. A pure-Rust crypto provider for rustls would let it.

## Not planned

- ROOT 3 and 4 split `TClonesArray`s (`TBranchClones`).
- RNTuples of ROOT's experimental releases (format 0.x).
- Evaluating tree aliases' formulas, adding histograms when merging, or
  any other analysis: rhizoid reads and writes files only.
