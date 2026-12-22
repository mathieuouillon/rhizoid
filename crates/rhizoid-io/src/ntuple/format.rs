//! The `RNTuple` binary format v1 (ROOT ≥ 6.34): anchor, envelopes, frames,
//! header, footer and page lists (ROOT's `BinaryFormatSpecification`).
//!
//! Everything after the anchor is little-endian. Frames carry their size,
//! and readers skip what follows the fields they know, so newer minor
//! versions read; a different epoch and unknown feature flags are refused.

use crate::core::error::{Error, ErrorKind, Result};

/// A little-endian cursor over envelope bytes.
#[derive(Clone, Debug)]
pub(crate) struct Le<'a> {
    data: &'a [u8],
    pos: usize,
}

#[cold]
fn short(what: &str) -> Error {
    Error::unexpected_eof(format!("RNTuple metadata ends inside {what}"))
}

impl<'a> Le<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub(crate) fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(n).ok_or_else(|| short("a field"))?;
        let s = self
            .data
            .get(self.pos..end)
            .ok_or_else(|| short("a field"))?;
        self.pos = end;
        Ok(s)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        <[u8; N]>::try_from(self.take(N)?).map_err(|_| short("a field"))
    }

    pub(crate) fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.array()?))
    }
    pub(crate) fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.array()?))
    }
    pub(crate) fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.array()?))
    }
    pub(crate) fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.array()?))
    }
    pub(crate) fn i64(&mut self) -> Result<i64> {
        Ok(i64::from_le_bytes(self.array()?))
    }
    pub(crate) fn f64(&mut self) -> Result<f64> {
        Ok(f64::from_le_bytes(self.array()?))
    }

    /// A string: `u32` length, then UTF-8 bytes.
    pub(crate) fn string(&mut self) -> Result<String> {
        let n = usize::try_from(self.u32()?).map_err(|_| short("a string"))?;
        Ok(String::from_utf8_lossy(self.take(n)?).into_owned())
    }

    /// A record frame: `i64` size (≥ 0, including itself), then the
    /// record; whatever `f` leaves unread is skipped.
    pub(crate) fn record<T>(&mut self, f: impl FnOnce(&mut Le<'a>) -> Result<T>) -> Result<T> {
        let start = self.pos;
        let size = self.i64()?;
        let size = usize::try_from(size)
            .map_err(|_| Error::malformed(format!("expected a record frame, found size {size}")))?;
        let end = start
            .checked_add(size)
            .filter(|&e| e <= self.data.len() && size >= 8)
            .ok_or_else(|| short("a record frame"))?;
        let mut inner = Le {
            data: self.data.get(..end).unwrap_or_default(),
            pos: self.pos,
        };
        let v = f(&mut inner)?;
        self.pos = end;
        Ok(v)
    }

    /// A list frame: `i64` size (< 0), `u32` count, then the items; returns
    /// the items and a cursor on what follows them inside the frame.
    pub(crate) fn list_with_tail<T>(
        &mut self,
        mut f: impl FnMut(&mut Le<'a>) -> Result<T>,
    ) -> Result<(Vec<T>, Le<'a>)> {
        let start = self.pos;
        let size = self.i64()?;
        if size >= 0 {
            return Err(Error::malformed(format!(
                "expected a list frame, found size {size}"
            )));
        }
        let size = usize::try_from(size.unsigned_abs()).map_err(|_| short("a list frame"))?;
        let end = start
            .checked_add(size)
            .filter(|&e| e <= self.data.len() && size >= 12)
            .ok_or_else(|| short("a list frame"))?;
        let n = self.u32()?;
        let mut inner = Le {
            data: self.data.get(..end).unwrap_or_default(),
            pos: self.pos,
        };
        // Every item takes at least one byte: bound the allocation.
        let mut items = Vec::with_capacity(usize::try_from(n).unwrap_or(0).min(inner.remaining()));
        for _ in 0..n {
            items.push(f(&mut inner)?);
        }
        self.pos = end;
        Ok((items, inner))
    }

    /// A list frame of items.
    pub(crate) fn list<T>(&mut self, f: impl FnMut(&mut Le<'a>) -> Result<T>) -> Result<Vec<T>> {
        self.list_with_tail(f).map(|(items, _)| items)
    }
}

/// The anchor (`ROOT::RNTuple`, class version 2): where the header and
/// footer are, big-endian, followed by an XXH3-64 checksum.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Anchor {
    pub(crate) version: [u16; 4],
    pub(crate) seek_header: u64,
    pub(crate) nbytes_header: u64,
    pub(crate) len_header: u64,
    pub(crate) seek_footer: u64,
    pub(crate) nbytes_footer: u64,
    pub(crate) len_footer: u64,
    pub(crate) max_key_size: u64,
}

impl Anchor {
    /// Decodes the anchor object (as stored in its key, decompressed).
    pub(crate) fn decode(obj: &[u8]) -> Result<Self> {
        let be16 = |at: usize| {
            obj.get(at..at + 2)
                .and_then(|b| <[u8; 2]>::try_from(b).ok())
                .map(u16::from_be_bytes)
        };
        let be64 = |at: usize| {
            obj.get(at..at + 8)
                .and_then(|b| <[u8; 8]>::try_from(b).ok())
                .map(u64::from_be_bytes)
        };
        let bad = || Error::malformed("RNTuple anchor too short");
        if obj.len() < 78 {
            return Err(bad());
        }
        let class_version = be16(4).ok_or_else(bad)?;
        if class_version < 2 {
            return Err(Error::new(
                ErrorKind::UnsupportedVersion,
                format!("RNTuple anchor class version {class_version}"),
            ));
        }
        // The checksum covers everything after the byte count and version.
        let end = obj.len() - 8;
        let stored = be64(end).ok_or_else(bad)?;
        let computed = xxhash_rust::xxh3::xxh3_64(obj.get(6..end).unwrap_or_default());
        if crate::CHECKSUMS && stored != computed {
            return Err(Error::malformed("RNTuple anchor checksum mismatch"));
        }
        let field = |i: usize| be64(14 + 8 * i).ok_or_else(bad);
        let anchor = Self {
            version: [
                be16(6).ok_or_else(bad)?,
                be16(8).ok_or_else(bad)?,
                be16(10).ok_or_else(bad)?,
                be16(12).ok_or_else(bad)?,
            ],
            seek_header: field(0)?,
            nbytes_header: field(1)?,
            len_header: field(2)?,
            seek_footer: field(3)?,
            nbytes_footer: field(4)?,
            len_footer: field(5)?,
            max_key_size: field(6)?,
        };
        if anchor.version[0] != 1 {
            return Err(Error::new(
                ErrorKind::UnsupportedVersion,
                format!(
                    "RNTuple epoch {} (this version reads epoch 1)",
                    anchor.version[0]
                ),
            ));
        }
        Ok(anchor)
    }
}

/// Envelope types.
pub(crate) const HEADER: u16 = 1;
pub(crate) const FOOTER: u16 = 2;
pub(crate) const PAGE_LIST: u16 = 3;

/// Checks an envelope (type, length, XXH3 checksum) and returns a cursor
/// on its payload, after the 8-byte preamble.
pub(crate) fn envelope(data: &[u8], expected: u16) -> Result<(Le<'_>, u64)> {
    if data.len() < 16 {
        return Err(short("an envelope"));
    }
    let (body, sum) = data.split_at(data.len() - 8);
    let stored = u64::from_le_bytes(<[u8; 8]>::try_from(sum).map_err(|_| short("an envelope"))?);
    let checksum = xxhash_rust::xxh3::xxh3_64(body);
    if crate::CHECKSUMS && stored != checksum {
        return Err(Error::malformed("RNTuple envelope checksum mismatch"));
    }
    let mut le = Le::new(body);
    let preamble = le.u64()?;
    let kind = u16::try_from(preamble & 0xFFFF).unwrap_or(0);
    let len = preamble >> 16;
    if kind != expected {
        return Err(Error::malformed(format!(
            "expected RNTuple envelope type {expected}, found {kind}"
        )));
    }
    if usize::try_from(len).ok() != Some(data.len()) {
        return Err(Error::malformed(format!(
            "RNTuple envelope of {} bytes says {len}",
            data.len()
        )));
    }
    Ok((le, checksum))
}

/// Feature flags this reader knows: 0, nested deferred columns (format
/// 1.1), which a merge sets when a collection's items take another column
/// representation in later clusters.
const KNOWN_FLAGS: u64 = 1;

/// Feature flags: a feature this reader does not know, the specification
/// says to refuse. Each word holds 63 flags; its top bit says another
/// follows. The first word's flags.
fn feature_flags(le: &mut Le<'_>) -> Result<u64> {
    let mut flags = None;
    // Each word ends the list or is followed by another: the list ends
    // with the bytes.
    for words in 0_u64.. {
        let word = le.u64()?;
        let known = if flags.is_none() { KNOWN_FLAGS } else { 0 };
        flags.get_or_insert(word & !(1 << 63));
        let unknown = word & !(1 << 63) & !known;
        if unknown != 0 {
            let first = words
                .saturating_mul(63)
                .saturating_add(u64::from(unknown.trailing_zeros()));
            return Err(Error::unsupported(format!(
                "the RNTuple uses a format feature this version of rhizoid does not read \
                 (feature flag {first}; it reads flag 0, nested deferred columns, and none \
                 other): it was written by a newer ROOT, and a newer rhizoid may read it"
            )));
        }
        if word & (1 << 63) == 0 {
            break;
        }
    }
    Ok(flags.unwrap_or(0))
}

/// How many keys a blob of `nbytes` takes when no key holds more than `max`
/// (`ComputeNumChunks` of ROOT's `RMiniFile`): `None` when it fits in one.
/// The first key holds, at its end, the offsets of the others, one `u64`
/// each; it is `max` bytes, and the others follow it in the blob, each of
/// `max` bytes but the last.
pub(crate) fn chunks(nbytes: u64, max: u64) -> Result<Option<u64>> {
    if max == 0 || nbytes <= max {
        return Ok(None);
    }
    let bad = || {
        Error::malformed(format!(
            "an RNTuple blob of {nbytes} bytes in keys of {max}"
        ))
    };
    let mut n = nbytes.div_ceil(max);
    let tail = nbytes % max;
    let room = if tail > 0 { max - tail } else { 0 };
    let mut offsets = (n - 1).checked_mul(8).ok_or_else(bad)?;
    if offsets > room {
        n += 1;
        offsets = offsets.checked_add(8).ok_or_else(bad)?;
    }
    // The offsets fit in the first key.
    if offsets > max {
        return Err(bad());
    }
    Ok(Some(n))
}

/// Where a blob is: a file offset and a size.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Locator {
    pub(crate) offset: u64,
    pub(crate) nbytes: u64,
    /// Where the locator is in its envelope, and whether its size takes
    /// eight bytes: what moving the data it names needs to rewrite it.
    pub(crate) at: usize,
    pub(crate) wide: bool,
}

impl Locator {
    /// A locator made here, not read from an envelope.
    pub(crate) const fn new(offset: u64, nbytes: u64) -> Self {
        Self {
            offset,
            nbytes,
            at: 0,
            wide: false,
        }
    }

    /// Rewrites the locator in `envelope`, the one it was read from, to
    /// name `nbytes` at `offset`.
    pub(crate) fn rewrite(&self, envelope: &mut [u8], offset: u64, nbytes: u64) -> Result<()> {
        let mut put = |at: usize, bytes: &[u8]| {
            envelope
                .get_mut(at..at + bytes.len())
                .map(|spot| spot.copy_from_slice(bytes))
                .ok_or_else(|| short("a locator"))
        };
        if self.wide {
            put(self.at + 4, &nbytes.to_le_bytes())?;
            put(self.at + 12, &offset.to_le_bytes())
        } else {
            let size = i32::try_from(nbytes)
                .map_err(|_| Error::limit_exceeded("an RNTuple locator of 2 GiB"))?;
            put(self.at, &size.to_le_bytes())?;
            put(self.at + 4, &offset.to_le_bytes())
        }
    }
}

/// Computes an envelope's checksum again, after a change to its body.
pub(crate) fn reseal(envelope: &mut [u8]) -> Result<()> {
    let at = envelope
        .len()
        .checked_sub(8)
        .ok_or_else(|| short("an envelope"))?;
    let (body, sum) = envelope.split_at_mut(at);
    sum.copy_from_slice(&xxhash_rust::xxh3::xxh3_64(body).to_le_bytes());
    Ok(())
}

fn locator(le: &mut Le<'_>) -> Result<Locator> {
    let at = le.pos;
    let size = le.i32()?;
    if let Ok(nbytes) = u64::try_from(size) {
        return Ok(Locator {
            offset: le.u64()?,
            nbytes,
            at,
            wide: false,
        });
    }
    let kind = (size.unsigned_abs() >> 24) & 0x7F;
    if kind == 1 {
        let nbytes = le.u64()?;
        return Ok(Locator {
            offset: le.u64()?,
            nbytes,
            at,
            wide: true,
        });
    }
    Err(Error::unsupported(format!(
        "RNTuple locator type {kind} (object stores, …)"
    )))
}

/// An attribute set a footer links to: an `RNTuple` of its own, whose
/// entries each give the values of its fields to a range of the main one's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AttributeSet {
    /// Its schema version, major and minor (1.0).
    pub(crate) version: (u16, u16),
    /// Its anchor's size, uncompressed, with its checksum.
    pub(crate) anchor_len: u32,
    /// Where its anchor is.
    pub(crate) locator: Locator,
    pub(crate) name: String,
}

/// A link to another envelope: its uncompressed size and where it is.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct EnvLink {
    pub(crate) len: u64,
    pub(crate) locator: Locator,
}

fn env_link(le: &mut Le<'_>) -> Result<EnvLink> {
    Ok(EnvLink {
        len: le.u64()?,
        locator: locator(le)?,
    })
}

/// Field structural roles.
pub(crate) const LEAF: u16 = 0;
pub(crate) const COLLECTION: u16 = 1;
pub(crate) const RECORD: u16 = 2;
pub(crate) const VARIANT: u16 = 3;
pub(crate) const STREAMER: u16 = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FieldRecord {
    pub(crate) parent: u32,
    pub(crate) role: u16,
    pub(crate) name: String,
    pub(crate) type_name: String,
    pub(crate) type_alias: String,
    pub(crate) description: String,
    /// Whether the field is repetitive (flag 0x01), a fixed-size array or
    /// a bitset, and of how many items: more than none, which format 1.1.0.2
    /// forbids, for a field that is.
    pub(crate) repetitive: bool,
    pub(crate) repetition: u64,
    pub(crate) source: Option<u32>,
    /// The type's version, and the class's checksum ROOT stores with it.
    pub(crate) type_version: u32,
    pub(crate) checksum: Option<u32>,
}

impl FieldRecord {
    /// Whether it is an array or a bitset of no item, which format 1.1.0.2
    /// forbids. ROOT before 6.42 and rhizoid 2.0.0 stored one without the
    /// repetitive flag: only its type's name says that it is no scalar and
    /// no wrapper of its sub-field.
    pub(crate) fn has_no_item(&self) -> bool {
        let named = |class: &str| self.role == LEAF && self.type_name.starts_with(class);
        self.repetition == 0 && (self.repetitive || named("std::array<") || named("std::bitset<"))
    }
}

fn field_record(le: &mut Le<'_>) -> Result<FieldRecord> {
    le.u32()?; // field version
    let type_version = le.u32()?;
    let parent = le.u32()?;
    let role = le.u16()?;
    let flags = le.u16()?;
    let (name, type_name, type_alias, description) =
        (le.string()?, le.string()?, le.string()?, le.string()?);
    let repetitive = flags & 0x01 != 0;
    let repetition = if repetitive { le.u64()? } else { 0 };
    let source = if flags & 0x02 != 0 {
        Some(le.u32()?)
    } else {
        None
    };
    let checksum = if flags & 0x04 != 0 {
        Some(le.u32()?) // ROOT streamer checksum
    } else {
        None
    };
    Ok(FieldRecord {
        parent,
        role,
        name,
        type_name,
        type_alias,
        description,
        repetitive,
        repetition,
        source,
        type_version,
        checksum,
    })
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ColumnRecord {
    pub(crate) kind: u16,
    pub(crate) bits: u16,
    pub(crate) field: u32,
    pub(crate) representation: u16,
    pub(crate) first_element: u64,
    pub(crate) range: Option<(f64, f64)>,
}

fn column_record(le: &mut Le<'_>) -> Result<ColumnRecord> {
    let kind = le.u16()?;
    let bits = le.u16()?;
    let field = le.u32()?;
    let flags = le.u16()?;
    let representation = le.u16()?;
    let first_element = if flags & 0x01 != 0 {
        le.i64()?.unsigned_abs()
    } else {
        0
    };
    let range = if flags & 0x02 != 0 {
        Some((le.f64()?, le.f64()?))
    } else {
        None
    };
    Ok(ColumnRecord {
        kind,
        bits,
        field,
        representation,
        first_element,
        range,
    })
}

/// An alias column: a field reading another field's physical column.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct AliasColumn {
    pub(crate) physical: u32,
    pub(crate) field: u32,
}

fn alias_column(le: &mut Le<'_>) -> Result<AliasColumn> {
    Ok(AliasColumn {
        physical: le.u32()?,
        field: le.u32()?,
    })
}

/// The schema: fields, columns and alias columns.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Schema {
    pub(crate) fields: Vec<FieldRecord>,
    pub(crate) columns: Vec<ColumnRecord>,
    pub(crate) aliases: Vec<AliasColumn>,
}

impl Schema {
    fn read(le: &mut Le<'_>) -> Result<Self> {
        let fields = le.list(|l| l.record(field_record))?;
        let columns = le.list(|l| l.record(column_record))?;
        let aliases = le.list(|l| l.record(alias_column))?;
        le.list(|l| l.record(|_| Ok(())))?; // extra type information
        Ok(Self {
            fields,
            columns,
            aliases,
        })
    }

    fn extend(&mut self, other: Self) {
        self.fields.extend(other.fields);
        self.columns.extend(other.columns);
        self.aliases.extend(other.aliases);
    }
}

/// The header envelope.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Header {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) writer: String,
    pub(crate) schema: Schema,
    pub(crate) checksum: u64,
}

impl Header {
    pub(crate) fn decode(data: &[u8]) -> Result<Self> {
        let (mut le, checksum) = envelope(data, HEADER)?;
        feature_flags(&mut le)?;
        let (name, description, writer) = (le.string()?, le.string()?, le.string()?);
        let schema = Schema::read(&mut le)?;
        Ok(Self {
            name,
            description,
            writer,
            schema,
            checksum,
        })
    }
}

/// The schema of a header envelope, as it is stored.
pub(crate) fn schema_bytes(data: &[u8]) -> Result<&[u8]> {
    let (mut le, _) = envelope(data, HEADER)?;
    feature_flags(&mut le)?;
    for _ in 0..3 {
        le.string()?;
    }
    le.take(le.remaining())
}

/// A cluster group: entries and the page list of its clusters.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct ClusterGroup {
    pub(crate) first_entry: u64,
    pub(crate) entries: u64,
    pub(crate) num_clusters: u32,
    pub(crate) page_list: EnvLink,
}

/// The footer envelope.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Footer {
    pub(crate) extension: Schema,
    /// The record of the schema extension, as it is stored.
    pub(crate) extension_record: Vec<u8>,
    pub(crate) groups: Vec<ClusterGroup>,
    /// The attribute sets the footer links to (format 1.0.1).
    pub(crate) attribute_sets: Vec<AttributeSet>,
    /// Why they could not be read, if they could not.
    pub(crate) attribute_error: Option<String>,
    /// Its feature flags, of the first word.
    pub(crate) flags: u64,
}

impl Footer {
    pub(crate) fn decode(data: &[u8], header_checksum: u64) -> Result<Self> {
        let (mut le, _) = envelope(data, FOOTER)?;
        let flags = feature_flags(&mut le)?;
        if le.u64()? != header_checksum && crate::CHECKSUMS {
            return Err(Error::malformed(
                "the RNTuple footer belongs to another header",
            ));
        }
        let start = le.pos;
        let extension = le.record(Schema::read)?;
        let extension_record = data.get(start..le.pos).unwrap_or_default().to_vec();
        let groups = le.list(|l| {
            l.record(|r| {
                let first_entry = r.u64()?;
                // The entry span; its top byte holds flags.
                let entries = r.u64()? & 0x00FF_FFFF_FFFF_FFFF;
                let num_clusters = r.u32()?;
                Ok(ClusterGroup {
                    first_entry,
                    entries,
                    num_clusters,
                    page_list: env_link(r)?,
                })
            })
        })?;
        // Linked attribute sets (format 1.0.1) follow, if any. A list this
        // version cannot read leaves the rest readable.
        let mut attribute_error = None;
        let attribute_sets = if le.remaining() > 0 {
            let sets = le.list(|l| {
                l.record(|r| {
                    let version = (r.u16()?, r.u16()?);
                    let anchor_len = r.u32()?;
                    let locator = locator(r)?;
                    Ok(AttributeSet {
                        version,
                        anchor_len,
                        locator,
                        name: r.string()?,
                    })
                })
            });
            sets.unwrap_or_else(|e| {
                attribute_error = Some(e.to_string());
                Vec::new()
            })
        } else {
            Vec::new()
        };
        Ok(Self {
            extension,
            extension_record,
            groups,
            attribute_sets,
            attribute_error,
            flags,
        })
    }

    pub(crate) fn full_schema(&self, header: &Header) -> Schema {
        let mut s = header.schema.clone();
        s.extend(self.extension.clone());
        s
    }
}

/// One page of a column in a cluster.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Page {
    pub(crate) elements: u64,
    pub(crate) checksum: bool,
    pub(crate) locator: Locator,
}

/// A column's pages in one cluster.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ColumnPages {
    pub(crate) pages: Vec<Page>,
    /// Where `first_element` is in its envelope.
    pub(crate) at: usize,
    /// The global index of the column's first element in this cluster;
    /// `None` when the column is suppressed in this cluster.
    pub(crate) first_element: Option<u64>,
}

/// A cluster: its entries and each column's pages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Cluster {
    /// Where `first_entry` is in its envelope.
    pub(crate) at: usize,
    pub(crate) first_entry: u64,
    pub(crate) entries: u64,
    pub(crate) columns: Vec<ColumnPages>,
}

/// Decodes a page-list envelope into its clusters.
pub(crate) fn page_list(data: &[u8], header_checksum: u64) -> Result<Vec<Cluster>> {
    let (mut le, _) = envelope(data, PAGE_LIST)?;
    if le.u64()? != header_checksum && crate::CHECKSUMS {
        return Err(Error::malformed(
            "an RNTuple page list belongs to another header",
        ));
    }
    let summaries = le.list(|l| {
        l.record(|r| {
            let at = r.pos;
            let first = r.u64()?;
            let raw = r.u64()?;
            if raw >> 56 & 0x01 != 0 {
                return Err(Error::unsupported("sharded RNTuple clusters"));
            }
            let entries = raw & 0x00FF_FFFF_FFFF_FFFF;
            if first.checked_add(entries).is_none() {
                return Err(Error::malformed("an RNTuple cluster past the last entry"));
            }
            Ok((at, first, entries))
        })
    })?;
    let columns_per_cluster = le.list(|l| {
        l.list(|c| {
            let (pages, mut tail) = c.list_with_tail(|p| {
                let n = p.i32()?;
                Ok(Page {
                    elements: u64::from(n.unsigned_abs()),
                    checksum: n < 0,
                    locator: locator(p)?,
                })
            })?;
            let at = tail.pos;
            let offset = tail.i64()?;
            if offset >= 0 {
                tail.u32()?; // compression settings
            }
            Ok(ColumnPages {
                pages,
                at,
                first_element: u64::try_from(offset).ok(),
            })
        })
    })?;
    if summaries.len() != columns_per_cluster.len() {
        return Err(Error::malformed(
            "RNTuple page list: clusters and summaries differ in number",
        ));
    }
    Ok(summaries
        .into_iter()
        .zip(columns_per_cluster)
        .map(|((at, first_entry, entries), columns)| Cluster {
            at,
            first_entry,
            entries,
            columns,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An envelope as the writer seals it: preamble, body, XXH3-64.
    fn seal(kind: u16, body: &[u8]) -> Vec<u8> {
        let len = body.len() as u64 + 16;
        let mut out = (u64::from(kind) | len << 16).to_le_bytes().to_vec();
        out.extend_from_slice(body);
        let checksum = xxhash_rust::xxh3::xxh3_64(&out);
        out.extend_from_slice(&checksum.to_le_bytes());
        out
    }

    fn kind(r: Result<(Le<'_>, u64)>) -> ErrorKind {
        r.map(|_| ()).expect_err("an error").kind()
    }

    #[test]
    fn a_sealed_envelope_opens() {
        let env = seal(FOOTER, &[1, 2, 3, 4, 5, 6, 7, 8]);
        let (mut le, checksum) = envelope(&env, FOOTER).expect("open");
        assert_eq!(
            le.u64().expect("body"),
            u64::from_le_bytes([1, 2, 3, 4, 5, 6, 7, 8])
        );
        let stored = u64::from_le_bytes(env[env.len() - 8..].try_into().expect("8 bytes"));
        assert_eq!(checksum, stored);
    }

    #[test]
    fn a_damaged_envelope_is_refused() {
        let env = seal(HEADER, &[0; 24]);
        // Any flipped bit, in the preamble or the body, breaks the checksum.
        for i in 0..env.len() - 8 {
            let mut bad = env.clone();
            bad[i] ^= 0x10;
            assert!(envelope(&bad, HEADER).is_err(), "byte {i}");
        }
        assert_eq!(
            kind(envelope(&env, FOOTER)),
            ErrorKind::Malformed,
            "wrong type"
        );
        assert_eq!(kind(envelope(&env[..10], HEADER)), ErrorKind::UnexpectedEof);
        // A length that is not the envelope's, checksum recomputed.
        let mut long = env[..env.len() - 8].to_vec();
        long.extend_from_slice(&[0; 8]);
        let checksum = xxhash_rust::xxh3::xxh3_64(&long);
        long.extend_from_slice(&checksum.to_le_bytes());
        assert_eq!(
            kind(envelope(&long, HEADER)),
            ErrorKind::Malformed,
            "length"
        );
    }

    /// The keys of a blob, as ROOT's `ComputeNumChunks` counts them: the
    /// first holds the others' offsets, so a blob that fills its keys
    /// exactly takes one more.
    #[test]
    fn blobs_take_as_many_keys_as_root_gives_them() {
        assert_eq!(chunks(1024, 1024).expect("fits"), None);
        assert_eq!(chunks(5000, 0).expect("no limit"), None);
        assert_eq!(chunks(1025, 1024).expect("two"), Some(2));
        assert_eq!(chunks(2500, 1024).expect("three"), Some(3));
        // 2048 fills two keys: no room for the offset, a third.
        assert_eq!(chunks(2048, 1024).expect("three"), Some(3));
        assert_eq!(chunks(2040, 1024).expect("two"), Some(2));
        assert_eq!(chunks(2041, 1024).expect("three"), Some(3));
        // Of keys of 16 bytes: 32 fills two, so three, of which the first
        // holds two offsets; 40 would need a fourth, and three offsets.
        assert_eq!(chunks(32, 16).expect("three"), Some(3));
        assert!(chunks(40, 16).is_err());
        // More offsets than a key holds, or than a number holds.
        let e = chunks(1 << 40, 16).expect_err("too many");
        assert_eq!(e.kind(), ErrorKind::Malformed);
        assert!(chunks(u64::MAX - 3, 7).is_err());
    }

    #[test]
    fn unknown_feature_flags_are_refused() {
        let mut le = Le::new(&[0, 0, 0, 0, 0, 0, 0, 0]);
        assert!(feature_flags(&mut le).is_ok());
        let unknown = 1_u64 << 5;
        let bytes = unknown.to_le_bytes();
        assert_eq!(
            feature_flags(&mut Le::new(&bytes))
                .expect_err("unknown")
                .kind(),
            ErrorKind::Unsupported
        );
        // Bit 63 continues the list; the next word ends it.
        let mut two = (1_u64 << 63).to_le_bytes().to_vec();
        two.extend_from_slice(&0_u64.to_le_bytes());
        assert!(feature_flags(&mut Le::new(&two)).is_ok());
        // Flag 0, nested deferred columns, is known; flag 1 is not, nor
        // flag 63, bit 0 of the second word.
        assert!(feature_flags(&mut Le::new(&1_u64.to_le_bytes())).is_ok());
        for word in [3_u64, 2] {
            let e = feature_flags(&mut Le::new(&word.to_le_bytes())).expect_err("flag 1");
            assert_eq!(e.kind(), ErrorKind::Unsupported);
        }
        let mut second = ((1_u64 << 63) | 1).to_le_bytes().to_vec();
        second.extend_from_slice(&1_u64.to_le_bytes());
        let e = feature_flags(&mut Le::new(&second)).expect_err("flag 63");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        // The message names the first flag not read.
        let message = |flag: u64| {
            format!(
                "the RNTuple uses a format feature this version of rhizoid does not read \
                 (feature flag {flag}; it reads flag 0, nested deferred columns, and none \
                 other): it was written by a newer ROOT, and a newer rhizoid may read it"
            )
        };
        assert_eq!(e.to_string(), message(63));
        let e = feature_flags(&mut Le::new(&(1_u64 << 5 | 1).to_le_bytes())).expect_err("5");
        assert_eq!(e.to_string(), message(5));
        // A list that does not end is cut short by the bytes.
        let endless = [(1_u64 << 63).to_le_bytes(), (1_u64 << 63).to_le_bytes()].concat();
        let e = feature_flags(&mut Le::new(&endless)).expect_err("no end");
        assert_eq!(e.kind(), ErrorKind::UnexpectedEof);
    }

    #[test]
    fn a_footer_must_belong_to_its_header() {
        let mut body = 0_u64.to_le_bytes().to_vec();
        body.extend_from_slice(&0xABCD_u64.to_le_bytes());
        let footer = seal(FOOTER, &body);
        let err = Footer::decode(&footer, 0x1234).expect_err("another header");
        assert!(err.to_string().contains("another header"), "{err}");
        // With its header's checksum it gets past the link (and then ends).
        let err = Footer::decode(&footer, 0xABCD).expect_err("cut short");
        assert!(!err.to_string().contains("another header"), "{err}");
        let pages = seal(PAGE_LIST, &0xABCD_u64.to_le_bytes());
        assert!(page_list(&pages, 0x1234).is_err());
    }

    /// An envelope of its preamble and checksum alone opens.
    #[test]
    fn an_empty_envelope_opens() {
        let sealed = seal(HEADER, &[]);
        let (le, _) = envelope(&sealed, HEADER).expect("open");
        assert_eq!(le.remaining(), 0);
    }

    /// A list frame needs its size and count (12 bytes), within the data.
    #[test]
    fn list_frames_are_bounded() {
        let frame = |size: i64, n: u32, extra: usize| {
            let mut b = size.to_le_bytes().to_vec();
            b.extend_from_slice(&n.to_le_bytes());
            b.extend(std::iter::repeat_n(7, extra));
            b
        };
        let byte = |l: &mut Le<'_>| l.array::<1>().map(|[b]| b);
        let ok = frame(-14, 2, 2);
        assert_eq!(Le::new(&ok).list(byte).expect("list"), [7, 7]);
        for (bytes, what) in [
            (frame(-8, 0, 8), "too small"),
            (frame(-20, 2, 2), "past the data"),
        ] {
            assert!(Le::new(&bytes).list(byte).is_err(), "{what}");
        }
    }

    /// An anchor of class version 2 or later, which may carry more fields
    /// before its checksum.
    fn anchor(class_version: u16, extra: usize) -> Vec<u8> {
        let mut a = 0x4000_0000_u32.to_be_bytes().to_vec();
        a.extend_from_slice(&class_version.to_be_bytes());
        for v in [1_u16, 0, 0, 0] {
            a.extend_from_slice(&v.to_be_bytes());
        }
        for v in 1..=7_u64 {
            a.extend_from_slice(&(100 * v).to_be_bytes());
        }
        a.extend(std::iter::repeat_n(0, extra));
        let checksum = xxhash_rust::xxh3::xxh3_64(&a[6..]);
        a.extend_from_slice(&checksum.to_be_bytes());
        a
    }

    #[test]
    fn anchors_of_later_versions_decode() {
        for (version, extra) in [(2, 0), (3, 8)] {
            let a = Anchor::decode(&anchor(version, extra)).expect("decode");
            assert_eq!(
                (a.seek_header, a.len_footer, a.max_key_size),
                (100, 600, 700)
            );
        }
        assert_eq!(anchor(2, 0).len(), 78);
        assert_eq!(
            Anchor::decode(&anchor(1, 0)).expect_err("version 1").kind(),
            ErrorKind::UnsupportedVersion
        );
    }

    /// Bit 63 continues the flags; the word without it is the last read.
    /// The flags are those of the first word, without bit 63.
    #[test]
    fn feature_flags_end_at_the_word_without_bit_63() {
        let mut words = ((1_u64 << 63) | 1).to_le_bytes().to_vec();
        words.extend_from_slice(&0_u64.to_le_bytes());
        words.extend_from_slice(&42_u64.to_le_bytes());
        let mut le = Le::new(&words);
        assert_eq!(feature_flags(&mut le).expect("flags"), 1);
        assert_eq!(le.u64().expect("next"), 42);
    }

    /// Locators: a size and an offset, or (type 1, "large") a 64-bit size;
    /// other types are refused.
    #[test]
    fn locators_of_both_known_types_decode() {
        let mut small = 40_i32.to_le_bytes().to_vec();
        small.extend_from_slice(&1000_u64.to_le_bytes());
        assert_eq!(
            locator(&mut Le::new(&small)).expect("small"),
            Locator::new(1000, 40)
        );
        let large = |kind: i32| {
            let mut b = (-((kind << 24) | 16)).to_le_bytes().to_vec();
            b.extend_from_slice(&5_000_000_000_u64.to_le_bytes());
            b.extend_from_slice(&2000_u64.to_le_bytes());
            b
        };
        assert_eq!(
            locator(&mut Le::new(&large(1))).expect("large"),
            Locator {
                wide: true,
                ..Locator::new(2000, 5_000_000_000)
            }
        );
        assert_eq!(
            locator(&mut Le::new(&large(2))).expect_err("type 2").kind(),
            ErrorKind::Unsupported
        );
    }

    /// A locator read from an envelope is rewritten where it was, in the
    /// form it had, and reads back as what was written.
    #[test]
    fn locators_are_rewritten_in_place() {
        let mut bytes = vec![0xAA; 3];
        bytes.extend_from_slice(&40_i32.to_le_bytes());
        bytes.extend_from_slice(&1000_u64.to_le_bytes());
        let wide_at = bytes.len();
        bytes.extend_from_slice(&(-((1_i32 << 24) | 16)).to_le_bytes());
        bytes.extend_from_slice(&5_000_000_000_u64.to_le_bytes());
        bytes.extend_from_slice(&2000_u64.to_le_bytes());
        bytes.push(0xBB);
        let read = |bytes: &[u8]| {
            let mut le = Le::new(bytes);
            le.take(3).expect("padding");
            let small = locator(&mut le).expect("small");
            (small, locator(&mut le).expect("wide"))
        };
        let (small, wide) = read(&bytes);
        assert_eq!((small.at, wide.at), (3, wide_at));

        small.rewrite(&mut bytes, 77, 41).expect("small");
        wide.rewrite(&mut bytes, 88, 6_000_000_000).expect("wide");
        let (small, wide) = read(&bytes);
        assert_eq!((small.offset, small.nbytes), (77, 41));
        assert_eq!((wide.offset, wide.nbytes), (88, 6_000_000_000));
        assert_eq!((bytes[0], bytes[bytes.len() - 1]), (0xAA, 0xBB));

        // A size that needs the wide form does not fit the narrow one.
        assert_eq!(
            small
                .rewrite(&mut bytes, 0, 6_000_000_000)
                .expect_err("too large")
                .kind(),
            ErrorKind::LimitExceeded
        );
        assert!(wide.rewrite(&mut bytes[..10], 0, 0).is_err());
    }

    /// A changed envelope opens again once its checksum is recomputed.
    #[test]
    fn a_resealed_envelope_opens() {
        let mut data = seal(PAGE_LIST, &7_u64.to_le_bytes());
        data[8] = 9;
        assert!(envelope(&data, PAGE_LIST).is_err());
        reseal(&mut data).expect("reseal");
        let (mut le, _) = envelope(&data, PAGE_LIST).expect("opens");
        assert_eq!(le.u64().expect("body"), 9);
        assert!(reseal(&mut [0; 4]).is_err());
    }

    /// A footer's cluster group: its entry span without the flags byte.
    #[test]
    fn cluster_groups_drop_their_flags() {
        let mut body = 0_u64.to_le_bytes().to_vec(); // feature flags
        body.extend_from_slice(&0xABCD_u64.to_le_bytes());
        // The schema extension: four empty lists.
        body.extend_from_slice(&56_i64.to_le_bytes());
        for _ in 0..4 {
            body.extend_from_slice(&(-12_i64).to_le_bytes());
            body.extend_from_slice(&0_u32.to_le_bytes());
        }
        body.extend_from_slice(&(-60_i64).to_le_bytes());
        body.extend_from_slice(&1_u32.to_le_bytes());
        body.extend_from_slice(&48_i64.to_le_bytes());
        body.extend_from_slice(&10_u64.to_le_bytes());
        body.extend_from_slice(&(0x0100_0000_0000_0000_u64 | 0x19).to_le_bytes());
        body.extend_from_slice(&3_u32.to_le_bytes());
        body.extend_from_slice(&64_u64.to_le_bytes()); // page list length
        body.extend_from_slice(&40_i32.to_le_bytes());
        body.extend_from_slice(&1000_u64.to_le_bytes());
        let footer = Footer::decode(&seal(FOOTER, &body), 0xABCD).expect("footer");
        let [g] = footer.groups[..] else {
            unreachable!("{:?}", footer.groups)
        };
        assert_eq!((g.first_entry, g.entries, g.num_clusters), (10, 25, 3));
        assert_eq!(g.page_list.len, 64);
    }

    /// Pages: a negative element count means a checksum follows.
    #[test]
    fn pages_are_checksummed_when_their_count_is_negative() {
        let mut body = 0xABCD_u64.to_le_bytes().to_vec();
        body.extend_from_slice(&(-(12_i64 + 24)).to_le_bytes());
        body.extend_from_slice(&1_u32.to_le_bytes());
        body.extend_from_slice(&24_i64.to_le_bytes());
        body.extend_from_slice(&0_u64.to_le_bytes());
        body.extend_from_slice(&3_u64.to_le_bytes());
        // One cluster of one column of two pages, then its tail.
        body.extend_from_slice(&(-80_i64).to_le_bytes());
        body.extend_from_slice(&1_u32.to_le_bytes());
        body.extend_from_slice(&(-68_i64).to_le_bytes());
        body.extend_from_slice(&1_u32.to_le_bytes());
        body.extend_from_slice(&(-56_i64).to_le_bytes());
        body.extend_from_slice(&2_u32.to_le_bytes());
        for n in [0_i32, -3] {
            body.extend_from_slice(&n.to_le_bytes());
            body.extend_from_slice(&8_i32.to_le_bytes());
            body.extend_from_slice(&500_u64.to_le_bytes());
        }
        body.extend_from_slice(&0_i64.to_le_bytes());
        body.extend_from_slice(&505_u32.to_le_bytes());
        let clusters = page_list(&seal(PAGE_LIST, &body), 0xABCD).expect("pages");
        let pages = &clusters[0].columns[0].pages;
        let flags: Vec<_> = pages.iter().map(|p| (p.elements, p.checksum)).collect();
        assert_eq!(flags, [(0, false), (3, true)]);
    }

    /// A cluster whose entries run past `u64` is refused.
    #[test]
    fn clusters_past_the_last_entry_are_refused() {
        let mut body = 0xABCD_u64.to_le_bytes().to_vec();
        body.extend_from_slice(&(-(12_i64 + 24)).to_le_bytes());
        body.extend_from_slice(&1_u32.to_le_bytes());
        body.extend_from_slice(&24_i64.to_le_bytes());
        body.extend_from_slice(&u64::MAX.to_le_bytes());
        body.extend_from_slice(&1_u64.to_le_bytes());
        let e = page_list(&seal(PAGE_LIST, &body), 0xABCD).expect_err("past the end");
        assert_eq!(e.kind(), ErrorKind::Malformed, "{e}");
    }

    /// A cluster summary flagged as sharded is refused.
    #[test]
    fn sharded_clusters_are_refused() {
        let mut body = 0xABCD_u64.to_le_bytes().to_vec();
        body.extend_from_slice(&(-(12_i64 + 24)).to_le_bytes());
        body.extend_from_slice(&1_u32.to_le_bytes());
        body.extend_from_slice(&24_i64.to_le_bytes());
        body.extend_from_slice(&0_u64.to_le_bytes());
        body.extend_from_slice(&(1_u64 << 56 | 0xA).to_le_bytes());
        let e = page_list(&seal(PAGE_LIST, &body), 0xABCD).expect_err("sharded");
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    }

    /// A record frame smaller than its own size field, or larger than the
    /// bytes left, is refused, whatever the record reads; one that fits is
    /// read, and the cursor lands at its end.
    #[test]
    fn record_frames_must_fit_their_size() {
        for size in [0_i64, 4, 7, 17, 100] {
            let mut data = size.to_le_bytes().to_vec();
            data.extend_from_slice(&[0; 8]);
            let mut le = Le::new(&data);
            let e = le.record(|_| Ok(())).expect_err("refused");
            assert_eq!(e.kind(), ErrorKind::UnexpectedEof, "size {size}");
        }
        for size in [8_i64, 16] {
            let mut data = size.to_le_bytes().to_vec();
            data.extend_from_slice(&[0; 8]);
            let mut le = Le::new(&data);
            le.record(|_| Ok(())).expect("fits");
            assert_eq!(le.remaining(), 16 - usize::try_from(size).expect("small"));
        }
    }
}
