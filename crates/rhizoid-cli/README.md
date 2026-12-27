# rhizoid-cli

`rhizoid`, a command to inspect and check CERN ROOT files, built on
[`rhizoid-io`](https://crates.io/crates/rhizoid-io). Every command but
`new`, `compact` and `merge`, which take local paths, takes a local path or
a URL: `http(s)://`, `root(s)://` (XRootD, with a bearer token
or GSI), `dcap://` or `gsidcap://` (dCache). Its TLS is graviola's, in Rust, on
x86_64 and aarch64 processors that have the instructions it needs; on other
processors, `https://`, `roots://` and `gsidcap://` are refused with an error
that says so, and the rest is read.

```text
cargo install --git https://github.com/mathieuouillon/rhizoid --tag v2.0.0 rhizoid-cli

rhizoid ls -l -r data.root        # keys, recursively, with sizes and dates
rhizoid ls data.root:dir/sub      # one directory
rhizoid check data.root           # walk and decompress every record
rhizoid header data.root          # the file header
rhizoid dump data.root:dir/h      # an object, member by member
rhizoid streamers data.root       # the class descriptions in a file
rhizoid tree data.root:Events     # branches, types, baskets, clusters
rhizoid rntuple data.root:Events  # RNTuple fields, types, clusters
rhizoid scan data.root:Events -b MET_pt,Muon_pt -n 5
rhizoid new empty.root            # a valid, empty file
rhizoid compact worn.root small.root   # a copy without free space
rhizoid merge all.root run*.root       # the trees of several files as one
```

Every command takes `--other-files DIR_OR_URL`, once for each place: a
directory or a URL prefix that the files a tree names (of baskets kept
elsewhere, of friends) may be read from. XRootD and `gsidcap://` URLs log in
with the grid's credentials where XRootD's client and libdcap find them.
`--max-object-bytes BYTES` sets the largest object read (1 GiB without it).

It exits with status 1 and a one-line message on error. License: MIT.
