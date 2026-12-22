//! Reading branches of collections kept whole straight into columns:
//! collections of collections of numbers, and of strings, to any depth.
//! What `write.rs` writes from such columns, the other way around.

use super::Codec;
use crate::columnar::{Column, FieldType, Strings};
use crate::core::buffer::RBuffer;
use crate::core::error::{Error, Result};
use crate::streamer::{self, CppType, MEMBER_WISE, Scalar, Scalars};

/// A column of collections being read.
pub(super) struct Lists {
    /// Whether an entry says how many items it has, or has as many as there
    /// are up to its end (of a member of the items of a split collection);
    /// and whether these have a header.
    counted: bool,
    headed: bool,
    offsets: Vec<usize>,
    items: Items,
}

/// What the collections hold.
enum Items {
    Numbers(Scalar, Scalars),
    /// Strings' bytes, and where each ends.
    Text(Vec<u8>, Vec<usize>),
    Lists(Box<Lists>),
}

impl Items {
    fn of(ty: &CppType<'_>) -> Option<Self> {
        Some(match ty {
            CppType::Scalar(scalar) => Self::Numbers(*scalar, streamer::empty_array(*scalar)),
            CppType::Text(_) => Self::Text(Vec::new(), Vec::new()),
            item => Self::Lists(Box::new(Lists::counted(item)?)),
        })
    }

    /// Reads `n` items, and how many bytes they decode to. Every string and
    /// every collection takes a byte at least: reading ends where the entry
    /// does.
    fn read(&mut self, r: &mut RBuffer<'_>, n: usize) -> Result<usize> {
        let mut taken = 0;
        match self {
            Self::Numbers(scalar, values) => {
                streamer::read_array_into(r, *scalar, n, values)?;
                taken += n * scalar.size();
            }
            Self::Text(bytes, ends) => {
                for _ in 0..n {
                    let s = r.read_string_bytes()?;
                    bytes.extend_from_slice(s);
                    ends.push(bytes.len());
                    taken += size_of::<usize>() + s.len();
                }
            }
            Self::Lists(lists) => {
                for _ in 0..n {
                    taken += lists.read(r)?;
                }
            }
        }
        Ok(taken)
    }
}

impl Lists {
    /// Where the entries of a branch go, if they are such collections.
    pub(super) fn of(codec: &Codec) -> Option<Self> {
        match codec {
            Codec::Typed(class) => {
                let lists = Self::counted(&CppType::parse(class))?;
                // Numbers alone have a column of their own kind.
                (!matches!(lists.items, Items::Numbers(..))).then_some(lists)
            }
            Codec::Elements { item } => {
                let item = CppType::parse(item);
                Some(Self {
                    counted: false,
                    headed: item.has_header(),
                    offsets: vec![0],
                    items: Items::of(&item)?,
                })
            }
            _ => None,
        }
    }

    /// The type of the branch.
    pub(super) fn field_type(&self) -> FieldType {
        FieldType::Vec(Box::new(match &self.items {
            Items::Numbers(scalar, _) => FieldType::Scalar(*scalar),
            Items::Text(..) => FieldType::String,
            Items::Lists(lists) => lists.field_type(),
        }))
    }

    fn counted(ty: &CppType<'_>) -> Option<Self> {
        // Pointers to collections are behind class tags, or null.
        let item = ty.items().filter(|t| !t.is_pointer_to_collection())?;
        Some(Self {
            counted: true,
            headed: true,
            offsets: vec![0],
            items: Items::of(item)?,
        })
    }

    /// Reads one entry: a byte count, a version and the collection. How
    /// many bytes it decodes to.
    pub(super) fn entry(&mut self, bytes: &[u8]) -> Result<usize> {
        const BYTE_COUNT: u32 = 0x4000_0000;
        // Some writers store nothing for an empty collection.
        if bytes.is_empty() {
            self.end();
            return Ok(size_of::<usize>());
        }
        let mut r = RBuffer::new(bytes, 0);
        if self.headed {
            let count = r.read_u32()?;
            let version = r.read_i16()?;
            let following = u32::try_from(bytes.len().saturating_sub(4)).unwrap_or(u32::MAX);
            if count != following | BYTE_COUNT || version & MEMBER_WISE != 0 {
                return Err(Error::malformed("not a collection as it is streamed"));
            }
        }
        if !self.counted {
            let mut taken = size_of::<usize>();
            while r.remaining() > 0 {
                taken += self.items.read(&mut r, 1)?;
            }
            self.end();
            return Ok(taken);
        }
        let taken = self.read(&mut r)?;
        if r.remaining() != 0 {
            return Err(Error::malformed(format!(
                "{} bytes left after a collection",
                r.remaining()
            )));
        }
        Ok(taken)
    }

    /// Reads one collection, and how many bytes it decodes to. As deep as
    /// its type was parsed.
    fn read(&mut self, r: &mut RBuffer<'_>) -> Result<usize> {
        let n = r.read_count("collection size")?;
        let taken = self.items.read(r, n)?;
        self.end();
        Ok(size_of::<usize>() + taken)
    }

    /// Ends a collection: it has the items read since the one before.
    fn end(&mut self) {
        self.offsets.push(match &self.items {
            Items::Numbers(_, values) => values.len(),
            Items::Text(_, ends) => ends.len(),
            Items::Lists(lists) => lists.offsets.len() - 1,
        });
    }

    pub(super) fn finish(self) -> Column {
        let offsets = self.offsets;
        let items = match self.items {
            Items::Numbers(_, values) => return Column::Jagged { offsets, values },
            Items::Text(bytes, ends) => Column::Strings(Strings::from_bytes(bytes, ends)),
            Items::Lists(lists) => lists.finish(),
        };
        Column::List {
            offsets,
            items: Box::new(items),
        }
    }
}

/// Entries of collections, for the fuzz targets: however they end, what was
/// read is a sound column, and no more than was counted.
#[cfg(feature = "_fuzz")]
pub(super) fn fuzz(data: &[u8]) {
    for class in [
        "vector<string>",
        "vector<vector<short> >",
        "vector<vector<string> >",
    ] {
        let Some(mut lists) = Lists::of(&Codec::Typed(class.to_owned())) else {
            continue;
        };
        // As the bytes are, then with the header ROOT gives them.
        let count = u32::try_from(data.len().saturating_add(2)).unwrap_or(0) | 0x4000_0000;
        let headed = [&count.to_be_bytes(), &[0, 10][..], data].concat();
        let read = [lists.entry(data), lists.entry(&headed)];
        if read.iter().all(core::result::Result::is_ok) {
            let column = lists.finish();
            assert!(column.is_sound() && column.len() == 2, "{column:?}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::error::ErrorKind;

    fn lists(class: &str) -> Option<Lists> {
        Lists::of(&Codec::Typed(class.to_owned()))
    }

    /// An entry of `body`, with its header.
    fn entry(body: &[u8]) -> Vec<u8> {
        let count = u32::try_from(body.len() + 2).expect("small") | 0x4000_0000;
        [&count.to_be_bytes(), &[0, 10][..], body].concat()
    }

    #[test]
    fn collections_of_collections_have_columns() {
        for class in [
            "vector<string>",
            "std::vector<std::vector<float> >",
            "list<set<vector<string> > >",
            "vector<TString>",
        ] {
            assert!(lists(class).is_some(), "{class}");
        }
        // Numbers, pairs, classes, what is no collection, and pointers to
        // collections, which may be null.
        for class in [
            "vector<vector<int>*>",
            "vector<vector<vector<int>*> >",
            "vector<float>",
            "map<int,float>",
            "vector<Hit>",
            "vector<map<int,int> >",
            "string",
            "Hit",
        ] {
            assert!(lists(class).is_none(), "{class}");
        }
        assert!(Lists::of(&Codec::CharStar).is_none());
    }

    #[test]
    fn entries_are_read_as_they_are_streamed() {
        let mut l = lists("vector<vector<short> >").expect("lists");
        let body = [0, 0, 0, 2, 0, 0, 0, 1, 0, 7, 0, 0, 0, 2, 0, 8, 0, 9];
        let taken = l.entry(&entry(&body)).expect("read");
        assert_eq!(taken, 3 * size_of::<usize>() + 6);
        l.entry(&[]).expect("nothing");
        l.entry(&entry(&[0, 0, 0, 0])).expect("empty");
        assert_eq!(
            l.finish(),
            Column::List {
                offsets: vec![0, 2, 2, 2],
                items: Box::new(Column::Jagged {
                    offsets: vec![0, 1, 3],
                    values: Scalars::I16(vec![7, 8, 9]),
                }),
            }
        );
        let mut l = lists("vector<string>").expect("lists");
        let taken = l.entry(&entry(b"\0\0\0\x02\x02ab\0")).expect("read");
        assert_eq!(taken, 3 * size_of::<usize>() + 2);
        assert_eq!(
            l.finish(),
            Column::List {
                offsets: vec![0, 2],
                items: Box::new(Column::Strings(["ab", ""].into())),
            }
        );
    }

    #[test]
    fn what_is_not_streamed_so_is_refused() {
        let body = b"\0\0\0\x01\x01a";
        let good = entry(body);
        let read = |bytes: &[u8]| lists("vector<string>").expect("lists").entry(bytes);
        assert!(read(&good).is_ok());
        let mut member_wise = good.clone();
        member_wise[4] |= 0x40;
        let mut miscounted = good.clone();
        miscounted[3] += 1;
        let mut uncounted = good.clone();
        uncounted[0] = 0;
        for bytes in [
            member_wise,
            miscounted,
            uncounted,
            entry(b"\0\0\0\x01\x01ab"),
        ] {
            assert_eq!(read(&bytes).expect_err("odd").kind(), ErrorKind::Malformed);
        }
        for body in [&b"\0\0\0\x02\x01a"[..], b"\0\0\0\x01\x02a", b"\0\0"] {
            assert!(read(&entry(body)).is_err(), "{body:?}");
        }
    }

    /// The items of a split collection's member, as many as its entry
    /// holds, with no count and no header: what each decodes to adds up.
    #[test]
    fn uncounted_entries_add_up_what_they_take() {
        let mut l = Lists::of(&Codec::Elements {
            item: "TString".to_owned(),
        })
        .expect("lists");
        let taken = l.entry(b"\x01a\x02bc").expect("read");
        // The entry's `usize`, and each string's with its bytes.
        assert_eq!(taken, 3 * size_of::<usize>() + 3);
        assert_eq!(
            l.finish(),
            Column::List {
                offsets: vec![0, 2],
                items: Box::new(Column::Strings(["a", "bc"].into())),
            }
        );
    }
}
