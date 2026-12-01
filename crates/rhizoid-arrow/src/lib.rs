//! Apache Arrow for **rhizoid**: `TTree` columns as Arrow arrays and
//! record batches, to hand to query engines, data-frame libraries, Parquet
//! writers or Python.
//!
//! | rhizoid [`Column`] | Arrow |
//! |---|---|
//! | `Values` | `Boolean`, `Int8`…`UInt64`, `Float32`, `Float64` |
//! | `Fixed` (`x[3]`) | `FixedSizeList` |
//! | `Jagged` (`x[n]`, `vector<T>`) | `List` (`LargeList` beyond 2³¹ values) |
//! | `Strings` | `Utf8` |
//! | `Objects` | inferred from the values: `Struct` for objects (without their `TObject` part), `List` for collections, `Struct` of `_0`, `_1`, … for tuples, pairs and map entries, a dense `Union` for variants, `Binary` for members kept undecoded |
//!
//! ```
//! use rhizoid_arrow::TreeExt;
//! use rhizoid_io::read::BatchSize;
//! # let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rhizoid-io/tests/data/uproot_trees.root");
//!
//! let file = rhizoid_io::File::open(path)?;
//! let tree = file.tree("events")?;
//! for batch in tree.record_batches(["f32", "jet_pt"], BatchSize::Cluster)? {
//!     let batch: arrow_array::RecordBatch = batch?;      // one per cluster
//!     assert_eq!(batch.num_columns(), 2);
//! }
//! # Ok::<(), rhizoid_io::Error>(())
//! ```
//!
//! Versioned with `arrow`: this release uses `arrow-array` 60.

use std::sync::Arc;

use arrow_array::types::{
    Float32Type, Float64Type, Int8Type, Int16Type, Int32Type, Int64Type, UInt8Type, UInt16Type,
    UInt32Type, UInt64Type,
};
use arrow_array::{
    Array as _, ArrayRef, BinaryArray, BooleanArray, FixedSizeListArray, LargeListArray, ListArray,
    NullArray, PrimitiveArray, RecordBatch, StringArray, StructArray, UnionArray,
};
use arrow_buffer::{NullBuffer, OffsetBuffer, ScalarBuffer};
use arrow_schema::{Field, Fields, Schema, UnionFields};
use rhizoid_io::columnar::Batch;
use rhizoid_io::columnar::Scalar;
use rhizoid_io::columnar::Scalars;
use rhizoid_io::columnar::{Column, FieldType, Record};
use rhizoid_io::read::{BatchSize, ChainOf, ChainReader, Part, Projection, Reader, SyncReadable};
use rhizoid_io::{DynObject, Error, ErrorKind, RNTuple, Result, Tree, Value};

#[cold]
fn arrow_error(e: &arrow_schema::ArrowError) -> Error {
    Error::custom(format!("arrow: {e}"))
}

#[cold]
fn unsupported(what: impl Into<String>) -> Error {
    Error::new(ErrorKind::Unsupported, what.into())
}

/// A rhizoid array as an Arrow array.
fn array_to_arrow(a: &Scalars) -> ArrayRef {
    match a {
        Scalars::Bool(v) => Arc::new(BooleanArray::from(v.clone())),
        Scalars::I8(v) => Arc::new(PrimitiveArray::<Int8Type>::from(v.clone())),
        Scalars::U8(v) => Arc::new(PrimitiveArray::<UInt8Type>::from(v.clone())),
        Scalars::I16(v) => Arc::new(PrimitiveArray::<Int16Type>::from(v.clone())),
        Scalars::U16(v) => Arc::new(PrimitiveArray::<UInt16Type>::from(v.clone())),
        Scalars::I32(v) => Arc::new(PrimitiveArray::<Int32Type>::from(v.clone())),
        Scalars::U32(v) => Arc::new(PrimitiveArray::<UInt32Type>::from(v.clone())),
        Scalars::I64(v) => Arc::new(PrimitiveArray::<Int64Type>::from(v.clone())),
        Scalars::U64(v) => Arc::new(PrimitiveArray::<UInt64Type>::from(v.clone())),
        Scalars::F32(v) => Arc::new(PrimitiveArray::<Float32Type>::from(v.clone())),
        Scalars::F64(v) => Arc::new(PrimitiveArray::<Float64Type>::from(v.clone())),
        _ => Arc::new(NullArray::new(a.len())),
    }
}

/// A list array over `values` with these offsets (`List`, or `LargeList`
/// when they do not fit `i32`).
fn list(offsets: &[usize], values: ArrayRef, nulls: Option<NullBuffer>) -> Result<ArrayRef> {
    let field = Arc::new(Field::new("item", values.data_type().clone(), true));
    if let Ok(small) = offsets
        .iter()
        .map(|&o| i32::try_from(o))
        .collect::<core::result::Result<Vec<i32>, _>>()
    {
        let offsets = OffsetBuffer::new(ScalarBuffer::from(small));
        return Ok(Arc::new(
            ListArray::try_new(field, offsets, values, nulls).map_err(|e| arrow_error(&e))?,
        ));
    }
    let large = offsets
        .iter()
        .map(|&o| i64::try_from(o))
        .collect::<core::result::Result<Vec<i64>, _>>()
        .map_err(|_| unsupported("more than 2^63 values"))?;
    let offsets = OffsetBuffer::new(ScalarBuffer::from(large));
    Ok(Arc::new(
        LargeListArray::try_new(field, offsets, values, nulls).map_err(|e| arrow_error(&e))?,
    ))
}

/// A column as an Arrow array, one element per entry: a list of anything as
/// a list, a record as a struct (its base classes' fields among its own),
/// a variant as a dense union.
///
/// # Errors
///
/// `Unsupported` for decoded objects whose values do not share one Arrow
/// type (maps with keys and values of different types, undecoded members).
pub fn to_arrow(column: &Column) -> Result<ArrayRef> {
    let fixed = |len: usize, values: ArrayRef| -> Result<ArrayRef> {
        let field = Arc::new(Field::new("item", values.data_type().clone(), false));
        let size = i32::try_from(len).map_err(|_| unsupported("fixed arrays longer than 2^31"))?;
        Ok(Arc::new(
            FixedSizeListArray::try_new(field, size, values, None).map_err(|e| arrow_error(&e))?,
        ))
    };
    match column {
        Column::Values(a) => Ok(array_to_arrow(a)),
        Column::Fixed { len, values } => fixed(*len, array_to_arrow(values)),
        Column::Jagged { offsets, values } => list(offsets, array_to_arrow(values), None),
        Column::Strings(s) => Ok(Arc::new(StringArray::from_iter_values(s.iter()))),
        Column::Objects(v) => values_to_arrow(v),
        Column::List { offsets, items } => list(offsets, to_arrow(items)?, None),
        Column::Array { len, items } => fixed(*len, to_arrow(items)?),
        Column::Struct { len, fields, .. } => record_to_arrow(*len, fields),
        Column::Union { tags, alternatives } => variant_to_arrow(tags, alternatives),
        _ => Err(unsupported("this kind of column")),
    }
}

/// The fields of a record, those of its base classes among them but for
/// the `TObject` part (as uproot does).
fn flattened<'c>(fields: &'c [(String, Column)], out: &mut Vec<(&'c str, &'c Column)>) {
    for (field, column) in fields {
        match column {
            Column::Struct { name, .. } if field.starts_with(":_") && name == "TObject" => {}
            Column::Struct { fields, .. } if field.starts_with(":_") => flattened(fields, out),
            column => out.push((field, column)),
        }
    }
}

/// Records, as a struct array.
fn record_to_arrow(len: usize, fields: &[(String, Column)]) -> Result<ArrayRef> {
    let mut all = Vec::new();
    flattened(fields, &mut all);
    if all.is_empty() {
        return Ok(Arc::new(StructArray::new_empty_fields(len, None)));
    }
    let arrays: Vec<ArrayRef> = all
        .iter()
        .map(|(_, column)| to_arrow(column))
        .collect::<Result<_>>()?;
    let fields: Vec<Field> = all
        .iter()
        .zip(&arrays)
        .map(|((name, _), array)| Field::new(*name, array.data_type().clone(), true))
        .collect();
    Ok(Arc::new(
        StructArray::try_new(Fields::from(fields), arrays, None).map_err(|e| arrow_error(&e))?,
    ))
}

/// Variants, as a dense union with a child for each alternative (`_0`,
/// `_1`, …), and one of nulls for the entries that hold nothing.
fn variant_to_arrow(tags: &[u32], alternatives: &[Column]) -> Result<ArrayRef> {
    let mut children: Vec<ArrayRef> = alternatives.iter().map(to_arrow).collect::<Result<_>>()?;
    let mut names: Vec<String> = (0..children.len()).map(|i| format!("_{i}")).collect();
    let empty = tags.iter().filter(|&&tag| tag == 0).count();
    let nothing = children.len();
    if empty > 0 {
        children.push(Arc::new(NullArray::new(empty)));
        names.push("null".to_owned());
    }
    let mut next = vec![0i32; children.len()];
    let (mut ids, mut offsets) = (Vec::new(), Vec::new());
    for &tag in tags {
        let child = match tag.checked_sub(1) {
            Some(alternative) => usize::try_from(alternative).unwrap_or(usize::MAX),
            None => nothing,
        };
        let at = next
            .get_mut(child)
            .ok_or_else(|| unsupported("a variant of no alternative"))?;
        ids.push(i8::try_from(child).map_err(|_| unsupported("a union of more than 127 kinds"))?);
        offsets.push(*at);
        *at = at
            .checked_add(1)
            .ok_or_else(|| unsupported("a union child of more than 2^31 values"))?;
    }
    let fields = UnionFields::try_new(
        (0..children.len()).map(|i| i8::try_from(i).unwrap_or(i8::MAX)),
        names
            .iter()
            .zip(&children)
            .map(|(name, child)| Field::new(name, child.data_type().clone(), true)),
    )
    .map_err(|e| arrow_error(&e))?;
    Ok(Arc::new(
        UnionArray::try_new(fields, ids.into(), Some(offsets.into()), children)
            .map_err(|e| arrow_error(&e))?,
    ))
}

/// The members of an object, flattened through its bases, leaving out the
/// `TObject` part (as uproot does).
fn members(o: &DynObject, out: &mut Vec<(String, Value)>) {
    for b in o.bases().iter().filter(|b| b.class() != "TObject") {
        members(b, out);
    }
    out.extend(o.members().map(|(n, v)| (n.to_owned(), v.clone())));
}

macro_rules! primitive {
    ($values:expr, $variant:ident, $t:ty) => {{
        let v = $values
            .iter()
            .map(|x| match x {
                Value::$variant(n) => Ok(Some(*n)),
                Value::Null => Ok(None),
                other => Err(unsupported(format!(
                    "mixed {} and {}",
                    stringify!($variant),
                    other.type_name()
                ))),
            })
            .collect::<Result<Vec<_>>>()?;
        Arc::new(PrimitiveArray::<$t>::from(v)) as ArrayRef
    }};
}

/// Decoded values as one Arrow array, its type inferred from the values.
///
/// # Errors
///
/// `Unsupported` when the values do not share one Arrow type.
pub fn values_to_arrow(values: &[Value]) -> Result<ArrayRef> {
    let Some(first) = values.iter().find(|v| !v.is_null()) else {
        return Ok(Arc::new(NullArray::new(values.len())));
    };
    if kinds(values).len() > 1 {
        return union(values);
    }
    let validity = || {
        values
            .iter()
            .any(Value::is_null)
            .then(|| NullBuffer::from(values.iter().map(|v| !v.is_null()).collect::<Vec<_>>()))
    };
    Ok(match first {
        Value::Bool(_) => {
            let v = values
                .iter()
                .map(|x| match x {
                    Value::Bool(b) => Ok(Some(*b)),
                    Value::Null => Ok(None),
                    other => Err(unsupported(format!("mixed bool and {}", other.type_name()))),
                })
                .collect::<Result<Vec<_>>>()?;
            Arc::new(BooleanArray::from(v))
        }
        Value::I8(_) => primitive!(values, I8, Int8Type),
        Value::U8(_) => primitive!(values, U8, UInt8Type),
        Value::I16(_) => primitive!(values, I16, Int16Type),
        Value::U16(_) => primitive!(values, U16, UInt16Type),
        Value::I32(_) => primitive!(values, I32, Int32Type),
        Value::U32(_) => primitive!(values, U32, UInt32Type),
        Value::I64(_) => primitive!(values, I64, Int64Type),
        Value::U64(_) => primitive!(values, U64, UInt64Type),
        Value::F32(_) => primitive!(values, F32, Float32Type),
        Value::F64(_) => primitive!(values, F64, Float64Type),
        Value::String(_) => {
            let v = values
                .iter()
                .map(|x| match x {
                    Value::String(s) => Ok(Some(s.as_str())),
                    Value::Null => Ok(None),
                    other => Err(unsupported(format!(
                        "mixed string and {}",
                        other.type_name()
                    ))),
                })
                .collect::<Result<Vec<_>>>()?;
            Arc::new(StringArray::from(v))
        }
        Value::List(_) if is_tuple(values) => tuples_to_arrow(values, validity())?,
        Value::Array(_) | Value::List(_) => lists_to_arrow(values, validity())?,
        Value::Object(_) => objects_to_arrow(values, validity())?,
        // Members this version cannot decode keep their streamed bytes.
        Value::Opaque { .. } => {
            let v = values
                .iter()
                .map(|x| match x {
                    Value::Opaque { bytes, .. } => Ok(Some(bytes.as_slice())),
                    Value::Null => Ok(None),
                    other => Err(unsupported(format!(
                        "mixed undecoded and {}",
                        other.type_name()
                    ))),
                })
                .collect::<Result<Vec<_>>>()?;
            Arc::new(BinaryArray::from(v))
        }
        other => return Err(unsupported(format!("values of type {}", other.type_name()))),
    })
}

/// The kinds of value in a column, in order of first appearance (arrays
/// and lists are one kind: both become Arrow lists).
fn kinds(values: &[Value]) -> Vec<&'static str> {
    let mut out = Vec::new();
    for v in values.iter().filter(|v| !v.is_null()) {
        let k = match v {
            Value::Array(_) => "list",
            v => v.type_name(),
        };
        if !out.contains(&k) {
            out.push(k);
        }
    }
    out
}

/// Values of several kinds (`std::variant`), as a dense union with one
/// child per kind; nulls go to a null child.
fn union(values: &[Value]) -> Result<ArrayRef> {
    let mut order = kinds(values);
    if values.iter().any(Value::is_null) {
        order.push("null");
    }
    let mut groups: Vec<Vec<Value>> = vec![Vec::new(); order.len()];
    let (mut type_ids, mut offsets) = (
        Vec::with_capacity(values.len()),
        Vec::with_capacity(values.len()),
    );
    for v in values {
        let k = match v {
            Value::Null => "null",
            Value::Array(_) => "list",
            v => v.type_name(),
        };
        let i = order.iter().position(|o| *o == k).unwrap_or(0);
        let group = groups.get_mut(i).ok_or_else(|| unsupported("union kind"))?;
        type_ids.push(i8::try_from(i).map_err(|_| unsupported("a union of more than 127 kinds"))?);
        offsets.push(
            i32::try_from(group.len())
                .map_err(|_| unsupported("a union child of more than 2^31 values"))?,
        );
        group.push(v.clone());
    }
    let children: Vec<ArrayRef> = groups
        .iter()
        .map(|g| values_to_arrow(g))
        .collect::<Result<_>>()?;
    let fields = UnionFields::try_new(
        (0..children.len()).map(|i| i8::try_from(i).unwrap_or(i8::MAX)),
        order
            .iter()
            .zip(&children)
            .map(|(name, c)| Field::new(*name, c.data_type().clone(), true)),
    )
    .map_err(|e| arrow_error(&e))?;
    Ok(Arc::new(
        UnionArray::try_new(fields, type_ids.into(), Some(offsets.into()), children)
            .map_err(|e| arrow_error(&e))?,
    ))
}

/// Whether every list has the same length and, position by position, one
/// type, but not one type overall: tuples, pairs, map entries.
fn is_tuple(values: &[Value]) -> bool {
    let lists: Vec<&[Value]> = values.iter().filter_map(Value::as_list).collect();
    let Some(first) = lists.first() else {
        return false;
    };
    let mixed = first
        .windows(2)
        .any(|w| w[0].type_name() != w[1].type_name());
    mixed
        && lists.len() == values.iter().filter(|v| !v.is_null()).count()
        && lists.iter().all(|l| {
            l.len() == first.len()
                && l.iter()
                    .zip(*first)
                    .all(|(a, b)| a.type_name() == b.type_name() || a.is_null() || b.is_null())
        })
}

/// Tuples (fixed-length lists of mixed types) as a struct with fields
/// `_0`, `_1`, …
fn tuples_to_arrow(values: &[Value], validity: Option<NullBuffer>) -> Result<ArrayRef> {
    let width = values
        .iter()
        .find_map(Value::as_list)
        .map_or(0, <[Value]>::len);
    let mut fields = Vec::with_capacity(width);
    let mut arrays = Vec::with_capacity(width);
    for i in 0..width {
        let column: Vec<Value> = values
            .iter()
            .map(|v| {
                v.as_list()
                    .and_then(|l| l.get(i))
                    .cloned()
                    .unwrap_or(Value::Null)
            })
            .collect();
        let array = values_to_arrow(&column)?;
        fields.push(Field::new(format!("_{i}"), array.data_type().clone(), true));
        arrays.push(array);
    }
    Ok(Arc::new(
        StructArray::try_new(Fields::from(fields), arrays, validity)
            .map_err(|e| arrow_error(&e))?,
    ))
}

/// Lists or arrays per value, as a list array of their items.
fn lists_to_arrow(values: &[Value], validity: Option<NullBuffer>) -> Result<ArrayRef> {
    let mut offsets = Vec::with_capacity(values.len() + 1);
    offsets.push(0);
    let mut children = Vec::new();
    for v in values {
        match v {
            Value::Array(a) => children.extend((0..a.len()).filter_map(|i| a.get(i))),
            Value::List(items) => children.extend(items.iter().cloned()),
            Value::Null => {}
            other => return Err(unsupported(format!("mixed list and {}", other.type_name()))),
        }
        offsets.push(children.len());
    }
    list(&offsets, values_to_arrow(&children)?, validity)
}

/// Objects, as a struct array with a field per member (in the order of the
/// first object's members).
fn objects_to_arrow(values: &[Value], validity: Option<NullBuffer>) -> Result<ArrayRef> {
    let rows: Vec<Vec<(String, Value)>> = values
        .iter()
        .map(|v| {
            let mut m = Vec::new();
            if let Value::Object(o) = v {
                members(o, &mut m);
            }
            m
        })
        .collect();
    let names: Vec<String> = rows
        .iter()
        .find(|r| !r.is_empty())
        .map(|r| r.iter().map(|(n, _)| n.clone()).collect())
        .unwrap_or_default();
    if names.is_empty() {
        return Ok(Arc::new(StructArray::new_empty_fields(
            values.len(),
            validity,
        )));
    }
    let mut fields = Vec::with_capacity(names.len());
    let mut arrays = Vec::with_capacity(names.len());
    for name in &names {
        let column: Vec<Value> = rows
            .iter()
            .map(|r| {
                r.iter()
                    .find(|(n, _)| n == name)
                    .map_or(Value::Null, |(_, v)| v.clone())
            })
            .collect();
        let array = values_to_arrow(&column)?;
        fields.push(Field::new(name, array.data_type().clone(), true));
        arrays.push(array);
    }
    Ok(Arc::new(
        StructArray::try_new(Fields::from(fields), arrays, validity)
            .map_err(|e| arrow_error(&e))?,
    ))
}

/// A batch as an Arrow record batch, one column per branch.
///
/// # Errors
///
/// As [`to_arrow`].
pub fn to_record_batch(batch: &Batch) -> Result<RecordBatch> {
    let mut fields = Vec::new();
    let mut arrays = Vec::new();
    for (name, column) in batch.columns() {
        let array = to_arrow(column).map_err(|e| e.with_context_message(name))?;
        fields.push(Field::new(
            name,
            array.data_type().clone(),
            array.null_count() > 0,
        ));
        arrays.push(array);
    }
    RecordBatch::try_new(Arc::new(Schema::new(fields)), arrays).map_err(|e| arrow_error(&e))
}

/// The values of an Arrow array of numbers or booleans.
fn array_from_arrow(a: &dyn arrow_array::Array) -> Result<Scalars> {
    use arrow_schema::DataType as T;
    if a.null_count() > 0 {
        return Err(unsupported(
            "nulls: a ROOT column has a value for each entry",
        ));
    }
    macro_rules! primitive {
        ($arrow:ty, $variant:ident) => {
            a.as_any()
                .downcast_ref::<PrimitiveArray<$arrow>>()
                .map(|p| Scalars::$variant(p.values().to_vec()))
        };
    }
    let values = match a.data_type() {
        T::Boolean => a
            .as_any()
            .downcast_ref::<BooleanArray>()
            .map(|b| Scalars::Bool(b.values().iter().collect())),
        T::Int8 => primitive!(Int8Type, I8),
        T::UInt8 => primitive!(UInt8Type, U8),
        T::Int16 => primitive!(Int16Type, I16),
        T::UInt16 => primitive!(UInt16Type, U16),
        T::Int32 => primitive!(Int32Type, I32),
        T::UInt32 => primitive!(UInt32Type, U32),
        T::Int64 => primitive!(Int64Type, I64),
        T::UInt64 => primitive!(UInt64Type, U64),
        T::Float32 => primitive!(Float32Type, F32),
        T::Float64 => primitive!(Float64Type, F64),
        other => return Err(unsupported(format!("Arrow type {other}"))),
    };
    values.ok_or_else(|| unsupported(format!("Arrow type {}", a.data_type())))
}

/// The offsets of a list, counted from its first value, and the values.
fn unlisted<O: TryInto<i64> + Copy>(
    raw: &[O],
    values: &ArrayRef,
) -> Result<(Vec<usize>, ArrayRef)> {
    let bad = || unsupported("list offsets that are negative");
    let offsets = raw
        .iter()
        .map(|&o| {
            let o: i64 = o.try_into().map_err(|_| bad())?;
            usize::try_from(o).map_err(|_| bad())
        })
        .collect::<Result<Vec<usize>>>()?;
    // The values a sliced list refers to start at its first offset.
    let base = offsets.first().copied().unwrap_or(0);
    let len = offsets.last().copied().unwrap_or(base) - base;
    let offsets = offsets.into_iter().map(|o| o - base).collect();
    Ok((offsets, values.slice(base, len)))
}

/// Items of any type as the items of lists.
fn lists(offsets: Vec<usize>, items: &dyn arrow_array::Array) -> Result<Column> {
    Ok(match from_arrow(items)? {
        Column::Values(values) => Column::Jagged { offsets, values },
        items => Column::List {
            offsets,
            items: Box::new(items),
        },
    })
}

/// An Arrow array as a column to write: numbers and booleans, strings, and
/// lists, fixed-size lists, maps and structs of these, to any depth. The
/// inverse of [`to_arrow`] for the columns a
/// [`ColumnWriter`](rhizoid_io::ColumnWriter) takes.
///
/// # Errors
///
/// `Unsupported` for nulls (a ROOT column has a value for each entry) and
/// for other types: unions, dictionaries, dates.
pub fn from_arrow(array: &dyn arrow_array::Array) -> Result<Column> {
    use arrow_schema::DataType as T;
    if array.null_count() > 0 {
        return Err(unsupported(
            "nulls: a ROOT column has a value for each entry",
        ));
    }
    let any = array.as_any();
    match array.data_type() {
        T::Utf8 => any
            .downcast_ref::<StringArray>()
            .map(|s| Ok(Column::Strings((0..s.len()).map(|i| s.value(i)).collect()))),
        T::LargeUtf8 => any
            .downcast_ref::<arrow_array::LargeStringArray>()
            .map(|s| Ok(Column::Strings((0..s.len()).map(|i| s.value(i)).collect()))),
        T::List(_) => any.downcast_ref::<ListArray>().map(|l| {
            let (offsets, values) = unlisted(l.value_offsets(), l.values())?;
            lists(offsets, values.as_ref())
        }),
        T::LargeList(_) => any.downcast_ref::<LargeListArray>().map(|l| {
            let (offsets, values) = unlisted(l.value_offsets(), l.values())?;
            lists(offsets, values.as_ref())
        }),
        T::FixedSizeList(_, n) => any.downcast_ref::<FixedSizeListArray>().map(|l| {
            let len = usize::try_from(*n).map_err(|_| unsupported("a negative list size"))?;
            // A fixed-size list holds exactly its own values, sliced or not.
            Ok(match from_arrow(l.values().as_ref())? {
                Column::Values(values) => Column::Fixed { len, values },
                items => Column::Array {
                    len,
                    items: Box::new(items),
                },
            })
        }),
        T::Struct(_) => any.downcast_ref::<StructArray>().map(|s| {
            let fields = s
                .fields()
                .iter()
                .zip(s.columns())
                .map(|(field, column)| Ok((field.name().clone(), from_arrow(column.as_ref())?)))
                .collect::<Result<_>>()?;
            Ok(Column::Struct {
                name: String::new(),
                len: s.len(),
                fields,
            })
        }),
        T::Map(..) => any.downcast_ref::<arrow_array::MapArray>().map(|m| {
            let entries: ArrayRef = Arc::new(m.entries().clone());
            let (offsets, pairs) = unlisted(m.value_offsets(), &entries)?;
            lists(offsets, pairs.as_ref())
        }),
        _ => Some(array_from_arrow(array).map(Column::Values)),
    }
    .unwrap_or_else(|| Err(unsupported(format!("Arrow type {}", array.data_type()))))
}

/// A record batch as a batch to write, a column for each of its fields.
///
/// # Errors
///
/// As [`from_arrow`], naming the column.
pub fn from_record_batch(batch: &RecordBatch) -> Result<Batch> {
    let schema = batch.schema();
    let columns = schema
        .fields()
        .iter()
        .zip(batch.columns())
        .map(|(field, array)| {
            from_arrow(array.as_ref())
                .map(|c| (field.name().clone(), c))
                .map_err(|e| e.with_context_message(field.name()))
        })
        .collect::<Result<Vec<_>>>()?;
    Batch::from_columns(columns)
}

/// How the fields of an Arrow schema are written: the names and types a
/// [`ColumnWriter`](rhizoid_io::ColumnWriter) is made with.
///
/// ```
/// use std::sync::Arc;
/// use arrow_array::{Int32Array, RecordBatch, StringArray};
/// use arrow_schema::{DataType, Field, Schema};
/// # let dir = std::env::temp_dir().join(format!("rhizoid-arrow-doc-{}", std::process::id()));
/// # std::fs::create_dir_all(&dir)?;
/// # let path = dir.join("t.root");
///
/// let schema = Arc::new(Schema::new(vec![
///     Field::new("run", DataType::Int32, false),
///     Field::new("label", DataType::Utf8, false),
/// ]));
/// let batch = RecordBatch::try_new(
///     Arc::clone(&schema),
///     vec![
///         Arc::new(Int32Array::from(vec![1, 2, 3])),
///         Arc::new(StringArray::from(vec!["a", "b", "c"])),
///     ],
/// )?;
///
/// let fields = rhizoid_arrow::fields_of(&schema)?;
/// let fields: Vec<(&str, _)> = fields.iter().map(|(n, i)| (n.as_str(), i.clone())).collect();
/// rhizoid_io::create(&path, |f| {
///     let mut tree = f.tree_columns("Events", &fields)?;
///     tree.write(&rhizoid_arrow::from_record_batch(&batch)?)?;
///     tree.finish()
/// })?;
///
/// let tree = rhizoid_io::File::open(&path)?.tree("Events")?;
/// assert_eq!(tree.column::<i32>("run")?.read(..)?, [1, 2, 3]);
/// # std::fs::remove_dir_all(&dir).ok();
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # Errors
///
/// `Unsupported` for a field of a type [`from_arrow`] does not take.
pub fn fields_of(schema: &Schema) -> Result<Vec<(String, FieldType)>> {
    schema
        .fields()
        .iter()
        .map(|field| {
            field_type(field.data_type())
                .map(|ty| (field.name().clone(), ty))
                .ok_or_else(|| {
                    unsupported(format!(
                        "column `{}` of Arrow type {}",
                        field.name(),
                        field.data_type()
                    ))
                })
        })
        .collect()
}

/// The type a column of an Arrow type is written as, if it can be.
fn field_type(t: &arrow_schema::DataType) -> Option<FieldType> {
    use arrow_schema::DataType as T;
    let scalar = |s: Scalar| Some(FieldType::Scalar(s));
    match t {
        T::Boolean => scalar(Scalar::Bool),
        T::Int8 => scalar(Scalar::I8),
        T::UInt8 => scalar(Scalar::U8),
        T::Int16 => scalar(Scalar::I16),
        T::UInt16 => scalar(Scalar::U16),
        T::Int32 => scalar(Scalar::I32),
        T::UInt32 => scalar(Scalar::U32),
        T::Int64 => scalar(Scalar::I64),
        T::UInt64 => scalar(Scalar::U64),
        T::Float32 => scalar(Scalar::F32),
        T::Float64 => scalar(Scalar::F64),
        T::Utf8 | T::LargeUtf8 => Some(FieldType::String),
        T::List(item) | T::LargeList(item) => {
            Some(FieldType::Vec(Box::new(field_type(item.data_type())?)))
        }
        T::FixedSizeList(item, n) => Some(FieldType::Array {
            len: usize::try_from(*n).ok().filter(|&n| n > 0)?,
            item: Box::new(field_type(item.data_type())?),
        }),
        // Arrow names no type of its own for a struct.
        T::Struct(fields) => fields
            .iter()
            .try_fold(Record::new(""), |record, field| {
                Some(record.member(field.name(), field_type(field.data_type())?))
            })
            .map(FieldType::Record),
        T::Map(entries, ordered) => match entries.data_type() {
            T::Struct(pair) => match pair.as_ref() {
                [key, value] => Some(FieldType::Map {
                    key: Box::new(field_type(key.data_type())?),
                    value: Box::new(field_type(value.data_type())?),
                    ordered: *ordered,
                }),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    }
}

/// Record batches, read on demand from the reader of a [`Tree`], an
/// [`RNTuple`] or a [`ChainOf`] them: `RecordBatches::from(reader)`.
#[derive(Debug)]
pub struct RecordBatches<I = Reader<Tree>> {
    reader: I,
}

impl<H: SyncReadable> From<Reader<H>> for RecordBatches<Reader<H>> {
    fn from(reader: Reader<H>) -> Self {
        Self { reader }
    }
}

impl<H: Part> From<ChainReader<H>> for RecordBatches<ChainReader<H>> {
    fn from(reader: ChainReader<H>) -> Self {
        Self { reader }
    }
}

impl<I: Iterator<Item = Result<Batch>>> Iterator for RecordBatches<I> {
    type Item = Result<RecordBatch>;

    fn next(&mut self) -> Option<Result<RecordBatch>> {
        Some(self.reader.next()?.and_then(|b| to_record_batch(&b)))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.reader.size_hint()
    }
}

impl<I: ExactSizeIterator<Item = Result<Batch>>> ExactSizeIterator for RecordBatches<I> {}

mod sealed {
    pub trait Sealed {}
    impl Sealed for rhizoid_io::Tree {}
    impl Sealed for rhizoid_io::RNTuple {}
    impl<H> Sealed for rhizoid_io::read::ChainOf<H> {}
}

/// Arrow methods on [`Tree`]. Sealed: implemented for [`Tree`] only, so
/// methods can be added to it.
pub trait TreeExt: sealed::Sealed {
    /// Record batches of the projected branches over every entry. For a
    /// selection, an offset or a limit, build the reader with
    /// [`Tree::reader`] and convert it with `RecordBatches::from`.
    ///
    /// # Errors
    ///
    /// As [`rhizoid_io::read::ReaderBuilder::projection`].
    fn record_batches(
        &self,
        projection: impl Into<Projection>,
        size: BatchSize,
    ) -> Result<RecordBatches>;
}

impl TreeExt for Tree {
    fn record_batches(
        &self,
        projection: impl Into<Projection>,
        size: BatchSize,
    ) -> Result<RecordBatches> {
        Ok(self
            .reader()
            .projection(projection)
            .batch_size(size)
            .build()?
            .into())
    }
}

/// Arrow methods on [`RNTuple`]. Sealed: implemented for [`RNTuple`]
/// only, so methods can be added to it.
pub trait RNTupleExt: sealed::Sealed {
    /// Record batches of the projected fields over every entry, one
    /// column for each. For a selection, an offset or a limit, build the
    /// reader with [`RNTuple::reader`] and convert it with
    /// `RecordBatches::from`.
    ///
    /// # Errors
    ///
    /// As [`rhizoid_io::read::ReaderBuilder::projection`].
    fn record_batches(
        &self,
        projection: impl Into<Projection>,
        size: BatchSize,
    ) -> Result<RecordBatches<Reader<RNTuple>>>;
}

impl RNTupleExt for RNTuple {
    fn record_batches(
        &self,
        projection: impl Into<Projection>,
        size: BatchSize,
    ) -> Result<RecordBatches<Reader<RNTuple>>> {
        Ok(self
            .reader()
            .projection(projection)
            .batch_size(size)
            .build()?
            .into())
    }
}

/// Arrow methods on [`ChainOf`]. Sealed: implemented for it only, so methods
/// can be added.
pub trait ChainExt<H>: sealed::Sealed {
    /// Record batches of the projected columns over every entry of every
    /// file of the chain; see [`TreeExt::record_batches`].
    ///
    /// # Errors
    ///
    /// As [`rhizoid_io::read::ReaderBuilder::projection`].
    fn record_batches(
        &self,
        projection: impl Into<Projection>,
        size: BatchSize,
    ) -> Result<RecordBatches<ChainReader<H>>>;
}

impl<H: Part> ChainExt<H> for ChainOf<H> {
    fn record_batches(
        &self,
        projection: impl Into<Projection>,
        size: BatchSize,
    ) -> Result<RecordBatches<ChainReader<H>>> {
        Ok(self
            .reader()
            .projection(projection)
            .batch_size(size)
            .build()?
            .into())
    }
}

/// Adds the column name to an error message.
trait WithName {
    fn with_context_message(self, name: &str) -> Error;
}

impl WithName for Error {
    fn with_context_message(self, name: &str) -> Error {
        Error::new(self.kind(), format!("column `{name}`: {self}"))
    }
}

/// The examples of the documentation site, compiled and run as doctests.
#[cfg(doctest)]
#[doc = include_str!("../../../website/docs/guides/arrow.md")]
struct SiteArrow;

#[cfg(test)]
mod tests {
    use arrow_array::cast::AsArray;
    use arrow_array::types::{Float32Type, Int16Type};
    use arrow_array::{
        BooleanArray, FixedSizeListArray, Float64Array, Int32Array, ListArray, StringArray,
        UInt64Array,
    };
    use arrow_schema::DataType;

    use super::*;

    fn downcast<T: 'static>(a: &ArrayRef) -> &T {
        a.as_any().downcast_ref::<T>().expect("array type")
    }

    #[test]
    fn values_become_primitive_arrays() {
        let a = to_arrow(&Column::Values(Scalars::F64(vec![1.5, -2.0, f64::NAN]))).expect("f64");
        let f = downcast::<Float64Array>(&a);
        assert_eq!((f.value(0), f.value(1)), (1.5, -2.0));
        assert!(f.value(2).is_nan());
        let a = to_arrow(&Column::Values(Scalars::I32(vec![7, -8]))).expect("i32");
        assert_eq!(downcast::<Int32Array>(&a).values().to_vec(), [7, -8]);
        let a = to_arrow(&Column::Values(Scalars::U64(vec![u64::MAX]))).expect("u64");
        assert_eq!(downcast::<UInt64Array>(&a).value(0), u64::MAX);
        let a = to_arrow(&Column::Values(Scalars::Bool(vec![true, false]))).expect("bool");
        let b = downcast::<BooleanArray>(&a);
        assert!(b.value(0) && !b.value(1));
        assert_eq!(a.null_count(), 0);
    }

    #[test]
    fn fixed_arrays_become_fixed_size_lists() {
        let column = Column::Fixed {
            len: 3,
            values: Scalars::F32((0..6_u8).map(f32::from).collect()),
        };
        let a = to_arrow(&column).expect("fixed");
        let l = downcast::<FixedSizeListArray>(&a);
        assert_eq!((l.len(), l.value_length()), (2, 3));
        let second = l.value(1);
        let second = second
            .as_any()
            .downcast_ref::<PrimitiveArray<Float32Type>>()
            .expect("f32");
        assert_eq!(second.values().to_vec(), [3.0, 4.0, 5.0]);
    }

    #[test]
    fn jagged_arrays_become_lists_with_their_offsets() {
        let column = Column::Jagged {
            offsets: vec![0, 2, 2, 5],
            values: Scalars::I16(vec![1, 2, 3, 4, 5]),
        };
        let a = to_arrow(&column).expect("jagged");
        let l = downcast::<ListArray>(&a);
        assert_eq!(l.len(), 3);
        assert_eq!(l.value_offsets().to_vec(), [0, 2, 2, 5]);
        assert_eq!(l.value(1).len(), 0, "an empty entry");
        let last = l.value(2);
        let last = last
            .as_any()
            .downcast_ref::<PrimitiveArray<Int16Type>>()
            .expect("i16");
        assert_eq!(last.values().to_vec(), [3, 4, 5]);
    }

    #[test]
    fn strings_become_utf8() {
        let a = to_arrow(&Column::Strings(["", "é", &"long".repeat(100)].into())).expect("strings");
        assert_eq!(a.data_type(), &DataType::Utf8);
        let s = downcast::<StringArray>(&a);
        assert_eq!((s.value(0), s.value(1)), ("", "é"));
        assert_eq!(s.value(2).len(), 400);
    }

    #[test]
    fn values_with_nulls_are_nullable_and_mixed_kinds_are_unions() {
        let a = values_to_arrow(&[Value::I32(1), Value::Null, Value::I32(3)]).expect("nullable");
        let i = downcast::<Int32Array>(&a);
        assert_eq!(a.null_count(), 1);
        assert!(i.is_null(1));
        assert_eq!(i.value(2), 3);
        let mixed = values_to_arrow(&[Value::I32(1), Value::String("x".into())]).expect("mixed");
        assert!(
            matches!(mixed.data_type(), DataType::Union(..)),
            "{:?}",
            mixed.data_type()
        );
        assert_eq!(mixed.len(), 2);
        let nulls = values_to_arrow(&[Value::Null, Value::Null]).expect("nulls");
        assert_eq!(nulls.data_type(), &DataType::Null);
        let empty = values_to_arrow(&[]).expect("empty");
        assert_eq!(empty.len(), 0);
    }

    fn strings(v: &[Option<&str>]) -> Vec<Value> {
        v.iter()
            .map(|s| s.map_or(Value::Null, |s| Value::String(s.to_owned())))
            .collect()
    }

    /// Every basic type, as a column and as values with a null among them,
    /// keeps its values.
    #[test]
    fn every_basic_type_keeps_its_values() {
        macro_rules! check {
            ($($variant:ident, $arrow:ty, $a:expr, $b:expr;)*) => {$(
                let a = to_arrow(&Column::Values(Scalars::$variant(vec![$a, $b]))).expect("column");
                let p = a.as_primitive::<$arrow>();
                assert_eq!(p.values().to_vec(), [$a, $b], stringify!($variant));
                assert_eq!(a.null_count(), 0);
                let v = [Value::$variant($a), Value::Null, Value::$variant($b)];
                let a = values_to_arrow(&v).expect("values");
                let p = a.as_primitive::<$arrow>();
                assert_eq!((p.value(0), p.value(2)), ($a, $b), stringify!($variant));
                assert!(p.is_null(1) && a.null_count() == 1);
            )*};
        }
        check! {
            I8, Int8Type, i8::MIN, 7;
            U8, UInt8Type, u8::MAX, 7;
            I16, Int16Type, i16::MIN, 7;
            U16, UInt16Type, u16::MAX, 7;
            I32, Int32Type, i32::MIN, 7;
            U32, UInt32Type, u32::MAX, 7;
            I64, Int64Type, i64::MIN, 7;
            U64, UInt64Type, u64::MAX, 7;
            F32, Float32Type, -1.5, f32::MAX;
            F64, Float64Type, -1.5, f64::MAX;
        }
        let a = values_to_arrow(&[Value::Bool(true), Value::Null, Value::Bool(false)]);
        let a = a.expect("bool");
        let b = a.as_boolean();
        assert!(b.value(0) && b.is_null(1) && !b.value(2));
        let a = values_to_arrow(&strings(&[Some("a"), None, Some("")])).expect("strings");
        let s = a.as_string::<i32>();
        assert_eq!((s.value(0), s.value(2)), ("a", ""));
        assert!(s.is_null(1));
    }

    #[test]
    fn undecoded_members_are_binary() {
        let opaque = |bytes: &[u8]| Value::Opaque {
            class: "TBits".to_owned(),
            bytes: bytes.to_vec(),
        };
        let a = values_to_arrow(&[opaque(&[1, 2]), Value::Null, opaque(&[])]).expect("binary");
        let b = a.as_binary::<i32>();
        assert_eq!((b.value(0), b.value(2)), (&[1, 2][..], &[][..]));
        assert!(b.is_null(1));
    }

    /// Arrays and lists are both Arrow lists, nulls among them, nested.
    #[test]
    fn lists_and_arrays_become_lists() {
        let a = values_to_arrow(&[
            Value::Array(Scalars::I32(vec![1, 2])),
            Value::Null,
            Value::List(vec![Value::I32(3)]),
            Value::List(vec![]),
        ])
        .expect("lists");
        let l = a.as_list::<i32>();
        assert_eq!(l.value_offsets().to_vec(), [0, 2, 2, 3, 3]);
        assert!(l.is_null(1) && !l.is_null(3));
        assert_eq!(
            l.values().as_primitive::<Int32Type>().values().to_vec(),
            [1, 2, 3]
        );
        let nested = Value::List(vec![
            Value::Array(Scalars::F32(vec![0.5])),
            Value::Array(Scalars::F32(vec![])),
        ]);
        let a = values_to_arrow(&[nested, Value::List(vec![])]).expect("nested");
        let outer = a.as_list::<i32>();
        assert_eq!(outer.value_offsets().to_vec(), [0, 2, 2]);
        let inner = outer.values().as_list::<i32>();
        assert_eq!(inner.value_offsets().to_vec(), [0, 1, 1]);
    }

    /// Lists of one length whose positions differ in type are structs; of
    /// several lengths, or of one type, lists.
    #[test]
    fn tuples_become_structs() {
        let pair = |k: &str, v: Value| Value::List(vec![Value::String(k.to_owned()), v]);
        let a = values_to_arrow(&[
            pair("a", Value::I32(1)),
            Value::Null,
            pair("b", Value::Null),
        ])
        .expect("pairs");
        let s = a.as_struct();
        assert_eq!(s.column_names(), ["_0", "_1"]);
        assert_eq!(s.column(0).as_string::<i32>().value(2), "b");
        let v = s.column(1).as_primitive::<Int32Type>();
        assert!(v.value(0) == 1 && v.is_null(2));
        assert!(s.is_null(1) && !s.is_null(2));
        // Positions that change type from one list to the next, or lists of
        // other lengths, are no tuples: their items are a union's.
        for other in [
            Value::List(vec![Value::I32(1), Value::I32(2)]),
            Value::List(vec![Value::String("c".to_owned())]),
        ] {
            let a = values_to_arrow(&[pair("a", Value::I32(1)), other]).expect("lists");
            let l = a.as_list::<i32>();
            assert!(matches!(l.values().data_type(), DataType::Union(..)));
        }
        let a = values_to_arrow(&[Value::List(vec![Value::I32(1), Value::I32(2)])]);
        assert!(matches!(a.expect("list").data_type(), DataType::List(_)));
    }

    /// Objects are structs of their members and their bases', but for
    /// `TObject`'s; a member an object lacks is null there.
    #[test]
    fn objects_become_structs() {
        let object = |x: Option<f64>| {
            let o = DynObject::new("Child")
                .with_base(DynObject::new("TObject").with("fBits", 8_u32))
                .with_base(
                    DynObject::new("Base")
                        .with_base(DynObject::new("TObject").with("fBits", 8_u32))
                        .with("fId", 4_i32),
                );
            Value::Object(Box::new(match x {
                Some(x) => o.with("fX", x),
                None => o,
            }))
        };
        let a = values_to_arrow(&[object(Some(1.5)), Value::Null, object(None)]).expect("objects");
        let s = a.as_struct();
        assert_eq!(s.column_names(), ["fId", "fX"]);
        assert!(s.is_null(1) && !s.is_null(2));
        let x = s.column(1).as_primitive::<Float64Type>();
        assert!(x.value(0).to_bits() == 1.5_f64.to_bits() && x.is_null(2));
        assert_eq!(s.column(0).as_primitive::<Int32Type>().value(2), 4);
        // Objects without members are structs without fields.
        let empty = Value::Object(Box::new(DynObject::new("Empty")));
        let a = values_to_arrow(&[empty.clone(), Value::Null, empty]).expect("empty");
        assert_eq!((a.len(), a.null_count()), (3, 1));
        assert_eq!(a.as_struct().num_columns(), 0);
    }

    /// Values of several kinds are a dense union of one child per kind, in
    /// order of appearance, nulls last.
    #[test]
    fn unions_hold_a_child_per_kind() {
        let a = values_to_arrow(&[
            Value::I32(1),
            Value::String("x".to_owned()),
            Value::Null,
            Value::Array(Scalars::I32(vec![5, 6])),
            Value::I32(2),
            Value::List(vec![]),
        ])
        .expect("union");
        let u = a.as_union();
        let ids: Vec<i8> = (0..6).map(|i| u.type_id(i)).collect();
        assert_eq!(ids, [0, 1, 3, 2, 0, 2]);
        let at: Vec<usize> = (0..6).map(|i| u.value_offset(i)).collect();
        assert_eq!(at, [0, 0, 0, 0, 1, 1]);
        assert_eq!(
            u.child(0).as_primitive::<Int32Type>().values().to_vec(),
            [1, 2]
        );
        assert_eq!(u.child(1).as_string::<i32>().value(0), "x");
        assert_eq!(
            u.child(2).as_list::<i32>().value_offsets().to_vec(),
            [0, 2, 2]
        );
        assert_eq!(u.child(3).len(), 1);
        let DataType::Union(fields, _) = a.data_type() else {
            unreachable!("{:?}", a.data_type())
        };
        let names: Vec<&str> = fields.iter().map(|(_, f)| f.name().as_str()).collect();
        assert_eq!(names, ["i32", "string", "list", "null"]);
    }

    /// Columns that contradict themselves are errors, as are lists with
    /// more values than there are, offsets past 2^31 included.
    #[test]
    fn inconsistent_columns_are_errors() {
        let values = || Scalars::U8(vec![1, 2, 3]);
        for offsets in [
            vec![0, 4],
            vec![0, usize::try_from(1_u64 << 33).expect("64-bit")],
        ] {
            let column = Column::Jagged {
                offsets,
                values: values(),
            };
            let e = to_arrow(&column).expect_err("past the values");
            assert!(e.to_string().contains("arrow"), "{e}");
        }
        let column = Column::Fixed {
            len: 1 << 31,
            values: values(),
        };
        let e = to_arrow(&column).expect_err("too long");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        let e = e.with_context_message("x");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        assert!(e.to_string().contains("column `x`"), "{e}");
    }
}

/// The README's examples, compiled and run as doctests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;
