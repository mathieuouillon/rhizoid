---
sidebar_position: 3
---

# Concepts

The words this documentation uses, and how they relate.

```mermaid
flowchart LR
    F[File] --> D[Directory]
    D --> K["Key: name, cycle, class"]
    K --> D
    K --> O["Object: histogram, graph, …"]
    K --> T[Tree]
    K --> N[RNTuple]
    T --> B[Branch]
    B --> BK["Basket: compressed values"]
    N --> FL[Field]
    FL --> PG["Page: compressed values"]
    F --> S[Class descriptions]
    S -. decode .-> O
```

## Where names are

`use rhizoid_io::prelude::*;` brings the names most programs use. The others are where
what they are about is:

| Module | Holds |
|---|---|
| `rhizoid_io` | files, trees, `RNTuple`s and chains, writing them, errors |
| `columnar` | columns, batches of them, and their types |
| `read` | what reads trees, `RNTuple`s and chains alike: selections, projections, readers |
| `tree`, `ntuple` | branches and fields, options, row writers |
| `objects` | histograms, graphs and other objects as data |
| `streamer` | class descriptions |
| `io` | byte sources |
| `asynchronous` | async handles and streams |

## File, directory, key, cycle

A ROOT file is a small filesystem. It has a root **directory**; directories
hold **keys**; a key names an **object** and says where its bytes are. Two keys
may share a name: each has a **cycle** number, the highest being the newest.
`"h"` means the newest cycle and `"h;2"` a particular one.

## Object and class description

An object is the bytes of a C++ object, written member by member. The file also
stores a **class description** (ROOT's *streamer info*) for each class in it:
the members, their types, their order. That is why rhizoid reads classes it has
never heard of, and why a file from 2009 is still readable.

A **data model** is a Rust type for a common class: `Hist1<f64>` for `TH1D`,
`Graph` for `TGraph`. Where there is no model there is a **dynamic object**
(`DynObject`): its members by name, with their values.

## Tree, branch, basket, cluster

A **tree** is a table stored by column. Each column is a **branch**; a branch
may hold one number per entry, a fixed array, a variable number of values, a
string or a whole object. A branch's values are cut into **baskets**, each
compressed on its own: reading one entry means decompressing one basket. A
**cluster** is a run of entries whose baskets, in every branch, end together,
which makes it the natural unit to read and to share between threads.

## RNTuple, field, page, cluster

An **RNTuple** is ROOT's newer columnar format. Its columns are **fields**,
which may be nested (a `std::vector<float>` field has a child holding the
floats), and the values of a column are cut into **pages**.

## Column, typed and untyped

Reading a branch or a field gives a column:

- **typed**: you name the Rust type (`tree.column::<f32>("x")`), it is checked
  once, and you get a `Vec<f32>`;
- **untyped**: `tree.read("x", ..)` gives a [`Column`](../reference/types.md#column),
  an enum holding whatever the branch holds.

## Selection and projection

A **projection** says which columns to read, and a **selection** which entries:
a range, a list, or a combination. Both decide what is fetched and decompressed,
not only what is returned.

## Row

A **row** is one entry as a Rust struct or tuple, for code that thinks in
events rather than in columns. Rows are also what is written.

## Source

Anything bytes can be read from: a local file, bytes in memory, a web server,
an XRootD server, an object store. The library only ever asks a source for
ranges of bytes, so everything above works the same over all of them.
