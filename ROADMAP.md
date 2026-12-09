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

5. **Decoders for the classes of the test corpus that do not read.**
   Until then they are kept as their bytes, with a diagnostic (the
   branch of `MGTEvent`s is refused); ROOT cannot read them without the
   experiment's library either.
   - `CalibrationCoefficient` (`uproot-issue-861.root`, version 5): CAEN's
     CoMPASS writes it; its source is not public.
   - MGDO's `MGTRun` (a key, version 2, not described) and `MGTEvent` (a
     tree's objects, described at version 9, but its hand-written
     `Streamer` writes something else) in `uproot-issue-607.root`: MGDO's
     source is in a private repository (github.com/mppmu/MGDO).

## Writing: what ROOT writes and rhizoid does not

6. **RNTuple attribute sets from scratch.** `merge`, `compact` and
   `copy_from` carry them, but none can be written new: ROOT 6.42 marks
   its API for them a prototype. `merge` also refuses sets of one name
   with other fields, which `hadd` merges into one set of all their
   fields; that needs every column of the set written again.

## Dependencies

7. **XRootD over TLS without C.** `xrootd-tls` uses rustls with
   aws-lc-rs, which is C and assembly; so the command line is built
   without `xrootd-tls` and `xrootd-gsi`, and cannot read `roots://` or
   log in by GSI. A pure-Rust crypto provider for rustls would let it.

## Not planned

- ROOT 3 and 4 split `TClonesArray`s (`TBranchClones`).
- RNTuples of ROOT's experimental releases (format 0.x).
- Evaluating tree aliases' formulas, adding histograms when merging, or
  any other analysis: rhizoid reads and writes files only.
- Class versions for records with members ROOT 6.42 makes no dictionary
  for: a collection of `std::atomic`s, or of items holding a
  `std::unique_ptr` other than as the item itself
  (`Vec<Option<Owned<T>>>`, `Vec<(i32, Owned<T>)>`), and an array
  holding a `std::unique_ptr` (ROOT makes one for an array of vectors of
  them, `std::vector<std::unique_ptr<T>> fM[2]`, but hashes it without
  the deleter). No C++ class of these has a version for ROOT to
  check, so their RNTuple fields have none.
- Building a `TF1` defined in C++ code: ROOT needs the code to evaluate
  it, and a file holds only its parameters and saved values. Read, it is
  written back; `Function1::sampled` writes values alone.
- Building an `NSUM` `TF1`: ROOT stores the integral of each term over the
  range, which only evaluating the terms gives.
