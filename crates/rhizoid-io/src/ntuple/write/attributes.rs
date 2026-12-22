//! Attribute sets written new, as ROOT 6.42's `RNTupleAttrSetWriter`
//! writes them (`ROOT/RNTupleAttrWriting.hxx`, which ROOT marks a
//! prototype): an `RNTuple` of its own, named after the set, whose
//! entries are ranges of entries of the `RNTuple` it belongs to, each with
//! values. Its fields are those of schema version 1.0: `_rangeStart` and
//! `_rangeLen` (`std::uint64_t`), then `_userData`, a record with no type
//! name whose members are the set's fields. Its header is written when the
//! set is made; its clusters, page list, footer and anchor when its
//! `RNTuple` is finished, after that one's clusters and before its footer,
//! which links to the set's anchor. The anchor is a `ROOT::RNTuple` key of
//! the directory that no key list names, as ROOT hides it.

use super::schema::cpp_type;
use super::{NTupleState, RNTupleOptions};
use crate::class;
use crate::columnar::{Column, FieldType, Record};
use crate::core::error::{Error, Result};
use crate::ntuple::format::{AttributeSet, Locator};
use crate::streamer::{Scalar, Scalars};
use crate::write::{WritableFile, check_name};

/// The schema version of the attribute sets written: ROOT 6.42's.
const SCHEMA_VERSION: (u16, u16) = (1, 0);

/// An attribute set being written: its `RNTuple`, and the entries not yet
/// written.
#[derive(Debug)]
pub(crate) struct SetState {
    ntuple: NTupleState,
    /// The set's fields, the members of `_userData`.
    fields: Vec<(String, FieldType)>,
    /// Of each entry not yet written: the range's first entry and length.
    starts: Vec<u64>,
    lens: Vec<u64>,
    /// A column for each field, of the entries not yet written; none
    /// while there is none.
    values: Vec<Column>,
}

/// Refuses a name ROOT 6.42 refuses for an attribute set, or that cannot
/// name a key.
pub(crate) fn check_set_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(Error::invalid_input("an attribute set needs a name"));
    }
    if name.starts_with("__") {
        return Err(Error::invalid_input(format!(
            "attribute set `{name}`: names starting with `__` are kept for ROOT's own use"
        )));
    }
    if name.contains(['/', ';']) {
        return Err(Error::invalid_input(format!(
            "attribute set `{name}`: `/` and `;` cannot be in the name of its anchor's key; \
             rename it"
        )));
    }
    check_name(name)
}

/// Refuses fields ROOT 6.42 refuses in an attribute set, or that cannot
/// be fields.
fn check_fields(fields: &[(String, FieldType)]) -> Result<()> {
    for (i, (field, ty)) in fields.iter().enumerate() {
        if field.is_empty() || field.contains(['.', '/']) {
            return Err(Error::invalid_input(format!(
                "invalid field name `{field}`: a field's name is not empty and has no `.` or \
                 `/`, which separate the names of a field's path; rename it"
            )));
        }
        if fields[..i].iter().any(|(earlier, _)| earlier == field) {
            return Err(Error::invalid_input(format!(
                "two fields are named `{field}`: rename one"
            )));
        }
        if cpp_type(ty)?.is_empty() {
            return Err(Error::invalid_input(format!(
                "field `{field}` is {ty}, a record without a class name or what holds one: \
                 ROOT 6.42 refuses those in attribute sets; name the record's class"
            )));
        }
    }
    Ok(())
}

/// The `RNTuple` of attribute set `name` of these fields, in directory
/// `dir`: ROOT's meta fields, then these under `_userData`. Nothing written.
fn schema(
    name: &str,
    fields: &[(String, FieldType)],
    options: &RNTupleOptions,
    dir: usize,
) -> Result<NTupleState> {
    check_set_name(name)?;
    check_fields(fields)?;
    let user = fields.iter().fold(Record::new(""), |r, (field, ty)| {
        r.member(field, ty.clone())
    });
    let meta = [
        ("_rangeStart".to_owned(), FieldType::Scalar(Scalar::U64)),
        ("_rangeLen".to_owned(), FieldType::Scalar(Scalar::U64)),
        ("_userData".to_owned(), FieldType::Record(user)),
    ];
    // The pages as those of the `RNTuple` it belongs to, as ROOT writes
    // them; no description, as ROOT's has none by default.
    let options = RNTupleOptions {
        description: String::new(),
        names: None,
        precisions: Vec::new(),
        ..options.clone()
    };
    NTupleState::build(name, options, &meta, dir)
}

/// The header envelope attribute set `name` of these fields would have.
pub(crate) fn set_header(name: &str, fields: &[(String, FieldType)]) -> Result<Vec<u8>> {
    schema(name, fields, &RNTupleOptions::new(), 0)?.header_envelope()
}

impl SetState {
    /// Attribute set `name`, of these fields, in directory `dir`, its
    /// pages written as `options` says: its header written, and the
    /// descriptions of the classes of its fields kept for the file.
    pub(crate) fn new(
        file: &mut WritableFile,
        dir: usize,
        name: &str,
        fields: Vec<(String, FieldType)>,
        options: &RNTupleOptions,
    ) -> Result<Self> {
        let mut ntuple = schema(name, &fields, options, dir)?;
        let types: Vec<&FieldType> = fields.iter().map(|(_, ty)| ty).collect();
        let infos = class::known_infos(&types, class::Holder::RNTuple);
        file.check_records(&infos)?;
        ntuple.write_header(file)?;
        file.register_records(&infos);
        Ok(Self {
            ntuple,
            fields,
            starts: Vec::new(),
            lens: Vec::new(),
            values: Vec::new(),
        })
    }

    /// Its name.
    pub(crate) fn name(&self) -> &str {
        &self.ntuple.name
    }

    /// Its fields.
    pub(crate) fn fields(&self) -> &[(String, FieldType)] {
        &self.fields
    }

    /// Adds entries: the ranges `starts` and `lens`, of the values
    /// `values`, a column for each field, all of as many entries. A cluster
    /// is written once those buffered are large enough.
    pub(crate) fn add(
        &mut self,
        file: &mut WritableFile,
        starts: &[u64],
        lens: &[u64],
        values: Vec<Column>,
    ) -> Result<()> {
        let n = starts.len();
        if lens.len() != n
            || values.len() != self.fields.len()
            || values.iter().any(|v| v.len() != n)
        {
            return Err(Error::invalid_input(
                "attribute entries of ranges and values of other lengths",
            ));
        }
        if self.values.is_empty() {
            self.values = values;
        } else {
            for (buffered, more) in self.values.iter_mut().zip(values) {
                buffered.append(more)?;
            }
        }
        self.starts.extend_from_slice(starts);
        self.lens.extend_from_slice(lens);
        let buffered = self.starts.len();
        let bytes = |k: usize| 16 * k + self.values.iter().map(|c| c.bytes(&(0..k))).sum::<usize>();
        if self.ntuple.cluster(buffered, bytes).is_some() {
            self.flush(file)?;
        }
        Ok(())
    }

    /// Writes the entries buffered as a cluster.
    fn flush(&mut self, file: &mut WritableFile) -> Result<()> {
        if self.starts.is_empty() {
            return Ok(());
        }
        let len = self.starts.len();
        let fields = self
            .fields
            .iter()
            .map(|(name, _)| name.clone())
            .zip(core::mem::take(&mut self.values))
            .collect();
        let columns = [
            Column::Values(Scalars::U64(core::mem::take(&mut self.starts))),
            Column::Values(Scalars::U64(core::mem::take(&mut self.lens))),
            Column::Struct {
                name: String::new(),
                len,
                fields,
            },
        ];
        self.ntuple.check_written()?;
        let written = self.ntuple.write_cluster(file, &columns);
        self.ntuple.failed = written.is_err();
        written
    }

    /// Writes its last cluster, its page list (none if it has no entry,
    /// as ROOT writes none), its footer and its anchor: the record of it
    /// that the footer of its `RNTuple` links to.
    pub(crate) fn finish(mut self, file: &mut WritableFile) -> Result<AttributeSet> {
        self.flush(file)?;
        let ntuple = &self.ntuple;
        ntuple.check_written()?;
        let groups = if ntuple.entries > 0 {
            vec![ntuple.page_list(file)?]
        } else {
            Vec::new()
        };
        let footer = file.append_envelope(
            ntuple.dir,
            &super::footer(ntuple.header_checksum, &groups, &[], &[])?,
            ntuple.options.max_key_size,
        )?;
        let anchor = super::anchor(ntuple.header, footer, ntuple.options.max_key_size);
        let (offset, nbytes) = file.append_attribute_anchor(ntuple.dir, &ntuple.name, &anchor)?;
        Ok(AttributeSet {
            version: SCHEMA_VERSION,
            anchor_len: u32::try_from(anchor.len())
                .map_err(|_| Error::limit_exceeded("an attribute anchor of 4 GiB or more"))?,
            locator: Locator::new(offset, nbytes),
            name: self.ntuple.name,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::error::ErrorKind;

    /// Fields of no name, of a path's separator, of one name twice, or
    /// of a record without a class name are refused, saying why.
    #[test]
    fn fields_root_refuses_are_refused() {
        let int = FieldType::Scalar(Scalar::I32);
        let refused = |fields: &[(&str, FieldType)]| {
            let fields: Vec<(String, FieldType)> = fields
                .iter()
                .map(|(n, ty)| ((*n).to_owned(), ty.clone()))
                .collect();
            let e = check_fields(&fields).expect_err("refused");
            (e.kind(), e.to_string())
        };
        assert_eq!(
            refused(&[("a.b", int.clone())]),
            (
                ErrorKind::InvalidInput,
                "invalid field name `a.b`: a field's name is not empty and has no `.` or `/`, \
                 which separate the names of a field's path; rename it"
                    .to_owned()
            )
        );
        assert_eq!(
            refused(&[("a", int.clone()), ("a", int.clone())]),
            (
                ErrorKind::InvalidInput,
                "two fields are named `a`: rename one".to_owned()
            )
        );
        let untyped = FieldType::Vec(Box::new(FieldType::Record(
            Record::new("").member("x", int),
        )));
        let (kind, message) = refused(&[("hits", untyped)]);
        assert_eq!(kind, ErrorKind::InvalidInput);
        assert!(
            message.starts_with("field `hits` is ")
                && message.ends_with(
                    ", a record without a class name or what holds one: ROOT 6.42 refuses \
                     those in attribute sets; name the record's class"
                ),
            "{message}"
        );
        let e = check_set_name("a/b").expect_err("a key's");
        assert_eq!(
            (e.kind(), e.to_string()),
            (
                ErrorKind::InvalidInput,
                "attribute set `a/b`: `/` and `;` cannot be in the name of its anchor's key; \
                 rename it"
                    .to_owned()
            )
        );
    }

    /// Entries whose ranges, lengths or values are not as many, or whose
    /// values are not one column for each field, are refused.
    #[test]
    fn entries_of_other_lengths_are_refused() {
        let dir = std::env::temp_dir().join(format!("rhizoid-set-lengths-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let mut file =
            WritableFile::create(&dir.join("s.root"), crate::WriteOptions::new()).expect("create");
        let fields = vec![("tag".to_owned(), FieldType::Scalar(Scalar::I32))];
        let mut set =
            SetState::new(&mut file, 0, "runs", fields, &RNTupleOptions::new()).expect("set");
        let tags = |n: usize| Column::Values(Scalars::I32(vec![7; n]));
        let cases: [(&[u64], &[u64], Vec<Column>); 3] = [
            // No length for the range.
            (&[0], &[], vec![tags(1)]),
            // No column for the field.
            (&[0], &[1], Vec::new()),
            // Two values for one range.
            (&[0], &[1], vec![tags(2)]),
        ];
        for (starts, lens, values) in cases {
            let e = set
                .add(&mut file, starts, lens, values)
                .expect_err("other lengths");
            assert_eq!(
                (e.kind(), e.to_string()),
                (
                    ErrorKind::InvalidInput,
                    "attribute entries of ranges and values of other lengths".to_owned()
                )
            );
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}
