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

3. **`gsidcap://` against a real dCache.** `dcap://` is read from dCache
   12.1.1 in CI (the `dcache` job, `tests/dcache/`); `gsidcap://` is
   tested only against a mock door written from libdcap's and dCache's
   sources. The job would need a test authority, a host certificate for
   the door, a proxy and gPlazma's X.509 mapping in the container. There
   is no async dcap source and no fuzz target for it yet.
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

## Dependencies

6. **`rhizoid-object-store` without C.** No other rhizoid crate builds
   C (TLS is graviola's); this one does, because `object_store` 0.14's
   `aws`, `gcp`, `azure` and `http` features each turn on `aws-lc-rs`
   (C), to sign requests (SHA-256, HMAC, RSA for Google's service
   accounts), and reqwest's `rustls` feature, whose provider is
   aws-lc-rs. Its `*-base` features leave both out; then, without a fork,
   rhizoid would have to write:
   - a signing `CryptoProvider` (SHA-256, HMAC-SHA256, RS256 from a PEM
     key), given to each S3, GCS and Azure builder with
     `with_crypto_provider` (the HTTP store signs nothing);
   - an `HttpConnector`: an `HttpService` over a reqwest client with
     graviola. `object_store`'s own (its `reqwest` feature) makes the
     client from `ClientOptions` with reqwest's default provider, which
     stops the program when none is installed for the whole process
     (installing graviola's there is hidden global state, which STYLE.md
     rules out). A connector of rhizoid's gets the `ClientOptions` and
     can read most of them (by `get_config_value`, `get_default_headers`,
     `dns_resolver`), but not the root certificates added with
     `with_root_certificate`, which it would drop silently;
   - the builders behind `ObjectStoreSource::from_url`, made for each
     scheme by rhizoid, since `object_store::parse_url_opts` takes
     neither a provider nor a connector.

   Stores that users build themselves need `object_store`'s `aws`, `gcp`
   or `azure` in their own Cargo.toml, which brings aws-lc-rs anyway.
   Either `object_store` gets features that leave the provider and the
   root certificates to the caller, or rhizoid writes the provider, the
   connector and the builders (new cryptographic code to maintain: the
   user's decision).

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
