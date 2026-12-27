//! The dynamic encoder: a [`DynObject`] written by its class description.
//!
//! Members are matched to the description by name. A base class absent
//! from the object is built on the fly, and takes its members from the
//! derived object, so objects built in code can stay flat:
//! `DynObject::new("TH1D").with("fEntries", 3.0)` puts `fEntries` in `TH1`.
//! Members not set are written as zero, empty or null.

use std::collections::{HashMap, HashSet};
use std::ptr;
use std::sync::Arc;

use crate::core::buffer::WBuffer;
use crate::core::error::{Context, Error, Result};

use super::custom::Decoders;
use super::decode::{
    CppType, LoopItems, MAX_DEPTH, Template, is_not_writable, split_args, tarray_scalar, too_deep,
    too_many_arguments,
};
use super::frame::{
    ClassTags, HasClassTags, MEMBER_WISE, TOBJECT_DEFAULT_BITS, begin_object, map_position,
    write_tagged, write_tobject,
};
use super::info::{
    ElementKind, Packing, Scalar, StreamerElement, StreamerInfo, StreamerSet, pair_checksum,
};
use super::stack::Deep;
use super::undecoded::{Undecoded, Written};
use super::value::{DynObject, Scalars, Value, for_each_array};

/// The version in the header of an STL member: what ROOT 6.42 writes
/// (readers ignore it but for the member-wise bit).
const STL_VERSION: i16 = 10;

/// Classes with no `ClassDef` that ROOT writes as version 0 followed by
/// their checksum ("foreign" classes, `TBufferFile::WriteVersion`).
const FOREIGN: &[&str] = &["ROOT::TIOFeatures"];

/// Whether pointed-to objects of `class` are shared within a key, as ROOT
/// shares them by address: a tree's leaves sit in their branch's
/// `fLeaves` and again in `TTree::fLeaves` and `TLeaf::fLeafCount`; a
/// branch counting a variable array is in its parent's `fBranches` and in
/// `TBranchElement::fBranchCount`. The second time, a reference to the
/// first is written.
pub(crate) fn is_shared(class: &str) -> bool {
    class.starts_with("TLeaf") || class == "TBranchElement"
}

/// The class of a [`Value::Opaque`] the tree writer builds for a reference
/// to a shared object of the same key written (or being written) earlier,
/// named by its bytes: a branch of a split collection refers to its
/// counter, its parent, through `fBranchCount`. Reads give [`Value::Ref`]s.
pub(crate) const REFERENCE: &str = "@reference:";
/// Where the key's object is in the map of its buffer, which ROOT maps
/// first (`TKey`'s `MapObject`): a slice of a `TPie` refers to its pie so.
pub(crate) const KEY_OBJECT_TAG: u32 = 1;

/// Encodes the objects of one key.
/// What writing one object used.
pub(crate) struct Used {
    /// The classes written, in first-use order.
    pub(crate) classes: Vec<String>,
    /// The descriptions they were written with.
    pub(crate) infos: Vec<Arc<StreamerInfo>>,
    /// The descriptions of the file the object was read from.
    pub(crate) source: Option<Arc<StreamerSet>>,
    /// Those of `infos` of which an object was written without the
    /// checksum of its layout (a version alone).
    pub(crate) unsaid: Vec<Arc<StreamerInfo>>,
}

pub(crate) struct Encoder<'s> {
    set: &'s StreamerSet,
    source: Option<Arc<StreamerSet>>,
    infos: Vec<Arc<StreamerInfo>>,
    /// Those of `infos` of which an object was written with a version alone.
    unsaid: Vec<Arc<StreamerInfo>>,
    tags: ClassTags,
    used: Vec<String>,
    consumed: HashSet<(usize, usize)>,
    /// Shared objects written so far, by class and name, with their map
    /// positions.
    shared: HashMap<(String, String), Vec<(u32, DynObject)>>,
    /// Where each shared object starts, by class and name, from the moment
    /// it starts (references to it may come from inside it).
    positions: HashMap<(String, String), u32>,
    /// Where the objects with an id start, from the moment they start
    /// (references to them may come from inside them), and which object it
    /// is (its address): two objects of one id, from two reads, make a
    /// reference to it ambiguous (`None`).
    ids: HashMap<u32, Option<(u32, usize)>>,
    /// Where what undecoded parts may name was written.
    written: Written,
    /// How deep the objects being written nest.
    depth: u32,
    /// Whether objects nested past the room of the caller's thread are
    /// written on threads of rhizoid's own: the write's `deep_threads`.
    deep: Deep,
    /// Whether objects say that references name them.
    keeps_references: bool,
}

impl HasClassTags for Encoder<'_> {
    fn class_tags(&mut self) -> &mut ClassTags {
        &mut self.tags
    }
}

impl<'s> Encoder<'s> {
    pub(crate) fn new(set: &'s StreamerSet) -> Self {
        Self {
            set,
            source: None,
            infos: Vec::new(),
            unsaid: Vec::new(),
            tags: ClassTags::default(),
            used: Vec::new(),
            consumed: HashSet::new(),
            shared: HashMap::new(),
            positions: HashMap::new(),
            ids: HashMap::new(),
            written: Written::default(),
            depth: 0,
            deep: Deep::write(false),
            keeps_references: false,
        }
    }

    /// The same encoder, going on on threads of rhizoid's own past the
    /// room of the caller's thread if `deep` says so (by default not).
    pub(crate) fn deep(mut self, deep: Deep) -> Self {
        self.deep = deep;
        self
    }

    /// The same encoder; with `kept`, objects that references name still say
    /// so, with the number of their process as they have it (`fPID`): the
    /// file has that process.
    pub(crate) fn keeping_references(mut self, kept: bool) -> Self {
        self.keeps_references = kept;
        self.written.copied = kept;
        self
    }

    /// The same encoder; with `yes`, of an object whose place is not known
    /// yet, to know whether it can be written: an undecoded part that can only
    /// be where it was is refused.
    pub(crate) fn unplaced(mut self, yes: bool) -> Self {
        self.written.unplaced = yes;
        self
    }

    /// The classes written, in first-use order; the descriptions they were
    /// written with; and the descriptions of the file the object came from.
    pub(crate) fn into_used(self) -> Used {
        Used {
            classes: self.used,
            infos: self.infos,
            source: self.source,
            unsaid: self.unsaid,
        }
    }

    fn note_used(&mut self, class: &str) {
        if !self.used.iter().any(|c| c == class) {
            self.used.push(class.to_owned());
        }
    }

    /// Encodes the object of a key, and checks that every member of objects
    /// built in code was written.
    pub(crate) fn top(&mut self, w: &mut WBuffer, obj: &DynObject) -> Result<()> {
        self.source = obj.source().cloned();
        self.map_self(obj);
        self.written.top(obj);
        self.object(w, obj, &[])?;
        self.check_consumed(obj)
    }

    /// Notes `obj`, the key's object (or a tree entry's), where ROOT maps
    /// it: at 1.
    pub(crate) fn map_self(&mut self, obj: &DynObject) {
        if let Some(id) = obj.id() {
            self.note_id(id, KEY_OBJECT_TAG, obj);
        }
    }

    /// Notes that the object `obj` of id `id` starts at `at`.
    fn note_id(&mut self, id: u32, at: u32, obj: &DynObject) {
        let address = ptr::from_ref(obj) as usize;
        self.ids
            .entry(id)
            .and_modify(|seen| {
                if seen.is_some_and(|(_, a)| a != address) {
                    *seen = None;
                }
            })
            .or_insert(Some((at, address)));
    }

    /// Writes what is not decoded, of `class`, behind the pointer at
    /// `pointer` if it is behind one.
    fn undecoded(
        &mut self,
        w: &mut WBuffer,
        class: &str,
        bytes: &Undecoded,
        pointer: Option<u32>,
    ) -> Result<()> {
        self.written.write(w, &self.tags, (class, bytes), pointer)
    }

    /// A pointer to what is not decoded, of `class`.
    fn undecoded_pointer(&mut self, w: &mut WBuffer, class: &str, bytes: &Undecoded) -> Result<()> {
        let at = map_position(w.key_position()?)?;
        write_tagged(w, self, class, |w, me| {
            me.undecoded(w, class, bytes, Some(at))
        })
    }

    /// Marks every member of `obj` written.
    fn mark_consumed(&mut self, obj: &DynObject) {
        let at = ptr::from_ref(obj).addr();
        for (i, (_, value)) in obj.own_members().iter().enumerate() {
            self.consumed.insert((at, i));
            match value {
                Value::Object(o) => self.mark_consumed(o),
                Value::List(items) => {
                    for o in items.iter().filter_map(Value::as_object) {
                        self.mark_consumed(o);
                    }
                }
                _ => {}
            }
        }
        for b in obj.bases() {
            self.mark_consumed(b);
        }
    }

    fn check_consumed(&self, obj: &DynObject) -> Result<()> {
        let at = ptr::from_ref(obj).addr();
        for (i, (name, value)) in obj.own_members().iter().enumerate() {
            if obj.version() == 0 && !self.consumed.contains(&(at, i)) {
                return Err(Error::invalid_input(format!(
                    "no member `{name}` in class {} as described",
                    obj.class()
                )));
            }
            match value {
                Value::Object(o) => self.check_consumed(o)?,
                Value::List(items) => {
                    for o in items.iter().filter_map(Value::as_object) {
                        self.check_consumed(o)?;
                    }
                }
                _ => {}
            }
        }
        obj.bases().iter().try_for_each(|b| self.check_consumed(b))
    }

    /// The same encoder, writing objects by these descriptions.
    pub(crate) fn described_by(mut self, set: &Arc<StreamerSet>) -> Self {
        self.source = Some(Arc::clone(set));
        self
    }

    /// Writes one member of an object, as it is streamed in it (a member of
    /// a split branch); `chain` is the owning object, then those it is a
    /// base part of.
    pub(crate) fn member(
        &mut self,
        w: &mut WBuffer,
        el: &StreamerElement,
        chain: &[&DynObject],
    ) -> Result<()> {
        if self.source.is_none() {
            self.source = chain.first().and_then(|o| o.source().cloned());
        }
        self.element(w, el, chain)
    }

    /// Writes a member of several objects that is a collection: those of the
    /// objects back to back, after one header (a member of the objects of a
    /// split collection).
    pub(crate) fn member_of_items(
        &mut self,
        w: &mut WBuffer,
        el: &StreamerElement,
        values: &[Value],
    ) -> Result<()> {
        let ElementKind::Stl {
            container,
            value_type,
        } = el.kind()
        else {
            return Err(Error::invalid_input(format!(
                "member {} is not a collection",
                el.name()
            )));
        };
        let t = Template::parse(container, value_type)?;
        if let Some((types, checksum)) = self.pair_types(&t)? {
            let start = begin_pairs(w, checksum);
            for value in values {
                let pairs = value.as_list().unwrap_or_default();
                self.pairs(w, types, pairs)?;
            }
            return w.patch_byte_count(start);
        }
        let start = begin_object(w, STL_VERSION);
        for value in values {
            self.stl(w, &t, Some(value), false)?;
        }
        w.patch_byte_count(start)
    }

    /// Finds a member in the object or, failing that, in the derived objects
    /// it was built from, and marks it written.
    fn lookup<'o>(&mut self, name: &str, chain: &[&'o DynObject]) -> Option<&'o Value> {
        chain.iter().find_map(|o| {
            let i = o.own_members().iter().position(|(n, _)| &**n == name)?;
            self.consumed.insert((ptr::from_ref(*o).addr(), i));
            o.own_members().get(i).map(|(_, v)| v)
        })
    }

    /// The description to write `obj` with: the one it was read with (from
    /// its file's descriptions, else the crate's; of a class described with
    /// two layouts at its version, the one of its checksum), else the
    /// newest known.
    fn info(&self, obj: &DynObject) -> Option<Arc<StreamerInfo>> {
        fn exact<'a>(
            s: &'a StreamerSet,
            class: &str,
            version: i32,
        ) -> Option<&'a Arc<StreamerInfo>> {
            (version > 0).then(|| s.get(class, version)).flatten()
        }
        let (class, version) = (obj.class(), i32::from(obj.version()));
        let source = self.source.as_deref();
        let layout = |s: &'_ StreamerSet| {
            obj.layout_checksum()
                .and_then(|sum| s.with_checksum(class, sum))
                .cloned()
        };
        if let Some(info) = source.and_then(layout).or_else(|| layout(self.set)) {
            return Some(info);
        }
        source
            .and_then(|s| exact(s, class, version))
            .or_else(|| exact(self.set, class, version))
            .or_else(|| source.and_then(|s| s.latest(class)))
            .or_else(|| self.set.latest(class))
            .cloned()
    }

    /// Writes `obj` with its class's streamer. `loose` are the objects it is
    /// a base part of, whose members it may take.
    pub(crate) fn object(
        &mut self,
        w: &mut WBuffer,
        obj: &DynObject,
        loose: &[&DynObject],
    ) -> Result<()> {
        let class = obj.class();
        let mut chain = Vec::with_capacity(loose.len() + 1);
        chain.push(obj);
        chain.extend_from_slice(loose);
        if self.depth >= MAX_DEPTH {
            return Err(Error::limit_exceeded(format!(
                "objects nested more than {MAX_DEPTH} deep"
            )));
        }
        self.depth += 1;
        let out = super::deeper(self.deep, || self.object_inner(w, obj, &chain));
        self.depth -= 1;
        out.map_err(|e| {
            if e.context()
                .any(|c| matches!(c, Context::Class(_) | Context::Member(..)))
            {
                e
            } else {
                e.with_context(Context::Class(class.to_owned()))
            }
        })
    }

    fn object_inner(
        &mut self,
        w: &mut WBuffer,
        obj: &DynObject,
        chain: &[&DynObject],
    ) -> Result<()> {
        let class = obj.class();
        if obj.is_decoded() {
            return Err(Error::unsupported(format!(
                "an object of {class} was read by a decoder of a hand-written streamer and \
                 cannot be written; copy its key with `copy_from`, `compact` or `merge`"
            )));
        }
        // One read from a file too, whose layout is its own library's.
        if class.starts_with("tuple<") {
            return Err(tuple_refused(class));
        }
        if self.hand_written(w, class, chain)? {
            return Ok(());
        }
        if Decoders::builtin().contains(class) {
            return Err(Error::unsupported(format!(
                "objects of {class} are written by a hand-written streamer rhizoid has no \
                 encoder for"
            )));
        }
        if is_not_writable(class) {
            return Err(Error::unsupported(format!(
                "writing class {class} is not supported yet"
            )));
        }
        let info = self.info(obj).ok_or_else(|| {
            Error::unsupported(match obj.undescribed() {
                Some(why) => why.to_string(),
                None => {
                    format!("no description of class {class} is known, so it cannot be written")
                }
            })
        })?;
        self.note_used(class);
        if !self.infos.iter().any(|i| {
            i.class_name() == class
                && i.class_version() == info.class_version()
                && i.checksum() == info.checksum()
        }) {
            self.infos.push(Arc::clone(&info));
        }
        let version = i16::try_from(info.class_version())
            .map_err(|_| Error::limit_exceeded("class version out of range"))?;
        // An object of one of two layouts of its class at version 1 or
        // less says which, as an object of a class without a `ClassDef`
        // does (`TBufferFile::WriteVersion`): ROOT reads it with the
        // description of that checksum. At a higher version, ROOT keeps one
        // description, and the object says its version.
        let says = version <= 1
            && (obj.layout_checksum().is_some()
                || FOREIGN.contains(&class)
                || class.starts_with("pair<"));
        let s = if says {
            let s = begin_object(w, 0);
            w.write_u32(info.checksum());
            s
        } else {
            if !self
                .unsaid
                .iter()
                .any(|i| i.is_same_version(&info) && i.checksum() == info.checksum())
            {
                self.unsaid.push(Arc::clone(&info));
            }
            begin_object(w, version)
        };
        for el in info.elements() {
            self.element(w, el, chain)?;
        }
        w.patch_byte_count(s)
    }

    /// Writes a member; an error names it.
    fn element(
        &mut self,
        w: &mut WBuffer,
        el: &StreamerElement,
        chain: &[&DynObject],
    ) -> Result<()> {
        self.element_inner(w, el, chain)
            .map_err(|e| match (el.kind(), chain.first()) {
                (ElementKind::Base { .. }, _) | (_, None) => e,
                (_, Some(object)) => e.with_context(Context::member(el.name(), object.class())),
            })
    }

    #[expect(clippy::too_many_lines, reason = "one arm per kind of member")]
    fn element_inner(
        &mut self,
        w: &mut WBuffer,
        el: &StreamerElement,
        chain: &[&DynObject],
    ) -> Result<()> {
        let name = el.name();
        match el.kind() {
            ElementKind::Base { .. } => match chain
                .first()
                .and_then(|o| o.bases().iter().find(|b| b.class() == name))
            {
                Some(b) => self.object(w, b, chain),
                None => self.object(w, &DynObject::new(name), chain),
            },
            ElementKind::Scalar(s) => {
                let v = self.lookup(name, chain);
                write_scalar(w, *s, v)
            }
            ElementKind::FixedArray { scalar, len } => {
                let v = self.lookup(name, chain);
                let n =
                    usize::try_from(*len).map_err(|_| Error::limit_exceeded("array too long"))?;
                write_array(w, *scalar, v, Some(n))
            }
            ElementKind::VarArray { scalar, count } => {
                let v = self.lookup(name, chain);
                // A null pointer, whatever the count.
                if matches!(v, Some(Value::Null)) {
                    w.write_u8(0);
                    return Ok(());
                }
                let n = array_len(v)?;
                // The count may sit in a base of an object read from a file
                // (`fNpoints` of `TGraph`, for `TGraphErrors::fEX`).
                let found = self.lookup(count, chain);
                let found = found.or_else(|| chain.first().and_then(|o| o.get(count)));
                let declared = match found {
                    None | Some(Value::Null) => 0,
                    Some(c) => c.as_i64().ok_or_else(|| {
                        Error::invalid_input(format!("{count} is not an integer"))
                    })?,
                };
                if usize::try_from(declared).ok() != Some(n) {
                    return Err(Error::invalid_input(format!(
                        "{n} values, but {count} is {declared}"
                    )));
                }
                if n == 0 {
                    w.write_u8(0);
                    Ok(())
                } else {
                    w.write_u8(1);
                    write_array(w, *scalar, v, None)
                }
            }
            ElementKind::Object | ElementKind::ObjectAny => match self.lookup(name, chain) {
                None | Some(Value::Null) => self.object(w, &DynObject::new(el.class_name()), &[]),
                // A tuple, which is the pair or the tuple of the member.
                Some(v @ Value::Object(o)) if o.class().is_empty() => {
                    self.tuple(w, el.class_name(), v)
                }
                Some(Value::Object(o)) => self.object(w, o, &[]),
                Some(Value::Opaque { class, bytes }) => self.undecoded(w, class, bytes, None),
                Some(v) => Err(Error::invalid_input(format!(
                    "expected an object, found {}",
                    v.type_name()
                ))),
            },
            ElementKind::ObjectPointer => {
                let v = self.lookup(name, chain);
                self.pointer(w, v, el.class_name())
            }
            // A std::string streamed as an STL member: byte count and
            // version around it, as ROOT writes it.
            ElementKind::StdString if matches!(el.type_code(), 300 | 500) => {
                let s = match self.lookup(name, chain) {
                    None | Some(Value::Null) => "",
                    Some(Value::String(s)) => s,
                    Some(v) => {
                        return Err(Error::invalid_input(format!(
                            "expected a string, found {}",
                            v.type_name()
                        )));
                    }
                };
                let start = begin_object(w, STL_VERSION);
                w.write_string(s)?;
                w.patch_byte_count(start)
            }
            ElementKind::TString | ElementKind::StdString => {
                let s = match self.lookup(name, chain) {
                    None | Some(Value::Null) => "",
                    Some(Value::String(s)) => s,
                    Some(v) => {
                        return Err(Error::invalid_input(format!(
                            "expected a string, found {}",
                            v.type_name()
                        )));
                    }
                };
                w.write_string(s)
            }
            ElementKind::CharStar => {
                let s = self
                    .lookup(name, chain)
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                w.write_len32(
                    u32::try_from(s.len()).map_err(|_| Error::limit_exceeded("string too long"))?,
                )?;
                w.write_bytes(s.as_bytes());
                Ok(())
            }
            ElementKind::Stl {
                container,
                value_type,
            } => {
                let v = self.lookup(name, chain);
                self.stl(w, &Template::parse(container, value_type)?, v, true)
            }
            ElementKind::Array { len, item, framed } => {
                let items = match self.lookup(name, chain) {
                    None | Some(Value::Null) => &[],
                    Some(Value::List(items)) => items.as_slice(),
                    Some(v) => {
                        return Err(Error::invalid_input(format!(
                            "expected a list, found {}",
                            v.type_name()
                        )));
                    }
                };
                let len =
                    usize::try_from(*len).map_err(|_| Error::limit_exceeded("array too long"))?;
                if !items.is_empty() && items.len() != len {
                    return Err(Error::invalid_input(format!(
                        "{} items, in an array of {len}",
                        items.len()
                    )));
                }
                let start = framed.then(|| begin_object(w, STL_VERSION));
                for i in 0..len {
                    self.array_item(w, el, item, items.get(i))?;
                }
                match start {
                    Some(start) => w.patch_byte_count(start),
                    None => Ok(()),
                }
            }
            ElementKind::Loop { count } => {
                let v = self.lookup(name, chain);
                let objects = match v {
                    None | Some(Value::Null) => &[],
                    Some(Value::List(objects)) => objects.as_slice(),
                    Some(Value::Opaque { class, bytes }) => {
                        return self.undecoded(w, class, bytes, None);
                    }
                    Some(v) => {
                        return Err(Error::invalid_input(format!(
                            "expected objects, found {}",
                            v.type_name()
                        )));
                    }
                };
                let found = self.lookup(count, chain);
                let found = found.or_else(|| chain.first().and_then(|o| o.get(count)));
                let declared = found.and_then(Value::as_i64).unwrap_or(0);
                if usize::try_from(declared).ok() != Some(objects.len()) {
                    return Err(Error::invalid_input(format!(
                        "{} objects, but {count} is {declared}",
                        objects.len()
                    )));
                }
                let start = begin_object(w, STL_VERSION);
                let items = LoopItems::of(el);
                for object in objects {
                    match (items, object) {
                        (LoopItems::Pointers, v) => {
                            self.pointer(w, Some(v), el.class_name())?;
                            continue;
                        }
                        (LoopItems::Strings, Value::String(s)) => {
                            w.write_string(s)?;
                            continue;
                        }
                        (LoopItems::Strings, v) => {
                            return Err(Error::invalid_input(format!(
                                "expected a string, found {}",
                                v.type_name()
                            )));
                        }
                        (LoopItems::Objects, _) => {}
                    }
                    let Value::Object(object) = object else {
                        return Err(Error::invalid_input(format!(
                            "expected an object, found {}",
                            object.type_name()
                        )));
                    };
                    self.object(w, object, &[])?;
                }
                w.patch_byte_count(start)
            }
            ElementKind::Unsupported(code) => Err(Error::unsupported(format!(
                "a type (code {code}) that this version cannot write"
            ))),
        }
    }

    /// An item of an array member, as the decoder reads it: an object with
    /// its header, a string, or a collection without a header of its own;
    /// none is an empty one.
    fn array_item(
        &mut self,
        w: &mut WBuffer,
        el: &StreamerElement,
        item: &ElementKind,
        v: Option<&Value>,
    ) -> Result<()> {
        match (item, v) {
            (ElementKind::TString | ElementKind::StdString, None | Some(Value::Null)) => {
                w.write_string("")
            }
            (ElementKind::TString | ElementKind::StdString, Some(Value::String(s))) => {
                w.write_string(s)
            }
            (
                ElementKind::Stl {
                    container,
                    value_type,
                },
                v,
            ) => self.stl(w, &Template::parse(container, value_type)?, v, false),
            (ElementKind::Object | ElementKind::ObjectAny, None | Some(Value::Null)) => {
                self.object(w, &DynObject::new(el.class_name()), &[])
            }
            (ElementKind::Object | ElementKind::ObjectAny, Some(Value::Object(o))) => {
                self.object(w, o, &[])
            }
            // `T* fX[n]`: each pointer behind its class tag, null ones too.
            (ElementKind::ObjectPointer, v) => self.pointer(w, v, el.class_name()),
            (_, Some(Value::Opaque { class, bytes })) => self.undecoded(w, class, bytes, None),
            (_, Some(v)) => Err(Error::invalid_input(format!(
                "an item of {} cannot be {}",
                el.type_name(),
                v.type_name()
            ))),
            (other, None) => Err(Error::unsupported(format!(
                "arrays of members of kind {other:?}"
            ))),
        }
    }

    /// An STL collection, object-wise as ROOT writes members: with a header
    /// (byte count, version) unless nested in another collection, then the
    /// size and the elements. One kept undecoded is written as such. Its type
    /// is parsed once, whatever is nested in it.
    fn stl(
        &mut self,
        w: &mut WBuffer,
        t: &Template<'_>,
        v: Option<&Value>,
        header: bool,
    ) -> Result<()> {
        if let Some(Value::Opaque { class, bytes }) = v {
            return self.undecoded(w, class, bytes, None);
        }
        if self.depth >= MAX_DEPTH {
            return Err(too_deep("collections"));
        }
        self.depth += 1;
        let out = super::deeper(self.deep, || self.stl_body(w, t, v, header));
        self.depth -= 1;
        out
    }

    fn stl_body(
        &mut self,
        w: &mut WBuffer,
        t: &Template<'_>,
        v: Option<&Value>,
        header: bool,
    ) -> Result<()> {
        let (container, args) = (t.container, t.args);
        if let (true, Some(Value::List(pairs))) = (header, v)
            && let Some((types, checksum)) = self.pair_types(t)?
        {
            let start = begin_pairs(w, checksum);
            self.pairs(w, types, pairs)?;
            return w.patch_byte_count(start);
        }
        let start = header.then(|| begin_object(w, STL_VERSION));
        let items: &[Value] = match v {
            None | Some(Value::Null) => &[],
            Some(Value::List(items)) => items,
            Some(Value::Array(array)) => {
                let Some(&CppType::Scalar(scalar)) = t.parts.first() else {
                    return Err(Error::invalid_input(format!(
                        "an array for std::{container}<{args}>"
                    )));
                };
                w.write_len32(
                    u32::try_from(array.len())
                        .map_err(|_| Error::limit_exceeded("collection too long"))?,
                )?;
                write_array(w, scalar, v, None)?;
                return start.map_or(Ok(()), |s| w.patch_byte_count(s));
            }
            Some(v) => {
                return Err(Error::invalid_input(format!(
                    "expected a collection, found {}",
                    v.type_name()
                )));
            }
        };
        w.write_len32(
            u32::try_from(items.len()).map_err(|_| Error::limit_exceeded("collection too long"))?,
        )?;
        match (container, t.parts.as_slice()) {
            (
                "vector" | "list" | "forward_list" | "deque" | "set" | "multiset" | "unordered_set"
                | "unordered_multiset" | "bitset",
                [item],
            ) => {
                for x in items {
                    self.stl_item(w, item, x)?;
                }
            }
            ("map" | "multimap" | "unordered_map" | "unordered_multimap", [key, value, ..]) => {
                for pair in items {
                    let [first, second] = two(pair)?;
                    self.stl_item(w, key, first)?;
                    self.stl_item(w, value, second)?;
                    pair.as_object()
                        .into_iter()
                        .for_each(|o| self.mark_consumed(o));
                }
            }
            _ => {
                return Err(Error::unsupported(format!(
                    "writing std::{container}<{args}> is not supported yet"
                )));
            }
        }
        start.map_or(Ok(()), |s| w.patch_byte_count(s))
    }

    /// The checksum of a pair's class, as it is described or as it would be.
    fn pair_checksum(&self, first: &str, second: &str) -> Option<u32> {
        let (first, second) = (first.trim(), second.trim());
        let space = if second.ends_with('>') { " " } else { "" };
        self.info(&DynObject::new(format!("pair<{first},{second}{space}>")))
            .map(|info| info.checksum())
            .or_else(|| pair_checksum(first, second))
    }

    /// The types of the pairs a collection is of, if it is, and the checksum
    /// of their class; of a map, if it is known.
    fn pair_types<'a, 't>(
        &self,
        t: &'a Template<'t>,
    ) -> Result<Option<([&'a CppType<'t>; 2], u32)>> {
        let checksum = |args: &str| match split_args(args).as_slice() {
            [first, second, ..] => self.pair_checksum(first, second),
            _ => None,
        };
        match (t.container, t.parts.as_slice()) {
            ("map" | "unordered_map", [key, value, ..]) => {
                Ok(checksum(t.args).map(|checksum| ([key, value], checksum)))
            }
            (_, [CppType::Template(pair)]) if pair.container == "pair" => {
                let args = pair.args;
                let [first, second] = pair.parts.as_slice() else {
                    return Err(Error::invalid_input(format!("a pair<{args}>")));
                };
                let checksum = checksum(args).ok_or_else(|| {
                    Error::unsupported(format!(
                        "writing pair<{args}>, which no description is known of"
                    ))
                })?;
                Ok(Some(([first, second], checksum)))
            }
            _ => Ok(None),
        }
    }

    /// Pairs, member by member as ROOT writes a collection of them: how
    /// many there are, every first member and every second one.
    fn pairs(&mut self, w: &mut WBuffer, types: [&CppType<'_>; 2], pairs: &[Value]) -> Result<()> {
        w.write_len32(
            u32::try_from(pairs.len()).map_err(|_| Error::limit_exceeded("collection too long"))?,
        )?;
        // Of no pairs, nothing more is written.
        let members = if pairs.is_empty() { 0 } else { 2 };
        for (at, t) in types.into_iter().enumerate().take(members) {
            // Strings and collections share one header.
            let start = t.has_header().then(|| begin_object(w, STL_VERSION));
            for pair in pairs {
                let [first, second] = two(pair)?;
                let v = if at == 0 { first } else { second };
                match t {
                    // A pointer to one is the collection alone (kSTLp).
                    CppType::Template(t) if t.pointee.is_some() => {
                        self.stl(w, t, Some(v), false)?;
                    }
                    t => self.stl_item(w, t, v)?,
                }
            }
            start.map_or(Ok(()), |s| w.patch_byte_count(s))?;
        }
        for pair in pairs.iter().filter_map(Value::as_object) {
            self.mark_consumed(pair);
        }
        Ok(())
    }

    /// A pair of the class, as an object.
    fn tuple(&mut self, w: &mut WBuffer, class: &str, value: &Value) -> Result<()> {
        if !class.starts_with("pair<") {
            return Err(tuple_refused(class));
        }
        let pair = value.as_object().ok_or_else(|| {
            Error::invalid_input(format!("a {class} is an object of two members"))
        })?;
        let mut names: Vec<&str> = pair.own_members().iter().map(|(n, _)| &**n).collect();
        names.sort_unstable();
        self.mark_consumed(pair);
        // Its members where they are, not copies (objects are known by
        // their addresses: references, ids), by name.
        if names == ["first", "second"] {
            return self.object(w, &DynObject::new(class), &[pair]);
        }
        // A Rust tuple's, by position: values built in code, of no ids.
        if names == ["_0", "_1"] {
            let [first, second] = two(value)?;
            let object = DynObject::new(class)
                .with("first", first.clone())
                .with("second", second.clone());
            return self.object(w, &object, &[]);
        }
        Err(Error::invalid_input(format!(
            "a {class} is an object of two members, `first` and `second`"
        )))
    }

    /// One element of an STL collection, as the decoder reads it.
    fn stl_item(&mut self, w: &mut WBuffer, t: &CppType<'_>, v: &Value) -> Result<()> {
        let class = match t {
            CppType::Scalar(s) => return write_scalar(w, *s, Some(v)),
            CppType::Text(_) => {
                return match v {
                    Value::String(s) => w.write_string(s),
                    Value::Null => w.write_string(""),
                    other => Err(Error::invalid_input(format!(
                        "expected a string, found {}",
                        other.type_name()
                    ))),
                };
            }
            CppType::Pointer(class) => return self.pointer(w, Some(v), class),
            CppType::Template(t) if t.container == "pair" => {
                return self.tuple(w, &t.class_name(), v);
            }
            CppType::Template(t) => {
                return match (t.pointee, v) {
                    // A null pointer, or one kept undecoded, which says its
                    // class.
                    (Some(class), Value::Null | Value::Opaque { .. }) => {
                        self.pointer(w, Some(v), class)
                    }
                    (Some(class), v) => {
                        write_tagged(w, self, class, |w, me| me.stl(w, t, Some(v), false))
                    }
                    (None, v) => self.stl(w, t, Some(v), false),
                };
            }
            CppType::TooDeep => return Err(too_deep("collections")),
            CppType::TooLong => return Err(too_many_arguments()),
            CppType::Class(class) if class.starts_with("tuple<") => {
                return self.tuple(w, class, v);
            }
            CppType::Class(class) => class,
        };
        match v {
            Value::Object(o) => self.object(w, o, &[]),
            Value::Opaque { class, bytes } => self.undecoded(w, class, bytes, None),
            other => Err(Error::invalid_input(format!(
                "expected an object of class {class}, found {}",
                other.type_name()
            ))),
        }
    }

    /// A pointer to a `class` (a member, an item of a collection or of an
    /// array): null, or a tagged object. A pointer to a `TString` is a
    /// string, the string alone behind its tag, as the decoder reads one;
    /// a string anywhere else is refused, as ROOT would not read it.
    fn pointer(&mut self, w: &mut WBuffer, v: Option<&Value>, class: &str) -> Result<()> {
        let tstring = class == "TString";
        match v {
            None | Some(Value::Null) => {
                w.write_u32(0);
                Ok(())
            }
            Some(Value::String(s)) if tstring => {
                write_tagged(w, self, "TString", |w, _| w.write_string(s))
            }
            // Built in code, without ids: the same object twice is one.
            Some(Value::Object(o)) if is_shared(o.class()) && o.id().is_none() => {
                let id = (
                    o.class().to_owned(),
                    o.get("fName")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                );
                if let Some((at, _)) = self
                    .shared
                    .get(&id)
                    .and_then(|v| v.iter().find(|(_, s)| s == &**o))
                {
                    w.write_map_ref(*at);
                    // Its members were written the first time.
                    self.mark_consumed(o);
                    return Ok(());
                }
                let at = map_position(w.key_position()?)?;
                self.positions.entry(id.clone()).or_insert(at);
                self.written.object(o, at);
                write_tagged(w, self, o.class(), |w, me| me.object(w, o, &[]))?;
                self.shared.entry(id).or_default().push((at, (**o).clone()));
                Ok(())
            }
            Some(Value::Ref(to)) => {
                let at = match self.ids.get(&to.id()) {
                    Some(Some((at, _))) => *at,
                    Some(None) => {
                        return Err(Error::invalid_input(format!(
                            "objects of id {id} from different reads: a reference to {} \
                             #{id} names either; `expanded()` them, or give them ids of \
                             their own (`set_id`)",
                            to.class(),
                            id = to.id()
                        )));
                    }
                    None => {
                        return Err(Error::invalid_input(format!(
                            "a reference to {} #{}, which is not written before it, nor \
                             around it: references are to objects written earlier in what \
                             is written",
                            to.class(),
                            to.id()
                        )));
                    }
                };
                // The key's object is at 1 wherever the buffer is.
                if at == KEY_OBJECT_TAG {
                    w.write_u32(at);
                } else {
                    w.write_map_ref(at);
                }
                Ok(())
            }
            Some(Value::Opaque { class, bytes }) if class.starts_with(REFERENCE) => {
                let id = (
                    class[REFERENCE.len()..].to_owned(),
                    String::from_utf8_lossy(bytes).into_owned(),
                );
                let at = self.positions.get(&id).copied().ok_or_else(|| {
                    Error::invalid_input(format!(
                        "a reference to {} `{}`, not written before",
                        id.0, id.1
                    ))
                })?;
                w.write_map_ref(at);
                Ok(())
            }
            Some(Value::Object(o)) => {
                let at = map_position(w.key_position()?)?;
                if let Some(id) = o.id() {
                    self.note_id(id, at, o);
                }
                self.written.object(o, at);
                if is_shared(o.class()) {
                    // A tree's own branches, which new ones count by name.
                    let name = o.get("fName").and_then(Value::as_str).unwrap_or_default();
                    let key = (o.class().to_owned(), name.to_owned());
                    self.positions.entry(key).or_insert(at);
                }
                write_tagged(w, self, o.class(), |w, me| me.object(w, o, &[]))
            }
            Some(Value::Opaque { class, bytes }) => self.undecoded_pointer(w, class, bytes),
            Some(v) if tstring => Err(Error::invalid_input(format!(
                "expected a string or null, found {}",
                v.type_name()
            ))),
            Some(v) => Err(Error::invalid_input(format!(
                "expected an object or null, found {}",
                v.type_name()
            ))),
        }
    }

    /// Classes whose streamers ROOT writes by hand.
    fn hand_written(&mut self, w: &mut WBuffer, class: &str, chain: &[&DynObject]) -> Result<bool> {
        if let Some(s) = tarray_scalar(class) {
            self.note_used(class);
            let v = self.lookup("fArray", chain);
            let _ = self.lookup("fN", chain);
            let n = array_len(v)?;
            w.write_len32(u32::try_from(n).map_err(|_| Error::limit_exceeded("array too long"))?)?;
            write_array(w, s, v, None)?;
            return Ok(true);
        }
        match class {
            "TObject" => {
                self.note_used(class);
                let unique_id = match self.lookup("fUniqueID", chain) {
                    Some(v) => u32::try_from(v)
                        .map_err(|e| Error::invalid_input(format!("fUniqueID: {e}")))?,
                    None => 0,
                };
                let bits = match self.lookup("fBits", chain) {
                    Some(v) => {
                        u32::try_from(v).map_err(|e| Error::invalid_input(format!("fBits: {e}")))?
                    }
                    None => TOBJECT_DEFAULT_BITS,
                };
                let process = self
                    .keeps_references
                    .then(|| self.lookup("fPID", chain))
                    .flatten()
                    .and_then(|v| u16::try_from(v).ok());
                write_tobject(w, unique_id, bits, process);
                Ok(true)
            }
            // `TQObject::Streamer` writes nothing.
            "TQObject" => Ok(true),
            "TList" | "THashList" | "TObjArray" => {
                self.note_used(class);
                self.collection(w, class, chain)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn collection(&mut self, w: &mut WBuffer, class: &str, chain: &[&DynObject]) -> Result<()> {
        let Some(&obj) = chain.first() else {
            return Err(Error::malformed("no object to write"));
        };
        let is_array = class == "TObjArray";
        let s = begin_object(w, if is_array { 3 } else { 5 });
        match obj.bases().iter().find(|b| b.class() == "TObject") {
            Some(b) => self.object(w, b, chain)?,
            None => self.object(w, &DynObject::new("TObject"), chain)?,
        }
        let name = self
            .lookup("fName", chain)
            .and_then(Value::as_str)
            .unwrap_or_default();
        w.write_string(name)?;
        let items = match self.lookup("fObjects", chain) {
            None | Some(Value::Null) => &[][..],
            Some(Value::List(items)) => items,
            Some(v) => {
                return Err(Error::invalid_input(format!(
                    "fObjects: expected a list, found {}",
                    v.type_name()
                )));
            }
        };
        w.write_len32(
            u32::try_from(items.len()).map_err(|_| Error::limit_exceeded("too many objects"))?,
        )?;
        if is_array {
            let lower = self
                .lookup("fLowerBound", chain)
                .and_then(Value::as_i64)
                .unwrap_or(0);
            w.write_i32(
                i32::try_from(lower)
                    .map_err(|_| Error::invalid_input("fLowerBound out of range"))?,
            );
        }
        let options = self
            .lookup("fOptions", chain)
            .and_then(Value::as_list)
            .unwrap_or_default();
        for (i, item) in items.iter().enumerate() {
            self.pointer(w, Some(item), "TObject")?;
            if !is_array {
                let option = options.get(i).and_then(Value::as_str).unwrap_or_default();
                w.write_string(option)?;
            }
        }
        w.patch_byte_count(s)
    }
}

/// Refuses a `std::tuple` in an object. Without a dictionary, ROOT reads
/// one only as its C++ library lays it out: no description is read by every
/// ROOT (`website/docs/reference/compatibility.md`).
fn tuple_refused(class: &str) -> Error {
    Error::unsupported(format!(
        "a {class} in an object is not written: {}; write it split into the branches of a \
         tree, or to an RNTuple, or copy the key it was read from with `copy_from`",
        crate::class::TUPLES
    ))
}

/// Starts a collection of pairs written member by member.
fn begin_pairs(w: &mut WBuffer, checksum: u32) -> usize {
    let start = begin_object(w, STL_VERSION | MEMBER_WISE);
    w.write_i16(0);
    w.write_u32(checksum);
    start
}

/// The two values of a pair: an object of two members, as a pair and an
/// entry of a map are read.
fn two(pair: &Value) -> Result<[&Value; 2]> {
    match pair.as_object().map(DynObject::own_members) {
        Some([(_, first), (_, second)]) => Ok([first, second]),
        _ => Err(Error::invalid_input(
            "a map entry is not a pair of a key and a value",
        )),
    }
}

fn array_len(v: Option<&Value>) -> Result<usize> {
    match v {
        None | Some(Value::Null) => Ok(0),
        Some(Value::Array(a)) => Ok(a.len()),
        Some(v) => Err(Error::invalid_input(format!(
            "expected an array, found {}",
            v.type_name()
        ))),
    }
}

fn int<T: TryFrom<i64>>(v: &Value) -> Result<T> {
    v.as_i64()
        .and_then(|i| T::try_from(i).ok())
        .ok_or_else(|| Error::invalid_input(format!("{v} does not fit the member's integer type")))
}

fn float(v: &Value) -> Result<f64> {
    v.as_f64()
        .ok_or_else(|| Error::invalid_input(format!("expected a number, found {}", v.type_name())))
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "Float_t members store floats"
)]
fn narrow(x: f64) -> f32 {
    x as f32
}

fn write_scalar(w: &mut WBuffer, s: Scalar, v: Option<&Value>) -> Result<()> {
    let zero = Value::I32(0);
    let v = match v {
        None | Some(Value::Null) => &zero,
        Some(v) => v,
    };
    match s {
        Scalar::Bool => w.write_u8(u8::from(TryInto::<bool>::try_into(v).map_err(|_| {
            Error::invalid_input(format!("expected a bool, found {}", v.type_name()))
        })?)),
        Scalar::I8 => w.write_i8(int(v)?),
        Scalar::U8 => w.write_u8(int(v)?),
        Scalar::I16 => w.write_i16(int(v)?),
        Scalar::U16 => w.write_u16(int(v)?),
        Scalar::I32 => w.write_i32(int(v)?),
        Scalar::U32 => w.write_u32(int(v)?),
        Scalar::I64 => w.write_i64(int(v)?),
        Scalar::U64 => match v {
            Value::U64(u) => w.write_u64(*u),
            v => w.write_u64(int(v)?),
        },
        Scalar::F32 => w.write_f32(narrow(float(v)?)),
        Scalar::F64 => w.write_f64(float(v)?),
        Scalar::Float16(p) | Scalar::Double32(p) => write_packed(w, p, float(v)?),
    }
    Ok(())
}

/// `WriteWithFactor` / `WriteWithNbits` / plain float.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "ROOT's packing truncates to UInt_t by design"
)]
pub(super) fn write_packed(w: &mut WBuffer, packing: Packing, value: f64) {
    match packing {
        Packing::None => w.write_f32(narrow(value)),
        Packing::Range { min, max, factor } => {
            let clamped = value.clamp(min, max);
            w.write_u32((0.5 + factor * (clamped - min)) as u32);
        }
        Packing::Bits(nbits) => {
            let single = narrow(value);
            let bits = single.to_bits();
            let exp = ((bits << 1) >> 24) & 0xff;
            let mut man = ((1 << (nbits + 1)) - 1) & (bits >> (23 - nbits - 1));
            man += 1;
            man >>= 1;
            if man & (1 << nbits) != 0 {
                man = (1 << nbits) - 1;
            }
            if single < 0.0 {
                man |= 1 << (nbits + 1);
            }
            w.write_u8(exp as u8);
            w.write_u16(man as u16);
        }
    }
}

/// Writes an array member: `expected` values for fixed arrays (zeros when
/// absent), all of them otherwise.
fn write_array(
    w: &mut WBuffer,
    s: Scalar,
    v: Option<&Value>,
    expected: Option<usize>,
) -> Result<()> {
    let array = match v {
        None | Some(Value::Null) => None,
        Some(Value::Array(a)) => Some(a),
        Some(v) => {
            return Err(Error::invalid_input(format!(
                "expected an array, found {}",
                v.type_name()
            )));
        }
    };
    let Some(a) = array else {
        for _ in 0..expected.unwrap_or(0) {
            write_scalar(w, s, None)?;
        }
        return Ok(());
    };
    if let Some(e) = expected.filter(|&e| e != a.len()) {
        return Err(Error::invalid_input(format!(
            "expected {e} values, found {}",
            a.len()
        )));
    }
    // Same type: write directly; otherwise convert value by value.
    match (s, a) {
        (Scalar::F64, Scalars::F64(v)) => v.iter().for_each(|&x| w.write_f64(x)),
        (Scalar::F32, Scalars::F32(v)) => v.iter().for_each(|&x| w.write_f32(x)),
        (Scalar::I32, Scalars::I32(v)) => v.iter().for_each(|&x| w.write_i32(x)),
        _ => {
            for_each_array!(a, values => {
                for x in values {
                    write_scalar(w, s, Some(&Value::from(*x)))?;
                }
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `std::string` streamed as an STL member (code 500) has a byte
    /// count and a version around it; one of a pair (365), not.
    #[test]
    fn strings_have_a_header_as_stl_members() {
        use crate::streamer::{StreamerInfo, StreamerSet};
        let size = |el: StreamerElement| {
            let info = StreamerInfo::new_class(9, "S", 1, vec![el], |_, _| None);
            let set = StreamerSet::new(vec![info]);
            let obj = DynObject::new("S").with("s", Value::String("ab".to_owned()));
            let mut w = WBuffer::with_origin(100);
            Encoder::new(&set).top(&mut w, &obj).expect("write");
            w.into_inner().len()
        };
        let stl = size(StreamerElement::new_std_string("s"));
        let plain = size(StreamerElement::new_pair_string("s"));
        assert_eq!(stl, plain + 6);
    }

    /// A pair member is written by its members' names, in either order:
    /// those in place, not copies; one of other members is refused.
    #[test]
    fn pairs_are_written_by_name() {
        use crate::core::buffer::RBuffer;
        use crate::core::error::ErrorKind;
        use crate::streamer::frame::OnMismatch;
        use crate::streamer::{Decoder, StreamerInfo, StreamerSet};
        let pair = StreamerInfo::new_class(
            9,
            "pair<int,double>",
            0,
            vec![
                StreamerElement::new_scalar("first", Scalar::I32),
                StreamerElement::new_scalar("second", Scalar::F64),
            ],
            |_, _| None,
        );
        let holder = StreamerInfo::new_class(
            9,
            "Holder",
            1,
            vec![StreamerElement::new_object(
                "p",
                "pair<int,double>",
                16,
                false,
            )],
            |_, _| None,
        );
        let set = StreamerSet::new(vec![pair, holder]);
        let write = |p: DynObject| {
            let mut w = WBuffer::with_origin(100);
            Encoder::new(&set)
                .top(&mut w, &DynObject::new("Holder").with("p", p))
                .map(|()| w.into_inner())
        };
        let reversed = DynObject::new("").with("second", 2.5).with("first", 1_i32);
        let bytes = write(reversed).expect("written");
        let mut d = Decoder::new(&set, crate::streamer::builtin(), OnMismatch::Fail);
        let back = d
            .object(&mut RBuffer::new(&bytes, 100), "Holder")
            .expect("read");
        let p = back.get("p").and_then(Value::as_object).expect("a pair");
        assert_eq!(p.get("first").and_then(Value::as_i64), Some(1));
        assert_eq!(p.get("second").and_then(Value::as_f64), Some(2.5));
        let other = DynObject::new("").with("a", 1_i32).with("b", 2.5);
        let e = write(other).expect_err("no first, no second");
        assert_eq!(e.kind(), ErrorKind::InvalidInput, "{e}");
    }

    /// The set of a class `Holder` with a collection `f` of type `t`.
    fn holder_of(t: &str) -> StreamerSet {
        let member = StreamerElement::new_stl("f", t, 24, (1, 61));
        let hit = StreamerElement::new_scalar("fId", Scalar::I32);
        StreamerSet::new(vec![
            StreamerInfo::new_class(9, "Holder", 1, vec![member], |_, _| None),
            StreamerInfo::new_class(9, "Box<int>::Hit", 1, vec![hit], |_, _| None),
        ])
    }

    /// A `Holder` of `set` whose `f` is `value`, written.
    fn write_holder(set: &StreamerSet, value: Value) -> Result<Vec<u8>> {
        let mut w = WBuffer::with_origin(100);
        Encoder::new(set)
            .deep(Deep::write(true))
            .top(&mut w, &DynObject::new("Holder").with("f", value))
            .map(|()| w.into_inner())
    }

    /// A list in a list, and so on, `levels` deep; the last one is empty.
    fn lists(levels: usize) -> Value {
        (1..levels).fold(Value::List(Vec::new()), |v, _| Value::List(vec![v]))
    }

    /// Collections nest as deep when written as when read: deeper ones are
    /// refused, and do not overflow the stack.
    #[test]
    fn collections_nested_too_deep_are_not_written() {
        use crate::core::error::ErrorKind;
        // In an object, which is one level.
        let most = usize::try_from(MAX_DEPTH).expect("small") - 1;
        let write = |levels: usize| {
            let t = format!("{}int{}", "vector<".repeat(levels), ">".repeat(levels));
            write_holder(&holder_of(&t), lists(levels))
        };
        assert!(write(most).is_ok());
        for levels in [most + 1, 20_000] {
            let e = write(levels).expect_err("too deep");
            assert_eq!(e.kind(), ErrorKind::LimitExceeded);
            assert!(e.to_string().contains("collections nested more than"));
        }
    }

    /// Collections side by side are no deeper for being many.
    #[test]
    fn many_collections_are_not_nested() {
        let many = Value::List(vec![Value::List(Vec::new()); 1000]);
        let bytes = write_holder(&holder_of("vector<vector<int> >"), many).expect("written");
        assert_eq!(bytes.len(), 6 + 6 + 4 + 4 * 1000);
    }

    /// A pair in a pair of a collection is an object, as the decoder reads
    /// it; a tuple is refused as one.
    #[test]
    fn pairs_and_tuples_in_collections_are_objects() {
        use crate::core::buffer::RBuffer;
        use crate::streamer::Decoder;
        use crate::streamer::frame::OnMismatch;
        let pair = |class: &str, second: StreamerElement| {
            let first = StreamerElement::new_scalar("first", Scalar::I32);
            StreamerInfo::new_class(9, class, 0, vec![first, second], |_, _| None)
        };
        let inner = "pair<int,short>";
        let outer = "pair<int,pair<int,short> >";
        let member =
            StreamerElement::new_stl("f", "vector<pair<int,pair<int,short> > >", 24, (1, 61));
        let set = StreamerSet::new(vec![
            StreamerInfo::new_class(9, "Holder", 1, vec![member], |_, _| None),
            pair(inner, StreamerElement::new_scalar("second", Scalar::I16)),
            pair(
                outer,
                StreamerElement::new_object("second", inner, 8, false),
            ),
        ]);
        let of = |first: i32, second: Value| {
            let pair = DynObject::new("")
                .with("first", first)
                .with("second", second);
            Value::Object(Box::new(pair))
        };
        let value = Value::List(vec![
            of(1, of(2, Value::I16(3))),
            of(4, of(5, Value::I16(6))),
        ]);
        let bytes = write_holder(&set, value).expect("written");
        let mut d = Decoder::new(&set, crate::streamer::builtin(), OnMismatch::Fail);
        let read = d.object(&mut RBuffer::new(&bytes, 100), "Holder");
        let read = read.expect("read").get("f").expect("f").clone();
        let last = read
            .as_list()
            .and_then(<[Value]>::last)
            .and_then(Value::as_object);
        let last = last.expect("a pair");
        assert_eq!(last.get("first"), Some(&Value::I32(4)));
        let second = last.get("second").and_then(Value::as_object);
        assert_eq!(second.expect("a pair").get("second"), Some(&Value::I16(6)));

        let tuple = Value::List(vec![of(1, Value::I32(2))]);
        let e = write_holder(&holder_of("vector<tuple<int,int> >"), tuple).expect_err("a tuple");
        assert!(
            e.to_string()
                .contains("a tuple<int,int> in an object is not written"),
            "{e}"
        );
    }

    /// Collections as deep as may be are written from a small stack, on
    /// threads of rhizoid's own if the caller asked; else they stop with an
    /// error that says how to ask.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn collections_nested_deep_do_not_overflow_the_stack() {
        use crate::core::error::ErrorKind;
        let most = usize::try_from(MAX_DEPTH).expect("small") - 1;
        let write = move |deep: bool| {
            let t = format!("{}int{}", "vector<".repeat(most), ">".repeat(most));
            let mut w = WBuffer::with_origin(100);
            Encoder::new(&holder_of(&t))
                .deep(Deep::write(deep))
                .top(&mut w, &DynObject::new("Holder").with("f", lists(most)))
                .map(|()| w.len())
        };
        let written = crate::streamer::on_small_stack(move || write(true)).expect("on threads");
        // An object's header, then a collection's, then a count for each.
        assert_eq!(written, 6 + 6 + 4 * most);
        // Enough stack for all of it, were it not stopped.
        let run = std::thread::Builder::new().stack_size(16 << 20);
        let run = run.spawn(move || write(false)).expect("spawn");
        match run.join().expect("no panic") {
            Ok(n) => assert_eq!(n, written),
            Err(e) => {
                assert_eq!(e.kind(), ErrorKind::LimitExceeded);
                let said = "set `WriteOptions::deep_threads(true)`";
                assert!(e.to_string().contains(said), "{e}");
            }
        }
    }

    /// Pointers to collections that a collection holds are behind class
    /// tags, or null, as ROOT 6.42 writes them with a dictionary. (In pairs
    /// written member by member, they are the collections alone: see
    /// `tests/loops.rs`.)
    #[test]
    fn pointers_to_collections_are_written_as_root_does() {
        use crate::core::buffer::RBuffer;
        use crate::streamer::Decoder;
        use crate::streamer::frame::OnMismatch;
        let ints = |v: &[i32]| Value::Array(Scalars::I32(v.to_vec()));
        let pair = |k: i32, v| {
            let pair = DynObject::new("pair").with("first", k).with("second", v);
            Value::Object(Box::new(pair))
        };
        // A class tag, with its count; then the same class again, by where
        // its first tag is (this object starts at 100 in its key).
        let tag = b"\x40\0\0\x1c\xff\xff\xff\xffvector<int>\0";
        let first = b"\0\0\0\x02\0\0\0\x01\0\0\0\x02";
        let lists: &[&[u8]] = &[
            b"\x40\0\0\x40\0\x01\x40\0\0\x3a\0\x0a\0\0\0\x03",
            tag,
            first,
            b"\x40\0\0\x0c\x80\0\0\x7a\0\0\0\x01\0\0\0\x03",
            b"\0\0\0\0",
        ];
        let maps: &[&[u8]] = &[
            b"\x40\0\0\x3c\0\x01\x40\0\0\x36\0\x0a\0\0\0\x01\0\0\0\x02\0\0\0\x05",
            tag,
            first,
            b"\0\0\0\x06\0\0\0\0",
        ];
        let pairs = |a, b| Value::List(vec![pair(5, a), pair(6, b)]);
        for (t, value, root) in [
            (
                "vector<vector<int>*>",
                Value::List(vec![ints(&[1, 2]), ints(&[3]), Value::Null]),
                lists,
            ),
            (
                "vector<map<int,vector<int>*> >",
                Value::List(vec![pairs(ints(&[1, 2]), Value::Null)]),
                maps,
            ),
        ] {
            let set = holder_of(t);
            let root = root.concat();
            assert_eq!(write_holder(&set, value).expect(t), root, "{t}");
            let mut d = Decoder::new(&set, crate::streamer::builtin(), OnMismatch::Fail);
            let read = d.object(&mut RBuffer::new(&root, 100), "Holder").expect(t);
            let read = read.get("f").expect("f").clone();
            assert_eq!(write_holder(&set, read).expect(t), root, "{t}");
        }
        // One that could not be read is written back as it was.
        let kept = Value::Opaque {
            class: "vector<int>".to_owned(),
            bytes: first.to_vec().into(),
        };
        let written = write_holder(&holder_of("vector<vector<int>*>"), Value::List(vec![kept]));
        let root = [&[0, 0, 0, 1], tag.as_slice(), first].concat();
        assert!(written.expect("written").ends_with(&root));
        let e = write_holder(
            &holder_of("vector<vector<int>*>"),
            Value::List(vec![Value::I32(1)]),
        );
        let e = e.expect_err("no collection").to_string();
        assert!(e.contains("expected a collection"), "{e}");
    }

    /// What a collection holds is written as the decoder reads it: a class
    /// in one of a template, and pairs.
    #[test]
    fn items_are_written_as_they_are_read() {
        use crate::core::buffer::RBuffer;
        use crate::streamer::Decoder;
        use crate::streamer::frame::OnMismatch;
        let hit = || Value::Object(Box::new(DynObject::new("Box<int>::Hit").with("fId", 7_i32)));
        let ints = || Value::Array(Scalars::I32(vec![1, 2]));
        let pair = |k, v| {
            let pair = DynObject::new("pair").with("first", k).with("second", v);
            Value::List(vec![Value::Object(Box::new(pair))])
        };
        for (t, value) in [
            ("vector<Box<int>::Hit>", Value::List(vec![hit()])),
            ("map<int,vector<int> >", pair(Value::I32(3), ints())),
            (
                "vector<pair<string,int> >",
                pair(Value::String("a".to_owned()), Value::I32(4)),
            ),
        ] {
            let set = holder_of(t);
            let bytes = write_holder(&set, value.clone()).expect(t);
            let mut d = Decoder::new(&set, crate::streamer::builtin(), OnMismatch::Fail);
            let read = d.object(&mut RBuffer::new(&bytes, 100), "Holder");
            let read = read.expect(t);
            let again = write_holder(&set, read.get("f").expect("f").clone()).expect(t);
            assert_eq!(bytes, again, "{t}");
            let items = |v: &Value| v.as_list().map(<[Value]>::len);
            assert_eq!(read.get("f").and_then(items), items(&value), "{t}");
        }
    }

    /// The type of a collection is parsed once for each object written, not
    /// once for each level nested in it: 50 of these objects took 288 ms in
    /// a release build, and 6 ms to read (Apple M4 Pro, 2026-12-14).
    #[test]
    fn nested_types_are_parsed_once_to_write() {
        let t = format!(
            "{}X{}{}",
            "vector<".repeat(60),
            "x".repeat(60_000),
            ">".repeat(60)
        );
        let set = holder_of(&t);
        let start = std::time::Instant::now();
        for _ in 0..500 {
            assert!(write_holder(&set, lists(60)).is_ok());
        }
        let took = start.elapsed();
        assert!(took < std::time::Duration::from_secs(10), "{took:?}");
    }

    /// An array member takes as many items as it has, or none (written
    /// empty): another number is refused.
    #[test]
    fn arrays_take_their_length_of_items() {
        use crate::core::error::ErrorKind;
        use crate::streamer::{StreamerInfo, StreamerSet};
        let names = StreamerElement::new_tstring_array("fNames", 3);
        assert!(
            matches!(names.kind(), ElementKind::Array { len: 3, .. }),
            "{:?}",
            names.kind()
        );
        let info = StreamerInfo::new_class(9, "Named3", 1, vec![names], |_, _| None);
        let set = StreamerSet::new(vec![info]);
        let write = |n: usize| {
            let items = (0..n).map(|i| Value::String(format!("n{i}"))).collect();
            let obj = DynObject::new("Named3").with("fNames", Value::List(items));
            let mut w = WBuffer::with_origin(100);
            Encoder::new(&set)
                .top(&mut w, &obj)
                .map(|()| w.into_inner())
        };
        assert!(write(3).expect("three").ends_with(b"\x02n0\x02n1\x02n2"));
        assert!(write(0).expect("none").ends_with(&[0; 3]));
        assert_eq!(write(2).expect_err("short").kind(), ErrorKind::InvalidInput);
        assert_eq!(write(4).expect_err("long").kind(), ErrorKind::InvalidInput);
    }

    fn packed(nbits: u32, value: f32) -> Vec<u8> {
        let mut w = WBuffer::new();
        write_packed(&mut w, Packing::Bits(nbits), f64::from(value));
        w.into_inner()
    }

    /// `Float16_t` with a bit count, as `TBufferFile::WriteFloat16` packs
    /// it: the exponent byte, then the mantissa's top bits rounded, and the
    /// sign above them.
    #[test]
    fn float16_packs_as_root_does() {
        assert_eq!(packed(12, 0.0), [0, 0, 0], "zero has no sign");
        assert_eq!(packed(12, 1.0), [0x7F, 0, 0]);
        assert_eq!(packed(12, 1.5), [0x7F, 0x08, 0x00]);
        assert_eq!(packed(12, -1.5), [0x7F, 0x28, 0x00], "sign bit 13");
        // 1 + 2^-13: the first dropped bit rounds the mantissa up.
        assert_eq!(packed(12, 1.0 + 2f32.powi(-13)), [0x7F, 0x00, 0x01]);
        // A mantissa rounding up past its bits saturates.
        assert_eq!(packed(12, 2.0 - 2f32.powi(-20)), [0x7F, 0x0F, 0xFF]);
    }

    /// ROOT's objects, read and written again, are ROOT's bytes: class
    /// tags, references to what the key holds already (a tree's leaves,
    /// a split collection's counter), `std::string` members, `TObject`.
    #[test]
    fn objects_read_are_written_as_root_wrote_them() {
        use crate::core::buffer::RBuffer;
        use crate::core::key::KeyHeader;
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
        let (mut checked, mut differ) = (0, Vec::new());
        for name in [
            "root_hists.root",
            "root_user.root",
            "root_tree.root",
            "root_user_tree.root",
        ] {
            let bytes = std::fs::read(dir.join(name)).expect("read");
            let file = crate::File::open(dir.join(name)).expect("open");
            for key in file.keys().filter(|k| !k.is_directory()) {
                let at = usize::try_from(key.offset().get()).expect("small");
                let header = KeyHeader::decode(&mut RBuffer::new(&bytes[at..], 0).at(key.offset()))
                    .expect("key");
                let path = format!("{};{}", key.name(), key.cycle());
                let raw = file.root().read_raw(&path).expect("raw");
                let obj = file.get_dyn(&path).expect("object");
                let mut w = WBuffer::with_origin(u32::from(header.key_len));
                Encoder::new(crate::streamer::builtin())
                    .top(&mut w, &obj)
                    .expect("encode");
                let ours = w.into_inner();
                checked += 1;
                // But for a `bool` ROOT stored as some byte other than 0 or 1
                // (uninitialized: `TF1::fNormalized` here), read as true.
                let same = ours.len() == raw.len()
                    && ours
                        .iter()
                        .zip(&raw)
                        .all(|(&a, &b)| a == b || (a == 1 && b > 1));
                if !same {
                    let at = ours.iter().zip(&raw).position(|(a, b)| a != b);
                    let around = |v: &[u8]| {
                        let i = at.unwrap_or(0);
                        format!(
                            "{:?}",
                            String::from_utf8_lossy(
                                &v[i.saturating_sub(120)..(i + 24).min(v.len())]
                            )
                        )
                    };
                    differ.push(format!(
                        "{name} {path} ({}): {} bytes, ROOT's {}, first difference at {at:?}: ours {} ROOT's {}",
                        key.class_name(),
                        ours.len(),
                        raw.len(),
                        around(&ours),
                        around(&raw)
                    ));
                }
            }
        }
        assert!(checked > 10, "{checked} objects");
        assert!(differ.is_empty(), "{}", differ.join("\n"));
    }

    /// Objects of each of two layouts of a class are written with their
    /// own description, which is used, and say its checksum at version 1
    /// or less; at a higher version, their version alone, and are said not
    /// to.
    #[test]
    fn objects_are_written_with_their_layout() {
        use crate::streamer::{StreamerInfo, StreamerSet};
        let track = |version, members: &[(&str, Scalar)]| {
            let members = members
                .iter()
                .map(|&(name, s)| StreamerElement::new_scalar(name, s))
                .collect();
            StreamerInfo::new_class(9, "Track", version, members, |_, _| None)
        };
        for version in [1, 2] {
            let one = track(version, &[("fId", Scalar::I32), ("fPt", Scalar::F32)]);
            let two = track(version, &[("fPt", Scalar::F64), ("fId", Scalar::I32)]);
            let (a, b) = (one.checksum(), two.checksum());
            let set = StreamerSet::new(vec![one, two]);
            let mut e = Encoder::new(&set);
            let mut of = |sum: u32, obj: DynObject| {
                let mut obj = obj;
                obj.set_layout_checksum(sum);
                let mut w = WBuffer::with_origin(100);
                e.object(&mut w, &obj, &[]).expect("written");
                w.into_inner()
            };
            let first = of(
                a,
                DynObject::new("Track")
                    .with("fId", 1_i32)
                    .with("fPt", 2.5_f32),
            );
            let second = of(
                b,
                DynObject::new("Track").with("fPt", 2.5).with("fId", 1_i32),
            );
            // A byte count, then the version, or 0 and the checksum.
            let head = |bytes: &[u8]| bytes.get(4..6).map(<[u8]>::to_vec);
            let used = e.into_used();
            let sums: Vec<u32> = used.infos.iter().map(|i| i.checksum()).collect();
            assert_eq!(sums, [a, b], "version {version}");
            if version == 1 {
                assert_eq!(first.get(6..10), Some(&a.to_be_bytes()[..]));
                assert_eq!(second.get(6..10), Some(&b.to_be_bytes()[..]));
                assert_eq!(head(&first), Some(vec![0, 0]));
                assert_eq!(used.unsaid.len(), 0);
            } else {
                assert_eq!(head(&first), Some(vec![0, 2]));
                assert_eq!(head(&second), Some(vec![0, 2]));
                assert_eq!(used.unsaid.len(), 2);
            }
            assert_eq!(first.len(), 6 + 4 + 4 + if version == 1 { 4 } else { 0 });
        }
    }

    /// Objects of one class written one after another are written with one
    /// description, used once.
    #[test]
    fn a_description_is_used_once_for_many_objects() {
        use crate::streamer::{StreamerInfo, StreamerSet};
        let track = StreamerInfo::new_class(
            9,
            "Track",
            2,
            vec![StreamerElement::new_scalar("fId", Scalar::I32)],
            |_, _| None,
        );
        let set = StreamerSet::new(vec![track]);
        let mut e = Encoder::new(&set);
        for id in [1_i32, 2] {
            let mut w = WBuffer::with_origin(100);
            e.object(&mut w, &DynObject::new("Track").with("fId", id), &[])
                .expect("written");
        }
        let used = e.into_used();
        assert_eq!(used.infos.len(), 1);
    }

    /// The classes written are listed once each, in first-use order; and
    /// an object built in code is written with the newest description of
    /// its class, even when one is at version 0.
    #[test]
    fn classes_are_listed_once_and_written_with_the_newest_version() {
        use crate::streamer::{StreamerInfo, StreamerSet};
        let class = |name: &str, version: i32| {
            StreamerInfo::new_class(
                9,
                name,
                version,
                vec![StreamerElement::new_scalar("fId", Scalar::I32)],
                |_, _| None,
            )
        };
        let set = StreamerSet::new(vec![class("Track", 0), class("Track", 2), class("Hit", 1)]);
        let mut e = Encoder::new(&set);
        for (name, id) in [("Track", 1_i32), ("Track", 2), ("Hit", 3), ("Track", 4)] {
            let mut w = WBuffer::with_origin(100);
            e.object(&mut w, &DynObject::new(name).with("fId", id), &[])
                .expect("written");
        }
        let used = e.into_used();
        assert_eq!(used.classes, ["Track", "Hit"]);
        let versions: Vec<(&str, i32)> = used
            .infos
            .iter()
            .map(|i| (i.class_name(), i.class_version()))
            .collect();
        assert_eq!(versions, [("Track", 2), ("Hit", 1)]);
    }

    /// A reference to the key's object is to 1 wherever the buffer is: it
    /// is not a place in the buffer, to be moved with it.
    #[test]
    fn references_to_the_key_s_object_are_not_places() {
        use super::super::refs::ObjectRef;
        use crate::streamer::{StreamerInfo, StreamerSet};
        let node = StreamerInfo::new_class(
            9,
            "Node",
            2,
            vec![StreamerElement::new_pointer("fSelf", "Node", false)],
            |_, _| None,
        );
        let set = StreamerSet::new(vec![node]);
        let obj = DynObject::new("Node")
            .with_id(7)
            .with("fSelf", Value::Ref(ObjectRef::new(7, "Node")));
        let mut w = WBuffer::with_origin(100);
        Encoder::new(&set).top(&mut w, &obj).expect("written");
        assert_eq!(w.map_refs(), []);
        let bytes = w.into_inner();
        // A byte count and the version, then the reference.
        assert_eq!(bytes.get(6..10), Some(&1_u32.to_be_bytes()[..]));
        assert_eq!(bytes.len(), 10);
    }
}
