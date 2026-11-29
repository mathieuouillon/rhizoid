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
| `Strings(Vec<String>)` | |
| `Objects(Vec<Value>)` | |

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
