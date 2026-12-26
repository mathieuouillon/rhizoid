//! Writing columns whose types are known when the program runs:
//! [`ColumnWriter`].

use core::fmt;

use super::WritableFile;
use crate::columnar::{Batch, Column, FieldType, Scalar, Scalars, decoded};
use crate::core::error::{Context, Error, Result};
use crate::element::{RowField, tuple_at, tuple_index};
use crate::ntuple::RNTupleOptions;
use crate::ntuple::write::NTupleState;
use crate::tree::write::{Target, TreeOptions, TreeState};

/// Writes columns to a tree or an `RNTuple` whose branches are named and
/// typed when the program runs, a batch at a time: what a converter from
/// another format needs, where [`TreeWriter`](crate::tree::TreeWriter) wants a
/// row type. From [`DirWriter::tree_columns`](crate::DirWriter::tree_columns)
/// or [`DirWriter::rntuple_columns`](crate::DirWriter::rntuple_columns).
///
/// A column is written as the reader gives it, and nested ones are too:
/// lists, records and variants of anything, where the file has a field or
/// a branch for them. In a tree, a list has a counter of its own unless
/// [`TreeOptions::counters`] names one.
///
/// The tree or `RNTuple` is complete once [`finish`](Self::finish)
/// returns. A writer dropped before `finish` writes nothing more: it is not
/// in the file, its name stays taken, and finishing the file fails with an
/// error naming it.
///
/// ```
/// use rhizoid_io::columnar::{Batch, Column, FieldType};
/// use rhizoid_io::{File, FileWriter, ReadOptions, TreeOptions, WriteOptions};
/// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-columns-{}", std::process::id()));
/// # std::fs::create_dir_all(&dir)?;
/// # let path = dir.join("t.root");
///
/// let fields = [
///     ("run", FieldType::of::<i32>()),
///     ("pt", FieldType::of::<Vec<f32>>()),
/// ];
/// let f = FileWriter::create(&path, WriteOptions::new())?;
/// let mut t = f.tree_columns("Events", &fields, TreeOptions::new())?;
/// t.write(&Batch::from_columns([
///     ("run", Column::from(vec![1, 1, 2])),
///     ("pt", Column::from(vec![vec![41.5_f32, 20.25], vec![], vec![7.0]])),
/// ])?)?;
/// t.finish()?;
/// f.finish()?;
///
/// let tree = File::open(&path, ReadOptions::new())?.tree("Events")?;
/// assert_eq!(tree.column::<i32>("run")?.read(..)?, [1, 1, 2]);
/// # std::fs::remove_dir_all(&dir).ok();
/// # Ok::<(), rhizoid_io::Error>(())
/// ```
#[must_use = "a writer writes nothing unless `finish()` is called, and the file's `finish` then fails"]
pub struct ColumnWriter<'a> {
    state: Option<State>,
    target: Target<'a>,
    names: Vec<String>,
    types: Vec<FieldType>,
    /// The entries not yet written, a column for each field.
    buffered: Vec<Column>,
}

enum State {
    Tree(TreeState),
    NTuple(NTupleState),
}

impl State {
    fn entries(&self) -> u64 {
        match self {
            Self::Tree(s) => s.entries(),
            Self::NTuple(s) => s.entries(),
        }
    }

    /// How many of the entries from `start` make a cluster, if they do.
    fn cluster(&self, columns: &[Column], start: usize) -> Option<usize> {
        let n = columns.first().map_or(0, Column::len) - start;
        let bytes = |k: usize| columns.iter().map(|c| c.bytes(&(start..start + k))).sum();
        match self {
            Self::Tree(s) => s.cluster(n, bytes),
            Self::NTuple(s) => s.cluster(n, bytes),
        }
    }

    fn write(&mut self, file: &mut WritableFile, columns: &[Column]) -> Result<()> {
        match self {
            Self::Tree(s) => s.write(file, columns),
            Self::NTuple(s) => s.write(file, columns),
        }
    }

    fn place(&self) -> (usize, &str) {
        match self {
            Self::Tree(s) => s.place(),
            Self::NTuple(s) => s.place(),
        }
    }

    fn keep(&mut self, columns: Vec<Column>) {
        match self {
            Self::Tree(s) => s.keep(columns),
            Self::NTuple(s) => s.keep(columns),
        }
    }
}

/// Whether a column holds what a field of this type does, to any depth. The
/// members of a tuple go by their names, in any order ([`tuples_in_order`]).
fn holds(ty: &FieldType, column: &Column) -> bool {
    let number = |ty: &FieldType, values: &Scalars| matches!(ty, FieldType::Scalar(s) | FieldType::Atomic(s) if decoded(*s) == values.scalar());
    // An optional value is none or one.
    if let (
        FieldType::Optional(_) | FieldType::Owned(_),
        Column::Jagged { offsets, .. } | Column::List { offsets, .. },
    ) = (ty, column)
        && offsets.windows(2).any(|w| w[1] - w[0] > 1)
    {
        return false;
    }
    match (ty, column) {
        (FieldType::Scalar(_) | FieldType::Atomic(_), Column::Values(values)) => number(ty, values),
        (FieldType::Bitset(len), Column::Fixed { len: n, values }) => {
            len == n && values.scalar() == Scalar::Bool
        }
        (FieldType::String, Column::Strings(_)) => true,
        (FieldType::Array { len, item }, Column::Fixed { len: n, values }) => {
            len == n && number(item, values)
        }
        (FieldType::Array { len, item }, Column::Array { len: n, items }) => {
            len == n && holds(item, items)
        }
        (
            FieldType::Vec(item)
            | FieldType::Optional(item)
            | FieldType::Owned(item)
            | FieldType::Set { item, .. },
            Column::Jagged { offsets, values },
        ) => match &**item {
            // Arrays in lists, as a branch of several dimensions reads.
            FieldType::Array { len, item } => {
                number(item, values) && offsets.iter().all(|o| o.is_multiple_of(*len))
            }
            FieldType::Bitset(len) => {
                values.scalar() == Scalar::Bool && offsets.iter().all(|o| o.is_multiple_of(*len))
            }
            item => number(item, values),
        },
        (
            FieldType::Vec(item)
            | FieldType::Optional(item)
            | FieldType::Owned(item)
            | FieldType::Set { item, .. },
            Column::List { items, .. },
        ) => holds(item, items),
        (FieldType::Map { key, value, .. }, Column::List { items, .. }) => match &**items {
            Column::Struct { fields, .. } => holds_members(&[key, value], fields),
            _ => false,
        },
        (FieldType::Tuple(items), Column::Struct { fields, .. }) => {
            holds_members(&items.iter().collect::<Vec<_>>(), fields)
        }
        (FieldType::Record(record), Column::Struct { fields, .. }) => {
            record.members().count() == fields.len()
                && record
                    .members()
                    .zip(fields)
                    .all(|((name, ty), (field, c))| name == field && holds(ty, c))
        }
        (FieldType::Variant(items), Column::Union { alternatives, .. }) => {
            items.len() == alternatives.len()
                && items.iter().zip(alternatives).all(|(ty, c)| holds(ty, c))
        }
        _ => false,
    }
}

/// Whether the columns of a tuple's members hold what these types do.
fn holds_members(types: &[&FieldType], fields: &[(String, Column)]) -> bool {
    types.len() == fields.len()
        && types.iter().enumerate().all(|(i, ty)| {
            tuple_at(fields, i)
                .and_then(|at| fields.get(at))
                .is_some_and(|(_, c)| holds(ty, c))
        })
}

/// Puts the members of the tuples in a column that [`holds`] this type in
/// order: those read from a file of ROOT on Linux are last first, and
/// columns are joined and written by position.
fn tuples_in_order(ty: &FieldType, column: &mut Column) {
    match (ty, column) {
        (
            FieldType::Vec(item)
            | FieldType::Optional(item)
            | FieldType::Owned(item)
            | FieldType::Array { item, .. }
            | FieldType::Set { item, .. },
            Column::List { items, .. } | Column::Array { items, .. },
        ) => tuples_in_order(item, items),
        (FieldType::Map { key, value, .. }, Column::List { items, .. }) => {
            if let Column::Struct { fields, .. } = &mut **items {
                members_in_order(&[key, value], fields);
            }
        }
        (FieldType::Tuple(items), Column::Struct { fields, .. }) => {
            members_in_order(&items.iter().collect::<Vec<_>>(), fields);
        }
        (FieldType::Record(record), Column::Struct { fields, .. }) => {
            for ((_, ty), (_, c)) in record.members().zip(fields) {
                tuples_in_order(ty, c);
            }
        }
        (FieldType::Variant(items), Column::Union { alternatives, .. }) => {
            for (ty, c) in items.iter().zip(alternatives) {
                tuples_in_order(ty, c);
            }
        }
        _ => {}
    }
}

/// [`tuples_in_order`], of a tuple's members and what they hold.
fn members_in_order(types: &[&FieldType], fields: &mut [(String, Column)]) {
    if fields.iter().all(|(name, _)| tuple_index(name).is_some()) {
        fields.sort_by_key(|(name, _)| tuple_index(name));
    }
    for (ty, (_, c)) in types.iter().zip(fields) {
        tuples_in_order(ty, c);
    }
}

impl fmt::Debug for ColumnWriter<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ColumnWriter")
            .field("columns", &self.names)
            .field("entries", &self.len())
            .finish_non_exhaustive()
    }
}

impl<'a> ColumnWriter<'a> {
    fn new(state: State, target: Target<'a>, fields: Vec<(String, FieldType)>) -> Self {
        let (names, types) = fields.into_iter().unzip();
        Self {
            state: Some(state),
            target,
            names,
            types,
            buffered: Vec::new(),
        }
    }

    pub(crate) fn tree(
        mut target: Target<'a>,
        name: &str,
        fields: &[(&str, FieldType)],
        options: TreeOptions,
    ) -> Result<Self> {
        let mut fields: Vec<RowField> = fields
            .iter()
            .map(|(name, ty)| RowField {
                name: (*name).to_owned(),
                ty: ty.clone(),
                count: None,
                counter: false,
                aliases: Vec::new(),
                default: false,
            })
            .collect();
        options.count(&mut fields)?;
        let state = TreeState::start(&mut target, name, &fields, options)?;
        let fields = fields.into_iter().map(|f| (f.name, f.ty)).collect();
        Ok(Self::new(State::Tree(state), target, fields))
    }

    pub(crate) fn rntuple(
        mut target: Target<'a>,
        name: &str,
        fields: &[(&str, FieldType)],
        options: RNTupleOptions,
    ) -> Result<Self> {
        let fields: Vec<(String, FieldType)> = fields
            .iter()
            .map(|(name, ty)| ((*name).to_owned(), ty.clone()))
            .collect();
        let state = NTupleState::start(&mut target, name, &fields, options)?;
        Ok(Self::new(State::NTuple(state), target, fields))
    }

    /// The names of the columns, in order.
    pub fn columns(&self) -> &[String] {
        &self.names
    }

    /// The number of entries written.
    pub fn len(&self) -> u64 {
        let buffered = self.buffered.first().map_or(0, Column::len) as u64;
        self.state.as_ref().map_or(0, State::entries) + buffered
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
                batch
                    .column(n)
                    .ok_or_else(|| Error::not_found(format!("the batch has no column `{n}`")))
            })
            .collect::<Result<Vec<&Column>>>()?;
        self.write_columns(&columns)
    }

    /// Appends entries: a column for each of the writer's, in order, all
    /// of the same number of entries.
    ///
    /// # Errors
    ///
    /// `InvalidInput` for another number of columns, columns of different
    /// lengths, or lists that disagree with their counter
    /// ([`TreeOptions::counters`]); `LimitExceeded` for more values in an
    /// entry than their counter's integer can say; `TypeMismatch` for a
    /// column of another type or shape than the writer was made with, or
    /// whose offsets do not fit its values (in all of these, nothing of the
    /// batch is written); I/O errors writing a cluster.
    pub fn write_columns(&mut self, columns: &[&Column]) -> Result<()> {
        let written = self.append(columns);
        // An error says the key it is of.
        match &self.state {
            Some(state) => {
                let (dir, name) = state.place();
                self.target.with(|f| f.of_key(dir, name, written))
            }
            None => written,
        }
    }

    fn append(&mut self, columns: &[&Column]) -> Result<()> {
        if columns.len() != self.types.len() {
            return Err(Error::invalid_input(format!(
                "{} columns for a writer of {}",
                columns.len(),
                self.types.len()
            )));
        }
        let entries = columns.first().map_or(0, |c| c.len());
        for ((column, ty), name) in columns.iter().zip(&self.types).zip(&self.names) {
            if column.len() != entries {
                return Err(Error::invalid_input(format!(
                    "column `{name}` has {} entries, the first has {entries}",
                    column.len()
                )));
            }
            // Before its type, which is read from sound offsets.
            if !column.is_sound() {
                return Err(Error::type_mismatch(
                    "the offsets or lengths in the column do not fit its values: \
                     offsets start at 0, never go back, and end with the values",
                )
                .with_context(Context::Column(name.clone())));
            }
            if !holds(ty, column) {
                return Err(Error::type_mismatch(format!(
                    "the column holds {}, not {ty} as it was declared",
                    column.describe()
                ))
                .with_context(Context::Column(name.clone())));
            }
        }
        let Some(state) = self.state.as_mut() else {
            return Err(Error::invalid_input("the writer is finished"));
        };
        if let State::Tree(tree) = &*state {
            let buffered = self.buffered.first().map_or(0, Column::len) as u64;
            tree.check_columns(columns, tree.entries() + buffered)?;
        }
        let columns = columns.iter().zip(&self.types).map(|(column, ty)| {
            let mut column = (*column).clone();
            tuples_in_order(ty, &mut column);
            column
        });
        if self.buffered.is_empty() {
            self.buffered = columns.collect();
        } else {
            for (buffered, column) in self.buffered.iter_mut().zip(columns) {
                buffered.append(column)?;
            }
        }
        // Whole clusters out of what is buffered, the rest kept.
        let buffered = self.buffered.first().map_or(0, Column::len);
        let mut start = 0;
        while start < buffered {
            let Some(n) = state.cluster(&self.buffered, start) else {
                break;
            };
            let cluster: Vec<Column> = self
                .buffered
                .iter()
                .map(|c| c.slice(start..start + n))
                .collect();
            self.target.with(|f| state.write(f, &cluster))?;
            start += n;
        }
        if start > 0 {
            self.buffered = self
                .buffered
                .iter()
                .map(|c| c.slice(start..buffered))
                .collect();
        }
        Ok(())
    }

    /// Writes the last cluster and what describes the tree or `RNTuple`.
    ///
    /// # Errors
    ///
    /// I/O errors; `LimitExceeded` if a count or size exceeds ROOT's limits.
    pub fn finish(mut self) -> Result<()> {
        let Some(mut state) = self.state.take() else {
            return Ok(());
        };
        state.keep(core::mem::take(&mut self.buffered));
        match state {
            State::Tree(s) => self.target.with(|f| s.finish(f)),
            State::NTuple(s) => self.target.with(|f| s.finish(f)),
        }
    }
}

impl ColumnWriter<'_> {
    /// Gives up a writer whose writing failed: its name is free again,
    /// and nothing of it is in the file (what it wrote of a cluster is
    /// referred to by nothing).
    pub(crate) fn discard(mut self) {
        if let Some(state) = self.state.take() {
            let (dir, name) = state.place();
            let _ = self.target.with(|f| {
                f.close_name(dir, name);
                Ok(())
            });
        }
    }
}

impl Drop for ColumnWriter<'_> {
    fn drop(&mut self) {
        // No I/O, and nothing it buffered is written: the file only notes
        // the name, so that it refuses to close. A writer cannot outlive
        // its file, so `with` finds it open.
        if let Some(state) = self.state.take() {
            let (dir, name) = state.place();
            let _ = self.target.with(|f| {
                f.writer_dropped(dir, name);
                Ok(())
            });
        }
    }
}
