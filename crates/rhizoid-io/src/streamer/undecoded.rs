//! What is not decoded: its bytes, and what they name by its place in the
//! key they were read from.
//!
//! ROOT writes the name of a class once in a key. After that, an object says
//! its class by where the name is, and a pointer to an object written before
//! says where that is. Such a number is wrong once the bytes, or what they
//! name, are elsewhere. A class's can be told from data and written anew. An
//! object's cannot: it is an integer among others.

use core::fmt;
use core::ops::Deref;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use super::frame::{
    BYTE_COUNT_MASK, CLASS_MASK, ClassTags, MAP_OFFSET, MAX_CLASS_NAME, NEW_CLASS_TAG, map_position,
};
use super::value::DynObject;
use crate::core::buffer::WBuffer;
use crate::core::error::{Error, Result};

/// The bytes of a [`Value::Opaque`](crate::Value::Opaque), read as a
/// `[u8]`.
///
/// Those of an object that was read know what they name by its place in the
/// key it was read from: a class named before, or an object. They keep it
/// when the value is cloned or put into another object, and are written so
/// that they name the same, or refused with `Unsupported`.
///
/// Bytes copied out of it do not know it. Made again from them
/// (`Undecoded::from(bytes.to_vec())`), a value is written as it is, and is
/// refused if it says a class by its place.
///
/// Two are equal when their bytes are.
#[derive(Clone, Default)]
pub struct Undecoded {
    bytes: Box<[u8]>,
    /// What they name; `None` of bytes that name nothing by its place.
    names: Option<Box<Names>>,
}

/// What some bytes name by its place.
#[derive(Clone)]
pub(super) enum Names {
    /// Read from a key.
    Read(Read),
    /// Made of bytes that say a class by its place in a key not known.
    Unknown,
}

/// What bytes read from a key name in it, and where they were.
#[derive(Clone)]
pub(super) struct Read {
    /// The read they are from: another has other objects at the same places.
    pub(super) of: ReadToken,
    /// Where they were, as a number that names a place says it.
    pub(super) at: u32,
    /// Where the pointer to the object they are was, if it was behind one.
    pub(super) pointer: Option<u32>,
    /// The classes they name, and where in them.
    pub(super) classes: Vec<(usize, Arc<str>)>,
    /// Where they say again a class named before, and that class.
    pub(super) tags: Vec<(usize, To)>,
    /// The numbers in them that may name something, or be only numbers.
    pub(super) unsure: Vec<Unsure>,
}

impl Read {
    /// What it takes in memory, about: the names of classes are shared.
    pub(super) fn weight(&self) -> usize {
        size_of::<Self>()
            + self.classes.len() * size_of::<(usize, Arc<str>)>()
            + self.tags.len() * size_of::<(usize, To)>()
            + self.unsure.len() * size_of::<Unsure>()
    }
}

/// A class said again.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum To {
    /// Named in the same bytes, there.
    Inside(usize),
    /// Named before them.
    Before(Arc<str>),
}

/// A number that may name something by its place.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Unsure {
    /// The place, without the bit that says it is a class's.
    pub(super) number: u32,
    /// Whether it says a class, not an object.
    pub(super) is_class: bool,
    /// The class at that place, or the class of the object there.
    pub(super) class: Arc<str>,
}

/// One for each key read: tells what was read from one from the same places
/// of another.
#[derive(Clone, Debug, Default)]
pub(crate) struct ReadToken(Arc<()>);

impl ReadToken {
    /// What tells it from every other token there is.
    pub(super) fn address(&self) -> usize {
        Arc::as_ptr(&self.0).addr()
    }
}

/// An object that undecoded bytes of the same key name, or may: the read, and
/// its place in the key.
#[derive(Clone, Debug)]
pub(crate) struct Named {
    pub(super) of: ReadToken,
    pub(super) at: u32,
}

/// Whether what is not decoded, of `class`, may name others: not a tree's
/// baskets, whose numbers count from their own start, nor its index. These
/// hold no reference (`TRef`) either that is not looked for elsewhere.
pub(crate) fn holds_pointers(class: &str) -> bool {
    !matches!(class, "TTreeIndex" | "TBasket")
}

impl Undecoded {
    /// The object of a key, all of it: `bytes`, after the `key_len` bytes of
    /// its key.
    pub(crate) fn whole(bytes: Vec<u8>, key_len: u16, class: &str) -> Result<Self> {
        let key = KeyBytes {
            bytes: &bytes,
            origin: u32::from(key_len),
        };
        let read = Reads::default().read(key, 0..bytes.len(), class, None)?;
        Ok(Self::new(bytes, read))
    }

    pub(super) fn new(bytes: Vec<u8>, read: Option<Read>) -> Self {
        Self {
            bytes: bytes.into_boxed_slice(),
            names: read.map(|read| Box::new(Names::Read(read))),
        }
    }

    pub(super) fn names(&self) -> Option<&Names> {
        self.names.as_deref()
    }

    /// What it holds in memory, about: its bytes, and what they name.
    pub(super) fn weight(&self) -> usize {
        let names = match self.names() {
            None => 0,
            Some(Names::Unknown) => size_of::<Names>(),
            Some(Names::Read(read)) => read.weight(),
        };
        self.bytes.len().saturating_add(names)
    }
}

impl Deref for Undecoded {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.bytes
    }
}

impl PartialEq for Undecoded {
    fn eq(&self, other: &Self) -> bool {
        self.bytes == other.bytes
    }
}

impl fmt::Debug for Undecoded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.bytes.fmt(f)
    }
}

/// Bytes that are written as they are; refused when written if they say a
/// class by its place, as where that was is not known.
impl From<Vec<u8>> for Undecoded {
    fn from(bytes: Vec<u8>) -> Self {
        let says = (4..bytes.len()).any(|at| {
            word(&bytes, at).is_some_and(|w| w & CLASS_MASK != 0 && w != NEW_CLASS_TAG)
                && is_tag(&bytes, at)
        });
        Self {
            bytes: bytes.into_boxed_slice(),
            names: says.then(|| Box::new(Names::Unknown)),
        }
    }
}

/// The 32-bit number at `at`.
fn word(bytes: &[u8], at: usize) -> Option<u32> {
    let word = bytes.get(at..)?.first_chunk()?;
    Some(u32::from_be_bytes(*word))
}

/// Where the next of the 32-bit numbers in `bytes`, from `from` on, is that
/// may be a place from `first` up to `end`, of a class or an object, or the
/// start of a name. Of a table of numbers, hardly one is: this passes over
/// the others, a block at a time.
fn next_place(bytes: &[u8], mut from: usize, first: u32, end: u32) -> Option<usize> {
    const BLOCK: usize = 32;
    let may = |word: u32| {
        let number = word & !CLASS_MASK;
        let place = number.wrapping_sub(first) < end.saturating_sub(first);
        place || word == NEW_CLASS_TAG
    };
    while let Some(block) = bytes
        .get(from..)
        .and_then(<[u8]>::first_chunk::<{ BLOCK + 3 }>)
    {
        let mut any = false;
        for start in 0..4 {
            for word in block[start..start + BLOCK].as_chunks().0 {
                any |= may(u32::from_be_bytes(*word));
            }
        }
        if any {
            break;
        }
        from += BLOCK;
    }
    let mut rest = bytes.get(from..)?.windows(4);
    let next = rest.position(|w| w.first_chunk().is_some_and(|w| may(u32::from_be_bytes(*w))));
    Some(from + next?)
}

/// The byte count at `at`, if there is one, of at least a class tag and no
/// more than the bytes after it.
fn count_at(bytes: &[u8], at: usize) -> Option<u32> {
    let word = word(bytes, at)?;
    let count = word & !BYTE_COUNT_MASK;
    let left = bytes.len().checked_sub(at.checked_add(4)?)?;
    let fits = count >= 4 && usize::try_from(count).is_ok_and(|n| n <= left);
    (word & (BYTE_COUNT_MASK | CLASS_MASK) == BYTE_COUNT_MASK && fits).then_some(count)
}

/// The count before a class tag at `at`.
fn count_before(bytes: &[u8], at: usize) -> Option<u32> {
    count_at(bytes, at.checked_sub(4)?)
}

/// Whether what is at `at` is between the byte count of an object behind a
/// pointer and that of the object itself, which end at the same byte. With
/// the place of a class, data is not taken for it: three numbers in a row
/// would have to agree.
fn is_tag(bytes: &[u8], at: usize) -> bool {
    let own = |count: u32| count.checked_sub(8).map(|own| own | BYTE_COUNT_MASK);
    count_before(bytes, at)
        .and_then(own)
        .is_some_and(|own| word(bytes, at + 4) == Some(own))
}

/// Whether what is at `at` starts in the header of a `TObject`, the first base
/// of an object with a byte count and a version. Its numbers, and the last
/// zeros of it with the length and the first letter of a name after it, are
/// often the place of something.
///
/// The header has no id, and the bits of an object that ROOT or rhizoid wrote.
/// Of one with none, which a few zeros look like, the name must be there: a
/// pointer after such zeros is not passed over.
fn in_object_header(bytes: &[u8], at: usize) -> bool {
    /// A version, an id and bits.
    const LEN: usize = 10;
    /// Shorter, the bytes of a pointer and of what is after it may be one.
    const NAME: usize = 3;
    let header = |at: usize| {
        let own = bytes.get(at..)?;
        let count = usize::try_from(count_at(bytes, at.checked_sub(6)?)?).ok()?;
        // What is counted: the version before, the header, and more.
        let after = own.get(..count.checked_sub(2)?)?.get(LEN..)?;
        let named = after.split_first().is_some_and(|(&len, text)| {
            let text = text.get(..usize::from(len)).unwrap_or_default();
            text.len() >= NAME && !text.iter().any(u8::is_ascii_control)
        });
        match own {
            [0, 1, 0, 0, 0, 0, 2 | 3, 0, 0, 0, ..] => Some(true),
            [0, 1, 0, 0, 0, 0, 0, 0, 0, 0, ..] => Some(named),
            _ => None,
        }
    };
    (0..LEN).any(|before| at.checked_sub(before).and_then(header) == Some(true))
}

/// The object of a key, in which places count from `origin`, the length of
/// its key.
#[derive(Clone, Copy)]
pub(super) struct KeyBytes<'k> {
    pub(super) bytes: &'k [u8],
    pub(super) origin: u32,
}

impl KeyBytes<'_> {
    /// Where in the bytes the place `number` names is.
    fn index(self, number: u32) -> Option<usize> {
        let at = number.checked_sub(MAP_OFFSET)?.checked_sub(self.origin)?;
        usize::try_from(at).ok()
    }

    /// The number that names the place of what is at `at` in the bytes.
    fn number(self, at: usize) -> Result<u32> {
        u32::try_from(at)
            .ok()
            .and_then(|at| at.checked_add(self.origin)?.checked_add(MAP_OFFSET))
            .ok_or_else(|| Error::limit_exceeded("buffer position exceeds 32 bits"))
    }

    /// The class named at `at`: a name that is text and ends. No text has the
    /// byte of a tag in it: what is read for one name is not for another.
    fn class_at(self, at: usize) -> Option<Arc<str>> {
        if word(self.bytes, at)? != NEW_CLASS_TAG {
            return None;
        }
        let rest = self.bytes.get(at + 4..)?;
        let mut text = rest.iter().take(MAX_CLASS_NAME);
        let len = text
            .position(|&b| b.is_ascii_control() || b == 0xFF)
            .filter(|&n| n > 0)?;
        let (name, end) = rest.split_at_checked(len)?;
        let name = str::from_utf8(name).ok()?;
        (end.first() == Some(&0)).then(|| Arc::from(name))
    }
}

/// A class named in a key.
#[derive(Clone)]
struct ClassName {
    class: Arc<str>,
    /// Whether the byte count of an object is before it, as `TBuffer` writes
    /// an object behind a pointer.
    counted: bool,
}

/// What bytes were found to name: as in [`Read`].
#[derive(Default)]
struct Found {
    classes: Vec<(usize, Arc<str>)>,
    tags: Vec<(usize, To)>,
    unsure: Vec<Unsure>,
}

/// What the undecoded parts of a key were found to name.
#[derive(Default)]
pub(super) struct Reads {
    /// Made for the first part that names something.
    token: Option<ReadToken>,
    /// What is at a place that says a class is named there: each name is read
    /// once, however many say it.
    classes: HashMap<u32, Option<ClassName>>,
}

impl Reads {
    /// The token of this read, if a part names something.
    pub(super) fn token(&self) -> Option<&ReadToken> {
        self.token.as_ref()
    }

    /// Forgets all, for another read.
    pub(super) fn reset(&mut self) {
        self.token = None;
        // Emptying a map takes as long as it was large.
        if self.classes.capacity() > 100 {
            self.classes = HashMap::new();
        } else {
            self.classes.clear();
        }
    }

    fn class(&mut self, key: KeyBytes<'_>, number: u32) -> Option<ClassName> {
        let at = key.index(number)?;
        // Most numbers are no class: only names are kept.
        if word(key.bytes, at)? != NEW_CLASS_TAG {
            return None;
        }
        let read = || {
            let class = key.class_at(at)?;
            let counted = count_before(key.bytes, at).is_some();
            Some(ClassName { class, counted })
        };
        self.classes.entry(number).or_insert_with(read).clone()
    }

    /// The class of the object behind a pointer at `number`.
    fn object(&mut self, key: KeyBytes<'_>, number: u32) -> Option<Arc<str>> {
        let at = key.index(number)?;
        count_at(key.bytes, at)?;
        let class = match word(key.bytes, at + 4)? {
            NEW_CLASS_TAG => self.class(key, key.number(at + 4).ok()?)?,
            tag if tag & CLASS_MASK != 0 => {
                let named = tag & !CLASS_MASK;
                (named < number).then(|| self.class(key, named))??
            }
            _ => return None,
        };
        Some(class.class)
    }

    /// What the undecoded object of `class` in the bytes `part` of `key`
    /// names, `pointer` the place of the pointer it was behind, if it was;
    /// `None` if it names nothing and nothing can name it.
    ///
    /// Every number is looked at, wherever it starts: data before it may have
    /// any length.
    pub(super) fn read(
        &mut self,
        key: KeyBytes<'_>,
        part: core::ops::Range<usize>,
        class: &str,
        pointer: Option<u32>,
    ) -> Result<Option<Read>> {
        let start = part.start;
        let at = key.number(start)?;
        // Every place in them is one.
        key.number(part.end)?;
        let bytes = key.bytes.get(part).unwrap_or_default();
        let mut found = Found::default();
        if holds_pointers(class) {
            self.scan(key, start, at, bytes, &mut found);
        }
        let Found {
            classes,
            tags,
            unsure,
        } = found;
        if classes.is_empty() && tags.is_empty() && unsure.is_empty() && pointer.is_none() {
            return Ok(None);
        }
        Ok(Some(Read {
            of: self.token.get_or_insert_default().clone(),
            at,
            pointer,
            classes,
            tags,
            unsure,
        }))
    }

    /// Looks for what `bytes` name, which are at `start` in `key`, the place
    /// `origin`.
    fn scan(
        &mut self,
        key: KeyBytes<'_>,
        start: usize,
        origin: u32,
        bytes: &[u8],
        out: &mut Found,
    ) {
        // Where each of `unsure` is, and those there are.
        let mut places: Vec<usize> = Vec::new();
        let mut seen: HashSet<(bool, u32)> = HashSet::new();
        let mut next = 0;
        let first = key.origin.saturating_add(MAP_OFFSET);
        let end = origin.saturating_add(u32::try_from(bytes.len()).unwrap_or(u32::MAX));
        while let Some(at) = next_place(bytes, next, first, end) {
            let Some(word) = word(bytes, at) else { break };
            next = at + 1;
            let here = origin.saturating_add(u32::try_from(at).unwrap_or(u32::MAX));
            let mut unsure = |number, is_class, class, out: &mut Found| {
                if seen.insert((is_class, number)) {
                    places.push(at);
                    out.unsure.push(Unsure {
                        number,
                        is_class,
                        class,
                    });
                }
            };
            if word & CLASS_MASK == 0 {
                if word < here
                    && let Some(class) = self.object(key, word)
                    && !in_object_header(bytes, at)
                {
                    unsure(word, false, class, out);
                }
                continue;
            }
            if count_before(bytes, at).is_none() {
                continue;
            }
            if word == NEW_CLASS_TAG {
                let Some(name) = self.class(key, here) else {
                    continue;
                };
                // Up to the end of its name.
                next = at + 4 + name.class.len();
                out.classes.push((at, name.class));
            } else {
                let number = word & !CLASS_MASK;
                let Some(name) = (number < here).then(|| self.class(key, number)).flatten() else {
                    continue;
                };
                if !name.counted || !is_tag(bytes, at) {
                    unsure(number, true, name.class, out);
                    continue;
                }
                let inside = key.index(number).and_then(|to| to.checked_sub(start));
                let to = inside.map_or(To::Before(name.class), To::Inside);
                out.tags.push((at, to));
                // Past the count after it.
                next = at + 8;
            }
            // A number that starts before it and ends in it is no number.
            while places.last().is_some_and(|&place| place + 8 > at) {
                places.pop();
                if let Some(no) = out.unsure.pop() {
                    seen.remove(&(no.is_class, no.number));
                }
            }
        }
    }
}

/// Where what undecoded parts may name went, in a key being written.
#[derive(Default)]
pub(super) struct Written {
    /// The objects behind pointers, by the read they are from and the place
    /// they had: of one written twice, the first.
    objects: HashMap<(usize, u32), u32>,
    /// The undecoded parts, by the read they are from and where they were:
    /// where they ended, and where they are.
    parts: BTreeMap<(usize, u32), (u32, u32)>,
    /// The classes named in undecoded parts. The objects rhizoid encodes do
    /// not say their class by these: uproot, which passes over what it cannot
    /// read, would not find it.
    classes: HashMap<Arc<str>, u32>,
    /// Whether the key's object is a tree.
    in_tree: bool,
    /// The place the list of user info of that tree had, if something may
    /// name it.
    user_info: Option<(usize, u32)>,
    /// Whether where the key's object goes is not known yet.
    pub(super) unplaced: bool,
    /// Whether that is a tree of another file, written again by a merge or a
    /// copy: its caller has no value to change.
    pub(super) copied: bool,
}

impl Written {
    /// Notes the object of the key.
    ///
    /// The numbers in a tree's user info (tables of integers) may be the
    /// places of its branches, its leaves and that list, which are many: they
    /// are taken for numbers.
    pub(super) fn top(&mut self, object: &DynObject) {
        if object.class() == "TTree" || object.base("TTree").is_some() {
            let info = object.get("fUserInfo").and_then(|v| v.as_object());
            self.in_tree = true;
            self.user_info = info.and_then(DynObject::named).map(key_of);
        }
    }

    /// Notes that `object` is behind a pointer now at `at`.
    pub(super) fn object(&mut self, object: &DynObject, at: u32) {
        if let Some(named) = object.named() {
            self.objects.entry(key_of(named)).or_insert(at);
        }
    }

    /// Writes the undecoded `bytes` of an object of `class`, behind the
    /// pointer now at `pointer` if it is behind one, so that they name what
    /// they did.
    ///
    /// # Errors
    ///
    /// `Unsupported` where they would not, or may not.
    pub(super) fn write(
        &mut self,
        w: &mut WBuffer,
        tags: &ClassTags,
        (class, bytes): (&str, &Undecoded),
        pointer: Option<u32>,
    ) -> Result<()> {
        let start = w.len();
        let at = map_position(w.key_position()?)?;
        w.write_bytes(bytes);
        let read = match bytes.names() {
            None => return Ok(()),
            Some(Names::Unknown) if !holds_pointers(class) => return Ok(()),
            Some(Names::Unknown) => return Err(unknown(class)),
            Some(Names::Read(read)) => read,
        };
        // The end was in the key too.
        let end = map_position(w.key_position()?)?;
        let of = read.of.address();
        if let (Some(was), Some(now)) = (read.pointer, pointer) {
            self.objects.entry((of, was)).or_insert(now);
        }
        let was_end = read.at.saturating_add(end - at);
        self.parts.entry((of, read.at)).or_insert((was_end, at));
        for unsure in &read.unsure {
            let there = if unsure.is_class {
                !self.unplaced && names_class(w, unsure)
            } else {
                self.exempt(of, unsure)
                    || !self.unplaced && self.place(of, unsure.number) == Some(unsure.number)
            };
            if !there {
                return Err(moved(class, unsure, read, self.copied));
            }
        }
        for (offset, to) in &read.tags {
            let now = match to {
                To::Inside(offset) => u32::try_from(*offset).ok().and_then(|n| at.checked_add(n)),
                To::Before(name) => Some(
                    tags.get(name)
                        .or_else(|| self.classes.get(name).copied())
                        .ok_or_else(|| not_named(class, name))?,
                ),
            };
            let now = now.filter(|now| now & CLASS_MASK == 0).ok_or_else(|| {
                Error::limit_exceeded(format!(
                    "an object of class {class} that is not decoded says a class by its place, \
                     which is past 2 GiB in what is written"
                ))
            })?;
            w.patch_map_ref(start + offset, now | CLASS_MASK)?;
        }
        for (offset, name) in &read.classes {
            let now = u32::try_from(*offset).ok().and_then(|n| at.checked_add(n));
            if let Some(now) = now {
                self.classes.entry(Arc::clone(name)).or_insert(now);
            }
        }
        Ok(())
    }

    /// Whether the number of an object is taken for a number, whatever is at
    /// its place.
    fn exempt(&self, of: usize, unsure: &Unsure) -> bool {
        self.in_tree
            && (unsure.class.starts_with("TBranch")
                || unsure.class.starts_with("TLeaf")
                || self.user_info == Some((of, unsure.number)))
    }

    /// Where the object is that was at `number` in the read `of`.
    fn place(&self, of: usize, number: u32) -> Option<u32> {
        if let Some(&at) = self.objects.get(&(of, number)) {
            return Some(at);
        }
        // Inside an undecoded part.
        let (&(_, start), &(end, now)) = self.parts.range((of, 0)..=(of, number)).next_back()?;
        (number < end).then(|| now.checked_add(number - start))?
    }
}

/// Whether the class is named in `w` where the number says.
fn names_class(w: &WBuffer, unsure: &Unsure) -> bool {
    let key = KeyBytes {
        bytes: w.bytes(),
        origin: w.origin(),
    };
    let class = key.index(unsure.number).and_then(|at| key.class_at(at));
    class.is_some_and(|class| class == unsure.class)
}

fn key_of(named: &Named) -> (usize, u32) {
    (named.of.address(), named.at)
}

#[cold]
fn unknown(class: &str) -> Error {
    Error::unsupported(format!(
        "an object of class {class} that is not decoded, whose bytes say a class by its place in \
         the key they are from, which is not known: they were made into a value again \
         (`Undecoded::from`). Write the value as it was read, or a clone of it"
    ))
}

#[cold]
fn not_named(class: &str, name: &str) -> Error {
    Error::unsupported(format!(
        "an object of class {class} that is not decoded says the class {name} by where an object \
         before it named it, and nothing written before it names {name}: write it after an object \
         of that class"
    ))
}

#[cold]
fn moved(class: &str, unsure: &Unsure, read: &Read, copied: bool) -> Error {
    let Unsure {
        number,
        is_class,
        class: to,
    } = unsure;
    // Made again from their bytes, those that say a class are refused.
    let numbers = if *is_class || !read.tags.is_empty() {
        ""
    } else {
        ", or, if it is only a number, make the value again from its bytes \
         (`Undecoded::from(bytes.to_vec())`)"
    };
    let advice = if copied {
        "The tree is written again with all that it holds: take the object that is not decoded \
         out of its user info first, with ROOT"
            .to_owned()
    } else {
        format!("Copy the key as it is, with `copy_from`{numbers}")
    };
    if *is_class {
        return Error::unsupported(format!(
            "an object of class {class} that is not decoded holds the number {number}, which is \
             where the class {to} was named in the key it was read from, and is not in what is \
             written: ROOT may read another object or none. {advice}"
        ));
    }
    Error::unsupported(format!(
        "an object of class {class} that is not decoded holds the number {number}, which is where \
         an object of class {to} was in the key it was read from: a pointer to it, or only a \
         number, which its bytes do not say. That object is not known to be there in what is \
         written, and ROOT would read another or none. {advice}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::error::ErrorKind;
    use crate::streamer::frame::write_tagged;
    use crate::streamer::value::Value;

    /// The length of the key of these tests.
    const ORIGIN: u32 = 100;

    /// The number that names the place `at`.
    fn number(at: usize) -> u32 {
        u32::try_from(at).expect("small") + ORIGIN + MAP_OFFSET
    }

    fn counted(bytes: &[u8]) -> Vec<u8> {
        let count = u32::try_from(bytes.len()).expect("small") | BYTE_COUNT_MASK;
        [&count.to_be_bytes(), bytes].concat()
    }

    /// An object behind a pointer: its class, by its name or by `tag`.
    fn behind(tag: Result<&str, u32>, own: &[u8]) -> Vec<u8> {
        let tag = match tag {
            Ok(name) => [&NEW_CLASS_TAG.to_be_bytes(), name.as_bytes(), &[0]].concat(),
            Err(at) => (at | CLASS_MASK).to_be_bytes().to_vec(),
        };
        counted(&[tag, counted(own)].concat())
    }

    fn scanned(key: &[u8], part: core::ops::Range<usize>, class: &str) -> Option<Read> {
        let bytes = key;
        let key = KeyBytes {
            bytes,
            origin: ORIGIN,
        };
        Reads::default().read(key, part, class, None).expect("read")
    }

    /// A key with an object of class `A`, whose name is at 4, then `part`: what
    /// that names.
    fn after_a(part: &[u8]) -> Option<Read> {
        let first = behind(Ok("A"), &[0, 1, 7]);
        let key = [first.as_slice(), part].concat();
        scanned(&key, first.len()..key.len(), "B")
    }

    fn tag() -> Vec<u8> {
        behind(Err(number(4)), &[0, 1, 7])
    }

    /// The bytes in `key` written after `before` in a key that begins with
    /// `ORIGIN` bytes.
    fn written(
        read: Option<Read>,
        bytes: &[u8],
        before: &[u8],
        tags: &ClassTags,
    ) -> Result<Vec<u8>> {
        let mut w = WBuffer::with_origin(ORIGIN);
        w.write_bytes(before);
        let bytes = Undecoded::new(bytes.to_vec(), read);
        Written::default().write(&mut w, tags, ("B", &bytes), None)?;
        Ok(w.bytes()[before.len()..].to_vec())
    }

    /// A value is as large with what its bytes name as with bytes alone.
    #[test]
    fn values_are_no_larger() {
        assert_eq!(size_of::<Undecoded>(), size_of::<Vec<u8>>());
        assert_eq!(size_of::<Value>(), size_of::<(String, Vec<u8>)>());
    }

    /// A class said again by its place, between two counts that agree.
    #[test]
    fn classes_said_again_are_found() {
        let read = after_a(&tag()).expect("names");
        assert_eq!(read.tags, [(4, To::Before("A".into()))]);
        assert_eq!((read.unsure.len(), read.classes.len()), (0, 0));
        // At any byte.
        let read = after_a(&[&[9, 9, 9], tag().as_slice()].concat()).expect("names");
        assert_eq!(read.tags, [(7, To::Before("A".into()))]);
        // Named in the same bytes: they move together.
        let own = behind(Ok("Inside"), &[0, 1, 7]);
        let first = behind(Ok("A"), &[0, 1, 7]).len();
        let again = behind(Err(number(first + 4)), &[0, 1, 7]);
        let read = after_a(&[own.as_slice(), &again].concat()).expect("names");
        assert_eq!(read.classes, [(4, Arc::from("Inside"))]);
        assert_eq!(read.tags, [(own.len() + 4, To::Inside(4))]);
    }

    /// Each thing that must agree, in turn, does not: the bytes are data, or
    /// not known to be a class.
    #[test]
    fn data_is_not_taken_for_a_class() {
        let change = |at: usize, to: u32| {
            let mut bytes = tag();
            bytes[at..at + 4].copy_from_slice(&to.to_be_bytes());
            after_a(&bytes)
        };
        let len = u32::try_from(tag().len()).expect("small");
        let count = (len - 4) | BYTE_COUNT_MASK;
        assert_eq!(change(0, count).expect("as it was").tags.len(), 1);
        // No count before: past the end, without its bit, of a class or less.
        for no in [
            count + 1,
            count & !BYTE_COUNT_MASK,
            count | CLASS_MASK,
            3 | BYTE_COUNT_MASK,
        ] {
            assert!(change(0, no).is_none(), "{no:x}");
        }
        // The place of no name, of itself, of what is after it.
        for no in [
            number(3),
            number(5),
            number(0),
            1,
            0,
            ORIGIN,
            number(22),
            number(1000),
        ] {
            assert!(change(4, no | CLASS_MASK).is_none(), "{no}");
        }
        // Without its bit, it is no class: the place of a name is no object's.
        assert!(change(4, number(4)).is_none());
        // Another count in it, or none: maybe a class.
        for inner in [
            count - 7,
            count - 9,
            count,
            (count - 8) & !BYTE_COUNT_MASK,
            0,
        ] {
            let read = change(8, inner).expect("unsure");
            assert!(read.tags.is_empty(), "{inner:x}");
            let unsure = Unsure {
                number: number(4),
                is_class: true,
                class: "A".into(),
            };
            assert_eq!(read.unsure, [unsure], "{inner:x}");
        }
        // A name without a count before it.
        let name = [&[0; 4], &NEW_CLASS_TAG.to_be_bytes(), b"A\0".as_slice()].concat();
        let key = [name.as_slice(), &tag()].concat();
        let read = scanned(&key, name.len()..key.len(), "B").expect("unsure");
        assert!(read.tags.is_empty() && read.unsure[0].is_class);
        // No text, or too long, or without an end.
        for name in [
            b"\0".to_vec(),
            b"A\x01\0".to_vec(),
            b"A\xFF\0".to_vec(),
            b"A\xC3\0".to_vec(),
            [vec![b'A'; MAX_CLASS_NAME + 1], vec![0]].concat(),
        ] {
            let first = counted(&[&NEW_CLASS_TAG.to_be_bytes(), name.as_slice()].concat());
            let key = [first.as_slice(), &tag()].concat();
            assert!(
                scanned(&key, first.len()..key.len(), "B").is_none(),
                "{name:?}"
            );
        }
        let end = [counted(&[0xFF; 4]), b"A".to_vec()].concat();
        assert!(scanned(&end, 0..end.len(), "B").is_none());
    }

    /// A number is looked at wherever it starts, but for one that ends in a
    /// class or its counts.
    #[test]
    fn numbers_that_are_places_of_objects_are_unsure() {
        let object = |at: usize| Unsure {
            number: number(at),
            is_class: false,
            class: "A".into(),
        };
        let first = number(0).to_be_bytes();
        for before in [&[][..], &[9], &[9, 9], &[9, 9, 9]] {
            let read = after_a(&[before, &first, &first].concat()).expect("unsure");
            // Once.
            assert_eq!(read.unsure, [object(0)]);
        }
        // An object said by its class's place is one too.
        let one = behind(Ok("A"), &[0, 1, 7]);
        let key = [one.as_slice(), &tag(), &number(one.len()).to_be_bytes()].concat();
        let read = scanned(&key, one.len() + tag().len()..key.len(), "B").expect("unsure");
        assert_eq!(read.unsure, [object(one.len())]);
        // The end of the number is the start of the count: one of the two.
        let mut bytes = tag();
        bytes.splice(0..0, number(0).to_be_bytes()[1..].to_vec());
        bytes.splice(0..0, [0]);
        let read = after_a(&bytes).expect("names");
        assert_eq!((read.unsure.len(), read.tags.len()), (1, 1));
        // The count starts in the number: none, but for one far before it, and
        // the same after it.
        let far = behind(Ok("A"), &[7; 218 - 14]);
        let at = far.len();
        let number_to = number(at).to_be_bytes();
        assert_eq!(number_to, [0, 0, 1, 0x40]);
        let bytes = [&number_to[..3], tag().as_slice()].concat();
        for (more, unsure) in [(&[][..], 0), (&number_to, 1)] {
            let part = [bytes.as_slice(), more].concat();
            let key = [far.as_slice(), &one, &part].concat();
            let read = scanned(&key, at + one.len()..key.len(), "B").expect("names");
            assert_eq!((read.unsure.len(), read.tags.len()), (unsure, 1));
        }
        let read = after_a(&[&first[..], &[0; 9], tag().as_slice()].concat()).expect("names");
        assert_eq!((read.unsure, read.tags.len()), (vec![object(0)], 1));
        // Of what has a byte count, but no class after it: a number.
        let no = counted(&number(4).to_be_bytes());
        let key = [one.as_slice(), &no, &number(one.len()).to_be_bytes()].concat();
        assert!(scanned(&key, one.len() + no.len()..key.len(), "B").is_none());
        // The place of nothing.
        for no in [1, 0, ORIGIN, number(1), number(12), u32::MAX >> 1] {
            assert!(after_a(&no.to_be_bytes()).is_none(), "{no}");
        }
    }

    /// Baskets and indexes have numbers of their own.
    #[test]
    fn classes_that_name_nothing_are_not_searched() {
        let first = behind(Ok("A"), &[0, 1, 7]);
        let key = [first.as_slice(), &tag()].concat();
        let part = first.len()..key.len();
        for class in ["TBasket", "TTreeIndex"] {
            assert!(scanned(&key, part.clone(), class).is_none(), "{class}");
        }
        assert!(scanned(&key, part, "TRef").is_some());
        // But are found by who names them.
        let key = KeyBytes {
            bytes: &key,
            origin: ORIGIN,
        };
        let read = Reads::default().read(key, 0..4, "TBasket", Some(7));
        assert_eq!(read.expect("read").and_then(|r| r.pointer), Some(7));
    }

    /// A class is said by where its name is now: in the same bytes, or as the
    /// encoder, or another undecoded part, wrote it.
    #[test]
    fn classes_are_said_by_their_new_place() {
        let patched = |at: u32| behind(Err(at), &[0, 1, 7]);
        let read = after_a(&tag());
        let mut tags = ClassTags::default();
        let e = written(read.clone(), &tag(), &[0; 7], &tags).expect_err("no A");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        assert_eq!(
            e.to_string(),
            "an object of class B that is not decoded says the class A by where an object before \
             it named it, and nothing written before it names A: write it after an object of \
             that class"
        );
        // As the encoder writes an object behind a pointer, its class at 1234.
        let mut before = WBuffer::with_origin(1228);
        write_tagged(&mut before, &mut tags, "A", |_, _| Ok(())).expect("an A");
        let there = written(read, &tag(), &[0; 7], &tags).expect("written");
        assert_eq!(there, patched(1234));

        // Two in one, the second by the first, moved by 7 bytes.
        let own = behind(Ok("Own"), &[0, 1, 7]);
        let both = |at| [own.clone(), behind(Err(at), &[0, 1, 7])].concat();
        let key = both(number(4));
        let read = scanned(&key, 0..key.len(), "B");
        let there = written(read.clone(), &key, &[0; 7], &ClassTags::default());
        assert_eq!(there.expect("written"), both(number(11)));

        // After another part that names it.
        let key = [key.as_slice(), &behind(Err(number(4)), &[0, 1, 7])].concat();
        let last = own.len() + tag().len()..key.len();
        let mut w = WBuffer::with_origin(ORIGIN);
        let mut to = Written::default();
        let mut reads = Reads::default();
        w.write_bytes(&[0; 9]);
        for part in [0..own.len(), last] {
            let whole = KeyBytes {
                bytes: &key,
                origin: ORIGIN,
            };
            let read = reads.read(whole, part.clone(), "B", None).expect("read");
            let bytes = Undecoded::new(key[part].to_vec(), read);
            to.write(&mut w, &ClassTags::default(), ("B", &bytes), None)
                .expect("written");
        }
        assert_eq!(w.bytes()[9..], both(number(13)));
    }

    /// Past 2 GiB, a place has the bit that says it is a class's.
    #[test]
    fn places_past_2_gib_are_refused() {
        let own = behind(Ok("Own"), &[0, 1, 7]);
        let key = [own.as_slice(), &behind(Err(number(4)), &[0, 1, 7])].concat();
        let read = scanned(&key, 0..key.len(), "B");
        let bytes = Undecoded::new(key, read);
        let put = |origin: u32| {
            let mut w = WBuffer::with_origin(origin);
            let tags = ClassTags::default();
            Written::default().write(&mut w, &tags, ("B", &bytes), None)
        };
        // Its name is at 4, and numbers count from 2.
        put(CLASS_MASK - 7).expect("the last");
        for origin in [CLASS_MASK - 6, CLASS_MASK + 1000] {
            let e = put(origin).expect_err("past");
            assert_eq!(e.kind(), ErrorKind::LimitExceeded, "{e}");
            let why = "an object of class B that is not decoded says a class by its place, which \
                       is past 2 GiB in what is written";
            assert!(e.to_string().contains(why), "{e}");
        }
        assert!(put(u32::MAX - 20).is_err());
        // Read there, it has no place.
        let key = KeyBytes {
            bytes: &[0; 8],
            origin: u32::MAX - 5,
        };
        let e = Reads::default().read(key, 0..8, "B", None).err();
        assert_eq!(e.map(|e| e.kind()), Some(ErrorKind::LimitExceeded));
    }

    /// An object is where it was, or not known to be: of another read, it is
    /// another; in an undecoded part, it moves with that; and before it is
    /// known where the key goes, nothing is where it was.
    #[test]
    fn numbers_are_written_where_they_name_the_same() {
        let first = behind(Ok("A"), &[0, 1, 7]);
        let key = [first.as_slice(), &number(0).to_be_bytes()].concat();
        let whole = KeyBytes {
            bytes: &key,
            origin: ORIGIN,
        };
        let parts = |of: &mut Reads| {
            let mut part = |range: core::ops::Range<usize>, pointer| {
                let read = of.read(whole, range.clone(), "B", pointer).expect("read");
                Undecoded::new(key[range].to_vec(), read)
            };
            // The object behind the pointer, without its tag.
            [
                part(10..first.len(), Some(number(0))),
                part(first.len()..key.len(), None),
                part(0..first.len(), None),
            ]
        };
        let tags = ClassTags::default();
        let [own, number_of_it, all] = parts(&mut Reads::default());
        let [others, ..] = parts(&mut Reads::default());
        let put = |before: usize, parts: &[(&Undecoded, Option<u32>)], unplaced: bool| {
            let mut w = WBuffer::with_origin(ORIGIN);
            let mut to = Written {
                unplaced,
                ..Written::default()
            };
            w.write_bytes(&vec![0; before]);
            for (bytes, pointer) in parts {
                to.write(&mut w, &tags, ("B", bytes), *pointer)?;
            }
            Ok::<_, Error>(())
        };
        let last = (&number_of_it, None);
        let here = Some(number(0));
        put(10, &[(&own, here), last], false).expect("there");
        put(0, &[(&all, None), last], false).expect("in a part");
        for (what, before, parts, unplaced) in [
            ("alone", 10, vec![last], false),
            ("moved", 11, vec![(&own, Some(number(1))), last], false),
            ("another", 10, vec![(&others, here), last], false),
            ("unplaced", 10, vec![(&own, here), last], true),
            ("a part moved", 1, vec![(&all, None), last], false),
            // The first is what a reference is to.
            ("twice", 0, vec![(&own, Some(5)), (&own, here), last], false),
        ] {
            let e = put(before, &parts, unplaced).expect_err(what);
            assert_eq!(e.kind(), ErrorKind::Unsupported, "{what}");
            let says = "an object of class B that is not decoded holds the number 102, which is \
                        where an object of class A was in the key it was read from: a pointer to \
                        it, or only a number, which its bytes do not say. That object is not \
                        known to be there in what is written, and ROOT would read another or \
                        none. Copy the key as it is, with `copy_from`, or, if it is only a \
                        number, make the value again from its bytes \
                        (`Undecoded::from(bytes.to_vec())`)";
            assert!(e.to_string().starts_with(says), "{what}: {e}");
        }
    }

    /// What is inside an undecoded part goes with it, up to its end: what was
    /// after it is not known by it.
    #[test]
    fn objects_inside_undecoded_parts_go_with_them() {
        let object = behind(Ok("A"), &[0, 1, 7]);
        let key = [&[9, 9], object.as_slice(), &number(2).to_be_bytes()].concat();
        let whole = KeyBytes {
            bytes: &key,
            origin: ORIGIN,
        };
        let mut reads = Reads::default();
        let mut part = |range: core::ops::Range<usize>, pointer| {
            let read = reads.read(whole, range.clone(), "B", pointer);
            Undecoded::new(key[range].to_vec(), read.expect("read"))
        };
        let end = key.len() - 4;
        let (before, with_it) = (part(0..2, Some(number(0))), part(0..end, None));
        let last = part(end..key.len(), None);
        let put = |pad: usize, first: &Undecoded| {
            let mut w = WBuffer::with_origin(ORIGIN);
            let mut to = Written::default();
            w.write_bytes(&vec![0; pad]);
            for bytes in [first, &last] {
                to.write(&mut w, &ClassTags::default(), ("B", bytes), None)?;
            }
            Ok::<_, Error>(())
        };
        put(0, &with_it).expect("inside");
        for (what, pad, first) in [("moved", 1, &with_it), ("after", 0, &before)] {
            let e = put(pad, first).expect_err(what);
            assert_eq!(e.kind(), ErrorKind::Unsupported, "{what}");
        }
    }

    /// A number that may say a class is kept where that is named.
    #[test]
    fn numbers_that_may_be_classes_stay() {
        let first = behind(Ok("A"), &[0, 1, 7]);
        let mut part = tag();
        part[11] ^= 1;
        let read = after_a(&part);
        let tags = ClassTags::default();
        let there = written(read.clone(), &part, &first, &tags);
        assert_eq!(there.expect("there"), part);
        let other = behind(Ok("C"), &[0, 1, 7]);
        let moved = [&[0], first.as_slice()].concat();
        for before in [other, moved, Vec::new()] {
            let e = written(read.clone(), &part, &before, &tags).expect_err("moved");
            assert_eq!(e.kind(), ErrorKind::Unsupported);
            let says = "an object of class B that is not decoded holds the number 106, which is \
                        where the class A was named in the key it was read from, and is not in \
                        what is written: ROOT may read another object or none. Copy the key as \
                        it is, with `copy_from`";
            assert!(e.to_string().starts_with(says), "{e}");
        }
        // Before it is known where the key goes, it is nowhere.
        let mut w = WBuffer::with_origin(ORIGIN);
        w.write_bytes(&first);
        let mut to = Written {
            unplaced: true,
            ..Written::default()
        };
        let part = Undecoded::new(part, read);
        let e = to.write(&mut w, &tags, ("B", &part), None);
        assert_eq!(e.expect_err("unplaced").kind(), ErrorKind::Unsupported);
    }

    /// The numbers that the header of a `TObject` makes, with the start of the
    /// name after it, are none: with a byte count and a version before it, and
    /// all of it. Of other bytes, they are.
    #[test]
    fn headers_of_objects_hold_no_places() {
        const NAME: &[u8] = b"\x03cal\0";
        let one = behind(Ok("A"), &[]);
        let filler = one.repeat(200);
        // The numbers in an object with these bytes after its count, which
        // are the place of another: at each place there is one, in one of the
        // keys.
        let counting = |count: usize, own: &[u8]| {
            let count = u32::try_from(count).expect("small") | BYTE_COUNT_MASK;
            let own = [&count.to_be_bytes(), own].concat();
            let numbers = |shift: usize| {
                let key = [&vec![9; shift], filler.as_slice(), &own].concat();
                let read = scanned(&key, key.len() - own.len()..key.len(), "B");
                read.map(|r| r.unsure).unwrap_or_default()
            };
            let all = (0..one.len()).flat_map(numbers);
            all.map(|u| u.number).collect::<Vec<_>>()
        };
        let object = |bits: [u8; 4], after: &[u8]| {
            let own = [&[0, 5, 0, 1, 0, 0, 0, 0][..], &bits, after].concat();
            counting(own.len(), &own)
        };
        let straddling = u32::from_be_bytes([0, 0, 3, b'c']);
        for bits in [0, 2, 3] {
            assert_eq!(object([bits, 0, 0, 0], NAME), [], "{bits}");
        }
        for after in [&[][..], &[7, 0, 0, 0]] {
            assert_eq!(object([2, 0, 0, 0], after), [], "{after:?}");
        }
        // Of zeros, a name that is short, that is no text, or that does not
        // end in the object.
        for (after, number) in [
            (&b"\x02ca\0"[..], 0x263),
            (b"\x03ca\0", straddling),
            (b"\x03c\0l", straddling),
            (b"\x05cal", 0x563),
            (b"\x02\x40\0\0\0", 0x240),
        ] {
            assert!(object([0; 4], after).contains(&number), "{after:?}");
        }
        // Other bits, an id, or another version.
        assert!(object([2, 0, 0, 8], NAME).contains(&0x803));
        for own in [
            [0, 5, 0, 1, 0, 0, 0, 1, 2, 0, 0, 0],
            [0, 5, 0, 2, 0, 0, 0, 0, 2, 0, 0, 0],
        ] {
            let own = [&own, NAME].concat();
            let found = counting(own.len(), &own);
            assert!(found.contains(&straddling), "{own:?}");
        }
        // No version before it, or a count of less or of more than there is.
        let own = [&[0, 5, 0, 1, 0, 0, 0, 0, 2, 0, 0, 0], NAME].concat();
        for (count, own) in [(15, &own[2..]), (11, &own[..]), (18, &own[..])] {
            let found = counting(count, own);
            assert!(
                found.contains(&512) && found.contains(&straddling),
                "{own:?}"
            );
        }
        assert!(!counting(12, &own).contains(&512));
        // A pointer right after it is one.
        let to = number(0).to_be_bytes();
        for bits in [0, 2] {
            let own = [&[0, 5, 0, 1, 0, 0, 0, 0, bits, 0, 0, 0][..], &to].concat();
            let read = after_a(&counted(&own)).expect("a pointer");
            assert_eq!(read.unsure[0].number, number(0));
        }
    }

    /// Bytes from elsewhere say nothing of where they were.
    #[test]
    fn bytes_that_say_a_class_are_refused() {
        let put = |bytes: Vec<u8>, class: &str| {
            let mut w = WBuffer::with_origin(ORIGIN);
            let tags = ClassTags::default();
            let bytes = Undecoded::from(bytes);
            Written::default().write(&mut w, &tags, (class, &bytes), None)
        };
        for bytes in [tag(), [&[9], tag().as_slice()].concat()] {
            let e = put(bytes.clone(), "B").expect_err("unknown");
            assert_eq!(e.kind(), ErrorKind::Unsupported);
            let says = "an object of class B that is not decoded, whose bytes say a class by its \
                        place in the key they are from, which is not known: they were made into \
                        a value again (`Undecoded::from`). Write the value as it was read, or a \
                        clone of it";
            assert!(e.to_string().starts_with(says), "{e}");
            put(bytes, "TBasket").expect("its own");
        }
        // Named, or numbers.
        put(behind(Ok("A"), &[0, 1, 7]), "B").expect("named");
        put(number(0).to_be_bytes().to_vec(), "B").expect("a number");
        let mut other = tag();
        other[11] ^= 1;
        put(other, "B").expect("numbers");
        // Between two counts that agree, no place of a class.
        for no in [number(4), NEW_CLASS_TAG] {
            let mut other = tag();
            other[4..8].copy_from_slice(&no.to_be_bytes());
            put(other, "B").expect("a number");
        }
        put(Vec::new(), "B").expect("nothing");
    }

    /// Bytes are compared, and shown, as bytes.
    #[test]
    fn undecoded_bytes_are_bytes() {
        let bytes = Undecoded::from(tag());
        assert_eq!(*bytes, *tag());
        assert_eq!(bytes, Undecoded::new(tag(), after_a(&tag())));
        assert_ne!(bytes, Undecoded::default());
        assert_eq!(format!("{bytes:?}"), format!("{:?}", tag()));
    }

    /// One buffer after another, as the entries of a branch: each is a read of
    /// its own, with its own classes, however many the one before had.
    #[test]
    fn another_buffer_is_another_read() {
        let mut reads = Reads::default();
        let mut read = |class: &str, more: usize| {
            let first = behind(Ok(class), &[0, 1, 7]);
            let names: Vec<_> = (0..more)
                .flat_map(|n| behind(Ok(&format!("C{n}")), &[7]))
                .collect();
            let key = [first.as_slice(), &tag(), &names].concat();
            let whole = KeyBytes {
                bytes: &key,
                origin: ORIGIN,
            };
            reads.reset();
            assert!(reads.token().is_none());
            let read = reads.read(whole, first.len()..key.len(), "B", None);
            read.expect("read").expect("names")
        };
        let all = [read("A", 0), read("C", 200), read("D", 0)];
        let said = all.each_ref().map(|read| read.tags[0].1.clone());
        assert_eq!(said, ["A", "C", "D"].map(|class| To::Before(class.into())));
        let [a, c, d] = all.each_ref().map(|read| read.of.address());
        assert!(a != c && c != d && a != d);
    }

    /// A name said by each of many numbers is read once, and each number is
    /// kept once.
    #[test]
    fn hostile_bytes_take_little() {
        let first = behind(Ok(&"A".repeat(MAX_CLASS_NAME - 1)), &[0, 1, 7]);
        let many = number(0).to_be_bytes().repeat(100_000);
        let key = [first.as_slice(), &many].concat();
        let read = scanned(&key, first.len()..key.len(), "B").expect("unsure");
        assert_eq!(read.unsure.len(), 1);
        assert_eq!(read.weight(), size_of::<Read>() + size_of::<Unsure>());
        // All that a class is said by: a name each time.
        let names = [
            behind(Ok("A"), &[0; 2]),
            tag(),
            number(0).to_be_bytes().to_vec(),
        ];
        let key = names.concat();
        let read = scanned(&key, 0..key.len(), "B").expect("names");
        let parts = [read.classes.len(), read.tags.len(), read.unsure.len()];
        assert_eq!(parts, [1, 1, 1]);
        let each = size_of::<(usize, Arc<str>)>() + size_of::<(usize, To)>() + size_of::<Unsure>();
        assert_eq!(read.weight(), size_of::<Read>() + each);
        // A run of the byte of a tag names nothing.
        let run = vec![0xFF; 200_000];
        assert!(scanned(&run, 0..run.len(), "B").is_none());
    }
}
