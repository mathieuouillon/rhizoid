---
sidebar_position: 6
---

# The I/O layer

## Sources

```rust,no_run
# use std::{io, ops::Range};
# use rhizoid_io::io::FileOffset;
# use bytes::Bytes;
pub trait ReadAt: Send + Sync {
    fn len(&self) -> io::Result<u64>;
    fn read_at(&self, range: Range<FileOffset>) -> io::Result<Bytes>;
    fn read_ranges(&self, ranges: &[Range<FileOffset>]) -> io::Result<Vec<Bytes>>;
}
```

Reading is by position, so there is no shared cursor and no lock. `FileOffset` is a
type of its own: the compiler tells an offset in a file from a length or a position
in a buffer.

A branch read is one `read_ranges` call with every basket it needs, and so is a batch
of several branches, with the baskets of them all; the source decides how to serve it:
in one request, several, or in parallel.

A batch is planned from the metadata, as an async read is (below): the ranges of all
its columns are fetched, those that overlap as one, and the columns are decoded from
these bytes, which are held until the batch is decoded. Bytes the plan does not name are
asked of the source as they are needed. Which pages hold the items of a collection of
an `RNTuple`, only its offsets say, unless the batch reads the whole cluster, as it
does by default. In a cluster read in part, the offsets are fetched first, then the
items of all the columns, in one call for each level collections are nested, down to
the seventh: below, each column's pages are asked for as they are read. A basket or a
page that a reader kept from the batch before is not asked for.

A file opened by its path (`File::open`) is read a branch at a time (with `rayon`, one
on each thread): `std::fs::File`
reads ranges one after another whatever is asked, and holding a batch's bytes made a
read of the 26 branches of an LHCb file 12 % slower (one thread, December 2026).

Adapters wrap a source and are sources themselves:

| Adapter | Does |
|---|---|
| `Coalesce` | merges nearby ranges, within two bounds, up to 8 MiB |
| `ReadCache` | keeps the file's head and recent small reads |
| `Counted` | counts |
| `Inline` | lets an in-memory source be used from async code directly |

### Why coalescing is bounded twice

Two branches of a NanoAOD file may each have a basket every few hundred kilobytes.
A rule such as "merge gaps under 1 MiB" then merges *everything*, and reading 2 of
1500 branches downloads the file. So a merge must satisfy both bounds: the gap is at
most 64 KiB, and the merged request fetches at most 1.25 times the bytes wanted. A
test measures the over-read on a tree made for this.

## HTTP

Multi-range requests (`Range: bytes=a-b,c-d`) are tried first, answered by
`multipart/byteranges`. Servers differ, so the answer decides: a 200 means the server
ignored it, the body is dropped unread, and single ranges are used from then on; a 501,
416 or 400 means it refused it, with the same outcome. Ranges are checked against the
file's length before sending, so a 416 there is no range past the end. A 501 to a single
range is not retried. Every
part's `Content-Range` is checked, and parts may come in any order.

A file is opened with a `HEAD`. A server may refuse it and allow `GET`, as for a link
signed for `GET`, so any refusal but 404, 410 and 429 is followed by a `GET` of the first
byte, whose answer decides.

The clients are reqwest's, built by rhizoid with its user agent, timeout and TLS. A
client of the caller's starts from the same builder (`HttpPool::client_builder`,
`AsyncHttpSource::client_builder`). reqwest is built with `rustls-no-provider`: it
brings no cryptography of its own, and each client is given graviola's (below). A
reqwest client made without a TLS configuration would stop the program, which is why
a client of the caller's starts from these builders.

`File::open_url` and the command line open `file://` and WebDAV URLs (`dav://`,
`davs://`), as ROOT does. Object-store URLs, ROOT's old file daemon, and `ssldcap://`,
`krbdcap://`, `telnetdcap://`, `dcaps://` and `dcache://` are refused, each saying
what to use instead.

A read asks for at most 8 MiB at a time, in one multi-range request or in single ranges
made together, and goes on when they are answered, so that little is made again when one
fails. The timeout is for silence, not for a whole answer: reqwest's `read_timeout` for
the async client, and a body read piece by piece for the blocking one, whose `timeout`
is then for each. So that a server cannot fill the memory in the meantime, no more is
kept of an answer than was asked for, with some room for one part that spans several
ranges. A longer range is cut, and its pieces joined, the only bytes copied; `Coalesce`
stops at the same size so that it is rare. Each request carries the validator seen at
open and is retried alone. As a server may ignore the validator, the `ETag` and date of
each answer are compared with those seen at open: `ETag`s that agree but for `W/`, or
else the same date, are the same version, and what is missing on either side is not
compared. A date less than a minute old at open (by the server's `Date`, or by the local
clock where there is none and for object stores) is left out: the server may make it
anew for each answer. Object stores cut ranges at the same size, and make 10 requests at
a time.

## XRootD

The protocol is a stream of requests with a 2-byte stream id. One thread reads
responses and hands each to the request that waits for it, so one connection carries
many reads. Partial answers, redirections, waits and asynchronous answers are states
of that demultiplexer. Parsing is in a module without I/O, which is what a fuzz target
feeds with arbitrary bytes.

A failed read does not disturb the others. Each retry takes a new connection from the URL
first given, even when only one request was refused: the server may have a bad copy, and
the manager another. The connection that failed is replaced for the reads to come, not
closed. The reads in flight hold it and finish on it, and it closes when the last of them
ends, so there are at most as many connections as reads in flight, and one more. Reads that
fail on one connection share the next. A read whose requests went out together keeps the
answers it got beside a refusal, and sends again only what was refused. Nothing that writes
is sent again once the file is open, except after a `kXR_wait`, which says that the server
did not do it.

### Logins

A server offers its login protocols; the client picks one in its own order, whatever
the server's: `ztn` (a bearer token, over TLS) when a token was given, else `gsi` when
a proxy or a certificate was given, else `unix`. A refused login is not followed by
another protocol. `XrootdOptions::new()` holds no token and no proxy; the library reads the
environment only when the caller asks (`XrootdOptions::from_env`), where XRootD's own
client looks.

`gsi` is XRootD's `XrdSecgsi`, written from its sources. It takes two round trips,
three when a proxy is delegated.
The client asks for the server's certificate. It checks it against the grid's
authorities (`XrootdOptions::x509_cert_dir`, with their revocation lists) and the
host it connected to, and checks the server's signatures. It agrees on a session key
by Diffie-Hellman, and sends the user's proxy chain, encrypted with that key. Keys
are RSA, as XRootD's GSI takes no other. The server's Diffie-Hellman group must have
2048 bits or more. dCache's GSI uses a fixed group of 512 bits, which protects
nothing by itself: it is taken from 512 bits only over TLS, which then protects the
login, as long as the TLS configuration (rhizoid's, or one given with
`XrootdOptions::tls`) checks the server's certificate. A login the server
refuses is `PermissionDenied`, not retried.

When the caller allows it (`XrootdOptions::delegate_proxy(true)`), a server that asks
gets a delegated proxy: it sends a certificate request for a key of its own, and the
client signs a new RFC 3820 proxy for it with the user's proxy, as XRootD's
`XrdCryptosslX509SignProxyReq` does. A server that asks when it is not allowed is
refused. GSI authenticates the login, not the data: `roots://` protects the data.

### Signed requests

A server configured with `sec.level` names, in its `kXR_protocol` answer, the requests
it wants signed. Each such request is preceded, on the same stream, by a `kXR_sigver`:
a sequence number and the SHA-256 of that number, the request's 24-byte header and its
data (a write's data only when the server asks, `kXR_secOData`), encrypted with the GSI
session key, or bare after a `unix` or token login when the server forces signing. The server reads the two together and wants the numbers to grow, so the
connection signs and writes both under one lock. A server's refusal of a signature
(`kXR_SigVerErr`) is `PermissionDenied`.

`XrootdOptions::tls` takes a TLS configuration of the caller's (`TlsConfig::new`, built
with a provider of theirs); without one, `roots://` trusts `x509_cert_dir` with its
revocation lists, or the operating system's roots.

### Writing

`XrootdSink` writes a new file, and updates one in place
([the update protocol](updates.md#an-update-over-xrootd)): the file is opened for
update and read and written on one handle. `finish` closes it (`WriteAt::close`,
`kXR_close`) and reports the close's error; so do `abort` and a `finish` that fails,
unless the connection was lost, with which the server closed the file. A sink dropped
unfinished sends nothing and waits for nothing: it ends the connection, the server
closes the file with it, and the file is left as the server leaves it. A source dropped
sends nothing either.

## dcap

dCache's protocol has two connections: a text control line to a door, which opens the
file and names the pool that holds it, and a binary data connection to that pool. A
data connection answers one request at a time, so there is no reader thread: a read
holds the session, sends its command, and reads the acknowledgement, the blocks and the
end before the next read starts. A session that failed in the middle of an answer is
closed, and the next read opens a new one from the door.

`gsidcap://` wraps the control line only, as dCache's GSI door does (its
`javatunnel` tunnel): TLS, with the user's proxy as the client's certificate,
whose records travel as text lines `enc <base64>`. After the handshake the client
sends one record holding `0` (no delegation), then each control line as one line of
whole records. The door's certificate is checked by the same code as XRootD's GSI
login (`io/x509.rs`). The pool's connection is the same as for `dcap://`: the door
gave its challenge over the authenticated line.

A vector read that the pool ends early (dCache sends its last answer where bytes were
due) is read again one range at a time, and its error gives the pool's or door's
words, not a timeout. A file the door does not find (dCache's code 2) is `NotFound`;
a user the site does not map is `PermissionDenied`. The client says who it is as
libdcap does: its process id and, on Unix, the user's and group's ids.

## TLS

Every TLS connection (`https://`, `roots://`, `gsidcap://`) is rustls with graviola's
cryptography: Rust and formally verified assembly that rustc builds, no C. Servers
are checked against the operating system's trusted roots (`rustls-platform-verifier`),
or against the grid's authorities: for `roots://` when `XrootdOptions::x509_cert_dir`
names them, and always for a `gsidcap://` door.

graviola runs on x86_64 processors with adx, aes, avx, avx2, bmi1 and pclmulqdq,
and on aarch64 ones with neon, aes, pmull and sha2. On another processor it would stop
the program, so the processor is checked first (`io/tls.rs`), and TLS is an
`Unsupported` error that says why and what to use instead. Connections without TLS
(`http://`, `root://`, `dcap://`) work on any processor, and the XRootD client does not tell
servers it can do TLS. On architectures other than x86_64 and aarch64, graviola is not
built and reqwest is built without TLS: rhizoid's HTTP sources read `http://`, and
an `https://` request fails, saying to give a client of the caller's. Any client
without TLS is found out the same way, by the refusal of reqwest's connector, which
is not retried: the pool does not record whether its client has TLS.

## Object stores

`rhizoid-object-store` reads and writes through the `object_store` crate, with its
`*-base` features only: those without aws-lc-rs. Each store that
`ObjectStoreSource::from_url` makes, or that a builder given `with_rhizoid()` builds,
signs its requests with RustCrypto (SHA-256, HMAC-SHA256, RS256 for Google's service
accounts) and sends them through `rhizoid-io`'s HTTP client, set up from the store's
client options. An option that client cannot apply (root certificates, invalid
certificates allowed, HTTP/2 only, among others) is an error that names it, never
dropped. Without `with_rhizoid()`, a builder has no HTTP client and its `build` fails.
A URL of a store whose feature is off is `Unsupported`, naming the feature; errors show
URLs without their query or password. `https://` on a processor graviola cannot run on
fails at once, where `object_store` would retry it.

Each range is one `get`, ten at a time, each carrying the `ETag` seen at open (the date
when it is weak, as `If-Match` never matches a weak one) so that a file replaced while it
is read is an error. `object_store`'s own `get_ranges` is not used: it merges ranges
across gaps of 1 MiB, which on interleaved baskets downloads most of a file. `Coalesce`
merges within rhizoid's bounds instead.

## Async {#async}

There is no second decoder. The async API runs the **sync** code against a source
called `Prefetched`, holding the bytes fetched so far:

```mermaid
sequenceDiagram
    participant U as your task
    participant D as decoder (sync)
    participant P as Prefetched bytes
    participant S as async source
    U->>S: fetch the planned ranges
    S-->>P: bytes
    U->>D: run
    D->>P: read_at(range)
    alt present
        P-->>D: bytes
        D-->>U: result
    else missing
        P-->>D: an error, and the range is noted
        D-->>U: abandoned
        U->>S: fetch what was missing
        S-->>P: bytes
        U->>D: run again
    end
```

- A run that hits a missing range is dropped, with everything it produced.
- Column reads compute their ranges from metadata first, so they run once.
- Metadata that depends on metadata takes a round per dependent read, as the sync API
  takes a read.
- After 16 rounds it fetches at least 64 KiB at each place: recovering an unclosed file
  walks every record, however small.
- At most 4096 rounds, so a hostile file cannot loop.

Dropping the future drops the bytes fetched; nothing else is to undo. Nothing holds a lock across
an await.

The equivalence of the two APIs is tested on every file at hand, and fuzzed: the
`sources_agree` target reads arbitrary bytes through a buffer, a cache, the coalescing
source and the async API, and any difference is a bug.
