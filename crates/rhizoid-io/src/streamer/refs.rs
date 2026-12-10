//! Objects referred to more than once: [`ObjectRef`], [`ObjectIndex`], and
//! copies for typed models.

use core::fmt;
use core::ptr;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::decode::{MAX_DEPTH, object_weight, weight};
use super::deeper;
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
        let named = named_ids(Item::Object(self));
        let mut out = self.clone();
        let mut ids = Renumbered::new(&named);
        ids.object(&mut out);
        ids.refs_in_object(&mut out);
        out
    }
}

impl Value {
    /// A copy whose ids are those of a canonical read; see
    /// [`DynObject::with_canonical_ids`].
    #[must_use]
    pub fn with_canonical_ids(&self) -> Value {
        let named = named_ids(Item::Value(self));
        let mut out = self.clone();
        let mut ids = Renumbered::new(&named);
        ids.value(&mut out);
        ids.refs(&mut out);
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

/// Ids given anew, in the order objects come.
struct Renumbered<'n> {
    named: &'n HashSet<u32>,
    new: HashMap<u32, u32>,
    next: u32,
}

impl<'n> Renumbered<'n> {
    fn new(named: &'n HashSet<u32>) -> Self {
        Self {
            named,
            new: HashMap::new(),
            next: 0,
        }
    }

    /// Gives the objects their new ids, or none.
    fn object(&mut self, o: &mut DynObject) {
        let id = o.id().filter(|id| self.named.contains(id)).map(|id| {
            *self.new.entry(id).or_insert_with(|| {
                self.next += 1;
                self.next - 1
            })
        });
        o.set_id(id);
        deeper(|| {
            for b in o.bases_mut() {
                self.object(b);
            }
            for (_, v) in o.members_mut() {
                self.value(v);
            }
        });
    }

    fn value(&mut self, v: &mut Value) {
        match v {
            Value::Object(o) => self.object(o),
            Value::List(items) => deeper(|| items.iter_mut().for_each(|i| self.value(i))),
            _ => {}
        }
    }

    /// Makes the references name the new ids.
    fn refs_in_object(&self, o: &mut DynObject) {
        deeper(|| {
            for b in o.bases_mut() {
                self.refs_in_object(b);
            }
            for (_, v) in o.members_mut() {
                self.refs(v);
            }
        });
    }

    fn refs(&self, v: &mut Value) {
        match v {
            Value::Ref(r) => {
                if let Some(&id) = self.new.get(&r.id) {
                    r.id = id;
                }
            }
            Value::Object(o) => self.refs_in_object(o),
            Value::List(items) => deeper(|| items.iter_mut().for_each(|i| self.refs(i))),
            _ => {}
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

    fn object(&mut self, o: &DynObject) -> Result<DynObject> {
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
        let out = deeper(|| self.parts(o));
        self.depth -= 1;
        self.open.remove(&at);
        out
    }

    fn parts(&mut self, o: &DynObject) -> Result<DynObject> {
        let mut out = o.clone_shallow();
        out.set_id(None);
        for b in o.bases() {
            out.push_base(self.object(b)?);
        }
        for (name, v) in o.own_members() {
            self.spend(size_of::<(String, Value)>() + name.len())?;
            out.push_member(name.clone(), self.value(v)?);
        }
        Ok(out)
    }

    fn value(&mut self, v: &Value) -> Result<Value> {
        Ok(match v {
            Value::Ref(r) => {
                let target = self.index.object(v).map_err(|e| {
                    if e.kind() == crate::ErrorKind::NotFound {
                        unresolved(r.id, None, r.class())
                    } else {
                        e
                    }
                })?;
                if self.cycles_null && self.open.contains(&(ptr::from_ref(target) as usize)) {
                    return Ok(Value::Null);
                }
                Value::Object(Box::new(self.object(target)?))
            }
            Value::Object(o) => Value::Object(Box::new(self.object(o)?)),
            Value::List(items) => {
                let mut out = Vec::with_capacity(items.len());
                for i in items {
                    out.push(self.value(i)?);
                }
                Value::List(out)
            }
            other => {
                self.spend(weight(other).bytes)?;
                other.clone()
            }
        })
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
