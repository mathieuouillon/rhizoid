---
sidebar_position: 2
---

# Types

## Column types

What `column::<T>` accepts, of a tree, an `RNTuple` or a chain, and what reading returns.

| `T` | Output | Accepts |
|---|---|---|
| `bool`, `i8`, `u8`, `i16`, `u16`, `i32`, `u32`, `i64`, `u64`, `f32`, `f64` | `Vec<T>` | one value per entry |
| `[T; N]` | `Vec<[T; N]>` | `N` values per entry |
| `Vec<T>` | `JaggedVec<T>` | a variable number per entry |
| `String` | `Vec<String>` | strings |
| `Value` | `Vec<Value>` | objects, nested collections |

`T` is what one entry holds. Lists come back as a [`JaggedVec`](#jaggedvec), one slice for
each entry. A branch of lists of arrays (`x[n][3]/F`), which listings show as
`Vec<f32> (×3)`, reads flat as `Vec<f32>`, 3 values for each item; in a
[row](../guides/typed-rows.md) it is a `Vec<[f32; 3]>`.

## Column {#column}

| Variant | Holds |
|---|---|
| `Values(Scalars)` | one value per entry |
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

## Scalars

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

## FieldType

What a column [writer](../guides/writing-trees.md#columns-typed-when-the-program-runs)
is made with, what the fields of a row are (`FieldType::of::<T>()`), and what a branch or
a field says it holds (`field_type()`). It prints as the Rust type: `Vec<f32>`.

| Variant | C++ | Trees | RNTuples |
|---|---|---|---|
| `Scalar(scalar)` | a number, `bool` | yes | yes |
| `String` | `std::string` | yes | yes |
| `Array { len, item }` | `std::array` | of numbers | yes |
| `Vec(item)` | `std::vector` | of anything in this column, and arrays of numbers | yes |
| `Optional(item)` | `std::optional` | no | yes |
| `Owned(item)` | `std::unique_ptr`; its column is an `Optional`'s | no | yes |
| `Atomic(scalar)` | `std::atomic` of a number or `bool`; its column is the number's | no | yes |
| `Bitset(n)` | `std::bitset<n>`; its column is a `Column::Fixed` of `n` `bool`s each, bit 0 first | no | yes |
| `Set { item, ordered }` | `std::set`, `std::unordered_set` | yes | yes |
| `Map { key, value, ordered }` | `std::map`, `std::unordered_map` | yes | yes |
| `Tuple(items)` | `std::pair`, `std::tuple` | yes | yes |
| `Record(record)` | a class | yes | yes |
| `Variant(items)` | `std::variant` | no | yes |
| `Any` | any object | read only | read only |

An atomic prints as Rust names it (`AtomicI32`); one of a float, which Rust lacks, as
`Atomic<f64>`, and is written from columns only: no row type is one.

As a `Value`, an entry of a map or a `std::pair` is an object of two members: in a tree,
of class `pair<K,V>` with `first` and `second`, as ROOT names them; in an RNTuple, of
`_0` and `_1`, as the RNTuple names them.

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
