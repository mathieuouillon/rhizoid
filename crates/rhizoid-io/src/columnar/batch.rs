//! [`Batch`]: columns of the same entries.

use core::ops::Range;

use super::{Column, ColumnType};
use crate::core::error::{Error, ErrorKind, Result};
use crate::core::names::instead;

/// The columns of one batch of entries.
#[derive(Clone, Debug, PartialEq)]
pub struct Batch {
    entries: Vec<Range<u64>>,
    columns: Vec<(String, Column)>,
}

impl Batch {
    pub(crate) fn new(entries: Vec<Range<u64>>, columns: Vec<(String, Column)>) -> Self {
        Self { entries, columns }
    }

    /// The number of entries.
    pub fn len(&self) -> usize {
        self.entries
            .iter()
            .map(|r| usize::try_from(r.end - r.start).unwrap_or(usize::MAX))
            .sum()
    }

    /// Whether there are no entries.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// A batch of columns of yours, by name: for a
    /// [`ColumnWriter`](crate::ColumnWriter), or to convert.
    ///
    /// # Errors
    ///
    /// `InvalidInput` for columns of different numbers of entries, or two
    /// of one name.
    pub fn from_columns<S: Into<String>>(
        columns: impl IntoIterator<Item = (S, Column)>,
    ) -> Result<Self> {
        let columns: Vec<(String, Column)> =
            columns.into_iter().map(|(n, c)| (n.into(), c)).collect();
        let entries = columns.first().map_or(0, |(_, c)| c.len());
        for (i, (name, column)) in columns.iter().enumerate() {
            if column.len() != entries {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    format!(
                        "column `{name}` has {} entries, the first has {entries}",
                        column.len()
                    ),
                ));
            }
            if columns.iter().take(i).any(|(n, _)| n == name) {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    format!("two columns named `{name}`"),
                ));
            }
        }
        let entries = u64::try_from(entries).unwrap_or(u64::MAX);
        Ok(Self {
            entries: core::iter::once(0..entries)
                .filter(|r| !r.is_empty())
                .collect(),
            columns,
        })
    }

    /// The same batch, of a tree that starts at entry `start` of a chain.
    pub(crate) fn starting(mut self, start: u64) -> Self {
        for run in &mut self.entries {
            *run = run.start.saturating_add(start)..run.end.saturating_add(start);
        }
        self
    }

    /// The entry numbers held, as runs.
    pub fn entry_ranges(&self) -> &[Range<u64>] {
        &self.entries
    }

    /// A column by branch name.
    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns
            .iter()
            .find_map(|(n, c)| (n == name).then_some(c))
    }

    /// The columns, in projection order.
    pub fn columns(&self) -> impl Iterator<Item = (&str, &Column)> {
        self.columns.iter().map(|(n, c)| (n.as_str(), c))
    }

    /// The columns, by value.
    pub fn into_columns(self) -> Vec<(String, Column)> {
        self.columns
    }

    /// A column as `T` (a copy).
    ///
    /// # Errors
    ///
    /// `NotFound` if the batch has no such column; `TypeMismatch` if it is
    /// not of type `T`.
    pub fn get<T: ColumnType>(&self, name: &str) -> Result<T::Output> {
        let column = self.column(name).ok_or_else(|| self.no_column(name))?;
        named::<T>(name, column.clone())
    }

    /// A column as `T`, taken out of the batch: what [`get`](Self::get)
    /// gives, without a copy.
    ///
    /// # Errors
    ///
    /// As [`get`](Self::get). The column is taken out all the same if it is
    /// not of type `T`.
    pub fn take<T: ColumnType>(&mut self, name: &str) -> Result<T::Output> {
        let at = self.columns.iter().position(|(n, _)| n == name);
        let at = at.ok_or_else(|| self.no_column(name))?;
        let (name, column) = self.columns.remove(at);
        named::<T>(&name, column)
    }

    fn no_column(&self, name: &str) -> Error {
        Error::new(
            ErrorKind::NotFound,
            format!(
                "the batch has no column `{name}`{}",
                instead(name, self.columns.iter().map(|(n, _)| n.as_str()))
            ),
        )
    }
}

/// A column as `T`; the error of one of another type names it.
fn named<T: ColumnType>(name: &str, column: Column) -> Result<T::Output> {
    T::from_column(column).map_err(|e| match e.kind() {
        ErrorKind::TypeMismatch => {
            let what = e.to_string();
            let what = what.strip_prefix("the column ").unwrap_or(&what).to_owned();
            Error::new(ErrorKind::TypeMismatch, format!("column `{name}` {what}"))
        }
        _ => e,
    })
}
