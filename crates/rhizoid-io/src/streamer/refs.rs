//! Objects referred to more than once: [`ObjectRef`], [`ObjectIndex`], and
//! copies for typed models.

use core::fmt;
use core::ptr;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::decode::{MAX_DEPTH, object_weight, weight};
use super::value::{DynObject, Value};
use crate::core::error::{Context, Error, Result};

/// The copies references expand to may take this, and as much again for
/// every byte of the value they are in.
const EXPANDED: usize = 64 << 20;
const EXPANDED_PER_BYTE: usize = 64;

/// A pointer to an object of the same key (or tree entry) read before it,
/// or to one that contains it (a node to its mother volume), by the
/// object's [`id`](DynObject::id). ROOT writes such a pointer as a
/// reference to the object, and so does rhizoid.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ObjectRef {
    id: u32,
    class: Arc<str>,
}

impl ObjectRef {
    /// A reference to the object of id `id`, of class `class`.
    pub fn new(id: u32, class: impl Into<Arc<str>>) -> Self {
        Self {
            id,
            class: class.into(),
        }
    }

    /// The id of the object referred to.
    pub fn id(&self) -> u32 {
        self.id
    }

    /// The class of the object referred to.
    pub fn class(&self) -> &str {
        &self.class
    }
}

impl fmt::Display for ObjectRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "→ {} #{}", self.class, self.id)
    }
}

/// The objects of a value by id, to follow its [`Value::Ref`]s: built
/// once (`obj.index()`), it finds any of them at once.
///
/// Ids are those of one read: two objects of one id, from two reads, make
/// a reference to that id ambiguous, which [`follow`](Self::follow) and
/// [`DynObject::expanded`] refuse, and for which [`get`](Self::get)
/// returns `None`.
///
/// ```no_run
/// # fn main() -> rhizoid_io::Result<()> {
/// use rhizoid_io::{File, ReadOptions};
///
/// let file = File::open("geometry.root", ReadOptions::new())?;
/// let geometry = file.get_dyn("geometry")?;
/// let index = geometry.index();
/// let top = index.follow(&geometry, "fMasterVolume")?;
/// for node in index.items(top, "fNodes")? {
///     println!("{}", index.follow(node, "fVolume")?.str("fName")?);
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug, Default)]
pub struct ObjectIndex<'v> {
    by_id: HashMap<u32, Slot<'v>>,
}

/// The object of an id, or that there are several.
#[derive(Clone, Copy, Debug)]
enum Slot<'v> {
    One(&'v DynObject),
    Several,
}

enum Item<'v> {
    Object(&'v DynObject),
    Value(&'v Value),
}

/// Why a reference names no object, or several.
fn unresolved(id: u32, slot: Option<Slot<'_>>, class: &str) -> Error {
    match slot {
        Some(Slot::Several) => Error::invalid_input(format!(
            "objects of id {id} from different reads: a reference to {class} #{id} names \
             either; `expanded()` them, or give them ids of their own (`set_id`)"
        )),
        _ => Error::not_found(format!(
            "a reference to {class} #{id}, which is not in the value"
        )),
    }
}

impl<'v> ObjectIndex<'v> {
    /// Adds the objects in `value`, iteratively: geometries nest hundreds
    /// deep.
    fn add(&mut self, value: Item<'v>) {
        let mut stack = vec![value];
        while let Some(item) = stack.pop() {
            match item {
                Item::Object(o) => {
                    if let Some(id) = o.id() {
                        self.by_id
                            .entry(id)
                            .and_modify(|slot| {
                                if !matches!(slot, Slot::One(p) if ptr::eq(*p, o)) {
                                    *slot = Slot::Several;
                                }
                            })
                            .or_insert(Slot::One(o));
                    }
                    stack.extend(o.bases().iter().map(Item::Object));
                    stack.extend(o.own_members().iter().map(|(_, v)| Item::Value(v)));
                }
                Item::Value(Value::Object(o)) => stack.push(Item::Object(o)),
                Item::Value(Value::List(items)) => stack.extend(items.iter().map(Item::Value)),
                Item::Value(_) => {}
            }
        }
    }

    /// The objects in `value`, its own included.
    pub fn of_value(value: &'v Value) -> Self {
        let mut index = Self::default();
        index.add(Item::Value(value));
        index
    }

    /// The objects in `obj`, itself included.
    pub fn of_object(obj: &'v DynObject) -> Self {
        let mut index = Self::default();
        index.add(Item::Object(obj));
        index
    }

    /// The object of id `id`; `None` if no object, or several, have it.
    pub fn get(&self, id: u32) -> Option<&'v DynObject> {
        match self.by_id.get(&id) {
            Some(Slot::One(o)) => Some(o),
            _ => None,
        }
    }

    /// The object a value is, or refers to; `None` for other values and
    /// for references to no object of the index, or to several.
    pub fn resolve(&self, value: &'v Value) -> Option<&'v DynObject> {
        match value {
            Value::Object(o) => Some(o),
            Value::Ref(r) => self.get(r.id),
            _ => None,
        }
    }

    /// The object a value is, or refers to, or why there is none.
    fn object(&self, value: &'v Value) -> Result<&'v DynObject> {
        match value {
            Value::Object(o) => Ok(o),
            Value::Ref(r) => self
                .get(r.id)
                .ok_or_else(|| unresolved(r.id, self.by_id.get(&r.id).copied(), r.class())),
            other => Err(other.mismatch("an object or a reference to one")),
        }
    }

    /// The object member `member` of `obj` is, or refers to.
    ///
    /// # Errors
    ///
    /// `NotFound` for no such member, or a reference to no object of the
    /// index; `TypeMismatch` for a member that is no object (a null
    /// pointer); `InvalidInput` for a reference to an id objects of
    /// different reads have.
    pub fn follow(&self, obj: &'v DynObject, member: &str) -> Result<&'v DynObject> {
        self.object(obj.member(member)?)
            .map_err(|e| e.with_context(Context::member(member, obj.class())))
    }

    /// The objects a member holds, a list or a collection (`TList`,
    /// `TObjArray`, …: its `fObjects`), those referred to included; null
    /// pointers are left out.
    ///
    /// # Errors
    ///
    /// As [`follow`](Self::follow), of each item; `TypeMismatch` for a
    /// member that holds no list.
    pub fn items(&self, obj: &'v DynObject, member: &str) -> Result<Vec<&'v DynObject>> {
        let in_context = |e: Error| e.with_context(Context::member(member, obj.class()));
        let value = obj.member(member)?;
        let list = match value {
            Value::List(items) => items.as_slice(),
            Value::Null => &[],
            v => match self.object(v).map_err(in_context)?.get("fObjects") {
                Some(Value::List(items)) => items.as_slice(),
                _ => return Err(in_context(v.mismatch("a list or a collection"))),
            },
        };
        list.iter()
            .filter(|v| !v.is_null())
            .map(|v| self.object(v).map_err(in_context))
            .collect()
    }

    /// `value`, a part of the indexed one, every reference in it replaced
    /// by a copy of the object referred to; see [`DynObject::expanded`].
    ///
    /// # Errors
    ///
    /// As [`DynObject::expanded`].
    pub fn expand(&self, value: &Value) -> Result<Value> {
        Expander::new(self, weight(value).bytes).value(value)
    }

    /// How many ids objects have.
    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    /// Whether no object has an id.
    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }
}

impl DynObject {
    /// The objects in this one, by id, to follow references with.
    pub fn index(&self) -> ObjectIndex<'_> {
        ObjectIndex::of_object(self)
    }

    /// The object, every reference in it replaced by a copy of the object
    /// referred to, as a typed model holds it. The copies have no ids.
    ///
    /// # Errors
    ///
    /// `Unsupported` for a reference to an object that contains it (a
    /// cycle, which copies cannot hold); `LimitExceeded` if the copies take
    /// more than 64 MiB, and 64 bytes for each byte of the object, or nest
    /// deeper than objects are read; `InvalidInput` for a reference to an
    /// id objects of different reads have; `NotFound` for one to no object
    /// of this one.
    pub fn expanded(&self) -> Result<Cow<'_, DynObject>> {
        if !object_refers(self) {
            return Ok(Cow::Borrowed(self));
        }
        let index = self.index();
        let mut x = Expander::new(&index, object_weight(self).bytes);
        Ok(Cow::Owned(x.object(self)?))
    }
}

impl DynObject {
    /// A copy whose ids are those of a canonical read: the objects
    /// references name numbered 0, 1, … in the order they come (the
    /// object, its bases, its members), the references so; the others
    /// without ids. Two objects read from different places (a key's object
    /// and an item of a list, a tree's object before and after a branch is
    /// added) are equal so, if all else is.
    #[must_use]
    pub fn with_canonical_ids(&self) -> DynObject {
        let new = renumbered(&named_ids(Item::Object(self)), Item::Object(self));
        let mut out = self.clone();
        renumber(&new, ItemMut::Object(&mut out));
        out
    }
}

impl Value {
    /// A copy whose ids are those of a canonical read; see
    /// [`DynObject::with_canonical_ids`].
    #[must_use]
    pub fn with_canonical_ids(&self) -> Value {
        let new = renumbered(&named_ids(Item::Value(self)), Item::Value(self));
        let mut out = self.clone();
        renumber(&new, ItemMut::Value(&mut out));
        out
    }

    /// The objects in this value, by id, to follow references with.
    pub fn index(&self) -> ObjectIndex<'_> {
        ObjectIndex::of_value(self)
    }

    /// The value, every reference in it replaced by a copy of the object
    /// referred to; see [`DynObject::expanded`].
    ///
    /// # Errors
    ///
    /// As [`DynObject::expanded`].
    pub fn expanded(&self) -> Result<Cow<'_, Value>> {
        if !refers(self) {
            return Ok(Cow::Borrowed(self));
        }
        let index = self.index();
        let mut x = Expander::new(&index, weight(self).bytes);
        Ok(Cow::Owned(x.value(self)?))
    }
}

/// The value as a typed model holds it: [`Value::expanded`], but for a
/// reference to an object that contains it (a slice's pie, a node's
/// mother volume), which is null, as a model cannot hold it.
pub(crate) fn typed(value: &Value) -> Result<Cow<'_, Value>> {
    if !refers(value) {
        return Ok(Cow::Borrowed(value));
    }
    let index = value.index();
    let mut x = Expander::new(&index, weight(value).bytes);
    x.cycles_null = true;
    Ok(Cow::Owned(x.value(value)?))
}

/// [`typed`], by value.
pub(crate) fn into_typed(value: Value) -> Result<Value> {
    if refers(&value) {
        Ok(typed(&value)?.into_owned())
    } else {
        Ok(value)
    }
}

/// The ids references name.
fn named_ids(item: Item<'_>) -> HashSet<u32> {
    let mut named = HashSet::new();
    let mut stack = vec![item];
    while let Some(item) = stack.pop() {
        match item {
            Item::Value(Value::Ref(r)) => {
                named.insert(r.id);
            }
            Item::Value(Value::Object(o)) => stack.push(Item::Object(o)),
            Item::Object(o) => {
                stack.extend(o.bases().iter().map(Item::Object));
                stack.extend(o.own_members().iter().map(|(_, v)| Item::Value(v)));
            }
            Item::Value(Value::List(items)) => stack.extend(items.iter().map(Item::Value)),
            Item::Value(_) => {}
        }
    }
    named
}

/// The new ids of the objects references name, in the order objects
/// come: an object, then its bases, then its members, each walked whole
/// before the next. Walked iteratively: objects nest hundreds deep.
fn renumbered(named: &HashSet<u32>, item: Item<'_>) -> HashMap<u32, u32> {
    let mut new = HashMap::new();
    let mut stack = vec![item];
    while let Some(item) = stack.pop() {
        match item {
            Item::Object(o) => {
                if let Some(id) = o.id().filter(|id| named.contains(id)) {
                    let next = u32::try_from(new.len()).unwrap_or(u32::MAX);
                    new.entry(id).or_insert(next);
                }
                // Last first, so that they come off the stack in order.
                stack.extend(o.own_members().iter().rev().map(|(_, v)| Item::Value(v)));
                stack.extend(o.bases().iter().rev().map(Item::Object));
            }
            Item::Value(Value::Object(o)) => stack.push(Item::Object(o)),
            Item::Value(Value::List(items)) => stack.extend(items.iter().rev().map(Item::Value)),
            Item::Value(_) => {}
        }
    }
    new
}

/// A part of a value to change.
enum ItemMut<'v> {
    Object(&'v mut DynObject),
    Value(&'v mut Value),
}

/// Gives the objects their new ids, or none, and makes the references
/// name them. Walked iteratively.
fn renumber(new: &HashMap<u32, u32>, item: ItemMut<'_>) {
    let mut stack = vec![item];
    while let Some(item) = stack.pop() {
        match item {
            ItemMut::Object(o) => {
                let id = o.id().and_then(|id| new.get(&id).copied());
                o.set_id(id);
                let (bases, members) = o.parts_mut();
                stack.extend(bases.iter_mut().map(ItemMut::Object));
                stack.extend(members.iter_mut().map(|(_, v)| ItemMut::Value(v)));
            }
            ItemMut::Value(Value::Ref(r)) => {
                if let Some(&id) = new.get(&r.id) {
                    r.id = id;
                }
            }
            ItemMut::Value(Value::Object(o)) => stack.push(ItemMut::Object(o)),
            ItemMut::Value(Value::List(items)) => {
                stack.extend(items.iter_mut().map(ItemMut::Value));
            }
            ItemMut::Value(_) => {}
        }
    }
}

/// Whether a value holds a reference, looked for iteratively.
pub(crate) fn refers(v: &Value) -> bool {
    refers_in(Item::Value(v))
}

fn object_refers(o: &DynObject) -> bool {
    refers_in(Item::Object(o))
}

fn refers_in(item: Item<'_>) -> bool {
    let mut stack = vec![item];
    while let Some(item) = stack.pop() {
        match item {
            Item::Value(Value::Ref(_)) => return true,
            Item::Value(Value::Object(o)) => stack.push(Item::Object(o)),
            Item::Object(o) => {
                stack.extend(o.bases().iter().map(Item::Object));
                stack.extend(o.own_members().iter().map(|(_, v)| Item::Value(v)));
            }
            Item::Value(Value::List(items)) => stack.extend(items.iter().map(Item::Value)),
            Item::Value(_) => {}
        }
    }
    false
}

/// A part of a value to copy.
#[derive(Clone, Copy)]
enum Part<'a> {
    /// An object: a base, or one to copy whole.
    Base(&'a DynObject),
    /// A member, by name.
    Member(&'a str, &'a Value),
    /// An item of a list, or a value to copy whole.
    Item(&'a Value),
}

/// A copy being made, part by part.
enum Copying<'a> {
    /// Of an object: its bases, then its members; `parts` of them copied.
    Object {
        from: &'a DynObject,
        out: DynObject,
        parts: usize,
    },
    List {
        from: &'a [Value],
        out: Vec<Value>,
    },
}

impl<'a> Copying<'a> {
    /// The next part to copy, if there is one.
    fn next(&self) -> Option<Part<'a>> {
        match self {
            Self::Object { from, parts, .. } => {
                let bases = from.bases();
                match bases.get(*parts) {
                    Some(b) => Some(Part::Base(b)),
                    None => from
                        .own_members()
                        .get(parts - bases.len())
                        .map(|(name, v)| Part::Member(name, v)),
                }
            }
            Self::List { from, out } => from.get(out.len()).map(Part::Item),
        }
    }

    /// Takes the copy of the part [`next`](Self::next) gave.
    fn take(&mut self, copy: Value) {
        match self {
            Self::Object { from, out, parts } => {
                let bases = from.bases().len();
                if *parts < bases {
                    if let Value::Object(b) = copy {
                        out.push_base(*b);
                    }
                } else if let Some((name, _)) = from.own_members().get(*parts - bases) {
                    out.push_member(Arc::clone(name), copy);
                }
                *parts += 1;
            }
            Self::List { out, .. } => out.push(copy),
        }
    }
}

/// Copies objects in place of references.
struct Expander<'i, 'v> {
    index: &'i ObjectIndex<'v>,
    /// The objects being copied, by address: one met again is a cycle.
    open: HashSet<usize>,
    depth: u32,
    spent: usize,
    most: usize,
    /// Whether a reference to an object being copied, one around it, is
    /// null rather than an error.
    cycles_null: bool,
}

impl<'i, 'v> Expander<'i, 'v> {
    fn new(index: &'i ObjectIndex<'v>, bytes: usize) -> Self {
        Self {
            index,
            open: HashSet::new(),
            depth: 0,
            spent: 0,
            most: EXPANDED.saturating_add(bytes.saturating_mul(EXPANDED_PER_BYTE)),
            cycles_null: false,
        }
    }

    /// The copy of `o`.
    fn object(&mut self, o: &DynObject) -> Result<DynObject> {
        match self.copy(Part::Base(o))? {
            Value::Object(o) => Ok(*o),
            _ => Err(Error::invalid_input(
                "an object copied to another kind of value",
            )),
        }
    }

    /// The copy of `v`.
    fn value(&mut self, v: &Value) -> Result<Value> {
        self.copy(Part::Item(v))
    }

    /// The copy of `first`, walked iteratively: objects nest hundreds
    /// deep, and so may their copies.
    fn copy<'a>(&mut self, first: Part<'a>) -> Result<Value>
    where
        'v: 'a,
    {
        let mut open: Vec<Copying<'a>> = Vec::new();
        let mut done = self.start(first, &mut open)?;
        loop {
            if let Some(copy) = done.take() {
                match open.last_mut() {
                    Some(top) => top.take(copy),
                    None => return Ok(copy),
                }
            }
            done = match open.last().map(Copying::next) {
                Some(Some(part)) => self.start(part, &mut open)?,
                Some(None) => open.pop().map(|ended| self.end(ended)),
                // Every start opens a copy or gives one: not reached.
                None => return Err(Error::invalid_input("a copy of nothing")),
            };
        }
    }

    /// Starts the copy of `part`: the copy, or `None` once a copy that
    /// has parts of its own is open.
    fn start<'a>(&mut self, part: Part<'a>, open: &mut Vec<Copying<'a>>) -> Result<Option<Value>>
    where
        'v: 'a,
    {
        let v = match part {
            Part::Base(o) => {
                open.push(self.open_object(o)?);
                return Ok(None);
            }
            Part::Member(name, v) => {
                self.spend(size_of::<(String, Value)>() + name.len())?;
                v
            }
            Part::Item(v) => v,
        };
        Ok(match v {
            Value::Ref(r) => {
                let target: &'a DynObject = self.index.object(v).map_err(|e| {
                    if e.kind() == crate::ErrorKind::NotFound {
                        unresolved(r.id, None, r.class())
                    } else {
                        e
                    }
                })?;
                if self.cycles_null && self.open.contains(&(ptr::from_ref(target) as usize)) {
                    return Ok(Some(Value::Null));
                }
                open.push(self.open_object(target)?);
                None
            }
            Value::Object(o) => {
                open.push(self.open_object(o)?);
                None
            }
            Value::List(items) => {
                open.push(Copying::List {
                    from: items,
                    out: Vec::with_capacity(items.len()),
                });
                None
            }
            other => {
                self.spend(weight(other).bytes)?;
                Some(other.clone())
            }
        })
    }

    /// Opens the copy of `o`, unless it is one being copied (a cycle) or
    /// one too deep.
    fn open_object<'a>(&mut self, o: &'a DynObject) -> Result<Copying<'a>> {
        let at = ptr::from_ref(o) as usize;
        if !self.open.insert(at) {
            return Err(Error::unsupported(format!(
                "an object of class {} refers to one that contains it{}: read it as a \
                 `DynObject`",
                o.class(),
                o.id().map(|id| format!(" (#{id})")).unwrap_or_default()
            )));
        }
        if self.depth >= MAX_DEPTH {
            return Err(Error::limit_exceeded(format!(
                "copies of objects referred to nest more than {MAX_DEPTH} deep"
            )));
        }
        self.spend(size_of::<DynObject>() + o.class().len())?;
        self.depth += 1;
        let mut out = o.clone_shallow();
        out.set_id(None);
        Ok(Copying::Object {
            from: o,
            out,
            parts: 0,
        })
    }

    /// The copy of a part whose own parts are all copied.
    fn end(&mut self, ended: Copying<'_>) -> Value {
        match ended {
            Copying::Object { from, out, .. } => {
                self.depth -= 1;
                self.open.remove(&(ptr::from_ref(from) as usize));
                Value::Object(Box::new(out))
            }
            Copying::List { out, .. } => Value::List(out),
        }
    }

    fn spend(&mut self, bytes: usize) -> Result<()> {
        self.spent = self.spent.saturating_add(bytes);
        if self.spent > self.most {
            return Err(Error::limit_exceeded(
                "references expand to copies too large: read the value as it is",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::error::ErrorKind;

    /// An index is empty only of a value whose objects have no id.
    #[test]
    fn indices_of_objects_without_ids_are_empty() {
        assert!(DynObject::new("A").index().is_empty());
        let with_id = DynObject::new("A").with("b", DynObject::new("B").with_id(3));
        assert!(!with_id.index().is_empty());
        assert_eq!(with_id.index().len(), 1);
    }

    /// Copies of what references name may take 64 MiB, whatever the size
    /// of the value they are in: many references to an object of a few
    /// bytes expand.
    #[test]
    fn small_values_expand_to_many_copies() {
        let big = DynObject::new("Big")
            .with("s", "x".repeat(20_000))
            .with_id(1);
        let refs = Value::List((0..200).map(|_| ObjectRef::new(1, "Big").into()).collect());
        let holder = DynObject::new("Holder").with("big", big).with("refs", refs);
        let copies = holder.expanded().expect("within 64 MiB");
        let items = copies.get("refs").and_then(Value::as_list).expect("refs");
        assert_eq!(items.len(), 200);
        assert!(items.iter().all(|i| i.as_object().is_some()));
    }

    /// More objects side by side than copies may nest deep, each a
    /// member of one object, and items of a list: each copy ends before
    /// the next starts, and none is too deep. One more level than
    /// `MAX_DEPTH`, one inside the other, is.
    #[test]
    fn objects_side_by_side_are_not_deep() {
        let n = usize::try_from(MAX_DEPTH).expect("small") + 10;
        let mut wide = DynObject::new("Wide");
        for i in 0..n {
            wide.set(format!("m{i}"), DynObject::new("Leaf"));
        }
        let items = (0..n).map(|_| DynObject::new("Leaf").into()).collect();
        wide.set("items", Value::List(items));
        let index = wide.index();
        let mut x = Expander::new(&index, usize::MAX / 64);
        let copy = x.object(&wide).expect("side by side");
        assert_eq!(copy.members().count(), n + 1);
        assert_eq!(x.depth, 0);
        let mut deep = DynObject::new("Leaf");
        for _ in 0..MAX_DEPTH {
            deep = DynObject::new("Node").with("in", deep);
        }
        let index = deep.index();
        let e = Expander::new(&index, usize::MAX / 64)
            .object(&deep)
            .expect_err("too deep");
        assert_eq!(e.kind(), ErrorKind::LimitExceeded, "{e}");
    }

    /// Copies are charged their objects, their members' names and values,
    /// to the byte: what is allowed, and not a byte more.
    #[test]
    fn copies_are_charged_to_the_byte() {
        let o = DynObject::new("Abc").with("xy", 1_i32);
        let index = o.index();
        let cost = size_of::<DynObject>()
            + "Abc".len()
            + size_of::<(String, Value)>()
            + "xy".len()
            + size_of::<Value>();
        let copy = |most: usize| {
            let mut x = Expander::new(&index, 0);
            x.most = most;
            x.object(&o).map(|_| x.spent)
        };
        assert_eq!(copy(cost).expect("within"), cost);
        let e = copy(cost - 1).expect_err("a byte more");
        assert_eq!(e.kind(), ErrorKind::LimitExceeded, "{e}");
        assert_eq!(
            e.to_string(),
            "references expand to copies too large: read the value as it is"
        );
    }
}
