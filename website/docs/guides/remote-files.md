---
sidebar_position: 13
---

# Remote files

Remote files are read in pieces, like local ones: opening a 10 GB file on a web
server and reading one branch transfers that branch.

```rust,no_run
use rhizoid_io::File;

# fn main() -> rhizoid_io::Result<()> {
// Feature `http`.
let file = File::open_url("https://example.org/data/events.root")?;
// Feature `xrootd`.
let file = File::open_url("root://eospublic.cern.ch//eos/opendata/some/file.root")?;
// Feature `dcap`.
let file = File::open_url("dcap://door.example.org/pnfs/example.org/data/file.root")?;

let met = file.tree("Events")?.column::<f32>("MET_pt")?.read(..)?;
# drop(met);
# Ok(())
# }
```

`open_url` builds the source, wraps it for remote reading, and opens the file.
The rest of this page is for when you want to change how that is done.

## HTTP

```rust,no_run
use std::time::Duration;
use rhizoid_io::io::{Coalesce, HttpOptions, HttpPool, HttpSource, ReadCache};
use rhizoid_io::{File, ReadOptions};

# fn main() -> Result<(), Box<dyn std::error::Error>> {
// One pool shared by many files: one client, at most 16 requests in flight.
let pool = HttpPool::with_limits(16, Duration::from_secs(20))?;
let options = HttpOptions::default()
    .retries(5)
    .backoff(Duration::from_millis(200))
    .max_parallel(8)
    .multi_range(false);          // for servers that mishandle multi-range requests

let source = HttpSource::with("https://example.org/events.root", pool, options)?;
let file = File::from_source(ReadCache::new(Coalesce::new(source)))?;
# drop(file);
# Ok(())
# }
```

- Several ranges are sent as one multi-range request. If the server ignores them
  and answers with the whole file, the body is not read: the source falls back to
  single ranges, a few at a time. So it does when the server refuses them with
  `501`, `416` or `400` (raw.githubusercontent.com answers `501`).
- Every answer is checked against the request: status, `Content-Range`, total
  length, body length. A short or mislabelled body is never decoded.
- Server errors, rate limits and broken connections are retried with exponential
  backoff; `Retry-After` is honoured.
- The file must not change while it is read. Requests carry the `ETag` (or the
  modification date) seen at open, and a changed file is an error rather than a
  mixture of two versions.

## XRootD

The protocol is implemented here, in Rust, over TCP. There is no `libXrdCl`.

```rust,no_run
use std::time::Duration;
use rhizoid_io::io::{Coalesce, ReadCache, XrootdOptions, XrootdSource};
use rhizoid_io::{File, ReadOptions};

# fn main() -> Result<(), Box<dyn std::error::Error>> {
let options = XrootdOptions::default()
    .timeout(Duration::from_secs(60))
    .retries(3)
    .max_redirects(16);
let source = XrootdSource::with("root://eospublic.cern.ch//eos/opendata/f.root", options)?;
let file = File::from_source(ReadCache::new(Coalesce::new(source)))?;
# drop(file);
# Ok(())
# }
```

- One connection per source, multiplexed: reads from many threads are in flight
  together.
- Redirections (EOS managers send clients to storage nodes) and waits are
  followed.
- Several ranges use `kXR_readv`, at most 1024 pieces of at most 2 MiB each.
- Anonymous and `unix` logins; bearer tokens with `xrootd-tls` and GSI with
  `xrootd-gsi` (below). Kerberos is refused with an `Unsupported` error.

### TLS and tokens

With the `xrootd-tls` feature, `roots://` URLs are read over TLS, and so is a
`root://` URL whose server requires it. A server that takes bearer tokens (the `ztn`
protocol of WLCG and SciTokens) is logged in to with one, always over TLS:

```rust,no_run
use rhizoid_io::io::{XrootdOptions, XrootdSource};

# #[cfg(feature = "xrootd-tls")] {
let options = XrootdOptions::default().token(std::env::var("MY_TOKEN")?);
let source = XrootdSource::with("roots://storage.example.org//store/run.root", options)?;
let file = rhizoid_io::File::from_source(source)?;
# let _ = file;
# }
# Ok::<(), Box<dyn std::error::Error>>(())
```

Without `token`, the token is looked for where XRootD's own client looks: the
`BEARER_TOKEN` variable, the file `BEARER_TOKEN_FILE` names, then `bt_u<uid>` in
`XDG_RUNTIME_DIR` and in `/tmp`. A token file that others can read is refused.

Certificates are checked with the operating system's trusted roots. Grid sites are
often signed by authorities it does not know (IGTF). As XRootD's own client does,
a `roots://` URL then trusts what `X509_CERT_FILE` (a bundle) or `X509_CERT_DIR` (a
directory such as `/etc/grid-security/certificates`) names, when either is set. To
say it in the program:

| | Trusts |
|---|---|
| `TlsConfig::platform()` | the operating system's roots |
| `TlsConfig::from_pem(bytes)`, `from_pem_file(path)` | the certificates of a PEM bundle, and no other |
| `TlsConfig::from_ca_dir(dir)` | the `*.pem` and `*.0`–`*.9` files of a directory |
| `TlsConfig::from_env()` | what the variables name, else the operating system's: the default |
| `TlsConfig::new(config)` | whatever your `rustls::ClientConfig` does |

Give it with `XrootdOptions::tls`. Revocation lists (`*.r0`) are not read.

An XRootD server may send its own certificate and none of the chain above it, as
`eospublic.cern.ch` does: then the intermediate authority must be among those
trusted, with the root. A grid certificate directory holds both. A
certificate that does not check is an error, and nothing is sent.

### GSI (X.509 proxies)

With the `xrootd-gsi` feature, a server that asks for GSI (`XrdSecgsi`, the grid's
X.509 login) is logged in to with your proxy, in pure Rust (RustCrypto; no OpenSSL,
no Globus):

```rust,no_run
use rhizoid_io::io::{XrootdOptions, XrootdSource};

# #[cfg(feature = "xrootd-gsi")] {
// voms-proxy-init --voms cms   (or grid-proxy-init) made the proxy.
let options = XrootdOptions::default()
    .x509_proxy("/tmp/x509up_u1000")
    .x509_cert_dir("/etc/grid-security/certificates");
let source = XrootdSource::with("root://storage.example.org//store/run.root", options)?;
let file = rhizoid_io::File::from_source(source)?;
# let _ = file;
# }
# Ok::<(), Box<dyn std::error::Error>>(())
```

Without them, the files are found where XRootD's own client looks:

| | Looked for in, in order |
|---|---|
| The proxy | `XrootdOptions::x509_proxy`; the files `XrdSecGSIUSERPROXY` and `X509_USER_PROXY` name; `/tmp/x509up_u<uid>` |
| The trusted authorities | `XrootdOptions::x509_cert_dir`; the directories `XrdSecGSICADIR` and `X509_CERT_DIR` name; `/etc/grid-security/certificates` |

- GSI is tried only when the server asks for it, and only when a proxy is found.
  When none is, a server that also takes `unix` is logged in to by `unix`; one that
  does not is an `Unsupported` error that lists where the proxy was looked for. A
  bearer token, when there is one, comes first. A proxy named (by the option or a
  variable) that is not there is an error, and so is a proxy found without its
  authorities' directory: the login does not fall back to `unix` then.
- The proxy is a PEM file of certificates (the proxy, then the user's certificate)
  and an unencrypted RSA key, as `voms-proxy-init` writes it. One others can read,
  or that has expired, is refused. A certificate and key that are not a proxy
  (`~/.globus/usercert.pem`) are not used: make a proxy from them first.
- The server's certificate is checked before anything is sent: it must be valid
  now, name the host connected to (its alternative names, or XRootD's common name
  `host/<name>`), and be issued, through authorities of the directory (found by
  their OpenSSL hash, `<hash>.0`), by a root of it, each allowed to sign
  certificates (its key usage and path length). Each authority's revocation list
  (`<hash>.r0`) is read when there is one. The alternative names, when there are
  some, are the only names that count; a certificate that is an authority's is not
  a host's. A certificate that does not check is a `PermissionDenied` error; there
  is no option to skip the check.
- The authorities of GSI and those of TLS (`roots://`, above) are set apart:
  `x509_cert_dir` for the first, `tls` for the second. A grid site's directory
  serves both: name it twice. TLS does not read the revocation lists.
- The server's Diffie-Hellman value and its signature of the client's random tag
  are checked with its key; the session key that encrypts the proxy's chain is
  AES-128. Servers older than GSI version 10400 (XRootD 4.6), which do not sign
  their Diffie-Hellman value, and groups under 2048 bits are refused.
- The proxy is not delegated to the server: a server that asks for it is an
  `Unsupported` error. Requests are not signed (`kXR_sigver`): a server that
  requires it (`sec.level`) refuses them with an error of its own.
- RSA keys only, for the proxy, the server and the authorities' signatures (SHA-1
  and SHA-2 digests).

Kerberos (`krb5`) is not supported.

## dCache (`dcap://`)

dCache's own protocol, dcap, is implemented here too, in Rust, over TCP: there is no
`libdcap`. It needs the `dcap` feature, which is off by default.

```rust,no_run
use std::time::Duration;
use rhizoid_io::io::{Coalesce, DcapOptions, DcapSource, ReadCache};
use rhizoid_io::File;

# fn main() -> Result<(), Box<dyn std::error::Error>> {
// A file staged from tape opens when it is on disk: give the door that time.
// Each retry waits as long again.
let options = DcapOptions::default()
    .timeout(Duration::from_secs(600))
    .retries(1);
let source = DcapSource::with("dcap://door.example.org:22125/pnfs/example.org/run.root", options)?;
let file = File::from_source(ReadCache::new(Coalesce::new(source)))?;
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
- Without authentication only. `File::open_url` refuses `gsidcap://` (GSI),
  `libdcap`'s other tunnels (`ssldcap://`, `krbdcap://`, `telnetdcap://`),
  `dcaps://` (which `libdcap` does not have) and `dcache:` paths of a mounted
  namespace, with an `Unsupported` error that says what to use: plain `dcap://`
  if the door takes it without authentication, `root://` or `https://`, which
  dCache serves too.
- It is tested against a test server written from the protocol (`libdcap`, and
  dCache's door and pool), not yet against a real dCache.

## Writing

New files are written to a server through a sink; updating a remote file in place
is not supported.

```rust,no_run
use rhizoid_io::io::{HttpSink, XrootdSink};
use rhizoid_io::objects::Named;

// XRootD: written as it is produced; closed when the writer is finished.
let file = XrootdSink::create("root://storage.example.org//store/user/run.root")?;
file.put("note", &Named::new("note", "over XRootD"))?;
file.finish()?;

// HTTP(S), WebDAV: kept in memory, then sent with one PUT.
let file = HttpSink::create("https://storage.example.org/store/user/run.root")?;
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
| Logins | `unix`, or a bearer token over TLS | what the pool's client carries (`HttpPool::with_client`) |

For other options, make the sink (`XrootdSink::with`, `HttpSink::with`) and give
it to `WriteOptions::to_sink`. Object stores have
[their own sink](object-stores.md).

## Coalescing

A tree's baskets are interleaved, so reading two branches means many small
ranges. Merging them all would download most of the file; merging none would make
thousands of requests. `Coalesce` merges two ranges only if the gap is small
**and** the merged request fetches at most a bounded excess:

```rust
use rhizoid_io::io::CoalesceOptions;

let default = CoalesceOptions::default();              // 64 KiB gaps, 1.25 × the bytes needed
let generous = default.max_gap(1 << 20).max_over_read(2.0);  // a link where latency is everything
# let _ = generous;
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
use rhizoid_io::io::{Coalesce, Counted};
use rhizoid_io::{File, ReadOptions};

let source = Counted::new(std::fs::read("events.root")?);
let stats = source.stats_handle();
let file = File::from_source(Coalesce::new(source))?;

let before = stats();
file.tree("events")?.column::<f32>("f32")?.read(..)?;
let after = stats();
println!("{} calls, {} bytes", after.calls - before.calls, after.bytes - before.bytes);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Your own source

Implement `ReadAt`. `len` and `read_at` are enough; `read_ranges` is for sources
that can answer several at once:

```rust
use std::io;
use std::ops::Range;
use std::sync::Arc;

use rhizoid_io::io::{FileOffset, ReadAt};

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
let file = rhizoid_io::File::from_source(source)?;
assert_eq!(file.tree("events")?.len(), 1001);
# let _ = Arc::new(0);
# Ok::<(), Box<dyn std::error::Error>>(())
```

The traits live in the small `rhizoid-source` crate, so that a source crate need
not depend on all of rhizoid.

S3, GCS and Azure: [object stores](object-stores.md).
