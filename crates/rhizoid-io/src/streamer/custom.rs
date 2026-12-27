//! Decoders of classes whose hand-written streamers write what the file's
//! class descriptions do not say: [`Decoders`], and the [`ObjectReader`]
//! they read with.

use core::any::Any;
use core::fmt;
use core::ops::{Bound, RangeBounds};
use std::collections::HashMap;
use std::panic::{RefUnwindSafe, UnwindSafe};
use std::sync::{Arc, OnceLock};

use crate::core::buffer::RBuffer;
use crate::core::error::{Error, Result};

use super::decode::CppType;
use super::frame;
use super::value::{DynObject, Value};

/// What reads an object of a class: the bytes its `Streamer` wrote, from
/// their first, to a value.
pub(crate) type ReadFn =
    dyn Fn(&mut ObjectReader<'_>) -> Result<Value> + Send + Sync + RefUnwindSafe + UnwindSafe;

/// Decoders of classes, by name: for classes whose hand-written `Streamer`
/// writes bytes their description in the file does not describe.
///
/// A decoder reads what the class's `Streamer` wrote, from its first byte:
/// its header too, if it writes one. It reads objects of the class wherever
/// their streamer wrote them: the object of a key, a member or a base of
/// another, an item of a collection, an object behind a pointer, a branch
/// of a tree that holds the class whole, a streamer field of an `RNTuple`.
/// (Branches that hold an object's members one by one, split or not, are
/// read as the file describes the class: so ROOT wrote them.) Decoders
/// given to [`ReadOptions::decoders`](crate::ReadOptions::decoders) come
/// before the built-in ones ([`Decoders::builtin`]), which come before the
/// file's descriptions.
///
/// ```
/// use rhizoid_io::streamer::Decoders;
/// use rhizoid_io::{DynObject, ReadOptions, Value};
///
/// // `Point::Streamer` writes `x` and `y`, without a header.
/// let decoders = Decoders::new().register("Point", |r| {
///     let x = r.read_f32()?;
///     let y = r.read_f32()?;
///     Ok(Value::Object(Box::new(
///         DynObject::new("Point").with("x", x).with("y", y),
///     )))
/// });
/// let options = ReadOptions::new().decoders(decoders);
/// # let _ = options;
/// ```
///
/// A decoder declines an object by returning an `Unsupported` error
/// (`Error::new(ErrorKind::Unsupported, …)`) before reading any of its
/// bytes: the next decoder of the class reads it, else the file's
/// description where there is one (a member of a streamer of its own is
/// then kept as [`Value::Opaque`]). After reading, the error keeps the
/// object as `Opaque`, with a diagnostic, where its end is known: a member
/// or an item with a byte count, an object behind a pointer, a member of a
/// streamer of its own (kStreamer). In a base, a tree branch or an
/// `RNTuple` field it fails the read, as any other error does; the object
/// of a key is treated as any key whose class cannot be decoded. Where an
/// object is expected (a base, an `RNTuple` field,
/// [`read_object`](ObjectReader::read_object)), a decoder must return
/// [`Value::Object`].
///
/// An object a decoder read cannot be written, nor one holding it: writing
/// one is an `Unsupported` error; its key is copied whole with
/// [`DirWriter::copy_from`](crate::DirWriter::copy_from),
/// [`compact`](crate::compact) or [`merge`](crate::merge). An object built
/// anew of a class a built-in decoder reads cannot be written either; one
/// of a class registered here is written as the file describes the class,
/// which is not what its own streamer reads. An `Arc<Decoders>` can be
/// shared by several options.
///
/// A decoder may run on another thread than the read's: with
/// [`ReadOptions::deep_threads`](crate::ReadOptions::deep_threads), objects
/// nested deep go on on a thread of their own. It should keep no state in
/// thread-locals.
#[derive(Clone, Default)]
pub struct Decoders {
    by_class: HashMap<String, Vec<Entry>>,
    /// Decoders of the classes whose names start so (`St_`, STAR's
    /// tables), which the file does not describe, and no decoder of their
    /// own name reads: registered only by the built-in decoders
    /// (`known.rs`); the first that matches reads.
    by_prefix: Vec<(String, Vec<Entry>)>,
}

#[derive(Clone)]
pub(crate) struct Entry {
    versions: (Bound<i16>, Bound<i16>),
    pub(crate) read: Arc<ReadFn>,
}

impl Entry {
    /// Whether it reads every version: the version need not be read ahead.
    pub(crate) fn any_version(&self) -> bool {
        self.versions == (Bound::Unbounded, Bound::Unbounded)
    }

    pub(crate) fn reads(&self, version: i16) -> bool {
        self.versions.contains(&version)
    }
}

impl fmt::Debug for Decoders {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut classes: Vec<&str> = self.by_class.keys().map(String::as_str).collect();
        classes.sort_unstable();
        let prefixes: Vec<String> = self
            .by_prefix
            .iter()
            .map(|(p, _)| format!("{p}*"))
            .collect();
        let mut d = f.debug_struct("Decoders");
        d.field("classes", &classes);
        if !prefixes.is_empty() {
            d.field("prefixes", &prefixes);
        }
        d.finish()
    }
}

impl Decoders {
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
        read: impl Fn(&mut ObjectReader<'_>) -> Result<Value>
        + Send
        + Sync
        + RefUnwindSafe
        + UnwindSafe
        + 'static,
    ) -> Self {
        self.register_versions(class, .., read)
    }

    /// Decodes objects of `class` at `versions` with `read`; the others as
    /// before. The version is read ahead from the object's header (a byte
    /// count and a version, or a version alone), as the `ReadVersion` that
    /// starts most streamers reads it: a class whose streamer writes no
    /// version first (as `KM3NeT`'s DAQ classes) is registered with
    /// [`register`](Self::register).
    #[must_use]
    pub fn register_versions(
        mut self,
        class: impl Into<String>,
        versions: impl RangeBounds<i16>,
        read: impl Fn(&mut ObjectReader<'_>) -> Result<Value>
        + Send
        + Sync
        + RefUnwindSafe
        + UnwindSafe
        + 'static,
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

    /// Decodes the objects of the classes whose names start with
    /// `prefix`, at `versions`, with `read`: those the file does not
    /// describe and no decoder of their own name reads. A prefix
    /// registered first comes first.
    #[must_use]
    pub(super) fn register_prefix_versions(
        mut self,
        prefix: &str,
        versions: impl RangeBounds<i16>,
        read: impl Fn(&mut ObjectReader<'_>) -> Result<Value>
        + Send
        + Sync
        + RefUnwindSafe
        + UnwindSafe
        + 'static,
    ) -> Self {
        let entry = Entry {
            versions: (
                versions.start_bound().cloned(),
                versions.end_bound().cloned(),
            ),
            read: Arc::new(read),
        };
        self.by_prefix.push((prefix.to_owned(), vec![entry]));
        self
    }

    /// Adds the decoders of `other`, which come first.
    #[must_use]
    pub fn merge(mut self, other: Self) -> Self {
        for (class, mut entries) in other.by_class {
            let mine = self.by_class.entry(class).or_default();
            entries.append(mine);
            *mine = entries;
        }
        let mut prefixes = other.by_prefix;
        prefixes.append(&mut self.by_prefix);
        self.by_prefix = prefixes;
        self
    }

    /// Whether a decoder is registered under the name `class`, at some
    /// version. The built-in decoders also read the `St_<struct>` classes
    /// a file does not describe, by their prefix (see
    /// [`builtin`](Self::builtin)): `contains` does not count those.
    pub fn contains(&self, class: &str) -> bool {
        self.by_class.contains_key(class)
    }

    /// The classes decoders are registered for, by name: not the
    /// `St_<struct>` classes the built-in decoders read by their prefix.
    pub fn classes(&self) -> impl Iterator<Item = &str> {
        self.by_class.keys().map(String::as_str)
    }

    /// The decoders built in: those of ROOT's classes the file does not
    /// describe as they are written, and of experiments' classes whose
    /// layouts their own sources or readers document; and of STAR's tables,
    /// ROOT 5's `TTable`s, by their names (`St_<struct>`) where the file does
    /// not describe them. Every file is read with them.
    pub fn builtin() -> &'static Self {
        static SET: OnceLock<Decoders> = OnceLock::new();
        SET.get_or_init(super::known::decoders)
    }

    /// The decoders of `class`, the first first: of its name, else, if
    /// the file does not describe it (`described`), of the first prefix
    /// its name starts with.
    pub(crate) fn entries(&self, class: &str, described: bool) -> &[Entry] {
        if let Some(entries) = self.by_class.get(class) {
            return entries;
        }
        if described {
            return &[];
        }
        self.by_prefix
            .iter()
            .find(|(prefix, _)| class.starts_with(prefix.as_str()))
            .map_or(&[], |(_, entries)| entries.as_slice())
    }
}

/// What a decoder reads with: the bytes of one object, and the rest of
/// the decoder, for the objects inside it. Numbers are big-endian, as ROOT
/// writes them. When the object's end is known (by the byte count of its
/// member or of the pointer to it), the reader ends there.
pub struct ObjectReader<'a> {
    pub(crate) r: RBuffer<'a>,
    pub(crate) d: &'a mut dyn Nested,
    pub(crate) class: &'a str,
    /// Where the object starts.
    pub(crate) start: usize,
    /// The end, by its byte count, of the header the object starts with.
    pub(crate) first: Option<usize>,
    /// Whether the decoder checked that header's byte count.
    pub(crate) closed: bool,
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
    at: usize,
}

impl ObjectHeader {
    /// Whether it has a byte count: whether the object can be skipped.
    pub fn has_byte_count(&self) -> bool {
        self.end.is_some()
    }
}

/// What a decoder asks of the decoder it runs in.
///
/// `Send`, as a decoder may go on on a thread of its own.
pub(crate) trait Nested: Send {
    fn object(&mut self, r: &mut RBuffer<'_>, class: &str) -> Result<DynObject>;
    fn whole(&mut self, r: &mut RBuffer<'_>, class: &str) -> Result<Value>;
    fn pointer(&mut self, r: &mut RBuffer<'_>) -> Result<Value>;
    fn value(&mut self, r: &mut RBuffer<'_>, type_name: &str) -> Result<Value>;
    fn finish(&mut self, r: &mut RBuffer<'_>, end: Option<usize>, class: &str) -> Result<()>;
    fn note(&mut self, r: &RBuffer<'_>, message: String);
    fn pid_offset(&self) -> u16;
    fn process(&mut self, r: &mut RBuffer<'_>) -> Result<u16>;
    fn spend(&mut self, r: &RBuffer<'_>, bytes: usize) -> Result<()>;
    fn keep(&mut self, id: u32, what: Arc<dyn Any + Send + Sync>);
    fn kept(&self, id: u32) -> Option<Arc<dyn Any + Send + Sync>>;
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

    /// The bytes left: of the object when its end is known, else of the
    /// entry or the key.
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
    /// byte count once the object is read; that of a header the object
    /// starts with is checked anyway when the decoder returns.
    ///
    /// # Errors
    ///
    /// `Malformed` if the byte count runs past the end.
    pub fn read_header(&mut self) -> Result<ObjectHeader> {
        let at = self.r.position();
        let h = frame::read_header(&mut self.r)?;
        if at == self.start {
            self.first = h.end;
        }
        Ok(ObjectHeader {
            version: h.version,
            end: h.end,
            at,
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
        self.close(header);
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
        self.close(header);
        self.r.seek(end)
    }

    fn close(&mut self, header: ObjectHeader) {
        if header.at == self.start {
            self.closed = true;
        }
    }

    /// An object of `class` inside this one, streamed by its class's
    /// streamer: as a registered decoder reads it, else as the file
    /// describes it.
    ///
    /// # Errors
    ///
    /// As the object's decoding; `TypeMismatch` if a decoder of `class`
    /// reads something else than an object.
    pub fn read_object(&mut self, class: &str) -> Result<DynObject> {
        self.d.object(&mut self.r, class)
    }

    /// [`read_object`](Self::read_object), as a value: what a decoder of
    /// `class` reads, which may be any value.
    ///
    /// # Errors
    ///
    /// As the object's decoding.
    pub fn read_whole(&mut self, class: &str) -> Result<Value> {
        self.d.whole(&mut self.r, class)
    }

    /// An object behind a pointer (`TBuffer::ReadObjectAny`): a class tag,
    /// then the object; or, of an object read before in the same key (or
    /// one that contains it), a [`Value::Ref`] to its id; or null.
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

    /// The `fPidOffset` of the key the object is read from
    /// (`TBuffer::GetPidOffset`), 0 where there is none. A streamer that
    /// reads a process-ID index adds it, as `TRef::Streamer` does.
    pub fn pid_offset(&self) -> u16 {
        self.d.pid_offset()
    }

    /// Reads the index of a process ID, offset by the key's.
    pub(super) fn read_process(&mut self) -> Result<u16> {
        self.d.process(&mut self.r)
    }

    /// Notes an irregularity, which [`File::diagnostics`](crate::File::diagnostics)
    /// reports.
    pub fn diagnostic(&mut self, message: impl Into<String>) {
        self.d.note(&self.r, message.into());
    }

    /// Counts `bytes` of values about to be made against the read's
    /// budget, before they are: many small objects from few bytes.
    ///
    /// # Errors
    ///
    /// `LimitExceeded` past the budget.
    pub(crate) fn spend(&mut self, bytes: usize) -> Result<()> {
        self.d.spend(&self.r, bytes)
    }

    /// Keeps `what` a decoder learned from the object of id `id` (read
    /// behind a pointer), for objects read after it in the same key (or
    /// tree entry) that refer to it: STAR's tables share the descriptor of
    /// their rows so.
    pub(crate) fn keep(&mut self, id: u32, what: Arc<dyn Any + Send + Sync>) {
        self.d.keep(id, what);
    }

    /// What was kept of the object of id `id`, if anything.
    pub(crate) fn kept(&self, id: u32) -> Option<Arc<dyn Any + Send + Sync>> {
        self.d.kept(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::error::{Context, ErrorKind};
    use crate::streamer::{
        Decoder, OnMismatch, Scalars, StreamerElement, StreamerInfo, StreamerSet, builtin,
    };

    /// `body` behind a byte count.
    fn counted(body: &[u8]) -> Vec<u8> {
        let mut out = (0x4000_0000_u32 | u32::try_from(body.len()).expect("small"))
            .to_be_bytes()
            .to_vec();
        out.extend_from_slice(body);
        out
    }

    /// `body` behind a byte count and `version`.
    fn framed(version: i16, body: &[u8]) -> Vec<u8> {
        let mut all = version.to_be_bytes().to_vec();
        all.extend_from_slice(body);
        counted(&all)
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
        let mut body = x.to_be_bytes().to_vec();
        body.extend_from_slice(&y.to_be_bytes());
        framed(version, &body)
    }

    fn none() -> StreamerSet {
        StreamerSet::default()
    }

    /// Reads `bytes` as an object of `class` with `decoders`; and how many
    /// bytes are left, and the diagnostics.
    fn read(
        decoders: &Decoders,
        set: &StreamerSet,
        on_mismatch: OnMismatch,
        bytes: &[u8],
        class: &str,
    ) -> (Result<Value>, usize, usize) {
        let mut d = Decoder::new(set, builtin(), on_mismatch).decoders(decoders);
        let mut r = RBuffer::new(bytes, 0);
        let v = d.whole(&mut r, class);
        (v, r.remaining(), d.into_diagnostics().len())
    }

    #[test]
    fn registered_classes_are_read_by_their_decoders() {
        let s = Decoders::new().register("Point", point);
        let (v, left, _) = read(
            &s,
            &none(),
            OnMismatch::Fail,
            &point_bytes(1, 1.5, -2.0),
            "Point",
        );
        let v = v.expect("a point");
        let o = v.as_object().expect("an object");
        assert_eq!(
            (o.f64("x").expect("x"), o.f64("y").expect("y")),
            (1.5, -2.0)
        );
        assert_eq!(left, 0);
        // Without the decoder, nothing describes it.
        let (v, ..) = read(
            &Decoders::new(),
            &none(),
            OnMismatch::Fail,
            &point_bytes(1, 0.0, 0.0),
            "Point",
        );
        assert!(v.is_err());
    }

    #[test]
    fn items_of_collections_are_read_by_their_decoders() {
        let s = Decoders::new().register("Point", point);
        let mut body = 2_i32.to_be_bytes().to_vec();
        body.extend(point_bytes(1, 1.0, 2.0));
        body.extend(point_bytes(1, 3.0, 4.0));
        let bytes = framed(9, &body);
        let set = none();
        let mut d = Decoder::new(&set, builtin(), OnMismatch::Fail).decoders(&s);
        let mut r = RBuffer::new(&bytes, 0);
        let v = d
            .value_of_type(&mut r, "vector<Point>", true)
            .expect("points");
        let items = v.as_list().expect("a list");
        assert_eq!(items.len(), 2);
        assert_eq!(
            items[1].as_object().expect("a point").f64("y").expect("y"),
            4.0
        );
        assert_eq!(r.remaining(), 0);
    }

    /// Which versions a range takes, read ahead from the header.
    #[test]
    fn version_ranges_choose_the_decoder() {
        fn tag(r: &mut ObjectReader<'_>, what: &str) -> Result<Value> {
            let h = r.read_header()?;
            r.skip_to_end(h)?;
            Ok(Value::String(what.into()))
        }
        let s = Decoders::new()
            .register_versions("Point", ..=2, |r| tag(r, "to 2"))
            .register_versions("Point", ..2, |r| tag(r, "below 2"))
            .register_versions("Point", 7..7, |r| tag(r, "none"));
        let got = |version| {
            let (v, left, _) = read(
                &s,
                &none(),
                OnMismatch::Fail,
                &point_bytes(version, 0.0, 0.0),
                "Point",
            );
            assert_eq!(left == 0, v.is_ok(), "{version}");
            v.ok().and_then(|v| v.as_str().map(str::to_owned))
        };
        assert_eq!(got(1).as_deref(), Some("below 2"));
        assert_eq!(got(2).as_deref(), Some("to 2"));
        // Of no decoder's version, and not described.
        assert_eq!(got(3), None);
        assert_eq!(got(7), None);
    }

    /// The decoders of `other` come first; one that declines (an
    /// `Unsupported` error before reading a byte) leaves the object to the
    /// next.
    #[test]
    fn merged_decoders_come_first_and_may_decline() {
        let first = Decoders::new().register("Point", |_| Ok(Value::I32(1)));
        let second = Decoders::new().register("Point", |_| Ok(Value::I32(2)));
        let merged = first.clone().merge(second);
        assert!(merged.contains("Point") && !merged.contains("Line"));
        assert_eq!(merged.classes().collect::<Vec<_>>(), ["Point"]);
        let (v, ..) = read(&merged, &none(), OnMismatch::Fail, &[], "Point");
        assert_eq!(v.expect("read"), Value::I32(2));
        let declining = first.register("Point", |_| Err(Error::unsupported("declined")));
        let (v, ..) = read(&declining, &none(), OnMismatch::Fail, &[], "Point");
        assert_eq!(v.expect("read"), Value::I32(1));
    }

    /// What a decoder leaves of an object whose header it read is checked
    /// when it returns: a diagnostic, the rest skipped; an error when
    /// strict.
    #[test]
    fn short_reads_are_caught() {
        let s = Decoders::new().register("Point", |r| {
            let h = r.read_header()?;
            let _ = h.has_byte_count();
            Ok(Value::F32(r.read_f32()?))
        });
        let bytes = point_bytes(1, 1.0, 2.0);
        let (v, left, diagnostics) = read(&s, &none(), OnMismatch::Reposition, &bytes, "Point");
        assert_eq!(
            (v.expect("read"), left, diagnostics),
            (Value::F32(1.0), 0, 1)
        );
        let (v, ..) = read(&s, &none(), OnMismatch::Fail, &bytes, "Point");
        assert_eq!(v.expect_err("strict").kind(), ErrorKind::Strict);
    }

    #[test]
    fn reading_past_the_end_is_an_error_of_the_class() {
        let s = Decoders::new().register("Point", |r| {
            r.skip(4)?;
            Ok(Value::Bool(r.read_bool()?))
        });
        let (v, ..) = read(&s, &none(), OnMismatch::Fail, &[0, 0, 0], "Point");
        let e = v.expect_err("past the end");
        assert_eq!(e.kind(), ErrorKind::UnexpectedEof);
        assert!(
            e.context()
                .any(|c| matches!(c, Context::Class(c) if c == "Point"))
        );
    }

    /// A member of a streamer of its own (kStreamer): the decoder reads
    /// within the member's byte count; what it leaves is skipped; one that
    /// cannot read it leaves it kept.
    #[test]
    fn members_of_a_streamer_of_their_own() {
        let el = StreamerElement::new_streamed("p", "Point");
        let member = |s: &Decoders, body: &[u8], on_mismatch| {
            let bytes = framed(1, body);
            let set = none();
            let mut d = Decoder::new(&set, builtin(), on_mismatch).decoders(s);
            let mut r = RBuffer::new(&bytes, 0);
            let v = d.member(&mut r, &el);
            (v, r.remaining(), d.into_diagnostics().len())
        };
        let short = Decoders::new().register("Point", |r| {
            assert_eq!(r.remaining(), 8, "the member's bytes only");
            Ok(Value::F32(r.read_f32()?))
        });
        let mut body = 1.0_f32.to_be_bytes().to_vec();
        body.extend_from_slice(&2.0_f32.to_be_bytes());
        let (v, left, diagnostics) = member(&short, &body, OnMismatch::Reposition);
        assert_eq!(
            (v.expect("read"), left, diagnostics),
            (Value::F32(1.0), 0, 1)
        );
        let failing = Decoders::new().register("Point", |r| {
            r.skip(2)?;
            Err(Error::unsupported("no"))
        });
        let (v, left, diagnostics) = member(&failing, &body, OnMismatch::Fail);
        assert!(matches!(v.expect("kept"), Value::Opaque { .. }));
        assert_eq!((left, diagnostics), (0, 2));
    }

    /// A decoder that cannot read a member leaves it undecoded, by its
    /// byte count, with a diagnostic.
    #[test]
    fn unsupported_objects_are_kept() {
        let s = Decoders::new().register("Point", |r| {
            r.read_header()?;
            Err(Error::unsupported("no"))
        });
        let el = StreamerElement::new_object("p", "Point", 0, false);
        let bytes = point_bytes(1, 1.0, 2.0);
        let set = none();
        let mut d = Decoder::new(&set, builtin(), OnMismatch::Fail).decoders(&s);
        let mut r = RBuffer::new(&bytes, 0);
        let v = d.member(&mut r, &el).expect("kept");
        assert!(
            matches!(v, Value::Opaque { ref class, .. } if class == "Point"),
            "{v:?}"
        );
        assert_eq!(r.remaining(), 0);
        assert_eq!(d.into_diagnostics().len(), 1);
    }

    #[test]
    fn decoders_of_non_objects_are_refused_where_objects_are() {
        let s = Decoders::new().register("Point", |r| Ok(Value::I32(r.read_i32()?)));
        let set = none();
        let mut d = Decoder::new(&set, builtin(), OnMismatch::Fail).decoders(&s);
        let e = d
            .object(&mut RBuffer::new(&[0, 0, 0, 1], 0), "Point")
            .expect_err("not an object");
        assert_eq!(e.kind(), ErrorKind::TypeMismatch);
    }

    /// Pointers inside an object: null, a new object, a reference to it.
    #[test]
    fn pointers_inside() {
        let s = Decoders::new().register("Holder", |r| {
            let mut o = DynObject::new("Holder");
            for name in ["null", "first", "again"] {
                o.set(name, r.read_pointer()?);
            }
            let _ = r.read_whole("TObject")?;
            o.set("bytes", r.read_bytes(2)?.to_vec());
            o.set("array", r.read_array("short", 1)?);
            o.set("text", r.read_string()?);
            o.set("value", r.read_value("int")?);
            r.diagnostic("noted");
            Ok(Value::Object(Box::new(o)))
        });
        let mut bytes = vec![0, 0, 0, 0];
        let mut object = 0xFFFF_FFFF_u32.to_be_bytes().to_vec();
        object.extend_from_slice(b"TObject\0");
        object.extend_from_slice(&[0, 1, 0, 0, 0, 7, 3, 0, 0, 0]);
        // The first object's byte count is at 4: it is referred to as 6.
        bytes.extend(counted(&object));
        bytes.extend_from_slice(&6_u32.to_be_bytes());
        bytes.extend_from_slice(&[0, 1, 0, 0, 0, 0, 3, 0, 0, 0]);
        bytes.extend_from_slice(&[9, 8, 0, 5, 2, b'h', b'i', 0, 0, 0, 3]);
        let (v, left, diagnostics) = read(&s, &none(), OnMismatch::Fail, &bytes, "Holder");
        let v = v.expect("a holder");
        let o = v.as_object().expect("an object");
        assert!(o.get("null").is_some_and(Value::is_null));
        let first = o.get("first").and_then(Value::as_object).expect("first");
        assert_eq!(first.get("fUniqueID").and_then(Value::as_i64), Some(7));
        // The second pointer to it: a reference to its id.
        let again = o
            .get("again")
            .and_then(Value::as_object_ref)
            .expect("a reference");
        assert_eq!(Some(again.id()), first.id());
        assert_eq!(o.get("bytes"), Some(&Value::Array(Scalars::U8(vec![9, 8]))));
        assert_eq!(o.get("array"), Some(&Value::Array(Scalars::I16(vec![5]))));
        assert_eq!(o.get("text").and_then(Value::as_str), Some("hi"));
        assert_eq!(o.get("value"), Some(&Value::I32(3)));
        assert_eq!((left, diagnostics), (0, 1));
    }

    /// An object a decoder reads as another value (a list) is no object to
    /// point to: a pointer to it from inside it, or to the key's object
    /// read so, is null and said, not a reference to no object.
    #[test]
    fn pointers_to_objects_read_as_other_values_are_null() {
        let s = Decoders::new().register("Holder", |r| Ok(Value::List(vec![r.read_pointer()?])));
        // Behind a pointer: the holder's tag is at 0, its map position 2.
        let mut object = 0xFFFF_FFFF_u32.to_be_bytes().to_vec();
        object.extend_from_slice(b"Holder\0");
        object.extend_from_slice(&2_u32.to_be_bytes());
        let bytes = counted(&object);
        let none = none();
        let mut d = Decoder::new(&none, builtin(), OnMismatch::Fail).decoders(&s);
        let v = d.object_any(&mut RBuffer::new(&bytes, 0)).expect("read");
        assert_eq!(v, Value::List(vec![Value::Null]));
        assert_eq!(d.into_diagnostics().len(), 1);
        // The key's object, at 1.
        let mut d = Decoder::new(&none, builtin(), OnMismatch::Fail).decoders(&s);
        let v = d
            .own_whole(&mut RBuffer::new(&1_u32.to_be_bytes(), 0), "Holder")
            .expect("read");
        assert_eq!(v, Value::List(vec![Value::Null]));
        assert_eq!(d.into_diagnostics().len(), 1);
    }

    /// A `TNamed` named `a`, behind a new class tag, of a byte count at 0.
    fn tagged_named() -> Vec<u8> {
        let mut object = 0xFFFF_FFFF_u32.to_be_bytes().to_vec();
        object.extend_from_slice(b"TNamed\0");
        let mut body = vec![0, 1]; // TNamed version
        body.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 0, 0, 0]); // TObject
        body.extend_from_slice(&[1, b'a', 0]); // fName, fTitle
        object.extend(counted(&body));
        counted(&object)
    }

    /// An object a decoder reads behind a pointer and leaves out of what
    /// it returns names nothing: a pointer to it, its second, is null and
    /// said, not a reference to no object.
    #[test]
    fn objects_a_decoder_leaves_out_are_forgotten() {
        let s = Decoders::new().register("Holder", |r| {
            let _first = r.read_pointer()?;
            Ok(Value::List(vec![r.read_pointer()?]))
        });
        // The `TNamed`'s byte count at 0: it is referred to as 2.
        let mut bytes = tagged_named();
        bytes.extend_from_slice(&2_u32.to_be_bytes());
        let (v, left, diagnostics) = read(&s, &none(), OnMismatch::Fail, &bytes, "Holder");
        assert_eq!(v.expect("read"), Value::List(vec![Value::Null]));
        assert_eq!((left, diagnostics), (0, 1));
    }

    /// A member a decoder fails to read, after it read an object behind a
    /// pointer, is kept as its bytes: the object is forgotten, and a later
    /// pointer to it is null, said so.
    #[test]
    fn objects_inside_members_kept_are_forgotten() {
        let el = StreamerElement::new_streamed("p", "Holder");
        let s = Decoders::new().register("Holder", |r| {
            r.read_pointer()?;
            Err(Error::unsupported("no"))
        });
        // The member's header, then the `TNamed`: its byte count at 6,
        // referred to as 8.
        let mut bytes = framed(1, &tagged_named());
        bytes.extend_from_slice(&8_u32.to_be_bytes());
        let set = none();
        let mut d = Decoder::new(&set, builtin(), OnMismatch::Fail).decoders(&s);
        let mut r = RBuffer::new(&bytes, 0);
        let kept = d.member(&mut r, &el).expect("kept");
        assert!(matches!(kept, Value::Opaque { .. }), "{kept:?}");
        assert_eq!(d.object_any(&mut r).expect("null"), Value::Null);
        assert_eq!(r.remaining(), 0);
    }

    // ---- The built-in decoders, from their documented layouts ------------

    /// Classes described as of no members, at `version`: what the built-in
    /// decoders read as full objects.
    fn empties(classes: &[(&str, i32)]) -> StreamerSet {
        StreamerSet::new(
            classes
                .iter()
                .map(|(c, v)| StreamerInfo::new_class(9, c, *v, Vec::new(), |_, _| None))
                .collect(),
        )
    }

    fn builtin_read(set: &StreamerSet, bytes: &[u8], class: &str) -> DynObject {
        let (v, left, _) = read(&Decoders::new(), set, OnMismatch::Fail, bytes, class);
        assert_eq!(left, 0, "{class}");
        match v {
            Ok(Value::Object(o)) => *o,
            other => unreachable!("{class}: {other:?}"),
        }
    }

    fn be(values: &[&[u8]]) -> Vec<u8> {
        values.concat()
    }

    #[test]
    fn km3net_classes_are_read_as_km3io_reads_them() {
        let set = none();
        // dom_id, channel, tdc (little-endian), tot; then a trigger mask.
        let key_hit = [0x30, 0x11, 0x79, 0x74, 0x0a, 0x5e, 0xf6, 0xd4, 0x01, 0x1a];
        let mut triggered = key_hit.to_vec();
        triggered.extend(framed(1, &16_u64.to_be_bytes()));
        for (class, bytes) in [
            ("JDAQSnapshotHit", key_hit.to_vec()),
            ("KM3NETDAQ::JDAQKeyHit", key_hit.to_vec()),
            ("JDAQTriggeredHit", triggered.clone()),
        ] {
            let hit = builtin_read(&set, &bytes, class);
            assert_eq!(hit.get("id").and_then(Value::as_i64), Some(0x3011_7974));
            assert_eq!(hit.get("pmt").and_then(Value::as_i64), Some(10));
            assert_eq!(hit.get("tdc").and_then(Value::as_i64), Some(0x01d4_f65e));
            assert_eq!(hit.get("tot").and_then(Value::as_i64), Some(26));
        }
        let hit = builtin_read(&set, &triggered, "KM3NETDAQ::JDAQTriggeredHit");
        assert_eq!(hit.get("trigger_mask").and_then(Value::as_i64), Some(16));
        let preamble = builtin_read(
            &set,
            &be(&[&1340_i32.to_be_bytes(), &10001_i32.to_be_bytes()]),
            "JDAQPreamble",
        );
        assert_eq!(preamble.get("length").and_then(Value::as_i64), Some(1340));
        assert_eq!(preamble.get("type").and_then(Value::as_i64), Some(10001));
        let hit = builtin_read(&set, &[3, 1, 0, 0, 0, 9], "KM3NETDAQ::JDAQHit");
        let got = ["pmt", "tdc", "tot"].map(|m| hit.get(m).and_then(Value::as_i64));
        assert_eq!(got, [Some(3), Some(1), Some(9)]);
        let mut frame = Vec::new();
        for v in [7_i32, 1, 2, 3, 4, 5] {
            frame.extend_from_slice(&v.to_be_bytes());
        }
        let rates: Vec<u8> = (0..31).collect();
        frame.extend_from_slice(&rates);
        let f = builtin_read(&set, &frame, "JDAQSummaryFrame");
        assert_eq!(f.get("id").and_then(Value::as_i64), Some(7));
        let got = ["daq", "status", "fifo", "status_3", "status_4"]
            .map(|m| f.get(m).and_then(Value::as_i64));
        assert_eq!(got, [1, 2, 3, 4, 5].map(Some));
        assert_eq!(f.get("rates"), Some(&Value::Array(Scalars::U8(rates))));
    }

    /// nEXO's and JUNO's `SmartRef`: no version, a `TObject`, the process
    /// ID's index (offset by the key's), the entry. STAR's `StIOEvent`: a
    /// version without a byte count, a `TObject`, the object it holds
    /// behind a pointer.
    #[test]
    fn experiments_references_and_events() {
        let set = none();
        let tobject = [0, 1, 0, 0, 0, 6, 3, 0, 0, 0];
        let smart_ref = be(&[&tobject, &[0, 1], &7_i64.to_be_bytes()]);
        for class in ["nEXO::SmartRef", "JM::SmartRef"] {
            let r = builtin_read(&set, &smart_ref, class);
            assert_eq!((r.class(), r.version()), (class, 2));
            let got = ["fUniqueID", "fPID", "m_entry"].map(|m| r.get(m).and_then(Value::as_i64));
            assert_eq!(got, [Some(6), Some(1), Some(7)]);
        }
        // Referenced (kIsReferenced): the `TObject`'s own index, then the
        // reference's; both offset by the key's, wrapping as `UShort_t`.
        let referenced = be(&[
            &[0, 1, 0, 0, 0, 6, 3, 0, 0, 0x10, 0, 5],
            &[0xff, 0xff],
            &7_i64.to_be_bytes(),
        ]);
        let mut d = Decoder::new(&set, builtin(), OnMismatch::Fail).pid_offset(3);
        let mut bytes = RBuffer::new(&referenced, 0);
        let r = d.object(&mut bytes, "nEXO::SmartRef").expect("a SmartRef");
        assert_eq!(bytes.remaining(), 0);
        let own: Vec<_> = r
            .members()
            .map(|(n, v)| (n.to_owned(), v.clone()))
            .collect();
        assert_eq!(
            own,
            [
                ("fPID".to_owned(), Value::U16(2)),
                ("m_entry".to_owned(), Value::I64(7))
            ]
        );
        let base = &r.bases()[0];
        assert_eq!(base.get("fPID"), Some(&Value::U16(8)));
        // Short by a byte: an error of the class, not a panic.
        let (v, ..) = read(
            &Decoders::new(),
            &set,
            OnMismatch::Fail,
            &smart_ref[..19],
            "nEXO::SmartRef",
        );
        let e = v.expect_err("short");
        assert_eq!(
            e.to_string(),
            "unexpected end of buffer (needed 8, had 7) (in class nEXO::SmartRef)"
        );

        let event = be(&[&[0, 1], &tobject, &[0, 0, 0, 0]]);
        let e = builtin_read(&set, &event, "StIOEvent");
        assert_eq!((e.class(), e.version()), ("StIOEvent", 1));
        assert_eq!(e.get("fUniqueID").and_then(Value::as_i64), Some(6));
        assert_eq!(e.get("fObj"), Some(&Value::Null));
        // Cut inside the pointer: an error of the class.
        let (v, ..) = read(
            &Decoders::new(),
            &set,
            OnMismatch::Fail,
            &be(&[&[0, 1], &tobject, &[0, 0]]),
            "StIOEvent",
        );
        assert_eq!(
            v.expect_err("short").to_string(),
            "unexpected end of buffer (needed 4, had 2) (in class StIOEvent)"
        );
        // Of a version STAR did not write: declined, not misread.
        let (v, ..) = read(
            &Decoders::new(),
            &set,
            OnMismatch::Fail,
            &be(&[&[0, 2], &tobject, &[0, 0, 0, 0]]),
            "StIOEvent",
        );
        assert_eq!(
            v.expect_err("version 2").to_string(),
            "no description of class StIOEvent version 2 (in class StIOEvent)"
        );
    }

    // ---- MGDO ----------------------------------------------------------------

    /// `MGTDataObject` as MGDO's files describe it: a `TNamed`.
    fn mgdo_set() -> StreamerSet {
        StreamerSet::new(vec![StreamerInfo::new_class(
            9,
            "MGTDataObject",
            2,
            vec![StreamerElement::new_base("TNamed", 1, "")],
            |_, _| None,
        )])
    }

    /// An `MGTWaveform` of `samples`, encoded by `scheme`.
    fn waveform(scheme: i32, samples: &[u8], n: u64) -> Vec<u8> {
        let tobject = [0, 1, 0, 0, 0, 0, 3, 0, 0, 0];
        let named = framed(1, &be(&[&tobject, &[0, 0]]));
        let data_object = framed(2, &named);
        framed(
            5,
            &be(&[
                &data_object,
                &0.025_f64.to_be_bytes(),
                &0.0_f64.to_be_bytes(),
                &3_i32.to_be_bytes(),
                &n.to_be_bytes(),
                &scheme.to_be_bytes(),
                samples,
                &7_i32.to_be_bytes(),
            ]),
        )
    }

    /// MGDO's waveforms, of each encoding of their samples, in their
    /// `MGTClonesArray`; as LEGEND's reader (`LegendUpROOTIO.jl`) reads
    /// them.
    #[test]
    fn mgdo_waveforms() {
        let set = mgdo_set();
        let samples = |wf: &DynObject| {
            wf.get("fData")
                .and_then(Value::as_array)
                .map(Scalars::to_f64_vec)
        };
        // 100, then +1, -2, +300: zigzag 200, 2, 3, 600 (two bytes).
        let diff = waveform(3, &[0xc8, 0x01, 0x02, 0x03, 0xd8, 0x04], 4);
        let wf = builtin_read(&set, &diff, "MGTWaveform");
        assert_eq!(samples(&wf), Some(vec![100.0, 101.0, 99.0, 399.0]));
        assert_eq!(wf.get("fID").and_then(Value::as_i64), Some(7));
        assert_eq!(wf.get("fSampFreq").and_then(Value::as_f64), Some(0.025));
        let shorts = waveform(2, &[0xff, 0xfe, 0, 5], 2);
        let wf = builtin_read(&set, &shorts, "MGTWaveform");
        assert_eq!(samples(&wf), Some(vec![-2.0, 5.0]));
        let unsigned = waveform(4, &[0xff, 0xfe], 1);
        let wf = builtin_read(&set, &unsigned, "MGTWaveform");
        assert_eq!(samples(&wf), Some(vec![65534.0]));
        let doubles = waveform(1, &1.5_f64.to_be_bytes(), 1);
        let wf = builtin_read(&set, &doubles, "MGTWaveform");
        assert_eq!(samples(&wf), Some(vec![1.5]));
        // -2e9, then 2e9: a difference of 33 bits, written modulo 2^32.
        let far = [0xff, 0xcf, 0xac, 0xf3, 0x0e, 0xff, 0xdf, 0xa6, 0x99, 0x02];
        let wf = builtin_read(&set, &waveform(3, &far, 2), "MGTWaveform");
        assert_eq!(samples(&wf), Some(vec![-2e9, 2e9]));
        // The least sample: every bit of the variable-length integer.
        let least = waveform(3, &[0xff, 0xff, 0xff, 0xff, 0x0f], 1);
        let wf = builtin_read(&set, &least, "MGTWaveform");
        assert_eq!(samples(&wf), Some(vec![f64::from(i32::MIN)]));
        // An unknown encoding, more samples than bytes, a varint past 32
        // bits: errors, not values.
        for (bad, kind, said) in [
            (
                waveform(9, &[0], 1),
                ErrorKind::Unsupported,
                "an MGTWaveform's samples are encoded by scheme 9, which rhizoid does not know \
                 (0 to 4 are)",
            ),
            // 6 bytes are left: the samples', and `fID`'s.
            (
                waveform(2, &[0, 1], 4),
                ErrorKind::Malformed,
                "an MGTWaveform says 4 samples of at least 2 bytes each, but 6 bytes are left",
            ),
            (
                waveform(1, &[0; 8], u64::MAX),
                ErrorKind::Malformed,
                "an MGTWaveform says 18446744073709551615 samples of at least 8 bytes each, but \
                 12 bytes are left",
            ),
            (
                waveform(3, &[0xff, 0xff, 0xff, 0xff, 0x7f], 1),
                ErrorKind::Malformed,
                "an MGTWaveform's sample is a variable-length integer past 32 bits",
            ),
        ] {
            let (v, _, _) = read(
                &Decoders::new(),
                &set,
                OnMismatch::Fail,
                &bad,
                "MGTWaveform",
            );
            let e = v.expect_err(said);
            assert_eq!(e.kind(), kind, "{e}");
            assert!(e.to_string().contains(said), "{e}");
        }
        // TClonesArray: TObject, name, class, count, lower bound, items
        // each behind a byte; then MGTClonesArray's own byte.
        let tobject = [0, 1, 0, 0, 0, 0, 3, 0, 0, 0];
        let clones = framed(
            4,
            &be(&[
                &tobject,
                &tstring("MGTWaveforms"),
                &tstring("MGTWaveform;5"),
                &1_i32.to_be_bytes(),
                &0_i32.to_be_bytes(),
                &[1],
                &doubles,
            ]),
        );
        let array = builtin_read(&set, &framed(2, &be(&[&clones, &[1]])), "MGTClonesArray");
        assert_eq!(array.get("tail").and_then(Value::as_i64), Some(1));
        let items = array
            .get("fObjects")
            .and_then(Value::as_list)
            .expect("items");
        let wf = items[0].as_object().expect("a waveform");
        assert_eq!(samples(wf), Some(vec![1.5]));
    }

    /// An `MGTEvent` of no waveforms, its `fActiveID` written as MGDO's
    /// streamer writes it; and an `MGTVDigitizerData`, its
    /// `MGVDigitizerData` without a header.
    #[test]
    fn mgdo_event_and_digitizer_data() {
        let set = mgdo_set();
        let tobject = [0, 1, 0, 0, 0, 0, 3, 0, 0, 0];
        let data_object = framed(2, &framed(1, &be(&[&tobject, &[0, 0]])));
        let active = counted(&be(&[
            &[0xff; 4],
            b"vector<bool>\0",
            &3_i32.to_be_bytes(),
            &[1, 0, 1],
        ]));
        let event = framed(
            9,
            &be(&[
                &data_object,
                &1_i32.to_be_bytes(),
                &2.5_f64.to_be_bytes(),
                &7.0_f64.to_be_bytes(),
                &[0; 8],
                &active,
                &[1],
                &[0; 4],
                &42_i32.to_be_bytes(),
            ]),
        );
        let e = builtin_read(&set, &event, "MGTEvent");
        assert_eq!(e.get("fETotal").and_then(Value::as_f64), Some(2.5));
        assert_eq!(e.get("fWaveforms"), Some(&Value::Null));
        assert_eq!(
            e.get("fActiveID"),
            Some(&Value::Array(Scalars::Bool(vec![true, false, true])))
        );
        assert_eq!(e.get("fUseAuxWaveformArray"), Some(&Value::Bool(true)));
        assert_eq!(e.get("fEventNumber").and_then(Value::as_i64), Some(42));
        // Its pointer to the vector null: read as any pointer.
        let before = event.len() - 4 - 4 - 1 - active.len();
        let body = be(&[&event[6..before], &[0; 4], &event[before + active.len()..]]);
        let e = builtin_read(&set, &framed(9, &body), "MGTEvent");
        assert_eq!(e.get("fActiveID"), Some(&Value::Null));
        assert_eq!(e.get("fEventNumber").and_then(Value::as_i64), Some(42));
        // A count of items that is not that of the vector's byte count, is
        // negative, or is of more than the 12 bytes left: errors.
        let at = event.len() - 4 - 4 - 1 - 3 - 4;
        let ends = format!(
            "an MGTEvent's fActiveID ends at {}, not where its byte count (24) says",
            at + 4 + 2
        );
        for (n, said) in [
            (2_i32, ends.as_str()),
            (
                -1,
                "an MGTEvent's fActiveID says -1 items, but 12 bytes are left",
            ),
            (
                13,
                "an MGTEvent's fActiveID says 13 items, but 12 bytes are left",
            ),
        ] {
            let mut bad = event.clone();
            bad[at..at + 4].copy_from_slice(&n.to_be_bytes());
            let (v, _, _) = read(&Decoders::new(), &set, OnMismatch::Fail, &bad, "MGTEvent");
            let e = v.expect_err(said);
            assert_eq!(e.kind(), ErrorKind::Malformed, "{e}");
            assert!(e.to_string().contains(said), "{e}");
        }
        // Another version: refused, though the class were described.
        for class in [
            "MGTEvent",
            "MGTWaveform",
            "MGTClonesArray",
            "MGTVDigitizerData",
        ] {
            let set = empties(&[(class, 7)]);
            let bytes = framed(7, &[]);
            let (v, _, _) = read(&Decoders::new(), &set, OnMismatch::Fail, &bytes, class);
            let e = v.expect_err("another version");
            assert_eq!(e.kind(), ErrorKind::Unsupported);
            assert!(e.to_string().contains("version 7"), "{e}");
        }
        let digitizer = framed(
            1,
            &be(&[
                &data_object,
                &86.5_f64.to_be_bytes(),
                &1_440_608_785_u64.to_be_bytes(),
                &2_u32.to_be_bytes(),
                &0_u64.to_be_bytes(),
            ]),
        );
        let d = builtin_read(&set, &digitizer, "MGTVDigitizerData");
        assert_eq!(d.get("fEnergy").and_then(Value::as_f64), Some(86.5));
        assert_eq!(
            d.get("fTimeStamp").and_then(Value::as_i64),
            Some(1_440_608_785)
        );
        assert_eq!(d.get("fID").and_then(Value::as_i64), Some(2));
    }

    /// Objects that decoders read, each behind a pointer of the one around
    /// it, take no more of the caller's stack than others: past it, an
    /// error, or threads where asked for. A thread of 512 KiB holds the
    /// first, as `safety.md` says.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn decoders_nest_within_the_callers_stack() {
        use crate::streamer::Deep;

        const LEVELS: usize = 250;
        let tobject = [0, 1, 0, 0, 0, 0, 3, 0, 0, 0];
        let behind = |class: &str, object: &[u8]| {
            counted(&be(&[&[0xff; 4], class.as_bytes(), &[0], object]))
        };
        let data_object = framed(2, &framed(1, &be(&[&tobject, &[0, 0]])));
        let event = |waveforms: &[u8]| {
            framed(
                9,
                &be(&[&data_object, &[0; 20], waveforms, &[0; 4 + 4 + 1 + 4 + 4]]),
            )
        };
        let list = |item: &[u8]| be(&[&[0, 1], &tobject, &1_i32.to_be_bytes(), item]);
        let chain = |class: &str, around: &dyn Fn(&[u8]) -> Vec<u8>| {
            let mut bytes = around(&[0; 4]);
            for _ in 1..LEVELS {
                bytes = around(&behind(class, &bytes));
            }
            bytes
        };
        for (class, bytes) in [
            ("MGTEvent", chain("MGTEvent", &event)),
            ("RooLinkedList", chain("RooLinkedList", &list)),
        ] {
            let read = move |threads| {
                let bytes = bytes.clone();
                std::thread::Builder::new()
                    .stack_size(512 << 10)
                    .spawn(move || {
                        let set = mgdo_set();
                        let mut d = Decoder::new(&set, builtin(), OnMismatch::Fail)
                            .deep(Deep::read(threads));
                        let mut r = RBuffer::new(&bytes, 0);
                        d.whole(&mut r, class).map(|_| r.remaining())
                    })
                    .expect("spawn")
                    .join()
                    .expect("no panic")
            };
            assert_eq!(read(true).expect(class), 0);
            // A release build's frames are smaller, and may all fit.
            match read(false) {
                Ok(left) => assert!(!cfg!(debug_assertions) && left == 0, "{class}"),
                Err(e) => {
                    assert_eq!(e.kind(), ErrorKind::LimitExceeded, "{e}");
                    assert!(e.to_string().contains("deep_threads(true)"), "{e}");
                }
            }
        }
    }

    /// Of the objects read behind pointers, by a decoder and before it, only
    /// those it leaves out of its value are forgotten: a pointer to one is
    /// null, in its value and after it; pointers to the others are kept.
    #[test]
    fn only_objects_a_decoder_leaves_out_are_forgotten() {
        // Reads two objects, and a pointer to each; leaves out the second.
        let s = Decoders::new()
            .register("Pair", |r| {
                let first = r.read_pointer()?;
                r.read_pointer()?;
                let to = Value::List(vec![r.read_pointer()?, r.read_pointer()?]);
                Ok(DynObject::new("Pair")
                    .with("first", first)
                    .with("to", to)
                    .into())
            })
            .register("Point", point);
        let object = counted(&be(&[&[0xff; 4], b"Point\0", &point_bytes(1, 1.0, 2.0)]));
        // An object's tag is the place of its byte count, plus 2.
        let tag = |i: usize| u32::try_from(i * object.len() + 2).expect("small");
        let (first, second) = (tag(1).to_be_bytes(), tag(2).to_be_bytes());
        let before = tag(0).to_be_bytes();
        let bytes = be(&[
            &object, &object, &object, &first, &second, &before, &first, &second,
        ]);
        let set = none();
        let mut d = Decoder::new(&set, builtin(), OnMismatch::Fail).decoders(&s);
        let mut r = RBuffer::new(&bytes, 0);
        d.object_any(&mut r).expect("an object before");
        let pair = d.object(&mut r, "Pair").expect("a pair");
        let id = |v: &Value| match v {
            Value::Ref(to) => Some(to.id()),
            _ => None,
        };
        let to = pair.get("to").and_then(Value::as_list).expect("to");
        assert_eq!([id(&to[0]), id(&to[1])], [Some(2), None]);
        assert_eq!(to[1], Value::Null);
        let mut after = || id(&d.object_any(&mut r).expect("a pointer"));
        assert_eq!([after(), after(), after()], [Some(1), Some(2), None]);
        // The pointer in the pair, and the one after it.
        assert_eq!(d.into_diagnostics().len(), 2);

        // With none read before it, the first and the last left out.
        let s = Decoders::new()
            .register("Middle", |r| {
                r.read_pointer()?;
                let middle = r.read_pointer()?;
                r.read_pointer()?;
                Ok(DynObject::new("Middle").with("middle", middle).into())
            })
            .register("Point", point);
        let mut d = Decoder::new(&set, builtin(), OnMismatch::Fail).decoders(&s);
        let mut r = RBuffer::new(&bytes[..3 * object.len() + 12], 0);
        d.object(&mut r, "Middle").expect("the middle one");
        // To the second, the third and the first.
        let mut after = || id(&d.object_any(&mut r).expect("a pointer"));
        assert_eq!([after(), after(), after()], [Some(2), None, None]);
        // Those two are said; the decoder's value has no pointer to say.
        assert_eq!(d.into_diagnostics().len(), 2);
    }

    // ---- STAR's trees and ROOT 5's tables ----------------------------------

    /// `TDataSet` as STAR's files describe it: a `TNamed`, `fParent`,
    /// `fList`.
    fn star_set() -> StreamerSet {
        StreamerSet::new(vec![StreamerInfo::new_class(
            9,
            "TDataSet",
            1,
            vec![
                StreamerElement::new_base("TNamed", 1, ""),
                StreamerElement::new_pointer("fParent", "TDataSet", true),
                StreamerElement::new_pointer("fList", "TSeqCollection", true),
            ],
            |_, _| None,
        )])
    }

    fn tstring(s: &str) -> Vec<u8> {
        let mut out = vec![u8::try_from(s.len()).expect("short")];
        out.extend_from_slice(s.as_bytes());
        out
    }

    /// A `TDataSet` named `name`, of no parent and no list.
    fn data_set(name: &str) -> Vec<u8> {
        let tobject = [0, 1, 0, 0, 0, 0, 3, 0, 0, 0];
        let named = framed(1, &be(&[&tobject, &tstring(name), &tstring("")]));
        framed(1, &be(&[&named, &[0; 8]]))
    }

    /// A row of a `TTableDescriptor`: a column.
    fn column(name: &str, kind: i32, dims: &[u32], at: u32, size: u32, type_size: u32) -> Vec<u8> {
        let mut out = name.as_bytes().to_vec();
        out.resize(32, 0);
        for i in 0..3 {
            out.extend_from_slice(&dims.get(i).copied().unwrap_or(0).to_be_bytes());
        }
        let n = u32::try_from(dims.len()).expect("few");
        for v in [at, size, type_size, n] {
            out.extend_from_slice(&v.to_be_bytes());
        }
        out.extend_from_slice(&kind.to_be_bytes());
        out
    }

    /// What `TTable::StreamerTable` writes, then the rows.
    fn table_body(name: &str, n: i64, row_bytes: i64, rows: &[u8]) -> Vec<u8> {
        let allocated = i32::try_from(n + 1).expect("few");
        be(&[
            &data_set(name),
            &allocated.to_be_bytes(),
            &n.to_be_bytes(),
            &row_bytes.to_be_bytes(),
            rows,
        ])
    }

    /// `hit_st`: `int id; float x[3]; unsigned short flag; long n; long
    /// l[2];` of a 32-bit machine (`long` of 4 bytes, 32 in all).
    fn hit_columns() -> Vec<u8> {
        be(&[
            &column("id", 2, &[], 0, 4, 4),
            &column("x", 1, &[3], 4, 12, 4),
            &column("flag", 8, &[], 16, 2, 2),
            &column("n", 3, &[], 20, 4, 4),
            &column("l", 3, &[2], 24, 8, 4),
        ])
    }

    /// The descriptor behind a pointer (a new class tag), of `columns`
    /// (`n` of them) with rows of `row_bytes`.
    fn descriptor(n: i64, row_bytes: i64, columns: &[u8]) -> Vec<u8> {
        counted(&be(&[
            &0xFFFF_FFFF_u32.to_be_bytes(),
            b"TTableDescriptor\0",
            &[0, 4],
            &table_body("hit_st", n, row_bytes, columns),
        ]))
    }

    /// Two rows of `hit_st`: 40 bytes each, `long`s of 8 bytes.
    fn hit_rows() -> Vec<u8> {
        let mut rows = Vec::new();
        for i in 1..=2_i32 {
            rows.extend_from_slice(&i.to_be_bytes());
            for x in [0.5_f32, 1.5, 2.5] {
                rows.extend_from_slice(&x.to_be_bytes());
            }
            for l in [-7_i64, 8, 9] {
                rows.extend_from_slice(&l.to_be_bytes());
            }
        }
        rows
    }

    fn hits(desc: &[u8], rows: &[u8]) -> Vec<u8> {
        be(&[&[0, 4], desc, &table_body("hits", 2, 32, rows)])
    }

    /// STAR's tables, as `TTable::Streamer` writes them: `TTable`'s
    /// version, the descriptor behind a pointer, the `TDataSet`, the
    /// counts, the rows by the descriptor's columns. A second table of the
    /// class refers to the first's descriptor.
    #[test]
    fn star_tables_are_read_by_their_descriptors() {
        let set = star_set();
        let bytes = hits(&descriptor(5, 64, &hit_columns()), &hit_rows());
        let (v, left, diagnostics) =
            read(&Decoders::new(), &set, OnMismatch::Fail, &bytes, "St_hit");
        assert_eq!((left, diagnostics), (0, 1));
        let table = match v {
            Ok(Value::Object(o)) => o,
            other => unreachable!("{other:?}"),
        };
        assert_eq!((table.class(), table.version()), ("St_hit", 4));
        assert_eq!(table.get("fName").and_then(Value::as_str), Some("hits"));
        let counts = ["fN", "fMaxIndex", "fSize"].map(|m| table.get(m).and_then(Value::as_i64));
        assert_eq!(counts, [Some(3), Some(2), Some(32)]);
        let rows = table.get("fTable").and_then(Value::as_list).expect("rows");
        assert_eq!(rows.len(), 2);
        let row = rows[1].as_object().expect("a row");
        assert_eq!(row.class(), "hit_st");
        let names: Vec<&str> = row.members().map(|(n, _)| n).collect();
        assert_eq!(names, ["id", "x", "n", "l"]);
        assert_eq!(row.get("id"), Some(&Value::I32(2)));
        assert_eq!(
            row.get("x"),
            Some(&Value::Array(Scalars::F32(vec![0.5, 1.5, 2.5])))
        );
        assert_eq!(row.get("n"), Some(&Value::I64(-7)));
        assert_eq!(row.get("l"), Some(&Value::Array(Scalars::I64(vec![8, 9]))));
        let desc = table
            .get("descriptor")
            .and_then(Value::as_object)
            .expect("descriptor");
        assert_eq!(desc.class(), "TTableDescriptor");
        let columns = desc
            .get("fTable")
            .and_then(Value::as_list)
            .expect("columns");
        assert_eq!(columns.len(), 5);
        let x_column = columns[1].as_object().expect("a column");
        assert_eq!(
            x_column.get("fIndexArray"),
            Some(&Value::Array(Scalars::U32(vec![3, 0, 0])))
        );

        // Two tables of one class behind pointers: the second refers to
        // the class (at 6) and to the first's descriptor (at 19).
        let first = counted(&be(&[&0xFFFF_FFFF_u32.to_be_bytes(), b"St_hit\0", &bytes]));
        let second = counted(&be(&[
            &0x8000_0006_u32.to_be_bytes(),
            &[0, 4],
            &19_u32.to_be_bytes(),
            &table_body("more", 2, 32, &hit_rows()),
        ]));
        let pair = Decoders::new().register("Pair", |r| {
            Ok(Value::List(vec![r.read_pointer()?, r.read_pointer()?]))
        });
        let (v, left, diagnostics) = read(
            &pair,
            &set,
            OnMismatch::Fail,
            &be(&[&first, &second]),
            "Pair",
        );
        assert_eq!((left, diagnostics), (0, 2));
        let v = v.expect("two tables");
        let tables = v.as_list().expect("a pair");
        let (one, two) = (
            tables[0].as_object().expect("a table"),
            tables[1].as_object().expect("a table"),
        );
        let id = one
            .get("descriptor")
            .and_then(Value::as_object)
            .and_then(DynObject::id)
            .expect("an id");
        let to = two
            .get("descriptor")
            .and_then(Value::as_object_ref)
            .expect("a ref");
        assert_eq!((to.id(), to.class()), (id, "TTableDescriptor"));
        assert_eq!(two.get("fName").and_then(Value::as_str), Some("more"));
        assert_eq!(two.get("fTable"), one.get("fTable"));
    }

    /// A damaged table is an error saying what is wrong, never a panic.
    #[test]
    fn damaged_star_tables_are_errors() {
        let set = star_set();
        let message = |bytes: &[u8]| {
            let (v, ..) = read(&Decoders::new(), &set, OnMismatch::Fail, bytes, "St_hit");
            v.expect_err("damaged").to_string()
        };
        let desc = descriptor(5, 64, &hit_columns());
        let rows = hit_rows();
        // Each cut short.
        let whole = hits(&desc, &rows);
        for cut in 1..whole.len() {
            let (v, ..) = read(
                &Decoders::new(),
                &set,
                OnMismatch::Fail,
                &whole[..cut],
                "St_hit",
            );
            assert!(v.is_err(), "cut at {cut}");
        }
        assert_eq!(
            message(&hits(&desc, &rows[..79])),
            "the table says 2 rows of hit_st, of at least 40 bytes each, but 79 bytes are left \
             (in class St_hit)"
        );
        // A count past `usize` on a 32-bit machine.
        #[cfg(target_pointer_width = "64")]
        let huge = be(&[
            &[0, 4],
            &desc,
            &data_set("hits"),
            &[0, 0, 0, 1],
            &i64::MAX.to_be_bytes(),
            &32_i64.to_be_bytes(),
        ]);
        #[cfg(target_pointer_width = "64")]
        assert_eq!(
            message(&huge),
            "the table says 9223372036854775807 rows of hit_st, of at least 40 bytes each, but \
             0 bytes are left (in class St_hit)"
        );
        let uneven = descriptor(1, 64, &column("x", 1, &[3], 0, 13, 4));
        assert_eq!(
            message(&hits(&uneven, &rows)),
            "column x of hit_st: 13 bytes are not a whole number of values of 4 bytes \
             (in class St_hit)"
        );
        // No descriptor.
        assert_eq!(
            message(&hits(&[0; 4], &rows)),
            "the descriptor of the rows is a null pointer, not a TTableDescriptor \
             (in class St_hit)"
        );
        // A descriptor of rows of another layout: kept as its bytes, said
        // why.
        let other = hits(&descriptor(5, 40, &hit_columns()), &rows);
        let mut d = Decoder::new(&set, builtin(), OnMismatch::Fail);
        let e = d
            .whole(&mut RBuffer::new(&other, 0), "St_hit")
            .expect_err("kept");
        assert_eq!(
            e.to_string(),
            "the descriptor of the rows, of class TTableDescriptor, could not be read (the \
             file's diagnostics say why) (in class St_hit)"
        );
        let said: Vec<String> = d
            .into_diagnostics()
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(
            said[0].ends_with(
                "kept an object of class TTableDescriptor undecoded: a TTableDescriptor of rows \
                 of 40 bytes, where tableDescriptor_st has 64 (ROOT built with NORESTRICTIONS \
                 writes its names and sizes otherwise) (in class TTableDescriptor)"
            ),
            "{said:?}"
        );
        // Of columns that write nothing.
        let unwritten = descriptor(1, 64, &column("flag", 8, &[], 0, 2, 2));
        assert_eq!(
            message(&hits(&unwritten, &rows)),
            "the 2 rows of hit_st have no column TTable::Streamer writes (it writes no \
             unsigned short), so they cannot be told apart (in class St_hit)"
        );
        // Of a version older than 3: declined, not misread.
        let mut old = hits(&desc, &rows);
        old[1] = 2;
        assert_eq!(
            message(&old),
            "no description of class St_hit version 2 (in class St_hit)"
        );
        old[1] = 5;
        assert_eq!(
            message(&old),
            "no description of class St_hit version 5 (in class St_hit)"
        );
    }

    /// A descriptor that is another object, or refers to one, is an error.
    #[test]
    fn star_table_descriptors_of_other_objects() {
        let set = star_set();
        let rows = hit_rows();
        let message = |bytes: &[u8]| {
            let (v, ..) = read(&Decoders::new(), &set, OnMismatch::Fail, bytes, "St_hit");
            v.expect_err("damaged").to_string()
        };
        assert_eq!(
            message(&hits(&tagged_named(), &rows)),
            "the descriptor of the rows is an object of TNamed, not a TTableDescriptor \
             (in class St_hit)"
        );
        let pair = Decoders::new().register("Pair", |r| {
            Ok(Value::List(vec![r.read_pointer()?, r.read_pointer()?]))
        });
        let table = counted(&be(&[
            &0xFFFF_FFFF_u32.to_be_bytes(),
            b"St_hit\0",
            &[0, 4],
            &2_u32.to_be_bytes(),
            &table_body("hits", 2, 32, &rows),
        ]));
        let (v, ..) = read(
            &pair,
            &set,
            OnMismatch::Fail,
            &be(&[&tagged_named(), &table]),
            "Pair",
        );
        assert_eq!(
            v.expect_err("not a descriptor").to_string(),
            "the descriptor of the rows refers to an object of TNamed, not to a table \
             descriptor read before (in class St_hit)"
        );
        // An array whose bytes are no whole number of values.
        let odd = descriptor(1, 64, &column("x", 1, &[3], 0, 12, 0));
        assert_eq!(
            message(&hits(&odd, &rows)),
            "column x of hit_st: 12 bytes are not a whole number of values of 0 bytes \
             (in class St_hit)"
        );
    }

    /// Reads `bytes` as an `St_hit` table, with the diagnostics.
    fn read_hits(set: &StreamerSet, bytes: &[u8]) -> (Box<DynObject>, Vec<String>) {
        let mut d = Decoder::new(set, builtin(), OnMismatch::Fail);
        let mut r = RBuffer::new(bytes, 0);
        let v = d.whole(&mut r, "St_hit");
        assert_eq!(r.remaining(), 0);
        let said = d
            .into_diagnostics()
            .iter()
            .map(ToString::to_string)
            .collect();
        match v {
            Ok(Value::Object(o)) => (o, said),
            other => unreachable!("{other:?}"),
        }
    }

    /// At version 3 the descriptor is the object itself, not behind a
    /// pointer. Columns of every type `TTable::Streamer` writes: arrays of
    /// no values read nothing; `unsigned short` is not written, said so.
    #[test]
    fn star_tables_of_each_column_type() {
        let set = star_set();
        let inline = be(&[
            &[0, 3],
            &[0, 3],
            &table_body("hit_st", 5, 64, &hit_columns()),
            &table_body("hits", 2, 32, &hit_rows()),
        ]);
        let (t, said) = read_hits(&set, &inline);
        assert_eq!(t.version(), 3);
        assert_eq!(
            said,
            [
                "column flag of hit_st is of unsigned short (kUShort), which TTable::Streamer \
              does not write: its rows leave it out"
            ]
        );
        let d = t
            .get("descriptor")
            .and_then(Value::as_object)
            .expect("inline");
        assert_eq!((d.class(), d.version()), ("TTableDescriptor", 3));
        let members: Vec<&str> = t.members().map(|(n, _)| n).collect();
        assert_eq!(
            members,
            ["descriptor", "fN", "fMaxIndex", "fSize", "fTable"]
        );
        let rows = t.get("fTable").and_then(Value::as_list).expect("rows");
        let row = rows[0].as_object().expect("a row");
        assert_eq!(row.get("l"), Some(&Value::Array(Scalars::I64(vec![8, 9]))));

        let columns = be(&[
            &column("s", 4, &[], 0, 2, 2),
            &column("d", 5, &[], 8, 8, 8),
            &column("u", 6, &[], 16, 4, 4),
            &column("ul", 7, &[], 24, 8, 8),
            &column("uc", 9, &[], 32, 1, 1),
            &column("c", 10, &[4], 33, 4, 1),
            &column("b", 12, &[], 37, 1, 1),
            &column("none", 2, &[0], 40, 0, 4),
            &column("nan", 0, &[], 40, 0, 0),
        ]);
        let row = be(&[
            &(-3_i16).to_be_bytes(),
            &2.5_f64.to_be_bytes(),
            &7_u32.to_be_bytes(),
            &u64::MAX.to_be_bytes(),
            &[200],
            b"ab\0\0",
            &[1],
        ]);
        let bytes = be(&[
            &[0, 4],
            &descriptor(9, 64, &columns),
            &table_body("all", 1, 40, &row),
        ]);
        let (t, said) = read_hits(&set, &bytes);
        assert_eq!(
            said,
            [
                "column nan of hit_st is of kNAN, which TTable::Streamer does not write: its \
              rows leave it out"
            ]
        );
        let rows = t.get("fTable").and_then(Value::as_list).expect("rows");
        let row = rows[0].as_object().expect("a row");
        let got: Vec<(&str, &Value)> = row.members().collect();
        assert_eq!(
            got,
            [
                ("s", &Value::I16(-3)),
                ("d", &Value::F64(2.5)),
                ("u", &Value::U32(7)),
                ("ul", &Value::U64(u64::MAX)),
                ("uc", &Value::U8(200)),
                ("c", &Value::Array(Scalars::I8(vec![97, 98, 0, 0]))),
                ("b", &Value::Bool(true)),
                ("none", &Value::Array(Scalars::I32(Vec::new()))),
            ]
        );
    }

    /// A column of `TTableMap*`: each row's map behind a pointer, or null.
    /// Tables of no rows (or a negative count, as ROOT reads it) read none.
    #[test]
    fn star_tables_of_maps_and_of_no_rows() {
        let set = star_set();
        let columns = be(&[
            &column("id", 2, &[], 0, 4, 4),
            &column("m", 11, &[], 8, 8, 8),
        ]);
        let map = counted(&be(&[
            &0xFFFF_FFFF_u32.to_be_bytes(),
            b"TTableMap\0",
            &[0, 1],
            &[0; 4],
            &1_i32.to_be_bytes(),
            &5_i64.to_be_bytes(),
        ]));
        let rows = be(&[&1_i32.to_be_bytes(), &map, &2_i32.to_be_bytes(), &[0; 4]]);
        let bytes = be(&[
            &[0, 4],
            &descriptor(2, 64, &columns),
            &table_body("maps", 2, 16, &rows),
        ]);
        let (t, said) = read_hits(&set, &bytes);
        assert!(said.is_empty(), "{said:?}");
        let rows = t.get("fTable").and_then(Value::as_list).expect("rows");
        let first = rows[0]
            .as_object()
            .and_then(|r| r.get("m"))
            .and_then(Value::as_object);
        let first = first.expect("a map");
        assert_eq!(first.class(), "TTableMap");
        assert_eq!(
            first.get("rows"),
            Some(&Value::Array(Scalars::I64(vec![5])))
        );
        assert_eq!(
            rows[1].as_object().and_then(|r| r.get("m")),
            Some(&Value::Null)
        );
        // Cut: a row is at least 8 bytes (a null pointer is 4).
        let (v, ..) = read(
            &Decoders::new(),
            &set,
            OnMismatch::Fail,
            &be(&[
                &[0, 4],
                &descriptor(2, 64, &columns),
                &table_body("maps", 2, 16, &[0; 15]),
            ]),
            "St_hit",
        );
        assert_eq!(
            v.expect_err("short").to_string(),
            "the table says 2 rows of hit_st, of at least 8 bytes each, but 15 bytes are left \
             (in class St_hit)"
        );

        let unwritten = descriptor(1, 64, &column("flag", 8, &[], 0, 2, 2));
        for n in [0, -1] {
            let bytes = be(&[&[0, 4], &unwritten, &table_body("none", n, 2, &[])]);
            let (t, said) = read_hits(&set, &bytes);
            assert!(said.is_empty(), "{said:?}");
            assert_eq!(t.get("fTable"), Some(&Value::List(Vec::new())));
            assert_eq!(t.get("fMaxIndex"), Some(&Value::I64(n)));
        }
    }

    /// The prefix reads what no decoder of the class's own name reads, a
    /// reader's first; it is kept when decoders are merged, and shown.
    #[test]
    fn star_tables_by_their_prefix() {
        let set = star_set();
        let bytes = hits(&descriptor(5, 64, &hit_columns()), &hit_rows());
        let mine = Decoders::new().register("St_hit", |r| {
            r.skip(r.remaining())?;
            Ok(Value::I32(7))
        });
        let (v, ..) = read(&mine, &set, OnMismatch::Fail, &bytes, "St_hit");
        assert_eq!(v.expect("mine"), Value::I32(7));
        let merged = Decoders::new().merge(Decoders::builtin().clone());
        let (v, left, _) = read(&merged, &set, OnMismatch::Fail, &bytes, "St_hit");
        assert_eq!(left, 0);
        assert!(matches!(v, Ok(Value::Object(o)) if o.class() == "St_hit"));
        assert!(!Decoders::builtin().contains("St_hit"));
        let shown = format!("{:?}", Decoders::builtin());
        assert!(shown.ends_with(r#"prefixes: ["St_*"] }"#), "{shown}");
        assert_eq!(format!("{:?}", Decoders::new()), "Decoders { classes: [] }");
    }

    /// An `St_` class the file describes is read as described: STAR's
    /// tables are not.
    #[test]
    fn described_star_classes_are_not_tables() {
        let set = empties(&[("St_described", 4)]);
        let o = builtin_read(&set, &framed(4, &[]), "St_described");
        assert_eq!((o.class(), o.version()), ("St_described", 4));
        assert!(!o.is_decoded());
    }

    /// STAR's `StTree` and `StBranch`, of rootcint's streamers: headers,
    /// the `TDataSet`, `fNEvents`, `fFile`, `fOption`; the tree's
    /// `fBaseName`. `TTableMap`: a version, the table behind a pointer, a
    /// `TArrayL`.
    #[test]
    fn star_trees_and_table_maps() {
        let set = star_set();
        let branch = be(&[
            &data_set("bfcTree"),
            &2_i32.to_be_bytes(),
            &tstring(""),
            &tstring("CONST"),
        ]);
        let tree = framed(1, &be(&[&framed(1, &branch), &tstring("output")]));
        let t = builtin_read(&set, &tree, "StTree");
        assert_eq!((t.class(), t.version()), ("StTree", 1));
        assert_eq!(t.bases()[0].class(), "StBranch");
        assert_eq!(t.get("fName").and_then(Value::as_str), Some("bfcTree"));
        assert_eq!(t.get("fNEvents"), Some(&Value::I32(2)));
        assert_eq!(t.get("fOption").and_then(Value::as_str), Some("CONST"));
        assert_eq!(t.get("fBaseName").and_then(Value::as_str), Some("output"));
        let b = builtin_read(&set, &framed(1, &branch), "StBranch");
        assert_eq!(b.get("fFile").and_then(Value::as_str), Some(""));
        // A branch whose byte count says less than it holds.
        let (v, ..) = read(
            &Decoders::new(),
            &set,
            OnMismatch::Fail,
            &be(&[&framed(1, &branch[..branch.len() - 1]), &[0]]),
            "StBranch",
        );
        assert_eq!(
            v.expect_err("short").to_string(),
            "byte count mismatch (object ends at 55, read up to 56) (in class StBranch)"
        );
        // A tree whose branch's byte count says one byte more.
        let mut inner = framed(1, &branch);
        inner[3] += 1;
        let tree = framed(1, &be(&[&inner, &tstring("output")]));
        let (v, ..) = read(&Decoders::new(), &set, OnMismatch::Fail, &tree, "StTree");
        assert_eq!(
            v.expect_err("misread").to_string(),
            "byte count mismatch (object ends at 63, read up to 62) (in class StTree)"
        );
        // Versions STAR did not write: declined.
        let (v, ..) = read(
            &Decoders::new(),
            &set,
            OnMismatch::Fail,
            &framed(2, &branch),
            "StBranch",
        );
        assert_eq!(
            v.expect_err("version 2").to_string(),
            "no description of class StBranch version 2 (in class StBranch)"
        );

        let map = be(&[
            &[0, 1],
            &[0; 4],
            &2_i32.to_be_bytes(),
            &[0; 7],
            &[4],
            &[0; 7],
            &[5],
        ]);
        let m = builtin_read(&set, &map, "TTableMap");
        assert_eq!(m.get("fTable"), Some(&Value::Null));
        assert_eq!(m.get("rows"), Some(&Value::Array(Scalars::I64(vec![4, 5]))));
        let (v, ..) = read(
            &Decoders::new(),
            &set,
            OnMismatch::Fail,
            &be(&[&[0, 1], &[0; 4], &1000_i32.to_be_bytes()]),
            "TTableMap",
        );
        assert_eq!(
            v.expect_err("short").to_string(),
            "a TTableMap says 1000 rows of 8 bytes, but 0 bytes are left (in class TTableMap)"
        );
    }

    #[test]
    fn root_classes_without_descriptions_are_read() {
        let set = none();
        let t = builtin_read(&set, &framed(2, &1234_i64.to_be_bytes()), "TTime");
        assert_eq!(t.get("fMilliSec").and_then(Value::as_i64), Some(1234));
        // Of a version the decoder does not know: not read.
        let (v, ..) = read(
            &Decoders::new(),
            &set,
            OnMismatch::Fail,
            &framed(3, &[0; 8]),
            "TTime",
        );
        assert!(v.is_err());
        // A `TQObject` takes no bytes: one of rhizoid's own streamers, not
        // a decoder.
        assert_eq!(builtin_read(&set, &[], "TQObject").class(), "TQObject");
        // A version alone, a `TObject`, two points, an option.
        let mut bytes = vec![0, 1, 0, 1, 0, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 2];
        for x in [1.0_f32, 2.0, 3.0, 4.0, 5.0, 6.0] {
            bytes.extend_from_slice(&x.to_be_bytes());
        }
        bytes.extend_from_slice(&[1, b'P']);
        let p = builtin_read(&set, &bytes, "TPointsArray3D");
        let xyz = p.get("fP").and_then(Value::as_array).expect("fP");
        assert_eq!(xyz.to_f64_vec(), [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
        assert_eq!(p.get("fOption").and_then(Value::as_str), Some("P"));
        assert_eq!(p.get("fN").and_then(Value::as_i64), Some(2));
        // So many points that their bytes cannot be there.
        let mut bytes = vec![0, 1, 0, 1, 0, 0, 0, 0, 3, 0, 0, 0];
        bytes.extend_from_slice(&i32::MAX.to_be_bytes());
        let (v, ..) = read(
            &Decoders::new(),
            &set,
            OnMismatch::Fail,
            &bytes,
            "TPointsArray3D",
        );
        assert_eq!(v.expect_err("too many").kind(), ErrorKind::Malformed);
        // A `TBtree` whose byte count says more than it holds: repositioned,
        // with a diagnostic, or an error when strict.
        let mut body = 0_i16.to_be_bytes().to_vec();
        for v in [3_i32, 8, 1, 2, 3, 7] {
            body.extend_from_slice(&v.to_be_bytes());
        }
        let mut collection = vec![0, 1, 0, 0, 0, 0, 3, 0, 0, 0, 0];
        collection.extend_from_slice(&0_i32.to_be_bytes());
        body.extend(framed(3, &collection));
        body.extend_from_slice(&[0, 0]);
        let btree = counted(&body);
        let (v, left, diagnostics) = read(
            &Decoders::new(),
            &set,
            OnMismatch::Reposition,
            &btree,
            "TBtree",
        );
        assert_eq!((v.is_ok(), left, diagnostics), (true, 0, 1));
        let (v, ..) = read(&Decoders::new(), &set, OnMismatch::Fail, &btree, "TBtree");
        assert_eq!(v.expect_err("strict").kind(), ErrorKind::Strict);
        // One whose byte count runs past its bytes.
        let mut past = btree.clone();
        past.truncate(past.len() - 4);
        let (v, ..) = read(&Decoders::new(), &set, OnMismatch::Fail, &past, "TBtree");
        let past = v.expect_err("past");
        assert_eq!(past.kind(), ErrorKind::Malformed);
        assert_eq!(
            past.to_string(),
            "byte count 49 runs past the end of the object (in class TBtree)"
        );
        // Behind a pointer whose byte count ends inside it: its own byte
        // count, which the buffer holds, runs past the pointer's.
        let mut tagged = (0x4000_0000_u32 | (4 + 7 + 10)).to_be_bytes().to_vec();
        tagged.extend_from_slice(&0xffff_ffff_u32.to_be_bytes());
        tagged.extend_from_slice(b"TBtree\0");
        tagged.extend_from_slice(&btree);
        let mut decoder = Decoder::new(&set, builtin(), OnMismatch::Fail);
        let behind = decoder
            .object_any(&mut RBuffer::new(&tagged, 0))
            .expect_err("past the pointer's end");
        assert_eq!(
            behind.to_string(),
            "byte count 49 runs past the end of the object (in class TBtree)"
        );
        // One whose byte count leaves no room for its version.
        let mut short = counted(&[0]);
        short.extend_from_slice(&[0; 64]);
        let (v, ..) = read(&Decoders::new(), &set, OnMismatch::Fail, &short, "TBtree");
        assert_eq!(
            v.expect_err("short").to_string(),
            "byte count 1 runs past the end of the object (in class TBtree)"
        );
        // A `TBtree` without a byte count is not read.
        let (v, ..) = read(&Decoders::new(), &set, OnMismatch::Fail, &[0; 12], "TBtree");
        assert_eq!(v.expect_err("no byte count").kind(), ErrorKind::Unsupported);
    }

    /// `TCanvas` at versions 8, 3, 2 and 1: what each reads after the
    /// window's place.
    #[test]
    fn canvases_of_each_version() {
        let set = empties(&[("TPad", 13), ("TAttCanvas", 1)]);
        let canvas = |version: i16| {
            let mut body = framed(13, &[]); // the TPad
            body.extend_from_slice(&[0]); // fDISPLAY
            body.extend_from_slice(&1_i32.to_be_bytes());
            body.push(1); // fRetained
            for s in [1.0_f32, 2.0, 3.0, 4.0] {
                body.extend_from_slice(&s.to_be_bytes());
            }
            body.extend_from_slice(&be(&[&5_i32.to_be_bytes(), &6_i32.to_be_bytes()]));
            if version > 2 {
                body.extend_from_slice(&be(&[&7_u32.to_be_bytes(), &8_u32.to_be_bytes()]));
            }
            body.extend_from_slice(&be(&[&296_u32.to_be_bytes(), &172_u32.to_be_bytes()]));
            body.extend(framed(1, &[])); // fCatt
            body.extend_from_slice(&[0, 1, 0, 2, 0]); // two flags, the colour, fBatch
            if version >= 2 {
                body.push(1); // kShowEventStatus
                if version > 3 {
                    body.push(0); // kAutoExec
                }
                body.push(1); // kMenuBar
            }
            builtin_read(&set, &framed(version, &body), "TCanvas")
        };
        for version in [8, 3, 2, 1] {
            let c = canvas(version);
            let get = |m: &str| c.get(m).and_then(Value::as_i64);
            assert_eq!(
                (get("fCw"), get("fCh")),
                (Some(296), Some(172)),
                "{version}"
            );
            assert_eq!(get("fDoubleBuffer"), Some(1));
            assert_eq!(c.f64("fYsizeReal").expect("size"), 4.0);
            assert_eq!(get("fWindowTopY"), Some(6));
            assert_eq!(get("fHighLightColor"), Some(2));
            let window = (get("fWindowWidth"), get("fWindowHeight"));
            assert_eq!(
                window,
                if version > 2 {
                    (Some(7), Some(8))
                } else {
                    (None, None)
                }
            );
            assert_eq!(c.get("kAutoExec").is_some(), version > 3);
            assert_eq!(c.get("kMenuBar").is_some(), version >= 2);
        }
    }

    /// `RooRealVar` at versions 1, 3 and 4.
    #[test]
    fn real_vars_of_each_version() {
        let set = empties(&[("RooAbsRealLValue", 1), ("RooRealVarSharedProperties", 2)]);
        let var = |version: i16| {
            let mut body = framed(1, &[]); // the RooAbsRealLValue
            if version == 1 {
                body.extend(be(&[
                    &0.0_f64.to_be_bytes(),
                    &10.0_f64.to_be_bytes(),
                    &5_i32.to_be_bytes(),
                ]));
            }
            for e in [0.25_f64, -0.5, 0.75] {
                body.extend_from_slice(&e.to_be_bytes());
            }
            if version >= 2 {
                body.extend_from_slice(&[0; 4]); // a null binning
            }
            if version == 3 {
                body.extend_from_slice(&[0; 4]); // null properties
            } else if version >= 4 {
                body.extend(framed(2, &[]));
            }
            builtin_read(&set, &framed(version, &body), "RooRealVar")
        };
        for version in [1, 2, 3, 4] {
            let v = var(version);
            let errors = ["_error", "_asymErrLo", "_asymErrHi"].map(|m| v.f64(m).expect(m));
            assert_eq!(errors, [0.25, -0.5, 0.75], "{version}");
            if version == 1 {
                let range = ["fitMin", "fitMax", "fitBins"].map(|m| v.f64(m).expect(m));
                assert_eq!(range, [0.0, 10.0, 5.0]);
            } else {
                assert!(v.get("fitBins").is_none());
            }
            assert_eq!(v.get("_binning").is_some(), version >= 2);
            assert_eq!(v.get("_sharedProp").is_some(), version >= 3);
        }
    }

    /// `RooLinkedList` at versions 1 and 3: a version without a byte count.
    #[test]
    fn linked_lists_of_each_version() {
        let set = none();
        for version in [1_i16, 3] {
            let mut bytes = version.to_be_bytes().to_vec();
            bytes.extend_from_slice(&[0, 1, 0, 0, 0, 0, 3, 0, 0, 0]); // TObject
            bytes.extend_from_slice(&2_i32.to_be_bytes());
            bytes.extend_from_slice(&[0; 8]); // two null pointers
            if version > 1 {
                bytes.extend_from_slice(&[1, b'n']);
            }
            let l = builtin_read(&set, &bytes, "RooLinkedList");
            assert_eq!(
                l.get("_list").and_then(Value::as_list).map(<[_]>::len),
                Some(2)
            );
            let name = l.get("_name").and_then(Value::as_str);
            assert_eq!(name, (version > 1).then_some("n"));
        }
    }

    #[test]
    fn code_repositories_and_ref_arrays() {
        let set = none();
        let mut body = 1_i32.to_be_bytes().to_vec();
        body.extend_from_slice(&[1, b'A', 1, b'h', 1, b'f', 1, b'c']);
        body.extend_from_slice(&0_i32.to_be_bytes());
        body.extend_from_slice(&1_i32.to_be_bytes());
        body.extend_from_slice(&[1, b'E', 1, b'n', 1, b'f']);
        let repo = builtin_read(&set, &framed(2, &body), "RooWorkspace::CodeRepo");
        let first = |m: &str| {
            let items = repo.get(m).and_then(Value::as_list).expect(m);
            assert_eq!(items.len(), 1, "{m}");
            items[0].as_object().expect(m).clone()
        };
        let text = |o: &DynObject, m: &str| o.get(m).and_then(Value::as_str).map(str::to_owned);
        let files = first("_fmap");
        let got = ["name", "_hext", "_hfile", "_cxxfile"].map(|m| text(&files, m));
        assert_eq!(got, ["A", "h", "f", "c"].map(|t| Some(t.to_owned())));
        let extra = first("_ehmap");
        let got = ["name", "_hname", "_hfile"].map(|m| text(&extra, m));
        assert_eq!(got, ["E", "n", "f"].map(|t| Some(t.to_owned())));
        let relations = repo.get("_c2fmap").and_then(Value::as_list);
        assert_eq!(relations.map(<[_]>::len), Some(0));
        // A `TRefArray` of no objects, inside.
        let mut refs = 1_i16.to_be_bytes().to_vec();
        refs.extend_from_slice(&[0, 1, 0, 0, 0, 0, 3, 0, 0, 0, 0]);
        refs.extend_from_slice(&be(&[
            &0_i32.to_be_bytes(),
            &0_i32.to_be_bytes(),
            &0_u16.to_be_bytes(),
        ]));
        let array = builtin_read(&set, &framed(1, &counted(&refs)), "RooRefArray");
        assert_eq!(array.bases()[0].class(), "TRefArray");
    }

    /// An object a decoder read cannot be written, nor one holding it; one
    /// with a `TQObject` base, which no decoder reads, can.
    #[test]
    fn decoded_objects_are_not_written() {
        let set = none();
        let time = builtin_read(&set, &framed(2, &1234_i64.to_be_bytes()), "TTime");
        assert!(time.is_decoded());
        let holder_info = StreamerInfo::new_class(
            9,
            "Holder",
            1,
            vec![StreamerElement::new_base("TTime", 2, "")],
            |_, _| None,
        );
        let quiet_info = StreamerInfo::new_class(
            9,
            "Quiet",
            1,
            vec![
                StreamerElement::new_base("TQObject", 1, ""),
                StreamerElement::new_scalar("fN", crate::streamer::Scalar::I32),
            ],
            |_, _| None,
        );
        let set = Arc::new(StreamerSet::new(vec![holder_info, quiet_info]));
        let write = |o: &DynObject| {
            let mut w = crate::core::buffer::WBuffer::new();
            crate::streamer::Encoder::new(builtin())
                .described_by(&set)
                .top(&mut w, o)
                .map(|()| w.into_inner())
        };
        let mut holder = DynObject::with_version("Holder", 1).with_base(time.clone());
        holder.set_source(Arc::clone(&set));
        for o in [&time, &holder] {
            let e = write(o).expect_err("read by a decoder");
            assert_eq!(e.kind(), ErrorKind::Unsupported);
            assert!(e.to_string().contains("copy_from"), "{e}");
        }
        // A `TQObject` base: no bytes, read and written.
        let quiet_bytes = framed(1, &7_i32.to_be_bytes());
        let (v, left, _) = read(
            &Decoders::new(),
            &set,
            OnMismatch::Fail,
            &quiet_bytes,
            "Quiet",
        );
        let mut quiet = match v {
            Ok(Value::Object(o)) => *o,
            other => unreachable!("{other:?}"),
        };
        assert_eq!(left, 0);
        assert!(!quiet.is_decoded() && !quiet.bases()[0].is_decoded());
        quiet.set("fN", 8_i32);
        quiet.set_source(Arc::clone(&set));
        let written = write(&quiet).expect("written");
        assert!(written.ends_with(&8_i32.to_be_bytes()));
    }

    /// A decoder of a class without a header that fails after reading: the
    /// object's end is not known, so it is not kept.
    #[test]
    fn failures_without_a_header_are_errors() {
        let s = Decoders::new().register("Point", |r| {
            r.skip(2)?;
            Err(Error::unsupported("no"))
        });
        let el = StreamerElement::new_object("p", "Point", 0, false);
        // Bytes that look like a byte count.
        let bytes = [0x40, 0, 0, 4, 0, 1, 0, 0];
        let set = none();
        let mut d = Decoder::new(&set, builtin(), OnMismatch::Fail).decoders(&s);
        let e = d
            .member(&mut RBuffer::new(&bytes, 0), &el)
            .expect_err("not kept");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
    }

    /// A header whose byte count runs past the end of the member the
    /// object is in.
    #[test]
    fn headers_past_their_member_are_malformed() {
        let s = Decoders::new().register("Point", point);
        let el = StreamerElement::new_streamed("p", "Point");
        let bytes = framed(1, &[0x40, 0, 0, 0x20, 0, 1, 0, 0]);
        let set = none();
        let mut d = Decoder::new(&set, builtin(), OnMismatch::Fail).decoders(&s);
        let e = d
            .member(&mut RBuffer::new(&bytes, 0), &el)
            .expect_err("past the member");
        assert_eq!(e.kind(), ErrorKind::Malformed);
    }

    /// A decoder sees whether a header has a byte count, and reads a
    /// `bool` as ROOT writes it, a byte not 0.
    #[test]
    fn headers_say_whether_they_have_a_byte_count() {
        let s = Decoders::new().register("Flag", |r| {
            let h = r.read_header()?;
            let flag = r.read_bool()?;
            r.finish(h)?;
            Ok(Value::from(vec![h.has_byte_count(), flag]))
        });
        let read = |bytes: &[u8]| {
            let (v, left, diagnostics) = read(&s, &none(), OnMismatch::Fail, bytes, "Flag");
            assert_eq!((left, diagnostics), (0, 0));
            v.expect("read")
        };
        assert_eq!(read(&framed(1, &[1])), Value::from(vec![true, true]));
        assert_eq!(read(&[0, 1, 0]), Value::from(vec![false, false]));
    }

    /// The header an object starts with, checked by its decoder, is not
    /// checked again when it returns: what the decoder reads after it is
    /// its own.
    #[test]
    fn a_first_header_checked_is_not_checked_again() {
        let s = Decoders::new().register("Point", |r| {
            let h = r.read_header()?;
            let x = r.read_f32()?;
            r.finish(h)?;
            Ok(Value::from(vec![x, r.read_f32()?]))
        });
        let mut bytes = framed(1, &1.5_f32.to_be_bytes());
        bytes.extend_from_slice(&2.5_f32.to_be_bytes());
        let (v, left, diagnostics) = read(&s, &none(), OnMismatch::Fail, &bytes, "Point");
        assert_eq!(
            (v.expect("read"), left, diagnostics),
            (Value::from(vec![1.5_f32, 2.5]), 0, 0)
        );
    }

    /// A member of a streamer of its own (kStreamer) that is a pointer is
    /// kept, not read by a decoder registered under its type's name.
    #[test]
    fn pointers_of_a_streamer_of_their_own_are_kept() {
        let s = Decoders::new().register("Point*", point);
        let el = StreamerElement::new_streamed("p", "Point*");
        let bytes = framed(1, &point_bytes(1, 1.0, 2.0));
        let set = none();
        let mut d = Decoder::new(&set, builtin(), OnMismatch::Fail).decoders(&s);
        let v = d.member(&mut RBuffer::new(&bytes, 0), &el).expect("kept");
        assert!(
            matches!(v, Value::Opaque { ref class, .. } if class == "Point*"),
            "{v:?}"
        );
    }

    /// A `RooAbsBinning` of version 1 has a `TObject` where later ones
    /// have a `TNamed`.
    #[test]
    fn old_binnings_start_with_an_object() {
        let set = empties(&[("RooPrintable", 1)]);
        let mut body = vec![0, 1, 0, 0, 0, 0, 3, 0, 0, 0]; // TObject
        body.extend(framed(1, &[])); // RooPrintable
        let o = builtin_read(&set, &framed(1, &body), "RooAbsBinning");
        let bases: Vec<&str> = o.bases().iter().map(DynObject::class).collect();
        assert_eq!(bases, ["TObject", "RooPrintable"]);
    }
}
