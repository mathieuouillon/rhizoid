---
sidebar_position: 15
---

# WASM and the browser

`rhizoid-io` builds for `wasm32-unknown-unknown`, codecs included: none of them is
C. CI decodes the fixtures on WASM and compares every value with what the native
build decodes.

```toml
[dependencies]
rhizoid-io = { git = "https://github.com/mathieuouillon/rhizoid", tag = "v1.7.0", features = ["async", "http"] }
wasm-bindgen = "0.2"
wasm-bindgen-futures = "0.4"
```

In the browser, the HTTP source uses `fetch` with `Range` headers:

```rust,no_run
use rhizoid_io::File;
use rhizoid_io::io::AsyncHttpSource;

/// The sum of a branch of a file on the web.
async fn sum(url: &str, tree: &str, branch: &str) -> Result<f64, Box<dyn std::error::Error>> {
    let source = AsyncHttpSource::open(url).await?;
    let file = File::open_local_async(source).await?;
    let values = file.tree(tree).await?.column::<f32>(branch)?.read(..).await?;
    Ok(values.iter().map(|v| f64::from(*v)).sum())
}
```

For a file the user picked, read it into bytes and open those:
`File::from_source(bytes)` is synchronous and needs no
feature at all.

## What the server must allow

The page's origin needs CORS permission for the file, including the `Range`
request header and the `Content-Range`, `Content-Length` and `ETag` response
headers (`Access-Control-Expose-Headers`). Without them the browser hides them
and the source reports that it cannot check the answers.

## What is missing

There are no threads (no `rayon`) and no raw sockets (no `xrootd`, no `dcap`) in a browser.
`update` needs a filesystem; writing a new file into memory works, with
`FileWriter::to_sink` and an `io::MemorySink`, which gives the bytes back.
