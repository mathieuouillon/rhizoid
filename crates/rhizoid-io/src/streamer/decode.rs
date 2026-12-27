//! The dynamic decoder: any class, interpreted from its description.

use core::any::Any;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use crate::core::buffer::RBuffer;
use crate::core::error::{Context, Diagnostic, DiagnosticKind, Error, ErrorKind, Result};

use super::custom::{Decoders, Nested, ObjectReader, ReadFn};
use super::encode::KEY_OBJECT_TAG;
use super::frame::{
    self, ClassMap, Header, MEMBER_WISE, OnMismatch, Tag, read_header, read_tag, read_tobject,
};
use super::info::{
    ElementKind, Fallback, Packing, Said, Scalar, StreamerElement, StreamerInfo, StreamerSet,
    read_with,
};
use super::refs::ObjectRef;
use super::stack::Deep;
use super::undecoded::{KeyBytes, Named, Reads, Undecoded};
use super::value::{DynObject, Scalars, Value, each_object};

/// Objects and collections nested deeper than this are refused (untrusted
/// input). Geometries nest a level of volumes in four (a volume, its list
/// of nodes, a node, the node's volume): nEXO's 72 deep, `EDepSim`'s 88,
/// which recursion holds as it goes on on threads of its own
/// ([`deeper`](super::deeper)); not on `wasm32`.
pub(super) const MAX_DEPTH: u32 = if cfg!(target_arch = "wasm32") {
    64
} else {
    256
};
/// The bytes an object may decode to: this, and as much for each byte of
/// it.
const DECODED: usize = 64 << 20;
const DECODED_PER_BYTE: usize = 64;
/// The bytes objects that read past their byte counts may go back over, to
/// be read again: this, and as much for each byte of the buffer.
const REWOUND: usize = 64 << 10;
const REWOUND_PER_BYTE: usize = 4;
/// The most values room is made for at once, before they are read.
const ROOM: usize = 4096;
/// The most irregularities recorded; the first ones say what is wrong.
pub(crate) const MAX_DIAGNOSTICS: usize = 256;

/// The most `<`, `>` and `,` of a type's name kept to parse it, a hundred
/// bytes or so each: far more than a compiler's names have, and a file's may
/// be as long as its record. Those nested deeper than [`MAX_DEPTH`] are not
/// kept.
const MAX_MARKS: usize = 4096;

#[cold]
pub(super) fn too_many_arguments() -> Error {
    Error::limit_exceeded(format!(
        "a type with more than {MAX_MARKS} `<`, `>` and `,` in its name"
    ))
}

#[cold]
pub(super) fn too_deep(what: &str) -> Error {
    Error::limit_exceeded(format!("{what} nested more than {MAX_DEPTH} deep"))
}

/// What a value takes in memory, about.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Weight {
    pub(crate) bytes: usize,
}

pub(crate) fn weight(v: &Value) -> Weight {
    let mut bytes = 0usize;
    let mut values = vec![v];
    // Iteratively: objects nest hundreds deep.
    while let Some(v) = values.pop() {
        bytes = bytes.saturating_add(size_of::<Value>());
        let own = match v {
            Value::Object(o) => object_parts(o, &mut values),
            Value::List(items) => {
                values.extend(items);
                0
            }
            // Eight bytes a value, the widest.
            Value::Array(a) => 8 * a.len(),
            Value::String(s) => s.len(),
            Value::Ref(r) => r.class().len(),
            Value::Opaque { class, bytes } => class.len() + bytes.weight(),
            _ => 0,
        };
        bytes = bytes.saturating_add(own);
    }
    Weight { bytes }
}

/// Adds an object's bases and members to `values`; what it takes itself,
/// but for them.
fn object_parts<'v>(o: &'v DynObject, values: &mut Vec<&'v Value>) -> usize {
    let mut objects = vec![o];
    let mut bytes = 0usize;
    while let Some(o) = objects.pop() {
        bytes = bytes.saturating_add(size_of::<DynObject>() + o.class().len());
        objects.extend(o.bases());
        for (name, v) in o.own_members() {
            bytes = bytes.saturating_add(name.len() + size_of::<Arc<str>>());
            values.push(v);
        }
    }
    bytes
}

/// What an object takes in memory, about.
pub(crate) fn object_weight(o: &DynObject) -> Weight {
    let mut values = Vec::new();
    let own = object_parts(o, &mut values);
    let members = values
        .into_iter()
        .fold(0usize, |n, v| n.saturating_add(weight(v).bytes));
    Weight {
        bytes: own.saturating_add(members),
    }
}

/// Classes whose hand-written streamers this version does not implement.
/// Their objects are kept as [`Value::Opaque`] when they have a byte count.
const NOT_IMPLEMENTED: &[&str] = &["TDirectory", "TDirectoryFile", "TBasket"];

/// The class of an entry of a `TMap`: a pair of two objects.
const TMAP_PAIR: &str = "pair<TObject*,TObject*>";

/// An entry of a map: a pair, of `first` and `second`, as a `std::pair`
/// is read.
pub(crate) fn pair_value(class: &str, first: Value, second: Value) -> Value {
    let pair = DynObject::new(class)
        .with("first", first)
        .with("second", second);
    Value::Object(Box::new(pair))
}

/// What an entry of a map is counted as: its slot, its object, its class's
/// name and its two members, as each member of an object is.
fn pair_cost(class: &str) -> usize {
    size_of::<Value>()
        + size_of::<DynObject>()
        + class.len()
        + 2 * size_of::<(Arc<str>, Value)>()
        + "first".len()
        + "second".len()
}

/// The class of a `std::pair` of `args`, named as ROOT names it: `> >`
/// at the end, not `>>`.
fn pair_class(args: &str) -> String {
    let space = if args.ends_with('>') { " " } else { "" };
    format!("pair<{args}{space}>")
}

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

/// Classes whose objects are read, and not written: they have hand-written
/// streamers, or name what is elsewhere in the file (`TProcessID`).
pub(crate) fn is_not_writable(class: &str) -> bool {
    is_not_implemented(class)
        || matches!(
            class,
            "TRef"
                | "TRefArray"
                | "TExMap"
                | "TCollection"
                | "THashTable"
                | "TOrdCollection"
                | "TSortedList"
                | "TMap"
                | "TClonesArray"
                | "TProcessID"
                | "TDatime"
                | "TBits"
                | "TMatrixTSym<double>"
                | "TMatrixTSym<float>"
        )
}

/// What becomes of the items of the collections read.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Items {
    Kept,
    /// Left out, once read: only the places noted are of use.
    LeftOut,
    /// The same, but kept while a decoder of a hand-written streamer runs,
    /// which may look at them.
    ForDecoder,
}

/// Decodes objects of one key.
pub(crate) struct Decoder<'s> {
    file: &'s StreamerSet,
    builtin: &'s StreamerSet,
    /// The decoders the reader registered.
    decoders: &'s Decoders,
    classes: ClassMap,
    /// The objects read behind a pointer (being read, or read), by
    /// position, for references to them: in order, so that those in some
    /// bytes are found without going through the others.
    mapped: BTreeMap<u32, Mapped>,
    /// The id and the position of each, in the order of the ids: those a
    /// decoder read are found without going through all of `mapped`.
    placed: Vec<(u32, u32)>,
    /// The id of the next object read behind a pointer.
    next_id: u32,
    /// The bytes decoded to, and the most allowed.
    spent: usize,
    /// What it had decoded to before the buffer it reads: each may decode to
    /// as much ([`reset_map`](Self::reset_map)), the budget is for all.
    spent_before: usize,
    budget: usize,
    /// The bytes gone back over, where objects read past their byte counts.
    rewound: usize,
    on_mismatch: OnMismatch,
    diagnostics: Vec<Diagnostic>,
    depth: u32,
    /// A counted array whose places in the buffer are noted, and those
    /// places.
    watch: Option<&'static str>,
    watched: Vec<Watched>,
    /// With `watch`, where the indices of process IDs are in the buffer,
    /// and what each is there.
    processes: Vec<(usize, u16)>,
    /// Whether an index may have been read that is not among `processes`: a
    /// registered decoder asked for `pid_offset`.
    unplaced: core::cell::Cell<bool>,
    items: Items,
    /// Whether decoders of hand-written streamers are asked: not when an
    /// object is read to be written back.
    use_decoders: bool,
    /// Of the last decoder that failed after reading: the end of the header
    /// its object starts with, if it has one.
    failed: Option<usize>,
    /// What the key adds to the process-ID indices it holds (its
    /// `fSeekPdir`'s top bits): a merged file's keys keep apart those of
    /// the files merged.
    pid_offset: u16,
    /// The object ROOT maps first, at 1: the key's (or a tree entry's)
    /// object, which pointers back to it refer to.
    own: Own,
    /// The names of the classes and members decoded, each held once: the
    /// objects of a class share them.
    names: Names<'s>,
    /// Whether an object of one of two layouts of its class was read: it
    /// keeps the checksum of its layout, to be written with it.
    kept_layout: bool,
    /// What decoders learned from objects read behind pointers, by id
    /// ([`ObjectReader::keep`](super::custom::ObjectReader::keep)), for
    /// the objects read after them that refer to them.
    kept: HashMap<u32, Arc<dyn Any + Send + Sync>>,
    /// What the parts kept undecoded name, once there is one.
    undecoded: Option<Box<Reads>>,
    /// The objects they may point to, by id, and the place of each.
    named: HashMap<u32, u32>,
    /// Whether objects nested past the room of the caller's thread are
    /// read on threads of rhizoid's own: the read's `deep_threads`.
    deep: Deep,
}

/// What a pointer to the object ROOT maps first, at 1, refers to.
#[derive(Clone, Debug, Default)]
enum Own {
    /// None: a key of a collection, an entry of no object.
    #[default]
    None,
    /// The object read first, of id 0, not behind a pointer.
    Object(ObjectRef),
    /// The object holding the member an entry holds (a member of a split
    /// object, a pointer): not in the entry's value.
    Holder,
}

/// An object read behind a pointer, as a later pointer to it reads.
enum Mapped {
    /// An object, referred to by its id.
    Object(ObjectRef),
    /// A string, an object kept undecoded, a collection, or what a decoder
    /// of a hand-written streamer read in place of an object: copied (the
    /// objects with ids it holds as references to them), with how deep
    /// its objects nest.
    Copy(Value, u32),
}

/// How deep the objects and collections of a value nest.
fn height(v: &Value) -> u32 {
    let mut most = 0;
    let mut values = vec![(v, 0_u32)];
    while let Some((v, at)) = values.pop() {
        match v {
            Value::Object(o) => {
                let mut objects = vec![(&**o, at + 1)];
                while let Some((o, at)) = objects.pop() {
                    most = most.max(at);
                    objects.extend(o.bases().iter().map(|b| (b, at + 1)));
                    values.extend(o.own_members().iter().map(|(_, v)| (v, at)));
                }
            }
            // A collection read in place is a level too.
            Value::List(items) if !items.is_empty() => {
                most = most.max(at + 1);
                values.extend(items.iter().map(|i| (i, at + 1)));
            }
            _ => {}
        }
    }
    most
}

/// Makes each object with an id in `v` a reference to it: a second
/// pointer to a collection is a copy of it, which points to the objects
/// the first holds (`vector<vector<Hit*>*>`), as ROOT's does, rather than
/// holding them again under the same ids.
fn ids_as_refs(v: &mut Value) {
    fn object(o: &mut DynObject) {
        let (bases, members) = o.parts_mut();
        for b in bases {
            object(b);
        }
        for (_, v) in members {
            ids_as_refs(v);
        }
    }
    match v {
        Value::Object(o) => match o.id() {
            Some(id) => {
                let to = ObjectRef::new(id, o.class());
                *v = Value::Ref(to);
            }
            None => object(o),
        },
        Value::List(items) => items.iter_mut().for_each(ids_as_refs),
        _ => {}
    }
}

/// Makes the references in `v` to the ids that are `gone` null; how many there were.
fn null_references(v: &mut Value, gone: &dyn Fn(u32) -> bool) -> usize {
    fn object(o: &mut DynObject, gone: &dyn Fn(u32) -> bool) -> usize {
        let mut n = 0;
        for b in o.bases_mut() {
            n += object(b, gone);
        }
        for (_, v) in o.members_mut() {
            n += null_references(v, gone);
        }
        n
    }
    match v {
        Value::Ref(r) if gone(r.id()) => {
            *v = Value::Null;
            1
        }
        Value::Object(o) => object(o, gone),
        Value::List(items) => items.iter_mut().map(|i| null_references(i, gone)).sum(),
        _ => 0,
    }
}

/// The names a decoder shares among its objects: its own, or those of a
/// whole read, entry after entry.
enum Names<'s> {
    Own(HashSet<Arc<str>>),
    Shared(&'s mut HashSet<Arc<str>>),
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
            decoders: no_decoders(),
            classes: ClassMap::default(),
            mapped: BTreeMap::new(),
            placed: Vec::new(),
            next_id: 1,
            spent: 0,
            spent_before: 0,
            budget: usize::MAX,
            rewound: 0,
            on_mismatch,
            diagnostics: Vec::new(),
            depth: 0,
            watch: None,
            watched: Vec::new(),
            processes: Vec::new(),
            unplaced: core::cell::Cell::new(false),
            items: Items::Kept,
            pid_offset: 0,
            own: Own::None,
            names: Names::Own(HashSet::new()),
            failed: None,
            use_decoders: true,
            kept_layout: false,
            kept: HashMap::new(),
            undecoded: None,
            named: HashMap::new(),
            deep: Deep::default(),
        }
    }

    /// The same decoder, going on on threads of rhizoid's own past the
    /// room of the caller's thread if `deep` says so (by default not).
    pub(crate) fn deep(mut self, deep: Deep) -> Self {
        self.deep = deep;
        self
    }

    /// Whether an object of one of two layouts of its class at its version
    /// was read: it keeps the checksum of the layout it was read with.
    pub(crate) fn kept_layout(&self) -> bool {
        self.kept_layout
    }

    /// Notes on `obj` the layout `info` it is read with, if its class has
    /// another at its version: it is written with it.
    fn keep_layout(&mut self, obj: &mut DynObject, info: &StreamerInfo) {
        if self.file.has_other_layout(info) {
            obj.set_layout_checksum(info.checksum());
            self.kept_layout = true;
        }
    }

    /// The same decoder, sharing the names in `names` with other decoders
    /// of the same read.
    pub(crate) fn sharing_names(mut self, names: &'s mut HashSet<Arc<str>>) -> Self {
        self.names = Names::Shared(names);
        self
    }

    /// A class or member name, shared with the objects decoded before.
    fn name(&mut self, name: &str) -> Arc<str> {
        let names = match &mut self.names {
            Names::Own(names) => names,
            Names::Shared(names) => &mut **names,
        };
        if let Some(n) = names.get(name) {
            return Arc::clone(n);
        }
        let n: Arc<str> = Arc::from(name);
        names.insert(Arc::clone(&n));
        n
    }

    /// The same decoder, asking decoders of hand-written streamers or not.
    pub(crate) fn using_decoders(mut self, yes: bool) -> Self {
        self.use_decoders = yes;
        self
    }

    /// The same decoder, with the decoders the reader registered.
    pub(crate) fn decoders(mut self, decoders: &'s Decoders) -> Self {
        self.decoders = decoders;
        self
    }

    /// Forgets the classes and objects read: the next object is read from
    /// a buffer of its own (an element of an `RNTuple`'s streamer field).
    pub(crate) fn reset_map(&mut self) {
        self.classes = ClassMap::default();
        self.mapped.clear();
        self.placed.clear();
        self.kept.clear();
        if let Some(reads) = &mut self.undecoded {
            reads.reset();
        }
        self.named.clear();
        self.next_id = 1;
        self.own = Own::None;
        self.spent_before = self.spent;
        // What was gone back over is the other buffer's.
        self.rewound = 0;
    }

    /// The same decoder, of objects of a key whose process-ID indices are
    /// offset by `offset`.
    pub(crate) fn pid_offset(mut self, offset: u16) -> Self {
        self.pid_offset = offset;
        self
    }

    /// Offsets the process-ID index `fPID` of `obj`, if it has one, by the
    /// key's.
    fn offset_pid(&self, mut obj: DynObject) -> DynObject {
        if self.pid_offset == 0 {
            return obj;
        }
        // Its own member only: `get` would find a base's too, which is
        // offset below.
        let offset = |o: &mut DynObject| {
            for (name, v) in o.members_mut() {
                if &**name == "fPID"
                    && let Some(pid) = v.as_i64().and_then(|p| u16::try_from(p).ok())
                {
                    *v = Value::U16(pid.wrapping_add(self.pid_offset));
                }
            }
        };
        offset(&mut obj);
        // The `TObject` base, referred to, of a class of a hand-written
        // streamer: `TList`, `THashList`, `TObjArray`, `TCollection` and the
        // classes streamed as it, `TMap`, `TClonesArray`, `TBits`, `TExMap`,
        // and `TRef` and `TRefArray` besides their own. A `TMatrixTSym`'s is
        // in its `TMatrixTBase`, offset as it was read.
        for base in obj.bases_mut() {
            if base.class() == "TObject" {
                offset(base);
            }
        }
        obj
    }

    /// The same decoder, noting where every counted array named `member`
    /// is in the buffer, and every index of a process ID: what moves a
    /// file's records needs the places of the offsets that name them, and
    /// of the references.
    pub(crate) fn watching(mut self, member: &'static str) -> Self {
        self.watch = Some(member);
        self
    }

    /// The same decoder; if `only`, for [`into_watched`](Self::into_watched)
    /// alone: a collection is read without its items, so that one of millions
    /// does not take their room.
    pub(crate) fn only_places(mut self, only: bool) -> Self {
        if only {
            self.items = Items::LeftOut;
        }
        self
    }

    /// Where the watched arrays were, and the indices of process IDs, with
    /// what each is: `None` if there may be others, or those may be
    /// something else, as something was read otherwise than it says.
    pub(crate) fn into_watched(self) -> (Vec<Watched>, Option<Vec<(usize, u16)>>) {
        let known = self.diagnostics.is_empty() && !self.unplaced.get();
        (self.watched, known.then_some(self.processes))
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

    /// Whether `name` is an enum, as the descriptions use it: a number,
    /// and a class neither set describes.
    fn is_enum(&self, name: &str) -> bool {
        (self.file.is_enum(name) || self.builtin.is_enum(name)) && !self.describes(name)
    }

    /// Whether `class` is described, by the file or built in.
    pub(crate) fn describes(&self, class: &str) -> bool {
        self.file.describes(class) || self.builtin.describes(class)
    }

    /// The description an object of `class` at `version` was written with
    /// ([`StreamerSet::read_with`]), told apart by the checksum `said`:
    /// the file's own, else the built-in one. Foreign classes (version ≤ 0)
    /// take the newest version.
    fn info(&self, class: &str, version: i16, said: Said) -> Result<Option<Arc<StreamerInfo>>> {
        let fallback = if version <= 0 {
            Fallback::Newest
        } else {
            Fallback::Exact
        };
        let sets = [self.file, self.builtin];
        Ok(read_with(&sets, class, i32::from(version), said, fallback)?.cloned())
    }

    /// Counts what is decoded, about `bytes` of it: a value of one byte
    /// takes tens in memory, with a class and member names as long as the
    /// file makes them.
    fn spend(&mut self, r: &RBuffer<'_>, bytes: usize) -> Result<()> {
        self.spent = self.spent.saturating_add(bytes);
        let most = DECODED.saturating_add(r.len().saturating_mul(DECODED_PER_BYTE));
        if self.spent - self.spent_before > most || self.spent > self.budget {
            return Err(Error::limit_exceeded("objects expand too far"));
        }
        Ok(())
    }

    /// Ends the object or member `what` at `end`, its byte count's end
    /// ([`frame::finish`]). One read past it goes back there, and the
    /// bytes after are read again: a list of objects that each end inside
    /// the next read each level twice, `2^depth` times in all (a fuzzed
    /// file of 97 KB whose objects' buffer is 15 KB took 60 ms for each of
    /// its reads, seconds under the fuzzer). The bytes gone back over are
    /// bounded by the buffer's.
    fn close_frame(&mut self, r: &mut RBuffer<'_>, end: Option<usize>, what: &str) -> Result<()> {
        let at = r.position();
        frame::finish(r, end, what, self.on_mismatch, &mut self.diagnostics)?;
        self.rewound = self.rewound.saturating_add(at.saturating_sub(r.position()));
        let most = REWOUND.saturating_add(r.len().saturating_mul(REWOUND_PER_BYTE));
        if self.rewound > most {
            return Err(Error::limit_exceeded(format!(
                "objects read past their byte counts and went back over {} bytes to read \
                 them again, more than {most} for a buffer of {} bytes: the byte counts are \
                 damaged (last in {what}, at byte {at} of the buffer); \
                 `ReadOptions::strictness(Strictness::Strict)` names the first one",
                self.rewound,
                r.len()
            )));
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
        match self.registered(r, class, None)? {
            Some(v) => into_object(v, class),
            None => self.described(r, class),
        }
    }

    /// An object of a class, as a value: as the decoder registered for its
    /// class reads it, which may be any value, else an object.
    pub(crate) fn whole(&mut self, r: &mut RBuffer<'_>, class: &str) -> Result<Value> {
        self.whole_within(r, class, None)
    }

    /// [`whole`](Self::whole), of an object that ends at `end` if known.
    fn whole_within(
        &mut self,
        r: &mut RBuffer<'_>,
        class: &str,
        end: Option<usize>,
    ) -> Result<Value> {
        match self.registered(r, class, end)? {
            Some(v) => Ok(v),
            None => Ok(Value::Object(Box::new(self.described(r, class)?))),
        }
    }

    /// Whether objects of `class` at the start of `r` are read: described,
    /// of a hand-written streamer, or of a registered decoder of their
    /// version.
    fn knows(&self, r: &RBuffer<'_>, class: &str) -> bool {
        if self.describes(class) || matches!(class, "TMatrixTSym<double>" | "TMatrixTSym<float>") {
            return true;
        }
        if !self.use_decoders {
            return false;
        }
        let described = self.describes(class);
        let entries = self.decoders.entries(class, described).iter();
        let mut version = None;
        entries
            .chain(Decoders::builtin().entries(class, described))
            .any(|e| {
                e.any_version()
                    || version
                        .get_or_insert_with(|| read_header(&mut r.clone()).map(|h| h.version).ok())
                        .is_some_and(|v| e.reads(v))
            })
    }

    /// An object of `class` at the start of `r` (ending at `end`, if
    /// known), as the first registered decoder of its version that does
    /// not decline it reads it: the reader's, then the built-in ones.
    /// `None`, nothing read, if none does.
    fn registered(
        &mut self,
        r: &mut RBuffer<'_>,
        class: &str,
        end: Option<usize>,
    ) -> Result<Option<Value>> {
        self.failed = None;
        if !self.use_decoders {
            return Ok(None);
        }
        let decoders = self.decoders;
        let described = self.describes(class);
        let (mine, builtin) = (
            decoders.entries(class, described),
            Decoders::builtin().entries(class, described),
        );
        if mine.is_empty() && builtin.is_empty() {
            return Ok(None);
        }
        let mut version = None;
        let mut unknown = false;
        for entry in mine.iter().chain(builtin) {
            if !entry.any_version() {
                let v = *version
                    .get_or_insert_with(|| read_header(&mut r.clone()).map(|h| h.version).ok());
                match v {
                    Some(v) if entry.reads(v) => {}
                    Some(_) => continue,
                    None => {
                        unknown = true;
                        continue;
                    }
                }
            }
            if let Some(v) = self.run_custom(r, class, &*entry.read, end)? {
                return Ok(Some(v));
            }
        }
        // Noted once, if nothing else reads it.
        if unknown && !self.describes(class) {
            self.note(
                r,
                format!("the version of an object of {class} could not be read ahead"),
            );
        }
        Ok(None)
    }

    /// An object read by a registered decoder; `None`, nothing read, if it
    /// declines it (an `Unsupported` error before reading a byte). An object
    /// it reads cannot be written.
    fn run_custom(
        &mut self,
        r: &mut RBuffer<'_>,
        class: &str,
        read: &ReadFn,
        end: Option<usize>,
    ) -> Result<Option<Value>> {
        if self.depth >= MAX_DEPTH {
            return Err(too_deep("objects"));
        }
        let (start, spent, first_id) = (r.position(), self.spent, self.next_id);
        let start_key = r.key_position().unwrap_or(u32::MAX);
        let deep = self.deep;
        self.depth += 1;
        let items = self.items;
        if items == Items::LeftOut {
            self.items = Items::ForDecoder;
        }
        let mut reader = ObjectReader {
            r: end.map_or_else(|| r.clone(), |end| r.until(end)),
            d: self,
            class,
            start,
            first: None,
            closed: false,
        };
        // A step of the recursion, as an object read as described is: a
        // decoder that reads another object nests as deep as the file says.
        let mut out = super::deeper(deep, || read(&mut reader));
        // The byte count of the header the object starts with, unchecked.
        if out.is_ok()
            && let Some(end) = reader.first
            && !reader.closed
            && let Err(e) = reader.d.finish(&mut reader.r, Some(end), class)
        {
            out = Err(e);
        }
        let (at, first) = (reader.r.position(), reader.first);
        self.depth -= 1;
        self.items = items;
        let mut v = match out {
            Ok(v) => v,
            Err(e) if e.kind() == ErrorKind::Unsupported && at == start => {
                self.failed = None;
                return Ok(None);
            }
            Err(e) => {
                // Where its header says it ends, if it starts with one.
                self.failed = first;
                if e.context().any(|c| matches!(c, Context::Class(_))) {
                    return Err(e);
                }
                return Err(e.with_context(Context::Class(class.to_owned())));
            }
        };
        r.seek(at)?;
        self.dropped(r, first_id, start_key, &mut v);
        if let Value::Object(o) = &mut v {
            o.set_decoded();
        }
        // The object, and what it holds beyond what the objects inside it
        // took, counted already.
        // A value of no object is charged the object it stands for.
        let mut w = weight(&v).bytes;
        if !matches!(v, Value::Object(_)) {
            w = w.saturating_add(size_of::<DynObject>() + class.len());
        }
        self.spend(r, w.saturating_sub(self.spent.saturating_sub(spent)))?;
        Ok(Some(v))
    }

    /// The objects a decoder read behind pointers (ids from `first`) and
    /// left out of `v`, its value: forgotten, and pointers to them in `v`
    /// null, said so, and in the copies mapped since `start` (a key
    /// position), which later pointers read.
    fn dropped(&mut self, r: &RBuffer<'_>, first: u32, start: u32, v: &mut Value) {
        if first == self.next_id {
            return;
        }
        let kept: HashSet<u32> = {
            let index = v.index();
            (first..self.next_id)
                .filter(|&id| index.get(id).is_some())
                .collect()
        };
        let gone = |id: u32| id >= first && !kept.contains(&id);
        let from = self.placed.partition_point(|&(id, _)| id < first);
        let mut forgotten = false;
        for &(id, at) in self.placed.get(from..).unwrap_or_default() {
            // Its place may hold another since, where bytes are read again.
            if gone(id) && matches!(self.mapped.get(&at), Some(Mapped::Object(to)) if to.id() == id)
            {
                self.mapped.remove(&at);
                forgotten = true;
            }
        }
        if !forgotten {
            return;
        }
        for m in self.mapped.range_mut(start..).map(|(_, m)| m) {
            if let Mapped::Copy(copy, _) = m {
                null_references(copy, &gone);
            }
        }
        let n = null_references(v, &gone);
        if n > 0 {
            self.note(
                r,
                format!("{n} pointers to objects a decoder read and left out, read as null"),
            );
        }
    }

    /// An object streamed by its class's streamer, of the built-in
    /// hand-written ones or as its class is described.
    fn described(&mut self, r: &mut RBuffer<'_>, class: &str) -> Result<DynObject> {
        if self.depth >= MAX_DEPTH {
            return Err(too_deep("objects"));
        }
        self.spend_object(r, class)?;
        self.depth += 1;
        let out = super::deeper(self.deep, || self.object_inner(r, class));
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
            return Err(Error::unsupported(format!(
                "class {class} has a hand-written streamer this version does not implement"
            )));
        }
        let h = read_header(r)?;
        let said = h.checksum.map_or(Said::Nothing, Said::Object);
        let Some(info) = self.info(class, h.version, said)? else {
            // An object of no bytes has no members, whatever its version.
            // Nor, taken to have none, has one without a byte count of a
            // class described with none at every version: CMS's
            // `edm::RefCore::CheckTransientOnWrite` is version 3 in files
            // that describe version 4, split, items after items.
            match h.end {
                Some(end) if end == r.position() => {
                    return Ok(DynObject::with_version(class, h.version));
                }
                None if r.remaining() == 0 => {
                    return Ok(DynObject::with_version(class, h.version));
                }
                None if self.file.only_empty(class) || self.builtin.only_empty(class) => {
                    let mut versions = self.file.versions(class);
                    if versions.is_empty() {
                        versions = self.builtin.versions(class);
                    }
                    let versions: Vec<String> = versions.iter().map(i32::to_string).collect();
                    self.note(
                        r,
                        format!(
                            "read {class} version {} as of no members, as its \
                             described versions ({}) have none",
                            h.version,
                            versions.join(", ")
                        ),
                    );
                    return Ok(DynObject::with_version(class, h.version));
                }
                _ => {}
            }
            return Err(Error::unsupported(format!(
                "no description of class {class} version {}",
                h.version
            )));
        };
        // Named as described: a member may name it otherwise.
        let mut obj = DynObject::with_version(self.name(info.class_name()), h.version);
        self.keep_layout(&mut obj, &info);
        // A checksum of no description: read with the one of the version,
        // as ROOT does, and said.
        if let Some(sum) = h.checksum
            && sum != info.checksum()
        {
            self.note(
                r,
                format!(
                    "an object of {class} says checksum {sum:#010x}, which no description of \
                     it has; read with the one of version {}, checksum {:#010x}",
                    info.class_version(),
                    info.checksum()
                ),
            );
        }
        obj.reserve_members(info.elements().len());
        for el in info.elements() {
            self.element(r, el, &mut obj)?;
        }
        self.close_frame(r, h.end, class)?;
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
        said: Said,
    ) -> Result<DynObject> {
        // A pair has the version of no class of its own: its latest.
        let mut info = self.info(class, version, said)?;
        if info.is_none() && class.starts_with("pair<") {
            info = self.info(class, 0, said)?;
        }
        let info = info.ok_or_else(|| {
            Error::unsupported(format!("no description of class {class} version {version}"))
        })?;
        self.spend_object(r, class)?;
        let mut obj = DynObject::with_version(self.name(info.class_name()), version);
        self.keep_layout(&mut obj, &info);
        for el in info.elements() {
            self.element(r, el, &mut obj)
                .map_err(|e| e.with_context(Context::Class(class.to_owned())))?;
        }
        Ok(obj)
    }

    /// Forgets the objects read behind pointers since `start` (a position
    /// in `r`): what holds them is kept as its bytes, so a pointer to one
    /// of them names no object read.
    ///
    /// The reader is where the object kept ends, which its byte count
    /// says: one that ends before `start` is damaged (`Malformed`). No
    /// caller reaches that now, as every end is checked to be at or past
    /// the start where it is read (`read_header`, `read_tag`); the check
    /// stays, so that a new caller cannot underflow.
    fn forget_since(&mut self, r: &RBuffer<'_>, start: usize) -> Result<()> {
        let Some(read) = r.position().checked_sub(start) else {
            return Err(Error::malformed(format!(
                "an object kept as its bytes ends at {}, before it starts at {start}",
                r.position()
            )));
        };
        let Ok(to) = r.key_position() else {
            return Ok(());
        };
        let from = to.saturating_sub(u32::try_from(read).unwrap_or(u32::MAX));
        // The last first: each is gone before the next is looked for.
        while let Some(at) = self.mapped.range(from..=to).next_back().map(|(&at, _)| at) {
            self.mapped.remove(&at);
        }
        Ok(())
    }

    /// The bytes from `start` to where the reader is, kept as those of an
    /// object of `class`, and what they name; `pointer` is the place of the
    /// pointer the object is behind, if it is. What was read in them is
    /// forgotten before ([`forget_since`](Self::forget_since)).
    fn keep_undecoded(
        &mut self,
        r: &RBuffer<'_>,
        start: usize,
        class: &str,
        pointer: Option<u32>,
    ) -> Result<Undecoded> {
        let kept = r.since(start);
        self.spend(r, kept.len())?;
        let (bytes, origin) = r.whole();
        let reads = self.undecoded.get_or_insert_default();
        let part = start..r.position();
        let read = reads.read(KeyBytes { bytes, origin }, part, class, pointer)?;
        if let Some(read) = &read {
            for number in read.unsure.iter().filter(|u| !u.is_class).map(|u| u.number) {
                if let Some(Mapped::Object(to)) = self.mapped.get(&number) {
                    self.named.insert(to.id(), number);
                }
            }
            self.spend(r, read.weight())?;
        }
        Ok(Undecoded::new(kept.to_vec(), read))
    }

    /// Notes on the objects in `value`, all that was read, that something kept
    /// undecoded may point to them, and where they were: so that it is written
    /// only where they still are.
    pub(crate) fn note_named(&self, value: &mut Value) {
        if self.named.is_empty() {
            return;
        }
        let Some(token) = self.undecoded.as_ref().and_then(|reads| reads.token()) else {
            return;
        };
        each_object(value, &mut |o| {
            if let Some(&at) = o.id().and_then(|id| self.named.get(&id)) {
                let of = token.clone();
                o.set_named(Named { of, at });
            }
        });
    }

    /// [`object`](Self::object) as a value, falling back to
    /// [`Value::Opaque`] for undecodable objects that carry a byte count.
    fn object_value(&mut self, r: &mut RBuffer<'_>, class: &str) -> Result<Value> {
        let start = r.position();
        let (decoded, by_decoder) = match self.registered(r, class, None) {
            Ok(Some(v)) => (Ok(v), true),
            Ok(None) => {
                if let Some(items) = self.undescribed_collection(r, class)? {
                    return Ok(items);
                }
                let o = self.described(r, class).map(|o| Value::Object(Box::new(o)));
                (o, false)
            }
            Err(e) => (Err(e), true),
        };
        match decoded {
            Ok(v) => Ok(v),
            Err(e) if e.kind() == ErrorKind::Unsupported => {
                // A decoder's object ends where the header it read at its
                // start says; without one, nothing says.
                let end = if by_decoder {
                    self.failed.take()
                } else {
                    r.seek(start)?;
                    read_header(r)?.end
                };
                let Some(end) = end else {
                    return Err(e);
                };
                r.seek(end)?;
                self.forget_since(r, start)?;
                self.spend(r, class.len())?;
                self.note(r, format!("kept an object of class {class} undecoded: {e}"));
                Ok(Value::Opaque {
                    class: class.to_owned(),
                    bytes: self.keep_undecoded(r, start, class, None)?,
                })
            }
            Err(e) => Err(e),
        }
    }

    /// A custom-streamed member (kStreamer) or a pointer to an STL
    /// collection (kSTLp), with a byte count and version around it: its
    /// bytes, kept.
    fn kept_member(
        &mut self,
        r: &mut RBuffer<'_>,
        el: &StreamerElement,
        code: i32,
    ) -> Result<Value> {
        let name = el.name();
        let start = r.position();
        let h = read_header(r)?;
        // A member of a class of a registered decoder (kStreamer), not a
        // pointer: its streamer's bytes, behind the member's header.
        let class = el.type_name().trim();
        if code == 500 && !class.contains('*') {
            let at = r.position();
            match self.registered(r, class, h.end) {
                Ok(Some(v)) => {
                    self.close_frame(r, h.end, name)?;
                    return Ok(v);
                }
                Ok(None) => {}
                Err(e) if e.kind() == ErrorKind::Unsupported && h.end.is_some() => {
                    r.seek(at)?;
                    self.note(
                        r,
                        format!("the decoder of {class} could not read {name}: {e}"),
                    );
                }
                Err(e) => return Err(e),
            }
        }
        let Some(end) = h.end else {
            return Err(Error::unsupported(format!(
                "member {name} (type code {code}) without a byte count"
            )));
        };
        r.seek(end)?;
        self.forget_since(r, start)?;
        self.spend(r, el.type_name().len())?;
        self.note(
            r,
            format!("kept member {name} ({}) undecoded", el.type_name()),
        );
        Ok(Value::Opaque {
            class: el.type_name().to_owned(),
            bytes: self.keep_undecoded(r, start, el.type_name(), None)?,
        })
    }

    /// An object of a class the file does not describe, whose header says it
    /// is a collection streamed member by member (as ATLAS's containers,
    /// `xAOD::MissingETContainer_v1`, are): the items, of the class their
    /// checksum names. `None` for anything else, read as it was.
    pub(crate) fn undescribed_collection(
        &mut self,
        r: &mut RBuffer<'_>,
        class: &str,
    ) -> Result<Option<Value>> {
        // Nor one of a streamer rhizoid implements (a bare `TQObject`).
        if self.describes(class) || has_own_streamer(class) {
            return Ok(None);
        }
        self.collection_by_checksum(r, class)
    }

    /// A collection streamed member by member, behind a header that says
    /// so, of the class its items' checksum names; `None`, read as it was,
    /// for anything else.
    fn collection_by_checksum(
        &mut self,
        r: &mut RBuffer<'_>,
        class: &str,
    ) -> Result<Option<Value>> {
        let start = r.position();
        let h = read_header(r)?;
        let member_wise = h.version & MEMBER_WISE != 0;
        if !member_wise || h.version & !MEMBER_WISE < ITEM_CLASS_VERSION || h.end.is_none() {
            r.seek(start)?;
            return Ok(None);
        }
        let version = r.read_i16()?;
        let checksum = if version <= 0 {
            Some(r.read_u32()?)
        } else {
            None
        };
        let info = checksum.and_then(|sum| {
            self.file
                .by_checksum(sum)
                .or_else(|| self.builtin.by_checksum(sum))
                .cloned()
        });
        let Some(info) = info else {
            r.seek(start)?;
            return Ok(None);
        };
        let n = r.read_count("collection size")?;
        // Every item takes at least the object it is: bound the allocation.
        let items = match n {
            0 => Vec::new(),
            n => self.members_of(r, &info, version.max(0), n)?,
        };
        self.close_frame(r, h.end, class)?;
        Ok(Some(Value::List(
            items
                .into_iter()
                .map(|o| Value::Object(Box::new(o)))
                .collect(),
        )))
    }

    /// `n` objects of a member, one after another behind one header; its
    /// bytes, if they cannot be decoded.
    fn objects_in_place(
        &mut self,
        r: &mut RBuffer<'_>,
        el: &StreamerElement,
        n: usize,
    ) -> Result<Value> {
        let start = r.position();
        let class = el.class_name();
        let items = LoopItems::of(el);
        let h = read_header(r)?;
        let mut objects = Vec::new();
        for _ in 0..n {
            self.spend(r, size_of::<Value>())?;
            let item = match items {
                LoopItems::Pointers => self.object_any(r),
                LoopItems::Strings => r.read_string().map(Value::String),
                LoopItems::Objects => self.whole(r, class),
            };
            match item {
                Ok(v) => objects.push(v),
                Err(e) if e.kind() == ErrorKind::Unsupported && h.end.is_some() => {
                    r.seek(h.end.unwrap_or(start))?;
                    self.forget_since(r, start)?;
                    self.spend(r, class.len())?;
                    let name = el.name();
                    self.note(r, format!("kept member {name} undecoded: {e}"));
                    return Ok(Value::Opaque {
                        class: el.type_name().to_owned(),
                        bytes: self.keep_undecoded(r, start, el.type_name(), None)?,
                    });
                }
                Err(e) => return Err(e),
            }
        }
        self.close_frame(r, h.end, el.name())?;
        Ok(Value::List(objects))
    }

    /// `n` objects of `class` at `version`, member by member, as its
    /// description says: the base of the elements of a split collection.
    pub(crate) fn member_wise_objects(
        &mut self,
        r: &mut RBuffer<'_>,
        class: &str,
        version: i16,
        said: Said,
        n: usize,
    ) -> Result<Vec<DynObject>> {
        if n == 0 {
            return Ok(Vec::new());
        }
        let mut info = self.info(class, version, said)?;
        if info.is_none() {
            info = self.info(class, 0, said)?;
        }
        let info = info.ok_or_else(|| {
            Error::unsupported(format!("no description of class {class} version {version}"))
        })?;
        self.members_of(r, &info, version, n)
    }

    /// The `n` objects of a loop member (`T* a; //[n]`), whole, or, of one
    /// of pointers (`T** a; //[n]`), behind their class tags; of one of
    /// strings (`TString* a; //[n]`), the strings alone.
    pub(crate) fn loop_items(
        &mut self,
        r: &mut RBuffer<'_>,
        el: &StreamerElement,
        n: usize,
    ) -> Result<Vec<Value>> {
        let kind = LoopItems::of(el);
        let class = el.class_name();
        let mut items = Vec::with_capacity(n.min(r.remaining()).min(ROOM));
        for _ in 0..n {
            self.spend(r, size_of::<Value>())?;
            items.push(match kind {
                LoopItems::Pointers => self.object_any(r)?,
                LoopItems::Strings => Value::String(r.read_string()?),
                LoopItems::Objects => self.whole(r, class)?,
            });
        }
        Ok(items)
    }

    /// A pointed-to object, behind a class tag (`ReadObjectAny`).
    pub(crate) fn object_any(&mut self, r: &mut RBuffer<'_>) -> Result<Value> {
        match read_tag(r, &mut self.classes)? {
            Tag::Null => Ok(Value::Null),
            Tag::Ref(at) => {
                match self.mapped.get(&at) {
                    Some(Mapped::Object(to)) => return Ok(Value::Ref(to.clone())),
                    Some(Mapped::Copy(v, height)) => {
                        if self.depth + height > MAX_DEPTH {
                            return Err(too_deep("objects"));
                        }
                        let v = v.clone();
                        self.spend(r, weight(&v).bytes)?;
                        return Ok(v);
                    }
                    None => {}
                }
                // The key's own object, which ROOT maps first: a pointer
                // back to it (`TPieSlice::fPie`).
                if at == KEY_OBJECT_TAG {
                    match &self.own {
                        Own::Object(own) => return Ok(Value::Ref(own.clone())),
                        Own::Holder => {
                            let said = "a pointer to the object holding the member, which \
                                        the entry does not hold, read as null";
                            self.note(r, said.to_owned());
                            return Ok(Value::Null);
                        }
                        Own::None => {}
                    }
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
                // A `TString` behind a tag (a `TString**` loop) is
                // streamed by `TString::Streamer`: the string alone.
                if class == "TString" {
                    let s = Value::String(r.read_string()?);
                    self.close_frame(r, end, &class)?;
                    self.mapped.insert(position, Mapped::Copy(s.clone(), 0));
                    return Ok(s);
                }
                let start = r.position();
                let id = self.next_id;
                self.next_id = id.saturating_add(1);
                // A collection's streamer writes no header (`vector<int>*`
                // in a collection).
                let collection = if class.ends_with('>') {
                    self.spend(r, class.len())?;
                    Some(CppType::parse(&class)).filter(CppType::is_collection)
                } else {
                    None
                };
                let to = ObjectRef::new(id, class.as_str());
                self.mapped.insert(position, Mapped::Object(to));
                self.placed.push((id, position));
                let decoded = match &collection {
                    Some(t) => self.tagged_collection(r, &class, t, end),
                    None => self.whole_within(r, &class, end),
                };
                let v = match (decoded, end) {
                    (Ok(Value::Object(mut o)), _) => {
                        o.set_id(Some(id));
                        Value::Object(o)
                    }
                    // A collection, or what a decoder of a hand-written
                    // streamer read in place of an object: a later pointer
                    // to it is a copy of it, which refers to the objects
                    // it holds (a copy holding them would have their ids
                    // twice); nothing refers to it from inside.
                    (Ok(mut v), _) => {
                        self.not_an_object(r, &mut v, id);
                        let mut copy = v.clone();
                        ids_as_refs(&mut copy);
                        let h = height(&copy);
                        self.mapped.insert(position, Mapped::Copy(copy, h));
                        v
                    }
                    // Skip by the tag's byte count: some hand-written
                    // streamers (TBasket) write no header of their own.
                    (Err(e), Some(end)) if e.kind() == ErrorKind::Unsupported => {
                        r.seek(end)?;
                        self.forget_since(r, start)?;
                        // A tree decodes its baskets and its index itself.
                        if self.items != Items::Kept && class == "TBasket" {
                            self.unplaced.set(true);
                        }
                        if !matches!(class.as_str(), "TBasket" | "TTreeIndex") {
                            let kept = format!("kept an object of class {class} undecoded: {e}");
                            self.note(r, kept);
                        }
                        let bytes = self.keep_undecoded(r, start, &class, Some(position))?;
                        let v = Value::Opaque {
                            class: class.clone(),
                            bytes,
                        };
                        self.mapped.insert(position, Mapped::Copy(v.clone(), 0));
                        v
                    }
                    (Err(e), _) => return Err(e),
                };
                self.close_frame(r, end, &class)?;
                Ok(v)
            }
        }
    }

    /// The collection behind a class tag, as a decoder registered for its
    /// class reads it, or as its type `t` says.
    fn tagged_collection(
        &mut self,
        r: &mut RBuffer<'_>,
        class: &str,
        t: &CppType<'_>,
        end: Option<usize>,
    ) -> Result<Value> {
        match self.registered(r, class, end)? {
            Some(v) => Ok(v),
            None => self.value_of(r, t, false),
        }
    }

    /// One member alone, as an object holds it: how a branch of a split
    /// object stores a member it does not split.
    pub(crate) fn member(&mut self, r: &mut RBuffer<'_>, el: &StreamerElement) -> Result<Value> {
        let mut obj = DynObject::new("");
        self.element(r, el, &mut obj)?;
        Ok(obj.get(el.name()).cloned().unwrap_or(Value::Null))
    }

    /// A member of each element of a split collection, one after another
    /// (`TStreamerInfo::ReadBufferClones`). An array of strings, `TObject`s
    /// or `TNamed`s has one header around those of all the elements
    /// (`kOffsetL + kTNamed`): an entry of no element has it too.
    pub(crate) fn member_of_each(
        &mut self,
        r: &mut RBuffer<'_>,
        el: &StreamerElement,
    ) -> Result<Value> {
        let (header, member_wise) = match el.kind() {
            ElementKind::Array {
                framed: true, item, ..
            } => {
                let h = read_header(r)?;
                // Collections of a class (`std::vector<Hit> fX[2]`),
                // member by member: their class's version once, then each
                // collection's size and members (`ReadBufferClones`, kSTL).
                let items = self.member_wise_items(r, h.version, item)?;
                (Some(h), items)
            }
            _ => (None, None),
        };
        // The elements end where the header says, or with the entry.
        let end = header.as_ref().and_then(|h| h.end);
        let more = |r: &RBuffer<'_>| end.map_or(r.remaining() > 0, |end| r.position() < end);
        let mut items = Vec::new();
        while more(r) {
            let before = r.remaining();
            self.spend(r, size_of::<Value>())?;
            items.push(match (el.kind(), &member_wise) {
                (ElementKind::Array { len, .. }, Some(class)) => {
                    let len =
                        usize::try_from(*len).map_err(|_| Error::malformed("array too long"))?;
                    let mut slots = Vec::with_capacity(len.min(r.remaining()).min(ROOM));
                    for _ in 0..len {
                        self.spend(r, size_of::<Value>())?;
                        slots.push(self.items(r, class)?);
                    }
                    Value::List(slots)
                }
                (ElementKind::Array { len, item, .. }, None) => {
                    self.array(r, el, *len, item, false)?
                }
                _ => self.member(r, el)?,
            });
            if r.remaining() == before {
                return Err(Error::malformed("an item of no bytes"));
            }
        }
        if let Some(h) = header {
            self.close_frame(r, h.end, el.type_name())?;
        }
        Ok(Value::List(items))
    }

    fn element(
        &mut self,
        r: &mut RBuffer<'_>,
        el: &StreamerElement,
        obj: &mut DynObject,
    ) -> Result<()> {
        let name = el.name();
        self.spend(r, size_of::<(Arc<str>, Value)>() + name.len())?;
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
                    // A null pointer: of values its count says there are
                    // (a `TGeoMixture`'s `fNatoms`), null, to be written so.
                    let counted = obj.get(count).and_then(Value::as_i64);
                    if counted.is_some_and(|n| n != 0) {
                        Value::Null
                    } else {
                        Value::Array(read_array(r, *scalar, 0)?)
                    }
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
                self.close_frame(r, h.end, "string")?;
                Value::String(s)
            }
            ElementKind::TString | ElementKind::StdString => Value::String(r.read_string()?),
            ElementKind::CharStar => {
                let n = r.read_count("char* length")?;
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
            ElementKind::Array { len, item, framed } => self.array(r, el, *len, item, *framed)?,
            ElementKind::Loop { count } => {
                let n = obj.get(count).and_then(Value::as_i64).ok_or_else(|| {
                    Error::malformed(format!("count member {count} of {name} not read"))
                })?;
                let n = usize::try_from(n)
                    .map_err(|_| Error::malformed(format!("negative count {count} = {n}")))?;
                self.objects_in_place(r, el, n)?
            }
            // A custom-streamed member (kStreamer) or a pointer to an STL
            // collection (kSTLp): a class streamed as a collection (`This`,
            // of the class itself, as ATLAS's containers are described) is
            // its items; other bytes are kept.
            ElementKind::Unsupported(code @ (71 | 500)) => {
                let items = match code {
                    500 => self.collection_by_checksum(r, el.type_name())?,
                    _ => None,
                };
                match items {
                    Some(items) => items,
                    None => self.kept_member(r, el, *code)?,
                }
            }
            ElementKind::Unsupported(code) => {
                return Err(Error::unsupported(format!(
                    "member {name} has type code {code}, which this version cannot read"
                )));
            }
        };
        let name = self.name(name);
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
    /// in a map's keys and values have one (as uproot reads them). Without
    /// `header` it is an item of a collection, where a pointer to a
    /// collection is behind a class tag, as one to an object is: a value of
    /// a column is read by [`in_column`](Self::in_column).
    pub(crate) fn value_of(
        &mut self,
        r: &mut RBuffer<'_>,
        t: &CppType<'_>,
        header: bool,
    ) -> Result<Value> {
        match t {
            CppType::Scalar(s) => read_scalar(r, *s),
            CppType::Text(_) => Ok(Value::String(r.read_string()?)),
            CppType::Template(t) if t.container == "pair" => self.pair(r, t),
            CppType::Template(t) if t.pointee.is_some() && !header => self.object_any(r),
            // A class of a template (`ElementLink<…>`) that the file
            // describes, or of a streamer of its own (`TMatrixTSym<double>`),
            // is an object of it.
            CppType::Template(t) if !t.is_collection_kind() && self.knows(r, &t.class_name()) => {
                self.object_value(r, &t.class_name())
            }
            CppType::Template(t) => self.template(r, t, header),
            // An enum: its value, an `int`.
            CppType::Class(class) if self.is_enum(class) => read_scalar(r, Scalar::I32),
            CppType::Class(class) => self.object_value(r, class),
            CppType::Pointer(_) => self.object_any(r),
            CppType::TooDeep => Err(too_deep("collections")),
            CppType::TooLong => Err(too_many_arguments()),
        }
    }

    /// One of the values of a member of several objects, which share a
    /// header: a pointer to a collection is the collection alone (kSTLp).
    fn in_column(&mut self, r: &mut RBuffer<'_>, t: &CppType<'_>) -> Result<Value> {
        match t {
            CppType::Template(t) if t.pointee.is_some() => self.template(r, t, false),
            t => self.value_of(r, t, false),
        }
    }

    /// The object of a key, or the collection: `TFile::WriteObject` writes
    /// any class, STL collections without a header.
    pub(crate) fn key(&mut self, r: &mut RBuffer<'_>, class: &str) -> Result<Value> {
        let t = CppType::parse(class);
        match t {
            // ROOT maps a collection too, which no pointer of it refers to.
            CppType::Template(_) if t.is_collection() => self.value_of(r, &t, false),
            CppType::Text(true) => self.value_of(r, &t, false),
            _ => self.own_whole(r, class),
        }
    }

    /// The object ROOT maps first, at 1, not behind a pointer: a key's, or
    /// an entry's of an object branch. It has id 0. A decoder of a
    /// hand-written streamer may read it as another value, which nothing
    /// refers to.
    pub(crate) fn own_whole(&mut self, r: &mut RBuffer<'_>, class: &str) -> Result<Value> {
        self.own = Own::Object(ObjectRef::new(0, class));
        let mut v = self.whole(r, class)?;
        match &mut v {
            Value::Object(o) => {
                o.set_id(Some(0));
            }
            v => self.not_an_object(r, v, 0),
        }
        Ok(v)
    }

    /// The object of id `id` was read as another value (by a decoder of a
    /// hand-written streamer), or kept undecoded: the pointers to it from
    /// inside it are null, said so, and it is no longer the one at 1.
    fn not_an_object(&mut self, r: &RBuffer<'_>, v: &mut Value, id: u32) {
        let n = null_references(v, &|to| to == id);
        if n > 0 {
            self.note(
                r,
                format!("{n} pointers to an object read as no object, read as null"),
            );
        }
        self.forget_own(id);
    }

    /// The object of id `id` is no object: a pointer to the one at 1 that
    /// it was is null.
    fn forget_own(&mut self, id: u32) {
        match &self.own {
            Own::Object(own) if own.id() == id => {
                self.own = Own::None;
            }
            _ => {}
        }
    }

    /// The same, of the members of an object, without its header (an
    /// entry of a whole object in a tree, `object_members`).
    pub(crate) fn own_members(
        &mut self,
        r: &mut RBuffer<'_>,
        class: &str,
        version: i16,
        said: Said,
    ) -> Result<DynObject> {
        self.own = Own::Object(ObjectRef::new(0, class));
        let mut obj = self.object_members(r, class, version, said)?;
        obj.set_id(Some(0));
        Ok(obj)
    }

    /// An object a member of a split object is, its branch's entry: ROOT
    /// maps the object holding it first, at 1, which the entry does not
    /// hold. It has id 0.
    pub(crate) fn member_whole(&mut self, r: &mut RBuffer<'_>, class: &str) -> Result<Value> {
        self.own = Own::Holder;
        let mut v = self.whole(r, class)?;
        if let Value::Object(o) = &mut v {
            o.set_id(Some(0));
        }
        Ok(v)
    }

    /// What ROOT maps first, at 1, is the object holding the member the
    /// entry holds (`TBranchElement::fObject` of a member's branch), which
    /// is not in the entry.
    pub(crate) fn own_holder(&mut self) {
        self.own = Own::Holder;
    }

    /// A `std::pair`, an object of two members: as its description says,
    /// or of the types its name has.
    fn pair(&mut self, r: &mut RBuffer<'_>, t: &Template<'_>) -> Result<Value> {
        let class = pair_class(t.args);
        let described = self.describes(&class);
        let [first, second] = t.parts.as_slice() else {
            return Err(Error::malformed(format!("a {class}")));
        };
        if described {
            return self.object_value(r, &class);
        }
        if self.depth >= MAX_DEPTH {
            return Err(too_deep("collections"));
        }
        self.depth += 1;
        let read = super::deeper(self.deep, || -> Result<_> {
            let h = read_header(r)?;
            let mut pair = DynObject::with_version(class.as_str(), h.version);
            for (name, t) in [("first", first), ("second", second)] {
                // A string has no header here.
                let values = match t {
                    CppType::Text(_) => self.values(r, t, 1)?,
                    t => self.column(r, t, 1)?,
                };
                if let Some(value) = values.into_iter().next() {
                    pair.push_member(name, value);
                }
            }
            Ok((h, pair))
        });
        self.depth -= 1;
        let (h, pair) = read?;
        self.close_frame(r, h.end, &class)?;
        Ok(Value::Object(Box::new(pair)))
    }

    /// What follows the version of a collection streamed member by member:
    /// the version of the class of its items, or the checksum of one that
    /// has none, and so its description.
    fn item_class(
        &mut self,
        r: &mut RBuffer<'_>,
        item: &CppType<'_>,
        stl: i16,
    ) -> Result<ItemClass> {
        // Collections of earlier versions do not say: the newest is meant.
        let says = stl & !MEMBER_WISE >= ITEM_CLASS_VERSION;
        let version = if says { r.read_i16()? } else { 0 };
        let checksum = if says && version <= 0 {
            Some(r.read_u32()?)
        } else {
            None
        };
        let described = |class: &str| -> Result<ItemClass> {
            let said = checksum.map_or(Said::Nothing, Said::Object);
            Ok(self.info(class, version, said)?.map_or_else(
                || ItemClass::Missing(format!("no description of class {class} version {version}")),
                |info| ItemClass::Described(info, version.max(0)),
            ))
        };
        match item {
            CppType::Class(class) => described(class),
            CppType::Template(t) if t.container == "pair" => Ok(ItemClass::Pair),
            // A class of a template (`ElementLink<…>`), not a collection.
            CppType::Template(t) if !t.is_collection_kind() => described(&t.class_name()),
            _ => Err(Error::unsupported(
                "a collection of no class, member by member",
            )),
        }
    }

    /// `n` items of a collection streamed member by member: the first
    /// member of all of them, then the second, and so on.
    fn member_wise(
        &mut self,
        r: &mut RBuffer<'_>,
        item: &CppType<'_>,
        class: &ItemClass,
        n: usize,
    ) -> Result<Vec<Value>> {
        match (class, item) {
            (ItemClass::Described(info, version), _) => Ok(self
                .members_of(r, &Arc::clone(info), *version, n)?
                .into_iter()
                .map(|o| Value::Object(Box::new(o)))
                .collect()),
            (ItemClass::Pair, CppType::Template(t)) => {
                let [first, second] = t.parts.as_slice() else {
                    return Err(Error::malformed("a pair of no two members"));
                };
                let class = pair_class(t.args);
                let keys = self.column(r, first, n)?;
                let values = self.column(r, second, n)?;
                let mut out = Vec::with_capacity(keys.len());
                for (key, value) in keys.into_iter().zip(values) {
                    self.spend_object(r, &class)?;
                    let mut pair = DynObject::new(class.as_str());
                    pair.push_member("first", key);
                    pair.push_member("second", value);
                    out.push(Value::Object(Box::new(pair)));
                }
                Ok(out)
            }
            (ItemClass::Pair, _) => Err(Error::malformed("a pair of no template")),
            (ItemClass::Missing(why), _) => Err(Error::unsupported(why.clone())),
        }
    }

    /// `n` objects of a class, member by member: those of its bases first,
    /// as if they were its own.
    fn members_of(
        &mut self,
        r: &mut RBuffer<'_>,
        info: &Arc<StreamerInfo>,
        version: i16,
        n: usize,
    ) -> Result<Vec<DynObject>> {
        // The descriptions are the file's: a class may be its own base.
        if self.depth >= MAX_DEPTH {
            return Err(too_deep("objects"));
        }
        let class = info.class_name();
        self.spend(
            r,
            n.saturating_mul(size_of::<DynObject>().saturating_add(class.len())),
        )?;
        // Each object has room for just its parts: grown one by one, a
        // part's `Vec` would take room for four. The parts are the file's
        // to say: no more room than the bytes left could fill, a part of
        // each object a byte.
        let room = r.remaining() / n.max(1);
        let bases = info
            .elements()
            .iter()
            .filter(|el| matches!(el.kind(), ElementKind::Base { .. }))
            .count();
        let members = info.elements().len() - bases;
        let (bases, members) = (bases.min(room), members.min(room));
        let shared = self.name(class);
        let other_layout = self.file.has_other_layout(info);
        self.kept_layout |= other_layout;
        let mut objects: Vec<DynObject> = (0..n)
            .map(|_| {
                let mut o = DynObject::with_version(Arc::clone(&shared), version);
                o.reserve_parts(bases, members);
                if other_layout {
                    o.set_layout_checksum(info.checksum());
                }
                o
            })
            .collect();
        self.depth += 1;
        let read = super::deeper(self.deep, || {
            info.elements()
                .iter()
                .try_for_each(|el| self.member_of_all(r, el, &mut objects))
        });
        self.depth -= 1;
        read.map_err(|e| e.with_context(Context::Class(class.to_owned())))?;
        Ok(objects)
    }

    /// One member of each of `objects`, back to back. Members that are
    /// collections, `std::string` among them, share one header.
    fn member_of_all(
        &mut self,
        r: &mut RBuffer<'_>,
        el: &StreamerElement,
        objects: &mut [DynObject],
    ) -> Result<()> {
        let n = objects.len();
        let name = el.name();
        let values = match el.kind() {
            ElementKind::Base { version } => {
                let version = i16::try_from(*version).unwrap_or(0).max(0);
                let said = el.base_checksum().map_or(Said::Nothing, Said::Base);
                let described = if has_own_streamer(name) {
                    None
                } else {
                    match self.info(name, version, said)? {
                        Some(info) => Some(info),
                        None => self.info(name, 0, said)?,
                    }
                };
                let Some(info) = described else {
                    return objects.iter_mut().try_for_each(|o| self.element(r, el, o));
                };
                let bases = self.members_of(r, &info, version, n)?;
                for (object, base) in objects.iter_mut().zip(bases) {
                    object.push_base(base);
                }
                return Ok(());
            }
            ElementKind::StdString if matches!(el.type_code(), 300 | 500) => {
                self.column(r, &CppType::Text(true), n)?
            }
            // One header for all of them, then each one's objects
            // (`TStreamerInfo::ReadBuffer`, `kStreamLoop`, of `narr`
            // objects).
            ElementKind::Loop { count } => {
                let h = read_header(r)?;
                let mut values = Vec::with_capacity(n);
                for object in objects.iter() {
                    let k = object.get(count).and_then(Value::as_i64).ok_or_else(|| {
                        Error::malformed(format!("count member {count} of {name} not read"))
                    })?;
                    let k = usize::try_from(k)
                        .map_err(|_| Error::malformed(format!("negative count {count} = {k}")))?;
                    values.push(Value::List(self.loop_items(r, el, k)?));
                }
                self.close_frame(r, h.end, name)?;
                values
            }
            ElementKind::Stl {
                container,
                value_type,
            } => {
                self.spend(r, value_type.len())?;
                let t = CppType::Template(Template::parse(container, value_type)?);
                self.column(r, &t, n)?
            }
            _ => {
                return objects.iter_mut().try_for_each(|o| self.element(r, el, o));
            }
        };
        let name = self.name(name);
        for (object, value) in objects.iter_mut().zip(values) {
            self.spend(r, size_of::<(Arc<str>, Value)>() + name.len())?;
            object.push_member(Arc::clone(&name), value);
        }
        Ok(())
    }

    /// `n` values of a type, one after the other: those of collections
    /// behind one header, which says whether they are member by member.
    fn column(&mut self, r: &mut RBuffer<'_>, t: &CppType<'_>, n: usize) -> Result<Vec<Value>> {
        if !t.has_header() {
            return self.values(r, t, n);
        }
        let h = read_header(r)?;
        let values = if let (CppType::Template(template), true) = (t, h.version & MEMBER_WISE != 0)
        {
            let items = self.items_class(r, template, h.version)?;
            let mut out = Vec::with_capacity(n.min(r.remaining()).min(ROOM));
            for _ in 0..n {
                self.spend(r, size_of::<Value>())?;
                out.push(self.items(r, &items)?);
            }
            out
        } else {
            self.values(r, t, n)?
        };
        self.close_frame(r, h.end, "collection")?;
        Ok(values)
    }

    /// `n` values of a type, without a header of their own.
    fn values(&mut self, r: &mut RBuffer<'_>, t: &CppType<'_>, n: usize) -> Result<Vec<Value>> {
        // Every value takes at least a byte: bound the allocation.
        let mut out = Vec::with_capacity(n.min(r.remaining()).min(ROOM));
        for _ in 0..n {
            self.spend(r, size_of::<Value>())?;
            out.push(self.in_column(r, t)?);
        }
        Ok(out)
    }

    /// The items of a collection streamed member by member: their type and
    /// class. Those of a map are pairs.
    fn items_class<'t>(
        &mut self,
        r: &mut RBuffer<'_>,
        t: &Template<'t>,
        stl: i16,
    ) -> Result<(CppType<'t>, ItemClass)> {
        // Its items' type is worked out from its name, however many items
        // it has: that costs as long as the name is long, empty or not.
        self.spend(r, t.args.len())?;
        let item = if t.is_map() {
            CppType::Template(Template::parse("pair", t.map_args())?)
        } else {
            match t.parts.as_slice() {
                [_] => CppType::at_depth(t.args, 1),
                _ => {
                    return Err(Error::unsupported(format!(
                        "member-wise std::{}<{}>",
                        t.container, t.args
                    )));
                }
            }
        };
        let class = self.item_class(r, &item, stl)?;
        Ok((item, class))
    }

    /// One collection of such items: how many, then their members.
    fn items(
        &mut self,
        r: &mut RBuffer<'_>,
        (item, class): &(CppType<'_>, ItemClass),
    ) -> Result<Value> {
        let n = r.read_count("collection size")?;
        // Of no items, nothing is written: not even their members' headers.
        let items = match n {
            0 => Vec::new(),
            n => self.member_wise(r, item, class, n)?,
        };
        // An entry of a map is its pair, as an item of a collection of
        // pairs is.
        Ok(Value::List(items))
    }

    /// The values of a member of the items of a split collection, up to
    /// the end of the entry: behind one header, if they are collections.
    pub(crate) fn rest(&mut self, r: &mut RBuffer<'_>, t: &CppType<'_>) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        if r.remaining() == 0 {
            return Ok(out);
        }
        let version = if t.has_header() {
            // The count is of what follows; all of it is read.
            r.skip(4)?;
            r.read_i16()?
        } else {
            0
        };
        if let (CppType::Template(template), true) = (t, version & MEMBER_WISE != 0) {
            let items = self.items_class(r, template, version)?;
            while r.remaining() > 0 {
                self.spend(r, size_of::<Value>())?;
                out.push(self.items(r, &items)?);
            }
            return Ok(out);
        }
        while r.remaining() > 0 {
            self.spend(r, size_of::<Value>())?;
            let before = r.remaining();
            out.push(self.in_column(r, t)?);
            if r.remaining() == before {
                return Err(Error::malformed("an item of no bytes"));
            }
        }
        Ok(out)
    }

    /// An STL collection: optional header, then the elements.
    fn stl(
        &mut self,
        r: &mut RBuffer<'_>,
        container: &str,
        args: &str,
        header: bool,
    ) -> Result<Value> {
        self.template(r, &Template::parse(container, args)?, header)
    }

    fn template(&mut self, r: &mut RBuffer<'_>, t: &Template<'_>, header: bool) -> Result<Value> {
        let (container, args) = (t.container, t.args);
        // Collections nest by their type, which is the file's.
        if self.depth >= MAX_DEPTH {
            return Err(too_deep("collections"));
        }
        let start = r.position();
        let (end, version) = if header {
            let h = read_header(r)?;
            (h.end, h.version)
        } else {
            (None, 0)
        };
        self.depth += 1;
        let body = super::deeper(self.deep, || self.stl_body(r, t, version));
        self.depth -= 1;
        match body {
            Ok(v) => {
                self.close_frame(r, end, container)?;
                Ok(v)
            }
            Err(e) if e.kind() == ErrorKind::Unsupported => {
                let Some(end) = end else { return Err(e) };
                r.seek(end)?;
                self.forget_since(r, start)?;
                self.spend(r, container.len() + args.len())?;
                let class = format!("{container}<{args}>");
                self.note(r, format!("kept a {class} undecoded: {e}"));
                let bytes = self.keep_undecoded(r, start, &class, None)?;
                Ok(Value::Opaque { class, bytes })
            }
            Err(e) => Err(e),
        }
    }

    fn stl_body(
        &mut self,
        r: &mut RBuffer<'_>,
        template: &Template<'_>,
        version: i16,
    ) -> Result<Value> {
        let member_wise = version & MEMBER_WISE != 0;
        let unsupported = |what: String| Err(Error::unsupported(what));
        let (container, args) = (template.container, template.args);
        match (container, template.parts.as_slice()) {
            (
                "vector" | "list" | "forward_list" | "deque" | "set" | "multiset" | "unordered_set"
                | "unordered_multiset",
                [item],
            ) => {
                if member_wise {
                    let items = self.items_class(r, template, version)?;
                    return self.items(r, &items);
                }
                let n = r.read_count("collection size")?;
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
            // ATLAS's container of pointers, streamed as a vector of its
            // items member by member.
            ("DataVector", [_]) if member_wise => {
                let items = self.items_class(r, template, version)?;
                self.items(r, &items)
            }
            // A third argument is a comparator: it changes nothing on disk.
            ("map" | "multimap" | "unordered_map" | "unordered_multimap", [key, value, ..]) => {
                // Object-wise (a member of an object, as ROOT writes
                // `TFormula::fParams`): the size, then key, value, key, …
                if !member_wise {
                    let n = r.read_count("map size")?;
                    // Its type is named only for its entries, whose cost is
                    // counted: an empty map of a long name, many times, is
                    // not to take as long as that many names.
                    if n == 0 {
                        return Ok(Value::List(Vec::new()));
                    }
                    let mut items = Vec::with_capacity(n.min(r.remaining()).min(ROOM));
                    // Of the key and the value: a comparator names no pair.
                    let class = pair_class(template.map_args());
                    for _ in 0..n {
                        self.spend(r, pair_cost(&class))?;
                        let k = self.value_of(r, key, false)?;
                        let v = self.value_of(r, value, false)?;
                        items.push(pair_value(&class, k, v));
                    }
                    return Ok(Value::List(items));
                }
                // Member-wise (a branch of a tree): all keys, then all values.
                let items = self.items_class(r, template, version)?;
                self.items(r, &items)
            }
            // std::bitset<N>: the number of bits, then one byte per bit.
            ("bitset", [_]) => {
                let n = r.read_count("bitset size")?;
                Ok(Value::Array(read_array(r, Scalar::Bool, n)?))
            }
            _ => unsupported(format!("std::{container}<{args}>")),
        }
    }

    /// A `TObject`, as a base.
    fn tobject(&mut self, r: &mut RBuffer<'_>) -> Result<DynObject> {
        let (unique_id, bits, pid) = read_tobject(r)?;
        let mut base = DynObject::with_version("TObject", 1)
            .with("fUniqueID", unique_id)
            .with("fBits", bits);
        // Of an object referred to: where its process ID is.
        if let Some((pid, at)) = pid {
            self.note_process(at, pid);
            base.set("fPID", pid);
        }
        Ok(base)
    }

    /// The index of a process ID among its file's, as a reference has it.
    fn process(&mut self, r: &mut RBuffer<'_>) -> Result<u16> {
        let at = r.position();
        let pid = r.read_u16()?;
        self.note_process(at, pid);
        Ok(pid)
    }

    fn note_process(&mut self, at: usize, pid: u16) {
        if self.watch.is_some() {
            self.processes.push((at, pid));
        }
    }

    /// The start of a hand-written collection: its header, the object with its
    /// `TObject` base, and its name.
    fn list_header(
        &mut self,
        r: &mut RBuffer<'_>,
        class: &str,
    ) -> Result<(Header, DynObject, String)> {
        let h = read_header(r)?;
        let mut obj = DynObject::with_version(class, h.version);
        if h.version > 2 {
            obj.push_base(self.tobject(r)?);
        }
        let name = if h.version > 1 {
            r.read_string()?
        } else {
            String::new()
        };
        Ok((h, obj, name))
    }

    /// A `TRefArray`: its name, how many, its lower bound, the index of the
    /// process ID of its objects, and their unique IDs (0: none).
    fn ref_array(&mut self, r: &mut RBuffer<'_>) -> Result<DynObject> {
        let class = "TRefArray";
        let h = read_header(r)?;
        let base = self.tobject(r)?;
        let name = r.read_string()?;
        let n = r.read_count("TRefArray size")?;
        let lower = r.read_i32()?;
        let pid = self.process(r)?;
        self.spend(r, n.saturating_mul(4))?;
        let uids = read_array(r, Scalar::U32, n)?;
        self.close_frame(r, h.end, class)?;
        // Its own members, pushed: `with` would set a referenced base's
        // `fPID` instead of the array's.
        let mut array = DynObject::with_version(class, h.version).with_base(base);
        array.push_member("fName", Value::String(name));
        array.push_member("fLowerBound", Value::I32(lower));
        array.push_member("fPID", Value::U16(pid));
        array.push_member("fUIDs", Value::Array(uids));
        Ok(array)
    }

    /// A `TExMap`, the map of 64-bit keys to 64-bit values ROOT keeps
    /// process IDs in: its keys and its values. Versions 2 and later store
    /// each pair's slot and hash too.
    fn ex_map(&mut self, r: &mut RBuffer<'_>) -> Result<DynObject> {
        let class = "TExMap";
        let h = read_header(r)?;
        let base = self.tobject(r)?;
        let slots = h.version >= 2;
        if slots {
            r.read_i32()?; // the table's size
        }
        let n = r.read_count("TExMap size")?;
        let each = if slots { 28 } else { 24 };
        if n.saturating_mul(each) > r.remaining() {
            return Err(Error::unexpected_eof("a TExMap past its bytes"));
        }
        self.spend(r, n.saturating_mul(16))?;
        let (mut keys, mut values) = (Vec::with_capacity(n), Vec::with_capacity(n));
        for _ in 0..n {
            if slots {
                r.read_i32()?; // the slot
            }
            r.read_u64()?; // the hash
            keys.push(r.read_i64()?);
            values.push(r.read_i64()?);
        }
        self.close_frame(r, h.end, class)?;
        Ok(DynObject::with_version(class, h.version)
            .with_base(base)
            .with("fKeys", Value::Array(Scalars::I64(keys)))
            .with("fValues", Value::Array(Scalars::I64(values))))
    }

    /// Classes whose streamers ROOT writes by hand.
    fn hand_written(&mut self, r: &mut RBuffer<'_>, class: &str) -> Result<Option<DynObject>> {
        if let Some(s) = tarray_scalar(class) {
            let n = r.read_count("array length")?;
            let values = read_array(r, s, n)?;
            let n = i32::try_from(n).map_err(|_| Error::malformed("array too long"))?;
            return Ok(Some(
                DynObject::with_version(class, 1)
                    .with("fN", n)
                    .with("fArray", values),
            ));
        }
        let obj = match class {
            "TObject" => self.tobject(r)?,
            // `TQObject::Streamer` (core/base/src/TQObject.cxx) reads and
            // writes nothing: as a base (of `TPad`), it takes no bytes.
            "TQObject" => DynObject::with_version(class, 1),
            // TRef: TObject (fUniqueID is the referenced object's id), then
            // the process-ID index, or, of an object of a UUID, the UUID.
            "TRef" => {
                let base = self.tobject(r)?;
                let bits = base.get("fBits").and_then(Value::as_i64).unwrap_or(0);
                let mut r#ref = DynObject::with_version(class, 1).with_base(base);
                // Its own members: `with` would set a referenced base's
                // `fPID` instead.
                if bits & i64::from(frame::HAS_UUID) != 0 {
                    r#ref.push_member("fUUID", Value::String(r.read_string()?));
                } else {
                    r#ref.push_member("fPID", Value::U16(self.process(r)?));
                }
                r#ref
            }
            "TRefArray" => self.ref_array(r)?,
            "TExMap" => self.ex_map(r)?,
            "TList" | "THashList" | "TObjArray" => self.collection(r, class)?,
            // `TCollection::Streamer`, which `THashTable` and
            // `TOrdCollection` (of version 0) stream with, and `TList`'s,
            // which `TSortedList` does (core/cont/src/TCollection.cxx,
            // TList.cxx).
            "TCollection" | "THashTable" | "TOrdCollection" | "TSortedList" => {
                self.collection(r, class)?
            }
            "TMap" => self.map(r)?,
            "TClonesArray" => self.clones(r)?,
            // The date and time packed in a `u32`, with no header.
            "TDatime" => DynObject::with_version(class, 1).with("fDatime", r.read_u32()?),
            "TBits" => self.bits(r)?,
            "TMatrixTSym<double>" => self.symmetric(r, class, Scalar::F64)?,
            "TMatrixTSym<float>" => self.symmetric(r, class, Scalar::F32)?,
            _ => return Ok(None),
        };
        // Process-ID indices, offset by the key's, as ROOT's streamers do.
        Ok(Some(self.offset_pid(obj)))
    }

    /// What an array of collections holds, when the one header of the
    /// array says they are streamed member by member: the class of their
    /// items, whose version follows the header once
    /// (`TStreamerInfo::ReadBuffer`, kSTL).
    fn member_wise_items<'t>(
        &mut self,
        r: &mut RBuffer<'_>,
        version: i16,
        item: &'t ElementKind,
    ) -> Result<Option<(CppType<'t>, ItemClass)>> {
        let ElementKind::Stl {
            container,
            value_type,
        } = item
        else {
            return Ok(None);
        };
        if version & MEMBER_WISE == 0 {
            return Ok(None);
        }
        self.spend(r, value_type.len())?;
        let t = Template::parse(container, value_type)?;
        self.items_class(r, &t, version).map(Some)
    }

    /// An array member (`ElementKind::Array`): its items, behind one header
    /// if `framed`.
    fn array(
        &mut self,
        r: &mut RBuffer<'_>,
        el: &StreamerElement,
        len: u32,
        item: &ElementKind,
        framed: bool,
    ) -> Result<Value> {
        let h = if framed { Some(read_header(r)?) } else { None };
        let len = usize::try_from(len).map_err(|_| Error::malformed("array too long"))?;
        let mut items = Vec::with_capacity(len.min(r.remaining()).min(ROOM));
        // Collections of a class streamed member by member: the one header
        // says so, and the class of their items follows it once.
        let member_wise = match (&h, item) {
            (Some(h), item) => self.member_wise_items(r, h.version, item)?,
            (None, _) => None,
        };
        for _ in 0..len {
            self.spend(r, size_of::<Value>())?;
            items.push(match &member_wise {
                Some(class) => self.items(r, class)?,
                None => self.array_item(r, el, item)?,
            });
        }
        if let Some(h) = h {
            self.close_frame(r, h.end, el.type_name())?;
        }
        Ok(Value::List(items))
    }

    /// An item of an array member (`ElementKind::Array`): an object with
    /// its header, a string, or a collection without a header of its own.
    fn array_item(
        &mut self,
        r: &mut RBuffer<'_>,
        el: &StreamerElement,
        item: &ElementKind,
    ) -> Result<Value> {
        match item {
            ElementKind::TString | ElementKind::StdString => Ok(Value::String(r.read_string()?)),
            ElementKind::Stl {
                container,
                value_type,
            } => {
                self.spend(r, value_type.len())?;
                self.stl(r, container, value_type, false)
            }
            ElementKind::Object | ElementKind::ObjectAny => self.object_value(r, el.class_name()),
            // `T* fX[n]`: a pointer each, behind its class tag, null ones too
            // (ALICE's `AliESDRun::fPHOSMatrix`).
            ElementKind::ObjectPointer => self.object_any(r),
            other => Err(Error::unsupported(format!(
                "arrays of members of kind {other:?}"
            ))),
        }
    }

    /// `TBits` (`TBits::Streamer`): its `TObject`, the number of bits and of
    /// bytes, then a byte that says whether the bytes follow.
    fn bits(&mut self, r: &mut RBuffer<'_>) -> Result<DynObject> {
        let class = "TBits";
        let h = read_header(r)?;
        let base = self.tobject(r)?;
        let nbits = r.read_u32()?;
        let nbytes = r.read_u32()?;
        let n = usize::try_from(nbytes).map_err(|_| Error::malformed("TBits size"))?;
        if u64::from(nbits) > u64::from(nbytes).saturating_mul(8) {
            return Err(Error::malformed(format!(
                "{nbits} bits in {nbytes} bytes of a TBits"
            )));
        }
        let bytes = if r.read_u8()? == 0 {
            Scalars::U8(Vec::new())
        } else {
            self.spend(r, n)?;
            read_array(r, Scalar::U8, n)?
        };
        self.close_frame(r, h.end, class)?;
        Ok(DynObject::with_version(class, h.version)
            .with_base(base)
            .with("fNbits", nbits)
            .with("fNbytes", nbytes)
            .with("fAllBits", Value::Array(bytes)))
    }

    /// `TMatrixTSym` (`TMatrixTSym::Streamer`): its `TMatrixTBase` with its
    /// header, then the upper triangle, row by row, after the byte count.
    /// The elements are the whole matrix, as `TMatrixT`'s are.
    fn symmetric(&mut self, r: &mut RBuffer<'_>, class: &str, scalar: Scalar) -> Result<DynObject> {
        let base_class = if scalar == Scalar::F32 {
            "TMatrixTBase<float>"
        } else {
            "TMatrixTBase<double>"
        };
        let base = self.object(r, base_class)?;
        let dim = |member: &str| {
            base.get(member)
                .and_then(Value::as_i64)
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(|| Error::malformed(format!("{member} of a symmetric matrix")))
        };
        let (rows, cols, elements) = (dim("fNrows")?, dim("fNcols")?, dim("fNelems")?);
        if rows != cols || rows.checked_mul(cols) != Some(elements) {
            return Err(Error::malformed(format!(
                "a symmetric matrix of {rows} by {cols} with {elements} elements"
            )));
        }
        // The triangle is in the buffer: what it unfolds to is bounded by it.
        if triangle(rows).saturating_mul(scalar.size()) > r.remaining() {
            return Err(Error::unexpected_eof("the triangle of a symmetric matrix"));
        }
        self.spend(r, elements.saturating_mul(scalar.size()))?;
        let mut full = vec![0.0; elements];
        for i in 0..rows {
            let row = read_array(r, scalar, rows - i)?;
            for k in 0..rows - i {
                let v = row.get_f64(k).unwrap_or_default();
                let j = i + k;
                for at in [i * rows + j, j * rows + i] {
                    if let Some(cell) = full.get_mut(at) {
                        *cell = v;
                    }
                }
            }
        }
        let values = if scalar == Scalar::F32 {
            #[expect(clippy::cast_possible_truncation, reason = "f32s read as f64s")]
            Scalars::F32(full.into_iter().map(|v| v as f32).collect())
        } else {
            Scalars::F64(full)
        };
        Ok(DynObject::with_version(class, base.version())
            .with_base(base)
            .with("fElements", Value::Array(values)))
    }

    /// `TMap` (`TMap::Streamer`): like a collection, but a key and a value,
    /// both pointers, per entry. Each entry is read as a pair, of `first`
    /// and `second`, as `std::map` entries are.
    fn map(&mut self, r: &mut RBuffer<'_>) -> Result<DynObject> {
        let class = "TMap";
        let (h, mut obj, name) = self.list_header(r, class)?;
        let n = r.read_count("map size")?;
        // Each entry takes at least eight bytes: bound the allocation.
        let mut items = Vec::with_capacity((n.min(r.remaining() / 8)).min(ROOM));
        for _ in 0..n {
            self.spend(r, pair_cost(TMAP_PAIR))?;
            let key = self.object_any(r)?;
            let value = self.object_any(r)?;
            items.push(pair_value(TMAP_PAIR, key, value));
        }
        self.close_frame(r, h.end, class)?;
        obj.push_member("fName", Value::String(name));
        obj.push_member("fObjects", Value::List(items));
        Ok(obj)
    }

    /// `TClonesArray` (`TClonesArray::Streamer`): the name and the version of
    /// the class of its objects, then those, member by member unless
    /// `kBypassStreamer` is off; each behind a byte then, 0 for none.
    fn clones(&mut self, r: &mut RBuffer<'_>) -> Result<DynObject> {
        const BYPASS: i64 = 1 << 12;
        let (h, mut obj, name) = self.list_header(r, "TClonesArray")?;
        let bits = obj
            .base("TObject")
            .and_then(|base| base.get("fBits"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let of = r.read_string()?;
        let (class, version) = of.split_once(';').unwrap_or((&of, "0"));
        let version: i16 = version.parse().unwrap_or(0);
        // As ROOT does: older versions wrote it negative.
        let n = usize::try_from(r.read_i32()?.unsigned_abs())
            .map_err(|_| Error::malformed("collection too large"))?;
        let lower_bound = r.read_i32()?;
        let mut items = Vec::new();
        if n > 0 && bits & BYPASS != 0 {
            let info = self.info(class, version, Said::Nothing)?.ok_or_else(|| {
                Error::unsupported(format!("no description of class {class} version {version}"))
            })?;
            let objects = self.members_of(r, &info, version, n)?;
            items.extend(objects.into_iter().map(|o| Value::Object(Box::new(o))));
        } else {
            for _ in 0..n {
                self.spend(r, size_of::<Value>())?;
                items.push(if r.read_u8()? == 0 {
                    Value::Null
                } else {
                    self.object_value(r, class)?
                });
            }
        }
        self.close_frame(r, h.end, "TClonesArray")?;
        obj.push_member("fName", Value::String(name));
        obj.push_member("fClass", Value::String(of));
        obj.push_member("fLowerBound", Value::I32(lower_bound));
        obj.push_member("fObjects", Value::List(items));
        Ok(obj)
    }

    /// `TList`, `THashList` and `TObjArray`.
    fn collection(&mut self, r: &mut RBuffer<'_>, class: &str) -> Result<DynObject> {
        let (h, mut obj, name) = self.list_header(r, class)?;
        let n = r.read_count("collection size")?;
        let is_array = class == "TObjArray";
        let lower_bound = if is_array { r.read_i32()? } else { 0 };
        // Each entry takes at least four bytes: bound the allocation.
        let mut items = Vec::with_capacity((n.min(r.remaining() / 4)).min(ROOM));
        let mut options = Vec::new();
        for _ in 0..n {
            self.spend(r, 2 * size_of::<Value>())?;
            let item = self.object_any(r)?;
            if self.items != Items::LeftOut {
                items.push(item);
            }
            if !is_array && let Some(option) = read_link_option(r, h.version)? {
                options.push(Value::String(option));
            }
        }
        self.close_frame(r, h.end, class)?;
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

/// What a decoder registered for `class` read, where an object is needed.
fn into_object(v: Value, class: &str) -> Result<DynObject> {
    match v {
        Value::Object(o) => Ok(*o),
        v => Err(Error::type_mismatch(format!(
            "the decoder of {class} read {}, where an object of it is",
            v.type_name()
        ))),
    }
}

/// No decoders: those of a decoder the reader gave none.
fn no_decoders() -> &'static Decoders {
    static NONE: std::sync::OnceLock<Decoders> = std::sync::OnceLock::new();
    NONE.get_or_init(Decoders::default)
}

impl Nested for Decoder<'_> {
    fn object(&mut self, r: &mut RBuffer<'_>, class: &str) -> Result<DynObject> {
        Decoder::object(self, r, class)
    }
    fn whole(&mut self, r: &mut RBuffer<'_>, class: &str) -> Result<Value> {
        Decoder::whole(self, r, class)
    }
    fn pointer(&mut self, r: &mut RBuffer<'_>) -> Result<Value> {
        self.object_any(r)
    }
    fn value(&mut self, r: &mut RBuffer<'_>, type_name: &str) -> Result<Value> {
        self.spend(r, type_name.len())?;
        self.value_of(r, &CppType::parse(type_name), true)
    }
    fn finish(&mut self, r: &mut RBuffer<'_>, end: Option<usize>, class: &str) -> Result<()> {
        self.close_frame(r, end, class)
    }
    fn note(&mut self, r: &RBuffer<'_>, message: String) {
        Decoder::note(self, r, message);
    }
    fn pid_offset(&self) -> u16 {
        self.unplaced.set(true);
        self.pid_offset
    }
    fn process(&mut self, r: &mut RBuffer<'_>) -> Result<u16> {
        Ok(Decoder::process(self, r)?.wrapping_add(self.pid_offset))
    }
    fn spend(&mut self, r: &RBuffer<'_>, bytes: usize) -> Result<()> {
        Decoder::spend(self, r, bytes)
    }
    fn keep(&mut self, id: u32, what: Arc<dyn Any + Send + Sync>) {
        self.kept.insert(id, what);
    }
    fn kept(&self, id: u32) -> Option<Arc<dyn Any + Send + Sync>> {
        self.kept.get(&id).cloned()
    }
}

/// The option a `TList` (and `THashList`) writes after each entry, from
/// version 4 on; its long form, byte 255 then a 32-bit length, from version
/// 5 (`TList::Streamer`). Geant4's g4tools writes version 4.
pub(crate) fn read_link_option(r: &mut RBuffer<'_>, version: i16) -> Result<Option<String>> {
    match version {
        ..=3 => Ok(None),
        4 => {
            let n = r.read_u8()?;
            Ok(Some(
                String::from_utf8_lossy(r.take(usize::from(n))?).into_owned(),
            ))
        }
        _ => r.read_string().map(Some),
    }
}

/// How the items of a `TStreamerLoop` are streamed
/// (`TStreamerInfo::ReadBuffer`, `kStreamLoop`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum LoopItems {
    /// `T* fX //[fN]`: objects in place, each by its class's streamer.
    Objects,
    /// `T** fX //[fN]`: pointers, each behind a class tag
    /// (`TBufferFile::ReadFastArray(void**, …)`, then `ReadObjectAny`).
    Pointers,
    /// `TString* fX //[fN]`: strings, by `TString::Streamer`, without a
    /// header each.
    Strings,
}

impl LoopItems {
    pub(crate) fn of(el: &StreamerElement) -> Self {
        if el.type_name().trim_end().ends_with("**") {
            Self::Pointers
        } else if el.class_name() == "TString" {
            Self::Strings
        } else {
            Self::Objects
        }
    }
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
pub(crate) fn read_array(r: &mut RBuffer<'_>, s: Scalar, n: usize) -> Result<Scalars> {
    let mut a = super::empty_array(s);
    read_array_into(r, s, n, &mut a)?;
    Ok(a)
}

/// [`read_array`], appended to `dst`.
pub(crate) fn read_array_into(
    r: &mut RBuffer<'_>,
    scalar: Scalar,
    n: usize,
    dst: &mut Scalars,
) -> Result<()> {
    if n.checked_mul(scalar.size())
        .is_none_or(|b| b > r.remaining())
    {
        return Err(Error::unexpected_eof(format!(
            "array of {n} values runs past the end of the object"
        )));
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
        (Scalar::Bool, Scalars::Bool(v)) => v.extend(r.take(n)?.iter().map(|&b| b != 0)),
        (Scalar::I8, Scalars::I8(v)) => chunks!(v, i8),
        (Scalar::U8, Scalars::U8(v)) => v.extend_from_slice(r.take(n)?),
        (Scalar::I16, Scalars::I16(v)) => chunks!(v, i16),
        (Scalar::U16, Scalars::U16(v)) => chunks!(v, u16),
        (Scalar::I32, Scalars::I32(v)) => chunks!(v, i32),
        (Scalar::U32, Scalars::U32(v)) => chunks!(v, u32),
        (Scalar::I64, Scalars::I64(v)) => chunks!(v, i64),
        (Scalar::U64, Scalars::U64(v)) => chunks!(v, u64),
        (Scalar::F32, Scalars::F32(v)) => chunks!(v, f32),
        (Scalar::F64, Scalars::F64(v)) => chunks!(v, f64),
        (Scalar::Float16(p), Scalars::F32(v)) => {
            v.reserve(n);
            for _ in 0..n {
                v.push(narrow(read_packed(r, p)?));
            }
        }
        (Scalar::Double32(p), Scalars::F64(v)) => {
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
    /// A pointer to an object of a class (the class it names): a class
    /// tag, then the object, or null.
    Pointer(&'t str),
    /// Nested deeper than collections may be.
    TooDeep,
    /// Of more arguments than are parsed ([`MAX_MARKS`]).
    TooLong,
}

/// `container<args>`.
#[derive(Debug)]
pub(crate) struct Template<'t> {
    pub(super) container: &'t str,
    pub(super) args: &'t str,
    pub(super) parts: Vec<CppType<'t>>,
    /// Its name as the class of a tag, if it is a collection behind a
    /// pointer (`vector<int>*`). A member's pointer is streamed as the
    /// collection (kSTLp), and so are those of a column of members; one a
    /// collection holds is behind a tag, or null (`WriteObjectAny`).
    pub(super) pointee: Option<&'t str>,
}

impl<'t> CppType<'t> {
    /// What a collection, not a map, holds.
    pub(crate) fn items(&self) -> Option<&Self> {
        match self {
            Self::Template(t) => match (t.container, t.parts.as_slice()) {
                (
                    "vector" | "list" | "forward_list" | "deque" | "set" | "multiset"
                    | "unordered_set" | "unordered_multiset",
                    [item],
                ) => Some(item),
                _ => None,
            },
            _ => None,
        }
    }

    pub(crate) fn parse(name: &'t str) -> Self {
        Self::at_depth(name, 0)
    }

    /// The type `name`, `depth` collections deep.
    fn at_depth(name: &'t str, depth: u32) -> Self {
        Commas::of(name).map_or(Self::TooLong, |commas| Self::nested(name, depth, &commas))
    }

    /// The type of a part of a name, `depth` collections deep; `commas` are
    /// those of the whole name. Not by recursion: a name is as deep as the
    /// file makes it, and is parsed wherever an object is, however much of
    /// the stack is left.
    fn nested(name: &'t str, depth: u32, commas: &Commas) -> Self {
        // The templates around the part being parsed, the outermost first,
        // each with the parts of it left to parse.
        let mut around: Vec<Open<'t>> = Vec::new();
        let mut name = name;
        loop {
            let deep = u32::try_from(around.len()).map_or(MAX_DEPTH, |n| depth + n);
            let mut parsed = match Self::outermost(name, deep, commas) {
                Ok(whole) => whole,
                Err(mut open) => {
                    // There is a first part, if only an empty one.
                    let Some(first) = open.left.next() else {
                        return Self::TooLong;
                    };
                    around.push(open);
                    name = first;
                    continue;
                }
            };
            // The part is the last of as many templates as it ends.
            loop {
                let Some(mut open) = around.pop() else {
                    return parsed;
                };
                open.template.parts.push(parsed);
                if let Some(next) = open.left.next() {
                    around.push(open);
                    name = next;
                    break;
                }
                parsed = open.close();
            }
        }
    }

    /// A type that is no template to parse, or the template it is.
    fn outermost(name: &'t str, depth: u32, commas: &Commas) -> Result<Self, Open<'t>> {
        // The `*`s are taken off in a loop: a name may have 100 000 of them.
        let mut t = name.trim().trim_start_matches("std::");
        let mut stars = false;
        while let Some(pointee) = t.strip_suffix('*') {
            t = pointee.trim().trim_start_matches("std::");
            stars = true;
        }
        // A pointer, but to a collection: see `Open::close`.
        let named = |whole| Ok(if stars { Self::Pointer(t) } else { whole });
        if let Some(s) = Scalar::from_type_name(t) {
            return named(Self::Scalar(s));
        }
        // A pointer to a `std::string` is the string alone, a null one an
        // empty string, as ROOT 6.42 writes one a collection holds (and a
        // member's, kSTLp, behind the header of a string); one to a
        // `TString` is a pointer to an object, behind a class tag.
        if t == "string" {
            return Ok(Self::Text(true));
        }
        if t == "TString" {
            return named(Self::Text(false));
        }
        match split_template(t) {
            // A class in a template (`A<B>::C`) is a class.
            Some(_) if !t.ends_with('>') => named(Self::Class(t)),
            Some(_) if depth >= MAX_DEPTH => named(Self::TooDeep),
            // A tuple is described in the file, as classes are.
            Some((container, args)) if container != "tuple" => {
                let (template, parts) = Template::unparsed(container, args, commas);
                Err(Open {
                    template,
                    left: parts.into_iter(),
                    pointee: stars.then_some(t),
                })
            }
            _ => named(Self::Class(t)),
        }
    }

    /// Whether it is a pointer to a collection, which a collection holds
    /// behind a class tag.
    pub(crate) fn is_pointer_to_collection(&self) -> bool {
        matches!(self, Self::Template(t) if t.pointee.is_some())
    }

    /// Whether values of it, one after the other, share a header.
    pub(crate) fn has_header(&self) -> bool {
        match self {
            Self::Text(true) | Self::TooDeep | Self::TooLong => true,
            Self::Template(t) => t.container != "pair",
            _ => false,
        }
    }

    /// Whether it is an STL collection, and not a pair or a bitset.
    fn is_collection(&self) -> bool {
        self.items().is_some() || matches!(self, Self::Template(t) if t.is_map())
    }
}

/// Whether a type is a collection this decoder reads as one, and not a
/// class (a pair, `KeyedContainer<…>`, `ElementLink<…>`).
pub(crate) fn names_collection(type_name: &str) -> bool {
    matches!(
        CppType::parse(type_name),
        CppType::Template(t) if t.is_collection_kind() && t.container != "pair"
    )
}

/// The version of a collection from which one streamed member by member
/// says what version of their class its items are of.
const ITEM_CLASS_VERSION: i16 = 8;

/// What a collection streamed member by member holds.
enum ItemClass {
    /// A class, at the version its objects have: none, for one without.
    Described(Arc<StreamerInfo>, i16),
    Pair,
    Missing(String),
}

/// ROOT's classes with a streamer of their own (`TClass`'s
/// `HasCustomStreamerMember`, asked of ROOT 6.40), as bases: the parts of
/// the objects of a collection are streamed with it, one by one.
const OWN_STREAMERS: &[&str] = &[
    "TArray",
    "TExMap",
    "TRefArray",
    "TAttAxis",
    "TAttPad",
    "TAxis",
    "TBox",
    "TBranch",
    "TClonesArray",
    "TCollection",
    "TDatime",
    "TEntryList",
    "TEventList",
    "TF1",
    "TFormula",
    "TGraph",
    "TGraph2D",
    "TGraphErrors",
    "TH1",
    "TH2",
    "TH2D",
    "TH3",
    "TLeaf",
    "TLine",
    "TList",
    "THashList",
    "TLorentzVector",
    "TMap",
    "TMarker",
    "TMatrixT<double>",
    "TMatrixTBase<double>",
    "TNamed",
    "TObjArray",
    "TObject",
    "TPad",
    "TParticle",
    "TPave",
    "TPaveText",
    "TPolyLine",
    "TProfile",
    "TQObject",
    "TRef",
    "TSeqCollection",
    "TSpline",
    "TText",
    "TTree",
    "TUrl",
    "TVector2",
    "TVector3",
    "TVectorT<double>",
];

fn has_own_streamer(class: &str) -> bool {
    tarray_scalar(class).is_some() || is_not_implemented(class) || OWN_STREAMERS.contains(&class)
}

impl<'t> Template<'t> {
    /// Whether it is a container this decoder reads as one, rather than a
    /// class of a template.
    fn is_collection_kind(&self) -> bool {
        matches!(
            self.container,
            "vector"
                | "list"
                | "forward_list"
                | "deque"
                | "set"
                | "multiset"
                | "unordered_set"
                | "unordered_multiset"
                | "map"
                | "multimap"
                | "unordered_map"
                | "unordered_multimap"
                | "bitset"
                | "pair"
                | "DataVector"
        )
    }

    /// Its name as a class, as ROOT names one: `> >` at the end.
    pub(super) fn class_name(&self) -> String {
        let space = if self.args.ends_with('>') { " " } else { "" };
        format!("{}<{}{space}>", self.container, self.args)
    }

    fn is_map(&self) -> bool {
        matches!(
            self.container,
            "map" | "multimap" | "unordered_map" | "unordered_multimap"
        ) && self.parts.len() >= 2
    }

    /// The types of a map's keys and values: its arguments without those
    /// after them.
    fn map_args(&self) -> &'t str {
        let args = split_args(self.args);
        match args.as_slice() {
            [_, value, _, ..] => {
                // Up to the end of the second one.
                let end = value.as_ptr().addr() - self.args.as_ptr().addr() + value.len();
                self.args.get(..end).unwrap_or(self.args)
            }
            _ => self.args,
        }
    }

    /// `container<args>`; an error if it has too many arguments to parse.
    pub(super) fn parse(container: &'t str, args: &'t str) -> Result<Self> {
        let commas = Commas::of(args).ok_or_else(too_many_arguments)?;
        let (mut template, parts) = Self::unparsed(container, args, &commas);
        let parts = parts.into_iter();
        template.parts = parts.map(|p| CppType::nested(p, 1, &commas)).collect();
        Ok(template)
    }

    /// The template without its parts, and their names; `commas` are those of
    /// the whole name it is in.
    fn unparsed(container: &'t str, args: &'t str, commas: &Commas) -> (Self, Vec<&'t str>) {
        let (container, is_sequence) = streamed_container(container);
        let mut parts = commas.split(args);
        let args = match parts.as_slice() {
            [first, _, ..] if is_sequence => *first,
            _ => args,
        };
        if is_sequence {
            parts.truncate(1);
        }
        let template = Self {
            container,
            args,
            parts: Vec::with_capacity(parts.len()),
            pointee: None,
        };
        (template, parts)
    }
}

/// A template being parsed.
struct Open<'t> {
    template: Template<'t>,
    /// The parts not parsed yet.
    left: std::vec::IntoIter<&'t str>,
    /// Its name, if it is behind a pointer.
    pointee: Option<&'t str>,
}

impl<'t> Open<'t> {
    /// The template, its parts parsed. A pointer to a class of a template
    /// (`BaseHolder<reco::Track>*`) is a pointer; one to a collection
    /// (`vector<Foo>*`, kSTLp), or to a pointer to it, is the collection,
    /// which says it is behind one.
    fn close(self) -> CppType<'t> {
        let Self {
            mut template,
            pointee,
            ..
        } = self;
        let is_collection = template.is_collection_kind() && template.container != "pair";
        if let Some(class) = pointee.filter(|_| !is_collection) {
            return CppType::Pointer(class);
        }
        template.pointee = pointee;
        CppType::Template(template)
    }
}

/// A sequence as it is streamed: `ROOT::VecOps::RVec<T>` as `vector<T>`
/// (ROOT gives it the collection proxy of a vector), and only the first
/// argument of a vector, list, deque or set, whose others (an allocator such
/// as `ROOT::Detail::VecOps::RAdoptAllocator<T>`, a comparator) change
/// nothing on disk. uproot's `_parse_ignore_extra_arguments` does the same.
pub(crate) fn sequence_of<'t>(container: &'t str, args: &'t str) -> (&'t str, &'t str) {
    let (container, is_sequence) = streamed_container(container);
    match split_args(args).as_slice() {
        [first, _, ..] if is_sequence => (container, *first),
        _ => (container, args),
    }
}

/// The container a collection is streamed as, and whether it is a sequence,
/// of which only the first argument counts ([`sequence_of`]).
fn streamed_container(container: &str) -> (&str, bool) {
    let container = match container.trim_start_matches("ROOT::") {
        "VecOps::RVec" | "RVec" => "vector",
        _ => container,
    };
    let is_sequence = matches!(
        container,
        "vector"
            | "list"
            | "forward_list"
            | "deque"
            | "set"
            | "multiset"
            | "unordered_set"
            | "unordered_multiset"
    );
    (container, is_sequence)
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

/// The commas of a type's name, found in one pass over it: the arguments of
/// each template in it are then split without reading them again.
/// [`split_args`] at each level reads the innermost name once a level, up to
/// [`MAX_DEPTH`] times. What is nested deeper is left out: no template there
/// is split.
pub(super) struct Commas {
    /// The address the name starts at.
    start: usize,
    /// Where each `<` and `>` is, and how deep the name is after it.
    brackets: Vec<(usize, i64)>,
    /// How deep each comma is, and where: in this order, those of one
    /// depth together.
    by_depth: Vec<(i64, usize)>,
}

impl Commas {
    /// `None` if there are more than [`MAX_MARKS`] to keep.
    pub(super) fn of(name: &str) -> Option<Self> {
        let (mut brackets, mut by_depth) = (Vec::new(), Vec::new());
        let mut depth = 0_i64;
        for (i, c) in name.bytes().enumerate() {
            match c {
                b'<' => depth += 1,
                b'>' => depth -= 1,
                b',' => {}
                _ => continue,
            }
            if depth > i64::from(MAX_DEPTH) {
                continue;
            }
            if brackets.len() + by_depth.len() >= MAX_MARKS {
                return None;
            }
            if c == b',' {
                by_depth.push((depth, i));
            } else {
                brackets.push((i, depth));
            }
        }
        by_depth.sort_unstable();
        Some(Self {
            start: name.as_ptr().addr(),
            brackets,
            by_depth,
        })
    }

    /// [`split_args`] of `args`, a part of the name.
    pub(super) fn split<'t>(&self, args: &'t str) -> Vec<&'t str> {
        let at = args.as_ptr().addr().saturating_sub(self.start);
        let before = self.brackets.partition_point(|&(i, _)| i < at);
        let depth = before
            .checked_sub(1)
            .and_then(|last| self.brackets.get(last))
            .map_or(0, |&(_, depth)| depth);
        let first = self.by_depth.partition_point(|&comma| comma < (depth, at));
        let mut out = Vec::new();
        let mut from = 0;
        for &(d, i) in self.by_depth.get(first..).unwrap_or_default() {
            let i = i.saturating_sub(at);
            if d != depth || i >= args.len() {
                break;
            }
            out.push(args.get(from..i).unwrap_or_default().trim());
            from = i + 1;
        }
        out.push(args.get(from..).unwrap_or_default().trim());
        out
    }
}

/// How many elements the upper triangle of an `n` by `n` matrix has.
fn triangle(n: usize) -> usize {
    n * (n + 1) / 2
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::buffer::WBuffer;
    use crate::streamer::encode::Encoder;
    use crate::streamer::undecoded::{Read, Unsure};

    /// A `TList`'s link option: none before version 4; a byte of length
    /// (255 a length like another) in version 4; 255 then a 32-bit length
    /// from version 5.
    #[test]
    fn link_options_by_version() {
        let read = |bytes: &[u8], version| {
            let mut r = RBuffer::new(bytes, 0);
            let option = read_link_option(&mut r, version).expect("option");
            (option, r.position())
        };
        let short = [2, b'o', b'k', 9];
        assert_eq!(read(&short, 3), (None, 0));
        assert_eq!(read(&short, 4), (Some("ok".to_owned()), 3));
        assert_eq!(read(&short, 5), (Some("ok".to_owned()), 3));
        let mut long = vec![255];
        long.extend_from_slice(&3_u32.to_be_bytes());
        long.extend_from_slice(b"abc");
        long.resize(300, b'x');
        let (v4, at) = read(&long, 4);
        assert_eq!((v4.map(|s| s.len()), at), (Some(255), 256));
        assert_eq!(read(&long, 5), (Some("abc".to_owned()), 8));
    }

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
        assert!(
            d.info("TNamed", 1, Said::Nothing)
                .expect("one layout")
                .is_some()
        );
        assert!(
            d.info("TNamed", 9, Said::Nothing)
                .expect("one layout")
                .is_none()
        );
        assert!(
            d.info("TNamed", 0, Said::Nothing)
                .expect("one layout")
                .is_some()
        );
        assert!(
            d.info("TNamed", -1, Said::Nothing)
                .expect("one layout")
                .is_some()
        );
    }

    /// An object of no bytes after its version has no members, of a
    /// version described or not: alone in its bytes, without a byte count
    /// (split, as CMS's `edm::RefCore::CheckTransientOnWrite`), or with
    /// one; without one, so is any of a class described with none. An
    /// object with bytes is not decoded with another version's
    /// description.
    #[test]
    fn objects_of_nothing_need_no_description() {
        let marker = StreamerInfo::new_class(9, "Marker", 4, Vec::new(), |_, _| None);
        let set = StreamerSet::new(vec![marker]);
        let read = |bytes: &[u8]| {
            let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
            let mut r = RBuffer::new(bytes, 0);
            d.object(&mut r, "Marker")
                .map(|o| (o.version(), r.remaining()))
        };
        assert_eq!(read(&[0, 3]).expect("version alone"), (3, 0));
        assert_eq!(read(&[0, 4]).expect("described"), (4, 0));
        assert_eq!(read(&[0x40, 0, 0, 2, 0, 3]).expect("counted"), (3, 0));
        // Bytes after it, of a version not described: refused.
        let e = read(&[0x40, 0, 0, 3, 0, 3, 7]).expect_err("a member");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        // Alone in its bytes, of a class described with members.
        let filled = || {
            StreamerInfo::new_class(
                9,
                "Filled",
                4,
                vec![StreamerElement::new_scalar("fN", Scalar::I32)],
                |_, _| None,
            )
        };
        let filled_set = StreamerSet::new(vec![filled()]);
        let mut d = Decoder::new(&filled_set, super::super::builtin(), OnMismatch::Fail);
        let alone = d.object(&mut RBuffer::new(&[0, 3], 0), "Filled");
        assert_eq!(alone.expect("alone").version(), 3);
        // Without a byte count, of a class described with no member: items
        // one after another, each its version, said to be.
        let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
        let mut r = RBuffer::new(&[0, 3, 0, 3], 0);
        for _ in 0..2 {
            assert_eq!(d.object(&mut r, "Marker").expect("item").version(), 3);
        }
        // The first is taken to be empty, and said to be; the last ends the
        // bytes, so is.
        assert_eq!(d.diagnostics.len(), 1);
        // Of a class described with members, at one version of two, refused.
        let marker = StreamerInfo::new_class(9, "Filled", 5, Vec::new(), |_, _| None);
        let set = StreamerSet::new(vec![filled(), marker]);
        let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
        let e = d
            .object(&mut RBuffer::new(&[0, 3, 0, 0, 0, 7], 0), "Filled")
            .expect_err("a member");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        let set = StreamerSet::new(vec![filled()]);
        let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
        let e = d
            .object(&mut RBuffer::new(&[0, 3, 0, 0, 0, 7], 0), "Filled")
            .expect_err("a member");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        // One byte: no version.
        assert_eq!(
            read(&[0]).expect_err("short").kind(),
            ErrorKind::UnexpectedEof
        );
    }

    /// A `TExMap` of each layout: version 1, keys and values with their
    /// hashes; version 3, with their slots too. A count past its bytes is
    /// refused.
    #[test]
    fn ex_maps_read_their_keys_and_values() {
        // Its bytes, and `after` them others of the buffer.
        let map = |version: u16, pairs: &[(i64, i64)], claimed: u32, after: &[u8]| {
            let mut body = version.to_be_bytes().to_vec();
            body.extend_from_slice(&[0, 1, 0, 0, 0, 0, 3, 0, 0, 0]); // TObject
            if version >= 2 {
                body.extend_from_slice(&16_i32.to_be_bytes()); // the size
            }
            body.extend_from_slice(&claimed.to_be_bytes());
            for (slot, &(key, value)) in (0_i32..).zip(pairs) {
                if version >= 2 {
                    body.extend_from_slice(&slot.to_be_bytes());
                }
                body.extend_from_slice(&7_u64.to_be_bytes()); // the hash
                body.extend_from_slice(&key.to_be_bytes());
                body.extend_from_slice(&value.to_be_bytes());
            }
            let mut bytes = (0x4000_0000_u32 | u32::try_from(body.len()).expect("small"))
                .to_be_bytes()
                .to_vec();
            bytes.extend_from_slice(&body);
            bytes.extend_from_slice(after);
            let none = StreamerSet::default();
            let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail);
            d.object(&mut RBuffer::new(&bytes, 0), "TExMap")
        };
        for version in [1, 3] {
            let m = map(version, &[(5, -1), (9, 1 << 40)], 2, &[]).expect("a map");
            assert_eq!(
                m.get("fKeys"),
                Some(&Value::Array(Scalars::I64(vec![5, 9])))
            );
            assert_eq!(
                m.get("fValues"),
                Some(&Value::Array(Scalars::I64(vec![-1, 1 << 40])))
            );
            let e = map(version, &[(5, -1)], 1000, &[]).expect_err("past its bytes");
            assert_eq!(e.kind(), ErrorKind::UnexpectedEof);
            // Bytes after it are not its own.
            let m = map(version, &[(5, -1)], 1, &[0; 64]).expect("a map and more");
            assert_eq!(m.get("fKeys"), Some(&Value::Array(Scalars::I64(vec![5]))));
        }
    }

    /// A `TBits` is read by its own streamer, which refuses more bits than
    /// its bytes hold; its description alone would not.
    #[test]
    fn bits_past_their_bytes_are_refused() {
        let mut body = vec![0, 1]; // the version
        body.extend_from_slice(&[0, 1, 0, 0, 0, 0, 3, 0, 0, 0]); // TObject
        body.extend_from_slice(&100_u32.to_be_bytes()); // fNbits
        body.extend_from_slice(&1_u32.to_be_bytes()); // fNbytes
        body.extend_from_slice(&[1, 0xff]); // fAllBits
        let mut bytes = (0x4000_0000_u32 | u32::try_from(body.len()).expect("small"))
            .to_be_bytes()
            .to_vec();
        bytes.extend_from_slice(&body);
        let none = StreamerSet::default();
        let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail);
        let e = d
            .object(&mut RBuffer::new(&bytes, 0), "TBits")
            .expect_err("100 bits in a byte");
        assert!(e.to_string().contains("100 bits in 1 bytes"), "{e}");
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

    /// `RVec<T>` and a vector with an allocator of its own are streamed as
    /// `vector<T>`; a list's other arguments change nothing on disk.
    #[test]
    fn rvecs_and_allocators_read_as_vectors() {
        let none = StreamerSet::default();
        let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail);
        // vector<float> {1.5, -2}: byte count, version 9, size, values.
        let mut v = 0x4000_000E_u32.to_be_bytes().to_vec();
        v.extend_from_slice(&9_u16.to_be_bytes());
        v.extend_from_slice(&2_i32.to_be_bytes());
        v.extend_from_slice(&1.5_f32.to_be_bytes());
        v.extend_from_slice(&(-2.0_f32).to_be_bytes());
        for (container, args) in [
            ("ROOT::VecOps::RVec", "float"),
            ("RVec", "float"),
            (
                "vector",
                "float,ROOT::Detail::VecOps::RAdoptAllocator<float>",
            ),
            ("vector", "float, std::allocator<float> "),
            ("set", "float,std::less<float>"),
        ] {
            let got = d
                .stl(&mut RBuffer::new(&v, 0), container, args, true)
                .unwrap_or_else(|e| unreachable!("{container}<{args}>: {e}"));
            assert_eq!(
                got,
                Value::Array(Scalars::F32(vec![1.5, -2.0])),
                "{container}<{args}>"
            );
        }
        let parsed = CppType::parse("ROOT::VecOps::RVec<vector<int,allocator<int> > >");
        let inner = parsed.items().and_then(CppType::items);
        assert!(
            matches!(inner, Some(CppType::Scalar(Scalar::I32))),
            "{parsed:?}"
        );
        // What its items are of is named without the rest.
        let template = Template::parse("vector", "int,allocator<int>").expect("short");
        assert_eq!(template.args, "int");
        let template = Template::parse("map", "int,float").expect("short");
        assert_eq!(template.args, "int,float");
        assert_eq!(
            sequence_of("vector", "int,allocator<int>"),
            ("vector", "int")
        );
        assert_eq!(sequence_of("map", "int,float"), ("map", "int,float"));
    }

    /// A fixed array of collections of a class in an object, member by
    /// member: one header that says so, the items' version once, then each
    /// collection's size and members; object by object, each collection's
    /// size and items.
    #[test]
    fn arrays_of_member_wise_collections_read() {
        let item = StreamerInfo::new_class(
            9,
            "Item",
            1,
            vec![StreamerElement::new_scalar("fX", Scalar::I32)],
            |_, _| None,
        );
        let holder = StreamerInfo::new_class(
            9,
            "Holder",
            1,
            vec![StreamerElement::new_stl_array("v", "vector<Item>", 2)],
            |_, _| None,
        );
        let set = StreamerSet::new(vec![item, holder]);
        let framed = |version: u16, body: &[u8]| {
            let mut b = (0x4000_0002_u32 + u32::try_from(body.len()).expect("short"))
                .to_be_bytes()
                .to_vec();
            b.extend_from_slice(&version.to_be_bytes());
            b.extend_from_slice(body);
            b
        };
        let ints = |xs: &[i32]| xs.iter().flat_map(|x| x.to_be_bytes()).collect::<Vec<u8>>();
        // Member-wise: Item version 1, [7], [8, 9].
        let mut body = 1_u16.to_be_bytes().to_vec();
        body.extend(ints(&[1, 7, 2, 8, 9]));
        let member_wise = framed(1, &framed(0x400a, &body));
        // Object-wise: each Item behind its header.
        let mut body = ints(&[1]);
        body.extend(framed(1, &ints(&[7])));
        body.extend(ints(&[2]));
        body.extend(framed(1, &ints(&[8])));
        body.extend(framed(1, &ints(&[9])));
        let object_wise = framed(1, &framed(10, &body));
        for bytes in [member_wise, object_wise] {
            let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
            let mut r = RBuffer::new(&bytes, 0);
            let o = d.object_value(&mut r, "Holder").expect("holder");
            assert_eq!(r.remaining(), 0);
            let o = o.as_object().expect("object");
            let xs: Vec<Vec<i64>> = o
                .get("v")
                .and_then(Value::as_list)
                .expect("v")
                .iter()
                .map(|slot| {
                    slot.as_list()
                        .expect("slot")
                        .iter()
                        .map(|i| {
                            i.as_object()
                                .and_then(|i| i.get("fX"))
                                .and_then(Value::as_i64)
                                .expect("fX")
                        })
                        .collect()
                })
                .collect();
            assert_eq!(xs, [vec![7], vec![8, 9]]);
        }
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
        assert_eq!(bytes(&Value::Array(Scalars::U8(vec![0; 5]))), value + 40);
        let opaque = Value::Opaque {
            class: "Class".to_owned(),
            bytes: vec![0; 7].into(),
        };
        assert_eq!(bytes(&opaque), value + 5 + 7);
        // What its bytes name is held by each copy of it.
        let one = undecoded_behind(Ok("A"), &[0, 1, 7]);
        let named = opaque_items(&list_of(std::slice::from_ref(&one))).remove(0);
        let more = size_of::<Read>();
        assert_eq!(bytes(&named), value + 1 + 7 + more);
        let part = undecoded_behind(Ok("P"), &[one.as_slice(), &23_u32.to_be_bytes()].concat());
        let own = part.len() - 10;
        let part = opaque_items(&list_of(&[one, part])).remove(1);
        let more = more + size_of::<(usize, Arc<str>)>() + size_of::<Unsure>();
        assert_eq!(bytes(&part), value + 1 + own + more);
        assert_eq!(bytes(&Value::Ref(ObjectRef::new(1, "TPie"))), value + 4);
        let list = Value::List(vec![Value::Null, Value::String("ab".to_owned())]);
        assert_eq!(bytes(&list), 3 * value + 2);
        let member = |name: &str| size_of::<Arc<str>>() + name.len() + value;
        let o = DynObject::new("Class").with("x", 1).with("three", 2);
        let one = object + 5 + member("x") + member("three");
        let boxed = |o: DynObject| Value::Object(Box::new(o));
        assert_eq!(bytes(&boxed(o.clone())), value + one);
        let derived = DynObject::new("Dd").with_base(o);
        assert_eq!(bytes(&boxed(derived.clone())), value + object + 2 + one);
    }

    /// The objects of a collection share their class's name and their
    /// members' names: decoded member by member, they are many.
    #[test]
    fn objects_share_their_names() {
        let elements = vec![
            StreamerElement::new_scalar("fX", Scalar::I32),
            StreamerElement::new_scalar("fY", Scalar::I32),
        ];
        let info = StreamerInfo::new_class(9, "Item", 1, elements, |_, _| None);
        let set = StreamerSet::new(vec![info]);
        // vector<Item> member by member: the header, the items' version (1),
        // the count, every fX, then every fY.
        let mut bytes = vec![0x40, 0, 0, 0, 0x40, 9, 0, 1, 0, 0, 0, 2];
        for x in [1_i32, 2, 10, 20] {
            bytes.extend_from_slice(&x.to_be_bytes());
        }
        bytes[3] = u8::try_from(bytes.len() - 4).expect("short");
        let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
        let v = d
            .value_of_type(&mut RBuffer::new(&bytes, 0), "vector<Item>", true)
            .expect("vector");
        let items: Vec<&DynObject> = v
            .as_list()
            .expect("items")
            .iter()
            .filter_map(Value::as_object)
            .collect();
        let [a, b] = items.as_slice() else {
            unreachable!("{v:?}")
        };
        assert_eq!(b.get("fY").and_then(Value::as_i64), Some(20));
        assert_eq!(a.class().as_ptr(), b.class().as_ptr());
        for ((m, _), (n, _)) in a.own_members().iter().zip(b.own_members()) {
            assert!(Arc::ptr_eq(m, n), "{m}");
        }
        // Room for just their parts.
        assert_eq!(a.capacities(), (0, 2));
    }

    /// The room objects read member by member are given is what the bytes
    /// left could fill: a class of many members, said to have many objects
    /// in a few bytes, takes no more.
    #[test]
    fn room_for_parts_is_what_the_bytes_bear() {
        let elements = (0..100_000)
            .map(|i| StreamerElement::new_scalar(&format!("f{i}"), Scalar::I32))
            .collect();
        let info = StreamerInfo::new_class(9, "Wide", 1, elements, |_, _| None);
        let set = StreamerSet::new(vec![info]);
        // 100 000 objects of 100 000 members: 720 GB of room, unbounded.
        let mut bytes = vec![0x40, 0, 0, 0, 0x40, 9, 0, 1];
        bytes.extend_from_slice(&100_000_i32.to_be_bytes());
        bytes.extend_from_slice(&[0; 8]);
        bytes[3] = u8::try_from(bytes.len() - 4).expect("short");
        let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
        let e = d
            .value_of_type(&mut RBuffer::new(&bytes, 0), "vector<Wide>", true)
            .expect_err("too short");
        assert_ne!(e.kind(), ErrorKind::Unsupported, "{e}");
    }

    /// A collection streamed member by member, of a class the file does not
    /// describe (as ATLAS writes `xAOD::MissingETContainer_v1`), or of
    /// `DataVector`: its items, of the class their checksum names.
    #[test]
    fn collections_of_undescribed_classes_are_their_items() {
        let elements = vec![StreamerElement::new_scalar("fX", Scalar::I32)];
        let info = StreamerInfo::new_class(9, "Item", 1, elements, |_, _| None);
        let checksum = info.checksum();
        let set = StreamerSet::new(vec![info]);
        // The header, a version with kStreamedMemberWise, the items' version
        // (0) and checksum, the count, and the member of each.
        let mut bytes = vec![0x40, 0, 0, 0, 0x40, 9, 0, 0];
        bytes.extend_from_slice(&checksum.to_be_bytes());
        bytes.extend_from_slice(&[0, 0, 0, 2, 0, 0, 0, 7, 0, 0, 0, 8]);
        bytes[3] = u8::try_from(bytes.len() - 4).expect("short");
        for class in ["Container_v1", "DataVector<Item>"] {
            let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
            let mut r = RBuffer::new(&bytes, 0);
            let v = d.value_of_type(&mut r, class, true).expect(class);
            assert_eq!(r.remaining(), 0, "{class}");
            let xs: Vec<i64> = v
                .as_list()
                .expect("items")
                .iter()
                .map(|o| {
                    o.as_object()
                        .and_then(|o| o.get("fX"))
                        .and_then(Value::as_i64)
                        .expect("fX")
                })
                .collect();
            assert_eq!(xs, [7, 8], "{class}");
        }
        // A `DataVector` not streamed member by member is not read as one
        // that is: it is kept undecoded.
        let mut object_wise = bytes.clone();
        object_wise[4] = 0;
        let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
        let v = d.value_of_type(&mut RBuffer::new(&object_wise, 0), "DataVector<Item>", true);
        assert!(matches!(v, Ok(Value::Opaque { .. })), "{v:?}");
        // A checksum that names nothing: an object of that class, which is
        // not described, as before.
        let mut unknown = bytes.clone();
        unknown[8..12].copy_from_slice(&(checksum ^ 1).to_be_bytes());
        let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
        let v = d.value_of_type(&mut RBuffer::new(&unknown, 0), "Container_v1", true);
        assert!(matches!(v, Ok(Value::Opaque { .. })), "{v:?}");
        // The items say their class from version 8 of a collection streamed
        // member by member, behind a byte count: not before, not otherwise.
        let items = |version: [u8; 2], counted: bool| {
            let mut b = bytes.clone();
            b[4..6].copy_from_slice(&version);
            if !counted {
                b.drain(..4);
            }
            let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Reposition);
            let v = d.value_of_type(&mut RBuffer::new(&b, 0), "Container_v1", true);
            matches!(v, Ok(Value::List(_)))
        };
        // A member of a class streamed by its own streamer (kStreamer) is
        // read so too: its items, not bytes kept.
        let mut holder_set = vec![StreamerInfo::new_class(
            9,
            "Holder",
            1,
            vec![StreamerElement::new_streamed("fItems", "Container_v1")],
            |_, _| None,
        )];
        holder_set.extend(set.iter().map(|i| (**i).clone()));
        let holder_set = StreamerSet::new(holder_set);
        let mut holder = vec![0x40, 0, 0, 0, 0, 1];
        holder.extend_from_slice(&bytes);
        holder[3] = u8::try_from(holder.len() - 4).expect("short");
        let mut d = Decoder::new(&holder_set, super::super::builtin(), OnMismatch::Fail);
        let o = d
            .object(&mut RBuffer::new(&holder, 0), "Holder")
            .expect("holder");
        assert!(
            matches!(o.get("fItems"), Some(Value::List(l)) if l.len() == 2),
            "{o:?}"
        );
        assert!(items([0x40, 8], true));
        assert!(!items([0x40, 7], true));
        assert!(!items([0, 9], true));
        assert!(!items([0x40, 9], false));
    }

    /// A class of a template the file describes (`ElementLink<…>`) is an
    /// object of it, alone and as the items of a collection.
    #[test]
    fn classes_of_templates_are_objects() {
        let elements = vec![StreamerElement::new_scalar("fX", Scalar::I32)];
        let info = StreamerInfo::new_class(9, "Link<Item>", 1, elements, |_, _| None);
        let checksum = info.checksum();
        let set = StreamerSet::new(vec![info]);
        let decode = |t: &str, bytes: &[u8]| {
            let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
            let mut r = RBuffer::new(bytes, 0);
            let v = d.value_of_type(&mut r, t, true).expect(t);
            assert_eq!(r.remaining(), 0, "{t}");
            v
        };
        let x = |v: &Value| {
            v.as_object()
                .and_then(|o| o.get("fX"))
                .and_then(Value::as_i64)
        };
        // Alone: its header, then its member.
        let one = decode("Link<Item>", &[0x40, 0, 0, 6, 0, 1, 0, 0, 0, 5]);
        assert_eq!(x(&one), Some(5));
        // Items of a vector, member by member.
        let mut bytes = vec![0x40, 0, 0, 0, 0x40, 9, 0, 0];
        bytes.extend_from_slice(&checksum.to_be_bytes());
        bytes.extend_from_slice(&[0, 0, 0, 2, 0, 0, 0, 7, 0, 0, 0, 8]);
        bytes[3] = u8::try_from(bytes.len() - 4).expect("short");
        let items = decode("vector<Link<Item> >", &bytes);
        let xs: Vec<Option<i64>> = items.as_list().expect("items").iter().map(x).collect();
        assert_eq!(xs, [Some(7), Some(8)]);
    }

    /// A collection of a class the file does not describe is empty when it
    /// has no items: ROOT describes only the classes it wrote objects of.
    /// With items, it is kept undecoded.
    #[test]
    fn empty_collections_need_no_description() {
        let set = StreamerSet::new(Vec::new());
        // The header, a version with kStreamedMemberWise, the items'
        // version (3, so no checksum), and the count.
        let bytes = |n: u8| {
            let mut b = vec![0x40, 0, 0, 0, 0x40, 9, 0, 3, 0, 0, 0, n];
            b[3] = u8::try_from(b.len() - 4).expect("short");
            b
        };
        let read = |n: u8| {
            let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
            let bytes = bytes(n);
            let mut r = RBuffer::new(&bytes, 0);
            let v = d
                .value_of_type(&mut r, "vector<Nowhere>", true)
                .expect("read");
            assert_eq!(r.remaining(), 0);
            v
        };
        assert_eq!(read(0).as_list().map(<[Value]>::len), Some(0));
        assert!(matches!(read(1), Value::Opaque { .. }));
        // Collections of collections are not streamed member by member.
        let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
        let bytes = bytes(0);
        let mut r = RBuffer::new(&bytes, 0);
        let v = d.value_of_type(&mut r, "vector<vector<int> >", true);
        assert!(!matches!(v, Ok(Value::List(_))), "{v:?}");
    }

    /// Naming the items of a collection streamed member by member is
    /// counted, as long as their type's name is: many empty collections of
    /// a long name are not read for free.
    #[test]
    fn naming_items_is_counted() {
        let set = StreamerSet::new(Vec::new());
        let name = format!("vector<C{}>", "x".repeat(1000));
        let bytes = [0x40, 0, 0, 8, 0x40, 9, 0, 3, 0, 0, 0, 0];
        let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
        let v = d.value_of_type(&mut RBuffer::new(&bytes, 0), &name, true);
        assert_eq!(v.expect("empty").as_list().map(<[Value]>::len), Some(0));
        assert!(d.spent >= 1000, "{}", d.spent);
    }

    /// A name of 100 000 `*`s, on a small stack: taken off in a loop, not
    /// one call each. A pointer to a pointer is read as the pointer.
    #[test]
    fn a_name_of_many_stars_is_parsed_on_a_small_stack() {
        let (many, collection, class, spaced) = crate::streamer::stack::on_small_stack(|| {
            let stars = "*".repeat(100_000);
            let is = |t: CppType<'_>| match t {
                CppType::Pointer(_) => "pointer",
                CppType::Template(t) if t.container == "vector" => "vector",
                _ => "other",
            };
            (
                is(CppType::parse(&format!("TObject{stars}"))),
                is(CppType::parse(&format!("vector<int>{stars}"))),
                is(CppType::parse("TObject")),
                is(CppType::parse("std::vector<int> * *")),
            )
        });
        assert_eq!(
            (many, collection, class, spaced),
            ("pointer", "vector", "other", "vector")
        );
    }

    /// A type as deep as collections may be, and deeper, is parsed and
    /// dropped on a small stack: what is left of one when an object is read
    /// may be little.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn deep_types_are_parsed_on_a_small_stack() {
        crate::streamer::stack::on_small_stack(|| {
            for levels in [250, 5000] {
                let t = format!("{}int{}", "map<int,".repeat(levels), ">".repeat(levels));
                let mut parsed = &CppType::parse(&t);
                let mut depth = 0;
                while let CppType::Template(template) = parsed {
                    assert!(matches!(
                        template.parts.as_slice(),
                        [CppType::Scalar(Scalar::I32), _]
                    ));
                    parsed = &template.parts[1];
                    depth += 1;
                }
                if levels < 256 {
                    assert!(matches!(parsed, CppType::Scalar(Scalar::I32)));
                    assert_eq!(depth, levels);
                } else {
                    assert!(matches!(parsed, CppType::TooDeep));
                    assert_eq!(depth, 256);
                }
            }
        });
    }

    /// A pointer to a template is a pointer, and a class in a template a
    /// class; a pair or a class of a template is not a collection.
    #[test]
    fn pointers_to_templates_are_pointers() {
        assert!(matches!(
            CppType::parse("edm::reftobase::BaseHolder<reco::Track>*"),
            CppType::Pointer("edm::reftobase::BaseHolder<reco::Track>")
        ));
        assert!(matches!(
            CppType::parse("A<B>::C"),
            CppType::Class("A<B>::C")
        ));
        // A tuple is described as a class.
        assert!(matches!(
            CppType::parse("std::tuple<int,int>"),
            CppType::Class("tuple<int,int>")
        ));
        // A pointer to a collection (kSTLp) is the collection.
        assert!(matches!(
            CppType::parse("vector<Foo>*"),
            CppType::Template(t) if t.container == "vector"
        ));
        assert!(matches!(
            CppType::parse("pair<int,int>*"),
            CppType::Pointer("pair<int,int>")
        ));
        // A pointer to a `std::string` is the string, as ROOT writes it; one
        // to a `TString` a pointer to an object.
        assert!(matches!(
            CppType::parse("std::string *"),
            CppType::Text(true)
        ));
        assert!(matches!(
            CppType::parse("TString **"),
            CppType::Pointer("TString")
        ));
        assert!(names_collection("vector<Foo>*"));
        assert!(names_collection("vector<A<B>::C>"));
        assert!(names_collection("map<int,int>"));
        for class in ["pair<int,int>", "KeyedContainer<X,Y>", "A<B>::C", "TObject"] {
            assert!(!names_collection(class), "{class}");
        }
        // A null pointer: its tag, 0.
        let set = StreamerSet::new(Vec::new());
        let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
        let mut r = RBuffer::new(&[0, 0, 0, 0], 0);
        let v = d
            .value_of_type(&mut r, "Holder<Track>*", false)
            .expect("null");
        assert_eq!((v, r.remaining()), (Value::Null, 0));
    }

    /// A type the descriptions use as an `int` (a collection of them, with
    /// `fCtype` kInt) is an enum: read as its number, alone or as the key
    /// of a map.
    #[test]
    fn enums_are_their_numbers() {
        let elements = vec![StreamerElement::new_stl(
            "fKinds",
            "vector<ns::Kind>",
            24,
            (1, 3),
        )];
        let info = StreamerInfo::new_class(9, "Holder", 1, elements, |_, _| None);
        let set = StreamerSet::new(vec![info]);
        assert!(set.is_enum("ns::Kind"));
        assert!(!set.is_enum("Holder"));
        let read = |t: &str, bytes: &[u8]| {
            let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
            let mut r = RBuffer::new(bytes, 0);
            let v = d.value_of_type(&mut r, t, false).expect(t);
            assert_eq!(r.remaining(), 0, "{t}");
            v
        };
        assert_eq!(read("ns::Kind", &[0, 0, 0, 7]).as_i64(), Some(7));
        let map = read("map<ns::Kind,int>", &[0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 5]);
        let first = map
            .as_list()
            .and_then(|l| l.first())
            .and_then(Value::as_object);
        assert_eq!(
            first.and_then(|p| p.get("first")).and_then(Value::as_i64),
            Some(2)
        );
    }

    /// A pair has the version of no class of its own: a whole one is read
    /// by its latest description, whatever version the branch says.
    #[test]
    fn pairs_are_read_at_any_version() {
        let elements = vec![
            StreamerElement::new_scalar("first", Scalar::I32),
            StreamerElement::new_scalar("second", Scalar::I32),
        ];
        let info = StreamerInfo::new_class(9, "pair<int,int>", 1, elements, |_, _| None);
        let set = StreamerSet::new(vec![info]);
        let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
        let mut r = RBuffer::new(&[0, 0, 0, 1, 0, 0, 0, 2], 0);
        let pair = d
            .object_members(&mut r, "pair<int,int>", 11, Said::Nothing)
            .expect("pair");
        assert_eq!(pair.get("second").and_then(Value::as_i64), Some(2));
        let mut r = RBuffer::new(&[0, 0, 0, 1], 0);
        assert!(
            d.object_members(&mut r, "Thing", 11, Said::Nothing)
                .is_err()
        );
    }

    /// Only a pair is read at its latest version: a class without a
    /// description of the version said is refused, though it has another.
    #[test]
    fn classes_other_than_pairs_need_the_version_said() {
        let elements = vec![StreamerElement::new_scalar("fA", Scalar::I32)];
        let info = StreamerInfo::new_class(9, "Hit", 1, elements, |_, _| None);
        let set = StreamerSet::new(vec![info]);
        let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
        let mut r = RBuffer::new(&[0, 0, 0, 7], 0);
        assert!(d.object_members(&mut r, "Hit", 1, Said::Nothing).is_ok());
        let mut r = RBuffer::new(&[0, 0, 0, 7], 0);
        let e = d
            .object_members(&mut r, "Hit", 11, Said::Nothing)
            .expect_err("no version 11");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
    }

    /// A symmetric matrix as ROOT writes it (`tests/cross/root_symmetric.C`):
    /// its triangle, unfolded, whatever follows it. One cut short, or not
    /// square, is refused.
    #[test]
    fn symmetric_matrices_unfold_their_triangle() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/root_symmetric.root"
        );
        let file = crate::File::open(path).expect("open");
        let key = file
            .root()
            .raw_keys()
            .iter()
            .find(|k| k.name == "d")
            .cloned();
        let key = key.expect("d");
        let data = file.read_object(&key, "d").expect("bytes");
        let set = file.streamer_set().expect("descriptions");
        let decode = |bytes: &[u8]| {
            let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
            d.object(&mut RBuffer::new(bytes, 0), "TMatrixTSym<double>")
        };
        let mut longer = data.clone();
        longer.extend_from_slice(&[0; 64]);
        let m = decode(&longer).expect("a matrix");
        let elements = m
            .get("fElements")
            .and_then(Value::as_array)
            .map(Scalars::to_f64_vec);
        let full = [11.0, 12.0, 13.0, 12.0, 22.0, 23.0, 13.0, 23.0, 33.0];
        assert_eq!(elements.as_deref(), Some(&full[..]));
        assert!(decode(&data[..data.len() - 8]).is_err());
        // 1 by 9: as many elements, but not square.
        let dims = [0, 0, 0, 3, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 9];
        let at = data
            .windows(dims.len())
            .position(|w| w == dims)
            .expect("dimensions");
        let mut flat = data.clone();
        flat[at + 3] = 1;
        flat[at + 7] = 9;
        let e = decode(&flat).expect_err("not square").to_string();
        assert!(e.contains("of 1 by 9 with 9 elements"), "{e}");
        // 20000 by 20000: a triangle the buffer does not hold, refused
        // before anything is taken for its elements.
        let mut large = data.clone();
        large[at..at + 4].copy_from_slice(&20_000_u32.to_be_bytes());
        large[at + 4..at + 8].copy_from_slice(&20_000_u32.to_be_bytes());
        large[at + 16..at + 20].copy_from_slice(&400_000_000_u32.to_be_bytes());
        let e = decode(&large).expect_err("too large");
        assert_eq!(e.kind(), ErrorKind::UnexpectedEof, "{e}");
        // 0 by 0: read or refused, without overflowing.
        let mut none = data.clone();
        none[at..at + 20].fill(0);
        let _ = decode(&none);
        assert_eq!(triangle(0), 0);
        assert_eq!(triangle(1), 1);
        assert_eq!(triangle(3), 6);
    }

    /// What each kind of value is counted as, to the byte.
    #[test]
    fn what_is_decoded_is_counted() {
        let value = size_of::<Value>();
        let object = size_of::<DynObject>();
        let member = size_of::<(Arc<str>, Value)>();
        let elements = vec![
            StreamerElement::new_scalar("fX", Scalar::I8),
            StreamerElement::new_stl("fLong", "vector<int>", 24, (1, 3)),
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
        // A map: each entry is a pair of a key and a value, counted as its
        // slot, its object, its class's name and its two named members.
        assert_eq!(
            pair_cost("pair<char,char>"),
            value + object + "pair<char,char>".len() + 2 * member + "first".len() + "second".len()
        );
        let two = [0, 0, 0, 2, 1, 2, 3, 4];
        assert_eq!(
            typed("map<char,char>", false, &two),
            2 * pair_cost("pair<char,char>")
        );
        let pairs = 2 * (object + "pair<char,char>".len());
        // Member by member: the name of the items, the keys, the values, and
        // a pair of each.
        let named = "char,char".len();
        let mut by_member = vec![0x40, 0, 0, 16, 0x40, 9, 0, 0, 0, 0, 0, 0];
        by_member.extend_from_slice(&two);
        assert_eq!(
            typed("map<char,char>", true, &by_member),
            named + 4 * value + pairs
        );
        // Earlier versions do not say what version their items are of.
        let mut earlier = vec![0x40, 0, 0, 10, 0x40, 7];
        earlier.extend_from_slice(&two);
        assert_eq!(
            typed("map<char,char>", true, &earlier),
            named + 4 * value + pairs
        );
        // What is not read is kept, under its name: its bytes too.
        let kept = [0x40, 0, 0, 3, 0, 9, 7];
        assert_eq!(typed("queue<int>", true, &kept), 5 + 3 + 7);
        // And what they name.
        let one = undecoded_behind(Ok("A"), &[0, 1, 7]);
        let kept = framed(9, &one);
        let more = size_of::<Read>() + size_of::<(usize, Arc<str>)>();
        assert_eq!(typed("queue<int>", true, &kept), 5 + 3 + kept.len() + more);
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
        assert_eq!(d.spent, object + 4 + pair_cost(TMAP_PAIR));
    }

    /// A pointer to an object read before is a reference to its id; to a
    /// string, a copy of it; to the key's object (1), a reference to 0.
    #[test]
    fn pointers_read_before_are_references() {
        let none = StreamerSet::default();
        let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail);
        d.mapped
            .insert(9, Mapped::Object(ObjectRef::new(4, "TGeoVolume")));
        d.mapped.insert(13, Mapped::Copy(Value::from("s"), 0));
        let mut read = |at: u32| d.object_any(&mut RBuffer::new(&at.to_be_bytes(), 0));
        assert_eq!(
            read(9).expect("a reference"),
            Value::Ref(ObjectRef::new(4, "TGeoVolume"))
        );
        assert_eq!(read(13).expect("a string"), Value::from("s"));
        assert_eq!(read(1).expect("no key object"), Value::Null);
        d.own = Own::Object(ObjectRef::new(0, "TPie"));
        let to_key = d.object_any(&mut RBuffer::new(&1_u32.to_be_bytes(), 0));
        assert_eq!(
            to_key.expect("the key's"),
            Value::Ref(ObjectRef::new(0, "TPie"))
        );
        assert_eq!(d.into_diagnostics().len(), 1);
    }

    /// A copy, of what a decoder read in place of an object, nests where it
    /// is: no deeper than any other value.
    #[test]
    fn copies_nest_where_they_are() {
        let none = StreamerSet::default();
        let refer = |depth: u32, height: u32| {
            let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail);
            d.depth = depth;
            d.mapped.insert(9, Mapped::Copy(Value::I8(1), height));
            d.object_any(&mut RBuffer::new(&[0, 0, 0, 9], 0))
        };
        for (depth, h) in [(60, 4), (4, 60), (0, MAX_DEPTH), (MAX_DEPTH, 0)] {
            assert_eq!(refer(depth, h).expect("as deep"), Value::I8(1));
        }
        for (depth, h) in [(60, MAX_DEPTH - 59), (0, MAX_DEPTH + 1)] {
            let e = refer(depth, h).expect_err("deeper");
            assert_eq!(e.kind(), ErrorKind::LimitExceeded, "{e}");
        }
        let nested = Value::List(vec![
            DynObject::new("A")
                .with_base(DynObject::new("B"))
                .with("c", DynObject::new("C"))
                .into(),
        ]);
        // The list a level, the object one, its base and member one more.
        assert_eq!(height(&nested), 3);
        let bases =
            DynObject::new("A").with_base(DynObject::new("B").with_base(DynObject::new("C")));
        assert_eq!(height(&bases.into()), 3);
        assert_eq!(height(&Value::List(vec![Value::I8(1)])), 1);
        assert_eq!(height(&Value::List(Vec::new())), 0);
        assert_eq!(height(&Value::Null), 0);
    }

    /// What a level of lists in lists costs of the depth limit, as wasm32
    /// reads them (64): lists 63 deep read within 64 levels, 65 do not
    /// (`tests/cross/root_deep_lists.C`; wasm.rs reads them on wasm32).
    #[test]
    fn lists_63_deep_take_64_levels() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data/root_deep_lists.root");
        let file = crate::File::open(path).expect("open");
        let set = file.streamer_set().expect("descriptions");
        let read = |name: &str| {
            let dir = file.root();
            let key_len = dir.key(name, None).expect(name).header().key_len;
            let bytes = dir.read_raw(name).expect("bytes");
            let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail)
                .deep(Deep::read(true));
            d.depth = MAX_DEPTH - 64;
            d.key(&mut RBuffer::new(&bytes, u32::from(key_len)), "TList")
        };
        assert!(read("deep63").is_ok());
        let e = read("deep65").expect_err("deeper");
        assert_eq!(e.kind(), ErrorKind::LimitExceeded, "{e}");
    }

    /// The objects read behind pointers inside what is kept as bytes are
    /// forgotten: a pointer to one of them names no object (null, and
    /// said), not an id no object of the value has. No ROOT file of the
    /// tests has such a pointer: this is the only test of it.
    #[test]
    fn objects_inside_bytes_kept_are_forgotten() {
        let none = StreamerSet::default();
        let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail);
        for at in [10, 20, 30] {
            d.mapped
                .insert(at, Mapped::Object(ObjectRef::new(at, "TNamed")));
        }
        // Kept from 15 to 25, counted from the key, at origin 0.
        let bytes = [0; 40];
        let mut r = RBuffer::new(&bytes, 0);
        r.seek(25).expect("seek");
        d.forget_since(&r, 15).expect("forward");
        let mut keys: Vec<u32> = d.mapped.keys().copied().collect();
        keys.sort_unstable();
        assert_eq!(keys, [10, 30]);
        let to = d.object_any(&mut RBuffer::new(&20_u32.to_be_bytes(), 0));
        assert_eq!(to.expect("null"), Value::Null);
        assert_eq!(d.into_diagnostics().len(), 1);
    }

    /// An object kept as its bytes that ends before it starts is damaged:
    /// an error, and the objects mapped are kept.
    #[test]
    fn objects_kept_that_end_before_they_start_are_malformed() {
        let none = StreamerSet::default();
        let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail);
        d.mapped
            .insert(20, Mapped::Object(ObjectRef::new(1, "TNamed")));
        let bytes = [0; 40];
        let mut r = RBuffer::new(&bytes, 0);
        r.seek(15).expect("seek");
        let e = d.forget_since(&r, 25).expect_err("backwards");
        assert_eq!(e.kind(), ErrorKind::Malformed);
        assert_eq!(
            e.to_string(),
            "an object kept as its bytes ends at 15, before it starts at 25"
        );
        assert_eq!(d.mapped.len(), 1);
    }

    /// `body` behind a byte count and `version`.
    fn framed(version: i16, body: &[u8]) -> Vec<u8> {
        let count = u32::try_from(body.len() + 2).expect("small") | 0x4000_0000;
        [&count.to_be_bytes()[..], &version.to_be_bytes(), body].concat()
    }

    /// An object behind a pointer: its class, by its name or its place, and
    /// what it is, with its header.
    fn behind(class: core::result::Result<&str, u32>, own: &[u8]) -> Vec<u8> {
        let tag = match class {
            Ok(name) => [&[0xFF; 4], name.as_bytes(), &[0]].concat(),
            Err(at) => (at | 0x8000_0000).to_be_bytes().to_vec(),
        };
        let count = u32::try_from(tag.len() + own.len()).expect("small") | 0x4000_0000;
        [&count.to_be_bytes(), tag.as_slice(), own].concat()
    }

    /// The same, of an object whose body is not described.
    fn undecoded_behind(class: core::result::Result<&str, u32>, body: &[u8]) -> Vec<u8> {
        let count = u32::try_from(body.len()).expect("small") | 0x4000_0000;
        behind(class, &[&count.to_be_bytes(), body].concat())
    }

    /// The header of a `TObject`.
    const OBJECT: [u8; 10] = [0, 1, 0, 0, 0, 0, 2, 0, 0, 0];

    /// A `TNamed`, with its header.
    fn a_named(name: &str) -> Vec<u8> {
        let len = u8::try_from(name.len()).expect("short");
        framed(1, &[&OBJECT, &[len][..], name.as_bytes(), &[0]].concat())
    }

    /// A `TList` of these. The byte count of the first is 21 bytes after its
    /// start.
    fn list_of(items: &[Vec<u8>]) -> Vec<u8> {
        let count = i32::try_from(items.len()).expect("few");
        let mut body = [&OBJECT, &[0][..], &count.to_be_bytes()].concat();
        for item in items {
            body.extend_from_slice(item);
            body.push(0);
        }
        framed(5, &body)
    }

    /// The items of the list `d` reads in a buffer of its own.
    fn items_of(d: &mut Decoder<'_>, bytes: &[u8]) -> (DynObject, Vec<Value>) {
        let list = d.object(&mut RBuffer::new(bytes, 0), "TList");
        let mut list = Value::from(list.expect("a list"));
        d.note_named(&mut list);
        let Value::Object(list) = list else {
            unreachable!("an object")
        };
        let items = list.get("fObjects").and_then(Value::as_list);
        let items = items.expect("items").to_vec();
        (*list, items)
    }

    fn opaque_items(bytes: &[u8]) -> Vec<Value> {
        let none = StreamerSet::default();
        let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail);
        items_of(&mut d, bytes).1
    }

    /// `list` written with these items in a buffer of its own.
    fn written(list: &DynObject, items: Vec<Value>) -> Result<Vec<u8>> {
        let mut list = list.clone();
        list.set("fObjects", Value::List(items));
        let mut w = WBuffer::with_origin(0);
        Encoder::new(super::super::builtin()).top(&mut w, &list)?;
        Ok(w.into_inner())
    }

    /// What is kept undecoded in each of several buffers read by one decoder
    /// names what is in its own: the same places are of others in each.
    #[test]
    fn undecoded_parts_name_what_is_in_their_buffer() {
        let none = StreamerSet::default();
        let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail);
        // The second says the class of the first (at 27), and points to it.
        let one = |class: &str| {
            let again = undecoded_behind(Err(27), &[0, 1, 7]);
            let to = 23_u32.to_be_bytes();
            let part = undecoded_behind(Ok("P"), &[again.as_slice(), &to].concat());
            list_of(&[undecoded_behind(Ok(class), &[0, 1, 7]), part])
        };
        let mut read = |bytes: &[u8]| {
            d.reset_map();
            items_of(&mut d, bytes)
        };
        let lists = ["One", "Two", "One"].map(|class| {
            let bytes = one(class);
            let (list, items) = read(&bytes);
            let same = written(&list, items.clone()).expect("written");
            assert_eq!(same, bytes, "{class}");
            (list, items)
        });
        // A part of one, among those of another of the same layout.
        let [(_, others), _, (list, own)] = &lists;
        let mixed = vec![own[0].clone(), others[1].clone()];
        let e = written(list, mixed).expect_err("of another");
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        assert!(e.to_string().contains("holds the number 23, "), "{e}");

        // Of decoded objects, that whose place it was in the buffer before is
        // elsewhere.
        let to = |at: u32| undecoded_behind(Ok("P"), &at.to_be_bytes());
        let first = behind(Ok("TNamed"), &a_named("first"));
        let second = behind(Err(27), &a_named("second"));
        let len = first.len() + 1 + second.len();
        let mut other = undecoded_behind(Ok("Other"), &[]);
        other = undecoded_behind(Ok("Other"), &vec![7; len - other.len()]);
        assert_eq!(other.len(), len);
        let at = u32::try_from(23 + len + 1).expect("small");
        let bytes = [
            list_of(&[other, behind(Ok("TNamed"), &a_named("a")), to(at)]),
            list_of(&[first, second, behind(Err(27), &a_named("b")), to(at)]),
        ];
        for bytes in bytes {
            let (list, items) = read(&bytes);
            let same = written(&list, items).expect("where they were");
            assert_eq!(same, bytes);
        }
    }

    /// An undecoded part read by a decoder may point to what holds the object
    /// of that decoder, which ends after it.
    #[test]
    fn undecoded_parts_in_a_decoder_name_what_is_around() {
        let part = undecoded_behind(Ok("P"), &23_u32.to_be_bytes());
        let inner = list_of(&[behind(Ok("Mine"), &framed(1, &part))]);
        let bytes = list_of(&[behind(Ok("TList"), &inner)]);
        let decoders = Decoders::new().register("Mine", |r| {
            let header = r.read_header()?;
            let to = r.read_pointer()?;
            r.finish(header)?;
            Ok(DynObject::new("Mine").with("fTo", to).into())
        });
        let none = StreamerSet::default();
        for with in [Decoders::new(), decoders] {
            let decoder = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail);
            let mut d = decoder.decoders(&with);
            let (list, items) = items_of(&mut d, &bytes);
            let inner = items[0].as_object().and_then(|o| o.get("fObjects"));
            let mine = &inner.and_then(Value::as_list).expect("items")[0];
            let part = mine.as_object().and_then(|o| o.get("fTo")).unwrap_or(mine);
            assert!(matches!(part, Value::Opaque { .. }), "{part:?}");
            let e = written(&list, vec![part.clone()]).expect_err("no list there");
            assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
            let why = "holds the number 23, which is where an object of class TList was";
            assert!(e.to_string().contains(why), "{e}");
        }
    }

    /// What an object may decode to is for each buffer of a decoder: many are
    /// bounded by the read's budget.
    #[test]
    fn each_buffer_may_decode_to_as_much() {
        let none = StreamerSet::default();
        let bytes = list_of(&[undecoded_behind(Ok("A"), &[7; 100])]);
        let most = DECODED + bytes.len() * DECODED_PER_BYTE;
        let read = |spent: usize, reset: bool, budget: usize| {
            let decoder = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail);
            let mut d = decoder.within(u64::try_from(budget).expect("64 bits"));
            d.spent = spent;
            if reset {
                d.reset_map();
            }
            let read = d.object(&mut RBuffer::new(&bytes, 0), "TList");
            read.map(|_| d.spent() - u64::try_from(spent).expect("64 bits"))
        };
        let one = read(0, false, usize::MAX).expect("small");
        assert!(one > 100);
        assert_eq!(read(3 * most, true, usize::MAX).expect("another"), one);
        // Up to the last byte of either.
        let one = usize::try_from(one).expect("small");
        read(most - one, false, usize::MAX).expect("the most of one");
        read(3 * most, true, 3 * most + one).expect("the most of all");
        for (spent, reset, budget) in [
            (most - one + 1, false, usize::MAX),
            (3 * most, true, 3 * most + one - 1),
        ] {
            let e = read(spent, reset, budget).expect_err("too much");
            assert_eq!(e.kind(), ErrorKind::LimitExceeded, "{e}");
        }
    }

    /// One decoder, two buffers, its map forgotten in between: a tag of
    /// the first names nothing in the second.
    #[test]
    fn maps_are_reset_between_buffers() {
        let none = StreamerSet::default();
        let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail);
        d.mapped
            .insert(9, Mapped::Object(ObjectRef::new(1, "TNamed")));
        d.own = Own::Object(ObjectRef::new(0, "TList"));
        d.next_id = 5;
        d.kept.insert(1, Arc::new(()));
        d.rewound = 100;
        d.reset_map();
        assert_eq!(d.rewound, 0);
        assert!(d.mapped.is_empty());
        assert!(d.kept.is_empty());
        assert_eq!(d.next_id, 1);
        let to = d.object_any(&mut RBuffer::new(&9_u32.to_be_bytes(), 0));
        assert_eq!(to.expect("null"), Value::Null);
        let to = d.object_any(&mut RBuffer::new(&1_u32.to_be_bytes(), 0));
        assert_eq!(to.expect("null"), Value::Null);
    }

    /// Going back over as many bytes as the bound allows is fine; one more
    /// is refused.
    #[test]
    fn going_back_over_is_bounded_by_the_buffer() {
        let none = StreamerSet::default();
        let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Reposition);
        let bytes = [0; 100];
        let most = REWOUND + bytes.len() * REWOUND_PER_BYTE;
        let back_over = |d: &mut Decoder<'_>, rewound: usize| {
            d.rewound = rewound;
            let mut r = RBuffer::new(&bytes, 0);
            r.seek(30).expect("seek");
            // Read up to 30, of an object that ends at 20: 10 bytes back.
            d.close_frame(&mut r, Some(20), "TNamed")
        };
        back_over(&mut d, most - 10).expect("at the bound");
        assert_eq!(d.rewound, most);
        let e = back_over(&mut d, most - 9).expect_err("past the bound");
        assert_eq!(e.kind(), ErrorKind::LimitExceeded);
        assert!(
            e.to_string().starts_with(&format!(
                "objects read past their byte counts and went back over {} bytes",
                most + 1
            )),
            "{e}"
        );
    }

    /// An object that ends past where it was read skips forward to its
    /// end: no byte is gone back over, so none counts.
    #[test]
    fn skipping_forward_is_not_going_back_over() {
        let none = StreamerSet::default();
        let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Reposition);
        let bytes = vec![0; 6000];
        d.rewound = 7;
        let mut r = RBuffer::new(&bytes, 0);
        r.seek(10).expect("seek");
        d.close_frame(&mut r, Some(5000), "TNamed")
            .expect("forward");
        assert_eq!(r.position(), 5000);
        assert_eq!(d.rewound, 7);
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

    /// What `read` returns, waited for 20 s at most: a name parsed over and
    /// over would take minutes to fail.
    fn within_20_s<T: Send + 'static>(what: &str, read: impl FnOnce() -> T + Send + 'static) -> T {
        let (sent, out) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new().name("rhizoid-test-long-types".to_owned());
        let _reader = spawned
            .spawn(move || {
                let _ = sent.send(read());
            })
            .expect("spawn");
        // A thread left parsing would take the memory of the tests after it.
        let out = out.recv_timeout(std::time::Duration::from_secs(20));
        if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = out {
            #[expect(clippy::print_stderr, reason = "why the tests stop")]
            {
                eprintln!("{what}: not read within 20 s");
            }
            std::process::abort();
        }
        out.expect("the reading thread panicked")
    }

    /// A type is parsed once, not for each element: a long name and many
    /// elements take time for the one or the other, not both (40 GB of
    /// names).
    #[test]
    fn long_types_are_parsed_once() {
        let v = within_20_s("long_types_are_parsed_once", || {
            let none = StreamerSet::default();
            let long = format!("{}C{}", "int,".repeat(1000), "x".repeat(200_000));
            let t = format!("vector<vector<map<{long}>>>");
            let n = 200_000_u32;
            let mut bytes = n.to_be_bytes().to_vec();
            bytes.resize(4 + 4 * usize::try_from(n).expect("small"), 0); // empty vectors
            let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail);
            let v = d.value_of_type(&mut RBuffer::new(&bytes, 0), &t, false);
            v.map(|v| v.as_list().map(<[Value]>::len))
        });
        assert_eq!(v.expect("read"), Some(200_000));
    }

    /// A type is parsed in one pass over its name, however deep it nests:
    /// the type of a member is parsed for each object, and its name is all
    /// the budget counts. Each level read the rest of the name twice: 22 s
    /// and 25 s in a release build for these objects of 16 bytes, each an
    /// empty collection (Apple M4 Pro, 2026-12-14).
    #[test]
    fn nested_types_are_parsed_in_one_pass() {
        // 250 levels around a long name, and far more than are read.
        for (levels, long, n) in [(250, 60_000, 1000_u32), (6000, 0, 1400)] {
            let v = within_20_s("nested_types_are_parsed_in_one_pass", move || {
                let t = format!(
                    "{}int{}{}",
                    "vector<".repeat(levels),
                    "x".repeat(long),
                    ">".repeat(levels)
                );
                let member = StreamerElement::new_stl("f", &t, 24, (1, 61));
                let info = StreamerInfo::new_class(9, "C", 1, vec![member], |_, _| None);
                let set = StreamerSet::new(vec![info]);
                let mut bytes = n.to_be_bytes().to_vec();
                for _ in 0..n {
                    bytes.extend_from_slice(&[0x40, 0, 0, 12, 0, 1]); // a C
                    bytes.extend_from_slice(&[0x40, 0, 0, 6, 0, 9, 0, 0, 0, 0]); // its f
                }
                let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
                let v = d.value_of_type(&mut RBuffer::new(&bytes, 0), "vector<C>", false);
                v.map(|v| v.as_list().map(<[Value]>::len))
            });
            assert_eq!(v.expect("read"), usize::try_from(n).ok());
        }
    }

    /// One object of a class `C`, with an empty collection, of `infos`.
    fn read_one(infos: Vec<StreamerInfo>) -> Result<DynObject> {
        let set = StreamerSet::new(infos);
        let bytes = [
            0x40, 0, 0, 12, 0, 1, // a C
            0x40, 0, 0, 6, 0, 9, 0, 0, 0, 0, // its f
        ];
        let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
        d.object(&mut RBuffer::new(&bytes, 0), "C")
    }

    /// A class `C` at version 1 with a collection of type `t`.
    fn holder_of(t: &str) -> StreamerInfo {
        let member = StreamerElement::new_stl("f", t, 24, (1, 61));
        StreamerInfo::new_class(9, "C", 1, vec![member], |_, _| None)
    }

    /// Two descriptions of a class at one version whose member's types nest
    /// far deeper than is read are two layouts: comparing them overflowed
    /// the stack.
    #[test]
    fn two_descriptions_of_deep_types_are_two_layouts() {
        let nested = |of: &str| format!("{}{of}{}", "vector<".repeat(20_000), ">".repeat(20_000));
        let infos = vec![holder_of(&nested("int")), holder_of(&nested("long"))];
        let e = read_one(infos).expect_err("two layouts");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        assert!(e.to_string().contains("described with two layouts"));
    }

    /// Thousands of descriptions of a class at one version, all alike, are
    /// compared once each: every one was compared with every other, 4.5 s
    /// in a release build for a hundred of them.
    #[test]
    fn many_descriptions_of_a_class_are_compared_once_each() {
        let v = within_20_s("many_descriptions_of_a_class", || {
            let infos = (0..2000).map(|n| {
                let of = if n % 2 == 0 { "long" } else { "Long64_t" };
                holder_of(&format!("{}{of}{}", "vector<".repeat(250), ">".repeat(250)))
            });
            read_one(infos.collect()).map(|c| c.get("f").is_some())
        });
        assert!(v.expect("one layout"));
    }

    /// What is kept of a type's name to parse it is bounded, whatever the
    /// name's length: what nests too deep is not kept, and a type of too
    /// many arguments is refused with an error that says so.
    #[test]
    fn types_of_too_many_arguments_are_refused() {
        let most = usize::try_from(MAX_DEPTH).expect("small");
        let deep = Commas::of(&"<,".repeat(1_000_000)).expect("few are kept");
        assert_eq!(deep.brackets.len(), most);
        assert_eq!(deep.by_depth.len(), most);
        // Its brackets and commas: one comma is of the map's two arguments.
        let map = |marks: usize| format!("map<int,int{}>", ",A".repeat(marks - 3));
        assert!(matches!(
            CppType::parse(&map(MAX_MARKS)),
            CppType::Template(t) if t.parts.len() == MAX_MARKS - 1
        ));
        assert!(matches!(
            CppType::parse(&map(MAX_MARKS + 1)),
            CppType::TooLong
        ));
        let none = StreamerSet::default();
        let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail);
        let too_long = map(MAX_MARKS + 1);
        let alone = d.value_of_type(&mut RBuffer::new(&[0; 8], 0), &too_long, false);
        // A member's, which is parsed without the container's brackets.
        let member = read_one(vec![holder_of(&map(MAX_MARKS + 3))]);
        for e in [alone.expect_err("alone"), member.expect_err("a member")] {
            assert_eq!(e.kind(), ErrorKind::LimitExceeded);
            let said = "a type with more than 4096 `<`, `>` and `,` in its name";
            assert!(e.to_string().contains(said));
        }
        assert!(read_one(vec![holder_of(&map(MAX_MARKS))]).is_ok());
    }

    /// The arguments of every template in a name, split from its commas
    /// found in one pass, are those [`split_args`] finds reading them:
    /// names of types, and the same pieces in any order.
    #[test]
    fn commas_found_in_one_pass_split_as_read_at_each_level() {
        /// Splits `args` both ways, then what is in each of its parts; how
        /// many splits there were.
        fn check(args: &str, commas: &Commas, name: &str) -> usize {
            let parts = split_args(args);
            assert_eq!(commas.split(args), parts, "{args:?} of {name:?}");
            let inner = parts.iter().filter_map(|part| split_template(part));
            1 + inner
                .map(|(_, args)| check(args, commas, name))
                .sum::<usize>()
        }
        const PIECES: [&str; 15] = [
            "vector<", "map<", "pair<", "T<", "int", "C", "é", ",", ",", ">", ">", ">::X", " ",
            "*", "std::",
        ];
        let mut x = 0x9E37_79B9_7F4A_7C15_u64;
        let mut below = |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            usize::from(x.to_le_bytes()[3]) % n
        };
        let mut splits = 0;
        for _ in 0..20_000 {
            let name: String = (0..=below(24)).map(|_| PIECES[below(15)]).collect();
            splits += check(&name, &Commas::of(&name).expect("short"), &name);
        }
        assert!(splits > 40_000, "few names nest: {splits} splits");
        for name in [
            "",
            ",",
            " map<int , pair<short,vector<A<B,C>::D> > >, float ",
            "a>,b<c,d>,e",
            ">A<>B<x,y>,z",
        ] {
            check(name, &Commas::of(name).expect("short"), name);
        }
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
            let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail)
                .deep(Deep::read(true));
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

    /// Lists of old versions have no `TObject` (2), nor a name (1).
    #[test]
    fn lists_of_old_versions_start_otherwise() {
        for (version, name) in [(1_u16, ""), (2, "old"), (3, "new")] {
            let mut body = version.to_be_bytes().to_vec();
            if version > 2 {
                body.extend([0, 1, 0, 0, 0, 7, 0, 0, 0, 0]);
            }
            if version > 1 {
                body.extend([3]);
                body.extend(name.as_bytes());
            }
            body.extend([0; 4]);
            let len = u32::try_from(body.len()).expect("small") | 0x4000_0000;
            let list = read_lists(&[&len.to_be_bytes()[..], &body].concat()).expect("a list");
            assert_eq!(list.str("fName").expect("a name"), name);
            assert_eq!(list.base("TObject").is_some(), version > 2, "{version}");
        }
    }

    fn read_lists(bytes: &[u8]) -> Result<DynObject> {
        let none = StreamerSet::default();
        let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail);
        d.object(&mut RBuffer::new(bytes, 0), "TList")
    }

    /// References read as references, whatever they refer to; the copies
    /// typed models take of them are bounded.
    #[test]
    fn references_do_not_expand_without_bound() {
        let o = read_lists(&referring_lists(3, 2)).expect("a few");
        let lists = o.get("fObjects").and_then(Value::as_list).expect("lists");
        let second = lists[1].as_object().expect("the second");
        let last = lists[2].as_object().expect("the last");
        let refs = last.get("fObjects").and_then(Value::as_list).expect("refs");
        let to = Value::Ref(ObjectRef::new(second.id().expect("an id"), "TList"));
        assert_eq!(refs, [to.clone(), to]);
        assert_eq!(o.index().resolve(&refs[0]), Some(second));
        let expanded = o.expanded().expect("copies");
        let lists = expanded
            .get("fObjects")
            .and_then(Value::as_list)
            .expect("lists");
        let last = lists[2].as_object().expect("the last");
        let copied = last
            .get("fObjects")
            .and_then(Value::as_list)
            .expect("copies");
        assert_eq!(copied, [lists[1].clone(), lists[1].clone()]);
        for (levels, fan) in [(12, 10), (5_000, 1)] {
            let o = read_lists(&referring_lists(levels, fan)).expect("references");
            let e = o.expanded().expect_err("too much");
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

    /// The pointers to an object read as no object are made null wherever
    /// they are, in bases, members and lists; those to others are kept.
    #[test]
    fn references_to_an_object_read_as_none_are_null() {
        let to = |id| Value::Ref(ObjectRef::new(id, "TPie"));
        let holder = |b: Value, one: Value, first: Value| {
            Value::Object(Box::new(
                DynObject::new("A")
                    .with_base(DynObject::new("B").with("b", b))
                    .with("one", one)
                    .with("list", Value::List(vec![first, to(4)])),
            ))
        };
        let mut v = holder(to(3), to(3), to(3));
        assert_eq!(null_references(&mut v, &|to| to == 3), 3);
        assert_eq!(v, holder(Value::Null, Value::Null, Value::Null));
    }

    /// A copy of a value refers to the objects with ids it holds, in
    /// bases, members and lists, and holds those without ids, and what
    /// they hold, as they are.
    #[test]
    fn copies_refer_to_the_objects_with_ids() {
        let hit = |id| Value::Object(Box::new(DynObject::new("Hit").with_id(id)));
        let to = |id| Value::Ref(ObjectRef::new(id, "Hit"));
        let holder = |b: Value, one: Value, first: Value| {
            Value::List(vec![Value::Object(Box::new(
                DynObject::new("A")
                    .with_base(DynObject::new("B").with("b", b))
                    .with("one", one)
                    .with("list", Value::List(vec![first, Value::I32(4)])),
            ))])
        };
        let mut v = holder(hit(1), hit(2), hit(3));
        ids_as_refs(&mut v);
        assert_eq!(v, holder(to(1), to(2), to(3)));
        let mut own = Value::Object(Box::new(
            DynObject::new("Hit").with_id(5).with("in", hit(6)),
        ));
        ids_as_refs(&mut own);
        assert_eq!(own, to(5));
    }

    /// A key's process-ID offset is added to the indices of the objects
    /// ROOT's own streamers read: a `TRef`'s, and a list's `TObject`'s.
    #[test]
    fn process_ids_are_offset_by_the_key() {
        let none = StreamerSet::default();
        let read = |offset: u16, bytes: &[u8], class: &str| {
            let mut d =
                Decoder::new(&none, super::super::builtin(), OnMismatch::Fail).pid_offset(offset);
            d.object(&mut RBuffer::new(bytes, 0), class).expect(class)
        };
        // A `TObject` (version, unique ID, no bits), then the index, 2.
        let r#ref = [0, 1, 0, 0, 0, 5, 0, 0, 0, 0, 0, 2];
        assert_eq!(read(0, &r#ref, "TRef").get("fPID"), Some(&Value::U16(2)));
        assert_eq!(read(3, &r#ref, "TRef").get("fPID"), Some(&Value::U16(5)));
        // An empty list whose `TObject` is referenced (bit 0x10), of
        // index 2: its header, the `TObject`, no name, no entries.
        let mut list = vec![0x40, 0, 0, 0, 0, 5, 0, 1, 0, 0, 0, 5, 0, 0, 0, 0x10, 0, 2];
        list.extend_from_slice(&[0, 0, 0, 0, 0]);
        list[3] = u8::try_from(list.len() - 4).expect("short");
        let pid = |o: &DynObject| o.base("TObject").and_then(|b| b.get("fPID")).cloned();
        assert_eq!(pid(&read(0, &list, "TList")), Some(Value::U16(2)));
        assert_eq!(pid(&read(3, &list, "TList")), Some(Value::U16(5)));
        // A `TExMap` of no pairs, of version 1: its `TObject` alike.
        let mut map = vec![0x40, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 5, 0, 0, 0, 0x10, 0, 2];
        map.extend_from_slice(&[0, 0, 0, 0]);
        map[3] = u8::try_from(map.len() - 4).expect("short");
        assert_eq!(pid(&read(3, &map, "TExMap")), Some(Value::U16(5)));
        // A `TRefArray` of no references: its `TObject`'s, 2, and its own,
        // 7, each kept apart and offset once.
        let mut refs = vec![0x40, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 5, 0, 0, 0, 0x10, 0, 2];
        refs.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 7]);
        refs[3] = u8::try_from(refs.len() - 4).expect("short");
        let array = read(3, &refs, "TRefArray");
        assert_eq!(pid(&array), Some(Value::U16(5)));
        assert_eq!(array.get("fPID"), Some(&Value::U16(10)));
        // A referenced `TRef`: its `TObject`'s and its own alike.
        let referenced = [0, 1, 0, 0, 0, 5, 0, 0, 0, 0x10, 0, 2, 0, 7];
        let r#ref = read(3, &referenced, "TRef");
        assert_eq!(
            (pid(&r#ref), r#ref.get("fPID")),
            (Some(Value::U16(5)), Some(&Value::U16(10)))
        );
    }

    /// Where the indices of process IDs are is noted, with a member watched:
    /// not known once a registered decoder reads one by itself, or when what
    /// is read is not what is said.
    #[test]
    fn process_ids_are_found_in_the_buffer() {
        let none = StreamerSet::default();
        let decoders = Decoders::default().register("Mine", |r| {
            let pid = r.read_u16()?.wrapping_add(r.pid_offset());
            Ok(Value::U16(pid))
        });
        let read = |bytes: &[u8], class: &str| {
            let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Reposition)
                .decoders(&decoders)
                .watching("fBasketSeek");
            d.key(&mut RBuffer::new(bytes, 0), class).expect(class);
            d.into_watched().1
        };
        // A referenced `TRef`: the index of its `TObject`, and its own.
        let referenced = [0, 1, 0, 0, 0, 5, 0, 0, 0, 0x10, 0, 2, 0, 7];
        assert_eq!(read(&referenced, "TRef"), Some(vec![(10, 2), (12, 7)]));
        let mut refs = vec![0x40, 0, 0, 25, 0, 1, 0, 1, 0, 0, 0, 5, 0, 0, 0, 0];
        refs.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 7, 0, 0]);
        // Two bytes after the array, which its byte count has.
        refs[3] = 23;
        assert_eq!(read(&refs[..27], "TRefArray"), Some(vec![(25, 7)]));
        refs[3] = 25;
        assert_eq!(read(&refs, "TRefArray"), None);
        // `SmartRef`: a `TObject`, the index, and an entry.
        let mut smart = vec![0, 1, 0, 0, 0, 5, 0, 0, 0, 0, 0, 3];
        smart.extend_from_slice(&[0; 8]);
        assert_eq!(read(&smart, "JM::SmartRef"), Some(vec![(10, 3)]));
        assert_eq!(read(&[0, 1], "Mine"), None);
        // Of a list read without its items, those in them are; not those of
        // a basket, which is not decoded: it is among the items, if kept.
        let list = |only: bool, class: &[u8], item: &[u8]| {
            let mut bytes = vec![0, 5, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
            let len = u8::try_from(4 + class.len() + 1 + item.len()).expect("short");
            bytes.extend_from_slice(&[0x40, 0, 0, len, 0xff, 0xff, 0xff, 0xff]);
            bytes.extend_from_slice(class);
            bytes.push(0);
            bytes.extend_from_slice(item);
            bytes.push(0);
            let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Reposition)
                .watching("fBasketSeek")
                .only_places(only);
            let read = d.key(&mut RBuffer::new(&bytes, 0), "TList").expect("list");
            let items = read.as_object().and_then(|o| o.get("fObjects"));
            let kept = matches!(items, Some(Value::List(items)) if items.len() == 1);
            assert_eq!(kept, !only);
            d.into_watched().1
        };
        let places = Some(vec![(40, 2), (42, 7)]);
        assert_eq!(list(true, b"TRef", &referenced), places);
        assert_eq!(list(true, b"TBasket", &referenced), None);
        assert_eq!(list(false, b"TBasket", &referenced), Some(Vec::new()));
        assert_eq!(
            read(&[0, 1, 0, 0, 0, 5, 0, 0, 0, 0], "TObject"),
            Some(Vec::new())
        );
    }

    /// A class of a template that only a registered decoder reads is an
    /// object of it: of a decoder of any version, whatever its bytes, or
    /// of one of the version its header says.
    #[test]
    fn templates_only_a_registered_decoder_reads_are_its_objects() {
        let none = StreamerSet::default();
        let read = |decoders: &Decoders, bytes: &[u8]| {
            let mut d =
                Decoder::new(&none, super::super::builtin(), OnMismatch::Fail).decoders(decoders);
            d.value_of_type(&mut RBuffer::new(bytes, 0), "Foo<int>", true)
        };
        let any = Decoders::new().register("Foo<int>", |r| Ok(Value::U8(r.read_u8()?)));
        assert_eq!(read(&any, &[7]).expect("any version"), Value::U8(7));
        let first = Decoders::new().register_versions("Foo<int>", 1..=1, |r| {
            let h = r.read_header()?;
            r.skip_to_end(h)?;
            Ok(Value::I8(1))
        });
        let one = [0x40, 0, 0, 2, 0, 1];
        assert_eq!(read(&first, &one).expect("version 1"), Value::I8(1));
    }

    /// A decoder of some versions is not run on an object whose version
    /// cannot be read ahead: that is said, of a class the file does not
    /// describe. One of another version is not said to be.
    #[test]
    fn versions_not_read_ahead_are_said() {
        const SAID: &str = "the version of an object of Point could not be read ahead";
        let none = StreamerSet::default();
        let s = Decoders::new().register_versions("Point", 1..=1, |_| Ok(Value::I8(1)));
        let said = |bytes: &[u8]| {
            let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail).decoders(&s);
            let _ = d.whole(&mut RBuffer::new(bytes, 0), "Point");
            d.into_diagnostics()
                .iter()
                .filter(|d| d.message() == SAID)
                .count()
        };
        assert_eq!(said(&[0]), 1);
        assert_eq!(said(&[0x40, 0, 0, 2, 0, 2]), 0);
    }

    /// The key's object, read by a decoder as another value, is no object
    /// a pointer read after it refers to: such a pointer is null.
    #[test]
    fn a_key_object_read_as_no_object_is_not_referred_to() {
        let none = StreamerSet::default();
        let s = Decoders::new().register("Point", |r| Ok(Value::I32(r.read_i32()?)));
        let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail).decoders(&s);
        let v = d.own_whole(&mut RBuffer::new(&[0, 0, 0, 7], 0), "Point");
        assert_eq!(v.expect("a number"), Value::I32(7));
        let to_key = d.object_any(&mut RBuffer::new(&1_u32.to_be_bytes(), 0));
        assert_eq!(to_key.expect("null"), Value::Null);
    }

    /// A pair no description has is read by the types its name has, and
    /// leaves the depth as it found it.
    #[test]
    fn undescribed_pairs_are_read_by_their_types() {
        let none = StreamerSet::default();
        let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail);
        assert!(
            d.info("pair<int,short>", 0, Said::Nothing)
                .expect("one layout")
                .is_none()
        );
        let bytes = [0x40, 0, 0, 8, 0, 1, 0, 0, 0, 7, 0, 8];
        let v = d
            .value_of_type(&mut RBuffer::new(&bytes, 0), "pair<int,short>", true)
            .expect("pair");
        let pair = v.as_object().expect("an object");
        assert_eq!(
            (pair.get("first"), pair.get("second")),
            (Some(&Value::I32(7)), Some(&Value::I16(8)))
        );
        assert_eq!(d.depth, 0);
        // A pair in one, with a header of its own.
        let bytes = [
            &[0x40, 0, 0, 18, 0, 1, 0, 0, 0, 6][..],
            &[0x40, 0, 0, 8, 0, 1, 0, 0, 0, 7, 0, 8],
        ];
        let t = "pair<int,pair<int,short> >";
        let v = d
            .value_of_type(&mut RBuffer::new(&bytes.concat(), 0), t, true)
            .expect("pair");
        let outer = v.as_object().expect("an object");
        let inner = outer.get("second").and_then(Value::as_object);
        assert_eq!(inner.expect("a pair").get("second"), Some(&Value::I16(8)));
    }

    /// Objects read member by member have room for their bases and their
    /// members, no more: here one of each. The room asked for is all that
    /// changes, so it is what is checked; `Vec` may give more than asked,
    /// but not room for the three a base counted as a member too would ask.
    #[test]
    fn objects_read_member_by_member_have_room_for_their_bases_and_members() {
        let base = StreamerInfo::new_class(
            9,
            "Base",
            1,
            vec![StreamerElement::new_scalar("fB", Scalar::I32)],
            |_, _| None,
        );
        let elements = vec![
            StreamerElement::new_base("Base", 1, ""),
            StreamerElement::new_scalar("fX", Scalar::I32),
        ];
        let item = StreamerInfo::new_class(9, "Item", 1, elements, |_, _| None);
        let set = StreamerSet::new(vec![base, item]);
        // The header, the items' version (1), the count, every fB, every fX.
        let mut bytes = vec![0x40, 0, 0, 0, 0x40, 9, 0, 1, 0, 0, 0, 2];
        for x in [1_i32, 2, 10, 20] {
            bytes.extend_from_slice(&x.to_be_bytes());
        }
        bytes[3] = u8::try_from(bytes.len() - 4).expect("short");
        let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
        let v = d
            .value_of_type(&mut RBuffer::new(&bytes, 0), "vector<Item>", true)
            .expect("vector");
        let items = v.as_list().expect("items");
        let b = items[1].as_object().expect("an item");
        assert_eq!(b.get("fX").and_then(Value::as_i64), Some(20));
        let (bases, members) = b.capacities();
        assert!(
            bases >= 1 && (1..3).contains(&members),
            "{:?}",
            b.capacities()
        );
    }

    /// Of objects read member by member, each member is counted with its
    /// name: a longer name, so much more.
    #[test]
    fn members_read_member_by_member_count_their_names() {
        let spent = |name: &str| {
            let elements = vec![StreamerElement::new_std_string(name)];
            let info = StreamerInfo::new_class(9, "Item", 1, elements, |_, _| None);
            let set = StreamerSet::new(vec![info]);
            // The header, the items' version, the count, then the strings
            // behind a header of their own.
            let mut bytes = vec![0x40, 0, 0, 0, 0x40, 9, 0, 1, 0, 0, 0, 2];
            bytes.extend_from_slice(&[0x40, 0, 0, 4, 0, 1, 0, 0]);
            bytes[3] = u8::try_from(bytes.len() - 4).expect("short");
            let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
            d.value_of_type(&mut RBuffer::new(&bytes, 0), "vector<Item>", true)
                .expect("vector");
            d.spent
        };
        assert_eq!(spent("abcd"), spent("ab") + 2 * 2);
    }

    /// What a decoder reads in place of an object is charged as the object
    /// it stands for.
    #[test]
    fn values_decoders_read_are_charged_as_objects() {
        let none = StreamerSet::default();
        let spent = |s: &Decoders| {
            let mut d = Decoder::new(&none, super::super::builtin(), OnMismatch::Fail).decoders(s);
            d.whole(&mut RBuffer::new(&[0, 0, 0, 7], 0), "Point")
                .expect("read");
            d.spent
        };
        let number = Decoders::new().register("Point", |r| Ok(Value::I32(r.read_i32()?)));
        let value = size_of::<Value>();
        let object = size_of::<DynObject>();
        assert_eq!(spent(&number), value + object + "Point".len());
        let empty = Decoders::new().register("Point", |r| {
            r.read_i32()?;
            Ok(Value::Object(Box::new(DynObject::new("Point"))))
        });
        assert_eq!(spent(&empty), value + object + "Point".len());
    }

    /// A class rhizoid streams itself is not read as a collection streamed
    /// member by member, of an undescribed class, even with its header.
    #[test]
    fn classes_rhizoid_streams_are_not_read_as_undescribed_collections() {
        let elements = vec![StreamerElement::new_scalar("fX", Scalar::I32)];
        let info = StreamerInfo::new_class(9, "Item", 1, elements, |_, _| None);
        let checksum = info.checksum();
        let set = StreamerSet::new(vec![info]);
        let mut bytes = vec![0x40, 0, 0, 0, 0x40, 9, 0, 0];
        bytes.extend_from_slice(&checksum.to_be_bytes());
        bytes.extend_from_slice(&[0, 0, 0, 2, 0, 0, 0, 7, 0, 0, 0, 8]);
        bytes[3] = u8::try_from(bytes.len() - 4).expect("short");
        let read = |class: &str| {
            let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
            let mut r = RBuffer::new(&bytes, 0);
            let v = d.undescribed_collection(&mut r, class).expect(class);
            (v.is_some(), r.position())
        };
        assert_eq!(read("Container_v1"), (true, bytes.len()));
        assert!(super::super::builtin().latest("TExMap").is_none());
        assert_eq!(read("TExMap"), (false, 0));
    }

    /// Two layouts of `Track` at version 1, as two builds of a class
    /// without a `ClassDef` describe it.
    fn two_tracks() -> (StreamerSet, u32, u32) {
        let track = |members: &[(&str, Scalar)]| {
            let members = members
                .iter()
                .map(|&(name, s)| StreamerElement::new_scalar(name, s))
                .collect();
            StreamerInfo::new_class(9, "Track", 1, members, |_, _| None)
        };
        let one = track(&[("fId", Scalar::I32), ("fPt", Scalar::F32)]);
        let two = track(&[("fPt", Scalar::F64), ("fId", Scalar::I32)]);
        let (a, b) = (one.checksum(), two.checksum());
        (StreamerSet::new(vec![one, two]), a, b)
    }

    /// An object behind a byte count: `head` (its version, and a checksum
    /// after a version 0), then `body`.
    fn counted(head: &[u8], body: &[u8]) -> Vec<u8> {
        let n = u32::try_from(head.len() + body.len()).expect("small") | 0x4000_0000;
        [&n.to_be_bytes()[..], head, body].concat()
    }

    /// An object is read with the layout its checksum says; one that says
    /// only its version, or a checksum of neither, is refused. With one
    /// layout, an object of a checksum it does not have reads with it,
    /// and is said to.
    #[test]
    fn objects_are_read_with_the_layout_they_say() {
        let (set, a, b) = two_tracks();
        let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
        let body = [&2.5_f64.to_be_bytes()[..], &7_i32.to_be_bytes()].concat();
        let said = |sum: u32| [&[0, 0][..], &sum.to_be_bytes()].concat();
        let track = d
            .object(&mut RBuffer::new(&counted(&said(b), &body), 0), "Track")
            .expect("of layout two");
        assert_eq!(track.get("fPt"), Some(&Value::F64(2.5)));
        assert_eq!(track.get("fId"), Some(&Value::I32(7)));
        assert_eq!(track.layout_checksum(), Some(b));
        let refused = |says: &str| {
            format!(
                "class Track version 1 is described with two layouts (checksums {a:#010x} and \
                 {b:#010x}), with `fId: int` in one and `fPt: double` in the other, and {says}, \
                 so rhizoid cannot tell which this object was written with: it is not read, as \
                 with the wrong layout its values would be wrong; ROOT reads it right only with \
                 the dictionary of the class as it was written (in class Track)"
            )
        };
        let mut read = |bytes: &[u8]| {
            d.object(&mut RBuffer::new(bytes, 0), "Track")
                .expect_err("two layouts")
                .to_string()
        };
        assert_eq!(
            read(&counted(&[0, 1], &body)),
            refused("nothing says which")
        );
        assert_eq!(
            read(&counted(&said(7), &body)),
            refused("the object says checksum 0x00000007, which is neither")
        );
        // One layout: read with it, whatever checksum is said.
        let one = StreamerSet::new(vec![
            set.iter()
                .find(|i| i.checksum() == a)
                .map(|i| (**i).clone())
                .expect("layout one"),
        ]);
        let mut d = Decoder::new(&one, super::super::builtin(), OnMismatch::Fail);
        let body = [&7_i32.to_be_bytes()[..], &2.5_f32.to_be_bytes()].concat();
        let track = d
            .object(&mut RBuffer::new(&counted(&said(7), &body), 0), "Track")
            .expect("of the only layout");
        assert_eq!(track.get("fPt"), Some(&Value::F32(2.5)));
        assert_eq!(track.layout_checksum(), None);
        let notes: Vec<String> = d
            .into_diagnostics()
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(
            notes[0].contains(&format!(
                "an object of Track says checksum 0x00000007, which no description of it has; \
                 read with the one of version 1, checksum {a:#010x}"
            )),
            "{notes:?}"
        );
    }

    /// The objects of a `TClonesArray` streamed member by member say only
    /// the version of their class (`"Track;1"`): of a class with two
    /// layouts there, they are refused.
    #[test]
    fn clones_of_a_class_with_two_layouts_are_refused() {
        let (set, a, b) = two_tracks();
        let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
        // TObject, with kBypassStreamer; no name; the class; one object,
        // from 0.
        let tobject = [0, 1, 0, 0, 0, 0, 0, 0, 0x10, 0];
        let of = b"Track;1";
        let len = u8::try_from(of.len()).expect("short");
        let body = [
            &tobject[..],
            &[0, len],
            of,
            &1_i32.to_be_bytes(),
            &0_i32.to_be_bytes(),
        ]
        .concat();
        let e = d
            .object(
                &mut RBuffer::new(&counted(&[0, 3], &body), 0),
                "TClonesArray",
            )
            .expect_err("two layouts");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        assert!(
            e.to_string().starts_with(&format!(
                "class Track version 1 is described with two layouts (checksums {a:#010x} and \
                 {b:#010x})"
            )),
            "{e}"
        );
        assert!(e.to_string().contains(", and nothing says which, "), "{e}");
    }

    /// Objects of one of two layouts, read member by member, keep the
    /// checksum of theirs, and the decoder says it kept one; it is as deep
    /// after them as before.
    #[test]
    fn objects_read_member_by_member_keep_their_layout() {
        let (set, _, b) = two_tracks();
        let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
        assert!(!d.kept_layout());
        let body = [&2.5_f64.to_be_bytes()[..], &7_i32.to_be_bytes()].concat();
        let objects = d
            .member_wise_objects(&mut RBuffer::new(&body, 0), "Track", 1, Said::Branch(b), 1)
            .expect("member by member");
        assert_eq!(objects.len(), 1);
        assert_eq!(objects[0].get("fPt"), Some(&Value::F64(2.5)));
        assert_eq!(objects[0].get("fId"), Some(&Value::I32(7)));
        assert_eq!(objects[0].layout_checksum(), Some(b));
        assert!(d.kept_layout());
        assert_eq!(d.depth, 0);
    }

    /// The objects of a loop member (`Marker* fItems; //[fN]`) that cannot
    /// be read are kept as their bytes, when a byte count says where they
    /// end; without one, or of a damaged object, it is an error.
    #[test]
    fn loops_of_objects_not_read_are_kept_as_their_bytes() {
        let holder = StreamerInfo::new_class(
            9,
            "Holder",
            1,
            vec![
                StreamerElement::new_counter("fN"),
                StreamerElement::new_loop("fItems", "Marker", "fN"),
            ],
            |_, _| None,
        );
        let marker = StreamerInfo::new_class(9, "Marker", 4, Vec::new(), |_, _| None);
        let set = StreamerSet::new(vec![holder, marker]);
        let read = |items: &[u8]| {
            let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
            let bytes = counted(&[0, 1], &[&1_i32.to_be_bytes()[..], items].concat());
            d.object(&mut RBuffer::new(&bytes, 0), "Holder")
        };
        // A marker of a version not described, with a byte: unsupported.
        let item = counted(&[0, 3], &[7]);
        let framed = counted(&[0, 1], &item);
        let holder = read(&framed).expect("kept as bytes");
        assert_eq!(
            holder.get("fItems"),
            Some(&Value::Opaque {
                class: "Marker*".to_owned(),
                bytes: framed.clone().into(),
            })
        );
        // Without a byte count, nothing says where the loop ends.
        let bare = [&[0, 1][..], &item].concat();
        let e = read(&bare).expect_err("no byte count");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        // A marker cut short is damaged, not unsupported.
        let short = counted(&[0, 1], &[0]);
        let e = read(&short).expect_err("cut short");
        assert_eq!(e.kind(), ErrorKind::UnexpectedEof);
    }

    /// The object of a key of a class of a template that is no collection
    /// is the key's own, at id 0, as one of any other class.
    #[test]
    fn objects_of_class_templates_are_the_key_s_own() {
        let boxed = StreamerInfo::new_class(
            9,
            "Box<int,float>",
            1,
            vec![StreamerElement::new_scalar("fN", Scalar::I32)],
            |_, _| None,
        );
        let set = StreamerSet::new(vec![boxed]);
        let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
        let bytes = counted(&[0, 1], &7_i32.to_be_bytes());
        let v = d
            .key(&mut RBuffer::new(&bytes, 0), "Box<int,float>")
            .expect("the key's object");
        let o = v.as_object().expect("an object");
        assert_eq!(o.get("fN"), Some(&Value::I32(7)));
        assert_eq!(o.id(), Some(0));
    }

    /// A base of a streamer of its own (`TArrayD`) of objects read member
    /// by member is read whole, by that streamer, even where the file
    /// describes it.
    #[test]
    fn bases_of_their_own_streamers_are_read_whole() {
        let tarray = StreamerInfo::new_class(
            9,
            "TArrayD",
            1,
            vec![StreamerElement::new_scalar("fN", Scalar::I32)],
            |_, _| None,
        );
        let wrapper = StreamerInfo::new_class(
            9,
            "Wrapper",
            1,
            vec![StreamerElement::new_base("TArrayD", 1, "")],
            |_, _| None,
        );
        let set = StreamerSet::new(vec![tarray, wrapper]);
        let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
        let bytes = [&1_i32.to_be_bytes()[..], &1.5_f64.to_be_bytes()].concat();
        let mut r = RBuffer::new(&bytes, 0);
        let objects = d
            .member_wise_objects(&mut r, "Wrapper", 1, Said::Nothing, 1)
            .expect("member by member");
        let base = objects[0].base("TArrayD").expect("the base");
        assert_eq!(base.get("fN"), Some(&Value::I32(1)));
        assert_eq!(
            base.get("fArray")
                .and_then(Value::as_array)
                .map(Scalars::to_f64_vec),
            Some(vec![1.5])
        );
        assert_eq!(r.remaining(), 0);
    }

    /// The members of an object without its header are read with the
    /// description of the version said, not the newest.
    #[test]
    fn members_alone_are_read_with_the_version_said() {
        let hit = |version, members: &[(&str, Scalar)]| {
            let members = members
                .iter()
                .map(|&(name, s)| StreamerElement::new_scalar(name, s))
                .collect();
            StreamerInfo::new_class(9, "Hit", version, members, |_, _| None)
        };
        let set = StreamerSet::new(vec![
            hit(1, &[("fA", Scalar::I32)]),
            hit(2, &[("fA", Scalar::I32), ("fB", Scalar::F32)]),
        ]);
        let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
        let bytes = 7_i32.to_be_bytes();
        let mut r = RBuffer::new(&bytes, 0);
        let hit = d
            .object_members(&mut r, "Hit", 1, Said::Nothing)
            .expect("version 1");
        assert_eq!(hit.version(), 1);
        assert_eq!(hit.get("fA"), Some(&Value::I32(7)));
        assert_eq!(hit.get("fB"), None);
        assert_eq!(r.remaining(), 0);
    }

    /// Strings of a pair (`kSTLstring`, 365), of objects read member by
    /// member, have no header: each is its length and bytes.
    #[test]
    fn strings_of_pairs_read_member_by_member_have_no_header() {
        let named = StreamerInfo::new_class(
            9,
            "Named",
            1,
            vec![StreamerElement::new_pair_string("fS")],
            |_, _| None,
        );
        let set = StreamerSet::new(vec![named]);
        let mut d = Decoder::new(&set, super::super::builtin(), OnMismatch::Fail);
        let bytes = [2, b'h', b'i', 2, b'y', b'o'];
        let mut r = RBuffer::new(&bytes, 0);
        let objects = d
            .member_wise_objects(&mut r, "Named", 1, Said::Nothing, 2)
            .expect("member by member");
        let strings: Vec<Option<&str>> = objects
            .iter()
            .map(|o| o.get("fS").and_then(Value::as_str))
            .collect();
        assert_eq!(strings, [Some("hi"), Some("yo")]);
        assert_eq!(r.remaining(), 0);
    }
}
