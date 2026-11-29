---
sidebar_position: 5
---

# Glossary

| Term | Meaning |
|---|---|
| **Basket** | a compressed run of consecutive entries of one branch |
| **Branch** | a column of a tree |
| **Cluster** | a run of entries whose baskets (or pages) end together |
| **Cycle** | the version number of a key with a given name |
| **Checksum** (class) | a number ROOT computes from a class's layout |
| **Corpus** | files from elsewhere, used in tests |
| **Counter** | the branch that holds the lengths of a variable array |
| **Description** | the members of a class, stored in the file (*streamer info*) |
| **Dynamic object** | an object decoded through its description, without a Rust type |
| **Envelope** | a checksummed block of RNTuple metadata |
| **Field** | a column of an RNTuple, possibly with children |
| **Fixture** | a small file kept with the tests |
| **Flow** | under- and overflow, as in `values_flow` |
| **Free list** | the parts of a file that are not used |
| **Jagged** | with a different number of values in each entry |
| **Key** | a name, class and place of an object |
| **Leaf** | a value in a branch |
| **Member-wise** | a collection stored member by member rather than object by object |
| **Oracle** | a program whose answer a test trusts |
| **Page** | a compressed run of values of an RNTuple column |
| **Record** | a key and its data; a file is a sequence of them |
| **Selection** | which entries to read |
| **Split** | stored as one branch per member |
| **Streamer** | the code, or the description, that turns an object into bytes |
