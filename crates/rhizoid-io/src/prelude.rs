//! The names most programs use, in one `use`:
//!
//! ```
//! use rhizoid_io::prelude::*;
//! # let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/uproot_trees.root");
//!
//! let tree = File::open(path)?.tree("events")?;
//! let jets = tree.column::<Jagged<f32>>("jet_pt")?.read(EntrySelection::from_ranges([0..10]))?;
//! assert_eq!(jets.len(), 10);
//! # Ok::<(), rhizoid_io::Error>(())
//! ```
//!
//! [`Error`](crate::Error), [`Result`](crate::Result) and the functions
//! [`create`](crate::create) and [`update`](crate::update) are left out,
//! as yours may have the same names.

pub use crate::columnar::{
    Batch, Bitset, Column, FieldType, Jagged, JaggedVec, Owned, Record, Scalar, Scalars, Strings,
};
pub use crate::ntuple::RNTupleOptions;
pub use crate::read::{BatchSize, EntrySelection, Projection};
pub use crate::tree::TreeOptions;
pub use crate::{
    Chain, Compression, DynObject, File, IfExists, RNTuple, RNTupleChain, ReadOptions, Root, Tree,
    UpdateOptions, Value, WriteOptions,
};
