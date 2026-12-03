//! Objects referred to more than once: [`ObjectRef`], [`ObjectIndex`], and
//! copies for typed models.

use core::fmt;
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use super::decode::{object_weight, weight};
use super::value::{DynObject, Value};
use crate::core::error::{Error, Result};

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
/// ```no_run
/// # fn main() -> rhizoid_io::Result<()> {
/// let file = rhizoid_io::File::open("geometry.root")?;
/// let geometry = file.get_dyn("Geometry")?;
/// let index = geometry.index();
/// let top = index.resolve(geometry.member("fMasterVolume")?);
/// println!("{:?}", top.map(|v| v.str("fName")));
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug, Default)]
pub struct ObjectIndex<'v> {
    by_id: HashMap<u32, &'v DynObject>,
}

enum Item<'v> {
    Object(&'v DynObject),
    Value(&'v Value),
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
                        self.by_id.entry(id).or_insert(o);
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

    /// The object of id `id`.
    pub fn get(&self, id: u32) -> Option<&'v DynObject> {
        self.by_id.get(&id).copied()
    }

    /// The object a value is, or refers to; `None` for other values and
    /// for references to objects not in the index.
    pub fn resolve(&self, value: &'v Value) -> Option<&'v DynObject> {
        match value {
            Value::Object(o) => Some(o),
            Value::Ref(r) => self.get(r.id),
            _ => None,
        }
    }

    /// How many objects have an id.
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
    /// referred to, as a typed model holds it.
    ///
    /// # Errors
    ///
    /// `Unsupported` for a reference to an object that contains it (a
    /// cycle, which copies cannot hold); `LimitExceeded` if the copies take
    /// more than 64 MiB, and 64 bytes for each byte of the object.
    pub fn expanded(&self) -> Result<Cow<'_, DynObject>> {
        if !object_refers(self) {
            return Ok(Cow::Borrowed(self));
        }
        let index = self.index();
        let mut x = Expander::new(&index, object_weight(self).bytes);
        Ok(Cow::Owned(x.object(self)?))
    }
}

impl Value {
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

/// [`Value::expanded`], by value.
pub(crate) fn into_expanded(value: Value) -> Result<Value> {
    if refers(&value) {
        Ok(value.expanded()?.into_owned())
    } else {
        Ok(value)
    }
}

/// Whether a value holds a reference.
pub(crate) fn refers(v: &Value) -> bool {
    match v {
        Value::Ref(_) => true,
        Value::Object(o) => object_refers(o),
        Value::List(items) => items.iter().any(refers),
        _ => false,
    }
}

fn object_refers(o: &DynObject) -> bool {
    super::deeper(|| {
        o.bases().iter().any(object_refers) || o.own_members().iter().any(|(_, v)| refers(v))
    })
}

/// Copies objects in place of references.
struct Expander<'i, 'v> {
    index: &'i ObjectIndex<'v>,
    /// The ids of the objects being copied, outermost first.
    open: Vec<u32>,
    spent: usize,
    most: usize,
}

impl<'i, 'v> Expander<'i, 'v> {
    fn new(index: &'i ObjectIndex<'v>, bytes: usize) -> Self {
        Self {
            index,
            open: Vec::new(),
            spent: 0,
            most: EXPANDED.saturating_add(bytes.saturating_mul(EXPANDED_PER_BYTE)),
        }
    }

    fn object(&mut self, o: &DynObject) -> Result<DynObject> {
        super::deeper(|| {
            if let Some(id) = o.id() {
                if self.open.contains(&id) {
                    return Err(Error::unsupported(format!(
                        "an object of class {} refers to one that contains it (#{id}): \
                         read it as a `DynObject`",
                        o.class()
                    )));
                }
                self.open.push(id);
            }
            self.spend(size_of::<DynObject>() + o.class().len())?;
            let mut out = o.clone_shallow();
            for b in o.bases() {
                out.push_base(self.object(b)?);
            }
            for (name, v) in o.own_members() {
                self.spend(size_of::<(String, Value)>() + name.len())?;
                out.push_member(name.clone(), self.value(v)?);
            }
            if o.id().is_some() {
                self.open.pop();
            }
            Ok(out)
        })
    }

    fn value(&mut self, v: &Value) -> Result<Value> {
        Ok(match v {
            Value::Ref(r) => {
                let target = self.index.get(r.id).ok_or_else(|| {
                    Error::not_found(format!("a reference to an object not in the value ({r})"))
                })?;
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
