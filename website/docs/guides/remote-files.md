---
sidebar_position: 13
---

# Remote files

Remote files are read in pieces, like local ones: opening a 10 GB file on a web
server and reading one branch transfers that branch.

```rust,no_run
use rhizoid_io::{File, ReadOptions};

# fn main() -> rhizoid_io::Result<()> {
// Feature `http`.
let file = File::open_url("https://example.org/data/events.root", ReadOptions::new())?;
// Feature `xrootd`.
let file = File::open_url("root://eospublic.cern.ch//eos/opendata/some/file.root", ReadOptions::new())?;
// Feature `dcap`.
let file = File::open_url("dcap://door.example.org/pnfs/example.org/data/file.root", ReadOptions::new())?;

let met = file.tree("Events")?.column::<f32>("MET_pt")?.read(..)?;
# drop(met);
# Ok(())
# }
```

`open_url` builds the source, wraps it for remote reading, and opens the file.
It also takes `file://` URLs, the local file, and WebDAV's `dav://` and `davs://`,
read as `http://` and `https://`, as ROOT reads them. Object stores (`s3://`,
`gs://`, `az://`) are refused, naming [their crate](object-stores.md); so are
`libdcap`'s tunnels and ROOT's old file daemon (`rootd://`), each naming what to use
instead. Its `ReadOptions` say how: `ReadOptions::http`, `http_pool`, `xrootd`
and `dcap` (credentials included), and `coalesce`, how reads are merged. The files
a tree names are opened with the same options.

The rest of this page is for when you want to change how that is done.

## HTTP

```rust,no_run
use std::time::Duration;
use rhizoid_io::io::{HttpOptions, HttpPoolOptions};
use rhizoid_io::{File, ReadOptions};

# fn main() -> Result<(), Box<dyn std::error::Error>> {
let http = HttpOptions::new()
    .retries(5)
    .backoff(Duration::from_millis(200))
    .max_parallel(8)
    .multi_range(false);          // for servers that mishandle multi-range requests
// At most 16 requests in flight, each failing after 20 s of silence.
let pool = HttpPoolOptions::new().max_in_flight(16).timeout(Duration::from_secs(20));

let options = ReadOptions::new().http(http).http_pool(pool);
let file = File::open_url("https://example.org/events.root", options)?;
# drop(file);
# Ok(())
# }
```

- Several ranges are sent as one multi-range request. If the server ignores them
  and answers with the whole file, the body is not read: the source falls back to
  single ranges, a few at a time. So it does when the server refuses them with
  `501`, `416` or `400` (raw.githubusercontent.com answers `501`).
- At most 8 MiB are asked for at a time, whether in one request or in several single
  ranges. A longer read is made of several requests, one after another, and one that
  fails is made again alone.
- The timeout (`HttpPoolOptions::timeout`), 30 s by default, is for silence: a request
  fails when nothing of its answer comes for that long. A slow link that keeps
  delivering is waited for, however long the whole answer takes.
- Every answer is checked against the request: status, `Content-Range`, total
  length, body length. A short or mislabelled body is never decoded.
- Server errors, rate limits and broken connections are retried with exponential
  backoff; `Retry-After` is honoured.
- The file must not change while it is read. Requests carry the `ETag` (or the
  modification date) seen at open, and those of every answer are compared with it, as
  some servers ignore it: a changed file is an error rather than a mixture of two
  versions. Where the condition is ignored, an answer with another `ETag` and the same
  date is of the same file, on a mirror; of mirrors that agree on neither, only the one
  that answered at open is read: another's answer is asked for again, as often as the
  retries allow. Where it is honoured, a mirror that does not know the `ETag` seen at
  open refuses (`412`), which is an error at once. A server that gives neither is
  trusted, but for the length of the file; so is one that gives no `ETag` and a date
  less than a minute old at open, which may be that of the answer and not of the file.
- A client of yours, for headers every request carries (`Authorization`) or a
  proxy, is given to a source you make yourself
  ([below](#a-source-of-your-own)).
- HTTPS is rustls with graviola, with the operating system's trusted roots; on a
  processor graviola does not run on, `https://` is refused with an `Unsupported`
  error that says so, and `http://` is read
  ([compatibility](../reference/compatibility.md#remote)).

## XRootD

The protocol is implemented here, in Rust, over TCP. There is no `libXrdCl`.

```rust,no_run
use std::time::Duration;
use rhizoid_io::io::XrootdOptions;
use rhizoid_io::{File, ReadOptions};

# fn main() -> Result<(), Box<dyn std::error::Error>> {
let xrootd = XrootdOptions::new()
    .timeout(Duration::from_secs(60))
    .retries(3)
    .max_redirects(16);
let file = File::open_url(
    "root://eospublic.cern.ch//eos/opendata/f.root",
    ReadOptions::new().xrootd(xrootd),
)?;
# drop(file);
# Ok(())
# }
```

- One connection per source, multiplexed: reads from many threads are in flight
  together.
- Redirections (EOS managers send clients to storage nodes) and waits are
  followed.
- A read that fails for a reason that may pass (a lost connection, a timeout, an I/O
  error or an overload of the server) is tried again up to `retries` times, with
  exponential backoff. Each time takes a new connection from the URL given, so that a
  manager may choose another replica. The other reads finish on the old connection, which
  closes with the last of them: there are at most as many connections as reads in flight,
  and one more.
- Several ranges use `kXR_readv`, at most 1024 pieces of at most 2 MiB each.
- Anonymous and `unix` logins; bearer tokens with `xrootd-tls` and GSI with
  `xrootd-gsi` (below). Kerberos is refused with an `Unsupported` error: no
  maintained Kerberos client in pure Rust makes the ticket request XRootD's
  `krb5` sends, and rhizoid binds no C library for it.
- Signed requests (`kXR_sigver`): a server that requires them (`sec.level`)
  says so in its first answer, and after the login each request its level
  names is signed as XRootD's client signs it (SHA-256 of the request, its
  sequence number, its 24-byte header and its data, a write's data only when
  the server asks, `kXR_secOData`), encrypted with the GSI session key. After a
  `unix` or token login there is no key: requests are signed only where the
  server forces it (`sec.level ... force`), with the bare hash. Without a login
  nothing is signed, as with XRootD's server. Nothing to set: it follows the
  server.

### TLS and tokens

With the `xrootd-tls` feature, `roots://` URLs are read over TLS, and so is a
`root://` URL whose server requires it. A server that takes bearer tokens (the `ztn`
protocol of WLCG and SciTokens) is logged in to with one, always over TLS:

```rust,no_run
use rhizoid_io::io::XrootdOptions;
use rhizoid_io::{File, ReadOptions};

# #[cfg(feature = "xrootd-tls")] {
let xrootd = XrootdOptions::new().token(std::env::var("MY_TOKEN")?);
let file = File::open_url(
    "roots://storage.example.org//store/run.root",
    ReadOptions::new().xrootd(xrootd),
)?;
# let _ = file;
# }
# Ok::<(), Box<dyn std::error::Error>>(())
```

`XrootdOptions::new()` reads nothing of the environment, and neither does
`File::open_url`. To find the credentials where XRootD's own client looks, start from
`XrootdOptions::from_env()`, which looks once, when it is called, and keeps what
it finds in the options (the `rhizoid` command does this):

```rust,no_run
use rhizoid_io::io::XrootdOptions;
use rhizoid_io::{File, ReadOptions};

# fn main() -> Result<(), Box<dyn std::error::Error>> {
let file = File::open_url("roots://storage.example.org//store/run.root", ReadOptions::new()
    .xrootd(XrootdOptions::from_env()?))?;
# drop(file);
# Ok(())
# }
```

| | Looked for in, in order |
|---|---|
| The bearer token | `BEARER_TOKEN`; the file `BEARER_TOKEN_FILE` names; `bt_u<uid>` in `XDG_RUNTIME_DIR`, then in `/tmp` |
| The grid's authorities | `XrdSecGSICADIR`; `X509_CERT_DIR`; `/etc/grid-security/certificates` if it is there |
| A bundle of authorities for TLS | `X509_CERT_FILE` (left out where rhizoid's TLS cannot run) |
| The X.509 proxy (GSI) | `XrdSecGSIUSERPROXY`; `X509_USER_PROXY`; `/tmp/x509up_u<uid>` if it is there |

`<uid>` is the user's effective id (on Unix). A file or directory that a variable
names must be there, or `from_env` is an error (`NotFound`); a default place may
be empty. A token or proxy file must be the user's own, a file, and readable by no
one else, or it is refused (`PermissionDenied`); so is a link at
`/tmp/x509up_u<uid>`.

Certificates are checked with the operating system's trusted roots. Grid sites are
often signed by authorities it does not know (IGTF). The grid's directory of
authorities (`XrootdOptions::x509_cert_dir`, such as
`/etc/grid-security/certificates`) is then trusted instead, with its revocation
lists (`<hash>.r0`): a revoked or out-of-date one fails the connection. A list of
version 1 (without extensions) cannot be read for TLS, and is an error; the
grid's are of version 2. `XrootdOptions::tls` comes before the directory, for
TLS only:

| | Trusts |
|---|---|
| `TlsConfig::platform()` | the operating system's roots |
| `TlsConfig::from_pem(bytes)`, `from_pem_file(path)` | the certificates of a PEM bundle, and no other |
| `TlsConfig::new(config)` | whatever your `rustls::ClientConfig` does, with the provider you build it with (`rustls_graviola::default_provider()` is rhizoid's) |

An XRootD server may send its own certificate and none of the chain above it, as
`eospublic.cern.ch` does: then the intermediate authority must be among those
trusted, with the root. A grid certificate directory holds both. A
certificate that does not check is an error, and nothing is sent.

### GSI (X.509 proxies)

With the `xrootd-gsi` feature, a server that asks for GSI (`XrdSecgsi`, the grid's
X.509 login) is logged in to with your proxy, or your certificate and key, in pure
Rust (RustCrypto; no OpenSSL, no Globus):

```rust,no_run
use rhizoid_io::io::XrootdOptions;
use rhizoid_io::{File, ReadOptions};

# #[cfg(feature = "xrootd-gsi")] {
// voms-proxy-init --voms cms   (or grid-proxy-init) made the proxy.
let xrootd = XrootdOptions::new()
    .x509_proxy("/tmp/x509up_u1000")
    .x509_cert_dir("/etc/grid-security/certificates");
let file = File::open_url(
    "root://storage.example.org//store/run.root",
    ReadOptions::new().xrootd(xrootd),
)?;
# let _ = file;
# }
# Ok::<(), Box<dyn std::error::Error>>(())
```

`XrootdOptions::from_env()` finds both where XRootD's client does (above).

- The login is chosen in a fixed order, whatever order the server lists its
  protocols in: a bearer token (`ztn`) when one is given and offered, then `gsi`
  when a proxy (or a certificate and key) is given and offered, then `unix`. XRootD's own client follows the
  server's order. A server that takes none of these is an `Unsupported` error
  that says what to give.
- A proxy, or a certificate and key, given with no directory of authorities, or
  that cannot be used (expired, readable by others, the wrong kind), is an error:
  the login does not fall back to `unix` then.
- The proxy is a PEM file of certificates (the proxy, then the user's certificate)
  and an unencrypted RSA key, as `voms-proxy-init` writes it. Its first
  certificate must be a proxy (RFC 3820, or the older `CN=proxy` form), issued
  by the user's certificate that follows it, each checked by its signature.
- A certificate and key with an unencrypted key (a service's or a robot's; a
  personal `~/.globus/userkey.pem` usually has a passphrase, so make a proxy from
  it instead) log in as they are with `XrootdOptions::x509_cert_and_key(cert,
  key)`, as XRootD's client does with `XrdSecGSICREATEPROXY=0`, to servers of GSI
  version 10600 (XRootD 5.6) and later; older ones are refused, saying to use a
  proxy. The key must be readable by you alone; an encrypted one is refused (no
  passphrase is asked for). `from_env` does not look for them: XRootD's client makes a proxy from
  them, which rhizoid does not do.
- The server's certificate is checked before the proxy's chain or any signature
  is sent (the first message holds the authority's hash and a random tag only).
  It must be valid now; name the host connected to (its alternative names, names
  or addresses, or else XRootD's common name `host/<name>`); allow `serverAuth`
  and signing when it says what its key is for; have no critical extension not
  understood here; and be issued, through authorities of the directory (found by
  their OpenSSL hash, `<hash>.0`, `.1`...), by a root of it. Each authority must
  be valid now and allowed to sign certificates (its key usage and path length).
  Signatures are RSA with SHA-256, SHA-384 or SHA-512 (not SHA-1), keys at least
  2048 bits; a root's signature of itself does not count.
- Each authority's revocation lists (`<hash>.r0`, `.r1`...) are read when there
  are some: one signed by the authority, allowed to sign lists, up to date and
  complete must not revoke the certificate below it. An out-of-date list is an
  error that says to run `fetch-crl`; a delta list is refused.
- A certificate that does not check is a `PermissionDenied` error; there is no
  option to skip the check.
- The server's Diffie-Hellman value and its signature of the client's random tag
  are checked with its key; the session key that encrypts the proxy's chain is
  AES-128. Servers older than GSI version 10400 (XRootD 4.6), which do not sign
  their Diffie-Hellman value, are refused, and so are groups under 2048 bits,
  except over TLS (`roots://`, or a server that requires TLS), which then
  protects the login: there groups from 512 bits are taken, as dCache's xrootd
  door needs (its GSI uses a fixed 512-bit group). The digest named is SHA-256,
  or SHA-1 for a server that offers no SHA-256 (dCache).
- A login the server refuses (XRootD's `kXR_AuthFailed` or `kXR_NotAuthorized`,
  or an error code of GSI's own, as dCache sends for an authority it does not
  trust) is a `PermissionDenied` error, not retried.
- GSI authenticates the login only. Without `roots://` the data is not
  encrypted, and someone in the path can change it, or strip `gsi` from the
  server's offer so that another login is used. Use `roots://` (feature
  `xrootd-tls`) when that matters.
- Delegation: with `XrootdOptions::delegate_proxy(true)` your proxy is
  delegated to the GSI servers you log in to, so that they can act as you (a
  third-party copy, say), as XRootD's client does with
  `XrdSecGSIDELEGPROXY=1`. The server sends a certificate request for a key of
  its own, and a new proxy of your proxy is signed for it (RFC 3820, as
  XRootD's `XrdCryptosslX509SignProxyReq` makes it: your proxy's subject and a
  number, valid as long as your proxy). Off (the default), it is neither asked
  for nor offered, and a server that asks all the same is refused with an
  `Unsupported` error that says how to allow it. A proxy whose path length is 0,
  which RFC 3820 forbids to sign proxies, makes the login fail when delegation
  is allowed (XRootD's client would log in without delegating): `xrdgsiproxy
  init` makes those by default, so give it `-path-length 1`, or use
  `voms-proxy-init`. A certificate and key are never delegated: a proxy signed
  by the certificate itself would last as long as it; a server that asks for
  one is refused.
- After the login the session key signs requests when the server requires it
  (above).
- Not supported: keys other than RSA (XRootD's GSI signs with RSA only, so EC
  keys do not log in with XRootD's own client either); keys encrypted with a
  passphrase; sending the proxy's key itself (`kOptsFwdPxy`); Kerberos (`krb5`).
- Tested against a mock server written from XRootD's sources (which requires
  signed requests and asks for delegation), against an exchange recorded
  between XRootD 6.2.1's own client and server, and weekly in CI against
  Homebrew's newest XRootD server: reads and a write at every signing level,
  a delegated proxy, a certificate and key
  (`tests/data/gsi/xrootd-6.2.1/signed.sh`). EOS takes GSI logins through
  XRootD's own GSI plugin, the one tested here. dCache's xrootd door (its own
  GSI) is tested in CI too, over TLS (`tests/dcache/`).

## dCache (`dcap://`)

dCache's own protocol, dcap, is implemented here too, in Rust, over TCP: there is no
`libdcap`. It needs the `dcap` feature, which is off by default.

```rust,no_run
use std::time::Duration;
use rhizoid_io::io::DcapOptions;
use rhizoid_io::{File, ReadOptions};

# fn main() -> Result<(), Box<dyn std::error::Error>> {
// A file staged from tape opens when it is on disk: give the door that time.
// Each retry waits as long again.
let dcap = DcapOptions::new()
    .timeout(Duration::from_secs(600))
    .retries(1);
let file = File::open_url(
    "dcap://door.example.org:22125/pnfs/example.org/run.root",
    ReadOptions::new().dcap(dcap),
)?;
# drop(file);
# Ok(())
# }
```

- The URL names the door, `dcap://host[:port]/path`; the port is 22125 when it
  names none. The client says hello to the door and asks it to open the file for
  reading; the door answers with the pool that holds the file, and the client
  reads from that pool. Both connections stay open until the source is dropped.
- One range is read with `IOCMD_SEEK_READ`, several with `IOCMD_READV`, at most
  1024 at once, as `libdcap` does. Every answer is checked: the command it
  answers, each block's length, the total.
- The timeout bounds each answer of the door, and the whole answer of the pool to
  each request (at most 16 MiB).
- One request at a time on one connection: reads from many threads take turns.
  Lost connections, timeouts, pool errors and doors that ask to retry are retried
  on a new session, with exponential backoff. A file whose size changed is an
  error.
- The client tells the door its process id and, on Unix, its user's and group's
  ids, as `libdcap` does: a door uses them as the owner of what is written, never
  to authorize.
- `File::open_url` refuses `libdcap`'s Kerberos and password tunnels
  (`krbdcap://`, `ssldcap://`, `telnetdcap://`), `dcaps://` (which `libdcap` does
  not have) and `dcache:` paths of a mounted namespace, with an `Unsupported`
  error that says what to use: `gsidcap://`, plain `dcap://` if the door takes it
  without authentication, `root://` or `https://`, which dCache serves too.
  Kerberos needs a GSSAPI client, of which there is no maintained one in pure
  Rust; dCache has no door for `ssldcap://`.
- dCache ends a vector read early (a range past the end of its copy, a disk
  error) by sending its last answer where bytes were due. The client sees it,
  opens a new session and reads the ranges again one at a time, one request each
  (its retries too), then gives the bytes or reports what the pool or door said,
  at once rather than after the timeout. A single read the pool ends early is an
  error with the pool's words when it gives some.
- It is tested against a test server written from the protocol (`libdcap`, and
  dCache's door and pool), and in CI against dCache 12.1.1 (an anonymous door
  and a GSI door: `tests/dcache/`).

### With GSI (`gsidcap://`)

With the `dcap-gsi` feature, a door that wants a grid certificate is read over
`gsidcap://` (port 22128 when the URL names none), with an X.509 proxy, as
`dccp` reads it:

```rust,no_run
use rhizoid_io::io::DcapOptions;
use rhizoid_io::{File, ReadOptions};

# fn main() -> Result<(), Box<dyn std::error::Error>> {
// The proxy in X509_USER_PROXY or /tmp/x509up_u<uid>, the authorities in
// X509_CERT_DIR or /etc/grid-security/certificates.
let options = DcapOptions::from_env()?;
let file = File::open_url("gsidcap://door.example.org/pnfs/example.org/run.root", ReadOptions::new()
    .dcap(options))?;
# drop(file);
# Ok(())
# }
```

- `DcapOptions::new()` reads nothing of the environment and has no proxy:
  a `gsidcap://` URL needs `from_env()` or `x509_proxy` and `x509_cert_dir`.
  `ReadOptions::dcap` gives them to `File::open_url`, and to the files a tree's
  baskets are in.
- The door's line is TLS, as dCache's GSI door speaks it: the proxy's chain is
  the client's certificate, and every TLS record travels in a text line, as
  `libdcap`'s GSI tunnel sends it. The proxy is not delegated to the door.
- The door's certificate must be issued through the authorities of
  `DcapOptions::x509_cert_dir`, be valid, and name the host of the URL. The
  checks are those of XRootD's GSI login.
- The door's certificate must name the host of the URL as written: `libdcap`
  checks the name the door's address resolves to instead, so a door reached by
  an alias its certificate does not name is refused here.
- A door that closes or resets the line after the handshake, before answering,
  refused the proxy (dCache sends no TLS alert): that is `PermissionDenied`,
  not retried. A user the site does not map to one of its own is refused when
  the file is opened (dCache's door says code 2 and `internalError : login
  failed`): that is `PermissionDenied` too, not `NotFound`.
- The proxy's key must be RSA of 2048 bits or more. The proxy file must be the
  user's own and readable by no one else.
- Only the door's line is authenticated: the pool's connection is plain, as with
  `libdcap`, which is what dCache's pools expect.

## Writing

New files are written to a server through a sink. A file on an XRootD server
can also be [updated in place](updating-files.md#files-on-a-server); one on an
HTTP server cannot.

```rust,no_run
use rhizoid_io::io::{HttpOptions, HttpPool, HttpPoolOptions, HttpSink, XrootdOptions, XrootdSink};
use rhizoid_io::objects::Named;
use rhizoid_io::{FileWriter, WriteOptions};

// XRootD: written as it is produced; closed when the writer is finished.
let url = "root://storage.example.org//store/user/run.root";
let sink = XrootdSink::new(url, XrootdOptions::from_env()?)?;
let file = FileWriter::create_in(sink, "run.root", WriteOptions::new())?;
file.put("note", &Named::new("note", "over XRootD"))?;
file.finish()?;

// HTTP(S), WebDAV: kept in memory, then sent with one PUT.
let url = "https://storage.example.org/store/user/run.root";
let sink = HttpSink::new(url, HttpPool::new(HttpPoolOptions::new())?, HttpOptions::new());
let file = FileWriter::create_in(sink, "run.root", WriteOptions::new())?;
file.put("note", &Named::new("note", "over HTTP"))?;
file.finish()?;      // sent here
# Ok::<(), Box<dyn std::error::Error>>(())
```

| | `XrootdSink` (`xrootd`) | `HttpSink` (`http`) |
|---|---|---|
| Sent | as it is written, in requests of at most 8 MiB | whole, at `finish` |
| Memory | what one write holds | the file |
| A file there already | replaced when the sink is opened | replaced when the file is sent |
| Missing directories | made | as the server decides |
| A failure half way | an error; the server's file is then incomplete | nothing was sent |
| Sent again after a passing failure | no: a write is not repeated on another connection | yes: a `PUT` gives the same file however often it is sent |
| Logins | `unix`, a bearer token over TLS, or an X.509 proxy (`xrootd-gsi`) | what the pool's client carries ([a client of yours](#a-source-of-your-own)) |

The name given to `FileWriter::create_in` is the one the file records as its own.
`WriteOptions::replace_on_finish` is refused there (`Unsupported`). `HttpSink` and the
object stores' sink need no such option: the server's file is as it was until `finish`
sends the new one. With `XrootdSink`, to keep the server's file until the new one is
complete, write the new one to a local disk, and send it once it is finished.
A file on an XRootD server is updated with `FileWriter::update_xrootd`. Object
stores have [their own sink](object-stores.md).

A sink of your own implements `WriteAt` (crate `rhizoid-source`): `write_all_at`
and `flush`. A new file's `finish` calls `sync` (a sink without it is `Unsupported`,
which a new file allows and an update does not), then `close`, once, last, as an
update's commit does: a sink that holds a file open on a server closes it there and
reports the server's error. `close` is also called, once, last, when the writing is
aborted: by `FileWriter::abort`, or by a `finish` that fails (a new file is then left
"not closed", an update undone). An update (`FileWriter::update_in`) also needs
`set_len`, to give the file its size back when it is aborted; a sink without it,
such as one that sends whole files, is refused when the update opens, before
anything is written.

## One request a batch

Each request to a server costs a round trip, so read the columns you need together,
not one after another. A batch (`reader`, `rows`, `par_batches`, `par_rows`) and
`read_columns` fetch the bytes of all their columns with one call to the source, before
they decode any:

```rust
use rhizoid_io::io::Counted;
use rhizoid_io::{File, ReadOptions};

# let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root");
let source = Counted::new(std::fs::read(path)?);
let stats = source.stats_handle();
let tree = File::from_source(source, ReadOptions::new())?.tree("events")?;

let before = stats().calls;
let (x, y) = tree.read_columns::<(f32, f64)>(["f32", "f64"], ..)?;
assert_eq!(stats().calls - before, 1);
# assert_eq!(x.len(), y.len());
# Ok::<(), Box<dyn std::error::Error>>(())
```

152 branches of 8,000 events of a CMS file at CERN, read over XRootD in 3 batches, took
3 calls to the source and 0.5 s, where a call for each branch of each batch, 456 of
them, took 3.4 s (December 2026).

- The compressed bytes of a batch are in memory until it is decoded: of one batch, or
  with `par_batches` and `par_rows`, of about as many as there are threads. For less, read fewer
  entries in each (`batch_size`).
- A chain takes a request for each batch, or for each file with `read_columns`.
- In an `RNTuple`, a batch that ends inside a cluster takes one more request for each
  level of collections or strings in it: their offsets say which pages to fetch.
- A single column takes a request for each branch or `RNTuple` column it is made of.
- Branches whose baskets are in another file are fetched from it one by one.

## Coalescing

A tree's baskets are interleaved, so reading two branches means many small
ranges. Merging them all would download most of the file; merging none would make
thousands of requests. `Coalesce` merges two ranges only if the gap is small
**and** the merged request fetches at most a bounded excess. It stops at 8 MiB, what
an HTTP source asks for at a time:

```rust
use rhizoid_io::io::CoalesceOptions;
use rhizoid_io::{File, ReadOptions};

let default = CoalesceOptions::new();              // 64 KiB gaps, 1.25 × the bytes needed
let generous = default.max_gap(1 << 20).max_over_read(2.0);  // a link where latency is everything
let options = ReadOptions::new().coalesce(generous);  // for `File::open_url`
# let _ = options;
```

`ReadCache` keeps the first 4 KiB of the file and the latest small reads (at most
32, at most 16 MiB), which is what opening a file and walking its directories
needs. Basket reads are not cached.

## Measuring

Wrap any source in `Counted` to see what it was asked for:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root"), "events.root")?;
use rhizoid_io::io::{Coalesce, CoalesceOptions, Counted};
use rhizoid_io::{File, ReadOptions};

let source = Counted::new(std::fs::read("events.root")?);
let stats = source.stats_handle();
let file = File::from_source(Coalesce::new(source, CoalesceOptions::new()), ReadOptions::new())?;

let before = stats();
file.tree("events")?.column::<f32>("f32")?.read(..)?;
let after = stats();
println!("{} calls, {} bytes", after.calls - before.calls, after.bytes - before.bytes);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## A source of your own

`File::open_url` makes the source, and wraps it as remote files are best read:
`Coalesce` merges its reads, and `ReadCache` keeps the head of the file and recent
small reads. The same can be done by hand, for what `ReadOptions` cannot say: a
reqwest client of yours, for headers every request carries (`Authorization`) or a
proxy, or one pool shared by many files. A file opened from a source has no
location, so the files a tree names next to it (its baskets' or its friends') cannot
be opened.

```rust,no_run
use rhizoid_io::io::{Coalesce, CoalesceOptions, HttpOptions, HttpPool, HttpSource, ReadCache};
use rhizoid_io::{File, ReadOptions};

# fn main() -> Result<(), Box<dyn std::error::Error>> {
let client = HttpPool::client_builder()?
    .default_headers(reqwest::header::HeaderMap::new())   // an `Authorization` header, say
    .build()?;
let pool = HttpPool::with_client(client, 16);              // shared by the files that use it

let source = HttpSource::new("https://example.org/events.root", pool, HttpOptions::new())?;
let source = ReadCache::new(Coalesce::new(source, CoalesceOptions::new()));
let file = File::from_source(source, ReadOptions::new())?;
# drop(file);
# Ok(())
# }
```

`XrootdSource::new(url, XrootdOptions)` and `DcapSource::new(url, DcapOptions)`
make the others. `HttpPool::client_builder()` (`AsyncHttpSource::client_builder()`
for async) has rhizoid's user agent, timeout and TLS. reqwest is built here without a
TLS provider of its own, so a client from `reqwest`'s own `Client::builder()` needs
one (`tls_backend_preconfigured`), or reqwest stops the program. A client without
TLS is found out by its first `https://` request, an `Unsupported` error that says
so.

A source of a kind rhizoid does not have implements `ReadAt`. `len` and `read_at` are enough; `read_ranges` is for sources
that can answer several at once:

```rust
use std::io;
use std::ops::Range;
use std::sync::Arc;

use rhizoid_io::io::{FileOffset, ReadAt};
use rhizoid_io::{File, ReadOptions};

/// A source made of two halves of a file.
struct Halves { first: Vec<u8>, second: Vec<u8> }

impl ReadAt for Halves {
    fn len(&self) -> io::Result<u64> {
        Ok((self.first.len() + self.second.len()) as u64)
    }

    fn read_at(&self, range: Range<FileOffset>) -> io::Result<bytes::Bytes> {
        let (a, b) = (range.start.get() as usize, range.end.get() as usize);
        let all: Vec<u8> = self.first.iter().chain(&self.second).copied().collect();
        all.get(a..b)
            .map(bytes::Bytes::copy_from_slice)
            .ok_or_else(|| io::ErrorKind::UnexpectedEof.into())
    }
}

# let data = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root"))?;
let (a, b) = data.split_at(data.len() / 2);
let source = Halves { first: a.to_vec(), second: b.to_vec() };
let file = File::from_source(source, ReadOptions::new())?;
assert_eq!(file.tree("events")?.len(), 1001);
# let _ = Arc::new(0);
# Ok::<(), Box<dyn std::error::Error>>(())
```

The traits live in the small `rhizoid-source` crate, so that a source crate need
not depend on all of rhizoid.

S3, GCS and Azure: [object stores](object-stores.md).
