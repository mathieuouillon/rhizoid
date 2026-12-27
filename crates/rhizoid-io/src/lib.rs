//! Read and write CERN ROOT files in pure Rust: the I/O member of the
//! **rhizoid** ecosystem.
//!
//! # Overview
//!
//! `rhizoid-io` opens ROOT files (local or from any [`ReadAt`] source), lists
//! their directories and keys, reads objects, checks a file's integrity, and
//! writes new files.
//!
//! - **Any object** reads into a [`DynObject`] through the class description
//!   stored in the file ([`File::get_dyn`]).
//! - **Data models** of common classes live in [`objects`] (histograms of
//!   every dimension and cell type, profiles, graphs, functions, axes,
//!   strings), read with [`File::get`] and written with
//!   [`FileWriter::put`]. Like uproot's, they hold what the file stores and
//!   do not fill or compute.
//! - **Your types**: `#[derive(Root)]`, the one derive, makes a struct or
//!   an enum something a file stores ([`Root`](trait@Root)). A struct is a
//!   class with its own description (checksum included, as ROOT computes
//!   it), written alone ([`FileWriter::put`]) or as a field, and read back
//!   from any version of the class, by member name; and it is a row, with a
//!   branch or a field for each member. An enum is a `std::variant`.
//! - **Rows**: a struct, or a tuple, reads a tree or an `RNTuple` entry by
//!   entry (`tree.rows::<Event>()`), and writes a `TTree`
//!   ([`FileWriter::tree`], [`tree::TreeWriter`]) or an `RNTuple`
//!   ([`FileWriter::rntuple`], [`ntuple::RNTupleWriter`]), laid out as ROOT
//!   lays them out. What a field can be is an [`Element`]: numbers, `bool`,
//!   strings, arrays, lists, optional values, maps, sets, tuples and your
//!   types, nested to any depth in an `RNTuple`.
//!
//! - **Trees**: [`File::tree`] opens a `TTree`; [`tree`] reads its branches
//!   (flat or split objects) into typed vectors or untyped, nested
//!   [`columnar::Column`]s, over any [`read::EntrySelection`], several at a
//!   time with [`Tree::reader`].
//! - **`RNTuple`s**: [`File::rntuple`] opens one; [`ntuple`] reads its
//!   fields the same way, several at a time with [`RNTuple::reader`].
//! - **Reading** is the same for trees, `RNTuple`s and [`Chain`]s of
//!   them: [`read`] lists its calls. [`prelude`] has the usual names.
//! - **Async** (feature `async`): `File::open_async` gives an `AsyncFile`
//!   whose trees and `RNTuple`s read with `.await`, and streams of batches;
//!   it builds for WASM, where `File::open_local_async` reads through the
//!   browser's `fetch`.
//!
//! - **Directories and updates**: [`FileWriter::mkdir`] writes into
//!   subdirectories; [`FileWriter::update`] adds objects, directories, trees (and to
//!   an existing one, entries or branches) and `RNTuple`s to an existing file, all or nothing:
//!   the file reads as it was until the update is complete, even after a
//!   crash, and other writers are locked out meanwhile. [`merge`] and
//!   [`compact`] copy files, their baskets and pages as they are stored.
//! - **What ROOT's files refer to**: a tree's branches whose baskets are
//!   in other files, and its friends, are read from the places
//!   [`ReadOptions::other_files`] allows; [`File::references`] and
//!   [`Tree::references`] find the objects that `TRef`s name; classes whose
//!   hand-written streamers the file does not describe are read by
//!   [`streamer::Decoders`] ([`ReadOptions::decoders`]), some built in.
//!
//! # Usage
//!
//! Not on crates.io yet: depend on the tag of a release.
//!
//! ```toml
//! [dependencies]
//! rhizoid-io = { git = "https://github.com/mathieuouillon/rhizoid", tag = "v2.0.0" }
//! ```
//!
//! # Examples
//!
//! Write a histogram, then read it back:
//!
//! ```
//! use rhizoid_io::objects::{Axis, Hist1};
//! use rhizoid_io::{File, FileWriter};
//! # let dir = std::env::temp_dir().join(format!("rhizoid-doc-{}", std::process::id()));
//! # std::fs::create_dir_all(&dir)?;
//! # let path = dir.join("h.root");
//! // Under- and overflow, then 10 bins.
//! let mut cells = vec![0.0; 12];
//! cells[3] = 1.0;
//! let h = Hist1::<f64>::new("h", "a histogram", Axis::uniform(10, 0.0, 1.0)?)
//!     .with_values_flow(cells)?
//!     .with_entries(1.0);
//! let f = FileWriter::create(&path)?;
//! f.put("h", &h)?;
//! f.finish()?;
//!
//! let file = File::open(&path)?;
//! let back: Hist1<f64> = file.get("h")?;
//! assert_eq!(back.values()[2], 1.0);
//! assert_eq!(file.get_dyn("h")?.f64("fEntries")?, 1.0);
//! assert!(file.check()?.is_ok());
//! # std::fs::remove_dir_all(&dir).ok();
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! A call that opens or makes a file takes no options. To set something,
//! start from them: [`ReadOptions::open`], [`WriteOptions::create`],
//! [`UpdateOptions::update`], [`MergeOptions::merge`],
//! [`CompactOptions::compact`].
//!
//! # Untrusted input
//!
//! Decoding never panics and never indexes past a buffer; lengths read from
//! the file are checked before allocating (see [`ReadLimits`]). A codec
//! that panics on a block is an error (`Decompress`, or `Compress` when
//! writing), unless the program is built with `panic = "abort"`.
//!
//! # Errors
//!
//! Every [`Error`] has an [`ErrorKind`] that a program can match:
//! `Malformed` for a damaged file, `LimitExceeded`, `NotFound`,
//! `PermissionDenied` (a server, or a credential, refused), `Unsupported`,
//! `InvalidInput`, `Decompress` and `Compress`, among others. An error of a
//! source or sink keeps its kind (`NotFound`, `PermissionDenied`,
//! `Unsupported`, `InvalidInput`, `UnexpectedEof`); others are `Io`. The
//! message says what failed and where: the key, the class and member, the
//! column (a branch or a field), the file and the byte offset, which
//! [`Error::context`] lists, innermost first.
//!
//! # Writing ends with a call
//!
//! Work that can fail is a call that returns its error. A `Drop` only
//! releases what a value holds (a lock, a connection). A file is
//! completed by [`FileWriter::finish`] (or ended without it by
//! [`FileWriter::abort`]), a tree or an `RNTuple` by its writer's `finish`.
//! A writer dropped before `finish`
//! writes nothing more, and the file's `finish` then fails, naming it. A
//! new file dropped or aborted is left "not closed", which [`File::open`]
//! recovers, with a diagnostic (unless reading is strict). A file already at
//! the path is emptied by [`FileWriter::create`] at once; with
//! [`WriteOptions::replace_on_finish`] it is as it was until `finish` puts
//! the new one in its place, and `abort` removes the new one. An update that
//! is not committed leaves the file reading as it was. Only `abort` undoes
//! it: it gives the file back its size (or removes the copy of a
//! `copy_on_write` update), and returns the error if it cannot. An update
//! dropped, or ended by a panic, leaves what it appended past the file's
//! end, until the next committed update gives it back (or its copy,
//! `.NAME.rhizoid-update`, next to the file).
//!
//! # Crate features
//!
//! - `derive` (default): `#[derive(Root)]` (crate `rhizoid-derive`).
//! - `rayon`: `read::ReaderBuilder::par_batches`, batches read in
//!   parallel on the caller's rayon pool; and, on the pool a read or write
//!   runs in, the columns of a batch, tree baskets and `RNTuple` pages
//!   decompressed and decoded in parallel when read, and compressed in
//!   parallel when written.
//! - `async`: async reading — `File::open_async`, `AsyncFile`,
//!   `AsyncTree`, `AsyncRNTuple` and streams of batches, over any
//!   `AsyncReadAt` (or `LocalAsyncReadAt`, for the browser).
//! - `http`: files over HTTP(S) — `File::open_url`, `io::HttpSource`,
//!   `io::HttpPool` (reqwest; HTTPS by rustls with graviola, as for
//!   `xrootd-tls`).
//! - `xrootd`: files over XRootD (`root://`) — `File::open_url`,
//!   `io::XrootdSource` and, with `async`, `io::AsyncXrootdSource`: the
//!   protocol in pure Rust over TCP (sha2 signs requests for servers that
//!   require it). Anonymous and `unix` logins. The library reads no
//!   environment: `io::XrootdOptions::from_env`, given to
//!   `ReadOptions::xrootd`, finds the credentials XRootD's own client
//!   would (a token, the grid's proxy and authorities).
//! - `xrootd-tls`: XRootD over TLS (`roots://`, and servers that require
//!   it) and logins by bearer token (`ztn`), with rustls:
//!   `io::XrootdOptions::tls`, `io::XrootdOptions::token`, `io::TlsConfig`.
//!   The cryptography of every TLS connection (`https://`, `roots://`,
//!   `gsidcap://`) is graviola's: Rust and formally verified assembly that
//!   rustc builds, no C. It runs on `x86_64` processors with adx, aes, avx,
//!   avx2, bmi1 and pclmulqdq (Intel's Core since 2014, not every Pentium,
//!   Celeron or Atom; AMD's since 2017) and on `aarch64` ones with neon,
//!   aes, pmull and sha2 (not the Raspberry Pi 4's). On other processors TLS
//!   is an `Unsupported` error that says so, and what needs no TLS is read
//!   on any processor; on other architectures, rhizoid's HTTP client has no TLS
//!   (`https://` then needs a reqwest client of yours, given to
//!   `io::HttpPool::with_client`).
//! - `xrootd-gsi`: XRootD logins by GSI with an X.509 proxy or a
//!   certificate and key, the server's certificate checked against the
//!   grid's authorities, in pure Rust: `io::XrootdOptions::x509_proxy`,
//!   `io::XrootdOptions::x509_cert_and_key`,
//!   `io::XrootdOptions::x509_cert_dir`, `io::XrootdOptions::from_env`, and
//!   `io::XrootdOptions::delegate_proxy` to delegate the proxy to a server
//!   that asks. RSA keys; Kerberos is `Unsupported`. See the
//!   [remote-files guide](https://mathieuouillon.github.io/rhizoid/guides/remote-files/)
//!   and the example `remote` (`examples/remote.rs`).
//! - `dcap`: files over dCache's own protocol (`dcap://`) —
//!   `File::open_url`, `io::DcapSource`, `io::DcapOptions`: the protocol in
//!   pure Rust over TCP, without authentication.
//! - `dcap-gsi`: dcap with GSI authentication (`gsidcap://`), with an X.509
//!   proxy, the door's certificate checked against the grid's authorities:
//!   `io::DcapOptions::x509_proxy`, `io::DcapOptions::x509_cert_dir`,
//!   `io::DcapOptions::from_env`, `ReadOptions::dcap`. GSI is TLS here, by
//!   rustls with graviola, as for `xrootd-tls`. No
//!   delegation; Kerberos (`krbdcap://`) is `Unsupported`.
//!
//! [`io`] has the source adapters for any byte source: bounded
//! [`io::Coalesce`], [`io::ReadCache`], [`io::Counted`]. Object stores
//! (S3, GCS, Azure) are in the `rhizoid-object-store` crate.
//!
//! Every codec ROOT writes is read and written, in pure Rust, always
//! enabled: zlib, LZMA, LZ4, Zstandard and ROOT's old algorithm.
//!
//! # Minimum supported Rust version
//!
//! 1.92.

#[cfg(feature = "async")]
pub mod asynchronous;
mod class;
pub mod columnar;
mod compress;
mod core;
mod element;
mod file;
pub mod io;
pub mod ntuple;
pub mod objects;
mod other_files;
pub mod prelude;
pub mod read;
mod references;
pub mod streamer;
pub mod tree;
mod url_hint;
mod write;

#[cfg(feature = "_fuzz")]
#[doc(hidden)]
#[path = "fuzz.rs"]
pub mod __fuzz;

/// Whether checksums are verified: always, except in fuzz builds, where a
/// checksum would stop the fuzzer before the decoder it protects.
pub(crate) const CHECKSUMS: bool = !cfg!(fuzzing);

/// `f` of each of `items`, in order: on rayon's pool with the `rayon`
/// feature (when there is more than one), one after the other without it.
pub(crate) fn par_map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync + Send) -> Vec<R> {
    #[cfg(feature = "rayon")]
    if items.len() > 1 {
        use rayon::prelude::*;
        return items.par_iter().map(f).collect();
    }
    items.iter().map(f).collect()
}

/// How many baskets are decompressed, or compressed, at once: a few for
/// each of rayon's threads with the `rayon` feature, else one, so that no
/// more than these are held before they are used.
pub(crate) fn par_window() -> usize {
    #[cfg(feature = "rayon")]
    {
        rayon::current_num_threads().saturating_mul(2).max(1)
    }
    #[cfg(not(feature = "rayon"))]
    {
        1
    }
}

pub use rhizoid_source::{FileOffset, ReadAt, WriteAt};

#[cfg(feature = "async")]
pub use crate::asynchronous::{AsyncFile, AsyncRNTuple, AsyncTree, LocalAsyncFile};
pub use crate::compress::{Algorithm, Compression};
pub use crate::core::error::{Context, Diagnostic, DiagnosticKind, Error, ErrorKind, Result};
pub use crate::core::header::FileHeader;
pub use crate::core::time::{Datime, Uuid};
pub use crate::element::{__private, Element, Root, Row, TupleRow};
pub use crate::file::{
    CheckReport, Directory, File, KeyInfo, ReadLimits, ReadOptions, Strictness, Walk, split_target,
};
pub use crate::ntuple::{RNTuple, RNTupleOptions};
pub use crate::other_files::OtherFiles;
pub use crate::read::chain::{Chain, RNTupleChain};
pub use crate::references::References;
pub use crate::streamer::refs::{ObjectIndex, ObjectRef};
pub use crate::streamer::undecoded::Undecoded;
pub use crate::streamer::value::{DynObject, Value};
pub use crate::streamer::{FromDyn, RootClass, ToDyn};
pub use crate::tree::{Tree, TreeOptions};
pub use crate::write::{
    ColumnWriter, CompactOptions, DirWriter, FileWriter, IfExists, MergeOptions, Repeated,
    UpdateOptions, WriteOptions, compact, merge,
};
/// `#[derive(Root)]`: a struct or an enum stored in a file. A struct is a
/// row of a tree or an `RNTuple`, a record inside another, and a class (see
/// [`Root`](trait@Root)); an enum is a `std::variant`.
#[cfg(feature = "derive")]
pub use rhizoid_derive::Root;

/// The examples of the repository's README, of this crate's and of
/// `rhizoid-derive`'s (which cannot use `rhizoid-io` itself), compiled and
/// run as doctests.
#[cfg(doctest)]
mod readme_doctests {
    #[doc = include_str!("../../../README.md")]
    struct Rhizoid;
    #[doc = include_str!("../README.md")]
    struct RhizoidIo;
    #[doc = include_str!("../../rhizoid-derive/README.md")]
    struct RhizoidDerive;
}

/// The examples of the documentation site (`website/docs`), compiled and run
/// as doctests.
#[cfg(all(doctest, feature = "derive"))]
mod site_doctests {
    #[doc = include_str!("../../../website/docs/intro.md")]
    struct Intro;
    #[doc = include_str!("../../../website/docs/getting-started/quick-start.md")]
    struct QuickStart;
    #[cfg(all(feature = "async", feature = "http"))]
    #[doc = include_str!("../../../website/docs/guides/async.md")]
    struct Async;
    #[doc = include_str!("../../../website/docs/guides/compression.md")]
    struct Compression;
    #[doc = include_str!("../../../website/docs/guides/dynamic-objects.md")]
    struct DynamicObjects;
    #[doc = include_str!("../../../website/docs/guides/errors.md")]
    struct Errors;
    #[doc = include_str!("../../../website/docs/guides/files-and-keys.md")]
    struct FilesAndKeys;
    #[doc = include_str!("../../../website/docs/guides/histograms.md")]
    struct Histograms;
    #[doc = include_str!("../../../website/docs/guides/other-objects.md")]
    struct OtherObjects;
    #[doc = include_str!("../../../website/docs/guides/reading-trees.md")]
    struct ReadingTrees;
    #[cfg(all(feature = "http", feature = "xrootd", feature = "dcap-gsi"))]
    #[doc = include_str!("../../../website/docs/guides/remote-files.md")]
    struct RemoteFiles;
    #[doc = include_str!("../../../website/docs/guides/rntuples.md")]
    struct Rntuples;
    #[cfg(feature = "rayon")]
    #[doc = include_str!("../../../website/docs/guides/selections-and-batches.md")]
    struct SelectionsAndBatches;
    #[doc = include_str!("../../../website/docs/guides/typed-rows.md")]
    struct TypedRows;
    #[doc = include_str!("../../../website/docs/guides/untrusted-files.md")]
    struct UntrustedFiles;
    #[doc = include_str!("../../../website/docs/guides/updating-files.md")]
    struct UpdatingFiles;
    #[doc = include_str!("../../../website/docs/guides/user-classes.md")]
    struct UserClasses;
    #[cfg(all(feature = "async", feature = "http"))]
    #[doc = include_str!("../../../website/docs/guides/wasm.md")]
    struct Wasm;
    #[doc = include_str!("../../../website/docs/guides/writing-trees.md")]
    struct WritingTrees;
    #[doc = include_str!("../../../website/docs/cookbook/convert-to-rntuple.md")]
    struct ConvertToRntuple;
    #[doc = include_str!("../../../website/docs/cookbook/copy-a-file.md")]
    struct CopyAFile;
    #[doc = include_str!("../../../website/docs/cookbook/export-csv.md")]
    struct ExportCsv;
    #[doc = include_str!("../../../website/docs/cookbook/histogram-from-a-tree.md")]
    struct HistogramFromATree;
    #[cfg(feature = "rayon")]
    #[doc = include_str!("../../../website/docs/cookbook/many-files.md")]
    struct ManyFiles;
    #[doc = include_str!("../../../website/docs/cookbook/merge-files.md")]
    struct MergeFiles;
    #[doc = include_str!("../../../website/docs/cookbook/read-a-class-the-file-does-not-describe.md")]
    struct ReadAClassTheFileDoesNotDescribe;
    #[doc = include_str!("../../../website/docs/cookbook/read-a-geometry.md")]
    struct ReadAGeometry;
    #[doc = include_str!("../../../website/docs/cookbook/resolve-unknown-files.md")]
    struct ResolveUnknownFiles;
    #[doc = include_str!("../../../website/docs/cookbook/skim.md")]
    struct Skim;
    #[doc = include_str!("../../../website/docs/cookbook/update-a-running-log.md")]
    struct UpdateARunningLog;
    #[doc = include_str!("../../../website/docs/cookbook/validate-files.md")]
    struct ValidateFiles;
    #[doc = include_str!("../../../website/docs/internals/io-layer.md")]
    struct IoLayer;
}
