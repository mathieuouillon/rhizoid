---
sidebar_position: 3
---

# Objects and streaming

## How an object is stored

```text
byte count (bit 30 set) │ version │ base classes… │ members…
```

Each class part of an object, the bases included, begins with a byte count and a
class version. The version selects the description; the count says where the part
ends, whatever happens inside it. Members follow in order, big-endian.

Objects reached through pointers carry a **tag** first:

| Tag | Meaning |
|---|---|
| 0 | null |
| `0xFFFFFFFF` and a name | an object of a class not yet seen here |
| bit 31 set | a class seen at that position |
| otherwise | an object seen at that position |

Positions count from the start of the **key**, not of the data, plus two. So the
cursor carries its origin, and must be given one when it is made.

## Decoding by description

A description lists *elements*: name, C++ type, a type code, array dimensions. Each
is classified once into an `ElementKind` (a scalar, a fixed or counted array, a
string, a base, an object, a pointer, an STL collection, …), and the decoder
interprets the list. There are no per-class decoders apart from the classes ROOT
itself streams by hand: `TObject`, `TString`, arrays (`TArrayD` …), `TList` and its
relatives, `TRef`, `TRefArray`, `TExMap`, and STL collections; and the decoders of
`streamer::Decoders` (`streamer/custom.rs`), for classes whose hand-written
streamers the file does not describe: built in (`streamer/known.rs`: `TCanvas`,
RooFit's, KM3NeT's, STAR's `StIOEvent` and tables, `SmartRef`, MGDO's
`MGTEvent`, …), or registered by
the reader. Those come first, wherever an object of their class is streamed by its streamer; the encoder refuses the
objects they read, whose keys are copied whole instead.

After each class part the cursor must be where the byte count says. If it is not,
lenient mode moves there and records a diagnostic, as ROOT does, and strict mode
fails. This is what makes one misunderstood member a local problem.

A member of a class whose bytes cannot be interpreted is kept whole
(`Value::Opaque`), thanks to the same count; so is one a decoder gives up on, and so
is the object of a key whose class the file does not describe, read as a `Value`, with
a diagnostic. Typed models refuse those, saying why.

### Schema evolution

Descriptions are per version, so an object is decoded as the version it was written
with. Turning it into a Rust struct happens afterwards, **by member name**, which is
why a derived class reads any version and why histograms from ROOT 5 read into the
same `Hist1` as today's. A field the class lacks is looked for in each base in turn, its
own members before its bases, as uproot does. Schema rules (`#pragma read`) are kept as
their text (`File::schema_rules`): they are C++, which rhizoid does not run.

### Packed floats

`Double32_t` and `Float16_t` members are stored in fewer bits, with a range and a
number of bits written in the comment of the C++ member: `//[0,10,16]`. Descriptions
keep that text. Three encodings exist: scaled integers, a truncated mantissa, and
plain floats.

### Member-wise collections

A `std::vector<Hit>` may be stored *object-wise* (a `Hit`, a `Hit`, …) or
*member-wise* (every `fId`, then every `fE`, …), marked by a bit of the version. Both
are read; split branches are the same idea one level up.

Such collections are where objects are many: a million items of a class with three
bases are four million objects. The objects of a class share its name and their
members' names (one copy each a read, entry after entry), and an object read member by
member has room for just its parts.

## References

An object seen before is stored as a reference, the position of the object
in the buffer. rhizoid keeps that shape: the object where it was read first,
with an id (its rank among the objects read behind a pointer), and
`Value::Ref` elsewhere. A value is then still a tree, as large as its bytes,
and code that walks it (comparing, printing, writing) walks each object
once, however often it is referred to. Copying the object instead is how a
file of a few kilobytes becomes gigabytes (*a* refers to *b* twice, *b* to
*c* twice, and so on), and how a geometry, whose nodes refer to the volumes
they are in, cannot be read at all.

Ids are ranks, not positions, so the same objects written otherwise read
back equal. The encoder notes where it starts each object with an id, and
writes a reference as the tag of that position. Typed models take copies
(`expanded`), charged against a budget of their own; a reference to an
object around it is refused there.

A `TRef` names an object by its process ID and unique ID. A referenced object's
`fPID` is the index of its process ID, offset by its key's as ROOT does
(`ObjectReader::pid_offset`); `File::references` finds the object among the file's
keys, `Tree::references` in a tree's entry. A null array counted by a member that is
not 0 is `Value::Null`, written back as the null pointer it was.

## Writing

Writing is the mirror: an object is matched to a description by member name and
encoded element by element. Descriptions come from, in order:

1. the file the object was read from, by a key or a tree's branch, so an unknown class
   survives a copy;
2. the type's own, for derived classes;
3. the ones embedded in the crate, captured from files ROOT 6.42 wrote.

The descriptions used, and those they depend on, are stored in the file, as ROOT
does. A file rhizoid wrote is self-describing.

### One layout a version

An object is read with the layout its checksum says. Objects of a class without a ClassDef
write one after a version 0, and every branch of objects records its class's (`fCheckSum`);
a base read member by member has the one its derived class's description records
(`fBaseCheckSum`). Files written by two builds of a class without a ClassDef (merged, or
updated) describe both layouts at version 1, and each object says its own, so ROOT, with the
dictionary of that layout, and rhizoid read each right. (Without a dictionary, ROOT 6.42 reads
the objects of the second layout wrongly.) A checksum that no description has is passed over,
as ROOT does: the object is read with the description of its version, and a diagnostic says
so.

An object with nothing to say its layout, of a class described with two layouts at its
version, is refused, naming both: a key or member of a class with a ClassDef, an object of a
`TClonesArray` streamed member by member (it records `"Track;1"`), the items of a collection
that say only their version. Here rhizoid is stricter than ROOT, which reads such an object
with the first description and prints a warning. Descriptions that lay out the same bytes are
one layout, read with the first: members renamed, enums named otherwise, an STL type spelled
otherwise, `kObject` for `kAny`.

An object read with one of two layouts is written back with it, and says its checksum after
a version 0 at version 1 or less, as ROOT writes it; at a higher version, its version alone.
Equality of objects ignores the layout kept. Objects of both layouts go to one file when each
says its own; otherwise they are refused, and are written to separate files.

Before anything is written, its descriptions are compared with each other and with those
that readers will use for that version: the first in the file, then those of this session.
The comparison is the one reading makes, of what is **stored**: members in order, their
kinds, array lengths, and types by meaning (`long` and `Long64_t`, `list` and `vector`, an
enum of any name), since checksums cover the spelling; not their names, which are not
stored. A base is compared by name only, as its part of an object says its own version. So
descriptions that differ only so are one layout, written beside each other, and read with
the first.

That is not true of a collection stored *member-wise*, which says a base's version nowhere.
`merge` and `copy_from`, which copy bytes they have not looked into, therefore require equal
checksums, which the bases' go into. `RNTuple`s are left out: their pages are laid out by
their own schema, and their classes' descriptions are added for ROOT unless the file has
others.

A description made from a type, not read from a file, is also compared with every other
description of its class, at any version: in the file (as it was, or written, copied or in
an `RNTuple` here) and among ROOT's own. It is refused if it has as its own member what the
other has in a base it does not derive from, and if it has a base whose members the other,
read from a file, has as its own. Without the class's dictionary, ROOT 6.42 reads an older
version wrong wherever a member it shares with the newest lies at another place
(`TStreamerInfo::BuildOld`); those changes are written as ROOT writes them. These two are
refused because even with a dictionary, that of the layout without the base, ROOT loses
the other's members of the base. A description at the version of one of ROOT's own classes, in another
layout, is refused too. Descriptions read from files are ROOT's layouts and are written as
they are.

### Checksums

ROOT identifies a class layout by a checksum over the class name, its bases and its
members. rhizoid computes the same one from a description, and a test compares it
with the checksum ROOT stored for every class of every ROOT 6 file at hand, but for
those whose description does not give it: classes with `std::array` or `std::unique_ptr`
members, and classes ROOT reads as collections. That is
what lets ROOT read a derived Rust class without a warning. rhizoid's descriptions also
say, in each base's element, the checksum of the base they were computed with
(`fBaseCheckSum`), as ROOT's do.
