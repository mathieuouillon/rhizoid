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
3. **Updating files in place on EOS.** `FileWriter::update_xrootd` is
   tested against XRootD 6.2.1, not EOS.
4. **XRootD third-party copy** (`root://` to `root://`), so that a copy
   between two sites does not route the data through the client.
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

8. **Merging classes with 64-bit members written on Linux and on macOS.**
   ROOT describes a `std::uint64_t` member as `unsigned long` on Linux and
   `unsigned long long` on macOS (`std::int64_t` likewise), so one class has
   two checksums at one version, and `merge` and `copy_from` refuse the second
   file ("described otherwise here already") though the bytes are the same.
   `ROOT::RNTuple`, the anchor of every `RNTuple`, is taken already. For
   other classes, which description objects find (by version, or by the
   checksum they say) must be checked with ROOT on both.
9. **The formulas `Function1::new` takes and ROOT does not**, and two it
    names differently (ROOT 6.42.00, December 2026). Parentheses that do
    not match (`gaus)`, `)x)^2`) crash ROOT or make it loop, also when it
    reads the file, and `2^^^3` does not compile in it. Nor does a power
    beside a comma: ROOT makes `max(pow(x,2,3))` of `max(x^2,3)`, as a
    comma does not end what it raises. Each is to be refused, saying why
    (the last is read with the power in parentheses: `max((x^3),3.)`).
    And ROOT names the parameters of `gaus[x,x]` and
    `bigaus[x,x]` alone (`Constant`, `MeanX`, `SigmaX`, `MeanY`, `SigmaY`,
    and `Rho`), where rhizoid leaves them `p0`, `p1`, ….

## Reading: classes the file does not describe

10. **Decoders for the two classes of the test corpus that do not read.**
   They are kept as their bytes, with a diagnostic; ROOT cannot read them
   without their library either. Each has one object there, and no public
   description was found: what is missing is the members' names and types,
   from a source or from other files.
   - `CalibrationCoefficient` (`uproot-issue-861.root`, version 5, written
     by CAEN's CoMPASS): its 44 bytes fit a header, a `TObject`, three
     `double`s (0.66093, 0.17152, 3.6e-8) and a `TString` (`keV`).
   - MGDO's `MGTRun` (`uproot-issue-607.root`, version 2; source in a
     private repository, github.com/mppmu/MGDO): its 105 bytes fit a
     header; an `MGTDataObject`, empty; 8 bytes, two `int`s (0 and 1000) or
     one `Long64_t` (1000); three `TString`s; and two 8-byte numbers, the
     run's start and end in Unix seconds to all appearances. The run's
     number, 50 in the file's name, is not among them.

## Testing

11. **The mutants that survive**, about 120 on 2026-12-09 once those of the
   formula parser, the X.509 code and dcap's GSI were killed or excluded:
   23 in `compact` and 15 in `merge`.

## A viewer

12. **A GUI to explore ROOT files and look at what they hold**, in its own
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
- Writing collections as SoA fields (format 1.0.2's field flag 0x08, ROOT
  6.40): the flag names the in-memory layout of a C++ class, which a Rust
  type does not have. rhizoid writes the `std::vector` of the record type,
  which is the same on disk, and reads SoA fields as that vector.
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
- A `std::tuple` in an object, or in a collection kept whole: ROOT
  without a dictionary reads one only as its own C++ library lays it out
  (backwards on Linux, forwards on macOS), so no layout is read right by
  every ROOT (measured with 6.26 to 6.42; see the compatibility page).
  Tuples are written split into branches, and in RNTuples.
- Building an `NSUM` `TF1`: ROOT stores the integral of each term over the
  range, which only evaluating the terms gives.
