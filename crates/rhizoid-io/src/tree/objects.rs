//! Reading split branches whole: the objects of a split object branch, and
//! the lists of objects of a split collection, assembled from their
//! sub-branches. Typed rows of user classes read through this.

use core::cell::Cell;
use core::ops::Range;
use std::collections::HashMap;

use super::{Branch, Tree};
use crate::columnar::{Column, Interpretation};
use crate::core::error::{Error, ErrorKind, Result};
use crate::streamer::{self, DynObject, ElementKind, StreamerInfo, StreamerSet, Value};

/// The prefix of a column a typed row reads as objects.
pub(crate) const OBJECTS: &str = "@objects:";

/// `kIsOnHeap | kNotDeleted`: split branches do not store them in `fBits`;
/// ROOT sets them again when it reads, and so do we.
const HEAP_BITS: i64 = 0x0300_0000;

/// A member value as read, `fBits` (`kBits`, type 15) with the heap bits.
fn restored(type_code: i32, v: Value) -> Value {
    match (type_code, v.as_i64()) {
        (15, Some(bits)) => Value::U32(u32::try_from(bits | HEAP_BITS).unwrap_or(0)),
        _ => v,
    }
}

fn unsupported(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::Unsupported, message)
}

/// Counts `n` times `bytes` of the objects made, of those the read may
/// still make: each has copies of the names its class is described with.
fn spend(left: &Cell<u64>, n: usize, bytes: usize) -> Result<()> {
    let all = u64::try_from(n.saturating_mul(bytes)).unwrap_or(u64::MAX);
    left.set(left.get().checked_sub(all).ok_or_else(|| {
        Error::new(
            ErrorKind::LimitExceeded,
            "the objects take more than the limits allow: read fewer entries at a time",
        )
    })?);
    Ok(())
}

/// What an object takes, besides its members.
fn object_bytes(class: &str) -> usize {
    size_of::<DynObject>() + class.len()
}

/// What a member takes, besides its value.
fn member_bytes(name: &str) -> usize {
    size_of::<(String, Value)>() + name.len()
}

/// One value of a column.
fn value_at(column: &Column, i: usize) -> Value {
    match column {
        Column::Values(a) => a.get(i).unwrap_or(Value::Null),
        Column::Fixed { len, values } => {
            Value::Array(crate::ntuple::slice(values, i * len..(i + 1) * len))
        }
        Column::Jagged { offsets, values } => {
            let r = offsets.get(i).copied().unwrap_or(0)..offsets.get(i + 1).copied().unwrap_or(0);
            Value::Array(crate::ntuple::slice(values, r))
        }
        Column::Strings(s) => s.get(i).cloned().map_or(Value::Null, Value::String),
        Column::Objects(v) => v.get(i).cloned().unwrap_or(Value::Null),
    }
}

/// How many values a collection member's column holds for an entry.
fn held(column: &Column, entry: usize) -> Option<usize> {
    let Column::Jagged { offsets, .. } = column else {
        return None;
    };
    let (first, end) = (offsets.get(entry)?, offsets.get(entry + 1)?);
    Some(end.saturating_sub(*first))
}

/// Element `k` of entry `i` of a collection member's column: `n` elements
/// in that entry, each a scalar (`scalar`) or an array.
fn item_at(column: &Column, entry: usize, k: usize, n: usize, scalar: bool) -> Value {
    let Column::Jagged { offsets, values } = column else {
        return Value::Null;
    };
    let (first, end) = (
        offsets.get(entry).copied().unwrap_or(0),
        offsets.get(entry + 1).copied().unwrap_or(0),
    );
    let width = (end - first).checked_div(n).unwrap_or(0);
    let start = first + k * width;
    if scalar && width == 1 {
        values.get(start).unwrap_or(Value::Null)
    } else {
        Value::Array(crate::ntuple::slice(values, start..start + width))
    }
}

impl Tree {
    /// The branch a typed row's object field reads: `name`, or `name.`.
    fn objects_branch(&self, name: &str) -> Result<&Branch> {
        self.get_branch(name)
            .or_else(|| self.get_branch(&format!("{name}.")))
            .ok_or_else(|| {
                Error::new(
                    ErrorKind::NotFound,
                    format!("tree `{}` has no branch `{name}`", self.inner.path),
                )
            })
    }

    /// How a column read as objects reads.
    pub(crate) fn objects_interpretation(&self, name: &str) -> Result<Interpretation> {
        let b = self.objects_branch(name)?;
        match &b.element {
            Some(e) if e.kind == 4 => Ok(Interpretation::Objects {
                class: e.class_name.clone(),
            }),
            Some(e) if b.is_group() => Ok(Interpretation::Objects {
                class: e.class_name.clone(),
            }),
            _ => b.interpretation().cloned(),
        }
    }

    /// Reads a column as objects: a split object or collection assembled,
    /// any other branch as it reads.
    pub(crate) fn read_objects(&self, name: &str, runs: &[Range<u64>]) -> Result<Column> {
        let b = self.objects_branch(name)?;
        let set = self.file.streamer_set()?;
        let left = Cell::new(self.file.read_budget());
        match &b.element {
            Some(e) if e.kind == 4 => Ok(Column::Objects(self.collection(b, runs, &set, &left)?)),
            Some(_) if b.is_group() => Ok(Column::Objects(
                self.assemble(b, runs, &set, &left)?
                    .into_iter()
                    .map(|o| Value::Object(Box::new(o)))
                    .collect(),
            )),
            _ => self.read_runs(b, runs),
        }
    }

    /// The class a node of a split object stands for, and its version.
    fn node_class(b: &Branch, set: &StreamerSet) -> Result<(String, i16)> {
        let e = b
            .element
            .as_ref()
            .ok_or_else(|| unsupported("not a split branch"))?;
        let class = match e.kind {
            // A base part or an embedded object: named by the owner's element.
            1 | 2 => {
                let owner = info(set, &e.class_name, e.class_version)?;
                let el = usize::try_from(e.id)
                    .ok()
                    .and_then(|i| owner.elements().get(i))
                    .ok_or_else(|| {
                        unsupported(format!("no member {} in {}", e.id, e.class_name))
                    })?;
                if e.kind == 1 {
                    el.name().to_owned()
                } else {
                    el.class_name().to_owned()
                }
            }
            _ => e.class_name.clone(),
        };
        let version = set
            .latest(&class)
            .map_or(0, |i| i16::try_from(i.class_version()).unwrap_or(0));
        Ok((class, version))
    }

    /// The member a sub-branch holds: its name and type code.
    fn member(b: &Branch, set: &StreamerSet) -> Result<(String, i32)> {
        let e = b
            .element
            .as_ref()
            .ok_or_else(|| unsupported("not a split branch"))?;
        let owner = info(set, &e.class_name, e.class_version)?;
        usize::try_from(e.id)
            .ok()
            .and_then(|i| owner.elements().get(i))
            .map(|el| (el.name().to_owned(), el.type_code()))
            .ok_or_else(|| unsupported(format!("no member {} in {}", e.id, e.class_name)))
    }

    /// The objects of a split object branch (or of a node of one).
    fn assemble(
        &self,
        b: &Branch,
        runs: &[Range<u64>],
        set: &StreamerSet,
        left: &Cell<u64>,
    ) -> Result<Vec<DynObject>> {
        let n = usize::try_from(runs.iter().map(|r| r.end - r.start).sum::<u64>())
            .map_err(|_| Error::malformed("too many entries"))?;
        let (class, version) = Self::node_class(b, set)?;
        // Made once a member has been read: the number of entries is the
        // tree's claim, which its baskets bear out.
        let mut out: Vec<DynObject> = Vec::new();
        let make = |out: &mut Vec<DynObject>| -> Result<()> {
            spend(left, n, object_bytes(&class))?;
            out.extend((0..n).map(|_| DynObject::with_version(&*class, version)));
            Ok(())
        };
        for c in &b.branches {
            let kind = c.element.as_ref().map_or(0, |e| e.kind);
            if c.is_group() {
                let parts = self.assemble(c, runs, set, left)?;
                let (name, _) = Self::member(c, set)?;
                if out.is_empty() {
                    make(&mut out)?;
                }
                spend(left, n, member_bytes(&name))?;
                for (o, part) in out.iter_mut().zip(parts) {
                    if kind == 1 {
                        o.push_base(part);
                    } else {
                        o.push_member(name.clone(), Value::Object(Box::new(part)));
                    }
                }
            } else {
                let column = self.read_runs(c, runs)?;
                let (name, code) = Self::member(c, set)?;
                if out.is_empty() {
                    make(&mut out)?;
                }
                spend(left, n, member_bytes(&name))?;
                for (i, o) in out.iter_mut().enumerate() {
                    o.push_member(name.clone(), restored(code, value_at(&column, i)));
                }
            }
        }
        if out.is_empty() {
            self.bound(n)?;
            make(&mut out)?;
        }
        Ok(out)
    }

    /// Refuses more objects than the read limits allow, where nothing read
    /// bears their number out.
    fn bound(&self, objects: usize) -> Result<()> {
        let bytes = u64::try_from(objects.saturating_mul(size_of::<DynObject>()));
        if bytes.unwrap_or(u64::MAX) > self.file.max_object_bytes() {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                format!("{objects} objects without members"),
            ));
        }
        Ok(())
    }

    /// The lists of objects of a split collection.
    fn collection(
        &self,
        b: &Branch,
        runs: &[Range<u64>],
        set: &StreamerSet,
        left: &Cell<u64>,
    ) -> Result<Vec<Value>> {
        let e = b
            .element
            .as_ref()
            .ok_or_else(|| unsupported("not a split branch"))?;
        let item = info(set, &e.clones_name, 0)
            .map_err(|_| unsupported(format!("no description of {}", e.clones_name)))?;
        let counts = self.read_runs(b, runs)?;
        let mut members = Vec::new();
        for c in &b.branches {
            if c.is_group() || !c.branches.is_empty() {
                return Err(unsupported(format!(
                    "`{}`: collections of objects with split members cannot be read whole yet",
                    b.name
                )));
            }
            let ce = c
                .element
                .as_ref()
                .ok_or_else(|| unsupported("not a split branch"))?;
            let (name, code) = Self::member(c, set)?;
            let scalar = info(set, &ce.class_name, ce.class_version)?
                .elements()
                .iter()
                .find(|el| el.name() == name)
                .is_some_and(|el| matches!(el.kind(), ElementKind::Scalar(_)));
            members.push((
                ce.class_name.clone(),
                name,
                scalar,
                code,
                self.read_runs(c, runs)?,
            ));
        }
        let entries = counts.len();
        let mut out = Vec::with_capacity(entries);
        let mut unconfirmed = 0_usize;
        for i in 0..entries {
            let n = usize::try_from(value_at(&counts, i).as_i64().unwrap_or(0)).unwrap_or(0);
            // The count is the file's claim: its members' values bear it out.
            match members.iter().filter_map(|m| held(&m.4, i)).max() {
                Some(most) if n > most => {
                    return Err(Error::malformed(format!(
                        "`{}`: {n} objects, {most} values of their members",
                        b.name
                    )));
                }
                Some(_) => {}
                None => {
                    unconfirmed = unconfirmed.saturating_add(n);
                    self.bound(unconfirmed)?;
                }
            }
            // A count from the file: a hint, not a promise.
            let mut items = Vec::with_capacity(n.min(1024));
            for k in 0..n {
                let values: HashMap<(&str, &str), Value> = members
                    .iter()
                    .map(|(owner, name, scalar, code, col)| {
                        let v = restored(*code, item_at(col, i, k, n, *scalar));
                        ((owner.as_str(), name.as_str()), v)
                    })
                    .collect();
                let o = build(&item, set, &values, 0, &mut { MAX_PARTS }, left)?;
                items.push(Value::Object(Box::new(o)));
            }
            out.push(Value::List(items));
        }
        Ok(out)
    }
}

/// How deep bases nest, and how many an object has, at most.
const MAX_BASES: usize = 64;
const MAX_PARTS: usize = 4096;

/// A class's description: `version`, else the newest.
fn info(set: &StreamerSet, class: &str, version: i32) -> Result<std::sync::Arc<StreamerInfo>> {
    set.get(class, version)
        .or_else(|| set.latest(class))
        .cloned()
        .ok_or_else(|| unsupported(format!("no description of class {class}")))
}

/// An object of `info`'s class from member values keyed by owner class and
/// name, its bases built the same way.
fn build(
    info: &StreamerInfo,
    set: &StreamerSet,
    values: &HashMap<(&str, &str), Value>,
    depth: usize,
    parts: &mut usize,
    left: &Cell<u64>,
) -> Result<DynObject> {
    // The class descriptions are the file's: a class may be its own base.
    if depth > MAX_BASES || *parts == 0 {
        return Err(Error::new(
            ErrorKind::LimitExceeded,
            format!("too many bases of class {}", info.class_name()),
        ));
    }
    *parts -= 1;
    spend(left, 1, object_bytes(info.class_name()))?;
    let mut o = DynObject::with_version(
        info.class_name(),
        i16::try_from(info.class_version()).unwrap_or(0),
    );
    for el in info.elements() {
        if let ElementKind::Base { .. } = el.kind() {
            if let Some(base) = set.latest(el.name()) {
                o.push_base(build(base, set, values, depth + 1, parts, left)?);
            }
        } else if let Some(v) = values.get(&(info.class_name(), el.name())) {
            let taken = member_bytes(el.name()) + streamer::weight(v).bytes;
            spend(left, 1, taken)?;
            o.push_member(el.name(), v.clone());
        }
    }
    Ok(o)
}

/// An object of a generated class, for the fuzz targets.
#[cfg(feature = "_fuzz")]
pub(crate) fn fuzz_build(set: &StreamerSet, class: &str, budget: u64) {
    let Some(info) = set.latest(class) else {
        return;
    };
    let names: Vec<(String, String)> = set
        .iter()
        .flat_map(|i| i.elements().iter().map(|e| (i.class_name(), e.name())))
        .map(|(c, n)| (c.to_owned(), n.to_owned()))
        .collect();
    let values = names
        .iter()
        .map(|(c, n)| ((c.as_str(), n.as_str()), Value::I32(1)))
        .collect();
    let left = Cell::new(budget);
    if let Ok(o) = build(info, set, &values, 0, &mut { MAX_PARTS }, &left) {
        let takes = streamer::weight(&Value::Object(Box::new(o))).bytes;
        let most = usize::try_from(budget).unwrap_or(0) + (1 << 16);
        assert!(takes <= most, "an object of {takes} bytes");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::streamer::{StreamerElement, StreamerInfo};

    /// Classes that are their own bases, at once or through others, are
    /// refused.
    #[test]
    fn classes_that_are_their_own_bases_end() {
        let class = |name: &str, base: &str| {
            let elements = vec![StreamerElement::new_base(base, 1, "")];
            StreamerInfo::new_class(9, name, 1, elements, |_, _| None)
        };
        let set = StreamerSet::new(vec![
            class("A", "B"),
            class("B", "A"),
            class("C", "C"),
            class("D", "E"),
            class("E", "missing"),
        ]);
        let read = |name: &str| {
            let info = set.latest(name).expect("described").clone();
            let left = Cell::new(u64::MAX);
            build(&info, &set, &HashMap::new(), 0, &mut { MAX_PARTS }, &left)
        };
        for name in ["A", "C"] {
            let e = read(name).expect_err("no end");
            assert_eq!(e.kind(), ErrorKind::LimitExceeded, "{name}: {e}");
        }
        assert!(read("D").expect("a base").base("E").is_some());
        // As many bases, one of the other, as allowed, and one more.
        let chain = |n: usize| {
            let classes = (0..n).map(|i| class(&format!("N{i}"), &format!("N{}", i + 1)));
            let last = StreamerInfo::new_class(9, &format!("N{n}"), 1, Vec::new(), |_, _| None);
            let set = StreamerSet::new(classes.chain([last]).collect());
            let info = set.latest("N0").expect("described").clone();
            let left = Cell::new(u64::MAX);
            build(&info, &set, &HashMap::new(), 0, &mut { MAX_PARTS }, &left)
        };
        assert!(chain(MAX_BASES).is_ok());
        assert!(chain(MAX_BASES + 1).is_err());
        // Two bases each, 40 deep: more parts than any class has.
        let wide = (0..40).map(|i| {
            let base = StreamerElement::new_base(&format!("W{}", i + 1), 1, "");
            StreamerInfo::new_class(9, &format!("W{i}"), 1, vec![base.clone(), base], |_, _| {
                None
            })
        });
        let set = StreamerSet::new(wide.collect());
        let info = set.latest("W0").expect("described").clone();
        let left = Cell::new(u64::MAX);
        let e = build(&info, &set, &HashMap::new(), 0, &mut { MAX_PARTS }, &left);
        assert_eq!(e.expect_err("too many").kind(), ErrorKind::LimitExceeded);
        // What they took was counted.
        let taken = usize::try_from(u64::MAX - left.get()).expect("some");
        assert!(taken >= MAX_PARTS * size_of::<DynObject>(), "{taken}");
    }

    /// Objects nothing bears out are as many as the limits allow; a branch
    /// that is not a split object reads as it is.
    #[test]
    fn objects_without_members_are_bounded() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/root_user_tree.root"
        );
        let most = 1000 * size_of::<DynObject>();
        let limits = crate::ReadLimits::default();
        let limits = limits.max_object_bytes(u64::try_from(most).expect("small"));
        let options = crate::ReadOptions::default().limits(limits);
        let tree = crate::File::open_with(path, options)
            .expect("open")
            .tree("t");
        let tree = tree.expect("tree");
        assert!(tree.bound(1000).is_ok());
        let e = tree.bound(1001).expect_err("one more");
        assert_eq!(e.kind(), ErrorKind::LimitExceeded);
        let runs = std::slice::from_ref(&(1..3));
        let read = tree.read_objects("event.fRun", runs).expect("a member");
        assert_eq!(read, tree.read("event.fRun", 1..3).expect("read"));
    }

    /// Objects and their members count against the read's budget.
    #[test]
    fn objects_stay_within_the_budget() {
        let elements = vec![StreamerElement::new_tstring("fText")];
        let info = StreamerInfo::new_class(9, "Class", 1, elements, |_, _| None);
        let set = StreamerSet::new(vec![info.clone()]);
        let text = Value::String("x".repeat(100));
        let values = HashMap::from([(("Class", "fText"), text)]);
        let within = |budget: u64| {
            let left = Cell::new(budget);
            build(&info, &set, &values, 0, &mut { MAX_PARTS }, &left).map(|_| left.get())
        };
        let takes = 1_000_000 - within(1_000_000).expect("enough");
        let object = size_of::<DynObject>() + "Class".len();
        let member = size_of::<(String, Value)>() + "fText".len();
        let text = size_of::<Value>() + 100;
        assert_eq!(takes, u64::try_from(object + member + text).expect("small"));
        assert_eq!(within(takes).expect("just enough"), 0);
        let e = within(takes - 1).expect_err("one byte short");
        assert_eq!(e.kind(), ErrorKind::LimitExceeded);
    }
}
