//! Trees of several files read as one: [`Chain`].

use core::fmt;
use core::marker::PhantomData;
use core::ops::Range;
use std::path::Path;
use std::sync::Arc;

use rhizoid_source::{FileOffset, ReadAt};

use super::select::{EntrySelection, Readable, ReaderBuilder, SyncReadable, sealed};
use super::{Rows, Tree};
use crate::columnar::{Column, ColumnType, Interpretation, extend_array};
use crate::core::error::{Context, Error, ErrorKind, Result};
use crate::file::File;
use crate::user::Row;

/// Trees of the same branches, in several files, read as one tree: its
/// entries are those of the first, then of the second, and so on (ROOT's
/// `TChain`).
///
/// A chain reads as a [`Tree`] does: one branch, typed or not, several at
/// a time with [`reader`](Self::reader), or typed rows. The files are
/// opened when the chain is made, so that their numbers of entries are
/// known; their baskets are read on demand.
///
/// ```
/// use rhizoid_io::Row;
/// use rhizoid_io::tree::Chain;
/// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-chain-{}", std::process::id()));
/// # std::fs::create_dir_all(&dir)?;
///
/// #[derive(Row)]
/// struct Event {
///     run: i32,
/// }
///
/// let paths = [dir.join("a.root"), dir.join("b.root")];
/// for (run, path) in (1..).zip(&paths) {
///     rhizoid_io::create(path, |f| {
///         let mut t = f.tree::<Event>("Events")?;
///         t.extend(&[Event { run }, Event { run }])?;
///         t.finish()
///     })?;
/// }
///
/// let chain = Chain::open(&paths, "Events")?;
/// assert_eq!(chain.len(), 4);
/// assert_eq!(chain.branch::<i32>("run")?.read(1..3)?, [1, 2]);
/// for event in chain.rows::<Event>()? {
///     assert!(event?.run > 0);
/// }
/// # std::fs::remove_dir_all(&dir).ok();
/// # Ok::<(), rhizoid_io::Error>(())
/// ```
#[derive(Clone)]
pub struct Chain {
    inner: Arc<Inner>,
}

struct Inner {
    trees: Vec<Tree>,
    /// Where each tree's entries start in the chain, and where the last
    /// one's end.
    starts: Vec<u64>,
    clusters: Vec<Range<u64>>,
}

impl fmt::Debug for Chain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Chain")
            .field("trees", &self.inner.trees.len())
            .field("entries", &self.len())
            .finish_non_exhaustive()
    }
}

impl Chain {
    /// A chain of trees already open, in this order.
    ///
    /// # Errors
    ///
    /// `InvalidInput` for no tree at all, or more entries than 64 bits
    /// count.
    pub fn new(trees: impl IntoIterator<Item = Tree>) -> Result<Self> {
        let trees: Vec<Tree> = trees.into_iter().collect();
        if trees.is_empty() {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "a chain needs at least one tree",
            ));
        }
        let mut starts = Vec::with_capacity(trees.len() + 1);
        let mut clusters = Vec::new();
        let mut at = 0_u64;
        for tree in &trees {
            starts.push(at);
            let end = at
                .checked_add(tree.len())
                .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "too many entries"))?;
            clusters.extend(tree.clusters().iter().filter_map(|c| {
                let (a, b) = (at.checked_add(c.start)?, at.checked_add(c.end)?.min(end));
                (a < b).then_some(a..b)
            }));
            at = end;
        }
        starts.push(at);
        Ok(Self {
            inner: Arc::new(Inner {
                trees,
                starts,
                clusters,
            }),
        })
    }

    /// Opens the tree at `tree` in each of the local files at `paths`.
    ///
    /// # Errors
    ///
    /// As [`File::open`] and [`File::tree`], for the first file that fails
    /// (the error names it), and as [`Chain::new`].
    pub fn open<P: AsRef<Path>>(paths: impl IntoIterator<Item = P>, tree: &str) -> Result<Self> {
        let trees = paths
            .into_iter()
            .map(|path| {
                let path = path.as_ref();
                File::open(path)
                    .and_then(|f| f.tree(tree))
                    .map_err(|e| e.with_context(Context::Key(path.display().to_string())))
            })
            .collect::<Result<Vec<Tree>>>()?;
        Self::new(trees)
    }

    /// The number of entries: the sum of the trees'.
    pub fn len(&self) -> u64 {
        self.inner.starts.last().copied().unwrap_or(0)
    }

    /// Whether there are no entries.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The trees, in order.
    pub fn trees(&self) -> &[Tree] {
        &self.inner.trees
    }

    /// The entries of the chain that tree `i` holds.
    pub fn entries_of(&self, i: usize) -> Option<Range<u64>> {
        let starts = &self.inner.starts;
        Some(*starts.get(i)?..*starts.get(i + 1)?)
    }

    /// The first tree: it names the chain's branches and their types.
    fn first(&self) -> Result<&Tree> {
        self.inner
            .trees
            .first()
            .ok_or_else(|| Error::malformed("a chain of no tree"))
    }

    /// A typed reader of a branch, checked against every tree of the
    /// chain; see [`Tree::branch`].
    ///
    /// # Errors
    ///
    /// As [`Tree::branch`], for the first tree it fails for.
    pub fn branch<T: ColumnType>(&self, name: &str) -> Result<ChainBranchReader<'_, T>> {
        for tree in &self.inner.trees {
            tree.branch::<T>(name)?;
        }
        Ok(ChainBranchReader {
            chain: self,
            name: name.to_owned(),
            _type: PhantomData,
        })
    }

    /// Reads a branch over a selection of entries of the chain, without
    /// naming its type; see [`Tree::read`].
    ///
    /// # Errors
    ///
    /// As [`Tree::read`], and `TypeMismatch` if a tree holds the branch
    /// with another type than the first.
    pub fn read(&self, name: &str, selection: impl Into<EntrySelection>) -> Result<Column> {
        let runs = selection.into().resolve(self.len())?;
        self.read_column(name, &runs)
    }

    /// A reader of every readable branch (of the first tree) over every
    /// entry, one batch per cluster; narrow it with the builder's methods.
    pub fn reader(&self) -> ReaderBuilder<Chain> {
        ReaderBuilder::new(self.clone())
    }

    /// Typed rows, entry by entry; see [`Tree::rows`].
    ///
    /// # Errors
    ///
    /// As [`Tree::rows`].
    pub fn rows<R: Row>(&self) -> Result<Rows<Chain, R>> {
        self.reader().rows::<R>()
    }

    /// Typed rows of a tuple of fields, read from the named branches; see
    /// [`Tree::rows_of`].
    ///
    /// # Errors
    ///
    /// As [`Tree::rows_of`].
    pub fn rows_of<R: Row, const N: usize>(&self, names: [&str; N]) -> Result<Rows<Chain, R>> {
        self.reader().rows_of::<R, N>(names)
    }
}

/// A typed reader of one branch of a [`Chain`]; made by [`Chain::branch`].
pub struct ChainBranchReader<'c, T> {
    chain: &'c Chain,
    name: String,
    _type: PhantomData<fn() -> T>,
}

impl<T> fmt::Debug for ChainBranchReader<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChainBranchReader")
            .field("branch", &self.name)
            .finish_non_exhaustive()
    }
}

impl<T: ColumnType> ChainBranchReader<'_, T> {
    /// Reads the branch over a selection of entries of the chain.
    ///
    /// # Errors
    ///
    /// As [`Chain::read`].
    pub fn read(&self, selection: impl Into<EntrySelection>) -> Result<T::Output> {
        T::from_column(self.chain.read(&self.name, selection)?)
    }
}

/// Appends the entries of `src` to `dst`: columns of one branch, from two
/// trees.
fn append(dst: &mut Column, src: Column) -> Result<()> {
    let other = || {
        Error::new(
            ErrorKind::TypeMismatch,
            "the trees of the chain hold this branch in different shapes",
        )
    };
    match (dst, src) {
        (Column::Values(d), Column::Values(s)) => extend_array(d, s),
        (
            Column::Fixed { len, values },
            Column::Fixed {
                len: other_len,
                values: more,
            },
        ) if *len == other_len => extend_array(values, more),
        (
            Column::Jagged { offsets, values },
            Column::Jagged {
                offsets: more_offsets,
                values: more,
            },
        ) => {
            let base = offsets.last().copied().unwrap_or(0);
            for o in more_offsets.iter().skip(1) {
                offsets.push(
                    base.checked_add(*o)
                        .ok_or_else(|| Error::new(ErrorKind::LimitExceeded, "too many values"))?,
                );
            }
            if offsets.is_empty() {
                offsets.push(0);
            }
            extend_array(values, more)
        }
        (Column::Strings(d), Column::Strings(s)) => {
            d.extend(s);
            Ok(())
        }
        (Column::Objects(d), Column::Objects(s)) => {
            d.extend(s);
            Ok(())
        }
        _ => Err(other()),
    }
}

impl sealed::Sealed for Chain {}

impl Readable for Chain {
    fn num_entries_(&self) -> u64 {
        self.len()
    }
    fn clusters_(&self) -> &[Range<u64>] {
        &self.inner.clusters
    }
    fn every_column(&self) -> Vec<String> {
        self.inner
            .trees
            .first()
            .map(Readable::every_column)
            .unwrap_or_default()
    }
    fn interpretation_of(&self, name: &str) -> Result<Interpretation> {
        self.first()?.interpretation_of(name)
    }
    fn expand(&self, name: &str) -> Result<Vec<String>> {
        self.first()?.expand(name)
    }
}

impl SyncReadable for Chain {
    fn read_column(&self, name: &str, runs: &[Range<u64>]) -> Result<Column> {
        let wanted = self.interpretation_of(name)?;
        let mut out: Option<Column> = None;
        for (i, tree) in self.inner.trees.iter().enumerate() {
            let Some(span) = self.entries_of(i) else {
                continue;
            };
            // The runs that fall in this tree, in its own entries.
            let local: Vec<Range<u64>> = runs
                .iter()
                .filter_map(|r| {
                    let (a, b) = (r.start.max(span.start), r.end.min(span.end));
                    (a < b).then(|| a - span.start..b - span.start)
                })
                .collect();
            // The first tree is read even for nothing: an empty selection
            // still has the branch's type.
            if local.is_empty() && (out.is_some() || i > 0) {
                continue;
            }
            let named = |e: Error| e.with_context(Context::Key(format!("tree {i} of the chain")));
            let found = tree.interpretation_of(name).map_err(named)?;
            if found != wanted {
                return Err(named(Error::new(
                    ErrorKind::TypeMismatch,
                    format!("branch `{name}` holds {found} here, and {wanted} in the first tree"),
                )));
            }
            let column = tree.read_column(name, &local).map_err(named)?;
            match out.as_mut() {
                Some(all) => append(all, column).map_err(named)?,
                None => out = Some(column),
            }
        }
        out.ok_or_else(|| Error::malformed("a chain of no tree"))
    }
    fn with_source(&self, _: Arc<dyn ReadAt>) -> Self {
        // A chain reads its files' own sources.
        self.clone()
    }
    fn plan(&self, _: &str, _: &[Range<u64>]) -> Vec<Range<FileOffset>> {
        Vec::new()
    }
    fn file_len(&self) -> u64 {
        self.inner
            .trees
            .iter()
            .fold(0, |n, t| n.saturating_add(SyncReadable::file_len(t)))
    }
}
