# rhizoid-derive

The derive macro of [`rhizoid-io`](https://crates.io/crates/rhizoid-io),
re-exported by it (feature `derive`, on by default): use them through
`rhizoid_io`, not this crate.

`#[derive(Root)]` makes a struct something a ROOT file stores: a class with
its own description, checksum included as ROOT computes it, read back from
any version of it; and a row of a `TTree` or an `RNTuple`, a branch or a
field for each member. An enum is a `std::variant` of an `RNTuple`.

```rust
use rhizoid_io::objects::{Named, Object};
use rhizoid_io::Root;

/// ROOT's `class Hit : public TObject { Int_t fId; Float_t fE[3]; ... }`.
#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Hit", version = 2, rename_all = "root")]
struct Hit {
    #[root(base)]
    object: Object,
    id: i32,     // fId
    e: [f32; 3], // fE[3]
    #[root(alias = "fCharge")]
    q: f64,      // also read from its older name
}

/// A row of a tree: a branch per field.
#[derive(Root)]
struct Muons {
    #[root(rename = "nMuon")]
    n: u32,
    #[root(rename = "Muon_pt")]
    pt: Vec<f32>,
}
# let _ = (Named::new("n", "t"), std::any::type_name::<Hit>(), std::any::type_name::<Muons>());
```

Field attributes, mistakes and what each refuses are documented on the
derive in `rhizoid-io`. License: MIT.
