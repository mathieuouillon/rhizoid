//! The dynamic decoder: any class, interpreted from its description.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::core::buffer::RBuffer;
use crate::core::error::{Context, Diagnostic, DiagnosticKind, Error, ErrorKind, Result};

use super::encode::{REFERENCE, is_shared};
use super::frame::{
    self, ClassMap, MEMBER_WISE, OnMismatch, Tag, read_header, read_tag, read_tobject,
};
use super::info::{ElementKind, Packing, Scalar, StreamerElement, StreamerInfo, StreamerSet};
use super::value::{Array, DynObject, Value};

/// Objects and collections nested deeper than this are refused (untrusted
/// input).
const MAX_DEPTH: u32 = 64;
/// The bytes an object may decode to, copies of the objects referred to
/// included: this, and as much for each byte of it.
const DECODED: usize = 64 << 20;
const DECODED_PER_BYTE: usize = 64;
/// The most values room is made for at once, before they are read.
const ROOM: usize = 4096;
/// The most irregularities recorded; the first ones say what is wrong.
pub(crate) const MAX_DIAGNOSTICS: usize = 256;

#[cold]
fn too_deep(what: &str) -> Error {
    Error::new(
        ErrorKind::LimitExceeded,
        format!("{what} nested more than {MAX_DEPTH} deep"),
    )
}

/// What a copy of a value takes: about how many bytes, and how deep its
/// objects nest.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Weight {
    pub(crate) bytes: usize,
    height: u32,
}

pub(crate) fn weight(v: &Value) -> Weight {
    fn add(into: &mut Weight, w: Weight, deeper: u32) {
        into.bytes = into.bytes.saturating_add(w.bytes);
        into.height = into.height.max(w.height + deeper);
    }
    fn object(o: &DynObject) -> Weight {
        let mut w = Weight {
            bytes: size_of::<DynObject>() + o.class().len(),
            height: 1,
        };
        for b in o.bases() {
            add(&mut w, object(b), 1);
        }
        for (name, v) in o.own_members() {
            add(&mut w, weight(v), 1);
            w.bytes = w.bytes.saturating_add(name.len() + size_of::<String>());
        }
        w
    }
    let mut w = Weight {
        bytes: size_of::<Value>(),
        height: 0,
    };
    match v {
        Value::Object(o) => add(&mut w, object(o), 0),
        Value::List(items) => {
            for i in items {
                add(&mut w, weight(i), u32::from(matches!(i, Value::List(_))));
            }
        }
        // Eight bytes a value, the widest.
        Value::Array(a) => w.bytes = w.bytes.saturating_add(8 * a.len()),
        Value::String(s) => w.bytes = w.bytes.saturating_add(s.len()),
        Value::Opaque { class, bytes } => {
            w.bytes = w.bytes.saturating_add(class.len() + bytes.len());
        }
        _ => {}
    }
    w
}

/// Classes whose hand-written streamers this version does not implement.
/// Their objects are kept as [`Value::Opaque`] when they have a byte count.
const NOT_IMPLEMENTED: &[&str] = &[
    "TClonesArray",
    "TRefArray",
    "TBits",
    "TExMap",
    "TProcessID",
    "TProcessUUID",
    "TDirectory",
    "TDirectoryFile",
    "TBasket",
];

/// The class of a `TArray*`, by element type.
pub(crate) fn tarray_scalar(class: &str) -> Option<Scalar> {
    Some(match class {
        "TArrayC" => Scalar::I8,
        "TArrayS" => Scalar::I16,
        "TArrayI" => Scalar::I32,
        "TArrayL" | "TArrayL64" => Scalar::I64,
        "TArrayF" => Scalar::F32,
        "TArrayD" => Scalar::F64,
        _ => return None,
    })
}

pub(crate) fn is_not_implemented(class: &str) -> bool {
    NOT_IMPLEMENTED.contains(&class)
}

/// Classes the decoder reads by hand but the encoder cannot write.
pub(crate) fn is_not_writable(class: &str) -> bool {
    is_not_implemented(class) || matches!(class, "TRef" | "TMap")
}

/// Decodes objects of one key.
pub(crate) struct Decoder<'s> {
    file: &'s StreamerSet,
    builtin: &'s StreamerSet,
    classes: ClassMap,
    /// The objects decoded, by position, for references to them.
    objects: HashMap<u32, (Value, Weight)>,
    /// The bytes decoded to, copies included, and the most allowed.
    spent: usize,
    budget: usize,
    /// Objects being decoded, by position: their class.
    pending: HashMap<u32, String>,
    /// Those of them referred to from inside themselves.
    referenced: HashSet<u32>,
    on_mismatch: OnMismatch,
    diagnostics: Vec<Diagnostic>,
    depth: u32,
    /// A counted array whose places in the buffer are noted, and those
    /// places.
    watch: Option<&'static str>,
    watched: Vec<Watched>,
}

/// Where a watched array was read from.
#[derive(Copy, Clone, Debug, PartialEq)]
pub(crate) struct Watched {
    /// Where its first value is in the buffer.
    pub(crate) at: usize,
    /// How many values it has.
    pub(crate) len: usize,
    pub(crate) scalar: Scalar,
}

impl<'s> Decoder<'s> {
    pub(crate) fn new(
        file: &'s StreamerSet,
        builtin: &'s StreamerSet,
        on_mismatch: OnMismatch,
    ) -> Self {
        Self {
            file,
            builtin,
            classes: ClassMap::default(),
            objects: HashMap::new(),
            spent: 0,
            budget: usize::MAX,
            pending: HashMap::new(),
            referenced: HashSet::new(),
            on_mismatch,
            diagnostics: Vec::new(),
            depth: 0,
            watch: None,
            watched: Vec::new(),
        }
    }

    /// The same decoder, noting where every counted array named `member`
    /// is in the buffer: what moves a file's records needs the places of
    /// the offsets that name them.
    pub(crate) fn watching(mut self, member: &'static str) -> Self {
        self.watch = Some(member);
        self
    }

    /// Where the watched arrays were.
    pub(crate) fn into_watched(self) -> Vec<Watched> {
        self.watched
    }

    /// The same decoder, decoding to at most `bytes`.
    pub(crate) fn within(mut self, bytes: u64) -> Self {
        self.budget = usize::try_from(bytes).unwrap_or(usize::MAX);
        self
    }

    /// The bytes decoded to so far.
    pub(crate) fn spent(&self) -> u64 {
        u64::try_from(self.spent).unwrap_or(u64::MAX)
    }

    pub(crate) fn into_diagnostics(self) -> Vec<Diagnostic> {
        self.diagnostics
    }

    /// The description of `class` at `version`: the file's own, else the
    /// built-in one. Foreign classes (version ≤ 0) take the newest.
    fn info(&self, class: &str, version: i16) -> Option<Arc<StreamerInfo>> {
        let v = i32::from(version);
        self.file
            .get(class, v)
            .or_else(|| self.builtin.get(class, v))
            .or_else(|| {
                (version <= 0).then(|| {
                    self.file
                        .latest(class)
                        .or_else(|| self.builtin.latest(class))
                })?
            })
            .cloned()
    }

    /// Counts what is decoded, about `bytes` of it: a value of one byte
    /// takes tens in memory, with a class and member names as long as the
    /// file makes them; and references resolve to copies, so that a list
    /// that refers many times to one that does too would expand without
    /// bound.
    fn spend(&mut self, r: &RBuffer<'_>, bytes: usize) -> Result<()> {
        self.spent = self.spent.saturating_add(bytes);
        let most = DECODED.saturating_add(r.len().saturating_mul(DECODED_PER_BYTE));
        if self.spent > most.min(self.budget) {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                "objects expand too far",
            ));
        }
        Ok(())
    }

    /// Counts an object, its class's name included.
    fn spend_object(&mut self, r: &RBuffer<'_>, class: &str) -> Result<()> {
        self.spend(r, size_of::<DynObject>() + class.len())
    }

    fn note(&mut self, r: &RBuffer<'_>, message: String) {
        if self.diagnostics.len() >= MAX_DIAGNOSTICS {
            return;
        }
        self.diagnostics.push(Diagnostic::new(
            DiagnosticKind::Irregular,
            message,
            r.file_offset(),
        ));
    }

    /// An object of a known class, streamed by its class's streamer (the
    /// object of a key, a base, an embedded member).
    pub(crate) fn object(&mut self, r: &mut RBuffer<'_>, class: &str) -> Result<DynObject> {
        if self.depth >= MAX_DEPTH {
            return Err(too_deep("objects"));
        }
        self.spend_object(r, class)?;
        self.depth += 1;
        let out = self.object_inner(r, class);
        self.depth -= 1;
        out.map_err(|e| {
            if e.context().any(|c| matches!(c, Context::Class(_))) {
                e
            } else {
                e.with_context(Context::Class(class.to_owned()))
            }
        })
    }

    fn object_inner(&mut self, r: &mut RBuffer<'_>, class: &str) -> Result<DynObject> {
        if let Some(obj) = self.hand_written(r, class)? {
            return Ok(obj);
        }
        if is_not_implemented(class) {
            return Err(Error::new(
                ErrorKind::Unsupported,
                format!(
                    "class {class} has a hand-written streamer this version does not implement"
                ),
            ));
        }
        let h = read_header(r)?;
        let info = self.info(class, h.version).ok_or_else(|| {
            Error::new(
                ErrorKind::Unsupported,
                format!("no description of class {class} version {}", h.version),
            )
        })?;
        let mut obj = DynObject::with_version(class, h.version);
        for el in info.elements() {
            self.element(r, el, &mut obj)?;
        }
        frame::finish(r, h.end, class, self.on_mismatch, &mut self.diagnostics)?;
        Ok(obj)
    }

    /// The members of an object of `class` at `version`, without the
    /// object's header: how a `TTree` stores a whole unsplit object per
    /// entry (`FillLeavesMember`).
    pub(crate) fn object_members(
        &mut self,
        r: &mut RBuffer<'_>,
        class: &str,
        version: i16,
    ) -> Result<DynObject> {
        let info = self.info(class, version).ok_or_else(|| {
            Error::new(
                ErrorKind::Unsupported,
                format!("no description of class {class} version {version}"),
            )
        })?;
        self.spend_object(r, class)?;
        let mut obj = DynObject::with_version(class, version);
        for el in info.elements() {
            self.element(r, el, &mut obj)
                .map_err(|e| e.with_context(Context::Class(class.to_owned())))?;
        }
        Ok(obj)
    }

    /// [`object`](Self::object) as a value, falling back to
    /// [`Value::Opaque`] for undecodable objects that carry a byte count.
    fn object_value(&mut self, r: &mut RBuffer<'_>, class: &str) -> Result<Value> {
        let start = r.position();
        match self.object(r, class) {
            Ok(o) => Ok(Value::Object(Box::new(o))),
            Err(e) if e.kind() == ErrorKind::Unsupported => {
                r.seek(start)?;
                let Some(end) = read_header(r)?.end else {
                    return Err(e);
                };
                r.seek(end)?;
                self.spend(r, class.len())?;
                self.note(r, format!("kept an object of class {class} undecoded: {e}"));
                Ok(Value::Opaque {
                    class: class.to_owned(),
                    bytes: r.since(start).to_vec(),
                })
            }
            Err(e) => Err(e),
        }
    }

    /// A pointed-to object, behind a class tag (`ReadObjectAny`).
    pub(crate) fn object_any(&mut self, r: &mut RBuffer<'_>) -> Result<Value> {
        match read_tag(r, &mut self.classes)? {
            Tag::Null => Ok(Value::Null),
            Tag::Ref(at) => {
                if let Some((v, w)) = self.objects.get(&at) {
                    let w = *w;
                    if self.depth + w.height > MAX_DEPTH {
                        return Err(too_deep("objects"));
                    }
                    let v = v.clone();
                    self.spend(r, w.bytes)?;
                    return Ok(v);
                }
                // An object referring to one it is part of (a split
                // collection's member to the collection, by
                // `fBranchCount`): a reference by name, as written, once
                // that object's name is known.
                if let Some(class) = self.pending.get(&at).filter(|c| is_shared(c)) {
                    self.referenced.insert(at);
                    return Ok(Value::Opaque {
                        class: format!("{REFERENCE}{class}"),
                        bytes: placeholder(at),
                    });
                }
                self.note(
                    r,
                    format!("reference to an unknown object ({at}) read as null"),
                );
                Ok(Value::Null)
            }
            Tag::Object {
                class,
                position,
                end,
            } => {
                let start = r.position();
                self.pending.insert(position, class.clone());
                let decoded = self.object(r, &class);
                self.pending.remove(&position);
                let v = match (decoded, end) {
                    (Ok(o), _) => Value::Object(Box::new(o)),
                    // Skip by the tag's byte count: some hand-written
                    // streamers (TBasket) write no header of their own.
                    (Err(e), Some(end)) if e.kind() == ErrorKind::Unsupported => {
                        r.seek(end)?;
                        self.note(r, format!("kept an object of class {class} undecoded: {e}"));
                        Value::Opaque {
                            class: class.clone(),
                            bytes: r.since(start).to_vec(),
                        }
                    }
                    (Err(e), _) => return Err(e),
                };
                frame::finish(r, end, &class, self.on_mismatch, &mut self.diagnostics)?;
                let mut v = v;
                if self.referenced.remove(&position)
                    && let Value::Object(o) = &mut v
                {
                    let name = o.get("fName").and_then(Value::as_str).unwrap_or_default();
                    let name = name.as_bytes().to_vec();
                    name_references(o, &placeholder(position), &name);
                }
                let w = weight(&v);
                self.spend(r, w.bytes)?;
                self.objects.insert(position, (v.clone(), w));
                Ok(v)
            }
        }
    }

    fn element(
        &mut self,
        r: &mut RBuffer<'_>,
        el: &StreamerElement,
        obj: &mut DynObject,
    ) -> Result<()> {
        let name = el.name();
        self.spend(r, size_of::<(String, Value)>() + name.len())?;
        let value = match el.kind() {
            ElementKind::Base { .. } => {
                let base = self.object(r, name)?;
                obj.push_base(base);
                return Ok(());
            }
            ElementKind::Scalar(s) => read_scalar(r, *s)?,
            ElementKind::FixedArray { scalar, len } => {
                let n = usize::try_from(*len).map_err(|_| Error::malformed("array too long"))?;
                Value::Array(read_array(r, *scalar, n)?)
            }
            ElementKind::VarArray { scalar, count } => {
                if r.read_u8()? == 0 {
                    Value::Array(read_array(r, *scalar, 0)?)
                } else {
                    let n = obj.get(count).and_then(Value::as_i64).ok_or_else(|| {
                        Error::malformed(format!("count member {count} of {name} not read"))
                    })?;
                    let n = usize::try_from(n)
                        .map_err(|_| Error::malformed(format!("negative count {count} = {n}")))?;
                    if self.watch == Some(name) {
                        self.watched.push(Watched {
                            at: r.position(),
                            len: n,
                            scalar: *scalar,
                        });
                    }
                    Value::Array(read_array(r, *scalar, n)?)
                }
            }
            ElementKind::Object | ElementKind::ObjectAny => {
                self.object_value(r, el.class_name())?
            }
            ElementKind::ObjectPointer => self.object_any(r)?,
            // A std::string streamed as an STL member (kSTL 300, kStreamer
            // 500) has a byte count and version around it.
            ElementKind::StdString if matches!(el.type_code(), 300 | 500) => {
                let h = read_header(r)?;
                let s = r.read_string()?;
                frame::finish(r, h.end, "string", self.on_mismatch, &mut self.diagnostics)?;
                Value::String(s)
            }
            ElementKind::TString | ElementKind::StdString => Value::String(r.read_string()?),
            ElementKind::CharStar => {
                let n = usize::try_from(r.read_len32("char* length")?)
                    .map_err(|_| Error::malformed("string too long"))?;
                Value::String(String::from_utf8_lossy(r.take(n)?).into_owned())
            }
            ElementKind::Stl {
                container,
                value_type,
            } => {
                // Its type is parsed for every object.
                self.spend(r, value_type.len())?;
                self.stl(r, container, value_type, true)?
            }
            // A custom-streamed member (kStreamer) or a pointer to an STL
            // collection (kSTLp) has a byte count and version around it:
            // keep its bytes.
            ElementKind::Unsupported(code @ (71 | 500)) => {
                let start = r.position();
                let h = read_header(r)?;
                let Some(end) = h.end else {
                    return Err(Error::new(
                        ErrorKind::Unsupported,
                        format!("member {name} (type code {code}) without a byte count"),
                    ));
                };
                r.seek(end)?;
                self.spend(r, el.type_name().len())?;
                self.note(
                    r,
                    format!("kept member {name} ({}) undecoded", el.type_name()),
                );
                Value::Opaque {
                    class: el.type_name().to_owned(),
                    bytes: r.since(start).to_vec(),
                }
            }
            ElementKind::Unsupported(code) => {
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    format!("member {name} has type code {code}, which this version cannot read"),
                ));
            }
        };
        obj.push_member(name, value);
        Ok(())
    }

    /// [`value_of`](Self::value_of) a type by its name.
    #[cfg(any(test, feature = "_fuzz"))]
    pub(crate) fn value_of_type(
        &mut self,
        r: &mut RBuffer<'_>,
        type_name: &str,
        header: bool,
    ) -> Result<Value> {
        self.value_of(r, &CppType::parse(type_name), header)
    }

    /// A value of a C++ type: a scalar, a string, an STL
    /// collection (preceded by its own header when `header` is set), or an
    /// object of a class.
    ///
    /// Collections nested in a vector or set have no header; collections
    /// in a map's keys and values have one (as uproot reads them).
    pub(crate) fn value_of(
        &mut self,
        r: &mut RBuffer<'_>,
        t: &CppType<'_>,
        header: bool,
    ) -> Result<Value> {
        match t {
            CppType::Scalar(s) => read_scalar(r, *s),
            CppType::Text(_) => Ok(Value::String(r.read_string()?)),
            CppType::Template(t) => self.template(r, t, header),
            CppType::Class(class) => self.object_value(r, class),
            CppType::TooDeep => Err(too_deep("collections")),
        }
    }

    /// An STL collection: optional header, then the elements.
    fn stl(
        &mut self,
        r: &mut RBuffer<'_>,
        container: &str,
        args: &str,
        header: bool,
    ) -> Result<Value> {
        self.template(r, &Template::parse(container, args, 0), header)
    }

    fn template(&mut self, r: &mut RBuffer<'_>, t: &Template<'_>, header: bool) -> Result<Value> {
        let (container, args) = (t.container, t.args);
        // Collections nest by their type, which is the file's.
        if self.depth >= MAX_DEPTH {
            return Err(too_deep("collections"));
        }
        let start = r.position();
        let (end, member_wise) = if header {
            let h = read_header(r)?;
            (h.end, h.version & MEMBER_WISE != 0)
        } else {
            (None, false)
        };
        self.depth += 1;
        let body = self.stl_body(r, t, member_wise);
        self.depth -= 1;
        match body {
            Ok(v) => {
                frame::finish(r, end, container, self.on_mismatch, &mut self.diagnostics)?;
                Ok(v)
            }
            Err(e) if e.kind() == ErrorKind::Unsupported => {
                let Some(end) = end else { return Err(e) };
                r.seek(end)?;
                self.spend(r, container.len() + args.len())?;
                let class = format!("{container}<{args}>");
                self.note(r, format!("kept a {class} undecoded: {e}"));
                Ok(Value::Opaque {
                    class,
                    bytes: r.since(start).to_vec(),
                })
            }
            Err(e) => Err(e),
        }
    }

    fn stl_body(
        &mut self,
        r: &mut RBuffer<'_>,
        template: &Template<'_>,
        member_wise: bool,
    ) -> Result<Value> {
        let unsupported = |what: String| Err(Error::new(ErrorKind::Unsupported, what));
        let (container, args) = (template.container, template.args);
        match (container, template.parts.as_slice()) {
            (
                "vector" | "list" | "deque" | "set" | "multiset" | "unordered_set"
                | "unordered_multiset",
                [item],
            ) => {
                if member_wise {
                    return unsupported(format!("member-wise std::{container}<{args}>"));
                }
                let n = usize::try_from(r.read_len32("collection size")?)
                    .map_err(|_| Error::malformed("collection too large"))?;
                if let CppType::Scalar(s) = item {
                    return Ok(Value::Array(read_array(r, *s, n)?));
                }
                // Every element takes at least one byte: bound the allocation.
                let mut items = Vec::with_capacity(n.min(r.remaining()).min(ROOM));
                for _ in 0..n {
                    self.spend(r, size_of::<Value>())?;
                    items.push(self.value_of(r, item, false)?);
                }
                Ok(Value::List(items))
            }
            // A third argument is a comparator: it changes nothing on disk.
            ("map" | "multimap" | "unordered_map" | "unordered_multimap", [key, value, ..]) => {
                // Object-wise (a member of an object, as ROOT writes
                // `TFormula::fParams`): the size, then key, value, key, …
                if !member_wise {
                    let n = usize::try_from(r.read_len32("map size")?)
                        .map_err(|_| Error::malformed("map too large"))?;
                    let mut items = Vec::with_capacity(n.min(r.remaining()).min(ROOM));
                    for _ in 0..n {
                        self.spend(r, 3 * size_of::<Value>())?;
                        let k = self.value_of(r, key, false)?;
                        let v = self.value_of(r, value, false)?;
                        items.push(Value::List(vec![k, v]));
                    }
                    return Ok(Value::List(items));
                }
                // Member-wise (a branch of a tree): all keys, then all
                // values. A column of collections has one 6-byte header, and
                // its elements none (uproot's `AsMap`).
                r.skip(6)?; // the pair class's version and checksum
                let n = usize::try_from(r.read_len32("map size")?)
                    .map_err(|_| Error::malformed("map too large"))?;
                let mut column = |r: &mut RBuffer<'_>, t: &CppType<'_>| -> Result<Vec<Value>> {
                    if t.has_header() {
                        r.skip(6)?;
                    }
                    let mut out = Vec::with_capacity(n.min(r.remaining()).min(ROOM));
                    for _ in 0..n {
                        self.spend(r, 3 * size_of::<Value>())?;
                        out.push(self.value_of(r, t, false)?);
                    }
                    Ok(out)
                };
                let keys = column(r, key)?;
                let values = column(r, value)?;
                Ok(Value::List(
                    keys.into_iter()
                        .zip(values)
                        .map(|(k, v)| Value::List(vec![k, v]))
                        .collect(),
                ))
            }
            // std::bitset<N>: the number of bits, then one byte per bit.
            ("bitset", [_]) => {
                let n = usize::try_from(r.read_len32("bitset size")?)
                    .map_err(|_| Error::malformed("bitset too large"))?;
                Ok(Value::Array(read_array(r, Scalar::Bool, n)?))
            }
            _ => unsupported(format!("std::{container}<{args}>")),
        }
    }

    /// Classes whose streamers ROOT writes by hand.
    fn hand_written(&mut self, r: &mut RBuffer<'_>, class: &str) -> Result<Option<DynObject>> {
        if let Some(s) = tarray_scalar(class) {
            let n = r.read_len32("array length")?;
            let values = read_array(
                r,
                s,
                usize::try_from(n).map_err(|_| Error::malformed("array too long"))?,
            )?;
            let n = i32::try_from(n).map_err(|_| Error::malformed("array too long"))?;
            return Ok(Some(
                DynObject::with_version(class, 1)
                    .with("fN", n)
                    .with("fArray", values),
            ));
        }
        Ok(Some(match class {
            "TObject" => {
                let (unique_id, bits) = read_tobject(r)?;
                DynObject::with_version(class, 1)
                    .with("fUniqueID", unique_id)
                    .with("fBits", bits)
            }
            // TRef: TObject (fUniqueID is the referenced object's id), then
            // the process-ID index.
            "TRef" => {
                let (unique_id, bits) = read_tobject(r)?;
                let pid = r.read_u16()?;
                DynObject::with_version(class, 1)
                    .with_base(
                        DynObject::with_version("TObject", 1)
                            .with("fUniqueID", unique_id)
                            .with("fBits", bits),
                    )
                    .with("fPID", pid)
            }
            "TList" | "THashList" | "TObjArray" => self.collection(r, class)?,
            "TMap" => self.map(r)?,
            _ => return Ok(None),
        }))
    }

    /// `TMap` (`TMap::Streamer`): like a collection, but a key and a value,
    /// both pointers, per entry. Each entry is read as a `[key, value]`
    /// list, as `std::map` entries are.
    fn map(&mut self, r: &mut RBuffer<'_>) -> Result<DynObject> {
        let class = "TMap";
        let h = read_header(r)?;
        let mut obj = DynObject::with_version(class, h.version);
        if h.version > 2 {
            obj.push_base(tobject_base(r)?);
        }
        let name = if h.version > 1 {
            r.read_string()?
        } else {
            String::new()
        };
        let n = usize::try_from(r.read_len32("map size")?)
            .map_err(|_| Error::malformed("map too large"))?;
        // Each entry takes at least eight bytes: bound the allocation.
        let mut items = Vec::with_capacity((n.min(r.remaining() / 8)).min(ROOM));
        for _ in 0..n {
            self.spend(r, 3 * size_of::<Value>())?;
            let key = self.object_any(r)?;
            let value = self.object_any(r)?;
            items.push(Value::List(vec![key, value]));
        }
        frame::finish(r, h.end, class, self.on_mismatch, &mut self.diagnostics)?;
        obj.push_member("fName", Value::String(name));
        obj.push_member("fObjects", Value::List(items));
        Ok(obj)
    }

    /// `TList`, `THashList` and `TObjArray`.
    fn collection(&mut self, r: &mut RBuffer<'_>, class: &str) -> Result<DynObject> {
        let h = read_header(r)?;
        let mut obj = DynObject::with_version(class, h.version);
        if h.version > 2 {
            obj.push_base(tobject_base(r)?);
        }
        let name = if h.version > 1 {
            r.read_string()?
        } else {
            String::new()
        };
        let n = r.read_len32("collection size")?;
        let is_array = class == "TObjArray";
        let lower_bound = if is_array { r.read_i32()? } else { 0 };
        let n = usize::try_from(n).map_err(|_| Error::malformed("collection too large"))?;
        // Each entry takes at least four bytes: bound the allocation.
        let mut items = Vec::with_capacity((n.min(r.remaining() / 4)).min(ROOM));
        let mut options = Vec::new();
        for _ in 0..n {
            self.spend(r, 2 * size_of::<Value>())?;
            items.push(self.object_any(r)?);
            if !is_array && h.version > 4 {
                options.push(Value::String(r.read_string()?));
            }
        }
        frame::finish(r, h.end, class, self.on_mismatch, &mut self.diagnostics)?;
        obj.push_member("fName", Value::String(name));
        if is_array {
            obj.push_member("fLowerBound", Value::I32(lower_bound));
        }
        obj.push_member("fObjects", Value::List(items));
        if options
            .iter()
            .any(|o| o.as_str().is_some_and(|s| !s.is_empty()))
        {
            obj.push_member("fOptions", Value::List(options));
        }
        Ok(obj)
    }
}

/// The `TObject` base of a hand-written collection.
fn tobject_base(r: &mut RBuffer<'_>) -> Result<DynObject> {
    let (unique_id, bits) = read_tobject(r)?;
    Ok(DynObject::with_version("TObject", 1)
        .with("fUniqueID", unique_id)
        .with("fBits", bits))
}

fn read_scalar(r: &mut RBuffer<'_>, s: Scalar) -> Result<Value> {
    Ok(match s {
        Scalar::Bool => Value::Bool(r.read_u8()? != 0),
        Scalar::I8 => Value::I8(r.read_i8()?),
        Scalar::U8 => Value::U8(r.read_u8()?),
        Scalar::I16 => Value::I16(r.read_i16()?),
        Scalar::U16 => Value::U16(r.read_u16()?),
        Scalar::I32 => Value::I32(r.read_i32()?),
        Scalar::U32 => Value::U32(r.read_u32()?),
        Scalar::I64 => Value::I64(r.read_i64()?),
        Scalar::U64 => Value::U64(r.read_u64()?),
        Scalar::F32 => Value::F32(r.read_f32()?),
        Scalar::F64 => Value::F64(r.read_f64()?),
        Scalar::Float16(p) => Value::F32(narrow(read_packed(r, p)?)),
        Scalar::Double32(p) => Value::F64(read_packed(r, p)?),
    })
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "Float16_t is a float in memory"
)]
fn narrow(x: f64) -> f32 {
    x as f32
}

/// `ReadWithFactor` / `ReadWithNbits` / plain float.
pub(super) fn read_packed(r: &mut RBuffer<'_>, p: Packing) -> Result<f64> {
    Ok(match p {
        Packing::None => f64::from(r.read_f32()?),
        Packing::Range { min, factor, .. } => f64::from(r.read_u32()?) / factor + min,
        Packing::Bits(nbits) => {
            let exp = r.read_u8()?;
            let man = u32::from(r.read_u16()?);
            let mut bits = u32::from(exp) << 23;
            bits |= (man & ((1 << (nbits + 1)) - 1)) << (23 - nbits);
            let f = f32::from_bits(bits);
            f64::from(if man & (1 << (nbits + 1)) != 0 { -f } else { f })
        }
    })
}

/// Reads `n` values, checking first that they fit in what is left.
pub(crate) fn read_array(r: &mut RBuffer<'_>, s: Scalar, n: usize) -> Result<Array> {
    let mut a = super::empty_array(s);
    read_array_into(r, s, n, &mut a)?;
    Ok(a)
}

/// [`read_array`], appended to `dst`.
pub(crate) fn read_array_into(
    r: &mut RBuffer<'_>,
    scalar: Scalar,
    n: usize,
    dst: &mut Array,
) -> Result<()> {
    if n.checked_mul(scalar.size())
        .is_none_or(|b| b > r.remaining())
    {
        return Err(Error::new(
            ErrorKind::UnexpectedEof,
            format!("array of {n} values runs past the end of the object"),
        ));
    }
    // Fixed-size values: taken whole, converted chunk by chunk.
    macro_rules! chunks {
        ($v:expr, $t:ty) => {{
            let bytes = r.take(n * size_of::<$t>())?;
            $v.extend(
                bytes
                    .as_chunks::<{ size_of::<$t>() }>()
                    .0
                    .iter()
                    .map(|c| <$t>::from_be_bytes(*c)),
            );
        }};
    }
    match (scalar, dst) {
        (Scalar::Bool, Array::Bool(v)) => v.extend(r.take(n)?.iter().map(|&b| b != 0)),
        (Scalar::I8, Array::I8(v)) => chunks!(v, i8),
        (Scalar::U8, Array::U8(v)) => v.extend_from_slice(r.take(n)?),
        (Scalar::I16, Array::I16(v)) => chunks!(v, i16),
        (Scalar::U16, Array::U16(v)) => chunks!(v, u16),
        (Scalar::I32, Array::I32(v)) => chunks!(v, i32),
        (Scalar::U32, Array::U32(v)) => chunks!(v, u32),
        (Scalar::I64, Array::I64(v)) => chunks!(v, i64),
        (Scalar::U64, Array::U64(v)) => chunks!(v, u64),
        (Scalar::F32, Array::F32(v)) => chunks!(v, f32),
        (Scalar::F64, Array::F64(v)) => chunks!(v, f64),
        (Scalar::Float16(p), Array::F32(v)) => {
            v.reserve(n);
            for _ in 0..n {
                v.push(narrow(read_packed(r, p)?));
            }
        }
        (Scalar::Double32(p), Array::F64(v)) => {
            v.reserve(n);
            for _ in 0..n {
                v.push(read_packed(r, p)?);
            }
        }
        _ => return Err(Error::malformed("an array of values of another type")),
    }
    Ok(())
}

/// A C++ type by its name, parsed once for all its values: names are as long
/// as the file makes them.
#[derive(Debug)]
pub(crate) enum CppType<'t> {
    Scalar(Scalar),
    /// `std::string` (true) or `TString`.
    Text(bool),
    Template(Template<'t>),
    Class(&'t str),
    /// Nested deeper than collections may be.
    TooDeep,
}

/// `container<args>`.
#[derive(Debug)]
pub(crate) struct Template<'t> {
    container: &'t str,
    args: &'t str,
    parts: Vec<CppType<'t>>,
}

impl<'t> CppType<'t> {
    /// What a collection, not a map, holds.
    pub(crate) fn items(&self) -> Option<&Self> {
        match self {
            Self::Template(t) => match (t.container, t.parts.as_slice()) {
                (
                    "vector" | "list" | "deque" | "set" | "multiset" | "unordered_set"
                    | "unordered_multiset",
                    [item],
                ) => Some(item),
                _ => None,
            },
            _ => None,
        }
    }

    pub(crate) fn parse(name: &'t str) -> Self {
        Self::nested(name, 0)
    }

    fn nested(name: &'t str, depth: u32) -> Self {
        let t = name.trim().trim_start_matches("std::");
        if let Some(s) = Scalar::from_type_name(t) {
            return Self::Scalar(s);
        }
        if matches!(t, "string" | "TString") {
            return Self::Text(t == "string");
        }
        match split_template(t) {
            Some(_) if depth >= MAX_DEPTH => Self::TooDeep,
            Some((container, args)) => Self::Template(Template::parse(container, args, depth)),
            None => Self::Class(t),
        }
    }

    /// Whether a column of it, in a member-wise map, has a header.
    fn has_header(&self) -> bool {
        matches!(self, Self::Text(true) | Self::Template(_) | Self::TooDeep)
    }
}

impl<'t> Template<'t> {
    fn parse(container: &'t str, args: &'t str, depth: u32) -> Self {
        let parts = split_args(args)
            .into_iter()
            .map(|part| CppType::nested(part, depth + 1))
            .collect();
        Self {
            container,
            args,
            parts,
        }
    }
}

/// `vector<int>` → `("vector", "int")`.
pub(crate) fn split_template(t: &str) -> Option<(&str, &str)> {
    let l = t.find('<')?;
    let r = t.rfind('>')?;
    (l < r).then(|| {
        (
            t.get(..l).unwrap_or_default().trim(),
            t.get(l + 1..r).unwrap_or_default().trim(),
        )
    })
}

/// Splits template arguments at top-level commas.
pub(crate) fn split_args(args: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut from) = (0_i32, 0);
    for (i, c) in args.char_indices() {
        match c {
            '<' => depth += 1,
            '>' => depth -= 1,
            ',' if depth == 0 => {
                out.push(args.get(from..i).unwrap_or_default().trim());
                from = i + 1;
            }
            _ => {}
        }
    }
    out.push(args.get(from..).unwrap_or_default().trim());
    out
}

/// What stands for an object's name in a reference to it until its name is
/// known: bytes no name holds.
fn placeholder(position: u32) -> Vec<u8> {
    let mut p = b"\0pending:".to_vec();
    p.extend_from_slice(&position.to_be_bytes());
    p
}

/// Names the references to an object decoded inside it.
fn name_references(obj: &mut DynObject, placeholder: &[u8], name: &[u8]) {
    fn value(v: &mut Value, placeholder: &[u8], name: &[u8]) {
        match v {
            Value::Opaque { class, bytes }
                if class.starts_with(REFERENCE) && bytes.as_slice() == placeholder =>
            {
                *bytes = name.to_vec();
            }
            Value::Object(o) => name_references(o, placeholder, name),
            Value::List(items) => items.iter_mut().for_each(|i| value(i, placeholder, name)),
            _ => {}
        }
    }
    for (_, v) in obj.members_mut() {
        value(v, placeholder, name);
    }
    for b in obj.bases_mut() {
        name_references(b, placeholder, name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_split_at_the_top_level() {
        assert_eq!(
            split_template("vector<vector<int> >"),
            Some(("vector", "vector<int>"))
        );
        assert_eq!(split_args("int,vector<short> "), ["int", "vector<short>"]);
        assert_eq!(
            split_args("map<int,short>, float"),
            ["map<int,short>", "float"]
        );
        assert_eq!(split_template("TLorentzVector"), None);
    }

    /// A class at a version no description has is not decoded with another
    /// version's, unless the version is a foreign class's (0 or less).
    #[test]
    fn only_foreign_classes_take_the_newest_description() {
        let none = StreamerSet::default();
        let d = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail);
        assert!(d.info("TNamed", 1).is_some());
        assert!(d.info("TNamed", 9).is_none());
        assert!(d.info("TNamed", 0).is_some());
        assert!(d.info("TNamed", -1).is_some());
    }

    /// Only the references holding this object's placeholder are named:
    /// not those to other objects, nor opaque bytes that look the same.
    #[test]
    fn references_are_named_by_their_placeholder() {
        let reference = |position| Value::Opaque {
            class: format!("{REFERENCE}TBranchElement"),
            bytes: placeholder(position),
        };
        let mut obj = DynObject::new("Holder")
            .with("mine", reference(7))
            .with("other", reference(8))
            .with(
                "lookalike",
                Value::Opaque {
                    class: "TBits".to_owned(),
                    bytes: placeholder(7),
                },
            )
            .with(
                "nested",
                Value::List(vec![Value::Object(Box::new(
                    DynObject::new("Inner").with("mine", reference(7)),
                ))]),
            )
            .with_base(DynObject::new("Base").with("mine", reference(7)));
        name_references(&mut obj, &placeholder(7), b"branch");
        let bytes = |v: Option<&Value>| match v {
            Some(Value::Opaque { bytes, .. }) => bytes.clone(),
            other => unreachable!("{other:?}"),
        };
        assert_eq!(bytes(obj.get("mine")), b"branch");
        assert_eq!(bytes(obj.get("other")), placeholder(8));
        assert_eq!(bytes(obj.get("lookalike")), placeholder(7));
        let nested = obj.get("nested").and_then(Value::as_list).expect("list");
        let inner = nested.first().and_then(Value::as_object).expect("object");
        assert_eq!(bytes(inner.get("mine")), b"branch");
        assert_eq!(
            bytes(obj.base("Base").and_then(|b| b.get("mine"))),
            b"branch"
        );
        assert_ne!(placeholder(7), placeholder(8));
    }

    /// A `TNamed` with a byte count whose name runs past its end.
    fn broken_tnamed() -> Vec<u8> {
        let mut b = 0x4000_000F_u32.to_be_bytes().to_vec();
        b.extend_from_slice(&1_u16.to_be_bytes()); // TNamed version
        b.extend_from_slice(&1_u16.to_be_bytes()); // TObject version
        b.extend_from_slice(&[0; 8]); // fUniqueID, fBits
        b.extend_from_slice(&[200, b'a', b'b']); // fName: 200 bytes, 2 there
        b
    }

    /// Only objects that cannot be decoded (`Unsupported`) are kept as
    /// bytes: damaged ones are errors, behind a class tag, in place or in
    /// a collection.
    #[test]
    fn damaged_objects_are_errors_not_opaque() {
        let none = StreamerSet::default();
        let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail);
        let named = broken_tnamed();
        let e = d
            .object_value(&mut RBuffer::new(&named, 0), "TNamed")
            .expect_err("in place");
        assert_ne!(e.kind(), ErrorKind::Unsupported, "{e}");

        // Byte count: the tag, the class name and the object (4 + 7 + 19).
        let mut tagged = 0x4000_001E_u32.to_be_bytes().to_vec();
        tagged.extend_from_slice(&0xFFFF_FFFF_u32.to_be_bytes()); // new class
        tagged.extend_from_slice(b"TNamed\0");
        tagged.extend_from_slice(&named);
        let e = d
            .object_any(&mut RBuffer::new(&tagged, 0))
            .expect_err("tagged");
        assert_ne!(e.kind(), ErrorKind::Unsupported, "{e}");

        // vector<int> of 5 elements, 2 there.
        let mut v = 0x4000_000E_u32.to_be_bytes().to_vec();
        v.extend_from_slice(&6_u16.to_be_bytes());
        v.extend_from_slice(&5_i32.to_be_bytes());
        v.extend_from_slice(&[0; 8]);
        let e = d
            .stl(&mut RBuffer::new(&v, 0), "vector", "int", true)
            .expect_err("vector");
        assert_ne!(e.kind(), ErrorKind::Unsupported, "{e}");
    }

    /// What values take: their own size, the names of their classes and
    /// members, and what they hold.
    #[test]
    fn values_weigh_what_they_hold() {
        let value = size_of::<Value>();
        let object = size_of::<DynObject>();
        let bytes = |v: &Value| weight(v).bytes;
        assert_eq!(bytes(&Value::I8(1)), value);
        assert_eq!(bytes(&Value::String("four".to_owned())), value + 4);
        assert_eq!(bytes(&Value::Array(Array::U8(vec![0; 5]))), value + 40);
        let opaque = Value::Opaque {
            class: "Class".to_owned(),
            bytes: vec![0; 7],
        };
        assert_eq!(bytes(&opaque), value + 5 + 7);
        let list = Value::List(vec![Value::Null, Value::String("ab".to_owned())]);
        assert_eq!(bytes(&list), 3 * value + 2);
        let member = |name: &str| size_of::<String>() + name.len() + value;
        let o = DynObject::new("Class").with("x", 1).with("three", 2);
        let one = object + 5 + member("x") + member("three");
        let boxed = |o: DynObject| Value::Object(Box::new(o));
        assert_eq!(bytes(&boxed(o.clone())), value + one);
        let derived = DynObject::new("Dd").with_base(o);
        assert_eq!(bytes(&boxed(derived.clone())), value + object + 2 + one);
        // How deep the objects, and the lists in lists, nest.
        let height = |v: &Value| weight(v).height;
        assert_eq!(height(&Value::Null), 0);
        assert_eq!(height(&boxed(DynObject::new("A"))), 1);
        assert_eq!(height(&boxed(derived.clone())), 2);
        let holder = DynObject::new("H").with("d", derived);
        assert_eq!(height(&boxed(holder)), 3);
        assert_eq!(height(&list), 0);
        assert_eq!(height(&Value::List(vec![list])), 1);
    }

    /// What each kind of value is counted as, to the byte.
    #[test]
    fn what_is_decoded_is_counted() {
        let value = size_of::<Value>();
        let object = size_of::<DynObject>();
        let member = size_of::<(String, Value)>();
        let elements = vec![
            StreamerElement::new_scalar("fX", Scalar::I8),
            StreamerElement::new_vector("fLong", "int", 3),
        ];
        let info = StreamerInfo::new_class(9, "Class", 1, elements, |_, _| None);
        let set = StreamerSet::new(vec![info]);
        let decoder = || Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
        let typed = |t: &str, header: bool, bytes: &[u8]| {
            let mut d = decoder();
            let mut r = RBuffer::new(bytes, 0);
            d.value_of_type(&mut r, t, header).expect(t);
            assert_eq!(r.remaining(), 0, "{t}");
            d.spent
        };
        assert_eq!(typed("int", false, &[0; 4]), 0);
        assert_eq!(
            typed("vector<string>", false, &[0, 0, 0, 2, 0, 0]),
            2 * value
        );
        // A map: each entry is a list of a key and a value.
        let two = [0, 0, 0, 2, 1, 2, 3, 4];
        assert_eq!(typed("map<char,char>", false, &two), 6 * value);
        // Member by member: a key, or a value, and half of its entry.
        let mut by_member = vec![0x40, 0, 0, 16, 0x40, 9, 0, 0, 0, 0, 0, 0];
        by_member.extend_from_slice(&two);
        assert_eq!(typed("map<char,char>", true, &by_member), 12 * value);
        // What is not read is kept, under its name.
        let kept = [0x40, 0, 0, 3, 0, 9, 7];
        assert_eq!(typed("tuple<int>", true, &kept), 5 + 3);
        // An object: its class, and its members by name.
        let mut d = decoder();
        let bytes = [0, 1, 7, 0x40, 0, 0, 6, 0, 9, 0, 0, 0, 0];
        d.object(&mut RBuffer::new(&bytes, 0), "Class")
            .expect("object");
        let int = 3; // the name of the vector's type
        assert_eq!(d.spent, object + 5 + (member + 2) + (member + 5) + int);
        // Lists: each item, and the option of its link. Maps: two items and
        // their list.
        let mut list = vec![0x40, 0, 0, 0, 0, 5, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        list.extend_from_slice(&[0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        list[3] = u8::try_from(list.len() - 4).expect("short");
        let mut d = decoder();
        d.object(&mut RBuffer::new(&list, 0), "TList")
            .expect("list");
        assert_eq!(d.spent, object + 5 + 2 * 2 * value);
        let mut map = vec![0x40, 0, 0, 0, 0, 3, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        map.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0]);
        map[3] = u8::try_from(map.len() - 4).expect("short");
        let mut d = decoder();
        d.object(&mut RBuffer::new(&map, 0), "TMap").expect("map");
        assert_eq!(d.spent, object + 4 + 3 * value);
    }

    /// An object referred to nests where it is: no deeper than any other.
    #[test]
    fn references_nest_where_they_are() {
        let none = StreamerSet::default();
        let refer = |depth: u32, height: u32| {
            let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail);
            d.depth = depth;
            d.objects
                .insert(9, (Value::I8(1), Weight { bytes: 3, height }));
            let v = d.object_any(&mut RBuffer::new(&[0, 0, 0, 9], 0));
            v.map(|v| (v, d.spent))
        };
        for (depth, height) in [(60, 4), (4, 60), (0, MAX_DEPTH), (MAX_DEPTH, 0)] {
            assert_eq!(refer(depth, height).expect("as deep"), (Value::I8(1), 3));
        }
        for (depth, height) in [(60, 5), (61, 4), (0, MAX_DEPTH + 1)] {
            let e = refer(depth, height).expect_err("deeper");
            assert_eq!(e.kind(), ErrorKind::LimitExceeded, "{e}");
        }
    }

    /// Irregularities are recorded up to a number: the first say enough.
    #[test]
    fn few_diagnostics_are_kept() {
        let none = StreamerSet::default();
        let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail);
        for i in 0..MAX_DIAGNOSTICS + 10 {
            d.note(&RBuffer::new(&[], 0), format!("note {i}"));
        }
        let kept = d.into_diagnostics();
        assert_eq!(kept.len(), MAX_DIAGNOSTICS);
        assert_eq!(kept[0].message(), "note 0");
    }

    /// A type is parsed once, not for each element: a long name and many
    /// elements take time for the one or the other, not both.
    #[test]
    fn long_types_are_parsed_once() {
        let none = StreamerSet::default();
        let long = "int,".repeat(50_000);
        let t = format!("vector<vector<map<{long}int>>>");
        let n = 200_000_u32;
        let mut bytes = n.to_be_bytes().to_vec();
        bytes.resize(4 + 4 * usize::try_from(n).expect("small"), 0); // empty vectors
        let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail);
        let start = std::time::Instant::now();
        let v = d.value_of_type(&mut RBuffer::new(&bytes, 0), &t, false);
        assert_eq!(
            v.expect("read").as_list().map(<[Value]>::len),
            Some(200_000)
        );
        // 40 GB of names otherwise.
        assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
    }

    /// Objects take their class's name each: a file that makes it long,
    /// and many of them, decodes to a bounded size.
    #[test]
    fn long_class_names_do_not_expand_without_bound() {
        let none = StreamerSet::default();
        let objects = |name: usize, n: u32| {
            let t = format!("vector<{}>", "X".repeat(name));
            let mut bytes = n.to_be_bytes().to_vec();
            for _ in 0..n {
                bytes.extend_from_slice(&[0x40, 0, 0, 2, 0, 1]); // an empty object
            }
            let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail);
            d.value_of_type(&mut RBuffer::new(&bytes, 0), &t, false)
        };
        let e = objects(100_000, 100_000).expect_err("10 GB of names");
        assert_eq!(e.kind(), ErrorKind::LimitExceeded, "{e}");
        assert!(objects(20, 100_000).is_ok());
    }

    /// What a file allows bounds an object, whatever its own size.
    #[test]
    fn objects_decode_within_the_budget() {
        let none = StreamerSet::default();
        let mut bytes = 1000_u32.to_be_bytes().to_vec();
        bytes.extend_from_slice(&[0; 1000]); // empty strings
        let read = |budget: u64| {
            let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail);
            d = d.within(budget);
            d.value_of_type(&mut RBuffer::new(&bytes, 0), "vector<string>", false)
        };
        let needs = u64::try_from(1000 * size_of::<Value>()).expect("small");
        assert!(read(needs).is_ok());
        let e = read(needs - 1).expect_err("one byte short");
        assert_eq!(e.kind(), ErrorKind::LimitExceeded, "{e}");
    }

    /// Collections nested deeper than objects may be are refused: their
    /// type is the file's, and each level recurses.
    #[test]
    fn collections_nested_too_deep_are_refused() {
        let none = StreamerSet::default();
        let one_each = |levels: usize| {
            let t = format!("{}int{}", "vector<".repeat(levels), ">".repeat(levels));
            let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail);
            let bytes: Vec<u8> = (0..=levels).flat_map(|_| 1_i32.to_be_bytes()).collect();
            d.value_of_type(&mut RBuffer::new(&bytes, 0), &t, false)
        };
        let e = one_each(20_000).expect_err("too deep");
        assert_eq!(e.kind(), ErrorKind::LimitExceeded, "{e}");
        let most = usize::try_from(MAX_DEPTH).expect("small");
        assert!(one_each(most).is_ok(), "{:?}", one_each(most));
        assert!(one_each(most + 1).is_err());
    }

    /// A list of lists, each referring `fan` times to the one before.
    fn referring_lists(levels: usize, fan: usize) -> Vec<u8> {
        // A framed list: count, tag, then the object with its own header.
        fn framed(tag: &[u8], items: &[u8], n: usize) -> Vec<u8> {
            let mut o = 5_u16.to_be_bytes().to_vec();
            o.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 0, 0, 0]); // TObject
            o.push(0); // fName
            o.extend_from_slice(&u32::try_from(n).expect("n").to_be_bytes());
            o.extend_from_slice(items);
            let len = |v: &[u8]| (0x4000_0000 | u32::try_from(v.len()).expect("len")).to_be_bytes();
            let mut body = tag.to_vec();
            body.extend_from_slice(&len(&o));
            body.extend_from_slice(&o);
            let mut out = len(&body).to_vec();
            out.extend_from_slice(&body);
            out
        }
        // The outer list's items start after its header.
        let start = 4 + 2 + 10 + 1 + 4;
        let mut items = Vec::new();
        let mut last: Option<u32> = None;
        for level in 0..levels {
            let at = u32::try_from(start + items.len()).expect("position") + 2;
            let tag = if level == 0 {
                let mut t = 0xFFFF_FFFF_u32.to_be_bytes().to_vec();
                t.extend_from_slice(b"TList\0");
                t
            } else {
                // The class tag lies after the first list's count.
                let first = u32::try_from(start).expect("start") + 4 + 2;
                (0x8000_0000 | first).to_be_bytes().to_vec()
            };
            let mut inner = Vec::new();
            for _ in 0..fan {
                inner.extend_from_slice(&last.unwrap_or(0).to_be_bytes());
                inner.push(0); // its option
            }
            items.extend(framed(&tag, &inner, fan));
            items.push(0); // its option, in the outer list
            last = Some(at);
        }
        let mut body = 5_u16.to_be_bytes().to_vec();
        body.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        body.extend_from_slice(&u32::try_from(levels).expect("n").to_be_bytes());
        body.extend(items);
        let mut out = (0x4000_0000 | u32::try_from(body.len()).expect("len"))
            .to_be_bytes()
            .to_vec();
        out.extend(body);
        out
    }

    fn read_lists(bytes: &[u8]) -> Result<DynObject> {
        let none = StreamerSet::default();
        let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail);
        d.object(&mut RBuffer::new(bytes, 0), "TList")
    }

    /// References resolve to copies: few of them read, and neither chains
    /// nor fans of them exceed what is decoded by much.
    #[test]
    fn references_do_not_expand_without_bound() {
        let o = read_lists(&referring_lists(3, 2)).expect("a few");
        let lists = o.get("fObjects").and_then(Value::as_list).expect("lists");
        let last = lists[2].as_object().expect("the last");
        let refs = last.get("fObjects").and_then(Value::as_list).expect("refs");
        assert_eq!(refs, [lists[1].clone(), lists[1].clone()]);
        for (levels, fan) in [(12, 10), (5_000, 1)] {
            let e = read_lists(&referring_lists(levels, fan)).expect_err("too much");
            assert_eq!(e.kind(), ErrorKind::LimitExceeded, "{levels} {fan}: {e}");
        }
    }

    /// A `std::string` member has a header (kSTL, kStreamer); one in a
    /// `pair` description (kSTLstring) has none.
    #[test]
    fn strings_have_a_header_by_their_type_code() {
        let none = StreamerSet::default();
        let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail);
        let mut obj = DynObject::new("pair<string,int>");
        d.element(
            &mut RBuffer::new(&[3, b'a', b'b', b'c'], 0),
            &StreamerElement::new_pair_string("first"),
            &mut obj,
        )
        .expect("bare");
        let mut framed = 0x4000_0006_u32.to_be_bytes().to_vec();
        framed.extend_from_slice(&1_u16.to_be_bytes());
        framed.extend_from_slice(&[3, b'x', b'y', b'z']);
        d.element(
            &mut RBuffer::new(&framed, 0),
            &StreamerElement::new_std_string("second"),
            &mut obj,
        )
        .expect("framed");
        assert_eq!(obj.get("first"), Some(&Value::String("abc".to_owned())));
        assert_eq!(obj.get("second"), Some(&Value::String("xyz".to_owned())));
    }
}
