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

`read_ranges` is where remote performance comes from. A branch read is one call with
every basket it needs; the source decides how to serve it.

Adapters wrap a source and are sources themselves:

| Adapter | Does |
|---|---|
| `Coalesce` | merges nearby ranges, within two bounds |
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

## XRootD

The protocol is a stream of requests with a 2-byte stream id. One thread reads
responses and hands each to the request that waits for it, so one connection carries
many reads. Partial answers, redirections, waits and asynchronous answers are states
of that demultiplexer. Parsing is in a module without I/O, which is what a fuzz target
feeds with arbitrary bytes.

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

Cancellation is free: dropping the future drops the bytes. Nothing holds a lock across
an await.

The equivalence of the two APIs is tested on every file at hand, and fuzzed: the
`sources_agree` target reads arbitrary bytes through a buffer, a cache, the coalescing
source and the async API, and any difference is a bug.
