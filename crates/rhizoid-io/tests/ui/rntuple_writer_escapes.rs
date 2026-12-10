use rhizoid_io::{FileWriter, WriteOptions};

#[derive(rhizoid_io::Root)]
struct Event {
    run: i32,
}

fn main() -> rhizoid_io::Result<()> {
    let f = FileWriter::create("o.root", WriteOptions::new())?;
    let w = f.rntuple::<Event>("t", rhizoid_io::ntuple::RNTupleOptions::new())?;
    // The writer borrows the file: it cannot outlive `finish`.
    f.finish()?;
    w.finish()
}
