use rhizoid_io::{FileWriter, WriteOptions};

#[derive(rhizoid_io::Root)]
struct Event {
    run: i32,
}

#[derive(rhizoid_io::Root)]
struct Run {
    number: i32,
}

fn main() -> rhizoid_io::Result<()> {
    let f = FileWriter::create("o.root", WriteOptions::new())?;
    let mut events = f.rntuple::<Event>("t", rhizoid_io::ntuple::RNTupleOptions::new())?;
    events.fill(&Run { number: 1 })?;
    events.finish()?;
    f.finish()
}
