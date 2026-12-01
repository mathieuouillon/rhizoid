---
sidebar_position: 2
---

# Types

## Column types

What `branch::<T>` and `field::<T>` accept, and what reading returns.

| `T` | Output | Accepts |
|---|---|---|
| `bool`, `i8`, `u8`, `i16`, `u16`, `i32`, `u32`, `i64`, `u64`, `f32`, `f64` | `Vec<T>` | one value per entry |
| `[T; N]` | `Vec<[T; N]>` | `N` values per entry |
| `Jagged<T>` | `JaggedVec<T>` | a variable number per entry |
| `String` | `Vec<String>` | strings |
| `Value` | `Vec<Value>` | objects, nested collections |

## Column {#column}

| Variant | Holds |
|---|---|
| `Values(Array)` | one value per entry |
| `Fixed { len, values }` | `len` values per entry, back to back |
| `Jagged { offsets, values }` | entry *i* is `values[offsets[i]..offsets[i + 1]]` |
| `Strings(Strings)` | strings, packed in one buffer: `get(i)`, `iter()` |
| `List { offsets, items }` | entry *i* is items `offsets[i]..offsets[i + 1]` of a column of any kind |
| `Array { len, items }` | `len` items per entry, of a column of any kind |
| `Struct { name, len, fields }` | records: a column for each member; base classes are `:_0`, `:_1`, … |
| `Union { tags, alternatives }` | variants: `tags[i]` is which alternative entry *i* holds, from 1 (0 for none), and `alternatives` a column of the values of each |
| `Objects(Vec<Value>)` | one decoded value per entry: what no other column holds |

`get(i)` gives an entry as a `Value`, whatever the column.

The enum may gain variants, so a `match` needs a `_` arm.

## Array

A vector of one basic type: `Bool`, `I8`, `U8`, `I16`, `U16`, `I32`, `U32`, `I64`, `U64`,
`F32`, `F64`.

| Method | Gives |
|---|---|
| `len()`, `is_empty()`, `type_name()` | |
| `get(i)` | a `Value` |
| `get_f64(i)`, `to_f64_vec()` | numbers, converted |

## JaggedVec

| Method | Gives |
|---|---|
| `get(i)` | entry *i*, as a slice |
| `iter()` | the entries |
| `values()` | every value, back to back |
| `offsets()` | the boundaries, one more than there are entries |
| `into_parts()` | both, by value |

## Interpretation

How a branch or a field is laid out, printed as the type to ask for:

| Interpretation | Printed |
|---|---|
| `Primitive(F32)` | `f32` |
| `FixedArray { F32, 3 }` | `[f32; 3]` |
| `Jagged { F32, inner: 1 }` | `Jagged<f32>` |
| `Jagged { F32, inner: 3 }` | `Jagged<f32> (×3)`: each element is three values |
| `Strings` | `String` |
| `Objects { class }` | `Value (class)` |

## FieldType

What a column [writer](../guides/writing-trees.md#columns-typed-when-the-program-runs)
is made with, and what the fields of a row are.

| Variant | C++ | Trees | RNTuples |
|---|---|---|---|
| `Scalar(scalar)` | a number, `bool` | yes | yes |
| `String` | `std::string` | yes | yes |
| `Array { len, item }` | `std::array` | of numbers | yes |
| `Vec(item)` | `std::vector` | of numbers, strings and vectors of these, and of records | yes |
| `Optional(item)` | `std::optional` | no | yes |
| `Set { item, ordered }` | `std::set`, `std::unordered_set` | no | yes |
| `Map { key, value, ordered }` | `std::map`, `std::unordered_map` | no | yes |
| `Tuple(items)` | `std::pair`, `std::tuple` | no | yes |
| `Record(record)` | a class | yes | yes |
| `Variant(items)` | `std::variant` | no | yes |
| `Any` | any object | read only | read only |

## C++ to Rust

| C++ | Rust | Notes |
|---|---|---|
| `bool`, `Bool_t` | `bool` | |
| `char`, `Char_t` | `i8` | |
| `unsigned char` | `u8` | |
| `short`, `unsigned short` | `i16`, `u16` | |
| `int`, `unsigned int` | `i32`, `u32` | |
| `long`, `Long64_t` | `i64` | stored on 8 bytes |
| `float`, `Float16_t` | `f32` | `Float16_t` is unpacked |
| `double`, `Double32_t` | `f64` | `Double32_t` is unpacked |
| `TString`, `std::string`, `char*` | `String` | bytes that are not UTF-8 are replaced |
| `T[N]` | `[T; N]` | |
| `T* //[fN]`, `std::vector<T>` | `Vec<T>` | |
| `std::vector<bool>` | `Vec<bool>` | |
