# Roadmap

What rhizoid does not do yet and should. Nothing here is started. Each
item follows [STYLE.md](STYLE.md): it must not crash, hide work, or add a
second way to do something. What rhizoid supports today is in
[the compatibility page](website/docs/reference/compatibility.md).

## Remote access

1. **An async dcap source.** `dcap://` and `gsidcap://` are read
   synchronously only, where HTTP and XRootD also read with `async`
   (`File::open_async`).
2. **Proxy delegation over `gsidcap://`.** A door that needs the user's
   proxy to reach other storage cannot get one from rhizoid; the XRootD
   client delegates already (`kXGS_pxyreq`).
3. **Updating files in place on EOS.** `io::XrootdSink::update` is
   tested against XRootD 6.2.1, not EOS.
4. **XRootD third-party copy** (`root://` to `root://`), so that
   `rhizoid copy` between two sites does not route the data through the
   client.
5. **Retries and failover across a list of replicas**, for a file whose
   copies are at several sites.

## Reading: what ROOT reads and rhizoid does not

6. **XRootD with Kerberos login.** A server that takes only `krb5` is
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
7. **dcap with Kerberos** (`krbdcap://`). `dcap://` and `gsidcap://`
   work today; `krbdcap://` is refused, naming what to use instead: it
   needs a GSSAPI client that reads the user's Kerberos credentials
   cache, and there is no maintained one in pure Rust (sspi-rs reads no
   ccache; the `krb5` crate's releases stopped in October 2026, see 6.).
   `ssldcap://` and `telnetdcap://` (passwords) are refused too and not planned: dCache has no door for
   the first, and libdcap's sends a password without checking the
   server.

## Reading and writing

8. **Writing `std::tuple`** for the ROOT versions that read it: ROOT does
   not read one on Linux (see the compatibility page). Which versions and
   platforms do is to be checked before this is planned.
9. **RNTuple attributes and what ROOT 6.38 and 6.40 add to RNTuple**,
   now that the nightly reads with 6.36 and 6.38.

## Reading: classes the file does not describe

10. **Decoders for the classes of the test corpus that do not read.**
   Until then they are kept as their bytes, with a diagnostic (the
   branch of `MGTEvent`s is refused); ROOT cannot read them without the
   experiment's library either.
   - `CalibrationCoefficient` (`uproot-issue-861.root`, version 5): CAEN's
     CoMPASS writes it; its source is not public.
   - MGDO's `MGTRun` (a key, version 2, not described) and `MGTEvent` (a
     tree's objects, described at version 9, but its hand-written
     `Streamer` writes something else) in `uproot-issue-607.root`: MGDO's
     source is in a private repository (github.com/mppmu/MGDO).

## Code that breaks STYLE.md

11. **An update dropped without `finish` or `abort` is undone in `Drop`.**
   Make `abort` the only way to undo it, so that nothing runs hidden in
   `Drop`.
12. **`rhizoid-object-store`'s runtime starts without being asked.** The
   caller passes a runtime, or starts it with a named call.
13. **One way per task.** A file is created three ways
   (`create(path, closure)`, `WriteOptions::create(…).scope(…)` and
   `FileWriter`), and these pairs do one task twice: `tree`/`tree_with`,
   `rntuple`/`rntuple_with`, `File::open`/`ReadOptions::open`,
   `HttpSource::new`/`HttpSource::open`. Keeping one of each breaks the
   API.

## Testing

14. **The mutants that survive**, about 270 on 2026-12-09: 101 in the
   formula parser, 27 in the X.509 code, 23 in `compact`, 21 in dcap's
   GSI and 15 in `merge`.
15. **Paths nothing runs:** the WASM `fetch` source is linted, never
   tested; the MSRV job only checks that the code compiles; the `remote`
   example never runs.

## A viewer

16. **A GUI to explore ROOT files and look at what they hold**, in its own
    crate on top of `rhizoid-io`, local and remote: the keys and
    directories of a file, the branches of a tree and the fields of an
    `RNTuple` with their types, the entries of either as a table, and
    objects drawn as they are stored (histograms, graphs, functions,
    geometries), with what fails to read shown as its error, and a
    tree's branch or an `RNTuple`'s field plotted as a histogram, as
    ROOT's browser draws one. The filling is the viewer's own, for what
    it shows: `rhizoid-io` stays I/O only and gains no histogramming.

## Not planned

- Running EOS in CI: EOS takes GSI logins through XRootD's own GSI
  plugin, which the weekly `xrootd-gsi` job tests against Homebrew's
  newest XRootD (`tests/data/gsi/xrootd-6.2.1/signed.sh`); dCache's
  xrootd door, its own GSI over TLS, is tested by the `dcache` job.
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
