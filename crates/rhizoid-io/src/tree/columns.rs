//! Writing columns whose types are known when the program runs:
//! [`ColumnWriter`].

use core::fmt;

use super::select::Batch;
use super::write::{LeafBuffer, LeafKind, LeafShape, Target, TreeOptions, TreeState};
use crate::columnar::{Column, Interpretation};
use crate::core::error::{Error, ErrorKind, Result};
use crate::ntuple::RNTupleOptions;
use crate::ntuple::write::NTupleState;
use crate::streamer::{Array, Scalar};

/// Writes columns to a tree or an `RNTuple` whose branches are named and
/// typed when the program runs, a batch at a time: what a converter from
/// another format needs, where [`TreeWriter`](super::TreeWriter) wants a
/// row type. From [`DirWriter::tree_columns`](crate::DirWriter::tree_columns)
/// or [`DirWriter::rntuple_columns`](crate::DirWriter::rntuple_columns).
///
/// A column is written as the reader gives it: numbers
/// ([`Column::Values`]), arrays of a fixed length ([`Column::Fixed`]),
/// arrays of any length ([`Column::Jagged`]) and strings
/// ([`Column::Strings`]).
///
/// ```
/// use rhizoid_io::columnar::{Column, Interpretation};
/// use rhizoid_io::streamer::Scalar;
/// use rhizoid_io::tree::Batch;
/// use rhizoid_io::Array;
/// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-columns-{}", std::process::id()));
/// # std::fs::create_dir_all(&dir)?;
/// # let path = dir.join("t.root");
///
/// let fields = [
///     ("run", Interpretation::Primitive(Scalar::I32)),
///     ("pt", Interpretation::Jagged { scalar: Scalar::F32, inner: 1 }),
/// ];
/// rhizoid_io::create(&path, |f| {
///     let mut t = f.tree_columns("Events", &fields)?;
///     t.write(&Batch::from_columns([
///         ("run", Column::Values(Array::I32(vec![1, 1, 2]))),
///         (
///             "pt",
///             Column::Jagged { offsets: vec![0, 2, 2, 3], values: Array::F32(vec![41.5, 20.25, 7.0]) },
///         ),
///     ])?)?;
///     t.finish()
/// })?;
///
/// let tree = rhizoid_io::File::open(&path)?.tree("Events")?;
/// assert_eq!(tree.branch::<i32>("run")?.read(..)?, [1, 1, 2]);
/// # std::fs::remove_dir_all(&dir).ok();
/// # Ok::<(), rhizoid_io::Error>(())
/// ```
pub struct ColumnWriter<'a> {
    state: Option<State>,
    target: Target<'a>,
    names: Vec<String>,
    shapes: Vec<LeafShape>,
}

enum State {
    Tree(TreeState),
    NTuple(NTupleState),
}

impl fmt::Debug for ColumnWriter<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ColumnWriter")
            .field("columns", &self.names)
            .field("entries", &self.len())
            .finish_non_exhaustive()
    }
}

/// How a column of this interpretation is laid out when written.
fn shape_of(name: &str, i: &Interpretation) -> Result<LeafShape> {
    let native = |s: Scalar| {
        if matches!(s, Scalar::Float16(_) | Scalar::Double32(_)) {
            Err(Error::new(
                ErrorKind::Unsupported,
                format!("column `{name}`: packed numbers are read, not written"),
            ))
        } else {
            Ok(s)
        }
    };
    Ok(match i {
        Interpretation::Primitive(s) => LeafShape::new(native(*s)?, LeafKind::One),
        Interpretation::FixedArray { scalar, len } if *len > 0 => {
            LeafShape::new(native(*scalar)?, LeafKind::Fixed(*len))
        }
        Interpretation::Jagged { scalar, inner: 1 } => {
            LeafShape::new(native(*scalar)?, LeafKind::Jagged)
        }
        Interpretation::Strings => LeafShape::new(Scalar::I8, LeafKind::String),
        other => {
            return Err(Error::new(
                ErrorKind::Unsupported,
                format!("column `{name}` holds {other}, which is not written from columns"),
            ));
        }
    })
}

/// The type of an array's values.
fn scalar_of(a: &Array) -> Scalar {
    match a {
        Array::Bool(_) => Scalar::Bool,
        Array::I8(_) => Scalar::I8,
        Array::U8(_) => Scalar::U8,
        Array::I16(_) => Scalar::I16,
        Array::U16(_) => Scalar::U16,
        Array::I32(_) => Scalar::I32,
        Array::U32(_) => Scalar::U32,
        Array::I64(_) => Scalar::I64,
        Array::U64(_) => Scalar::U64,
        Array::F32(_) => Scalar::F32,
        Array::F64(_) => Scalar::F64,
    }
}

/// Appends values `range` of an array to a leaf's buffer, as one value,
/// one fixed array or one jagged entry.
fn put(buf: &mut LeafBuffer, a: &Array, range: core::ops::Range<usize>, kind: LeafKind) {
    macro_rules! each {
        ($($v:ident),*) => {
            match a {
                $(Array::$v(v) => {
                    let values = v.get(range).unwrap_or_default();
                    if kind == LeafKind::Jagged {
                        buf.put_jagged(values);
                    } else {
                        buf.put_fixed(values);
                    }
                })*
            }
        };
    }
    each!(Bool, I8, U8, I16, U16, I32, U32, I64, U64, F32, F64);
}

impl<'a> ColumnWriter<'a> {
    fn shapes(fields: &[(&str, Interpretation)]) -> Result<(Vec<String>, Vec<LeafShape>)> {
        let names = fields.iter().map(|(n, _)| (*n).to_owned()).collect();
        let shapes = fields
            .iter()
            .map(|(n, i)| shape_of(n, i))
            .collect::<Result<_>>()?;
        Ok((names, shapes))
    }

    pub(crate) fn tree(
        target: Target<'a>,
        name: &str,
        fields: &[(&str, Interpretation)],
        options: TreeOptions,
    ) -> Result<Self> {
        let (names, shapes) = Self::shapes(fields)?;
        let some: Vec<Option<LeafShape>> = shapes.iter().copied().map(Some).collect();
        let none = vec![None; shapes.len()];
        let classes = vec![None; shapes.len()];
        let state = TreeState::new(name, options, &names, &some, &none, &classes, target.dir)?;
        Ok(Self {
            state: Some(State::Tree(state)),
            target,
            names,
            shapes,
        })
    }

    pub(crate) fn rntuple(
        mut target: Target<'a>,
        name: &str,
        fields: &[(&str, Interpretation)],
        options: RNTupleOptions,
    ) -> Result<Self> {
        let (names, shapes) = Self::shapes(fields)?;
        let some: Vec<Option<LeafShape>> = shapes.iter().copied().map(Some).collect();
        let dir = target.dir;
        let state = target.with(|f| NTupleState::new(f, name, options, &names, &some, &[], dir))?;
        Ok(Self {
            state: Some(State::NTuple(state)),
            target,
            names,
            shapes,
        })
    }

    /// The names of the columns, in order.
    pub fn columns(&self) -> &[String] {
        &self.names
    }

    /// The number of entries written.
    pub fn len(&self) -> u64 {
        match &self.state {
            Some(State::Tree(s)) => s.entries(),
            Some(State::NTuple(s)) => s.entries(),
            None => 0,
        }
    }

    /// Whether no entry was written.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Appends the entries of a batch: its columns are matched to the
    /// writer's by name, and those it has besides are left out.
    ///
    /// # Errors
    ///
    /// `NotFound` for a column of the writer the batch does not have;
    /// as [`write_columns`](Self::write_columns).
    pub fn write(&mut self, batch: &Batch) -> Result<()> {
        let columns = self
            .names
            .iter()
            .map(|n| {
                batch.column(n).ok_or_else(|| {
                    Error::new(
                        ErrorKind::NotFound,
                        format!("the batch has no column `{n}`"),
                    )
                })
            })
            .collect::<Result<Vec<&Column>>>()?;
        self.write_columns(&columns)
    }

    /// Appends entries: a column for each of the writer's, in order, all
    /// of the same number of entries.
    ///
    /// # Errors
    ///
    /// `InvalidInput` for another number of columns, or columns of
    /// different lengths; `TypeMismatch` for a column of another type or
    /// shape than the writer was made with (nothing of the batch is
    /// written); I/O errors writing a cluster.
    pub fn write_columns(&mut self, columns: &[&Column]) -> Result<()> {
        let invalid = |m: String| Error::new(ErrorKind::InvalidInput, m);
        if columns.len() != self.shapes.len() {
            return Err(invalid(format!(
                "{} columns for a writer of {}",
                columns.len(),
                self.shapes.len()
            )));
        }
        let entries = columns.first().map_or(0, |c| c.len());
        for ((column, shape), name) in columns.iter().zip(&self.shapes).zip(&self.names) {
            if column.len() != entries {
                return Err(invalid(format!(
                    "column `{name}` has {} entries, the first has {entries}",
                    column.len()
                )));
            }
            let fits = match (column, shape.kind) {
                (Column::Values(a), LeafKind::One) => scalar_of(a) == shape.scalar,
                (Column::Fixed { len, values }, LeafKind::Fixed(n)) => {
                    *len == n && scalar_of(values) == shape.scalar
                }
                (Column::Jagged { offsets, values }, LeafKind::Jagged) => {
                    scalar_of(values) == shape.scalar
                        && offsets.windows(2).all(|w| w[0] <= w[1])
                        && offsets.last().is_none_or(|&end| end <= values.len())
                }
                (Column::Strings(_), LeafKind::String) => true,
                _ => false,
            };
            if !fits {
                return Err(Error::new(
                    ErrorKind::TypeMismatch,
                    format!("column `{name}` is not of the type and shape it was declared with"),
                ));
            }
        }
        let Some(state) = self.state.as_mut() else {
            return Err(Error::malformed("writer already finished"));
        };
        for entry in 0..entries {
            let bufs = match state {
                State::Tree(s) => s.buffers(),
                State::NTuple(s) => s.buffers(),
            };
            for ((column, shape), buf) in columns.iter().zip(&self.shapes).zip(bufs) {
                match column {
                    Column::Values(a) => put(buf, a, entry..entry + 1, shape.kind),
                    Column::Fixed { len, values } => {
                        put(buf, values, entry * len..(entry + 1) * len, shape.kind);
                    }
                    Column::Jagged { offsets, values } => {
                        let (a, b) = (
                            offsets.get(entry).copied().unwrap_or(0),
                            offsets.get(entry + 1).copied().unwrap_or(0),
                        );
                        put(buf, values, a..b, shape.kind);
                    }
                    Column::Strings(s) => {
                        buf.put_string(s.get(entry).map_or("", String::as_str));
                    }
                    Column::Objects(_) => {}
                }
            }
            match state {
                State::Tree(s) => self.target.with(|f| s.appended(f))?,
                State::NTuple(s) => self.target.with(|f| s.appended(f))?,
            }
        }
        Ok(())
    }

    /// Writes the last cluster and what describes the tree or `RNTuple`.
    ///
    /// # Errors
    ///
    /// I/O errors; `InvalidInput` if a count or size exceeds ROOT's limits.
    pub fn finish(mut self) -> Result<()> {
        match self.state.take() {
            Some(State::Tree(s)) => self.target.with(|f| s.finish(f)),
            Some(State::NTuple(s)) => self.target.with(|f| s.finish(f)),
            None => Ok(()),
        }
    }
}

impl Drop for ColumnWriter<'_> {
    fn drop(&mut self) {
        // No I/O here: the file finishes it when it closes.
        let _ = match self.state.take() {
            Some(State::Tree(s)) => self.target.with(|f| {
                f.defer_tree(s);
                Ok(())
            }),
            Some(State::NTuple(s)) => self.target.with(|f| {
                f.defer_ntuple(s);
                Ok(())
            }),
            None => Ok(()),
        };
    }
}
