---
sidebar_position: 5
---

# Export any tree as CSV

A generic tool does not know the branches in advance, so it reads untyped columns.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root"), "events.root")?;
use std::io::Write;

use rhizoid_io::{File, ReadOptions};
use rhizoid_io::columnar::{Column, FieldType, Scalars};

/// Whether a cell holds a number, a string or a list of numbers.
fn is_flat(ty: &FieldType) -> bool {
    match ty {
        FieldType::Scalar(_) | FieldType::String => true,
        FieldType::Array { item, .. } | FieldType::Vec(item) => {
            matches!(**item, FieldType::Scalar(_))
        }
        _ => false,
    }
}

/// One cell of a column, as text.
fn cell(column: &Column, entry: usize) -> String {
    let join = |values: &Scalars, range: std::ops::Range<usize>| {
        let items: Vec<String> =
            range.filter_map(|i| values.get(i)).map(|v| v.to_string()).collect();
        items.join(";")
    };
    match column {
        Column::Values(a) => join(a, entry..entry + 1),
        Column::Fixed { len, values } => join(values, entry * len..(entry + 1) * len),
        Column::Jagged { offsets, values } => join(values, offsets[entry]..offsets[entry + 1]),
        Column::Strings(s) => format!("\"{}\"", s.get(entry).unwrap_or_default().replace('"', "\"\"")),
        _ => String::new(),
    }
}

let tree = File::open("events.root", ReadOptions::new())?.tree("events")?;
let names: Vec<String> = tree
    .readable_branches()
    .iter()
    .filter(|b| b.field_type().is_ok_and(|ty| is_flat(&ty)))
    .map(|b| b.name().to_owned())
    .collect();

let mut out = std::io::BufWriter::new(std::fs::File::create("events.csv")?);
writeln!(out, "{}", names.join(","))?;
for batch in tree.reader().projection(names).build()? {
    let batch = batch?;
    let columns: Vec<&Column> = batch.columns().map(|(_, c)| c).collect();
    for entry in 0..batch.len() {
        let cells: Vec<String> = columns.iter().map(|c| cell(c, entry)).collect();
        writeln!(out, "{}", cells.join(","))?;
    }
}
out.flush()?;

assert_eq!(std::fs::read_to_string("events.csv")?.lines().count(), 1002);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```
