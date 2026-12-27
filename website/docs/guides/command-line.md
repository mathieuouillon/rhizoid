---
sidebar_position: 20
---

# The command line

```bash
cargo install --git https://github.com/mathieuouillon/rhizoid --tag v2.0.0 rhizoid-cli
```

Wherever a command takes a `FILE`, it takes a path or a URL (`https://…`,
`root://…`, `roots://…`, `dcap://…`, `gsidcap://…`). `FILE:path` names something
inside. An XRootD URL logs in with the grid's credentials where XRootD's own client
finds them (a bearer token, over TLS, or an X.509 proxy by GSI:
`XrootdOptions::from_env`), and a `gsidcap://` URL with the proxy where libdcap finds
it (`DcapOptions::from_env`). TLS is rustls with graviola, in Rust: it needs an x86_64
processor with adx, aes, avx, avx2, bmi1 and pclmulqdq (Intel's Core since 2014, not
every Pentium, Celeron or Atom; AMD's since 2017) or an aarch64 one with neon, aes,
pmull and sha2 (Apple's, most servers'; not the Raspberry Pi 4's). On another
processor, `https://`, `roots://` and `gsidcap://` are refused with an error that says
so, and the rest is read.

| Command | Does |
|---|---|
| `rhizoid ls FILE[:dir] [-l] [-r]` | list keys, long and recursive |
| `rhizoid check FILE` | walk and decompress every record; fail if the file is damaged or was not saved whole |
| `rhizoid header FILE` | print the file header |
| `rhizoid dump FILE:object [-f]` | print an object, member by member |
| `rhizoid tree FILE:tree` | branches, types, baskets, clusters |
| `rhizoid rntuple FILE:ntuple` | fields, types, clusters |
| `rhizoid scan FILE:name [-b a,b] [-s start] [-n count]` | print entries |
| `rhizoid streamers FILE [-c class]` | class descriptions |
| `rhizoid new FILE [--reproducible]` | write an empty file |
| `rhizoid compact FROM TO` | copy a file without the free space its updates left |
| `rhizoid merge TO FROM…` | the trees and RNTuples of several files as one of each, their data copied without decompressing it; `--repeated first` or `cycles` for other objects that several have |

Every command takes `--other-files DIR_OR_URL`, once for each place: a directory, or a URL
prefix (`root://host//data`), that the files a tree names (of baskets and of friends) may
be read from besides the tree's own directory, as `OtherFiles` allows them
([files a tree names](untrusted-files.md#files-a-tree-names)). `compact` and `merge` copy
those baskets into the file they write. An XRootD or `gsidcap://` prefix takes the grid's
credentials from the environment, as such a file does; a directory is given as a path, not
a `file:` URL.

Every command takes `--max-object-bytes BYTES`, the largest object it reads, decompressed
(1 GiB without it), as `ReadLimits::max_object_bytes` sets it.

Objects nested deep (a geometry's volumes and nodes) are read, and written by `compact`
and `merge`, on threads of rhizoid's own, named `rhizoid-deep`, as
`ReadOptions::deep_threads(true)` reads them.

## Looking around

```text
$ rhizoid ls -l -r root_dirs.root
n;1                      TNamed                  0x11a         61         22  0.36x  2026-11-26 18:41:58  top
a;1                      TDirectory              0x157        111         60  0.54x  2026-11-26 18:41:58  directory a
  n;1                      TNamed                  0x1c6         63         23  0.37x  2026-11-26 18:41:58  in a
  b;1                      TDirectory              0x205        111         60  0.54x  2026-11-26 18:41:58  directory b
    n;1                      TNamed                  0x274         67         25  0.37x  2026-11-26 18:41:58  in a/b
c;1                      TDirectory              0x2b7        101         60  0.59x  2026-11-26 18:41:58  c
```

The columns are the name and cycle, the class, the offset, the bytes stored, the
bytes decompressed, their ratio, the date and the title. A directory that contains
itself, in a damaged or hostile file, is reported and not followed.

## Trees

```text
$ rhizoid tree uproot_trees.root:events
events "test events": 1001 entries, 3 clusters
branch   read as   entries  baskets  bytes  on disk  title
b        bool         1001        3   1211      262  b/O
i32      i32          1001        3   4220     3261  i32/I
f32      f32          1001        3   4220     1891  f32/F
xyz      [f32; 3]     1001        3  12228     6194  xyz[3]/F
njet_pt  i32          1001        3   4232      340  njet_pt/I
jet_pt   Vec<f32>     1001        3  10253     4181  jet_pt[njet_pt]/F

$ rhizoid scan uproot_trees.root:events -b f32,jet_pt -n 3
   entry  f32  jet_pt
       0  0  []
       1  0.25  [0]
       2  0.5  [0.5, 1]
```

The *read as* column is the type to ask `column` for. A split object reads as
`Value (Track), or its 6 sub-branches`; the count of a split collection as
`i32 (counts), or Value (its Track items)`.

`scan` prints, by default, the top-level branches, each entry as a value: a split
object whole, a collection's items. An object prints as its class and members,
those of its bases first; `TObject`'s, which say nothing of the data, are left out.

## RNTuples

```text
$ rhizoid rntuple uproot_rntuple.root:events
events "": 500 entries, 2 clusters, format 1.0.0.1, written by Uproot 5.7.8
field      type                       read as
flag       bool                       bool
ids        std::vector<std::int64_t>  Vec<i64>
ids._0     std::int64_t               Vec<i64>
label      std::string                String
x          double                     f64
```

## Objects and classes

```text
$ rhizoid dump root_hists.root:h1d | head -8
TH1D #0 (version 3)
  [TH1 v8]
    [TNamed v1]
      [TObject v1]
        fUniqueID: 0
        fBits: 8
      fName: "h1d"
      fTitle: "a TH1D"

$ rhizoid streamers root_user.root -c Hit
Hit (version 1, checksum 0x528dd5bd)
  BASE                     TObject                      base, version 1  // Basic ROOT object
  int                      fId                          Scalar(I32)
  float                    fE                           FixedArray { scalar: F32, len: 3 }
```

Base classes are in brackets. `-f` prints arrays in full.

## Checking files

```text
$ rhizoid check root_hists.root
root_hists.root: 34 records (29 compressed), 0 gaps (0 bytes), 1 free segments
OK
$ echo $?
0
```

The exit code is 0 only when the file was saved whole and every record was read
and decompressed. A file that a killed job did not close is not sound, even if
what is in it can be read. The records are counted up to the end its header
gives, here before the keys that were recovered:

```text
$ rhizoid check killed.root
killed.root: 1 records (0 compressed), 0 gaps (0 bytes), 0 free segments
error: file was not closed or is truncated (the directory has no key list); recovered 3 keys by walking the records
$ echo $?
1
```

A file that ROOT saved with `TTree::AutoSave("SaveSelf")` before the job was
killed needs no recovery, but it is not sound either, as it lacks what came
after:

```text
$ rhizoid check saved.root
saved.root: 9 records (7 compressed), 0 gaps (0 bytes), 0 free segments
error at 0x0: the file was not closed, and what was written after its last save is lost: it has no list of free space for its end, 0x1bfa0
$ echo $?
1
```

One case is not seen: a job killed after a complete save (`TFile::Write`, or the
close before an update) leaves a file that is whole as of that save, with bytes
after its end that are not part of it. The check passes, and says nothing of them.

The exit code makes checking a whole directory one line of shell:

```bash
for f in *.root; do rhizoid check "$f" > /dev/null || echo "damaged: $f"; done
```
