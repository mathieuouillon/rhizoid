//! Decoders of classes whose hand-written streamers write what the file's
//! class descriptions do not say: [`Streamers`], and the [`ObjectReader`]
//! they read with.

use core::fmt;
use core::ops::{Bound, RangeBounds};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use crate::core::buffer::RBuffer;
use crate::core::error::{Error, Result};

use super::decode::CppType;
use super::frame;
use super::value::{DynObject, Value};

/// What reads an object of a class: the bytes its `Streamer` wrote, from
/// their first, to a value.
pub type ReadFn = dyn Fn(&mut ObjectReader<'_>) -> Result<Value> + Send + Sync;

/// Decoders of classes, by name: for classes whose hand-written `Streamer`
/// writes bytes their description in the file does not describe.
///
/// A decoder reads what the class's `Streamer` wrote, from its first byte:
/// its header too, if it writes one. It is used wherever an object of the
/// class is: the object of a key, a member or a base of another, an item of
/// a collection, a branch of a tree, split or not. Decoders given to
/// [`ReadOptions::streamers`](crate::ReadOptions::streamers) come before
/// the built-in ones ([`Streamers::builtin`]), which come before the
/// file's descriptions.
///
/// ```
/// use rhizoid_io::streamer::Streamers;
/// use rhizoid_io::{DynObject, ReadOptions, Value};
///
/// // `Point::Streamer` writes `x` and `y`, without a header.
/// let streamers = Streamers::new().register("Point", |r| {
///     let x = r.read_f32()?;
///     let y = r.read_f32()?;
///     Ok(Value::Object(Box::new(
///         DynObject::new("Point").with("x", x).with("y", y),
///     )))
/// });
/// let options = ReadOptions::new().streamers(streamers);
/// # let _ = options;
/// ```
///
/// A decoder that cannot read an object returns an `Unsupported` error: the
/// object is then kept undecoded, as [`Value::Opaque`], when its byte count
/// says where it ends, and a diagnostic says so.
#[derive(Clone, Default)]
pub struct Streamers {
    by_class: HashMap<String, Vec<Entry>>,
}

#[derive(Clone)]
struct Entry {
    versions: (Bound<i16>, Bound<i16>),
    read: Arc<ReadFn>,
}

impl fmt::Debug for Streamers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut classes: Vec<&str> = self.classes().collect();
        classes.sort_unstable();
        f.debug_struct("Streamers")
            .field("classes", &classes)
            .finish()
    }
}

impl Streamers {
    /// No decoders.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Decodes objects of `class` with `read`, at every version. A decoder
    /// registered later for the same class comes first.
    #[must_use]
    pub fn register(
        self,
        class: impl Into<String>,
        read: impl Fn(&mut ObjectReader<'_>) -> Result<Value> + Send + Sync + 'static,
    ) -> Self {
        self.register_versions(class, .., read)
    }

    /// Decodes objects of `class` at `versions` with `read`; the others as
    /// before. The version is read ahead from the object's header (a byte
    /// count and a version, or a version alone), as the `ReadVersion` that
    /// starts most streamers reads it.
    #[must_use]
    pub fn register_versions(
        mut self,
        class: impl Into<String>,
        versions: impl RangeBounds<i16>,
        read: impl Fn(&mut ObjectReader<'_>) -> Result<Value> + Send + Sync + 'static,
    ) -> Self {
        let entry = Entry {
            versions: (
                versions.start_bound().cloned(),
                versions.end_bound().cloned(),
            ),
            read: Arc::new(read),
        };
        self.by_class
            .entry(class.into())
            .or_default()
            .insert(0, entry);
        self
    }

    /// Adds the decoders of `other`, which come first.
    #[must_use]
    pub fn merge(mut self, other: Self) -> Self {
        for (class, entries) in other.by_class {
            let mine = self.by_class.entry(class).or_default();
            let mut all = entries;
            all.append(mine);
            *mine = all;
        }
        self
    }

    /// Whether a decoder of `class` is registered.
    pub fn contains(&self, class: &str) -> bool {
        self.by_class.contains_key(class)
    }

    /// The classes decoders are registered for.
    pub fn classes(&self) -> impl Iterator<Item = &str> {
        self.by_class.keys().map(String::as_str)
    }

    /// The decoders built in: those of ROOT's classes the file does not
    /// describe as they are written, and of experiments' classes whose
    /// layouts their own readers document. Every file is read with them.
    pub fn builtin() -> &'static Self {
        static SET: OnceLock<Streamers> = OnceLock::new();
        SET.get_or_init(super::known::streamers)
    }

    /// The decoder of an object of `class` at the start of `r`, if one is
    /// registered for its version.
    pub(crate) fn find(&self, class: &str, r: &RBuffer<'_>) -> Option<Arc<ReadFn>> {
        let entries = self.by_class.get(class)?;
        let mut version = None;
        entries
            .iter()
            .find(|e| {
                if e.versions == (Bound::Unbounded, Bound::Unbounded) {
                    return true;
                }
                let v = *version.get_or_insert_with(|| {
                    frame::read_header(&mut r.clone()).map(|h| h.version).ok()
                });
                v.is_some_and(|v| e.versions.contains(&v))
            })
            .map(|e| Arc::clone(&e.read))
    }
}

/// What a decoder reads with: the bytes of one object, and the rest of
/// the decoder, for the objects inside it. Numbers are big-endian, as ROOT
/// writes them.
pub struct ObjectReader<'a> {
    pub(crate) r: RBuffer<'a>,
    pub(crate) d: &'a mut dyn Nested,
    pub(crate) class: &'a str,
}

impl fmt::Debug for ObjectReader<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ObjectReader")
            .field("class", &self.class)
            .field("remaining", &self.r.remaining())
            .finish_non_exhaustive()
    }
}

/// An object's header, as [`ObjectReader::read_header`] read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObjectHeader {
    /// The class version.
    pub version: i16,
    end: Option<usize>,
}

impl ObjectHeader {
    /// Whether it has a byte count: whether the object can be skipped.
    pub fn has_byte_count(&self) -> bool {
        self.end.is_some()
    }
}

/// What a decoder asks of the decoder it runs in.
pub(crate) trait Nested {
    fn object(&mut self, r: &mut RBuffer<'_>, class: &str) -> Result<DynObject>;
    fn pointer(&mut self, r: &mut RBuffer<'_>) -> Result<Value>;
    fn value(&mut self, r: &mut RBuffer<'_>, type_name: &str) -> Result<Value>;
    fn finish(&mut self, r: &mut RBuffer<'_>, end: Option<usize>, class: &str) -> Result<()>;
    fn note(&mut self, r: &RBuffer<'_>, message: String);
}

macro_rules! reads {
    ($($name:ident -> $t:ty;)*) => {$(
        #[doc = concat!("Reads a big-endian `", stringify!($t), "`.")]
        ///
        /// # Errors
        ///
        /// `UnexpectedEof` past the end of the object's bytes.
        pub fn $name(&mut self) -> Result<$t> {
            self.r.$name()
        }
    )*};
}

impl ObjectReader<'_> {
    /// The class being read, as the file names it.
    pub fn class(&self) -> &str {
        self.class
    }

    /// The bytes left in the buffer (of the entry, or of the key).
    pub fn remaining(&self) -> usize {
        self.r.remaining()
    }

    reads! {
        read_u8 -> u8;
        read_i8 -> i8;
        read_u16 -> u16;
        read_i16 -> i16;
        read_u32 -> u32;
        read_i32 -> i32;
        read_u64 -> u64;
        read_i64 -> i64;
        read_f32 -> f32;
        read_f64 -> f64;
    }

    /// Reads a `bool`, one byte.
    ///
    /// # Errors
    ///
    /// `UnexpectedEof` past the end.
    pub fn read_bool(&mut self) -> Result<bool> {
        Ok(self.r.read_u8()? != 0)
    }

    /// The next `n` bytes, as they are.
    ///
    /// # Errors
    ///
    /// `UnexpectedEof` past the end.
    pub fn read_bytes(&mut self, n: usize) -> Result<&[u8]> {
        self.r.take(n)
    }

    /// Skips `n` bytes.
    ///
    /// # Errors
    ///
    /// `UnexpectedEof` past the end.
    pub fn skip(&mut self, n: usize) -> Result<()> {
        self.r.skip(n)
    }

    /// Reads a `TString`: a length (one byte, or 255 then four), then the
    /// bytes.
    ///
    /// # Errors
    ///
    /// `UnexpectedEof` past the end.
    pub fn read_string(&mut self) -> Result<String> {
        self.r.read_string()
    }

    /// Reads a header, as `TBuffer::ReadVersion` does: a byte count and a
    /// version, or a version alone. [`finish`](Self::finish) checks the
    /// byte count once the object is read.
    ///
    /// # Errors
    ///
    /// `Malformed` if the byte count runs past the end.
    pub fn read_header(&mut self) -> Result<ObjectHeader> {
        let h = frame::read_header(&mut self.r)?;
        Ok(ObjectHeader {
            version: h.version,
            end: h.end,
        })
    }

    /// Checks that what was read since `header` ends where its byte count
    /// says, as `TBuffer::CheckByteCount` does: when it does not, an error
    /// with [`Strictness::Strict`](crate::Strictness::Strict), else a
    /// diagnostic, and the reader moves to the end.
    ///
    /// # Errors
    ///
    /// `Strict` on a mismatch, with strict reading.
    pub fn finish(&mut self, header: ObjectHeader) -> Result<()> {
        self.d.finish(&mut self.r, header.end, self.class)
    }

    /// Moves to the end of the object `header` starts, as its byte count
    /// says.
    ///
    /// # Errors
    ///
    /// `Unsupported` if the header has no byte count.
    pub fn skip_to_end(&mut self, header: ObjectHeader) -> Result<()> {
        let end = header.end.ok_or_else(|| {
            Error::unsupported(format!("an object of {} without a byte count", self.class))
        })?;
        self.r.seek(end)
    }

    /// An object of `class` inside this one, streamed by its class's
    /// streamer: as a registered decoder reads it, else as the file
    /// describes it.
    ///
    /// # Errors
    ///
    /// As the object's decoding.
    pub fn read_object(&mut self, class: &str) -> Result<DynObject> {
        self.d.object(&mut self.r, class)
    }

    /// An object behind a pointer (`TBuffer::ReadObjectAny`): a class tag,
    /// then the object; or a reference to one read before; or null.
    ///
    /// # Errors
    ///
    /// As the object's decoding.
    pub fn read_pointer(&mut self) -> Result<Value> {
        self.d.pointer(&mut self.r)
    }

    /// A value of a C++ type by its name: a number (`int`, `double`, …),
    /// a `TString` or `std::string`, an STL collection behind its header,
    /// or an object of a class.
    ///
    /// # Errors
    ///
    /// As the value's decoding.
    pub fn read_value(&mut self, type_name: &str) -> Result<Value> {
        self.d.value(&mut self.r, type_name)
    }

    /// `n` numbers of a basic type by its name (`int`, `float`, …), back to
    /// back, as `ReadFastArray` reads them.
    ///
    /// # Errors
    ///
    /// `InvalidInput` for a type that is not a number; `UnexpectedEof` past
    /// the end.
    pub fn read_array(&mut self, type_name: &str, n: usize) -> Result<Value> {
        let CppType::Scalar(s) = CppType::parse(type_name) else {
            return Err(Error::invalid_input(format!(
                "{type_name} is not a basic type"
            )));
        };
        Ok(Value::Array(super::read_array(&mut self.r, s, n)?))
    }

    /// Notes an irregularity, which [`File::diagnostics`](crate::File::diagnostics)
    /// reports.
    pub fn diagnostic(&mut self, message: impl Into<String>) {
        self.d.note(&self.r, message.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::error::ErrorKind;
    use crate::streamer::{Decoder, OnMismatch, StreamerSet, builtin};

    /// `bytes` behind a byte count.
    fn framed(body: &[u8]) -> Vec<u8> {
        let mut out = (0x4000_0000_u32 | u32::try_from(body.len()).expect("small"))
            .to_be_bytes()
            .to_vec();
        out.extend_from_slice(body);
        out
    }

    fn point(r: &mut ObjectReader<'_>) -> Result<Value> {
        let h = r.read_header()?;
        let o = DynObject::new(r.class())
            .with("x", r.read_f32()?)
            .with("y", r.read_f32()?);
        r.finish(h)?;
        Ok(Value::Object(Box::new(o)))
    }

    fn point_bytes(version: i16, x: f32, y: f32) -> Vec<u8> {
        let mut body = version.to_be_bytes().to_vec();
        body.extend_from_slice(&x.to_be_bytes());
        body.extend_from_slice(&y.to_be_bytes());
        framed(&body)
    }

    #[test]
    fn registered_classes_are_read_by_their_decoders() {
        let none = StreamerSet::default();
        let s = Streamers::new().register("Point", point);
        let bytes = point_bytes(1, 1.5, -2.0);
        let mut d = Decoder::new(&none, builtin(), OnMismatch::Fail).streamers(&s);
        let mut r = RBuffer::new(&bytes, 0);
        let o = d.object(&mut r, "Point").expect("a point");
        assert_eq!(o.f64("x").expect("x"), 1.5);
        assert_eq!(o.f64("y").expect("y"), -2.0);
        assert_eq!(r.remaining(), 0);
        // Without the decoder, nothing describes it.
        let mut d = Decoder::new(&none, builtin(), OnMismatch::Fail);
        assert!(d.object(&mut RBuffer::new(&bytes, 0), "Point").is_err());
    }

    #[test]
    fn items_of_collections_are_read_by_their_decoders() {
        let none = StreamerSet::default();
        let s = Streamers::new().register("Point", point);
        let mut body = 9_i16.to_be_bytes().to_vec();
        body.extend_from_slice(&2_i32.to_be_bytes());
        body.extend(point_bytes(1, 1.0, 2.0));
        body.extend(point_bytes(1, 3.0, 4.0));
        let bytes = framed(&body);
        let mut d = Decoder::new(&none, builtin(), OnMismatch::Fail).streamers(&s);
        let v = d
            .value_of_type(&mut RBuffer::new(&bytes, 0), "vector<Point>", true)
            .expect("points");
        let items = v.as_list().expect("a list");
        assert_eq!(items.len(), 2);
        let second = items[1].as_object().expect("a point");
        assert_eq!(second.f64("y").expect("y"), 4.0);
    }

    #[test]
    fn version_ranges_choose_the_decoder() {
        let none = StreamerSet::default();
        let s = Streamers::new()
            .register("Point", point)
            .register_versions("Point", 2.., |r| {
                let h = r.read_header()?;
                r.skip_to_end(h)?;
                Ok(Value::String("new".into()))
            });
        let mut d = Decoder::new(&none, builtin(), OnMismatch::Fail).streamers(&s);
        let old = d
            .whole(&mut RBuffer::new(&point_bytes(1, 0.0, 0.0), 0), "Point")
            .expect("old");
        assert!(old.as_object().is_some());
        let new = d
            .whole(&mut RBuffer::new(&point_bytes(2, 0.0, 0.0), 0), "Point")
            .expect("new");
        assert_eq!(new.as_str(), Some("new"));
    }

    /// A decoder that cannot read a member leaves it undecoded, by its
    /// byte count, with a diagnostic.
    #[test]
    fn unsupported_objects_are_kept() {
        let s = Streamers::new().register("Point", |_| Err(Error::unsupported("no")));
        let mut holder = DynObject::new("");
        let el = crate::streamer::StreamerElement::new_object("p", "Point", 0, false);
        let bytes = point_bytes(1, 1.0, 2.0);
        let none = StreamerSet::default();
        let mut d = Decoder::new(&none, builtin(), OnMismatch::Fail).streamers(&s);
        let mut r = RBuffer::new(&bytes, 0);
        let v = d.member(&mut r, &el).expect("kept");
        assert!(
            matches!(v, Value::Opaque { ref class, .. } if class == "Point"),
            "{v:?}"
        );
        assert_eq!(r.remaining(), 0);
        assert_eq!(d.into_diagnostics().len(), 1);
        holder.set("p", v);
    }

    #[test]
    fn decoders_of_non_objects_are_refused_where_objects_are() {
        let none = StreamerSet::default();
        let s = Streamers::new().register("Point", |r| Ok(Value::I32(r.read_i32()?)));
        let mut d = Decoder::new(&none, builtin(), OnMismatch::Fail).streamers(&s);
        let e = d
            .object(&mut RBuffer::new(&[0, 0, 0, 1], 0), "Point")
            .expect_err("not an object");
        assert_eq!(e.kind(), ErrorKind::TypeMismatch);
    }

    #[test]
    fn km3net_hits_are_read_as_km3io_reads_them() {
        // dom_id, channel, tdc (little-endian), tot; then a trigger mask.
        let mut bytes = vec![0x30, 0x11, 0x79, 0x74, 0x0a, 0x5e, 0xf6, 0xd4, 0x01, 0x1a];
        bytes.extend(framed(&[0, 1, 0, 0, 0, 0, 0, 0, 0, 0x10]));
        let none = StreamerSet::default();
        let mut d = Decoder::new(&none, builtin(), OnMismatch::Fail);
        let mut r = RBuffer::new(&bytes, 0);
        let hit = d.object(&mut r, "JDAQTriggeredHit").expect("a hit");
        assert_eq!(r.remaining(), 0);
        assert_eq!(hit.get("id").and_then(Value::as_i64), Some(0x3011_7974));
        assert_eq!(hit.get("pmt").and_then(Value::as_i64), Some(10));
        assert_eq!(hit.get("tdc").and_then(Value::as_i64), Some(0x01d4_f65e));
        assert_eq!(hit.get("tot").and_then(Value::as_i64), Some(26));
        assert_eq!(hit.get("trigger_mask").and_then(Value::as_i64), Some(16));
    }

    #[test]
    fn root_classes_without_descriptions_are_read() {
        let none = StreamerSet::default();
        let mut d = Decoder::new(&none, builtin(), OnMismatch::Fail);
        let mut body = 2_i16.to_be_bytes().to_vec();
        body.extend_from_slice(&1234_i64.to_be_bytes());
        let t = d
            .object(&mut RBuffer::new(&framed(&body), 0), "TTime")
            .expect("a TTime");
        assert_eq!(t.get("fMilliSec").and_then(Value::as_i64), Some(1234));
        // A `TQObject` takes no bytes.
        let mut r = RBuffer::new(&[], 0);
        assert_eq!(
            d.object(&mut r, "TQObject").expect("TQObject").class(),
            "TQObject"
        );
        // A version alone, a `TObject`, two points, an option.
        let mut bytes = vec![0, 1, 0, 1, 0, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 2];
        for x in [1.0_f32, 2.0, 3.0, 4.0, 5.0, 6.0] {
            bytes.extend_from_slice(&x.to_be_bytes());
        }
        bytes.extend_from_slice(&[1, b'P']);
        let mut r = RBuffer::new(&bytes, 0);
        let p = d.object(&mut r, "TPointsArray3D").expect("points");
        assert_eq!(r.remaining(), 0);
        let xyz = p.get("fP").and_then(Value::as_array).expect("fP");
        assert_eq!(xyz.to_f64_vec(), [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
        assert_eq!(p.get("fOption").and_then(Value::as_str), Some("P"));
    }
}
