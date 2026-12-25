---
sidebar_position: 15
---

# WASM and the browser

`rhizoid-io` builds for `wasm32-unknown-unknown`, codecs included: none of them is
C. CI decodes the fixtures on WASM and compares every value with what the native
build decodes, and writes files there and reads them back.

```toml
[dependencies]
rhizoid-io = { git = "https://github.com/mathieuouillon/rhizoid", tag = "v2.0.0", features = ["async", "http"] }
wasm-bindgen = "0.2"
wasm-bindgen-futures = "0.4"
```

In the browser, the HTTP source uses `fetch` with `Range` headers:

```rust,no_run
use rhizoid_io::{File, ReadOptions};
use rhizoid_io::io::{AsyncHttpSource, Coalesce, CoalesceOptions, HttpOptions};

/// The sum of a branch of a file on the web.
async fn sum(url: &str, tree: &str, branch: &str) -> Result<f64, Box<dyn std::error::Error>> {
    let client = AsyncHttpSource::client_builder()?.build()?;
    let source = AsyncHttpSource::new(url, client, HttpOptions::new()).await?;
    let source = Coalesce::new(source, CoalesceOptions::new());
    let file = File::open_local_async(source, ReadOptions::new()).await?;
    let values = file.tree(tree).await?.column::<f32>(branch)?.read(..).await?;
    Ok(values.iter().map(|v| f64::from(*v)).sum())
}
```

For a file the user picked, read it into bytes and open those:
`File::from_source(bytes, options)` is synchronous and needs no
feature at all.

## Writing

`FileWriter::create_in` writes a new file into an `io::MemorySink`, which gives the
bytes back, for the page to upload or offer as a download; `FileWriter::update_in`
updates a file in memory. [Writing from async code](async.md#writing) has an example.

`std` has neither a clock nor random numbers on `wasm32-unknown-unknown`. With the
`async` feature, the dates of the keys and the UUIDs of the files come from JavaScript.
Without it, the module does not depend on JavaScript for them, and every file has the
fixed date and the zero UUIDs of
[`WriteOptions::reproducible(true)`](files-and-keys.md#reproducible-output), whatever
the options say.

## What the server must allow

The page's origin needs CORS permission for the file, including the `Range`
request header and the `Content-Range`, `Content-Length` and `ETag` response
headers (`Access-Control-Expose-Headers`). Without them the browser hides them
and the source reports that it cannot check the answers.

## What is missing

There are no threads (no `rayon`) and no raw sockets (no `xrootd`, no `dcap`) in a browser.
`FileWriter::create` and `FileWriter::update` need a filesystem: write
[in memory](#writing) instead.
